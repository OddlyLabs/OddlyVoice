# 构建与发布

## 本地开发

需要安装项目固定版本的 Rust 工具链（见 `rust-toolchain.toml`）。常规检查使用 `cargo check --locked --workspace --all-targets`。本机磁盘紧张时，可把检查和发布构建交给 GitHub Actions 的 Windows runner。

## 本地打包 Windows 产物

```powershell
# 仅构建单文件绿色便携版 + latest.json + SHA256SUMS.txt
./scripts/build-single-exe.ps1

# 同时构建 Windows 安装包（需本机安装 Inno Setup 6）
./scripts/build-single-exe.ps1 -BuildInstaller
```

产物输出在 `dist/` 目录：
- `OddlyVoice-<version>-win-x64.exe`（绿色便携版）
- `OddlyVoice-<version>-win-x64-setup.exe`（标准安装版，免管理员权限安装到 `%LOCALAPPDATA%\Programs\OddlyVoice`）
- `latest.json`（应用内自动更新清单）
- `SHA256SUMS.txt`（全量 SHA-256 校验文件）

## GitHub Actions 自动检查与发版

### `Rust CI`
在源码、资源或构建配置变更时自动运行 Windows workspace 编译检查（含 `screenshots` 回归特性）、`clippy -D warnings` 与全量单元测试。

### `Windows release`
支持三种触发方式，统一执行全量单元测试、编译打包（便携版 + 安装版 + `latest.json` + `SHA256SUMS.txt`）并自动发布到 GitHub Releases：

1. **改版本号推送即自动发版（推荐）**：修改根目录 `Cargo.toml` 的 `[workspace.package].version` 并推送到 `master`，流水线检测到对应 `v<version>` 标签尚未发布时，自动创建标签并发布 Release。
2. **推送版本标签发版**：推送与 `Cargo.toml` 版本一致的 `v*` 标签（如 `git tag v0.1.7 && git push origin v0.1.7`）。
3. **手动触发（`workflow_dispatch`）**：在 GitHub Actions 页面点击 **Run workflow**，支持选择预发行版或强制重发当前版本资产。

## 界面回归验证

需要检查真实界面时，在有桌面会话的 Windows 上单独运行截图工具。它会使用 `target/ui-test-data/` 下的隔离数据，截图保存在 `target/screenshots/`。插件安装用例使用内置测试夹具，无需真实 API Key。

```powershell
cargo run --locked -p oddly-voice --features screenshots -j 2 -- --screenshots
```

## 清理本机构建缓存

Cargo 缓存和界面回归产物默认位于根目录的 `target/`。在项目根目录运行 `cargo clean` 可清理该目录。`dist/` 中的便携版、安装包与更新清单会保留。

```powershell
cargo clean
```
