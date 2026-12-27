// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Shared by the WebView and the stand-alone Node tests.
(function (root) {
  'use strict';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'];
  const valid = x => Number.isFinite(x) && x >= 0;
  const two = value => String(value).padStart(2, '0');

  function formatBytes(bytes) {
    if (!valid(bytes)) return '—';
    let i = 0;
    while (bytes >= 1024 && i < units.length - 1) {
      bytes /= 1024;
      i++;
    }
    return (i ? bytes.toFixed(1) : String(Math.floor(bytes))) + ' ' + units[i];
  }

  function formatEta(left, speed) {
    if (!valid(left) || !valid(speed) || !left || !speed) return '';
    const seconds = Math.ceil(left / speed);
    if (!Number.isSafeInteger(seconds)) return '';
    if (seconds < 60) return '剩余 ' + seconds + ' 秒';
    const minutes = Math.floor(seconds / 60);
    if (seconds < 3600) return '剩余 ' + minutes + ' 分 ' + two(seconds % 60) + ' 秒';
    return '剩余 ' + Math.floor(minutes / 60) + ' 小时 ' + two(minutes % 60) + ' 分';
  }

  function progressPercent(committed, total, status) {
    if (!valid(committed) || !valid(total) || !total) return 0;
    return Math.min(status === 'completed' ? 100 : 99, Math.floor(100 * committed / total));
  }

  const labels = Object.freeze({
    preparing: '正在准备', queued: '排队中', connecting: '连接中', awaiting_accept: '等待对方接收',
    awaiting_pin: '等待配对', in_progress: '传输中', verifying: '正在校验并保存', checking_resume: '核对续传数据',
    reconnecting: '正在重新连接', completed: '已完成', paused: '已暂停', paused_network: '连接中断',
    waiting_data: '等待发送方传入数据', saving_files: '正在保存文件夹',
    cleanup_pending: '待清理', save_failed: '保存中断', paused_cancelled: '等待发送方继续', paused_insufficient_storage: '接收空间不足',
    source_changed: '源文件已改变', corrupted_temp: '等待修复', proposed: '等待确认',
    failed: '传输失败', cancelled: '已取消', rejected: '已拒绝'
  });
  const active = new Set(['preparing', 'queued', 'connecting', 'awaiting_accept', 'awaiting_pin',
    'in_progress', 'checking_resume', 'reconnecting', 'verifying', 'saving_files', 'proposed']);
  function describeStatus(status) {
    return typeof status === 'string' && Object.hasOwn(labels, status) ? labels[status] : '未知状态';
  }
  function isActive(task) {
    return active.has(task.status);
  }
  function shortTime(timestamp) {
    if (!valid(timestamp) || timestamp === 0) return '';
    const date = new Date(timestamp * 1000);
    if (!Number.isFinite(date.getTime())) return '';
    const day = date.toDateString() === new Date().toDateString() ? '' :
      (date.getMonth() + 1) + ' 月 ' + date.getDate() + ' 日 ';
    return day + two(date.getHours()) + ':' + two(date.getMinutes());
  }
  function timeLeft(unixSeconds, current = Date.now()) {
    if (!valid(unixSeconds) || !valid(current)) return 0;
    return Math.max(0, Math.ceil(unixSeconds - current / 1000));
  }
  function clock(seconds) {
    return two(Math.floor(seconds / 60)) + ':' + two(seconds % 60);
  }
  function baseName(path) {
    return path.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || path;
  }
  function pathKey(path) {
    return path.replaceAll('/', '\\').replace(/\\+$/, '').toLowerCase();
  }
  function mergePaths(before, after) {
    const result = [];
    const seen = new Set();
    for (const path of [...before, ...after]) {
      if (typeof path !== 'string' || !path.trim() || path.includes('\0')) continue;
      if (!/^(?:[A-Za-z]:[\\/]|[\\/]{2}[^\\/]+[\\/][^\\/]+)/.test(path)) continue;
      const key = pathKey(path);
      if (seen.has(key)) continue;
      seen.add(key);
      result.push(path);
    }
    return result;
  }
  function errorText(input) {
    const message = String(input || '').trim();
    if (/ztransfer:\/\//i.test(message)) return '请检查一次性连接口令，再重试';
    const space = /insufficient storage: need (\d{1,20}) bytes, available (\d{1,20}) bytes/i.exec(message);
    if (space && Number(space[1]) > Number(space[2])) {
      return '接收空间不足，还需腾出约 ' + formatBytes(Number(space[1]) - Number(space[2])) + '，然后继续';
    }
    const rules = [
      [/扫码网段可能不同/, '两台设备可能不在同一网络。请让电脑连上手机热点，再重新生成二维码'],
      [/扫码多个地址均未连通/, '没有连通二维码中的地址。请确认两端在同一 Wi-Fi 或热点，重新生成二维码'],
      [/扫码连接超时/, '连接超时。校园网可能限制互访。手机开热点后，电脑也要连上它，再刷新二维码'],
      [/扫码连接被拒绝/, '目标端口未接受连接。请确认两端在同一网络，打开对方的 ZTransfer 并重新生成二维码'],
      [/扫码身份验证未通过/, '设备身份不符，请核对目标设备并重新生成二维码'],
      [/扫码加密握手中断/, '加密握手中断。请保持两端应用打开，检查版本后重试'],
      [/扫码无可用网络/, '连接不到对方，请确认两端连到同一 Wi-Fi 或个人热点'],
      [/扫码联网权限受限/, '联网权限受限，请检查系统是否允许 ZTransfer 访问本地网络'],
      [/交付期间出现同名文件|导出文件已被换掉/i, '保存位置已有同名文件，请移走冲突文件后从发送端继续'],
      [/未清理无法核实|临时文件已被替换/i, '临时文件发生变化，已停止清理，请检查接收目录'],
      [/source file changed|文件.*变化|版本.*改变/i, '源文件有变化，请重新选择后发送'],
      [/transfer rejected|对方.*拒绝/i, '对方已拒绝本次请求'],
      [/insufficient storage|磁盘空间|空间不足|os error (28|112)\)/i, '接收空间不足，请清理空间后继续'],
      [/重.*扫码|已取消配对|已断开|配对已变更|回传连接/i, '请用原设备重新扫码连接，再继续传输'],
      [/文件已移动|文件授权|授权已过期/i, '文件已移动或授权失效，请重新选择文件或接收位置'],
      [/fingerprint|身份不匹配|证书/i, '身份核对失败，请确认设备并重新配对'],
      [/(二维码|口令|qr).*(失效|过期|expired|已被使用)|^expired$/i, '口令已过期，请使用新口令连接'],
      [/authentication|配对码|证书|tls\/crypto/i, '身份核对失败，请确认设备并重新配对'],
      [/permission denied|access is denied|拒绝访问|os error (5|13)\)/i, '没有读写权限，请检查文件或更换保存目录'],
      [/not found|系统找不到|no such file/i, '找不到原文件或目录，请检查它是否已被移动'],
      [/network\/transport|timed out|超时|连接中断|connection/i, '连接中断，请确认两端在同一网络并保持应用打开'],
      [/invalid path|链接或特殊文件/i, '文件名或路径不受支持，请检查特殊字符和链接'],
      [/temporary file corrupted|校验失败|checksum/i, '校验未通过，继续时会重新检查已传数据']
    ];
    for (const [pattern, label] of rules) if (pattern.test(message)) return label;
    return message.replace(/^(invalid transfer state|i\/o error):\s*/i, '').slice(0, 160) || '操作未完成，请重试';
  }

  // Association, address assignment and authentication are independent.
  // Only native pairing can promote the dialog to its completion screen.
  function describeScan(code) {
    switch (code) {
      case 'searching': return '正在查找本次热点。扫码后会自动切换 Wi-Fi，请保持这个窗口打开。';
      case 'busy': return '无线网卡正在切换，稍后自动继续查找。';
      case 'found': return '已找到本次热点，正在请求 Windows 加入。';
      case 'paused': return '已暂停查找。请确认没有进行中的传输，再继续自动加入。';
      case 'denied': return 'Windows 不允许扫描 Wi-Fi。可在「隐私和安全性 → 位置」检查授权，或手动加入下方热点。';
      case 'multiple': return '检测到多张无线网卡。请在 Windows 的 Wi-Fi 列表手动选择下方热点。';
      case 'incompatible': return '发现同名热点，但安全设置或信号来源不符合要求。请结束本次连接，重新生成热点码。';
      default: return '无法自动查找热点。请检查电脑 Wi-Fi 是否开启，也可以手动加入下方热点。';
    }
  }

  function describeJoin(join) {
    if (!join) return '';
    switch (join.association) {
      case 'missing': return '电脑没找到手机热点。请让手机保持热点开启，靠近电脑后重试。';
      case 'key_mismatch': return '临时密码不匹配。请在两端结束热点直传，重新生成热点码。';
      case 'cancelled': return '系统已取消加入。准备好后可再次连接手机热点。';
      case 'failed': return 'Windows 未能加入。请核对手机上的热点名称，必要时在系统 Wi-Fi 中手动加入。';
      case 'lost': return '已断开手机热点。请确认手机热点仍在开启，再重新连接。';
    }
    if (join.expired) {
      return '尚未配对。请核对电脑当前连接的热点，已经加入可改用普通码，尚未加入可重试。';
    }
    if (join.association === 'joined') {
      return join.hinted ? '已加入手机热点，正在等待手机认证。请保持两端应用打开。' :
        '已加入手机热点，正在等网络地址。若长时间没反应，可改用普通码。';
    }
    return join.hinted ? '检测到新的网络地址。请核对电脑连接的热点名称，等待手机认证。' :
      '已请求加入。请在电脑 Wi-Fi 列表核对“已连接”的热点名称。';
  }

  const api = Object.freeze({ describeScan, describeJoin, formatBytes, formatEta, progressPercent, describeStatus, mergePaths,
    baseName, pathKey, timeLeft, shortTime, clock, isActive, errorText });
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.ZtFormat = api;
})(globalThis);
