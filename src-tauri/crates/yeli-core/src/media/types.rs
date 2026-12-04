// 媒体生成 — 内部统一模型
// 职责: 定义与供应商无关的能力枚举与请求/结果结构。所有供应商差异收敛在 spec.rs，
//       本文件**不得出现任何字段名字符串**。
// 规则: 设计稿 docs/媒体生成能力接入设计_20260921.md §4.2（按 capability 切，不按字段对齐）
//       + 修订稿 §2.2（非标参数 = 合并进请求体顶层，不是 wire 级 extra_body 嵌套对象）

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// 能力枚举（设计稿 §4.2 的最小不可合并集）。
/// `ReferenceToVideo` 占位但首版不开放：素材需公网可达，与「本地素材不出网」约定冲突。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaCapability {
    /// 文生图（prompt → N 张图）
    TextToImage,
    /// 图生图 / 重绘（prompt + 1 张输入图）
    ImageEdit,
    /// 多图合成 / 参考（prompt + N 张输入图）
    ImageCompose,
    /// 文生视频
    TextToVideo,
    /// 图生视频（首帧引导）
    ImageToVideo,
    /// 首尾帧生视频
    FirstLastFrame,
    /// 多参考生视频（首版不支持，见上）
    ReferenceToVideo,
}

impl MediaCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TextToImage => "text_to_image",
            Self::ImageEdit => "image_edit",
            Self::ImageCompose => "image_compose",
            Self::TextToVideo => "text_to_video",
            Self::ImageToVideo => "image_to_video",
            Self::FirstLastFrame => "first_last_frame",
            Self::ReferenceToVideo => "reference_to_video",
        }
    }

    pub fn is_video(self) -> bool {
        matches!(
            self,
            Self::TextToVideo | Self::ImageToVideo | Self::FirstLastFrame | Self::ReferenceToVideo
        )
    }

    /// 该能力要求几张输入图（None = 不固定，由 inputs.len() 决定）
    pub fn required_inputs(self) -> Option<usize> {
        match self {
            Self::TextToImage | Self::TextToVideo => Some(0),
            Self::ImageEdit | Self::ImageToVideo => Some(1),
            Self::FirstLastFrame => Some(2),
            Self::ImageCompose | Self::ReferenceToVideo => None,
        }
    }

    /// 入参形状校验（**发起网络请求之前**调用，验收 A6′）。
    /// 返回 Err 时携带可直接展示给用户的中文原因。
    pub fn check_inputs(self, inputs: &[MediaInput]) -> Result<(), String> {
        let n = inputs.len();
        match self {
            Self::TextToImage | Self::TextToVideo => {
                if n > 0 {
                    return Err(format!(
                        "{} 是纯文本能力，不应携带输入图（收到 {n} 张）",
                        self.as_str()
                    ));
                }
                Ok(())
            }
            Self::ImageEdit | Self::ImageToVideo => {
                if n != 1 {
                    return Err(format!(
                        "{} 需要恰好 1 张输入图（收到 {n} 张）；多张图请用 image_compose",
                        self.as_str()
                    ));
                }
                Ok(())
            }
            Self::FirstLastFrame => {
                if n != 2 {
                    return Err(format!(
                        "{} 需要恰好 2 帧（首帧 + 尾帧，收到 {n} 张）",
                        self.as_str()
                    ));
                }
                if inputs[0].role != InputRole::FirstFrame || inputs[1].role != InputRole::LastFrame
                {
                    return Err(
                        "first_last_frame 的输入顺序必须是 [first_frame, last_frame]".to_string(),
                    );
                }
                Ok(())
            }
            Self::ImageCompose => {
                if n < 2 {
                    return Err(format!(
                        "image_compose 至少需要 2 张输入图（收到 {n} 张）；单张图请用 image_edit"
                    ));
                }
                Ok(())
            }
            Self::ReferenceToVideo => {
                Err("reference_to_video 首版未开放：素材需公网可达".to_string())
            }
        }
    }
}

impl fmt::Display for MediaCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MediaCapability {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "text_to_image" => Ok(Self::TextToImage),
            "image_edit" => Ok(Self::ImageEdit),
            "image_compose" => Ok(Self::ImageCompose),
            "text_to_video" => Ok(Self::TextToVideo),
            "image_to_video" => Ok(Self::ImageToVideo),
            "first_last_frame" => Ok(Self::FirstLastFrame),
            "reference_to_video" => Ok(Self::ReferenceToVideo),
            other => Err(format!("未知媒体能力: {other}")),
        }
    }
}

/// 输入图在能力中的语义位置。视频侧字段名各异（首帧/尾帧/参考），由 spec 映射。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputRole {
    /// 被编辑的主体（image_edit）
    Subject,
    /// 合成参与者，无序语义（image_compose）
    ComposePart,
    FirstFrame,
    LastFrame,
    Reference,
}

/// 图片来源。`Bytes` 只在内存中存活一次调用——**不进任何日志/信封**（base64 体积会
/// 污染会话历史与 DB）。
#[derive(Clone, Debug)]
pub enum ImageSource {
    /// `data:image/png;base64,...`（本地素材主路径，设计稿 §11 待确认 1 的结论：
    /// 首版只支持本地素材走 base64）
    DataUrl(String),
    /// 供应商可公网访问的 URL
    Url(String),
}

impl ImageSource {
    /// 线上传值：OpenAI 兼容层的 data URL / http URL 都是同一个字符串位。
    pub fn as_wire(&self) -> &str {
        match self {
            Self::DataUrl(s) | Self::Url(s) => s,
        }
    }

    pub fn is_local_data(&self) -> bool {
        matches!(self, Self::DataUrl(_))
    }
}

#[derive(Clone, Debug)]
pub struct MediaInput {
    pub source: ImageSource,
    pub role: InputRole,
}

/// 画幅比例（内部规范形态）。供应商侧像素串/档位两种语义都由 spec 表映射。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AspectRatio {
    R1x1,
    R4x3,
    R3x4,
    R16x9,
    R9x16,
    R3x2,
    R2x3,
    R21x9,
}

impl AspectRatio {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::R1x1 => "1:1",
            Self::R4x3 => "4:3",
            Self::R3x4 => "3:4",
            Self::R16x9 => "16:9",
            Self::R9x16 => "9:16",
            Self::R3x2 => "3:2",
            Self::R2x3 => "2:3",
            Self::R21x9 => "21:9",
        }
    }
}

impl fmt::Display for AspectRatio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for AspectRatio {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // 容忍 `1024x768` 这类像素写法？不容忍——像素是**供应商输出语义**，
        // 入参只收比例，避免「请求 1024x768 实得 1152x864」这类静默标准化被误当成请求成功。
        let norm = s.trim().replace('：', ":").to_ascii_lowercase();
        match norm.as_str() {
            "1:1" | "square" => Ok(Self::R1x1),
            "4:3" => Ok(Self::R4x3),
            "3:4" => Ok(Self::R3x4),
            "16:9" => Ok(Self::R16x9),
            "9:16" => Ok(Self::R9x16),
            "3:2" => Ok(Self::R3x2),
            "2:3" => Ok(Self::R2x3),
            "21:9" => Ok(Self::R21x9),
            other => Err(format!(
                "无法识别的画面比例 {other}（支持 1:1 / 4:3 / 3:4 / 16:9 / 9:16 / 3:2 / 2:3 / 21:9）"
            )),
        }
    }
}

/// 分辨率档位。图像与视频共用一套枚举，但各 spec 只声明自己支持的子集。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResolutionTier {
    /// 1K 级出图（约 1024 长边）
    OneK,
    /// 2K 级出图
    TwoK,
    /// 4K 级出图
    FourK,
    /// 视频 720P
    P720,
    /// 视频 1080P
    P1080,
}

impl ResolutionTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OneK => "1K",
            Self::TwoK => "2K",
            Self::FourK => "4K",
            Self::P720 => "720P",
            Self::P1080 => "1080P",
        }
    }
}

impl fmt::Display for ResolutionTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ResolutionTier {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "1K" | "1024" => Ok(Self::OneK),
            "2K" | "2048" => Ok(Self::TwoK),
            "4K" => Ok(Self::FourK),
            "720P" | "720" => Ok(Self::P720),
            "1080P" | "1080" => Ok(Self::P1080),
            other => Err(format!(
                "无法识别的分辨率档位 {other}（支持 1K / 2K / 4K / 720P / 1080P）"
            )),
        }
    }
}

/// 一次媒体生成请求（内部规范形态）。
#[derive(Clone, Debug)]
pub struct MediaRequest {
    pub capability: MediaCapability,
    pub prompt: String,
    /// 解析后的实际模型名（空 model 的解析顺序在 config 层完成，见 config.rs）
    pub model: String,
    pub inputs: Vec<MediaInput>,
    pub aspect: Option<AspectRatio>,
    pub tier: Option<ResolutionTier>,
    /// 视频时长（秒）。**取值域由 spec 声明**，不在本层硬编码。
    pub duration_secs: Option<u32>,
    /// 出图张数（图像能力）
    pub count: Option<u32>,
    /// 优先要 base64 而非外链。默认 true：外链有存活期（Agnes 图 1h），
    /// 但两者都会立刻落盘，所以这只是为了少一跳下载。
    pub prefer_inline: bool,
    /// 非标参数：**合并进请求体顶层**（修订稿 §2.2）。
    /// 键名冲突时本表覆盖标准字段——这是用户显式声明的高级逃生口。
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl MediaRequest {
    pub fn new(capability: MediaCapability, prompt: impl Into<String>) -> Self {
        Self {
            capability,
            prompt: prompt.into(),
            model: String::new(),
            inputs: Vec::new(),
            aspect: None,
            tier: None,
            duration_secs: None,
            count: None,
            prefer_inline: true,
            extra: BTreeMap::new(),
        }
    }

    pub fn count_or_default(&self) -> u32 {
        self.count.unwrap_or(1).max(1)
    }
}

/// 生成结果里的单个资产。
#[derive(Clone, Debug)]
pub struct MediaAsset {
    pub kind: AssetKind,
    pub origin: AssetOrigin,
    /// 供应商声明的有效期（**仅作记录**：实现上拿到就下载，不依赖它）
    pub expires_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    Image,
    Video,
}

#[derive(Clone, Debug)]
pub enum AssetOrigin {
    /// 需要下载后落盘（第三方外链一律走这条，见设计稿 R10）
    RemoteUrl(String),
    /// 已在响应体内（base64）
    Inline(Vec<u8>),
}

/// 一次调用的归一化结果。
#[derive(Clone, Debug)]
pub struct MediaOutcome {
    pub assets: Vec<MediaAsset>,
    /// 供应商回写的改写后提示词（OpenAI `revised_prompt`）
    pub revised_prompt: Option<String>,
    /// 同步完成时的任务 id（Agnes 图像响应带非标准顶层 `task_id`，仅作溯源记录）
    pub vendor_task_id: Option<String>,
}

/// 轮询一帧的归一化视图。
#[derive(Clone, Debug)]
pub struct TaskPoll {
    pub status: TaskPhase,
    /// 0-100（供应商给的是 0-1 时由 spec 换算）
    pub progress: Option<u8>,
    pub assets: Vec<MediaAsset>,
    pub error: Option<String>,
    /// 本次查询在**传输层**就失败了（连不上/超时/5xx 且拿不到可用状态体）。
    /// 与 `status == Failed` 的区别决定处置：Failed 是终态要立刻回话，
    /// 传输失败是**可以再来一次**的——但它必须退避，因为真机实测轮询端点自己会
    /// 429（`too many video status queries`，修订稿 V13）。
    pub transport_error: bool,
}

impl TaskPoll {
    /// 一帧成功的查询（默认构造，避免调用点漏掉 transport_error）。
    pub fn ok(
        status: TaskPhase,
        progress: Option<u8>,
        assets: Vec<MediaAsset>,
        error: Option<String>,
    ) -> Self {
        Self {
            status,
            progress,
            assets,
            error,
            transport_error: false,
        }
    }
    /// 一次失败的查询：状态按 Running 占位，由 task::advance 依 transport_error 分派。
    pub fn transport_failure(reason: impl Into<String>) -> Self {
        Self {
            status: TaskPhase::Running,
            progress: None,
            assets: Vec::new(),
            error: Some(reason.into()),
            transport_error: true,
        }
    }
}

/// 任务阶段。注意与设计稿 §4.3 的「五态」区分：这里是**供应商侧**阶段，
/// 终态集合见 task.rs 的 TaskStatus。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskPhase {
    Queued,
    Running,
    Completed,
    Failed,
    /// 资产已过期（设计稿照抄 Hermes 的一态）
    Expired,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(role: InputRole) -> MediaInput {
        MediaInput {
            source: ImageSource::DataUrl("data:image/png;base64,AA".into()),
            role,
        }
    }

    #[test]
    fn capability_roundtrips_through_str() {
        for c in [
            MediaCapability::TextToImage,
            MediaCapability::ImageEdit,
            MediaCapability::ImageCompose,
            MediaCapability::TextToVideo,
            MediaCapability::ImageToVideo,
            MediaCapability::FirstLastFrame,
            MediaCapability::ReferenceToVideo,
        ] {
            assert_eq!(c.as_str().parse::<MediaCapability>().unwrap(), c);
        }
        assert!("nonsense".parse::<MediaCapability>().is_err());
    }

    #[test]
    fn video_flags_and_input_counts() {
        assert!(MediaCapability::ImageToVideo.is_video());
        assert!(!MediaCapability::ImageCompose.is_video());
        assert_eq!(MediaCapability::TextToImage.required_inputs(), Some(0));
        assert_eq!(MediaCapability::ImageCompose.required_inputs(), None);
    }

    /// A6′：入参形状错误必须在**发起前**被拦下，且给出可展示的中文原因。
    #[test]
    fn input_shape_check_rejects_mismatched_counts() {
        assert!(MediaCapability::TextToImage.check_inputs(&[]).is_ok());
        assert!(MediaCapability::TextToImage
            .check_inputs(&[img(InputRole::Subject)])
            .is_err());

        assert!(MediaCapability::ImageEdit
            .check_inputs(&[img(InputRole::Subject)])
            .is_ok());
        let e = MediaCapability::ImageEdit.check_inputs(&[]).unwrap_err();
        assert!(e.contains("1 张"), "原因要说清缺几张: {e}");
        assert!(e.contains("image_compose"), "应指向正确能力: {e}");

        // 合成至少 2 张，单张要引导到 image_edit
        let e = MediaCapability::ImageCompose
            .check_inputs(&[img(InputRole::ComposePart)])
            .unwrap_err();
        assert!(e.contains("image_edit"));

        // 首尾帧：数量对但角色不对也必须拒
        let wrong_order = [img(InputRole::LastFrame), img(InputRole::FirstFrame)];
        assert!(MediaCapability::FirstLastFrame
            .check_inputs(&wrong_order)
            .is_err());
        let right_order = [img(InputRole::FirstFrame), img(InputRole::LastFrame)];
        assert!(MediaCapability::FirstLastFrame
            .check_inputs(&right_order)
            .is_ok());

        // 首版未开放的能力不得静默通过
        assert!(MediaCapability::ReferenceToVideo.check_inputs(&[]).is_err());
    }

    #[test]
    fn aspect_and_tier_parsing_is_strict_on_pixels() {
        assert_eq!("16:9".parse::<AspectRatio>().unwrap(), AspectRatio::R16x9);
        assert_eq!("16：9".parse::<AspectRatio>().unwrap(), AspectRatio::R16x9);
        assert_eq!("4:3".parse::<AspectRatio>().unwrap(), AspectRatio::R4x3);
        // 像素写法必须被拒：它是供应商输出语义，收下就会把「请求 1024x768 实得 1152x864」
        // 当成请求成功（实测 V5 正是这个标准化行为）。
        assert!("1024x768".parse::<AspectRatio>().is_err());
        assert_eq!(
            "720P".parse::<ResolutionTier>().unwrap(),
            ResolutionTier::P720
        );
        assert_eq!(
            "1080".parse::<ResolutionTier>().unwrap(),
            ResolutionTier::P1080
        );
        assert!("8675309".parse::<ResolutionTier>().is_err());
    }

    #[test]
    fn data_url_is_the_local_asset_path() {
        let s = ImageSource::DataUrl("data:image/png;base64,AA".into());
        assert!(s.is_local_data());
        assert_eq!(s.as_wire(), "data:image/png;base64,AA");
    }
}
