# FN-15 自我进化：Harness² 递归自我改进（skill_evolution）

> 覆盖：`src-tauri/crates/yeli-core/src/skill_evolution.rs` 与子模块 `skill_evolution/{rsi,library,prompts,llm,signals,auto,offer,tests}.rs`，
> 前端 `src/composables/useEvolution.ts` 与 `src/views/AgentSpaceView.vue`「自我进化 · 待审提案」区块；工具 `evolution_decide`（`ai_chat/tools/mod.rs`）。
> 方法来源：Harness²《Recursive Agent Harnessing for an Open World》（Google，`docs/harness2-main/`，Apache-2.0）。

## 职责

在**不改模型权重、不改代码、不改人设**的前提下，改进夜璃的执行 harness（= 技能清单 `skills.list`）。
证据有两个来源（harvest）：委托任务的终结记录，以及夜璃**自身回合**里的工具失败 / 被用户拒绝（见下「自身回合信号」）；
每一轮做一步 Harness² 递归，终稿只进 staging，**用户采纳才生效**。循环由 `auto.rs` 自动跑；采纳可在面板点，也可以由她在聊天里问、主人回答后照办（`offer.rs`）。

## 自动运行（`skill_evolution/auto.rs`，2026-11-27）

`install` 里 `auto::spawn`：启动 5 分钟后开始，每 10 分钟检查一次；`due()` 四个条件同时满足才调 `evolution_run_cycle`（与面板按钮同一个命令）：
`evolution.auto.enabled`（默认开，暂无 UI）、未消费证据 ≥ 3、距上次**自动尝试** ≥ 24h（`{appData}/evolution_auto.json`，跨重启；先记再跑，失败也等 24h）、
主人不在用电脑（锁屏或空闲 ≥ 5 分钟；感知关闭拿不到数据时视为满足）。

## 在聊天里问采纳（`skill_evolution/offer.rs` + 工具 `evolution_decide`，2026-11-27）

- 注入点：`runtime/turn/recent_interactions.rs::inject` 的同一道门之后（本地主人的普通消息回合），纯粹档不注入（零工具，问了无法照办）。往动态区追加一块「## 待主人决定的技能提案」，提案以 JSON 数据给出（`<` `>` 转义）。
- `pick`：正在问的那条优先；否则距上次开问 ≥ 6h 才开一条新的。每注入一次 `SkillProposal.offered += 1`（落盘），满 3 次（问 1 + 等回答 2）不再提，面板照样可处理。
- 确定性闸 `check_decidable`：`offered < 2`（提问的那一回合，主人还没看到问题）工具一律拒绝；问过之后主人至少又发了一条消息才放行。
- `evolution_decide {id, decision: adopt|discard}`：Safe + 闲聊集（主人的回答即确认，不再弹窗），走与面板同一个 `evolution_adopt` / `evolution_discard`（采纳前照样备份技能清单）。

## 自身回合信号（`skill_evolution/signals.rs`，2026-11-25）

旁听 `agent://stream`（agent_loop 已全局广播），**不改** `session.rs` / `agent_loop.rs`（两者都在 file-size 棘轮里）。
挂接点是 `lib.rs` 启动装配里的 `skill_evolution::install(app, evo)`（替换原 `app.manage(evo)`，行数不变）。

| 流事件 | 处理 |
|---|---|
| `ToolCall` | 记入最近 16 个回合的调用摘要（每回合 ≤ 8 条，参数截 120 字），只用来写证据的「目标」栏 |
| `ToolError` 含「用户取消」/ `tool call skipped` | 忽略（用户主动取消、批次中断合成的结果，不是 harness 的问题） |
| `ToolError` 含「被用户拒绝」/「用户拒绝」 | `user_rejected` |
| 其余 `ToolError` | `tool_failed` |

同一回合（request_id）的信号并入同一条记录：`task_id = turn:<前 12 位>`、`agent = yeli`，错误行带 `[失败]`/`[拒绝]` 前缀、最多 6 条；
同回合里出现过拒绝 ⇒ 整条按 `user_rejected`。记录被某轮消费后同回合再来的信号开新记录。
流里没有可靠的回合结束事件（`Finish` 变体从不发射）⇒ 只做「按回合合并」，不跟生命周期。
**不采集**模型调用级错误（鉴权 / 限流 / 网络 / 配额）：那是基础设施，改技能修不了。
已知局限：流事件里没有用户原话，证据的「目标」只有本回合的工具调用序列；文本增量先做子串预筛再解析。

## 一轮循环（`evolution_run_cycle` → `run_cycle_inner` → `rsi::run_step`）

```
harvest（未消费的 ≥3 条委托任务记录，最多 20 条）
  │
  ├─► 提案 inv1（INV：怎么干活） ─► 探针 inv1 ─┐
  ├─► 提案 dom1（DOM：懂什么）  ─► 探针 dom1 ─┼─► 合成 agg1 ─► 探针 agg1 ─► 反思 ─► 改进库
  └─► 探针 base（当前 harness）──────────────┘          │
                                                         └─► gate ─► staging ─► 用户 adopt / discard ─► 回写改进库 status
```

| 步骤 | 对应 Harness² | 夜璃实现 |
|---|---|---|
| 提案 INV / DOM | `prompts.propose` + `recursion._run_stage` | `rsi::run_stage`：JSON 编辑（create/update，≤2 条）或 KEEP_BASE；**门控拒绝 ⇒ 原因回灌重答一次**（`STAGE_ATTEMPTS=2`），仍不合格退回当前 harness |
| 探针 | `adapter.execute`（真实重跑） | **只写行动计划**（`prompts::probe`）。harness 与基线相同 ⇒ 复用基线探针，记 cached |
| 合成 | `prompts.aggregate` | MERGE / ADOPT ONE / KEEP_BASE；notes 每行 `kept|revised|dropped -> 编辑 -> 证据` |
| 预算账 | `ledger.py`：R=4k、P=3k | `rsi::Ledger`（k=1 ⇒ 4 次探针、3 次改进会话；反思记在账外），不成立只 warn 并随报告回传 `ledgerError` |
| 选择 | `selection.py` 盲选 LLM | **用户**：adopt / discard |
| 反思 + 改进库 | `prompts.experience` + `library.py` | `skill_evolution/library.rs`：编辑行（helped/hurt/no observed effect/confounded）+ 至多一条经验（cue/lesson/evidence/confidence）；**只有 confounded / 无效果行支撑的经验被确定性丢弃**；`{appData}/evolution_library.json`，最多 60 条，渲染给下一轮最多 8 条（已采纳优先） |

模型调用次数：一轮约 6–8 次（INV、DOM、合成各 1–2 次，探针 2–4 次，反思 1 次）。

## 与原版的诚实差异

1. **探针不是执行证据。** 委托任务有副作用、依赖真实 CLI 与工作区，无法离线重跑；探针让模型在候选 harness 下为
   同一任务写计划，合成比较「计划在基线失败的那一步有没有改变」。这是对比式探针的廉价近似 ⇒ 终稿必须经用户采纳。
2. **k 固定为 1**（一次并行递归 = 一次顺序递归）。提高 k 只会线性加 LLM 成本，而证据面（委托任务）本身就窄。
3. **可编辑面只有技能清单**：原版 8 类组件（系统提示词/护栏/记忆/工具说明/子 agent/技能/脚本/插件）中只开放「技能」，
   人设与系统提示词按 YELI.md 架构铁律不进可编辑面。

## 函数关系

| 函数 | 作用 | 上游 | 下游 |
|---|---|---|---|
| `record_harvest` | 委托任务终结 → harvest（`consumed_at=None`） | `process_manager.rs` 监控终结 | `EvolutionStore::persist` |
| `install` | manage `EvolutionStore` + `signals::listen` + `auto::spawn` | `lib.rs` 启动装配 | — |
| `auto::{due, tick}` | 自动运行判定（纯函数）/ 每 10 分钟一次的检查 | `auto::spawn` | `evolution_run_cycle` |
| `offer::{pick, render, inject}` | 选待问提案 / 注入文本 / 写进本回合动态区并计 `offered` | `recent_interactions::inject` | `EvolutionStore::persist` |
| `offer::execute_decide_tool` | `evolution_decide` 执行器：参数校验 → `check_decidable` → adopt / discard | `tools::execute_builtin_tool` | `evolution_adopt` / `evolution_discard` |
| `signals::{parse, classify, merge}` | 流事件 → 信号 → 按回合并入 harvest（纯函数） | `signals::listen` 的回调 | `EvolutionStore::persist` |
| `evolution_run_cycle`（命令） | 跑一轮，写 `last_report`，发 `evolution://changed` | `useEvolution.runCycle` | `run_cycle_inner` |
| `run_cycle_inner(app, llm)` | 防并发（`running` CAS）、取未消费证据、读 harness 与改进库、调 `rsi::run_step`、入 staging、标记消费、写库 | 命令 / 测试（注入假模型） | `rsi::run_step`、`library::Library` |
| `rsi::run_step` | 一步 Propose–Probe–Compose + 反思 | `run_cycle_inner` | `run_stage`、`probe`、`prompts::*`、`gate_proposal` |
| `gate_proposal` | 确定性门控：schema/长度/置信度≥0.55/重名/去重/redact | `rsi::run_stage` | — |
| `evolution_adopt` / `evolution_discard` | 备份→写技能 / 放弃；回写改进库 status | 前端、`evolution_decide` | `EvolutionStore::mark_library` |
| `llm::ProviderLlm` | 生产 LLM（OpenAI 兼容 + Anthropic） | `run_cycle_inner` | `ai_chat::provider` |

## 持久化文件（`{appData}`）

`evolution_harvest.json`（新增可选字段 `consumedAt`，旧文件照常读）、`skill_staging.json`（提案新增 `offered`，缺省 0）、`evolution_library.json`、`evolution_auto.json`（`lastRunAt`）、`skill_backups/skills_<ms>.json`。

## 测试

`skill_evolution/tests.rs`：门控 9 条、改进库 3 条、管线 6 条（脚本化假模型 `ScriptedLlm`：合并 INV 编辑且预算恒等、门控拒绝后重答、KEEP_BASE 复用基线探针、只有 confounded 时不写经验、全部调用失败报错）、mock app 端到端 2 条（staging / 证据消费 / 改进库 / adopt 与 discard 回写）、自身回合信号 5 条（真实信封序列化解析、取消不算、同回合合并与拒绝优先、调用缓存有界、mock app 里 emit 流事件 → 三个回合够跑一轮）。`feature_verify.rs::evolution_harvest_cycle_and_adopt` 不变。

## 修改记录

| 日期 | 说明 |
|---|---|
| 2026-11-27 | **自动运行 + 聊天里问采纳**。此前循环只能在面板手点 ⇒ 从没跑过（真机 `evolution_library.json` 不存在，harvest 1 条）。新增 `auto.rs`（四条件自动跑）、`offer.rs`（注入一条待问提案 + `offered` 确定性闸）与工具 `evolution_decide`（Safe + 闲聊集）；`SkillProposal.offered`（`serde(default)`）、`EvolutionStore.last_offer_start`。工具登记：`tools/mod.rs` 内联测试先整块迁至 `tools/tests.rs`（1555 → 1184），快照 51→52 / 49→50 / 闲聊集 10→11，巡检用例在 `tool_sweep_body.rs`。新增测试 7 条。 |
| 2026-11-25 | 证据源扩到夜璃自身回合：新增 `signals.rs` 旁听 `agent://stream` 的 ToolCall / ToolError，工具失败与被用户拒绝按回合并入 harvest；`install` 取代 lib.rs 的 `app.manage(evo)`；证据不足文案与 AgentSpaceView 空态文案同步。 |
| 2026-11-24 | 新建。mine 由单次 LLM 反思换为 Harness² 一步递归 + 改进库；顺带修三处旧缺陷：`CycleReport.accepted` 曾返回 staging 总数（改为本轮数）、harvest 永不消费导致同批证据反复喂给 LLM（新增 `consumedAt`）、保留原描述的 update 会被「与自身重复」拒绝；循环加并发保护；证据不足文案说明目前只采集委托任务。内联测试迁至 `skill_evolution/tests.rs`，主文件 964 → 730 行（掉出 file-size 棘轮登记表）。 |
