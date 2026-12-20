# ForgeDesk 原生接入预演

首批迁移范围与验证结果见 [TurnForge 对 ForgeDesk 的答复](p0.md)。完整需求对照见 [ForgeDesk 智能体运行层能力确认单](capabilities.md)，其中列出了当前接口、原生透传范围和迁移条件。

## 从旧版 ForgeDesk 迁移到原生预览版

从 TurnForge 根目录运行。准备两份可信的 ForgeDesk 源码，均须包含 `src/acp_tests.rs`、`Cargo.toml` 和 `Cargo.lock`。旧版须直接使用 TurnForge `1051d50` 与 acp-client `29ad5a2`。新版使用相邻的 `../turnforge/bindings/native/preview`，启用 `chord`，并自带交互隔离测试。两版的工作区身份和 SQLite 格式应保持兼容。

需要 Python 3.9+、Git、tar、Rust、桌面编译依赖、离线 Cargo 缓存和本地 acp-client 仓库中的目标提交。先在新版 ForgeDesk 下运行 `bash scripts/build-test-peer.sh` 准备锁定的模拟端。需要时用 `--peers DIR` 指定两个测试程序所在目录。若机器依赖本地链接目录，先按下文设置 `LIBRARY_PATH`。

```sh
python3 validation/forgedesk/migration.py --legacy-desk ../forge-desk-legacy ../forge-desk ../acp-client
python3 validation/forgedesk/migration.py --legacy-desk ../forge-desk-legacy --preview-rev c4cfe96 ../forge-desk ../acp-client
```

第一条使用桌面基线 `cae28e8`，第二条使用推荐候选 `c4cfe96`，预览包测试额外开启 `codex-reconcile`、`runtime-events`、`runtime-mcp` 和 `native-events`。指定 `d980a0a` 时开启前三项。指定 `6b809e9` 时仅额外开启前两项。还可指定 `647fc4c` 或 `edb3ee4`，仅额外开启 `codex-reconcile`。桌面应用仍按其自身清单选择功能。两次各自创建临时数据库。`--legacy-desk` 自动开启预览。对应的[验证脚本](migration.py)按下列顺序执行。

1. 复制两套应用源码，从完整 Git 提交归档提取 acp-client。检查旧锁文件、实际依赖路径和新应用的直接依赖。即使使用别名，也不允许新版直接引用 acp-client 或 ACP SDK。
2. `forge-desk-seed` 用旧依赖建库，`forge-desk-reopen` 使用新版应用重开同一文件。不同的测试二进制共用 Cargo 依赖缓存。两次使用相同的模拟端路径、工作区和会话标识。旧版追加[交互隔离](isolated_interactions.rs)和[数据库迁移](migration.rs)测试，新版只追加迁移测试。脚本检查关键测试名称及通过状态。
3. 复核旧回执回放零发送、原生历史缺失零新建、队首顺序、附件快照、断线后零重试。新版还必须通过账号隔离、关窗清理和直接依赖检查。
4. 使用所选提交构建运行时模拟端并运行预览包回归。模拟端按完整提交隔离在 `target/validation/runtime-peers/` 下，避免切换版本时误用同名旧程序。最后用[单依赖调用方](consumer.rs)读取临时库，核对两个观察者、旧会话、配置、工具统计、上下文、回放无新用量、审批和表单。所有数据库和源码写入均在临时副本中。

## 验证固定提交的候选包

准备含有 `c4cfe96a021d3ad5a9219d685331b5d7bde8b0dd` 的本地 acp-client Git 仓库。运行下面任一命令。第一条只生成本机候选包，输出目录须为新目录。第二条独立创建临时副本，按上文步骤执行完整桌面回归。

```sh
python3 validation/forgedesk/candidate.py target/validation/native-candidate
python3 validation/forgedesk/migration.py --git-candidate --legacy-desk ../forge-desk-legacy ../forge-desk ../acp-client
```

[生成脚本](candidate.py) 复用预览清单的功能与依赖、标准入口 `src/lib.rs` 和共享测试。候选包直接使用本地 Git URL 和完整提交，acp-client 工作区的未提交修改不会进入构建。首次生成允许 Cargo 填充缓存，随后可用 `cargo test --frozen` 验证。候选包内保留本机核心库绝对路径，适合本机试用。不要提交生成的目录或将其中的本机路径写入正式清单。

`--git-candidate` 在临时副本中把 ForgeDesk 引用从 `bindings/native/preview` 改到 `bindings/native`，保持应用实现与 Cargo 功能选择不变。Cargo 更新两份临时锁文件后，脚本检查是否只有一份 acp-client、完整提交是否匹配，以及除来源行外是否有任何变化。模拟端使用单独的源码归档和 Cargo 工作区。实际项目清单和用户数据库保持原样。

正式切换需要先验证上游 Git 地址可拉取该提交，再用远端地址更新稳定清单和锁文件，复跑桌面重开及多平台验证。原有 `bindings/native` 在此之前继续锁定 `29ad5a2`。

## 验证三个 crate 的接入

`--crate-candidate` 在临时副本中模拟版本依赖，检查当前源码打包后能否被 ForgeDesk 使用。复用上面的桌面依赖和模拟端。需要支持多包打包的 Cargo，本次验证使用 Cargo 1.100.0。

```sh
python3 validation/forgedesk/migration.py --crate-candidate --legacy-desk ../forge-desk-legacy ../forge-desk ../acp-client
```

1. [打包脚本](crates.py) 使用固定提交的 acp-client、当前核心库和统一运行时入口。它只在临时清单中启用注册表发布配置，排除协议示例和测试进程。`cargo package --workspace --offline` 同时打包三个 crate，并让 Cargo 验证解包后的构建。
2. 检查 `turnforge-native` 的规范化依赖与两个上游版本一致，未残留 Git 地址或路径。临时应用只声明下方这一项运行时依赖。版本号仅用于预演，尚未在 crates.io 上发布。

```toml
[dependencies]
turnforge = { package = "turnforge-native", version = "=0.1.0", features = ["chord"] }
```

3. 在临时应用的 `.cargo/config.toml` 中通过 `[patch.crates-io]` 选择 Cargo 验证过的解包目录，并用 `cargo tree` 校验每个包的实际来源。旧版先建库，新版重开同一份数据库。独立单依赖应用再次检查回放、统计、配置和交互。产物位于 `target/validation/cargo-check/package`，仅供本机验证。

### 发布与验收

[Cargo release 工作流](../../.github/workflows/cargo-release.yml) 仅手动触发。默认只验证和预演。上传须显式开启 `publish`，使用下表中与版本对应的标签。只有上传步骤读取 `CARGO_REGISTRY_TOKEN`。Node、Python 和 acp-client 分别维护自己的发布流程。

| 包 | 版本 | 上传标签 | 依赖条件 |
| --- | --- | --- | --- |
| turnforge | 0.1.5 | `v0.1.5` | 可独立验证和发布 |
| turnforge-native | 0.1.0 | `turnforge-native-v0.1.0` | crates.io 可解析 turnforge 0.1.5 和 acp-client 0.1.0 |

- 两个 TurnForge 包均使用 [MIT 许可](../../LICENSE-MIT)。`python3 validation/forgedesk/candidate.py --registry <新目录>` 生成与工作流一致的原生包。该目录只保留版本依赖，不能直接上传本地预览或兼容入口。
- 如果 ForgeDesk 的锁文件仍固定本地核心包 0.1.4，迁移脚本只在重开数据库的临时副本中更新这一项。旧版建库使用原始锁文件。实际切换时需由 ForgeDesk 一并更新并提交应用锁文件。
- `turnforge` 和 `acp-client` 可以分别发布。后者需要包含本次实测的 `runtimes` API。确认两个上游包可从注册表解析后，再发布 `turnforge-native`。预览清单保留本地路径与版本约束，参见 [Cargo 的多来源依赖](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#multiple-locations)。发布原生包时使用完整的 `src/lib.rs` 和配套模块，旧兼容入口和单独的预览目录都不能直接替代完整包。
- 使用正式清单分别执行 [cargo publish --dry-run](https://doc.rust-lang.org/cargo/reference/publishing.html#before-publishing-a-new-crate)，核查实际打包文件和警告。正式发布后，用没有路径覆盖的干净项目从 crates.io 安装并复跑桌面验收。受控模拟端不验证用户实际 CLI 的安装、登录和模型权限。

## 旧版直连兼容模式

如需单独比较底层依赖，省略 `--legacy-desk` 并将第一个位置参数指向旧版。两阶段均使用旧应用，重开阶段替换底层依赖。默认候选为 `dc5bf21`，附加 `--preview` 时为 `cae28e8`。此模式不能验收新版桌面迁移。

```sh
python3 validation/forgedesk/migration.py --peers ../forge-desk/target/test-peer/bin ../forge-desk-legacy ../acp-client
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
