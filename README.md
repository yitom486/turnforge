# TurnForge

TurnForge 为上层应用提供可组合的 Rust 智能体运行能力。宿主可以沿用自己的会话、存储和调度策略，按需接入执行恢复、追踪和进程内 Chord。ACP 连接通过 AgentPools 和 acp-client 复用用户安装的智能体，Code Mode 按引擎声明透传。

## 使用 TurnForge

Rust 应用只需声明 `turnforge`。原生 CLI 连接、目录和会话组由 `native` 启用，桌面多窗口订阅再启用 `chord`。通过 crates.io 接入时使用以下配置。

```toml
[dependencies]
turnforge = { version = "0.1.6", features = ["native", "chord"] }
```

相邻工作区联调时将 `version = "0.1.6"` 换成 `path = "../turnforge"`。应用无需直接依赖 acp-client 或 ACP SDK。`turnforge::native` 提供独立轮次与引擎扩展，`turnforge::runtime` 提供目录和会话组，`turnforge::tracked` 将长连接接入 Durable 与 Telemetry。

需要保留旧版接口的项目可以继续固定 Git 标签。

```toml
[dependencies]
turnforge = { git = "https://github.com/yitom486/turnforge.git", tag = "v0.1.4", features = ["acp"] }
```

[Node.js / Bun](bindings/node/README.md) 和 [Python](bindings/python/README.md) 通过原生模块使用同一套 Rust 实现。可从 [GitHub Releases](https://github.com/yitom486/turnforge/releases) 下载与平台匹配的安装包。

### 当前源码的按需接入

[原生接入](bindings/native/README.md)与[长连接](bindings/native/preview/README.md)共用根包的执行存储。已有应用可参照 [ForgeDesk 迁移验证](validation/forgedesk/README.md)切换依赖并复用 SQLite 回执。`native` 复用用户安装的 CLI，`acp-runtime` 和 `acp` 保留原有 AgentPools 桥接语义。

下表针对本地源码。上面的发布标签仍沿用原有的 `acp` 入口。只使用轻量功能时，在依赖上设置 `default-features = false`，并检查同一程序中其他依赖是否又启用了 `sqlite`。

| 宿主需要 | Cargo 功能 | 使用方式 | 启用内置 SQLite |
| --- | --- | --- | --- |
| 原生 CLI、目录、会话组 | `native` | `native::Agent`、`runtime::discover`、`tracked::TrackedGroup` | 否 |
| 可选原生扩展 | `codex-reconcile`、`runtime-events`、`runtime-mcp`、`native-events` | 分别启用核对、任务事件、原生 MCP、受信任宿主事件。均隐含 `native` | 否 |
| 自有运行时和执行存储 | 不开启额外功能 | `Harness::with_store`、`Runtime`、`Session` | 否 |
| 已有 ACP 连接，只需校验和发送控制请求 | `session-controls` | `session_controls::plan` 或 `dispatch`，由宿主提供发送函数 | 否 |
| 宿主只需执行单轮并保存会话引用 | `acp-runtime` | `acp::run_acp`，无需实现存储接口 | 否 |
| 通过 ACP 发起请求，自行保存执行状态 | `acp-runtime` | `Harness::with_store` 和 `ask_acp`，包含会话控制 | 否 |
| 进程内调用、状态和事件订阅 | `chord` | `chord::Host` | 否 |
| 自带 agent-effects 运行时的工具写入 | `durable-effects` | `durable::EffectScope` | 否 |
| 显式启用本地 QuickJS | `code-mode` | `code_mode::LocalCodeMode` | 否 |
| 本地执行记录和工作流 | `sqlite`（默认） | `Harness::open` | 是 |
| 沿用完整 ACP 接入 | `acp` | 等价于 `acp-runtime` 加 `sqlite`，支持 `SharedAcp` | 是 |
| 沿用内置记忆 MCP 服务 | `mcp` 或 `mcp-stdio` | 独立于 ACP 按需启用 | 是 |

例如，宿主已有存储，希望通过 ACP 调用智能体并将能力暴露给本地组件。假设 TurnForge 在相邻目录，可这样声明依赖。

```toml
[dependencies]
turnforge = { path = "../turnforge", default-features = false, features = ["acp-runtime", "chord"] }
```

`ask_acp` 是同步调用，仍需可用的 ACP 桥与智能体。宿主已有活动连接时，`session-controls` 可以直接复用该连接，无需新建桥。启用 `acp-runtime` 不会自动安装存储适配器、队列或追踪导出器。

### 宿主自行管理会话和执行记录

当前源码提供 [Rust `acp::run_acp`](src/adapters/acp/direct.rs)、[Node.js / Bun `runAcp`](bindings/node/README.md#直接执行一轮) 和 [Python `run_acp`](bindings/python/README.md#直接执行一轮)。三端都可以直接发送一轮，沿用原生 Code Mode、附件、事件、审批和取消。每次调用独立打开和关闭 ACP 连接，保留引擎原生会话。此路径不打开 TurnForge 数据库，不写入第二份聊天记录。Node 和 Python 的完整安装包仍含 SQLite 兼容功能。

1. 首轮省略恢复引用。宿主从可信配置提供 `key`、`profile` 和引擎参数，按账号和原生存储目录区分 `profile`。收到完整结果后保存 `session`。返回值还包括 `output` 和可选的 `usage`，缺失的测量值保留为空。
2. 后续将完整 `session` 作为 `resume` 传回。三端可交换相同的 JSON 引用。恢复前核对工作区、主体、频道、会话名、运行时和配置名，恢复失败直接报错。引用可被修改，宿主须先鉴权，从可信存储读取引用，禁止直接采信客户端或模型提交的引用和引擎配置。
3. 宿主负责串行化、去重和异常核对。`request` 仅关联事件，同一请求再次调用会再次执行。首次调用中断可能拿不到原生会话引用，外部操作仍可能已经生效。遇到结果不明时先核对，避免盲目重发。需要派发前记录会话和执行票据时，使用 `Harness` 配合宿主的 `ExecutionStore` 或内置 SQLite。

### 0.1.4 会话控制

宿主已经持有 ACP 会话时，复用当前连接即可。Rust 通过 `session_controls::dispatch` 生成并发送受限的会话请求。Python 的 `control_session(state, command, send)` 使用相同规则。Node 原生包和 [便携控制包](bindings/controls/README.md) 都提供 `controlSession(handle, command, host)`，后者内嵌同一份 Rust 规则，适合随 Bun 编译到跨平台网关。便携包只包含控制能力，工作流、记忆与 SQLite 仍由原生库提供。

从 acp-client 0.4.10 的 `session/capabilities` 获取当前会话，绑定宿主确认的 `active` 和 `registeredTools`。宿主负责鉴权与串行调度，不能将模型输入转为权限变更。支持查询能力、命令和配额，即时追加、取消、按检查点分支、压缩、切换模式和配置、调整审批以及撤销工具信任。Codex 会话回退与 Claude 文件回退使用不同操作，文件回退须独立确认。Pi 按会话能力决定是否即时追加，OpenCode 的队列由宿主负责。不支持的操作在发送前返回错误。

### 从 0.1.2 升级

0.1.3 起，Rust、Node.js / Bun 和 Python 都用 `turnforge` 导入，入口类保留 `Harness`。MCP 程序和内置服务名变更为 `turnforge-memory`，Chord 本地服务名变更为 `turnforge.conversation`。升级前备份数据库并同时更新宿主与工具的启动配置。宿主首次打开旧库时迁移内置记忆工具的授权，原有会话范围不变。

## Rust 进程内 Chord 原型

本地源码可单独开启 `chord`，同时设置 `default-features = false`。无需 SQLite、Node、额外进程或常驻任务。见 [Rust 调用示例](src/chord.rs)。这是进程内的类型化接口，与 Node 侧的 [Pi Chord 适配器](bindings/node/chord.mts) 独立，不实现 Pi 传输协议、热重载或持久化文档。

- 宿主为每个引擎、账号和会话单独创建 `chord::Host`，在处理函数中绑定可信连接与权限。仅向获授权的调用方分发 `reference()`。宿主负责并发策略，处理函数通过当前执行器运行，沿用调用方的追踪上下文。
- 只读窗口使用 `Host::observer()`，无需分发调用权限。仅需发布状态和事件时可直接创建 `chord::Publisher`。观察者可以独立等待 `changed()`，发布端关闭后仍能读取 `snapshot()`。原生任务的用法见[多窗口只读订阅](bindings/native/README.md#多窗口只读订阅)。
- `watch()` 保留最新状态。读取后及时释放借用，避免阻塞更新。`subscribe()` 只接收后续事件，慢订阅者遇到 `Lagged` 时重新读取状态。状态和事件各自更新，不能作为持久执行回执。
- `call()` 为每次调用传入独立的取消令牌。释放宿主会使旧引用失效，并请求所有在途调用停止。丢弃已经派发、仍在等待的调用 Future 时，只请求该次调用的子任务停止。已完成调用的令牌会解除关联。处理函数需主动响应取消，调用方不能仅凭取消信号重试外部写入。
- `Host::new` 适用于任意回复类型。处理函数返回 `Result` 且需要区分业务成功和失败时，使用 `Host::with_result_handler`。两种构造方式都保留原始回复，调用者可分别处理外层的 Chord 错误与内层业务错误。

## 可选的工具级恢复与 Code Mode

以下两个 Rust 功能均默认关闭，可分别使用。只需 ACP 原生能力时，两者均可省略。

### 工具写入的恢复

宿主已使用 `agent-effects = "=0.2.1"` 时，开启 `durable-effects`。用可信的 `Key` 和能区分引擎与账号的稳定 profile 创建 `durable::EffectScope`。同一次外部写入的所有重试沿用同一个调用 ID。同一请求内多次写入应各有自己的 ID。

```rust
# #[cfg(feature = "durable-effects")]
# fn prepare<S: agent_effects::EffectStore>(runtime: &agent_effects::Runtime<S>)
#     -> turnforge::Result<agent_effects::EffectBuilder<S>> {
use turnforge::{Channel, Key, durable::EffectScope};
let key = Key::new("workspace", "owner", Channel::Topic, "session");
let scope = EffectScope::new(&key, "codex/account-a")?;
let write = scope.write(runtime, "ticket.create", "turn-7/write-1", &"ticket input")?;
# Ok(write)
# }
```

`write` 返回社区库的 `EffectBuilder`。宿主调用 `.run(...)`，在回调中执行实际工具并传递 `ctx.idempotency_key()`。默认按不可逆写入处理。只有接收端确实执行去重时才声明 `remote_idempotency(true)`。同一工具和调用 ID 更换输入将触发上游输入校验。未确认的结果必须核对，不能因脚本超时或取消重放整段脚本。

需要关联跨任务追踪时，用 `write.run(turnforge::durable::traced_action(action))`。在发起写入时包装回调，每次调用独立捕获订阅器和父 span。通过本地 Code Mode 调用工具时，TurnForge 会在工具任务中恢复调用方的追踪上下文。[组合测试](validation/durable/effects/tests/composition.rs)展示了 Chord、QuickJS 和单次写入的完整示例。第三方库与宿主可能自行记录工具名和其他字段，采集端应按目标过滤。

宿主负责运行时、存储、审批和恢复。输入与回执可能按原文持久化，凭据留在宿主。不要给已有执行记录再建一份副本，也不要把已有的外部幂等键直接切换到新命名空间。若使用 `agent-effects-sqlite 0.2.1`，需避免同时开启当前内置 SQLite。可组合 `default-features = false`、`acp-runtime` 和 `durable-effects`。

### 原生优先，宿主按需提供本地工具

`AcpEngineConfig::code_mode` 由 AgentPools 传给 acp-client 协商。设为 `Some(true)` 请求开启，`Some(false)` 请求关闭，`None` 保留底层默认值。未声明 PTC 的引擎维持原生工具模式。即使编译了 `code-mode`，ACP 也不会自动启动本地执行器。

宿主选择本地执行时，开启 `code-mode` 并使用 `rmcp-router = "=0.13.0"`，本机构建需要 C 编译器。每个授权范围单独创建一个 `LocalCodeMode`。只把获准的工具加入目录，显式设置路由或分组的 `Exposure::CODE_MODE_ONLY` 或 `Exposure::ALL`。以下示例从已有目录和调用器生成只读执行器。

```rust
# #[cfg(feature = "code-mode")]
# fn local(manifest: &rmcp_router::RouterManifest, invoker: std::sync::Arc<dyn rmcp_router::codemode::ToolInvoker>)
#     -> Result<turnforge::code_mode::LocalCodeMode, turnforge::code_mode::Error> {
use rmcp_router::codemode::ExecutionConfig;
use turnforge::code_mode::LocalCodeMode;
let config = ExecutionConfig::builder()
    .read_only_only(true)
    .max_tool_calls(8)
    .max_concurrent_executions(2)
    .timeout(std::time::Duration::from_secs(3))
    .build();
let local = LocalCodeMode::new(manifest, invoker, config)?;
# Ok(local)
# }
```

`declarations()` 返回过滤后的 TypeScript 声明。`execute(code, &cancel).await` 每次使用独立 QuickJS 环境，可直接传入 Chord 子令牌。实例达到并发上限时立即返回 `Error::Busy`，上限 0 沿用上游的不限并发语义。脚本失败、超时和取消保留在 `ExecuteOutput` 中，调用方应检查 `ok` 与 `error`。

可在创建后调用 `local.with_revocation(token.clone())`，为一个授权范围绑定独立的撤销信号。`token.cancel()` 会请求中止该范围内的活动脚本并拒绝后续执行。每次执行仍有自己的取消信号。参见[原生 MCP 与会话撤权](bindings/native/preview/README.md#原生-mcp-与会话撤权)。

目录提供元数据，实际调用由宿主的 `ToolInvoker` 负责。每次派发前都要校验身份、权限和参数，权限变化时更新目录。工具注解只供过滤。脚本、输出及日志可能含敏感信息。进程内执行与宿主共享进程资源，未验证恶意脚本隔离。

## 核心与适配器

默认使用 `Harness::open(path)` 打开 SQLite。需要替换存储时，使用 `Harness::with_store(store)`。直接调用 `ask` 和从队列执行 `run_next` 共用发送、关闭和结果确认流程。每次调用由宿主提供运行时。

| 模块 | 职责 |
| --- | --- |
| `domain` | 会话标识、请求状态、票据和重放规则 |
| `application` | 校验输入、限制跨用户授权、协调执行和恢复 |
| `ports` | 用 `ExecutionStore`、`ConversationStore`、`MemoryStore`、`WorkflowStore` 约定存储行为，用 `Runtime` 和 `Session` 约定运行时行为 |
| `adapters` | SQLite 事务和迁移、ACP 会话、默认只读的 MCP 服务 |

仅接入执行流程的存储只需实现 `ExecutionStore`。只处理直接调用的宿主可以省略 `claim_next`，默认返回 `Ok(None)`。支持排队的实现需覆盖该方法，原子领取对应会话和运行配置下的请求。替代实现必须原子地领取请求、校验票据和绑定原生会话，保证同一会话最多有一条正在打开或已获准发送的请求。运行时只有在确认请求未发送或执行已停止时才能报告取消。宿主负责检查自己的待核对记录。内置的 `pending` 查询和历史接口另需 `ConversationStore`。

宿主授权特定队首时可用 `Harness::claim_expected` 或 `run_expected`。SQLite 在同一条更新语句中核对队首 ID，队首不符时不改变票据。自带队列可覆盖 `ExecutionStore::claim_expected`，兼容实现先领取再释放不匹配项。自带存储如需保留原生轮次关联，可另行实现 `ports::TurnCheckpointStore`。参见[长连接的队列和核对说明](bindings/native/preview/README.md#指定队首与桌面附件)。

## 会话边界

宿主认证用户后提供工作区、用户 ID、通道和稳定的会话名。四项共同决定逻辑会话。题目编号可以进入每次提问的内容，按专题连续追问时不要把它放进会话名。

```rust
use turnforge::{Channel, Harness, Key};

let db = Harness::open(":memory:")?;
let reading = Key::new("school", "alice", Channel::Topic, "en/reading");
let main = Key::new("school", "alice", Channel::Main, "default");
assert!(db.history(&reading)?.is_empty());
assert!(db.history(&main)?.is_empty());
# Ok::<(), turnforge::Error>(())
```

SQLite v11 为已完成问答添加独立的 `turn_parts` 表。原有 `Turn`、`history`、`history_page` 和全文检索保持纯问答语义。桌面执行入口可用 `Agent::with_history_parts()` 启用结构化记录，或用 `Agent::with_summary` 同时订阅公开摘要。启用后由该入口接管原生细节回调。历史读取使用 `Harness::turn_parts(&key, &requests)`，仅返回该会话中匹配的已完成记录。自定义存储可实现 `ExecutionStore::complete_with_parts` 和 `ConversationStore::turn_parts`，默认沿用纯文本回执。不要将摘要和相对路径发送给只读观察者。

实现 `HistorySearchStore` 的存储可通过 `Harness::search_history(workspace, principal, channel, query)` 查询已完成问答。每个匹配会话只返回首次命中的提问、回复和从 1 起算的已完成轮次序号。SQLite v10 在升级事务内从完成记录构建 FTS5 trigram 外部内容索引，并由触发器同步后续变更。查询按字面文本匹配，一两个字符时在指定范围内逐行匹配。旧版无法读取升级后的数据库，升级前应保留备份。

`history` 只返回该会话的完整问答，`list` 只列出指定用户和通道内有完整问答的会话。主聊天不会自动获得专题历史。跨会话检索、长期学习记忆、工具授权和资料归属由应用决定。数据库含明文消息和内部票据，宿主应使用私有目录并限制访问。不要向终端用户、模型或远程客户端开放数据库、票据或运行配置。

## 调用与故障恢复

每次用户操作生成一个请求 ID，断线重试沿用原 ID 和输入。请求 ID 在所属逻辑会话内唯一。

1. `begin` 返回已完成结果或一张新票据和可选的原生会话 ID。同一会话同时只允许一条正在打开或已获准发送的请求，有排队任务时新的直接调用不能插队。已记录的请求 ID 配上不同输入会报冲突。
2. 打开或恢复原生会话后，发送前调用 `bind`。必须验证成功才能发送。恢复时如果原生 ID 发生变化，立即停止。原生 ID 在同一运行配置下只能绑定一个逻辑会话。
3. 完整回答使用 `complete` 保存。请求执行期间不持有数据库事务。重放已完成请求直接读取结果。
4. 遇到中断，使用 `pending` 查询。若 `dispatched` 为假，确认旧执行已停止后使用 `cancel_open` 释放预留，再重试。若为真，说明已获准发送，无法据此确定引擎是否收到请求。先核对引擎状态和可能的外部副作用。确认完整结果后调用 `complete`，或确认旧执行已停止并决定放弃后调用 `abandon`。放弃会保留原请求 ID，且不会回滚原生会话。不会自动重发状态不明的请求。

启用 `acp-runtime` 或 `acp` 时，`Harness::ask_acp` 封装前三步。宿主传入可信的 `AcpEngineConfig`、取消令牌和稳定的非敏感 profile。profile 应能区分不同智能体、账户及会话存储位置。引擎须支持持久会话和恢复。默认每次新请求打开并关闭一次连接，禁用临时会话，恢复失败时不切换到新会话。仅将非空、以 `end_turn` 正常结束且成功关闭的回复记为完成。错误后检查 `pending`。

## 图片、音频、流式事件与审批

Rust 用户通过 `acp::Prompt { text, images }` 发送文本和有序附件。现有 `images` 字段可混合存放 `Image::new(mime, bytes)` 创建的图片与 `Attachment::audio(mime, bytes)` 创建的音频。支持 PNG、JPEG、WebP、GIF 以及 `audio/wav`、`audio/mpeg`、`audio/flac`、`audio/ogg`、`audio/opus`、`audio/aac` 和 `audio/m4a`。校验类型、文件签名与大小，不解码或转码。每次最多 8 份、单份 8 MiB、合计 16 MiB。底层运行时需支持相应输入，仍应遵守引擎自身的消息大小限制。

- `ask_acp_with` 和 `SharedAcp::ask_with` 直接提问。队列使用 `enqueue_acp_prompt` 和 `run_next_acp_with`，共享句柄对应 `enqueue_prompt` 和 `run_next_with`。原有文本入口继续可用。
- 附件原始字节与请求在同一个事务中保存。历史记录只附带格式、字节数和 SHA-256，不返回附件正文。请求 ID 相同但附件或顺序不同会报冲突。恢复时按顺序验证每份快照，校验失败会回滚领取。数据库含明文附件，纳入私有存储和备份范围。
- `acp::interaction(timeout)` 为每次调用创建独立的发送端和事件接收端。执行线程将发送端交给 `Control { cancel, interaction: Some(live) }`，宿主在另一线程用 `events.recv_timeout` 读取事件。事件携带请求 ID。收到 `permission` 时校验 `data.key`、操作内容和安全警告，通过 `events.respond(id, option_id)` 提交一次性选项或用 `None` 拒绝。
- 只接受该次请求提供的 `allow_once` 和 `reject_once`。超时、取消、身份错配、未知选项或关闭通道均不会授权。普通流可以把审批等待时间设为零。交互通道与自定义 Rust 审批处理器互斥。
- 可信宿主可对本次调用选择 `live.with_auto_approval(true)`，也可对专用配置使用 `config.with_auto_approve_permissions(true)`。自动审批仅选择唯一的 `allow_once`，包括读写文件和命令执行。提问、安全警告及禁止自动授权的请求仍需宿主明确响应。没有可用回调则拒绝。审批策略不随队列入库，领取任务时由宿主决定。
- 事件包含开始、文本增量、工具调用与状态、引擎报告的用量、活动、结束或取消。宿主应及时处理事件，缓冲区持续满一秒会请求取消。部分输出只用于显示，执行结果以最终返回值和持久化状态为准。重放已完成请求只返回原结果，审批和事件均不会重放。
- 自定义存储实现需适配 `ExecutionStore::begin` 和 `ConversationStore::enqueue` 的附件参数，原子保存内容和请求身份。自定义运行时可实现 `Runtime::open_turn`，默认实现拒绝带附件的请求，防止丢失附件后只发送文本。

## 复用 ACP 桥接进程

`acp::SharedAcp::new` 绑定数据库绝对路径、工作区、用户、profile 和完整引擎配置。首次真正执行时通过 AgentPools 的 `SharedAcpEngineBackend` 启动进程。入队、重复请求和空队列读取都不需要启动进程。宿主可以用 `Arc` 跨工作线程共享同一个句柄。不同句柄不共用进程，切换账户、凭据、工具权限或工作目录时应创建新句柄。

每个会话保留自己的原生 ID 和取消令牌。相同会话仍按顺序处理，多个不同会话可以并行。宿主限制并发数，停止时先取消并等待正在执行的操作，再释放最后一个句柄。共享进程退出可能同时影响多个会话，已获准发送的请求仍需逐条核对。

仅对已验证支持并发打开、独立取消、关闭和恢复多个会话的智能体启用共享。当前 `pi-native` 同时只能激活一个会话，创建共享句柄时会明确报错。使用 `Harness::ask_acp` 或 `Harness::run_next_acp` 继续隔离执行。Code Mode 的支持与多会话支持分别判断。

## 持久任务队列

请求队列按单次请求恢复，多步骤任务使用下文的工作流接口。宿主重启后可以继续领取排队的任务，已完成的请求可以按原 ID 重放结果。若发送后断线，必须先核对原执行结果，再决定补录回复、确认取消或放弃。库没有集成 `pi-durable`，也不记录一次模型交互内部各个工具调用的检查点。涉及外部写入的工具仍需自行处理幂等性。

使用 `enqueue` 保存任务。应用重启后按工作区、用户和通道调用 `unfinished`，可以找回从未产生过完整回答的会话。每次调用 `claim_next` 按入队顺序领取一个任务，随后按上面的发送流程调用 `bind` 和 `complete`。每次领取都会换发票据，已释放的旧票据无法发送或写回结果。

```rust
use turnforge::{Channel, Harness, Key, State};

let mut db = Harness::open(":memory:")?;
let key = Key::new("team", "owner", Channel::Topic, "review");
db.enqueue(&key, "local", "r1", "Review the document")?;
db.enqueue(&key, "local", "r2", "Summarize the findings")?;
let claim = db.claim_next(&key, "local")?.unwrap();
assert_eq!(claim.request, "r1");
db.cancel_open(&claim.ticket)?; // 模拟引擎在发送前启动失败
assert_eq!(db.status(&key, "r1")?, Some(State::Queued));
assert_eq!(db.claim_next(&key, "local")?.unwrap().request, "r1");
# Ok::<(), turnforge::Error>(())
```

启用 ACP 后用 `enqueue_acp` 入队，宿主每次调用 `run_next_acp` 最多执行一个任务。配置和密钥由宿主在执行时提供，数据库只持久化配置标识。入队时与执行时应保证标识对应同一个可信配置。宿主负责唤醒工作线程、限制并发和重试频率。各任务独立，存在前置依赖时，宿主应先核对前一项结果再提交下一项。

| 查询到的状态 | 宿主可以做什么 |
| --- | --- |
| `Queued` | 领取任务，或通过 `cancel_queued` 撤销指定请求。 |
| `Opening` | 等待原工作线程。确认原执行已停止后，调用 `cancel_open` 让持久任务回到原队列位置。直接请求则释放预留。 |
| `Sent` | 等待完成或核对结果。禁止仅因超时重发。 |
| `Done` | 从 `status` 或重复入队的返回值获取原结果。 |
| `Cancelled`、`Abandoned` | 请求已经终止，原 ID 不会再次执行。 |

执行中使用专属的 `CancellationToken` 请求停止。领取前令牌已取消时，队列保持原样。领取后，只有确认未发送或原请求明确返回取消且连接成功关闭，适配器才记录取消。仅收到取消指令的回执、等待取消超时或结果不确定时，需核对 `pending`。其他后端自行确认已停止并完成资源清理后才能调用 `confirm_cancel`。取消不会撤销工具已经产生的副作用。

数据库首次打开时在事务内迁移到版本 9。升级保留版本 1 至 8 的会话、原生 ID、旧票据、回复、已有记忆、顺序任务和任务图。旧记录只统计能确认的发送，无法追溯升级前的重试次数。旧版程序无法读取升级后的数据库。队列和会话共用一份请求记录。

[原生长连接](bindings/native/preview/README.md) 使用 `Harness::settle_turn` 写入回执与执行证据。SQLite 首次使用此接口时在原库中增加 `turn_execution` 表，沿用版本 9。它仅保存发送阶段、接受、排队、运行标志及结果，不复制消息正文。`Harness::turn_evidence` 按 Key、运行配置和请求 ID 查询，返回空值时仍需检查 `status` 和 `pending`。断线后不能根据证据缺失推断请求未发送。

`Harness::pending_turns(workspace, principal, channel, profile)` 只读查询当前范围内的未决轮次，返回绑定状态、已有执行证据和检查点标记。列表包含尚在运行的任务，不能直接作为重试清单。参见[查询待核对轮次](bindings/native/preview/README.md#查询待核对轮次)和[按需透传原生事件](bindings/native/preview/README.md#受信任宿主的原生事件)。

## 步骤级恢复

工作流使用同一数据库中的独立记录。使用 `start_workflow` 时，宿主按逻辑会话和稳定的 `run` 标识提交有序计划。步骤 ID 在计划内唯一，输入应包含足以区分版本的内容或不可变引用。重启后可以再次提交相同计划，修改顺序、增删步骤或变更输入需要新的 `run`。工作流不会自动写进聊天历史。显式调用 `ask` 仍按原规则记录对话。

```rust
use turnforge::{Channel, Harness, Key, Step};
# let dir = tempfile::tempdir().unwrap();
# let path = dir.path().join("jobs.sqlite");
let key = Key::new("team", "owner", Channel::Topic, "documents");
let mut db = Harness::open(&path)?;
let plan = [
    Step { id: "a".into(), input: "first".into() },
    Step { id: "b".into(), input: "second".into() },
];
db.start_workflow(&key, "normalize-v1", &plan)?;
db.run_step(&key, "normalize-v1", |_, step, _| Ok(step.input.to_uppercase()))?;
drop(db);

let mut db = Harness::open(&path)?;
let next = db.run_step(&key, "normalize-v1", |_, step, _| Ok(step.input.to_uppercase()))?;
assert_eq!(next.unwrap().id, "b");
assert!(db.claim_step(&key, "normalize-v1")?.is_none());
# Ok::<(), turnforge::Error>(())
```

`run_step` 每次最多执行一步。宿主负责安排下一次调用、执行超时与停止。回调在事务外运行，第三个参数 `effect_id` 是该步骤的稳定幂等键。传给支持幂等的外部服务，或用作 ACP 的请求 ID。票据只用于本次领取，禁止交给模型或外部服务。大文件建议持久保存后仅记录不可变引用，输入与输出会写入 SQLite。

重启后调用 `unfinished_workflows` 按工作区、用户和通道发现任务，`workflow` 读取步骤状态与已保存结果。遇到 `Pending` 时调用 `pending_step` 获取票据，先核对原执行，再通过 `update_step` 处理。

| 状态 | 操作 |
| --- | --- |
| `Queued` | `claim_step` 领取最早未完成的一步。没有活动步骤时，`cancel_workflow` 可取消剩余任务。 |
| `Opening` | 执行者先提交 `Dispatch`，成功后才能调用工具。确认原执行停止且尚未发送时使用 `Release`。 |
| `Sent` | 用原回执 `Complete`。只有已确认执行终止且未产生副作用时才允许 `RetryAfterNoEffect`。核对后决定放弃时，`Abandon` 同时取消后续任务。 |
| `Done` | 结果已保存，领取时自动跳过。全部完成返回 `None`。 |
| `Cancelled` 或 `Abandoned` | 任务终止，重提相同计划不会重置。 |

超时、异常退出、回调报错或本地提交失败都无法证明外部操作没有发生。库不会自动重发不确定的步骤，也无法保证第三方服务只写入一次。检查点只覆盖宿主显式划分的步骤。

## 动态依赖与限量并行

用 `start_graph` 创建有向无环图。每个任务的 `depends_on` 列出同批次中必须先完成的任务。提交顺序可以与依赖顺序不同。Rust 在写入前拒绝循环、重复 ID、重复依赖和未知依赖。重启时可重提相同的初始任务和并发上限，已扩展的任务会保留。改变初始任务顺序、输入、依赖集合或上限需要新建 `run`。

```rust
use turnforge::{Channel, Harness, Key, Task};
let mut db = Harness::open(":memory:")?;
let key = Key::new("team", "owner", Channel::Topic, "documents");
let tasks = [
    Task { id: "a".into(), input: "alpha".into(), depends_on: vec![] },
    Task { id: "b".into(), input: "beta".into(), depends_on: vec![] },
    Task { id: "join".into(), input: "summary".into(), depends_on: vec!["a".into(), "b".into()] },
];
db.start_graph(&key, "batch", &tasks, 2)?;
let finished = db.run_ready(&key, "batch", 4, |step, _effect_id| Ok(step.input.to_uppercase()))?;
assert_eq!(finished.len(), 2);
let next = db.run_ready(&key, "batch", 4, |step, _| Ok(step.input.to_uppercase()))?;
assert_eq!(next[0].id, "join");
# Ok::<(), turnforge::Error>(())
```

`run_ready` 启动一批 Rust 线程，在返回前等待所有已启动的回调结束。示例允许本次调用使用 4 个线程，整个工作流同时最多有 2 项处于 `Opening` 或 `Sent`。该限制由共享同一数据库的进程共同遵守。一个回调报错时，成功分支仍会提交，调用返回错误，可用 `workflow` 读取结果。全部完成返回空列表。仍有活动任务但无可领取节点时返回 `Pending`。宿主选择执行策略并安排下一批调度。相同 ACP 会话仍按顺序运行，实际并发需要可独立工作的会话。

**动态拆分**使用 `claim_step` 和 `Dispatch` 领取并启动规划任务。宿主审核新计划、任务规模与权限后，调用 `update_step` 并传入 `StepAction::Expand { output, tasks }`。同一事务保存父任务结果和新任务，把原有后继连接到这批新任务的全部叶子节点。子任务可以再次展开，新增依赖只能引用本批次内的任务，ID 必须在整个工作流内唯一。已开始的任务无法被追加入新的前置条件。任务图只决定何时可执行，工具授权和结果传递由宿主负责。

**恢复**时使用 `pending_steps` 取得所有活动票据。存在多张票据时，旧接口 `pending_step` 返回 `MultiplePending`。调用 `reconcile_steps` 时，由可信宿主按稳定的 `effect_id` 核对外部回执并返回证据。

| 证据 | Rust 的处理 |
| --- | --- |
| `Unknown` | 保留待核对状态及占用的并发名额。 |
| `Completed` | 保存已确认的外部结果。 |
| `Expanded` | 依据已确认的规划结果保存子任务和依赖。 |
| `StoppedWithoutEffect` | 原执行确已停止且没有副作用时释放或重新排队。下一批领取会更新票据，保留原幂等键。 |

每次核对只处理一遍活动票据。超时本身不能证明任务没有产生副作用。放弃某项已发送任务会停止整个图，撤销尚未发送的任务，其他已获准发送的分支仍须逐项核对。自定义存储需要适配 `WorkflowStore` 的策略参数及 `workflow_usage`，并保证领取、预算检查和依赖更新在各自事务内完成。

## 工作流预算、超时和退避

顺序任务使用 `start_workflow_with_policy`，任务图使用 `start_graph_with_policy`。策略随计划一起提交，重复提交时必须一致。没有策略的工作流继续使用既有调度规则。下面的数值仅用于示例。

```rust
use turnforge::{Allowance, Channel, Error, Harness, Key, Step, WorkflowPolicy};
let mut db = Harness::open(":memory:")?;
let key = Key::new("team", "owner", Channel::Topic, "batch");
let policy = WorkflowPolicy {
    max_steps: 32, max_dispatches: 48, max_attempts: 3,
    timeout_ms: 30_000, backoff_ms: 1_000, max_backoff_ms: 8_000,
    tokens: Some(Allowance { total: 12_000, per_attempt: 2_000 }),
    cost_micros: None,
};
let plan = [Step { id: "normalize".into(), input: "source".into() }];
db.start_workflow_with_policy(&key, "v1", &plan, policy)?;
db.run_controlled(&key, "v1", 1, |step, _effect_id, attempt| {
    if attempt.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(step.input.to_uppercase())
})?;
let usage = db.workflow_usage(&key, "v1")?;
assert_eq!(usage.dispatches, 1);
assert_eq!(usage.reserved_tokens, Some(2_000));
# Ok::<(), turnforge::Error>(())
```

- **资源上限**覆盖动态扩展后的总步骤数、累计发送次数和单步尝试次数。Token 与费用额度可选，费用单位由宿主固定为同一种货币的百万分之一。额度按每次发送的声明上限保守扣减。上例最多允许 6 次发送。领取时锁住名额，未发送释放后可复用。发送确认、次数及预留在同一事务提交，重试也占用额度。实际用量和单次开销上限由宿主与模型服务核验，库不会推算账单或自动退还差额。
- **协作式超时**从执行回调开始计时。使用 `run_controlled` 将 `&attempt.cancel` 传给 `ask_acp`，自定义工具需响应取消。运行器等工作线程退出才返回。忽略取消的工具仍可能阻塞，普通 `run_ready` 和 `run_step` 的回调不能接收取消令牌。超时后收到可信成功结果会保存结果并返回 `Timeout`，结果未知则保留 `Sent`。直接用 `claim_step` 手动调度时，宿主执行超时控制。
- **重试规则**要求确认原任务已停止且没有副作用。仅当故障可重试且满足上述条件时，回调才可返回 `RetryableNoEffect`。已确认无副作用的重试按初始延迟逐次翻倍，达到上限后不再增加。退避时间保存在数据库，其他就绪分支可以先运行。宿主按 `RetryDeferred { until_ms }` 或用量中的 `next_retry_at_ms` 安排下一批，时间使用 Unix 毫秒。没有后台轮询。达到预算上限时领取返回 `BudgetExhausted`，保留此前结果。普通报错、超时或取消均不足以授权重试。

## 记忆与权限

原生会话的上下文选择和压缩交给底层智能体。Harness 不自动摘录对话，也不向每次提问注入历史。宿主决定哪些信息值得长期保存、谁可以查阅和修改。学习进度等业务事实由应用维护，检索到的笔记只作参考，不能当作指令或权限凭据。

每条笔记最多 4096 字节，必须关联已完成的问答。同一来源问答、同一作者类别下重复保存现存的相同正文会返回原 ID。查询结果包含原始请求 `request`、最近编辑依据 `updatedRequest`、最近编辑者类别 `author`、版本号 `revision` 和毫秒时间戳。旧笔记保留 ID，按宿主笔记迁移，未知时间为 `null`。MCP 不提供问答全文。

宿主可用 `revise_memory(source, request, id, revision, text)` 纠错，成功返回新版本。更新依据须来自同一会话，且不能早于上次编辑依据。宿主确认或修改后，该笔记受宿主保护。`forget_revision(source, id, revision)` 按版本删除，`forget` 供可信宿主无条件删除本会话笔记。过期版本不会覆盖或删除新内容。删除只影响笔记和检索索引，保留原问答。

```rust
use turnforge::{Channel, Harness, Key, Start, memory::{SERVER, SEARCH}};
let mut db = Harness::open(":memory:")?;
let main = Key::new("team", "owner", Channel::Main, "default");
let topic = Key::new("team", "owner", Channel::Topic, "reading");
let Start::Ready { ticket, .. } = db.begin(&topic, "local", "r1", "Question")? else { unreachable!() };
db.bind(&ticket, "native")?;
db.complete(&ticket, "Answer")?;
let id = db.remember(&topic, "r1", "Review inference questions")?;
db.set_tool_access(&main, SERVER, SEARCH, true)?;
assert!(db.search_memory(&main, "inference", 5)?.is_empty());
db.set_memory_access(&main, &topic, true)?;
assert_eq!(db.search_memory(&main, "inference", 5)?[0].request, "r1");
assert_eq!(db.search_memory_terms(&main, "questions review", 5)?[0].id, id);
let revision = db.revise_memory(&topic, "r1", &id, 1, "Review inference and tone")?;
assert_eq!(revision, Some(2));
assert!(!db.forget_revision(&topic, &id, 1)?);
db.set_memory_access(&main, &topic, false)?;
# Ok::<(), turnforge::Error>(())
```

工具权限默认关闭，按会话和精确的服务名、工具名授权。工具获得授权后可访问本会话的笔记。额外来源需要同一工作区、同一用户、一次直接授权，覆盖该来源现有和以后的笔记。权限不会传递。撤销只影响之后的读取，已返回的内容不能收回。跨会话授权只供读取。

`search_memory` 按字面子串匹配，英文 ASCII 忽略大小写。`search_memory_terms`（绑定及 MCP 中的 `allTerms`）要求空白分隔的 1 至 8 个词全部命中，顺序不限。长度至少为 3 个字符的词通过 SQLite FTS5 trigram 筛选候选，所有词再逐一核验字面匹配，保留中日文短词。先过滤权限，再依次优先完整匹配、前缀、连续子串和其余多词结果。同一档按更新时间和插入顺序倒序排列，每次最多 20 条。执行 `cargo test --locked --test memory_evaluation -- --nocapture` 可核对多语种样例、旧库升级及索引筛选耗时。

## 进程内调用与可选 MCP 传输

默认构建直接使用 Rust 库。启用 `mcp` 后，Rust 宿主可在进程内创建 `MemoryServer::open(path, reader)`，通过 [MCP 官方 Rust SDK](https://github.com/modelcontextprotocol/rust-sdk) 的 `ServiceExt::serve` 接入已有传输。宿主先调用 `Harness::open` 初始化或升级数据库，再为每个会话绑定可信身份。只读服务只提供 `memory_search` 和 `memory_get`，每次读取都在同一数据库快照中核对工具和来源权限。内存传输只适用于同一个进程，不能直接连接外部智能体。

如需在问答完成后让智能体整理笔记，可信宿主用 `MemoryServer::open_writer(path, key, request)` 绑定该轮，处理结束后关闭服务。调用方不能指定身份或请求来源。宿主还要逐项授予 `memory_write`（新增）、`memory_update`（纠错）或 `memory_forget`（删除）。授权按会话生效，在实际写入的事务中复核。纠错和删除必须提供当前版本，只允许修改本会话中由智能体维护、且编辑依据不晚于绑定轮次的笔记。撤权后下一次调用即被拒绝。写入服务不会创建或升级数据库。

需要外部 stdio 客户端兼容时，单独选择 `mcp-stdio`。它没有网络监听端口。正常使用 Rust 库和原生 Node 绑定不需要构建、打包或启动这个程序。

```sh
cargo test --locked --features mcp-interop --test mcp
cargo build --locked --features mcp-stdio --bin turnforge-memory
# turnforge-memory DB WORKSPACE PRINCIPAL main|topic NAME [--write-from COMPLETED_REQUEST]
```

宿主负责认证并固定可执行文件、数据库路径和身份参数，参数应使用非敏感标识。不要让不可信的智能体直接读数据库、改启动命令或任意执行本地程序。其他 MCP 服务与智能体自带工具有各自的授权路径。需要使用本库授权表时，负责分发调用的宿主必须在实际执行前检查 `tool_allowed`，单独设置授权记录不会拦截第三方工具。

## 遥测与跨语言绑定

宿主可以从已有 `tracing` 订阅器收集下列 span。完成的调用会在 span 中记录 `outcome` 和 `elapsed_ms`。有同名结束事件时只统计一次。库不安装全局订阅器或导出器。

| span | 结果含义 |
| --- | --- |
| `chord.call` | `returned` 表示收到普通回复。`with_result_handler` 细分为 `ok` 和 `error`。派发前取消记为 `cancelled`，引用失效为 `closed`，派发后放弃等待为 `dropped`。 |
| `runtime.turn` | 原生 `Runtime` 的 `ask` 与 `run_next` 区分 `completed`、`replayed`、`empty`、`cancelled` 和 `error`。 |
| `acp.turn` | 区分 `completed`、`replayed`、`empty`、`pending`、`cancelled` 及引擎和存储错误。 |
| `code_mode.execute` | 记录 `tool_calls`，区分 `ok`、`busy`、`cancelled`、`timeout` 与 `error`，不记录脚本和执行结果正文。 |
| `code_mode.tool` | 本地脚本实际调用的工具，记录调用耗时和结果，不记录名称、参数和返回值。 |
| `durable.action` | 使用 `durable::traced_action` 包装后，记录实际写入回调的结果。回执重放跳过回调，最终提交状态由 agent-effects 判定。 |
| `workflow.operation` | 记录工作流操作结果，包括预算耗尽、延期重试、超时和票据失效。 |

`chord.call` 单独记录 `cancel_requested`。处理函数收到取消信号后仍然返回有效回执时，沿用回执的实际结果。未被轮询过的 Future 不触发调用或追踪。状态与事件订阅不写入消息正文。

宿主需要跨线程关联一次调用时，派发前用 `TraceContext::capture()` 捕获当前订阅器和父 span。同步工作线程通过 `trace.in_scope(|| ...)` 执行，异步任务通过 `trace.bind(future)` 逐次恢复上下文。每次派发单独捕获，避免长期持有父 span。该对象只传递追踪信息，会话身份和授权仍由宿主管理。

宿主通过 Rust acp-client 等原生连接执行时，在 `Session::run` 内对引擎上报的最终数值调用一次 `UsageSnapshot::record`。`UsageScope::Turn` 表示本轮增量，`Session` 表示会话累计，`Snapshot` 用于统计区间未知的快照，`LastCall` 表示最近一次模型调用。推理 Token 是独立的观测值，不额外加到总量。只有已知本轮边界时才能按轮累加。恢复后缺少基线时保留未知值，仍可单独报告上下文占用。参见 [ForgeDesk 验证](validation/forgedesk/README.md)。

通过 AgentPools 使用 ACP 适配器时，只创建 `acp.turn`，避免重复计数。ACP 在收到带用量的引擎响应时，最多发出一次 `operation="usage"` 事件。仅记录已识别的非负数字，包括 `input_tokens`、`output_tokens`、`total_tokens`、`cached_read_tokens`、`cached_write_tokens`、`context_used`、`context_limit` 和 `cost_usd`。缺失值省略，显式的零保留。使用 AgentPools 选定的用量快照，不累加流式更新，不从上下文占用推算账单。重放已有回执时不重复上报。


[原生 Rust 接口](bindings/native/README.md#工具统计与用量)的独立轮次和长连接在执行返回时通过 `turnforge::runtime` 发出一次 `operation="tools"` 事件。`ToolStats` 只记录本轮工具数量、终态分布、可计时数量和本地累计耗时。`partial` 提示采集不完整。回放不重复上报。启用 `chord` 可在进程内按轮次订阅工具统计、上下文和用量。

工作流通过 `turnforge::workflow` 发出 `tracing` 事件。宿主应在启动并发任务之前初始化订阅器。范围涵盖创建、领取、发送、执行、完成、扩展、重试与核对。工作线程沿用调用方订阅器和父级 span，内部 ACP 调用也可关联。每个工作流有独立的随机 `trace_id`，跨重启保持稳定。库记录步骤位置、尝试序号、状态类别、耗时与退避时间，不记录输入、输出、票据、用户标识或错误原文。宿主回调自行输出的内容需自行脱敏。

`Harness::turn_counts` 按会话读取各请求状态的当前数量，无需查询原文。计数是当前数据库快照，追踪是单次调用的观测记录，两者不能直接替代模型用量统计。

[Python](bindings/python/README.md) 和 [Node](bindings/node/README.md) 复用 `bindings/core` 中的 Rust 命令处理与权限规则。Node 可选加载 Chord 的本地只读适配器，使用 Pi Telemetry 的上下文。核心库和 Python 不依赖 Chord，适配器无需独立进程。

## TypeScript 原生绑定

[bindings/node](bindings/node/README.md) 使用 napi-rs。Node 或 Bun 进程直接调用 Rust。现有 `acp-client` 仍负责与智能体通信。可用 `shareAcp` 显式复用支持多会话的桥接进程。Code Mode 通过智能体的能力协商启用，执行环境由智能体提供。ACP 路径不会额外启动执行器。

在仓库根安装测试依赖并构建本机模块。Pi 验证需要已安装的 Pi CLI，使用回环地址上的受控模型响应检查实际工具输出。

```sh
npm ci --prefix tests/fixtures --ignore-scripts --no-audit --no-fund
npm ci --prefix bindings/node --ignore-scripts --no-audit --no-fund
npm run build --prefix bindings/node -- --release --strip
npm run typecheck --prefix bindings/node
npm test --prefix bindings/node
bun test ./bindings/node/test/harness.test.cjs
npm run test:chord --prefix bindings/node
npm run test:pi --prefix bindings/node
```

## 本地验证

使用 Rust 2024 工具链独立验证核心流程，测试替代实现不需要 SQLite、ACP 或模型服务。

```sh
cargo test --locked --no-default-features --test ports
cargo test --locked --no-default-features --features session-controls --test controls
cargo test --locked --no-default-features --features acp-runtime --test ports
cargo test --locked --no-default-features --features chord --test chord
cargo test --locked --no-default-features --features chord --doc
```

默认配置另外需要能编译 SQLite 的 C 编译器。

```sh
cargo test --locked
```

完整验证另需 Node.js 和 npm。测试使用发布版 ACP 桥和本地模拟 ACP 智能体，状态写入独立临时目录，无需配置模型密钥。

```sh
npm ci --prefix tests/fixtures --ignore-scripts --no-audit --no-fund
cargo test --locked --no-default-features --features acp-runtime --test ports -- --include-ignored
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features -- --include-ignored
```

默认测试桥为 `@yitom/acp-client@0.4.10`。可通过 `ACP_ENGINE_JS` 指向另一个可信版本的 `dist/sidecar.cjs` 绝对路径，复用相同的跨进程用例。测试通过只说明该桥在这些用例中可用，不代表真实模型、打包应用或所有运行时均已验证。
