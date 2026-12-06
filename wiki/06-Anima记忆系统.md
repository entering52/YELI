# 06 · Anima 记忆系统

> **状态更正（2026-12-04，阶段二删码）**：梦境（`dreamer.rs` / `dream_writer.rs` / `dream_store.rs`）、性格演化（`persona.rs` / `persona_edges.rs`）、生物节律（`rhythm.rs`）三套模块**已从代码中删除**，下表与各小节中关于它们的描述仅作历史参考。替代物：`clock.rs`（本地相位 / 用户勾扰窗 / 固定情绪基线 0.1）、`llm_caller.rs`（矛盾判定用的 LLM 调用抽象）。`recall.rs` 打分已不含心境一致性（权重 0.50/0.20/0.15/0.15）。相关表（`anima_dream_*` / `anima_persona*` / `anima_fatigue` / `anima_activity_hours` / `anima_sleep_windows` / `anima_emotion_cache`）仍在库里，等阶段三迁移 DROP。路线见 [docs/重点anima.md](../docs/重点anima.md)。

模块：`src-tauri/crates/yeli-core/src/anima/`——夜璃的「灵魂」。设计文档见 [docs/记忆系统.md](../docs/记忆系统.md)。

| 文件 | 职责 |
|------|------|
| `commands.rs` | `AnimaState`（soul/repository/embedder/dreamer 等组件聚合）+ 31 个 `anima_*` Tauri 命令（计数口径：`lib.rs` 的 `generate_handler!` 注册段；含 `anima_` 前缀共 34 处定义）|
| `repository.rs` | SQLite CRUD（memories/associations/mood_log/persona 等表）|
| `embedder.rs` | 语义向量。**只有两条路**：默认 `HashEmbedder`（2/3-gram 哈希 256 维）或 `bge-small-zh` 512 维**本地 candle**（`semantic-embed` feature，默认关闭）。⚠️ **没有"API 嵌入"通路**（旧表述有误）；缺模型文件即降级 Hash（`embedder.rs:127`；旧引用 `lib.rs:887` 指的是 `resource_dir()` 兜底，与降级无关）<br>⚠️ **开 feature 只是三件事里的第一件**（实测：这台机器上 `%APPDATA%\com.fg.yeli\models\` 是空目录，仓库里也不带权重 —— `src-tauri/resources/models/` 只有 `README.md` 与 `expressions.example.json`）：① 编译期 `--features semantic-embed`；② 把 `config.json` + `tokenizer.json` + 权重文件（文件名由 `EmbedderKind::model_file()` 决定）放进 `anima.embedding.modelDir`，**默认目录与 Live2D 用户上传共用**（`src/lib.rs:937-946`、`anima/commands.rs:1255-1266`）；③ 配 `anima.embedding.modelSha256` —— 空串一律不放行（`embedder.rs:148-150`，"信任边界不给默认放行"）。⇒ 三件缺一件就永远跑 Hash，这也是 R5 的**量级**至今没有实测数字的原因（并解释了 §7.49 那条"semantic-embed 无人编译"为什么长期没暴露）|
| `soul.rs` | 情绪估计 `estimate_emotion`、回忆强化 `reinforce`、心境扰动 `perturb`；**艾宾浩斯保留度 `retention` = `e^(-Δt/S_eff)` 与归档判定 `should_archive*` 也在本文件**（`soul.rs:36-49,85-140`）；心境 EMA 内核在 `soul.rs:187-228` |
| `recall.rs` | 五维加权检索 `recall()`（权重 0.40/0.20/0.15/0.10/0.15）|
| ~~`mood.rs`~~ | **该文件不存在**（旧表述有误）。心境引擎在 `soul.rs:187-228`（EMA、负面偏差：坏事件冲击 0.25 > 好事 0.15、每 5min 向基线衰减）+ 模型定义在 `model.rs:143-161` |
| `dreamer.rs` | 梦境整合：每 30min（深睡 20min / 省电 40min）多阶段——**Phase 1 遗忘归档（`ArchivePolicy` 细粒度）→ 聚类≥3 条生成 dream 感悟 → openness 调制概率的潜意识打捞（importance 优先）**，spawn_blocking |
| `spontaneous.rs` | **自发想念**守护循环（泊松过程 + 贝叶斯 + 冗余闸门，2026-08-31）：NHPP 60s tick 抽样「突然想你了」；Gamma-Poisson 后验从 owner 回应在线学习基础速率；生成消息经 embedding 余弦冗余闸门后按感知路由分发（IM 直发 / hub 会话 / 轻气泡），全部路径落 chat_history（source=`spontaneous`）；贝叶斯反馈游标用 `persist_turn_history` 返回的**精确 rowid**（并发落库不拿错行污染学习）；日限计数按本地自然日（YYYYMMDD）翻转 |
| `persona.rs` | **大五人格（OCEAN 5 维）EMA 聚合** `aggregate`（含置信度 `conf=1-e^(-n/30)`、锁定/重置/审计）+ 摘要产出 `build_summary`（注入 prompt）+ **六条调制公式**（`optimism_archive_threshold` / `sensitivity_arousal` / `openness_wander_steps` / `openness_salvage_prob` / `conscientiousness_reinforce_multiplier` / `sociability_assoc_delta`）+ 灰度唯一入口 `active_modulators`。后台周期聚合挂在 mood 心跳（`src/lib.rs:976-1003`，`reason="periodic"`）。详见下节「性格→行为调制接线」|
| `rhythm.rs` | 作息节律（疲劳/活跃时段/睡眠窗口表）；`emotion_noise` 是**疲劳改 arousal** 的那处（`rhythm.rs:280-290`）——与 persona 的 `sensitivity_arousal` 同改一个量；**定序已裁定（§7.238）：调制先、疲劳噪声后** |
| `relations.rs` | 关系演化 `evolve_local_relation`（`anima_relations` 表，`local:owner` 条目，`relation-changed` 事件）|
| `graph.rs` | 联想图查询（`anima_graph_query` keyset + BFS，供星图）|
| `ann.rs` | ⚠️ **不是"近似邻检索"**：平铺内存**精确**余弦缓存（`ann.rs:6-13` 明确否决 `hnsw_rs`），四路并集出候选集。列在这里只是因为同属向量侧；描述成 ANN 会让人误判容量上限与召回率 |
| `immune.rs` | 记忆免疫（撤销/恢复/主题隔离 + **矛盾→修订链路**：L1 候选挑选 `pick_conflict_candidates` → L2 判定 `judge_conflict` → 事务化 `apply_revision`）|
| `backup.rs` | 导出 JSONL（`anima_export`）|
| `db.rs` | 库初始化与 schema 迁移（`anima_schema_migrations` 版本表）|
| `model.rs` | 领域模型 |

## 写入链路（remember）

```mermaid
flowchart TD
    subgraph WRITE["写入：anima_remember（单真相源管线）"]
        direction LR
        W1["embedder.embed()<br/>语义指纹"] --> W2["soul.estimate_emotion()<br/>自动标情感"] --> W3["repository.insert()<br/>写 SQLite"] --> W4["top-3 相似<br/>建联想边"] --> W5["mood.perturb()<br/>扰动心境（负面偏差 0.25>0.15）"]
    end
    subgraph RECALL["检索：anima_recall"]
        direction LR
        C1["embed(query)<br/>+ mood.current()"] --> C2["五维加权排序<br/>语义40 鲜活20 重要15<br/>近因10 心境一致15"] --> C3["soul.reinforce_scaled()<br/>回忆即强化<br/>（乘子=边④尽责度）"] --> C4["Hebbian 联想增强<br/>相邻结果两两 +0.1"]
    end
    subgraph BG["自主循环（常驻后台）"]
        B1["dreamer · 默认 30min<br/>（夜间 20min / 省电 40min）<br/>遗忘归档→聚类≥3 生成 dream<br/>→30% 概率潜意识打捞"]
        B2["mood 心跳 · 5min<br/>（省电 ×2 → 10min）<br/>向节律相位基线回归"]
        B3["rhythm<br/>作息状态推进"]
    end
    WRITE -.->|"写入的记忆成为<br/>后续 recall 候选"| RECALL
    BG -.->|"遗忘/整合/心境<br/>改变检索分布"| RECALL
```

单真相源约束：前端 remember、工具 `memory_write`、回合自动 `turn_persist` 全部走同一条 `anima_remember` 管线。

> **`memory_type` 词表（2026-10-22 批 242）**：合法值 `episodic` / `semantic` / `procedural` / `dream`，由 `MemoryType::ALL` 派生（schema enum、错误文案同源）。回合分析器的 kind（`situation` / `fact` / `preference`）**不是**该字段取值——偏好与事实用 `semantic`，发生的具体事情用 `episodic`；工具执行器不接受 kind 别名。

## 自主循环（常驻后台）

| 循环 | 周期 | 内容 |
|------|------|------|
| dreamer | 默认 30min（夜间 1200s / 省电 2400s，dreamer.rs）| 三阶段梦境（见上）|
| mood 心跳 | 300s（省电 ×2 → 600s，lib.rs 心跳循环）| 向节律相位动态基线回归（morningBump/nightDip）|
| spontaneous | 60s tick（spontaneous.rs；`spontaneous.enabled` 2026-10-14 起默认开）| NHPP 泊松抽样 + 九步触发管线（见 spontaneous.rs）|
| rhythm | — | 作息状态推进 |

### spontaneous 触发管线（闸门链，便宜→贵）

```mermaid
flowchart LR
    A["① 深夜/睡眠窗<br/>λ=0（硬勿扰）"] --> B["② 不应期 4h<br/>③ 日限频"] --> C["④ 泊松抽样<br/>p = 1-e^(-λΔt)"]
    C --> D["⑤ 拉最近 10 条对话<br/>+ EnvSnapshot"]
    D --> E["⑥ LLM 生成（persona+感知关联<br/>空工具集 · temp 0.9）"]
    E --> F["⑦ 冗余闸门<br/>cos ≥ dedup 阈值 → 扣下"]
    F --> G["⑧ 路由分发"] --> H["⑨ 落库 + 贝叶斯反馈登记"]
```

* **λ(t) = 后验均值 × 节律相位(Night=0) × 亲密度 × 交互衰减 × 心境**——所有因子锚定既有状态（rhythm/relations/chat_history/mood），后验均值钳制 [0.2, 3] 条/天（下限防清零、上限防正反馈刷屏）。
* **交互衰减双向**：刚聊完 0.1 → 6h 想念高峰 1.0 → 一天后指数衰减至 0.2 底；无任何会话历史 = 0（素未谋面不「想你」）。
* **贝叶斯反馈**：发出后 owner 在 48h 内任何会话说过话 → α+1；冷落 → β+1（Gamma-Poisson 共轭）。闸门链失败（冗余扣下/生成失败/路由无渠道）不登记触发，不消耗日限。
* **路由**（消费 `EnvSnapshotCache`——感知闭环的决策侧）：锁屏/离开 ≥10min → IM 直发；hub 聚焦（前台进程 = 本进程）→ 落库当前会话；其余 → show_float 气泡 + 落库。**所有路径都进聊天记录**。
* **鲁棒性（2026-09-01 code review L8-L12）**：路由判定在 LLM 生成后**重取**感知快照（防数十秒前陈旧锁屏判定错发 IM）；`pick_im_channel` 拆为 conn 锁内查最近 IM 渠道 + 锁外配置回退（防 conn→config 锁序死锁）；`load_state` 区分空态与故障（`Ok(None)` = 首次运行尚无状态行，属正常空态**不告警**；`Err` = 查询/解析真失败 → 告警并置 `last_fired_at=now` 抑制首窗口，默认态不应期失效兜底）——原实现把 `QueryReturnedNoRows` 一并格式化成「查询失败」，使首发日志误报 WARN「状态加载失败」，把排查引向错误方向；IM 回执超时按「结果未知」已发登记（防重复发送）；`owner_key` 复用 im_send.rs 单一真相源。

后台任务随应用生命周期常驻，**无对外 stop/start 命令**；取消只靠 `anima_running: AtomicBool` 在关机路径翻转（+ `reembed_cancel`）。

## anima_* 命令（31 个）

remember / recall / get_mood / reflect / dream_now / dream_logs / wander / stats / clear_all / delete_memory / get_embedding_status / start_reembed / stop_reembed / set_embedder / graph_query / graph_detail / get_persona / estimate_persona_now / lock_persona / reset_persona / get_rhythm / set_battery_saving / memory_erase / memory_restore / memory_list_revoked / memory_history / relations_list / relation_interact / **relation_delete** / export

> 计数口径 = `lib.rs` 注册段里的 anima 命令数（旧版写 29，漏了 `relation_delete` 等）。另有 3 个 `anima_` 前缀命令定义在感知侧（`session_loop/perception/commands.rs`）：`anima_deferred_care_list` / `anima_care_decisions` / `anima_perception_stats`，全仓含前缀共 34 处。

## 数据表（SQLite，anima_ 前缀，共 23 张）

`anima_memories`（记忆主表，**2026-12-01 新增 `expires_at` 列**：situation 类瞬时记忆写入时打 TTL，到期退出 world_state 旁路与主召回）、`anima_associations`（联想边）、`anima_mood_log`（心境时序）、`anima_persona`（模板 key KV）、`anima_dream_clusters` / `anima_dream_log` / `anima_dream_budget`（梦境）、`anima_emotion_cache`、`anima_persona_traits` / `anima_persona_audit`、`anima_fatigue` / `anima_activity_hours` / `anima_sleep_windows`（节律）、`anima_audit_log`、`anima_relations`（关系）、`anima_memory_subjects`（记忆主题隔离）、`anima_schema_migrations`（Anima 侧迁移版本表，`CURRENT_VERSION`）、`anima_deferred_care`（延迟关怀素材池，**在跑**）、`anima_llm_budget`（后台 LLM 预算，按 scope 分账；A2A 远端调用亦记于此）、`anima_care_decisions`（关怀决策审计）、`anima_perception_stats`（感知标定统计）。另有 `spontaneous_state`（自发想念后验/不应期/日限单行 JSON 快照，spontaneous.rs 幂等建表）。**`anima_memory_candidates` 已于 2026-12-01 删除**（生产恒空表，见下节原文已更正）。

> 计数口径：`anima/db.rs` **排除 `#[cfg(test)]` 后**的 `CREATE TABLE` 数，并与活库 `sqlite_master` 里 `anima_%` 实测一致。本文旧版写「27」是把测试区的建表语句一并计入——数表数量要以数据库为准，正则扫源码会连脚手架一起算。**2026-12-01**：`anima_memory_candidates` 表删除，此前记录的「23」这一基数已随之变化，需重新对账活库 `sqlite_master` 才能给出准确值，本文暂不写死新数字。

## 性格 → 行为调制接线（2026-09-24，v1.4 补完）

规格 `docs/记忆系统.md` §14 的取向是「**性格有后果**：乐观的人真的会更快忘掉坏事，这不是文案，是 `should_archive` 里的一个数」。此前六个调制公式全部写好在 `persona.rs`，却**无人调用**（`optimism_archive_threshold` 虽被 `soul.rs:91,138` 消费，但唯一生产入口 `dreamer.rs` 给它传字面量 `0.0`）⇒ OCEAN 只读不生效。本轮补齐，并立一条纪律：**调制量的读取只有一个入口**。

| 边 | 公式（规格） | 接入点 | 状态 |
| --- | --- | --- | --- |
| ① optimism → 负面记忆归档阈值 | `clamp(0.05 + 0.02*optimism, 0.03, 0.07)` | `dreamer.rs` Phase 1 `should_archive_policy` | ✅ 已接 |
| ③a openness → REM 打捞概率 | `clamp(0.3 + 0.3*openness, 0.15, 0.6)` | `dreamer.rs` Phase 3 | ✅ 已接（原为硬编码 0.3）|
| ③b openness → wander 缺省步长 | `clamp(round(4 + 4*openness), 2, 8)` | `commands.rs::anima_wander`（显式传入的 steps 仍优先）| ✅ 已接 |
| ⑤ sociability → Hebbian 联想边增量 | `clamp(0.1*(1+0.2*sociability), 0.06, 0.14)` | `retrieval.rs` 副作用段 `upsert_association` | ✅ 已接（原为裸 0.1）。⚠️ **只这一处**：写入时 top-k 建边权重是 `sim*0.5`（相似度语义），不该被社交倾向影响 |
| ⑥ persona → system_prompt | `build_summary`，「## 我的性格」在「## 相关长期记忆」**之前** | `ai_chat/stream.rs::prepare_turn_context`（spawn_blocking，R2.5.4）| ✅ 已接 |
| ② sensitivity → 自动估计 arousal | `clamp(raw + 0.15*sensitivity, 0, 1)` | `commands.rs::anima_remember` 自动估计分支（`input.arousal.unwrap_or_else(..)`，闭包外经 `active_modulators` 取量）| ✅ 已接（§7.238）|
| ④ conscientiousness → reinforce 增长 | `growth = 1 + (1-r)*2.5 * clamp(1+0.1*cons, 0.8, 1.2)` | `retrieval.rs` 解析乘子 → 穿透 `recall::recall` → `soul::reinforce_scaled` | ✅ 已接（§7.242）|

**边②的定序（已裁定，§7.238）**：`sensitivity_arousal` 作用在**自动估计的原始 arousal** 上，**疲劳噪声在其后**（`emotion_noise`）。理由：规格 ② 的钳制操作数逐字写的是 `raw_arousal`（噪声前那一个）；且敏感度是稳定的人格增益（估计阶段）、疲劳噪声是瞬时"felt"扰动（体感阶段），扰动必须最后落地，否则其随机贡献会被随后的确定性再钳制部分吞掉。**显式传入 arousal 的分支不施加调制**（规格原话「显式传入优先」）——判据见 `persona_edges.rs`。

**边④的定序（已裁定，§7.242）**：`persona::conscientiousness_reinforce_multiplier(cons)` **只返回规格 :2159 的内层乘子** `clamp(1+0.1*cons, 0.8, 1.2)`，整条 `1 + (1-r)*2.5*乘子` 由 `soul::reinforce_scaled` 承接（与其 doc 一致）。此前停手是因为旧形态 `conscientiousness_reinforce_growth(growth_scale, cons)` 把 `clamp(0.8,1.2)` 施加在**整条 growth** 上、形参 `growth_scale` 又被当 `r` 用 ⇒ 照字面接线会把 `(1-r)*2.5` 乘两遍、并把增长压进 `[0.8,1.2]`。裁定走"改函数就规格"（另一条路"保留整条 growth、不走 `reinforce_scaled`"要把 `retention` 计算重复一遍，与既有的单一强化入口分叉）。**关闸等价**：`cons=0` ⇒ 乘子恰为 `1.0` ⇒ 与旧 `reinforce`（内部固定 1.0）逐位相同。

**灰度总闸**：`anima.persona.modulationEnabled`（默认 **false**）+ `modulationScale`（`[0,1]`）。全部边经 `persona::active_modulators(conn, cfg)` 取数——**关闭时返回全零**，而每条公式形如 `base + K*trait`，`trait=0` 即恒等。回归锚 `test_modulation_off_is_bit_for_bit_identical_to_pre_wiring` 逐个断言 trait=0 时六个公式**等于接线前的硬编码值**（0.05 / 0.3 / 4 步 / 0.1 / 原样透传 / 乘子 1.0）。默认关的理由是规格自己算过：`optimism=+1` 叠加 v1.5 疲劳折扣后最快 **1.9 天**归档、遗忘加速约 3 倍、表现为**成批记忆被归档**——不可逆的用户数据形态变化。

**`locked` 与 `modulation_enabled` 是两件事**（规格 `:2167`）：`locked=true` 冻结**聚合**（值不再更新）但已算出的值**仍参与调制**；`modulation_enabled=false` 关的是**调制本身**。别混用。

**接线锚**：`test_modulation_edges_are_actually_wired` 扫 `dreamer.rs` / `retrieval.rs` / `commands.rs` / `stream.rs` 四个消费方，断言它们确实经上述入口取调制量、且旧硬编码字面量不得复活（已做负向验证：把 `mods.optimism` 改回 `0.0` 会立刻变红）。**⚠️ 子串锚的洞（2026-09-30 由对抗评审 R1 实测后收紧）**：`contains("…_multiplier")` 这类**子串锚**挡不住「保留函数调用、把实参钉成常量」——`conscientiousness_reinforce_multiplier(0.0)` / `let sens = 0.0` 都能让整仓 1895/0/EXIT=0 一声不响。故 ②④ 两条边各加一条**实参形态**判据（`persona_edges.rs`）：②断言 `let sens = persona::active_modulators(`（取值来源本身）、④断言实参逐字为 `conscientiousness_reinforce_multiplier(mods.conscientiousness)`。两枚变异（MD/ME）各自只让对应那条红。这条锚的存在理由是本模块的历史病灶——公式级测试一直全绿，却证明不了"有人调用"（`retrieval.rs:772` 的记录：「aggregate 13 个键全空转，测试照样全绿」）。

**候选池（`anima_memory_candidates`）已删除（2026-12-01）**：感知关怀规格曾设想"低价值候选先攒着、待定再晋升"，但**定稿换了机制**——`candidates.rs` 模块头自述「定稿的处方不是少写，而是**分级写入 + 低档不注入**」，达成"长期记忆不能变成操作日志"靠的是 `immune::memory_injectable`（在 `stream.rs` 注入前把关，已有纯函数 `filter_injectable_memories` + 回归锁），不是攒着待定。`MemoryVerdict::Defer` 从未有落池方（`insert_candidate` 生产零调用），LLM 路径更是永不 `Defer`——既然判据存在但落库侧从未激活过，这张表、它的建表迁移、`insert_candidate`/`list_pending_candidates`/`decide_candidate`/`purge_candidates_before` 四个函数、`CareExport.candidates` 导出字段，连同 `backup.rs` 的对应导出分支与 `repository.rs::clear_all` 的清空语句，一并删除。真正在跑的池仍是 **`anima_deferred_care`（素材池）**。`MemoryVerdict::Defer` 这个判据本身保留（三态互斥穷尽的边界仍需要它），只是不再有人配一张落池表——**不要"顺手接线"复活它**，那等于复活一个被评审否决的机制。

## 全量对话记录 vs 语义蒸馏记忆（2026-09-23，**职责分工，不可混淆**）

「记忆」在夜璃里是**两件事**，各自有独立的库、工具与语义。用户口径的「长期记忆 / 全量记忆」指的是**前者**（逐字、不去重），anima 是后者（提炼、去重，本质是**语义召回专用**）。

| 维度 | **全量对话记录**（归档） | **语义蒸馏记忆**（anima） |
|------|------------------------|------------------------|
| 载体 | `chat_history` 表 + `chat_history_fts` 索引 | `anima_memories`（`anima_*` 表族） |
| 工具 | `memory`（单一回忆入口：语义蒸馏召回 + `exact`/`session`/`around` 触发的跨会话逐字检索，FTS5 trigram + ≤2 字 LIKE 兜底） | `memory_write`（写入） |
| 内容 | 逐字原文（`content` + `parts`） | LLM 抽取的事实/结论 |
| 去重 / 遗忘 | **不去重、不合并、不蒸馏、不遗忘**（仅用户在 UI 显式删除才消失） | 会去重、合并相似语义、按遗忘曲线归档 |
| 写入 | 前端 `insertMessage`（user 行）+ Rust `chat_history::persist_turn_history`（assistant 行） | `anima_remember` 单真相源管线（前端 remember / `memory_write` / 回合自动 三路同一管线） |
| 实现位置 | Rust `yeli-core/src/chat_index.rs` + `chat_history.rs`，见 [FN-13](fn/13-chat_index.md) | Rust `yeli-core/src/anima/`，见 [FN-04](fn/04-anima.md) |

**查找顺序（三层，写进工具文案）**：① 自己上下文里已有的消息 → ② 当前会话（`memory` 的 `session:"current"`，找回被裁掉/折叠掉的原文）→ ③ 全量对话记录（`memory` 的 `session:"all"`，跨会话逐字）。第一层免费（消息本就在上下文里），第二/三层由同一个工具一次完成（`all` 是 `current` 的超集，结果逐条标注 `[本会话]`+session_id+时间）。（2026-12-06 起原独立的原文检索工具已并入 `memory`，返回 JSON 中的 `"source": "history"` 只是数据源标签。）

**索引形态（三条「不可改」约束，改前必读 [FN-13](fn/13-chat_index.md)）**：① 分词器必须 `trigram`（`unicode61` 对中文按排版分词，双字词静默漏）；② ≤2 字中文查询必须走 LIKE 兜底（trigram 结构性失效）；③ 不得用 `SELECT count(*) FROM chat_history_fts` 判断"是否已回填"（external-content 全表扫描读的是内容表）。

**旧「文件记忆索引」已退役（2026-09-23）**：`memory_meta` / `memory_fts`（原为 `.md` 文件记忆的索引）**物理 DROP** —— 实测 0 行、0 读者、形态结构性坏（contentless + `unicode61`），且 `memory_meta.body` 存 `.md` 全文构成隐私残留。前端 `memorySearch.ts` 收敛为**纯路径工具**，checkpoint 干渠不动。迁移版本：`CHAT_HISTORY_MIGRATIONS` **v7**（`chat_history` 加 `meta` 列）、`TABLE_MIGRATIONS` **v8**（DROP `memory_meta`）/ **v9**（DROP `memory_fts`）——两表 0 行，无数据损失。详见 [11-数据存储与配置](11-数据存储与配置.md) 与 [FN-06](fn/06-前端-api-core.md)。

## 记忆星图（v1.3）

- **数据侧**：`anima_graph_query`（分页 BFS + keyset 游标，**服务端不查 embedding 列**）/ `anima_graph_detail`（单节点详情）。
- **星图参数（`anima.starmap.*`）**：`enabled=true`、`colorBlindSafe=false`、`showArchived=false`、`minStrength=0.3`、
  `maxNodes=2000`（**累计节点上限**）、`lodThresholds=[800,2000]`（**同一二元组喂边 LOD 与节点 LOD 两条轴**）、
  `ripple.hopIntervalMs=350` / `decay=0.6` / `durationMs=1400`、`force.iterationsPerFrame=1`（钳 [1,8]）/
  `temperatureDecay=0.95`（钳 [0.1,1]）、`page.limit=500`。
  > ⚠️ **2026-09-22 接线前的实际值**（差异即本轮的行为变化）：节点 LOD 下档 `1000`（现 `800`）、累计节点上限 `3000`（现 `2000`）、
  > 星图节点 lightness `55`（现 `60`，与列表 orb 统一）、前端 `limit: 300`（现 `500`，原值使 `page.limit` **静默失效**）。
  > **热更新**：改这些键**无需重启应用**（`useStarMap` 的 `onConfigChanged` 新增 `anima.starmap.` 前缀分支）。
  > ⚠️ `timeline.bins=50` **未实现**（分桶从未实现，死 ref 已删）；`force.k` / `render.*` **按设计不进配置**（常量公式）。
- **配色**：`render.hue/sat/alpha` 公式落点收敛为 `src/core/memoryColor.ts` **单一来源**（星图节点 + 设置页列表 orb 共用，
  含色盲分支），公式本身**不是配置项**（`docs/anima-design/v1.3.md:333`）。
- 逐键读取点与缺口清单见 `docs/anima-design/配置键对照审计_20260922.md`。

## 事件

`anima://dream` `anima://reembed-progress` `anima://embedder-status` `anima://dream-budget` `anima://graph-activation` `anima://graph-changed` `anima://persona-changed` `anima://rhythm-state` `anima://memory-revoked` **`anima://memory-revised`** `anima://relation-changed` `anima://relation-deleted`

> ⭐ **`anima://memory-revised`**（2026-09-22 新增，v1.6 矛盾→修订链路）：`MemoryRevisedPayload{memoryId, supersededId, revision, confidence}`。
> **四点齐全** = Rust 常量（`events.rs:60`）+ payload（`events.rs:93`）+ ts-rs 绑定（`bindings/MemoryRevisedPayload.ts`）
> + 前端（`types/events.ts:108` / `api/anima.ts:onMemoryRevised` / 消费点 `views/settings/MemoryEraseCard.vue:112-116`）。
> ⚠️ 消费点只做「列表失效重取」；「已修订/已降权」徽章与版本历史 UI **未实现**。
> 配套配置键（`anima.conflict.*`，2026-09-22 接线）：`minCosine`（`Option`，未配置时跟随 `anima.embedding.thresholds` 查表）、
> `llmJudge`（**默认 `false`**，灰度——文档原写 `true`，显式偏离）、`llmConfidence=0.8`。
> `llmJudge=false` 时 L1 候选**只记日志、不动数据**。

## 测试

`anima/e2e.rs`（768 行，12 个 mock e2e）：真实 SQLite 文件 + 完整 command 调用链，覆盖情绪估计、recall 强化、负面偏差基线测量、wander、reflect、dream 三阶段、delete 幂等、export、clear_all、全生命周期串行、未初始化报错。

## 修改记录

| 日期 | 变更 |
|------|------|
| 2026-10-22 | **`memory_write` 的 `memory_type` 契约补 enum（批 242）**：真机里模型按回合分析器 kind 词表传 `preference` 被拒后重试。`MemoryType` 增 `ALL`；schema enum 与错误文案由 `memory_type_enum()`/`memory_type_hint()` 派生；参数描述写明偏好/事实用 `semantic`、kind 词不是本字段取值。执行器仍拒绝 kind 别名（有意）。先红后绿：core 1946/0/25，`tools/mod.rs` 1540 行持平。详见账本 §7.262。 |
| 2026-09-30 | **调制链补齐 ②④ 两条边 ⇒ 7/7（§7.238 + §7.242）**。② `sensitivity → arousal`：接在 `commands.rs::anima_remember` 的**自动估计分支**（不是此前猜的 `rhythm.rs`/`soul.rs`/`perception/`）——`input.arousal.unwrap_or_else(\|\| persona::sensitivity_arousal(auto_a, sens))`，`sens` 在闭包外经 `active_modulators` 取（闭包内 `guard` 已持锁，parking_lot 非重入）。**定序裁定**：调制先、疲劳噪声后（规格 ② 的钳制操作数逐字是 `raw_arousal`）；显式传入的 arousal 不经调制（规格「显式传入优先」）。④ `conscientiousness → reinforce`：**裁定走"改函数就规格"** —— `conscientiousness_reinforce_growth(growth_scale, cons)`（把钳制套在整条 growth 上、形参又被当 `r` 用）改名为 `conscientiousness_reinforce_multiplier(cons)`，**只返回内层乘子** `clamp(1+0.1*cons,0.8,1.2)`；`retrieval.rs` 在调用点解析一次后穿透纯函数 `recall::recall(..., reinforce_scale)` → `soul::reinforce_scaled`。**关闸等价**：`modulationEnabled=false` ⇒ mods 全零 ⇒ 乘子逐位 `1.0` ⇒ 与旧 `reinforce`（内部固定 1.0）逐位相同（行为锚：同批记忆传 1.0 vs 传 `multiplier(0.0)` 结果 `to_bits()` 相等）。判据落在新文件 `anima/persona_edges.rs`（`persona.rs`/`commands.rs`/`rhythm.rs` 均在 `file-size` 棘轮基线上，净 ≤ 0）。**壳层同步**：`src/lesson_phase0.rs` 的实验复刻也直接调 `recall::recall` ⇒ 补传冻结基线 `1.0`（`cargo test -p yeli --lib` 曾以 **E0061** 报出——只跑 `yeli-core` 会漏掉这类壳层断裂）。 |

| 2026-09-26 | **R5 的量级：锁内剩余第一次有实测数，而语义嵌入这条路原来缺的是 provisioning（评审 §7.50，批次 44）**。真 BGE 权重这台机器上没有（`%APPDATA%\com.fg.yeli\models\` 空目录，仓库也不带），所以"一次前向推理几毫秒"这条分子**仍然没测**；但**后果**可以不需要权重就定价 —— 缺的测量工具自己写：新测试 `r5_pricing_holds_the_lock_for_sql_only_not_for_embedding` 注入一个"调用即睡 120ms"的 embedder 走**生产函数** `insight_is_novel`，另开一条竞争者线程反复抢同一把连接锁，记录最长等待。三段结果（真 SQLite + 200 条 dream 行）：旧形状 **120.19ms**（反证段，保证判据不是空转）／生产形状 **13.21ms**（闸门墙钟 136.45ms ⇒ 120ms 的嵌入成本 100% 落在锁外）／纯 Hash（今天真实跑的）**8.91ms**（墙钟 11.19ms）。<br>**由此得到的下一条线索**：修完"锁内做嵌入"后锁内剩余**不是 0** —— 但本节原先把它归给"≈45µs/行的 `load_dream_memories` SELECT"，**该归因已被第四十五批复测否掉**（评审 §7.51）：把线上同一份 DDL 与 7 条索引搬进内存库、插 200 条 dream 行跑同一条 WHERE，SQLite 侧 p50 只有 **0.82ms（含 1KB blob 列）/ 0.37ms（不取 blob）≈ 2–4µs/行**，`COUNT(*)` 走索引 0.048ms ⇒ 那 8.91ms 的大头是 **Rust 侧逐行 blob→`Vec<f32>` 解码，且量在 `targetdebug` 的测试二进制里**。真实库现状：`anima_memories` 50 行、**dream 0 行** ⇒ 这条 SELECT 今天返回空，谈不上风险。<br>⚠️ 但复测量到一条**真的**缩放形状：`EXPLAIN QUERY PLAN` 显示该 SELECT 用 `idx_anima_graph_scope (embedding_model, is_archived, is_revoked, importance DESC, id)`，**`memory_type` 不在索引里** ⇒ 先取"该模型下全部未归档记忆"再逐行过滤 dream ⇒ 表大了等于锁内扫全表。要治 R5 剩余该动这里（索引补 `memory_type`／dream 单独分页），**不是**把 SELECT 挪出锁 —— 属性能决策，未动。<br>⚠️ **修掉一句冒充测量的措辞**：上一批那条机制锚的注释写着"BGE 前向推理是几十至上百 ms 量级"——无出处，且与本仓设计文档的"单核 <10ms 每条"（`docs/anima-design/v1.1.md:14`，同样没有测量方法）互相矛盾；两个数都没测过，注释不再当地基用。<br>**根因层的新东西**：语义嵌入要三件同时到位（编译期 feature ＋ 权重/`config.json`/`tokenizer.json` 放进 `anima.embedding.modelDir`（默认与 Live2D 用户上传同目录）＋ `anima.embedding.modelSha256` 非空，空串不放行），而这三步**仓里从没写成流程** ⇒ 这条链从来没被任何人跑起来过，也正是 §7.49"semantic-embed 无人编译"能长期不暴露的原因。已把三步写进本页 `embedder.rs` 行（并修掉一处把降级落点引到 `lib.rs:887` 的错引用——那行是 `resource_dir()` 兜底）。 |
| 2026-09-26 | **修掉 `BgeEmbedder::embed` 的注意力掩码用反（评审 §7.52，批次 46）—— 这条只在 `semantic-embed` 打开时才存在，而它从没被执行过**。原代码 `let mask = ids.zeros_like(); model.forward(&ids, &mask, Some(&mask))`，而 candle 的签名是 `forward(input_ids, **token_type_ids**, attention_mask)`（`candle-transformers-0.9.2/src/models/bert.rs:495-500`）⇒ 同一个全 0 张量被当两样用：当 type ids 恰好对（单条序列无 padding），当 attention mask 就错 —— candle 的 `get_extended_attention_mask`（`bert.rs:515-528`）算 `(ones−mask)*f32::MIN`，全 0 掩码 ⇒ 每个注意力分数都变成 `f32::MIN`（f32 下 `score+MIN` 精度全丢）⇒ softmax 给出行内**严格均匀**的权重 ⇒ CLS 向量退化成"全部 value 的平均"，等于把注意力关掉。**不报错、不 NaN、六条 Err 分支一条都不触发** ⇒ 若上了真权重，症状只会是"检索质量莫名其妙差"。<br>修法：改名 `type_ids` 并把 `attention_mask` 传 `None`（candle 自己填 `ones_like`，`bert.rs:503-506`）。<br>⚠️ **证据边界**：链条前两步是逐字读 candle 源码，最后两步（精度塌陷⇒均匀注意力）是 f32 算术**推导**，**没有跑过** —— 跑它需要权重，本机没有（§7.51）；本批只做 `--features semantic-embed` 的编译验证。回归网用最弱的一种：静态锚 `feature-gate.test.mjs` 第 5 条钉住调用形状（第 2、3 参不得同一张量、第 3 参必须 `None`），它防"以后被改回去"，不证明语义正确 —— 要证明得先有假权重夹具。<br>**为什么这条值得单独记**：它是"没人编译 ⇒ 没人读 ⇒ 静默错"这条链的具体定价样本，也说明**把 feature 挂进 CI 并不够**（§7.51：打开后测试条数一条没多）。 |
| 2026-09-26 | **R5 的机制在一处被证实并修掉：dream 新颖度闸门把嵌入计算放在了全进程唯一的连接锁里（评审 §7.46，批次 39）**。`dream_once_inner` 生成洞见后要过新颖度闸门，原形状是 `let c = conn.lock();` → `load_dream_memories(&c, kind)` → **在同一个 guard 作用域里** `embedder.embed(insight)` → O(n) 余弦扫描。`conn` 是 `parking_lot::Mutex<Connection>` 全进程唯一连接（vendor fork 强制 `max_connections=1`，见 [11]），召回查询也要拿它 ⇒ 做梦每产一条洞见，对话召回就要等一次前向推理 + 一次全表扫描。修法：闸门抽成 `insight_is_novel(conn, embedder, insight, threshold)`，**embed 与余弦扫描都在锁外**，锁内只留那条 SELECT；`Err(_) => true` 的降级方向原样保留。<br>⚠️ **可复用的测法**："锁内不许做 X"这类不变量，用一个**在被调用时反查锁状态的假依赖**最直接——探针 `impl Embedder { fn embed(&self, _) { if self.conn.try_lock().is_none() { blocked=true } … } }`：调用方还持锁 ⇒ `try_lock()` 失败 ⇒ 断言红。**对着原实现跑就是 FAILED**，改完才 PASSED，所以 R5 从"欠运行时数据"升级成了有可复现失败测试的机制证明。写得出来的前提：`Mutex<T>: Sync` 只要求 `T: Send`，而 `rusqlite::Connection` 是 `Send + !Sync`；parking_lot 的 `try_lock()` 返回 `Option`（std 返回 `Result`）。<br>普查先行（先量再判）：扫 `anima/` 全部 `.rs` 的 `.lock()` 作用域，只有 8 处命中"锁内有 embed/await"，其中 5 处在 `#[cfg(test)]`、1 处 `spawn_blocking` 临时量、1 处导出路径 ⇒ "到处都在锁内算嵌入"被否掉，只有这一条是真的（采集器没截测试段 = §7.42 那条教训重现）。**没销账的部分**：本批证的是机制不是量级——默认 `semantic-embed` 关闭时 embedder 回落 Hash（µs 级），打开 BGE 后的真实毫秒数仍需真机数据，R5 的量级继续挂着。 |
| 2026-09-24 | **v1.4 性格调制接线（5 条边）+ 灰度总闸**：新增「性格 → 行为调制接线」节。`persona::active_modulators` 成为调制量唯一入口（`anima.persona.modulationEnabled` 默认 false ⇒ 全零 ⇒ 六条公式恒等，回归锚逐个对回接线前硬编码值）；已接 ①归档阈值 / ③a打捞概率 / ③b漫步步长 / ⑤Hebbian 增量 / ⑥性格块进 prompt；**②④刻意未接**并写明理由（②需与 `emotion_noise` 定序、④函数与规格互相矛盾）；`test_modulation_edges_are_actually_wired` 做接线锚并已过负向验证。修两个缺陷：`build_summary` 内部读 `PersonaConfig::default()` 致 `summaryMaxChars`/`summaryMinConfidence` 静默失效（改由调用点传入）、`build_summary` 用**字节**比字符预算（中文门槛被放大约 3 倍，改按字符）。补 PR-10 缺失的两条回归锁：落库层 `test_llm_success_always_persists_memory`（真 SQLite 断行数，覆盖门 Deny 分支）、接线层 `filter_injectable_memories` 纯函数 + `test_trace_memory_not_injected`。`inject_mark` **保留**（其注释明确记录"与筛选是两件事、将来标注置信度会用到"，尊重既有决定）。 |
| 2026-09-24 | 更正本文 5 处与代码不符的表述：① `mood.rs` **文件不存在**（心境内核在 `soul.rs:187-228`）；② `embedder.rs` **无"API 嵌入"通路**（只有 Hash 与本地 candle）；③ `ann.rs` **不是近似邻检索**（平铺内存精确余弦，注释明确否决 `hnsw_rs`）；④ `anima_*` 命令 29 → **31**（旧值漏计），`persona.rs` 职责由"四 key 模板"更正为"OCEAN 5 维 EMA + 六条调制公式"；⑤ 表数 27 → **23**（旧值把 `#[cfg(test)]` 区建表一并计入，已与活库 `sqlite_master` 对齐）；并补 `anima_memory_candidates`（生产恒空）/ `anima_deferred_care` / `anima_llm_budget` / `anima_care_decisions` / `anima_perception_stats` 五张漏表与"为何恒空"的结论。 |
| 2026-09-23 | 「记忆全量记录」改造落地：新增「全量对话记录 vs 语义蒸馏记忆」分工节；`chat_history` 接通检索（Rust `chat_index.rs` 的 `chat_history_fts`：external-content + trigram + 三触发器），原文检索从"本会话 LIKE"改为跨会话逐字检索（2026-12-06 起并入 `memory` 单一入口）；旧 `memory_meta` / `memory_fts` 物理退役（迁移 v8/v9）；失败回合 partial 回复开始落 `chat_history`（`meta.status = failed|cancelled`）。见 [FN-13](fn/13-chat_index.md)。 |
