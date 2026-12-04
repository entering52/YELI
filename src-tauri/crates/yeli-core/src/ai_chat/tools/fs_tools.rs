// L3 Agent 核心 — 文件系统原子工具（read/write/edit/grep/glob/apply_patch/
// delete_file/copy_files/list_files）
// 职责: workspace/app_data 内安全读写、搜索、列目录与 unified diff 应用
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

/// apply_patch 目标路径提取（供越界门判定；非法补丁 → 空，由执行器给出真正的解析错误）。
/// 与执行器同一 `parse_patch` —— 提取与执行看到的是同一批路径，不会各读一份 diff。
pub(crate) fn patch_paths(patch: &str) -> Vec<String> {
    let Ok(files) = parse_patch(patch) else {
        return Vec::new();
    };
    files
        .iter()
        .flat_map(|f| [f.old_path.clone(), f.new_path.clone()])
        .flatten()
        .filter(|p| p != "/dev/null")
        .collect()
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

// ── apply_patch：unified diff 应用（零新依赖手写 parser，支持多文件/多 hunk/新增/删除/重命名）──

/// 补丁中的一个文件块（`---`/`+++` 文件头 + 有序 hunk 列表）
struct PatchFile {
    /// 原路径（`--- /dev/null` 表示新增时为 None）
    old_path: Option<String>,
    /// 新路径（`+++ /dev/null` 表示删除时为 None）
    new_path: Option<String>,
    /// 有序 hunk 列表
    hunks: Vec<Hunk>,
}

/// 单个 hunk（`@@ -S,C +S,C @@`）
struct Hunk {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    /// hunk 行（上下文/删除/新增，按序）
    lines: Vec<HunkLine>,
}

/// hunk 内的行
enum HunkLine {
    Context(String),
    Delete(String),
    Add(String),
}

/// 补丁文件块的操作类型
enum PatchOp {
    Add,
    Delete,
    Modify,
    Rename,
}

impl PatchFile {
    /// 由路径推导操作类型：old/new 路径的存在与异同决定 add/delete/modify/rename
    fn operation(&self) -> Result<PatchOp, String> {
        match (&self.old_path, &self.new_path) {
            (None, Some(_)) => Ok(PatchOp::Add),
            (Some(_), None) => Ok(PatchOp::Delete),
            (Some(old), Some(new)) if old == new => Ok(PatchOp::Modify),
            (Some(_), Some(_)) => Ok(PatchOp::Rename),
            (None, None) => Err("补丁文件块缺少目标路径".to_string()),
        }
    }
}

/// 剥掉 diff 路径的 `a/`/`b/` 前缀
fn strip_diff_prefix(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("a/") {
        return rest.to_string();
    }
    if let Some(rest) = p.strip_prefix("b/") {
        return rest.to_string();
    }
    p.to_string()
}

/// 解析 `@@ -S,C +S,C @@`（容错：单侧 S 无 ,count，count 缺省 1）
fn parse_hunk_header(line: &str) -> Result<Hunk, String> {
    let body = line.strip_prefix("@@").ok_or("hunk 头格式错误")?;
    let end = body.find("@@").ok_or("hunk 头格式错误")?;
    let range = body[..end].trim();
    let parts: Vec<&str> = range.split_whitespace().collect();
    if parts.len() != 2 {
        return Err("hunk 头格式错误".to_string());
    }
    let (old_start, old_count) = parse_range(parts[0])?;
    let (new_start, new_count) = parse_range(parts[1])?;
    Ok(Hunk {
        old_start,
        old_count,
        new_start,
        new_count,
        lines: Vec::new(),
    })
}

fn parse_range(s: &str) -> Result<(usize, usize), String> {
    let body = s.get(1..).ok_or("hunk 范围格式错误")?;
    if let Some((start, count)) = body.split_once(',') {
        let start: usize = start
            .trim()
            .parse()
            .map_err(|_| "hunk 行号解析失败".to_string())?;
        let count: usize = count
            .trim()
            .parse()
            .map_err(|_| "hunk 行数解析失败".to_string())?;
        Ok((start, count))
    } else {
        let start: usize = body
            .trim()
            .parse()
            .map_err(|_| "hunk 行号解析失败".to_string())?;
        Ok((start, 1))
    }
}

/// 冲刷当前文件块：cur 存在则入列；reset_meta=true 且仅剩 rename 元数据时生成 rename-only 块
fn finalize_file(
    files: &mut Vec<PatchFile>,
    cur: &mut Option<PatchFile>,
    rename_from: &mut Option<String>,
    rename_to: &mut Option<String>,
    reset_meta: bool,
) {
    if let Some(f) = cur.take() {
        files.push(f);
    } else if reset_meta {
        let from = rename_from.take().unwrap_or_default();
        let to = rename_to.take().unwrap_or_default();
        if !from.is_empty() && !to.is_empty() {
            files.push(PatchFile {
                old_path: Some(from),
                new_path: Some(to),
                hunks: Vec::new(),
            });
        }
    }
    if reset_meta {
        *rename_from = None;
        *rename_to = None;
    }
}

/// 解析 unified diff 文本为文件块列表
fn parse_patch(patch: &str) -> Result<Vec<PatchFile>, String> {
    let mut files: Vec<PatchFile> = Vec::new();
    let mut cur: Option<PatchFile> = None;
    let mut rename_from: Option<String> = None;
    let mut rename_to: Option<String> = None;

    for raw_line in patch.split('\n') {
        // 统一剥离行尾 \r（兼容 CRLF 传输；目标文件为 CRLF 时内容匹配会失败，属手写子集限制）
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue; // 空行（文件间分隔）
        }
        if line.starts_with("diff --git ") {
            finalize_file(&mut files, &mut cur, &mut rename_from, &mut rename_to, true);
            continue;
        }
        if let Some(rest) = line.strip_prefix("rename from ") {
            rename_from = Some(rest.trim().to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("rename to ") {
            rename_to = Some(rest.trim().to_string());
            continue;
        }
        // 其余元数据行（new/deleted file mode、index、similarity、copy from/to）忽略
        if line.starts_with("new file mode ")
            || line.starts_with("deleted file mode ")
            || line.starts_with("index ")
            || line.starts_with("similarity index ")
            || line.starts_with("copy from ")
            || line.starts_with("copy to ")
        {
            continue;
        }
        if line.starts_with("--- ") {
            finalize_file(
                &mut files,
                &mut cur,
                &mut rename_from,
                &mut rename_to,
                false,
            );
            let raw_path = line.get(4..).unwrap_or("").trim();
            let old_path = if raw_path == "/dev/null" {
                None
            } else {
                Some(strip_diff_prefix(raw_path))
            };
            cur = Some(PatchFile {
                old_path,
                new_path: None,
                hunks: Vec::new(),
            });
            continue;
        }
        if line.starts_with("+++ ") {
            let raw_path = line.get(4..).unwrap_or("").trim();
            let new_path = if raw_path == "/dev/null" {
                None
            } else {
                Some(strip_diff_prefix(raw_path))
            };
            let f = cur.as_mut().ok_or("+++ 前缺少 --- 文件头")?;
            f.new_path = new_path;
            continue;
        }
        if line.starts_with("@@") {
            let hunk = parse_hunk_header(line)?;
            cur.as_mut().ok_or("@@ 前缺少文件头")?.hunks.push(hunk);
            continue;
        }
        if line.starts_with("\\ No newline at end of file") {
            continue; // 忽略行尾换行标记
        }
        // 内容行（空格=上下文、-=删、+=增）
        let f = cur.as_mut().ok_or("补丁行缺少文件头")?;
        let hunk = f.hunks.last_mut().ok_or("补丁行缺少 hunk 头")?;
        if let Some(rest) = line.strip_prefix('+') {
            hunk.lines.push(HunkLine::Add(rest.to_string()));
        } else if let Some(rest) = line.strip_prefix('-') {
            hunk.lines.push(HunkLine::Delete(rest.to_string()));
        } else if let Some(rest) = line.strip_prefix(' ') {
            hunk.lines.push(HunkLine::Context(rest.to_string()));
        } else {
            return Err(format!(
                "无法解析补丁行: {}",
                line.chars().take(60).collect::<String>()
            ));
        }
    }
    finalize_file(&mut files, &mut cur, &mut rename_from, &mut rename_to, true);
    Ok(files)
}

/// 错误文案中的路径显示：绝对路径脱敏为「目标」，相对路径原样（R 级：错误不泄漏绝对路径）
fn safe_path(path: &str) -> String {
    if Path::new(path).is_absolute() {
        String::from("目标")
    } else {
        path.to_string()
    }
}

/// 应用单个 hunk 到行向量（旧行定位 + 上下文/删除行精确匹配；任何不匹配即 Err，不产生副作用）
fn apply_one_hunk(lines: &mut Vec<String>, hunk: &Hunk) -> Result<(), String> {
    let start = hunk.old_start.saturating_sub(1);
    if start > lines.len() {
        return Err("hunk 起始行号超出文件行数".to_string());
    }
    let mut pos = start;
    let mut out: Vec<String> = Vec::new();
    for hline in &hunk.lines {
        match hline {
            HunkLine::Context(s) => {
                if pos >= lines.len() || lines[pos] != *s {
                    return Err(format!("行 {} 上下文内容不匹配", pos + 1));
                }
                out.push(lines[pos].clone());
                pos += 1;
            }
            HunkLine::Delete(s) => {
                if pos >= lines.len() || lines[pos] != *s {
                    return Err(format!("行 {} 待删除内容不匹配", pos + 1));
                }
                pos += 1;
            }
            HunkLine::Add(s) => {
                out.push(s.clone());
            }
        }
    }
    let consumed = pos - start;
    if consumed != hunk.old_count {
        return Err(format!(
            "hunk 旧行数不符：期望 {} 实际 {}",
            hunk.old_count, consumed
        ));
    }
    if out.len() != hunk.new_count {
        return Err(format!(
            "hunk 新行数不符：期望 {} 实际 {}",
            hunk.new_count,
            out.len()
        ));
    }
    // 新行位置自洽：最后一新行必须落在结果文件内（new_start/new_count 与内容行数互相印证）
    if hunk.new_count > 0 {
        let final_len = lines.len() - consumed + out.len();
        if final_len < hunk.new_start + hunk.new_count - 1 {
            return Err("hunk 新起始行号与内容行数不一致".to_string());
        }
    }
    lines.splice(start..pos, out);
    Ok(())
}

/// 将 hunks 应用到文件内容：先在内存中全部校验，任一失败返回 Err（文件不被写盘，原子性）
fn apply_hunks_to_content(content: &str, hunks: &[Hunk]) -> Result<String, String> {
    let mut lines: Vec<String> = if content.is_empty() {
        Vec::new()
    } else {
        content.split('\n').map(|s| s.to_string()).collect()
    };
    // 逆序应用：后 hunk 的 old_start 参照原文件，先改后面位置不影响前面的定位
    for hunk in hunks.iter().rev() {
        apply_one_hunk(&mut lines, hunk)?;
    }
    Ok(lines.join("\n"))
}

/// 原子移动文件（std::fs::rename，同卷；跨卷失败会报错）
async fn rename_file(from: &Path, to: &Path) -> Result<(), String> {
    let from = from.to_path_buf();
    let to = to.to_path_buf();
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            std::fs::rename(&from, &to).map_err(|e| format!("移动失败: {}", e))?;
            Ok(())
        }),
    )
    .await
    .map_err(|_| "移动超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

async fn delete_file(path: &Path) -> Result<(), String> {
    let p = path.to_path_buf();
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            std::fs::remove_file(&p).map_err(|e| format!("删除失败: {}", e))?;
            Ok(())
        }),
    )
    .await
    .map_err(|_| "删除超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

/// apply_patch 工具：应用 unified diff 到 workspace/app_data 内文件。
/// 逐文件：先内存校验全部 hunk，再原子写盘；多文件间任一失败不回滚已成功文件（v1 限制）。
async fn apply_patch(
    patch: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let files = parse_patch(patch)?;
    if files.is_empty() {
        return Err("补丁为空".to_string());
    }
    let mut modified = 0usize;
    let mut added = 0usize;
    let mut deleted = 0usize;
    let mut renamed = 0usize;

    for pf in &files {
        match pf.operation()? {
            PatchOp::Add => {
                let path = pf.new_path.as_deref().unwrap_or_default();
                let p = path_allowed(workspace, app_data, path, grant)?;
                if p.exists() {
                    return Err(format!("新增文件 {} 已存在", safe_path(path)));
                }
                if let Some(parent) = p.parent() {
                    if !parent.is_dir() {
                        return Err(format!("新增文件 {} 的父目录不存在", safe_path(path)));
                    }
                }
                let new_content = apply_hunks_to_content("", &pf.hunks)?;
                write_file(&p, &new_content).await?;
                added += 1;
            }
            PatchOp::Delete => {
                let path = pf.old_path.as_deref().unwrap_or_default();
                let p = path_allowed(workspace, app_data, path, grant)?;
                if !p.exists() {
                    return Err(format!("删除文件 {} 不存在", safe_path(path)));
                }
                // 删除前应用 hunks 校验内容匹配，再移除文件
                if !pf.hunks.is_empty() {
                    let content = read_file(&p).await?;
                    apply_hunks_to_content(&content, &pf.hunks)?;
                }
                delete_file(&p).await?;
                deleted += 1;
            }
            PatchOp::Rename => {
                let old = pf.old_path.as_deref().unwrap_or_default();
                let new = pf.new_path.as_deref().unwrap_or_default();
                let p_old = path_allowed(workspace, app_data, old, grant)?;
                let p_new = path_allowed(workspace, app_data, new, grant)?;
                if !p_old.exists() {
                    return Err(format!("重命名源文件 {} 不存在", safe_path(old)));
                }
                if p_new.exists() {
                    return Err(format!("重命名目标 {} 已存在", safe_path(new)));
                }
                if let Some(parent) = p_new.parent() {
                    if !parent.is_dir() {
                        return Err(format!("重命名目标 {} 的父目录不存在", safe_path(new)));
                    }
                }
                if pf.hunks.is_empty() {
                    rename_file(&p_old, &p_new).await?;
                } else {
                    // 重命名 + 修改：先对新内容原子写盘，再删源文件（非单原子操作，v1 限制）
                    let content = read_file(&p_old).await?;
                    let new_content = apply_hunks_to_content(&content, &pf.hunks)?;
                    write_file(&p_new, &new_content).await?;
                    delete_file(&p_old).await?;
                }
                renamed += 1;
            }
            PatchOp::Modify => {
                let path = pf.old_path.as_deref().unwrap_or_default();
                let p = path_allowed(workspace, app_data, path, grant)?;
                if !p.exists() {
                    return Err(format!("文件 {} 不存在", safe_path(path)));
                }
                let content = read_file(&p).await?;
                let new_content = apply_hunks_to_content(&content, &pf.hunks)?;
                write_file(&p, &new_content).await?;
                modified += 1;
            }
        }
    }
    Ok(format!(
        "已应用补丁：修改 {} 个文件 / 新增 {} / 删除 {} / 重命名 {}",
        modified, added, deleted, renamed
    ))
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

// ── delete_file / copy_files / list_files（2026-09-13 批量 2）──

/// 递归统计目录条目数（文件+子目录，封顶 cap 防巨型目录统计本身超时——仅用于删除回报）
fn count_entries(root: &Path, cap: usize) -> usize {
    let mut count = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            count += 1;
            if count >= cap {
                return count;
            }
            if entry.path().is_dir() {
                stack.push(entry.path());
            }
        }
    }
    count
}

/// 递归删除目录（spawn_blocking + 30s 超时，与 read_file 同模式）
async fn remove_dir_recursive(path: &Path) -> Result<(), String> {
    let p = path.to_path_buf();
    timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            std::fs::remove_dir_all(&p).map_err(|e| format!("删除文件夹失败: {}", e))
        }),
    )
    .await
    .map_err(|_| "删除超时 (30s)".to_string())?
    .map_err(|e| e.to_string())?
}

/// 递归复制目录，返回复制的文件数（同步 IO，调用方须包 spawn_blocking）
fn copy_dir_sync(src: &Path, dst: &Path) -> Result<u64, String> {
    let mut copied = 0u64;
    std::fs::create_dir_all(dst).map_err(|e| format!("创建目标目录失败: {}", e))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("读取源目录失败: {}", e))?;
    for entry in entries.flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copied += copy_dir_sync(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(|e| format!("复制文件失败: {}", e))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// 单个复制/移动条目（copy_files 批处理单元）：
/// 源必须存在、目标必须不存在（**拒绝覆盖**——静默覆盖是数据丢失面，v1 不做）；
/// move 优先 rename（同卷原子），失败回退复制+删源（跨卷场景）。
async fn copy_one(
    workspace: &str,
    app_data: &Path,
    source: &str,
    target: &str,
    is_move: bool,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let src = path_allowed(workspace, app_data, source, grant)?;
    let dst = path_allowed(workspace, app_data, target, grant)?;
    if !src.exists() {
        return Err(format!("源不存在：{}", safe_path(source)));
    }
    if dst.exists() {
        return Err(format!("目标已存在（未覆盖）：{}", safe_path(target)));
    }
    if src == dst {
        return Err("源与目标相同".to_string());
    }
    // 防呆：目录不能移进自己内部（D:\a → D:\a\b 会无限递归/数据损坏）
    if src.is_dir() && is_path_under(&src, &dst) {
        return Err("目标位于源目录内部，无法复制/移动到自身里".to_string());
    }
    if let Some(parent) = dst.parent() {
        let parent = parent.to_path_buf();
        if !parent.is_dir() {
            tokio::task::spawn_blocking(move || std::fs::create_dir_all(parent))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("创建目标父目录失败: {}", e))?;
        }
    }
    let verb = if is_move { "移动" } else { "复制" };
    let kind = if src.is_dir() { "文件夹" } else { "文件" };
    if is_move {
        let (s, d) = (src.clone(), dst.clone());
        let renamed = timeout(
            Duration::from_secs(30),
            tokio::task::spawn_blocking(move || std::fs::rename(&s, &d)),
        )
        .await
        .map_err(|_| "移动超时 (30s)".to_string())?
        .map_err(|e| e.to_string())?
        .is_ok();
        if renamed {
            return Ok(format!("已{verb}{kind}：{}", safe_path(target)));
        }
        // rename 失败（多为跨卷）→ 回退复制 + 删源
    }
    let (s, d) = (src.clone(), dst.clone());
    let copied_files = timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || -> Result<u64, String> {
            if s.is_dir() {
                copy_dir_sync(&s, &d)
            } else {
                std::fs::copy(&s, &d).map_err(|e| format!("复制失败: {}", e))?;
                Ok(1)
            }
        }),
    )
    .await
    .map_err(|_| format!("{verb}超时 (30s)"))?
    .map_err(|e| e.to_string())??;
    if is_move {
        // 复制成功后才删源；删失败只报残留（数据已在目标，无丢失面）
        if src.is_dir() {
            remove_dir_recursive(&src).await?;
        } else {
            delete_file(&src).await?;
        }
        return Ok(format!(
            "已{verb}{kind}（{} 个文件）：{}",
            copied_files,
            safe_path(target)
        ));
    }
    Ok(format!(
        "已{verb}{kind}（{} 个文件）：{}",
        copied_files,
        safe_path(target)
    ))
}

/// 递归收集目录清单（含目录，目录带 / 后缀；跳过黑名单目录；depth=剩余可下潜层数）
fn walk_listing(root: &Path, base: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut names: Vec<_> = entries.flatten().collect();
    names.sort_by_key(|e| e.file_name());
    for entry in names {
        let path = entry.path();
        let is_dir = path.is_dir();
        let rel = path
            .strip_prefix(base)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if is_dir {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if BLACKLIST_DIRS.contains(&name.as_str()) {
                continue;
            }
            out.push(format!("{rel}/"));
            if depth > 0 {
                walk_listing(&path, base, depth - 1, out);
            }
        } else {
            out.push(rel);
        }
    }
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
        "apply_patch" => {
            let patch = v["patch"].as_str().ok_or("缺少 patch 参数")?;
            apply_patch(patch, workspace, app_data, grant).await
        }
        "delete_file" => {
            let path = v["path"].as_str().ok_or("缺少 path 参数")?;
            let p = path_allowed(workspace, app_data, path, grant)?;
            // 防呆：工作区根 / 应用数据根本身不可删——递归删整个工作区是不可逆灾难，
            // 即使用户在确认门点了允许，这层也不放行（纵深防御，门禁在工具内部）
            let ws_root = crate::orchestrator::isolation::normalize_path(&PathBuf::from(workspace));
            let app_root = crate::orchestrator::isolation::normalize_path(&app_data.to_path_buf());
            if p == ws_root || p == app_root {
                return Err(
                    "不允许删除工作区或应用数据根目录本身，请指定其中的具体文件或子目录"
                        .to_string(),
                );
            }
            if !p.exists() {
                return Err(format!("路径不存在：{}", safe_path(path)));
            }
            if p.is_dir() {
                let count = count_entries(&p, 10001);
                remove_dir_recursive(&p).await?;
                if count >= 10001 {
                    Ok("已删除文件夹（含 10000+ 个条目）".to_string())
                } else {
                    Ok(format!("已删除文件夹（含 {} 个条目）", count))
                }
            } else {
                delete_file(&p).await?;
                Ok(format!("已删除文件：{}", safe_path(path)))
            }
        }
        "copy_files" => {
            let items = v["items"].as_array().ok_or("缺少 items 数组")?;
            if items.is_empty() {
                return Err("items 为空，至少一项 {source, target}".to_string());
            }
            if items.len() > 50 {
                return Err(format!("一次最多 50 项（当前 {} 项），请分批", items.len()));
            }
            let is_move = v["move"].as_bool().unwrap_or(false);
            let verb = if is_move { "移动" } else { "复制" };
            let mut ok_count = 0usize;
            let mut failures: Vec<String> = Vec::new();
            for (i, it) in items.iter().enumerate() {
                let source = it["source"].as_str().unwrap_or("");
                let target = it["target"].as_str().unwrap_or("");
                if source.is_empty() || target.is_empty() {
                    failures.push(format!("#{} 缺少 source/target", i + 1));
                    continue;
                }
                // 逐条独立执行：单条失败不影响其余条目（非原子批处理，v1 限制，
                // 明细全部汇报给 LLM 由其决定重试/放弃）
                match copy_one(workspace, app_data, source, target, is_move, grant).await {
                    Ok(_) => ok_count += 1,
                    Err(e) => failures.push(format!("#{} {} → {}: {}", i + 1, source, target, e)),
                }
            }
            let mut summary = format!("已{} {} 项", verb, ok_count);
            if !failures.is_empty() {
                summary.push_str(&format!(
                    "；失败 {} 项：{}",
                    failures.len(),
                    failures.join("；")
                ));
            }
            Ok(summary)
        }
        "list_files" => {
            let path = v["path"].as_str().unwrap_or(".");
            let depth = v["depth"].as_u64().unwrap_or(1).clamp(1, 8) as usize;
            let filter = v["filter"].as_str();
            let offset = v["offset"].as_u64().unwrap_or(0) as usize;
            let limit = v["limit"].as_u64().unwrap_or(200).min(200) as usize;
            let root = path_allowed(workspace, app_data, path, grant)?;
            if !root.is_dir() {
                return Err("路径不存在或不是目录".to_string());
            }
            let filter = filter.map(|s| s.to_string());
            timeout(
                Duration::from_secs(30),
                tokio::task::spawn_blocking(move || -> Result<String, String> {
                    let mut all: Vec<String> = Vec::new();
                    walk_listing(&root, &root, depth.saturating_sub(1), &mut all);
                    // filter：大小写不敏感正则，匹配相对路径（目录含 / 后缀）
                    if let Some(f) = &filter {
                        let re = Regex::new(&format!("(?i){f}"))
                            .map_err(|e| format!("filter 正则无效: {}", e))?;
                        all.retain(|rel| re.is_match(rel));
                    }
                    let total = all.len();
                    if total == 0 {
                        return Ok("无匹配条目".to_string());
                    }
                    let start = offset.min(total);
                    let end = (start + limit).min(total);
                    let mut out = format!(
                        "共 {} 条（显示 {}..{}）：\n{}",
                        total,
                        start + 1,
                        end,
                        all[start..end].join("\n")
                    );
                    if end < total {
                        out.push_str(&format!("\n（未完；续翻可用 offset={end}）"));
                    }
                    Ok(out)
                }),
            )
            .await
            .map_err(|_| "列目录超时 (30s)".to_string())?
            .map_err(|e| e.to_string())?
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

    // ── apply_patch（2026-08-11）──

    #[test]
    fn test_parse_patch_single_hunk() {
        let patch = "--- a/foo.txt\n+++ b/foo.txt\n@@ -1,2 +1,2 @@\n a\n-old\n+new\n";
        let files = parse_patch(patch).unwrap();
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.old_path.as_deref(), Some("foo.txt"));
        assert_eq!(f.new_path.as_deref(), Some("foo.txt"));
        assert_eq!(f.hunks.len(), 1);
        let h = &f.hunks[0];
        assert_eq!(
            (h.old_start, h.old_count, h.new_start, h.new_count),
            (1, 2, 1, 2)
        );
        assert_eq!(h.lines.len(), 3);
    }

    #[test]
    fn test_parse_patch_multi_hunk() {
        let patch =
            "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n-a\n+b\n@@ -5,1 +5,2 @@\n old5\n+new5\n";
        let files = parse_patch(patch).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].hunks.len(), 2);
        assert_eq!(files[0].hunks[1].old_start, 5);
        assert_eq!(files[0].hunks[1].new_count, 2);
    }

    #[test]
    fn test_parse_patch_multi_file() {
        let patch = "--- a/x.txt\n+++ b/x.txt\n@@ -1 +1 @@\n-x\n+y\n--- a/y.txt\n+++ b/y.txt\n@@ -1 +1 @@\n-y\n+z\n";
        let files = parse_patch(patch).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].old_path.as_deref(), Some("x.txt"));
        assert_eq!(files[1].old_path.as_deref(), Some("y.txt"));
    }

    #[test]
    fn test_parse_patch_new_file() {
        let patch =
            "new file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+world\n";
        let files = parse_patch(patch).unwrap();
        let f = &files[0];
        assert!(f.old_path.is_none());
        assert_eq!(f.new_path.as_deref(), Some("new.txt"));
        assert_eq!((f.hunks[0].old_start, f.hunks[0].old_count), (0, 0));
    }

    #[test]
    fn test_parse_patch_deleted_file() {
        let patch =
            "deleted file mode 100644\n--- a/old.txt\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-gone\n";
        let files = parse_patch(patch).unwrap();
        let f = &files[0];
        assert_eq!(f.old_path.as_deref(), Some("old.txt"));
        assert!(f.new_path.is_none());
    }

    #[test]
    fn test_parse_patch_rename() {
        let patch = "similarity index 100%\nrename from old_name.txt\nrename to new_name.txt\n";
        let files = parse_patch(patch).unwrap();
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.old_path.as_deref(), Some("old_name.txt"));
        assert_eq!(f.new_path.as_deref(), Some("new_name.txt"));
        assert!(f.hunks.is_empty());
    }

    #[test]
    fn test_parse_hunk_single_side() {
        // 单侧 S 无 ,count：count 缺省 1
        let files = parse_patch("--- a/f\n+++ b/f\n@@ -3 +4,2 @@\n c\n+add\n").unwrap();
        let h = &files[0].hunks[0];
        assert_eq!(
            (h.old_start, h.old_count, h.new_start, h.new_count),
            (3, 1, 4, 2)
        );
    }

    #[tokio::test]
    async fn test_apply_patch_utf8() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "你好\n世界\n").unwrap();
        let patch = "--- a/f.txt\n+++ b/f.txt\n@@ -1,2 +1,2 @@\n 你好\n-世界\n+夜璃\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok(), "apply failed: {:?}", res);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
            "你好\n夜璃\n"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_multi_hunk() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let patch =
            "--- a/f.txt\n+++ b/f.txt\n@@ -1,1 +1,1 @@\n-l1\n+A\n@@ -5,1 +5,2 @@\n l5\n+B\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok(), "apply failed: {:?}", res);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
            "A\nl2\nl3\nl4\nl5\nB\n"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_new_file() {
        let tmp = tempdir().unwrap();
        let patch =
            "new file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+夜璃\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok(), "apply failed: {:?}", res);
        assert!(res.unwrap().contains("新增 1"));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("new.txt")).unwrap(),
            "hello\n夜璃"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_delete_file() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("gone.txt"), "bye\n").unwrap();
        let patch =
            "deleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-bye\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok(), "apply failed: {:?}", res);
        assert!(res.unwrap().contains("删除 1"));
        assert!(!tmp.path().join("gone.txt").exists());
    }

    #[tokio::test]
    async fn test_apply_patch_rename() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("old.txt"), "data\n").unwrap();
        let patch = "similarity index 100%\nrename from old.txt\nrename to new.txt\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok(), "apply failed: {:?}", res);
        assert!(res.unwrap().contains("重命名 1"));
        assert!(!tmp.path().join("old.txt").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("new.txt")).unwrap(),
            "data\n"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_rename_with_modify() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("old.txt"), "a\nb\n").unwrap();
        let patch = "similarity index 50%\nrename from old.txt\nrename to new.txt\n--- a/old.txt\n+++ b/new.txt\n@@ -1,2 +1,2 @@\n-a\n+Z\n b\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_ok(), "apply failed: {:?}", res);
        assert!(!tmp.path().join("old.txt").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("new.txt")).unwrap(),
            "Z\nb\n"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_rejects_traversal() {
        let tmp = tempdir().unwrap();
        let patch = "--- a/../escape.txt\n+++ b/../escape.txt\n@@ -1 +1 @@\n-x\n+y\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert!(
            !err.contains(tmp.path().to_str().unwrap()),
            "错误不得泄漏绝对路径: {err}"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_rejects_absolute_outside() {
        let tmp = tempdir().unwrap();
        let outside = std::env::temp_dir().join("yeli_apply_patch_outside.txt");
        let patch = format!(
            "--- a/{}\n+++ b/{}\n@@ -1 +1 @@\n-x\n+y\n",
            outside.display(),
            outside.display()
        );
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_apply_patch_hunk_mismatch_rollback() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "original\ncontent\n").unwrap();
        // patch 期望第 1 行为 WRONG，实际是 original → 不匹配 → Err 且文件未被污染
        let patch = "--- a/f.txt\n+++ b/f.txt\n@@ -1,1 +1,1 @@\n-WRONG\n+changed\n";
        let args = serde_json::json!({"patch": patch}).to_string();
        let res = execute_fs_tool(
            "apply_patch",
            &args,
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
            "original\ncontent\n"
        );
    }

    #[tokio::test]
    async fn test_apply_patch_missing_param() {
        let tmp = tempdir().unwrap();
        let res = execute_fs_tool(
            "apply_patch",
            "{}",
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("patch"));
    }

    // ── delete_file / copy_files / list_files（2026-09-13 批量 2）──

    #[tokio::test]
    async fn test_delete_file_removes_file_and_dir() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "x").unwrap();
        let res = execute_fs_tool(
            "delete_file",
            r#"{"path":"a.txt"}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.unwrap().contains("已删除文件"));
        assert!(!tmp.path().join("a.txt").exists());

        // 目录递归删除 + 条目计数
        std::fs::create_dir_all(tmp.path().join("sub/inner")).unwrap();
        std::fs::write(tmp.path().join("sub/inner/b.txt"), "y").unwrap();
        let res = execute_fs_tool(
            "delete_file",
            r#"{"path":"sub"}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        let out = res.unwrap();
        assert!(out.contains("已删除文件夹"), "{out}");
        assert!(out.contains("2 个条目"), "inner/ + b.txt 计 2 条: {out}");
        assert!(!tmp.path().join("sub").exists());
    }

    #[tokio::test]
    async fn test_delete_file_rejects_workspace_root_and_missing() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        // 工作区根本身不可删（. 解析为 workspace 根）
        let res = execute_fs_tool(
            "delete_file",
            r#"{"path":"."}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        let err = res.unwrap_err();
        assert!(err.contains("根目录"), "{err}");
        // 不存在
        let res = execute_fs_tool(
            "delete_file",
            r#"{"path":"nope.txt"}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.unwrap_err().contains("不存在"));
        // 越界（门禁统一拒绝）
        let outside = std::env::temp_dir().join("yeli_delete_outside.txt");
        let args = serde_json::json!({"path": outside}).to_string();
        let res = execute_fs_tool(
            "delete_file",
            &args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_copy_files_copy_move_and_refuse_overwrite() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        std::fs::create_dir_all(tmp.path().join("src_dir")).unwrap();
        std::fs::write(tmp.path().join("src_dir/f.txt"), "data").unwrap();
        std::fs::write(tmp.path().join("single.txt"), "one").unwrap();

        // 复制：文件 + 目录（父目录自动创建）
        let args = r#"{"items":[{"source":"single.txt","target":"out/single_copy.txt"},{"source":"src_dir","target":"out/dir_copy"}]}"#;
        let res = execute_fs_tool(
            "copy_files",
            args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("已复制 2 项"), "{res}");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("out/dir_copy/f.txt")).unwrap(),
            "data"
        );
        assert!(tmp.path().join("single.txt").exists(), "复制后源应保留");

        // 移动：源消失、目标出现
        let args = r#"{"items":[{"source":"single.txt","target":"moved.txt"}],"move":true}"#;
        let res = execute_fs_tool(
            "copy_files",
            args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("已移动 1 项"), "{res}");
        assert!(!tmp.path().join("single.txt").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("moved.txt")).unwrap(),
            "one"
        );

        // 目标已存在 → 该条失败但不影响其他条目（部分成功汇报）
        let args = r#"{"items":[{"source":"moved.txt","target":"out/single_copy.txt"},{"source":"moved.txt","target":"ok2.txt"}]}"#;
        let res = execute_fs_tool(
            "copy_files",
            args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("已复制 1 项"), "{res}");
        assert!(res.contains("失败 1 项"), "{res}");
        assert!(res.contains("目标已存在"), "{res}");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("out/single_copy.txt")).unwrap(),
            "one"
        );
    }

    #[tokio::test]
    async fn test_copy_files_rejects_bad_params_and_self_nesting() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        std::fs::create_dir_all(tmp.path().join("d")).unwrap();
        // 目录移进自身内部
        let args = r#"{"items":[{"source":"d","target":"d/inner"}],"move":true}"#;
        let res = execute_fs_tool(
            "copy_files",
            args,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("失败 1 项"), "{res}");
        assert!(res.contains("自身"), "{res}");
        // 空 items
        let res = execute_fs_tool(
            "copy_files",
            r#"{"items":[]}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_list_files_depth_filter_pagination() {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        std::fs::create_dir_all(tmp.path().join("sub/deep")).unwrap();
        std::fs::write(tmp.path().join("top.txt"), "t").unwrap();
        std::fs::write(tmp.path().join("sub/mid.rs"), "m").unwrap();
        std::fs::write(tmp.path().join("sub/deep/bottom.md"), "b").unwrap();
        std::fs::create_dir_all(tmp.path().join("node_modules/pkg")).unwrap();
        std::fs::write(tmp.path().join("node_modules/pkg/x.js"), "x").unwrap();

        // depth=1（默认）：只列一层，不含 sub/deep 内容；黑名单目录不出现
        let res = execute_fs_tool(
            "list_files",
            r#"{}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("top.txt"), "{res}");
        assert!(res.contains("sub/"), "目录应带 / 后缀: {res}");
        assert!(!res.contains("mid.rs"), "depth=1 不下潜: {res}");
        assert!(!res.contains("node_modules"), "黑名单目录跳过: {res}");

        // depth=3：下潜到底
        let res = execute_fs_tool(
            "list_files",
            r#"{"depth":3}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("sub/mid.rs"), "{res}");
        assert!(res.contains("sub/deep/bottom.md"), "{res}");

        // filter：大小写不敏感正则
        let res = execute_fs_tool(
            "list_files",
            r#"{"depth":3,"filter":"\\.RS$"}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(res.contains("sub/mid.rs"), "{res}");
        assert!(!res.contains("top.txt"), "{res}");

        // 分页：limit=2 + offset 续翻
        let page1 = execute_fs_tool(
            "list_files",
            r#"{"depth":3,"limit":2}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert!(page1.contains("续翻可用 offset=2"), "{page1}");
        let page2 = execute_fs_tool(
            "list_files",
            r#"{"depth":3,"limit":2,"offset":2}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await
        .unwrap();
        assert_ne!(page1, page2);
        assert!(!page2.contains("显示 1..2"), "{page2}");

        // 非目录报错
        let res = execute_fs_tool(
            "list_files",
            r#"{"path":"top.txt"}"#,
            ws,
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        assert!(res.unwrap_err().contains("不是目录"));
    }
}
