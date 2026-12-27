// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { EngineStateSnapshot } from '../network/NativeBridge';

// Refreshes are read-only. Several user actions with a read in flight
// invalidate it and coalesce into a single new read in the latest scope.
export class SnapshotPoller {
  private enabled: boolean = false;
  private reading: boolean = false;
  private readId: number = 0;
  private started: number = 0;
  private outstanding: number = 0;
  private revision: number = 0;
  private timer: number = -1;
  private failures: number = 0;
  private last: number = 0;
  private load: () => Promise<EngineStateSnapshot>;
  private accept: (snap: EngineStateSnapshot) => void;
  private running: () => boolean;
  private report: (kind: string, count: number) => void;

  constructor(load: () => Promise<EngineStateSnapshot>, accept: (snap: EngineStateSnapshot) => void,
    running: () => boolean, report: (kind: string, count: number) => void) {
    this.load = load;
    this.accept = accept;
    this.running = running;
    this.report = report;
  }

  stale(now: number): boolean {
    return this.enabled && (this.failures >= 2 || now - this.last > 7000);
  }

  blocked(now: number): boolean {
    return this.enabled && this.reading && this.outstanding >= 2 && now - this.started >= 8000;
  }

  // A taskpool read can stop responding instead of rejecting. Retire its
  // result without blocking refresh forever. Allow only one straggler,
  // even if the user keeps tapping refresh or changes tabs repeatedly.
  watch(now: number): void {
    if (!this.enabled || !this.reading || this.outstanding >= 2 || now - this.started < 8000) {
      return;
    }
    this.readId++;
    this.reading = false;
    this.failures++;
    this.report('timeout', this.failures);
    this.schedule(0);
  }

  suspend(): void {
    this.enabled = false;
    this.revision++;
    clearTimeout(this.timer);
  }

  refresh(): void {
    if (!this.enabled) {
      this.last = Date.now();
      this.failures = 0;
      this.enabled = true;
    }
    this.revision++;
    clearTimeout(this.timer);
    if (!this.reading) {
      this.schedule(0);
    }
  }

  private schedule(wait: number): void {
    this.timer = setTimeout(() => { this.poll(); }, wait);
  }

  private async poll(): Promise<void> {
    if (this.reading || !this.enabled) {
      return;
    }
    const epoch = this.revision;
    const id = ++this.readId;
    this.started = Date.now();
    this.outstanding++;
    this.reading = true;
    try {
      const state = await this.load();
      if (this.enabled && id === this.readId && epoch === this.revision) {
        this.accept(state);
        if (this.failures > 0) {
          this.report('recovered', this.failures);
        }
        this.last = Date.now();
        this.failures = 0;
      }
    } catch (error) {
      if (this.enabled && id === this.readId && epoch === this.revision) {
        this.failures++;
        if (this.failures === 1 || this.failures % 60 === 0) {
          const message = error instanceof Error ? error.message : '';
          const kind = message.includes('not initialized') ? 'engine' :
            (message.includes('后台服务') ? 'worker' :
              (message.includes('unknown native command') ? 'version' : 'snapshot'));
          this.report(kind, this.failures);
        }
      }
    } finally {
      this.outstanding--;
      if (id === this.readId) {
        this.reading = false;
        if (this.enabled) {
          let delay = this.running() ? 360 : 800;
          if (this.failures > 0) {
            delay = Math.min(3000, 300 * Math.pow(2, Math.min(this.failures - 1, 4)));
          }
          this.schedule(epoch !== this.revision ? 0 : delay);
        }
      }
    }
  }
}
