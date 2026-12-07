// L3 Agent 核心 — im_send 工具（IM 主动发送）
// 职责: Rust 侧校验（渠道白名单 + 收件人白名单 + 限流）→ 直接调 `ImManager::send`
//       （阶段四 Commit 2：IM 网关已下沉 Rust，不再经 emit → hub 前端 IMLifecycle → 回执的往返）
// 设计: 危险等级 Confirm 且走无条件确认门（tool_loop 的 ask 族判定），
//       以 owner 名义给真人发消息绝不允许 auto 静默放行。
//       出站统一经 `ImManager::send` 应用 `im.plainTextReply`（剥离 Markdown）——
//       此前 agent 主动发的消息不受该开关约束（旧缺陷，见 config-keys 旧登记）。
// 规则: R3.2.3 #34/#35（确认门）, R2.4（错误文案不含凭据/内部细节）
use crate::im::manager::{ImManager, ImSendRequest};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tauri::Manager;

/// 限流：每渠道每分钟最多主动发送次数（平台主动消息有配额约束，且防 LLM 刷屏）
const IM_SEND_RATE_LIMIT: usize = 5;
const IM_SEND_RATE_WINDOW: Duration = Duration::from_secs(60);

/// 渠道白名单：只允许已接入的渠道（防 LLM 臆造渠道 ID）。
/// 新渠道接入：`im/channels` 注册工厂 + 此处加一行。
const KNOWN_CHANNELS: &[&str] = &["qq", "wechat"];

/// 渠道展示名（成功回执文案用）
fn channel_label(channel: &str) -> &'static str {
    match channel {
        "qq" => "QQ",
        "wechat" => "微信",
        _ => "IM",
    }
}

/// 收件人白名单的配置键（owner 绑定）：既有渠道沿用历史键；新渠道默认 im.<channel>.ownerId。
/// 单一真相源已收到 `im::pairing::owner_config_key`（router / pairing / manager / 本工具 /
/// spontaneous 共用），此处只做转发以保持既有调用点路径不变。
pub(crate) fn owner_key(channel: &str) -> String {
    crate::im::pairing::owner_config_key(channel)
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

    // ── 直接经 ImManager 发送（渠道就绪校验 + plainTextReply + 适配器调用均在其内）──
    let mgr = app
        .try_state::<ImManager<R>>()
        .ok_or_else(|| "IM 管理器未就绪（应用仍在启动或已在关闭）".to_string())?;
    let outcome = mgr
        .send(ImSendRequest {
            channel: channel.clone(),
            to_user: owner,
            text,
            media: None,
        })
        .await;
    if outcome.ok {
        Ok(format!(
            "已发送到{}（渠道 {channel}）的 owner",
            channel_label(&channel)
        ))
    } else {
        let err = outcome.error.unwrap_or_else(|| "未知错误".to_string());
        Err(format!("发送失败: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigManager;
    use crate::im::test_doubles::StubAdapter;
    use std::sync::Arc;
    use std::time::Duration;

    type Mock = tauri::test::MockRuntime;

    fn mock_app() -> (
        tauri::App<Mock>,
        tauri::AppHandle<Mock>,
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
        handle.manage(ImManager::new(handle.clone()));
        (app, handle, _store_lock)
    }

    fn bind_owner(handle: &tauri::AppHandle<Mock>, key: &str, id: &str) {
        handle
            .state::<ConfigManager<Mock>>()
            .set(key, id.to_string())
            .unwrap();
    }

    /// 往 manager 注册一个已就绪的渠道桩（StubAdapter 恒 connected），返回它以便断言发送内容。
    fn attach_stub(handle: &tauri::AppHandle<Mock>, channel: &str) -> Arc<StubAdapter> {
        let stub = Arc::new(StubAdapter::new(channel, channel_label(channel)));
        handle
            .state::<ImManager<Mock>>()
            .registry()
            .register_adapter(stub.clone());
        stub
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
        let stub = attach_stub(&handle, "qq");
        let err = execute_im_send_tool(
            &handle,
            r#"{"channel":"qq","text":"hi","to":"someone_else"}"#,
        )
        .await
        .unwrap_err();
        assert!(err.contains("白名单"), "非 owner 收件人应拒绝: {err}");
        assert!(!err.contains("owner_1"), "错误文案不得回显 owner ID: {err}");
        assert!(stub.sent.lock().is_empty(), "白名单拒绝后不得触达适配器");
    }

    #[tokio::test]
    async fn happy_path_sends_directly_through_the_manager() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let stub = attach_stub(&handle, "qq");

        let ok = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"你好"}"#)
            .await
            .expect("发送应成功");
        assert!(ok.contains("QQ"), "成功文案应含渠道展示名: {ok}");
        let sent = stub.sent.lock().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].channel, "qq");
        assert_eq!(sent[0].external_user_id, "owner_1");
        assert_eq!(sent[0].external_conversation_id, "owner_1");
        assert_eq!(sent[0].text.as_deref(), Some("你好"));
        assert!(sent[0].media.is_none());
    }

    #[tokio::test]
    async fn proactive_messages_follow_plain_text_reply_switch() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let stub = attach_stub(&handle, "qq");

        // 默认开启：agent 主动发的消息同样剥离 Markdown（旧缺陷：此前不受该开关约束）
        execute_im_send_tool(
            &handle,
            r###"{"channel":"qq","text":"## 标题\n**重点**"}"###,
        )
        .await
        .unwrap();
        assert_eq!(stub.sent.lock()[0].text.as_deref(), Some("标题\n重点"));

        // 关闭后原样发送
        handle
            .state::<ConfigManager<Mock>>()
            .set("im.plainTextReply", false)
            .unwrap();
        execute_im_send_tool(&handle, r#"{"channel":"qq","text":"**重点**"}"#)
            .await
            .unwrap();
        assert_eq!(stub.sent.lock()[1].text.as_deref(), Some("**重点**"));
    }

    #[tokio::test]
    async fn send_failure_is_surfaced() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.wechat.ownerIlinkUserId", "wx_owner");
        let stub = attach_stub(&handle, "wechat");
        *stub.fail_send.lock() = Some("渠道未连接".into());

        let err = execute_im_send_tool(&handle, r#"{"channel":"wechat","text":"hi"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("渠道未连接"), "失败应透出错误: {err}");
    }

    /// 回归（阶段四审计 P0）：`ImManager::send` 的 25s 超时文案曾丢了「发送结果未知」，
    /// spontaneous 的 L11 防重发保护随之失效（超时被当失败 → 下个窗口重发）。
    /// 这里端到端锁住：真实超时结果必须被 spontaneous 的分类器认作「已发」，普通失败不能。
    #[tokio::test(start_paused = true)]
    async fn send_timeout_is_classified_as_outcome_unknown_by_spontaneous() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let stub = attach_stub(&handle, "qq");
        // 适配器比发送预算（25s）慢得多 → 触发超时
        stub.delays.lock().push_back(Duration::from_secs(120));

        let res = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"hi"}"#).await;
        let err = res.clone().expect_err("超时应返回 Err");
        assert!(err.contains("发送超时"), "{err}");
        assert!(
            crate::im::manager::is_send_outcome_unknown(&err),
            "超时文案必须带「结果未知」关键词: {err}"
        );
        assert!(
            crate::anima::spontaneous::im_send_counts_as_sent(&res),
            "超时属结果未知，spontaneous 必须按已发处理（防重发）"
        );

        // 普通发送失败仍然是失败（可以重试）
        *stub.fail_send.lock() = Some("QQ API 403".into());
        let res = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"hi"}"#).await;
        assert!(res.is_err());
        assert!(!crate::anima::spontaneous::im_send_counts_as_sent(&res));
        assert!(crate::anima::spontaneous::im_send_counts_as_sent(&Ok(
            "ok".to_string()
        )));
    }

    #[tokio::test]
    async fn channel_not_started_is_reported() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let err = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"hi"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("未启动"), "渠道未启动应提示: {err}");
    }

    #[tokio::test]
    async fn missing_manager_state_is_reported_not_panicked() {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(ConfigManager::from_app(&handle).expect("ConfigManager"));
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let err = execute_im_send_tool(&handle, r#"{"channel":"qq","text":"hi"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("IM 管理器未就绪"), "{err}");
    }

    #[tokio::test]
    async fn rate_limit_blocks_after_quota() {
        let (_app, handle, _lock) = mock_app();
        reset_rate_limit_for_test();
        bind_owner(&handle, "im.qq.ownerOpenId", "owner_1");
        let _stub = attach_stub(&handle, "qq");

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
