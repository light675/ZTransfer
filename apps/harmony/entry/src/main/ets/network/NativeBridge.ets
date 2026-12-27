// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Strictly typed ArkTS wrapper for `libztransfer_napi.so` (shared Rust core).
 * Background mTLS server, LAN discovery, and transfer I/O run on a native Tokio
 * multi-thread runtime. `initNode` / `getState` are dispatched via the task pool by the foreground UI.
 */
import ztransferNative from 'libztransfer_napi.so';
import { taskpool } from '@kit.ArkTS';
import { hilog } from '@kit.PerformanceAnalysisKit';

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

export interface ConnectedPeer {
  peer_fingerprint: string;
  nickname: string;
  host: string;
  port: number;
  transport: string;
  trusted: boolean;
  reverse: boolean;
  return_channels?: number;
}

export interface QrOffer {
  session_id: string;
  qr_uri: string;
  addrs: string[];
  expires_at_unix: number;
  trust_long_term: boolean;
}

interface HotspotAddressArgs {
  key: string;
  owner: string;
  port: number;
}

interface QrSettings {
  ttl_secs: number;
  trust_long_term: boolean;
}

interface DiscardPayload {
  transfer_id: string;
  is_folder: boolean;
}

export interface CheckProgress {
  read: number;
  total: number;
}

export interface LiveTransferView {
  peer_name?: string;
  updated_at: number;
  can_resume: boolean;
  reconnect_to?: string;
  can_discard: boolean;
  is_folder: boolean;
  resumed_bytes: number;
  payload_bytes: number;
  transfer_id: string;
  direction: string;
  title: string;
  files_done: number;
  total_files: number;
  group_written: number;
  group_files: number;
  check?: CheckProgress;
  committed_bytes: number;
  total_bytes: number;
  bytes_per_sec: number;
  compression_saved_bytes: number;
  status: string;
  final_path?: string;
  last_error?: string;
}

export interface QrConnectResult {
  host: string;
  port: number;
  peer_fingerprint: string;
  peer_nickname: string;
  trusted: boolean;
  batch_id?: string;
}

export interface QrConnectStatus {
  attempt_id: string;
  state: string;
  host?: string;
  port?: number;
  peer_fingerprint?: string;
  peer_nickname?: string;
  trusted: boolean;
  batch_id?: string;
  message: string;
}

export interface EngineStateSnapshot {
  native_build?: string;
  nickname: string;
  visibility: VisibilityMode;
  listen_port: number;
  receive_dir: string;
  free_space_bytes: number;
  discovery_warning?: string;
  nearby_devices: DiscoveredDevice[];
  connected_peers: ConnectedPeer[];
  active_qr_session?: string;
  qr_network_changed?: boolean;
  ble_peers: BleDiscoveredPeer[];
  trusted_peers: TrustedPeerView[];
  pending_pairings: PendingPairingView[];
  pending_incoming_transfers: PendingIncomingTransferView[];
  active_outbound_pin?: ActiveOutboundPin;
  qr_connect_status?: QrConnectStatus;
  transfers: LiveTransferView[];
}

interface NativeEnvelope<T> {
  ok: boolean;
  data?: T;
  error?: string;
}

interface InitPayload {
  compact?: boolean;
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

interface ConnectViaQrPayload {
  qr_uri: string;
  paths: string[];
  trust_long_term: boolean;
}

interface StartQrAttemptResult {
  attempt_id: string;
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
  return decode<T>(raw);
}

function decode<T>(raw: string): T {
  const parsed = JSON.parse(raw) as NativeEnvelope<T>;
  if (!parsed.ok) {
    throw new Error(parsed.error ?? '本机传输服务暂不可用');
  }
  return parsed.data as T;
}

// Only strings cross the worker boundary. No UI objects or credentials
// are passed to logging or persisted in ArkUI storage.
@Concurrent
function nativeWork(command: string, args: string): string {
  return ztransferNative.invoke(command, args);
}

async function asyncInvoke<T>(command: string, args: string): Promise<T> {
  let raw: string;
  try {
    raw = await taskpool.execute(nativeWork, command, args) as string;
  } catch (err) {
    throw new Error('后台服务未响应，请稍后重试');
  }
  return decode<T>(raw);
}

export class NativeZTransferBridge {
  // DevEco can update ArkTS without rebuilding both native ABIs. Probe only
  // this additive query; no general retry is safe for mutating commands.
  private compactSupported: boolean = true;

  initAsync(dataDir: string, receiveDir: string, nickname: string): Promise<EngineStateSnapshot> {
    const payload: InitPayload = { data_dir: dataDir, receive_dir: receiveDir, nickname: nickname, compact: true };
    return asyncInvoke<EngineStateSnapshot>('init_node', JSON.stringify(payload));
  }

  async snapshot(compact: boolean = false): Promise<EngineStateSnapshot> {
    if (compact && this.compactSupported) {
      try {
        return await asyncInvoke<EngineStateSnapshot>('get_home_state', '{}');
      } catch (err) {
        const cause = err instanceof Error ? err.message : '本机传输服务暂不可用';
        if (cause !== 'unknown native command: get_home_state') {
          throw new Error(cause);
        }
        this.compactSupported = false;
        hilog.info(0x5A54, 'ZTransferState', 'Full snapshots enabled for earlier native library');
      }
    }
    return asyncInvoke<EngineStateSnapshot>('get_state', '{}');
  }

  retainedSources(): Promise<string[]> {
    return asyncInvoke<string[]>('retained_send_sources', '{}');
  }

  pairAndSend(qrUri: string, paths: string[], trustLongTerm: boolean): Promise<QrConnectResult> {
    const payload: ConnectViaQrPayload = { qr_uri: qrUri, paths: paths, trust_long_term: trustLongTerm };
    return asyncInvoke<QrConnectResult>('connect_via_qr', JSON.stringify(payload));
  }

  pause(transferId: string): void {
    callNative<Object>('pause_transfer', transferId);
  }

  resume(transferId: string): void {
    callNative<Object>('resume_transfer', transferId);
  }

  async discardReceived(task: LiveTransferView): Promise<void> {
    const args: DiscardPayload = { transfer_id: task.transfer_id, is_folder: task.is_folder };
    await asyncInvoke<Object>('discard_transfer', JSON.stringify(args));
  }

  clearHistory(): void {
    callNative<Object>('clear_history', '{}');
  }

  disconnect(fingerprint: string): void {
    callNative<Object>('disconnect_peer', fingerprint);
  }

  // A short-lived in-memory address hint only. No radio, disk I/O, or files.
  hotspotAddress(key: string, owner: string, port: number): string {
    const query: HotspotAddressArgs = { key: key, owner: owner, port: port };
    return callNative<string>('hotspot_address', JSON.stringify(query));
  }

  generateQr(remember: boolean): Promise<QrOffer> {
    const settings: QrSettings = { ttl_secs: 120, trust_long_term: remember };
    return asyncInvoke<QrOffer>('generate_qr_pairing', JSON.stringify(settings));
  }

  revokeQr(): void {
    callNative<Object>('revoke_qr_pairing', '{}');
  }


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

  connectViaQr(qrUri: string, paths: string[], trustLongTerm: boolean): QrConnectResult {
    const payload: ConnectViaQrPayload = {
      qr_uri: qrUri,
      paths: paths,
      trust_long_term: trustLongTerm
    };
    return callNative<QrConnectResult>('connect_via_qr', JSON.stringify(payload));
  }

  startConnectViaQr(qrUri: string, paths: string[], trustLongTerm: boolean): string {
    const payload: ConnectViaQrPayload = {
      qr_uri: qrUri,
      paths: paths,
      trust_long_term: trustLongTerm
    };
    const res = callNative<StartQrAttemptResult>('start_connect_via_qr', JSON.stringify(payload));
    return res.attempt_id;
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
