// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Pure projection. IP/name matching can suppress duplicate display rows,
// but only an authenticated connection or a verified tag can supply identity.
(function (root) {
  'use strict';
  const fingerprint = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value) ? value : null;
  const endpoint = d => d.host + ':' + d.port;
  const usable = d => d && typeof d.host === 'string' && d.host.trim() &&
    Number.isInteger(d.port) && d.port > 0 && d.port <= 65535;
  // A dial-only endpoint may have no listener. Its authenticated return
  // stream is usable until the native snapshot removes it.
  const reachable = d => usable(d) || (d?.reverse === true && d.port === 0 &&
    typeof d.host === 'string' && d.host.trim() && (d.return_channels === 1 || d.return_channels === 2));
  const nickname = d => typeof d.nickname === 'string' && d.nickname.trim() ? d.nickname.trim() : '未命名设备';
  const list = items => Array.isArray(items) ? items : [];

  function deviceRows(snapshot = {}) {
    const known = new Set();
    const connectedAddresses = new Set();
    const connected = [];
    const nearby = [];
    for (const d of list(snapshot?.connected_peers)) {
      if (!reachable(d)) continue;
      const fp = fingerprint(d.peer_fingerprint);
      if (!fp || known.has('peer:' + fp)) continue;
      const key = 'peer:' + fp;
      known.add(key);
      connectedAddresses.add(endpoint(d));
      connected.push({ key, nickname: nickname(d), fingerprint: fp, connected: true,
        trusted: d.trusted === true, host: d.host, port: d.port,
        ...(d.reverse === true && d.return_channels === 2 ? { dual: true } : {}) });
    }
    for (const d of list(snapshot?.nearby_devices)) {
      if (!usable(d) || connectedAddresses.has(endpoint(d))) continue;
      const fp = d.trusted === true ? fingerprint(d.trusted_fingerprint) : null;
      if (!fp && (typeof d.id !== 'string' || !d.id)) continue;
      const key = fp ? 'peer:' + fp : 'near:' + d.id;
      if (known.has(key)) continue;
      known.add(key);
      nearby.push({ key, nickname: nickname(d), fingerprint: fp, connected: false,
        trusted: !!fp, host: d.host, port: d.port });
    }
    const byName = (a, b) => a.nickname.localeCompare(b.nickname, 'zh-CN') || a.key.localeCompare(b.key);
    return connected.sort(byName).concat(nearby.sort((a,b) => Number(b.trusted) - Number(a.trusted) || byName(a,b)));
  }

  const api = { deviceRows };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.ZtDevices = api;
})(globalThis);
