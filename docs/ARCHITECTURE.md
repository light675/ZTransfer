# ZTransfer 架构与修改入口

适用范围为 0.8.8 的 Windows 和鸿蒙应用。两个应用都能发起上传，接收方确认后才开始接收。常规扫码流程中，手机向电脑建立连接，电脑也能沿手机发起的连接发送。设备之间仍需要一条可以互访的 IP 通路。

## 同网发现

两端启动后按照设置的可见范围发布信标。共享核心的 `discovery/receiver.rs` 会对来自直连子网、符合可见性条件的原始信标单播回应。即使组播只有一个方向能到达，对方也有机会显示这台设备。应答带有标记，不再次触发应答，且按来源和总数限频。发现列表只给出候选设备。首次发送要完成六位码配对和文件接收确认。普通码按需生成，可在已有本地通路但发现受限时使用。

## 手机开热点时的连接状态

首页的“显示热点码并自动加入”取得本轮切网授权。`ui/phone-search.js` 串行提交查询，关窗暂停，过期或被新邀请替代的回调不能继续发起连接。`hotspot_scan.rs` 在单一无线适配器上查找本次生成的名称，匹配网络类型和加密方式，加入前再次核对。界面只收到本次查找的状态。扫描权限不足、存在多块无线网卡或加密方式不符时停止自动加入。通过“更多方式”手动生成手机热点码时，电脑仍在单独确认后才提交连接。

见 [WlanConnect](https://learn.microsoft.com/en-us/windows/win32/api/wlanapi/nf-wlanapi-wlanconnect) 和 [WlanRegisterNotification](https://learn.microsoft.com/en-us/windows/win32/api/wlanapi/nf-wlanapi-wlanregisternotification)。`hotspot_events.rs` 仅订阅自动配置事件，核对邀请对应的网卡和临时名称。以独立序号隔离过期通知，回调不读取扫描列表、配置 XML 或真实密码。回调只更新状态，不调用系统关闭接口。由所有者在完成、过期、切换普通码或关闭时释放监听。无法注册时仍可手动核对并继续。

`WifiJoin` 在用户再次同意后重新计时。保留切网前的网关排除集合以及已选择的地址，不向原校园网关发送提示。网络关联、发出地址提示和应用认证分别记录，只有身份核对通过才能完成配对。手机在原邀请有效期内轮询，有用户取消、手动扫码和硬性次数上限。

## 从点击发送到文件交付

```mermaid
flowchart TD
    W["Windows 界面"] --> T["Tauri 命令与选择授权"]
    H["鸿蒙 ArkUI"] --> A["AppClient 与 URI 暂存"]
    A --> N["NativeBridge 与 N-API"]
    T --> E["共享 Rust 引擎"]
    N --> E
    W --> HW["热点确认和 Windows 无线适配器"]
    H --> HH["热点码解析和鸿蒙无线适配器"]
    HW --> Q
    HH --> Q
    E --> Q["设备发现、扫码或配对码"]
    E --> J["发送队列与断点"]
    Q --> L["认证连接及回传通道"]
    J --> L
    L --> R["另一端的 server 与接收确认"]
    R --> F["暂存、分块同步和 SQLite 回执"]
    F --> C["整文件校验与发布"]
    F --> V["接收进度快照"]
    J --> V
```

1. Windows 的选择器和拖放记录用户授权的项目。鸿蒙的系统选择器或分享入口提供 URI，应用按授权解析并在需要时复制到受管目录。扫码发送先完成认证，避免因扫码失败做大文件暂存。
2. `engine/send.rs` 管理排队、扫描、配对、重试、暂停和恢复。已知对端按身份依次发送，最多同时运行两个作业。目录清单在阻塞线程上生成。应用任务存在 SQLite 中，进度快照只用于显示。
3. `client/folders.rs` 判断任务类型。单独的大文件直接走一次提议。文件夹和小文件走批次清单，已获批准的子文件不再逐一弹窗。只有受信设备且接收方另行打开自动接收时，常规交互模式才可以跳过接收询问。
4. `client/upload.rs` 协调提议、续传核对、发送及最终回执。生产线程读取源数据并准备校验及压缩。`client/upload/pipeline.rs` 限制并发请求，重试复用同一块的编码结果。`server/chunks.rs` 在接收端检查数据块，`store/chunks.rs` 将落盘和记账按任务串行化。
5. 接收端核对总长度和完整摘要，再发布文件。进度到达总字节数后可能仍在校验、导出或等待最终回执。恢复时以接收端重新验证过的记录为准。详见[交付与崩溃恢复](resume-consistency.md)。

## 共享核心的职责

以下路径相对于 `core/ztransfer-core/src/`。

| 要修改的行为 | 入口 | 需要保持的约束 |
|---|---|---|
| 可见范围、网卡、二维码 | `discovery.rs`、`discovery/interfaces.rs`、`qr_pair.rs`、`qr_svg.rs` | 地址只用于尝试连接。地址集合变化时撤销旧普通码，轮询不返回口令内容 |
| 身份与接收确认 | `crypto.rs`、`pake.rs`、`consent.rs`、`engine/receive.rs` | 设备名不能授权，记住设备与自动接收是不同决定 |
| 直接连接和回传 | `transport.rs`、`transport/connect.rs`、`transport/return_pool.rs`、`server/links.rs` | 直接请求和回传请求走同一授权检查，连接归属当前会话 |
| 任务状态和历史 | `engine/send/turns.rs`、`engine/snapshot.rs`、`store/jobs.rs`、`store/incoming.rs` | 首页保留进行中、可恢复、待清理项目及有限的最近记录。完整历史按需读取 |
| 大文件 | `storage/source.rs`、`client/upload/digest.rs`、`client/upload/resume.rs`、`client/upload/pipeline.rs`、`client/pull/window.rs` | 64 位偏移、受限预读、校验完整源和接收结果，失败不能标为完成 |
| 目录和小文件 | `batch.rs`、`compression/`、`client/folders/bundles.rs`、`client/folders/members.rs`、`server/batches/`、`store/bundles/` | 目录、文件、分组及子任务绑定到已批准清单。预读不能计入进度 |
| 鸿蒙发送准备 | `storage/FilePicker.ets`、`Preparation.ets`、`Outbox.ets`、`model/AppClient.ets` | 只处理用户明确选择的 URI，优先直接读取已获授权的文件。需要副本时先检查空间，小于 16 MiB 使用系统复制，其他文件通过 4 MiB 缓冲区分段异步读写并同步。停止准备保留选择，提交任务前最后检查一次取消状态 |
| 存储权限与交付 | `path_safety/`、`storage/commit.rs`、`store/staging.rs`、`store/repair.rs`、`store/discard.rs` | 只操作已核实归属的暂存物，默认保留旧文件，清空记录与清理未完成接收分开 |
| 故障测试 | `fault.rs`、`../tests/`、`../../ztransfer-cli/tests/` | 独立进程重启、回执丢失和损坏不能只靠界面模拟验证 |

服务端限制在途载荷和耗时校验。单个大文件默认 8 MiB 一块，满足条件时最多两块并发。一条回传连接也能工作。单纯增大并发会同时增加压缩、写入和排队内存，应对照同一份输入实际测量。

### 读取、写入与已确认数据

- 单文件恢复时，发送端可以提前复查源文件的连续前缀。接收端独立重读暂存块。只有远端确认范围与本地读过的每块摘要相符时才可接续整文件摘要。UI 检查点不能作为跳过传输的凭据。
- 只有回执释放载荷后才尝试回收读缓存。当两路连接可用时，连续的单块文件可有两个同时在途。每收到一个成功回执就允许下一个文件开始，不必等一对都结束。后一个仍要等前一个成功后才能提交，维持重名决策顺序。提前返回的已完成记录不再重复发布。失败时等待另一项结束，优先保留能指导恢复的错误。速度按相邻两个回执计算，跳过复用内容。大文件独占原分块窗口。单路设置始终按顺序发送。
- `server/phases.rs` 按工作作用域管理暂态。接收单文件复查和最终校验的 `check.read/total` 与已确认字节、目录组内写入项数分别显示。工作退出即清除计数，读完不代表保存成功。短成员保留忙碌保护，整批仍显示传输中。

## 两端适配

### 热点直传

1. 选择由手机或电脑建组。默认入口由手机扫码确认创建临时组，电脑根据这次邀请的授权自动加入。也可通过“更多方式”选择由 Windows 创建临时 Wi-Fi Direct 组，手机确认加入，或由手机建组、电脑手动确认加入。认证成功后两端均可发送。普通扫码不会请求系统切网。
2. `ui/hotspot.js` 管理弹窗、二维码、密码短时揭示和收尾。Windows 的 `hotspot.rs` 管理会话，`hotspot_wlan.rs` 隔离 WinRT 和 WLAN 调用，`hotspot_clients.rs` 处理系统交给应用的接入请求、用户选择和设备句柄释放。鸿蒙的 `model/HotspotInvite.ets` 只解析约定格式，`components/ConnectCard.ets` 显示确认与操作入口，`model/HotspotSession.ets` 区分临时建网、认证和继续扫码，`network/HotspotLink.ets` 管理等待、取消和清理，`HotspotRadio.ets` 只负责系统调用。独立测试包可以在复制阶段替换这个适配器及地址提示。发行包中没有模拟器分支。
3. `qr_pair/hotspot.rs` 生成临时名称、随机密码和一次性授权。热点码没有旧网络的地址。手机加入电脑时优先选同网段的 DHCP 信息。电脑加入手机时可用 `qr_pair/hotspot/hint.rs` 的定向回复或同段近期发现。候选地址仍要通过指纹固定、双向 TLS 和一次性会话校验。
4. 邀请过期、设备改名和配对成功都会导致旧码消失。Windows 通过这次邀请对应的已配对记录显示认证结果。用户可以保留临时组并重新生成普通连接码。手机从当前热点切至补扫时，普通码必须与发起流程的电脑证书指纹一致。发送、接收和恢复在认证后复用同一条业务路径，Wi-Fi 连接请求本身无法发起收件。系统不支持时提示用户建立个人热点和手动加入。

### Windows

- `apps/windows/src-tauri/src/main.rs` 负责启动、窗口和命令注册。`profile.rs` 管理实例与本地数据。`selection.rs` 持有系统选择或拖放的授权范围。新增涉及磁盘的命令时在 Rust 边界核对授权，避免让网页传来任意路径就能读写。
- `commands.rs` 将命令交给 Rust 引擎。`ui/app.js` 负责状态获取及二维码生命周期，`device-lists.js` 和 `transfers.js` 更新设备与任务，`dialogs.js` 处理设置及确认，`format.js` 负责单位、状态和错误文案。用 `get_state` 的 `compact` 参数选择首页或完整历史。
- `apps/windows/tests/` 的浏览器用例验证界面及模拟命令。`--self-check` 检查原生程序启动。它们各有覆盖范围，真实选择器、网络和休眠仍要单独测试。

### 鸿蒙

- `apps/harmony/entry/src/main/ets/entryability/EntryAbility.ets` 接收启动和分享事件。`pages/Index.ets` 管理页面状态，`components/` 提供发送、接收确认、收件箱、传输和设置视图。
- `model/AppClient.ets` 编排认证、发送、文件保存和暂存回收。`model/Presentation.ets` 映射错误和显示状态。`model/TransferDiagnostics.ets` 在用户开启时只记录受限的阶段、计数和测速字段。
- `network/NativeBridge.ets` 经 `core/ztransfer-ohos-napi/src/lib.rs` 连接 Rust。首页优先 `get_home_state`，仅在旧库明确报告该命令不存在时回退 `get_state`。其他错误仍需展示。应同时构建 ArkTS 与两种 ABI 的库，避免新旧接口错配。
- `storage/FilePicker.ets`、`ShareGuard.ets` 和 `ManagedPaths.ets` 管理授权边界。`Outbox.ets` 保留续传所需的发送数据。`Inbox.ets` 和 `StorageRouter.ets` 处理收件、导出和图库保存。公共下载目录可能没有重命名权限，需为应用内暂存和导出预留空间。

## 鸿蒙前台状态

- `model/SnapshotPoller.ets` 负责状态查询。正常情况下只保留一个未完成查询。若超过 8 秒仍未返回，旧结果失效，并允许一个额外的只读请求。即使手动反复刷新也最多保留两个在途查询。两者都未返回时需等待其中一个完成。切换到历史页、显隐变化或用户主动刷新都会使旧查询失效，退出后不再调度。传输期的查询间隔为 360 毫秒，空闲时为 800 毫秒。失败时退避到 3 秒。连续两次失败或超过 7 秒未读到新状态时显示一处提示。不会自动重发业务命令。
- `model/TransferScreen.ets` 只操作当前 Ability 的主窗口，调用 [setWindowKeepScreenOn](https://developer.huawei.com/consumer/cn/doc/HarmonyOS-references/arkts-apis-window-window/) 并区分系统已有状态与应用自己的请求。前后台切换、完成、暂停、状态过期、选项关闭和销毁都会撤销本次请求。亮屏失败不取消传输。
- 普通模拟器包可在 `scripts/verify-emulator.py` 后增加 `--repeat-install 3 --check-screen --mib 512 --round-trip`，并保留指定项目、目标与 SDK 的三个参数。脚本检查每次冷启动、亮屏开关和传输卡片，无法验证物理屏幕和系统后台策略。模拟热点演练须使用另一份专用包，不能与亮屏检查合并。

## 兼容范围和验证

协议与边界见[本地传输协议](protocol-v1.md)。拉取接口保留给现有客户端及 CLI 互操作。`ble.rs`、`direct_link.rs`、Windows 的 `radio-prototype` 和鸿蒙的旧蓝牙及自动建网适配器沿用 v0.6 的冻结决策。新的热点入口不依赖旧蓝牙协议。普通扫码复用可达的网络，临时热点扫码在获得用户确认后调用无线接口。

- 改动协议或落盘顺序时，先在 `core/ztransfer-core/tests` 或 `core/ztransfer-cli/tests` 添加复现，再运行格式、Clippy、工作区测试及断点用例。
- 只改界面也要核对桥接返回值和旧版本兼容。Windows 执行 `scripts/verify-windows.ps1`，鸿蒙执行 `scripts/build-harmony-debug.ps1`。开发包与签名材料只保留在本机。
- `scripts/build-emulator.ps1` 和 `scripts/verify-emulator.py` 使用独立模拟器包名。回环基准显式禁用物理网卡上的发现服务。具体入口见[测试说明](../tests/README.md)，实机条件见[真机计划](real-device-test-plan.md)。
