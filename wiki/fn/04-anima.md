# FN-04 · Anima 记忆系统（yeli-core/anima）

> 2026-12-07：归档状态已删除，下文旧批次的归档描述仅为历史。当前 `Memory`/`GraphNode` 无归档字段，召回与星图只保留撤销、模型、主体、TTL 等现行过滤；潜意识统计、归档配置、ArchivePolicy、归档绘制层均删除。v23 在同一事务内重建索引后删列，历史迁移不改。`apply_revision → 超限旧版 is_revoked=1 → commit → ANN.remove`；`run_conflict_revision` 与 `memory_book::correct` 继续传递 ANN。迁移回归位于 `db/late/archive_migration_tests.rs`。

> **状态更正（2026-12-04，阶段二删码）**：`dreamer.rs` / `dream_writer.rs` / `dream_store.rs` / `persona.rs` / `persona_edges.rs` / `rhythm.rs` 已删除，下文对应小节仅作历史参考；现行替代见 `clock.rs` / `llm_caller.rs`。`anima_remember` 不再做疲劳/情绪噪声/性格调制，`retrieval::retrieve` 不再计疲劳、强化乘子恒 1.0。后台任务只剩：mood 心跳（固定基线 + 每 30min 清理 mood_log）与 spontaneous。

> 模块级文档：[06-Anima记忆系统](../06-Anima记忆系统.md)（三层记忆、五维检索、心境、梦境数据流）
> 核心数据流：`anima_remember`（embed → 情绪 → 节律 → insert → 联想边）⇄ **召回**（`anima_recall` 命令 / 回合自动召回 / `memory` 工具三条路径全部经 `retrieval::retrieve` 这一**唯一入口** → 五维混合 + MMR 重排，见下文「retrieval.rs — 召回统一入口」节）；后台：mood 心跳、dreamer 循环、persona 聚合。

## commands.rs — AnimaState 与 Tauri 命令层

### 修改记录

| 日期 | 变更 |
|------|------|
| 2026-12-07 | 删除 Anima 归档字段/参数/配置/降权与前端展示；版本链超限改撤销并同步 ANN；v23 重建索引后删列，升级、幂等、回滚及无损保留回归同步。 |
| 2026-12-06 | 应用默认启用本地 BGE，删除 GTE 占位；目录统一为 embeddings/bge-small-zh，SHA256 留空跳过、非空严格校验。状态响应增加 model_dir/missing_files；设置页逐文件引导与打开目录；切换成功启动重嵌入，降级不改写存量向量；取消结束广播就绪，允许再次启动或切换。 |
| 2026-11-24 | 夜间去重（行为不变）：anima 下 61 处内联 `SystemTime::now().duration_since(UNIX_EPOCH)…as_secs()/as_millis() as i64`（db 16、repository 10、soul 10、commands 9、dreamer 4、graph 4、recall 3、relations 2、backup/rhythm/dream_writer 各 1）统一改调 `crate::runtime::history::now_secs()` / `now_ms()`（全 crate 唯一时钟取法）。行数 db 2158→2110、repository 1641→1611、commands 1856→1829、dreamer 1381→1369、graph 1130→1118、rhythm 928→925、dream_writer 907→904。 |
| 2026-11-24 | 夜间去重（行为不变）：`dream_writer::truncate_utf8`（pub）与 `graph.rs` 私有 `truncate_utf8` 删除，`dream_writer` / `dreamer` / `graph` 改用 `runtime::history::truncate_str`（同为按字符截断、超长附 `…`）。 |
| 2026-10-30 | **合并批 273**：`conn.rs` 写探测临时文件清理失败不再静默（`let _ = remove_file` → `tracing::warn!`），避免残留污染下次诊断。 |
| 2026-09-06 | 省电模式与嵌入器配置写入传播持久化错误，已初始化配置保存成功后才改运行态。 |
| 2026-09-23 | D21/A-13：`anima_set_embedder` 的模型目录改为**与启动路径同源**解析（读 `anima.embedding.modelDir`，缺省 `<appData>/models`，新增私有 `resolve_model_dir`），同一个值既用于 `resolve_embedder` 又用于持久化——不再把该键**持久化成空串**（原先每次切换都清空用户已配的目录）。目录解析为空（appDataDir 不可用）时改为**不写**该键 + warn。新增两锚：`test_set_embedder_does_not_clear_model_dir` / `test_set_embedder_defaults_model_dir_like_startup`。今天行为中性（`semantic-embed` 未启用 ⇒ 恒降级 Hash）。 |

调用关系：`启动 / anima_set_embedder / anima_get_embedding_status / anima_open_embedding_dir → resolve_model_dir（配置缺省 <appData>/embeddings/bge-small-zh）`；`anima_set_embedder → resolve_embedder → 配置持久化 → embedder/status/ANN 切换 → anima_start_reembed → spawn_reembed`。状态响应报告目标目录与缺失文件；打开目录命令仅向 settings 授权。配置管理器缺失保留 warn；三项配置仍独立提交，不宣称跨配置/运行态事务。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `AnimaState`（`new`） | 共享状态：SQLite 连接、embedder、mood、节律引擎、ANN 索引、embedding 状态；初始化 anima.db（WAL、表结构、节律种子、索引） | lib.rs setup manage | 各子系统 |
| `anima_remember(input)` | **记忆写入唯一入口**（前端 remember、工具 memory_write、turn_persist 同一管线）：embed → 情绪标注（LLM→词典降级）→ 节律折扣 stability → 冲突检测/修订 → insert → top-3 联想边 → 心境扰动 → 图变更事件；被合并撤销（supersede 落 revoked）的新记忆**不入 ANN 索引、不建联想边**——撤销即刻从检索侧消失 | 前端 `useAnima`、`memory_write` 工具、`turn_persist` | `embedder`、`immune`、`repository`、`soul::MoodState`、`graph::emit_graph_changed` |
| `anima_recall(query, top_k, subject, memory_type)` | 记忆检索命令：组装 `RecallQuery::for_ui_command` → **`retrieval::retrieve`**。候选集 / 硬过滤 / 归档降权 / 作用域过滤 / 类型收窄 / 五维打分 + MMR / 副作用（强化写回、ann 回写、mood log、联想边、疲劳计费）+ 激活扩散事件**全部在统一入口内**，本命令自身只剩参数组装与并发包装（⚠️ 此前本格写的是「候选集（ANN）→ 作用域过滤 → …」，那是统一改造**之前**的分步实现） | 前端 `SettingsView` 记忆搜索 / `useAnima` / `core/character/drift.ts` 近义经历检索 | **`retrieval::retrieve`**（唯一直接下游；再往下见「retrieval.rs」节） |
| `anima_get_mood` / `anima_reflect` | 心境查询（含状态描述）；反思（自省，触发 persona 聚合 + mood_log） | 前端面板 | `soul`、`persona` |
| `anima_dream_now` / `anima_dream_logs` | 手动触发一次做梦 / 梦境日志查询 | 前端设置页 | `dreamer`、`repository::load_dream_logs` |
| `anima_wander(from_id, steps)` | 记忆图谱漫游（联想边随机游走，openness 调制步数） | 前端星图 | `repository::neighbors` |
| `anima_stats` / `anima_clear_all` / `anima_delete_memory` | 统计 / 清库（事务内多表 DELETE + 节律种子重建）/ 单条删除 | 前端设置页 | `repository` |
| `anima_get_persona` / `anima_estimate_persona_now` / `anima_lock_persona` / `anima_reset_persona` | 人格快照读 / 强制聚合 / 锁定 / 重置 | 前端人格面板 | `persona` |
| `anima_get_rhythm` / `anima_set_battery_saving` | 节律快照 / 省电模式开关 | 前端设置页 | `rhythm` |
| `anima_memory_erase` / `anima_memory_restore` / `anima_memory_list_revoked` / `anima_memory_history` | 被遗忘权：软撤销（+audit）/ 恢复 / 已撤销列表 / 版本链查询 | 前端记忆管理 | `immune` |
| `anima_get_embedding_status` / `anima_start_reembed` / `anima_stop_reembed` / `anima_set_embedder` / `spawn_auto_reembed_if_stale` / `spawn_reembed` | 嵌入器管理：状态查询 / 启停重嵌入（单飞 CAS）/ 切换模型（自动触发重嵌入）/ 后台逐批重嵌入（cancel 检查 + 50ms 节流 + progress 事件）；命令测试位于 `commands/tests.rs` | 前端设置页、lib.rs 启动接线 | `repository::load_stale_batch/update_embedding` |
| `anima_open_embedding_dir`（app 壳 `src/embedding.rs`） | 创建并打开配置解析出的模型目录，无前端路径输入，仅 settings 窗口有权限 | `EmbeddingSettings.vue` → `api/anima.ts` | `resolve_model_dir` → `create_dir_all` → opener |
| `anima_export`（backup.rs） | 全量导出记忆 | 前端设置页 | `repository` |

## retrieval.rs — **召回统一入口**（单一召回升堂）

> 2026-09-23 新增本节（D17/A-15 **补编号**——裁决 §2 把 A-11 判为 ① 改 却在 §8 的 D1–D24 里漏了编号，A-15 同样）。**此前本文件通篇零次出现 `retrieval`**（`grep -c` = 0），而 `anima/mod.rs:19` 早已 `pub mod retrieval;`、三条生产召回路径**全部**经 `retrieval::retrieve`。缺这一节的直接后果：读者会按旧结构去找「三条各自拼候选集的路径」，而那种代码已经不存在了。
> 设计背景与批次进度：[docs/记忆召回路径统一设计.md](../../docs/记忆召回路径统一设计.md) §0.1。

**职责**：三条召回路径（`anima_recall` 命令 / 回合自动召回 / `memory` 工具）共用的
**候选集生成 → 硬过滤 → 类型收窄 → 五维打分 + MMR → 副作用**的唯一实现。
修复前的状态是「五维 + MMR 三路共享，但它的**上下游被抄了三份**」——每处各自拼候选集、
各自做硬过滤、各自补副作用 ⇒ 同一句 query 走不同入口得到不同结果、留下不同副作用痕迹。

**三条不变式**（违反即架构违规，`CLAUDE.md` 规则级）：

| # | 内容 | 违反后果 |
|---|------|---------|
| **R-1** | 调用方**只能传参数**，不得自行拼候选集或补副作用 | 同一句 query 走不同入口得到不同结果 + 留下不同副作用痕迹（批 1 之前的真实状态） |
| **R-2** | **顺序固定**：候选（求覆盖）→ 硬过滤 → 类型收窄 → 打分 + MMR，不随调用方变化 | 换一条入口即换一套过滤顺序 |
| **R-3** | 副作用由**入口统一执行**；需差异时必须是**显式参数**（如 `charge_fatigue`） | 某条路径漏做强化 / 漏记 mood 而无人发现 |

### 函数关系

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| **`retrieve(app, ctx, q)`** | **唯一召回升堂**（同步；`spawn_blocking` / 超时等并发包装由调用方负责）。内部**固定 8 步**（见函数 doc）：查询侧嵌入 → 候选集生成 → 硬过滤（revoked / 模型 / 维度 / 归档）→ 归档降权 → 主体 scope（fail-closed）→ 类型收窄 → 五维打分 + MMR（含**被 supersede 旧版 ×`anima.confidence.supersededDecay`**，在加权和之后、排序与 MMR 之前）→ 副作用（强化持久化 / ann 回写 / mood 批量落**一条** / 联想边 / 疲劳计费）+ 星图激活 + 收尾降级告警 | **三个生产调用点**：`anima/commands.rs`（`anima_recall` 命令 → `for_ui_command`）／`ai_chat/stream.rs`（回合自动召回 → `for_turn_auto`，外层 3s 预算）／`runtime/agent_loop.rs`（`memory` 工具 → `for_agent_tool`）。测试侧：`anima/e2e.rs` | `embedder::embed_query`、`ann::candidate_ids`、`repository::{load_memories_by_ids, load_all_model_unrevoked, apply_recall_scope, update_after_recall, insert_mood_log, upsert_association}`、`recall::recall`、`soul::MoodState::{current, perturb}`、`graph::emit_graph_activation`、`rhythm::{boost_fatigue, record_activity}`、`relations::RelationsConfig::resolve` |
| `RecallQuery` | 召回请求——**三条调用方的全部差异只能体现在这里**（R-1 的唯一体现处）。字段：`text` / `subject` / `top_k` / `include_archived` / `memory_type` / `charge_fatigue` / `source` | 三个构造器（差异表见下） | `retrieve` |
| `RecallSource` | 调用来源（`UiCommand` / `TurnAuto` / `AgentTool`）。**仅用于日志/指标归属，不参与任何算法分支**——一旦有人拿它做 `if`，R-1 即被破坏 | 三个构造器 | 降级告警的日志 target（`Anima\|recall=<source>`） |
| `RecallConfig`（`from_config` / `resolve` / `Default` / `top_k_ceiling`） | `anima.recall.*` 单一读取点（`uiTopK` / `turnTopK` / `toolMaxTopK` / `includeArchived` / `turnTimeoutMs`）。**召回算法常量刻意不进配置**——五维权重 / MMR λ / 候选池倍数 / `relevance>0.05` 是**排序语义**的一部分，改它们等于改算法，应走设计评审而非运行时配置。⚠️ `toolMaxTopK` 自身另受**不可配置**硬上限 `TOOL_MAX_TOP_K_HARD_LIMIT = 200` 约束（`from_config` 与私有 `top_k_ceiling()` **双点** `.clamp(1, 200)`，越界值由 `resolve` emit warn 留痕，不静默截断）；三路构造器统一经 `top_k_ceiling()` 取值，不再各自 `.min(cfg.tool_max_top_k)` | 三个构造器 + 各调用点的 `resolve(&app)` | — |
| `RecallCtx` | 运行时句柄集合（`conn` / `embedder` / `mood` / `ann` 四个 `Arc`）——独立成结构体是为了让调用方能把各 `Arc` clone 进 `spawn_blocking` 闭包（`State<'_, AnimaState>` 的生命周期无法跨越闭包边界） | 调用点组装 | — |
| `RecallOutcome` | `items` + `candidate_source`（诊断）+ `degraded`（可降级原因，如索引重建失败 → 回退全表）。**硬失败（DB 错误 / scope 失败）走 `Err`，不伪装成空结果**——scope 是安全边界（fail-closed），静默降级为「无记忆」会掩盖安全问题 | `retrieve` 返回 | 三个生产调用方当前都只读 `.items`；`candidate_source` 由 `retrieve` 自己在降级告警里消费（A-7：该字段曾「写而不读」） |
| `apply_archive_penalty(m)` | 归档（潜意识）记忆的内存降权：`stability ×0.3` + `importance ×0.5`。⚠️ **必须同时压低 `base_stability`**——`soul::retention` 以 `base_stability` 为基准（`unwrap_or(stability)`），只改 `stability` 对排序**不生效**（`stream.rs` 曾踩过此坑） | `retrieve` 第 4 步 | — |
| `load_fallback(conn, model)` | ann 不可用时的回退装载（重建失败 / 候选回查失败）：加载当前模型**全部未撤销行（含归档）**，与 ann 索引范围保持一致；归档是否放行交给紧随其后的硬过滤。⚠️ 若此处只加载活跃行，`include_archived = true` 的调用方会在降级时**静默丢失归档召回** | `retrieve` 的两个回退分支 | `repository::load_all_model_unrevoked` |

### `RecallQuery` 三个构造器的差异表（R-1 的完整差异清单）

| 维度 | `for_ui_command`（界面查询） | `for_turn_auto`（回合自动） | `for_agent_tool`（`memory` 工具） |
|---|---|---|---|
| `top_k` | `top_k.unwrap_or(cfg.ui_top_k)` 再夹到 `cfg.top_k_ceiling()` | `cfg.turn_top_k` 再夹到 `cfg.top_k_ceiling()` | `limit.unwrap_or(TOOL_DEFAULT_TOP_K)` 再夹到 `cfg.top_k_ceiling()` |
| 未传参时的缺省 | `UI_DEFAULT_TOP_K = 5` | `TURN_AUTO_TOP_K = 3`（对话注入预算紧，刻意少于界面） | `TOOL_DEFAULT_TOP_K = 5` |
| `include_archived` | `cfg.include_archived`（默认 `true`） | 同左 | 同左 |
| `memory_type` | **唯一支持类型收窄**的路径（`"episodic"` / `"semantic"` / `"procedural"` / `"dream"`） | 恒 `None` | 恒 `None` |
| `charge_fatigue` | `true`（主动回忆耗神） | **`false`**（R9：单纯聊天不耗神；2026-09-23 用户拍板维持） | 由调用方传入（`memory` 工具的 request_id 去重由调用方算好后传入，本模块不持有该状态） |
| `source` | `UiCommand` | `TurnAuto` | `AgentTool` |

三路**只允许**有上表这些差异；`test_query_constructors_keep_differences_explicit` 会拦住任何未声明的偏差。锚族：`test_candidate_retrieval_is_uniform`（批 2 候选来源统一）/ `test_archived_semantics_uniform_across_entry_points`（批 3 归档语义统一）/ `test_ui_command_top_k_is_capped`（A-11 三路统一上限）/ `test_constructors_consume_recall_config`（cfg 必须被**真正消费**，不是收下形参就完事——历史踩坑：`persona::aggregate` 13 个键全空转而测试全绿）。

常量：`TURN_AUTO_TOP_K=3` / `UI_DEFAULT_TOP_K=5` / `TOOL_DEFAULT_TOP_K=5` / `TOOL_MAX_TOP_K=50`（**三路统一的单次召回条数上限**，A-11 起不再只作用于工具路）/ `TURN_AUTO_TIMEOUT_MS=3000`。

### 修改记录

| 日期 | 变更 |
|------|------|
| 2026-09-23 | **D17/A-15：本节新建**（此前本文件通篇零次出现 `retrieval`，而 `anima/mod.rs:19` 已 `pub mod retrieval;`，`anima_recall` 命令 / 回合自动召回 / `memory` 工具三条生产路径全部走 `retrieve`）；同批修正上文 `apply_recall_scope` 的「上游」格（「三个独立调用点」→ 统一入口的单一调用点），并登记进 [wiki/README](../README.md) 的 FN-04 覆盖范围。 |
| 2026-09-23 | **第二轮登记项 ②/③**（用户授权自行决策）：① **硬上限**——`anima.recall.toolMaxTopK` 自身**零值域校验**（D-A11 只夹了 `top_k` 的消费方、没夹这个上限本身），写成极大值即让三路"统一上限"失效；新增**不可配置**常量 `TOOL_MAX_TOP_K_HARD_LIMIT = 200`，在 `from_config` 与私有 `top_k_ceiling()` **两处** `.clamp(1, 200)`（双点：其一防配置入口漏夹、其二防有人直接构造 `RecallConfig` 字面量），三路构造器统一经 `top_k_ceiling()` 取值，越界值由 `resolve` emit warn（不静默）；`TOOL_MAX_TOP_K = 50` 是**缺省值不是上限**，未改；默认值下行为逐位不变。② **`supersededDecay` 接入召回打分**——该键此前只被 `immune::effective_score` 的两个 **UI 列表**消费，`recall.rs`/`retrieval.rs` 零引用 ⇒ 被修正过的旧版以满权与新版同权竞争；现由 `retrieve` 解析 `ConfidenceConfig::resolve(app).superseded_decay`（不新增配置键）后按值穿透 `recall::recall`，**在五维加权和之后、排序与 MMR 之前**乘该系数（放在 MMR 之后无效：旧版仍会占住 top_k 名额）；不动五维权重 / MMR 参数 / `relevance>0.05` 门槛（裁决 §10-7），`decay==1.0` 时 `score*1.0` 是 IEEE-754 恒等 ⇒ 排序与副作用逐位一致（可关断）。新增 4 锚并全部做**红→绿变异验证**：`test_tool_max_top_k_has_hard_ceiling` / `test_tool_max_top_k_from_config_is_clamped`（变异后 `left: 1000000, right: 200`）、`test_superseded_memory_is_downweighted_in_recall` / `test_superseded_decay_one_keeps_behavior`（去掉乘子后旧版反超为 `["old","new"]`）。 |
| 2026-09-23 | **D-A11：三路 `top_k` 统一上限夹取**。`for_ui_command` 修复前是 `top_k.unwrap_or(cfg.ui_top_k)`——**无上限**（`for_turn_auto` 亦裸取 `cfg.turn_top_k`），而 `top_k`（IPC 参数）/ `limit`（LLM 参数）/ `anima.recall.*TopK`（配置文件）**全是外部输入**、`config.rs::get` 零值域校验；后果在 `ann::candidate_ids`：按 `top_k × CANDIDATE_MULTIPLIER(16)` 预分配候选槽（`1e6` → 1600 万，且乘法本身在 debug 下溢出 panic）、候选 id 全量进 `load_memories_by_ids` 的 `IN (?…)`（超 SQLite 变量上限即退化为「回退全表加载」）。修法：上限**复用 `anima.recall.toolMaxTopK`**（`TOOL_MAX_TOP_K = 50`），**不新增配置键**（裁决 §10-2 只允许改注释）；`UI_DEFAULT_TOP_K(5)` / `TURN_AUTO_TOP_K(3)` ≤ 50 ⇒ **默认值下行为逐位不变**。配套 `ann.rs`：`with_capacity(n_cos + FALLBACK_K*3)` 改为**不超过 `entries.len()`**（该函数真正的候选上界）、`n_cos` 改 `saturating_mul`。新增锚 `test_ui_command_top_k_is_capped`（变异验证：删掉任一 `.min(cfg.tool_max_top_k)` → 红）；`test_constructors_consume_recall_config` 的 `tool_max_top_k` 由 `3` 改 `50`（让「cfg 被消费」与「超上限被夹」两条断言互不干扰，夹取断言收敛到新锚）。 |

## embedder.rs — 嵌入器

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `EmbedderKind`（`as_str/from_str/dim/model_file`） | 嵌入器类型（Hash 兜底 / BGE 本地）与元数据 | 配置解析 | — |
| `Embedder`（trait）/ `ResolvedEmbedder` / `resolve_embedder(kind, model_dir, sha256)` | 嵌入接口与解析；降级链三路径（文件缺失/sha 不匹配/加载失败 → Hash + degraded + reason，绝不 panic） | `AnimaState::new`、`anima_set_embedder` | `HashEmbedder` / `BgeEmbedder` |
| `create_embedder(kind)` | 工厂（测试/兼容路径） | 测试 | — |
| `cosine` / `normalize` / `to_blob` / `from_blob` / `from_blob_len` | 向量工具族（cosine 相似度、L2 归一化、blob 序列化；维度不符 → 零向量 + 警告不 panic） | recall/remember/wander | — |
| `Thresholds` / `thresholds_for(model)` | 阈值查表单一真相源（新颖度/矛盾检测阈值，禁止各自写死） | dreamer、immune | — |
| `BgeEmbedder::load` | 本地 BGE 权重加载（semantic-embed feature 门控） | `resolve_embedder` | candle |

## ann.rs — 内存向量索引

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `AnnIndex::ensure_ready(conn, model, dim)` | 惰性重建：dirty / 模型维度变化 / 空 → 从 DB 全量加载当前模型**未撤销行（含归档）**（2026-09-23 批 2 起；此前只加载 `is_archived=0`）；失败返回不可用（调用方回退全量加载） | `retrieval::retrieve` / wander 装载侧 | `repository::load_all_model_unrevoked` |
| `add` / `upsert` / `remove` / `clear` / `mark_model_changed` | 单条增删改（幂等、维度不符跳过）、清空置 dirty、模型切换（清空待重建） | remember / delete / set_embedder | — |
| `candidate_ids(query_emb, top_k, include_archived)` | 候选集生成：余弦 top-N ∪ 重要性 top-K ∪ 近因 top-K ∪ 新近 top-K（N = max(top_k×multiplier, min)）。`include_archived=false` 时归档行不参与候选生成（避免挤占活跃名额），**权威判定仍在调用侧回查后的 hard filter**。**2026-09-23（D-A11）**：结果容器预分配容量由 `n_cos + FALLBACK_K*3` 改为**不超过 `entries.len()`**（该函数真正的候选上界——所有分支都只是同一份 `entries` 的子集且按 id 去重），`n_cos` 改 `saturating_mul`（防超大 `top_k` 溢出） | `retrieval::retrieve` | — |

锁序约定：conn → ann（所有方法要求调用方已持 conn 锁）。

## repository.rs — 数据访问层

> 2026-09-23（D13/A-8）：删除 `load_recent_active` / `load_recent_archived`——它们是批 2
> 「候选来源统一到 ann 四路并集」替换掉的**旧窗口式候选策略**遗迹，全工作区零生产调用方
> （全仓已无任何引用：原唯一提及它的 `lesson_phase0.rs` 实验模块已于 2026-12-08 删除。）

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `insert` / `update_after_recall` / `set_archived` | 记忆写入 / 召回后回写（stability、last_accessed）/ 归档翻转 | remember / recall | SQLite |
| `load_all_active` / `load_all_active_model` / `load_active_model_ids` / `load_memories_by_ids` / `load_memory_by_id` | 装载族：全量活跃 / 指定模型（跨模型在 SQL 层拦截）/ 仅 id 集（wander 轻量路径）/ 批量回查 / 单条回查 | ann 重建、wander、immune | — |
| `load_archived` | 全部归档记忆（潜意识）——dreamer 归档扫描 / 统计用 | dreamer、`anima_stats`、e2e | — |
| **`load_recent_active_model(conn, model, limit)`** | 只加载指定 `embedding_model` 的**近期活跃**记忆（活跃+未撤销+模型过滤 + `ORDER BY last_accessed DESC LIMIT ?`）。跨模型余弦无意义。**L1 矛盾候选的唯一装载口**（上限 `MAX_CONFLICT_CANDIDATES=200`）。⚠️ 刻意**不动** `load_all_active_model` / `find_similar_memories` / `merge_duplicate_memories`（避免牵连既有去重行为） | `immune::pick_conflict_candidates` | — |
| `apply_recall_scope(memories, ctx, trust_gate)` | **v2.0 统一作用域谓词**（recall 装载侧唯一过滤口）：subject = ctx 或 shared 且在白名单、relation_id 归属、is_revoked=0。**2026-09-22 加第 3 参 `trust_gate: f32`**，取代原先硬编码的 `*t >= 0.5`；`config` 由**调用点**解析（不在 repo 内读 ConfigManager，对齐 `ConfidenceConfig` 的既有约定） | ⚠️ **2026-09-23 修正（D17/A-15）**：上游是 **`anima::retrieval::retrieve` 的单一调用点**（`retrieval.rs` 第 5 步）。此前本格写「`anima_recall` / `ai_chat/stream.rs` 自动召回 / `runtime/agent_loop.rs` agent 记忆工具」＝统一改造**之前**的三条独立上游；批 1 收敛后那三处都只调 `retrieve`，`retrieve` 才是本函数唯一的直接上游（`trust_gate` 也由 `retrieve` 从 `RelationsConfig::resolve` 解析后传入） | — |
| `create_associations` / `upsert_association` / `neighbors` | 新记忆 top-3 联想边（同模型才建边，阈值查表）/ 边强度 upsert / 邻接查询 | remember、wander | — |
| `load_stale_batch` / `count_stale` / `update_embedding` | 重嵌入三件套：取批（只取 id/content 省 IO）/ 总数 / 单条更新（幂等断点续跑） | `spawn_reembed` | — |
| `insert_mood_log` / `prune_mood_log` / `prune_persona_audit` | 心境日志写入与保留期清理（时间 + 数量双裁剪，防表膨胀） | mood 心跳 | — |
| `insert_cluster` / `find_cluster` / `insert_dream_log` / `load_dream_logs` / `purge_dream_log` | 梦境簇幂等闸门 / 日志写入、读取（新→旧）、保留期清理 | dreamer | — |
| `get_budget` / `upsert_budget` | 当日梦境预算（tokens/calls） | dreamer | — |
| `get_emotion_cache` / `put_emotion_cache` | 情绪标注缓存（LLM 标注结果按文本指纹缓存） | `EmotionAnnotator` | — |
| `load_dream_memories` | 既有梦境记忆（新颖度闸门比对集，跨模型过滤） | dreamer | — |
| `ensure_rhythm_seed_rows` / `clear_all` / `delete_memory` | 节律种子幂等重建 / 全清（BEGIN IMMEDIATE 事务 + 种子重建）/ 单条删除 | clear_all 命令 | — |
| `upsert_persona` | persona KV 写入 | `persona::aggregate` | — |

## recall.rs — 五维混合检索

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `recall(memories, query_embedding, mood, top_k, subject, superseded_decay)` | 五维混合打分：语义相关（cosine）+ 保留率（`soul::retention`）+ 重要性 + 近因 + 心境一致性；**被 supersede 的旧版在五维加权和之后、排序与 MMR 之前 × `superseded_decay`**（判据逐字复用 `immune::is_latest`：存在一条**未撤销**的行以 `supersedes_id` 指向它）；MMR 多样性重排；只对 ctx 主体与 shared 记忆打分（scope 纵深防御，即便装载侧漏挂也不跨主体泄露） | **`retrieval::retrieve`**（唯一生产调用点，`superseded_decay` 由它解析后按值穿透）；测试侧 `commands.rs` 与壳层 `lesson_phase0.rs` 均传 `1.0`（冻结改动前基线） | `embedder::cosine`、`soul::retention/feeling_of` |

## soul.rs — 遗忘曲线与心境

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| ⭐ `effective_stability(base_stability, stability, valence, arousal, importance)` | **保留度公式内核（全库唯一实现）**：`S_eff = base × (1 + arousal×1.5 + \|valence\|×0.5) × (0.5 + importance)`。`base_stability` 永不折扣、为 `None` 时回退 `stability`。**任何第二份实现都会与召回排序漂移**，故星图侧也调它（见下方 graph.rs）。 | `retention_from_parts`、graph 侧 | — |
| `retention_from_parts(base_stability, stability, valence, arousal, importance, last_accessed, now)` | 上式的艾宾浩斯包装 `R = e^(-Δt/S_eff)`，**标量入参版本**——供不持有完整 `Memory` 的消费方（星图按需重算节点保留度）复用 | `retention`、`graph::retention_of` | — |
| `retention(mem, now)` | 艾宾浩斯保持率 R = e^(-Δt/S)（回忆衰减用永不折扣的 base_stability）。**`retention_from_parts` 的 `Memory` 包装**，2026-09-23 抽出内核时**数值语义逐位不变**（召回打分的真相源） | recall 打分 | — |
| `reinforce` / `reinforce_scaled` | 成功回忆后稳定度增长（间隔重复效应；`growth_scale` 是**乘子**，`growth = 1+(1-r)*2.5*乘子`）。**2026-09-30 起边④ 真正接上**：`recall.rs` 收 `reinforce_scale` 参数（调用点 `retrieval.rs` 解析 `persona::conscientiousness_reinforce_multiplier(尽责度)`），不再走写死 1.0 的 `reinforce`。关闸 ⇒ 乘子逐位 1.0 ⇒ 行为与接线前逐位相同 | recall 命中后（`recall::recall` → 本函数） | `update_after_recall` |
| `should_archive` / `should_archive_opt` | 归档判定（坠入潜意识阈值；optimism 调制阈值） | recall 后归档扫描 | `set_archived` |
| `estimate_emotion(text)` | 情感词典粗估 valence/arousal（含否定前缀反转与反讽冷词修正） | LLM 标注失败降级、`evolve_local_relation` | — |
| `MoodState`（`current/perturb/reset/decay_toward_baseline[_to]`） | 全局心境 EMA（快涨慢落）；`perturb` 写 mood_log；向基线衰减（baseline 可配置） | remember 扰动、mood 心跳 | `insert_mood_log` |
| `feeling_of(mem, r)` | 回忆感受描述（prompt 注入用） | recall | — |

## rhythm.rs — 生物节律

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `RhythmConfig::from_config(cm)` / `resolve(app)` | 节律配置单一真相源（配置键→字段映射只在这里） | 各消费方 | — |
| `circadian(hour, window)` / `phase_now(conn)` | 昼夜相位纯计算 / 当前相位（本地时刻 + 学习睡眠窗） | snapshot、world_state | — |
| `baseline_valence[_cfg](phase)` | 阶段性 mood 基线偏移（0.1 + morningBump − nightDip，相位相关） | mood 心跳 | — |
| `sleep_mode` / `in_sleep_window` / `sleep_window` | 睡眠态判定（idle ≥ 15min 且（睡眠窗内或 pressure 超阈））/ 深睡窗判定 / 当前学习到的睡眠窗 | mood 心跳、dreamer | — |
| `next_stage` / `interval_secs` | NREM/REM 序列；dreamer 间隔自适应（深睡窗 1200s / 省电 ×2 / 其余 1800s） | dreamer | — |
| `fatigue[_cfg]` / `boost_fatigue` / `record_activity` | 惰性疲劳恢复（按 last_updated 衰减）/ 提升 / 活动直方图（全表 ×0.93 后当前小时 +1） | remember、交互 | — |
| `learn_sleep_window(conn, now, conf)` | 学习睡眠窗：6 小时滑动窗口最小和的连续区间，conf ≥ 阈值才覆盖 | dreamer 每轮 | — |
| `snapshot(conn, engine, cfg)` / `emit_rhythm_state` | 节律全状态快照 / 广播 `anima://rhythm-state` | 前端查询、心跳 | — |
| `discount_stability[_cfg]` / `emotion_noise` | stability 写入折扣（疲劳时写的记忆更易忘）/ 情绪噪声（随机数由调用方传入） | remember | — |
| `RhythmEngine` | 可传递标志载体（battery_saving） | dreamer | — |

## persona.rs — OCEAN 人格

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `aggregate(conn, now, force, reason, cfg)` | EMA 慢聚合：meta 守卫 → 窗口统计（mood_log/记忆）→ 5 维估计 → EMA 更新 → UPSERT + audit（reason 区分 manual/periodic）。**2026-09-22 由 4 参改 5 参**（第 5 参 `cfg: &PersonaConfig`）——原先函数体内有 `let cfg = PersonaConfig::default();` 残留，导致 13 个 `anima.persona.*` 键全部空转（编译过、测试过、改键无效）。壳层调用点 `src-tauri/src/lib.rs:976-977` 漏改曾致 E0061 编译失败，已补并加 `drift_guard` 回归锚 | 心跳周期（`lib.rs`）、`anima_estimate_persona_now`（`commands.rs:890`） | `upsert_persona` |
| `from_config` / `resolve` | **单一读取点**。**2026-09-22 起 13 键双拼写**：先 camel、后 snake 回退（**camel 优先**）。起因：`config.rs::get` 是纯字符串哈希查表、**零归一化**，读不存在的键**静默 `None`** → 回落硬编码默认值、无日志无告警 ⇒ 此前照文档（snake）配的 **12/13 键 100% 静默失效**（唯一例外 `locked` 恰好同形）。**不动 `config.rs`**（规则 3：6 线共享的安全面模块），改动收敛在单文件 | 全部 persona 消费方 | — |
| `load_modulators` / `load_snapshot` | 调制系数读取（旧库 NULL/NaN 行 COALESCE 0.0，不静默丢维度）/ 完整快照（含归一化 aggregated_at）。⚠️ `load_modulators` **零生产调用点** | 各调制消费方 | — |
| `build_summary(conn)` | 性格摘要（注入 system_prompt；conf < min_confidence 维度不注入；总长截断保头部）。⚠️ 内部仍读 `PersonaConfig::default()`（`persona.rs:578`）**且零生产调用点** ⇒ `summaryMaxChars` / `summaryMinConfidence` 读入后**不生效** | stream.rs 注入（未接通） | — |
| 调制函数族：`optimism_archive_threshold` / `sensitivity_arousal` / `openness_wander_steps` / `openness_salvage_prob` / `conscientiousness_reinforce_multiplier` / `sociability_assoc_delta` | 人格 → 各子系统调制（归档阈值 / arousal / 漫步步数 / 打捞概率 / 强化增长**乘子** / 联想增量）。**2026-09-30 起六条边全部接通**：② 接 `commands.rs::anima_remember` 自动估计分支（§7.238）、④ 接 `recall.rs` + `retrieval.rs`（§7.242）；①③a③b⑤⑥ 已于 2026-09-24 接。`conscientiousness_reinforce_growth` **改名** `…_multiplier`（**只返回内层乘子** `clamp(1+0.1c,0.8,1.2)`，整条 `1+(1-r)*2.5*乘子` 由 `soul::reinforce_scaled` 承接；旧形态把钳制套在整条 growth 上、形参又被当 `r` 用 ⇒ 照字面接线必错）。全部经 `active_modulators` 取量，关闸（默认 false）⇒ 全零 ⇒ 各公式恒等 | `commands.rs`（②③b）、`dreamer.rs`（①③a）、`retrieval.rs`（④⑤）、`stream.rs`（⑥） | — |
| `set_locked` / `reset_traits` | 锁定聚合 / 重置默认（不删 audit） | 前端 | — |

## dreamer.rs + dream_writer.rs — 梦境

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `dream_once_inner(conn, embedder, writer, config, budget…)` | 单次做梦主流程：四闸门按序（enabled / 指纹幂等 / 隐私（allowCloud=false → 模板）/ 预算）；相似 episodic 聚类 → 写作 → 归档打捞（openness 调制概率）→ 感悟入库 + 联想 | `spawn_dreamer` 循环、`anima_dream_now` | `repository`、`immune::audit_cleanup` |
| `spawn_dreamer(...)` | 后台做梦循环（每 DREAM_INTERVAL_SECS 一次，间隔按节律自适应；每轮解析最新配置支持热更新） | lib.rs setup | `dream_once_inner`、`anima://dream` 事件 |
| `resolve_dream_config` / `resolve_dream_writer` / `resolve_llm_caller` | 配置/写作器/LLM 调用器解析（写作器：allowCloud=false → 模板；true → LLM 失败降级模板） | dreamer 循环 | — |
| **`resolve_judge_llm_caller(app)`** | **L2 矛盾判定专用** LLM 调用器（system 用 `immune::CONFLICT_JUDGE_SYSTEM`，temperature `0.0`、max_tokens `64`、**超时 15s**）。与 `resolve_llm_caller` 的三处刻意差异：system / temperature / max_tokens。`None` → 调用点 `emit_log(warn)` 后 **return（降级为不动数据）** | `turn_persist::run_conflict_revision` | `HttpLlmCaller::with_system` |
| `DreamWriter`（trait）/ `TemplateDreamWriter` / `LlmDreamWriter` | 写作器接口：模板兜底（永不失败永不触网）/ LLM 主写作（调用 + 解析 + 拒绝判定） | dream_once_inner | `LlmCaller` |
| `LlmCaller`（trait）/ `HttpLlmCaller` / `MockLlmCaller` | LLM 调用接口：真实 HTTP（复用 provider 模块全部路径）/ 测试 fake | LlmDreamWriter、`judge_conflict` | provider |
| **`HttpLlmCaller{system}` / `new` / `with_system` / `DREAM_SYSTEM`** | **2026-09-22 把 system 从「写死在 `complete()` 里」提为字段**。默认构造 `new(config, timeout_secs)` 的 system == `DREAM_SYSTEM`（**与改造前逐字相等**，回归锚 `test_http_llm_caller_default_system_matches_legacy_dream_prompt`）；矛盾判定走 `with_system(config, timeout_secs, CONFLICT_JUDGE_SYSTEM)`。**为什么必须分开**：若 L2 复用梦境 system，模型会按梦境 schema 回 `{"insight":…}` → `parse_conflict_verdict` 必然失败 → L2 **每次都降级**，表现为「她从没判出过矛盾」——一个静默失效的功能，比报错更难查 | `resolve_llm_caller` / `resolve_judge_llm_caller` | provider |
| `EmotionAnnotator`（`annotate`） | 情绪注解：Dictionary 默认 / LlmCached（指纹查缓存 → LLM → 落缓存，失败回退词典） | remember 情绪标注 | `get/put_emotion_cache` |
| `parse_insight_json` / `parse_emotion_json` / `cluster_fingerprint` / `text_fingerprint` / `today_key` | 解析/指纹/预算工具（截取最后完整 {} 再解析；簇指纹与成员序无关）。UTF-8 安全截断自 2026-11-24 起直接用 `runtime::history::truncate_str`（原 `truncate_utf8` 已删） | 写作器 | — |

## spontaneous.rs — 自发想念（泊松 + 贝叶斯 + 冗余闸门）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `spawn_spontaneous(app, anima_running)` | 自发想念守护循环（60s tick，随应用常驻；每 tick 重读 spontaneous.\* 配置热更新；AnimaState 不可用即退出——依赖记忆/节律/嵌入基建） | lib.rs setup（紧随 spawn_dreamer） | `fire_once`、`save_state` |
| `fire_once(app, conn, cfg, own_exe, state, now)` | 单次触发管线⑤-⑨：拉最近 10 条对话 + EnvSnapshot → LLM 生成 → 冗余闸门 → 路由分发 → 落库 + 状态登记；任一步失败静默放弃（不消耗日限）；贝叶斯反馈游标 = `persist_turn_history` 返回 rowid（精确行，防并发污染） | 主循环 | `generate_message`、`too_redundant`、`dispatch`、`persist_turn_history` |
| `SpontState`（alpha/beta/last_fired_at/last_message/day/day_count/pending_*） | 运行时状态：Gamma 后验双参 + 不应期起点 + 上次消息（冗余对照）+ 日限计数 + 贝叶斯待回应观察（pending_history_id/pending_session_id/pending_fired_at，`settle_pending(positive)` 入账并三项一起清）；持久化 `spontaneous_state` 单行 JSON | — | `save_state`/`load_state` |
| `lambda_base()` / `apply_feedback(positive)` / `bump_daily(now)` | 后验均值（钳 [0.2, 3] 条/天）/ 共轭更新（积极 α+1 · 消极 β+1）/ 日限计数（**本地自然日**翻转——`runtime::history::local_day`，UTC 天对 UTC+8 用户会在本地 08:00 错位） | 主循环 | — |
| 因子族：`phase_factor` / `intimacy_factor` / `recency_factor` / `mood_factor` | λ(t) 调制（Night=0 硬勿扰；亲密度 0.6-1.4；交互衰减 0.1→1.0→0.2 底；心境 0.6-1.2）——纯函数可测 | 主循环 | rhythm / relations / mood |
| `tick_probability(λ, tick_secs)` | NHPP thinning 精确离散化：p = 1-e^(-λΔt) | 主循环 | — |
| `decide_route(locked, idle, hub_focused)` / `is_hub_focused(fg_app, own_exe)` / `SpontRoute` | 感知路由：锁屏/离开 ≥10min → Im；hub 聚焦（前台进程=本进程，大小写不敏感）→ HubInject；其余 → Float；感知缺失按「在电脑前」处理（本地错发代价最低） | `fire_once` | EnvSnapshotCache |
| `generate_message(app, recent, grounding)` | LLM 生成（persona + `<spontaneous>` 指令 + 最近对话 + `<environment>` 感知关联；空工具集 A2A 同款边界；temp 0.9；首非空行去引号截 120 字） | `fire_once` | `send_non_stream_completion` |
| `too_redundant(embedder, candidate, recent, last_message)` | 信息论冗余闸门：候选 vs 最近 8 条对话 + 上次自发消息的余弦 ≥ dedup 阈值（thresholds_for 单一真相源）→ 扣下 | `fire_once` | embedder |
| `dispatch(app, route, message, im_channel)` | 分发：Im → `execute_im_send_tool` 内部直调（白名单/限流/owner 校验全生效；确认门在 agent_loop ask 族——内部直调不经过）+ 落 **`im-owner`**（`IM_OWNER_SESSION`，镜像前端 `OWNER_SESSION_ID`）；本地 → `current_local_session` | `fire_once` | im_send、RuntimeState |
| `load_recent_chat(conn)` / `recent_im_channel(conn)` + `fallback_bound_channel(app)` / `channel_from_session(sid)` / `has_user_response(conn, after_id, session_id, fired_at)` | 最近 10 条对话（旧→新）+ 最后时刻；IM 渠道选择（最近 IM 会话名里的渠道 → 回退首个绑 owner 渠道；`im-owner` 不带渠道 ⇒ 走回退）；回应观察 = pending 行之后、**同一会话**（`None` = 旧状态不限）、**发出后 `RESPONSE_WINDOW_SECS`=3h 内**的 user 行（窗长编译期断言 < 不应期 4h） | `fire_once` / 主循环 | chat_history |
| `read_config(app)` → `SpontConfig` | `spontaneous.enabled`（2026-10-14 起默认开）/ `perceiveGrounding`（默认 true）/ `maxPerDay`（默认 3，钳 [1,6]） | 每 tick | — |
| `ensure_schema` / `load_state` / `save_state` | `spontaneous_state` 表幂等建表 + 单行 JSON 读写（失败 best-effort 日志）。`load_state` 返回 `Result<Option<SpontState>, String>`：`Ok(None)` = 尚无状态行（首次运行正常空态，不打 WARN），`Err` = 查询/解析真失败（告警 + 抑制首窗口） | `spawn_spontaneous` | — |

### 修改记录（spontaneous.rs）

| 日期 | 变更 |
|------|------|
| 2026-11-26 | **回应判据收紧 + IM 两处会话名错位。**① `has_user_response` 原为「pending 之后任意会话、任意时刻的 user 行」+ 48h 窗 ⇒ 每两天用一次就把每条自发消息记成积极；且 48h > 不应期 4h ⇒ 未结算的 pending 被下一条覆盖，消极证据几乎记不上。现为同会话 + 发出后 3h 内（SQL 带 `created_at` 上界，防关应用期间过窗、重开读到窗外的话），`const _: () = assert!(RESPONSE_WINDOW_SECS < REFRACTORY_SECS)`；`SpontState` 加 `pending_session_id`（`#[serde(default)]`，旧状态 ⇒ None = 不限会话）与 `settle_pending`。② `dispatch` 的 IM 分支仍拼 11-02 前的旧口径 `im-{channel}-{owner}` ⇒ 自发消息落进 owner 永远不会回的会话；改落 `im-owner`。③ `channel_from_session("im-owner")` 原返回 `"owner"` → im_send「未知渠道」→ 只要有 IM 历史，离开时的自发消息整条丢弃（且每次抽中都白花一次生成）；现返回 None 走已绑定渠道回退（②③为读代码所得，未真机复现）。④ 内联 `mod tests` 整块迁至 `spontaneous/tests.rs`（本文件 1124 → 912），新增 2 条测试。 |
| 2026-09-23 | **`persist_turn_history` 调用点补两个新形参 `None`**（零行为）。`chat_history::persist_turn_history` 的签名扩为 `(app, session_id, source, reply_text, parts, turn_id: Option<String>, meta: Option<String>)`（裁决 D6-(d)(d2)：assistant 行补写 `turn_id`、新增 `meta` 归因列）。自发回合落库**不消费**这两列：自发消息不是 Turn（无 `turn_id`）、也不属于「哪个模型回答的」这一归因面，故两处均传 `None`。⚠️ **贝叶斯反馈游标不变**——仍用 `persist_turn_history` 返回的**精确 rowid**（M7 修复：`MAX(id)` 近似在并发落库时会拿错行、污染在线学习）。 |

## immune.rs — 记忆免疫（修订/撤销/恢复）

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `detect_conflict(new_content, old_content, new_valence, old_valence, cosine, min_cosine, cfg)` | L1 本地矛盾检测（只标记不落库）：否定极性单边相反 + valence 差 ≥ 阈值 → Candidate。**2026-09-22 改 7 标量入参 + `&ConfidenceConfig`**（原设计稿的 `(&Memory,&Memory)` 是过期描述） | `pick_conflict_candidates` | — |
| `merge_confidence(c, confirm, cfg)` | 置信度合并：确认加得慢，证伪减得快（波普尔） | remember | — |
| `inject_mark(...)` | 幻觉隔离：低置信推断带标注（`（类型·事实类·置信度x.x）`）不裸进 prompt | remember | — |
| `effective_score(is_revoked, is_latest, cfg)` / `is_latest(conn, id)` / `apply_revision(conn, new_id, old_id, old_revision, now)` | 有效得分（superseded ×0.3 / revoked → 0）/ 最新版判定 / 修订落地（supersedes_id 链 + revision+1）。**`apply_revision` 已事务化**（`BEGIN IMMEDIATE`…`COMMIT`，失败 Drop 回滚 + 上抛）且**本函数不发事件**——事件由 async 调用点提交成功后发。**顺带修掉一个既有真 bug**：归档分支的 COUNT 语句里 `?1` 出现三次而 `params![3 个]` → rusqlite `InvalidParameterCount(2,1)` panic（该缺陷此前不可见，因全库零调用方、代码从未被执行） | recall 打分、`turn_persist::run_conflict_revision` | — |
| `resolve_min_cosine(cfg, model, ov)` | `minCosine` 未配置（`None`）时**跟随 `anima.embedding.thresholds` 按当前模型查表**（hash `0.85` / 语义 `0.92`），**不写死字面 0.85**（`扩展规格:684` 明文禁令） | `pick_conflict_candidates` | `embedder::thresholds_with_cfg` |
| `judge_conflict(caller, …, cfg)` | **L2 LLM 矛盾判定**（`{conflict, confidence}`）。签名**偏离设计稿**：注入 `&dyn LlmCaller` 而非 `AppHandle` —— 这是 L2 **可测（`MockLlmCaller`）** 与**可取消（外层 spawn + token）**的前提 | `turn_persist::run_conflict_revision` | `dream_writer::HttpLlmCaller` |
| `parse_conflict_verdict(raw)` | 解析 L2 的 JSON 输出（取最后完整 `{}` 再解析；失败 → `None` → **降级为不动数据**） | `judge_conflict` | — |
| `build_judge_prompt(...)` | L2 专用提示词组装（`CONFLICT_JUDGE_SYSTEM`，temperature `0.0`、max_tokens `64`） | `judge_conflict` | — |
| `pick_conflict_candidates(conn, new_id, new_embedding, new_content, new_valence, min_cosine, cfg)` | **L1 候选挑选**：`load_recent_active_model(…, MAX_CONFLICT_CANDIDATES=200)` → 逐条算 cosine → `cosine ≥ min_cosine` 且 `detect_conflict == Candidate` 者入列 → 按 cosine 降序**只取 top-1**（一次写入最多判定 1 条，最保守） | `turn_persist` 的 `spawn_blocking` 闭包 | `repository::load_recent_active_model` |
| `query_revoked_candidates` / `erase_memories` | 被遗忘权：查将被擦除的记忆（UPDATE 前供事件推送）→ 软撤销（is_revoked=1）+ audit | `anima_memory_erase` | — |
| `list_revoked_memories` / `restore_memory` / `memory_history` | 已撤销列表 / 恢复 / 版本链（沿 supersedes_id 双向展开） | 前端记忆管理 | — |
| `audit_cleanup(keep_days)` | 审计日志保留期清理（dreamer 每轮） | dreamer | — |
| `ConfidenceConfig`（`from_config` / `resolve` / `Default`） | 置信度/矛盾/注入筛选的可配参数单一读取点（`anima.confidence.*` / `conflict.*` / `inject.*`）。**默认值 == 改造前硬编码常量**（行为零变化），唯二例外：`llm_judge` 默认 **`false`**（灰度）、`min_cosine` 为 `Option`（`None` → 查表） | `commands.rs` 只读路径、`turn_persist`、`stream.rs` 注入筛选 | — |
| `FactKind` / `EraseFilter` / `MemoryVersion` / `ConflictTier` / **`ConflictVerdict`** / **`ConflictCandidate`** | 类型族（事实类别、擦除过滤器、版本行、冲突层级、**L2 判定结果**、**L1 候选**）。`ConflictVerdict` 与 `ConflictCandidate` 的 `#[serde(rename_all="camelCase")]` 与 `#[ts(export, rename_all="camelCase")]` **成对** | — | — |
| 常量：`MAX_CONFLICT_CANDIDATES=200` / `CONFLICT_JUDGE_SYSTEM` / `JUDGE_MAX_TOKENS=64` / `JUDGE_TEMPERATURE=0.0` / `MAX_ACTIVE_VERSIONS=3` | 规格常量（**不是配置键**）。`MAX_ACTIVE_VERSIONS` 的归档分支**当前不可达**（COUNT 谓词在线性版本链上恒为 2 ⇒ `2 > 3` 永假 → supersedes 链可无限增长）；本轮未修（修它需先定义「一簇」的边界，属语义变更） | — | — |

## graph.rs — 记忆星图

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `scope_where(model, include_archived)` | **唯一记忆范围谓词源**（所有 graph SQL 必须经此拼接；v1.1 并入 embedding_model、v1.6 并入 is_revoked=0） | graph 查询 | — |
| `emit_graph_activation` / `emit_graph_changed` | 激活扩散事件（recall/wander 尾部，可视化失败不影响主流程）/ 图变更事件（写入口成功后） | recall/wander/remember | 前端星图 |
| `anima_graph_query` / `anima_graph_detail` | 星图分页查询（cursor）/ 节点详情 | 前端 AnimaStarMapView | — |
| `GraphQueryRequest` / `GraphCursor` / `GraphNode` / `GraphEdge` / `GraphPage` 等 | 星图 wire 类型族 | — | — |
| `NODE_COLS`（**15 列**） | 节点显式列清单（不含 embedding — R4.1.1）。末列 **`base_stability`（索引 14）** 是 `soul::retention` 的衰减基准，**必须查**（可空，回退逻辑统一在 `soul::effective_stability` 内） | `run_query` / `run_detail` | — |
| `node_from_row(row, now)` | 由行构造 `GraphNode`；`retention` 调 `retention_of` | `run_query` / `run_detail` | — |
| ⭐ `retention_of(base_stability, stability, valence, arousal, importance, last_accessed, now)` | 节点保留度——**与 `soul::retention` 同一公式内核**（2026-09-23 收敛）。**本函数内不持有任何算术**，纯转发到 `soul::retention_from_parts`；任何"在此处再写一遍公式"的改动都会让星图值重新偏离召回侧 | `node_from_row` | `soul::retention_from_parts` |

### 修改记录（soul.rs + graph.rs）

| 日期 | 变更 |
|------|------|
| 2026-09-30 | **边④ 接上 `reinforce_scaled`（§7.242）**：`soul.rs` 本身**行为未动**（只补 doc），改动在**调用链**——`persona::conscientiousness_reinforce_growth(growth_scale, cons)` **改名** `conscientiousness_reinforce_multiplier(cons)` 并**只返回规格 :2159 的内层乘子** `clamp(1+0.1c,0.8,1.2)`（旧形态把 `clamp` 套在整条 growth 上、形参 `growth_scale` 又被当 `r` 用）；`recall::recall` 新增末参 `reinforce_scale: f32`（同 `superseded_decay` 的"调用点解析一次、按值穿透纯函数"约定），`.map()` 里由裸 `soul::reinforce(m, now)` 改为 `soul::reinforce_scaled(m, now, reinforce_scale)`；`retrieval.rs` 解析 `persona::conscientiousness_reinforce_multiplier(active_modulators(..).conscientiousness)` 后传入（`pcfg` 提前到调用点前解析，与边⑤ **共用同一个 `mods`**——`active_modulators` 是一次连接上的 DB 读，`retrieve` 是每回合都走的热路径，故全函数只读**一次**；改造前只有边⑤ 那一次）。**关闸等价**：`modulationEnabled=false` ⇒ mods 全零 ⇒ 乘子逐位 `1.0` ⇒ 与旧 `reinforce`（内部固定 1.0）逐位相同；判据 `persona_edges.rs::test_edge4_off_gate_multiplier_is_bit_exactly_one`（非空库夹具 + `to_bits()` 比对 + `soul.rs`「1.0 委托」文本锚）。**接线锚** `test_edge4_is_wired_into_the_reinforce_path`（先红后绿，接线前红原文：`边④ 未接线：回忆强化仍走裸 soul::reinforce（growth_scale 恒 1.0）`）。**未动**：`reinforce` 兼容入口、`should_archive*`、保留度内核、`ann`/`graph` 侧。**壳层同步**：`src/lesson_phase0.rs` 的实验复刻也直接调 `recall::recall` ⇒ 补传冻结基线 `1.0`（漏改会让 `cargo check -p yeli --all-targets` 以 E0061 红）。 |
| 2026-09-23 | **保留度公式收敛为单一内核（用户授权自行决策，承接第二轮裁决 A-6 / §11 登记项「`graph::retention_of` 与 `soul::retention` 两套公式」）。** 起因：`graph::retention_of` 是**第二份实现**——① 缺 `emotional_shield`（`1 + arousal×1.5 + \|valence\|×0.5`，可达 ×3.0）；② 用**疲劳折扣过的** `stability` 而非永不折扣的 `base_stability`。⇒ 同一条记忆在星图 tooltip 的"鲜活度"与召回打分的"鲜活度"**系统性不一致**，情绪强烈 / 疲劳写入的记忆偏差最大（收敛前后实测 **0.0067 → 0.6294**，同一行数据）。与 `memoryColor` 双公式漂移（5 个亮度点，同属「同一量两套口径」）同型。**修法**：`soul.rs` 抽出 `effective_stability` + `retention_from_parts` 两个标量内核，`retention(mem, now)` 改为其 `Memory` 包装（**数值逐位不变**——召回排序真相源不许动）；`graph.rs` 的 `retention_of` 改为纯转发、`NODE_COLS` 补查 `base_stability`（索引 14）、`node_from_row` 多取 `valence`/`arousal`/`base_stability` 三个局部量。**用户可见变化**：星图 tooltip「保留度」、节点透明度/半径（`starMapRender` 的 `alpha/radius = f(retention)`）与列表 orb 数值随之改变——这是本次的目标，不是副作用。**锚**：`graph::tests::test_graph_retention_matches_soul_retention`（标量层，`assert_eq!` 逐位比对 5 组输入，含"base 缺失"与"高 arousal + 疲劳"两极）+ `test_graph_node_retention_matches_soul_retention`（**端到端**，经 `NODE_COLS` → `node_from_row` → `run_detail`，覆盖 ①公式回退 ②漏查 `base_stability` ③列序错位）。**变异验证（红→绿，逐条实测）**：① `retention_of` 退回旧公式 → 两锚变红（`0.0067 vs 0.6294`）；② 末列改回 `stability`（**静默**替换、不报错）→ **仅端到端锚**变红（`0.1570 vs 0.6294`，其余 21 条测试全绿 ⇒ 端到端锚是承重的）；③ 整列删除 → 9 条测试 `InvalidColumnIndex(14)` 变红。**未动**：`soul::retention` 输出值、`recall.rs`/`retrieval.rs`/`ann.rs`、IPC 面（`GraphNode` 字段集零变化 ⇒ `bindings/GraphNode.ts` 仅注释随之重生成、无需手改）。 |

## relations.rs — 关系

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `ensure_relation(conn, channel, user_id, user_name, now)` | 确保关系行存在（按 `{channel}:{user_id}` subject），首次落行 | IM 路由前置、本地 `local:owner` | SQLite |
| `on_interaction(conn, rel_id, valence, reliable, now)` | 关系演化：intimacy += valence×0.05；trust += reliable ? 0.05 : -0.2 | `evolve_local_relation`、IM 路由 | — |
| `suggest_address(intimacy)` | 称呼建议（<0.3 您 / 0.3..0.7 你 / ≥0.7 昵称） | prompt 注入 | — |
| `list/get/update/delete_relation` + Tauri 命令族 | CRUD（update 仅覆盖 Some 字段；delete 保留关联记忆，外键 SET NULL，audit 留痕） | 前端关系面板 | — |
| **`RelationsConfig`（`from_config` / `resolve`）** | `anima.relations.*` 单一读取点（`enabled` / `scope_enforced` / `trust_gate`）。**`resolve` 为显式 `match`**：降级态（`try_state` 返回 `None`）→ `default()`（`trust_gate=0.5`，即当前行为）**并 warn**，**不**写成 `try_state().and_then(get).unwrap_or(default)`（CLAUDE.md 反模式「配置降级 fail-open」——那会把降级与「键未配置」压成同一个默认值，安全门静默消失）。键未配置 → 静默取默认 | `repository::apply_recall_scope` 的三个调用点、`on_interaction` | — |
| ⭐ `scope_enforced` 的语义 | 读入后**只**用于在 `false` 时打一条 warn（「scopeEnforced=false 被忽略：recall scope 恒强制（安全侧）」），**永不走「关闭过滤」分支**。这是对文档歧义的**显式裁定**（裁决 Q7(c)/R6，见 [审计文件](../../docs/anima-design/配置键对照审计_20260922.md) §5）——同侧还有 `enabled=false` ⇒ 关系**冻结**（读现状返回、不写库） | — | — |

## model.rs / db.rs — 数据模型与迁移

| 函数/类型 | 作用 |
|-----------|------|
| `Memory` / `MemoryType` / `RememberInput` / `RecalledMemory` | 记忆行模型（含 embedding、stability、importance、subject、relation_id）与 wire 类型 |
| `Mood` / `MoodResponse` / `MoodLogEntry` / `AnimaStats` | 心境与统计模型 |
| `EmbeddingStatus`（`to_response/to_payload`）/ `SetEmbedderInput` / `ReembedProgressPayload` | 嵌入器状态与重嵌入进度模型 |
| `DreamLogEntry` / `DreamEntryMeta` / `DreamBudgetPayload` | 梦境日志模型 |
| `db::init_tables(conn)` | 建迁移表并跑 pending migrations（版本化 SQL 迁移） |

## 配置接线（2026-09-22）— 「空头支票键」补齐

> 背景：`docs/记忆系统.md` 附录 C 列的一批 `anima.*` 键在代码里是**写死的常量**（改键无效）。
> 本次接成真的可配，**默认值一律等于改造前硬编码值 ⇒ 行为零变化**。
> ⚠️ **踩过的坑**：「结构体建好但生产调用点读 `Default()`」是**隐性空转**——编译过、测试过、
> 看起来接好了，用户改键照样无效。故下表右列是**生产 resolve 点**（验收依据）；
> 后续新增配置键必须照此验收：**grep 生产调用点**，而不是只看结构体存在。

| 模块 | 接线的键 | 生产 resolve 点 |
|------|----------|-----------------|
| `commands.rs` | `anima.embedding.reembed_batch` / `reembed_interval_ms` | `ReembedConfig::resolve(&app)`（`spawn_reembed` 内） |
| `commands.rs`（两条只读路径） | `anima.confidence.*` / `conflict.*` / `inject.*` | `ConfidenceConfig::resolve(&app)` → `list_revoked_memories` / `memory_history`（两函数新增 `cfg` 形参，原先内部写死 Default） |
| `commands.rs` + `ai_chat/turn_persist.rs` | `anima.embedding.threshold_association` | `ThresholdOverrides::resolve(&app)` → `create_associations(..., &ov)`（新增形参） |
| `commands.rs` | `anima.persona.*`（13 键） | `PersonaConfig::resolve(&app)` → `aggregate(..., &cfg)`（**参数化后不再内部 Default**） |
| `graph.rs` | `anima.starmap.page.limit` / `minStrength` / `maxNodes` | `StarMapConfig::resolve(&app)` → `run_query(..., &cfg)` |
| `immune.rs` | `anima.confidence.confirmWeight` / `disconfirmWeight` / `supersededDecay`、`anima.conflict.valenceFlip` / `negationWords`、`anima.inject.inferredMinConf` | `ConfidenceConfig::resolve(app)`（注入筛选在 `ai_chat/stream.rs`，两条只读路径在 commands.rs）；纯函数改为按 `&ConfidenceConfig` 穿透（避免热路径重复反序列化） |
| `embedder.rs` | `anima.embedding.threshold_cluster` / `threshold_association` / `threshold_dedup` | 新增 `ThresholdOverrides` + `thresholds_with_cfg(model, ov)` + `resolve(app)`；**默认表 `thresholds_for` 保留为一处真相源**，未配置时逐位相等 |
| `spontaneous.rs` | `anima.embedding.threshold_dedup` | `too_redundant(..., dedup_threshold)`（调用点 resolve；注意该块内 `embedder` 被同名局部变量遮蔽，须用全路径） |
| `relations.rs` | `anima.relations.enabled` | `RelationsConfig::resolve(&app)` → `on_interaction(..., &cfg)`；`enabled=false` ⇒ 关系**冻结**（读现状返回、不写库） |
| **`relations.rs` + `repository.rs`**（第二批） | **`anima.relations.trustGate`** | `RelationsConfig::resolve(&app)` → `apply_recall_scope(..., trust_gate)`（`repository.rs:464` 新增第 4 形参）。三个生产调用点：`anima/commands.rs:455`（`anima_recall`） / `ai_chat/stream.rs:2425`（自动召回） / `runtime/agent_loop.rs:2410`（agent 记忆工具）。默认 0.5 与原硬编码**逐位相同** |
| **`relations.rs`**（第二批） | **`anima.relations.scopeEnforced`** | ⚠️ 只接「告警」语义 —— `false` 时在 `resolve` 内**一次性** `emit_log(warn)`，**永不放行跨主体过滤**（显式裁定，见审计 §5） |
| **`immune.rs` + `ai_chat/turn_persist.rs`**（第二批） | **`anima.conflict.llmJudge` / `llmConfidence` / `minCosine`** | `ConfidenceConfig::resolve(&app)` → `run_conflict_revision`。⚠️ `llmJudge` 默认 **`false`**（灰度，文档偏离）；`minCosine` 为 `Option`，`None` → `resolve_min_cosine` 查表 |
| `dream_writer.rs` | `anima.dream.noveltyThreshold` | 并入 `DreamConfig::from_config` |
| `repository.rs` | （承接 association 阈值） | `create_associations(..., &ThresholdOverrides)` |

⚠️ **仍属「文档超前于实现」、本次只读不消费（未臆造行为）**：`anima.persona.locked`（`aggregate`
运行时以 DB `traits_locked` 为准，配置键仅读取）——**非 bug，保留**。

> ⚠️ **本表右列以外**：`anima.persona.*` 的 6 个调制系数与 `summaryMaxChars` /
> `summaryMinConfidence` **2026-09-24 / 09-30 两批之后都已有生产消费点**（六条边全接 + `build_summary`
> 由 `stream.rs` 注入），本节此前的"仍无消费点"结论**已过时**；仍**全库零读取**的只剩
> `anima.embedding.load_timeout_secs` / `ann_threshold` / `status`。
> → 完整清单见 [审计文件](../../docs/anima-design/配置键对照审计_20260922.md) §3（该审计早于上述两批）。

## 矛盾 → 修订链路（v1.6 落地，2026-09-22）

> 这是 v1.6「记忆免疫」从**设计稿变成可运行链路**的一轮。此前 `detect_conflict` / `apply_revision` /
> `inject_mark` **全库零生产调用方**，`judge_conflict` / `ConflictVerdict` **代码里根本不存在**，
> `EVENT_ANIMA_MEMORY_REVISED` 与 `MemoryRevisedPayload` **Rust 零定义零 emit、TS 零键**。

**写路径（`ai_chat/turn_persist.rs`）— 三段式，各在自己的执行域里**

| 段 | 执行域 | 做什么 | 关键约束 |
|---|---|---|---|
| L1 候选 | 既有 `spawn_blocking` 闭包内（`:398-…`） | 每条 fact `insert` 成功后调 `pick_conflict_candidates`（纯 CPU + 一条**有界** SELECT） | 闭包**绝不发 LLM**；返回 `Option<ConflictCandidate>`（原返回 `()`）；L1 失败 → `emit_log(warn)` + `None`，**不冒泡打断写入** |
| L2 判定 | `tokio::spawn`（async 上下文） | `resolve_judge_llm_caller(&app)` → `judge_conflict(...)` | **不在 `spawn_blocking` 里 await LLM**（否则拖住写入）；`None` → warn 后 return（**降级为不动数据**） |
| 修订落地 | 第二个短 `spawn_blocking` | `apply_revision`（同步 rusqlite）→ 成功后 `app.emit(EVENT_ANIMA_MEMORY_REVISED, …)` + `emit_graph_changed` | **不在 async 段直接碰连接**（规则 4） |

- **`run_conflict_revision(app, cancel, candidate, cfg, now)`**（`turn_persist.rs:789`）：上述 L2+修订两段的载体。**取消检查点 ×3**（LLM 调用前、调用后、`spawn_blocking(apply_revision)` 前）—— 关卡机路径承诺 3s join。用**既有** `cancel: &CancelToken` 入参克隆进 task，**不新建令牌**。
- **「先落库后校验」的落点 = insert → UPDATE 自己**：新记忆以 `supersedes_id=NULL / revision=1` 正常 `insert`（现有代码不动），校验通过后由 `apply_revision` 把**这一行**改成 `supersedes_id=old_id` / `revision=old_revision+1`。**禁止**「先判定再 insert」——那会让 LLM 往返拖住写入（ms 级 → 秒级），且判定失败即**丢记忆**（违反数据完整性优先级）。
- **`llmJudge=false`（默认）时**：L1 候选**只 `emit_log(info)`**（「L1 命中矛盾候选但 llmJudge 关闭，未动数据」），**不落库**（文档 §16.2 明文）。
- **`turn_persist::persist_successful_turn` 的结构变化**见 [FN-02](02-ai-chat.md)。

**事件四点齐全**（这是「新 payload 不再重蹈 `MemoryRevokedPayload` 覆辙」的样板）

| 点 | 落点 |
|---|---|
| ① Rust 常量 | `yeli-core/src/events.rs:60` `EVENT_ANIMA_MEMORY_REVISED = "anima://memory-revised"` |
| ② payload | `events.rs:93` `MemoryRevisedPayload{memory_id, superseded_id, revision, confidence}`，`#[serde(rename_all="camelCase")]` 与 `#[ts(export, rename_all="camelCase")]` **成对**；字段名**严格照文档** |
| ③ ts-rs 绑定 | `src-tauri/bindings/MemoryRevisedPayload.ts`（`cargo run --bin export_bindings` 生成） |
| ④ 前端 | `src/types/events.ts:108` 事件键 + `src/api/anima.ts:226` `onMemoryRevised(handler)` + **消费点 `src/views/settings/MemoryEraseCard.vue:112-116`**（`console.info` + `refresh()` 重取已撤销列表） |

> ⚠️ 消费点只做「**列表失效重取**」；「已修订 / 已降权」徽章与版本历史 UI（§16.5）**未实现**（本轮范围外）。
> ⚠️ 对照：隔壁 `MemoryRevokedPayload` 代码是 `{id, content, revokedAt}`（`events.rs:76-81`），而文档写
> `{memoryId, reason, erasedBy}` —— **只改文档不改代码**（`MemoryEraseCard.vue:98` 已按代码那套消费）。
> 完整缺口清单见 [审计文件](../../docs/anima-design/配置键对照审计_20260922.md)。

## 记忆归属变更 + 梦境激活（2026-09-22）

### 1. anima 全面接管前端 athenaeum（早期「角色记忆」）

- **背景**：前端曾有一套独立的「角色记忆」`athenaeum`（`src/core/athenaeum/*` + 表 `character_memories`，TF-IDF 检索）。实测该表**恒 0 行**：唯一写入点 `athenaeum.store()` 位于"先 `search` 命中才写"的下游（空库自锁），`applyDecay()`/`getStats()` 零调用，Rust 侧零引用——即"建好、通电、从未住人"。
- **处置**：删除 `src/core/athenaeum/` 整目录 + `dbMerge.ts` 的 `CHARACTER_MEMORIES_DDL`/`_INDEXES`（及其在 `MERGE_TARGET_DDL`/`MERGE_COPY_TABLES` 的注册）+ `Database.ts` 清库语句 + `scripts/db-merge-upgrade.test.mjs` 的漂移守护条目；`useCharacter.ts` 不再 `athenaeum.init()`、不再向周期传实例。
- **职责改接**：`character/drift.ts` 的记忆种子与关联扩展改走 anima（`animaRecall('', 3, 'episodic')` 取情景记忆 `tags` 作概念种子、`animaRecall(seed, 5)` 语义近邻；原 concepts 关键词匹配与 id 关联跳转删除）；`character/dream.ts` 删掉 `phaseConsolidation`/`phaseCompaction`（固化由本模块 `dreamer.rs` 承担、弱记忆淘汰由 `soul::should_archive` 承担），保留写 `thought.md` 的 `phaseReflection`/`phaseEmergence`。
  > ★ **2026-12-01 更正**：本条描述的 `character/drift.ts` 与 `character/dream.ts`（含这里保留的 `phaseReflection`/`phaseEmergence`）已**整文件删除**——它们用随机模板拼句假装"内心独白"写入 `thought.md`，而非真实反思；详见 wiki/fn/06-前端-api-core.md「角色心理模型」节。本条记录的 anima 侧改接（`animaRecall` 语义近邻等）仍准确，只是其前端调用方已不存在。
- **老库清理**：`Database.ts` 新增 `TABLE_MIGRATIONS` v6（`migrateDropTable`，`BEGIN IMMEDIATE` → `DROP ... IF EXISTS` → 复核表已消失 → bump `schema_version`），启动时删表（0 行，无损）。

### 2. `anima_recall` 新增可选类型过滤

签名加 `memory_type: Option<String>`（`"episodic"|"semantic"|"procedural"|"dream"`；`None`/空串 = 不过滤，与改造前逐位一致）。过滤位置在 `apply_recall_scope` **之后**、`recall::recall` 打分**之前**——只收窄候选集，不动打分与排序语义。前端封装 `api/anima.ts::animaRecall(query, topK?, memoryType?)`。动机：drift 需要"只取情景记忆"的精确语义（此前只能全类型召回再在前端猜）。

### 3. 梦境子系统激活（此前从未产出过一次梦）

- **根因**：文档（第 688/1375 行）规定梦境只聚类 `access_count>=2` 的 **episodic** 记忆，而回合后自动抽取（`ai_chat/turn_persist.rs`）**一律写 `Semantic`** ⇒ 用户库 episodic 恒 0 条 ⇒ `dreamer.rs` 的聚类循环空转 ⇒ `anima_dream_log`/`dream_clusters`/`dream_budget`/`anima_llm_budget` 全 0 行。且空簇返回 `Ok(([],[]))`、调用方 `Ok(_) => {}` —— **全程静默**。
- **修法**：`turn_persist.rs` 按抽取内容的 `kind` 分流：`situation`（进行中的近况/事件）→ `MemoryType::Episodic`，`fact`/`preference` → `Semantic`（判据抽成纯函数 `memory_type_for_fact(kind)` 以便不跑 LLM 即可单测）。**刻意不动**：`tags` 仍含 `fact.kind`（`world_state` 靠 `tags='situation'` 钉「用户近况」）、`fact_kind` 仍是 `inferred`（不标 `experienced`，否则绕过 `immune::is_prompt_injectable` 的低置信推断门）。
- **消除静默**：`dreamer.rs` 聚类候选为空时 `tracing::warn!`，并**同时报出 episodic 总数与 `access_count>=2` 的差距**（只报"episodic 0 条"会掩盖"有 episodic 但都没被回忆过 2 次"这种情形，排查时易误判——情景记忆要先进 recall 被强化 2 次才成为做梦候选）。
- **回归锚**：`turn_persist::tests::test_memory_type_for_fact_situation_is_episodic`（situation→Episodic；fact/preference/未知/空→Semantic）。

## 修改记录（批 265 · 死代码清理，2026-10-23）

| 日期 | 文件 | 变更 |
|------|------|------|
| 2026-10-23 | commands.rs / relations.rs / graph.rs | 收敛 30 处 `try_state::<AnimaState>()` 样板为 `commands::anima_state(&app)?`（未初始化时仍返回逐字相同的「记忆系统未初始化」ANIMA_ERROR）；`spawn_auto_reembed_if_stale` 的静默 `return;` 分支形态不同，保留原样。行数：commands 1895→1856 / graph 1144→1140 / relations 642→634。 |
| 2026-10-23 | model.rs | 删除零引用 `EmbeddingStatus::hash_default`（`to_response` 与 `EmbedderStatusKind::Hash` 变体保留，后者仍有多处构造）。 |
| 2026-10-23 | e2e.rs / retrieval.rs / spontaneous.rs / immune.rs | 小 helper 收口（批 265 减法官重构）：`e2e.rs`/`retrieval.rs` 删除本地 `now_secs`（与 `runtime::history::now_secs` 逐字相同），改 import；`spontaneous.rs` 删除本地 `now_epoch`，改用 `runtime::history::now_secs`（与 e2e/retrieval 同一 import，不引入 anima→perception 新依赖）；`immune.rs` 删除本地 `escape_like`（与 `chat_index::escape_like` 实现逐字相同，仅形参名 s/q 不同），改 import。行数：e2e 2058→2053 / retrieval 1024→1018 / spontaneous 1134→1127 / immune 1536→1531。 |
