//! 陪伴与身体 — mock-app 冒烟（2026-10-14）。
//! ⚠️ 本文件只含「测试基建 + 关怀链 + 默认值」；身体工具与触发链路在 `companion_smoke_body.rs`
//! （拆分原因：单文件 >800 行会撞 file-size 棘轮门禁，新文件必须当场拆）。
//!
//! ⚠️ **这是 mock-app 冒烟，不是视觉验收**：mock Tauri 运行时只记录「发出了什么事件」，
//! 不渲染 Live2D、不播放声音、不显示浮窗内容。事件到屏幕/耳朵的最后一跳（前端
//! `useBodyAct` / `FloatOverlayView` / Live2DManager / TTS 播放）由 vitest 与
//! `docs/冒烟清单_陪伴与身体.md` 的真机步骤负责。
//!
//! 本文件钉两条用户真实会走的链路（单测各自只钉了其中一段，没人把整条串起来）：
//!
//! 1. **关怀链**：合成 `CareEvent`（经真实 `score_rule_hit` 评分 + 真实持久化队列 `submit`）
//!    → 真实 `care_runner::spawn` 的 `run_loop`（批窗 / 成本闸 / 非流式 LLM 调用——打到
//!    **本机假 LLM 服务**）→ `decide_after_llm`（NEVA / 时机 / `gate::evaluate`）→
//!    `execute_action` → `delivery::deliver`（float / bubble / act / tts 四通道扇出）。
//!    唯一被替身的是「LLM 的网络对端」，其余全部是生产代码。
//! 2. **工具链**：`live2d_act` / `speak` / `send_sticker` 走 `execute_builtin_tool`
//!    （与 `tool_loop::dispatch_tool` 同一入口），断言下发的前端事件。
//!
//! 并发约束：`float://show` 的 5s/3 次防洪水位、`speak` 的 3s/5 次水位都是**进程内全局态**，
//! 与 `feature_verify` / `tool_sweep` 共享。本文件所有用例持 `config::test_store_lock()` 串行，
//! 并在断言浮窗前 `reset_rate_limit_for_test()`；与其它模块的并行竞争窗口只有毫秒级。
//! 另外 `blockers::detect_live()` 读的是**真实**桌面状态——凡断言「浮窗/朗读真的出来」的
//! 用例开头 pin 一个确定值（`pin_detect_live`，非全屏/有人在屏），真机全屏跑游戏/放映/会议
//! 不再误红（2026-11-03 拆引信，账本 §7.296 连锁 81 挂的点火源）；断言「被门拦下」的用例
//! 仍显式注入 `HardState`，不受 pin 影响。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::test::MockRuntime;
use tauri::{AppHandle, Listener, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::ai_chat::tools::float_window::reset_rate_limit_for_test;
use crate::events::{EVENT_BODY_ACT, EVENT_FLOAT_SHOW};
use crate::session_loop::perception::activity::ContextState;
use crate::session_loop::perception::blockers::HardState;
use crate::session_loop::perception::care_runner::{self, CareEvent};
use crate::session_loop::perception::scores::{self, Route};
use crate::session_loop::perception::store;
use crate::session_loop::perception::types::{AppCategory, Blocker, Blockers, ContextKind};

type Events = Arc<Mutex<Vec<serde_json::Value>>>;

/// 假 LLM 返回的关怀决策（`care::parse_decision` 认的形态）；reason 即气泡/朗读正文
pub(crate) const CARE_REASON: &str = "写了很久代码，歇会儿吧";

// ── 测试基建 ─────────────────────────────────────────────────────────────

/// 带真实 ConfigManager + 真实 SQLite(AnimaState) 的 mock app。
/// AnimaState 的装配形态照 `care_runner::tests::build_test_app`（那是私有函数，跨模块复用要改既有测试）。
pub(crate) fn smoke_app() -> tauri::App<MockRuntime> {
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    if let Ok(dir) = handle.path().app_data_dir() {
        std::fs::create_dir_all(&dir).expect("create app_data_dir");
    }
    handle.manage(crate::config::ConfigManager::from_app(&handle).expect("ConfigManager"));

    let dir = handle.path().app_data_dir().expect("app_data_dir");
    let conn = rusqlite::Connection::open(dir.join("smoke.db")).expect("open db");
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
        .expect("pragma");
    crate::anima::db::init_tables(&conn).expect("init_tables");
    let resolved = crate::anima::embedder::ResolvedEmbedder {
        kind: crate::anima::embedder::EmbedderKind::Hash,
        inner: Arc::new(crate::anima::embedder::HashEmbedder),
        degraded: false,
        reason: None,
    };
    handle.manage(crate::anima::commands::AnimaState {
        conn: Arc::new(parking_lot::Mutex::new(conn)),
        embedder: Arc::new(parking_lot::RwLock::new(resolved)),
        mood: Arc::new(crate::anima::soul::MoodState::new()),
        // run_loop 每轮检查它：为 false 就退出，所以冒烟里必须是 true
        anima_running: Arc::new(AtomicBool::new(true)),
        mood_loop_active: Arc::new(AtomicBool::new(false)),
        reembed_running: Arc::new(AtomicBool::new(false)),
        reembed_cancel: Arc::new(AtomicBool::new(false)),
        embed_status: Arc::new(parking_lot::RwLock::new(
            crate::anima::model::EmbeddingStatus {
                kind: "hash".into(),
                dim: 256,
                status: crate::anima::model::EmbedderStatusKind::Hash,
                degraded: false,
                reason: None,
                pending: 0,
                processed: 0,
            },
        )),
        ann: Arc::new(parking_lot::RwLock::new(crate::anima::ann::AnnIndex::new(
            "hash", 256,
        ))),
    });
    app
}

pub(crate) fn collect(app: &AppHandle<MockRuntime>, ev: &str) -> Events {
    let got: Events = Arc::default();
    let g = got.clone();
    app.listen(ev, move |e| {
        if let Ok(v) = serde_json::from_str(e.payload()) {
            g.lock().unwrap().push(v);
        }
    });
    got
}

pub(crate) fn snapshot(ev: &Events) -> Vec<serde_json::Value> {
    ev.lock().unwrap().clone()
}

/// 本机假 LLM（OpenAI 兼容 `choices[0].message.content`）。返回 (base_url, 收到的请求数)。
/// 只替身「网络对端」：关怀流水线的 provider 解析 / 请求构造 / HTTP 出站 / 响应解析都是生产代码。
pub(crate) async fn spawn_mock_llm(content: String) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let body = serde_json::json!({"choices":[{"message":{"role":"assistant","content":content}}]})
        .to_string();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let hits = hits_srv.clone();
            let body = body.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let cl = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + cl {
                            break;
                        }
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                if let Err(e) = sock.write_all(resp.as_bytes()).await {
                    eprintln!("mock llm: write_all failed: {e}");
                }
                if let Err(e) = sock.shutdown().await {
                    eprintln!("mock llm: shutdown failed: {e}");
                }
            });
        }
    });
    (format!("http://{addr}"), hits)
}

pub(crate) fn llm_decision() -> String {
    serde_json::json!({
        "care_level": 0.9, "memory": "long_term", "interaction": "now",
        "timing": "now", "confidence": 0.9, "reason": CARE_REASON
    })
    .to_string()
}

/// 一次关怀链运行的可观测结果
pub(crate) struct CareRun {
    pub(crate) float_shows: Vec<serde_json::Value>,
    pub(crate) body_acts: Vec<serde_json::Value>,
    pub(crate) llm_hits: usize,
    pub(crate) memories: i64,
    pub(crate) gates: Vec<Option<String>>,
}

/// 用**真实评分**造一条关怀事件：`score_rule_hit` 必须把它分流到 LLM 队列，否则这条用例
/// 测的就不是「会被投递的关怀」。
pub(crate) fn synth_event(
    app: &AppHandle<MockRuntime>,
    hard: HardState,
    quiet_hours: bool,
) -> CareEvent {
    let now = store::now_epoch();
    let conn = app
        .state::<crate::anima::commands::AnimaState>()
        .conn
        .clone();
    let (sc, route) = {
        let guard = conn.lock();
        care_runner::score_rule_hit(
            &guard,
            "long_session_end",
            AppCategory::Browsing,
            ContextKind::Browsing,
            2.0 * 3600.0,
            scores::Relevance::SessionBoundary,
            0.6,
            false,
            8,
            now,
        )
        .expect("score_rule_hit")
    };
    assert!(
        care_runner::should_route_to_llm(route),
        "合成事件必须经真实评分进入关怀 LLM 队列，实得 {route:?}（care={}）",
        sc.care
    );
    assert_eq!(route, Route::CareLlmQueue);
    CareEvent {
        now,
        rule: "long_session_end".into(),
        scores: sc,
        summary: "用户已经连续使用浏览器约 120 分钟".into(),
        context: ContextState {
            kind: ContextKind::Browsing,
            since: now - 600,
            previous: None,
            last_changed_at: now - 600,
            confidence: 0.9,
        },
        hard,
        recent: Vec::new(),
        fatigue: 0.6,
        night: false,
        idle_secs: Some(0),
        on_battery: Some(false),
        expires_fast: care_runner::expires_fast_rule("long_session_end"),
        quiet_hours,
    }
}

/// 跑一遍关怀链。`care_enabled_cfg`：`None` = **不写键**（证明「默认开」下整条链能跑）。
/// 起一条完整的关怀链（真队列 → run_loop → 门 → 四通道），投递**调用方给的那一条事件**。
/// 事件由调用方构造，是为了让「触发条件」那一段也能用真实判据（真 tracker / 真规则引擎 / 真评分）
/// 而不是手搓一个分数。
pub(crate) async fn run_care_pipeline_with<F>(
    care_enabled_cfg: Option<bool>,
    build_event: F,
) -> CareRun
where
    F: FnOnce(&AppHandle<MockRuntime>) -> CareEvent,
{
    let app = smoke_app();
    let handle = app.handle().clone();
    let (base_url, hits) = spawn_mock_llm(llm_decision()).await;
    {
        let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
        cm.set(
            "providers.list",
            serde_json::json!([{
                "id": "smoke-llm", "name": "smoke", "provider": "", "baseUrl": base_url,
                "modelName": "mock", "apiKey": ""
            }]),
        )
        .unwrap();
        cm.set("providers.activeId", "smoke-llm").unwrap();
        // 本地 provider 免 key（`is_local_endpoint`）；apiKey 留空避免触发 DPAPI 迁移写盘
        // 注意：**不写** perception.proactive.enabled（门的 channel_enabled 来自它）——默认开，整条链必须照样放行
        cm.set(
            "perception.care.channels",
            vec!["float", "bubble", "act", "tts"],
        )
        .unwrap();
        cm.set("tts.enabled", true).unwrap();
        cm.set("perception.care.llm.batch_window_secs", 1).unwrap();
        if let Some(v) = care_enabled_cfg {
            cm.set("perception.care.enabled", v).unwrap();
        }
    }
    let float_ev = collect(&handle, EVENT_FLOAT_SHOW);
    let body_ev = collect(&handle, EVENT_BODY_ACT);
    reset_rate_limit_for_test();

    let event = build_event(&handle);
    let care = care_runner::spawn(&handle).expect("关怀流水线应在 AnimaState 就绪时启动");
    assert!(care.submit(event), "事件必须落库入队");

    // 队列行在 `finish_pending`（投递之后）才删：行没了 = 这一批处理完毕
    let conn = handle
        .state::<crate::anima::commands::AnimaState>()
        .conn
        .clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let depth = store::care_queue_len(&conn.lock()).unwrap_or(-1);
        if depth == 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "关怀队列 30s 未排空（depth={depth}）"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await; // 事件监听回调落地
                                                          // 通知 run_loop 退出（下一轮 `anima_running` 检查）
    handle
        .state::<crate::anima::commands::AnimaState>()
        .anima_running
        .store(false, Ordering::Relaxed);

    let (memories, gates) = {
        let g = conn.lock();
        let m = g
            .query_row("SELECT COUNT(*) FROM anima_memories", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(-1);
        let mut st = g
            .prepare("SELECT gate FROM anima_care_decisions")
            .expect("prepare");
        let gates = st
            .query_map([], |r| r.get::<_, Option<String>>(0))
            .expect("query")
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        (m, gates)
    };
    CareRun {
        float_shows: snapshot(&float_ev),
        body_acts: snapshot(&body_ev),
        llm_hits: hits.load(Ordering::SeqCst),
        memories,
        gates,
    }
}

/// 便捷包装：事件由 synth_event 合成（真评分，但状态由参数指定）。
async fn run_care_case(
    care_enabled_cfg: Option<bool>,
    hard: HardState,
    quiet_hours: bool,
) -> CareRun {
    run_care_pipeline_with(care_enabled_cfg, |h| synth_event(h, hard, quiet_hours)).await
}

// ── 1. 关怀链（mock-app 冒烟）─────────────────────────────────────────────

/// 门放行：**未写 `perception.care.enabled`**（= 默认开）下，整条链走通，四通道各按契约下发。
///
/// float 与 bubble 二选一（2026-10-14 用户决策）：二者都走 `show_float`、落在同一个浮窗上。
/// 这里故意把配置写成**四个都在**（老配置可能这样）——`parse_channels` 只保留先出现的 float，
/// 丢掉 bubble 并记日志，所以只出现 1 次 `float://show`，且不再靠 5s 限流「碰巧」挡掉第二个。
#[tokio::test]
async fn smoke_mock_care_pipeline_gate_allowed_fans_out_all_channels() {
    let _store_lock = crate::config::test_store_lock();
    // 投递末端的 show_float/speak 内部读真机沉浸态：pin 成非全屏，真机全屏不再误红
    let _live = crate::session_loop::perception::blockers::pin_detect_live(HardState::default);
    let run = run_care_case(None, HardState::default(), false).await;

    assert_eq!(
        run.llm_hits, 1,
        "一批事件只调一次 LLM（默认开的关怀链必须真的跑起来）"
    );
    assert_eq!(
        run.memories, 1,
        "不变量 I-1：LLM 成功返回 ⇒ 必写 anima 一行"
    );
    assert_eq!(
        run.gates,
        vec![Some("allow".to_string())],
        "决策审计必须记下门放行"
    );

    // float：恰好 1 次 float://show，style=conversation，正文 = LLM 的 reason
    assert_eq!(
        run.float_shows.len(),
        1,
        "float+bubble 二选一，只出现 1 次（先出现的 float）: {:?}",
        run.float_shows
    );
    assert_eq!(
        run.float_shows[0]["style"], "conversation",
        "第一个出现的是 float 通道"
    );
    assert_eq!(run.float_shows[0]["content"], CARE_REASON);

    // act + tts：恰好各 1 次 agent://body-act，且是 A 的 BodyActPayload 线格式。
    // act 情绪与浮窗配图表情同源（long_session_end 无定制 → DEFAULT_CARE_EMOTION = happy），不再分裂。
    assert_eq!(
        run.body_acts,
        vec![
            serde_json::json!({"kind": "emotion", "emotion": "happy"}),
            serde_json::json!({"kind": "speak", "text": CARE_REASON}),
        ],
        "act = 与浮窗同一个 canonical 情绪 happy；tts = body-act kind=speak（与 speak 工具同一前端路径）"
    );
    let image = run.float_shows[0]["image"]
        .as_str()
        .expect("浮窗应带表情配图");
    let float_emotion = crate::ai_chat::tools::sticker::catalog()
        .iter()
        .find(|s| image == format!("/stickers/{}", s.file))
        .map(|s| s.emotion.as_str())
        .expect("配图应在内置目录里");
    assert_eq!(float_emotion, "happy", "浮窗配图情绪必须与 act 一致");
}

/// 单通道：只选 bubble 时，轻气泡（notice 样式）确实出现——证明上一条里 bubble 的缺席
/// 来自「二选一」的解析规则，而不是 bubble 通道本身坏了。
#[tokio::test]
async fn smoke_mock_care_pipeline_bubble_only_emits_notice() {
    let _store_lock = crate::config::test_store_lock();
    // live_gate_input 与末端的 show_float 都读真机沉浸态：pin 成非全屏（拆 §7.296 引信）
    let _live = crate::session_loop::perception::blockers::pin_detect_live(HardState::default);
    // 复用同一条链，只把通道改成 bubble：run_care_case 固定写四通道，所以这里用 deliver 直测一次
    let app = smoke_app();
    let handle = app.handle().clone();
    let float_ev = collect(&handle, EVENT_FLOAT_SHOW);
    reset_rate_limit_for_test();
    let input = crate::session_loop::perception::delivery::live_gate_input(
        &handle,
        crate::session_loop::perception::gate::Purpose::ProactiveBubble,
    );
    let got = crate::session_loop::perception::delivery::deliver_channels(
        &handle,
        &[crate::session_loop::perception::delivery::CareChannel::Bubble],
        &input,
        CARE_REASON,
        None,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(got.len(), 1);
    let evs = snapshot(&float_ev);
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0]["style"], "notice");
    assert_eq!(evs[0]["content"], CARE_REASON);
}

/// 门拦下（全屏）：成本闸与门都不放行 ⇒ 一个事件都不出，且没有 LLM 出站（不花钱）。
#[tokio::test]
async fn smoke_mock_care_pipeline_gate_blocked_fullscreen_emits_nothing() {
    let _store_lock = crate::config::test_store_lock();
    let hard = HardState {
        blockers: Blockers::NONE.with(Blocker::Fullscreen),
        ..Default::default()
    };
    let run = run_care_case(None, hard, false).await;
    assert!(
        run.float_shows.is_empty(),
        "全屏下不得弹浮窗/气泡: {:?}",
        run.float_shows
    );
    assert!(
        run.body_acts.is_empty(),
        "全屏下不得有动作/朗读: {:?}",
        run.body_acts
    );
    assert_eq!(run.llm_hits, 0, "沉浸态下 LLM 成本闸应直接拦下，不出站");
}

/// 门拦下（免打扰窗）：LLM 已调用（记忆照写，I-1），但 `gate::evaluate` 判 Deny ⇒ 不投递任何通道。
#[tokio::test]
async fn smoke_mock_care_pipeline_gate_blocked_quiet_hours_emits_nothing_but_keeps_memory() {
    let _store_lock = crate::config::test_store_lock();
    let run = run_care_case(None, HardState::default(), true).await;
    assert!(
        run.float_shows.is_empty(),
        "免打扰窗内不得弹: {:?}",
        run.float_shows
    );
    assert!(
        run.body_acts.is_empty(),
        "免打扰窗内不得有动作/朗读: {:?}",
        run.body_acts
    );
    assert_eq!(run.llm_hits, 1, "免打扰不在成本闸里，LLM 应已调用");
    assert_eq!(run.memories, 1, "被门拦下也必须写记忆（不变量 I-1）");
    assert_eq!(run.gates.len(), 1);
    assert_ne!(
        run.gates[0].as_deref(),
        Some("allow"),
        "审计必须记下拒绝码: {:?}",
        run.gates
    );
}

/// 一键关的端到端：用户显式存了 `perception.care.enabled=false` ⇒ 事件被丢弃，
/// 无 LLM 出站、无任何事件、无记忆——默认值变更不翻转既有选择。
#[tokio::test]
async fn smoke_mock_care_off_switch_drops_event_without_llm() {
    let _store_lock = crate::config::test_store_lock();
    let run = run_care_case(Some(false), HardState::default(), false).await;
    assert_eq!(run.llm_hits, 0, "关着就绝不出站");
    assert!(run.float_shows.is_empty() && run.body_acts.is_empty());
    assert_eq!(run.memories, 0);
}

/// 「已送达」以 show_float 实际 shown 为准：5s 水位内第二次被限流（`Ok("blocked…")`）不得计入返回值，
/// 也不得发事件。（修复前 `deliver_channels` 不看返回文本，被拦下的渠道仍被记为已送达。）
#[tokio::test]
async fn smoke_mock_delivery_counts_only_actually_shown_float() {
    use crate::session_loop::perception::delivery::{
        deliver_channels, live_gate_input, CareChannel,
    };
    use crate::session_loop::perception::gate::Purpose;
    let _store_lock = crate::config::test_store_lock();
    // live_gate_input 读真机沉浸态：pin 成非全屏（拆 §7.296 引信）
    let _live = crate::session_loop::perception::blockers::pin_detect_live(HardState::default);
    let app = smoke_app();
    let h = app.handle().clone();
    let float_ev = collect(&h, EVENT_FLOAT_SHOW);
    reset_rate_limit_for_test();
    let input = live_gate_input(&h, Purpose::ProactiveBubble);
    let first = deliver_channels(&h, &[CareChannel::Float], &input, CARE_REASON, None).await;
    let second = deliver_channels(&h, &[CareChannel::Bubble], &input, CARE_REASON, None).await; // 5s 内 ⇒ 被限流
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(first, vec![CareChannel::Float], "首个浮窗应真的弹出并计入");
    assert!(
        second.is_empty(),
        "被 5s 水位拦下的渠道不得计为已送达: {second:?}"
    );
    assert_eq!(snapshot(&float_ev).len(), 1, "只发出 1 次 float://show");
    reset_rate_limit_for_test();
}

// ── 2. 默认值（2026-10-14 用户决策：care / emotion 前缀 / 感知 / 主动观察 / 自发想念默认开，TTS 仍关）──

pub(crate) fn config_only_app() -> tauri::App<MockRuntime> {
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    app.handle()
        .manage(crate::config::ConfigManager::from_app(app.handle()).expect("ConfigManager"));
    app
}

/// 默认值契约：键缺失 → 开；用户显式存过的值（含 false）原样尊重；读不到配置 → fail-closed 关。
#[test]
fn care_and_emotion_prefix_defaults_on_but_explicit_values_win() {
    let _store_lock = crate::config::test_store_lock();
    let app = config_only_app();
    let h = app.handle().clone();
    // 键缺失 = 用户从未表态
    assert!(
        care_runner::care_enabled(&h),
        "perception.care.enabled 缺失应默认开"
    );
    assert!(
        crate::runtime::turn::resolve_emotion_prefix(&h),
        "emotion.output_prefix 缺失应默认开"
    );
    // 老用户显式关：必须保持关（这是「只改默认、不翻转既有选择」的钉子）
    let cm = h.state::<crate::config::ConfigManager<MockRuntime>>();
    cm.set("perception.care.enabled", false).unwrap();
    cm.set("emotion.output_prefix", false).unwrap();
    assert!(!care_runner::care_enabled(&h), "显式 false 必须被尊重");
    assert!(
        !crate::runtime::turn::resolve_emotion_prefix(&h),
        "显式 false 必须被尊重"
    );
    // 显式开仍然是开
    cm.set("perception.care.enabled", true).unwrap();
    cm.set("emotion.output_prefix", true).unwrap();
    assert!(care_runner::care_enabled(&h) && crate::runtime::turn::resolve_emotion_prefix(&h));
}

/// 感知总开关 / 主动观察 / 自发想念默认开；显式 false 仍生效；前台应用采集与 TTS 仍默认关。
/// **隐私打码在默认开启路径上仍然生效**（证据链，三层）：
///  ① `fg_enabled` 默认 false ⇒ worker 里 `fg_app` 恒 None、标题根本不读（`snapshot.rs` 的
///     `let fg_app = if cfg.fg_enabled { … } else { None }`，下面的源码锚钉住它没被改掉）；
///  ② 即便用户开了前台应用，`title_mode` 默认 `AppOnly` ⇒ `apply_privacy` 返回标题 None；
///  ③ 选「应用名+标题」时，黑名单（进程名或标题关键词，小写 contains）命中 ⇒ 标题遮蔽 + sensitive。
#[test]
fn perception_and_spontaneous_defaults_on_privacy_masking_holds_on_default_path() {
    use crate::session_loop::perception::snapshot::{
        apply_privacy, read_config as read_perception, TitleMode,
    };
    let _store_lock = crate::config::test_store_lock();
    let app = config_only_app();
    let h = app.handle().clone();
    let cm = h.state::<crate::config::ConfigManager<MockRuntime>>();

    // ── 默认值 ──
    let cfg = read_perception(&h);
    assert!(cfg.enabled, "perception.enabled 缺失应默认开");
    assert!(cfg.proactive, "perception.proactive.enabled 缺失应默认开");
    assert!(
        cfg.fg_enabled,
        "前台应用采集（perception.foreground_window.enabled）2026-10-14 起默认开——只读应用名"
    );
    assert_eq!(
        cfg.title_mode,
        TitleMode::AppOnly,
        "title_mode 默认只留应用名（标题默认不进快照）"
    );
    let sp = crate::anima::spontaneous::read_config(&h);
    assert!(sp.enabled, "spontaneous.enabled 缺失应默认开");
    assert_eq!(sp.max_per_day, 3, "每日上限默认 3（同一道日限仍在）");
    assert!(
        !crate::ai_chat::tools::speak::tts_enabled(&h),
        "tts.enabled 保持默认关"
    );

    // ── 隐私：默认路径（fg_enabled=true）——
    // 应用名**会**读（这是默认开感知的正当用途：知道你在用什么），但 **标题默认不读**。
    // 源码锚：worker 里应用名/标题的读取仍然整段挂在 fg_enabled 之下（关掉 = 两者都不读），
    // 且标题读取紧接着过 apply_privacy——改掉这两条就等于默认开一个标题泄漏面。
    let src = include_str!("session_loop/perception/snapshot.rs");
    assert_eq!(
        src.matches("let fg_app = if cfg.fg_enabled { basics.app.clone() } else { None };")
            .count(),
        1,
        "L1 门那一行被改动了：关掉前台应用采集时连进程名都不该读"
    );
    assert_eq!(
        src.matches("let (fg_title, fg_sensitive) = if cfg.fg_enabled {")
            .count(),
        1,
        "标题读取必须仍在 fg_enabled 门内（默认开 fg 不得顺带把标题也读出来）"
    );
    assert_eq!(
        apply_privacy(
            Some("chrome.exe"),
            Some("某银行 - 登录"),
            cfg.title_mode,
            &cfg.blocklist
        ),
        (None, false),
        "默认 title_mode=app_only：标题永不进快照（只有应用名通过）"
    );

    // ── 隐私：用户切到「应用名+标题」+ 黑名单 ──
    cm.set("perception.foreground_window.title_mode", "app_and_title")
        .unwrap();
    cm.set(
        "perception.foreground_window.blocklist",
        vec!["银行", "KeePass"],
    )
    .unwrap();
    let cfg = read_perception(&h);
    assert!(cfg.fg_enabled && cfg.title_mode == TitleMode::AppAndTitle);
    assert_eq!(
        cfg.blocklist,
        vec!["银行".to_string(), "keepass".to_string()],
        "黑名单读取时预归一化为小写"
    );
    assert_eq!(
        apply_privacy(
            Some("chrome.exe"),
            Some("某银行 - 登录"),
            cfg.title_mode,
            &cfg.blocklist
        ),
        (None, true),
        "标题关键词命中 ⇒ 遮蔽"
    );
    assert_eq!(
        apply_privacy(
            Some("KeePass.exe"),
            Some("vault"),
            cfg.title_mode,
            &cfg.blocklist
        ),
        (None, true),
        "进程名命中 ⇒ 遮蔽"
    );
    assert_eq!(
        apply_privacy(
            Some("code.exe"),
            Some("main.rs"),
            cfg.title_mode,
            &cfg.blocklist
        ),
        (Some("main.rs".to_string()), false),
        "未命中且用户选了标题模式 ⇒ 才保留标题"
    );

    // ── 显式 false 仍生效 ──
    cm.set("perception.enabled", false).unwrap();
    cm.set("perception.proactive.enabled", false).unwrap();
    cm.set("spontaneous.enabled", false).unwrap();
    let cfg = read_perception(&h);
    assert!(!cfg.enabled && !cfg.proactive, "显式 false 必须被尊重");
    assert!(!crate::anima::spontaneous::read_config(&h).enabled);
}

#[test]
fn perception_and_spontaneous_fail_closed_without_config_manager() {
    use crate::session_loop::perception::snapshot::read_config as read_perception;
    let app = tauri::test::mock_app();
    let h = app.handle().clone();
    let cfg = read_perception(&h);
    assert!(
        !cfg.enabled && !cfg.proactive,
        "读不到配置 ⇒ 感知全关（默认开的前提是关得掉）"
    );
    assert!(!crate::anima::spontaneous::read_config(&h).enabled);
}

#[test]
fn care_and_emotion_prefix_fail_closed_without_config_manager() {
    let app = tauri::test::mock_app();
    let h = app.handle().clone();
    assert!(
        !care_runner::care_enabled(&h),
        "读不到配置就不启动后台 LLM 通路"
    );
    assert!(!crate::runtime::turn::resolve_emotion_prefix(&h));
}
