//! IPC 边界的错误留痕 —— 目标要求「在服务器端记录详细上下文，绝不静默吞掉错误」的落点。
//!
//! 病根不在这里，在 `yeli_core::error::AppError::to_payload()`：它把 `Db(rusqlite::Error)` 剥成
//! 「数据读写异常」，原因在转换那一刻就永久消失了（`src/rpc/media.rs` 里那句"不能走 to_payload"的注释
//! 就是前人撞墙后绕过的证据）。`ErrorPayload::detail` 把原因带过边界，本模块负责在边界上落一次。
//!
//! wire 契约不变：`detail` 是 `#[serde(skip)]`，前端拿到的仍是脱敏三件套（R2.2.3）。

use serde_json::Value;
use tauri::AppHandle;
use yeli_core::error::ErrorPayload;

use crate::rpc::FrontendCmd;

/// 命令名 = `#[serde(tag = "type")]` 的那个键。手写 100 个 arm 的 `fn name()` 不值，
/// 而序列化整个 cmd 只在**失败路径**上发生 ⇒ 这里可以付这个钱。
fn cmd_tag(cmd: &FrontendCmd) -> String {
    serde_json::to_value(cmd)
        .ok()
        .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "<无法取 tag>".to_string())
}

/// 失败摘要（**只给文件层**）：命令名 + 码 + 服务器端原因。
/// 原因走 `redact_log_message` 而不是 `sanitize_log_message`：后者带 200 字截断，会把
/// rusqlite 的整条 cause 链拦腰切掉，而"文件层用前者"本来就是项目写下的分工
/// （`crates/yeli-core/src/lib.rs:101`）。顺序是"先看什么最有用"排的：命令、码、原因。
pub fn dispatch_summary(cmd: &FrontendCmd, err: &ErrorPayload) -> String {
    let reason = err
        .detail
        .as_deref()
        .map(crate::redact_log_message)
        .unwrap_or_else(|| "（构造点未给出原因）".to_string());
    format!("IPC {} 失败 [{}] {}", cmd_tag(cmd), err.code, reason)
}

/// ACL 拒绝摘要：被拒的是哪个窗口、调的是哪条命令 —— 这两件事只有边界知道
/// （`acl::forbidden()` 手上什么都没有，所以它的 `detail` 是 `None`）。
pub fn denial_summary(window_label: &str, cmd: &FrontendCmd) -> String {
    format!("IPC 拒绝：窗口 {} 无权调用 {}", window_label, cmd_tag(cmd))
}

/// 给广播那一侧的摘要：**只有命令名与错误码，没有 detail**。
/// `emit_log` 的 sanitize 只吃凭据形状 + 200 字截断，不吃路径 / 表名 / 上游响应体；
/// 而 `system://log` 会被 hub 收下写进 AppLog 文件并显示在 console 里 ⇒
/// 把 detail 交给广播 = 把内部细节送到前端（评审批次 101 的 B1）。
pub fn public_summary(cmd: &FrontendCmd, err: &ErrorPayload) -> String {
    format!("IPC {} 失败 [{}]（详情见日志文件）", cmd_tag(cmd), err.code)
}

/// 分发返回 `Err` 时的留痕。**两条通道、两份内容**：
/// - 文件（`tracing`）：带 `detail`，也就是 rusqlite / IO 的原文 —— 排障要的就是这一句；
/// - 广播（`emit_log` → 前端 console + 落盘）：只有命令名与错误码。
pub fn log_dispatch_failure<R: tauri::Runtime>(
    app: &AppHandle<R>,
    cmd: &FrontendCmd,
    err: &ErrorPayload,
) {
    tracing::error!(source = "IPC", "{}", dispatch_summary(cmd, err));
    crate::emit_log(app, "error", "IPC", &public_summary(cmd, err));
}

/// ACL 拒绝的一行留痕（这一格今天**完全静默**：门禁有没有生效事后无从查证）。
pub fn log_denied<R: tauri::Runtime>(app: &AppHandle<R>, window_label: &str, cmd: &FrontendCmd) {
    crate::emit_log(app, "warn", "IPC", &denial_summary(window_label, cmd));
}

#[cfg(test)]
mod tests {
    use super::*;
    use yeli_core::error::AppError;

    fn payload_from(err: &AppError) -> ErrorPayload {
        err.to_payload()
    }

    /// 要求 ② 的正半边：`to_payload()` 不许再把原因弄丢 —— Display 那句必须活着到达边界。
    /// 这一条同时钉住"臂上的 `_` 只是不写进 message"这个机制，改成 `message: format!("{e}")`
    /// 之类的写法也不会悄悄让 detail 变空。
    #[test]
    fn to_payload_carries_the_reason_in_detail() {
        let p = payload_from(&AppError::Config("config store unavailable".into()));
        assert_eq!(
            p.message, "配置错误",
            "给前端的那句话必须仍是脱敏模板（R2.2.3）"
        );
        assert_eq!(
            p.detail.as_deref(),
            Some("配置错误: config store unavailable")
        );

        let db = payload_from(&AppError::Io(std::io::Error::other("permission denied")));
        let detail = db.detail.expect("Io 臂的原因不许丢");
        assert!(
            detail.contains("permission denied"),
            "detail 里没有原始原因：{detail}"
        );
        assert_eq!(
            db.message, "文件系统操作失败",
            "原因不许同时出现在 wire message 里"
        );
    }

    /// 反方向的同一枚硬币：`detail` 绝不能上线。少了 `#[serde(skip)]`，DB/IO 的原文就会
    /// 顺着 IPC 进前端 console（那条通道是给用户看的）。
    #[test]
    fn detail_never_reaches_the_wire() {
        let p = payload_from(&AppError::Io(std::io::Error::other(
            "C:\\Users\\someone\\secret.txt",
        )));
        let wire = serde_json::to_value(&p).expect("ErrorPayload 必须可序列化");
        let keys: Vec<&str> = wire
            .as_object()
            .expect("payload 应是对象")
            .keys()
            .map(|k| k.as_str())
            .collect();
        assert_eq!(
            keys,
            ["code", "message", "retryable"],
            "wire 形状变了 ⇒ 前端类型与 R2.2.3 都要重审"
        );
        assert!(
            !wire.to_string().contains("secret.txt"),
            "内部路径漏进了线上载荷"
        );
    }

    /// 边界那句摘要必须自带"哪条命令、什么码、为什么"——缺任一项，日志就成了无法定位的噪音。
    #[test]
    fn summaries_name_command_code_and_reason() {
        let cmd = FrontendCmd::GetAllMcpTools {
            workspace_path: "D:/ws".into(),
        };
        // 手工造 payload：这条只管**摘要格式**，"原因有没有被带过来"由
        // `to_payload_carries_the_reason_in_detail` 单独钉。走 to_payload 的话，一次上游变异
        // 会让两条用例同时红（实测踩过），看不出摘要自己有没有牙。
        let p = ErrorPayload {
            code: "CONFIG_ERROR".into(),
            message: "配置错误".into(),
            retryable: false,
            detail: Some("no store".into()),
        };
        let s = dispatch_summary(&cmd, &p);
        assert!(
            s.starts_with("IPC getAllMcpTools"),
            "摘要开头不是命令名（serde tag 用了 camelCase）：{s}"
        );
        assert!(s.contains("[CONFIG_ERROR]"), "摘要里没有码：{s}");
        assert!(s.contains("no store"), "摘要里没有原因：{s}");

        let d = denial_summary("deskpet", &cmd);
        assert!(
            d.contains("deskpet") && d.contains("getAllMcpTools"),
            "拒绝摘要没点名窗口或命令：{d}"
        );
    }

    /// `detail: None` 的那条路径也要能被看出来（否则"没原因"与"忘了写"长得一样）。
    #[test]
    fn missing_detail_is_said_out_loud() {
        let p = ErrorPayload {
            code: "FORBIDDEN".into(),
            message: "当前窗口无权调用该命令".into(),
            retryable: false,
            detail: None,
        };
        assert!(dispatch_summary(
            &FrontendCmd::GetAllMcpTools {
                workspace_path: String::new()
            },
            &p
        )
        .contains("构造点未给出原因"));
    }

    /// 可观察终态（评审批次 101 的 B1）：`emit_log` 不是"服务端日志"——它广播
    /// `system://log`，hub 收下显示进 console 并落盘。所以**广播通道必须无 detail**，
    /// 而**文件通道必须有 detail**：两头各钉一次，只钉 serde 形状挡不住这条通道。
    #[test]
    fn broadcast_has_code_but_never_the_detail() {
        use std::sync::{Arc, Mutex};
        use tauri::Listener;
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app 构建失败");
        let handle = app.handle().clone();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        handle.listen(crate::events::EVENT_BROADCAST_LOG, move |e| {
            let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap_or_default();
            if let Some(m) = v.get("message").and_then(|m| m.as_str()) {
                sink.lock().unwrap().push(m.to_string());
            }
        });
        let cmd = FrontendCmd::GetAllMcpTools {
            workspace_path: "D:/ws".into(),
        };
        let p = payload_from(&AppError::Io(std::io::Error::other(
            "C:\\Users\\someone\\secret.txt",
        )));
        log_dispatch_failure(&handle, &cmd, &p);

        let msgs = seen.lock().unwrap();
        assert_eq!(msgs.len(), 1, "边界留痕应当恰好广播一条，实得 {msgs:?}");
        assert!(
            msgs[0].contains("[IO_ERROR]"),
            "广播里连错误码都丢了：{}",
            msgs[0]
        );
        assert!(
            !msgs[0].contains("secret.txt"),
            "内部路径进了广播 ⇒ 前端 console 可见、hub 会落盘：{}",
            msgs[0]
        );
        assert!(
            dispatch_summary(&cmd, &p).contains("secret.txt"),
            "文件那一行必须带着原因，否则这一格等于没修"
        );
    }

    /// 文件那一行的**可观察终态**（牙口表 M3：删掉 `tracing::error!` 此前全绿 ——
    /// 只断 `dispatch_summary` 的返回值挡不住"算好了但没往文件层写"）。
    /// 订阅器走 thread-local 的 `with_default` ⇒ 不抢**全局**分发器，但这句只对了一半：
    /// `tracing-core` 每装一个分发器都会 `rebuild_interest` 重建**全局** interest 缓存
    /// （0.1.36 `callsite.rs:484-506`：一个 callsite 一个 `AtomicU8`）⇒ 两个线程同时换订阅器时，
    /// 后重建的那方会把别人的 callsite 写成 `Interest::never` ⇒ 那一方的捕获是空串。
    /// core 侧实测 10/200，加进程级锁串行化捕获窗口后 **322 轮 1 红**（那 1 次未定性 ⇒ §7.222）。
    /// 本壳 4 个捕获窗口（这 3 次调用 + `logging.rs` 内联那 1 次）同密度压测 **0/200**
    /// （95% 上界 ≈1.5%，对 core 的 5%）⇒ 暂不加锁；出红照 §7.221 配方加同一把锁。
    fn captured_tracing(run: impl FnOnce()) -> String {
        use std::sync::{Arc, Mutex};
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let shared = Arc::new(Mutex::new(Vec::new()));
        let for_writer = shared.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || Sink(for_writer.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let bytes = shared.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap_or_default()
    }

    /// 两条通道的分工各钉一次：文件层有完整原因（且凭据形状被 `redact_log_message` 吃掉），
    /// 广播层只有码。`emit_log` 自己也会写一行 tracing，所以断言取的是**整句**——
    /// 只有文件那一行带原因，广播那一行不带，截断成子串就会两行都能满足。
    #[test]
    fn file_channel_writes_the_reason_and_redacts_credentials() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app 构建失败");
        let handle = app.handle().clone();
        let cmd = FrontendCmd::GetAllMcpTools {
            workspace_path: "D:/ws".into(),
        };

        let path_case = payload_from(&AppError::Io(std::io::Error::other(
            "C:\\Users\\someone\\secret.txt",
        )));
        let file_line =
            "IPC getAllMcpTools 失败 [IO_ERROR] IO 错误: C:\\Users\\someone\\secret.txt";
        let out = captured_tracing(|| log_dispatch_failure(&handle, &cmd, &path_case));
        assert!(
            out.contains(file_line),
            "文件层没写出带原因的那一行 ⇒ 边界留痕退化成第二次广播。\n实得：{out}"
        );

        let key_case = payload_from(&AppError::Config(
            "upstream rejected api_key=sk-liveabcd1234efgh".into(),
        ));
        let out = captured_tracing(|| log_dispatch_failure(&handle, &cmd, &key_case));
        assert!(
            out.contains("***REDACTED***"),
            "文件层没做脱敏（项目分工：文件层用 redact_log_message）：{out}"
        );
        assert!(
            !out.contains("sk-liveabcd1234efgh"),
            "原始凭据进了日志文件：{out}"
        );
    }

    /// 静态守卫：留痕必须真的挂在分发收口的**代码**上。`rpc_handler` 退回"直接 return"是本批
    /// 唯一能让自己白干的改法，而它不会让上面任何一条用例变红。
    ///
    /// 评审批次 101 的 B3 证明了朴素文本守卫的四种骗法（注释掉、`if false` 包住、在注释里
    /// 提一句、另开一条绕过 `rpc_handler` 的命令），所以这里换三条硬措施：
    /// 1. 看的是 `code_only` 掏空注释与字面量之后的文本 ⇒ 注释喂不绿它；
    /// 2. 两处留痕必须**挂在真门禁的控制式下面**（ACL 判定 / `if let Err`）⇒ `if false { … }` 不算；
    /// 3. 数生产段里 `rpc_handler_impl` 的出现次数 ⇒ 在 rpc/mod.rs 里另开一条入口当场红；
    ///    跨 `rpc` 模块树的绕过由 `rpc_handler_impl` 去掉 `pub` 交给编译器管（那才是真的写不出来）。
    ///
    /// 2026-12-05 `rpc.rs` 拆成 `rpc/` 目录后多了一条边：子模块**能看见**父模块的私有函数，
    /// 所以领域文件里直接 `super::rpc_handler_impl(..)` 也能绕过留痕 ⇒ 第 4 条补上：
    /// 所有领域文件的代码里 `rpc_handler_impl` 必须是 0 次。
    #[test]
    fn rpc_handler_is_the_single_choke_point() {
        /// `rpc/mod.rs` 生产段（`#[cfg(test)]` 之前）的实测行数，与下限（约 9 成）。
        const MOD_RS_PROD_BASELINE: usize = 512;
        const MOD_RS_PROD_FLOOR: usize = 450;
        let masked = code_only(include_str!("rpc/mod.rs"));
        for (name, src) in [
            ("chat", include_str!("rpc/chat.rs")),
            ("im", include_str!("rpc/im.rs")),
            ("media", include_str!("rpc/media.rs")),
            ("orchestrator", include_str!("rpc/orchestrator.rs")),
            ("provider_probe", include_str!("rpc/provider_probe.rs")),
            ("settings", include_str!("rpc/settings.rs")),
            ("system", include_str!("rpc/system.rs")),
        ] {
            let hits = code_only(src).matches("rpc_handler_impl").count();
            assert_eq!(
                hits, 0,
                "rpc/{name}.rs 的代码里出现 `rpc_handler_impl` {hits} 次 ⇒ 领域模块绕过了 `rpc_handler` 的 ACL 与留痕收口"
            );
        }
        // —— 面下限：切片塌了会把"扫不到"读成"没有绕过"，那是本项目反复踩过的那格
        let cut = masked
            .find("#[cfg(test)]")
            .expect("找不到测试模块边界 ⇒ 无从区分生产段与测试段");
        let pre = &masked[..cut];
        let pre_lines = pre.matches('\n').count();
        // 基线：拆分前单文件 rpc.rs 生产段 2173 行（含全部分支体）；拆分后分支体搬进领域文件，
        // mod.rs 只剩 enum 定义 + 门禁入口 + 路由（实测见下）。下限按"约 9 成"留余量。
        assert!(
            pre_lines >= MOD_RS_PROD_FLOOR,
            "生产段只剩 {pre_lines} 行（mod.rs 基线 {MOD_RS_PROD_BASELINE}）⇒ `#[cfg(test)]` 被前移，绕过入口就扫不到了"
        );
        let impls = pre.matches("rpc_handler_impl").count();
        assert_eq!(
            impls, 2,
            "生产段里 `rpc_handler_impl` 出现 {impls} 次，期望 2（1 处定义 + 1 处由 rpc_handler 转发）⇒ 多了条绕过留痕的入口"
        );

        let at = pre
            .find("async fn rpc_handler(")
            .expect("找不到 rpc_handler 的定义");
        let open = at + pre[at..].find('{').expect("函数体没有左括号");
        let mut depth = 0usize;
        let mut close = None;
        for (i, c) in pre[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let body = &pre[open..close
            .expect("函数体括号不闭合 ⇒ 掩码器把括号算错了（见 masker 自检的前置假设）")];

        for (call, gate) in [
            ("ipc_error_log::log_denied(", "window_allows_app_cmd"),
            ("ipc_error_log::log_dispatch_failure(", "if let Err"),
        ] {
            let idx = body.find(call).unwrap_or_else(|| {
                panic!("`rpc_handler` 的**代码**里找不到 {call} ⇒ 那一类错误回到静默（注释里提一句不算，守卫看的是掏空注释后的文本）")
            });
            let cond = enclosing_brace_cond(body, idx);
            assert!(
                cond.contains(gate),
                "{call} 没挂在 `{gate}` 的控制式下面 ⇒ 留痕被挪到了走不到的分支（`if false` 那一类骗法）。实际控制式尾部：…{cond}"
            );
        }
    }

    /// 从调用点上溯：**i1** = 最近的、尚未被闭合的 `{`（即本调用所在分支的开括号，往回走时
    /// 遇到 `}` 要连同它前面配对的 `{` 一起跳过）；**i2** = i1 之前**最近的一个括号**（不论方向，
    /// 它要么是上一个兄弟块的 `}`，要么是外层分支的 `{`），控制表达式就夹在 i2 与 i1 之间。
    /// 为什么必须有 i2：只按"往前 160 个字符"开窗会漏进外层那一行，于是
    /// `if let Err(e) { if false { log_… } }` 里的 `if let Err` 会被当成挂对了地方
    /// （评审批次 101 的 B3 骗法 2；牙口表 D3 第一次就是被这格放过去的）。
    fn enclosing_brace_cond(masked: &str, call_at: usize) -> String {
        let mut depth = 0usize;
        let mut i1 = None;
        for (i, c) in masked[..call_at].char_indices().rev() {
            match c {
                '}' => depth += 1,
                '{' if depth == 0 => {
                    i1 = Some(i);
                    break;
                }
                '{' => depth -= 1,
                _ => {}
            }
        }
        let i1 = match i1 {
            Some(i) => i,
            None => return String::new(),
        };
        let i2 = masked[..i1]
            .char_indices()
            .rev()
            .find(|(_, c)| *c == '{' || *c == '}')
            .map(|(i, _)| i + 1)
            .unwrap_or(0);
        masked[i2..i1].replace('\n', " ")
    }

    /// 把注释与字符串/字符字面量的内容换成空格，**长度与偏移不变**（上面按字节切片才仍然对齐）。
    /// 单遍状态机，只覆盖三类能把文本守卫喂绿的载体：`//…`、`/*…*/`（可嵌套）、`"…"` 与 `'…'`。
    /// `'` 仅在形如 `'x'` / `'\x'` 时当字面量，其余按生命周期放行 —— 生产段里真的有 `'{'`
    /// （`rpc.rs` 的字符判断），不处理就会把括号算多，方向是"守卫自己先崩"。
    fn code_only(src: &str) -> String {
        let mut cs: Vec<char> = src.chars().collect();
        let (mut i, mut block, mut in_str, mut esc) = (0usize, 0usize, false, false);
        while i < cs.len() {
            let c = cs[i];
            let n = *cs.get(i + 1).unwrap_or(&'\0');
            let n2 = *cs.get(i + 2).unwrap_or(&'\0');
            if in_str {
                cs[i] = ' ';
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            if block > 0 {
                cs[i] = ' ';
                if c == '*' && n == '/' {
                    cs[i + 1] = ' ';
                    block -= 1;
                    i += 2;
                    continue;
                }
                if c == '/' && n == '*' {
                    cs[i + 1] = ' ';
                    block += 1;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if c == '"' {
                in_str = true;
                cs[i] = ' ';
                i += 1;
                continue;
            }
            let quote_end = n2 == '\'' && n != '\\';
            let escaped_end = n == '\\' && *cs.get(i + 3).unwrap_or(&'\0') == '\'';
            if c == '\'' && (quote_end || escaped_end) {
                let end = if escaped_end { i + 3 } else { i + 2 };
                cs[i..=end].iter_mut().for_each(|slot| *slot = ' ');
                i = end + 1;
                continue;
            }
            if c == '/' && n == '/' {
                while i < cs.len() && cs[i] != '\n' {
                    cs[i] = ' ';
                    i += 1;
                }
                continue;
            }
            if c == '/' && n == '*' {
                cs[i] = ' ';
                cs[i + 1] = ' ';
                block = 1;
                i += 2;
                continue;
            }
            i += 1;
        }
        cs.into_iter().collect()
    }

    /// 掩码器自检（合成输入，不读仓库 ⇒ 它红了就是"锚自己在骗人"）。每一格钉一个失效方向：
    /// 注释里的调用必须消失、字面量里的括号不能算成代码括号、代码里的调用必须留着、生命周期不能被吞。
    #[test]
    fn masker_self_test_on_synthetic_input() {
        let sample = "fn a() {\n    // ipc_error_log::log_denied(x);\n    /* 块注释里有 ipc_error_log::log_dispatch_failure(y) */\n    let s = \"字符串里有 { } { 和 ipc_error_log::log_denied(z)\";\n    let c = '{';\n    let lt: &str<'a> = \"ok\";\n    crate::ipc_error_log::log_denied(&app);\n}\n";
        let m = code_only(sample);
        assert_eq!(
            m.chars().count(),
            sample.chars().count(),
            "掩码改了长度 ⇒ 按偏移切片的守卫会错位"
        );
        assert_eq!(
            m.matches("ipc_error_log::").count(),
            1,
            "只有代码里那一处该留下，实得：{m}"
        );
        assert!(
            m.contains("crate::ipc_error_log::log_denied(&app)"),
            "代码里的调用被吃掉了：{m}"
        );
        assert_eq!(
            m.matches('{').count(),
            1,
            "字面量里的括号被当成代码括号了：{m}"
        );
        assert_eq!(m.matches('}').count(), 1, "同上（右括号）：{m}");
        assert!(
            m.contains("<'a>"),
            "生命周期 `'a` 被当成字符字面量吞掉了：{m}"
        );
    }

    /// `enclosing_brace_cond` 自检（合成输入）。第二、三格就是 D3 第一次溜过去的形状，
    /// 以及"跳过成对括号"这个方向 —— 助手算错时守卫会往**错**的方向红或绿，所以必须单独钉。
    #[test]
    fn enclosing_cond_helper_self_test() {
        let cases: [(String, String, &str); 4] = [
            (
                "fn f() { if a { CALL } }".into(),
                "if a ".into(),
                "单层：挂在自己的 if 下面",
            ),
            (
                "fn f() { if x { if false { CALL } } }".into(),
                "if false ".into(),
                "D3 形状：内层是 if false，不能读成 if x",
            ),
            (
                "fn f() { if a { { } CALL } }".into(),
                "if a ".into(),
                "前面有成对空块时要跳过它",
            ),
            (
                "fn f() { g(); } else if b { CALL }".into(),
                " else if b ".into(),
                "兄弟块的 } 就是左边界",
            ),
        ];
        for (src, want, why) in cases {
            let at = src.find("CALL").expect("合成输入里没有 CALL");
            let got = enclosing_brace_cond(&src, at);
            assert_eq!(got.trim(), want.trim(), "{why} ⇒ 实得 {got:?}");
        }
    }

    /// 第一百五十批（#52）：**直接注册的** `#[tauri::command]` 被 ACL 拒时此前一声不响 ——
    /// `log_denied` 只挂在 `rpc_handler` 那条路上，而 `lib.rs` / `startup.rs` 三处
    /// `acl::forbidden()` 谁都没记（"门禁到底有没有生效"事后无从查证）。
    /// 这条断言看的是"日志通道收到了窗口与命令名"，不是"算出了那句话"（M3 的教训）。
    /// 突变：把 `forbidden_from` 里那行 warn 摘掉 ⇒ 这一条单独红。
    #[test]
    fn direct_command_denials_are_logged_with_window_and_command() {
        let out = captured_tracing(|| {
            let _ = crate::acl::forbidden_from("deskpet", "request_app_exit");
        });
        assert!(out.contains("deskpet"), "拒绝留痕里没有窗口 label：{out}");
        assert!(
            out.contains("request_app_exit"),
            "拒绝留痕里没有命令名：{out}"
        );
        assert!(
            out.contains("WARN"),
            "拒绝留痕的级别漂了（默认过滤器下必须可见）：{out}"
        );
    }
}
