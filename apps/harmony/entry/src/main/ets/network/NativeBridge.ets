// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Strictly typed ArkTS wrapper for `libztransfer_napi.so` (shared Rust core).
 * Background mTLS server, LAN discovery, and transfer I/O run on a native Tokio
 * multi-thread runtime; `initNode` / `getState` execute brief synchronous FFI calls.
 */
import ztransferNative from 'libztransfer_napi.so';
import { fileIo as fs, fileUri } from '@kit.CoreFileKit';

export type VisibilityMode = 'everyone' | 'trusted_only' | 'invisible';
export type DirectApRole = 'initiator_hosts' | 'receiver_hosts';

export interface DiscoveredDevice {
  id: string;
  nickname: string;
  host: string;
  port: number;
  trusted: boolean;
  trusted_fingerprint?: string;
  last_seen_unix: number;
}

export interface BleDeviceInfo {
  v: number;
  ephemeral_id: string;
  mode: VisibilityMode;
  nickname?: string;
  can_host_ap: boolean;
  can_join_ap: boolean;
  https_port: number;
  trust_tags: string[];
}

export interface BleDiscoveredPeer {
  id: string;
  ble_address: string;
  nickname: string;
  rssi_dbm: number;
  trusted: boolean;
  trusted_fingerprint?: string;
  can_host_ap: boolean;
  can_join_ap: boolean;
  has_pending_offer?: boolean;
  https_port: number;
  last_seen_unix: number;
}

export interface DirectApCredentials {
  role: DirectApRole;
  ssid: string;
  passphrase: string;
  host_ip: string;
  https_port: number;
  sender_fingerprint: string;
  expires_at_unix: number;
}

export interface TempApIdentity {
  ssid: string;
  passphrase: string;
}

export interface BleStartPinOfferResult {
  session_id: string;
  pin_display: string;
  packet: Record<string, Object>;
}

export interface DirectLinkActionResult {
  action: string;
  session_id?: string;
  peer_fingerprint?: string;
  peer_nickname?: string;
  reason?: string;
  initiator_can_host_ap?: boolean;
  packet?: Record<string, Object>;
  reply_packet?: Record<string, Object>;
  creds?: DirectApCredentials;
  pending?: PendingPairingView;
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
  ble_peers: BleDiscoveredPeer[];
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

interface SetReceiveDirResult {
  receive_dir: string;
  free_space_bytes: number;
}

interface BleLocalInfoPayload {
  can_host_ap: boolean;
  can_join_ap: boolean;
}

interface BleEvalPeerPayload {
  info: BleDeviceInfo;
  ble_address: string;
  rssi_dbm: number;
}

interface BleIngestMfrPayload {
  mfr_hex: string;
  ble_address: string;
  rssi_dbm: number;
}

interface BleMfrBeaconResult {
  mfr_hex?: string;
}

interface BleBuildCredsPayload {
  role: DirectApRole;
  ssid: string;
  passphrase: string;
  host_ip: string;
}

interface BleTrustedOfferPayload {
  trusted_peer_fp: string;
  hosted_creds?: DirectApCredentials;
}

interface BleStartPinOfferPayload {
  target_nickname: string;
  summary: string;
  file_count: number;
  total_bytes: number;
  hosted_creds?: DirectApCredentials;
  trust_long_term: boolean;
}

interface BleSubmitPinPayload {
  session_id: string;
  pin: string;
  trust_long_term: boolean;
  role_swap_creds?: DirectApCredentials;
}

interface BleRoleSwapReplyPayload {
  session_id: string;
  hosted_creds: DirectApCredentials;
}

interface PublishPullOffersPayload {
  receiver_fp: string;
  paths: string[];
}

interface StartDirectPullPayload {
  host: string;
  port: number;
  peer_fp: string;
  peer_nickname: string;
}

interface NeedsRoleSwapResult {
  needs_role_swap: boolean;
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

  setReceiveDir(dirPath: string): SetReceiveDirResult {
    return callNative<SetReceiveDirResult>('set_receive_dir', dirPath);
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

  cancelOutboundPairing(): void {
    callNative<Object>('cancel_outbound_pairing', '{}');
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

  publishPullOffers(receiverFp: string, paths: string[]): string {
    const payload: PublishPullOffersPayload = {
      receiver_fp: receiverFp,
      paths: paths
    };
    const res = callNative<BatchIdResult>('publish_pull_offers', JSON.stringify(payload));
    return res.batch_id;
  }

  startDirectPullWatcher(host: string, port: number, peerFp: string, peerNickname: string): void {
    const payload: StartDirectPullPayload = {
      host: host,
      port: port,
      peer_fp: peerFp,
      peer_nickname: peerNickname
    };
    callNative<Object>('start_direct_pull_watcher', JSON.stringify(payload));
  }

  stopDirectPullWatcher(): void {
    callNative<Object>('stop_direct_pull_watcher', '{}');
  }

  cancelTransfer(transferId: string): void {
    callNative<Object>('cancel_transfer', transferId);
  }

  bleLocalInfo(canHostAp: boolean, canJoinAp: boolean): BleDeviceInfo | undefined {
    const payload: BleLocalInfoPayload = {
      can_host_ap: canHostAp,
      can_join_ap: canJoinAp
    };
    const res = callNative<BleDeviceInfo | null>('ble_local_info', JSON.stringify(payload));
    return res ?? undefined;
  }

  bleEvaluatePeer(info: BleDeviceInfo, bleAddress: string, rssiDbm: number): BleDiscoveredPeer | undefined {
    const payload: BleEvalPeerPayload = {
      info: info,
      ble_address: bleAddress,
      rssi_dbm: rssiDbm
    };
    const res = callNative<BleDiscoveredPeer | null>('ble_evaluate_peer', JSON.stringify(payload));
    return res ?? undefined;
  }

  bleMfrBeaconHex(canHostAp: boolean, canJoinAp: boolean): string | undefined {
    const payload: BleLocalInfoPayload = {
      can_host_ap: canHostAp,
      can_join_ap: canJoinAp
    };
    const res = callNative<BleMfrBeaconResult>('ble_mfr_beacon_hex', JSON.stringify(payload));
    return res.mfr_hex ?? undefined;
  }

  bleIngestMfrBeacon(mfrHex: string, bleAddress: string, rssiDbm: number): BleDiscoveredPeer | undefined {
    const payload: BleIngestMfrPayload = {
      mfr_hex: mfrHex,
      ble_address: bleAddress,
      rssi_dbm: rssiDbm
    };
    const res = callNative<BleDiscoveredPeer | null>('ble_ingest_mfr_beacon', JSON.stringify(payload));
    return res ?? undefined;
  }

  bleGenerateApIdentity(): TempApIdentity {
    return callNative<TempApIdentity>('ble_generate_ap_identity', '{}');
  }

  bleBuildTempCreds(role: DirectApRole, ssid: string, passphrase: string, hostIp: string): DirectApCredentials {
    const payload: BleBuildCredsPayload = {
      role: role,
      ssid: ssid,
      passphrase: passphrase,
      host_ip: hostIp
    };
    return callNative<DirectApCredentials>('ble_build_temp_creds', JSON.stringify(payload));
  }

  bleCreateTrustedOffer(
    trustedPeerFp: string,
    hostedCreds: DirectApCredentials | undefined
  ): Record<string, Object> {
    const payload: BleTrustedOfferPayload = {
      trusted_peer_fp: trustedPeerFp,
      hosted_creds: hostedCreds
    };
    return callNative<Record<string, Object>>('ble_create_trusted_offer', JSON.stringify(payload));
  }

  bleStartPinOffer(
    targetNickname: string,
    summary: string,
    fileCount: number,
    totalBytes: number,
    hostedCreds: DirectApCredentials | undefined,
    trustLongTerm: boolean
  ): BleStartPinOfferResult {
    const payload: BleStartPinOfferPayload = {
      target_nickname: targetNickname,
      summary: summary,
      file_count: fileCount,
      total_bytes: totalBytes,
      hosted_creds: hostedCreds,
      trust_long_term: trustLongTerm
    };
    return callNative<BleStartPinOfferResult>('ble_start_pin_offer', JSON.stringify(payload));
  }

  bleSubmitReceiverPin(
    sessionId: string,
    pin: string,
    trustLongTerm: boolean,
    roleSwapCreds: DirectApCredentials | undefined
  ): Record<string, Object> {
    const payload: BleSubmitPinPayload = {
      session_id: sessionId,
      pin: pin,
      trust_long_term: trustLongTerm,
      role_swap_creds: roleSwapCreds
    };
    return callNative<Record<string, Object>>('ble_submit_receiver_pin', JSON.stringify(payload));
  }

  bleBuildRoleSwapReply(sessionId: string, hostedCreds: DirectApCredentials): Record<string, Object> {
    const payload: BleRoleSwapReplyPayload = {
      session_id: sessionId,
      hosted_creds: hostedCreds
    };
    return callNative<Record<string, Object>>('ble_build_role_swap_reply', JSON.stringify(payload));
  }

  bleHandlePacket(packetJson: string): DirectLinkActionResult {
    return callNative<DirectLinkActionResult>('ble_handle_packet', packetJson);
  }

  bleNeedsRoleSwap(sessionId: string): boolean {
    const res = callNative<NeedsRoleSwapResult>('ble_needs_role_swap', sessionId);
    return res.needs_role_swap;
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

  const batchStamp = `${Date.now()}_${Math.floor(Math.random() * 100000)}`;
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
    const baseName = slash >= 0 ? decoded.slice(slash + 1) : `shared_${batchStamp}_${i}`;
    // Isolate each staged file in a unique subdirectory so two picked URIs with the same
    // basename (e.g. `IMG_001.jpg` from different folders) never overwrite each other.
    const itemDir = `${stageDir}/${batchStamp}_${i}`;
    try {
      fs.mkdirSync(itemDir);
    } catch {
      // Directory already exists.
    }
    const destPath = `${itemDir}/${baseName}`;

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
        let written = 0;
        while (written < n) {
          const slice = written === 0 ? buf : buf.slice(written, n);
          const w = await fs.write(dst.fd, slice, { offset: offset + written, length: n - written });
          if (w <= 0) {
            throw new Error(`缓存待发文件失败：短写中断 (${written}/${n})`);
          }
          written += w;
        }
        offset += n;
      }
      await fs.fsync(dst.fd);
    } catch (err) {
      try {
        await fs.unlink(destPath);
      } catch {
        // Ignore cleanup failure
      }
      throw new Error(err instanceof Error ? err.message : String(err));
    } finally {
      await fs.close(src);
      await fs.close(dst);
    }
    out.push(destPath);
  }
  return out;
}
