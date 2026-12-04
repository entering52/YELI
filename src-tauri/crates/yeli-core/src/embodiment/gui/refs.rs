// CUA ref 表 — 元素引用的生成与三重校验（设计 §7.1 门 5）
//
// ref 绑定 (hwnd, pid, 生成时刻)：gui_action 执行时三重校验（窗口句柄 + 进程 +
// TTL），任一不匹配即 RefInvalid——**绝不猜测性点击**。窗口切换即整表失效。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::model::{RefusalReason, UiNode};

/// 单个元素的绑定信息。
#[derive(Clone, Debug)]
pub struct ElementBinding {
    pub ref_id: String,
    pub hwnd: u64,
    pub pid: u32,
    pub born_at: Instant,
    /// 生成时的包围盒（坐标兜底的落点 + 越界校验基准）
    pub rect: super::model::Rect,
    pub role: String,
    pub name: String,
    pub is_password: bool,
}

/// ref 校验失败的原因。
#[derive(Clone, Debug, PartialEq)]
pub enum RefError {
    UnknownRef {
        ref_id: String,
    },
    Expired {
        ref_id: String,
        age_secs: u64,
        ttl_secs: u64,
    },
    WindowChanged {
        ref_id: String,
        expected_hwnd: u64,
        actual_hwnd: u64,
    },
    ProcessChanged {
        ref_id: String,
        expected_pid: u32,
        actual_pid: u32,
    },
}

impl RefError {
    pub fn to_reason(&self) -> RefusalReason {
        match self {
            RefError::UnknownRef { ref_id } => RefusalReason::RefInvalid {
                detail: format!("未知引用 {ref_id}（树已重取？）"),
            },
            RefError::Expired { ref_id, age_secs, ttl_secs } => RefusalReason::RefInvalid {
                detail: format!("引用 {ref_id} 已过期（{age_secs}s > TTL {ttl_secs}s）"),
            },
            RefError::WindowChanged { ref_id, expected_hwnd, actual_hwnd } => {
                RefusalReason::RefInvalid {
                    detail: format!(
                        "引用 {ref_id} 绑定窗口 0x{expected_hwnd:X} 已切换为 0x{actual_hwnd:X}"
                    ),
                }
            }
            RefError::ProcessChanged { ref_id, expected_pid, actual_pid } => {
                RefusalReason::RefInvalid {
                    detail: format!(
                        "引用 {ref_id} 绑定进程 {expected_pid} 已变为 {actual_pid}（窗口被同形窗口替换）"
                    ),
                }
            }
        }
    }
}

/// 一棵树的 ref 表（每次 capture_tree 后 reset 重建）。
pub struct RefTable {
    ttl: Duration,
    hwnd: u64,
    pid: u32,
    created_at: Instant,
    bindings: HashMap<String, ElementBinding>,
}

impl RefTable {
    /// 新树的 ref 表（旧表随之丢弃——窗口切换即失效，设计 §4.2）。
    pub fn new(hwnd: u64, pid: u32, ttl: Duration) -> Self {
        Self {
            ttl,
            hwnd,
            pid,
            created_at: Instant::now(),
            bindings: HashMap::new(),
        }
    }

    /// 注册节点，分配 e1/e2/… 编号（与树内 ref_id 一致）。
    pub fn register(&mut self, node: &UiNode) {
        self.bindings.insert(
            node.ref_id.clone(),
            ElementBinding {
                ref_id: node.ref_id.clone(),
                hwnd: self.hwnd,
                pid: self.pid,
                born_at: self.created_at,
                rect: node.rect,
                role: node.role.clone(),
                name: node.name.clone(),
                is_password: node.is_password,
            },
        );
    }

    /// 三重校验：ref 存在 + (hwnd, pid) 未变 + 未过 TTL。
    /// now 由调用方传入（可测性：测试可伪造时间流逝）。
    pub fn validate(
        &self,
        ref_id: &str,
        hwnd: u64,
        pid: u32,
        now: Instant,
    ) -> Result<&ElementBinding, RefError> {
        let b = self
            .bindings
            .get(ref_id)
            .ok_or_else(|| RefError::UnknownRef {
                ref_id: ref_id.to_string(),
            })?;
        if self.hwnd != hwnd {
            return Err(RefError::WindowChanged {
                ref_id: ref_id.to_string(),
                expected_hwnd: self.hwnd,
                actual_hwnd: hwnd,
            });
        }
        if self.pid != pid {
            return Err(RefError::ProcessChanged {
                ref_id: ref_id.to_string(),
                expected_pid: self.pid,
                actual_pid: pid,
            });
        }
        let age = now.saturating_duration_since(b.born_at);
        if age > self.ttl {
            return Err(RefError::Expired {
                ref_id: ref_id.to_string(),
                age_secs: age.as_secs(),
                ttl_secs: self.ttl.as_secs(),
            });
        }
        Ok(b)
    }

    pub fn hwnd(&self) -> u64 {
        self.hwnd
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embodiment::gui::model::Rect;

    fn node(ref_id: &str) -> UiNode {
        UiNode {
            ref_id: ref_id.to_string(),
            role: "Button".into(),
            name: "确定".into(),
            is_password: false,
            enabled: true,
            focused: false,
            rect: Rect {
                left: 10,
                top: 10,
                right: 60,
                bottom: 40,
            },
        }
    }

    fn table() -> RefTable {
        let mut t = RefTable::new(0xA1B2, 4242, Duration::from_secs(120));
        t.register(&node("e1"));
        t
    }

    #[test]
    fn validate_ok_when_fresh() {
        let t = table();
        assert!(t.validate("e1", 0xA1B2, 4242, Instant::now()).is_ok());
    }

    #[test]
    fn validate_rejects_unknown_ref() {
        let t = table();
        let e = t.validate("e99", 0xA1B2, 4242, Instant::now()).unwrap_err();
        assert!(matches!(e, RefError::UnknownRef { .. }));
    }

    #[test]
    fn validate_rejects_window_change() {
        let t = table();
        let e = t.validate("e1", 0xDEAD, 4242, Instant::now()).unwrap_err();
        assert!(matches!(e, RefError::WindowChanged { .. }));
    }

    #[test]
    fn validate_rejects_process_change() {
        let t = table();
        let e = t.validate("e1", 0xA1B2, 9999, Instant::now()).unwrap_err();
        assert!(matches!(e, RefError::ProcessChanged { .. }));
    }

    #[test]
    fn validate_rejects_expired() {
        let t = table();
        // born_at 取 created_at；伪造 now = 创建后 121s
        let now = t.created_at + Duration::from_secs(121);
        let e = t.validate("e1", 0xA1B2, 4242, now).unwrap_err();
        assert!(matches!(e, RefError::Expired { ttl_secs: 120, .. }));
    }
}
