// 媒体生成 — 响应解读
// 职责: 用 spec 声明的候选路径表，把供应商 JSON 变成内部 MediaOutcome / TaskPoll。
//       **本文件不含任何供应商名与字段名字面量**——那些都在 spec.rs 的表里。
// 规则: 空串视为未命中（见 paths.rs 与 A13）；2xx 但取不到资产必须显式报错，
//       绝不返回「空的资产列表」让上层把成功当事实。

use base64::Engine as _;
use serde_json::Value;

use super::error::{MediaError, MediaErrorKind};
use super::paths::{first_str, lookup, lookup_str};
use super::spec::{AdapterSpec, StatusMeaning};
use super::types::{
    AssetKind, AssetOrigin, MediaAsset, MediaCapability, MediaOutcome, TaskPhase, TaskPoll,
};

/// 图像响应 → 资产列表。
/// 图像响应 → 资产列表。
///
/// 遍历 spec 声明的**容器路径**（`data` / `output` / `assets` / …），数组逐元素展开 ——
/// `n>1` 时只取第一张是产品级丢数据。容器解析不到时把根节点当单资产
/// （`{"url":"..."}` 这种平铺形态真实存在）。
pub fn read_image_outcome(spec: &AdapterSpec, body: &Value) -> Result<MediaOutcome, MediaError> {
    let mut assets = Vec::new();
    let mut revised_prompt: Option<String> = None;

    for path in spec.image.asset_paths {
        let Some(node) = lookup(body, path) else {
            continue;
        };
        match node {
            Value::Array(items) => {
                for item in items {
                    push_asset(&mut assets, spec, item);
                    if revised_prompt.is_none() {
                        revised_prompt =
                            first_str(item, spec.image.revised_prompt_keys).map(str::to_string);
                    }
                }
            }
            single => {
                push_asset(&mut assets, spec, single);
                if revised_prompt.is_none() {
                    revised_prompt =
                        first_str(single, spec.image.revised_prompt_keys).map(str::to_string);
                }
            }
        }
    }
    if assets.is_empty() {
        push_asset(&mut assets, spec, body);
    }
    // 非标准顶层 task_id（V3 实测 Agnes 图像响应带它）——仅记录，供溯源
    let vendor_task_id = lookup_str(body, "task_id").map(str::to_string);

    if assets.is_empty() {
        return Err(MediaError::new(
            MediaErrorKind::EmptyResult,
            format!(
                "{} 返回成功但未给出图片（已知容器路径 {:?} 内既无 base64 也无 url）",
                spec.label, spec.image.asset_paths
            ),
        ));
    }
    Ok(MediaOutcome {
        assets,
        revised_prompt,
        vendor_task_id,
    })
}

/// 从单个资产节点取 base64 或 url。**base64 优先**：省一跳下载，且不受外链有效期影响。
fn push_asset(out: &mut Vec<MediaAsset>, spec: &AdapterSpec, node: &Value) {
    if let Some(b64) = first_str(node, spec.image.inline_keys) {
        // 供应商偶尔给不带 `data:` 前缀的裸 base64，也可能给完整 data URL——两种都要能吃下
        let payload = b64.rsplit(',').next().unwrap_or(b64);
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(payload.trim()) {
            if !bytes.is_empty() {
                out.push(MediaAsset {
                    kind: AssetKind::Image,
                    origin: AssetOrigin::Inline(bytes),
                    expires_at: None,
                });
                return;
            }
        }
    }
    if let Some(url) = first_str(node, spec.image.url_keys) {
        out.push(MediaAsset {
            kind: AssetKind::Image,
            origin: AssetOrigin::RemoteUrl(url.to_string()),
            expires_at: None,
        });
    }
}

/// 视频建任务响应 → task_id。
pub fn read_task_id(spec: &AdapterSpec, body: &Value) -> Result<String, MediaError> {
    first_str(body, spec.task_id_paths)
        .map(str::to_string)
        .ok_or_else(|| {
            MediaError::new(
                MediaErrorKind::EmptyResult,
                format!(
                    "{} 建任务成功但响应里没有任务 id（无法继续轮询）",
                    spec.label
                ),
            )
        })
}

/// 轮询响应 → 一帧归一化状态。
/// 未知 status 词 → `Running`（**继续轮询**），而不是判失败：供应商会加中间态，
/// 把它当失败会让一次无害的字段变更打断用户任务。
pub fn read_poll(spec: &AdapterSpec, body: &Value) -> TaskPoll {
    let raw_status = first_str(body, spec.status_paths);
    let status = match raw_status.and_then(|s| spec.status_meaning(s)) {
        Some(m) => match m {
            StatusMeaning::Queued => TaskPhase::Queued,
            StatusMeaning::Running => TaskPhase::Running,
            StatusMeaning::Completed => TaskPhase::Completed,
            StatusMeaning::Failed => TaskPhase::Failed,
            StatusMeaning::Expired => TaskPhase::Expired,
            StatusMeaning::Cancelled => TaskPhase::Failed,
        },
        // 没有状态字段但已经能取到资产 → 按完成处理
        None => {
            if first_str(body, spec.video_result_paths).is_some() {
                TaskPhase::Completed
            } else {
                TaskPhase::Running
            }
        }
    };
    let progress = progress_of(body, spec.progress_paths);
    let assets = first_str(body, spec.video_result_paths)
        .map(|u| {
            vec![MediaAsset {
                kind: AssetKind::Video,
                origin: AssetOrigin::RemoteUrl(u.to_string()),
                expires_at: None,
            }]
        })
        .unwrap_or_default();
    let error = lookup_str(body, "error.message")
        .or_else(|| lookup_str(body, "error"))
        .or_else(|| lookup_str(body, "failure_reason"))
        .map(str::to_string);
    TaskPoll {
        status,
        progress,
        assets,
        error,
        transport_error: false,
    }
}

/// 0-1 与 0-1 两套进度域混存的事实：`progress: 0.8` 与 `progress: 80` 都出现过
/// （设计稿 §1.1 记 OpenAI 是 0-100，其余各家不定）。
/// 判据用「值是否严格小于 1」而不是阈值猜测：`1.0` 在两套域里都指「到顶」，
/// 取 100 比取 1 安全；`7` 一律按 7%（0-1 域里没有 7 这个值）。
fn progress_of(body: &Value, paths: &[&'static str]) -> Option<u8> {
    let raw = paths.iter().find_map(|p| lookup(body, p))?;
    let f = match raw {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    let pct = if f > 0.0 && f < 1.0 { f * 100.0 } else { f };
    Some(pct.clamp(0.0, 100.0).round() as u8)
}

/// 供测试与上层复用：把任意响应按 capability 分到正确的读法上。
pub fn read_outcome(
    spec: &AdapterSpec,
    capability: MediaCapability,
    body: &Value,
) -> Result<MediaOutcome, MediaError> {
    if capability.is_video() {
        Err(MediaError::new(
            MediaErrorKind::InvalidRequest,
            "视频是异步任务，不能按同步结果解读".to_string(),
        ))
    } else {
        read_image_outcome(spec, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::spec::{AGNES, OPENAI_COMPAT};
    use serde_json::json;

    /// V3 一手夹具：url 有值、b64_json 空串。**这条测试就是 A13**。
    #[test]
    fn agnes_url_response_yields_one_remote_image_not_an_empty_inline() {
        let body = json!({
            "data": [{ "url": "https://p-outputs.example/a.png", "b64_json": "", "revised_prompt": "" }],
            "created": 1790256207u64,
            "task_id": "task_M48gII2OuhcD3TJsFQec02t9O1J5XPIX"
        });
        let out = read_image_outcome(&AGNES, &body).unwrap();
        assert_eq!(out.assets.len(), 1);
        assert!(
            matches!(&out.assets[0].origin, AssetOrigin::RemoteUrl(u) if u.ends_with("a.png")),
            "必须回落到 url 而不是取到空 b64: {:?}",
            out.assets[0]
        );
        // 非标准顶层 task_id 被保留（V3）
        assert_eq!(
            out.vendor_task_id.as_deref(),
            Some("task_M48gII2OuhcD3TJsFQec02t9O1J5XPIX")
        );
        // revised_prompt 是空串 → 归 None，不能显示成空行
        assert_eq!(out.revised_prompt, None);
    }

    /// V4 一手夹具：给了 response_format 后 url 字段**整个不存在**。
    #[test]
    fn inline_response_is_decoded_without_a_second_fetch() {
        let body = json!({ "data": [{ "b64_json": "iVBORw0KGgo=", "url": null }] });
        let out = read_image_outcome(&AGNES, &body).unwrap();
        assert_eq!(out.assets.len(), 1);
        match &out.assets[0].origin {
            AssetOrigin::Inline(b) => {
                // 8 字节 PNG 头，够用来验证解码没错
                assert_eq!(b, &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
            }
            other => panic!("应为内联字节，实为 {other:?}"),
        }
    }

    #[test]
    fn data_url_prefixed_base64_still_decodes() {
        let body = json!({ "data": [{ "b64_json": "data:image/png;base64,iVBORw0KGgo=" }] });
        let out = read_image_outcome(&AGNES, &body).unwrap();
        assert!(matches!(&out.assets[0].origin, AssetOrigin::Inline(b) if b.len() == 8));
    }

    #[test]
    fn multi_image_response_yields_every_asset() {
        let body = json!({ "data": [
            { "url": "https://x/0.png" }, { "url": "https://x/1.png" }, { "url": "https://x/2.png" }
        ]});
        let out = read_image_outcome(&AGNES, &body).unwrap();
        assert_eq!(out.assets.len(), 3, "n>1 时不能只取第一张");
    }

    #[test]
    fn success_with_no_addressable_asset_is_an_error_not_an_empty_ok() {
        // 虚报成功的后果是落盘 0 字节文件 + 回合里汇报「已生成」
        for body in [
            json!({ "data": [] }),
            json!({ "ok": true }),
            json!({ "data": [{"url": ""}] }),
        ] {
            let e = read_image_outcome(&AGNES, &body).unwrap_err();
            assert_eq!(e.kind, MediaErrorKind::EmptyResult, "{body}");
        }
    }

    #[test]
    fn garbage_base64_falls_through_to_url_or_errors() {
        let body =
            json!({ "data": [{ "b64_json": "!!!not base64!!!", "url": "https://x/a.png" }] });
        let out = read_image_outcome(&AGNES, &body).unwrap();
        assert!(
            matches!(&out.assets[0].origin, AssetOrigin::RemoteUrl(_)),
            "解码失败要回落"
        );
    }

    #[test]
    fn task_id_accepts_the_id_field_locations_we_know() {
        assert_eq!(
            read_task_id(&OPENAI_COMPAT, &json!({"id":"vid_1"})).unwrap(),
            "vid_1"
        );
        assert_eq!(
            read_task_id(&AGNES, &json!({"video_id":"v9"})).unwrap(),
            "v9"
        );
        assert_eq!(
            read_task_id(&AGNES, &json!({"data":{"task_id":"t1"}})).unwrap(),
            "t1"
        );
        let e = read_task_id(&OPENAI_COMPAT, &json!({ "status": "queued" })).unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::EmptyResult);
        assert!(e.message.contains("任务 id"), "要能说清为什么不能继续: {e}");
    }

    #[test]
    fn poll_maps_each_phase_and_tolerates_unknown_words() {
        let s = &OPENAI_COMPAT;
        assert_eq!(
            read_poll(s, &json!({"status":"queued"})).status,
            TaskPhase::Queued
        );
        assert_eq!(
            read_poll(s, &json!({"status":"in_progress"})).status,
            TaskPhase::Running
        );
        assert_eq!(
            read_poll(s, &json!({"status":"completed"})).status,
            TaskPhase::Completed
        );
        assert_eq!(
            read_poll(s, &json!({"status":"failed"})).status,
            TaskPhase::Failed
        );
        assert_eq!(
            read_poll(s, &json!({"status":"expired"})).status,
            TaskPhase::Expired
        );
        // 未知中间态：继续轮询，**不得**判失败
        assert_eq!(
            read_poll(s, &json!({"status":"warming_up"})).status,
            TaskPhase::Running
        );
        assert_eq!(read_poll(s, &json!({})).status, TaskPhase::Running);
    }

    #[test]
    fn poll_with_url_but_no_status_field_counts_as_done() {
        let p = read_poll(&AGNES, &json!({"metadata": {"url": "https://x/out.mp4"}}));
        assert_eq!(p.status, TaskPhase::Completed);
        assert_eq!(p.assets.len(), 1);
        assert_eq!(p.assets[0].kind, AssetKind::Video);
    }

    #[test]
    fn poll_carries_failure_reason_when_the_task_died() {
        let p = read_poll(
            &OPENAI_COMPAT,
            &json!({"status":"failed","error":{"message":"safety blocked"}}),
        );
        assert_eq!(p.status, TaskPhase::Failed);
        assert_eq!(p.error.as_deref(), Some("safety blocked"));
    }

    #[test]
    fn progress_handles_both_zero_to_one_and_zero_to_hundred() {
        assert_eq!(
            read_poll(
                &OPENAI_COMPAT,
                &json!({"status":"in_progress","progress":42})
            )
            .progress,
            Some(42)
        );
        assert_eq!(
            read_poll(
                &OPENAI_COMPAT,
                &json!({"status":"in_progress","progress":"42"})
            )
            .progress,
            Some(42)
        );
        assert_eq!(
            read_poll(
                &OPENAI_COMPAT,
                &json!({"status":"in_progress","progress":0.8})
            )
            .progress,
            Some(80)
        );
        assert_eq!(
            read_poll(&OPENAI_COMPAT, &json!({"status":"queued","progress":0})).progress,
            Some(0)
        );
        // 越界值不得溢出成怪数
        assert_eq!(
            read_poll(&OPENAI_COMPAT, &json!({"progress":400})).progress,
            Some(100)
        );
        assert_eq!(
            read_poll(&OPENAI_COMPAT, &json!({"status":"queued"})).progress,
            None
        );
    }

    #[test]
    fn video_capability_is_not_read_as_a_sync_outcome() {
        let e = read_outcome(&AGNES, MediaCapability::TextToVideo, &json!({"id":"x"})).unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::InvalidRequest);
    }
}
