// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { common } from '@kit.AbilityKit';
import { pickFilesToSend, PickedFile } from '../storage/FileChunker';
import {
  ActiveOutboundPin,
  DiscoveredDevice,
  EngineStateSnapshot,
  LiveTransferView,
  NativeZTransferBridge,
  PendingIncomingTransferView,
  PendingPairingView,
  resolveUrisToSendablePaths,
  TrustedPeerView,
  VisibilityMode
} from '../network/NativeBridge';

@Entry
@Component
struct Index {
  @StorageLink('sharedFileUris') @Watch('onSharedUrisUpdated') sharedFileUris: string[] = [];

  @State nickname: string = '我的鸿蒙手机';
  @State visibilityMode: VisibilityMode = 'everyone';
  @State nearbyDevices: DiscoveredDevice[] = [];
  @State trustedPeers: TrustedPeerView[] = [];
  @State pendingPairings: PendingPairingView[] = [];
  @State pendingIncoming: PendingIncomingTransferView[] = [];
  @State activeOutboundPin: ActiveOutboundPin | undefined = undefined;
  @State transfers: LiveTransferView[] = [];
  @State selectedFiles: PickedFile[] = [];
  @State trustAfterPair: boolean = true;
  @State pinInput: string = '';
  @State pinTrustLongTerm: boolean = true;
  @State showTrustedPanel: boolean = false;
  @State initError: string = '';
  @State discoveryWarning: string = '';
  @State toastMessage: string = '正在初始化本地加密直传引擎...';

  private bridge: NativeZTransferBridge = new NativeZTransferBridge();
  private pollTimerId: number = -1;
  private cacheDir: string = '';

  aboutToAppear(): void {
    this.initEngine();
    this.onSharedUrisUpdated();
  }

  aboutToDisappear(): void {
    if (this.pollTimerId >= 0) {
      clearInterval(this.pollTimerId);
      this.pollTimerId = -1;
    }
  }

  private initEngine(): void {
    this.initError = '';
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      if (!ctx || !ctx.filesDir) {
        throw new Error('无法获取应用沙箱目录 filesDir');
      }
      const filesDir = ctx.filesDir;
      this.cacheDir = ctx.cacheDir;
      const dataDir = `${filesDir}/ztransfer_data`;
      const recvDir = `${filesDir}/ZTransferReceived`;
      const snap = this.bridge.initNode(dataDir, recvDir, this.nickname);
      this.applySnapshot(snap);
      this.toastMessage = '就绪 · 局域网端到端 mTLS 1.3 加密直传';
      if (this.pollTimerId < 0) {
        this.pollTimerId = setInterval(() => {
          this.refreshState();
        }, 1000);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.initError = msg;
      this.toastMessage = `初始化失败：${msg}`;
    }
  }

  private refreshState(): void {
    try {
      const snap = this.bridge.getState();
      this.applySnapshot(snap);
    } catch {
      // Ignore transient poll errors before init completes.
    }
  }

  private applySnapshot(snap: EngineStateSnapshot): void {
    this.visibilityMode = snap.visibility;
    this.discoveryWarning = snap.discovery_warning ?? '';
    this.nearbyDevices = snap.nearby_devices;
    this.trustedPeers = snap.trusted_peers;
    this.pendingPairings = snap.pending_pairings;
    this.pendingIncoming = snap.pending_incoming_transfers;
    this.activeOutboundPin = snap.active_outbound_pin;
    this.transfers = snap.transfers;
  }

  private onSharedUrisUpdated(): void {
    if (!this.sharedFileUris || this.sharedFileUris.length === 0) {
      return;
    }
    const merged: PickedFile[] = [...this.selectedFiles];
    for (let i = 0; i < this.sharedFileUris.length; i++) {
      const uri = this.sharedFileUris[i];
      if (!merged.some((f: PickedFile) => f.uri === uri)) {
        const decoded = decodeURIComponent(uri);
        const slash = decoded.lastIndexOf('/');
        const name = slash >= 0 ? decoded.slice(slash + 1) : decoded;
        const item: PickedFile = { uri: uri, fileName: name };
        merged.push(item);
      }
    }
    this.selectedFiles = merged;
    this.toastMessage = `已通过系统分享导入 ${this.sharedFileUris.length} 个文件，点击下方设备即可发送`;
    AppStorage.setOrCreate<string[]>('sharedFileUris', []);
  }

  private async sendToDevice(dev: DiscoveredDevice): Promise<void> {
    if (this.selectedFiles.length === 0) {
      this.toastMessage = '请先选择文件或从相册/文件管理器分享进来';
      return;
    }
    try {
      const uris: string[] = this.selectedFiles.map((f: PickedFile) => f.uri);
      const localPaths = await resolveUrisToSendablePaths(this.cacheDir, uris);
      this.bridge.startSendPaths(
        dev.host,
        dev.port,
        dev.nickname,
        dev.trusted_fingerprint,
        localPaths,
        this.trustAfterPair
      );
      this.selectedFiles = [];
      this.toastMessage = dev.trusted
        ? `已向已信任设备「${dev.nickname}」发起加密传输`
        : `已向「${dev.nickname}」发起连接，请在对方输入 6 位配对码`;
      this.refreshState();
    } catch (err) {
      this.toastMessage = `发送失败：${String(err)}`;
    }
  }

  private formatBytes(bytes: number): string {
    const units = ['B', 'KiB', 'MiB', 'GiB'];
    let i = 0;
    let val = bytes;
    while (val >= 1024 && i < units.length - 1) {
      val /= 1024;
      i++;
    }
    return `${val.toFixed(i === 0 ? 0 : 2)} ${units[i]}`;
  }

  build() {
    Scroll() {
      Column({ space: 12 }) {
        // Header: Nickname + Visibility Mode + Trusted Devices button
        Column({ space: 10 }) {
          Row({ space: 8 }) {
            Text('Z')
              .width(34)
              .height(34)
              .textAlign(TextAlign.Center)
              .fontSize(18)
              .fontWeight(FontWeight.Bold)
              .fontColor('#FFFFFF')
              .backgroundColor('#2F81F7')
              .borderRadius(8)
            TextInput({ text: this.nickname, placeholder: '本机昵称' })
              .layoutWeight(1)
              .backgroundColor('#0D1117')
              .fontColor('#EEF3F8')
              .onSubmit(() => {
                try {
                  this.bridge.setNickname(this.nickname);
                  this.toastMessage = `已更新设备昵称：${this.nickname}`;
                } catch {
                  // Ignore before init
                }
              })
              .onChange((v: string) => {
                this.nickname = v;
              })
            Button(`信任(${this.trustedPeers.length})`)
              .fontSize(12)
              .backgroundColor('#1C2531')
              .onClick(() => {
                this.showTrustedPanel = !this.showTrustedPanel;
              })
          }
          .width('100%')

          Row({ space: 6 }) {
            Button('所有人可见')
              .layoutWeight(1)
              .fontSize(12)
              .backgroundColor(this.visibilityMode === 'everyone' ? '#2F81F7' : '#1C2531')
              .onClick(() => {
                try {
                  this.bridge.setVisibility('everyone');
                  this.visibilityMode = 'everyone';
                  this.toastMessage = '可见性：所有人可见';
                } catch (e) {
                  this.toastMessage = `切换可见性失败：${e instanceof Error ? e.message : String(e)}`;
                }
              })
            Button('仅信任设备')
              .layoutWeight(1)
              .fontSize(12)
              .backgroundColor(this.visibilityMode === 'trusted_only' ? '#2F81F7' : '#1C2531')
              .onClick(() => {
                try {
                  this.bridge.setVisibility('trusted_only');
                  this.visibilityMode = 'trusted_only';
                  this.toastMessage = '可见性：仅已信任设备可见';
                } catch (e) {
                  this.toastMessage = `切换可见性失败：${e instanceof Error ? e.message : String(e)}`;
                }
              })
            Button('不可见')
              .layoutWeight(1)
              .fontSize(12)
              .backgroundColor(this.visibilityMode === 'invisible' ? '#2F81F7' : '#1C2531')
              .onClick(() => {
                try {
                  this.bridge.setVisibility('invisible');
                  this.visibilityMode = 'invisible';
                  this.toastMessage = '可见性：不可见（仍可主动发送）';
                } catch (e) {
                  this.toastMessage = `切换可见性失败：${e instanceof Error ? e.message : String(e)}`;
                }
              })
          }
          .width('100%')
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        // Prominent top diagnostic error card when native init fails
        if (this.initError.length > 0) {
          Column({ space: 8 }) {
            Text('初始化失败（诊断详情）')
              .fontSize(14)
              .fontWeight(FontWeight.Bold)
              .fontColor('#FF7B72')
              .width('100%')
            Text(this.initError)
              .fontSize(12)
              .fontColor('#FFD8D5')
              .width('100%')
            Button('重试初始化')
              .fontSize(12)
              .backgroundColor('#2F81F7')
              .onClick(() => {
                this.initEngine();
              })
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#3A1D1F')
        }

        if (this.discoveryWarning.length > 0) {
          Column({ space: 4 }) {
            Text(`局域网发现警告：${this.discoveryWarning}`)
              .fontSize(12)
              .fontColor('#F2CC60')
              .width('100%')
          }
          .width('100%')
          .padding(10)
          .borderRadius(10)
          .backgroundColor('#2E2614')
        }

        // Active Outbound 6-Digit PIN Card (Initiator)
        if (this.activeOutboundPin) {
          Column({ space: 6 }) {
            Text(`请在「${this.activeOutboundPin.target_nickname}」输入 6 位配对码`)
              .fontSize(14)
              .fontColor('#EEF3F8')
            Text(this.activeOutboundPin.pin_display)
              .fontSize(34)
              .fontWeight(FontWeight.Bold)
              .letterSpacing(6)
              .fontColor('#FFFFFF')
              .padding({ left: 16, right: 16, top: 8, bottom: 8 })
              .backgroundColor('#0D1117')
              .borderRadius(10)
            Text('2 分钟内有效 · 输错 5 次作废')
              .fontSize(11)
              .fontColor('#8B9BB0')
          }
          .width('100%')
          .padding(14)
          .borderRadius(12)
          .backgroundColor('#17263A')
        }

        // Incoming 6-Digit PIN Entry Prompts (Receiver)
        ForEach(this.pendingPairings, (p: PendingPairingView) => {
          Column({ space: 8 }) {
            Text(`「${p.initiator_nickname}」请求连接：${p.preview.summary || '文件'} (${this.formatBytes(p.preview.total_bytes)})`)
              .fontSize(14)
              .fontWeight(FontWeight.Medium)
              .fontColor('#EEF3F8')
            TextInput({ placeholder: '输入对方显示的 6 位数字配对码', text: this.pinInput })
              .type(InputType.Number)
              .maxLength(6)
              .backgroundColor('#0D1117')
              .fontColor('#FFFFFF')
              .onChange((v: string) => {
                this.pinInput = v;
              })
            Row({ space: 8 }) {
              Toggle({ type: ToggleType.Switch, isOn: this.pinTrustLongTerm })
                .onChange((on: boolean) => {
                  this.pinTrustLongTerm = on;
                })
              Text('长期信任此设备（下次免输码）')
                .fontSize(12)
                .fontColor('#8B9BB0')
            }
            Row({ space: 10 }) {
              Button('确认连接')
                .layoutWeight(1)
                .backgroundColor('#2F81F7')
                .onClick(() => {
                  try {
                    this.bridge.submitPairingPin(p.session_id, this.pinInput, this.pinTrustLongTerm);
                    this.pinInput = '';
                    this.toastMessage = '已提交 6 位配对码，正在完成核验...';
                    this.refreshState();
                  } catch (e) {
                    this.toastMessage = `配对码校验失败：${String(e)}`;
                  }
                })
              Button('拒绝')
                .backgroundColor('#3A1D1F')
                .fontColor('#FF7B72')
                .onClick(() => {
                  this.bridge.rejectPairing(p.session_id);
                  this.toastMessage = '已拒绝配对请求';
                  this.refreshState();
                })
            }
            .width('100%')
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#1C2531')
        }, (p: PendingPairingView) => p.session_id)

        // Incoming Transfer Confirmation Cards (Receiver)
        ForEach(this.pendingIncoming, (req: PendingIncomingTransferView) => {
          Column({ space: 8 }) {
            Text(`「${req.peer_nickname}」发来：${req.relative_path} (${this.formatBytes(req.size_bytes)})`)
              .fontSize(14)
              .fontColor('#EEF3F8')
            Row({ space: 10 }) {
              Button('确认接收')
                .layoutWeight(1)
                .backgroundColor('#2EA043')
                .onClick(() => {
                  this.bridge.decideIncomingTransfer(req.request_id, true);
                  this.toastMessage = `已同意接收 ${req.relative_path}`;
                  this.refreshState();
                })
              Button('拒绝')
                .backgroundColor('#3A1D1F')
                .fontColor('#FF7B72')
                .onClick(() => {
                  this.bridge.decideIncomingTransfer(req.request_id, false);
                  this.toastMessage = `已拒绝接收 ${req.relative_path}`;
                  this.refreshState();
                })
            }
            .width('100%')
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#1C2531')
        }, (r: PendingIncomingTransferView) => r.request_id)

        // Trusted Devices Management Drawer
        if (this.showTrustedPanel) {
          Column({ space: 8 }) {
            Text('已信任设备管理')
              .fontSize(15)
              .fontWeight(FontWeight.Medium)
              .fontColor('#EEF3F8')
            if (this.trustedPeers.length === 0) {
              Text('暂无已信任设备')
                .fontSize(12)
                .fontColor('#8B9BB0')
            }
            ForEach(this.trustedPeers, (peer: TrustedPeerView) => {
              Row({ space: 8 }) {
                Column({ space: 4 }) {
                  Text(peer.nickname)
                    .fontSize(14)
                    .fontColor('#EEF3F8')
                  Row({ space: 6 }) {
                    Toggle({ type: ToggleType.Switch, isOn: peer.auto_accept })
                      .onChange((on: boolean) => {
                        this.bridge.setPeerAutoAccept(peer.fingerprint, on);
                        this.refreshState();
                      })
                    Text('免确认自动保存')
                      .fontSize(11)
                      .fontColor('#8B9BB0')
                  }
                }
                .layoutWeight(1)
                .alignItems(HorizontalAlign.Start)
                Button('取消信任')
                  .fontSize(12)
                  .backgroundColor('#3A1D1F')
                  .fontColor('#FF7B72')
                  .onClick(() => {
                    this.bridge.revokePeer(peer.fingerprint);
                    this.refreshState();
                  })
              }
              .width('100%')
              .padding(8)
              .borderRadius(8)
              .backgroundColor('#1C2531')
            }, (peer: TrustedPeerView) => peer.fingerprint)
          }
          .width('100%')
          .padding(12)
          .borderRadius(12)
          .backgroundColor('#161D26')
        }

        // Send File Card (Picker + System Share)
        Column({ space: 10 }) {
          Row({ space: 8 }) {
            Text('发送文件（或从相册/文件管理直接分享）')
              .fontSize(14)
              .fontWeight(FontWeight.Medium)
              .fontColor('#EEF3F8')
              .layoutWeight(1)
            if (this.selectedFiles.length > 0) {
              Button('清空')
                .fontSize(12)
                .backgroundColor('#1C2531')
                .onClick(() => {
                  this.selectedFiles = [];
                })
            }
          }
          .width('100%')

          Button('选择文件')
            .width('100%')
            .backgroundColor('#2F81F7')
            .onClick(async () => {
              try {
                const picked = await pickFilesToSend();
                if (picked.length > 0) {
                  this.selectedFiles = [...this.selectedFiles, ...picked];
                  this.toastMessage = `已选 ${this.selectedFiles.length} 个文件，点击下方附近设备即可发送`;
                }
              } catch (e) {
                this.toastMessage = `选择文件取消：${String(e)}`;
              }
            })

          ForEach(this.selectedFiles, (item: PickedFile) => {
            Text(`• ${item.fileName}`)
              .fontSize(12)
              .fontColor('#79C0FF')
              .width('100%')
          }, (item: PickedFile) => item.uri)

          Row({ space: 8 }) {
            Toggle({ type: ToggleType.Switch, isOn: this.trustAfterPair })
              .onChange((on: boolean) => {
                this.trustAfterPair = on;
              })
            Text('首次配对后长期信任目标设备')
              .fontSize(12)
              .fontColor('#8B9BB0')
          }
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        // Nearby Devices (Auto-Discovered)
        Column({ space: 8 }) {
          Text('附近设备（点击即可发送）')
            .fontSize(14)
            .fontWeight(FontWeight.Medium)
            .fontColor('#EEF3F8')
            .width('100%')
          if (this.nearbyDevices.length === 0) {
            Text('正在局域网搜索附近设备...')
              .fontSize(12)
              .fontColor('#8B9BB0')
              .width('100%')
          }
          ForEach(this.nearbyDevices, (dev: DiscoveredDevice) => {
            Row({ space: 10 }) {
              Column({ space: 3 }) {
                Text(dev.nickname)
                  .fontSize(15)
                  .fontWeight(FontWeight.Medium)
                  .fontColor('#EEF3F8')
                Text(dev.trusted ? '已长期信任 · 免输 6 位码' : '需 6 位配对码确认')
                  .fontSize(11)
                  .fontColor(dev.trusted ? '#56D364' : '#79C0FF')
              }
              .layoutWeight(1)
              .alignItems(HorizontalAlign.Start)

              Button('发送')
                .fontSize(13)
                .backgroundColor('#2F81F7')
                .onClick(() => {
                  this.sendToDevice(dev);
                })
            }
            .width('100%')
            .padding(10)
            .borderRadius(10)
            .backgroundColor('#1C2531')
          }, (dev: DiscoveredDevice) => dev.id)
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        // Live Transfer Tasks
        Column({ space: 8 }) {
          Text('传输任务')
            .fontSize(14)
            .fontWeight(FontWeight.Medium)
            .fontColor('#EEF3F8')
            .width('100%')
          if (this.transfers.length === 0) {
            Text('暂无传输任务')
              .fontSize(12)
              .fontColor('#8B9BB0')
              .width('100%')
          }
          ForEach(this.transfers, (tx: LiveTransferView) => {
            Column({ space: 6 }) {
              Row() {
                Text(`${tx.direction === 'upload' ? '发' : '收'} · ${tx.title}`)
                  .fontSize(13)
                  .fontColor('#EEF3F8')
                  .layoutWeight(1)
                Text(tx.status)
                  .fontSize(11)
                  .fontColor('#8B9BB0')
              }
              .width('100%')
              Progress({
                value: tx.total_bytes > 0 ? Math.min(100, (tx.committed_bytes / tx.total_bytes) * 100) : 100,
                total: 100,
                type: ProgressType.Linear
              })
                .width('100%')
              Text(`${this.formatBytes(tx.committed_bytes)} / ${this.formatBytes(tx.total_bytes)}${tx.compression_saved_bytes > 1024 ? ' · 压缩省 ' + this.formatBytes(tx.compression_saved_bytes) : ''}`)
                .fontSize(11)
                .fontColor('#8B9BB0')
                .width('100%')
            }
            .width('100%')
            .padding(10)
            .borderRadius(10)
            .backgroundColor('#1C2531')
          }, (tx: LiveTransferView) => tx.transfer_id)
        }
        .width('100%')
        .padding(12)
        .borderRadius(12)
        .backgroundColor('#161D26')

        Text(this.toastMessage)
          .fontSize(12)
          .fontColor('#79C0FF')
          .width('100%')
          .padding(10)
          .borderRadius(8)
          .backgroundColor('#121920')
      }
      .padding(14)
      .width('100%')
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#0E1318')
  }
}
