// 媒体生成 — 文生图 / 图生图 / 多图合成 / 视频生成
//
// 分层（设计稿 docs/媒体生成能力接入设计_20260921.md §4.1）：
//   工具层（ai_chat/tools/media_tools.rs）
//     → 内部统一模型（types.rs：capability + MediaRequest，**不含任何供应商字段名**）
//     → 供应商差异表（spec.rs：四处差异收敛为数据）
//     → 响应解读（response.rs：路径表 + 空值即未命中）
//     → 落盘 + 任务生命周期（store.rs / task.rs）
//
// 本模块的**存在理由**是「换供应商 = 改配置而不是改代码」（验收 A1）。任何把供应商名
// 字面量写进 types.rs / response.rs 的改动都在削弱它——要加供应商就加一条 spec 常量。
//
// 修订依据：docs/媒体生成真机二轮实测与验收修订_20260924.md（2026-09-24 真机一手证据）。

pub mod client;
pub mod config;
pub mod db;
pub mod error;
pub mod paths;
pub mod response;
pub mod service;
pub mod spec;
pub mod store;
pub mod task;
pub mod types;
pub mod video;

/// 真机探针（全部 `#[ignore]`，见模块内跑法）。不进产物。
#[cfg(test)]
pub mod live_probe;
/// 测试用替身供应商（零新增依赖，见文件头说明）。不进产物。
#[cfg(test)]
pub mod mock;

pub use config::{MediaGroup, MediaGroupConfig, MediaPreset, ResolvedEndpoint};
pub use error::{MediaError, MediaErrorKind};
pub use response::{read_image_outcome, read_poll, read_task_id};
pub use service::generate_images;
pub use spec::{AdapterSpec, AGNES, ALL_SPECS, OPENAI_COMPAT};
pub use store::{admit as admit_media, init_root as init_media_root, resolve as resolve_media};
pub use types::{
    AssetKind, AssetOrigin, ImageSource, InputRole, MediaAsset, MediaCapability, MediaInput,
    MediaOutcome, MediaRequest, ResolutionTier, TaskPhase, TaskPoll,
};

/// 广播「一批媒体已落盘」，前端据此在会话里插入 media part
/// （`src/types/events.ts` 的 MEDIA_GENERATED）。
///
/// 前台与后台两条完成路径共用这一份：后台此前只投 `EVENT_TASK_STATUS`（给模型看的
/// 隐藏汇报回合），于是**用户永远看不到那条视频**，除非模型主动提它。
/// 发不出去不影响生成结果——文本信封是可用的兜底，所以只记 warn。
///
/// `capability` 收 `&str` 而不是枚举：后台路径手上只有任务台账里那个字符串
/// （`MediaTask` 按列存），换成枚举就得先回答「解析失败怎么办」——而这里没有任何
/// 理由因为一个字符串对不上，就丢弃一条已经落盘的资产。
pub fn broadcast_generated<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    capability: &str,
    stored: &[store::StoredMedia],
) {
    use tauri::Emitter;
    let payload = serde_json::json!({
        "capability": capability,
        "assets": stored.iter().map(|s| serde_json::json!({
            "id": s.id,
            "kind": match s.kind { AssetKind::Image => "image", _ => "video" },
            "mediaType": s.media_type,
            "bytes": s.bytes,
            "width": s.width,
            "height": s.height,
            "durationSecs": s.duration_secs,
        })).collect::<Vec<_>>(),
    });
    if let Err(e) = app.emit(crate::events::EVENT_MEDIA_GENERATED, &payload) {
        crate::emit_log(app, "warn", "Media", &format!("媒体事件发射失败: {e}"));
    }
}
