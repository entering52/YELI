// 媒体生成 — 出站 HTTP 客户端
//
// ⚠️ 刻意**不复用** `ai_chat::provider::shared_llm_client()`：它是 connect 10s / **total 120s**
//    （provider.rs:72-73, 103-104），一次图像生成就实测 10–26s（真机 V2/V4），视频是分钟级。
//    复用 = 慢一点的生成请求被对话基线掐死（设计稿 R1 / 验收 C1）。
//    同时也**不能反过来**把 120s 调大——那条常量由 `provider.rs:582` 的锚测试钉住，
//    且服务的是对话链路。两套超时是两个不同的产品事实，就该有两个 client。
//
// 代理：复用 `provider::apply_proxy`（唯一差异是 YELI_PROXY 在这里每次构建都读，
// 而不是 LazyLock 首建读一次——媒体 client 按需构建，读新值更符合直觉）。

use std::time::Duration;

use serde_json::Value;

use super::error::{MediaError, MediaErrorKind};
use super::spec::{HttpMethod, VendorCall};

/// 图像生成/编辑：真机 V4 单次 25.7s，留足到高画质 4K 与排队型网关的余量。
pub const GENERATION_TIMEOUT: Duration = Duration::from_secs(300);
/// 建任务 / 轮询 / 列举：这些是**秒级控制面**调用。给它独立短超时，
/// 才不会让一次卡住的轮询吃掉整轮预算（前台预算模式依赖这点）。
pub const TASK_OP_TIMEOUT: Duration = Duration::from_secs(30);
/// 下载资产：视频可达上百 MB，慢链路下 600s 仍属正常。
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 一次调用的响应：既给解析后的 JSON，也保留原文——错误归一化在 JSON 解析失败时
/// 需要原文兜底（见 error.rs::message_of）。
#[derive(Debug)]
pub struct VendorResponse {
    pub status: u16,
    pub json: Value,
    pub raw: String,
}

impl VendorResponse {
    /// 非 2xx → 归一化 MediaError；2xx → 交出 JSON。
    pub fn into_json(self) -> Result<Value, MediaError> {
        if self.status >= 400 {
            return Err(super::error::normalize(self.status, &self.json, &self.raw));
        }
        Ok(self.json)
    }
}

fn build_client(total: Duration) -> Result<reqwest::Client, MediaError> {
    let builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(total);
    let proxy = std::env::var("YELI_PROXY").ok();
    // 测试二进制默认禁用代理（除非显式设了 YELI_PROXY）：裸建客户端会读本机系统代理，
    // 这台机器 Clash 的 bypass 写成 `127.*` 挡不住 mock 服务器的随机端口 ⇒ 请求被递给
    // 代理、代理答不上来变成 502，绿/红取决于这台机器今天开着什么代理（账本 #55/§7.172）。
    // 只在 cfg(test) 生效，生产二进制里这段代码不存在，不影响「未设 YELI_PROXY 就跟随系统代理」
    // 这条有意保留的产品默认行为（理由见 `provider::apply_proxy` 头注）。
    #[cfg(test)]
    let builder = if proxy.is_none() {
        builder.no_proxy()
    } else {
        builder
    };
    let builder = crate::ai_chat::provider::apply_proxy(builder, proxy.as_deref());
    builder.build().map_err(|e| {
        MediaError::new(
            MediaErrorKind::Transport,
            format!("媒体 HTTP 客户端构建失败: {e}"),
        )
    })
}

fn classify_send(e: &reqwest::Error) -> MediaError {
    let kind = if e.is_timeout() {
        MediaErrorKind::Timeout
    } else {
        MediaErrorKind::Transport
    };
    MediaError::new(kind, format!("请求供应商失败: {e}"))
}

/// POST 建任务 / GET 轮询。URL 已由 spec 展开（`{root}`/`{base}`/`{id}`/`{model}`）。
pub async fn call_control_plane(
    call: &VendorCall,
    api_key: &str,
) -> Result<VendorResponse, MediaError> {
    let client = build_client(TASK_OP_TIMEOUT)?;
    execute_json(client, call, api_key).await
}

/// 图像生成这类「一次调用即出结果」的同步请求。
pub async fn call_generation(
    call: &VendorCall,
    api_key: &str,
) -> Result<VendorResponse, MediaError> {
    let client = build_client(GENERATION_TIMEOUT)?;
    execute_json(client, call, api_key).await
}

async fn execute_json(
    client: reqwest::Client,
    call: &VendorCall,
    api_key: &str,
) -> Result<VendorResponse, MediaError> {
    let req = match call.method {
        HttpMethod::Post => client.post(&call.url),
        HttpMethod::Get => client.get(&call.url),
    };
    let req = req
        .bearer_auth(api_key)
        .header("Accept", "application/json");
    let req = match &call.body {
        Some(body) => req.json(body),
        None => req,
    };
    let resp = req.send().await.map_err(|e| classify_send(&e))?;
    let status = resp.status().as_u16();
    // 错误体可能是 HTML（网关直出）——text 而不是 json()，解析失败也不丢原文
    let raw = resp.text().await.map_err(|e| classify_send(&e))?;
    let json = serde_json::from_str(&raw).unwrap_or_else(|_| Value::Null);
    Ok(VendorResponse { status, json, raw })
}

/// 下载第三方资产。**必须在同一轮内完成**（设计稿 R10：Agnes 图 1h、SiliconFlow 视频
/// 10min 就失效），所以这里没有「先返回外链、之后再下」的形态。
pub async fn download(url: &str, api_key: &str) -> Result<Vec<u8>, MediaError> {
    let client = build_client(DOWNLOAD_TIMEOUT)?;
    // 供应商自己的 CDN 通常不需要鉴权头，但带上无害；缺 key 时也不能发空 Bearer
    let req = match url.starts_with("http") {
        true => client.get(url),
        false => {
            return Err(MediaError::new(
                MediaErrorKind::EmptyResult,
                format!("资产地址不是可下载的 URL: {url}"),
            ))
        }
    };
    let req = if api_key.is_empty() {
        req
    } else {
        req.bearer_auth(api_key)
    };
    let resp = req.send().await.map_err(|e| classify_send(&e))?;
    let status = resp.status().as_u16();
    if status >= 400 {
        let raw = resp.text().await.unwrap_or_default();
        let json = serde_json::from_str(&raw).unwrap_or(Value::Null);
        return Err(super::error::normalize(status, &json, &raw));
    }
    let bytes = resp.bytes().await.map_err(|e| classify_send(&e))?;
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::spec::{AGNES, OPENAI_COMPAT};
    use crate::media::types::{MediaCapability, MediaRequest};

    #[test]
    fn timeout_tiers_are_distinct_and_away_from_the_llm_wall() {
        // 验收 C1：媒体不受 LLM_TOTAL_TIMEOUT_SECS=120 影响。
        // 生成档位必须**大于** 120，否则等于没解决问题。
        assert!(GENERATION_TIMEOUT > Duration::from_secs(120));
        assert!(DOWNLOAD_TIMEOUT > GENERATION_TIMEOUT);
        // 控制面必须**小于**前台预算（task.rs 里默认 90s），否则一次卡住的轮询
        // 就能吃掉整段预算，「预算内出结果」变成不可能。
        assert!(TASK_OP_TIMEOUT < Duration::from_secs(90));
    }

    #[test]
    fn non_json_error_body_still_normalizes_to_a_readable_message() {
        // ⚠️ 这一格原先**没在测它的名字说的那件事**：它拿 `http://127.0.0.1:1` 测的是**传输失败**，
        // "非 JSON 错误体"这条路一次都没走到（评审批 157 登记 #55 时顺带照出来：它的绿/红还取决于
        // 本机有没有跑系统代理 ⇒ 见下面那格）。拆成两格，这格是**纯函数**，测真正的 HTML 错误体。
        // 契约取自 `error::normalize` / `message_of`：认不出 message 路径时**截断原文就是文案**，
        // 而"裸 5xx"按设计归 `Transport` 且 retryable（`error.rs` 那段注释自己写着）——
        // ⚠️ 我第一版把这条断成"上游给了答复就不该是 Transport"，那是**我对设计的猜**，跑出来是红的：
        // 真正不该混的是"连不上"（下面那格）与"给了 HTML 答复"（这格），而不是两个 kind 名字。
        let html = VendorResponse {
            status: 503,
            json: Value::Null,
            raw: "<html><body>503 Service Unavailable</body></html>".into(),
        };
        let e = html.into_json().unwrap_err();
        assert_eq!(e.status, Some(503), "状态码要留在错误里");
        assert_eq!(
            e.kind,
            MediaErrorKind::Transport,
            "裸 5xx（认不出队列/限流/鉴权码）按设计走 Transport + retryable"
        );
        assert!(e.retryable, "5xx 必须可重试，否则轮询侧的退避拿不到依据");
        assert!(
            e.message.contains("503 Service Unavailable"),
            "可读文案必须带得上游原文：{}",
            e.message
        );
        // 另一档 kind：4xx 的 HTML 体也要走同一条原文兜底支 ⇒ 证明"兜底文案"不绑在某个 kind 上
        let bad = VendorResponse {
            status: 400,
            json: Value::Null,
            raw: "<html>bad request</html>".into(),
        };
        let e2 = bad.into_json().unwrap_err();
        assert_eq!(
            e2.kind,
            MediaErrorKind::InvalidRequest,
            "非 5xx 的裸错误体不许被升级成传输失败"
        );
        assert_eq!(
            e2.message, "<html>bad request</html>",
            "短原文不许被改写或吞掉"
        );
    }

    #[tokio::test]
    async fn transport_failure_becomes_a_media_error_not_a_panic() {
        // 原来那一格就是这个形状，但它**依赖本机今天的网络配置**：reqwest 默认读 Windows 系统代理，
        // 而 Clash 的 bypass 写成 `127.*`（尾随通配）谁都拦不住（机理两环见账本 §7.172）⇒
        // 代理在跑时 `127.0.0.1:1` 被代理回 502，kind 既不是 Transport 也不是 Timeout = 随机红。
        // 修法**不动产品行为**（未设 YELI_PROXY 就跟随系统代理是有意的，见 `provider::apply_proxy`），
        // 而是让测试不受这台机器影响：① 显式 `no_proxy()`；② 端口由"绑定后立刻释放"产生 ⇒
        // "没人听"由内核保证，不取决于 1 号端口今天开着什么。
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("占位端口绑定失败");
            l.local_addr().expect("取不到 local_addr").port()
        }; // 出作用域即 drop ⇒ 这个端口现在没人听
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(2))
            .build()
            .expect("测试客户端构建失败");
        let call = VendorCall {
            method: HttpMethod::Get,
            url: format!("http://127.0.0.1:{port}/nope"),
            body: None,
        };
        let e = execute_json(client, &call, "k").await.unwrap_err();
        assert!(
            matches!(e.kind, MediaErrorKind::Transport | MediaErrorKind::Timeout),
            "{:?}",
            e.kind
        );
        assert!(!e.message.is_empty());
        // 这条才是"这格没在空转"的凭据：**没有状态码**才说明请求根本没到达任何上游。
        // 少断这一句的话，"被系统代理答了一个 502"也会满足上面两条（kind 会是 Transport，
        // 因为 normalize 把裸 5xx 归到 Transport）⇒ 名字说在测传输失败、实际测的是代理活着。
        assert_eq!(
            e.status, None,
            "拿到了状态码 = 有东西答了这一下，那就不是在测传输路径"
        );
    }

    #[tokio::test]
    async fn following_a_proxy_turns_a_transport_case_into_an_upstream_answer() {
        // #55 的**机理**从此有仓内可复算的证据，不再只能引用"别的机器上读到过 1873/1"。
        // 做法：把上一格那条一模一样的 URL 交给一个**显式指定的代理**（这里复用现成的 MockApi，
        // 它对未注册路径回 404 + JSON 错误体）⇒ 同一形状的答案从"没人听"变成"有个上游答了 404"。
        // ⇒ 结论：跟着系统代理走的传输测试测的是这台机器今天的代理配置；测试必须 `no_proxy()`，
        //    而产品侧"未设 `YELI_PROXY` 就跟随系统代理"是**有意保留**的（三条理由见 `provider::apply_proxy`）。
        let api = super::super::mock::MockApi::start(&[(
            "/registered",
            vec![super::super::mock::MockResponse::json("{}")],
        )])
        .await;
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(&api.origin).expect("测试代理配置失败"))
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(3))
            .build()
            .expect("带代理的测试客户端构建失败");
        let call = VendorCall {
            method: HttpMethod::Get,
            url: "http://127.0.0.1:1/nope".into(),
            body: None,
        };
        // ⚠️ `execute_json` 自己**不看状态码**（它只把响应取回来），非 2xx → `MediaError` 的归一化发生在
        // `VendorResponse::into_json()` ⇒ 这里必须走完整链条，否则 404 会以 Ok(VendorResponse) 返回、这格就红在手上。
        let e = execute_json(client, &call, "k")
            .await
            .and_then(|r| r.into_json())
            .unwrap_err();
        assert_eq!(
            e.kind,
            MediaErrorKind::NotFound,
            "{:?} / {}",
            e.kind,
            e.message
        );
        assert_eq!(
            e.status,
            Some(404),
            "有状态码 = 上游（这里是代理）真的回话了"
        );
    }

    #[tokio::test]
    async fn download_refuses_non_http_addresses() {
        let e = download("not-a-url", "k").await.unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::EmptyResult);
        assert!(e.message.contains("not-a-url"));
    }

    #[test]
    fn json_error_body_is_converted_via_the_shared_normalizer() {
        // 503 + video_queue_full 的畸形体（真机 V10）必须在这条路径上给出中文原因
        let r = VendorResponse {
            status: 503,
            json: serde_json::json!({"code":"video_queue_full","message":"video queue is full, please retry later","data":null}),
            raw: "{\"code\":\"video_queue_full\"}".into(),
        };
        let e = r.into_json().unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::QueueFull);
        assert!(e.retryable);
        assert_eq!(e.status, Some(503));
    }

    #[test]
    fn success_passes_json_through() {
        let r = VendorResponse {
            status: 200,
            json: serde_json::json!({"ok":true}),
            raw: "{}".into(),
        };
        assert_eq!(r.into_json().unwrap(), serde_json::json!({"ok":true}));
    }

    #[test]
    fn built_calls_target_the_documented_endpoints() {
        let mut req = MediaRequest::new(MediaCapability::TextToImage, "x");
        req.model = "agnes-image-2.5-flash".into();
        let call = AGNES
            .build_image_call("https://apihub.agnes-ai.com/v1", &req)
            .unwrap();
        assert!(matches!(call.method, HttpMethod::Post));
        assert_eq!(
            call.url,
            "https://apihub.agnes-ai.com/v1/images/generations"
        );

        let mut v = MediaRequest::new(MediaCapability::TextToVideo, "x");
        v.model = "sora-2".into();
        let call = OPENAI_COMPAT
            .build_video_call("https://api.openai.com/v1", &v)
            .unwrap();
        assert_eq!(call.url, "https://api.openai.com/v1/videos");
    }
}
