// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { HotspotInvite, linkCode, privateAddresses, privateHost, selectPcAddresses } from '../model/HotspotInvite';
import { DiscoveredDevice } from './NativeBridge';
import { GroupDetails, HotspotRadio, MANUAL, ManualJoinError, P2pStatus } from './HotspotRadio';

// Creating a group is asynchronous even after createGroup returns.
const GROUP_START_MS: number = 12000;
const GROUP_STOP_MS: number = 4000;
const CLEANUP_INTERVAL_MS: number = 320;

function delay(ms: number): Promise<void> {
  return new Promise<void>((resolve) => { setTimeout(resolve, ms); });
}

// An application-owned group has a unique name and, once associated, a
// network ID. A client candidate has an opaque per-application identifier.
export class HotspotLink {
  private radio: HotspotRadio = new HotspotRadio();
  private group: string = '';
  private groupPendingUntil: number = 0;
  private groupId: number | undefined = undefined;
  private candidate: number = -1;
  private cancelled: boolean = false;
  private useOrdinary: boolean = false;
  private manualAllowed: boolean = false;
  private starting: boolean = false;
  private releasing: boolean = false;
  private interrupt?: () => void;

  active(): boolean {
    return this.group.length > 0 || this.candidate >= 0;
  }

  manualAvailable(): boolean {
    return this.active() && !this.cancelled && this.manualAllowed;
  }

  manual(): void {
    if (this.starting && this.active() && !this.cancelled) {
      this.useOrdinary = true;
      this.interrupt?.();
    }
  }

  cancel(): void {
    this.cancelled = true;
    this.interrupt?.();
  }

  // A stalled system service or dismissed consent sheet must never leave
  // the page permanently busy. Compensate for a late candidate allocation.
  private bounded<T>(operation: Promise<T>, ms: number = 4500, late?: (result: T) => void): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      let done: boolean = false;
      let timer: number = -1;
      const finish = (): boolean => {
        if (done) {
          return false;
        }
        done = true;
        clearTimeout(timer);
        this.interrupt = undefined;
        return true;
      };
      if (!this.releasing) {
        this.interrupt = () => {
          if (finish()) {
            reject(new Error('已取消热点直传'));
          }
        };
      }
      timer = setTimeout(() => {
        if (finish()) {
          reject(new Error('等待系统 Wi-Fi 响应超时，请检查连接后重试'));
        }
      }, ms);
      operation.then((result: T) => {
        if (finish()) {
          resolve(result);
        } else {
          late?.(result);
        }
      }, (err: Error) => {
        if (finish()) {
          reject(err);
        }
      });
    });
  }

  private check(ticket: HotspotInvite): void {
    if (this.cancelled) {
      throw new Error('已取消热点直传');
    }
    if (Math.floor(Date.now() / 1000) >= ticket.expires) {
      throw new Error('热点码已过期，请在电脑端生成新的连接码');
    }
  }

  private matches(info: GroupDetails): boolean {
    return info.owner && info.name === this.group && (this.groupId === undefined || this.groupId === info.id);
  }

  private async create(ticket: HotspotInvite): Promise<string> {
    const previous = await this.bounded(this.radio.status());
    if (!previous.idle) {
      throw new Error('手机已有 Wi-Fi 直连。请先结束原直连，或改用同网扫码');
    }
    this.check(ticket);
    this.radio.create(ticket);
    this.group = ticket.ssid;
    this.groupPendingUntil = Date.now() + GROUP_START_MS;
    for (let i = 0; i < 24 && Date.now() < this.groupPendingUntil; i++) {
      await delay(500);
      this.check(ticket);
      let link: P2pStatus;
      let info: GroupDetails;
      try {
        link = await this.bounded(this.radio.status());
        this.check(ticket);
        if (!link.owner) {
          continue;
        }
        info = await this.bounded(this.radio.details());
      } catch {
        this.check(ticket);
        continue;
      }
      this.check(ticket);
      if (!this.matches(info)) {
        throw new Error('系统返回了其他直连网络，未操作该网络。请改用手动热点');
      }
      this.groupId = info.id;
      if (info.password && !/^\*+$/.test(info.password) && info.password !== ticket.passphrase) {
        throw new Error('系统没有采用临时密码，请结束本次热点后改用手动连接');
      }
      if (link.ip && privateHost(link.ip)) {
        return link.ip;
      }
      if (info.ip && privateHost(info.ip)) {
        return info.ip;
      }
    }
    throw new Error('等待手机建立临时热点超时。请结束本次热点，或改用系统个人热点');
  }

  private async join(ticket: HotspotInvite): Promise<void> {
    this.candidate = await this.bounded(this.radio.add(ticket), 6000, (id: number) => {
      if (id >= 0 && id !== this.candidate) {
        this.radio.forget(id).catch(() => {});
      }
    });
    this.check(ticket);
    if (this.candidate < 0) {
      throw new Error('系统未接受本次 Wi-Fi 配置，请手动加入电脑热点');
    }
    await this.bounded(this.radio.join(this.candidate), 45000);
  }

  private async lookup(ticket: HotspotInvite, owner: string, since: number,
    nearby: () => DiscoveredDevice[], hint: (ip: string) => string): Promise<string[]> {
    if (ticket.host === 'phone') {
      let incoming = '';
      try {
        incoming = hint(owner);
      } catch {
        // An older native library can still use ordinary discovery.
      }
      const addresses = selectPcAddresses(ticket, owner, [], nearby(), since, incoming);
      if (addresses.length > 0 && !this.matches(await this.bounded(this.radio.details()))) {
        throw new Error('手机热点已变更，请重新发起连接');
      }
      return addresses;
    }
    try {
      const wifi = await this.bounded(this.radio.station());
      if (wifi.ssid !== ticket.ssid && wifi.ssid !== '"' + ticket.ssid + '"') {
        return [];
      }
      const gateways = privateAddresses(wifi.gateway).concat(privateAddresses(wifi.server));
      for (const local of privateAddresses(wifi.address)) {
        const found = selectPcAddresses(ticket, local, gateways, nearby(), since);
        if (found.length > 0) {
          return found;
        }
      }
    } catch {
      // The station can be associated while its DHCP lease is still pending.
    }
    return [];
  }

  async prepare(ticket: HotspotInvite, nearby: () => DiscoveredDevice[],
    show: (value: string, ready: boolean) => void, hint: (ip: string) => string = () => ''): Promise<string> {
    if (this.starting || this.releasing || this.active()) {
      throw new Error('请先结束之前的热点直传');
    }
    this.starting = true;
    this.cancelled = false;
    this.useOrdinary = false;
    this.manualAllowed = false;
    const since = Math.floor(Date.now() / 1000);
    try {
      this.check(ticket);
      this.radio.ready(ticket.host);
      let owner = '';
      if (ticket.host === 'phone') {
        show('正在创建手机临时热点', false);
        owner = await this.create(ticket);
        show('热点已开启，等待电脑自动加入。请保持两端应用和热点码窗口打开', true);
      } else {
        show('请在系统提示中确认加入电脑热点', false);
        await this.join(ticket);
        show('正在等待加入电脑热点并获取地址', true);
      }
      // Windows can wait for the exact SSID or join manually. Keep the
      // original invitation deadline across either path and bound the loop
      // even if the clock changes.
      const host = ticket.host === 'phone';
      const attempts = host ? 600 : 90;
      const until = Math.min(ticket.expires * 1000, Date.now() + attempts * 500);
      for (let i = 0; i < attempts && Date.now() < until; i++) {
        this.check(ticket);
        if (this.useOrdinary) {
          return '';
        }
        if (host && i === 90) {
          show('手机热点仍在等待。查看电脑查找进度，若已加入，可改扫电脑上的普通码', true);
        }
        const addresses = await this.lookup(ticket, owner, since, nearby, hint);
        this.check(ticket);
        if (this.useOrdinary) {
          return '';
        }
        if (addresses.length > 0) {
          return linkCode(ticket, addresses);
        }
        await delay(500);
      }
      this.check(ticket);
      this.manualAllowed = true;
      throw new Error('还未找到电脑。请确认两端已连到同一热点，再点电脑端「改用普通码」并重新扫码');
    } catch (err) {
      if (this.useOrdinary && !this.cancelled && this.active()) {
        return '';
      }
      if (err instanceof ManualJoinError && this.candidate >= 0) {
        this.manualAllowed = true;
      }
      throw new Error(err instanceof Error ? err.message : MANUAL);
    } finally {
      this.starting = false;
    }
  }

  private async removeOwnGroup(): Promise<boolean> {
    let requested = false;
    // If cancelled before the group formed, a single DISCONNECTED reading
    // does not settle the earlier request. Observe through its normal window.
    // A known group only needs the shorter removal budget.
    const pendingUntil = this.groupId === undefined ? this.groupPendingUntil : 0;
    let remaining = Math.ceil(Math.max(0, Math.min(GROUP_START_MS, pendingUntil - Date.now()))
      / CLEANUP_INTERVAL_MS);
    let stopBy = Date.now() + remaining * CLEANUP_INTERVAL_MS + GROUP_STOP_MS;
    let rounds = remaining + Math.ceil(GROUP_STOP_MS / CLEANUP_INTERVAL_MS);
    while (rounds-- > 0 && Date.now() < stopBy) {
      const state = await this.bounded(this.radio.status());
      if (state.owner) {
        const info = await this.bounded(this.radio.details());
        if (!this.matches(info)) {
          return true;
        }
        if (!requested) {
          this.groupId = info.id;
          this.radio.remove();
          requested = true;
          stopBy = Date.now() + GROUP_STOP_MS;
          rounds = Math.ceil(GROUP_STOP_MS / CLEANUP_INTERVAL_MS);
        }
      } else if (state.idle && (requested || remaining <= 0 || Date.now() >= pendingUntil)) {
        return true;
      } else if (!state.idle && !state.owner && this.groupId !== undefined) {
        return true;
      }
      await delay(CLEANUP_INTERVAL_MS);
      remaining--;
    }
    return false;
  }

  async release(): Promise<boolean> {
    this.cancel();
    if (this.starting || this.releasing) {
      return false;
    }
    this.releasing = true;
    try {
      if (this.candidate >= 0) {
        await this.bounded(this.radio.forget(this.candidate));
        this.candidate = -1;
      }
      if (this.group) {
        if (!await this.removeOwnGroup()) {
          return false;
        }
        this.group = '';
        this.groupId = undefined;
        this.groupPendingUntil = 0;
      }
      return true;
    } catch {
      return false;
    } finally {
      this.releasing = false;
    }
  }
}
