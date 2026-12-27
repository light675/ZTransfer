// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { stripTypeScriptTypes } from 'node:module';
import { readFile } from 'node:fs/promises';
import { setImmediate as step } from 'node:timers/promises';

const file = new URL('../entry/src/main/ets/model/TransferScreen.ets',import.meta.url);
const code = stripTypeScriptTypes((await readFile(file,'utf8')).replace('import { window }','import type { window }'));
const { TransferScreen, bindTransferWindow, transferring } =
  await import('data:text/javascript;base64,' + Buffer.from(code).toString('base64'));

test('仅限实际收发、校验和落盘，等待确认、暂停、断线和终态不占用亮屏', () => {
  for (const status of ['in_progress','verifying','checking_resume','saving_files']) assert(transferring(status));
  for (const status of ['connecting','awaiting_pin','awaiting_accept','queued','proposed','waiting_data',
    'reconnecting','paused','failed','completed','cancelled','paused_network','unknown']) assert(!transferring(status));
});

test('重复进度只申请一次，已有的亮屏状态不被覆盖', async () => {
  for (const initial of [true,false]) {
    const calls=[], seen=[];
    bindTransferWindow({getWindowProperties:()=>({isKeepScreenOn:initial}),
      setWindowKeepScreenOn:async value=>calls.push(value)});
    const lease = new TransferScreen((held, problem)=>seen.push([held,problem]));
    lease.request(false);
    for(let i=0;i<8;i++) lease.request(true);
    await step();
    lease.request(true);
    lease.request(false);
    lease.request(false);
    await step();
    assert.deepEqual(calls,initial ? [] : [true,false]);
    assert.deepEqual(seen,[[true,''],[false,'']]);
  }
});

test('切到后台时系统稍后才返回，必须只释放原来的主窗口',async()=>{
  const calls=[], seen=[];
  let grant;
  bindTransferWindow({getWindowProperties:()=>({isKeepScreenOn:false}),setWindowKeepScreenOn:on=>{
    calls.push(on);
    if (on) return new Promise(resolve=>{grant=resolve});
    return Promise.resolve();
  }});
  const lease = new TransferScreen((held,msg)=>seen.push([held,msg]));
  lease.request(true);
  lease.request(false);
  bindTransferWindow({setWindowKeepScreenOn:()=>assert.fail('不可更改新窗口')});
  grant();
  await step();
  assert.deepEqual(calls,[true,false]);
  assert.deepEqual(seen,[[false,'']]);
});

test('系统拒绝保持亮屏时提示失败，释放失败先重试',async()=>{
  const seen=[];
  bindTransferWindow(undefined);
  const lease = new TransferScreen((held,msg)=>seen.push([held,msg]));
  lease.request(true);
  await step();
  assert.match(seen[0][1],/传输会继续/);
  let attempts=0;
  bindTransferWindow({getWindowProperties:()=>({isKeepScreenOn:false}),setWindowKeepScreenOn:async on=>{
    if(!on && ++attempts===1) throw Error('window busy');
  }});
  lease.request(true);
  await step();
  lease.request(false);
  await new Promise(resolve=>setTimeout(resolve,340));
  assert.equal(attempts,2);
  assert.deepEqual(seen.at(-1),[false,'']);
});

test('系统窗口读取异常、同步拒绝或异步拒绝不能错误显示亮屏成功',async()=>{
  for (const point of ['read', 'set', 'rejected']) {
    const events=[];
    bindTransferWindow({getWindowProperties:()=>{
      if(point==='read') throw Error('no longer available');
      return {isKeepScreenOn:false};
    },setWindowKeepScreenOn:()=>{
      if(point==='set') throw Error('unavailable');
      return Promise.reject(Error('disabled'));
    }});
    const lease = new TransferScreen((held,error)=>events.push({held,error}));
    lease.request(true);
    await step();
    lease.request(false);
    await step();
    assert.equal(events.length,1);
    assert(!events[0].held);
    assert.match(events[0].error,/传输会继续/);
  }
});

test('页面已经隐藏时才收到失败，不关闭用户设置或弹过期警告',async()=>{
  let reject;
  bindTransferWindow({getWindowProperties:()=>({isKeepScreenOn:false}),
    setWindowKeepScreenOn:()=>new Promise((resolve,fail)=>{reject=fail})});
  const events=[];
  const lease = new TransferScreen((held,issue)=>events.push([held,issue]));
  lease.request(true);
  lease.request(false);
  reject(new Error('window no longer active'));
  await step();
  assert.deepEqual(events,[[false,'']]);
});
