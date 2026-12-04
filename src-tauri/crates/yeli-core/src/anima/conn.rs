//! Anima 库连接的**唯一**打开入口：打开 + PRAGMA + 验证可写，三步绑定在一起。
//!
//! 为什么需要这一格（2026-10-23 真机故障）：`Connection::open` 返回 `Ok` **不代表**
//! 这条连接能写。WAL 模式下写事务要走 `-wal` 那一侧，而 Windows VFS 在 `-wal` 的
//! 读写打开失败时（上一个进程刚被杀、句柄尚未释放，或文件被临时占住）会**静默退回
//! 只读**，并把 `SQLITE_OPEN_READONLY` 写进出参；SQLite 据此把 `pWal->readOnly`
//! 锁死在这条连接上。此后一切"看起来正常"：
//!
//! - 主库句柄仍是读写 ⇒ `sqlite3_db_readonly()` 返回 **0**；
//! - `PRAGMA journal_mode` 仍回 `wal`（文件头就是这么记的）；
//! - `init_tables` 全是 `IF NOT EXISTS` 与纯读，**一次都不写盘** ⇒ 迁移不报错；
//!
//! 于是启动全程无一处异常，直到第一次真写才冒出 `attempt to write a readonly
//! database`（**纯 code 8**，不是 264/520/1032 那些扩展码），而同一进程里前端
//! plugin-sql 池、`chat_history` 等其它连接一切正常 —— 现场日志里那 84 条
//! `record_activity 没落库` / `联想边写入失败` / `事实记忆写入失败` 就是这个形状。
//!
//! 降级标志是**每连接**锁死的，改不回来，只能丢掉重开；所以这里用
//! `BEGIN IMMEDIATE … ROLLBACK`（无副作用）在打开时就验证，失败即重开。

use rusqlite::Connection;
use std::path::Path;

/// Anima 长连接的 PRAGMA 组合：WAL（与前端 plugin-sql 池共用同一 WAL 文件）+
/// 5s 让行预算 + 外键 + `synchronous=NORMAL`（WAL 下的安全/性能平衡点）。
///
/// 集中成常量是为了让 [`open_writable`] 成为唯一入口 —— 打开与 PRAGMA 必须成对，
/// 否则"验证可写"验的就不是实际使用中的那条连接。
pub const ANIMA_PRAGMAS: &str = "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; \
     PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;";

/// [`open_writable`] 的重开次数。取 6 是因为退避总和约 1.2s：文件句柄被上一个
/// 刚退出的进程占住时，Windows 通常在这个量级内释放；再久就不是"等一下能好"的故障了。
const OPEN_WRITABLE_ATTEMPTS: u32 = 6;

/// 打开一条**确认可写**的库连接。
///
/// 失败 ⇒ `Err` 带库路径、最后一次的 OS/SQLite 原因与"已重开 N 次"，
/// **绝不**把一条静默只读的连接交给调用方（那正是本次故障的成因）。
pub fn open_writable(path: &Path, pragmas: &str) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            // 建不出来只是次要原因：主因留给下面 open 自己报，两条都留痕不互相顶替。
            tracing::warn!(target: "AnimaDb", "数据目录建不出来：{e}（稍后 open 的报错才是主因）");
        }
    }
    let mut last = String::from("未尝试");
    for attempt in 0..OPEN_WRITABLE_ATTEMPTS {
        if attempt > 0 {
            // 40/80/160/320/640ms ⇒ 总预算约 1.2s，够等上一个进程松开文件句柄。
            std::thread::sleep(std::time::Duration::from_millis(40u64 << attempt.min(5)));
        }
        let conn = match Connection::open(path) {
            Ok(c) => c,
            Err(e) => {
                last = format!("库打不开 {}：{e}", path.display());
                continue;
            }
        };
        if let Err(e) = conn.execute_batch(pragmas) {
            last = format!("PRAGMA 没设上 {}：{e}", path.display());
            continue;
        }
        match write_probe(&conn) {
            Ok(()) => return Ok(conn),
            // SQLITE_BUSY 说明"想写但被别的写者占着"，不是只读降级 ⇒ 连接可用。
            Err(e) if crate::anima::db::is_busy(&e) => return Ok(conn),
            Err(e) => {
                if attempt + 1 == OPEN_WRITABLE_ATTEMPTS {
                    diag_write_state(&conn, "打开可写连接失败现场");
                }
                last = format!("连接被降级成只读 {}：{e}", path.display());
            }
        }
    }
    Err(format!(
        "{last}（已重开 {OPEN_WRITABLE_ATTEMPTS} 次仍不行；库或目录的写权限需要人工处理）"
    ))
}

/// 无副作用写能力探测：`BEGIN IMMEDIATE` 拿到写锁即证明可写，立刻 `ROLLBACK` 不留痕。
///
/// 不用 `PRAGMA query_only`（只反映连接自己的开关，不反映 WAL 侧被降级），
/// 也不用 `sqlite3_db_readonly`（只看主库句柄，正是这次故障里"说 0 却写不进"的那一格）。
fn write_probe(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
}

/// 只读故障现场留痕：把"这条连接到底还能不能写"以及它指向哪个文件一次打全。
///
/// 三类完全不同的故障对外都只报 `attempt to write a readonly database`：
/// ①库文件被换掉（`SQLITE_READONLY_DBMOVED`）②WAL 共享内存锁丢了
/// （`SQLITE_READONLY_CANTLOCK`）③权限被拒/`-wal` 侧被降级。`sqlite3_db_readonly`
/// 回答"主库句柄是不是只读"，`BEGIN IMMEDIATE; ROLLBACK;` 回答"实际能不能写"，
/// 再加 `-wal`/`-shm` 的句柄与目录建文件探测，四者对齐才能把原因分开 ——
/// 只报一句"只读"是分不出来的。
pub fn diag_write_state(conn: &Connection, tag: &str) {
    let journal: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap_or_else(|e| format!("<{e}>"));
    let query_only: i64 = conn
        .query_row("PRAGMA query_only;", [], |r| r.get(0))
        .unwrap_or(-1);
    let busy_ms: i64 = crate::anima::db::current_busy_timeout_ms(conn).unwrap_or(-1);
    let file: String = conn
        .query_row("PRAGMA database_list;", [], |r| r.get(2))
        .unwrap_or_else(|e| format!("<{e}>"));
    // SAFETY: handle() 的句柄在本函数调用期间由 conn 持有，不会失效。
    let readonly =
        unsafe { rusqlite::ffi::sqlite3_db_readonly(conn.handle(), b"main\0".as_ptr().cast()) };
    let probe = match write_probe(conn) {
        Ok(()) => "可写".to_string(),
        Err(e) => {
            let ext = match &e {
                rusqlite::Error::SqliteFailure(f, _) => f.extended_code,
                _ => -1,
            };
            format!("只读(extended_code={ext}, {e})")
        }
    };
    let dir = Path::new(&file)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let try_rw = |p: &Path| -> String {
        if !p.exists() {
            return "不存在".into();
        }
        match std::fs::OpenOptions::new().read(true).write(true).open(p) {
            Ok(_) => "可读写".into(),
            Err(e) => format!("失败({e})"),
        }
    };
    let wal = try_rw(&dir.join("yeli.db-wal"));
    let shm = try_rw(&dir.join("yeli.db-shm"));
    let dir_probe = {
        let t = dir.join("_diag_probe.tmp");
        match std::fs::write(&t, b"x") {
            Ok(()) => {
                // 探测文件清理是尽力而为，但失败不能静默：残留会污染下一次诊断。
                if let Err(e) = std::fs::remove_file(&t) {
                    tracing::warn!(
                        target: "AnimaDb",
                        "[{tag}] 清理写探测文件失败 {}: {e}",
                        t.display()
                    );
                }
                "可建文件".to_string()
            }
            Err(e) => format!("建不了({e})"),
        }
    };
    tracing::warn!(
        target: "AnimaDb",
        "[{tag}] sqlite3_db_readonly={readonly}(-1=查询出错,0=读写,1=只读) journal={journal} query_only={query_only} busy_timeout={busy_ms}ms 写探测={probe} -wal={wal} -shm={shm} 目录={dir_probe} file={file}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正常路径：全新路径能开出可写连接，并且**真的能写进去**（只断"open 返回 Ok"
    /// 没有鉴别力 —— 2026-10-23 那次故障里 open 一直是 Ok）。
    /// `init_tables` 后直接写一行心境日志（原用活动小时种子行做 UPDATE，该表已由迁移 v22 DROP）。
    #[test]
    fn open_writable_returns_a_connection_that_can_write() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("data").join("yeli.db");
        let conn = open_writable(&path, ANIMA_PRAGMAS).expect("可写路径应当开得出来");
        crate::anima::db::init_tables(&conn).expect("init_tables");
        let changed = conn
            .execute(
                "INSERT INTO anima_mood_log (ts, valence, arousal, trigger) VALUES (1, 0.0, 0.0, 't')",
                [],
            )
            .expect("写必须成功");
        assert_eq!(changed, 1, "写入必须落到行上");
        // 再来一次写事务：证明返回的连接不只是能 UPDATE，连 BEGIN IMMEDIATE 都开得起来。
        conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
            .expect("返回的连接必须能开写事务");
    }

    /// 故障路径：**绝不允许**返回一条"看着正常、其实写不进"的连接。
    /// 夹具用一个当父目录用的普通文件（不需要特权，也不碰真库）⇒ 每次都打不开，
    /// 于是这条用例钉的是出口契约：Err 里带库路径与"已重开"，
    /// 而不是把 6 次失败咽下去给一条只读连接。
    #[test]
    fn open_writable_never_returns_a_silently_readonly_connection() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not-a-dir").expect("夹具文件");
        let path = blocker.join("yeli.db");

        let err = match open_writable(&path, ANIMA_PRAGMAS) {
            Ok(_) => panic!("打不开的路径必须报错，不能给一条静默只读的连接"),
            Err(e) => e,
        };
        assert!(
            err.contains("yeli.db"),
            "原因里没有库路径 ⇒ 排障要猜是哪个库：{err}"
        );
        assert!(
            err.contains("重开"),
            "没说清已经重试过 ⇒ 下一句会被读成\"偶发\"：{err}"
        );
    }
}
