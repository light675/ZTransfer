// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

@Component
export struct ResumeCard {
  @Prop name: string = '';
  @Prop ready: boolean = false;
  @Prop busy: boolean = false;
  onClose: () => void = () => {};
  onResume: () => void = () => {};

  build() {
    Column({ space: 10 }) {
      Row({ space: 8 }) {
        Text(this.ready ? '已连回原电脑' : '重新连接原电脑')
          .fontColor($r('app.color.ink')).fontSize(18).fontWeight(FontWeight.Bold).layoutWeight(1)
        Button('稍后').height(32).fontSize(14).backgroundColor(Color.Transparent)
          .fontColor($r('app.color.accent')).onClick(() => this.onClose())
      }.width('100%')
      Text(this.name).fontSize(15).fontColor($r('app.color.ink')).maxLines(2)
        .textOverflow({ overflow: TextOverflow.Ellipsis })
      Text(this.ready ? '只继续这条记录，待发送列表保持不变。' :
        '扫描原电脑上的新二维码，或粘贴它的口令。不同网络可用热点直传。配对后在这里继续。')
        .fontColor($r('app.color.muted')).fontSize(14).lineHeight(21)
      if (this.ready) {
        Button('继续原任务').height(42).fontSize(15).width('100%')
          .backgroundColor('#2864E6').enabled(!this.busy).onClick(() => this.onResume())
      }
    }.alignItems(HorizontalAlign.Start).width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
  }
}
