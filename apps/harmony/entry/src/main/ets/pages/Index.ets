// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { common } from '@kit.AbilityKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { decodeHotspot, HOTSPOT_PREFIX, HotspotInvite, matchingPc } from '../model/HotspotInvite';
import { HotspotSession, HotspotView, emptyHotspot } from '../model/HotspotSession';
import { ResumeCard } from '../components/ResumeCard';
import { ConnectCard } from '../components/ConnectCard';
import { Composer } from '../components/Composer';
import { DeviceListsPanel } from '../components/DeviceListsPanel';
import { TransferPanel } from '../components/TransferPanel';
import { ConsentPanel } from '../components/ConsentPanel';
import { SettingsPanel } from '../components/SettingsPanel';
import { InboxPanel } from '../components/InboxPanel';
import { SnapshotPoller } from '../model/SnapshotPoller';
import { TransferScreen, transferring } from '../model/TransferScreen';
import { componentIssue } from '../model/BuildInfo';
import { AppClient, emptyState } from '../model/AppClient';
import { byteSize, deviceRows, DeviceRow, friendlyError, isActive, remaining, resumeRow, visibilityText } from '../model/Presentation';
import { EngineStateSnapshot, LiveTransferView, QrOffer, TrustedPeerView, VisibilityMode } from '../network/NativeBridge';
import { Preparation } from '../storage/Preparation';
import { describeUris, PickedFile, pickFilesToSend, pickMediaToSend } from '../storage/FilePicker';

@Entry
@Component
struct Index {
  @StorageLink('sharedFileUris') @Watch('onShare') sharedFileUris: string[] = [];
  @State snap: EngineStateSnapshot = emptyState();
  @State devices: DeviceRow[] = [];
  @State files: PickedFile[] = [];
  @State page: string = 'home';
  @State rejoin: LiveTransferView | undefined = undefined;
  @State busy: boolean = false;
  @State initError: string = '';
  @State buildIssue: string = '';
  @State hint: string = '';
  @State problem: boolean = false;
  @State remember: boolean = false;
  @State diagnostics: boolean = false;
  @State keepBright: boolean = false;
  @State screenActive: boolean = false;
  @State codeReset: number = 0;
  @State networkHint: string = '';
  @State pairing: boolean = false;
  @State prepText: string = '';
  private preparation: Preparation | undefined = undefined;
  @State browserBack: number = 0;
  @State submitting: boolean = false;
  @State issue: string = '';
  @State now: number = Math.floor(Date.now() / 1000);
  @State offer: QrOffer | undefined = undefined;
  private startingAt: number = 0;
  @State pausedRefresh: boolean = false;
  @State refreshBlocked: boolean = false;

  @State hot: HotspotView = emptyHotspot();
  private hotspot: HotspotSession = new HotspotSession();
  private client?: AppClient;
  private clock: number = -1;
  private noticeTimer: number = -1;
  private visible: boolean = true;
  private alive: boolean = true;
  private initializing: boolean = false;
  private snapshotKey: string = '';
  private scroller: Scroller = new Scroller();
  private snapshots: SnapshotPoller = new SnapshotPoller(
    async (): Promise<EngineStateSnapshot> => {
      if (!this.client) {
        throw new Error('not initialized');
      }
      return this.client.native.snapshot(this.page !== 'history');
    },
    (state: EngineStateSnapshot) => { this.apply(state); },
    () => this.hasPrompt() || this.activeTransfer(),
    (kind: string, count: number) => {
      if (kind === 'recovered') {
        hilog.info(0x5A54, 'ZTransferState', 'Refresh recovered after %{public}d failures', count);
      } else {
        hilog.warn(0x5A54, 'ZTransferState', 'Refresh failure %{public}s count=%{public}d', kind, count);
      }
    }
  );
  private screen: TransferScreen = new TransferScreen((held: boolean, error: string) => {
    if (!this.alive) {
      return;
    }
    this.screenActive = held;
    if (error) {
      this.keepBright = false;
      this.message(error, true);
    }
  });

  private syncScreen(): void {
    this.screen.request(this.alive && this.visible && this.keepBright && !this.pausedRefresh &&
      this.snap.transfers.some((item: LiveTransferView) => transferring(item.status)));
  }

  aboutToAppear(): void {
    this.alive = true;
    this.onShare();
    this.boot();
    this.clock = setInterval(() => {
      const time = Math.floor(Date.now() / 1000);
      if (this.hotspot.expired(time) && !this.busy && !this.hasPrompt() && !this.activeTransfer()) {
        this.stopHotspot(true);
      }
      if (this.offer || this.hasPrompt()) {
        this.now = time;
      }
      if (this.offer && this.offer.expires_at_unix <= time) {
        this.closeCode();
        this.message('二维码已过期，可重新生成');
      }
      const now = Date.now();
      this.snapshots.watch(now);
      this.refreshBlocked = this.visible && this.snapshots.blocked(now);
      this.pausedRefresh = this.visible && (this.snapshots.stale(now) ||
        (this.initializing && this.startingAt > 0 && now - this.startingAt > 7000));
      if (this.pausedRefresh && this.keepBright) {
        this.screen.request(false);
      }
    }, 1000);
  }

  onPageShow(): void {
    this.visible = true;
    if (this.snap.listen_port) {
      this.refresh();
    }
  }

  onPageHide(): void {
    this.visible = false;
    this.screen.request(false);
    this.snapshots.suspend();
    this.pausedRefresh = false;
    this.closeCode();
  }

  aboutToDisappear(): void {
    this.alive = false;
    this.screen.request(false);
    this.preparation?.stop();
    this.hotspot.end();
    this.client?.setDiagnostics(false);
    this.snapshots.suspend();
    clearTimeout(this.noticeTimer);
    clearInterval(this.clock);
    this.closeCode();
  }

  onBackPress(): boolean {
    if (this.offer) {
      this.closeCode();
      return true;
    }
    if (this.hasPrompt()) {
      return true;
    }
    if (this.page === 'inbox' || this.page === 'folders') {
      this.browserBack++;
      return true;
    }
    if (this.page !== 'home') {
      this.navigate('home');
      return true;
    }
    return false;
  }

  private navigate(target: string): void {
    const changeScope = (this.page === 'history') !== (target === 'history');
    if (target !== 'reconnect' && this.rejoin) {
      this.rejoin = undefined;
      this.networkHint = '';
      this.codeReset++;
    }
    this.page = target;
    if (changeScope) {
      this.refresh();
    }
    this.scroller.scrollTo({ xOffset: 0, yOffset: 0 });
  }

  private message(text: string, error: boolean = false): void {
    clearTimeout(this.noticeTimer);
    this.hint = text;
    this.problem = error;
    this.noticeTimer = setTimeout(() => { this.hint = ''; }, error ? 7000 : 3300);
  }

  private explain(error: BusinessError): void {
    if (error.code !== 20101002) {
      this.message(friendlyError(error.message ?? '操作失败，请重试'), true);
    }
  }

  private async boot(): Promise<void> {
    if (this.initializing) {
      return;
    }
    this.initializing = true;
    this.initError = '';
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext;
      this.client = new AppClient(context);
      this.startingAt = Date.now();
      const data = await this.client.boot();
      this.buildIssue = componentIssue(data.native_build);
      if (this.buildIssue) {
        hilog.warn(0x5A54, 'ZTransferState', 'Native release is missing or mismatched');
      }
      this.apply(data);
      this.refresh();
    } catch (err) {
      this.initError = friendlyError(err instanceof Error ? err.message : String(err));
      this.pausedRefresh = false;
    } finally {
      this.startingAt = 0;
      this.initializing = false;
    }
  }

  private hasPrompt(): boolean {
    return this.snap.pending_pairings.length > 0 || this.snap.pending_incoming_transfers.length > 0 ||
      !!this.snap.active_outbound_pin;
  }

  private apply(data: EngineStateSnapshot): void {
    if (!this.alive) {
      return;
    }
    this.pausedRefresh = false;
    if (this.diagnostics) {
      this.client?.sample(data);
    }
    const key = JSON.stringify(data);
    if (key === this.snapshotKey) {
      this.syncScreen();
      return;
    }
    if (this.offer && this.offer.session_id !== data.active_qr_session) {
      this.offer = undefined;
      if (data.qr_network_changed) {
        this.message('网络已切换，请重新生成二维码');
      }
    }
    const previous = this.snap;
    const retired = previous.transfers.some((old: LiveTransferView) => {
      return old.direction === 'upload' && (isActive(old) || old.can_resume) &&
        !data.transfers.some((t: LiveTransferView) => t.transfer_id === old.transfer_id && (isActive(t) || t.can_resume));
    });
    this.snapshotKey = key;
    this.snap = data;
    this.syncScreen();
    if (this.rejoin && !resumeRow(data.transfers, this.rejoin.transfer_id)) {
      this.navigate('history');
    }
    const list = deviceRows(data);
    if (JSON.stringify(list) !== JSON.stringify(this.devices)) {
      this.devices = list;
    }
    if (!this.hasPrompt()) {
      this.issue = '';
    }
    if (retired) {
      this.client?.tidy();
    }
  }

  private refresh(): void {
    if (this.visible && this.alive && this.client && this.snap.listen_port) {
      this.snapshots.refresh();
    }
  }

  private append(items: PickedFile[]): boolean {
    const seen = new Set<string>(this.files.map((item: PickedFile) => item.uri));
    const fresh = items.filter((item: PickedFile) => !seen.has(item.uri));
    if (fresh.length > 0) {
      this.files = this.files.concat(fresh);
      this.navigate('home');
      return true;
    }
    return false;
  }

  private onShare(): void {
    if (!this.sharedFileUris || !this.sharedFileUris.length) {
      return;
    }
    const incoming = this.sharedFileUris;
    this.sharedFileUris = [];
    try {
      const entries = describeUris(incoming);
      if (entries.length === 0) {
        this.message('未添加文件，请在应用内重新选择', true);
        return;
      }
      const added = this.append(entries);
      this.message(added ? '已添加分享的文件，请选择接收设备' : '文件已在待发送列表');
    } catch (err) {
      this.message('无法读取分享的文件，请在应用内选择', true);
    }
  }

  private async pick(folder: boolean, media: boolean = false): Promise<void> {
    if (this.busy) {
      return;
    }
    this.busy = true;
    try {
      const picked = media ? await pickMediaToSend() : await pickFilesToSend(folder);
      if (picked.length > 0 && !this.append(picked)) {
        this.message('文件已在待发送列表');
      }
    } catch (err) {
      this.explain(err as BusinessError);
    } finally {
      this.busy = false;
    }
  }

  private async send(peers: DeviceRow[], code: string, pairOnly: boolean = false): Promise<void> {
    if (!this.client || this.busy) {
      return;
    }
    const selection: PickedFile[] = pairOnly ? [] : this.files.slice();
    this.busy = true;
    this.pairing = !!code;
    const job = new Preparation((index: number, count: number, written: number, size: number) => {
      if (!this.alive) {
        return;
      }
      const part = count > 1 ? ' ' + index.toString() + ' / ' + count.toString() + ' 项' : '';
      this.prepText = size > 0 ? '正在准备' + part + ' · 已复制 ' + byteSize(written) + ' / ' + byteSize(size) :
        '正在准备发送' + part;
    });
    this.preparation = job;
    this.networkHint = '';
    this.hint = '';
    try {
      const result = await this.client.submit(selection, peers, code, this.remember, () => {
        this.pairing = false;
        if (code) {
          this.hotspot.authenticated();
        }
        this.codeReset += 1;
        this.refresh();
      }, job);
      if (result.failures.length === 0 && result.queued) {
        const submitted = new Set<string>(selection.map((item: PickedFile) => item.uri));
        this.files = this.files.filter((item: PickedFile) => !submitted.has(item.uri));
      }
      const failed = result.failures.map((peer: DeviceRow) => peer.nickname).join('、');
      this.message(failed ? failed + ' · ' + result.message : result.message, !!failed);
    } catch (err) {
      const raw = err instanceof Error ? err.message : '';
      if (job.stopped()) {
        this.message('已停止准备，待发送列表已保留');
      } else if (code && !this.pairing) {
        this.message('已配对，尚未发送。' + friendlyError(raw), true);
      } else if (code && raw.includes('扫码')) {
        this.hotspot.needsCode();
        this.networkHint = friendlyError(raw);
        this.scroller.scrollEdge(Edge.Top);
      } else {
        this.explain(err as BusinessError);
      }
    } finally {
      this.preparation = undefined;
      this.prepText = '';
      this.pairing = false;
      this.busy = false;
      this.refresh();
    }
  }

  private async scan(): Promise<void> {
    if (this.busy || !this.client) {
      return;
    }
    this.busy = true;
    const targetId = this.rejoin?.transfer_id;
    let code = '';
    try {
      code = await this.client.scan();
    } catch (err) {
      this.message('未完成扫码，也可以粘贴电脑端口令连接');
    } finally {
      this.busy = false;
    }
    if (code && this.alive && this.rejoin?.transfer_id === targetId) {
      this.useCode(code, true);
    }
  }

  private useCode(code: string, scanned: boolean): void {
    if (!scanned) {
      this.codeReset++;
    }
    if (code.startsWith(HOTSPOT_PREFIX)) {
      if (this.hotspot.active()) {
        this.message('请先结束本次热点直传，或改扫普通连接码', true);
        return;
      }
      try {
        const ticket = decodeHotspot(code, Math.floor(Date.now() / 1000));
        if (this.rejoin && this.rejoin.reconnect_to !== ticket.fingerprint) {
          this.message('这不是原任务的电脑，请换用原电脑上的热点码', true);
          return;
        }
        const host = ticket.host === 'phone';
        const title = host ? '由手机开启临时热点？' : '加入电脑临时热点？';
        const details = host ? '保持电脑热点码窗口打开，电脑将查找并加入本次临时热点。' :
          '手机会离开当前 Wi-Fi。已选择的文件会保留，不会自动发送。';
        const items: PickedFile[] = this.rejoin ? [] : this.files.slice();
        const sending = host && items.length > 0;
        const send = sending ? '认证后将发送已选的 ' + items.length.toString() + ' 项。' : '';
        this.confirm(title, ticket.ssid + '\n' + details + send + '切换网络可能中断下载。确认二维码来自自己的电脑后再继续。',
          sending ? '开启并发送' : (host ? '开启热点' : '确认加入'),
          () => { this.startHotspot(ticket, items); });
      } catch (err) {
        this.message(err instanceof Error ? err.message : '未识别的热点码', true);
      }
      return;
    }
    if (this.rejoin && !matchingPc(code, this.rejoin.reconnect_to ?? '')) {
      this.message('口令与原任务的电脑不匹配，请在原电脑上重新生成', true);
      return;
    }
    if (!this.hotspot.accepts(code)) {
      this.networkHint = '这个普通码与本次热点的电脑不匹配。请在原电脑上刷新口令，或结束本次热点直传';
      this.scroller.scrollEdge(Edge.Top);
      return;
    }
    if (this.rejoin || this.hotspot.receiveOnly()) {
      this.send([], code, true);
    } else if (scanned && this.files.length > 0) {
      this.confirm('连接并发送？', '将向扫码连接的设备发送已选的 ' + this.files.length.toString() + ' 项。', '连接并发送',
        () => { this.send([], code); });
    } else {
      this.send([], code);
    }
  }

  private async startHotspot(ticket: HotspotInvite, items: PickedFile[]): Promise<void> {
    if (!this.alive || !this.visible || this.busy || this.hotspot.active()) {
      return;
    }
    this.busy = true;
    this.networkHint = '';
    this.codeReset++;
    this.scroller.scrollEdge(Edge.Top);
    const targetId = this.rejoin?.transfer_id;
    const result = await this.hotspot.begin(ticket, () => this.snap.nearby_devices,
      (ip: string) => this.client?.native.hotspotAddress(ticket.passphrase, ip, ticket.port) ?? '',
      (view: HotspotView) => {
        if (this.alive) {
          this.hot = view;
        }
      });
    this.busy = false;
    if (!this.alive) {
      await this.hotspot.end();
      return;
    }
    if (result.error) {
      this.networkHint = result.error;
      return;
    }
    if (!result.code && !result.scan) {
      return;
    }
    if (!this.visible || (this.page !== 'home' && this.page !== 'reconnect') ||
      this.rejoin?.transfer_id !== targetId) {
      this.hotspot.needsCode();
      return;
    }
    if (result.scan) {
      await this.scan();
      return;
    }
    const changed = items.length !== this.files.length ||
      items.some((item: PickedFile, index: number) => item.uri !== this.files[index].uri);
    await this.send([], result.code, !!targetId || this.hotspot.receiveOnly() || changed);
    this.hotspot.needsCode();
    if (!targetId && changed && this.hot.ready) {
      this.message('选择内容已变化，请核对待发送文件后再发送');
    }
  }

  private async stopHotspot(expired: boolean = false): Promise<void> {
    if (await this.hotspot.end() && this.alive) {
      this.message(expired ? '配对等待已超时，临时连接已结束' : '已结束热点直传。可在系统 Wi-Fi 中检查原网络');
      this.refresh();
    }
  }

  private confirm(title: string, message: string, label: string, action: () => void): void {
    this.getUIContext().showAlertDialog({
      title: title,
      message: message,
      primaryButton: { value: '返回', action: () => {} },
      secondaryButton: { value: label, action: action }
    });
  }

  private respond(kind: string, id: string, pin: string, remember: boolean): void {
    if (!this.client || this.submitting) {
      return;
    }
    this.issue = '';
    this.submitting = true;
    try {
      const bridge = this.client.native;
      if (kind === 'receive' || kind === 'reject') {
        bridge.decideIncomingTransfer(id, kind === 'receive');
      } else if (kind === 'pair') {
        bridge.submitPairingPin(id, pin, remember);
      } else if (kind === 'denyPin') {
        bridge.rejectPairing(id);
      } else if (kind === 'stop' && this.snap.active_outbound_pin?.session_id === id) {
        bridge.cancelOutboundPairing();
      }
    } catch (err) {
      this.issue = friendlyError(err instanceof Error ? err.message : String(err));
    } finally {
      this.submitting = false;
      this.refresh();
    }
  }

  private closeCode(): void {
    if (this.offer) {
      this.offer = undefined;
      try {
        this.client?.native.revokeQr();
      } catch (err) {
        this.message('未能撤销二维码，请等待口令到期', true);
      }
    }
  }

  private disconnect(peer: DeviceRow): void {
    if (!peer.fingerprint) {
      return;
    }
    const fp = peer.fingerprint;
    this.confirm('断开设备？', '与「' + peer.nickname + '」的传输可能会中断。', '断开', () => {
      this.setting('disconnect', fp);
    });
  }

  private async setting(action: string, value: string): Promise<void> {
    if (action === 'bright') {
      this.keepBright = value === 'yes';
      this.syncScreen();
      return;
    }
    if (!this.client || this.busy) {
      return;
    }
    const native = this.client.native;
    if (action === 'diagnostics') {
      this.diagnostics = value === 'yes';
      this.client.setDiagnostics(this.diagnostics);
      this.refresh();
      return;
    }
    this.busy = true;
    try {
      if (action === 'name') {
        native.setNickname(value);
        this.message('名称已更新');
      } else if (action === 'mode') {
        native.setVisibility(value as VisibilityMode);
      } else if (action === 'inbox') {
        await this.client.switchDirectory(value === 'private');
        this.message('已更改新任务的接收位置');
      } else if (action === 'remember') {
        this.remember = value === 'yes';
      } else if (action === 'offer') {
        const offer = await native.generateQr(this.remember);
        if (!this.visible || !offer.addrs.some((ip: string) => !ip.startsWith('127.'))) {
          native.revokeQr();
          this.message('请先连接 Wi-Fi 或电脑热点', true);
        } else {
          this.now = Math.floor(Date.now() / 1000);
          this.offer = offer;
        }
      } else if (action === 'disconnect') {
        native.disconnect(value);
        this.message('已断开连接');
      } else if (action === 'browse') {
        this.navigate('inbox');
      } else {
        const peer = this.snap.trusted_peers.find((item: TrustedPeerView) => item.fingerprint === value);
        if (!peer) {
          return;
        }
        if (action === 'revoke') {
          this.confirm('移除信任？', '将断开「' + peer.nickname + '」，下次传输需重新配对。', '移除',
            () => { this.setting('confirmedRevoke', value); });
        } else if (action === 'confirmedRevoke') {
          native.revokePeer(value);
          this.message('已移除信任');
        } else if (action === 'auto') {
          this.confirm('开启自动接收？', '允许「' + peer.nickname + '」直接保存文件，不再逐次询问。请只对自己的设备开启。',
            '开启', () => { this.setting('confirmedAuto', value); });
        } else if (action === 'ask' || action === 'confirmedAuto') {
          native.setPeerAutoAccept(value, action === 'confirmedAuto');
        }
      }
    } catch (err) {
      this.explain(err as BusinessError);
    } finally {
      this.busy = false;
      this.refresh();
    }
  }

  private async exportPath(path: string): Promise<void> {
    if (!this.client || this.busy) {
      return;
    }
    this.busy = true;
    try {
      if (await this.client.export(path)) {
        this.message('已保存副本，原文件仍在接收位置');
      }
    } catch (err) {
      this.explain(err as BusinessError);
    } finally {
      this.busy = false;
    }
  }

  private async task(action: string, item: LiveTransferView): Promise<void> {
    if (!this.client) {
      return;
    }
    const id = item.transfer_id;
    const native = this.client.native;
    try {
      if (action === 'pause') {
        native.pause(id);
      } else if (action === 'reconnect' && item.reconnect_to && item.can_resume && !this.busy) {
        this.rejoin = item;
        this.networkHint = '';
        this.codeReset++;
        this.navigate('reconnect');
      } else if (action === 'resume') {
        native.resume(id);
        if (this.rejoin?.transfer_id === id) {
          this.navigate('history');
        }
      } else if (action === 'cancel') {
        this.confirm('取消发送？', '从队列移除「' + item.title + '」。原文件和已接收的文件都会保留。',
          '取消发送', () => { this.task('confirmedCancel', item); });
      } else if (action === 'confirmedCancel') {
        native.cancelTransfer(id);
      } else if (action === 'discard' && item.can_discard) {
        this.confirm('丢弃未完成的接收？', '将删除「' + item.title +
          '」的临时数据，之后无法继续此任务。已保存的文件会保留。', '确认丢弃',
          () => { this.task('confirmedDiscard', item); });
      } else if (action === 'confirmedDiscard' && item.can_discard) {
        await native.discardReceived(item);
        this.message('已清理临时数据，已保存的文件仍保留');
      } else if (action === 'addReceipt' && !this.busy) {
        this.busy = true;
        try {
          const selected = await this.client.selectReceipt(item);
          this.message(this.append([selected]) ? '已添加，请选择发送设备' : '已在待发送列表');
        } finally {
          this.busy = false;
        }
      } else if (action === 'export' && item.final_path) {
        await this.exportPath(item.final_path);
      } else if (action === 'galleryDenied') {
        this.message('未获得图库保存授权，原文件已保留。请重试或选择另存到。', true);
      } else if (action === 'gallery') {
        if (this.busy) {
          this.message('正在处理文件，请稍后再试');
          return;
        }
        this.busy = true;
        try {
          if (await this.client.gallery(item)) {
            this.message('已保存到相册，接收原件已保留');
          } else {
            this.message('未能保存到相册，接收原件已保留', true);
          }
        } finally {
          this.busy = false;
        }
      } else if (action === 'location' && item.final_path) {
        if (item.final_path.startsWith(this.client.inbox + '/')) {
          this.navigate('inbox');
        } else {
          this.getUIContext().showAlertDialog({
            title: '接收位置', message: item.final_path.replace('/storage/Users/currentUser/', ''),
            confirm: { value: '知道了', action: () => {} }
          });
        }
      }
    } catch (err) {
      this.explain(err as BusinessError);
    } finally {
      this.refresh();
    }
  }

  private clearHistory(): void {
    this.confirm('清除已结束记录？', '保留收到的文件和可继续的任务。应用内文件可以从设置中查看。', '清除', () => {
      try {
        this.client?.native.clearHistory();
        this.client?.tidy();
        this.refresh();
      } catch (err) {
        this.explain(err as BusinessError);
      }
    });
  }

  private highlighted(id: string): boolean {
    return this.page === id || (this.page === 'inbox' && id === 'settings') ||
      ((this.page === 'folders' || this.page === 'reconnect') && id === 'home');
  }

  @Builder
  navigationButton(id: string, title: string, symbol: Resource, inactive: Resource) {
    Button() {
      Column({ space: 3 }) {
        Image(this.highlighted(id) ? symbol : inactive)
          .width(23).height(23)
        Text(title).fontSize(12).fontWeight(FontWeight.Medium)
          .fontColor(this.highlighted(id) ?
            $r('app.color.accent') : $r('app.color.muted'))
      }
    }.layoutWeight(1).height(54).type(ButtonType.Normal).borderRadius(15)
      .accessibilityText(title).backgroundColor(Color.Transparent).onClick(() => this.navigate(id))
  }

  @Builder
  header() {
    Row({ space: 10 }) {
      Image($r('app.media.zt_brand')).height(34).width(34)
      Text('ZTransfer').fontSize(21).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
      Blank()
      Column({ space: 2 }) {
        Text(this.snap.nickname).fontSize(14).fontWeight(FontWeight.Medium)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).fontColor($r('app.color.ink'))
        Text(!this.snap.listen_port ? '正在启动' : visibilityText(this.snap.visibility))
          .fontSize(11).fontColor(this.snap.visibility === 'invisible' ? $r('app.color.muted') : $r('app.color.good'))
      }.constraintSize({ maxWidth: '49%' }).alignItems(HorizontalAlign.End)
        .onClick(() => this.navigate('settings'))
    }.width('100%').height(66).padding({ left: 18, right: 18 }).backgroundColor($r('app.color.page'))
  }

  private activeTransfer(): boolean {
    return this.snap.transfers.some((item: LiveTransferView) => isActive(item));
  }

  @Builder
  recent() {
    TransferPanel({
      tasks: this.snap.transfers, compact: true, keeping: this.screenActive,
      onHistory: () => this.navigate('history'),
      onTask: (action: string, task: LiveTransferView) => { this.task(action, task); }
    })
  }

  private rejoined(): boolean {
    const current = resumeRow(this.snap.transfers, this.rejoin?.transfer_id ?? '');
    return current !== undefined && !current.reconnect_to;
  }

  @Builder
  connectCard() {
    ConnectCard({
      selectedCount: this.rejoin ? 0 : this.files.length, busy: this.busy, reset: this.codeReset, networkHint: this.networkHint,
      onDismissHint: () => { this.networkHint = ''; },
      onScan: () => { this.scan(); },
      hot: this.hot,
      onScanOrdinary: () => { this.hotspot.manual(); },
      onEndHotspot: () => {
        this.confirm('结束热点直传？', '经此热点进行的传输可能中断。只清理应用本次建立的临时连接。', '结束',
          () => { this.stopHotspot(); });
      },
      onCode: (value: string) => { this.useCode(value, false); }
    })
  }

  @Builder
  dashboard() {
    if (this.activeTransfer()) {
      this.recent()
    }
    if (this.hot.name || this.networkHint) {
      this.connectCard()
    }
    Composer({
      files: this.files, busy: this.busy,
      onMedia: () => { this.pick(false, true); },
      onPick: (folder: boolean) => {
        if (folder) {
          this.navigate('folders');
        } else {
          this.pick(false);
        }
      },
      onRemove: (uri: string) => {
        this.files = uri ? this.files.filter((item: PickedFile) => item.uri !== uri) : [];
      }
    })
    DeviceListsPanel({
      devices: this.devices, ready: this.files.length > 0, busy: this.busy,
      visibilityMode: this.snap.visibility, discoveryUnavailable: !!this.snap.discovery_warning,
      onSend: (peers: DeviceRow[]) => { this.send(peers, ''); },
      onDisconnect: (peer: DeviceRow) => { this.disconnect(peer); }
    })
    if (!this.hot.name && !this.networkHint) {
      this.connectCard()
    }
    if (!this.activeTransfer()) {
      this.recent()
    }
    Row({ space: 7 }) {
      Image($r('app.media.zt_folder_muted')).width(17).height(17)
      Text(this.snap.receive_dir === this.client?.inbox ? '接收到应用内' : '接收到下载目录')
        .fontSize(13).fontColor($r('app.color.muted'))
      Blank()
      Text('可用 ' + byteSize(this.snap.free_space_bytes)).fontSize(13).fontColor($r('app.color.muted'))
    }.width('100%').padding({ left: 6, right: 6 }).onClick(() => this.navigate('settings'))
  }

  @Builder
  bodyContent() {
    if (this.initError) {
      Column({ space: 14 }) {
        Text('暂时无法启动传输').fontSize(18).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
        Text(this.initError).fontSize(14).fontColor($r('app.color.muted'))
        Button('重试初始化').backgroundColor('#2864E6').onClick(() => { this.boot(); })
      }.width('100%').padding(22).backgroundColor($r('app.color.paper')).borderRadius(18)
    } else if (!this.snap.listen_port) {
      LoadingProgress().width(42).height(42).color($r('app.color.accent')).margin({ top: 65 })
      Text('正在准备接收位置…').fontColor($r('app.color.muted')).fontSize(14)
    } else if (this.page === 'reconnect' && this.rejoin) {
      ResumeCard({
        name: this.rejoin.title, busy: this.busy, ready: this.rejoined(),
        onClose: () => this.navigate('history'),
        onResume: () => {
          const current = resumeRow(this.snap.transfers, this.rejoin?.transfer_id ?? '');
          if (current && !current.reconnect_to && !this.busy) {
            this.task('resume', current);
          }
        }
      })
      if (!this.rejoined() || this.hot.name) {
        this.connectCard()
      }
    } else if (this.page === 'home') {
      this.dashboard()
    } else if (this.page === 'history') {
      TransferPanel({
        tasks: this.snap.transfers, keeping: this.screenActive,
        onTask: (action: string, item: LiveTransferView) => { this.task(action, item); },
        onClear: () => this.clearHistory()
      })
    } else if (this.page === 'inbox' || this.page === 'folders') {
      InboxPanel({
        rootDir: this.client?.inbox ?? '', downloads: this.client?.downloads ?? '',
        folders: this.page === 'folders', backToken: this.browserBack,
        onExport: (path: string) => { this.exportPath(path); },
        onAdd: (file: PickedFile) => {
          if (!this.append([file])) {
            this.message('已在待发送列表');
          }
        },
        onSystem: () => { this.pick(true); },
        onBack: () => this.navigate(this.page === 'inbox' ? 'settings' : 'home')
      })
    } else {
      SettingsPanel({
        nickname: this.snap.nickname, mode: this.snap.visibility,
        privateInbox: this.snap.receive_dir === this.client?.inbox, free: this.snap.free_space_bytes,
        peers: this.snap.trusted_peers, remember: this.remember, busy: this.busy, diagnostics: this.diagnostics,
        keepBright: this.keepBright,
        onSetting: (action: string, value: string) => { this.setting(action, value); }
      })
    }
  }

  @Builder
  offerCard(offer: QrOffer) {
    Column() {
      Column({ space: 14 }) {
        Text('扫码连接').fontSize(19).fontWeight(FontWeight.Bold).fontColor($r('app.color.ink'))
        QRCode(offer.qr_uri).width(234).height(234).color(Color.Black).backgroundColor(Color.White)
          .padding(16).borderRadius(12)
        Text(remaining(offer.expires_at_unix, this.now) + ' 后失效 · 仅供本人设备扫描')
          .fontSize(13).fontColor($r('app.color.muted'))
        Button('关闭并失效').width('100%').height(42).backgroundColor('#2864E6')
          .onClick(() => this.closeCode())
      }.padding(18).width('100%').constraintSize({ maxWidth: 400 })
        .backgroundColor($r('app.color.paper')).borderRadius(20)
    }.height('100%').width('100%').padding(20).justifyContent(FlexAlign.Center)
      .backgroundColor('#77152440').onClick(() => {})
  }

  build() {
    Stack({ alignContent: Alignment.Center }) {
      Column() {
        this.header()
        if (this.buildIssue || this.pausedRefresh || this.snap.discovery_warning) {
          Row({ space: 9 }) {
            Text(this.buildIssue || (this.pausedRefresh ?
              (this.initializing ? '正在启动传输服务，请稍候' : (this.refreshBlocked ?
                '进度长时间未更新，请先到对方设备查看记录，勿重复发送' : '进度更新延迟，正在重试。无需重复发送')) :
              (this.snap.discovery_warning ?? '')))
              .layoutWeight(1).fontSize(13).fontColor($r('app.color.warning'))
            if (!this.buildIssue && !this.initializing && this.pausedRefresh && !this.refreshBlocked) {
              Button('刷新状态').height(32).fontSize(13).fontColor($r('app.color.accent'))
                .backgroundColor($r('app.color.paper')).onClick(() => { this.refresh(); })
            }
          }.width('100%').padding(10).backgroundColor($r('app.color.warning_surface'))
        }
        Scroll(this.scroller) {
          Column({ space: 13 }) {
            this.bodyContent()
          }.width('100%').constraintSize({ maxWidth: 680 }).padding({ left: 14, right: 14, top: 3, bottom: 16 })
        }.layoutWeight(1).width('100%').scrollBar(BarState.Auto).align(Alignment.Top)
        if (this.busy && this.prepText) {
          Row({ space: 9 }) {
            Text(this.prepText).layoutWeight(1).fontSize(13).lineHeight(18).fontColor($r('app.color.accent'))
            Button('停止准备').height(32).padding({ left: 9, right: 9 }).fontSize(13)
              .backgroundColor($r('app.color.paper')).fontColor($r('app.color.danger'))
              .onClick(() => {
                this.preparation?.stop();
                this.prepText = '正在停止准备…';
              })
          }.width('100%').padding({ top: 6, bottom: 6, left: 14, right: 14 })
            .backgroundColor($r('app.color.accent_surface'))
        } else if (this.busy || this.hint) {
          Text(this.busy ? (this.pairing ? '正在连接并核对设备身份…' : '正在处理，请稍候…') : this.hint)
            .width('100%').fontSize(13).textAlign(TextAlign.Center).maxLines(3)
            .padding({ top: 9, bottom: 9, left: 12, right: 12 })
            .fontColor(this.problem && !this.busy ? $r('app.color.warning') : $r('app.color.accent'))
            .backgroundColor(this.problem && !this.busy ? $r('app.color.warning_surface') : $r('app.color.accent_surface'))
        }
        Row() {
          this.navigationButton('home', '互传', $r('app.media.zt_exchange'), $r('app.media.zt_exchange_muted'))
          this.navigationButton('history', '记录', $r('app.media.zt_history'), $r('app.media.zt_history_muted'))
          this.navigationButton('settings', '设置', $r('app.media.zt_settings'), $r('app.media.zt_settings_muted'))
        }.width('100%').padding({ top: 4, bottom: 6, left: 8, right: 8 }).backgroundColor($r('app.color.paper'))
      }.width('100%').height('100%').backgroundColor($r('app.color.page'))
      if (this.offer) {
        this.offerCard(this.offer)
      }
      if (this.hasPrompt()) {
        ConsentPanel({
          requests: this.snap.pending_incoming_transfers, pins: this.snap.pending_pairings,
          sending: this.snap.active_outbound_pin ? [this.snap.active_outbound_pin] : [],
          location: this.snap.receive_dir === this.client?.inbox ? '应用内' : '下载目录',
          now: this.now, issue: this.issue, submitting: this.submitting,
          onDecision: (kind: string, id: string, pin: string, remember: boolean) =>
            this.respond(kind, id, pin, remember)
        })
      }
    }.width('100%').height('100%')
  }
}
