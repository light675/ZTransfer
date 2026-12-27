// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { HotspotView, emptyHotspot } from '../model/HotspotSession';

@Component
export struct ConnectCard {
  @Prop selectedCount: number = 0;
  @Prop busy: boolean = false;
  @Prop @Watch('connected') reset: number = 0;
  @State pasteVisible: boolean = false;
  @State text: string = '';
  @State phoneSends: boolean = true;
  @State helpOpen: boolean = false;
  @Prop networkHint: string = '';
  onDismissHint: () => void = () => {};

  @Prop hot: HotspotView = emptyHotspot();
  onScanOrdinary: () => void = () => {};
  onEndHotspot: () => void = () => {};
  onScan: () => void = () => {};
  onCode: (code: string) => void = () => {};

  private connected(): void {
    this.text = '';
    this.pasteVisible = false;
    this.helpOpen = false;
  }

  @Builder
  directionTab(phone: boolean, label: string) {
    Button(label).layoutWeight(1).height(35).fontSize(14)
      .fontColor(this.phoneSends === phone ? $r('app.color.accent') : $r('app.color.muted'))
      .fontWeight(this.phoneSends === phone ? FontWeight.Bold : FontWeight.Regular)
      .backgroundColor(this.phoneSends === phone ? $r('app.color.paper') : Color.Transparent)
      .borderRadius(10).accessibilityText(label + (this.phoneSends === phone ? '，已选择' : ''))
      .onClick(() => { this.phoneSends = phone; })
  }

  @Builder
  step(number: string, instruction: string) {
    Row({ space: 10 }) {
      Text(number).fontSize(12).fontWeight(FontWeight.Bold).fontColor($r('app.color.accent'))
        .width(21).height(21).borderRadius(11).textAlign(TextAlign.Center)
        .backgroundColor($r('app.color.accent_surface'))
      Text(instruction).fontSize(14).lineHeight(21).layoutWeight(1).fontColor($r('app.color.ink'))
    }.width('100%').alignItems(VerticalAlign.Top)
  }

  @Builder
  directions() {
    Column({ space: 10 }) {
      Row({ space: 4 }) {
        this.directionTab(true, '手机发给电脑')
        this.directionTab(false, '电脑发给手机')
      }.width('100%').padding(4).backgroundColor($r('app.color.soft')).borderRadius(13)
      if (this.phoneSends) {
        this.step('1', '电脑点「显示热点码并自动加入」。')
        this.step('2', '手机扫码，确认开启临时热点。')
        this.step('3', '等电脑自动加入并配对，即可互传。')
      } else {
        this.step('1', '也可在电脑点「更多方式」→「发送到手机」。')
        this.step('2', '电脑开启热点后，手机扫码并确认加入。')
        this.step('3', '电脑选择手机发送，手机确认接收。')
      }
      Text('无法自动连接时，发送方在系统中开启热点，接收方加入后再扫普通码。')
        .fontSize(12).lineHeight(18).fontColor($r('app.color.muted'))
    }.alignItems(HorizontalAlign.Start).width('100%')
  }

  build() {
    Column({ space: 11 }) {
      Row({ space: 10 }) {
        Image($r('app.media.zt_qr')).width(39).height(39).padding(8)
          .backgroundColor($r('app.color.accent_surface')).borderRadius(12)
        Column({ space: 3 }) {
          Text(this.hot.name ? '热点直传' : '跨网连接').fontSize(17).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
          Text(this.hot.name ? '本次临时连接' : (this.helpOpen ? '选择这次的发送方向' : '同网直接发送，跨网扫热点码')).fontColor($r('app.color.muted')).fontSize(13)
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        if (!this.hot.name) {
          Button(this.helpOpen ? '收起' : '怎么连')
            .padding({ left: 10, right: 10 }).height(34).fontSize(13)
            .backgroundColor($r('app.color.accent_surface')).fontColor($r('app.color.accent'))
            .onClick(() => {
              this.helpOpen = !this.helpOpen;
              if (this.helpOpen) {
                this.text = '';
                this.pasteVisible = false;
              }
            })
        }
      }.width('100%')
      if (this.networkHint) {
        Row({ space: 5 }) {
          Text(this.networkHint).layoutWeight(1).fontSize(13).lineHeight(19).fontColor($r('app.color.warning'))
          Button('关闭').fontSize(13).height(36).padding({ left: 6, right: 6 })
            .backgroundColor(Color.Transparent).fontColor($r('app.color.warning'))
            .accessibilityText('关闭连接提示').onClick(() => this.onDismissHint())
        }.width('100%').padding({ top: 9, bottom: 9, left: 12, right: 6 })
          .backgroundColor($r('app.color.warning_surface')).borderRadius(12)
      }
      if (this.hot.name) {
        Column({ space: 6 }) {
          Row({ space: 8 }) {
            Text(this.hot.name).fontSize(13).fontWeight(FontWeight.Medium).layoutWeight(1)
              .fontColor($r('app.color.ink')).maxLines(2)
            Button(this.hot.closing ? '结束中' : (this.hot.working ? '取消等待' : '结束热点')).fontSize(13).height(34)
              .backgroundColor(Color.Transparent).fontColor($r('app.color.accent'))
              .padding({ left: 4, right: 4 }).enabled(!this.hot.closing && (this.hot.working || !this.busy))
              .onClick(() => this.onEndHotspot())
          }.width('100%')
          Text(this.hot.status).fontSize(13).lineHeight(20)
            .fontColor(this.hot.ready ? $r('app.color.accent') : $r('app.color.ink'))
          if (!this.hot.ready && !this.hot.working) {
            Text('未配对的临时连接将在几分钟后自动结束').fontSize(12).fontColor($r('app.color.muted'))
          }
          if (this.hot.canScan) {
            Button('已加入热点，改扫普通码').fontSize(13).height(36)
              .fontColor($r('app.color.accent')).backgroundColor($r('app.color.accent_surface'))
              .onClick(() => this.onScanOrdinary())
          }
        }.width('100%').alignItems(HorizontalAlign.Start).padding(12)
          .backgroundColor($r('app.color.soft')).borderRadius(12)
      } else if (this.helpOpen) {
        this.directions()
      }
      if (!this.hot.working) {
        Row({ space: 10 }) {
          Button(this.helpOpen ? '扫描热点码' : '扫一扫').height(42).layoutWeight(1).fontSize(15).fontWeight(FontWeight.Medium)
            .backgroundColor('#2864E6').fontColor(Color.White).enabled(!this.busy)
            .onClick(() => this.onScan())
          Button(this.pasteVisible ? '收起口令' : '粘贴口令').height(42).layoutWeight(1).fontSize(15)
            .backgroundColor($r('app.color.accent_surface')).fontColor($r('app.color.accent'))
            .enabled(!this.busy).onClick(() => {
              this.pasteVisible = !this.pasteVisible;
              this.helpOpen = false;
              if (!this.pasteVisible) {
                this.text = '';
              }
            })
        }.width('100%')
      }
      if (this.pasteVisible) {
        TextInput({ text: this.text, placeholder: '在这里粘贴连接口令' })
          .fontSize(15).height(43).maxLength(4096).fontColor($r('app.color.ink'))
          .enableAutoFill(false)
          .backgroundColor($r('app.color.soft')).borderRadius(12)
          .onChange((text: string) => { this.text = text; })
        Button(this.selectedCount > 0 ? '连接并发送' : '确认连接').height(40).width('100%').fontSize(15)
          .backgroundColor('#2864E6').fontColor(Color.White)
          .enabled(!this.busy && this.text.trim().length > 0)
          .onClick(() => this.onCode(this.text.trim()))
      }
    }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
  }
}
