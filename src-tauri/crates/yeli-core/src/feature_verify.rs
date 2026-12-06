//! 功能验证（2026-08-18）— 三大用户路径端到端验收（tauri mock runtime + 真实文件/真实 git 进程）
//!
//! 1. show_float：浮窗创建 focusable=false（不抢焦点）→ shown；5s 内第二次 blocked；参数 fail-closed
//! 2. Git 项目树：真实 git 仓库新提交 → record_if_committed 生成「项目→任务→agent→commit」节点 → 持久化/恢复
//! 3. 自我进化：harvest 落盘 → 循环证据不足短路（不触发 LLM）→ staging adopt 写入技能列表 + 备份 + staging 清空
//!
//! 复用 real_machine_verify.rs 的带 identifier mock app 模式（app_data_dir 真实可用，
//! 测试结束自动清理，不污染生产数据目录）。

use tauri::test::MockRuntime;
use tauri::{AppHandle, Manager};

/// 带 identifier + store 插件的 mock app（app_data 隔离：identifier 唯一 → 目录唯一）
fn mock_app(identifier: &str, with_store_plugin: bool) -> AppHandle<MockRuntime> {
    let ctx = tauri::Context::new(
        tauri::Config {
            schema: None,
            product_name: Default::default(),
            main_binary_name: Default::default(),
            version: Default::default(),
            identifier: identifier.to_string(),
            app: tauri::utils::config::AppConfig {
                with_global_tauri: false,
                windows: Vec::new(),
                security: Default::default(),
                tray_icon: None,
                macos_private_api: false,
                enable_gtk_app_id: false,
            },
            bundle: Default::default(),
            build: Default::default(),
            plugins: Default::default(),
        },
        Box::new(tauri::test::noop_assets()),
        None,
        None,
        tauri::PackageInfo {
            name: "feature-verify".into(),
            version: "0.1.0".parse().unwrap(),
            authors: "yeli",
            description: "feature verify",
            crate_name: "yeli",
        },
        tauri::Pattern::Brownfield,
        tauri::ipc::RuntimeAuthority::new(
            Default::default(),
            tauri::utils::acl::resolved::Resolved::default(),
        ),
        None,
    );
    let builder = tauri::test::mock_builder();
    // ConfigManager 依赖 tauri-plugin-store（evolution adopt 写技能列表）
    let builder = if with_store_plugin {
        builder.plugin(tauri_plugin_store::Builder::new().build())
    } else {
        builder
    };
    let app = builder.build(ctx).expect("mock app build failed");
    let handle = app.handle();
    // mock app 不跑 setup —— 数据目录需手动创建（生产由启动装配创建）
    if let Ok(dir) = handle.path().app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
    }
    handle.clone()
}

/// 清理测试数据目录（幂等）
fn cleanup(handle: &AppHandle<MockRuntime>) {
    if let Ok(dir) = handle.path().app_data_dir() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ── 1. show_float：全屏位置浮窗，永不抢焦点 ──────────────────────

#[tokio::test]
async fn show_float_window_never_steals_focus() {
    let _store_lock = crate::config::test_store_lock();
    // show_float 末端读真机沉浸态：pin 成非全屏，真机全屏/放映/会议不再误红（拆 §7.296 引信）
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    let app = mock_app("com.yeli.verify.float", false);
    use crate::ai_chat::tools::float_window::{
        execute_show_float_tool, reset_rate_limit_for_test, FLOAT_WINDOW_LABEL,
    };

    reset_rate_limit_for_test();

    // 首次调用：shown + 浮窗惰性创建
    let r1 = execute_show_float_tool(
        &app,
        r#"{"content":"任务完成提醒","style":"notice","position":"top_right"}"#,
    )
    .await
    .expect("首次合法调用应成功");
    assert!(r1.starts_with("shown:"), "首次应显示: {r1}");

    let win = app
        .get_webview_window(FLOAT_WINDOW_LABEL)
        .expect("浮窗应已创建");
    // focusable(false) 在 ensure_float_window 构建期硬编码（无运行时 getter）；
    // 此处验证等价契约：窗口可见、且显示后未持有焦点（不抢用户当前交互）
    assert!(win.is_visible().unwrap_or(false), "浮窗应可见");
    assert!(
        !win.is_focused().unwrap_or(false),
        "显示浮窗不应持有焦点（不抢鼠标/键盘）"
    );

    // 5s 内第二次：频率限制 blocked（防骚扰，不弹第二个窗）
    let r2 = execute_show_float_tool(&app, r#"{"content":"又一次提醒"}"#)
        .await
        .expect("频率限制走 Ok(blocked:) 而非 Err");
    assert!(r2.starts_with("blocked:"), "应触发频率限制: {r2}");

    // 参数校验 fail-closed
    assert!(execute_show_float_tool(&app, r#"{"content":"  "}"#)
        .await
        .is_err());
    assert!(
        execute_show_float_tool(&app, r#"{"content":"x","style":"invalid"}"#)
            .await
            .is_err()
    );
    assert!(
        execute_show_float_tool(&app, r#"{"content":"x","position":"invalid"}"#)
            .await
            .is_err()
    );

    cleanup(&app);
}

// ── 2. Git 项目树：真实 git 仓库提交 → 历史节点 → 持久化/恢复 ────

#[test]
fn git_history_tree_records_real_commits() {
    use crate::git_history::{self, GitHistoryEntry, GitHistoryStore};

    let app = mock_app("com.yeli.verify.git", false);
    app.manage(GitHistoryStore::new());

    // 真实 git 仓库（本地身份配置，不依赖全局 git config）
    let tmp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(tmp.path())
            .args(args)
            .output()
            .expect("git 可执行")
    };
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "verify@yeli.test"][..],
        &["config", "user.name", "yeli-verify"][..],
        &["commit", "--allow-empty", "-q", "-m", "init: baseline"][..],
    ] {
        let out = git(args);
        assert!(
            out.status.success(),
            "git {:?} 失败: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let head_before = git_history::git_head(tmp.path()).expect("HEAD 应可读");

    // 场景 1：无新提交 → 不生成节点
    git_history::record_if_committed(
        &app,
        tmp.path(),
        Some(&head_before),
        "T0",
        "无变化任务",
        "codex",
    );
    assert!(
        app.state::<GitHistoryStore>().list().is_empty(),
        "HEAD 未变化不应生成节点"
    );

    // 场景 2：Agent 提交 1 个 commit → 生成「项目→任务→agent→commit」节点
    let out = git(&["commit", "--allow-empty", "-q", "-m", "feat: 交付功能 X"]);
    assert!(out.status.success());
    git_history::record_if_committed(
        &app,
        tmp.path(),
        Some(&head_before),
        "T1",
        "实现功能 X",
        "codex",
    );

    let list = app.state::<GitHistoryStore>().list();
    assert_eq!(list.len(), 1, "恰生成 1 个历史节点");
    let e: &GitHistoryEntry = &list[0];
    assert_eq!(e.task_id, "T1");
    assert_eq!(e.agent, "codex");
    assert_eq!(e.objective, "实现功能 X");
    assert_eq!(e.commits_count, 1, "before..after 恰好 1 个新提交");
    assert_eq!(e.commit_message, "feat: 交付功能 X");
    assert_eq!(
        e.project_name,
        tmp.path().file_name().unwrap().to_string_lossy(),
        "项目名 = 目录名（树的主键）"
    );
    assert_ne!(e.commit, head_before, "记录的是新 HEAD");

    // 持久化 → 「重启」恢复（前端 gitProjectTree 的数据源）
    let data_dir = app.path().app_data_dir().unwrap();
    assert!(
        data_dir.join("git_history.json").exists(),
        "append 应持久化到磁盘"
    );
    let store2 = GitHistoryStore::new();
    store2.restore(&data_dir);
    let restored = store2.list();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].task_id, "T1");

    cleanup(&app);
}

// ── 3. 自我进化：harvest → 循环短路 → adopt 生效 ─────────────────
#[tokio::test]
async fn evolution_harvest_cycle_and_adopt() {
    use crate::config::ConfigManager;
    use crate::skill_evolution::{self, EvolutionStore, SkillProposal};
    // 技能清单键的单一真相源（= 前端设置页读写、LLM 注入读取的同一键）。
    // 2026-09-11 前本测试用 skill_evolution 自带的旧键副本读取，与 UI 实际键
    // 不同却仍「通过」——因为写入与读取用了同一个错误键。改用共享常量后，
    // 本断言才真正等价于「adopt 产出对 UI 可见」。
    use crate::ai_chat::tools::skill_tool::SKILLS_LIST_KEY;

    let app = mock_app("com.yeli.verify.evo", true);
    app.manage(EvolutionStore::new());
    app.manage(ConfigManager::from_app(&app).expect("ConfigManager 构建失败"));

    // 1. harvest：委托任务终结记录入库 + 落盘
    skill_evolution::record_harvest(
        &app,
        "T1",
        "为项目接入插件系统",
        "codex",
        "completed",
        "完成 manifest 校验与加载",
        &[],
    );
    skill_evolution::record_harvest(
        &app,
        "T2",
        "修复 shell 超时问题",
        "codex",
        "failed",
        "超时未收敛",
        &["timeout after 30s".to_string()],
    );
    let data_dir = app.path().app_data_dir().unwrap();
    assert!(
        data_dir.join("evolution_harvest.json").exists(),
        "harvest 应持久化"
    );

    // 2. 进化循环：证据不足短路（2/3，不触发 LLM —— 测试无网络依赖）
    let report = skill_evolution::evolution_run_cycle(app.clone()).await;
    assert_eq!(report.harvested, 2);
    let err = report.error.expect("证据不足应返回 error 报告");
    assert!(err.contains("证据不足"), "报告应说明证据不足: {err}");
    assert_eq!(report.accepted, 0);

    // 3. adopt：植入 staging 提案 → 采纳 → 技能列表写入 + 备份生成 + staging 清空
    let content = "提交前必须运行 cargo test 与前端测试。测试失败时禁止提交：先修复失败项，全量通过后再提交。".to_string();
    skill_evolution::stage_proposal_for_test(
        &app,
        SkillProposal {
            id: "p_test_1".into(),
            action: "create".into(),
            name: "test-before-commit".into(),
            description: "提交前跑全量测试".into(),
            content: content.clone(),
            rationale: "基于 T1/T2".into(),
            confidence: 0.9,
            source_tasks: vec!["T1".into(), "T2".into()],
            created_at: 0,
            offered: 0,
        },
    );
    let adopted =
        skill_evolution::evolution_adopt(app.clone(), "p_test_1".into()).expect("adopt 应成功");
    assert_eq!(adopted.name, "test-before-commit");

    // 技能列表写入（SKILLS_LIST_KEY = 前端设置页与 LLM 注入读取的同一键 → 对 UI 可见）
    let cm = app.state::<ConfigManager<MockRuntime>>();
    let skills: Vec<serde_json::Value> = cm.get(SKILLS_LIST_KEY).unwrap_or_default();
    assert_eq!(skills.len(), 1, "adopt 后技能列表应有 1 项");
    assert_eq!(skills[0]["name"].as_str(), Some("test-before-commit"));
    assert_eq!(skills[0]["content"].as_str(), Some(content.as_str()));
    assert_eq!(skills[0]["category"].as_str(), Some("evolution"));
    // cm（State 引用）无 Drop 实现，借用在最后使用处自然结束（clippy::drop_non_drop）

    // 备份目录生成（adopt 安全契约：可回滚）
    let backups_nonempty = data_dir
        .join("skill_backups")
        .read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    assert!(backups_nonempty, "adopt 前应生成技能列表备份");

    // staging 清空 + 不存在的提案 discard 报错
    assert!(skill_evolution::evolution_staging_list(app.clone()).is_empty());
    assert!(skill_evolution::evolution_discard(app.clone(), "nope".into()).is_err());

    cleanup(&app);
}

// ── 4. PTY 终端：真实 spawn → write → 输出流 → kill（portable-pty/ConPTY）──

#[tokio::test]
async fn pty_terminal_spawn_write_and_kill_real() {
    use crate::exec_runtime::PtyService;

    let app = mock_app("com.yeli.verify.pty", false);
    let pty = PtyService::new();

    // 真实终端会话（shell 自动检测：pwsh → powershell → Git Bash → cmd）
    let info = pty
        .spawn(&app, None, None, 80, 24)
        .await
        .expect("PTY 会话应创建成功");
    assert!(info.running, "新会话应处于运行态");
    assert!(!info.shell.is_empty(), "应记录检测到的 shell");
    assert!(info.pid.is_some(), "应有子进程 pid");

    // 写入命令并等待回显输出（cmd/pwsh/bash 均支持 echo）
    pty.write(&info.id, "echo pty_verify_ok\r\n")
        .await
        .expect("写入应成功");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut echoed = false;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if let Ok((base, data)) = pty.read_from(&info.id, None).await {
            let _ = base;
            let text = String::from_utf8_lossy(&data);
            if text.contains("pty_verify_ok") {
                echoed = true;
                break;
            }
        }
    }
    assert!(echoed, "终端应回显命令输出（15s 内）");

    // 会话列表可见；kill 后退出
    let list = pty.list().await;
    assert!(list.iter().any(|i| i.id == info.id), "会话应在列表中");
    pty.kill(&info.id).await.expect("kill 应成功");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let after = pty.list().await;
    if let Some(i) = after.iter().find(|i| i.id == info.id) {
        assert!(!i.running, "kill 后会话不应运行: {i:?}");
    }

    cleanup(&app);
}
