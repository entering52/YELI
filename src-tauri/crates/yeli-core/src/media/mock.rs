// 媒体生成 — 测试用 mock HTTP 服务（cfg(test)，不进产物）
//
// 为什么自建而不是引 mockito/wiremock：**零新增依赖**。`hyper` 1.x + `hyper-util` +
// `http-body-util` 已经是 yeli-core 的直接依赖（A2A 服务端，见 crates/yeli-core/Cargo.toml），
// tokio 也开了 `net`。引一个新 dev-dependency 换不来任何能力，只换来一次供应链评审。
//
// 本文件服务的验收项（docs/媒体生成真机二轮实测与验收修订_20260924.md §5.1）：
//   C1  生成耗时 240s 仍成功（证明不受 LLM total 120s 影响）
//   C2  超前台预算真的转后台
//   C3  503 video_queue_full / 429 退避
//   C4  取消后**不再有轮询请求**（用 hits() 计数断言）
//   A6′ 发起前拦截 → total() == 0（一次网络请求都没发）
//   C8  外链在 T+1h 失效也不影响（下载在当轮完成）

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::net::TcpListener;

/// 一条响应脚本。`times` 控制这条被消费几次后才轮到队列里的下一个 ——
/// 「前 3 次 queued、第 4 次 completed」这类轮询故事就靠它表达。
#[derive(Clone, Debug)]
pub struct MockResponse {
    pub status: u16,
    /// 原样字节：既能装 JSON，也能装真 PNG —— C8 要下载的是二进制资产，
    /// 用 String 承载会在编码边界上失真。
    pub body: Vec<u8>,
    /// 服务端故意拖延（测 C1 超时档位与 C2 前台预算转换）
    pub delay: Duration,
    pub times: usize,
}

impl MockResponse {
    pub fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into().into_bytes(),
            delay: Duration::from_secs(0),
            times: 1,
        }
    }
    pub fn bytes(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            body: body.into(),
            delay: Duration::from_secs(0),
            times: 1,
        }
    }
    pub fn status(mut self, s: u16) -> Self {
        self.status = s;
        self
    }
    pub fn delay_ms(mut self, ms: u64) -> Self {
        self.delay = Duration::from_millis(ms);
        self
    }
    /// 重复同一条响应 n 次（默认 1；传 usize::MAX 表示一直同一条）
    pub fn repeat(mut self, n: usize) -> Self {
        self.times = n;
        self
    }
}

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: String,
    pub auth: Option<String>,
}

struct PathState {
    script: Vec<MockResponse>,
    /// 当前展开到 script 的第几条、该条已消费几次
    index: usize,
    consumed: usize,
}

#[derive(Clone)]
struct Shared {
    paths: Arc<Mutex<HashMap<String, PathState>>>,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    /// 脚本里写 `{ORIGIN}` 会在响应前被替换成本 mock 的 `http://127.0.0.1:<port>`。
    /// 为什么需要：端口只有 bind 之后才知道，而「返回一个指向自己的外链」正是
    /// 测 C8（外链当轮下载）所必需的形态。
    origin: String,
}

/// 一个跑在本地的供应商替身。Drop 时后台 accept loop 随 abort 结束。
pub struct MockApi {
    /// `http://127.0.0.1:<port>/v1` —— 直接当 base_url 用
    pub base_url: String,
    pub origin: String,
    shared: Shared,
    accept: tokio::task::JoinHandle<()>,
}

impl MockApi {
    /// `routes`: 按**路径**（不含 query）挂脚本。未注册的请求一律 404 + 记录，
    /// 这样「不该发生的请求」在断言里看得见，而不是静默成功。
    pub async fn start(routes: &[(&str, Vec<MockResponse>)]) -> MockApi {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("mock 绑定失败");
        let port = listener.local_addr().expect("mock 端口").port();
        let mut paths = HashMap::new();
        for (p, script) in routes {
            paths.insert(
                p.to_string(),
                PathState {
                    script: script.clone(),
                    index: 0,
                    consumed: 0,
                },
            );
        }
        let origin = format!("http://127.0.0.1:{port}");
        let base_url = format!("{origin}/v1");
        let shared = Shared {
            paths: Arc::new(Mutex::new(paths)),
            hits: Arc::new(Mutex::new(HashMap::new())),
            requests: Arc::new(Mutex::new(Vec::new())),
            origin: origin.clone(),
        };

        let server_state = shared.clone();
        let accept = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let shared = server_state.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req| {
                        let shared = shared.clone();
                        async move { handle(req, shared).await }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, service)
                        .await;
                });
            }
        });

        MockApi {
            base_url,
            origin,
            shared,
            accept,
        }
    }

    /// 某路径被请求了几次（C4 取消后必须不再增长；A6′ 拦截后必须为 0）
    pub fn hits(&self, path: &str) -> usize {
        self.shared.hits.lock().get(path).copied().unwrap_or(0)
    }

    /// 全部请求数 —— 「零网络请求」断言用这个
    pub fn total(&self) -> usize {
        self.shared.requests.lock().len()
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.shared.requests.lock().clone()
    }

    /// 某路径最后一次收到的请求体（断言「发出去的请求体长什么样」= 验收 A1/B6）
    pub fn last_body(&self, path: &str) -> Option<String> {
        self.shared
            .requests
            .lock()
            .iter()
            .rev()
            .find(|r| r.path == path)
            .map(|r| r.body.clone())
    }

    pub fn last_json(&self, path: &str) -> Option<serde_json::Value> {
        self.last_body(path)
            .and_then(|b| serde_json::from_str(&b).ok())
    }

    pub fn last_auth(&self, path: &str) -> Option<String> {
        self.shared
            .requests
            .lock()
            .iter()
            .rev()
            .find(|r| r.path == path)
            .and_then(|r| r.auth.clone())
    }
}

impl Drop for MockApi {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

async fn handle(
    req: Request<hyper::body::Incoming>,
    shared: Shared,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let auth = req
        .headers()
        .get(hyper::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = collect(req.into_body()).await;

    *shared.hits.lock().entry(path.clone()).or_insert(0) += 1;
    shared.requests.lock().push(Recorded {
        method: method.as_str().to_string(),
        path: path.clone(),
        query,
        body,
        auth,
    });

    let resp = {
        let mut guard = shared.paths.lock();
        match guard.get_mut(&path) {
            Some(state) => next_response(state),
            None => MockResponse {
                status: 404,
                body: r#"{"error":{"message":"mock: 未注册的路径"}}"#.as_bytes().to_vec(),
                delay: Duration::from_secs(0),
                times: usize::MAX,
            },
        }
    };
    if !resp.delay.is_zero() {
        tokio::time::sleep(resp.delay).await;
    }
    // `{ORIGIN}` 占位只对文本体展开（二进制体里没有合法的占位语义）
    let body = match std::str::from_utf8(&resp.body) {
        Ok(text) if text.contains("{ORIGIN}") => {
            Bytes::from(text.replace("{ORIGIN}", &shared.origin))
        }
        _ => Bytes::from(resp.body),
    };
    Ok(Response::builder()
        .status(resp.status)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(body))
        .expect("mock 响应构造"))
}

/// 取当前脚本条目；消费满 `times` 次后前进到下一条，**到最后一条就停住**
/// （比"循环"更好断言：轮询超限会看到同一个终态而不是重放队列）。
fn next_response(state: &mut PathState) -> MockResponse {
    if state.script.is_empty() {
        return MockResponse {
            status: 500,
            body: r#"{"error":{"message":"mock: 空脚本"}}"#.as_bytes().to_vec(),
            delay: Duration::from_secs(0),
            times: usize::MAX,
        };
    }
    let idx = state.index.min(state.script.len() - 1);
    let resp = state.script[idx].clone();
    state.consumed += 1;
    if state.consumed >= resp.times.max(1) && state.index < state.script.len() - 1 {
        state.index += 1;
        state.consumed = 0;
    }
    resp
}

async fn collect(body: hyper::body::Incoming) -> String {
    // 读请求体时不能信任对端：只取前 1MiB，其余丢弃（本 mock 的输入是自己人，
    // 但这条守卫让「误发超大 body」变成可见的截断而不是 OOM）
    let Ok(collected) = body.collect().await else {
        return String::new();
    };
    let bytes = collected.to_bytes();
    let take = bytes.len().min(1024 * 1024);
    String::from_utf8_lossy(&bytes[..take]).into_owned()
}

/// 真机 V10 一手错误体（畸形：无 error 对象）
pub const QUEUE_FULL: &str = r#"{"code":"video_queue_full","message":"video queue is full, please retry later","data":null}"#;
/// 真机 V9 一手错误体（标准 OpenAI 形）
pub const INVALID_FIELD: &str = r#"{"error":{"message":"images is not supported by text image queue","type":"invalid_request","param":"","code":"invalid_request"}}"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试自己的 HTTP 客户端：**显式不跟系统代理**。
    /// 为什么必须显式：这些用例打的是 `127.0.0.1:<随机端口>` 上的 mock，而 reqwest 默认读 Windows
    /// 系统代理 —— 本机 Clash 的 bypass 写成 `127.*`（尾随通配），按 §7.172 那两环谁都认不了它
    /// ⇒ 请求会被递给代理，绿/红取决于这台机器今天开着什么。产品侧**故意**保留"未设 `YELI_PROXY`
    /// 就跟随系统代理"（见 `provider::apply_proxy`），所以这份确定性只在测试里要，别拿它去改产品默认值。
    fn direct_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("mock 测试客户端构建失败")
    }

    /// mock 自身必须可信：脚本推进、计数、query 记录都得对
    #[tokio::test]
    async fn script_advances_and_stops_at_the_last_entry() {
        let api = MockApi::start(&[(
            "/v1/poll",
            vec![
                MockResponse::json(r#"{"status":"queued"}"#),
                MockResponse::json(r#"{"status":"in_progress"}"#).repeat(2),
                MockResponse::json(r#"{"status":"completed"}"#),
            ],
        )])
        .await;
        let body = |path: String| async move {
            direct_client()
                .get(&path)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        };
        let poll = || format!("{}/v1/poll", api.origin);
        assert!(body(poll()).await.contains("queued"));
        assert!(body(poll()).await.contains("in_progress"));
        assert!(body(poll()).await.contains("in_progress"));
        assert!(body(poll()).await.contains("completed"));
        // 队列耗尽后停在最后一条，而不是回到开头重放
        assert!(body(poll()).await.contains("completed"));
        assert_eq!(api.hits("/v1/poll"), 5);
        assert_eq!(api.total(), 5);
    }

    #[tokio::test]
    async fn unregistered_paths_are_visible_404s_not_silent_successes() {
        let api = MockApi::start(&[("/v1/known", vec![MockResponse::json("{}")])]).await;
        let resp = direct_client()
            .get(format!("{}/v1/typo", api.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 404);
        assert_eq!(
            api.hits("/v1/typo"),
            1,
            "不该发生的请求也要被计数，断言才看得见"
        );
    }

    #[tokio::test]
    async fn records_auth_and_request_body() {
        let api =
            MockApi::start(&[("/v1/images/generations", vec![MockResponse::json("{}")])]).await;
        direct_client()
            .post(format!("{}/v1/images/generations", api.origin))
            .bearer_auth("sk-test")
            .json(&serde_json::json!({"model": "m"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            api.last_auth("/v1/images/generations").as_deref(),
            Some("Bearer sk-test")
        );
        assert_eq!(
            api.last_json("/v1/images/generations").unwrap()["model"],
            "m"
        );
    }
}
