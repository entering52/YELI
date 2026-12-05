//! 删除失败的留痕。这类调用拿不到返回值不等于"没影响"：调用方随后仍按"已删除"继续走，
//! 后果是**索引/上层状态说删掉了、磁盘上却还在**，而这条线在此之前没有任何可见信号。
use std::path::Path;

/// 删一个文件；失败只留痕、不改控制流（调用方本来就按删除成功往下走）。
/// `ctx` 要指得到那次状态变更，日志才不至于只剩"删除失败"。
/// ⚠️ `pub` 而非 `pub(crate)`：app 壳（`src/rpc/system.rs` 的 ClearAllData）也要用它 ⇒ 跨 crate 只有一个实现
/// （§7.220：那条流程的注释写着"失败仅日志"，而 `let _ =` 两个都不做）。
pub fn remove_file_logged(path: &Path, ctx: &'static str) {
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(target: "FsDiscard", "{ctx}删除失败，而调用方按已删除继续: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 这条留痕存在的全部理由就是"删不掉时要有声音" ⇒ 没声音就等于回到改之前的静默。
    #[test]
    fn failed_delete_emits_a_line_with_the_reason() {
        let missing = std::path::Path::new("yeli-fsdiscard-no-such-dir").join("seg.jsonl");
        let out = crate::test_support::captured_tracing(|| {
            remove_file_logged(&missing, "线程级联删除 rollout 段")
        });
        assert!(
            out.contains("线程级联删除 rollout 段删除失败，而调用方按已删除继续"),
            "删不掉却没留痕 ⇒ 调用方仍按已删除往下走:\n{out}"
        );
        assert!(
            out.contains("FsDiscard"),
            "留痕没带 target ⇒ 按 target 过滤读不到:\n{out}"
        );
        // ⚠️ 刻意不断底层文案：io::Error 的 Display 在 Windows 上是本地化的（本机 zh-CN ⇒
        //   "系统找不到指定的路径"），照 Unix 文案断会红得不相关。
    }

    /// 反面对照：删成功时不许留痕（否则这条 warn 会变成噪音，把真失败淹掉）。
    #[test]
    fn successful_delete_stays_silent() {
        let dir = std::env::temp_dir().join(format!("yeli-fsdiscard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("gone.txt");
        std::fs::write(&f, b"x").unwrap();
        let out = crate::test_support::captured_tracing(|| remove_file_logged(&f, "夹具"));
        std::fs::remove_dir_all(&dir).expect("夹具清理");
        assert!(
            !out.contains("删除失败"),
            "成功路径也留痕 ⇒ 日志会把真失败淹掉:\n{out}"
        );
    }
}
