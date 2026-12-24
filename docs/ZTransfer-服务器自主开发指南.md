# ZTransfer 服务器自主开发指南

适用于 Ubuntu 服务器上的 Codex 和 OpenCode，以及本地 Windows 电脑和原生鸿蒙手机。本文是操作方案，未在你的服务器上执行安装。

## 1. 先决定哪些工作能离开电脑运行

| 环境 | 可完成的工作 | 能证明什么 |
|---|---|---|
| Ubuntu 服务器 | 修改代码，运行 Rust 双进程传输、故障恢复、协议和文件测试 | 核心逻辑与已覆盖的异常场景可用 |
| 同一服务器加华为 Command Line Tools | 检查 ArkTS、执行 Hvigor 构建、保留无签名调试 HAP 与日志 | 该提交可通过指定鸿蒙工具链构建 |
| 本地 Windows | 编译 Windows 客户端，用 DevEco Studio 调试签名、安装到手机，查看日志 | 两端应用可在各自平台上运行 |
| 同处一地的 Windows 电脑和鸿蒙手机 | 蓝牙确认、临时 Wi-Fi 建网、双向传输、休眠与断点续传 | 是否满足产品验收要求 |

电脑关机后，服务器上的独立任务仍可继续。Windows 本地构建、手机签名安装和真实无线互传会等待设备可用。传输产品自身无需经过这台服务器。

## 2. 先检查服务器

在实际准备运行任务的主机上检查，不能用另一台机器的检测结果代替。以下命令只读。

```bash
uname -m
getconf GNU_LIBC_VERSION
free -h
df -h "$HOME"
for tool in git rustc cargo java node ohpm hvigorw codex opencode tmux; do
  command -v "$tool" || printf '未找到 %s\n' "$tool"
done
```

华为[搭建流水线](https://developer.huawei.com/consumer/cn/doc/HarmonyOS-Guides/ide-command-line-building-app/)列出的 Linux 条件为 64 位系统、glibc 2.28 及以上、内存最低 8 GB，建议 16 GB 及以上，硬盘 100 GB 及以上。硬盘容量与剩余可用空间要分别看，仍需为依赖缓存和测试文件留空间。

- 若输出为 x86_64，选择 Linux x64 工具包。
- 若输出为 aarch64，选择提供 Linux ARM64 包的版本。[26.0.0 发布说明](https://developer.huawei.com/consumer/cn/doc/harmonyos-releases/deveco-studio-new-features-2600/)已列出该能力。老版本的 x64 工具包不能直接在 ARM64 上执行。
- 若资源不足，先让服务器做开发与小规模测试。把鸿蒙构建暂放本地或另一台满足条件的构建机。不要为了跑 50 GB 压测清理生产数据。

## 3. 一次性初始化

**推荐做法。** 先在 Windows 上用 DevEco Studio 建立一个原生鸿蒙 ArkTS 空工程，确认包名、SDK 版本与目标手机兼容。先用本地调试签名跑一次空应用，再把可移植的工程源文件纳入 Git。这一步也可以由能生成有效鸿蒙工程的 Agent 完成。以后服务器日常构建无需运行图形 IDE。

建议服务器使用独立目录，例如 `$HOME/projects/ZTransfer`，与竞赛项目、机器人和其他服务的目录分开。仓库根目录放 `AGENTS.md` 和 `ZTransfer-项目设计与开源规范.md`，鸿蒙工程放 `apps/harmony/`。启动 Codex 或 OpenCode 时以仓库为工作目录。若仓库已存在，沿用原路径和工程结构。

保留必要的工程配置和锁文件。提交前检查 build-profile.json5 等配置中的签名信息，去掉开发机专用路径和密钥，保留能在 CI 构建的配置。排除 local.properties、证书和私钥、调试 Profile、缓存、构建输出及真实测试文件。不要整目录忽略所有工程配置。

## 4. 在服务器上构建鸿蒙应用

从[华为 DevEco Studio 官方入口](https://developer.huawei.com/consumer/cn/deveco-studio)选择与架构匹配的 **Command Line Tools**。若下载需要登录或接受协议，可在本地完成后将官方压缩包传到自己的服务器，遵循该工具包使用条款。按官方信息核验来源和校验值。工具包已含 HarmonyOS SDK。26.0.0 及之后版本推荐 JDK 21，更早版本推荐 JDK 17。工具版本须与工程匹配。

以下按 Linux 工具目录包含 node、hvigor、ohpm 和 sdk 四个子目录编写。目录名以实际解压结果为准。将环境放进专用启动脚本或构建任务环境，只影响本项目。如果从非交互式会话构建，显式加载项目环境脚本，避免依赖交互式终端的 .bashrc。

```bash
# 在同一个 Bash 子进程内运行。示例默认已安装与工具匹配的完整 JDK。
set -euo pipefail
export COMMANDLINE_TOOL_DIR="${COMMANDLINE_TOOL_DIR:-$HOME/tools/command-line-tools}"
if [ -z "${JAVA_HOME:-}" ]; then
  command -v javac >/dev/null || { echo "请先配置完整 JDK 的 JAVA_HOME"; exit 1; }
  JAVA_HOME="$(dirname "$(dirname "$(readlink -f "$(command -v javac)")")")"
fi
export JAVA_HOME
export DEVECO_SDK_HOME="$COMMANDLINE_TOOL_DIR/sdk"
test -x "$JAVA_HOME/bin/java"
test -d "$DEVECO_SDK_HOME"
export PATH="$JAVA_HOME/bin:$COMMANDLINE_TOOL_DIR/node/bin:$COMMANDLINE_TOOL_DIR/hvigor/bin:$COMMANDLINE_TOOL_DIR/ohpm/bin:$DEVECO_SDK_HOME/default/openharmony/toolchains:$PATH"
for tool in java node ohpm hvigorw; do
  command -v "$tool"
done
java -version
node --version
ohpm --version
hvigorw --version
```

仅对可信的工程运行构建任务。在同一环境执行以下命令。示例假设产品名为 default，且仓库中无服务器签名配置。

```bash
set -euo pipefail
cd "${ZTRANSFER_ROOT:-$HOME/projects/ZTransfer}/apps/harmony"
test -f build-profile.json5
test -f oh-package.json5
ohpm install
marker="$(mktemp)"
trap 'rm -f "$marker"' EXIT
hvigorw assembleHap --mode module -p product=default -p buildMode=debug --no-daemon
find . -type f -name '*.hap' -path '*/build/*' -newer "$marker" -exec sha256sum {} +
```

核对实际模块是否需要单独安装依赖。若最后一行没有列出 HAP，先看 Hvigor 日志与构建缓存。增量构建可能复用历史文件，正式验收应在干净的独立工作区生成可追溯的产物。把这些步骤固化成项目内的 scripts/build-harmony.sh，工具链版本、Git 提交号、产物哈希和签名状态一起记录。

## 5. 用 Codex 和 OpenCode 直接协作

由 Codex 主持开发会话，项目根目录的 `AGENTS.md` 统一约束两端。复杂问题可交给 Codex 的 Astra High 深入分析和推进。确定方案后，Codex 通过 OpenCode 把具体实现和实验交给已配置的 Qwen 或 DeepSeek。只有受信任的项目环境才可访问执行工具，交接时不要传入密钥、个人数据或未获授权的代码。

### 启动与接续

在服务器仓库根目录启动。若已有同名 tmux 会话，使用 `tmux attach -t ztransfer` 回到原会话。

```bash
cd "${ZTRANSFER_ROOT:-$HOME/projects/ZTransfer}"
tmux new-session -s ztransfer
```

在新会话中检查可用模型，然后启动 Codex。先确认项目使用的账号和模型配置。Astra High 是项目指定的能力档位名称，实际选项以当前客户端显示为准。

```bash
opencode models
codex
```

可按 Ctrl+B 再按 D 暂离。tmux 让正在运行的进程在 SSH 断开后继续工作。任务完成或进程退出后，需要重新发起任务。`AGENTS.md` 提供行为约束，实际派工需要 Codex 有权调用 OpenCode，且服务器已配置相应服务商与模型。

### 首轮任务，发给 Codex

> 阅读仓库根目录 AGENTS.md 和项目设计规范。你作为负责工程师，先检查仓库、工具链、磁盘与模型可用性，推进 M0 和 M1。优先确定断点恢复的一致性规则、消息接口、故障注入点和验收条件。对难点可使用 Astra High 深入分析或完成原型。把边界明确的测试、基础实验和已定方案的实现交给 OpenCode 中的 Qwen 或 DeepSeek。分别建立鸿蒙调试 HAP 构建入口与 Windows 本地验证入口。你负责审查改动并亲自复跑双进程传输、进程中断恢复、摘要一致性和 4 GiB 以上偏移测试。工具链或硬件不可用时继续其余工作，在 docs/STATUS.md 记录实际分工、命令、结果、待验证项和下一步。

### 子任务示例，由 Codex 在仓库内调用

按 `opencode models` 的实际输出，把已配置的 Qwen 或 DeepSeek 完整模型标识填入当前会话的 `ZTRANSFER_IMPL_MODEL`。以下示例假设核心已有测试接口，派工前按实际目录调整。把任务描述中的文件范围同步到工具权限或独立工作树，避免并行覆盖。

```bash
opencode run --model "${ZTRANSFER_IMPL_MODEL:?请先设置可用的 provider/model 标识}" \
  '遵守 AGENTS.md。仅在 tests/resume/ 内编写并运行恢复测试。模拟接收端在文件同步后、数据库提交前退出。重启后不得将未提交的块误判为完成。报告改动、命令、摘要和重传范围。缺少注入接口时说明缺口并交回 Codex，不修改核心或验收条件。'
```

交付后，Codex 检查改动范围和测试覆盖，复跑关键用例并更新 `docs/STATUS.md`。后续从该记录接续 M2 至 M4。只剩真机验证时列出待测项，避免无人值守重复空跑。

## 6. 回到电脑后验证

1. 在 Windows 取回准备测试的同一 Git 提交，检查改动与依赖，编译 Windows 客户端。
2. 用 DevEco Studio 打开这份提交里的鸿蒙工程。手机打开开发者模式并允许 USB 调试。使用本地开发者账号和调试签名运行到真机。若希望测试服务器生成的原始 HAP，另走官方命令行签名流程，单独记录签名前后的产物哈希。
3. 关闭公网依赖，让电脑和手机从不同网络开始。先双向传 1 GB，确认蓝牙配对、临时建网、断网、重新连接与最终摘要。分别记录自动建网和手动热点。
4. 有足够测试空间时再测 10 GB 和 50 GB。将去除敏感信息的结果交给下一轮 Agent。记录设备与版本，保留未通过的复现步骤。

手机无需把调试端口暴露到公网。私钥、密码和签名 Profile 留在本地受信任环境。第一阶段不建议让无人值守的 Agent 持有发布证书或商店权限。

## 参考

- [Codex 如何读取 AGENTS.md](https://developers.openai.com/codex/guides/agents-md/)
- [华为命令行工具组成](https://developer.huawei.com/consumer/en/doc/HarmonyOS-Guides/ide-commandline-get/)
- [华为 Linux 流水线与签名流程](https://developer.huawei.com/consumer/cn/doc/harmonyos-guides/ide-command-line-building-app/)
- [华为开发套件版本对照](https://developer.huawei.com/consumer/en/doc/harmonyos-releases/overview-allversion/)
- [OpenCode 项目指令](https://opencode.ai/docs/instructions)
- [OpenCode 模型选择](https://opencode.ai/docs/models)
