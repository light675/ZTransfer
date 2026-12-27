// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { stripTypeScriptTypes } from 'node:module';
import { readFile } from 'node:fs/promises';

const file = new URL('../entry/src/main/ets/model/TransferDiagnostics.ets', import.meta.url);
const source = (await readFile(file,'utf8')).replace(/^import \{ /gm,'import type { ');
const js = stripTypeScriptTypes(source);
const { TransferDiagnostics } = await import('data:text/javascript;base64,' + Buffer.from(js).toString('base64'));
const secret = 'test-private-identifier';
const make = (status, n = 0) => ({
  transfer_id:secret, title:'sensitive.jpg', peer_name:secret, final_path:'/private/secret',
  status, updated_at:100, direction:'upload', total_bytes:2000, committed_bytes:n, resumed_bytes:25,
  total_files:20, files_done:3, bytes_per_sec:101.75, payload_bytes:100, last_error:secret
});
const frame = (...rows) => ({ transfers:rows, connected_peers:[], pending_incoming_transfers:[],
  nickname:secret, active_qr_session:secret, receive_dir:secret, nearby_devices:[] });

test('默认关闭，关闭后没有新事件，重新启用不会补记历史', () => {
  const t = new TransferDiagnostics();
  const s = frame(make('completed',2000));
  assert.deepEqual(t.sample(s,200000),[]);
  t.begin(200000);
  const rows = t.sample(s,200001);
  assert.equal(rows.length,1);
  assert.match(rows[0], /peers=0/);
  t.end();
  assert.deepEqual(t.sample(frame(make('in_progress')),201000),[]);
  assert.equal(t.connection('扫码连接超时',5),'');
  t.begin(202000);
  assert.ok(!t.sample(s,202005).join().includes('completed'));
});
test('传输阶段变化立即记录，同一阶段限制频率，历史页切换不重复记账', () => {
  const t = new TransferDiagnostics();
  t.begin(100000);
  const initial = t.sample(frame(make('in_progress',5)),100001);
  assert.ok(initial.some(x => x.includes('in_progress') && x.includes('bytes=5/2000')));
  assert.deepEqual(t.sample(frame(make('in_progress',25)),100450),[]);
  assert.match(t.sample(frame(make('in_progress',40)),101100).join(), /bytes=40\/2000/);
  const done=t.sample(frame(make('completed',2000)),101110);
  assert.ok(done.some(x=>x.includes('completed') && x.includes('files=3/20')));
  assert.deepEqual(t.sample(frame(),101200),[]);
  assert.deepEqual(t.sample(frame(make('completed',2000)),103000),[]);
});
test('日志仅输出允许的状态和计数，隐藏设备、原始错误、路径和口令', () => {
  const t = new TransferDiagnostics();
  t.begin(100000);
  const data = make(secret);
  data.direction=secret;
  data.total_bytes=secret;
  const logs=[...t.sample(frame(data),101000),
    t.connection('network/transport error: 扫码连接超时 '+secret,6012),
    t.connection('tls/crypto error: 扫码身份验证未通过 '+secret,240),
    t.connection('ztransfer://qr/v1?f=secret'+secret,20),
    t.connection('扫码网段可能不同 '+secret,6021),
    t.connection('扫码多个地址均未连通 '+secret,6047),
    t.connection('',567)];
  assert.match(logs.join(),/tcp_timeout/);
  assert.match(logs.join(),/different_subnets/);
  assert.match(logs.join(),/mixed_addresses/);
  assert.match(logs.join(),/identity/);
  assert.match(logs.join(),/ok/);
  assert.doesNotMatch(logs.join(),/private|secret|sensitive|\.jpg|ztransfer:|tls\/crypto/i);
});
