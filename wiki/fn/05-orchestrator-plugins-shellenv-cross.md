# FN-05 · 编排委托 · 插件 · A2A · IM · 命令执行运行时 · 横切服务

> 函数级参考：[整体架构](../02-整体架构.md) · [编排与外部委托](../07-编排与外部委托.md) · [插件·Shell·IM·A2A](../08-插件-Shell-IM-A2A.md)
> 本卷覆盖 `yeli-core` 中除 ai_chat / runtime / anima / 壳层之外的全部模块：orchestrator、plugins、a2a、im、shell(.rs)、exec_runtime 与横切服务（config / events / error / keyring / dpapi / git_history / 日志脱敏）。**compaction 已于 2026-12-01 整体删除**（见下文「compaction.rs — 历史压缩」节），不再是本卷覆盖范围。

## 目录

| 模块 | 职责一句话 |
|------|-----------|
| [orchestrator](#orchestrator--外部委托链路) | 本机 CLI 定位/探测 + ProcessManager + Node bridge，把任务委托给用户本机 CLI 并全程监督 |
| [plugins](#plugins--插件系统) | 插件宿主 / manifest 校验 / 权限 / ToolRegistry 动态工具注册 |
| [a2a](#a2a--agent-to-agent-http-服务) | 对外暴露 Agent Card + JSON-RPC 2.0 的 HTTP 服务 |
| [im](#im--即时通讯网关) | QQ/微信通道配置 + WebSocket 连接管理 |
| [shell.rs / exec_runtime](#exec_runtime--命令执行运行时) | Git Bash / PowerShell 后端 / 单程序白名单策略 / 持久 cwd / PTY 终端 / 后台任务 / 输出截断 |
| [横切服务](#横切服务) | 配置、事件常量、错误、密钥、压缩、Git 历史、日志脱敏 |

---

## orchestrator — 外部委托链路

```mermaid
flowchart LR
    O["runtime::run_turn<br/>task_origin::scope"] --> A["ai_chat.tools<br/>task（create）/ delegate_to_*"]
    A --> C["ProcessManager::spawn<br/>捕获原始 thread_id"]
    B["orchestrator::commands<br/>IPC 绑定已有会话根线程"] --> C
    C --> D["agent_registry::resolved_executable<br/>--version + 30s 快照"]
    D --> E["DelegationClient::launch<br/>按 AgentEntry::transport 路由"]
    E --> F["ACP：opencode acp / dsh --profile acp / cmd acp<br/>Claude CLI：-p stream-json / --bg"]
    F --> G["send_prompt<br/>DelegationEvent Update/Session"]
    G --> H["transcript + record.json<br/>有界观测"]
    H --> I["publish_task_status / progress<br/>task-transcript / task-session"]
    C --> J["isolation + WriterCoordinator"]
    K["cancel / shutdown"] --> L["取消/关闭生命周期<br/>先清理后 result（改造中）"]
    L --> D
    L --> G
    T["cfg(test) RejectAll<br/>历史 ACP/PM 测试"] --> C
    T --> P["审批只拒绝 + fs 禁用 + terminal 不声明"]
```

### orchestrator/commands.rs — 命令入口层

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `validate_cwd(cwd)` | cwd 安全校验：必须是存在的绝对路径目录，且不得指向系统关键目录（防前端/agent 注入 cwd 在任意目录执行命令） | `orchestrator_spawn` | 无（纯校验） |
| `orchestrator_spawn(app, pm, adapter_name, briefing)` | IPC 入口只读既有会话根线程映射并绑定来源，不创建/恢复冷线程；无映射则未绑定。工具路径直接进 PM，不经此处 | rpc.rs 分发 | `task_origin::scope`、`ProcessManager::spawn` |
| `orchestrator_cancel(pm, task_id)` | 取消任务 | rpc.rs | `ProcessManager::cancel` |
| `orchestrator_collect_result(pm, task_id, wait_timeout_secs)` | 收集结果（阻塞等待或超时） | rpc.rs、`task` 工具（wait） | `ProcessManager::collect_result` |
| `orchestrator_list_active(pm)` | 活动任务列表 | rpc.rs | `ProcessManager::list_active` |
| `orchestrator_cleanup_finished(pm)` | 清理已完成任务记录 | rpc.rs | `ProcessManager::cleanup_finished` |
| `orchestrator_list_agents(_pm)` | 列出本机 CLI 检测结果（sync `list_agents` 包 `spawn_blocking`；30s 快照） | rpc.rs（前端选择器/模型注入） | `ProcessManager::list_agents`、`agent_registry::detection` |
| `orchestrator_get_record` / `orchestrator_list_records` / `orchestrator_read_transcript` | 委托档案（含终态 errors / diagnostic / failure_stage）、原生会话/background_id、有界 transcript（档案在而 transcript 缺失回空串） | rpc.rs / `task`（get/output/view） | `session_store` / PM 内存档案 |
| `orchestrator_open_native` | 推导原生界面/续接动作；运行中不伪造 attach | rpc.rs / Agent 空间 | `open_native::build_hint` |
| `run_project_command(cmd, cwd, timeout_secs)` | 白名单项目命令（构建/测试等固定集合） | rpc.rs | shell 执行 |
| `run_simple_command(program, args, cwd, timeout_secs)` | 单程序执行（非 shell 解释） | rpc.rs | shell 执行 |

> `task` 的 view action（`ai_chat/tools/task_view.rs`）不创建任务：与主窗 RPC `OpenTaskView` 共用 `open_task_view`——要求 Agent 空间窗口已存在，先暂存请求（`PENDING_TASK_VIEW`，15s 保鲜；`get_pending_task_view` 取走即清、`clear_pending` 只清同 `request_id`）再 show/focus 发事件，只有收到同 id 的 `task-view-result` 且 `opened=true` 才确认；15s 无回执即失败。`task` 的 get/output action 运行中读与 Agent 空间同源的有界 transcript，不伪造完成。入口 `execute_task`（`task_tools.rs`），按 action 分发到 `execute_task_action`。
>
> `process_manager/records.rs`（2026-12-10）：`preflight`（agent 白名单 → 执行器 → `validate_cwd`）、`accepted_record`（受理 running 档案）、`dispatch_failure_record` / `record_dispatch_failure`（派发前失败落盘 + 广播 task-session，不发 TaskStatusEvent）、`failure_stage`（终态 → runtime / timeout / cancelled）。`session_store::RecordOutcome` 是终态写入的唯一形状（`from_result` 取 summary / errors / diagnostic）。

### orchestrator/agent_registry.rs + detection/ — 本机 CLI 唯一真相

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `AgentEntry` / `AGENT_WHITELIST` | 4 项：opencode(`opencode`)/claude(`claude`)/deepseek(`dsh`)/command_code(`cmd`)；`transport` 是路由唯一真相（`Acp { args }` / `ClaudeCli`）；`shadows_system_command` 标记与 Windows 系统命令撞名的条目 | `validate_agent`、`list_agents`、`DelegationClient::launch` | 检测/定位 |
| `AgentTransport::kind()` | `acp` / `claude_cli`（`AgentDescriptor.kind`） | `list_agents` | — |
| `detection::resolved_executable(entry)` | `--version` 实际成功才返回可用；3s 有界超时、hidden、杀进程树；撞名条目另校验输出（`VersionCheck::RejectWindowsShell`：须含版本号、不得是 `Microsoft Windows` 横幅） | `ProcessManager::spawn`、`list_agents`、`open_native` | locator/cache |
| `detection::ensure_availability` / `spawn_prewarm` | 启动预热（全部条目并发，最坏≈单次 3s）+ 30s TTL 快照；文件或已存在的 shim target 消失立即失效 | lib.rs setup / list/spawn | 全局快照 |
| `detection::npm_shim_targets` | 静态猜测 `.cmd/.bat` 中 `%dp0%` / `%~dp0` 指向的 target；**只**用于 YELI 自有依赖排除与（确实存在的文件）缓存失效，不参与可用性判定——自定义批处理（`dsh.CMD` 的 `set "ROOT=%~dp0.."`）猜出的目录/占位不再一票否决（2026-12-09） | `probe_cli_path_checked` | `CliAvailability.targets` |
| `locator::find_cli` / `find_cli_avoiding_system` | Windows `.exe` → 全局包 bin `.exe` → `.cmd/.bat`；不命中无扩展 POSIX shim；撞名版 npm 全局目录/用户路径优先并跳过 `%SystemRoot%` | detection | PATH/npm 根 |
| `SelfExclusions` | 排除 YELI 开发仓任意层 `node_modules`（含 dev `.bin`）与 SDK 包内置平台二进制；`with_system_roots` 加挂系统目录排除；canonical/symlink target 同样排除 | locator 候选/包 bin | 用户其它项目/全局安装不受影响 |

### orchestrator/delegation_client.rs + claude_cli.rs + cli_spawn.rs — Rust 原生委托客户端

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `DelegationClient { Acp, Claude }` | 统一抽象：`launch(entry, exe, cwd, policy, asker, cancel)` 按 transport 路由；`send_prompt` 产出 `DelegationEvent::{Update, Session}`（ACP 握手后先上报 session_id）；`shutdown` / `died_unexpectedly` | `ProcessManager::spawn` / monitor | `AcpClient`、`ClaudeCliClient` |
| `ClaudeCliClient::{Interactive, Background}` | AskUser/RejectAll → `ClaudeStreamSession`（`-p` stream-json，`control_request(can_use_tool)` → `decide_permission`，未知子类型回 error，取消发 interrupt）；AutoApprove → `ClaudeBackgroundSession`（`--help` 能力检查、agents 快照、`--bg`、唯一新会话关联、logs 增量、精确 `stop`） | `DelegationClient` | `AcpTransport`（复用 NDJSON 行传输）/ `cli_spawn::run_cli` |
| `ClaudeOps`（trait） | 后台模式的 CLI 调用面；生产 = 本机 claude，测试 = 内存假 CLI | `ClaudeBackgroundSession` | `run_cli` |
| `background::rules::strip_ansi` | `claude logs` 输出清洗：CSI / OSC 等控制串 / ESC 转义 / C0·C1 控制符剥离，`\r\n`·`\r` → `\n`；截断的半个序列丢弃，畸形 CSI 不吞正文，未终结控制串不跨行 | `read_logs` | `last_logs` / `emit.text` / failed 错误文本 |
| `cli_spawn::command` / `run_cli` / `kill_tree` | `.cmd/.bat` 交 std 批处理安全转义（CR/LF 折空格）、CREATE_NO_WINDOW、kill_on_drop；有界执行（超时/取消杀进程树、输出头/尾截断）；`taskkill /T /F` | AcpClient spawn、Claude 两种模式 | OS 进程 |

### orchestrator/briefing.rs — 委托 prompt 单一拼装点

| 函数/常量 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `build_delegation_prompt(briefing)` | 按 `read_only` 分两档。写改：目标、工作目录、完整执行边界（含并行任务提醒）、禁路径列表、「任务说明与验收要求」与完成门。只读：目标、工作目录、身份/不代承诺/引文不授权/不改文件，「补充要求」与只读汇报句；省略并行提醒与禁路径列表（权限层仍拦截）。两档都在 `context_excerpt` 与 objective 相同时不重复 | `ProcessManager::spawn` | DelegationClient prompt |
| `COMPLETION_GATE_PROMPT` | 写改档结尾：要求最终汇报：实际完成/产物/验证结果/未验证与阻碍；未执行检查不得写成通过 | briefing builder | 外部 CLI |
| `READ_ONLY_COMPLETION_PROMPT` | 只读档结尾：只读完成后直接给出简洁结果与核实依据，禁止修改任何文件，不要以空文本结束 | briefing builder | 外部 CLI |

### Claude 两种模式（Rust 原生，详见 wiki/07）

- **auto**（AutoApprove）：`ClaudeBackgroundSession` 执行 `claude --bg --name YELI-<UUID> --settings <deny> -- <prompt>`；`claude agents` 定位本次唯一新会话、`claude logs` 增量观察（经 `strip_ansi` 清洗为纯文本）；上报真实 `background_id`，`open_native` 给出 `claude attach <id>`。权限/workspace trust 由用户原生界面处理，不代答、不 skip、不降级 `-p`。**待真机验证。**
- **ask**：`ClaudeStreamSession` 执行 `-p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool=stdio`；权限走 `control_request(can_use_tool)` 双向裁决；**运行中没有同会话 attach**。任务结束后才在新终端 `claude --resume` 续历史。
- ACP 三件运行中不伪造 resume/attach；结束后 opencode `--session` 新终端续历史，dsh / cmd 无已验证续接入口（`kind=none`）。

### orchestrator/process_manager.rs — 进程与任务生命周期

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `AgentDescriptor` / `list_agents()` | 本机 CLI 描述（sync）：`available` = `--version` 成功；`kind` = `acp` / `claude_cli`；`default_args` = transport 启动参数；`command` = 绝对路径；失败 `install_hint` = 实际原因 | `orchestrator_list_agents` / 模型注入 | `agent_registry::detection` 快照 |
| `ProcessManager`（`new`） | 全部委托任务的持有者（managed state）；不再依赖 AdapterRegistry | lib.rs setup | `spawn`/`cancel`/… |
| `spawn(app, adapter_name, briefing)` | 捕获宿主来源 → 校验 cwd/禁路径 → `resolved_executable` 复核 CLI 存在 → 登记 ManagedTask/档案 → 发布 started → 后台 launch/monitor；prompt 由 `briefing.rs` 拼装；MCP 不下放 | `task`（create）、`orchestrator_spawn` | `DelegationClient::launch`、`publish_task_status` |
| `new_rejecting_tools_for_test()` / `real_opencode_pm_execution_cancel_reject_all` | cfg(test) 私有入口固定指定 OpenCode exe + RejectAll；临时空目录/禁工具文本prompt，真实执行事件后cancel，校验唯一终态/重复collect/monitor/cleanup/Child退出；ignored需明确授权 | 手动测试命令 | 正常 spawn 链路，不改白名单/IPC/provider |
| `cancel(task_id)` / `commit_terminal` | cancel 在 status 锁内写 cancelling 并唤醒；进程关闭后 commit_terminal 同锁提交一致的结果/终态；不改 IPC | `orchestrator_cancel` / monitor / launch failure | `AcpCancellation`、结果槽、现有终态事件 |
| `collect_result(task_id, wait_timeout_secs)` | 等待完成并返回 `DelegationResult`（阻塞至 finished 或超时） | `orchestrator_collect_result` | monitor task 写入的结果槽 |
| `list_active()` | 活动任务快照 | `orchestrator_list_active` | 内部任务表 |
| `cleanup_finished()` | 仅回收终态、结果就绪、monitor 已结束的记录；cancelling 仍保留且在活动列表 | `orchestrator_cleanup_finished` | 内部任务表 |
| `shutdown()` | 先唤醒所有任务（含握手），关闭 client 后 join monitor；取消/关闭生命周期正在改为“先清理、后 result、有界优雅等待”，具体时长待验证 | `ordered_shutdown` | `DelegationClient::shutdown`、取消信号 |
| `session_record(task_id)` / `open_native(task_id)` | 内存档案含原生 session/background_id；原生界面动作只由 `open_native` 白名单推导 | 记录/观察命令、`task`（view） | `SessionRecorder`、`open_native::build_hint` |
| monitor sink（`monitor_sdk_task`） | CLI 事件 → summary/进度 → `task-progress`；文本/工具入参出参 → `task-transcript` + 有界 transcript；原生会话 → `task-session` | launch 后 monitor | events / `SessionRecorder` |
| spawn 循环崩溃看护（2026-11-02 看护三件套） | `monitor_sdk_task` 返回 `Crashed`（非用户取消 && `died_unexpectedly`）⇒ 退避后换新进程重启：`MAX_CRASH_RESTARTS=2`，退避 5s→15s（`crash_restart_backoff`），每次重启 `emit_log` 落盘；额度用尽按任务失败收尾；用户取消不重启；Claude 不自动重跑，避免重复派发原生后台任务 | spawn 循环 | `DelegationClient::died_unexpectedly`、`frame::child_died_unexpectedly` |

### orchestrator/process_manager/facts.rs — 线程内任务事实

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ThreadTaskFact` / `TaskFactState` | 仅任务标识、代理名、限长目标、状态、启动时间；不带 summary/errors/日志/Diff | ManagedTask | `world_state::delegation_context` |
| `ProcessManager::thread_task_facts(session_id, thread_id)` | 精确匹配 session + 原始线程，未绑定不补猜；try_lock 读取，忙则跳过，不等执行结束；终态须有 result，按启动时间倒序、同时间按 task_id 稳定排序 | `build_world_core` | PM 内存表及结果状态 |

```mermaid
flowchart LR
    Spawn["spawn 捕获线程 / 截断目标80字符"] --> Managed[ManagedTask]
    Managed --> Facts["thread_task_facts：精确过滤 / 非阻塞"]
    Facts --> World["delegation_context → world：3条活动 / 2条终态"]
```

修改记录（2026-11-12）：新增只读任务事实投影，沿用现有 PM 状态而非读取全局 TodoStore 的输出；不派发消息、不写长期记忆、不创建外部请求。快照只覆盖当前进程仍持有的任务，清理/重启后不重建；“最近”按启动时间，不承诺最近完成顺序。测试覆盖线程隔离、终态映射/未就绪跳过、锁竞争、排序与清理。PM 测试辅助移到 `process_manager/tests.rs`，生产文件尺寸棘轮同步下调。

### orchestrator/transcript.rs — CLI 事件到实时记录

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `transcript_event(task_id, session_id, seq, update)` | 文本增量、工具 id/标题/入参/出参（有界截断）→ `TaskTranscriptEvent` | monitor sink | `EVENT_TASK_TRANSCRIPT` / recorder |

### orchestrator/session_store.rs — 委托档案与有界 transcript

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `SessionStore` | `record.json` 原子写、`list/get/read_transcript`；task_id 文件名片段白名单防穿越 | commands / `task`（get/output/view） | `%APPDATA%/com.fg.yeli/delegations` |
| `SessionRecorder` | 受理即写 running；原生绑定写 `native_session_id`/`native_background_id`；终态写 status/summary；`transcript.jsonl` 有界追加（4MB 上限） | PM spawn/monitor | record/transcript |
| `read_transcript(task_id, max_bytes)` | 只读尾部有界字节（默认 256KB、上限 1MB）；与 Agent 空间实时记录同源 | `task`（get/output）、命令 | 模型/前端 |

### orchestrator/open_native.rs — 原生界面/续接动作

| 分支 | 行为 |
|------|------|
| claude + `background_id` | 运行中返回终端 `claude attach <background_id>`；权限/信任由 Claude 原生界面处理，离开界面不等于停止任务 |
| 运行中其它 agent | **不伪造 attach/resume**；返回 `kind=none`，提示查看实时记录，不另起进程冒充 |
| 任务已结束 | 新终端续历史：opencode `--session`、claude `--resume`、codex/trae `resume`、qoder/pi `--session-id`、workbuddy `-r`；提示“不是接管旧进程” |
| 无 id / 非法 id / 无 CLI | `kind=none`，错误/说明可读；URL 只允许回环；program/args 只由本模块白名单拼装 |

### orchestrator/task_origin.rs — 宿主任务来源

`run_turn` 在采样 future 上绑定 `(session_id, thread_id)` 的 Tokio task-local；普通聊天、IM、GoalStep 沿实际 Session 身份传递。`current_thread_id(session_id)` 只返回匹配会话的来源，嵌套作用域/并发 future 隔离，独立 spawn 不自动继承。PM 在入口捕获一次，跨阻塞后台、启动失败、空跑/崩溃重试都使用同一快照；不从模型参数、TaskBriefing 或“剩下哪个订阅者”推断。`task_origin` 测试覆盖交错、嵌套、取消及独立任务不继承。

修改记录（2026-11-12）：四条任务状态出口统一 await Rust 私有 `publish_task_status`，回填不再依赖 Session 事件监听；公开展示事件不能触发内部回填或自动汇报。新增启动失败/取消事件实测及来源接线测试，原 PM 测试机械迁至 `process_manager/tests.rs`。未新增权限、工具、任务持久化协议或真实外部请求。

### orchestrator/delegation_report.rs — 委托终态汇报构造（2026-11-02 自 process_manager.rs 迁入）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `redact_diagnostic(msg)` | 诊断脱敏（`redact_log_message`）+ 4096 字节 UTF-8 安全截断 | `monitor_sdk_task` / `map_*_stop_reason` | 日志脱敏正则 |
| `truncate_summary(s)` | 汇报摘要：**先脱敏再截断**（2026-11-02 债修复：此前只截断不脱敏；800 字符上限，`redact_log_message` 的 key=value / sk- / Bearer 形态命中，git hash / URL 零误伤——A/B 见测试） | `map_stop_reason` / `map_failure_stop_reason` | 日志脱敏正则 |
| `map_stop_reason(reason, agent_output)` / `map_failure_stop_reason(...)` | stopReason（ACP / Claude CLI 共用 `PromptResponse` 形状）→ `DelegationResult` 映射（summary 走 `truncate_summary`） | `monitor_sdk_task` | `worker::DelegationResult` |

### orchestrator/acp/client.rs — ACP v1 客户端（历史/测试路径）

> **2026-12-09 起 `AcpClient` 重新成为生产路径**（opencode / dsh / cmd 经 `DelegationClient::Acp`）；下文 RejectAll 与取消秒数是 2026-09 的历史测试证据，不是本次重构的真机验收。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `AcpClient` | ACP v1 客户端（持 transport + 协议状态） | `ProcessManager::spawn` | `frame::AcpTransport` |
| `launch` / `launch_cancellable` / `handshake` | spawn → initialize → session/new；握手120s超时；取消可唤醒两阶段并显式关闭进程树；重试前拒绝已取消信号 | `ProcessManager::spawn` | `AcpTransport::new`、`AcpCancellation` |
| `send_prompt` / `request_raw` / `request_raw_inner` | 保留同一请求 future，取消后并行发 session/cancel 与接收响应，共享1s宽限；取消后的 fs 请求拒绝；最终由 monitor 关闭进程 | monitor | event_sink、permissions、frame |
| `AcpCancellation::{cancel,is_cancelled,cancelled}` | AtomicBool+Notify；先登记 waiter 再检查状态，跨 runtime 无丢失唤醒 | cancel / shutdown / client | tokio Notify |
| `shutdown()` | 优雅关闭：kill 子进程 + 关管道，让阻塞的 `read_message` 读 EOF 退出 | `ProcessManager::shutdown`/`cancel` | `AcpTransport::kill_and_close` |

### orchestrator/acp/mcp_bridge.rs — 委托 MCP 透传桥（**已于 2026-11-02 整文件拆除，账本 §7.292**）

**零下放裁定**：委派出去的子 agent 一律零 MCP，本机 MCP 服务器只服务夜璃宿主自己。透传桥（三元分区 `bridge_mcp_configs` / Confirm 级确认门 `confirm_forward` / 生产入口 `resolve_bridged_mcp_servers` / args 凭据校验 `validate_mcp_args`，§7.239→§7.291 三批建成并接线）依裁定整批拆除，债 C（args 凭据）与债 D（确认门接线）**以拆除方案销账**。拆除后协议纪律：桥 init（`sdk_client.rs::build_init_message`）与 ACP `session/new`（`client.rs::new_session`）的 `mcpServers` **恒为空集 `[]`**（协议必填字段保留形状，注释写明「刻意空集，不下降到子 agent」），runner 侧转换层 `mcp_servers.mjs` 及四个 runner 的注入点同步拆除。零下放锚：`scripts/mcp-delegation-wiring.test.mjs`（Rust 侧）+ `scripts/delegation-runner-mcp.test.mjs`（runner 侧，两份副本）。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| （已拆除） | 原表所列 `forward_error`/`env_to_vec`/`bridge_mcp_configs`/`whitelist_forward_warnings`/`confirm_forward`/`resolve_bridged_mcp_servers` 随文件删除；本机侧校验（`validate_mcp_command`/`validate_mcp_name`/工具白名单）在 `mcp_policy.rs` 不受影响 | — | — |

### orchestrator/acp/permission_asker.rs — 委托权限弹窗询问器（2026-11-02 自 process_manager.rs 迁入）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ConfirmPopupPermissionAsker` | ACP 权限请求的用户裁决实现（`PermissionAsker` trait）：`ToolConfirmationWaiters` 注册 → emit `tool://confirm-required` → 30s 超时 fail-closed，`session_grantable:false`（子代理权限请求无「会话始终允许」语义）；函数体自 process_manager.rs 逐字迁入（迁出腾出棘轮行数给 MCP 透传接线） | `ProcessManager::spawn` 注入 `DelegationClient::launch` | 既有确认弹窗链路 |

### orchestrator/acp/frame.rs — 行协议传输

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `AcpTransport`（`new`） | 由已 spawn 的子进程构造行协议传输（一行一个 JSON 消息），并启动 stderr 排空任务（防子进程 stderr 缓冲写满死锁） | `AcpClient::launch` / `ClaudeStreamSession::launch` | tokio Child 管道 |
| `from_duplex(duplex)` | 由内存双工流构造（测试用，无子进程） | 单元测试 | 同上 |
| `read_message()` | 持久 Lines::next_line 保留半帧；shutdown token 直接唤醒；空行/非 JSON 行跳过 | request_raw_inner | stdout |
| `write_message(msg)` | 序列化 + 换行 + flush；shutdown token 唤醒写阻塞（关闭后不复用半写管道） | client | stdin |
| `kill_and_close()` | 先唤醒读写；Windows taskkill /T /F 最多1s，失败日志化并 kill 根进程；关闭管道及 stderr | shutdown | OS 进程 API |
| `child_died_unexpectedly()` | 看护判定（2026-11-02 看护三件套）：`closed` 已取消（主动杀）→ 恒 false；否则 `try_wait` 检出子进程已死 → true（崩溃）。崩溃检测必须在 shutdown/kill 之前调用——kill 置位后不可区分 | `AcpClient::died_unexpectedly` / `ClaudeCliClient::died_unexpectedly`（→ `monitor_sdk_task` 崩溃检测） | OS 进程 API |

### 修改记录（ACP，历史）

> 以下 ACP 记录仅保留回归/安全背景；生产委托已转本机 CLI，这些条目不作为本轮验收依据。

| 日期 | 修改 |
|------|------|
| 2026-11-02 | **opencode runner 版本断层修复：弃 @opencode-ai/sdk、直连 CLI 2.2.5 wire（账本 §7.294，清 §7.292 在册②）**。确诊（真机抓包 + sst/opencode v2.2.5 源码）：SDK 1.19.x（npm latest 1.19.5，无 2.x）与 CLI 2.2.5 三层断层——① 握手 banner：CLI 输出 `server listening on <url>`（server-process.ts:208），SDK 等 `opencode server listening` 前缀 ⇒ `createRunner` 永远超时；② 路由：CLI 真实 API 在 `/api/*` 下（无前缀路径返回前端 SPA 的 HTML 假 200），SDK v2 生成路由无 `/api` 前缀；③ 鉴权：CLI serve 强制 Basic auth（auth.ts `authorized()` 校验固定用户名 `opencode`），密码来自 `OPENCODE_PASSWORD` 环境变量（注入后 banner 不回显密码行）。请求形状亦不同：session 创建 permissions 规则是 `{action, resource, effect}`（schema/permission.ts Rule，last-match-wins），prompt 路由是 `POST /api/session/:id/prompt`（返回 user message `delivery:"steer"`，回复须等事件），取消是 `/interrupt`（abort 路由不存在），事件流 `/api/event` SSE、负载在 `data` 字段、终态是 `session.execution.succeeded|failed|interrupted`。方案取舍：(a) pin SDK 匹配版本不存在（latest 1.19.5 仍等旧 banner）；(b) 升 SDK 2.x 不存在（npm 无此版本）；(c) 弃 SDK 直连 wire——唯一可行，零 npm 依赖（cross-spawn/taskkill 树杀内置化）。runner 重写：`OPENCODE_PASSWORD` 注入随机密码 + Basic 鉴权 + banner 正则兼容两代前缀 + Windows 经 `cmd /c` 启动（.cmd 壳直接 spawn 会 ENOENT）+ `taskkill /T /F` 树杀。冒烟（真机 CLI 2.2.5）：握手/鉴权/会话创建/SSE 订阅/prompt 入队/执行生命周期事件/终态捕获/错误透传全部打通；**卡点：本机 opencode 凭据不可用**（默认免费模型 429 free-limit + deepseek key 401），assistant 成功回复与流式 delta（message.delta/message.part.delta 形状系二进制字符串佐证）未端到端验证。锚 `scripts/opencode-wire.test.mjs` 5 条（弃 SDK/banner+鉴权/路由/形状+终态/两份副本一致），变异自证 M1 回引 SDK⇒红 / M2 路由回退 message⇒红。生产副本已同步。 |
| 2026-11-02 | **MCP 零下放裁定落地：透传链路整批拆除（账本 §7.292，销掉 §7.239 债 C/D——以拆除方案销账）**。裁定：委派出去的子 agent 一律零 MCP，本机 MCP 服务器只服务夜璃宿主自己（依 deepseek harness 源码核查结论：自研 loop 项目把外部工具吸收在宿主、子 agent 零下放，claude-code/codex/ACP 三条 subagent provider 均不透传 MCP——harness 面对 SDK 形状差异选择回避而非逐 SDK 适配）。拆除清单：① `mcp_bridge.rs` 整文件删除（三元分区/确认门/生产入口全在其中），`mod.rs` 引用同步摘除；② `process_manager.rs::spawn` 的 `resolve_bridged_mcp_servers` 调用点拆除，`SdkClient::launch` 删 `mcp_servers` 参数；③ 桥 init（`sdk_client.rs::build_init_message`）与 ACP `session/new`（`client.rs::new_session`）的 `mcpServers` **恒为空集 `[]`**（协议必填位置显式传空集+注释「刻意空集，不下降到子 agent」；`handshake`/`launch`/`launch_cancellable` 参数链同步删除）；④ `mcp_policy.rs` 删透传专用的 `validate_mcp_args`（债 C 销账；本机侧 `validate_mcp_command`/`validate_mcp_name`/工具白名单不受影响）；⑤ runner 侧 `mcp_servers.mjs` 转换层删除，四个 runner（claude/opencode/codex/deepseek）注入点/ fail-closed 块摘除，两份副本（`scripts/delegation-sdk/runners/` 与 `src-tauri/resources/delegation-runtime/runners/`）同步。测试：两份锚翻转为零下放锚（`mcp-delegation-wiring.test.mjs` 4 条 Rust 侧 + `delegation-runner-mcp.test.mjs` 2 条 runner 侧，含变异自证 M1 runner 复活注入⇒红 / M2 init 空集被破坏⇒红）+ Rust 侧 `init_message_mcp_servers_always_empty_zero_delegation`；定向门禁：JS 锚 8/8、cargo check EXIT=0、`cargo test --lib mcp` 66/66（含本机 `runtime::mcp_connection` 全套）、sdk_client 3/3、acp 49/49、mcp_policy 12/12、probe 四 agent available。**能力边界：委派 agent 现在拿不到任何 MCP 工具**；已知残留：外部 SDK 自读用户全局配置（claude settingSources / codex ~/.codex/config.toml / opencode 全局 opencode.json / dsh $DSH_HOME cordis 配置）不属于夜璃的注入面，见账本 §7.292「在册」。`ConfirmPopupPermissionAsker`（permission_asker.rs 迁移件）保留不回退。 |
| 2026-11-02 | **runner 侧消费桥透传的 MCP 服务器（清 §7.290「没做没验」①：透传只到桥、放行了也不会被用）**。新建 `scripts/delegation-sdk/runners/mcp_servers.mjs` 纯转换层：`bridgedMcpServers(init)` 归一读取桥 init 的 `mcpServers`（缺省/`null`/`[]` 三态一致归空集；非数组、条目缺 `name`/`command`、env 条目缺 `name` 均显式抛错——拒绝猜测语义与无名透传），再按各 SDK 原生形状输出：`claudeMcpServers` → `Record<name,{type:'stdio',command,args,env:Record}>`（空集 `{}`，SDK 对空对象不挂 `--mcp-config`）；`opencodeMcpConfig` → `Record<name,{type:'local',command:[命令,...参数],environment}>`（空集 `null`）；`codexMcpConfig` → `{mcp_servers:Record<name,{command,args,env}>}`（空集 `null`）。四 runner 接线：claude.mjs:27/38 注入 `options.mcpServers`；opencode.mjs:27/29 注入 `configContent.mcp`（经 `OPENCODE_CONFIG_CONTENT` 进 opencode 进程）；codex.mjs:21-22 注入 `new Codex({config})`；deepseek.mjs:21-28 **fail-closed**——dsh-sdk-client 选项面无任何 MCP 声明位（types.d.ts 全量核对零命中），透传非空集即抛错拒绝委托（模仿 bridge.mjs deepseek+askUser 先例），绝不静默丢弃。安全边界：注入只搬 `name/command/args/env` 结构，不回读不拼接凭据（凭据旗标已被上游 `validate_mcp_args` 拦下）。测试 `scripts/delegation-runner-mcp.test.mjs` 9 条：三转换器两服务器 fixture 逐字段断言（与 Rust init 形状锚同款 fixture）+ 空集/缺省/`{}` 三态一致 + 坏形状 4 种抛错 + deepseek `assert.rejects` + 四 runner 接线锚（stripComments + exactlyOnce 钉实参）。冒烟：codex 真机 EXIT=0（`codex mcp list` 显示注入的 smoke_test 服务器、env 脱敏 `AAA=*****`）；opencode 经 `--standalone debug config` 证实配置进入 canonical 层（**发现：opencode 2.2.5 会把 `mcp.<name>` 自动迁移为 `mcp.servers.<name>`**，故维持 SDK 1.19.4 类型宣称的 `mcp.<name>` 形状=两代 CLI 交集）；claude/opencode MCP 子进程拉起未端到端实测（见账本 §7.291「没做没验」）。生产副本 `src-tauri/resources/delegation-runtime/runners/` 已同步（5 文件）。 |
| 2026-11-02 | **MCP 确认门接上生产链路（清掉在册债 D，紧接同日四件安全批）**。上一批确认门已建但 `resolve_bridged_mcp_servers` 零生产调用点——门建在没车经过的路上。本批接线：① `sdk_client.rs::launch` 签名加 `mcp_servers: Vec<McpServerConfig>`，新增 `build_init_message` 纯函数把 `mcpServers` 写进桥 init（与 ACP `session/new` 同款 `McpServerConfig` 形状，空集 `[]` 非 null；bridge.mjs init 整体透传给 runner，无需改桥）；② `process_manager.rs::spawn` 的 spawn_blocking 闭包内、空跑重试循环前调 `resolve_bridged_mcp_servers(&t_app)` 一次（弹窗走后台 monitor 路径，IPC 不挂起；重试/崩溃重启沿用同一结果不重复弹窗），launch 实参带上 `mcp_servers.clone()`；③ `ConfirmPopupPermissionAsker` 自 process_manager.rs 逐字迁入新文件 `acp/permission_asker.rs`（腾棘轮：1617 → 1543）。测试：mcp_bridge 替身夹具三主路径（门住/拒绝/超时，`TestStoreGuard` 串行 + paused 时钟 35s 外层守卫）+ init 形状锚 2 条 + 接线锚 `scripts/mcp-delegation-wiring.test.mjs` 4 条（stripComments 后 exactlyOnce 钉实参）。变异：M1 短路确认门（pending 直接 extend）⇒ 三主路径红；M2 launch 实参换 `Vec::new()` ⇒ 接线锚红。**未做**：四个 runner（claude/opencode/codex/deepseek）目前均不消费 init 的 `mcpServers`——透传只到桥，runner 侧按各 SDK 原生 MCP 形状接线属下一刀；真实 ACP 握手子进程端到端未测（替身夹具与真实握手差距：不验 runner 实际收到/解析，不验子进程生命周期里弹窗时序）。 |
| 2026-11-02 | **委托链四件安全修复（账本在册债 C/D/E + 取消协议）**。① `mcp_bridge` args 级凭据校验（债 C）：`forward_error` 接 `mcp_policy::validate_mcp_args`（凭据旗标黑名单精确比对 + 控制字符；刻意不查 `..`/位置参数，A 面 8 组正常 args 零误伤、B 面 11 组凭据形态全拦）；② Confirm 级不再自动透传（债 E）：`bridge_mcp_configs` 三元分区 + `confirm_forward` 用户确认门（30s fail-closed，`session_grantable:false`），`resolve_bridged_mcp_servers` 改 async——**仍零生产调用点**（债 D 接线目标，确认门先于接线落地）；③ 看护三件套：`frame::child_died_unexpectedly` 区分主动杀/崩溃（`closed` CancellationToken 即 intentional_kill 语义）+ spawn 循环崩溃退避重启（上限 2 次、5s→15s，防 Jan 式重启风暴）；④ `truncate_summary` 补脱敏（先 `redact_log_message` 再截断，与 `redact_diagnostic` 同序；红相回放：旧实现下 sk-/api_key=/Bearer 测试 2 红）。summary/映射函数迁入新文件 `delegation_report.rs`。 |
| 2026-10-22 | **白名单无法透传给外部 agent——把限制显式化而不是假装覆盖（批 228）**。`McpServerConfig`（ACP wire）没有 `tools` 字段，`bridge_mcp_configs` 只能整台 server 透传；夜璃侧刚把 `tools` 升为执行侧授权边界，若桥接静默照旧，用户会误以为名单对委托任务也生效。新增纯函数 `whitelist_forward_warnings(configs)`：对「`enabled && !Forbidden && tools.is_some()`」的 server 逐条产出提示，`resolve_bridged_mcp_servers` 经 `emit_log(warning,"ACP",…)` 落日志。测试 `whitelist_forward_warnings_cover_forwarded_servers_only` 覆盖：带名单的启用 server 命中；停用 / Forbidden / 未配置名单三类不误报。**未做**：协议侧扩展 `tools` 字段（需 ACP 适配器支持，属 wire 契约变更）。 |
| 2026-09-30 | **委托链路 MCP 配置透传（关闭 `process_manager.rs` 里的 `DEVIATION(2026-07-31): mcp_servers v1 传 None`）**。此前 spawn 恒传 `None` ⇒ 外部 ACP agent 拿不到 yeli 已配置的 MCP 服务器（设计文档要求「透传」）。新增 `orchestrator/acp/mcp_bridge.rs`：`resolve_bridged_mcp_servers(&app)` 从 managed `ConfigManager` 读**未掩码**配置（`ConfigManager::get_mcp_configs` 本身不掩码——掩码只施加在 rpc.rs 的 IPC 边界的配置读取 handler 与 `format_mcp_list` 展示层）→ `bridge_mcp_configs` 转成协议侧 `McpServerConfig`（`Option<HashMap>` → **按 key 排序**的 `Vec<EnvVariable>`，`None` → 空 Vec）→ `ProcessManager::spawn` 传给 `AcpClient::launch_cancellable`。**安全限制条件**：① 只透传 `enabled=true`；② 不透传 `DangerLevel::Forbidden`（外部 agent 带自己的工具集、不认 yeli 危险级门，交给它=绕开该门）；③ 透传前重跑 `validate_mcp_command`（存量配置可能早于该校验，转发点是最后关口）。⚠️ **该门必要不充分**：`validate_mcp_command` 只校验 `command` 字符串、**不校验 `args`** —— `npx -y <任意远程包>` 与 `--api-key=<明文>` 均可穿过（已复现），args 级策略属另一批。跳过项经 `emit_log(warning,"ACP",…)` 留痕，不静默丢。**配置来源选「启动那一刻的 ConfigManager」而非 TaskBriefing 快照** ⇒ **不动 wire 契约**（yeli-protocol / ts-rs 镜像 / 前端调用方零改动）。测试 5 条（仅 enabled 入集 / env 转换含 None→空与排序 / 空集仍序列化为 `[]` 非 `null` / Forbidden 拦截且 Confirm·Safe 放行 / 解释器命令拦截）。⚠️ 残余风险（诚实边界）：明文 env 凭据经 `session/new` 交给用户自己安装的第三方 agent 子进程——这正是 ACP 协议 `mcpServers` 的设计用途，且凭据本就明文存于 yeli 配置、用户显式配置；但被委托的 agent 若被投毒即可读取该凭据，本改动**不拦**这一层。 |
| 2026-09-18 | **ACP 权限请求跟随全局写确认开关（行为变更，用户决策）**。此前 `ApprovalMode` 生产恒为 `AutoApprove` —— **适配器问什么权限都批准**（`acp/permissions.rs` 的 `approve_permission` 只做"捡第一个 allow_*"），那一层形同虚设。现改为**跟随 `tools.confirmWrites`**（不新增配置键）：`false`（auto，默认）→ `AutoApprove`（与历史一致，不弹窗）；`true` → 新增的 `ApprovalMode::AskUser`（弹窗问用户）；ConfigManager 降级 → `resolve_confirm_writes` 已归一为 true（fail-closed）⇒ 同样弹窗。 **接线**：`AcpClient` 不持有 `AppHandle`（纯协议层），故新增 `PermissionAsker` 契约（`#[async_trait]`，`ask(tool_call_id,title)->bool`）+ `resolve_permission()` 统一裁决入口（client 唯一调用点）：非 AskUser 走原同步策略；AskUser 且有 asker → 问用户并**按结果选已存在的 optionId**（批准→第一个 `allow_*`／拒绝→第一个 `reject_*`）；**AskUser 但无 asker → `Cancelled`（fail-closed，绝不退回 auto-approve）**。生产实现 `process_manager::ConfirmPopupPermissionAsker` 复用既有确认链路（`ToolConfirmationWaiters` 注册 → emit `tool://confirm-required` → 30s 超时 fail-closed），并置 `session_grantable:false`（子代理权限请求无"会话始终允许"语义，避免死授权）。新纯函数 `resolve_acp_approval_mode(confirm_writes)` 承载映射以便单测。前端**零改动**（复用同一事件与弹窗）。 ⚠️ **覆盖范围（诚实边界）**：只覆盖**适配器主动发起权限请求**的操作 ✗ —— 实测 opencode 写工作区外文件时**未发起任何权限请求**（自己直接写盘），故该情形本改动**拦不住**（仍只能事后观测 `MUTOBS` / 判 `boundary_violations`）。测试：`permissions.rs` 4 条（AskUser 同步路径 fail-closed / 无 asker 取消 / asker 决定映射 allow·reject / AutoApprove 不受注入 asker 影响）+ `process_manager` 1 条（模式跟随 confirmWrites）。 |
| 2026-09-18 | **Phase 2(a)：子代理 mutation 尝试观测（纯观测，零功能行为）**。新增 `orchestrator/subagent_attempts.rs`：`AttemptKind`(Edit/Delete/Move) · `MutationAttempt` · `map_attempt_kind`(其余 8 条 ToolKind → None) · `AttemptLog`（`(toolCallId,path)` 去重 + **数据存在性分母** `toolcalls/with_kind/mutation/with_loc/attempts`），6 条单测（含全枚举覆盖守卫）。 接线 7 处：`ManagedTask` 加 `mutation_log` 字段（3 个创建点）· `monitor_acp_task` 加参数 · **`event_sink` 只累加不评测** · `collect_result` 的**既有 `detect_out_of_scope_changes` 站点**取快照并只落 `tracing`（`MUTOBS oos …` 逐条 + `MUTOBS-SUMMARY …` 每委托一行）。 ⚠️ **绝不写 `stored` 任何字段**——它是克隆副本，写了会经下方既有分支把返回给调用方的副本真的翻成 Failure。⚠️ 用 `tracing`（落 `%TEMP%/yeli_logs`、不广播）而非 `emit_log`（后者全局广播 → 大批量改写会 IPC 风暴）。⚠️ `ToolCallUpdate` 无 kind 字段 → 只并入已分类为变异类的 `toolCallId`。判据见 [第二层与第三层细化](../../docs/AgentLoop%20归位%20·%20第二层与第三层细化.md) **附录 C.3**（`with_loc=0` ⇒ 结论是"无数据"而非"无越界"）。验证：全量 **1449 passed / 0 failed / 20 ignored**。 |
| 2026-09-06 | 测试注入 RejectAll：仅 cfg(test) PM 私有构造入口；审批只拒绝、fs 全拒绝、能力声明禁用；新增4项拒绝回归与 ignored 真实PM取消测试，生产默认不变。 |
| 2026-09-06 | 真实 OpenCode 1.18.29 单次PM执行取消通过：thought证据11,399ms，取消→结果309ms/monitor310ms；宽限内真实cancelled响应，唯一终态/重复collect一致，Child退出、cleanup=1/0、空工作区。 |
| 2026-09-06 | 取消闭环：静默握手/执行可唤醒、NDJSON 半帧保留、1s 优雅宽限、cancelling 与真实终态分离、清理等 monitor 结束；smoke 测试同步内部取消参数。 |

### orchestrator/acp/permissions.rs — 权限策略

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ApprovalMode` / `PermissionPolicy` | 生产默认 AutoApprove；仅 cfg(test) RejectAll 测试策略，无配置/IPC入口 | `DelegationClient::launch`（→ `AcpClient` / `ClaudeCliClient`）参数 | `approve_permission`、`check_*_path` |
| `approve_permission(req)` | AutoApprove 保留原逻辑；测试 RejectAll 只按 kind 选 reject_once/reject_always，无拒绝选项（含未知kind/空列表）则 cancelled，不按标签放行 | ACP 全阶段事件循环 | `build_response` |
| `allows_file_access()` / `check_*_path()` | AutoApprove 保留工作区/禁路径门禁；测试 RejectAll 全拒绝，initialize 的 fs 能力同步 false，terminal 维持不声明/未知方法拒绝 | initialize / 文件请求 | 无 |
| `check_read_path(path)` | 读路径收窄：规范化（解析 `..`/`.`）后必须落在工作区根内且不在 forbidden_paths（防全盘可读：`.env`/私钥/应用自身 secrets） | 文件读取请求 | 无 |
| `check_write_path(path)` | 写路径同规则校验 | 文件写入请求 | 无 |

### orchestrator/acp/types.rs — ACP wire 类型（56 项）

| 分组 | 类型 | 作用 |
|------|------|------|
| 消息信封 | `RequestId` / `RawMessage` / `JsonRpcError` | JSON-RPC 消息底座 |
| 构造器 | `build_request` / `build_notification` / `build_response` / `build_error_response` | Client→Agent 请求/通知 与 响应/错误响应的统一构造 |
| 握手 | `InitializeParams` / `ClientCapabilities` / `FileSystemCapabilities` / `Implementation` / `InitializeResponse` / `AgentCapabilities` / `PromptCapabilities` / `McpCapabilities` | initialize 握手能力协商 |
| 会话 | `NewSessionParams` / `NewSessionResponse` / `McpServerConfig` / `EnvVariable` | 会话建立与 MCP 服务器透传 |
| 提示 | `PromptParams` / `CancelParams` / `PromptResponse` / `StopReason` | prompt 发送 / 取消 / 结果与停止原因 |
| 权限 | `RequestPermissionRequest` / `PermissionOption` / `PermissionOptionKind` / `RequestPermissionResponse` / `RequestPermissionOutcome` | 权限请求-裁决协议 |
| 文件 | `ReadTextFileRequest/Response` / `WriteTextFileRequest` | agent 请求宿主读写文件 |
| 会话更新 | `SessionNotification` / `SessionUpdate`（`kind_name()` 供前端 update_kind） | agent → 宿主的通知流 |
| 内容块 | `ContentBlock` / `TextContent` / `ContentChunk` | 消息内容多态 |
| 工具 | `ToolCall` / `ToolCallUpdate` / `ToolKind` / `ToolCallStatus` / `ToolCallContent` / `DiffContent` / `ToolCallLocation` | agent 内部工具调用的可视化镜像 |
| 计划 | `Plan` / `PlanEntry` / `PlanPriority` / `PlanStatus` | agent 计划同步 |
| 其他 | `AvailableCommand(s)` / `CurrentModeUpdate` / `ConfigOptionUpdate` / `SessionInfoUpdate` / `UsageUpdate` / `UsageCost` | 命令/模式/用量等附属更新 |

### orchestrator/isolation.rs — 越界防护

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `detect_out_of_scope_changes(workspace_root, forbidden_paths, file_changes)` | 越界改动检测：文件变更必须落在工作区范围内；返回越界文件列表（空 = 全合法） | `ProcessManager` 结果验证门 | `DelegationResult` 标记 |

### orchestrator/writer_coordinator.rs — 写者协调

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `WriterCoordinator` | 同一 session 同时最多一个写手；30s 无活动自动回收槽位（防崩溃窗口永久锁槽） | managed state | 内部槽位表 |
| `PendingRequest` | 写手在跑时暂存的后续请求载荷 | `set_pending` | `release_writer` 返回给调用方 |
| `try_acquire_writer(state, session_id)` | 尝试占用写手槽位，成功返回 token | rpc.rs | 槽位表 |
| `set_pending(state, session_id, payload)` | 暂存 pending 请求 | rpc.rs | 槽位表 |
| `release_writer(state, session_id)` | 释放槽位并取回 pending（若有） | rpc.rs | 槽位表 |
| `active_writer_count(state)` | 活动写手数（诊断） | rpc.rs | 槽位表 |

---

## plugins — 插件系统

```mermaid
flowchart TD
    M["PluginManager<br/>（加载/卸载/权限/hook 总线）"] --> H["PluginHost<br/>（JSON-RPC 子进程）"]
    M --> RG["ToolRegistry<br/>（单一真相源）"]
    RG --> BP["BuiltinProvider（builtin）"]
    RG --> PP["PluginProvider（plugin，动态）"]
    TL["runtime::agent_loop 分发"] --> RG
    ST["ai_chat::stream 注入"] --> RG
    H --> PR["plugins/protocol.rs<br/>wire 类型"]
```

### plugins/types.rs — 提供者契约

| 类型 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `ToolExecCtx<'a, R>` | 工具执行上下文：消费者→提供者的请求侧数据（身份字段不可变，只携带分发必需信息；deepseek ToolExecutionInput 等同物） | agent_loop 构造 | 各 ToolProvider |
| `ToolProvider<R>`（trait） | 工具提供者接口（`list`/`resolve`/`execute`/`claims`），builtin / plugin / MCP 共用 | ToolRegistry 注册 | 具体实现 |

### plugins/registry.rs — ToolRegistry（工具单一真相源）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ToolRegistry<R>` | 全部工具源的注册表：stream.rs 注入读 `list_tools()`，runtime/agent_loop.rs 分发读 `resolve()` | lib.rs setup（managed） | 全部 provider |
| `register(id, priority, provider)` | 注册提供者；注册时快照工具名与已注册者冲突 → Err（fail-closed）；动态提供者后续冲突按优先级定归属 | lib.rs 装配、插件加载 | provider 表 |
| `unregister(id)` | 注销提供者（插件卸载），返回是否存在 | `PluginManager::unload` | provider 表 |
| `list_tools()` | 全量工具定义（按提供者优先级排序） | stream.rs 注入 | `minimal_tool_definitions` |
| `list_tools_by_provider(provider_id)` | 指定提供者的工具定义 | 插件注入路径 | provider 表 |
| `resolve(tool_name)` | 按工具名解析提供者（按优先级取第一个持有者；快照未命中时实时 `claims()`——插件动态工具集） | agent_loop 分发 | provider 表 |
| `providers_snapshot()` | 已注册提供者清单（调试/管理 UI） | 插件管理 UI | provider 表 |
| `execute(tool_name, args, ctx)` | 分发执行便捷入口（解析 + 调用）；None = 无提供者认领 | agent_loop | `resolve` + provider.execute |
| `RegistrationGuard<R>` | 注册守卫（disposer）：drop 时自动注销提供者——「注册即效果，卸载即回收」 | 宿主生命周期对象 | `unregister` |

### plugins/builtin.rs — 内置提供者

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `execute_builtin_dispatch(app, request, name, args, pre_…)` | 内置工具分发（原 tool_loop::dispatch_tool 的 match 块一字不动迁移）；registry 未装配（单测/降级）时由 dispatch_tool 直调 | `BuiltinProvider`、降级路径 | ai_chat::tools 各实现 |
| `BuiltinProvider<R>`（`new`） | 注册进 ToolRegistry 的 "builtin" 提供者 | lib.rs 装配 | `execute_builtin_dispatch` |

### plugins/host.rs — 插件后端进程宿主

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `PluginHost` | 一个已启动插件后端的句柄 | `PluginManager::load_all` | 子进程 + JSON-RPC |
| `spawn(plugin_id, backend, plugin_dir, log_sink)` | 启动插件后端进程：cwd 默认插件根目录；env = 父进程 env + entry.env + `YELI_PLUGIN_ID`/`YELI_PLUGIN_DIR`（插件自我定位） | `PluginManager` 加载 | OS 进程 API |
| `request(method, params, timeout)` | 发 JSON-RPC 请求并等响应（带超时） | initialize/call_tool/call_hook | stdin/stdout 行协议 |
| `initialize(plugin_dir)` | initialize 握手：返回插件声明的工具与 hook | `PluginManager` 加载 | `InitializeResult` |
| `call_tool(local_name, arguments)` | `tools/call`：本地工具名 + 参数对象 → 文本结果 | PluginProvider execute | `request` |
| `call_hook(event, payload)` | `hooks/call`：事件名 + 负载 → `HookResult` 裁决 | hook 总线 | `request` |
| `shutdown()` | 优雅关停：shutdown 通知 → 宽限 → 强杀（幂等）；不消耗 self，卸载路径持 Arc 可直接调 | `PluginManager::unload` | 进程 API |
| `is_exited()` / `plugin_id()` | 状态查询 | 管理路径 | — |

### plugins/manager.rs — PluginManager（加载/权限/hook 总线）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `PluginManager` | 插件管理器（managed state：`Arc<PluginManager>`） | lib.rs setup | host / registry / permission |
| `plugins_root(app_data)` | 插件安装根目录 `{appData}/plugins` | 各静态方法 | — |
| `scan_installed(app_data)` | 扫描磁盘 manifest；解析失败跳过并记日志 | `load_all`、`list` | `PluginManifest::read_from_dir` |
| `install_from_dir(app_data, source)` | 本地目录安装：校验 manifest → 复制到 `plugins/<id>`；同 id 已存在 → Err（需先卸载） | rpc.rs 安装命令 | manifest 校验 |
| `load_all(app, app_data)` | 启动批量加载（enabled + 全部权限已授予）；单个失败不阻断 | lib.rs setup | `load_allowed`、`PluginHost::spawn`、registry 注册 |
| `unload(app, plugin_id)` | 卸载内存态（关进程 + 注销工具；磁盘保留） | `set_enabled`、卸载命令 | `PluginHost::shutdown`、`RegistrationGuard` |
| `set_enabled(app, app_data, plugin_id, enabled)` | 启停切换；enabled 且权限齐全 → 尝试加载，disabled → 卸载 | rpc.rs | `load_all`/`unload` |
| `approve(app, app_data, plugin_id, perms)` | 审批权限（全量替换授权）；授权后如已启用则尝试加载 | rpc.rs 审批命令 | `permission::write_grant` |
| `uninstall(app, app_data, plugin_id)` | 卸载 + 删目录 + 撤销授权与启用状态 | rpc.rs | `unload`、`revoke_grant` |
| `list(app, app_data)` | 状态快照列表（未加载的已安装插件也列出，loaded=false） | 前端管理 UI | `scan_installed` |
| `validate_hooks(hooks)` | 校验 hook 声明：未知事件 fail-closed | manifest 校验 | 已知 hook 表 |
| `pre_tool_execute(tool_name, args)` | pre-tool hook 总线：任一订阅插件 deny → Err；无订阅 → 立即 Ok（零开销快路径） | agent_loop 执行前 | `PluginHost::call_hook` |
| `post_tool_execute(tool_name, result)` | post-tool hook 总线：订阅插件按序替换结果文本（waterfall：后者拿前者输出） | agent_loop 执行后 | `PluginHost::call_hook` |
| `turn_stop(payload)` | turn.stop hook 总线（codex Stop 钩子语义）：stop → 强制收束；block + 非空 message → 阻断收束并注入续跑提示 | runtime hooks | `PluginHost::call_hook` |
| `turn_after_agent(payload)` | turn.after_agent hook（codex AfterAgent 语义）：回合最终收束前观察点；返回 Some(插件 id) = 请求中止回合；传输故障 fail-open | runtime hooks | `PluginHost::call_hook` |
| `has_hook_subscribers(hook)` | 是否有订阅者——dispatch 热路径预检（post_tool_execute 返回 String 必然分配，bash 输出可达 32KB；无订阅时调用方据此零分配直通） | agent_loop / hooks | 订阅表 |
| `skill_dirs()` | 已加载插件的 skill 目录（skill_tool 额外挂载点） | skill 工具 | 插件目录扫描 |
| `shutdown_all()` | 关停全部插件（有序退出用） | `ordered_shutdown` | `PluginHost::shutdown` |
| `PluginProvider<R>`（`new`） | 插件工具聚合提供者：注册进 ToolRegistry 的单一 "plugin" 提供者；list/resolve 实时读 PluginManager 加载态 → 卸载即自动消失 | lib.rs 装配 | `PluginManager`、`PluginHost::call_tool` |

### plugins/manifest.rs — 清单解析

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `PluginManifest`（`parse_and_validate`） | 解析 + fail-closed 校验（任何不合法字段带字段名报错） | `read_from_dir`、安装路径 | `validate` |
| `validate()` | 结构化校验（id/版本/后端命令/hook/权限引用） | `parse_and_validate` | permission::validate |
| `BackendEntry` / `PluginEntry` | 后端进程命令 / 多平台入口描述 | manifest 字段 | `PluginHost::spawn` |
| `derive_tool_prefix(id)` | 从 id 派生默认工具前缀（`com.example.weather` → `weather__`） | `effective_tool_prefix` | — |
| `effective_tool_prefix()` | 有效工具前缀（显式声明优先，否则 id 派生） | 工具注册 | `PluginProvider` |
| `read_from_dir(plugin_dir)` | 从磁盘读取 `plugin_dir/manifest.json` | `scan_installed` | `parse_and_validate` |

### plugins/permission.rs — 权限管理

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `validate_permissions(perms)` | 未知权限 → Err（fail-closed，防 manifest 塞私货） | manifest 校验 | 权限 ID 表 |
| `permission_label(id)` | 权限的人类可读标签 | 前端管理 UI | — |
| `read_grants(app)` / `write_grant(app, plugin_id, perms)` | 授权读写（id → 已批准权限列表；写入全量替换） | `approve` / `load_allowed` | ConfigManager |
| `revoke_grant(app, plugin_id)` | 撤销全部授权（卸载时调用） | `uninstall` | ConfigManager |
| `read_enabled(app)` / `write_enabled(app, plugin_id, enabled)` | 启用状态读写 | `set_enabled` / `load_all` | ConfigManager |
| `load_allowed(manifest_perms, enabled_map, grants, plugin_id)` | 是否满足加载条件：已启用 且 manifest 声明权限全部已授权 | `load_all` | 布尔判定 |

### plugins/protocol.rs — 插件 wire 协议

| 类型 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `RpcRequest` / `RpcNotification` / `RpcResponse` / `RpcErrorObj` | 插件 JSON-RPC 信封（camelCase `inputSchema`/`dangerLevel` 对齐 MCP 惯例） | `PluginHost` | 插件后端 |
| `InitializeParams` / `InitializeResult` / `ServerInfo` / `PluginToolDef`（`danger()`） | 握手与工具声明（工具定义带 DangerLevel 映射） | `initialize` | ToolRegistry |
| `ToolCallParams` / `ToolCallResult` / `ContentBlock`（`text()`） | 工具调用与结果（拼接全部文本块为单一结果字符串） | `call_tool` | agent_loop |
| `HookCallParams` / `HookResult`（`is_deny()`） | hook 调用与裁决 | `call_hook` | hook 总线 |

---

## a2a — Agent-to-Agent HTTP 服务

### a2a/mod.rs — 服务生命周期与配置命令

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `A2aConfig` | `a2a.enabled` / `a2a.port`（默认 8420）配置 | ConfigManager | 前端设置页 |
| `A2aService`（`new`） | 服务句柄（managed state：`Arc<A2aService>`）；锁策略：std Mutex 短临界区（仅取放 ServerHandle），绝不跨 `.await` 持有 | lib.rs setup | `server::spawn` |
| `start(app, port)` | 启动服务：先停旧实例再绑新端口；绑定失败立即 Err（不留半开状态，配置自动回滚） | `a2a_set_enabled` / `a2a_set_port` | `ServerHandle::spawn` |
| `stop()` | 停止服务，返回是否确有实例被停止 | set_enabled(false)、关机 | `ServerHandle::shutdown` |
| `is_running()` | 真实监听判定（读 running 原子标志；accept loop 意外退出自行翻转，inner 残留旧句柄不影响判定） | 前端状态查询 | ServerHandle |
| `a2a_get_config` / `a2a_set_enabled` / `a2a_set_port` | Tauri 配置命令三件套（读取 / 启停 / 改端口+重启） | 前端设置页 | `A2aService` |

### a2a/server.rs — HTTP 服务器

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ServerHandle::spawn(app, port)` | 绑定端口并启动 accept loop；绑定失败立即 Err（反馈给设置页） | `A2aService::start` | 路由处理 |
| 路由 | `GET /.well-known/agent.json`（Agent Card）与 `POST /`（JSON-RPC 2.0：message/send、tasks/get 等）；消息走活动 AI 引擎 + persona，**不注入任何工具**（安全边界） | 远程 A2A 客户端 | yeli-core 对话引擎（只读路径） |
| `shutdown(self)` | 优雅停机：通知 accept loop 退出并等待任务结束（端口随之释放） | `A2aService::stop` | accept loop |
| `is_running()` / `port()` | 状态查询 | `A2aService` | — |

---

## im — 即时通讯网关

### im/mod.rs — 通道配置

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ImChannelType`（`as_str`/`label`） | 通道类型枚举（QQ / WeChat）与显示名 | 配置层 | 前端 |
| `ImChannelStatus` | 通道连接状态 | 前端状态卡 | — |
| `QqChannelConfig` / `WeChatChannelConfig` / `ImConfig`（`load`） | 通道配置聚合；逐键读取，缺失键/类型不符一律回退默认值；exists 判定 = 凭证值非空 | rpc.rs 配置读取 | ConfigManager |
| `ImChannelSecrets`（`load`） | **Rust 内部读取层**（阶段四审计：不再序列化给任何前端窗口，`ImGetChannelSecrets` 命令/ts-rs 绑定已移除）：渠道凭证 **+ 微信运行时状态**（`wechatSyncBuf` / `wechatBaseUrl` / `wechatContextTokens`）。`im.wechat.*` 命中 `SENSITIVE_KEY_PREFIXES`，读侧 `ConfigGet` 恒返回 `Null`，所以适配器经 `ImBootContext::secrets()`（`TauriBootContext` 直读 `ConfigManager`）回读 | IM 渠道适配器 boot | ConfigManager |
| `ImManager`（`im/manager.rs`） | IM 网关生命周期：`start/start_channel/stop_channel/restart`（每渠道异步串行锁，可取消的 `boot()`）、`login/poll_login/cancel_login`（带 `CancellationToken` 的登录会话，`poll_login` 单飞）、`confirm_pairing`、`send`、`shutdown`（终态）。取代原前端 `IMLifecycle` | `lib.rs` setup / `rpc/im.rs` / `im_send` / `send_sticker` | `AdapterRegistry` / `ImRouter` / 各渠道适配器 |
| `ImRouter`（`im/router.rs`） | 限流 → owner 鉴权/配对挑战 → 非文本提示 → anima 记账 → chat_history → `RuntimeState::push_im_message` → FIFO 待回复队列 → 串行发送队列；经 `RouterHost` trait 隔离 Tauri | `ImManager` 的入站 handler | `TauriRouterHost` |
| ~~`im_send_result(request_id, ok, error)`~~ **已删除（阶段四 Commit 2）** | 原前端回传 IM 发送结果（`im://send-request` 请求-响应闭环）；已改为 `im_send` 直连 `ImManager::send` | — | — |

IM 入站消息流：QQ/微信 → Rust 渠道适配器（QQ 网关 WebSocket / 微信长轮询）→ 去重 → `ImRouter`（限流 → Owner 鉴权/配对挑战 → 路由）→ `RuntimeState::push_im_message` → AI 对话（TurnSource::ImMessage，可抢占运行中的 GoalStep 回合）。

### im/ws.rs — WebSocket 管理

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `connect_validated(url)` | **唯一出站 WebSocket 入口**：先 `validate_ws_url` 再 TLS 握手（校验不过不发任何网络请求） | QQ 网关 `ValidatedWsConnector` | tokio-tungstenite |
| `validate_ws_url(url)` | QQ 网关 WS URL 校验（安全核心，纯函数：仅 `wss`、禁 userinfo、禁 IP、仅 `api.sgroup.qq.com` / `sandbox.api.sgroup.qq.com` 及子域、仅 443）；失败返回结构化错误 | `connect_validated` | — |
| ~~`WsManager` / `ws_connect` / `ws_send` / `ws_close`~~ **已删除（阶段四 Commit 4）** | 原前端 WebSocket 会话表与三条 Tauri 命令；QQ 网关整体在 Rust，不再有任何窗口 JS 可触达的 WebSocket 通道 | — | — |

---

## shell.rs — 进程级 Shell 管理

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ShellManager`（`new`） | 直接子进程管理器（区别于 exec_runtime 的 PTY/会话体系） | managed state | OS 进程 |
| `spawn(app, pid, command, args, cwd, …)` | 启动子进程并接管 stdio（读任务 → 事件广播） | 需要子进程的调用方 | 事件发射 |
| `write(pid, data)` | 向子进程 stdin 写 | 调用方 | 管道 |
| `kill(pid)` / `kill_all()` | 终止单个 / 全部（kill_all 由有序关机调用） | `ordered_shutdown` | 进程 API |
| `reap(pid)` | 阻塞回收退出码 | 调用方 | 进程 API |
| `is_running(pid)` | 运行态查询 | 调用方 | 进程 API |
| `auto_reap(pid)` | 读任务在 stdout/stderr 双流结束时自动收割 | reader 任务 | 进程 API |

---

## exec_runtime — 命令执行运行时

> 2026-12-06 起 `exec_runtime/` 取代原命令行服务目录，门面为 `ExecRuntime`，三层结构（**不再有 cmd**）：`ExecBackend`（怎么跑）/ `ExecPolicy`（免不免确认）/ `ExecSessionState`（只持久 cwd，不再持久环境变量）。`bash` / `shell` 两个工具是同一能力的两种后端，由配置键 `exec.backend`（`git-bash` 默认 | `powershell`）**互斥注入**——同一回合绝不同时暴露。后台命令任务统一由 `exec_job` 工具管理（`action`: list/output/kill；list/output Safe，kill Confirm；入口 `execute_exec_job`）。

```mermaid
flowchart TD
    B["bash 工具<br/>（Git Bash，exec.backend=git-bash）"] --> RT["ExecRuntime::run"]
    S["shell 工具<br/>（PowerShell，exec.backend=powershell）"] --> RT
    J["exec_job 工具<br/>（list / output / kill）"] --> JOB["ExecRuntime::job_*"]
    GATE["dispatch 确认门<br/>ExecPolicy::fast_path"] -.免确认判定.-> RT
    RT --> BE["ExecBackend::build_spec<br/>命令 + cwd marker 包装"]
    BE --> EX["executor::run"]
    EX --> ST["ExecSessionState<br/>（会话持久 cwd）"]
    EX --> BG["background<br/>（转后台）"]
    EX --> TR["truncate<br/>（头尾保留截断）"]
    JOB --> BG
    P["前端终端"] --> PTY["PtyService<br/>（ConPTY 终端会话）"]
```

### exec_runtime/runtime.rs — ExecRuntime 门面

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `run(kind, session_id, command, workspace, timeout_secs)` | 持久会话执行：解析会话 cwd（不可用则回到工作目录并附说明）→ 后端 `build_spec` → `executor::run` → 回收 cwd marker（回收到的目录须通过 `validate_cwd` 才落进会话）；前台预算默认 90s，超时转后台返回 `已转后台 / background_task_id` 信封 | bash / shell 工具 | `backend`、`executor`、`state` |
| `job_list()` / `job_output(task_id)` / `job_kill(task_id)` | 后台任务列表 / 尾部 32KB 输出 + 状态 / 终止（Windows 连进程树） | `exec_job` 工具 | BackgroundTasks |
| `session_cwd(session_id, workspace)` | 会话当前 cwd（诊断/测试） | 测试 | state |
| `shutdown()` | 关停（转 kill_all） | `ordered_shutdown` | background |

### exec_runtime/backend.rs — ExecBackend 后端

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ExecBackendKind`（`GitBash` 默认 / `PowerShell`） | 后端种类；`parse` 严格解析配置值（无别名），`tool_name` ↔ `bash`/`shell` | 工具层、设置 | — |
| `resolve_backend_kind(app)` | 读 `exec.backend`（缺省 / ConfigManager 不可用 / 值非法 → git-bash，非法值 warn） | 注入点（agent_loop / turn.rs）、`execute_exec_tool` | ConfigManager |
| `trait ExecBackend { kind, build_spec }` | 把「命令 + 起始 cwd」翻译成 `ExecSpec`（含 cwd marker 回收段） | `ExecRuntime::run` | executor |
| `GitBashBackend` | `bash.exe -l -c <script>`（`CHERE_INVOKING=1` 保持 cwd）；脚本 = 用户命令 + 退出码保存 + `pwd -W` marker + 原退出码退出 | — | `detect_git_bash` |
| `PowerShellBackend` | `powershell.exe -NoProfile -NonInteractive -Command <script>`；脚本 = UTF-8 输出 + 用户命令 + `$?` 退出状态 + `(Get-Location).ProviderPath` marker | — | — |
| `detect_git_bash()` / `find_git_bash(...)` | 探测 Git Bash：PATH 里 git.exe 推导安装根 → 常见安装位置 → PATH 里**非 WSL 启动器**的 bash.exe；只缓存成功结果；找不到返回带「可切换 PowerShell」提示的错误 | 后端、PTY | — |

### exec_runtime/policy.rs — ExecPolicy 策略

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `fast_path(app, app_data, command)` | 免确认快路径：**单程序形态**（非空、无 `\|` `&` `>` `<` `;`、反引号、`$`、括号、换行等 shell 元字符、非 `node -e` 类内联代码）且首词命中 `ALLOWED_PROGRAMS` 或命令白名单 `command_allowlist.txt`；否则走确认门 | `dispatch_tool` Confirm 段、`execute_exec_tool` | `command_allowlist_hit` |
| `rememberable(command)` / `remember(app_data, raw)` | 「始终允许此命令」：仅单程序形态且非内置白名单成员可落盘；带元字符 / 内联代码 / 凭据一律拒绝 | 确认门、弹窗 `canonicalCommand` | `command_allowlist::append` |

### exec_runtime/state.rs — ExecSessionState

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ExecSessionState`（`new`） | 会话 cwd 表（key = session_id；惰性创建，首次以 workspace 为初始 cwd）。**只持久 cwd**：每条命令是独立 shell 进程，`export` / `$env:` 不跨命令保留 | managed state（随 ExecRuntime） | — |
| `get_or_init` / `set_cwd` / `remove` | 取 / 更新（marker 回收后）/ 清理 | `ExecRuntime` | 内部表 |

### exec_runtime/executor.rs — 执行器

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `is_secret_env_name(name)` | 密钥类 env 名判定（含 KEY/SECRET/TOKEN/PASSWORD，大小写不敏感）——命令输出会回流模型上下文并落库，密钥类变量不进子进程 | `run`（env 组装） | — |
| `ExecSpec`（`new` + with_* 链式） | 执行规格：program/args/cwd/envs/timeout | 后端 `build_spec` | `run` |
| `ExecOutcome` | 执行结果（前台完成 / 超时转后台） | `run` | 工具结果 |
| `decode_output(bytes)` | 严格 UTF-8 优先，失败回退 GBK | `run` | — |
| `truncate_keep_ends(text)` | 头尾保留截断（30KB 预算，头尾各半 + 原始总量 footer） | `run` | — |
| `run(spec, bg, command_desc)` | spawn → 读双流 → 超时控制 → 超时转后台（不 kill）→ 解码截断 | ExecRuntime | BackgroundTasks、truncate |

### exec_runtime/background.rs — 后台任务

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `BackgroundTasks`（`new`） | 转后台进程表 | executor | 内部表 |
| `register(child, stdout_buf, stderr_buf, total, command)` | 注册转后台进程（退出状态由 list/output 惰性收割）；返回 task_id | `executor::run` 超时路径 | 内部表 |
| `output(task_id, tail_bytes)` | 查询输出（只取尾部 N 字节） | `job_output` | 内部表 |
| `kill(task_id)` | 终止后台任务（Windows 先 `taskkill /T /F` 杀进程树：Git Bash 的 bash.exe 是启动器） | `job_kill` | 进程 API |
| `list()` | 任务列表（按启动时间倒序） | `job_list` | 内部表 |
| `cleanup_finished()` / `kill_all()` | 清理已退出 / 关停全部 | `shutdown` | 内部表 |
| `BackgroundStatus` / `BackgroundTask` | 状态与任务描述类型 | — | — |

### exec_runtime/pty.rs — PTY 终端服务

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `PtyService`（`new`） | 终端会话管理（portable-pty，Windows ConPTY）；用户交互终端，LLM 不经过此路径 | managed state | — |
| `spawn(app, prefer_shell, cwd, cols, rows, …)` | 创建终端会话：输出 reader 线程事件广播 + 重放缓冲；shell 检测级联复用 `detect_git_bash` | 前端终端 | 事件发射 |
| `write(id, data)` / `resize(id, cols, rows)` | 键盘输入 / 尺寸调整 | 前端 | PTY master |
| `kill(id)` | 终止会话（portable-pty 0.8.1 WinChildKiller 返回值反转 bug，Err 不可信，仅日志） | 前端 / kill_all | PTY |
| `list()` / `read_from(id, cursor)` / `evict_exited()` | 会话列表 / 重放读取（cursor < base 表示客户端落后需整页重绘）/ 淘汰已退出会话 | 前端 / 内部维护 | 重放缓冲 |
| `kill_all()` | shutdown：终止全部 | 关机路径 | PTY |

### exec_runtime/marker.rs — cwd marker

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `extract_cwd_marker(output)` | 从输出提取 cwd marker 并剥离 marker 行；返回 (清理后输出, 新 cwd) | `ExecRuntime::run` | `state.set_cwd` |
| `normalize_cwd(raw)` | Windows 上把 MSYS 形态 `/c/Users/x` 还原成 `C:/Users/x` | 同上 | — |

### exec_runtime/truncate.rs — 输出截断工具

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `truncate_line(line, max_chars)` | 单行截断（超限丢弃 + 标记；UTF-8 边界安全；未超限返回 Cow::Borrowed 零拷贝） | 输出整形路径 | — |
| `soft_wrap_line(line, wrap_width)` | 软换行（内容全保留，仅插入换行；零拷贝快路径） | 输出整形路径 | — |
| `truncate_str(s, max_bytes)` | 字节截断（UTF-8 边界安全，无标记） | 多处 | — |
| `truncate_str_with_marker(s, max_bytes)` | 字节截断 + TRUNCATION_MARKER（发生截断时） | 多处 | — |
| `PartialOutput`（`whole`/`part_of`/`text`/`total_bytes`） | 部分输出的语义包装（携带总量信息） | `truncate_with_preview` | — |
| `truncate_with_preview(output, max_bytes, preview_bytes, footer_hint)` | 截断为 UTF-8 安全预览 + 模型可见 footer（模型能看到「被截断 + 原始总量」） | 工具输出整形 | — |
| `floor_char_boundary(s, index)` | 找 ≤index 的最大字符边界 | 截断族公用 | — |

---

## 横切服务

### config.rs — ConfigManager

#### 修改记录

| 日期 | 变更 |
|------|------|
| 2026-09-06 | 配置 setter/clear_all 返回 Result；同锁更新、保存与失败内存回滚，成功后才广播；同步 plugins、A2A、skill_evolution、compaction 调用方。 |

提交关系：`set/set_raw/clear_all/update → commit（save_lock 内快照、更新、save_atomic_locked、失败恢复快照）→ 解锁 → config://changed`。⚠️ 那个广播发在 **`commit()` 返回 `Ok` 之前**（`config.rs:353` emit / `:363` 返回，`clear_all()` = `commit("*")` 在 `:698`）⇒ RPC 调用方会先收到 `config://changed`、后收到自己的响应，`await` 之后还有第二步的流程必须防住自己引发的这次广播（2026-10-22 批 252，前端侧见 `wiki/10`）。`get/get_raw` 同锁读取；`from_app` 禁用此 store 自动保存，版本/旧配置迁移失败上抛。`update<T>` 是单键读改写闭包，禁止递归访问 ConfigManager；RPC 的 TTS/MCP/动作别名、插件授权/启用与卸载、技能采纳和 MCP 工具修改共用它，避免合并丢条目。

`set_providers` 丢弃传入 apiKey，不序列化 `get_providers` 钥匙串回填值；历史明文先安全迁移。配置成功提交后，重新持锁核对当前列表再尽力删除移除项凭据；失败清理记日志，不伪称 JSON 回滚。独立密钥 setter 同锁串行化，但 **JSON 与钥匙串没有跨存储事务**，崩溃/清理失败仍可能遗留凭据。SENSITIVE_KEY_PREFIXES、IPC wire、权限不变。

边界：仍为 backup-then-save + 有限重试，非 tmp+rename 崩溃严格原子；内存失败必回滚，但磁盘恢复本身失败只能记录错误。锁保证单 managed ConfigManager 内操作串行，不跨进程；多次 setter 不组成多键事务。通知失败只记录（配置已落盘）；通知是失效提示，不保证并发事件排序。

调用方：`permission::{write_grant,write_enabled,revoke_grant} → update → Result`，`PluginManager::uninstall` 传播错误；`evolution_adopt → update(skills) → 成功后移出 staging`；`a2a_set_enabled/set_port → set? → runtime`。运行态、DB、文件与配置之间仍非事务。`Compactor::set_cursor/reset → Result`，`turn_persist` 记录失败且不输出成功日志；旧压缩配置清理失败保留待重试。

> ✅ **已修（2026-09-11）：`evolution_adopt` 的配置键漂移**。`skill_evolution.rs` 原自带
> `SKILLS_CONFIG_KEY = "yeli_agent_skills_v2"`——一个设置页**不再读写**的键（UI 现行键为
> `skills.list`）。后果曾为：adopt 产出的技能设置页看不见、也**进不了 LLM 注入**，
> gate 阶段（原 `:541`）从该陈旧键取「现有技能」做去重上下文导致重复检测失效。
>
> 现该文件与 `config_tool.rs` 统一引用 `skill_tool.rs` 的技能域常量
> （`SKILLS_LIST_KEY` / `SKILL_DIRS_KEY` / `SKILLS_FILES_KEY`，单一真相源），
> 并由 `src-tauri/src/drift_guard.rs` 的 `test_skill_config_keys_match_frontend` /
> `test_skill_evolution_uses_shared_key` 守护。背景与存量数据处置见
> [docs/removed-20260911-skill-legacy-cluster.md](../../docs/removed-20260911-skill-legacy-cluster.md)。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ConfigManager<R>`（`from_app`） | 配置管理器（tauri store 后端）：全部持久配置的唯一入口 | lib.rs setup（managed state） | store 插件 |
| `get<T>` / `get_raw` / `set<T>` / `set_raw` | 类型化读写 / 原始 JSON 读写（raw 供批读避免逐键反序列化开销） | 全部模块 | store |
| `validate_mcp_command(command)` | MCP 服务器命令校验（R3.3.1/R4.4.4）：拒绝 shell/脚本解释器（含 .exe 变体）与控制字符——威胁模型：webview 被 XSS 后经 ConfigSet 注入任意命令 → RCE。**2026-10-06 实体现址 `mcp_policy.rs`（config.rs 留 `pub use`，调用点路径不变）** | `set_mcp_configs` | — |
| provider 族：`get_providers` / `set_providers` / `get_provider_by_id` / `get_provider_info_list` / `get_active_provider_id` / `set_active_provider_id` | provider 配置集合管理（apiKey 字段被 set_providers 忽略——密钥只走 keychain） | 设置页 / ai_chat | store |
| `set_provider_api_key(provider_id, api_key)` | 单 provider 密钥独立保存：只写 keychain + 读回校验；失败返回错误、**不落明文 config** | 设置页 | KeychainManager |
| `get_tts_info_list` | TTS 语音信息列表 | 设置页 | store |
| `get_mcp_configs` / `set_mcp_configs` | MCP 服务器配置读写（**注意：`get_mcp_configs` 返回未掩码原值**——掩码只施加在 rpc.rs 的 IPC 边界的配置读取 handler 与 `format_mcp_list` 展示层；进程内直读点有 rpc.rs `GetAllMcpTools`/`ExecuteMcpTool`、`agent_loop` 注入段、`config_tool::execute_mcp_manage_tool`、`acp/mcp_bridge`） | MCP 管理 | store |
| `mask_env_value(key)` / `mask_mcp_envs(value)` | env 值脱敏（密钥名保留可见，值打码）——MCP env 常带 token/key。**调用点只有 `rpc.rs` 的配置读取 handler（`src-tauri/src/rpc.rs:518/539`）**；`ConfigManager::get_mcp_configs` 不经此，返回未掩码原值 | rpc.rs 配置读取 handler | 前端 |
| `get_adapter_path` / `set_adapter_path` / `get_workspace_path` / `set_workspace_path` | 适配器路径与工作区路径存取 | orchestrator / 各处 | store |
| `app_path_resource_dir()` | 生产资源目录（dev 回退当前目录） | 资源加载 | — |
| `clear_all()` | 清空配置（危险操作） | 设置页 | store |
| `McpToolCache`（`new`/`get`/`set`/`clear`） | MCP 工具定义缓存（减少重复 list_tools，30s TTL）。**与 2026-10-06 新增的 `McpConnectionPool`（`runtime/mcp_connection/pool.rs`，批 230 拆出子模块）是两套不同的池**：本缓存存的是 `tools/list` 的**结果 JSON**（key = `mcp_cache_key`，workspace+整配置序列化）；`McpConnectionPool` 保活的是**子进程/连接本身**（key = server name，复用判定走 `config_fingerprint`；闲置 ≥600s 由 janitor 回收，见 [FN-03](03-runtime-session-loop.md)）。两者独立失效，互不依赖。**批 234**：`clear()` 由 `request_raw` 在收到 `notifications/tools/list_changed` 时调用，立即清空全部条目（不必等 30s TTL）；日志类通知不清缓存 | MCP 连接层 | — |

### mcp_policy.rs — MCP 接入策略（2026-10-06 自 config.rs / config_tool.rs 收拢）

起因：cua driver 一次 `tools/list` 注入 59 个工具 ≈ 187KB（desc 42KB / schema 81KB）压垮上下文——收口为「白名单 + desc 首段截断」两刀，策略集中到本模块。

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `mcp_tool_allowed(whitelist, tool_name)` | **白名单授权判定（注入面与执行面共用同一函数）**：`None` = 全量放行（旧配置缺省语义）；`Some` = 精确名单；**空数组 = 全部拒绝**（fail-closed）。注入面 = `enumerate_mcp_tools`；执行面 = `runtime/mcp_connection.rs::try_call_once`（`tools/call` 前二次校验，2026-10-22 批 228） | 注入 / 执行两处 | — |
| `mcp_execution_denial(app, config, tool_name)` | **执行侧授权判据（2026-10-22 批 228）**：放行返回 `None`；违规返回拒绝文案并 `emit_log(warning,"MCP",…)`。拒绝文案与日志集中在策略模块，执行层只负责「拿到 `Some` 就不落 `tools/call`」——两处判定不可能各有一套措辞/语义 | `try_call_once` | `mcp_tool_allowed`、`emit_log` |
| `shorten_mcp_description(desc)` | 工具 desc 瘦身：只留首个 `\n\n` 前的首段、最多 400 字符（截断加「…（说明已截断）」标记）；`inputSchema` 原样保留（function calling 构参必需） | `agent_loop::enumerate_mcp_tools` 注入段 | — |
| `validate_mcp_command` / `validate_mcp_name` / `format_mcp_list` | 迁入（config.rs / config_tool.rs 原址转发或调用点改路）；`format_mcp_list` 增白名单个数展示 | `set_mcp_configs` / `config_tool::execute_mcp_manage_tool` | — |

⚠️ 白名单变更**无需手动失效 `McpToolCache`**：缓存键由 `mcp.configs` 整体 serde 序列化构成，`tools` 字段自动参与键计算。**白名单是授权边界而非上下文优化**：注入面过滤之外，`try_call_once` 在 `tools/call` 前用同一函数二次校验（2026-10-22 批 228），空数组 = 全部拒绝；marker-file 子进程测试证明名单外工具从未到达 server。按需全文说明由 `ai_chat/tools/mcp_tool.rs`（`mcp` 工具的 doc action） 提供（批 225）：只读 `tools/list`、永不 `tools/call`，查找面与注入面同源（枚举结果已按白名单过滤），desc 截断标记即指路。**实机配置示例**（cua）：`tools` 25 个核心 UI 操控工具 + `danger: "safe"`（用户 2026-10-06 决策免确认门）。⚠️ **ACP 委托透传无法执行该名单**（`types::McpServerConfig` 无 `tools` 字段）：`mcp_bridge::resolve_bridged_mcp_servers` 对每个带名单的启用 server 打 warning，外部 agent 仍可调用该 server 的全部工具。

### events.rs — 事件名常量与载荷

| 内容 | 说明 |
|------|------|
| 事件名常量表（`EVENT_*`） | 全局事件名单一真相源，前端 `src/types/events.ts` 镜像；所有模块 `app.emit` 引用此处常量。**批 263 刀一删掉 `EVENT_WINDOW_VISIBILITY_CHANGED` 一条**。⚠️ 本行原先写「68 个」，**现已复不了现**：2026-10-23 实测 `pub const EVENT_` = **85**（删那条前 86，删后 85）、`pub struct` = **23**。总数不再写在这里——**改动时以 `events.rs` 实测为准**（这两个数会随批次漂移，写死就是第二份真相） |
| 载荷类型 | `MemoryRevokedPayload`、`RelationChanged/DeletedPayload`、`AgentStatePayload`、`AgentProgressPayload`、`ConfigChangedPayload`、`ToolConfirmRequired/ResolvedPayload`、`ImSendRequestPayload`、`DreamPayload`、`TaskProgressEvent`、`TodoChangedPayload`、`TurnAvailable/TurnCompletedPayload`、`ContextCompactedPayload`、`GoalDecomposition/PauseReason/StatePayload` 等——与前端 TS 类型一一对应。**批 263 刀一删除了 `WindowVisibilityPayload`**（连同 `EVENT_WINDOW_VISIBILITY_CHANGED` 与两处 `emit`；它成为**零消费者广播**而整块下线，理由见 [FN-10](10-IPC命令与事件.md)）。⚠️ 原先的「20 项公开」同样未经复核，不再作为口径 |

### error.rs — 错误类型

| 类型 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `AppError` | 全局错误枚举（含 code/分级） | 全部模块 | rpc 错误路径 |
| `ErrorPayload` / `to_payload()` | 序列化为前端错误载荷（不含敏感信息） | rpc 分发 | 前端错误展示 |

### keyring.rs + dpapi.rs — 密钥存储

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `KeychainManager::init(app_data_dir)` | 初始化兜底存储目录；进程级单次生效（必须早于任何 keyring 读写，lib.rs setup 最早调用） | lib.rs setup | 文件系统 |
| `set_api_key` / `get_api_key` / `delete_api_key` | provider 密钥 CRUD：keyring 为主 + DPAPI secrets 文件兜底（keyring 不可用时） | `set_provider_api_key`、provider 解析 | OS keyring / dpapi |
| `dpapi::encrypt` / `decrypt` | Windows DPAPI 加解密（非 Windows 为 no-op 变体） | KeychainManager 兜底路径 |CryptProtectData |

修改记录：

| 日期 | 变更 |
|------|------|
| 2026-11-26 | `write_secret_file` 去掉 rename 前的「先删旧文件」。那一步是按「Windows rename 到已存在目标会失败」写的；实测 Rust 1.97 / Windows 的 `std::fs::rename` 对已存在、甚至正被另一句柄读着的目标都直接替换（同进程写/读线程对撞 3s：2506 次替换 0 失败、读者 0 次 NotFound；跨进程 node 读者同样 0/2567）。先删只制造了一个密钥文件不存在的窗口：并发读到 `None`，进程恰好崩在两步之间就丢密钥（密文只剩 `.tmp`，读路径不看它）。`test_secret_file_roundtrip_injected_dir` 补一格：旧文件被读句柄开着时覆写必须成功且不留 `.tmp`。`rust-silent-write` 的 keyring.rs 豁免行随之退场。 |

### compaction.rs — 历史压缩（已整体删除，2026-12-01）

> ★ `compaction.rs` 整文件已删除（含 `Compactor`、`CompactedSegment`/`CompactionResult`/`MessageRecord` 类型、`compaction_segments` 表及其建表迁移）。删除理由：下表 2026-09-23 修复记录里揭示的问题不是个例——`maybe_compact` 产出的摘要在真实库里实测长期 `length(summary)=0`，而它和 `runtime/compact.rs`（见 03-运行时与会话循环.md）是同一件事的两套并行实现，只有后者真正生效。`chat_history::load_rows_since` / `count_rows` 两个只为本模块存在的辅助函数一并删除；`ai_chat/stream.rs` 的注入块与 `ai_chat/turn_persist.rs` 的异步压缩调度块一并移除。
> 详情见 git 历史：本节原内容（`Compactor` 的完整函数清单与 2026-09-23 空摘要修复记录）随文件删除一并作废。

### git_history.rs — Git 历史记录

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `GitHistoryStore`（`new`/`restore`） | 持久化存储（`{appData}/git_history.json`，append-only，容量上限防膨胀）；启动恢复 | lib.rs setup | 文件系统 |
| `append(app, entry)` | 追加节点并持久化（**原子写 tmp→rename + 退避重试**，见下；失败仅 `tracing::warn` 告警，不阻断任务流） | `record_if_committed` | 文件系统 |
| `write_atomic_with_retry(path, text)`（私有） | 原子落盘内核：先写 `git_history.json.tmp` 再 rename 覆盖，遇 Windows 杀软/索引器持锁（`PermissionDenied` os error 5）时退避重试 15/30/60/120ms，耗尽才返回 `Err`；顺带 `create_dir_all(parent)` 兜底数据目录缺失 | `append`、`git_history::tests` | 文件系统 |
| `git_head(repo)` | 读仓库当前 HEAD（非 Git 仓库/git 不可用返回 None） | `record_if_committed` | git 命令 |
| `record_if_committed(app, workspace_root, head_before, task_id, objective, …)` | 任务完成后判定：head_before 与当前 HEAD 不同 → 外部 Agent 提交了本地 Git → 生成节点 | ProcessManager 完成回调 | `git_head`、`append` |
| `git_history_list(app)` | Tauri 命令：列出历史 | 前端 | `list` |

修改记录：

| 日期 | 变更 |
|------|------|
| 2026-09-13 | **落盘健壮性修复**（修 `feature_verify::git_history_tree_records_real_commits` 的偶发失败）。原 `append` 用 `let _ = std::fs::rename(...)` 静默吞掉写失败——Windows 上杀软/索引器会短暂持有目标文件句柄，使 `write`/`rename` 以 `PermissionDenied`(os error 5) 失败，**非确定性**（同命令复跑时通时不通）。后果不止测试：真机上一旦命中，前端项目树丢节点、重启后历史回退，且无任何痕迹。现抽出 `write_atomic_with_retry`（原子写 + 15/30/60/120ms 退避重试 + 失败清理 `.tmp` + `create_dir_all` 兜底），`append` 保留「不阻断任务流」语义但改为失败 `tracing::warn!` 留痕。新增 2 项单测（创建/覆盖与 `.tmp` 无残留、重试耗尽必返回 `Err` 而非静默成功）。 |

### lib.rs — 日志脱敏与广播

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `redact_log_message(input)` | 仅脱敏不截断——供 logging.rs SanitizingWriter 逐行使用（文件层收到的是 tracing 格式化整行，若复用 200 字符截断会把长 JSON 行拦腰截断成不可解析半行） | logging.rs | — |
| `sanitize_log_message(input)` | 脱敏 + 展示截断（广播/前端展示路径）；文件层请用 `redact_log_message` | `emit_log` | — |
| `emit_log(app, level, source, message)` | 跨模块日志：经 `yeli-broadcast-log` 事件广播到所有 Console 窗口（前端 useConsole 接收写内存 + 落盘；展示与落盘均为脱敏文本）；广播 `time` 字段为**本地时间**（`local_hms_millis()`），文件层 tracing JSON 仍为 UTC | 全代码库各模块 | 事件发射 |

修改记录（emit_log / 日志脱敏）：

| 日期 | 变更 |
|------|------|
| 2026-09-22 | **emit_log 广播层时间戳改为本地时间（时区修复）**。原实现用 `SystemTime` epoch 取 `as_secs()%86400` 自拼 `HH:MM:SS.mmm`，是 **UTC** 时刻；而 AppLog 同文件里前端 `addLog` 行用本地时间 → 两种时区混排，按时间对齐会读错顺序。抽出纯函数 `local_hms_millis()`（返回本地 `HH:MM:SS%.3f` + epoch 毫秒）给广播 `time`；**文件层 tracing JSON（`%TEMP%/yeli_logs/*.json`）保持 UTC ISO-8601 不动**（机器解析用）——两者**刻意区分**，勿再被"统一时区"掉。wire 协议 `id/time/level/source/message` 字段名与结构不变（前端 `LogEntry` 依赖），未改 `id` 的 epoch 毫秒语义。`chrono` 已是 yeli-core 依赖（Cargo.toml:48），未新增依赖。新增单测 `emit_log_time_tests::local_hms_millis_format_len_and_local_hour`（格式 `^\d{2}:\d{2}:\d{2}\.\d{3}$`、长度 12、本地小时容差 ≤1 防午夜跨日竞态）。 |

---

## 附：模块间关键接口关系速查

| 调用方 → 被调方 | 接口 | 语义 |
|----------------|------|------|
| ai_chat.tools（task_*）→ orchestrator | `ProcessManager::spawn/cancel/collect_result` | 工具是编排子系统对 LLM 的出口；task_id 与 TodoStore 全链路一致 |
| agent_loop → plugins::registry | `ToolRegistry::resolve/execute` | 全部工具（builtin/plugin/MCP）统一分发点 |
| stream → plugins::registry | `ToolRegistry::list_tools` | 工具定义注入（TOOL_CATALOG 派生 + 动态插件工具） |
| agent_loop → plugins::manager | `pre/post_tool_execute`、`has_hook_subscribers` | 工具执行 hook 拦截（deny/改写） |
| runtime hooks → plugins::manager | `turn_stop`、`turn_after_agent` | 回合收束裁决（codex Stop/AfterAgent 语义） |
| 前端设置页 → a2a | `a2a_get_config/set_enabled/set_port` | 启停即 start/stop，端口变更自动重启 |
| im::channels::qq → im::ws | `connect_validated`（`validate_ws_url` 门禁） | Rust 内直连，消息经网关状态机转 `ImRouter`，不再有前端 Channel |
| bash/shell 工具 → exec_runtime::runtime | `ExecRuntime::run`（按 `exec.backend` 选 Git Bash / PowerShell 后端） | 两后端同一 cwd marker 协议、同一确认门与 `ExecPolicy` |
| 全模块 → events.rs | `EVENT_*` 常量 + Payload | 事件名/载荷单一真相源，前端镜像 |
| 全模块 → config.rs | `get/set` | 配置唯一入口；密钥例外（keyring） |

## 修改记录（批 265 · 死代码清理，2026-10-23）

| 日期 | 文件 | 变更 |
|------|------|------|
| 2026-10-23 | exec_runtime/truncate.rs / runtime.rs / executor.rs / plugins/protocol.rs | 删除零引用 `DEFAULT_SOFT_WRAP_WIDTH` / `PREVIEW_SIZE` / `soft_wrap_lines`（`soft_wrap_line` 单数保留，仍有 6 处引用）、`ExecRuntime` 上零引用的 `session_remove`、`METHOD_TOOLS_LIST`；`ExecSpec.raw_tail_windows` 的过期 `#[allow(dead_code)]` 删除（字段确被 `run` 读取）。 |
| 2026-10-23 | compaction.rs / ai_chat/turn_persist.rs | 小 helper 收口（批 265 减法官重构）：带 `…` 的 `truncate_str` 唯一实现搬到 `runtime::history::truncate_str`（`pub(crate)`，中性位置，避免 `compaction → turn_persist` 与既有 `turn_persist → compaction::Compactor` 形成互相依赖）；compaction、turn_persist、`ai_chat/tools/bash_tools.rs` 调用点均改为 import `runtime::history`。行数：compaction 1208→1201 / turn_persist 1842→1834。 |

---

## 多 Agent 委托现状（2026-11-17 文档同步）

> 2026-12-09 起：Node `delegation-sdk` 桥（bridge.mjs + runners）、`prepare-delegation-runtime.mjs` 与 `resources/delegation-runtime` 已删除；白名单收口为 4 项（opencode / claude / deepseek / command_code），ACP 三件走 Rust 原生 `AcpClient`，claude 走 Rust 原生 `ClaudeCliClient`。下表 2026-11-24 之前提到 `sdk_client.rs`、`*.mjs` runner 的行均为历史记录。

| 日期 | 文件 | 变更 |
|------|------|------|
| 2026-12-10 | yeli-protocol `DelegationSessionRecord` / session_store.rs / process_manager.rs + process_manager/records.rs（新）/ commands.rs / ai_chat/tools/task_view.rs / rpc + acl | **P0-A 失败可达可读**：档案增 errors / diagnostic / failure_stage，`SessionRecorder::finish` 改收 `RecordOutcome`（summary 与 errors 落盘前脱敏，errors ≤ 20 条）；launch 失败标 `launch`，自然终态映射 runtime / timeout / cancelled；派发前校验抽到 `records::preflight`，失败写 `dispatch` 档案并广播 task-session（不发 TaskStatusEvent）；`orchestrator_read_transcript` 档案在而 transcript 缺失回空串；`open_task_view` 抽为 LLM 与主窗共用入口 + 暂存握手（`OpenTaskView` / `GetPendingTaskView`）。`process_manager.rs` 1305 → 1303。 |
| 2026-12-09 | detection.rs / claude_cli/background.rs + background/rules.rs / briefing.rs / ai_chat/tools/task_tools.rs / yeli-protocol `TaskBriefing` | **真机暴露的 3 个委托问题**：① DeepSeek Harness `dsh.CMD`（桌面端自定义批处理，非标准 npm shim）被 `npm_shim_targets` 的静态猜测误杀——删除「猜出的 target 非文件即判不可用」，回到 `--version` 唯一真相，target 只做自有依赖排除、存在的文件才参与缓存失效；② Claude auto 模式 `claude logs` 原样回传 ANSI/OSC 控制序列——`read_logs` 统一 `strip_ansi`，换行规范化后增量去重不破；③ 委派提示词分档：`TaskBriefing.read_only`（`#[serde(default)]`）+ `task` create `read_only` 参数，只读档省略并行提醒/禁路径列表/五段式完成门（`READ_ONLY_COMPLETION_PROMPT`），写改档与 `COMPLETION_GATE_PROMPT` 不变；`task` schema 明示宿主自动注入目标/目录/边界，`goal` 只写补充与验收点。 |
| 2026-12-09 | agent_registry.rs / detection/ / delegation_client.rs（新）/ claude_cli.rs（新）/ claude_cli/background.rs（新）/ cli_spawn.rs（新）/ process_manager.rs / acp/client.rs / acp/frame.rs / open_native.rs / commands.rs；删 sdk_client.rs、scripts/delegation-sdk、prepare-delegation-runtime.mjs | **编排层重构**：① 白名单 8→4，`AgentEntry` 增 `transport`（`Acp { args }` / `ClaudeCli`）为全仓路由唯一真相，deepseek 解锁（`dsh --profile acp`），新增 command_code（`cmd acp`）；② Windows `cmd` 撞名：`shadows_system_command` 条目定位跳过 `%SystemRoot%`、npm 全局目录优先，`--version` 输出须含版本号且非 `Microsoft Windows` 横幅；③ `DelegationClient { Acp, Claude }` 替代 `SdkClient`，ACP 握手后上报 `session_id`，`AcpClient::spawn_agent` 去 `.cmd` 同名回退、统一走 `cli_spawn`；④ Claude ask（stream-json + `control_request(can_use_tool)` → PermissionPolicy/Asker，未知子类型 error，取消 interrupt）与 auto（`--bg` + agents/logs/stop）从 Node runner 完整移植到 Rust；⑤ `AcpTransport` 增 `close_stdin` / `stderr_tail`；⑥ `list_agents` / `open_native` 去 `resource_dir` 参数，`AgentDescriptor.kind` = `acp`/`claude_cli`；⑦ 删除 Node 打包步骤与资源条目。原 Node runner/对抗测试的核心断言迁入 Rust 单测。 |
| 2026-11-24 | session_store.rs | 写入结果不再静默丢弃（rust-silent-write W1）：transcript 一行连同换行一次 `write_all`，失败 `tracing::warn!`（原先分两次写，第二次失败会留下没换行的半行、下一条粘到同一行）；record.json 为 rename 让路的删除改走 `fs_discard::remove_file_logged`。 |
| 2026-11-17 | agent_registry.rs / detection/（新） | 移除 `AgentDriver`/`required_files` 等旧 SDK 元数据；8 个候选统一本机 CLI；`--version`（3s、hidden、杀进程树）成功才可用；30s TTL + 启动预热；deepseek 仍 unsupported（`dsh` 仅为候选，不因安装/SDK 宣称可用）。 |
| 2026-11-17 | detection/locator.rs（新） | PATH/npm 全局根/包 bin 定位；Windows 只认 `.exe/.cmd/.bat`，不命 POSIX shim；排除 YELI 开发仓任意层 `node_modules` 与自带 `delegation-runtime`（canonical/symlink target），不误伤用户其它项目/全局安装。 |
| 2026-11-17 | briefing.rs（新） | 统一目标/目录/范围/上下文/验收/完成门；`context_excerpt` 与 objective 相同不重复；未执行检查不得写成通过。 |
| 2026-11-17 | sdk_client.rs | `SdkRuntime::resolve` 只取本机 CLI 绝对路径；init `cliPath` 与 runner 执行同一路径；不读 required_files/native vendor；SDK 已剥离、保留 Node。 |
| 2026-11-17 | transcript.rs / session_store.rs | 原生引用增 `background_id` → `native_background_id`；transcript 有界追加（4MB）；`read_transcript` 尾部有界读取，`task`（get/output） 与 Agent 空间同源。 |
| 2026-11-17 | process_manager.rs | spawn 前复核 CLI 存在；`task`（get/output） 运行中返回同源有界进度；重启旧 `in_progress` 改跟踪中断 failed（写明旧进程状态未确认，不宣称已停止）。 |
| 2026-11-17 | open_native.rs | claude auto 用真实 `background_id` → `claude attach <id>`；运行中其它 agent 不伪造 attach/resume；结束后才新终端续历史。 |
| 2026-11-17 | claude_background.mjs / claude.mjs | auto（非 ask）走 `--bg --name --settings -- <prompt>` + `agents/logs/stop`；ask 走 `-p` stream-json 双向 `control_request`，运行中无 attach；`--bg` 刚接线、尚待验证，trust 由用户处理、无 skip。 |
| 2026-11-17 | opencode.mjs / streamcli.mjs / pi.mjs / codex.mjs | 本机 CLI 驱动；OpenCode 原任务 `serve/session` Web pair-token 深链（Basic 不进 URL，live_url 仅内存）；其它 CLI 运行中不假 resume，结束后新终端续历史。 |
| 2026-11-17 | task view / progress | `task` 的 view action 预热已有 Agent 空间窗口，`request_id` 回执 `opened=true` 才确认；实时 store 按原始 seq 有界合并；不增实时导航，view 默认直接打开原生会话。 |
| 2026-11-17 | 取消/关闭生命周期 | 会话 2 正在改为先清理后 result + 有界优雅等待；不写具体秒数，旧 ACP 1s 宽限仅历史。 |
| 2026-11-17 | 文档 | 本表为文档同步；**未新增本轮真机通过/模型结果**，2026-11-14 OpenCode 真机记录仍为历史证据。 |
| 2026-11-14 | 历史（SDK 阶段） | 原 `AgentDriver`(Sdk/Cli) + required_files、SDK bridge、`native_session_id`、open_native 初始推导等旧设计；已被 2026-11-17 本机 CLI 方案取代，仅作历史。 |

### 历史记录（2026-11-14，SDK 阶段原表保留）

| 日期 | 文件 | 变更（历史，不描述当前生产） |
|------|------|------|
| 2026-11-14 | agent_registry.rs（新） | 从 sdk_client.rs 拆出注册表：`AgentDriver`(Sdk/Cli) + 8 个 agent 条目 + `find_cli`（PATH/npm 全局目录解析）+ `validate_agent`。 |
| 2026-11-14 | transcript.rs（新） | 从 process_manager.rs 拆出：`SdkEvent`（Update/Session）、`parse_native_session`、`transcript_event`（ACP 更新→实时记录，含工具入参/出参截断）。 |
| 2026-11-14 | session_store.rs（新） | 委托档案持久化：`SessionStore`（record.json 原子写 + list/get/read_transcript）与 `SessionRecorder`（原生绑定/状态/终态/transcript.jsonl 4MB 上限）。task_id 文件名片段白名单防穿越。 |
| 2026-11-14 | open_native.rs（新） | 原生界面动作推导：opencode `--session`、claude `--resume`、codex `resume`、qoder `--session-id`、trae `resume`、codebuddy `-r`、pi `--session-id`；无 id/非法 id/外部 URL 一律 `kind=none` 或不带 url。 |
| 2026-11-14 | sdk_client.rs | init 消息增 `cliPath`；新增 `session` 消息分支（原生会话上报）；tool 事件携带 `rawOutput`；新增 session/tool_output 转发测试与注册表/init 测试。 |
| 2026-11-14 | process_manager.rs | `ManagedTask` 增 `native_session`（内存态 live_url）与 `recorder`；monitor sink 发 `EVENT_TASK_TRANSCRIPT`/`EVENT_TASK_SESSION` 并落 transcript；终态（含 launch 失败/取消）写档案；新增 `session_record`/`open_native`；`AgentDescriptor` 增 `kind`/`install_hint`。 |
| 2026-11-14 | commands.rs / rpc.rs / acl.rs | 新增 GetRecord/ListRecords/ReadTranscript/OpenNative 四个命令与 ACL（hub+agent-space）。 |
| 2026-11-14 | scripts/delegation-sdk | bridge 增 `session` 通道与 `runner.sessionInfo`；opencode 按 2.2.5 实测修正 `session.text.delta`/`session.tool.*`/`content[]` 兜底并显式 cwd；claude/codex/deepseek 上报原生 session id 与工具输出；新增 streamcli.mjs（qoder/trae/workbuddy）与 pi.mjs（RPC）；resources 生产副本同步逐字节一致。 |
