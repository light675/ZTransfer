// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

const invoke = window.__TAURI__?.core?.invoke;

function fmtBytes(n) {
  if (!Number.isFinite(n)) return '-';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let idx = 0;
  let val = n;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 2)} ${units[idx]}`;
}

function setLog(msg) {
  document.getElementById('log-line').textContent = msg;
}

async function refreshIdentity() {
  if (!invoke) {
    setLog('浏览器预览模式（未连接 Tauri 运行时）');
    return;
  }
  const info = await invoke('get_identity_info');
  document.getElementById('fingerprint').textContent = info.fingerprint;
  document.getElementById('recv-dir-input').value = info.receive_dir;
  document.getElementById('free-space').textContent = fmtBytes(info.free_space_bytes);
  const pill = document.getElementById('listener-pill');
  if (info.listening_addr) {
    document.getElementById('listen-addr').textContent = info.listening_addr;
    pill.textContent = `mTLS 监听中 · ${info.listening_addr}`;
    pill.classList.add('active');
  }
}

async function refreshPendingAndTransfers() {
  if (!invoke) return;
  const pending = await invoke('list_pending_requests');
  const pendingEl = document.getElementById('pending-list');
  if (!pending.length) {
    pendingEl.className = 'list-empty';
    pendingEl.textContent = '暂无待确认请求';
  } else {
    pendingEl.className = '';
    pendingEl.innerHTML = '';
    for (const req of pending) {
      const card = document.createElement('div');
      card.className = 'item-card';
      card.innerHTML = `
        <div><strong>${req.relative_path}</strong> (${fmtBytes(req.size_bytes)})</div>
        <div class="hint">来源指纹：${req.peer_fingerprint.slice(0, 16)}...</div>
        <div class="row">
          <button class="primary" data-accept="1">确认接收</button>
          <button class="danger" data-accept="0">拒绝</button>
        </div>`;
      card.querySelector('[data-accept="1"]').onclick = async () => {
        await invoke('decide_incoming_request', { requestId: req.request_id, accept: true });
        setLog(`已同意接收 ${req.relative_path}`);
        refreshPendingAndTransfers();
      };
      card.querySelector('[data-accept="0"]').onclick = async () => {
        await invoke('decide_incoming_request', { requestId: req.request_id, accept: false });
        setLog(`已拒绝接收 ${req.relative_path}`);
        refreshPendingAndTransfers();
      };
      pendingEl.appendChild(card);
    }
  }

  const transfers = await invoke('list_transfers');
  const listEl = document.getElementById('transfers-list');
  if (!transfers.length) {
    listEl.className = 'list-empty';
    listEl.textContent = '暂无传输任务';
  } else {
    listEl.className = '';
    listEl.innerHTML = '';
    for (const tx of transfers) {
      const pct = tx.size_bytes > 0 ? Math.min(100, (tx.committed_bytes / tx.size_bytes) * 100) : 100;
      const card = document.createElement('div');
      card.className = 'item-card';
      card.innerHTML = `
        <div class="kv"><strong>${tx.relative_path}</strong><span>${tx.status}</span></div>
        <div class="progress-track"><div class="progress-fill" style="width:${pct.toFixed(1)}%"></div></div>
        <div class="hint">${fmtBytes(tx.committed_bytes)} / ${fmtBytes(tx.size_bytes)} (${pct.toFixed(1)}%)</div>`;
      listEl.appendChild(card);
    }
  }
}

document.getElementById('btn-start-listener').onclick = async () => {
  const bindAddr = document.getElementById('bind-input').value.trim();
  try {
    const bound = await invoke('start_listener', { bindAddr });
    setLog(`mTLS 监听已启动：${bound}`);
    refreshIdentity();
  } catch (err) {
    setLog(`启动监听失败：${err}`);
  }
};

document.getElementById('btn-gen-qr').onclick = async () => {
  const [host, portStr] = document.getElementById('bind-input').value.trim().split(':');
  try {
    const out = await invoke('generate_pairing_qr', {
      listenHost: host || '192.168.137.1',
      listenPort: Number(portStr || 47443),
      ttlSecs: 180,
    });
    const box = document.getElementById('qr-output');
    box.classList.remove('hidden');
    box.textContent = `Session: ${out.session_id}\nNonce: ${out.pairing_nonce}\nURI: ${out.qr_uri}`;
    setLog('已生成一次性配对码（请勿泄露或写入日志）');
  } catch (err) {
    setLog(`生成配对码失败：${err}`);
  }
};

document.getElementById('btn-plan-net').onclick = async () => {
  try {
    const decision = await invoke('plan_network_link', {
      cap: {
        lan_reachable: false,
        wifi_direct_legacy_supported: true,
        existing_mobile_hotspot_active: false,
        user_confirmed_network_switch: false,
      },
    });
    setLog(`网络策略：${decision.mode} · ${decision.guidance}`);
  } catch (err) {
    setLog(`网络策略规划失败：${err}`);
  }
};

document.getElementById('btn-pair').onclick = async () => {
  try {
    await invoke('confirm_pair_peer', {
      peerFingerprint: document.getElementById('peer-fp').value.trim(),
      peerName: 'HarmonyOS Phone',
      sessionId: document.getElementById('peer-session').value.trim(),
      pairingNonce: document.getElementById('peer-nonce').value.trim(),
    });
    setLog('已绑定对端设备指纹');
  } catch (err) {
    setLog(`配对绑定失败：${err}`);
  }
};

document.getElementById('btn-save-dir').onclick = async () => {
  try {
    const free = await invoke('set_receive_dir', {
      path: document.getElementById('recv-dir-input').value.trim(),
    });
    document.getElementById('free-space').textContent = fmtBytes(free);
    setLog('已更新接收目录');
  } catch (err) {
    setLog(`更新目录失败：${err}`);
  }
};

document.getElementById('btn-offer').onclick = async () => {
  try {
    const tid = await invoke('offer_file_for_pull', {
      peerFingerprint: document.getElementById('offer-peer-fp').value.trim(),
      sourcePath: document.getElementById('offer-src-path').value.trim(),
      relativePath: document.getElementById('offer-rel-path').value.trim(),
    });
    document.getElementById('offer-result').textContent = `已发布拉取任务 ID：${tid}`;
    setLog(`已发布拉取任务：${tid}`);
  } catch (err) {
    setLog(`发布失败：${err}`);
  }
};

document.getElementById('btn-refresh').onclick = () => {
  refreshIdentity();
  refreshPendingAndTransfers();
};

document.getElementById('btn-close-ap').onclick = async () => {
  const released = await invoke('close_temporary_network');
  setLog(released ? '已释放本应用创建的临时 Wi-Fi Direct 网络' : '当前无本应用创建的临时网络');
};

refreshIdentity();
setInterval(refreshPendingAndTransfers, 2000);
