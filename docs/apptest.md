# 准备鸿蒙发布包并用 AppTest 邀请用户试用

如果只想让几位朋友在鸿蒙手机上试用，选 **邀请测试** 和 **外部测试用户群组** 即可。AppTest 分发手机端。测试者还需要一台装有对应版本 Windows 客户端的电脑。请单独提供可信的电脑端获取方式。

## 先核对工程

| 项目 | 本次取值 |
| --- | --- |
| DevEco Studio 工程目录 | `apps/harmony` |
| 应用名及设备 | ZTransfer，手机 |
| 发布包名 | `com.light675.ztransfer` |
| 版本 | `0.8.8`，版本号 `1000808` |
| 产物 | Release 模式的 `.app` |

使用已完成开发者认证、拥有对应应用权限的华为账号。检查开发者中心已有的同包名应用、团队和历史版本。未注册时可在 DevEco 上传流程按提示创建或关联。如果已有相同版本在测或版本号不满足要求，请先核对[版本号规则](https://developer.huawei.com/consumer/cn/doc/app/agc-help-apptest-release-testapp-0000002292711385)。

在[开发者中心](https://developer.huawei.com/consumer/cn/hdc-console#/home/)的“开发者管理 → ID、证书和 Profile → APP ID”中，选择 HarmonyOS，按包名核对应用及团队。已有条目时使用它。遇到 `appId cannot be empty`，请先核对应用是否已经注册，再检查所选安装包的包名与团队。请勿把 APP ID、OAuth 密钥或证书私钥硬编码进客户端。

发布包使用 `default` 产品。用于既有设备的 `local` 调试产品仍使用 `org.ztransfer.harmony`。该名称含有[华为禁止作为独立段的保留字](https://developer.huawei.com/consumer/cn/doc/App/agc-help-create-app-0000002247955506/)，仅供已有本地环境调试。两种包名对应独立应用。旧版的应用内文件、历史和设备信任不会自动迁移，卸载前请先导出需要保留的文件。

## 生成并上传发布包

以下流程适用于支持云签名的 DevEco Studio 26.0.0 及以上版本和华为支持的服务地区。详见[华为发布应用指南](https://developer.huawei.com/consumer/cn/doc/harmonyOS-guides/ide-publish-app/)。

1. 如果工程的 `build/outputs/default` 已有核对过的当次 Release 包，直接跳到第 3 步。刚从 Git 克隆时，先在仓库根目录构建鸿蒙原生库。下例只给本次构建设置路径映射，建议使用新的 PowerShell 窗口，运行后关闭。请先设置好 DevEco 安装目录变量 `DEVECO_HOME`，安装 Rust 及所需工具链。

   ```powershell
   $env:CARGO_ENCODED_RUSTFLAGS = @(
     "--remap-path-prefix=$env:USERPROFILE=/build/home"
     "--remap-path-prefix=$PWD=/build/ztransfer"
     "--remap-path-prefix=$env:DEVECO_HOME=/build/devstudio"
   ) -join [char]31
   pwsh -File scripts/build-harmony-rust-napi.ps1 -Abi all -SdkRoot "$env:DEVECO_HOME\sdk"
   ```

2. 用 DevEco Studio 打开 `apps/harmony`，同步工程，选择产品 `default` 和 Release 模式。在 Build 菜单的 Build Hap(s)/APP(s) 下选 Build APP(s)。可从仓库根目录运行 `python -B scripts/verify-hap.py --release`，核对外层 APP、内层 HAP、版本和两种 ABI 的符号文件。不要选择日常 USB 调试使用的 `.hap`，也不要用模拟器的 `.lab` 包。
3. 打开 **Build → Upload Product**。登录后核对账号和团队，选 `build/outputs/default/harmony-default-unsigned.app`，核对显示的包名为 `com.light675.ztransfer`。点击 **Distribute App → AppGallery Connect** 用于测试和发布。仅供测试也可选 Testing Only。两种路径都会使用云管理证书和 Profile 重新签名并上传符号表。上传后仍需在开发者中心单独提交测试或上架审核。核对包名、设备和语言，按向导上传，在开发者中心确认包检测通过。请勿将未签名包直接发给测试者安装。

## 只发布邀请测试

1. 在开发者中心选择 ZTransfer，进入 **分发 → 应用测试 → 测试用户**。给普通朋友试用时[创建外部群组](https://developer.huawei.com/consumer/cn/doc/App/agc-help-apptest-create-externalgroup-0000002486414168/)。小范围优先通过邮件定向邀请。公开链接可以被转发，只在接受他人加入时使用。内部群组仅适用于已有该应用权限的团队成员。
2. 在 **应用测试 → 测试版本列表** 里[创建测试版本](https://developer.huawei.com/consumer/cn/doc/app/agc-help-apptest-release-testapp-0000002292711385)，选择 **邀请测试**，选刚上传的包。填写测试时间、介绍、测试重点和联系方式，勾选对应群组。若出现“上架自检”，只做邀请测试时可以选“否”。按页面要求提交审核。
3. 版本可测且已到开始时间后，测试者按邀请通知在 AppTest 兑换资格，或在系统浏览器打开群组链接。找不到 AppTest 入口时参阅[华为邀请测试常见问题](https://developer.huawei.com/consumer/cn/doc/App/agc-help-invite-test-faq-0000002363660365/)，必要时申请开通。

## 可直接使用的测试说明

> ZTransfer 可以在鸿蒙手机和附近的 Windows 电脑之间互传照片、视频、文件和文件夹。请分别试一下同一 Wi-Fi 下直接发送和不同网络下扫码开热点。先双向传一个小文件，再尝试中断后继续。切换热点可能影响其他联网任务。遇到问题时，请反馈系统版本、发送方向、文件大小、出错步骤和提示文字。请遮挡二维码、配对码、热点密码、设备标识、地址及个人文件信息。

已在手机上安装调试版时，请先将需要的应用内文件另存到系统目录。若系统提示[签名不一致](https://developer.huawei.com/consumer/cn/doc/doccenter-capabilities/bm-tool/)，请保留原应用，先核对包名、签名和应用身份。不要为试装新包直接卸载或清空数据。
