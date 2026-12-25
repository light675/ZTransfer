// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { BleDiscoveryService, PairingBootstrap } from '../protocol/BleDiscovery';
import { WifiCoordinator } from '../network/WifiCoordinator';
import { MtlsTransferClient, ProgressSnapshot } from '../network/MtlsClient';
import { ResumeStore } from '../storage/ResumeStore';
import { pickFilesToSend, PickedFile } from '../storage/FileChunker';

@Entry
@Component
struct Index {
  @State statusMessage: string = '就绪 · 协议 ztransfer/1 · 仅本地加密直连';
  @State bleAdvertising: boolean = false;
  @State qrUriInput: string = '';
  @State pairedPeer: PairingBootstrap | undefined = undefined;
  @State selectedFiles: PickedFile[] = [];
  @State progressPercent: number = 0;
  @State speedLabel: string = '0 MB/s';
  @State networkSwitchConfirmed: boolean = false;

  private bleService: BleDiscoveryService = new BleDiscoveryService();
  private wifiCoord: WifiCoordinator = new WifiCoordinator();
  private resumeStore: ResumeStore = new ResumeStore();
  private activeClient: MtlsTransferClient | undefined = undefined;

  private onProgressUpdate(p: ProgressSnapshot): void {
    if (p.totalBytes > 0) {
      this.progressPercent = Math.min(100, (p.committedBytes / p.totalBytes) * 100);
    }
    this.speedLabel = `${(p.bytesPerSec / (1024 * 1024)).toFixed(2)} MB/s`;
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
      Column({ space: 14 }) {
        Column({ space: 4 }) {
          Text('ZTransfer · 原生鸿蒙')
            .fontSize(22)
            .fontWeight(FontWeight.Bold)
            .fontColor('#E6EDF3')
          Text('蓝牙发现确认 → 本地 Wi-Fi 加密直传 → 断点续传')
            .fontSize(12)
            .fontColor('#8B98A5')
        }
        .width('100%')
        .alignItems(HorizontalAlign.Start)

        // 1. BLE Discovery & Authenticated Pairing
        Column({ space: 10 }) {
          Text('1. 近距离发现与身份核验')
            .fontSize(15)
            .fontWeight(FontWeight.Medium)
            .fontColor('#C9D1D9')
          Row({ space: 10 }) {
            Button(this.bleAdvertising ? '停止 BLE 广播' : '开启匿名 BLE 发现')
              .onClick(async () => {
                if (this.bleAdvertising) {
                  this.bleService.stopAdvertising();
                  this.bleAdvertising = false;
                  this.statusMessage = '已停止 BLE 发现广播';
                } else {
                  try {
                    await this.bleService.startForegroundAdvertising();
                    this.bleAdvertising = true;
                    this.statusMessage = 'BLE 仅广播 12 字节短期随机标识（不含文件名与隐私）';
                  } catch (e) {
                    this.statusMessage = `开启 BLE 失败: ${String(e)}`;
                  }
                }
              })
          }
          TextInput({ placeholder: '粘贴或扫码导入电脑端一次性配对码 (ztransfer://pair/v1?...)' })
            .onChange((v: string) => {
              this.qrUriInput = v;
            })
            .backgroundColor('#0D1117')
            .fontColor('#E6EDF3')
          Button('解析并核验电脑身份')
            .onClick(() => {
              try {
                const nowSecs = Math.floor(Date.now() / 1000);
                this.pairedPeer = this.bleService.parsePairingQrUri(this.qrUriInput.trim(), nowSecs);
                this.statusMessage = `已核验电脑指纹：${this.pairedPeer.peer_fingerprint.slice(0, 16)}...`;
              } catch (e) {
                this.statusMessage = `配对核验失败：${String(e)}`;
              }
            })
        }
        .width('100%')
        .padding(14)
        .borderRadius(10)
        .backgroundColor('#171F27')

        // 2. Local Wi-Fi Link Selection
        Column({ space: 10 }) {
          Text('2. 本地 Wi-Fi 通路（不依赖公网/云端）')
            .fontSize(15)
            .fontWeight(FontWeight.Medium)
            .fontColor('#C9D1D9')
          Row({ space: 8 }) {
            Toggle({ type: ToggleType.Switch, isOn: this.networkSwitchConfirmed })
              .onChange((isOn: boolean) => {
                this.networkSwitchConfirmed = isOn;
              })
            Text('同意切换临时 Wi-Fi（可能会短暂暂停当前网络）')
              .fontSize(12)
              .fontColor('#8B98A5')
          }
          Row({ space: 10 }) {
            Button('复用当前局域网')
              .onClick(() => {
                this.statusMessage = this.wifiCoord.isWifiActive()
                  ? '将优先复用当前已连接 WLAN 进行 mTLS 直连'
                  : '当前未开启 WLAN，请确认切换临时网络或连接手动热点';
              })
            Button('释放临时网络')
              .onClick(async () => {
                await this.wifiCoord.releaseAppTemporaryNetwork();
                this.statusMessage = '已释放本应用添加的临时 Wi-Fi 配置（不影响用户热点）';
              })
          }
        }
        .width('100%')
        .padding(14)
        .borderRadius(10)
        .backgroundColor('#171F27')

        // 3. File Selection & Resumable Transfer
        Column({ space: 10 }) {
          Text('3. 选择大文件并加密传输')
            .fontSize(15)
            .fontWeight(FontWeight.Medium)
            .fontColor('#C9D1D9')
          Button('选择待发送文件')
            .onClick(async () => {
              try {
                this.selectedFiles = await pickFilesToSend();
                this.statusMessage = `已选择 ${this.selectedFiles.length} 个文件，准备按 8 MiB 分块校验发送`;
              } catch (e) {
                this.statusMessage = `选择文件取消或失败：${String(e)}`;
              }
            })
          ForEach(this.selectedFiles, (item: PickedFile) => {
            Text(`• ${item.fileName}`)
              .fontSize(13)
              .fontColor('#79C0FF')
              .width('100%')
          })
          Progress({ value: this.progressPercent, total: 100, type: ProgressType.Linear })
            .width('100%')
          Text(`进度：${this.progressPercent.toFixed(1)}% · 速率：${this.speedLabel}`)
            .fontSize(12)
            .fontColor('#8B98A5')
        }
        .width('100%')
        .padding(14)
        .borderRadius(10)
        .backgroundColor('#171F27')

        Text(this.statusMessage)
          .fontSize(12)
          .fontColor('#79C0FF')
          .width('100%')
          .padding(10)
          .borderRadius(8)
          .backgroundColor('#121920')
      }
      .padding(16)
      .width('100%')
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#0F1419')
  }
}
