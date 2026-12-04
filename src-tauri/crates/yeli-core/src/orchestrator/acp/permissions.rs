// src-tauri/src/orchestrator/acp/permissions.rs
// 所属层级：L3 Agent 核心层
// 职责：权限决策（auto-approve）+ 文件读写路径校验（读禁路径 / 写在工作区内且禁路径）
// 对应规则：限制.md #73（文件头注释）、#11（fs 精确到目录白名单）、#35（Confirm 级 → DEVIATION）

use std::path::{Path, PathBuf};

use super::types::{
    PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse,
};

/// 生产两种模式（跟随全局写确认开关）+ 仅测试的 RejectAll。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalMode {
    /// 跟随全局 `tools.confirmWrites=false`（**默认**）：与历史行为完全一致——适配器问什么权限都批准 ✓
    AutoApprove,
    /// 跟随全局 `tools.confirmWrites=true`（**含 ConfigManager 降级态**，见
    /// `tools::resolve_confirm_writes` 的 fail-closed 口径）：**弹窗问用户**，
    /// 30s 超时 fail-closed 拒绝。无 asker 注入时一律 `Cancelled`（**绝不退回 auto-approve**）。
    AskUser,
    /// 仅测试注入；不暴露给 IPC、配置或生产调用方。
    #[cfg(test)]
    RejectAll,
}

/// ACP 权限请求的**用户裁决契约**：`AcpClient` 不持有 `AppHandle`，故把"问用户"这一步
/// 交回持有 app 的调用方（生产实现见 `process_manager::ConfirmPopupPermissionAsker`）。
///
/// 之所以用回调而不是让 client 自己 emit：client 是纯协议层（无 UI/无应用状态），
/// 且同一份策略要能在测试里换成桩（`PermissionAsker` 的实现即替换点）。
#[async_trait::async_trait]
pub trait PermissionAsker: Send + Sync {
    /// 问用户是否批准该权限请求；`true` = 批准。
    /// `tool_call_id` 来自 ACP 请求（`req.toolCall.toolCallId`），用作弹窗与等待器的键。
    async fn ask(&self, tool_call_id: &str, title: &str) -> bool;
}

/// AskUser 模式的统一裁决入口（`AcpClient` 的**唯一调用点**）。
///
/// - 非 AskUser 模式 → 走既有同步策略（AutoApprove / RejectAll）；
/// - AskUser 且有 asker → 问用户，按结果选 `allow_*` / `reject_*` 选项；
/// - AskUser 但**无 asker** → `Cancelled`（**fail-closed**：绝不静默放行）。
pub(crate) async fn resolve_permission(
    policy: &PermissionPolicy,
    asker: Option<&std::sync::Arc<dyn PermissionAsker>>,
    req: &RequestPermissionRequest,
) -> RequestPermissionResponse {
    if policy.mode != ApprovalMode::AskUser {
        return policy.approve_permission(req);
    }
    let Some(asker) = asker else {
        eprintln!("[yeli][acp] AskUser 模式但未注入 asker → fail-closed 取消该权限请求");
        return RequestPermissionResponse {
            outcome: RequestPermissionOutcome::Cancelled,
        };
    };
    let title = req.toolCall.title.clone().unwrap_or_default();
    let approved = asker.ask(&req.toolCall.toolCallId, &title).await;
    pick_option(req, approved)
}

/// 按裁决结果选协议选项：批准 → 第一个 `allow_*`；拒绝 → 第一个 `reject_*`；都没有 → `Cancelled`。
/// （协议要求必须回一个**已存在**的 optionId——不能自造。）
fn pick_option(req: &RequestPermissionRequest, approved: bool) -> RequestPermissionResponse {
    let wanted = |k: &PermissionOptionKind| {
        if approved {
            matches!(
                k,
                PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
            )
        } else {
            matches!(
                k,
                PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
            )
        }
    };
    if let Some(opt) = req.options.iter().find(|o| wanted(&o.kind)) {
        return RequestPermissionResponse {
            outcome: RequestPermissionOutcome::Selected {
                optionId: opt.optionId.clone(),
            },
        };
    }
    eprintln!(
        "[yeli][acp] 权限请求缺少 {} 选项（共 {} 个），返回 cancelled",
        if approved { "allow_*" } else { "reject_*" },
        req.options.len()
    );
    RequestPermissionResponse {
        outcome: RequestPermissionOutcome::Cancelled,
    }
}

/// 权限策略：由 ProcessManager 在 launch 时组装，交给 AcpClient 使用。
#[derive(Debug, Clone)]
pub struct PermissionPolicy {
    /// 禁止读写的路径（命中即拒绝）。
    pub forbidden_paths: Vec<PathBuf>,
    /// 工作区根目录（写路径必须落在其内）。
    pub workspace_root: PathBuf,
    pub mode: ApprovalMode,
}

impl PermissionPolicy {
    pub fn allows_file_access(&self) -> bool {
        match self.mode {
            // 文件读写通道照常可用——工作区边界由 check_read_path / check_write_path 独立强制，
            // 与"要不要问用户"这一轴无关。
            ApprovalMode::AutoApprove | ApprovalMode::AskUser => true,
            #[cfg(test)]
            ApprovalMode::RejectAll => false,
        }
    }

    /// **同步**裁决（AutoApprove / RejectAll）。AskUser 必须走 `resolve_permission`（async + asker）。
    ///
    /// DEVIATION(R3.3.2): AutoApprove 模式跳过前端确认气泡（`tools.confirmWrites=false` 的
    /// 历史行为）。缓解：仅在白名单 agent + 用户显式选择 auto 时启用；被禁路径由
    /// check_read_path / check_write_path 拦截；操作明细仍通过 session/update 流给前端展示。
    pub fn approve_permission(&self, req: &RequestPermissionRequest) -> RequestPermissionResponse {
        match self.mode {
            ApprovalMode::AutoApprove => pick_option(req, true),
            // 同步路径无法问用户 → **fail-closed 取消**（绝不静默放行）。
            // 客户端在 AskUser 下调用的是 resolve_permission（带 asker）；走到这里说明未注入 asker。
            ApprovalMode::AskUser => RequestPermissionResponse {
                outcome: RequestPermissionOutcome::Cancelled,
            },
            #[cfg(test)]
            ApprovalMode::RejectAll => pick_option(req, false),
        }
    }

    /// 校验读路径：规范化（解析 .. / .）后必须落在工作区根内，且不在 forbidden_paths 内。
    /// L4-9: 读路径收窄到工作区内 —— 此前只查 forbidden_paths，AutoApprove 下允许读任意
    /// 绝对路径 = 全盘可读（含 .env / 私钥 / 应用自身 secrets）。工作区外读取需显式授权，
    /// 当前无此机制，故拒绝。相对路径解析到工作区根下，与 check_write_path 语义一致。
    pub fn check_read_path(&self, path: &str) -> Result<(), String> {
        if !self.allows_file_access() {
            return Err("test policy denies all file access".into());
        }
        let p = Path::new(path);
        let absolute = if p.is_absolute() {
            normalize_path(p)
        } else {
            normalize_path(&self.workspace_root.join(p))
        };
        if absolute.strip_prefix(&self.workspace_root).is_err() {
            return Err(format!("读取路径在工作区之外: {path}"));
        }
        for forbidden in &self.forbidden_paths {
            if absolute.starts_with(forbidden) {
                return Err(format!("读取路径在禁止区域内: {path}"));
            }
        }
        Ok(())
    }

    /// 校验写路径：规范化后在工作区根内，且不在 forbidden_paths 内。
    pub fn check_write_path(&self, path: &str) -> Result<(), String> {
        if !self.allows_file_access() {
            return Err("test policy denies all file access".into());
        }
        let p = Path::new(path);
        let absolute = if p.is_absolute() {
            normalize_path(p)
        } else {
            normalize_path(&self.workspace_root.join(p))
        };
        if absolute.strip_prefix(&self.workspace_root).is_err() {
            return Err(format!("写入路径在工作区之外: {path}"));
        }
        for forbidden in &self.forbidden_paths {
            if absolute.starts_with(forbidden) {
                return Err(format!("写入路径在禁止区域内: {path}"));
            }
        }
        Ok(())
    }
}

/// 路径归一化**不在此处再复刻一份**。
/// 此前本文件私有实现了一份与 `orchestrator/isolation.rs::normalize_path` 逐字同语义的
/// 副本（自述"故此处复刻一份"），后果是归一化语义有两个真相源：isolation 那份修了
/// 「无解的前导 `..` 必须保留」之后，这份若不同步改，ACP 读写门与越界检测门就会对
/// 同一个路径给出相反判定。二者本就该是同一把尺子。
use crate::orchestrator::isolation::normalize_path;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_all_never_selects_allow_and_fails_closed() {
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: std::env::temp_dir(),
            mode: ApprovalMode::RejectAll,
        };
        for options in [
            serde_json::json!([
                {"optionId":"allow","name":"Allow","kind":"allow_always"},
                {"optionId":"deny","name":"Reject","kind":"reject_once"}
            ]),
            serde_json::json!([
                {"optionId":"allow","name":"Allow","kind":"allow_once"},
                {"optionId":"deny","name":"Reject","kind":"reject_always"}
            ]),
            serde_json::json!([{ "optionId":"allow","name":"Reject misleading label","kind":"allow_once" }]),
            serde_json::json!([{ "optionId":"unknown","name":"Reject","kind":"future_kind" }]),
            serde_json::json!([]),
        ] {
            let req: RequestPermissionRequest = serde_json::from_value(serde_json::json!({
                "sessionId":"s1", "toolCall":{"toolCallId":"tool"}, "options":options
            }))
            .unwrap();
            let has_reject = req.options.iter().any(|o| {
                matches!(
                    o.kind,
                    PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
                )
            });
            match policy.approve_permission(&req).outcome {
                RequestPermissionOutcome::Selected { optionId } => {
                    assert!(has_reject);
                    assert_eq!(optionId, "deny", "must never select an allow option");
                }
                RequestPermissionOutcome::Cancelled => assert!(!has_reject),
            }
        }
    }

    #[test]
    fn reject_all_denies_even_workspace_file_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: tmp.path().into(),
            mode: ApprovalMode::RejectAll,
        };
        for path in [
            "inside.txt".to_string(),
            tmp.path().join("inside.txt").to_string_lossy().into_owned(),
        ] {
            assert!(policy.check_read_path(&path).is_err());
            assert!(policy.check_write_path(&path).is_err());
        }
    }

    fn req_with(options: serde_json::Value) -> RequestPermissionRequest {
        serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "toolCall": {"toolCallId": "tc-1", "title": "写入工作区外的文件"},
            "options": options
        }))
        .unwrap()
    }

    fn ask_user_policy() -> PermissionPolicy {
        PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: PathBuf::from("/tmp/ws"),
            mode: ApprovalMode::AskUser,
        }
    }

    /// `AskUser` 的**同步**路径必须 fail-closed（绝不静默放行）——客户端在 AskUser 下走的是
    /// `resolve_permission`（async + asker）；走到同步路径即"未注入 asker"。
    #[test]
    fn test_ask_user_sync_path_fails_closed() {
        let resp = ask_user_policy().approve_permission(&req_with(serde_json::json!([
            {"optionId":"allow","name":"允许","kind":"allow_once"},
            {"optionId":"deny","name":"拒绝","kind":"reject_once"}
        ])));
        assert!(matches!(resp.outcome, RequestPermissionOutcome::Cancelled));
    }

    /// 无 asker 注入 → 一律 `Cancelled`（fail-closed），不得退回 auto-approve。
    #[tokio::test]
    async fn test_ask_user_without_asker_is_cancelled() {
        let req = req_with(serde_json::json!([
            {"optionId":"allow","name":"允许","kind":"allow_once"}
        ]));
        let resp = resolve_permission(&ask_user_policy(), None, &req).await;
        assert!(matches!(resp.outcome, RequestPermissionOutcome::Cancelled));
    }

    /// 有 asker：批准 → 选 `allow_*`；拒绝 → 选 `reject_*`（协议要求必须回已存在的 optionId）。
    #[tokio::test]
    async fn test_ask_user_maps_asker_decision_to_option() {
        struct StubAsker(bool);
        #[async_trait::async_trait]
        impl PermissionAsker for StubAsker {
            async fn ask(&self, _id: &str, _title: &str) -> bool {
                self.0
            }
        }
        let req = req_with(serde_json::json!([
            {"optionId":"allow-once","name":"允许一次","kind":"allow_once"},
            {"optionId":"deny-once","name":"拒绝一次","kind":"reject_once"}
        ]));
        let asker: std::sync::Arc<dyn PermissionAsker> = std::sync::Arc::new(StubAsker(true));
        match resolve_permission(&ask_user_policy(), Some(&asker), &req)
            .await
            .outcome
        {
            RequestPermissionOutcome::Selected { optionId } => assert_eq!(optionId, "allow-once"),
            other => panic!("批准应选 allow 选项，实际 {other:?}"),
        }
        let asker: std::sync::Arc<dyn PermissionAsker> = std::sync::Arc::new(StubAsker(false));
        match resolve_permission(&ask_user_policy(), Some(&asker), &req)
            .await
            .outcome
        {
            RequestPermissionOutcome::Selected { optionId } => assert_eq!(optionId, "deny-once"),
            other => panic!("拒绝应选 reject 选项，实际 {other:?}"),
        }
    }

    /// `AutoApprove` 仍然是"捡第一个 allow_*"——跟随 `confirmWrites=false` 的默认行为不变。
    #[tokio::test]
    async fn test_auto_approve_unchanged_via_resolve() {
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: PathBuf::from("/tmp/ws"),
            mode: ApprovalMode::AutoApprove,
        };
        let req = req_with(serde_json::json!([
            {"optionId":"deny","name":"拒绝","kind":"reject_once"},
            {"optionId":"allow","name":"允许一次","kind":"allow_once"}
        ]));
        // 即便注入了一个"会拒绝"的 asker，AutoApprove 也不看它（模式优先）
        struct DenyAsker;
        #[async_trait::async_trait]
        impl PermissionAsker for DenyAsker {
            async fn ask(&self, _id: &str, _title: &str) -> bool {
                false
            }
        }
        let asker: std::sync::Arc<dyn PermissionAsker> = std::sync::Arc::new(DenyAsker);
        match resolve_permission(&policy, Some(&asker), &req)
            .await
            .outcome
        {
            RequestPermissionOutcome::Selected { optionId } => assert_eq!(optionId, "allow"),
            other => panic!("AutoApprove 应选 allow，实际 {other:?}"),
        }
    }

    #[test]
    fn test_normalize_path_resolves_dotdot() {
        let base = std::env::current_dir().unwrap();
        let p = base.join("a").join("..").join("b");
        let normalized = normalize_path(&p);
        assert_eq!(normalized, base.join("b"));
    }

    #[test]
    fn test_approve_permission_picks_first_allow() {
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: PathBuf::from("/tmp/ws"),
            mode: ApprovalMode::AutoApprove,
        };
        let req = RequestPermissionRequest {
            sessionId: "s1".into(),
            toolCall: crate::orchestrator::acp::types::ToolCallUpdate {
                toolCallId: "tc1".into(),
                kind: None,
                status: None,
                title: None,
                content: None,
                locations: None,
                rawInput: None,
                rawOutput: None,
            },
            options: vec![
                crate::orchestrator::acp::types::PermissionOption {
                    optionId: "reject".into(),
                    name: "拒绝一次".into(),
                    kind: PermissionOptionKind::RejectOnce,
                },
                crate::orchestrator::acp::types::PermissionOption {
                    optionId: "once".into(),
                    name: "允许一次".into(),
                    kind: PermissionOptionKind::AllowOnce,
                },
            ],
        };
        let resp = policy.approve_permission(&req);
        match resp.outcome {
            RequestPermissionOutcome::Selected { optionId } => assert_eq!(optionId, "once"),
            RequestPermissionOutcome::Cancelled => panic!("应选中 allow 选项"),
        }
    }

    #[test]
    fn test_approve_permission_cancelled_when_no_allow() {
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: PathBuf::from("/tmp/ws"),
            mode: ApprovalMode::AutoApprove,
        };
        let req = RequestPermissionRequest {
            sessionId: "s1".into(),
            toolCall: crate::orchestrator::acp::types::ToolCallUpdate {
                toolCallId: "tc1".into(),
                kind: None,
                status: None,
                title: None,
                content: None,
                locations: None,
                rawInput: None,
                rawOutput: None,
            },
            options: vec![crate::orchestrator::acp::types::PermissionOption {
                optionId: "reject".into(),
                name: "拒绝一次".into(),
                kind: PermissionOptionKind::RejectOnce,
            }],
        };
        let resp = policy.approve_permission(&req);
        assert!(matches!(resp.outcome, RequestPermissionOutcome::Cancelled));
    }

    #[test]
    fn test_check_write_path_inside_and_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let policy = PermissionPolicy {
            forbidden_paths: vec![ws.join("secrets")],
            workspace_root: ws.clone(),
            mode: ApprovalMode::AutoApprove,
        };
        // 工作区内
        assert!(policy
            .check_write_path(&ws.join("src").join("a.rs").to_string_lossy())
            .is_ok());
        // 工作区外
        let outside = std::env::temp_dir().join("yeli_outside_permissions.txt");
        assert!(policy.check_write_path(&outside.to_string_lossy()).is_err());
        // 禁止路径内
        assert!(policy
            .check_write_path(&ws.join("secrets").join("key.txt").to_string_lossy())
            .is_err());
        // 路径穿越：工作区/a/../secrets 应被规范化后识别为禁止
        let traversal = ws.join("src").join("..").join("secrets").join("x.txt");
        assert!(policy
            .check_write_path(&traversal.to_string_lossy())
            .is_err());
    }

    #[test]
    fn test_check_read_path_restricted_to_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        let policy = PermissionPolicy {
            forbidden_paths: vec![ws.join("secrets")],
            workspace_root: ws.clone(),
            mode: ApprovalMode::AutoApprove,
        };
        // 工作区内非禁路径允许
        assert!(policy
            .check_read_path(&ws.join("src").join("a.rs").to_string_lossy())
            .is_ok());
        // 工作区外读取拒绝（L4-9 收窄：AutoApprove 不再允许全盘可读）
        let outside = std::env::temp_dir().join("anywhere.txt");
        assert!(policy.check_read_path(&outside.to_string_lossy()).is_err());
        // 工作区内禁止路径拒绝
        assert!(policy
            .check_read_path(&ws.join("secrets").join("k").to_string_lossy())
            .is_err());
        // 相对路径解析到工作区根后判定
        assert!(policy.check_read_path("src/a.rs").is_ok());
        assert!(policy.check_read_path("../outside.txt").is_err());
    }
}
