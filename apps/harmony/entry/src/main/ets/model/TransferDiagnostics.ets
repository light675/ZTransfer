// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Only this allow-list and numeric counters cross into the system log.
// Local task aliases are reset when the user turns diagnostics off.
import { EngineStateSnapshot, LiveTransferView } from '../network/NativeBridge';

const ACTIVE: string[] = ['preparing', 'queued', 'connecting', 'awaiting_accept', 'awaiting_pin',
  'checking_resume', 'reconnecting', 'in_progress', 'verifying', 'saving_files', 'proposed'];
const STAGES: string[] = ACTIVE.concat(['waiting_data', 'paused_network', 'paused_insufficient_storage', 'paused_cancelled', 'cleanup_pending',
  'save_failed', 'paused', 'source_changed', 'corrupted_temp', 'failed', 'cancelled', 'rejected', 'completed']);

function count(value: number): number {
  return Number.isFinite(value) && value > 0 ? Math.floor(value) : 0;
}

function reason(error: string): string {
  if (!error) return 'ok';
  if (error.includes('扫码网段可能不同')) return 'different_subnets';
  if (error.includes('扫码多个地址均未连通')) return 'mixed_addresses';
  if (error.includes('扫码连接超时')) return 'tcp_timeout';
  if (error.includes('扫码无可用网络')) return 'unreachable';
  if (error.includes('扫码连接被拒绝')) return 'refused';
  if (error.includes('扫码联网权限受限')) return 'permission';
  if (error.includes('扫码加密握手中断')) return 'handshake';
  if (error.includes('扫码身份验证未通过')) return 'identity';
  if (error.includes('二维码已过期')) return 'expired';
  if (error.includes('insufficient storage') || error.includes('空间不足')) return 'storage';
  if (error.includes('source file changed')) return 'source_changed';
  if (error.includes('checksum')) return 'checksum';
  return 'other';
}

interface Reading {
  alias: number;
  stage: string;
  time: number;
  previous: number;
}

export class TransferDiagnostics {
  private enabled: boolean = false;
  private since: number = 0;
  private links: string = '';
  private serial: number = 0;
  private readings: Map<string, Reading> = new Map<string, Reading>();

  begin(time: number): void {
    this.end();
    this.since = Math.floor(time / 1000);
    this.enabled = true;
  }

  end(): void {
    this.enabled = false;
    this.serial = 0;
    this.links = '';
    this.readings.clear();
  }

  connection(error: string, elapsed: number): string {
    return this.enabled ? 'pair result=' + reason(error) + ' ms=' + count(elapsed).toString() : '';
  }

  sample(frame: EngineStateSnapshot, now: number): string[] {
    const rows: string[] = [];
    if (!this.enabled) return rows;
    const summary = 'peers=' + frame.connected_peers.length.toString() +
      ' nearby=' + frame.nearby_devices.length.toString() +
      ' prompts=' + frame.pending_incoming_transfers.length.toString();
    if (this.links !== summary) {
      this.links = summary;
      rows.push(summary);
    }
    for (const item of frame.transfers) {
      if (rows.length >= 24) break;
      this.read(item, now, rows);
    }
    return rows;
  }

  private read(item: LiveTransferView, now: number, rows: string[]): void {
    const stage = STAGES.includes(item.status) ? item.status : 'unknown';
    const active = ACTIVE.includes(stage);
    const key = item.direction + '/' + item.transfer_id;
    let mark = this.readings.get(key);
    if (!mark) {
      if ((!active && item.updated_at < this.since) || this.readings.size >= 512) return;
      mark = { alias: ++this.serial, stage: '', time: 0, previous: 0 };
      this.readings.set(key, mark);
    }
    const committed = count(item.committed_bytes);
    const delay = now - mark.time;
    if (stage === mark.stage && delay >= 0) {
      if (!active || delay < 1000 || (committed === mark.previous && delay < 10000)) return;
    }
    mark.time = now;
    mark.previous = committed;
    mark.stage = stage;
    const direction = item.direction === 'upload' ? 'send' : (item.direction === 'receive' ? 'receive' : 'other');
    rows.push('job=' + mark.alias.toString() + ' ' + direction + ' stage=' + stage +
      ' bytes=' + committed.toString() + '/' + count(item.total_bytes).toString() +
      ' files=' + count(item.files_done).toString() + '/' + count(item.total_files).toString() +
      ' Bps=' + count(item.bytes_per_sec).toString() + ' reused=' + count(item.resumed_bytes).toString() +
      ' payload=' + count(item.payload_bytes).toString() + ' result=' + reason(item.last_error ?? ''));
  }
}
