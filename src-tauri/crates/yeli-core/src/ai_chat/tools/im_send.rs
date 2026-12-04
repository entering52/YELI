// L3 Agent 核心 — im_send 工具（IM 主动发送）
// 职责: Rust 侧校验（渠道白名单 + 收件人白名单 + 限流）→ emit im://send-request →
//       hub 前端 IMLifecycle 调 adapter.send() → im_send_result 命令回执 → oneshot 唤醒
// 设计: 往返模式同 ask（request_user_approval）；危险等级 Confirm 且走无条件确认门
//       （tool_loop 的 ask 族判定），以 owner 名义给真人发消息绝不允许 auto 静默放行。
// 规则: R3.2.3 #34/#35（确认门）, R2.4（错误文案不含凭据/内部细节）
use crate::ai_chat::types::ImSendWaiters;
use crate::events::{ImSendRequestPayload, EVENT_IM_SEND_REQUEST};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};
use tokio::time::timeout;

/// 回执等待预算：adapter.send() 的网络调用预算（QQ/微信 fetch 各自 15s 超时，此处留余量）
const SEND_TIMEOUT_SECS: u64 = 20;

/// 限流：每渠道每分钟最多主动发送次数（平台主动消息有配额约束，且防 LLM 刷屏）
const IM_SEND_RATE_LIMIT: usize = 5;
const IM_SEND_RATE_WINDOW: Duration = Duration::from_secs(60);

/// 渠道白名单：只允许已接入的渠道（防 LLM 臆造渠道 ID）。
/// 新渠道接入：前端 channels/index.ts 注册工厂 + 此处加一行。
const KNOWN_CHANNELS: &[&str] = &["qq", "wechat"];

/// 渠道展示名（成功回执文案用）
fn channel_label(channel: &str) -> &'static str {
    match channel {
        "qq" => "QQ",
        "wechat" => "微信",
        _ => "IM",
    }
}

/// 收件人白名单的配置键（owner 绑定，镜像前端 ownerBinding.ts 的键约定）：
/// 既有渠道沿用历史键；新渠道默认 im.<channel>.ownerId。
/// L12 修复（code review 2026-08-31）：spontaneous.rs 原有一份重复实现（双源
/// 漂移风险），改为导出此处单一真相源供复用。
pub(crate) fn owner_key(channel: &str) -> String {
    match channel {
        "qq" => "im.qq.ownerOpenId".to_string(),
        "wechat" => "im.wechat.ownerIlinkUserId".to_string(),
        _ => format!("im.{channel}.ownerId"),
    }
}

// ── 限流器：每渠道滑动窗口（内存态，进程级）──

static RATE_WINDOWS: StdMutex<Option<HashMap<String, VecDeque<Instant>>>> = StdMutex::new(None);

/// 滑动窗口限流检查：窗口内发送数达到上限 → Err；否则记录本次时间戳放行
fn rate_limit_check(channel: &str) -> Result<(), String> {
    let mut guard = RATE_WINDOWS
        .lock()
        .map_err(|_| "限流器锁中毒".to_string())?;
    let map = guard.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    let q = map.entry(channel.to_string()).or_default();
    while let Some(front) = q.front() {
        if now.duration_since(*front) > IM_SEND_RATE_WINDOW {
            q.pop_front();
        } else {
            break;
        }
    }
    if q.len() >= IM_SEND_RATE_LIMIT {
        return Err(format!(
            "渠道 '{channel}' 主动发送过于频繁（每分钟最多 {IM_SEND_RATE_LIMIT} 条），请稍后再试"
        ));
    }
    q.push_back(now);
    Ok(())
}

/// 测试钩子：清空限流窗口（feature_verify 同款模式）
#[cfg(test)]
pub fn reset_rate_limit_for_test() {
    if let Ok(mut guard) = RATE_WINDOWS.lock() {
        *guard = None;
    }
}

/// im_send 工具执行器。
/// 参数：channel（必填，qq/wechat）、text（必填）、to（可选，缺省 = owner；
/// 显式传入时必须等于 owner——v1 收件人白名单仅 owner，不开放任意用户）。
pub async fn execute_im_send_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    let channel = v["channel"]
        .as_str()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or("缺少 channel 参数（qq / wechat）")?;
    let text = v["text"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or("缺少 text 参数（消息内容不能为空）")?;
    let to_user = v["to"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // ── 渠道白名单 ──
    if !KNOWN_CHANNELS.contains(&channel.as_str()) {
        return Err(format!(
            "未知渠道 '{channel}'（当前支持：{}）",
            KNOWN_CHANNELS.join(" / ")
        ));
    }

    // ── 限流（白名单校验之后、真实发送之前记账）──
    rate_limit_check(&channel)?;

    // ── 收件人白名单：仅 owner（以 owner 名义发消息，收件人也必须是 owner 本人）──
    let owner: Option<String> = app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| {
            cm.get::<Option<String>>(&owner_key(&channel))
                .flatten()
                .filter(|s| !s.trim().is_empty())
        });
    let owner = owner.ok_or_else(|| {
        format!("渠道 '{channel}' 尚未绑定 owner——请先在设置页登录并绑定（扫码登录者本人即 owner）")
    })?;
    if let Some(ref u) = to_user {
        if *u != owner {
            // R2.4：不回显 owner 平台 ID，避免在错误文案中扩散身份标识
            return Err(
                "收件人不在白名单：im_send 当前仅支持发送给 owner 本人（省略 to 参数即发给 owner）"
                    .to_string(),
            );
        }
    }

    // ── 注册回执等待器 → emit 请求 → 等待前端回执 ──
    let waiters = app.state::<ImSendWaiters>();
    let request_id = uuid::Uuid::new_v4().to_string();
    let rx = waiters.register(request_id.clone()).await;
    app.emit(
        EVENT_IM_SEND_REQUEST,
        ImSendRequestPayload {
            request_id: request_id.clone(),
            channel: channel.clone(),
            to_user: owner,
            text,
            media: None,
        },
    )
    .map_err(|e| format!("emit ImSendRequest 失败: {e}"))?;

    match timeout(Duration::from_secs(SEND_TIMEOUT_SECS), rx).await {
        Ok(Ok(result_json)) => {
            let parsed: serde_json::Value = serde_json::from_str(&result_json).unwrap_or_default();
            if parsed["ok"].as_bool() == Some(true) {
                Ok(format!(
                    "已发送到{}（渠道 {channel}）的 owner",
                    channel_label(&channel)
                ))
            } else {
                let err = parsed["error"].as_str().unwrap_or("未知错误");
                Err(format!("发送失败: {err}"))
            }
        }
        _ => {
            waiters.cleanup(&request_id).await;
            Err(
                "20 秒内未收到发送回执（hub 窗口可能未运行或该 IM 渠道未启动），发送结果未知"
                    .to_string(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigManager;
    use tauri::Listener;

    fn mock_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        crate::config::TestStoreGuard,
    ) {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            ConfigManager::from_app(&handle).expect("ConfigManager::from_app under mock runtime"),
        );
        use tauri_plugin_store::StoreExt;
        let store = handle.store("yeli_rust.json").expect("open store");
        store.clear();
        store.save().expect("save cleared store");
        handle.manage(ImSendWaiters::new());
        (app, handle, _store_lock)
    }

    fn bind_owner(handle: &tauri::AppHandle<tauri::test::MockRuntime>, key: &str, id: &str) {
        handle
            .state::<ConfigManager<tauri::test::MockRuntime>>()
            .set(key, id.to_string())
            .unwrap();
    }

    #[tokio::test]
    async fn missing_params_rejected() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        let err = execute_im_send_tool(&handle, r#"{}"#).await.unwrap_err();
        assert!(err.contains("channel"), "缺 channel 应报错: {err}");
        let err = execute_im_send_tool(&handle, r#"{"channel":"qq"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("text"), "缺 text 应报错: {err}");
        let err = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"  "}"#)
            .await
            .unwrap_err();
        assert!(err.contains("text"), "空 text 应报错: {err}");
    }

    #[tokio::test]
    async fn unknown_channel_rejected() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        let err = execute_im_send_tool(&handle, r#"{"channel":"telegram","text":"hi"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("未知渠道"), "白名单外渠道应拒绝: {err}");
    }

    #[tokio::test]
    async fn owner_not_bound_rejected() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        let err = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"hi"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("owner"), "未绑定 owner 应拒绝: {err}");
    }

    #[tokio::test]
    async fn non_owner_recipient_rejected() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let err = execute_im_send_tool(
            &handle,
            r#"{"channel":"qq","text":"hi","to":"someone_else"}"#,
        )
        .await
        .unwrap_err();
        assert!(err.contains("白名单"), "非 owner 收件人应拒绝: {err}");
        assert!(!err.contains("owner_1"), "错误文案不得回显 owner ID: {err}");
    }

    #[tokio::test]
    async fn happy_path_emit_and_receipt() {
        let (app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");

        // 监听发送请求 → 模拟前端回执（ok）
        let h = handle.clone();
        let _l = app.listen(EVENT_IM_SEND_REQUEST, move |ev| {
            let payload: ImSendRequestPayload =
                serde_json::from_str(ev.payload()).expect("payload 应为合法 JSON");
            assert_eq!(payload.channel, "qq");
            assert_eq!(payload.to_user, "owner_1");
            assert_eq!(payload.text, "你好");
            let h = h.clone();
            tauri::async_runtime::spawn(async move {
                h.state::<ImSendWaiters>()
                    .notify(&payload.request_id, r#"{"ok":true}"#.to_string())
                    .await;
            });
        });

        let ok = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"你好"}"#)
            .await
            .expect("回执 ok 应成功");
        assert!(ok.contains("QQ"), "成功文案应含渠道展示名: {ok}");
    }

    #[tokio::test]
    async fn send_failure_receipt_surfaced() {
        let (app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.wechat.ownerIlinkUserId", "wx_owner");

        let h = handle.clone();
        let _l = app.listen(EVENT_IM_SEND_REQUEST, move |ev| {
            let payload: ImSendRequestPayload =
                serde_json::from_str(ev.payload()).expect("payload 应为合法 JSON");
            let h = h.clone();
            tauri::async_runtime::spawn(async move {
                h.state::<ImSendWaiters>()
                    .notify(
                        &payload.request_id,
                        r#"{"ok":false,"error":"渠道未连接"}"#.to_string(),
                    )
                    .await;
            });
        });

        let err = execute_im_send_tool(&handle, r#"{"channel":"wechat","text":"hi"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("渠道未连接"), "失败回执应透出错误: {err}");
    }

    #[tokio::test]
    async fn rate_limit_blocks_after_quota() {
        let (app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");

        // 立即回执 ok（不占等待时间）
        let h = handle.clone();
        let _l = app.listen(EVENT_IM_SEND_REQUEST, move |ev| {
            let payload: ImSendRequestPayload =
                serde_json::from_str(ev.payload()).expect("payload JSON");
            let h = h.clone();
            tauri::async_runtime::spawn(async move {
                h.state::<ImSendWaiters>()
                    .notify(&payload.request_id, r#"{"ok":true}"#.to_string())
                    .await;
            });
        });

        for _ in 0..IM_SEND_RATE_LIMIT {
            execute_im_send_tool(&handle, r#"{"channel":"qq","text":"x"}"#)
                .await
                .expect("配额内应成功");
        }
        let err = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"x"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("过于频繁"), "超配额应限流: {err}");
    }
}
