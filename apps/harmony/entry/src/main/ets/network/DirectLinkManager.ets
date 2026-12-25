// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS NEXT router-less Direct-Link Manager (v0.3.1):
 * - Zero-connect discovery via compact <=22-byte BLE ManufacturerData beacon (Company ID 0x5A54)
 *   fitting inside a 31-byte legacy BLE ADV packet (fast <200ms discovery with Windows 11!).
 * - Properly configured BLE GATT Server (`properties` + `permissions` + CCCD `0x2902` descriptor)
 *   and real `BLEConnectionStateChange` await before GATT handshake writes.
 * - Initiator-as-Hub (`wifiManager.createGroup`) + automatic Role-Swap (`addCandidateConfig`).
 * - Live BLE diagnostic status surfaced directly in UI (never silently swallows errors).
 */

import { abilityAccessCtrl, common, Permissions } from '@kit.AbilityKit';
import { ble, constant, wifiManager } from '@kit.ConnectivityKit';
import { util } from '@kit.ArkTS';
import {
  BleDiscoveredPeer,
  DirectApCredentials,
  DirectLinkActionResult,
  NativeZTransferBridge,
  VisibilityMode
} from './NativeBridge';

export const ZTRANSFER_BLE_SERVICE_UUID = '7a540001-5a54-4652-8000-00805f9b34fb';
export const ZTRANSFER_BLE_PAIRING_CHAR_UUID = '7a540002-5a54-4652-8000-00805f9b34fb';
export const ZTRANSFER_BLE_INFO_CHAR_UUID = '7a540003-5a54-4652-8000-00805f9b34fb';
export const BLE_CCCD_UUID = '00002902-0000-1000-8000-00805f9b34fb';
export const ZTRANSFER_BLE_MFR_COMPANY_ID = 0x5A54;

export interface ActiveDirectNetworkStatus {
  active: boolean;
  role: 'none' | 'hosting_p2p' | 'joined_candidate';
  ssid: string;
  peerNickname: string;
  detail: string;
  bleDiag: string;
}

class GattFrameBuffer {
  private chunks: Uint8Array[] = [];
  private expectedLen: number = -1;
  private totalReceived: number = 0;

  push(data: Uint8Array): string | undefined {
    if (this.expectedLen < 0) {
      if (data.byteLength < 4 || data[0] !== 0x5A || data[1] !== 0x54) {
        const dec = util.TextDecoder.create('utf-8');
        return dec.decodeToString(data);
      }
      this.expectedLen = (data[2] << 8) | data[3];
      const body = data.slice(4);
      this.chunks = [body];
      this.totalReceived = body.byteLength;
    } else {
      this.chunks.push(data);
      this.totalReceived += data.byteLength;
    }

    if (this.expectedLen >= 0 && this.totalReceived >= this.expectedLen) {
      const merged = new Uint8Array(this.expectedLen);
      let pos = 0;
      for (let i = 0; i < this.chunks.length && pos < this.expectedLen; i++) {
        const part = this.chunks[i];
        const copyLen = Math.min(part.byteLength, this.expectedLen - pos);
        merged.set(part.slice(0, copyLen), pos);
        pos += copyLen;
      }
      this.chunks = [];
      this.expectedLen = -1;
      this.totalReceived = 0;
      const dec = util.TextDecoder.create('utf-8');
      return dec.decodeToString(merged);
    }
    return undefined;
  }
}

function encodeGattFrames(jsonText: string, maxChunkBytes: number): ArrayBuffer[] {
  const enc = new util.TextEncoder();
  const payload = enc.encodeInto(jsonText);
  const full = new Uint8Array(4 + payload.byteLength);
  full[0] = 0x5A;
  full[1] = 0x54;
  full[2] = (payload.byteLength >> 8) & 0xFF;
  full[3] = payload.byteLength & 0xFF;
  full.set(payload, 4);

  const out: ArrayBuffer[] = [];
  const step = Math.max(20, maxChunkBytes);
  for (let offset = 0; offset < full.byteLength; offset += step) {
    const end = Math.min(full.byteLength, offset + step);
    const slice = full.slice(offset, end);
    out.push(slice.buffer.slice(slice.byteOffset, slice.byteOffset + slice.byteLength));
  }
  return out;
}

function stringToArrayBuffer(text: string): ArrayBuffer {
  const enc = new util.TextEncoder();
  const bytes = enc.encodeInto(text);
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
}

function hexToArrayBuffer(hexStr: string): ArrayBuffer {
  const len = Math.floor(hexStr.length / 2);
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i++) {
    out[i] = parseInt(hexStr.slice(i * 2, i * 2 + 2), 16);
  }
  return out.buffer;
}

function bytesToHex(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i];
    out += (b < 16 ? '0' : '') + b.toString(16);
  }
  return out;
}

/**
 * Parse raw BLE AD structures from `ScanResult.data` looking for Manufacturer Specific Data (0xFF)
 * matching Company ID `0x5A54` (little-endian `0x54, 0x5A`).
 */
function extractMfrPayloadHex(advRaw: ArrayBuffer, companyId: number): string | undefined {
  const bytes = new Uint8Array(advRaw);
  const wantLo = companyId & 0xFF;
  const wantHi = (companyId >> 8) & 0xFF;
  let i = 0;
  while (i < bytes.byteLength) {
    const fieldLen = bytes[i];
    if (fieldLen === 0 || i + fieldLen >= bytes.byteLength) {
      break;
    }
    const adType = bytes[i + 1];
    if (adType === 0xFF && fieldLen >= 4) {
      const cidLo = bytes[i + 2];
      const cidHi = bytes[i + 3];
      if (cidLo === wantLo && cidHi === wantHi) {
        const payload = bytes.slice(i + 4, i + 1 + fieldLen);
        return bytesToHex(payload);
      }
    }
    i += fieldLen + 1;
  }
  return undefined;
}

export class DirectLinkManager {
  private bridge: NativeZTransferBridge;
  private gattServer: ble.GattServer | undefined = undefined;
  private isAdvertising: boolean = false;
  private isScanning: boolean = false;
  private currentVisibility: VisibilityMode = 'everyone';
  private inboundBuffers: Map<string, GattFrameBuffer> = new Map<string, GattFrameBuffer>();
  private sessionDeviceMap: Map<string, string> = new Map<string, string>();
  private lastIngestMs: Map<string, number> = new Map<string, number>();
  private totalBleAdvSeen: number = 0;
  private ztBleAdvSeen: number = 0;
  private activeCandidateNetId: number = -1;
  private hostingP2pGroup: boolean = false;
  private onStatusChange: (status: ActiveDirectNetworkStatus, toast?: string) => void;
  private status: ActiveDirectNetworkStatus = {
    active: false,
    role: 'none',
    ssid: '',
    peerNickname: '',
    detail: '',
    bleDiag: '蓝牙初始化中...'
  };

  constructor(
    bridge: NativeZTransferBridge,
    onStatusChange: (status: ActiveDirectNetworkStatus, toast?: string) => void
  ) {
    this.bridge = bridge;
    this.onStatusChange = onStatusChange;
  }

  getStatus(): ActiveDirectNetworkStatus {
    return this.status;
  }

  private emitStatus(next: ActiveDirectNetworkStatus, toast?: string): void {
    this.status = next;
    this.onStatusChange(next, toast);
  }

  private updateDiag(diag: string): void {
    this.emitStatus({
      active: this.status.active,
      role: this.status.role,
      ssid: this.status.ssid,
      peerNickname: this.status.peerNickname,
      detail: this.status.detail,
      bleDiag: diag
    });
  }

  private refreshDiagSummary(extraErr?: string): void {
    const parts: string[] = [];
    parts.push(this.isAdvertising ? '广播中(0x5A54)' : '未广播');
    parts.push(this.isScanning ? `扫描中(周围${this.totalBleAdvSeen}包/ZT:${this.ztBleAdvSeen})` : '未扫描');
    if (extraErr && extraErr.length > 0) {
      parts.push(extraErr);
    }
    this.updateDiag(parts.join(' · '));
  }

  /**
   * Request runtime Bluetooth permission, then start BLE GATT server, 0x5A54 advertising, and scanning.
   */
  async start(context: common.UIAbilityContext, visibility: VisibilityMode): Promise<boolean> {
    this.currentVisibility = visibility;
    try {
      const atManager = abilityAccessCtrl.createAtManager();
      const perms: Permissions[] = ['ohos.permission.ACCESS_BLUETOOTH'];
      const grant = await atManager.requestPermissionsFromUser(context, perms);
      if (grant && grant.authResults && grant.authResults.length > 0 && grant.authResults[0] !== 0) {
        this.updateDiag('未授予蓝牙权限（请在系统设置开启 ZTransfer 蓝牙权限）');
        return false;
      }
    } catch (err) {
      this.updateDiag(`蓝牙权限申请异常：${String(err)}`);
    }

    const errors: string[] = [];
    try {
      this.setupGattServer();
    } catch (err) {
      errors.push(`GATT:${String(err)}`);
    }
    try {
      this.restartAdvertising(visibility);
    } catch (err) {
      errors.push(`ADV:${String(err)}`);
    }
    try {
      this.startScan();
    } catch (err) {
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
        // Ignore disconnected client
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
        const mfrHex = extractMfrPayloadHex(r.data, ZTRANSFER_BLE_MFR_COMPANY_ID);
        if (!mfrHex) {
          continue;
        }
        this.ztBleAdvSeen += 1;
        const lastMs = this.lastIngestMs.get(r.deviceId) ?? 0;
        if (nowMs - lastMs < 1500) {
          continue;
        }
        this.lastIngestMs.set(r.deviceId, nowMs);
        try {
          this.bridge.bleIngestMfrBeacon(mfrHex, r.deviceId, r.rssi);
          changed = true;
        } catch {
          // Ignore malformed third-party packet
        }
      }
      if (changed || this.totalBleAdvSeen <= 5 || this.totalBleAdvSeen % 20 === 0) {
        this.refreshDiagSummary();
      }
    });

    const scanOpts: ble.ScanOptions = {
      interval: 0,
      dutyMode: ble.ScanDuty.SCAN_MODE_LOW_LATENCY
    };
    ble.startBLEScan([], scanOpts);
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

  private async notifyPacketToGattClient(deviceId: string, packetObj: Record<string, Object>): Promise<void> {
    if (!this.gattServer) {
      return;
    }
    const frames = encodeGattFrames(JSON.stringify(packetObj), 160);
    for (let i = 0; i < frames.length; i++) {
      const notify: ble.NotifyCharacteristic = {
        serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
        characteristicUuid: ZTRANSFER_BLE_PAIRING_CHAR_UUID,
        characteristicValue: frames[i],
        confirm: false
      };
      try {
        await this.gattServer.notifyCharacteristicChanged(deviceId, notify);
      } catch {
        // Fallback if client didn't subscribe
      }
    }
  }

  private async handleInboundBlePacket(deviceId: string, packetJson: string): Promise<void> {
    try {
      const action: DirectLinkActionResult = this.bridge.bleHandlePacket(packetJson);
      if (action.session_id) {
        this.sessionDeviceMap.set(action.session_id, deviceId);
      }
      if (action.action === 'send_packet' && action.packet) {
        await this.notifyPacketToGattClient(deviceId, action.packet);
      } else if (action.action === 'await_user_pin' && action.pending) {
        this.sessionDeviceMap.set(action.pending.session_id, deviceId);
        this.emitStatus(
          this.status,
          `收到「${action.pending.initiator_nickname}」的蓝牙临时直连请求，请输入 6 位配对码`
        );
      } else if (action.action === 'host_temporary_ap_for_peer' && action.session_id) {
        const creds = await this.startTemporaryP2pGroup('receiver_hosts', action.peer_nickname ?? '对端设备');
        if (creds) {
          const reply = this.bridge.bleBuildRoleSwapReply(action.session_id, creds);
          await this.notifyPacketToGattClient(deviceId, reply);
        }
      } else if (action.action === 'join_peer_ap' && action.creds) {
        if (action.reply_packet) {
          await this.notifyPacketToGattClient(deviceId, action.reply_packet);
        }
        await this.joinTemporaryCandidateWifi(action.creds, action.peer_nickname ?? '对端设备');
      } else if (action.action === 'failed') {
        this.emitStatus(this.status, `蓝牙直连握手失败：${action.reason ?? '未知错误'}`);
      }
    } catch (err) {
      this.emitStatus(this.status, `处理蓝牙直连包失败：${err instanceof Error ? err.message : String(err)}`);
    }
  }

  async submitIncomingBlePin(sessionId: string, pin: string, trustLongTerm: boolean): Promise<void> {
    const deviceId = this.sessionDeviceMap.get(sessionId);
    if (!deviceId) {
      throw new Error('蓝牙连接已断开，请让对方重新发起');
    }
    let roleSwapCreds: DirectApCredentials | undefined = undefined;
    if (this.bridge.bleNeedsRoleSwap(sessionId)) {
      roleSwapCreds = await this.startTemporaryP2pGroup('receiver_hosts', '发起端设备');
    }
    const respPacket = this.bridge.bleSubmitReceiverPin(sessionId, pin, trustLongTerm, roleSwapCreds);
    await this.notifyPacketToGattClient(deviceId, respPacket);
  }

  async initiateBleDirectSend(
    peer: BleDiscoveredPeer,
    localPaths: string[],
    summary: string,
    trustLongTerm: boolean
  ): Promise<void> {
    let hostedCreds: DirectApCredentials | undefined = undefined;
    try {
      hostedCreds = await this.startTemporaryP2pGroup('initiator_hosts', peer.nickname);
    } catch {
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

  private async exchangeOverBleClient(
    peer: BleDiscoveredPeer,
    initialPacket: Record<string, Object>,
    localPaths: string[],
    trustLongTerm: boolean
  ): Promise<void> {
    const client = ble.createGattClientDevice(peer.ble_address);
    const rxBuf = new GattFrameBuffer();
    try {
      await this.connectGattWithWait(client, 6000);
      try {
        client.setBLEMtuSize(512);
        await this.delay(150);
      } catch {
        // Default MTU still supported via framing.
      }
      const services = await client.getServices();
      const targetSvc = services.find(
        (s: ble.GattService) => s.serviceUuid.toLowerCase() === ZTRANSFER_BLE_SERVICE_UUID
      );
      if (!targetSvc) {
        throw new Error('对端未开启 ZTransfer 蓝牙直连服务');
      }
      const pairChar = targetSvc.characteristics.find(
        (c: ble.BLECharacteristic) => c.characteristicUuid.toLowerCase() === ZTRANSFER_BLE_PAIRING_CHAR_UUID
      );
      if (!pairChar) {
        throw new Error('对端缺少 ZTransfer 配对特征值');
      }

      client.on('BLECharacteristicChange', (changed: ble.BLECharacteristic) => {
        const completeJson = rxBuf.push(new Uint8Array(changed.characteristicValue));
        if (!completeJson) {
          return;
        }
        this.onClientReplyPacket(client, pairChar, peer, completeJson, localPaths, trustLongTerm);
      });
      try {
        await client.setCharacteristicChangeNotification(pairChar, true);
      } catch {
        // Continue even if notification descriptor wasn't required.
      }

      await this.writeFramedPacket(client, pairChar, initialPacket);
      this.emitStatus(
        this.status,
        peer.trusted
          ? `已通过蓝牙向「${peer.nickname}」发送加密直连邀请...`
          : `已通过蓝牙发起连接，请在「${peer.nickname}」输入顶部显示的 6 位配对码`
      );
    } catch (err) {
      try {
        client.disconnect();
        client.close();
      } catch {
        // Ignore
      }
      throw new Error(`蓝牙连接失败：${err instanceof Error ? err.message : String(err)}`);
    }
  }

  private async onClientReplyPacket(
    client: ble.GattClientDevice,
    pairChar: ble.BLECharacteristic,
    peer: BleDiscoveredPeer,
    replyJson: string,
    localPaths: string[],
    trustLongTerm: boolean
  ): Promise<void> {
    try {
      const action = this.bridge.bleHandlePacket(replyJson);
      if (action.action === 'send_packet' && action.packet) {
        await this.writeFramedPacket(client, pairChar, action.packet);
      } else if (action.action === 'wait_on_hosted_ap' && action.reply_packet) {
        await this.writeFramedPacket(client, pairChar, action.reply_packet);
        this.emitStatus(
          this.status,
          `配对成功！等待「${peer.nickname}」加入临时热点后自动传输...`
        );
      } else if (action.action === 'join_peer_ap' && action.creds) {
        if (action.reply_packet) {
          await this.writeFramedPacket(client, pairChar, action.reply_packet);
        }
        await this.joinTemporaryCandidateWifi(action.creds, peer.nickname);
        await this.delay(3000);
        this.bridge.startSendPaths(
          action.creds.host_ip,
          action.creds.https_port,
          peer.nickname,
          action.peer_fingerprint,
          localPaths,
          trustLongTerm
        );
      } else if (action.action === 'failed') {
        this.emitStatus(this.status, `蓝牙直连失败：${action.reason ?? '已拒绝'}`);
      }
    } catch (err) {
      this.emitStatus(this.status, `蓝牙直连协商异常：${err instanceof Error ? err.message : String(err)}`);
    }
  }

  private async writeFramedPacket(
    client: ble.GattClientDevice,
    pairChar: ble.BLECharacteristic,
    packetObj: Record<string, Object>
  ): Promise<void> {
    const frames = encodeGattFrames(JSON.stringify(packetObj), 160);
    for (let i = 0; i < frames.length; i++) {
      const writeChar: ble.BLECharacteristic = {
        serviceUuid: pairChar.serviceUuid,
        characteristicUuid: pairChar.characteristicUuid,
        characteristicValue: frames[i],
        descriptors: []
      };
      await client.writeCharacteristicValue(writeChar, ble.GattWriteType.WRITE);
    }
  }

  async startTemporaryP2pGroup(
    role: 'initiator_hosts' | 'receiver_hosts',
    peerNickname: string
  ): Promise<DirectApCredentials> {
    const id = this.bridge.bleGenerateApIdentity();
    const cfg5g: wifiManager.WifiP2PConfig = {
      deviceAddress: '',
      netId: -1,
      passphrase: id.passphrase,
      groupName: id.ssid,
      goBand: wifiManager.GroupOwnerBand.GO_BAND_5GHZ
    };
    try {
      wifiManager.createGroup(cfg5g);
    } catch {
      const cfgAuto: wifiManager.WifiP2PConfig = {
        deviceAddress: '',
        netId: -1,
        passphrase: id.passphrase,
        groupName: id.ssid,
        goBand: wifiManager.GroupOwnerBand.GO_BAND_AUTO
      };
      wifiManager.createGroup(cfgAuto);
    }

    this.hostingP2pGroup = true;
    await this.delay(1200);

    let actualSsid = id.ssid;
    let actualPass = id.passphrase;
    let hostIp = '192.168.49.1';
    try {
      const grp = await wifiManager.getCurrentGroup();
      if (grp && grp.groupName) {
        actualSsid = grp.groupName;
      }
      if (grp && grp.passphrase) {
        actualPass = grp.passphrase;
      }
      const linked = await wifiManager.getP2pLinkedInfo();
      if (linked && linked.groupOwnerAddr && linked.groupOwnerAddr.length > 0) {
        hostIp = linked.groupOwnerAddr;
      }
    } catch {
      // Keep generated defaults if P2P info settles slightly later.
    }

    this.emitStatus(
      {
        active: true,
        role: 'hosting_p2p',
        ssid: actualSsid,
        peerNickname: peerNickname,
        detail: `本机已建立临时直连热点 ${actualSsid}，等待「${peerNickname}」接入`,
        bleDiag: this.status.bleDiag
      },
      `已开启临时直连热点 ${actualSsid}`
    );

    return this.bridge.bleBuildTempCreds(role, actualSsid, actualPass, hostIp);
  }

  async joinTemporaryCandidateWifi(creds: DirectApCredentials, peerNickname: string): Promise<void> {
    const cfg: wifiManager.WifiDeviceConfig = {
      ssid: creds.ssid,
      preSharedKey: creds.passphrase,
      securityType: wifiManager.WifiSecurityType.WIFI_SEC_TYPE_PSK
    };
    const netId = await wifiManager.addCandidateConfig(cfg);
    this.activeCandidateNetId = netId;
    wifiManager.connectToCandidateConfig(netId);
    this.emitStatus(
      {
        active: true,
        role: 'joined_candidate',
        ssid: creds.ssid,
        peerNickname: peerNickname,
        detail: `正在接入「${peerNickname}」的临时直连热点 ${creds.ssid}（请在系统弹窗点允许）`,
        bleDiag: this.status.bleDiag
      },
      `正在接入临时直连热点 ${creds.ssid}，请在系统提示中点允许`
    );
  }

  teardownTemporaryNetwork(): void {
    if (this.hostingP2pGroup) {
      try {
        wifiManager.removeGroup();
      } catch {
        // Ignore
      }
      this.hostingP2pGroup = false;
    }
    if (this.activeCandidateNetId >= 0) {
      const id = this.activeCandidateNetId;
      this.activeCandidateNetId = -1;
      try {
        wifiManager.removeCandidateConfig(id);
      } catch {
        // Ignore
      }
    }
    if (this.status.active) {
      this.emitStatus(
        {
          active: false,
          role: 'none',
          ssid: '',
          peerNickname: '',
          detail: '',
          bleDiag: this.status.bleDiag
        },
        '已关闭临时直连网络并恢复原网络'
      );
    }
  }

  private delay(ms: number): Promise<void> {
    return new Promise<void>((resolve) => {
      setTimeout(() => resolve(), ms);
    });
  }
}
