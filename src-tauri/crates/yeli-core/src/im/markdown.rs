//! Markdown → 纯文本（IM 出站格式适配；移植自前端 `router.ts::markdownToPlain`，阶段四 Commit 1）。
//!
//! QQ / 微信等 IM 渠道不渲染 Markdown，模型回复里的标记符号（`**`、`` ` ``、`#`、`[]()` 等）
//! 会以原文露出。本函数保守转换——只移除标记符号、保留内容与换行/列表结构：
//! - 代码块围栏 ``` 行去掉（内容保留）；行内代码去反引号包裹；
//! - 标题 `#`/`##` → 去前缀；引用 `>` → 去前缀；水平线 `---`/`***` → `—`；
//! - 无序列表（`-` / `*` / `+` 开头）→ `•`；有序列表 `1.` 保留（本身可读）；
//! - 粗体/斜体/删除线去包裹；链接 `[text](url)` → text；图片 `![alt](url)` → `[图片]`；
//! - **下划线斜体要求词边界**（`snake_case` 标识符不误伤）。
//!
//! 实现说明：Rust `regex` 不支持环视与反向引用，而前端版的成对标记（`(\*\*|__)…\1`、
//! `(?<=\S)`、`(?<![A-Za-z0-9])`）都依赖它们——这几步用手写扫描器等价实现
//! （[`strip_pairs`]，逐行、最左最短匹配，与 JS 正则同语义），其余仍走 `regex`。

use std::sync::OnceLock;

use regex::Regex;

/// 取（并缓存）一条正则；编译失败缓存 `None`，调用方据此跳过该步（零 panic）。
fn cached(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

/// 用正则替换；正则不可用时原样返回（降级而非 panic）。
fn replace_step(
    cell: &'static OnceLock<Option<Regex>>,
    pattern: &str,
    text: String,
    replacement: &str,
) -> String {
    match cached(cell, pattern) {
        Some(re) => re.replace_all(&text, replacement).into_owned(),
        None => text,
    }
}

/// JS `\s` 的近似：Unicode 空白 + BOM（`\uFEFF` 在 JS 里算空白）。
fn is_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn starts_with_at(chars: &[char], at: usize, pat: &[char]) -> bool {
    chars.len() >= at + pat.len() && chars[at..at + pat.len()] == *pat
}

/// 在 `i` 处尝试匹配 `D(?=\S)(.+?)(?<=\S)D`（`D` 取 `delims` 中第一个能成功的）。
/// `word_boundary`：另要求开标记前一字符、闭标记后一字符都不是 ASCII 字母数字
/// （对应 `(?<![A-Za-z0-9])` / `(?![A-Za-z0-9])`，用于下划线斜体防 snake_case 误伤）。
/// 返回 `(内容起, 内容止, 整段匹配止)`（均为 char 下标，止为开区间）。
fn match_pair(
    chars: &[char],
    i: usize,
    delims: &[Vec<char>],
    word_boundary: bool,
) -> Option<(usize, usize, usize)> {
    if word_boundary && i > 0 && chars[i - 1].is_ascii_alphanumeric() {
        return None;
    }
    for d in delims {
        let dl = d.len();
        if dl == 0 || !starts_with_at(chars, i, d) {
            continue;
        }
        let content_start = i + dl;
        // (?=\S)：开标记后必须紧跟非空白
        match chars.get(content_start) {
            Some(c) if !is_ws(*c) => {}
            _ => continue,
        }
        // 内容至少 1 个字符：闭标记起点从 content_start + 1 起找（最短优先）
        let mut j = content_start + 1;
        while j + dl <= chars.len() {
            // (?<=\S)：闭标记前一字符（内容末字符）非空白
            if starts_with_at(chars, j, d) && !is_ws(chars[j - 1]) {
                let end = j + dl;
                let after_ok =
                    !word_boundary || chars.get(end).is_none_or(|c| !c.is_ascii_alphanumeric());
                if after_ok {
                    return Some((content_start, j, end));
                }
            }
            j += 1;
        }
    }
    None
}

/// 单行内剥离成对标记（保留内容）。
fn strip_pairs_line(line: &str, delims: &[Vec<char>], word_boundary: bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some((cs, ce, end)) = match_pair(&chars, i, delims, word_boundary) {
            out.extend(&chars[cs..ce]);
            i = end;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// 逐行剥离成对标记（`[^\n]` 约束：标记不跨行）。
fn strip_pairs(text: &str, delims: &[&str], word_boundary: bool) -> String {
    let ds: Vec<Vec<char>> = delims.iter().map(|d| d.chars().collect()).collect();
    text.split('\n')
        .map(|line| strip_pairs_line(line, &ds, word_boundary))
        .collect::<Vec<_>>()
        .join("\n")
}

static RE_FENCE: OnceLock<Option<Regex>> = OnceLock::new();
static RE_IMAGE: OnceLock<Option<Regex>> = OnceLock::new();
static RE_LINK: OnceLock<Option<Regex>> = OnceLock::new();
static RE_INLINE_CODE: OnceLock<Option<Regex>> = OnceLock::new();
static RE_HEADING: OnceLock<Option<Regex>> = OnceLock::new();
static RE_QUOTE: OnceLock<Option<Regex>> = OnceLock::new();
static RE_HR: OnceLock<Option<Regex>> = OnceLock::new();
static RE_BULLET: OnceLock<Option<Regex>> = OnceLock::new();

/// Markdown → 纯文本。空串原样返回。
pub fn markdown_to_plain(md: &str) -> String {
    if md.is_empty() {
        return String::new();
    }
    // 1. 代码块围栏行（```lang / ```）→ 去掉围栏本身，内容保留
    let mut text = replace_step(&RE_FENCE, r"(?m)^```[^\n]*$", md.to_string(), "");
    // 2. 图片 → [图片]；链接 [text](url) → text
    text = replace_step(&RE_IMAGE, r"!\[[^\]]*\]\([^)]*\)", text, "[图片]");
    text = replace_step(&RE_LINK, r"\[([^\]]*)\]\([^)]*\)", text, "$1");
    // 3. 行内代码 `x` / ``x`` → x
    text = replace_step(&RE_INLINE_CODE, r"`+([^`\n]*?)`+", text, "$1");
    // 3.5 水平线 ---/***/___ → —。**必须先于强调标记剥离**：前端版把这步放在最后，
    // 于是整行 `***` / `___` 会先被当成「空内容的粗斜体」吃成单个 `*` / `_`，水平线永远出不来
    // （注释里写了 `***` → —，实际只有 `---` 生效）。提前一步只影响「整行只有分隔符」的行。
    text = replace_step(&RE_HR, r"(?m)^\s*(?:-{3,}|\*{3,}|_{3,})\s*$", text, "—");
    // 4. 粗斜体/粗体/斜体/删除线（星号系 + 下划线系；下划线斜体加词边界防 snake_case 误伤）
    text = strip_pairs(&text, &["***", "___"], false);
    text = strip_pairs(&text, &["**", "__"], false);
    text = strip_pairs(&text, &["*"], false);
    text = strip_pairs(&text, &["_"], true);
    text = strip_pairs(&text, &["~~"], false);
    // 5. 标题/引用/水平线/无序列表（逐行前缀）
    text = replace_step(&RE_HEADING, r"(?m)^#{1,6}\s+", text, "");
    text = replace_step(&RE_QUOTE, r"(?m)^>\s?", text, "");
    replace_step(&RE_BULLET, r"(?m)^(\s*)[-*+]\s+", text, "${1}• ")
}

#[cfg(test)]
mod tests {
    use super::markdown_to_plain as plain;

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(plain("你好，今天过得怎么样？"), "你好，今天过得怎么样？");
        assert_eq!(plain(""), "");
    }

    #[test]
    fn bold_italic_strike_markers_are_stripped() {
        assert_eq!(plain("**重要**通知"), "重要通知");
        assert_eq!(plain("__重要__通知"), "重要通知");
        assert_eq!(plain("*轻轻*地说"), "轻轻地说");
        assert_eq!(plain("_轻轻_地说"), "轻轻地说");
        assert_eq!(plain("~~过期~~信息"), "过期信息");
        assert_eq!(plain("***又粗又斜***"), "又粗又斜");
        assert_eq!(plain("___又粗又斜___"), "又粗又斜");
    }

    #[test]
    fn snake_case_identifiers_are_not_mangled() {
        assert_eq!(plain("my_var_name 字段"), "my_var_name 字段");
        assert_eq!(
            plain("调用 get_user_by_id 即可"),
            "调用 get_user_by_id 即可"
        );
        assert_eq!(plain("MAX_RETRY_COUNT = 3"), "MAX_RETRY_COUNT = 3");
        // 数字边界同样受保护
        assert_eq!(plain("a1_b2_c3"), "a1_b2_c3");
        assert_eq!(
            plain("__init__ 方法"),
            "init 方法",
            "双下划线是粗体标记，行为与前端一致"
        );
    }

    #[test]
    fn underscore_italic_requires_word_boundaries_on_both_sides() {
        // 起始在行首/空白后、结束在标点/空白前：是斜体
        assert_eq!(plain("这是 _强调_ 的词"), "这是 强调 的词");
        assert_eq!(plain("(_括号里_)"), "(括号里)");
        // 闭标记后紧跟字母数字：不是斜体
        assert_eq!(plain("_a_b"), "_a_b");
        // 开标记前紧邻字母数字：不是斜体
        assert_eq!(plain("x_y_ 之后"), "x_y_ 之后");
    }

    #[test]
    fn heading_quote_and_rule_prefixes_are_removed() {
        assert_eq!(plain("## 标题内容"), "标题内容");
        assert_eq!(plain("###### 六级"), "六级");
        assert_eq!(plain("###三级也行"), "###三级也行"); // 无空格的 # 不算标题（CommonMark）
        assert_eq!(plain("> 引用内容"), "引用内容");
        assert_eq!(plain("---"), "—");
    }

    #[test]
    fn star_and_underscore_rules_become_dash_instead_of_being_eaten() {
        // 有意偏离前端版：前端先剥强调标记，`***` / `___` 会被吃成单个 `*` / `_`
        assert_eq!(plain("***"), "—");
        assert_eq!(plain("_____"), "—");
        assert_eq!(plain("上\n\n***\n\n下"), "上\n—\n下");
    }

    #[test]
    fn bullets_become_dots_and_ordered_lists_stay() {
        assert_eq!(plain("- 第一项\n- 第二项"), "• 第一项\n• 第二项");
        assert_eq!(plain("* 星号列表"), "• 星号列表");
        assert_eq!(plain("+ 加号列表"), "• 加号列表");
        assert_eq!(plain("  - 缩进列表"), "  • 缩进列表");
        assert_eq!(plain("1. 第一\n2. 第二"), "1. 第一\n2. 第二");
    }

    #[test]
    fn links_keep_text_and_images_become_placeholder() {
        assert_eq!(plain("看[这个文档](https://example.com)吧"), "看这个文档吧");
        assert_eq!(
            plain("截图![截图](https://x.com/a.png)如下"),
            "截图[图片]如下"
        );
    }

    #[test]
    fn inline_code_and_fences_are_stripped_content_kept() {
        assert_eq!(plain("运行 `cargo test` 命令"), "运行 cargo test 命令");
        let md = "代码如下：\n```rust\nfn main() {}\n```\n完毕";
        assert_eq!(plain(md), "代码如下：\n\nfn main() {}\n\n完毕");
    }

    #[test]
    fn mixed_markdown_reply_is_converted_as_a_whole() {
        let md =
            "# 今日待办\n\n- **写代码**：完成 `router` 模块\n- 看[文档](https://d.com)\n\n> 加油！";
        assert_eq!(
            plain(md),
            "今日待办\n\n• 写代码：完成 router 模块\n• 看文档\n\n加油！"
        );
    }

    #[test]
    fn math_stars_and_unpaired_markers_are_left_alone() {
        assert_eq!(plain("2 * 3 * 4 = 24"), "2 * 3 * 4 = 24");
        assert_eq!(plain("50% 的*号"), "50% 的*号");
        assert_eq!(plain("a ** b"), "a ** b");
        assert_eq!(plain("孤零零的 ~~ 号"), "孤零零的 ~~ 号");
    }

    #[test]
    fn markers_do_not_span_lines() {
        assert_eq!(plain("**第一行\n第二行**"), "**第一行\n第二行**");
        assert_eq!(plain("_跨\n行_"), "_跨\n行_");
    }

    #[test]
    fn closing_marker_must_follow_non_space() {
        // (?<=\S)：闭标记前是空白 → 不配对
        assert_eq!(plain("~~粗 ~~"), "~~粗 ~~");
        // (?=\S)：开标记后是空白 → 不配对
        assert_eq!(plain("~~ 粗~~"), "~~ 粗~~");
    }

    #[test]
    fn multiple_pairs_on_one_line_are_each_stripped() {
        assert_eq!(plain("**甲**和**乙**"), "甲和乙");
        assert_eq!(plain("*a* 与 *b*"), "a 与 b");
    }

    #[test]
    fn multibyte_content_is_handled_by_char_not_byte() {
        assert_eq!(plain("**日本語のテキスト**です"), "日本語のテキストです");
        assert_eq!(plain("_émoji 😀_ 完"), "émoji 😀 完");
    }
}
