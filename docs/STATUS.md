# ZTransfer 项目进度与交接记录 (`docs/STATUS.md`)

**更新日期**: 2026-12-25  
**当前阶段**: **v0.2 局域网即用版已完成并验证**（Linux 核心/v0.2/多进程恢复 23 项测试全绿 + 路线 B 鸿蒙 Rust N-API `arm64-v8a`/`x86_64` 双架构 `.so` 与无签名调试 HAP 干净编通）；Windows 本机编译与 M3–M4 物理双端无线互通待本地 Windows 与真机验收

## 1. 本轮（v0.2）目标

按产品评审结论落地极简「即下即用」局域网版本（路线 B 优先，原样保留空文件夹）：
1. **彻底隐藏底层参数**：移除界面上的 IP、端口、64 位指纹、Session/Nonce 输入框，不留多余手动输码入口；打开即自动局域网发现并运行。
2. **三档可见性**：`所有人可见` / `仅信任设备可见`（15 分钟轮换 12 字节匿名 HMAC 标签，陌生设备完全不可见）/ `不可见`（不广播，自己仍可主动发文件）。
3. **6 位配对码（SPAKE2 + TLS 1.3 证书绑定）与长期信任**：发起端生成短期 6 位数字配对码（2 分钟有效、输错 5 次锁定作废），接收端弹窗输入 6 位码完成防中间人/防离线爆破的加密认证；支持勾选「长期信任该设备」（下次免输码）及单设备「免确认自动保存到默认目录」（仍保留重名自动重命名与磁盘容量检查）。
4. **文件夹传输、空目录保留与三级自适应 Zstd 压缩**：
   - 保留完整目录树与**空文件夹**；顶层同名文件夹与同名文件默认自动重命名 `名称 (1)`。
   - Tier 1 后缀快速跳过已压缩文件；Tier 2 首块探针（Zstd level 1）仅在压缩比 ≤ 85% 且压缩速率 ≥ 2× 网速时启用，否则动态回退 Raw 保证绝不拖慢总耗时；Tier 3 连续小文件（`< 1 MiB`）流式打包（`ZTFB\x01`，≤ 8 MiB / 500 文件）自适应压缩发送。
5. **路线 B：双端共享同一套 Rust 核心**：构建 `core/ztransfer-ohos-napi` 并交叉编译 `arm64-v8a`（真机）与 `x86_64`（Windows 本地模拟器）双架构 `libztransfer_napi.so`，直接打包进鸿蒙调试 HAP；Windows 端 Tauri v2 接入原生拖拽文件/文件夹与文件/文件夹选择器；鸿蒙端接入系统「分享」菜单（`ohos.want.action.sendData`）。

## 2. 工具链与环境状态

- **Linux 服务器**：`Linux aarch64`，`Ubuntu 22.04.5`，`glibc 2.35`，23 GiB RAM，170+ GiB 可用磁盘。
- **已装工具链**：
  - `rustc 1.101.0` / `cargo 1.101.0` / `clippy` / `rustfmt` + 交叉编译目标 `aarch64-unknown-linux-ohos`、`x86_64-unknown-linux-ohos`
  - 用户级 `OpenJDK 21.0.13.1` ARM64（`$HOME/tools/jdk-21`）
  - 华为官方 `Command Line Tools 26.0.1.450` ARM64（`$HOME/tools/command-line-tools`，含 `HarmonyOS SDK 26.0.1 Release / API 26`、`NDK llvm/clang-15`、`hvigorw 6.26.22`、`ohpm 26.0.1.220`、`node v24.14.1`）
- **缺失环境**：无 Windows 编译主机、无本地真机调试签名环境及物理鸿蒙真机。

## 3. 本轮主要改动

- `core/ztransfer-core/src/`：新增 `pake.rs`、`discovery.rs`、`compression.rs`、`engine.rs`；升级 `crypto.rs`（动态 mTLS + 配对证书观察绑定）、`store.rs`（信任/自动接收/批次与小文件包持久化）、`path_safety.rs`（顶层目录重命名 + 空目录安全创建）、`protocol.rs`、`server.rs`、`client.rs`；新增 `tests/v2_features.rs`（5 项综合测试）。
- `core/ztransfer-ohos-napi/`：新增 OpenHarmony N-API 动态库（直连官方 `libace_napi.z.so` C ABI，零额外宏依赖），复用 `ZTransferEngine`。
- `apps/windows/`：重构为极简拖拽/选文件/选文件夹桌面 UI（接入 `tauri-plugin-dialog` 与 `tauri://drag-drop`），直接调用 `ZTransferEngine`。
- `apps/harmony/`：重构为极简即用 ArkUI，通过 `NativeBridge.ets` 调用 `libztransfer_napi.so`，并在 `module.json5` / `EntryAbility.ets` 接入系统分享入口（`ohos.want.action.sendData`）。
- `scripts/`：新增 `build-harmony-rust-napi.sh`（Linux 交叉编译双架构 `.so`）、`build-harmony-rust-napi.ps1`（Windows 使用 DevEco Studio NDK 编译双架构 `.so`）；升级 `build-harmony.sh` 联动编译双架构 `.so` 并打包调试 HAP。
- `docs/`：更新 `protocol-v1.md`、`dependencies.md`（160 个外部 crate 全量核查，0 未知/0 纯 Copyleft）、`README.md`、`STATUS.md`。

## 4. 可复现验证命令与实际结果

| 验证项 | 命令 | 状态 | 必要证据 |
|---|---|---|---|
| Linux 核心与多进程测试 | `./scripts/verify-linux.sh` | **通过** | `cargo fmt --check` 通过；`cargo clippy --offline --all-targets -- -D warnings` 0 警告；`core_suite` 9/9 + `v2_features` 5/5 + `multiprocess_recovery` 8/8 + `ztransfer-ohos-napi` 1/1 共 **23/23 全部通过**；无密钥/签名文件泄漏 |
| 依赖与许可审计 | `cargo metadata --offline --format-version 1 --manifest-path core/Cargo.toml` | **通过** | 160 个外部 crate，0 个未知许可，0 个纯 Copyleft 许可（见 `docs/dependencies.md`） |
| 鸿蒙构建（含 Rust N-API 双架构 `.so`） | `./scripts/build-harmony.sh` | **通过（未签名调试构建）** | `libztransfer_napi.so` 仅依赖 `libace_napi.z.so` 与 `libc.so`；`arm64-v8a`（6,187,688 B stripped）与 `x86_64`（6,813,264 B stripped）均成功打入 `apps/harmony/entry/build/default/outputs/default/entry-default-unsigned.hap`（SHA-256: `9683f341335e08611878fbd2ae135881b3f7e83f15dbd50b71ebbb4da7eb82b3`）；已移除 `targetSdkVersion` 并绑定 `signingConfig: "default"`（`signingConfigs` 保持 `[]`），兼容 DevEco Studio 自动签名与服务器无签名构建 |
| Windows 构建 | `powershell -ExecutionPolicy Bypass -File scripts/verify-windows.ps1` | **未执行（受阻：无 Windows 主机）** | 待在本地 Windows 拉取后编译并验证拖拽与界面 |
| 双端真机互通 | 见 `docs/real-device-test-plan.md` | **未执行（受阻：无真机与本地签名环境）** | 待本地 Windows + 鸿蒙模拟器/真机实测；跨网（情况 2）优化留待局域网真机体验验证后推进 |

## 5. 下一步可执行任务

1. 在本地 Windows 拉取最新 `main` 分支：
   - 运行 `powershell -ExecutionPolicy Bypass -File scripts\verify-windows.ps1` 编译并运行 Windows 客户端；
   - 运行 `powershell -ExecutionPolicy Bypass -File scripts\build-harmony-rust-napi.ps1` 为 `apps\harmony\entry\libs` 生成 `arm64-v8a` 与 `x86_64` 原生 `.so`（或直接从服务器取回刚编好的 `.so`），再在 DevEco Studio 中打开 `apps\harmony` 运行到模拟器或调试签名装到鸿蒙真机。
2. 先在同局域网实测：自动发现、三档可见性、6 位配对码、长期信任与单设备自动接收、Windows 拖拽文件夹（含空目录与可压缩/已压缩混合文件）及鸿蒙相册/文件管理「分享 → ZTransfer」。
3. 局域网体验验收通过后，进入下一轮重点优化跨网（BLE + Wi-Fi Direct 预热并行与热点引导）并完成 1/10/50 GB 真机压测与断线/休眠恢复验收。
