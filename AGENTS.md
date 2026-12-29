# OddlyVoice 开发指引

先看 `git status -sb` 和任务相关的源码。保留已有改动。普通小改直接做针对性验证。复杂任务按需读取下列入口，路径相对仓库根目录。

- [功能开发](.agents/skills/oddly-develop/SKILL.md) `$oddly-develop`
- [故障排查](.agents/skills/oddly-debug/SKILL.md) `$oddly-debug`
- [性能分析](.agents/skills/oddly-perf/SKILL.md) `$oddly-perf`
- [改动审查](.agents/skills/oddly-review/SKILL.md) `$oddly-review`
- [代码精简](.agents/skills/oddly-simplify/SKILL.md) `$oddly-simplify`
- [发布前验收](.agents/skills/oddly-release/SKILL.md) `$oddly-release`

## 验证

- 指定测试用 `cargo test --locked -p oddly-voice 过滤词`，核心库与平台库分别用 `oddly-core` 和 `oddly-platform`。缓存完整时可加 `--offline`。
- 跨模块或发布前运行下面的检查。界面改动按 [BUILDING.md](BUILDING.md) 运行隔离截图。真实设备和外部服务测试的条件见 [ASR 验证记录](docs/ASR_VALIDATION.md)。

```powershell
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets --features oddly-voice/screenshots
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo test --locked -p oddly-core --test plugin_docs -- --ignored
git diff --check
```

主分支推送版本变更可能自动发版。一般开发保留现有版本与签名配置。不要提交个人数据、外部插件、参考目录、私钥或本地 HANDOFF.md。遵循当前会话的交接规则。

工作流参考 [pstack](https://github.com/cursor/plugins/tree/main/pstack) 的任务分流和实测验证方法，按本仓库重写，可单独使用。
