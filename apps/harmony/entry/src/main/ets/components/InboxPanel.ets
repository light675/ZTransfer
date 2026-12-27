// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { byteSize } from '../model/Presentation';
import { folderPickerSupported, PickedFile } from '../storage/FilePicker';
import { InboxCursor, InboxItem, pickInboxItem } from '../storage/Inbox';

@Component
export struct InboxPanel {
  @Prop rootDir: string = '';
  @Prop downloads: string = '';
  @Prop folders: boolean = false;
  @Prop @Watch('back') backToken: number = 0;
  @State trail: string[] = [];
  @State items: InboxItem[] = [];
  @State loading: boolean = false;
  @State problem: string = '';
  @State more: boolean = false;
  @State fromDownload: boolean = false;
  onExport: (path: string) => void = () => {};
  onAdd: (file: PickedFile) => void = () => {};
  onSystem: () => void = () => {};
  onBack: () => void = () => {};

  private cursor: InboxCursor = new InboxCursor();
  private version: number = 0;

  aboutToAppear(): void {
    this.fromDownload = this.folders && this.downloads.length > 0;
    this.load(true);
  }

  aboutToDisappear(): void {
    this.version++;
  }

  private async load(reset: boolean): Promise<void> {
    if (this.loading) {
      return;
    }
    this.loading = true;
    this.problem = '';
    const current = ++this.version;
    try {
      if (reset) {
        this.items = [];
        this.more = false;
        await this.cursor.open(this.fromDownload ? this.downloads : this.rootDir, this.trail);
      }
      const next = await this.cursor.next(this.folders);
      if (current === this.version) {
        this.items = this.items.concat(next);
        this.more = this.cursor.hasMore();
      }
    } catch {
      if (current === this.version) {
        this.problem = '这个位置暂时无法访问，请检查文件是否已移动';
      }
    } finally {
      if (current === this.version) {
        this.loading = false;
      }
    }
  }

  private async add(item: InboxItem): Promise<void> {
    if (this.loading) {
      return;
    }
    this.loading = true;
    const current = ++this.version;
    try {
      const file = await pickInboxItem(item, [this.rootDir, this.downloads]);
      if (current === this.version) {
        this.onAdd(file);
      }
    } catch {
      this.problem = '无法选择这项内容，请刷新后重试';
    } finally {
      this.loading = false;
    }
  }

  private back(): void {
    if (this.trail.length === 0 || this.loading) {
      this.onBack();
    } else {
      this.trail = this.trail.slice(0, -1);
      this.load(true);
    }
  }

  private open(item: InboxItem): void {
    if (this.loading) {
      return;
    }
    if (item.folder) {
      this.trail = this.trail.concat([item.name]);
      this.load(true);
    } else {
      this.onExport(item.path);
    }
  }

  @Builder
  location(label: string, useDownload: boolean) {
    Button(label).height(39).fontSize(14).layoutWeight(1)
      .fontColor(this.fromDownload === useDownload ? $r('app.color.accent') : $r('app.color.ink'))
      .backgroundColor(this.fromDownload === useDownload ? $r('app.color.accent_surface') : $r('app.color.soft'))
      .enabled(!this.loading).onClick(() => {
        this.trail = [];
        this.fromDownload = useDownload;
        this.load(true);
      })
  }

  @Builder
  line(item: InboxItem) {
    Row({ space: 7 }) {
      Image(item.folder ? $r('app.media.zt_folder') : $r('app.media.zt_file')).width(22).height(22)
      Column({ space: 5 }) {
        Text(item.name).fontSize(14).fontColor($r('app.color.ink'))
          .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
        if (!item.folder) {
          Text(byteSize(item.size)).fontSize(12).fontColor($r('app.color.muted'))
        }
      }.layoutWeight(1).alignItems(HorizontalAlign.Start).onClick(() => this.open(item))
      Button(item.folder ? '打开' : '另存到').height(36).fontSize(13).padding({ left: 8, right: 8 })
        .fontColor($r('app.color.accent')).backgroundColor(Color.Transparent)
        .accessibilityText((item.folder ? '打开' : '另存到') + item.name)
        .enabled(!this.loading).onClick(() => this.open(item))
      Button('添加').height(36).fontSize(13).fontColor($r('app.color.accent'))
        .accessibilityText('添加' + item.name).backgroundColor($r('app.color.accent_surface'))
        .enabled(!this.loading).onClick(() => { this.add(item); })
    }.width('100%')
  }

  build() {
    Column({ space: 13 }) {
      Row({ space: 6 }) {
        Button('返回').padding({ left: 4, right: 8 }).fontSize(14)
          .fontColor($r('app.color.accent')).backgroundColor(Color.Transparent).onClick(() => this.back())
        Text(this.trail.length ? this.trail[this.trail.length - 1] : (this.folders ? '选择文件夹' : '应用内文件'))
          .fontSize(17).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
        Button('刷新').padding({ left: 8, right: 4 }).fontSize(14)
          .fontColor($r('app.color.accent')).backgroundColor(Color.Transparent)
          .enabled(!this.loading).onClick(() => { this.load(true); })
      }.width('100%')
      if (this.folders) {
        if (this.downloads) {
          Row({ space: 8 }) {
            this.location('下载 / ZTransfer', true)
            this.location('应用内', false)
          }.width('100%')
        }
        Text('点“打开”查看子目录，点“添加”选中整个文件夹。')
          .fontColor($r('app.color.muted')).fontSize(13).lineHeight(19).width('100%')
      }
      if (this.problem || (!this.loading && !this.items.length && !this.more)) {
        Text(this.problem || (this.folders ? '这里没有可选的子文件夹' : '这个文件夹还是空的'))
          .fontColor($r('app.color.muted')).fontSize(14).padding({ top: 17, bottom: 17 })
      }
      ForEach(this.items, (item: InboxItem) => {
        this.line(item)
      }, (item: InboxItem) => item.path)
      if (this.loading) {
        LoadingProgress().height(36).width(36)
      } else if (this.more) {
        Button('显示更多').height(38).fontColor($r('app.color.accent')).backgroundColor(Color.Transparent)
          .onClick(() => { this.load(false); })
      }
      if (this.folders && this.trail.length === 0) {
        Divider().color($r('app.color.soft'))
        if (folderPickerSupported()) {
          Button('从其他位置选择').height(39).fontSize(14).width('100%')
            .backgroundColor($r('app.color.soft')).fontColor($r('app.color.ink'))
            .enabled(!this.loading).onClick(() => this.onSystem())
        }
        Text(this.downloads ? '系统只允许打开目录时，可先将文件夹复制到“下载 / ZTransfer”，再回来刷新。' :
          '如果系统不支持选取整个文件夹，可返回互传页多选文件。')
          .fontSize(13).lineHeight(19).width('100%').fontColor($r('app.color.muted'))
      }
    }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
  }
}
