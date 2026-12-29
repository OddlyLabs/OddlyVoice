---
name: oddly-debug
description: 定位 OddlyVoice 偶发故障，复现热键、音频、异步回调、焦点和文字交付异常。
---

# 故障排查

还原最短事件序列，写清预期与观察到的差异。先保留失败输出，再修复。

- 热键从 hotkey.rs 的手势到 controller/mod.rs 的 hot。录音从 start_recorder_async 到 finish_recorder_start。区分会话 generation、续录轮次 recorder_gen、后处理 post_process_gen 和 timeout_token。
- 优先在 make_test_controller 上注入消息，覆盖新旧回调反序到达、取消后回调和正常路径。断言状态及 UiEvent，避免用固定睡眠猜测时序。
- 上屏分别核对流式 Typer、PasteOutcome、草稿回执和历史清空代数。用合成文本，不在用户前台模拟输入。
- 若只在真机复现，报告尚未验证的假设。诊断只用数字计数和固定事件名，不记录音频、转写或错误原文。
