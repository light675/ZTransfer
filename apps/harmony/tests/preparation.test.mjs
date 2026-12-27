// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { stripTypeScriptTypes } from 'node:module';
import { readFile } from 'node:fs/promises';

const url = new URL('../entry/src/main/ets/storage/Preparation.ets',import.meta.url);
const source = stripTypeScriptTypes(await readFile(url,'utf8'));
const { Preparation, copyBlocks, COPY_WINDOW } =
  await import('data:text/javascript;base64,' + Buffer.from(source).toString('base64'));

test('零字节、块边界和不完整读写不丢失或重复尾部',async()=>{
  for (const size of [0,13,COPY_WINDOW-1,COPY_WINDOW,COPY_WINDOW+37]) {
    const src = Buffer.alloc(size);
    for(let k=0;k<size;k++) src[k]=(k*31)%251;
    let read=0;
    let written=0;
    const dst=Buffer.alloc(size);
    const seen=[];
    const job=new Preparation((...numbers)=>seen.push(numbers));
    job.begin(2,5);
    await copyBlocks(size,job,async(buffer,n)=>{
      const count=Math.min(n,512*1024+37,size-read);
      Buffer.from(buffer).set(src.subarray(read,read+count));
      read+=count;
      return count;
    },async(buffer,n)=>{
      const count=Math.min(n,90017);
      dst.set(new Uint8Array(buffer,0,count),written);
      written+=count;
      return count;
    });
    assert.deepEqual(src,dst);
    assert.equal(written,size);
    assert.ok(seen.every(([i,n,done,expected])=>i===2 && n===5 && done<=expected));
  }
});

test('读盘期间停止后不再写入，最后一次写入时停止也不能创建发送任务',async()=>{
  for (const at of ['before','read','write']) {
    let writes=0;
    const job=new Preparation(()=>{});
    if(at==='before') job.stop();
    await assert.rejects(copyBlocks(35,job,async(_,n)=>{
      if(at==='read') job.stop();
      return n;
    },async(_,n)=>{
      writes++;
      job.stop();
      return n;
    }),/已停止准备/);
    assert.equal(writes,at==='write'?1:0);
    assert.throws(()=>job.begin(2,3),/已停止准备/);
  }
});

test('来源提前结束、长度异常和磁盘写入停滞会立即停止',async()=>{
  const job=new Preparation(()=>{});
  const ok=async(_,n)=>n;
  for (const value of [0,-2,1.5,33,NaN,Infinity]) {
    await assert.rejects(copyBlocks(32,job,async()=>value,ok),/读取/);
    await assert.rejects(copyBlocks(32,job,ok,async()=>value),/缓存/);
  }
  await assert.rejects(copyBlocks(Number.MAX_SAFE_INTEGER+1,job,ok,ok),/大小/);
});

const ioSource = (await readFile(new URL('../entry/src/main/ets/storage/IoIssue.ets',import.meta.url),'utf8'))
  .replace('import { BusinessError }','import type { BusinessError }');
const {ioIssue} = await import('data:text/javascript;base64,'+
  Buffer.from(stripTypeScriptTypes(ioSource)).toString('base64'));
test('文件系统空间、配额、只读、链接和大文件限制分别提示，避免误导清盘',()=>{
  const cases = [[13900025,/空间不足/],[13900041,/存储配额/],[13900024,/大的文件/],
    [13900027,/只读/],[13900028,/链接/],[13900033,/链接/],[13900012,/授权/]];
  for(const [code,expected] of cases) {
    const result=ioIssue({code,message:'private-path'},'读取失败');
    assert.match(result.message,expected);
    assert.doesNotMatch(result.message,/private-path/);
    if(code!==13900025) assert.doesNotMatch(result.message,/空间不足/);
  }
  assert.equal(ioIssue({code:123,message:'private-path'},'读取失败').message,'读取失败（123）');
});
