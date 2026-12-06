// L3 Agent 核心 — 媒体生成工具（media_image 文生图/改画/多图合成 / media_generate_video）
//
// 职责边界：**本文件不碰 HTTP、不碰供应商字段**。参数解析 → 配置/密钥解析 →
// 预算闸 → 交给 media::service（图像）/ media::video（视频）编排 → 拼文本信封。
// 编排细节（含超时档位、外链下载、原样落盘、前台预算转后台）全在 media/ 里，
// 因为设置页的「测试」按钮要和工具走同一条路（设计稿 §4.4.3）。
//
// 引用语义（验收 B4）：信封里的 `[image:sha256:<hex>]` 与图片附件同构，
// 下一轮 `expand_message_images`（ai_chat/stream.rs:872-907）能把它展开成真实图像块
// —— 靠的是 image_store::ref_path 新增的媒体 bucket 回落（tools/image_store.rs）。
// 视频用 `[video:sha256:<hex>]`：`expand_message_images` 只认前者，而视频既不能
// 内联给模型也没有回展开的通路，这个标记只作为**媒体库寻址 ID** 供后续引用。
//
// 安全：不把密钥读进信封、不打日志；输入图只收 `sha256:` 引用，**故意不支持文件路径**
// —— 设计稿 §5.1 明确「不要让模型去拼绝对路径」，且路径入参会绕过附件的既有门禁。

use std::collections::BTreeMap;

use serde_json::Value;
use tauri::Manager;

use crate::config::ConfigManager;
use crate::media::config::{preset_by_id, MediaGroup, MediaGroupConfig, MediaUsage, KEY_USAGE};
use crate::media::error::MediaError;
use crate::media::types::{
    ImageSource, InputRole, MediaCapability, MediaInput, MediaRequest, ResolutionTier,
};
use crate::media::{service, store, video};

/// 工具 → 模型的返回信封里最多列几张引用（再多会把会话历史撑大，
/// 且模型一次也消化不了 20 张图的引用）。
const MAX_REFERENCES_IN_ENVELOPE: usize = 8;

/// 前台完成信封的首行前缀（`已生成 ` + 数量 + ` 张图片…` / ` 个视频…`）。
///
/// ⚠️ **这是契约的一部分，不是文案**：产出方（本模块的三个信封构造器）与校验方
/// （`runtime::agent_loop::validate_tool_output`）**共用这两个常量**——此前两侧各写一份
/// 字面量，谁改文案谁静默破坏校验。改前缀必须同时想过 drainer 的回报回合与模型读法。
pub(crate) const ENVELOPE_DONE_PREFIX: &str = "已生成 ";

/// 超预算转后台的信封首两行前缀。与 bash/shell 同族（`exec_runtime/runtime.rs` 的 `format_backgrounded`），
/// 模型在别的工具上已经学过这套读法：见到它就该继续说话，而不是等、也不是再调一次。
pub(crate) const ENVELOPE_BACKGROUNDED_PREFIX: &str = "已转后台\nbackground_task_id: ";

/// media 工具未启用时在描述尾部追加状态提示（2026-10-23，真机回归：模型调
/// `media_image` 后才从错误里得知「未启用」，白费一轮）。注入面是模型
/// 感知工具状态的唯一渠道——未启用写进描述，模型可直接告知用户去设置开启；
/// 启用时描述不动。ConfigManager 降级态不加注：无法判定状态，宁可让模型试调
/// 拿执行器的明确指引，也不写可能过期的状态。调用点：agent_loop 注入循环。
pub(crate) fn annotate_disabled_media_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    def: &mut crate::ai_chat::types::ToolDefinition,
) {
    let Some(cm) = app.try_state::<ConfigManager<R>>() else {
        return;
    };
    let group = match def.name.as_str() {
        "media_image" => MediaGroup::Image,
        "media_generate_video" => MediaGroup::Video,
        _ => return,
    };
    if !cm.media_group(group).enabled {
        let label = match group {
            MediaGroup::Image => "图像生成",
            MediaGroup::Video => "视频生成",
        };
        def.description.push_str(&format!(
            "（当前未启用：调用只会返回启用指引——直接告诉用户去 设置 → 媒体生成 → {label} \
             打开开关并配置供应商即可，不必试调）"
        ));
    }
}

/// `media_image` 的模型可见定义（文生图 / 改画 / 多图合成合一，按 `images` 张数区分）。
pub(crate) fn image_tool_definition() -> crate::ai_chat::types::ToolDefinition {
    crate::ai_chat::types::ToolDefinition {
        name: "media_image".into(),
        description: "生成或改画图片：不传 images 是文生图，传 1 张是以它为基础改画/重绘（图生图），传 2 张以上是多图合成。输入图只接受 [image:sha256:…] 引用（用户上传的图与上一轮生成的图都可以；先用 vision action=read 取得引用），不接受文件路径。需要先在 设置 → 媒体生成 启用并配置供应商，未启用时本工具会直接返回启用指引。默认一次 1 张（最多 8 张），生成物原样保存到本地媒体库不落压缩版。返回文本信封含 [image:sha256:…] 引用，后续回合可直接引用或用 vision action=read 查看".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "prompt":{"type":"string","description":"画面描述；传了 images 时为要如何改变/组合这些图（必填，具体比抽象效果好）"},
            "images":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"string"}}],"description":"输入图 sha256 引用：省略=文生图，1 张=改画，≥2 张=合成"},
            "count":{"type":"number","description":"出图张数 1-8，默认 1"},
            "aspect_ratio":{"type":"string","enum":["1:1","4:3","3:4","16:9","9:16","3:2","2:3","21:9"],"description":"画面比例（省略用供应商默认）"},
            "resolution":{"type":"string","enum":["1K","2K","4K"],"description":"分辨率档位（省略用供应商默认）"},
            "model":{"type":"string","description":"覆盖本次模型名；省略则用设置里的模型或预设建议值"},
            "extra":{"type":"object","description":"供应商专属参数，原样并入请求体顶层（仅在确知该供应商支持时使用）"}
        },"required":["prompt"]}),
        output_schema: None,
        danger_level: crate::ai_chat::types::DangerLevel::Confirm,
    }
}

pub(crate) async fn execute_media_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
    args: &str,
    session_id: &str,
) -> Result<String, String> {
    let parsed = serde_json::from_str::<Value>(args).map_err(|e| format!("参数解析失败: {e}"))?;
    // 视频单独一条臂：它要 session_id（任务台账按会话回注终态），且生命周期
    // 与图像不同——前台预算内出结果，超预算转后台，不能走 run_generation。
    if name == "media_generate_video" {
        return run_video_generation(app, &parsed, session_id).await;
    }
    let capability = match name {
        // 同一工具承载「文生图 / 图生图 / 多图合成」：差异只是输入图张数（与视频同风格），
        // 对模型是同一件事（"照这些图做一张"），拆成多个工具只会让它选错。
        "media_image" => match input_refs(&parsed)?.len() {
            0 => MediaCapability::TextToImage,
            1 => MediaCapability::ImageEdit,
            _ => MediaCapability::ImageCompose,
        },
        other => return Err(format!("未知媒体工具: {other}")),
    };
    run_generation(app, capability, &parsed).await
}

async fn run_generation<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    capability: MediaCapability,
    parsed: &Value,
) -> Result<String, String> {
    // StateGuard 必须活得比 `cm` 长：`.inner()` 返回的引用挂在 guard 上，
    // 对 `&ConfigManager` 调 `.clone()` 只是复制引用、guard 出语句即失效。
    let cm_state = app.state::<ConfigManager<R>>();
    let cm = cm_state.inner();

    // ① 配置：base_url / kind / model / 预算。**默认关闭**（设计稿 R7）
    let cfg: MediaGroupConfig = cm.get(MediaGroup::Image.config_key()).unwrap_or_default();
    if !cfg.enabled {
        return Err(
            "媒体生成未在设置中启用。请让用户在 设置 → 媒体生成 → 图像生成 里打开开关后再试。"
                .to_string(),
        );
    }

    // ② 预算闸（发起前，且在扣费前）
    let count = parsed["count"].as_u64().unwrap_or(1).clamp(1, 8) as u32;
    let usage = current_usage(&cm);
    crate::media::config::check_budget(&cfg.budget, &usage, capability, count, 0)
        .map_err(|e| e.to_string())?;

    // ③ 组请求
    let prompt = parsed["prompt"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut req = MediaRequest::new(capability, prompt);
    req.model = parsed["model"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_default();
    req.count = Some(count);
    req.aspect = parsed["aspect_ratio"].as_str().and_then(|s| s.parse().ok());
    req.tier = parsed["resolution"]
        .as_str()
        .and_then(|s| s.parse::<ResolutionTier>().ok());
    req.inputs = resolve_inputs(app, capability, parsed)?;
    req.extra = extra_params(parsed);

    // ④ 解析端点：model 缺省时走「用户填 → 预设建议 → 报错」的顺序（A7）。
    //    未知 kind 由 resolve 统一报错并列出可选协议，这里不再重复一遍判定。
    let preset = cfg.preset_id.as_deref().and_then(preset_by_id);
    let api_key = crate::keyring::KeychainManager::get_api_key(MediaGroup::Image.keyring_account())
        .ok()
        .flatten();
    // 模型优先用请求参数，其次配置，再次预设建议 —— 全部为空时 resolve 会拦（零网络）
    let mut resolved_cfg = cfg.clone();
    if req.model.trim().is_empty() {
        req.model = resolved_cfg
            .model
            .clone()
            .or_else(|| {
                preset
                    .and_then(|p| p.suggested_model(MediaGroup::Image))
                    .map(str::to_string)
            })
            .unwrap_or_default();
    }
    resolved_cfg.model = Some(req.model.clone());
    let endpoint = match resolved_cfg.resolve(preset, MediaGroup::Image, api_key.as_deref()) {
        Ok(e) => e,
        Err(e) => return Err(e.to_string()),
    };
    req.model = endpoint.model.clone();

    // ⑤ 生成 + 落盘（service 内部保证外链当轮下载、原样字节）
    let out = match service::generate_images(&endpoint, &req).await {
        Ok(o) => o,
        Err(e) => return Err(describe(e, &endpoint.spec.label)),
    };

    record_usage(&cm, app, &usage, out.stored.len() as u32);

    // ⑥ 通知前端渲染（媒体 part）。发不出去不影响工具结果——文本信封是可用的兜底。
    crate::media::broadcast_generated(app, capability.as_str(), &out.stored);

    Ok(image_envelope(
        &endpoint.model,
        &out.stored,
        out.revised_prompt.as_deref(),
    ))
}

// ─────────────────────────── 视频（media_generate_video） ───────────────────────────

/// 输入图张数 → 视频能力。与图像侧同一取向：对模型是"生成一段视频"这一件事，
/// 拆成 text_to_video / image_to_video / first_last_frame 三个工具只会让它选错。
/// 3 张以上拒收——`ReferenceToVideo` 首版未开放（spec 的 capabilities 里也没有）。
fn video_capability(refs: usize) -> Result<MediaCapability, String> {
    match refs {
        0 => Ok(MediaCapability::TextToVideo),
        1 => Ok(MediaCapability::ImageToVideo),
        2 => Ok(MediaCapability::FirstLastFrame),
        n => Err(format!(
            "视频生成最多接受 2 张输入图（1 张=首帧引导，2 张=首尾帧），收到 {n} 张"
        )),
    }
}

/// 解析 `duration_secs`。三条口径都是模型的输入面，不能含糊：
/// - **省略/`null` 是合法的**（"用供应商默认时长"），不是非法输入，不能拒；
/// - 给了值就必须是正整数——`0` 秒是一段不存在的视频，而 `.as_u64()` 会把 `1e999`
///   这类写法报成"类型错误"，所以逐档给出可操作的中文说明；
/// - 上限 999：更长的时长没有供应商实现，且任务总超时是 15 分钟（task.rs）。
///
/// 取值域本身**不在这里判**——那是供应商 spec 的事（`check_seconds`），
/// 在这里硬编码就违背了「换供应商 = 改配置而不是改代码」（验收 A1）。
fn parse_duration_secs(parsed: &Value) -> Result<Option<u32>, String> {
    let raw = match &parsed["duration_secs"] {
        Value::Null => return Ok(None),
        Value::Number(n) => n,
        other => {
            return Err(format!(
                "duration_secs 必须是正整数秒（如 5），收到 {other}；想用默认时长就省略这个参数"
            ))
        }
    };
    let secs = raw.as_u64().ok_or_else(|| {
        format!("duration_secs 必须是正整数秒（如 5），收到 {raw}；用默认时长就省略这个参数")
    })?;
    if secs == 0 || secs > 999 {
        return Err(format!(
            "duration_secs 需要在 1–999 秒之间，收到 {secs}（更长时长既无供应商实现、也超出任务总超时）"
        ));
    }
    Ok(Some(secs as u32))
}

async fn run_video_generation<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    parsed: &Value,
    session_id: &str,
) -> Result<String, String> {
    let refs = input_refs(parsed)?;
    let capability = video_capability(refs.len())?;

    let cm_state = app.state::<ConfigManager<R>>();
    let cm = cm_state.inner();

    // ① 配置（**默认关闭**，设计稿 R7）。取值口径与图像组一致：`get` 返回 Option，
    //    "没配过" 与 "存了但反序列化失败" 在这一层不可分辨（后者 ConfigManager 自己
    //    已经按 error 级别打过日志，见 config.rs:313-324），所以这里默认 = 未启用。
    let cfg: MediaGroupConfig = cm.get(MediaGroup::Video.config_key()).unwrap_or_default();
    if !cfg.enabled {
        return Err(
            "视频生成未在设置中启用。请让用户在 设置 → 媒体生成 → 视频生成 里打开开关后再试。"
                .to_string(),
        );
    }

    // ② 预算闸：视频按**请求的秒数**计费。未指定秒数时按 0 记——供应商会用它的
    //    默认时长，我方无从预先得知，虚报一个数字比记 0 更糟（闸默认不限额，C10）。
    let duration = parse_duration_secs(parsed)?;
    let usage = current_usage(&cm);
    crate::media::config::check_budget(&cfg.budget, &usage, capability, 0, duration.unwrap_or(0))
        .map_err(|e| e.to_string())?;

    // ③ 组请求
    let prompt = parsed["prompt"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut req = MediaRequest::new(capability, prompt);
    req.model = parsed["model"].as_str().unwrap_or_default().to_string();
    req.aspect = parsed["aspect_ratio"].as_str().and_then(|s| s.parse().ok());
    req.tier = parsed["resolution"]
        .as_str()
        .and_then(|s| s.parse::<ResolutionTier>().ok());
    req.duration_secs = duration;
    req.inputs = resolve_inputs(app, capability, parsed)?;
    req.extra = extra_params(parsed);

    // ④ 端点：与冷启动恢复共用 video::resolve_video_endpoint（两处各写一遍，
    //    「设置里配好了但恢复取不到」这类偏差会无声存在）
    let endpoint = match video::resolve_video_endpoint(app) {
        Ok(e) => e,
        Err(e) => return Err(e.to_string()),
    };
    if req.model.trim().is_empty() {
        req.model = endpoint.model.clone();
    }

    // ⑤ 发起。用量**只在对面接下单之后**记：preflight/鉴权/配额失败都是一分钱没花的
    //    失败，先记账会让连续几次失败把预算闸吃掉（记账失败仍只 warn，见 record_*）。
    match video::run_video(app.clone(), endpoint.clone(), &req, session_id).await {
        Err(e) => Err(describe(e, &endpoint.spec.label)),
        Ok(video::VideoRunOutcome::Completed { stored, task }) => {
            record_video_usage(&cm, app, &usage, duration.unwrap_or(0));
            crate::media::broadcast_generated(app, capability.as_str(), &stored);
            Ok(video_envelope(&task.model, &stored))
        }
        Ok(video::VideoRunOutcome::Backgrounded { task }) => {
            record_video_usage(&cm, app, &usage, duration.unwrap_or(0));
            Ok(backgrounded_envelope(&task.task_id, &task.model))
        }
    }
}

/// 前台预算内完成的**图像**信封。引用前缀 `[image:` 是功能而非文案——
/// `expand_message_images` 会把它回展开成真图片喂给模型，漏了引用 = 后续回合看不见图。
/// 超预算的图像路径不存在：图像在前台预算内完成或失败，不走转后台。
fn image_envelope(
    model: &str,
    stored: &[store::StoredMedia],
    revised_prompt: Option<&str>,
) -> String {
    let dims = stored
        .first()
        .map(|s| match (s.width, s.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => "尺寸未知".to_string(),
        })
        .unwrap_or_else(|| "尺寸未知".to_string());
    let total_bytes: u64 = stored.iter().map(|s| s.bytes).sum();
    let listed = stored.len().min(MAX_REFERENCES_IN_ENVELOPE);
    let mut envelope = format!(
        "{}{} 张图片（模型 {}，{}，{}，共 {} 字节，已原样保存到本地媒体库）。\n",
        ENVELOPE_DONE_PREFIX,
        stored.len(),
        model,
        dims,
        stored.first().map(|s| s.media_type).unwrap_or("unknown"),
        total_bytes
    );
    for s in stored.iter().take(listed) {
        envelope.push_str(&format!("[image:{}]\n", s.id.trim_start_matches("sha256:")));
    }
    if stored.len() > listed {
        envelope.push_str(&format!(
            "（另有 {} 张未在此列出）\n",
            stored.len() - listed
        ));
    }
    if let Some(revised) = revised_prompt {
        envelope.push_str(&format!("供应商改写了提示词：{revised}\n"));
    }
    envelope.push_str(
        "可用 vision action=read 或直接引用上面的 [image:sha256:…] 在后续回合查看这些图。",
    );
    envelope
}

/// 前台预算内完成的信封（与图像同构，但引用前缀是 `[video:`——
/// 展开器只认 `[image:`，视频没有回展开通路，这里给的是媒体库寻址 ID）。
fn video_envelope(model: &str, stored: &[store::StoredMedia]) -> String {
    let total_bytes: u64 = stored.iter().map(|s| s.bytes).sum();
    let mut envelope = format!(
        "{}{} 个视频（模型 {}，{}，共 {} 字节，已原样保存到本地媒体库）。\n",
        ENVELOPE_DONE_PREFIX,
        stored.len(),
        model,
        stored
            .first()
            .map(|s| match (s.width, s.height) {
                (Some(w), Some(h)) => format!("{w}×{h}"),
                _ => "尺寸未知".to_string(),
            })
            .unwrap_or_else(|| "尺寸未知".to_string()),
        total_bytes
    );
    for s in stored.iter().take(MAX_REFERENCES_IN_ENVELOPE) {
        envelope.push_str(&format!("[video:{}]\n", s.id.trim_start_matches("sha256:")));
    }
    envelope.push_str("视频已在前端展示；本回合无需再调用工具查看它。");
    envelope
}

/// 超预算转后台的信封。首两行沿用 bash/shell 的形状（`已转后台` + `background_task_id:`，
/// 见 exec_runtime/runtime.rs 的 `format_backgrounded`）——模型在别的工具上已经学过这套读法，换一套说法只会让它多猜一次。
///
/// 前缀常量 `ENVELOPE_BACKGROUNDED_PREFIX` 与 `runtime/agent_loop.rs` 的输出契约校验**同源**：
/// 本工具的形状不再只靠单测守着，跑错形状会在运行时留一条 warn。
fn backgrounded_envelope(task_id: &str, model: &str) -> String {
    format!(
        "{}{}\n视频仍在生成（模型 {}），完成后会自动回报，\
         无需等待或重复调用本工具。用户可以在会话里的任务卡上取消它。",
        ENVELOPE_BACKGROUNDED_PREFIX, task_id, model
    )
}

/// 把 `images: ["sha256:…"]` 解析成 data URL 输入。
/// 引用解析走 image_store::lookup —— 它已能回落到媒体 bucket，
/// 所以「用户上传的图」与「上一轮生成的图」在这里是同一类输入。
fn resolve_inputs<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    capability: MediaCapability,
    parsed: &Value,
) -> Result<Vec<MediaInput>, String> {
    let refs = input_refs(parsed)?;
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let _ = app;
    let role = |i: usize| match capability {
        MediaCapability::ImageCompose => InputRole::ComposePart,
        MediaCapability::FirstLastFrame => {
            if i == 0 {
                InputRole::FirstFrame
            } else {
                InputRole::LastFrame
            }
        }
        MediaCapability::ImageToVideo => InputRole::FirstFrame,
        _ => InputRole::Subject,
    };
    let mut out = Vec::with_capacity(refs.len());
    for (i, id) in refs.iter().enumerate() {
        let (media_type, b64) = crate::ai_chat::tools::image_store::lookup(id)
            .ok_or_else(|| format!("无法解析图片引用 {id}（不在附件库或媒体库里）"))?;
        out.push(MediaInput {
            source: ImageSource::DataUrl(format!("data:{media_type};base64,{b64}")),
            role: role(i),
        });
    }
    Ok(out)
}

fn input_refs(parsed: &Value) -> Result<Vec<String>, String> {
    match &parsed["images"] {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(vec![normalize_ref(s)?]),
        Value::Array(arr) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "images 数组的每一项必须是字符串引用".to_string())
                    .and_then(|s| normalize_ref(&s))
            })
            .collect(),
        _ => Err("images 必须是字符串或字符串数组".to_string()),
    }
}

/// 接受 `sha256:<hex>` 与裸 `<hex>` 两种写法（模型常漏前缀），其余拒收。
fn normalize_ref(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if let Some(hex) = t.strip_prefix("sha256:") {
        if is_hex(hex) {
            return Ok(format!("sha256:{hex}"));
        }
        return Err(format!("图片引用格式非法: {raw}"));
    }
    if is_hex(t) && t.len() == 64 {
        return Ok(format!("sha256:{t}"));
    }
    Err(format!(
        "图片引用必须是 sha256:… 形式（先用 vision action=read 取得引用），收到: {raw}"
    ))
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 供应商专属参数逃生口：`{"extra": {"style": "vivid"}}` 合并进请求体顶层。
/// 刻意不用 `extra_body` 这个名字 —— 那是 SDK 客户端概念，线上没有这个键
/// （修订稿 §2.2，真机 V6/V7 证明顶层字段直接可用）。
fn extra_params(parsed: &Value) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    if let Value::Object(map) = &parsed["extra"] {
        for (k, v) in map {
            if !k.trim().is_empty() {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

fn current_usage<R: tauri::Runtime>(cm: &ConfigManager<R>) -> MediaUsage {
    let today = today();
    cm.get::<MediaUsage>(KEY_USAGE)
        .unwrap_or_default()
        .rolled_to(&today)
}

fn record_usage<R: tauri::Runtime>(
    cm: &ConfigManager<R>,
    app: &tauri::AppHandle<R>,
    base: &MediaUsage,
    images: u32,
) {
    let today = today();
    let next = MediaUsage {
        day: today.clone(),
        calls: base.calls.saturating_add(1),
        images: base.images.saturating_add(images),
        video_seconds: base.video_seconds,
    };
    if let Err(e) = cm.set(KEY_USAGE, next) {
        // 记账失败不影响本次生成结果（钱已经花出去了），但必须留下痕迹：
        // 限额静默失效比报错更危险
        crate::emit_log(app, "warn", "Media", &format!("媒体用量记账失败: {e}"));
    }
}

/// 视频用量：与图像共用同一条 `KEY_USAGE` 记录（`calls` 是两组共享的当日发起次数，
/// 预算闸正是这么读的），差别只在累加的是 `video_seconds` 而不是 `images`。
fn record_video_usage<R: tauri::Runtime>(
    cm: &ConfigManager<R>,
    app: &tauri::AppHandle<R>,
    base: &MediaUsage,
    seconds: u32,
) {
    let today = today();
    let next = MediaUsage {
        day: today.clone(),
        calls: base.calls.saturating_add(1),
        images: base.images,
        video_seconds: base.video_seconds.saturating_add(seconds),
    };
    if let Err(e) = cm.set(KEY_USAGE, next) {
        // 同 record_usage：记账失败不影响本次生成（钱已花出去），但必须留痕
        crate::emit_log(app, "warn", "Media", &format!("媒体用量记账失败: {e}"));
    }
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 错误 → 给用户/模型看的一句话。`MediaError` 的 message 已是中文，
/// 这里只在末尾补一句下一步动作，避免模型原地重试。
fn describe(e: MediaError, vendor: &str) -> String {
    let hint = e.kind.retry_hint();
    match e.kind {
        crate::media::error::MediaErrorKind::QueueFull
        | crate::media::error::MediaErrorKind::RateLimited => {
            format!("{e}｜{hint}（供应商：{vendor}）")
        }
        crate::media::error::MediaErrorKind::NotConfigured
        | crate::media::error::MediaErrorKind::Unsupported
        | crate::media::error::MediaErrorKind::Auth
        | crate::media::error::MediaErrorKind::Budget => format!("{e}｜{hint}"),
        _ => format!("{e}"),
    }
}

// 前端媒体 part 的事件载荷在 `media::broadcast_generated`（后台完成路径共用同一份）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ref_accepts_prefixed_and_bare_hex() {
        let hex = "a".repeat(64);
        assert_eq!(
            normalize_ref(&format!("sha256:{hex}")).unwrap(),
            format!("sha256:{hex}")
        );
        assert_eq!(normalize_ref(&hex).unwrap(), format!("sha256:{hex}"));
        assert_eq!(
            normalize_ref(&format!("  sha256:{hex}  ")).unwrap(),
            format!("sha256:{hex}")
        );
        for bad in [
            "",
            "sha256:",
            "sha256:zz",
            "/tmp/a.png",
            "C:\\pics\\a.png",
            &"a".repeat(63),
        ] {
            assert!(normalize_ref(bad).is_err(), "{bad:?} 必须被拒");
        }
    }

    #[test]
    fn file_paths_are_deliberately_not_accepted_as_image_inputs() {
        // 收路径会绕过附件门禁，且模型拼的绝对路径换工作区就失效（设计稿 §5.1）
        let e = normalize_ref("D:\\Files\\x.png").unwrap_err();
        assert!(
            e.contains("vision action=read"),
            "错误要说清怎么拿到合法引用: {e}"
        );
    }

    #[test]
    fn input_refs_handles_absent_string_and_array_forms() {
        assert!(input_refs(&serde_json::json!({})).unwrap().is_empty());
        let hex = "b".repeat(64);
        let one = input_refs(&serde_json::json!({"images": format!("sha256:{hex}")})).unwrap();
        assert_eq!(one.len(), 1);
        let many =
            input_refs(&serde_json::json!({"images": [format!("sha256:{hex}"), "c".repeat(64)]}))
                .unwrap();
        assert_eq!(many.len(), 2);
        assert!(input_refs(&serde_json::json!({"images": 3})).is_err());
        assert!(input_refs(&serde_json::json!({"images": [null]})).is_err());
    }

    #[test]
    fn extra_params_merge_at_top_level_and_ignore_blank_keys() {
        let parsed = serde_json::json!({"extra": {"style": "vivid", "  ": 1, "n": 2}});
        let extra = extra_params(&parsed);
        assert_eq!(extra.len(), 2, "空键名要忽略");
        assert_eq!(extra["style"], Value::String("vivid".into()));
        assert!(extra_params(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn budget_exhaustion_message_tells_the_model_to_stop_retrying() {
        let e = MediaError::new(
            crate::media::error::MediaErrorKind::Budget,
            "今日生成次数已用尽（3/3）。",
        );
        let s = describe(e, "Agnes AI");
        assert!(s.contains("今日生成次数已用尽"));
        assert!(!s.contains("Agnes"), "预算是我们自己的闸，不该挂供应商名");
    }

    #[test]
    fn queue_full_keeps_the_vendor_name_for_support() {
        let e = MediaError::new(crate::media::error::MediaErrorKind::QueueFull, "队列满载");
        let s = describe(e, "Agnes AI");
        assert!(s.contains("Agnes AI"), "容量问题要能看出是哪家: {s}");
        assert!(s.contains("稍后再试"));
    }

    #[test]
    fn today_is_a_local_iso_date_the_usage_key_can_roundtrip() {
        let d = today();
        assert_eq!(d.len(), 10, "{d}");
        assert_eq!(d.split('-').count(), 3);
        // rolled_to 依赖这个格式做字典序比较前的相等判断
        let u = MediaUsage {
            day: d.clone(),
            calls: 2,
            images: 3,
            video_seconds: 0,
        };
        assert_eq!(u.rolled_to(&d).calls, 2);
        assert_eq!(u.rolled_to("1970-01-01").calls, 0);
    }

    /// 默认关闭（R7）：这个断言的意义是——如果有人把 MediaGroupConfig::enabled
    /// 的默认值改成 true，这里会红，而不是等用户被一个会扣钱的工具吓到。
    #[test]
    fn image_generation_is_off_by_default() {
        assert!(!MediaGroupConfig::default().enabled);
        assert!(!MediaGroup::Image.keyring_account().contains("providers"));
    }

    #[test]
    fn video_generation_is_off_by_default_and_has_its_own_keyring_slot() {
        // 图像与视频是**两个配置组**（用户 2026-09-24 拍板）：两组共用一把 key 会让
        // "只授权图像、不授权视频" 这种配置无法表达，而视频是按秒计费的。
        assert!(!MediaGroupConfig::default().enabled);
        assert_ne!(
            MediaGroup::Image.keyring_account(),
            MediaGroup::Video.keyring_account(),
            "两组密钥必须分开存"
        );
        assert_ne!(
            MediaGroup::Image.config_key(),
            MediaGroup::Video.config_key()
        );
    }

    #[test]
    fn video_capability_is_decided_by_input_image_count() {
        assert_eq!(video_capability(0).unwrap(), MediaCapability::TextToVideo);
        assert_eq!(video_capability(1).unwrap(), MediaCapability::ImageToVideo);
        assert_eq!(
            video_capability(2).unwrap(),
            MediaCapability::FirstLastFrame
        );
        let e = video_capability(3).unwrap_err();
        assert!(e.contains("2 张"), "拒收要带上限与语义: {e}");
    }

    #[test]
    fn omitted_duration_is_the_default_not_an_invalid_input() {
        for src in ["{}", r#"{"duration_secs":null}"#] {
            let p: Value = serde_json::from_str(src).unwrap();
            assert_eq!(
                parse_duration_secs(&p).unwrap(),
                None,
                "{src}：省略时长是合法写法（用供应商默认值）"
            );
        }
        assert_eq!(
            parse_duration_secs(&serde_json::json!({"duration_secs": 8})).unwrap(),
            Some(8)
        );
        // 每一个都必须**点名参数**——模型看不到参数名就只会重复调用
        for bad in [
            r#"{"duration_secs":0}"#,
            r#"{"duration_secs":-3}"#,
            r#"{"duration_secs":"5"}"#,
            r#"{"duration_secs":1.5}"#,
            r#"{"duration_secs":1000}"#,
        ] {
            let p: Value = serde_json::from_str(bad).unwrap();
            let e = parse_duration_secs(&p).unwrap_err();
            assert!(e.contains("duration_secs"), "{bad} 的错误要点名参数: {e}");
        }
    }

    #[test]
    fn backgrounded_envelope_keeps_the_shell_family_shape() {
        // 首两行是**跨端约定**：模型据此知道"别再等了，继续说话"，前端据 task_id 对卡片。
        // （agent_loop 的 validate_tool_output 目前只对 bash/shell 校验这个前缀，
        //   本工具不在其中——所以这条测试是这个形状唯一的守门人。）
        let e = backgrounded_envelope("mt-42", "agnes-video-v2");
        assert!(
            e.starts_with("已转后台\nbackground_task_id: mt-42\n"),
            "{e}"
        );
        assert!(
            e.contains("无需等待") || e.contains("不要重复"),
            "必须阻止模型轮询自己: {e}"
        );
        assert!(e.contains("mt-42"), "task_id 要能被前端任务卡对上: {e}");
    }

    #[test]
    fn video_envelope_uses_video_refs_and_never_invents_dimensions() {
        let stored = vec![store::StoredMedia {
            id: format!("sha256:{}", "d".repeat(64)),
            media_type: "video/mp4",
            kind: crate::media::types::AssetKind::Video,
            bytes: 4_096,
            width: None,
            height: None,
            duration_secs: Some(4.0),
            path: std::path::PathBuf::new(),
        }];
        let e = video_envelope("m", &stored);
        // `[image:` 会被 expand_message_images 当图片内联给模型（视频不行）；
        // 宽高未知时必须说"尺寸未知"，不能拿请求参数冒充供应商实际返回的结果（B7）。
        assert!(e.contains("[video:") && !e.contains("[image:"), "{e}");
        assert!(e.contains("尺寸未知"), "{e}");
        assert!(
            e.contains("4096 字节") || e.contains("4 KB"),
            "字节数要如实报: {e}"
        );
        assert!(!e.contains("sha256:sha256"), "前缀不能重复: {e}");
    }

    /// n 个媒体条目的夹具（`is_video` 决定 kind/media_type/时长；id 是 64 位 hex 形状）。
    fn stored_n(is_video: bool, n: usize) -> Vec<store::StoredMedia> {
        (0..n)
            .map(|i| store::StoredMedia {
                id: format!(
                    "sha256:{}",
                    ((b'a' + i as u8) as char).to_string().repeat(64)
                ),
                media_type: if is_video { "video/mp4" } else { "image/png" },
                kind: if is_video {
                    crate::media::types::AssetKind::Video
                } else {
                    crate::media::types::AssetKind::Image
                },
                bytes: 4_096,
                width: None,
                height: None,
                duration_secs: if is_video { Some(4.0) } else { None },
                path: std::path::PathBuf::new(),
            })
            .collect()
    }

    /// **跨端契约锚**（补上评审批次 4 遗留的第 3 项）：产出方的**真信封**必须过得了
    /// 运行时的输出校验器。两侧共用 `ENVELOPE_*` 前缀常量，所以这条测的是"产出方还在
    /// 按契约产出"，而不是"两个字面量碰巧相同"。
    /// 三种信封形状（图像 / 图像超引用上限 / 视频前台 / 视频转后台）全部要过。
    ///
    /// 变异自证的两条教训（都实测过）：① **一次只注入一个突变**——先前同时把校验器的
    /// 工具名改错 + 把产出方的 `[image:` 改坏，校验器已被 neuter，正锚自然不可能红，
    /// 白跑一轮；② 这轮红/绿的反差暴露出校验器 `contains("[image:")` 的假绿
    /// （结尾提示语里就有一个示意的 `[image:sha256:…]`）→ 已改成按**整行**判。
    #[test]
    fn envelopes_satisfy_the_runtime_output_contract() {
        let cases: Vec<(&str, String)> = vec![
            (
                "media_image",
                image_envelope("m", &stored_n(false, 1), None),
            ),
            (
                "media_image",
                image_envelope(
                    "m",
                    &stored_n(false, MAX_REFERENCES_IN_ENVELOPE + 3),
                    Some("更细的提示词"),
                ),
            ),
            (
                "media_generate_video",
                video_envelope("m", &stored_n(true, 1)),
            ),
            ("media_generate_video", backgrounded_envelope("mt-42", "m")),
        ];
        for (tool, env) in cases {
            if let Some(anomaly) = crate::runtime::agent_loop::validate_tool_output(tool, &env) {
                panic!("{tool} 的真信封未通过运行时契约：{anomaly}\n信封: {env}");
            }
        }
    }

    /// 反向半边（防上一条假绿）：形状破了必须报出来。
    /// 这些是**真实可能的退化**，不是随手编的字符串——少写引用行、把计数算成 0、
    /// task_id 拿成空串，都是这套信封历史上出过的形态。
    #[test]
    fn malformed_media_envelopes_are_flagged_at_runtime() {
        let v = crate::runtime::agent_loop::validate_tool_output;
        for (env, why) in [
            ("", "空输出"),
            ("任务已开始，请稍后查看", "未知形状（既非前台也非转后台）"),
            (
                "已生成 0 张图片（模型 m，尺寸未知，image/png，共 0 字节）。\n",
                "零产物",
            ),
            // 真·退化形态：引用行整段丢了，但结尾提示语里还留着一个示意的 `[image:sha256:…]`。
            // 校验器若用 `contains("[image:")` 就会在这里假绿（实测过）。
            (
                "已生成 1 张图片（模型 m，尺寸未知，image/png，共 4096 字节）。\n\
                 可用 vision action=read 或直接引用上面的 [image:sha256:…] 在后续回合查看这些图。",
                "引用行丢失（散文里的示意 [image:] 不得顶替）",
            ),
            (
                "已转后台\nbackground_task_id: \n视频仍在生成（模型 m）。",
                "task_id 为空",
            ),
        ] {
            // 两个工具名各自都要落进这条臂——只测一个名的话，另一个改名后
            // 校验臂会静默失配（`_ => None` 让正锚永远绿，那才是真正的假绿来源）。
            for tool in ["media_image", "media_generate_video"] {
                assert!(
                    v(tool, env).is_some(),
                    "{tool}: {why} 未被契约校验拦住: {env:?}"
                );
            }
        }
        // 只有视频能转后台：图像侧不存在该分支，别把两种工具混成一个判定
        assert!(v(
            "media_generate_video",
            "已转后台\nbackground_task_id: mt-1\n仍在生成"
        )
        .is_none());
        assert!(
            v(
                "media_image",
                "已转后台\nbackground_task_id: mt-1\n仍在生成"
            )
            .is_none(),
            "图像侧不会产出转后台信封，但校验器不该为此误报"
        );
    }

    /// 图像信封的形状（此前**零**覆盖）：引用行、超上限的"另有 N 张"、供应商改写提示词。
    #[test]
    fn image_envelope_lists_refs_and_reports_hidden_ones() {
        let one = image_envelope("m", &stored_n(false, 1), None);
        assert!(one.starts_with("已生成 1 张图片（模型 m，"), "{one}");
        assert!(
            one.contains("[image:") && one.contains("image/png"),
            "{one}"
        );
        assert!(!one.contains("另有"), "未超上限不该说\"另有\": {one}");
        assert!(!one.contains("改写"), "没改写时不得凭空声称: {one}");

        let many = image_envelope(
            "m",
            &stored_n(false, MAX_REFERENCES_IN_ENVELOPE + 2),
            Some("加了些限定词"),
        );
        assert!(
            many.starts_with(&format!("已生成 {} 张图片", MAX_REFERENCES_IN_ENVELOPE + 2)),
            "{many}"
        );
        assert!(
            many.contains("另有 2 张未在此列出"),
            "超上限要如实说明: {many}"
        );
        assert!(many.contains("供应商改写了提示词：加了些限定词"), "{many}");
        // 独立成行的引用数量钳制在上限内（信封不能把会话历史撑大）。
        // 数 `\n[image:` 而不是 `[image:`：结尾提示语里也含一个 `[image:sha256:…]` 示例。
        assert_eq!(
            many.matches("\n[image:").count(),
            MAX_REFERENCES_IN_ENVELOPE
        );
    }
}
