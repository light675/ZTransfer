# ZTransfer 项目进度与交接记录 (`docs/STATUS.md`)

**更新日期**: 2026-12-25  
**当前阶段**: M0 可构建（Linux 核心 + 鸿蒙无签名调试 HAP）与 M1 Linux 多进程加密断点续传均已验证通过；M2 Windows 本机编译与 M3–M4 真机签名安装及无线互通待本地 Windows 与真机验收

## 1. 本轮目标

在 `ZTransfer` 项目根目录建立独立 Git 仓库，按 `AGENTS.md`、`ZTransfer-项目设计与开源规范.md` 与 `docs/ZTransfer-服务器自主开发指南.md` 完成：
1. 开源合规基础（Apache-2.0 `LICENSE`、`NOTICE`、`.gitignore`、`docs/dependencies.md`、`docs/references.md`）。
2. 版本化协议 `ztransfer/1` 与断点续传持久化一致性规格（`docs/protocol-v1.md`、`docs/resume-consistency.md`）。
3. 可移植 Rust 核心库（`core/ztransfer-core`）与独立多进程 CLI（`core/ztransfer-cli`），完整实现双向 mTLS 加密传输、64 位偏移、8 MiB 默认分块、SQLite WAL 先落盘后提交、故障注入与多进程崩溃恢复。
4. Windows 客户端工程（`apps/windows/`，Rust + Tauri v2，复用 `ztransfer-core`，含 WinRT BLE/Wi-Fi Direct 兼容模式封装）及本地验证脚本 `scripts/verify-windows.ps1`。
5. 原生鸿蒙工程（`apps/harmony/`，Stage Model API 12 ArkTS + ArkUI，与 `ztransfer/1` 线协议兼容）及命令行构建入口 `scripts/build-harmony.sh`。

## 2. 实际分工与工具可用性说明

- **执行者**：由当前主 Agent 独立完成方案设计、核心与双端实现、多进程故障恢复测试与依赖许可审计。
- **外部子工具情况**：本机已检测到 `codex` 与 `opencode` 可执行文件，但在当前沙箱环境中 `opencode models` 受限于只读 `$HOME/.config/opencode` 未调用 Qwen/DeepSeek；按 `AGENTS.md` §2.2 第 5 条约定，直接完成所有可推进设计与实现，未声称调用未实际使用的模型。
- **工具链状态**：
  - 已在主机（`Linux aarch64`，`Ubuntu 22.04.5`，`glibc 2.35`，23 GiB RAM，179 GiB 可用磁盘）安装稳定版 Rust（`rustc 1.101.0` / `cargo 1.101.0` / `clippy` / `rustfmt`）。
  - 已在主机安装用户级 OpenJDK 21（ARM64，`$HOME/tools/jdk-21`，`openjdk 21.0.13.1`）与华为官方 Command Line Tools（`linux-arm64 26.0.1.450`，`$HOME/tools/command-line-tools`，含 `node v24.14.1`、`ohpm 26.0.1.220`、`hvigorw 6.26.22`、`HarmonyOS SDK 26.0.1 Release / API 26`）。
  - 主机仍缺少 Windows 构建环境、本地调试签名环境及物理真机硬件。

## 3. 关键架构与一致性决策

1. **严格双向 TLS 1.3（mTLS）与证书指纹钉扎**：两端使用本地生成并持久化（权限 `0600`）的 Ed25519 自签名 X.509 证书；自定义 `rustls` 验证器同时校验 TLS 握手签名与 SHA-256 证书 DER 指纹，严禁跳过校验或降级明文。
2. **BLE 匿名广播边界**：12 字节固定载荷 `[version(1) | caps(1) | ephemeral_id(8) | salt(2)]`，零文件名、零设备名、零 IP、零长期标识与密钥。
3. **传输授权令牌**：基于配对协商派生的 32 字节会话密钥签发 HMAC-SHA256 令牌，严格绑定 `(transfer_id, sender_fp, receiver_fp, direction, expires_at_unix)`，拒绝过期、跨任务、跨方向或跨对端重放。
4. **Windows 监听、手机主动建连**：支持 `upload`（手机→电脑 `PUT` 分块）与 `pull`（电脑发布待拉取清单、手机→电脑 `GET` 分块）双向传输，同一套 SQLite WAL 持久化模型。
5. **写入-刷盘-提交-回执严格顺序**：分块必须经边界校验与 SHA-256 校验 → 64 位偏移写入 `.ztransfer-staging/.ztransfer.part.<id>` → `sync_data()` → SQLite WAL (`synchronous = FULL`) 事务提交 → 返回 HTTP 200 ACK；完成交付先流式校验全文件 SHA-256，再记录候选目标路径并原子重命名，彻底防止丢失回执或崩溃导致的重复成品或残缺交付。
6. **源文件版本与隐蔽篡改检测**：恢复前校验 `(size, mtime_ns, head_sha256, tail_sha256)` 与接收端已提交抽样分块（首/中/尾）的 SHA-256，即使源文件大小与时间戳未变、仅中间字节被修改也会立刻中止旧任务。
7. **网络协调与无感不干扰原则**：优先复用可达局域网；Wi-Fi Direct Legacy AP 切换前需用户确认，绝不触碰或关闭用户已有热点；传输启动后暂停冗余 BLE 扫描；蓝牙断开不中断已认证 Wi-Fi 传输。

## 4. 实际改动摘要

- 根目录：`LICENSE`、`NOTICE`、`.gitignore`、`README.md`、`AGENTS.md`、`ZTransfer-项目设计与开源规范.md`
- `core/ztransfer-core/`：`error.rs`、`protocol.rs`、`ble.rs`、`crypto.rs`、`path_safety.rs`、`fault.rs`、`storage.rs`、`store.rs`、`network.rs`、`server.rs`、`client.rs`、`tests/core_suite.rs`
- `core/ztransfer-cli/`：`src/main.rs`、`tests/multiprocess_recovery.rs`
- `apps/windows/`：`package.json`、`src-tauri/Cargo.toml`、`src-tauri/build.rs`、`src-tauri/tauri.conf.json`、`src-tauri/src/windows_radio.rs`、`src-tauri/src/main.rs`、`ui/index.html`、`ui/styles.css`、`ui/app.js`
- `apps/harmony/`：`build-profile.json5`、`oh-package.json5`、`hvigorfile.ts`、`hvigor/hvigor-config.json5`、`AppScope/`、`entry/src/main/module.json5`、`ets/protocol/WireProtocol.ets`、`ets/protocol/BleDiscovery.ets`、`ets/network/WifiCoordinator.ets`、`ets/storage/FileChunker.ets`、`ets/storage/ResumeStore.ets`、`ets/network/MtlsClient.ets`、`ets/pages/Index.ets`
- `scripts/`：`verify-linux.sh`、`build-harmony.sh`、`verify-windows.ps1`
- `docs/` & `tests/`：`protocol-v1.md`、`resume-consistency.md`、`dependencies.md`、`references.md`、`real-device-test-plan.md`、`ZTransfer-服务器自主开发指南.md`、`STATUS.md`、`tests/README.md`

## 5. 可复现验证命令与实际结果

| 验证项 | 命令 | 状态 | 必要证据 |
|---|---|---|---|
| Linux 核心测试与静态检查 | `./scripts/verify-linux.sh` | **通过** | `cargo fmt --check` 通过；`cargo clippy --offline --all-targets -- -D warnings` 0 警告；`core_suite` 9/9 通过（含空文件、边界、真实 `>4 GiB` 稀疏偏移与 mTLS 分块、乱序/重复/错摘要、拒收、路径/符号链接逃逸、同名冲突、BLE 隐私、静默中间篡改）；`multiprocess_recovery` 8/8 通过（真实独立 OS 进程双向收发、6 类崩溃点与丢失回执、源变更、磁盘满、临时文件损坏、Pull 崩溃与换端口恢复）；无密钥/签名产物泄漏 |
| 依赖与许可审计 | `cargo metadata --offline --format-version 1 --manifest-path core/Cargo.toml` | **通过** | 共 145 个外部 crate，0 个未知许可，0 个纯 Copyleft 许可（见 `docs/dependencies.md`） |
| 鸿蒙构建 | `./scripts/build-harmony.sh` | **通过（未签名调试构建）** | 工具链 `Command Line Tools 26.0.1.450`（`ohpm 26.0.1.220` / `hvigorw 6.26.22` / `node v24.14.1` / `JDK 21.0.13.1` / `HarmonyOS SDK 26.0.1`）；干净构建产出未签名调试包 `apps/harmony/entry/build/default/outputs/default/entry-default-unsigned.hap`（94,252 字节，含 `ets/modules.abc` 60,120 字节），SHA-256: `2f5e16486ddcee2a01660521de749ad4039bf1dfdf4779c050b04417f31e713c`；**尚未签名、未安装、未真机验证** |
| Windows 构建 | `powershell -File scripts/verify-windows.ps1` | **未执行（受阻：无 Windows 主机）** | 当前为 Linux aarch64 环境，待在本地 Windows 执行真实编译与 WinRT 无线验证 |
| 双端真机互通 | 见 `docs/real-device-test-plan.md` | **未执行（受阻：无真机与本地签名环境）** | 未进行真机无线测速、休眠、换网与 1/10/50 GB 实测，严禁以回环结果替代真机验收 |

## 6. 剩余阻塞与下一步可执行任务

1. **在本地 Windows 电脑拉取本提交**：运行 `powershell -File scripts/verify-windows.ps1` 验证 Windows 客户端编译与本地单元测试。
2. **在本地 Windows 使用 DevEco Studio 打开 `apps/harmony/`**（或在 Linux ARM64 服务器安装 JDK 21 + 华为 ARM64 Command Line Tools 后运行 `./scripts/build-harmony.sh`）：验证调试 HAP 构建；真机调试签名仅在本地受信任环境完成，禁止提交签名私钥与 Profile。
3. **执行 M3–M4 真机互通实验**：按 `docs/real-device-test-plan.md` 让鸿蒙手机与 Windows 电脑从不同网络开始，先完成 1 GB 双向传输、蓝牙确认、自动建网/手动热点对比、10%/50%/95% 断线换 IP、休眠与重启恢复，再扩展至 10 GB 和 50 GB，并将脱敏实测记录回填至本仓库。
