# ForgeDesk 原生接入预演

首批迁移范围与验证结果见 [TurnForge 对 ForgeDesk 的答复](p0.md)。完整需求对照见 [ForgeDesk 智能体运行层能力确认单](capabilities.md)，其中列出了当前接口、原生透传范围和迁移条件。

## 验证单包迁移

从 TurnForge 根目录运行，准备两份可信的 ForgeDesk 源码。旧版直接使用 TurnForge `1051d50` 与 acp-client `29ad5a2`。新版可使用原有本地预览路径、相邻根包或下方的版本依赖。两份源码都要有 `src/acp_tests.rs`、`Cargo.toml` 和 `Cargo.lock`。新版应已有交互隔离回归测试。

正式迁移只需保留如下运行时依赖。删除对 `turnforge-native` 的包别名，保留现有导入路径，重新生成并审阅宿主锁文件。数据库、原生会话 ID、账号、配置与队列身份不变。

```toml
[dependencies]
turnforge = { version = "=0.1.5", features = ["native", "chord"] }
```

先在新版 ForgeDesk 中运行 `bash scripts/build-test-peer.sh`。脚本需要 Python 3.9+、Git、Rust、桌面编译依赖和离线 Cargo 缓存。使用 `--peers DIR` 可指定桌面模拟端所在目录。先用 `cargo fetch --locked` 准备根包依赖。

```sh
python3 validation/forgedesk/migration.py --legacy-desk ../forge-desk-legacy ../forge-desk
```

[迁移脚本](migration.py) 只修改临时副本。先核对旧版 Git 锁定来源，构建旧应用并写入测试数据库。在新版副本中切换至根包，核对实际依赖树，拒绝直接引用协议库或旧包。两次运行均使用受控模拟端。最后运行只依赖 TurnForge 的[独立应用](consumer.rs)，核对原生回放、用量、审批、表单和附件。`--preview` 与 `--git-candidate` 兼容旧命令，均验证当前根包。早期 `--preview-rev` 版本矩阵已由固定上游依赖取代。

## 验证归档和正式版本

两种模式均核对 crates.io 的 acp-client 版本和校验和，无需本地 acp-client 仓库。旧版建库仍使用原来的 Git 锁文件与模拟端。

```sh
python3 validation/forgedesk/migration.py --crate-candidate --legacy-desk ../forge-desk-legacy ../forge-desk
python3 validation/forgedesk/migration.py --published --legacy-desk ../forge-desk-legacy ../forge-desk
```

- `--crate-candidate` 运行 [Cargo 打包检查](crates.py)。只覆盖尚待发布的 TurnForge，验证原生模块、MIT 许可和可选的版本依赖。旧命令末尾的客户端目录参数仍可传入，脚本不读取该目录。
- `--published` 使用与根包版本完全一致的公开发行版，不注入路径覆盖。首次解析允许联网，之后离线运行测试。检查桌面副本和独立应用的锁文件，确认两个运行时包都来自 crates.io。

## 发布和兼容

[发布工作流](../../.github/workflows/cargo-release.yml) 只发布 `turnforge`。默认执行预演，上传需显式开启 `publish` 并选择匹配的 `vX.Y.Z` 标签。发布前应确认 crates.io 可以解析 acp-client 的精确版本。工作流先测试原生功能和独立功能，再执行 `cargo publish --dry-run --locked --features native,chord`，最后用干净应用验证安装。只有上传步骤读取令牌。

单独验证旧应用与新核心库的兼容性时可省略 `--legacy-desk`。此时保留旧应用的直接协议连接，只替换重开数据库时的核心库。

```sh
python3 validation/forgedesk/migration.py --peers ../forge-desk/target/test-peer/bin ../forge-desk-legacy
```

## 旧版遥测预演

下述补丁仅适用于旧版直连应用。在 Linux 上准备可信的本地 ForgeDesk 源码、Cargo 依赖缓存、桌面编译依赖、Python 3 和 `patch`。两个测试程序由 ForgeDesk 的 `scripts/build-test-peer.sh` 提供。以下命令从 TurnForge 根目录运行。

```sh
python3 validation/forgedesk/check.py ../forge-desk-legacy
```

[检查脚本](check.py)复制桌面端的清单、锁文件和源码到 `target` 下的临时目录，应用[用量补丁](usage.patch)，核对 Cargo 使用当前 TurnForge 路径。第一轮沿用桌面项目的依赖并运行全部测试。第二轮只在临时副本加入 `tracing`、`tracing-subscriber` 和[用量测试](probe.rs)，在独立测试进程采集日志。该轮 Cargo 会按本地缓存重新解析测试依赖。两轮都使用本地协议测试程序，无需登录或调用模型。

本机只有版本化的 `libxkbcommon-x11.so.0` 时，如果 ForgeDesk 已经准备了对应的链接目录，可在命令前设置 `LIBRARY_PATH="$PWD/../forge-desk/target/ui-test/lib"`。

## 观察结果

测试在调用端为 Codex 和 ACP 分别建立父 span，使用当前线程的订阅器。`Job::launch` 在派发前捕获 `TraceContext`，工作线程用 `in_scope` 执行。两组用量必须包含各自的父 span，不能混入另一引擎的记录。


| 测试程序 | 可用数据 | 记录方式 |
| --- | --- | --- |
| Codex 新线程 | 本轮 500 tokens，最近一次调用占用 25 / 200 | 使用 `turn_usage()` 上报本轮增量，分开记录上下文 |
| Codex 恢复线程 | 缺少本轮基线，仍有 25 / 200 的上下文占用 | 省略本轮计数 |
| ACP stdio | 会话累计 25 tokens，上下文占用 20 / 128 | 标注 `UsageScope::Session`，不作为本轮增量累加 |

这些数值来自测试程序，只用于检查统计口径。表中 `UsageScope::Session` 仅对该 ACP 测试程序成立，统计区间不明时使用 `UsageScope::Snapshot`。迁移后的 ForgeDesk 直接使用 `Reply.usage`，不用套用此补丁。桌面宿主在发起任务前配置订阅器和输出目标。已有任务回执继续用于去重和恢复，原生工具授权不变。
