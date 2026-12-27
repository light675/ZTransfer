// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { wifiManager } from '@kit.ConnectivityKit';
import { BusinessError, deviceInfo } from '@kit.BasicServicesKit';
import { HotspotInvite } from '../model/HotspotInvite';

export interface P2pStatus {
  idle: boolean;
  owner: boolean;
  ip: string;
}

export interface GroupDetails {
  owner: boolean;
  name: string;
  password: string;
  ip: string;
  id: number;
}

export interface StationDetails {
  ssid: string;
  address: number;
  gateway: number;
  server: number;
}

export const MANUAL: string = '当前设备无法自动建立临时热点。请由发送端在系统设置中开热点，接收端加入后再扫普通连接码。';

export class ManualJoinError extends Error {
  constructor() {
    super('未能加入电脑热点，请在系统 Wi-Fi 列表中选择电脑上显示的名称，再改扫普通码');
  }
}

function wifiError(code: number): Error {
  switch (code) {
    case 201: return new Error('未获 Wi-Fi 操作许可，请手动连接后再扫码');
    case 401: return new Error('系统不接受本次 Wi-Fi 参数，请重新生成热点码。仍失败可改用电脑开热点');
    case 801: return new Error('本机不支持此 Wi-Fi 直连操作，请改用系统个人热点');
    case 2801000: return new Error('系统未能完成 Wi-Fi 直连操作，请检查投屏或其他直连是否正在使用');
    case 2501001:
    case 2801001: return new Error('请先在系统设置中打开 Wi-Fi');
    case 2501005: return new Error('等待系统确认超时，请重新扫码');
    case 2501006: return new Error('已取消加入电脑热点');
    case 2501000: return new ManualJoinError();
    default: return new Error(MANUAL);
  }
}

// Platform calls are isolated here. No BLE, saved-network or personal
// hotspot configuration APIs. The emulator replaces this driver only.
export class HotspotRadio {
  ready(host: string): void {
    let enabled: boolean;
    let tethering: boolean;
    try {
      enabled = canIUse('SystemCapability.Communication.WiFi.STA') && wifiManager.isWifiActive();
      tethering = deviceInfo.sdkApiVersion >= 15 && canIUse('SystemCapability.Communication.WiFi.AP.Core') &&
        wifiManager.isHotspotActive();
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
    if (tethering) {
      throw new Error('个人热点已开启。请让电脑直接加入它，然后在同网设备中选择电脑');
    }
    if (!enabled) {
      throw new Error('请先在系统设置中打开 Wi-Fi。若不支持直连，可使用手动热点');
    }
    if (host === 'phone' && !canIUse('SystemCapability.Communication.WiFi.P2P')) {
      throw new Error(MANUAL);
    }
  }

  async status(): Promise<P2pStatus> {
    try {
      const link = await wifiManager.getP2pLinkedInfo();
      return {
        idle: link.connectState === wifiManager.P2pConnectState.DISCONNECTED,
        owner: link.connectState === wifiManager.P2pConnectState.CONNECTED && link.isGroupOwner,
        ip: link.groupOwnerAddr
      };
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  async details(): Promise<GroupDetails> {
    try {
      const info = await wifiManager.getCurrentGroup();
      return { owner: info.isP2pGo, name: info.groupName, password: info.passphrase,
        ip: info.goIpAddress, id: info.networkId };
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  create(ticket: HotspotInvite): void {
    const config: wifiManager.WifiP2PConfig = {
      deviceAddress: '00:00:00:00:00:00',
      netId: -1,
      groupName: ticket.ssid,
      passphrase: ticket.passphrase,
      goBand: wifiManager.GroupOwnerBand.GO_BAND_AUTO
    };
    try {
      wifiManager.createGroup(config);
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  remove(): void {
    try {
      wifiManager.removeGroup();
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  async add(ticket: HotspotInvite): Promise<number> {
    const config: wifiManager.WifiDeviceConfig = {
      ssid: ticket.ssid,
      preSharedKey: ticket.passphrase,
      securityType: wifiManager.WifiSecurityType.WIFI_SEC_TYPE_PSK
    };
    try {
      return await wifiManager.addCandidateConfig(config);
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  async join(id: number): Promise<void> {
    try {
      if (deviceInfo.sdkApiVersion >= 20) {
        await wifiManager.connectToCandidateConfigWithUserAction(id);
      } else {
        wifiManager.connectToCandidateConfig(id);
      }
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  async forget(id: number): Promise<void> {
    try {
      await wifiManager.removeCandidateConfig(id);
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }

  async station(): Promise<StationDetails> {
    try {
      const wifi = await wifiManager.getLinkedInfo();
      const ip = wifiManager.getIpInfo();
      return { ssid: wifi.ssid, address: ip.ipAddress, gateway: ip.gateway, server: ip.serverIp };
    } catch (err) {
      throw wifiError((err as BusinessError).code);
    }
  }
}
