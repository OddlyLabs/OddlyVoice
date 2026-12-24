# OddlyVoice

轻量、原生的 Windows 智能语音输入法（Rust + GPUI），支持全局热键按住说话、多引擎并行识别与融合、后台静默自启以及应用内一键自动更新。

## 下载（Windows 10 / 11 x64）

前往 [Latest Release](https://github.com/OddlyLabs/OddlyVoice/releases/latest) 下载最新版本：

- **标准安装版（推荐）**：`OddlyVoice-<version>-win-x64-setup.exe`
  免管理员权限安装到当前用户目录，自动创建开始菜单快捷方式，可选桌面图标与开机静默自启，支持标准卸载与应用内自动更新。
- **绿色便携版**：`OddlyVoice-<version>-win-x64.exe`
  单文件免安装，下载后双击即可运行，同样支持应用内自动更新。
- **校验文件**：每次发布同步提供 `SHA256SUMS.txt` 与自更新清单 `latest.json`。

## 核心特性

- **原生低延迟体验**：基于 Rust 与 GPUI 打造，单文件分发，启动迅速，开机自启默认隐藏主窗口并常驻系统托盘。
- **全局热键与无感上屏**：支持长按修饰键/快捷键/鼠标侧键触发录音，支持焦点保护流式修订与安全粘贴回退。
- **开放插件协议（OVPP v1）**：内置系统语音识别及开放协议模板，支持用户从第三方渠道安全导入自定义语音识别插件（含域名白名单、SHA-256 校验与本地执行显式授权）。
- **自动检测与一键更新**：默认绑定官方 Release 通道，支持系统代理感知、流式下载、SHA-256 与 PE 头校验、原子替换与失败回滚。

## 插件开发

本仓库不包含任何第三方插件。如需开发兼容 OddlyVoice 的外部插件，请参阅：

- [OVPP v1 插件开发规范](docs/PLUGIN_DEVELOPMENT.md)
- [插件开发文档页（HTML）](docs/plugin-dev.html)

## 构建与发布

本地开发、测试、打包与 GitHub Actions 自动发版流程请参见 [BUILDING.md](BUILDING.md)。

## 许可证

[MIT](Cargo.toml)
