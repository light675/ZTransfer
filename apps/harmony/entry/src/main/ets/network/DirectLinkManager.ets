// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS NEXT router-less Direct-Link Manager:
 * - Discovers nearby Windows / HarmonyOS ZTransfer peers over BLE (`@kit.ConnectivityKit`).
 * - Runs all SPAKE2 + AES-256-GCM credential exchange inside shared Rust core (`NativeZTransferBridge`).
 * - Initiator-as-Hub: when sending without LAN, creates a temporary 5GHz/Auto Wi-Fi Direct group
 *   (`wifiManager.createGroup`) and sends encrypted credentials over BLE GATT; if `createGroup`
 *   fails, transparently role-swaps so Windows hosts the temporary Legacy AP instead.
 * - Receiver: joins peer's temporary Wi-Fi Direct AP via `wifiManager.addCandidateConfig` +
 *   `connectToCandidateConfig`, then cleans up via `removeCandidateConfig` / `removeGroup`.
 */

import { abilityAccessCtrl, common, Permissions } from '@kit.AbilityKit';
import { ble, wifiManager } from '@kit.ConnectivityKit';
import { util } from '@kit.ArkTS';
import {
  BleDeviceInfo,
  BleDiscoveredPeer,
  DirectApCredentials,
  DirectLinkActionResult,
  NativeZTransferBridge,
  VisibilityMode
} from './NativeBridge';

export const ZTRANSFER_BLE_SERVICE_UUID = '7a540001-5a54-4652-8000-00805f9b34fb';
export const ZTRANSFER_BLE_PAIRING_CHAR_UUID = '7a540002-5a54-4652-8000-00805f9b34fb';
export const ZTRANSFER_BLE_INFO_CHAR_UUID = '7a540003-5a54-4652-8000-00805f9b34fb';

export interface ActiveDirectNetworkStatus {
  active: boolean;
  role: 'none' | 'hosting_p2p' | 'joined_candidate';
  ssid: string;
  peerNickname: string;
  detail: string;
}

class GattFrameBuffer {
  private chunks: Uint8Array[] = [];
  private expectedLen: number = -1;
  private totalReceived: number = 0;

  push(data: Uint8Array): string | undefined {
    if (this.expectedLen < 0) {
      if (data.byteLength < 4 || data[0] !== 0x5A || data[1] !== 0x54) {
        // Fallback: single unframed JSON packet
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

export class DirectLinkManager {
  private bridge: NativeZTransferBridge;
  private gattServer: ble.GattServer | undefined = undefined;
  private isAdvertising: boolean = false;
  private isScanning: boolean = false;
  private inboundBuffers: Map<string, GattFrameBuffer> = new Map<string, GattFrameBuffer>();
  private sessionDeviceMap: Map<string, string> = new Map<string, string>();
  private probedDevices: Set<string> = new Set<string>();
  private activeCandidateNetId: number = -1;
  private hostingP2pGroup: boolean = false;
  private onStatusChange: (status: ActiveDirectNetworkStatus, toast?: string) => void;
  private status: ActiveDirectNetworkStatus = {
    active: false,
    role: 'none',
    ssid: '',
    peerNickname: '',
    detail: ''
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

  /**
   * Request runtime Bluetooth permission, then start BLE GATT server, advertising, and scanning.
   */
  async start(context: common.UIAbilityContext, visibility: VisibilityMode): Promise<boolean> {
    try {
      const atManager = abilityAccessCtrl.createAtManager();
      const perms: Permissions[] = ['ohos.permission.ACCESS_BLUETOOTH'];
      await atManager.requestPermissionsFromUser(context, perms);
    } catch {
      // User may already have granted or denied; BLE calls below handle gracefully.
    }

    try {
      this.setupGattServer();
      this.updateVisibilityAdvertising(visibility);
      this.startScan();
      return true;
    } catch {
      return false;
    }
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
    if (mode === 'invisible') {
      this.stopAdvertising();
      return;
    }
    if (this.isAdvertising) {
      return;
    }
    try {
      const setting: ble.AdvertiseSetting = {
        interval: 320,
        txPower: 0,
        connectable: true
      };
      const advData: ble.AdvertiseData = {
        serviceUuids: [ZTRANSFER_BLE_SERVICE_UUID],
        manufactureData: [],
        serviceData: [],
        includeDeviceName: false
      };
      ble.startAdvertising(setting, advData);
      this.isAdvertising = true;
    } catch {
      this.isAdvertising = false;
    }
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
    const infoChar: ble.BLECharacteristic = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
      characteristicUuid: ZTRANSFER_BLE_INFO_CHAR_UUID,
      characteristicValue: stringToArrayBuffer('{}'),
      descriptors: []
    };
    const pairChar: ble.BLECharacteristic = {
      serviceUuid: ZTRANSFER_BLE_SERVICE_UUID,
      characteristicUuid: ZTRANSFER_BLE_PAIRING_CHAR_UUID,
      characteristicValue: new ArrayBuffer(0),
      descriptors: []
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
    try {
      ble.on('BLEDeviceFind', (results: Array<ble.ScanResult>) => {
        for (let i = 0; i < results.length; i++) {
          const r = results[i];
          if (!r.deviceId || this.probedDevices.has(r.deviceId)) {
            continue;
          }
          this.probedDevices.add(r.deviceId);
          this.probeScannedBlePeer(r.deviceId, r.rssi);
        }
      });
      const filter: ble.ScanFilter = {
        serviceUuid: ZTRANSFER_BLE_SERVICE_UUID
      };
      ble.startBLEScan([filter]);
      this.isScanning = true;
    } catch {
      this.isScanning = false;
    }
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

  private async probeScannedBlePeer(deviceId: string, rssi: number): Promise<void> {
    const client = ble.createGattClientDevice(deviceId);
    try {
      client.connect();
      await this.delay(500);
      const services = await client.getServices();
      const targetSvc = services.find(
        (s: ble.GattService) => s.serviceUuid.toLowerCase() === ZTRANSFER_BLE_SERVICE_UUID
      );
      if (!targetSvc) {
        return;
      }
      const infoChar = targetSvc.characteristics.find(
        (c: ble.BLECharacteristic) => c.characteristicUuid.toLowerCase() === ZTRANSFER_BLE_INFO_CHAR_UUID
      );
      if (!infoChar) {
        return;
      }
      const readVal = await client.readCharacteristicValue(infoChar);
      const dec = util.TextDecoder.create('utf-8');
      const rawJson = dec.decodeToString(new Uint8Array(readVal.characteristicValue));
      if (!rawJson || rawJson === '{}') {
        return;
      }
      const parsed = JSON.parse(rawJson) as BleDeviceInfo;
      this.bridge.bleEvaluatePeer(parsed, deviceId, rssi);
    } catch {
      // Allow re-probing later if transient BLE connect fails.
      this.probedDevices.delete(deviceId);
    } finally {
      try {
        client.disconnect();
        client.close();
      } catch {
        // Ignore
      }
    }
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
        // Role swap: Windows couldn't host AP, so HarmonyOS hosts temporary P2P group!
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

  /**
   * Receiver submits a 6-digit PIN for an incoming BLE pairing session (`session_id` starts with `ble-`).
   * Automatically handles Role-Swap (creating a temporary P2P group if initiator cannot host an AP).
   */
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

  /**
   * Initiator-as-Hub: Start a temporary Wi-Fi Direct P2P group on HarmonyOS (`wifiManager.createGroup`),
   * seal its SSID/passphrase/IP inside AES-256-GCM (or SPAKE2 6-digit PIN), and deliver over BLE GATT.
   * If `createGroup` is unavailable, automatically requests Role-Swap so peer hosts the AP!
   */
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
      // Automatic Role-Swap fallback: ask peer (Windows) to host temporary AP instead.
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
      client.connect();
      await this.delay(600);
      try {
        client.setBLEMtuSize(512);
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

  /**
   * Create a temporary HarmonyOS Wi-Fi Direct P2P Group (`wifiManager.createGroup`)
   * without altering the user's personal cellular hotspot setting.
   */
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
        detail: `本机已建立临时直连热点 ${actualSsid}，等待「${peerNickname}」接入`
      },
      `已开启临时直连热点 ${actualSsid}`
    );

    return this.bridge.bleBuildTempCreds(role, actualSsid, actualPass, hostIp);
  }

  /**
   * Join peer's temporary Wi-Fi Direct AP using HarmonyOS application-scoped CandidateConfig
   * (does not pollute global Wi-Fi list; removed cleanly on teardown).
   */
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
        detail: `正在接入「${peerNickname}」的临时直连热点 ${creds.ssid}（请在系统弹窗点允许）`
      },
      `正在接入临时直连热点 ${creds.ssid}，请在系统提示中点允许`
    );
  }

  /**
   * Cleanly tear down ONLY app-owned temporary P2P group or app-added candidate Wi-Fi config.
   */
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
          detail: ''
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
