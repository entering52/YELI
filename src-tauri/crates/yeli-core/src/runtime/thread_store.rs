// runtime 线程存储 — 完全照搬 codex-rs thread-store 架构（2026-08-27）
// 对应 codex: thread-store/src/store.rs（trait）+ local/（LocalThreadStore: JSONL rollout
// 为主真相 + SQLite state DB 做元数据索引/list 查询——与 codex 落地方式一致）。
// 职责: ThreadStore trait + LocalThreadStore（创建/追加/加载/列表/归档/删除 + fork 支持）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ts_rs::TS;

use super::history::{now_ms, HistoryPosition, RolloutItem, SessionMeta, TurnInterruptedEvent};
use super::protocol::ThreadId;
use super::rollout::{
    find_rollout_path_by_rollout_id, read_session_meta_line, RolloutFileName, RolloutLineReader,
    RolloutRecorder, ARCHIVED_SESSIONS_SUBDIR, COMPRESSED_SUFFIX, SESSIONS_SUBDIR,
};

/// 线程元数据索引（SQLite threads 表的镜像类型）。
/// wire camelCase（rpc.rs ListThreads 响应; SQLite 侧为纯 SQL 列映射，不走 JSON serde，
/// rename 无持久化兼容风险）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct StoredThread {
    pub thread_id: ThreadId,
    pub session_id: String,
    pub title: String,
    pub originator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread: Option<ThreadId>,
    /// rollout 标识（None = 旧行未迁移 ≡ thread_id）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_id: Option<ThreadId>,
    pub rollout_path: String,
    /// ms 时间戳/计数（wire 为 JSON number——ts(type) 覆盖 ts-rs 的 i64→bigint 默认）。
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number")]
    pub updated_at_ms: i64,
    pub archived: bool,
    #[ts(type = "number")]
    pub item_count: i64,
}

/// 加载出的线程历史（对应 codex StoredThreadHistory）。
#[derive(Debug, Clone)]
pub struct StoredThreadHistory {
    pub thread_id: ThreadId,
    pub items: Vec<RolloutItem>,
}

#[derive(Debug, Clone)]
pub struct CreateThreadParams {
    pub thread_id: ThreadId,
    pub session_id: String,
    pub originator: String,
    pub forked_from: Option<ThreadId>,
    pub parent_thread: Option<ThreadId>,
    pub title: String,
    /// 显式 rollout 标识（None ≡ thread_id; thread:rollout 1:N 时 ≠ thread_id）。
    pub rollout_id: Option<ThreadId>,
    /// reference-backed 血缘指针（fork 子线程指向源 rollout 前缀终点）。
    pub history_base: Option<HistoryPosition>,
    /// fork 中断标记（源回合未完成时 create 落盘的分叉锚点）。
    pub interrupted_turn: Option<TurnInterruptedEvent>,
}

#[derive(Debug, Clone)]
pub struct AppendThreadItemsParams {
    pub thread_id: ThreadId,
    pub items: Vec<RolloutItem>,
}

#[derive(Debug, Clone)]
pub struct LoadThreadHistoryParams {
    pub thread_id: ThreadId,
    pub include_archived: bool,
}

#[derive(Debug, Clone)]
pub struct ListThreadsParams {
    pub include_archived: bool,
    /// 会话过滤（None = 全部）。
    pub session_id: Option<String>,
}

/// fork 边界（对应 codex ForkBoundary）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkBoundary {
    /// 继承源线程最新持久化状态（含运行中回合的中途截断 → interrupted 标记）。
    Latest,
    /// 继承至该回合（含）为止的历史——回合须已完成。
    ThroughTurn(String),
    /// 继承该回合之前的历史（不含该回合）。
    BeforeTurn(String),
}

/// fork 边界的序列化形态（命令层/前端参数 → ForkBoundary）。
/// wire: { "kind": "latest" } | { "kind": "through_turn"|"before_turn", "turnId" }
///（codex thread/fork 的 lastTurnId 同为 camelCase 回合边界字段；变体名 snake_case）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ForkBoundarySpec {
    Latest,
    ThroughTurn { turn_id: String },
    BeforeTurn { turn_id: String },
}

impl From<ForkBoundarySpec> for ForkBoundary {
    fn from(spec: ForkBoundarySpec) -> Self {
        match spec {
            ForkBoundarySpec::Latest => ForkBoundary::Latest,
            ForkBoundarySpec::ThroughTurn { turn_id } => ForkBoundary::ThroughTurn(turn_id),
            ForkBoundarySpec::BeforeTurn { turn_id } => ForkBoundary::BeforeTurn(turn_id),
        }
    }
}

/// fork 准备参数（对应 codex PrepareForkParams）。
#[derive(Debug, Clone)]
pub struct PrepareForkParams {
    /// 源线程（继承其元数据）。
    pub thread_id: ThreadId,
    /// 请求的包含/排除边界。
    pub boundary: ForkBoundary,
}

/// 冻结的 fork 快照（对应 codex PreparedFork; 裁剪 source_reservation——
/// yeli 删除保护走 rollout 引用扫描，无独立 reservation 句柄）。
#[derive(Debug, Clone)]
pub struct PreparedFork {
    /// 直接源线程（即使 history_base 指向更早祖先）。
    pub source_thread_id: ThreadId,
    /// 血缘指针（None = 空历史 fork）。
    pub history_base: Option<HistoryPosition>,
    /// 边界截断后的模型上下文（子线程 in-memory 初始化用）。
    pub model_context: Arc<Vec<RolloutItem>>,
    /// 源回合未完成时的中断标记（create 落盘）。
    pub interrupted_turn: Option<TurnInterruptedEvent>,
}

/// lineage 单段: 一个 rollout 贡献给线程历史的不可变范围（codex RolloutLineageSegment）。
/// 消费范围 = [start_ordinal, end_ordinal_exclusive)——meta 行按类型排除。
#[derive(Debug, Clone)]
pub(crate) struct RolloutLineageSegment {
    /// 段所属 rollout 标识。
    pub rollout_id: ThreadId,
    pub rollout_path: PathBuf,
    /// 段自身条目首个 ordinal（根段 = 1; fork 段 = 自身 base.end_ordinal_exclusive + 1，
    /// 即继承前缀后本段条目续号起点——对齐 codex SQL 范围查询的区间左端点）。
    pub start_ordinal: u64,
    /// 段终点（None = 文件末尾，primary 段）; end_ordinal_exclusive 为排他上界。
    pub end: Option<HistoryPosition>,
}

/// 沿 history_base 指针解析出的有序 rollout 段列表（最老在前）。
/// 读取侧消费有界段而无需自行解析/变更 fork 指针（codex RolloutLineage 语义）。
#[derive(Debug, Clone)]
pub(crate) struct RolloutLineage {
    pub segments: Vec<RolloutLineageSegment>,
}

/// lineage 拼接的单条条目: prepare_fork 切边界需要所属段与 ordinal。
#[derive(Debug, Clone)]
pub(crate) struct LineageEntry {
    pub item: RolloutItem,
    /// 所属段的 rollout_id（切边界后定位 history_base 指向）。
    pub rollout_id: ThreadId,
    /// 条目 ordinal（行缺失 ordinal 时按行位回退——与写入侧计数一致）。
    pub ordinal: u64,
}

/// 条目关联的回合 id（ResponseItem 信封 / Event 存档携带）。
fn item_turn_id(item: &RolloutItem) -> Option<&str> {
    match item {
        RolloutItem::ResponseItem(env) => env.turn_id.as_deref(),
        RolloutItem::Event(ev) => ev.turn_id.as_deref(),
        _ => None,
    }
}

/// 末回合完整性检测: 末条带 turn_id 的 ResponseItem 之后无该回合的
/// turn_complete/turn_aborted 归档 → 未完成（fork Latest 时转 interrupted 标记）。
fn last_incomplete_turn(entries: &[LineageEntry]) -> Option<String> {
    let last_turn = entries.iter().rev().find_map(|e| match &e.item {
        RolloutItem::ResponseItem(env) => env.turn_id.clone(),
        _ => None,
    })?;
    let completed = entries.iter().any(|e| match &e.item {
        RolloutItem::Event(ev) => {
            ev.turn_id.as_deref() == Some(last_turn.as_str())
                && matches!(ev.kind.as_str(), "turn_complete" | "turn_aborted")
        }
        _ => false,
    });
    (!completed).then_some(last_turn)
}

/// 回合进行中判定（codex paginated_fork ThroughTurn 守卫: inProgress turn 拒绝
/// 分叉 InvalidRequest「lastTurnId identifies an in-progress turn」）:
/// 该 turn_id 无任何 turn_complete/turn_aborted 归档 → 半截回合。
fn turn_is_in_progress(entries: &[LineageEntry], turn_id: &str) -> bool {
    !entries.iter().any(|e| match &e.item {
        RolloutItem::Event(ev) => {
            ev.turn_id.as_deref() == Some(turn_id)
                && matches!(ev.kind.as_str(), "turn_complete" | "turn_aborted")
        }
        _ => false,
    })
}

/// ThreadStore trait（codex 全集的裁剪: 去掉 projects/sections/search 分页——
/// 本项目前端尚无对应 UI；保留核心生命周期 + fork 所需能力）。
#[async_trait]
pub trait ThreadStore: Send + Sync + 'static {
    async fn create_thread(&self, params: CreateThreadParams) -> Result<(), String>;
    /// 恢复（打开既有 rollout 追加写；.zst 自动解压续写）。
    async fn resume_thread(&self, thread_id: &ThreadId) -> Result<(), String>;
    async fn append_items(&self, params: AppendThreadItemsParams) -> Result<(), String>;
    async fn flush_thread(&self, thread_id: &ThreadId) -> Result<(), String>;
    /// 关闭: flush + zstd 压缩（文件收口）。
    async fn shutdown_thread(&self, thread_id: &ThreadId) -> Result<(), String>;
    async fn load_history(
        &self,
        params: LoadThreadHistoryParams,
    ) -> Result<StoredThreadHistory, String>;
    async fn read_thread(&self, thread_id: &ThreadId) -> Result<Option<StoredThread>, String>;
    async fn list_threads(&self, params: ListThreadsParams) -> Result<Vec<StoredThread>, String>;
    async fn update_thread_metadata(
        &self,
        thread_id: &ThreadId,
        title: Option<String>,
    ) -> Result<(), String>;
    async fn archive_thread(&self, thread_id: &ThreadId) -> Result<(), String>;
    async fn unarchive_thread(&self, thread_id: &ThreadId) -> Result<StoredThread, String>;
    async fn delete_thread(&self, thread_id: &ThreadId) -> Result<(), String>;
    /// fork（copy 语义）: 从源线程复制历史（子代理派生用; Interrupted 语义 =
    /// 当前持久化历史原样拷贝），新线程记录 forked_from lineage。
    async fn fork_thread(
        &self,
        source: &ThreadId,
        new_params: CreateThreadParams,
    ) -> Result<StoredThreadHistory, String>;
    /// fork（reference-backed 语义，对应 codex prepare_fork）: 冻结源历史到
    /// 边界位置，产出 history_base 指针 + 模型上下文——子 rollout 不复制条目，
    /// 读取侧沿 lineage 拼接（thread:rollout 1:N 地基）。
    async fn prepare_fork(&self, params: PrepareForkParams) -> Result<PreparedFork, String>;
}

/// 本地文件 + SQLite 实现（对应 codex LocalThreadStore）。
/// Clone 廉价: root 克隆 + live 记录器克隆（共享 mpsc writer 通道，写入收敛同一任务）。
pub struct LocalThreadStore {
    /// 应用数据根目录（rollouts/ 与 index.db 挂在其下）。
    root: PathBuf,
    /// 活跃线程的记录器（shutdown 后移除）。
    live: Mutex<HashMap<ThreadId, RolloutRecorder>>,
}

impl Clone for LocalThreadStore {
    fn clone(&self) -> Self {
        let live = self.live.lock().map(|g| g.clone()).unwrap_or_else(|e| {
            tracing::error!(
                error = %e,
                "LocalThreadStore::clone: live 锁已中毒（此前某持锁线程 panic），\
                 回退为空 map——活跃 recorder 引用将丢失，受影响线程需重新 resume_thread"
            );
            HashMap::new()
        });
        Self {
            root: self.root.clone(),
            live: Mutex::new(live),
        }
    }
}

impl LocalThreadStore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(root.join(SESSIONS_SUBDIR))
            .map_err(|e| format!("创建 rollouts 目录失败: {e}"))?;
        Self::init_index(&root)?;
        Ok(Self {
            root,
            live: Mutex::new(HashMap::new()),
        })
    }

    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    fn index_path(root: &Path) -> PathBuf {
        root.join("rollouts").join("index.db")
    }

    fn init_index(root: &Path) -> Result<(), String> {
        let conn = rusqlite::Connection::open(Self::index_path(root))
            .map_err(|e| format!("打开线程索引失败: {e}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS threads (
                thread_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL DEFAULT 'default',
                title TEXT NOT NULL DEFAULT '',
                originator TEXT NOT NULL DEFAULT 'main',
                forked_from TEXT,
                parent_thread TEXT,
                rollout_id TEXT,
                rollout_path TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                archived INTEGER NOT NULL DEFAULT 0,
                item_count INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_threads_session ON threads(session_id);
            CREATE INDEX IF NOT EXISTS idx_threads_updated ON threads(updated_at_ms DESC);",
        )
        .map_err(|e| format!("建 threads 表失败: {e}"))?;
        // 既有库迁移: 补 rollout_id 列（重复执行容错——duplicate column 忽略）。
        if let Err(e) = conn.execute_batch("ALTER TABLE threads ADD COLUMN rollout_id TEXT;") {
            if !e.to_string().contains("duplicate column") {
                return Err(format!("threads 表迁移失败: {e}"));
            }
        }
        // 旧行回填: rollout_id ≡ thread_id（1:N 之前的历史文件命名即此约定）。
        conn.execute_batch("UPDATE threads SET rollout_id = thread_id WHERE rollout_id IS NULL;")
            .map_err(|e| format!("threads 表 rollout_id 回填失败: {e}"))?;
        Ok(())
    }

    fn open_index(&self) -> Result<rusqlite::Connection, String> {
        rusqlite::Connection::open(Self::index_path(&self.root))
            .map_err(|e| format!("打开线程索引失败: {e}"))
    }

    /// 新 rollout 文件名（对齐 codex RolloutFileName: rollout-<ts>-<thread_id>[_<rollout_id>].jsonl）。
    fn rollout_path_for(&self, thread_id: &str, rollout_id: &str) -> PathBuf {
        self.root
            .join(SESSIONS_SUBDIR)
            .join(RolloutFileName::render(thread_id, rollout_id))
    }

    /// 线程有效 rollout_id（旧行 NULL ≡ thread_id）。
    fn effective_rollout_id(row: &StoredThread) -> ThreadId {
        row.rollout_id
            .clone()
            .unwrap_or_else(|| row.thread_id.clone())
    }

    /// 解析线程 rollout 路径: 索引记录优先，缺失时按命名约定回退（迁移/手工放置兼容）。
    fn resolve_rollout_path(&self, row_path: &str, thread_id: &str) -> PathBuf {
        let p = PathBuf::from(row_path);
        if p.exists() {
            return p;
        }
        let zst = {
            let mut s = p.clone().into_os_string();
            s.push(".zst");
            PathBuf::from(s)
        };
        if zst.exists() {
            return zst;
        }
        // 命名约定回退: sessions 目录下最新匹配该 thread_id 的文件
        // （文件名解析匹配——含 rollout-<ts>-<tid>_<ro>.jsonl 双 id 形态）。
        if let Ok(entries) = std::fs::read_dir(self.root.join(SESSIONS_SUBDIR)) {
            let mut candidates: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| {
                            let plain = n.strip_suffix(".zst").unwrap_or(n);
                            RolloutFileName::parse(plain)
                        })
                        .is_some_and(|f| f.thread_id == thread_id)
                })
                .collect();
            candidates.sort();
            if let Some(last) = candidates.pop() {
                return last;
            }
        }
        p
    }

    /// .zst → 解压回 .jsonl（续写前提；对齐 codex materialize:
    /// 临时文件 + rename 防半途解压产物，成功后删除压缩文件——每线程目录内仅一份 rollout）。
    fn materialize_if_compressed(path: &PathBuf) -> Result<PathBuf, String> {
        if path.extension().and_then(|e| e.to_str()) != Some("zst") {
            return Ok(path.clone());
        }
        // rollout-x.jsonl.zst → rollout-x.jsonl（剥除最后一段扩展名）。
        let plain = path.with_extension("");
        if plain.exists() {
            // plain 已在（上次成功 materialize）: 压缩副本作废。
            let _ = std::fs::remove_file(path);
            return Ok(plain);
        }
        let tmp = {
            let mut s = plain.as_os_str().to_os_string();
            s.push(".decompress.tmp");
            PathBuf::from(s)
        };
        if zstd_decompress_file(path, &tmp).is_ok() && std::fs::rename(&tmp, &plain).is_ok() {
            let _ = std::fs::remove_file(path);
            Ok(plain)
        } else {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("解压或重命名 rollout 文件失败: {path:?}"))
        }
    }

    fn read_row(&self, thread_id: &str) -> Result<Option<StoredThread>, String> {
        let conn = self.open_index()?;
        let row = conn
            .query_row(
                "SELECT thread_id, session_id, title, originator, forked_from, parent_thread,
                        rollout_id, rollout_path, created_at_ms, updated_at_ms, archived, item_count
                 FROM threads WHERE thread_id = ?1",
                [thread_id],
                |r| {
                    Ok(StoredThread {
                        thread_id: r.get(0)?,
                        session_id: r.get(1)?,
                        title: r.get(2)?,
                        originator: r.get(3)?,
                        forked_from: r.get(4)?,
                        parent_thread: r.get(5)?,
                        rollout_id: r.get(6)?,
                        rollout_path: r.get(7)?,
                        created_at_ms: r.get(8)?,
                        updated_at_ms: r.get(9)?,
                        archived: r.get::<_, i64>(10)? != 0,
                        item_count: r.get(11)?,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("查询线程失败: {e}"))?;
        Ok(row)
    }

    fn upsert_thread_row(
        &self,
        params: &CreateThreadParams,
        rollout_path: &str,
    ) -> Result<(), String> {
        let conn = self.open_index()?;
        let now = now_ms();
        conn.execute(
            "INSERT OR REPLACE INTO threads
             (thread_id, session_id, title, originator, forked_from, parent_thread,
              rollout_id, rollout_path, created_at_ms, updated_at_ms, archived, item_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, 0, 0)",
            rusqlite::params![
                params.thread_id,
                params.session_id,
                params.title,
                params.originator,
                params.forked_from,
                params.parent_thread,
                params
                    .rollout_id
                    .clone()
                    .unwrap_or_else(|| params.thread_id.clone()),
                rollout_path,
                now,
            ],
        )
        .map_err(|e| format!("写入线程索引失败: {e}"))?;
        Ok(())
    }

    fn touch_thread_row(&self, thread_id: &str, delta_items: i64) -> Result<(), String> {
        let conn = self.open_index()?;
        conn.execute(
            "UPDATE threads SET updated_at_ms = ?2, item_count = item_count + ?3 WHERE thread_id = ?1",
            rusqlite::params![thread_id, now_ms(), delta_items],
        )
        .map(|_| ())
        .map_err(|e| format!("更新线程索引失败: {e}"))
    }

    /// lineage 解析（对应 codex RolloutLineage::resolve）: 自身段起步，沿每段
    /// SessionMeta.history_base 回溯祖先 rollout，产出最老在前段列表。
    /// 环与超深防护（fork 链异常兜底）; 读取为透明解压（.zst 无需落盘物化）。
    fn resolve_rollout_lineage(&self, row: &StoredThread) -> Result<RolloutLineage, String> {
        const MAX_LINEAGE_SEGMENTS: usize = 64;
        let own_rollout_id = Self::effective_rollout_id(row);
        let own_path = self.resolve_rollout_path(&row.rollout_path, &row.thread_id);
        // 自身 meta: 空文件（create 与首条 meta 写入之间的冷恢复竞态窗口）退化为
        // 行数据合成; 其余读取失败（文件缺失/首行损坏）为硬错误。
        let own_meta = match read_session_meta_line(&own_path) {
            Ok(meta) => meta,
            Err(e) => {
                let empty = std::fs::metadata(&own_path)
                    .map(|m| m.len() == 0)
                    .unwrap_or(false);
                if empty {
                    SessionMeta {
                        version: 1,
                        thread_id: row.thread_id.clone(),
                        session_id: row.session_id.clone(),
                        originator: row.originator.clone(),
                        forked_from: row.forked_from.clone(),
                        parent_thread: row.parent_thread.clone(),
                        rollout_id: Some(own_rollout_id.clone()),
                        history_base: None,
                        created_at_ms: row.created_at_ms,
                    }
                } else {
                    return Err(format!(
                        "读取 rollout meta 失败（{}）: {e}",
                        own_path.display()
                    ));
                }
            }
        };
        // newest→oldest 回溯链: 末段 meta.history_base 指向更早 rollout。
        let mut chain: Vec<(ThreadId, PathBuf, SessionMeta)> =
            vec![(own_rollout_id, own_path, own_meta)];
        while let Some(base) = chain.last().and_then(|(_, _, m)| m.history_base.clone()) {
            if chain.len() >= MAX_LINEAGE_SEGMENTS {
                return Err(format!(
                    "rollout lineage 段数超限（>{MAX_LINEAGE_SEGMENTS}）"
                ));
            }
            if chain.iter().any(|(rid, _, _)| *rid == base.rollout_id) {
                return Err(format!("rollout lineage 出现环: {}", base.rollout_id));
            }
            let path = find_rollout_path_by_rollout_id(&self.root, &base.rollout_id)
                .ok_or_else(|| format!("lineage 祖先 rollout 缺失: {}", base.rollout_id))?;
            let meta = read_session_meta_line(&path)
                .map_err(|e| format!("读取祖先 rollout meta 失败（{}）: {e}", path.display()))?;
            chain.push((base.rollout_id, path, meta));
        }
        // 反转 oldest→newest; 段终点 = 更新段的 base 指针（primary 段无界读到文件尾）。
        // 不变量: 段 k 的贡献范围 = [自身 meta ordinal, 下一段 base 终点)，
        // meta 行排除后即该段全部条目——ordinal 跨段全局连续。
        chain.reverse();
        let n = chain.len();
        let mut segments = Vec::with_capacity(n);
        for idx in 0..n {
            let (rollout_id, rollout_path, meta) = chain[idx].clone();
            // codex 语义: 根段 start=1; fork 段 start = 自身 base 终点 + 1
            // （继承前缀后本段条目的续号起点; meta 行在 [start-1] 处按类型排除）。
            let start_ordinal = meta
                .history_base
                .as_ref()
                .map(|b| b.end_ordinal_exclusive.saturating_add(1))
                .unwrap_or(1);
            let end = if idx + 1 == n {
                None
            } else {
                chain[idx + 1].2.history_base.clone()
            };
            segments.push(RolloutLineageSegment {
                rollout_id,
                rollout_path,
                start_ordinal,
                end,
            });
        }
        Ok(RolloutLineage { segments })
    }

    /// lineage 拼接读取（保留段归属与 ordinal——prepare_fork 切边界用）。
    /// 段消费范围 = [start_ordinal, end_ordinal_exclusive)（codex SQL 范围查询的
    /// 内存等价）; 祖先段 meta 不进历史，primary 段全量含自身 meta。
    fn assemble_lineage_entries(
        &self,
        lineage: &RolloutLineage,
    ) -> Result<Vec<LineageEntry>, String> {
        let n = lineage.segments.len();
        let mut out = Vec::new();
        for (idx, seg) in lineage.segments.iter().enumerate() {
            let is_primary = idx + 1 == n;
            let lines = RolloutLineReader::read_all(&seg.rollout_path)
                .map_err(|e| format!("读 rollout 失败（{}）: {e}", seg.rollout_path.display()))?;
            let bound = seg.end.as_ref().map(|b| b.end_ordinal_exclusive);
            for (i, line) in lines.into_iter().enumerate() {
                let ordinal = line.ordinal.unwrap_or(i as u64 + 1);
                // primary 段无下界（含 meta 行）; 祖先段按 [start, end) 过滤。
                if !is_primary {
                    if ordinal < seg.start_ordinal {
                        continue;
                    }
                    if let Some(end) = bound {
                        if ordinal >= end {
                            break;
                        }
                    }
                    if matches!(line.item, RolloutItem::SessionMeta(_)) {
                        continue;
                    }
                }
                out.push(LineageEntry {
                    item: line.item,
                    rollout_id: seg.rollout_id.clone(),
                    ordinal,
                });
            }
        }
        Ok(out)
    }

    fn assemble_lineage_items(&self, lineage: &RolloutLineage) -> Result<Vec<RolloutItem>, String> {
        Ok(self
            .assemble_lineage_entries(lineage)?
            .into_iter()
            .map(|e| e.item)
            .collect())
    }

    /// 扫描全部 rollout 首行 meta，定位 history_base 指向目标 rollout 的其他线程
    /// （reference-backed 删除保护; 同线程的 revert 段引用不算——随线程级联删除）。
    fn find_rollout_referrer(
        &self,
        rollout_id: &str,
        exclude_thread: &str,
    ) -> Result<Option<ThreadId>, String> {
        for dir in [
            self.root.join(SESSIONS_SUBDIR),
            self.root.join(ARCHIVED_SESSIONS_SUBDIR),
        ] {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = read_session_meta_line(&path) else {
                    continue;
                };
                if meta.thread_id == exclude_thread {
                    continue;
                }
                if meta
                    .history_base
                    .as_ref()
                    .is_some_and(|b| b.rollout_id == rollout_id)
                {
                    return Ok(Some(meta.thread_id));
                }
            }
        }
        Ok(None)
    }

    /// 按文件名约定收集线程名下全部 rollout 段（thread:rollout 1:N; 含归档目录与压缩形态）。
    fn rollout_paths_for_thread(&self, thread_id: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for dir in [
            self.root.join(SESSIONS_SUBDIR),
            self.root.join(ARCHIVED_SESSIONS_SUBDIR),
        ] {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let matches = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| {
                        let plain = n.strip_suffix(COMPRESSED_SUFFIX).unwrap_or(n);
                        RolloutFileName::parse(plain)
                    })
                    .is_some_and(|f| f.thread_id == thread_id);
                if matches {
                    out.push(path);
                }
            }
        }
        out
    }
}

use rusqlite::OptionalExtension;

fn zstd_decompress_file(src: &PathBuf, dst: &PathBuf) -> Result<(), String> {
    let input = std::fs::File::open(src).map_err(|e| format!("打开 {src:?}: {e}"))?;
    let decoder = zstd::stream::read::Decoder::new(input).map_err(|e| e.to_string())?;
    let mut reader = std::io::BufReader::new(decoder);
    let mut writer =
        std::io::BufWriter::new(std::fs::File::create(dst).map_err(|e| e.to_string())?);
    std::io::copy(&mut reader, &mut writer).map_err(|e| e.to_string())?;
    Ok(())
}

#[async_trait]
impl ThreadStore for LocalThreadStore {
    async fn create_thread(&self, params: CreateThreadParams) -> Result<(), String> {
        // 幂等（P0-1）: 线程已存在（索引残留/冷恢复重复建档）时复用既有 rollout 路径，
        // 不再生成新时间戳文件孤儿化旧历史；既有行保持 created_at/lineage 原值。
        let existing = self.read_row(&params.thread_id)?;
        let rollout_id = params
            .rollout_id
            .clone()
            .unwrap_or_else(|| params.thread_id.clone());
        let path = match &existing {
            Some(row) => Self::materialize_if_compressed(
                &self.resolve_rollout_path(&row.rollout_path, &params.thread_id),
            )?,
            None => self.rollout_path_for(&params.thread_id, &rollout_id),
        };
        // SessionMeta 仅新档案写入（恢复文件已有 meta，重复写会污染历史并多算 ordinal）。
        let needs_meta = !path.exists();
        // reference-backed fork 段: ordinal 以 history_base.end_ordinal_exclusive 续号
        // （codex RolloutOrdinalState::for_new_rollout——meta 行占位边界 ordinal，
        // 后续条目全局连续，lineage 读取按序拼接）。
        let seed = params
            .history_base
            .as_ref()
            .map(|base| base.end_ordinal_exclusive)
            .filter(|_| needs_meta);
        let recorder = RolloutRecorder::create_seeded(path.clone(), seed)
            .map_err(|e| format!("创建 rollout 文件失败: {e}"))?;
        if needs_meta {
            let mut first_items = vec![RolloutItem::SessionMeta(SessionMeta {
                version: 1,
                thread_id: params.thread_id.clone(),
                session_id: params.session_id.clone(),
                originator: params.originator.clone(),
                forked_from: params.forked_from.clone(),
                parent_thread: params.parent_thread.clone(),
                rollout_id: Some(rollout_id),
                history_base: params.history_base.clone(),
                created_at_ms: now_ms(),
            })];
            // 中断标记紧随 meta（fork 源回合未完成的分叉锚点）。
            if let Some(marker) = params.interrupted_turn.clone() {
                first_items.push(RolloutItem::TurnInterrupted(marker));
            }
            recorder
                .add_items(first_items)
                .await
                .map_err(|e| format!("写入 SessionMeta 失败: {e}"))?;
        }
        // meta 立即落盘: lineage 解析 / 引用扫描按文件首行读取，不能容忍写缓冲延迟。
        recorder
            .flush()
            .await
            .map_err(|e| format!("rollout flush 失败: {e}"))?;
        self.live
            .lock()
            .map_err(|e| e.to_string())?
            .insert(params.thread_id.clone(), recorder);
        if existing.is_some() {
            // 既有行只 touch: 不覆盖 rollout_path/created_at/item_count（REPLACE 会孤儿化旧文件）。
            self.touch_thread_row(&params.thread_id, 0)?;
        } else {
            self.upsert_thread_row(&params, &path.to_string_lossy())?;
        }
        Ok(())
    }

    async fn resume_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        if self
            .live
            .lock()
            .map_err(|e| e.to_string())?
            .contains_key(thread_id)
        {
            return Ok(()); // 已是活跃记录器
        }
        let row = self.read_row(thread_id)?;
        let path = match row {
            Some(r) => self.resolve_rollout_path(&r.rollout_path, thread_id),
            None => return Err(format!("线程不存在: {thread_id}")),
        };
        let plain = Self::materialize_if_compressed(&path)?;
        let recorder =
            RolloutRecorder::create(plain).map_err(|e| format!("恢复 rollout 失败: {e}"))?;
        self.live
            .lock()
            .map_err(|e| e.to_string())?
            .insert(thread_id.clone(), recorder);
        Ok(())
    }

    async fn append_items(&self, params: AppendThreadItemsParams) -> Result<(), String> {
        let recorder = {
            let live = self.live.lock().map_err(|e| e.to_string())?;
            live.get(&params.thread_id).cloned()
        };
        let Some(recorder) = recorder else {
            // 非活跃线程（迁移导入等）: 直接以追加模式落行（无 writer 任务开销）。
            let row = self.read_row(&params.thread_id)?;
            let path = match row {
                Some(r) => Self::materialize_if_compressed(
                    &self.resolve_rollout_path(&r.rollout_path, &params.thread_id),
                )?,
                None => return Err(format!("追加目标线程不存在: {}", params.thread_id)),
            };
            let path_for_blocking = path.clone();
            let items_for_blocking = params.items.clone();
            tokio::task::spawn_blocking(move || {
                append_items_sync(&path_for_blocking, &items_for_blocking)
            })
            .await
            .map_err(|e| format!("追加任务 join 失败: {e}"))??;
            self.touch_thread_row(&params.thread_id, params.items.len() as i64)?;
            return Ok(());
        };
        recorder
            .add_items(params.items.clone())
            .await
            .map_err(|e| e.to_string())?;
        self.touch_thread_row(&params.thread_id, params.items.len() as i64)?;
        Ok(())
    }

    async fn flush_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        let recorder = self
            .live
            .lock()
            .map_err(|e| e.to_string())?
            .get(thread_id)
            .cloned();
        if let Some(recorder) = recorder {
            recorder.flush().await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    async fn shutdown_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        let recorder = self
            .live
            .lock()
            .map_err(|e| e.to_string())?
            .remove(thread_id);
        if let Some(recorder) = recorder {
            recorder
                .shutdown()
                .await
                .map_err(|e| format!("rollout 收口失败: {e}"))?;
        }
        Ok(())
    }

    async fn load_history(
        &self,
        params: LoadThreadHistoryParams,
    ) -> Result<StoredThreadHistory, String> {
        let row = self
            .read_row(&params.thread_id)?
            .ok_or_else(|| format!("线程不存在: {}", params.thread_id))?;
        if row.archived && !params.include_archived {
            return Err(format!("线程已归档: {}", params.thread_id));
        }
        // 活跃记录器先 flush，保证读到最新（guard 不跨 await——先 clone 再 flush）。
        {
            let recorder = self
                .live
                .lock()
                .map_err(|e| e.to_string())?
                .get(&params.thread_id)
                .cloned();
            if let Some(recorder) = recorder {
                recorder.flush().await.map_err(|e| e.to_string())?;
            }
        }
        // lineage 拼接: 自身段 + 沿 history_base 指针的祖先段（codex 语义——
        // reference-backed fork 的子线程历史 = 源 rollout 有界前缀 + 自身追加段）。
        let lineage = self.resolve_rollout_lineage(&row)?;
        let items = self.assemble_lineage_items(&lineage)?;
        Ok(StoredThreadHistory {
            thread_id: params.thread_id,
            items,
        })
    }

    async fn read_thread(&self, thread_id: &ThreadId) -> Result<Option<StoredThread>, String> {
        self.read_row(thread_id)
    }

    async fn list_threads(&self, params: ListThreadsParams) -> Result<Vec<StoredThread>, String> {
        let conn = self.open_index()?;
        let archived_flag = if params.include_archived { 1 } else { 0 };
        let (sql, binds): (String, Vec<String>) = match &params.session_id {
            Some(sid) => (
                "SELECT thread_id, session_id, title, originator, forked_from, parent_thread,
                        rollout_id, rollout_path, created_at_ms, updated_at_ms, archived, item_count
                 FROM threads WHERE archived <= ?1 AND session_id = ?2
                 ORDER BY updated_at_ms DESC"
                    .into(),
                vec![archived_flag.to_string(), sid.clone()],
            ),
            None => (
                "SELECT thread_id, session_id, title, originator, forked_from, parent_thread,
                        rollout_id, rollout_path, created_at_ms, updated_at_ms, archived, item_count
                 FROM threads WHERE archived <= ?1
                 ORDER BY updated_at_ms DESC"
                    .into(),
                vec![archived_flag.to_string()],
            ),
        };
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(binds), |r| {
                Ok(StoredThread {
                    thread_id: r.get(0)?,
                    session_id: r.get(1)?,
                    title: r.get(2)?,
                    originator: r.get(3)?,
                    forked_from: r.get(4)?,
                    parent_thread: r.get(5)?,
                    rollout_id: r.get(6)?,
                    rollout_path: r.get(7)?,
                    created_at_ms: r.get(8)?,
                    updated_at_ms: r.get(9)?,
                    archived: r.get::<_, i64>(10)? != 0,
                    item_count: r.get(11)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            out.push(row);
        }
        Ok(out)
    }

    async fn update_thread_metadata(
        &self,
        thread_id: &ThreadId,
        title: Option<String>,
    ) -> Result<(), String> {
        let conn = self.open_index()?;
        if let Some(title) = title {
            conn.execute(
                "UPDATE threads SET title = ?2, updated_at_ms = ?3 WHERE thread_id = ?1",
                rusqlite::params![thread_id, title, now_ms()],
            )
            .map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "UPDATE threads SET updated_at_ms = ?2 WHERE thread_id = ?1",
                rusqlite::params![thread_id, now_ms()],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    async fn archive_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        self.shutdown_thread(thread_id).await?;
        let row = self.read_row(thread_id)?;
        if let Some(r) = row {
            let path = self.resolve_rollout_path(&r.rollout_path, thread_id);
            if path.exists() {
                super::rollout::archive_rollout(&path, &self.root).map_err(|e| e.to_string())?;
            }
        }
        let conn = self.open_index()?;
        conn.execute(
            "UPDATE threads SET archived = 1 WHERE thread_id = ?1",
            [thread_id.as_str()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn unarchive_thread(&self, thread_id: &ThreadId) -> Result<StoredThread, String> {
        let conn = self.open_index()?;
        conn.execute(
            "UPDATE threads SET archived = 0 WHERE thread_id = ?1",
            [thread_id.as_str()],
        )
        .map_err(|e| e.to_string())?;
        self.read_row(thread_id)?
            .ok_or_else(|| format!("线程不存在: {thread_id}"))
    }

    async fn delete_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        self.shutdown_thread(thread_id).await.ok();
        let row = self.read_row(thread_id)?;
        if let Some(r) = row {
            // reference-backed 删除保护: 其他线程 history_base 指向本 rollout 时拒绝
            // （删除引用目标会让引用方 lineage 解析失败）。
            let rollout_id = Self::effective_rollout_id(&r);
            if let Some(referrer) = self.find_rollout_referrer(&rollout_id, thread_id)? {
                return Err(format!(
                    "rollout 被线程 {referrer} 的 fork 血缘引用，须先删除引用方"
                ));
            }
            // thread:rollout 1:N: 级联删除线程名下全部 rollout 段（含压缩副本）。
            let mut paths = self.rollout_paths_for_thread(thread_id);
            let resolved = self.resolve_rollout_path(&r.rollout_path, thread_id);
            if !paths.contains(&resolved) {
                paths.push(resolved);
            }
            for path in paths {
                let zst = {
                    let mut s = path.clone().into_os_string();
                    s.push(COMPRESSED_SUFFIX);
                    PathBuf::from(s)
                };
                crate::fs_discard::remove_file_logged(&path, "线程级联删除 rollout 段");
                crate::fs_discard::remove_file_logged(&zst, "线程级联删除 rollout 压缩副本");
            }
        }
        let conn = self.open_index()?;
        conn.execute(
            "DELETE FROM threads WHERE thread_id = ?1",
            [thread_id.as_str()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn fork_thread(
        &self,
        source: &ThreadId,
        new_params: CreateThreadParams,
    ) -> Result<StoredThreadHistory, String> {
        // Interrupted 语义: 源线程当前持久化历史原样拷贝（compacted/replacement 同步复制）。
        let src_history = self
            .load_history(LoadThreadHistoryParams {
                thread_id: source.clone(),
                include_archived: true,
            })
            .await?;
        let copied: Vec<RolloutItem> = src_history
            .items
            .into_iter()
            .filter(|i| !matches!(i, RolloutItem::SessionMeta(_)))
            .collect();
        let new_thread_id = new_params.thread_id.clone();
        self.create_thread(new_params).await?;
        self.append_items(AppendThreadItemsParams {
            thread_id: new_thread_id.clone(),
            items: copied.clone(),
        })
        .await?;
        Ok(StoredThreadHistory {
            thread_id: new_thread_id,
            items: copied,
        })
    }

    /// reference-backed fork 准备（对应 codex prepare_fork）: 冻结源历史到边界，
    /// 产出 history_base 指针 + 模型上下文 + interrupted 标记。子 rollout 不复制
    /// 条目——create_thread 时以 history_base 续号建档，读取沿 lineage 拼接。
    async fn prepare_fork(&self, params: PrepareForkParams) -> Result<PreparedFork, String> {
        let row = self
            .read_row(&params.thread_id)?
            .ok_or_else(|| format!("线程不存在: {}", params.thread_id))?;
        // 活跃记录器先 flush（快照完整; guard 不跨 await——先 clone 再 flush）。
        {
            let recorder = self
                .live
                .lock()
                .map_err(|e| e.to_string())?
                .get(&params.thread_id)
                .cloned();
            if let Some(recorder) = recorder {
                recorder.flush().await.map_err(|e| e.to_string())?;
            }
        }
        let lineage = self.resolve_rollout_lineage(&row)?;
        let entries = self.assemble_lineage_entries(&lineage)?;
        // 边界切点 = 保留前缀长度（条目顺序 = lineage 全局顺序）。
        let cut = match &params.boundary {
            ForkBoundary::Latest => entries.len(),
            ForkBoundary::ThroughTurn(turn_id) => {
                // codex 守卫: 进行中回合（无完成/中止归档）拒绝 ThroughTurn 分叉
                // （半截回合含进 fork 前缀 = 子线程历史悬空；须收束后分叉或改用
                // BeforeTurn/Latest）。
                if turn_is_in_progress(&entries, turn_id) {
                    return Err(format!(
                        "回合 '{turn_id}' 进行中，不可包含该回合分叉（须收束后重试或改用 BeforeTurn/Latest 边界）"
                    ));
                }
                entries
                    .iter()
                    .rposition(|e| item_turn_id(&e.item) == Some(turn_id.as_str()))
                    .map(|i| i + 1)
                    .ok_or_else(|| format!("回合不存在: {turn_id}"))?
            }
            ForkBoundary::BeforeTurn(turn_id) => entries
                .iter()
                .position(|e| item_turn_id(&e.item) == Some(turn_id.as_str()))
                .ok_or_else(|| format!("回合不存在: {turn_id}"))?,
        };
        let kept = &entries[..cut];
        // history_base: 保留前缀末条内容条目所在 rollout 的终点。primary 段自身
        // meta 不算内容（仅剩 meta = 空前缀 fork，无血缘指针——codex 拒绝在源
        // meta 之前截断的同语义落地）。
        let last_content = kept
            .iter()
            .rev()
            .find(|e| !matches!(e.item, RolloutItem::SessionMeta(_)));
        let history_base = last_content.map(|last| HistoryPosition {
            rollout_id: last.rollout_id.clone(),
            end_ordinal_exclusive: last.ordinal + 1,
            // yeli 截断以 ordinal 为准; byte offset 仅占位（读取器不按字节定位）。
            end_byte_offset: 0,
        });
        // Latest 边界: 源末回合无完成/中止归档 → interrupted 标记（回合中途分叉）。
        let interrupted_turn = if params.boundary == ForkBoundary::Latest {
            last_incomplete_turn(&entries).map(|turn_id| TurnInterruptedEvent {
                turn_id: Some(turn_id),
                created_at_ms: now_ms(),
            })
        } else {
            None
        };
        Ok(PreparedFork {
            source_thread_id: params.thread_id.clone(),
            history_base,
            // 模型上下文不含 SessionMeta——子线程 create 时写入自己的 meta
            // （codex model_context 同为纯条目序列）。
            model_context: Arc::new(
                kept.iter()
                    .map(|e| e.item.clone())
                    .filter(|i| !matches!(i, RolloutItem::SessionMeta(_)))
                    .collect(),
            ),
            interrupted_turn,
        })
    }
}

fn append_items_sync(path: &PathBuf, items: &[RolloutItem]) -> Result<(), String> {
    use std::fs::OpenOptions;
    use std::io::Write;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("打开 rollout 追加失败: {e}"))?;
    for item in items {
        let line = super::history::RolloutLine {
            timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            ordinal: None,
            item: item.clone(),
        };
        if let Ok(json) = serde_json::to_string(&line) {
            writeln!(file, "{json}").map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::history::{CompactedItem, ResponseItem, ResponseItemEnvelope};

    fn store() -> LocalThreadStore {
        let dir = std::env::temp_dir().join(format!("yeli_store_test_{}", uuid::Uuid::new_v4()));
        LocalThreadStore::new(dir).unwrap()
    }

    fn create_params(thread_id: &str) -> CreateThreadParams {
        CreateThreadParams {
            thread_id: thread_id.into(),
            session_id: "default".into(),
            originator: "main".into(),
            forked_from: None,
            parent_thread: None,
            title: "测试线程".into(),
            rollout_id: None,
            history_base: None,
            interrupted_turn: None,
        }
    }

    fn msg(role: &str, content: &str, turn_id: &str) -> RolloutItem {
        RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::message(role, content),
            turn_id: Some(turn_id.into()),
        })
    }

    #[tokio::test]
    async fn create_append_load_shutdown_roundtrip() {
        let store = store();
        store.create_thread(create_params("th-a")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-a".into(),
                items: vec![
                    RolloutItem::ResponseItem(ResponseItemEnvelope {
                        item: ResponseItem::message("user", "在吗"),
                        turn_id: Some("t1".into()),
                    }),
                    RolloutItem::ResponseItem(ResponseItemEnvelope {
                        item: ResponseItem::message("assistant", "在的"),
                        turn_id: Some("t1".into()),
                    }),
                ],
            })
            .await
            .unwrap();
        let history = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-a".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        // 1 SessionMeta + 2 items
        assert_eq!(history.items.len(), 3);
        store.shutdown_thread(&"th-a".to_string()).await.unwrap();
        // shutdown 后仍可加载（透明解压）
        let history2 = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-a".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        assert_eq!(history2.items.len(), 3);
        // resume 后可继续追加
        store.resume_thread(&"th-a".to_string()).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-a".into(),
                items: vec![RolloutItem::Compacted(CompactedItem {
                    message: "摘要".into(),
                    replacement_history: None,
                    window_number: Some(1),
                    created_at_ms: 0,
                })],
            })
            .await
            .unwrap();
        let history3 = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-a".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        assert_eq!(history3.items.len(), 4);
    }

    #[tokio::test]
    async fn fork_copies_history_with_lineage() {
        let store = store();
        store.create_thread(create_params("th-src")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-src".into(),
                items: vec![RolloutItem::ResponseItem(ResponseItemEnvelope {
                    item: ResponseItem::message("user", "历史消息"),
                    turn_id: None,
                })],
            })
            .await
            .unwrap();
        let forked = store
            .fork_thread(
                &"th-src".to_string(),
                CreateThreadParams {
                    thread_id: "th-fork".into(),
                    session_id: "default".into(),
                    originator: "fork".into(),
                    forked_from: Some("th-src".into()),
                    parent_thread: None,
                    title: "分支".into(),
                    rollout_id: None,
                    history_base: None,
                    interrupted_turn: None,
                },
            )
            .await
            .unwrap();
        // fork 后历史不含源 SessionMeta，但有自己 create 时写的新 meta（在 store 里）
        assert_eq!(forked.items.len(), 1);
        let row = store
            .read_thread(&"th-fork".to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.forked_from.as_deref(), Some("th-src"));
    }

    #[tokio::test]
    async fn list_and_archive() {
        let store = store();
        store.create_thread(create_params("th-1")).await.unwrap();
        store.create_thread(create_params("th-2")).await.unwrap();
        let listed = store
            .list_threads(ListThreadsParams {
                include_archived: false,
                session_id: None,
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        store.archive_thread(&"th-1".to_string()).await.unwrap();
        let listed = store
            .list_threads(ListThreadsParams {
                include_archived: false,
                session_id: None,
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        let stored = store.unarchive_thread(&"th-1".to_string()).await.unwrap();
        assert!(!stored.archived);
    }

    /// P0-1: 冷恢复重复建档必须复用既有 rollout（不孤儿化、不重复 SessionMeta）。
    #[tokio::test]
    async fn create_thread_idempotent_reuses_existing_rollout() {
        let store = store();
        store.create_thread(create_params("th-idem")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-idem".into(),
                items: vec![RolloutItem::ResponseItem(ResponseItemEnvelope {
                    item: ResponseItem::message("user", "冷恢复前的历史"),
                    turn_id: Some("t1".into()),
                })],
            })
            .await
            .unwrap();
        store.shutdown_thread(&"th-idem".to_string()).await.unwrap();
        // 重复建档（调用方误判为新建线程）。
        store.create_thread(create_params("th-idem")).await.unwrap();
        let history = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-idem".into(),
                include_archived: true,
            })
            .await
            .unwrap();
        assert_eq!(history.items.len(), 2, "1 meta + 1 item，无重复 meta");
        // sessions 目录只允许存在一份该线程的 rollout 文件。
        let sessions = store.root.join(SESSIONS_SUBDIR);
        let matches: Vec<_> = std::fs::read_dir(&sessions)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("-th-idem."))
            .collect();
        assert_eq!(matches.len(), 1, "不应孤儿化旧 rollout: {matches:?}");
        let row = store
            .read_thread(&"th-idem".to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.item_count, 1);
    }

    /// Item 2/3: reference-backed fork——子线程不复制条目，history_base 指针 +
    /// lineage 拼接读取; 源线程后续追加不影响子线程视图（有界前缀语义）。
    #[tokio::test]
    async fn reference_backed_fork_lineage_assembly() {
        let store = store();
        store.create_thread(create_params("th-src")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-src".into(),
                items: vec![
                    msg("user", "第一问", "t1"),
                    msg("assistant", "第一答", "t1"),
                    msg("user", "第二问", "t2"),
                    msg("assistant", "第二答", "t2"),
                ],
            })
            .await
            .unwrap();
        let prepared = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-src".into(),
                boundary: ForkBoundary::Latest,
            })
            .await
            .unwrap();
        // 指针指向源 rollout，终点 = 末条 ordinal + 1（meta=1, 条目 2..5 → 6）。
        let base = prepared.history_base.clone().unwrap();
        assert_eq!(base.rollout_id, "th-src");
        assert_eq!(base.end_ordinal_exclusive, 6);
        // 模型上下文 = 保留前缀（不含源 meta）。
        assert_eq!(prepared.model_context.len(), 4);
        // 无 turn_complete 归档 → interrupted 标记指向末回合。
        assert_eq!(
            prepared
                .interrupted_turn
                .as_ref()
                .unwrap()
                .turn_id
                .as_deref(),
            Some("t2")
        );

        // 建子线程: 独立 rollout_id + history_base + interrupted 标记。
        store
            .create_thread(CreateThreadParams {
                thread_id: "th-child".into(),
                session_id: "default".into(),
                originator: "fork".into(),
                forked_from: Some("th-src".into()),
                parent_thread: None,
                title: "引用分叉".into(),
                rollout_id: Some("ro-child".into()),
                history_base: prepared.history_base.clone(),
                interrupted_turn: prepared.interrupted_turn.clone(),
            })
            .await
            .unwrap();
        // 子线程视图 = 源前缀（无源 meta）+ 子 meta + interrupted 标记。
        let h = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-child".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        assert_eq!(h.items.len(), 6, "4 源条目 + 子 meta + interrupted");
        assert!(matches!(&h.items[4], RolloutItem::SessionMeta(m) if m.history_base.is_some()));
        assert!(matches!(&h.items[5], RolloutItem::TurnInterrupted(_)));

        // 子线程追加自己的条目（ordinal 自 history_base 续号）。
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-child".into(),
                items: vec![msg("user", "子线程新消息", "c1")],
            })
            .await
            .unwrap();
        // 源线程继续追加——不进子线程视图（有界前缀）。
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-src".into(),
                items: vec![msg("user", "源线程后续", "t3")],
            })
            .await
            .unwrap();
        let h2 = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-child".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        assert_eq!(h2.items.len(), 7, "子视图不受源线程追加影响");
        // 源线程自身视图不受影响。
        let hs = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-src".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        assert_eq!(hs.items.len(), 6, "源 meta + 5 条目");
    }

    /// Item 3: fork 边界切分——ThroughTurn 含该回合，BeforeTurn 不含该回合，
    /// 空前缀 fork 无血缘指针; 完成事件归档抑制 interrupted 标记。
    #[tokio::test]
    async fn fork_boundary_through_and_before_turn() {
        let store = store();
        store.create_thread(create_params("th-b")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-b".into(),
                items: vec![
                    msg("user", "问1", "t1"),
                    msg("assistant", "答1", "t1"),
                    RolloutItem::Event(crate::runtime::history::ArchivedEvent {
                        kind: "turn_complete".into(),
                        turn_id: Some("t1".into()),
                        summary: None,
                        created_at_ms: 0,
                    }),
                    msg("user", "问2", "t2"),
                    msg("assistant", "答2", "t2"),
                ],
            })
            .await
            .unwrap();
        // ThroughTurn(t1): 含 t1 条目 + 完成事件（ordinal 2,3,4 → end=5）。
        let through = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-b".into(),
                boundary: ForkBoundary::ThroughTurn("t1".into()),
            })
            .await
            .unwrap();
        assert_eq!(through.model_context.len(), 3);
        assert_eq!(
            through.history_base.as_ref().unwrap().end_ordinal_exclusive,
            5
        );
        assert!(through.interrupted_turn.is_none(), "非 Latest 边界无标记");

        // BeforeTurn(t2): 不含 t2 任何条目 → 截至完成事件（end=5）。
        let before_t2 = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-b".into(),
                boundary: ForkBoundary::BeforeTurn("t2".into()),
            })
            .await
            .unwrap();
        assert_eq!(before_t2.model_context.len(), 3);

        // BeforeTurn(t1): 空前缀 → 无血缘指针（空历史 fork）。
        let empty = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-b".into(),
                boundary: ForkBoundary::BeforeTurn("t1".into()),
            })
            .await
            .unwrap();
        assert!(empty.history_base.is_none());
        assert_eq!(empty.model_context.len(), 0);

        // Latest + 末回合有完成归档 → 无 interrupted 标记。
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-b".into(),
                items: vec![RolloutItem::Event(crate::runtime::history::ArchivedEvent {
                    kind: "turn_complete".into(),
                    turn_id: Some("t2".into()),
                    summary: None,
                    created_at_ms: 0,
                })],
            })
            .await
            .unwrap();
        let latest = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-b".into(),
                boundary: ForkBoundary::Latest,
            })
            .await
            .unwrap();
        assert!(latest.interrupted_turn.is_none(), "t2 已有完成归档");

        // 回合不存在 → 错误。
        let missing = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-b".into(),
                boundary: ForkBoundary::ThroughTurn("t404".into()),
            })
            .await;
        assert!(missing.is_err());
    }

    /// codex paginated_fork 守卫: 进行中回合（无完成/中止归档）拒绝 ThroughTurn
    /// 分叉——本测试里 t2 追加了完成归档前先验半截状态。
    #[tokio::test]
    async fn through_turn_rejects_in_progress_turn() {
        let store = store();
        store.create_thread(create_params("th-ip")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-ip".into(),
                items: vec![
                    msg("user", "问1", "t1"),
                    RolloutItem::Event(crate::runtime::history::ArchivedEvent {
                        kind: "turn_complete".into(),
                        turn_id: Some("t1".into()),
                        summary: None,
                        created_at_ms: 0,
                    }),
                    // t2 半截: user + 部分回复，无完成归档（进行中）。
                    msg("user", "问2", "t2"),
                    msg("assistant", "答到一半", "t2"),
                ],
            })
            .await
            .unwrap();
        let err = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-ip".into(),
                boundary: ForkBoundary::ThroughTurn("t2".into()),
            })
            .await
            .unwrap_err();
        assert!(err.contains("进行中"), "实际错误: {err}");
        // 已收束的 t1 仍可正常 ThroughTurn。
        assert!(store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-ip".into(),
                boundary: ForkBoundary::ThroughTurn("t1".into()),
            })
            .await
            .is_ok());
    }

    /// Item 2/3: 二级 fork 链——孙线程 lineage = 祖父前缀 + 父段 + 自身段。
    #[tokio::test]
    async fn chained_reference_fork_lineage() {
        let store = store();
        store.create_thread(create_params("th-gp")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-gp".into(),
                items: vec![msg("user", "祖父历史", "g1")],
            })
            .await
            .unwrap();
        // 父 = 祖父的引用分叉。
        let p = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-gp".into(),
                boundary: ForkBoundary::Latest,
            })
            .await
            .unwrap();
        store
            .create_thread(CreateThreadParams {
                thread_id: "th-p".into(),
                session_id: "default".into(),
                originator: "fork".into(),
                forked_from: Some("th-gp".into()),
                parent_thread: None,
                title: "父".into(),
                rollout_id: Some("ro-p".into()),
                history_base: p.history_base.clone(),
                interrupted_turn: None,
            })
            .await
            .unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-p".into(),
                items: vec![msg("user", "父追加", "p1")],
            })
            .await
            .unwrap();
        // 孙 = 父的引用分叉。
        let c = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-p".into(),
                boundary: ForkBoundary::Latest,
            })
            .await
            .unwrap();
        assert_eq!(c.model_context.len(), 2, "祖父前缀 + 父追加");
        store
            .create_thread(CreateThreadParams {
                thread_id: "th-c".into(),
                session_id: "default".into(),
                originator: "fork".into(),
                forked_from: Some("th-p".into()),
                parent_thread: None,
                title: "孙".into(),
                rollout_id: Some("ro-c".into()),
                history_base: c.history_base.clone(),
                interrupted_turn: None,
            })
            .await
            .unwrap();
        let h = store
            .load_history(LoadThreadHistoryParams {
                thread_id: "th-c".into(),
                include_archived: false,
            })
            .await
            .unwrap();
        // 孙视图 = 祖父条目 + 父条目 + 孙 meta = 3（无祖父/父 meta、无 interrupted）。
        assert_eq!(h.items.len(), 3);
        assert!(
            matches!(&h.items[0], RolloutItem::ResponseItem(e) if e.item.as_message().map(|(_, c)| c) == Some("祖父历史"))
        );
        assert!(
            matches!(&h.items[1], RolloutItem::ResponseItem(e) if e.item.as_message().map(|(_, c)| c) == Some("父追加"))
        );
        assert!(matches!(&h.items[2], RolloutItem::SessionMeta(_)));
    }

    /// reference-backed 删除保护: 子线程引用源 rollout 时拒绝删除源线程。
    #[tokio::test]
    async fn delete_thread_refuses_when_rollout_referenced() {
        let store = store();
        store.create_thread(create_params("th-rs")).await.unwrap();
        store
            .append_items(AppendThreadItemsParams {
                thread_id: "th-rs".into(),
                items: vec![msg("user", "历史", "t1")],
            })
            .await
            .unwrap();
        let prepared = store
            .prepare_fork(PrepareForkParams {
                thread_id: "th-rs".into(),
                boundary: ForkBoundary::Latest,
            })
            .await
            .unwrap();
        store
            .create_thread(CreateThreadParams {
                thread_id: "th-rc".into(),
                session_id: "default".into(),
                originator: "fork".into(),
                forked_from: Some("th-rs".into()),
                parent_thread: None,
                title: "引用方".into(),
                rollout_id: Some("ro-rc".into()),
                history_base: prepared.history_base.clone(),
                interrupted_turn: None,
            })
            .await
            .unwrap();
        let blocked = store.delete_thread(&"th-rs".to_string()).await;
        assert!(blocked.is_err(), "被引用的源线程不可删除");
        // 先删引用方 → 源线程可删。
        store.delete_thread(&"th-rc".to_string()).await.unwrap();
        store.delete_thread(&"th-rs".to_string()).await.unwrap();
    }
}
