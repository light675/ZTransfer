# ZTransfer 本地传输协议 v1

适用范围为 Windows 和鸿蒙 0.8.8。程序版本与线上字段 `protocol_version = 1` 各自演进。下列约定覆盖正在使用的路由。工程中早期蓝牙、Reverse-GATT 和 P2P 协商原型未接入当前应用。

## 一次发送要经过哪些步骤

1. 两端先要获得一条彼此可达的本地 IP 通路。可复用已有网络，也可以先用热点码建临时网络。附近设备列表和地址提示只能用来找地址。
2. 配对方核验证书，使用一次性扫码凭据或六位码完成会话确认。配对和信任须分开处理。
3. 发件人选择内容并发起任务。收件人确认文件或整份目录清单和目标目录。仅双方信任且收件方已显式启用相应自动接收策略时，才可按策略接收。
4. 发送端提交二进制分块或小文件包，接收端返回已经持久化的回执。传输完成后还要核验整文件和交付结果。
5. 中断后重新建立已认证连接，沿用原任务 ID、设备身份、清单与源版本。接收端重新核查已保存的块。发送端只补缺块。

正常手机与桌面应用两个方向都可使用上传流程。`upload` 和 `pull` 描述 HTTP 行为，单凭哪个设备先连上 TCP，无法判断文件流向。

## 从不同网络开始

电脑在两个方向显示二维码，手机扫描。两种 URI 如下，尖括号均为占位符。

```text
ztransfer://qr/v1?f=<fp>&t=<token>&p=<port>&a=<ipv4-list>&n=<name>&e=<expires>
ztransfer://hotspot/v1?h=<pc-or-phone>&s=<ssid>&k=<passphrase>&f=<fp>&t=<token>&p=<port>&e=<expires>
```

- `f` 是电脑证书 DER 的 SHA-256 指纹，`t` 是随机单次凭据，两者均使用 64 位十六进制文本。`p` 为实际监听端口，`e` 为 Unix 秒。普通码的 `a` 是以逗号分隔的候选地址，`n` 是百分号编码的名称预览。生成器允许截短预览，最终名称来自认证响应。
- 热点码约 5 分钟内有效，省略换网前的 IP。`h=pc` 表示电脑创建临时无线组，手机确认加入。`h=phone` 表示手机扫码后确认建组。电脑在用户选择自动加入后查找并复核本次热点，手动路径则在建组后另行确认。两种方式都要核验应用身份。`s` 为本次组名，`k` 为随机入网密码。不得记录、上传或长期保存二维码、密码、会话秘密或令牌。
- 手机作为接收方时先核对当前网络名称，使用入网后得到的本地地址和网关作为候选。电脑作为接收方时，Windows 仅在取得明确的新 Wi-Fi 租约后，向符合约束的 DHCP 服务器定向发送地址提示。使用默认 UDP 端口 47442，格式为 5 字节 `ZTH1\0` 与 32 字节认证码。认证输入包含用途、服务端口和双方 IPv4 地址。手机在本次确认流程中短时接收，按租约子网及源地址核对。当前提示仅处理同一私网 /24 内的候选。可回退到近期发现或重新生成普通码。
- 允许无线接入、设备配对和接受文件是三步独立操作。普通码补扫须与当前热点会话中的电脑指纹相同。成功、主动结束或过期后旧凭据不得再次用于新配对。无线适配失败时，用户可在系统设置手动建网，再用同网普通码。

## 同网发现

为兼容单向收到组播的环境，可向直接相连的局域网来源返回一次带 `reply: true` 的信标。缺失该字段等同于 `false`。只向固定发现端口回复，不向广播地址、非直连地址或应答包再次回复。每个来源 8 秒内至多一次，在此时间窗内最多记录 32 个来源。仍沿用当前可见性与信任判断，发现消息不授予文件访问权。

普通发现使用 UDP 多播 `239.255.77.84:47442` 和接口定向广播。`everyone` 包含临时 ID、名称和端口。`trusted_only` 省略名称，使用轮换的信任标签，无标签则不发。`invisible` 不发送常规发现信标。显式扫码可单独发起。测试时 `discovery_port=0` 将应用测试端限制在回环地址，禁用局域网发现。

## 连接、配对和授权

HTTP/1.1 在 TLS 1.3 上运行，设备提供各自证书。未配对连接只可使用配对路由。普通业务要求连接上的证书指纹已在本机配对记录中。请求从回传通道进入时禁用配对路由。网络切换时只能更新地址，不能替换任务身份。

所有下列路径以 `/api/v1` 开头。控制消息使用 JSON，数据块和包使用二进制。具体字段按 [protocol.rs](../core/ztransfer-core/src/protocol.rs)、[qr_pair.rs](../core/ztransfer-core/src/qr_pair.rs) 和 [pake.rs](../core/ztransfer-core/src/pake.rs) 序列化。

| 请求 | 处理方式 |
| --- | --- |
| `POST /pair/qr` | 客户端先核对码中的证书，提交 `token_hex`、发起方名称和信任选项。服务端验证有效期、凭据和当前会话，返回会话与响应方身份 |
| `POST /pair/start` | 开始六位码 SPAKE2 配对，发送首条消息与传输预览 |
| `POST /pair/{session_id}/poll` | 获取待确认或终态，以及可用的确认材料 |
| `POST /pair/{session_id}/finish` | 交换绑定双方证书指纹的确认结果。六位码有效期上限 120 秒，尝试上限 5 次 |
| `POST /pair/{session_id}/cancel` | 发起方撤回待确认会话 |
| `GET /health` | 已配对设备获取协议版本、设备指纹和可用状态 |

需要任务授权的请求使用 `X-ZTransfer-Auth`，值为 `v1.<expires_at_unix>.<hex_mac>`。HMAC-SHA256 使用配对会话秘密，将任务 ID、发送方和接收方指纹、传输方向和过期时间绑定。精确编码见 [crypto.rs](../core/ztransfer-core/src/crypto.rs) 的 `issue_transfer_token`。任务重试可重新颁发短期授权。令牌不能改作另一设备、任务或方向使用。

在某些网络上，电脑无法按手机公布的地址主动拨号。手机主动建立的另一路 TLS 连接可通过 ALPN `ztransfer-return/1` 承载反向 HTTP 请求。每条连接单独认证，第二条还要绑定同组标识。只有发起连接的一方能增加这条通道。可用通道不足时退到单路。该机制不转发任意地址，不改变 TLS 身份，不绕过系统网络策略。见 [server/links.rs](../core/ztransfer-core/src/server/links.rs)。

## 单文件上传与恢复

| 请求 | 关键字段和约束 |
| --- | --- |
| `POST /transfers/propose` | `protocol_version`、`transfer_id`、`direction`、`manifest`、`conflict_policy`，目录成员另带 `batch_id`。返回是否接受、块大小、已提交索引和字节数、摘要信息或完成回执 |
| `GET /transfers/{id}/status` | 限原发送方查询接收端记录，包含源版本、已提交进度和可用的完成回执 |
| `PUT /transfers/{id}/chunks/{index}` | 上传一个零基索引的数据块。回执给出 `committed`、`already_committed` 和接收端累计确认的原始字节数 |
| `POST /transfers/{id}/finalize` | 提交 `expected_size_bytes` 和 `expected_file_sha256`。接收端检查所有块、临时文件长度和整文件 SHA-256，再发布并记入完成回执 |
| `POST /transfers/{id}/cancel` | `discard_partial=false` 保留可恢复记录。可选 `source_changed` 仅标记源变化。显式丢弃也只能处理已核对归属的未完成部分 |

大小和偏移使用 64 位整数，持久化须适配 SQLite 有符号范围。默认块 8 MiB，允许 4 KiB 到 32 MiB。末块使用实际剩余长度，空文件为零块。任务 ID 仅用 ASCII 字母、数字、下划线和短横线，最长 128 字节。

清单包含相对路径、长度、修改时间、块大小、总块数、首尾各最多 1 MiB 的摘要与 `file_version_hash`。后者按 `FileManifest::compute_version_hash` 的域标识、整数小端编码和摘要文本计算。它只用于快速定位版本。最后仍核验全部文件数据。

分块请求的 `X-ZTransfer-Offset` 为原始偏移，`X-ZTransfer-Length` 为线上字节数，`X-ZTransfer-Raw-Length` 为原始长度，`X-ZTransfer-Chunk-Sha256` 针对未压缩数据，`X-ZTransfer-File-Version-Hash` 对应清单版本。`X-ZTransfer-Compression` 可取 `none` 或 `zstd`，缺省按原始数据处理。解压必须符合预期长度。发送侧可跳过已压缩格式，其他内容尝试 Zstd 级别 1，按压缩比和观测速率自动退回原始数据。

### 回执和故障处理

- 已提交的同索引同摘要请求可重复确认，摘要冲突时不覆盖。写入顺序为验证任务和分块、检查临时文件归属、写数据、同步数据、提交 SQLite 事务、返回确认。并行块可乱序完成，不能把多条累计回执相加。
- 恢复时接收方回读并校验每个已登记块。移除缺失或损坏的回执后，只补传缺口。新版在 `committed_chunks` 的升序索引上返回 `committed_set_sha256`，按 `ResumeDigest` 对每个小端索引及其摘要文本依次计算。旧端仅提供 `committed_sample_hashes` 时回退到样本核对。最终全文件校验始终执行。
- 发送方可在接收方核对期间提前计算本地连续前缀。只在双方清单和已提交块范围吻合时复用这部分计算，仍须核对全部已提交块的汇总摘要和累计字节数。稀疏回执、进度回退、旧格式和特殊顺序走通用路径。界面检查点不能作为跳块依据。
- 交付按 `rename` 自动避让重名或按 `reject` 拒绝。无法原子移动时，使用独占创建、写入同步和目的文件回读校验。发布意图与目标身份可用于处理移动后崩溃。回执丢失时先核对原任务完成状态，避免生成第二份成品。

## 批量、目录和拉取

- `POST /batches/propose` 提交批次 ID、顶层目录、空目录、文件数、总字节数、包数和 `plan`。当前接收端要求计划列出大文件与每个小文件包的成员，字段为 `path`、`bytes`、`modified`。批次 ID 最长 100 字节，上限 100000 个文件与 50000 个空目录。拒绝目录逃逸、链接、名称冲突和清单外成员。大文件沿用单文件路由，授权绑定到父批次。
- `PUT /batches/{id}/bundles/{index}` 上传小文件包。每个文件小于 1 MiB，每包不超过 500 个文件，文件内容总量不超过 8 MiB，另计路径和头部。未压缩格式以 `ZTFB\x01` 和小端 u32 文件数开头。每项依次为小端 u32 路径长度、UTF-8 路径、小端 u64 文件长度、32 字节 SHA-256 和文件内容。组内写入进度不能替代整包持久化回执。
- `POST /batches/{id}/cancel` 暂停或显式丢弃未完成部分。已交付的成员与不属于此任务的文件保留。
- 兼容拉取流程使用 `GET /offers`、`POST /offers/{id}/respond`、`GET /offers/{id}/chunks/{index}`、`POST /offers/{id}/complete`。接收方完成后提交 `final_sha256` 和 `bytes_verified`。拉取和普通上传共享本地分块持久化约束。

## 错误和复验

错误响应含 `error_code`、`message`、`recoverable`。空间错误可能附带 `storage.needed_bytes` 和 `storage.available_bytes`。判断分支应读取稳定字段，避免匹配界面文案。

| HTTP | 错误码 |
| --- | --- |
| 400 | `INVALID_PATH`、`INVALID_CHUNK_BOUNDS` |
| 401、403、404 | 分别为 `AUTH_INVALID_OR_EXPIRED`、`TRANSFER_REJECTED`、`TRANSFER_NOT_FOUND` |
| 409 | `SOURCE_FILE_CHANGED`、`CHUNK_CONFLICT`、`TEMP_FILE_CORRUPTED`、`INVALID_STATE` |
| 422、507、500 | 分别为 `CHECKSUM_MISMATCH`、`INSUFFICIENT_STORAGE`、`INTERNAL_ERROR` |

可运行 [Windows 回归脚本](../scripts/verify-windows.ps1)、[续传对照](../scripts/bench-resume.py) 及 [DevEco 验证入口](../scripts/verify-emulator.py)。回环或模拟无线环境的结果不能证明实体网卡能建组，实际验收见[真机测试计划](real-device-test-plan.md)。
