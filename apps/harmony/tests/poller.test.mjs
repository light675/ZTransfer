// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { stripTypeScriptTypes } from 'node:module';
import { readFile } from 'node:fs/promises';
import { runInNewContext } from 'node:vm';
import { setImmediate as step } from 'node:timers/promises';

const file = new URL('../entry/src/main/ets/model/SnapshotPoller.ets', import.meta.url);
const source = stripTypeScriptTypes((await readFile(file, 'utf8'))
  .replace(/^import .*$/m,'').replace('export class', 'class'));
function fixture() {
  let id=0, running=false, now=1000;
  const requests=[], todo=new Map(), seen=[], logs=[];
  const Poller = runInNewContext(source + '\nSnapshotPoller', {
    Date: { now:()=>now }, Error,
    setTimeout: (fire, delay)=>{todo.set(++id,{fire,delay}); return id;},
    clearTimeout: key=>todo.delete(key)
  });
  const poll = new Poller(()=>new Promise((resolve,reject)=>requests.push({resolve,reject})),
    data=>seen.push(data), ()=>running, (kind,count)=>logs.push([kind,count]));
  return {poll,requests,seen,logs,todo, run:()=>{running=true;},
    fire(delay){
      assert.equal(todo.size,1);
      const [tick]=todo.values();
      todo.clear();
      assert.equal(tick.delay,delay);
      now+=delay;
      tick.fire();
    }
  };
}

test('传输和空闲采用不同频率，切换到历史时旧响应不能覆盖新范围',async()=>{
  const f=fixture();
  f.poll.refresh(); f.fire(0);
  for(let i=0;i<5;i++) f.poll.refresh();
  assert.equal(f.requests.length,1);
  assert.equal(f.todo.size,0);
  f.requests.shift().resolve('home'); await step();
  assert.deepEqual(f.seen,[]);
  f.fire(0);
  f.requests.shift().resolve('history'); await step();
  f.fire(800); f.run();
  f.requests.shift().resolve('busy'); await step();
  f.fire(360);
  f.poll.suspend();
  f.requests.shift().resolve('hidden'); await step();
  assert.deepEqual(f.seen,['history','busy']);
  assert.equal(f.todo.size,0);
});

test('前后台快速切换，旧查询失败不误报警，重新显示时宽限期重置',async()=>{
  const f=fixture();
  f.poll.refresh(); f.fire(0);
  assert(f.poll.stale(8001));
  f.poll.suspend();
  assert(!f.poll.stale(100000));
  f.poll.refresh();
  f.requests.shift().reject(new Error('background'));
  await step();
  assert.deepEqual(f.logs,[]);
  f.fire(0);
  f.requests.shift().resolve('fresh'); await step();
  assert(!f.poll.stale(8000));
  assert.deepEqual(f.seen,['fresh']);
});

test('故障退避有上限，手动刷新立即重读，日志只留分类和计数',async()=>{
  const f=fixture();
  f.poll.refresh();
  for(const [i,delay] of [0,300,600,1200,2400,3000,3000].entries()){
    f.fire(delay);
    f.requests.shift().reject(new Error('后台服务 private/file'));
    await step();
    assert.equal(f.poll.stale(1001),i>0);
  }
  f.poll.refresh();
  f.fire(0);
  f.requests.shift().resolve('ok');
  await step();
  assert.deepEqual(f.logs,[['worker',1],['recovered',7]]);
  assert.deepEqual(f.seen,['ok']);
  assert(!f.poll.stale(12200));
});

test('卡住的只读请求只允许一个替补，原请求再返回时不能覆盖新状态',async()=>{
  const f=fixture();
  f.poll.refresh(); f.fire(0);
  const first=f.requests.shift();
  f.poll.watch(8999);
  assert.equal(f.todo.size,0);
  f.poll.watch(9000);
  f.fire(0);
  const recovery=f.requests.shift();
  assert(!f.poll.blocked(8999));
  assert.deepEqual(f.logs,[['timeout',1]]);
  for (let i=0;i<30;i++) {
    f.poll.watch(18000+i*1000);
    f.poll.refresh();
  }
  assert.equal(f.todo.size,0);
  assert.equal(f.requests.length,0);
  // The first worker is late. Its result must never become visible.
  assert(f.poll.blocked(18000));
  first.resolve('old');
  await step();
  assert.deepEqual(f.seen,[]);
  assert.equal(f.todo.size,0);
  assert(!f.poll.blocked(50000));
  f.poll.watch(50000); f.fire(0);
  f.requests.shift().resolve('fresh');
  await step();
  recovery.reject(new Error('late'));
  await step();
  assert.deepEqual(f.seen,['fresh']);
  assert.deepEqual(f.logs,[['timeout',1],['timeout',2],['recovered',2]]);
  f.fire(800);
  assert.equal(f.requests.length,1);
});

test('离开页面不启动替补，重新显示可读，慢响应到达不打断当前刷新',async()=>{
  const f=fixture();
  f.poll.refresh(); f.fire(0);
  const old=f.requests.shift();
  f.poll.suspend();
  f.poll.watch(40000);
  assert.equal(f.todo.size,0);
  f.poll.refresh();
  f.poll.watch(41000); f.fire(0);
  f.requests.shift().resolve('new');
  await step();
  old.resolve('old'); await step();
  assert.deepEqual(f.seen,['new']);
  assert.deepEqual(f.logs,[['timeout',1],['recovered',1]]);
  f.fire(800); f.poll.suspend();
  f.requests.shift().resolve('cancelled'); await step();
  assert.deepEqual(f.seen,['new']);
  assert.equal(f.todo.size,0);
});
