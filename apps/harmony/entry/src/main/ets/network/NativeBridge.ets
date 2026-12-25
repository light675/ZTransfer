// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Strictly typed ArkTS bridge to `libztransfer_napi.so` (shared Rust core).
 * Runs LAN discovery, 3-tier visibility, SPAKE2 6-digit PIN pairing, mTLS 1.3,
 * 3-tier adaptive Zstd compression, and SQLite WAL resume natively off the UI thread.
 */
import ztransferNative from 'libztransfer_napi.so';
import { fileIo as fs, fileUri } from '@kit.CoreFileKit';

export type VisibilityMode = 'everyone' | 'trusted_only' | 'invisible';

export interface DiscoveredDevice {
  id: string;
  nickname: string;
  host: string;
  port: number;
  trusted: boolean;
  trusted_fingerprint?: string;
  last_seen_unix: number;
}

export interface TrustedPeerView {
  fingerprint: string;
  fingerprint_short: string;
  nickname: string;
  trusted: boolean;
  auto_accept: boolean;
  default_save_dir?: string;
}

export interface TransferPreview {
  summary: string;
  file_count: number;
  total_bytes: number;
}

export interface PendingPairingView {
  session_id: string;
  initiator_nickname: string;
  initiator_fingerprint_short: string;
  preview: TransferPreview;
  expires_at_unix: number;
  attempts_remaining: number;
  state: string;
}

export interface PendingIncomingTransferView {
  request_id: string;
  peer_fingerprint: string;
  peer_nickname: string;
  relative_path: string;
  size_bytes: number;
}

export interface ActiveOutboundPin {
  session_id: string;
  pin_display: string;
  target_nickname: string;
  expires_at_unix: number;
  status: string;
}

export interface LiveTransferView {
  transfer_id: string;
  direction: string;
  title: string;
  committed_bytes: number;
  total_bytes: number;
  bytes_per_sec: number;
  compression_saved_bytes: number;
  status: string;
  final_path?: string;
  last_error?: string;
}

export interface EngineStateSnapshot {
  nickname: string;
  visibility: VisibilityMode;
  listen_port: number;
  receive_dir: string;
  free_space_bytes: number;
  discovery_warning?: string;
  nearby_devices: DiscoveredDevice[];
  trusted_peers: TrustedPeerView[];
  pending_pairings: PendingPairingView[];
  pending_incoming_transfers: PendingIncomingTransferView[];
  active_outbound_pin?: ActiveOutboundPin;
  transfers: LiveTransferView[];
}

interface NativeEnvelope<T> {
  ok: boolean;
  data?: T;
  error?: string;
}

interface InitPayload {
  data_dir: string;
  receive_dir: string;
  nickname: string;
}

interface SubmitPinPayload {
  session_id: string;
  pin: string;
  trust_long_term: boolean;
}

interface DecideTransferPayload {
  request_id: string;
  accept: boolean;
}

interface AutoAcceptPayload {
  fingerprint: string;
  auto_accept: boolean;
  default_save_dir?: string;
}

interface SendPathsPayload {
  host: string;
  port: number;
  target_nickname: string;
  trusted_fp?: string;
  paths: string[];
  trust_long_term: boolean;
}

interface BatchIdResult {
  batch_id: string;
}

function callNative<T>(command: string, payloadJson: string): T {
  if (!ztransferNative || typeof ztransferNative.invoke !== 'function') {
    throw new Error(
      '原生核心库 libztransfer_napi.so 未加载。请先在仓库根目录执行 scripts\\build-harmony-rust-napi.ps1 生成 arm64-v8a / x86_64 动态库，再在 DevEco Studio 重新构建运行。'
    );
  }
  const raw = ztransferNative.invoke(command, payloadJson);
  if (!raw || raw.length === 0) {
    throw new Error(`原生核心返回空响应: ${command}`);
  }
  const parsed = JSON.parse(raw) as NativeEnvelope<T>;
  if (!parsed.ok) {
    throw new Error(parsed.error ?? `Native command failed: ${command}`);
  }
  return parsed.data as T;
}

export class NativeZTransferBridge {
  initNode(dataDir: string, receiveDir: string, nickname: string): EngineStateSnapshot {
    const payload: InitPayload = {
      data_dir: dataDir,
      receive_dir: receiveDir,
      nickname: nickname
    };
    return callNative<EngineStateSnapshot>('init_node', JSON.stringify(payload));
  }

  getState(): EngineStateSnapshot {
    return callNative<EngineStateSnapshot>('get_state', '{}');
  }

  setVisibility(mode: VisibilityMode): void {
    callNative<Object>('set_visibility', mode);
  }

  setNickname(nickname: string): void {
    callNative<Object>('set_nickname', nickname);
  }

  submitPairingPin(sessionId: string, pin: string, trustLongTerm: boolean): void {
    const payload: SubmitPinPayload = {
      session_id: sessionId,
      pin: pin,
      trust_long_term: trustLongTerm
    };
    callNative<Object>('submit_pairing_pin', JSON.stringify(payload));
  }

  rejectPairing(sessionId: string): void {
    callNative<Object>('reject_pairing', sessionId);
  }

  decideIncomingTransfer(requestId: string, accept: boolean): void {
    const payload: DecideTransferPayload = {
      request_id: requestId,
      accept: accept
    };
    callNative<Object>('decide_incoming_transfer', JSON.stringify(payload));
  }

  setPeerAutoAccept(fingerprint: string, autoAccept: boolean): void {
    const payload: AutoAcceptPayload = {
      fingerprint: fingerprint,
      auto_accept: autoAccept
    };
    callNative<Object>('set_peer_auto_accept', JSON.stringify(payload));
  }

  revokePeer(fingerprint: string): void {
    callNative<Object>('revoke_peer', fingerprint);
  }

  startSendPaths(
    host: string,
    port: number,
    targetNickname: string,
    trustedFp: string | undefined,
    paths: string[],
    trustLongTerm: boolean
  ): string {
    const payload: SendPathsPayload = {
      host: host,
      port: port,
      target_nickname: targetNickname,
      trusted_fp: trustedFp,
      paths: paths,
      trust_long_term: trustLongTerm
    };
    const res = callNative<BatchIdResult>('start_send_paths', JSON.stringify(payload));
    return res.batch_id;
  }

  cancelTransfer(transferId: string): void {
    callNative<Object>('cancel_transfer', transferId);
  }
}

/**
 * Convert HarmonyOS picker / Share URIs into filesystem paths readable by native Rust core.
 * If direct sandbox path access is denied (e.g., scoped Gallery URI), streams into app
 * cache directory in bounded 1 MiB chunks so large files never load into RAM.
 */
export async function resolveUrisToSendablePaths(
  cacheDir: string,
  uris: string[]
): Promise<string[]> {
  const out: string[] = [];
  const stageDir = `${cacheDir}/outbound_stage`;
  try {
    if (!fs.accessSync(stageDir)) {
      fs.mkdirSync(stageDir);
    }
  } catch {
    try {
      fs.mkdirSync(stageDir);
    } catch {
      // Directory already exists.
    }
  }

  for (let i = 0; i < uris.length; i++) {
    const uri = uris[i];
    if (!uri.startsWith('file://')) {
      out.push(uri);
      continue;
    }
    const directPath = new fileUri.FileUri(uri).path;
    let directlyReadable = false;
    try {
      directlyReadable = fs.accessSync(directPath);
    } catch {
      directlyReadable = false;
    }
    if (directlyReadable) {
      out.push(directPath);
      continue;
    }

    const decoded = decodeURIComponent(uri);
    const slash = decoded.lastIndexOf('/');
    const baseName = slash >= 0 ? decoded.slice(slash + 1) : `shared_${Date.now()}_${i}`;
    const destPath = `${stageDir}/${baseName}`;

    const src = await fs.open(uri, fs.OpenMode.READ_ONLY);
    const dst = await fs.open(
      destPath,
      fs.OpenMode.CREATE | fs.OpenMode.WRITE_ONLY | fs.OpenMode.TRUNC
    );
    try {
      const buf = new ArrayBuffer(1024 * 1024);
      let offset = 0;
      while (true) {
        const n = await fs.read(src.fd, buf, { offset: offset, length: buf.byteLength });
        if (n <= 0) {
          break;
        }
        await fs.write(dst.fd, buf, { offset: offset, length: n });
        offset += n;
      }
      await fs.fsync(dst.fd);
    } finally {
      await fs.close(src);
      await fs.close(dst);
    }
    out.push(destPath);
  }
  return out;
}
