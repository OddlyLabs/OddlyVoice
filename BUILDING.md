# 构建与清理

## 本地开发

需要安装项目固定版本的 Rust 工具链。常规检查使用 `cargo check --locked --workspace --all-targets`。本机磁盘紧张时，可把检查和发布构建交给 GitHub Actions 的 Windows runner。

## GitHub Actions

`Rust CI` 在相关源码、资源或构建配置变化时运行，也可在 Actions 页面手动启动。每次只运行一项 Windows 编译检查，同时覆盖截图功能的代码。仅修改文档时跳过检查，同一分支有新提交时取消旧检查。PR 可以复用缓存，新的缓存只在非 PR 检查成功后保存。

推送 `v*` 标签会触发 `Windows release`。脚本在编译前检查标签是否与 `Cargo.toml` 的版本一致。Actions 使用锁定的依赖构建便携版 exe，生成 `latest.json`，并将两者上传到 GitHub Release。发布使用仓库的 `GITHUB_TOKEN`，不上传编译缓存。

```powershell
git tag v0.1.1
git push origin v0.1.1
```

## 界面回归验证

需要检查真实界面时，在有桌面会话的 Windows 上单独运行截图工具。它会使用 `target/ui-test-data/` 下的隔离数据，截图保存在 `target/screenshots/`。插件安装用例使用内置测试夹具，无需真实 API Key。

```powershell
cargo run --locked -p oddly-voice --features screenshots -j 2 -- --screenshots
```

## 清理本机构建缓存

Cargo 缓存和界面回归产物默认位于根目录的 `target/`。在项目根目录运行 `cargo clean` 可清理该目录。若在里面临时存放了源码备份或想保留截图，请先移出。`dist/` 中的便携版和更新清单会保留。

```powershell
cargo clean
```
