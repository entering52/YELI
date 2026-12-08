// send_sticker Agent Tool — 表情包（夜璃用图片表达情绪）
// 架构：LLM（选 id / emotion / query；或 list 看目录）→ Rust（清单解析 + 通道裁决）→
//   float：复用 show_float 的同一条裁决链（perception 门的全屏/会议硬否决 + 5s/3 次防洪限流），
//          经 `float_window::execute_show_float_inner` 以 style="sticker" + image 路径下发；
//   chat ：Rust 直接落库一条 assistant 表情消息并 emit `sticker://chat`，前端追加气泡——
//          不依赖 LLM 把 markdown 照抄进正文（旧路径不可靠：模型可能不放/改写 URL）；
//   im   ：仅 QQ（2026-11-05 裁决：不做跨平台通用抽象）。复用 im_send 的 owner 解析，直连
//          `ImManager::send`（阶段四：不再经前端往返回执），但**免确认、不占其限流配额**。
//          图片字节 base64 直接交给 Rust QQ 适配器，走富媒体上传（files →
//          file_info → msg_type=7 media），不支持内嵌 emoji 格式发自定义图。
// 资源：内置 66 张在 `public/stickers/`（webview 同源 `/stickers/<file>`；字节经 build.rs
//   生成的 include_bytes! 表编译期嵌入，IM 上传用，打包后无文件定位问题）。
//   用户可随时向 `app_data/stickers/` 添加图片：运行时扫描自动入录（id=文件名去扩展名，
//   与内置同 id 则覆盖内置）；可选 `stickers.json` 提供 label/tags/emotion 元数据，
//   缺省 label=文件名、emotion=neutral。用户表情前端经 asset 协议渲染。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;

use tauri::Emitter;

use super::{ToolMeta, TOOL_TIMEOUT_FAST_SECS};
use crate::ai_chat::types::{DangerLevel, ToolDefinition};

/// TOOL_CATALOG 登记项（定义放本文件而非 mod.rs：mod.rs 受文件行数棘轮约束只许变小）。
/// danger=Safe：只在用户自己的屏幕/聊天里展示一张预置图片，无副作用；float 通道的
/// 全屏/会议否决与防洪限流由 show_float 的同一条裁决链承担。
/// minimal=true（2026-12-08）：表情是陪伴对话的表达手段，日常档（含 IM 远程回合）必须可用；
/// 它不是命令行工具，`remote_minimal_tool_definitions` 只剔除 bash/shell，不会误伤。
pub const META: ToolMeta = ToolMeta {
    name: "send_sticker",
    danger: DangerLevel::Safe,
    concurrent: false,
    report_safe: false,
    minimal: true,
    builtin: true,
    timeout_secs: TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// 模型看见的 schema（builtin_tool_definitions 引用）
pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "send_sticker".into(),
        description: "发送一张表情包来表达情绪（内置 66 张猫娘表情 + 用户目录自定义表情）。先不确定有哪些时传 list:true 获取紧凑目录（id:标签）；之后用 id 精确指定，或用 emotion（neutral/happy/sad/angry/surprised/shy/thinking/sleepy）/query（如「晚安」「加油」）让系统匹配。channel 可以省略：系统会按当前场景自动选通道——在 QQ 等 IM 会话里发给主人（im，免确认）；聊天室窗口开着时直接插入聊天气泡（chat，无需在正文贴图）；其余（桌面、后台）走屏幕浮窗（float，受全屏/会议否决与频率限制，可能返回 blocked）。只有需要跨端指定时才显式填写 float/chat/im。表情已进聊天气泡时不要在正文重复贴图；返回 blocked 就作罢，不要重试。克制使用：情绪到位时偶尔一张，不要每句都发。".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "id":{"type":"string","description":"表情 id，如 s17（list 可得）"},
            "emotion":{"type":"string","enum":CANONICAL_EMOTIONS,"description":"按情绪挑选"},
            "query":{"type":"string","description":"关键词（标签/用途，如 晚安、加油、害羞）"},
            "channel":{"type":"string","enum":["float","chat","im"],"description":"通常省略（自动：IM 会话→im，聊天室可见→chat，否则 float）；跨端指定时才填：float 屏幕浮窗 / chat 聊天气泡 / im 经 QQ 发给主人"},
            "list":{"type":"boolean","description":"true 时只返回目录（可配合 emotion 过滤），不发送"}
        }}),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    }
}

use super::live2d_act::CANONICAL_EMOTIONS;

/// 前端静态路径前缀（`public/stickers/` → `/stickers/`）
const URL_PREFIX: &str = "/stickers/";

static MANIFEST_JSON: &str = include_str!("../../../../../../public/stickers/stickers.json");

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Sticker {
    pub id: String,
    pub file: String,
    pub label: String,
    pub tags: Vec<String>,
    pub emotion: String,
    /// true = 用户目录（app_data/stickers）添加的表情：字节读盘、前端走 asset 协议；
    /// false = 内置（public/stickers，字节编译期嵌入、webview 同源静态 URL）
    #[serde(skip)]
    pub user_added: bool,
}

include!(concat!(env!("OUT_DIR"), "/stickers_builtin.rs"));

static CATALOG: LazyLock<Vec<Sticker>> = LazyLock::new(|| {
    // 清单是编译期嵌入的常量；解析失败 = 构建产物损坏，由单测在 CI 拦截
    serde_json::from_str(MANIFEST_JSON).unwrap_or_else(|e| {
        tracing::error!("stickers.json 解析失败: {e}");
        Vec::new()
    })
});

pub fn catalog() -> &'static [Sticker] {
    &CATALOG
}

/// 同分候选轮换计数（同一情绪反复发不会永远是同一张）
static PICK: AtomicUsize = AtomicUsize::new(0);

/// 取下一个轮换序号（show_float 自动配图与 send_sticker 共用同一份计数，
/// 两条路径交替出现时也不会连续撞同一张）
pub(crate) fn next_pick() -> usize {
    PICK.fetch_add(1, Ordering::Relaxed)
}

/// 紧凑目录：`id:标签` 以空格分隔；可按情绪过滤。供 LLM 自选。
pub fn list_compact(emotion: Option<&str>) -> String {
    list_compact_in(catalog(), emotion)
}

pub fn list_compact_in(cat: &[Sticker], emotion: Option<&str>) -> String {
    cat.iter()
        .filter(|s| emotion.is_none_or(|e| s.emotion == e))
        .map(|s| format!("{}:{}", s.id, s.label))
        .collect::<Vec<_>>()
        .join(" ")
}

fn query_score(s: &Sticker, q: &str) -> u32 {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return 0;
    }
    let label = s.label.to_lowercase();
    let mut best = 0;
    if label == q {
        best = best.max(20);
    } else if label.contains(&q) {
        best = best.max(10);
    } else if q.contains(&label) {
        best = best.max(8);
    }
    for t in &s.tags {
        let t = t.to_lowercase();
        if t == q {
            best = best.max(6);
        } else if t.contains(&q) || q.contains(&t) {
            best = best.max(3);
        }
    }
    best
}

fn norm(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// 用户表情目录：`app_data/stickers`（用户可随时添加图片，运行时扫描入录）
pub fn user_stickers_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> std::path::PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|d| d.join("stickers"))
        .unwrap_or_else(|_| std::path::PathBuf::from("stickers"))
}

const USER_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// 扫描用户目录：图片文件自动入录（id = 文件名去扩展名）；可选 `stickers.json`
/// （与内置清单同构的数组）按 file 提供 label/tags/emotion，缺省 label=文件名、
/// emotion=neutral。目录不存在/读取失败 → 空目录（不阻断内置表情）。
fn load_user_catalog(dir: &std::path::Path) -> Vec<Sticker> {
    let meta: Vec<Sticker> = std::fs::read_to_string(dir.join("stickers.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Sticker>>(&s).ok())
        .unwrap_or_default();
    let mut out: Vec<Sticker> = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|x| x.to_str()) else {
            continue;
        };
        if !USER_IMAGE_EXTS.contains(&ext.to_lowercase().as_str()) {
            continue;
        }
        let Some(file) = p.file_name().and_then(|x| x.to_str()) else {
            continue;
        };
        let stem = p
            .file_stem()
            .and_then(|x| x.to_str())
            .unwrap_or(file)
            .to_string();
        if stem.is_empty() {
            continue;
        }
        let mut st = meta
            .iter()
            .find(|m| m.file == file)
            .cloned()
            .unwrap_or_else(|| Sticker {
                id: stem.clone(),
                file: file.to_string(),
                label: stem.clone(),
                tags: vec![stem.clone()],
                emotion: "neutral".into(),
                user_added: false,
            });
        // id 永远锚定文件名（用户 json 里的 id 字段不信任，避免与文件错位）
        st.id = stem;
        st.file = file.to_string();
        st.user_added = true;
        if st.label.trim().is_empty() {
            st.label = st.id.clone();
        }
        if st.tags.is_empty() {
            st.tags = vec![st.label.clone()];
        }
        if !CANONICAL_EMOTIONS.contains(&st.emotion.as_str()) {
            st.emotion = "neutral".into();
        }
        out.push(st);
    }
    out
}

/// 内置 + 用户合并目录：同 id 时用户覆盖内置（允许替换内置表情）。
/// 每次工具调用现扫——目录小（几十文件），换来"扔图即用"无需重启。
pub fn merged_catalog<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Vec<Sticker> {
    let mut out: Vec<Sticker> = catalog().to_vec();
    merge_user(&mut out, load_user_catalog(&user_stickers_dir(app)));
    out
}

fn merge_user(cat: &mut Vec<Sticker>, user: Vec<Sticker>) {
    for u in user {
        if let Some(pos) = cat.iter().position(|s| s.id == u.id) {
            cat[pos] = u;
        } else {
            cat.push(u);
        }
    }
}

/// 表情图片字节：内置取编译期嵌入表；用户读盘。IM 上传用。
pub fn sticker_bytes<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    s: &Sticker,
) -> Result<Vec<u8>, String> {
    if s.user_added {
        let p = user_stickers_dir(app).join(&s.file);
        std::fs::read(&p).map_err(|e| format!("读取表情文件 {} 失败: {e}", s.file))
    } else {
        BUILTIN_STICKER_BYTES
            .iter()
            .find(|(f, _)| *f == s.file)
            .map(|(_, b)| b.to_vec())
            .ok_or_else(|| format!("内置表情 {} 的字节未嵌入（构建产物损坏）", s.file))
    }
}

/// 前端展示引用：内置 = webview 同源 `/stickers/<file>`；用户 = 绝对路径（前端 convertFileSrc）
pub fn display_ref<R: tauri::Runtime>(app: &tauri::AppHandle<R>, s: &Sticker) -> String {
    if s.user_added {
        user_stickers_dir(app)
            .join(&s.file)
            .to_string_lossy()
            .to_string()
    } else {
        format!("{URL_PREFIX}{}", s.file)
    }
}

/// 解析：id 精确 → 否则 emotion/query 综合打分取最高分（同分按 `pick` 轮换）。
/// 纯函数（pick 由调用方注入），便于确定性测试。
pub fn resolve(
    id: Option<&str>,
    emotion: Option<&str>,
    query: Option<&str>,
    pick: usize,
) -> Result<&'static Sticker, String> {
    resolve_in(catalog(), id, emotion, query, pick)
}

/// resolve 的目录注入版（内置+用户合并目录用）
pub fn resolve_in<'a>(
    cat: &'a [Sticker],
    id: Option<&str>,
    emotion: Option<&str>,
    query: Option<&str>,
    pick: usize,
) -> Result<&'a Sticker, String> {
    if let Some(id) = norm(id) {
        let want = id.to_lowercase();
        let want = if want.chars().all(|c| c.is_ascii_digit()) {
            format!("s{want}")
        } else {
            want
        };
        return cat.iter().find(|s| s.id == want).ok_or_else(|| {
            format!(
                "未知表情 id `{id}`（共 {} 个）。请用 list:true 查看可用 id，或改用 emotion/query 检索。",
                cat.len()
            )
        });
    }
    let emotion = norm(emotion).map(str::to_lowercase);
    if let Some(e) = &emotion {
        if !CANONICAL_EMOTIONS.contains(&e.as_str()) {
            return Err(format!(
                "未知 emotion `{e}`，仅支持 {}",
                CANONICAL_EMOTIONS.join("/")
            ));
        }
    }
    let query = norm(query);
    if emotion.is_none() && query.is_none() {
        return Err("需要 id / emotion / query 之一（或 list:true 先查看目录）".into());
    }
    let scored: Vec<(u32, &Sticker)> = cat
        .iter()
        .map(|s| {
            let qs = query.map_or(0, |q| query_score(s, q));
            let es = if emotion.as_deref() == Some(s.emotion.as_str()) {
                5
            } else {
                0
            };
            (qs + es, s)
        })
        .filter(|(sc, _)| *sc > 0)
        .collect();
    let top = scored.iter().map(|(sc, _)| *sc).max().ok_or_else(|| {
        format!(
            "没有匹配的表情（query={:?}, emotion={:?}）。请用 list:true 查看目录。",
            query, emotion
        )
    })?;
    let ties: Vec<&Sticker> = scored
        .iter()
        .filter(|(sc, _)| *sc == top)
        .map(|(_, s)| *s)
        .collect();
    Ok(ties[pick % ties.len()])
}

/// 缺省通道（`channel` 未传时）：IM 会话（`im-owner` 及任何 `im-*`）→ im；
/// 聊天室窗口可见且未最小化 → chat；其余（主控台快捷输入、桌宠、后台自发）→ float。
fn default_channel(session_id: &str, chat_room_visible: bool) -> &'static str {
    if session_id.starts_with("im-") {
        "im"
    } else if chat_room_visible {
        "chat"
    } else {
        "float"
    }
}

fn chat_room_visible<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    use tauri::Manager;
    app.get_webview_window("chat-room")
        .is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
}

/// send_sticker 入口：`{id?, emotion?, query?, channel?: float|chat|im, list?: bool}`；
/// `channel` 缺省时按 [`default_channel`] 自动推导，显式传入则严格照办。
pub(crate) async fn execute_send_sticker_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    session_id: &str,
    placement: Option<(&str, &str)>,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(if args.trim().is_empty() { "{}" } else { args })
            .map_err(|e| format!("参数解析失败: {e}"))?;
    let s = |k: &str| v[k].as_str();

    let cat = merged_catalog(app);

    if v["list"].as_bool().unwrap_or(false) {
        let emo = s("emotion").map(str::trim).filter(|e| !e.is_empty());
        if let Some(e) = emo {
            if !CANONICAL_EMOTIONS.contains(&e) {
                return Err(format!("未知 emotion `{e}`"));
            }
        }
        return Ok(format!(
            "表情目录（id:标签）：{}",
            list_compact_in(&cat, emo)
        ));
    }

    let channel =
        s("channel").unwrap_or_else(|| default_channel(session_id, chat_room_visible(app)));
    if !matches!(channel, "float" | "chat" | "im") {
        return Err("channel 仅支持 float/chat/im".into());
    }

    let st = resolve_in(
        &cat,
        s("id"),
        s("emotion"),
        s("query"),
        PICK.fetch_add(1, Ordering::Relaxed),
    )?;

    if channel == "chat" {
        let url = display_ref(app, st);
        // 结构化注入：Rust 直接落库 + 事件推送，正文不再依赖模型照抄 markdown
        let entry_id =
            crate::chat_history::persist_sticker_message(app, session_id, st, &url, placement)
                .await;
        let placement_json = placement.map(|(turn_id, after_tool_id)| {
            serde_json::json!({
                "turnId": turn_id,
                "afterToolId": after_tool_id,
            })
        });
        let payload = serde_json::json!({
            "sessionId": session_id,
            "entryId": entry_id,
            "label": st.label,
            "url": url,
            "userAdded": st.user_added,
            "placement": placement_json,
        });
        if let Err(e) = app.emit(crate::events::EVENT_STICKER_CHAT, payload) {
            tracing::warn!("sticker://chat 事件发射失败: {e}");
        }
        return Ok(format!(
            "已把表情 {}「{}」插入聊天气泡（用户已能看到，无需在正文重复贴图）",
            st.id, st.label
        ));
    }

    if channel == "im" {
        return execute_im_sticker(app, st).await;
    }

    let url = display_ref(app, st);
    let float_args = serde_json::json!({
        "content": st.label,
        "style": "sticker",
        "position": "auto",
    })
    .to_string();
    let r = super::float_window::execute_show_float_inner(app, &float_args, Some(url)).await?;
    Ok(format!("{r} 表情 {}「{}」", st.id, st.label))
}

/// IM 表情发送（仅 QQ，2026-11-05 用户裁决：免确认、不限流、不做跨平台抽象）。
/// 复用 im_send 的 owner 配置键；图片字节 base64 直传给 `ImManager::send`，
/// QQ 适配器走富媒体上传（阶段四 Commit 2：不再经前端往返回执）。
async fn execute_im_sticker<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    st: &Sticker,
) -> Result<String, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use tauri::Manager;

    let owner: Option<String> = app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| {
            cm.get::<Option<String>>(&super::im_send::owner_key("qq"))
                .flatten()
                .filter(|s| !s.trim().is_empty())
        });
    let owner = owner.ok_or_else(|| {
        "QQ 尚未绑定 owner——请先在设置页登录并绑定（扫码登录者本人即 owner）".to_string()
    })?;

    let bytes = sticker_bytes(app, st)?;
    let mgr = app
        .try_state::<crate::im::manager::ImManager<R>>()
        .ok_or_else(|| "IM 管理器未就绪（应用仍在启动或已在关闭）".to_string())?;
    let outcome = mgr
        .send(crate::im::manager::ImSendRequest {
            channel: "qq".to_string(),
            to_user: owner,
            text: String::new(),
            media: Some(crate::im::types::OutboundImMedia {
                file_name: st.file.clone(),
                data_base64: STANDARD.encode(bytes),
            }),
        })
        .await;
    if outcome.ok {
        Ok(format!("已通过 QQ 发送表情 {}「{}」", st.id, st.label))
    } else {
        let err = outcome.error.unwrap_or_else(|| "未知错误".to_string());
        Err(format!("QQ 表情发送失败: {err}"))
    }
}

#[cfg(test)]
#[path = "sticker_tests.rs"]
mod tests;
