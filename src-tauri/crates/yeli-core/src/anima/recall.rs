//! L3 Agent 核心层 — Anima 五维混合回忆算法
//! 职责: 语义相关+遗忘+重要性+近因 加权检索（心境一致性已于 2026-12-04 移出打分，见 docs/重点anima.md §3.1）
//! 规则: R3.4.1, R8.6.4

use std::collections::HashSet;

use crate::anima::embedder;
use crate::anima::model::{Memory, Mood, RecalledMemory};
use crate::anima::soul;

// 原心境一致性 15% 并入相关度与近因（0.40→0.50、0.10→0.15）：心境只服务表达语气，不再决定"记起什么"。
const W_RELEVANCE: f32 = 0.50;
const W_RETENTION: f32 = 0.20;
const W_IMPORTANCE: f32 = 0.15;
const W_RECENCY: f32 = 0.15;

/// MMR 多样性权重（对齐 grok-build xai-grok-memory 的 MMR 重排思路，改用 embedding
/// 余弦相似度而非 Jaccard 词集——anima 的 embedding 本就是语义坐标，直接复用）。
/// λ=0.7：相关性优先，同主题扎堆时（与已选集最大相似度 ~1.0）次高分的不同主题
/// 记忆（相似度 ~0.3）可凭 0.3*(1-λ)/λ ≈ 0.13 的分差让位胜出。
const MMR_LAMBDA: f32 = 0.7;
/// MMR 候选池倍数：先按 final_score 取 top (k × 3) 再做 MMR 选择，
/// 避免全量 O(n²) 相似度计算（记忆库可达数千条）。
const MMR_POOL_FACTOR: usize = 3;

/// MMR（Maximal Marginal Relevance）选择：从候选池迭代选取
/// `λ·score - (1-λ)·max_sim(已选集)` 最高的项。
/// 解决 top-k 召回同主题扎堆（grok memory 的 mmr.rs 同款问题）：
/// 一段对话写入的多条记忆 embedding 高度相似，五维加权后包揽 top-k，
/// 实际等于只召回了一个主题。MMR 在保持相关性排序的同时强制主题多样性。
fn mmr_select(
    scored: Vec<(f32, f32, f32, usize)>,
    memories: &[Memory],
    top_k: usize,
) -> Vec<(f32, f32, f32, usize)> {
    if scored.len() <= top_k {
        return scored;
    }
    let pool_size = (top_k.saturating_mul(MMR_POOL_FACTOR)).min(scored.len());
    let pool: Vec<(f32, f32, f32, usize)> = scored.into_iter().take(pool_size).collect();

    let mut selected: Vec<(f32, f32, f32, usize)> = Vec::with_capacity(top_k);
    let mut remaining = pool;
    while selected.len() < top_k && !remaining.is_empty() {
        let mut best_idx = 0;
        let mut best_mmr = f32::NEG_INFINITY;
        for (idx, cand) in remaining.iter().enumerate() {
            let max_sim = selected
                .iter()
                .map(|s| embedder::cosine(&memories[cand.3].embedding, &memories[s.3].embedding))
                .fold(0.0f32, f32::max);
            let mmr = MMR_LAMBDA * cand.0 - (1.0 - MMR_LAMBDA) * max_sim.max(0.0);
            if mmr > best_mmr {
                best_mmr = mmr;
                best_idx = idx;
            }
        }
        selected.push(remaining.remove(best_idx));
    }
    selected
}

/// 主体分区（装载侧）：只保留 `subject` 精确等于本次作用域的记忆。
///
/// 应用现在只有一位主人（非机主 IM 身份在 `im/router.ts` 入口就被丢弃，绑定前只发配对码），
/// 所以多主体的白名单（`shared`）与信任门（`trustGate`）已整体移除。但 `subject` 列仍保留这道
/// **精确匹配**：A2A 远端请求（`a2a:remote`）与机主记忆（`owner`）必须继续隔离；
/// 旧库里历史遗留的非 owner 行（含 `shared`）也因此不会被任何召回入口看到。纯内存、无失败路径。
pub(crate) fn scope_to_subject(memories: &mut Vec<Memory>, subject: &str) {
    memories.retain(|m| m.subject == subject);
}

/// 主体分区：recall 主路径只对 ctx 主体的记忆打分
/// （装载侧已由 `scope_to_subject` 过滤，此处再过滤一层是纵深防御——即便调用方漏挂也不跨主体泄露）。
///
/// `superseded_decay`：被 supersede 的**旧版**记忆的最终分乘子
/// （`anima.confidence.supersededDecay`，默认 `0.3`）。由调用点解析后传入——
/// 本函数刻意**不持有配置依赖**（对齐 `ConfidenceConfig` 的"由调用点解析"约定，
/// 见 `immune.rs:153-154`），传给它的值是纯数据。
///
/// 2026-09-23 第二轮 · 登记项 ③「`supersededDecay` 在语义召回里不生效」。
pub fn recall(
    memories: &mut [Memory],
    query_embedding: &[f32],
    _mood: Mood,
    top_k: usize,
    subject: &str,
    superseded_decay: f32,
    reinforce_scale: f32,
) -> Vec<RecalledMemory> {
    let now = crate::runtime::history::now_secs();

    // ★「被 supersede 的旧版」判定（2026-09-23 第二轮 · 登记项 ③）：
    // 判据**逐字复用** `immune::is_latest`（`immune.rs:506-515`）——
    // 「存在一条**未撤销**的记忆以 `supersedes_id` 指向它」⇒ 它不是最新版。
    // 与 `immune::effective_score`（`immune.rs:495-504`）的分工相同：撤销 → 0（本函数
    // 之前已被 `retrieval.rs` 的硬过滤摘掉），非最新 → ×`superseded_decay`，否则满权。
    //
    // 差异只在**求值范围**：`is_latest` 用一条 SELECT 扫全表，这里在**同一批候选集**内
    // 求值（本函数是纯函数，不持有连接）。生产上 `supersedes_id` 的唯一写入方是
    // `immune::apply_revision`，且新旧两版的 embedding 余弦必然 ≥ 去重阈值
    // （hash 0.85 / 语义 0.92）⇒ 两版几乎必然同时落在 ann 的余弦候选里，
    // 该范围差异在实践中不产生漏判。**残余缺口已如实登记**（跨候选集漏判 ⇒ 旧版留满权）。
    //
    // 作用域刻意收进这个块：`superseded` 借用了 `memories`，若活到函数尾部会与
    // 下方 `&mut memories[i]`（reinforce）冲突。
    let mut scored: Vec<(f32, f32, f32, usize)> = {
        let superseded: HashSet<&str> = memories
            .iter()
            .filter(|m| !m.is_revoked)
            .filter_map(|m| m.supersedes_id.as_deref())
            .collect();

        memories
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let relevance = embedder::cosine(query_embedding, &m.embedding).max(0.0);
                let ret = soul::retention(m, now);
                let recency = {
                    let days = (now - m.created_at) as f32 / 86_400.0;
                    (-days / 30.0).exp()
                };
                let score = W_RELEVANCE * relevance
                    + W_RETENTION * ret
                    + W_IMPORTANCE * m.importance
                    + W_RECENCY * recency;
                // ★ 降权放在「五维加权和**之后**、排序与 MMR **之前**」。
                //
                // 为什么必须在 MMR **之前**：`mmr_select` 先按分数取 top `k×3` 的候选池，
                // 再在其中做多样性选择。若把乘子放在 MMR 之后（只改已入选条目的
                // `final_score`），旧版**照样占着 top_k 名额被返回给 AI**——那正是本项要修的
                // 缺陷本身（"被修正过的旧记忆继续与新版满权竞争"）。放在此处，
                // 降权同时作用于 ① 候选池入选 ② 排序 ③ 最终 `final_score`。
                //
                // 不变量（第二轮裁决 §10-7）：只乘**总分**，因此不动五维权重、
                // 不动 MMR 参数（λ / 池倍数）、不动 `relevance > 0.05` 硬门槛
                // （门槛在下方 filter 里读的是 `rel`，与 `score` 无关）。
                //
                // `superseded_decay == 1.0` 时 `score * 1.0` 是 IEEE-754 **恒等运算**
                // ⇒ 排序、入选集合与副作用（`soul::reinforce` 的作用对象）与改动前
                // 逐位一致，即该因子可被配置**完全关断**（锚：`test_superseded_decay_one_keeps_behavior`）。
                let score = if superseded.contains(m.id.as_str()) {
                    score * superseded_decay
                } else {
                    score
                };
                (score, relevance, ret, i)
            })
            .filter(|(_, rel, _, _)| *rel > 0.05)
            // 主体分区：非 ctx 主体的记忆不参与打分（纵深防御；装载侧见 `scope_to_subject`）
            .filter(|(_, _, _, i)| memories[*i].subject == subject)
            .collect()
    };

    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    // MMR 多样性重排：截断改为 MMR 选择（候选池 top k×3），同主题扎堆让位给
    // 次高分的不同主题记忆。len ≤ top_k 时退化为原截断语义（mmr_select 早退）。
    let scored = mmr_select(scored, memories, top_k);

    scored
        .into_iter()
        .map(|(score, rel, ret, i)| {
            let m = &mut memories[i];
            // ★ v1.4 边④：`reinforce_scale` 由调用点按 persona 尽责度解析后穿透（纯函数不持连接）。
            //   关闸时它恒为 1.0 ⇒ 与旧的裸 `reinforce` 调用（内部固定传 1.0）逐位相同。
            // 带 TTL 的瞬时近况（expires_at 非空）命中召回时不强化：否则旧状态被反复续命。
            if m.expires_at.is_none() {
                soul::reinforce_scaled(m, now, reinforce_scale);
            }
            RecalledMemory {
                feeling: soul::feeling_of(m, ret),
                memory: m.clone(),
                retention: ret,
                relevance: rel,
                final_score: score,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::model::MemoryType;

    fn make_mem(valence: f32, importance: f32, age_secs: i64) -> Memory {
        let now = crate::runtime::history::now_secs();
        // Embedding near [0.5; 256] so cosine with query_emb is ~1.0 for all
        let mut emb = vec![0.5f32; 256];
        emb[0] = 0.5 + valence * 0.1;
        Memory {
            id: format!("mem_{valence}"),
            content: format!("test {valence}"),
            memory_type: MemoryType::Episodic,
            embedding: emb,
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence,
            arousal: 0.3,
            stability: 1.0,
            importance,
            access_count: 0,
            created_at: now - age_secs,
            last_accessed: now - age_secs,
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

    /// 构造指定方向 embedding 的记忆（MMR 测试用）：
    /// axis=0 → [1,0,...]，axis=1 → [0,1,...]（互相正交，cosine=0）
    fn make_mem_axis(id: &str, importance: f32, axis: usize) -> Memory {
        let now = crate::runtime::history::now_secs();
        let mut emb = vec![0.0f32; 256];
        emb[axis] = 1.0;
        Memory {
            id: id.into(),
            content: format!("content {id}"),
            memory_type: MemoryType::Episodic,
            embedding: emb,
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence: 0.0,
            arousal: 0.3,
            stability: 1.0,
            importance,
            access_count: 0,
            created_at: now - 1000,
            last_accessed: now - 1000,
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

    /// MMR 多样性重排（对齐 grok-build xai-grok-memory）：A 组 3 条同主题
    ///（embedding 同向）包揽分数前三，B（正交主题）分数第四但仅略低——
    /// top_k=2 时第二个名额应让位给 B（纯分数排序会选 A2 扎堆）。
    #[test]
    fn test_mmr_select_diversifies_same_topic_cluster() {
        let mut mems = vec![
            make_mem_axis("A1", 0.9, 0), // 主题 A，最高分
            make_mem_axis("A2", 0.5, 0), // 主题 A，次高分（与 A1 cosine=1.0）
            make_mem_axis("A3", 0.4, 0), // 主题 A，第三
            make_mem_axis("B", 0.45, 1), // 主题 B，纯分数低于 A2
        ];
        // query 与 A、B 两轴都相关（0.75/0.66 方向，归一化后 cosine ≈ 0.75 / 0.66）
        let mut q = vec![0.0f32; 256];
        q[0] = 0.75;
        q[1] = 0.66;
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };

        // 纯分数对照：A2 分数应高于 B（证明 MMR 而非分数排序导致 B 胜出）
        // 传 1.0（关断 superseded 降权）：本组不构造修订关系，锚的是原始五维+MMR 语义
        let results = recall(&mut mems, &q, mood, 4, "owner", 1.0, 1.0);
        let score_of = |id: &str| {
            results
                .iter()
                .find(|r| r.memory.id == id)
                .map(|r| r.final_score)
                .unwrap_or_default()
        };
        assert!(
            score_of("A2") > score_of("B"),
            "对照前提：纯分数 A2({}) 应高于 B({})",
            score_of("A2"),
            score_of("B")
        );

        // MMR：top_k=2 → 第一名 A1（最高分），第二名 B（多样性让位）
        let mut mems2 = vec![
            make_mem_axis("A1", 0.9, 0),
            make_mem_axis("A2", 0.5, 0),
            make_mem_axis("A3", 0.4, 0),
            make_mem_axis("B", 0.45, 1),
        ];
        let results2 = recall(&mut mems2, &q, mood, 2, "owner", 1.0, 1.0);
        let ids: Vec<&str> = results2.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], "A1", "最高分仍第一: {ids:?}");
        assert_eq!(
            ids[1], "B",
            "MMR 应让同主题扎堆让位给不同主题（cosine(A2,A1)=1.0 惩罚）: {ids:?}"
        );
    }

    /// 候选数 ≤ top_k 时 MMR 退化为原截断语义（不丢条目）。
    #[test]
    fn test_mmr_select_degrades_when_pool_small() {
        let mut mems = vec![make_mem(0.0, 0.5, 1000), make_mem(0.1, 0.5, 2000)];
        let q = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };
        let results = recall(&mut mems, &q, mood, 5, "owner", 1.0, 1.0);
        assert_eq!(results.len(), 2, "候选不足 top_k 时不应丢条目");
    }

    #[test]
    fn test_recall_excludes_other_subjects() {
        // A 主体私事即便语义完全相关，也不得被 B 主体的会话召回（§17.1）；
        // 历史遗留的 shared 行也不再对任何主体可见（白名单机制已移除，fail-closed）
        let mut mems = vec![make_mem(0.0, 0.5, 1000), make_mem(0.1, 0.5, 1000)];
        mems[1].id = "mem_qq_A".into();
        mems[1].subject = "qq:A".into();
        let mut shared = make_mem(0.2, 0.5, 1000);
        shared.id = "mem_shared".into();
        shared.subject = "shared".into();
        mems.push(shared);

        let q_emb = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };
        let results = recall(&mut mems, &q_emb, mood, 3, "qq:B", 1.0, 1.0);
        assert!(results.is_empty(), "qq:B 什么也看不到（含 shared）");
    }

    /// 装载侧：`scope_to_subject` 精确匹配——owner 只看 owner；A2A 远端看不到机主记忆；
    /// 历史遗留的 shared / 其他主体行谁也看不到；未知主体 fail-closed。
    #[test]
    fn test_scope_to_subject_is_exact_match() {
        let all = || {
            let mut v = vec![
                make_mem(0.0, 0.5, 1000),
                make_mem(0.0, 0.5, 1000),
                make_mem(0.0, 0.5, 1000),
                make_mem(0.0, 0.5, 1000),
            ];
            for (m, (id, subject)) in v.iter_mut().zip([
                ("own", "owner"),
                ("remote", "a2a:remote"),
                ("legacy_shared", "shared"),
                ("legacy_qq", "qq:A"),
            ]) {
                m.id = id.into();
                m.subject = subject.into();
            }
            v
        };
        let ids = |v: &[Memory]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();

        let mut v = all();
        scope_to_subject(&mut v, "owner");
        assert_eq!(ids(&v), vec!["own"], "owner 只看自己的");

        let mut v = all();
        scope_to_subject(&mut v, "a2a:remote");
        assert_eq!(ids(&v), vec!["remote"], "A2A 远端看不到机主记忆");

        let mut v = all();
        scope_to_subject(&mut v, "nobody");
        assert!(v.is_empty(), "未知主体 fail-closed");
    }

    #[test]
    fn test_recall_returns_top_k() {
        let mut mems: Vec<Memory> = (0..5).map(|i| make_mem(0.0, 0.5, i * 1000)).collect();
        let q_emb = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };
        let results = recall(&mut mems, &q_emb, mood, 3, "owner", 1.0, 1.0);
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn test_ttl_memory_is_not_reinforced_on_recall() {
        let mut mems = vec![make_mem(0.0, 0.5, 100000), make_mem(0.0, 0.5, 100000)];
        mems[0].id = "ttl".into();
        mems[0].expires_at = Some(i64::MAX);
        mems[1].id = "fact".into();
        let q_emb = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };
        let res = recall(&mut mems, &q_emb, mood, 2, "owner", 1.0, 1.0);
        assert_eq!(res.len(), 2);
        let ttl = res.iter().find(|r| r.memory.id == "ttl").unwrap();
        let fact = res.iter().find(|r| r.memory.id == "fact").unwrap();
        assert_eq!(ttl.memory.access_count, 0, "带 TTL 的近况不得被强化");
        assert_eq!(fact.memory.access_count, 1);
    }

    #[test]
    fn test_mood_does_not_affect_ranking() {
        // 2026-12-04：心境一致性移出打分——同一批记忆在悲伤/开心心境下排序必须逐位一致
        let sad = Mood {
            valence: -0.8,
            arousal: 0.3,
        };
        let happy = Mood {
            valence: 0.8,
            arousal: 0.3,
        };
        let q_emb = vec![0.5f32; 256];
        let mut a = vec![make_mem(0.8, 0.5, 100000), make_mem(-0.8, 0.5, 100000)];
        let mut b = a.clone();
        let ra = recall(&mut a, &q_emb, sad, 2, "owner", 1.0, 1.0);
        let rb = recall(&mut b, &q_emb, happy, 2, "owner", 1.0, 1.0);
        let ids =
            |r: &Vec<RecalledMemory>| r.iter().map(|x| x.memory.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&ra), ids(&rb));
    }

    #[test]
    fn test_recall_reinforces_memories() {
        let mut mems = vec![make_mem(0.8, 0.5, 1000)];
        let old_access = mems[0].access_count;
        let old_stability = mems[0].stability;
        let q_emb = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };
        let _results = recall(&mut mems, &q_emb, mood, 1, "owner", 1.0, 1.0);
        assert_eq!(mems[0].access_count, old_access + 1);
        assert!(mems[0].stability > old_stability);
    }

    // ── 登记项 ③：被 supersede 的旧版在语义召回里降权（2026-09-23 第二轮）──

    /// 构造「新版修订旧版」的一对记忆：`new.supersedes_id = Some("old")`（revision 2）。
    /// 两条除 `importance` 外**完全相同**（同 embedding / 同时间 / 同效价），
    /// 于是分差只来自 `importance` 这一项，可精确预测。
    fn make_supersede_pair(old_importance: f32, new_importance: f32) -> Vec<Memory> {
        let mut old = make_mem(0.0, old_importance, 1000);
        old.id = "old".into();
        old.revision = 1;
        let mut new = make_mem(0.0, new_importance, 1000);
        new.id = "new".into();
        new.supersedes_id = Some("old".into());
        new.revision = 2;
        vec![old, new]
    }

    /// ★ 登记项 ③ 锚：被 supersede 的旧版必须在召回里**降权**。
    ///
    /// 拦什么：`anima.confidence.supersededDecay`（默认 0.3）此前只被
    /// `immune::effective_score` 的两个 **UI 列表**函数消费（`list_revoked_memories` /
    /// `memory_history`），`recall.rs` / `retrieval.rs` **零引用** ⇒ 设计承诺的
    /// 「新记忆 supersedes 旧记忆、旧版不删不 revoke 只在降权、可回溯」在 AI 实际召回面上
    /// **等于不存在**：被修正掉的错误版本以满权与新版本同权竞争。
    ///
    /// **变异验证**：把 `recall.rs` 里的 `score * superseded_decay` 改回 `score`
    /// → 本测试即红（旧版凭更高的 importance 反超排第一）。
    #[test]
    fn test_superseded_memory_is_downweighted_in_recall() {
        let q_emb = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };

        // 新版刻意给**更低**的 importance（0.3 vs 0.5）：不降权时旧版必然领先
        // ⇒ 「旧版排到新版之后」只可能来自降权，不可能来自五维权重的巧合。
        let mut mems = make_supersede_pair(0.5, 0.3);
        let results = recall(&mut mems, &q_emb, mood, 5, "owner", 0.3, 1.0);
        let ids: Vec<&str> = results.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["new", "old"],
            "被 supersede 的旧版必须降到新版之后: {ids:?}"
        );

        // 对照（防"新版天然分高"式假绿）：关断降权（decay = 1.0）时旧版凭 importance 反超
        let mut mems_off = make_supersede_pair(0.5, 0.3);
        let off = recall(&mut mems_off, &q_emb, mood, 5, "owner", 1.0, 1.0);
        let off_ids: Vec<&str> = off.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(
            off_ids,
            vec!["old", "new"],
            "关断降权时旧版应仍领先（本测试的对照前提）: {off_ids:?}"
        );

        // top_k = 1：旧版必须被**挤出注入名额**（不是"排后面"而是根本不该被返回）
        let mut mems_tight = make_supersede_pair(0.5, 0.3);
        let tight = recall(&mut mems_tight, &q_emb, mood, 1, "owner", 0.3, 1.0);
        assert_eq!(tight.len(), 1);
        assert_eq!(
            tight[0].memory.id, "new",
            "top_k=1 时旧版必须让位（降权在 MMR 之前生效）"
        );
    }

    /// ★ 登记项 ③ 硬约束 ④：`superseded_decay == 1.0` 时**可完全关断**——
    /// 与"根本不存在修订关系"逐位一致。
    ///
    /// 做法（关键）：在**同一个候选集、同一次 `recall` 调用**里放两对逐项同质的记忆——
    /// `old(importance 0.5) ← new(0.3)` 构成修订关系，`old2(0.5)` / `new2(0.3)` 不构成。
    /// `old` 与 `old2` 的五维输入**逐项相同**（同 embedding、同时间、同效价、同 importance），
    /// 唯一差异就是 `old` 多走一次 `× superseded_decay`。于是：
    /// - `decay = 1.0` → 两者总分必须**逐位相同**（`score * 1.0` 是 IEEE-754 恒等运算）；
    /// - `new` 与 `new2` 都不在 superseded 集内，其逐位相同是**实验装置自检**
    ///   （若它们不同，说明装置本身不确定，上面的结论不可信）。
    ///
    /// 为什么不用"两次调用比对"：`recall` 内部读墙钟（`now`），跨调用的秒级抖动会引入
    /// ~1e-7 的 recency 差 ⇒ 逐位断言会变成偶发假红。同一次调用内不存在该问题。
    ///
    /// **变异验证**：把 decay=1.0 仍走乘子并把它错写成别的值（如 `0.99`）、
    /// 或把判据从「未撤销的 `supersedes_id`」改成别的 ⇒ 本测试即红。
    #[test]
    fn test_superseded_decay_one_keeps_behavior() {
        let q_emb = vec![0.5f32; 256];
        let mood = Mood {
            valence: 0.0,
            arousal: 0.3,
        };

        // 装置：两对同质记忆（后者不构成修订关系）
        let mut mems = make_supersede_pair(0.5, 0.3);
        let mut twin_old = make_mem(0.0, 0.5, 1000);
        twin_old.id = "old2".into();
        let mut twin_new = make_mem(0.0, 0.3, 1000);
        twin_new.id = "new2".into();
        mems.push(twin_old);
        mems.push(twin_new);

        let score_of = |results: &[RecalledMemory], id: &str| -> f32 {
            results
                .iter()
                .find(|r| r.memory.id == id)
                .map(|r| r.final_score)
                .expect("id 必须出现在结果中")
        };

        // ① decay = 1.0：关断 ⇒ 被 supersede 的 old 与同质未修订的 old2 逐位相同
        let on = recall(&mut mems.clone(), &q_emb, mood, 4, "owner", 1.0, 1.0);
        assert_eq!(
            score_of(&on, "new").to_bits(),
            score_of(&on, "new2").to_bits(),
            "装置自检：两条无修订关系的同质记忆必须逐位同分"
        );
        assert_eq!(
            score_of(&on, "old").to_bits(),
            score_of(&on, "old2").to_bits(),
            "decay=1.0 时旧版总分必须与同质未修订记忆逐位相同（{} vs {}）",
            score_of(&on, "old"),
            score_of(&on, "old2")
        );
        let on_ids: Vec<&str> = on.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(
            on_ids,
            vec!["old", "old2", "new", "new2"],
            "decay=1.0 时排序即原始五维排序（importance 0.5 在前）: {on_ids:?}"
        );

        // ② 对照组 decay = 0.3：唯一变化就是 old 被压到末位
        let off = recall(&mut mems, &q_emb, mood, 4, "owner", 0.3, 1.0);
        let off_ids: Vec<&str> = off.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(
            off_ids,
            vec!["old2", "new", "new2", "old"],
            "decay=0.3 时旧版必须掉到同质未修订记忆之后: {off_ids:?}"
        );
    }
}
