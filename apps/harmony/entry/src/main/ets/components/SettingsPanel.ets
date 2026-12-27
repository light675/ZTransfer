// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { TrustedPeerView, VisibilityMode } from '../network/NativeBridge';
import { BUILD_LABEL } from '../model/BuildInfo';
import { byteSize } from '../model/Presentation';

@Component
export struct SettingsPanel {
  @Prop nickname: string = '';
  @Prop mode: VisibilityMode = 'everyone';
  @Prop privateInbox: boolean = false;
  @Prop free: number = 0;
  @Prop remember: boolean = false;
  @Prop diagnostics: boolean = false;
  @Prop keepBright: boolean = false;
  @Prop peers: TrustedPeerView[] = [];
  @Prop busy: boolean = false;
  @State draft: string = '';
  onSetting: (action: string, value: string) => void = () => {};

  aboutToAppear(): void {
    this.draft = this.nickname;
  }

  @Builder
  title(label: string) {
    Text(label).fontSize(17).fontColor($r('app.color.ink')).fontWeight(FontWeight.Bold).width('100%')
  }

  @Builder
  description(label: string) {
    Text(label).fontSize(13).fontColor($r('app.color.muted')).lineHeight(20).width('100%')
  }

  private selected(action: string, value: string): boolean {
    return action === 'inbox' ? this.privateInbox === (value === 'private') : this.mode === value;
  }

  @Builder
  choice(label: string, action: string, value: string) {
    Button(label).layoutWeight(1).fontSize(13).height(40).padding({ left: 6, right: 6 })
      .fontColor(this.selected(action, value) ? $r('app.color.accent') : $r('app.color.muted'))
      .backgroundColor(this.selected(action, value) ? $r('app.color.accent_surface') : $r('app.color.soft'))
      .enabled(!this.busy)
      .onClick(() => {
        if (!this.selected(action, value)) {
          this.onSetting(action, value);
        }
      })
  }

  @Builder
  trusted(peer: TrustedPeerView) {
    Column({ space: 6 }) {
      Row({ space: 9 }) {
        Column({ space: 3 }) {
          Text(peer.nickname).fontSize(15).fontWeight(FontWeight.Medium)
            .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).fontColor($r('app.color.ink'))
          Text(peer.fingerprint_short).fontSize(12).fontColor($r('app.color.muted'))
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        Button('移除').fontSize(13).height(32).fontColor($r('app.color.danger')).backgroundColor(Color.Transparent)
          .onClick(() => this.onSetting('revoke', peer.fingerprint))
      }.width('100%')
      Row() {
        Text(peer.auto_accept ? '自动接收已开启' : '每次接收前询问')
          .fontSize(13).fontColor($r('app.color.muted')).layoutWeight(1)
        Button(peer.auto_accept ? '改为询问' : '自动接收').fontSize(13).fontColor($r('app.color.accent'))
          .height(32).backgroundColor($r('app.color.accent_surface'))
          .onClick(() => this.onSetting(peer.auto_accept ? 'ask' : 'auto', peer.fingerprint))
      }.width('100%')
    }.width('100%').padding({ top: 8, bottom: 6 })
  }

  build() {
    Column({ space: 14 }) {
      Column({ space: 11 }) {
        this.title('本机名称')
        Row({ space: 8 }) {
          TextInput({ text: this.draft, placeholder: '输入设备名称' })
            .maxLength(32).fontSize(15).layoutWeight(1).height(42).borderRadius(12)
            .backgroundColor($r('app.color.soft')).fontColor($r('app.color.ink'))
            .onChange((name: string) => { this.draft = name; })
          Button('保存').height(38).fontSize(14).backgroundColor('#2864E6')
            .enabled(this.draft.trim().length > 0 && this.draft.trim() !== this.nickname)
            .onClick(() => this.onSetting('name', this.draft.trim()))
        }.width('100%')
      }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
      Column({ space: 10 }) {
        this.title('接收位置')
        Row({ space: 8 }) {
          this.choice('下载目录', 'inbox', 'public')
          this.choice('应用内', 'inbox', 'private')
        }.width('100%')
        Text(this.privateInbox ? '应用内的文件可从记录另存。卸载或清除应用数据会删除这些文件。' :
          '在文件管理的 Download 文件夹中查看。保存时可能需要额外的临时空间。').fontSize(13).fontColor($r('app.color.muted')).lineHeight(20).width('100%')
        Button('查看应用内文件').height(32).padding({ left: 4, right: 4 })
          .fontSize(14).fontColor($r('app.color.accent')).backgroundColor(Color.Transparent)
          .onClick(() => this.onSetting('browse', ''))
        Text('可用空间 ' + byteSize(this.free) + ' · 仅影响新任务')
          .fontSize(12).fontColor($r('app.color.muted')).width('100%')
      }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
      Column({ space: 11 }) {
        this.title('发现与配对')
        Row({ space: 6 }) {
          this.choice('所有人', 'mode', 'everyone')
          this.choice('仅信任', 'mode', 'trusted_only')
          this.choice('隐藏', 'mode', 'invisible')
        }.width('100%')
        Text(this.mode === 'everyone' ? '附近设备可以发现本机并发起配对。' :
          '不接受新的配对码请求。仍可主动扫码或使用一次性连接口令。').fontSize(13).fontColor($r('app.color.muted')).lineHeight(20).width('100%')
        Row({ space: 6 }) {
          Text('请求长期信任').fontSize(15).layoutWeight(1).fontColor($r('app.color.ink'))
          Toggle({ type: ToggleType.Switch, isOn: this.remember })
            .selectedColor('#2864E6')
            .onChange((enabled: boolean) => this.onSetting('remember', enabled ? 'yes' : 'no'))
        }.width('100%')
        this.description('此选项仅本次运行有效。双方同意后，今后连接可以免输配对码。')
        Button('显示本机二维码').fontColor($r('app.color.accent')).backgroundColor($r('app.color.accent_surface'))
          .fontSize(15).height(40).width('100%')
          .onClick(() => this.onSetting('offer', ''))
      }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
      Column({ space: 10 }) {
        this.title('已信任设备')
        if (!this.peers.length) {
          this.description('尚无长期信任的设备。自动接收默认关闭。')
        }
        ForEach(this.peers, (peer: TrustedPeerView) => {
          this.trusted(peer)
        }, (peer: TrustedPeerView) => peer.fingerprint + peer.nickname + peer.auto_accept.toString())
      }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
      Column({ space: 9 }) {
        Row({ space: 10 }) {
          Text('传输时保持亮屏').fontSize(16).fontColor($r('app.color.ink'))
            .fontWeight(FontWeight.Medium).layoutWeight(1)
          Toggle({ type: ToggleType.Switch, isOn: this.keepBright })
            .id('KeepTransferScreen').accessibilityText('传输时保持亮屏')
            .selectedColor('#2864E6')
            .onChange((enabled: boolean) => this.onSetting('bright', enabled ? 'yes' : 'no'))
        }.width('100%')
        this.description('仅本次运行有效。前台收发和校验期间保持亮屏，暂停、完成或离开应用后恢复。会增加耗电。')
      }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
      Column({ space: 9 }) {
        Row({ space: 10 }) {
          Text('实时传输日志').fontSize(16).fontColor($r('app.color.ink'))
            .fontWeight(FontWeight.Medium).layoutWeight(1)
          Toggle({ type: ToggleType.Switch, isOn: this.diagnostics })
            .id('TransferDiagnostics').accessibilityText('实时传输日志')
            .selectedColor('#2864E6').enabled(!this.busy)
            .onChange((enabled: boolean) => this.onSetting('diagnostics', enabled ? 'yes' : 'no'))
        }.width('100%')
        this.description('仅本次运行有效。把连接结果、进度和速度写入本机系统日志，供调试使用。不会记录文件名、设备名、地址或配对口令。')
        if (this.diagnostics) {
          this.description('在 DevEco Studio 的 HiLog 中筛选 ZTransferStats。关闭后停止写入新记录。')
        }
      }.width('100%').padding(16).borderRadius(19).backgroundColor($r('app.color.paper'))
      Text(BUILD_LABEL + ' · 本地网络传输').fontSize(12).fontColor($r('app.color.muted')).padding(4)
    }.width('100%')
  }
}
