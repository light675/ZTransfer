// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { window } from '@kit.ArkUI';

// Only the main window supplied by our own UIAbility. Never target a
// permission sheet, picker, scanner or a window belonging to another app.
let main: window.Window | undefined = undefined;

export function bindTransferWindow(value?: window.Window): void {
  main = value;
}

export function transferring(status: string): boolean {
  return status === 'in_progress' || status === 'verifying' || status === 'checking_resume' ||
    status === 'saving_files';
}

// One in-flight OS update at most. A hide or pause overtaking a late grant
// queues the matching release before another enable can start.
export class TransferScreen {
  private desired: boolean = false;
  private active: boolean = false;
  private busy: boolean = false;
  private owned: window.Window | undefined = undefined;
  private report: (active: boolean, error: string) => void;

  constructor(report: (active: boolean, error: string) => void) {
    this.report = report;
  }

  request(value: boolean): void {
    this.desired = value;
    if (!this.busy && this.desired !== this.active) {
      this.apply();
    }
  }

  private async enable(): Promise<boolean> {
    const host = main;
    if (!host) {
      return false;
    }
    try {
      if (!host.getWindowProperties().isKeepScreenOn) {
        await host.setWindowKeepScreenOn(true);
        this.owned = host;
      }
      return true;
    } catch {
      // The window can disappear between the property read and the grant.
      return false;
    }
  }

  private async release(): Promise<boolean> {
    const host = this.owned;
    if (host) {
      for (let i = 0; i < 3; i++) {
        try {
          await host.setWindowKeepScreenOn(false);
          this.owned = undefined;
          return true;
        } catch {
          if (host !== main) {
            this.owned = undefined;
            return true;
          }
          await new Promise<void>((resolve) => { setTimeout(resolve, 250 * (i + 1)); });
        }
      }
      return false;
    }
    return true;
  }

  private async apply(): Promise<void> {
    this.busy = true;
    try {
      while (this.active !== this.desired) {
        if (this.desired) {
          if (!await this.enable()) {
            const show = this.desired;
            this.desired = false;
            this.report(false, show ? '暂时无法保持亮屏，文件传输会继续' : '');
            return;
          }
          this.active = true;
        } else {
          if (!await this.release()) {
            this.report(true, '未能恢复自动息屏，请在传输结束后关闭应用');
            return;
          }
          this.active = false;
        }
      }
      this.report(this.active, '');
    } finally {
      this.busy = false;
    }
  }
}
