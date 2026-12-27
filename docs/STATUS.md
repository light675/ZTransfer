# ZTransfer 0.8.8 开发与验证记录

2026-12-27 · Windows 与鸿蒙手机本地试用版

## 目标与当前行为

打开应用先发现同网设备。网络原本不互通时，用手机扫电脑生成的热点码，双方在附近建立临时 Wi-Fi 通路。文件经本地加密连接传输。蓝牙原型未启用，不提供异地公网中转。

- 共享 Rust 核心按可见性和来源限频回应同网信标，避免单向发现时只有一边显示设备。发现不会自动建立信任。首次同网配对核对六位码，收件人再确认文件。
- Windows 首页按需显示普通码。用户选择“显示热点码并自动加入”后，电脑只尝试加入本次邀请匹配的手机热点。扫描串行执行，关窗暂停，过期回调不能替代新邀请。“更多方式”保留手动确认切网和电脑开热点。
- 鸿蒙端把同网和扫码入口分开说明，已选文件可在确认建组并完成认证后提交。两端分别显示无线连接和配对进度。连接失败不会自动修改系统网络策略。
- 传输、存储、断点、发现和界面分模块维护。接手时先看[架构](ARCHITECTURE.md)、[协议](protocol-v1.md)和[恢复一致性](resume-consistency.md)。

Codex 负责方案、实现集成、安全边界和回归验收。OpenCode 的 DeepSeek 模型提供文案与测试候选，实际采用项由 Codex 核对。此次整理保持客户端功能不变，文档只记录现行行为，旧提交可从 Git 历史查阅。

## 验证范围

| 检查项 | 结果 | 证据或限制 |
| --- | --- | --- |
| Linux 核心测试 | 未执行 | 本次在 Windows 运行 Rust 工作区测试 |
| Windows 构建 | 通过 | Release 编译、格式、Clippy、独立启动检查通过。Rust 工作区 144 项和桌面 16 项通过。排除真实网卡发现测试，跳过一个手动基准。可执行文件未做代码签名 |
| 两端界面 | 通过 | Windows 40 项、鸿蒙 64 项模型测试通过。修正重开弹窗和扫描回调后复跑桌面模型与 38 个浏览器场景，最终包独立自检通过 |
| 鸿蒙构建 | 通过 | 调试 HAP 验签并在已授权测试手机覆盖安装，保留应用数据。另构建 Release APP，核验包名、版本、构建模式、两种 ABI 的原生库及符号表，尚未云签名和提交 AppTest |
| DevEco 模拟器 | 通过 | 两个建网方向各传 64 MiB，三份 SHA-256 相同。二维码解码、TLS、接收确认和存储使用真实流程，无线接入与租约使用模拟接口 |
| 断点恢复 | 通过 | 256 MiB 回传在 50% 中断，重启换端口并重新配对后复用 128 MiB，只补传 128 MiB，结果摘要一致 |
| 双端真机互通 | 未执行完整验收 | 真机安装及模拟器通过不能证明真实射频建网、休眠恢复、长时间大文件吞吐或多机型兼容性 |

## 复现

以下命令从仓库根目录运行。离线模式需已缓存依赖，调试签名只在本机配置。安装与选择设备须另行操作。

```powershell
pwsh -File scripts/verify-windows.ps1 -Offline -Release -BrowserUI -SelfCheck
pwsh -File scripts/build-harmony-debug.ps1 -DevEcoHome $env:DEVECO_HOME -Python python -Offline -Signed
pwsh -File scripts/build-emulator.ps1 -DevEcoHome $env:DEVECO_HOME -Offline
pwsh -File scripts/build-emulator.ps1 -DevEcoHome $env:DEVECO_HOME -Offline -SimulateHotspot
```

按[测试手册](../tests/README.md)使用对应的独立模拟器工程和本机设备编号。普通包用 `--resume-return-at 50 --mib 256`，模拟建网包用 `--simulate-hotspot --mib 64`。正式应用和实验包的包名、配置及存储互相隔离。

## 分发和剩余验证

- 应用版本 0.8.8，版本号 1000808。发布包使用 `com.light675.ztransfer`，本地调试保留 `org.ztransfer.harmony`，模拟器包名保持独立。调试 HAP、Release APP、Windows 程序和签名材料均不随源码提交。测试包摘要随本地试用目录的 `SHA256.txt` 提供。
- 构建工具提示 entry 模块的版本格式和相册写入 API 的权限。保存到相册使用系统 SaveButton 成功回调，在用户操作后取得临时授权。没有新增常驻相册写入权限。仍需在分发包上复核相册保存及平台包检测。
- 下一步按 [AppTest 邀请流程](apptest.md)核对应用身份和包检测结果。按[真机测试计划](real-device-test-plan.md)分别验收同网、自动加入和手动建网，再测锁屏、休眠、换网及 1、10、50 GB 文件。模拟器数据不用于承诺实际无线速度。

## 发布包名修正

华为注册流程拒绝了旧调试包名中的保留字。将注册成功的包名设为默认值，调试脚本切到独立的 `local` 产品。保留原有调试数据，分享入口同时拒绝三种客户端自身的文件 URI。此次修正由 Codex 完成，未改动传输协议、原生库源码或 Windows 客户端。

- 新增分享输入测试先复现错误，修正后鸿蒙 64 项模型测试通过。隔离构建的 `default` Release APP 与 `local` 未签名调试 HAP 均通过包名、版本、模式和两种 ABI 核对。
- 执行 `python -B scripts/verify-hap.py --release` 检查上传产物。错误的外层包名、错误的版本和误装入的调试 HAP 均被拒绝。模拟器普通和热点两个工程的包名及无签名配置已核对。
- 以上构建未使用生产证书，未覆盖手机。已安装版本与此前真机安装记录均属于本地调试包。新发布包的云签名、上传和 AppTest 设备验收需要单独确认。
