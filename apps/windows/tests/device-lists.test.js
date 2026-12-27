// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { deviceRows } = require('../ui/device-lists.js');
const fp = 'a'.repeat(64);
const device = { host: '10.0.0.5', port: 9821, nickname: '测试设备', id: 'local' };
const live = { ...device, peer_fingerprint: fp, trusted: false };

test('空快照、损坏字段和无效端口不会显示设备', () => {
  for (const snapshot of [undefined, null, {}, { connected_peers: 'xx' },
    { nearby_devices: [null, [], {}, ...[-1, 0, '123', 65536, 7.2].map(port => ({ ...device, port }))] }]) {
    assert.deepEqual(deviceRows(snapshot), []);
  }
});

test('同一设备切换地址后只显示已验证的当前连接', () => {
  const rows = deviceRows({
    connected_peers: [live, { ...live, host: '10.0.0.7' }],
    nearby_devices: [device, { ...device, host: '192.168.1.222', trusted: true, trusted_fingerprint: fp }]
  });
  assert.equal(rows.length, 1);
  assert.deepEqual(rows[0], { key: 'peer:' + fp, nickname: '测试设备', fingerprint: fp,
    connected: true, trusted: false, host: device.host, port: device.port });
});

test('同名设备不会合并或串用已信任身份', () => {
  const rows = deviceRows({
    connected_peers: [live],
    nearby_devices: [{ ...device, host: '10.0.0.6', trusted_fingerprint: fp },
      { ...device, host: '10.0.0.7', id: 'other', trusted: true, trusted_fingerprint: 'spoof' }]
  });
  assert.equal(rows.length, 3);
  for (const row of rows.slice(1)) {
    assert.equal(row.fingerprint, null);
    assert.equal(row.connected || row.trusted, false);
  }
});

test('历史信任不代表当前在线，标识和端口均需有效', () => {
  const snapshot = Object.freeze({
    connected_peers: [Object.freeze({ ...live, peer_fingerprint: 'xyz' })],
    nearby_devices: [device, { ...device, id: 'known', nickname: '  ', port: 1,
        trusted_fingerprint: fp, trusted: true }, device]
  });
  const rows = deviceRows(snapshot);
  assert.equal(rows.length, 2);
  assert.equal(rows[0].trusted, true);
  assert.equal(rows[0].nickname, '未命名设备');
  assert.equal(rows[0].connected, false);
  assert.equal(rows[1].trusted, false);
  assert.deepEqual(rows, deviceRows(snapshot));
});
test('无监听端口时仅已验证且回传可用的设备可以发送', () => {
  const peer = { ...live, reverse: true, port: 0, return_channels: 2 };
  const [connected] = deviceRows({ connected_peers: [peer], nearby_devices: [peer] });
  assert.equal(connected.fingerprint, fp);
  assert.equal(connected.dual, true);
  for (const damaged of [{ reverse: false }, { peer_fingerprint: '' }, { return_channels: 0 },
    { return_channels: '1' }, { host: '' }, { port: -1 }]) {
    assert.deepEqual(deviceRows({ connected_peers: [{ ...peer, ...damaged }], nearby_devices: [peer] }), []);
  }
  const [fallback] = deviceRows({ connected_peers: [{ ...peer, return_channels: 1 }] });
  assert.equal(fallback.connected, true);
  assert.equal(!!fallback.dual, false);
});
