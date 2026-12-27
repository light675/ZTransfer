// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { PickedFile } from '../storage/FilePicker';

@Component
export struct Composer {
  @Prop files: PickedFile[] = [];
  @Prop busy: boolean = false;
  @State expanded: boolean = false;
  onPick: (folder: boolean) => void = () => {};
  onMedia: () => void = () => {};
  onRemove: (uri: string) => void = () => {};

  @Builder
  selected(item: PickedFile) {
    Row({ space: 9 }) {
      Image(item.folder ? $r('app.media.zt_folder') : $r('app.media.zt_file'))
        .width(19).height(19)
      Text(item.fileName).layoutWeight(1).maxLines(1).fontSize(14).fontColor($r('app.color.ink'))
        .textOverflow({ overflow: TextOverflow.Ellipsis })
      Button() {
        Image($r('app.media.zt_close_muted')).width(16).height(16)
      }.height(32).width(32).padding(5).backgroundColor(Color.Transparent)
        .accessibilityText('移除' + item.fileName).enabled(!this.busy).onClick(() => this.onRemove(item.uri))
    }.width('100%')
  }

  build() {
    Column({ space: 10 }) {
      Row() {
        Text('发送文件').fontSize(17).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
        if (this.files.length) {
          Text('  ' + this.files.length.toString() + ' 项').fontSize(13).fontColor($r('app.color.muted'))
        }
        Blank()
        if (this.files.length) {
          Button('清空').height(29).padding({ left: 10, right: 5 }).fontSize(13)
            .enabled(!this.busy).backgroundColor(Color.Transparent).fontColor($r('app.color.accent'))
            .onClick(() => { this.expanded = false; this.onRemove(''); })
        }
      }.width('100%').height(29)
      if (this.files.length) {
        Column({ space: 3 }) {
          ForEach(this.files.slice(0, this.expanded ? this.files.length : 3), (entry: PickedFile) => {
            this.selected(entry)
          }, (entry: PickedFile) => entry.uri)
          if (this.files.length > 3) {
            Button(this.expanded ? '收起' : '查看全部 ' + this.files.length.toString() + ' 项').height(32).fontSize(13)
              .backgroundColor(Color.Transparent).fontColor($r('app.color.accent'))
              .onClick(() => { this.expanded = !this.expanded; })
          }
        }.width('100%').backgroundColor($r('app.color.soft')).padding(9).borderRadius(13)
      }
      Row({ space: 7 }) {
        Button('照片和视频').height(42).fontSize(14).padding({ left: 3, right: 3 })
          .layoutWeight(1).fontColor($r('app.color.accent'))
          .backgroundColor($r('app.color.accent_surface')).enabled(!this.busy)
          .onClick(() => this.onMedia())
        Button('选择文件').height(42).fontSize(14).padding({ left: 3, right: 3 })
          .layoutWeight(1).fontColor($r('app.color.accent'))
          .backgroundColor($r('app.color.accent_surface')).enabled(!this.busy)
          .onClick(() => this.onPick(false))
        Button('选择文件夹').height(42).fontSize(14).padding({ left: 3, right: 3 })
          .layoutWeight(1).fontColor($r('app.color.ink'))
          .backgroundColor($r('app.color.soft')).enabled(!this.busy)
          .onClick(() => this.onPick(true))
      }.width('100%')
      if (this.files.length) {
        Text('选择下方设备发送，或扫码后确认发送。').fontSize(12).fontColor($r('app.color.muted')).width('100%')
      }
    }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
  }
}
