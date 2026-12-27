// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { ActiveOutboundPin, PendingIncomingTransferView, PendingPairingView } from '../network/NativeBridge';
import { byteSize, remaining } from '../model/Presentation';

@Component
export struct ConsentPanel {
  @Prop requests: PendingIncomingTransferView[] = [];
  @Prop @Watch('resetPrompt') pins: PendingPairingView[] = [];
  @Prop sending: ActiveOutboundPin[] = [];
  @Prop location: string = '';
  @Prop now: number = 0;
  @Prop issue: string = '';
  @Prop submitting: boolean = false;
  @State private digits: string = '';
  @State private remember: boolean = false;

  private currentPin: string = '';

  aboutToAppear(): void {
    this.resetPrompt();
  }

  private resetPrompt(): void {
    const session = this.pins.length ? this.pins[0].session_id : '';
    if (session !== this.currentPin) {
      this.digits = '';
      this.remember = false;
      this.currentPin = session;
    }
  }

  onDecision: (kind: string, id: string, pin: string, remember: boolean) => void = () => {};

  @Builder
  heading(title: string, description: string) {
    Text(title).fontSize(21).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink')).width('100%')
    Text(description).fontSize(14).fontColor($r('app.color.muted')).width('100%')
      .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
  }

  @Builder
  preview(name: string, size: number) {
    Column({ space: 7 }) {
      Text(name).fontWeight(FontWeight.Medium).fontSize(16).fontColor($r('app.color.ink'))
        .maxLines(4).textOverflow({ overflow: TextOverflow.Ellipsis })
      Text(byteSize(size)).fontSize(13).fontColor($r('app.color.muted'))
    }.width('100%').alignItems(HorizontalAlign.Start).padding(15).borderRadius(13)
      .backgroundColor($r('app.color.soft'))
  }

  @Builder
  secondary(label: string, kind: string, id: string) {
    Button(label).height(44).fontSize(15).fontColor($r('app.color.muted'))
      .backgroundColor($r('app.color.soft')).enabled(!this.submitting)
      .onClick(() => this.onDecision(kind, id, '', false))
  }

  @Builder
  receive(request: PendingIncomingTransferView) {
    this.heading('接收文件？', '来自 ' + request.peer_nickname + ' · ' + request.peer_fingerprint.slice(0, 10))
    this.preview(request.relative_path, request.size_bytes)
    Text('保存到' + this.location).fontSize(14).fontColor($r('app.color.muted')).width('100%')
    Row({ space: 12 }) {
      this.secondary('拒绝', 'reject', request.request_id)
      Button('确认接收').height(44).layoutWeight(1).fontSize(15).backgroundColor('#2864E6')
        .enabled(!this.submitting)
        .onClick(() => this.onDecision('receive', request.request_id, '', false))
    }.width('100%')
  }

  @Builder
  incomingPin(item: PendingPairingView) {
    this.heading('核对配对码', '来自 ' + item.initiator_nickname + ' · ' + item.initiator_fingerprint_short)
    this.preview(item.preview.summary, item.preview.total_bytes)
    if (this.sending.length > 0) {
      Text('双方都在发送，可以先取消自己的配对，再处理这次请求。')
        .fontSize(13).fontColor($r('app.color.warning'))
      this.secondary('取消我的配对', 'stop', this.sending[0].session_id)
    }
    if (item.state === 'pending_user_pin') {
      TextInput({ text: this.digits, placeholder: '输入对方显示的 6 位数字' })
        .type(InputType.Number).maxLength(6).fontSize(17).height(50).borderRadius(12)
        .backgroundColor($r('app.color.soft')).fontColor($r('app.color.ink'))
        .onChange((value: string) => { this.digits = value.replace(/[^0-9]/g, '').slice(0, 6); })
      Row({ space: 6 }) {
        Checkbox().select(this.remember).width(18).height(18)
          .onChange((value: boolean) => { this.remember = value; })
        Text('记住这台设备').fontSize(14).fontColor($r('app.color.ink'))
      }.width('100%')
    } else {
      Text('正在核对配对码…').fontSize(14).fontColor($r('app.color.accent'))
    }
    Row({ space: 12 }) {
      this.secondary('拒绝', 'denyPin', item.session_id)
      Button('确认配对').height(44).layoutWeight(1).fontSize(15).backgroundColor('#2864E6')
        .enabled(!this.submitting && this.digits.length === 6 && item.state === 'pending_user_pin')
        .onClick(() => {
          this.onDecision('pair', item.session_id, this.digits, this.remember);
          this.digits = '';
        })
    }.width('100%')
    Text(remaining(item.expires_at_unix, this.now) + ' 后过期 · 剩余 ' + item.attempts_remaining.toString() + ' 次')
      .fontSize(12).fontColor($r('app.color.muted'))
  }

  @Builder
  outgoing(item: ActiveOutboundPin) {
    this.heading('等待对方配对', '请在「' + item.target_nickname + '」上输入')
    Text(item.pin_display).fontSize(34).fontWeight(FontWeight.Bold).fontColor($r('app.color.accent'))
      .letterSpacing(3).width('100%').textAlign(TextAlign.Center).padding(16)
      .borderRadius(12).backgroundColor($r('app.color.accent_surface'))
    Text(remaining(item.expires_at_unix, this.now) + ' 后过期').fontSize(13).fontColor($r('app.color.muted'))
    this.secondary('取消配对', 'stop', item.session_id)
  }

  build() {
    Column() {
      Column({ space: 14 }) {
        if (this.requests.length > 0) {
          ForEach(this.requests.slice(0, 1), (request: PendingIncomingTransferView) => {
            this.receive(request)
          }, (request: PendingIncomingTransferView) => request.request_id)
        } else if (this.pins.length > 0) {
          ForEach(this.pins.slice(0, 1), (pin: PendingPairingView) => {
            this.incomingPin(pin)
          }, (pin: PendingPairingView) => pin.session_id + pin.state + pin.attempts_remaining.toString())
        } else if (this.sending.length > 0) {
          ForEach(this.sending.slice(0, 1), (request: ActiveOutboundPin) => {
            this.outgoing(request)
          }, (request: ActiveOutboundPin) => request.session_id)
        }
        if (this.issue) {
          Text(this.issue).fontSize(13).fontColor($r('app.color.danger'))
        }
      }.backgroundColor($r('app.color.paper')).width('100%').constraintSize({ maxWidth: 450 })
        .padding(20).borderRadius(22)
    }.width('100%').height('100%').padding(18).justifyContent(FlexAlign.Center)
      .backgroundColor('#77152440').onClick(() => {})
  }
}
