// L3 Agent 核心 — 技能注入原子工具 + 设置页技能列表数据源
// 职责: 从 {appData}/skills/ 加载技能进 LLM 上下文（`skill` 工具），
//   并向设置页技能管理提供**同一份**多源技能列表（`list_skill_files` command）。
//   支持两种布局：顶层扁平 `*.md` + agentskills.io 惯例 `<name>/SKILL.md`（目录名作 stem）
//   额外源: 插件 skill 目录 + ~/.agents/skills/（npx skills add -g 安装位置）+ 用户自定义目录（skills.dirs）
// 规则: R3.3.4 限制#34（工具错误不中断回合，Err 回传 LLM 不 panic）, R3.3.3 32KB 截断（走 dispatch 上层 truncate_tool_result）
//       限制#12 非测试代码无 unwrap/expect/panic；只读工具，无写路径，danger Safe（dispatch 白名单已接线）
//
// 单一实现源（2026-09-11）：聚合逻辑 `aggregate_skills` 同时服务 `skill` 工具与
// `list_skill_files`，设置页所见 = LLM 所见。此前设置页另有一份前端 fs 插件实现
// （SkillManager.loadSkillFiles），受 capability scope 限制（~/.agents 越界必抛，
// 且抛点无 per-root 隔离 → 每次返回空表）；改由本模块提供后该实现已删除。
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use ts_rs::TS;

/// dispatch 层 truncate_tool_result 的截断上限（原 8KB，2026-10-06 提到 32KB——8KB 装不下常见技能文件）。
/// 保持同步（agent_loop.rs MAX_TOOL_RESULT_BYTES）；此处仅用于判断「是否会被截断」，实际截断仍由 dispatch 做。
const SKILL_TRUNCATE_LIMIT: usize = 32 * 1024;

/// 用户自定义技能目录配置 key（ConfigStore，字符串数组；设置页 Skill 管理维护）。
/// 与前端 SkillManager `SKILL_DIRS_KEY` 同源，两侧勿单独改名
/// （跨端一致性由 drift_guard::test_skill_config_keys_match_frontend 守护）。
pub const SKILL_DIRS_KEY: &str = "skills.dirs";

/// 本地技能清单配置 key（ConfigStore，`AgentSkill[]`；设置页读写，`config_tool`
/// 作为「技能清单」对 LLM 开放读写的同一键）。
///
/// **技能域唯一真相源**：config_tool 的白名单/目录表、skill_evolution 的 adopt 写入
/// 与 gate 读取一律引用本常量，禁止再各自写字面量。
///
/// 2026-09-11 修正：skill_evolution 此前自带一份值不同的副本
/// （`"yeli_agent_skills_v2"`，注释还写着「前端 SkillManager 的存储键…与 UI 完全兼容」），
/// 而 UI 早已改用本键 → adopt 产出的技能设置页看不见、也进不了 LLM 注入，
/// gate 的现有技能去重上下文同样取错键。详见
/// docs/removed-20260911-skill-legacy-cluster.md。
pub const SKILLS_LIST_KEY: &str = "skills.list";

/// 技能文件变更广播 key（`config://changed` payload 的 `key` 字段）。
/// config_tool 的 skill 安装技能文件后发它，前端据此热重载文件源列表——
/// 两侧漂移同样会**静默失联**（列表不刷新且无报错），故一并收进本真相源。
pub const SKILLS_FILES_KEY: &str = "skills.files";

/// 单个技能文件解析结果
struct SkillEntry {
    /// 源文件路径（超长截断时提示 LLM 用 read 工具读取完整文件）
    path: PathBuf,
    /// 该文件所属的**扫描目录**（与 `path` 差一层：子目录布局下 path 含 <name>/SKILL.md）。
    /// 设置页据此显示「来源目录」与「外部」徽章。
    source_dir: PathBuf,
    /// 文件名去 .md（无 frontmatter name 时的回退名）
    stem: String,
    /// 技能名：frontmatter name 优先，缺省取 stem
    name: String,
    description: String,
    category: String,
    /// tags 清洗后逗号连接（镜像前端：去 [] 与空白）
    tags: String,
    priority: String,
    trigger: String,
    /// frontmatter 后的正文（无 frontmatter 时整文件）
    body: String,
}

/// 解析技能文件内容（镜像前端 parseSkillFile）。
/// frontmatter = `---\n` 开头 + 首个 `\n---\n` 闭合的 key: value 块，其后为 body；
/// 无 frontmatter → 整文件作 body，name 取文件名去 `.md`。
/// 容忍 Windows CRLF（Notepad 手写文件），统一转 LF 后再解析。
fn parse_skill_file(content: &str, stem: &str, path: PathBuf, source_dir: PathBuf) -> SkillEntry {
    let content = content.replace("\r\n", "\n");
    let mut meta: HashMap<String, String> = HashMap::new();
    let body: String;

    match content.strip_prefix("---\n") {
        Some(rest) => {
            if let Some(after) = rest.strip_prefix("---\n") {
                // 空 frontmatter（`---\n---\nbody`）
                body = after.trim().to_string();
            } else if let Some(end) = rest.find("\n---\n") {
                for line in rest[..end].split('\n') {
                    if let Some(idx) = line.find(':') {
                        let key = line[..idx].trim();
                        let val = line[idx + 1..].trim();
                        if !key.is_empty() {
                            meta.insert(key.to_string(), val.to_string());
                        }
                    }
                }
                body = rest[end + 5..].trim().to_string();
            } else {
                // 有开 `---` 无闭合分隔 → 整文件作 body（与前端正则不匹配的行为一致）
                body = content.clone();
            }
        }
        None => {
            body = content;
        }
    }

    let name = meta
        .get("name")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| stem.to_string());
    let description = meta.get("description").cloned().unwrap_or_default();
    let category = meta.get("category").cloned().unwrap_or_default();
    let priority = meta.get("priority").cloned().unwrap_or_default();
    let trigger = meta.get("trigger").cloned().unwrap_or_default();
    // 镜像前端 tags 清洗：去 [] 与空白，按逗号拆分去空后重连
    let tags = meta
        .get("tags")
        .map(|raw| {
            raw.chars()
                .filter(|c| *c != '[' && *c != ']' && !c.is_whitespace())
                .collect::<String>()
                .split(',')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    SkillEntry {
        path,
        source_dir,
        stem: stem.to_string(),
        name,
        description,
        category,
        tags,
        priority,
        trigger,
        body,
    }
}

fn read_skill_file(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("无法读取技能文件: {}", e))
}

/// 读取技能目录下所有技能（按名排序）。两种布局：
/// - 顶层扁平 `*.md`（大小写不敏感）—— stem = 文件名去扩展名
/// - agentskills.io 惯例 `<name>/SKILL.md` —— stem = 目录名（frontmatter name 优先于 stem）
///   目录不存在 → 空列表；单个文件读取失败 → 跳过并记 warn（镜像前端 loadSkillFiles 的跳过逻辑）。
///   子目录内无 SKILL.md → 静默跳过（技能附属资源目录，非技能）。
fn read_all_skills(skills_dir: &Path) -> Result<Vec<SkillEntry>, String> {
    if !skills_dir.is_dir() {
        return Ok(Vec::new());
    }
    let rd = std::fs::read_dir(skills_dir).map_err(|e| format!("读取技能目录失败: {}", e))?;
    let mut out = Vec::new();
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("[skill_tool] 读取技能目录项失败: {}", e);
                continue;
            }
        };
        let path = entry.path();
        let fname = entry.file_name().to_string_lossy().to_string();

        if path.is_dir() {
            // agentskills.io 布局：<name>/SKILL.md。候选大小写兼容：
            // Windows FS 大小写不敏感（首个即命中）；Unix 惯例为大写，回退小写。
            for candidate in ["SKILL.md", "skill.md"] {
                let skill_md = path.join(candidate);
                if skill_md.is_file() {
                    match read_skill_file(&skill_md) {
                        Ok(content) => {
                            // 同目录内同名去重（扁平 dup.md 与 dup/SKILL.md 共存时先入者胜）
                            let entry = parse_skill_file(
                                &content,
                                &fname,
                                skill_md,
                                skills_dir.to_path_buf(),
                            );
                            if !out
                                .iter()
                                .any(|s: &SkillEntry| s.name.eq_ignore_ascii_case(&entry.name))
                            {
                                out.push(entry);
                            }
                        }
                        Err(e) => tracing::warn!("[skill_tool] 跳过技能目录 {}: {}", fname, e),
                    }
                    break;
                }
            }
            continue;
        }

        if !fname.to_lowercase().ends_with(".md") {
            continue;
        }
        let stem = fname[..fname.len() - 3].to_string();
        match read_skill_file(&path) {
            Ok(content) => {
                let entry = parse_skill_file(&content, &stem, path, skills_dir.to_path_buf());
                if !out
                    .iter()
                    .any(|s: &SkillEntry| s.name.eq_ignore_ascii_case(&entry.name))
                {
                    out.push(entry);
                }
            }
            Err(e) => tracing::warn!("[skill_tool] 跳过技能文件 {}: {}", fname, e),
        }
    }
    // 确定性输出：按名排序
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

/// 单技能完整输出（metadata 摘要 + 空行 + body），无的字段省略
fn format_skill(s: &SkillEntry) -> String {
    let mut out = String::new();
    out.push_str(&format!("技能: {}\n", s.name));
    if !s.description.is_empty() {
        out.push_str(&format!("描述: {}\n", s.description));
    }
    if !s.category.is_empty() {
        out.push_str(&format!("分类: {}\n", s.category));
    }
    if !s.tags.is_empty() {
        out.push_str(&format!("标签: {}\n", s.tags));
    }
    if !s.priority.is_empty() {
        out.push_str(&format!("优先级: {}\n", s.priority));
    }
    if !s.trigger.is_empty() {
        out.push_str(&format!("触发词: {}\n", s.trigger));
    }
    out.push('\n');
    out.push_str(&s.body);
    out
}

/// 技能列表输出：逐行 `name — description`（无描述时仅 name），附触发词（有则）。
/// P1-2：trigger 让 LLM 判断「什么场景该用哪个技能」——此前列表只有描述。
fn list_skills(skills: &[SkillEntry]) -> String {
    if skills.is_empty() {
        return "无可用技能".to_string();
    }
    let lines: Vec<String> = skills
        .iter()
        .map(|s| {
            let base = if s.description.is_empty() {
                s.name.clone()
            } else {
                format!("{} — {}", s.name, s.description)
            };
            if s.trigger.is_empty() {
                base
            } else {
                format!("{}（触发词: {}）", base, s.trigger)
            }
        })
        .collect();
    lines.join("\n")
}

/// ~/.agents/skills/ —— agentskills.io 跨厂商惯例目录（`npx skills add -g` 安装位置，
/// Codex/Cursor/Goose 等共用）。Windows 读 USERPROFILE，Unix 读 HOME；均缺失 → 不扫描。
fn agents_home_skills_dir() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".agents").join("skills"))
}

/// 用户自定义技能目录（ConfigStore `skills.dirs`，字符串数组；设置页管理）。
/// ConfigManager 未挂载（测试 mock）或值非数组 → 空列表；无效条目静默跳过。
fn config_skill_dirs<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Vec<PathBuf> {
    use tauri::Manager;
    let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return Vec::new();
    };
    cm.get_raw(SKILL_DIRS_KEY)
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

/// 额外技能源收集：插件 skill 目录 + ~/.agents/skills/ + 用户自定义目录。
/// 插件目录实时读取（PluginManager.skill_dirs()——插件卸载即自动消失）。
fn collect_extra_skill_dirs<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Vec<PathBuf> {
    use tauri::Manager;
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(pm) = app.try_state::<std::sync::Arc<crate::plugins::PluginManager>>() {
        dirs.extend(pm.skill_dirs());
    }
    if let Some(home_skills) = agents_home_skills_dir() {
        dirs.push(home_skills);
    }
    dirs.extend(config_skill_dirs(app));
    dirs
}

/// 聚合全部技能源（主目录 `{appData}/skills/` + 额外源），返回按名排序的列表。
///
/// 聚合规则：主目录先入，额外目录同名（大小写不敏感）跳过——用户主目录技能
/// 不可被插件/外部源遮蔽。
///
/// **单一实现源**：`skill` 工具与 `list_skill_files`（设置页）共用本函数，
/// 保证「设置页所见 = LLM 所见」。
///
/// 容错：单个源不可读（目录不存在 / 权限不足 / 路径越界）→ `read_all_skills`
/// 返回 `Err`，此处 `unwrap_or_default` 降级为空列表，**不影响其余源**。
/// 设置页因此不会因某一个源失效而清空整表（旧前端实现缺此隔离，见文件头注释）。
fn aggregate_skills(app_data: &Path, extra_dirs: &[PathBuf]) -> Vec<SkillEntry> {
    let mut skills = read_all_skills(&app_data.join("skills")).unwrap_or_default();
    for dir in extra_dirs {
        for entry in read_all_skills(dir).unwrap_or_default() {
            let shadowed = skills
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(&entry.name));
            if !shadowed {
                skills.push(entry);
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// TOOL_CATALOG 登记项（`skill` + `skill` 合并为单一 `skill`）。目录等级取最严的 Confirm；
/// 实际等级由 `effective_danger_level` 按 action 细分（list / load → Safe；install / remove → Confirm）。
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "skill",
    danger: crate::ai_chat::types::DangerLevel::Confirm,
    concurrent: false,
    // 汇报回合按名放行，dispatch 再按 action 收窄到只读子集（见 `tools::report_safe_actions`）
    report_safe: true,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_SLOW_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// `skill` 的全部 action（schema 枚举、错误提示与危险分级单测共用）。
pub(crate) const SKILL_ACTIONS: &[&str] = &["list", "load", "install", "remove"];

/// 模型看见的 schema（builtin_tool_definitions 引用）。
pub fn tool_definition() -> crate::ai_chat::types::ToolDefinition {
    crate::ai_chat::types::ToolDefinition {
        name: "skill".into(),
        description: "技能库，用 action 选择：list 列出可用技能；load 按 name 加载某个技能的完整内容进上下文；install 安装或覆盖更新技能文件（{应用数据}/skills/<name>.md，装完即可 load），需要 name（仅字母/数字/_/-）+ content（SKILL.md 全文：frontmatter 元数据 + 正文，frontmatter 建议含 name/description/trigger）；remove 按 name 删除已安装的技能。技能是你自我扩展能力的方式——把反复使用的工作方法沉淀为技能".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":SKILL_ACTIONS},
            "name":{"type":"string","description":"load/install/remove 的技能名"},
            "content":{"type":"string","description":"install 时的 SKILL.md 完整内容"}
        },"required":["action"]}),
        output_schema: None,
        danger_level: crate::ai_chat::types::DangerLevel::Confirm,
    }
}

/// 技能工具核心逻辑（额外目录显式注入——测试传空列表保证封闭性，不依赖真实
/// ~/.agents 或 ConfigStore）。
fn execute_skill_core(
    args: &str,
    app_data: &Path,
    extra_dirs: &[PathBuf],
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let name = v["name"].as_str().map(|s| s.trim());

    let skills = aggregate_skills(app_data, extra_dirs);

    match name {
        Some(n) if !n.is_empty() => load_skill_from(&skills, n),
        _ => Ok(list_skills(&skills)),
    }
}

/// `skill` 工具入口：按 `action` 分流——`list` 列出全部、`load` 取单技能完整内容（只读，无写路径，
/// 目录即边界）；`install` / `remove` 写 `{appData}/skills/`（实现在 `config_tool`，走确认门）。
/// 技能源（优先级从高到低）：
/// - `{appData}/skills/`（用户技能，扁平 *.md + <name>/SKILL.md 布局）
/// - 已加载插件的 skill 目录（manifest.skills 声明 + skill:install 已授权）
/// - ~/.agents/skills/（agentskills.io 惯例，npx skills add -g 安装位置）
/// - 用户自定义目录（skills.dirs 配置）。
pub(crate) async fn execute_skill_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    app_data: &Path,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    match v["action"].as_str().map(str::trim).unwrap_or_default() {
        "list" => execute_skill_core("{}", app_data, &collect_extra_skill_dirs(app)),
        "load" => {
            let name = v["name"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .ok_or("load 需要 name 参数（action=list 可查看可用技能）")?;
            let core_args = serde_json::json!({ "name": name }).to_string();
            execute_skill_core(&core_args, app_data, &collect_extra_skill_dirs(app))
        }
        "install" | "remove" => {
            super::config_tool::execute_skill_manage_tool(app, args, app_data).await
        }
        "" => Err(format!("缺少 action 参数（{}）", SKILL_ACTIONS.join("/"))),
        other => Err(format!(
            "未知 action: {other}（允许 {}）",
            SKILL_ACTIONS.join("/")
        )),
    }
}

// ─── 跨 IPC：设置页技能列表 ──────────────────────────────────

/// 设置页「文件源技能」的 wire 结构（`list_skill_files` command 返回）。
///
/// 前端 `AgentSkill` 的子集：只含文件带来的只读字段，不含 `enabled` /
/// `isExpanded` 等 UI 运行态（由前端构造时补默认值）。
///
/// ⚠️ 类型在 DTO 层定型（tags 数组 / priority 数字）——`SkillEntry` 内部保留
/// 面向 LLM 文本输出的原始形态（tags 逗号串、priority 字符串），在此完成归一，
/// 避免前端二次解析造成两侧口径漂移。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct SkillFileEntry {
    pub name: String,
    pub description: String,
    pub category: String,
    /// frontmatter 之后的正文
    pub content: String,
    pub tags: Vec<String>,
    /// frontmatter `priority`；缺失或非法 → 50
    ///
    /// `#[ts(type = "number")]`：ts-rs 默认把 i64 映射为 TS `bigint`，而前端
    /// `AgentSkill.priority` 是 `number`（JSON 数字反序列化也只可能是 number）。
    /// 同 anima/model.rs 各 i64 字段的既有写法。
    #[ts(type = "number")]
    pub priority: i64,
    pub trigger: String,
    /// 源文件绝对路径
    pub file_path: String,
    /// 所属扫描目录（UI 据此显示「来源目录」与「外部」徽章）
    pub source_dir: String,
}

/// 解析 frontmatter `priority` → i64；缺失/非法 → 50。
///
/// 与前端 `parseInt(raw, 10) || 50` 的差异：此处为**严格**解析，`"80abc"`
/// 这类畸形值落到 50 而非 80。畸形输入无现实来源（frontmatter 由用户/工具写就），
/// 取更可预测的语义。数字前缀的宽容版仅在前端**导入**路径（parseSkillFile）保留，
/// 那条路径不走本函数。
fn parse_priority(raw: &str) -> i64 {
    raw.trim().parse::<i64>().unwrap_or(50)
}

/// 内部解析结果 → 设置页 wire 结构
fn to_file_entry(e: SkillEntry) -> SkillFileEntry {
    SkillFileEntry {
        name: e.name,
        description: e.description,
        category: e.category,
        content: e.body,
        // 内部 tags 是「去 [] 与空白 → 按逗号拆分 → ', ' 重连」的串，
        // 成员本身不含逗号 → 按 ", " 拆回无损
        tags: if e.tags.is_empty() {
            Vec::new()
        } else {
            e.tags.split(", ").map(str::to_string).collect()
        },
        priority: parse_priority(&e.priority),
        trigger: e.trigger,
        file_path: e.path.to_string_lossy().into_owned(),
        source_dir: e.source_dir.to_string_lossy().into_owned(),
    }
}

/// 设置页技能管理：返回全部文件源技能（与 `skill` 工具同一聚合结果）。
///
/// 技能源与 `skill` 工具完全一致——主目录 + 插件 skill 目录 + `~/.agents/skills/`
/// + 用户自定义目录，设置页因此是 agent 实际视野的快照。
///
/// 只读 command，无写路径。ACL 仅 settings 窗口放行
/// （capabilities/settings.json `allow-list-skill-files`）；
/// 另需登记 lib.rs `generate_handler!` 与 build.rs AppManifest 命令白名单——
/// 三处缺一即全窗口静默失效。
#[tauri::command]
pub async fn list_skill_files<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Vec<SkillFileEntry>, String> {
    use tauri::Manager;
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法解析应用数据目录: {}", e))?;
    let extra_dirs = collect_extra_skill_dirs(&app);
    Ok(aggregate_skills(&app_data, &extra_dirs)
        .into_iter()
        .map(to_file_entry)
        .collect())
}

/// 从已聚合的技能列表按名取技能完整内容（stem 优先，其次 frontmatter name，
/// 大小写不敏感）。找不到 → Err「技能不存在: X」。
/// 超长技能（>32KB 会被 dispatch 层截断）：头部前置完整文件路径 + 总大小 + 具体续读
/// offset——头部位于截断保留区，LLM 必然能看到。read 已支持 offset/limit 分段读。
fn load_skill_from(skills: &[SkillEntry], name: &str) -> Result<String, String> {
    let matched = skills
        .iter()
        .find(|s| s.stem.eq_ignore_ascii_case(name))
        .or_else(|| skills.iter().find(|s| s.name.eq_ignore_ascii_case(name)));
    match matched {
        Some(s) => {
            let formatted = format_skill(s);
            if formatted.len() > SKILL_TRUNCATE_LIMIT {
                Ok(format!(
                    "[注意: 此技能正文较长（{} KB），>32KB 部分会被截断。完整文件位于: {}\n读取后半部分示例: {{\"path\": \"{}\", \"offset\": {}, \"limit\": 32768}}]\n\n{}",
                    formatted.len() / 1024,
                    s.path.display(),
                    s.path.display(),
                    SKILL_TRUNCATE_LIMIT,
                    formatted
                ))
            } else {
                Ok(formatted)
            }
        }
        None => Err(format!("技能不存在: {}", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const REVIEW_MD: &str = "---
name: review
description: 代码审查规范
category: development
tags: [code-review, quality]
priority: 80
trigger: 审查, review, code
---
这是 review 技能的正文字
";

    fn setup_skills(tmp: &std::path::Path) -> std::path::PathBuf {
        let skills = tmp.join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        skills
    }

    #[test]
    fn test_skill_by_name_returns_metadata_and_body() {
        let tmp = tempdir().unwrap();
        std::fs::write(setup_skills(tmp.path()).join("review.md"), REVIEW_MD).unwrap();
        let res = execute_skill_core(r#"{"name":"review"}"#, tmp.path(), &[]).unwrap();
        assert!(res.contains("技能: review"), "got: {res}");
        assert!(res.contains("描述: 代码审查规范"), "got: {res}");
        assert!(res.contains("分类: development"), "got: {res}");
        assert!(res.contains("标签: code-review, quality"), "got: {res}");
        assert!(res.contains("优先级: 80"), "got: {res}");
        assert!(res.contains("触发词: 审查, review, code"), "got: {res}");
        assert!(res.contains("这是 review 技能的正文字"), "got: {res}");
    }

    #[test]
    fn test_skill_list_without_name() {
        let tmp = tempdir().unwrap();
        std::fs::write(setup_skills(tmp.path()).join("review.md"), REVIEW_MD).unwrap();
        let res = execute_skill_core("{}", tmp.path(), &[]).unwrap();
        assert!(res.contains("review — 代码审查规范"), "got: {res}");
        // P1-2：list 附触发词——LLM 需要知道「什么场景该用哪个技能」
        assert!(res.contains("触发词: 审查, review, code"), "got: {res}");
    }

    #[test]
    fn test_skill_not_found() {
        let tmp = tempdir().unwrap();
        std::fs::write(setup_skills(tmp.path()).join("review.md"), REVIEW_MD).unwrap();
        let err = execute_skill_core(r#"{"name":"nope"}"#, tmp.path(), &[]).unwrap_err();
        assert!(err.contains("技能不存在: nope"), "got: {err}");
    }

    #[test]
    fn test_skill_no_frontmatter_uses_filename_and_full_body() {
        let tmp = tempdir().unwrap();
        std::fs::write(
            setup_skills(tmp.path()).join("note.md"),
            "这是没有 frontmatter 的正文\n第二行\n",
        )
        .unwrap();
        let res = execute_skill_core(r#"{"name":"note"}"#, tmp.path(), &[]).unwrap();
        assert!(res.contains("技能: note"), "got: {res}");
        assert!(
            res.contains("这是没有 frontmatter 的正文\n第二行"),
            "got: {res}"
        );
    }

    #[test]
    fn test_skill_frontmatter_name_matches() {
        let tmp = tempdir().unwrap();
        std::fs::write(
            setup_skills(tmp.path()).join("file_a.md"),
            "---\nname: my-skill\ndescription: 按名匹配\n---\n正文",
        )
        .unwrap();
        let res = execute_skill_core(r#"{"name":"my-skill"}"#, tmp.path(), &[]).unwrap();
        assert!(res.contains("技能: my-skill"), "got: {res}");
        assert!(res.contains("正文"), "got: {res}");
    }

    #[test]
    fn test_skill_empty_dir_lists_empty_text_not_err() {
        let tmp = tempdir().unwrap();
        setup_skills(tmp.path());
        let res = execute_skill_core("{}", tmp.path(), &[]).unwrap();
        assert!(res.contains("无可用技能"), "got: {res}");
    }

    #[test]
    fn test_skill_missing_dir_not_found() {
        let tmp = tempdir().unwrap(); // 无 skills 子目录
        let err = execute_skill_core(r#"{"name":"x"}"#, tmp.path(), &[]).unwrap_err();
        assert!(err.contains("技能不存在: x"), "got: {err}");
    }

    #[test]
    fn test_skill_uppercase_extension_listed() {
        let tmp = tempdir().unwrap();
        std::fs::write(
            setup_skills(tmp.path()).join("up.MD"),
            "---\nname: up\n---\nBODY",
        )
        .unwrap();
        let res = execute_skill_core("{}", tmp.path(), &[]).unwrap();
        assert!(res.contains("up"), "got: {res}");
    }

    #[test]
    fn test_skill_crlf_tolerated() {
        let tmp = tempdir().unwrap();
        std::fs::write(
            setup_skills(tmp.path()).join("crlf.md"),
            "---\r\nname: crlf-skill\r\ndescription: CRLF 文件\r\n---\r\n正文\r\n",
        )
        .unwrap();
        let res = execute_skill_core(r#"{"name":"crlf-skill"}"#, tmp.path(), &[]).unwrap();
        assert!(res.contains("技能: crlf-skill"), "got: {res}");
        assert!(res.contains("描述: CRLF 文件"), "got: {res}");
        assert!(res.contains("正文"), "got: {res}");
    }

    /// 超长技能（>32KB 触发 dispatch 截断）：头部必须带完整文件路径 + 总大小 +
    /// offset 分段读示例（read 已支持 offset，旧「read 全文」对超长技能是空头承诺），
    /// 且提示位于最前（截断保留头部 → LLM 必然可见）。
    #[test]
    fn test_skill_overlong_prepends_path_note() {
        let tmp = tempdir().unwrap();
        let long_body = "X".repeat(40 * 1024); // 40KB > 32KB 截断上限
        std::fs::write(
            setup_skills(tmp.path()).join("big.md"),
            format!("---\nname: big\ndescription: 超长技能\n---\n{long_body}"),
        )
        .unwrap();
        let res = execute_skill_core(r#"{"name":"big"}"#, tmp.path(), &[]).unwrap();
        assert!(res.starts_with("[注意"), "提示应在最前: {}", &res[..40]);
        assert!(res.contains("big.md"), "提示应含文件路径: {}", &res[..300]);
        assert!(
            res.contains("offset"),
            "提示应含 offset 分段读示例: {}",
            &res[..300]
        );
        assert!(
            res.contains("32768"),
            "offset 示例起点应为 32768: {}",
            &res[..300]
        );
        // 短技能不带提示
        std::fs::write(
            setup_skills(tmp.path()).join("small.md"),
            "---\nname: small\n---\n短正文",
        )
        .unwrap();
        let res2 = execute_skill_core(r#"{"name":"small"}"#, tmp.path(), &[]).unwrap();
        assert!(!res2.contains("[注意"), "短技能不应带截断提示: {res2}");
    }

    // ── agentskills.io 子目录布局 <name>/SKILL.md ──

    /// 子目录 SKILL.md：目录名作 stem（按目录名可调），frontmatter name 亦可调
    #[test]
    fn test_skill_subdir_skill_md_loaded() {
        let tmp = tempdir().unwrap();
        let dir = setup_skills(tmp.path()).join("last30days");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: last-30-days\ndescription: 近 30 天分析\n---\nlast30days 正文",
        )
        .unwrap();
        // 目录名作 stem 可调
        let by_dir = execute_skill_core(r#"{"name":"last30days"}"#, tmp.path(), &[]).unwrap();
        assert!(by_dir.contains("技能: last-30-days"), "got: {by_dir}");
        assert!(by_dir.contains("last30days 正文"), "got: {by_dir}");
        // frontmatter name 亦可调
        let by_fm = execute_skill_core(r#"{"name":"last-30-days"}"#, tmp.path(), &[]).unwrap();
        assert!(by_fm.contains("last30days 正文"), "got: {by_fm}");
        // 列表亦可见
        let list = execute_skill_core("{}", tmp.path(), &[]).unwrap();
        assert!(list.contains("last-30-days — 近 30 天分析"), "got: {list}");
    }

    /// 小写 skill.md 兼容（Unix 大小写敏感 FS 下回退候选）
    #[test]
    fn test_skill_subdir_lowercase_skill_md() {
        let tmp = tempdir().unwrap();
        let dir = setup_skills(tmp.path()).join("foo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("skill.md"), "---\nname: foo\n---\nFOO 正文").unwrap();
        let res = execute_skill_core(r#"{"name":"foo"}"#, tmp.path(), &[]).unwrap();
        assert!(res.contains("FOO 正文"), "got: {res}");
    }

    /// 子目录无 SKILL.md → 静默跳过（附属资源目录非技能）
    #[test]
    fn test_skill_subdir_without_skill_md_skipped() {
        let tmp = tempdir().unwrap();
        let dir = setup_skills(tmp.path()).join("assets-only");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "非技能资源").unwrap();
        let res = execute_skill_core("{}", tmp.path(), &[]).unwrap();
        assert!(res.contains("无可用技能"), "got: {res}");
    }

    /// 额外目录聚合：额外源技能可加载；主目录同名技能优先（遮蔽额外源）
    #[test]
    fn test_extra_dir_aggregated_and_shadowed() {
        let tmp = tempdir().unwrap();
        let main = setup_skills(tmp.path());
        std::fs::write(
            main.join("review.md"),
            "---\nname: review\ndescription: 主目录版\n---\n主目录 review 正文",
        )
        .unwrap();

        let extra = tmp.path().join("extra_skills");
        std::fs::create_dir_all(&extra).unwrap();
        // 额外源扁平 .md（同名 review → 应被主目录遮蔽）
        std::fs::write(
            extra.join("review.md"),
            "---\nname: review\ndescription: 额外源版\n---\n额外源 review 正文",
        )
        .unwrap();
        // 额外源子目录布局（不重名 → 应可加载）
        let sub = extra.join("last30days");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join("SKILL.md"),
            "---\nname: last30days\n---\n额外源子目录正文",
        )
        .unwrap();

        // 同名遮蔽：调用 review 得主目录版
        let review = execute_skill_core(
            r#"{"name":"review"}"#,
            tmp.path(),
            std::slice::from_ref(&extra),
        )
        .unwrap();
        assert!(review.contains("主目录 review 正文"), "got: {review}");
        assert!(!review.contains("额外源 review 正文"), "got: {review}");
        // 不重名：额外源子目录技能可加载
        let last = execute_skill_core(
            r#"{"name":"last30days"}"#,
            tmp.path(),
            std::slice::from_ref(&extra),
        )
        .unwrap();
        assert!(last.contains("额外源子目录正文"), "got: {last}");
        // 列表两技能均在，无重复 review
        let list = execute_skill_core("{}", tmp.path(), &[extra]).unwrap();
        assert_eq!(list.matches("review").count(), 1, "got: {list}");
        assert!(list.contains("last30days"), "got: {list}");
    }

    /// 额外目录不存在 → 空列表，不报错
    #[test]
    fn test_extra_dir_missing_ok() {
        let tmp = tempdir().unwrap();
        setup_skills(tmp.path());
        let res = execute_skill_core("{}", tmp.path(), &[tmp.path().join("nope")]).unwrap();
        assert!(res.contains("无可用技能"), "got: {res}");
    }

    /// 主目录内扁平 .md 与同名子目录布局共存：扫描序内先入者胜（文件/目录均按
    /// read_dir 返回序）——本测试只断言两者之一被加载且列表不重复
    #[test]
    fn test_flat_and_subdir_same_name_no_duplicates() {
        let tmp = tempdir().unwrap();
        let skills = setup_skills(tmp.path());
        std::fs::write(
            skills.join("dup.md"),
            "---\nname: dup\ndescription: 扁平版\n---\n扁平正文",
        )
        .unwrap();
        let dir = skills.join("dup");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: dup\ndescription: 子目录版\n---\n子目录正文",
        )
        .unwrap();
        let list = execute_skill_core("{}", tmp.path(), &[]).unwrap();
        assert_eq!(list.matches("dup").count(), 1, "got: {list}");
    }

    // ── 设置页 wire 结构（SkillFileEntry / list_skill_files）──

    /// 聚合 + DTO 转换的测试辅助（免去每处重复的 map 链）
    fn file_entries(app_data: &std::path::Path, extra: &[PathBuf]) -> Vec<SkillFileEntry> {
        aggregate_skills(app_data, extra)
            .into_iter()
            .map(to_file_entry)
            .collect()
    }

    /// DTO 类型定型：tags 拆为数组、priority 转数字、source_dir = 扫描根目录
    #[test]
    fn test_file_entry_typing_and_source_dir() {
        let tmp = tempdir().unwrap();
        let skills = setup_skills(tmp.path());
        std::fs::write(skills.join("review.md"), REVIEW_MD).unwrap();

        let entries = file_entries(tmp.path(), &[]);
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.name, "review");
        assert_eq!(e.description, "代码审查规范");
        assert_eq!(e.category, "development");
        assert_eq!(e.tags, vec!["code-review", "quality"], "tags 应为数组");
        assert_eq!(e.priority, 80, "priority 应为数字");
        assert_eq!(e.trigger, "审查, review, code");
        assert!(e.content.contains("这是 review 技能的正文字"));
        // source_dir 是扫描根目录，file_path 指向具体文件——两者不可混同
        assert_eq!(e.source_dir, skills.to_string_lossy().into_owned());
        assert_eq!(
            e.file_path,
            skills.join("review.md").to_string_lossy().into_owned()
        );
    }

    /// 无 frontmatter → 名取文件名、tags 空数组、priority 回落 50
    #[test]
    fn test_file_entry_without_frontmatter() {
        let tmp = tempdir().unwrap();
        let skills = setup_skills(tmp.path());
        std::fs::write(skills.join("note.md"), "裸正文").unwrap();

        let entries = file_entries(tmp.path(), &[]);
        assert_eq!(entries[0].name, "note");
        assert_eq!(entries[0].category, "");
        assert!(entries[0].tags.is_empty());
        assert_eq!(entries[0].priority, 50);
    }

    /// priority 解析：缺失/非数字 → 50；空白容忍
    #[test]
    fn test_priority_parsing() {
        assert_eq!(parse_priority(""), 50, "缺失应为 50");
        assert_eq!(parse_priority("abc"), 50, "非数字应为 50");
        assert_eq!(parse_priority("  80  "), 80, "应容忍两侧空白");
        assert_eq!(parse_priority("-5"), -5);
    }

    /// 同名遮蔽：主目录版胜出，DTO source_dir 必须指向主目录（而非额外源）
    #[test]
    fn test_file_entry_shadowing_keeps_main_source_dir() {
        let tmp = tempdir().unwrap();
        let main = setup_skills(tmp.path());
        std::fs::write(
            main.join("review.md"),
            "---\nname: review\ndescription: 主目录版\n---\n主目录正文",
        )
        .unwrap();
        let extra = tmp.path().join("extra");
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(
            extra.join("review.md"),
            "---\nname: review\ndescription: 额外源版\n---\n额外源正文",
        )
        .unwrap();

        let entries = file_entries(tmp.path(), std::slice::from_ref(&extra));
        assert_eq!(entries.len(), 1, "同名应只保留一份");
        assert_eq!(entries[0].description, "主目录版");
        assert_eq!(entries[0].source_dir, main.to_string_lossy().into_owned());
    }

    /// 额外源（插件 / ~/.agents / 自定义目录）一并列出，各自 source_dir 独立；
    /// 子目录布局下 file_path 含 `<name>/SKILL.md` 而 source_dir 仍是扫描根
    #[test]
    fn test_file_entry_extra_dir_listed_with_own_source_dir() {
        let tmp = tempdir().unwrap();
        setup_skills(tmp.path());
        let extra = tmp.path().join("extra");
        let sub = extra.join("last30days");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join("SKILL.md"),
            "---\nname: last-30-days\ndescription: 近 30 天\n---\n正文",
        )
        .unwrap();

        let entries = file_entries(tmp.path(), std::slice::from_ref(&extra));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "last-30-days");
        assert_eq!(entries[0].source_dir, extra.to_string_lossy().into_owned());
        assert!(entries[0].file_path.ends_with("SKILL.md"), "子目录布局");
        assert!(
            entries[0].file_path.contains("last30days"),
            "file_path 应含技能子目录名: {}",
            entries[0].file_path
        );
    }

    /// 回归守护：单个源不存在 → **只少该源**，其余照常返回。
    ///
    /// 旧前端实现（SkillManager.loadSkillFiles）在此场景下整表清空：越界/不存在的
    /// 源抛异常且无 per-root 隔离，catch 直接 return []。Rust 侧靠 `unwrap_or_default`
    /// 天然隔离，本测试锁死该不变量。
    #[test]
    fn test_file_entry_missing_source_does_not_clear_others() {
        let tmp = tempdir().unwrap();
        let main = setup_skills(tmp.path());
        std::fs::write(main.join("keep.md"), "---\nname: keep\n---\n正文").unwrap();

        let entries = file_entries(tmp.path(), &[tmp.path().join("does-not-exist")]);
        assert_eq!(entries.len(), 1, "坏源不应清空整表");
        assert_eq!(entries[0].name, "keep");
        assert_eq!(entries[0].source_dir, main.to_string_lossy().into_owned());
    }

    /// 多源聚合排序按技能名（设置页展示序与 LLM 列表序一致）
    #[test]
    fn test_file_entries_sorted_by_name() {
        let tmp = tempdir().unwrap();
        let main = setup_skills(tmp.path());
        std::fs::write(main.join("b.md"), "---\nname: zebra\n---\nZ").unwrap();
        let extra = tmp.path().join("extra");
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(extra.join("a.md"), "---\nname: alpha\n---\nA").unwrap();

        let entries = file_entries(tmp.path(), std::slice::from_ref(&extra));
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "zebra"]);
    }
}
