// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

const invoke = window.__TAURI__?.core?.invoke;
const listen = window.__TAURI__?.event?.listen;

let stagedPaths = [];
let latestState = null;
let latestDirectStatus = null;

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
        : `正在通过蓝牙连接「${peer.nickname}」，送达后将同步显示 6 位配对码...`
    );
    stagedPaths = [];
    renderStaged();
    refreshState();
  } catch (err) {
    toast(`蓝牙临时组网失败：${err}`);
  }
}

async function sendToConnectedPeer(peer) {
  if (!stagedPaths.length) {
    toast('请先拖入或选择要发送的文件 / 文件夹');
    return;
  }
  try {
    const trustLongTerm = document.getElementById('chk-trust-outbound').checked;
    await invoke('send_paths_to_device', {
      host: peer.host,
      port: peer.port,
      targetNickname: peer.nickname,
      trustedFp: peer.peer_fingerprint || null,
      paths: stagedPaths,
      trustLongTerm,
    });
    toast(`已通过当前连接向「${peer.nickname}」发起加密传输`);
    stagedPaths = [];
    renderStaged();
    refreshState();
  } catch (err) {
    toast(`发送失败：${err}`);
  }
}

async function disconnectPeer(peer) {
  try {
    await invoke('disconnect_connected_peer', {
      peerFingerprint: peer.peer_fingerprint,
      transport: peer.transport,
    });
    toast(`已断开与「${peer.nickname}」的连接`);
    refreshState();
  } catch (err) {
    toast(`断开连接失败：${err}`);
  }
}

async function sendBatchLan(devs) {
  if (!stagedPaths.length) {
    toast('请先拖入或选择要发送的文件 / 文件夹');
    return;
  }
  const trustLongTerm = document.getElementById('chk-trust-outbound').checked;
  const pathsCopy = [...stagedPaths];
  let okCount = 0;
  for (const dev of devs) {
    try {
      await invoke('send_paths_to_device', {
        host: dev.host,
        port: dev.port,
        targetNickname: dev.nickname,
        trustedFp: dev.trusted_fingerprint || null,
        paths: pathsCopy,
        trustLongTerm,
      });
      okCount += 1;
    } catch (err) {
      toast(`向「${dev.nickname}」发起发送失败：${err}`);
    }
  }
  if (okCount > 0) {
    toast(`已向 ${okCount} 台局域网设备批量发起发送`);
    stagedPaths = [];
    renderStaged();
    window.ZTDeviceLists.clearSelection();
    refreshState();
  }
}

async function sendBatchBleQueue(peers) {
  if (!stagedPaths.length) {
    toast('请先拖入或选择要发送的文件 / 文件夹');
    return;
  }
  try {
    const trustLongTerm = document.getElementById('chk-trust-outbound').checked;
    const targets = peers.map((p) => ({
      ble_address: p.ble_address,
      nickname: p.nickname,
      trusted_fp: p.trusted_fingerprint || null,
    }));
    await invoke('send_paths_via_ble_queue', {
      targets,
      paths: stagedPaths,
      trustLongTerm,
    });
    toast(`已启动蓝牙队列群发，共 ${targets.length} 台设备，将按顺序逐台连接发送`);
    stagedPaths = [];
    renderStaged();
    window.ZTDeviceLists.clearSelection();
    refreshState();
  } catch (err) {
    toast(`蓝牙队列群发启动失败：${err}`);
  }
}

let lastBleErrorShown = '';

function renderDirectLinkStatus(dl) {
  latestDirectStatus = dl;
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
    `默认保存目录（永久记住）：${st.receive_dir} · 可用空间 ${fmtBytes(st.free_space_bytes)}`;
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

  // 2) Incoming 6-digit PIN entry prompts:
  //    - Incremental keyed DOM reconciliation so <input class="pin-entry"> NEVER loses focus!
  //    - Single-focus mutual exclusion: if an outbound 6-digit PIN banner is already open,
  //      show a compact one-click switch bar instead of stacking two full pairing UIs.
  const pinWrap = document.getElementById('incoming-pin-container');
  const hasOutboundPin = Boolean(st.active_outbound_pin);
  const desiredSids = new Set(st.pending_pairings.map((p) => p.session_id));

  // Remove cards whose sessions ended or mode switched (full <-> conflict switch bar)
  pinWrap.querySelectorAll('[data-sid]').forEach((el) => {
    const modeWanted = hasOutboundPin ? 'conflict' : 'entry';
    if (!desiredSids.has(el.dataset.sid) || el.dataset.mode !== modeWanted) {
      el.remove();
    }
  });

  for (const p of st.pending_pairings) {
    const modeWanted = hasOutboundPin ? 'conflict' : 'entry';
    let card = pinWrap.querySelector(`[data-sid="${CSS.escape(p.session_id)}"]`);
    if (card) {
      // Update dynamic text in place without touching the focused input element!
      const hintEl = card.querySelector('.pin-attempts-hint');
      if (hintEl) {
        hintEl.textContent = `请输入发起端显示的 6 位配对码（剩余尝试 ${p.attempts_remaining} 次）`;
      }
      continue;
    }

    card = document.createElement('div');
    card.className = 'prompt-card';
    card.dataset.sid = p.session_id;
    card.dataset.mode = modeWanted;

    if (hasOutboundPin) {
      card.innerHTML = `
        <div>
          <div><strong>${p.initiator_nickname}</strong> 也向你发起了连接请求（当前正在等待对方输入你的 6 位码）</div>
          <div class="hint">为避免同时出现两套配对界面，可一键切换为接收模式或拒绝对方</div>
        </div>
        <div class="btn-row">
          <button class="primary btn-switch-recv">取消我的发送，改为接收</button>
          <button class="danger btn-no">拒绝对方</button>
        </div>`;
      card.querySelector('.btn-switch-recv').onclick = async () => {
        await invoke('cancel_outbound_pairing');
        toast(`已取消本机发送，请向「${p.initiator_nickname}」输入 6 位配对码`);
        refreshState();
      };
      card.querySelector('.btn-no').onclick = async () => {
        await invoke('reject_pairing', { sessionId: p.session_id });
        card.remove();
        toast('已拒绝对方配对请求');
        refreshState();
      };
    } else {
      card.innerHTML = `
        <div>
          <div><strong>${p.session_id.startsWith('ble-') ? '[蓝牙临时直连] ' : ''}${p.initiator_nickname}</strong> 请求连接并发送：${p.preview.summary || '文件'}（${fmtBytes(p.preview.total_bytes)}）</div>
          <div class="hint pin-attempts-hint">请输入发起端显示的 6 位配对码（剩余尝试 ${p.attempts_remaining} 次）</div>
          <label class="trust-check" style="margin-top:6px;">
            <input type="checkbox" class="pin-trust-chk" checked />
            长期信任此设备（下次免输配对码）
          </label>
        </div>
        <div class="btn-row" style="align-items:center;">
          <input class="pin-entry" type="text" maxlength="7" placeholder="6位数字" autocomplete="off" />
          <button class="primary btn-ok">确认连接</button>
          <button class="danger btn-no">拒绝</button>
        </div>`;
      const inputEl = card.querySelector('.pin-entry');
      const submitFn = async () => {
        const pinVal = inputEl.value.trim();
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
      card.querySelector('.btn-ok').onclick = submitFn;
      inputEl.onkeydown = (ev) => {
        if (ev.key === 'Enter') submitFn();
      };
      card.querySelector('.btn-no').onclick = async () => {
        await invoke('reject_pairing', { sessionId: p.session_id });
        card.remove();
        toast('已拒绝配对请求');
        refreshState();
      };
    }
    pinWrap.appendChild(card);
  }

  // 3) Incoming transfer confirmation cards (keyed incremental update so clicks never get dropped)
  const incWrap = document.getElementById('incoming-transfer-container');
  const desiredReqs = new Set(st.pending_incoming_transfers.map((r) => r.request_id));
  incWrap.querySelectorAll('[data-reqid]').forEach((el) => {
    if (!desiredReqs.has(el.dataset.reqid)) {
      el.remove();
    }
  });
  for (const req of st.pending_incoming_transfers) {
    if (incWrap.querySelector(`[data-reqid="${CSS.escape(req.request_id)}"]`)) {
      continue;
    }
    const card = document.createElement('div');
    card.className = 'prompt-card';
    card.dataset.reqid = req.request_id;
    card.innerHTML = `
      <div>
        <div><strong>${req.peer_nickname}</strong> 准备发送：<strong>${req.relative_path}</strong>（${fmtBytes(req.size_bytes)}）</div>
        <div class="hint">默认保存至：${st.receive_dir}（同名文件自动重命名，不覆盖）</div>
      </div>
      <div class="btn-row">
        <button class="primary btn-acc">保存到默认目录</button>
        <button class="btn-save-as">另存为...</button>
        <button class="danger btn-dec">拒绝</button>
      </div>`;
    card.querySelector('.btn-acc').onclick = async () => {
      await invoke('decide_incoming_transfer', {
        requestId: req.request_id,
        accept: true,
        saveDir: null,
      });
      card.remove();
      toast(`已确认保存到默认目录：${req.relative_path}`);
      refreshState();
    };
    card.querySelector('.btn-save-as').onclick = async () => {
      try {
        const chosenDir = await invoke('pick_save_as_dir');
        if (!chosenDir) return;
        await invoke('decide_incoming_transfer', {
          requestId: req.request_id,
          accept: true,
          saveDir: chosenDir,
        });
        card.remove();
        toast(`已确认另存为至 ${chosenDir}：${req.relative_path}`);
        refreshState();
      } catch (err) {
        toast(`另存为选择失败：${err}`);
      }
    };
    card.querySelector('.btn-dec').onclick = async () => {
      await invoke('decide_incoming_transfer', {
        requestId: req.request_id,
        accept: false,
        saveDir: null,
      });
      card.remove();
      toast(`已拒绝接收 ${req.relative_path}`);
      refreshState();
    };
    incWrap.appendChild(card);
  }

  // 4) Modular 3-list view: Connected Devices / LAN Devices / BLE Devices
  window.ZTDeviceLists.renderAll(st, latestDirectStatus, {
    onSendConnected: sendToConnectedPeer,
    onDisconnectPeer: disconnectPeer,
    onSendLan: sendToDevice,
    onSendBle: sendToBlePeer,
  });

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

document.getElementById('btn-cancel-outbound-pin').onclick = async () => {
  if (!invoke) return;
  try {
    await invoke('cancel_outbound_pairing');
    toast('已取消当前发送请求');
    refreshState();
  } catch (err) {
    toast(`取消发送失败：${err}`);
  }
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

document.getElementById('btn-lan-multi').onclick = () => {
  window.ZTDeviceLists.setMultiMode('lan');
  if (latestState) renderState(latestState);
};
document.getElementById('btn-ble-multi').onclick = () => {
  window.ZTDeviceLists.setMultiMode('ble');
  if (latestState) renderState(latestState);
};
document.getElementById('btn-lan-batch-send').onclick = () => {
  sendBatchLan(window.ZTDeviceLists.getSelectedLan());
};
document.getElementById('btn-ble-batch-send').onclick = () => {
  sendBatchBleQueue(window.ZTDeviceLists.getSelectedBle());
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
