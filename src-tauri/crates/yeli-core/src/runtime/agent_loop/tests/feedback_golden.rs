//! agent_loop 测试 · feedback_golden（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

// ══════════════════════════════════════════════════════════════════════════
// 反馈侧探针设施（刀 3b 建立，刀 3c 沿用）
//
// **为什么这一组必须在 agent_loop.rs 而不是 stream.rs**：`stream.rs` 的
// `test_model_step_probe_*` 只覆盖**初始侧**（它们的"旧实现"半边是同文件的
// `stream_response_with_emit`（3c 已删））。反馈侧的差分**曾经**需要一个本模块的私有 fn
// `consume_feedback_stream` 作对照 —— 它已于刀 3c 删除，那组差分也已转为
// 下方的 **golden 契约**（见 `FB_GOLDEN_*`）。
//
// **为什么这组防护不能省**：**默认测试集里没有任何存量测试直接调用**
// `feedback_step`（已 grep 核实：仅生产引用）⇒ 反馈路径的行为漂移
// **不会被任何存量测试拦住**。这组 golden 是唯一防线，不是锦上添花。
//
// 覆盖的差异维：② 传输错误（`KeepPartial`）③ 取消 vs 错误顺序（`ChunkFirst`）
// ④ ToolCall 即时 emit（`EmitNow`）⑤ `finish()` 全量无条件 emit（`EmitAllRaw`）
// ⑥ 无文本落点；①（取消出口）两侧一致，消费者只返标记、事件由调用方 emit。
// ══════════════════════════════════════════════════════════════════════════

/// 反馈侧探针装配：mock app + `TurnPartsRegistry` + `EVENT_STREAM` / `EVENT_EMOTION_TRIGGER` 收集。
/// ⚠️ `app.listen` 的 listener 随 **app** 存活（`EventId` 丢弃不注销），故只要 `_app` 在即可。
struct FbProbe {
    _app: tauri::App<tauri::test::MockRuntime>,
    handle: tauri::AppHandle<tauri::test::MockRuntime>,
    registry: crate::session_loop::types::TurnPartsRegistry,
    events: Arc<Mutex<Vec<(String, String)>>>,
    _guard: crate::config::TestStoreGuard,
}

fn fb_probe() -> FbProbe {
    use tauri::Listener;
    let (app, handle, guard) = mock_app();
    let registry = crate::session_loop::types::TurnPartsRegistry::default();
    handle.manage(registry.clone());
    let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    for (kind, ev) in [("stream", EVENT_STREAM), ("emotion", EVENT_EMOTION_TRIGGER)] {
        let sink = events.clone();
        app.listen(ev, move |e| {
            if let Ok(mut g) = sink.lock() {
                g.push((kind.to_string(), e.payload().to_string()));
            }
        });
    }
    FbProbe {
        _app: app,
        handle,
        registry,
        events,
        _guard: guard,
    }
}

/// 归一化观测：两侧必须逐字段相同
#[derive(Debug, PartialEq)]
struct FbObs {
    /// `EVENT_STREAM` 的原始 payload 序列（逐字节）
    stream: Vec<String>,
    /// `EVENT_EMOTION_TRIGGER` 的原始 payload 序列
    emotion: Vec<String>,
    text: String,
    tool_calls: Vec<String>,
    cancelled: bool,
    early_exit: bool,
    /// `TurnPartsRegistry` 快照（文本长度 / reasoning / 工具标记五元组）
    parts: Option<String>,
    err: Option<String>,
}

fn fb_parts_snap(reg: &crate::session_loop::types::TurnPartsRegistry, rid: &str) -> Option<String> {
    reg.read_clear(rid).map(|p| {
        let marks: Vec<String> = p
            .marks
            .iter()
            .map(|m| format!("{}|{}|{}|{}|{:?}", m.id, m.name, m.args, m.offset, m.status))
            .collect();
        format!(
            "text_len={} reasoning={:?} marks=[{}]",
            p.text_len,
            p.reasoning
                .iter()
                .map(|r| r.text.as_str())
                .collect::<String>(),
            marks.join(";")
        )
    })
}

fn fb_collect(
    probe: &FbProbe,
    rid: &str,
    text: String,
    tcs: Vec<YeliStreamEvent>,
    cancelled: bool,
    early_exit: bool,
    err: Option<String>,
) -> FbObs {
    let mut g = probe.events.lock().expect("fb events lock");
    let evs = std::mem::take(&mut *g);
    drop(g);
    FbObs {
        stream: evs
            .iter()
            .filter(|(k, _)| k == "stream")
            .map(|(_, p)| p.clone())
            .collect(),
        emotion: evs
            .iter()
            .filter(|(k, _)| k == "emotion")
            .map(|(_, p)| p.clone())
            .collect(),
        text,
        tool_calls: tcs
            .iter()
            .map(|e| serde_json::to_string(e).unwrap_or_default())
            .collect(),
        cancelled,
        early_exit,
        parts: fb_parts_snap(&probe.registry, rid),
        err,
    }
}

/// 新实现（反馈参数组）跑一次。用 `model_step_with_response` 以注入内存响应
/// （`model_step` 会真的发 HTTP；发送失败路径由 `test_model_step_feedback_send_failure_log` 覆盖）
async fn fb_run_new(
    probe: &FbProbe,
    request: &ChatRequest,
    response: reqwest::Response,
    cancel: &CancelToken,
    round: u32,
) -> FbObs {
    match model_step_with_response::<tauri::test::MockRuntime>(
        &probe.handle,
        request,
        response,
        // ⚠️ 与生产**同源**（`feedback_step` 也用它）。曾因这里留了一份硬编码副本，
        // 刀 4 翻转生产参数后测试仍在跑旧配置 ⇒ 测的是一个不存在的行为。
        feedback_step_params(round),
        cancel,
        StepStrategy::OpenAI,
    )
    .await
    {
        Ok(o) => fb_collect(
            probe,
            &request.request_id,
            o.text,
            o.tool_calls,
            o.cancelled,
            o.early_exit,
            None,
        ),
        Err(e) => fb_collect(
            probe,
            &request.request_id,
            String::new(),
            Vec::new(),
            false,
            false,
            Some(format!("{:?}: {}", e.code, e.message)),
        ),
    }
}

/// （原 `fb_assert_eventful`「样本非空」守卫已删除：它防的是"两边都是空"的**差分**假绿，
/// 而刀 3c 改 golden 后，8 条里有 6 条的 golden 本身就是**非空事件序列**——空跑会直接
/// 与 golden 不符而红，守卫的职责被 golden 吸收了。取消类样本（05/07）的 golden 就是
/// 空序列 + `cancelled`/`early_exit` 标志位，也由逐字节比对覆盖。）

// ── 本地内存响应构造（与 `stream.rs` 测试模块的 `make_response` / `wrap_body` 同构；
//    测试模块之间私有不可复用，故本地实现，仅测试用）──

fn fb_static_response(body: &str) -> reqwest::Response {
    let http_res = http::Response::builder()
        .status(200)
        .header("Content-Type", "text/event-stream")
        .header("Content-Length", body.len())
        .body(reqwest::Body::from(body.to_owned()))
        .expect("build fb static response");
    reqwest::Response::from(http_res)
}

fn fb_wrap_body<S>(stream: S) -> reqwest::Response
where
    S: futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static,
{
    let http_res = http::Response::builder()
        .status(200)
        .header("Content-Type", "text/event-stream")
        .body(reqwest::Body::wrap_stream(stream))
        .expect("build fb streamed response");
    reqwest::Response::from(http_res)
}

/// 先吐 `head` 再吐一个 body 错误 → 触发维 ②（chunk 错误）
fn fb_error_response(head: &str) -> reqwest::Response {
    fb_wrap_body(futures_util::stream::iter(vec![
        Ok(head.as_bytes().to_vec()),
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "fb probe: body aborted",
        )),
    ]))
}

/// **首项即错误**的响应 —— 维 ③（取消 vs chunk 错误顺序）的**真判别样本**。
///
/// ⚠️ 为什么不能用「先吐 head 再错误」：那样首块是**正常** chunk，`CancelFirst` 与
/// `ChunkFirst` 都会在读完首块后撞上取消检查并返回 `cancelled=true` ⇒ 两种顺序
/// **给出相同答案，区分不出来**（第一版样本就是这么写错的，被本测试自己抓住）。
/// 只有当「chunk 结果」与「取消探测」落在**同一次迭代**时顺序才有意义。
fn fb_error_first_response() -> reqwest::Response {
    fb_wrap_body(futures_util::stream::iter(vec![Err(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "fb probe: aborted before any chunk",
    ))]))
}

/// 先吐 `head` 再**永久 pending** → 触发维 ②（chunk 超时；用缩短的 `chunk_timeout`）
fn fb_hanging_response(head: &str) -> reqwest::Response {
    fb_wrap_body(
        futures_util::stream::iter(vec![Ok(head.as_bytes().to_vec())]).chain(
            futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>(),
        ),
    )
}

const FB_PLAIN: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"，世界\"}}]}\n\n\
data: {\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n\
data: [DONE]\n";

/// 流中 ToolCall（维 ④：`EmitNow` 应即时 emit；`CollectOnly` 不会）
const FB_MIDSTREAM_TC: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"查询中\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_fb1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\"\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\": \\\"NYC\\\"}\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
data: [DONE]\n";

/// 仅由 `finish()` 补出的 ToolCall（参数未闭合）——维 ⑤ 四件事一起的判据
const FB_FINISH_ONLY_TC: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"执行\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_fb2\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\": \\\"NYC\\\"\"}}]}}]}\n\n\
data: [DONE]\n";

/// `[emotion:x]` 标签被 chunk 边界切开
const FB_EMOTION_SPLIT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"好耶[emo\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"tion:happy]！\"}}]}\n\n\
data: [DONE]\n";

// ══════════════════════════════════════════════════════════════════════════
// 反馈侧 **golden 契约**（刀 3c：旧 `consume_feedback_stream` 已删除）
//
// ⚠️ **这些 golden 的权威性从哪来**（关键，勿误解为"新实现自己跑啥就冻啥"）：
// 刀 3b 期间存在过一组**差分测试**（`test_feedback_diff_01..08`），把
// 旧 `consume_feedback_stream` 与新 `model_step`（反馈参数组）在**同一批输入上
// 逐字段比对**并全部通过 —— 即"新实现 ≡ 旧实现"已被证明。本组 golden 是在
// **删除旧实现之前**、由那次等价性背书的实际输出抓取（`zz_capture_golden` 打印）后
// 逐字节冻结的。
//
// 旧的差分测试已随旧实现一并删除，但**漂移防护没有消失**：它从"对比旧实现"
// 转成了"对比冻结契约"。**不要**把断言改写成"含某事件就算过"——那会把防护换成摆设
// （本项目已出过一次假锚教训，见 `prod_src` 的文档）。
// ══════════════════════════════════════════════════════════════════════════

/// 纯文本：`TextStart → 2×TextDelta → Usage → TextEnd`
const FB_GOLDEN_PLAIN: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"你好"} ~ {"request_id":"","type":"TextDelta","content":"，世界"} ~ {"request_id":"","type":"Usage","input_tokens":3,"output_tokens":4,"reasoning_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null} ~ {"request_id":"","type":"TextEnd"}] emotion=[] text="你好，世界" tcs=[] cancelled=false early_exit=false parts=Some("text_len=15 reasoning=\"\" marks=[]") err=None"#;

/// 流中 ToolCall：维 ④`EmitNow` —— ToolCall **即时**出现在事件流里（`CollectOnly` 不会）
const FB_GOLDEN_MIDSTREAM_TC: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"查询中"} ~ {"request_id":"","type":"ToolInputStart","tool_call_id":"call_fb1","name":"get_weather"} ~ {"request_id":"","type":"ToolInputDelta","tool_call_id":"call_fb1","delta":"{\"city\""} ~ {"request_id":"","type":"TextEnd"} ~ {"request_id":"","type":"ToolInputDelta","tool_call_id":"call_fb1","delta":": \"NYC\"}"} ~ {"request_id":"","type":"ToolCall","tool_call_id":"call_fb1","name":"get_weather","args":"{\"city\": \"NYC\"}"}] emotion=[] text="查询中" tcs=[{"type":"ToolCall","tool_call_id":"call_fb1","name":"get_weather","args":"{\"city\": \"NYC\"}"}] cancelled=false early_exit=false parts=Some("text_len=9 reasoning=\"\" marks=[call_fb1|get_weather|{\"city\": \"NYC\"}|9|\"running\"]") err=None"#;

/// 仅 `finish()` 补出的 ToolCall：维 ⑤`EmitAllRaw` 的**四件事一起**判据——
/// 事件流里**有** ToolCall，但 `tcs`（收集表）**为空**、`marks`（落库标记）**为空**
/// （旧实现在 `finish()` 段不收集、不 mark_tool）。参数**未闭合**（`{"city": "NYC"`）。
const FB_GOLDEN_FINISH_ONLY_TC: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"执行"} ~ {"request_id":"","type":"ToolInputStart","tool_call_id":"call_fb2","name":"get_weather"} ~ {"request_id":"","type":"ToolInputDelta","tool_call_id":"call_fb2","delta":"{\"city\": \"NYC\""} ~ {"request_id":"","type":"TextEnd"} ~ {"request_id":"","type":"ToolCall","tool_call_id":"call_fb2","name":"get_weather","args":"{\"city\": \"NYC\""}] emotion=[] text="执行" tcs=[] cancelled=false early_exit=false parts=Some("text_len=6 reasoning=\"\" marks=[]") err=None"#;

/// `[emotion:happy]` 跨 chunk 切开 → 缓冲到闭合才剥离，且**另发** `EVENT_EMOTION_TRIGGER`
const FB_GOLDEN_EMOTION_SPLIT: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"好耶"} ~ {"request_id":"","type":"Emotion","emotion":"happy","intensity":1.0} ~ {"request_id":"","type":"TextDelta","content":"！"} ~ {"request_id":"","type":"TextEnd"}] emotion=["happy"] text="好耶！" tcs=[] cancelled=false early_exit=false parts=Some("text_len=9 reasoning=\"\" marks=[]") err=None"#;

/// 读首块前已取消：`ChunkFirst` 下消费者**零事件**（差异维 ①：取消事件由调用方 emit）
const FB_GOLDEN_CANCEL_FIRST: &str =
    r#"stream=[] emotion=[] text="" tcs=[] cancelled=true early_exit=true parts=None err=None"#;

/// chunk 错误 → `KeepPartial`：**不是 Err**，保留半截文本；无取消时 `cancelled=false`
const FB_GOLDEN_CHUNK_ERROR: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"半截"}] emotion=[] text="半截" tcs=[] cancelled=false early_exit=true parts=Some("text_len=6 reasoning=\"\" marks=[]") err=None"#;

/// **刀 4 判据（P1-c 翻转后）**：取消与流错误落在**同一次迭代**（响应首项即错误）时，
/// **取消优先** ⇒ `cancelled=true` + 零事件。
///
/// 翻转前的值是 `cancelled=false early_exit=true`（错误出口胜）——那会让调用方
/// `run_agent_loop` 走 `speaking + Finish("stop")`，把**已取消的回合当成功收尾并落库**。
/// 本 goldens 逐字节写死，正是防它被改回去。
const FB_GOLDEN_CANCEL_BEATS_ERROR: &str =
    r#"stream=[] emotion=[] text="" tcs=[] cancelled=true early_exit=true parts=None err=None"#;

/// 表驱动 golden 比对：`fb_run_new`（反馈参数组）+ 整条签名逐字节相等。
///
/// ⚠️ **每个测试只装配一个 probe**：`mock_app()` 内部取 `TEST_STORE_LOCK`（**非重入**
/// `std::sync::Mutex`）——一个测试里调两次 `mock_app()` 会**同线程自死锁**（实测：四个
/// 样本全部挂到 60s+ 无输出）。复用同一 probe 是安全的：`fb_collect` 的 `read_clear`
/// 会摘掉 registry 条目、`std::mem::take` 会清空事件槽 ⇒ 各次运行互不污染。
async fn fb_golden_case(what: &str, expect: &str, body: &'static str, cancel_first: bool) {
    let probe = fb_probe();
    let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
    let c = CancelToken::new();
    if cancel_first {
        c.cancel();
    }
    let obs = fb_run_new(&probe, &request, fb_static_response(body), &c, 1).await;
    assert_eq!(
        fb_signature(&obs),
        expect,
        "{what}: 反馈路径行为相对冻结契约发生漂移（逐字节比对）"
    );
}

#[tokio::test]
async fn test_feedback_golden_01_plain_text() {
    fb_golden_case("反馈-纯文本", FB_GOLDEN_PLAIN, FB_PLAIN, false).await;
}

#[tokio::test]
async fn test_feedback_golden_02_midstream_toolcall() {
    fb_golden_case(
        "反馈-流中 ToolCall",
        FB_GOLDEN_MIDSTREAM_TC,
        FB_MIDSTREAM_TC,
        false,
    )
    .await;
}

#[tokio::test]
async fn test_feedback_golden_03_finish_only_toolcall() {
    fb_golden_case(
        "反馈-finish 补漏 ToolCall",
        FB_GOLDEN_FINISH_ONLY_TC,
        FB_FINISH_ONLY_TC,
        false,
    )
    .await;
}

#[tokio::test]
async fn test_feedback_golden_04_emotion_split_across_chunks() {
    fb_golden_case(
        "反馈-情绪标签跨 chunk",
        FB_GOLDEN_EMOTION_SPLIT,
        FB_EMOTION_SPLIT,
        false,
    )
    .await;
}

#[tokio::test]
async fn test_feedback_golden_05_cancel_before_first_chunk() {
    fb_golden_case(
        "反馈-读首块前已取消",
        FB_GOLDEN_CANCEL_FIRST,
        FB_PLAIN,
        true,
    )
    .await;
}

/// 维 ②：chunk 错误 → `KeepPartial` ⇒ **不是 `Err`**，保留半截文本。
#[tokio::test]
async fn test_feedback_golden_06_chunk_error_keeps_partial() {
    let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
    let head = "data: {\"choices\":[{\"delta\":{\"content\":\"半截\"}}]}\n\n";
    let probe = fb_probe();
    let c = CancelToken::new();
    let obs = fb_run_new(&probe, &request, fb_error_response(head), &c, 1).await;
    assert_eq!(
        fb_signature(&obs),
        FB_GOLDEN_CHUNK_ERROR,
        "反馈-chunk 错误：相对冻结契约发生漂移"
    );
    // 两条语义断言（golden 之外，直接说明"为什么是这个值"）
    assert!(
        obs.err.is_none(),
        "KeepPartial：不得返回 Err（否则上层会丢弃已 emit 的半截文本）"
    );
    assert_eq!(obs.text, "半截", "必须保留已生成的部分文本");
    assert!(!obs.cancelled, "未取消 ⇒ 不得判为取消");
}

/// 维 ③ 的**真**判别样本：取消与流错误落在**同一次迭代**（响应首项即错误）。
/// 反馈侧 `ChunkFirst` ⇒ 错误出口胜（`cancelled=false`）。
///
/// 这条把 `ChunkFirst` 的语义钉死，也是**刀 4 的翻转判据**：刀 4 要做的正是让这一格
/// 变成"取消胜"（对齐初始侧 `CancelFirst`）。翻转时本条断言会红——那是**有意的**
/// 行为变更，必须先经签字再改断言（见验收标准文档 §2 #3 与 §4）。
/// 维 ③ 的**真**判别样本（**刀 4 判据**）：取消与流错误落在**同一次迭代**。
///
/// 响应首项即错误 → 这是唯一能让两种 `CancelOrder` 给出不同答案的构造。
/// 翻转后（`CancelFirst`）取消优先 ⇒ `cancelled=true`、零事件。
#[tokio::test]
async fn test_feedback_golden_07_cancel_beats_chunk_error() {
    let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
    let probe = fb_probe();
    let c = CancelToken::new();
    c.cancel();
    let obs = fb_run_new(&probe, &request, fb_error_first_response(), &c, 1).await;
    assert_eq!(
        fb_signature(&obs),
        FB_GOLDEN_CANCEL_BEATS_ERROR,
        "反馈-取消与错误同次迭代：相对冻结契约发生漂移"
    );
    assert!(
        obs.early_exit,
        "该样本必须真的走到早退出口（否则断言的是空形态）"
    );
    assert!(
        obs.cancelled,
        "刀 4：取消必须优先于流错误 —— 否则调用方会把**已取消的回合按成功收尾并落库**\
             （`Finish(\"stop\")` + speaking），与 `run_agent_loop` 取消段自述的修复意图相反"
    );
}

/// 刀 4 的**参数一致性锚**：初始采样与反馈轮必须用**同一种** `CancelOrder`。
///
/// 刀 4 之前两侧分叉（初始 `CancelFirst` / 反馈 `ChunkFirst`），后果是"取消 + 流错误
/// 同次迭代"这一格在两侧给出**相反**答案，而反馈侧那一答案会让已取消的回合被当成功。
/// 统一后这条分叉不应再出现：本锚扫生产段，断言 `ChunkFirst` **零出现**——
/// 谁再把它写回任一侧，本锚即红（这正是"防止静默回退"的落点，因为该分叉的
/// 错误答案在单侧测试里看起来完全正常）。
#[test]
fn test_both_paths_use_cancel_first() {
    let prod = prod_src(include_str!("../../agent_loop.rs"));
    assert_eq!(
        prod.matches("CancelOrder::ChunkFirst").count(),
        0,
        "生产段不得再出现 `CancelOrder::ChunkFirst` —— 两侧都必须 `CancelFirst`\
             （刀 4：取消优先；ChunkFirst 会让「取消+流错误同次迭代」那一格\
             把已取消的回合当成功收尾）"
    );
    assert_eq!(
        prod.matches("CancelOrder::CancelFirst").count(),
        2,
        "应是**恰 2 处** `CancelFirst`：初始采样（`run_agent_loop`）+ 反馈轮（`feedback_step`）\
             ——少一处说明有一条路径没有显式声明顺序"
    );
}

/// 维 ②：chunk **超时**（`KeepPartial`）。用极短 `chunk_timeout` 让样本在秒级内结束。
///
/// 期望签名与 06（chunk 错误）**相同**——超时与错误的可观测形态一致，两例覆盖的是
/// **不同分支**（`timeout` 分支 vs `chunk_result` 的 Err 分支）。旧实现硬编码 30s，
/// 故本样本无法做 30s 差分；等价性由刀 3b 期差分（06）与
/// `stream.rs::test_model_step_probe_05b_chunk_timeout_matches_legacy_30s`（初始侧真 30s，
/// 跑在 tokio 的虚拟时钟上，**不是** `#[ignore]`）共同背书。
#[tokio::test]
async fn test_feedback_golden_08_chunk_timeout_keeps_partial() {
    let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
    let head = "data: {\"choices\":[{\"delta\":{\"content\":\"半截\"}}]}\n\n";
    let probe = fb_probe();
    let c = CancelToken::new();
    let obs = model_step_with_response::<tauri::test::MockRuntime>(
        &probe.handle,
        &request,
        fb_hanging_response(head),
        {
            // 与生产同源（见 `fb_run_new` 的说明）；只把超时改短，让样本秒级结束。
            let mut p = feedback_step_params(1);
            p.chunk_timeout = std::time::Duration::from_millis(150);
            p
        },
        &c,
        StepStrategy::OpenAI,
    )
    .await
    .expect("KeepPartial：超时必须 Ok（否则上层丢弃半截文本）");
    assert_eq!(
        fb_signature(&fb_collect(
            &probe,
            &request.request_id,
            obs.text,
            obs.tool_calls,
            obs.cancelled,
            obs.early_exit,
            None
        )),
        FB_GOLDEN_CHUNK_ERROR,
        "反馈-chunk 超时：相对冻结契约发生漂移"
    );
}

/// 归一化签名：把 `FbObs` 压成**一行**字符串，便于逐字节冻结为 golden。
/// 分隔符用 ` ~ `（事件载荷里不会自然出现，避免歧义）。
fn fb_signature(o: &FbObs) -> String {
    format!(
            "stream=[{}] emotion=[{}] text={:?} tcs=[{}] cancelled={} early_exit={} parts={:?} err={:?}",
            o.stream.join(" ~ "),
            o.emotion.join(" ~ "),
            o.text,
            o.tool_calls.join(" ~ "),
            o.cancelled,
            o.early_exit,
            o.parts,
            o.err
        )
}

/// ⚠️ **golden 抓取脚本已删除**（它是一次性工具，跑完即弃）。
/// 需要重抓时的做法：临时恢复它、跑
/// `cargo test -p yeli-core zz_capture_golden -- --nocapture --test-threads=1`，
/// 把 8 条签名粘回上面的 `FB_GOLDEN_*` 常量——**但那只在旧实现还在时才有权威性**。
/// 旧实现已于刀 3c 删除 ⇒ 现在重抓 = 把"当前行为"当成"正确行为"，**不可接受**。
/// goldens 的权威来源见本段开头的说明。

/// 维 ⑩：反馈侧发送失败必须记 `[feedback] ` 前缀日志；初始侧不记。
/// （`feedback_step` 的旧形态已随刀 3b 去掉 `original_request` 形参而改变，
/// 无法再对旧实现做差分 —— 故此处断言**参数控制**：同一路径换 `log_prefix` 才决定记不记。）
#[tokio::test]
async fn test_model_step_feedback_send_failure_log() {
    use tauri::Listener;
    let (app, handle, _guard) = mock_app();
    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = logs.clone();
    app.listen(crate::events::EVENT_BROADCAST_LOG, move |e| {
        if let Ok(mut g) = sink.lock() {
            g.push(e.payload().to_string());
        }
    });

    // mock 环境下没有可用 provider 配置 ⇒ send_chat_request 必然失败（不触网）
    let request = make_request(vec![]);
    let cancel = CancelToken::new();
    let res = model_step::<tauri::test::MockRuntime>(
        &handle,
        &request,
        ModelStepParams {
            tool_call_emit: ToolCallEmit::EmitNow,
            finish_policy: FinishPolicy::EmitAllRaw,
            transport_error: TransportErrorPolicy::KeepPartial,
            cancel_order: CancelOrder::ChunkFirst,
            round: 1,
            log_prefix: Some("[feedback] "),
            full_reply: None,
            partial_buf: None,
            chunk_timeout: SSE_CHUNK_TIMEOUT,
        },
        &cancel,
        StepStrategy::OpenAI,
    )
    .await;
    assert!(res.is_err(), "无 provider 配置时发送必须失败");
    let g = logs.lock().expect("logs lock");
    assert!(
        g.iter().any(|l| l.contains("[feedback] ")),
        "反馈侧发送失败必须带 `[feedback] ` 前缀留痕（差异维 ⑩）；实收: {g:?}"
    );
}
