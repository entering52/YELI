// src-tauri/src/orchestrator/commands.rs
// 暴露给 TS 的 Tauri command：spawn / cancel / collect / list / cleanup
// ProcessManager 使用 tokio::sync::Mutex（Guard 是 Send，可跨 await）

use std::process::Stdio;

use tauri::{Manager, State};
use tokio::process::Command as AsyncCommand;
use tokio::time::{timeout, Duration as TokioDuration};

use super::process_manager::{AgentDescriptor, ProcessManager};
use super::worker::{DelegationResult, ExternalTaskHandle, TaskBriefing};

/// 程序白名单（R4.4.4）— 两个执行入口共用同一清单，防止漂移。
/// 注意：解释器（node/npx/python）是 agent 跑脚本的核心能力，白名单无法
/// 阻止解释器执行任意代码（`node -e`），因此安全边界 = 白名单防 shell 注入
/// + cwd 校验（只能在合法工作目录内执行）。
pub const ALLOWED_PROGRAMS: &[&str] = &[
    "npm", "npx", "node", "cargo", "pnpm", "yarn", "git", "python", "python3",
];

/// cwd 校验（R4.4.4）：必须是存在的绝对路径目录，且不得指向系统关键目录。
/// 威胁模型：前端/agent 注入 cwd 让命令在任意目录执行（如 Windows 系统目录）。
pub fn validate_cwd(cwd: &str) -> Result<(), String> {
    if cwd.trim().is_empty() {
        return Err("cwd 为空".to_string());
    }
    let p = std::path::Path::new(cwd);
    if !p.is_absolute() {
        return Err(format!("cwd 必须是绝对路径: {}", cwd));
    }
    let meta = std::fs::metadata(p).map_err(|_| format!("cwd 不存在: {}", cwd))?;
    if !meta.is_dir() {
        return Err(format!("cwd 不是目录: {}", cwd));
    }
    // S1 P2-1：规范化统一分隔符后做前缀匹配（目录边界），替代 contains 子串——
    // contains 会把 `C:\Users\...\Program Files\...` 这类用户目录误判为系统目录。
    let normalized = p.to_string_lossy().to_lowercase().replace('\\', "/");
    const FORBIDDEN_PREFIXES: &[&str] = &[
        "c:/windows",
        "c:/program files",
        "c:/programdata",
        "c:/recovery",
        "c:/system volume information",
    ];
    if FORBIDDEN_PREFIXES
        .iter()
        .any(|f| normalized == *f || normalized.starts_with(&format!("{}/", f)))
    {
        return Err(format!("cwd 指向系统目录，已拒绝: {}", cwd));
    }
    Ok(())
}

/// B10：白名单内的解释器仍可执行任意代码（`node -e` / `python -c` / `npx -c "..."`）。
/// 拒绝内联代码执行参数组合，保留脚本文件执行能力（`node script.js` / `python script.py`
/// / `npm run dev` / `npx eslint -c config.json`）。
///
/// B10 修复 (2026-08-06)：上一版只拦 node/python **顶层**内联参数；`npm exec node -e "..."`、
/// `npx -c "node -e '...'"`、`npx node -e "..."` 等**包裹形态**把解释器藏到 npm/npx 后面
/// （npm/npx 在白名单内，且不落在 node/python 判定分支）→ 完全绕过。现在对 npm/npx 解析出
/// 真正执行的 (程序, 参数) 再递归判定，覆盖全部包裹形态。
pub(crate) fn reject_interpreter_inline(program: &str, args: &[&str]) -> Result<(), String> {
    if is_inline_code_invocation(program, args) {
        let hint = match program {
            "npm" | "npx" => "内联代码执行：npm/npx 包裹解释器",
            _ => "内联代码执行参数",
        };
        return Err(format!(
            "禁止 {}（{}）；如需运行脚本请传入脚本文件",
            program, hint
        ));
    }
    Ok(())
}

/// 判定 program+args 是否构成内联代码执行。
/// 顶层：node/python 直接带内联参数即命中；包裹：npm/npx 解析出真正执行的程序后递归判定。
fn is_inline_code_invocation(program: &str, args: &[&str]) -> bool {
    if program == "node" {
        return args
            .iter()
            .any(|a| matches!(*a, "-e" | "--eval" | "-p" | "--print"));
    }
    if program == "python" || program == "python3" {
        return args.iter().any(|a| matches!(*a, "-c" | "--command"));
    }
    if program == "npm" || program == "npx" {
        if let Some((wrapped, wrapped_args)) = resolve_wrapped_command(program, args) {
            let inner_args: Vec<&str> = wrapped_args.iter().map(String::as_str).collect();
            return is_inline_code_invocation(&wrapped, &inner_args);
        }
    }
    false
}

/// npm/npx 包裹形态：解析出真正要执行的 (程序, 参数)，返回 owned 数据。
/// 返回 None = 不是包裹形态（无子命令 / 子命令非 exec / 无明确程序）→ 放行。
/// 对 `-c`/`--call`（值 = shell 命令行字符串）会解析其内容再判定。
fn resolve_wrapped_command(program: &str, args: &[&str]) -> Option<(String, Vec<String>)> {
    let mut idx = 0usize;
    if program == "npm" {
        // 只有 exec/x 子命令才包裹任意程序；run/install/... 不构成内联代码执行面
        let sub = args.first()?.to_ascii_lowercase();
        if sub != "exec" && sub != "x" {
            return None;
        }
        idx = 1;
    }
    let rest = &args[idx..];
    let mut i = 0usize;
    let mut after_dd = false; // `--` 之后全部视为 程序+参数
    while i < rest.len() {
        let a = rest[i];
        if after_dd {
            return Some(to_owned_pair(rest[i..].to_vec()));
        }
        match a {
            "--" => {
                after_dd = true;
                i += 1;
            }
            "-c" | "--call" | "-p" | "--package" => {
                // 带值 option：-c/--call 的值是命令行字符串，-p/--package 的值是包名
                let value = rest.get(i + 1)?;
                i += 2;
                if a == "-c" || a == "--call" {
                    if let Some(pair) = inline_from_string(value) {
                        return Some(pair);
                    }
                }
            }
            s if s.starts_with("--call=") || s.starts_with("-c=") => {
                let value = s.split_once('=').map(|(_, v)| v).unwrap_or("");
                if let Some(pair) = inline_from_string(value) {
                    return Some(pair);
                }
                i += 1;
            }
            s if s.starts_with('-') => {
                // 其它 flag（-y/--yes/--no-install/--silent/--package=<name> 等）无命令语义，跳过
                i += 1;
            }
            _ => {
                // 第一个非 option token = 真正要执行的程序；后续为其参数
                return Some(to_owned_pair(rest[i..].to_vec()));
            }
        }
    }
    None
}

/// 把 `-c`/`--call` 的 shell 命令行字符串解析成 (程序, 参数)；仅当程序是解释器且带内联参数时返回。
fn inline_from_string(value: &str) -> Option<(String, Vec<String>)> {
    let parts = split_command_line(value);
    if parts.is_empty() {
        return None;
    }
    let inner_args: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
    if is_inline_code_invocation(&parts[0], &inner_args) {
        Some((parts[0].clone(), parts[1..].to_vec()))
    } else {
        None
    }
}

/// 把 token 列表转成 (程序, 参数) 的 owned 元组（程序 = 首元素）。
fn to_owned_pair(tokens: Vec<&str>) -> (String, Vec<String>) {
    let mut iter = tokens.into_iter();
    let prog = iter.next().map(str::to_string).unwrap_or_default();
    (prog, iter.map(str::to_string).collect())
}

/// 启动一个外部委托任务
/// 注意：未注册为直接 tauri command（经 rpc_handler 转发），故可泛型化供 mock 测试
pub async fn orchestrator_spawn<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    pm: State<'_, ProcessManager>,
    adapter_name: String,
    briefing: TaskBriefing,
) -> Result<ExternalTaskHandle, String> {
    let thread = match app.try_state::<crate::runtime::app_server::RuntimeState>() {
        Some(runtime) => runtime.find_live_thread(&briefing.session_id).await,
        None => None,
    };
    match thread {
        Some(thread) => {
            let session_id = briefing.session_id.clone();
            super::task_origin::scope(
                &session_id,
                thread.thread_id(),
                pm.spawn(app, adapter_name, briefing),
            )
            .await
        }
        None => pm.spawn(app, adapter_name, briefing).await,
    }
}

/// 取消一个正在运行的委托任务
#[tauri::command]
pub async fn orchestrator_cancel(
    pm: State<'_, ProcessManager>,
    task_id: String,
) -> Result<(), String> {
    pm.cancel(&task_id).await
}

/// 等待并收集委托任务结果
#[tauri::command]
pub async fn orchestrator_collect_result(
    pm: State<'_, ProcessManager>,
    task_id: String,
    wait_timeout_secs: Option<u64>,
) -> Result<DelegationResult, String> {
    pm.collect_result(&task_id, wait_timeout_secs).await
}

/// 列出所有正在运行的委托任务
#[tauri::command]
pub async fn orchestrator_list_active(
    pm: State<'_, ProcessManager>,
) -> Result<Vec<ExternalTaskHandle>, String> {
    Ok(pm.list_active().await)
}

/// 清理已完成的任务记录
#[tauri::command]
pub async fn orchestrator_cleanup_finished(pm: State<'_, ProcessManager>) -> Result<usize, String> {
    Ok(pm.cleanup_finished().await)
}

/// 只读：列出本机 CLI 实际可用（`--version` 成功）的 agent。
/// 探测可能触发有界进程等待，放到阻塞线程池，避免卡住 async IPC。
#[tauri::command]
pub async fn orchestrator_list_agents<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    _pm: State<'_, ProcessManager>,
) -> Result<Vec<AgentDescriptor>, String> {
    let resource_dir = app.path().resource_dir().ok();
    tokio::task::spawn_blocking(move || {
        super::process_manager::list_agents(resource_dir.as_deref())
    })
    .await
    .map_err(|error| format!("agent 列表探测失败: {error}"))
}

// ── 委托会话档案 / 实时观察 / 原生界面（2026-11-14 多 Agent 升级）──

fn delegation_store<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<super::session_store::SessionStore, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法定位应用数据目录: {e}"))?;
    Ok(super::session_store::SessionStore::new(
        dir.join("delegations"),
    ))
}

fn reconcile_unowned_record(record: &mut yeli_protocol::DelegationSessionRecord, owned: bool) {
    if record.status == "running" && !owned {
        record.status = "failed".into();
        record.summary =
            Some("委托跟踪已中断；当前应用无法确认旧进程状态与执行结果，未验收。".into());
    }
}

/// 读取单个委托会话档案（优先内存态，其次落盘记录）。
pub async fn orchestrator_get_record<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    pm: State<'_, ProcessManager>,
    task_id: String,
) -> Result<yeli_protocol::DelegationSessionRecord, String> {
    if let Some(record) = pm.session_record(&task_id).await {
        return Ok(record);
    }
    let mut record = delegation_store(&app)?
        .get(&task_id)
        .ok_or_else(|| format!("委托会话档案不存在: {task_id}"))?;
    reconcile_unowned_record(&mut record, pm.owns_task(&task_id).await);
    Ok(record)
}

/// 全量委托会话档案（按启动时间倒序），供 Agent 空间历史/状态同步。
pub async fn orchestrator_list_records<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    limit: Option<usize>,
) -> Result<Vec<yeli_protocol::DelegationSessionRecord>, String> {
    let mut records = delegation_store(&app)?.list(limit.unwrap_or(100).min(500));
    if let Some(pm) = app.try_state::<ProcessManager>() {
        for record in &mut records {
            let owned = pm.owns_task(&record.task_id).await;
            reconcile_unowned_record(record, owned);
        }
    }
    Ok(records)
}

/// 读取某任务的实时记录（JSONL 文本，默认最多回传尾部 256KB）。
pub async fn orchestrator_read_transcript<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    task_id: String,
    max_bytes: Option<usize>,
) -> Result<String, String> {
    delegation_store(&app)?
        .read_transcript(&task_id, max_bytes.unwrap_or(256 * 1024).min(1024 * 1024))
        .ok_or_else(|| format!("实时记录不存在: {task_id}"))
}

/// 打开外部 agent 的原生工作界面（终端 TUI / 回环实时页面）。
/// 活跃任务走内存态（含 live_url）；已回收的历史任务回落到落盘档案的原生会话 id。
pub async fn orchestrator_open_native<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    pm: State<'_, ProcessManager>,
    task_id: String,
) -> Result<yeli_protocol::OpenNativeHint, String> {
    if let Ok(hint) = pm.open_native(&app, &task_id).await {
        return Ok(hint);
    }
    let record = delegation_store(&app)?
        .get(&task_id)
        .ok_or_else(|| format!("委托会话档案不存在: {task_id}"))?;
    let native = yeli_protocol::NativeSessionRef {
        native_session_id: record.native_session_id.clone(),
        background_id: record.native_background_id.clone(),
        log_path: record.native_log_path.clone(),
        live_url: None,
    };
    let sdk_runtime = super::sdk_client::validate_agent(&record.adapter_name, None)
        .ok()
        .and_then(|entry| {
            super::sdk_client::SdkRuntime::resolve(app.path().resource_dir().ok().as_deref(), entry)
                .ok()
        });
    let cli_program = sdk_runtime
        .as_ref()
        .and_then(|runtime| runtime.cli_path.clone())
        .map(|path| path.to_string_lossy().into_owned());
    let workspace = std::path::PathBuf::from(&record.workspace_root);
    let ctx = super::open_native::OpenContext {
        native: Some(&native),
        live_url: None,
        workspace: &workspace,
        running: record.status == "running",
        cli_program,
    };
    Ok(super::open_native::build_hint(&record.adapter_name, &ctx))
}

// ── Phase 5: 委托校验门 — 执行项目脚本命令 ─────────────────────

/// 构建命令执行结果 JSON（ponytail: 共享 JSON shape）
fn command_result(passed: bool, stdout: &str, stderr: &str, exit_code: i32) -> serde_json::Value {
    serde_json::json!({
        "passed": passed,
        "stdout": stdout,
        "stderr": stderr,
        "exit_code": exit_code
    })
}

/// 在指定目录执行命令（带超时），直接调用程序而不经过 shell。
/// 返回 { passed, stdout, stderr, exit_code }
///
/// 安全：命令字符串被解析为 program + args，直接通过 Command::new(program).args(args)
/// 执行，完全绕过 shell 注入。program 必须在白名单内。
///
/// 解析命令行为 program + args。
/// 支持双引号参数（如 `node -e "npm run dev"`），
/// 避免 split_whitespace 把引号内空格错误切分（audit C2）。
/// 注意：本函数不走 shell（Command::new 直传），仅双引号有包裹语义（CommandLineToArgvW 风格）；
/// 单引号与反斜杠按普通字符原样保留（Windows 路径 `C:\Program Files` 不被破坏，
/// `node -e console.log('hello')` 中 JS 单引号原样传给 node）。
pub(crate) fn split_command_line(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let chars = line.trim().chars().peekable();
    let mut in_double = false;
    let mut started = false;

    for c in chars {
        match c {
            '"' => {
                in_double = !in_double;
                started = true;
            }
            c if c.is_whitespace() && !in_double => {
                if started {
                    parts.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        parts.push(current);
    }
    parts
}

#[tauri::command]
pub async fn run_project_command(
    cmd: String,
    cwd: String,
    timeout_secs: Option<u64>,
) -> Result<serde_json::Value, String> {
    let timeout_dur = TokioDuration::from_secs(timeout_secs.unwrap_or(120));

    // ── 安全检查：解析命令为 program + args ──
    let parts = split_command_line(&cmd);
    if parts.is_empty() {
        return Err("命令为空".to_string());
    }
    let program = &parts[0];
    let args: Vec<&str> = parts[1..].iter().map(String::as_str).collect();

    // 程序白名单 — 防止通过 TaskBriefing 注入任意命令
    if !ALLOWED_PROGRAMS.contains(&program.as_str()) {
        return Err(format!(
            "不允许的命令程序: {}。允许的程序: {:?}",
            program, ALLOWED_PROGRAMS
        ));
    }

    // B10：解释器拒绝内联代码执行参数（node -e / python -c / npm/npx 包裹解释器等）
    reject_interpreter_inline(program.as_str(), &args)?;

    // cwd 校验 — 必须为存在的绝对路径目录，禁止系统目录
    validate_cwd(&cwd)?;

    let result = timeout(timeout_dur, async {
        let output = AsyncCommand::new(program)
            .args(&args)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("命令启动失败: {}", e))?;

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        Ok::<serde_json::Value, String>(command_result(
            output.status.success(),
            &stdout,
            &stderr,
            output.status.code().unwrap_or(-1),
        ))
    })
    .await;

    match result {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(e)) => Err(e),
        Err(e) => Ok(command_result(
            false,
            "",
            &format!("命令执行失败或超时: {}", e),
            -1,
        )),
    }
}

/// 直接执行程序（不经过 shell），用 (program, args) 模式
/// 避免 shell 解析路径中的空格/特殊字符
/// 返回 { passed, stdout, stderr, exit_code }
#[tauri::command]
pub async fn run_simple_command(
    program: String,
    args: Vec<String>,
    cwd: String,
    timeout_secs: Option<u64>,
) -> Result<serde_json::Value, String> {
    let timeout_dur = TokioDuration::from_secs(timeout_secs.unwrap_or(30));

    // 程序白名单 — 与 run_project_command 同一清单（限制 11：禁止任意程序执行）
    if !ALLOWED_PROGRAMS.contains(&program.as_str()) {
        return Err(format!(
            "不允许的命令程序: {}。允许的程序: {:?}",
            program, ALLOWED_PROGRAMS
        ));
    }

    // B10：解释器拒绝内联代码执行参数（node -e / python -c / npm/npx 包裹解释器等）
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    reject_interpreter_inline(&program, &arg_refs)?;

    // cwd 校验 — 必须为存在的绝对路径目录，禁止系统目录
    validate_cwd(&cwd)?;

    let result = timeout(timeout_dur, async {
        let output = AsyncCommand::new(&program)
            .args(&args)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("无法启动命令: {}", e))?;

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        Ok::<serde_json::Value, String>(command_result(
            output.status.success(),
            &stdout,
            &stderr,
            output.status.code().unwrap_or(-1),
        ))
    })
    .await;

    match result {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(e)) => Err(e),
        Err(e) => Ok(command_result(
            false,
            "",
            &format!("命令执行失败或超时: {}", e),
            -1,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_pm() -> ProcessManager {
        ProcessManager::new()
    }

    /// `command_result` 的 key 清单是**前端手抄的契约**，这里钉住它。
    ///
    /// 为什么钉的是 snake_case：`exit_code` 是全仓 IPC **响应**载荷里唯一不走 camelCase 的
    /// 字段（其余 `rpc.rs` 臂里的 `json!` 都写 camel），而消费方直接按这个名字读——
    /// `src/api/command.ts:4` 与 `src/core/ipc/IpcBridge.ts:26` 手抄 `{ passed, stdout,
    /// stderr, exit_code }`，`src/core/delegation/verification.ts:248` 判
    /// `result.exit_code !== 0`。有人把它"顺手规范化成 camelCase"，编译器与 `vue-tsc`
    /// 都不会响（两侧都是字符串），前端那处就变成 `undefined !== 0` ⇒ 恒真：
    /// 校验门会把**成功**的构建判成失败（还要 stderr 非空才显形，最难查的那种）。
    #[test]
    fn command_result_wire_keys_are_exact_and_snake_case() {
        let value = command_result(true, "out", "err", 7);
        let obj = value
            .as_object()
            .expect("command_result 必须返回 JSON 对象");
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["exit_code", "passed", "stderr", "stdout"],
            "key 清单改了 ⇒ 前端三处手抄镜像同时失效，必须同步（不许改成 exitCode）"
        );
        // 类型也要钉：前端拿 exit_code 做数值比较，改成字符串会让 `!== 0` 恒真
        assert!(obj["exit_code"].is_i64(), "exit_code 必须是 JSON number");
        assert!(obj["passed"].is_boolean());
        assert!(obj["stdout"].is_string() && obj["stderr"].is_string());
        // 超时/失败分支走同一个构造器 ⇒ 形状必须一致（前端只在 stderr 非空时才读 exit_code）
        let timeout_shape = command_result(false, "", "命令执行失败或超时", -1);
        assert_eq!(
            timeout_shape.as_object().map(|m| m.len()),
            Some(4),
            "失败分支少字段 ⇒ 前端按 undefined 走分支"
        );
    }

    #[tokio::test]
    async fn test_list_active_empty() {
        let pm = empty_pm();
        let list = pm.list_active().await;
        assert!(list.is_empty());
    }

    #[tokio::test]
    async fn test_cleanup_finished_empty() {
        let pm = empty_pm();
        let count = pm.cleanup_finished().await;
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn test_cancel_nonexistent_task() {
        let pm = empty_pm();
        let result = pm.cancel("no-such-task").await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("不存在"));
    }

    #[tokio::test]
    async fn test_run_project_command_node_version() -> Result<(), String> {
        // B10：node 在允许清单内，但只能跑脚本文件/普通参数，不能内联代码。
        // 用 `node --version` 验证白名单 + 执行链路仍可用。
        // cwd 必须是绝对路径（validate_cwd 拒绝相对路径）
        let cwd = std::env::temp_dir();
        let result = run_project_command(
            "node --version".to_string(),
            cwd.to_string_lossy().to_string(),
            Some(10),
        )
        .await;
        let val = result?;
        assert_eq!(val["passed"], true);
        let stdout = val["stdout"].as_str().unwrap_or("");
        assert!(
            stdout.contains('v'),
            "stdout should contain node version, got: {stdout}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_run_project_command_rejects_node_inline_eval() -> Result<(), String> {
        // B10：node -e 内联代码执行必须被拒绝
        let cwd = std::env::temp_dir();
        let result = run_project_command(
            "node -e console.log('hello')".to_string(),
            cwd.to_string_lossy().to_string(),
            Some(10),
        )
        .await;
        let err = result.expect_err("node -e 应被拒绝");
        assert!(
            err.contains("内联代码执行"),
            "错误信息应说明内联代码被拒绝, got: {err}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_run_simple_command_node_version() -> Result<(), String> {
        // B10：node 在允许清单内，但只能跑脚本文件/普通参数，不能内联代码。
        // cwd 必须是绝对路径（validate_cwd 拒绝相对路径）
        let cwd = std::env::temp_dir();
        let result = run_simple_command(
            "node".to_string(),
            vec!["--version".to_string()],
            cwd.to_string_lossy().to_string(),
            Some(10),
        )
        .await;
        let val = result?;
        assert!(
            val["passed"].as_bool().unwrap_or(false),
            "node --version should pass, got: {}",
            val
        );
        assert!(
            val["stdout"].as_str().unwrap_or("").contains('v'),
            "stdout should contain node version, got: {}",
            val["stdout"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_run_simple_command_rejects_node_inline_eval() {
        // B10：run_simple_command 同样拒绝 node -e
        let cwd = std::env::temp_dir();
        let result = run_simple_command(
            "node".to_string(),
            vec!["-e".to_string(), "console.log('hello')".to_string()],
            cwd.to_string_lossy().to_string(),
            Some(10),
        )
        .await;
        assert!(result.is_err(), "node -e 应被拒绝");
        assert!(
            result.unwrap_err().contains("内联代码执行"),
            "错误信息应说明内联代码被拒绝"
        );
    }

    #[tokio::test]
    async fn test_run_simple_command_denies_disallowed_program() {
        let result = run_simple_command(
            "cmd".to_string(),
            vec!["/C".to_string(), "echo hello".to_string()],
            ".".to_string(),
            Some(10),
        )
        .await;
        assert!(result.is_err(), "cmd 不在白名单，必须拒绝");
        assert!(
            result.unwrap_err().contains("不允许的命令程序"),
            "错误信息应说明白名单拒绝"
        );
    }

    // ── B10 回归：npm/npx 包裹解释器必须同样被拒（node/python 顶层行为已由上面两测试覆盖）──

    fn rejects(program: &str, cmdline: &str) {
        let parts = split_command_line(cmdline);
        let args: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
        let err = reject_interpreter_inline(program, &args)
            .expect_err(&format!("应拒绝: {} {}", program, cmdline));
        assert!(
            err.contains("内联代码执行"),
            "错误信息应说明内联代码被拒绝, got: {err}"
        );
    }

    fn allows(program: &str, cmdline: &str) {
        let parts = split_command_line(cmdline);
        let args: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
        reject_interpreter_inline(program, &args)
            .unwrap_or_else(|e| panic!("不应拒绝 {} {}: {e}", program, cmdline));
    }

    #[test]
    fn test_b10_reject_npx_call_node_inline() {
        rejects("npx", r#"npx -c "node -e 'console.log(1)'""#);
        rejects("npx", r#"npx --call "node --eval 'x'""#);
        rejects("npx", r#"npx -c="node -p 'x'""#);
    }

    #[test]
    fn test_b10_reject_npx_wraps_node_inline() {
        rejects("npx", r#"npx node -e "console.log(1)""#);
        rejects("npx", r#"npx -- node -e "console.log(1)""#);
        rejects("npx", r#"npx --yes node -e "console.log(1)""#);
    }

    #[test]
    fn test_b10_reject_npm_exec_node_inline() {
        rejects("npm", r#"npm exec node -e "console.log(1)""#);
        rejects("npm", r#"npm exec -- node -e "console.log(1)""#);
        rejects("npm", r#"npm exec --call "node -e 'console.log(1)'""#);
        rejects("npm", r#"npm exec --call="node -e 'x'""#);
        rejects("npm", r#"npm x node -e "console.log(1)""#);
    }

    #[test]
    fn test_b10_allow_npm_npx_legit_usage() {
        // npm run / npx eslint -c config.json / npx 工具包 / 脚本文件 均不构成内联代码
        allows("npm", "npm run dev");
        allows("npm", "npm install --save-dev eslint");
        allows("npm", "npm exec eslint --fix");
        allows("npx", r#"npx eslint -c config.json ."#);
        allows("npx", "npx -p typescript tsc --version");
        allows("npx", r#"npx -c "eslint --fix .""#);
        allows("node", "node script.js");
        allows("python", "python script.py");
        allows("node", "node --version");
    }

    #[test]
    fn test_b10_reject_direct_interpreter_inline_still() {
        // 顶层解释器既有拦截不回归
        rejects("node", "node -e console.log('hello')");
        rejects("node", "node --eval x");
        rejects("node", "node -p 1 + 1");
        rejects("python", "python -c print(1)");
        rejects("python3", "python3 --command print(1)");
    }
}
