---
name: oddly-develop
description: 为 OddlyVoice 设计、实现和验证跨模块功能，适用于听写、设置、插件或 GPUI 行为变更。
---

# 功能开发

把请求变成一个可观察的成功场景和一个失败或取消场景。从调用者如何使用结果开始决定类型和放置位置。

- 音频、ASR 和协议在 crates/core，系统热键和目标窗口在 crates/platform，会话和界面在 crates/app/src。沿实际路径改动。
- 控制器串行处理 Msg，界面消费 UiEvent。跨异步边界的结果要能判断所属会话。短期诊断状态无需进入 Settings。
- 用隔离数据验证关键分支。界面变化补充 screenshots.rs 的交互断言，复用现有主题和缩放组件。涉及 OVPP 时同步规范、示例和生成页。
- 用根目录 AGENTS.md 的对应检查验收，列出实际覆盖的行为和剩余的设备或网络依赖。
