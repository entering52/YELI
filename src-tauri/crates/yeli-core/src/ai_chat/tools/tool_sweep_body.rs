//! 全工具巡检的具身组（live2d_act / speak / send_sticker / desktop_task）+ 自我进化裁决（evolution_decide）。
//!
//! 为什么单独成文件：`tool_sweep.rs` 是行数棘轮上登记的破线文件（只许变小）。巡检的两道锚
//! （`sweep_covers_full_catalog` 的集合相等、`sweep_list_entries_are_actually_driven` 的"至少一次
//! call 调用点"）都已把本文件并入——名单 `SWEPT_EMBODIMENT_TOOLS` 与驱动用例写在一起，
//! 先写用例、再登记名字的纪律不变。
//!
//! 只跑确定性路径（只下发前端事件 / 返回文本，无外部副作用）。不驱动 send_sticker 的 float 通道：
//! 它与 show_float 共用同一个进程内 5s/3 次限流水位，并行跑会让 `sweep_multimodal_tools` 里
//! "重置后首次必 shown"的断言抖动；float 通道的 shown/blocked 与裁决链在 sticker.rs /
//! float_window.rs 自己的单测里钉。

use super::tool_sweep::{call, cleanup, sweep_app};

/// 本文件通过 `call()` 驱动过的内置工具名（与 `tool_sweep::SWEPT_BUILTIN_TOOLS` 合并后对账目录）
pub(super) const SWEPT_EMBODIMENT_TOOLS: &[&str] = &[
    "live2d_act",
    "speak",
    "send_sticker",
    "desktop_task",
    "evolution_decide",
    "read_console",
    "yeli_window",
];

#[tokio::test]
async fn sweep_embodiment_tools() {
    let (_app, app) = sweep_app("com.yeli.sweep.body");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // live2d_act list：mock 没有前端应答 ⇒ 1.5s 后只回静态情绪表，并明说没取到清单（不编造动作名）
    let r = call(&app, "live2d_act", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("live2d_act list 应成功");
    let v: serde_json::Value = serde_json::from_str(&r).expect("list 应返回 JSON");
    assert_eq!(
        v["emotions"].as_array().map(|a| a.len()),
        Some(8),
        "list: {r}"
    );
    assert!(v["motions"].is_null(), "无前端应答时不得编造动作清单: {r}");
    // emotion：别名归一后下发
    let r = call(
        &app,
        "live2d_act",
        r#"{"action":"emotion","emotion":"happy"}"#,
        &ws_path,
    )
    .await
    .expect("live2d_act emotion 应成功");
    assert!(r.starts_with("sent"), "emotion: {r}");
    // 原始参数控制（2026-10-14 已实现）：头发物理参数静态拒绝（Ok 文本、不下发、不等前端往返）；
    // 缺 id/value 属参数错误
    let r = call(
        &app,
        "live2d_act",
        r#"{"action":"parameter","id":"ParamHairFront","value":1}"#,
        &ws_path,
    )
    .await
    .expect("parameter 被拒绝走 Ok(refused)");
    assert!(
        r.starts_with("refused") && r.contains("物理"),
        "parameter: {r}"
    );
    call(&app, "live2d_act", r#"{"action":"parameter"}"#, &ws_path)
        .await
        .expect_err("缺 id/value 的 parameter 应报错");
    // 坏参数：motion 既无 name 也无 group
    call(&app, "live2d_act", r#"{"action":"motion"}"#, &ws_path)
        .await
        .expect_err("缺 name/group 的 motion 应报错");

    // speak：sweep 配置里 tts.enabled 未开 ⇒ blocked（Ok 文本，不 panic、不下发事件）
    let r = call(&app, "speak", r#"{"text":"hi"}"#, &ws_path)
        .await
        .expect("语音关闭走 Ok(blocked)");
    assert!(
        r.starts_with("blocked") && r.contains("语音已关闭"),
        "speak: {r}"
    );
    call(&app, "speak", "{}", &ws_path)
        .await
        .expect_err("缺 text 的 speak 应报错");

    // send_sticker：目录 / chat 通道结构化注入（不再返回 markdown）/ im 未绑 owner 报错 / 未知 id 报错
    let r = call(&app, "send_sticker", r#"{"list":true}"#, &ws_path)
        .await
        .expect("send_sticker list 应成功");
    assert!(r.contains("s17"), "目录应含 s17: {r}");
    let r = call(
        &app,
        "send_sticker",
        r#"{"id":"s17","channel":"chat"}"#,
        &ws_path,
    )
    .await
    .expect("chat 通道应成功");
    assert!(
        r.contains("s17") && !r.contains("!["),
        "chat 应确认已插入气泡而非返回 markdown: {r}"
    );
    call(
        &app,
        "send_sticker",
        r#"{"id":"s17","channel":"im"}"#,
        &ws_path,
    )
    .await
    .expect_err("im 通道未绑定 owner，必须明确报错");
    call(
        &app,
        "send_sticker",
        r#"{"id":"no_such","channel":"chat"}"#,
        &ws_path,
    )
    .await
    .expect_err("未知 id 应报错而非回落");
    cleanup(&app);
}

// ── read_console（日志自省，2026-12-14 Step 3）────────────────────────────────
// 巡检钉确定性查询路径：不依赖当前环形缓冲内容，查询唯一不存在的关键词必返回「未找到」。
#[tokio::test]
async fn sweep_read_console_query_no_match() {
    let (_app, app) = sweep_app("com.yeli.sweep.read_console");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();
    let out = call(
        &app,
        "read_console",
        r#"{"query":"__yeli_sweep_no_such_console_keyword__","level":"error","limit":5}"#,
        &ws_path,
    )
    .await
    .expect("read_console 应成功返回");
    assert!(out.contains("未找到匹配的日志"), "out={out}");
    assert!(out.contains("缓冲共"), "应附缓冲统计: {out}");
    cleanup(&app);
}

// ── yeli_window（夜璃自身窗口控制，2026-12-14 Step 4）─────────────────────────
#[tokio::test]
async fn sweep_yeli_window_list_and_unopened() {
    let (_app, app) = sweep_app("com.yeli.sweep.yeli_window");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();
    let out = call(&app, "yeli_window", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("list 应成功");
    for label in [
        "hub",
        "settings",
        "chat-room",
        "console-room",
        "agent-space",
        "anima-starmap",
        "deskpet",
    ] {
        assert!(out.contains(label), "list 缺少 {label}: {out}");
    }
    let err = call(
        &app,
        "yeli_window",
        r#"{"action":"move","target":"settings","position":"center"}"#,
        &ws_path,
    )
    .await
    .expect_err("未建窗 move 应报错");
    assert!(err.contains("尚未打开"), "err={err}");
    let out = call(
        &app,
        "yeli_window",
        r#"{"action":"open","target":"settings","position":"center"}"#,
        &ws_path,
    )
    .await
    .expect("未建窗 open 应通知 hub");
    assert!(out.contains("已通知 hub"), "out={out}");
    cleanup(&app);
}

// ── desktop_task（CUA 桌面任务入口，2026-11-03 Phase 1 第二批）─────────────────
// 巡检只钉两条确定性路径（不建会话线程、不碰桌面、不注册目标）：
//   ① 显式关闭闸门（CFG_ENABLED=false）→ Ok(blocked) + 启用指引；
//   ② 参数门：缺 goal / 缺窗口定位 → Err。
// 真创建链路（工具 → 目标注册 → 泵走一步）在 desktop_task.rs 的 e2e 测试里。
#[tokio::test]
async fn sweep_desktop_task_guarded() {
    use tauri::Manager;
    let (_app, app) = sweep_app("com.yeli.sweep.cua");
    app.state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set_raw(
            crate::embodiment::gui::CFG_ENABLED,
            serde_json::json!(false),
        )
        .expect("set CFG_ENABLED=false");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // ① 显式未启用 → blocked 指引
    let out = call(
        &app,
        "desktop_task",
        r#"{"goal":"打开记事本","process_name":"notepad.exe"}"#,
        &ws_path,
    )
    .await
    .expect("未启用时 Ok(blocked)，不是 Err");
    assert!(out.starts_with("blocked"), "必须是 blocked 前缀: {out}");
    assert!(out.contains("设置"), "要给出设置路径: {out}");

    // ② 参数门：缺 goal → Err；缺窗口定位 → Err
    let err = call(
        &app,
        "desktop_task",
        r#"{"process_name":"notepad.exe"}"#,
        &ws_path,
    )
    .await
    .expect_err("缺 goal 必须 Err");
    assert!(err.contains("goal"), "err={err}");
    let err = call(&app, "desktop_task", r#"{"goal":"打开记事本"}"#, &ws_path)
        .await
        .expect_err("缺窗口定位必须 Err");
    assert!(err.contains("title_contains"), "err={err}");
    cleanup(&app);
}

// ── evolution_decide（自我进化提案的主人裁决，2026-11-27）─────────────────────────
// 钉「不替主人决定」那道闸在真分发路径上生效：刚问出口（offered=1）的提案拒绝，
// 问过且主人又说过话（offered=2）的放行；参数错 / 未知 id 明确报错。只走 discard，不改技能清单。
#[tokio::test]
async fn sweep_evolution_decide_gated() {
    use tauri::Manager;
    let (_app, app) = sweep_app("com.yeli.sweep.evo");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();
    app.manage(crate::skill_evolution::EvolutionStore::new());
    let proposal = |id: &str, offered: u32| crate::skill_evolution::SkillProposal {
        id: id.into(),
        action: "create".into(),
        name: format!("sweep-{id}"),
        description: "d".into(),
        content: "c".into(),
        rationale: "r".into(),
        confidence: 0.8,
        source_tasks: vec![],
        created_at: 0,
        offered,
    };
    crate::skill_evolution::stage_proposal_for_test(&app, proposal("asked", 1));
    crate::skill_evolution::stage_proposal_for_test(&app, proposal("answered", 2));

    let err = call(
        &app,
        "evolution_decide",
        r#"{"id":"asked","decision":"adopt"}"#,
        &ws_path,
    )
    .await
    .expect_err("刚问出口的提案不得替主人采纳");
    assert!(err.contains("还没等到"), "err={err}");
    let out = call(
        &app,
        "evolution_decide",
        r#"{"id":"answered","decision":"discard"}"#,
        &ws_path,
    )
    .await
    .expect("问过且主人表态后应放行");
    assert!(out.contains("已放弃"), "out={out}");
    call(
        &app,
        "evolution_decide",
        r#"{"id":"answered","decision":"discard"}"#,
        &ws_path,
    )
    .await
    .expect_err("已处理的提案再次裁决必须报错");
    call(
        &app,
        "evolution_decide",
        r#"{"id":"asked","decision":"maybe"}"#,
        &ws_path,
    )
    .await
    .expect_err("decision 只认 adopt / discard");
    cleanup(&app);
}
