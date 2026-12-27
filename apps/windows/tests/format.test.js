// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

const { test } = require('node:test');
const assert = require('node:assert/strict');
const { formatBytes, formatEta, progressPercent, describeStatus, mergePaths } = require('../ui/format.js');

test('formatBytes 格式化常用字节大小', () => {
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(1023), '1023 B');
  assert.equal(formatBytes(1024), '1.0 KiB');
  assert.equal(formatBytes(1536), '1.5 KiB');
  assert.equal(formatBytes(2 ** 30), '1.0 GiB');
  assert.equal(formatBytes(2 ** 32), '4.0 GiB');
  assert.equal(formatBytes(2 ** 40), '1.0 TiB');
});

test('formatBytes 对负值和无效值返回占位符', () => {
  for (const value of [-1, -1024, NaN, Infinity, -Infinity, null, undefined, 'abc', '1024']) {
    assert.equal(formatBytes(value), '—', `输入 ${String(value)} 应返回占位符`);
  }
});

test('formatEta 在无需显示或速度无效时返回空字符串', () => {
  assert.equal(formatEta(0, 100), '');
  assert.equal(formatEta(0, 0), '');
  assert.equal(formatEta(100, 0), '');
  assert.equal(formatEta(100, -1), '');
  assert.equal(formatEta(100, NaN), '');
  assert.equal(formatEta(100, null), '');
  assert.equal(formatEta(100, undefined), '');
  assert.equal(formatEta(100, 'abc'), '');
});

test('formatEta 按秒、分、小时格式化并向上取整', () => {
  assert.equal(formatEta(1, 10), '剩余 1 秒');
  assert.equal(formatEta(100, 40), '剩余 3 秒');
  assert.equal(formatEta(59, 1), '剩余 59 秒');
  assert.equal(formatEta(60, 1), '剩余 1 分 00 秒');
  assert.equal(formatEta(591, 10), '剩余 1 分 00 秒');
  assert.equal(formatEta(1230, 10), '剩余 2 分 03 秒');
  assert.equal(formatEta(3599, 1), '剩余 59 分 59 秒');
  assert.equal(formatEta(3600, 1), '剩余 1 小时 00 分');
  assert.equal(formatEta(3720, 1), '剩余 1 小时 02 分');
});

test('progressPercent 返回整数进度并限制 completed 之外不超过 99', () => {
  assert.equal(progressPercent(0, 100, 'in_progress'), 0);
  assert.equal(progressPercent(25, 100, 'in_progress'), 25);
  assert.equal(progressPercent(50, 200, 'preparing'), 25);
  assert.equal(progressPercent(1, 4, 'in_progress'), 25);
  assert.equal(progressPercent(100, 100, 'in_progress'), 99);
  assert.equal(progressPercent(100, 100, 'awaiting_accept'), 99);
  assert.equal(progressPercent(100, 100, 'reconnecting'), 99);
  assert.equal(progressPercent(150, 100, 'in_progress'), 99);
  assert.equal(progressPercent(0, 100, 'completed'), 0);
  assert.equal(progressPercent(50, 100, 'completed'), 50);
  assert.equal(progressPercent(99, 100, 'completed'), 99);
  assert.equal(progressPercent(100, 100, 'completed'), 100);
  assert.equal(progressPercent(150, 100, 'completed'), 100);
  assert.ok(Number.isInteger(progressPercent(50, 100, 'in_progress')));
  assert.ok(Number.isInteger(progressPercent(100, 100, 'completed')));
});

test('progressPercent 对负数、零总量和无效输入规零', () => {
  const cases = [
    [-5, 100, 'in_progress'],
    [50, -100, 'in_progress'],
    [0, 0, 'in_progress'],
    [0, 0, 'completed'],
    [NaN, 100, 'in_progress'],
    [100, NaN, 'in_progress'],
    [undefined, 100, 'in_progress'],
    [100, undefined, 'in_progress'],
    [null, 100, 'in_progress'],
    [100, null, 'in_progress'],
    ['50', 100, 'in_progress'],
    [50, '100', 'in_progress'],
  ];

  for (const [acked, total, status] of cases) {
    const result = progressPercent(acked, total, status);
    assert.equal(result, 0, `${String(acked)}/${String(total)} (${status}) 应为 0`);
    assert.ok(Number.isInteger(result));
  }
});

test('describeStatus 将常用状态显示为中文', () => {
  const statuses = [
    'preparing',
    'awaiting_accept',
    'in_progress',
    'completed',
    'cancelled',
    'failed',
    'reconnecting',
  ];

  for (const status of statuses) {
    const label = describeStatus(status);
    assert.equal(typeof label, 'string');
    assert.ok(label.length > 0);
    assert.notEqual(label, status);
    assert.notEqual(label, '未知状态');
    assert.match(label, /[\u4e00-\u9fff]/, `${status} 应显示为中文`);
  }
});

test('describeStatus 对未知状态回退为“未知状态”', () => {
  for (const status of ['unknown', 'not-a-status', '', null, undefined]) {
    assert.equal(describeStatus(status), '未知状态');
  }
});

test('mergePaths 按大小写和斜杠归一去重并保留首个写法与顺序', () => {
  const oldPaths = [
    String.raw`C:/工作 目录/Mixed/File.TXT`,
    String.raw`D:\数据 备份\文件 01.bin`,
  ];
  const addedPaths = [
    String.raw`c:\工作 目录\mixed\file.txt`,
    String.raw`d:/数据 备份/文件 01.BIN`,
    String.raw`E:\新 目录\文件 02.bin`,
    String.raw`e:\新 目录\文件 02.BIN`,
  ];

  assert.deepEqual(mergePaths(oldPaths, addedPaths), [
    String.raw`C:/工作 目录/Mixed/File.TXT`,
    String.raw`D:\数据 备份\文件 01.bin`,
    String.raw`E:\新 目录\文件 02.bin`,
  ]);
});

test('mergePaths 不会错误合并跨目录的同名文件', () => {
  const oldPaths = [String.raw`C:\项目 A\资料\同名 文件.txt`];
  const addedPaths = [
    String.raw`D:\项目 B\资料\同名 文件.txt`,
    String.raw`C:\项目 A\子目录\同名 文件.txt`,
    String.raw`c:/项目 a/资料/同名 文件.TXT`,
  ];

  assert.deepEqual(mergePaths(oldPaths, addedPaths), [
    String.raw`C:\项目 A\资料\同名 文件.txt`,
    String.raw`D:\项目 B\资料\同名 文件.txt`,
    String.raw`C:\项目 A\子目录\同名 文件.txt`,
  ]);
});

test('mergePaths 忽略空值和无效值', () => {
  const oldPaths = [
    null,
    undefined,
    '',
    '   ',
    42,
    {},
    String.raw`C:\有效 目录\旧 文件.txt`,
  ];
  const addedPaths = [
    '',
    null,
    undefined,
    String.raw`c:/有效 目录/旧 文件.TXT`,
    String.raw`C:\有效 目录\新 文件.txt`,
  ];

  assert.deepEqual(mergePaths(oldPaths, addedPaths), [
    String.raw`C:\有效 目录\旧 文件.txt`,
    String.raw`C:\有效 目录\新 文件.txt`,
  ]);
});

test('mergePaths 不修改输入数组并返回新数组', () => {
  const oldPaths = [
    String.raw`C:\工作 目录\一.txt`,
    String.raw`C:\工作 目录\二.txt`,
  ];
  const addedPaths = [
    String.raw`c:/工作 目录/一.TXT`,
    String.raw`C:\工作 目录\三.txt`,
  ];
  const oldSnapshot = [...oldPaths];
  const addedSnapshot = [...addedPaths];

  const result = mergePaths(oldPaths, addedPaths);

  assert.deepEqual(oldPaths, oldSnapshot);
  assert.deepEqual(addedPaths, addedSnapshot);
  assert.notEqual(result, oldPaths);
  assert.notEqual(result, addedPaths);
  assert.deepEqual(result, [
    String.raw`C:\工作 目录\一.txt`,
    String.raw`C:\工作 目录\二.txt`,
    String.raw`C:\工作 目录\三.txt`,
  ]);
});

test('mergePaths 不处理相对路径', () => {
  const absolutePath = String.raw`C:\工作 目录\文件.txt`;
  const result = mergePaths(
    [
      String.raw`相对\路径\文件.txt`,
      './当前目录/文件.txt',
      absolutePath,
    ],
    [
      String.raw`相对/路径/文件.txt`,
      String.raw`..\上级目录\文件.txt`,
      String.raw`c:/工作 目录/文件.TXT`,
      String.raw`D:\另一个 目录\文件.txt`,
    ]
  );

  assert.deepEqual(result, [
    absolutePath,
    String.raw`D:\另一个 目录\文件.txt`,
  ]);
});

test('对端文本不能通过对象原型伪造状态', () => {
  for (const status of ['__proto__', 'toString', 'constructor']) {
    assert.equal(describeStatus(status), '未知状态');
  }
});
test('共享目录与大小写重复项只添加一次', () => {
  assert.deepEqual(mergePaths([],['\\\\files\\share\\a.txt','//FILES/share/A.txt']),['\\\\files\\share\\a.txt']);
});

test('空间错误说明差额，旧版无明细的错误不误报 0 字节', () => {
  const { errorText } = require('../ui/format.js');
  assert.match(errorText('insufficient storage: need 1077936128 bytes, available 357531648 bytes'), /687\.0 MiB/);
  assert.match(errorText('insufficient storage: need 8589934592 bytes, available 0 bytes'), /8\.0 GiB/);
  assert.doesNotMatch(errorText('insufficient storage: need 0 bytes, available 0 bytes'), /0 B/);
  assert.match(errorText('拒绝访问。(os error 5)'), /权限/);
  assert.match(errorText('transfer rejected: denied'), /对方/);
});

test('区分文件授权、配对失败和二维码到期，并隐藏连接口令', () => {
  const { errorText } = require('../ui/format.js');
  assert.match(errorText('文件已移动或授权已过期，请重新选择'),/选择/);
  assert.match(errorText('authentication failed or expired: fingerprint mismatch'), /身份/);
  assert.match(errorText('二维码已过期，请在电脑端刷新二维码'), /口令/);
  assert.doesNotMatch(errorText('ztransfer://qr/v1?token=EXAMPLE'), /EXAMPLE/);
});

test('扫码错误提示区分网络隔离、应用已关闭和身份不符', () => {
  const shown = require('../ui/format.js').errorText;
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

test('入网请求、新地址和系统成功通知都不能当成文件配对', () => {
  const { describeJoin } = require('../ui/format.js');
  assert.equal(describeJoin(), '');
  for (const [state, expected] of [
    [{association:'requested'}, /已请求加入/],
    [{association:'requested', hinted:true}, /新的网络地址/],
    [{association:'joined'}, /正在等网络地址/],
    [{association:'joined', hinted:true}, /等待手机认证/],
    [{association:'joined', hinted:true, expired:true}, /尚未配对/],
    [{association:'lost', hinted:true}, /已断开/],
    [{association:'key_mismatch'}, /临时密码不匹配/],
    [{association:'missing', expired:true}, /没找到/],
    [{association:'failed'}, /未能加入/],
    [{association:'cancelled'}, /系统已取消/]
  ]) {
    const label = describeJoin({...state, password:'not-for-display'});
    assert.match(label, expected);
    assert.doesNotMatch(label,/已完成|已认证|配对成功|not-for-display/);
  }
});
