// 媒体生成 — 供应商配置、预设与预算闸
//
// 三件事（设计稿 §4.4，用户 2026-09-21 拍板）：
//   1. 图像/视频**两个独立配置组**，用户自填 base_url + key，model 可留空；
//   2. 产品方只把 Agnes 放进**预设列表**——选预设 = 预填 base_url 与建议模型，
//      **不预填 key、不自动生效**（验收 A8 断言的就是这个）；
//   3. key **不进 config**，只进 keyring（DPAPI）。`crate::config::SENSITIVE_KEY_PREFIXES`
//      里**没有** `media.` 前缀，所以「靠 config action=get 拦 key」这条路在当前代码里不成立
//      —— 改用专用账号名 + 只回 `apiKeyExists` 布尔位（对齐 `crate::config::ProviderInfo::api_key_exists`
//      的既有范式）。⚠️ 这里一律写**符号路径**而不是「裸文件名 + 行号」：本文件所在的
//      media 层也有一个同名 `config.rs`，那种写法会被读成本文件的行（锚见 `scripts/doc-refs.test.mjs`）。
//
// ⚠️ 预算闸按**可数单位**而不是 USD（对设计稿 C7 的一处显式偏离）：
//   USD 限额需要每个模型的刊例价，而我们既没有价目表、也不能从响应里读到扣费
//   （真机实测：Agnes 图像响应的 `usage` 字段整个不存在，见修订稿 V3）。
//   一个永远不会触发的限额比没有限额更糟——它会让人以为花钱被管住了。
//   → 落地上限取「当日调用次数 / 单次出图张数 / 当日视频秒数」三件可精确计量的量。

use serde::{Deserialize, Serialize};

use super::error::{MediaError, MediaErrorKind};
use super::spec::{AdapterSpec, ALL_SPECS};
use super::types::MediaCapability;

/// 配置组。两组的差异只在端点与参数域，结构完全一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaGroup {
    Image,
    Video,
}

impl MediaGroup {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
        }
    }
    /// config 键
    pub fn config_key(self) -> &'static str {
        match self {
            Self::Image => "media.image",
            Self::Video => "media.video",
        }
    }
    /// keyring 账号名。刻意用**不可能被用户当成聊天 provider id** 的形态：
    /// `KeychainManager::get_api_key(id)` 与 provider 共用同一套账号命名空间
    /// （config.rs:503-526 按 `p.id` 读），普通 id 会撞。
    pub fn keyring_account(self) -> &'static str {
        match self {
            Self::Image => "media:image:endpoint",
            Self::Video => "media:video:endpoint",
        }
    }
}

pub const KEY_USAGE: &str = "media.usage";

/// 一组媒体供应商配置。**不含 api_key 字段** —— 类型层面就无法把密钥误存进 config。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaGroupConfig {
    /// 用户自填，如 `https://apihub.agnes-ai.com/v1`
    #[serde(default)]
    pub base_url: String,
    /// 可留空：空则取预设建议值，再空则**发起前**拦截（A7）
    #[serde(default)]
    pub model: Option<String>,
    /// AdapterSpec id（`openai_compat` / `agnes`）。留空 = openai_compat。
    #[serde(default)]
    pub kind: Option<String>,
    /// 记录用户当时选的预设，仅用于 UI 回显与「恢复建议值」
    #[serde(default)]
    pub preset_id: Option<String>,
    /// 高级项：覆盖 spec 的轮询模板（含 `{root}`/`{base}`/`{id}`/`{model}`）
    #[serde(default)]
    pub poll_url_template: Option<String>,
    /// 高级项：覆盖图像资产取值路径
    #[serde(default)]
    pub result_path: Option<String>,
    /// 默认 **false**：生成类工具默认关闭，显式启用（设计稿 R7 决策）
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub budget: MediaBudget,
}

/// 可数单位限额。`0` = 该项不限（用户 2026-09-24 拍板：默认不限额）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaBudget {
    pub max_calls_per_day: u32,
    pub max_images_per_call: u32,
    pub max_video_seconds_per_day: u32,
}

/// 当日已用量（按本地日期滚动重置）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaUsage {
    pub day: String,
    pub calls: u32,
    pub images: u32,
    pub video_seconds: u32,
}

impl MediaUsage {
    /// 归一到指定日期：日期不同即清零（跨日自动重置，无需定时器）。
    pub fn rolled_to(&self, today: &str) -> Self {
        if self.day == today {
            self.clone()
        } else {
            Self {
                day: today.to_string(),
                calls: 0,
                images: 0,
                video_seconds: 0,
            }
        }
    }
}

/// 发起前预算校验。超限的文案必须带**剩余额度**（验收 C7 的「并给出剩余额度」）。
pub fn check_budget(
    budget: &MediaBudget,
    usage: &MediaUsage,
    capability: MediaCapability,
    images: u32,
    video_secs: u32,
) -> Result<(), MediaError> {
    if budget.max_calls_per_day > 0 && usage.calls >= budget.max_calls_per_day {
        return Err(budget_error(format!(
            "今日生成次数已用尽（{}/{}）。预算上限可在设置里调整。",
            usage.calls, budget.max_calls_per_day
        )));
    }
    if budget.max_images_per_call > 0 && images > budget.max_images_per_call {
        return Err(budget_error(format!(
            "单次最多 {images} 张受限为 {} 张，请把数量改小或调高设置里的单次上限。",
            budget.max_images_per_call
        )));
    }
    if capability.is_video() && budget.max_video_seconds_per_day > 0 {
        let after = usage.video_seconds.saturating_add(video_secs);
        if after > budget.max_video_seconds_per_day {
            let left = budget
                .max_video_seconds_per_day
                .saturating_sub(usage.video_seconds);
            return Err(budget_error(format!(
                "今日视频额度剩 {left} 秒，本次需要 {video_secs} 秒。请缩短时长或调高设置里的当日上限。"
            )));
        }
    }
    Ok(())
}

fn budget_error(msg: String) -> MediaError {
    MediaError::new(MediaErrorKind::Budget, msg)
}

// ───────────────────────────── 预设 ─────────────────────────────

/// 预设 = **可复制的空白配置**，不是生效配置。
/// 设计稿 §4.4.2 说「对齐 KnownProvider::from_id 的既有做法」，但注意：那个枚举是
/// 六个不带任何数据的 unit variant（provider.rs:8-28），base_url 实际硬编码在前端
/// （AiProviderSettings.vue:35-36）。所以**本结构是本仓库第一个「带 base_url 的预设」**，
/// 没有可直接复用的先例 —— 也因此它必须自己把「不带 key」写成类型约束。
#[derive(Clone, Copy, Debug)]
pub struct MediaPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
    pub image_base_url: &'static str,
    /// 建议模型（第一个是默认值）。**已实测存在的 id 才放这里。**
    pub image_models: &'static [&'static str],
    pub video_base_url: &'static str,
    pub video_models: &'static [&'static str],
}

pub const MEDIA_PRESETS: &[MediaPreset] = &[MediaPreset {
    id: "agnes",
    label: "Agnes AI",
    kind: "agnes",
    image_base_url: "https://apihub.agnes-ai.com/v1",
    // 2026-09-24 `GET /v1/models` 实测存在的 id（修订稿 V1）
    image_models: &[
        "agnes-image-2.5-flash",
        "agnes-image-2.1-flash",
        "agnes-image-2.0-flash",
    ],
    video_base_url: "https://apihub.agnes-ai.com/v1",
    video_models: &[
        "agnes-video-2.5-flash",
        "agnes-video-2.5",
        "agnes-video-v2.0",
    ],
}];

pub fn preset_by_id(id: &str) -> Option<&'static MediaPreset> {
    let id = id.trim();
    MEDIA_PRESETS.iter().find(|p| p.id == id)
}

impl MediaPreset {
    /// 该组第一个建议模型（用户留空 model 时的兜底，验收 A7）
    pub fn suggested_model(self, group: MediaGroup) -> Option<&'static str> {
        let models: &'static [&'static str] = match group {
            MediaGroup::Image => self.image_models,
            MediaGroup::Video => self.video_models,
        };
        models.first().copied()
    }

    /// 选预设 → 得到一组**空白可编辑配置**。
    /// A8 的可判定形态就在这里：`base_url` 预填、`model` 预填建议值、
    /// `enabled=false`，而 MediaGroupConfig **在类型上就没有 key 字段**。
    pub fn group_config(self, group: MediaGroup) -> MediaGroupConfig {
        let base = match group {
            MediaGroup::Image => self.image_base_url,
            MediaGroup::Video => self.video_base_url,
        };
        MediaGroupConfig {
            base_url: base.to_string(),
            model: self.suggested_model(group).map(str::to_string),
            kind: Some(self.kind.to_string()),
            preset_id: Some(self.id.to_string()),
            poll_url_template: None,
            result_path: None,
            enabled: false,
            budget: MediaBudget::default(),
        }
    }
}

/// 解析出的实际端点（含密钥，**只存在于 Rust 内存**）。
#[derive(Clone, Debug)]
pub struct ResolvedEndpoint {
    pub spec: &'static AdapterSpec,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub poll_url_template: Option<String>,
    pub result_path: Option<String>,
}

impl ResolvedEndpoint {
    /// 该端点生效的轮询模板（覆盖优先于 spec 默认）
    pub fn poll_url(&self, id: &str, model: &str) -> Option<String> {
        match &self.poll_url_template {
            Some(tpl) => Some(self.spec.render_template(tpl, &self.base_url, id, model)),
            None => self.spec.poll_url(&self.base_url, id, model),
        }
    }
}

impl MediaGroupConfig {
    /// 把配置 + 预设建议 + 密钥解析成可发起请求的端点。
    ///
    /// **本函数零网络请求**（验收 A7/A6′/§9.1-10 的可判定形态）：所有缺失都在这里
    /// 变成中文错误，调用方拿到 Err 就不该再碰 HTTP。
    /// `api_key` 由调用方从 keyring 取来传入 —— 保持本函数是纯函数，便于表驱动测试。
    pub fn resolve(
        &self,
        preset: Option<&MediaPreset>,
        group: MediaGroup,
        api_key: Option<&str>,
    ) -> Result<ResolvedEndpoint, MediaError> {
        let base_url = self.base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            let which = match group {
                MediaGroup::Image => "图像生成",
                MediaGroup::Video => "视频生成",
            };
            return Err(MediaError::not_configured(format!(
                "尚未填写{which}的服务地址（base_url）。在设置的「媒体生成」里填，或先选一个预设。"
            )));
        }
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            // 少了这条，`apihub.agnes-ai.com/v1` 会以 reqwest 构造错误的形式报成
            // 「请求供应商失败」，用户看不出是自己填错了
            return Err(MediaError::not_configured(format!(
                "媒体服务地址需要以 http:// 或 https:// 开头，当前是「{base_url}」"
            )));
        }

        let kind = self.kind.as_deref().unwrap_or("").trim();
        let spec = if kind.is_empty() {
            &super::spec::OPENAI_COMPAT
        } else {
            super::spec::spec_by_id(kind).ok_or_else(|| {
                MediaError::not_configured(format!(
                    "未知的媒体协议类型「{kind}」。可选：{}",
                    ALL_SPECS
                        .iter()
                        .map(|s| s.id)
                        .collect::<Vec<_>>()
                        .join(" / ")
                ))
            })?
        };

        // model 解析顺序（A7）：用户填的 → 该组的预设建议值 → 报错
        let model = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| {
                preset
                    .and_then(|p| p.suggested_model(group))
                    .map(str::to_string)
            })
            .ok_or_else(|| {
                MediaError::not_configured("请填写生成模型名（该预设没有可用的建议模型）。")
            })?;

        let api_key = api_key
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                MediaError::not_configured(
                "尚未保存该组的 API Key。请在设置的「媒体生成」里填写（密钥只存在系统密钥链）。",
            )
            })?;

        Ok(ResolvedEndpoint {
            spec,
            base_url,
            api_key: api_key.to_string(),
            model,
            poll_url_template: self
                .poll_url_template
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string),
            result_path: self
                .result_path
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string),
        })
    }
}

// ─────────────── ConfigManager 扩展（读写 + 密钥 + 前端视图） ───────────────
//
// 用**同 crate 内的 inherent impl** 而不是往 config.rs 里加方法：媒体配置的逻辑
// 全部留在 media 模块，`config.rs`（1300+ 行，已承载 provider/IM/MCP/TTS 配置）
// 不再长出新分支。

/// 前端可见的一组配置（**永不带密钥**，只带 `api_key_exists` 布尔位）。
///
/// 为什么要一个新的视图类型而不是直接序列化 `MediaGroupConfig`：后者结构上就
/// 没有密钥字段，前端要区分「没填」与「填了但不回显」必须靠显式布尔位 —— 这正是
/// `config.rs:29` `ProviderInfo::api_key_exists` 在 providers 链路上已用的范式
/// （掩码哨兵见 `AiProviderSettings.vue:32`）。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaGroupView {
    pub base_url: String,
    pub model: Option<String>,
    pub kind: Option<String>,
    pub preset_id: Option<String>,
    pub enabled: bool,
    pub api_key_exists: bool,
    pub budget: MediaBudget,
}

/// 前端可写的那部分（无 `apiKeyExists` —— 写密钥是独立命令）。
/// `Serialize` 是必需的：`FrontendCmd` 整体 derive 了双向 serde，ACL 的 wire 快照测试
/// 会把每个命令变体序列化一遍。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaGroupPatch {
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub budget: MediaBudget,
}

/// 设置页预设项（把 `MediaPreset` 摊平给前端渲染下拉）。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPresetView {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
    pub image_base_url: &'static str,
    pub image_models: &'static [&'static str],
    pub video_base_url: &'static str,
    pub video_models: &'static [&'static str],
}

impl<R: tauri::Runtime> crate::config::ConfigManager<R> {
    pub fn media_group(&self, group: MediaGroup) -> MediaGroupConfig {
        self.get(group.config_key()).unwrap_or_default()
    }

    /// 写一组配置。**刻意不接受任何密钥**：patch 类型里没有该字段，
    /// 密钥只能经 `set_media_api_key` 进 keyring。
    pub fn set_media_group(
        &self,
        group: MediaGroup,
        patch: MediaGroupPatch,
    ) -> Result<(), crate::error::AppError> {
        let previous = self.media_group(group);
        let next = MediaGroupConfig {
            base_url: patch.base_url.trim().trim_end_matches('/').to_string(),
            model: patch
                .model
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            kind: patch
                .kind
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
            preset_id: patch.preset_id,
            // 高级项不在 patch 里 → 保留既有值，避免设置页保存时静默清掉用户手填模板
            poll_url_template: previous.poll_url_template,
            result_path: previous.result_path,
            enabled: patch.enabled,
            budget: patch.budget,
        };
        self.set(group.config_key(), next)
    }

    pub fn media_group_view(&self, group: MediaGroup) -> MediaGroupView {
        let cfg = self.media_group(group);
        MediaGroupView {
            api_key_exists: self.media_api_key_exists(group),
            base_url: cfg.base_url,
            model: cfg.model,
            kind: cfg.kind,
            preset_id: cfg.preset_id,
            enabled: cfg.enabled,
            budget: cfg.budget,
        }
    }

    pub fn media_presets() -> Vec<MediaPresetView> {
        MEDIA_PRESETS
            .iter()
            .map(|p| MediaPresetView {
                id: p.id,
                label: p.label,
                kind: p.kind,
                image_base_url: p.image_base_url,
                image_models: p.image_models,
                video_base_url: p.video_base_url,
                video_models: p.video_models,
            })
            .collect()
    }

    /// 密钥只进 keyring，空串 = 删除。写后读回校验（与 `set_provider_api_key` 同理）：
    /// Windows Credential Manager 可能「写成功但读不回」，不校验就会让用户以为配好了、
    /// 然后在真正生成时才失败。
    pub fn set_media_api_key(
        &self,
        group: MediaGroup,
        api_key: &str,
    ) -> Result<Option<String>, crate::error::AppError> {
        let account = group.keyring_account();
        let api_key = api_key.trim();
        if api_key.is_empty() {
            // Some(文案) = 撤销没能完全证实（本文件没有 app 句柄，留痕由 rpc.rs 那层做）
            return crate::keyring::KeychainManager::delete_api_key(account)
                .map(|rev| rev.warning().map(str::to_string));
        }
        crate::keyring::KeychainManager::set_api_key(account, api_key)?;
        match crate::keyring::KeychainManager::get_api_key(account) {
            Ok(Some(readback)) if readback == api_key => Ok(None),
            Ok(_) => {
                // 补偿删除的失败必须留在错误里：本文件没有 app 句柄可走 emit_log，
                // 而"旧凭据没清掉"是用户需要知道的事实（写失败 + 删失败 = 旧 key 还在）。
                let residue = match crate::keyring::KeychainManager::delete_api_key(account) {
                    Err(de) => format!("；旧凭据亦未清除（{de}）"),
                    // ⚠️ 旧写法 `.err().map(..)` 只看 Err ⇒ `Ok(Unverified)` 与 `Ok(Verified)`
                    // 在这里长同一个样，等于把第三值吞回两值（评审批次 87 的 B2）。
                    Ok(rev) => rev
                        .warning()
                        .map(|w| format!("；且未能完全确认已清除（{w}）"))
                        .unwrap_or_default(),
                };
                Err(crate::error::AppError::Config(format!(
                    "媒体 API Key 写入校验失败（读回不一致），凭据未保存{residue}"
                )))
            }
            Err(e) => {
                let residue = match crate::keyring::KeychainManager::delete_api_key(account) {
                    Err(de) => format!("；旧凭据亦未清除（{de}）"),
                    // ⚠️ 旧写法 `.err().map(..)` 只看 Err ⇒ `Ok(Unverified)` 与 `Ok(Verified)`
                    // 在这里长同一个样，等于把第三值吞回两值（评审批次 87 的 B2）。
                    Ok(rev) => rev
                        .warning()
                        .map(|w| format!("；且未能完全确认已清除（{w}）"))
                        .unwrap_or_default(),
                };
                Err(crate::error::AppError::Config(format!(
                    "媒体 API Key 写入后无法读回（keyring 可能不可用）: {e}{residue}"
                )))
            }
        }
    }

    pub fn media_api_key(&self, group: MediaGroup) -> Option<String> {
        crate::keyring::KeychainManager::get_api_key(group.keyring_account())
            .ok()
            .flatten()
            .filter(|k| !k.trim().is_empty())
    }

    fn media_api_key_exists(&self, group: MediaGroup) -> bool {
        self.media_api_key(group).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agnes_preset() -> &'static MediaPreset {
        preset_by_id("agnes").expect("Agnes 必须在预设列表里")
    }

    /// A8：选预设**只**预填 base_url 与建议模型。
    /// key 不在结构里（编译期保证），enabled 必须 false（不自动生效）。
    #[test]
    fn applying_a_preset_never_carries_a_key_and_never_activates() {
        let cfg = agnes_preset().group_config(MediaGroup::Image);
        assert_eq!(cfg.base_url, "https://apihub.agnes-ai.com/v1");
        assert_eq!(cfg.model.as_deref(), Some("agnes-image-2.5-flash"));
        assert_eq!(cfg.kind.as_deref(), Some("agnes"));
        assert_eq!(cfg.preset_id.as_deref(), Some("agnes"));
        assert!(!cfg.enabled, "选预设不得自动生效");
        // 类型层面就没有字段可写：这条断言防的是**以后有人给 MediaGroupConfig 加 api_key**
        let json = serde_json::to_value(&cfg).unwrap();
        for k in ["apiKey", "api_key", "key", "token", "secret"] {
            assert!(json.get(k).is_none(), "序列化产物不得出现 {k}");
        }
    }

    #[test]
    fn preset_lists_only_model_ids_that_exist_on_the_vendor() {
        // 修订稿 V1 一手清单：这六个 id 都在 GET /v1/models 里出现过
        let known = [
            "agnes-image-2.0-flash",
            "agnes-image-2.1-flash",
            "agnes-image-2.5-flash",
            "agnes-video-2.5",
            "agnes-video-2.5-flash",
            "agnes-video-v2.0",
        ];
        let p = agnes_preset();
        for m in p.image_models.iter().chain(p.video_models.iter()) {
            assert!(known.contains(m), "预设里的模型 {m} 未在一手清单中核实过");
        }
    }

    #[test]
    fn video_group_uses_video_models() {
        let cfg = agnes_preset().group_config(MediaGroup::Video);
        assert_eq!(cfg.model.as_deref(), Some("agnes-video-2.5-flash"));
    }

    /// 回归：视频组必须拿视频模型。曾经的 bug 是兜底建议不分组，
    /// 于是「视频生成」会被自动填上一个图像模型名。
    #[test]
    fn video_group_resolution_suggests_a_video_model_not_an_image_one() {
        let p = agnes_preset();
        let base = MediaGroupConfig {
            base_url: "https://apihub.agnes-ai.com/v1".into(),
            kind: Some("agnes".into()),
            ..Default::default()
        };
        assert_eq!(
            base.resolve(Some(p), MediaGroup::Video, Some("k"))
                .unwrap()
                .model,
            "agnes-video-2.5-flash"
        );
        assert_eq!(
            base.resolve(Some(p), MediaGroup::Image, Some("k"))
                .unwrap()
                .model,
            "agnes-image-2.5-flash"
        );
    }

    #[test]
    fn unknown_presets_are_not_silently_accepted() {
        assert!(preset_by_id("openai").is_none());
        assert!(preset_by_id("  ").is_none());
        // 后续加预设时这里会红，提醒同步 §9.2 的「换供应商只需改配置」验收
        assert_eq!(MEDIA_PRESETS.len(), 1);
    }

    /// A7 的可判定形态：只填 base_url + key（model 留空）→ 自动采用预设建议值。
    #[test]
    fn model_resolution_order_is_user_then_preset_then_error() {
        let p = agnes_preset();
        let base = MediaGroupConfig {
            base_url: "https://apihub.agnes-ai.com/v1".into(),
            kind: Some("agnes".into()),
            ..Default::default()
        };
        // 1) 用户填了 → 用用户的
        let mut with_model = base.clone();
        with_model.model = Some("my-own-model".into());
        let r = with_model
            .resolve(Some(p), MediaGroup::Image, Some("k"))
            .unwrap();
        assert_eq!(r.model, "my-own-model");
        // 2) 用户留空 + 预设建议 → 用建议值
        let r = base.resolve(Some(p), MediaGroup::Image, Some("k")).unwrap();
        assert_eq!(r.model, "agnes-image-2.5-flash");
        // 3) 用户留空 + 无预设 → **明确提示填模型**，而不是盲发
        let e = base
            .resolve(None, MediaGroup::Image, Some("k"))
            .unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::NotConfigured);
        assert!(e.message.contains("模型"), "文案要指向可操作动作: {e}");
    }

    #[test]
    fn missing_base_url_or_key_are_reported_as_not_configured() {
        let p = agnes_preset();
        let cfg = MediaGroupConfig {
            model: Some("m".into()),
            ..Default::default()
        };
        let e = cfg
            .resolve(Some(p), MediaGroup::Image, Some("k"))
            .unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::NotConfigured);
        assert!(
            e.message.contains("base_url") || e.message.contains("媒体服务地址"),
            "{e}"
        );

        let with_base = MediaGroupConfig {
            base_url: "https://x.test/v1".into(),
            model: Some("m".into()),
            ..Default::default()
        };
        // key 缺失 / 空串 / 全空白 三种都算没配
        for k in [None, Some(""), Some("   ")] {
            let e = with_base.resolve(None, MediaGroup::Image, k).unwrap_err();
            assert_eq!(e.kind, MediaErrorKind::NotConfigured, "{k:?}");
            assert!(e.message.contains("API Key"), "{e}");
        }
    }

    #[test]
    fn schemeless_base_url_is_caught_locally_not_as_a_transport_error() {
        // 少了这条，用户填 `apihub.agnes-ai.com/v1` 会得到「请求供应商失败」，
        // 看不出是自己漏了协议头
        let cfg = MediaGroupConfig {
            base_url: "apihub.agnes-ai.com/v1".into(),
            model: Some("m".into()),
            ..Default::default()
        };
        let e = cfg.resolve(None, MediaGroup::Image, Some("k")).unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::NotConfigured);
        assert!(e.message.contains("http"), "{e}");
    }

    #[test]
    fn unknown_protocol_kind_lists_the_choices() {
        let cfg = MediaGroupConfig {
            base_url: "https://x.test/v1".into(),
            model: Some("m".into()),
            kind: Some("dashscope_native".into()),
            ..Default::default()
        };
        let e = cfg.resolve(None, MediaGroup::Image, Some("k")).unwrap_err();
        assert!(e.message.contains("openai_compat"), "要列出可选协议: {e}");
        assert!(e.message.contains("agnes"));
    }

    #[test]
    fn trailing_slash_and_whitespace_are_normalized() {
        let cfg = MediaGroupConfig {
            base_url: "  https://x.test/v1/  ".into(),
            model: Some("  m  ".into()),
            kind: Some(" agnes ".into()),
            ..Default::default()
        };
        let r = cfg.resolve(None, MediaGroup::Image, Some("  k  ")).unwrap();
        assert_eq!(r.base_url, "https://x.test/v1");
        assert_eq!(r.model, "m");
        assert_eq!(r.api_key, "k");
        assert_eq!(r.spec.id, "agnes");
    }

    /// 高级项必须真能覆盖 spec —— 否则「换供应商 = 改配置」在非标轮询上就是空话（A14）。
    #[test]
    fn config_can_override_the_poll_template() {
        let cfg = MediaGroupConfig {
            base_url: "https://apihub.agnes-ai.com/v1".into(),
            model: Some("agnes-video-2.5-flash".into()),
            kind: Some("openai_compat".into()), // 标准 spec 的模板是 {base}/videos/{id}
            poll_url_template: Some("{root}/custom?vid={id}".into()),
            ..Default::default()
        };
        let r = cfg.resolve(None, MediaGroup::Image, Some("k")).unwrap();
        assert_eq!(
            r.poll_url("vid_9", "m").as_deref(),
            Some("https://apihub.agnes-ai.com/custom?vid=vid_9")
        );
        // 无覆盖时走 spec 默认
        let cfg2 = MediaGroupConfig {
            base_url: "https://api.openai.com/v1".into(),
            model: Some("sora-2".into()),
            ..Default::default()
        };
        let r2 = cfg2.resolve(None, MediaGroup::Image, Some("k")).unwrap();
        assert_eq!(
            r2.poll_url("vid_9", "m").as_deref(),
            Some("https://api.openai.com/v1/videos/vid_9")
        );
    }

    #[test]
    fn keyring_accounts_cannot_collide_with_chat_provider_ids() {
        // provider id 是用户可填的自由文本，但绝不会含冒号；带冒号的账号名
        // 结构上避开了 config.rs:503-526 那条按 p.id 读 keyring 的路径
        assert!(MediaGroup::Image.keyring_account().contains(':'));
        assert!(MediaGroup::Video.keyring_account().contains(':'));
        assert_ne!(
            MediaGroup::Image.keyring_account(),
            MediaGroup::Video.keyring_account()
        );
    }

    // ── 预算闸（C7/C10）──

    #[test]
    fn budget_default_is_unlimited_and_blocks_nothing() {
        let b = MediaBudget::default();
        let u = MediaUsage::default();
        for cap in [MediaCapability::TextToImage, MediaCapability::TextToVideo] {
            assert!(
                check_budget(&b, &u, cap, 999, 9999).is_ok(),
                "{cap} 默认必须全放行"
            );
        }
    }

    #[test]
    fn call_limit_fires_on_the_dot_not_a_call_early() {
        let b = MediaBudget {
            max_calls_per_day: 3,
            ..Default::default()
        };
        // 已用 2 次 → 第 3 次仍允许
        assert!(check_budget(
            &b,
            &MediaUsage {
                day: "d".into(),
                calls: 2,
                images: 0,
                video_seconds: 0
            },
            MediaCapability::TextToImage,
            1,
            0
        )
        .is_ok());
        // 已用 3 次 → 拦截，且文案给额度
        let e = check_budget(
            &b,
            &MediaUsage {
                day: "d".into(),
                calls: 3,
                images: 0,
                video_seconds: 0,
            },
            MediaCapability::TextToImage,
            1,
            0,
        )
        .unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::Budget);
        assert!(e.message.contains("3/3"), "{e}");
    }

    #[test]
    fn per_call_image_cap_is_inclusive() {
        let b = MediaBudget {
            max_images_per_call: 4,
            ..Default::default()
        };
        assert!(check_budget(
            &b,
            &MediaUsage::default(),
            MediaCapability::TextToImage,
            4,
            0
        )
        .is_ok());
        let e = check_budget(
            &b,
            &MediaUsage::default(),
            MediaCapability::TextToImage,
            5,
            0,
        )
        .unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::Budget);
    }

    #[test]
    fn video_seconds_accumulate_and_report_remaining() {
        let b = MediaBudget {
            max_video_seconds_per_day: 20,
            ..Default::default()
        };
        let used = MediaUsage {
            day: "d".into(),
            calls: 0,
            images: 0,
            video_seconds: 12,
        };
        assert!(
            check_budget(&b, &used, MediaCapability::TextToVideo, 0, 8).is_ok(),
            "刚好到 20 必须放行"
        );
        let e = check_budget(&b, &used, MediaCapability::TextToVideo, 0, 9).unwrap_err();
        assert!(e.message.contains("剩 8 秒"), "要说清剩余额度: {e}");
        // 图像调用不得吃视频额度
        assert!(check_budget(&b, &used, MediaCapability::TextToImage, 1, 0).is_ok());
    }

    #[test]
    fn usage_resets_automatically_on_a_new_day() {
        let used = MediaUsage {
            day: "2026-09-24".into(),
            calls: 9,
            images: 9,
            video_seconds: 9,
        };
        let today = used.rolled_to("2026-09-25");
        assert_eq!(
            today,
            MediaUsage {
                day: "2026-09-25".into(),
                ..Default::default()
            }
        );
        // 同一天必须原样保留，否则限额形同虚设
        assert_eq!(used.rolled_to("2026-09-24").calls, 9);
    }
}
