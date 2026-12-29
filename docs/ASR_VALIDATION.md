# ASR 接入实测记录

最近复测日期为 2026 年 12 月 28 日。结果仅适用于本机、指定模型和本次样本。

## 接入范围

OVPP v1 为 HTTP 批量转写、WebSocket 流式转写、Wyoming TCP 和 Wyoming Stdio 提供统一的音频输入及结果处理。操作系统和浏览器通过内置适配器接入。专有签名、设备接口、gRPC 和离线 SDK 可由独立进程转换为宿主支持的协议。声明式清单覆盖宿主已支持的音频和响应形态。

## 验证矩阵

| 插件或类别 | 实际验证 | 结果 |
|---|---|---|
| Windows SAPI，默认语言和 zh-CN | 系统识别器实际转写，且录音结束前收到预览 | 两种语言配置均通过，测试总耗时 35.40 秒。macOS Speech.framework 未验证 |
| Chrome 浏览器离线识别 | Chrome 159.0.8154.113 在独立配置中安装 zh-CN 离线包，使用 OddlyVoice 音轨实际转写 | 缺包时明确提示。安装后转写命中「天气」和「语音识别」，相邻汉字间无额外空格。安装和回放全流程 60.11 秒 |
| Chrome 浏览器音轨 | 真实 Chrome Web Audio 加识别替身，覆盖缺包、取消、两次定稿和音轨释放。用模拟的不兼容浏览器标识检查临时链接，再用 Chrome 完成配对 | 16 kHz，测试信号的输入和接收峰值均为 0.36621。此前以 48 kHz 上下文接收同一信号，输出峰值约为 0.741 |
| Chrome 浏览器默认模式 | 独立 Chrome 配置，关闭「仅本机识别」，实际转写同一段合成音频 | 无界面和普通窗口复跑均命中关键词，耗时 28.59、23.20 秒。此前各有一次返回 `network`。识别后端由浏览器决定 |
| 本地 Whisper HTTP | whisper.cpp 1.8.3、multilingual tiny、CPU 4 线程，实际转写三次 | 2073、2019、2365 ms。三次均把「语音识别」听成「语音时别」。HEAD 返回 404，POST 转写成功 |
| Vosk Wyoming Stdio | Vosk 0.3.45、small-cn-0.22，测首轮、复用和清理后重启 | 连接检测 2056 ms。首轮 6179 ms，复用 4964、5622、3751 ms，重启 5966 ms。关键词断言通过 |
| Vosk Wyoming TCP | 与 Stdio 相同 SDK 和模型，实际转写三次 | 3967、3876、3940 ms。关键词断言通过。比较前去除空格 |
| OpenAI Whisper（内置） | 本地 HTTP 替身校验必填密钥、Bearer 认证和 multipart 字段 | 协议通过。未调用真实 OpenAI 转写接口 |
| 自定义 HTTP 和 OpenAI 兼容 URL | 本地 HTTP 替身校验四种编码、嵌套响应、认证覆盖、错误处理、域名权限 | 通过。完整端点可生成独立清单并进入安装审查 |

本地模型使用同一段由 Microsoft Huihui Desktop 合成的 11.305 秒中文音频。采样率为 16 kHz，单声道 PCM16。模型耗时包含快速回放输入、宿主传输和转写返回。Windows SAPI 使用 20 ms 节奏回放。这两类计时适用范围不同，均未测麦克风到屏幕端到端延迟。

### 自定义插件兼容性

`asr_external` 使用仓库内的通用清单、合成音频和随机回环端口，不依赖用户安装的插件、账号或 API 密钥。以下检查随工作区测试运行。

| 场景 | 验证内容 |
|---|---|
| 单文件与订阅 | 分别从本地文件和本机 HTTP 订阅预览同一份清单，核对相对路径、版本和来源，拒绝与订阅 SHA-256 不符的内容。 |
| 免密钥流式识别 | 仅配置本机端口，检查 WebSocket 握手未携带认证头、20 ms PCM 分帧、短尾帧、结束帧、预览、定稿、服务报错和下一轮恢复。 |
| 本地程序 | 本地命令插件进入待审查列表，未授权时不能执行。 |

以上测试验证宿主与插件之间的协议。实际识别质量和延迟取决于所选引擎及运行环境。

## 复现

```powershell
cargo fmt --all -- --check
cargo test --locked --offline --workspace --no-fail-fast
cargo test --locked --offline -p oddly-core --test plugin_docs -- --ignored
cargo test --locked --offline -p oddly-core --test asr_external -- --nocapture
cargo test --locked --offline -p oddly-core --test asr_browser -- --ignored --nocapture
cargo test --locked --offline -p oddly-core --test asr_local -- --ignored --nocapture --test-threads=1
cargo test --locked --offline -p oddly-core --lib windows_sapi_recognizes_speech -- --ignored --nocapture
cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings
cargo build --locked --offline -p oddly-voice --features screenshots
```

浏览器、本地模型和 Windows SAPI 的实测需要单独运行对应的忽略测试。此前的截图检查生成了 40 张截图，并验证「仅本机识别」可保存。

从项目根目录执行命令。截图由 `./target/debug/oddly-voice.exe --screenshots` 生成。浏览器测试需 Node.js 22+ 和指向 Chrome 可执行文件的 `ODDLY_CHROME`，默认使用识别替身。将 `ODDLY_BROWSER_LOCAL_WAV` 指向 16 kHz 单声道 PCM16 WAV 并重跑浏览器测试，可实际安装离线包并转写。在线识别另用 `ODDLY_ONLINE_SYNTHETIC_WAV`，两种 WAV 变量不可同时设置。在线测试仅使用可发送给上游的合成录音。设置 `ODDLY_CHROME_HEADED=1` 可用普通窗口复测。

本地实测要求 ODDLY_TEST_WAV 指向 PCM16 WAV。可复用 target/audit-speech.wav，或使用包含「天气」和「语音识别」等关键词的同格式样本。Vosk 测试需设置 ODDLY_VOSK_PYTHON 和 ODDLY_VOSK_MODEL，分别指向安装了 Vosk 的 Python 和模型目录。Whisper 测试需设置 ODDLY_WHISPER_SERVER 和 ODDLY_WHISPER_MODEL，分别指向服务可执行文件和模型文件。

## 界面核对

插件页参考本机 Qoder 0.6.12（稳定构建 106320163）的侧栏、常用字号、控件高度和开关尺寸。精简已安装列表、配置区和添加入口，保留权限审查及浏览器同意提示。核对了宽窗、窄窗以及深色截图。共享组件库基线仍为 0.6.9。

## 待实测

- 其他桌面浏览器和 macOS 系统语音需要在相应环境验证。Chrome 的结果不代表其他浏览器。
- Chrome 默认模式曾出现网络错误，复跑通过。仍需扩大样本和网络环境，确认稳定性。在线服务仍需通过获授权的账号与端点验证真实音频、延迟和错误恢复。
- 本地模型与系统识别均使用合成回放。真实麦克风和上屏延迟需要另行验证。
