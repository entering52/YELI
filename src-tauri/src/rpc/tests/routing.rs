//! 路由对账：`mod.rs` 的路由表、各领域模块里的分支、`FrontendCmd` 枚举三者必须逐变体一一对应。
//!
//! 编译器只对 `mod.rs` 的路由 match 做穷尽检查；领域模块里的 `dispatch` 带兜底分支，
//! 所以"路由到某领域、领域却没有这条分支"（运行期才会走到 `unrouted`）要靠这里静态拦。

use std::collections::{BTreeMap, BTreeSet};

const MOD_SRC: &str = include_str!("../mod.rs");
const DOMAIN_SRC: [(&str, &str); 6] = [
    ("chat", include_str!("../chat.rs")),
    ("im", include_str!("../im.rs")),
    ("media", include_str!("../media.rs")),
    ("orchestrator", include_str!("../orchestrator.rs")),
    ("settings", include_str!("../settings.rs")),
    ("system", include_str!("../system.rs")),
];

/// 取 `FrontendCmd::Name` 的变体名（紧跟的必须是非标识符字符）。
fn variant_names(src: &str) -> Vec<String> {
    let needle = "FrontendCmd::";
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find(needle) {
        let tail = &rest[i + needle.len()..];
        let name: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            out.push(name);
        }
        rest = &tail[name_len(&tail)..];
    }
    out
}

fn name_len(s: &str) -> usize {
    s.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .map(char::len_utf8)
        .sum()
}

/// 去掉整行注释，避免文档里提到 `FrontendCmd::X` 被算成分支。
fn code_only(src: &str) -> String {
    src.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 枚举体里的变体（4 空格缩进、首字母大写的行）。
fn enum_variants() -> BTreeSet<String> {
    // 兼容 CRLF 工作区（Windows git checkout）：统一成 LF 再切片，避免 `\n}\n` 找不到。
    let src = MOD_SRC.replace("\r\n", "\n");
    let start = src
        .find("pub enum FrontendCmd {")
        .expect("找不到 FrontendCmd 定义");
    let body = &src[start..];
    let end = body.find("\n}\n").expect("找不到 FrontendCmd 结束");
    body[..end]
        .lines()
        .filter_map(|l| {
            let t = l.strip_prefix("    ")?;
            if t.starts_with(' ') || !t.chars().next()?.is_ascii_uppercase() {
                return None;
            }
            Some(
                t.chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>(),
            )
        })
        .collect()
}

/// `mod.rs` 路由 match 里：领域名 → 路由到它的变体。
fn routed() -> BTreeMap<String, BTreeSet<String>> {
    let code = code_only(MOD_SRC);
    let start = code
        .find("async fn rpc_handler_impl")
        .expect("找不到 rpc_handler_impl");
    let body = &code[start..];
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pending: Vec<String> = Vec::new();
    for line in body.lines() {
        pending.extend(variant_names(line));
        if let Some(i) = line.find("::dispatch(") {
            let before = &line[..i];
            let dom: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            out.entry(dom).or_default().extend(pending.drain(..));
        }
    }
    out
}

/// 领域文件里真正的分支头：行首（仅缩进）的 `FrontendCmd::Name`，其后是 `{` / `=>` / 空白。
fn arms_of(src: &str) -> Vec<String> {
    code_only(src)
        .lines()
        .filter_map(|l| {
            let t = l.trim_start();
            let rest = t.strip_prefix("FrontendCmd::")?;
            if l.len() - t.len() != 8 {
                return None;
            }
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            Some(name)
        })
        .collect()
}

#[test]
fn every_variant_is_routed_exactly_once() {
    let all = enum_variants();
    assert!(all.len() >= 60, "只读到 {} 个变体，解析器塌了", all.len());
    let routed = routed();
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (dom, vs) in &routed {
        for v in vs {
            if let Some(prev) = seen.insert(v.clone(), dom.clone()) {
                panic!("变体 {v} 同时路由给 {prev} 与 {dom}");
            }
        }
    }
    let routed_all: BTreeSet<String> = seen.keys().cloned().collect();
    assert_eq!(routed_all, all, "路由表与 FrontendCmd 枚举不一致");
}

#[test]
fn domain_arms_match_the_routing_table() {
    let routed = routed();
    for (dom, src) in DOMAIN_SRC {
        let arms = arms_of(src);
        let uniq: BTreeSet<String> = arms.iter().cloned().collect();
        assert_eq!(arms.len(), uniq.len(), "{dom} 里有重复分支");
        let want = routed.get(dom).cloned().unwrap_or_default();
        assert_eq!(uniq, want, "{dom} 的分支与 mod.rs 路由给它的变体不一致");
    }
}
