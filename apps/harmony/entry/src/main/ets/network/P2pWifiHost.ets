// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS Wi-Fi P2P temporary hotspot & candidate Wi-Fi coordinator.
 * Isolates `wifiManager` lifecycle and performs non-blocking async teardown so clicking
 * "关闭直连" updates UI instantly without freezing the ArkUI main thread.
 */

import { wifiManager } from '@kit.ConnectivityKit';
import { DirectApCredentials, NativeZTransferBridge } from './NativeBridge';

export class P2pWifiHost {
  private bridge: NativeZTransferBridge;
  private hostingP2pGroup: boolean = false;
  private activeCandidateNetId: number = -1;
  private currentSsid: string = '';
  private currentPassphrase: string = '';
  private currentHostIp: string = '192.168.49.1';
  private logFn: (msg: string) => void;

  constructor(bridge: NativeZTransferBridge, logFn: (msg: string) => void) {
    this.bridge = bridge;
    this.logFn = logFn;
  }

  isHosting(): boolean {
    return this.hostingP2pGroup;
  }

  getActiveSsid(): string {
    return this.currentSsid;
  }

  /**
   * Create (or reuse if already active) a DHCP-backed HarmonyOS Wi-Fi P2P Group (`192.168.49.1`).
   */
  async ensureTemporaryP2pGroup(
    role: 'initiator_hosts' | 'receiver_hosts'
  ): Promise<DirectApCredentials> {
    if (this.hostingP2pGroup && this.currentSsid.length > 0 && this.currentPassphrase.length > 0) {
      this.logFn(`reusing active P2P group ssid=${this.currentSsid} hostIp=${this.currentHostIp}`);
      return this.bridge.bleBuildTempCreds(role, this.currentSsid, this.currentPassphrase, this.currentHostIp);
    }

    const id = this.bridge.bleGenerateApIdentity();
    const p2pCfg: wifiManager.WifiP2PConfig = {
      deviceAddress: '',
      netId: -2,
      passphrase: id.passphrase,
      groupName: id.ssid,
      goBand: wifiManager.GroupOwnerBand.GO_BAND_AUTO
    };
    wifiManager.createGroup(p2pCfg);
    this.hostingP2pGroup = true;
    await this.delay(1100);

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
      // Keep defaults if P2P info settles slightly later.
    }

    this.currentSsid = actualSsid;
    this.currentPassphrase = actualPass;
    this.currentHostIp = hostIp;
    this.logFn(`P2P group active ssid=${actualSsid} hostIp=${hostIp}`);
    return this.bridge.bleBuildTempCreds(role, actualSsid, actualPass, hostIp);
  }

  async joinCandidateWifi(creds: DirectApCredentials): Promise<void> {
    this.logFn(`joining candidate Wi-Fi ssid=${creds.ssid} host=${creds.host_ip}:${creds.https_port}`);
    const cfg: wifiManager.WifiDeviceConfig = {
      ssid: creds.ssid,
      preSharedKey: creds.passphrase,
      securityType: wifiManager.WifiSecurityType.WIFI_SEC_TYPE_PSK
    };
    const netId = await wifiManager.addCandidateConfig(cfg);
    this.activeCandidateNetId = netId;
    wifiManager.connectToCandidateConfig(netId);
  }

  /**
   * Non-blocking teardown: clears local flags synchronously and schedules the slow
   * `wifiManager.removeGroup()` / `removeCandidateConfig()` IPC after the current UI frame
   * paints so the button tap never causes visible jank or stutter.
   */
  teardownDeferred(onFinished?: () => void): void {
    const needRemoveGroup = this.hostingP2pGroup;
    const candId = this.activeCandidateNetId;
    this.hostingP2pGroup = false;
    this.activeCandidateNetId = -1;
    this.currentSsid = '';
    this.currentPassphrase = '';

    if (!needRemoveGroup && candId < 0) {
      if (onFinished) {
        onFinished();
      }
      return;
    }

    setTimeout(() => {
      if (needRemoveGroup) {
        try {
          wifiManager.removeGroup();
          this.logFn('wifiManager.removeGroup() completed');
        } catch (err) {
          this.logFn(`wifiManager.removeGroup() warning: ${String(err)}`);
        }
      }
      if (candId >= 0) {
        try {
          wifiManager.removeCandidateConfig(candId);
          this.logFn(`wifiManager.removeCandidateConfig(${candId}) completed`);
        } catch (err) {
          this.logFn(`removeCandidateConfig warning: ${String(err)}`);
        }
      }
      if (onFinished) {
        onFinished();
      }
    }, 30);
  }

  private delay(ms: number): Promise<void> {
    return new Promise<void>((resolve) => {
      setTimeout(() => resolve(), ms);
    });
  }
}
