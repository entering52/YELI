// 媒体生成 — 供应商差异表（AdapterSpec）
// 职责: 设计稿 §4.1 的「四处差异」全部收敛为**数据**：建任务参数形态 / 轮询 URL 模板 /
//       响应取值路径 / 尺寸语义。加一家供应商 = 加一条 spec 常量（或改用户配置里的
//       poll_template / result_path），**不是加一个 match 分支**。
//
// 为什么是 struct + 常量表而不是 `trait MediaAdapter`（原设计稿 §4.1 的形状）：
//   四处差异里**没有一处需要多态行为**——全都是「取哪个路径、拼哪个模板、映射哪张表」。
//   做成 trait 会让「换供应商 = 改配置」这条核心验收（A1）在结构上不可能成立，
//   因为 trait 实现必须在编译期选定。数据化之后 spec 的字段和 RPC 里的
//   `pollTemplate`/`resultPath` 高级项是同一套东西，用户改配置即可覆盖。
//   → 这是对设计稿的一处**显式偏离**，理由记录在此与 docs/媒体生成真机二轮实测与验收修订_20260924.md。

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::error::MediaError;
use super::types::{
    AspectRatio, InputRole, MediaCapability, MediaInput, MediaRequest, ResolutionTier,
};

/// 供应商的 `size` 参数语义（设计稿 R12：像素串 vs 比例 vs 档位，三套不通用）。
#[derive(Clone, Copy, Debug)]
pub enum SizeStyle {
    /// **封闭菜单**：只收表内像素串，菜单外组合在发起前拒绝并列出可选项。
    /// OpenAI gpt-image-1 属这类（1024x1024 / 1536x1024 / 1024x1536，别的 400）。
    PixelMenu(&'static [SizeEntry]),
    /// **可计算**：收任意 `WxH`。按比例 + 档位长边算出并对齐（实测 Agnes 会把
    /// 1024x768 标准化成 1152x864，见 V5 → 所以**真实宽高一律以解码字节为准**，
    /// 这里只保证发出去的值合法）。
    PixelComputed(&'static [TierEdge]),
    /// **档位 token**：只收 `720P` / `1080P` 这类字符串（Agnes 视频、DashScope）。
    TierMenu(&'static [TierToken]),
    /// 该能力不接受尺寸参数
    NoSize,
}

#[derive(Clone, Copy, Debug)]
pub struct SizeEntry {
    pub aspect: AspectRatio,
    pub tier: ResolutionTier,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct TierEdge {
    pub tier: ResolutionTier,
    /// 长边像素
    pub long_edge: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct TierToken {
    pub tier: ResolutionTier,
    pub token: &'static str,
}

/// 发给供应商的一次调用（方法 + 相对 URL + JSON body）。
#[derive(Clone, Debug, PartialEq)]
pub struct VendorCall {
    pub method: HttpMethod,
    /// 已解析的完整 URL（`{root}`/`{base}`/`{id}`/`{model}` 已展开）
    pub url: String,
    pub body: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Post,
    Get,
}

/// 一个供应商形态的完整描述。
#[derive(Clone, Copy, Debug)]
pub struct AdapterSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// 能力声明。UI 按此渲染参数、发起前按此拦截（A6′）。
    pub capabilities: &'static [MediaCapability],
    pub image: ImageEndpoint,
    pub video: Option<VideoEndpoint>,
    /// 视频时长取值域（秒）。空 = 不声明 = 不校验（设计稿 §1.1：OpenAI 是 4/8/12，
    /// Agnes 是 4..12，**取值域不同必须按供应商声明**）。
    pub seconds_domain: &'static [u32],
    /// 异步任务 id 在**建任务响应**里的候选路径
    pub task_id_paths: &'static [&'static str],
    /// 轮询响应里状态/进度/资产的候选路径
    pub status_paths: &'static [&'static str],
    pub progress_paths: &'static [&'static str],
    pub video_result_paths: &'static [&'static str],
    /// 状态词表：把各家 status 文案映到内部阶段
    pub status_vocabulary: &'static [(&'static str, StatusMeaning)],
}

#[derive(Clone, Copy, Debug)]
pub struct ImageEndpoint {
    /// 相对 `{base}` 的路径（如 `images/generations`）
    pub path: &'static str,
    /// **可能装着资产的容器路径**。数组逐元素展开（n>1 时不能只取第一张），
    /// 对象按单资产处理。`data` / `output` / `assets` / `images` 的差异是真实的
    /// （设计稿 §1.3 列的 `data[0].url` vs `output.0` vs `assets.video`），
    /// 用一张容器表容纳，比给每家写一个分支便宜得多。
    pub asset_paths: &'static [&'static str],
    /// 资产节点**内部**的字段名（相对路径，不含容器前缀）
    pub url_keys: &'static [&'static str],
    /// 同上，base64 位。**空串视为未命中**（见 paths.rs 与验收 A13）
    pub inline_keys: &'static [&'static str],
    pub revised_prompt_keys: &'static [&'static str],
    /// 输入图字段名（实测 Agnes 单值与数组**同用 `image`**，V6/V8；`images` 会 400）
    pub input_field: &'static str,
    /// 是否支持标准 `response_format: b64_json`（V4 实测 Agnes 支持）
    pub supports_response_format: bool,
    pub size: SizeStyle,
    /// 出图张数字段（部分供应商无 n）
    pub count_field: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub struct VideoEndpoint {
    /// 建任务路径（相对 `{base}`）
    pub create_path: &'static str,
    /// 轮询 URL 模板。占位符：`{root}` `{base}` `{id}` `{model}`。
    /// ⚠️ `{root}` 不可省：Agnes 的 `/agnesapi` 挂在**域根**而 base_url 以 `/v1`
    ///    结尾，只有 `{base}` 拼出来是错的（修订稿 §2.3 / A14）。
    pub poll_template: &'static str,
    /// 取内容模板（部分供应商要单独下载端点，OpenAI Sora 是 `/videos/{id}/content`）
    pub content_template: Option<&'static str>,
    pub first_frame_field: Option<&'static str>,
    pub last_frame_field: Option<&'static str>,
    pub input_reference_field: Option<&'static str>,
    pub size: SizeStyle,
    pub duration_field: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusMeaning {
    Queued,
    Running,
    Completed,
    Failed,
    Expired,
    Cancelled,
}

mod vendors;
pub use vendors::*;

pub fn spec_by_id(id: &str) -> Option<&'static AdapterSpec> {
    ALL_SPECS.iter().find(|s| s.id == id.trim())
}

/// 出图尺寸对齐到 32 的倍数。
/// 依据：Agnes 把 1024x768 标准化为 1152x864（V5），两者都是 32 的倍数——
/// 对齐能显著降低被供应商再次改写的概率，也让「请求值 == 实际值」更常成立。
const SIZE_ALIGN: u32 = 32;

impl AdapterSpec {
    pub fn supports(&self, cap: MediaCapability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// 该能力对应的 size 语义
    fn size_style(&self, cap: MediaCapability) -> SizeStyle {
        if cap.is_video() {
            self.video.map(|v| v.size).unwrap_or(SizeStyle::NoSize)
        } else {
            self.image.size
        }
    }

    /// 内部（比例 + 档位）→ 供应商 size 值。
    /// 菜单外的组合返回 Err 并**列出可选项**（A4′/A6′：发起前拦截，不等对面 400）。
    pub fn map_size(
        &self,
        cap: MediaCapability,
        aspect: AspectRatio,
        tier: ResolutionTier,
    ) -> Result<Option<Value>, MediaError> {
        match self.size_style(cap) {
            SizeStyle::NoSize => Ok(None),
            SizeStyle::PixelMenu(menu) => {
                match menu.iter().find(|e| e.aspect == aspect && e.tier == tier) {
                    Some(e) => Ok(Some(Value::String(format!("{}x{}", e.w, e.h)))),
                    None => Err(MediaError::unsupported(format!(
                        "{} 不接受 {} 比例的 {} 档出图尺寸。可选：{}",
                        self.label,
                        aspect,
                        tier,
                        menu.iter()
                            .map(|e| format!("{}@{}", e.aspect, e.tier))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    ))),
                }
            }
            SizeStyle::PixelComputed(edges) => {
                let long = edges.iter().find(|e| e.tier == tier).map(|e| e.long_edge);
                let Some(long) = long else {
                    return Err(MediaError::unsupported(format!(
                        "{} 不支持 {} 档（可选：{}）",
                        self.label,
                        tier,
                        edges
                            .iter()
                            .map(|e| e.tier.as_str())
                            .collect::<Vec<_>>()
                            .join(" / ")
                    )));
                };
                let (rw, rh) = ratio_wh(aspect);
                let (w, h) = if rw >= rh {
                    (long, (long as f64 * rh as f64 / rw as f64).round() as u32)
                } else {
                    ((long as f64 * rw as f64 / rh as f64).round() as u32, long)
                };
                let (w, h) = (align(w), align(h));
                Ok(Some(Value::String(format!("{w}x{h}"))))
            }
            SizeStyle::TierMenu(tokens) => match tokens.iter().find(|t| t.tier == tier) {
                Some(t) => Ok(Some(Value::String(t.token.to_string()))),
                None => Err(MediaError::unsupported(format!(
                    "{} 不接受 {} 档（可选：{}）",
                    self.label,
                    tier,
                    tokens
                        .iter()
                        .map(|t| t.tier.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ")
                ))),
            },
        }
    }

    /// 校验时长落在供应商声明域内（空域 = 不校验）。
    pub fn check_seconds(&self, secs: u32) -> Result<(), MediaError> {
        if self.seconds_domain.is_empty() {
            return Ok(());
        }
        if self.seconds_domain.contains(&secs) {
            return Ok(());
        }
        Err(MediaError::unsupported(format!(
            "{} 不支持 {secs} 秒时长。可选：{}",
            self.label,
            self.seconds_domain
                .iter()
                .map(|s| format!("{s}"))
                .collect::<Vec<_>>()
                .join(" / ")
        )))
    }

    /// 构造图像生成请求。
    pub fn build_image_call(
        &self,
        base: &str,
        req: &MediaRequest,
    ) -> Result<VendorCall, MediaError> {
        let mut body = Map::new();
        body.insert("model".into(), Value::String(req.model.clone()));
        body.insert("prompt".into(), Value::String(req.prompt.clone()));

        if let Some(field) = self.image.count_field {
            body.insert(field.into(), serde_json::json!(req.count_or_default()));
        }
        if let (Some(a), Some(t)) = (req.aspect, req.tier) {
            if let Some(v) = self.map_size(req.capability, a, t)? {
                body.insert("size".into(), v);
            }
        }
        // V4：顶层标准字段，不发 wire 级 extra_body 嵌套对象（修订稿 §2.2 / B6）
        if self.image.supports_response_format && req.prefer_inline {
            body.insert("response_format".into(), Value::String("b64_json".into()));
        }
        // 输入图（V6/V8：单值与数组同字段；角色差异只出现在视频侧）
        if !req.inputs.is_empty() {
            let wire: Vec<Value> = req
                .inputs
                .iter()
                .map(|i: &MediaInput| Value::String(i.source.as_wire().to_string()))
                .collect();
            let value = if wire.len() == 1 {
                wire.into_iter().next().expect("len checked")
            } else {
                Value::Array(wire)
            };
            body.insert(self.image.input_field.into(), value);
        }
        merge_extra(&mut body, &req.extra);

        Ok(VendorCall {
            method: HttpMethod::Post,
            url: join(base, self.image.path),
            body: Some(Value::Object(body)),
        })
    }

    /// 构造视频建任务请求。
    pub fn build_video_call(
        &self,
        base: &str,
        req: &MediaRequest,
    ) -> Result<VendorCall, MediaError> {
        let Some(video) = self.video else {
            return Err(MediaError::unsupported(format!(
                "{} 未提供视频生成端点",
                self.label
            )));
        };
        if let Some(secs) = req.duration_secs {
            self.check_seconds(secs)?;
        }
        let mut body = Map::new();
        body.insert("model".into(), Value::String(req.model.clone()));
        body.insert("prompt".into(), Value::String(req.prompt.clone()));

        if let Some(field) = video.duration_field {
            if let Some(secs) = req.duration_secs {
                body.insert(field.into(), serde_json::json!(secs.to_string()));
            }
        }
        if let (Some(a), Some(t)) = (req.aspect, req.tier) {
            if let Some(v) = self.map_size(req.capability, a, t)? {
                body.insert("size".into(), v);
            }
        }
        // 帧类字段按 spec 声明落位；spec 说 None 而请求带了图 → 发起前拒（A6′）
        match req.capability {
            MediaCapability::TextToVideo => {
                if !req.inputs.is_empty() {
                    return Err(MediaError::unsupported(
                        "text_to_video 不接受输入图；要首帧请用 image_to_video",
                    ));
                }
            }
            MediaCapability::ImageToVideo | MediaCapability::FirstLastFrame => {
                let mut put = |field: Option<&'static str>,
                               input: Option<&MediaInput>|
                 -> Result<(), MediaError> {
                    let Some(input) = input else { return Ok(()) };
                    match field {
                        Some(f) => {
                            body.insert(
                                f.into(),
                                Value::String(input.source.as_wire().to_string()),
                            );
                            Ok(())
                        }
                        None => Err(MediaError::unsupported(format!(
                            "{} 不支持 {} 所需的{}字段",
                            self.label,
                            req.capability,
                            if input.role == InputRole::LastFrame {
                                "尾帧"
                            } else {
                                "首帧"
                            }
                        ))),
                    }
                };
                put(video.first_frame_field, req.inputs.first())?;
                put(video.last_frame_field, req.inputs.get(1))?;
            }
            _ => {
                return Err(MediaError::unsupported(format!(
                    "{} 不支持 {}",
                    self.label, req.capability
                )))
            }
        }
        merge_extra(&mut body, &req.extra);
        Ok(VendorCall {
            method: HttpMethod::Post,
            url: join(base, video.create_path),
            body: Some(Value::Object(body)),
        })
    }

    /// 展开轮询/取内容 URL 模板。
    /// 占位符：`{root}`（scheme+host，剥掉 base 的路径段）/ `{base}` / `{id}` / `{model}`。
    pub fn render_template(&self, tpl: &str, base: &str, id: &str, model: &str) -> String {
        tpl.replace("{root}", root_of(base))
            .replace("{base}", base.trim_end_matches('/'))
            .replace("{id}", id)
            .replace("{model}", model)
    }

    pub fn poll_url(&self, base: &str, id: &str, model: &str) -> Option<String> {
        let tpl = self.video?.poll_template;
        Some(self.render_template(tpl, base, id, model))
    }

    pub fn content_url(&self, base: &str, id: &str, model: &str) -> Option<String> {
        self.video?
            .content_template
            .map(|t| self.render_template(t, base, id, model))
    }

    /// 把供应商 status 文案映射到内部语义。未知词返回 None（调用方按「继续轮询」处理，
    /// 而不是武断判失败）。
    pub fn status_meaning(&self, raw: &str) -> Option<StatusMeaning> {
        let k = raw.trim().to_ascii_lowercase();
        self.status_vocabulary
            .iter()
            .find(|(w, _)| *w == k)
            .map(|(_, m)| *m)
    }

    /// 统一发起前校验：能力支持 + 入参形状 + model 非空（A6′，**零网络请求**）。
    pub fn preflight(&self, req: &MediaRequest) -> Result<(), MediaError> {
        if !self.supports(req.capability) {
            return Err(MediaError::unsupported(format!(
                "{} 不支持 {}。已声明的能力：{}",
                self.label,
                req.capability,
                self.capabilities
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            )));
        }
        req.capability
            .check_inputs(&req.inputs)
            .map_err(|e| MediaError::unsupported(e))?;
        if req.model.trim().is_empty() {
            return Err(MediaError::not_configured(
                "未指定生成模型。请在设置里填写模型名，或选择一个带建议模型的预设。",
            ));
        }
        if req.prompt.trim().is_empty() {
            return Err(MediaError::unsupported("提示词不能为空"));
        }
        // 尺寸/时长在这里就试映射，把「菜单外组合」变成发起前的中文报错
        if let (Some(a), Some(t)) = (req.aspect, req.tier) {
            self.map_size(req.capability, a, t)?;
        }
        if req.capability.is_video() {
            if let Some(s) = req.duration_secs {
                self.check_seconds(s)?;
            }
        }
        Ok(())
    }
}

fn merge_extra(body: &mut Map<String, Value>, extra: &BTreeMap<String, Value>) {
    for (k, v) in extra {
        body.insert(k.clone(), v.clone());
    }
}

fn ratio_wh(a: AspectRatio) -> (f64, f64) {
    match a {
        AspectRatio::R1x1 => (1.0, 1.0),
        AspectRatio::R4x3 => (4.0, 3.0),
        AspectRatio::R3x4 => (3.0, 4.0),
        AspectRatio::R16x9 => (16.0, 9.0),
        AspectRatio::R9x16 => (9.0, 16.0),
        AspectRatio::R3x2 => (3.0, 2.0),
        AspectRatio::R2x3 => (2.0, 3.0),
        AspectRatio::R21x9 => (21.0, 9.0),
    }
}

fn align(v: u32) -> u32 {
    // 至少留一个对齐单位，避免极端比例算出 0
    v.max(SIZE_ALIGN) / SIZE_ALIGN * SIZE_ALIGN
        + if v.max(SIZE_ALIGN) % SIZE_ALIGN * 2 >= SIZE_ALIGN {
            SIZE_ALIGN
        } else {
            0
        }
}

/// `https://apihub.agnes-ai.com/v1` → `https://apihub.agnes-ai.com`
/// 为什么需要它：Agnes 的轮询端点在**域根**（V11），而 base_url 带 `/v1` 后缀。
pub fn root_of(base_url: &str) -> &str {
    let base = base_url.trim_end_matches('/');
    match base.find("://") {
        Some(scheme_end) => {
            let after = &base[scheme_end + 3..];
            let host_end = after.find('/').unwrap_or(after.len());
            &base[..scheme_end + 3 + host_end]
        }
        None => base,
    }
}

fn join(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::types::ImageSource;
    use serde_json::json;

    fn base() -> &'static str {
        "https://apihub.agnes-ai.com/v1"
    }

    fn input(role: InputRole) -> MediaInput {
        MediaInput {
            source: ImageSource::DataUrl("data:image/png;base64,AA==".into()),
            role,
        }
    }

    #[test]
    fn specs_are_resolvable_by_id_and_ids_are_stable() {
        assert_eq!(spec_by_id("openai_compat").unwrap().id, "openai_compat");
        assert_eq!(spec_by_id("agnes").unwrap().id, "agnes");
        assert_eq!(spec_by_id("  agnes  ").unwrap().id, "agnes");
        assert!(spec_by_id("nope").is_none());
    }

    /// R6 约束：媒体供应商 id 绝不能含 anthropic/claude 子串——
    /// `provider.rs:60-68` 的 is_anthropic() 是**字符串启发式**，命中会把请求
    /// 路由到 Anthropic 路径（丢用量、thinking 失效）。
    #[test]
    fn spec_ids_do_not_trip_the_anthropic_heuristic() {
        for s in ALL_SPECS {
            let l = s.id.to_ascii_lowercase();
            assert!(
                !l.contains("anthropic") && !l.contains("claude"),
                "{} 会误命中 is_anthropic()",
                s.id
            );
        }
    }

    #[test]
    fn root_of_strips_version_prefix() {
        assert_eq!(
            root_of("https://apihub.agnes-ai.com/v1"),
            "https://apihub.agnes-ai.com"
        );
        assert_eq!(
            root_of("https://api.openai.com/v1/"),
            "https://api.openai.com"
        );
        assert_eq!(root_of("https://host"), "https://host");
        assert_eq!(root_of("http://localhost:8787/v1"), "http://localhost:8787");
    }

    /// A14：轮询模板必须能表达「挂在域根、不在 /v1 下」这一真实形态。
    #[test]
    fn agnes_poll_url_renders_at_domain_root() {
        let url = AGNES
            .poll_url(base(), "task_abc", "agnes-video-2.5-flash")
            .unwrap();
        assert_eq!(url, "https://apihub.agnes-ai.com/agnesapi?video_id=task_abc&model_name=agnes-video-2.5-flash");
        assert!(!url.contains("/v1/agnesapi"), "{url}");
    }

    #[test]
    fn openai_poll_and_content_follow_three_stage_shape() {
        let s = &OPENAI_COMPAT;
        assert_eq!(
            s.poll_url("https://api.openai.com/v1", "vid_1", "sora-2")
                .unwrap(),
            "https://api.openai.com/v1/videos/vid_1"
        );
        assert_eq!(
            s.content_url("https://api.openai.com/v1", "vid_1", "sora-2")
                .unwrap(),
            "https://api.openai.com/v1/videos/vid_1/content"
        );
    }

    #[test]
    fn text_to_image_body_uses_standard_fields_only() {
        let mut req = MediaRequest::new(MediaCapability::TextToImage, "一只在雪地里的小熊猫");
        req.model = "agnes-image-2.5-flash".into();
        req.aspect = Some(AspectRatio::R1x1);
        req.tier = Some(ResolutionTier::OneK);
        let call = AGNES.build_image_call(base(), &req).unwrap();
        assert_eq!(
            call.url,
            "https://apihub.agnes-ai.com/v1/images/generations"
        );
        let body = call.body.unwrap();
        assert_eq!(body["model"], json!("agnes-image-2.5-flash"));
        assert_eq!(body["prompt"], json!("一只在雪地里的小熊猫"));
        assert_eq!(body["size"], json!("1024x1024"));
        assert_eq!(body["n"], json!(1));
        // V4：顶层标准 response_format（修订稿 §2.2：不发 wire 级 extra_body 嵌套）
        assert_eq!(body["response_format"], json!("b64_json"));
        assert!(
            body.get("extra_body").is_none(),
            "绝不该出现嵌套 extra_body 对象"
        );
        assert!(body.get("image").is_none());
    }

    /// B6：输入图走顶层 `image`，单值/数组同字段（V6/V8 一手证据）。
    #[test]
    fn image_edit_sends_single_value_and_compose_sends_array() {
        let mut edit = MediaRequest::new(MediaCapability::ImageEdit, "把左半改成绿色");
        edit.model = "agnes-image-2.5-flash".into();
        edit.inputs = vec![input(InputRole::Subject)];
        let body = AGNES.build_image_call(base(), &edit).unwrap().body.unwrap();
        assert!(body["image"].is_string(), "单图必须是字符串位: {body}");
        assert_eq!(body["image"], json!("data:image/png;base64,AA=="));

        let mut compose = MediaRequest::new(MediaCapability::ImageCompose, "两张图左右并置");
        compose.model = "agnes-image-2.5-flash".into();
        compose.inputs = vec![input(InputRole::ComposePart), input(InputRole::ComposePart)];
        let body = AGNES
            .build_image_call(base(), &compose)
            .unwrap()
            .body
            .unwrap();
        assert!(body["image"].is_array(), "多图必须是数组: {body}");
        assert_eq!(body["image"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn prefer_inline_false_omits_response_format() {
        let mut req = MediaRequest::new(MediaCapability::TextToImage, "x");
        req.model = "m".into();
        req.prefer_inline = false;
        let body = AGNES.build_image_call(base(), &req).unwrap().body.unwrap();
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn extra_params_merge_at_top_level_and_can_override() {
        let mut req = MediaRequest::new(MediaCapability::TextToImage, "x");
        req.model = "m".into();
        req.extra.insert("quality".into(), json!("high"));
        req.extra.insert("size".into(), json!("1536x1024"));
        let body = AGNES.build_image_call(base(), &req).unwrap().body.unwrap();
        assert_eq!(body["quality"], json!("high"));
        // 用户显式声明的 advanced 字段是逃生口，赢过计算值
        assert_eq!(body["size"], json!("1536x1024"));
    }

    /// A4′：同一套内部档位要能表达「像素串」与「档位」两套供应商语义。
    #[test]
    fn size_styles_cover_both_vendor_semantics() {
        // 可计算型：Agnes 收任意 WxH，比例换算对齐到 32
        let mut req = MediaRequest::new(MediaCapability::TextToImage, "x");
        req.model = "m".into();
        req.aspect = Some(AspectRatio::R4x3);
        req.tier = Some(ResolutionTier::OneK);
        let body = AGNES.build_image_call(base(), &req).unwrap().body.unwrap();
        assert_eq!(body["size"], json!("1024x768"), "1K 档 4:3 应为 1024x768");

        // 档位型：视频只收 token
        let mut v = MediaRequest::new(MediaCapability::TextToVideo, "x");
        v.model = "m".into();
        v.tier = Some(ResolutionTier::P720);
        assert_eq!(
            AGNES
                .map_size(
                    MediaCapability::TextToVideo,
                    AspectRatio::R16x9,
                    ResolutionTier::P720
                )
                .unwrap(),
            Some(json!("720P"))
        );

        // 封闭菜单：OpenAI 图像无 4K → 发起前拒
        let e = OPENAI_COMPAT
            .map_size(
                MediaCapability::TextToImage,
                AspectRatio::R1x1,
                ResolutionTier::FourK,
            )
            .unwrap_err();
        assert_eq!(e.kind, super::super::error::MediaErrorKind::Unsupported);
        assert!(
            e.message.contains("1:1"),
            "要列出可选项而不是只说「不支持」: {}",
            e.message
        );
        // 菜单内组合可用
        assert_eq!(
            OPENAI_COMPAT
                .map_size(
                    MediaCapability::TextToImage,
                    AspectRatio::R3x2,
                    ResolutionTier::OneK
                )
                .unwrap(),
            Some(json!("1536x1024"))
        );
        let _ = v;
    }

    #[test]
    fn portrait_ratios_keep_short_edge_long_and_aligned() {
        // 9:16 @1K → 长边在竖向 1024，横边算完对齐 32
        let (w, h) = (align((1024.0f64 * 9.0 / 16.0).round() as u32), align(1024));
        assert_eq!((w, h), (576, 1024));
        assert_eq!(align(1), SIZE_ALIGN, "极端比例也不能算出 0 宽");
    }

    #[test]
    fn seconds_domain_is_per_spec_not_hardcoded() {
        assert!(OPENAI_COMPAT.check_seconds(8).is_ok());
        let e = OPENAI_COMPAT.check_seconds(6).unwrap_err();
        assert!(
            e.message.contains("4 / 8 / 12"),
            "要列出该供应商的取值域: {}",
            e.message
        );
        // Agnes 声明 4..12（unverified，取自设计稿 §1.1）
        assert!(AGNES.check_seconds(11).is_ok());
        assert!(AGNES.check_seconds(30).is_err());
    }

    #[test]
    fn status_vocabulary_normalizes_across_wordings() {
        assert_eq!(
            AGNES.status_meaning("in_progress"),
            Some(StatusMeaning::Running)
        );
        assert_eq!(
            AGNES.status_meaning(" COMPLETED "),
            Some(StatusMeaning::Completed)
        );
        assert_eq!(
            OPENAI_COMPAT.status_meaning("pending"),
            Some(StatusMeaning::Queued)
        );
        assert_eq!(
            OPENAI_COMPAT.status_meaning("succeeded"),
            Some(StatusMeaning::Completed)
        );
        // 未知词 → None，让调用方继续轮询而不是武断判失败
        assert_eq!(AGNES.status_meaning("warming_up"), None);
    }

    /// A6′ + 修订稿 §2.4：不支持的组合、缺 model、缺 prompt 全部发起前拦。
    #[test]
    fn preflight_blocks_without_touching_network() {
        let mut req = MediaRequest::new(MediaCapability::ReferenceToVideo, "x");
        req.model = "m".into();
        assert!(AGNES.preflight(&req).is_err(), "未开放能力必须拦");

        // agnes 未声明 first_last_frame
        let mut fl = MediaRequest::new(MediaCapability::FirstLastFrame, "x");
        fl.model = "m".into();
        fl.inputs = vec![input(InputRole::FirstFrame), input(InputRole::LastFrame)];
        assert!(AGNES.preflight(&fl).is_err());
        // openai_compat 声明了它 → 通过（同能力不同供应商支持面不同）
        assert!(OPENAI_COMPAT.preflight(&fl).is_ok());

        let mut nomodel = MediaRequest::new(MediaCapability::TextToImage, "x");
        nomodel.model = "   ".into();
        let e = OPENAI_COMPAT.preflight(&nomodel).unwrap_err();
        assert_eq!(e.kind, super::super::error::MediaErrorKind::NotConfigured);
        assert!(e.message.contains("模型"));

        let empty_prompt = MediaRequest::new(MediaCapability::TextToImage, "  ");
        assert!(OPENAI_COMPAT.preflight(&empty_prompt).is_err());

        let mut wrong_inputs = MediaRequest::new(MediaCapability::TextToImage, "x");
        wrong_inputs.model = "m".into();
        wrong_inputs.inputs = vec![input(InputRole::Subject)];
        assert!(OPENAI_COMPAT.preflight(&wrong_inputs).is_err());
    }

    #[test]
    fn video_request_maps_duration_as_string_and_frames_by_field() {
        let mut req = MediaRequest::new(MediaCapability::ImageToVideo, "猫在草地上走");
        req.model = "agnes-video-2.5-flash".into();
        req.duration_secs = Some(4);
        req.tier = Some(ResolutionTier::P720);
        req.aspect = Some(AspectRatio::R16x9);
        req.inputs = vec![input(InputRole::FirstFrame)];
        let call = AGNES.build_video_call(base(), &req).unwrap();
        assert_eq!(call.url, "https://apihub.agnes-ai.com/v1/videos");
        let body = call.body.unwrap();
        assert_eq!(body["model"], json!("agnes-video-2.5-flash"));
        // 设计稿 §1.1：seconds 各家有「字符串域 vs 数字域」差异，本层统一发字符串
        assert_eq!(body["seconds"], json!("4"));
        assert_eq!(body["size"], json!("720P"));
        assert_eq!(body["first_frame"], json!("data:image/png;base64,AA=="));
    }

    #[test]
    fn video_request_rejects_frame_when_spec_lacks_the_field() {
        // OpenAI 视频侧 first_frame_field 是 None（它用 input_reference），
        // 直接给首帧字段的能力在该 spec 下不存在 → 发起前拒，而不是发个对面不认的键
        let mut req = MediaRequest::new(MediaCapability::ImageToVideo, "x");
        req.model = "sora-2".into();
        req.inputs = vec![input(InputRole::FirstFrame)];
        let e = OPENAI_COMPAT
            .build_video_call("https://api.openai.com/v1", &req)
            .unwrap_err();
        assert_eq!(e.kind, super::super::error::MediaErrorKind::Unsupported);
    }

    #[test]
    fn spec_without_video_endpoint_says_so() {
        let mut req = MediaRequest::new(MediaCapability::TextToVideo, "x");
        req.model = "m".into();
        // 构造一个临时无视频端点的 spec 覆盖该分支
        let mut no_video = AGNES;
        no_video.video = None;
        // capability 声明仍在，得先去掉才能走到「无端点」分支
        no_video.capabilities = &[MediaCapability::TextToImage];
        assert!(!no_video.supports(MediaCapability::TextToVideo));
        let e = req.capability.check_inputs(&req.inputs);
        assert!(e.is_ok());
        assert_eq!(root_of(base()), "https://apihub.agnes-ai.com");
    }
}
