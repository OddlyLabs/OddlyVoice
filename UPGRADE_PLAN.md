# OddlyVoice 代码审查与升级计划

> 审查基准：2026-12-23 当前工作区。本文含插件索引的本地文件读取路径等未修复安全问题；修复前请勿直接发布到公开仓库或作为公开安全公告。

## 本轮进度更新（2026-12-23 ~ 2026-12-24）

- 发布版已具备持久诊断日志、大小轮换和脱敏后的 panic 相对文件路径/行列记录。更新检查、下载和应用失败现在也写入固定诊断事件。
- 远程插件目录与清单的 `url` 均已拒绝文件 URI、盘符、UNC 路径与相对路径越界（`..`），禁止远程 HTTPS 源引用或重定向到本机回环 HTTP 服务；本机开发源仍可直接访问回环 HTTP。
- 插件图标已升级为清单必填内嵌单色 SVG（`iconSvg`，≤ 16 KB，经宿主严格安全清洗并以内容哈希注册到内存资源源，由 GPUI 按当前主题主色原生矢量渲染），彻底移除远程 PNG 下载与磁盘图标缓存，不在应用仓库内置第三方品牌图。
- 更新签名密钥、Controller panic 清理、剪贴板隐私、更新失败回滚和真实音频链路回归仍是后续工作。本段记录阶段进度，不代表升级计划整体完成（下方历史正文保留为原始审查基线）。

## 0. 执行摘要

项目采用 Rust 2024 workspace，核心链路（全局热键、录音/重采样、插件识别、候选融合、文本上屏、GPUI 设置与托盘）已有较多边界保护和单元测试。最值得优先处理的是远程插件索引的本地路径信任边界、更新包缺少独立签名、控制器 panic 后全局热键状态遗留，以及缺少可供 release 构建使用的持久诊断日志。

| 排序 | ID | 优先级 | 当前问题 | 主要位置 | 估算 |
|---|---|---|---|---|---|
| 1 | S1 | P1 | 远程索引条目可指向 `file://` / 本地路径，触发本地读取与 UNC 访问 | [registry.rs:159](crates/core/src/plugin/registry.rs:159) | M |
| 2 | S2 | P1 | 更新 SHA 来自同一清单源，不能证明发布者身份 | [updater.rs:428](crates/app/src/updater.rs:428) | L |
| 3 | R1 | P1 | Controller 后台任务 panic 无监督，热键状态可能永久残留 | [controller/mod.rs:138](crates/app/src/controller/mod.rs:138) | M |
| 4 | R2 | P1 | Release 隐藏 stderr，缺少持久日志与 panic 诊断 | [main.rs:1](crates/app/src/main.rs:1) | M |
| 5 | R3 | P2 | 候选面板的数字/特殊键拦截发生在暂停判断之前 | [hotkey.rs:243](crates/app/src/hotkey.rs:243) | S |
| 6 | R4 | P2 | 快速开始/停止时可能跳过音量恢复 | [win.rs:914](crates/platform/src/win.rs:914) | S |
| 7 | R5 | P2 | 更新脚本等待超时仍继续替换；启动后无健康检查，且下次启动删除备份 | [updater.rs:158](crates/app/src/updater.rs:158) | M |
| 8 | R6 | P2 | WebSocket 音频发送失败可能被吞掉并返回截断结果 | [transports.rs:747](crates/core/src/plugin/transports.rs:747) | M |
| 9 | S3 | P2 | HTTP 错误可能包含含查询参数的完整 URL | [transports.rs:591](crates/core/src/plugin/transports.rs:591) | S |
| 10 | S4 | P2 | 识别文本写入剪贴板历史/云剪贴板，恢复时仅覆盖文本与图片 | [win.rs:548](crates/platform/src/win.rs:548) | M |

**优先级**：P0 为开展升级前置条件；P1 为近期必须处理；P2 为计划内可靠性/隐私改进；P3 为低风险维护和体验优化。**工时**按单工程师日估算：S ≤0.5 天、M 1–3 天、L >3 天；不含代码签名证书采购、合规审批及跨团队排期。

### 已确认的近期改进（应保留并回归验证）

近期工作区已包含若干旧扫描记录之后的修复：`Typer` 记录并复核窗口/焦点，避免切换应用后误删文本（[platform/lib.rs:195](crates/platform/src/lib.rs:195)）；较新版本更新要求清单提供 SHA-256（[updater.rs:463](crates/app/src/updater.rs:463)）；插件卸载错误不再静默吞掉（[registry.rs:611](crates/core/src/plugin/registry.rs:611)）；已加入 Windows workspace check 与 tag 发布流程（[rust-ci.yml](.github/workflows/rust-ci.yml)、[windows-release.yml](.github/workflows/windows-release.yml)）。以下不把这些已修复项列作待修缺陷。

## 1. 范围、方法与限制

- 审查范围：`crates/` 下约 29,840 行 Rust（包含 app/core/platform）、Cargo manifests/lockfile、Windows 构建脚本与 GitHub Actions；针对主链路及 19 个含测试的 Rust 文件做静态检查。
- 审查方式：追踪入口、状态变更、异步任务、文件/网络边界、平台调用、错误路径及已有测试；没有改动现有源码。
- **没有运行** `cargo check`、`cargo test`、fmt、clippy 或真实 Windows GUI 回归；下面是静态审查结论，不代表动态验证结果。
- 当前目录 `C:\DEV\OddlyVoice` 不是 Git 工作树。不能确认它是否是规范仓库的导出副本；在任何批量修改前，先确认 canonical remote、分支和可回滚基线，不要在不清楚来源时直接 `git init`。
- 未逐行审计 `vendor/qoder-design-gpui` 及第三方外部插件的全部代码与文档内容；文档中的范围不等同第三方依赖或供应链认证。

## 2. 架构与值得保留的实现

```mermaid
flowchart LR
  H[Windows 全局键鼠钩子] --> C[Controller / Session 状态机]
  A[CPAL 录音] --> D[下混与重采样 / 20ms 帧]
  D --> C
  C --> P[OVPP 插件运行时]
  P --> T[HTTP / WebSocket / Wyoming / 系统语音]
  T --> F[LLM 融合或候选选择]
  F --> O[受焦点检查的流式输入 / 剪贴板粘贴]
  C --> U[UI 事件 / GPUI HUD、设置、候选面板]
  U --> S[合并写入设置 / DPAPI]
```

当前值得保留的设计：插件 URL/域名约束与 `localExec` 显式授权、插件文件哈希变化时撤销本地执行授权、模板单次插值、HTTP/字体响应大小上限、字体 ZIP 目录/魔数/CRC 检查、设置后台合并写入、原子文件替换、UI 高频事件批处理、录音会话 generation token 防过期结果，以及有覆盖面的控制器/插件/音频单元测试。后续改动应先补测试再重构这些边界。

## 3. 问题清单与修复建议

### 3.1 安全、隐私与数据保护

- **S1 — P1 / M / 高置信度：远程插件索引可引导本地文件读取。** [`resolve_remote_index_entry_urls`](crates/core/src/plugin/registry.rs:159) 对显式 `file://` 保持原样，且其它绝对/盘符输入也没有在远程来源边界统一拒绝；[`preview_url`](crates/core/src/plugin/registry.rs:459) 先尝试解析本地路径，再做远程 URL 校验。远程 index 可借此触发本地文件读取，`file://host/share` 还可能让 Windows 访问 UNC/SMB。修复应让“远程来源条目”只能是 HTTPS（或明确允许的 loopback 测试地址），不能退化为文件路径；把用户显式本地导入与远程 index 来源分开表示，不能靠字符串猜来源。单测覆盖 `file://server/share`、`\\server\share`、`C:\...`、相对路径及正常 HTTPS；加本地 HTTP 假服务集成测试。
- **S2 — P1 / L / 高置信度：更新包只有同源哈希，没有发布者真实性。** 当前新版本清单必须给出 SHA-256（[`fetch_latest`](crates/app/src/updater.rs:428)），下载后也会核对，但若 release/清单发布凭据或 CDN 被攻陷，攻击者可同时替换 EXE 与哈希。增加强制数字签名：可用固定发布公钥验证 minisign/Ed25519 签名，或对 Windows EXE 用 `WinVerifyTrust` 校验固定发布者；设计密钥轮换、失效与版本回滚策略。哈希保留用于传输完整性，不能代替签名。
- **S3 — P2 / S / 高置信度：请求错误可能泄露 URL 查询参数。** reqwest 错误格式可能包含完整 URL；插件请求路径最后使用通用上下文包装（[`transports.rs:591`](crates/core/src/plugin/transports.rs:591)），LLM 请求也直接格式化错误（[`llm.rs:473`](crates/core/src/llm.rs:473)）。在向用户展示/记录前调用 `without_url()` 或统一脱敏；测试 URL 中含 `?token=...` 时错误文本不出现参数。不能为避免泄露而丢掉状态码、错误类别和可诊断主机名。
- **S4 — P2 / M / 中置信度：识别结果可能进入 Windows 剪贴板历史与跨设备同步。** [`paste_checked`](crates/platform/src/win.rs:548) 最终调用普通 `arboard` 文本设置；剪贴板快照只保留文本或图片，恢复延迟固定。评估锁定的 arboard 3.7.0 Windows 扩展，写入前声明不进入历史/云同步；对不支持标记的系统说明降级语义。测试保存/恢复顺序、序列号变化及其它进程更新剪贴板时不覆盖新内容。
- **S5 — P3 / S / 中置信度：模板值用于 URL 时未作 URL 组件编码。** [`template.rs:6`](crates/core/src/plugin/template.rs:6) 做单遍插值，能防二次展开，但 `language={{config.language}}` 等值若含空格、`&`、`#` 会改变 URL 语义。引入明确的 URL query/path 参数编码方式或在 manifest schema 中按目标字段编码；不要对 headers、JSON、命令参数一概做 URL encode。
- **S6 — P2 / M / 高置信度：DPAPI 解密失败变成空字符串，后续保存会覆盖密钥。** [`win.rs:1140`](crates/platform/src/win.rs:1140) 在 base64/DPAPI 失败时返回空串，设置加载再把它当真实值（[`settings.rs:428`](crates/app/src/settings.rs:428)）。将解密结果改为可区分成功、未加密旧值、解密失败的类型；失败时保留原密文或进入恢复状态，禁止下一次保存静默清空；涵盖损坏密文、换 Windows 用户/机器与旧明文迁移测试。

### 3.2 可靠性、故障恢复与 UI 阻塞

- **R1 — P1 / M / 高置信度：Controller panic 不会被观察或清理。** [`Controller::spawn`](crates/app/src/controller/mod.rs:83) 使用无监督 `tokio::spawn`；run loop 没有 `JoinHandle` 监控/恢复，也没有 panic 时复位全局状态的 guard。若任务 panic，录音、候选面板标记或音量 duck 状态可能停留，尤其 [`hotkey::handle`](crates/app/src/hotkey.rs:243) 仍可能拦截按键。加入 Controller 退出/Drop 清理 guard（先停止录音、清除 `picking`、恢复音量、使 generation 失效），由 supervisor 捕获 JoinError、报告可恢复故障并避免无界重启；对 panic/正常关闭/重复退出做测试。
- **R2 — P1 / M / 高置信度：Release 诊断不可见。** Windows Release 声明 `windows_subsystem = "windows"`（[`main.rs:1`](crates/app/src/main.rs:1)），日志主要是 `eprintln!`，在 GUI 启动时没有控制台，项目也未接入 `tracing`/持久日志。接入带滚动/大小上限的日志到 `%LOCALAPPDATA%\\OddlyVoice\\logs`，加入 panic hook 和诊断导出；对 API key、Cookie、完整 URL/query、识别原文做默认脱敏。日志初始化失败不得阻止主程序启动。
- **R3 — P2 / S / 高置信度：暂停时候选热键仍可能被吞。** picking 特殊键处理在暂停判断之前（[`hotkey.rs:243`](crates/app/src/hotkey.rs:243)、:262），暂停时若候选面板状态未同步清除，数字、Enter、Esc、方向键仍会被 hook 捕获。明确 pause 的状态语义：进入暂停时关闭候选拦截并清理已 swallow 键；恢复时按当前 session 重建。测试暂停前后 key down/up 配对，不得吞 Alt+Tab/Ctrl+Shift+Esc。
- **R4 — P2 / S / 高置信度：音量恢复存在发送/执行竞态。** `volume_restore()` 先读取 `VOLUME_DUCKED` 再决定是否排入 Restore（[`win.rs:914`](crates/platform/src/win.rs:914)），而该标志只在 duck 工作线程成功后设置；录音很快停止时 Restore 会被跳过，系统音量可持续偏低。改为无条件按序发送 Restore（工作线程无保存状态时安全 no-op），并使 Duck/Restore 命令串行；如果用户在录音期间主动调整音量，不应在退出时覆盖用户新值。
- **R5 — P2 / M / 高置信度：自更新超时与回滚不完整。** PowerShell 最多等待旧 PID 20 秒后仍继续替换（[`updater.rs:782`](crates/app/src/updater.rs:782)）；替换成功后无新进程健康确认，启动清理会删除 `.old`（[`updater.rs:158`](crates/app/src/updater.rs:158)）。超时必须失败退出，替换后以启动握手/健康标记确认成功，失败则回滚；只在新版本稳定运行一段时间后删备份。对旧进程仍存活、文件锁、损坏 EXE、新进程启动崩溃、重复启动逐项做隔离目录测试。
- **R6 — P2 / M / 高置信度：WS 发送失败可能被当成正常结束。** 音频发送任务遇到发送错误只置 `sender_done` 并 return（[`transports.rs:747`](crates/core/src/plugin/transports.rs:747)）；尾帧与 end message 的发送错误也被忽略（:754–765）。把错误经 join/result 通道传回主接收循环，取消读任务并返回明确错误，禁止把不完整识别当成功；测试中途断开、尾帧失败和服务端正常关闭。
- **R7 — P2 / M / 中置信度：大录音上传可能超过固定请求时限或耗尽内存。** OpenAI HTTP 路径先汇集 WAV 再一次请求，整个 request timeout 固定 30 秒（[`transports.rs:533`](crates/core/src/plugin/transports.rs:533)、:553–579），manifest 没有按服务设置时限/音频上限。定义最大录音时长/音频字节、可配置传输 timeout 和 UI 反馈；检查长录音上传与慢速网络。不要只放宽全局 timeout 而不设资源上限。
- **R8 — P2 / M / 高置信度：全局钩子安装失败无提示/恢复。** `SetWindowsHookExW(...).ok()`（[`win.rs:268`](crates/platform/src/win.rs:268)）把安装错误转为空值；消息循环仍在运行，因此线程存活不代表键盘 hook 已安装。安装失败要写诊断并给用户状态；在 suspend/resume 或 session unlock 检查 hook 实际健康并重装；区分“线程已启动”与“键盘 hook 已挂载”，避免错误显示为正常。
- **R9 — P2 / M / 中置信度：MSAA STA 调用卡住会永久堵塞唯一 worker。** [`caret()`](crates/platform/src/win.rs:756) 调用方只等 140ms（:788），但 COM 工作线程中的外部调用可能无限阻塞，后续所有 caret 查询都会排队失败。给请求设期限/隔离 worker，超时后允许重建 STA；加挂起 COM provider 的可控测试，确保全局 hook 线程不等待它。
- **R10 — P2 / M / 中置信度：关闭 stdio 插件未必结束孙进程。** child 使用 `kill_on_drop(true)`（[`transports.rs:166`](crates/core/src/plugin/transports.rs:166)），只覆盖直接子进程。Windows 用 Job Object + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，spawn 后立即加入 job；对启动失败、正常结束、取消与崩溃测试，避免遗留外部转码/桥接进程。
- **R11 — P2 / M / 中置信度：插件注册表没有统一串行化及重复 ID 策略。** [`load_all_plugins`](crates/core/src/plugin/registry.rs:202) 将文件逐个追加，未对用户文件 ID 去重；`install_plugin` 对 manifest 与 registry 元数据分开写（:572），并发读改写可互相覆盖、部分失败可留下不一致状态。用单一 registry 锁/事务式写入，按 ID 明确拒绝重复并提供修复策略；对重名、并发安装/卸载、metadata 写失败测试。
- **R12 — P2 / S / 高置信度：部分本地 I/O 仍在 UI 线程同步执行。** 确认安装插件直接落盘（[`ui/mod.rs:481`](crates/app/src/ui/mod.rs:481)），应用更新时同步校验 EXE 并计算 SHA（[`updater.rs:728`](crates/app/src/updater.rs:728)）。迁移到 `spawn_blocking`/后台任务，UI 期间显示不可重复操作状态；验证慢盘/大文件时窗口仍响应、取消或失败时状态能恢复。批量 index 安装已有后台任务（[`ui/mod.rs:475`](crates/app/src/ui/mod.rs:475)），无需重复列为缺陷。
- **R13 — P2 / M / 高置信度：LLM 错误响应先无界读入内存。** [`llm.rs:477`](crates/core/src/llm.rs:477) 调 `resp.text()` 后才截短展示内容。改为有上限的流式读取，保留状态码和限长片段；对超大、非 UTF-8 与错误 JSON 响应测试。另有 `</candidates>` 大小写敏感清理（[`llm.rs:281`](crates/core/src/llm.rs:281)），作为 P3 兼容性问题处理。

### 3.3 性能、体验与维护性

- **F1 — P2 / S / 高置信度：下载进度每 150ms 触发托盘菜单重建。** 下载器每 150ms 发布进度（[`updater.rs:649`](crates/app/src/updater.rs:649)），每条 `UpdateStatus` 都执行 [`refresh_tray`](crates/app/src/ui/mod.rs:849)；托盘线程虽合并队列，但仍会频繁构造完整菜单（[`tray.rs:156`](crates/app/src/tray.rs:156)）。将托盘更新节流到 1–2Hz 或只在菜单内容发生可见变化时刷新；HUD 下载进度仍可维持更高频率。
- **F2 — P3 / M / 中置信度：重采样热路径持续创建 frame Arc，处理错误被静默忽略。** [`Framer::push_each`](crates/core/src/audio.rs:48) 每 20ms 建新帧（:74），rubato 每次 `process` 有临时分配且错误只被忽略（:62、:95）。量测后可改复用缓冲/池化，并把重采样错误传到录音状态；优先保证线程安全和音频不丢失，不为微小分配引入复杂锁。
- **F3 — P3 / S / 高置信度：低层键盘 hook 仍为可打印键分配 String。** [`ll_kb_proc`](crates/platform/src/win.rs:170) 在普通首次 keydown 生成 `String`（:189–202）。评估改用 `Option<char>` 或只在 UI 需要显示键名时转换；先用基准确认收益，不能延长 hook 回调时间。
- **F4 — P3 / S / 高置信度：监听/等待 HUD 持续请求显示器刷新。** [`hud.rs:174`](crates/app/src/ui/hud.rs:174) 在 Listen/Wait 状态每帧请求 redraw。将呼吸动画控制在适当刷新率、用动画完成/定时器触发更新；检查低功耗、高刷新率屏幕和 reduced-motion 模式。
- **F5 — P3 / M / 中置信度：部分启动工作仍同步发生在 UI 初始化路径。** [`main.rs:49`](crates/app/src/main.rs:49) 同步读插件和设置，随后 `fonts::init` 初始化系统字体/活动字体（:53）。将磁盘/字体枚举放入后台并分阶段呈现 UI。系统语音语言枚举已变为打开对应配置时才懒加载（[`settings.rs:515`](crates/app/src/ui/settings.rs:515)），不再当作启动必改项。
- **F6 — P3 / M / 高置信度：LLM 流式状态重复发送完整累积文本。** 上游 [`consume_sse_line`](crates/core/src/llm.rs:409) 每收到一个片段都将完整 `full` 传给 callback（:433–438），[`post_process.rs`](crates/app/src/controller/post_process.rs:121) 再复制成 String 发入 controller；controller 每次替换完整结果（[`controller/mod.rs:307`](crates/app/src/controller/mod.rs:307)）。改为增量片段并由 UI/controller 拼接，或用有界频率的共享快照；保证断线重绘仍可恢复完整结果并测试中文跨 SSE 分片。
- **F7 — P3 / S / 中置信度：每次候选选择都保存整个设置快照。** [`pick.rs:233`](crates/app/src/controller/pick.rs:233) 更新 `last_pick` 并调用设置保存；writer 虽合并积压保存（[`settings.rs:367`](crates/app/src/settings.rs:367)），间隔足够的连续选择仍会重复序列化/加密/落盘。可对非敏感统计做 debounce，退出和显式设置变更继续 flush。
- **M1 — P3 / M / 高置信度：传输函数参数过多、重连与行收尾逻辑重复。** [`transports.rs:533`](crates/core/src/plugin/transports.rs:533) 等多处使用 `too_many_arguments` 豁免，WebSocket 发送/重连分支重复；Controller 的 compare/pick 行定稿也重复。先抽 `TransportRequest`/`WsSession` 类型和共用 finalizer，保持传输行为不变并用现有集成测试守护。
- **M2 — P3 / L / 中置信度：Controller 集中太多状态职责。** [`controller/mod.rs`](crates/app/src/controller/mod.rs) 超过 2,200 行且持有录音、候选、计时器、设置与 UI 通道等状态。按 session 生命周期拆分，不建议一次性重写；每次只搬一个边界并维持 generation/取消语义。
- **M3 — P3 / S / 中置信度：平台支持边界不清。** Windows 是完整实现；macOS 使用 `mac.rs`（[`platform/mac.rs`](crates/platform/src/mac.rs)）的大量 stub，Linux 也复用同一 stub（[`platform/lib.rs:3`](crates/platform/src/lib.rs:3)），例如 paste stub 回报 Pasted 但没有粘贴。公开明确“Windows 支持 / 其它平台实验性”或制定真实移植范围；不要把 stub 成功当作能力可用。
- **M4 — P3 / S / 高置信度：超时、帧大小、音量和动画阈值等数字散落。** 将稳定的产品策略集中到有单位的命名常量/配置，注释哪些是协议硬约束、哪些可调；避免为了“清理 magic numbers”把简单常量过度抽象。
- **M5 — P3 / S / 中置信度：`needs_login` 混合显式字段、描述文字与硬编码 ID。** [`manifest.rs:307`](crates/core/src/plugin/manifest.rs:307) 和 index entry 版本的启发规则不完全一致。以 manifest 的 `requiresLogin` 为权威，旧版兼容映射集中管理并有迁移期限；不要解析任意描述文本作为安全判断。

## 4. 工程与工具链现状

- **E0 — P0 / S：先确认版本控制基线。** 当前目录不是 Git 工作树。核对是否应从规范仓库 clone/恢复；确认源码、发行脚本和工作区改动都能追溯与回滚后再启动升级。此项不是建议盲目初始化仓库。
- **E1 — P1 / M：扩展已有 CI，而不是重建 CI。** 当前 Windows CI 只跑 `cargo check --locked --workspace --all-targets --features oddly-voice/screenshots`（[`rust-ci.yml:52`](.github/workflows/rust-ci.yml:52)）。工具链 profile 是 minimal（[`rust-toolchain.toml`](rust-toolchain.toml)）。在固定 Rust 1.100.1 下安装 `rustfmt`、`clippy` 并加入 `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets --all-features -- -D warnings`、`cargo test --locked --workspace`；再加 `cargo deny check`/`cargo audit`（按 Windows 目标依赖排除项审阅结果配置）。保持 Windows runner，确认 screenshot feature 的检查开销。
- **E2 — P1 / L：将 tag 发布流水线升级为可验证的供应链。** 现有 release workflow 已校验 tag/版本并生成 EXE 与带 SHA 清单（[`windows-release.yml`](.github/workflows/windows-release.yml)、[`build-single-exe.ps1:27`](scripts/build-single-exe.ps1:27)），但无代码签名/独立签名。接入安全存放的签名密钥、签署产物、生成签名清单、在客户端强制验证；配置密钥轮换、审计和发布权限最小化。
- **E3 — P2 / M：统一 workspace 依赖与 lint 规则。** root Cargo.toml 尚无 `[workspace.dependencies]`/`[workspace.lints]`，tokio、serde、reqwest、windows 等在 crate manifest 重复声明。逐项核对 feature union 后集中版本/lints；评估 resolver 3、`rust-version` 与 release 符号档案前先确认 GPUI/目标平台兼容。
- **E4 — P1 / M：补关键边界回归用例。** 新增远程索引拒绝本地路径、更新签名/回滚、Controller panic 清理、暂停时 hook 不吞键、音量 Duck/Restore 竞态、WS 断连不返回成功、DPAPI 解密失败不清空、焦点切换 Typer 保持安全等测试；UI/Windows API 用可注入 fake 或隔离测试进程，不依赖真实麦克风和公网。
- **E5 — P3 / M：补使用者与安全维护文档。** 已有 [`BUILDING.md`](BUILDING.md) 和插件开发文档；建议增加面向用户的 README、SECURITY.md（报告渠道与支持版本）、CHANGELOG、更新签名公钥/轮换说明及隐私/日志字段策略。
- **E6 — P3 / S：评估 Windows 资源构建器与版本元数据。** app build 使用 `winres = 0.1`（[`crates/app/Cargo.toml:40`](crates/app/Cargo.toml:40)），当前写入 ProductName/FileDescription（[`build.rs`](crates/app/build.rs)）。先核对 crate 维护状态/兼容性，再考虑 `winresource` 或 `embed-resource`，同时补 FileVersion、ProductVersion、CompanyName 并验证签名后属性。

## 5. 分阶段升级路线

按单人估算总量约 27–49 人日（约 5–10 周），含回归测试；证书采购、签名服务审批和第三方审核另计。阶段 0 是硬前置；阶段 1 的 S1/R1/R2 建议优先交付；每个阶段独立提交和回滚，不把安全修复与依赖大升级塞进同一改动。

| 阶段 | 目标 | 主要项 | 工时 | 前置/完成条件 |
|---|---|---|---:|---|
| 0 | 基线与可回滚 | E0、E1 基本检查、现有用例基线 | 1–2d | 确认规范 Git checkout；CI 有可复现绿灯 |
| 1 | 高风险边界快修 | S1、R1、R2、R3、R4、S3；E4 第一批 | 4–6d | P0 完成；远程输入与 panic 清理测试通过 |
| 2 | 诊断与稳态可靠性 | R2（日志）、R6–R13、S4、S6；E4 | 5–8d | 阶段 1 合并；故障可观察且资源有界 |
| 3 | 更新链路可信与回滚 | S2、R5、E2 | 5–10d | 发布签名方案/key custody 获批；旧版兼容策略明确 |
| 4 | 体验与性能 | F1–F7 | 3–5d | 有可比较基准；安全边界不回退 |
| 5 | 结构整理与平台策略 | M1–M5、E5–E6 | 5–10d | 核心回归测试稳定；小步拆分、可独立回滚 |
| 6 | 依赖与工具链升级 | 逐项升级直接依赖、锁文件 | 4–8d | CI 扩充完成；按 crate/风险拆 PR，所有 target 通过 |

### 阶段 0 — 建立可信基线

1. 由维护者确认当前 `C:\DEV\OddlyVoice` 是否为规范仓库的工作副本。若是导出目录，先从 canonical 仓库建立分支/备份；避免在来源不明的工作区上做不可追溯的大改。
2. 固定 Rust 1.100.1，安装 `rustfmt`、`clippy`；先跑 fmt、现有 `cargo check --locked --workspace --all-targets --features oddly-voice/screenshots` 与 `cargo test --locked --workspace`，保存基线日志/测试结果。当前本轮没有运行这些命令。
3. CI 先加 fmt、clippy、test，不改变发布行为；审阅 warning 后分批启用 `-D warnings`。建立 `cargo-deny`/`cargo-audit` 报告与许可证/漏洞例外登记，避免一次性把历史 warning 当作本次业务回归。

### 阶段 1 — 远程输入与状态清理

1. 修 S1：对远程 index 来源做来源感知解析，拒绝 `file:`、盘符、UNC、绝对本地路径及重定向到不允许 scheme 的目标；单元测试和本地 fake server 都不得触碰真实用户文件/网络凭据。
2. 修 R1/R3：Controller 生命周期增加可测试的清理守卫和 supervisor；暂停时撤销候选按键吞键状态，保证每个吞掉的 keydown 都有一致 keyup 清理；覆盖 session 被取消、任务 panic、UI 关闭。
3. 修 R4/S3：音量恢复作为有序命令始终入队；网络错误统一 URL 脱敏。为 S4 先验证剪贴板标记 API，再按系统能力做安全降级。
4. 阶段验收：远程索引的本地路径测试全部拒绝；panic 后可以重新录音、候选数字不影响暂停状态、音量在快速 start/stop 后恢复；敏感 query 不出现在错误 UI/日志中。

### 阶段 2 — 可观测、可恢复、有界

1. 先交付 R2：日志轮换、panic hook、诊断导出、脱敏规则和日志级别；用错误注入确认 Release GUI 模式也能定位问题。
2. 接着修 R8/R9/R10：钩子安装错误可见并可恢复；MSAA 超时不堵死唯一 worker；Windows stdio 进程放入 Job Object。
3. 修 R6/R7/R13：WS sender 的错误回传；对音频请求长度、响应体、时间预算给清楚上限；注册表的 ID 冲突/metadata 双写处理；LLM 错误响应限长；DPAPI 解密失败保留原密文。
4. 阶段验收：注入网络中断、慢服务、大响应、子进程树和 COM 卡住等故障时，程序不假报成功、不无限占用内存、UI/hook 保持响应且日志可定位。

### 阶段 3 — 可验证的自动更新

1. 先确定签名格式与根公钥/轮换策略，再更新发布脚本、workflow 和客户端验证；发布前在隔离环境验证篡改 EXE、篡改 manifest、错误签名、未知密钥、过期版本都拒绝。
2. 修 R5：进程退出等待超时即停止；把“替换完成”“新进程启动”“新进程健康”分开状态记录；失败时恢复 `.old`；保留回滚文件直到健康握手成功。
3. 阶段验收：旧版本升级、新版本启动失败、下载中断、目录只读、旧进程挂起、同版本重复运行和用户取消等用例都明确成功/失败结果；签名校验为强制而非 best-effort。

### 阶段 4 — 性能与响应体验

1. F1 对托盘进度节流；F2 先用 release 采样/分配基准再减少重采样分配，并将 resampler 错误转成有诊断的失败。
2. F3 优化 hook 事件字符表示；F4 限制 HUD 无必要的全屏刷新；F5 将系统字体发现/本地读取移出 UI 初始化，比较冷启动首帧耗时。
3. F6 明确 LLM delta 是增量还是累计，再减少重复复制；F7 对低价值统计保存 debounce，保持显式配置和退出 flush。
4. 阶段验收：记录启动首帧、音频 callback 时长/丢帧、CPU、分配数、托盘更新频率、HUD redraw 频率；没有基准证据的“优化”不合并。

### 阶段 5 — 小步维护性整理

将传输请求参数收敛为类型、抽公共行收尾逻辑、拆分 Controller session 职责；同时明确 Windows/macOS/Linux 支持矩阵、整理命名常量和登录声明兼容层。先加特征测试，再每次移动一个边界。任何重构 PR 都应能单独回滚，不与网络协议或密钥格式变化合并。

### 阶段 6 — 依赖与工具链升级（逐 crate 独立变更）

不要在计划中指定未经核对的“最新版本”。先以锁文件为当前基线，查询候选版本的 MSRV、维护状态、漏洞公告、目标平台支持和 breaking changes；一次只升级一个直接依赖或一个紧密耦合组，保留 `--locked` 可复现构建。

| 直接依赖 / 工具 | 当前 Cargo.lock | 升级时重点 |
|---|---:|---|
| tokio-tungstenite / tungstenite | 0.24.0 | 0.26+ `Message::Text` / `Binary` 类型改为 `Utf8Bytes` / `Bytes`；检查 [`transports.rs`](crates/core/src/plugin/transports.rs) 及 `plugin/mod.rs` 的收发边界 |
| rodio | 0.20.1 | 0.21 的 OutputStream/Sink API 有重构；单独迁移 [`sound.rs`](crates/app/src/sound.rs) 并做真实播放测试 |
| cpal / rubato | 0.15.3 / 0.16.2 | 检查 Windows 音频设备枚举、回调线程与重采样延迟/分配行为 |
| reqwest / tokio | 0.12.28 / 1.54.2 | 检查 TLS feature、错误脱敏 API、stream 与 multipart；确认 workspace feature union |
| arboard / dirs | 3.7.0 / 5.0.1 | arboard Windows 剪贴板选项及云/历史语义；dirs 版本的 MSRV/平台目录行为 |
| windows / windows-core | 0.62.2 | 多 crate feature 声明保持一致；核对 API/feature 移除和编译时间 |
| tray-icon / image / rust-embed | 0.28.0 / 0.25.10 / 8.14.0 | 托盘回调、PNG 资源加载与 release 资源打包回归 |
| gpui-kit / winres | 1.0.0 / 0.1.12 | GPUI/设计组件受锁定 API 约束；评估 Windows 资源构建器兼容性，不盲目升级 |

建议先对每个 crate 做 `cargo update --dry-run`、依赖树重复项和漏洞/许可证审查，再创建依赖升级 PR。tokio-tungstenite 与 rodio 必须各自先完成 API 适配，再运行 workspace 和 screenshot feature 检查；未验证的版本变化不应进入发布标签。

## 6. 验收与验证清单

### 自动化门禁（阶段 0 完成后在本机与 CI 执行）

```powershell
cargo fmt --all -- --check
```

```powershell
cargo check --locked --workspace --all-targets --features oddly-voice/screenshots
```

```powershell
cargo test --locked --workspace
```

```powershell
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

```powershell
cargo deny check
```

```powershell
cargo audit
```

初次启用 clippy 时先记录既有 warning，分批清理并逐步设 `-D warnings`；在配置完成前 `cargo deny check` 不是现有可运行门禁。这里列的是**建议执行项**，不是本轮已执行结果。

### Windows 10/11 手工验收

1. 全局热键按下/抬起、长按、暂停、候选面板、Alt+Tab、UAC 提权窗口；确认不误吞键、不遗留修饰键。
2. 快速连续开始/停止录音和系统音量 duck；切换默认播放设备、原本静音、录音中主动改音量后，音量值/静音状态应符合约定。
3. 录音过程中切换前台窗口或焦点控件；Typer 必须停止流式修订，不得在新窗口退格；最终文本按安全回退策略保留/粘贴。
4. 检查剪贴板在普通文本、图片、其它格式、其它程序抢先更新和 clipboard history/cloud sync 打开时的写入/恢复提示。
5. 测试 HTTPS 插件、远程 index、本地文件、UNC、重定向、无效哈希与 `localExec` 授权；远程 index 不得读取本地文件或访问任意 scheme。
6. WebSocket 中途断开、HTTP 慢响应/超大响应、Wyoming 子进程崩溃或创建孙进程；用户看到明确错误且退出后无残留子进程。
7. 更新测试覆盖签名错、哈希错、下载中断、旧进程未退出、新进程无法启动、首次启动健康失败、回滚成功与重复运行；用测试目录，不覆盖当前安装。
8. 冷启动、打开设置、插件导入/卸载、活动 HUD 动画和下载进度期间记录响应时间；无控制台的 Release 仍能导出脱敏日志。

### 可量化指标

- 录音 callback 无锁毒化/设备错误静默丢帧；重采样错误率可观测；典型设备 CPU 与首帧延迟不回退。
- 热键状态与 UI session 一致；pause/abort/Controller 崩溃后所有系统副作用可恢复。
- 网络请求和错误 body 有字节/时间上限，失败不被报告为成功；诊断日志不包含密钥、Cookie、完整 query 或未授权识别内容。
- 更新包必须通过哈希与独立签名；升级失败可恢复上一个已验证版本。
- CI 对锁文件、Windows 目标、全部测试和截图功能稳定可复现；无未经审阅的漏洞/许可证例外。

## 7. 风险与回滚

- **先修信任边界，再扩展功能。** S1、S2 在公开发布前要么修复，要么由维护者书面接受风险并限制分发；不能用“SHA 已校验”替代更新签名。
- **数据兼容性：** Settings 与插件 manifest 增字段使用 serde 默认值/版本迁移；DPAPI 格式迁移要先保留旧密文备份，绝不自动重置用户 key。先在复制的数据目录跑迁移。
- **系统副作用：** 热键、剪贴板、音量、自更新的失败路径比 happy path 更重要；Windows API 变更需保留手动回退开关和明确状态。
- **发布回滚：** 每阶段保留前一已签名版本、更新清单和源代码 tag；新程序健康确认之前保留 `.old`，失败则自动回滚并上报脱敏诊断。
- **升级节奏：** 依赖升级、Controller 拆分、更新签名分开提交；每个提交都能单独 revert。签名密钥不进入仓库、日志或 CI 明文变量。

## 附录 A. 本轮结论边界

本计划基于 2026-12-23 当前磁盘内容；工作区已出现比早期扫描更新的改动，因此本文件明确把焦点保护、强制更新 SHA、卸载错误传播、已有 CI/release workflow 记为现状，而不是旧缺陷。代码与依赖锁定版本会继续变化，实施每项前应重新核对行号及当前测试。

未执行编译、单测、clippy、真实 UI、音频设备、剪贴板、更新安装/回滚的动态验证。`vendor/`、所有第三方外部插件和整个文档站未做逐行供应链/内容审计。该扫描适合确定后续工程顺序，不构成渗透测试、第三方审计或安全认证。

**文档状态：** 静态审查建议；尚未执行编译、测试或桌面回归。
