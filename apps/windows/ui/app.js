// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

const invoke = window.__TAURI__?.core?.invoke;
const listen = window.__TAURI__?.event?.listen;

let stagedPaths = [];
let latestState = null;

function fmtBytes(n) {
  if (!Number.isFinite(n) || n < 0) return '-';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let idx = 0;
  let val = n;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 2)} ${units[idx]}`;
}

function toast(msg) {
  document.getElementById('toast-bar').textContent = msg;
}

function addStagedPaths(paths) {
  const before = stagedPaths.length;
  const set = new Set(stagedPaths);
  for (const p of paths) {
    if (p) set.add(p);
  }
  stagedPaths = Array.from(set);
  renderStaged();
  return stagedPaths.length - before;
}

function renderStaged() {
  const box = document.getElementById('staged-box');
  const list = document.getElementById('staged-list');
  document.getElementById('staged-count').textContent = String(stagedPaths.length);
  if (!stagedPaths.length) {
    box.classList.add('hidden');
    list.innerHTML = '';
    return;
  }
  box.classList.remove('hidden');
  list.innerHTML = '';
  for (const p of stagedPaths) {
    const li = document.createElement('li');
    const parts = p.split(/[\\/]/);
    li.textContent = `• ${parts[parts.length - 1] || p}`;
    li.title = p;
    list.appendChild(li);
  }
}

async function sendToDevice(dev) {
  if (!stagedPaths.length) {
    toast('请先拖入或选择要发送的文件 / 文件夹');
    return;
  }
  try {
    const trustLongTerm = document.getElementById('chk-trust-outbound').checked;
    await invoke('send_paths_to_device', {
      host: dev.host,
      port: dev.port,
      targetNickname: dev.nickname,
      trustedFp: dev.trusted_fingerprint || null,
      paths: stagedPaths,
      trustLongTerm,
    });
    toast(dev.trusted ? `已向已信任设备「${dev.nickname}」发起加密传输` : `已向「${dev.nickname}」发起连接，请在对方输入 6 位配对码`);
    stagedPaths = [];
    renderStaged();
    refreshState();
  } catch (err) {
    toast(`发起发送失败：${err}`);
  }
}

async function sendToBlePeer(peer) {
  if (!stagedPaths.length) {
    toast('请先拖入或选择要发送的文件 / 文件夹');
    return;
  }
  try {
    const trustLongTerm = document.getElementById('chk-trust-outbound').checked;
    await invoke('send_paths_via_ble', {
      bleAddress: peer.ble_address,
      targetNickname: peer.nickname,
      trustedFp: peer.trusted_fingerprint || null,
      paths: stagedPaths,
      trustLongTerm,
    });
    toast(
      peer.trusted
        ? `已通过蓝牙向已信任设备「${peer.nickname}」发起临时直连组网...`
        : `已通过蓝牙向「${peer.nickname}」发起临时组网，请在对方输入 6 位配对码`
    );
    stagedPaths = [];
    renderStaged();
    refreshState();
  } catch (err) {
    toast(`蓝牙临时组网失败：${err}`);
  }
}

let lastBleErrorShown = '';

function renderDirectLinkStatus(dl) {
  if (!dl) return;
  const banner = document.getElementById('direct-link-banner');
  const detail = document.getElementById('direct-link-detail');
  const bleHint = document.getElementById('ble-status-hint');
  if (dl.active) {
    banner.classList.remove('hidden');
    detail.textContent = dl.detail || `临时直连热点 ${dl.ssid}`;
  } else {
    banner.classList.add('hidden');
  }
  if (dl.ble_error && dl.ble_error !== lastBleErrorShown) {
    lastBleErrorShown = dl.ble_error;
    toast(dl.ble_error);
  }
  if (dl.ble_diag) {
    bleHint.textContent = dl.ble_diag;
  } else if (dl.ble_ready) {
    bleHint.textContent = '蓝牙已就绪 · 点击即组网';
  } else if (dl.ble_error) {
    bleHint.textContent = `蓝牙未就绪：${dl.ble_error}`;
  } else {
    bleHint.textContent = '蓝牙初始化中...';
  }
}

function renderState(st) {
  latestState = st;
  const nickEl = document.getElementById('nickname-input');
  if (document.activeElement !== nickEl) {
    nickEl.value = st.nickname;
  }
  document.getElementById('recv-summary').textContent =
    `保存到：${st.receive_dir} · 可用空间 ${fmtBytes(st.free_space_bytes)}`;
  if (st.discovery_warning) {
    toast(`局域网发现警告：${st.discovery_warning}`);
  }
  document.getElementById('trusted-count').textContent = String(st.trusted_peers.length);

  document.querySelectorAll('.seg-btn').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.vis === st.visibility);
  });

  // 1) Active outbound 6-digit PIN display
  const pinBanner = document.getElementById('outbound-pin-banner');
  if (st.active_outbound_pin) {
    pinBanner.classList.remove('hidden');
    document.getElementById('pin-target-name').textContent = st.active_outbound_pin.target_nickname;
    document.getElementById('big-pin-value').textContent = st.active_outbound_pin.pin_display;
    document.getElementById('pin-status-text').textContent = st.active_outbound_pin.status;
  } else {
    pinBanner.classList.add('hidden');
  }

  // 2) Incoming 6-digit PIN entry prompts (preserve input value while polling)
  const pinWrap = document.getElementById('incoming-pin-container');
  const existingInputs = new Map();
  pinWrap.querySelectorAll('[data-sid]').forEach((el) => {
    const inp = el.querySelector('.pin-entry');
    const chk = el.querySelector('.pin-trust-chk');
    existingInputs.set(el.dataset.sid, {
      pin: inp ? inp.value : '',
      trust: chk ? chk.checked : true,
    });
  });
  pinWrap.innerHTML = '';
  for (const p of st.pending_pairings) {
    const saved = existingInputs.get(p.session_id) || { pin: '', trust: true };
    const card = document.createElement('div');
    card.className = 'prompt-card';
    card.dataset.sid = p.session_id;
    card.innerHTML = `
      <div>
        <div><strong>${p.session_id.startsWith('ble-') ? '[蓝牙临时直连] ' : ''}${p.initiator_nickname}</strong> 请求连接并发送：${p.preview.summary || '文件'}（${fmtBytes(p.preview.total_bytes)}）</div>
        <div class="hint">请输入发起端显示的 6 位配对码（剩余尝试 ${p.attempts_remaining} 次）</div>
        <label class="trust-check" style="margin-top:6px;">
          <input type="checkbox" class="pin-trust-chk" ${saved.trust ? 'checked' : ''} />
          长期信任此设备（下次免输配对码）
        </label>
      </div>
      <div class="btn-row" style="align-items:center;">
        <input class="pin-entry" type="text" maxlength="7" placeholder="6位数字" value="${saved.pin}" />
        <button class="primary btn-ok">确认连接</button>
        <button class="danger btn-no">拒绝</button>
      </div>`;
    card.querySelector('.btn-ok').onclick = async () => {
      const pinVal = card.querySelector('.pin-entry').value.trim();
      const trustVal = card.querySelector('.pin-trust-chk').checked;
      try {
        await invoke('submit_pairing_pin', {
          sessionId: p.session_id,
          pin: pinVal,
          trustLongTerm: trustVal,
        });
        toast('已提交 6 位配对码，正在完成加密验证...');
        refreshState();
      } catch (err) {
        toast(`配对码校验失败：${err}`);
      }
    };
    card.querySelector('.btn-no').onclick = async () => {
      await invoke('reject_pairing', { sessionId: p.session_id });
      toast('已拒绝配对请求');
      refreshState();
    };
    pinWrap.appendChild(card);
  }

  // 3) Incoming transfer confirmation cards
  const incWrap = document.getElementById('incoming-transfer-container');
  incWrap.innerHTML = '';
  for (const req of st.pending_incoming_transfers) {
    const card = document.createElement('div');
    card.className = 'prompt-card';
    card.innerHTML = `
      <div>
        <div><strong>${req.peer_nickname}</strong> 准备发送：<strong>${req.relative_path}</strong>（${fmtBytes(req.size_bytes)}）</div>
        <div class="hint">将保存至：${st.receive_dir}（同名文件自动重命名，不覆盖）</div>
      </div>
      <div class="btn-row">
        <button class="primary btn-acc">接收</button>
        <button class="danger btn-dec">拒绝</button>
      </div>`;
    card.querySelector('.btn-acc').onclick = async () => {
      await invoke('decide_incoming_transfer', { requestId: req.request_id, accept: true });
      toast(`已确认接收 ${req.relative_path}`);
      refreshState();
    };
    card.querySelector('.btn-dec').onclick = async () => {
      await invoke('decide_incoming_transfer', { requestId: req.request_id, accept: false });
      toast(`已拒绝接收 ${req.relative_path}`);
      refreshState();
    };
    incWrap.appendChild(card);
  }

  // 4) Nearby devices grid (LAN)
  const devEl = document.getElementById('devices-list');
  if (!st.nearby_devices.length) {
    devEl.innerHTML = '<div class="empty-state">暂未发现局域网设备（校园网隔离时请点击下方蓝牙设备临时组网）</div>';
  } else {
    devEl.innerHTML = '';
    for (const dev of st.nearby_devices) {
      const btn = document.createElement('button');
      btn.className = 'device-card';
      btn.innerHTML = `
        <strong>${dev.nickname}</strong>
        <span class="${dev.trusted ? 'tag-trusted' : 'tag-new'}">${dev.trusted ? '局域网 · 已信任 · 免输码' : '局域网 · 需 6 位配对码'}</span>`;
      btn.onclick = () => sendToDevice(dev);
      devEl.appendChild(btn);
    }
  }

  // 4b) Nearby BLE devices grid (Router-less Direct-Link)
  const bleEl = document.getElementById('ble-devices-list');
  const bleList = Array.isArray(st.ble_peers) ? st.ble_peers : [];
  if (!bleList.length) {
    bleEl.innerHTML = '<div class="empty-state">暂未扫描到附近蓝牙 ZTransfer 设备（请确认双方已打开蓝牙且未设为“不可见”）</div>';
  } else {
    bleEl.innerHTML = '';
    for (const peer of bleList) {
      const btn = document.createElement('button');
      btn.className = 'device-card ble-card';
      btn.innerHTML = `
        <strong>${peer.nickname}</strong>
        <span class="${peer.trusted ? 'tag-trusted' : 'tag-ble'}">${peer.trusted ? '蓝牙临时直连 · 已信任' : '蓝牙临时直连 · 6 位码组网'}</span>`;
      btn.onclick = () => sendToBlePeer(peer);
      bleEl.appendChild(btn);
    }
  }

  // 5) Transfers list
  const txEl = document.getElementById('transfers-list');
  if (!st.transfers.length) {
    txEl.innerHTML = '<div class="empty-state">暂无传输任务</div>';
  } else {
    txEl.innerHTML = '';
    for (const tx of st.transfers) {
      const pct = tx.total_bytes > 0 ? Math.min(100, (tx.committed_bytes / tx.total_bytes) * 100) : (tx.status === 'completed' ? 100 : 0);
      const speedText = tx.bytes_per_sec > 0 ? ` · ${(tx.bytes_per_sec / (1024 * 1024)).toFixed(1)} MB/s` : '';
      const savedText = tx.compression_saved_bytes > 1024 ? ` · 智能压缩节省 ${fmtBytes(tx.compression_saved_bytes)}` : '';
      const card = document.createElement('div');
      card.className = 'tx-card';
      card.innerHTML = `
        <div class="panel-head">
          <strong>${tx.direction === 'upload' ? '发' : '收'} · ${tx.title}</strong>
          <span class="hint">${tx.status}${speedText}</span>
        </div>
        <div class="progress-track"><div class="progress-fill" style="width:${pct.toFixed(1)}%"></div></div>
        <div class="panel-head">
          <span class="hint">${fmtBytes(tx.committed_bytes)} / ${fmtBytes(tx.total_bytes)} (${pct.toFixed(1)}%)${savedText}</span>
          ${tx.status === 'in_progress' || tx.status === 'awaiting_pin' ? '<button class="text-btn btn-cancel">取消</button>' : ''}
        </div>
        ${tx.last_error ? `<div class="hint" style="color:#ff7b72;">${tx.last_error}</div>` : ''}`;
      const cancelBtn = card.querySelector('.btn-cancel');
      if (cancelBtn) {
        cancelBtn.onclick = () => invoke('cancel_transfer', { transferId: tx.transfer_id });
      }
      txEl.appendChild(card);
    }
  }

  renderTrustedModal(st.trusted_peers);
}

function renderTrustedModal(peers) {
  const el = document.getElementById('trusted-list');
  if (!peers.length) {
    el.innerHTML = '<div class="empty-state">暂无长期信任设备</div>';
    return;
  }
  el.innerHTML = '';
  for (const p of peers) {
    const row = document.createElement('div');
    row.className = 'trusted-item';
    row.innerHTML = `
      <div>
        <div><strong>${p.nickname}</strong></div>
        <label class="trust-check" style="margin-top:4px;">
          <input type="checkbox" class="auto-chk" ${p.auto_accept ? 'checked' : ''} />
          免确认自动保存到默认目录
        </label>
      </div>
      <button class="danger btn-revoke">取消信任</button>`;
    row.querySelector('.auto-chk').onchange = async (e) => {
      await invoke('set_peer_auto_accept', {
        fingerprint: p.fingerprint,
        autoAccept: e.target.checked,
        defaultSaveDir: null,
      });
      toast(`已${e.target.checked ? '开启' : '关闭'}「${p.nickname}」自动接收`);
      refreshState();
    };
    row.querySelector('.btn-revoke').onclick = async () => {
      await invoke('revoke_peer', { fingerprint: p.fingerprint });
      toast(`已取消信任「${p.nickname}」`);
      refreshState();
    };
    el.appendChild(row);
  }
}

async function refreshState() {
  if (!invoke) return;
  try {
    const [st, drag, directStatus] = await Promise.all([
      invoke('get_state'),
      invoke('drain_drag_state').catch(() => null),
      invoke('get_direct_link_status').catch(() => null),
    ]);
    if (drag) {
      dz.classList.toggle('drag-over', Boolean(drag.drag_hover));
      if (Array.isArray(drag.dropped_paths) && drag.dropped_paths.length) {
        const added = addStagedPaths(drag.dropped_paths);
        if (added > 0) {
          toast(`已拖入 ${added} 个项目，点击右侧设备即可发送`);
        }
      }
    }
    renderDirectLinkStatus(directStatus);
    renderState(st);
  } catch (err) {
    toast(`状态同步失败：${err}`);
  }
}

document.querySelectorAll('.seg-btn').forEach((btn) => {
  btn.onclick = async () => {
    if (!invoke) return;
    await invoke('set_visibility', { mode: btn.dataset.vis });
    toast(`可见性已切换为：${btn.textContent}`);
    refreshState();
  };
});

document.getElementById('nickname-input').onchange = async (e) => {
  if (!invoke) return;
  await invoke('set_nickname', { nickname: e.target.value.trim() });
  toast('已更新本机昵称');
};

document.getElementById('btn-pick-files').onclick = async () => {
  if (!invoke) {
    toast('桌面桥接未就绪，请通过 ZTransfer Windows 客户端打开');
    return;
  }
  try {
    const selected = await invoke('pick_files');
    if (Array.isArray(selected) && selected.length) {
      addStagedPaths(selected);
      toast(`已选择 ${selected.length} 个文件，点击右侧设备即可发送`);
    }
  } catch (err) {
    toast(`选择文件失败：${err}`);
  }
};

document.getElementById('btn-pick-folder').onclick = async () => {
  if (!invoke) {
    toast('桌面桥接未就绪，请通过 ZTransfer Windows 客户端打开');
    return;
  }
  try {
    const selected = await invoke('pick_folders');
    if (Array.isArray(selected) && selected.length) {
      addStagedPaths(selected);
      toast(`已选择 ${selected.length} 个文件夹，点击右侧设备即可发送`);
    }
  } catch (err) {
    toast(`选择文件夹失败：${err}`);
  }
};

document.getElementById('btn-choose-recv').onclick = async () => {
  if (!invoke) {
    toast('桌面桥接未就绪，请通过 ZTransfer Windows 客户端打开');
    return;
  }
  try {
    const dir = await invoke('pick_receive_dir');
    if (typeof dir === 'string' && dir.length) {
      toast(`已更新接收目录：${dir}`);
      refreshState();
    }
  } catch (err) {
    toast(`更改保存目录失败：${err}`);
  }
};

document.getElementById('btn-clear-staged').onclick = () => {
  stagedPaths = [];
  renderStaged();
};

document.getElementById('btn-trusted-modal').onclick = () => {
  document.getElementById('trusted-modal').classList.remove('hidden');
};
document.getElementById('btn-close-modal').onclick = () => {
  document.getElementById('trusted-modal').classList.add('hidden');
};

document.getElementById('btn-close-direct-link').onclick = async () => {
  if (!invoke) return;
  try {
    await invoke('close_direct_link');
    toast('已关闭临时直连网络并恢复原 Wi-Fi');
    refreshState();
  } catch (err) {
    toast(`关闭临时直连失败：${err}`);
  }
};

// Native Tauri v2 Rust-backed Drag & Drop support for files AND folders!
const dz = document.getElementById('dropzone');
if (listen) {
  listen('ztransfer-drag-hover', (event) => {
    dz.classList.toggle('drag-over', Boolean(event?.payload));
  });
  listen('ztransfer-drag-drop', (event) => {
    dz.classList.remove('drag-over');
    const paths = event?.payload;
    if (Array.isArray(paths) && paths.length) {
      addStagedPaths(paths);
      toast(`已拖入 ${paths.length} 个项目，点击右侧设备即可发送`);
    }
  });
  listen('tauri://drag-enter', () => dz.classList.add('drag-over'));
  listen('tauri://drag-leave', () => dz.classList.remove('drag-over'));
  listen('tauri://drag-drop', (event) => {
    dz.classList.remove('drag-over');
    const paths = event?.payload?.paths;
    if (Array.isArray(paths) && paths.length) {
      addStagedPaths(paths);
      toast(`已拖入 ${paths.length} 个项目，点击右侧设备即可发送`);
    }
  });
}

refreshState();
setInterval(refreshState, 600);
