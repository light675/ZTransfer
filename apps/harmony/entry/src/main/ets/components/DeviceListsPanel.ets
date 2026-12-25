// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Modular 3-list device panel component for HarmonyOS:
 * 1. Connected Devices (deduplicated out of LAN/BLE discovery lists)
 * 2. LAN Devices (with exclusive LAN multi-select mode)
 * 3. BLE Discovered Devices (with exclusive BLE multi-select Option A queue mode)
 */

import { BleDiscoveredPeer, DiscoveredDevice } from '../network/NativeBridge';
import { ConnectedPeerView } from '../network/DirectLinkManager';

@Component
export struct DeviceListsPanel {
  @Prop connectedPeers: ConnectedPeerView[] = [];
  @Prop nearbyDevices: DiscoveredDevice[] = [];
  @Prop blePeers: BleDiscoveredPeer[] = [];
  @Prop bleDiag: string = '';
  @Prop bleQueueStatus: string = '';

  @State multiMode: 'none' | 'lan' | 'ble' = 'none';
  @State selectedLanIds: string[] = [];
  @State selectedBleIds: string[] = [];

  onSendConnected: (peer: ConnectedPeerView) => void = () => {};
  onDisconnectConnected: (peer: ConnectedPeerView) => void = () => {};
  onSendLan: (dev: DiscoveredDevice) => void = () => {};
  onSendLanBatch: (devs: DiscoveredDevice[]) => void = () => {};
  onSendBle: (peer: BleDiscoveredPeer) => void = () => {};
  onSendBleBatch: (peers: BleDiscoveredPeer[]) => void = () => {};

  private isLanConnected(dev: DiscoveredDevice): boolean {
    for (let i = 0; i < this.connectedPeers.length; i++) {
      const c = this.connectedPeers[i];
      if (dev.trusted_fingerprint && c.peerFingerprint === dev.trusted_fingerprint) {
        return true;
      }
      if (c.host.length > 0 && c.host === dev.host && c.port === dev.port) {
        return true;
      }
      if (c.transport === 'direct_wifi' && dev.host.startsWith('192.168.49.')) {
        return true;
      }
    }
    return false;
  }

  private isBleConnected(peer: BleDiscoveredPeer): boolean {
    for (let i = 0; i < this.connectedPeers.length; i++) {
      const c = this.connectedPeers[i];
      if (peer.trusted_fingerprint && c.peerFingerprint === peer.trusted_fingerprint) {
        return true;
      }
      if (c.bleAddress.length > 0 && c.bleAddress === peer.ble_address) {
        return true;
      }
      if (
        c.transport === 'direct_wifi' &&
        c.nickname.length > 0 &&
        peer.nickname.length > 0 &&
        (c.nickname === peer.nickname ||
          c.nickname.startsWith(peer.nickname) ||
          peer.nickname.startsWith(c.nickname))
      ) {
        return true;
      }
    }
    return false;
  }

  private filteredLanDevices(): DiscoveredDevice[] {
    return this.nearbyDevices.filter((d: DiscoveredDevice) => !this.isLanConnected(d));
  }

  private filteredBlePeers(): BleDiscoveredPeer[] {
    return this.blePeers.filter((p: BleDiscoveredPeer) => !this.isBleConnected(p));
  }

  private toggleMultiMode(next: 'lan' | 'ble'): void {
    if (this.multiMode === next) {
      this.multiMode = 'none';
    } else {
      this.multiMode = next;
    }
    this.selectedLanIds = [];
    this.selectedBleIds = [];
  }

  private toggleLanItem(id: string): void {
    if (this.selectedLanIds.includes(id)) {
      this.selectedLanIds = this.selectedLanIds.filter((x: string) => x !== id);
    } else {
      this.selectedLanIds = [...this.selectedLanIds, id];
    }
  }

  private toggleBleItem(id: string): void {
    if (this.selectedBleIds.includes(id)) {
      this.selectedBleIds = this.selectedBleIds.filter((x: string) => x !== id);
    } else {
      this.selectedBleIds = [...this.selectedBleIds, id];
    }
  }

  build() {
    Column({ space: 10 }) {
      // 1. Connected Devices Section
      if (this.connectedPeers.length > 0) {
        Column({ space: 8 }) {
          Row() {
            Text(`已连接设备 (${this.connectedPeers.length})`)
              .fontSize(14)
              .fontWeight(FontWeight.Medium)
              .fontColor('#56D364')
              .layoutWeight(1)
            Text('已从发现列表移入')
              .fontSize(11)
              .fontColor('#8B9BB0')
          }
          .width('100%')

          ForEach(this.connectedPeers, (peer: ConnectedPeerView) => {
            Row({ space: 8 }) {
              Column({ space: 3 }) {
                Text(peer.nickname)
                  .fontSize(15)
                  .fontWeight(FontWeight.Medium)
                  .fontColor('#EEF3F8')
                Text(peer.transport === 'direct_wifi' ? `直连热点 ${peer.ssid}` : '局域网已连接')
                  .fontSize(11)
                  .fontColor('#56D364')
              }
              .layoutWeight(1)
              .alignItems(HorizontalAlign.Start)

              Button('发送')
                .fontSize(12)
                .backgroundColor('#2EA043')
                .onClick(() => {
                  this.onSendConnected(peer);
                })
              Button('断开')
                .fontSize(12)
                .backgroundColor('#3A1D1F')
                .fontColor('#FF7B72')
                .onClick(() => {
                  this.onDisconnectConnected(peer);
                })
            }
            .width('100%')
            .padding(10)
            .borderRadius(10)
            .backgroundColor('#14261C')
          }, (peer: ConnectedPeerView) => `${peer.transport}:${peer.peerFingerprint}:${peer.host}`)
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')
      }

      // 2. LAN Devices Section
      Column({ space: 8 }) {
        Row({ space: 8 }) {
          Text('局域网设备')
            .fontSize(14)
            .fontWeight(FontWeight.Medium)
            .fontColor('#EEF3F8')
            .layoutWeight(1)
          if (this.multiMode === 'lan' && this.selectedLanIds.length > 0) {
            Button(`群发 (${this.selectedLanIds.length})`)
              .fontSize(11)
              .backgroundColor('#2F81F7')
              .onClick(() => {
                const chosen = this.filteredLanDevices().filter((d: DiscoveredDevice) =>
                  this.selectedLanIds.includes(d.id)
                );
                this.multiMode = 'none';
                this.selectedLanIds = [];
                if (chosen.length > 0) {
                  this.onSendLanBatch(chosen);
                }
              })
          }
          Button(this.multiMode === 'lan' ? '退出多选' : '多选')
            .fontSize(11)
            .backgroundColor(this.multiMode === 'lan' ? '#2F81F7' : '#1C2531')
            .onClick(() => {
              this.toggleMultiMode('lan');
            })
        }
        .width('100%')

        if (this.filteredLanDevices().length === 0) {
          Text('暂无未连接的局域网设备（校园网隔离时请使用下方蓝牙发现列表）')
            .fontSize(12)
            .fontColor('#8B9BB0')
            .width('100%')
        }

        ForEach(this.filteredLanDevices(), (dev: DiscoveredDevice) => {
          Row({ space: 10 }) {
            if (this.multiMode === 'lan') {
              Text(this.selectedLanIds.includes(dev.id) ? '☑' : '☐')
                .fontSize(18)
                .fontColor('#2F81F7')
            }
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

            if (this.multiMode !== 'lan') {
              Button('发送')
                .fontSize(13)
                .backgroundColor('#2F81F7')
                .onClick(() => {
                  this.onSendLan(dev);
                })
            }
          }
          .width('100%')
          .padding(10)
          .borderRadius(10)
          .backgroundColor(this.selectedLanIds.includes(dev.id) ? '#1B2D45' : '#1C2531')
          .onClick(() => {
            if (this.multiMode === 'lan') {
              this.toggleLanItem(dev.id);
            }
          })
        }, (dev: DiscoveredDevice) => dev.id)
      }
      .width('100%')
      .padding(12)
      .borderRadius(12)
      .backgroundColor('#161D26')

      // 3. BLE Discovered Devices Section
      Column({ space: 8 }) {
        Row({ space: 8 }) {
          Text('蓝牙发现设备')
            .fontSize(14)
            .fontWeight(FontWeight.Medium)
            .fontColor('#D2A8FF')
            .layoutWeight(1)
          if (this.multiMode === 'ble' && this.selectedBleIds.length > 0) {
            Button(`队列群发 (${this.selectedBleIds.length})`)
              .fontSize(11)
              .backgroundColor('#8957E5')
              .onClick(() => {
                const chosen = this.filteredBlePeers().filter((p: BleDiscoveredPeer) =>
                  this.selectedBleIds.includes(p.id)
                );
                this.multiMode = 'none';
                this.selectedBleIds = [];
                if (chosen.length > 0) {
                  this.onSendBleBatch(chosen);
                }
              })
          }
          Button(this.multiMode === 'ble' ? '退出多选' : '多选')
            .fontSize(11)
            .backgroundColor(this.multiMode === 'ble' ? '#8957E5' : '#1C2531')
            .onClick(() => {
              this.toggleMultiMode('ble');
            })
        }
        .width('100%')

        Text(`蓝牙状态：${this.bleDiag}`)
          .fontSize(11)
          .fontColor('#8B9BB0')
          .width('100%')

        if (this.bleQueueStatus.length > 0) {
          Text(this.bleQueueStatus)
            .fontSize(12)
            .fontColor('#D2A8FF')
            .width('100%')
            .padding(8)
            .borderRadius(8)
            .backgroundColor('#281E3E')
        }

        if (this.filteredBlePeers().length === 0) {
          Text('暂未扫描到未连接的蓝牙 ZTransfer 设备（请确保双方均已开启蓝牙）')
            .fontSize(11)
            .fontColor('#8B9BB0')
            .width('100%')
        }

        ForEach(this.filteredBlePeers(), (peer: BleDiscoveredPeer) => {
          Row({ space: 10 }) {
            if (this.multiMode === 'ble') {
              Text(this.selectedBleIds.includes(peer.id) ? '☑' : '☐')
                .fontSize(18)
                .fontColor('#D2A8FF')
            }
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

            if (this.multiMode !== 'ble') {
              Button('直连发送')
                .fontSize(12)
                .backgroundColor('#8957E5')
                .onClick(() => {
                  this.onSendBle(peer);
                })
            }
          }
          .width('100%')
          .padding(10)
          .borderRadius(10)
          .backgroundColor(this.selectedBleIds.includes(peer.id) ? '#2D214A' : '#1F1D30')
          .onClick(() => {
            if (this.multiMode === 'ble') {
              this.toggleBleItem(peer.id);
            }
          })
        }, (peer: BleDiscoveredPeer) => peer.id)
      }
      .width('100%')
      .padding(12)
      .borderRadius(12)
      .backgroundColor('#161D26')
    }
    .width('100%')
  }
}
