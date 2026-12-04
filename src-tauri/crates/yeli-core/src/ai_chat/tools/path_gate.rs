// L3 Agent 核心 — fs 族工具的「越界访问门」（2026-09-18）
// 职责: 提取工具目标路径、判定是否在工作区/app_data 之外、承载批准后的越界根
// 规则: 限制#34/#35（路径门禁）, 第三层 1.6「越界访问的三条通道 × 参照实现」判决 A
//
// **背景**：本项目 fs 工具原先对工作区之外的路径**硬拒且无批准路径**——非 auto 模式下
// 用户拿到的是死路（既没执行、也没有弹窗），而不是一个可批准的请求。两家参照实现都把
// 「越界」做成**可批准**的缺口：
// - Codex：`SandboxPermissions::RequireEscalated` 申报 → 审批（`core/src/safety.rs`）
// - opencode：`external_directory` 权限名，**默认 `ask`**（`permissions.mdx:152`）
// 本模块把它们共同的做法落到本项目：越界 → 走既有确认门（跟随全局 `tools.confirmWrites`）。
//
// **安全不变量（本设计成立的前提）**：`PathGrant` 只能**放宽**、绝不能收紧——它只做
// 「额外允许的根」的并集。因此**提取漏掉一条路径的后果 = 退回历史行为（硬拒）**，
// 永远不构成绕过。执行器内的 `path_allowed` 始终是最终裁决者，本模块不越过它。
//
// **有意不做的事**：不解析 bash/shell 命令行里的路径。两家都不做——Codex 靠 OS 沙箱
// （本项目无）挡住越界，其命令规则匹配遇到重定向/替换/环境变量/通配时**主动放弃匹配**；
// opencode 的同类扫描被自己标注为 `advisory only`（`tool/bash.ts:140`）并挂着「改用
// parser」的 TODO。对命令行做路径强制只会给出**虚假的安全感**。

use crate::ai_chat::turn_persist::is_path_under;
use std::path::{Path, PathBuf};

/// 目标路径（原样 + 归一化后）。`raw` 用于弹窗/日志展示，`norm` 用于判定与授予。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathArg {
    pub raw: String,
    pub norm: PathBuf,
}

/// 从工具参数里提取**文件系统路径**。
///
/// ⚠️ **专用表，不复用 `agent_loop::canonical_targets`**——那个是 D2 观测的**去重键**提取器，
/// 语义是「这次调用的目标」而非「文件系统路径」：它会为 `webfetch` 返回 url、为
/// `websearch` 返回 query、为任务类工具返回 task_id，还会为 `bash` 返回**程序名**。
/// 拿它当路径门禁会把这些非路径值当成路径去判越界 → 误弹窗。两者形状相似、语义不同，
/// 混用即 bug。（这也是本模块独立存在的全部理由。）
///
/// **已知残留（可接受）**：提取按**工具名**索引。若某个 MCP/插件 server 恰好也暴露了
/// 同名工具（如 `read`）且带 `path` 参数，本门会为它多弹一次窗——但它随后仍走自己的
/// 执行路径（不消费 `PathGrant`），故只是多一次确认，**不构成放行**。名字白名单之外的
/// 工具（含 `bash`/`shell`）一律不提取，这正是「不对命令行做路径强制」的落点。
fn path_fields(tool: &str, args: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
        return Vec::new(); // 参数非法 → 不提取（执行器会给出真正的解析错误）
    };
    let str_field = |k: &str| -> Option<String> {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    match tool {
        // 单一 `path` 参数族
        "read" | "write" | "edit" | "delete_file" | "list_files" | "glob" | "grep"
        | "screenshot" => str_field("path").into_iter().collect(),
        // read_image 的参数名是 `file_path`（不是 `path`）——照抄现有实现，勿"统一"
        "read_image" => str_field("file_path").into_iter().collect(),
        // 批量复制/移动：items[].source ∪ items[].target
        "copy_files" => v
            .get("items")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .flat_map(|it| [it.get("source"), it.get("target")])
                    .filter_map(|x| x.and_then(|s| s.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        // apply_patch：路径藏在 diff 正文里（`--- a/x` / `+++ b/x` / rename）
        "apply_patch" => v
            .get("patch")
            .and_then(|x| x.as_str())
            .map(crate::ai_chat::tools::fs_tools::patch_paths)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// 工具的目标路径中**在工作区与 app_data 之外**的部分（去重，保持首次出现顺序）。
///
/// 判据与 `path_allowed` 完全一致（共用 `normalize_target` 解析）——两处各自实现会出现
/// 「门放行但执行器拒绝」或反之的漂移。
pub(crate) fn out_of_workspace(
    workspace: &str,
    app_data: &Path,
    tool: &str,
    args: &str,
) -> Vec<PathArg> {
    let ws = PathBuf::from(workspace);
    let mut out: Vec<PathArg> = Vec::new();
    for raw in path_fields(tool, args) {
        let norm = crate::ai_chat::tools::fs_tools::normalize_target(workspace, &raw);
        if is_path_under(&ws, &norm) || is_path_under(app_data, &norm) {
            continue;
        }
        if out.iter().any(|p| p.norm == norm) {
            continue;
        }
        out.push(PathArg { raw, norm });
    }
    out
}

/// 本次工具调用获批的**越界根**（默认空 = fail-closed，与历史行为逐字一致）。
///
/// 语义是「这些路径（及其子树）本次调用可访问」。生命周期 = 一次 `dispatch_tool`，
/// 不落盘、不进会话状态——与 ACP 权限门的 `session_grantable: false` 同一保守取向
/// （避免产生永远不会被读取的死授权）。
#[derive(Default, Clone)]
pub struct PathGrant {
    roots: Vec<PathBuf>,
}

impl PathGrant {
    /// 无授权（默认）。显式命名以免调用点写 `Default::default()` 看不出语义。
    pub fn none() -> Self {
        Self { roots: Vec::new() }
    }

    /// 按判定的越界路径授予（精确路径及其子树——批多宽就授多宽，不额外放大到父目录）。
    ///
    /// `pub(crate)`：授权**只能在门（`dispatch_tool`）里铸出**，外部只能拿到
    /// `none()`（不授权）——授予路径与判定路径同源，杜绝调用方自行编造授权。
    pub(crate) fn grant(paths: &[PathArg]) -> Self {
        Self {
            roots: paths.iter().map(|p| p.norm.clone()).collect(),
        }
    }

    /// 目标是否已被授权。`is_path_under` 覆盖相等情形（长度相等且逐段相同 → true）。
    pub fn allows(&self, target: &Path) -> bool {
        self.roots.iter().any(|r| is_path_under(r, target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// 表驱动：只有 fs 族工具提取路径；**非路径工具一律为空**（防把 url/query/task_id 当路径）。
    #[test]
    fn test_path_fields_only_for_fs_family() {
        let home = ws();
        let w = home.path().to_string_lossy().to_string();
        let cases: &[(&str, &str)] = &[
            ("read", r#"{"path":"a.txt"}"#),
            ("write", r#"{"path":"a.txt","content":"x"}"#),
            (
                "edit",
                r#"{"path":"a.txt","old_string":"a","new_string":"b"}"#,
            ),
            ("delete_file", r#"{"path":"a.txt"}"#),
            ("list_files", r#"{"path":"."}"#),
            ("glob", r#"{"pattern":"**/*.rs","path":"src"}"#),
            ("grep", r#"{"pattern":"fn ","path":"src"}"#),
            ("screenshot", r#"{"path":"shot.png"}"#),
            ("read_image", r#"{"file_path":"a.png"}"#),
        ];
        for (tool, args) in cases {
            assert!(!path_fields(tool, args).is_empty(), "{tool} 应提取出路径");
        }
        // 非路径工具：目标存在但**不是**文件系统路径 → 必须为空
        for (tool, args) in [
            ("webfetch", r#"{"url":"https://example.com/a"}"#),
            ("websearch", r#"{"query":"C:\\Users\\x"}"#),
            ("task_get", r#"{"task_id":"t-1"}"#),
            ("bash", r#"{"command":"cat C:\\x"}"#),
            ("shell", r#"{"command":"cat /etc/passwd"}"#),
            ("memory_write", r#"{"content":"C:\\x"}"#),
        ] {
            assert!(
                path_fields(tool, args).is_empty(),
                "{tool} 不是路径族工具，不应提取（否则会误弹窗）"
            );
        }
        // 参数非法 / 缺字段 → 空（不 panic，不阻断执行器给出真正的错误）
        assert!(path_fields("read", "not json").is_empty());
        assert!(path_fields("read", r#"{"other":1}"#).is_empty());
        assert!(path_fields("read", r#"{"path":"  "}"#).is_empty());
        let _ = w;
    }

    /// 工作区内 / app_data 内 → 不算越界；两者之外 → 算。
    #[test]
    fn test_out_of_workspace_boundary() {
        let wsdir = ws();
        let appdir = ws();
        let w = wsdir.path().to_string_lossy().to_string();
        let args = |p: &str| format!(r#"{{"path":{}}}"#, serde_json::to_string(p).unwrap());

        // 区内（相对 + 绝对 + .. 回到区内）
        for p in [
            "a.txt",
            "sub/a.txt",
            "sub/../a.txt",
            wsdir.path().join("a.txt").to_string_lossy().as_ref(),
        ] {
            assert!(
                out_of_workspace(&w, appdir.path(), "read", &args(p)).is_empty(),
                "{p} 在工作区内，不应判越界"
            );
        }
        // app_data 区
        assert!(out_of_workspace(
            &w,
            appdir.path(),
            "read",
            &args(appdir.path().join("x.txt").to_string_lossy().as_ref())
        )
        .is_empty());

        // 区外
        let outside = appdir.path().parent().unwrap().join("outside.txt");
        let oo = out_of_workspace(
            &w,
            appdir.path(),
            "read",
            &args(outside.to_string_lossy().as_ref()),
        );
        assert_eq!(oo.len(), 1, "区外路径应判越界");
        assert!(oo[0].norm.ends_with("outside.txt"));

        // `..` 逃逸必须判越界（否则 gate 与执行器判据不一致）
        let esc = out_of_workspace(&w, appdir.path(), "read", &args("../../escape.txt"));
        assert_eq!(esc.len(), 1, "`..` 逃逸应判越界");
    }

    /// `copy_files` 的 source ∪ target 都要判；同一路径去重。
    #[test]
    fn test_copy_files_both_ends() {
        let wsdir = ws();
        let appdir = ws();
        let w = wsdir.path().to_string_lossy().to_string();
        let out = appdir.path().parent().unwrap().join("out.txt");
        let args = serde_json::json!({
            "items": [
                { "source": "in.txt", "target": out.to_string_lossy() },
                { "source": "in2.txt", "target": out.to_string_lossy() },
            ]
        })
        .to_string();
        let oo = out_of_workspace(&w, appdir.path(), "copy_files", &args);
        assert_eq!(oo.len(), 1, "两条 target 同路径应去重为 1");
    }

    /// apply_patch 的路径从 diff 正文提取（新增/删除/重命名三条路径来源）。
    #[test]
    fn test_apply_patch_paths_from_diff() {
        let wsdir = ws();
        let appdir = ws();
        let w = wsdir.path().to_string_lossy().to_string();
        let outside = appdir.path().parent().unwrap().join("evil.txt");
        let patch = format!(
            "--- /dev/null\n+++ {}\n@@ -0,0 +1,1 @@\n+hi\n",
            outside.to_string_lossy()
        );
        let args = serde_json::json!({ "patch": patch }).to_string();
        let oo = out_of_workspace(&w, appdir.path(), "apply_patch", &args);
        assert_eq!(oo.len(), 1, "diff 里的区外新增路径应被提取");
        // 非法补丁 → 提取为空（不阻断：执行器仍会硬拒）
        let bad = serde_json::json!({ "patch": "not a patch" }).to_string();
        assert!(out_of_workspace(&w, appdir.path(), "apply_patch", &bad).is_empty());
    }

    /// PathGrant 只放宽不收紧：空 grant = 全部拒绝；授予后可访问精确路径与其子树；
    /// **兄弟路径不在授权内**（不多授）。
    #[test]
    fn test_grant_only_widens_exact_subtree() {
        let base = ws();
        let dir = base.path().join("out");
        let file = dir.join("a.txt");
        let grant = PathGrant::grant(&[PathArg {
            raw: file.to_string_lossy().to_string(),
            norm: file.clone(),
        }]);
        assert!(grant.allows(&file), "精确路径应放行");
        assert!(
            grant.allows(&dir.join("a.txt").join("deeper")),
            "子树应放行"
        );
        assert!(
            !grant.allows(&dir.join("sibling.txt")),
            "同目录兄弟路径不在授权内（按判定路径授予，不放大到父目录）"
        );
        assert!(!grant.allows(&base.path().join("other.txt")));
        // 空 grant fail-closed
        assert!(!PathGrant::none().allows(&file));
    }

    // ── 词法门的边界（评审 R4 的运行时取证，2026-09-25）──
    //
    // 下面两条**不是**"期望行为"的规格，而是把既有限制钉成可跑的证物：
    // `normalize_target` 只做词法归一（解 `..`），不解析 reparse point，
    // 所以「工作区里一个指向外部的目录联接」对门与执行器**同时不可见**。
    // 第一条跨平台（不需要任何特权，CI 恒跑）；第二条在 Windows 上造真联接，
    // 证明这个盲区是**可利用的**而非纸面担忧。造不出来时显式记账 not-run，
    // 绝不当成通过。

    /// 联接/软链的**组件名**不会触发越界判定：门只看字符串形状，不 `canonicalize`。
    #[test]
    fn test_reparse_point_component_is_invisible_to_the_lexical_gate() {
        let wsdir = ws();
        let appdir = ws();
        let w = wsdir.path().to_string_lossy().to_string();
        // 即便 `link` 真的存在（普通目录也一样），门也不会去看的它指向哪里
        std::fs::create_dir(wsdir.path().join("link")).unwrap();
        let out = out_of_workspace(&w, appdir.path(), "read", r#"{"path":"link/secret.txt"}"#);
        assert!(
            out.is_empty(),
            "当前实现按词法判定：`<ws>/link/…` 视为区内——本断言是 R4 限制的锚，\
             若将来引入 reparse-point 解析，这里应变为判越界并同步改这条测试"
        );
    }

    /// Windows：真造一个目录联接（`mklink /J`，**不需要管理员**），验证
    /// ① OS 会穿过它读到区外的文件；② 门判「不越界」；③ 执行器 `path_allowed`
    /// 在**空 grant** 下直接放行。三条同时成立 = 无弹窗、无拒绝、读到区外内容。
    #[cfg(windows)]
    #[test]
    fn test_junction_escapes_without_prompt_on_windows() {
        use std::process::Command;
        let wsdir = ws();
        let appdir = ws();
        let outside = ws();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, b"outside-the-boundary").unwrap();

        let link = wsdir.path().join("link");
        let mk = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output();
        let made = mk.as_ref().is_ok_and(|o| o.status.success()) && link.exists();
        if !made {
            // not-run 显式记账：这条测试的结论**没拿到**，不能记成通过
            eprintln!(
                "NOT-RUN: `mklink /J` 未建成联接（{}），R4 的利用路径本轮未取证",
                mk.as_ref()
                    .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
                    .unwrap_or_else(|e| e.to_string())
            );
            return;
        }

        // ① OS 穿过联接
        assert_eq!(
            std::fs::read_to_string(link.join("secret.txt")).unwrap(),
            "outside-the-boundary",
            "联接应把区外内容映射进工作区"
        );
        let w = wsdir.path().to_string_lossy().to_string();
        let rel = r"link\secret.txt";
        // ② 门：判区内 ⇒ 连弹窗都不会出现
        let args = format!(r#"{{"path":{}}}"#, serde_json::to_string(rel).unwrap());
        assert!(
            out_of_workspace(&w, appdir.path(), "read", &args).is_empty(),
            "词法门看不见联接"
        );
        // ③ 执行器：空 grant 下也放行（与门同一判据 → 两处一起漏）
        let ok = crate::ai_chat::tools::fs_tools::path_allowed(
            &w,
            appdir.path(),
            rel,
            &PathGrant::none(),
        );
        assert!(ok.is_ok(), "执行器应（当前地）放行，实际 {ok:?}");

        // 收尾：**先删联接再让 TempDir 回收**（不留 reparse point 给 remove_dir_all 处理）
        let rm = std::fs::remove_dir(&link);
        assert!(rm.is_ok(), "删除联接失败: {:?}", rm.err());
        assert!(secret.exists(), "删联接不得触及目标内容");
    }
}
