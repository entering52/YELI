//! L2 基础服务层 — 媒体生成任务台账的独立迁移版本总线
//! 职责: `media_tasks` 表的版本化迁移，与 `anima_schema_migrations`（记忆系统的版本
//!       总线）完全解耦。
//!
//! 背景（2026-12-02 拆分）：`media_tasks` 此前的建表语句混在 `anima::db::migrate_v16`
//! 里，跟记忆系统共用同一条 `anima_schema_migrations` 版本序列——而 `media_tasks`
//! 本身刻意**不带 `anima_` 前缀**（见下方 `migrate_media_v1` 文档：它不是记忆数据，
//! 不该被 `memory_erase`/`repository::clear_all` 连带清掉）。概念上互不相关的两件事
//! 共用一条版本号总线，纯粹是历史耦合，不是设计意图，故拆成本文件独立维护。

use rusqlite::Connection;

use crate::anima::db::with_immediate_tx;

/// Latest media schema version. Increment this when adding new media migrations.
const CURRENT_VERSION: i32 = 1;

/// 初始化媒体任务表：建独立的迁移记账表，再跑任何未应用的媒体迁移。
///
/// 调用约定：必须与 `anima::db::init_tables` 在**同一个 app 启动阶段、同一条连接**上
/// 调用（见 `AnimaState::new`）——`media/video.rs` 打开的是 `yeli.db` 上的另一条独立
/// rusqlite 连接（不经过 `AnimaState.conn`），完全依赖这里先把表建好（WAL 下跨连接
/// 可见）。单测同理：任何需要 `media_tasks` 真实存在的测试都必须调用本函数，不要手写
/// 一份 DDL 副本（副本不会跟着迁移走，测过了也是假的）。
pub fn init_media_tables(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS media_schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    // 与 anima::db::init_tables 同样的快速路径：MAX(version) 来自未来版本就不回迁。
    let max_version: i32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM media_schema_migrations",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if max_version > CURRENT_VERSION {
        return Ok(());
    }

    if !migration_applied(conn, 1)? {
        migrate_media_v1(conn)?;
    }

    Ok(())
}

/// Whether a specific media migration version row exists.
fn migration_applied(conn: &Connection, version: i32) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM media_schema_migrations WHERE version = ?1)",
        rusqlite::params![version],
        |row| row.get(0),
    )
}

/// v1：媒体生成任务台账（`media_tasks`）。
///
/// 为什么需要表而不是只在内存里挂着：视频是**分钟级**任务，而桌宠 app 会被关掉。
/// Hermes 官方与社区样本都没有跨会话 job store，进程一死任务就丢（设计稿 §2 必须规避）。
/// 有了这张表，冷启动时能把 `queued/running` 且未超总超时的任务重新挂上轮询（验收 C2c），
/// 完成后照走 NotificationDrainer 回注一个汇报回合。
///
/// ⚠️ 刻意**不带 `anima_` 前缀**：它不是记忆数据，不该被 `memory_erase` /
/// `repository::clear_all`（硬编码 anima_* 表名清单）连带清掉 —— 台账一删，
/// `app_data/media/` 里的产物文件就成了无人认领的孤儿，既找不到也删不掉。
/// 用户要真正清空生成物，需要的是「删台账 + 删 bucket」这一步独立操作。
///
/// 2026-12-02 从 `anima::db::migrate_v16` 原样搬来（DDL 逐字未改，仅版本记账换了
/// 总线）。**对已经跑过旧版 `migrate_v16` 的历史库是幂等的**——`CREATE TABLE IF NOT
/// EXISTS` 在表已存在时直接跳过，这里只是补一条「v1 已应用」的记账行到新总线，不会
/// 二次建表、不会清空旧数据（见 `test_migrate_media_v1_is_idempotent_on_pre_existing_table`，
/// 这是真实升级路径，不是假设）。
fn migrate_media_v1(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS media_tasks (
                task_id            TEXT PRIMARY KEY,
                -- 对面返回的 id；Agnes 图像响应带非标准顶层 task_id（真机 V3），
                -- 视频侧字段未验证，所以两者都存而不做形状假设
                vendor_task_id     TEXT,
                capability         TEXT NOT NULL,
                model              TEXT NOT NULL,
                spec_id            TEXT NOT NULL,
                session_id         TEXT NOT NULL,
                prompt             TEXT NOT NULL,
                -- queued|running|done|failed|expired|cancelled（见 media::task::TaskStatus）
                status             TEXT NOT NULL,
                -- 0-100；NULL = 对面没给，UI 显示不确定态而不是假装 0%
                progress           INTEGER,
                transport_failures INTEGER NOT NULL DEFAULT 0,
                created_at         INTEGER NOT NULL,
                updated_at         INTEGER NOT NULL,
                -- 对面声明的资产到期时刻（仅记录；实现上一律当轮下载，不依赖它）
                expires_at         INTEGER,
                error              TEXT,
                -- JSON 数组：`sha256:<hex>` 引用列表。用 JSON 不用逗号串，
                -- 是为了以后引用格式变化时不需要重新设计分隔符
                asset_ids          TEXT NOT NULL DEFAULT '[]'
            );
            -- 冷启动恢复扫的就是这一条：非终态 + 按创建时间先到先得
            CREATE INDEX IF NOT EXISTS idx_media_tasks_status_created
                ON media_tasks(status, created_at);
            -- 会话内查「我这轮派发生成了什么」
            CREATE INDEX IF NOT EXISTS idx_media_tasks_session
                ON media_tasks(session_id, created_at);
            ",
        )?;
        if !migration_applied(tx, 1)? {
            tx.execute(
                "INSERT INTO media_schema_migrations (version, applied_at) VALUES (1, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_init_media_tables_fresh_creates_table_and_marks_version() {
        let conn = Connection::open_in_memory().unwrap();
        init_media_tables(&conn).unwrap();

        let table_exists: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='media_tasks'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(table_exists, 1, "全新库必须建出 media_tasks 表");

        let max_v: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM media_schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(max_v, CURRENT_VERSION);
    }

    #[test]
    fn test_init_media_tables_creates_both_indexes() {
        let conn = Connection::open_in_memory().unwrap();
        init_media_tables(&conn).unwrap();
        for idx in ["idx_media_tasks_status_created", "idx_media_tasks_session"] {
            let n: i32 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    rusqlite::params![idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "索引 {idx} 必须存在");
        }
    }

    /// 关键回归用例（用户要求重点覆盖的升级路径）：模拟「已经跑过旧版
    /// `anima::db::migrate_v16`」的历史库——`media_tasks` 表已经真实存在且有数据，
    /// 但 `media_schema_migrations`（本次新增的独立总线）还不存在。新的
    /// `init_media_tables` 必须：① 不二次创建/清空表，② 不丢已有数据，
    /// ③ 正确把新总线补到 v1。
    #[test]
    fn test_migrate_media_v1_is_idempotent_on_pre_existing_table() {
        let conn = Connection::open_in_memory().unwrap();
        // 手动还原「旧版 migrate_v16 已经跑过、本次新增的总线表还不存在」的现场。
        conn.execute_batch(
            "CREATE TABLE media_tasks (
                task_id TEXT PRIMARY KEY, vendor_task_id TEXT, capability TEXT NOT NULL,
                model TEXT NOT NULL, spec_id TEXT NOT NULL, session_id TEXT NOT NULL,
                prompt TEXT NOT NULL, status TEXT NOT NULL, progress INTEGER,
                transport_failures INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL, expires_at INTEGER, error TEXT,
                asset_ids TEXT NOT NULL DEFAULT '[]'
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO media_tasks
                (task_id, capability, model, spec_id, session_id, prompt, status, created_at, updated_at)
             VALUES ('old-task', 'text_to_video', 'm', 'agnes', 's', 'p', 'done', 1000, 1000)",
            [],
        )
        .unwrap();

        init_media_tables(&conn).unwrap();

        // 旧数据必须原样还在——不是被重建的空表。
        let (count, task_id): (i32, String) = conn
            .query_row(
                "SELECT COUNT(*), (SELECT task_id FROM media_tasks LIMIT 1) FROM media_tasks",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1, "历史库的旧数据不能被这次迁移清空或重建");
        assert_eq!(task_id, "old-task");

        // 新总线必须正确补账到 v1（即便表本身是旧的、不是这次新建的）。
        let max_v: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM media_schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            max_v, 1,
            "历史库补齐 media_schema_migrations 记账后，版本号必须是 1"
        );
    }

    #[test]
    fn test_init_media_tables_is_idempotent_across_two_calls() {
        let conn = Connection::open_in_memory().unwrap();
        init_media_tables(&conn).unwrap();
        init_media_tables(&conn).unwrap(); // 第二次跑不报错、不重复建表/索引
        let max_v: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM media_schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(max_v, CURRENT_VERSION);
    }
}
