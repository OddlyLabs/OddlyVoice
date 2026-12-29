# OddlyVoice 代码来源与许可

OddlyVoice 自有代码使用 MIT 许可。以下上游代码、依赖和素材保留各自的版权与许可。

## VoiceKey

Copyright 2026 J3n5en. Licensed under the Apache License, Version 2.0.

早期版本的音频设备枚举包含 VoiceKey 的实现。OddlyVoice 已替换原有设备模块，重新实现音频分帧、录音采集、键位映射及快捷键状态管理，并调整控制器和任务生命周期。与早期版本相关的上游版权和许可说明保留在此。

- 上游项目 https://github.com/J3n5en/voicekey
- 许可记录 https://github.com/DoingDog/voicekey/commit/b16e1e4114d2353af9c96fcb87296adf43b1776e
- Apache 2.0 全文见 [licenses/Apache-2.0.txt](licenses/Apache-2.0.txt)。语音服务账号和接口使用权由各提供方另行授予。

## 界面组件与素材

- [GPUI Kit](https://github.com/longbridge/gpui-kit) 1.0.0 使用 Apache 2.0 许可。
- 本地 [qoder-design-gpui](vendor/qoder-design-gpui/LICENSE)、[Qoder Design Kit](vendor/qoder-design-gpui/licenses/MIT-Qoder-Design-Kit.txt) 和 [Tabler Icons](vendor/qoder-design-gpui/licenses/MIT-Tabler-Icons.txt) 的 MIT 许可分别保留。商标权归各自权利人。
- [Kenney Interface Sounds](assets/sounds/LICENSE.md) 使用 CC0 1.0。按需下载的字体见[字体说明](assets/fonts/LICENSE.txt)。

此文件记录上述组件。其他依赖的实际版本以 Cargo.lock 为准，重新发布时请同时核对目标平台依赖及其分发要求。
