use super::*;

#[test]
fn desktop_safety_requires_registered_hotkey_and_hides_window_titles() {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let handle = app.handle();
    let missing = desktop_safety_status(handle);
    assert_eq!(missing["available"], false);
    assert_eq!(missing["enabled"], false);
    assert_eq!(missing["targets"], serde_json::json!([]));
    install(handle, false);
    assert_eq!(desktop_safety_status(handle)["available"], false);
    handle.state::<CuaEmergencyHub>().hotkey_error.lock().take();
    assert_eq!(desktop_safety_status(handle)["available"], false);
    *handle.state::<CuaEmergencyHub>().hotkey_error.lock() = Some("注册冲突".into());
    assert_eq!(desktop_safety_status(handle)["reason"], "注册冲突");
    register_cua_plan(
        handle,
        "goal-b",
        TargetSpec {
            title_contains: Some("private-window-content".into()),
            process_name: None,
        },
        vec!["step-b".into()],
    );
    register_cua_plan(
        handle,
        "goal-a",
        TargetSpec {
            title_contains: Some("private-window-content".into()),
            process_name: Some("notepad.exe".into()),
        },
        vec!["step-a".into()],
    );
    let status = desktop_safety_status(handle);
    assert_eq!(
        status["targets"],
        serde_json::json!([
            {"goalId": "goal-a", "app": "notepad.exe"},
            {"goalId": "goal-b", "app": null}
        ])
    );
    assert!(!status.to_string().contains("private-window-content"));
    remove_cua_plan(handle, "goal-a");
    assert_eq!(
        desktop_safety_status(handle)["targets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn desktop_safety_reads_enabled_without_changing_authorization() {
    let _guard = crate::config::test_store_lock();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let handle = app.handle();
    handle.manage(crate::config::ConfigManager::from_app(handle).unwrap());
    let config = handle.state::<crate::config::ConfigManager<tauri::test::MockRuntime>>();
    assert_eq!(
        desktop_safety_status(handle)["enabled"],
        true,
        "CFG_ENABLED 未配置时默认开启"
    );
    config
        .set_raw(crate::embodiment::gui::CFG_ENABLED, serde_json::json!(true))
        .unwrap();
    assert_eq!(desktop_safety_status(handle)["enabled"], true);
    config
        .set_raw(
            crate::embodiment::gui::CFG_ENABLED,
            serde_json::json!(false),
        )
        .unwrap();
    assert_eq!(desktop_safety_status(handle)["enabled"], false);
}

use crate::embodiment::gui::model::{ActionPath, GuiAction, Rect, UiNode, UiTree};
use crate::embodiment::gui::provider::{
    ActionExecutor, AuthorizationProbe, CuaError, CuaRuntimeDeps, Decision, ReadbackSelector,
    StepDecider, UiProvider,
};
use crate::embodiment::gui::refs::ElementBinding;
use crate::embodiment::gui::safety::{ActionBudget, GuiPolicy};
use std::time::Instant;

fn mock_handle() -> tauri::AppHandle<tauri::test::MockRuntime> {
    let app = tauri::test::mock_app();
    app.handle().clone()
}

/// 测试锚（缺陷 K，realtest4）：急停闩锁必须在**回合开始时被消费**——
/// 真机观察：按过一次 Ctrl+Alt+F12 后，所有新建桌面任务在首个检查点被
/// 「急停已触发」秒取消，≥8 分钟不解除（一次急停=永久禁用桌面任务）。
/// 修复语义：急停只对按下时刻在跑的目标生效；新回合开始时把遗留触发位
/// 原子消费掉，新回合的第一个检查点读到的是干净的急停令。
#[tokio::test(flavor = "multi_thread")]
async fn stale_hotkey_latch_consumed_at_turn_start() {
    let app = tauri::test::mock_app();
    let handle: tauri::AppHandle<tauri::test::MockRuntime> = app.handle().clone();
    // 手工装 hub（不走 install——不真注册热键，只测闩锁消费语义）
    let hub = CuaEmergencyHub {
        stop: EmergencyStop::shared(),
        _hotkey: None,
        hotkey_error: StdMutex::new(None),
    };
    let stop = hub.stop.clone();
    app.manage(hub);
    // 模拟「上一次急停」——按下时没有在跑的回合，触发位遗留
    stop.trigger("急停热键触发（遗留）");
    assert!(stop.is_triggered(), "前置：历史触发存在");
    // 新回合开始 → 消费
    consume_stale_hotkey_latch(&handle);
    assert!(
        !stop.is_triggered(),
        "回合开始必须消费历史急停——否则新目标在首个检查点被秒取消"
    );
    // 二次消费幂等（无历史触发时不误吞**新**触发：此刻还没人再按）
    consume_stale_hotkey_latch(&handle);
    assert!(!stop.is_triggered());
    // 回合开始之后按下急停 → 不被消费吃掉（watcher 负责转发，此处验证
    // consume 只在回合开始那一次生效）
    stop.trigger("回合内按下");
    assert!(stop.is_triggered(), "回合内的触发必须保留给 watcher 捕获");
}

/// 测试锚（任务书③）：撤销授权后，下一个动作在循环边界立刻被拒
/// （真实 run_atomic_step + 授权探测翻转：先通过、后撤销 → 立刻 Suspended）。
#[tokio::test(flavor = "multi_thread")]
async fn revoked_authorization_rejects_next_action_immediately() {
    struct RevocableAuth {
        revoked: Arc<AtomicBool>,
    }
    impl AuthorizationProbe for RevocableAuth {
        fn is_authorized(&self) -> bool {
            !self.revoked.load(Ordering::SeqCst)
        }
    }
    struct AlwaysDone;
    impl StepDecider for AlwaysDone {
        fn decide(
            &self,
            _t: &UiTree,
            _h: &[crate::embodiment::gui::model::ActionRecord],
        ) -> Decision {
            Decision::Done {
                summary: "步骤完成".into(),
            }
        }
    }
    struct NullExecutor;
    impl ActionExecutor for NullExecutor {
        fn execute(
            &self,
            _a: &GuiAction,
            _t: &UiTree,
            _b: Option<&ElementBinding>,
        ) -> Result<ActionPath, CuaError> {
            Ok(ActionPath::UiaPattern)
        }
    }
    struct NotepadProvider;
    impl UiProvider for NotepadProvider {
        fn capture_tree(&self, _t: &TargetSpec, _max_nodes: usize) -> Result<UiTree, CuaError> {
            Ok(UiTree {
                window_title: "记事本 — 未命名".into(),
                process_name: "notepad.exe".into(),
                hwnd: 1,
                pid: 2,
                is_fullscreen: false,
                window_rect: Rect {
                    left: 0,
                    top: 0,
                    right: 800,
                    bottom: 600,
                },
                secure_desktop: false,
                truncated: false,
                total_nodes: 1,
                nodes: vec![UiNode {
                    ref_id: "e1".into(),
                    name: "编辑区".into(),
                    role: "edit".into(),
                    is_password: false,
                    enabled: true,
                    focused: false,
                    rect: Rect {
                        left: 10,
                        top: 10,
                        right: 110,
                        bottom: 40,
                    },
                }],
                generated_at: Instant::now(),
            })
        }
        fn read_back(
            &self,
            _t: &TargetSpec,
            _s: &ReadbackSelector,
            _e: &crate::embodiment::gui::model::ReadExpectation,
        ) -> Result<crate::embodiment::gui::model::Readback, CuaError> {
            Err(CuaError::Uia("测试不回读".into()))
        }
    }
    struct NeverIdle;
    impl crate::embodiment::gui::provider::IdleProbe for NeverIdle {
        fn idle_secs(&self) -> f64 {
            999.0
        }
    }

    let revoked = Arc::new(AtomicBool::new(false));
    let emergency = EmergencyStop::shared();
    let mut policy = GuiPolicy::default();
    let target = TargetSpec {
        title_contains: Some("记事本".into()),
        process_name: None,
    };
    let deps = CuaRuntimeDeps {
        provider: Box::new(NotepadProvider),
        decider: Box::new(AlwaysDone),
        executor: Box::new(NullExecutor),
        idle: Box::new(NeverIdle),
        auth: Box::new(RevocableAuth {
            revoked: revoked.clone(),
        }),
        policy: policy.clone(),
    };
    let mut budget = ActionBudget::new(policy.max_actions_per_task);
    let mut history = vec![];

    // 授权在：动作周期可完成（授权检查在取树/决策之前放行）
    let out1 = run_atomic_step(&deps, &emergency, &target, &mut budget, &mut history);
    assert!(
        matches!(out1, AtomicStepOutcome::Completed { .. }),
        "授权在时应完成: {out1:?}"
    );

    // 撤销授权 → 下一个动作在循环边界立刻被拒（fail-closed，动作前拦截）
    revoked.store(true, Ordering::SeqCst);
    let out2 = run_atomic_step(&deps, &emergency, &target, &mut budget, &mut history);
    match out2 {
        AtomicStepOutcome::Suspended {
            reason: SuspendReason::AuthorizationRevoked,
        } => {}
        other => panic!("撤销授权后下一个动作必须立刻挂起，得到 {other:?}"),
    }
    // 挂起映射到引擎语义：UserPaused 可恢复（同一 verdict_for 通道）
    assert!(matches!(
        verdict_for(&out2, Some(EngineGoalStatus::Running), false),
        CuaTurnVerdict::PauseGoal { .. }
    ));
}

/// 注册表往返：登记 → is_cua_step 命中；注销 → 不命中（幂等、无残留）。
#[tokio::test(flavor = "multi_thread")]
async fn plan_registry_roundtrip() {
    let handle = mock_handle();
    install(&handle, false); // 测试不注册真实全局热键
    register_cua_plan(
        &handle,
        "g-1",
        TargetSpec {
            title_contains: Some("记事本".into()),
            process_name: None,
        },
        vec!["s-1".into(), "s-2".into()],
    );
    assert!(is_cua_step(&handle, "g-1", "s-1"));
    assert!(is_cua_step(&handle, "g-1", "s-2"));
    assert!(
        !is_cua_step(&handle, "g-1", "s-3"),
        "未登记的步骤不归 CUA 管"
    );
    assert!(!is_cua_step(&handle, "g-2", "s-1"), "别的目标不串计划");
    remove_cua_plan(&handle, "g-1");
    assert!(!is_cua_step(&handle, "g-1", "s-1"), "注销后立刻不命中");
    remove_cua_plan(&handle, "g-1"); // 幂等
}

/// Aborted 归属：抢占（引擎已 Paused）→ NoEngineAction；急停热键 → 杀整个目标。
#[test]
fn aborted_maps_preemption_and_hotkey_differently() {
    let outcome = AtomicStepOutcome::Aborted {
        reason: "回合被抢占/取消，CUA 注入中止".into(),
    };
    assert!(matches!(
        verdict_for(&outcome, Some(EngineGoalStatus::Paused), false),
        CuaTurnVerdict::NoEngineAction
    ));
    assert!(matches!(
        verdict_for(&outcome, Some(EngineGoalStatus::Running), false),
        CuaTurnVerdict::CancelGoal { .. }
    ));
    assert!(
        matches!(
            verdict_for(&outcome, Some(EngineGoalStatus::Paused), true),
            CuaTurnVerdict::CancelGoal { .. }
        ),
        "热键急停即使引擎已暂停也要杀目标（硬停语义）"
    );
    assert!(matches!(
        verdict_for(&outcome, None, false),
        CuaTurnVerdict::NoEngineAction
    ));
}
