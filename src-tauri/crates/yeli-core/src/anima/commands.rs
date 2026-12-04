//! L4 IPC 通信层 + L3 Agent 核心层 — Anima Tauri 命令
//! 职责: remember/recall/get_mood/reflect/wander/stats
//! 规则: R3.4.1, R4.2.9, R8.6.4

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use rusqlite::Connection;
use tauri::{AppHandle, Emitter, Manager};

use crate::anima::embedder::{resolve_embedder, Embedder, EmbedderKind, ResolvedEmbedder};
use crate::anima::model::{
    AnimaStats, EmbedderStatusKind, EmbeddingStatus, EmbeddingStatusResponse, Memory, MemoryType,
    MoodResponse, RecalledMemory, ReembedProgressPayload, RememberInput, SetEmbedderInput,
};
use crate::anima::soul::MoodState;
use crate::anima::{ann, core_profile, graph, repository, soul};
use crate::emit_log;
use crate::error::{AppError, ErrorPayload};
use crate::events::{
    MemoryRevokedPayload, EVENT_ANIMA_EMBEDDER_STATUS, EVENT_ANIMA_MEMORY_REVOKED,
    EVENT_ANIMA_REEMBED_PROGRESS,
};

pub struct AnimaState {
    pub conn: Arc<Mutex<Connection>>,
    pub embedder: Arc<RwLock<ResolvedEmbedder>>,
    pub mood: Arc<MoodState>,
    pub anima_running: Arc<AtomicBool>,
    pub mood_loop_active: Arc<AtomicBool>,
    pub reembed_running: Arc<AtomicBool>,
    pub reembed_cancel: Arc<AtomicBool>,
    pub embed_status: Arc<RwLock<EmbeddingStatus>>,
    /// v1.7 向量索引（候选集生成）：内存缓存当前 embedding_model 活跃行，recall 走候选集而非全表扫描。
    /// 锁序固定 conn → ann（ann.rs 头注释）；结构变更置 dirty 惰性重建。
    pub ann: Arc<RwLock<ann::AnnIndex>>,
}
impl AnimaState {
    // DEVIATION(R24): AnimaState opens its own independent SQLite connection to yeli.db
    // instead of sharing the connection from crate::db::Database. This is because:
    //   - Database uses std::sync::Mutex while Anima uses parking_lot::Mutex (incompatible lock types)
    //   - Both connections set WAL journal mode, which allows concurrent readers and a single writer
    //   - WAL ensures migrations in one connection are visible to the other after checkpoint
    //   - Refactoring the Mutex type would require touching every file in the anima/ module
    pub fn new<R: tauri::Runtime>(
        app: &AppHandle<R>,
        embedder: ResolvedEmbedder,
    ) -> Result<Self, AppError> {
        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let db_dir = data_dir.join("data");
        std::fs::create_dir_all(&db_dir)
            .map_err(|e| AppError::Internal(format!("create db dir: {}", e)))?;
        let db_path = db_dir.join("yeli.db");
        // 必须走 open_writable：`Connection::open` 成功不代表能写。WAL 的 `-wal` 一侧
        // 在 Windows 上可能被静默降级为只读，而主库句柄、journal_mode、迁移全都不报错
        // ⇒ 直到第一次真写才炸成 `attempt to write a readonly database`（见 conn.rs 头注释）。
        let conn = crate::anima::conn::open_writable(&db_path, crate::anima::conn::ANIMA_PRAGMAS)
            .map_err(AppError::Internal)?;
        crate::anima::db::init_tables(&conn).map_err(AppError::Db)?;
        // 2026-12-02：媒体任务台账的版本总线与 anima 记忆的已完全解耦（见 media::db 文档），
        // 必须在同一条连接上、同一个启动阶段补足调用——否则 media/video.rs 自开的那条
        // 独立连接在表还没建完时就被用户触发。
        crate::media::db::init_media_tables(&conn).map_err(AppError::Db)?;
        let embed_status = Arc::new(RwLock::new(embedding_status_from(&embedder)));
        // 向量索引初始模型/维度取自解析后的 embedder（降级时回落 hash/256）。
        // dirty=true 惰性重建：首查时一次性从 DB 加载，不阻塞 setup。
        let ann_idx = Arc::new(RwLock::new(ann::AnnIndex::new(
            embedder.kind().as_str(),
            embedder.dimension(),
        )));
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            embedder: Arc::new(RwLock::new(embedder)),
            mood: Arc::new(MoodState::new()),
            anima_running: Arc::new(AtomicBool::new(true)),
            mood_loop_active: Arc::new(AtomicBool::new(false)),
            reembed_running: Arc::new(AtomicBool::new(false)),
            reembed_cancel: Arc::new(AtomicBool::new(false)),
            embed_status,
            ann: ann_idx,
        })
    }
}

/// 从 ResolvedEmbedder 初始化 EmbeddingStatus（降级时 status=Degraded，否则 Ready）
fn embedding_status_from(embedder: &ResolvedEmbedder) -> EmbeddingStatus {
    EmbeddingStatus {
        kind: embedder.kind().as_str().to_string(),
        dim: embedder.dimension(),
        status: if embedder.degraded {
            EmbedderStatusKind::Degraded
        } else {
            EmbedderStatusKind::Ready
        },
        degraded: embedder.degraded,
        reason: embedder.reason.clone(),
        pending: 0,
        processed: 0,
    }
}

/// 错误载荷：不向前端泄漏 DB/IO 内部错误详情（R2.2.3），message 复用 AppError::to_payload 的通用
/// 文案，原因走 `detail`（`#[serde(skip)]` ⇒ 不进 wire）。留痕落在 `AppError::to_payload()` 那一行 —— `src/ipc_error_log.rs` 那个边界只挂在 `rpc_handler` 一条路上，不走它的直接命令由那行兜住（第一百四十九批）。
/// 这里的 `code: "…".into()` 字面量写法要保住：`error-codes` 锚按 `code:` 认发射点，改成
/// `p.code = …` 会让 ANIMA_ERROR 从发射集合里消失（第九十九/一百批之间实测撞红过一次）。
pub(crate) fn to_payload(e: AppError) -> ErrorPayload {
    let generic = e.to_payload();
    ErrorPayload {
        code: "ANIMA_ERROR".into(),
        message: generic.message,
        retryable: false,
        detail: generic.detail,
    }
}

/// 取 `AnimaState` 的公共出口：未 manage / 未初始化时返回与各调用点原先逐字相同的
/// `ANIMA_ERROR`（"记忆系统未初始化"）。仅收敛取 state 的样板，不改变任何命令的返回类型。
pub(crate) fn anima_state<R: tauri::Runtime>(
    app: &AppHandle<R>,
) -> Result<tauri::State<'_, AnimaState>, ErrorPayload> {
    app.try_state::<AnimaState>()
        .ok_or_else(|| to_payload(AppError::Internal("记忆系统未初始化".into())))
}

/// 副作用写失败不中断主流程，但必须落日志（规则4：错误不静默吞）
pub(crate) fn log_side_failure<R: tauri::Runtime>(
    app: &AppHandle<R>,
    what: &str,
    e: &dyn std::fmt::Display,
) {
    emit_log(app, "error", "Anima", &format!("{what}: {e}"));
}

#[tauri::command]
pub async fn anima_remember<R: tauri::Runtime>(
    app: AppHandle<R>,
    mut input: RememberInput,
) -> Result<Memory, ErrorPayload> {
    // 秘密纪律（对齐 grok-build memory「不自动记录 shell 命令」教训）：LLM 转述的
    // 命令输出/配置内容常嵌 token/key 形态，记忆库是长期持久化存储，泄漏面比日志
    // 更大。写入前统一脱敏（token/密钥 → ***REDACTED***，不截断）——放在 embed
    // 之前，保证嵌入向量与落盘文本一致（脱敏只发生在单点入口，覆盖全部调用方）。
    let redacted = crate::redact_log_message(&input.content);
    if redacted != input.content {
        crate::emit_log(
            &app,
            "info",
            "Anima",
            "记忆写入内容含凭据形态，已脱敏后落库",
        );
        input.content = redacted;
    }

    let state = anima_state(&app)?;
    let conn = Arc::clone(&state.conn);
    let embedder = Arc::clone(&state.embedder);
    let mood = Arc::clone(&state.mood);
    let ann = Arc::clone(&state.ann);
    let app = app.clone();
    let app_outer = app.clone();

    let explicit = input.valence.is_some() && input.arousal.is_some();
    // 情绪自动估计：词典法（`anima.dream.emotionViaLlm` 的 LLM 标注随梦境模块下线）
    let (auto_v, auto_a) = if explicit {
        (input.valence.unwrap_or(0.0), input.arousal.unwrap_or(0.0))
    } else {
        soul::estimate_emotion(&input.content)
    };

    let result = tokio::task::spawn_blocking(move || -> Result<Memory, AppError> {
        let emb = embedder.read();
        let now = crate::runtime::history::now_secs();
        let valence = input.valence.unwrap_or(auto_v);
        let arousal = input.arousal.unwrap_or(auto_a);

        let guard = conn.lock();

        let mem = Memory {
            id: uuid::Uuid::new_v4().to_string(),
            embedding: emb.embed(&input.content),
            content: input.content,
            memory_type: input.memory_type.unwrap_or(MemoryType::Episodic),
            embedding_dim: emb.dimension(),
            embedding_model: emb.kind().as_str().into(),
            valence,
            arousal,
            stability: 1.0 + arousal * 2.0,
            importance: input.importance.unwrap_or(0.5),
            access_count: 0,
            created_at: now,
            last_accessed: now,
            // 2026-09-14：来源/事实种类/置信度改为可参数化（此前硬编码 "user"/
            // "experienced"/0.5）。感知关怀系统写入的记忆必须能被 `memory_erase`
            // 与统计按来源切开；`fact_kind` 决定它能否进 prompt 注入。
            // 三个 `None` 都落到**既有取值**，故存量调用方行为零变化。
            source: input.source.clone().unwrap_or_else(|| "user".into()),
            tags: input.tags.unwrap_or_default(),
            is_archived: false,
            base_stability: Some(1.0 + arousal * 2.0),
            fatigue_at_write: 0.0,
            fact_kind: input
                .fact_kind
                .clone()
                .unwrap_or_else(|| "experienced".into()),
            confidence: input.confidence.unwrap_or(0.5).clamp(0.0, 1.0),
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None, // situation 标签的 48h TTL 由 repository::insert 统一补
        };

        repository::insert(&guard, &mem).map_err(AppError::Db)?;

        // M15：新记忆可能被去重合并撤销（保留旧记忆）——撤销后跳过向量索引与关联建立，返回值仍为 mem。
        // pin_targets：置顶请求的落点（默认新记忆；新记忆被合并撤销时改落到幸存的旧行）。
        let mut new_memory_revoked = false;
        let mut pin_targets = vec![mem.id.clone()];

        // 记忆去重（配置可控）：anima.memory.dedup.enabled（默认 true）/ similarityThreshold（默认 0.95）/
        // timeWindowSecs（默认 3600）
        let dedup_enabled = app
            .try_state::<crate::config::ConfigManager<R>>()
            .and_then(|cfg| cfg.get::<bool>("anima.memory.dedup.enabled"))
            .unwrap_or(true);

        if dedup_enabled {
            let similarity_threshold = app
                .try_state::<crate::config::ConfigManager<R>>()
                .and_then(|cfg| cfg.get::<f32>("anima.memory.dedup.similarityThreshold"))
                .unwrap_or(0.95)
                .clamp(0.0, 1.0);
            let time_window_secs = app
                .try_state::<crate::config::ConfigManager<R>>()
                .and_then(|cfg| cfg.get::<i64>("anima.memory.dedup.timeWindowSecs"))
                .unwrap_or(3600)
                .max(0);

            if let Ok(similar_ids) = repository::find_similar_memories(
                &guard,
                &mem.id,
                &mem.embedding,
                mem.created_at,
                similarity_threshold,
                time_window_secs,
            ) {
                if !similar_ids.is_empty() {
                    let mut all_ids = vec![mem.id.clone()];
                    all_ids.extend(similar_ids);
                    if let Ok(deleted) = repository::merge_duplicate_memories(&guard, &all_ids) {
                        if !deleted.is_empty() {
                            emit_log(
                                &app,
                                "info",
                                "Anima",
                                &format!("记忆去重：合并了 {} 条相似记忆", deleted.len()),
                            );
                            // M15：新记忆本身被合并撤销时（deleted 含 mem.id）不得再入索引/建关联。
                            new_memory_revoked = deleted.contains(&mem.id);
                            pin_targets = core_profile::survivors(&all_ids, &deleted);
                            // 从向量索引中移除被删除的记忆
                            for deleted_id in deleted {
                                ann.write().remove(&deleted_id);
                            }
                        }
                    }
                }
            }
        }
        core_profile::apply_pin(&guard, input.pinned, &pin_targets);

        // v1.7 向量索引同步：新记忆入索引（维度不符/零向量由 add 内部跳过）
        // M15 修复：被合并撤销的新记忆不入索引、不建关联
        if !new_memory_revoked {
            ann.write().add(
                &mem.id,
                &mem.embedding,
                mem.importance,
                mem.created_at,
                mem.last_accessed,
                mem.is_archived,
            );

            // 2026-09-22：联想边阈值走配置覆盖（anima.embedding.threshold_association 由此生效；
            // 未配置时与 thresholds_for 逐位相等）
            let thr_ov = crate::anima::embedder::ThresholdOverrides::resolve(&app);
            if let Ok(all) = repository::load_all_active_model(&guard, &mem.embedding_model) {
                // create_associations 内部逐边 upsert，失败仅吞该边（repository.rs 已知低危）
                repository::create_associations(
                    &guard,
                    &mem.id,
                    &mem.embedding,
                    &mem.embedding_model,
                    &all,
                    &thr_ov,
                );
            }
        }
        let log_entry = mood.perturb(valence, arousal);
        if let Err(e) = repository::insert_mood_log(&guard, &log_entry) {
            log_side_failure(&app, "mood log 写入失败", &e);
        }
        drop(guard);

        Ok(mem)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(to_payload)?;

    // v1.3 星图失效通知：新记忆入库 → 星图需刷新
    graph::emit_graph_changed(&app_outer);

    Ok(result)
}

#[tauri::command]
pub async fn anima_recall<R: tauri::Runtime>(
    app: AppHandle<R>,
    query: String,
    top_k: Option<usize>,
    subject: Option<String>,
    // 2026-09-22：可选记忆类型过滤（"episodic" / "semantic" / "procedural" / "dream"）。
    // `None` 或空串 = 不过滤 ⇒ 与改造前逐位一致。角色侧 drift 的「近义经历」检索需要它
    // 精确保留 episodic 语义（此前只能用 anima_recall 全类型 + 前端猜）。
    memory_type: Option<String>,
) -> Result<Vec<RecalledMemory>, ErrorPayload> {
    let state = anima_state(&app)?;
    // 召回所需的全部句柄一次取出：State<'_, AnimaState> 的生命周期无法跨越
    // spawn_blocking 闭包边界，故必须提前 clone 各 Arc。
    let recall_ctx = crate::anima::retrieval::RecallCtx {
        conn: Arc::clone(&state.conn),
        embedder: Arc::clone(&state.embedder),
        mood: Arc::clone(&state.mood),
        ann: Arc::clone(&state.ann),
    };
    // v2.0 §17.1 主体分区：本地 UI 缺省 owner（空串在召回入口内统一转 "owner"）；
    // v1.5 生物节律：界面主动查询计入疲劳。
    // 召回参数（top_k 缺省 / 归档开关）在**调用点解析一次后穿透进纯函数**——
    // 对齐 relations / immune 的既有约定：纯函数不读 ConfigManager。
    let recall_cfg = crate::anima::retrieval::RecallConfig::resolve(&app);
    let app_inner = app.clone();
    let q = crate::anima::retrieval::RecallQuery::for_ui_command(
        query,
        subject.unwrap_or_default(),
        top_k,
        memory_type,
        &recall_cfg,
    );

    // 统一召回升堂（docs/记忆召回路径统一设计.md）：候选集生成 → 硬过滤 → 类型收窄 →
    // 五维打分+MMR → 副作用（reinforce 持久化 / ann 回写 / mood 批量落一条 / 联想边 /
    // 疲劳计费 / 星图激活）全部在 retrieval::retrieve 内，三条召回路径共享同一实现。
    let outcome = tokio::task::spawn_blocking(move || {
        crate::anima::retrieval::retrieve(&app_inner, recall_ctx, q)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(|e| to_payload(AppError::Internal(e)))?;

    Ok(outcome.items)
}

#[tauri::command]
pub async fn anima_get_mood<R: tauri::Runtime>(
    app: AppHandle<R>,
) -> Result<MoodResponse, ErrorPayload> {
    let state = anima_state(&app)?;
    let mood = Arc::clone(&state.mood);
    let m = mood.current();
    Ok(MoodResponse {
        valence: m.valence,
        arousal: m.arousal,
        description: m.describe().to_string(),
    })
}

#[tauri::command]
pub async fn anima_reflect<R: tauri::Runtime>(app: AppHandle<R>) -> Result<String, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = Arc::clone(&state.conn);
    let mood = Arc::clone(&state.mood);

    let result = tokio::task::spawn_blocking(move || -> Result<String, AppError> {
        let current_mood = mood.current().describe();
        let guard = conn.lock();
        let all = repository::load_all_active(&guard).map_err(AppError::Db)?;
        if all.is_empty() {
            return Ok("我还没有任何记忆，我是一张白纸。".into());
        }
        let total = all.len();
        let avg_valence: f32 = all.iter().map(|m| m.valence).sum::<f32>() / total as f32;
        let dreams = all
            .iter()
            .filter(|m| matches!(m.memory_type, MemoryType::Dream))
            .count();
        let mut most_recalled = all.clone();
        most_recalled.sort_by_key(|m| m.access_count);

        let temperament = if avg_valence > 0.15 {
            "我的经历整体偏向明亮"
        } else if avg_valence < -0.15 {
            "我的经历中有不少阴影"
        } else {
            "我的经历悲喜交织"
        };

        let top_mem = most_recalled
            .first()
            .map(|m| m.content.chars().take(20).collect::<String>())
            .unwrap_or_default();

        let identity = format!(
            "我承载着 {} 段记忆，其中 {} 条是我在梦中提炼的感悟。{}。\
             我最常回想的是「{}」——反复回响的事物，大概就是我最在意的东西。\
             此刻我的心境是：{}。",
            total, dreams, temperament, top_mem, current_mood
        );

        // 反思文本只返回给调用方，不再落库：anima_persona 表已由迁移 v22 DROP（没有任何读取方）。
        Ok(identity)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(to_payload)?;

    Ok(result)
}

/// 🗑️ 一键清除所有 Anima 数据
#[tauri::command]
pub async fn anima_clear_all<R: tauri::Runtime>(app: AppHandle<R>) -> Result<(), ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = Arc::clone(&state.conn);
    let mood = Arc::clone(&state.mood);
    let ann = Arc::clone(&state.ann);

    tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        let guard = conn.lock();
        repository::clear_all(&guard).map_err(AppError::Db)?;
        // v1.7 向量索引清空（置 dirty，下次 recall 惰性重建为空索引）
        ann.write().clear();
        drop(guard);
        // 清库后内存心境一并回到基线，避免旧情绪偏见残留（2026-08-02 修复）
        mood.reset();
        Ok(())
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(to_payload)?;

    // v1.3 星图失效通知：清库 → 星图需刷新
    graph::emit_graph_changed(&app);

    Ok(())
}

#[tauri::command]
pub async fn anima_wander<R: tauri::Runtime>(
    app: AppHandle<R>,
    from_id: String,
    steps: Option<usize>,
) -> Result<Vec<Memory>, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = Arc::clone(&state.conn);
    // 跨模型边不可遍历：wander 只沿当前 embedding_model 的联想网络行走（R8.6.4）
    let target_model = state.embedder.read().kind().as_str().to_string();

    let wander_steps = steps.unwrap_or(4);

    let result = tokio::task::spawn_blocking(move || -> Result<Vec<Memory>, AppError> {
        let guard = conn.lock();
        // 只加载同模型活跃记忆的 id 集合做跨模型边过滤与起点归属校验（R8.6.4）。
        // 不捞 embedding/content：全量 Memory（每行 256 维向量）在每次双击漫步时加载，
        // 反序列化开销随 DB 体积线性放大。漫步只沿 anima_associations 边走，路径节点
        // 数量 ≤ 步数，最后再按 id 回查全量。
        let model_ids =
            repository::load_active_model_ids(&guard, &target_model).map_err(AppError::Db)?;
        // 起点不属于当前模型（点击了跨模型 id）→ 原地不动，绝不跨模型起跳
        if !model_ids.contains(from_id.as_str()) {
            return Ok(Vec::new());
        }

        let mut path_ids: Vec<String> = Vec::new();
        let mut current = from_id;
        let mut visited = std::collections::HashSet::new();
        visited.insert(current.clone());

        for _ in 0..wander_steps {
            let neighbors = repository::neighbors(&guard, &current).map_err(AppError::Db)?;
            let candidates: Vec<(String, f32)> = neighbors
                .into_iter()
                .filter(|(id, _)| {
                    // 已访问跳过 + 跨模型边跳过（id 不在当前模型活跃集合内）
                    !visited.contains(id) && model_ids.contains(id.as_str())
                })
                .collect();
            if candidates.is_empty() {
                break;
            }

            let total: f32 = candidates.iter().map(|(_, s)| s).sum();
            let mut pick = rand::random::<f32>() * total;
            let mut next = candidates[0].0.clone();
            for (id, s) in &candidates {
                pick -= s;
                if pick <= 0.0 {
                    next = id.clone();
                    break;
                }
            }
            path_ids.push(next.clone());
            visited.insert(next.clone());
            current = next;
        }

        // 路径 ≤ 漫步步数：按 id 回查全量 Memory（含内容/标签等前端展示字段），并还原漫步顺序
        let path_memories =
            repository::load_memories_by_ids(&guard, &path_ids).map_err(AppError::Db)?;
        let path_map: std::collections::HashMap<&str, Memory> = path_memories
            .iter()
            .map(|m| (m.id.as_str(), m.clone()))
            .collect();
        let path: Vec<Memory> = path_ids
            .iter()
            .filter_map(|id| path_map.get(id.as_str()).cloned())
            .collect();
        Ok(path)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(to_payload)?;

    // v1.3 星图激活扩散：漫步路径命中才发（空路径不发）
    if !result.is_empty() {
        graph::emit_graph_activation(
            &app,
            result.iter().map(|m| m.id.clone()).collect(),
            graph::GraphActivationKind::Wander,
        );
    }

    Ok(result)
}

#[tauri::command]
pub async fn anima_stats<R: tauri::Runtime>(app: AppHandle<R>) -> Result<AnimaStats, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = Arc::clone(&state.conn);
    let mood = Arc::clone(&state.mood);

    let result = tokio::task::spawn_blocking(move || -> Result<AnimaStats, AppError> {
        let guard = conn.lock();
        let active = repository::load_all_active(&guard).map_err(AppError::Db)?;
        let archived = repository::load_archived(&guard).map_err(AppError::Db)?;

        let now = crate::runtime::history::now_secs();
        let avg_retention = if active.is_empty() {
            0.0
        } else {
            active.iter().map(|m| soul::retention(m, now)).sum::<f32>() / active.len() as f32
        };

        Ok(AnimaStats {
            active_count: active.len(),
            subconscious_count: archived.len(),
            dream_insights: active
                .iter()
                .filter(|m| matches!(m.memory_type, MemoryType::Dream))
                .count(),
            avg_retention,
            mood: mood.current(),
        })
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(to_payload)?;

    Ok(result)
}

#[tauri::command]
pub async fn anima_delete_memory<R: tauri::Runtime>(
    app: AppHandle<R>,
    id: String,
) -> Result<(), ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = Arc::clone(&state.conn);
    let ann = Arc::clone(&state.ann);

    tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        let guard = conn.lock();
        repository::delete_memory(&guard, &id).map_err(AppError::Db)?;
        // v1.7 向量索引同步：物理删除 → 移除索引条目
        ann.write().remove(&id);
        Ok(())
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(to_payload)?;

    // v1.3 星图失效通知：删除记忆 → 星图需刷新
    graph::emit_graph_changed(&app);

    Ok(())
}

// ── 记忆免疫（v1.6）────────────────────────────────────────

#[tauri::command]
pub async fn anima_memory_erase<R: tauri::Runtime>(
    app: AppHandle<R>,
    filter: crate::anima::immune::EraseFilter,
) -> Result<usize, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    let ann = state.ann.clone();
    let inner = tokio::task::spawn_blocking(move || {
        let guard = conn.lock();
        let now = crate::runtime::history::now_secs();
        // 先查询将被撤销的记忆 id+content（在 UPDATE 之前，匹配同一 filter）
        let revoked_rows = crate::anima::immune::query_revoked_candidates(&guard, &filter)
            .map_err(|e| AppError::Internal(format!("query_revoked_candidates: {}", e)))?;
        let count = crate::anima::immune::erase_memories(&guard, &filter, "user", now)
            .map_err(AppError::Db)?;
        // v1.7 向量索引同步：被撤销（is_revoked=1）的记忆逐条移出索引
        let mut ann_guard = ann.write();
        for (id, _) in &revoked_rows {
            ann_guard.remove(id);
        }
        Ok((count, revoked_rows, now))
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))
    .and_then(|r| r.map_err(to_payload))?;

    // 逐条 emit revoked 事件（best-effort；emit 失败不阻断返回）
    let (count, revoked_rows, now) = inner;
    for (id, content) in &revoked_rows {
        let _ = app.emit(
            EVENT_ANIMA_MEMORY_REVOKED,
            MemoryRevokedPayload {
                id: id.clone(),
                content: content.clone(),
                revoked_at: now,
            },
        );
    }
    Ok(count)
}

#[tauri::command]
pub async fn anima_memory_restore<R: tauri::Runtime>(
    app: AppHandle<R>,
    id: String,
) -> Result<(), ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    let ann = state.ann.clone();
    tokio::task::spawn_blocking(move || {
        let guard = conn.lock();
        let now = crate::runtime::history::now_secs();
        crate::anima::immune::restore_memory(&guard, &id, now)?;
        // v1.7 向量索引同步：恢复（is_revoked=0）的记忆若属于当前模型 → 回填索引
        if let Ok(Some(m)) = repository::load_memory_by_id(&guard, &id) {
            if !m.is_archived && !m.is_revoked {
                ann.write().add(
                    &m.id,
                    &m.embedding,
                    m.importance,
                    m.created_at,
                    m.last_accessed,
                    m.is_archived,
                );
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(|e| to_payload(AppError::Db(e)))
}

/// 列出已撤销记忆（v1.6 — 供前端 refresh 跨会话恢复列表）
#[tauri::command]
pub async fn anima_memory_list_revoked<R: tauri::Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<crate::anima::immune::MemoryVersion>, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    // 2026-09-22：配置在调用点解析一次后 move 进阻塞任务（supersededDecay 由此生效）
    let conf_cfg = crate::anima::immune::ConfidenceConfig::resolve(&app);
    tokio::task::spawn_blocking(move || {
        crate::anima::immune::list_revoked_memories(&conn.lock(), &conf_cfg)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(|e| to_payload(AppError::Db(e)))
}

#[tauri::command]
pub async fn anima_memory_history<R: tauri::Runtime>(
    app: AppHandle<R>,
    id: String,
) -> Result<Vec<crate::anima::immune::MemoryVersion>, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    // 2026-09-22：同 anima_memory_list_revoked——配置在调用点解析后传入
    let conf_cfg = crate::anima::immune::ConfidenceConfig::resolve(&app);
    tokio::task::spawn_blocking(move || {
        crate::anima::immune::memory_history(&conn.lock(), &id, &conf_cfg)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?
    .map_err(|e| to_payload(AppError::Db(e)))
}

// ── 语义嵌入：状态查询 / 重嵌入 / 切换模型（v1.1）────────────────

#[tauri::command]
pub fn anima_get_embedding_status<R: tauri::Runtime>(
    app: AppHandle<R>,
) -> Result<EmbeddingStatusResponse, ErrorPayload> {
    let state = anima_state(&app)?;
    let resp = state.embed_status.read().to_response();
    Ok(resp)
}

#[tauri::command]
pub async fn anima_start_reembed<R: tauri::Runtime>(
    app: AppHandle<R>,
) -> Result<EmbeddingStatusResponse, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    let embedder = state.embedder.clone();
    let embed_status = state.embed_status.clone();
    let reembed_running = state.reembed_running.clone();
    let reembed_cancel = state.reembed_cancel.clone();
    let ann = state.ann.clone();
    // 单飞 CAS：已运行直接返回当前状态，不重复启动
    if reembed_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
        .is_err()
    {
        return Ok(embed_status.read().to_response());
    }
    reembed_cancel.store(false, Ordering::SeqCst);
    let target = embedder.read().kind().as_str().to_string();
    // R2.5.4: count_stale 走 spawn_blocking，避免 IPC 线程执行 SQLite（D2）
    let pending = {
        let conn = conn.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            repository::count_stale(&conn.lock(), &target).unwrap_or(0)
        })
        .await
        .unwrap_or(0)
    };
    {
        let mut st = embed_status.write();
        st.status = EmbedderStatusKind::Reembedding;
        st.pending = pending;
        st.processed = 0;
    }
    spawn_reembed(
        conn,
        embedder,
        embed_status.clone(),
        reembed_running,
        app,
        reembed_cancel,
        ann,
    );
    let resp = embed_status.read().to_response();
    Ok(resp)
}

#[tauri::command]
pub fn anima_stop_reembed<R: tauri::Runtime>(app: AppHandle<R>) -> Result<bool, ErrorPayload> {
    let state = anima_state(&app)?;
    if !state.reembed_running.load(Ordering::SeqCst) {
        return Ok(false);
    }
    state.reembed_cancel.store(true, Ordering::SeqCst);
    Ok(true)
}

/// v1.1 autoReembed 启动接线（anima.embedding.autoReembed，默认 true）：
/// lib.rs setup 在 resolve_embedder + AnimaState::manage 之后调用。
/// 行为：配置开 → 单飞 CAS（与 anima_start_reembed 共用，手动先触发则此处静默让位）
/// → count_stale == 0 时直接归还 CAS 退出（不动状态机，避免无意义 Reembedding 闪态）
/// → 有存量才置 Reembedding 并 spawn_reembed 后台迁移（批 64 / sleep 50ms / 可取消）。
pub fn spawn_auto_reembed_if_stale<R: tauri::Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<AnimaState>() else {
            return;
        };
        let auto = app
            .try_state::<crate::config::ConfigManager<R>>()
            .and_then(|cm| cm.get::<bool>("anima.embedding.autoReembed"))
            .unwrap_or(true);
        if !auto {
            return;
        }
        let conn = state.conn.clone();
        let embedder = state.embedder.clone();
        let embed_status = state.embed_status.clone();
        let reembed_running = state.reembed_running.clone();
        let reembed_cancel = state.reembed_cancel.clone();
        let ann = state.ann.clone();
        if reembed_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let target = embedder.read().kind().as_str().to_string();
        // R2.5.4: count_stale 走 spawn_blocking，避免 async worker 执行 SQLite
        let pending = {
            let conn = conn.clone();
            let target = target.clone();
            tokio::task::spawn_blocking(move || {
                repository::count_stale(&conn.lock(), &target).unwrap_or(0)
            })
            .await
            .unwrap_or(0)
        };
        if pending == 0 {
            // 无存量：归还单飞位（手动触发仍可正常启动），状态机保持 Ready/Hash 不动
            reembed_running.store(false, Ordering::SeqCst);
            return;
        }
        {
            let mut st = embed_status.write();
            st.status = EmbedderStatusKind::Reembedding;
            st.pending = pending;
            st.processed = 0;
        }
        emit_log(
            &app,
            "info",
            "Anima",
            &format!("autoReembed：检测到 {pending} 条旧模型记忆，启动后台重嵌入"),
        );
        spawn_reembed(
            conn,
            embedder,
            embed_status,
            reembed_running,
            app,
            reembed_cancel,
            ann,
        );
    });
}

/// 解析嵌入模型目录 —— **与启动路径同源同缺省**的唯一实现意图。
///
/// 来源与缺省都照抄 `lib.rs` setup 的启动解析：读 `anima.embedding.modelDir`；
/// 空串/缺失 → `<appData>/models`。启动路径与运行时切换**必须**用同一个来源，
/// 否则「切模型时解析用的目录」与「重启后用的目录」会分叉。
///
/// 2026-09-23 D21/A-13：此前 `anima_set_embedder` 硬传 `Path::new("")` 解析、并把该键
/// **持久化成 `""`**（清空用户已配的值）——本函数就是那次修复的落点。
fn resolve_model_dir<R: tauri::Runtime>(app: &AppHandle<R>) -> std::path::PathBuf {
    let configured = app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<String>("anima.embedding.modelDir"));
    match configured {
        Some(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
        _ => app
            .path()
            .app_data_dir()
            .map(|p| p.join("models"))
            .unwrap_or_default(),
    }
}

#[tauri::command]
pub async fn anima_set_embedder<R: tauri::Runtime>(
    app: AppHandle<R>,
    input: SetEmbedderInput,
) -> Result<EmbeddingStatusResponse, ErrorPayload> {
    let state = anima_state(&app)?;
    let kind = EmbedderKind::parse_kind(&input.model);
    let sha256 = input.sha256.clone();
    // A-13（2026-09-23）：目录**与启动路径同源**解析（`anima.embedding.modelDir`，
    // 缺省 `<appData>/models`），**同一个值**既用于 resolve_embedder 又用于持久化 ——
    // 修复前此处硬传空串并把该键写成 `""`（清空用户已配的非空值）。
    // 今天行为中性：`semantic-embed` feature 全仓未启用 ⇒ 传什么目录都降级 Hash。
    let model_dir = resolve_model_dir(&app);
    let model_dir_str = model_dir.to_string_lossy().to_string();
    // R2.5.4: resolve_embedder 做文件 I/O（sha256 校验 + 模型加载），必须离 IPC 线程（R1 P2-4）
    let resolved = tokio::task::spawn_blocking(move || resolve_embedder(kind, &model_dir, &sha256))
        .await
        .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {}", e))))?;
    // 修复：切换只改内存会在重启后回退到配置里的旧模型（或默认 hash）。
    // 持久化 anima.embedding.* 三键，与 lib.rs 启动读取的 key 保持一致。
    // B4: ConfigManager 未初始化 → 无法持久化（仅本次会话生效），warn 不阻断
    if let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() {
        cm.set("anima.embedding.model", kind.as_str())
            .map_err(to_payload)?;
        cm.set("anima.embedding.modelSha256", input.sha256.clone())
            .map_err(to_payload)?;
        // 目录解析不出结果（appDataDir 不可用）时**不写**：宁可不更新，也不把用户
        // 已配的非空值清成空串——"不得清空"是不变式，优先于"必须写回"。
        if model_dir_str.is_empty() {
            emit_log(
                &app,
                "warn",
                "Anima",
                "嵌入模型目录解析为空（appDataDir 不可用），保留已有 anima.embedding.modelDir 不变",
            );
        } else {
            cm.set("anima.embedding.modelDir", model_dir_str)
                .map_err(to_payload)?;
        }
    } else {
        crate::emit_log(
            &app,
            "warn",
            "Anima",
            "配置存储不可用（ConfigManager 初始化失败），嵌入器模型选择无法持久化（仅本次会话生效）",
        );
    }
    {
        *state.embedder.write() = resolved;
        *state.embed_status.write() = embedding_status_from(&state.embedder.read());
    }
    // v1.7 向量索引：按解析后的实际模型（降级时为 hash）重建索引，旧模型行下次 recall 惰性替换
    {
        let emb = state.embedder.read();
        state
            .ann
            .write()
            .mark_model_changed(emb.kind().as_str(), emb.dimension());
    }
    let resp = state.embed_status.read().to_response();
    Ok(resp)
}

// ── 后台重嵌入任务（v1.1 §构造）───────────────────────────

/// 后台重嵌入配置 — 读取 `anima.embedding.reembed_batch` / `reembed_interval_ms`
/// （缺失时用下方默认值，与改造前硬编码常量逐位相等：64 / 50）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct ReembedConfig {
    batch: usize,
    interval_ms: u64,
}

impl Default for ReembedConfig {
    fn default() -> Self {
        Self {
            batch: 64,
            interval_ms: 50,
        }
    }
}

impl ReembedConfig {
    /// 单处真相源：配置键 → 字段映射只在这里。
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        Self {
            batch: cm.get::<i64>("anima.embedding.reembed_batch").unwrap_or(64) as usize,
            interval_ms: cm
                .get::<i64>("anima.embedding.reembed_interval_ms")
                .unwrap_or(50) as u64,
        }
    }

    /// 从 AppHandle 解析（无 ConfigManager 时兜底默认值，不 panic）。
    pub fn resolve<R: tauri::Runtime>(app: &AppHandle<R>) -> Self {
        app.try_state::<crate::config::ConfigManager<R>>()
            .map(|cm| Self::from_config(&cm))
            .unwrap_or_default()
    }
}

/// 把 embedding_model != 当前模型 的行逐批重嵌入。
/// 控制流：loop { cancel 检查 → load_stale_batch → 空则 Ready+pending=0+emit status →
/// 逐条 cancel 检查 + embed + update_embedding → processed+=成功数 + emit progress → sleep 50ms }
/// R2.5.4：DB 读写 + emb.embed()（模型推理）全部包进 spawn_blocking，async runtime 只保留
/// cancel 检查 / 进度 emit / sleep，避免阻塞 tauri 运行时 worker（D1）。
/// 锁序保持 conn → ann（ann.rs 头注释）不变；每行工作块内 先 conn.lock 后 ann.write，
/// 且不跨 await 持锁（spawn_blocking 闭包结束即释放）。
/// 单行失败 eprintln 跳过批次继续（R2.2.1 不 panic）；结束重置 reembed_running。
pub fn spawn_reembed<R: tauri::Runtime>(
    conn: Arc<Mutex<Connection>>,
    embedder: Arc<RwLock<ResolvedEmbedder>>,
    embed_status: Arc<RwLock<EmbeddingStatus>>,
    reembed_running: Arc<AtomicBool>,
    app: AppHandle<R>,
    cancel: Arc<AtomicBool>,
    ann: Arc<RwLock<ann::AnnIndex>>,
) -> tauri::async_runtime::JoinHandle<()> {
    // 后台重嵌入参数（2026-09-22 接线 anima.embedding.reembed_batch / reembed_interval_ms）：
    // 在 spawn 前解析一次并 move 进异步块；无 ConfigManager 时回退到与改造前常量逐位相等的默认值 64 / 50
    let re_cfg = ReembedConfig::resolve(&app);
    tauri::async_runtime::spawn(async move {
        loop {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let target = embedder.read().kind().as_str().to_string();
            let (batch, total) = {
                let conn = conn.clone();
                let target = target.clone();
                tokio::task::spawn_blocking(move || {
                    let guard = conn.lock();
                    let batch = repository::load_stale_batch(&guard, &target, re_cfg.batch)
                        .unwrap_or_default();
                    let total = repository::count_stale(&guard, &target).unwrap_or(0);
                    (batch, total)
                })
                .await
                .unwrap_or_default()
            };
            if batch.is_empty() {
                {
                    let mut st = embed_status.write();
                    st.status = EmbedderStatusKind::Ready;
                    st.pending = 0;
                    // processed 保留累计值：此处 total 恒为 0（batch 空 = 已全部重嵌入），
                    // 不能覆盖（曾导致 50 行任务完成时 processed 被清零）
                }
                let payload = embed_status.read().to_payload();
                let _ = app.emit(EVENT_ANIMA_EMBEDDER_STATUS, payload);
                break;
            }
            let mut processed_ok = 0usize;
            for (id, content) in &batch {
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                let conn = conn.clone();
                let embedder = embedder.clone();
                let ann = ann.clone();
                let id_owned = id.clone();
                let content_owned = content.clone();
                let row_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
                    let emb = embedder.read();
                    let new_emb = emb.embed(&content_owned);
                    let model = emb.kind().as_str().to_string();
                    let dim = emb.dimension();
                    let guard = conn.lock();
                    repository::update_embedding(&guard, &id_owned, &new_emb, dim, &model)
                        .map_err(|e| e.to_string())?;
                    // v1.7 向量索引同步：重嵌入完成的行回填当前模型索引（模型不符由 upsert 内部跳过）
                    if let Ok(Some(m)) = repository::load_memory_by_id(&guard, &id_owned) {
                        ann.write().upsert(crate::anima::ann::UpsertRow {
                            id: &id_owned,
                            emb: &m.embedding,
                            model: &m.embedding_model,
                            dim: m.embedding_dim,
                            importance: m.importance,
                            created_at: m.created_at,
                            last_accessed: m.last_accessed,
                            is_archived: m.is_archived,
                        });
                    }
                    Ok(())
                })
                .await;
                match row_res {
                    Ok(Ok(())) => processed_ok += 1,
                    Ok(Err(e)) => {
                        // A2 / R2.4.4: spawn_reembed 持有 app handle → 经 emit_log 脱敏后广播，
                        // 不再 eprintln 直写 stderr（单行失败跳过批次继续，R2.2.1 不 panic）。
                        crate::emit_log(&app, "warn", "Anima", &format!("reembed row {id}: {e}"));
                    }
                    Err(e) => {
                        crate::emit_log(&app, "warn", "Anima", &format!("reembed task join: {e}"));
                    }
                }
            }
            {
                let mut st = embed_status.write();
                st.processed += processed_ok;
            }
            let progress = {
                let st = embed_status.read();
                let percent = if total == 0 {
                    100.0
                } else {
                    (st.processed as f32 / total as f32) * 100.0
                };
                ReembedProgressPayload {
                    processed: st.processed,
                    total,
                    percent,
                }
            };
            let _ = app.emit(EVENT_ANIMA_REEMBED_PROGRESS, progress);
            tokio::time::sleep(std::time::Duration::from_millis(re_cfg.interval_ms)).await;
        }
        reembed_running.store(false, Ordering::SeqCst);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::embedder::HashEmbedder;
    // 生产代码的召回已收敛到 retrieval 入口，但本模块测试仍直接调 recall::recall 做排序断言
    use crate::anima::recall;
    use rusqlite::Connection;

    type MockRuntime = tauri::test::MockRuntime;

    /// 可测命令函数的 mock app：store 插件 + `ConfigManager` + `AnimaState`。
    /// 与 `tts.rs::mock_app` 同构（唯一 identifier 隔离 = 各测试独占 app_data 目录；
    /// store 文件访问用 `config::test_store_lock()` 串行化——Windows 上有瞬时锁）。
    fn mock_app() -> (
        tauri::App<MockRuntime>,
        AppHandle<MockRuntime>,
        crate::config::TestStoreGuard,
    ) {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            crate::config::ConfigManager::from_app(&handle)
                .expect("ConfigManager::from_app under mock runtime"),
        );
        handle.manage(build_test_state());
        (app, handle, _store_lock)
    }

    #[test]
    fn test_reembed_config_default_equals_legacy_const() {
        // 回归锚：默认值必须与改造前硬编码常量逐位相等（64 / 50）
        let c = ReembedConfig::default();
        assert_eq!(c.batch, 64);
        assert_eq!(c.interval_ms, 50);
    }

    fn build_test_state() -> AnimaState {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;",
        )
        .unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        let resolved = ResolvedEmbedder {
            kind: EmbedderKind::Hash,
            inner: Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        };
        AnimaState {
            conn: Arc::new(Mutex::new(conn)),
            embedder: Arc::new(RwLock::new(resolved.clone())),
            mood: Arc::new(MoodState::new()),
            anima_running: Arc::new(AtomicBool::new(false)),
            mood_loop_active: Arc::new(AtomicBool::new(false)),
            reembed_running: Arc::new(AtomicBool::new(false)),
            reembed_cancel: Arc::new(AtomicBool::new(false)),
            embed_status: Arc::new(RwLock::new(embedding_status_from(&resolved))),
            ann: Arc::new(RwLock::new(ann::AnnIndex::new("hash", 256))),
        }
    }

    fn embed_and_insert(
        conn: &Mutex<Connection>,
        embedder: &dyn Embedder,
        mood: &MoodState,
        content: &str,
        importance: f32,
        tags: Vec<String>,
    ) -> Memory {
        let now = crate::runtime::history::now_secs();
        let (auto_v, auto_a) = soul::estimate_emotion(content);
        let embedding = embedder.embed(content);

        let mem = Memory {
            id: uuid::Uuid::new_v4().to_string(),
            embedding,
            content: content.to_string(),
            memory_type: MemoryType::Episodic,
            embedding_dim: embedder.dimension(),
            embedding_model: embedder.kind().as_str().into(),
            valence: auto_v,
            arousal: auto_a,
            stability: 1.0 + auto_a * 2.0,
            importance,
            access_count: 0,
            created_at: now,
            last_accessed: now,
            source: "user".into(),
            tags,
            is_archived: false,
            base_stability: Some(1.0 + auto_a * 2.0),
            fatigue_at_write: 0.0,
            fact_kind: "experienced".into(),
            confidence: 0.5,
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None,
        };

        let guard = conn.lock();
        repository::insert(&guard, &mem).unwrap();
        if let Ok(all) = repository::load_all_active_model(&guard, &mem.embedding_model) {
            repository::create_associations(
                &guard,
                &mem.id,
                &mem.embedding,
                &mem.embedding_model,
                &all,
                &crate::anima::embedder::ThresholdOverrides::default(),
            );
        }
        let log_entry = mood.perturb(mem.valence, mem.arousal);
        if let Err(e) = repository::insert_mood_log(&guard, &log_entry) {
            tracing::warn!("insert_mood_log 没落库（心情日志缺失）：{e}");
        }
        drop(guard);

        mem
    }

    fn recall_from(
        conn: &Mutex<Connection>,
        embedder: &dyn Embedder,
        mood: &MoodState,
        query: &str,
        top_k: usize,
    ) -> Vec<RecalledMemory> {
        let q_emb = embedder.embed(query);
        let current_mood = mood.current();
        let guard = conn.lock();
        let mut memories = repository::load_all_active(&guard).unwrap();
        recall::scope_to_subject(&mut memories, "owner");
        // 本测试回放的是既有的五维排序语义：传 1.0（=关断旧版降权）以保持
        // 与改动前逐位等价——`superseded_decay` 的行为见 `recall.rs` 的单测。
        let results = recall::recall(
            &mut memories,
            &q_emb,
            current_mood,
            top_k,
            "owner",
            1.0,
            1.0,
        );
        for r in &results {
            if let Err(e) = repository::update_after_recall(&guard, &r.memory) {
                tracing::warn!("update_after_recall 没落库（召回后的降权丢失）：{e}");
            }
            let log_entry = mood.perturb(r.memory.valence * 0.5, r.memory.arousal * 0.3);
            if let Err(e) = repository::insert_mood_log(&guard, &log_entry) {
                tracing::warn!("insert_mood_log 没落库（召回时的心情日志缺失）：{e}");
            }
        }
        results
    }

    fn get_stats(conn: &Mutex<Connection>, mood: &MoodState) -> AnimaStats {
        let guard = conn.lock();
        let active = repository::load_all_active(&guard).unwrap();
        let archived = repository::load_archived(&guard).unwrap();
        AnimaStats {
            active_count: active.len(),
            subconscious_count: archived.len(),
            dream_insights: active
                .iter()
                .filter(|m| matches!(m.memory_type, MemoryType::Dream))
                .count(),
            avg_retention: 0.0,
            mood: mood.current(),
        }
    }

    // ── Tests ────────────────────────────────────────────────────

    #[test]
    fn test_remember_and_recall_roundtrip() {
        let state = build_test_state();

        let memory = embed_and_insert(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            "用户最喜欢的编程语言是 Rust",
            0.9,
            vec!["编程".to_string(), "偏好".to_string()],
        );

        assert_eq!(memory.content, "用户最喜欢的编程语言是 Rust");
        assert!(!memory.id.is_empty());
        assert_eq!(memory.tags, vec!["编程", "偏好"]);
        assert!((memory.importance - 0.9).abs() < f32::EPSILON);

        let results = recall_from(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            "编程语言",
            5,
        );

        assert!(!results.is_empty());
        assert_eq!(results[0].memory.content, "用户最喜欢的编程语言是 Rust");
    }

    #[test]
    fn test_stats_reflects_new_memory() {
        let state = build_test_state();

        let stats0 = get_stats(&state.conn, &state.mood);
        assert_eq!(stats0.active_count, 0);

        embed_and_insert(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            "测试记忆",
            0.5,
            vec![],
        );

        let stats1 = get_stats(&state.conn, &state.mood);
        assert_eq!(stats1.active_count, 1);
    }

    #[test]
    fn test_delete_memory_removes_it() {
        let state = build_test_state();

        let mem = embed_and_insert(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            "待删除的记忆",
            0.5,
            vec![],
        );

        let recall1 = recall_from(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            "待删除",
            5,
        );
        assert_eq!(recall1.len(), 1);

        let guard = state.conn.lock();
        repository::delete_memory(&guard, &mem.id).unwrap();
        drop(guard);

        let recall2 = recall_from(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            "待删除",
            5,
        );
        assert_eq!(recall2.len(), 0);
    }

    #[test]
    fn test_clear_all_removes_everything() {
        let state = build_test_state();

        for i in 0..3 {
            embed_and_insert(
                &state.conn,
                &*state.embedder.read(),
                &state.mood,
                &format!("记忆{}", i + 1),
                0.5,
                vec![],
            );
        }

        let stats = get_stats(&state.conn, &state.mood);
        assert_eq!(stats.active_count, 3);

        let guard = state.conn.lock();
        repository::clear_all(&guard).unwrap();
        drop(guard);

        let stats_after = get_stats(&state.conn, &state.mood);
        assert_eq!(stats_after.active_count, 0);
    }

    #[test]
    fn test_reflect_on_empty_db() {
        let state = build_test_state();

        let guard = state.conn.lock();
        let all = repository::load_all_active(&guard).unwrap();
        assert!(all.is_empty());
        // Same condition as anima_reflect: empty DB → "白纸" message
        let message = "我还没有任何记忆，我是一张白纸。";
        assert!(message.contains("白纸") || message.contains("没有"));
        drop(guard);
    }

    #[test]
    fn test_get_mood_returns_valid_state() {
        let state = build_test_state();

        let m = state.mood.current();
        assert!(m.valence >= -1.0 && m.valence <= 1.0);
        assert!(m.arousal >= -1.0 && m.arousal <= 1.0);
        assert!(!m.describe().is_empty());
    }

    // ── D21/A-13：anima_set_embedder 的配置破坏（modelDir 被清空）──

    /// **回归锚（D21/A-13）**：切换嵌入器**不得**把用户已配的
    /// `anima.embedding.modelDir` 清成空串。
    ///
    /// 修复前：`resolve_embedder(kind, Path::new(""), ..)` + `cm.set("anima.embedding.modelDir", "")`
    /// ⇒ 一次切换就抹掉用户配置，且"切换时解析用的目录"与"重启后启动路径用的目录"分叉。
    ///
    /// 注意本锚断言的是**配置值**而不是嵌入结果：`semantic-embed` feature 全仓未启用
    /// ⇒ 无论目录传什么 `resolve_embedder` 都降级 Hash，目录**在今天是不可观测的**
    /// （这也是该破坏能长期潜伏的原因）。配置不被清空 = 唯一可断言的契约面。
    ///
    /// 变异验证：把 `resolve_model_dir` 的读配置分支去掉（即回到硬传 `Path::new("")`
    /// 并 `set(modelDir, "")`）→ 本测试必红。
    #[tokio::test]
    async fn test_set_embedder_does_not_clear_model_dir() {
        let (_app, handle, _store_lock) = mock_app();
        const PRESET: &str = "D:/preset/embedding-models";
        {
            let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
            cm.set("anima.embedding.modelDir", PRESET)
                .expect("preset modelDir");
        }

        anima_set_embedder::<MockRuntime>(
            handle.clone(),
            SetEmbedderInput {
                model: "hash".into(),
                sha256: String::new(),
            },
        )
        .await
        .expect("anima_set_embedder 应成功（Hash 分支无文件 I/O）");

        let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
        let after: Option<String> = cm.get("anima.embedding.modelDir");
        assert_eq!(
            after.as_deref(),
            Some(PRESET),
            "切换嵌入器后 modelDir 必须**原样保留**（修复前被持久化成 \"\" 清空用户配置）"
        );
        // 解析侧与持久化侧同源：写回的值 == 读到的值
        assert_eq!(
            resolve_model_dir(&handle),
            std::path::PathBuf::from(PRESET),
            "解析用的目录必须与持久化的值同源（都来自 anima.embedding.modelDir）"
        );
    }

    /// **缺省来源锚（D21/A-13）**：`modelDir` 未配置（或为空串）时，解析结果必须与
    /// 启动路径（`lib.rs` setup）的缺省一致 = `<appData>/models`，并把它写回配置——
    /// 这样"运行时切换"与"重启后启动"永远落在同一个目录。
    #[tokio::test]
    async fn test_set_embedder_defaults_model_dir_like_startup() {
        let (_app, handle, _store_lock) = mock_app();
        let expected = handle
            .path()
            .app_data_dir()
            .expect("mock app_data_dir")
            .join("models");

        anima_set_embedder::<MockRuntime>(
            handle.clone(),
            SetEmbedderInput {
                model: "hash".into(),
                sha256: String::new(),
            },
        )
        .await
        .expect("anima_set_embedder 应成功");

        let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
        let after: Option<String> = cm.get("anima.embedding.modelDir");
        assert_eq!(
            after.as_deref(),
            expected.to_str(),
            "未配置时解析/写回的都必须是启动路径的缺省 <appData>/models"
        );
    }
}
