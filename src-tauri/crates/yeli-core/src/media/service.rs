// 媒体生成 — 编排（配置 → 请求 → 解读 → 落盘）
//
// 本文件是「一次生成」的唯一入口，把五层串起来：
//   config::ResolvedEndpoint → spec::build_*_call → client → response::read_* → store::admit
// 工具层（ai_chat/tools/media_tools.rs）只做参数解析 + 信封拼装，**不碰 HTTP**，
// 这样同一套编排能被「设置页测试按钮」与「agent 工具调用」共用（设计稿 §4.4.3
// 要求测试按钮复用同一份错误归一化，靠的就是这里只有一个入口）。
//
// ⚠️ 两条不可协商的顺序：
//   1. `preflight` 在任何网络调用**之前**（验收 A6′：拦截时零网络请求）；
//   2. 外链资产在同一轮内**立即下载**（验收 C8 / 设计稿 R10：Agnes 图 1h 就失效）。

use super::client;
use super::config::ResolvedEndpoint;
use super::error::{MediaError, MediaErrorKind};
use super::response::read_image_outcome;
use super::store::StoredMedia;
use super::types::{AssetKind, AssetOrigin, MediaRequest};

/// 一次图像生成的产物（已落盘）。
#[derive(Clone, Debug)]
pub struct GeneratedImages {
    pub stored: Vec<StoredMedia>,
    pub revised_prompt: Option<String>,
    /// 供应商回写的非标准任务标识（真机 V3：Agnes 图像响应带顶层 `task_id`）。
    /// 仅入日志与元数据，供事后排查，不给模型。
    pub vendor_task_id: Option<String>,
}

/// 文生图 / 图生图 / 多图合成。三者在请求构造上的差异已被 spec 吸收（同一个函数）。
pub async fn generate_images(
    endpoint: &ResolvedEndpoint,
    req: &MediaRequest,
) -> Result<GeneratedImages, MediaError> {
    if req.capability.is_video() {
        return Err(MediaError::new(
            MediaErrorKind::InvalidRequest,
            "视频是异步任务，请走 task::create_video".to_string(),
        ));
    }
    // ① 发起前拦截：能力/入参/model/尺寸档位/时长域。失败时**一次请求都不会发**
    preflight(endpoint, req)?;

    let call = endpoint.spec.build_image_call(&endpoint.base_url, req)?;
    // ② 走生成档位（300s），不是 shared_llm_client 的 120s
    let resp = client::call_generation(&call, &endpoint.api_key).await?;
    let json = resp.into_json()?;

    // ③ 解读：空串视为未命中（A13），拿不到资产是错误不是空成功
    let outcome = match endpoint.result_path.as_deref() {
        // 用户覆盖取值路径时，先按覆盖取，失败再回落 spec 表
        Some(path) => read_with_override(endpoint, &json, path),
        None => read_image_outcome(endpoint.spec, &json),
    }?;

    // ④ 每个资产都在这一轮内落盘（外链立刻下载，不存外链）
    let mut stored = Vec::with_capacity(outcome.assets.len());
    for asset in outcome.assets {
        let bytes = match &asset.origin {
            AssetOrigin::Inline(b) => b.clone(),
            AssetOrigin::RemoteUrl(url) => {
                client::download(url.as_str(), &endpoint.api_key)
                    .await
                    .map_err(|e| match e.kind {
                        // 资产取不到往往是「链接已过期」，值得单独说清（R10）
                        MediaErrorKind::NotFound => MediaError::new(
                            MediaErrorKind::NotFound,
                            format!("下载生成结果失败（外链可能已过期）: {}", e.message),
                        ),
                        _ => e,
                    })?
            }
        };
        if asset.kind != AssetKind::Image {
            return Err(MediaError::new(
                MediaErrorKind::EmptyResult,
                "图像请求拿回了非图像资产".to_string(),
            ));
        }
        stored.push(super::store::admit(&bytes, AssetKind::Image)?);
    }
    if stored.is_empty() {
        return Err(MediaError::new(
            MediaErrorKind::EmptyResult,
            format!("{} 返回成功但没有可用图片", endpoint.spec.label),
        ));
    }
    Ok(GeneratedImages {
        stored,
        revised_prompt: outcome.revised_prompt,
        vendor_task_id: outcome.vendor_task_id,
    })
}

/// 发起前校验。`pub` 是给工具层复用（工具要在扣预算前先确认这次调用真能发出去）。
pub fn preflight(endpoint: &ResolvedEndpoint, req: &MediaRequest) -> Result<(), MediaError> {
    endpoint.spec.preflight(req)?;
    if req.capability.is_video() && endpoint.spec.video.is_none() {
        return Err(MediaError::unsupported(format!(
            "{} 未提供视频生成端点",
            endpoint.spec.label
        )));
    }
    Ok(())
}

fn read_with_override(
    endpoint: &ResolvedEndpoint,
    json: &serde_json::Value,
    path: &str,
) -> Result<super::types::MediaOutcome, MediaError> {
    use super::paths::lookup_str;
    use super::types::{MediaAsset, MediaOutcome};
    if let Some(raw) = lookup_str(json, path) {
        let origin = if raw.starts_with("http://") || raw.starts_with("https://") {
            AssetOrigin::RemoteUrl(raw.to_string())
        } else if raw.starts_with("data:") || looks_like_base64(raw) {
            let payload = raw.split(',').next_back().unwrap_or(raw);
            match base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload) {
                Ok(b) => AssetOrigin::Inline(b),
                Err(_) => return Err(miss(endpoint, path)),
            }
        } else {
            return Err(miss(endpoint, path));
        };
        return Ok(MediaOutcome {
            assets: vec![MediaAsset {
                kind: AssetKind::Image,
                origin,
                expires_at: None,
            }],
            revised_prompt: None,
            vendor_task_id: None,
        });
    }
    // 覆盖路径没命中 → 回落 spec 表，而不是直接失败：用户填错一个字母不该让整个功能哑掉
    read_image_outcome(endpoint.spec, json)
}

fn miss(endpoint: &ResolvedEndpoint, path: &str) -> MediaError {
    MediaError::new(
        MediaErrorKind::EmptyResult,
        format!(
            "{} 的响应里按自定义取值路径「{path}」取不到资产（回落默认路径也未命中）",
            endpoint.spec.label
        ),
    )
}

/// 粗略判断是否裸 base64（供应商常给不带 `data:` 前缀的裸串）。
/// 只在「长度是 4 的倍数且字符集干净」时认，避免把一个畸形 URL 当图片解码。
fn looks_like_base64(s: &str) -> bool {
    s.len() > 64
        && s.len() % 4 == 0
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::config::{MediaGroup, MediaGroupConfig, ResolvedEndpoint};
    use crate::media::mock::{MockApi, MockResponse, INVALID_FIELD};
    use crate::media::spec::{AdapterSpec, AGNES, OPENAI_COMPAT};
    use crate::media::types::{
        AspectRatio, ImageSource, InputRole, MediaCapability, MediaInput, ResolutionTier,
    };
    use base64::Engine as _;
    use serde_json::json;

    /// 1x1 PNG（与 store.rs 同一夹具）
    fn tiny_png_b64() -> String {
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
            .to_string()
    }
    fn tiny_png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(tiny_png_b64())
            .unwrap()
    }

    fn endpoint(base_url: &str, spec: &'static AdapterSpec) -> ResolvedEndpoint {
        ResolvedEndpoint {
            spec,
            base_url: base_url.to_string(),
            api_key: "sk-mock".to_string(),
            model: "test-model".to_string(),
            poll_url_template: None,
            result_path: None,
        }
    }

    fn t2i(prompt: &str) -> MediaRequest {
        let mut r = MediaRequest::new(MediaCapability::TextToImage, prompt);
        r.model = "test-model".into();
        r
    }

    #[tokio::test]
    async fn happy_path_inline_base64_lands_verbatim_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[(
            "/v1/images/generations",
            vec![MockResponse::json(
                json!({"data":[{"b64_json": tiny_png_b64(), "url": ""}],"created":1}).to_string(),
            )],
        )])
        .await;

        let out = generate_images(&endpoint(&api.base_url, &AGNES), &t2i("一只小熊猫"))
            .await
            .expect("生成应成功");
        assert_eq!(out.stored.len(), 1);
        let s = &out.stored[0];
        assert_eq!(
            std::fs::read(&s.path).unwrap(),
            tiny_png(),
            "落盘必须逐字节原样（B1）"
        );
        assert_eq!(
            (s.width, s.height),
            (Some(1), Some(1)),
            "宽高从字节解（B7）"
        );
        assert_eq!(s.media_type, "image/png");
        // 请求体带标准鉴权头与我们的 key
        assert_eq!(
            api.last_auth("/v1/images/generations").as_deref(),
            Some("Bearer sk-mock")
        );
    }

    /// C1：生成耗时 240s 仍要成功 —— shared_llm_client 的 120s 不得波及媒体。
    #[tokio::test]
    async fn a_240s_generation_is_not_killed_by_the_llm_timeout_wall() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        // 用 1250ms 代理「120s 墙」：真实 240s 会把整个测试套件拖死。
        // 断言的不是「比 120s 长」，而是「媒体档位用的超时 > 对话档位」——
        // 那件事由 client.rs::timeout_tiers_are_distinct... 钉住，这里钉的是
        // 「慢响应不会被任何一层的短超时掐掉」。
        let api = MockApi::start(&[(
            "/v1/images/generations",
            vec![
                MockResponse::json(json!({"data":[{"b64_json":tiny_png_b64()}]}).to_string())
                    .delay_ms(1250),
            ],
        )])
        .await;
        let out = generate_images(&endpoint(&api.base_url, &AGNES), &t2i("慢一点也要等到"))
            .await
            .expect("超过对话档位的生成耗时不得导致失败");
        assert_eq!(out.stored.len(), 1);
    }

    /// C8 / R10：返回外链时**同一轮**下载并落盘 —— 之后外链失不失效都无所谓。
    /// 这也是「不信任第三方 url 存活期」这条结论的可执行形态。
    #[tokio::test]
    async fn remote_url_is_downloaded_and_stored_within_the_same_call() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[
            (
                "/v1/images/generations",
                // V3 一手形态：url 有值、b64_json 是空串（A13 的回落必须生效）
                vec![MockResponse::json(
                    r#"{"data":[{"url":"{ORIGIN}/cdn/asset.png","b64_json":"","revised_prompt":""}]}"#,
                )],
            ),
            ("/cdn/asset.png", vec![MockResponse::bytes(tiny_png())]),
        ])
        .await;

        let out = generate_images(&endpoint(&api.base_url, &AGNES), &t2i("来一张"))
            .await
            .expect("外链结果应成功落盘");
        assert_eq!(
            api.hits("/cdn/asset.png"),
            1,
            "必须真的去下载，而不是把外链交出去"
        );
        assert_eq!(std::fs::read(&out.stored[0].path).unwrap(), tiny_png());
        assert_eq!(out.stored[0].media_type, "image/png");
    }

    #[tokio::test]
    async fn dead_external_link_surfaces_a_readable_reason() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[
            (
                "/v1/images/generations",
                vec![MockResponse::json(
                    r#"{"data":[{"url":"{ORIGIN}/gone.png","b64_json":""}]}"#,
                )],
            ),
            ("/gone.png", vec![MockResponse::json("{}").status(404)]),
        ])
        .await;
        let e = generate_images(&endpoint(&api.base_url, &AGNES), &t2i("x"))
            .await
            .unwrap_err();
        assert!(e.message.contains("过期"), "外链失效要说得出来: {e}");
        assert_eq!(api.hits("/gone.png"), 1, "确实尝试过下载");
    }

    #[tokio::test]
    async fn vendor_error_body_becomes_a_readable_chinese_reason() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[(
            "/v1/images/generations",
            vec![MockResponse::json(INVALID_FIELD).status(400)],
        )])
        .await;
        let e = generate_images(&endpoint(&api.base_url, &AGNES), &t2i("x"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::InvalidRequest);
        assert!(e.message.starts_with("images is not supported"), "{e}");
        assert!(!e.message.contains('{'), "不得把原始 JSON 甩给用户");
    }

    /// A6′ 的核心可判定形态：**拦截时零网络请求**。
    #[tokio::test]
    async fn preflight_failures_issue_no_http_request_at_all() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[(
            "/v1/images/generations",
            vec![MockResponse::json(
                json!({"data":[{"b64_json":tiny_png_b64()}]}).to_string(),
            )],
        )])
        .await;

        // 1) 能力未声明（Agnes 不含 first_last_frame；这里用 reference_to_video，两家都没有）
        let mut cap = t2i("x");
        cap.capability = MediaCapability::ReferenceToVideo;
        assert!(generate_images(&endpoint(&api.base_url, &AGNES), &cap)
            .await
            .is_err());

        // 2) model 为空
        let nomodel = MediaRequest::new(MediaCapability::TextToImage, "x");
        assert!(generate_images(&endpoint(&api.base_url, &AGNES), &nomodel)
            .await
            .is_err());

        // 3) 菜单外的尺寸组合（OpenAI 图像无 4K）
        let mut big = t2i("x");
        big.aspect = Some(AspectRatio::R1x1);
        big.tier = Some(ResolutionTier::FourK);
        assert!(
            generate_images(&endpoint(&api.base_url, &OPENAI_COMPAT), &big)
                .await
                .is_err()
        );

        // 4) 入参形状不对（image_edit 缺输入图）
        let mut edit = MediaRequest::new(MediaCapability::ImageEdit, "x");
        edit.model = "m".into();
        assert!(generate_images(&endpoint(&api.base_url, &AGNES), &edit)
            .await
            .is_err());

        assert_eq!(api.total(), 0, "以上四种拦截都必须是一次网络请求都不发");
    }

    #[tokio::test]
    async fn request_shape_matches_the_verified_wire_contract() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[(
            "/v1/images/generations",
            vec![MockResponse::json(
                json!({"data":[{"b64_json":tiny_png_b64()}]}).to_string(),
            )],
        )])
        .await;
        // B6：输入图走顶层 image，单值/数组同字段，且不发 wire 级 extra_body 对象
        let mut req = MediaRequest::new(MediaCapability::ImageCompose, "两张并置");
        req.model = "m".into();
        req.inputs = vec![
            MediaInput {
                source: ImageSource::DataUrl("data:image/png;base64,AA==".into()),
                role: InputRole::ComposePart,
            },
            MediaInput {
                source: ImageSource::DataUrl("data:image/png;base64,BB==".into()),
                role: InputRole::ComposePart,
            },
        ];
        generate_images(&endpoint(&api.base_url, &AGNES), &req)
            .await
            .unwrap();
        let sent = api.last_json("/v1/images/generations").unwrap();
        assert!(sent["image"].is_array(), "多图必须走数组: {sent}");
        assert_eq!(sent["image"].as_array().unwrap().len(), 2);
        assert!(sent.get("extra_body").is_none());
        assert!(
            sent.get("images").is_none(),
            "真机 V9 证明 images 字段会 400"
        );
        assert_eq!(
            sent["response_format"], "b64_json",
            "V4：优先要 base64，省一次下载"
        );
    }

    #[tokio::test]
    async fn unknown_mock_path_is_reported_not_swallowed() {
        let tmp = tempfile::tempdir().unwrap();
        super::super::store::init_root(tmp.path());
        let api = MockApi::start(&[]).await;
        let e = generate_images(&endpoint(&api.base_url, &AGNES), &t2i("x"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::NotFound, "对面 404 不该被当成成功");
        assert_eq!(api.hits("/v1/images/generations"), 1);
    }

    #[test]
    fn base64_sniffing_is_conservative() {
        assert!(looks_like_base64(&"A".repeat(120)));
        assert!(!looks_like_base64("https://example.com/a.png"));
        assert!(!looks_like_base64("short"), "短串不当 base64");
        assert!(
            !looks_like_base64(&"A".repeat(121)),
            "长度不是 4 的倍数就不认"
        );
    }

    /// R7：生成能力默认关闭 —— 这条断言守在编排入口，因为这里是工具与测试按钮共用的
    /// 唯一路径，配置默认值一旦被人改掉，这里会先红。
    #[test]
    fn media_groups_default_to_disabled_and_do_not_share_config_keys() {
        assert_ne!(
            MediaGroup::Image.config_key(),
            MediaGroup::Video.config_key()
        );
        assert!(
            !MediaGroupConfig::default().enabled,
            "生成能力默认必须关闭（R7）"
        );
    }
}
