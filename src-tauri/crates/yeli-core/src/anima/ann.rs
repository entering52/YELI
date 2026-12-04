//! L3 Agent 核心层 — Anima 向量索引（候选集生成）
//! 职责: 内存向量缓存（当前 embedding_model 的**全部未撤销记忆，含归档**）+ 多路候选集生成
//! 规则: R2.7（tokio/parking_lot 锁序：conn → ann，绝不反向）、R8.1.2（零新增依赖）、R8.6.4
//!
//! 选型结论（详见任务报告 benchmark 数据）：
//! hnsw_rs 在 10^4~10^5 量级检索耗时并不优于暴力余弦（10k: 6.4ms vs 4.2ms；50k: 27ms vs 28ms），
//! 且重建成本高昂（50k: 64~234s）、无原生删除、依赖树重（rayon/env_logger/rand0.9/bincode）。故本模块
//! 采用"平铺内存缓存"：把每次 recall 的 O(N) 全表 DB 加载（含 blob 反序列化，实测为主瓶颈）换成
//! 启动时/写路径增量维护的内存向量，recall 只对候选集做 5 维排序——语义与暴力余弦完全一致（精确检索，
//! 非近似），并保留 重要性/近因 兜底保证（任务要求 fallback guarantee）。
//!
//! 一致性：正确性兜底在调用侧（`anima/retrieval.rs` 的 hard filter）加载候选行后按
//! is_revoked/embedding_model/embedding_dim/is_archived 过滤，即使索引因未同步而过期
//! 也不会泄漏脏结果；结构变更（换模型/清库）置 dirty，下次 recall 惰性重建。
//!
//! 2026-09-23（批 2）：索引范围从"仅活跃行"扩到"**含归档行**"—— 归档（潜意识）记忆必须
//! 能参与语义候选，是否放行由 `candidate_ids(…, include_archived)` 决定。
//! 此前 dreamer 归档时直接 `remove(id)`，使"归档永不参与召回"成为结构性事实，
//! 也是"界面查不到、对话却能提起"这类两条路径行为相反的根因。

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use crate::anima::{embedder, repository};

/// 余弦候选容量下限：保证 5 维排序在小候选集内仍有足够召回。
pub const CANDIDATE_MIN: usize = 128;
/// 候选集容量 = top_k × 该倍数。
pub const CANDIDATE_MULTIPLIER: usize = 16;
/// 重要性 / 近因 / 新近 兜底每条至少取这么多条。
pub const FALLBACK_K: usize = 8;

struct Entry {
    id: String,
    emb: Vec<f32>,
    importance: f32,
    created_at: i64,
    last_accessed: i64,
    /// 归档（潜意识）标记，2026-09-23 起索引**同时覆盖归档行**。
    ///
    /// 一致性契约：本字段只用于**候选生成期的粗过滤**（避免归档行挤占活跃候选名额），
    /// **权威判定始终在调用侧回查后的 hard filter**（DB 是真相源）。
    /// 因此本字段即使短暂陈旧（如 `immune.rs` 版本链超限归档时未同步），也只会轻微
    /// 降低候选质量，不会泄漏不该召回的记忆。
    is_archived: bool,
}

/// upsert 单行参数（重嵌入回填）——收敛 arity（clippy::too_many_arguments）。
pub struct UpsertRow<'a> {
    pub id: &'a str,
    pub emb: &'a [f32],
    pub model: &'a str,
    pub dim: usize,
    pub importance: f32,
    pub created_at: i64,
    pub last_accessed: i64,
    pub is_archived: bool,
}

/// 内存向量索引。所有方法都要求调用方已持有 `conn`（`Arc<Mutex<Connection>>`）锁，
/// 锁序固定 conn → ann（见模块头注释）。
pub struct AnnIndex {
    /// 当前索引对应的 embedding_model。
    model: String,
    /// 当前索引对应的向量维度。
    dim: usize,
    entries: Vec<Entry>,
    id_to_idx: HashMap<String, usize>,
    /// 结构变更（模型切换/清库/重建失败）置 true，下次 ensure_ready 重建。
    dirty: bool,
}

impl AnnIndex {
    pub fn new(model: &str, dim: usize) -> Self {
        Self {
            model: model.to_string(),
            dim,
            entries: Vec::new(),
            id_to_idx: HashMap::new(),
            dirty: true,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 模型切换：置新 model/dim、清空、置 dirty。旧模型行在下次重建时被新模型行替换。
    pub fn mark_model_changed(&mut self, model: &str, dim: usize) {
        self.model = model.to_string();
        self.dim = dim;
        self.entries.clear();
        self.id_to_idx.clear();
        self.dirty = true;
    }

    /// 惰性重建：dirty / model·dim 变化 / 空索引 → 从 DB 全量加载当前模型**未撤销行（含归档）**。
    /// 返回 Ok(false) 表示索引不可用（重建失败，调用方应回退全量加载）。
    pub fn ensure_ready(
        &mut self,
        conn: &Connection,
        model: &str,
        dim: usize,
    ) -> Result<bool, rusqlite::Error> {
        if !self.dirty && self.model == model && self.dim == dim && !self.entries.is_empty() {
            return Ok(true);
        }
        self.rebuild(conn, model, dim)?;
        Ok(true)
    }

    fn rebuild(
        &mut self,
        conn: &Connection,
        model: &str,
        dim: usize,
    ) -> Result<(), rusqlite::Error> {
        // 2026-09-23：改为加载**全部未撤销行（含归档）**——归档记忆必须能参与语义候选
        // （潜意识打捞），由 `candidate_ids` 的 `include_archived` 决定本次是否放行。
        // 此前只加载 is_archived=0，使"归档永不参与召回"成为结构性事实。
        let rows = repository::load_all_model_unrevoked(conn, model)?;
        let mut entries = Vec::with_capacity(rows.len());
        let mut id_to_idx = HashMap::with_capacity(rows.len());
        for m in rows {
            // 维度不符 → 不参与索引（数据可还原，不丢）；零向量 → 余弦恒 0，跳过
            if m.embedding_dim != dim || m.embedding.iter().all(|x| x.abs() <= 1e-8) {
                continue;
            }
            id_to_idx.insert(m.id.clone(), entries.len());
            entries.push(Entry {
                id: m.id.clone(),
                emb: m.embedding,
                importance: m.importance,
                created_at: m.created_at,
                last_accessed: m.last_accessed,
                is_archived: m.is_archived,
            });
        }
        self.model = model.to_string();
        self.dim = dim;
        self.entries = entries;
        self.id_to_idx = id_to_idx;
        self.dirty = false;
        Ok(())
    }

    /// 插入/更新单条。已存在同 id → 更新向量与标量（幂等）。维度不符或零向量 → 跳过。
    ///
    /// `is_archived`：归档行**也留在索引中**（与 `rebuild` 同语义），仅在候选生成期
    /// 按 `candidate_ids(…, include_archived)` 过滤。因此归档 / 复活动作必须同步本参数
    /// ——dreamer Phase 1 归档传 `true`、Phase 3 潜意识打捞传 `false`。
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        id: &str,
        emb: &[f32],
        importance: f32,
        created_at: i64,
        last_accessed: i64,
        is_archived: bool,
    ) {
        if emb.len() != self.dim || emb.iter().all(|x| x.abs() <= 1e-8) {
            return;
        }
        if let Some(&idx) = self.id_to_idx.get(id) {
            let e = &mut self.entries[idx];
            e.emb = emb.to_vec();
            e.importance = importance;
            e.created_at = created_at;
            e.last_accessed = last_accessed;
            e.is_archived = is_archived;
            return;
        }
        self.id_to_idx.insert(id.to_string(), self.entries.len());
        self.entries.push(Entry {
            id: id.to_string(),
            emb: emb.to_vec(),
            importance,
            created_at,
            last_accessed,
            is_archived,
        });
    }

    /// 重嵌入完成的 upsert：仅当 model/dim 与当前索引一致才落（跨模型行不参与本索引）。
    pub fn upsert(&mut self, row: UpsertRow<'_>) {
        if row.model != self.model || row.dim != self.dim {
            return;
        }
        self.add(
            row.id,
            row.emb,
            row.importance,
            row.created_at,
            row.last_accessed,
            row.is_archived,
        );
    }

    /// 更新归档标记（**不触碰向量与标量**）。供 dreamer 归档 / 潜意识打捞同步索引——
    /// 归档时手上只有 id、没有向量，为此重新加载整行不划算。
    /// 不存在该 id → 幂等 no-op（该行可能尚未入索引，`rebuild` 时会带上正确标记）。
    pub fn set_archived(&mut self, id: &str, is_archived: bool) {
        if let Some(&idx) = self.id_to_idx.get(id) {
            self.entries[idx].is_archived = is_archived;
        }
    }

    /// 删除单条（swap_remove 保 O(1)）。不存在 → 幂等 no-op。
    pub fn remove(&mut self, id: &str) {
        let Some(idx) = self.id_to_idx.remove(id) else {
            return;
        };
        self.entries.swap_remove(idx);
        if idx < self.entries.len() {
            let moved_id = self.entries[idx].id.clone();
            self.id_to_idx.insert(moved_id, idx);
        }
    }

    /// 清空并置 dirty（clear_all 后全量重建）。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.id_to_idx.clear();
        self.dirty = true;
    }

    /// 候选集生成：余弦 top-N ∪ 重要性 top-K ∪ 近因(last_accessed) top-K ∪ 新近(created_at) top-K。
    /// 返回候选记忆 id（有序，余弦在前）。N = max(top_k×CANDIDATE_MULTIPLIER, CANDIDATE_MIN)。
    ///
    /// `include_archived`：`false` 时归档行不参与候选生成（避免挤占活跃名额）；
    /// `true` 时归档行与活跃行同等参与四路召回——潜意识打捞依赖它。
    /// 两条分支的结果都仍需经调用侧回查后的 hard filter（`is_archived` 的权威判定）。
    pub fn candidate_ids(
        &self,
        query_emb: &[f32],
        top_k: usize,
        include_archived: bool,
    ) -> Vec<String> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        // 候选生成期粗过滤：排除归档（否则归档行会挤占活跃候选名额，稀释召回）
        let eligible = |i: usize| include_archived || !self.entries[i].is_archived;

        // `saturating_mul`：`top_k` 是外部输入（IPC / LLM 参数 / 配置键，`config.rs::get`
        // 零值域校验），乘法溢出在 debug 构建下是 panic、release 下是回绕成一个**小**值
        // （候选池被静默缩水）。饱和到 `usize::MAX` 后由下面的 `cap` 收敛到 `entries.len()`。
        let n_cos = (top_k.saturating_mul(CANDIDATE_MULTIPLIER)).max(CANDIDATE_MIN);

        // 余弦 top-N（向量均 L2 归一化 → cosine == dot）
        let mut sims: Vec<(f32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| eligible(*i))
            .map(|(i, e)| (embedder::cosine(query_emb, &e.emb), i))
            .collect();
        if sims.len() > n_cos {
            sims.select_nth_unstable_by(n_cos, |a, b| {
                b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal)
            });
            sims.truncate(n_cos);
        }
        sims.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));

        // 预分配容量的真上界是 `entries.len()`：下面每一路都只是对同一份 `entries` 取
        // 子集，且 `seen` 按 id 去重 ⇒ 候选数**永远不可能**超过总行数。
        //
        // 修复前直接按 `n_cos + FALLBACK_K * 3` 预分配（A-11 的另一半）：`n_cos` 是
        // `top_k × CANDIDATE_MULTIPLIER(16)`，超大 `top_k`（如 1e6）会先申请 1600 万
        // 槽位，再把它们全部丢弃——纯浪费，且是「外部输入无上限」在内存侧的可观测后果。
        // 调用侧已有统一上限（`retrieval::RecallQuery` 三路皆夹），本行是**第二道兜底**：
        // 即便将来有人直接从别处调本函数，内存占用也只与索引规模成正比。
        let cap = (n_cos + FALLBACK_K * 3).min(self.entries.len());
        let mut candidates: Vec<String> = Vec::with_capacity(cap);
        let mut seen: HashSet<&str> = HashSet::with_capacity(cap);
        for (_, i) in sims {
            let id = &self.entries[i].id;
            if seen.insert(id) {
                candidates.push(id.clone());
            }
        }

        let k = top_k.max(FALLBACK_K);

        // 重要性兜底
        let mut imp: Vec<(f32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| eligible(*i))
            .map(|(i, e)| (e.importance, i))
            .collect();
        imp.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        for (_, i) in imp.into_iter().take(k) {
            let id = &self.entries[i].id;
            if seen.insert(id) {
                candidates.push(id.clone());
            }
        }

        // 近因（最近被回忆）兜底
        let mut rec: Vec<(i64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| eligible(*i))
            .map(|(i, e)| (e.last_accessed, i))
            .collect();
        rec.sort_by_key(|b| std::cmp::Reverse(b.0));
        for (_, i) in rec.into_iter().take(k) {
            let id = &self.entries[i].id;
            if seen.insert(id) {
                candidates.push(id.clone());
            }
        }

        // 新近（最近创建）兜底
        let mut cr: Vec<(i64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| eligible(*i))
            .map(|(i, e)| (e.created_at, i))
            .collect();
        cr.sort_by_key(|b| std::cmp::Reverse(b.0));
        for (_, i) in cr.into_iter().take(k) {
            let id = &self.entries[i].id;
            if seen.insert(id) {
                candidates.push(id.clone());
            }
        }

        candidates
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::db;
    use crate::anima::embedder::{Embedder, HashEmbedder};
    use crate::anima::model::{Memory, MemoryType};

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::init_tables(&conn).unwrap();
        conn
    }

    fn make_mem(
        id: &str,
        content: &str,
        importance: f32,
        created_at: i64,
        last_accessed: i64,
    ) -> Memory {
        Memory {
            id: id.into(),
            content: content.into(),
            memory_type: MemoryType::Episodic,
            embedding: HashEmbedder.embed(content),
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence: 0.1,
            arousal: 0.3,
            stability: 1.0,
            importance,
            access_count: 0,
            created_at,
            last_accessed,
            source: "test".into(),
            tags: vec![],
            is_archived: false,
            base_stability: Some(1.0),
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
        }
    }

    fn brute_top_k(entries: &[Entry], q: &[f32], k: usize) -> Vec<String> {
        let mut scored: Vec<(f32, &Entry)> = entries
            .iter()
            .map(|e| (embedder::cosine(q, &e.emb), e))
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        scored
            .into_iter()
            .take(k)
            .map(|(_, e)| e.id.clone())
            .collect()
    }

    #[test]
    fn test_ensure_ready_rebuilds_from_db() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        for (i, content) in ["我喜欢吃苹果", "我爱吃苹果", "今天天气不错"]
            .iter()
            .enumerate()
        {
            repository::insert(&conn, &make_mem(&format!("m{i}"), content, 0.5, now, now)).unwrap();
        }

        let mut ann = AnnIndex::new("hash", 256);
        let ready = ann.ensure_ready(&conn, "hash", 256).unwrap();
        assert!(ready);
        assert_eq!(ann.len(), 3);
        assert_eq!(ann.model(), "hash");
        assert_eq!(ann.dim(), 256);
        assert!(!ann.dirty);
    }

    #[test]
    fn test_candidate_set_covers_brute_force_top_k() {
        // 构造内容各异的记忆，验证候选集包含暴力余弦 top-k（精确检索，必须全中）
        let contents = [
            "我最喜欢的编程语言是 Rust",
            "我喜欢用 Rust 写系统程序",
            "Rust 的所有权系统很强大",
            "今天去买了一袋苹果",
            "苹果富含维生素 C",
            "周末去看了一部电影",
            "电影的配乐非常好听",
            "那只橘猫在窗台上睡觉",
            "我家的猫叫咪咪",
        ];
        let now = 1_700_000_000_i64;
        let mems: Vec<Memory> = contents
            .iter()
            .enumerate()
            .map(|(i, c)| make_mem(&format!("m{i}"), c, 0.5, now - i as i64 * 60, now))
            .collect();
        let conn = test_conn();
        for m in &mems {
            repository::insert(&conn, m).unwrap();
        }

        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();

        let q_emb = HashEmbedder.embed_query("我想学习 Rust 编程语言");
        // include_archived=false：本测试只关注四路召回覆盖，不涉及归档
        let candidates = ann.candidate_ids(&q_emb, 3, false);

        // 暴力余弦 top-5 必须全部落入候选集
        let gt: Vec<String> = brute_top_k(&ann.entries, &q_emb, 5);
        for id in &gt {
            assert!(
                candidates.contains(id),
                "暴力 top-5 记忆 {id} 必须出现在候选集"
            );
        }
        // 候选集至少 128 条下限
        assert!(candidates.len() >= CANDIDATE_MIN.min(contents.len()));
    }

    #[test]
    fn test_fallback_guarantees_high_importance_and_recent() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        // 一条与查询语义无关但 importance=1.0 的记忆 → 兜底必须进候选
        repository::insert(&conn, &make_mem("hi", "完全无关的噪音内容", 1.0, now, now)).unwrap();
        // 一条语义最相关但 importance 低
        repository::insert(
            &conn,
            &make_mem("rel", "Rust 编程语言 系统编程", 0.1, now, now),
        )
        .unwrap();
        // 大量弱相关内容（淹没余弦）
        for i in 0..20 {
            let m = make_mem(
                &format!("noise{i}"),
                "无关记忆内容填充",
                0.2,
                now - i,
                now - i,
            );
            repository::insert(&conn, &m).unwrap();
        }

        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();

        let q_emb = HashEmbedder.embed_query("Rust 编程");
        let candidates = ann.candidate_ids(&q_emb, 3, false);
        assert!(
            candidates.contains(&"hi".to_string()),
            "高重要性记忆必须进候选集"
        );
        assert!(
            candidates.contains(&"rel".to_string()),
            "最相关记忆必须进候选集"
        );
    }

    #[test]
    fn test_remove_and_add_sync() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        for (i, c) in ["苹果很好吃", "香蕉很甜", "橘子很酸"].iter().enumerate() {
            repository::insert(&conn, &make_mem(&format!("m{i}"), c, 0.5, now, now)).unwrap();
        }
        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();
        assert_eq!(ann.len(), 3);

        // 删除 m1 → 索引同步移除
        ann.remove("m1");
        assert_eq!(ann.len(), 2);
        assert!(!ann.id_to_idx.contains_key("m1"));
        // 已删除 id 再删 → 幂等
        ann.remove("m1");
        assert_eq!(ann.len(), 2);

        // add 新记忆 → 索引新增
        let m3 = make_mem("m3", "西瓜很甜", 0.6, now, now);
        ann.add(
            &m3.id,
            &m3.embedding,
            m3.importance,
            m3.created_at,
            m3.last_accessed,
            m3.is_archived,
        );
        assert_eq!(ann.len(), 3);
        assert!(ann.id_to_idx.contains_key("m3"));

        // 同 id 重复 add → 更新而非重复
        let m3b = make_mem("m3", "西瓜超甜", 0.9, now, now);
        ann.add(
            &m3b.id,
            &m3b.embedding,
            m3b.importance,
            m3b.created_at,
            m3b.last_accessed,
            m3b.is_archived,
        );
        assert_eq!(ann.len(), 3);
    }

    #[test]
    fn test_model_switch_rebuilds() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        for (i, c) in ["苹果很好吃", "香蕉很甜"].iter().enumerate() {
            repository::insert(&conn, &make_mem(&format!("h{i}"), c, 0.5, now, now)).unwrap();
        }
        // bge 模型（512 维）同内容记忆
        let mut b = make_mem("b1", "苹果很好吃", 0.5, now, now);
        b.embedding_dim = 512;
        b.embedding_model = "bge-small-zh".into();
        b.embedding = vec![0.1f32; 512];
        b.embedding[0] = 1.0;
        repository::insert(&conn, &b).unwrap();

        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();
        assert_eq!(ann.len(), 2, "hash 索引只含 2 条 hash 记忆");

        // 切到 bge → 旧索引作废，重建为 bge 记忆
        ann.mark_model_changed("bge-small-zh", 512);
        let ready = ann.ensure_ready(&conn, "bge-small-zh", 512).unwrap();
        assert!(ready);
        assert_eq!(ann.len(), 1, "bge 索引只含 1 条 bge 记忆");
        assert_eq!(ann.entries[0].id, "b1");
    }

    #[test]
    fn test_dim_mismatch_rows_skipped_not_lost() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        // 正常 hash 行
        repository::insert(&conn, &make_mem("h1", "苹果", 0.5, now, now)).unwrap();
        // 维度异常的 hash 行（embedding_dim 声明 256 但内容零向量 → 跳过）
        let mut bad = make_mem("bad", "异常", 0.5, now, now);
        bad.embedding = vec![0.0f32; 256];
        repository::insert(&conn, &bad).unwrap();
        // 512 维行（不同模型）
        let mut b = make_mem("b1", "苹果", 0.5, now, now);
        b.embedding_dim = 512;
        b.embedding_model = "bge-small-zh".into();
        b.embedding = vec![0.1f32; 512];
        b.embedding[0] = 1.0;
        repository::insert(&conn, &b).unwrap();

        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();
        assert_eq!(ann.len(), 1, "零向量与跨模型行不得入索引");
        assert_eq!(ann.entries[0].id, "h1");

        // 数据不丢：DB 中仍是 3 行
        assert_eq!(repository::load_all_active(&conn).unwrap().len(), 3);
    }

    #[test]
    fn test_rebuild_failure_returns_err_not_panic() {
        let conn = Connection::open_in_memory().unwrap(); // 未 init_tables → load 会报错
        let mut ann = AnnIndex::new("hash", 256);
        let result = ann.ensure_ready(&conn, "hash", 256);
        assert!(result.is_err(), "重建失败必须返回 Err 而非 panic");
        assert!(ann.dirty, "失败后保持 dirty，允许下次重试");
    }

    #[test]
    fn test_upsert_skips_other_model() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        repository::insert(&conn, &make_mem("h1", "苹果", 0.5, now, now)).unwrap();
        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();

        // bge 行的 upsert 不得落入 hash 索引
        let b = make_mem("b1", "苹果", 0.5, now, now);
        ann.upsert(UpsertRow {
            id: "b1",
            emb: &b.embedding,
            model: "bge-small-zh",
            dim: 512,
            importance: 0.5,
            created_at: now,
            last_accessed: now,
            is_archived: b.is_archived,
        });
        assert_eq!(ann.len(), 1);
        assert!(!ann.id_to_idx.contains_key("b1"));
    }

    /// 批 2 回归（2026-09-23）：归档行**留在索引内**，是否放行由 `include_archived` 决定。
    /// 覆盖 dreamer 归档语义翻转——此前归档是 `remove(id)`，归档记忆在索引中彻底消失，
    /// 使"归档永不参与召回"成为结构性事实。
    #[test]
    fn test_archived_entries_stay_in_index_and_gate_by_flag() {
        let conn = test_conn();
        let now = 1_700_000_000_i64;
        repository::insert(&conn, &make_mem("a1", "苹果很好吃", 0.5, now, now)).unwrap();
        let mut archived = make_mem("arc", "香蕉很甜", 0.5, now, now);
        archived.is_archived = true;
        repository::insert(&conn, &archived).unwrap();

        let mut ann = AnnIndex::new("hash", 256);
        ann.ensure_ready(&conn, "hash", 256).unwrap();
        assert_eq!(ann.len(), 2, "归档行也必须进索引（rebuild 加载未撤销全量）");

        let q = HashEmbedder.embed_query("香蕉");
        let without = ann.candidate_ids(&q, 5, false);
        assert!(
            !without.contains(&"arc".to_string()),
            "include_archived=false 不得放行归档行: {without:?}"
        );
        let with = ann.candidate_ids(&q, 5, true);
        assert!(
            with.contains(&"arc".to_string()),
            "include_archived=true 必须放行归档行: {with:?}"
        );

        // set_archived：归档 / 潜意识打捞时同步标记，且**不改变索引成员数**
        ann.set_archived("a1", true);
        assert!(
            !ann.candidate_ids(&q, 5, false).contains(&"a1".to_string()),
            "标记归档后活跃查询不再放行"
        );
        assert_eq!(ann.len(), 2, "set_archived 只改标记，不移除成员");
        ann.set_archived("a1", false);
        assert!(
            ann.candidate_ids(&q, 5, false).contains(&"a1".to_string()),
            "取消归档标记后恢复放行"
        );
        // 不存在的 id → 幂等 no-op
        ann.set_archived("not-exist", true);
        assert_eq!(ann.len(), 2);
    }
}
