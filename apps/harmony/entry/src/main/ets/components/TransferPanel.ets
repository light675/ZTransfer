// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { LengthMetrics } from '@kit.ArkUI';
import { LiveTransferView } from '../network/NativeBridge';
import { byteSize, details, friendlyError, isActive, progress, speed, taskLabel, transferRowKey } from '../model/Presentation';
import { classifyStandaloneMedia } from '../storage/StorageRouter';

@Component
export struct TransferPanel {
  @Prop tasks: LiveTransferView[] = [];
  @Prop compact: boolean = false;
  @Prop keeping: boolean = false;
  @State query: string = '';
  @State filter: string = 'all';
  @State limit: number = 25;

  onTask: (action: string, item: LiveTransferView) => void = () => {};
  onHistory: () => void = () => {};
  onClear: () => void = () => {};

  private visibleItems(): LiveTransferView[] {
    if (this.compact) {
      const running = this.tasks.filter((item: LiveTransferView) => isActive(item));
      const other = this.tasks.filter((item: LiveTransferView) => !isActive(item));
      return (running.length ? running : other).slice(0, 2);
    }
    const needle = this.query.toLowerCase().trim();
    return this.tasks.filter((task: LiveTransferView) => {
      const matches = this.filter === 'all' || this.filter === task.direction ||
        (this.filter === 'active' && isActive(task));
      return matches && (!needle || task.title.toLowerCase().includes(needle) ||
        (task.peer_name ?? '').toLowerCase().includes(needle));
    });
  }

  private hasFinished(): boolean {
    return this.tasks.some((item: LiveTransferView) =>
      !isActive(item) && !item.can_resume && !item.can_discard && (item.status === 'completed' || item.status === 'rejected' ||
        item.status === 'cancelled' || item.status === 'failed' || item.status === 'source_changed'));
  }

  @Builder
  chip(id: string, label: string) {
    Button(label).fontSize(13).layoutWeight(1).height(32).padding(0)
      .backgroundColor(id === this.filter ? $r('app.color.accent_surface') : Color.Transparent)
      .fontColor(id === this.filter ? $r('app.color.accent') : $r('app.color.muted'))
      .onClick(() => {
        this.filter = id;
        this.limit = 25;
      })
  }

  @Builder
  action(item: LiveTransferView, command: string, text: string) {
    Button(text).height(32).fontSize(13)
      .fontColor((command === 'cancel' || command === 'discard') ? $r('app.color.danger') : $r('app.color.accent'))
      .backgroundColor((command === 'cancel' || command === 'discard') ? $r('app.color.soft') : $r('app.color.accent_surface'))
      .onClick(() => this.onTask(command, item))
  }

  @Builder
  controls(item: LiveTransferView) {
    if (item.direction === 'upload' && (item.can_resume || (isActive(item) && item.status !== 'verifying'))) {
      Row({ space: 9 }) {
        Blank()
        this.action(item, 'cancel', '取消')
        if (item.can_resume) {
          if (item.reconnect_to) {
            this.action(item, 'reconnect', '重新连接')
          } else {
            this.action(item, 'resume', '继续')
          }
        } else {
          this.action(item, 'pause', '暂停')
        }
      }.width('100%')
    } else if (item.direction === 'receive' && item.can_discard) {
      Row({ space: 8 }) {
        Blank()
        this.action(item, 'discard', item.status === 'cleanup_pending' ? '重试清理' : '丢弃未完成数据')
      }.width('100%')
    } else if (item.direction === 'receive' && item.status === 'completed' && item.final_path) {
      if (!item.is_folder) {
        Flex({ wrap: FlexWrap.Wrap, justifyContent: FlexAlign.End, alignItems: ItemAlign.Center,
          space: { main: LengthMetrics.vp(7), cross: LengthMetrics.vp(6) } }) {
          this.action(item, 'addReceipt', '加入发送')
          this.action(item, 'export', '另存到')
          if (classifyStandaloneMedia(item.title) !== undefined) {
            SaveButton({ icon: SaveIconStyle.FULL_FILLED, text: SaveDescription.SAVE_TO_GALLERY,
              buttonType: ButtonType.Capsule })
              .height(32).fontSize(12)
              .onClick((_event: ClickEvent, result: SaveButtonOnClickResult) => {
                if (result === SaveButtonOnClickResult.SUCCESS) {
                  this.onTask('gallery', item);
                } else if (result === SaveButtonOnClickResult.TEMPORARY_AUTHORIZATION_FAILED) {
                  this.onTask('galleryDenied', item);
                }
              })
          }
        }.width('100%')
      } else if (!this.compact) {
        Row() {
          Blank()
          this.action(item, 'location', '查看保存位置')
        }.width('100%')
      }
    }
  }

  @Builder
  receipt(item: LiveTransferView) {
    Column({ space: 7 }) {
      Row({ space: 9 }) {
        Image(item.direction === 'receive' ? $r('app.media.zt_down') : $r('app.media.zt_up'))
          .width(34).height(34).padding(8).borderRadius(11)
          .backgroundColor(item.direction === 'receive' ? $r('app.color.good_surface') : $r('app.color.accent_surface'))
        Column({ space: 5 }) {
          Row({ space: 6 }) {
            Text(item.title).layoutWeight(1).fontSize(15).fontWeight(FontWeight.Medium)
              .fontColor($r('app.color.ink')).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
            Text(taskLabel(item.status) + (item.status === 'in_progress' ? ' ' + progress(item).toString() + '%' : ''))
              .fontSize(12).fontColor(item.status === 'completed' ? $r('app.color.good') :
                (isActive(item) ? $r('app.color.accent') : $r('app.color.warning')))
          }.width('100%')
          if (details(item)) {
            Text(details(item)).fontSize(12).lineHeight(17).fontColor($r('app.color.muted')).maxLines(2)
              .textOverflow({ overflow: TextOverflow.Ellipsis })
          }
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      }.width('100%')
      if ((isActive(item) || item.can_resume || item.can_discard) && item.total_bytes > 0) {
        Progress({ value: progress(item), total: 100, type: ProgressType.Linear })
          .width('100%').style({ strokeWidth: 5 }).color('#2864E6').backgroundColor($r('app.color.accent_surface'))
      }
      if (speed(item)) {
        Text(speed(item)).fontSize(12).fontColor($r('app.color.accent'))
      }
      if (item.resumed_bytes > 0 || item.compression_saved_bytes > 0) {
        Text((item.resumed_bytes > 0 ? '续传复用 ' + byteSize(item.resumed_bytes) : '') +
          (item.compression_saved_bytes > 0 ? '  压缩节省 ' + byteSize(item.compression_saved_bytes) : ''))
          .fontSize(12).fontColor($r('app.color.muted'))
      }
      if (item.can_resume && item.reconnect_to) {
        Text('临时配对已结束。重新连接原电脑后可继续，不用再选文件。')
          .fontSize(13).fontColor($r('app.color.muted')).lineHeight(19)
      } else if (item.last_error && item.status !== 'completed' && item.status !== 'paused_cancelled' &&
        item.status !== 'cancelled' && item.status !== 'paused') {
        Text(friendlyError(item.last_error ?? '')).fontSize(13).fontColor($r('app.color.warning')).lineHeight(19)
      }
      this.controls(item)
    }.width('100%').alignItems(HorizontalAlign.Start).padding({ top: 9, bottom: 10 })
  }

  build() {
    Column({ space: 5 }) {
      Row() {
        Text(this.compact ? (this.tasks.some((item: LiveTransferView) => isActive(item)) ?
          '正在传输' : '最近传输') : '传输记录').fontSize(17).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
        if (this.keeping) {
          Text('亮屏中').id('TransferScreenHeld').margin({ left: 8 }).fontSize(12)
            .fontColor($r('app.color.accent'))
        }
        Blank()
        if (this.compact) {
          Button('查看全部').fontSize(13).padding({ left: 10, right: 4 }).height(30)
            .backgroundColor(Color.Transparent).fontColor($r('app.color.accent')).onClick(() => this.onHistory())
        } else if (this.hasFinished()) {
          Button('清除已结束记录').fontSize(13).padding({ left: 10, right: 4 }).height(30)
            .backgroundColor(Color.Transparent).fontColor($r('app.color.accent')).onClick(() => this.onClear())
        }
      }.width('100%').height(30)
      if (!this.compact) {
        TextInput({ text: this.query, placeholder: '搜索文件或设备' })
          .height(42).fontSize(15).borderRadius(12).backgroundColor($r('app.color.soft'))
          .fontColor($r('app.color.ink')).margin({ top: 6, bottom: 6 })
          .onChange((value: string) => { this.query = value; this.limit = 25; })
        Row({ space: 4 }) {
          this.chip('all', '全部')
          this.chip('active', '进行中')
          this.chip('receive', '接收')
          this.chip('upload', '发送')
        }.width('100%')
      }
      if (this.visibleItems().length === 0) {
        Row({ space: 10 }) {
          Image($r('app.media.zt_history_muted')).width(22).height(22)
          Text(this.query || this.filter !== 'all' ? '没有匹配的记录' : '还没有传输记录')
            .fontSize(14).fontColor($r('app.color.muted'))
        }.width('100%').padding({ top: 14, bottom: 12 })
      }
      ForEach(this.visibleItems().slice(0, this.limit), (task: LiveTransferView) => {
        this.receipt(task)
      }, (task: LiveTransferView) => transferRowKey(task))
      if (this.visibleItems().length > this.limit) {
        Button('显示更多').height(36).fontSize(14).backgroundColor(Color.Transparent)
          .fontColor($r('app.color.accent')).onClick(() => { this.limit += 25; })
      }
    }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
  }
}
