# OddlyVoice 本地优选与听写回归实测

比较起点为 `9f8b471` 加开工时已有的工作区改动。版本号、发布配置和用户数据均未更换。基线来自本机快照，直接检出该提交会得到另一份代码。

## 三个能运行的版本

Windows x64，Intel Core i7-8750H，Rust 1.100.1，`rustc --edition 2024 -O`。使用 [同一计时器和固定输入](../scripts/bench-core.rs)，输入生成在计时外。每项预热后每批至少约 4 ms，取 11 批均值的中位数。三轮依次从不同版本开始，表中是三轮中位数的中位数。机器负载会影响绝对值。[全部 207 行测量数据](core-bench.csv) 包含每轮中位数、批次 P10/P90 和批大小，单位 ns。

- A 为开工时的实现，使用逐格编辑距离和完整 LCS 矩阵。
- B 先找 32 次编辑内的最短路径，差异较大时仍逐格计算。它与 C 共用归一化、复读检测和修订高亮的优化。
- C 为保留版本。差异较大时，用 Myers 位向量同时更新 64 个单元。它在完全不同文本上比 B 快约 9.9 倍。B 在部分短句上稍快。

以下均为单次调用耗时，单位微秒。优选包含归一化、检测、两两比较、评分、聚类和决策。样本是人工构造的转写文本。

| 测量项 | A | B | C | A / C |
|---|---:|---:|---:|---:|
| 4 路中英混合会议短句 | 52.096 | 13.867 | 15.152 | 3.44× |
| 3 路 24 字，差 2 字 | 33.850 | 7.882 | 8.694 | 3.89× |
| 4 路 200 字，差 6 字 | 1181.100 | 32.922 | 37.029 | 31.90× |
| 6 路 800 字，完全相同 | 1321.050 | 131.003 | 139.984 | 9.44× |
| 6 路 800 字，差首尾 2 字 | 34404.700 | 166.737 | 174.100 | 197.61× |
| 6 路 800 字，均匀差 24 字 | 36359.800 | 230.812 | 232.100 | 156.66× |
| 6 路 800 字，每字不同 | 34384.200 | 31583.900 | 3195.950 | 10.76× |
| 6 路 1200 字，差首尾 2 字 | 2206.800 | 165.706 | 311.593 | 7.08× |
| 600 字中间单字修订高亮 | 1247.175 | 2.895 | 2.135 | 584.16× |

首尾不同的 800 字样本在 A 中每次比较耗时 2250.1 微秒，15 对合计约 33.75 ms，接近完整优选的 34.40 ms。C 中每对 1.339 微秒。1200 字样本的单对比较由 31 ns 增至 2284 ns，原算法直接回退到 0，新算法返回正确的 0.998333333。不能把这些倍数外推到录音、网络识别、模型等待、粘贴或整机延迟。

## 重复代码

[计数脚本](../scripts/duplicate-lines.mjs) 扫描三个自有 crate 的 src，跳过测试模块、空行、整行注释和纯符号行。去首尾空白后逐行精确匹配，重复区间只计首份之外的行，重叠窗口只计一次。未检测改名或同义实现。按连续 6、8、10、12 行四种阈值，重复行分别从 742、371、279、185 降到 348、77、51、31。按 8 行口径减少 79.2%。含测试在内，crates 下全部 Rust 源码由 36,845 行增至 37,240 行。

主要合并了候选窗、历史面板和设置侧栏的重复控件，录音接管与正常启动的收尾逻辑，对比与候选行的定稿处理，插件读取、订阅请求、模型错误体限流和设备变化通知。历史快照改为写时复制，未修改的条目共享同一份文本。

## 反例与回归依据

| 原先依赖的前提与实际反例 | 自动检查与处理 |
|---|---|
| 长句删掉共同前后缀后总能落在 800 字内。801 字仅首尾不同也曾得 0 | `selector` 同完整编辑距离对照，枚举 16,129 对短串，另测 63/64/65 等跨字边界和 8192 字。两项预算都超出时仍给共同前后缀下界 |
| 初始两路说三点，第三路说四点。标点与历史采纳可令第三路获胜 | `strict_majority_cannot_be_overruled_by_styling_or_prior_votes` 遍历 3–6 路排列。可靠的严格多数限定直出范围，保留截断、复读、平票与手选保护 |
| 设置接受的历史计数总能加一。最大 u64 在调试版溢出 | `persisted_pick_counts_cannot_overflow_or_poison_scores` 校验单路和多路有限分数，改用浮点 ln_1p |
| 锁定第一行后按下方向键，第一行返回时会未经确认发送第二行 | `navigating_away_from_a_lock_requires_a_new_confirmation` 覆盖方向键、数字键和 Tab |
| 重复定稿无副作用。第二次回调会清空已有高亮 | `duplicate_or_unknown_finals_cannot_erase_highlights_or_complete_a_lock` 和 64 组各 300 步分段事件与独立字符串模型逐步对照 |
| 标记只会出现在正文。渠道名或嵌套文本能产生额外闭合标记 | `prompt_has_one_closing_boundary_for_names_and_nested_tags` 遍历全部切分位置。仅保证该分隔符边界 |
| 服务选 A 却只给 B 打 0.97，A 曾借用该分数。1.2 也被当成概率 | `jev` 遍历序号与标签映射，矛盾、并列或缺项暂停直出，越界概率报错。无概率表的旧接口仍接受有效序号 |
| 候选键总是逐个松开。按 1、2 再松 1 会漏掉首次释放 | `overlapping_candidate_keys_keep_each_release_even_after_pause_or_close` 验证正反释放、长按重复、关闭和暂停 |
| 系统识别能瞬间接收 11 秒音频。原测试触发有界队列的 SendError | 按 20 ms 送帧，分别运行默认和 zh-CN 的真实 SAPI 测试，验证 EOF 前回调。独立检查队列溢出后即使排空也不能继续送帧 |

归一化快路径与全体 Unicode 标量的原规则对照。周期复读触发至少覆盖全文的 45%，至少重复三次，末块之前连续相等的位置占全文至少 30%，因此每四分之一长度探测一次不会跳过应罚周期。修订高亮保留同分时先删除草稿字符的规则，14,641 对短串与递归 LCS 逐段对照。

## 历史覆盖和边界

仓库有四次版本提交。结合旧版升级计划、本地 v0.1.9 复核记录、已有测试和本轮失败日志，保留了以下可自动验证的历史行为。

| 链路 | 可复跑的证据 |
|---|---|
| 预录、拔麦中断、慢路隔离、超时续录 | `audio::tests`、`controller::tests`。覆盖八种采样率、七种回调长度、100 帧队列边界，10/30 分钟合成音频及 64 MiB PCM 上限 |
| 历史、草稿回执、切焦与迟到事件 | `history::tests`、`controller::tests`、`oddly-platform`。快照不可变、清空后 ID 不复用、切焦和部分输入失败后停止修订 |
| 设置、插件、服务与文档 | `settings::tests`、`plugin::`、`llm::tests`、`jev::tests`、`plugin_docs`。插件子集移除不增加收音方，保存失败和刷新屏障，清单 ID、路径、重定向、流式 UTF-8 切分、备用节点和传输失败 |
| 更新、快捷方式、启动与界面 | `updater::tests`、Windows 平台测试、隔离更新助手、GPUI 截图。签名夹具、启动失败、旧进程未退、快捷方式修复等用例保留 |

36 张截图与本机已有截图相比，34 张像素完全相同。另两张 `source-added` 和 `plugin-installed-compact` 仅插件源路径区域有差异，测试目录含进程号和时间戳。未验证真实麦克风热拔插、macOS、外网服务、真实安装升级断电或 0.1.9 正式签名包。四次提交无法证明未记录的历史缺陷都已覆盖。

## 复跑

从项目根目录运行。下列快照路径仅存在于本机 target，清理构建缓存会移除它们。当前版本的基准脚本与 CSV 可随源码保留。

```powershell
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets --features oddly-voice/screenshots
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
cargo test --locked -p oddly-core --test plugin_docs -- --ignored
powershell.exe -NoProfile -NonInteractive -File scripts/test-apply-update.ps1
cargo build --locked -p oddly-voice --features screenshots
./target/debug/oddly-voice.exe --screenshots
$env:ODDLY_TEST_WAV = (Resolve-Path target/audit-speech.wav).Path
cargo test --locked -p oddly-core --lib system_speech::tests::windows_sapi_recognizes_speech -- --ignored --exact
rustc --edition 2024 -O scripts/bench-core.rs -o target/bench-core.exe
./target/bench-core.exe
node scripts/duplicate-lines.mjs crates 8
node scripts/duplicate-lines.mjs target/audit-bench/original/crates 8
foreach ($v in 'before','wave','hybrid') {
    rustc --edition 2024 -O "target/audit-bench/$v/scripts/bench-core.rs" -o "target/audit-bench/$v/bench.exe"
    & "target/audit-bench/$v/bench.exe"
}
```

本机 WAV 由 Microsoft Huihui Desktop 合成，16 kHz、单声道、16 位。识别文本为“今天天气很好我们正在测试语音识别明天的天气怎么样语音识别系统工作正常”。复跑可换用同格式、含“天气”和“语音识别”的中文录音。
