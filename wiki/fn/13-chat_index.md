# FN-13 · 全量对话记录检索索引（yeli-core/chat_index.rs）

> 建立：2026-09-23（「记忆全量记录」改造落地后）
> 上游裁决：`docs/记忆全量记录_裁决_20260923.md`（§1 事实基线 / §3 D2 命名 / §4 D3 退役 / §5 D4 工具形态 / §6 D5 文案 / §8 D8 回退 / §10 范围）
> 关联：[FN-02](02-ai-chat.md)（`memory` 工具定义（含原文检索））、[FN-03](03-runtime-session-loop.md)（回合落库与 `persist_after_success`）、[FN-06](06-前端-api-core.md)（前端文件记忆索引退役）、[06-Anima 记忆系统](../06-Anima记忆系统.md)、[11-数据存储与配置](../11-数据存储与配置.md)

## 定位与分工（**不可混淆**）

本模块是 **L2 基础服务层**的一条基础设施：把 `chat_history`（无条件全量原文库）建成一张可检索的
FTS5 **外部内容索引** `chat_history_fts`，供 `memory` 工具的原文检索（`exact`/`session`/`around`）做**跨会话逐字检索** —— 即用户口径的「全量记忆」。

| 维度 | 全量对话记录（**本模块**） | 语义蒸馏记忆（`anima_memories` / `memory` 工具） |
|------|--------------------------|---------------------------------------------|
| 内容 | 逐字原文（`content` + `parts`） | LLM 抽取的事实/结论 |
| 去重 | **不去重、不合并、不蒸馏** | 会去重、合并相似语义 |
| 遗忘 | 不遗忘（只有用户在 UI 里显式删除才消失） | 按遗忘曲线归档 |
| 定位 | 归档检索：找回原话、确认谁在何时说过什么 | **语义召回专用**（裁决 §0 R5 正名，不叫"长期记忆"） |
| 存储 | `chat_history` 表（前端写 user 行 / Rust 写 assistant 行） | `anima_*` 表族（Rust 单真相源） |

二者**都不是另一者的超集**：全量记录没有提炼，语义记忆没有原话。工具文案把这条区分交给 LLM（见 FN-02）。

## 表与对象（形态逐字）

```sql
-- 唯一真相源：本文件。前端不得出现这三段 SQL 的任何副本（裁决 §3 落地要点）。
CREATE VIRTUAL TABLE IF NOT EXISTS chat_history_fts USING fts5(
  content, parts,
  content='chat_history', content_rowid='id',
  tokenize='trigram'
);

-- 三个同步触发器（名字固定，是「触发器被删」门禁锚点）
chat_history_fts_ai AFTER INSERT ON chat_history   -- INSERT 新行
chat_history_fts_ad AFTER DELETE ON chat_history   -- 'delete' 命令删旧行
chat_history_fts_au AFTER UPDATE ON chat_history   -- 先 'delete' 旧行、再 INSERT 新行

CREATE TABLE IF NOT EXISTS _yeli_chat_fts_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- 两行：('shape_fingerprint','<fnv1a64 十六进制>')、('backfilled_max_id','<n>')
```

- **外部内容（external content）不是 contentless**：`snippet()` 可用（contentless 表上恒 `NULL`）、正文零冗余（只存一份）。
- **两个写入方都零改动**：user 行原先由前端 plugin-sql 写、阶段三（2026-12-05）起改由 Rust `chat_history_insert` 命令写；assistant 行一直是 Rust rusqlite 写。两条路径现在都是 rusqlite，索引更新仍全由 SQLite 引擎执行触发器完成 ⇒ **不存在 dual-write gap**（裁决 §1.4-1、D5 T3）。
- `COALESCE(...,'')` 不可省：`chat_history.content` 可空，显式归一避免各 SQLite 版本行为差异。

## 三个「不可改」的设计约束

**1. 分词器必须是 `trigram`。** 旧 `memory_fts` 用的 `unicode61` 不做中文分词：一段中文到标点/换行为止被压成**一个 token**，于是「命中 ⟺ 查询串恰好是一个被标点界定的独立 token」。实测（13/13 成立、零反例）：正文里明明有「当前情绪」，搜「情绪」却是 0 命中。**假阳性为零、假阴性大量** —— 最难发现的一类缺陷。`trigram` 是 3 字滑窗，≥3 字的查询全部可命中。

**2. ≤2 字查询必须走 LIKE 兜底。** 这是 trigram 的**结构性**限制（滑窗长度决定），不是可修的 bug。而「记忆」「情绪」「美式」这类**双字词恰是中文最常见的检索意图** ⇒ `archive_search()` 内的 LIKE 兜底路径**不可删**（守门锚 `test_two_char_query_hits_via_like_fallback`——把它改成 trigram-only 该测试必红）。

**3. 不得用 `SELECT count(*) FROM chat_history_fts` 判断"是否已回填"。** 外部内容表的全表扫描读的是**内容表**（`chat_history`），索引为空时它照样返回 `chat_history` 的行数（实测：索引 0 条时返回 2）；`max(rowid)` 同理。自愈判据**只能**用 `_yeli_chat_fts_state.backfilled_max_id`。这是本设计里最容易写错的一行。

## 公开项与函数清单

### 常量

| 常量 | 值 | 说明 |
|------|-----|------|
| `CHAT_INDEX_SCHEMA_VERSION` | `1` | 索引形态版本。**参与 `shape_fingerprint`** ⇒ 改 DDL/触发器语义后 +1 即自动触发一次全量 rebuild |
| `ARCHIVE_LIMIT_DEFAULT` / `ARCHIVE_LIMIT_MAX` | `10` / `50` | 工具 `limit` 默认与上限 |
| `ARCHIVE_LIMIT_MAX_WITH_AROUND` | `5` | `around > 0` 时 `limit` 的**有效**上限（上下文会让返回体积膨胀） |
| `ARCHIVE_AROUND_MAX` | `3` | `around` 上限 |
| `ARCHIVE_QUERY_MAX_CHARS` | `200` | 检索词长度上限（构造 `ChatQuery` 时按 chars 截断） |
| `ARCHIVE_CONTEXT_EXCERPT_CHARS` | `200` | 返回给 LLM 的每条上下文原文截断长度 |

### 索引生命周期

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `ensure_chat_index(conn, force_rebuild) -> Result<bool, String>` | **幂等自愈入口**（裁决 D8-2 五步）：① 先 `chat_history::ensure_chat_history_schema`（触发器 `ON chat_history`，表缺失会直接建表失败——自足比依赖调用时序更稳）；② 状态表 ensure；③ **形态指纹**变化或 `force_rebuild` ⇒ DROP 三个触发器 + `chat_history_fts`（级联带走 shadow 表）后重建；④ **FTS5 能力自检 SAVEPOINT 幽灵行**（`fts_capability_probe`）——通过才建触发器；失败**不建触发器**并大声留痕（宁可索引缺失，也不要让前端写入路径全挂）；⑤ **触发器巡检**（缺哪个补哪个）+ **marker 三态回填**。返回 `Ok(true)` = 本次真的建/重建/补写过；`Ok(false)` = 已就绪 | `ensure_chat_index_cached`、`ensure_chat_index_on_startup`、`rebuild_chat_index`、`archive_search` 降级路径 | `chat_history::ensure_chat_history_schema`、`fts_capability_probe`、`triggers_present`、`rebuild_index`、`index_rows_after`、`state_get`/`state_set` |
| `ensure_chat_index_cached(conn)` | **按库路径键控**的就绪缓存版（`INDEX_READY_PATH` 静态 `Mutex<Option<String>>`）。⚠️ 不能只用一个全局 bool：同一进程会开出多个库（mock 测试多 `app_data_dir`；生产有"库被整体重建"）。**缓存记错库 ⇒ 新库的触发器永不建立 ⇒ 该库所有写入静默不进索引**（本模块最该防的那类缺陷）。只记**成功**的路径（失败不置位 ⇒ 下次重试） | `chat_history::persist_turn_history`（每次 insert 前）、`search_chat_history`（检索前） | `ensure_chat_index` |
| `ensure_chat_index_on_startup(app)` | 启动时确保索引就绪（`spawn_blocking` 内自开连接 + `PRAGMA busy_timeout=5000`）。`Ok(true)` → info 留痕；`Err` → **error 留痕**（"history 工具降级为纯 LIKE"）。**时序意义**：这是"触发器先于任何写入存在"的保证 | `lib.rs::initialize_backend`（`StartupStage::Runtime` 之后、后台任务之前） | `ensure_chat_index`、`emit_log("ChatArchive")` |
| `rebuild_chat_index(app)` | 显式全量重建（`ensure_chat_index(conn, true)`）的异步包装。**本次不新增 IPC/UI**（无前端消费者），仅由测试调用 | 测试 | `ensure_chat_index` |
| `reset_index_ready_cache()` | `#[cfg(test)]` 专用：清空就绪缓存（跨用例共享进程时需显式复位） | 测试 | — |

内部辅助（非公开）：`fnv1a64` / `expected_shape_fingerprint` / `state_get` / `state_set` / `triggers_present`（查 `sqlite_master`）/ `fts_capability_probe`（SAVEPOINT 幽灵行）/ `rebuild_index`（`INSERT INTO chat_history_fts(chat_history_fts) VALUES('rebuild')`）/ `index_rows_after` / `max_row_id`。

### 检索

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ChatQuery`（struct） | 检索请求：`text` / `scope` / `session_id` / `session_prefix` / `role` / `limit` / `around` / `after` / `before` | `ChatQuery::new`（只填词的默认请求）、`ChatQuery::from_tool_args`（工具 JSON 入参） | `archive_search`、`archive_count_all` |
| `ChatQuery::from_tool_args(args, current_session_id)` | 解析工具参数（**契约与两份 TS 镜像逐字一致**，裁决 §5.1）：`query`(必填，截 200 字) / `session`(默认 `all`) / `role`(仅 `user`\|`assistant`) / `limit`(默认 10，`around>0` 时上限降到 5) / `around`(默认 0，上限 3)。JSON 解析失败时退化为 `{"query": <原串>}` | `tools::recall_tool::execute_recall_tool` | — |
| `SessionScope`（enum：`All` / `Current` / `Prefix`） | 检索范围；`parse` 解析原始串、`describe` 出文案描述、`resolve(current_session_id)` 展开成查询侧两个过滤字段 | `ChatQuery::from_tool_args` | `push_filters`、`format_hits` |
| `ChatHit`（struct） | 一条命中：`id` / `role` / `session_id` / `source` / `created_at` / `snippet` / `snippet_from`(`content`\|`reasoning`) / `by_fts`（false = LIKE 兜底命中） | `archive_search` | `format_hits` |
| `archive_search(conn, q) -> Result<Vec<ChatHit>, String>` | **检索主体**（两段合并）：① **FTS5 路**——≥3 字 token 组 `"a" OR "b"` 走 `MATCH`，`ORDER BY bm25(chat_history_fts, 10.0, 1.0)`（content 权重 10 / parts 权重 1，避免工具 JSON 压过正文）；② **LIKE 兜底路**——≤2 字 token（trigram 结构性失效）或 FTS 未喂满 `limit` 时补齐，按 `id DESC` 追加并按 `id` 去重。查询侧恒 `JOIN chat_history c ON c.id = f.rowid`（**无主索引条目被天然过滤**）。**任何 FTS 侧失败都跳过第 ① 段只走 LIKE——工具永不失能** | `search_chat_history`、`archive_count_all` | `split_tokens`、`fts_phrase`、`escape_like`、`push_filters`、`map_raw`、`make_hit` |
| `archive_count_all(conn, q) -> usize` | 全量范围内的命中条数（克隆 query 后清掉 session 过滤、`limit = ARCHIVE_LIMIT_MAX`）。**只用于**"当前会话 0 命中但全量有 N 条"的兜底提示 | `tools::recall_tool::execute_recall_tool`（范围收窄且 0 命中时） | `archive_search` |
| `context_around(conn, hit_id, session_id, radius) -> Vec<(i64,String,String)>` | 取命中前后各 `radius` 条**同会话**原话（`id BETWEEN ?-k AND ?+k AND id <> ?`，按 id 升序） | `search_chat_history`（`around > 0` 时逐条命中） | — |
| `format_hits(hits, scope, query, current_session_id, total_elsewhere) -> String` | 渲染给 LLM 的文案（裁决 §5.2 逐字模板）：命中行含 `[序号] 时间 · 用户/助手 · session_id{[本会话]}` + snippet；`around` 命中附「↳ 上文/下文」；**0 命中分三种**（全量 0 / 范围收窄但全量有 N 条 → 引导 `session:"all"` / 其它），且当可用 token 全长 < 3 字时附"关键词较短"提示。**这是 R4 第三处落地**——把三层查找顺序从"提示词里的建议"变成"工具层面的引导" | `tools::recall_tool::execute_recall_tool` | `split_tokens`、`SessionScope::describe` |
| `search_chat_history(app, q)` | 检索 + 上下文的异步包装（`spawn_blocking` 内自开连接 + `busy_timeout=3000`）。**失败返回空 `Vec`**（检索是增强不是依赖）。入口先 `ensure_chat_index_cached` 补建，失败 `emit_log("warn","ChatArchive",...)` 但**不影响本次检索**（自动降级纯 LIKE） | `tools::recall_tool::execute_recall_tool` | `ensure_chat_index_cached`、`archive_search`、`context_around` |
| `count_matches_across_all_sessions(app, q) -> Option<usize>` | 异步包装：范围收窄时的"全量还有多少条"探测（供 `format_hits` 兜底提示） | `tools::recall_tool::execute_recall_tool` | `archive_count_all` |

内部辅助（非公开）：`split_tokens`（`[\p{L}\p{N}_]+` 同族切词，汉字计入）/ `is_cjk` / `char_len` / `fts_phrase`（`'"' + t.replace('"', "\"\"") + '"'` —— **`"` 双写转义不可省**，实测缺它会 `unterminated string`）/ `escape_like`（LIKE 的 `%`/`_`/`\` 转义）/ `window_snippet`（命中窗口片段 + `「」` 高亮）/ `parts_readable`（从 parts JSON 抽 reasoning/文本段）/ `contains_any` / `push_filters`（session / role / 日期过滤）/ `map_raw` / `make_hit`。

## 函数关系图（谁调用谁）

```
lib.rs::initialize_backend                    （StartupStage::Runtime 之后、后台任务之前）
    └─ chat_index::ensure_chat_index_on_startup(app)        ← 触发器先于任何写入存在
           └─ ensure_chat_index(conn, false)
                  ├─ chat_history::ensure_chat_history_schema(conn)   （先保内容表存在）
                  ├─ fts_capability_probe（SAVEPOINT 幽灵行）→ 决定是否建触发器
                  ├─ triggers_present → 三个触发器缺哪个补哪个
                  └─ marker 三态回填：rebuild_index / index_rows_after

chat_history::persist_turn_history            （每次 INSERT assistant 行之前）
    └─ chat_index::ensure_chat_index_cached(conn)            ← 按库路径键控，命中即返回

tools::recall_tool::execute_recall_tool        （memory 工具原文检索执行入口）
    ├─ ChatQuery::from_tool_args(args, session_id)
    ├─ chat_index::search_chat_history(app, query)
    │       ├─ ensure_chat_index_cached（幂等补建；失败 warn 后继续）
    │       ├─ archive_search ─┬─ FTS5 MATCH + bm25（≥3 字 token）
    │       │                  └─ LIKE 兜底（≤2 字 / FTS 未喂满）← JOIN chat_history 过滤无主行
    │       └─ context_around（around > 0）
    ├─ chat_index::count_matches_across_all_sessions(app, query)   ← 仅「范围收窄且 0 命中」时
    │       └─ archive_count_all
    └─ chat_index::format_hits(hits, scope, text, session_id, total_elsewhere)

plugins::builtin（history 工具在插件路由里的转发臂）
    └─ execute_recall_tool
```

**写入侧零调用**（这是设计要点）：`chat_history` 的任何 INSERT/UPDATE/DELETE 都不调用本模块 —— 索引由触发器在 SQLite 引擎内自动维护。

## 已知问题清单

| 项 | 说明 |
|----|------|
| **中文 ≤2 字召回靠 LIKE** | 结构性限制（见约束 2），非缺陷但会随语料增大而变慢：LIKE 全表扫描且每次 `limit * 2` 条。当前量级（MB 级）可接受；若将来语料上到 GB 级需另立项（trigram 之外的分词方案）。 |
| **`parts` 体积主导索引大小** | 实测 reasoning 约为 content 的 4 倍，整体索引体积 ≈ 正文的 1.15x（裁决 §8-3）。绝对值在 MB 级，可接受；`args`（工具参数全文，上限 8192 字）进一步抬高 parts 列。 |
| **能力自检失败的降级是"静默可用"** | `fts_capability_probe` 失败时**不建触发器**、索引为空、检索退化纯 LIKE —— 功能"能用但变差"，只在 `emit_log("error","ChatArchive")` 留痕。这是刻意的 fail-safe（宁可索引缺失也不要让前端写入路径全挂）。 |
| **`INDEX_READY_PATH` 是进程级静态量** | 缓存按 `Connection::path()` 键控，但 `:memory:` 等无路径连接恒 miss（每次都真跑 `ensure_chat_index`）。生产恒为文件库，无影响。 |
| **`after` / `before` 过滤未在工具 schema 暴露** | `ChatQuery` 支持按日期过滤，但 `from_tool_args` 之外的调用方（工具）不下发这两个参数——当前是预留字段，无外部消费者。 |
| **无 IPC / UI 入口** | `rebuild_chat_index` 无前端调用方（裁决 §10「本次明确不做」第 3 项：UI 检索框独立立项）。人工重建当前只能靠测试或重启应用（启动路径会自愈）。 |
| **工具结果 8KB 截断仍不进归档** | 归档范围定义是「对话文本」（裁决 §0 术语钉死），工具 I/O 属执行细节（裁决 §7-(c) 明确本次不做）。⚠️ 截断上限 2026-10-06 已 8KB→32KB（`agent_loop.rs` `MAX_TOOL_RESULT_BYTES`），「不进归档」的裁决不变。 |

## 修改记录

| 日期 | 变更 |
|------|------|
| 2026-10-23 | **批 265 死代码清理**：`chat_history.rs` 删除本地重复手写的 `floor_char_boundary`，改用 `crate::exec_runtime::truncate::floor_char_boundary`（逐字相同且已 `pub`），同一实现单一真相源。 |
| 2026-10-23 | **批 265 小 helper 收口**：`escape_like` 提升为 `pub(crate)`，`anima/immune.rs` 删除本地复本并改 import（两处实现逐字相同，仅形参名 s/q 不同）。本文件行数不变（1619）。 |
| 2026-09-23 | **新建**。`chat_index.rs` 落地「全量对话记录检索索引」：`chat_history_fts`（external content + `tokenize='trigram'`）+ 三个同步触发器 `chat_history_fts_ai/_ad/_au` + 自愈状态表 `_yeli_chat_fts_state`；`ensure_chat_index`（形态指纹 / FTS5 能力自检 SAVEPOINT 幽灵行 / 触发器巡检 / marker 三态回填，幂等）+ `ensure_chat_index_cached`（**按库路径键控**的就绪缓存）+ `ensure_chat_index_on_startup`（`lib.rs` 在 `StartupStage::Runtime` 之后调用，保证触发器先于任何写入存在）+ `rebuild_chat_index` + `archive_search` / `archive_count_all` / `context_around` / `format_hits` / `search_chat_history` / `count_matches_across_all_sessions` 与类型 `ChatQuery` / `ChatHit` / `SessionScope`。检索 = ≥3 字走 FTS5 `MATCH` + `bm25(content×10, parts×1)`，≤2 字或未喂满时 **LIKE 兜底**合并去重；任何 FTS 失败降级纯 LIKE（**工具永不失能**）。原文检索工具从"本会话 LIKE"改为本模块的跨会话检索（2026-12-06 起并入 `memory`，入口 `execute_recall_tool`）。测试：`cargo test -p yeli-core` **1620 passed / 0 failed / 20 ignored**（基线 1594 + 26，其中 chat_index 19）；`cargo check -p yeli --all-targets` 与 `-p yeli-core` 各零警告零错误；壳层 `cargo test -p yeli` 85 passed / 0 failed；前端 `npx vue-tsc --noEmit` 零错、`node --test "scripts/*.test.mjs"` 41 passed、`npx vitest run` 90 文件 / 845 passed；真机冒烟（生产库副本）72 行、索引建立、4 字中文走 FTS 命中、2 字中文走 LIKE 兜底命中、3 个触发器就位。 |
