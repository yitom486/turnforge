# Durable 中断与恢复验证

建议保留 TurnForge 现有的请求恢复机制。对结果不明的外部写入，先通过引擎或宿主核对。无法核实时，保持待核对状态。宿主需要单个工具写入的恢复时，可以显式开启 `durable-effects`，通过 [EffectScope](../../src/durable.rs) 使用已有的 agent-effects 运行时。目前没有引入第二套执行记录或常驻进程。

## 进程重启后发生了什么

在 Linux x86_64、Rust 1.100.0 上，三个独立工程的 17 项测试连续三轮通过，rustfmt 与 Clippy 均通过。测试断言各库的实际行为，包含对重复写入的复现。表内数字为整个场景的 **请求次数 / 生效写入次数**，包括中断、重启、必要的显式核对和最终重放。

| 场景 | [TurnForge 0.1.4](turnforge/src/main.rs) | [agent-effects 0.2.1](effects/src/main.rs) | [durare 0.5.0](durare/src/main.rs) |
| --- | --- | --- | --- |
| 步骤已开始，发送前退出 | 待核对，确认未发送后换新 ID，1 / 1 | 待核对，确认未发送后用原键重试，1 / 1 | 自动重跑，1 / 1 |
| 外部已写入，本地未记回执，接收端不去重 | 核对后补录，1 / 1 | 核对后补录，1 / 1 | 自动重跑，**2 / 2** |
| 同一中断点，接收端按键去重，调用方未声明支持 | 核对后补录，1 / 1 | 核对后补录，1 / 1 | 自动重跑，2 / 1 |
| 本地提交后退出 | 重放结果，1 / 1 | 重放结果，1 / 1 | 重放结果，1 / 1 |
| 已完成的同一 ID 改用不同输入 | 拒绝，Conflict | 拒绝，InputMismatch | 返回旧结果，未再次调用 |

[额外测试](effects/tests/declared.rs)中，将 `agent-effects` 的 `remote_idempotency(true)` 与实际按键去重的接收端配套使用。外部写入后中断，重启自动重试，两次请求使用同一个键，写入仅生效一次。只有下游真正执行去重时，才应声明这项能力。

[共享存储隔离测试](effects/tests/scopes.rs)让六个授权范围复用同一 SQLite 文件、工具名、调用 ID 和输入，依次改变运行配置、账号、通道、会话名和工作区。各自首次执行取得不同的幂等键，再次调用只重放本范围的回执。

## 测试边界

[共用测试](restart.rs)在独立临时目录内启动子进程。每个子进程打开同一份测试数据库。[模拟接收端](fixture.rs)将请求和生效写入分别写入文件并调用 `sync_all`。子进程在指定位置调用 `process::exit`，父进程确认退出码后再启动恢复进程。首次恢复若要求核对，测试先断言未增发请求，再由另一个进程读取模拟接收端记录作出决策。

- TurnForge 使用 `Harness::begin/bind/complete`。模拟接收端能证明写入已完成时补录回执。确认原进程已退出且从未发送时才放弃旧请求并批准新请求。
- agent-effects 经 TurnForge 的 `EffectScope::write` 选择 `IrreversibleWrite`，重启时通过手动时钟推进 120 秒模拟租约过期，执行 `recover`。需要核对时显式选择 `Applied` 或 `Retry`。
- durare 通过 `recover` 恢复工作流，工具调用使用 `StepCtx::idempotency_key_for`。不具备幂等性的写入需要额外防重措施。宿主若要求同一 ID 绑定同一输入，也需要单独校验。

测试没有调用真实 CLI 或远端服务，未覆盖并发恢复、机器断电、网络延迟或 CLI 内部步骤。真实接收端查询不到记录时，仍可能有请求在途，不能据此直接重发。

## Cargo 兼容性

[依赖探针](compatibility.py)在临时工程中分别运行 `cargo check --offline`。TurnForge 默认使用 rusqlite 0.44.0，要求 libsqlite3-sys `^0.41.0`。两个候选 SQLite 后端要求的版本均不相交，Cargo 无法在同一依赖图中同时解析两个声明 `links = "sqlite3"` 的包。

| 候选 | TurnForge 默认配置 | 关闭 TurnForge 默认功能 |
| --- | --- | --- |
| agent-effects 0.2.1 核心库 | 通过 | 未测 |
| agent-effects-sqlite 0.2.1，SQLx 0.9.1 | 冲突，要求 `>=0.30.1, <0.41.0` | 通过 |
| durare 0.5.0 SQLite，SQLx 0.8.6 | 冲突，要求 `^0.30.1` | 通过 |

另测了两种只启用 `acp-runtime`、关闭默认功能的宿主配置。分别加入 agent-effects-sqlite 或 durare SQLite 均可编译。这个组合允许宿主选择自己的驱动，无需降级 TurnForge 的 rusqlite。编译检查证明依赖可以共存，宿主仍需接入 `ExecutionStore`。启用兼容入口 `acp`、`mcp` 或其他依赖重新开启 `sqlite` 时，仍受上表的版本限制。

另有一组模拟宿主同时打开 `acp-runtime`、`chord`、`durable-effects` 和 `code-mode`，关闭默认功能，加上 `agent-effects-sqlite 0.2.1` 后通过 Cargo 编译检查。工具回执与 ACP 请求存储的职责独立，测试未将两者拼成跨库事务。

## 复现

从仓库根目录顺序运行。首次构建需要下载依赖。三个工作区各自锁定依赖，使用同名测试程序。最后的探针使用本地 Cargo 缓存，遇到上述两组冲突会打印 Cargo 诊断并继续。

```sh
set -e
for p in effects turnforge durare; do
  manifest="validation/durable/$p/Cargo.toml"
  cargo fmt --manifest-path "$manifest" -- --check
  cargo clippy --locked --manifest-path "$manifest" --target-dir target/validation --all-targets -- -D warnings
  for i in 1 2 3; do
    cargo test --locked --manifest-path "$manifest" --target-dir target/validation -- --nocapture
  done
done
python3 validation/durable/compatibility.py
```

## 同一进程中使用 rusqlite 和 agent-effects-sqlite

在隔离的 TurnForge 副本中，rusqlite 0.43.0 与 SQLx 0.9.1 均解析到 libsqlite3-sys 0.40.0。生产源码保持原样。旧版扩展错误码直接返回 i32，因此在副本的 `tests/workflow_transactions.rs` 中去掉了一处 `.get()`，仍断言同一外键错误码。主项目继续使用 rusqlite 0.44.0。

- 仅调整驱动和测试断言后，默认配置通过 54 项测试，工作区全功能配置通过 80 项，包含本地模拟 ACP 测试。两个配置有重叠。
- 加入 [同进程测试](coexist.rs) 和测试依赖后，工作区全功能配置通过 81 项，0 失败，0 忽略。测试通过 `spawn_blocking` 调用同步 Harness，同时打开 agent-effects 的 SQLite 后端。两个独立的临时文件分别保存不同的回执。关闭再打开后，两边都返回原回执，模拟工具累计只执行一次。
- 本次验证仅覆盖两个库在同一个 Linux 进程中共存。未验证共用数据库文件、跨库事务或旧版 SQLite 的性能。此前的[驱动基准](../sqlite/README.md)使用 rusqlite 0.44.0。需要这组依赖的宿主可再评估降级成本，无需预先更换默认驱动。

在仓库根目录复现，需提前安装本地 ACP 夹具依赖。以下命令仅编辑 target 下的副本。使用 GNU sed 和当前仓库的清单布局。

```sh
set -e
mkdir -p target
d=$(mktemp -d "$PWD/target/rusqlite-probe.XXXXXXXX")
cp -R Cargo.toml Cargo.lock README.md src tests "$d/"
for name in controls core node python; do
  mkdir -p "$d/bindings/$name"
  cp -R "bindings/$name/Cargo.toml" "bindings/$name/src" "$d/bindings/$name/"
done
cp bindings/node/build.rs "$d/bindings/node/"
(
  cd "$d"
  sed -i '/^rusqlite = /s/0.44.0/0.43.0/' Cargo.toml
  sed -i 's/err.extended_code.get()/err.extended_code/' tests/workflow_transactions.rs
  cargo update -p rusqlite --precise 0.43.0
  cargo test --locked
  cargo test --locked --workspace --all-features -- --include-ignored
)
cp validation/durable/coexist.rs "$d/tests/"
(
  cd "$d"
  sed -i '/^\[dev-dependencies\]/a agent-effects = "=0.2.1"\nagent-effects-sqlite = "=0.2.1"\nsqlx = { version = "=0.9.1", default-features = false }' Cargo.toml
  cargo test --workspace --all-features -- --include-ignored
  cargo tree --locked -i libsqlite3-sys --all-features
)
```
