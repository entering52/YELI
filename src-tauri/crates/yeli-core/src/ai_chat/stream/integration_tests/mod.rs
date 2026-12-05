//! `stream.rs` 集成测试（自原内联 `mod integration_tests` 迁出；测试体逐字未改，按主题分文件；
//! 原有的 `stream_usage_tests` 保持不动）。

use super::*;
// 生产段已不再 emit agent 状态（取消路径的 idle 随旧消费者删除，改由调用方发），
// 但探针要监听该通道做三通道顺序比对 —— 故只在测试模块内引入。
use crate::events::EVENT_AGENT_STATE;

mod mock_stream;
mod probe_behaviors;
mod probe_golden;

// usage 记账 + budget 钩子契约（2026-11-02 搬出为独立文件：stream.rs 已顶
// file-size 棘轮基线，budget 熔断接线需要腾行数；经 `use super::*` 共享本模块作用域）
mod stream_usage_tests;

/// Build an in-memory reqwest::Response from an SSE body string.
fn make_response(sse_body: &str) -> reqwest::Response {
    let http_res = http::Response::builder()
        .status(200)
        .header("Content-Type", "text/event-stream")
        .header("Content-Length", sse_body.len())
        .body(reqwest::Body::from(sse_body.to_owned()))
        .unwrap();
    reqwest::Response::from(http_res)
}

/// ② 流中 ToolCall（参数分两个 delta 累加并正常闭合）
const MIDSTREAM_TOOLCALL_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"查询中"}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_p2","function":{"name":"get_weather","arguments":"{\"city\""}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":": \"NYC\"}"}}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}

data: {"usage":{"prompt_tokens":7,"completion_tokens":11}}

data: [DONE]
"#;

/// 观测到的单条事件（三通道共用同一 Vec：`emit` 同步分发 → Vec 顺序即真实时序）
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProbeEv {
    kind: &'static str,
    payload: String,
}

/// `TurnPartsRegistry` 快照（`read_clear` 是唯一读取口且破坏性 → 每次运行后立即取）
#[derive(Clone, Debug, PartialEq, Eq)]
struct PartsSnap {
    text_len: usize,
    reasoning: String,
    marks: Vec<(String, String, String, usize, String)>,
}

/// 一次运行的全部可观测产物
#[derive(Debug, PartialEq)]
struct ProbeObs {
    events: Vec<ProbeEv>,
    /// 旧：`full_reply`；新：`outcome.text`
    text: String,
    partial: String,
    tool_calls: Vec<String>,
    parts: Option<PartsSnap>,
    cancelled: bool,
    /// `ModelStepOutcome::early_exit`。`None` = 该次运行没有 outcome（旧初始实现无此概念 /
    /// FailTurn 直接 Err）——它只驱动**反馈侧**调用方，故差分时代不参与旧 ↔ 新比对
    ///（旧初始实现无此概念，只能恒 None），
    /// 但 golden 必须冻住它：翻掉它会让反馈轮少走 `finish()` 补漏。
    early_exit: Option<bool>,
    err: Option<(YeliErrorCode, String)>,
}

fn snap_parts(reg: &crate::session_loop::types::TurnPartsRegistry, rid: &str) -> Option<PartsSnap> {
    reg.read_clear(rid).map(|p| PartsSnap {
        text_len: p.text_len,
        reasoning: p.reasoning.into_iter().map(|r| r.text).collect(),
        marks: p
            .marks
            .into_iter()
            .map(|m| (m.id, m.name, m.args, m.offset, m.status))
            .collect(),
    })
}

/// 用 `wrap_stream` 组装内存响应（既有 `make_response` 只能造"已完整"的 body，
/// 覆盖不到超时/断流/分段三类样本）
fn wrap_body<S>(stream: S) -> reqwest::Response
where
    S: futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static,
{
    let http_res = http::Response::builder()
        .status(200)
        .header("Content-Type", "text/event-stream")
        .body(reqwest::Body::wrap_stream(stream))
        .expect("build probe response");
    reqwest::Response::from(http_res)
}

type ProbeItem = Result<Vec<u8>, std::io::Error>;

fn probe_chunk(s: &str) -> ProbeItem {
    Ok(s.as_bytes().to_vec())
}

/// 探针 app：mock 运行时 + `TurnPartsRegistry` + 三通道事件收集
struct ProbeApp {
    _app: tauri::App<tauri::test::MockRuntime>,
    handle: tauri::AppHandle<tauri::test::MockRuntime>,
    events: Arc<Mutex<Vec<ProbeEv>>>,
    registry: crate::session_loop::types::TurnPartsRegistry,
}

impl ProbeApp {
    fn new() -> Self {
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let registry = crate::session_loop::types::TurnPartsRegistry::default();
        app.handle().manage(registry.clone());
        let events = Arc::new(Mutex::new(Vec::new()));
        use tauri::Listener;
        for (kind, ev_name) in [
            ("stream", EVENT_STREAM),
            ("emotion", EVENT_EMOTION_TRIGGER),
            ("agent", EVENT_AGENT_STATE),
        ] {
            let sink = events.clone();
            app.listen(ev_name, move |e| {
                if let Ok(mut g) = sink.lock() {
                    g.push(ProbeEv {
                        kind,
                        payload: e.payload().to_string(),
                    });
                }
            });
        }
        Self {
            handle: app.handle().clone(),
            _app: app,
            events,
            registry,
        }
    }

    /// 扩展监听：看到首个 `TextDelta` 就置 cancel 并放行第二段 —— 真实「用户中途点停止」
    /// 时序，零 sleep 竞态（emit 同步分发 → 取消一定发生在读第二段之前）
    fn cancel_on_first_text_delta(&self, cancel: CancelToken, gate: Arc<tokio::sync::Notify>) {
        use tauri::Listener;
        self._app.listen(EVENT_STREAM, move |e| {
            let Ok(env) = serde_json::from_str::<StreamEventEnvelope>(&e.payload().to_string())
            else {
                return;
            };
            if matches!(env.event, YeliStreamEvent::TextDelta { .. }) {
                cancel.cancel();
                gate.notify_one();
            }
        });
    }

    /// 取出并清空本次运行收集到的事件
    fn drain(&self) -> Vec<ProbeEv> {
        let mut g = self.events.lock().expect("probe events lock");
        std::mem::take(&mut *g)
    }

    /// 追加一个 `EVENT_BROADCAST_LOG` 监听（`emit_log` 的落点）——差异维 ⑩ 用。
    /// 返回收集槽（注册后运行的日志都进这个槽）。
    fn watch_logs(&self) -> Arc<Mutex<Vec<String>>> {
        use tauri::Listener;
        let sink: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink2 = sink.clone();
        self._app
            .listen(crate::events::EVENT_BROADCAST_LOG, move |e| {
                if let Ok(mut g) = sink2.lock() {
                    g.push(e.payload().to_string());
                }
            });
        sink
    }

    /// 仅 `EVENT_STREAM` 通道、反序列化后的事件序列（断言变体用）
    fn stream_events(evs: &[ProbeEv]) -> Vec<YeliStreamEvent> {
        evs.iter()
            .filter(|e| e.kind == "stream")
            .filter_map(|e| serde_json::from_str::<StreamEventEnvelope>(&e.payload).ok())
            .map(|env| env.event)
            .collect()
    }
}

fn probe_request(rid: &str) -> ChatRequest {
    ChatRequest {
        session_id: "probe".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "probe".into(),
            name: "probe".into(),
            provider: String::new(),
            base_url: "http://127.0.0.1:1".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-probe".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: rid.into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    }
}

fn ser_ev(e: &YeliStreamEvent) -> String {
    serde_json::to_string(e).unwrap_or_default()
}

fn probe_params_initial<'a>(
    full_reply: &'a mut String,
    partial: &'a Arc<Mutex<String>>,
) -> ModelStepParams<'a> {
    ModelStepParams {
        tool_call_emit: ToolCallEmit::CollectOnly,
        finish_policy: FinishPolicy::CollectAndStrip,
        transport_error: TransportErrorPolicy::FailTurn,
        cancel_order: CancelOrder::CancelFirst,
        round: 0,
        log_prefix: None,
        full_reply: Some(full_reply),
        partial_buf: Some(partial),
        chunk_timeout: SSE_CHUNK_TIMEOUT,
    }
}

/// 反馈参数组（**必须与生产调用点逐字段一致** —— 由 `test_probe_params_mirror_production_call_sites`
/// 自检锚守住；本类缺陷曾真实发生过：测试助手自己硬编码了一份生产上已不存在的配置，
/// golden 照旧通过，绿得毫无意义）
fn probe_params_feedback(round: u32) -> ModelStepParams<'static> {
    ModelStepParams {
        tool_call_emit: ToolCallEmit::EmitNow,
        finish_policy: FinishPolicy::EmitAllRaw,
        transport_error: TransportErrorPolicy::KeepPartial,
        // 2026-09-19 刀 4：反馈轮从 `ChunkFirst` 改为 `CancelFirst`（两生产调用点同值）
        cancel_order: CancelOrder::CancelFirst,
        round,
        log_prefix: Some("[feedback] "),
        full_reply: None,
        partial_buf: None,
        chunk_timeout: SSE_CHUNK_TIMEOUT,
    }
}

/// 新实现 + 主路径参数组运行一次并收敛为 `ProbeObs`
async fn run_new_initial(
    app: &ProbeApp,
    rid: &str,
    response: reqwest::Response,
    cancel: &CancelToken,
) -> ProbeObs {
    let request = probe_request(rid);
    let mut full_reply = String::new();
    let partial = Arc::new(Mutex::new(String::new()));
    let r = model_step_with_response::<tauri::test::MockRuntime>(
        &app.handle,
        &request,
        response,
        probe_params_initial(&mut full_reply, &partial),
        cancel,
        StepStrategy::OpenAI,
    )
    .await;
    obs_from(app, rid, r, full_reply, &partial)
}

/// 把新实现的结果收敛为 `ProbeObs`（含 registry 快照与 partial_buf）
fn obs_from(
    app: &ProbeApp,
    rid: &str,
    r: Result<ModelStepOutcome, YeliError>,
    full_reply: String,
    partial: &Arc<Mutex<String>>,
) -> ProbeObs {
    let events = app.drain();
    let parts = snap_parts(&app.registry, rid);
    let partial = partial.lock().map(|g| g.clone()).unwrap_or_default();
    match r {
        Ok(out) => ProbeObs {
            events,
            text: out.text,
            partial,
            tool_calls: out.tool_calls.iter().map(ser_ev).collect(),
            parts,
            cancelled: out.cancelled,
            early_exit: Some(out.early_exit),
            err: None,
        },
        Err(e) => ProbeObs {
            events,
            text: full_reply,
            partial,
            tool_calls: Vec::new(),
            parts,
            cancelled: false,
            early_exit: None,
            err: Some((e.code, e.message)),
        },
    }
}

/// 归一化签名（**golden 的载体**）：把一次运行的全部可观测产物摊平成逐行文本，
/// 供「逐字节冻结」断言。`{:?}`（Rust 转义）用于可能含真实换行的字段，保证单行可比。
fn golden_signature(obs: &ProbeObs) -> String {
    let mut out = String::new();
    for e in &obs.events {
        out.push_str(&format!("ev {}|{}\n", e.kind, e.payload));
    }
    out.push_str(&format!("text|{:?}\n", obs.text));
    out.push_str(&format!("partial|{:?}\n", obs.partial));
    for (i, tc) in obs.tool_calls.iter().enumerate() {
        out.push_str(&format!("tool_call[{i}]|{tc:?}\n"));
    }
    match &obs.parts {
        Some(p) => {
            out.push_str(&format!("parts.text_len|{}\n", p.text_len));
            out.push_str(&format!("parts.reasoning|{:?}\n", p.reasoning));
            for (i, m) in p.marks.iter().enumerate() {
                out.push_str(&format!("parts.mark[{i}]|{m:?}\n"));
            }
        }
        None => out.push_str("parts|none\n"),
    }
    out.push_str(&format!("cancelled|{}\n", obs.cancelled));
    out.push_str(&format!("early_exit|{:?}\n", obs.early_exit));
    match &obs.err {
        Some((code, msg)) => out.push_str(&format!("err|{code:?}|{msg:?}\n")),
        None => out.push_str("err|none\n"),
    }
    out
}

fn assert_golden(tag: &str, obs: &ProbeObs, golden: &str) {
    // 反向守卫：golden 本身不得退化（空串 / 只剩尾部标量行都算）
    assert!(
        golden.contains("ev "),
        "{tag}: golden 退化了（缺 `ev ` 事件行）—— 期望值不能被削成空断言"
    );
    assert!(
        golden.contains("err|") && golden.contains("cancelled|"),
        "{tag}: golden 缺尾部标量行（cancelled/err）"
    );
    let sig = golden_signature(obs);
    assert_eq!(
        sig, golden,
        "{tag}: 归一化签名与冻结 golden 不一致（事件序列 / 文本落点 / registry 快照 / \
             cancelled / early_exit / err 逐字节比对）"
    );
}
