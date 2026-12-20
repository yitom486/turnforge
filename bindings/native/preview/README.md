# 统一运行时本地预览

适用于 TurnForge、ForgeDesk、acp-client 三个仓库相邻检出的开发环境。此入口复用 [原生试用包](../README.md) 的执行代码，额外开启 acp-client 的 `runtimes`。桌面基线为 `cae28e8aa553a5f1d3c5b90a26e39b4db80f8911`，推荐候选为 `c4cfe96a021d3ad5a9219d685331b5d7bde8b0dd`。两者均通过[双版本迁移预演](../../../validation/forgedesk/README.md)。路径依赖随本地源码变化，Cargo.lock 无法锁定其提交。其他机器没有该版本时继续用原试用包。

预览与本地 Git 候选包使用同一份 [Rust 入口](../src/lib.rs)。预览适合同时修改两仓代码。要排除相邻 acp-client 未提交变更的影响，可按[固定提交预演](../../../validation/forgedesk/README.md#验证固定提交的候选包)测试。ForgeDesk 目前使用以下依赖。

```toml
[dependencies]
turnforge = { package = "turnforge-native", path = "../turnforge/bindings/native/preview", features = ["chord"] }
```

## 目录与投递

```rust
use turnforge::runtime::{discover, Feature};

for (recipe, candidate) in discover() {
    let caps = recipe.capabilities();
    let steer = caps.get(Feature::Steer);
    println!("{} {:?} candidate={} steer_route={}",
        recipe.id, recipe.protocol, candidate.is_some(), steer.implemented);
}
```

`discover()` 按上游顺序枚举全部内置项，逐项搜索 PATH 的绝对目录。找不到候选也保留该项。候选路径须经宿主核准。此调用不会启动 CLI、探测登录、确认版本或代为安装。`lookup(id)` 只识别上游 ID 和别名。未知 ID 保持缺失。

| 用途 | 入口 | 可靠执行范围 |
| --- | --- | --- |
| 新建内置 ACP 轮次 | `native::Agent::builtin_acp(account, id, program, options)` | 复用目录提供的参数与方言，沿用 `Agent::start`、Harness、SQLite 或宿主存储。 |
| 自定义 ACP、原有桌面会话 | `Agent::acp`、`Agent::codex` | 保留原 Key、程序和参数。旧数据只有在核实身份后才使用 `Scope::LegacyForgeDesk`。 |
| 长连接直接执行并保留回执 | [`tracked::TrackedGroup`](tests/tracked.rs) | 为新建的空组传入 Harness、独立配置身份、主体、恢复方式和更新回调。`start` 返回回放或单轮句柄及 future。需要执行队首时显式调用 `start_next`，桌面回执兼容入口为 `start_submission`。 |
| 显式复用连接、观察原生能力 | `runtime::Launch::new(recipe, program).sessions(cwd)` | 直接透传 `SessionGroup`，宿主须驱动每个 future 并等待 `disconnect`。此路径没有自动写入 Harness 回执。 |

同一目录条目的别名在新建内置 ACP 配置时归一化。内置方言与自定义标准 ACP 使用独立的运行配置标识，即使可执行文件和参数相同也不能自动接续。`claude-acp` 不会转换成原生 Claude。原生 Pi 和 Claude 可通过上游运行时透传，尚未接到 `Agent::start` 的可靠执行路径。

## 长连接回执和恢复

从 `206ddc0` 升级时需同步更新 acp-client 至上述任一修订，才能使用握手快照、会话配置和批量取消。`TrackedGroup::new(group, ledger, profile, principal, restore, send)` 接受已配置且尚未打开会话的组。`profile` 应区分实际协议、CLI、配置、账号与原生存储。`principal` 必须匹配 Key 的主体。`Restore::Resume` 和 `Restore::Load` 由宿主明确选择，恢复失败时不会另建线程。

`start` 返回 `Submission::Replay` 时无需调用 CLI，也没有新用量。收到 `Live { handle, run }` 后，在本地执行器中持续驱动 `run`。只用对应的 `handle` 追加与取消。结束后读取 `TrackedGroup::turn_evidence` 或 `Harness::turn_evidence`。表中结果指初始提示，不能用于推断追加、工具调用或外部文件副作用。

| 终态证据 | SQLite 兼容状态 | 接入方处理 |
| --- | --- | --- |
| `Completed` 且已取得完整回复 | `Done` | 重放已保存的结果。正常返回的拒答也有对应停止说明。 |
| `NotSent`、`Rejected`、`Failed` | `Abandoned` | 原请求 ID 封存，具体原因从证据读。只有 `NotSent` 证明未提交。明确失败也可能已有副作用。 |
| `Cancelled` | `Cancelled` | 以引擎确认的结果为准。发出取消信号后仍要等待。 |
| `CancelUnconfirmed`、`Unknown`、有完成事件但未取得完整结果 | `Sent` | 暂停当前会话，禁止自动重发。核对后由宿主显式处理。 |

SQLite 首次结算时在版本 9 的库内增加 `turn_execution`，以原轮次为唯一外键。证据与旧回执在同一事务写入，失败时一起回滚。证据表不保存正文、工具参数或原生请求 ID。原生关联 ID 仍可从本轮句柄读取。已绑定的执行 Future 被丢弃时，TurnForge 尝试保存当时的发送、接收、入队和运行证据，结果保守记为 `Unknown`，不解除阻塞。未被轮询的 Future 仍按原规则释放预留。宿主进程崩溃、存储失败、旧记录或未实现证据存储的宿主可能缺少证据，仍应按原回执处理。可参照[存储回归](../../../tests/turn_evidence.rs)。

自带存储可实现 `ExecutionStore::settle_turn` 和 `turn_evidence`。默认实现仅按原接口提交完整结果和确认取消，其他状态继续待核对，查询返回 `None`。直接使用 `SessionGroup` 时由调用方自行管理回执。

`tracked::measurements` 将 `UsageSnapshot` 分为 `Turn`、`Session`、`Snapshot` 和 `LastCall`。只累加 `Turn`。上下文水位只取明确报告的值，最近一次调用与推理 Token 都不重复计入总量。最近一次调用的缓存写入为零时，上游解码无法区分缺失和真实零值，保留未知。非美元费用可从原始 `TurnReport` 中获取。[统计测试](tests/scopes.rs) 覆盖上述区间。

## 查询待核对轮次

`jobs.pending_turns(Channel::Topic)?` 从当前组的工作区、主体、运行配置和指定频道中查询尚在准备或已获准发送的轮次。无需连接 CLI。独立轮次和重启后的宿主可直接调用 `harness.pending_turns(workspace, principal, channel, profile)?`。SQLite 用一个读事务查询，旧库缺少可选表时无需迁移。自带存储可实现 `ports::PendingTurnStore`。

- 快照按提交顺序返回逻辑会话名、请求 ID、是否来自持久队列、是否已绑定、可选执行证据和检查点存在标记。不包含票据、消息或原生 ID。队列中尚未领取的请求继续使用 `unfinished` 查询。
- 结果可能包含正在执行的请求。`dispatched` 只表示已获准发送，`has_checkpoint` 只表示保存过关联标识。宿主先核对仍在运行的任务，再对匹配的 Codex 轮次调用 `inspect_pending`。查询不会提交、撤销或重发请求。

## 指定队首与桌面附件

宿主决定何时排队和继续。`TrackedGroup` 只使用传入的 `Harness`，一次调用最多领取一条消息。`profile` 必须与入队时相同，复用旧会话前核实协议、用户、账号、工作区、程序和参数。不同原生配置不能共用旧身份。

| 输入来源 | 入口 | 行为 |
| --- | --- | --- |
| 已入队的指定请求 | `jobs.start_next(&key, expected_id).await` | 仅取该队首。文本和附件均取自已保存的快照。空队列或队首不符返回 `QueueChanged`，已有未决任务返回 `Pending`。 |
| 桌面独立轮次的输入 | `jobs.start_submission(&key, request, submission).await` | 接收原 `native::Submission`。`QueueHead` 等价于 `start_next`。`Media` 沿用单附件的大小和格式限制，输入回执仅追加类型、字节数和 SHA-256。输出仍可能包含引擎复述的内容。 |
| 原有多附件直接投递 | `jobs.start(&key, request, text, attachments).await` | 保留原有的附件快照及比对规则，不与桌面单附件的摘要格式互换。 |

三种入口都可用对应的 `*_with_controls` 在发送前设置会话。配置或附件预检失败、派发前丢弃尚未驱动的 `run` 时，持久请求回到原队首。派发后丢失结果会阻止后续请求。宿主应持续驱动 `run`，自行决定是否继续队列。保留桌面对附件轮次禁用追加的规则。长连接的交互入口由宿主显式选择。

## Codex 中断后只读核对

预览包显式开启 `codex-reconcile`，使用 acp-client `647fc4c`、`edb3ee4`、`6b809e9`、`d980a0a` 或 `c4cfe96`。旧基线 `cae28e8` 不提供 `saved_turn`，请保持此功能关闭。独立轮次 `Agent::start` 不采集这项关联信息。

```rust
// 在发送前为可信的 Codex 连接组显式启用。按原有方式提交并驱动 run。
let mut jobs = jobs.with_codex_recovery();
```

```rust
// 重启后，用同一库、身份和工作区创建新的 Codex 组，选择 Restore::Resume。
let record = restored.inspect_pending(&key, "request-1").await?;
let status = record.as_ref().map(|turn| turn.status.as_str());
```

- 默认不会写入原生轮次 ID。启用后，运行时首次观察到待核对的轮次 ID 时，通过已绑定的票据保存关联。SQLite 在版本 9 库内按需建立 `pending_native_turn`，只记录当前执行行号和原生轮次 ID，线程 ID 沿用既有会话记录。离开 `Sent` 时自动清除此关联。宿主存储可实现 `TurnCheckpointStore`。
- 核对时按工作区、主体、会话、运行配置和请求查找未决回执，严格恢复原线程，调用上游 `SessionGroup::saved_turn`。查询前后核对关联，仅读取状态元数据。正在执行的会话不能并发查询。连接失效时应先结束原轮次并释放失效绑定，或使用新组。
- 尚未收到轮次 ID 就崩溃、记录写入失败、查无记录、旧回执或查询错误均不能证明未发送。写入失败时记录不含标识符的告警并继续原执行。即使状态为 `completed` 或 `interrupted`，查询也不会合成回复、改变回执、推进队列或补发请求。由宿主核对回复、工具结果及文件副作用后显式处理。

## 长连接的会话设置

建会话前，若 `Agent::probe` 已返回 `Probe::Acp(response)`，对同一运行时使用 `recipe.negotiated_capabilities(&response.agent_capabilities)?`。这一步复用握手，无需再启动进程。`declared` 表示智能体的声明，`available` 仍可能是 `Unknown`。已有会话优先读取 `jobs.capabilities(&id)?`。`model_choices` 和 `commands` 为 `None` 时尚无目录，`Some(vec![])` 表示收到了空目录。

首次发送或严格恢复时，可在输入预检前应用用户选定的设置。只在当前引擎和模型支持相关选项时传入。无需设置时仍用 `start`。

```rust
let submission = jobs.start_with_controls(&key, "request-1", "检查项目", &[], async |mut route| {
    route.select_model(model).await?;
    route.set_thinking(effort).await
}).await?;
```

- 先检查身份和回执。回放直接返回，跳过配置。设置错误会阻止本次提示词投递，恢复的原生会话可能已接受前面的设置。设置变更不会创建第二份回执。请求 ID 仍用于去重，重复使用它不会重新选择模型。
- 已打开的会话使用 `jobs.controls(&id)` 取得同样的受限接口。`model_ids` 和 `command_names` 透传目录查询，`set_mode` 和 `set_config_option` 只适用于 ACP。布尔配置可传 `native::stdio::SessionConfigOptionValue::boolean(value)`。会话忙碌时，读取能力快照仍然可用，修改设置会返回 `SessionAlreadyOpen`。
- 设置回调独占连接组的可变借用。先在 UI 收集用户选择，再运行短时配置。等待 `start_with_controls` 返回后再关闭连接组。收到 `Live` 时继续驱动 `run`，取回执并按对应句柄控制轮次。

## 原生 MCP 与会话撤权

在预览包开启 `runtime-mcp`，使用 acp-client `d980a0a` 或 `c4cfe96`。该功能复用 CLI 的 MCP 连接，无需启动额外网关或启用 SQLite、QuickJS。已有独立轮次仍可通过原来的配置传入服务。核心库的 `mcp` 功能用于提供服务，两者可以分开使用。

在打开首个会话前安装 [MCP 配置工厂](../src/tracked/mcp.rs)。下例中的 `policy` 由宿主管理，按账号、工作区和逻辑会话取出已批准的服务及撤销信号。

```rust
use turnforge::tracked::McpConfig;

let jobs = jobs.with_mcp(move |key| {
    let grant = policy.for_session(key)?;
    Ok(McpConfig {
        servers: grant.servers.clone(),
        required_tools: vec![("math".into(), "add".into())],
        revocation: grant.revocation.clone(),
    })
})?;
```

- 工厂在新建和严格恢复时同步调用，已完成请求直接回放，不会重新读取凭据。配置错误应返回错误，避免静默回退到空配置。CLI、账号、受信配置及存储身份由宿主的 `profile` 区分。服务描述可能携带密钥，请勿写入日志、回执或配置标识。
- 通过 `required_tools` 登记每次连接都需要的精确工具。临时追加可用 `route.require_mcp_tool(server, tool).await?`，仅在当前连接有效。`route.ensure_mcp().await?` 查询已登记的条件，空要求下成功不能证明发现了工具。就绪检查不会授予调用权限。
- 首次配置可在 `start_with_controls` 等回调使用 `route.session_id()` 和 `route.monitor_mcp(server).await?`。后续使用 `jobs.controls(&id)`。原生组在忙碌时拒绝修改。不要在组工厂和会话请求中重复填写服务。

| 引擎 | 发现与限制 |
| --- | --- |
| 标准 ACP | 使用该会话真实传输的 `McpMonitor`。宿主收完已认证连接的全部工具分页后调用 `discovered_tools`，按连接持有返回的 `McpConnection`。变更时先 `replace_tools(&[])`，再替换完整清单。不能合并多条连接或用旁路探测冒充实际发现。如果 CLI 独占传输，缺少可靠证据时不要声称已验证。 |
| Codex | 使用线程原生状态查询，`monitor_mcp` 返回 `MethodNotFound`。 |
| Claude | 由 acp-client 动态配置并查询实际状态。区分需要重新认证、工具缺失和执行失败。 |
| Pi | ACP 服务描述和强制发现不受支持。宿主可以在 `SessionGroup::with_native_tools` 中显式选择 `NativeTools::with_pi_mcp`，该目录同时影响身份和原生会话。空服务、空要求可只绑定撤销信号。 |

宿主撤销一个授权范围时，先更新授权记录和服务端凭据，再调用该范围的 `revocation.cancel()`。ACP 监视器随之失效，活动轮次通过原生句柄请求取消。普通断线只释放对应连接的发现凭证。撤权后需要先释放旧会话，再以新授权严格恢复。启用本地 `code-mode` 时，可把同一信号传给 `LocalCodeMode::with_revocation`。它会中止脚本并阻止后续执行。所有实际工具仍需逐次校验身份、权限与参数，已产生的副作用无法回滚。

工具缺失或宿主撤权发生在绑定前时，直接请求撤销预留，排队请求回到原队首。绑定后如果底层再次检查发现工具已消失，按实际证据结算。`NotSent` 会封存请求 ID，取消未确认或结果未知时仍阻止重发。参见[跨引擎回归](tests/tracked/mcp.rs)。

## 长连接交互与停止原因

在首次打开会话前，按引擎选择一个[交互入口](../src/tracked/interactions.rs)。这些方法会替换对应的配置工厂和回调，请在新工厂中传回原有的权限、沙箱及超时设置。已有自定义回调的应用也可以沿用原来的 `SessionGroup` 工厂。

| 入口 | 配置工厂返回值 | 交给宿主的 `native::Interaction` |
| --- | --- | --- |
| `with_acp_interactions` | `(stdio::SessionOptions, stdio::ClientServices)` | 单次审批和 ACP 表单。保留已有自动授权规则，替换整个表单处理器。 |
| `with_codex_interactions` | `codex::Config` | 单次命令或文件审批、问题、MCP 与 OpenAI 表单。原生审批策略可能跳过回调。 |
| `with_claude_interactions` | `runtime::NativeTools` | 仅处理 CLI 实际转交的工具请求。Pi 只支持预设工具名单，不能安装 Claude 的审批处理器。 |

```rust
let jobs = jobs.with_codex_interactions(make_config, move |request| {
    // tx 是该账号可信窗口的非阻塞发送端。窗口关闭时丢弃请求。
    let _ = tx.send(request);
})?;
```

每个 `tracked::InteractionRequest` 带有原生 `session_id`、宿主请求 ID `request` 和一次性 `card`。同一账号和工作区的连接组内，按会话和请求定位界面，每个请求都用自己的应答通道。不要跨组复用应答、记录详情或向所有窗口广播。接收端关闭时撤下卡片，迟到答复直接丢弃。审批详情超过 16 KiB 时禁止允许。回调应立即返回，由宿主异步展示。

实时成功回执的 `stop` 和独立轮次复用 `native::Stop`。`EndTurn`、`NoText`、`Refusal`、`MaxTokens` 和 `MaxTurnRequests` 分别表示正常结束、无正文、拒答和两类限制。`with_stop_note` 自定义回执尾注，正文流保持原样。历史 `Replay` 只有保存的输出，不从尾注推断原始原因。取消和断线仍需检查执行证据。

## 会话事件、工具和文件变更

- 在首次驱动 `run` 前，从 `handle.snapshot().session_id` 取得 ID。通过 `jobs.subscribe(&id)?` 接收有容量限制的 `runtime::SessionEvent`。慢读者可能丢失增量，可用 `jobs.children(&id)?` 和 `jobs.tasks(&id)?` 刷新已观察的快照。
- Claude 后台任务快照需要预览功能 `runtime-events`，可配合 `6b809e9`、`d980a0a` 或 `c4cfe96`。旧基线保持关闭。启动后缺少状态时保留未知，按会话内的任务和运行 ID 关联。宿主继续驱动协议读取才能取得新通知。
- 正文和工具更新走构造时提供的 `SessionNotification` 回调。`native::ToolEvent::from_update(&note.update)` 提取工具状态，按组、会话、请求和工具 ID 合并，缺失字段保留原值。
- 文件内容仅由宿主显式订阅。ACP 通过 `ClientServices::on_tool_diffs` 提供工具级新旧文本，Codex 通过 `Config::with_turn_details` 的 `Detail::FileChanges` 提供条目级补丁，`Detail::Diff` 则是整轮补丁。列表更新按快照替换，空列表清除，未提供时保留原值。详见[两种原生回调测试](tests/tracked.rs)。文件快照不证明修改已写入磁盘。

## 退出和断线

已成功新建、尚未绑定的会话在预检或配置期间被丢弃，或宿主丢弃从未轮询的 `run` 时，可显式调用 `jobs.release_abandoned().await?`。下一次连接或恢复前也会尝试清理。已经绑定或恢复的会话不在此列。投递后丢弃执行仍需核对回执。

宿主先停止接收新请求，等待正在准备的提交返回。`jobs.active_turns()` 包含已保留但尚未轮询的轮次。`jobs.cancel_active()` 只向当时的轮次发信，返回新增信号数，重复调用可能为零。继续并发驱动所有 `run`，分别核对结果及回执，最后 `jobs.disconnect().await`。首个失败不能导致其他执行被丢弃。

失联后可用 `jobs.actions(&id)?` 识别 `Invalid`，再调用 `jobs.release(&id).await` 释放本地绑定。该操作不能确认远端关闭，不能清除未决回执。参见[并发、取消与断线测试](tests/tracked.rs)。

## 受信任宿主的原生事件

在 `c4cfe96` 或对应的本地检出上显式开启 `native-events`。`runtime-events` 仍用于 Claude 任务等原有扩展。普通执行、Chord 和待核对查询无需打开原生数据回调。

```rust
use turnforge::runtime::NativePayload;

let mut jobs = jobs.with_native_events(move |key, request, event| {
    match event.payload {
        NativePayload::Tool(tool) => {
            // 仅提取获准显示的字段，工具 ID 在当前轮次内有效。
            let _status = (key, request, event.session_id, tool.id, tool.status);
        }
        NativePayload::Finished { execution, .. } => {
            // 这里是协议终态。继续等待 run 和回执提交。
            let _outcome = execution.outcome;
        }
        _ => {}
    }
});
```

`TrackedGroup` 对每次 `start_turn` 绑定逻辑 Key、请求和原生会话。回调替换底层组的原生观察者。并发轮次保留各自的绑定，回放无新事件。底层提供的 `Update`、`Tool`、`Activity`、`CodexDetail` 和 `Finished` 通过同步借用透传。可从 `ToolPayload` 区分 ACP、Codex、Claude 和 Pi 的原生数据。连接级通知继续通过原有接口读取。

宿主回调须快速返回，避免阻塞、写盘或记录敏感原文。原生参数、结果和文件内容不进入通用指标或 Chord。原有 `on_update` 仍负责正文与工具计数，两路不能重复累加。断线可能收到带错误的 `Finished`，预检失败和丢弃 Future 没有该通知。最终以 `run.await` 和持久回执为准。参见[并发与断线测试](tests/tracked.rs)。

## 长连接的只读订阅

启用可选的 `chord` 后，可在 `start` 成功时为本轮取得[只读观察句柄](../README.md#多窗口只读订阅)。

```rust
let submission = jobs.start(&key, "request-1", "检查项目", &[]).await?;
let metrics = submission.metrics();
let (submission, view) = submission.observed();
let other_window = view.clone();
```

`Replay` 的快照已是 `Replayed`。`Live` 必须继续在原本地执行器上驱动返回的 `run`，开始驱动时阶段从 `Connecting` 变为 `Executing`。订阅不会启动后台执行。通过 `with_acp_interactions`、`with_codex_interactions` 或 `with_claude_interactions` 交给宿主处理的审批显示 `WaitingForApproval`，提问与表单显示 `WaitingForInput`。多个交互同时存在时优先显示等待输入，全部答复或撤回后恢复执行状态。自定义底层回调不推断等待状态。直接调用 `TurnHandle::cancel` 不会主动发布 `Stopping`。结束时可见 `Completed`、`Cancelled` 或 `CheckReceipt`。丢弃 `run` 会提示核对回执，无法证明请求未提交。参见[长连接回归](tests/tracked.rs)。

`Submission::metrics()` 为实际轮次返回[工具统计与用量](../README.md#工具统计与用量)的只读订阅。回放返回 `None`。每次订阅都属于当前连接组的当前轮次，跨账号同名会话与工具 ID 独立统计。用量区间与 `measurements(&receipt.report.usage)` 一致。观察者不持有审批、取消或追加权限。

预览版 `tracked::Run` 现在是实现 `Future` 的结构体。直接 `run.await`、`tokio::join!` 和 `run.as_mut()` 仍可用。若已有容器要求原来的装箱 Future 类型，用 `run.into_boxed()` 取回内部 Future，无需再分配。

## 忙碌操作与证据

- 启动前查看 `recipe.capabilities()`，建连后读取 `group.capabilities(&id)`。`implemented` 表示客户端有对应实现，`declared` 记录对端声明，`available` 表示当前证据下的可用性。缺少证据时保留 `Support::Unknown`。
- `runtime::actions(&mut group, &id)` 不发起 RPC。`Ready` 表示本地可用，仍需核查未决回执。`Busy` 可能早于第一次写入。`Missing` 或 `Invalid` 禁用轮内操作。组只在同一账户、工作区和信任范围内复用。
- 忙碌时 `steer`、`cancel` 和 `native_queue` 分别表示轮内追加、请求取消和可独立追踪的原生下一轮提交。Codex 的追加有实现，但本次握手未确认可用，保留 `Unknown`。Pi 的模拟会话返回 `Yes`，Claude 和标准 ACP 返回 `No`。最终以当前轮 `TurnHandle` 返回的结果为准。
- 本次目录的 8 项均未实现独立下一轮入队。查询或删除待执行项不能证明支持可靠入队。需要等下一轮时，由宿主明确选择已有持久队列。收到原生入队证据或投递结果未知时，禁止向宿主队列再写一次。
- `group.start_turn` 返回句柄及待驱动的 future。保存句柄，在错误路径也读取 `snapshot()`。`delivery`、`accepted`、`queued`、`running` 和 `outcome` 分开判断。`NotSent`、`Cancelled`、`CancelUnconfirmed` 与 `Unknown` 有不同含义。取消请求发出后继续等待结果，结果不明时先核对，禁止自动重发。

[回归用例](tests/runtime.rs) 展示了同一 Codex 连接的并发控制、四种协议的忙碌状态、Pi 中断和 OpenCode 方言回放。按[预演说明](../../../validation/forgedesk/README.md)使用固定提交离线复现。
