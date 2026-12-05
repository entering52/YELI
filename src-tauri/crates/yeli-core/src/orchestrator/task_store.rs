//! L3 Agent 核心层 — 任务树 / 委托校验记录存储（阶段三 Commit 2）
//! 职责: 把 `task` / `task_event` / `delegation_verification` 三张表的读写从前端
//!       `@tauri-apps/plugin-sql` 收口到 rusqlite 层。契约以被迁走的 TS 实现为准：
//!       - 任务树：`src/core/task/tree.ts`（事件溯源 + 物化视图双轨）与 `task/types.ts` 的状态机；
//!       - 校验记录：`src/core/delegation/verification.ts`，以及 `orchestrator/delegation.ts`
//!         里的 `countChainRetries`（一次后端查询走完祖先链，替代前端循环多次 IPC）。
//! 规则: R2.5.1（单一 yeli.db）、R2.5.4（调用方在 spawn_blocking 里开短命连接，见
//!       [`crate::chat_history::with_frontend_db`]）、R2.2.1（生产代码无 unwrap/expect/panic）。
//!
//! 红线：
//!  1. **SQL 一律是静态常量**：不 `format!` 拼接——所有可变部分都走绑定参数。
//!  2. `create_task` / `transition_task` / `delete_task` 各自包进**一个** SQLite 事务（IMMEDIATE：
//!     先拿写锁再读，`nextTaskId` 的"读最大编号 → 写入"才不会被并发写入者插队）。
//!  3. 建表 DDL 是本模块 [`TASK_SCHEMA_SQL`] 的**唯一一份**（阶段三 Commit 3 起前端不再有任何 DDL 副本），
//!     旧库合并（`db_merge`）也直接用它建目标表；`scripts/schema-inventory.test.mjs` 守「每张表恰好一个建表点」。
//!     谁先建表谁定形状，所以两侧写成同一份。

use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

// ─────────────────────────────── 建表 ───────────────────────────────

/// 三张表 + 索引的幂等建表脚本（唯一一份；前端不再有副本，见模块头红线 3）。
pub(crate) const TASK_SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS task (
    id             TEXT    NOT NULL,
    session_id     TEXT    NOT NULL,
    parent_task_id TEXT,
    status         TEXT    NOT NULL DEFAULT 'open',
    summary        TEXT    NOT NULL DEFAULT '',
    owner          TEXT,
    created_at     INTEGER NOT NULL,
    last_event_at  INTEGER NOT NULL,
    ended_at       INTEGER,
    PRIMARY KEY (session_id, id)
);
CREATE TABLE IF NOT EXISTS task_event (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT    NOT NULL,
    task_id    TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    kind       TEXT    NOT NULL,
    summary    TEXT
);
CREATE INDEX IF NOT EXISTS idx_task_session ON task(session_id);
CREATE INDEX IF NOT EXISTS idx_task_parent ON task(session_id, parent_task_id);
CREATE INDEX IF NOT EXISTS idx_task_event_task ON task_event(session_id, task_id);
CREATE TABLE IF NOT EXISTS delegation_verification (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id            TEXT    NOT NULL,
    task_id               TEXT    NOT NULL,
    target_agent          TEXT    NOT NULL,
    risk_tier             INTEGER NOT NULL,
    declared_scope        TEXT,
    snapshot_ref          TEXT,
    started_at            INTEGER NOT NULL,
    completed_at          INTEGER,
    verification_result   TEXT,
    verification_details  TEXT,
    final_action          TEXT,
    retry_count           INTEGER DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_dv_session ON delegation_verification(session_id);
CREATE INDEX IF NOT EXISTS idx_dv_task ON delegation_verification(session_id, task_id);";

/// [`TASK_SCHEMA_SQL`] 按语句拆开（DDL 里没有分号字面量，按 `;` 切即可）：旧库合并要「一条 DDL 失败只告警、
/// 其余照建」，批量 `execute_batch` 会在首个失败处整段停下。
pub(crate) fn task_schema_statements() -> impl Iterator<Item = &'static str> {
    TASK_SCHEMA_SQL
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 幂等 ensure：表缺失建表。每个入口都先调一次（`IF NOT EXISTS`，库已有表时是空操作），
/// 取代前端 `initTaskTables` / `initVerificationTables`——不再依赖"前端先初始化"的时序。
pub fn ensure_task_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(TASK_SCHEMA_SQL)
        .map_err(|e| format!("task schema: {e}"))
}

// ─────────────────────────────── 状态机 ───────────────────────────────
// 逐条对齐 `src/core/task/types.ts`：VALID_TRANSITIONS / TERMINAL_STATES / EVENT_TO_STATUS / isValidTransition。

/// 任务状态。库里 `status` 列是自由文本（旧数据 / 手改库都可能出现未知值），所以行上保留 `String`，
/// 判定时才经 [`TaskStatus::parse`]——未知状态既不是终态，也不能转到任何地方（与 TS 的 `?.includes ?? false` 一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Open,
    InProgress,
    Blocked,
    Done,
    Abandoned,
    Retrying,
}

impl TaskStatus {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "open" => Self::Open,
            "in_progress" => Self::InProgress,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "abandoned" => Self::Abandoned,
            "retrying" => Self::Retrying,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Abandoned => "abandoned",
            Self::Retrying => "retrying",
        }
    }

    /// 终态（`TERMINAL_STATES`）：done / abandoned。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Abandoned)
    }

    /// `VALID_TRANSITIONS[self]` 是否含 `to`。
    pub fn can_reach(self, to: Self) -> bool {
        let targets: &[Self] = match self {
            Self::Open => &[Self::InProgress],
            Self::InProgress => &[
                Self::Open,
                Self::Blocked,
                Self::Done,
                Self::Abandoned,
                Self::Retrying,
            ],
            Self::Blocked => &[Self::Open, Self::Done, Self::Abandoned, Self::Retrying],
            Self::Done | Self::Abandoned => &[],
            Self::Retrying => &[Self::InProgress, Self::Done, Self::Abandoned],
        };
        targets.contains(&to)
    }
}

/// 任务事件类型（wire 即 `TaskEventKind` 的 snake_case 字面量；未知值在反序列化处被拒）。
/// 也派生 `Serialize`：`FrontendCmd` 整体可序列化（ACL 测试用它取变体名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskEventKind {
    Created,
    Started,
    Unstarted,
    Blocked,
    Unblocked,
    Done,
    Abandoned,
    Renamed,
    Retrying,
}

impl TaskEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Started => "started",
            Self::Unstarted => "unstarted",
            Self::Blocked => "blocked",
            Self::Unblocked => "unblocked",
            Self::Done => "done",
            Self::Abandoned => "abandoned",
            Self::Renamed => "renamed",
            Self::Retrying => "retrying",
        }
    }

    /// `EVENT_TO_STATUS`：`created` / `renamed` 不改状态（`None`）。
    pub fn target_status(self) -> Option<TaskStatus> {
        match self {
            Self::Started => Some(TaskStatus::InProgress),
            Self::Unstarted | Self::Unblocked => Some(TaskStatus::Open),
            Self::Blocked => Some(TaskStatus::Blocked),
            Self::Done => Some(TaskStatus::Done),
            Self::Abandoned => Some(TaskStatus::Abandoned),
            Self::Retrying => Some(TaskStatus::Retrying),
            Self::Created | Self::Renamed => None,
        }
    }
}

/// `isValidTransition(from, kind)`：`created` / `renamed` 恒合法；其余要求目标状态存在且在转换表里。
pub fn is_valid_transition(from: &str, kind: TaskEventKind) -> bool {
    if matches!(kind, TaskEventKind::Created | TaskEventKind::Renamed) {
        return true;
    }
    let Some(target) = kind.target_status() else {
        return false;
    };
    TaskStatus::parse(from).is_some_and(|f| f.can_reach(target))
}

fn is_terminal_status(s: &str) -> bool {
    TaskStatus::parse(s).is_some_and(TaskStatus::is_terminal)
}

// ─────────────────────────────── 任务树 ───────────────────────────────

/// 任务行（task 表 —— 物化视图）。wire 字段名 camelCase，与前端 `TaskRow` 逐字段一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRow {
    pub id: String,
    pub session_id: String,
    pub parent_task_id: Option<String>,
    pub status: String,
    pub summary: String,
    pub owner: Option<String>,
    pub created_at: i64,
    pub last_event_at: i64,
    pub ended_at: Option<i64>,
}

const LIST_TASKS_SQL: &str = "SELECT id, session_id, parent_task_id, status, summary, owner, \
        created_at, last_event_at, ended_at \
     FROM task WHERE session_id = ?1 ORDER BY id";
const GET_TASK_SQL: &str = "SELECT id, session_id, parent_task_id, status, summary, owner, \
        created_at, last_event_at, ended_at \
     FROM task WHERE session_id = ?1 AND id = ?2";
const ROOT_SIBLINGS_SQL: &str =
    "SELECT id FROM task WHERE session_id = ?1 AND parent_task_id IS NULL";
const CHILD_SIBLINGS_SQL: &str =
    "SELECT id FROM task WHERE session_id = ?1 AND parent_task_id = ?2";
const INSERT_TASK_SQL: &str = "INSERT INTO task \
        (id, session_id, parent_task_id, status, summary, owner, created_at, last_event_at) \
     VALUES (?1, ?2, ?3, 'open', ?4, ?5, ?6, ?7)";
const INSERT_CREATED_EVENT_SQL: &str =
    "INSERT INTO task_event (session_id, task_id, at, kind, summary) \
     VALUES (?1, ?2, ?3, 'created', ?4)";
const INSERT_EVENT_SQL: &str = "INSERT INTO task_event (session_id, task_id, at, kind, summary) \
     VALUES (?1, ?2, ?3, ?4, ?5)";
const UPDATE_TASK_SQL: &str =
    "UPDATE task SET status = ?1, last_event_at = ?2, ended_at = ?3, summary = ?4 \
     WHERE session_id = ?5 AND id = ?6";
const DELETE_EVENTS_SQL: &str = "DELETE FROM task_event WHERE session_id = ?1 AND task_id = ?2";
const DELETE_TASK_SQL: &str = "DELETE FROM task WHERE session_id = ?1 AND id = ?2";

/// 当前毫秒时间戳（对齐前端 `Date.now()`）。系统时钟早于 epoch 时退化为 0——只影响展示，不阻断写入。
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn task_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        id: r.get(0)?,
        session_id: r.get(1)?,
        parent_task_id: r.get(2)?,
        status: r.get(3)?,
        summary: r.get(4)?,
        owner: r.get(5)?,
        created_at: r.get(6)?,
        last_event_at: r.get(7)?,
        ended_at: r.get(8)?,
    })
}

fn begin_immediate(conn: &Connection) -> Result<Transaction<'_>, String> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| format!("begin: {e}"))
}

fn collect_ids(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| format!("prepare: {e}"))?;
    let rows = stmt
        .query_map(args, |r| r.get::<_, String>(0))
        .map_err(|e| format!("query: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("row: {e}"))
}

fn get_task(conn: &Connection, session_id: &str, task_id: &str) -> Result<Option<TaskRow>, String> {
    let mut stmt = conn
        .prepare(GET_TASK_SQL)
        .map_err(|e| format!("prepare: {e}"))?;
    let mut rows = stmt
        .query_map(params![session_id, task_id], task_from_row)
        .map_err(|e| format!("query: {e}"))?;
    rows.next().transpose().map_err(|e| format!("row: {e}"))
}

/// 某 session 的全部任务（按 `id` 文本序，与原 TS 一致）。
pub fn list_tasks(conn: &Connection, session_id: &str) -> Result<Vec<TaskRow>, String> {
    ensure_task_schema(conn)?;
    let mut stmt = conn
        .prepare(LIST_TASKS_SQL)
        .map_err(|e| format!("prepare: {e}"))?;
    let rows = stmt
        .query_map(params![session_id], task_from_row)
        .map_err(|e| format!("query: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("row: {e}"))
}

/// 兄弟编号：id 的最后一段去掉前缀 `T` 后的数字（`T7` → 7、`T1.3` → 3）。解析不出的行忽略。
fn sibling_number(id: &str) -> Option<u64> {
    let last = id.rsplit('.').next()?;
    last.strip_prefix('T').unwrap_or(last).parse().ok()
}

/// 下一个任务 ID：同级**最大编号 + 1**（根 `T<n>`，子任务 `<parent>.<n>`）。
///
/// ⚠️ 与原 TS 的一处**有意差异**：TS 取 `ORDER BY id DESC LIMIT 1`（文本序），文本序里 `T9 > T10`，
/// 同级满 10 个后再建会算出已存在的 `T10` 而撞主键。这里取**数值**最大值——兄弟数 ≤ 9 时两者完全一致，
/// 只有 TS 会抛主键冲突（或在删过任务后给出偏小编号）的场景结果不同。
fn next_task_id(
    conn: &Connection,
    session_id: &str,
    parent: Option<&str>,
) -> Result<String, String> {
    let siblings = match parent {
        None => collect_ids(conn, ROOT_SIBLINGS_SQL, params![session_id])?,
        Some(p) => collect_ids(conn, CHILD_SIBLINGS_SQL, params![session_id, p])?,
    };
    let next = siblings
        .iter()
        .filter_map(|id| sibling_number(id))
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    Ok(match parent {
        None => format!("T{next}"),
        Some(p) => format!("{p}.{next}"),
    })
}

/// 创建任务：选号 + 写 `task` + 写 `task_event(created)` 在**同一个**事务里。
pub fn create_task(
    conn: &Connection,
    session_id: &str,
    parent_task_id: Option<&str>,
    summary: &str,
    owner: Option<&str>,
    now: i64,
) -> Result<TaskRow, String> {
    ensure_task_schema(conn)?;
    let tx = begin_immediate(conn)?;
    let id = next_task_id(&tx, session_id, parent_task_id)?;
    tx.execute(
        INSERT_TASK_SQL,
        params![id, session_id, parent_task_id, summary, owner, now, now],
    )
    .map_err(|e| format!("insert task: {e}"))?;
    tx.execute(
        INSERT_CREATED_EVENT_SQL,
        params![session_id, id, now, summary],
    )
    .map_err(|e| format!("insert event: {e}"))?;
    tx.commit().map_err(|e| format!("commit: {e}"))?;
    Ok(TaskRow {
        id,
        session_id: session_id.to_string(),
        parent_task_id: parent_task_id.map(str::to_string),
        status: TaskStatus::Open.as_str().to_string(),
        summary: summary.to_string(),
        owner: owner.map(str::to_string),
        created_at: now,
        last_event_at: now,
        ended_at: None,
    })
}

/// 转换任务状态（事件溯源 + 物化视图双轨，**单事务**）：
/// 1. 任务不存在 ⇒ `Err`；
/// 2. 终态保护：done/abandoned 只接受 `renamed`，其余 no-op（返回未改动的行 + warn）；
/// 3. 合法性：不在转换表里 ⇒ no-op（返回未改动的行 + warn）；
/// 4. 写 `task_event`，再改 `task`（终态写 `ended_at`）。
///
/// no-op 不写任何东西（事务随 drop 回滚）。`summary = None` 保留原摘要，事件的 summary 列写 NULL。
pub fn transition_task(
    conn: &Connection,
    session_id: &str,
    task_id: &str,
    kind: TaskEventKind,
    summary: Option<&str>,
    now: i64,
) -> Result<TaskRow, String> {
    ensure_task_schema(conn)?;
    let tx = begin_immediate(conn)?;
    let task = get_task(&tx, session_id, task_id)?
        .ok_or_else(|| format!("任务不存在: {session_id}/{task_id}"))?;

    if is_terminal_status(&task.status) && kind != TaskEventKind::Renamed {
        tracing::warn!(
            target: "TaskStore",
            "终态任务不可转换: {task_id} ({}), 忽略 kind={}",
            task.status,
            kind.as_str()
        );
        return Ok(task);
    }
    if !is_valid_transition(&task.status, kind) {
        tracing::warn!(
            target: "TaskStore",
            "非法状态转换: {task_id} ({} → {})",
            task.status,
            kind.as_str()
        );
        return Ok(task);
    }

    let new_status = kind
        .target_status()
        .map_or_else(|| task.status.clone(), |s| s.as_str().to_string());
    let ended_at = is_terminal_status(&new_status).then_some(now);
    let new_summary = summary.map_or_else(|| task.summary.clone(), str::to_string);

    tx.execute(
        INSERT_EVENT_SQL,
        params![session_id, task_id, now, kind.as_str(), summary],
    )
    .map_err(|e| format!("insert event: {e}"))?;
    tx.execute(
        UPDATE_TASK_SQL,
        params![new_status, now, ended_at, new_summary, session_id, task_id],
    )
    .map_err(|e| format!("update task: {e}"))?;
    tx.commit().map_err(|e| format!("commit: {e}"))?;

    Ok(TaskRow {
        status: new_status,
        summary: new_summary,
        last_event_at: now,
        ended_at,
        ..task
    })
}

/// 删除任务（级联删除全部后代 + 事件历史，**单事务**）。事件溯源语义下这是"遗忘"而非状态转换，
/// 不追加事件。返回删除的节点总数（含后代；任务本身不存在时仍是 1——与原 TS 一致）。
pub fn delete_task(conn: &Connection, session_id: &str, task_id: &str) -> Result<usize, String> {
    ensure_task_schema(conn)?;
    let tx = begin_immediate(conn)?;
    // BFS 按 parent_task_id 层级收集 taskId + 全部后代
    let mut ids: Vec<String> = vec![task_id.to_string()];
    let mut i = 0;
    while i < ids.len() {
        let children = collect_ids(&tx, CHILD_SIBLINGS_SQL, params![session_id, ids[i]])?;
        for c in children {
            if !ids.contains(&c) {
                ids.push(c);
            }
        }
        i += 1;
    }
    for id in &ids {
        tx.execute(DELETE_EVENTS_SQL, params![session_id, id])
            .map_err(|e| format!("delete events: {e}"))?;
        tx.execute(DELETE_TASK_SQL, params![session_id, id])
            .map_err(|e| format!("delete task: {e}"))?;
    }
    tx.commit().map_err(|e| format!("commit: {e}"))?;
    Ok(ids.len())
}

// ─────────────────────────────── 委托校验记录 ───────────────────────────────

/// 校验结果（`VerificationResult`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationResult {
    Passed,
    SoftFail,
    HardFail,
    Pending,
    Skipped,
}

impl VerificationResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::SoftFail => "soft_fail",
            Self::HardFail => "hard_fail",
            Self::Pending => "pending",
            Self::Skipped => "skipped",
        }
    }
}

/// 最终动作（`FinalAction`，TS 里还可以是 `null` ⇒ 这里用 `Option`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalAction {
    Accepted,
    RolledBack,
    Escalated,
    Retrying,
}

impl FinalAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::RolledBack => "rolled_back",
            Self::Escalated => "escalated",
            Self::Retrying => "retrying",
        }
    }
}

/// 单项检查结果（`{ passed, message }`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    pub passed: bool,
    pub message: String,
}

/// 校验详情。⚠️ **字段声明顺序即落库 JSON 的键序**（`scope, lint, build, test`），
/// 与前端 `JSON.stringify(details)` 的文本逐字节一致——不要重排。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationDetails {
    pub scope: CheckOutcome,
    pub lint: Option<CheckOutcome>,
    pub build: Option<CheckOutcome>,
    pub test: Option<CheckOutcome>,
}

/// 待写入的一条校验记录。
#[derive(Debug, Clone, Copy)]
pub struct NewVerification<'a> {
    pub session_id: &'a str,
    pub task_id: &'a str,
    pub target_agent: &'a str,
    pub risk_tier: u8,
    pub declared_scope: &'a [String],
    pub snapshot_ref: Option<&'a str>,
}

/// 校验记录行（delegation_verification 表）。wire 字段名沿用列名 snake_case（前端 `DelegationVerificationRow`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerificationRow {
    pub id: i64,
    pub session_id: String,
    pub task_id: String,
    pub target_agent: String,
    pub risk_tier: i64,
    pub declared_scope: Option<String>,
    pub snapshot_ref: Option<String>,
    pub started_at: i64,
    pub completed_at: Option<i64>,
    pub verification_result: Option<String>,
    pub verification_details: Option<String>,
    pub final_action: Option<String>,
    pub retry_count: Option<i64>,
}

const INSERT_VERIFICATION_SQL: &str = "INSERT INTO delegation_verification \
        (session_id, task_id, target_agent, risk_tier, declared_scope, snapshot_ref, started_at, verification_result) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending')";
const UPDATE_VERIFICATION_SQL: &str = "UPDATE delegation_verification \
     SET verification_result = ?1, verification_details = ?2, final_action = ?3, completed_at = ?4 \
     WHERE id = ?5";
const LIST_VERIFICATIONS_SQL: &str = "SELECT id, session_id, task_id, target_agent, risk_tier, \
        declared_scope, snapshot_ref, started_at, completed_at, \
        verification_result, verification_details, final_action, retry_count \
     FROM delegation_verification WHERE session_id = ?1 ORDER BY started_at DESC";
const INCREMENT_RETRY_SQL: &str = "UPDATE delegation_verification \
     SET retry_count = COALESCE(retry_count, 0) + 1 WHERE id = ?1";
/// 整条任务链（当前任务 + 全部祖先）的重试总数——**一条**语句走完祖先链：
/// 递归 CTE 沿 `parent_task_id` 向上收集 id（`UNION` 去重 ⇒ 父链成环也终止），
/// 再对这些 task_id 的 `retry_count` 求和。起点 id 即使在 task 表里没有行也计入（与原 TS 一致）。
const COUNT_CHAIN_RETRIES_SQL: &str = "WITH RECURSIVE chain(id) AS ( \
        SELECT ?2 \
        UNION \
        SELECT t.parent_task_id FROM task t JOIN chain c ON t.id = c.id \
         WHERE t.session_id = ?1 AND t.parent_task_id IS NOT NULL \
     ) \
     SELECT COALESCE(SUM(retry_count), 0) FROM delegation_verification \
      WHERE session_id = ?1 AND task_id IN (SELECT id FROM chain)";

/// 创建校验记录（初始 `verification_result = 'pending'`），返回新行 rowid。
/// 与原 TS 的差异：TS 先 INSERT 再 `SELECT … ORDER BY id DESC LIMIT 1`（两次往返、并发下可能取到别人的行），
/// 这里在同一连接上直接取 `last_insert_rowid`。写失败是 `Err`，**不**返回 0 假装成功。
pub fn create_verification_record(
    conn: &Connection,
    v: &NewVerification<'_>,
    started_at: i64,
) -> Result<i64, String> {
    if v.risk_tier > 2 {
        return Err(format!("risk_tier 只能是 0/1/2，收到 {}", v.risk_tier));
    }
    ensure_task_schema(conn)?;
    // 与前端 `JSON.stringify(declaredScope)` 同形：`["a","b"]`
    let scope_json =
        serde_json::to_string(v.declared_scope).map_err(|e| format!("declared_scope: {e}"))?;
    conn.execute(
        INSERT_VERIFICATION_SQL,
        params![
            v.session_id,
            v.task_id,
            v.target_agent,
            i64::from(v.risk_tier),
            scope_json,
            v.snapshot_ref,
            started_at
        ],
    )
    .map_err(|e| format!("insert verification: {e}"))?;
    Ok(conn.last_insert_rowid())
}

/// 更新校验结果（同时写 `completed_at`）。id 不存在时不报错（与原 TS 一致：0 行受影响即静默）。
pub fn update_verification_result(
    conn: &Connection,
    id: i64,
    result: VerificationResult,
    details: &VerificationDetails,
    final_action: Option<FinalAction>,
    now: i64,
) -> Result<(), String> {
    ensure_task_schema(conn)?;
    let details_json =
        serde_json::to_string(details).map_err(|e| format!("verification_details: {e}"))?;
    conn.execute(
        UPDATE_VERIFICATION_SQL,
        params![
            result.as_str(),
            details_json,
            final_action.map(FinalAction::as_str),
            now,
            id
        ],
    )
    .map_err(|e| format!("update verification: {e}"))?;
    Ok(())
}

/// 某 session 的全部校验记录（`started_at` 倒序）。
pub fn list_verifications(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<VerificationRow>, String> {
    ensure_task_schema(conn)?;
    let mut stmt = conn
        .prepare(LIST_VERIFICATIONS_SQL)
        .map_err(|e| format!("prepare: {e}"))?;
    let rows = stmt
        .query_map(params![session_id], |r| {
            Ok(VerificationRow {
                id: r.get(0)?,
                session_id: r.get(1)?,
                task_id: r.get(2)?,
                target_agent: r.get(3)?,
                risk_tier: r.get(4)?,
                declared_scope: r.get(5)?,
                snapshot_ref: r.get(6)?,
                started_at: r.get(7)?,
                completed_at: r.get(8)?,
                verification_result: r.get(9)?,
                verification_details: r.get(10)?,
                final_action: r.get(11)?,
                retry_count: r.get(12)?,
            })
        })
        .map_err(|e| format!("query: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("row: {e}"))
}

/// 递增重试计数（id 不存在时静默，与原 TS 一致）。
pub fn increment_retry_count(conn: &Connection, id: i64) -> Result<(), String> {
    ensure_task_schema(conn)?;
    conn.execute(INCREMENT_RETRY_SQL, params![id])
        .map_err(|e| format!("increment retry: {e}"))?;
    Ok(())
}

/// 整条任务链（当前任务 + 全部祖先）的重试总数，防止无限嵌套重试。
pub fn count_chain_retries(
    conn: &Connection,
    session_id: &str,
    task_id: &str,
) -> Result<i64, String> {
    ensure_task_schema(conn)?;
    conn.query_row(COUNT_CHAIN_RETRIES_SQL, params![session_id, task_id], |r| {
        r.get::<_, i64>(0)
    })
    .map_err(|e| format!("count chain retries: {e}"))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod verification_tests;
