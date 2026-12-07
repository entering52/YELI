// usage 探针与回合遥测记账：本采样轮的 Usage 事件 → ContextManager（auto-compact 数据源 + Per-turn Meter）。

use std::sync::Arc;

use tauri::{AppHandle, Listener};

use crate::ai_chat::types::{StreamEventEnvelope, YeliStreamEvent};
use crate::events::EVENT_STREAM;
use crate::runtime::protocol::ThreadEvent;
use crate::runtime::session::Session;

/// usage 探针（本采样轮: EVENT_STREAM Usage 按 request_id 过滤）。
/// register 后捕获 Usage 事件，record_usage 读取并注销监听（run_turn 循环内成对调用）。
pub(super) struct UsageProbe {
    id: tauri::EventId,
    captured: Arc<std::sync::Mutex<UsageSnapshot>>,
}

/// 探针捕获的最终 Usage 帧（最后一次采样的真值）。
/// `cache_read`: `None` = 供应商没返回缓存读数据；`cache_write` 沿用 0 = 未返回。
#[derive(Debug, Default, Clone, Copy)]
struct UsageSnapshot {
    input: u64,
    output: u64,
    cache_read: Option<u64>,
    cache_write: u64,
}

impl UsageProbe {
    pub(super) fn register<R: tauri::Runtime>(app: &AppHandle<R>, turn_id: &str) -> Self {
        let captured = Arc::new(std::sync::Mutex::new(UsageSnapshot::default()));
        let cap = captured.clone();
        let turn = turn_id.to_string();
        let id = app.listen(EVENT_STREAM, move |event| {
            let Ok(envelope) = serde_json::from_str::<StreamEventEnvelope>(event.payload()) else {
                return;
            };
            if envelope.request_id != turn {
                return;
            }
            if let YeliStreamEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                ..
            } = &envelope.event
            {
                if let Ok(mut g) = cap.lock() {
                    *g = UsageSnapshot {
                        input: *input_tokens as u64,
                        output: *output_tokens as u64,
                        cache_read: cache_read_tokens.map(u64::from),
                        cache_write: cache_write_tokens.unwrap_or(0) as u64,
                    };
                }
            }
        });
        Self { id, captured }
    }
}

/// 回合结束: 读探针捕获的 usage 记入 ContextManager（token 驱动 auto-compact 数据源），
/// 同时记入回合遥测（缓存读/写 + 回合耗时）与 Per-turn Meter 采样（`record_turn_sample` 一次到位）。
pub(super) async fn record_usage<R: tauri::Runtime>(
    sess: &Session,
    probe: &UsageProbe,
    app: &AppHandle<R>,
    elapsed_ms: u64,
) {
    let u = *probe.captured.lock().unwrap_or_else(|p| p.into_inner());
    if u.input > 0 || u.output > 0 {
        {
            let mut ctx = sess.context().lock().await;
            ctx.record_turn_sample(u.input, u.output, u.cache_read, u.cache_write, elapsed_ms);
        }
        sess.send_event(ThreadEvent::TokenCount {
            thread_id: sess.thread_id.clone(),
            input_tokens: u.input,
            output_tokens: u.output,
        });
    }
    app.unlisten(probe.id);
}
