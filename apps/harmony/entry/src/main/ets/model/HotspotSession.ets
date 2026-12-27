// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { HotspotInvite, matchingPc } from './HotspotInvite';
import { HotspotLink } from '../network/HotspotLink';
import { DiscoveredDevice } from '../network/NativeBridge';

export interface HotspotView {
  name: string;
  status: string;
  working: boolean;
  ready: boolean;
  canScan: boolean;
  closing: boolean;
}

export function emptyHotspot(): HotspotView {
  return { name: '', status: '', working: false, ready: false, canScan: false, closing: false };
}

export interface PreparedHotspot {
  code: string;
  scan: boolean;
  error: string;
}

// Never place credentials, private lease data or the QR itself in view state.
// The user can change address and token while keeping the same computer.
export class HotspotSession {
  private link: HotspotLink = new HotspotLink();
  private view: HotspotView = emptyHotspot();
  private display: (view: HotspotView) => void = () => {};
  private computer: string = '';
  private receive: boolean = false;
  private deadline: number = 0;
  private pendingScan: boolean = false;
  private stopping: boolean = false;

  active(): boolean {
    return this.view.name.length > 0;
  }

  accepts(code: string): boolean {
    return !this.active() || (!this.stopping && matchingPc(code, this.computer));
  }

  receiveOnly(): boolean {
    return this.active() && this.receive;
  }

  expired(now: number): boolean {
    return this.deadline > 0 && now >= this.deadline && !this.view.working && !this.view.ready;
  }

  private update(status: string, working: boolean, ready: boolean, canScan: boolean): void {
    this.view = { name: this.view.name, status: status, working: working, ready: ready,
      canScan: canScan, closing: this.stopping && working };
    this.display(this.view);
  }

  authenticated(): void {
    if (!this.active() || this.stopping) {
      return;
    }
    this.deadline = 0;
    this.update('设备已认证。传输结束后可以关闭临时连接', false, true, false);
  }

  needsCode(): void {
    if (!this.active() || this.stopping || this.view.ready) {
      return;
    }
    this.update('请在原电脑上改用普通码，再扫一次', false, false, false);
  }

  manual(): void {
    if (this.view.canScan && !this.stopping) {
      this.pendingScan = true;
      this.update('正在结束自动查找', true, false, false);
      this.link.manual();
    }
  }

  async begin(ticket: HotspotInvite, devices: () => DiscoveredDevice[], hint: (ip: string) => string,
    display: (view: HotspotView) => void): Promise<PreparedHotspot> {
    const result: PreparedHotspot = { code: '', scan: false, error: '' };
    if (this.active()) {
      result.error = '请先结束上一次热点直传';
      return result;
    }
    this.display = display;
    this.stopping = false;
    this.pendingScan = false;
    this.computer = ticket.fingerprint;
    this.receive = ticket.host === 'pc';
    this.deadline = Math.min(ticket.expires, Math.floor(Date.now() / 1000) + 300);
    this.view = { name: ticket.ssid, status: '正在准备临时连接', working: true, ready: false,
      canScan: false, closing: false };
    this.display(this.view);
    try {
      const code = await this.link.prepare(ticket, devices, (label: string, ready: boolean) => {
        if (!this.stopping) {
          this.update(label, true, false, ready);
        }
      }, hint);
      if (!this.stopping) {
        if (this.pendingScan) {
          this.update('请用手机扫原电脑上的普通连接码', false, false, false);
          result.scan = true;
        } else {
          this.update('正在认证电脑', false, false, false);
          result.code = code;
        }
        return result;
      }
    } catch (err) {
      if (!this.stopping) {
        const error = err instanceof Error ? err.message : '建立临时热点失败';
        if (this.link.manualAvailable()) {
          this.update(error, false, false, false);
          return result;
        }
        result.error = error;
      }
    }
    await this.cleanup();
    return result;
  }

  // Cancellation during platform work is completed by begin() after the
  // pending native call has unwound. A second click cannot start a new group.
  async end(): Promise<boolean> {
    if (!this.active()) {
      return true;
    }
    if (this.view.working) {
      if (!this.stopping) {
        this.stopping = true;
        this.pendingScan = false;
        this.update('正在取消临时连接', true, false, false);
        this.link.cancel();
      }
      return false;
    }
    return this.cleanup();
  }

  private async cleanup(): Promise<boolean> {
    this.stopping = true;
    this.pendingScan = false;
    this.deadline = 0;
    this.update('正在结束本次临时连接', true, false, false);
    if (!await this.link.release()) {
      this.update('未能清理临时连接，请重试或检查系统 Wi-Fi', false, false, false);
      return false;
    }
    this.computer = '';
    this.receive = false;
    this.view = emptyHotspot();
    this.display(this.view);
    this.display = () => {};
    return true;
  }
}
