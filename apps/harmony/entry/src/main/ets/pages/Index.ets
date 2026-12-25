// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { common } from '@kit.AbilityKit';
import { pickFilesToSend, PickedFile } from '../storage/FileChunker';
import {
  acquirePublicDownloadDir,
  classifyStandaloneMedia,
  PendingMediaItem,
  saveSingleMediaViaSaveButton,
  saveStandaloneMediaBatchViaDialog
} from '../storage/StorageRouter';
import {
  ActiveDirectNetworkStatus,
  DirectLinkManager
} from '../network/DirectLinkManager';
import {
  ActiveOutboundPin,
  BleDiscoveredPeer,
  DiscoveredDevice,
  EngineStateSnapshot,
  LiveTransferView,
  NativeZTransferBridge,
  PendingIncomingTransferView,
  PendingPairingView,
  resolveUrisToSendablePaths,
  TrustedPeerView,
  VisibilityMode
} from '../network/NativeBridge';

@Entry
@Component
struct Index {
  @StorageLink('sharedFileUris') @Watch('onSharedUrisUpdated') sharedFileUris: string[] = [];

  @State nickname: string = '我的鸿蒙手机';
  @State visibilityMode: VisibilityMode = 'everyone';
  @State nearbyDevices: DiscoveredDevice[] = [];
  @State blePeers: BleDiscoveredPeer[] = [];
  @State trustedPeers: TrustedPeerView[] = [];
  @State pendingPairings: PendingPairingView[] = [];
  @State pendingIncoming: PendingIncomingTransferView[] = [];
  @State activeOutboundPin: ActiveOutboundPin | undefined = undefined;
  @State transfers: LiveTransferView[] = [];
  @State selectedFiles: PickedFile[] = [];
  @State trustAfterPair: boolean = true;
  @State pinInput: string = '';
  @State pinTrustLongTerm: boolean = true;
  @State showTrustedPanel: boolean = false;
  @State publicDownloadReady: boolean = false;
  @State receiveDirLabel: string = '正在初始化存储目录...';
  @State directNetStatus: ActiveDirectNetworkStatus = {
    active: false,
    role: 'none',
    ssid: '',
    peerNickname: '',
    detail: '',
    bleDiag: '蓝牙初始化中...'
  };
  @State savedGalleryIds: string[] = [];
  @State initError: string = '';
  @State discoveryWarning: string = '';
  @State toastMessage: string = '正在初始化本地加密直传引擎...';

  private bridge: NativeZTransferBridge = new NativeZTransferBridge();
  private directLink: DirectLinkManager | undefined = undefined;
  private pollTimerId: number = -1;
  private cacheDir: string = '';
  private promptedMediaIds: Set<string> = new Set<string>();
  private mediaDialogBusy: boolean = false;
  private pendingBleSendPaths: string[] = [];
  private pendingBlePeerFp: string = '';
  private pendingBlePeerNick: string = '';

  aboutToAppear(): void {
    this.initEngine();
    this.onSharedUrisUpdated();
  }

  aboutToDisappear(): void {
    if (this.pollTimerId >= 0) {
      clearInterval(this.pollTimerId);
      this.pollTimerId = -1;
    }
    if (this.directLink) {
      this.directLink.stop();
    }
  }

  private initEngine(): void {
    this.initError = '';
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      if (!ctx || !ctx.filesDir) {
        throw new Error('无法获取应用沙箱目录 filesDir');
      }
      const filesDir = ctx.filesDir;
      this.cacheDir = ctx.cacheDir;
      const dataDir = `${filesDir}/ztransfer_data`;
      const recvDir = `${filesDir}/ZTransferReceived`;
      const snap = this.bridge.initNode(dataDir, recvDir, this.nickname);
      this.applySnapshot(snap);
      this.receiveDirLabel = '应用沙箱（点击右侧按钮切换至文件管理 Download 目录）';
      this.toastMessage = '就绪 · 局域网 + 蓝牙临时直连 mTLS 1.3 加密传输';

      if (!this.directLink) {
        this.directLink = new DirectLinkManager(
          this.bridge,
          (status: ActiveDirectNetworkStatus, toast?: string, refreshNow?: boolean) => {
            this.directNetStatus = status;
            if (toast) {
              this.toastMessage = toast;
            }
            if (refreshNow) {
              this.refreshState();
            }
          }
        );
        this.directLink.start(ctx, this.visibilityMode);
      }

      if (this.pollTimerId < 0) {
        this.pollTimerId = setInterval(() => {
          this.refreshState();
        }, 1000);
      }

      // Automatically link system File Manager Download/<bundleName>/ folder (no restricted perms)
      this.linkPublicDownloadFolder(false);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.initError = msg;
      this.toastMessage = `初始化失败：${msg}`;
    }
  }

  private async linkPublicDownloadFolder(showToast: boolean): Promise<void> {
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      const publicPath = await acquirePublicDownloadDir(ctx);
      if (publicPath) {
        this.bridge.setReceiveDir(publicPath);
        this.publicDownloadReady = true;
        this.receiveDirLabel = '文件管理 → Download → org.ztransfer.harmony（单张图片/视频自动存相册 ZTransfer）';
        if (showToast) {
          this.toastMessage = '已连接系统「文件管理 → Download」专属文件夹';
        }
      }
    } catch (err) {
      if (showToast) {
        this.toastMessage = `连接下载目录失败：${err instanceof Error ? err.message : String(err)}`;
      }
    }
  }

  private refreshState(): void {
    try {
      const snap = this.bridge.getState();
      this.applySnapshot(snap);
      this.checkAndRouteCompletedMedia(snap.transfers);
      this.maybeTriggerQueuedBleSend(snap.nearby_devices);
    } catch {
      // Ignore transient poll errors before init completes.
    }
  }

  private applySnapshot(snap: EngineStateSnapshot): void {
    this.visibilityMode = snap.visibility;
    this.discoveryWarning = snap.discovery_warning ?? '';
    this.nearbyDevices = snap.nearby_devices;
    this.blePeers = snap.ble_peers ?? [];
    this.trustedPeers = snap.trusted_peers;
    this.pendingPairings = snap.pending_pairings;
    this.pendingIncoming = snap.pending_incoming_transfers;
    this.activeOutboundPin = snap.active_outbound_pin;
    this.transfers = snap.transfers;
  }

  /**
   * When HarmonyOS hosted a temporary P2P group for a BLE-initiated send and the peer
   * joins the temporary Wi-Fi subnet, LAN discovery spots the peer immediately and starts
   * the queued mTLS 1.3 upload automatically!
   */
  private maybeTriggerQueuedBleSend(devices: DiscoveredDevice[]): void {
    if (this.pendingBleSendPaths.length === 0) {
      return;
    }
    const target = devices.find(
      (d: DiscoveredDevice) =>
        (this.pendingBlePeerFp.length > 0 && d.trusted_fingerprint === this.pendingBlePeerFp) ||
        d.nickname === this.pendingBlePeerNick
    );
    if (!target) {
      return;
    }
    const paths = [...this.pendingBleSendPaths];
    this.pendingBleSendPaths = [];
    try {
      this.bridge.startSendPaths(
        target.host,
        target.port,
        target.nickname,
        target.trusted_fingerprint,
        paths,
        this.trustAfterPair
      );
      this.toastMessage = `对端已接入临时直连热点，正在加密传输给「${target.nickname}」...`;
    } catch (err) {
      this.toastMessage = `临时直连发送启动失败：${err instanceof Error ? err.message : String(err)}`;
    }
  }

  /**
   * Option A smart media router:
   * Automatically routes completed standalone images/videos (not inside folder transfers)
   * into HarmonyOS Gallery -> 来源相册 -> ZTransfer via `showAssetsCreationDialog`.
   */
  private checkAndRouteCompletedMedia(transfers: LiveTransferView[]): void {
    if (this.mediaDialogBusy) {
      return;
    }
    const batch: PendingMediaItem[] = [];
    for (let i = 0; i < transfers.length; i++) {
      const tx = transfers[i];
      if (
        tx.direction !== 'receive' ||
        tx.status !== 'completed' ||
        !tx.final_path ||
        this.promptedMediaIds.has(tx.transfer_id) ||
        this.savedGalleryIds.includes(tx.transfer_id)
      ) {
        continue;
      }
      const media = classifyStandaloneMedia(tx.title);
      if (media) {
        this.promptedMediaIds.add(tx.transfer_id);
        batch.push({
          transferId: tx.transfer_id,
          relativePath: tx.title,
          localPath: tx.final_path,
          media: media
        });
      }
    }
    if (batch.length === 0) {
      return;
    }

    this.mediaDialogBusy = true;
    const ctx = getContext(this) as common.UIAbilityContext;
    saveStandaloneMediaBatchViaDialog(ctx, batch)
      .then((saved: string[]) => {
        if (saved.length > 0) {
          this.savedGalleryIds = [...this.savedGalleryIds, ...saved];
          this.toastMessage = `已将 ${saved.length} 个图片/视频保存至系统相册（来源相册：ZTransfer）`;
        } else {
          this.toastMessage = '已取消保存至相册，文件已安全保留在文件管理 Download 目录';
        }
      })
      .catch((err: Object) => {
        this.toastMessage = `写入相册失败（文件已保留在下载目录）：${String(err)}`;
      })
      .finally(() => {
        this.mediaDialogBusy = false;
      });
  }

  private onSharedUrisUpdated(): void {
    if (!this.sharedFileUris || this.sharedFileUris.length === 0) {
      return;
    }
    const merged: PickedFile[] = [...this.selectedFiles];
    for (let i = 0; i < this.sharedFileUris.length; i++) {
      const uri = this.sharedFileUris[i];
      if (!merged.some((f: PickedFile) => f.uri === uri)) {
        const decoded = decodeURIComponent(uri);
        const slash = decoded.lastIndexOf('/');
        const name = slash >= 0 ? decoded.slice(slash + 1) : decoded;
        const item: PickedFile = { uri: uri, fileName: name };
        merged.push(item);
      }
    }
    this.selectedFiles = merged;
    this.toastMessage = `已通过系统分享导入 ${this.sharedFileUris.length} 个文件，点击下方设备即可发送`;
    AppStorage.setOrCreate<string[]>('sharedFileUris', []);
  }

  private async sendToDevice(dev: DiscoveredDevice): Promise<void> {
    if (this.selectedFiles.length === 0) {
      this.toastMessage = '请先选择文件或从相册/文件管理器分享进来';
      return;
    }
    try {
      const uris: string[] = this.selectedFiles.map((f: PickedFile) => f.uri);
      const localPaths = await resolveUrisToSendablePaths(this.cacheDir, uris);
      this.bridge.startSendPaths(
        dev.host,
        dev.port,
        dev.nickname,
        dev.trusted_fingerprint,
        localPaths,
        this.trustAfterPair
      );
      this.selectedFiles = [];
      this.toastMessage = dev.trusted
        ? `已向已信任设备「${dev.nickname}」发起加密传输`
        : `已向「${dev.nickname}」发起连接，请在对方输入 6 位配对码`;
      this.refreshState();
    } catch (err) {
      this.toastMessage = `发送失败：${String(err)}`;
    }
  }

  private async sendToBlePeer(peer: BleDiscoveredPeer): Promise<void> {
    if (this.selectedFiles.length === 0) {
      this.toastMessage = '请先选择文件或从相册/文件管理器分享进来';
      return;
    }
    if (!this.directLink) {
      this.toastMessage = '蓝牙直连服务未就绪';
      return;
    }
    try {
      const uris: string[] = this.selectedFiles.map((f: PickedFile) => f.uri);
      const localPaths = await resolveUrisToSendablePaths(this.cacheDir, uris);
      const summary = this.selectedFiles.length === 1
        ? this.selectedFiles[0].fileName
        : `${this.selectedFiles.length} 个文件`;
      this.pendingBleSendPaths = localPaths;
      this.pendingBlePeerFp = peer.trusted_fingerprint ?? '';
      this.pendingBlePeerNick = peer.nickname;
      await this.directLink.initiateBleDirectSend(peer, localPaths, summary, this.trustAfterPair);
      this.selectedFiles = [];
      this.refreshState();
    } catch (err) {
      this.pendingBleSendPaths = [];
      this.toastMessage = `蓝牙临时组网失败：${err instanceof Error ? err.message : String(err)}`;
    }
  }

  private formatBytes(bytes: number): string {
    const units = ['B', 'KiB', 'MiB', 'GiB'];
    let i = 0;
    let val = bytes;
    while (val >= 1024 && i < units.length - 1) {
      val /= 1024;
      i++;
    }
    return `${val.toFixed(i === 0 ? 0 : 2)} ${units[i]}`;
  }

  private isPendingManualGallerySave(tx: LiveTransferView): boolean {
    if (
      tx.direction !== 'receive' ||
      tx.status !== 'completed' ||
      !tx.final_path ||
      this.savedGalleryIds.includes(tx.transfer_id)
    ) {
      return false;
    }
    return classifyStandaloneMedia(tx.title) !== undefined;
  }

  build() {
    Scroll() {
      Column({ space: 12 }) {
        // Header: Nickname + Visibility Mode + Trusted Devices button
        Column({ space: 10 }) {
          Row({ space: 8 }) {
            Text('Z')
              .width(34)
              .height(34)
              .textAlign(TextAlign.Center)
              .fontSize(18)
              .fontWeight(FontWeight.Bold)
              .fontColor('#FFFFFF')
              .backgroundColor('#2F81F7')
              .borderRadius(8)
            TextInput({ text: this.nickname, placeholder: '本机昵称' })
              .layoutWeight(1)
              .backgroundColor('#0D1117')
              .fontColor('#EEF3F8')
              .onSubmit(() => {
                try {
                  this.bridge.setNickname(this.nickname);
                  if (this.directLink) {
                    this.directLink.refreshAdvertisingPayload();
                  }
                  this.toastMessage = `已更新设备昵称：${this.nickname}`;
                } catch {
                  // Ignore before init
                }
              })
              .onChange((v: string) => {
                this.nickname = v;
              })
            Button(`信任(${this.trustedPeers.length})`)
              .fontSize(12)
              .backgroundColor('#1C2531')
              .onClick(() => {
                this.showTrustedPanel = !this.showTrustedPanel;
              })
          }
          .width('100%')

          Row({ space: 6 }) {
            Button('所有人可见')
              .layoutWeight(1)
              .fontSize(12)
              .backgroundColor(this.visibilityMode === 'everyone' ? '#2F81F7' : '#1C2531')
              .onClick(() => {
                try {
                  this.bridge.setVisibility('everyone');
                  this.visibilityMode = 'everyone';
                  if (this.directLink) {
                    this.directLink.updateVisibilityAdvertising('everyone');
                  }
                  this.toastMessage = '可见性：所有人可见';
                } catch (e) {
                  this.toastMessage = `切换可见性失败：${e instanceof Error ? e.message : String(e)}`;
                }
              })
            Button('仅信任设备')
              .layoutWeight(1)
              .fontSize(12)
              .backgroundColor(this.visibilityMode === 'trusted_only' ? '#2F81F7' : '#1C2531')
              .onClick(() => {
                try {
                  this.bridge.setVisibility('trusted_only');
                  this.visibilityMode = 'trusted_only';
                  if (this.directLink) {
                    this.directLink.updateVisibilityAdvertising('trusted_only');
                  }
                  this.toastMessage = '可见性：仅已信任设备可见';
                } catch (e) {
                  this.toastMessage = `切换可见性失败：${e instanceof Error ? e.message : String(e)}`;
                }
              })
            Button('不可见')
              .layoutWeight(1)
              .fontSize(12)
              .backgroundColor(this.visibilityMode === 'invisible' ? '#2F81F7' : '#1C2531')
              .onClick(() => {
                try {
                  this.bridge.setVisibility('invisible');
                  this.visibilityMode = 'invisible';
                  if (this.directLink) {
                    this.directLink.updateVisibilityAdvertising('invisible');
                  }
                  this.toastMessage = '可见性：不可见（仍可主动发送）';
                } catch (e) {
                  this.toastMessage = `切换可见性失败：${e instanceof Error ? e.message : String(e)}`;
                }
              })
          }
          .width('100%')

          Row({ space: 8 }) {
            Text(this.receiveDirLabel)
              .fontSize(11)
              .fontColor(this.publicDownloadReady ? '#56D364' : '#8B9BB0')
              .layoutWeight(1)
            if (!this.publicDownloadReady) {
              Button('连接下载目录')
                .fontSize(11)
                .backgroundColor('#1C2531')
                .onClick(() => {
                  this.linkPublicDownloadFolder(true);
                })
            }
          }
          .width('100%')
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        // Prominent top diagnostic error card when native init fails
        if (this.initError.length > 0) {
          Column({ space: 8 }) {
            Text('初始化失败（诊断详情）')
              .fontSize(14)
              .fontWeight(FontWeight.Bold)
              .fontColor('#FF7B72')
              .width('100%')
            Text(this.initError)
              .fontSize(12)
              .fontColor('#FFD8D5')
              .width('100%')
            Button('重试初始化')
              .fontSize(12)
              .backgroundColor('#2F81F7')
              .onClick(() => {
                this.initEngine();
              })
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#3A1D1F')
        }

        if (this.discoveryWarning.length > 0) {
          Column({ space: 4 }) {
            Text(`局域网发现警告：${this.discoveryWarning}`)
              .fontSize(12)
              .fontColor('#F2CC60')
              .width('100%')
          }
          .width('100%')
          .padding(10)
          .borderRadius(10)
          .backgroundColor('#2E2614')
        }

        // Active temporary Wi-Fi Direct / P2P network banner
        if (this.directNetStatus.active) {
          Row({ space: 8 }) {
            Column({ space: 3 }) {
              Text('无局域网临时直连已激活')
                .fontSize(13)
                .fontWeight(FontWeight.Bold)
                .fontColor('#56D364')
              Text(this.directNetStatus.detail)
                .fontSize(11)
                .fontColor('#D0E6D5')
            }
            .layoutWeight(1)
            .alignItems(HorizontalAlign.Start)

            Button('关闭直连')
              .fontSize(12)
              .backgroundColor('#3A1D1F')
              .fontColor('#FF7B72')
              .onClick(() => {
                if (this.directLink) {
                  this.directLink.teardownTemporaryNetwork();
                }
              })
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#132A1B')
        }

        // Active Outbound 6-Digit PIN Card (Initiator - both LAN and BLE)
        if (this.activeOutboundPin) {
          Column({ space: 6 }) {
            Text(`请在「${this.activeOutboundPin.target_nickname}」输入 6 位配对码`)
              .fontSize(14)
              .fontColor('#EEF3F8')
            Text(this.activeOutboundPin.pin_display)
              .fontSize(34)
              .fontWeight(FontWeight.Bold)
              .letterSpacing(6)
              .fontColor('#FFFFFF')
              .padding({ left: 16, right: 16, top: 8, bottom: 8 })
              .backgroundColor('#0D1117')
              .borderRadius(10)
            Row({ space: 10 }) {
              Text('2 分钟内有效 · 输错 5 次作废')
                .fontSize(11)
                .fontColor('#8B9BB0')
                .layoutWeight(1)
              Button('取消发送')
                .fontSize(12)
                .backgroundColor('#3A1D1F')
                .fontColor('#FF7B72')
                .onClick(() => {
                  try {
                    this.bridge.cancelOutboundPairing();
                  } catch {
                    // Ignore
                  }
                  if (this.directLink) {
                    this.directLink.teardownTemporaryNetwork();
                  }
                  this.pendingBleSendPaths = [];
                  this.toastMessage = '已取消当前发送请求';
                  this.refreshState();
                })
            }
            .width('100%')
          }
          .width('100%')
          .padding(14)
          .borderRadius(12)
          .backgroundColor('#17263A')
        }

        // Incoming 6-Digit PIN Entry Prompts (Receiver - unified LAN + BLE, single-focus mutual exclusion)
        ForEach(this.pendingPairings, (p: PendingPairingView) => {
          if (this.activeOutboundPin) {
            Column({ space: 8 }) {
              Text(`「${p.initiator_nickname}」也向你发起了连接请求`)
                .fontSize(13)
                .fontColor('#EEF3F8')
                .width('100%')
              Row({ space: 8 }) {
                Button('取消我的发送，改为接收')
                  .layoutWeight(1)
                  .fontSize(12)
                  .backgroundColor('#2F81F7')
                  .onClick(() => {
                    try {
                      this.bridge.cancelOutboundPairing();
                    } catch {
                      // Ignore
                    }
                    if (this.directLink) {
                      this.directLink.teardownTemporaryNetwork();
                    }
                    this.pendingBleSendPaths = [];
                    this.refreshState();
                  })
                Button('拒绝对方')
                  .fontSize(12)
                  .backgroundColor('#3A1D1F')
                  .fontColor('#FF7B72')
                  .onClick(async () => {
                    if (p.session_id.startsWith('ble-') && this.directLink) {
                      await this.directLink.rejectIncomingBlePin(p.session_id);
                    } else {
                      this.bridge.rejectPairing(p.session_id);
                    }
                    this.toastMessage = '已拒绝对方配对请求';
                    this.refreshState();
                  })
              }
              .width('100%')
            }
            .width('100%')
            .padding(12)
            .borderRadius(12)
            .backgroundColor('#1C2531')
          } else {
            Column({ space: 8 }) {
              Text(`${p.session_id.startsWith('ble-') ? '[蓝牙直连] ' : ''}「${p.initiator_nickname}」请求连接：${p.preview.summary || '文件'} (${this.formatBytes(p.preview.total_bytes)})`)
                .fontSize(14)
                .fontWeight(FontWeight.Medium)
                .fontColor('#EEF3F8')
              TextInput({ placeholder: '输入对方显示的 6 位数字配对码', text: this.pinInput })
                .type(InputType.Number)
                .maxLength(6)
                .backgroundColor('#0D1117')
                .fontColor('#FFFFFF')
                .onChange((v: string) => {
                  this.pinInput = v;
                })
              Row({ space: 8 }) {
                Toggle({ type: ToggleType.Switch, isOn: this.pinTrustLongTerm })
                  .onChange((on: boolean) => {
                    this.pinTrustLongTerm = on;
                  })
                Text('长期信任此设备（下次免输码）')
                  .fontSize(12)
                  .fontColor('#8B9BB0')
              }
              Row({ space: 10 }) {
                Button('确认连接')
                  .layoutWeight(1)
                  .backgroundColor('#2F81F7')
                  .onClick(async () => {
                    try {
                      if (p.session_id.startsWith('ble-') && this.directLink) {
                        await this.directLink.submitIncomingBlePin(p.session_id, this.pinInput, this.pinTrustLongTerm);
                      } else {
                        this.bridge.submitPairingPin(p.session_id, this.pinInput, this.pinTrustLongTerm);
                      }
                      this.pinInput = '';
                      this.toastMessage = '已提交 6 位配对码，正在完成加密核验...';
                      this.refreshState();
                    } catch (e) {
                      this.toastMessage = `配对码校验失败：${e instanceof Error ? e.message : String(e)}`;
                    }
                  })
                Button('拒绝')
                  .backgroundColor('#3A1D1F')
                  .fontColor('#FF7B72')
                  .onClick(async () => {
                    try {
                      if (p.session_id.startsWith('ble-') && this.directLink) {
                        await this.directLink.rejectIncomingBlePin(p.session_id);
                      } else {
                        this.bridge.rejectPairing(p.session_id);
                      }
                    } catch {
                      // Ignore
                    }
                    this.toastMessage = '已拒绝配对请求';
                    this.refreshState();
                  })
              }
              .width('100%')
            }
            .width('100%')
            .padding(12)
            .borderRadius(12)
            .backgroundColor('#1C2531')
          }
        }, (p: PendingPairingView) => p.session_id)

        // Incoming Transfer Confirmation Cards (Receiver)
        ForEach(this.pendingIncoming, (req: PendingIncomingTransferView) => {
          Column({ space: 8 }) {
            Text(`「${req.peer_nickname}」发来：${req.relative_path} (${this.formatBytes(req.size_bytes)})`)
              .fontSize(14)
              .fontColor('#EEF3F8')
            Row({ space: 10 }) {
              Button('确认接收')
                .layoutWeight(1)
                .backgroundColor('#2EA043')
                .onClick(() => {
                  this.bridge.decideIncomingTransfer(req.request_id, true);
                  this.toastMessage = `已同意接收 ${req.relative_path}`;
                  this.refreshState();
                })
              Button('拒绝')
                .backgroundColor('#3A1D1F')
                .fontColor('#FF7B72')
                .onClick(() => {
                  this.bridge.decideIncomingTransfer(req.request_id, false);
                  this.toastMessage = `已拒绝接收 ${req.relative_path}`;
                  this.refreshState();
                })
            }
            .width('100%')
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#1C2531')
        }, (r: PendingIncomingTransferView) => r.request_id)

        // Trusted Devices Management Drawer
        if (this.showTrustedPanel) {
          Column({ space: 8 }) {
            Text('已信任设备管理')
              .fontSize(15)
              .fontWeight(FontWeight.Medium)
              .fontColor('#EEF3F8')
            if (this.trustedPeers.length === 0) {
              Text('暂无已信任设备')
                .fontSize(12)
                .fontColor('#8B9BB0')
            }
            ForEach(this.trustedPeers, (peer: TrustedPeerView) => {
              Row({ space: 8 }) {
                Column({ space: 4 }) {
                  Text(peer.nickname)
                    .fontSize(14)
                    .fontColor('#EEF3F8')
                  Row({ space: 6 }) {
                    Toggle({ type: ToggleType.Switch, isOn: peer.auto_accept })
                      .onChange((on: boolean) => {
                        this.bridge.setPeerAutoAccept(peer.fingerprint, on);
                        this.refreshState();
                      })
                    Text('免确认自动保存')
                      .fontSize(11)
                      .fontColor('#8B9BB0')
                  }
                }
                .layoutWeight(1)
                .alignItems(HorizontalAlign.Start)
                Button('取消信任')
                  .fontSize(12)
                  .backgroundColor('#3A1D1F')
                  .fontColor('#FF7B72')
                  .onClick(() => {
                    this.bridge.revokePeer(peer.fingerprint);
                    this.refreshState();
                  })
              }
              .width('100%')
              .padding(8)
              .borderRadius(8)
              .backgroundColor('#1C2531')
            }, (peer: TrustedPeerView) => peer.fingerprint)
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#161D26')
        }

        // Send File Card (Picker + System Share)
        Column({ space: 10 }) {
          Row({ space: 8 }) {
            Text('发送文件（或从相册/文件管理直接分享）')
              .fontSize(14)
              .fontWeight(FontWeight.Medium)
              .fontColor('#EEF3F8')
              .layoutWeight(1)
            if (this.selectedFiles.length > 0) {
              Button('清空')
                .fontSize(12)
                .backgroundColor('#1C2531')
                .onClick(() => {
                  this.selectedFiles = [];
                })
            }
          }
          .width('100%')

          Button('选择文件')
            .width('100%')
            .backgroundColor('#2F81F7')
            .onClick(async () => {
              try {
                const picked = await pickFilesToSend();
                if (picked.length > 0) {
                  this.selectedFiles = [...this.selectedFiles, ...picked];
                  this.toastMessage = `已选 ${this.selectedFiles.length} 个文件，点击下方附近设备即可发送`;
                }
              } catch (e) {
                this.toastMessage = `选择文件取消：${String(e)}`;
              }
            })

          ForEach(this.selectedFiles, (item: PickedFile) => {
            Text(`• ${item.fileName}`)
              .fontSize(12)
              .fontColor('#79C0FF')
              .width('100%')
          }, (item: PickedFile) => item.uri)

          Row({ space: 8 }) {
            Toggle({ type: ToggleType.Switch, isOn: this.trustAfterPair })
              .onChange((on: boolean) => {
                this.trustAfterPair = on;
              })
            Text('首次配对后长期信任目标设备')
              .fontSize(12)
              .fontColor('#8B9BB0')
          }
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        // Nearby Devices (LAN + Bluetooth Direct-Link)
        Column({ space: 8 }) {
          Text('附近设备（局域网自动发现）')
            .fontSize(14)
            .fontWeight(FontWeight.Medium)
            .fontColor('#EEF3F8')
            .width('100%')
          if (this.nearbyDevices.length === 0) {
            Text('正在局域网搜索附近设备（校园网隔离时请使用下方蓝牙临时直连）...')
              .fontSize(12)
              .fontColor('#8B9BB0')
              .width('100%')
          }
          ForEach(this.nearbyDevices, (dev: DiscoveredDevice) => {
            Row({ space: 10 }) {
              Column({ space: 3 }) {
                Text(dev.nickname)
                  .fontSize(15)
                  .fontWeight(FontWeight.Medium)
                  .fontColor('#EEF3F8')
                Text(dev.trusted ? '局域网 · 已长期信任 · 免输 6 位码' : '局域网 · 需 6 位配对码确认')
                  .fontSize(11)
                  .fontColor(dev.trusted ? '#56D364' : '#79C0FF')
              }
              .layoutWeight(1)
              .alignItems(HorizontalAlign.Start)

              Button('发送')
                .fontSize(13)
                .backgroundColor('#2F81F7')
                .onClick(() => {
                  this.sendToDevice(dev);
                })
            }
            .width('100%')
            .padding(10)
            .borderRadius(10)
            .backgroundColor('#1C2531')
          }, (dev: DiscoveredDevice) => dev.id)

          Text('附近蓝牙设备（无需局域网 · 自动建临时热点直传）')
            .fontSize(13)
            .fontWeight(FontWeight.Medium)
            .fontColor('#79C0FF')
            .width('100%')
            .margin({ top: 6 })
          Text(`蓝牙状态：${this.directNetStatus.bleDiag}`)
            .fontSize(11)
            .fontColor('#8B9BB0')
            .width('100%')
          if (this.blePeers.length === 0) {
            Text('正在扫描附近 ZTransfer 蓝牙信标（请确保双方均已开启蓝牙）...')
              .fontSize(11)
              .fontColor('#8B9BB0')
              .width('100%')
          }
          ForEach(this.blePeers, (peer: BleDiscoveredPeer) => {
            Row({ space: 10 }) {
              Column({ space: 3 }) {
                Text(peer.nickname)
                  .fontSize(15)
                  .fontWeight(FontWeight.Medium)
                  .fontColor('#EEF3F8')
                Text(peer.trusted ? '蓝牙临时直连 · 已信任 · 免输码' : '蓝牙临时直连 · 6 位配对码组网')
                  .fontSize(11)
                  .fontColor(peer.trusted ? '#56D364' : '#D2A8FF')
              }
              .layoutWeight(1)
              .alignItems(HorizontalAlign.Start)

              Button('直连发送')
                .fontSize(12)
                .backgroundColor('#8957E5')
                .onClick(() => {
                  this.sendToBlePeer(peer);
                })
            }
            .width('100%')
            .padding(10)
            .borderRadius(10)
            .backgroundColor('#1F1D30')
          }, (peer: BleDiscoveredPeer) => peer.id)
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        // Live Transfer Tasks
        Column({ space: 8 }) {
          Text('传输任务')
            .fontSize(14)
            .fontWeight(FontWeight.Medium)
            .fontColor('#EEF3F8')
            .width('100%')
          if (this.transfers.length === 0) {
            Text('暂无传输任务')
              .fontSize(12)
              .fontColor('#8B9BB0')
              .width('100%')
          }
          ForEach(this.transfers, (tx: LiveTransferView) => {
            Column({ space: 6 }) {
              Row() {
                Text(`${tx.direction === 'upload' ? '发' : '收'} · ${tx.title}`)
                  .fontSize(13)
                  .fontColor('#EEF3F8')
                  .layoutWeight(1)
                Text(this.savedGalleryIds.includes(tx.transfer_id) ? '已存相册(ZTransfer)' : tx.status)
                  .fontSize(11)
                  .fontColor(this.savedGalleryIds.includes(tx.transfer_id) ? '#56D364' : '#8B9BB0')
              }
              .width('100%')
              Progress({
                value: tx.total_bytes > 0 ? Math.min(100, (tx.committed_bytes / tx.total_bytes) * 100) : 100,
                total: 100,
                type: ProgressType.Linear
              })
                .width('100%')
              Row({ space: 8 }) {
                Text(`${this.formatBytes(tx.committed_bytes)} / ${this.formatBytes(tx.total_bytes)}${tx.compression_saved_bytes > 1024 ? ' · 压缩省 ' + this.formatBytes(tx.compression_saved_bytes) : ''}`)
                  .fontSize(11)
                  .fontColor('#8B9BB0')
                  .layoutWeight(1)

                if (this.isPendingManualGallerySave(tx) && tx.final_path) {
                  SaveButton({
                    icon: SaveIconStyle.FULL_FILLED,
                    text: SaveDescription.SAVE_TO_GALLERY,
                    buttonType: ButtonType.Capsule
                  })
                    .height(28)
                    .fontSize(11)
                    .onClick(async (_event: ClickEvent, result: SaveButtonOnClickResult) => {
                      if (result === SaveButtonOnClickResult.SUCCESS && tx.final_path) {
                        const media = classifyStandaloneMedia(tx.title);
                        if (media) {
                          try {
                            const ctx = getContext(this) as common.UIAbilityContext;
                            const ok = await saveSingleMediaViaSaveButton(ctx, {
                              transferId: tx.transfer_id,
                              relativePath: tx.title,
                              localPath: tx.final_path,
                              media: media
                            });
                            if (ok) {
                              this.savedGalleryIds = [...this.savedGalleryIds, tx.transfer_id];
                              this.toastMessage = `已保存「${tx.title}」到系统相册（来源相册：ZTransfer）`;
                            }
                          } catch (err) {
                            this.toastMessage = `保存相册失败：${String(err)}`;
                          }
                        }
                      }
                    })
                }
              }
              .width('100%')
            }
            .width('100%')
            .padding(10)
            .borderRadius(10)
            .backgroundColor('#1C2531')
          }, (tx: LiveTransferView) => tx.transfer_id)
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        Text(this.toastMessage)
          .fontSize(12)
          .fontColor('#79C0FF')
          .width('100%')
          .padding(10)
          .borderRadius(8)
          .backgroundColor('#121920')
      }
      .padding(14)
      .width('100%')
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#0E1318')
  }
}
