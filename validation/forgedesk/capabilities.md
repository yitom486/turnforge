# ForgeDesk 智能体运行层能力确认单

> 本表保留最初评估时的版本、能力和计划。当前单包接口与验收进展见 [ForgeDesk 接入答复](p0.md)。

**评估日期 2026-12-20 · 供 ForgeDesk、TurnForge 和 Rust acp-client 开发端共同核对**

收到 ForgeDesk 具体调用反馈后，首批范围以 [P0 接入答复](p0.md) 为准。下文的能力矩阵与测试数字保留原快照口径。

ForgeDesk 希望成为 TurnForge 的轻量原生桌面客户端。底层能够提供多少能力，桌面就消费多少能力。优先复用 acp-client、AgentPools 和智能体自身的原生实现，避免重复开发，不要求所有引擎功能对齐，也不要求为了桌面端重新实现一套智能体运行系统。

**迁移判断**　可以把 TurnForge 作为唯一的目标入口。现阶段请保留 ForgeDesk 现有连接适配器。Rust 原生运行时、可靠派发和统一交互事件通过兼容性验证后，再移除桌面对 acp-client 和 ACP SDK 的直接依赖。此表记录首次评估时的状态，后续的旧库、目录和会话组预演结果见 [P0 接入答复](p0.md)。

## 口径与版本

- **TF** 指 TurnForge 本地工作区，基于 `1051d50`，含未发布改动。[功能清单](../../Cargo.toml)中的 `acp-runtime` 目前使用 AgentPools ACP 引擎和桥接路径。现有 `session-controls` 处理桥接协议请求。两者都不能直接替代 Rust 原生适配器。
- **AC** 指 Rust acp-client 提交 `91c3c479462e0139e89652c7875c0f292e261dae`。下文 `R` 代表 `acp_client::adapters::runtime`，`S` 代表 `R::Session`，`G` 代表 `R::SessionGroup`，`stdio`、`codex`、`events` 均位于 `acp_client::adapters` 下。`OpenMode`、`Error` 位于 `acp_client` 根模块。统一运行时需要 `runtimes` feature。表中列出的 AC 方法是供 TurnForge 复用的上游 API。
- **FD** 指 [ForgeDesk 当前清单](../../../forge-desk/Cargo.toml)，固定使用 TurnForge `v0.1.4`、acp-client `29ad5a2` 的 `codex` 和 `stdio`，以及 ACP SDK `5.9.0`。旧提交没有下文完整的统一入口。本文以本地源码快照为准，不推断远端发布状态。
- ✅ **已支持** 表示 TF 当前源码已有可调用的接口。🔄 **可透传** 表示 AC 有公开实现，尚需接入 TF。🟡 **部分支持** 表示存在引擎、数据或路径限制。🛠 **计划支持** 表示本次提出的明确迁移步骤，待项目确认，尚未交付或排期。⚪ **宿主负责** 表示产品选择或用户授权归 FD。❌ **不支持** 表示指定 Rust 路径没有可靠入口，首版不提供。能力未知时不启用对应操作。
- 每行按需求整体给一个主标记。✅ 也受所列 feature 和配置限制。🔄 不代表 FD 今天已经能从 TurnForge 调用。🟡 中有些接口仅在 AC 可用。

## TurnForge 单独答复

| 编号 | 事项 | 判断 | 现状与交付边界 |
|---|---|---|---|
| T01 | Rust 原生接入 | 🛠 | 新增可选的 Rust 客户端适配，建议 feature 名 `native-runtime`。基于固定修订的 AC `runtimes`，保留现有桥接入口。 |
| T02 | 唯一运行入口 | 🛠 | 目标是 FD 只依赖 TF 的公开运行类型。TF 内部处理 SDK 请求、回调、错误和厂商扩展，避免桌面长期引用上游类型。 |
| T03 | 运行时目录 | 🔄 | 直接消费 `R::BUILTINS`、`R::lookup`、`R::Runtime::discover`。FD 额外提供用户配置和已批准的可执行文件。 |
| T04 | 能力声明 | 🟡 | `G::agent_capabilities`、`G::controls`、`S::controls` 及模型和配置快照可用。TF 需合并当前连接、会话、模型与宿主权限，动态刷新。 |
| T05 | 长连接 | 🔄 | `R::Launch::sessions`、`G`、`S`、`stdio::Connection`、`codex::Conversation`。高级控制保留单会话通道。共享进程与并行提问须分开判断。 |
| T06 | 统一事件订阅 | 🛠 | 聚合 `on_update`、`subscribe`、文本与专用工具回调、审批通道、最终响应。TF 分配逻辑轮次关联 ID，保留可用的原生 ID。 |
| T07 | Chord 与 GPUI | ✅ | TF `chord::Host::new/with_result_handler`、`Reference::call/watch/subscribe` 适合进程内多窗口。FD 将通知投递回 GPUI。慢订阅者遇到 `Lagged` 重读状态，正文和审批需可靠通道。尚未在 GPUI 全量接入。 |
| T08 | Durable | ✅ | TF `Harness::begin/bind/complete/pending/confirm_cancel`、`ports::ExecutionStore`。查询未决和历史用 `ports::ConversationStore`。原生异步适配仍需接线。执行记录可去重，不能恢复外部 CLI 未公开的内部步骤。 |
| T09 | Queue | 🟡 | TF `Harness::enqueue/claim_next/run_next/cancel_queued` 提供显式持久队列。没有确认原生入队时，忙碌状态交还 FD 决策。详见第 3 节。 |
| T10 | Telemetry | 🟡 | TF `TraceContext::capture/in_scope/bind`、`UsageSnapshot::record`、`Harness::turn_counts` 与 tracing 已可用。类型化桌面订阅、推理分项和完整费用仍有缺口。 |
| T11 | 存储 | ✅ | TF `Harness::open` 使用同步 SQLite，`Harness::with_store` 接宿主存储。FD 保留项目、偏好、草稿和会话展示数据，内置回执可能保存输入和输出，须按业务数据保护。宿主可接入自己的存储，避免维护两份聊天历史。 |
| T12 | 异步接口 | 🛠 | AC 的连接和控制已异步。TF 的 `ports::Runtime/Session` 和多数 `Harness` 调用仍同步。提供 Tokio 友好的句柄，阻塞操作移出 GPUI 线程，保留同步存储。 |
| T13 | 按需依赖 | 🟡 | TF 可单独启用 `sqlite`、`session-controls`、`chord`、`durable-effects`、`code-mode` 等。纯 Rust 直连由 AC 支持，TF 的原生入口待接入。无需新增常驻网关，各 CLI 自身依赖仍由用户提供。 |

## 1. 智能体发现与能力协商 · P0

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 1.1 | 全部受支持运行时 | 🔄 | `R::BUILTINS`、`R::lookup`。8 个内置入口，别名按规范 ID 合并。 |
| 1.2 | 检测本机安装 | 🔄 | `R::Runtime::discover()`、`R::find_program` 只查 PATH 中的绝对目录，不执行程序。候选路径需宿主确认。 |
| 1.3 | 名称、ID、版本、安装状态 | 🟡 | `R::Runtime` 提供 ID、程序、协议、参数与方言。名称可用握手信息或用户别名。路径命中、握手成功、版本可知分别记录。不要假定服务器版本等于 CLI 包版本。 |
| 1.4 | 认证状态和方式 | 🟡 | `stdio::probe` 返回认证方法，`stdio::auth_status`、`Conversation::auth_snapshot` 按声明提供状态。Codex 有 `codex::probe`、`Conversation::account`。Claude、Pi 无统一登录查询。不得凭探测成功标记已登录。 |
| 1.5 | 智能体与会话能力 | 🔄 | `G::agent_capabilities()`、`G::controls(&id)`、`S::controls()`、`stdio::Conversation::session_capabilities`。`Controls` 表示本地可用路径，执行时引擎仍可能拒绝。首次握手前可能未知，模型与工作区仍可进一步限制。 |
| 1.6 | 自定义 ACP | 🔄 | `stdio::AcpAgentConfig::new(...).args(...)`、`stdio::Connection::open_with_services`。FD 管理可信配置。自定义程序不必写入内置目录。 |
| 1.7 | 能力变化通知 | 🟡 | `events::SessionEvent` 的 `CommandsChanged`、`ConfigChanged`、`AccountChanged`、`RateLimitsChanged` 等触发重读。没有完整的全局能力变化流，重连或切换模型后重新协商。 |

## 2. 会话生命周期 · P0

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 2.1 | 指定工作目录创建 | 🔄 | `R::Launch::new(...).sessions(cwd)` 后 `G::new_session`，或 `Launch::open(cwd, OpenMode::New)`。工作目录和程序使用可信绝对路径。 |
| 2.2 | 恢复已有原生会话 | 🔄 | `OpenMode::RestoreOnly`、`G::resume_session`。标准 ACP 另有 `G::load_session`，两项能力独立。恢复失败不得改建新会话，也不得发出原提示。 |
| 2.3 | 分页列出原生会话 | 🟡 | `Launch::list_sessions`、`G::list_sessions` 支持 Codex 和声明支持的 ACP。Claude、Pi 无对应枚举。`G::session_ids` 只列本地绑定。 |
| 2.4 | 加载原生历史 | 🟡 | Codex `Conversation::turns/items`、`Pages::next_page` 可读持久记录，附件和工具原文不完整。ACP `load_session` 用于恢复，不能承诺任意历史分页。TF `Harness::history` 是本地记录。 |
| 2.5 | 查询运行状态 | 🟡 | 标准 ACP 可按能力用 `stdio::Conversation::status`。TF `Harness::status/pending/unfinished` 反映本地回执。远端忙碌、连接存活与本地未决须分开。 |
| 2.6 | 多会话并发 | 🔄 | `G::prompt_many` 支持固定批次的不同会话，按输入序返回。拒绝重复或未知目标。CLI 并发能力要实测，连接故障可能影响同组。 |
| 2.7 | 复用连接 | 🔄 | 标准 ACP 组共享连接，Codex 组共享 App Server，Claude、Pi 每会话独立进程。同一会话可以保留句柄。AgentPools 只按需管理租约。 |
| 2.8 | 关闭和释放 | 🔄 | `G::close_session`、`G::release`、`G::disconnect`、`S::disconnect`。关闭远端须看声明，Claude、Pi 可释放单进程。断开不自动归档或删除。 |
| 2.9 | 重命名、归档、删除 | 🟡 | ACP `stdio::Conversation::set_title` 按能力。Codex 与支持的 ACP 可用 `S::archive/delete`、`Launch::unarchive_session`。删除须独立确认。FD 可独立保存本地显示名。 |
| 2.10 | 工作区、账号、引擎、会话隔离 | 🟡 | TF `Key`、运行配置标识、`Harness::bind` 与 AC 分组组合使用。FD 传可信主体，TF 校验归属和路径配置，禁止只按原生 ID 路由。原生组与 TF 回执的绑定待接入。 |

## 3. 消息发送与运行控制 · P0

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 3.1 | 文本消息 | 🔄 | `S::prompt/prompt_until`、`G::prompt`。TF 已有 `Harness::ask` 配合宿主运行时，以及桥接的 `acp::run_acp`。 |
| 3.2 | 图片、音频、文件 | 🟡 | `S::prompt_blocks_until`、`R::PromptRequest`、`acp_client::prompt::ContentBlock`。ACP 按声明支持资源及链接，Codex 图像和音频依模型而定，Claude/Pi 主要是文字和图片。文件选择与读取权限属于 FD。无法无损映射时提前拒绝。 |
| 3.3 | 流式输出 | 🔄 | `S::prompt` 的文本回调或 `S::on_update/G::on_update`。同一轮选择一条正文来源，防止重复渲染。 |
| 3.4 | 中断当前轮 | 🔄 | `G::cancellation()` 获取句柄，`Cancellation::cancel(CancelNotification)` 按会话发送信号。单会话用 `prompt_until` 的取消 Future。 |
| 3.5 | 确认中断 | 🔄 | 等待 `PromptResponse.stop_reason` 或 `Error::Cancelled`。仅信号送达不能确认。`Error::CancelUnconfirmed`、失联或超时未确认时保留待核对记录。Claude、Pi 中断后释放并严格恢复。 |
| 3.6 | 轮内追加 | 🟡 | `S::prompt_steerable`、`codex::steering()`、`Steering::steer/steer_blocks` 支持 Codex、Pi。每轮新建通道。当前 `G::prompt` 没有同等的追加入口。`S::prompt_steerable` 的起始提示是文本，不能默认与任意多模态起始请求组合。 |
| 3.7 | 原生下一轮排队 | ❌ | 在本次 AC 快照中，没有可确认下一轮已由引擎接收的公开排队 API。Claude CLI 行为见下表。TS 的 `steering: queue` 表示交给宿主排队。 |
| 3.8 | 忙碌状态及允许的操作 | 🟡 | `S::controls`、`G::controls`、`stdio::Conversation::status` 与本地回执共同判断。TF 需计算当前可操作项，尤其区分忙碌和待核对。 |
| 3.9 | 接收、排队、执行、结果未知 | 🟡 | TF `State` 有 `Queued/Opening/Sent/Done/Cancelled/Abandoned`。需叠加原生确认和未决原因。不能把 `Sent` 映射为引擎确认收件，不能从文本增量推断已完成。 |

### 排队给桌面端的明确答复

| 引擎 | 当前 Rust 轮内追加 | 可确认的原生下一轮排队 | 忙碌时的桌面操作 |
|---|---|---|---|
| Codex App Server | 支持文本，图像与音频需要模型确认及对应接口 | 未提供 | 用户选择追加且当前轮有追加句柄时投递。新任务由宿主显式排队或保留草稿。 |
| Pi RPC | 支持文字和图片，保持支持的块顺序 | 未提供 | 同上。追加成功不等于整轮完成。 |
| Claude Code stream-json | 不支持 | CLI 2.1.346 回环记录观察到 `queued`，Rust 未暴露提交和确认接口 | 第二条消息在首轮 `result` 后独立运行。FD 当前保留草稿或显式排队。 |
| 标准 ACP 与自定义 ACP，含 OpenCode、Antigravity、Copilot、Cursor、DeepSeek | 该 Rust 路径未提供 | 未提供 | 按同样规则处理，不模拟追加，不启动第二轮绕过忙碌状态。 |

- FD 决定用户本次意图和排队策略。没有引擎入队确认时，TF 只在明确请求下使用持久队列。FD、TF 和引擎只允许一处持有同一待发任务。已有原生队列的其他接入路径优先透传，透传失败不得暗中改投本地队列。
- 建议界面分别展示「等待本地入队」「已在本地排队」「正在打开会话」「已提交，等待确认」「引擎已接收」「已完成」「确认停止」「结果待核对」。这是建议的显示语义，并非新增 Rust 枚举。缺少原生确认时可以直接从提交进入完成。
- `Steering::steer` 的确认只针对追加。取消请求与最终回执可能交错，以实际完成结果为准。发出后失联时检查 `pending/unfinished` 并核实外部效果。禁止超时后自动重发。原生并发批处理 `prompt_many` 不能用作同一会话的消息队列。

## 4. 统一事件流 · P0

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 4.1 | 消息正文增量 | 🔄 | `S::on_update`、`G::on_update`、`SessionNotification.update` 或文本回调。`SessionEvent::Output` 只有字节数。 |
| 4.2 | 引擎公开的摘要或进度 | 🟡 | `SessionEvent::Notice`、`codex::ToolActivity::Progress`、Pi 压缩摘要等。无跨引擎思考摘要保证，不采集私有推理。 |
| 4.3 | 工具开始、更新、完成、失败 | 🔄 | `SessionEvent::Tool`、`SessionUpdate`、`stdio::Conversation::on_tool_event`、`codex::Config::with_tool_events`。状态缺失保持未知。 |
| 4.4 | 工具名称、状态、耗时 | 🟡 | `stdio::ToolEvent`、`codex::ToolEvent` 有关联 ID 和部分元数据。仅看到起止时可测本地耗时，并说明测量口径。 |
| 4.5 | 文件变更和 Diff | 🟡 | Codex `ToolActivity::PatchUpdated(usize)` 是变更数量，不能当成完整补丁。底层确有内容时才显示。磁盘核对和 Git Diff 由 FD 完成。 |
| 4.6 | 命令执行与退出状态 | 🟡 | `SessionEvent::ShellExit`、Codex 工具事件、ACP `ClientServices` 终端回调。仅特定方言或宿主能给退出码。未知不填 0。 |
| 4.7 | 计划与进度 | 🟡 | `SessionUpdate::Plan`、Codex 计划更新、`stdio::ClientServices::cursor_plan`。计划审批与普通工具审批分开。 |
| 4.8 | 子智能体活动 | 🔄 | `SessionEvent::Child`、`S::children/G::children`。只读已观察到的关联关系和状态，不授予控制或共享上下文权限。 |
| 4.9 | 权限审批请求 | 🔄 | 通过第 6 节按会话注册的回调交付，保留一次性回答句柄。只读事件订阅不能回答审批。 |
| 4.10 | 用户输入请求 | 🔄 | `codex::Config::with_user_input`、`stdio::FormHandler`、`ClientServices::cursor_questions`。取决于原生请求。 |
| 4.11 | Token 与上下文变化 | 🟡 | `SessionEvent::Context`、`SessionUpdate::UsageUpdate` 与结束时的 `PromptResponse.usage`。非所有引擎都提供实时数据。 |
| 4.12 | 错误、重试、中断、完成原因 | 🔄 | `acp_client::Error`、`events::Notice::Retry`、`R::StopReason`、`R::Turn`。保留拒绝、截断、确认取消和取消未确认的差异。引擎内部重试不触发宿主重发。 |
| 4.13 | 后台任务变化 | ❌ | 无通用的厂商后台任务流。子智能体活动、终端事件及 TF 工作流状态分别展示，避免据此推断后台任务全貌。 |

**建议的事件交付约定**　TF 按可信作用域、逻辑会话、请求 ID 路由。原生会话 ID、轮次 ID、工具 ID、交互 ID 有值时附加。工具 ID 只在其会话和轮次内关联。正文增量按序传递，审批只交给具备回答权的宿主，最终执行回执单独持久化。状态订阅可合并更新，丢失事件后用快照恢复。原始参数、命令输出、表单答案不进入默认遥测。

## 5. 模型与会话设置 · P0

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 5.1 | 可用模型列表 | 🔄 | `S::model_ids`、`codex::list_models`、`codex::Conversation::models`。只列实际发布的选项。 |
| 5.2 | 当前模型 | 🔄 | `S::model()` 可为空。区分当前已生效与下一轮请求的设置。 |
| 5.3 | 切换模型 | 🔄 | `S::select_model`。Codex 可用 `Conversation::select_model/verify_selection`。回读失败不重发已完成请求。 |
| 5.4 | 获取和设置推理等级 | 🟡 | `S::set_thinking`、Codex `Model.efforts`、ACP `config_options`。Claude 接受十进制 Token 预算，缺少统一当前值读取。 |
| 5.5 | 获取和切换运行模式 | 🟡 | `stdio::Conversation::session_modes/set_mode`。Codex `Config.collaboration_mode` 等为专用配置，不保证可热切换。 |
| 5.6 | 动态配置与选项 | 🔄 | `stdio::Conversation::config_options/set_config_option`、`stdio::session_options`。按当前声明渲染选择项和布尔项。 |
| 5.7 | Slash Commands | 🟡 | `S::command_names/wait_for_command_names`、`stdio::Conversation::available_commands`。Codex 统一入口无命令目录。区分未收到、空列表和不支持。 |
| 5.8 | 模型输入类型 | 🟡 | `codex::Conversation::input_modalities`、`stdio::Conversation::prompt_capabilities`。后者主要是引擎级声明。不能保证具体模型接受。 |
| 5.9 | 配置变更通知 | 🔄 | `SessionEvent::ConfigChanged/CommandsChanged`、`on_update`。收到变化后读取最新选项，重连后重新校验。 |

## 6. 审批与用户交互 · P0

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 6.1 | 工具调用审批 | 🟡 | `stdio::Permissions::with_reviewer`、`codex::Config::with_reviewer`、`R::NativeTools::with_claude_reviewer`。Claude 仅限实际转交请求。Pi 当前只有显式工具名单，缺少逐次审批。 |
| 6.2 | 单次允许与拒绝 | 🔄 | ACP 使用请求实际给出的单次选项，Codex 和 Claude 使用专用回调。没有合法选项时拒绝。TF 桥接路径已有 `acp::interaction` 与 `Events::respond`。 |
| 6.3 | 会话工具信任及撤销 | 🟡 | ACP `Permissions::trust_tool`、`Conversation::set_permissions`，Codex `Config::trust_tool`。两者可通过 `with_mcp_approval` 逐次检查宿主授权。静态信任无统一热撤销保障，必要时重建配置和连接。 |
| 6.4 | 审批模式查询与设置 | 🟡 | ACP `PermissionMode`、`set_permissions`，Codex `Config.approval`、`set_approval_policy`。FD 保存期望策略，实际生效状态须区分可读、待生效和未知。 |
| 6.5 | 沙箱及工作区权限 | 🟡 | Codex `Config.sandbox` 按配置设定。ACP `ClientServices` 可显式挂接文件与终端服务，不能据此约束外部进程的所有本地行为。FD 决定目录信任和权限上限。 |
| 6.6 | 主动提问 | 🔄 | Codex `Config::with_user_input`、Cursor `ClientServices::cursor_questions`，及部分 ACP 方言的提问。普通工具自动许可不可代答。 |
| 6.7 | 结构化表单和选项 | 🟡 | `stdio::FormHandler::new/with_url`、Codex `with_mcp_form/with_openai_form/with_mcp_url`，可选 `structured-forms` 提供 `with_structured_form`。不承诺任意 JSON Schema。 |
| 6.8 | 取消和过期通知 | 🟡 | 原生请求生命周期、回调释放、超时和部分 ACP `SessionEvent::ElicitationComplete` 可用。完成通知不能替代撤销。TF 需统一失效事件，拒绝迟到、重复和跨会话应答。 |
| 6.9 | 多会话审批隔离 | 🔄 | `G::with_acp_services/with_codex_config/with_native_tools` 按会话构建回调。TF 还要绑定宿主主体、会话、轮次与交互 ID，FD 只向授权窗口展示。 |

## 7. 高级会话控制 · P1

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 7.1 | Fork | 🟡 | `S::fork` 支持 Codex 与声明支持的 ACP。Claude 专用 `R::Launch::fork_claude` 创建独立子进程，首轮完成前不可假定新 ID 可持久恢复。Pi 未提供。 |
| 7.2 | 指定检查点分支 | 🟡 | `S::fork_at` 使用 ACP 有效游标或 Codex 指定轮次，后者包含该轮。`S::fork_before` 仅 Codex，排除指定轮。 |
| 7.3 | 会话回退 | 🟡 | `S::rewind` 操作 ACP 游标或 Codex 轮次。`S::rewind_target(n)` 仅预览 Codex 目标，执行前需重核。不会撤销命令和外部写入。 |
| 7.4 | 文件回退及 Dry Run | 🟡 | Claude 专用。经授权以 `R::NativeTools::default().with_claude_file_checkpointing()` 打开或分支，CLI 可能保存本地备份。成功后在下一轮前取 `S::file_checkpoint()`，可能为空。调用 `S::preview_file_rewind` 预览，另行批准后 `S::rewind_files`，检查 `can_rewind` 和 `skipped_links`。超时先核对磁盘。不能跨会话恢复，不回退聊天或撤销终端命令。 |
| 7.5 | Compact | 🟡 | `S::compact` 支持 Codex、Pi，Claude、OpenCode 和 Antigravity 依命令声明。命令完成不保证压缩效果。 |
| 7.6 | 自定义压缩指令 | 🟡 | `S::compact_with_instructions` 支持 Pi 和已公布 `/compact` 的 Claude，Codex 和标准 ACP 暂不提供该定制入口。 |
| 7.7 | 查询子智能体 | 🔄 | `S::children()`、`G::children(&id)` 返回该父会话最近观察到的最多 256 项，缺少状态时保留未知。 |
| 7.8 | 查询后台任务 | ❌ | 当前 AC 没有统一原生任务查询。TF 的 `Harness::workflow/pending_steps/unfinished_workflows` 仅覆盖已交给 TF 的任务。 |
| 7.9 | 外部原生会话查询和恢复 | 🟡 | Codex 和支持的 ACP 可分页选择并严格恢复。Claude、Pi 可尝试用已授权的已知 UUID 恢复，不能自动枚举。禁止仅凭外部 ID 合并会话。 |

## 8. Telemetry 与用量 · P1

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 8.1 | 上下文水位与上限 | 🟡 | ACP、Codex `Conversation::context_usage`、`SessionEvent::Context`。TF `UsageSnapshot.context_used/context_limit`。这是水位，不能作为计费量累计。 |
| 8.2 | 单轮输入、输出 | 🟡 | Codex `turn_usage()` 需要已知基线，Claude 读最终结果，Pi 汇总本轮助手步骤。ACP `PromptResponse.usage` 需确认具体提供方统计区间。 |
| 8.3 | 缓存读取、写入 | 🟡 | `R::Usage.cached_read_tokens/cached_write_tokens`、Codex `Tokens` 与 TF `UsageSnapshot`。保留来源语义，缓存分项不能再次加到已包含缓存的输入总量。 |
| 8.4 | 推理 Token | 🟡 | AC `R::Usage.thought_tokens`、Codex `Tokens.reasoning_output_tokens`。TF 当前 `UsageSnapshot` 尚无独立字段，不能从正文长度估算。 |
| 8.5 | 会话累计用量 | 🟡 | Codex `token_usage().total` 在快照存在时可读。TF `UsageScope::Session` 可标记累计。不能跨重置、恢复或缺失区间盲目求和。 |
| 8.6 | 实际费用 | 🟡 | TF `UsageSnapshot.cost_usd` 接受引擎明确给出的美元费用，桥接可解析 `costUsd`。AC 当前统一 `Usage` 没有通用费用字段。未知不可填零。 |
| 8.7 | 账户额度与限流 | 🟡 | ACP `stdio::quota_status`、`Conversation::quota_snapshot`，Codex `Conversation::rate_limits`，以及 `RateLimitsChanged`、`Notice::Quota`。查询可能访问提供商，按需触发。 |
| 8.8 | 执行耗时 | ✅ | TF `Harness::ask/run_next` 生成 `runtime.turn`，桥接使用 `acp.turn`。读取 `elapsed_ms`，结束事件和 span 只统计一次。 |
| 8.9 | 工具统计 | 🟡 | TF `LocalCodeMode::execute` 的 `tool_calls` 与 `code_mode.tool` 仅覆盖本地脚本。原生工具按会话、轮次、工具 ID 去重，不能把每条更新当成新调用。 |
| 8.10 | 错误分类和追踪 | ✅ | TF `TraceContext::capture/in_scope/bind`、`RuntimeError::is_cancelled`、tracing 结果类别可用。AC 详细错误需在新适配器保留，默认不记原始错误文本。 |

**统计口径待确认**　AC 的运行时文档按单轮介绍 `PromptResponse.usage`，ACP SDK 5.9.0 对应 schema 1.25.0 的 `Usage` 字段注释描述会话累计。标准 ACP 适配器直接保留 `reply.usage`。若没有提供方证据，TF 应使用 `UsageScope::Snapshot`。已确认单轮才用 `Turn`，累计才用 `Session`。先前桌面预演对测试代理采用 `Session`，这不能推及所有 ACP 程序。Codex 恢复后缺少差额基线时可只报上下文。

## 9. MCP、Skills 与 Code Mode · P1

| 编号 | 需求 | 判断 | 可复用的 Rust API 和边界 |
|---|---|---|---|
| 9.1 | 注入 MCP Servers | 🟡 | `stdio::SessionOptions.mcp_servers` 支持 stdio、HTTP、SSE，Codex `Config.mcp_servers` 支持 stdio、HTTP。使用 G 时由 SDK 会话请求传入，避免双重配置。Claude、Pi 的内置工具名单不等价于 MCP 注入。 |
| 9.2 | MCP 连接状态 | 🟡 | ACP `monitor_mcp`、`McpMonitor::discovered/is_ready`、`ensure_mcp` 依赖实际传输发现信号。Codex `require_mcp_tool/ensure_mcp` 可核对必要工具。无统一全量健康面板。 |
| 9.3 | 可用工具查询 | 🟡 | ACP 由持有 MCP 连接的宿主执行 `tools/list`。Codex 可验证指定工具。TF `LocalCodeMode::declarations` 仅描述已授权本地目录，无法列举所有原生工具。 |
| 9.4 | 工具授权和撤销 | 🟡 | TF `Harness::set_tool_access/tool_allowed` 需要 `ports::MemoryStore`，可保存并检查本地策略，须在实际调用处重查。AC 精确授权见 6.3。修改本地记录不会自动撤销第三方已获权限。 |
| 9.5 | Skills 目录 | ❌ | 此 AC 快照没有跨引擎 Skills 目录。不能用 Slash Commands 或 MCP 工具列表冒充。 |
| 9.6 | 原生 Code Mode / PTC 声明 | ❌ | AC Rust 的 `Controls` 尚无通用声明。TF 既有桥接路径的协商结果不能作为原生直连证据。 |
| 9.7 | 原生 Code Mode 开关 | ❌ | 本次 Rust 直连路径无通用开关。TF 桥接的 `AcpEngineConfig.code_mode` 只是协商请求，不能保证执行。 |
| 9.8 | 可选本地 Code Mode | ✅ | TF `code-mode` feature，`code_mode::LocalCodeMode::new/declarations/execute` 复用 rmcp-router 与 QuickJS。宿主显式选择、按授权范围创建、每次调用复核。原生能力缺失时不自动切换。 |

## 职责和迁移顺序

| 负责方 | 交付范围 |
|---|---|
| ⚪ ForgeDesk | 保存用户、工作区、账号选择、可信路径、会话列表和本地标题、偏好、草稿、消息展示和业务数据。提供稳定的业务会话 ID 和每次用户操作的请求 ID。决定忙碌时的策略、权限上限和授权结果，处理登录界面、多窗口、Git Diff、编辑器和本机终端。 |
| TurnForge | 接收宿主提供的身份和会话引用，校验作用域，组合 AC 原生能力、事件、交互应答、Durable 与 Telemetry。提供可选的 Chord、工作流和本地 Code Mode。避免同步跨引擎记忆，保留既有桥接兼容路径。 |
| acp-client 和智能体 | 维护启动参数与方言、协议协商、引擎真实能力、原生上下文和恢复、工具执行及原生回执。复用用户安装的 CLI，按需使用 AgentPools 的进程和租约能力。 |

**建议的交付顺序，待三方确认**

1. **P0 第一批**　TF 按固定修订接入可选 Rust 适配器。先让 FD 仅依赖 TF 跑通 Codex 和一种标准 ACP 的发现、新建、严格恢复、发送、增量、审批、取消确认和结束。使用真实的能力声明决定可用按钮。FD 暂时保留旧适配器作为切换选项，同一个请求只进一条执行路径。
2. **P0 第二批**　接通持久回执、上下文水位、模型配置和交互失效。先使用每轮独立连接，长连接与 `SessionGroup` 并发放到 P1。需要轮内追加的会话从打开时就选择支持追加的连接方式。验证两个不同账号使用相同原生 ID 时事件、审批、取消相互隔离。断线重启后同一请求只回放已完成回执，未决请求进入核对。
3. **桌面切换条件**　FD 的 `src/agent/native.rs`、`acp.rs`、`dispatch.rs` 和 `forms.rs` 中协议处理逐步迁入 TF 或其上游。FD 保留表单展示与决策，`profiles.rs` 保留用户配置，`store.rs` 保留业务数据。旧数据库与旧会话可读，重复提交、审批超时、窗口关闭、连接丢失与取消竞态通过回归后，再删除直接依赖。P1 按声明开放，无需等待所有引擎提供同一功能。

**请 acp-client 开发端后续确认，以下均不阻塞首批接入**

- Rust 是否计划提供可按消息 ID 确认、查询、撤销的原生下一轮队列？Claude 的 `queued` 是否能连同独立的最终结果一起暴露？确认前由宿主选择排队。
- `SessionGroup` 后续能否给每个活动轮次独立的追加句柄，并支持运行期间动态提交其他会话？现有固定批次可保留。
- 标准 ACP `PromptResponse.usage` 能否给出统计范围和来源？可否保留原生费用、推理分项和缺失值？对未公开的 Skills、PTC、后台任务，暂不要求模拟。

## 代码依据与验证范围

**TurnForge**　[公开接口](../../src/lib.rs) · [执行回执](../../src/application/mod.rs) · [状态与作用域](../../src/domain.rs) · [存储契约](../../src/ports/storage.rs) · [ACP 入口](../../src/adapters/acp/direct.rs) · [遥测](../../src/telemetry.rs) · [Chord](../../src/chord.rs) · [Code Mode](../../src/code_mode.rs)。相关测试包括[宿主适配](../../tests/ports.rs)、[队列](../../tests/queue.rs)、[遥测](../../tests/telemetry.rs)、[订阅](../../tests/chord.rs)和[可选工具组合](../durable/effects/tests/composition.rs)。

**acp-client**　链接指向本次固定提交。若远端尚未同步，可在本地执行 `git -C ../acp-client show 91c3c47:docs/runtimes.md`，替换文件路径核对其他源码。

| 关注点 | 接口和测试 |
|---|---|
| 发现、会话与并发 | [目录](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/runtime/catalog.rs) · [会话](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/runtime/session.rs) · [会话组](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/runtime/group.rs) · [批次与取消](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/runtime/group_turns.rs) · [发现测试](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/discovery.rs) · [生命周期](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/lifecycle.rs) · [会话组测试](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/runtime_group.rs) · [并发](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/concurrent.rs) |
| 输入、追加、回退 | [运行说明和 CLI 回环记录](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/docs/runtimes.md) · [控制](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/runtime/controls.rs) · [文件检查点](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/runtime/checkpoints.rs) · [控制测试](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/controls.rs) · [多模态](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/prompts.rs) · [原生回归](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/runtimes.rs) |
| 事件、用量、交互 | [事件](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/events.rs) · [标准 ACP 响应](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/stdio/turn.rs) · [Codex 统计](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/src/adapters/codex/usage.rs) · [Codex 测试](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/codex.rs) · [stdio 测试](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/stdio.rs) · [MCP 回环](https://github.com/yitom486/acp-client-rs/blob/91c3c479462e0139e89652c7875c0f292e261dae/tests/mcp_transport.rs) |

| 验证 | 结果 | 适用范围 |
|---|---|---|
| TF 工作区 | 96 通过，0 忽略 | 在 TF 根运行 `cargo test -q --locked --offline --workspace --all-features -- --include-ignored`。单独的 validation 子项目不计入该数字。 |
| AC 固定快照 | 150 通过，0 忽略 | 导出 `91c3c47` 到隔离目录，在快照运行 `cargo test --locked --offline --all-features --tests -- --include-ignored`。MCP 回环测试使用 Node 与 `MCP_TEST_SDK` 指向的官方 SDK 1.32.0。本次包含 Claude 队列与追加区分、独立分支、文件检查点和跨会话拒绝测试。 |
| [FD 遥测预演](README.md) | 既有 29 项通过，另加 1 项用量验证通过 | 临时副本沿用桌面的 AC 修订并接入 TF 工作区。只验证旧连接路径和遥测，尚未验证 FD 单依赖迁移。 |

以上为源码与本地测试证据。CLI 版本观察引用 AC 仓库的运行记录，本次没有逐个登录八个真实服务。安装、认证、额度和最终可用能力均以用户本机握手和当前会话为准。
