// turn_context — 回合级上下文快照（对应 codex core/src/session/turn_context.rs，2026-08-28）
// codex: TurnContext 持有 per-turn config + auth_manager + provider + model_info +
//   current_date/timezone，new_turn_context_from_configuration 在回合启动时一次构造
//   （build_per_turn_config → models_manager.get_model_info），采样循环（StepContext）
//   只读快照，回合内不再读全局配置。
// yeli 适配: 「config」= ProviderConfig（provider/model 三合一）+ workspace + persona；
//   「auth」= api_key 回合启动快照（前端 request 永远拿不到 key——SENSITIVE_KEY_PREFIXES
//   屏蔽；stream.rs 的 fill-in-blank 兜底保留为安全网）。
// 裁剪: ModelClientSession / websocket 预热（yeli = SHARED_LLM_CLIENT 进程级连接池，
//   无 per-turn 会话态与 sticky routing token）；environments/sandbox/extension/
//   telemetry 等 yeli 无对应系统字段。
//
// 快照语义（为何回合启动时解析而非每采样轮解析）:
//   - 回合是一个原子决策单元——回合中途切 provider / 改 persona 不应影响进行中的回合
//   - 多采样轮（steer 续跑 / mid-turn compact 后 continue）共享同一 provider 连接语义
//     （codex sticky routing 的等价约束: 回合内请求参数不变）
//   - current_date 快照（codex TurnContext.current_date）: env 块时间取回合启动时刻，
//     长回合跨时钟边界不再漂移

use tauri::Manager;

use crate::ai_chat::types::{ProviderConfig, TurnKind};
use crate::runtime::protocol::{TurnInputPayload, TurnInputRequest};
use crate::session_loop::types::TurnLimits;

/// 回合级上下文——一个回合生命周期内的 per-turn 配置快照。
/// `run_turn` 启动时经 [`TurnContext::build`] 一次构建，贯穿全部采样轮只读。
#[derive(Debug, Clone)]
pub(crate) struct TurnContext {
    /// per-turn provider 快照（base_url/model_name/api_key）。
    /// ChatRequest 分支保留前端指定的 provider（activeId 切换不偷换进行中回合的引擎），
    /// IM/Instruction 分支解析活动引擎；api_key 为空时回合启动即补全（auth 快照）。
    pub provider: ProviderConfig,
    /// 回合工作目录（env 块与相对路径解析基准）。
    pub workspace: String,
    /// 回合人格注入（persona.prompt）。
    pub persona: String,
    /// 回合 env 块（工作目录 + 快照时间；codex current_date/timezone 语义）。
    pub env_block: String,
    /// 回合限制（max_rounds / max_duration / task_wait_exempt）。
    pub limits: Option<TurnLimits>,
    /// 回合情绪输出协议开关快照（`emotion.output_prefix`，默认开）。
    /// 与 persona 同为**回合启动一次**的读取：采样循环中途不得再读全局配置。
    pub emotion_prefix_enabled: bool,
    /// 核心画像常驻块（`## 关于用户（核心画像）`）的回合快照：稳定前缀注入（人设/运行准则之后、历史之前）。
    /// `None` = 无置顶条目，或 Perception 回合（观察回合不带用户画像，与运行准则同口径）。
    /// 与 persona 同为回合启动时**读一次**：同一回合的多个采样轮字节一致，不破坏 KV 缓存。
    pub core_profile: Option<String>,
}

impl TurnContext {
    /// 从回合输入 + 全局配置构建回合快照。
    /// ChatRequest 分支: provider 取 payload 自带（key 回合启动补全），workspace 取
    /// payload.workspace_path；IM/Instruction 分支: 解析活动引擎（未配置时报错，
    /// 对应旧 build_request 内联解析的失败路径——错误面不变）。
    pub(crate) async fn build<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        request: &TurnInputRequest,
    ) -> Result<Self, String> {
        let (provider, workspace) = match &request.payload {
            TurnInputPayload::ChatRequest(front) => {
                let mut provider = front.provider.clone();
                fill_api_key(app, &mut provider);
                (provider, front.workspace_path.clone())
            }
            TurnInputPayload::ImMessage { .. } | TurnInputPayload::Instruction { .. } => {
                crate::runtime::turn::resolve_provider_and_workspace(app).await?
            }
        };
        let persona = crate::runtime::turn::resolve_persona(app);
        let env_block = crate::runtime::turn::build_env_block(&workspace);
        let profile = crate::anima::core_profile::load_selection(app).block;
        let core_profile =
            (!profile.is_empty() && request.turn_kind != TurnKind::Perception).then_some(profile);
        Ok(Self {
            provider,
            workspace,
            persona,
            env_block,
            limits: request.limits.clone(),
            emotion_prefix_enabled: crate::runtime::turn::resolve_emotion_prefix(app),
            core_profile,
        })
    }

    /// 核心画像的 system 消息（无则 `None`）。
    pub(crate) fn profile_message(&self) -> Option<crate::ai_chat::types::ChatMessage> {
        self.core_profile
            .clone()
            .map(|content| crate::ai_chat::types::ChatMessage {
                role: "system".into(),
                content,
            })
    }

    /// `<env>` 块（工作目录 + 分钟级「当前时间」）的 system 消息（空块 `None`，不发空消息）。
    ///
    /// 必须放在**历史之后的动态尾部**，不能放稳定前缀头部：OpenAI 兼容路径按字节前缀匹配缓存，
    /// 头部每分钟变一次就会把后面的人设 / 运行准则 / 核心画像 / 历史整段作废（ChatRequest 分支另用
    /// `build_time_block` 直接生成时间块放进尾部，IM / Instruction 分支用本方法）。
    pub(crate) fn env_message(&self) -> Option<crate::ai_chat::types::ChatMessage> {
        (!self.env_block.is_empty()).then(|| crate::ai_chat::types::ChatMessage {
            role: "system".into(),
            content: self.env_block.clone(),
        })
    }
}

/// api_key 回合启动补全（auth 快照）: 前端永远拿不到 key，payload 内为空时按
/// provider.id 从 ConfigManager（config + keychain）回填。ConfigManager 不可用或
/// provider 不存在时保留空值——交由 provider 层统一报「缺 api_key」错误
/// （与 stream.rs fill-in-blank 兜底同一策略，错误延迟到出站点）。
fn fill_api_key<R: tauri::Runtime>(app: &tauri::AppHandle<R>, provider: &mut ProviderConfig) {
    if !provider.api_key.is_empty() {
        return;
    }
    if let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() {
        if let Some(cfg) = cm.get_provider_by_id(&provider.id) {
            provider.api_key = cfg.api_key;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::types::{AgentMode, ChatMessage, ChatRequest, TurnKind};
    use crate::runtime::history::now_ms;
    use crate::session_loop::types::TurnSource;

    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed")
    }

    fn chat_request_payload(api_key: &str) -> TurnInputPayload {
        TurnInputPayload::ChatRequest(Box::new(ChatRequest {
            session_id: "s1".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "test".into(),
                provider: "openai".into(),
                base_url: "https://example.com/v1".into(),
                model_name: "m".into(),
                api_key: api_key.into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "D:\\ws".into(),
            temperature: None,
            round: 0,
            request_id: "r1".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            subject: String::new(),
            agent_mode: AgentMode::Full,
        }))
    }

    fn request(payload: TurnInputPayload) -> TurnInputRequest {
        TurnInputRequest {
            turn_id: "turn-test-1".into(),
            session_id: "s1".into(),
            thread_id: None,
            turn_kind: TurnKind::Normal,
            source: TurnSource::UserMessage,
            payload,
            limits: None,
            created_at_ms: now_ms(),
        }
    }

    // ChatRequest 分支快照: provider 原样保留（含非空 key），workspace 取 payload。
    #[tokio::test]
    async fn chat_request_branch_snapshots_payload_provider() {
        let app = mock_app();
        let ctx = TurnContext::build(app.handle(), &request(chat_request_payload("sk-1")))
            .await
            .unwrap();
        assert_eq!(ctx.provider.id, "p1");
        assert_eq!(ctx.provider.api_key, "sk-1");
        assert_eq!(ctx.workspace, "D:\\ws");
        assert!(ctx.env_block.contains("D:\\ws"));
    }

    // ChatRequest 分支 api_key 为空时: 无 ConfigManager（mock app 未注册）→ 保留空，
    // 不报错（错误延迟到 provider 层——与 stream.rs 兜底同一策略）。
    #[tokio::test]
    async fn chat_request_branch_empty_key_stays_empty_without_config() {
        let app = mock_app();
        let ctx = TurnContext::build(app.handle(), &request(chat_request_payload(""))).await;
        assert!(
            ctx.is_ok(),
            "ChatRequest 分支快照不应因缺 ConfigManager 失败"
        );
        assert_eq!(ctx.unwrap().provider.api_key, "");
    }
}
