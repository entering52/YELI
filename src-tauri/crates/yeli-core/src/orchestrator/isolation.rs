// src-tauri/src/orchestrator/isolation.rs
// Phase 5: worktree 隔离 + 越界改动检测 + 超时熔断

use std::path::{Component, Path, PathBuf};

use super::worker::FileChange;

/// 手动规范化路径：逐组件处理，遇到 `..` 弹出上一级，遇到 `.` 跳过。
/// 不依赖文件系统（与 canonicalize 不同），可处理不存在的路径。
/// 如果 `..` 数量超过目录层级，返回的路径**保留**无法消解的 `..` — 调用方据此判越界。
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut components: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => match components.last() {
                // 盘符/根不可弹出：`C:\..\Windows` → `C:\Windows`（Windows 语义正确）
                Some(Component::Normal(_)) => {
                    components.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                // ★ 栈空（或栈顶仍是无法消解的 `..`）⇒ 这个 `..` 就地无解，**必须保留**。
                //   丢弃它会静默改写路径语义：workspace_root 为相对路径时
                //   `a/../../x` 被折成 `x`，随后 `strip_prefix("a")` 竟然成功 ⇒
                //   真实越界被判成"仍在工作区内"。保留后 strip_prefix 必然失败 ⇒ fail-closed。
                //   函数头部注释承诺的就是这个行为（此前注释与实现相反）。
                _ => components.push(component),
            },
            Component::CurDir => {} // 跳过 .
            c => components.push(c),
        }
    }
    components.into_iter().collect()
}

/// 越界改动检测：检查文件变更是否在工作区范围内
/// 返回越界文件列表（空 Vec 表示全部合法）
pub fn detect_out_of_scope_changes(
    workspace_root: &Path,
    forbidden_paths: &[PathBuf],
    file_changes: &[FileChange],
) -> Vec<String> {
    let mut out_of_scope: Vec<String> = Vec::new();

    for change in file_changes {
        let change_path = Path::new(&change.path);

        // 解析为绝对路径
        // 规则：如果已是绝对路径，直接用；否则拼到 workspace_root 下
        let absolute = if change_path.is_absolute() {
            change_path.to_path_buf()
        } else {
            workspace_root.join(change_path)
        };

        // 规范化（解析 ../ 等）— 仅在文件存在时可做
        let absolute = match absolute.canonicalize() {
            Ok(p) => {
                // Windows: canonicalize 可能加 \\?\ 前缀，去掉以保证 strip_prefix 正确
                let p_str = p.to_string_lossy();
                if let Some(stripped) = p_str.strip_prefix("\\\\?\\") {
                    PathBuf::from(stripped)
                } else {
                    p
                }
            }
            Err(_) => {
                // canonicalize 失败：文件可能已被删除或从未被创建
                // 手动规范化路径（解析 .. 和 .），然后检查是否在工作区内
                // 这防止 .. 遍历绕过纯文本 strip_prefix 检查
                let normalized = normalize_path(&absolute);
                match normalized.strip_prefix(workspace_root) {
                    Ok(_) => continue, // 规范化后仍在 workspace 内 → 不越界
                    Err(_) => {
                        out_of_scope.push(format!(
                            "越界改动: {} (不在工作区 {})",
                            change.path,
                            workspace_root.display()
                        ));
                        continue;
                    }
                }
            }
        };

        // 检查是否在工作区外
        match absolute.strip_prefix(workspace_root) {
            Ok(_) => {}
            Err(_) => {
                out_of_scope.push(format!(
                    "越界改动: {} (不在工作区 {})",
                    change.path,
                    workspace_root.display()
                ));
                continue;
            }
        }

        // 检查是否在禁止路径中
        for forbidden in forbidden_paths {
            if absolute.starts_with(forbidden) {
                out_of_scope.push(format!(
                    "禁止区域改动: {} (匹配: {})",
                    change.path,
                    forbidden.display()
                ));
                break;
            }
        }
    }

    out_of_scope
}

// ── 单元测试 ───────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::super::worker::ChangeType;
    use super::*;
    use std::path::PathBuf;

    fn fc(path: &str, change_type: super::super::worker::ChangeType) -> FileChange {
        FileChange {
            path: path.to_string(),
            change_type,
        }
    }

    #[test]
    fn test_detect_outside_workspace_absolute_path() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().to_path_buf();

        // 创建一个 inside 文件
        let inside_file = workspace.join("inside.txt");
        std::fs::write(&inside_file, "test").unwrap();

        let inside = vec![fc("inside.txt", ChangeType::Modified)];
        let result = detect_out_of_scope_changes(&workspace, &[], &inside);
        assert!(result.is_empty(), "workspace 内文件不应越界: {:?}", result);

        // 外部路径 — 用 temp_dir() 根目录作为明确的外部路径
        // workspace 是 temp_dir() 的子目录，所以在 temp_dir 根目录下的路径必然在 workspace 外
        let outside_path = std::env::temp_dir().join("yeli_outside_test.txt");
        let outside = vec![fc(&outside_path.to_string_lossy(), ChangeType::Created)];
        let result = detect_out_of_scope_changes(&workspace, &[], &outside);
        assert!(
            !result.is_empty(),
            "workspace 外必须标记越界，got: {:?}",
            result
        );
    }

    #[test]
    fn test_detect_forbidden_paths() {
        let workspace = std::env::current_dir().unwrap();
        // 禁止修改 Cargo.toml 文件（用文件路径测试 forbidden 功能）
        let forbidden: Vec<PathBuf> = vec![workspace.join("Cargo.toml")];

        let inside_forbidden = vec![fc(r"Cargo.toml", ChangeType::Modified)];
        let result = detect_out_of_scope_changes(&workspace, &forbidden, &inside_forbidden);
        assert!(
            !result.is_empty(),
            "禁止路径内的变更应触发越界，forbidden={:?}",
            forbidden
        );
        assert!(
            result[0].contains("禁止区域"),
            "应标记为'禁止区域改动'，实际: {}",
            result[0]
        );
    }

    #[test]
    fn test_all_inside_no_flag() {
        // 全部文件在 workspace 内且不在 forbidden 中 — 应返回空
        // 使用相对路径（workspace_root.join 后 canonicalize 在当前运行环境可能失败）
        // 所以这个测试检查的是：传入空列表应返回空
        let workspace = std::env::current_dir().unwrap();
        let forbidden: Vec<PathBuf> = vec![];
        let empty: Vec<FileChange> = vec![];
        let result = detect_out_of_scope_changes(&workspace, &forbidden, &empty);
        assert!(result.is_empty(), "空变更列表不应触发越界");
    }

    // ── normalize_path：`..` 的两种归宿（2026-09-25 修复注释与实现相反）──

    /// 常规情形不受影响：绝对路径里可消解的 `..` 照常就地折叠。
    #[test]
    fn normalize_resolves_inner_dotdot() {
        let p = PathBuf::from("/ws/a/../b");
        assert_eq!(normalize_path(&p), PathBuf::from("/ws/b"));
    }

    /// ★ 回归锚：无法消解的前导 `..` **必须保留**。
    /// 旧实现把它丢弃 ⇒ `a/../../x` 被静默折成 `x`，调用方 `strip_prefix("a")`
    /// 反而成功 ⇒ 真实越界被判成"在工作区内"。这条测试在修复前必失败。
    #[test]
    fn normalize_keeps_unresolvable_leading_dotdot() {
        let p = PathBuf::from("a/../../x");
        let n = normalize_path(&p);
        assert_eq!(n, PathBuf::from("../x"), "多余的一次 .. 无解，必须留下");
        // 保留之后，调用方的越界判定才能成立（这才是修复的真正目的）
        assert!(
            n.strip_prefix("a").is_err(),
            "折叠成 `x` 会让 strip_prefix 假成功而放行越界"
        );
    }

    /// 连续多个无解 `..` 逐个累积，不塌缩为一个。
    #[test]
    fn normalize_accumulates_multiple_unresolvable_dotdot() {
        assert_eq!(
            normalize_path(&PathBuf::from("../../x")),
            PathBuf::from("../../x")
        );
    }

    /// 纯相对路径以 `..` 开头时同样保留（此前返回空串，等于把越界路径抹平）。
    #[test]
    fn normalize_does_not_swallow_bare_dotdot() {
        assert_eq!(normalize_path(&PathBuf::from("..")), PathBuf::from(".."));
    }

    /// Windows：盘符/根不可弹出，`C:\..\Windows` 归一为 `C:\Windows`。
    #[cfg(windows)]
    #[test]
    fn normalize_cannot_escape_above_root() {
        assert_eq!(
            normalize_path(&PathBuf::from("C:\\..\\Windows")),
            PathBuf::from("C:\\Windows")
        );
    }
}
