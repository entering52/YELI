# FN-03 · 运行时与会话循环（yeli-core/runtime + session_loop）

> 模块级文档：[05-运行时与会话循环](../05-运行时与会话循环.md)（含 fork 血缘与抢占时序图）
> 本模块 2026-08 起对齐 codex-rs（`D:\Cache\tex\codex-main\codex-rs`）的 thread/session/rollout 语义，函数注释中标注了对应的 codex 函数。

## 2026-11-23：思考分段与工具调用 id 下传

- `session_loop/types.rs`：`TurnParts.reasoning` 由单个字符串改为 `Vec<ReasoningMark { text, offset, tools_before }>`。`start_reasoning` 总是新开一段；`add_reasoning` 仅在正文长度与工具数都未变化时续写末段，否则新开段，「思考 → 正文 → 再思考」不再合并为一段。落库重建见 FN-02 `chat_history::rebuild_parts_json`。
- `agent_loop.rs`：`dispatch_tool` 新增 `tool_call_id` 参数，并行组与串行两条路径都从 `unique_calls` 取真实 id 传入，再经 `execute_builtin_tool` 的 `tool_call_context` 交给 send_sticker 做表情定位。测试调用（含 `agent_loop/tests/tool_contract.rs`，共 40 处）统一传占位 `"c1"`，均不涉及 send_sticker。
- 同文件：`available_agents` 失败日志直接使用其自带「CLI 检测失败」前缀的错误，不再重复拼前缀；行数维持棘轮登记 6351。

验证（Windows，定向）：`cargo test -p yeli-core runtime::agent_loop --lib` 112 通过（1 忽略），chat_history 16 通过（含 `test_registry_order` 等分段用例），0 warning。

## 2026-11-17：人设与可用执行器

- `turn/persona.rs` 与前端共享 `src/core/persona/default.txt`，用 `legacy-default.txt` 中以独占行 `---` 分隔的历史内置文本精确识别旧默认；空值与任一旧默认升级，自定义内容原样保留。Chat、IM 与汇报回合沿用同一个人设，不把工具纪律变成冷淡的客服身份。
- `turn/tests.rs` 通过真实请求构造分别检查 OpenAI/Anthropic wire：各聊天档位及 IM/汇报的人设仅出现一次，动态时间、world 与记忆仍在动态尾部，不移动稳定缓存前缀。
- `agent_loop.rs` 在非汇报回合读取本机可用 CLI，过滤 `delegate_to_*` 并限制 `task`（`action=create`）的 `adapter`；SDK 文件、历史目录与未安装 CLI 不构成可用证据。普通多步骤任务直接规划/委托，只有明确持续自主目标才用目标提案。

修改记录（2026-11-17，人设专项）：`turn/persona.rs` 识别两版历史内置文本，避免已保存默认阻止升级；`world_state::behavior_hints` 不再用低亲密度要求疏远或用高亲密度改昵称，关系演化数值、数据库与权限不变。回归覆盖历史文本精确匹配、自定义保留、最终双协议请求与高低关系档位。

## 近期互动连续性（2026-11-17）

- `input_history::request_history` 将当前及本次 pending 用户回合 ID 交给 `ContextManager::prompt_history_messages_for_turn` 排除；这些输入由 `build_request` 明确补入。按 ID 而非文本去重，真正重复说同一句话的不同回合仍保留；已消费的 steer 和当前 hook 继续保留其来源语义。
- 新模块 `turn/recent_interactions.rs`：只读现有 `chat_history`，最多扫描最新128行，从中按 session_id + turn_id 配对近30分钟、最多3轮已完成本地用户对话；仅 `normal/ok`，排除当前会话、当前回合、IM、后台汇报、失败/取消/孤立行与分叉副本。用户原话最多240字符、回复最多360字符，带截断标记和距本回合开始的秒数。
- 2026-12-15：除 `chat_history` 成对外，`inject` 同时读取 `float_window::recent_shown_floats(now, 5)`（30 分钟内最近 5 条，排除 sticker），动态区追加 `## 近期主动提醒（浮窗/气泡）`（`- [HH:MM] (style) content`，单条 200 字截断）；即使 `yeli.db` 不存在或无配对聊天也照常注入浮窗区块。
- `inject → load_recent → excerpt` 生成来源明确的 JSON 原文片段，尖括号转义；由 `build_request` 的本地 Normal 分支加入 `system_prompt` 动态尾部。OpenAI/Anthropic 最终协议沿既有背景数据路径装配，不改变稳定人设前缀；不新建表、不写 Anima、不缓存已删除记录，不向 IM/其他主体注入。
- `turn/tests.rs` 覆盖当前消息只发送一次、真实重复保留、三档及双协议的片段注入与非本地回合排除；模块测试覆盖时间、来源、状态、并发配对、删除、分叉去重、Unicode及注入边界。

## 分层总览

```
RuntimeState（app_server.rs，Tauri managed 全局状态）
  └─ ThreadManager（thread.rs）── 线程注册表
       └─ Thread（门面）→ Session（session.rs，submission_loop 任务）
            ├─ ContextManager（context.rs）── in-memory 历史 + token 记账
            ├─ RolloutRecorder（rollout.rs）── JSONL(zst) 审计线
            ├─ GoalEngine / NotificationDrainer / PendingQueue（session_loop）
            └─ run_turn（turn.rs）── 回合生命周期
```

## app_server.rs — RuntimeState（前端入口桥）

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `RuntimeState::init(app)` / `init_with_root(app, data_dir)` | 启动初始化：store root = `app_data_dir/rollouts`；chat_history→rollouts 一次性迁移（`_with_root` 为 MockRuntime 可测变体） | lib.rs setup | `migrate.rs`、`ThreadManager` |
| `ensure_thread_for_session(app, session_id)` | 会话线程查找（活跃直连 / 冷线程 resume），per-session 单飞锁 + double-check 防重复 resume | `submit_user_message`、rpc 会话命令 | `ThreadManager::resume_thread_from_rollout` |
| `find_live_thread(session_id)` | 活跃线程直查（无副作用，不触发 resume）——工具侧寻址用 | `context_fold` 等工具 | — |
| `thread_status_snapshot(session_id)` | 线程状态观测面（运行中回合 + resume mid-turn 线索） | 前端状态查询命令 | `Thread::status_snapshot` |
| `submit_user_message(app, request)` | 用户消息提交（rpc StartChatStream 桥；codex turn/start）；返回 turn_id（= request_id） | rpc.rs | `ensure_thread_for_session` → `start_or_steer_turn` |
| `cancel_turn(app, turn_id)` | 取消回合（rpc CancelChatStream 桥；codex turn/interrupt）；全线程扫描（interrupt 对不持有 turn 的线程是空操作） | rpc.rs | `Thread::interrupt` |
| `push_im_message(...)` | IM 消息提交，返回 turn_id | `im::router`（`TauriRouterHost`；阶段四起前端 `push_im_message` 命令已移除） | 同 submit |
| `RuntimeState::submit_perception(app, template)`（关联函数） | 感知观察回合提交（`perception::snapshot` ProactiveEngine 命中后；该子树详见 [FN-12](12-perception-care.md)）：三道丢弃闸（无本地会话 / 线程冷 / 有运行回合 → 丢弃——绝不拉起线程、不 steer 用户回合）；Perception 回合 = Instruction + 1 轮 60s limits；`start_or_steer_turn` 侧二次复核运行回合（TOCTOU：闸门检查与入队之间用户回合可能已启动，复核命中即丢弃） | env-sampler spawn | `start_or_steer_turn` |
| `current_local_session()` | 最近本地聊天会话 id 只读访问器（spontaneous 自发消息落库归属） | `anima::spontaneous::dispatch` | — |
| `compact(app, session_id)` | 手动压缩（codex thread/compact） | 前端命令 | `compact::run_compact` |
| `goal_confirm` / `goal_confirm_steps` / `goal_lifecycle(op)` | 目标提案确认 / 步骤确认 / 取消·暂停·恢复桥；goal_id 全线程定位（竞态免疫），无持有者且无锚 → 幂等 Ok | session_loop/commands.rs | GoalEngine |
| `try_goal_control(...)` | goal_control 工具入口：self-控制防护（GoalStep 回合禁自行 pause/cancel/skip） | `goal_control.rs` 工具 | GoalEngine + Op 提交 |
| `claim_turn(turn_id, window_label)` | 认领回合：未完成 → live + partial_text；已完成 → retrofill + full_text；跨会话扫描 | 前端 `claim_turn` 命令 | `Session` 认领表 |
| `turn_poll(session_id)` | 拉取会话未认领回合 | 前端轮询 | — |
| `release_claims_for_window(label)` | 窗口销毁释放认领 | lib.rs WindowEvent::Destroyed | `Session::release_claims_for_window` |
| `shutdown_all(app)` | 有界全量关机（2s/thread；外层 ordered_shutdown 3s 总预算） | `ordered_shutdown` | `ThreadManager::shutdown_all_threads_bounded` |
| `fork_session_thread(...)` | fork 会话线程（codex thread/fork）：reference-backed，子线程不复制条目，history_base 指针继承源 rollout 有界前缀 | 前端会话分叉 | `ThreadManager::fork_thread` |

## thread.rs — Thread 与 ThreadManager

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `Thread`（struct） | 线程运行时门面（codex CodexThread）：Session + Op 端 + 事件订阅 + 状态 watch | ThreadManager 注册表 | `Session` |
| `Thread::submit(op)` / `start_or_steer_turn(req)` / `interrupt(turn_id)` | 原始 Op 提交 / start-or-steer 语义 / 回合中断 | RuntimeState、AgentControl | `Session::op_sender`、`steer_input` |
| `Thread::status_snapshot()` | 单次同步观测（粗粒度状态 + 活动回合 + mid-turn 线索） | `thread_status_snapshot` | Session 槽位读取 |
| `Thread::shutdown_and_wait()` | Op::Shutdown → submission_loop 退出 → rollout zstd 收口 | `shutdown_all_threads_bounded` | `RolloutRecorder::shutdown` |
| `Thread::load_history` / `read_thread` / `update_thread_metadata` / `append_rollout_items` / `flush_rollout` / `rollout_path` / `token_usage` | 线程存取面（历史读取、标题更新、rollout 追加/冲刷、用量查询） | 前端线程命令 | `LocalThreadStore` |
| `ThreadManager::start_thread(app, options)` | 启动新线程（建档 → Session::spawn） | `ensure_thread_for_session` | `LocalThreadStore::create_thread` |
| `ThreadManager::resume_thread_from_rollout(app, thread_id, title)` | 冷线程恢复（重放 rollout 重建 ContextManager） | 同上 | `Session::resume` |
| `ThreadManager::fork_thread(app, source_id, options)` | fork：源历史原样拷贝（Interrupted 语义）+ forked_from 血缘 | `fork_session_thread` | `LocalThreadStore::prepare_fork` |
| `ThreadManager::spawn_subagent(app, parent_id, fork_mode, title)` | 子代理派生（fork_mode 决定上下文拷贝范围，默认 LastNTurns(6)） | `AgentControl::spawn_agent` | fork + `Session::spawn` |
| `ThreadManager::shutdown_all_threads_bounded(timeout)` | 并发驱动全部线程关机（FuturesUnordered，总耗时=最慢线程） | `RuntimeState::shutdown_all` | `Thread::shutdown_and_wait` |
| `ThreadManager::archive/unarchive/delete_thread` | 冷线程归档/恢复/删除（不经注册表，直接 store） | 前端线程管理命令 | `LocalThreadStore` |
| `ForkMode` / `ThreadOrigin` / `StartThreadOptions` / `NewThread` | fork 范围（LastNTurns/Reference…）、线程来源（Root/SubAgent/Fork…）、启动参数与产物 | — | — |

## session.rs — Session（submission_loop）

文件布局（2026-12-09 大文件拆分 Step 1 起）：`session.rs` 保留 Session 结构与生命周期、submission_loop / Op 分发 / `start_or_steer` / 中断 / 回滚、心跳泵 `pump`、`start_turn`、`handle_turn_end`，以及子模块共用的 `enqueue_goal_report` / `emit_goal_state` / `save_goal_checkpoint` / `sync_goal_steps_to_todo` / `from_legacy_turn`。Goal 相关两块拆到 `session/` 下（均 `use super::*;`，函数 `pub(super)`，由 `session.rs` 按需 `use`，无转发壳）：

| 子模块 | 内容 |
|--------|------|
| `session/goal_ops.rs` | Goal 用户控制面：`handle_goal_op`（Op::Goal 分发）、`handle_goal_confirm` / `handle_goal_confirm_steps` / `handle_goal_cancel` / `handle_goal_pause` / `handle_goal_resume` / `handle_goal_skip_step`、`preempt_goal_step_for_user`（用户消息抢占）；任务拆解：`spawn_decomposition`、`build_decomposition_request`、`parse_decomposition_steps`、`MAX_DECOMPOSITION_ATTEMPTS` |
| `session/goal_runner.rs` | GoalStep 回合完成与推进：`goal_step_turn_limits`、`repair_turn_timed_out`、`handle_goal_step_completed`、`todo_signal_for_turn_kind`、`classify_step_outcome`、`current_step_todo_status`、`handle_step_result`；stationarity 输入（`hash_tool_sequence`、`non_readonly_tool_names`、`STATIONARITY_READONLY_TOOLS`）；心跳钩子 `maybe_continue_goal` / `maybe_resume_preempted_active` / `maybe_auto_resume_paused_goal` |
| `session/cua_recovery.rs` / `session/listeners.rs` | CUA 目标恢复归属 / 会话监听生命周期（见下） |

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `Session::spawn(app, store, params, initial_history)` | 构建线程运行时并 spawn submission_loop（建档责任在调用方） | `start_thread`/`spawn_subagent` | submission_loop 任务、`run_turn` |
| `Session::resume(app, store, thread_id)` | 从 rollout 恢复：重放历史 + `detect_mid_turn` 判定 | `resume_thread_from_rollout` | `ContextManager::from_stored` |
| `steer_input(request)` / `take_pending_input()` / `has_pending_input()` | steer 注入与 drain（活动回合运行中把输入塞队列，采样边界消费） | `start_or_steer_turn` | `PendingQueue` |
| `record_item(item)` | 条目双写：in-memory 上下文 + rollout 追加 | `run_turn`、compact | `ContextManager::record`、`RolloutRecorder::add_items` |
| `send_event(event)` | 线程事件广播（无订阅者时忽略） | run_turn / compact | app_server 桥 → 前端通知 |
| `request_context_fold(summary)` / `take_context_fold_request()` | 折叠请求置位/取走（context_fold 工具 → turn 循环 should_roll_over 消费；`Option<Option<String>>`：外层有无请求，内层交接摘要） | 工具、turn.rs | `ContextManager` 同名 API |
| `active_turn_snapshot()` / `ends_mid_turn()` / `clear_active_turn()` | 活动回合观测槽：resume mid-turn 检测、关机兜底清槽 | `status_snapshot`、resume | — |
| `cancel_all_turns()` | 关机兜底：取消全部运行中回合 CancelToken | `shutdown_all` | `TurnCancelRegistry` |
| `drainer_empty()` / `queue_empty()` | 空闲判定（emit_idle_if_idle） | submission_loop | — |
| `release_claims_for_window(label)` | 窗口销毁释放该窗口全部认领 | RuntimeState | 认领表 |
| `handle_turn_end(sess, app, running_turn, completion)` | 回合完成收尾（清 token 账、清活动回合槽、retrofill `full_text`、按 source 广播/不广播 `turn://completed`、GoalStep 交 `handle_goal_step_completed`）。**2026-09-19**：新增 `TurnOutcome.warnings` 的**唯一读点**——非空时逐条 `tracing::warn!`。⚠️ 用 `tracing`（落 `%TEMP%/yeli_logs`，**不广播**）而**不是** `emit_log`（后者 `app.emit` 全局广播进前端 Console，不是零行为；`MUTOBS` 已立同款先例）；且**只记录不做判定**（接进 GoalEngine 步骤判定 = 独立决策 D6，未拍板禁止） | submission_loop | `EventStream`、GoalEngine |

| `classify_step_outcome(outcome, todo_signal)`（`session/goal_runner.rs`） | **GoalStep 回合结果 → `StepOutcome` 的分类表**（纯函数，2026-09-25 自 `handle_goal_step_completed` 逐字抽出）。优先级即语义：`turn_error`（有 error **或** 被取消；取消路径无 error 时给固定兜底文案）→ `todo_signal` 的 `failed` → `todo_signal` 的 `completed`（**排在 llm_reported 之前**：显式标记胜过总结措辞）→ `llm_reported`（「无法完成」前缀，error 截 500 **char**）→ Success。`todo_signal=None`（TodoStore 未注册 / 步骤不在快照）= 无信号，**不等于**失败 | `handle_goal_step_completed` | `GoalEngine::step_turn_done` |

### 修改记录（session.rs）

| 日期 | 变更 |
|------|------|
| 2026-12-09 | **大文件拆分 Step 1**：Goal 控制面与任务拆解迁至 `session/goal_ops.rs`（652 行），GoalStep 结果分类、stationarity 输入过滤与三个推进/恢复钩子迁至 `session/goal_runner.rs`（563 行）；`session.rs` 2583 → 1405（`file-size` 基线同步下调，两个新文件 <800 不入基线）。按行整块搬移、零行为改动；搬出的函数改 `pub(super)`，常量保持私有，Session 字段可见性不变（子模块本就可访问父模块私有项）；测试所需函数在 `session.rs` 以 `#[cfg(test)] use` 引入，`tests.rs` / `cua_recovery_tests.rs` 未改。`goal_engine.rs::llm_reported_failure` 注释的消费方指针同步改为 `runtime/session/goal_runner.rs`。 |
| 2026-09-25 | **评审 R6 补测**：本文件此前 `#[test]` 计数为 **0**（同目录 `agent_loop.rs` 112 个），而它是「回合结果 → 目标状态机」的唯一接线层。做法是**先把纯判定抽成函数、再测它**——从 `handle_goal_step_completed` 里逐字搬出 `classify_step_outcome`（形参替 `todo_signal.as_deref()`，**零行为变化**），新增 20 个测试覆盖四块纯逻辑：① 上述分类表的优先级与文案（8 个）；② stationarity 的输入侧（`non_readonly_tool_names` 只读名单**按名字精确匹配**，`fs_read`/`Read` 一律算改动型；`hash_tool_sequence` 与顺序相关、与只读工具多少无关）；③ `parse_decomposition_steps`（```json 与裸 ``` 两种围栏都容错，**围栏前的散文不容错**——直接报「不是合法 JSON」；order/status/id 赋值规则；6 类畸形输出的错误文案必须含可回喂给拆解模型的关键词）；④ `InputQueue`（优先级 + 同优 FIFO、全 0 级时队满**拒绝**而非挤掉一条 goal 汇报（`PRIORITY_GOAL_REPORT == PRIORITY_USER` 的连带后果）、溢出逐出最老非用户项、`cancel_by_turn_id` 命中数与原序保持）。另 pin 住 `from_legacy_turn` 的 Instruction 分支映射。<br>**变异自证（两条都验证过会拦）**：把分类条件降成 `if outcome.cancelled` → `classify_turn_error_beats_every_other_signal` 红；把 `Some("completed")` 改成永不匹配 → `classify_todo_completed_beats_failure_wording` 红。第一轮变异**暴露出我自己的测试缺口**——原先唯一的 turn_error 用例同时置了 `cancelled=true`，于是「有 error 但未被取消」（生产上最常见的一支）从未被真正构造过，已补该形状并写进注释。失败链与 Paused 压栈不在这里重复（`goal_engine.rs` 已有 37 个）。<br>顺带更正一处失效指针：`goal_engine.rs` 的 `llm_reported_failure` 注释仍写「`session_loop/mod.rs` 判定共用」，该模块 2026-08-27 已迁到 `runtime/session.rs`。 |

### session/listeners.rs — 会话监听生命周期

`Session::spawn` → `SessionListeners::register` → 私有任务汇报路由 + `Weak<Session>` 流式监听 → 将守卫移交 `submission_loop`。循环退出先 `shutdown` 注销路由与流式监听、置 running=false、关闭输入接收端，再等待回合/压缩/rollout 收口；future 未 poll 即丢弃或被中止也由 Drop 清理。流式回调仅累积已登记 request_id，不强持 Session，日志在短锁外发射。

修改记录（2026-11-11）：修复跨会话委托串报与会话关闭后的监听保活；`session/listener_tests.rs` 使用真实 mock listen/emit 与回填 join 屏障，覆盖隔离、歧义、旧守卫不误删新注册、D8 用户取消、系统取消/超时、关机、Weak 释放、未 poll/abort。重叠订阅的歧义在该组全部注销前不解除，防另一线程退出后将迟到任务误投给剩余线程；补独立回归。

修改记录（2026-11-12）：任务在采样作用域中绑定真实 `Session.thread_id`，ProcessManager 启动前捕获并跨后台/重试显式保留；IPC 委托只取 RuntimeState 的既有会话根线程映射，不拉起冷线程。`publish_task_status` 是 Rust 私有提交入口，先 await 待办回填，再精确投递到同 session + origin_thread_id 的唯一活跃路由，最后广播展示事件；公开 `task-status` 不能触发 Rust 自动汇报或待办回填。无来源、原线程已关闭或同线程重复注册均不猜测替代线程；用户取消仍静默。待办回填不再依赖会话存活，发布函数返回前完成内存态更新。

边界：任务来源只在本次进程生命周期内保留，不新增跨重启任务恢复、不重放漏报、不自动唤醒冷线程；公开展示事件本身仍不是真实性证明，前端展示真实性加固不在此批。原线程恢复时仅相同逻辑 thread_id 可承接后续事件。

验证（2026-11-12）：Windows core 全量 **2159 通过、0 失败、25 忽略**，协议 **16/16**，前端 **140 文件、1378/1378**，全仓脚本 **254/254**；壳层编译、真实 TS 绑定生成和前端生产构建通过。此前 Git 基线失败已不再复现，本轮未提交、暂存造历史或放宽门禁。新增回归涵盖共享会话精确投递、缺失/跨会话来源、原线程关闭、重复登记、公开事件伪造不能改内部状态、无会话 SQLite 终态回填及创建首帧预绑定；首次两项路由断言因 mock 未建隔离 data 目录混入持久化告警，补齐目录后全部通过。原测试迁移核对无缺失，逐文件格式与 diff 检查通过；未进行真实 ACP/LLM/原生急停、屏幕或键鼠验收。

历史验证（2026-11-11）：最终 Windows core 全量 2144 通过、0 失败、25 忽略，包含重叠线程关闭后的迟到任务回归；壳层 `cargo check -p yeli` 与前端生产构建通过；全量前端 1376 通过、1 失败、1 跳过，唯一失败为 HEAD 缺少错误文案棘轮基线；全量脚本 242 通过、12 失败，均为 Git 历史/跟踪语料基线不足；本次相关事件、载荷、IPC、文件尺寸与静默 I/O 门禁 38/38 通过。未放宽基线或暂存造历史；本批不包含真实 ACP/LLM/桌面操作验收。

## turn.rs — run_turn（回合生命周期，crate 内部）

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `run_turn(sess, app, input, ...)` | **回合主循环**（codex 语义）：pre-sampling 压缩检查 → `build_request` → `run_chat_stream_with_retry` → 工具循环 → post-sampling（context_fold / token 超限 → rollover）→ `persist_after_success` → TurnOutcome | submission_loop | compact、stream、ContextManager、GoalEngine |
| `run_chat_stream_with_retry(...)` | 静默回合重试：retryable 错误（RateLimit/ProviderInternal）退避 1.5s/3s 至多 2 次；汇报回合空回复单次重试；Normal 不重试。**2026-09-17 P1-a：回合级注入 `prepare_turn_context` 在本函数内、retry 循环之外调用一次**（每 Turn 一次，各次尝试克隆的是已注入的请求） | run_turn | `run_chat_stream`、`prepare_turn_context` |
| `turn_input_item` / `record_turn_input` / `record_assistant_reply` / `record_hook_prompt` | 用户/IM 保留 Message；内部 Instruction 与 hook 使用 Custom(runtime_instruction) 归档，回复仍为 assistant。当前回合及 pending 指令按实际 turn_id 标记为有效运行时指令，后续回合标历史数据；不冒充用户偏好 | run_turn | `Session::record_item`、`prompt_history_messages_for_turn` |
| `record_world_state_if_changed(sess, app)` | WorldState 快照 hash 变化才落 rollout（codex record_step_world_state_if_changed） | run_turn | `build_world_core` |
| `UsageProbe` + `record_usage` | 本采样轮 usage 捕获（按 request_id 过滤 Usage 事件）→ 记入 ContextManager（token 驱动 auto-compact 数据源） | run_turn | `ContextManager::record_usage` |
| `build_request(...)` | TurnInput → ChatRequest 映射：历史由 ContextManager 拥有（前端 request.messages 只取末条 user）；provider/workspace/persona/env 取 **TurnContext** 回合快照，采样循环不读全局 ConfigManager。**各分支注入极简 3 节运行准则**（2026-12-06：`build_harness(&AgentMode, &TurnKind)` 两档逐字节相同；`ChatRequest` 用 `req.agent_mode`，`Instruction` 分支（如 Perception/目标步）取 `AgentMode::Full`），位置一律在 **persona 之后、历史之前**（返回 `None` 时不注入——Perception 回合 / 见 [FN-02](02-ai-chat.md)）；时间块 `build_time_block()` 放 `dynamic_tail`，其后依次 `<world>`、`<environment>`、`[meter]`（`meter_message`，仅 Full+Normal / GoalStep；位于历史之后、当前 user 之前） | run_turn | `prompt_history_messages`、TurnContext、`harness_prompt` |
| `persist_after_success(...)` | 回合成功收尾（**2026-09-23 改为两段**）：① 传递 `TurnSource` 给 `turn_persist::persist_successful_turn`，自动提炼仅限 Normal 用户/IM 回合；GoalStep 不调用该管线。~~其余回合保留 Compaction~~ **2026-12-01：该管线内的异步历史压缩块（Compaction）已随 `ai_chat/compaction.rs` 整体删除**，不再有此分支；② **`persist_chat_row(app, request, reply_text, chat_request, status)`** —— 写一行 assistant 到 `chat_history`（`parts` + `turn_id` + `meta`）+ emit `HISTORY_UPDATED`，**不碰 anima**。`status = cancelled ? "cancelled" : "ok"` | run_turn | `turn_persist`、`chat_history::persist_turn_history` |
| `persist_chat_row(...)` / `build_chat_meta(...)` / `chat_meta_json(...)` / `turn_kind_slug(...)` / `failure_chat_status(...)` | 全量记录落库的**唯一入口 + 四个纯函数**（后四个，可单测）：`persist_chat_row` 取 `TurnPartsRegistry::read_clear(turn_id)` 得 parts（先清再判，不落库也不留残留）、经 `input_history::chat_row_source(turn_kind, source)` 得 source（**`Perception` → `None` = 不落库**，其余 IM → `im` / 否则 `local`）、调 `persist_turn_history(..., Some(turn_id), Some(meta))`（返回行 id 供 spontaneous 消费，本调用方忽略）。`build_chat_meta` → `chat_meta_json`：**字段白名单**构造 `{model, provider, provider_name, turn_kind, status}`（不做结构体整体序列化——`ProviderConfig.api_key` 就在手边，整体序列化会把密钥写进对话归档）。`turn_kind_slug`：`TurnKind` → 稳定 snake_case（不用 serde，消掉对命名策略的隐式依赖，未知变体 `"unknown"` 不 panic）。`failure_chat_status(has_partial, cancelled)`：有 partial → `Some("failed"\|"cancelled")`，无内容 → `None`（**不写行**，避免制造空行） | `persist_after_success`（Ok 分支）、`run_turn` 的 **Err 分支**（`has_partial` 时） | `chat_history::persist_turn_history`、`TurnPartsRegistry` |
| `save_goal_checkpoint(sess, app)` | **步骤边界检查点**：GoalStep 每步终态即保存目标快照——崩溃恢复不重跑已完成步骤 | `handle_step_result` | `goal_checkpoint::save_checkpoint` |
| `emit_error_for_turn(...)` | 错误向消费者传递 | run_turn 失败分支 | 事件发射 |

### 修改记录（turn.rs）

| 日期 | 变更 |
|------|------|
| 2026-12-15 | **近期主动提醒注入**：`turn/recent_interactions.rs::inject` 拆出 `load_chat_block` / `append_block` / `render_recent_floats` / `flatten_float_content`；读取 `float_window::recent_shown_floats(now, 5)`，动态区追加 `## 近期主动提醒（浮窗/气泡）`，`yeli.db` 不存在也照常注入；新增 `injects_recent_shown_floats_even_without_yeli_db`。 |
| 2026-11-26 | **感知观察回合的内心笔记不再落 `chat_history`**。此前 `persist_chat_row` 对所有回合一视同仁：`TurnKind::Perception` 的产物（提示词明写「不会被用户看到」）以 assistant/`local` 落库 ⇒ `HISTORY_UPDATED` refetch 后渲染成她的气泡（前端 `fetchHistory` 不读 `meta`，无法区分）；`anima::spontaneous::load_recent_chat` 不按 turn_kind 筛 ⇒ 笔记以「你：…」喂回主动消息生成；压缩源 `load_rows_since` 与全文检索同样把它当已说出口的话。真库实测 3 行（id 11/21/24）。修 = 新纯函数 `turn/input_history.rs::chat_row_source`（穷举 `TurnKind`，新增变体必须表态），原 source 映射一并搬入；异常分支（partial）同走此门。笔记仍在 rollout（带运行时指令标签，模型上下文里语义正确）与 anima。跨会话 `recent_interactions` 早已只收 `turn_kind=normal`，不受影响。本文件 983→982 行。**已在库的旧行不动**（用户数据，另行决定）。 |
| 2026-11-12 | `turn/input_history.rs` 区分用户与内部指令归档；`build_request` 将当前回合及 pending 的 turn_id 传入历史投影，hook/steer 不误标旧指令。配套 Custom 检索保留来源、Unicode 裁片与回归测试。 |
| 2026-11-12 | `run_turn` 在每次采样及工具反馈 future 外绑定真实 Session 线程来源，覆盖内部重试；离开作用域自动清除，TaskBriefing/模型参数不参与来源判定。 |
| 2026-11-11 | `persist_after_success` 传递真实 `TurnSource`，由持久化层限制仅 Normal 用户/IM 自动提炼；非 GoalStep 的压缩与全量历史保持不变。原七项内联测试机械迁至 `turn/tests.rs`，模块路径不变，遵守文件尺寸棘轮。 |
| 2026-11-02 | **`delegated` wire 参数彻底移除（单用户口径收敛，行为收窄分支为不可达代码）**。委托路径已随 IM 加固整体删除后，`push_im_message` 的 `delegated` 参数前端已断源（恒 false）。本批从协议与后端全链路摘除：`runtime/protocol.rs` `TurnInputPayload::ImMessage` 删 `delegated` 字段；`runtime/app_server.rs` `push_im_message` 删参；`runtime/turn.rs` ImMessage 分支删「非机主委托收窄」提示块（`if *delegated` 恒 false）；`session_loop/commands.rs` 命令删 `Option<bool>` 参；前端 `api/im.ts` 删参。同批：IM 会话收敛 `im-owner`（见 [FN-06](06-前端-api-core.md) `OWNER_SESSION_ID`）、亲密度收敛 `local:owner`（router 直调 `anima_relation_interact("local","owner")`，与桌面 `evolve_local_relation` 同一账户；`persist_successful_turn` 的 `evolve_relation` 仅 `TurnSource::UserMessage` ⇒ IM 不会双记）。旧 `im-qq-*`/`im-wechat-*` 会话与旧关系行保留为历史，不迁移不删除。 |
| 2026-10-23 | **模式告知注入 + MCP 能力清单**（真机回归：低档位被问「你有没有电脑控制」答「没有」）。MCP 扩展清单行由 `mcp_policy::mcp_capability_lines(app, workspace)` 构建（**放在 mcp_policy.rs 而非本文件**——与 `format_mcp_list` 同属「模型可见 MCP 清单渲染」）：ConfigManager 启用配置 + 30s TTL 枚举缓存，命中给 server 名 + 工具名样本（≤5 个），miss 只列名**不现场 spawn server**。（2026-12-06 起模式告知文案及其注入条件随三态模式一并删除，各工具边界改写进工具自己的 description。） |
| 2026-09-23 | **「记忆全量记录」改造（落库侧）**（裁决 D6-(a)(d)(d2)）。① **失败/超时回合的 `partial_reply` 落库**：`run_turn` 的 `Err` 分支原样只 `emit_log(warn)`，现在 `has_partial` 时额外落一行 `chat_history`（`meta.status="failed"`，取消则为 `"cancelled"`）——用户**已经在屏幕上看到了**那半句话，不落库即"我看到的和库里存的不是一回事"。**只落全量记录、不写 anima**（语义蒸馏记忆仍只对成功回合写）。无内容则不写行（与既有"空回合不落库"一致）。② **`persist_after_success` 拆两段**：抽出 `persist_chat_row`（只负责"落库 + emit `HISTORY_UPDATED`"，不碰 anima），成功分支 `status = cancelled ? "cancelled" : "ok"` 并**同时传入 `request.turn_id`**。③ **assistant 行补写 `turn_id`**（此前恒 NULL）：顺带修好一处既有静默缺陷——会话分叉的 `through_turn`/`before_turn` 边界条件 `turn_id IS NULL OR ...` 对 assistant 行恒真 ⇒ **分叉会把 T 之后的助手回复也复制进去**。④ **新增 `meta` 归因列**：`build_chat_meta` → `chat_meta_json` **字段白名单** `{model, provider, provider_name, turn_kind, status}`（**严禁写 `provider.api_key`**）经 `persist_turn_history` 的新形参落库；`turn_kind_slug` / `failure_chat_status` 为纯函数（决策表见各自的单测）。⑤ **`persist_turn_history` 签名扩为 `(app, session_id, source, reply_text, parts, turn_id: Option<String>, meta: Option<String>)`**（`chat_history.rs`，INSERT 列清单补 `turn_id`/`meta`，insert 前调 `chat_index::ensure_chat_index_cached`）。⑥ `anima/spontaneous.rs` 的调用点补两个 `None`（贝叶斯反馈游标仍用返回的**精确 rowid**）。验证：`cargo test -p yeli-core` **1620 passed / 0 failed / 20 ignored**（基线 1594 + 26，其中 turn 3）；`cargo check -p yeli --all-targets` 零警告零错误；壳层 85 passed / 0 failed；真机冒烟（生产库副本）确认 `turn_id` 非空、`meta` 为合法 JSON 且无 `api_key`。**已知可见行为变化（交付时需告知）**：失败回合开始出现在 `chat_history` ⇒ 前端 `HISTORY_UPDATED` refetch 后会渲染出那半句回复（此前只在本窗口内存里）；assistant 行开始带 `turn_id` ⇒ 分叉结果改变。 |
| 2026-09-19 | **Phase 3(a) 观测警告接线**（零功能行为）：采样循环结束后、构造 `TurnOutcome` 之前，用本回合的 `tool_calls`（`ToolCallRegistry::read_clear`，即**本回合实际执行过的工具名**，跨全部反馈轮累计）算一次 `runtime::verify::unverified_mutation_warning`，结果填进新增的 `TurnOutcome.warnings`。四个 `TurnOutcome` 构造点：`TurnContext::build` / `build_request` 失败两条早退填 `vec![]`（还没进采样循环，不可能有工具调用）；成功与失败两条主路径填算出的 `warnings`；after-agent hook 中止的 `break` 原样带出（中止的是收束，不改变"改过东西且没验证"这个既成事实）。**唯一读点**是 `handle_turn_end` 的 `tracing::warn!`。 |
| 2026-09-15 | **运行准则分支注入**（`build_request`，配合模块 `ai_chat/harness_prompt.rs`，见 [FN-02](02-ai-chat.md)）。各分支在拼 `system_parts` 时追加一次 `crate::ai_chat::harness_prompt::build_harness(&mode, &turn_kind)`，返回值 `Some(h)` 时 push 为一条 system 消息。**位置一律在 persona 之后**：`ChatRequest` 分支在 `stable_prefix` 完成「动态块分流到 `dynamic_tail`」之后 push（准则随之落在稳定前缀末位）；其余分支在 persona 之后、更具体的 system 段之前。不插到 persona 之前：缓存锚点取稳定区末块，准则在人设之后时不会把锚点挪到人设之前。`TurnKind::Perception` 返回 `None` 不注入；`HiddenReport` / `GoalCompletionReport` 在准则末尾追加 `REPORT_TURN_NOTICE`（只汇报、不发起写操作）。（2026-12-06 起准则改为两档逐字节相同的极简 3 节。） |
| 2026-09-15 | `build_request` 的 `ChatRequest` 分支注释明确写出运行准则的注入位置约束「位于**人设之后**、历史之前」，与 `harness_prompt` 模块文档的分层保证（通道分离：准则是人设之后的独立 system 块）逐字对应——防后续改动把准则挪到人设之前而静默破坏上面 ① 的缓存锚点前提。纯注释，行为无变化。 |

## turn/input_history.rs — 回合来源归档

职责：把外部用户/IM 与内部任务/续跑模板区分存储，沿用 `ResponseItem` 已有形状，不新增 IPC。`turn_input_item` 负责输入分类，三个 `record_*` 函数负责 Session 归档；`request_history` 按回合 ID 排除本次由请求组装器补入的用户消息，防止一次发言双发。

```mermaid
flowchart LR
    Turn[run_turn] --> Input[turn_input_item]
    Input --> User["用户/IM → Message user"]
    Input --> Internal["Instruction → Custom runtime_instruction"]
    Hook[record_hook_prompt] --> Internal
    User --> Store[Session.record_item]
    Internal --> Store
    Reply["record_assistant_reply → Message assistant"] --> Store
    Store --> Context["context 历史投影 / compact / lookup"]
    Context --> Projection["request_history：排除本次补入的用户回合"]
    Projection --> Request["build_request：当前用户消息只补入一次"]
    Recent["recent_interactions：其他本地会话近期原文"] --> Request
```

修改记录（2026-11-12）：来源分类与归档从 turn.rs 收至此处，降低生产文件行数。当前 hook/pending 通过实际 turn_id 投影为有效运行时指令，离开回合后为历史数据；测试在 turn/tests.rs 覆盖真实 `build_request`，包括同回合 pending 已清空后继续采样。旧 user 记录不做文本猜测式迁移。

验证（2026-11-12）：最终 `yeli-core --no-default-features --lib -- --test-threads=1` 为 2171 通过/25 忽略；协议16通过、前端1380通过、脚本254通过，`cargo check -p yeli` 与前端生产构建通过。以上不包含真实模型/ACP结果验收；来源标识浏览器交互因连接不可用停止，真实在途电脑任务急停与L2票据TTL仍未验收。

## agent_loop.rs — Agent Loop（2026-09-17 从 `ai_chat/tool_loop.rs` 迁入 runtime）

> **2026-09-17 迁入**：本模块原为 `ai_chat/tool_loop.rs`（5050 行）。移动方式 = `git mv` + 模块注册 + 调用路径改写（`crate::ai_chat::tool_loop::` → `crate::runtime::agent_loop::`）+ 一处相对导入（`super::types` → `crate::ai_chat::types`）；**函数体逐字未改**，1434 项测试全绿。
> 动因（用户决策）：`runtime/` 里 Thread / Turn / Persistence / App Server 均已就位，**只有 Agent Loop 还在 `ai_chat`**——循环属「回合驱动」，应与其余四块同层。
> ⚠️ 随之推翻本文件顶部旧约定「ai_chat 工具循环 —— 保留不动」（该行已更新）。
> ⚠️ **未变**：`ai_chat/stream.rs` 的 provider 协议与 SSE 解析、`ai_chat/tools/` 的工具实现仍在 `ai_chat`——本次只搬「循环归属」。
> **2026-09-17 A5b（同批）**：`stream.rs::run_chat_stream_inner` 的初始采样段（原 2237-2402，166 行）整段搬入本模块的 `run_agent_loop` —— 循环自此**包含第一轮采样**，`run_chat_stream_inner` 只负责「准备 + 返回文本」。
> 为跨模块调用，`ai_chat::stream` 的 `stream_response_with_emit` 与 `emit_report_text` 由私有改 `pub(crate)`（`build_tool_error_report` 本就是）。
> 验证：**逆向重构比对**（把新函数体的 7 处改写逆向后与原文逐行比对 → 166 行全部还原）+ `cargo test -p yeli-core` 1434/0/20 与基线一致。
> **2026-09-17 A5d（同批）**：回合体 `run_chat_stream_inner`（219 行）整段搬入本模块同名的 `run_turn_body`。至此 **`ai_chat/stream.rs` 只剩传输原语**（provider 协议 / SSE 解析 / 流消费 / 工具结果截断）——回合体与循环都在 runtime。跨模块调用新开 `filter_builtin_tools_for_turn` 的 `pub(crate)`（`prepare_turn_context` 于 A2 已是）。
> **2026-09-17 D8（独立一刀）**：链② 从 `run_agent_loop` 的局部 `Vec<String>` 抽成 `TurnFailureChain`（零行为），并加**现状锁定测试** `test_turn_failure_chain_accumulates_without_reset`——用「中间插一个空批」锁死「只累计不清零」的语义（**已验证会拦**：注入 `self.errors.clear()` 模拟"成功即清零"后测试失败并报出断言）。该分支此前零测试覆盖，而它决定 `GoalEngine` 是否判步骤失败。
> **2026-09-18 D2 观测刀（独立一刀）**：新增 `canonical_targets` / `observe_doom_targets` / `take_doom_target_summary` + `DOOM_TARGET_COUNTS`（与 `DOOM_CALL_COUNTS` **同点清理**）。**零功能行为**，代价是新增 info 级、Console 可见的日志（已显式接受）。完整验收标准与 **D2 产品决策判据**（`E/L/E_only/F` 四表 + 5 条短路规则 + 观测窗口与退出出口）见 [第二层与第三层细化](../../docs/AgentLoop%20归位%20·%20第二层与第三层细化.md) **附录 C.1**。
> **2026-09-19 刀 1（A6 前置，零行为）**：**测试解耦**。抽 `emit_aborted_skips(app, request_id, calls)`（从工具循环的批前取消段逐字搬运，含 2026-08-22 对齐 dsh `appendSkippedToolCall` 的完整理由）；5 个直接调旧循环入口的测试**下沉靶心**——4 个改调 `execute_tool_batch`（其断言本就在批内），1 个改调 `emit_aborted_skips`（靶心是合成结果本身）。**不先做这刀**，下一刀会同时改生产代码与测试 → 红了无法定位。
> **2026-09-19 刀 2（A5c+A6 合一，零行为）**：`run_agent_loop` 内置**单一 `loop {}`**，删除 `execute_tool_loop` / `run_feedback_round` / `ToolLoopOutcome` / `FeedbackOutcome` / `FeedbackRoundParams`——**互递归消除**，循环成为「一个函数里的一处 loop」，取消 emit / Finish emit / 轮次预算 / 失败链判定全部集中。同时抽出 `build_feedback_request`（**纯函数**，消息装配 → 可直接单测）与 `feedback_step`（一次反馈 LLM 步进，**不再递归**：`nested_tools` 交回循环作为下一轮迭代输入）。8 条不变量逐点对照（见提交信息），4 个新锚——其中 **R1**（链② 只投喂首批）与 **R3**（`_tool_router_slot` 覆盖循环）两条**已用变异测试验证会拦**。唯一形式差异：`speaking` 由「每层各 emit」改为循环后按层数**补发**（载荷恒等、原顺序本就内层先于外层且全在最后一轮消费之后 → 线上字节一致）。验证：core **1470/0/20**、壳层 83/0、`--all-targets` 零警告；净 **+434/−362**。
>
> **2026-09-19 刀 3（1b-2b：两个流消费者 → 单一 `model_step`，严格零行为）**：初始采样与反馈轮改走 `ai_chat::stream::model_step`（在 `stream.rs`，见 [FN-02](02-ai-chat.md)），**六维差异逐维参数化、一项都不统一** ⇒ 两侧可观测行为逐字节不变而实现只剩一份。**判据① 达成**：`send_chat_request` 生产调用点 **2 → 1**（在 `model_step` 内），锚 `test_single_send_chat_request_call_site`（**已变异验证会拦**）。本模块的 `consume_feedback_stream` / `FeedbackStreamOutcome` 删除；`feedback_step` 变薄包装并新增 `feedback_step_params`（生产与测试的**单一真相源**）。⚠️ **文档更正**：设计稿 §4.5 原写「合并**不可能**是零行为改动」——该结论**只对"统一语义"的合并成立**，参数化后合并在零行为下完成。⚠️ **顺带修掉一个系统性假锚风险**：`include_str!(x).split("#[cfg(test)]").next()` 在本仓库**是错的**（首次 `#[cfg(test)]` 修饰的是**函数**）——它使本文件有 **10 个生产项**落在切片外，对"不得含 X"式断言会**假绿**；已换用 `prod_src()` + 自检锚 `test_prod_src_actually_truncates`。
>
> **2026-09-19 刀 4（原 P1-c，**行为变更**——修缺陷）**：反馈轮取消顺序 `ChunkFirst` → `CancelFirst`。此前「用户取消」与「同一迭代内流错误」同时发生时**错误出口胜** ⇒ 调用方走 `speaking + Finish("stop")` ⇒ **已取消的回合被按成功收尾并落库**——与本文件取消段注释自述的修复意图（"此前取消被当成功"）相反，那条修复漏了这条路径。锚 `test_feedback_golden_07_cancel_beats_chunk_error` + `test_both_paths_use_cancel_first`（两侧顺序一致性，防"只改一侧"的静默分叉），**两者均已变异验证会拦**。**回退 = 改回单行**。⚠️ 翻转时暴露出一个**测试缺陷**：助手 `fb_run_new` 硬编码的参数副本没跟着改 ⇒ golden 在测一个生产上已不存在的配置**且通过**；已用 `feedback_step_params` 从结构上消除该类漂移。
> ⚠️ **随之更正的两条文档陈述**（详见 [剩余工作清单 §0.2](../../docs/AgentLoop%20归位%20·%20剩余工作清单.md)）：① 「A6 必须先做 1b-2b」**错**——去重是独立质量目标，A6 的充要条件是消除互递归；② 链②「只累计、从不清零」在**当前生产路径上无可观测效果**（`record()` 只有一个调用点、吃首批 errors）→ **D8 前提不成立**（改为"连续"会产出逐字节相同的可观测行为），原计划的 D8 观测刀**已撤销**。
> 本模块同时含**工具分发**（`dispatch_tool` / `execute_builtin_tool` 路由 / MCP 侧助手），与「Runtime 是执行者和约束者」的定位一致；若日后要把分发拆回 `ai_chat`，是另一次独立改动。
> **2026-10-06（修 cua 等有状态 MCP server 跨调用会话丢失）**：`enumerate_mcp_tools` / `run_mcp_tool` / `read_mcp_line` / `extract_mcp_content` / `mcp_cache_key` **迁入新文件** `runtime/mcp_connection.rs`（原址 `pub use` 保留调用路径，`agent_loop.rs` 本节原逐字实现改为 re-export）。起因：cua-driver（电脑操作 MCP）的 `click` 依赖 `get_window_state` 在**同一条连接**内捕获的截图快照，而旧实现是"每次调用 spawn 全新进程 → 一次往返 → 立即 kill"，跨调用必然丢会话。新实现引入 `McpConnectionPool`（managed state，对齐 `orchestrator/acp/frame.rs::AcpTransport` 的 `child`/`io` 分锁思路）按 server name 保活连接，配置指纹变化或进程已死时才重建；任何请求/响应失败都整条驱逐（防半读响应污染下一次调用）。`lib.rs::ordered_shutdown` 第④阶段新增 `mcp_pool.shutdown_all()`。所有依赖这些函数的测试夹具（`agent_loop.rs::mock_app`、`mcp_policy.rs::mock_handle`、`mcp_tool.rs` 的 doc 测试夹具）须注册 `McpConnectionPool`，否则落入"连接池未初始化"分支。`mcp_danger_level` 原地未动，仍在 `agent_loop.rs`。
> **2026-10-06（同日续）：传输层失败自动重试一次 + 测试模块拆文件**。真机实例：cua 对某个 UWP/XAML 窗口做截图时子进程中途自己退出（`get_window_state` 报 `意外关闭 (EOF)`），持久连接下这会让下一次调用直接吃到崩溃，而不是像旧一次性进程模型那样"下一次调用天然是全新进程"。`run_mcp_tool` 拆出 `AttemptOutcome`（`NotOwned`/`TransportError`/`Done`）与 `try_call_once`：`tools/list`/`tools/call` 任一环节遇到 `TransportError`（已被驱逐）→ 立即用全新连接重试一次；业务失败（`Done`，含 isError）**不重试**——连接本身是好的，重试没有意义（真机同一批日志里 `bring_to_front`/`click` 反复报 Windows 拒绝前台激活，这类错误重试多少次结果都一样，不在本次修复范围，是 cua-driver 自身对该窗口类型的限制）。**测试模块因此改为 `#[cfg(test)] pub(crate) mod tests;` 指向 `runtime/mcp_connection/tests.rs`**（对齐 `keyring.rs`/`keyring/tests.rs` 的既有拆分惯例）——`mcp_connection.rs` 若把新测试内联写在同文件会把已登记在 file-size 棘轮上的行数从 926 顶到 1067，直接撞上棘轮"已登记文件只许变小"的硬规则；拆出后 `mcp_connection.rs`（生产代码）591 行、`mcp_connection/tests.rs`（新文件，不破 800 线）475 行。
> **2026-10-22（批 236）：MCP 常驻 reader——空闲期 ping/list_changed 即时处理**。批 233/234 的已知边界是「没有在途请求时，server 发来的行要等下一条请求才被读到」：旧 `request_raw` 独占 stdout 且只在调用期间读。现在每条连接在握手前启动 `runtime/mcp_connection/reader.rs` 的常驻 reader（流上唯一读者）：响应按 `id` 经 oneshot 投递给等待者；无 id 的 `notifications/tools/list_changed` 立即清 `McpToolCache`；`ping` 立即回空 result；其它 server→client 请求回 `-32601`（回写 5s 上限）。`request_raw` 只写 stdin + 等 oneshot，`PendingGuard` 在超时/取消时摘除 waiter，迟到响应按 id 丢弃，不再污染下一次调用（回归锚 `test_late_response_after_timeout_does_not_poison_next_request`）。`call` 锁保留，cua 等有状态 server 看到的调用顺序不变。单连接生命周期移到 `runtime/mcp_connection/conn.rs`（294 行），`mcp_connection.rs` 584→307（file-size 基线 526→307），`protocol.rs` 与 `read_mcp_line` 随旧读取模型删除；4 条 reader 行为测试下沉 `tests/reader.rs`（145 行），`tests.rs` 660 行。红测试：空闲 ping fixture 收到 pong 才写 marker、空闲 list_changed 直接轮询缓存清空，旧实现 `0 passed; 2 failed`。
> **2026-10-22（批 234）：`tools/list_changed` 即时失效枚举缓存**。批 232 已能跳过通知，但通知的 `params` 被丢弃 ⇒ 30s TTL 内仍会注入旧工具表。现在 `Incoming::Notification` 携带 method；`request_raw` 读到 `notifications/tools/list_changed` 时调用 `McpToolCache::clear()`（粗粒度清空，下次枚举经持久连接重拉，代价远小于继续用过期工具表）。只认 list_changed：`notifications/message` 等日志类通知不清缓存，避免话痨 server 让每轮对话都重新枚举。行为测试：先置缓存 → fixture 发 list_changed + message → 断言缓存被清；对照 fixture 只发 message → 断言缓存仍在（防“见通知就清”的过度失效）。父文件 527→526（压缩 `touch`/`is_alive`/`kill` 抵消新增分支），config.rs 1261→1260（同样用既有代码压缩抵消），file-size 基线同步下调。
> **2026-10-22（批 233）：MCP server→client ping 回写 + wire 层拆出 `protocol.rs`**。规范（2025-03-26 §ping）允许双方发 ping，接收方必须尽快回空 result；旧分类器把带 id 的 server ping 当「响应 id 不匹配」并驱逐连接（红原文 `期望 2 实际 777`）。现在 `Incoming` 区分 Response / Notification / Ping：ping 原样回 `{"id": 原 id, "result": {}}` 后继续等本次响应；无 id 的 method 仍跳过（上限 100）；server→client 的其它请求按「客户端未声明 `capabilities`」明确报错。读行与分类移到 `runtime/mcp_connection/protocol.rs`（68 行），父文件 550→527，file-size 基线下调。红测试 `test_request_answers_server_ping` 的 fixture **收到 pong 后**才返回 tools/list（description=`ponged`），证明客户端真的回写了而不是只跳过。测试 fixture 同步下沉 `tests/fixtures.rs`（180 行）：本批在 `tests.rs` 追加用例后其达 813 行、越过未登记文件 800 上限，拆出 server 脚本后 `tests.rs` 639 行。
> **2026-10-22（批 232）：MCP 响应循环容忍 server 主动通知**。持久连接下 server 可随时推送无 id 的 JSON-RPC 通知（`notifications/tools/list_changed`、`notifications/message` 等）；旧实现把任何非匹配行判成「响应 id 不匹配」并驱逐健康连接。红测试 fixture 在响应前发两条通知，红原文 `响应 id 不匹配（期望 2 实际 null）`。现在 `request_raw` 在整体 deadline 内循环读行（每次用剩余时间），`classify_response` 只跳过「有 method 且无 id」的消息，最多 100 条防刷屏空转；解析失败/id 错位仍立即失败并附 stderr 尾巴。`config_fingerprint` 移入 `pool.rs`（父文件 551→550，file-size 基线同步下调）。
> **2026-10-22（批 231）：MCP stderr 持续排空 + 崩溃取证**。MCP server 约定用 stderr 打日志，而管道缓冲区有限；旧实现只在请求失败后读 300ms，握手期写满管道会直接把子进程阻塞在 `write` 上（持久连接下每次重连都卡死）。红测试用 node 同步写 1MB stderr 再进入 stdin 循环，旧实现 10s 握手超时；现在每条连接 spawn 时启动后台任务块读排空（不用 `read_line`——无换行的超长日志会无限攒内存），保留末 20 行/4KB。请求失败时错误消息附最近 5 行 stderr；因 stdout 的 EOF 可能先于 stderr 落盘，`excerpt_settled` 最多等 200ms 收尾——`test_spawn_error_includes_stderr_tail` 钉住“最后一行 fatal 不能丢”。日志 target `mcp_stderr` 已登记进 shell 的 `DEFAULT_LOG_FILTER`（漏登记会被其锚测试拦下）。
> **2026-10-22（批 230）：连接池空闲回收 + 拆出 `mcp_connection/pool.rs`**。动机：持久连接把子进程保活到「崩溃/超时/关机」，夜璃闲置（挂着不聊、过夜）时 cua 等 server 会无限期占资源；改为最后一次请求后闲置 ≥600s 由 janitor 回收，下次调用按需重建（有状态会话只在连续操作里有意义）。`McpConnectionPool` 从 `mcp_connection.rs` 拆到子模块（该文件在 file-size 棘轮上只许缩），核心函数仍在 `mcp_connection.rs`。安全边界：只回收 `Arc::strong_count == 1` 的连接——调用方持有期间（一次最长 30s 的 `tools/call`）绝不 kill。测试：`test_pool_reclaims_idle_connection_and_respawns`（回收后计数器回到 1 = 全新进程）与 `test_pool_does_not_reclaim_connection_held_by_caller`。**真机验证（2026-10-22，批 237 附带）**：cua 最后一次请求后 **655s** 被 janitor 回收（日志 `MCP [cua] 已空闲 655s，回收连接（下次调用按需重建）`，子进程 PID 16488 从任务管理器消失）；下一对话回合按需重建出**新 PID 30400**（父进程仍为 `yeli.exe`），随后有序关机 341ms 完成、cua 无残留。
> **2026-10-22（批 228）：`tools` 白名单升级为执行侧授权边界**。`AttemptOutcome` 增 `BlockedByWhitelist`；`try_call_once` 在确认 server 拥有该工具后、`tools/call` **之前**用 `mcp_policy::mcp_tool_allowed` 二次校验——「没注册所以模型看不到」不构成防护（旧清单、提示注入、模型臆造都能拿到名单外名字）。`Some([])` 在此同样拒绝（fail-closed）。指定 server 与全 server 扫描两条路径都返回明确错误；marker-file 测试证明被拒工具**从未到达 server**。ACP 委托 `mcp_bridge` 无 `tools` 字段、无法执行该边界，已在透传时打 warning（见 [FN-05](05-orchestrator-plugins-shellenv-cross.md)）。**2026-10-22 R1 真机 e2e（批 238）**：本地 OpenAI 兼容 stub 强制模型发出名单外 `list_windows`；真实链路 router miss → registry miss → MCP 兜底 → `try_call_once` 在 18:57:08.450927Z 命中拒绝（`INFO target=MCP`），同文案作为 tool 结果回传（stub 侧核对），UI 显示「已拒绝执行」、回合正常完成、无 `tools/call`。
> **2026-10-22（批 239）：R4 500 轮长任务真机验证**。本地 stub 连续发出 501 次 `get_screen_size`；19:02:21.986Z 日志 `max tool rounds (500) exceeded at r501 (batch of 1 tools) — forcing text-only summary round`，收尾轮清空 tools 并把「已达最大工具轮次上限（500 轮）」写入最后一条工具结果（stub `seq=502` 核对 `toolsLen=-1`/`exhaustNote=true`/`toolMsgCount=501`）。回合 19:02:23.616Z 完成，19:02:23.806Z 压缩 25 行（`chat_history #111-#135`），期间无 WARN/ERROR，UI 折叠为「501 个工具 · get_screen_size」「501步」且未冻结。详见账本 §7.259。
> **2026-10-22（批 240）：降级 warn 的陈旧默认值**。`read_configured_max_rounds` 的告警从硬编码「回退默认 5」改为 `format!` 引用 `MAX_TOOL_ROUNDS`（批 224 起为 500）；同步 `agent_loop.rs`/`session_loop/types.rs` 两处「默认 5」注释与 `stream.rs` M6 历史说明。零行为变更；core 1938/0/25、clippy correctness 0、doc-refs/file-size 8/8。详见账本 §7.260。
> **2026-10-24（工具参数门接线）**：`dispatch_tool` 在 **report 收窄之后、危险/越界/确认门之前**接入 `ai_chat::tools::args_guard::guard_tool_args`（新模块，schema 校验 + 格式修复 + 可行动错误回传，详见 [FN-02](02-ai-chat.md) 同日行）。次序是行为决策：被禁工具先拿终局「禁用」信号（对被禁工具报「修参数」= 诱发无意义重发），非法参数先于弹窗消耗（不烧确认门/越界授权）。参数门错误走既有 Err 路径 → `handle_tool_outcome` 包 `【工具执行失败】\n【参数无效】…` 回传 + 计入 Y13b 失败链。接线有 include_str! 锚钉位置与次序（`args_guard::tests::production_dispatch_wired_to_args_guard`，含 report<guard<danger 次序断言）。首版放函数体首部致 `test_dispatch_tool_report_turn_rejects_unsafe_tools` 红且连锁毒化 29 条（store 锁非重入），已挪正。`agent_loop.rs` 6515 行持平（新接线 3 行由既有空行/注释压缩抵消）。
> **2026-10-24（批 267：执行结果类型化 + 可等待取消）**：新增 `ai_chat/tool_outcome.rs`，`ToolOutcome = Result<String, ToolError>` 把 Execution / Timeout / Cancelled / Skipped 从展示文本中分出；`handle_tool_outcome` 保留 UI/反馈文案，但 Cancelled 不进真实失败追踪与 Y13b。重复调用扇出改看 `outcome.is_err()`，成功正文即使以 `【工具执行失败】` 开头也不再被误判。`CancelToken` 增加 `Notify`，`cancelled()` 先 `Notified::enable()` 再查标志，避免 `notify_waiters` 在检查与注册之间丢通知；串行 dispatch 与滑动窗口在飞 future 都用 `select!` 响应取消，不再等在飞工具自然完成。`dispatch_tool` 的执行授权同时封住 Perception 空名单、Minimal 档按 `minimal` 标记收窄的工具集与 curated `request.tools` 三条边界（2026-12-06 起模式只剩日常 / 工作两档），模型臆造名字不能经内置 fallback 执行。契约测试在 `agent_loop/tests/tool_contract.rs`；取消与文本前缀两条判据均做突变验证。⚠️ 取消只丢弃在飞 Rust future，不强杀已分离 OS 子进程、不回滚副作用；HTTP/SSE 模型请求也不在本批范围。详见账本 §7.282。
> **2026-11-02（修复1：取消协议的悬挂 tool_use 配对，参照 computer-use-demo 5264b72）**：新建 `runtime/cancel_repair.rs`，`emit_synthetic_skip` / `emit_aborted_skips` 自 `agent_loop.rs` 迁入（函数体逐字未改）；新增 `emit_cancel_repair(app, request_id, tool_events)`——为流内取消时已收集未派发的每个 `ToolCall` 合成 cancelled 配对结果（registry 终态化 + `ToolError` 事件）。接线两处、都在 emit `Error(Cancelled)` 之前：① 初始采样出口（`CollectOnly` 下 `stream.rs::model_step` 已 `mark_tool`、前端已见 ToolInput 事件，直接丢弃 `step.tool_calls` 即悬挂）；② 反馈轮出口（`EmitNow` 下 ToolCall 已 emit + 已 mark，`out.tool_calls` 随 break 丢弃即悬挂）。动机：registry 标记永停 running ⇒ `rebuild_parts_json` 把工具轨迹整条滤掉不落库 + 前端条目永久转圈；「取消后立即继续对话」的上下文侧另有结构性防御（`context.rs` `prompt_history_messages` 跳过工具条目，跨回合请求不可能带悬挂 tool_use），本刀是同口径的**事件面**修复。测试 3 条（配对主用例 / 空工具 noop / 随函数迁入的 `emit_aborted_skips` 靶心测试）在 `cancel_repair.rs`。

| 函数/类型                                                                 | 作用                                                                                                                                                                                                              | 上游                                                   | 下游                                                                        |
| --------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- | ------------------------------------------------------------------------- |
| `execute_tool_batch(app, request, calls, cancel)`                      | **单批工具执行**（A1 从工具循环**逐字抽出**的 seam，零行为）：批内去重（同 `name:canonical(args)` 只执行一次，结果扇出至全部重复 id）→ doom 签名累计 → I1 工具名采集 → `agent://state`(tool_calling) + `agent://progress` 事件 → assistant(tool_calls) 消息组装 → 滑动窗口调度（只读并发 / 有状态串行；Y13b 达阈值中断）→ 未执行调用合成 skipped 结果。**不承担控制流**——空调用校验 / 批前批后取消检查 / 轮次预算 / 反馈轮全部留在调用方，故本函数是无 early-return 的直线段 | `run_agent_loop` | `dispatch_tool`、`run_sliding_window_group`、`handle_tool_outcome`、`record_doom_signatures`、`emit_synthetic_skip` |
| `validate_tool_output(name, output)` | **Ok 结果的输出契约校验**（Phase 9；只产 `warn` 日志，**不改结果、不自动重试**——副作用工具盲目重试危险，网络重试归 ToolResultCache 层）。三族契约：① bash/shell 要有 `exit_code:` 头（转后台是 `已转后台`）+ `exit_code=0 但 stderr 非空` 的告警线索；② websearch/webfetch 的 Ok 空输出；③ **媒体生成三工具的信封形状**（2026-09-25 补，此前该形状只有单测守着）：转后台必须 `已转后台\nbackground_task_id: <非空>`，前台必须 `已生成 N 个…` 且 **N>0** 且**存在一整行**以 `[image:`/`[video:` 开头的引用。⚠️ 两个易犯点：**前缀与产出方共用常量**（`media_tools::ENVELOPE_DONE_PREFIX` / `ENVELOPE_BACKGROUNDED_PREFIX`），两侧各写一份字面量必然漂移；**引用行必须按整行判**——信封结尾的提示语里自带一个示意的 `[image:sha256:…]`，用 `contains` 会在引用行真的丢失时假绿（这是变异测试实测出来的，不是推测）。`pub(crate)` 的唯一理由：让产出方拿**真信封**过校验器（正半锚 `media_tools::envelopes_satisfy_the_runtime_output_contract`）+ 反半锚 `malformed_media_envelopes_are_flagged_at_runtime`（对三个工具名各判一遍，防改名后校验臂静默失配） | `handle_tool_outcome`（Ok 分支） | `emit_log("warn", "AI_Tool", …)` |
| `ToolOutcome` / `ToolErrorKind`（`ai_chat/tool_outcome.rs`） | 工具执行的内部类型化结果：Ok 正文或 Execution / Timeout / Cancelled / Skipped；UI 与 provider 反馈仍投影为既有文本，不用正文前缀反推成败。Cancelled 与合成 skipped 不进入真实执行失败计数；`CancelToken` 同文件提供 AtomicBool + Notify 的可等待取消 | `execute_tool_batch`、`run_sliding_window_group`、`handle_tool_outcome` | `BatchOutcome`、反馈轮 |
| `BatchOutcome`（struct）                                                | 单批产出四字段（= 跨切缝存活量的完整清单）：`results`（扇出后与传入 `calls` **逐位对位**，含重复 id 与合成 skipped）/ `tool_errors`（**仅真实** dispatch 失败，Cancelled 与合成 skipped 不计入——Y12/Y13b 阈值语义依赖）/ `assistant_message`（反馈轮拼原生 tool 消息）/ `doom_note`（反馈轮注入最后一条工具结果） | `execute_tool_batch` | `run_agent_loop` 的反馈轮 |
| `build_feedback_request(original, assistant_msg, results, doom_note, round, max_rounds, exhausted)` | **反馈请求构造（纯函数）**（2026-09-19 刀 2 从 `run_feedback_round` 逐字搬出）：克隆 + 落 `round` + 收尾轮清空 `tools` + push assistant(tool_calls) + 逐条 `role="tool"`（末条附「批完成提示 + doom 警告」，或收尾轮指令）。**无 IO** → 可直接单测（`test_build_feedback_request_round_and_exhaustion`） | `run_agent_loop` 单循环 | `ChatRequest` |
| `feedback_step(app, next_request, strategy, cancel, round)` | **一次反馈轮 LLM 步进**（2026-09-19 刀 2 从 `run_feedback_round` 尾部搬出；**2026-09-19 刀 3b 改为薄包装**）：转发到 `model_step`，参数取 `feedback_step_params(round)`。**不再递归**——工具调用交回调用方作为下一轮迭代输入（「消除互递归」的落点）。`Err` 上抛，由调用方降级为「文本记空、结束循环」（Y12 不中断回合）。⚠️ 原形参 `original_request` 已去除：`build_feedback_request` 是 clone 后只改 `round`/`tools`/`messages`，`request_id` 逐字节不变（锚 `test_build_feedback_request_preserves_request_id`） | `run_agent_loop` 单循环 | `model_step` |
| `feedback_step_params(round)` | **反馈轮 `model_step` 参数的单一真相源**（生产与 golden 测试共用）：`EmitNow / EmitAllRaw / KeepPartial / CancelFirst / Some("[feedback] ") / 无文本落点`。⚠️ **存在的理由**：golden 测试必须跑与生产**完全相同**的参数组——刀 4 翻转生产参数后，测试助手里的硬编码副本没跟着改，于是 golden 在测一个**生产上已不存在的配置、而且"通过"**（绿得毫无意义）。收进本函数后结构上不可能再漂移 | `feedback_step`、`fb_run_new`（测试） | `model_step` |
| ~~`consume_feedback_stream`~~ / ~~`FeedbackStreamOutcome`~~ | **已于 2026-09-19 刀 3c 删除**（反馈路径改走 `ai_chat::stream::model_step`）。删前那组「旧 ↔ 新逐字段相同」的差分测试已改写为**逐字节 golden**（`test_feedback_golden_01..08`，见 `agent_loop.rs` 测试模块的 `FB_GOLDEN_*` 常量——其权威性来自删除前的等价性证明，**不是**"新实现跑啥就冻啥"） | — | — |
| `run_agent_loop(app, request, cancel, strategy, full_reply, partial_buf, max_rounds)` | **一个回合的完整「模型 ↔ 工具」循环（单一 `loop {}`，2026-09-19 刀 2 起）**：初始采样（`model_step`，**初始参数组**：`CollectOnly / CollectAndStrip / FailTurn / CancelFirst`）→ **单一循环**（工具轮边界计时 → `execute_tool_batch` → 链② 首轮投喂 → 反馈轮 `build_feedback_request` + `feedback_step` → 以工具调用作为下一轮迭代）→ 收尾 emit。**必须保持的 6 个行为点**：① `Finish("tool_calls")` 在批执行**之前** emit；② 无工具调用 → `Finish("stop")` + idle 后返回；③④ step0 取消与循环中取消都**不 emit Finish**；⑤ 失败≥3 且 `GoalStep` → `Err`；⑥ `full_reply` 累计顺序 = 初始流 → 各轮反馈文本。⚠️ **链② 只投喂首批 errors**——原递归里嵌套层的 errors 被调用方丢弃；改成"每批都喂"会静默放宽 `GoalStep → Err` 判定（锚 `test_single_loop_records_only_first_batch_errors`）。⚠️ `speaking` 事件在循环后按层数**补发**（载荷恒等，与原递归线上字节一致）。⚠️ `_tool_router_slot` 的 Drop 守卫在**调用方** `run_turn_body`，必须跨过本函数的整个 await（锚 `test_tool_router_slot_outlives_loop`）。⚠️ **取消的 emit 责任在调用方**（刀 3b 起消费者只返 `cancelled` 标记）：`Error(Cancelled)` 用 `?` 传播、`idle` 用 `let _ =` 忽略——两者语义不同，勿统一 | `run_turn_body` | `model_step`、`execute_tool_batch`、`build_feedback_request`、`feedback_step`、`emit_aborted_skips`、`emit_report_text` |
| `run_turn_body(app, request, cancel, turn_limits, partial_buf)` | **回合体**（2026-09-17 A5d：从 `ai_chat/stream.rs::run_chat_stream_inner` 逐字搬入，219 行）：准备（api_key 补齐 / strategy / **ToolRouter 组装** / thinking emit）→ `run_agent_loop` → 返回文本。⚠️ `_tool_router_slot` 的 **Drop 守卫必须覆盖全程**（提前 Drop = 工具路由失败，且**测试不变红**——故加了源码扫描锚）；⚠️ **本函数不再注入**——`prepare_turn_context` 自 2026-09-17（P1-a）起由其调用方 `run_chat_stream_with_retry` 在 retry 循环外调用一次（**不要在此加回**，重试会重复注入） | `run_chat_stream` | `filter_builtin_tools_for_turn`、`ToolRouterRegistry`、`run_agent_loop` |
| `TurnFailureChain`（struct，私有） | **回合级工具失败链（链②）**（2026-09-17 D8 从 `run_agent_loop` 的局部 `Vec` 抽出，零行为）。⚠️ **2026-09-19 核实：`record()` 在生产路径上只有一个调用点**——`run_agent_loop` 的单循环**结束之后**，吃**首批** dispatch 失败（嵌套层的 `tool_errors` 被调用方丢弃）。⇒ **其可观测行为 == `首批失败数 >= 3`**；「只累计、不清零」在当前路径**无可观测效果**（每回合只投喂一次），是为将来多次投喂预留的**设计意图**而非现存行为。与链①（`track_tool_failure`，**任一成功即清零**）语义不同、**不得合并**。`record(errors)` 空批返回 false 且不改动累计；**不提供 `clear()`**——「没有这个 API」正是它的语义 | `run_agent_loop` | 模板汇报兜底 + `GoalStep → 回合级 Err` |
| `canonical_targets(tool, args)`（+ 私有 `program_name`） | **D2 观测**：抽出「这次操作作用在哪些目标上」（0..n）。与 `canonical_args` 有意不同——**识别不出返回空**（不 fallback 到原始串）。多目标（`task` 的 `task_ids`）**展开为集合**而非拼复合串（避免分隔符碰撞与长度失控）。`task` 按 action 取 `task_id`/`task_ids`（create/list/view 不映射）；`bash`/`shell` 取程序名（**先剥引号段**——带空格路径否则会取到 `"C:/Program`） | `observe_doom_targets` | — |
| `observe_doom_targets(request_id, calls)` | **D2 观测（零功能行为 + 新增观测日志）**：并列累计 `(tool, target)`，**按批去重**（每批每 target 最多 +1——legacy 也是批内去重后每批 +1，若按调用计数会把"同一响应里对同一文件的多参数调用"误算成循环 = 系统性高估）→ 跨阈值时产出一行 `D2OBS req=… tool=… n=… legacy_reached=… target=…`（**所有跨越都记**，行内含 legacy 侧 → 分子分母同源）。**不参与任何判定**；**不在持锁期 emit**（只返回行，emit 由调用方在锁外做） | `execute_tool_batch` | `canonical_targets`、`DOOM_CALL_COUNTS`（只读快照） |
| `take_doom_target_summary(request_id)` | 回合末取观测汇总 `D2OBS-SUMMARY req=… crossings=N gains=M`（**仅 crossings>0 时存在**——否则每回合都会刷一行 `crossings=0`），由 `runtime/turn.rs` 在 `clear_doom_call_counts` **之前**调用并 emit | `turn.rs` | — |
| `mcp_cache_key(workspace, configs)`                                   | **迁入 `runtime/mcp_connection.rs`**（原址 re-export）。MCP 工具缓存 key（写入方 rpc.rs 与读取方 stream.rs 共用，逐字节一致）——**与连接复用的 `config_fingerprint` 不同口径**：这是 30s TTL 枚举缓存的 key，仍用整配置序列化，连接复用判定另走指纹比对                                                                                                                                                | `enumerate_mcp_tools` 调用点                            | —                                                                         |
| `mcp_danger_level(configs, server)`                                   | MCP 工具按 server 映射危险等级：已知 server → 配置值；未知 → Confirm 兜底（fail-closed）。**未迁移**，仍在 `agent_loop.rs`                                                                                                                                             | 工具注入/dispatch                                        | `DangerLevel`                                                             |
| `McpConnection`（struct，`runtime/mcp_connection/conn.rs`） | **批 236 拆出**：单条保活连接的生命周期——spawn 子进程 → 启动常驻 reader + stderr 排空 → initialize/initialized 握手；`request_raw` 写 stdin 后按 id 等 oneshot（`PendingGuard` 在超时/取消时摘除 waiter，迟到响应被 reader 丢弃）；`call` 锁串行化请求，`child` 锁独立给 kill/is_alive，`closed` 让断流后的新请求快速失败；`Drop` 用 `try_lock + start_kill` 兜底收子进程 | `McpConnectionPool::get_or_spawn` | `reader::spawn`、`stderr::spawn_drain` |
| `McpConnectionPool`（struct，`runtime/mcp_connection/pool.rs`）        | **2026-10-06 新增；2026-10-22 批 230 拆出子模块并加空闲回收**。按 server name 保活的 MCP 连接池（Tauri managed state）：`get_or_spawn` 取或建连接（指纹未变且进程存活则复用，否则 kill 旧的重建）；`evict` 驱逐失败连接；`shutdown_all` 关机路径逐条 kill（走独立 `child` 锁，不等任何正卡着的 `tools/call`）。**空闲回收**：`McpConnection.last_used` 由 `request_raw` 的 `UseGuard` 首尾刷新；首次 `get_or_spawn` 懒启动唯一 janitor，每 60s 清扫「Arc 强引用数 == 1 且空闲 ≥600s」的连接（kill 在 `conns` 锁外）；调用方持有连接期间绝不回收。配置指纹 `config_fingerprint`（对 env 排序防键序漂移）亦在本文件 | `lib.rs` builder `.manage()` / `ordered_shutdown` | `McpConnection`（`conn.rs`：`child`/`stdin`/`pending`/`call`/`closed` + `last_used` + `stderr_tail`） |
| `enumerate_mcp_tools(app, configs, workspace)`                        | **迁入 `runtime/mcp_connection.rs`**（原址 re-export）。枚举全部启用 MCP server 的工具清单（逐 server 容错；核心对话路径不依赖前端预调 GetAllMcpTools）。连接改经 `McpConnectionPool` 取（不再枚举结束后 kill 子进程）                                                                                                                                               | stream.rs 注入段（cache miss 惰性调用）、rpc.rs GetAllMcpTools | `McpConnectionPool`                                                          |
| `reader::spawn`（`runtime/mcp_connection/reader.rs`） | **批 236 新增**：每条连接唯一的常驻 stdout reader（握手前启动）。按 `id` 把响应交给 `pending` 里的 oneshot；无 id 通知中只对 `notifications/tools/list_changed` 清 `McpToolCache`，其余忽略；`ping` 立即回空 result；其它 server→client 请求回 `-32601`（回写上限 5s）。读到 EOF/非法 JSON 时置 `closed` 并在同一把 `pending` 锁内清空 waiter，避免“刚插入就永远等不到”。旧的 `read_mcp_line` / `classify_response` 随“请求内读流”模型一并删除 | 连接 spawn | `pending`、`McpToolCache`、stdin |
| `stderr::spawn_drain` / `excerpt_settled`（`runtime/mcp_connection/stderr.rs`） | **批 231**：spawn 时启动后台任务持续块读排空 stderr（管道写满会阻塞子进程），尾部保留末 20 行/4KB；请求失败时取最近 5 行拼进错误消息，最多等 200ms 让崩溃前的最后一行落盘。日志 target `mcp_stderr`（`DEFAULT_LOG_FILTER` 已登记） | `McpConnection::spawn` / `request_raw` | — |
| `run_mcp_tool(app, configs, tool_name, tool_args, ...)`               | **迁入 `runtime/mcp_connection.rs`**（原址 re-export）。直接执行 MCP 工具：经 `McpConnectionPool` 取（或建）保活连接 → `tools/call`；逐配置尝试直到成功/致命错误。失败（超时/isError/逻辑错误）→ 驱逐该连接防半读响应污染下一次调用。**2026-10-22 起执行侧二次校验 `tools` 白名单**：server 拥有但名单外（含空名单 `Some([])`）⇒ `BlockedByWhitelist`，不落 `tools/call`                                                                                                                                            | `run_agent_loop` 单循环的 MCP 分支                         | `McpConnectionPool`                                                                   |


## turn_context.rs — TurnContext（回合级配置快照）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `TurnContext`（struct） | 回合级 provider/workspace/persona/env 快照（codex StepContext.turn 的 yeli 裁剪）——采样循环不再读全局 ConfigManager，回合内配置恒定 | `build_request`（回合开始时构建） | stream.rs 请求组装 |

## verify.rs — 回合验证观测（Phase 3 a 档，2026-09-19）

> 设计稿 §6.3「三档，只做第一档」。**唯一职责**：产出「本回合有文件改动但没跑过任何验证」这一形态的**文本信号**。

| 函数/常量 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `MUTATION_TOOLS` | 会**改动文件系统**的工具名名单（`write`/`edit`）。⚠️ **与 `ToolMeta.irreversible` 是两个正交维度**，不可互相派生：`irreversible` = "该操作无逆操作"（该集合现为空）；本列 = "该操作会写盘"。拿 `irreversible` 当本列用会**两个方向都错**。对应的 `VERIFICATION_TOOLS` 为 `bash`/`shell` | — | `unverified_mutation_warning` |
| `VERIFICATION_TOOLS` | 视为"做过验证"的工具名（`bash`/`shell`）。有意保守：构建/测试/lint 全要经它们发起，故这是"模型跑过东西"最宽且最可靠的单一信号 | — | 同上 |
| `unverified_mutation_warning(tool_calls) -> Option<String>` | 名单内工具命中 **且** 无验证工具 → `Some(文本)`；否则 `None`。**纯函数**：不读全局状态、不 emit、不写盘 | `turn.rs::run_turn` | `TurnOutcome.warnings` → `handle_turn_end` 的 `tracing::warn!` |

**两条已知偏差（方向均为低估，不是"测到没有问题"）**：① `bash` 的**只读**调用（`git status`）与 `cargo test` 在本模块眼里无区别 → 漏报；② `bash`/`shell` 里的**写**操作不可见 → 漏报。两条同源（都源于"只看工具名、不看参数"），且都朝"少报"——对本档的用途（可观测软信号）是正确取舍：多报会产生噪音并让信号迅速失去价值。要治需解析命令行，而 [FN-02](02-ai-chat.md) 的 `path_gate.rs` 已论证「不对命令行做解析/强制」（两家参照实现都不做，opencode 自标 `advisory only`）。

**覆盖边界**：计的是**执行意图**而非"执行成功"——同批内因连续失败被 `Y13b` 中断的调用**也**登记了。未 `manage` `ToolCallRegistry` 时（mock / 无 goal 路径）登记处安全降级为空集合 → 本模块返回 `None`（**不产出**，而非产出错误信号）。

**⚠️ 这不是验证能力，只是观测**：`warnings` **无任何判定消费方**——不进 `error`/`cancelled` 语义、不进 GoalEngine 的步骤成功判定。后者是**独立产品决策 D6**，未拍板前禁止。设计稿 §6.3 的 b 档（收尾轮前注入提示）与 c 档（无验证拒绝 `Finish` 硬门）**都不做**（c 会把"改一个 typo"也拖进验证流程）。

**接线锚（防静默失效）**：`test_unverified_mutation_warning_wired_exactly_once_in_turn`（调用点被删时 `warnings` 仍会被编译期强制填 `vec![]` → 信号静默死亡且测试照绿，这是本档唯一能静默失效的形态）· `test_warnings_read_point_is_only_handle_turn_end`（读点恰好 2 处且相邻；多出的一处极可能是把 warnings 接进判定 = D6 漂移）· 两个名单的快照守卫 + "名单条目必须存在于 `TOOL_CATALOG`" 的跨源守卫（防工具改名后判定静默失效）+ 两名单不相交守卫 + 本模块零副作用源码自扫描。

## context.rs — ContextManager（in-memory 历史 + token 记账）

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `ContextManager::from_stored(items)` | 从 rollout 全量重放重建当前有效历史：遇 `Compacted` → 历史整体替换为 [Compacted] | `Session::resume` | — |
| `record(item)` | 记录条目（返回值交 rollout 追加） | `Session::record_item` | — |
| `drop_last_n_turns(n)` | 丢弃最近 N 回合（thread_rollback / fork 回滚标记重放共用；按 turn_id 整组移除） | fork/回滚路径 | — |
| `record_usage(in, out)` / `usage()` / `estimated_context_tokens()` | token 记账：优先最近真实 input_tokens，无记录用字符启发（中文 ≈ chars/1.6） | `record_usage`（turn.rs） | auto-compact 判定 |
| `should_compact()` / `auto_compact_threshold()` | pre-sampling 压缩检查（codex token_limit_reached） | `run_pre_sampling_compact` | — |
| `request_context_fold(summary)` / `take_context_fold_request()` | 折叠请求置位/取走（get-and-clear） | 工具 / turn 循环 | — |
| `apply_compaction(compacted)` | 压缩执行方调用：以 CompactedItem 替换全部历史 | `run_compact` | — |
| `prompt_history_messages()` / `prompt_history_messages_for_turn(active_turn_ids)` | Compacted → 摘要，Message → 原文；Custom(runtime_instruction) → 明确来源标签的 user 通道文本（不提升到 system 权限），只有当前回合及该回合已消费的全部 pending turn_id 标记为有效运行时指令，其余为历史数据；沿用窗口上限 | `build_request` | ResponseItem |
| `serialize_for_summary()` / `recent_user_messages()` | 摘要输入保留内部来源标签；压缩保留区只留真正 Message(user)，Custom 内部指令不占用户意图区；完整原文仍在 replacement_history/rollout | `run_compact`、重放/压缩 | — |

修改记录（2026-11-12）：内部任务/续跑模板不再存为用户发言；当前运行时指令与历史数据按 turn_id 区分；run_turn 累计已消费的 steer IDs 到回合结束，pending 清空后的再次续采样仍保持约束有效。历史 token 估计计入 Custom 投影；已有旧 Message 不凭文本猜测或自动迁移。来源标签是模型提示边界，不替代工具执行权限。

## compact.rs — 压缩

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `run_compact(sess, app, reason)` | 执行一次摘要压缩（auto/手动共用；compacting 门控防双摘要嵌套错乱） | `RuntimeState::compact`、auto 路径 | `serialize_for_summary`、`apply_compaction`、`RolloutRecorder` |
| `run_context_fold(sess, app, summary, reason)` | 模型自主折叠：带摘要直接以交接摘要落盘 Compacted，无摘要则重置干净窗口；两条路径零 LLM 调用，当前条目整体搬入 replacement_history 归档，原始记录不丢（rollout 审计线） | pre-sampling / mid-turn 消费 | 同上 |
| `run_pre_sampling_compact(sess, app)` | pre-sampling 窗口管理：① 先回填模型真实上下文窗口（未识别模型保守回落 128k，防窗口高估延迟压缩）；② 模型自主折叠请求（context_fold）优先；③ 否则 token 超阈值 → 摘要压缩再采样 | `run_turn` | 上两者 |
| `run_auto_compact(sess, app)` | MidTurn auto-compact（codex ContextLimit）：采样后超限且需继续时压缩再续循环 | `run_turn` | `run_compact` |
| `lookup_history(store, thread_id, keyword, max_hits)` / `history_fragment` | 压缩后跨 rollout 检索原文，包含 Custom 内部指令；关键词字节位置按 Unicode lowercase 映回原文字符再裁片，固定来源标签在裁片后添加，长中文不返回空片段、来源不会被剪掉 | `memory` 回忆工具（原文检索） | `RolloutLineReader` |

修改记录（2026-11-12）：压缩提示要求保留来源、不把任务或 AI 结果解释成用户偏好/产物验收；内部模板原文仍可检索但带来源标签。回归覆盖短/长英文、长中文与 lowercase 扩展字符，不调用真实模型。

## rollout.rs — rollout 记录器

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `RolloutFileName::render/parse`、`rollout_id_from_path`、`find_rollout_path_by_rollout_id` | 文件名编解码与按 id 定位（多命中取字典序最大=最新） | resume/fork/lookup | — |
| `RolloutRecorder::create(path)` / `create_seeded(path, seed)` | 创建（或追加）rollout 文件并启动 writer 线程；seed 版供 reference-fork 段续号（追加打开时补齐撕裂尾行） | `Session::spawn/resume`、fork | writer 线程 |
| `RolloutRecorder::add_items(items)` / `flush` / `shutdown` | 追加（坏行静默跳过）/ 冲刷 / 关闭并 zstd 压缩 | `Session::record_item`、关机 | — |
| `read_session_meta_line(path)` | 只读首行 SessionMeta（lineage 解析/引用扫描，不载全文件） | thread_store、血缘解析 | — |
| `archive_rollout(path, root)` | 移入 archived_sessions 并压缩 | `archive_thread` | — |
| `RolloutLineReader::open/read_all` | 透明读 .jsonl / .jsonl.zst（坏行跳过） | `load_history`、`lookup_history` | — |

## thread_store.rs — LocalThreadStore

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `StoredThread` / `StoredThreadHistory` / `CreateThreadParams` 等参数族 | 线程持久化模型与建档/追加/读取参数 | ThreadManager | SQLite + rollout 文件 |
| `ThreadStore`（trait）/ `LocalThreadStore` | 本地文件 + SQLite 实现（codex LocalThreadStore）；Clone 廉价（共享 writer 通道） | ThreadManager、RuntimeState | `RolloutRecorder`、`SessionMeta` |
| `ForkBoundary` / `ForkBoundarySpec` / `PrepareForkParams` / `PreparedFork` | fork 边界（Latest / ThroughTurn / BeforeTurn）与 reference-backed 准备产物（history_base 指针 + 续号基线） | `fork_thread` | `RolloutRecorder::create_seeded` |

## history.rs — 历史数据模型

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ResponseItem`（`message`/`as_message`/`runtime_instruction`/`as_runtime_instruction`） | 消息/推理/工具/Custom 条目；内部指令复用已有 Custom(name=runtime_instruction, value=原文)，as_message 只认真实 Message。摘要/WorldState/事件属于外层 RolloutItem | turn、context、compact | `RolloutItem` |
| `SessionMeta` / `RolloutLine` / `HistoryPosition` | rollout 首行元数据（含 forked_from 血缘）、带 ordinal 的行、位置标记 | thread_store | — |
| `CompactedItem` / `WorldStateItem` | 压缩产物（摘要 + replacement_history）、世界状态快照条目 | compact、world_state | — |
| `detect_mid_turn(items)` | 最后一条用户输入或 Custom 内部指令之后无收束事件即判 mid-turn；保留内部任务的崩溃/分叉恢复语义，TurnInterrupted 仍为收束边界 | `Session::resume` | — |

修改记录（2026-11-12）：复用 Custom 记录内部来源（无新增 wire 变体）；历史/当前指令投影明确区分，mid-turn 不因来源分类而丢失内部回合。旧文件不迁移；用户 Message 兼容原形状。
| `ThreadRolledBackEvent` / `TurnInterruptedEvent` / `ArchivedEvent` | 线程事件载荷 | thread.rs | 前端通知翻译 |

## tool_router.rs — 工具动态注册表

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ToolRouter::register(route)` | 动态注册：重名返回 false（先注册者胜——MCP 多 server 同名工具确定性去重） | `run_chat_stream` 组装段 | — |
| `route(name)` / `remove(name)` | dispatch 查找 / 移除（暴露策略翻转场景） | `run_agent_loop` | — |
| `model_visible_specs()` | 模型可见 spec 集（Direct 暴露子集，请求注入侧唯一取用口） | stream.rs 注入 | — |
| `deferred_namespaces()` | Deferred 工具命名空间索引（namespace → description；未来 tool-search 挂载缝） | 注入侧 | — |
| `register_builtin` / `register_mcp` / `register_plugin` / `register_dynamic` | 四类注册面（内置/MCP（带 server 命名空间）/插件/动态执行器） | stream.rs 组装段 | `ToolExecutor` |
| `ToolRouterRegistry::insert(request_id, router)` → `ToolRouterSlot` | 按 request_id 登记路由表，返回 Drop 自动摘除的守卫（请求作用域生命周期） | `run_chat_stream` | `run_agent_loop` / `dispatch_tool`（按 request_id 取回） |

## hooks.rs — 回合钩子

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `TurnHook`（trait）+ `TurnHookRegistry` | stop / after-agent 插入点 | — | — |
| `run_stop_hooks(ctx)` | 顺序执行全部钩子后聚合：should_stop = any(stop)；should_block = !stop && any(block)；stop 压倒 block | `run_turn` 结束判定 | 续跑 prompt 注入 |
| `run_after_agent_hooks(ctx)` | 任一返回 true 即中止回合（返回中止方 hook 名） | `run_turn` | — |
| `PluginTurnHookBridge` | 插件总线桥接钩子（经 manager 查当前订阅插件——插件启停无需操作注册表；Manager 未装配时直通） | 注册表常驻 | plugins 模块 |

## agent_control.rs — 子代理控制

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `AgentControl::spawn_agent(app, parent_id, name, instruction, fork_mode)` | 派生子代理：fork 父历史（默认 LastNTurns(6) 瘦身）+ 指令回合 + 完成监视 | `task`（`action=create`）工具（spawn 子代理路径） | `ThreadManager::spawn_subagent` |
| `send_input` / `send_inter_agent_communication` | 向子代理发指令（start_or_steer）/ 线程间通信 | 委托循环 | `Thread` |
| `interrupt_agent` / `get_status` / `list_agents` / `agent_metadata` / `agent_id_for_name` | 中断 / 状态 / 列举 / 元数据 / 按名寻址 | task_* 工具、前端 | `ThreadManager` |

## session_loop/commands.rs — Tauri 命令层

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `claim_turn` / `turn_poll` / `goal_confirm` / `goal_confirm_steps` / `goal_cancel` / `goal_pause` / `goal_resume` | 前端命令薄封装，全部转发 `RuntimeState` 对应方法（阶段四：`push_im_message` 前端命令已移除，IM 消息由 Rust `ImRouter` 直投） | rpc.rs / invoke | `RuntimeState` |

## session_loop/goal_engine.rs — 目标引擎

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `GoalEngine::confirm_goal(...)` | 目标确认：有活跃/暂停目标时压栈（Preempted）；终态目标不压栈直接让位 | `RuntimeState::goal_confirm` | — |
| `validate_steps` / `apply_decomposition` / `confirm_steps` | 拆解三段：校验（1..=30 步非空）→ 暂存 pending_steps → 确认写 plan（重编辑时重置 sidecar） | `goal_confirm_steps` | TodoStore（Actor 负责） |
| `next_turn_spec()` | 构造下一次 GoalStep 回合（优先级：pending_retry > pending_repair > 下一步骤） | submission_loop 泵 | `run_turn` |
| `step_turn_done(outcome)` | 步骤回合完成状态转移（成功/失败/修复/重试） | run_turn 收尾 | — |
| `fingerprint(tool, error)` / `record_tool_sequence(...)` | 失败指纹（工具名+错误规范化 hash）；工具序列指纹停滞检测：同指纹连续 4 次停 / 8 次提醒 / 16 次硬停 | agent_loop 回报 | 停滞防护 |
| `pause` / `resume` / `cancel` / `skip_step` | 目标生命周期操作 | goal_lifecycle / goal_control | — |
| `resume_preempted_active()` | 双 lane 抢占恢复：用户消息抢占的目标（仍在 active 槽）→ 用户回合结束后自动恢复 Running 重跑被中断步骤 | 用户回合结束泵 | — |
| `auto_resume_paused()` | 自动恢复最近暂停的 Preempted 目标（栈顶优先；UserPaused/FailureBlocked 不恢复；P0 门控：仅无 active 目标时） | 空闲泵 | TodoStore plan 重建 |

## embodiment/gui — CUA（电脑操作）Phase 0（2026-11-02 新）

> 电脑操作最小闭环：**原子四步**（取 UIA 控件树 → 决策 → 执行 → 回读确认）+
> **免确认 + 急停 / 接管门** + 写死拒绝面。设计文档
> `docs/CUA电脑操作接入设计.md`；账本 §7.295。2026-12-14 权限放开：默认开启（显式 `false` 关闭）、
> 无白名单/内置拒绝/全屏/密码框拦截，仅保留安全桌面、用户 `blocked_apps`、物理键鼠抢权与 Ctrl+Alt+F12 急停；
> 坐标点击仅作控件树不可用时的兜底（显式标记低可靠度 `ActionPath::CoordinateFallback`）。
> UIA COM 调用全部藏在 `provider.rs` 的 trait 后面（`UiProvider`/`StepDecider`/
> `ActionExecutor`/`IdleProbe`/`AuthorizationProbe`），测试用假实现，
> 真实 Windows 实现只在 `uia.rs`（全仓唯一使用 `windows` crate 的文件）。

| 文件 | 作用 |
|------|------|
| `model.rs` | 领域类型：`UiTree`/`UiNode`（含 `is_fullscreen`/`secure_desktop` 旗标）、`GuiAction` 八原语、`ActionPath`（reliability 分级）、`RefusalReason` 五变体；动作不再映射 Confirm |
| `provider.rs` | 五个 trait 抽象 + `CuaRuntimeDeps` 装配束；无 `ApprovalGate` / 确认结果类型。授权探测每周期重读 |
| `refs.rs` | `RefTable` 元素绑定三重校验（存在 + hwnd + pid + TTL；`now` 注入可测） |
| `safety.rs` | 权限放开后的拒绝面：仅安全桌面（物理层不可注入）+ 用户 `blocked_apps`；`evaluate_action` 直接放行；`validate_coordinate`（控件 rect ∪ 窗口 rect）；`ActionBudget`（默认上限 200）；`takeover_triggered`（0.3s 物理键鼠抢权） |
| `step.rs` | `run_atomic_step` 原子循环 + `EmergencyStop`（AtomicBool）+ `PhaseCheckpoint`。每个周期重新取树（不依赖历史快照）；回读 fail-closed（有文本期望读不到 = 失败，防幻觉完成） |
| `goal_hook.rs` | `drive_goal`：把 CUA 步骤桥接进**真实 GoalEngine**（next_turn_spec / step_turn_done 回合协议）；接管/授权撤销 → `engine.pause`，恢复后**重新取树不重放历史动作**；同指纹熔断照常生效 |
| `uia.rs` | Windows 真实实现：`UiaSession`（IUIAutomation 取树/rect+name 跨树定位/ValuePattern 读值）、`WindowsActionExecutor`（Pattern 主路 → SendInput 坐标兜底）、`WinIdleProbe`（GetLastInputInfo）。**COM Drop 顺序坑**：结构体字段反序 Drop，`_com`（CoUninitialize 守卫）必须声明在最后，否则退出时 0xC0000005 |
| `action.rs` | SendInput 注入底层（focus_window 前台锁时序、RegisterHotKey 急停热键注册、make_unicode_input） |

沙箱（夜间安全约束）：`tests/cua_uia_sandbox.rs`（纯 COM 实例化，不碰窗口）、
`src/bin/cua_focus_sandbox.rs`（前台窗口观察，`--i-consent` 才执行 SetForegroundWindow）。

### 修改记录（embodiment/gui）

| 日期 | 变更 |
|------|------|
| 2026-12-14 | **CUA 权限全面放开（Step 2）**：`embodiment.gui.enabled` 缺省改为 `true`（`desktop_task` / `goal_hook` / `cua_goal` 同步）；`GuiPolicy::default` 的 `max_actions_per_task` 20 → 200；`evaluate_target` 移除白名单/内置拒绝进程/全屏拦截，仅保留安全桌面与用户 `blocked_apps`；`evaluate_action` 移除密码框拦截直接放行；`RefusalReason` 删除 `NotWhitelisted`/`BuiltInRefused`/`PasswordField`/`FullscreenWindow` 四变体；保留物理键鼠抢权（0.3s）与 `EmergencyStop`（Ctrl+Alt+F12）。 |
| 2026-11-10 | **电脑控制无弹窗回退（用户裁决，恢复 2026-10-06 CUA MCP 免门原则）**：删除 `popup_gate.rs` 与 `ApprovalGate`/`Approval`/批准基线整链，`run_atomic_step` 在拒绝面后直接做急停/接管复核并执行，不再发射 `tool://confirm-required`；生产 idle 恢复 `WinIdleProbe`。`desktop_task` 目录与定义同时改 `Safe`，任务入口也不弹窗。保留总开关、白名单/黑名单、写死拒绝面、预算、回读、急停与接管；其它工具确认门不受影响。 |
| 2026-11-02 | **新建**（CUA Phase 0 批，账本 §7.295）：上表 8 文件 + 2 沙箱；新依赖 `windows` 0.61（唯一理由：windows-sys 0.59 的 Win32_UI_Accessibility 无 IUIAutomation COM 接口，使用面限于 uia.rs）。测试：定向 41/0（safety 11 + refs 5 + step 9 + goal_hook 5 + uia 2 等）+ 全量 lib 2048/0/24i + 沙箱 A 1/0。**Phase 0 桩位**：StepDecider 生产实现（LLM 决策）、ApprovalGate 的 UI 通道、Hotkey/Scroll/LaunchApp 原语、session actor 接线均未落——见账本 §7.295「没做没验的」。 |
| 2026-11-03 | **真机三轮修复**（realtest3/4/5，账本 §7.299–§7.301）：**A** 批准点击冻结接管基线（不重置输入空闲计时器，不放宽接管门）；**B** 弹窗等待期宿主窗置顶夺焦点、不动目标窗前台归属；**I** 热键注册结果回传时序修正 + 消息泵常驻 + 失败警告/设置面警示 + 触发时广播 `cua://emergency`；**J** 前台锁校验有界轮询等 z 序稳定；**K** 急停触发后清内部闩锁（语义 = 杀当前目标，不毒化子系统）；**Q** Type 回读改注入前快照 + 保留性校验 + fail-closed + 证据行；**P** replace 显式语义（默认追加）；**E** Hotkey 组合键注入落地；**F** focus_window 等前台归属真正切换。行为锁：全量 lib 2134 通过（realtest3 后读数）。 |

## session_loop/pending_queue.rs — 待处理队列

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `PendingQueue::enqueue(input)` | 按优先级 + FIFO 入队；同 dedup_key 5s 窗口内**替换**旧槽（同任务多终态以最后为准）；上限 50 满时按 `enqueued_at` 逐出最老**非用户**项（用户消息永不丢弃；全满拒绝并 warn） | `steer_input`、drainer | — |
| `pop_front()` / `peek_front()` / `has_user_message()` | 弹出/窥探最高优先级项；用户消息（priority 0）存在性（优先调度判定） | submission_loop | — |
| `cancel_by_turn_id` / `cancel_by_dedup_key` | 按回合/按委托 task_id 取消（移除并清去重记录） | 取消路径 | — |

## session_loop/notification_drainer.rs — 委托终态接收

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `register_route(app, session_id, thread_id, running, wake_sender)` | 注册私有投递路由，持 drainer/输入端而不持 Session；UUID token 守卫 Drop 只删除自己的登记。路由与关闭共用短锁 | `SessionListeners::register` | `NotificationRegistration` |
| `publish_task_status(app, payload)` | Rust 内部入口：终态先 await `apply_terminal_status`，再 D8 过滤和精确来源投递，锁外日志与公开展示事件；不监听公开事件作为状态指令 | ProcessManager 四条状态出口、media/video 终态 | TodoStore、`NotificationRoutes::deliver`、`EVENT_TASK_STATUS` |
| `NotificationRoutes::deliver(payload)` / `accept_task_status(payload)` | 只接受同 session + 原始 thread_id 的唯一活跃路由；缺失/重复/关闭不重定向。保留模板、5s 去重、50 条上限与非阻塞 Pump | 私有发布入口 | `build_turn_input` |
| `next()` / `is_empty()` / `len()` | 心跳泵弹出已合成隐藏回合 / 空闲判定 | submission_loop | — |
| `cancel_by_turn_id(turn_id)` | 取消队列中已合成未开始的隐藏回合 | 取消路径 | — |
| `build_turn_input(payload)` | 终态模板合成隐藏回合 TurnInput（用户主动取消/非终态 → None） | `accept_task_status` | — |

> **2026-10-18 修改记录**：新增「委托终态 → TodoStore 主动回填」（本文件 `apply_terminal_status`，
> 最初由 `register_listener` 回调 spawn 调用，2026-11-12 改由私有发布入口 await，不再依赖监听存活）。动因：交付信任 eval 基线里 `delegate-create-file` /
> `delegate-two-tasks` 的文件已交付、终态事件 `completed`，但**任务项停在 `in_progress`** ——
> 惰性回填只在模型调 `task` 的 get/output action 时触发，后台汇报回合经常只 `read` 产物文件。
> 口径：只处理终态；只把 `in_progress` 推向终态（不覆盖用户手改的 completed/cancelled/failed）；
> output 仅在为空时写入。单测：本文件 `terminal_status_*`（4 条）。函数放在本文件而非
> `task_tools.rs` 是**尺寸棘轮**要求（后者已登记 1175 行，只许变小）。

### media/video.rs — 既有后台任务来源衔接

`spawn_background` 在分离 future 前捕获 `task_origin`，随后显式传入 `notify_terminal` → await `publish_task_status`；完成/失败/取消沿用已有语义，不新增生成能力。修改记录（2026-11-12）：后台终态不再依赖公开事件回注，也不在后台重新猜会话线程；原内联测试机械迁入 `media/video/tests.rs`，新增无网络终态测试证明进入其他 scope 也不会改写原来源。未测试供应商生成服务。

## session_loop/goal_checkpoint.rs — 目标检查点（崩溃恢复）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `GoalCheckpoint`（含 `version`、`cua_step_ids`） | v2 只持久化 CUA 步骤归属，不保存可重放计划、窗口或预算；旧检查点仅用 UUID 对应的 `cua-<前8位>-<正整数>` 确定标记识别。未来版本显式忽略并 warn | — | save/load、`cua_ownership` |
| `save_checkpoint` / `load_checkpoint` | 原子落盘（tmp + rename，重试退避）/ 启动恢复（损坏仅 warn 不阻断）；恢复时 in_progress **与 failed** 步骤一并回退 pending（failed 镜像不再长期滞留、可重试） | `save_goal_checkpoint`（步骤边界）、启动恢复 | — |

### 修改记录（2026-11-11）

检查点加载 → `Session.restored_cua_goal` 保留归属 → `session/cua_recovery.rs` 在确认、恢复、跳步及步骤调度前检查：缺少专用计划的 CUA 保持 `Paused/FailureBlocked`，只能取消后重新下发，不降级为普通 LLM 回合。两处保存入口共用 `goal_checkpoint_snapshot`，再次保存/重启不丢归属；全步骤完成仍恢复为终态。普通目标恢复语义不变。新增 `session/cua_recovery_tests.rs` 覆盖两次重启、首次保存、恢复旁路与终态，原会话测试迁至 `session/tests.rs`。

`cua_goal::desktop_safety_status` → 壳层 `cua_emergency_status` → Agent Space 安全面板；仅返回总开关、真实热键注册状态与已登记目标的进程名，不返回窗口标题。缺 hub 或未注册均不可用；`desktop_task` 先登记再提交目标 Op，提交失败撤销登记；终态先注销再广播，确保事件回读不滞后一拍；`cua_goal/tests.rs` 和 `cua_goal/acl_gate_tests.rs` 承接状态与既有 ACL 回归。Windows core 全量回归 2126 通过、0 失败、25 忽略，包含首次状态事件已登记、取消事件已注销及重启禁止恢复的行为断言；不等同于真实键鼠或急停验收。

## session_loop/types.rs — 回合辅助设施

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `TurnInput` / `TurnOutcome` / `TurnLimits` / `TurnSource` | 回合输入（source: UserMessage/ImMessage/GoalStep/HiddenReport…）、产出、限额（max_rounds/max_duration/task_wait_exempt）。**2026-09-19**：`TurnOutcome` 新增 `warnings: Vec<String>`（Phase 3 a 档观测，见 `verify.rs` 节）——**本结构无 `#[ts(export)]`、无 `Serialize`** ⇒ 不跨 IPC、前端零改动；唯一读点是 `handle_turn_end` 的 `tracing::warn!` | 全循环 | — |
| `PausableTimer` | 可暂停计时器（`task` 的 wait action 等待期间冻结；有效经过 ≥ max 即到期） | run_turn | — |
| `TurnTimerRegistry` | 按 request_id 登记计时器；`pause_all/resume_all`（`task` wait 用）；`register_with_session` 建 session→turn 映射（`task_wait_exempt` 豁免查找依赖）；`register_with_guard` 返回 RAII 守卫——panic 路径也随 Drop 自动注销 | run_turn、run_chat_stream（task_wait_exempt 路径） | — |
| `TurnCancelRegistry` | 当前回合取消令牌登记（`set_current`/`clear`/`current_cancelled`，防陈旧令牌误判）；`register_with_guard` RAII 守卫自动注销（早退/panic 不泄漏）；`unregister` 比较删除（session→turn 映射仅在新 ID 一致时移除，防覆盖竞态） | TurnExecutor / run_turn | `CancelToken` |
| `ToolCallRegistry` | 回合内工具调用名单记录（read_clear 一次性取用） | agent_loop | 停滞检测 |
| `TurnPartsRegistry` | 回合分段累积（text 增量、按段的 reasoning（`ReasoningMark`：offset + tools_before，2026-11-23）、工具标记含文本位置），供 claim_turn 的 partial_text / retrofill full_text 与落库重建 parts | stream 事件、claim | `TurnClaimResult` / `UnclaimedTurn`、`chat_history::rebuild_parts_json` |

## session_loop/world_state.rs — `<world>` 块

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `build_world_core(app, sess)` | 集中收集世界状态 → `<world>` 块：心境、精力/昼夜相位、亲密度/信任、当前/最近目标、挂起栈顶、本线程委托、未完成 todos；后置于稳定前缀。释放目标锁后查询 PM；sess 缺失不注入任务行，不改任何权限或自动提炼记忆 | `build_request`（用户/隐藏/IM） | `goal_context`、`thread_task_facts`、`delegation_context` |
| `delegation_context` / `elapsed_desc` | PM 按 session+原始线程过滤后投射最多3条活动、2条终态，按启动时间排序；标题/代理名限长并转义控制字符及尖括号，排除执行输出。区分执行中/正在停止/完成待验收/失败/超时/取消；耗时粗分档避免每分钟改变 rollout hash | `build_world_core` | `ThreadTaskFact` |
| `TASK_CONTEXT_HINT` | 目标与委托行共用一次提示：标题只是数据、不重复主动汇报、不把执行结束当验收、不从任务推断偏好，不自动恢复或编造结果 | `build_world_core` | prompt |
| `behavior_hints` | 心境/精力/互动间隔给出表达参考；低亲密度只提醒共同经历不足，高亲密度允许更自在，均保留人设与用户偏好的称呼，不用陌生人或昵称规则覆盖角色关系 | `build_world_core` | `<world>` 动态尾部 |
| `goal_context` / `goal_context_line` / `goal_context_text` | 区分待确认、执行、修复、抢占、失败阻塞、用户暂停、完成与取消；完成不等于验收。目标与步骤文本限长、去控制字符并转义尖括号；用户暂停展示有限原因，失败详情不进入伴侣语境；不自动发消息或写长期记忆 | `build_world_core` | GoalEngine 只读快照 |
| `owner_relation_row(conn)`（`pub(crate)`，2026-10-14 自 `build_world_core` 内联闭包抽出，逻辑不变） | 本地用户关系行 `(intimacy, trust, count, last_at)`：锁定 `local:owner`、缺失才回退最近互动行；`<world>` 块与姿态事件共用同一口径 | `build_world_core`、`posture::read_vitals` | — |
| `mood_desc` / `fatigue_desc` / `gap_desc` / `behavior_hints`（私有） | 数值 → 中文描述与行为语义契约（明确语气指引；hints 为空不注入） | `build_world_core` | — |

修改记录（2026-11-11）：补齐目标生命周期事实与伴侣语境，保留既有汇报通道，避免重复主动通知和任务日志污染。

修改记录（2026-11-12）：`build_world_core` → PM `thread_task_facts` → `delegation_context` 补齐本线程委托事实；不跨会话/线程取任务、不读结果正文、不新增主动通知。快照限于 PM 当前内存表，清理/重启后不重建，锁竞争时跳过该源而非阻塞对话。回归覆盖同 session 双线程、不绑定任务、空任务会话、终态状态区分及文本/条数上限；不代表真实 ACP/模型验收。

## session_loop/posture.rs — 姿态事件（2026-10-14 新，`anima://posture`）

> 心境 → Live2D 姿态层的数据源。**复用 `<world>` 已有数据、不重算**：心境 = `AnimaState.mood.current()`，疲劳 = `anima::rhythm::fatigue`，亲密度 = `world_state::owner_relation_row`。5s 采样；变化超阈值（0.03）立即发、否则 15s 心跳（让后开的 hub/桌宠窗口 ≤15s 拿到状态），**绝不逐帧**。可取消（`anima_running`，与 dreamer/spontaneous 同一退出条件）。lib.rs 一行接线（与 `spawn_spontaneous` 同段，净 0 行以守 file-size 棘轮）。

| 函数/类型 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `compute_payload(mood, fatigue, intimacy)`（纯） | 钳制 + 量化到 0.01；无关系行亲密度取中性 0.5；NaN 一律中性；energy = 1 − 疲劳 | `sample` | — |
| `should_emit(last, now, since)`（纯） | 首拍必发 / 任一量变化 ≥ `POSTURE_EPSILON` / 心跳到期 | `spawn_posture_emitter` | — |
| `read_vitals(conn, now)`（`pub(crate)`） | spawn_blocking 内读 `(fatigue, intimacy)` | `sample` | `rhythm::fatigue`、`owner_relation_row` |
| `spawn_posture_emitter(app, running)` | 5s interval 循环：采样 → `should_emit` → emit `EVENT_ANIMA_POSTURE`（`PosturePayload`，ts-rs 导出，`events.rs`） | `src-tauri/src/lib.rs` setup | 前端 `live2d/posture-feed.ts` |

### 修改记录（posture.rs）

| 日期 | 变更 |
|------|------|
| 2026-10-14 | **新建**：姿态事件广播（4 条单测：量化/钳制/NaN、首拍·变化·心跳判据、`read_vitals` 复用 `owner_relation_row` 且本地 owner 优先于更近互动的 IM 行）。`world_state.rs` 抽出 `owner_relation_row`（行为不变，`<world>` 既有测试照过）。|

## runtime/migrate.rs — 一次性迁移

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| 迁移入口 | chat_history 表 → rollouts 文件的一次性迁移（init 时幂等判定） | `RuntimeState::init` | `LocalThreadStore` |

## protocol.rs — 内部协议类型

| 类型 | 作用 |
|------|------|
| `Op`（enum） | submission_loop 的操作指令（UserInput/Interrupt/Shutdown/Goal/Pump…） |
| `GoalOp` / `TurnInputPayload` / `TurnInputRequest` / `TurnInputMode` / `TurnInputSubmission` | 目标操作、回合输入信封、start/steer 语义与提交结果 |
| `InterAgentMessage` / `InterAgentKind` | 线程间通信消息 |
| `ThreadStatus` / `ActiveTurnSnapshot` / `ThreadStatusSnapshot` / `ThreadEvent` | 线程状态与事件广播模型 |

## 修改记录（批 265 · 死代码清理，2026-10-23）

| 日期 | 文件 | 变更 |
|------|------|------|
| 2026-11-24 | media/video.rs / runtime/agent_loop.rs / session_loop/{posture,world_state,perception/snapshot}.rs / lib.rs | 夜间去重（行为不变）：`media/video.rs` 本地 `now_secs`（与 `history::now_secs` 函数体逐字相同，批 265 时在册未合）删除并改 `use crate::runtime::history::now_secs`；其余文件各 1 处内联 `SystemTime::now()…as_secs()/as_millis() as i64` 改调 `runtime::history::now_secs()` / `now_ms()`（`unwrap_or_default` 与 `map(..).unwrap_or(0)` 两种写法在 `Err` 时都得 0，等价）。`u64` 口径（process_manager / world_state 的 ms 计时 / git_history）与测试里的 `.unwrap()` 写法未动。 |
| 2026-11-24 | history.rs 消费方（goal_engine.rs / embodiment/gui/decider.rs / ai_chat/tools/ask_tools.rs / media/error.rs） | 夜间去重（行为不变）：四处各自实现的「按字符截断、超长附 `…`」副本（`goal_engine::truncate_summary`、`ask_tools::truncate`、`media::error::clip`、`decider::truncate_for_log` 的函数体）改为复用 `runtime::history::truncate_str`（前三处以 `use … as 旧名` 保持调用点不变，decider 保留 120 字符封装）。 |
| 2026-10-23 | types.rs | 删除 5 个 `#[deprecated]` 方法（`TurnTimerRegistry::{pause_all, resume_all}`、`TurnCancelRegistry::{set_current, clear, current_cancelled}`）——全仓零调用，连同属性与注释整块删除；`__test_current__` 键随之消失。行数 777→731。 |
| 2026-10-23 | session.rs / turn_context.rs / context.rs / rollout.rs / pending_queue.rs / notification_drainer.rs | 批 265 只删可证零引用代码：`UnclaimedTurnRecord.claimed_at`（只写不读）、`Session::drainer_empty`（零调用）；`TurnContext.source` / `created_at_ms`（只写不读，去 struct 级 `#[allow(dead_code)]`）；`ContextManager::with_context_window`（零调用）；`RolloutRecorder::join_writer` 及仅它读取的 `join_handle`；`PRIORITY_GOAL_STEP` / `PRIORITY_PERCEPTION`（零引用）；`NotificationDrainer.listener_id`（只写不读，`app.listen` 返回值改 `let _ =`，EventId drop 本就不 unlisten）。session.rs 行数 2888 → 2878。 |
| 2026-10-23 | history.rs / agent_control.rs（session.rs 不变） | 小 helper 收口（批 265 减法官重构）：`history.rs` 新增 `pub(crate) fn now_secs`（全 crate 唯一 epoch 秒取法）与 `pub(crate) fn truncate_str`（唯一带 `…` 截断实现，放此处以打断 `compaction ↔ turn_persist` 模块环）；`now_ms` 的规范源统一落在 `history.rs`：`agent_control.rs`、`session.rs`、`compaction.rs` 的本地副本全部删除并改用 `runtime::history::now_ms`（终审补齐——此前只合并了 agent_control 一处）；`media/video.rs` 的单行 `now_secs` 因写法不同保留在册。`spontaneous.rs` 生产循环里最后一处直接 `SystemTime` 读取也改用 `now_secs()`。行数：history 465→483 / agent_control 414→407 / session 2878→2870 / compaction 1201→1194 / spontaneous 1127→1124。 |

## 修改记录（批 281 · CUA Phase 1 接线，2026-11-03）

| 文件 | 变更 |
|------|------|
| runtime/turn_begin.rs | 新增（176 行）：`start_turn` 簿记从 session.rs 抽出为 `begin_turn`（+ run_turn_guarded + `TurnSpawner` 闭包注入），LLM 回合与 CUA 步骤回合**共用同一簿记**（回合 token 表、active_turn 观测槽、完成通知） |
| runtime/cua_goal.rs | 新增（788 行）：`CuaPlanRegistry`（goal_id→计划，managed state）+ `CuaEmergencyHub`（Ctrl+Alt+F12 热键急停）+ `verdict_for` 纯函数（结果映射唯一差异：**用户弹窗拒绝 → pause(UserPaused) 可恢复，不烧 3 连败熔断**；热键 → CancelGoal；撤销授权 → 挂起）+ `start_cua_step_turn`（每回合**局部 EmergencyStop**——抢占令牌只杀当前注入窗口 + cancel token/热键 hub 两路 watcher + `spawn_blocking run_atomic_step`，GoalEngine 锁只在短临界区持有） |
| runtime/session.rs | 2870→2806（簿记外移）：`RunningTurn`/`TurnCompletion`/`emit_goal_state`/`enqueue_goal_report`/`save_goal_checkpoint`/`sync_goal_steps_to_todo` pub(crate) 化供 CUA 回合共用；`maybe_continue_goal` 加 CUA 分支（`is_cua_step` → `start_cua_step_turn`），goal 元组扩为 `(goal_id, session_id, step_id)` |
| lib.rs（setup） | `cua_goal::install(&handle, true)` 挂启动：急停热键 + 计划注册表常驻（净行数 0） |
| 下一批在册 | `register_cua_plan` 生产入口（agent 建 CUA 目标工具）+ LLM StepDecider 换掉 PendingLlmDecider 占位 + 真机端到端三连验 |

坑（防复发）：tauri `listen` 回调是 `Fn`，oneshot Sender（`send(self)`）移不进去——测试桥用 `std::sync::mpsc`；`EmergencyStop` 构造统一 `EmergencyStop::shared()`（无 `new()`）。详见账本 §7.296。

## 修改记录（批 283–286 · CUA 真机修复轮 + 拆引信，2026-11-03）

| 文件 | 变更 |
|------|------|
| runtime/session.rs | **H（realtest3）**：Repair 回合 300s 硬墙钟（`goal_step_turn_limits` 纯函数，task_wait_exempt=false），超时降级——目标置 FailureBlocked 可恢复挂起并释放队列，绝不无限等待；**N（realtest4）**：`todo_signal_for_turn_kind`——Repair 回合不采信 TodoStore 过期 failed 信号（那是上一次失败写的，不是本回合产出） |
| runtime/app_server.rs | **G（realtest3/4）**：`resolve_short_goal_id`（≥4 位前缀唯一命中解析 / 多命中歧义拒绝 / 完整 id 优先）+ 引擎扫描跨线程唯一 + 「目标不存在」报错附带目标 id vs 步骤 id 指引 |
| session_loop/goal_engine.rs | **G**：计划校验拒步骤 id 重复（共用 id 会让失败步骤无法推进） |
| ai_chat/turn_persist.rs | **M（realtest4）**：turn 分析 max_tokens 700 → 2048（思考型模型推理段吃光 700 → 文本段为空） |
| ai_chat/tools/todo.rs + todo_tests.rs | **G 展示层**：步骤完整 id 展示替换 8 位截断（cua-bc89-1 / cua-bc89-2 截断后同显 cua-bc89，AI 误读「共用 id」） |
| src-tauri/src/lib.rs + capabilities/settings.json + build.rs | **I/R**：`cua_emergency_status` 命令（设置面「急停不可用」警示）+ capability 放行 + AppManifest 登记（build.rs 一道 realtest5 漏改，收口批门禁抓出补齐） |
| config.rs + perception/blockers.rs | **拆引信批（§7.298）**：TEST_STORE_LOCK 中毒绕过（into_inner + POISONED 标志 + 回归测试）+ 生产 save_lock 统一入口 `lock_save`（绕毒必警一次）+ `pin_detect_live`（cfg(test) pin 注入点，并发计数保护）——七处真机敏感测试 pin 非全屏，真机全屏/放映/会议不再误红 |

坑（防复发）：急停热键旧实现注册结果在 RegisterHotKey 完成前回传 + 消息泵触发一次即退出（二次急停失效）；前台窗口校验须等 z 序稳定（弹窗刚关闭时前台归属未落定）；PowerShell `Get-Content -Raw`+`Set-Content` 无 `-Encoding UTF8` 会把中文文件按 ANSI 重写损坏。详见账本 §7.299–§7.302。
