// runtime 回合钩子 — 照搬 codex hook_runtime 骨架（stop / after-agent 插入点，2026-08-28）
// 对应 codex: core/src/hook_runtime.rs（run_turn_stop_hooks / run_legacy_after_agent_hook）。
// yeli 双层结构（codex 外部命令钩子引擎 → yeli 进程内 trait + 插件桥接）:
//   - 进程内 TurnHook trait + TurnHookRegistry（managed state，lib.rs setup 装配）
//   - PluginTurnHookBridge: 桥接钩子——把 turn 级事件转发进插件 hooks/call 总线
//     （plugins/manager.rs turn_stop / turn_after_agent；插件协议事件 turn.stop /
//     turn.after_agent，decision 裁决语义见 manager.rs 注释）
// 插入点与 codex turn.rs 对齐:
//   - stop hooks: 模型停笔后（!needs_follow_up）、回合收束前——可阻断结束并注入续跑提示
//     （codex: block + continuation_fragments → 记录 hook prompt 消息 → continue 采样）
//   - after-agent hooks: 回合最终收束前观察点，返回 true = 中止回合（codex abort 语义）

use std::sync::{Arc, RwLock};

use tauri::{AppHandle, Manager};

use super::protocol::TurnInputRequest;
use super::session::Session;
use crate::ai_chat::types::TurnKind;

/// stop 钩子结果（codex StopOutcome 裁剪）。
#[derive(Debug, Default, Clone)]
pub struct StopHookOutcome {
    /// 强制停止回合（codex should_stop；yeli 落到 turn 循环 break 默认路径）。
    pub should_stop: bool,
    /// 阻断回合结束（codex should_block）——须配 continuation_prompt 才生效。
    pub should_block: bool,
    /// 续跑提示（codex continuation_fragments 拼接产物；block 时 None = 忽略阻断）。
    pub continuation_prompt: Option<String>,
}

/// stop 插入点上下文（codex StopRequest 的 yeli 裁剪）。
pub struct StopHookCtx<'a> {
    pub thread_id: &'a str,
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub turn_kind: &'a TurnKind,
    /// 已处于 stop-hook 续跑中（codex stop_hook_active: 钩子据此自限防无限循环）。
    pub stop_hook_active: bool,
    /// 模型最后一条回复（codex last_assistant_message）。
    pub last_reply: &'a str,
}

/// after-agent 插入点上下文（codex HookEvent::AfterAgent 的 yeli 裁剪）。
pub struct AfterAgentHookCtx<'a> {
    pub thread_id: &'a str,
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub last_reply: &'a str,
}

/// 回合级钩子契约。默认实现全部直通（无副作用）——注册进 TurnHookRegistry 才会被调。
/// on_stop 的无限循环契约（codex 同）: stop_hook_active=true 时应返回不阻断。
#[async_trait::async_trait]
pub trait TurnHook: Send + Sync {
    /// 钩子名（日志/诊断用）。
    fn name(&self) -> &str;
    /// stop 插入点: 模型停笔后、回合收束前。
    async fn on_stop(&self, _ctx: &StopHookCtx<'_>) -> StopHookOutcome {
        StopHookOutcome::default()
    }
    /// after-agent 插入点: 回合最终收束前。返回 true = 中止回合。
    async fn on_after_agent(&self, _ctx: &AfterAgentHookCtx<'_>) -> bool {
        false
    }
}

/// 钩子注册表（默认空 = 全部直通；进程内钩子 + 插件桥接的挂载位）。
/// std RwLock: 注册低频（setup/插件装卸），读侧临界区仅 clone Vec——
/// 钩子本体 await 在锁外执行，setup 闭包可同步注册。
#[derive(Default)]
pub struct TurnHookRegistry {
    hooks: RwLock<Vec<Arc<dyn TurnHook>>>,
}

impl TurnHookRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, hook: Arc<dyn TurnHook>) {
        if let Ok(mut g) = self.hooks.write() {
            g.push(hook);
        }
    }

    pub fn hook_count(&self) -> usize {
        self.hooks.read().map(|g| g.len()).unwrap_or(0)
    }

    fn snapshot_hooks(&self) -> Vec<Arc<dyn TurnHook>> {
        self.hooks.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// stop hooks 分发（codex run_turn_stop_hooks + hooks aggregate_results）:
    /// 顺序执行全部注册钩子后聚合——should_stop = any(stop)；
    /// should_block = !should_stop && any(block 带提示)。stop 压倒 block
    /// （codex hooks/src/events/stop.rs:371-373 同序——block 只在无 stop 时生效，
    /// continuation 也仅在 block 生效时保留，否则丢弃）。turn 循环消费侧
    /// （block→continue / 默认 break）因此天然实现 stop 优先。
    pub async fn run_stop_hooks(&self, ctx: &StopHookCtx<'_>) -> StopHookOutcome {
        let hooks = self.snapshot_hooks();
        let mut merged = StopHookOutcome::default();
        for hook in hooks {
            let outcome = hook.on_stop(ctx).await;
            if outcome.should_stop {
                merged.should_stop = true;
            }
            if outcome.should_block
                && outcome.continuation_prompt.is_some()
                && merged.continuation_prompt.is_none()
            {
                merged.continuation_prompt = outcome.continuation_prompt.clone();
            }
        }
        if merged.should_stop {
            merged.should_block = false;
            merged.continuation_prompt = None;
        } else if merged.continuation_prompt.is_some() {
            merged.should_block = true;
        }
        merged
    }

    /// after-agent hooks 分发（codex run_legacy_after_agent_hook）: 任一返回 true
    /// 即中止回合。返回 Some(hook 名) = 中止方（日志/诊断用），None = 全部通过。
    pub async fn run_after_agent_hooks(&self, ctx: &AfterAgentHookCtx<'_>) -> Option<String> {
        let hooks = self.snapshot_hooks();
        for hook in hooks {
            if hook.on_after_agent(ctx).await {
                return Some(hook.name().to_string());
            }
        }
        None
    }
}

/// turn.stop 插件事件负载（codex StopCommandInput 的 yeli 裁剪:
/// session_id/turn_id/stop_hook_active/last_assistant_message + thread_id/turn_kind；
/// 去 cwd/model/permission_mode——yeli 插件协议无权限模式体系）。
pub struct TurnStopHookPayload<'a> {
    pub thread_id: &'a str,
    pub turn_id: &'a str,
    pub session_id: &'a str,
    /// camelCase wire 形式（TurnKind serde）。
    pub turn_kind: serde_json::Value,
    pub stop_hook_active: bool,
    pub last_reply: &'a str,
}

/// turn.after_agent 插件事件负载（codex HookEventAfterAgent 对齐）。
pub struct AfterAgentHookPayload<'a> {
    pub thread_id: &'a str,
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub last_reply: &'a str,
}

/// 插件总线桥接钩子（常驻注册表；经 manager 查当前订阅插件——插件启停无需
/// 操作注册表）。PluginManager 未装配（单测/降级）→ 直通。
pub struct PluginTurnHookBridge<R: tauri::Runtime> {
    app: AppHandle<R>,
}

impl<R: tauri::Runtime> PluginTurnHookBridge<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

#[async_trait::async_trait]
impl<R: tauri::Runtime> TurnHook for PluginTurnHookBridge<R> {
    fn name(&self) -> &str {
        "plugin-bridge"
    }

    async fn on_stop(&self, ctx: &StopHookCtx<'_>) -> StopHookOutcome {
        let Some(pm) = self
            .app
            .try_state::<Arc<crate::plugins::manager::PluginManager>>()
        else {
            return StopHookOutcome::default();
        };
        let payload = TurnStopHookPayload {
            thread_id: ctx.thread_id,
            turn_id: ctx.turn_id,
            session_id: ctx.session_id,
            turn_kind: serde_json::to_value(ctx.turn_kind).unwrap_or(serde_json::Value::Null),
            stop_hook_active: ctx.stop_hook_active,
            last_reply: ctx.last_reply,
        };
        let (should_stop, continuation) = pm.turn_stop(&payload).await;
        StopHookOutcome {
            should_stop,
            should_block: false,
            continuation_prompt: continuation,
        }
    }

    async fn on_after_agent(&self, ctx: &AfterAgentHookCtx<'_>) -> bool {
        let Some(pm) = self
            .app
            .try_state::<Arc<crate::plugins::manager::PluginManager>>()
        else {
            return false;
        };
        let payload = AfterAgentHookPayload {
            thread_id: ctx.thread_id,
            turn_id: ctx.turn_id,
            session_id: ctx.session_id,
            last_reply: ctx.last_reply,
        };
        pm.turn_after_agent(&payload).await.is_some()
    }
}

/// run_turn 侧 stop hooks 便捷入口（registry 未装配 = 单测/降级 → 直通）。
pub(crate) async fn run_turn_stop_hooks<R: tauri::Runtime>(
    sess: &Session,
    app: &AppHandle<R>,
    request: &TurnInputRequest,
    stop_hook_active: bool,
    last_reply: &str,
) -> StopHookOutcome {
    let Some(reg) = app.try_state::<Arc<TurnHookRegistry>>() else {
        return StopHookOutcome::default();
    };
    let ctx = StopHookCtx {
        thread_id: &sess.thread_id,
        turn_id: &request.turn_id,
        session_id: &request.session_id,
        turn_kind: &request.turn_kind,
        stop_hook_active,
        last_reply,
    };
    reg.run_stop_hooks(&ctx).await
}

/// run_turn 侧 after-agent hooks 便捷入口（registry 未装配 → None）。
/// 中止时发 error 事件（codex hook_runtime 在 FailedAbort 路径 send_event Error
/// 同语义——yeli 落 emit_log error；回合异常收束由 turn.rs 消费返回值实现）。
pub(crate) async fn run_after_agent_hooks<R: tauri::Runtime>(
    sess: &Session,
    app: &AppHandle<R>,
    request: &TurnInputRequest,
    last_reply: &str,
) -> Option<String> {
    let reg = app.try_state::<Arc<TurnHookRegistry>>()?;
    let ctx = AfterAgentHookCtx {
        thread_id: &sess.thread_id,
        turn_id: &request.turn_id,
        session_id: &request.session_id,
        last_reply,
    };
    let aborter = reg.run_after_agent_hooks(&ctx).await;
    if let Some(hook_name) = &aborter {
        crate::emit_log(
            app,
            "error",
            "Runtime",
            &format!(
                "after-agent hook '{hook_name}' 中止回合（turn_id={}）",
                request.turn_id
            ),
        );
    }
    aborter
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoopHook;

    #[async_trait::async_trait]
    impl TurnHook for NoopHook {
        fn name(&self) -> &str {
            "noop"
        }
    }

    struct BlockHook;

    #[async_trait::async_trait]
    impl TurnHook for BlockHook {
        fn name(&self) -> &str {
            "block"
        }
        async fn on_stop(&self, _ctx: &StopHookCtx<'_>) -> StopHookOutcome {
            StopHookOutcome {
                should_stop: false,
                should_block: true,
                continuation_prompt: Some("请继续完成任务".into()),
            }
        }
    }

    struct AbortHook;

    #[async_trait::async_trait]
    impl TurnHook for AbortHook {
        fn name(&self) -> &str {
            "abort"
        }
        async fn on_after_agent(&self, _ctx: &AfterAgentHookCtx<'_>) -> bool {
            true
        }
    }

    struct StopHook;

    #[async_trait::async_trait]
    impl TurnHook for StopHook {
        fn name(&self) -> &str {
            "stop"
        }
        async fn on_stop(&self, _ctx: &StopHookCtx<'_>) -> StopHookOutcome {
            StopHookOutcome {
                should_stop: true,
                ..Default::default()
            }
        }
    }

    fn stop_ctx<'a>() -> StopHookCtx<'a> {
        StopHookCtx {
            thread_id: "th-1",
            turn_id: "t-1",
            session_id: "s1",
            turn_kind: &TurnKind::Normal,
            stop_hook_active: false,
            last_reply: "回复",
        }
    }

    fn after_ctx<'a>() -> AfterAgentHookCtx<'a> {
        AfterAgentHookCtx {
            thread_id: "th-1",
            turn_id: "t-1",
            session_id: "s1",
            last_reply: "回复",
        }
    }

    #[tokio::test]
    async fn empty_registry_passes_through() {
        let reg = TurnHookRegistry::new();
        assert_eq!(reg.hook_count(), 0);
        let outcome = reg.run_stop_hooks(&stop_ctx()).await;
        assert!(!outcome.should_stop && !outcome.should_block);
        assert!(reg.run_after_agent_hooks(&after_ctx()).await.is_none());
    }

    #[tokio::test]
    async fn noop_hook_keeps_default() {
        let reg = TurnHookRegistry::new();
        reg.register(Arc::new(NoopHook));
        let outcome = reg.run_stop_hooks(&stop_ctx()).await;
        assert!(!outcome.should_block && outcome.continuation_prompt.is_none());
    }

    #[tokio::test]
    async fn block_hook_merges_first_prompt() {
        let reg = TurnHookRegistry::new();
        reg.register(Arc::new(NoopHook));
        reg.register(Arc::new(BlockHook));
        let outcome = reg.run_stop_hooks(&stop_ctx()).await;
        assert!(outcome.should_block);
        assert_eq!(
            outcome.continuation_prompt.as_deref(),
            Some("请继续完成任务")
        );
    }

    /// codex aggregate_results: stop 压倒 block——任一 stop 即收束，
    /// block 标志与 continuation prompt 全部丢弃。
    #[tokio::test]
    async fn stop_overrides_block() {
        let reg = TurnHookRegistry::new();
        reg.register(Arc::new(BlockHook));
        reg.register(Arc::new(StopHook));
        let outcome = reg.run_stop_hooks(&stop_ctx()).await;
        assert!(outcome.should_stop);
        assert!(!outcome.should_block);
        assert!(outcome.continuation_prompt.is_none());
    }

    #[tokio::test]
    async fn after_agent_abort_short_circuits() {
        let reg = TurnHookRegistry::new();
        reg.register(Arc::new(NoopHook));
        reg.register(Arc::new(AbortHook));
        assert_eq!(
            reg.run_after_agent_hooks(&after_ctx()).await.as_deref(),
            Some("abort")
        );
    }
}
