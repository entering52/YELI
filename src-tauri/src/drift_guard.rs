//! L2 基础服务层 + L5 前端服务层 — 跨端命名/路径漂移守护（双库合并 + 数据目录 identifier）
//! 职责: 守护 TS `src/core/legacyDb.ts` 与 Rust `lib.rs` 的旧库文件名/备份前缀
//!       常量一致；断言 `rpc.rs` ClearAllData 清理逻辑只走 crate 常量、无裸字面量；
//!       断言 `lib.rs APP_DATA_DIR_NAME` 与 `tauri.conf.json` `identifier` 一致
//!       （前端 appDataDir() 按 identifier 解析，Rust 手拼 %APPDATA% 会静默漂移），
//!       并守护 rpc.rs 数据目录解析一律走 `app.path().app_data_dir()`。
//!
//! 2026-09-11 扩展：技能配置键（`SKILL_DIRS_KEY` / `SKILLS_LIST_KEY` /
//! `SKILLS_FILES_KEY`）纳入守护——TS `SkillManager.ts` 常量 ↔ Rust
//! `skill_tool.rs` 常量逐字相等，且 `skill_evolution.rs` 只引用共享常量、
//! 不得自带字面量副本。起因见 `test_skill_config_keys_match_frontend` 注释。
//! 规则: R2.5.1（单一数据库文件）、R4.2.3（前后端类型同步）、R8.1.2（零新增依赖）、
//!       R8.6.4（文件头注释）。本模块仅在 `#[cfg(test)]` 下由 lib.rs 注册编译。
//!
//! 背景（2026-08-06 双库合并）：前端 `Database.ts ensureMerged` 把旧库改名
//! `yeli_memory.db.bak-<ts>` 备份；Rust `rpc.rs ClearAllData` 按
//! `LEGACY_MEMORY_DB_FILE` / `LEGACY_BACKUP_PREFIX` 前缀清理。两端任何一端改动
//! 而另一端未同步，备份要么永远删不掉（前缀漂移变短），要么误删（前缀漂移变长）。
//! 本测试用纯 std 读取 TS 源码提取常量值并断言与 Rust 侧相等——文件缺失或格式
//! 变更都会使测试失败并给出明确信息，这正是守护的意义。
//!
//! 另一处跨端漂移（audit A5 挂起项）：前端 `appDataDir()`（Database.ts data/yeli.db
//! 与 legacyDb）由 Tauri 按 `tauri.conf.json` `identifier` 解析，而 Rust 侧曾用
//! `std::env::var("APPDATA")` + `APP_DATA_DIR_NAME` 手拼路径（rpc.rs CopyToAppData /
//! ClearAllData）。identifier 改动时前端自动跟随、Rust 硬编码不变 → 两端静默分叉。
//! 本模块断言常量与 identifier 一致，并守护 rpc.rs 一律走 `app.path().app_data_dir()`。

use std::path::{Path, PathBuf};

/// 前端命名契约文件（`CARGO_MANIFEST_DIR` = `src-tauri/`）。
fn legacy_ts_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/core/legacyDb.ts")
}

/// 被守护的 Rust 清理逻辑文件。
fn rpc_rs_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/rpc.rs")
}

/// 前端技能配置键契约文件（与 `core/legacyDb.ts` 同层）。
fn skill_manager_ts_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/core/SkillManager.ts")
}

/// 技能进化的 Rust 实现（adopt/gate 引用技能清单键处）。
fn skill_evolution_rs_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/yeli-core/src/skill_evolution.rs")
}

/// Tauri 应用配置（`identifier` 的唯一真相来源）。
/// 注意：tauri.conf.json 位于 `src-tauri/` 同目录（`CARGO_MANIFEST_DIR` 即
/// `src-tauri/`），不是项目根目录的 `../tauri.conf.json`。
fn tauri_conf_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json")
}

/// 从 TS 源文本提取 `const NAME = <string-or-template>` 的字面量值。
/// 支持单引号/双引号字符串与反引号模板字面量；模板内 `${IDENT}` 占位符会递归解析
/// 同一文件中的其它 const。纯 std 实现，不做完整 TS 语法解析。
fn extract_ts_const(src: &str, name: &str) -> Result<String, String> {
    let needle = format!("const {name}");
    let start = src
        .find(&needle)
        .ok_or_else(|| format!("legacyDb.ts 中找不到 `{needle}`（常量缺失或已重命名）"))?;
    let after_name = &src[start + needle.len()..];
    let eq = after_name
        .find('=')
        .ok_or_else(|| format!("`{name}` 定义缺少 `=`"))?;
    let rhs = after_name[eq + 1..].trim_start();
    parse_string_value(src, name, rhs)
}

/// 解析字符串/模板字面量；`src` 供模板内 `${IDENT}` 递归解析使用。
fn parse_string_value(src: &str, name: &str, rhs: &str) -> Result<String, String> {
    let quote = rhs
        .chars()
        .next()
        .ok_or_else(|| format!("`{name}` 的初始值缺失"))?;
    match quote {
        '\'' | '"' => {
            // 扫描到未转义的收尾引号（值内 `\'` / `\"` 视为字面字符）
            let body = &rhs[quote.len_utf8()..];
            let mut escaped = false;
            for (i, c) in body.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if c == '\\' {
                    escaped = true;
                    continue;
                }
                if c == quote {
                    return Ok(body[..i].to_string());
                }
            }
            Err(format!("`{name}` 的字符串字面量缺少收尾引号"))
        }
        '`' => {
            let body = &rhs[quote.len_utf8()..];
            let close = body
                .find('`')
                .ok_or_else(|| format!("`{name}` 的模板字面量缺少收尾反引号"))?;
            resolve_template(src, name, &body[..close])
        }
        other => Err(format!(
            "`{name}` 的初始值不是字符串/模板字面量（首个字符 `{other}`）——legacyDb.ts 格式已变更"
        )),
    }
}

/// 解析模板字面量正文中的 `${IDENT}` 占位符，IDENT 从同一文件其它 const 递归取值。
fn resolve_template(src: &str, name: &str, body: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = body;
    while let Some(dollar) = rest.find("${") {
        out.push_str(&rest[..dollar]);
        let after = &rest[dollar + 2..];
        let close = after
            .find('}')
            .ok_or_else(|| format!("`{name}` 模板字面量中的 ${{IDENT}} 缺少收尾 }}"))?;
        let ident = &after[..close];
        let resolved = extract_ts_const(src, ident)
            .map_err(|e| format!("解析 `{name}` 时引用 `{ident}` 失败：{e}"))?;
        out.push_str(&resolved);
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// 从 tauri.conf.json 提取顶层 `"identifier": "..."` 的引号内值。
/// 纯 std 定位 key + 冒号再取引号内值，不做完整 JSON 解析（守护测试不需要完整
/// 解析器；格式变更会在此报错——这正是守护意图）。若 `"identifier"` 出现在某个
/// 字符串值内（如其它字段值为 `"identifier"`），跳过该位置继续查找真正的 key。
fn extract_identifier(src: &str) -> Result<String, String> {
    let needle = "\"identifier\"";
    let mut search_from = 0;
    while let Some(start) = src[search_from..].find(needle) {
        let abs = search_from + start;
        let after_key = &src[abs + needle.len()..];
        let colon = after_key
            .find(':')
            .ok_or_else(|| "`identifier` 定义缺少 `:`".to_string())?;
        if after_key[..colon].chars().all(char::is_whitespace) {
            // `"identifier"` 后紧跟冒号 → 是 JSON key 位置，解析其字符串值
            let rhs = after_key[colon + 1..].trim_start();
            let quote = rhs
                .chars()
                .next()
                .ok_or_else(|| "`identifier` 的值缺失".to_string())?;
            if quote != '"' {
                return Err(format!(
                    "`identifier` 的值不是双引号字符串（首个字符 `{quote}`）——tauri.conf.json 格式已变更"
                ));
            }
            let body = &rhs[quote.len_utf8()..];
            // 扫描到未转义的收尾引号（值内 `\"` 视为字面字符）
            let mut escaped = false;
            for (i, c) in body.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if c == '\\' {
                    escaped = true;
                    continue;
                }
                if c == '"' {
                    return Ok(body[..i].to_string());
                }
            }
            return Err("`identifier` 字符串缺少收尾引号".to_string());
        }
        // `"identifier"` 出现在字符串值内（冒号前有非空白字符）→ 跳过继续查找
        search_from = abs + needle.len();
    }
    Err("tauri.conf.json 中找不到 `\"identifier\"` key".to_string())
}

#[test]
fn test_db_merge_naming_contract() {
    let path = legacy_ts_path();
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "无法读取前端命名契约文件 {}（{e}）——双库合并漂移守护需要它。\
             若文件被移动/删除，请同步更新本测试的路径",
            path.display()
        )
    });
    let ts_file = extract_ts_const(&src, "LEGACY_MEMORY_DB_FILE")
        .expect("从 legacyDb.ts 提取 LEGACY_MEMORY_DB_FILE 失败");
    let ts_prefix = extract_ts_const(&src, "LEGACY_BACKUP_PREFIX")
        .expect("从 legacyDb.ts 提取 LEGACY_BACKUP_PREFIX 失败");

    assert_eq!(
        ts_file,
        crate::LEGACY_MEMORY_DB_FILE,
        "跨端命名漂移：TS legacyDb.ts `LEGACY_MEMORY_DB_FILE = {ts_file:?}` \
         与 Rust lib.rs `crate::LEGACY_MEMORY_DB_FILE = {:?}` 不一致——\
         ensureMerged 备份名与 ClearAllData 清理目标将失配",
        crate::LEGACY_MEMORY_DB_FILE
    );
    assert_eq!(
        ts_prefix,
        crate::LEGACY_BACKUP_PREFIX,
        "跨端命名漂移：TS legacyDb.ts `LEGACY_BACKUP_PREFIX = {ts_prefix:?}` \
         与 Rust lib.rs `crate::LEGACY_BACKUP_PREFIX = {:?}` 不一致——\
         备份将永远删不掉或误删其它文件",
        crate::LEGACY_BACKUP_PREFIX
    );
}

#[test]
fn test_rust_backup_prefix_derives_from_file() {
    // Rust 侧内部不变量：备份前缀必须等于 `<文件名>.bak-`，与 TS 端
    // `${LEGACY_MEMORY_DB_FILE}.bak-` 的派生关系同构。
    assert_eq!(
        crate::LEGACY_BACKUP_PREFIX,
        format!("{}.bak-", crate::LEGACY_MEMORY_DB_FILE),
        "Rust lib.rs `LEGACY_BACKUP_PREFIX` 未从 `LEGACY_MEMORY_DB_FILE` 派生，\
         与 TS 端模板字面量的派生关系不一致"
    );
}

#[test]
fn test_rpc_clear_all_uses_crate_constants() {
    let path = rpc_rs_path();
    let src = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("无法读取 rpc.rs（{}）——漂移守护需要它：{e}", path.display()));
    // ClearAllData 清理逻辑必须只走 crate 常量。任何带引号的裸字面量一旦出现即失败：
    // 它意味着某处硬编码了旧库名/前缀，两端漂移后备份会删不掉或误删。
    assert!(
        !src.contains("\"yeli_memory.db\""),
        "rpc.rs 出现裸字面量 `\"yeli_memory.db\"`，应改用 crate::LEGACY_MEMORY_DB_FILE"
    );
    assert!(
        !src.contains("\"yeli_memory.db.bak-\""),
        "rpc.rs 出现裸字面量 `\"yeli_memory.db.bak-\"`，应改用 crate::LEGACY_BACKUP_PREFIX"
    );
    assert!(
        src.contains("crate::LEGACY_MEMORY_DB_FILE"),
        "rpc.rs ClearAllData 未引用 crate::LEGACY_MEMORY_DB_FILE，清理逻辑与命名契约脱钩"
    );
    assert!(
        src.contains("crate::LEGACY_BACKUP_PREFIX"),
        "rpc.rs ClearAllData 未引用 crate::LEGACY_BACKUP_PREFIX，备份清理可能失配"
    );
}

#[test]
fn test_app_data_dir_name_matches_identifier() {
    let path = tauri_conf_path();
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "无法读取 tauri.conf.json（{}）——数据目录 identifier 漂移守护需要它。\
             若文件被移动/删除，请同步更新本测试的路径: {e}",
            path.display()
        )
    });
    let identifier = extract_identifier(&src).expect("从 tauri.conf.json 提取 identifier 失败");
    assert_eq!(
        crate::APP_DATA_DIR_NAME,
        identifier,
        "跨端路径漂移：tauri.conf.json `identifier = {identifier:?}` 与 \
         Rust lib.rs `crate::APP_DATA_DIR_NAME = {:?}` 不一致——\
         前端 appDataDir()（Database.ts data/yeli.db / legacyDb）由 Tauri 按 identifier \
         解析，而 Rust 侧若手拼 %APPDATA% + APP_DATA_DIR_NAME 将写入旧目录，两端静默漂移。\
         改 identifier 时必须同步 lib.rs 常量（rpc.rs 已改走 app.path().app_data_dir()）",
        crate::APP_DATA_DIR_NAME
    );
}

/// 折叠全部空白字符，用于守护跨行方法链（`app\n.path()\n.app_data_dir()`）。
fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect()
}

#[test]
fn test_rpc_uses_app_data_dir_not_env() {
    let path = rpc_rs_path();
    let src = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("无法读取 rpc.rs（{}）——漂移守护需要它：{e}", path.display()));
    // CopyToAppData / ClearAllData 的数据目录必须走 app.path().app_data_dir()
    // （跟随 identifier 解析，与前端 appDataDir() 同源），禁止用 std::env::var("APPDATA")
    // 手拼——后者在 identifier 改动时与前端自动跟随的目录静默分叉。
    // 折叠空白以容忍 Rust 跨行方法链格式（rpc.rs 中 `app\n.path()\n.app_data_dir()`）。
    let compact = collapse_ws(&src);
    assert!(
        compact.contains("app.path().app_data_dir()"),
        "rpc.rs 未使用 `app.path().app_data_dir()` 解析数据目录——\
         改 tauri.conf.json identifier 后 CopyToAppData / ClearAllData 将与前端静默漂移"
    );
    assert!(
        !compact.contains("std::env::var(\"APPDATA\")"),
        "rpc.rs 仍手拼 `std::env::var(\"APPDATA\")`——应改用 app.path().app_data_dir() 跟随 identifier"
    );
}

/// 技能配置键的**跨端一致性**：前端 `SkillManager.ts` 的三个常量必须与 Rust
/// `skill_tool.rs` 的对应常量逐字相等。
///
/// 背景（2026-09-11）：`skill_evolution.rs` 曾自带一份值不同的技能清单键副本
/// （`yeli_agent_skills_v2`），而 UI 早已改用 `skills.list` → adopt 产出的技能设置页
/// 看不见、也进不了 LLM 注入，gate 的去重上下文同样取错。三处键（清单/扫描目录/
/// 文件变更广播）任一漂移都不会报错，只表现为「功能静默不生效」，故在此锁死。
#[test]
fn test_skill_config_keys_match_frontend() {
    let path = skill_manager_ts_path();
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "无法读取前端技能键契约文件 {}（{e}）——技能配置键漂移守护需要它。\
             若文件被移动/删除，请同步更新本测试的路径",
            path.display()
        )
    });

    let pairs: [(&str, &str, &str); 3] = [
        (
            "SKILL_DIRS_KEY",
            crate::ai_chat::tools::skill_tool::SKILL_DIRS_KEY,
            "额外技能扫描目录列表",
        ),
        (
            "SKILLS_LIST_KEY",
            crate::ai_chat::tools::skill_tool::SKILLS_LIST_KEY,
            "本地技能清单",
        ),
        (
            "SKILLS_FILES_KEY",
            crate::ai_chat::tools::skill_tool::SKILLS_FILES_KEY,
            "技能文件变更广播",
        ),
    ];

    for (ts_name, rust_value, purpose) in pairs {
        let ts_value = extract_ts_const(&src, ts_name)
            .unwrap_or_else(|e| panic!("从 SkillManager.ts 提取 `{ts_name}` 失败：{e}"));
        assert_eq!(
            ts_value, rust_value,
            "技能配置键漂移（{purpose}）：TS SkillManager.ts `{ts_name} = {ts_value:?}` \
             与 Rust skill_tool.rs 常量 {rust_value:?} 不一致——两端将读写不同的键，\
             表现为设置页/注入/热重载静默失效且无任何报错"
        );
    }
}

/// 剥掉整行 `//` 注释（含缩进注释），只留代码——用于字面量检索。
///
/// 注释里出现旧键名是**说明历史**，不是分叉；只有代码中的字面量才有风险。
/// 行尾注释不剥（保守：宁可多报也不漏报代码里的真实字面量）。
fn strip_line_comments(src: &str) -> String {
    src.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 技能进化的实现必须**引用**共享常量，不得再自带字面量副本。
///
/// 同 `test_rpc_clear_all_uses_crate_constants` 的守护思路：代码中出现带引号的
/// 裸字面量即失败——那意味着有人重新引入了一份会与 UI 分叉的键。
#[test]
fn test_skill_evolution_uses_shared_key() {
    let path = skill_evolution_rs_path();
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "无法读取 skill_evolution.rs（{}）——技能键漂移守护需要它：{e}",
            path.display()
        )
    });
    let code = strip_line_comments(&src);
    assert!(
        !code.contains("\"yeli_agent_skills_v2\""),
        "skill_evolution.rs 的代码中重新出现裸字面量 `\"yeli_agent_skills_v2\"`——\
         这是与 UI 实际使用的 skills.list 分叉的旧键，应改用 skill_tool::SKILLS_LIST_KEY"
    );
    assert!(
        code.contains("SKILLS_LIST_KEY"),
        "skill_evolution.rs 未引用 skill_tool::SKILLS_LIST_KEY——adopt 写入与 gate 读取\
         的技能清单键已与单一真相源脱钩"
    );
}

// ===================== 括号配平 / 实参切分 helper =====================
//
// 原先服务于「壳层 `persona::aggregate` 调用点 arity 守护」；persona 模块下线（2026-12-04）后
// 该锚已删除，下面这套**配平 + 顶层逗号**机制仍被星图页大小、recall 工具定义两条跨端锚复用。
//
// 为什么用括号配平 + 顶层逗号而不是 `split("#[cfg(test)]")` 式切字符串：
// 项目已因切法把生产项整段切掉而让否定式断言**假绿**（真实事故）。配平扫描至少
// 要跳过字符串/字符字面量与转义——`'"'`、`")"` 里的括号若参与配平，深度必错。

/// 定位 `src` 中所有 `needle`（必须以 `(` 收尾，如 `persona::aggregate(` /
/// `animaGraphQuery(`）调用点的 `(` 字节偏移。
///
/// 由 `find_aggregate_call_parens` 泛化而来（2026-09-22 第二条锚复用同一套配平机制），
/// 返回值语义完全不变：只做「找特征串 + 定位其后的 `(`」，配平交给 `balanced_call_args`。
fn find_call_parens(src: &str, needle: &str) -> Vec<usize> {
    assert!(
        needle.ends_with('('),
        "find_call_parens 的 `needle` 必须以 `(` 收尾（收到 {needle:?}）——\
         否则返回的偏移不是调用括号，配平扫描必然错位，锚点会静默失效"
    );
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = src[from..].find(needle) {
        let abs = from + rel;
        out.push(abs + needle.len() - 1); // `(` 本身
        from = abs + needle.len();
    }
    out
}

/// `items[i]` 是否是一个**字符字面量**的起始 `'`（而非生命周期 `'a`）。
///
/// 必须区分：`&'a str` 里的 `'` 若被当成字符字面量起始，扫描器会一路吞到下一个
/// `'`（可能跨几十个字符）→ 实参文本被截得面目全非。判据是 Rust 语法给出的：
/// `'\...'` 第二个字符是反斜杠；`'x'` 第三个字符是收尾引号；`'a` 后面是标识符
/// 或 `>` 等，没有收尾引号。
fn is_char_literal_start(items: &[(usize, char)], i: usize) -> bool {
    match items.get(i + 1) {
        Some((_, '\\')) => true,
        Some(_) => matches!(items.get(i + 2), Some((_, '\''))),
        None => false,
    }
}

/// 从 `items[start]`（一个引号）跳到未转义收尾引号的下标；未闭合返回 `Err`。
/// 转义用 `\` 处理（`'"'`、`'\''`、`"a\"b"` 都不能提前收尾）。
fn skip_literal(items: &[(usize, char)], start: usize, quote: char) -> Result<usize, String> {
    let mut i = start + 1;
    let mut escaped = false;
    while i < items.len() {
        let ch = items[i].1;
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return Ok(i);
        }
        i += 1;
    }
    Err(format!("字面量缺少收尾 `{quote}`——扫描器已失效"))
}

/// 从 `src[open_paren]`（必须是 `(`）起做**括号配平**，返回实参文本切片
/// （不含两侧括号）+ 匹配 `)` 的字节偏移。
///
/// 跳过字符串/字符字面量：`f(")")` 与 `f(')')` 里的 `)` 都不能参与配平。
fn balanced_call_args(src: &str, open_paren: usize) -> Result<(&str, usize), String> {
    if !src[open_paren..].starts_with('(') {
        return Err(format!("偏移 {open_paren} 处不是 `(`——调用点定位已漂移"));
    }
    let items: Vec<(usize, char)> = src[open_paren..].char_indices().collect();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < items.len() {
        let (off, c) = items[i];
        match c {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return Err(format!("偏移 {open_paren} 处出现未配对的 `)`"));
                }
                depth -= 1;
                if depth == 0 {
                    let close = open_paren + off;
                    return Ok((&src[open_paren + 1..close], close));
                }
            }
            '"' => i = skip_literal(&items, i, '"')?,
            '\'' if is_char_literal_start(&items, i) => i = skip_literal(&items, i, '\'')?,
            _ => {}
        }
        i += 1;
    }
    Err(format!(
        "偏移 {open_paren} 处的调用缺少匹配的 `)`——配平扫描器已失效"
    ))
}

/// 按**顶层逗号**（`()`/`[]`/`{}` 与图尔波鱼 `::<...>` 深度全为 0 的逗号）切分实参文本。
///
/// 空白段（尾随逗号 `f(a, b,)` 产生的空段）不计入。泛型尖括号只识别
/// **图尔波鱼** `::<`（`:` 紧邻 `<` 在 Rust 源码里没有别的含义）——普通比较运算符
/// `a < b` 因此不会被误开深度。
fn split_top_level_args(args: &str) -> Vec<&str> {
    let items: Vec<(usize, char)> = args.char_indices().collect();
    let mut out: Vec<&str> = Vec::new();
    let mut start = 0usize; // 当前实参的起始字节
    let mut depth: i32 = 0; // () [] {} 合并深度
    let mut angle: usize = 0; // `::<...>` 图尔波鱼深度
    let mut i = 0usize;
    while i < items.len() {
        let (off, c) = items[i];
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '<' if angle > 0 => angle += 1, // 嵌套泛型
            '>' if angle > 0 => angle -= 1,
            '<' if i > 0 && items[i - 1].1 == ':' => angle += 1, // 图尔波鱼
            ',' if depth == 0 && angle == 0 => {
                push_arg(&mut out, &args[start..off]);
                start = off + 1;
            }
            '"' => {
                if let Ok(end) = skip_literal(&items, i, '"') {
                    i = end;
                }
            }
            '\'' if is_char_literal_start(&items, i) => {
                if let Ok(end) = skip_literal(&items, i, '\'') {
                    i = end;
                }
            }
            _ => {}
        }
        i += 1;
    }
    push_arg(&mut out, &args[start..]);
    out
}

/// 压入一个非空（trim 后）实参切片，忽略尾随逗号造成的空段。
fn push_arg<'a>(out: &mut Vec<&'a str>, segment: &'a str) {
    let trimmed = segment.trim();
    if !trimmed.is_empty() {
        out.push(trimmed);
    }
}

// ===================== 星图页大小跨端默认值守护（2026-09-22） =====================
//
// 事故：星图前端 `src/composables/useStarMap.ts` 向后端发
// `animaGraphQuery({ …, limit: <N> })`，而后端
// `yeli-core/src/anima/graph.rs::anima_graph_query` 有一道**刻意的门**：
//     // 仅当请求字段等于改造前默认值时才套用配置
//     if request.limit == GraphQueryRequest::default().limit { request.limit = cfg.page_limit; }
// 前端曾硬编码 `limit: 300`（≠ 默认值 500）→ 门永不成立 →
// `anima.starmap.page.limit` 这个配置键对星图窗口**静默失效**：用户改配置、界面无反应、
// 日志无告警、无任何报错。前端改成读 `GRAPH_PAGE_LIMIT_DEFAULT` 后**仍只有注释约束**
// （`useStarMap.ts` 常量上方的长注释），而注释防不住下一次改动——这个键已经失效过一次，
// 故按裁决 Q6(d) 把「前端页大小 == 后端默认值」机械化。
//
// 方向与上一节相反：arity 锚守的是**壳层 .rs**，本锚守的是**前端 TS**（后端默认值才是
// 真相源）。路径口径照抄 `skill_manager_ts_path()`：`CARGO_MANIFEST_DIR`（= `src-tauri/`）
// 的 `../src/…`，不用 `current_dir()`（cwd 随 cargo 调用点漂移）。
//
// 切法：沿用同节 helper（`strip_line_comments` → `find_call_parens` → `balanced_call_args`
// → `split_top_level_args`），只新增「从顶层实参里取属性 + 常量回查」两步。已知局限：
// `balanced_call_args` 只把**双引号**字面量当字面量（单引号按 Rust 字符字面量启发式处理），
// 而本调用点的实参目前无任何字符串——若将来有人在实参里塞进含括号的单引号字符串，
// 配平会失败并 **panic**（显性失败，不是假绿），届时再按需扩展。

/// 星图前端契约文件（`CARGO_MANIFEST_DIR` = `src-tauri/`，仓库根是它的父目录）。
fn starmap_ts_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/composables/useStarMap.ts")
}

/// 取实参文本里**顶层** `<key>:` 属性的值文本（已 trim）。
///
/// 调用形态自适应：星图的实际形态是**单对象字面量实参** `animaGraphQuery({ a: 1, … })`
/// （`balanced_call_args` 给出的实参文本就是整个 `{…}`），此时先剥外层花括号取其内部；
/// 扁平实参 `f(a, b)` 则直接用。两种情况都只在 `split_top_level_args` 切出的**顶层**段里
/// 匹配「段首即 key」——嵌套对象里的同名键（如 `cursor: { limit: 999 }`，那段以 `cursor`
/// 开头）不会被误取；`limitless: 1` 也不会命中 `limit`（key 名后必须紧跟 `:`）。
fn top_level_property<'a>(args: &'a str, key: &str) -> Result<&'a str, String> {
    let trimmed = args.trim();
    // `{` / `}` 都是单字节 ASCII，且 starts/ends 同时成立时长度必然 ≥ 2，切片安全
    let props = if trimmed.starts_with('{') && trimmed.ends_with('}') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        args
    };
    for part in split_top_level_args(props) {
        let Some(rest) = part.strip_prefix(key) else {
            continue;
        };
        if let Some(value) = rest.trim_start().strip_prefix(':') {
            return Ok(value.trim());
        }
    }
    Err(format!(
        "实参文本里找不到顶层属性 `{key}:`（实参文本 = {args:?}）"
    ))
}

/// 从 TS 源文本提取 `const NAME = <整数字面量>` 的数值。
///
/// 与 `extract_ts_const`（字符串/模板字面量版）同形，但**不做**模板递归——本锚要的值是
/// 星图页大小，只可能是整数。取 `=` 后的连续数字前缀，故 `500` / `500;` / `500 // 注释`
/// 都能取到。取不到数字即 `Err`：**绝不静默回落**，回落会让锚点变成恒真。
fn extract_ts_const_number(src: &str, name: &str) -> Result<usize, String> {
    let needle = format!("const {name}");
    let start = src
        .find(&needle)
        .ok_or_else(|| format!("找不到 `{needle}`（常量缺失或已重命名）"))?;
    let after_name = &src[start + needle.len()..];
    // `const FOO` 不得命中 `const FOOBAR`
    if after_name
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
    {
        return Err(format!(
            "`{needle}` 命中了一个同前缀的更长标识符——常量定位已漂移"
        ));
    }
    let eq = after_name
        .find('=')
        .ok_or_else(|| format!("`{name}` 的定义缺少 `=`"))?;
    let rhs = after_name[eq + 1..].trim_start();
    let digits: String = rhs.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return Err(format!(
            "`{name}` 的定义值不是整数字面量（`=` 后的首个字符是 {:?}）",
            rhs.chars().next()
        ));
    }
    digits
        .parse::<usize>()
        .map_err(|e| format!("`{name}` 的字面量 `{digits}` 无法解析为 usize：{e}"))
}

/// 从 `animaGraphQuery(` 的实参文本里取出**页大小数值**（后端请求体的 `limit` 字段）。
///
/// 三条分支，缺一即 `Err`（**绝不静默回落**——回落等于检测器恒真）：
/// ① `limit: 500`        → 裸整数字面量，直接取；
/// ② `limit: CONST_NAME` → 常量名，回**整个文件**查 `const CONST_NAME = <数字>`；
/// ③ 其它（`limit: f()` / `limit:` 空值）→ `Err`
///
/// `src` 是整份前端源码文本（常量定义不在调用点附近也取得到）。
/// 本函数被 `test_starmap_frontend_page_limit_equals_backend_default` 的变异验证直接喂样本，
/// 用来证明它**能**区分 `500` / `300`，而不是恒返回某个常量。
fn extract_page_limit(src: &str, args: &str) -> Result<usize, String> {
    let raw = top_level_property(args, "limit")?;
    if raw.is_empty() {
        return Err("`limit:` 的值是空的——扫描器取不到页大小".to_string());
    }
    if raw.chars().all(|c| c.is_ascii_digit()) {
        return raw
            .parse::<usize>()
            .map_err(|e| format!("`limit` 的裸字面量 `{raw}` 不是合法 usize：{e}"));
    }
    let is_ident = raw
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && raw
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$');
    if is_ident {
        return extract_ts_const_number(src, raw)
            .map_err(|e| format!("解析 `limit: {raw}` 的常量定义失败：{e}"));
    }
    Err(format!(
        "`limit` 的值 `{raw}` 既不是整数字面量也不是常量名——扫描器取不到页大小。\
         锚点必须显性失败，不能放过（放过等于这道门没有守护）"
    ))
}

/// 星图前端请求的页大小必须等于后端 `GraphQueryRequest::default().limit`。
///
/// 见本节头部的事故说明 + 裁决 Q6(d)。断言三层：
/// 1. `animaGraphQuery(` 调用点**恰好 1 处**（切法自检；0 处 = 没在看，>1 处 = 取值口径失效）；
/// 2. `limit` 的值是**具名常量** `GRAPH_PAGE_LIMIT_DEFAULT`（裸字面量就是 300 那次的形态）；
/// 3. 该常量解析出的数值 `== GraphQueryRequest::default().limit`（壳层经
///    `pub use yeli_core::*;` 可直达 `crate::anima::graph::GraphQueryRequest`）。
///
/// 为什么用**后端真实默认值**而不是写死 `500`：写死 500 只是把同一个魔数抄第三份，
/// 后端改默认值（如调成 400）时前端会重新静默失效——那时本锚必须跟着红。
#[test]
fn test_starmap_frontend_page_limit_equals_backend_default() {
    // ── 变异验证（强制）──────────────────────────────────────────────
    // 先证明 `extract_page_limit` **能**区分 500 / 300，否则下面的断言即使通过也毫无意义
    // （本项目已记「测试绿得毫无意义」的教训）。样本**逐字照抄真实调用形态**（单对象
    // 字面量实参 + 尾随逗号）——参数副本一旦与真实形态漂移，变异验证就是空转。
    assert_eq!(
        extract_page_limit(
            "",
            "{\n  focalId: null,\n  limit: 500,\n  minStrength: 0.3,\n}"
        )
        .expect("分支①（裸整数字面量）应能解析"),
        500,
        "变异验证失败：`limit: 500` 未解析成 500"
    );
    assert_eq!(
        extract_page_limit("", "{\n  limit: 300,\n}").expect("分支①（裸整数字面量）应能解析"),
        300,
        "变异验证失败：`limit: 300` 未解析成 300——检测器无法区分 300 与 500，本锚形同虚设"
    );
    // 分支②：常量名 → 回同文件查定义；定义改成 300 必须跟着变 300
    assert_eq!(
        extract_page_limit(
            "const GRAPH_PAGE_LIMIT_DEFAULT = 500\n",
            "{\n  limit: GRAPH_PAGE_LIMIT_DEFAULT,\n}"
        )
        .expect("分支②（常量名回查）应能解析"),
        500,
        "变异验证失败：常量名分支未回查 `const … = 500`"
    );
    assert_eq!(
        extract_page_limit(
            "const GRAPH_PAGE_LIMIT_DEFAULT = 300\n",
            "{\n  limit: GRAPH_PAGE_LIMIT_DEFAULT,\n}"
        )
        .expect("分支②（常量名回查）应能解析"),
        300,
        "变异验证失败：常量定义改成 300 后仍解析出 500——常量分支没有真的回查定义"
    );
    // 顶层限定：嵌套对象里的 `limit` 不是请求体字段
    assert_eq!(
        extract_page_limit("", "{ cursor: { limit: 999 }, limit: 500 }").expect("应只取顶层 limit"),
        500,
        "变异验证失败：嵌套对象里的 `limit: 999` 被当成了请求体字段"
    );
    // 扁平实参形态（`f(a, b)`）也支持——同一 helper，不是只为星图写死的一种切法
    assert_eq!(
        extract_page_limit("", "focalId, limit: 500").expect("扁平实参应能解析"),
        500,
        "变异验证失败：扁平实参形态未被支持"
    );
    // 分支③：两种取不到的情形都必须显性报错
    assert!(
        extract_page_limit("", "{ limit: computeLimit() }").is_err(),
        "变异验证失败：`limit: computeLimit()` 未被判为不可解析——分支③失效"
    );
    assert!(
        extract_page_limit("", "{ limit: }").is_err(),
        "变异验证失败：空值 `limit:` 未被判为不可解析"
    );

    // ── 扫描 + 切法自检 ──────────────────────────────────────────────
    let path = starmap_ts_path();
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "无法读取星图前端契约文件 {}（{e}）——星图页大小漂移守护需要它。\
             若文件被移动/删除，请同步更新本测试的路径",
            path.display()
        )
    });
    // 剥整行注释：注释里提到调用点/旧值是**说明历史**，不是调用点（口径同壳层 arity 锚）。
    // 注：本文件（drift_guard.rs）**不在**本锚扫描范围内（只扫 useStarMap.ts），
    // 故特征串无需像 `persona::aggregate` 那样运行时拼接防「扫到自己」。
    let code = strip_line_comments(&src);
    let needle = "animaGraphQuery(";
    let sites = find_call_parens(&code, needle);
    assert_eq!(
        sites.len(),
        1,
        "切法自检失败：{} 里 `{needle}` 命中 {} 处（期望恰好 1 处）。\
         0 处 = 扫描器没在看（不是「没有问题」）；>1 处 = 「取哪一处」未定义，\
         锚点自己坏了必须显性失败（本项目已因锚点假绿出过真实事故）",
        path.display(),
        sites.len()
    );
    let open = sites[0];
    let (args, _close) = balanced_call_args(&code, open).unwrap_or_else(|e| {
        panic!(
            "解析 {} 偏移 {open} 处 `{needle}` 的实参失败：{e}",
            path.display()
        )
    });

    // 第二层：值必须是**具名常量**而非裸字面量——裸数字正是 300 那次的形态，
    // 且会让「与后端默认值同源」这件事失去单一落点。
    let raw = top_level_property(args, "limit").unwrap_or_else(|e| {
        panic!(
            "{} 的 `animaGraphQuery` 实参里取不到 `limit`：{e}",
            path.display()
        )
    });
    assert_eq!(
        raw, "GRAPH_PAGE_LIMIT_DEFAULT",
        "前端 `animaGraphQuery` 的 `limit` 必须是具名常量 `GRAPH_PAGE_LIMIT_DEFAULT`\
         （现在写的是 `{raw}`）——裸字面量是与后端默认值脱钩的形态，\
         历史上就是它（300）让 `anima.starmap.page.limit` 静默失效的。实参文本 = {args:?}"
    );

    // ── 真正的断言：前端页大小 == 后端默认值 ──────────────────────────
    let frontend_limit = extract_page_limit(&code, args)
        .unwrap_or_else(|e| panic!("从 {} 解析星图页大小失败：{e}", path.display()));
    let backend_default = crate::anima::graph::GraphQueryRequest::default().limit;
    assert_eq!(
        frontend_limit, backend_default,
        "星图页大小跨端漂移：前端 `GRAPH_PAGE_LIMIT_DEFAULT` = {frontend_limit}，\
         后端 `GraphQueryRequest::default().limit` = {backend_default}。\
         后端 `anima/graph.rs` 的门是「请求字段 == 改造前默认值时才套用 \
         `anima.starmap.page.limit`」——两者不等 ⇒ 该配置键对星图窗口**静默失效**\
         （用户改配置无任何反应、无日志、无报错；本项目已因此失效过一次）。\
         修法：把前端常量改成后端默认值（{backend_default}）——**不要**去改那道门"
    );
}

/// 前端工具 schema 镜像文件（回忆工具 `memory` 一份；2026-12-04 history 工具收口进 memory，historyTool.ts 已删）。
fn chat_request_ts_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/core/chatRequest.ts")
}

/// 从 TS 源里切出工具定义所属的**对象字面量块**：由 `name: '<tool>'` 向前回退到最近的
/// `{`（= 该工具的 `function: {`），再向后配平到匹配的 `}`。
///
/// 为什么必须切块：同一个镜像文件里不止一个工具定义，工具之间又常有同名属性（如 `limit`），
/// 全局 `src.contains("limit: { type: 'number', default: N")` 会被另一个工具的同名属性
/// 满足——这种"跨工具串味"正是旧锚（只比 description / 全局 contains）给出跨端假信心的机制。
///
/// `name: '<tool>'` 命中数必须**恰好 1**（自带切法自检）：0 处 = 扫描器没在看，
/// >1 处 = 「取哪一处」未定义，两者都必须显性失败（本项目已因锚点假绿出过真实事故）。
fn ts_tool_block<'a>(src: &'a str, tool: &str) -> Result<&'a str, String> {
    let needle = format!("name: '{tool}'");
    let hits: Vec<usize> = src.match_indices(&needle).map(|(i, _)| i).collect();
    if hits.len() != 1 {
        return Err(format!(
            "切法自检失败：TS 镜像里 `{needle}` 命中 {} 处（期望恰好 1 处）——\
             0 处 = 锚点没在看（不是「没有问题」）；>1 处 = 「取哪一处」未定义",
            hits.len()
        ));
    }
    let start = hits[0];
    let open = src[..start]
        .rfind('{')
        .ok_or_else(|| format!("`{needle}` 之前找不到所属对象的 `{{`——镜像格式已变更"))?;
    let end = matching_brace(src, open)?;
    Ok(&src[open..=end])
}

/// 从 `src[open]`（必须是 `{`）起做括号配平，返回匹配 `}` 的字节偏移。
///
/// 跳过 `'` / `"` 字符串与反引号模板（描述文本里允许出现括号）。**TS 的 `'` 恒为
/// 字符串起始**，故不用 Rust 侧的 `is_char_literal_start`（那是为生命周期判据写的）。
fn matching_brace(src: &str, open: usize) -> Result<usize, String> {
    if !src[open..].starts_with('{') {
        return Err(format!("偏移 {open} 处不是 `{{`——工具块定位已漂移"));
    }
    let items: Vec<(usize, char)> = src[open..].char_indices().collect();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < items.len() {
        let (off, c) = items[i];
        match c {
            '{' => depth += 1,
            '}' => {
                if depth == 0 {
                    return Err(format!("偏移 {open} 处出现未配对的 `}}`——扫描器已失效"));
                }
                depth -= 1;
                if depth == 0 {
                    return Ok(open + off);
                }
            }
            '\'' | '"' | '`' => i = skip_literal(&items, i, c)?,
            _ => {}
        }
        i += 1;
    }
    Err(format!(
        "偏移 {open} 处的 `{{` 缺少匹配的 `}}`——配平扫描器已失效"
    ))
}

/// 取工具块内某属性的对象文本（`<key>: {` 起配平到匹配 `}`）。
/// 同样自带"命中恰好 1 处"的切法自检（同名属性在一个工具块内必须唯一）。
fn ts_property_block<'a>(block: &'a str, tool: &str, key: &str) -> Result<&'a str, String> {
    let needle = format!("{key}: {{");
    let hits: Vec<usize> = block.match_indices(&needle).map(|(i, _)| i).collect();
    if hits.len() != 1 {
        return Err(format!(
            "切法自检失败：工具 `{tool}` 的块里 `{needle}` 命中 {} 处（期望恰好 1 处）",
            hits.len()
        ));
    }
    let open = hits[0] + needle.len() - 1;
    let end = matching_brace(block, open)?;
    Ok(&block[open..=end])
}

/// 属性对象里的 `default: <数字>` 值（无 `default:` → `None`）。
///
/// `Option` 双向比对（而不是"只在 Rust 有 default 时才比"）：TS 侧**多**声明一个
/// 执行器不认的 default 同样是漂移——LLM 会照它填参。两侧必须同为 Some 且相等，或同为 None。
fn ts_property_default(prop: &str, tool: &str, key: &str) -> Result<Option<f64>, String> {
    let Some(pos) = prop.find("default:") else {
        return Ok(None);
    };
    let rest = prop[pos + "default:".len()..].trim_start();
    let lit: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    lit.parse::<f64>().map(Some).map_err(|e| {
        format!(
            "工具 `{tool}` 的属性 `{key}` 的 `default:` 不是数字字面量（{:?}）：{e}",
            rest.chars().take(24).collect::<String>()
        )
    })
}

/// **工具 schema 跨端逐字守护**（2026-09-23，「全量对话记录」改造 D4/D5）。
///
/// 为什么必须守：前端**确实会把** `MEMORY_TOOL_DEFINITION` push 进请求的 `tools`
/// （`chatRequest.ts`；2026-12-04 起这是唯一的回忆工具——`history` 已收口、不再注入），而
/// **执行器在 Rust**（`recall_tool_definitions()` → `execute_recall_tool`）。两端 description /
/// 参数说明一旦分叉，LLM 看到的
/// 契约就与执行器不符 —— 本项目已踩过同类坑：前端声明了执行器不认的富 schema，
/// 整段 JSON 被当成 query 传进去，召回结果变垃圾却无任何报错。
///
/// 判据取"**Rust 的每个描述字符串必须逐字出现在 TS 镜像文件里**"，而不是反向：
/// Rust 是契约的单一真相源（执行器在这边），TS 是镜像。TS 侧多写一句会被
/// 本测试放过（无害），但**少写或改写一个字就红**（有害）。
///
/// **2026-09-23 扩展（D3/A-1）**：旧版**只比 description**，对 `default` 零覆盖 ——
/// `memory.limit` 两端都声明 `default: 10` 而执行器真值是 `5`（`TOOL_DEFAULT_TOP_K`），
/// 长期无人发现，正是本锚给了"跨端已守护"的**假信心**。现按**工具块**逐属性比对
/// `default` 与 `enum`（见 `ts_tool_block` 的切块理由：两个工具都有 `limit`，
/// 全局 `contains` 会串味）。
///
/// **2026-09-23 收窄（D3 收尾）**：`default` / `enum` 已按块比对了，但**工具级与参数级
/// description 仍走全局 `ts_src.contains(...)`** —— 上一条注释描述的"串味"在 description
/// 这半**原封不动地留着**：`memory.limit` 的「最多返回条数」被 `history.limit` 的
/// 「最多返回条数（默认 10，上限 50）」满足，改写前者锚照样绿。现两者都收窄到
/// `ts_tool_block` 切出的块内 ⇒ 本锚对「工具级 + 参数级 description / default / enum」
/// **四项全覆盖且全部按块**。变异验证：改 TS 里 `memory` 的 description 一个字 → 红。
#[test]
fn test_recall_tool_definitions_match_frontend_mirror() {
    let path = chat_request_ts_path();
    let ts_src = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "无法读取前端工具镜像 {}（{e}）——跨端 schema 漂移守护需要它。\
             若文件被移动/删除，请同步更新本测试的路径",
            path.display()
        )
    });

    let defs = crate::ai_chat::tools::recall_tool_definitions();
    assert_eq!(
        defs.len(),
        1,
        "回忆类工具应恰为 memory 一个（history 已收口为不注入的兼容别名）"
    );

    for def in &defs {
        assert!(
            def.description.chars().count() >= 20,
            "{} 的 description 过短，疑似被清空 —— 前端镜像无从对齐",
            def.name
        );

        // 本工具的**独立镜像块**（`function: { name: '<tool>' … }`）：工具级 description、
        // 参数级 description、`default`、`enum` **全部**只在块内比对。
        //
        // **2026-09-23 收窄（D3 收尾）**：工具级与参数级 description 此前都走全局
        // `ts_src.contains(...)`（把两份镜像文件拼起来整串搜），于是 `memory.limit` 的
        // 「最多返回条数」被 `history.limit` 的「最多返回条数（默认 10，上限 50）」满足
        // —— 改坏 `memory` 的这句参数说明锚照样绿。`default` 那半已按块比对，description
        // 这半当时漏了，正是旧锚给出跨端假信心的机制本身。
        let block = ts_tool_block(&ts_src, &def.name).unwrap_or_else(|e| panic!("{e}"));

        assert!(
            block.contains(def.description.as_str()),
            "工具 `{}` 的 description 与前端镜像**不再逐字一致**。\n\
             比对范围 = **该工具自己的镜像块**（不是整份 TS 源 —— 跨工具 `contains` 会让\
             A 工具的文案满足 B 工具的断言，这正是旧锚的假信心机制）。\n\
             Rust（执行器侧，单一真相源）: {:?}\n\
             修法：把这段话逐字同步进 \
             src/core/chatRequest.ts；**不要**改 Rust 去迁就前端 —— \
             执行器在 Rust，改了就会让 LLM 看到的契约与执行器脱钩。",
            def.name,
            def.description
        );

        let props = def.input_schema["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{} 的 input_schema 缺少 properties", def.name));
        for (key, spec) in props {
            // ① description：无 description 的属性（如 enum-only）不参与这一项。
            //    同工具块内比对（2026-09-23 收窄，见上方注释）。
            if let Some(desc) = spec["description"].as_str() {
                assert!(
                    block.contains(desc),
                    "工具 `{}` 的参数 `{key}` 描述与前端镜像不再逐字一致（比对范围 = 该工具的\
                     镜像块）：{desc:?}",
                    def.name
                );
            }

            // ② default（D3 扩展）：**双向**比对 —— TS 侧多声明一个执行器不认的
            //    default 同样是漂移（LLM 会照它填参）。
            let prop = ts_property_block(block, &def.name, key).unwrap_or_else(|e| panic!("{e}"));
            let rust_default = spec["default"].as_f64();
            let ts_default =
                ts_property_default(prop, &def.name, key).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                ts_default, rust_default,
                "工具 `{}` 的参数 `{key}` 的 `default` 跨端不一致：\
                 前端镜像 {ts_default:?} vs Rust 契约 {rust_default:?}。\n\
                 Rust 是执行器侧单一真相源；`memory.limit` 曾两端同写 10 而执行器真值 5，\
                 因为旧锚只比 description 而无人发现。实参块 = {prop:?}",
                def.name
            );

            // ③ enum（顺带）：Rust 的枚举值域必须在镜像块里逐字出现
            if let Some(arr) = spec["enum"].as_array() {
                let expected: Vec<String> = arr
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(|s| format!("'{s}'"))
                            .unwrap_or_else(|| panic!("{} 的 {key}.enum 含非字符串项", def.name))
                    })
                    .collect();
                let needle = format!("enum: [{}]", expected.join(", "));
                assert!(
                    prop.contains(&needle),
                    "工具 `{}` 的参数 `{key}` 的 enum 跨端不一致：期望镜像里出现 `{needle}`，\
                     实参块 = {prop:?}",
                    def.name
                );
            }
        }
    }
}
