//! L2 基础服务层 — 错误类型定义
//! 职责: 全局错误类型; 序列化错误载荷
//! 规则: R2.4, R8.6.4

use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("LLM 请求失败: {0}")]
    Llm(String),
    #[error("配置错误: {0}")]
    Config(String),
    #[error("数据库错误: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("序列化错误: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("内部错误: {0}")]
    Internal(String),
}

#[derive(Debug, Serialize)]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    /// 服务器端的详细上下文（"在服务器端记录详细上下文"这条要求的落点）。`#[serde(skip)]` ⇒
    /// **不进 wire**：前端拿到的仍是脱敏后的三件套（R2.2.3 不变），而这句带的是 `AppError` 的
    /// Display 原文（`"数据库错误: <rusqlite 的原因>"`）。没有这个字段，细节在 `to_payload()`
    /// 那一刻就永久消失 —— 臂上的 `_` 只是不把它写进 `message`，`self.to_string()` 仍然带着原因。
    /// ⚠️ 第一百四十九批起它有**两个**读者：`src/ipc_error_log.rs` 那个边界（只挂在 `rpc_handler`
    /// 一条路上）与 `to_payload()` 自己落的那条 warn（覆盖不走边界的直接命令）。所以字段本身仍然
    /// 必须带着原因过边界 —— 边界那句是 error 级并会广播摘要，少了它排障就只能翻文件。
    /// 所以 `to_payload()` 之外的构造点要么给 `Some(细节)` 要么显式 `None`。**这句话只对穷举字面量
    /// 的构造点成立**（本仓今天的 `ErrorPayload { … }` 都是这种写法）：`..base` 结构体更新语法、
    /// 或构造完再来一句 `p.detail = None`，编译器都不响 ⇒ 那两种绕法要挡是靠门禁，不是靠类型
    /// （评审批次 101 的 m4：上一版把这里写成"新增构造点必须回答"，把"字面量构造"的强度安到了
    /// "所有构造方式"头上）。
    #[serde(skip)]
    pub detail: Option<String>,
}

impl AppError {
    pub fn to_payload(&self) -> ErrorPayload {
        let (code, message, retryable) = match self {
            AppError::Llm(_) => ("LLM_ERROR", "AI 服务响应异常，请稍后重试".into(), true),
            AppError::Config(_) => ("CONFIG_ERROR", "配置错误".into(), false),
            AppError::Db(_) => ("DB_ERROR", "数据读写异常".into(), false),
            AppError::Io(_) => ("IO_ERROR", "文件系统操作失败".into(), false),
            AppError::Serde(_) => ("INTERNAL_ERROR", "内部处理错误".into(), false),
            AppError::Internal(_) => ("INTERNAL_ERROR", "内部处理错误".into(), false),
        };
        // Display 走的是 `#[error("…: {0}")]` ⇒ 即使上面的臂用 `_` 绑，原因仍然在这句里。
        let detail = self.to_string();
        // 第一百四十九批（#48）：**这一行是整条 IPC 面上原因的最后一次可见机会**。
        // `detail` 是 `#[serde(skip)]` 上不了 wire，而它唯一的读者是 `src/ipc_error_log.rs` 那个边界，
        // 那个边界只挂在 `rpc_handler` 一条路上 ⇒ 直接注册的 `#[tauri::command]`（`anima` 全家 +
        // `relations` + `graph` 等）走到这里就没有任何人再读它。以前这里什么都不写，
        // "服务器端记录详细上下文"那条要求对那批命令就是空的。
        // ⚠️ 第一百五十批改口径、第一百五十一批按评审批 B-150-2 再改一次：这个转换点是**通用错误映射**，
        // 消费方**既有 IPC 命令体里的，也有非 IPC 的**（`ai_chat/tools/config_tool.rs` 那条 LLM 工具路径
        // 就不上 IPC wire）⇒ 文案不能写"IPC 失败"（归因会把人送到错的那条链上）。
        // 逐处清单与计数口径见账本 §7.162 及本批纠正（§7.168）—— **这里不写条数**：注释里的数是第二份
        // 真相，它必然会漂（批 113 决定、批 115 漂、批 116 删；第一百五十七批的返工又踩了同一族）。
        // 代价明写：`rpc_handler` 那条路现在**双记**（转换处一条 warn + 边界一条 error）；
        // 选"双记"不选"丢原因"，因为丢是直接违反要求，而多一行日志只在失败路径上付。
        tracing::warn!(
            target: "ErrorMapped",
            "错误已按通用文案返回（code={code}）：{}",
            crate::redact_log_message(&detail)
        );
        ErrorPayload {
            code: code.into(),
            message,
            retryable,
            detail: Some(detail),
        }
    }
}

impl From<AppError> for ErrorPayload {
    fn from(e: AppError) -> Self {
        e.to_payload()
    }
}

impl From<std::io::Error> for ErrorPayload {
    fn from(e: std::io::Error) -> Self {
        AppError::Io(e).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `to_payload` 的契约是"**码 + 一句通用文案**"：内部消息（路径、SQL、上游响应体、
    /// 门禁原因）一律不外传——`ErrorPayload.message` 是直接进 UI 横幅的东西，而生产代码里
    /// `AppError::Config(format!(…))` 写的**全是**带内部细节的中文句子。
    /// 这条契约此前没有任何测试（本文件 59 行、零 `#[cfg(test)]`），而 `error.rs` 的
    /// `#[error("…: {0}")]` 展示串**恰好就是**内部文案 ⇒ 有人把 `e.to_string()` 当消息发出去
    /// 就等于把凭据路径写进前端，而编译器不会响。
    #[test]
    fn to_payload_never_leaks_the_internal_message() {
        let cases: Vec<(AppError, &str)> = vec![
            (
                AppError::Llm("上游 401: Bearer sk-LEAKKEY".into()),
                "LLM_ERROR",
            ),
            (
                AppError::Config("拒绝删除 yeli_rust.json：文件名门禁".into()),
                "CONFIG_ERROR",
            ),
            (
                AppError::Db(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::DatabaseBusy,
                        extended_code: 5,
                    },
                    Some("no such table: secrets".into()),
                )),
                "DB_ERROR",
            ),
            (
                AppError::Io(std::io::Error::other(
                    "C:\\Users\\someone\\yeli_rust.json 打不开",
                )),
                "IO_ERROR",
            ),
            (
                AppError::Serde(serde_json::from_str::<serde_json::Value>("{").unwrap_err()),
                "INTERNAL_ERROR",
            ),
            (
                AppError::Internal("内部: token=abc123".into()),
                "INTERNAL_ERROR",
            ),
        ];
        for (err, code) in cases {
            let p = err.to_payload();
            assert_eq!(p.code, code, "{} 的码漂了（Display={}）", code, err);
            for needle in [
                "LEAKKEY",
                "门禁",
                "secrets",
                "someone",
                "abc123",
                "yeli_rust",
            ] {
                assert!(
                    !p.message.contains(needle),
                    "{} 的对外文案泄漏内部细节: {}",
                    p.code,
                    p.message
                );
            }
        }
    }

    /// 降级态专用码 `CONFIG_UNAVAILABLE` 与通用 `CONFIG_ERROR` **必须是两个码**。
    /// 2026-09-11 拆分过一次的原始原因：前端据 `CONFIG_UNAVAILABLE` 走"降级横幅 + 默认值"，
    /// 一旦 `AppError::Config`（路径门禁、参数非法、写盘失败）也映射到它，删除背景文件被门禁
    /// 拒绝就会显示成"ConfigManager 初始化失败"并**吞掉真实原因**。语义要分开这件事此前只写在
    /// 注释里（`rpc.rs:341`「勿再合并」、`src/api/rpc.ts:14`「不得据此降级」），此处第一次有东西守着。
    #[test]
    fn degraded_code_is_distinct_from_generic_config_error() {
        assert_eq!(
            AppError::Config("x".into()).to_payload().code,
            "CONFIG_ERROR"
        );
        assert_ne!(
            AppError::Config("x".into()).to_payload().code,
            "CONFIG_UNAVAILABLE",
            "通用配置错误绝不能复用降级专用码"
        );
        // 只有 LLM 那条是可重试的：前端 RpcErrorPayload 声明了 retryable 但目前**没有任何读者**
        // （见 wiki/10 的记法），所以这张表就是它的唯一真相，改动要连带想清楚谁会消费。
        assert!(AppError::Llm("x".into()).to_payload().retryable);
        assert!(!AppError::Config("x".into()).to_payload().retryable);
    }

    /// #48 的牙：`detail` 唯一的读者是 `rpc_handler` 那个边界，而**直接注册的 `#[tauri::command]`
    /// 不走它** ⇒ 那批命令的原因此前既不上 wire 也不落日志。这条断言看的是"日志通道收到了什么"，
    /// 不是"函数算出了什么"（同族先例：`ipc_error_log.rs` 的 M3 —— 只断返回值挡不住"算好了没写"）。
    /// ⇒ 删掉 `to_payload()` 里那行 `tracing::warn!` 或把它换成 `debug!` 之外的静默写法，这条单独红。
    #[test]
    fn to_payload_logs_the_reason_the_wire_cannot_carry() {
        let mut wire = String::new();
        let out = crate::test_support::captured_tracing(|| {
            let p = AppError::Internal("写 memory 失败: row=42".into()).to_payload();
            wire = serde_json::to_string(&p).unwrap();
        });
        assert!(out.contains("row=42"), "原因没进日志层：{out}");
        assert!(
            out.contains("INTERNAL_ERROR"),
            "日志行没带内部码（归因会断）：{out}"
        );
        // 级别也要钉住（第一百五十批补）：只断"日志层收到了原因"挡不住"把 warn 降成 debug/info"
        // —— 那档在 `yeli_core=debug` 下照样可见，但用户把 `RUST_LOG` 收窄到 info 时原因就又消失了，
        // 与"绝不静默吞掉错误"的意图相悖。评审 b149r 的任务里点名的正是这一格。
        assert!(
            out.contains("WARN"),
            "留痕级别漂了（降级到 debug/info 会在默认过滤器收窄时重新隐身）：{out}"
        );
        assert!(wire.contains("INTERNAL_ERROR"), "wire 里的码丢了：{wire}");
        assert!(
            !wire.contains("row=42"),
            "内部原因泄进了 wire（R2.2.3）：{wire}"
        );
    }

    /// 同一格的另一半：落盘那一行带着原因，但凭据形状必须先被 `redact_log_message` 吃掉
    /// （分工写在 `lib.rs`：文件层用"仅脱敏不截断"那把，广播层根本不带 detail）。
    #[test]
    fn to_payload_redacts_credential_shapes_in_the_log() {
        let out = crate::test_support::captured_tracing(|| {
            let _ = AppError::Llm("上游 401，key=sk-liveabcd1234efgh".into()).to_payload();
        });
        assert!(out.contains("***REDACTED***"), "日志层没做脱敏：{out}");
        assert!(
            !out.contains("sk-liveabcd1234efgh"),
            "原始凭据进了日志文件：{out}"
        );
    }
}
