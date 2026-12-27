// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { DeviceRow, discoveryHint } from '../model/Presentation';
import { VisibilityMode } from '../network/NativeBridge';

@Component
export struct DeviceListsPanel {
  @Prop devices: DeviceRow[] = [];
  @Prop ready: boolean = false;
  @Prop visibilityMode: VisibilityMode = 'everyone';
  @Prop discoveryUnavailable: boolean = false;
  @Prop busy: boolean = false;
  @State multi: boolean = false;
  @State selected: string[] = [];
  onSend: (peers: DeviceRow[]) => void = () => {};
  onDisconnect: (peer: DeviceRow) => void = () => {};

  private toggle(key: string): void {
    if (this.selected.includes(key)) {
      this.selected = this.selected.filter((value: string) => value !== key);
    } else {
      this.selected = this.selected.concat([key]);
    }
  }

  private picked(): DeviceRow[] {
    return this.devices.filter((peer: DeviceRow) => this.selected.includes(peer.key));
  }

  @Builder
  deviceRow(peer: DeviceRow) {
    Row({ space: 10 }) {
      if (this.multi && this.devices.length > 1) {
        Checkbox().select(this.selected.includes(peer.key))
          .onChange((value: boolean) => {
            if (value !== this.selected.includes(peer.key)) {
              this.toggle(peer.key);
            }
          })
          .width(17).height(17).margin(0)
      }
      Image($r('app.media.zt_laptop')).width(38).height(38).padding(8)
        .backgroundColor($r('app.color.accent_surface')).borderRadius(12)
      Column({ space: 4 }) {
        Text(peer.nickname).fontSize(15).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
        Text((peer.connected ? '已连接' : '附近设备') + (peer.trusted ? ' · 已信任' :
          (peer.connected ? ' · 仅本次' : ' · 需要配对')) + (peer.dual ? ' · 双通道' : ''))
          .maxLines(2)
          .fontSize(12).fontColor(peer.connected ? $r('app.color.good') : $r('app.color.muted'))
      }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      if (!this.multi || this.devices.length < 2) {
        if (peer.connected) {
          Button('断开').fontSize(13).height(34).padding({ left: 6, right: 6 })
            .fontColor($r('app.color.muted')).backgroundColor(Color.Transparent)
            .enabled(!this.busy).onClick(() => this.onDisconnect(peer))
        }
        Button('发送').fontSize(14).width(62).height(34)
          .fontColor(this.ready ? Color.White : $r('app.color.accent'))
          .backgroundColor(this.ready ? '#2864E6' : $r('app.color.accent_surface'))
          .enabled(this.ready && !this.busy)
          .onClick(() => this.onSend([peer]))
      }
    }.width('100%').padding({ top: 8, bottom: 8 })
  }

  build() {
    Column({ space: 5 }) {
      Row() {
        Text('同网设备').fontSize(17).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
        Blank()
        if (this.devices.length > 1) {
          Button(this.multi ? '取消多选' : '多选')
            .fontColor($r('app.color.accent')).backgroundColor(Color.Transparent).fontSize(13)
            .height(30).padding({ left: 10, right: 4 }).onClick(() => {
              this.multi = !this.multi;
              this.selected = [];
            })
        }
      }.width('100%').height(30)
      if (this.devices.length === 0) {
        Row({ space: 12 }) {
          Image($r('app.media.zt_devices')).width(45).height(45).padding(10)
            .backgroundColor($r('app.color.accent_surface')).borderRadius(14)
          Column({ space: 4 }) {
            Text(this.discoveryUnavailable || this.visibilityMode !== 'everyone' ? '没有可用设备' : '正在查找同网设备').fontSize(15).fontWeight(FontWeight.Medium).fontColor($r('app.color.ink'))
            Text(discoveryHint(this.visibilityMode, this.discoveryUnavailable))
              .fontSize(13).lineHeight(19).fontColor($r('app.color.muted'))
          }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        }.width('100%').padding({ top: 8, bottom: 8 })
      } else {
        ForEach(this.devices, (peer: DeviceRow) => {
          this.deviceRow(peer)
        }, (peer: DeviceRow) => peer.key + peer.nickname + peer.host + peer.port.toString() +
          peer.trusted.toString() + peer.connected.toString() + peer.dual.toString())
      }
      if (this.multi && this.devices.length > 1) {
        Button('发送给 ' + this.picked().length.toString() + ' 台设备')
          .backgroundColor('#2864E6').fontColor(Color.White).width('100%').height(40)
          .enabled(this.ready && !this.busy && this.picked().length > 0)
          .onClick(() => {
            this.onSend(this.picked());
            this.selected = [];
            this.multi = false;
          })
      }
    }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
  }
}
