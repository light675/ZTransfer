// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { EngineStateSnapshot, LiveTransferView, VisibilityMode } from '../network/NativeBridge';

export interface DeviceRow {
  key: string;
  host: string;
  port: number;
  nickname: string;
  fingerprint?: string;
  connected: boolean;
  trusted: boolean;
  dual: boolean;
}

function addressPresent(host: string, port: number): boolean {
  return !!host && host.trim().length > 0 && Number.isInteger(port) && port >= 0 && port <= 65535;
}

function identityPresent(value?: string): boolean {
  return !!value && /^[0-9a-f]{64}$/.test(value);
}

// Use the identity from the native channel. IP and nickname alone never
// make a peer trusted or connected.
export function deviceRows(state: EngineStateSnapshot): DeviceRow[] {
  const result: DeviceRow[] = [];
  const identities = new Set<string>();
  const addresses = new Set<string>();
  for (const peer of state.connected_peers) {
    const key = 'peer:' + peer.peer_fingerprint;
    const inbound = peer.reverse && (peer.return_channels === 1 || peer.return_channels === 2);
    if (!identityPresent(peer.peer_fingerprint) || identities.has(key) || !addressPresent(peer.host, peer.port) ||
      (peer.port === 0 && !inbound)) {
      continue;
    }
    const row: DeviceRow = {
      key: key, host: peer.host, port: peer.port, nickname: peer.nickname,
      fingerprint: peer.peer_fingerprint, connected: true, trusted: peer.trusted,
      dual: inbound && peer.return_channels === 2
    };
    identities.add(key);
    addresses.add(peer.host + ':' + peer.port.toString());
    result.push(row);
  }
  for (const device of state.nearby_devices) {
    const fp = device.trusted && identityPresent(device.trusted_fingerprint) ?
      device.trusted_fingerprint : undefined;
    if (!addressPresent(device.host, device.port) || device.port === 0 || (!fp && !device.id)) {
      continue;
    }
    const key = fp ? 'peer:' + fp : 'near:' + device.id;
    if (identities.has(key) || addresses.has(device.host + ':' + device.port.toString())) {
      continue;
    }
    const row: DeviceRow = {
      key: key, host: device.host, port: device.port, nickname: device.nickname,
      fingerprint: fp, connected: false, trusted: !!fp, dual: false
    };
    identities.add(key);
    result.push(row);
  }
  return result;
}

export function byteSize(value: number): string {
  if (!Number.isFinite(value) || value < 0) {
    return '—';
  }
  const units: string[] = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
  let bytes = value;
  let index = 0;
  while (bytes >= 1024 && index + 1 < units.length) {
    index++;
    bytes /= 1024;
  }
  return bytes.toFixed(index === 0 ? 0 : 1) + ' ' + units[index];
}

export function discoveryHint(mode: VisibilityMode, unavailable: boolean): string {
  if (unavailable) {
    return '自动发现暂不可用。同网可扫普通码，网络不通时请扫热点码。';
  }
  if (mode === 'invisible') {
    return '本机已隐藏。请在设置中调整可见范围，或用二维码连接。';
  }
  if (mode === 'trusted_only') {
    return '仅查找已信任的设备。要连接新设备，请调整可见范围或扫码。';
  }
  return '同一局域网无需扫码。打开电脑端，选好文件后点设备旁的「发送」。';
}

export function visibilityText(value: VisibilityMode): string {
  if (value === 'trusted_only') {
    return '仅信任设备可见';
  }
  return value === 'invisible' ? '本机已隐藏' : '附近设备可见';
}

export function taskLabel(state: string): string {
  switch (state) {
    case 'preparing': return '正在准备';
    case 'queued': return '排队中';
    case 'connecting': return '正在连接';
    case 'awaiting_accept': return '等待对方接收';
    case 'awaiting_pin': return '等待配对';
    case 'proposed': return '等待确认';
    case 'checking_resume': return '核对续传数据';
    case 'reconnecting': return '正在重新连接';
    case 'in_progress': return '传输中';
    case 'waiting_data': return '等待发送方传入数据';
    case 'saving_files': return '正在保存文件夹';
    case 'verifying': return '校验并保存';
    case 'paused_network': return '连接中断';
    case 'paused_insufficient_storage': return '接收空间不足';
    case 'cleanup_pending': return '待清理';
    case 'save_failed': return '保存中断';
    case 'paused_cancelled': return '等待发送方继续';
    case 'paused': return '已暂停';
    case 'source_changed': return '源文件已改变';
    case 'corrupted_temp': return '需补传损坏的分块';
    case 'failed': return '传输失败';
    case 'cancelled': return '已取消';
    case 'rejected': return '已拒绝';
    case 'completed': return '已完成';
    default: return '等待更新';
  }
}

const ACTIVE_STATES: string[] = ['preparing', 'queued', 'connecting', 'awaiting_accept', 'awaiting_pin',
  'checking_resume', 'reconnecting', 'in_progress', 'verifying', 'saving_files', 'proposed'];

export function isActive(task: LiveTransferView): boolean {
  return ACTIVE_STATES.indexOf(task.status) >= 0;
}

// An incoming receipt can share a transfer id with a send. Only the
// matching, resumable outbound row can enable the final user action.
export function resumeRow(tasks: LiveTransferView[], id: string): LiveTransferView | undefined {
  return tasks.find((task: LiveTransferView) =>
    task.direction === 'upload' && !!id && task.transfer_id === id && task.can_resume);
}

// ArkUI ForEach retains both the row and its button callbacks for an
// unchanged key. Include the whole snapshot so changes to authorization,
// saved paths and resume counters cannot leave stale actions on screen.
export function transferRowKey(task: LiveTransferView): string {
  return JSON.stringify(task);
}

export function progress(task: LiveTransferView): number {
  if (task.status === 'completed') {
    return 100;
  }
  if (!(task.total_bytes > 0) || !Number.isFinite(task.total_bytes) || !Number.isFinite(task.committed_bytes)) {
    return 0;
  }
  return Math.max(0, Math.min(99, Math.floor(100 * task.committed_bytes / task.total_bytes)));
}

function pad(value: number): string {
  return (value < 10 ? '0' : '') + value.toString();
}

export function remaining(expires: number, now: number): string {
  const seconds = Math.max(0, expires - now);
  return pad(Math.floor(seconds / 60)) + ':' + pad(seconds % 60);
}

export function details(task: LiveTransferView): string {
  const text: string[] = [];
  if (task.peer_name) {
    text.push((task.direction === 'receive' ? '来自 ' : '发往 ') + task.peer_name);
  }
  if (task.status === 'completed') {
    text.push(byteSize(task.total_bytes));
    if (task.updated_at > 0) {
      const date = new Date(task.updated_at * 1000);
      text.push((date.getMonth() + 1).toString() + '月' + date.getDate().toString() + '日 ' +
        pad(date.getHours()) + ':' + pad(date.getMinutes()));
    }
  } else if (task.total_bytes > 0) {
    text.push(byteSize(task.committed_bytes) + ' / ' + byteSize(task.total_bytes));
  }
  if (task.total_files > 0) {
    text.push(task.status === 'completed' ? task.total_files.toString() + ' 项' :
      '已确认 ' + task.files_done.toString() + ' / ' + task.total_files.toString() + ' 项');
  }
  return text.join(' · ');
}

export function speed(task: LiveTransferView): string {
  if (task.status === 'saving_files' && task.group_files > 0) {
    return '本批写入 ' + task.group_written.toString() + ' / ' + task.group_files.toString() + ' 项';
  }
  const check = task.check;
  if (task.direction === 'receive' && (task.status === 'verifying' || task.status === 'checking_resume') &&
    check && Number.isSafeInteger(check.total) && check.total > 0 &&
    Number.isSafeInteger(check.read) && check.read >= 0 && check.read <= check.total) {
    if (check.read === check.total) {
      return task.status === 'checking_resume' ? '已读完，正在确认可复用内容' : '已读完，正在确认校验结果';
    }
    const ratio = Math.min(99, Math.floor(check.read * 100 / check.total));
    return '已读取 ' + ratio.toString() + '% · ' + byteSize(check.read) + ' / ' + byteSize(check.total);
  }
  if (task.status !== 'in_progress' || !(task.bytes_per_sec > 0) || !Number.isFinite(task.bytes_per_sec)) {
    return '';
  }
  const seconds = Math.ceil((task.total_bytes - task.committed_bytes) / task.bytes_per_sec);
  let eta = '';
  if (seconds > 0 && Number.isSafeInteger(seconds)) {
    if (seconds < 60) {
      eta = seconds.toString() + ' 秒';
    } else if (seconds < 3600) {
      eta = Math.floor(seconds / 60).toString() + ' 分 ' + pad(seconds % 60) + ' 秒';
    } else {
      eta = Math.floor(seconds / 3600).toString() + ' 小时 ' + pad(Math.floor(seconds / 60) % 60) + ' 分';
    }
  }
  return byteSize(task.bytes_per_sec) + '/s' + (eta ? ' · 约剩 ' + eta : '');
}

export function friendlyError(message: string): string {
  if (message.includes('扫码网段可能不同')) {
    return '两端网络可能不同。请在电脑点「显示热点码并自动加入」，让电脑连上手机热点';
  }
  if (message.includes('扫码多个地址均未连通')) {
    return '没有连通二维码中的地址。请确认两端在同一 Wi-Fi 或热点，重新生成二维码';
  }
  if (message.includes('扫码连接超时')) {
    return '校园网可能限制互访。请在电脑点「显示热点码并自动加入」。手机开热点后，电脑也要连上它';
  }
  if (message.includes('扫码连接被拒绝')) {
    return '电脑端口未接受连接。同网请打开电脑端重新生成普通码，异网选「显示热点码并自动加入」';
  }
  if (message.includes('扫码身份验证未通过')) {
    return '设备身份不符，请核对目标设备并重新生成二维码';
  }
  if (message.includes('扫码加密握手中断')) {
    return '加密握手中断。请保持两端应用打开，检查版本后重试';
  }
  if (message.includes('扫码无可用网络')) {
    return '连接不到对方，请确认两端连到同一 Wi-Fi 或个人热点';
  }
  if (message.includes('扫码联网权限受限')) {
    return '联网权限受限，请检查系统是否允许 ZTransfer 访问本地网络';
  }
  const space = /insufficient storage: need (\d{1,20}) bytes, available (\d{1,20}) bytes/i.exec(message);
  if (space && Number(space[1]) > Number(space[2])) {
    return '接收空间不足，还需腾出约 ' + byteSize(Number(space[1]) - Number(space[2])) + '，然后继续';
  }
  if (/交付期间出现同名文件|导出文件已被换掉/i.test(message)) {
    return '保存位置已有同名文件，请移走冲突文件后从发送端继续';
  }
  if (/未清理无法核实|临时文件已被替换/i.test(message)) {
    return '临时文件发生变化，已停止清理，请检查接收目录';
  }
  if (/insufficient storage|空间不足|os error 28/i.test(message)) {
    return '可用空间不足，清理空间后再继续';
  }
  if (/source file changed|源文件.*变化|版本.*不匹配/i.test(message)) {
    return '源文件已变化，请重新选择';
  }
  if (/文件已移动|文件授权|授权已过期|permission denied|13900012|拒绝访问/i.test(message)) {
    return '文件已移动或授权失效，请重新选择文件或接收位置';
  }
  if (/temporary file corrupted|checksum|校验失败/i.test(message)) {
    return '校验未通过，继续时会重新检查已传数据';
  }
  if (/fingerprint|证书|身份不匹配/i.test(message)) {
    return '设备身份核对失败，请重新配对';
  }
  if (/(二维码|口令|qr).*(失效|过期|expired|已被使用)|^expired$/i.test(message)) {
    return '连接口令已失效，请换一个新口令';
  }
  if (/transfer rejected|拒绝了/i.test(message)) {
    return '对方拒绝了本次请求';
  }
  if (/找不到.*设备|重新扫码|已撤销|回传连接|配对已变更/i.test(message)) {
    return '请重新连接原设备，再继续传输';
  }
  if (/connection|connect error|timed out|timeout|超时/i.test(message)) {
    return '连接中断，请确认两端在同一网络并保持应用打开';
  }
  if (/tls|authentication|identity/i.test(message)) {
    return '设备身份核对失败，请重新配对';
  }
  if (/ztransfer:\/\//i.test(message) || message.length > 400) {
    return '操作未完成，请检查文件和网络后重试';
  }
  return message.replace(/^invalid transfer state:\s*/i, '').slice(0, 120) || '操作未完成，请重试';
}
