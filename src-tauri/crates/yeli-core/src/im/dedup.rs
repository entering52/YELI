//! 通用入站消息去重（渠道无关；移植自前端 `messageDeduplicator.ts`，阶段四 Commit 1）。
//!
//! - `msg_id` 优先（网关重连/resume 后重投同一条消息的典型场景）；
//! - 无 `msg_id` 但有文本内容时退化为内容哈希去重（item_list 微信形态）；
//! - 空 `msg_id` 不计入 id 去重（否则首条空 id 会把后续所有无 id 消息误判为重复）。
//!
//! 与前端版的差异（有意）：
//! - **有界**：两张账本各自限容（默认 4096 条），超限淘汰最旧——前端版只靠定时 cleanup，
//!   遇到异常长连接 + 海量唯一 id 会无界增长；
//! - **TTL 在读路径生效**：超龄条目即使还没被 cleanup 扫到也视为未见过；
//! - 内容哈希换成 64 位 FNV-1a（前端是 32 位 JS 哈希，碰撞会把两条不同的话误杀）。

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// 默认条目存活时间：1 小时。
pub const DEFAULT_MAX_AGE_MS: i64 = 60 * 60 * 1000;
/// 默认单账本容量上限。
pub const DEFAULT_CAPACITY: usize = 4096;

/// 64 位 FNV-1a（确定性、无依赖；仅用于去重，不用于任何安全判定）。
fn content_hash(joined: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    joined
        .bytes()
        .fold(OFFSET, |h, b| (h ^ u64::from(b)).wrapping_mul(PRIME))
}

/// 一张有界 + 带时间戳的账本。`order` 按插入时间升序，用于淘汰与过期清扫。
struct Ledger<K: Eq + Hash + Clone> {
    seen: HashMap<K, i64>,
    order: VecDeque<(K, i64)>,
    capacity: usize,
}

impl<K: Eq + Hash + Clone> Ledger<K> {
    fn new(capacity: usize) -> Self {
        Self {
            seen: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// 弹出队首并（仅当它仍是该 key 的最新记录时）从 `seen` 删除。
    fn pop_oldest(&mut self) {
        if let Some((key, ts)) = self.order.pop_front() {
            if self.seen.get(&key) == Some(&ts) {
                self.seen.remove(&key);
            }
        }
    }

    /// 清掉所有早于 `cutoff` 的条目。
    fn purge_before(&mut self, cutoff: i64) {
        while let Some((_, ts)) = self.order.front() {
            if *ts < cutoff {
                self.pop_oldest();
            } else {
                break;
            }
        }
    }

    fn contains(&self, key: &K) -> bool {
        self.seen.contains_key(key)
    }

    fn insert(&mut self, key: K, now: i64) {
        self.seen.insert(key.clone(), now);
        self.order.push_back((key, now));
        while self.seen.len() > self.capacity {
            self.pop_oldest();
        }
        // `order` 里的过期重复项（同 key 重插）会随队首推进被清掉；这里再兜底限长，
        // 防止"反复重插同一 key"把队列撑大。
        while self.order.len() > self.capacity.saturating_mul(2) {
            self.pop_oldest();
        }
    }

    fn clear(&mut self) {
        self.seen.clear();
        self.order.clear();
    }

    fn len(&self) -> usize {
        self.seen.len()
    }
}

/// 入站消息去重器（线程不安全；适配器自行包 `Mutex`）。
pub struct MessageDeduplicator {
    max_age_ms: i64,
    ids: Ledger<String>,
    hashes: Ledger<u64>,
}

impl Default for MessageDeduplicator {
    fn default() -> Self {
        Self::new()
    }
}

impl MessageDeduplicator {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_CAPACITY, DEFAULT_MAX_AGE_MS)
    }

    pub fn with_limits(capacity: usize, max_age_ms: i64) -> Self {
        Self {
            max_age_ms,
            ids: Ledger::new(capacity),
            hashes: Ledger::new(capacity),
        }
    }

    /// 判断是否重复；未见过则登记并返回 `false`。
    /// `texts` 为该消息所有文本项（空串会被忽略）。
    pub fn is_duplicate(&mut self, msg_id: &str, texts: &[&str]) -> bool {
        self.is_duplicate_at(crate::runtime::history::now_ms(), msg_id, texts)
    }

    /// 同 [`Self::is_duplicate`]，时钟由调用方注入（测试用）。
    pub fn is_duplicate_at(&mut self, now_ms: i64, msg_id: &str, texts: &[&str]) -> bool {
        self.cleanup_at(now_ms, self.max_age_ms);

        if !msg_id.is_empty() && self.ids.contains(&msg_id.to_string()) {
            return true;
        }

        let joined: String = texts.iter().filter(|t| !t.is_empty()).copied().collect();
        let has_text = !joined.is_empty();
        let hash = content_hash(&joined);
        if has_text && self.hashes.contains(&hash) {
            return true;
        }

        if !msg_id.is_empty() {
            self.ids.insert(msg_id.to_string(), now_ms);
        }
        if has_text {
            self.hashes.insert(hash, now_ms);
        }
        false
    }

    /// 清掉超过 `max_age_ms` 的条目（读路径已自动调用；暴露给适配器的周期清扫）。
    pub fn cleanup(&mut self) {
        self.cleanup_at(crate::runtime::history::now_ms(), self.max_age_ms);
    }

    pub fn cleanup_at(&mut self, now_ms: i64, max_age_ms: i64) {
        let cutoff = now_ms.saturating_sub(max_age_ms);
        self.ids.purge_before(cutoff);
        self.hashes.purge_before(cutoff);
    }

    pub fn reset(&mut self) {
        self.ids.clear();
        self.hashes.clear();
    }

    /// 当前登记的 (id 数, 内容哈希数)。
    pub fn len(&self) -> (usize, usize) {
        (self.ids.len(), self.hashes.len())
    }

    pub fn is_empty(&self) -> bool {
        self.ids.len() == 0 && self.hashes.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_000_000;

    #[test]
    fn same_msg_id_is_duplicate() {
        let mut d = MessageDeduplicator::new();
        assert!(!d.is_duplicate_at(T0, "m1", &["a"]));
        assert!(d.is_duplicate_at(T0 + 1, "m1", &["completely different"]));
    }

    #[test]
    fn empty_msg_id_does_not_poison_id_ledger() {
        let mut d = MessageDeduplicator::new();
        assert!(!d.is_duplicate_at(T0, "", &["第一条"]));
        // 空 id 不入账：第二条无 id 且内容不同，不得被误判为重复
        assert!(!d.is_duplicate_at(T0 + 1, "", &["第二条"]));
        assert_eq!(d.len().0, 0, "空 msg_id 不计入 id 账本");
    }

    #[test]
    fn no_id_falls_back_to_content_hash() {
        let mut d = MessageDeduplicator::new();
        assert!(!d.is_duplicate_at(T0, "", &["你好"]));
        assert!(d.is_duplicate_at(T0 + 1, "", &["你好"]));
        assert!(!d.is_duplicate_at(T0 + 2, "", &["你好吗"]));
    }

    #[test]
    fn empty_texts_never_match_by_content() {
        let mut d = MessageDeduplicator::new();
        assert!(!d.is_duplicate_at(T0, "", &[]));
        assert!(!d.is_duplicate_at(T0 + 1, "", &[""]));
        assert!(!d.is_duplicate_at(T0 + 2, "", &[]));
        assert_eq!(d.len(), (0, 0));
    }

    #[test]
    fn multi_part_texts_are_joined_before_hashing() {
        let mut d = MessageDeduplicator::new();
        assert!(!d.is_duplicate_at(T0, "", &["ab", "c"]));
        assert!(
            d.is_duplicate_at(T0 + 1, "", &["a", "bc"]),
            "与前端 texts.join('') 同口径"
        );
    }

    #[test]
    fn entries_expire_after_ttl_even_without_explicit_cleanup() {
        let mut d = MessageDeduplicator::with_limits(16, 1_000);
        assert!(!d.is_duplicate_at(T0, "m1", &["x"]));
        assert!(d.is_duplicate_at(T0 + 999, "m1", &["x"]));
        // 超过 TTL：读路径自动清扫，视为未见过并重新登记
        assert!(!d.is_duplicate_at(T0 + 2_000, "m1", &["x"]));
        assert!(d.is_duplicate_at(T0 + 2_001, "m1", &["x"]));
    }

    #[test]
    fn capacity_is_bounded_and_evicts_oldest() {
        let mut d = MessageDeduplicator::with_limits(3, DEFAULT_MAX_AGE_MS);
        for i in 0..10 {
            let id = format!("m{i}");
            assert!(!d.is_duplicate_at(T0 + i, &id, &[]));
        }
        assert_eq!(d.len().0, 3, "账本不得超过容量");
        // 最旧的已被淘汰 → 重投视为新消息；最新的仍在 → 判重
        assert!(!d.is_duplicate_at(T0 + 20, "m0", &[]));
        assert!(d.is_duplicate_at(T0 + 21, "m9", &[]));
    }

    #[test]
    fn reset_and_cleanup() {
        let mut d = MessageDeduplicator::new();
        assert!(!d.is_duplicate_at(T0, "m1", &["x"]));
        d.cleanup_at(T0 + DEFAULT_MAX_AGE_MS + 1, DEFAULT_MAX_AGE_MS);
        assert!(d.is_empty(), "cleanup 清掉超龄条目");
        assert!(!d.is_duplicate_at(T0 + DEFAULT_MAX_AGE_MS + 2, "m2", &["y"]));
        d.reset();
        assert!(d.is_empty());
    }

    #[test]
    fn content_hash_is_stable_and_discriminating() {
        assert_eq!(content_hash("abc"), content_hash("abc"));
        assert_ne!(content_hash("abc"), content_hash("abd"));
        assert_ne!(content_hash(""), content_hash("a"));
    }
}
