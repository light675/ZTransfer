// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Load the application's JS-compatible ArkTS logic. Replace the SDK, file
// system and native command endpoints. No files or QR credentials are used.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import { runInNewContext } from 'node:vm';

const source = await readFile(new URL('../entry/src/main/ets/model/AppClient.ets', import.meta.url), 'utf8');
const js = stripTypeScriptTypes(source.replace(/^import [^;]+;$/gm, '').replace(/^export /gm, ''));
const code = 'ztransfer://qr/v1?fixture';
const files = [{uri:'sample',fileName:'sample'}];

function fixture(failure) {
  const events = [];
  const native = {
    async pairAndSend(value, paths, remember) {
      events.push('pair');
      assert.equal(value,code);
      assert.equal(remember,true);
      assert.equal(paths.length,0);
      if (failure === 'connect') throw new Error('扫码连接超时');
      return {host:'127.0.0.1',port:3000,peer_nickname:'pc',peer_fingerprint:'verified',trusted:false};
    },
    startSendPaths(host, port, nickname, fp, paths, remember) {
      events.push('send');
      assert.deepEqual([host,port,nickname,fp,paths[0],remember],['127.0.0.1',3000,'pc','verified','resolved',false]);
      return 'job';
    },
    async retainedSources() {return [];}
  };
  class NativeZTransferBridge { constructor(){return native;} }
  class TransferDiagnostics { connection(){return '';} }
  const client = runInNewContext(js + '\nnew AppClient({filesDir:"/private",cacheDir:"/cache"})', {
    NativeZTransferBridge, TransferDiagnostics, Error,
    releaseUnusedCopies: async()=>{},
    preparePaths: async(cache,items)=>{
      events.push('read');
      assert.equal(cache,'/cache');
      assert.equal(items,files);
      if (failure === 'read') throw new Error('读取文件失败');
      return ['resolved'];
    }
  });
  const job = {check(){ if (failure==='cancel') throw new Error('已停止准备'); }};
  const send = (selected=files)=>client.submit(selected,[],code,true,()=>events.push('clear code'),job);
  return {send,events};
}

test('连接失败不打开文件，选择保持可重试',async()=>{
  const {send,events}=fixture('connect');
  await assert.rejects(send(),/扫码连接超时/);
  await assert.rejects(send(),/扫码连接超时/);
  assert.deepEqual(events,['pair','pair']);
});
test('不带文件的配对无需解析或写入文件缓存',async()=>{
  const {send,events}=fixture();
  assert.equal((await send([])).queued,false);
  assert.deepEqual(events,['pair','clear code']);
});
test('先认证再解析授权路径，目标身份和信任使用双方协商结果',async()=>{
  const {send,events}=fixture();
  assert.equal((await send()).queued,true);
  assert.deepEqual(events,['pair','clear code','read','send']);
});
test('配对后文件读取失败仍立即清除一次性口令，不能显示已加入队列',async()=>{
  const {send,events}=fixture('read');
  await assert.rejects(send(),/读取文件失败/);
  assert.deepEqual(events,['pair','clear code','read']);
});

test('确认发送前的最后一次停止仍可拦下任务，原选择不变',async()=>{
  const {send,events}=fixture('cancel');
  await assert.rejects(send(),/已停止准备/);
  assert.deepEqual(events,['pair','clear code','read']);
  assert.equal(files[0].uri,'sample');
});
