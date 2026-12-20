# TurnForge 原生 Rust 接入

在上层应用中直接引用根包。只使用原生接口时选择 `native`，需要只读订阅时加上 `chord`。默认启用 SQLite，使用宿主存储时可设置 `default-features = false`。

```toml
[dependencies]
turnforge = { path = "../turnforge", features = ["native", "chord"] }
```

`bindings/native` 和 `bindings/native/preview` 仅为旧的本地路径保留转发入口。两份清单均禁止发布，并共用一行 [Rust 转发](src/lib.rs)。迁移时删除 `package = "turnforge-native"`，将路径换为仓库根目录并显式启用 `native`。保持原有的 `turnforge::` 导入、工作区和账号身份，更新宿主锁文件。原生连接使用根包锁定的 acp-client，宿主无需维护它的启动协议或直接依赖 ACP SDK。

## 单依赖调用

[可运行的调用方](../../validation/forgedesk/consumer.rs) 和 [回归测试](../../tests/desktop.rs) 展示了两种连接。工作区取自 Key 第一项，须由宿主传入受信任、规范化的绝对目录。程序路径也必须是可信绝对路径。`native::find_program` 只返回候选，不能替代信任决定。

- 新数据选择 `Scope::Account`，传入稳定、非敏感、能区分账号与原生存储位置的标识。不要传凭据。旧数据只有在宿主核对原有身份后才显式选择 `Scope::LegacyForgeDesk`，保留原 Key、ACP 程序与参数。旧 Codex 配置没有账号信息。
- 每轮构造 `Agent::codex` 或 `Agent::acp`。方案复用 `native::codex::Config`、`native::stdio::SessionOptions` 等原生类型。宿主负责策略，桌面预演使用 Codex 只读沙箱与 `ApprovalPolicy::Never`。外部 ACP 程序仍需要单独信任。
- `Agent::start` 在专用线程创建执行存储和当前线程 Tokio 运行时。可在存储闭包里调用 `Harness::open` 或 `Harness::with_store`。自有存储可关闭默认 feature。文本回调只接收本轮增量，必须快速返回。不同轮次分别创建回调。
- `Submission::Text` 直接执行。显式排队使用 `Harness::enqueue` 和 `Agent::profile()`，随后传入预期请求 ID 与 `Submission::QueueHead`。队首变化时拒绝发送。`with_queue_claim` 只在核对成功后提供队首文本。附件只支持直接发送，已有附件队首不会降级成文本。
- 在异步等待 `job.finish().await` 前取出 `job.cancellation()` 和可选的 `job.steering.clone()`。追加只用于当前 Codex 轮次。取消请求后仍需等待最终结果。丢弃 Job 触发取消，不会同步等待。阻塞版本 `job.wait()` 仅用于 Tokio 和 UI 之外的线程。
- `Reply.stop` 区分正常结束、拒答、无正文、达到限制和历史回放。旧 SQLite 只保存字符串，特殊终态把说明附加到回执，宿主可用 `with_stop_note` 定制。回放不解析文字，返回 `Stop::Replay`，没有新用量或文本流。Codex 的执行后模型核验失败通过 `verification_failed` 提示。用量分项缺失时保持未知。
- 失联、清理失败或取消未确认时查询 `Harness::pending/status`，禁止自动重发。`State::Sent` 仅表示获准派发。

## 多窗口只读订阅

上例显式开启 `chord`。不需要多窗口订阅时可以省略该 feature。把 `Job` 留在任务控制器中，把 `TurnObserver` 和 `MetricsObserver` 按需交给获准查看本轮状态的窗口。关闭观察窗口只需释放它的订阅。释放 `Job` 会请求取消任务。

```rust
// 在控制器等待 job.finish().await 前为每个窗口取出独立的观察句柄。
let mut view = job.observer();
let second = view.clone();
let initial = view.snapshot();
let metrics = job.metrics();
let other_window = metrics.clone();
```

窗口在自己的异步任务中调用 `view.changed().await`，再把阶段变化送回 GPUI 线程。慢窗口可能跳过中间阶段。`snapshot()` 不推进游标，重复收到同一状态时可直接覆盖。最后一个未读状态送达后返回 `chord::Error::Closed`，此时仍可读取最终快照。需要后续事件时可用 `view.subscribe()`，缓冲 16 条，遇到 `Lagged` 时刷新快照。

- `native::Phase` 只描述显示状态。`Connecting` 和 `Executing` 不能证明引擎收件。通过 `with_interactions` 等待审批或表单时分别显示 `WaitingForApproval` 和 `WaitingForInput`。答复、取消与追加句柄仍由控制器持有。订阅不包含正文、原生 ID 或工具参数。
- `Stopping` 只表示请求取消。`Completed` 仍需检查 `Reply.stop`，`Replayed` 不产生新输出，`Cancelled` 表示取消结果。遇到 `CheckReceipt` 时读取执行结果并核对 `Harness::pending/status`，禁止据此自动重试。订阅不代替持久回执。
- [长连接](preview/README.md) 可以通过 `tracked::Submission::observed()` 取得相同类型的观察句柄。

### 工具统计与用量

`metrics.snapshot()` 返回 `native::TurnMetrics`。观察者可通过 `changed().await` 获取新快照。任务结束后保留最后一个快照，独立轮次回放时快照为空。宿主仍通过 `Job` 获取执行结果。

- `tools` 按单轮内的工具 ID 去重。`observed` 为观察到的调用数，`completed` 和 `failed` 只记录首次终态。`unresolved()` 表示还没有观察到终态，整轮结束也不推断这些调用已成功。
- `tools.timed` 只统计同时看到执行中与终态的调用。`tools.elapsed_ms` 为两次本地观察之间的毫秒数之和。并行时间可重叠，事件集中到达时可能为零。没有可计时的调用时为 `None`。外层 `elapsed_ms` 单独表示本地轮次执行耗时。
- `metrics.subscribe()` 只接收后续的 `ToolTiming` 事件，包含单次工具的失败标志和可选耗时。缓冲 32 条，慢窗口遇到 `Lagged` 后读取快照，不要把事件再次累加到快照。使用已有 `with_tool_events` 回调获取工具明细。
- 每轮最多跟踪 4096 个不同工具 ID，单个 ID 限 512 字节。遇到空 ID、超限或上游订阅丢失事件时，`tools.partial` 为真。窗口读慢不影响其他窗口或统计。指标不含工具 ID、参数、文件内容或交互应答句柄。
- `context_used` 与 `context_limit` 表示当前上下文水位。`usage` 在轮次结束时按引擎提供的区间列出用量。仅 `UsageScope::Turn` 可以直接作为本轮用量，其他区间不可叠加。

## 桌面试接范围

- `Agent::probe(&cwd).await` 对 ACP 只握手，对 Codex 列出可见模型，均不创建原生会话。握手返回的认证方式不能证明账户已登录。目录、内置 ACP 方言和会话组见[统一运行时](preview/README.md)。
- `with_acp_settings` 在打开或严格恢复会话后依次应用 `Setting::Mode`、`Select`、`Toggle`。任一设置失败时不发提示词，先前的更改可能已经生效。`Reply.controls` 提供 ACP 模式、配置项和命令的最终快照。命令为 `None` 表示未收到声明。`Reply.model` 提供 Codex 确认的模型。
- `Submission::Media { text, attachment }` 按非空正文、单个附件的顺序发送。宿主读取可信文件，使用 `Attachment::new` 或 `Attachment::audio` 提交内存快照。支持 PNG、JPEG、WebP、WAV 和 MP3，最多 4 MiB，编码后的整个输入也须符合客户端上限。引擎或模型未确认支持时不发送。附件轮次不提供追加。
- 输入回执保留提示词，附件部分只写 MIME、字节数和 SHA-256，沿用旧版格式。输出回执会保存引擎返回的正文，可能包含引擎复述的附件内容。
- `with_context` 接收去重后的上下文用量和上限。`Reply.usage` 是最终用量，只有 `UsageScope::Turn` 可直接作为本轮用量，`Snapshot` 不能跨轮累加。
- `with_tool_events` 提供 `ToolEvent` 增量。只在同一个任务内按 `id` 合并，缺失字段保留原值。`files` 是变更文件数量。该回调替换已有工具回调，不提供命令正文、参数、原始输出或补丁。
- `with_interactions` 接管 ACP 的 `Approval`、`AcpForm` 以及 Codex 的 `Questions`、`McpForm`、`OpenAiForm`。回调应立即将请求移交一个受信任的窗口。每个请求只能答复一次，`reply.closed().await` 或 `reply.is_closed()` 表示应撤下交互。丢弃答复句柄不会授权。
- ACP 审批仅按 `can_allow`、`can_reject` 展示可用的单次选项。答复使用 `Decision::AllowOnce`、`RejectOnce` 或 `Cancel`。同类选项不唯一时禁用对应操作，详情过大时禁止手动允许。原生自动许可和 Codex 沙箱策略由宿主配置。

同一请求只允许一个入口投递。切换依赖来源时保留工作区、账号、配置和请求身份。

## 验证

[原生运行时测试](../../.github/workflows/native.yml) 使用两个固定版本的协议模拟端。[桌面迁移脚本](../../validation/forgedesk/README.md) 还会创建只依赖根包的临时应用，读取旧版 ForgeDesk 测试数据库，验证回放、严格恢复与实际投递次数。
