# TurnForge 能力验证

[ForgeDesk 离线验证](forgedesk/README.md)在临时副本里使用本地 TurnForge、桌面端原生 acp-client 和两个协议测试程序，不改动桌面项目。

[四项能力组合验证](durable/effects/tests/composition.rs)使用固定脚本和本地测试工具。运行 `cargo test --locked --manifest-path validation/durable/effects/Cargo.toml --features composition`。验证 Chord、QuickJS、工具与 agent-effects 回调的追踪关系，核对重复调用只写入一次、参数冲突被拒绝、撤销授权后无法读取已缓存的回执。示例中的稳定调用 ID 仅对应一个经宿主批准的写入，不可复用于其他操作。

[Durable 中断与恢复验证](durable/README.md)单独比较 TurnForge、agent-effects 和 durare 的重启行为、重复写入风险与 SQLite 依赖兼容性。

[SQLite 驱动基准](sqlite/README.md)比较同步 rusqlite、阻塞任务和 SQLx 的读写延迟、吞吐量、Tokio 调度、内存与程序体积。

## Code Mode 与 Telemetry

建议沿用引擎原生 Code Mode。宿主显式启用 `code-mode` 并创建 [LocalCodeMode](../src/code_mode.rs) 时，才通过 `rmcp-router` 在本地提供工具。它在本地测试中复用了现有的 MCP SDK，也能把 Chord 的取消请求传到正在运行的脚本。追踪方面，宿主可以在现有 `tracing` 上挂 OpenTelemetry 层。TurnForge 无需安装全局订阅器或启动采集服务。

三个目录都是独立 Cargo 工作区，各自保留锁文件。它们通过路径依赖使用本地 TurnForge，不影响根工作区的依赖解析。两个 QuickJS 方案分开编译，未验证同时链接进同一程序。

### 实测结果

测试环境为 Linux x86_64、Rust 1.100.0。轻量配置共 14 项，启用适配器后共 15 项，后者连续三轮通过。三个工程均通过 rustfmt 和 Clippy 检查。测试仅使用受控脚本、模拟工具、内存传输和内存导出器。

| 工程 | 已验证 | 接入限制 |
| --- | --- | --- |
| [router](router/tests/probe.rs) · rmcp-router 0.13.0，MIT | 9 项。内存 MCP 连接验证工具发现与调用。另测直接执行与 TurnForge 适配器下的同名工具并发隔离、目录过滤、默认不暴露、只读策略、调用预算、并发已满、Chord 取消、授权范围撤销与隔离、超时后重新执行和追踪脱敏。 | 本地适配器从宿主的 RouterManifest 编译目录，ToolInvoker 逐次检查授权。Chord 取消令牌通过回调连接到 tokio-util。中止等待不代表下游副作用已撤销。 |
| [skarn](skarn/tests/probe.rs) · skarn-codemode 1.0.1，MIT 或 Apache-2.0 | 4 项。执行带类型标注的脚本，切换两组同名工具，验证未注册工具、调用预算、超时后重新执行和 Chord 接入 | ToolBridge 不要求 Send。示例用 Tokio 阻塞工作线程在本地创建并执行桥，只有结果返回 Chord。只检查启动前取消，未验证在途取消和真实 MCP 传输。 |
| [telemetry](telemetry/tests/probe.rs) · tracing-opentelemetry 0.34.0，MIT · OpenTelemetry SDK 0.33.1，Apache-2.0 | 3 项。并发调用保持宿主、chord.call、工具三层关系，区分业务成功和失败。另测丢弃调用、取消后返回、预取消与失效引用各有一条结束事件。开启 ACP 后，空队列、结果重放、取消及工作流均导出 outcome 与 elapsed_ms。采集结果中未出现测试用的私有字段标记。 | 仅验证当前示例的追踪，不覆盖任意宿主自行添加的属性、指标、远端采集或真实模型调用。 |

轻量配置下，按当前平台的 Cargo 普通依赖树去重，router、skarn、telemetry 三个工程分别有 93、190、62 个条目，含验证工程本身和 TurnForge。这是测试工程的依赖范围，不能据此推算发布包体积或性能。

两种执行器的工具调用都没有新建 Sidecar。测试未覆盖恶意脚本隔离或外部服务鉴权。实际接入必须由宿主逐次核对工具授权，不应依赖注解决定访问权限。引擎实际执行结果不确定时，禁止因超时或取消自动重发。

### 复现

在仓库根目录运行。首次构建需要下载依赖和本机 C 编译器。测试中的忙循环仅验证中断，建议在 CI 中为整个测试进程设置独立超时。

```sh
set -e
for p in router skarn telemetry; do
  manifest="validation/$p/Cargo.toml"
  cargo fmt --manifest-path "$manifest" -- --check
  cargo test --locked --manifest-path "$manifest" --target-dir target/validation
  cargo test --locked --manifest-path "$manifest" --target-dir target/validation --all-features
  cargo clippy --locked --manifest-path "$manifest" --target-dir target/validation --all-features --tests -- -D warnings
  cargo tree --locked --manifest-path "$manifest" --prefix none -e normal | sed 's/ (\*)$//' | sort -u | wc -l
done
```

默认只启用 TurnForge 的 `chord`。带 `--all-features` 时，两个执行器工程额外启用 `turnforge/mcp` 以检查依赖兼容性，追踪工程启用 `turnforge/acp` 并使用内存 SQLite。启用特性不会启动专用记忆服务。

Rust 工作区的 [ACP 协商测试](../tests/sidecar.rs) 通过发布版桥和模拟智能体验证了 PTC 开启、关闭及缺失能力三种情况。

已有 Node 绑定和本地 ACP 测试依赖时，可以单独运行以下三项原生模式回归。它们验证底层声明支持时的开关和未声明时回到原生模式，使用现有模拟 ACP 进程。

```sh
node --test --test-name-pattern='^capability ' bindings/node/test/harness.test.cjs
```
