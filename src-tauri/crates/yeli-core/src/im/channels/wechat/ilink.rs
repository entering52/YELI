//! 微信 iLink 协议客户端（移植自前端 `ilinkClient.ts`，阶段四 Commit 2）。
//!
//! 扫码登录状态机对齐官方（wechatbot.dev / @tencent-weixin/openclaw-weixin）：
//! `wait → scaned → need_verifycode（配对验证码）→ confirmed`；分支：`expired`（换码）、
//! `scaned_but_redirect`（IDC 重定向）、`binded_redirect`（已绑定直连）、
//! `verify_code_blocked`（验证码错误次数超限 → 换码）。
//!
//! 与前端版的差异（有意）：二维码**不在 Rust 里渲染成图片**（Rust 侧无 QR 编码依赖）——
//! `login()` 返回服务端给的二维码内容串（`qrcode_img_content`），由设置页用既有的 `qrcode`
//! 前端库渲染成图。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use parking_lot::Mutex;
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};

const API_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
/// 客户端版本：编码进 `iLink-App-ClientVersion` 头（uint32：major<<16 | minor<<8 | patch）。
const CLIENT_VERSION: &str = "1.0.0";
const QR_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// 官方 QR_LONG_POLL_TIMEOUT_MS = 35s：`get_qrcode_status` 为长轮询。
const QR_POLL_TIMEOUT: Duration = Duration::from_secs(35);
const DEFAULT_LONG_POLL_MS: u64 = 35_000;
const SEND_TIMEOUT: Duration = Duration::from_secs(20);
/// 历史扫码 token 去重集合上限（`local_token_list` 本身最多带 10 个）。
const KNOWN_TOKENS_CAP: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ILinkCredentials {
    pub token: String,
    pub bot_id: String,
    pub user_id: String,
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ILinkMessage {
    pub seq: i64,
    pub message_id: String,
    pub from_user_id: String,
    pub to_user_id: String,
    pub create_time_ms: i64,
    pub message_type: i64,
    pub context_token: Option<String>,
    pub text: String,
}

/// 扫码状态轮询结果。
#[derive(Debug, Clone, PartialEq)]
pub enum QrStatus {
    Wait,
    Scaned,
    Confirmed(ILinkCredentials),
    NeedVerifyCode { verify_tip: Option<String> },
    VerifyCodeBlocked,
    Expired,
    ScanedButRedirect { redirect_host: String },
    BindedRedirect,
}

/// `login()` 的结果：二维码内容串 + 轮询用 qrcode token。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrLogin {
    pub qr_content: String,
    pub qrcode: String,
}

/// 长轮询/发送错误（适配器据此决定退避或重新扫码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ILinkError {
    /// 服务端 `ret/errcode = -14`：会话已死，必须重新扫码
    SessionExpired,
    /// 其它非零 `ret`
    Api(String),
    Other(String),
}

impl std::fmt::Display for ILinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ILinkError::SessionExpired => write!(f, "SESSION_EXPIRED"),
            ILinkError::Api(s) => write!(f, "API_ERROR: {s}"),
            ILinkError::Other(s) => write!(f, "{s}"),
        }
    }
}

pub type CredsCallback = Arc<dyn Fn(&ILinkCredentials) + Send + Sync>;
pub type SyncBufCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type TokensCallback = Arc<dyn Fn(&HashMap<String, String>) + Send + Sync>;

#[derive(Default)]
struct Callbacks {
    on_creds: Option<CredsCallback>,
    on_sync_buf: Option<SyncBufCallback>,
    on_tokens: Option<TokensCallback>,
}

struct State {
    credentials: Option<ILinkCredentials>,
    updates_buf: String,
    /// 扫码轮询基地址：`scaned_but_redirect` 的 redirect_host 会切换 IDC，后续状态轮询沿用
    qr_api_base: String,
    /// 用户提交的配对验证码：下一次 `poll_qr_code` 携带；scaned/confirmed 表示已被接受（消费）
    pending_verify_code: Option<String>,
    long_poll_timeout_ms: u64,
    /// context_token 按用户缓存（官方 contextTokenStore 语义）
    context_tokens: HashMap<String, String>,
    known_tokens: Vec<String>,
}

pub struct ILinkClient {
    http: reqwest::Client,
    api_base: String,
    state: Mutex<State>,
    callbacks: Mutex<Callbacks>,
}

// ── 纯函数（可单测）────────────────────────────────────────────────────

fn encode_client_version(v: &str) -> u32 {
    let mut it = v.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
    let major = it.next().unwrap_or(0);
    let minor = it.next().unwrap_or(0);
    let patch = it.next().unwrap_or(0);
    ((major & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)
}

fn random_uin() -> String {
    let n: u32 = rand::thread_rng().gen();
    base64::engine::general_purpose::STANDARD.encode(n.to_string())
}

fn make_headers(token: Option<&str>) -> Vec<(&'static str, String)> {
    let mut h = vec![
        ("Content-Type", "application/json".to_string()),
        // 官方协议规范：App-Id 固定 'bot'；ClientVersion 为 uint32 编码版本号
        ("iLink-App-Id", "bot".to_string()),
        (
            "iLink-App-ClientVersion",
            encode_client_version(CLIENT_VERSION).to_string(),
        ),
        ("AuthorizationType", "ilink_bot_token".to_string()),
        ("X-WECHAT-UIN", random_uin()),
    ];
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        h.push(("Authorization", format!("Bearer {t}")));
    }
    h
}

#[derive(Debug, Deserialize)]
struct MessageItem {
    #[serde(default, rename = "type")]
    kind: Option<i64>,
    #[serde(default)]
    text_item: Option<TextItem>,
    #[serde(default)]
    voice_item: Option<TextItem>,
    #[serde(default)]
    ref_msg: Option<RefMsg>,
}

#[derive(Debug, Deserialize)]
struct TextItem {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RefMsg {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message_item: Option<Box<MessageItem>>,
}

fn body_from_items(items: &[MessageItem]) -> String {
    for item in items {
        // TEXT = 1
        if item.kind == Some(1) {
            if let Some(text) = item.text_item.as_ref().and_then(|t| t.text.as_ref()) {
                let Some(r) = item.ref_msg.as_ref() else {
                    return text.clone();
                };
                let mut parts: Vec<String> = Vec::new();
                if let Some(title) = r.title.as_ref().filter(|t| !t.is_empty()) {
                    parts.push(title.clone());
                }
                if let Some(mi) = r.message_item.as_ref() {
                    let ref_body = body_from_items(std::slice::from_ref(mi.as_ref()));
                    if !ref_body.is_empty() {
                        parts.push(ref_body);
                    }
                }
                if parts.is_empty() {
                    return text.clone();
                }
                return format!("[引用: {}]\n{text}", parts.join(" | "));
            }
        }
        // 语音转文字：VOICE = 3，voice_item.text 为服务端转写内容
        if item.kind == Some(3) {
            if let Some(t) = item.voice_item.as_ref().and_then(|v| v.text.as_ref()) {
                if !t.is_empty() {
                    return t.clone();
                }
            }
        }
    }
    String::new()
}

/// 入站文本提取（对齐官方 `bodyFromItemList`）：遍历 item_list 取首个 TEXT item；语音取转写文本；
/// 引用消息拼接 `[引用: ...]` 前缀。仅取 item_list[0] 会丢语音/引用/多 item 消息。
pub fn body_from_item_list(item_list: &Value) -> String {
    let items: Vec<MessageItem> = match serde_json::from_value(item_list.clone()) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    body_from_items(&items)
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn parse_message(m: &Value) -> ILinkMessage {
    let s = |k: &str| m.get(k).map(value_to_string).unwrap_or_default();
    let i = |k: &str| m.get(k).and_then(Value::as_i64).unwrap_or(0);
    ILinkMessage {
        seq: i("seq"),
        message_id: s("message_id"),
        from_user_id: s("from_user_id"),
        to_user_id: s("to_user_id"),
        create_time_ms: i("create_time_ms"),
        message_type: i("message_type"),
        context_token: m
            .get("context_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string),
        text: body_from_item_list(m.get("item_list").unwrap_or(&Value::Null)),
    }
}

impl ILinkClient {
    pub fn new(http: reqwest::Client) -> Self {
        Self::with_base(http, API_BASE_URL.to_string())
    }

    /// 指定 API 基地址（测试指向本地 mock；生产只用 [`Self::new`]）。
    pub fn with_base(http: reqwest::Client, api_base: String) -> Self {
        Self {
            http,
            state: Mutex::new(State {
                credentials: None,
                updates_buf: String::new(),
                qr_api_base: api_base.clone(),
                pending_verify_code: None,
                long_poll_timeout_ms: DEFAULT_LONG_POLL_MS,
                context_tokens: HashMap::new(),
                known_tokens: Vec::new(),
            }),
            api_base,
            callbacks: Mutex::new(Callbacks::default()),
        }
    }

    pub fn set_on_credentials_updated(&self, cb: CredsCallback) {
        self.callbacks.lock().on_creds = Some(cb);
    }
    pub fn set_on_sync_buf_updated(&self, cb: SyncBufCallback) {
        self.callbacks.lock().on_sync_buf = Some(cb);
    }
    pub fn set_on_context_tokens_updated(&self, cb: TokensCallback) {
        self.callbacks.lock().on_tokens = Some(cb);
    }

    pub fn set_credentials(&self, creds: ILinkCredentials) {
        self.state.lock().credentials = Some(creds);
    }
    pub fn set_sync_buf(&self, buf: &str) {
        self.state.lock().updates_buf = buf.to_string();
    }
    pub fn sync_buf(&self) -> String {
        self.state.lock().updates_buf.clone()
    }
    /// 恢复按用户缓存的 context_token（boot 时从持久化配置回读）。
    pub fn set_context_tokens(&self, tokens: HashMap<String, String>) {
        self.state.lock().context_tokens = tokens;
    }
    pub fn context_tokens(&self) -> HashMap<String, String> {
        self.state.lock().context_tokens.clone()
    }
    pub fn is_logged_in(&self) -> bool {
        self.state.lock().credentials.is_some()
    }

    pub fn clear_session(&self) {
        {
            let mut st = self.state.lock();
            st.credentials = None;
            st.updates_buf.clear();
            st.context_tokens.clear();
        }
        let cb = self.callbacks.lock().on_tokens.clone();
        if let Some(cb) = cb {
            cb(&HashMap::new());
        }
    }

    /// 提交配对验证码（手机微信上显示的数字）：下一次 `poll_qr_code` 携带。
    pub fn submit_verify_code(&self, code: &str) {
        let c = code.trim();
        self.state.lock().pending_verify_code = if c.is_empty() {
            None
        } else {
            Some(c.to_string())
        };
    }

    fn apply_headers(
        mut req: reqwest::RequestBuilder,
        token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        for (k, v) in make_headers(token) {
            req = req.header(k, v);
        }
        req
    }

    /// 发起扫码登录。官方为 POST 且携带 `local_token_list`（当前 token + 历史扫码 token）：
    /// 服务端据此识别「已绑定过」账号 → 直接返回 `binded_redirect`，避免重复绑定。
    pub async fn login(&self) -> Result<QrLogin, String> {
        let local_tokens: Vec<String> = {
            let st = self.state.lock();
            st.credentials
                .iter()
                .map(|c| c.token.clone())
                .chain(st.known_tokens.iter().cloned())
                .filter(|t| !t.is_empty())
                .take(10)
                .collect()
        };
        let req = Self::apply_headers(
            self.http
                .post(format!(
                    "{}/ilink/bot/get_bot_qrcode?bot_type=3",
                    self.api_base
                ))
                .json(&json!({ "local_token_list": local_tokens }))
                .timeout(QR_FETCH_TIMEOUT),
            None,
        );
        let res = req.send().await.map_err(|e| {
            format!(
                "网络请求失败: {}",
                crate::sanitize_log_message(&e.to_string())
            )
        })?;
        let status = res.status();
        if !status.is_success() {
            let body = res
                .text()
                .await
                .unwrap_or_else(|_| "(无法读取响应体)".into());
            return Err(format!(
                "HTTP {}: {}",
                status.as_u16(),
                crate::sanitize_log_message(&body)
            ));
        }
        let data: Value = res.json().await.map_err(|e| {
            format!(
                "响应解析失败: {}",
                crate::sanitize_log_message(&e.to_string())
            )
        })?;
        if let Some(err) = data
            .get("error")
            .or_else(|| data.get("errmsg"))
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
        {
            return Err(value_to_string(err));
        }
        let qr_content = data
            .get("qrcode_img_content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "API 返回的二维码内容为空".to_string())?
            .to_string();
        let qrcode = data
            .get("qrcode")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(QrLogin { qr_content, qrcode })
    }

    pub async fn poll_qr_code(&self, qrcode: &str) -> Result<QrStatus, String> {
        // 提交了验证码 → 附到查询参数；服务端校验后状态推进（scaned/confirmed）或打回（need_verifycode 带 verify_tip）
        let (base, verify) = {
            let st = self.state.lock();
            (st.qr_api_base.clone(), st.pending_verify_code.clone())
        };
        let mut query: Vec<(&str, String)> = vec![("qrcode", qrcode.to_string())];
        if let Some(v) = verify {
            query.push(("verify_code", v));
        }
        let req = Self::apply_headers(
            self.http
                .get(format!("{base}/ilink/bot/get_qrcode_status"))
                .query(&query)
                .timeout(QR_POLL_TIMEOUT),
            None,
        );
        // 客户端超时对齐官方：超时/网络错误/非 200 按 wait 处理继续轮询
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if !e.is_timeout() {
                    tracing::warn!(
                        "[ilink] QR poll 请求失败: {}",
                        crate::sanitize_log_message(&e.to_string())
                    );
                }
                return Ok(QrStatus::Wait);
            }
        };
        if !res.status().is_success() {
            tracing::error!("[ilink] QR poll 返回 {}", res.status().as_u16());
            return Ok(QrStatus::Wait);
        }
        let Ok(data) = res.json::<Value>().await else {
            return Ok(QrStatus::Wait);
        };
        Ok(self.interpret_qr_status(&data))
    }

    fn interpret_qr_status(&self, data: &Value) -> QrStatus {
        let get = |k: &str| {
            data.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        match data.get("status").and_then(Value::as_str).unwrap_or("wait") {
            "confirmed" => {
                let base = Some(get("baseurl")).filter(|s| !s.is_empty());
                let creds = ILinkCredentials {
                    token: get("bot_token"),
                    bot_id: get("ilink_bot_id"),
                    user_id: get("ilink_user_id"),
                    base_url: base.unwrap_or_else(|| self.api_base.clone()),
                };
                {
                    let mut st = self.state.lock();
                    st.pending_verify_code = None;
                    st.credentials = Some(creds.clone());
                    if !creds.token.is_empty() && !st.known_tokens.contains(&creds.token) {
                        if st.known_tokens.len() >= KNOWN_TOKENS_CAP {
                            st.known_tokens.remove(0);
                        }
                        st.known_tokens.push(creds.token.clone());
                    }
                }
                let cb = self.callbacks.lock().on_creds.clone();
                if let Some(cb) = cb {
                    cb(&creds);
                }
                QrStatus::Confirmed(creds)
            }
            "scaned" => {
                // 验证码被接受：清空待提交验证码，等待用户在手机上确认
                self.state.lock().pending_verify_code = None;
                QrStatus::Scaned
            }
            "need_verifycode" => QrStatus::NeedVerifyCode {
                verify_tip: Some(get("verify_tip")).filter(|s| !s.is_empty()),
            },
            "verify_code_blocked" => {
                self.state.lock().pending_verify_code = None;
                QrStatus::VerifyCodeBlocked
            }
            "expired" => QrStatus::Expired,
            "scaned_but_redirect" => {
                let host = get("redirect_host");
                // IDC 重定向：后续状态轮询切换到 redirect_host（只接受裸主机名，防注入路径/协议）
                if is_plain_host(&host) {
                    self.state.lock().qr_api_base = format!("https://{host}");
                }
                QrStatus::ScanedButRedirect {
                    redirect_host: host,
                }
            }
            "binded_redirect" => QrStatus::BindedRedirect,
            _ => QrStatus::Wait,
        }
    }

    /// 长轮询拉取更新。网络超时/请求失败 → 空列表（预期的长轮询超时）；`ret=-14` → `SessionExpired`。
    pub async fn get_updates(&self) -> Result<Vec<ILinkMessage>, ILinkError> {
        let (creds, buf, timeout_ms) = {
            let st = self.state.lock();
            (
                st.credentials.clone(),
                st.updates_buf.clone(),
                st.long_poll_timeout_ms,
            )
        };
        let Some(creds) = creds else {
            return Err(ILinkError::Other("Not logged in".into()));
        };
        let req = Self::apply_headers(
            self.http
                .post(format!("{}/ilink/bot/getupdates", creds.base_url))
                .json(&json!({
                    "get_updates_buf": buf,
                    "base_info": { "channel_version": "yeli/1.0" }
                }))
                .timeout(Duration::from_millis(timeout_ms)),
            Some(&creds.token),
        );
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                // 超时 = 长轮询到期（预期）；其余为意外，留痕后按空响应处理
                if !e.is_timeout() {
                    tracing::warn!(
                        "[ilink] poll 请求失败: {}",
                        crate::sanitize_log_message(&e.to_string())
                    );
                }
                return Ok(Vec::new());
            }
        };
        let data: Value = res
            .json()
            .await
            .map_err(|e| ILinkError::Other(format!("getupdates 响应解析失败: {e}")))?;

        match data.get("ret").and_then(Value::as_i64) {
            Some(-14) => return Err(ILinkError::SessionExpired),
            Some(0) | None => {}
            Some(_) => {
                return Err(ILinkError::Api(crate::sanitize_log_message(
                    &data.to_string(),
                )))
            }
        }
        if let Some(ms) = data
            .get("longpolling_timeout_ms")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
        {
            self.state.lock().long_poll_timeout_ms = ms;
        }
        if let Some(buf) = data
            .get("get_updates_buf")
            .and_then(Value::as_str)
            .filter(|b| !b.is_empty())
        {
            self.state.lock().updates_buf = buf.to_string();
            let cb = self.callbacks.lock().on_sync_buf.clone();
            if let Some(cb) = cb {
                cb(buf);
            }
        }

        let raw_msgs: Vec<Value> = data
            .get("msgs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let msgs: Vec<ILinkMessage> = raw_msgs.iter().map(parse_message).collect();

        // context_token 按用户刷新：任何出站消息（含非直接回复）都取该用户最新 token 路由
        let snapshot = {
            let mut st = self.state.lock();
            let mut dirty = false;
            for m in &msgs {
                if let Some(t) = &m.context_token {
                    if !m.from_user_id.is_empty()
                        && st.context_tokens.get(&m.from_user_id) != Some(t)
                    {
                        st.context_tokens.insert(m.from_user_id.clone(), t.clone());
                        dirty = true;
                    }
                }
            }
            dirty.then(|| st.context_tokens.clone())
        };
        if let Some(tokens) = snapshot {
            let cb = self.callbacks.lock().on_tokens.clone();
            if let Some(cb) = cb {
                cb(&tokens);
            }
        }
        Ok(msgs)
    }

    /// 发送文本。无显式 `context_token` 时回填该用户最近入站消息的 token（官方 contextTokenStore 语义）。
    pub async fn send_message(
        &self,
        to: &str,
        text: &str,
        context_token: &str,
    ) -> Result<(), ILinkError> {
        let (creds, cached) = {
            let st = self.state.lock();
            (st.credentials.clone(), st.context_tokens.get(to).cloned())
        };
        let Some(creds) = creds else {
            return Err(ILinkError::Other("Not logged in".into()));
        };
        let token = if context_token.is_empty() {
            cached.unwrap_or_default()
        } else {
            context_token.to_string()
        };
        if token.is_empty() {
            tracing::warn!("[ilink] sendMessage 无 context_token：消息可能无法路由");
        }
        let body = json!({
            "msg": {
                // 官方语义：from_user_id 传空串（发送者身份由 Bearer token 推导）
                "from_user_id": "",
                "to_user_id": to,
                "client_id": format!("yeli-{}", crate::runtime::history::now_ms()),
                "message_type": 2,
                "message_state": 2,
                "context_token": token,
                "item_list": [{ "type": 1, "text_item": { "text": text } }]
            },
            "base_info": { "channel_version": "yeli/1.0" }
        });
        let req = Self::apply_headers(
            self.http
                .post(format!("{}/ilink/bot/sendmessage", creds.base_url))
                .json(&body)
                .timeout(SEND_TIMEOUT),
            Some(&creds.token),
        );
        let res = req
            .send()
            .await
            .map_err(|e| ILinkError::Other(crate::sanitize_log_message(&e.to_string())))?;
        let data: Value = res
            .json()
            .await
            .map_err(|e| ILinkError::Other(format!("sendmessage 响应解析失败: {e}")))?;
        if data.get("errcode").and_then(Value::as_i64) == Some(-14) {
            return Err(ILinkError::SessionExpired);
        }
        if data.get("errcode").and_then(Value::as_i64) == Some(-2) {
            return Err(ILinkError::Other("rate_limited".into()));
        }
        match data.get("ret").and_then(Value::as_i64) {
            Some(0) | None => Ok(()),
            Some(_) => Err(ILinkError::Other(crate::sanitize_log_message(
                &data.to_string(),
            ))),
        }
    }
}

/// 裸主机名（字母数字、点、连字符）：IDC 重定向主机只接受这种形态。
fn is_plain_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !h.starts_with('.')
        && !h.contains("..")
}

#[cfg(test)]
mod tests;
