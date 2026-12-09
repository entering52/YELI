// src-tauri/src/orchestrator/acp/smoke.rs
// 所属层级：L3 Agent 核心层
// 职责：阶段 E — 真实 opencode acp 互通 smoke test（默认 #[ignore]，手动运行）
// 对应规则：限制.md #67（测试覆盖）；本测试依赖本机安装 opencode，故默认忽略
//
// 用法：
//   OPENCODE_ACP_BIN="D:/software/npm/node_global/node_modules/opencode-ai/bin/opencode.exe" \
//     cargo test -p yeli --lib smoke -- --ignored --nocapture
// 不设 OPENCODE_ACP_BIN 时用注册表同款发现（find_cli：PATH / npm 全局目录，与生产一致）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::{AcpClient, ApprovalMode, ContentBlock, PermissionPolicy, SessionUpdate};

/// 真实 opencode ACP 互通：initialize → session/new → session/prompt → 收到流式文本。
/// 验证点：进程 spawn（绝对路径 / .cmd shim）、协议握手、权限 auto-approve、事件循环、stopReason。
#[test]
#[ignore = "需要本机安装 opencode 且已配置模型（阶段 E 手动验证）"]
fn smoke_real_opencode_acp() {
    let cmd = std::env::var("OPENCODE_ACP_BIN").unwrap_or_else(|_| {
        crate::orchestrator::agent_registry::find_cli("opencode")
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| "opencode".to_string())
    });

    // AcpClient 的 launch/send_prompt future 非 Send → 在 current-thread runtime 里 block_on 驱动
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => panic!("构建 current-thread runtime 失败: {e}"),
    };

    let policy = PermissionPolicy {
        forbidden_paths: vec![],
        workspace_root: PathBuf::from("."),
        mode: ApprovalMode::AutoApprove,
    };

    let result = rt.block_on(async move {
        let client = AcpClient::launch(&cmd, &["acp"], std::path::Path::new("."), policy, None)
            .await
            .map_err(|e| format!("launch 失败: {e}"))?;

        // 用 Arc<AtomicUsize>/Arc<Mutex> 共享计数与文本（闭包是 Fn，Cell/RefCell 克隆是值拷贝、不共享）
        let update_count = Arc::new(AtomicUsize::new(0));
        let text = Arc::new(Mutex::new(String::new()));
        let cancel = Arc::new(super::client::AcpCancellation::default());

        let count_sink = update_count.clone();
        let text_sink = text.clone();
        let sink = move |update: SessionUpdate| {
            count_sink.fetch_add(1, Ordering::Relaxed);
            if let SessionUpdate::AgentMessageChunk(chunk) = &update {
                if let ContentBlock::Text(t) = &chunk.content {
                    text_sink.lock().expect("test lock").push_str(&t.text);
                }
            }
            Ok(())
        };

        let prompt_result = client
            .send_prompt(
                "只回复「ok」两个字，不要做任何文件操作或工具调用".to_string(),
                None,
                sink,
                cancel,
            )
            .await
            .map_err(|e| format!("send_prompt 失败: {e}"))?;

        let _ = client.shutdown().await;
        let collected = text.lock().expect("test lock").clone();
        let n = update_count.load(Ordering::Relaxed);
        Ok::<_, String>((prompt_result, collected, n))
    });

    match result {
        Ok((resp, collected_text, n)) => {
            eprintln!("[smoke] stopReason = {:?}", resp.stopReason);
            eprintln!("[smoke] session/update 条数 = {n}");
            eprintln!(
                "[smoke] 累计 agent_message_chunk 文本 = {:?}",
                collected_text
            );
            assert!(
                n > 0,
                "预期收到至少一条 session/update（agent_message_chunk），实际 0 条"
            );
        }
        Err(e) => {
            // opencode 侧错误（如未配置模型/网络）不算客户端 bug，但测试必须显式失败并给出线索
            panic!("[smoke] ACP 互通失败: {e}（若为模型/鉴权问题，请先在 opencode 里 `opencode auth login`）");
        }
    }
}
