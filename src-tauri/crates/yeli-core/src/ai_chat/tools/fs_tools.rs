// L3 Agent 核心 — 文件系统原子工具（read/write/edit/grep/glob）
// 职责: workspace/app_data 内安全读写与搜索（删除/复制/列目录/补丁走 bash/shell）
// 规则: R3.2.3 限制#34/#35, R2.5.1 限制#11, 限制#14, R2.5.4 限制#26
use crate::ai_chat::turn_persist::is_path_under;
use regex::Regex;
use std::path::{Path, PathBuf};
use tokio::time::{timeout, Duration};

/// 递归搜索时跳过的黑名单目录（全小写比较，过滤路径，不参与匹配）
const BLACKLIST_DIRS: &[&str] = &["node_modules", ".git", "target", "dist"];

/// 目标路径 → 归一化绝对路径（相对路径按 workspace 解析，`..` 就地消解）。
/// **本函数是路径解析的唯一实现**：`path_allowed` 与 `path_gate::out_of_workspace`
/// 共用它——两处各自解析会出现「门放行但执行器拒绝」或反之的判据漂移。
pub(crate) fn normalize_target(workspace: &str, target: &str) -> PathBuf {
    let t = PathBuf::from(target);
    let t_abs = if t.is_absolute() {
        t
    } else {
        PathBuf::from(workspace).join(&t)
    };
    // 解析 .. 组件（isolation::normalize_path 已 pub(crate) 化）
    crate::orchestrator::isolation::normalize_path(&t_abs)
}

/// 路径门禁：target 必须是 workspace 或 app_data 下的文件，返回解析后绝对路径。
///
/// `grant`：本次调用获批的越界根（`path_gate::PathGrant`，默认空）。它**只能放宽**——
/// 授予来自「越界访问门」的用户批准（或 auto 模式的直执行），未授予时行为与历史逐字一致。
pub(crate) fn path_allowed(
    workspace: &str,
    app_data: &Path,
    target: &str,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<PathBuf, String> {
    let ws = PathBuf::from(workspace);
    let t_norm = normalize_target(workspace, target);
    let under_ws = is_path_under(&ws, &t_norm);
    let under_app = is_path_under(app_data, &t_norm);
    if !under_ws && !under_app && !grant.allows(&t_norm) {
        // B：错误文案说明限制范围但**不泄漏绝对路径**（安全断言：错误不得携带路径，
        // 防路径探测）。并引导 agent 用 ask 工具向用户请求权限/指示——「停止」不是正确
        // 行为，用户期望的是 agent 主动请求（ask 走确认弹窗，即请求权限的交互）。
        // 用户「拒绝」路径的文案由 dispatch 层的越界门给出，不经此处。
        return Err(
            "路径不在允许范围内：只能访问工作区或应用数据目录内的文件，不能读取桌面/系统目录等外部路径。请使用 ask 工具询问用户如何处理（例如：将目标文件复制进工作区后再读取，或请用户调整工作区路径），不要假装能访问外部路径"
                .to_string(),
        );
    }
    Ok(t_norm)
}

/// 列出目录前 N 个条目（仅文件名/目录名，不泄漏完整路径）——供「路径不存在」错误附上下文。
fn list_dir_entries(dir: &Path, limit: usize) -> String {
    let mut names: Vec<String> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| {
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let name = e.file_name().to_string_lossy().into_owned();
                if is_dir {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .take(limit)
            .collect(),
        Err(_) => return "（无法读取目录）".to_string(),
    };
    names.sort();
    if names.is_empty() {
        "（空目录）".to_string()
    } else {
        names.join(", ")
    }
}

async fn read_file(path: &Path) -> Result<String, String> {
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking({
            let p = path.to_path_buf();
            move || std::fs::read_to_string(&p).map_err(|e| format!("无法读取文件: {}", e))
        }),
    )
    .await
    .map_err(|_| "读取超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

/// 原子写文件（限制#28：temp + rename）
async fn write_file(path: &Path, content: &str) -> Result<(), String> {
    let p = path.to_path_buf();
    let c = content.to_string();
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let tmp = p.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, &c).map_err(|e| format!("写入失败: {}", e))?;
            std::fs::rename(&tmp, &p).map_err(|e| format!("落盘失败: {}", e))?;
            Ok(())
        }),
    )
    .await
    .map_err(|_| "写入超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

async fn edit_file(path: &Path, old: &str, new: &str) -> Result<String, String> {
    let content = read_file(path).await?;
    let count = content.matches(old).count();
    if count == 0 {
        return Err("old_string 未找到，请提供更精确的匹配文本".to_string());
    }
    if count > 1 {
        return Err(format!(
            "old_string 匹配 {} 处，请提供更长的唯一上下文",
            count
        ));
    }
    let replaced = content.replace(old, new);
    write_file(path, &replaced).await?;
    Ok("已替换 1 处".to_string())
}

/// 递归收集目录下文件，跳过黑名单目录，深度上限 32
fn walk_files(root: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 32 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if BLACKLIST_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk_files(&path, out, depth + 1);
        } else {
            out.push(path);
        }
    }
}

async fn grep_recursive(
    root: &Path,
    pattern: &str,
    include: Option<&str>,
    limit: usize,
) -> Result<String, String> {
    // 目录树扫描为同步 IO，走 spawn_blocking + 30s 超时，避免阻塞 async 运行时（与 read_file 同模式）
    let root = root.to_path_buf();
    let pattern = pattern.to_string();
    let include = include.map(|s| s.to_string());
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<String, String> {
            let re = Regex::new(&pattern).map_err(|e| format!("正则无效: {}", e))?;
            let mut files = Vec::new();
            walk_files(&root, &mut files, 0);
            files.sort();
            let mut out_lines: Vec<String> = Vec::new();
            let inc = include.map(|i| i.to_lowercase());
            for f in files {
                if out_lines.len() >= limit {
                    break;
                }
                if let Some(inc) = &inc {
                    let name = f
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if !name.ends_with(inc.as_str()) && !name.contains(inc.as_str()) {
                        continue;
                    }
                }
                let Ok(content) = std::fs::read_to_string(&f) else {
                    continue;
                };
                for (i, line) in content.lines().enumerate() {
                    if out_lines.len() >= limit {
                        break;
                    }
                    if re.is_match(line) {
                        let rel = f
                            .strip_prefix(&root)
                            .map(|r| r.display().to_string())
                            .unwrap_or_else(|_| f.display().to_string());
                        out_lines.push(format!("{}:{}: {}", rel, i + 1, line));
                    }
                }
            }
            if out_lines.is_empty() {
                return Ok("无匹配结果".to_string());
            }
            Ok(format!(
                "匹配 {} 处（前 {} 条）:\n{}",
                out_lines.len(),
                limit,
                out_lines.join("\n")
            ))
        }),
    )
    .await
    .map_err(|_| "搜索超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

/// 简单 glob：把 `**`/`*`/`?` 模式转为正则（`**/` = 零或多层目录，`**` = 任意跨目录，`*` = 单层任意，`?` = 单字符）
fn glob_to_regex(pattern: &str) -> Regex {
    let mut rx = String::from("^");
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'*' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                if i + 2 < bytes.len() && bytes[i + 2] == b'/' {
                    rx.push_str("(.*/)?");
                    i += 3;
                } else {
                    rx.push_str(".*");
                    i += 2;
                }
            }
            b'*' => {
                rx.push_str("[^/\\\\]*");
                i += 1;
            }
            b'?' => {
                rx.push_str("[^/\\\\]");
                i += 1;
            }
            b'.' | b'+' | b'(' | b')' | b'[' | b']' | b'^' | b'$' | b'|' | b'{' | b'}' | b'\\' => {
                rx.push('\\');
                rx.push(bytes[i] as char);
                i += 1;
            }
            c => {
                rx.push(c as char);
                i += 1;
            }
        }
    }
    rx.push('$');
    Regex::new(&rx).unwrap_or_else(|_| Regex::new("^$").unwrap())
}

async fn glob_recursive(root: &Path, pattern: &str, limit: usize) -> Result<String, String> {
    let root = root.to_path_buf();
    let pattern = pattern.to_string();
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<String, String> {
            let re = glob_to_regex(&pattern);
            let mut files = Vec::new();
            walk_files(&root, &mut files, 0);
            files.sort();
            let mut hits: Vec<String> = Vec::new();
            for f in files {
                if hits.len() >= limit {
                    break;
                }
                // Windows 分隔符统一转 '/'，否则 \ 会破坏 glob 正则匹配（* 排除反斜杠）
                let rel = f
                    .strip_prefix(&root)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                if re.is_match(&rel) {
                    hits.push(rel);
                }
            }
            if hits.is_empty() {
                return Ok("无匹配文件".to_string());
            }
            Ok(format!(
                "匹配 {} 个文件（前 {} 条）:\n{}",
                hits.len(),
                limit,
                hits.join("\n")
            ))
        }),
    )
    .await
    .map_err(|_| "搜索超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

pub(crate) async fn execute_fs_tool(
    name: &str,
    args: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    match name {
        "read" => {
            let path = v["path"].as_str().ok_or("缺少 path 参数")?;
            let p = path_allowed(workspace, app_data, path, grant)?;
            if !p.exists() {
                // B：路径不存在时附同目录文件清单——让 agent 能准确告诉用户「工作区里有什么」，
                // 而不是干巴巴的「路径不存在」（曾出现用户坚持文件存在、agent 无法解释的僵局）
                let dir = p.parent().unwrap_or_else(|| Path::new(workspace));
                let dir_list = list_dir_entries(dir, 20);
                return Err(format!("路径不存在：{}\n当前目录内容：{}", path, dir_list));
            }
            let content = read_file(&p).await?;
            // 分段读取（2026-08-17）：dispatch 层对工具结果统一 8KB 头尾截断，
            // >8KB 文件的中间部分此前永远读不到（skill 截断提示「read 全文」是空头
            // 承诺）。offset/limit（字节）让 LLM 能按窗口分段读大文件。
            let offset = v["offset"].as_u64().map(|x| x as usize);
            let limit = v["limit"].as_u64().map(|x| x as usize);
            if offset.is_none() && limit.is_none() {
                return Ok(content);
            }
            let total = content.len();
            let start = offset.unwrap_or(0).min(total);
            // 字节起点校正到 UTF-8 字符边界（offset 切在多字节字符中间时向后挪）
            let mut s = start;
            while s < total && !content.is_char_boundary(s) {
                s += 1;
            }
            let end = limit.map(|l| (s + l).min(total)).unwrap_or(total);
            let mut e = end;
            while e > s && !content.is_char_boundary(e) {
                e -= 1;
            }
            let slice = &content[s..e];
            Ok(format!(
                "{}\n\n[文件共 {total} bytes，本次返回 {s}..{e}{}]",
                slice,
                if e < total {
                    format!("，未完；续读可用 offset={e}")
                } else {
                    String::new()
                }
            ))
        }
        "write" => {
            let path = v["path"].as_str().ok_or("缺少 path 参数")?;
            let content = v["content"].as_str().ok_or("缺少 content 参数")?;
            let p = path_allowed(workspace, app_data, path, grant)?;
            if let Some(parent) = p.parent() {
                if !parent.is_dir() {
                    return Err("父目录不存在".to_string());
                }
            }
            // C：覆盖已有文件必须提示——LLM 在多轮对话中常沿用旧文件名覆盖写入
            // （曾出现「再写一个循环脚本」沿用了上一个 text.c 路径，用户不知情）
            let existed = p.exists();
            write_file(&p, content).await?;
            if existed {
                Ok("写入成功（注意：目标文件已存在，本次覆盖了原文件内容；如需保留请改用新文件名）".to_string())
            } else {
                Ok("写入成功".to_string())
            }
        }
        "edit" => {
            let path = v["path"].as_str().ok_or("缺少 path 参数")?;
            let old = v["old_string"].as_str().ok_or("缺少 old_string 参数")?;
            let new = v["new_string"].as_str().ok_or("缺少 new_string 参数")?;
            let p = path_allowed(workspace, app_data, path, grant)?;
            edit_file(&p, old, new).await
        }
        "grep" => {
            let pattern = v["pattern"].as_str().ok_or("缺少 pattern 参数")?;
            let path = v["path"].as_str().unwrap_or(".");
            let include = v["include"].as_str();
            let root = path_allowed(workspace, app_data, path, grant)?;
            if !root.exists() {
                return Err("路径不存在".to_string());
            }
            grep_recursive(&root, pattern, include, 50).await
        }
        "glob" => {
            let pattern = v["pattern"].as_str().ok_or("缺少 pattern 参数")?;
            let path = v["path"].as_str().unwrap_or(".");
            let root = path_allowed(workspace, app_data, path, grant)?;
            if !root.exists() {
                return Err("路径不存在".to_string());
            }
            glob_recursive(&root, pattern, 100).await
        }
        _ => Err(format!("工具 {} 未实现", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_path_allowed_inside_workspace() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("a.txt");
        std::fs::write(&target, "x").unwrap();
        let ok = path_allowed(
            tmp.path().to_str().unwrap(),
            tmp.path(),
            target.to_str().unwrap(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        );
        assert!(ok.is_ok());
        assert_eq!(ok.unwrap(), target);
    }

    #[test]
    fn test_path_allowed_rejects_escape() {
        let tmp = tempdir().unwrap();
        let evil = tmp
            .path()
            .join("..")
            .join("..")
            .join("windows")
            .join("system32");
        let err = path_allowed(
            tmp.path().to_str().unwrap(),
            tmp.path(),
            evil.to_str().unwrap(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        );
        assert!(err.is_err(), ".. 穿越必须拒绝");
        assert!(
            !err.unwrap_err().contains("system32"),
            "错误不得泄漏绝对路径"
        );
    }

    #[test]
    fn test_path_allowed_rejects_absolute_outside() {
        let tmp = tempdir().unwrap();
        let outside = std::env::temp_dir().join("yeli_outside.txt");
        let err = path_allowed(
            tmp.path().to_str().unwrap(),
            tmp.path(),
            outside.to_str().unwrap(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        );
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn test_read_missing_file() {
        let tmp = tempdir().unwrap();
        let args = serde_json::json!({"path": tmp.path().join("nope.txt")}).to_string();
        let err = execute_fs_tool(
            "read",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("不存在") || err.contains("无法读取"));
    }

    /// 分段读取（2026-08-17）：offset/limit 字节窗口 + 尾注标明总大小与续读位置；
    /// UTF-8 多字节字符边界安全（offset 切在「夜」中间不 panic、不切出半个字符）。
    #[tokio::test]
    async fn test_read_offset_limit_window() {
        let tmp = tempdir().unwrap();
        // 30 字节正文（「夜」3 字节 × 10），纯多字节内容考验边界校正
        let body = "夜".repeat(10);
        std::fs::write(tmp.path().join("big.txt"), &body).unwrap();
        let ws = tmp.path().to_str().unwrap();

        // 无 offset/limit → 原样全文（兼容旧行为，无尾注）
        let args = serde_json::json!({"path": "big.txt"}).to_string();
        let res = execute_fs_tool(
            "read",
            &args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert_eq!(res, body, "无 offset/limit 应原样返回");

        // offset=3（第 2 个「夜」起点）limit=6 → 2 个「夜」+ 尾注（未完，续读 offset=9）
        let args = serde_json::json!({"path": "big.txt", "offset": 3, "limit": 6}).to_string();
        let res = execute_fs_tool(
            "read",
            &args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.starts_with("夜夜"), "got: {res}");
        assert!(res.contains("文件共 30 bytes"), "尾注应含总大小: {res}");
        assert!(res.contains("本次返回 3..9"), "尾注应含窗口: {res}");
        assert!(
            res.contains("续读可用 offset=9"),
            "未完时应给续读位置: {res}"
        );

        // 非字符边界 offset=1 → 校正到 3；limit=100 超出 → 截到末尾，无续读提示
        let args = serde_json::json!({"path": "big.txt", "offset": 1, "limit": 100}).to_string();
        let res = execute_fs_tool(
            "read",
            &args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(
            res.starts_with(&"夜".repeat(9)),
            "边界校正后应从 3 开始: {res}"
        );
        assert!(res.contains("本次返回 3..30"), "{res}");
        assert!(!res.contains("续读"), "读到末尾不应有续读提示: {res}");

        // offset 超过文件长度 → 窗口为空，不 panic
        let args = serde_json::json!({"path": "big.txt", "offset": 999}).to_string();
        let res = execute_fs_tool(
            "read",
            &args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("本次返回 30..30"), "{res}");
    }

    #[tokio::test]
    async fn test_write_and_read_roundtrip() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("out.txt");
        let args = serde_json::json!({"path": "out.txt", "content": "hello 夜璃"}).to_string();
        let res = execute_fs_tool(
            "write",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok());
        let content = std::fs::read_to_string(&target).unwrap();
        assert_eq!(content, "hello 夜璃");
    }

    /// C：覆盖已有文件必须提示（多轮对话沿用旧文件名覆盖的透明性）。
    #[tokio::test]
    async fn test_write_overwrite_hints() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "旧内容").unwrap();
        let args = serde_json::json!({"path": "f.txt", "content": "新内容"}).to_string();
        let res = execute_fs_tool(
            "write",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        let out = res.expect("覆盖写入应成功");
        assert!(out.contains("覆盖"), "覆盖写入应提示: {out}");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
            "新内容"
        );
        // 新文件写入不提示覆盖
        let args = serde_json::json!({"path": "new.txt", "content": "x"}).to_string();
        let res = execute_fs_tool(
            "write",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(!res.unwrap().contains("覆盖"), "新文件不应提示覆盖");
    }

    /// B：read 路径不存在 → 错误附当前目录内容清单（让 agent 能向用户说明现状）。
    #[tokio::test]
    async fn test_read_missing_lists_dir_entries() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("exist_a.txt"), "a").unwrap();
        std::fs::write(tmp.path().join("exist_b.txt"), "b").unwrap();
        let args = serde_json::json!({"path": "no_such.md"}).to_string();
        let res = execute_fs_tool(
            "read",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        let err = res.unwrap_err();
        assert!(err.contains("路径不存在"), "err={err}");
        assert!(err.contains("当前目录内容"), "应附目录清单: {err}");
        assert!(
            err.contains("exist_a.txt") && err.contains("exist_b.txt"),
            "应列出实际文件: {err}"
        );
        // 不泄漏绝对路径（安全断言）
        assert!(
            !err.contains(tmp.path().to_str().unwrap()),
            "错误不得泄漏绝对路径: {err}"
        );
    }

    /// A：门禁拒绝 → 引导 ask 工具请求权限（而不是让 agent 假装能访问/直接停止）。
    #[tokio::test]
    async fn test_path_allowed_rejected_guides_ask() {
        let tmp = tempdir().unwrap();
        let outside = std::env::temp_dir().join("yeli_outside_read.txt");
        let args = serde_json::json!({"path": outside.to_string_lossy()}).to_string();
        let res = execute_fs_tool(
            "read",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        let err = res.unwrap_err();
        assert!(err.contains("不能读取桌面"), "应说明限制: {err}");
        assert!(err.contains("ask"), "应引导 ask 工具请求权限: {err}");
        assert!(
            !err.contains(tmp.path().to_str().unwrap()),
            "错误不得泄漏绝对路径: {err}"
        );
    }

    #[tokio::test]
    async fn test_write_rejects_outside() {
        let tmp = tempdir().unwrap();
        let outside = std::env::temp_dir().join("yeli_write_evil.txt");
        let args = serde_json::json!({"path": outside, "content": "x"}).to_string();
        let res = execute_fs_tool(
            "write",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_edit_replaces_once() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "aaa bbb aaa").unwrap();
        let args = serde_json::json!({"path": "f.txt", "old_string": "bbb", "new_string": "XXX"})
            .to_string();
        let res = execute_fs_tool(
            "edit",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
            "aaa XXX aaa"
        );
    }

    #[tokio::test]
    async fn test_edit_old_not_found() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "hello").unwrap();
        let args = serde_json::json!({"path": "f.txt", "old_string": "nope", "new_string": "x"})
            .to_string();
        let res = execute_fs_tool(
            "edit",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("未找到"));
    }

    #[tokio::test]
    async fn test_grep_finds_match() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("a.rs"), "fn main() {}\n").unwrap();
        std::fs::create_dir_all(tmp.path().join("node_modules")).unwrap();
        std::fs::write(
            tmp.path().join("node_modules").join("b.rs"),
            "fn main() {}\n",
        )
        .unwrap();
        let args = serde_json::json!({"pattern": "fn main", "path": "."}).to_string();
        let res = execute_fs_tool(
            "grep",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok());
        let out = res.unwrap();
        assert!(out.contains("a.rs"), "应命中 a.rs, got: {out}");
        assert!(!out.contains("node_modules"), "黑名单目录必须跳过");
    }

    #[tokio::test]
    async fn test_glob_matches_pattern() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("x.ts"), "").unwrap();
        std::fs::write(tmp.path().join("y.js"), "").unwrap();
        let args = serde_json::json!({"pattern": "**/*.ts", "path": "."}).to_string();
        let res = execute_fs_tool(
            "glob",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok());
        let out = res.unwrap();
        assert!(out.contains("x.ts"));
        assert!(!out.contains("y.js"));
    }
}
