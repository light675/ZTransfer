// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Modular 3-list device manager for Windows UI:
 * 1. Connected Devices (already paired/direct-linked; deduplicated out of discovery lists)
 * 2. LAN Devices (with exclusive LAN multi-select mode)
 * 3. BLE Discovered Devices (with exclusive BLE multi-select sequential queue mode)
 */

window.ZTDeviceLists = (function () {
  let multiMode = 'none'; // 'none' | 'lan' | 'ble'
  const selectedLan = new Map(); // key -> dev
  const selectedBle = new Map(); // key -> peer

  function lanKey(dev) {
    return `${dev.host}:${dev.port}`;
  }

  function bleKey(peer) {
    return peer.ble_address || peer.id;
  }

  function isDeviceConnected(connectedPeers, dev) {
    return connectedPeers.some((c) => {
      if (dev.trusted_fingerprint && c.peer_fingerprint === dev.trusted_fingerprint) {
        return true;
      }
      if (c.host && c.host === dev.host && c.port === dev.port) {
        return true;
      }
      if (c.transport === 'direct_wifi' && dev.host && dev.host.startsWith('192.168.49.')) {
        return true;
      }
      return false;
    });
  }

  function isBlePeerConnected(connectedPeers, peer) {
    return connectedPeers.some((c) => {
      if (peer.trusted_fingerprint && c.peer_fingerprint === peer.trusted_fingerprint) {
        return true;
      }
      if (c.ble_address && c.ble_address === peer.ble_address) {
        return true;
      }
      if (
        c.transport === 'direct_wifi' &&
        c.nickname &&
        peer.nickname &&
        (c.nickname === peer.nickname ||
          c.nickname.startsWith(peer.nickname) ||
          peer.nickname.startsWith(c.nickname))
      ) {
        return true;
      }
      return false;
    });
  }

  function setMultiMode(nextMode) {
    if (multiMode === nextMode) {
      multiMode = 'none';
    } else {
      multiMode = nextMode;
    }
    if (multiMode !== 'lan') selectedLan.clear();
    if (multiMode !== 'ble') selectedBle.clear();
    updateMultiControls();
  }

  function clearSelection() {
    selectedLan.clear();
    selectedBle.clear();
    multiMode = 'none';
    updateMultiControls();
  }

  function updateMultiControls() {
    const btnLan = document.getElementById('btn-lan-multi');
    const btnLanSend = document.getElementById('btn-lan-batch-send');
    const lanCount = document.getElementById('lan-sel-count');
    const btnBle = document.getElementById('btn-ble-multi');
    const btnBleSend = document.getElementById('btn-ble-batch-send');
    const bleCount = document.getElementById('ble-sel-count');

    if (btnLan) {
      btnLan.classList.toggle('active', multiMode === 'lan');
      btnLan.textContent = multiMode === 'lan' ? '退出多选' : '多选';
    }
    if (btnLanSend && lanCount) {
      lanCount.textContent = String(selectedLan.size);
      btnLanSend.classList.toggle('hidden', multiMode !== 'lan' || selectedLan.size === 0);
    }

    if (btnBle) {
      btnBle.classList.toggle('active', multiMode === 'ble');
      btnBle.textContent = multiMode === 'ble' ? '退出多选' : '多选';
    }
    if (btnBleSend && bleCount) {
      bleCount.textContent = String(selectedBle.size);
      btnBleSend.classList.toggle('hidden', multiMode !== 'ble' || selectedBle.size === 0);
    }
  }

  function renderAll(st, directStatus, handlers) {
    const connectedPeers = Array.isArray(directStatus?.connected_peers)
      ? directStatus.connected_peers
      : [];

    // 1) Connected Devices section
    const connSec = document.getElementById('connected-devices-section');
    const connList = document.getElementById('connected-devices-list');
    const connCount = document.getElementById('connected-count');
    if (connCount) connCount.textContent = String(connectedPeers.length);

    if (!connectedPeers.length) {
      connSec.classList.add('hidden');
      connList.innerHTML = '';
    } else {
      connSec.classList.remove('hidden');
      connList.innerHTML = '';
      for (const peer of connectedPeers) {
        const card = document.createElement('div');
        card.className = 'device-card connected-card';
        const badge =
          peer.transport === 'direct_wifi'
            ? `直连热点 ${peer.ssid || ''}`
            : '局域网已连接';
        card.innerHTML = `
          <strong>${peer.nickname}</strong>
          <span class="tag-trusted">${badge}</span>
          <div class="card-actions">
            <button class="mini-btn primary btn-conn-send">发送已选</button>
            <button class="mini-btn danger btn-conn-disc">断开</button>
          </div>`;
        card.querySelector('.btn-conn-send').onclick = () => handlers.onSendConnected(peer);
        card.querySelector('.btn-conn-disc').onclick = () => handlers.onDisconnectPeer(peer);
        connList.appendChild(card);
      }
    }

    // 2) LAN Devices (excluding connected peers)
    const lanEl = document.getElementById('devices-list');
    const filteredLan = (st.nearby_devices || []).filter(
      (dev) => !isDeviceConnected(connectedPeers, dev)
    );
    // Prune stale LAN selections
    const validLanKeys = new Set(filteredLan.map(lanKey));
    for (const k of Array.from(selectedLan.keys())) {
      if (!validLanKeys.has(k)) selectedLan.delete(k);
    }

    if (!filteredLan.length) {
      lanEl.innerHTML =
        '<div class="empty-state">暂无未连接的局域网设备（已连接设备已移至上方，或使用下方蓝牙临时组网）</div>';
    } else {
      lanEl.innerHTML = '';
      for (const dev of filteredLan) {
        const key = lanKey(dev);
        const isChecked = selectedLan.has(key);
        const btn = document.createElement('button');
        btn.className = `device-card${isChecked ? ' selected' : ''}`;
        const prefix = multiMode === 'lan' ? (isChecked ? '☑ ' : '☐ ') : '';
        btn.innerHTML = `
          <strong>${prefix}${dev.nickname}</strong>
          <span class="${dev.trusted ? 'tag-trusted' : 'tag-new'}">${dev.trusted ? '局域网 · 已信任 · 免输码' : '局域网 · 需 6 位配对码'}</span>`;
        btn.onclick = () => {
          if (multiMode === 'lan') {
            if (selectedLan.has(key)) selectedLan.delete(key);
            else selectedLan.set(key, dev);
            updateMultiControls();
            renderAll(st, directStatus, handlers);
          } else {
            handlers.onSendLan(dev);
          }
        };
        lanEl.appendChild(btn);
      }
    }

    // 3) BLE Discovered Devices (excluding connected peers)
    const bleEl = document.getElementById('ble-devices-list');
    const filteredBle = (st.ble_peers || []).filter(
      (peer) => !isBlePeerConnected(connectedPeers, peer)
    );
    const validBleKeys = new Set(filteredBle.map(bleKey));
    for (const k of Array.from(selectedBle.keys())) {
      if (!validBleKeys.has(k)) selectedBle.delete(k);
    }

    const qBar = document.getElementById('ble-queue-bar');
    if (qBar) {
      if (directStatus?.ble_queue_status) {
        qBar.textContent = directStatus.ble_queue_status;
        qBar.classList.remove('hidden');
      } else {
        qBar.classList.add('hidden');
      }
    }

    if (!filteredBle.length) {
      bleEl.innerHTML =
        '<div class="empty-state">暂未扫描到未连接的蓝牙 ZTransfer 设备（请确认双方已开启蓝牙且未设为“不可见”）</div>';
    } else {
      bleEl.innerHTML = '';
      for (const peer of filteredBle) {
        const key = bleKey(peer);
        const isChecked = selectedBle.has(key);
        const btn = document.createElement('button');
        btn.className = `device-card ble-card${isChecked ? ' selected' : ''}`;
        const prefix = multiMode === 'ble' ? (isChecked ? '☑ ' : '☐ ') : '';
        btn.innerHTML = `
          <strong>${prefix}${peer.nickname}</strong>
          <span class="${peer.trusted ? 'tag-trusted' : 'tag-ble'}">${peer.trusted ? '蓝牙直连 · 已信任' : '蓝牙直连 · 6 位码组网'}</span>`;
        btn.onclick = () => {
          if (multiMode === 'ble') {
            if (selectedBle.has(key)) selectedBle.delete(key);
            else selectedBle.set(key, peer);
            updateMultiControls();
            renderAll(st, directStatus, handlers);
          } else {
            handlers.onSendBle(peer);
          }
        };
        bleEl.appendChild(btn);
      }
    }

    updateMultiControls();
  }

  return {
    setMultiMode,
    clearSelection,
    getSelectedLan: () => Array.from(selectedLan.values()),
    getSelectedBle: () => Array.from(selectedBle.values()),
    renderAll,
  };
})();
