// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

'use strict';
const {test} = require('node:test');
const assert = require('node:assert/strict');
globalThis.ZtUI = require('../ui/ui');
globalThis.ZtFormat = require('../ui/format');
const {qrGrid,clean} = ZtUI;
const {filtered,actionsFor,description} = require('../ui/transfers');

test('二维码只提取正方形网格及固定黑白单元',()=>{
  const path = 'M4,4h1v1h-1zM24,24h1v1h-1z';
  const svg = '<svg viewBox="0 0 29 29"><path d="' + path + '"/></svg>';
  assert.deepEqual(qrGrid(svg),{n:29,data:path});
  for(const variant of [svg.replace('29 29','29 30'),svg.replace('29 29','30 30'),
    svg.replace('4,4','3,4'),svg.replace('24,24','25,25'),svg.replace('v1','v20'),
    svg.replace('h1','h-1'),svg.replace('M','javascript:'),{},null,'x'.repeat(400000)]) {
    assert.equal(qrGrid(variant),null);
  }
});

test('异向文本和控制符不会伪装成文件扩展名',()=>{
  assert.equal(clean('明细\u202eexe.png\u0000'),'明细�exe.png�');
  assert.equal(clean('项目_汉字_😀.pdf'),'项目_汉字_😀.pdf');
});
test('只有接收成功且有原保存路径的记录提供打开目录按钮',()=>{
  assert.deepEqual(actionsFor({status:'completed',direction:'receive',final_path:'x'}),['open']);
  assert.deepEqual(actionsFor({status:'completed',direction:'upload',final_path:'x'}),[]);
  assert.deepEqual(actionsFor({status:'in_progress',direction:'receive'}),[]);
  assert.deepEqual(actionsFor({status:'verifying',direction:'upload'}),[]);
  assert.deepEqual(actionsFor({status:'in_progress',direction:'upload'}),['pause','cancel']);
  assert.deepEqual(actionsFor({status:'paused',direction:'upload',can_resume:true}),['resume','cancel']);
});
test('按方向、活动、文件名和设备名筛选，并保留原顺序',()=>{
  const all=[{status:'completed',direction:'receive',title:'数据'},
    {status:'queued',direction:'upload',peer_name:'Mate',title:'RECORD.csv'},
    {status:'in_progress',direction:'receive',title:'其他',peer_name:'Mate'}];
  assert.deepEqual(filtered(all,'all','mate'),all.slice(1));
  assert.deepEqual(filtered(all,'upload','  Record '),[all[1]]);
  assert.deepEqual(filtered(all,'active',''),all.slice(1));
  assert.deepEqual(filtered(all,'receive','数据'),[all[0]]);
  assert.deepEqual(filtered(all,'all','nothing'),[]);
});
test('等待核对、无速率或已经完成时不冒报速度和剩余时间',()=>{
  const item = {total_bytes:1024,committed_bytes:512,status:'in_progress',bytes_per_sec:256};
  assert.ok(description(item).includes('剩余 2 秒'));
  for (const update of [{bytes_per_sec:0},{status:'verifying'},{status:'completed'}]) {
    assert.doesNotMatch(description({...item,...update}).join(' '),/剩余|\/s/);
  }
});

test('丢弃仅用于允许清理的未完成接收，不干扰发送或正在校验的任务', () => {
  const original = { can_discard:true, direction:'receive' };
  for (const status of ['paused_cancelled','waiting_data','cleanup_pending','corrupted_temp']) {
    assert.deepEqual(actionsFor({ ...original, status }), ['discard']);
    assert.deepEqual(actionsFor({ ...original, status, can_discard:false }), []);
    assert.deepEqual(actionsFor({ ...original, status, direction:'upload' }), []);
  }
  for (const status of ['in_progress','verifying','completed','rejected','cancelled','saving_files']) {
    assert.deepEqual(actionsFor({ ...original, status }), []);
  }
});

test('保存本批文件时同时显示已确认数，重试和完成时清除本批数字',()=>{
  const task={status:'saving_files',direction:'receive',files_done:500,total_files:750,
      group_written:24,group_files:250,committed_bytes:10,total_bytes:30};
  const label = description(task).join(' ');
  assert.match(label,/本批写入 24 \/ 250/);
  assert.match(label,/已确认 500 \/ 750/);
  assert.doesNotMatch(description({...task,status:'save_failed'}).join(' '),/本批/);
  assert.equal(ZtFormat.describeStatus('save_failed'),'保存中断');
  assert.match(ZtFormat.errorText('invalid path: 交付期间出现同名文件，请先移走该文件'),/同名/);
  assert.match(description({...task,status:'completed'}).join(' '),/750 项/);
});

test('接收校验与续传复查单独计量，读完、异常和切换阶段都不提前确认', () => {
  const check = {read: 256 * 1024 * 1024,total: 1024 * 1024 * 1024};
  const base = {status:'checking_resume',direction:'receive',check,committed_bytes:200,total_bytes:1000};
  const show = task => description(task).join(' ');
  for (const status of ['checking_resume','verifying']) {
    const item = {...base,status};
    assert.match(show(item), /已读取 25% · 256(\.0)? MiB \/ 1(\.0+)? GiB/);
    assert.match(show({...item,check:{...check,read:check.total}}), /已读完，正在确认/);
    for (const bad of [undefined,null,{total:0,read:0},{total:1,read:2},{total:9,read:NaN},{total:8,read:-1}]) {
      assert.doesNotMatch(show({...item,check:bad}), /已读/);
    }
  }
  for (const patch of [{direction:'upload'},{status:'in_progress'},{status:'completed'},{status:'save_failed'}]) {
    assert.doesNotMatch(show({...base,...patch}), /已读/);
  }
});

test('发送任务的临时配对结束后先重新连接，接收任务和终态不显示续传',()=>{
  const task={status:'paused',direction:'upload',can_resume:true,reconnect_to:'b'.repeat(64)};
  assert.deepEqual(actionsFor(task),['reconnect','cancel']);
  assert.deepEqual(actionsFor({...task,reconnect_to:undefined}),['resume','cancel']);
  assert.deepEqual(actionsFor({...task,direction:'receive'}),[]);
  assert.deepEqual(actionsFor({...task,can_resume:false,status:'completed'}),[]);
});
