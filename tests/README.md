# 构建与回归

以下命令从仓库根目录运行。通过条件和执行记录分开维护。当前结果、使用的环境和跳过项见 [STATUS](../docs/STATUS.md)。Release 应用包和邀请流程见 [AppTest](../docs/apptest.md)。代码、历史产物和模拟器测量值不代替本轮验收。

## Windows 主机

准备 Rust MSVC、Windows 构建工具、WebView2、Node.js 22.13 或更新版、Python 3.10 或更新版。页面场景还需要 Edge。下面的离线参数要求 Rust 目标和 crate 已缓存。用自己的 Python 路径替换 `python` 即可选解释器。

```powershell
pwsh -File scripts/verify-windows.ps1 -Offline -Release -BrowserUI -SelfCheck -Python python
```

这会检查核心与 Windows 的格式、Clippy、单测和集成测试，并运行两端界面模型测试。`-BrowserUI` 使用临时 Edge 配置、合成数据和真实前端文件检查尺寸、控件与弹窗。`-SelfCheck` 用临时配置启动构建出的 Tauri 程序。它们覆盖不同层面。系统文件选择器、真实鼠标拖放等仍需人工验证。

默认排除会绑定实际网卡的 `test_three_tier_visibility_and_lan_discovery`。仅在可测试的网络中增加 `-IncludeLan`。不要替用户修改防火墙或确认系统授权。Windows 发布版位于桌面 crate 的 Cargo 目标目录。脚本从 Cargo 元数据解析实际目录。

### 单独检查二维码

```powershell
cargo build --locked --offline --manifest-path core/Cargo.toml -p ztransfer-core --example qr_interop
python -B scripts/check-qr.py core/target/debug/examples/qr_interop.exe
```

独立解码器需要 NumPy 和 OpenCV。只用固定测试数据，任何实际配对口令、二维码截图、调试设备数据都不要写入测试报告。

## DevEco 模拟器

在 Windows 配置 DevEco Studio、对应 SDK 和 Rust `x86_64-unknown-linux-ohos` 目标。将 `DEVECO_HOME` 设为安装目录。首次构建需能解析 ohpm 和 Hvigor 依赖。`-Offline` 仅约束 Cargo。

```powershell
pwsh -File scripts/build-emulator.ps1 -DevEcoHome $env:DEVECO_HOME -Offline
# 用刚输出的 test-artifacts 子目录替换 emulator-xxxx，用本机运行的模拟器序列号替换示例值
python -B scripts/verify-emulator.py --project test-artifacts/emulator-xxxx --target 127.0.0.1:5555 --hdc "$env:DEVECO_HOME\sdk\default\openharmony\toolchains\hdc.exe" --round-trip --mib 16
```

1. 构建脚本仅生成隔离的 `org.ztransfer.harmony.lab`、x86_64 本地库和 Windows `stdio_peer`。不使用真机签名配置，不安装应用。
2. 验证脚本要求已启动并解锁的本机 DevEco 模拟器。使用独立实验环境，保持屏幕可操作，测试间不要操作模拟器。脚本会安装或覆盖实验包、设置应用内接收、隐藏发现、粘贴临时口令、操作收发。调试环境须允许安装未签名 HAP。
3. 粘贴配对经模拟器虚拟网关完成，测试端使用 Windows 上的真实 N-API 命令分发。`--round-trip` 从已收记录选择同一文件发回。原件、模拟器和返回件三份 SHA-256 必须一致。相机扫码、真机 Wi-Fi 和 Windows 原生鼠标操作另测。
4. `--mib` 允许 1 到 1024。Windows 临时目录在测试后清理，模拟器会保留收件记录和样本，重复运行前检查可用空间。记录的秒数从确认接收后起算，不能用于宣称无线吞吐。

### 重装、状态栏和相册

在上述普通实验包上，保留 `--project`、`--target`、`--hdc` 三个参数，每次只追加下列一组参数。

- `--repeat-install 3 --check-screen --round-trip --mib 512` 会逐次等待实验包进程退出、覆盖安装和进入应用内收件箱。检查前台收件时的亮屏标记和收件后的恢复，再回传。此用例需要给 UI 读取预留时间，不用作测速。
- `--album-files 42 --mib 3` 使用固定随机种子生成 42 个 3 MiB 文件，通过真实单次批次确认发给模拟器。按接收端确认至完成的耗时统计，同时核对所有子目录、文件名称及 SHA-256。生成的是普通测试数据，不会向系统图库写入。每轮保留独立文件夹，重复运行前检查模拟器空间。
- `--album-files` 和 `--check-screen` 不能与模拟热点用例合并。普通包和模拟无线包的 HAP 都只允许安装在本机 DevEco x86_64 虚拟机。

### 模拟器双端重启与确认续传

使用上面的普通实验包。需有可在本机 DevEco 镜像中只读查询实验包数据库的 sqlite3。用专用模拟器，避免其他尚未恢复的实验任务影响“重新连接”按钮定位。默认保留收件样本，以下三次合计需额外 1.5 GiB。

```powershell
foreach ($at in 10, 50, 95) {
  python -B scripts/verify-emulator.py --project test-artifacts/emulator-xxxx --target 127.0.0.1:5555 --hdc "$env:DEVECO_HOME\sdk\default\openharmony\toolchains\hdc.exe" --resume-return-at $at --mib 512
  if ($LASTEXITCODE) { throw "恢复验证失败 $at%" }
}
```

电脑先发随机文件，模拟器核对后从记录发回。回传中，脚本读到达到阈值的首个接收进度后结束本次创建的接收进程，重启实验包，复用原电脑身份和收件目录重新监听。必须换端口、重新配对、点“继续原任务”，检查发送与接收各自的任务编号不变、没有再次请求批准、只有一个成品。控制台分别记录中断前观察值和重启后核准的已持久化字节。未压缩随机样本必须满足复用量等于持久化量，新增 PUT 负载等于剩余字节，最终 SHA-256 一致。时间从点继续到接收端完成，排除重新配对。进度观察按块量化，若小文件直接到达终点，本次视为无效，增大样本重测。此操作只运行本地独立测试进程，不切换真实 Wi-Fi。真机仍需单独测试。

### 两个热点方向的隔离演练

另行构建模拟无线接口的无签名包。测试机 Python 须有 OpenCV、NumPy 和 Python 3.10 以上。检查 SDK 路径与本机模拟器端口，使用新输出的项目目录。

~~~powershell
pwsh -File scripts/build-emulator.ps1 -DevEcoHome $env:DEVECO_HOME -Offline -SimulateHotspot
python -B -X utf8 scripts/verify-emulator.py --target 127.0.0.1:5555 --project test-artifacts/emulator-xxxx --hdc "$env:DEVECO_HOME\sdk\default\openharmony\toolchains\hdc.exe" --simulate-hotspot --mib 16
~~~

1. 生成器只复制独立的 org.ztransfer.harmony.lab。无线模拟标记同时写入字节码与生成目录。验证器会拒绝混用常规测试包。演练不会使用真实无线网卡、相机或手机，不能替代实际无线建网验收。
2. Windows 的 stdio_peer 例程只在回环模式生成真实热点码。独立解码器从图形读取凭据，脚本在模拟器的“粘贴口令”输入并核对方向与网络名称。模拟 Wi-Fi 系统操作与新地址提示，使用 DevEco NAT 路径完成真实 TLS、配对、同意、保存和哈希校验。
3. 电脑发完后结束临时连接，手机从记录加入发送。使用新的电脑身份、新邀请，确认“开启并发送”，执行相反方向传输。三份 SHA-256 相同并且临时连接释放才能通过。不要公开这类测试的原始命令行、口令或 UI 树。普通测试与无线演练结束后，模拟器内会保留样本。

## 鸿蒙手机调试包

在受信任的本地开发机中配置自己的 DevEco 调试签名、授权设备和 SDK。先确认 Rust `aarch64-unknown-linux-ohos` 与 `x86_64-unknown-linux-ohos` 目标可用。打开配置了 DevEco 的 PowerShell。

```powershell
pwsh -File scripts/build-harmony-debug.ps1 -DevEcoHome $env:DEVECO_HOME -Python python -Offline -Signed
```

该命令重建两种 ABI，执行 ohpm、Hvigor 和 `scripts/verify-hap.py`。同一工具还会核对 HAP 内的原生库与本次编译结果，检查签名包和未签名包的 ArkTS 代码是否一致。无本机签名配置时去掉 `-Signed`，仅检查未签名包。离线选项只限制 Cargo，不安装应用。

脚本选择 `local` 产品。核对 `entry/build/local/outputs/default` 下的产物时间、调试包名 `org.ztransfer.harmony`、版本号、两种 ABI 和摘要。用本机 SDK 签名工具执行 `verify-app` 判定签名，产物名或上次签名文件不能证明本次签名成功。安装、运行及无线验收由设备所有者进行，详见 [真机测试](../docs/real-device-test-plan.md)。

## 发布前检查

构建 `default` 产品的 Release APP 后，从工程根目录运行 `python -B scripts/verify-hap.py --release`。脚本检查 `pack.info` 与内层 `module.json` 均使用注册的 `com.light675.ztransfer`，核对版本、构建模式和原生代码。符号表需与本次 APP 一起保存在默认输出目录。检查通过后，按[上传指南](../docs/apptest.md)用 DevEco 云签名。旧调试包与发布包相互独立。

## 传输核心

| 入口 | 验证内容 |
| --- | --- |
| `core/ztransfer-core/tests/core_suite.rs` | 空文件、块边界、超过 4 GiB 的真实偏移、重复及乱序块、摘要、路径与拒收 |
| `core/ztransfer-core/tests/v2_features.rs` | 发现、配对重试、信任、目录和压缩 |
| `core/ztransfer-core/tests/app_flow.rs` 及子模块 | 应用层双端会话、同意与重连、交付、恢复与丢弃 |
| `core/ztransfer-cli/tests/multiprocess_recovery.rs` | 独立进程崩溃、事务与回执边界、磁盘不足、源文件变化及换端口 |
| `core/ztransfer-core/tests/direct_link_suite.rs` | 遗留协议与保存位置的兼容性，不能证明蓝牙或直连可用 |
| `core/ztransfer-ohos-napi` | 原生命令分发与测试端 |
| `apps/windows/tests`、`apps/harmony/tests` | 交互、排序、文本与错误映射 |

在 Linux 开发机的无密钥检出中运行 `bash scripts/verify-linux.sh`。Linux、Windows 和鸿蒙是不同的验证环境，分别记录结果。有线回环与模拟器通过后仍需要实机测试。

### 主机吞吐对照

```powershell
cargo build --release --locked --offline --manifest-path core/Cargo.toml -p ztransfer-cli
python -B scripts/bench-core.py core/target/release/ztransfer-cli.exe --work bench-artifacts --mib 256 --rounds 4 --compare-streams --directions upload
```

比较单路与默认传输窗口时使用 `--compare-streams`。对照两版用 `--compare-with <旧版CLI路径>` 替换，去掉 `--directions upload` 可同时测试拉取，拉取也支持单路对照。保留每轮 JSON、有效 MB/s 中位数与失败记录。脚本交错顺序并校验输出。务必保持方向、文件、分块、缓存条件与并发负载可比。以上数据衡量主机端开销。

### 大文件恢复与重读

```powershell
cargo build --locked --offline --release --manifest-path core/Cargo.toml -p ztransfer-ohos-napi --example stdio_peer
python -B scripts/bench-resume.py core/target/release/examples/stdio_peer.exe --work test-artifacts/resume-bench --mib 1024 --percent 75 --restart --rounds 3
```

只用本机两个独立进程和合成文件。默认测试直接传输，附加 `--reverse` 走回传，去掉 `--restart` 可测试进程保留的暂停和继续。`--compare-with <基准 stdio_peer 路径>` 可交错两版。暂停百分比是触发点，已在途的块可能提交，按接收端实际持久化字节核对复用量、补发量与结果哈希。记录首次新增确认和恢复总时间，比较时固定输入、方向和是否重启。

### 长历史测试

用临时目录注入 5,000 条合成接收记录。比较完整记录页与首页查询加 JSON 编码的串行耗时和字节数，独立于 USB、渲染与文件传输。常规测试默认忽略此基准。

```powershell
cargo test --manifest-path core/Cargo.toml --offline --locked -p ztransfer-core --test app_flow measure_snapshot_cost -- --ignored --nocapture
```

### 目录传输和回传

```powershell
cargo build --locked --offline --release --manifest-path core/Cargo.toml -p ztransfer-ohos-napi --example stdio_peer
python -B scripts/bench-folders.py core/target/release/examples/stdio_peer.exe --work test-artifacts/folder-bench --files 501 --kib 8 --rounds 3
```

以固定内容创建两棵临时设备目录，两个独立的 Windows 进程只监听本机回环。直接发送与反向连接都需要一次同意，必须核对完整文件树、空目录、文件数和每个文件的 SHA-256。输出含准备阶段、接收确认后耗时、总耗时和有效文件数。附加 `--compare-with <基线程序>` 可轮换先后顺序进行对照。`--kib 0` 测空文件，`--kib 512 --files 128` 测多批发送。最终摘要核对在计时结束后进行。

批量图片大小的随机文件可用 `--files 42 --kib 3072 --mode binary --direction both --rounds 5`。测试两方向、单调进度、文件数、空目录、所有摘要和目标中无意外成品。一份输入约 126 MiB。Windows 回环独占主机时测得的耗时不代表无线链路。
