// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Use the actual bridge with only the two SDK APIs replaced. The old
// dispatcher rejects get_home_state, but can still return a full snapshot.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import { runInNewContext } from 'node:vm';

const file = new URL('../entry/src/main/ets/network/NativeBridge.ets', import.meta.url);
const source = (await readFile(file, 'utf8'))
  .replace(/^import .*;$/gm, '').replace(/^@Concurrent$/gm, '').replace(/^export /gm, '');
const js = stripTypeScriptTypes(source);
const missing = 'unknown native command: get_home_state';
function fixture(failure = '') {
  const calls = [];
  const ztransferNative = {
    invoke(command, payload) {
      calls.push(command);
      assert.equal(payload, '{}');
      if (command === 'get_home_state' && failure) {
        return JSON.stringify({ ok: false, error: failure });
      }
      return JSON.stringify({ ok: true, data: { nickname: command } });
    }
  };
  const taskpool = { execute: async (fn, ...args) => fn(...args) };
  const hilog = { info() {}, warn() {}, error() {} };
  const api = runInNewContext(js + '\nnew NativeZTransferBridge()', { ztransferNative, taskpool, hilog });
  return { api, calls };
}

test('旧核心只探测一次精简查询，随后直接读取完整状态', async () => {
  const { api, calls } = fixture(missing);
  assert.equal((await api.snapshot(true)).nickname, 'get_state');
  assert.equal((await api.snapshot(true)).nickname, 'get_state');
  assert.equal((await api.snapshot(false)).nickname, 'get_state');
  assert.deepEqual(calls, ['get_home_state', 'get_state', 'get_state', 'get_state']);
});

test('新核心使用首页精简查询并保留完整历史', async () => {
  const { api, calls } = fixture();
  for (const compact of [true, false, true]) await api.snapshot(compact);
  assert.deepEqual(calls, ['get_home_state', 'get_state', 'get_home_state']);
});

test('真实故障保持可见，不重复调用其他命令', async () => {
  const { api, calls } = fixture('ZTransfer engine not initialized');
  await assert.rejects(api.snapshot(true), /not initialized/);
  assert.deepEqual(calls, ['get_home_state']);
});
