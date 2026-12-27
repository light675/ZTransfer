// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { common } from '@kit.AbilityKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { TransferDiagnostics } from './TransferDiagnostics';
import { scanBarcode, scanCore } from '@kit.ScanKit';
import { NativeZTransferBridge, EngineStateSnapshot, LiveTransferView, QrConnectResult } from '../network/NativeBridge';
import { PickedFile } from '../storage/FilePicker';
import { pickReceipt } from '../storage/Inbox';
import { Preparation } from '../storage/Preparation';
import { preparePaths, releaseUnusedCopies } from '../storage/Outbox';
import { acquirePublicDownloadDir, classifyStandaloneMedia, exportToFiles, PendingMediaItem,
  saveSingleMediaViaSaveButton } from '../storage/StorageRouter';
import { DeviceRow, friendlyError } from './Presentation';

export function emptyState(): EngineStateSnapshot {
  return {
    nickname: '我的鸿蒙手机', visibility: 'everyone', listen_port: 0, receive_dir: '', free_space_bytes: 0,
    nearby_devices: [], connected_peers: [], ble_peers: [], trusted_peers: [], pending_pairings: [],
    pending_incoming_transfers: [], transfers: []
  };
}

export interface SendResult {
  message: string;
  queued: boolean;
  failures: DeviceRow[];
}

export class AppClient {
  readonly native: NativeZTransferBridge = new NativeZTransferBridge();
  readonly inbox: string;
  downloads: string = '';
  private context: common.UIAbilityContext;
  private sweep: Promise<void> = Promise.resolve();
  private staging: boolean = false;
  private stats: TransferDiagnostics = new TransferDiagnostics();

  setDiagnostics(active: boolean): void {
    if (active) {
      this.stats.begin(Date.now());
    } else {
      this.stats.end();
    }
  }

  sample(state: EngineStateSnapshot): void {
    const rows = this.stats.sample(state, Date.now());
    for (const line of rows) {
      hilog.info(0x5A54, 'ZTransferStats', '%{public}s', line);
    }
  }

  private reportPair(error: string, start: number): void {
    const line = this.stats.connection(error, Date.now() - start);
    if (line) {
      hilog.info(0x5A54, 'ZTransferStats', '%{public}s', line);
    }
  }

  constructor(context: common.UIAbilityContext) {
    this.context = context;
    this.inbox = context.filesDir + '/ZTransferReceived';
  }

  async boot(): Promise<EngineStateSnapshot> {
    let fallback = this.inbox;
    try {
      const downloads = await acquirePublicDownloadDir(this.context);
      if (downloads) {
        fallback = downloads;
        this.downloads = downloads;
      }
    } catch {
      // A missing public grant must not prevent pairing or private receiving.
    }
    const state = await this.native.initAsync(this.context.filesDir + '/ztransfer_data', fallback, '我的鸿蒙手机');
    this.tidy();
    return state;
  }

  async switchDirectory(usePrivate: boolean): Promise<void> {
    const dir = usePrivate ? this.inbox : await acquirePublicDownloadDir(this.context);
    if (!dir) {
      throw new Error('下载目录不可用，已保留原来的接收位置');
    }
    this.native.setReceiveDir(dir);
    if (!usePrivate) {
      this.downloads = dir;
    }
  }

  async scan(): Promise<string> {
    const options: scanBarcode.ScanOptions = {
      scanTypes: [scanCore.ScanType.QR_CODE],
      enableMultiMode: false,
      enableAlbum: true
    };
    try {
      const result: scanBarcode.ScanResult = await scanBarcode.startScanForResult(this.context, options);
      return result.originalValue?.trim() ?? '';
    } catch (err) {
      throw new Error('无法完成扫码，可粘贴电脑端口令连接');
    }
  }

  async selectReceipt(task: LiveTransferView): Promise<PickedFile> {
    if (!task.final_path || task.direction !== 'receive' || task.status !== 'completed' || task.is_folder) {
      throw new Error('这条记录没有可添加的已接收文件');
    }
    return pickReceipt(task.final_path, task.total_bytes, [this.inbox, this.downloads]);
  }

  async export(path: string): Promise<boolean> {
    return exportToFiles(this.context, path);
  }

  async gallery(task: LiveTransferView): Promise<boolean> {
    const media = classifyStandaloneMedia(task.title);
    if (!media || !task.final_path || task.direction !== 'receive' || task.status !== 'completed') {
      throw new Error('没有可保存到相册的文件');
    }
    const item: PendingMediaItem = {
      transferId: task.transfer_id, relativePath: task.title,
      localPath: task.final_path, media: media
    };
    return saveSingleMediaViaSaveButton(this.context, item);
  }

  private async collect(): Promise<void> {
    try {
      const protectedFiles = await this.native.retainedSources();
      await releaseUnusedCopies(this.context.cacheDir, protectedFiles);
    } catch {
      // Skip collection until the next successful foreground refresh.
    }
  }

  tidy(): void {
    if (!this.staging) {
      this.sweep = this.sweep.then(() => this.collect());
    }
  }

  private async authenticate(code: string, remember: boolean): Promise<QrConnectResult> {
    const started = Date.now();
    try {
      // The short-lived code must be consumed before a potentially large
      // system picker grant is materialized. Authenticate without a send.
      const peer = await this.native.pairAndSend(code, [], remember);
      this.reportPair('', started);
      return peer;
    } catch (err) {
      const explanation = err instanceof Error ? err.message : '连接失败';
      this.reportPair(explanation, started);
      throw new Error(explanation);
    }
  }

  // Reserve the cache while resolving system grants and waiting for the
  // native queue to checkpoint each job. Cleanup never races this interval.
  async submit(entries: PickedFile[], peers: DeviceRow[], code: string, remember: boolean,
    onAuthenticated: () => void, job: Preparation): Promise<SendResult> {
    if (this.staging) {
      throw new Error('正在处理之前选择的文件');
    }
    if (code && !code.startsWith('ztransfer://qr/v1?')) {
      throw new Error('请使用 ZTransfer 生成的连接口令');
    }
    if (!code && (peers.length === 0 || entries.length === 0)) {
      throw new Error('请先选择文件与接收设备');
    }
    this.staging = true;
    try {
      const peer: QrConnectResult | undefined = code ? await this.authenticate(code, remember) : undefined;
      if (peer) {
        onAuthenticated();
        if (entries.length === 0) {
          return { queued: false, message: '已认证 ' + peer.peer_nickname, failures: [] };
        }
      }
      await this.sweep;
      const paths = await preparePaths(this.context.cacheDir, entries, [this.inbox, this.downloads], job);
      job.check();
      if (peer) {
        this.native.startSendPaths(peer.host, peer.port, peer.peer_nickname, peer.peer_fingerprint,
          paths, peer.trusted);
        return { queued: true, message: '已加入发送队列', failures: [] };
      }
      const failed: DeviceRow[] = [];
      let reason = '';
      for (const recipient of peers) {
        try {
          this.native.startSendPaths(recipient.host, recipient.port, recipient.nickname, recipient.fingerprint, paths, remember);
        } catch (error) {
          reason = friendlyError(error instanceof Error ? error.message : String(error));
          failed.push(recipient);
        }
      }
      return {
        queued: failed.length < peers.length, failures: failed,
        message: failed.length > 0 ? failed.length.toString() + ' 台设备未提交。' + reason : '已加入发送队列'
      };
    } finally {
      this.staging = false;
      this.tidy();
    }
  }
}
