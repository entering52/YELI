//! 供应商形态表（纯数据）—— 从 `spec.rs` 拆出，行为与类型都留在 `spec.rs`。
//! 这里只有 `const`：改这张表不需要动任何逻辑，读逻辑也不用在数据堆里翻。
//! 设计稿 §1.1 的一手结论逐条保留在字段注释里；标了 unverified 的字段是**没拿到真实成功响应**的部分。

use super::*;
// ───────────────────────────── OpenAI 兼容层（默认） ─────────────────────────────

/// OpenAI 图像/视频形态，同时也是 Google Gemini OpenAI 兼容层与绝大多数
/// LiteLLM 类网关的形态（设计稿 §1.1 一手结论）。
pub const OPENAI_COMPAT: AdapterSpec = AdapterSpec {
    id: "openai_compat",
    label: "OpenAI 兼容",
    capabilities: &[
        MediaCapability::TextToImage,
        MediaCapability::ImageEdit,
        MediaCapability::ImageCompose,
        MediaCapability::TextToVideo,
        MediaCapability::ImageToVideo,
        MediaCapability::FirstLastFrame,
    ],
    image: ImageEndpoint {
        path: "images/generations",
        asset_paths: &["data", "output", "images", "assets"],
        url_keys: &["url", "video", "src"],
        inline_keys: &["b64_json", "b64"],
        revised_prompt_keys: &["revised_prompt"],
        input_field: "image",
        supports_response_format: true,
        // gpt-image-1 是封闭菜单：菜单外组合必须**发起前**拒（A6′），
        // 而不是等对面 400 再翻译错误体。
        size: SizeStyle::PixelMenu(&[
            SizeEntry {
                aspect: AspectRatio::R1x1,
                tier: ResolutionTier::OneK,
                w: 1024,
                h: 1024,
            },
            SizeEntry {
                aspect: AspectRatio::R3x2,
                tier: ResolutionTier::OneK,
                w: 1536,
                h: 1024,
            },
            SizeEntry {
                aspect: AspectRatio::R2x3,
                tier: ResolutionTier::OneK,
                w: 1024,
                h: 1536,
            },
        ]),
        count_field: Some("n"),
    },
    video: Some(VideoEndpoint {
        create_path: "videos",
        poll_template: "{base}/videos/{id}",
        content_template: Some("{base}/videos/{id}/content"),
        first_frame_field: None,
        last_frame_field: None,
        // 设计稿 §1.1：input_reference 可为 {image_url}，且官方明确接受 base64 data URL
        input_reference_field: Some("input_reference"),
        size: SizeStyle::PixelMenu(&[SizeEntry {
            aspect: AspectRatio::R16x9,
            tier: ResolutionTier::P720,
            w: 720,
            h: 1280,
        }]),
        duration_field: Some("seconds"),
    }),
    // OpenAI seconds 是 '4'|'8'|'12'（设计稿 §1.1）
    seconds_domain: &[4, 8, 12],
    task_id_paths: &["id", "data.id"],
    status_paths: &["status"],
    progress_paths: &["progress"],
    video_result_paths: &["data[0].url", "output.url"],
    status_vocabulary: &[
        ("queued", StatusMeaning::Queued),
        ("pending", StatusMeaning::Queued),
        ("in_progress", StatusMeaning::Running),
        ("processing", StatusMeaning::Running),
        ("completed", StatusMeaning::Completed),
        ("succeeded", StatusMeaning::Completed),
        ("failed", StatusMeaning::Failed),
        ("expired", StatusMeaning::Expired),
        ("cancelled", StatusMeaning::Cancelled),
    ],
};

// ───────────────────────────────── Agnes AI ─────────────────────────────────
// 一手证据来自 2026-09-24 真机探针（docs/媒体生成真机二轮实测与验收修订_20260924.md §1）。
// 视频侧因队列持续满载**未取得成功响应体**，故 video 字段沿用 2026-09-21 设计稿的
// 二手结论，逐条标注 unverified。

pub const AGNES: AdapterSpec = AdapterSpec {
    id: "agnes",
    label: "Agnes AI",
    capabilities: &[
        MediaCapability::TextToImage,
        MediaCapability::ImageEdit,
        MediaCapability::ImageCompose,
        MediaCapability::TextToVideo,
        MediaCapability::ImageToVideo,
    ],
    image: ImageEndpoint {
        path: "images/generations",
        asset_paths: &["data"],
        // V3: 返回 url 时 b64_json 是 **空串**——两把 key 都在，靠 paths.rs 的
        // 「空值即未命中」回落。顺序无所谓，但两者都必须在。
        url_keys: &["url"],
        inline_keys: &["b64_json"],
        revised_prompt_keys: &["revised_prompt"],
        // V6/V8: 单值与数组都用 `image`；`images` → 400
        input_field: "image",
        // V4: 顶层标准 response_format 即可拿到 base64，无需非标封装
        supports_response_format: true,
        // V2/V5: 1024x1024 原样采纳；1024x768 被标准化成 1152x864 →
        // 说明它收任意 WxH，故用可计算形态
        size: SizeStyle::PixelComputed(&[
            TierEdge {
                tier: ResolutionTier::OneK,
                long_edge: 1024,
            },
            TierEdge {
                tier: ResolutionTier::TwoK,
                long_edge: 2048,
            },
            TierEdge {
                tier: ResolutionTier::FourK,
                long_edge: 3840,
            },
            TierEdge {
                tier: ResolutionTier::P720,
                long_edge: 1280,
            },
            TierEdge {
                tier: ResolutionTier::P1080,
                long_edge: 1920,
            },
        ]),
        count_field: Some("n"),
    },
    video: Some(VideoEndpoint {
        create_path: "videos",
        // V11: `/agnesapi` 在**域根**（{root} 不可换成 {base}）。
        // 注：V12 证明 `{base}/videos/{id}` 也存在，但两者谁给成功体未验证。
        poll_template: "{root}/agnesapi?video_id={id}&model_name={model}",
        // unverified: 成功体里资产字段是设计稿的二手猜测
        content_template: None,
        first_frame_field: Some("first_frame"),
        last_frame_field: None,
        input_reference_field: None,
        // unverified: 设计稿 §1.1 称档位形态 720P/1080P/1K/2K
        size: SizeStyle::TierMenu(&[
            TierToken {
                tier: ResolutionTier::P720,
                token: "720P",
            },
            TierToken {
                tier: ResolutionTier::P1080,
                token: "1080P",
            },
            TierToken {
                tier: ResolutionTier::OneK,
                token: "1K",
            },
            TierToken {
                tier: ResolutionTier::TwoK,
                token: "2K",
            },
        ]),
        duration_field: Some("seconds"),
    }),
    // unverified: 设计稿称 4..12
    seconds_domain: &[4, 5, 6, 7, 8, 9, 10, 11, 12],
    // V3: 图像响应带**非标准顶层 task_id**（仅溯源用）；视频建任务的 id 字段未验证
    task_id_paths: &[
        "id",
        "data.id",
        "data.task_id",
        "video_id",
        "data.video_id",
        "task_id",
    ],
    status_paths: &["status", "data.status", "state"],
    progress_paths: &["progress", "data.progress"],
    video_result_paths: &[
        "metadata.url",
        "data.url",
        "output.url",
        "assets.video",
        "data[0].url",
    ],
    status_vocabulary: &[
        ("queued", StatusMeaning::Queued),
        ("in_progress", StatusMeaning::Running),
        ("completed", StatusMeaning::Completed),
        ("failed", StatusMeaning::Failed),
        ("expired", StatusMeaning::Expired),
        ("cancelled", StatusMeaning::Cancelled),
    ],
};

pub const ALL_SPECS: &[AdapterSpec] = &[OPENAI_COMPAT, AGNES];
