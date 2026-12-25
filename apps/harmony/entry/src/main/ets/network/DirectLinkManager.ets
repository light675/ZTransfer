// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS NEXT router-less Direct-Link Coordinator (v0.5):
 * - Reverse-GATT Beacon Wakeup: When Windows initiates a send, Windows sets `has_pending_offer`
 *   (bit 4) in its `0xFE74` ServiceData beacon; HarmonyOS connects its GATT client to Windows'
 *   `0xFE74` GATT server, pulls the offer, and hosts the DHCP-backed Wi-Fi P2P AP (`192.168.49.1`).
 * - 20-byte GATT Pull-Read: HarmonyOS polls Windows' `PAIRING_CHAR` via ATT-level
 *   `readCharacteristicValue()` (20B/frame) rather than unconfirmed 22-frame Notify bursts.
 * - Non-blocking `teardownTemporaryNetwork()` clears active GATT/P2P state without UI jank.
 */

import { abilityAccessCtrl, common, Permissions } from '@kit.AbilityKit';
import { ble, constant } from '@kit.ConnectivityKit';
import { fileIo as fs } from '@kit.CoreFileKit';
import {
  BLE_CCCD_UUID,
  encodeGattFrames,
  extractZTransferBeaconHex,
  GattFrameBuffer,
  hexToArrayBuffer,
  SAFE_GATT_CHUNK_BYTES,
  stringToArrayBuffer,
  ZTRANSFER_BLE_INFO_CHAR_UUID,
  ZTRANSFER_BLE_MFR_COMPANY_ID,
  ZTRANSFER_BLE_PAIRING_CHAR_UUID,
  ZTRANSFER_BLE_SERVICE_UUID
} from './GattFramer';
import {
  BleDiscoveredPeer,
  DirectApCredentials,
  DirectLinkActionResult,
  NativeZTransferBridge,
  VisibilityMode
} from './NativeBridge';
import { P2pWifiHost } from './P2pWifiHost';

export interface ConnectedPeerView {
  peerFingerprint: string;
  nickname: string;
  transport: 'direct_wifi' | 'lan';
  host: string;
  port: number;
  ssid: string;
  bleAddress: string;
}

export interface ActiveDirectNetworkStatus {
  active: boolean;
  role: 'none' | 'hosting_p2p' | 'joined_candidate';
  ssid: string;
  peerNickname: string;
  detail: string;
  bleDiag: string;
  connectedPeers: ConnectedPeerView[];
}

interface ReverseClientSession {
  client: ble.GattClientDevice;
  pairChar: ble.BLECharacteristic;
  peer: BleDiscoveredPeer;
  closed: boolean;
}

export class DirectLinkManager {
  private bridge: NativeZTransferBridge;
  private wifiHost: P2pWifiHost;
  private gattServer: ble.GattServer | undefined = undefined;
  private isAdvertising: boolean = false;
  private isScanning: boolean = false;
  private currentVisibility: VisibilityMode = 'everyone';
  private logPath: string = '';
  private inboundBuffers: Map<string, GattFrameBuffer> = new Map<string, GattFrameBuffer>();
  private sessionDeviceMap: Map<string, string> = new Map<string, string>();
  private reverseClientSessions: Map<string, ReverseClientSession> = new Map<string, ReverseClientSession>();
  private reverseBusyDevices: Set<string> = new Set<string>();
  private reverseCooldownMs: Map<string, number> = new Map<string, number>();
  private lastIngestMs: Map<string, number> = new Map<string, number>();
  private totalBleAdvSeen: number = 0;
  private ztBleAdvSeen: number = 0;
  private onStatusChange: (status: ActiveDirectNetworkStatus, toast?: string, refreshNow?: boolean) => void;
  private status: ActiveDirectNetworkStatus = {
    active: false,
    role: 'none',
    ssid: '',
    peerNickname: '',
    detail: '',
    bleDiag: '蓝牙初始化中...',
    connectedPeers: []
  };

  constructor(
    bridge: NativeZTransferBridge,
    onStatusChange: (status: ActiveDirectNetworkStatus, toast?: string, refreshNow?: boolean) => void
  ) {
    this.bridge = bridge;
    this.onStatusChange = onStatusChange;
    this.wifiHost = new P2pWifiHost(bridge, (msg: string) => this.debugLog(msg));
  }

  getStatus(): ActiveDirectNetworkStatus {
    return this.status;
  }

  private debugLog(msg: string): void {
    if (!this.logPath) {
      return;
    }
    try {
      const line = `[${new Date().toISOString()}] [BLE-HM] ${msg}\n`;
      const f = fs.openSync(
        this.logPath,
        fs.OpenMode.CREATE | fs.OpenMode.WRITE_ONLY | fs.OpenMode.APPEND
      );
      fs.writeSync(f.fd, line);
      fs.closeSync(f);
    } catch {
      // Non-fatal debug logging error
    }
  }

  private emitStatus(next: ActiveDirectNetworkStatus, toast?: string, refreshNow?: boolean): void {
    this.status = next;
    this.onStatusChange(next, toast, refreshNow);
  }

  private upsertConnectedPeer(peer: ConnectedPeerView): ConnectedPeerView[] {
    const list: ConnectedPeerView[] = [];
    let replaced = false;
    for (let i = 0; i < this.status.connectedPeers.length; i++) {
      const cur = this.status.connectedPeers[i];
      const sameFp = peer.peerFingerprint.length > 0 && cur.peerFingerprint === peer.peerFingerprint;
      const sameHost = peer.host.length > 0 && cur.host === peer.host && cur.port === peer.port;
      if (sameFp || sameHost) {
        list.push(peer);
        replaced = true;
      } else {
        list.push(cur);
      }
    }
    if (!replaced) {
      list.push(peer);
    }
    return list;
  }

  registerLanConnectedPeer(host: string, port: number, nickname: string, peerFp: string): void {
    const alreadyDirect = this.status.connectedPeers.some(
      (p: ConnectedPeerView) => p.transport === 'direct_wifi' && (p.peerFingerprint === peerFp || host.startsWith('192.168.49.'))
    );
    if (alreadyDirect) {
      return;
    }
    const nextPeers = this.upsertConnectedPeer({
      peerFingerprint: peerFp.length > 0 ? peerFp : `lan:${host}:${port}`,
      nickname: nickname,
      transport: 'lan',
      host: host,
      port: port,
      ssid: '',
      bleAddress: ''
    });
    this.emitStatus({
      active: this.status.active,
      role: this.status.role,
      ssid: this.status.ssid,
      peerNickname: this.status.peerNickname,
      detail: this.status.detail,
      bleDiag: this.status.bleDiag,
      connectedPeers: nextPeers
    });
  }

  disconnectConnectedPeer(peer: ConnectedPeerView): void {
    if (peer.transport === 'direct_wifi') {
      this.teardownTemporaryNetwork();
      return;
    }
    const remaining = this.status.connectedPeers.filter(
      (p: ConnectedPeerView) =>
        !(p.transport === peer.transport && p.peerFingerprint === peer.peerFingerprint && p.host === peer.host)
    );
    this.emitStatus(
      {
        active: this.status.active,
        role: this.status.role,
        ssid: this.status.ssid,
        peerNickname: this.status.peerNickname,
        detail: this.status.detail,
        bleDiag: this.status.bleDiag,
        connectedPeers: remaining
      },
      `已断开与「${peer.nickname}」的连接`
    );
  }

  private updateDiag(diag: string): void {
    this.emitStatus({
      active: this.status.active,
      role: this.status.role,
      ssid: this.status.ssid,
      peerNickname: this.status.peerNickname,
      detail: this.status.detail,
      bleDiag: diag,
      connectedPeers: this.status.connectedPeers
    });
  }

  private refreshDiagSummary(extraErr?: string): void {
    const parts: string[] = [];
    parts.push(this.isAdvertising ? '广播中(0xFE74)' : '未广播');
    parts.push(this.isScanning ? `扫描中(收到${this.totalBleAdvSeen}包/ZT:${this.ztBleAdvSeen})` : '未扫描');
    if (extraErr && extraErr.length > 0) {
      parts.push(extraErr);
    }
    this.updateDiag(parts.join(' · '));
  }

  async start(context: common.UIAbilityContext, visibility: VisibilityMode): Promise<boolean> {
    this.currentVisibility = visibility;
    if (context.filesDir) {
      this.logPath = `${context.filesDir}/ztransfer-debug.log`;
    }
    this.debugLog(`start() visibility=${visibility}`);

    try {
      const atManager = abilityAccessCtrl.createAtManager();
      const perms: Permissions[] = ['ohos.permission.ACCESS_BLUETOOTH'];
      const grant = await atManager.requestPermissionsFromUser(context, perms);
      if (grant && grant.authResults && grant.authResults.length > 0 && grant.authResults[0] !== 0) {
        this.debugLog('ACCESS_BLUETOOTH denied by user');
        this.updateDiag('未授予蓝牙权限（请在系统设置开启 ZTransfer 蓝牙权限）');
        return false;
      }
    } catch (err) {
      this.debugLog(`permission error: ${String(err)}`);
      this.updateDiag(`蓝牙权限申请异常：${String(err)}`);
    }

    const errors: string[] = [];
    try {
      this.setupGattServer();
      this.debugLog('GattServer initialized');
    } catch (err) {
      this.debugLog(`GattServer error: ${String(err)}`);
      errors.push(`GATT:${String(err)}`);
    }
    try {
      this.restartAdvertising(visibility);
      this.debugLog('BLE advertising started');
    } catch (err) {
      this.debugLog(`BLE adv error: ${String(err)}`);
      errors.push(`ADV:${String(err)}`);
    }
    try {
      this.startScan();
      this.debugLog('BLE scan started');
    } catch (err) {
      this.debugLog(`BLE scan error: ${String(err)}`);
      errors.push(`SCAN:${String(err)}`);
    }

    this.refreshDiagSummary(errors.length > 0 ? errors.join('; ') : undefined);
    return errors.length === 0;
  }

  stop(): void {
    this.stopScan();
    this.stopAdvertising();
    if (this.gattServer) {
      try {
        this.gattServer.close();
      } catch {
        // Ignore
      }
      this.gattServer = undefined;
    }
    this.teardownTemporaryNetwork();
  }

  updateVisibilityAdvertising(mode: VisibilityMode): void {
    this.currentVisibility = mode;
    try {
      this.restartAdvertising(mode);
      this.refreshDiagSummary();
    } catch (err) {
      this.debugLog(`restartAdvertising failed: ${String(err)}`);
      this.refreshDiagSummary(`广播更新失败:${String(err)}`);
    }
  }

  refreshAdvertisingPayload(): void {
    this.updateVisibilityAdvertising(this.currentVisibility);
  }

  private restartAdvertising(mode: VisibilityMode): void {
    this.stopAdvertising();
    if (mode === 'invisible') {
      return;
    }
    const beaconHex = this.bridge.bleMfrBeaconHex(true, true);
    if (!beaconHex || beaconHex.length === 0) {
      return;
    }
    const setting: ble.AdvertiseSetting = {
      interval: 160,
      txPower: 0,
      connectable: true
    };
    const mfrItem: ble.ManufactureData = {
      manufactureId: ZTRANSFER_BLE_MFR_COMPANY_ID,
      manufactureValue: hexToArrayBuffer(beaconHex)
    };
    const advData: ble.AdvertiseData = {
      serviceUuids: [],
      manufactureData: [mfrItem],
      serviceData: [],
      includeDeviceName: false
    };
    const scanResp: ble.AdvertiseData = {
      serviceUuids: [ZTRANSFER_BLE_SERVICE_UUID],
      manufactureData: [],
      serviceData: [],
      includeDeviceName: false
    };
    ble.startAdvertising(setting, advData, scanResp);
    this.isAdvertising = true;
  }

  private stopAdvertising(): void {
    if (!this.isAdvertising) {
      return;
    }
    try {
      ble.stopAdvertising();
    } catch {
      // Ignore
    }
    this.isAdvertising = false;
  }

  private setupGattServer(): void {
    if (this.gattServer) {
      return;
    }
    const server = ble.createGattServer();

    const infoProps: ble.GattProperties = { read: true };
    const infoPerms: ble.GattPermissions = { read: true };
    const infoChar: ble.BLECharacteristic = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
      characteristicUuid: ZTRANSFER_BLE_INFO_CHAR_UUID,
      characteristicValue: stringToArrayBuffer('{}'),
      descriptors: [],
      properties: infoProps,
      permissions: infoPerms
    };

    const cccdPerms: ble.GattPermissions = { read: true, write: true };
    const cccdDesc: ble.BLEDescriptor = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
      characteristicUuid: ZTRANSFER_BLE_PAIRING_CHAR_UUID,
      descriptorUuid: BLE_CCCD_UUID,
      descriptorValue: new Uint8Array([0x00, 0x00]).buffer,
      permissions: cccdPerms
    };
    const pairProps: ble.GattProperties = {
      write: true,
      writeNoResponse: true,
      notify: true
    };
    const pairPerms: ble.GattPermissions = { read: true, write: true };
    const pairChar: ble.BLECharacteristic = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
      characteristicUuid: ZTRANSFER_BLE_PAIRING_CHAR_UUID,
      characteristicValue: new ArrayBuffer(0),
      descriptors: [cccdDesc],
      properties: pairProps,
      permissions: pairPerms
    };

    const svc: ble.GattService = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
      isPrimary: true,
      characteristics: [infoChar, pairChar]
    };
    server.addService(svc);

    server.on('descriptorRead', (req: ble.DescriptorReadRequest) => {
      const rsp: ble.ServerResponse = {
        deviceId: req.deviceId,
        transId: req.transId,
        status: 0,
        offset: req.offset,
        value: new Uint8Array([0x01, 0x00]).buffer
      };
      try {
        server.sendResponse(rsp);
      } catch {
        // Ignore
      }
    });

    server.on('descriptorWrite', (req: ble.DescriptorWriteRequest) => {
      if (req.needRsp) {
        const ack: ble.ServerResponse = {
          deviceId: req.deviceId,
          transId: req.transId,
          status: 0,
          offset: req.offset,
          value: req.value
        };
        try {
          server.sendResponse(ack);
        } catch {
          // Ignore
        }
      }
    });

    server.on('characteristicRead', (req: ble.CharacteristicReadRequest) => {
      let body = '{}';
      if (req.characteristicUuid.toLowerCase() === ZTRANSFER_BLE_INFO_CHAR_UUID) {
        try {
          const info = this.bridge.bleLocalInfo(true, true);
          body = info ? JSON.stringify(info) : '{}';
        } catch {
          body = '{}';
        }
      }
      const rsp: ble.ServerResponse = {
        deviceId: req.deviceId,
        transId: req.transId,
        status: 0,
        offset: req.offset,
        value: stringToArrayBuffer(body)
      };
      try {
        server.sendResponse(rsp);
      } catch {
        // Ignore
      }
    });

    server.on('characteristicWrite', (req: ble.CharacteristicWriteRequest) => {
      if (req.needRsp) {
        const ack: ble.ServerResponse = {
          deviceId: req.deviceId,
          transId: req.transId,
          status: 0,
          offset: req.offset,
          value: new ArrayBuffer(0)
        };
        try {
          server.sendResponse(ack);
        } catch {
          // Ignore
        }
      }
      if (req.characteristicUuid.toLowerCase() !== ZTRANSFER_BLE_PAIRING_CHAR_UUID) {
        return;
      }
      let buf = this.inboundBuffers.get(req.deviceId);
      if (!buf) {
        buf = new GattFrameBuffer();
        this.inboundBuffers.set(req.deviceId, buf);
      }
      const completeJson = buf.push(new Uint8Array(req.value));
      if (completeJson) {
        this.debugLog(`assembled inbound server BLE JSON (${completeJson.length} chars) from ${req.deviceId}`);
        this.handleInboundBlePacket(req.deviceId, completeJson);
      }
    });

    this.gattServer = server;
  }

  private startScan(): void {
    if (this.isScanning) {
      return;
    }
    ble.on('BLEDeviceFind', (results: Array<ble.ScanResult>) => {
      const nowMs = Date.now();
      let changed = false;
      for (let i = 0; i < results.length; i++) {
        const r = results[i];
        this.totalBleAdvSeen += 1;
        if (!r.deviceId || !r.data) {
          continue;
        }
        const beaconHex = extractZTransferBeaconHex(r.data);
        if (!beaconHex) {
          continue;
        }
        this.ztBleAdvSeen += 1;
        const lastMs = this.lastIngestMs.get(r.deviceId) ?? 0;
        const shouldIngest = nowMs - lastMs >= 1000;
        if (!shouldIngest) {
          continue;
        }
        this.lastIngestMs.set(r.deviceId, nowMs);
        try {
          const peer = this.bridge.bleIngestMfrBeacon(beaconHex, r.deviceId, r.rssi);
          if (peer) {
            changed = true;
            // Reverse-GATT Wakeup: Windows flipped bit 4 (`has_pending_offer`) in its 0xFE74 beacon!
            if (peer.has_pending_offer) {
              this.maybeStartReverseGattSession(peer);
            }
          }
        } catch (err) {
          this.debugLog(`ingest beacon err: ${String(err)}`);
        }
      }
      if (changed || this.totalBleAdvSeen <= 5 || this.totalBleAdvSeen % 15 === 0) {
        this.refreshDiagSummary();
      }
    });

    const scanOpts: ble.ScanOptions = {
      interval: 0,
      dutyMode: ble.ScanDuty.SCAN_MODE_LOW_LATENCY
    };
    const svcFilter: ble.ScanFilter = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID
    };
    const mfrFilter: ble.ScanFilter = {
      manufactureId: ZTRANSFER_BLE_MFR_COMPANY_ID
    };
    try {
      ble.startBLEScan([svcFilter, mfrFilter], scanOpts);
    } catch {
      ble.startBLEScan([svcFilter], scanOpts);
    }
    this.isScanning = true;
  }

  private stopScan(): void {
    if (!this.isScanning) {
      return;
    }
    try {
      ble.stopBLEScan();
    } catch {
      // Ignore
    }
    this.isScanning = false;
  }

  private connectGattWithWait(client: ble.GattClientDevice, timeoutMs: number): Promise<void> {
    return new Promise<void>((resolve, reject) => {
      let settled = false;
      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          reject(new Error('蓝牙 GATT 连接超时（请确认电脑蓝牙已开启并靠近）'));
        }
      }, timeoutMs);

      client.on('BLEConnectionStateChange', (st: ble.BLEConnectionChangeState) => {
        if (settled) {
          return;
        }
        if (st.state === constant.ProfileConnectionState.STATE_CONNECTED) {
          settled = true;
          clearTimeout(timer);
          resolve();
        } else if (st.state === constant.ProfileConnectionState.STATE_DISCONNECTED) {
          settled = true;
          clearTimeout(timer);
          reject(new Error('蓝牙 GATT 连接被断开'));
        }
      });

      try {
        client.connect();
      } catch (err) {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          reject(new Error(String(err)));
        }
      }
    });
  }

  private async openPeerPairingChar(
    bleAddress: string
  ): Promise<ReverseClientSession> {
    const client = ble.createGattClientDevice(bleAddress);
    await this.connectGattWithWait(client, 6000);
    const services = await client.getServices();
    const targetSvc = services.find(
      (s: ble.GattService) => s.serviceUuid.toLowerCase() === ZTRANSFER_BLE_SERVICE_UUID
    );
    if (!targetSvc) {
      throw new Error('对端未开启 ZTransfer 蓝牙直连服务 (0xFE74)');
    }
    const pairChar = targetSvc.characteristics.find(
      (c: ble.BLECharacteristic) => c.characteristicUuid.toLowerCase() === ZTRANSFER_BLE_PAIRING_CHAR_UUID
    );
    if (!pairChar) {
      throw new Error('对端缺少 ZTransfer 配对特征值');
    }
    const placeholderPeer: BleDiscoveredPeer = {
      id: bleAddress,
      ble_address: bleAddress,
      nickname: '对端设备',
      rssi_dbm: -50,
      trusted: false,
      can_host_ap: false,
      can_join_ap: true,
      https_port: 0,
      last_seen_unix: 0
    };
    return {
      client: client,
      pairChar: pairChar,
      peer: placeholderPeer,
      closed: false
    };
  }

  private closeClientSafe(client: ble.GattClientDevice): void {
    try {
      client.disconnect();
    } catch {
      // Ignore
    }
    try {
      client.close();
    } catch {
      // Ignore
    }
  }

  /**
   * Pull ONE complete framed JSON packet from Windows' `PAIRING_CHAR` via
   * ATT-level `readCharacteristicValue()` polling (20 bytes per read).
   */
  private async pullOnePacketFromServer(
    client: ble.GattClientDevice,
    pairChar: ble.BLECharacteristic,
    timeoutMs: number
  ): Promise<string | undefined> {
    const rxBuf = new GattFrameBuffer();
    const deadline = Date.now() + timeoutMs;
    let startedFrame = false;

    while (Date.now() < deadline) {
      try {
        const res = await client.readCharacteristicValue(pairChar);
        const val = new Uint8Array(res.characteristicValue);
        if (val.byteLength === 0) {
          if (startedFrame) {
            await this.delay(40);
          } else {
            await this.delay(320);
          }
          continue;
        }
        startedFrame = true;
        const complete = rxBuf.push(val);
        if (complete) {
          this.debugLog(`pulled complete lossless JSON (${complete.length} chars) via GATT Read`);
          return complete;
        }
      } catch (err) {
        this.debugLog(`pullOnePacketFromServer read error: ${String(err)}`);
        throw new Error(`蓝牙可靠读取中断：${err instanceof Error ? err.message : String(err)}`);
      }
    }
    return undefined;
  }

  /**
   * Reverse-GATT Wakeup handler:
   * Triggered automatically when HarmonyOS scans a Windows `0xFE74` beacon with `has_pending_offer = true`.
   */
  private maybeStartReverseGattSession(peer: BleDiscoveredPeer): void {
    const devId = peer.ble_address;
    const nowMs = Date.now();
    const cooldownUntil = this.reverseCooldownMs.get(devId) ?? 0;
    if (this.reverseBusyDevices.has(devId) || nowMs < cooldownUntil) {
      return;
    }
    this.reverseBusyDevices.add(devId);
    this.debugLog(`reverse-GATT wakeup detected from ${peer.nickname} (${devId})`);
    this.runReverseGattReceive(peer).catch((err: Object) => {
      this.debugLog(`reverse-GATT session error: ${String(err)}`);
      this.reverseCooldownMs.set(devId, Date.now() + 4000);
      this.reverseBusyDevices.delete(devId);
    });
  }

  private async runReverseGattReceive(peer: BleDiscoveredPeer): Promise<void> {
    const devId = peer.ble_address;
    const sess = await this.openPeerPairingChar(devId);
    sess.peer = peer;

    try {
      const offerJson = await this.pullOnePacketFromServer(sess.client, sess.pairChar, 8000);
      if (!offerJson) {
        this.debugLog('reverse-GATT wakeup: no pending offer frames left on Windows');
        this.closeClientSafe(sess.client);
        this.reverseCooldownMs.set(devId, Date.now() + 3000);
        this.reverseBusyDevices.delete(devId);
        return;
      }

      const action: DirectLinkActionResult = this.bridge.bleHandlePacket(offerJson);
      this.debugLog(`reverse-GATT offer action=${action.action} sid=${action.session_id ?? ''}`);

      if (action.action === 'await_user_pin' && action.pending) {
        // Keep the reverse GATT client open until the user submits or rejects the 6-digit PIN!
        this.reverseClientSessions.set(action.pending.session_id, sess);
        this.emitStatus(
          this.status,
          `收到「${action.pending.initiator_nickname}」的蓝牙直连请求，请输入电脑上显示的 6 位配对码`,
          true
        );
        return;
      }

      if (action.action === 'host_temporary_ap_for_peer' && action.session_id) {
        const peerNick = action.peer_nickname ?? peer.nickname;
        const creds = await this.wifiHost.ensureTemporaryP2pGroup('receiver_hosts');
        const nextPeers = this.upsertConnectedPeer({
          peerFingerprint: action.peer_fingerprint ?? peer.trusted_fingerprint ?? '',
          nickname: peerNick,
          transport: 'direct_wifi',
          host: creds.host_ip,
          port: creds.https_port,
          ssid: creds.ssid,
          bleAddress: devId
        });
        this.emitStatus(
          {
            active: true,
            role: 'hosting_p2p',
            ssid: creds.ssid,
            peerNickname: peerNick,
            detail: `本机已建立临时直连热点 ${creds.ssid}，等待「${peerNick}」接入发送`,
            bleDiag: this.status.bleDiag,
            connectedPeers: nextPeers
          },
          `已为信任设备「${peerNick}」开启临时直连热点 ${creds.ssid}`,
          true
        );
        const reply = this.bridge.bleBuildRoleSwapReply(action.session_id, creds);
        await this.writeFramedPacket(sess.client, sess.pairChar, reply);
        await this.delay(400);
        this.closeClientSafe(sess.client);
        this.reverseCooldownMs.set(devId, Date.now() + 4000);
        this.reverseBusyDevices.delete(devId);
        return;
      }

      if (action.action === 'send_packet' && action.packet) {
        await this.writeFramedPacket(sess.client, sess.pairChar, action.packet);
      } else if (action.action === 'failed') {
        this.emitStatus(this.status, `蓝牙直连握手失败：${action.reason ?? '未知错误'}`, true);
      }

      this.closeClientSafe(sess.client);
      this.reverseCooldownMs.set(devId, Date.now() + 3000);
      this.reverseBusyDevices.delete(devId);
    } catch (err) {
      this.closeClientSafe(sess.client);
      this.reverseCooldownMs.set(devId, Date.now() + 4000);
      this.reverseBusyDevices.delete(devId);
      throw new Error(err instanceof Error ? err.message : String(err));
    }
  }

  private async notifyPacketToGattClient(deviceId: string, packetObj: Record<string, Object>): Promise<void> {
    if (!this.gattServer) {
      return;
    }
    const frames = encodeGattFrames(JSON.stringify(packetObj), SAFE_GATT_CHUNK_BYTES);
    for (let i = 0; i < frames.length; i++) {
      const notify: ble.NotifyCharacteristic = {
        serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
        characteristicUuid: ZTRANSFER_BLE_PAIRING_CHAR_UUID,
        characteristicValue: frames[i],
        confirm: false
      };
      try {
        await this.gattServer.notifyCharacteristicChanged(deviceId, notify);
        await this.delay(25);
      } catch (err) {
        this.debugLog(`notify frame ${i} failed: ${String(err)}`);
      }
    }
  }

  private async handleInboundBlePacket(deviceId: string, packetJson: string): Promise<void> {
    try {
      const action: DirectLinkActionResult = this.bridge.bleHandlePacket(packetJson);
      this.debugLog(`inbound server action=${action.action} sid=${action.session_id ?? ''}`);
      if (action.session_id) {
        this.sessionDeviceMap.set(action.session_id, deviceId);
      }
      if (action.action === 'send_packet' && action.packet) {
        await this.notifyPacketToGattClient(deviceId, action.packet);
      } else if (action.action === 'await_user_pin' && action.pending) {
        this.sessionDeviceMap.set(action.pending.session_id, deviceId);
        this.emitStatus(
          this.status,
          `收到「${action.pending.initiator_nickname}」的蓝牙直连请求，请输入 6 位配对码`,
          true
        );
      } else if (action.action === 'host_temporary_ap_for_peer' && action.session_id) {
        const peerNick = action.peer_nickname ?? '已信任设备';
        const creds = await this.wifiHost.ensureTemporaryP2pGroup('receiver_hosts');
        const nextPeers = this.upsertConnectedPeer({
          peerFingerprint: action.peer_fingerprint ?? '',
          nickname: peerNick,
          transport: 'direct_wifi',
          host: creds.host_ip,
          port: creds.https_port,
          ssid: creds.ssid,
          bleAddress: deviceId
        });
        this.emitStatus(
          {
            active: true,
            role: 'hosting_p2p',
            ssid: creds.ssid,
            peerNickname: peerNick,
            detail: `本机已建立临时直连热点 ${creds.ssid}，等待「${peerNick}」接入发送`,
            bleDiag: this.status.bleDiag,
            connectedPeers: nextPeers
          },
          `已为「${peerNick}」开启临时直连热点 ${creds.ssid}`,
          true
        );
        const reply = this.bridge.bleBuildRoleSwapReply(action.session_id, creds);
        await this.notifyPacketToGattClient(deviceId, reply);
      } else if (action.action === 'wait_on_hosted_ap') {
        this.markConnectedAfterHostedApCommit(
          action.peer_fingerprint ?? '',
          action.peer_nickname ?? '对端设备',
          deviceId
        );
      } else if (action.action === 'join_peer_ap' && action.creds) {
        if (action.reply_packet) {
          await this.notifyPacketToGattClient(deviceId, action.reply_packet);
        }
        await this.wifiHost.joinCandidateWifi(action.creds);
        const peerNick = action.peer_nickname ?? '对端设备';
        const nextPeers = this.upsertConnectedPeer({
          peerFingerprint: action.peer_fingerprint ?? '',
          nickname: peerNick,
          transport: 'direct_wifi',
          host: action.creds.host_ip,
          port: action.creds.https_port,
          ssid: action.creds.ssid,
          bleAddress: deviceId
        });
        this.emitStatus(
          {
            active: true,
            role: 'joined_candidate',
            ssid: action.creds.ssid,
            peerNickname: peerNick,
            detail: `正在接入「${peerNick}」的临时热点 ${action.creds.ssid}（请在系统弹窗点允许）`,
            bleDiag: this.status.bleDiag,
            connectedPeers: nextPeers
          },
          `正在接入临时热点 ${action.creds.ssid}，请在系统提示中点允许`,
          true
        );
        if (action.peer_fingerprint && action.peer_fingerprint.length > 0) {
          this.bridge.startDirectPullWatcher(
            action.creds.host_ip,
            action.creds.https_port,
            action.peer_fingerprint,
            peerNick
          );
        }
      } else if (action.action === 'failed') {
        this.emitStatus(this.status, `蓝牙直连握手失败：${action.reason ?? '未知错误'}`, true);
      }
    } catch (err) {
      this.debugLog(`handleInboundBlePacket error: ${String(err)}`);
      this.emitStatus(this.status, `处理蓝牙直连包失败：${err instanceof Error ? err.message : String(err)}`, true);
    }
  }

  private markConnectedAfterHostedApCommit(peerFp: string, peerNick: string, bleAddress: string): void {
    const ssid = this.wifiHost.getActiveSsid();
    const nextPeers = this.upsertConnectedPeer({
      peerFingerprint: peerFp,
      nickname: peerNick,
      transport: 'direct_wifi',
      host: '192.168.49.1',
      port: 0,
      ssid: ssid,
      bleAddress: bleAddress
    });
    this.emitStatus(
      {
        active: true,
        role: 'hosting_p2p',
        ssid: ssid,
        peerNickname: peerNick,
        detail: `已与「${peerNick}」完成加密直连 (${ssid})`,
        bleDiag: this.status.bleDiag,
        connectedPeers: nextPeers
      },
      `配对成功！「${peerNick}」正在接入临时热点并传输文件...`,
      true
    );
  }

  async submitIncomingBlePin(sessionId: string, pin: string, trustLongTerm: boolean): Promise<void> {
    // Path 1: Reverse-GATT client session (Windows initiated -> HarmonyOS reverse-connected!)
    const rev = this.reverseClientSessions.get(sessionId);
    if (rev) {
      let roleSwapCreds: DirectApCredentials | undefined = undefined;
      if (this.bridge.bleNeedsRoleSwap(sessionId)) {
        roleSwapCreds = await this.wifiHost.ensureTemporaryP2pGroup('receiver_hosts');
        this.emitStatus(
          {
            active: true,
            role: 'hosting_p2p',
            ssid: roleSwapCreds.ssid,
            peerNickname: rev.peer.nickname,
            detail: `本机已建立临时直连热点 ${roleSwapCreds.ssid}，正在把加密凭据发给「${rev.peer.nickname}」`,
            bleDiag: this.status.bleDiag,
            connectedPeers: this.status.connectedPeers
          },
          `已开启临时直连热点 ${roleSwapCreds.ssid}`
        );
      }
      const respPacket = this.bridge.bleSubmitReceiverPin(sessionId, pin, trustLongTerm, roleSwapCreds);
      await this.writeFramedPacket(rev.client, rev.pairChar, respPacket);

      // Pull Windows' `PinDirectCommit` (or `Reject` on wrong PIN) via GATT Read!
      let replyJson: string | undefined = undefined;
      try {
        replyJson = await this.pullOnePacketFromServer(rev.client, rev.pairChar, 15000);
      } catch (err) {
        this.releaseReverseSession(sessionId, rev);
        throw new Error(err instanceof Error ? err.message : String(err));
      }
      if (!replyJson) {
        this.releaseReverseSession(sessionId, rev);
        throw new Error('等待电脑确认配对结果超时');
      }
      const nextAction = this.bridge.bleHandlePacket(replyJson);
      this.debugLog(`reverse-GATT post-PIN action=${nextAction.action}`);
      if (nextAction.action === 'wait_on_hosted_ap') {
        this.releaseReverseSession(sessionId, rev);
        this.markConnectedAfterHostedApCommit(
          nextAction.peer_fingerprint ?? '',
          nextAction.peer_nickname ?? rev.peer.nickname,
          rev.peer.ble_address
        );
      } else if (nextAction.action === 'failed') {
        const msg = nextAction.reason ?? '6 位配对码不正确，请重试';
        if (!msg.includes('剩余')) {
          this.releaseReverseSession(sessionId, rev);
        }
        this.emitStatus(this.status, msg, true);
      }
      return;
    }

    // Path 2: Traditional GATT Server inbound session (another phone connected to HarmonyOS)
    const deviceId = this.sessionDeviceMap.get(sessionId);
    if (!deviceId) {
      throw new Error('蓝牙连接已断开，请让对方重新发起');
    }
    let roleSwapCreds: DirectApCredentials | undefined = undefined;
    if (this.bridge.bleNeedsRoleSwap(sessionId)) {
      roleSwapCreds = await this.wifiHost.ensureTemporaryP2pGroup('receiver_hosts');
    }
    const respPacket = this.bridge.bleSubmitReceiverPin(sessionId, pin, trustLongTerm, roleSwapCreds);
    await this.notifyPacketToGattClient(deviceId, respPacket);
  }

  async rejectIncomingBlePin(sessionId: string): Promise<void> {
    this.bridge.rejectPairing(sessionId);
    const rejectPkt: Record<string, Object> = {
      'kind': 'reject',
      'session_id': sessionId,
      'reason': '接收方已拒绝此次配对请求'
    };

    const rev = this.reverseClientSessions.get(sessionId);
    if (rev) {
      this.reverseClientSessions.delete(sessionId);
      try {
        await this.writeFramedPacket(rev.client, rev.pairChar, rejectPkt);
      } catch {
        // Ignore
      }
      this.closeClientSafe(rev.client);
      this.reverseCooldownMs.set(rev.peer.ble_address, Date.now() + 5000);
      this.reverseBusyDevices.delete(rev.peer.ble_address);
      return;
    }

    const deviceId = this.sessionDeviceMap.get(sessionId);
    if (deviceId) {
      await this.notifyPacketToGattClient(deviceId, rejectPkt);
      this.sessionDeviceMap.delete(sessionId);
    }
  }

  /**
   * HarmonyOS initiates BLE direct-link send to Windows:
   * 1. Creates DHCP-backed Wi-Fi P2P group (`192.168.49.1`).
   * 2. Writes offer over HarmonyOS's reliable GATT client -> Windows `0xFE74` server.
   * 3. Pulls Windows' reply losslessly via ATT-acknowledged `readCharacteristicValue()`!
   * 4. Publishes mTLS Pull Offers (`publishPullOffers`) and writes `PinDirectCommit`.
   */
  async initiateBleDirectSend(
    peer: BleDiscoveredPeer,
    localPaths: string[],
    summary: string,
    trustLongTerm: boolean
  ): Promise<void> {
    let hostedCreds: DirectApCredentials | undefined = undefined;
    try {
      hostedCreds = await this.wifiHost.ensureTemporaryP2pGroup('initiator_hosts');
      this.emitStatus(
        {
          active: true,
          role: 'hosting_p2p',
          ssid: hostedCreds.ssid,
          peerNickname: peer.nickname,
          detail: `本机已建立临时直连热点 ${hostedCreds.ssid}，等待「${peer.nickname}」配对接入`,
          bleDiag: this.status.bleDiag,
          connectedPeers: this.status.connectedPeers
        },
        `已开启临时直连热点 ${hostedCreds.ssid}`
      );
    } catch (err) {
      this.debugLog(`createGroup failed (${String(err)}), requesting role-swap`);
      hostedCreds = undefined;
    }

    let outboundPacket: Record<string, Object>;
    if (peer.trusted && peer.trusted_fingerprint) {
      outboundPacket = this.bridge.bleCreateTrustedOffer(peer.trusted_fingerprint, hostedCreds);
    } else {
      const offer = this.bridge.bleStartPinOffer(
        peer.nickname,
        summary,
        localPaths.length,
        0,
        hostedCreds,
        trustLongTerm
      );
      outboundPacket = offer.packet;
    }

    await this.exchangeOverBleClient(peer, outboundPacket, localPaths, trustLongTerm);
  }

  sendToConnectedDirectPeer(peer: ConnectedPeerView, localPaths: string[]): void {
    if (this.status.role === 'hosting_p2p' && peer.peerFingerprint.length > 0) {
      this.bridge.publishPullOffers(peer.peerFingerprint, localPaths);
      this.emitStatus(
        this.status,
        `已通过当前直连热点向「${peer.nickname}」推送 ${localPaths.length} 个文件，等待对端接收...`,
        true
      );
    } else if (peer.host.length > 0 && peer.port > 0) {
      this.bridge.startSendPaths(
        peer.host,
        peer.port,
        peer.nickname,
        peer.peerFingerprint.length > 0 ? peer.peerFingerprint : undefined,
        localPaths,
        true
      );
      this.emitStatus(this.status, `正在向已连接设备「${peer.nickname}」加密发送...`, true);
    }
  }

  private async exchangeOverBleClient(
    peer: BleDiscoveredPeer,
    initialPacket: Record<string, Object>,
    localPaths: string[],
    trustLongTerm: boolean
  ): Promise<void> {
    const sess = await this.openPeerPairingChar(peer.ble_address);
    const client = sess.client;
    const pairChar = sess.pairChar;
    try {
      await this.writeFramedPacket(client, pairChar, initialPacket);
      this.emitStatus(
        this.status,
        peer.trusted
          ? `已通过蓝牙向「${peer.nickname}」发送加密直连邀请...`
          : `已通过蓝牙发起连接，请在「${peer.nickname}」输入顶部显示的 6 位配对码`,
        true
      );

      // Run lossless Pull-Read reply loop in the background (so UI remains responsive)
      this.pollClientRepliesLoop(client, pairChar, peer, localPaths, trustLongTerm);
    } catch (err) {
      this.debugLog(`exchangeOverBleClient failed: ${String(err)}`);
      this.closeClientSafe(client);
      throw new Error(`蓝牙连接失败：${err instanceof Error ? err.message : String(err)}`);
    }
  }

  private async pollClientRepliesLoop(
    client: ble.GattClientDevice,
    pairChar: ble.BLECharacteristic,
    peer: BleDiscoveredPeer,
    localPaths: string[],
    trustLongTerm: boolean
  ): Promise<void> {
    const deadline = Date.now() + 125000;
    try {
      while (Date.now() < deadline) {
        const remaining = Math.max(1000, deadline - Date.now());
        const replyJson = await this.pullOnePacketFromServer(client, pairChar, remaining);
        if (!replyJson) {
          break;
        }
        const finished = await this.onClientReplyPacket(
          client,
          pairChar,
          peer,
          replyJson,
          localPaths,
          trustLongTerm
        );
        if (finished) {
          await this.delay(400);
          break;
        }
      }
    } catch (err) {
      this.debugLog(`pollClientRepliesLoop stopped: ${String(err)}`);
    } finally {
      this.closeClientSafe(client);
    }
  }

  private async onClientReplyPacket(
    client: ble.GattClientDevice,
    pairChar: ble.BLECharacteristic,
    peer: BleDiscoveredPeer,
    replyJson: string,
    localPaths: string[],
    trustLongTerm: boolean
  ): Promise<boolean> {
    try {
      const action = this.bridge.bleHandlePacket(replyJson);
      this.debugLog(`client reply action=${action.action} fp=${action.peer_fingerprint ?? ''}`);
      if (action.action === 'send_packet' && action.packet) {
        await this.writeFramedPacket(client, pairChar, action.packet);
        return false;
      }
      if (action.action === 'wait_on_hosted_ap') {
        const targetFp = action.peer_fingerprint && action.peer_fingerprint.length > 0
          ? action.peer_fingerprint
          : (peer.trusted_fingerprint ?? '');
        const targetNick = action.peer_nickname && action.peer_nickname.length > 0
          ? action.peer_nickname
          : peer.nickname;
        if (targetFp.length > 0 && localPaths.length > 0) {
          this.bridge.publishPullOffers(targetFp, localPaths);
          this.debugLog(`published ${localPaths.length} pull offer(s) for peer_fp=${targetFp.slice(0, 12)}`);
        }
        // Only write back `PinDirectCommit` (avoid echoing redundant `TrustedDirectReply` packets).
        if (action.reply_packet && action.reply_packet['kind'] === 'pin_direct_commit') {
          await this.writeFramedPacket(client, pairChar, action.reply_packet);
        }
        const ssid = this.wifiHost.getActiveSsid();
        const nextPeers = this.upsertConnectedPeer({
          peerFingerprint: targetFp,
          nickname: targetNick,
          transport: 'direct_wifi',
          host: '192.168.49.1',
          port: 0,
          ssid: ssid,
          bleAddress: peer.ble_address
        });
        this.emitStatus(
          {
            active: true,
            role: 'hosting_p2p',
            ssid: ssid,
            peerNickname: targetNick,
            detail: `已与「${targetNick}」直连 (${ssid})，等待对端确认保存`,
            bleDiag: this.status.bleDiag,
            connectedPeers: nextPeers
          },
          `配对成功！已向「${targetNick}」发布待发文件，对端接入热点后将立即弹出接收确认`,
          true
        );
        return true;
      }
      if (action.action === 'join_peer_ap' && action.creds) {
        if (action.reply_packet) {
          await this.writeFramedPacket(client, pairChar, action.reply_packet);
        }
        await this.wifiHost.joinCandidateWifi(action.creds);
        const targetNick = action.peer_nickname && action.peer_nickname.length > 0
          ? action.peer_nickname
          : peer.nickname;
        const targetFp = action.peer_fingerprint ?? '';
        const nextPeers = this.upsertConnectedPeer({
          peerFingerprint: targetFp,
          nickname: targetNick,
          transport: 'direct_wifi',
          host: action.creds.host_ip,
          port: action.creds.https_port,
          ssid: action.creds.ssid,
          bleAddress: peer.ble_address
        });
        this.emitStatus(
          {
            active: true,
            role: 'joined_candidate',
            ssid: action.creds.ssid,
            peerNickname: targetNick,
            detail: `正在接入「${targetNick}」的临时热点 ${action.creds.ssid}`,
            bleDiag: this.status.bleDiag,
            connectedPeers: nextPeers
          },
          `正在接入临时热点 ${action.creds.ssid}，接入后将自动开始传输`,
          true
        );
        await this.delay(3000);
        this.bridge.startSendPaths(
          action.creds.host_ip,
          action.creds.https_port,
          targetNick,
          targetFp.length > 0 ? targetFp : undefined,
          localPaths,
          trustLongTerm
        );
        return true;
      }
      if (action.action === 'failed') {
        this.emitStatus(this.status, `蓝牙直连失败：${action.reason ?? '已拒绝'}`, true);
        return true;
      }
      return false;
    } catch (err) {
      this.debugLog(`onClientReplyPacket error: ${String(err)}`);
      this.emitStatus(this.status, `蓝牙直连协商异常：${err instanceof Error ? err.message : String(err)}`, true);
      return true;
    }
  }

  private async writeFramedPacket(
    client: ble.GattClientDevice,
    pairChar: ble.BLECharacteristic,
    packetObj: Record<string, Object>
  ): Promise<void> {
    const frames = encodeGattFrames(JSON.stringify(packetObj), SAFE_GATT_CHUNK_BYTES);
    for (let i = 0; i < frames.length; i++) {
      const writeChar: ble.BLECharacteristic = {
        serviceUuid: pairChar.serviceUuid,
        characteristicUuid: pairChar.characteristicUuid,
        characteristicValue: frames[i],
        descriptors: pairChar.descriptors
      };
      await client.writeCharacteristicValue(writeChar, ble.GattWriteType.WRITE);
      await this.delay(15);
    }
  }

  private releaseReverseSession(sessionId: string, rev: ReverseClientSession): void {
    this.reverseClientSessions.delete(sessionId);
    this.closeClientSafe(rev.client);
    this.reverseCooldownMs.set(rev.peer.ble_address, Date.now() + 4000);
    this.reverseBusyDevices.delete(rev.peer.ble_address);
  }

  teardownTemporaryNetwork(): void {
    // Release any lingering Reverse-GATT client sessions so devices never stay stuck busy.
    this.reverseClientSessions.forEach((rev: ReverseClientSession) => {
      this.closeClientSafe(rev.client);
    });
    this.reverseClientSessions.clear();
    this.reverseBusyDevices.clear();
    try {
      this.bridge.stopDirectPullWatcher();
    } catch {
      // Ignore
    }
    const remainingPeers = this.status.connectedPeers.filter(
      (p: ConnectedPeerView) => p.transport !== 'direct_wifi'
    );
    const wasActive = this.status.active || remainingPeers.length !== this.status.connectedPeers.length;
    if (wasActive) {
      this.emitStatus(
        {
          active: false,
          role: 'none',
          ssid: '',
          peerNickname: '',
          detail: '',
          bleDiag: this.status.bleDiag,
          connectedPeers: remainingPeers
        },
        '正在关闭临时直连网络并恢复原网络...',
        false
      );
    }
    this.wifiHost.teardownDeferred(() => {
      if (wasActive) {
        this.emitStatus(this.status, '已关闭临时直连网络并恢复原网络', true);
      }
    });
  }

  private delay(ms: number): Promise<void> {
    return new Promise<void>((resolve) => {
      setTimeout(() => resolve(), ms);
    });
  }
}
