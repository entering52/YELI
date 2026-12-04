//! 「库打不开」是**故障**，「库里没有数据」不是 ⇒ 两者不许在同一个 `None` / 空集合里汇合。
//!
//! 为什么需要这一格（第二百零四批，账本 §7.224）：`data/yeli.db` 打不开时，四处
//! `Connection::open(..).ok()?` 与两处 `let Ok(conn) = Connection::open(..) else {` 会让
//! 聊天历史、压缩段、媒体任务、归档计数**各自返回空值**，而空值在 UI 上正是"没有记录"的样子
//! ⇒ 用户看到的是"历史被清了"，真实原因（目录权限、磁盘满、文件被锁）一条都没留下。
//! 这里把"打开"这一步收口成两个出口：带原因的 `Result`（调用方能往上报就走这条），
//! 以及**就地留痕**的 `Option`（调用方只能降级时用它 —— 降级值仍进日志，不再静默）。
use rusqlite::Connection;
use std::path::Path;
use tauri::Manager;

/// 打开连接。失败 ⇒ `Err` 带着**上下文、路径与 OS 原因**，并且这一句已经进日志层。
///
/// 父目录缺失时先兜底创建（全新安装 / 测试环境的首个访问者）；建不出来只是次要原因，
/// 主因留给 `Connection::open` 自己报 —— 所以两条都留痕，不互相顶替。
pub fn open_db_logged(path: &Path, ctx: &'static str) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            tracing::warn!(target: "DbOpen", "{ctx}数据目录建不出来：{e}（稍后 open 的报错才是主因）");
        }
    }
    Connection::open(path).map_err(|e| {
        let reason = format!("{ctx}库打不开 {}：{e}", path.display());
        tracing::warn!(target: "DbOpen", "{reason} ⇒ 这条流程接下来给出的是**降级值**，不是\"查无数据\"");
        reason
    })
}

/// 同上，但调用方**没有**错误通道可返回（它只能返回 `Option` / 空集合）时的出口。
/// 返回 `None` 表示"这次没做成"，而"为什么"已经由 `open_db_logged` 落到日志层。
pub fn open_db_or_none(path: &Path, ctx: &'static str) -> Option<Connection> {
    match open_db_logged(path, ctx) {
        Ok(conn) => Some(conn),
        Err(_) => None,
    }
}

/// 数据目录解析失败也要有声音（第二百零五批）：它是"库打不开"的**上一环**，
/// 而今天七处调用点把它变成空列表 / `None` ⇒ 与"目录里真没数据"在日志里长得一模一样
/// （`chat_history.rs:344` 那条注释自己就写着这件事是问题）。
/// ⚠️ 刻意返回 `Option` 而不是 `Result`：本仓**没有**一条把 `app_data_dir` 失败上报到边界的路，
/// 造一条就是改 IPC 语义（那是第二百零〇批已经裁过"不擅改"的那一格）。
pub fn app_data_dir_logged<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    ctx: &'static str,
) -> Option<std::path::PathBuf> {
    match app.path().app_data_dir() {
        Ok(dir) => Some(dir),
        Err(e) => note_dir_error(ctx, e.to_string()),
    }
}

/// 上面那个 `Err` 分支单独成一个函数：`tauri::Error` 在测试里没法凭构造拿到，
/// 而这一格的判据要盯的是"**留痕到底有没有写进日志层**"（#48 那一课的口径），不是 tauri 的解析行为。
fn note_dir_error(ctx: &'static str, err: String) -> Option<std::path::PathBuf> {
    tracing::warn!(target: "DbOpen", "{ctx}拿不到 app_data_dir：{err} ⇒ 后面给的是降级值");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个**当父目录用的普通文件** ⇒ `Connection::open` 必失败（不需要特权，也不用删真库）。
    /// 夹具用 `tempfile::TempDir`（drop 自动清理）⇒ 不写 `remove_dir_all(...).ok()`
    /// 那种"把清理的失败丢掉"的写法：它自己就会落进本仓那把静默写入锚的 `fs-remove` 面里。
    fn blocked_path(dir: &std::path::Path) -> std::path::PathBuf {
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not-a-dir").expect("夹具文件");
        blocker.join("yeli.db")
    }

    /// 这条用例钉的是**可观察终态**：返回值带原因 **且** 日志层真收到一句。
    /// 只断返回值挡不住"算好了文案但没人写日志"（第一百四十九批 #48 的实际缺陷形状）。
    #[test]
    fn open_failure_returns_the_reason_and_leaves_a_log_line() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let bad = blocked_path(dir.path());
        let mut reason = String::new();
        let out =
            crate::test_support::captured_tracing(|| match open_db_logged(&bad, "聊天记录") {
                Ok(_) => panic!("夹具路径的父目录是普通文件，应当打不开"),
                Err(r) => reason = r,
            });
        assert!(
            reason.contains("聊天记录"),
            "原因里没有上下文 ⇒ 分不清是哪条流程：{reason}"
        );
        assert!(
            reason.contains("yeli.db"),
            "原因里没有路径 ⇒ 排障要猜是哪个库：{reason}"
        );
        assert!(
            reason.len() > "聊天记录库打不开 ：".len() + 8,
            "只有上下文没有 OS 原因 ⇒ 等于没说：{reason}"
        );
        assert!(
            out.contains("降级值") || out.contains("查无数据"),
            "留痕没写清\"这不是没有数据\" ⇒ 下一句就会被读成空库：\n{out}"
        );
        assert!(
            out.contains("聊天记录"),
            "日志层收到的那一句丢了上下文：\n{out}"
        );
    }

    /// 反面对照：打得开时**不许**留痕 ⇒ 否则这一族会变成把真故障淹掉的噪音。
    /// `data/` 子目录此刻还不存在 ⇒ 顺带钉"兜底建目录"这条路径本身是安静的。
    #[test]
    fn successful_open_returns_connection_and_stays_silent() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let good = dir.path().join("data").join("yeli.db");
        let out = crate::test_support::captured_tracing(|| {
            let _c = open_db_logged(&good, "媒体任务").expect("可写路径应当打得开");
        });
        assert!(
            !out.contains("库打不开"),
            "成功路径也留痕 ⇒ 真故障会被淹掉：\n{out}"
        );
        assert!(
            !out.contains("建不出来"),
            "兜底 mkdir 失败感被误报：\n{out}"
        );
    }

    /// `Option` 出口也要有声音：它只告诉调用方"这次没做成"，不替它掩盖原因。
    #[test]
    fn option_flavor_logs_before_it_returns_none() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let bad = blocked_path(dir.path());
        let mut opened = true;
        let out = crate::test_support::captured_tracing(|| {
            opened = open_db_or_none(&bad, "归档计数").is_some();
        });
        assert!(!opened, "打不开时 Option 出口必须给 None");
        assert!(
            out.contains("归档计数") && out.contains("库打不开"),
            "Option 出口静默返回 ⇒ 这一格与改之前没有区别：\n{out}"
        );
    }

    /// 数据目录解析失败的那条分支（第二百零五批）：断的是**日志层收到了一句带原因的话**，
    /// 而不是"函数返回了 None"（后者改之前也成立 ⇒ 没有鉴别力）。
    #[test]
    fn unresolved_data_dir_leaves_a_log_line_with_the_reason() {
        let mut got = Some(std::path::PathBuf::from("占位"));
        let out = crate::test_support::captured_tracing(|| {
            got = note_dir_error("聊天记录", "APPDATA 指向了一个不存在的卷".into());
        });
        assert!(got.is_none(), "解析失败必须给 None（调用方按降级值继续）");
        assert!(
            out.contains("聊天记录") && out.contains("不存在的卷"),
            "留痕里既没有流程上下文也没有原因 ⇒ \"拿不到目录\"仍会与\"没有数据\"同形：\n{out}"
        );
        assert!(out.contains("降级值"), "留痕没写清这不是查无数据：\n{out}");
    }
}
