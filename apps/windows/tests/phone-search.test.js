// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const F = require('../ui/format.js');
const createSearch = require('../ui/phone-search.js');

test('自动连接提示说明用户下一步，不显示系统返回的网络名或凭据', () => {
  for (const [code, a, b] of [
    ['searching', /查找/, /扫码/], ['denied', /位置/, /手动/],
    ['multiple', /网卡/, /手动/], ['incompatible', /安全/, /重新/]
  ]) {
    const text = F.describeScan(code);
    assert.match(text, a);
    assert.match(text, b);
    assert.doesNotMatch(text, /[\r\n\u2028\u2029]/);
  }
  assert.doesNotMatch(F.describeScan('unknown-secret-key'), /secret/);
});

const settle = () => new Promise(done => setImmediate(done));
function harness(probe) {
  const log = { requests:[], joined:[], states:[], timers:new Map(), current:'session', valid:true };
  let last = 0;
  const search = createSearch({
    eligible: id => log.valid && id===log.current,
    probe: async id => {log.requests.push(id); return probe(id);},
    notify: state => log.states.push(state),
    join: id => log.joined.push(id),
    schedule: (work, delay) => {assert.ok(delay>=1500); log.timers.set(++last,work);return last;},
    clear: id => log.timers.delete(id)
  });
  log.tick = async () => {
    for (const [id,work] of [...log.timers]) {log.timers.delete(id);work();}
    await settle();
  };
  return {log,search};
}
test('等待扫码时单路查找，精确命中后只提交一次，成功配对由服务端判断',async()=>{
  let resolve;
  let step=0;
  const {log,search}=harness(()=>++step===1 ? new Promise(r=>resolve=r) : 'found');
  search.start('session');
  search.start('session');
  await settle();
  assert.deepEqual(log.requests,['session']);
  assert.deepEqual(log.joined,[]);
  resolve('searching'); await settle();
  assert.equal(log.timers.size,1);
  await log.tick();await log.tick();
  assert.deepEqual(log.requests,['session','session']);
  assert.deepEqual(log.joined,['session']);
  assert.equal(log.timers.size,0);
  assert.ok(!log.states.includes('paired'));
});
test('取消、过期或其他会话不能触发延迟的切网', async()=>{
  for(const cancel of ['stop','invalid','replace']) {
    let resolve;
    const {log,search}=harness(()=>new Promise(r=>resolve=r));
    search.start('session');await settle();
    if(cancel==='stop') search.stop();
    if(cancel==='invalid') log.valid=false;
    if(cancel==='replace') log.current='next';
    resolve('found');await settle();await log.tick();
    assert.deepEqual(log.joined,[]);
    assert.equal(log.timers.size,0);
  }
});
test('重开同一会话后旧回调不能提前发起连接',async()=>{
  const callbacks=[];
  const {log,search}=harness(()=>new Promise(resolve=>callbacks.push(resolve)));
  search.start('session'); await settle();
  search.stop(); search.start('session'); await settle();
  assert.equal(callbacks.length,1);
  callbacks[0]('found');await settle();
  assert.equal(callbacks.length,2);
  assert.deepEqual(log.joined,[]);
  callbacks[1]('found');await settle();
  assert.deepEqual(log.joined,['session']);
});
test('系统拒绝、网卡冲突、同名不安全网络、系统异常和未知状态全部停止', async()=>{
  for(const code of ['denied','multiple','incompatible','unavailable','unexpected','throw']) {
    const {log,search}=harness(()=>{if(code==='throw')throw new Error('private');return code;});
    search.start('session');await settle();await log.tick();
    assert.equal(log.timers.size,0);
    assert.deepEqual(log.joined,[]);
    assert.equal(log.requests.length,1);
    assert.equal(log.states.at(-1), ['throw','unexpected'].includes(code)?'unavailable':code);
  }
});
test('原 Wi-Fi 切换中可继续等待，取消后定时器要清除',async()=>{
  const {log,search}=harness(()=>'busy');
  search.start('session');await settle();
  assert.equal(log.timers.size,1);search.stop();await log.tick();
  assert.equal(log.requests.length,1);
});
test('没有有效的前台热点码时，即使调用开始也不请求系统扫描',async()=>{
  const {log,search}=harness(()=>'found');
  log.valid=false;search.start('session');await settle();
  assert.deepEqual(log.requests,[]);assert.deepEqual(log.joined,[]);
});
