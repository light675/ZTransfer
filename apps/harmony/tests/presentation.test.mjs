// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Node 22.13+. These modules are the actual app sources, not JS ports.
// No SDK mocks, UI services, live network adapters or local files are opened.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { stripTypeScriptTypes } from 'node:module';
import { readFile } from 'node:fs/promises';

async function pure(name) {
  const url = new URL('../entry/src/main/ets/' + name + '.ets', import.meta.url);
  const source = (await readFile(url, 'utf8'))
    .replace(/^import \{ ([A-Za-z, ]+) \} from '\.\.\/network\/NativeBridge';$/m, "import type { $1 } from '../network/NativeBridge';");
  const js = stripTypeScriptTypes(source);
  return import('data:text/javascript;base64,' + Buffer.from(js).toString('base64'));
}
const P = await pure('model/Presentation');
const rows = (connected_peers, nearby_devices = []) => P.deviceRows({ connected_peers, nearby_devices });
const id = 'f'.repeat(64);
const peer = { nickname: '同名', host: '192.168.1.5', port: 9123, trusted: false, peer_fingerprint: id };
const near = { nickname: '同名', host: '192.168.1.6', port: 9876, trusted: false, id: 'a' };

test('按身份与当前连接去重，不会因同名或普通广播变成受信任设备', () => {
  const got = rows([peer, { ...peer, port: 2 }], [
    { ...near, trusted: true, trusted_fingerprint: id },
    { ...near, trusted_fingerprint: id }, { ...near, host: peer.host, port: peer.port }
  ]);
  assert.equal(got.length, 2);
  assert.equal(got[0].fingerprint, id);
  assert.equal(got[0].connected, true);
  assert.equal(got[1].fingerprint, undefined);
  assert.equal(got[1].trusted, false);
});

test('回传连接支持无监听端口，失效连接、损坏的身份与地址会被排除', () => {
  const reverse = { ...peer, port: 0, reverse: true, return_channels: 2 };
  assert.equal(rows([reverse])[0].dual, true);
  for (const invalid of [{ host:'' }, { port:1.5 }, { port:65536 }, { port:-1 },
    { reverse:false }, {return_channels:0}, { peer_fingerprint:'x' }]) {
    assert.deepEqual(rows([{...reverse,...invalid}]), []);
  }
  assert.deepEqual(rows([], [{...near, port:0}, {...near, id:''}]), []);
  const [unknown] = rows([], [{...near, trusted:true, trusted_fingerprint:'x'}]);
  assert.equal(unknown.trusted, false);
});

test('大文件、空文件与合并阶段的百分比和时间', () => {
  assert.equal(P.byteSize(50 * 1024 ** 3), '50.0 GiB');
  assert.equal(P.byteSize(-5), '—');
  assert.equal(P.byteSize(NaN), '—');
  assert.equal(P.remaining(252,123), '02:09');
  assert.equal(P.remaining(1,123), '00:00');
  assert.equal(P.progress({status:'completed',total_bytes:0}), 100);
  assert.equal(P.progress({status:'in_progress',total_bytes:0}), 0);
  assert.equal(P.progress({status:'verifying',total_bytes:100,committed_bytes:100}), 99);
  assert.equal(P.progress({status:'in_progress',total_bytes:100,committed_bytes:NaN}), 0);
  assert.equal(P.taskLabel('saving_files'), '正在保存文件夹');
  assert.equal(P.taskLabel('__proto__'), '等待更新');
});

test('仅传输中显示可信速率和剩余时间', () => {
  const active = { status:'in_progress', total_bytes:63*1024, committed_bytes:1024, bytes_per_sec:1024 };
  assert.equal(P.speed(active), '1.0 KiB/s · 约剩 1 分 02 秒');
  assert.equal(P.speed({...active,bytes_per_sec:Infinity}), '');
  assert.equal(P.speed({...active,bytes_per_sec:0}), '');
  for (const status of ['checking_resume','saving_files','verifying','completed','paused_network','waiting_data']) {
    assert.equal(P.speed({...active,status}), '');
  }
});

test('错误提示区分文件授权、配对、空间和校验，不会展示口令', () => {
  assert.match(P.friendlyError('insufficient storage: need 8589934592 bytes, available 0 bytes'), /8\.0 GiB/);
  assert.match(P.friendlyError('文件已移动或授权已过期，请重新选择'), /选择/);
  assert.match(P.friendlyError('二维码已过期'), /口令/);
  assert.match(P.friendlyError('temporary file corrupted'), /校验|补传/);
  assert.match(P.friendlyError('authentication failed or expired: fingerprint mismatch'), /身份/);
  assert.doesNotMatch(P.friendlyError('ztransfer://qr/v1?token=EXAMPLE'), /EXAMPLE/);
});

test('系统选取和分享只接受带来源的文件 URI', async () => {
  const { acceptedShare } = await pure('storage/ShareGuard');
  for (const uri of ['file://docs/storage/Users/currentUser/Download/%E4%B8%AD.txt',
    'file://media/Photo/1/album/item.png', 'file://org.example.share/my%20file.png']) {
    assert.equal(acceptedShare(uri), true);
  }
  for (const uri of ['file:///root', 'file://./x', 'file://docs//proc/self/status',
    'file://docs/dev/zero', 'file://docs/dir/%2e%2e/x', 'file://docs/%00', 'file://docs/a%5Cb',
    'file://docs/bad%', 'file://org.ztransfer.harmony/data/q', 'file://org.ztransfer.harmony.lab/a',
    'file://com.light675.ztransfer/data/q', 'file://COM.light675.ZTransfer/data/entry',
    'file://docs/%2Ftmp', 'https://example.com/', '/data/other', 'file://docs/a\n', '']) {
    assert.equal(acceptedShare(uri), false, uri);
  }
});

test('文件夹交付中的临时计数独立于已确认的文件和字节', () => {
  const task = {status:'saving_files', direction:'receive', files_done:500, total_files:750,
    group_written:24, group_files:250, committed_bytes:10, total_bytes:30};
  assert.equal(P.progress(task), 33);
  assert.match(P.speed(task), /本批写入 24 \/ 250/);
  assert.match(P.details(task), /已确认 500 \/ 750/);
  assert.equal(P.speed({...task, status:'save_failed'}), '');
  assert.equal(P.taskLabel('save_failed'), '保存中断');
  assert.match(P.details({...task, status:'completed'}), /750 项/);
  assert.match(P.friendlyError('invalid path: 交付期间出现同名文件，请先移走该文件'), /同名/);
});

test('内部选择只可添加授权根下的正常子项，且不能选择整个根目录或暂存', async () => {
  const { safeName, managedRoot } = await pure('storage/ManagedPaths');
  const roots = ['/data/priv/Received', '/storage/Users/currentUser/Download/com.light675.ztransfer'];
  for (const root of roots) {
    for (const good of ['目录/附件.zip', '空文件夹', '项目 v2/test.pdf', '小数 1.0%']) {
      assert.equal(managedRoot(root + '/' + good, roots), root);
    }
    for (const suffix of ['', '/', '/.', '/..', '/../id', '/a//b', '/a/../b', '//etc', '/a\\b',
      '/.ztransfer-staging/a', '/.ZTransfer.part.a', '/a/\u0000', '-shadow/name']) {
      assert.equal(managedRoot(root + suffix, roots), '', suffix);
    }
  }
  assert.equal(managedRoot('/foo/bar', ['', 'foo', '/']), '');
  assert.equal(managedRoot('file://docs/data/priv/Received/item', roots), '');
  assert.equal(safeName('内网/照片'), false);
  assert.equal(safeName('照片 🎋.png'), true);
});

test('扫码错误提示区分网络隔离、应用已关闭和身份不符', () => {
  const shown = P.friendlyError;
  assert.match(shown('network/transport error: 扫码连接超时'), /电脑也要连/);
  assert.match(shown('network/transport error: 扫码网段可能不同'), /连上手机热点/);
  assert.match(shown('network/transport error: 扫码多个地址均未连通'), /同一 Wi-Fi/);
  assert.doesNotMatch(shown('network/transport error: 扫码连接被拒绝'), /对方已拒绝|拒收/);
  assert.match(shown('network/transport error: 扫码连接被拒绝'), /重新生成/);
  assert.match(shown('network/transport error: 扫码加密握手中断'), /加密/);
  assert.match(shown('tls/crypto error: 扫码身份验证未通过'), /身份/);
  assert.match(shown('network/transport error: 扫码无可用网络'), /Wi-Fi/);
  assert.match(shown('network/transport error: 扫码联网权限受限'), /联网权限/);
  assert.ok(!shown('network/transport error: 扫码连接超时 ztransfer://qr/v1?secret').includes('secret'));
});

test('接收校验与续传复查单独计量，读完、异常和切换阶段都不提前确认', () => {
  const check = {read: 256 * 1024 * 1024,total: 1024 * 1024 * 1024};
  const base = {status:'checking_resume',direction:'receive',check,committed_bytes:200,total_bytes:1000};
  const show = task => P.speed(task);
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
  assert.equal(P.progress(base),20);
});

test('重新连接只跟随原发送记录，等待明确继续，收件、同名和已结束的任务不参与', () => {
  const job = {direction:'upload',transfer_id:'exact',can_resume:true,title:'同名',reconnect_to:'a'.repeat(64)};
  const others = [{...job,transfer_id:'other'},{...job,direction:'receive'},{...job,can_resume:false}];
  assert.equal(P.resumeRow(others,'exact'),undefined);
  assert.equal(P.resumeRow([job],''),undefined);
  assert.equal(P.resumeRow([...others,job],'exact'),job);
  const ready = {...job,reconnect_to:undefined};
  assert.equal(P.resumeRow([ready,...others],'exact'),ready);
});

test('界面版本取自同一来源，原生组件缺失或混版只给出可操作提示，不暴露原始内容',async()=>{
  const build = await pure('model/BuildInfo');
  const config = JSON.parse(await readFile(new URL('../AppScope/app.json5',import.meta.url),'utf8'));
  const version = config.app.versionName;
  assert.equal(build.BUILD_LABEL,'ZTransfer ' + version);
  assert.equal(build.componentIssue('ZTBridge/' + version + '/v1'),'');
  assert.match(build.componentIssue(undefined),/无法确认/);
  assert.match(build.componentIssue('ZTBridge/0.0.1/v1'),/版本不一致/);
  assert.doesNotMatch(build.componentIssue('private-info'),/private-info/);
  assert.ok(build.componentIssue('other').includes(version));
});

test('任务字节数不变时保存位置、操作权限和复用统计仍触发行刷新', () => {
  const task = {direction:'receive', transfer_id:'1', total_bytes:8, committed_bytes:4,
    can_discard:false, status:'waiting_data', final_path:'first', resumed_bytes:0, compression_saved_bytes:0};
  const key = P.transferRowKey(task);
  assert.equal(key, P.transferRowKey({...task}));
  for (const field of [{direction:'upload'}, {can_discard:true}, {final_path:'second'},
    {resumed_bytes:4}, {compression_saved_bytes:3}, {check:{read:1,total:4}},
    {reconnect_to:'a'}, {last_error:'paused'}, {peer_name:'new'}]) {
    assert.notEqual(key, P.transferRowKey({...task, ...field}));
  }
});

test('同网提示与真实可见性一致，普通码失败后指向真实的跨网入口',()=>{
  assert.match(P.discoveryHint('everyone',false),/无需扫码/);
  assert.match(P.discoveryHint('trusted_only',false),/信任/);
  assert.match(P.discoveryHint('invisible',false),/隐藏/);
  assert.match(P.discoveryHint('everyone',true),/普通码/);
  for(const status of ['扫码连接超时','扫码网段可能不同','扫码连接被拒绝']) {
    assert.match(P.friendlyError(status),/显示热点码并自动加入/);
  }
});
