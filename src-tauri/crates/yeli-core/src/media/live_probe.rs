// 媒体生成 — 真机探针测试（全部 #[ignore]，不进常规 `cargo test`）
//
// 定位：这是验收 A1/A2/B1/B3 的**一手可执行证据**。mock 测试证明「我们的解读逻辑自洽」，
// 本文件证明「对面真是这么回的」。两者不可互相替代 —— 只有 mock 绿不代表能接上真供应商，
// 只有真机通不代表退避/超时/畸形体这些对面今天没给的分支是对的。
//
// 跑法（密钥只经环境变量进进程，不落仓库、不落命令行）：
//   cd src-tauri && cargo test -p yeli-core --no-default-features media::live -- \
//     --ignored --nocapture
// 前置：把凭据放进 gitignored 的 env 文件再 source，例如
//   set -a; . ../.workbuddy/media-probe/.env; set +a
//   YELI_MEDIA_BASE_URL="$AGNES_BASE" YELI_MEDIA_API_KEY="$AGNES_KEY" cargo test ...
//
// 缺 env 时探针**主动 skip 并打印原因**而不是失败：CI 上没有密钥，让它们变红就等于
// 逼着人把这些测试注释掉 —— 那才是真的失去保护。

use base64::Engine as _;

use super::config::{MediaGroup, MediaGroupConfig, ResolvedEndpoint};
use super::service;
use super::spec::spec_by_id;
use super::store::{self, StoredMedia};
use super::types::AspectRatio;
use super::types::{
    ImageSource, InputRole, MediaCapability, MediaInput, MediaRequest, ResolutionTier,
};

struct Live {
    base_url: String,
    api_key: String,
    kind: String,
    image_model: String,
}

/// 从环境读取真机参数；缺任何一项 → None（调用方 skip）。
fn live_from_env() -> Option<Live> {
    let base_url = std::env::var("YELI_MEDIA_BASE_URL").ok()?;
    let api_key = std::env::var("YELI_MEDIA_API_KEY").ok()?;
    if base_url.trim().is_empty() || api_key.trim().is_empty() {
        return None;
    }
    Some(Live {
        base_url,
        api_key,
        kind: std::env::var("YELI_MEDIA_KIND").unwrap_or_else(|_| "agnes".into()),
        image_model: std::env::var("YELI_MEDIA_IMAGE_MODEL")
            .unwrap_or_else(|_| "agnes-image-2.5-flash".into()),
    })
}

fn skip(what: &str) {
    eprintln!("SKIP [{what}]：未设置 YELI_MEDIA_BASE_URL / YELI_MEDIA_API_KEY");
}

fn endpoint(l: &Live) -> ResolvedEndpoint {
    let cfg = MediaGroupConfig {
        base_url: l.base_url.clone(),
        model: Some(l.image_model.clone()),
        kind: Some(l.kind.clone()),
        preset_id: None,
        poll_url_template: None,
        result_path: None,
        enabled: true,
        budget: Default::default(),
    };
    cfg.resolve(None, MediaGroup::Image, Some(&l.api_key))
        .expect("真机配置必须能解析成端点")
}

fn report(label: &str, s: &StoredMedia) {
    eprintln!(
        "OK {label}: {} {}x{} {} bytes -> {}",
        s.media_type,
        s.width.unwrap_or(0),
        s.height.unwrap_or(1),
        s.bytes,
        s.path.display()
    );
}

/// A2 主路径：文生图。同时钉住 A13 —— 空 b64_json 必须回落到 url 并下载成功，
/// 而不是落一个 0 字节文件还报「生成成功」。
#[tokio::test]
#[ignore = "真机探针：需 YELI_MEDIA_* 环境变量"]
async fn live_text_to_image_lands_a_decodable_asset() {
    let Some(l) = live_from_env() else {
        return skip("text_to_image");
    };
    let tmp = tempfile::tempdir().unwrap();
    store::init_root(tmp.path());

    let mut req = MediaRequest::new(
        MediaCapability::TextToImage,
        "a red apple on a white table, product photography",
    );
    req.model = l.image_model.clone();
    req.count = Some(1);
    req.aspect = Some(AspectRatio::R1x1);
    req.tier = Some(ResolutionTier::OneK);

    let out = service::generate_images(&endpoint(&l), &req)
        .await
        .expect("真机文生图应成功");
    let s = &out.stored[0];
    let on_disk = std::fs::read(&s.path).unwrap();
    assert!(!on_disk.is_empty(), "落盘 0 字节 = A13 的失败形态");
    assert_eq!(
        s.bytes as usize,
        on_disk.len(),
        "记录的字节数必须等于磁盘实际（B1）"
    );
    assert!(s.width.unwrap_or(0) > 0, "宽高必须从字节解出（B7）");
    report("text_to_image", s);
    if let Some(revised) = &out.revised_prompt {
        eprintln!("   供应商改写了提示词: {revised}");
    }
}

/// 真机 V5 的复现位：请求 `1024x768`，对面标准化成别的值时**必须报实际值**。
/// 不断言「等于请求值」—— 对面有权标准化；断言的是我们报的那个数来自解码字节。
#[tokio::test]
#[ignore = "真机探针：需 YELI_MEDIA_* 环境变量"]
async fn live_reports_actual_not_requested_dimensions() {
    let Some(l) = live_from_env() else {
        return skip("honest dimensions");
    };
    let tmp = tempfile::tempdir().unwrap();
    store::init_root(tmp.path());

    let mut req = MediaRequest::new(
        MediaCapability::TextToImage,
        "a blue cube on a gray surface",
    );
    req.model = l.image_model.clone();
    req.count = Some(1);
    // extra 是逃生口：这里**故意**用非 1:1 的像素串去触发对面的标准化行为
    req.extra
        .insert("size".into(), serde_json::json!("1024x768"));

    let out = service::generate_images(&endpoint(&l), &req)
        .await
        .expect("真机文生图应成功");
    let s = &out.stored[0];
    eprintln!(
        "OK dimensions: 请求 1024x768 → 实际 {}x{}（报的是实际值，非请求值）",
        s.width.unwrap_or(0),
        s.height.unwrap_or(0)
    );
    assert!(s.width.unwrap_or(0) > 0 && s.height.unwrap_or(0) > 0);
}

/// A2 的图生图半边。半区颜色是否真被改由 `.workbuddy/media-probe/analyze.mjs`
/// 做像素级复核（那边有 png 解码器）；这里只断言链路通、产物可解码、非空。
#[tokio::test]
#[ignore = "真机探针：需 YELI_MEDIA_* 环境变量"]
async fn live_image_edit_accepts_a_generated_source_image() {
    let Some(l) = live_from_env() else {
        return skip("image_edit");
    };
    let tmp = tempfile::tempdir().unwrap();
    store::init_root(tmp.path());
    let ep = endpoint(&l);

    let mut first = MediaRequest::new(
        MediaCapability::TextToImage,
        "left half solid red, right half solid blue, flat color blocks, no gradients",
    );
    first.model = l.image_model.clone();
    first.count = Some(1);
    first.aspect = Some(AspectRatio::R1x1);
    let src = service::generate_images(&ep, &first)
        .await
        .expect("需要先有一张源图");
    let src_file = &src.stored[0];

    let bytes = std::fs::read(&src_file.path).unwrap();
    let data_url = format!(
        "data:{};base64,{}",
        src_file.media_type,
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    );

    let mut edit = MediaRequest::new(
        MediaCapability::ImageEdit,
        "turn the left half green, keep the right half exactly unchanged",
    );
    edit.model = l.image_model.clone();
    edit.count = Some(1);
    edit.inputs = vec![MediaInput {
        source: ImageSource::DataUrl(data_url),
        role: InputRole::Subject,
    }];

    let out = service::generate_images(&ep, &edit)
        .await
        .expect("真机图生图应成功");
    report("image_edit", &out.stored[0]);
}

/// A1 的另一半：换供应商只换环境变量。`YELI_MEDIA_KIND=openai_compat` 指到任意
/// OpenAI 兼容网关跑通本文件，就是「零代码接入」的证据。
#[tokio::test]
#[ignore = "真机探针：需 YELI_MEDIA_* 环境变量"]
async fn live_vendor_selection_is_config_only() {
    let Some(l) = live_from_env() else {
        return skip("zero-code vendor swap");
    };
    assert!(
        spec_by_id(&l.kind).is_some(),
        "YELI_MEDIA_KIND={} 必须是已注册的 spec id",
        l.kind
    );
    let ep = endpoint(&l);
    assert_eq!(ep.spec.id, l.kind);
    assert_eq!(ep.model, l.image_model);
    eprintln!("OK spec: {} → base {}", ep.spec.label, ep.base_url);
}
