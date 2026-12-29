---
name: oddly-perf
description: 测量 OddlyVoice 听写延迟、长文本算法或资源开销，比较优化前后的结果及回归风险。
---

# 性能分析

区分设备、识别服务、定稿、手选和文字交付。使用同一输入、构建模式和机器负载复测，记录样本数和失败，优化后交替复跑。

- 按 docs/CORE_AUDIT.md，在根目录执行 `rustc --edition 2024 -O scripts/bench-core.rs -o target/bench-core.exe` 和 `./target/bench-core.exe`。固定长短句、相同及分歧输入，核对输出一致性。旧快照不一定在本机。
- 交互延迟按 docs/ASR_VALIDATION.md 分别统计单路、流式、多路自动、手选。切换设备或服务前重置。手选时间包含用户决策。区分回放与麦克风实测、系统提交与目标窗口实际显示。
- 一次只验证一个有证据的假设。保留代表性输入和反例。若改进落在波动内就如实说明。
