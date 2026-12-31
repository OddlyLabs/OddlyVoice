# ASR 接入实测记录

接入矩阵记录于 2026 年 12 月 28 日。12 月 29 日补测了 Windows SAPI 和 Vosk 的[合成语音回放耗时](#合成语音回放耗时)。12 月 30 日新增[真人录音优选对比](#真人录音优选对比)。结果仅适用于本机、指定模型和本次样本。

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

## 合成语音回放耗时

2026 年 12 月 29 日在 Windows 本机用测试构建串行跑了两轮。每轮使用同一份 180880 个采样点的中文合成音频，时长 11.305 秒。20 次回放全部命中「天气」和「语音识别」。下表列出两轮的最小值和最大值，单位为毫秒。

| 引擎和启动条件 | 次数 | 开始回放至首次非空预览 | 关闭音频输入至返回定稿 |
| --- | ---: | ---: | ---: |
| Windows SAPI 默认语言 | 2 | 2616–2620 | 20–24 |
| Windows SAPI zh-CN | 2 | 2614–2626 | 19–24 |
| Vosk Stdio 首次启动 | 2 | 2208–2519 | 18–19 |
| Vosk Stdio 复用进程 | 6 | 1260–2757 | 18–44 |
| Vosk Stdio 清理进程后重启 | 2 | 1968–2998 | 17–18 |
| Vosk TCP 本机服务已启动 | 6 | 1258–1922 | 18–24 |

Stdio 每轮先用独立进程检查连接，随后启动识别进程、复用三次、清理后再启动。首次启动包含加载模型的时间，系统文件缓存可能已热。复用时有一次等了 2757 毫秒才收到预览，比本次两次首次启动都慢。样本较少，无法据此判断稳定提速。

按音频节奏回放时，测试根据累计采样数计算每帧的发送时间，最后一帧按实际长度计时。本次发送耗时为 11306–11319 毫秒。此前按固定间隔逐帧延后，11.305 秒的输入在本机被拉长到约 17.5 秒，因此旧数据不参与比较。测试在交给引擎的音频队列关闭时开始计定稿等待，包含尚未处理的音频。它不测麦克风、热键、文字交付或目标窗口绘制。

以下命令使用本机已有测试文件。按实际路径设置前三个变量。SAPI 始终按音频节奏回放，`asr_local` 默认快速发送，设置 `ODDLY_REPLAY_REALTIME=1` 后按音频节奏发送。首次预览缺失时输出 `preview_ms=none`。两种模式的耗时应分开比较。

```powershell
$env:ODDLY_TEST_WAV = (Resolve-Path target/audit-speech.wav).Path
$env:ODDLY_VOSK_PYTHON = (Resolve-Path target/asr-check/venv/Scripts/python.exe).Path
$env:ODDLY_VOSK_MODEL = (Resolve-Path target/asr-check/vosk-model-small-cn-0.22).Path
$env:ODDLY_REPLAY_REALTIME = '1'
cargo test --locked --offline -p oddly-core --lib windows_sapi_recognizes_speech -- --ignored --nocapture
cargo test --locked --offline -p oddly-core --test asr_local vosk -- --ignored --nocapture --test-threads=1
```

## 真人录音优选对比

从 [AISHELL-1](https://www.openslr.org/33/) 的公开测试集镜像 [TwinkStart/AISHELL-1](https://huggingface.co/datasets/TwinkStart/AISHELL-1) 抽取两批录音，每位说话人 4 条。首批 24 条来自 6 人，复测 32 条来自另外 8 人。两批共 784 个参考字符。每条都经过 Windows SAPI zh-CN、Vosk 0.3.45 small-cn-0.22 和 whisper.cpp 1.8.3 multilingual base。SAPI 按音频节奏回放，另外两路快速发送，三路均返回有效文本。

字符错误率（CER）为插入、删除和替换次数之和除以参考字符总数。基本口径只保留字母和数字字符（含汉字）。第二种口径额外统一简繁、字宽和大小写，仅用于离线对照。ROVER 在字符级对齐后投票，表中范围来自三路引擎的六种输入顺序。MBR 对照按可供模型选择的候选组的 MBR 得分排序。

| 策略 | 首批 24 条 | 独立说话人复测 32 条 |
|---|---:|---:|
| Vosk 单路 CER | 11.21% | 4.94% |
| 票数优先推荐，基本口径 | 23.30%（79/339） | 8.76%（39/445） |
| MBR 得分优先推荐，基本口径 | 23.30%（79/339） | 8.76%（39/445） |
| 等权 ROVER，基本口径 | 22.42%–23.60% | 19.55%–20.67% |
| 等权 ROVER，统一简繁等之后 | 17.99%–18.29% | 8.09%–8.31% |
| 本地自动定稿规则走到提交的样本 | 0/24 | 0/32 |
| 宽松归一化后整句过半，仅作对照 | 3/24，其中 3 条全对 | 11/32，其中 10 条全对 |

两批的 56 条合并重跑后，票数优先和 MBR 得分优先均为 118/784 次字符编辑，本地自动定稿为 0/56。此次修复让正文相同、只漏句末标点的候选能参与本地一致判定，保留已有标点。控制器另用接近截图的结果验证，3/8 路同文、6 路有结果时推荐同文组并等待确认。3/5 路同文且其余渠道还在等待时，交付一次带问号原文。推荐、自动定稿和实际粘贴分开验证。

两批均由 Vosk 单路取得最低 CER。由于录音来自同一套普通话朗读语料，Vosk 训练语料是否重合也未核实，这里没有设置固定的引擎优先级或权重。复测中宽松多数产生了错误结果，本地自动提交仍要求超过已启用渠道的一半，并检查其他已返回结果。

### 开源参考

- [NIST SCTK ROVER](https://github.com/usnistgov/SCTK/blob/master/doc/rover.htm) 是多路转写对齐与投票的参考实现。此次实跑了 [OpenVoiceOS 的 ROVER 实现](https://github.com/OpenVoiceOS/ovos-stt-plugin-rover/tree/8ccf89b93d577fff4613712cc792e8d20562d1e3)，直接使用三路已有转写作为输入。当前不引入等权融合。
- [Kaldi](https://github.com/kaldi-asr/kaldi) 的 `lattice-combine` 和 `lattice-mbr-decode` 可参考如何组合带多条解码路径和分数的结果。OddlyVoice 接入的引擎通常只给最终文本，本轮未移植这套解码。
- [ASR Consilium](https://github.com/ZFTurbo/asr_consilium) 可参考跨模型融合和离线指标对比。本轮未运行它的模型。

### 复现真人录音对比

在镜像 `test` 分割中，首批起始行号为 `300, 1200, 2400, 3600, 4800, 6000`。复测起始行号为 `560, 800, 1520, 2000, 2720, 2960, 3440, 4160`。行号从 0 开始，每个起始行取连续 4 条。将 WAV 和清单存入 `target/selection-audit/`。每份清单为 UTF-8 JSON 数组，每项包含 `wav`（相对清单的文件路径）和 `reference`（公开参考转写）。WAV 必须为 16 kHz 单声道 PCM16。

先设置 `ODDLY_VOSK_PYTHON`、`ODDLY_VOSK_MODEL`、`ODDLY_WHISPER_SERVER` 和 `ODDLY_WHISPER_MODEL`。下例假定两份清单分别为 `corpus.json` 和 `holdout.json`。导出使用新文件的绝对路径，因为 Cargo 在测试所属包的目录内运行测试。转写、录音和模型均留在构建目录。

```powershell
$auditDir = (Resolve-Path 'target/selection-audit').Path
foreach ($batch in 'corpus', 'holdout') {
    $env:ODDLY_SELECTION_CORPUS = Join-Path $auditDir "$batch.json"
    $env:ODDLY_SELECTION_EXPORT = Join-Path $auditDir "$batch-transcripts.json"
    cargo test --locked --offline -p oddly-core --test asr_local score_real_transcripts -- --ignored --nocapture
    if ($LASTEXITCODE -ne 0) { throw "录音回放失败：$batch" }
}
```

将固定提交 `8ccf89b93d577fff4613712cc792e8d20562d1e3` 的 `ovos_stt_plugin_rover/rover.py` 放在同一目录。对比脚本依赖 `numpy==2.6.0` 和 `opencc-python-reimplemented==0.1.7`。

```powershell
python scripts/asr-selection-audit.py --rover target/selection-audit/rover.py target/selection-audit/corpus-transcripts.json target/selection-audit/holdout-transcripts.json
cargo test --locked --offline -p oddly-voice local_question_agreement_keeps_punctuation_and_respects_quorum
```

## 界面核对

插件页参考本机 Qoder 0.6.12（稳定构建 106320163）的侧栏、常用字号、控件高度和开关尺寸。精简已安装列表、配置区和添加入口，保留权限审查及浏览器同意提示。核对了宽窗、窄窗以及深色截图。共享组件库基线仍为 0.6.9。

## 听写耗时统计

1. 在同一台机器上固定设备、引擎、热备、流式和定稿设置。在「设置 → 版本与更新」打开「听写耗时统计」。
2. 用快捷键向测试编辑器听写相同短句。首次启动和热身后分开测量，切换条件前点「清空统计」。清空或关闭时，正在听写和已排队的旧结果都不会进入下一轮统计。
3. 按单路粘贴、单路流式、多路自动、多路手选分别观察。每类保留最近 100 次成功交付。记录版本、样本数、失败次数和设置条件。失败、仅复制、草稿、历史重发和渠道对比不参与分位数，成功样本不能说明整体成功率。

| 指标 | 起点和终点 |
| --- | --- |
| 启动至首个电平 | 控制器开始启动录音至收到本轮首个音量事件。起点在热键判定之后，不含长按等待，首个电平可能是静音。 |
| 启动至首次预览 | 同一起点至首个被接受的非空临时识别结果。多路取最早一路。无预览的样本跳过此项。 |
| 停录至提交 | 最后一次停录至最终文字进入交付队列或执行流式末次修订。包括定稿、后处理及可能的手选等待。 |
| 文字交付 | 提交至平台报告成功。粘贴包括排队时间。流式只计最后一次修订，内容相同时可能无需再输入。 |
| 停录至交付完成 | 同一份样本的后两段耗时之和。应用无法确认目标程序何时完成绘制。 |

续录保留首次启动和预览，停录时间按最后一段计算。使用单调时钟，先按原始时长排序，取向上取整的百分位排名，再显示整毫秒。最近一次缺失的指标显示「—」，不会套用上一条数据。P50 取下中位数，P95 和 P99 分别需要至少 20 和 100 个该项有效样本。不同列的分位数不能直接相加。

截图工具使用模拟数值验证显示和清空。统计只在本次进程的内存中保存，关闭开关或退出后清空，不改变已有历史记录和日志设置。

运行 `cargo test --locked -p oddly-voice controller::tests::delivery` 可单独检查交付统计。测试用替身返回上屏成功、仅复制或失败，核对历史状态和样本数量。它还会让第一条听写等待回执，再提交第二条，检查交付顺序、预览归属、清空统计、多路自动定稿和历史重发。测试不会向桌面输入文字或读写系统剪贴板。

### 五路识别返回时序回放

运行 `cargo test --locked -p oddly-voice fusion_timing_replays_five_channels -- --nocapture` 可复测 LLM 融合的启动时机。测试以模拟停录为起点，在 120、220、270、270、2200 毫秒注入五路不同的定稿。回环 HTTP 服务收到完整请求后立即返回固定文本。每轮先测默认策略，再测等待全部渠道。本机 Windows 调试构建实测三轮，六次请求均成功。

| 策略 | 送入融合的路数 | 三次收到请求的时间（毫秒） | 中位数（毫秒） |
| --- | ---: | --- | ---: |
| 过半后再等最多 120 毫秒 | 4 | 406、404、416 | 406 |
| 等待全部渠道 | 5 | 2216、2204、2216 | 2216 |

本例中融合提前约 1.81 秒开始。第五路未参与默认策略的融合。测试只检查请求内容和草稿交付，不评估识别准确率、真实模型耗时或目标窗口上屏时间。

## 待实测

- 其他桌面浏览器和 macOS 系统语音需要在相应环境验证。Chrome 的结果不代表其他浏览器。
- Chrome 默认模式曾出现网络错误，复跑通过。仍需扩大样本和网络环境，确认稳定性。在线服务仍需通过获授权的账号与端点验证真实音频、延迟和错误恢复。
- 本地模型与系统识别已验证合成语音和真人录音回放。实时麦克风、截图所示云端渠道组合、真实窗口粘贴及端到端上屏延迟仍待验证。
