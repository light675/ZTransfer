// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS WLAN & temporary network coordinator.
 * Never switches Wi-Fi without explicit user consent, never tears down user hotspots,
 * and allows active encrypted Wi-Fi transfer to continue if BLE disconnects.
 */
import { wifiManager } from '@kit.ConnectivityKit';

export type HarmonyLinkMode = 'existing_lan' | 'wifi_direct_legacy_ap' | 'manual_hotspot';

export interface TemporaryWifiJoinResult {
  mode: HarmonyLinkMode;
  connected: boolean;
  networkId?: number;
  guidance: string;
}

export class WifiCoordinator {
  private appAddedNetworkId: number | undefined = undefined;

  isWifiActive(): boolean {
    try {
      return wifiManager.isWifiActive();
    } catch {
      return false;
    }
  }

  /**
   * Join a temporary Windows Wi-Fi Direct Legacy AP ONLY after user confirms
   * that existing Wi-Fi / internet access may temporarily pause.
   */
  async joinTemporaryAp(
    ssid: string,
    preSharedKey: string,
    userConfirmed: boolean
  ): Promise<TemporaryWifiJoinResult> {
    if (!userConfirmed) {
      return {
        mode: 'wifi_direct_legacy_ap',
        connected: false,
        guidance: '切换临时 Wi-Fi 前需先获得用户确认（可能会暂停当前网络）。'
      };
    }

    try {
      const config: wifiManager.WifiDeviceConfig = {
        ssid,
        preSharedKey,
        securityType: wifiManager.WifiSecurityType.WIFI_SEC_TYPE_PSK,
        isHiddenSsid: false
      };
      const netId = await wifiManager.addCandidateConfig(config);
      wifiManager.connectToCandidateConfig(netId);
      this.appAddedNetworkId = netId;
      return {
        mode: 'wifi_direct_legacy_ap',
        connected: true,
        networkId: netId,
        guidance: `已发起加入临时网络 ${ssid}。`
      };
    } catch (err) {
      return {
        mode: 'manual_hotspot',
        connected: false,
        guidance: `自动加入临时网络失败（${String(err)}），请改用手动热点连接并继续传输。`
      };
    }
  }

  /**
   * Release ONLY candidate Wi-Fi config created by ZTransfer; never disable user WLAN/hotspot.
   */
  async releaseAppTemporaryNetwork(): Promise<void> {
    if (this.appAddedNetworkId === undefined) {
      return;
    }
    try {
      await wifiManager.removeCandidateConfig(this.appAddedNetworkId);
    } catch {
      // Ignore cleanup errors if system already removed candidate config.
    } finally {
      this.appAddedNetworkId = undefined;
    }
  }
}
