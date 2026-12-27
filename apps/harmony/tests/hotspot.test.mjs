// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import { runInNewContext } from 'node:vm';

async function load(part) {
  const source=await readFile(new URL('../entry/src/main/ets/'+part+'.ets',import.meta.url),'utf8');
  return stripTypeScriptTypes(source.replace(/^import [^;]+;$/gm,'').replace(/^export /gm,''));
}
const model=await load('model/HotspotInvite');
const {decodeHotspot,linkCode,privateAddresses,selectPcAddresses,matchingPc}=runInNewContext(model+
  '\n({decodeHotspot,linkCode,privateAddresses,selectPcAddresses,matchingPc})',{Error});
const testNow=1800000000;
const ssid='DIRECT-AB-ZTransfer-9X7LMS';
const key='ABCDEF23456789UVWXYZ';
const fp='71'.repeat(32), token='83'.repeat(32);
const sample='ztransfer://hotspot/v1?h=phone&s='+ssid+'&k='+key+'&f='+fp+'&t='+token+'&p=35123&e='+(testNow+290);
const invitation=decodeHotspot(sample,testNow);

test('两种发起方向分别识别，过期、重复字段、非法网名及口令均在操作网络前拒绝',()=>{
  assert.equal(invitation.host,'phone');
  assert.equal(decodeHotspot(sample.replace('phone','pc'),testNow).host,'pc');
  assert.equal(invitation.ssid,ssid);
  assert.equal(invitation.passphrase,key);
  for(const data of [sample+'#',sample+'&p=1',sample+'%23',sample.replace('phone','cloud'),
    sample.replace(ssid,'campus'),sample.replace('ZTransfer','evil'),sample.replace(key,'A'.repeat(63)),
    sample.replace('35123','0'),sample.replace('35123','65536'),sample.replace(fp,'1'.repeat(63)),
    sample.replace(token,'Z'.repeat(64)),sample.replace('e=1800000290','e=1800000000'),
    sample.replace('e=1800000290','e=1900000000'),sample.repeat(100),sample.replace('hotspot','qr')]){
    assert.throws(()=>decodeHotspot(data,testNow),err=>!err.message.includes(key)&&!err.message.includes(token));
  }
});

test('连接码只使用加入后拿到的本地地址，保留证书与单次授权，不传递热点密码',()=>{
  const code=linkCode(invitation,['192.168.49.17']);
  assert.equal(code,'ztransfer://qr/v1?f='+fp+'&t='+token+'&p=35123&a=192.168.49.17&n=ZTransfer&e=1800000290');
  assert(!code.includes(key)&&!code.includes(ssid));
  for(const address of ['123.4.5.6','0.0.0.0','127.0.0.1','10.0.0.1&t=wrong','192.168.4.256','172.32.1.3','169.254.0.1','192.168.1.0','10.0.0.255']){
    assert.throws(()=>linkCode(invitation,[address]));
  }
  assert.throws(()=>linkCode(invitation,[]));
});

test('手机开热点时筛掉校园网旧设备、其他端口和过期发现',()=>{
  const seen=(host,port=35123,last_seen_unix=testNow)=>({host,port,last_seen_unix});
  const input=[seen('10.1.2.5'),seen('192.168.49.9',35122),seen('192.168.49.1'),
    seen('192.168.49.2',35123,testNow-5),seen('192.168.49.17'),seen('192.168.49.17')];
  assert.deepEqual(Array.from(selectPcAddresses(invitation,'192.168.49.1',['10.0.0.1'],input,testNow)),['192.168.49.17']);
  assert.equal(selectPcAddresses(invitation,'',['192.168.49.1'],input,testNow).length,0);
});
test('电脑开热点时兼容两种 IPv4 表达并限制连接范围',()=>{
  const pc=decodeHotspot(sample.replace('phone','pc'),testNow);
  assert.deepEqual(Array.from(privateAddresses(0x0189a8c0)),['192.168.137.1']);
  assert.deepEqual(Array.from(privateAddresses(0xc0a88901|0)),['192.168.137.1']);
  assert.equal(privateAddresses(0).length,0);
  const found=selectPcAddresses(pc,'192.168.137.15',
     ['192.168.137.1','192.168.137.1','10.4.1.1','8.8.8.8'],[],testNow);
  assert.deepEqual(Array.from(found),['192.168.137.1']);
});

const adapter = await load('network/HotspotRadio')+'\n'+await load('network/HotspotLink');
const sessionCode = await load('model/HotspotSession');
function hardware(overrides={},api=26) {
  const events=[];
  const clock=()=>Math.floor(Date.now()/1000);
  const ticket=(host='phone')=>({...invitation,expires:clock()+300,host});
  let active=false;
  const wifiManager = {
    P2pConnectState:{DISCONNECTED:0,CONNECTED:1},GroupOwnerBand:{GO_BAND_AUTO:0},
    WifiSecurityType:{WIFI_SEC_TYPE_PSK:2},
    isWifiActive:()=>true,isHotspotActive:()=>false,
    getP2pLinkedInfo:async()=>({connectState:active?1:0,isGroupOwner:active,groupOwnerAddr:'192.168.49.1'}),
    getCurrentGroup:async()=>({groupName:ssid,networkId:12,isP2pGo:true,passphrase:key}),
    createGroup:cfg=>{events.push('create');assert.equal(cfg.netId,-1);assert.equal(cfg.groupName,ssid);
      assert.equal(cfg.passphrase,key);active=true;},
    removeGroup:()=>{events.push('remove');active=false;},
    addCandidateConfig:async cfg=>{events.push('add');assert.equal(cfg.ssid,ssid);
      assert.equal(cfg.preSharedKey,key);assert.equal(cfg.securityType,2);return 43;},
    connectToCandidateConfigWithUserAction:async id=>events.push('confirm '+id),
    connectToCandidateConfig:id=>events.push('join '+id),
    removeCandidateConfig:async id=>events.push('release '+id),
    getLinkedInfo:async()=>({ssid}),
    getIpInfo:()=>({gateway:0x0189a8c0,serverIp:0x0189a8c0,ipAddress:0x0289a8c0}),
    ...overrides
  };
  const {link,session}=runInNewContext(model+'\n'+adapter+'\n'+sessionCode+'\n({link:new HotspotLink(),session:new HotspotSession()})',{
    Error,wifiManager,deviceInfo:{sdkApiVersion:api},canIUse:()=>true,
    setTimeout:(callback,ms)=>{if(ms>=1000)return setTimeout(callback,ms);queueMicrotask(callback);return 0;},clearTimeout
  });
  const discover=()=>[{port:35123,host:'192.168.49.12',last_seen_unix:clock()}];
  const start=(host='phone',nearby=discover,hint)=>link.prepare(ticket(host),nearby,()=>{},hint);
  return {start,events,link,wifiManager,session,ticket,discover};
}

test('发送方请求临时组，确认组主和名称，再使用刚发现的电脑',async()=>{
  const {start,events,link}=hardware();
  assert.match(await start(),/&a=192\.168\.49\.12&/);
  await assert.rejects(start(),/请先结束/);
  assert.deepEqual(events,['create']);
  assert.equal(await link.release(),true);
  assert.equal(await link.release(),true);
  assert.deepEqual(events,['create','remove']);
});

test('已有个人热点或别的直连组时，拒绝创建和关闭',async()=>{
  for (const behavior of [{isHotspotActive:()=>true},
    {getP2pLinkedInfo:async()=>({connectState:1,isGroupOwner:true})}]){
    const {start,events,link}=hardware(behavior);
    await assert.rejects(start(),/个人热点|已有/);
    await link.release();
    assert.deepEqual(events,[]);
  }
});
test('系统已切换到另一个组，不碰新网络',async()=>{
  const {start,events,link,wifiManager}=hardware();
  await start();
  wifiManager.getCurrentGroup=async()=>({groupName:ssid,networkId:33,isP2pGo:true});
  await link.release();
  assert.deepEqual(events,['create']);
});
test('接收端只加入二维码约定的临时网络，按系统版本请求确认',async()=>{
  for (const api of [12,20,26]){
    const {start,events,link}=hardware({},api);
    assert.match(await start('pc'),/&a=192\.168\.137\.1&/);
    await link.release();
    assert.deepEqual(events,['add',api>=20?'confirm 43':'join 43','release 43']);
  }
});
test('拒绝、取消、DHCP 超时不会继续配对，未清理完成可以重试',async()=>{
  const {start,events,link,wifiManager}=hardware({
    connectToCandidateConfigWithUserAction:async()=>{throw {code:2501006};},
    removeCandidateConfig:async()=>{throw {code:801};}
  });
  await assert.rejects(start('pc'),/已取消/);
  assert.equal(await link.release(),false);
  assert(link.active());
  wifiManager.removeCandidateConfig=async id=>events.push('release '+id);
  assert(await link.release());
  assert.deepEqual(events,['add','release 43']);
  const noLease=hardware({getLinkedInfo:async()=>({ssid:'campus'})});
  await assert.rejects(noLease.start('pc'),/未找到电脑/);
  await noLease.link.release();
  const waiting=hardware();
  await assert.rejects(waiting.start('phone',()=>{waiting.link.cancel();return [];}),/已取消/);
  await waiting.link.release();
  assert.deepEqual(waiting.events,['create','remove']);
});

test('隐藏设备通过一次性地址提示配对，组主地址也可以来自 getCurrentGroup',async()=>{
  const fixture=hardware();
  const get=fixture.wifiManager.getP2pLinkedInfo;
  fixture.wifiManager.getP2pLinkedInfo=async()=>({...await get(),groupOwnerAddr:'0.0.0.0'});
  fixture.wifiManager.getCurrentGroup=async()=>({groupName:ssid,networkId:12,isP2pGo:true,goIpAddress:'192.168.49.1'});
  const uri=await fixture.start('phone',()=>[],owner=>{
    assert.equal(owner,'192.168.49.1'); return '192.168.49.14';
  });
  assert.match(uri,/&a=192\.168\.49\.14&/);
  assert(await fixture.link.release());
  const stale=hardware();
  await assert.rejects(stale.start('phone',()=>[],()=>'10.0.1.3'),/未找到电脑/);
  await stale.link.release();
});
test('收到地址后再次核对临时组，不在已切换的组里发文件',async()=>{
  const fixture=hardware();
  await assert.rejects(fixture.start('phone',()=>[],()=>{
    fixture.wifiManager.getCurrentGroup=async()=>({groupName:ssid,networkId:54,isP2pGo:true});
    return '192.168.49.14';
  }),/热点已变更/);
  await fixture.link.release();
  assert.deepEqual(fixture.events,['create']);
});

test('系统申请临时配置未返回时可以取消，迟到的结果只移除自己的配置',async()=>{
  let allocated;
  const pending = hardware({addCandidateConfig:()=>new Promise(resolve=>{allocated=resolve})});
  const job = pending.start('pc');
  pending.link.cancel();
  await assert.rejects(job,/取消/);
  allocated(71);
  await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(pending.events,['release 71']);
  assert(!pending.link.active());
  const sheet = hardware({connectToCandidateConfigWithUserAction:async()=>new Promise(()=>{})});
  const waiting = sheet.start('pc');
  await new Promise(resolve=>setImmediate(resolve));
  sheet.link.cancel();
  await assert.rejects(waiting,/取消/);
  await sheet.link.release();
  assert.deepEqual(sheet.events,['add','release 43']);
});
test('系统接受关闭请求后仍报告热点在运行，保留管理入口允许重试',async()=>{
  const mock=hardware({removeGroup:()=>{}});
  await mock.start();
  assert.equal(await mock.link.release(),false);
  assert(mock.link.active());
  mock.wifiManager.getP2pLinkedInfo=async()=>({connectState:0,isGroupOwner:false});
  assert(await mock.link.release());
  assert(!mock.link.active());
});

test('改用普通码仍要绑定最初同意的电脑，拒绝重复指纹和找错设备',()=>{
  const valid=linkCode(invitation,['192.168.49.4']);
  assert(matchingPc(valid,fp));
  assert(!matchingPc(valid,'64'.repeat(32)));
  assert(!matchingPc(valid+'&f='+fp,fp));
  assert(!matchingPc(valid.replace('f=','n=f='),fp));
  assert(!matchingPc(sample,fp));
});
test('主动改扫普通码保留本次热点，原等待结束后不会再自动发文件',async()=>{
  const trigger=hardware();
  const ordinary=await trigger.start('phone',()=>{trigger.link.manual();return [];});
  assert.equal(ordinary,'');
  assert(trigger.link.active());
  assert.deepEqual(trigger.events,['create']);
  await trigger.link.release();
  assert.deepEqual(trigger.events,['create','remove']);
});

test('只回收等待中的临时连接，不误关已配对的传输，界面无口令',async()=>{
  const one=hardware();
  const log=[];
  const t=one.ticket('phone');
  const start=await one.session.begin(t,one.discover,()=>'',v=>log.push(v));
  assert(start.code);
  assert.equal(one.session.receiveOnly(),false);
  assert(one.session.accepts(start.code));
  assert(!one.session.accepts(start.code.replace(t.fingerprint,'a'.repeat(64))));
  assert(!one.session.expired(t.expires-1));
  assert(one.session.expired(t.expires));
  one.session.authenticated();
  one.session.needsCode();
  assert(!one.session.expired(t.expires+9000));
  assert(log.at(-1).ready);
  assert(await one.session.end());
  assert(!one.session.active());
  for(const field of [t.token,t.passphrase,t.fingerprint]){
    assert(!JSON.stringify(log).includes(field));
  }
  assert.deepEqual(one.events,['create','remove']);
});

test('切到手动扫码后只允许原电脑，结束连接后恢复普通扫码',async()=>{
  const fixture=hardware();
  const t=fixture.ticket('pc');
  let got;
  const result=await fixture.session.begin(t,()=>[],()=>'',v=>{
    got=v;
    if(v.canScan) fixture.session.manual();
  });
  assert.equal(result.scan,true);
  assert.equal(result.code,'');
  assert(fixture.session.receiveOnly());
  assert(!got.working && !got.closing && !got.canScan);
  assert(!fixture.session.accepts('invalid'));
  const ordinary=linkCode(t,['192.168.137.1']);
  assert(fixture.session.accepts(ordinary));
  assert(fixture.session.expired(t.expires));
  assert(await fixture.session.end());
  assert(!fixture.session.expired(t.expires));
  assert(fixture.session.accepts(ordinary.replace(t.fingerprint,'4'.repeat(64))));
  assert.deepEqual(fixture.events,['add','confirm 43','release 43']);
});

test('页面退出时取消系统确认并清理。系统清理失败后手动重试',async()=>{
  const fixture=hardware({
    connectToCandidateConfigWithUserAction:async()=>new Promise(()=>{}),
    removeCandidateConfig:async()=>{throw {code:801};}
  });
  let latest;
  const job=fixture.session.begin(fixture.ticket('pc'),()=>[],()=>'',v=>{latest=v;});
  await new Promise(resolve=>setImmediate(resolve));
  assert(latest.working);
  assert(!await fixture.session.end());
  const result=await job;
  assert.equal(result.code,'');
  assert.equal(result.error,'');
  assert(fixture.session.active());
  assert(!latest.working && !latest.closing);
  assert.match(latest.status,/重试/);
  fixture.wifiManager.removeCandidateConfig=async id=>fixture.events.push('released '+id);
  assert(await fixture.session.end());
  assert(!latest.name);
  assert.deepEqual(fixture.events,['add','released 43']);
});

test('接入失败可以手动选择，本次拒绝则直接收回临时配置',async()=>{
  for (const code of [2501000,2501006]) {
    const fixture=hardware({connectToCandidateConfigWithUserAction:async()=>{throw {code};}});
    let latest;
    const result=await fixture.session.begin(fixture.ticket('pc'),()=>[],()=>'',v=>{latest=v;});
    assert(!result.code);
    assert.equal(fixture.session.active(),code===2501000);
    if (code===2501000) assert.match(latest.status,/普通码/);
    else assert.match(result.error,/取消/);
    await fixture.session.end();
    assert.deepEqual(fixture.events,['add','release 43']);
  }
});

test('手机在请求建组后立即取消，直连组十秒后才出现也只清理原临时组',async()=>{
  for(const foreign of [false,true]){
    const vm=hardware();
    let polls=0, requested=false, removed=false;
    vm.wifiManager.createGroup=()=>{requested=true;vm.link.cancel();};
    vm.wifiManager.getP2pLinkedInfo=async()=>{
      const active=requested && ++polls>=32 && !removed;
      return {connectState:active?1:0,isGroupOwner:active};
    };
    if(foreign) vm.wifiManager.getCurrentGroup=async()=>({groupName:'DIRECT-Foreign',networkId:11,isP2pGo:true});
    vm.wifiManager.removeGroup=()=>{removed=true;};
    await assert.rejects(vm.start('phone'),/已取消/);
    assert(await vm.link.release());
    assert(polls>=32);
    assert.equal(removed,!foreign);
    assert(!vm.link.active());
  }
});

test('手机开热点后超过首个等待期仍能发现电脑，取消和普通码始终可用', async () => {
  const fixture = hardware();
  let polls = 0;
  const messages = [];
  const code = await fixture.link.prepare(fixture.ticket(), () => [],
    (stage, canScan) => { if (canScan) messages.push(stage); },
    () => ++polls === 105 ? '192.168.49.14' : '');
  assert.equal(polls, 105);
  assert.match(code, /&a=192\.168\.49\.14&/);
  assert.match(messages.at(-1), /仍在等待/);
  assert.equal(await fixture.link.release(), true);
  assert.deepEqual(fixture.events, ['create', 'remove']);

  const stopped = hardware();
  let lookups = 0;
  await assert.rejects(stopped.start('phone', () => [], () => {
    if (++lookups === 104) stopped.link.cancel();
    return '';
  }), /取消/);
  assert.equal(lookups, 104);
  assert.equal(await stopped.link.release(), true);
  assert.deepEqual(stopped.events, ['create', 'remove']);
});

test('继续等待时邀请到期，不能使用刚发现的地址', async () => {
  const fixture = hardware();
  const token = fixture.ticket();
  let polls = 0;
  await assert.rejects(fixture.link.prepare(token, () => [], () => {}, () => {
    if (++polls === 98) {
      token.expires = Math.floor(Date.now() / 1000);
      return '192.168.49.11';
    }
    return '';
  }), /已过期/);
  assert.equal(polls, 98);
  assert(await fixture.link.release());
});

test('扫码建组后提示电脑自动查找，不能要求每次再回到电脑手动操作',async()=>{
  const vm=hardware();
  const messages=[];
  const code=await vm.link.prepare(vm.ticket(),vm.discover,(stage,ready)=>{if(ready)messages.push(stage);});
  assert.match(code,/&a=192\.168\.49\.12&/);
  assert.match(messages[0],/自动/);
  assert.doesNotMatch(messages[0],/请在电脑上点/);
  assert.equal(await vm.link.release(),true);
});

test('建组被系统拒绝和参数不兼容给出明确提示，不误报已经建网',async()=>{
  for(const [code,expected] of [[201,/许可/],[401,/参数/],[2801000,/直连/],[801,/不支持/]]) {
    const vm=hardware({createGroup:()=>{throw {code};}});
    await assert.rejects(vm.start(),expected);
    assert.deepEqual(vm.events,[]);
    assert.equal(vm.link.active(),false);
  }
});
