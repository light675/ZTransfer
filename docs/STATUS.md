# ZTransfer 项目进度与交接记录 (`docs/STATUS.md`)

**更新日期**: 2026-12-25  
**当前阶段**: **v0.5 无局域网直连（Reverse-GATT + Pull-Read + 角色交换）与工程模块化加固已完成**（Linux 核心 / v0.2 / 直连 / 多进程恢复 **28/28 测试全绿** + 鸿蒙 `arm64-v8a`/`x86_64` Rust N-API `.so` 与无签名调试 HAP 干净编通）；Windows `.exe` 本机编译与 M4 物理双端无线全项验收在本地 Windows + 鸿蒙真机执行。

---

## 1. 版本演进概览

- **v0.1**：跨平台 Rust 核心（mTLS 1.3、64-bit 偏移分块、SQLite WAL 崩溃恢复、多进程故障注入测试）。
- **v0.2**：极简即用局域网版（UDP 多网卡自动发现、三档可见性、6 位配对码 SPAKE2 + TLS 1.3 证书绑定、长期信任与单设备自动接收、文件夹/空目录保留与三级自适应 Zstd 压缩、路线 B 双端共享 Rust N-API）。
- **v0.3–v0.4**：无局域网蓝牙直连（紧凑 `0xFE74`/`0x5A54` 信标、AES-256-GCM 临时热点凭证、鸿蒙方案 A 智能相册/文件管理存储路由、三设备列表「已连接 / 局域网 / 蓝牙发现」+ 互斥多选队列、Windows 默认保存路径持久化 + 单次「另存为...」、鸿蒙非阻塞关闭直连）。
- **v0.5（当前）**：
  - 基于真机日志定位并修复 Windows 11 无法作为 BLE 客户端连接华为手机（Public MAC 返回 `Unreachable (1)`）及 22 帧 Notify 丢包问题：改为 **Reverse-GATT 广播唤醒（bit 4）+ 20 字节 GATT Pull-Read + 鸿蒙统一建 DHCP 热点 + Windows 全程出站 Push/Pull**。
  - 引入 **Codex + OpenCode** 双工具深度代码审查，修复多处 P0 数据完整性与会话隔离缺陷（见第 3 节），并清理约 1,100 行遗留 v1 ArkTS 死代码。

---

## 2. 工具链与环境状态

- **Linux 开发服务器**：`Linux aarch64`（Ubuntu 22.04.5，`glibc 2.35`）
  - `rustc 1.101.0` / `cargo 1.101.0` / `clippy` / `rustfmt` + 交叉编译目标 `aarch64-unknown-linux-ohos`、`x86_64-unknown-linux-ohos`
  - 用户级 `OpenJDK 21.0.13.1` ARM64（`$HOME/tools/jdk-21`）
  - 华为 `Command Line Tools 26.0.1.450` ARM64（`HarmonyOS SDK 26.0.1 / API 26`、`NDK llvm/clang-15`、`hvigorw 6.26.22`、`ohpm 26.0.1.220`、`node v24.14.1`）
- **本地实测硬件（用户侧）**：华为 nova 14 Pro（HarmonyOS NEXT）+ 华硕天选 6 Pro（Windows 11，DevEco Studio SDK 位于 `E:\HuaWei\SDK`）。
- **服务器限制**：无 Windows 本机编译环境、无本地真机调试签名环境及物理蓝牙/Wi-Fi 无线链路。

---

## 3. 本轮（v0.5 + 审查加固）主要改动

- **核心层 (`core/ztransfer-core`)**：
  - `store.rs`：新增 `app_settings` 表持久化默认接收目录/昵称/可见性；新增 `get_committed_chunk_sha` 与 `get_committed_bundle_sha` 支持写入前判重。
  - `server.rs`：
    - 支持 `AcceptPolicy::CallbackWithDir` 实现单次传输目录覆写（Windows「另存为...」）；
    - **P0 修复**：`handle_put_chunk` 在写临时文件**之前**先校验已提交块摘要，防止冲突块损坏已提交数据；
    - **P0 修复**：`handle_put_bundle` 在解包写盘**之前**先查重防重复副本，且 `write_small_file_atomic` 改为临时文件 `sync_data` + 原子重命名。
  - `direct_link.rs`：22 字节紧凑信标新增 bit 4 (`has_pending_offer`) 支持 Reverse-GATT 唤醒。
  - `engine.rs`：持有 `rt_handle: tokio::runtime::Handle` 彻底消除非 Tokio 线程调用 `spawn` 崩溃；新增 `publish_pull_offers` 与多候选地址 `start_direct_pull_watcher`。
  - `tests/core_suite.rs` & `tests/direct_link_suite.rs`：强化冲突块数据完整性断言；新增持久化配置 + 出站 Pull + 另存为端到端测试及 Reverse-GATT 唤醒位编解码测试。
- **Windows 端 (`apps/windows`)**：
  - 将原 1417 行 `windows_radio.rs` 拆分为 `src/radio/{mod.rs, ble_gatt.rs, wifi_direct.rs, send_queue.rs}`，前端拆出 `ui/device-lists.js`；
  - **P0 修复**：`PendingOutboundBleSend` 严格绑定 `session_id` 与期望指纹，禁止其他设备握手误领待发任务；GATT 帧编解码增加 `65,535` 字节上限校验；
  - 接入 Reverse-GATT 广播唤醒、20 字节 Pull-Read 队列、三列表互斥多选、永久默认目录及「保存到默认目录 / 另存为... / 拒绝」。
- **鸿蒙端 (`apps/harmony`)**：
  - 模块化拆分出 `network/{GattFramer.ets, P2pWifiHost.ets, BleSendQueue.ets}`、`storage/FilePicker.ets`、`components/DeviceListsPanel.ets`；
  - 删除 6 个已废弃的 v1 ArkTS 遗留文件（`MtlsClient.ets`、`WifiCoordinator.ets`、`BleDiscovery.ets`、`WireProtocol.ets`、`ResumeStore.ets`、`FileChunker.ets`，共清理约 1,100 行死代码）；
  - **P0 修复**：`StorageRouter.ets` 复制相册媒体时处理短写并校验完整字节数后再删除原文件；`NativeBridge.ets` 缓存待发 URI 使用独立子目录防同名覆盖；`DirectLinkManager.ets` 补全 Reverse-GATT 超时/关闭清理防设备永久忙碌。

---

## 4. 可复现验证命令与实际结果

| 验证项 | 命令 | 状态 | 证据 |
|---|---|---|---|
| Linux 核心、直连与多进程恢复测试 | `./scripts/verify-linux.sh` | **通过** | `cargo fmt --check` 通过；`cargo clippy --offline --all-targets -- -D warnings` 0 警告；`core_suite` 9/9 + `v2_features` 5/5 + `direct_link_suite` 5/5 + `multiprocess_recovery` 8/8 + `ztransfer-ohos-napi` 1/1 = **28/28 通过**；密钥检查通过 |
| 鸿蒙 Rust N-API + 调试 HAP 构建 | `./scripts/build-harmony.sh` | **通过（未签名调试构建）** | `arm64-v8a` & `x86_64` `libztransfer_napi.so` 及 `entry-default-unsigned.hap` 编译 0 错误（已清理全部遗留 v1 文件）；`signingConfigs` 保持 `[]` |
| Windows 前端 JS 语法检查 | `node --check apps/windows/ui/*.js` | **通过** | `device-lists.js` 与 `app.js` 语法检查无误 |
| Windows `.exe` 本机编译 | `cargo build --release --manifest-path apps\windows\src-tauri\Cargo.toml` | **待本地 Windows 复验** | 服务器为 Linux aarch64，待用户在本地 Windows 拉取最新提交后编译运行 |
| 真机无线双向验收（M4） | 见 [docs/real-device-test-plan.md](real-device-test-plan.md) | **进行中（待最新 v0.5 复测）** | 此前真机已验证 BLE 互相发现、鸿蒙 `createGroup` 与 Windows `wlanapi` 接入；待复测 Reverse-GATT + Pull-Read 双向文件收发与大文件中断恢复 |

---

## 5. 已知待继续深化项（来自 Codex/OpenCode 审查清单）

1. **Pull 断线自动续传 & 正式客户端发送任务跨重启复用**：目前直连 Pull 中断后需手动重发，正式客户端 UI 重启后发送任务需重新选择；计划下一阶段增加持久化出站任务表与 Pull 恢复状态机。
2. **Pull-Read 帧序号/确认游标**：当前 20 字节 GATT Read 若中途蓝牙断链需重发当前握手；后续可增加帧序号支持单帧重传。
3. **核心大文件继续按领域拆分**：`core/ztransfer-core/src/{server.rs, client.rs, direct_link.rs, engine.rs}` 超过 1,100 行，后续在功能稳定后可进一步拆为子模块目录。
4. **双端多选蓝牙队列终态同步**：当前方案 A 顺序队列已独立解耦在 `send_queue.rs` / `BleSendQueue.ets`，后续可升级为精准等待单台传输终态并扩展为感染式/接力分发。
