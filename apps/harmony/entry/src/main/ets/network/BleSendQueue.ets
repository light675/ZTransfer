// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Sequential BLE multi-select send queue (Option A) for HarmonyOS.
 * Modular design so future dissemination strategies (e.g. epidemic/mesh relay)
 * can replace or wrap this queue cleanly without modifying UI or BLE GATT transport.
 */

import { BleDiscoveredPeer } from './NativeBridge';

export class BleSendQueue {
  private cancelled: boolean = false;
  private running: boolean = false;

  cancel(): void {
    this.cancelled = true;
  }

  isRunning(): boolean {
    return this.running;
  }

  async runSequential(
    peers: BleDiscoveredPeer[],
    sendOne: (peer: BleDiscoveredPeer, index: number, total: number) => Promise<void>,
    onProgress: (statusText: string) => void
  ): Promise<void> {
    if (peers.length === 0) {
      return;
    }
    this.cancelled = false;
    this.running = true;
    const total = peers.length;
    try {
      for (let i = 0; i < total; i++) {
        if (this.cancelled) {
          onProgress('');
          return;
        }
        const peer = peers[i];
        onProgress(`蓝牙队列发送 (${i + 1}/${total})：正在连接「${peer.nickname}」...`);
        try {
          await sendOne(peer, i, total);
        } catch (err) {
          onProgress(
            `蓝牙队列第 ${i + 1}/${total} 台「${peer.nickname}」失败：${err instanceof Error ? err.message : String(err)}`
          );
          await this.delay(1500);
        }
      }
      onProgress('');
    } finally {
      this.running = false;
    }
  }

  private delay(ms: number): Promise<void> {
    return new Promise<void>((resolve) => {
      setTimeout(() => resolve(), ms);
    });
  }
}
