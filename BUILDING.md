# 构建与发布

## 本地开发

需要安装项目固定版本的 Rust 工具链（见 `rust-toolchain.toml`），以及 Node.js 20 或更新版本。仓库锁文件与工作区版本一致时，`--locked` 检查会使用 `Cargo.lock` 中的精确依赖。常规检查使用 `cargo check --locked --workspace --all-targets`。本机磁盘紧张时，可把检查和发布构建交给 GitHub Actions 的 Windows runner。

## 更新清单信任配置

本地构建默认内置 OddlyLabs 官方 Ed25519 更新公钥。编译时设置 `ODDLYVOICE_UPDATE_PUBLIC_KEYS` 可完全替换默认信任列表，格式为以逗号分隔的 64 位小写十六进制公钥。显式设为空值时只允许手动安装。发布工作流仍须配置同名仓库变量，且其中必须包含与 `ODDLYVOICE_SIGNING_KEY` 对应的公钥。发布密钥为 PKCS#8 DER 的 Base64 字符串，只作为 GitHub Actions secret 传给 Node 签名脚本。不要把私钥放入仓库、源码、工作站环境文件或构建产物。

新版本下载和应用前都会验证签名、版本、平台、资产 URL、字节数和 SHA-256。工作流验证签名与本次发布包匹配后才发布。轮换签名密钥时，应先在 `crates/app/src/updater.rs` 的默认公钥和仓库变量中同时加入新公钥，再发布新密钥签名的版本。已安装的无公钥旧构建需要从可信发布页手动升级一次。

## 更新替换故障演练

`powershell.exe -NoProfile -NonInteractive -File scripts/test-apply-update.ps1` 在操作系统临时目录创建无害测试程序，覆盖正常升级、启动崩溃、摘要不匹配、旧进程未结束和启动较慢。已有 `.old` 时，更新助手在校验通过后将它保留为 `.old.previous-<随机标识>`，再为本次更新创建独立的 `.old` 回滚备份。已有备份被占用、无法移开时，助手重新启动原版本。测试结束后自动清理临时目录。它不访问安装目录，也不需要真实私钥。

在目标机和虚拟机发布验收中另行确认 Windows 10/11 x64、免管理员安装版与单文件便携版的更新升级、回滚、关机打断和数据保留。模拟测试不能替代这些安装包验收。

## 本地打包 Windows 产物

```powershell
# 默认信任 OddlyLabs 官方更新公钥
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
发版时先执行全量单元测试并生成便携版、安装版、`latest.json` 和 `SHA256SUMS.txt`。更新清单经签名和客户端验证后，产物才会上传到 GitHub Releases。支持以下三种触发方式。

1. **推送新版本**。修改根目录 `Cargo.toml` 的 `[workspace.package].version`，运行 `cargo check --workspace` 并一同提交更新后的 `Cargo.lock`。推送到 `master` 或 `main` 后，工作流比较推送前后的版本号。版本变化且远端没有对应的 `v<version>` 标签时，自动构建、创建标签并发布 Release。同版本的普通提交会跳过发布。
2. **推送版本标签发版**：推送与 `Cargo.toml` 版本一致的 `v*` 标签（如 `git tag v0.1.7 && git push origin v0.1.7`）。
3. **手动触发**。在 GitHub Actions 的 **Windows release** 页面点击 **Run workflow**。勾选 `dry_run` 可验证打包、签名和客户端验签，不创建标签或发布文件。此选项优先于强制重发。正式执行时可选预发行版或强制重发当前版本资产。

签名配置缺失时，分支推送会跳过自动发版，仍会运行 Rust CI。通过标签或手动触发的发版会明确报错，提示补齐配置。

## 界面回归验证

真实桌面截图是手动验收项目，普通 CI 只编译截图入口。需要检查界面时，在有桌面会话的 Windows 上单独运行截图工具。它会使用 `target/ui-test-data/` 下的隔离数据，截图保存在 `target/screenshots/`。插件安装用例使用内置测试夹具，无需真实 API Key。

```powershell
cargo build --locked -p oddly-voice --features screenshots -j 2
./target/debug/oddly-voice.exe --screenshots
```

## 清理本机构建缓存

Cargo 缓存和界面回归产物默认位于根目录的 `target/`。在项目根目录运行 `cargo clean` 可清理该目录。`dist/` 中的便携版、安装包与更新清单会保留。

```powershell
cargo clean
```
