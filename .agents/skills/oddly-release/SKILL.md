---
name: oddly-release
description: 对 OddlyVoice Windows 发布候选进行本地检查，核实版本、回滚和打包条件。
---

# 发布前验收

按 BUILDING.md 和 .github/workflows/windows-release.yml 核实触发条件。核对 Cargo.toml、Cargo.lock、README 的版本及升级指引。

1. 运行根目录 AGENTS.md 的全量检查、插件文档检查及 `powershell.exe -NoProfile -NonInteractive -File scripts/test-apply-update.ps1`。界面变化按 BUILDING.md 验收。
2. 执行 `cargo build --release --locked -p oddly-voice`。未配置可信公钥的本地构建不能证明签名更新可用。只报告是否具备条件，不输出密钥材料。
3. 区分本地检查、远端签名演练和正式发布。只有用户要求相应操作时才执行远端演练或发布。演练使用 dry_run，正式发布后另核对下载附件、清单、校验值和升级路径。
