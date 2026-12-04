//! L2 基础服务层 — Anima 数据库初始化与迁移
//! 职责: 版本化迁移系统 + anima_* 表创建
//! 规则: R2.5.1, R2.5.2, R8.6.4

use rusqlite::Connection;

mod late;

/// Latest schema version. Increment this when adding new migrations.
const CURRENT_VERSION: i32 = 22;

/// Initialize database: create migrations table if needed, run pending migrations.
pub fn init_tables(conn: &Connection) -> Result<(), rusqlite::Error> {
    // Create migrations tracking table
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS anima_schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    // Fast path: MAX(version) > CURRENT_VERSION means this DB belongs to a
    // NEWER app version — never migrate a future schema, so bail out.
    // (MAX == CURRENT is NOT authoritative on its own: a missing middle version
    // row would be masked, so per-version EXISTS checks below are the real gate
    // and always run for current/older schemas to backfill any gaps.)
    let max_version: i32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM anima_schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if max_version > CURRENT_VERSION {
        return Ok(());
    }

    // Per-version EXISTS gate: run any migration whose version row is missing.
    if !migration_applied(conn, 1)? {
        migrate_v1(conn)?;
    }
    if !migration_applied(conn, 2)? {
        migrate_v2(conn)?;
    }
    if !migration_applied(conn, 3)? {
        migrate_v3(conn)?;
    }
    if !migration_applied(conn, 4)? {
        migrate_v4(conn)?;
    }
    if !migration_applied(conn, 5)? {
        migrate_v5(conn)?;
    }
    if !migration_applied(conn, 6)? {
        migrate_v6(conn)?;
    }
    if !migration_applied(conn, 7)? {
        migrate_v7(conn)?;
    }
    if !migration_applied(conn, 8)? {
        migrate_v8(conn)?;
    }
    if !migration_applied(conn, 9)? {
        migrate_v9(conn)?;
    }
    if !migration_applied(conn, 10)? {
        migrate_v10(conn)?;
    }
    if !migration_applied(conn, 11)? {
        migrate_v11(conn)?;
    }
    if !migration_applied(conn, 12)? {
        migrate_v12(conn)?;
    }
    if !migration_applied(conn, 13)? {
        migrate_v13(conn)?;
    }
    if !migration_applied(conn, 14)? {
        migrate_v14(conn)?;
    }
    if !migration_applied(conn, 15)? {
        migrate_v15(conn)?;
    }
    if !migration_applied(conn, 16)? {
        migrate_v16(conn)?;
    }
    late::run(conn)?;

    Ok(())
}

/// Whether a specific migration version row exists.
fn migration_applied(conn: &Connection, version: i32) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM anima_schema_migrations WHERE version = ?1)",
        rusqlite::params![version],
        |row| row.get(0),
    )
}

/// Whether a column exists in a table (PRAGMA table_info). Table/column names
/// are internal constants — never user input — so formatting them is safe.
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, rusqlite::Error> {
    let sql = format!("PRAGMA table_info({})", table);
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 双库合一并发语义（R2.5 数据完整性）：anima 与前端 plugin-sql 池共用同一 WAL
/// 文件，前端写者（max_connections=1）瞬态持有写锁，`BEGIN IMMEDIATE` 会瞬时
/// 返回 SQLITE_BUSY。以下预算让 anima 以指数退避让行而不是立刻失败，总等待
/// ~2s 内 — 与前端 busy_timeout=5000 语义对齐但不必等满。
///
/// BEGIN 阶段：初始 10ms，每次 ×2，上限 200ms，最多 8 次（7 次退避 ≈710ms）。
/// COMMIT 阶段：幂等安全（busy 返回时事务仍活跃，重发无害），少量 3 次即可
/// （WAL 下 COMMIT 极少争用 —— BEGIN IMMEDIATE 已持有写锁）。
const BEGIN_BUSY_MAX_ATTEMPTS: u32 = 8;
const BEGIN_BUSY_INITIAL_DELAY_MS: u64 = 10;
const BEGIN_BUSY_MAX_DELAY_MS: u64 = 200;
const COMMIT_BUSY_MAX_ATTEMPTS: u32 = 3;

/// Run a closure inside a `BEGIN IMMEDIATE … COMMIT` transaction.
/// (rusqlite's `transaction_with_behavior` requires `&mut Connection`; the
/// anima state holds the connection behind a Mutex, so we manage the
/// transaction manually to get IMMEDIATE locking.)
///
/// 并发语义（R2.5）：双库合一后 anima 与前端 plugin-sql 写同一 WAL 文件，
/// `BEGIN IMMEDIATE` 可能瞬时 SQLITE_BUSY —— 该阶段做指数退避重试（见
/// [`begin_immediate_with_retry`]）。事务闭包 `f` 有副作用，**绝不重放**：一旦
/// BEGIN 成功，`f` 执行中的错误一律走 ROLLBACK 原样返回。COMMIT 幂等安全，
/// 做少量重试后仍失败则 ROLLBACK 收尾（见 [`commit_with_retry`]）。
pub(crate) fn with_immediate_tx<T>(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, rusqlite::Error> {
    begin_immediate_with_retry(conn)?;
    match f(conn) {
        Ok(v) => {
            commit_with_retry(conn)?;
            Ok(v)
        }
        Err(e) => {
            if let Err(re) = conn.execute_batch("ROLLBACK;") {
                tracing::warn!("事务回滚本身失败了；原错误由上层另行上报，但这条得留痕：{re}");
            }
            Err(e)
        }
    }
}

/// `BEGIN IMMEDIATE` with bounded busy backoff. Only the BEGIN is retried — the
/// closure has side effects and must never be replayed. Non-busy errors
/// (constraint/IO/syntax) return immediately; waiting would not cure them.
/// Budget exhausted → returns the last busy error to the caller (anima write
/// path), never swallowed. Runs on `spawn_blocking` threads, so the sleep is
/// `std::thread::sleep` (never `tokio::time`).
fn begin_immediate_with_retry(conn: &Connection) -> Result<(), rusqlite::Error> {
    with_busy_timeout_zeroed(conn, |conn| {
        let mut attempt: u32 = 0;
        loop {
            match conn.execute_batch("BEGIN IMMEDIATE;") {
                Ok(()) => return Ok(()),
                Err(e) if is_busy(&e) => {
                    attempt += 1;
                    if attempt >= BEGIN_BUSY_MAX_ATTEMPTS {
                        return Err(e);
                    }
                    sleep_backoff(attempt - 1);
                }
                Err(e) => return Err(e),
            }
        }
    })
}

/// `COMMIT` with a small busy retry budget. COMMIT is idempotent-safe to retry:
/// a busy return means the transaction is still active (not committed), so
/// re-issuing is harmless. In WAL mode COMMIT rarely contends because
/// `BEGIN IMMEDIATE` already holds the write lock; the other writer's
/// checkpoint is the main contender. On final failure we best-effort ROLLBACK
/// so the connection is not left mid-transaction (R2.5), then return the
/// original error.
fn commit_with_retry(conn: &Connection) -> Result<(), rusqlite::Error> {
    with_busy_timeout_zeroed(conn, |conn| {
        let mut attempt: u32 = 0;
        loop {
            match conn.execute_batch("COMMIT;") {
                Ok(()) => return Ok(()),
                Err(e) if is_busy(&e) => {
                    attempt += 1;
                    if attempt >= COMMIT_BUSY_MAX_ATTEMPTS {
                        if let Err(re) = conn.execute_batch("ROLLBACK;") {
                            tracing::warn!(
                                "事务回滚本身失败了；原错误由上层另行上报，但这条得留痕：{re}"
                            );
                        }
                        return Err(e);
                    }
                    sleep_backoff(attempt - 1);
                }
                Err(e) => {
                    if let Err(re) = conn.execute_batch("ROLLBACK;") {
                        tracing::warn!(
                            "事务回滚本身失败了；原错误由上层另行上报，但这条得留痕：{re}"
                        );
                    }
                    return Err(e);
                }
            }
        }
    })
}

/// Whether a `rusqlite::Error` is a transient busy condition worth retrying.
/// `DatabaseBusy` (SQLITE_BUSY = 5) is the plain "database is locked"; extended
/// code 517 (SQLITE_BUSY_SNAPSHOT) is the WAL snapshot conflict where another
/// connection committed since our read snapshot. Both surface as
/// `code == DatabaseBusy` (517 & 0xff == 5) with `extended_code` distinguishing
/// them. Everything else (constraint/IO/syntax) is not transient and must fail
/// fast — retrying would only mask a real error.
pub(crate) fn is_busy(e: &rusqlite::Error) -> bool {
    match e.sqlite_error() {
        Some(err) => {
            err.code == rusqlite::ErrorCode::DatabaseBusy
                || err.extended_code == rusqlite::ffi::SQLITE_BUSY_SNAPSHOT
        }
        None => false,
    }
}

/// Exponential backoff sleep. `attempt` is 0-based: delay =
/// `min(INITIAL * 2^attempt, MAX)`. Uses `std::thread::sleep` because
/// `with_immediate_tx` runs on blocking threads (`spawn_blocking`), never an
/// async runtime, where `tokio::time` would be wrong (and would panic).
fn sleep_backoff(attempt: u32) {
    let shift = attempt.min(31);
    let delay_ms = BEGIN_BUSY_INITIAL_DELAY_MS
        .saturating_mul(1u64 << shift)
        .min(BEGIN_BUSY_MAX_DELAY_MS);
    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
}

/// Run `f` with the connection's busy handler disabled (`busy_timeout=0`), then
/// restore the previous timeout before returning. This makes each backoff
/// attempt fail fast with SQLITE_BUSY instead of blocking on SQLite's internal
/// busy handler — which would otherwise swallow the ~2s budget (a
/// `busy_timeout=5000` connection would block 5s per attempt). With the default
/// `busy_timeout=0` this is a no-op. The anima connection is held behind a
/// Mutex, so this temporary state change is not observable by other threads.
fn with_busy_timeout_zeroed<T>(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, rusqlite::Error> {
    let prev_ms = current_busy_timeout_ms(conn)?;
    if prev_ms != 0 {
        conn.busy_timeout(std::time::Duration::ZERO)?;
    }
    let outcome = f(conn);
    // `sqlite3_busy_timeout` always returns OK, so the restore cannot fail in
    // practice; still, the original error takes precedence if it does. Clamp to
    // i32::MAX ms so `Duration::from_millis` can never overflow rusqlite's
    // internal `ms.try_into().expect("too big")` for a pathological PRAGMA.
    let restore = conn.busy_timeout(std::time::Duration::from_millis(
        prev_ms.max(0).min(i32::MAX as i64) as u64,
    ));
    match outcome {
        Err(e) => Err(e),
        Ok(v) => restore.map(|_| v),
    }
}

pub(crate) fn current_busy_timeout_ms(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
}

fn migrate_v1(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS anima_memories (
            id              TEXT PRIMARY KEY,
            content         TEXT NOT NULL,
            memory_type     TEXT NOT NULL DEFAULT 'episodic',
            embedding       BLOB NOT NULL,
            valence         REAL NOT NULL DEFAULT 0.0,
            arousal         REAL NOT NULL DEFAULT 0.3,
            stability       REAL NOT NULL DEFAULT 1.0,
            importance      REAL NOT NULL DEFAULT 0.5,
            access_count    INTEGER NOT NULL DEFAULT 0,
            created_at      INTEGER NOT NULL,
            last_accessed   INTEGER NOT NULL,
            source          TEXT NOT NULL DEFAULT 'user',
            tags            TEXT NOT NULL DEFAULT '[]',
            is_archived     INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS anima_associations (
            from_id   TEXT NOT NULL REFERENCES anima_memories(id) ON DELETE CASCADE,
            to_id     TEXT NOT NULL REFERENCES anima_memories(id) ON DELETE CASCADE,
            strength  REAL NOT NULL DEFAULT 0.5,
            PRIMARY KEY (from_id, to_id)
        );

        CREATE TABLE IF NOT EXISTS anima_mood_log (
            ts       INTEGER PRIMARY KEY,
            valence  REAL NOT NULL,
            arousal  REAL NOT NULL,
            trigger  TEXT
        );

        CREATE TABLE IF NOT EXISTS anima_persona (
            key        TEXT PRIMARY KEY,
            value      TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_anima_mem_type ON anima_memories(memory_type);
        CREATE INDEX IF NOT EXISTS idx_anima_archived ON anima_memories(is_archived);
        CREATE INDEX IF NOT EXISTS idx_anima_created ON anima_memories(created_at);
        ",
    )?;

    conn.execute(
        "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (1, ?1)",
        rusqlite::params![now],
    )?;

    Ok(())
}

fn migrate_v2(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_assoc_to ON anima_associations(to_id);")?;

    conn.execute(
        "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (2, ?1)",
        rusqlite::params![now],
    )?;

    Ok(())
}

/// v1.1 语义升级 — 每行声明向量空间（dimension + model），供跨模型过滤与重嵌入。
/// SQLite ALTER 限制：ADD COLUMN 带 NOT NULL 必须提供非空 DEFAULT（存量行自动取默认值）。
fn migrate_v3(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        if !has_column(tx, "anima_memories", "embedding_dim")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN embedding_dim INTEGER NOT NULL DEFAULT 256;",
            )?;
        }
        if !has_column(tx, "anima_memories", "embedding_model")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN embedding_model TEXT NOT NULL DEFAULT 'hash';",
            )?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_anima_emb_model ON anima_memories(embedding_model);",
        )?;

        if !migration_applied(tx, 3)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (3, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v1.2 LLM 梦境 — 梦境去重/日志/预算/情绪缓存 4 张新表（不改 anima_memories 列）。
fn migrate_v4(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS anima_dream_clusters (
                fingerprint TEXT PRIMARY KEY,
                source_ids  TEXT NOT NULL,
                insight_id  TEXT NOT NULL DEFAULT '',
                created_at  INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS anima_dream_log (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                ts            INTEGER NOT NULL,
                fingerprint   TEXT NOT NULL DEFAULT '',
                source_cluster TEXT NOT NULL DEFAULT '[]',
                engine        TEXT NOT NULL DEFAULT 'template',
                insight_id    TEXT NOT NULL DEFAULT '',
                tokens_in     INTEGER NOT NULL DEFAULT 0,
                tokens_out    INTEGER NOT NULL DEFAULT 0,
                latency_ms    INTEGER NOT NULL DEFAULT 0,
                rejected      TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS anima_dream_budget (
                day         TEXT PRIMARY KEY,
                tokens_used INTEGER NOT NULL DEFAULT 0,
                calls       INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS anima_emotion_cache (
                fingerprint TEXT PRIMARY KEY,
                valence     REAL NOT NULL,
                arousal     REAL NOT NULL,
                confidence  REAL NOT NULL DEFAULT 0.0,
                created_at  INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_dream_log_ts ON anima_dream_log(ts);
            ",
        )?;

        if !migration_applied(tx, 4)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (4, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v1.3 记忆星图 — 联想边查询加速 + importance keyset 分页索引（无表结构变化）。
fn migrate_v5(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_assoc_strength ON anima_associations(from_id, strength DESC);
            CREATE INDEX IF NOT EXISTS idx_assoc_strength_to ON anima_associations(to_id, strength DESC);
            CREATE INDEX IF NOT EXISTS idx_anima_importance ON anima_memories(is_archived, importance DESC, id);
            ",
        )?;

        if !migration_applied(tx, 5)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (5, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v1.4 性格演化 — persona_traits（5 维拆行）+ persona_audit（审计）
fn migrate_v6(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS anima_persona_traits (
                trait TEXT PRIMARY KEY,
                value REAL NOT NULL DEFAULT 0.0,
                confidence REAL NOT NULL DEFAULT 0.0,
                sample_size INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS anima_persona_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trait TEXT NOT NULL,
                action TEXT NOT NULL,
                old_value REAL,
                new_value REAL,
                reason TEXT,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_persona_audit_ts ON anima_persona_audit(created_at);
            ",
        )?;
        // 种子行（幂等）
        tx.execute_batch(
            "INSERT OR IGNORE INTO anima_persona_traits (trait, value, confidence, sample_size, updated_at) VALUES
                ('optimism',0.0,0.0,0,0),('sensitivity',0.0,0.0,0,0),('openness',0.0,0.0,0,0),
                ('conscientiousness',0.0,0.0,0,0),('sociability',0.0,0.0,0,0);",
        )?;

        if !migration_applied(tx, 6)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (6, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v1.5 生物节律 — 疲劳度/作息直方图/睡眠窗/记忆拆列(base_stability)
fn migrate_v7(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS anima_fatigue (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                fatigue REAL NOT NULL DEFAULT 0.0,
                last_updated INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS anima_activity_hours (
                hour INTEGER PRIMARY KEY CHECK (hour >= 0 AND hour <= 23),
                count REAL NOT NULL DEFAULT 0.0,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS anima_sleep_windows (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                learned_start_hour REAL NOT NULL DEFAULT 0.0,
                learned_end_hour REAL NOT NULL DEFAULT 7.0,
                confidence REAL NOT NULL DEFAULT 0.0,
                updated_at INTEGER NOT NULL
            );
            ",
        )?;

        // D1 P2-⑧：单列独立 has_column 门控——原实现把 base_stability + fatigue_at_write
        // 塞进同一个 if 块，首列已存在时其余列会被永久跳过（迁移不再重跑）。
        if !has_column(tx, "anima_memories", "base_stability")? {
            tx.execute_batch("ALTER TABLE anima_memories ADD COLUMN base_stability REAL;")?;
            tx.execute_batch(
                "UPDATE anima_memories SET base_stability = stability WHERE base_stability IS NULL;",
            )?;
        }
        if !has_column(tx, "anima_memories", "fatigue_at_write")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN fatigue_at_write REAL NOT NULL DEFAULT 0.0;",
            )?;
        }

        // 种子行
        tx.execute(
            "INSERT INTO anima_fatigue (id, fatigue, last_updated) VALUES (1, 0.0, ?1)
               ON CONFLICT(id) DO NOTHING",
            rusqlite::params![now],
        )?;
        tx.execute(
            "INSERT INTO anima_sleep_windows (id, learned_start_hour, learned_end_hour, confidence, updated_at)
               VALUES (1, 0.0, 7.0, 0.0, ?1) ON CONFLICT(id) DO NOTHING",
            rusqlite::params![now],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO anima_activity_hours (hour, count, updated_at)
               WITH RECURSIVE seq(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM seq WHERE x < 23)
               SELECT x, 0.0, ?1 FROM seq",
            rusqlite::params![now],
        )?;

        if !migration_applied(tx, 7)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (7, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v1.6 记忆免疫 — fact_kind/confidence/provenance/supersedes/revision/is_revoked + audit_log
fn migrate_v8(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        // D1 P2-⑧：单列独立 has_column 门控——原实现把 6 个 ALTER 塞进同一个 if 块，
        // 首列 fact_kind 已存在时其余 5 列会被永久跳过（迁移不再重跑）。
        if !has_column(tx, "anima_memories", "fact_kind")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN fact_kind TEXT NOT NULL DEFAULT 'experienced';",
            )?;
        }
        if !has_column(tx, "anima_memories", "confidence")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN confidence REAL NOT NULL DEFAULT 0.5;",
            )?;
        }
        if !has_column(tx, "anima_memories", "provenance")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN provenance TEXT NOT NULL DEFAULT '[]';",
            )?;
        }
        if !has_column(tx, "anima_memories", "supersedes_id")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN supersedes_id TEXT REFERENCES anima_memories(id) ON DELETE SET NULL;",
            )?;
        }
        if !has_column(tx, "anima_memories", "revision")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;",
            )?;
        }
        if !has_column(tx, "anima_memories", "is_revoked")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN is_revoked INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_mem_revoked ON anima_memories(is_revoked);
             CREATE INDEX IF NOT EXISTS idx_mem_supersedes ON anima_memories(supersedes_id);
             CREATE TABLE IF NOT EXISTS anima_audit_log (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 op TEXT NOT NULL,
                 memory_id TEXT,
                 subject TEXT,
                 detail TEXT NOT NULL,
                 ts INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_audit_ts ON anima_audit_log(ts);",
        )?;
        // 语义回填：R63 抽取的事实 → fact_kind='inferred'
        tx.execute_batch(
            "UPDATE anima_memories SET fact_kind = 'inferred', confidence = 0.5
               WHERE source = 'extracted' AND fact_kind = 'experienced';",
        )?;

        if !migration_applied(tx, 8)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (8, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v2.0 关系记忆 — anima_relations + anima_memory_subjects + subject/relation_id 列
fn migrate_v9(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS anima_relations (
                id TEXT PRIMARY KEY,
                subject TEXT NOT NULL UNIQUE,
                channel TEXT NOT NULL DEFAULT 'unknown',
                nickname TEXT NOT NULL DEFAULT '',
                address_style TEXT NOT NULL DEFAULT '你',
                intimacy REAL NOT NULL DEFAULT 0.5,
                trust REAL NOT NULL DEFAULT 0.5,
                mood_weight REAL NOT NULL DEFAULT 1.0,
                interaction_count INTEGER NOT NULL DEFAULT 0,
                last_interaction_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS anima_memory_subjects (
                memory_id TEXT NOT NULL REFERENCES anima_memories(id) ON DELETE CASCADE,
                subject TEXT NOT NULL,
                perspective TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (memory_id, subject)
            );
            CREATE INDEX IF NOT EXISTS idx_ms_subject ON anima_memory_subjects(subject);
            CREATE INDEX IF NOT EXISTS idx_rel_channel ON anima_relations(channel);",
        )?;

        // D1 P2-⑧：单列独立 has_column 门控——原实现把 subject + relation_id 塞进
        // 同一个 if 块，subject 已存在时 relation_id 会被永久跳过（迁移不再重跑）。
        if !has_column(tx, "anima_memories", "subject")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN subject TEXT NOT NULL DEFAULT 'owner';",
            )?;
        }
        if !has_column(tx, "anima_memories", "relation_id")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN relation_id TEXT REFERENCES anima_relations(id) ON DELETE SET NULL;",
            )?;
        }
        tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_mem_subject ON anima_memories(subject);")?;

        if !migration_applied(tx, 9)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (9, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v10 — 记忆星图 scope 查询复合索引（覆盖 graph.rs scope_where 三列过滤 + ORDER BY importance DESC + id）
fn migrate_v10(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_anima_graph_scope ON anima_memories(embedding_model, is_archived, is_revoked, importance DESC, id);",
        )?;
        if !migration_applied(tx, 10)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (10, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v11 — 清理冗余索引：idx_anima_archived / idx_anima_emb_model 分别被
/// idx_anima_graph_scope 和 idx_anima_importance 完全覆盖，保留只会拖慢写入。
/// 迁移不可变，故不改 v1/v3，而是新增 v11 用 DROP INDEX IF EXISTS 幂等清理。
fn migrate_v11(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "DROP INDEX IF EXISTS idx_anima_archived;
             DROP INDEX IF EXISTS idx_anima_emb_model;",
        )?;
        if !migration_applied(tx, 11)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (11, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v12 — 向量索引（AnnIndex）为纯内存结构，无 schema 变更。
///
/// 说明：v1.7 引入的内存向量索引只缓存当前 embedding_model 的活跃记忆行，
/// 数据源仍是 anima_memories 既有列（embedding/embedding_model/embedding_dim/
/// importance/created_at/last_accessed/is_archived/is_revoked），不新增任何表或列；
/// 索引生命周期 = 进程内存（启动时由 AnimaState::new 构造，首查惰性重建），
/// 持久化由原 schema 承载，故本迁移为 no-op 占位，仅推进版本号。
fn migrate_v12(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        if !migration_applied(tx, 12)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (12, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v13 — anima_persona_traits 数据健康自愈（任务 2，十五轮影响路径 3）。
///
/// 背景：NaN 守卫（persona.rs estimate 非有限值按 0 处理）上线前，某些旧库路径
/// 可能已把 trait value/confidence 写成非有限值；SQLite 无法存储 NaN，写入时被
/// 序列化为 **NULL**。而 load_snapshot/load_modulators 的 r.get→filter_map 对
/// NULL 行的 get 会失败 → 该行被**静默丢弃** → 该维度 trait 缺失。
///
/// 本迁移把存量 NULL/NaN 行回填为合法 0.0（与种子行/默认值语义一致）：
/// `value IS NULL OR value != value` —— SQLite 中 `NULL != NULL` 为 NULL（不判真），
/// 必须显式 OR IS NULL；`value != value` 对 NaN 恒真（NaN != NaN），覆盖无法
/// 显式存入的 NaN 形态。种子行 value=0.0 是**合法数据**，WHERE 条件命中不到，不受影响。
///
/// 为什么迁移 + 读取兜底双管齐下：迁移一次性治愈存量库（数据完整性），
/// 读取侧 COALESCE（persona.rs）防御未来任何漏网写入（纵深防御）。
fn migrate_v13(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "UPDATE anima_persona_traits
                SET value = 0.0, confidence = 0.0
              WHERE value IS NULL OR value != value;",
        )?;
        if !migration_applied(tx, 13)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (13, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v14：Windows 本地上下文感知与关怀系统的 5 张表（具身阶段 3）。
///
/// **只建新表、不做任何 ALTER**——所以本迁移对存量库是纯增量的，
/// 即便整段跳过也不会有旧代码受影响（实现顺序上它也确实是最后落的一步）。
///
/// 为什么落 anima 库而不是另开一个库：单一迁移源 + 用户主权零额外成本。
/// `memory_erase` / `restore` / `history` / `export` / 备份全部已覆盖 `anima_*`，
/// 新表纳入同一体系才能被"一键清除所有数据"真正清掉（R66）。
/// ⚠️ 但注意：`backup.rs` 的导出**只读 anima_memories 一张表**、`repository::clear_all`
/// 是**硬编码表名清单**——这两处必须显式补上新表，否则"导出/清除"会静默漏掉它们。
///
/// 五张表各自的职责：
///   - `anima_deferred_care`   延迟关怀素材池（当场说不划算、留到合适时机）
///   - `anima_memory_candidates` 记忆候选（尚未决定是否落为长期记忆）
///     —— 2026-12-03：候选机制已删除，该表恒为空；但 v14 已随 origin/main 发布，**迁移不可变**，
///     所以这里保留建表语句，由后继迁移 v19 `DROP TABLE` 清理。
///   - `anima_llm_budget`      后台 LLM 预算（按 scope 分账：perception_care 等）
///   - `anima_care_decisions`  决策审计（**不含窗口标题**）
///   - `anima_perception_stats` 感知统计——★ shadow scoring 的**唯一**数据源：
///     **含最终被 Ignore 的事件**。只统计"发出去了什么"就永远无法回答
///     "为什么这个功能不说话"，也就没有可标定的数据（权重只能靠猜）。
fn migrate_v14(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            -- 延迟关怀素材池：`expires_at` + `consumed_at` 是唯一索引的判据，
            -- 「过期优先于投递」——到期即静默淘汰（越晚越没用的素材根本不准入池）
            CREATE TABLE IF NOT EXISTS anima_deferred_care (
                id           TEXT PRIMARY KEY,
                kind         TEXT NOT NULL,
                payload      TEXT NOT NULL,
                importance   REAL NOT NULL DEFAULT 0.5,
                created_at   INTEGER NOT NULL,
                expires_at   INTEGER NOT NULL,
                preferred    TEXT NOT NULL DEFAULT '[]',
                consumed_at  INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_deferred_care_active
                ON anima_deferred_care(expires_at, consumed_at);

            -- 记忆候选：`decided` 三态 pending/kept/dropped；`expires_at` 防候选池
            -- 无限堆积（滚动淘汰）
            CREATE TABLE IF NOT EXISTS anima_memory_candidates (
                id          TEXT PRIMARY KEY,
                content     TEXT NOT NULL,
                kind        TEXT NOT NULL,
                importance  REAL NOT NULL DEFAULT 0.5,
                confidence  REAL NOT NULL DEFAULT 0.5,
                source      TEXT NOT NULL DEFAULT 'perception',
                created_at  INTEGER NOT NULL,
                expires_at  INTEGER NOT NULL,
                decided     TEXT NOT NULL DEFAULT 'pending'
            );
            CREATE INDEX IF NOT EXISTS idx_memory_candidates_pending
                ON anima_memory_candidates(decided, created_at);

            -- 后台 LLM 预算：按 (scope, day) 分账。scope 区分调用方（perception_care /
            -- dream …），避免一个功能把另一个的额度吃掉。
            -- 照 `anima_dream_budget` 的既有形态：日键 + ON CONFLICT 累加。
            CREATE TABLE IF NOT EXISTS anima_llm_budget (
                scope        TEXT NOT NULL,
                day          TEXT NOT NULL,
                calls        INTEGER NOT NULL DEFAULT 0,
                tokens_used  INTEGER NOT NULL DEFAULT 0,
                last_call_at INTEGER,
                PRIMARY KEY (scope, day)
            );

            -- 关怀决策审计：`gate` 存 gate 的裁决短码（含 DenyReason），
            -- `scores` 存五维分值的 JSON —— 审计要能回答「当时为什么这么判」
            CREATE TABLE IF NOT EXISTS anima_care_decisions (
                id          TEXT PRIMARY KEY,
                reason      TEXT NOT NULL,
                care_level  REAL NOT NULL,
                memory      TEXT NOT NULL,
                interaction TEXT NOT NULL,
                timing      TEXT NOT NULL,
                confidence  REAL NOT NULL,
                scores      TEXT NOT NULL,
                gate        TEXT,
                created_at  INTEGER NOT NULL,
                consumed_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_care_decisions_created
                ON anima_care_decisions(created_at);

            -- 感知统计（shadow scoring）：每一次本地评分都落一行，
            -- **包括最终被路由到 Ignore 的那些**——它们才是标定权重时最缺的样本。
            -- AUTOINCREMENT 而非普通 rowid：本表只增不改，单调 id 便于按水位增量导出。
            CREATE TABLE IF NOT EXISTS anima_perception_stats (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                day         TEXT NOT NULL,
                ts          INTEGER NOT NULL,
                kind        TEXT NOT NULL,
                rule        TEXT,
                category    TEXT,
                importance  REAL,
                novelty     REAL,
                duration    REAL,
                relevance   REAL,
                user_state  REAL,
                satiety     REAL,
                care_score  REAL,
                neva        REAL,
                route       TEXT NOT NULL,
                deny_reason TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_perception_stats_day
                ON anima_perception_stats(day, route);
            ",
        )?;
        if !migration_applied(tx, 14)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (14, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v15：关怀事件的**持久化队列**（事务性发件箱）。
///
/// 为什么需要它（设计定稿 §十一 PR-8 的"持久化队列" + 不变量 I-4）：
/// v14 落地后，关怀流水线的队列仍是**内存通道**——事件在"被采样线程投递"到
/// "被关怀分析处理"之间的窗口（最长一个批窗 + 处理时间）里，进程崩溃就丢了。
/// 那个窗口里的事件**已经发生过**（用户确实刚结束一段长投入），丢掉它意味着
/// 记忆与关怀在这一段是空白的，而且**没有任何痕迹**。
///
/// 形态是标准的**事务性发件箱**：事件先 INSERT 落库，再（用 id）唤醒消费者；
/// 消费者从库里取、处理完删除。于是：
///   · 内存通道退化为**纯粹的唤醒信号**——丢了也不要紧（下次唤醒或下次启动会捞起来）；
///   · 崩溃恢复自动成立（启动时把残留行捞出来处理）；
///   · 关机路径不再需要"把队列排空"的特殊处理。
///
/// `attempts` 是**毒丸保护**：某条事件若反复导致处理失败（或进程反复在它上面崩），
/// 到上限就丢弃并留日志。没有它，一条坏数据会让流水线每次启动都卡在同一处。
///
/// 写放大评估：只有本地评分 ≥ 0.70（进 `CareLlmQueue` 档）的事件才会入队，
/// 一天最多几十次 INSERT —— 远低于 §八.1 的 DB 写预算（≤ 1 次/5min 或每 20 条）。
fn migrate_v15(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            -- 待处理的关怀事件（payload 是 CareEvent 的 JSON；处理完即删除）
            CREATE TABLE IF NOT EXISTS anima_care_queue (
                id         TEXT PRIMARY KEY,
                created_at INTEGER NOT NULL,
                attempts   INTEGER NOT NULL DEFAULT 0,
                payload    TEXT NOT NULL
            );
            -- 按到达顺序取（FIFO：先发生的事件先被分析）
            CREATE INDEX IF NOT EXISTS idx_care_queue_created
                ON anima_care_queue(created_at);
            ",
        )?;
        if !migration_applied(tx, 15)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (15, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v16：历史占位，不再建任何表（仅保留版本记账连续性）。
///
/// 2026-12-02 拆分：`media_tasks` 的建表语句已搬迁到 `media::db::migrate_media_v1`
/// 并改用它自己的版本总线（`media_schema_migrations`）。本函数仅为补上
/// 「v16 已应用」这条记账而存在——已经投产的旧库不受影响
/// （`migration_applied(conn,16)` 已为 true，永远不会重跑）；但对从未跑过 v16 的全新
/// 安装来说，若完全删掉这个函数会让 `migration_applied` 恒为 false，导致每次启动
/// 都重跑一遍空交易——保留这个空记账，以保 `anima_schema_migrations` 的「每个
/// 版本号恒有对应行」不变。建表详情见 `media::db::migrate_media_v1` 的文档。
fn migrate_v16(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        if !migration_applied(tx, 16)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (16, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS anima_schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        migrate_v1(&conn).unwrap();
        migrate_v2(&conn).unwrap();
        conn
    }

    #[test]
    fn test_init_tables_fresh_reaches_latest() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let max_v: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM anima_schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(max_v, CURRENT_VERSION);
        assert!(has_column(&conn, "anima_memories", "embedding_dim").unwrap());
        assert!(has_column(&conn, "anima_memories", "embedding_model").unwrap());
        assert!(has_column(&conn, "anima_memories", "content").unwrap());
    }

    #[test]
    fn test_migrate_v5_creates_starmap_indexes() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        for idx in [
            "idx_assoc_strength",
            "idx_assoc_strength_to",
            "idx_anima_importance",
        ] {
            let n: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    rusqlite::params![idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "v5 索引 {idx} 必须存在");
        }
    }

    #[test]
    fn test_migrate_v5_preserves_v4_data() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        conn.execute(
            "INSERT INTO anima_memories
                (id, content, memory_type, embedding, valence, arousal, stability, importance,
                 access_count, created_at, last_accessed, source, tags, is_archived,
                 embedding_dim, embedding_model)
             VALUES ('m1', '旧记忆', 'episodic', x'0000', 0.1, 0.3, 1.0, 0.5, 0, 1000, 1000, 'user', '[]', 0, 256, 'hash'),
                    ('m2', '另一条', 'semantic', x'0000', 0.0, 0.3, 1.0, 0.5, 0, 1000, 1000, 'user', '[]', 0, 256, 'hash')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO anima_associations (from_id, to_id, strength) VALUES ('m1', 'm2', 0.8)",
            [],
        )
        .unwrap();

        migrate_v5(&conn).unwrap();

        let (cnt, assoc): (i32, f64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM anima_memories WHERE id='m1'),
                        (SELECT strength FROM anima_associations WHERE from_id='m1')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(cnt, 1, "旧记忆必须无损");
        assert_eq!(assoc, 0.8, "旧联想边必须无损");
        let v5: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=5",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v5, 1);
    }

    #[test]
    fn test_migrate_v5_idempotent_when_repeated() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        migrate_v5(&conn).unwrap();
        migrate_v5(&conn).unwrap();
        let v5: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=5",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v5, 1, "重复迁移不得重复插版本行");
    }

    /// v14 四表 + 三个索引必须存在；重复 init 必须幂等（迁移体系的核心契约）
    #[test]
    fn test_init_tables_creates_perception_v14_tables() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        for table in [
            "anima_deferred_care",
            "anima_llm_budget",
            "anima_care_decisions",
            "anima_perception_stats",
        ] {
            let n: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    rusqlite::params![table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "v14 表 {table} 必须存在");
        }
        for idx in [
            "idx_deferred_care_active",
            "idx_care_decisions_created",
            "idx_perception_stats_day",
        ] {
            let n: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    rusqlite::params![idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "v14 索引 {idx} 必须存在");
        }
        // 幂等：再跑一次不报错、不重复建（IF NOT EXISTS + 版本水位门控）
        init_tables(&conn).unwrap();
        let v14_rows: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version = 14",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v14_rows, 1, "v14 版本水位行必须恰好一条");
    }

    /// **隐私回归锚（R66）**：`clear_all` 必须覆盖关怀系统的**全部**表——否则
    /// 「一键清除所有数据」会静默漏掉关怀素材与队列行的**正文**
    /// （`anima_deferred_care.payload` /
    /// `anima_care_queue.payload` 都是自然语言内容），以及决策审计里的 reason。
    #[test]
    fn test_clear_all_covers_perception_tables() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO anima_deferred_care (id, kind, payload, created_at, expires_at)
                VALUES ('d1','long_work_session','{}',1,2);
             INSERT INTO anima_llm_budget (scope, day, calls)
                VALUES ('perception_care','2026-09-14',3);
             INSERT INTO anima_care_decisions
                (id, reason, care_level, memory, interaction, timing, confidence, scores, created_at)
                VALUES ('x1','深夜仍在工作',0.8,'long_term','later','next_conversation',0.9,'{}',1);
             INSERT INTO anima_perception_stats (day, ts, kind, route)
                VALUES ('2026-09-14',1,'Programming','ignore');
             INSERT INTO anima_care_queue (id, created_at, payload)
                VALUES ('q1',1,'{\"rule\":\"late_night\"}');",
        )
        .unwrap();
        crate::anima::repository::clear_all(&conn).unwrap();
        for table in [
            "anima_deferred_care",
            "anima_llm_budget",
            "anima_care_decisions",
            "anima_perception_stats",
            "anima_care_queue",
        ] {
            let n: i32 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "clear_all 必须清空 {table}");
        }
    }

    /// v15：关怀事件队列（事务性发件箱）存在且幂等
    #[test]
    fn test_init_tables_creates_care_queue_v15() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        for name in ["anima_care_queue"] {
            let n: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    rusqlite::params![name],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "v15 表 {name} 必须存在");
        }
        let idx: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_care_queue_created'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1, "v15 索引必须存在");
        init_tables(&conn).unwrap(); // 幂等
        let rows: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version = 15",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn test_migrate_v4_preserves_v3_data() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE anima_schema_migrations (
                version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        migrate_v1(&conn).unwrap();
        migrate_v2(&conn).unwrap();
        migrate_v3(&conn).unwrap();
        conn.execute(
            "INSERT INTO anima_memories
                (id, content, memory_type, embedding, valence, arousal, stability, importance,
                 access_count, created_at, last_accessed, source, tags, is_archived,
                 embedding_dim, embedding_model)
             VALUES ('m1', '旧记忆', 'episodic', x'0000', 0.1, 0.3, 1.0, 0.5, 0, 1000, 1000, 'user', '[]', 0, 256, 'hash')",
            [],
        )
        .unwrap();

        migrate_v4(&conn).unwrap();

        let (cnt, model): (i32, String) = conn
            .query_row(
                "SELECT COUNT(*), embedding_model FROM anima_memories WHERE id='m1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(cnt, 1, "旧数据必须无损");
        assert_eq!(model, "hash");
        let v4: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=4",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v4, 1);
    }

    #[test]
    fn test_migrate_v4_idempotent_when_repeated() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let v4_before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=4",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v4_before, 1);
        migrate_v4(&conn).unwrap();
        let v4_after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=4",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v4_after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_migrate_v3_adds_columns_with_defaults_to_existing_rows() {
        let conn = v2_db();
        conn.execute(
            "INSERT INTO anima_memories
                (id, content, memory_type, embedding, valence, arousal, stability, importance,
                 access_count, created_at, last_accessed, source, tags, is_archived)
             VALUES ('m1', '旧记忆', 'episodic', x'0000', 0.1, 0.3, 1.0, 0.5, 0, 1000, 1000, 'user', '[]', 0)",
            [],
        )
        .unwrap();

        migrate_v3(&conn).unwrap();

        let (dim, model): (i32, String) = conn
            .query_row(
                "SELECT embedding_dim, embedding_model FROM anima_memories WHERE id='m1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(dim, 256);
        assert_eq!(model, "hash");
        let v3_applied: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v3_applied, 1);
    }

    #[test]
    fn test_migrate_v3_idempotent_when_repeated() {
        let conn = v2_db();
        migrate_v3(&conn).unwrap();
        migrate_v3(&conn).unwrap();
        let v3_count: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v3_count, 1);
        let idx_count: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_anima_emb_model'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_count, 1);
    }

    #[test]
    fn test_migrate_v3_skips_columns_when_already_present() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE anima_schema_migrations (
                version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL
            );
            CREATE TABLE anima_memories (
                id TEXT PRIMARY KEY, content TEXT NOT NULL, memory_type TEXT NOT NULL DEFAULT 'episodic',
                embedding BLOB NOT NULL, valence REAL NOT NULL DEFAULT 0.0, arousal REAL NOT NULL DEFAULT 0.3,
                stability REAL NOT NULL DEFAULT 1.0, importance REAL NOT NULL DEFAULT 0.5,
                access_count INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
                last_accessed INTEGER NOT NULL, source TEXT NOT NULL DEFAULT 'user',
                tags TEXT NOT NULL DEFAULT '[]', is_archived INTEGER NOT NULL DEFAULT 0,
                embedding_dim INTEGER NOT NULL DEFAULT 256, embedding_model TEXT NOT NULL DEFAULT 'hash'
            );
            CREATE TABLE anima_associations (
                from_id TEXT NOT NULL REFERENCES anima_memories(id) ON DELETE CASCADE,
                to_id TEXT NOT NULL REFERENCES anima_memories(id) ON DELETE CASCADE,
                strength REAL NOT NULL DEFAULT 0.5, PRIMARY KEY (from_id, to_id)
            );
            CREATE TABLE anima_mood_log (ts INTEGER PRIMARY KEY, valence REAL NOT NULL, arousal REAL NOT NULL, trigger TEXT);
            CREATE TABLE anima_persona (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (1, 1)",
            [],
        )
        .unwrap();

        migrate_v3(&conn).unwrap();

        let v3_count: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v3_count, 1);
    }

    #[test]
    fn test_has_column_detects_presence() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE probe_tbl (a INTEGER, b TEXT);")
            .unwrap();
        assert!(has_column(&conn, "probe_tbl", "a").unwrap());
        assert!(has_column(&conn, "probe_tbl", "b").unwrap());
        assert!(!has_column(&conn, "probe_tbl", "c").unwrap());
    }

    #[test]
    fn test_init_tables_skips_already_applied_versions() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        init_tables(&conn).unwrap();
        let v1: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let v2: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let v3: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let v4: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=4",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let v5: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=5",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v1, 1);
        assert_eq!(v2, 1);
        assert_eq!(v3, 1);
        assert_eq!(v4, 1);
        assert_eq!(v5, 1);
    }

    #[test]
    fn test_migration_chain_v1_to_v9_with_data() {
        let conn = Connection::open_in_memory().unwrap();
        // 先建 v1 库并插入存量数据
        conn.execute_batch("CREATE TABLE IF NOT EXISTS anima_schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);")
            .unwrap();
        migrate_v1(&conn).unwrap();
        migrate_v2(&conn).unwrap();
        // 插入一条模拟的 R63 抽取记忆
        conn.execute("INSERT INTO anima_memories (id, content, memory_type, embedding, valence, arousal, stability, importance, access_count, created_at, last_accessed, source, tags, is_archived) VALUES ('m1', '存量记忆', 'episodic', x'0000', 0.1, 0.3, 1.5, 0.5, 0, 1000, 1000, 'extracted', '[]', 0)", []).unwrap();
        conn.execute("INSERT INTO anima_memories (id, content, memory_type, embedding, valence, arousal, stability, importance, access_count, created_at, last_accessed, source, tags, is_archived) VALUES ('m2', '用户记忆', 'episodic', x'0000', 0.5, 0.3, 1.0, 0.5, 0, 1000, 1000, 'user', '[]', 0)", []).unwrap();
        conn.execute(
            "INSERT INTO anima_associations (from_id, to_id, strength) VALUES ('m1','m2',0.5)",
            [],
        )
        .unwrap();

        // 逐级跑 v3→v9
        migrate_v3(&conn).unwrap();
        migrate_v4(&conn).unwrap();
        migrate_v5(&conn).unwrap();
        migrate_v6(&conn).unwrap();
        migrate_v7(&conn).unwrap();
        migrate_v8(&conn).unwrap();
        migrate_v9(&conn).unwrap();
        migrate_v10(&conn).unwrap();
        migrate_v11(&conn).unwrap();
        migrate_v12(&conn).unwrap();

        // 断言 m1（extracted）被回填为 inferred
        let (fk, conf): (String, f32) = conn
            .query_row(
                "SELECT fact_kind, confidence FROM anima_memories WHERE id='m1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(fk, "inferred");
        assert!((conf - 0.5).abs() < 1e-6);

        // 断言 m2（user）保持 experienced
        let fk2: String = conn
            .query_row(
                "SELECT fact_kind FROM anima_memories WHERE id='m2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk2, "experienced");

        // 断言 base_stability 回填（v7）
        let bs: f32 = conn
            .query_row(
                "SELECT base_stability FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!((bs - 1.5).abs() < 1e-6);

        // 断言 subject 默认 'owner'（v9）
        let subj: String = conn
            .query_row(
                "SELECT subject FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(subj, "owner");

        // 断言迁移版本号全部到位
        let max_v: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version),0) FROM anima_schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(max_v, 12);

        // 断言原数据无损
        let content: String = conn
            .query_row(
                "SELECT content FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(content, "存量记忆");

        // 断言关联边保留
        let strength: f32 = conn
            .query_row(
                "SELECT strength FROM anima_associations WHERE from_id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!((strength - 0.5).abs() < 1e-6);
    }

    #[test]
    fn test_migrate_v6_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=6",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v6(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=6",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_migrate_v7_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=7",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v7(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=7",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_migrate_v8_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=8",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v8(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=8",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_migrate_v9_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=9",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v9(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=9",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_migrate_v10_creates_graph_scope_index() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        // 索引应存在（由 init_tables → migrate_v10 创建）
        let idx: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_anima_graph_scope'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1, "v10 应创建 idx_anima_graph_scope");
    }

    #[test]
    fn test_migrate_v10_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v10(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_migrate_v11_drops_redundant_indexes() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        for idx in ["idx_anima_archived", "idx_anima_emb_model"] {
            let n: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    rusqlite::params![idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "v11 应删除冗余索引 {idx}");
        }
        let v11: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=11",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v11, 1, "v11 必须记录迁移版本");
    }

    #[test]
    fn test_migrate_v11_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=11",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v11(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=11",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    #[test]
    fn test_init_tables_fills_missing_version() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE IF NOT EXISTS anima_schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);")
            .unwrap();
        migrate_v1(&conn).unwrap();
        migrate_v2(&conn).unwrap();
        migrate_v3(&conn).unwrap();
        migrate_v4(&conn).unwrap();
        migrate_v5(&conn).unwrap();
        migrate_v6(&conn).unwrap();
        migrate_v7(&conn).unwrap();
        // 故意跳过 v8，直接写 v9
        let now = 1000i64;
        conn.execute(
            "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (9, ?1)",
            rusqlite::params![now],
        )
        .unwrap();
        // init_tables 应补跑 v8
        init_tables(&conn).unwrap();
        let v8: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=8",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v8, 1, "缺 v8 应被补跑");
        let v9: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=9",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v9, 1, "已有 v9 不应重复执行");
    }

    #[test]
    fn test_migrate_v12_records_version_no_schema_change() {
        // v12 是纯内存索引占位迁移：不新增/修改任何表或列，只推进版本号
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE anima_schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);")
            .unwrap();
        migrate_v1(&conn).unwrap();
        migrate_v2(&conn).unwrap();
        migrate_v3(&conn).unwrap();
        migrate_v4(&conn).unwrap();
        migrate_v5(&conn).unwrap();
        migrate_v6(&conn).unwrap();
        migrate_v7(&conn).unwrap();
        migrate_v8(&conn).unwrap();
        migrate_v9(&conn).unwrap();
        migrate_v10(&conn).unwrap();
        migrate_v11(&conn).unwrap();

        // 迁移前后 anima_memories 的列集合必须一致（v12 不得动 schema）
        let cols_before: Vec<String> = table_cols(&conn, "anima_memories");
        migrate_v12(&conn).unwrap();
        let cols_after: Vec<String> = table_cols(&conn, "anima_memories");
        assert_eq!(cols_before, cols_after, "v12 不得修改表结构");

        let v12: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=12",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v12, 1, "v12 必须记录迁移版本");
    }

    #[test]
    fn test_migrate_v12_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let before: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=12",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(before, 1);
        migrate_v12(&conn).unwrap();
        let after: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=12",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(after, 1, "重复迁移不得重复插版本行");
    }

    /// v13 数据健康自愈：旧库 NULL/NaN 行（NaN 被 SQLite 序列化为 NULL）被回填为
    /// 合法 0.0。表定义模拟旧库（value/confidence 无 NOT NULL，允许 NULL 行存在）。
    #[test]
    fn test_migrate_v13_heals_null_and_nan_traits() {
        let conn = Connection::open_in_memory().unwrap();
        // 旧库形态：value/confidence 无 NOT NULL 约束，允许 NULL/NaN 序列化行。
        // openness 0.0 是合法零种子行，迁移后必须保持 0.0（不可误清）。
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS anima_schema_migrations (
                version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL
            );
            CREATE TABLE anima_persona_traits (
                trait TEXT PRIMARY KEY, value REAL, confidence REAL,
                sample_size INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO anima_persona_traits (trait, value, confidence, sample_size, updated_at) VALUES
                ('optimism', NULL, NULL, 5, 1),
                ('sensitivity', 0.3, 0.9, 10, 1),
                ('openness', 0.0, 0.0, 0, 0);",
        )
        .unwrap();

        // 直接绑定 NaN（SQLite 写入时序列化为 NULL）模拟真正的 NaN 污染路径
        conn.execute(
            "INSERT INTO anima_persona_traits (trait, value, confidence, sample_size, updated_at)
             VALUES ('sociability', ?1, ?2, 3, 1)",
            rusqlite::params![f32::NAN, f32::NAN],
        )
        .unwrap();

        migrate_v13(&conn).unwrap();

        let get = |trait_key: &str| -> (f32, f32) {
            conn.query_row(
                "SELECT value, confidence FROM anima_persona_traits WHERE trait = ?1",
                rusqlite::params![trait_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(get("optimism"), (0.0, 0.0), "NULL 行应回填 0.0");
        assert_eq!(
            get("sociability"),
            (0.0, 0.0),
            "NaN 行（NULL 化）应回填 0.0"
        );
        assert_eq!(get("sensitivity"), (0.3, 0.9), "正常非零行不被改变");
        assert_eq!(get("openness"), (0.0, 0.0), "种子零行保持 0.0");

        // 幂等：再跑一次无副作用、版本号唯一
        migrate_v13(&conn).unwrap();
        assert_eq!(get("optimism"), (0.0, 0.0));
        let v13_count: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version=13",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v13_count, 1, "重复迁移不得重复插版本行");
    }

    /// 全量 init_tables 应自动跑到 v13；且健康库（无 NULL 行）下 v13 是零影响。
    #[test]
    fn test_init_tables_reaches_v13_and_heals() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let max_v: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM anima_schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // 断言**最新**版本而不是写死 13：`init_tables` 的契约是"跑到最新"，
        // 而 heal 是 v13 引入的行为。写死版本号会让每次加迁移都要改测试
        // （2026-09-14 v14 落地时正是这么被绊了一下），而改测试的地方越多，
        // 越容易顺手把真正的断言改坏——所以它引用 CURRENT_VERSION。
        assert_eq!(max_v, CURRENT_VERSION, "init_tables 应跑到最新版本");
        // anima_persona_traits 已由 v22 DROP：v13 的自愈只对旧库的中间版本有意义（见 test_migrate_v13_heals_*）
    }

    #[test]
    fn test_is_busy_recognizes_sqlite_busy() {
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy,
                extended_code: 5,
            },
            None,
        );
        assert!(is_busy(&busy), "SQLITE_BUSY(5) 必须判定为可重试");
    }

    #[test]
    fn test_is_busy_recognizes_sqlite_busy_snapshot() {
        // SQLITE_BUSY_SNAPSHOT = 517；其 code 字段也解析为 DatabaseBusy（517 & 0xff == 5），
        // 靠 extended_code 区分。两者都属于 busy 类，应重试。
        let snap = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy,
                extended_code: rusqlite::ffi::SQLITE_BUSY_SNAPSHOT,
            },
            None,
        );
        assert!(is_busy(&snap), "SQLITE_BUSY_SNAPSHOT(517) 必须判定为可重试");
    }

    #[test]
    fn test_is_busy_rejects_non_busy_errors() {
        let constraint = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::ConstraintViolation,
                extended_code: 19,
            },
            None,
        );
        assert!(
            !is_busy(&constraint),
            "constraint 错误必须立即返回，不得当 busy 重试"
        );
        let io = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::SystemIoFailure,
                extended_code: 10,
            },
            None,
        );
        assert!(!is_busy(&io), "IO 错误必须立即返回，不得当 busy 重试");
        // 非 SqliteFailure 变体同样不得判为 busy。
        assert!(!is_busy(&rusqlite::Error::QueryReturnedNoRows));
        assert!(!is_busy(&rusqlite::Error::InvalidQuery));
    }

    /// 真实并发测试：同进程两个 rusqlite 连接指向同一临时 SQLite 文件（WAL），
    /// 连接 A `BEGIN IMMEDIATE` 持有写锁，线程 B 调 `with_immediate_tx`，断言
    /// B 在退避重试后成功（而非立刻 SQLITE_BUSY 失败）。
    ///
    /// 可行性：Windows 上 SQLite 用 `LockFileEx`（按文件句柄锁定），同进程两个
    /// 连接是不同句柄，写锁会真实冲突 → B 的首次 BEGIN 必然 busy。时序上 A 持锁
    /// 直到 B 置 `started` 标志后再额外持 `HOLD_AFTER_START_MS`，保证 B 的首次
    /// BEGIN 发生在 A 持锁窗口内；B 不可能在 A COMMIT 前拿到写锁，因此
    /// `elapsed >= HOLD_AFTER_START_MS` 是确定性的重试证据（而非立刻失败）。
    #[test]
    fn test_with_immediate_tx_retries_past_wal_write_contention() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::thread;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("contend.db");

        // 连接 A —— 模拟前端 plugin-sql 写者（同进程、独立句柄、瞬态持写锁）。
        let conn_a = Connection::open(&db_path).expect("open A");
        conn_a
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=0; \
                 CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);",
            )
            .expect("A init");
        conn_a.execute_batch("BEGIN IMMEDIATE;").expect("A begin");
        conn_a
            .execute("INSERT INTO t (v) VALUES ('from-a')", [])
            .expect("A write");

        let b_started = Arc::new(AtomicBool::new(false));
        let started_flag = b_started.clone();
        let hold_after_start_ms: u64 = 80;

        // 连接 B —— 模拟 anima 独立连接（with_immediate_tx 的调用方）。
        let handle = thread::spawn(move || {
            let conn_b = Connection::open(&db_path).expect("open B");
            conn_b
                .execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=0;")
                .expect("B init");
            // A 据此知道 B 即将发起首次 BEGIN，此时仍持有写锁。
            started_flag.store(true, Ordering::SeqCst);
            let start = Instant::now();
            let r = with_immediate_tx(&conn_b, |tx| {
                tx.execute("INSERT INTO t (v) VALUES ('from-b')", [])?;
                Ok(())
            });
            (r, start.elapsed())
        });

        // A 继续持锁 HOLD_AFTER_START_MS，确保 B 的首次 BEGIN 撞上 SQLITE_BUSY。
        while !b_started.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(hold_after_start_ms));
        conn_a.execute_batch("COMMIT;").expect("A commit");

        let (result, elapsed) = handle.join().expect("B thread");
        assert!(
            result.is_ok(),
            "B 应在退避重试后成功而非立刻失败: {:?}",
            result.err()
        );
        assert!(
            elapsed >= Duration::from_millis(hold_after_start_ms),
            "B 不可能在 A 释放写锁前提交成功 (elapsed {elapsed:?} < hold_after_start {hold_after_start_ms}ms)"
        );

        // B 的行必须已提交。
        let n: i64 = conn_a
            .query_row("SELECT COUNT(*) FROM t WHERE v='from-b'", [], |r| r.get(0))
            .expect("count");
        assert_eq!(n, 1, "B 的写入必须落库");
    }

    fn table_cols(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }
}
