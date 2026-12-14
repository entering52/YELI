// yeli-core — 夜璃 agent 核心（对齐 codex-rs core crate 定位）
// 分层：yeli-protocol（纯契约）→ 本 crate（agent 核心）→ yeli（Tauri app 壳）
//
// 职责：回合循环（session_loop）、工具循环（ai_chat/tool_loop）、委托编排
// （orchestrator/ProcessManager）、记忆灵魂（anima）、压缩（compaction）、
// 插件（plugins）、IM 网关（im）、A2A 服务（a2a）、命令执行运行时/PTY（exec_runtime）等
// 宿主无关的 agent 业务。Tauri AppHandle 作为宿主上下文传入（事件发射 +
// 状态容器），不持有窗口/webview 语义——app 壳（yeli crate）负责组装与 UI。
//
// 注：linker_messages allow 只对最终链接的 crate（app 壳 cdylib）生效，见 yeli/src/lib.rs。

pub mod a2a;
pub mod ai_chat;
pub mod anima;
pub mod chat_history;
pub mod chat_index;
pub mod config;
pub mod db_merge;
pub mod db_open;
// 具身行动层（CUA 电脑操作，docs/CUA电脑操作接入设计.md）：默认开启，
// 显式 embodiment.gui.enabled=false 时零 Win32 UIA/键鼠调用
pub mod dpapi;
pub mod embodiment;
pub mod error;
pub mod events;
pub mod exec_runtime;
pub mod fs_discard;
pub mod git_history;
pub mod im;
pub mod keyring;
// 媒体生成（文生图/图生图/多图合成/视频）——供应商差异收敛为数据，见 media/mod.rs
pub mod media;
// MCP 接入策略（命令校验 / 工具白名单 / 清单渲染）——自 config.rs 与 config_tool.rs 收拢
pub mod mcp_policy;
pub mod orchestrator;
pub mod plugins;
pub mod runtime;
pub mod session_loop;
pub mod shell;
pub mod token_counter;
// native-audio（sherpa-onnx STT/TTS）可选化：default 开启（app 壳行为不变）；
// `--no-default-features` 测试构建完全脱离该 native 静态库链路（0xC0000139 隔离）。
#[cfg(feature = "native-audio")]
pub mod audio_analysis;
#[cfg(feature = "native-audio")]
pub mod sherpa;
pub mod skill_evolution;
#[cfg(feature = "native-audio")]
pub mod tts;
#[cfg(feature = "native-audio")]
pub mod wav;

// 测试支撑（数据目录隔离）——本 crate 单测 + app 壳测试（test-helpers feature）
#[cfg(any(test, feature = "test-helpers"))]
pub mod test_support;

// 端到端验收测试（tauri mock runtime + 真实文件/DB/子进程）——
// 测的全是 core 功能（show_float/git_history/skill_evolution/relations/
// world_state/todo 持久化），随骨架对齐自 app 壳迁入。
#[cfg(test)]
mod feature_verify;
#[cfg(test)]
mod real_machine_verify;

use regex::Regex;
use std::sync::OnceLock;
use tauri::{AppHandle, Emitter};

/// App 数据根目录名 — 必须与 `tauri.conf.json` `identifier` 一致（app 层 drift_guard 守护）。
/// 运行时路径一律用 `app.path().app_data_dir()`（跟随 identifier 解析，与前端
/// appDataDir() 同源）；本常量仅作文档化契约与跨端一致性断言基准，禁止手拼
/// %APPDATA% 路径（audit B5 / A5）。
pub const APP_DATA_DIR_NAME: &str = "com.fg.yeli";
/// 旧版独立记忆库文件名（双库合并搬迁源）— **唯一真相来源**。
/// 阶段三 Commit 3 起前端不再有副本（`legacyDb.ts` 已随旧库合并下沉到 `db_merge` 一并删除）；
/// app 层 drift_guard 守护它与 `LEGACY_BACKUP_PREFIX` 的派生关系、`db_merge` / ClearAllData 只走常量。
pub const LEGACY_MEMORY_DB_FILE: &str = "yeli_memory.db";
/// 旧库备份前缀（`db_merge` 改名产物: `<文件名>.bak-<ts>`）— 派生自 LEGACY_MEMORY_DB_FILE，须与其一致
pub const LEGACY_BACKUP_PREFIX: &str = "yeli_memory.db.bak-";

/// A2 / R2.4.4 日志脱敏 — 覆盖历史前端脱敏器（阶段四随 `src/core/im/` 整目录删除）的 token 模式，
/// 并补齐审计要求的 `sk-...` / `Bearer ...` 密钥形态。
/// 策略：先脱敏再截断（避免 token 跨 2000 字符截断边界泄漏部分明文）；
/// 替换占位符统一 `***REDACTED***`，在 console-room 展示与日志文件两侧都可识别。
/// 幂等，可在 emit_log 与 tracing 文件层复用。
///
/// 已覆盖形态（2026-08-06 修复项 1 扩展）：
///   - `key=value`：`clientSecret=` `bot_token=` `access_token=` `api_key=` `apikey=` `token=` `secret=`
///     （值不含 &/空白/,/"'/，故对 query 参数非 sk-/Bearer 形态的值同样脱敏）
///   - JSON `"key":"value"`：`access_token` `bot_token` `token` `secret` `apiKey` `clientSecret`
///     （`{"secret":"abc"}`、`{"token":"..."}`、`{"apiKey":"..."}`、`{"clientSecret":"..."}` 形态）
///   - `sk-` + ≥8 位、`Bearer ` + ≥8 位
const LOG_REDACT_PATTERN: &str = r#"(?i)(?:clientSecret|bot_token|access_token|api_key|apikey|token|secret)=[^&\s,"']+|"(?:access_token|bot_token|token|secret|apiKey|clientSecret)"\s*:\s*"[^"]+"|sk-[A-Za-z0-9_-]{8,}|Bearer\s+[A-Za-z0-9._~+/=-]{8,}"#;

static LOG_REDACT_RE: OnceLock<Result<Regex, regex::Error>> = OnceLock::new();

/// 仅脱敏、不截断。供 logging.rs SanitizingWriter 逐行使用——文件/stderr 层收到的是
/// tracing 格式化后的整行（JSON 行含时间戳/字段包装 ≈ 60 字符开销），若在此复用
/// `sanitize_log_message` 的截断，会把长 JSON 行拦腰截断成不可解析的半行
/// （2026-08-22 委托计时分析盲区根因：带 UUID 的关键生命周期行恰好超限）。
pub fn redact_log_message(input: &str) -> String {
    let re = LOG_REDACT_RE.get_or_init(|| Regex::new(LOG_REDACT_PATTERN));
    match re {
        Ok(r) => r.replace_all(input, "***REDACTED***").into_owned(),
        Err(_) => input.to_string(),
    }
}

/// 单条日志文本脱敏 + 展示截断（广播/前端展示路径）。文件层请用 `redact_log_message`。
pub fn sanitize_log_message(input: &str) -> String {
    let s = redact_log_message(input);
    const MAX_LEN: usize = 2000;
    if s.chars().count() > MAX_LEN {
        let mut out: String = s.chars().take(MAX_LEN).collect();
        out.push_str("...[truncated]");
        out
    } else {
        s
    }
}

/// 跨模块日志函数 — 通过 yeli-broadcast-log 事件广播到所有前端 Console 窗口
/// 前端 useConsole::initConsoleListener 自动接收并写入内存 + 落盘
/// A2：message 统一走 sanitize_log_message，console-room 展示与前端落盘均为脱敏文本。
/// 2026-08-19 补结构化文件通道：emit_log 是全代码库日志主力（100+ 调用点），
/// 此前只广播不进 tracing 文件层——%TEMP%/yeli_logs 的 JSON 文件七天只写了
/// 1 行（仅 plugins 模块 10 处显式 tracing 宏有输出）。现在同步写 tracing，
/// level 映射 tracing 宏，文件层（logging.rs SanitizingWriter 二次脱敏，幂等）。
/// 取当前**本地**时间 `HH:MM:SS.mmm` 与 epoch 毫秒（广播层人读时间戳 + id 去重用）。
///
/// ⚠️ 时区**刻意区分**（2026-09-22）：广播层 `time` 用**本地时间**——人排障时要把
/// AppLog 同文件里 Rust 侧行与前端 `addLog` 行的本地时间对齐，原来这里是 UTC 自己
/// 拼 `HH:MM:SS`，与文件里其它本地时间行混排会读错顺序；而文件层 tracing JSON
///（`%TEMP%/yeli_logs/*.json`）保持 **UTC ISO-8601（带 Z）**——那是给机器解析的，
/// 别再被"统一时区"掉。wire 协议 `id/time/level/source/message` 字段名与结构不变
/// （前端 `LogEntry` 依赖，修改需同步前端）。
fn local_hms_millis() -> (String, i64) {
    let epoch_ms = crate::runtime::history::now_ms();
    // 本地时间：chrono::Local 已为 yeli-core 依赖（Cargo.toml:48，features 含 serde），
    // 不新增依赖。
    let time = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
    (time, epoch_ms)
}

pub fn emit_log<R: tauri::Runtime>(app: &AppHandle<R>, level: &str, source: &str, message: &str) {
    let (time, ms) = local_hms_millis();
    let id = format!(
        "log_{}_{}",
        ms,
        (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
            % 99999) as u32
    );
    let message = sanitize_log_message(message);
    crate::ai_chat::tools::read_console::push_log(level, source, &message);

    match level {
        "error" => tracing::error!(source, "{message}"),
        "warn" => tracing::warn!(source, "{message}"),
        "debug" => tracing::debug!(source, "{message}"),
        _ => tracing::info!(source, "{message}"),
    }

    let payload = serde_json::json!({
        "id": id, "time": time, "level": level, "source": source, "message": message,
    });
    let _ = app.emit(crate::events::EVENT_BROADCAST_LOG, payload);
}

#[cfg(test)]
mod sanitize_log_tests {
    use super::sanitize_log_message;

    // ── 修复项 1：JSON 键值对新形态（真实泄漏路径：extract_facts_with_llm 错误把 LLM 响应体经 emit_log 上报）──

    #[test]
    fn redacts_json_secret_value() {
        assert_eq!(
            sanitize_log_message(r#"{"secret":"abc"}"#),
            "{***REDACTED***}"
        );
    }

    #[test]
    fn redacts_json_token_value() {
        assert_eq!(
            sanitize_log_message(r#"{"token":"abc"}"#),
            "{***REDACTED***}"
        );
    }

    #[test]
    fn redacts_json_api_key_value() {
        assert_eq!(
            sanitize_log_message(r#"{"apiKey":"abc"}"#),
            "{***REDACTED***}"
        );
    }

    #[test]
    fn redacts_json_client_secret_value() {
        assert_eq!(
            sanitize_log_message(r#"{"clientSecret":"abc"}"#),
            "{***REDACTED***}"
        );
    }

    #[test]
    fn redacts_json_case_insensitive_keys() {
        // (?i) 生效：APIKEY / Secret 大小写均命中
        assert_eq!(
            sanitize_log_message(r#"{"APIKEY":"abc"}"#),
            "{***REDACTED***}"
        );
        assert_eq!(
            sanitize_log_message(r#"{"Secret":"abc"}"#),
            "{***REDACTED***}"
        );
    }

    // ── 修复项 1：query 参数（值非 sk-/Bearer 形态也要脱敏）──

    #[test]
    fn redacts_query_api_key_param() {
        assert_eq!(
            sanitize_log_message("?api_key=abc&x=1"),
            "?***REDACTED***&x=1"
        );
    }

    #[test]
    fn redacts_query_apikey_param() {
        assert_eq!(
            sanitize_log_message("?apikey=abc&x=1"),
            "?***REDACTED***&x=1"
        );
    }

    #[test]
    fn redacts_query_param_non_sk_bearer_value() {
        // 值不是 sk-/Bearer 形态时同样脱敏（修复前的缺口）
        assert_eq!(
            sanitize_log_message("https://host/api?api_key=plainvalue&next=1"),
            "https://host/api?***REDACTED***&next=1"
        );
    }

    // ── 回归：既有形态不破坏 ──

    #[test]
    fn existing_key_value_forms_still_redacted() {
        assert_eq!(sanitize_log_message("token=abc123"), "***REDACTED***");
        assert_eq!(sanitize_log_message("secret=xyz"), "***REDACTED***");
        assert_eq!(sanitize_log_message("clientSecret=xyz"), "***REDACTED***");
        assert_eq!(sanitize_log_message("bot_token=xyz"), "***REDACTED***");
        assert_eq!(sanitize_log_message("access_token=xyz"), "***REDACTED***");
        assert_eq!(
            sanitize_log_message(r#"{"access_token":"abc"}"#),
            "{***REDACTED***}"
        );
        assert_eq!(
            sanitize_log_message(r#"{"bot_token":"abc"}"#),
            "{***REDACTED***}"
        );
    }

    #[test]
    fn sk_and_bearer_still_redacted() {
        assert_eq!(
            sanitize_log_message("sk-abcdefgh12345678"),
            "***REDACTED***"
        );
        assert_eq!(
            sanitize_log_message("Bearer abcdefgh12345678"),
            "***REDACTED***"
        );
    }

    // ── 不误伤正常文本 / 占位符 ──

    #[test]
    fn normal_text_not_damaged() {
        let s = "用户说：今天天气不错，token 和 secret 都放在心里。";
        assert_eq!(sanitize_log_message(s), s);
    }

    #[test]
    fn non_key_value_token_word_not_damaged() {
        // 无 `=`、无 JSON 冒号结构，不触发脱敏
        let s = "the token is kept private in this sentence";
        assert_eq!(sanitize_log_message(s), s);
    }

    #[test]
    fn mask_placeholder_not_damaged() {
        // __YELI_MASK__ 回写识别（rpc.rs merge_mcp_envs / 测试 rpc.rs:1701）不得被脱敏命中
        let s = "__YELI_MASK__a1b2c3d4";
        assert_eq!(sanitize_log_message(s), s);
    }

    // ── 修复项 3：先脱敏再截断（2000 字符边界）──

    #[test]
    fn redaction_happens_before_truncation() {
        // 构造：明文 secret 跨 2000 字符截断边界。若顺序错误（先截断后脱敏）会泄漏部分明文。
        let prefix = "x".repeat(1990);
        let input = format!("{prefix}secret=leakyvalue123");
        let out = sanitize_log_message(&input);
        assert!(!out.contains("leakyvalue123"), "secret 值不得残留: {out}");
        assert!(!out.contains("leaky"), "secret 值片段不得残留: {out}");
        assert!(
            out.contains("***REDACT"),
            "先脱敏后截断，占位符前缀应保留: {out}"
        );
        assert!(
            out.ends_with("...[truncated]"),
            "应触发截断: {} (len={})",
            out,
            out.chars().count()
        );
    }

    #[test]
    fn sk_crossing_truncation_boundary_fully_redacted() {
        let prefix = "x".repeat(1990);
        let input = format!("{prefix}sk-ABCDEFGH12345678XYZ");
        let out = sanitize_log_message(&input);
        assert!(!out.contains("ABCDEFGH"), "sk 密钥明文不得残留: {out}");
        assert!(!out.contains("sk-"), "sk 前缀不得残留: {out}");
        assert!(out.contains("***REDACT"), "占位符前缀应保留: {out}");
        assert!(out.ends_with("...[truncated]"), "应触发截断: {out}");
    }

    // ── 任务描述的真实泄漏路径场景 ──

    #[test]
    fn llm_response_body_with_secret_redacted() {
        // extract_facts_with_llm 错误把 LLM 响应体并入 Err → emit_log 上报
        let input = r#"LLM extraction failed (HTTP 500: {"error":{"message":"bad","secret":"sk-REALKEY123"}}), falling back"#;
        let out = sanitize_log_message(input);
        assert!(
            !out.contains("sk-REALKEY123"),
            "响应体 secret 不得残留: {out}"
        );
        assert!(out.contains("***REDACTED***"), "应出现脱敏占位符: {out}");
    }
}

/// emit_log 广播层时间戳单测（2026-09-22 时区修复）：断言本地时间格式、长度、
/// 且与 `chrono::Local` 当前小时一致（容差 ≤1 防 23:59:59.999 跨日午夜竞态）。
#[cfg(test)]
mod emit_log_time_tests {
    use super::local_hms_millis;
    use chrono::Timelike;
    use regex::Regex;

    #[test]
    fn local_hms_millis_format_len_and_local_hour() {
        let (time, ms) = local_hms_millis();

        // 格式 HH:MM:SS.mmm
        let re = Regex::new(r"^\d{2}:\d{2}:\d{2}\.\d{3}$").unwrap();
        assert!(re.is_match(&time), "时间戳格式不符: {time}");
        // 固定长度 12（8 数字 + 2 标点 + 3 毫秒）
        assert_eq!(time.len(), 12, "长度应为 12: {time}");
        // 毫秒值 = epoch 毫秒（id 去重用，保持单调性）
        assert!(ms >= 0);

        // 小时必须等于本地当前小时；跨日竞态（本地 23:59:59.999 → 下一刻 00:..）
        // 下，logged 与断言读取的 Local::now() 可能跨过午夜，容差 ≤1 而非脆弱相等。
        let local_hour = chrono::Local::now().hour();
        let logged_hour: u32 = time[..2].parse().expect("前两位应为小时数字");
        let diff = if logged_hour > local_hour {
            logged_hour - local_hour
        } else {
            local_hour - logged_hour
        };
        assert!(
            diff <= 1,
            "小时 {logged_hour} 与本地 {local_hour} 偏差应 ≤1（容忍午夜跨日竞态）"
        );
    }
}

// 陪伴与身体 mock-app 冒烟（关怀链 → gate → 四通道投递；身体工具分发）——不是视觉验收。
// body 半在 companion_smoke_body.rs（file-size 棘轮：新文件不许破 800 行）。
// 声明放文件末尾：doc-refs 锚里有指向本文件前部行号的注释指针，插在前面会让它们集体漂移。
#[cfg(test)]
mod companion_smoke;
#[cfg(test)]
mod companion_smoke_body;
