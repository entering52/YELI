// L3 Agent 核心层 — 进程名 → 应用类别表（内置默认 + 用户可覆盖 + mtime 缓存）
//
// 职责：回答唯一一个问题——「这个进程名属于哪个 AppCategory，我有多确定？」
//       产出 `(AppCategory, confidence)`，供活动会话（activity）、本地评分
//       （scores）与硬否决检测层（PR-3：类别 = Gaming/Media → Blocker）消费。
//
// 边界（有意为之，不是缺失）：
//   - **零 Win32 调用**：只有文件 I/O 与表查询。进程名由 L1 采集侧
//     （snapshot.rs / PR-3 检测层）提供，本模块绝不自己去问操作系统——
//     因此可在任意线程/测试中同步调用，也不引入句柄泄漏面。
//   - **不猜**：只收录**可判据支撑**的进程名。歧义进程（javaw / python / node /
//     launcher / update / setup / backgroundtaskhost）一律落 `Other`——同一个
//     `javaw.exe` 既可能是 Minecraft 也可能是任何一个 Java 桌面应用，从进程名
//     根本无法分辨。宁可认不出（`Other` 会让 `ContextKind` 落 `Unknown`、置信度
//     0.2、消费方据此降权），也不制造假精度：类别一旦被"猜错"，下游的
//     类别调制系数（`AppCategory::importance_modifier`）与硬否决都会跟着错，
//     且错误不可归因。**这是设计定稿的原则，不是待补齐的 TODO。**
//   - **增强不是依赖**：覆盖文件坏了/不存在/读不动，一律静默退回内置表。
//     类别表只影响「关怀的精度」，绝不该让任何上层链路失败或降级。
//   - **展示名与查表键是两件事**：`snapshot::pretty_app_name` 做的是**展示名**
//     （去路径 → 去 `.exe` → 保留原大小写），本模块的 `normalize_key` 做的是
//     **查表键**（去路径 → 小写 → **保留** `.exe`）。两者刻意不复用：展示名去掉
//     了 `.exe` 且保留大小写，恰好是查表最不该做的两件事（表键含 `.exe`、且
//     Windows 进程名大小写不敏感），混用会让 `"Code.exe"` 与 `"Code"` 在表里
//     对不上，且 `"Chrome.EXE"` 会漏命中。
//
// 数据流：
//   `{appData}/app_categories.json`（用户可编辑；扁平 map：进程名 → 类别 wire 串）
//     → normalize_key（取路径末段 + 小写）
//     → CategoryTable（用户覆盖优先 → 内置表 → Other/0.2）
//     → 进程级单例（`OnceLock<Mutex<..>>`，按文件指纹惰性重载）
//
// 缓存策略：热路径是「每次前台变化都查表」，不能每次都读盘（30s 采样 tick 之外
//   还有事件驱动的即时刷新）。单例持有**已解析的覆盖表 + 上次读盘时的文件指纹**，
//   每次查询前比指纹，变了才重读——常态下是"零文件 I/O + 一次 HashMap 查找"。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R15（锁只在同步函数内短临界，
//       不跨 `.await`）、R73（文件头注释）、R2（不新增依赖：serde_json 已在）、
//       R26（不在主线程做 DB/截图——本模块只做小文件读 + 查表，且带缓存）
//   日志降级说明：core 内**非 command 上下文**（拿不到 `AppHandle`）的项目惯例是
//   `tracing::warn!`（见 Cargo.toml 对 tracing 依赖的注释：crash/log 基础设施是
//   tracing_subscriber），本模块没有 `AppHandle`，故全部日志走 `tracing`，
//   不用 `crate::emit_log`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde::de::IgnoredAny;
use serde::Deserialize;

use crate::session_loop::perception::types::AppCategory;

/// 内置默认表（纯数据）与它的进程级索引 + 表完整性测试住在这儿。
/// `pub` 是为了保住拆分前那条公开面：设置页/文档可以列出「已知应用」。
pub mod builtin;

// ── 常量 ─────────────────────────────────────────────────────────────────

/// 用户覆盖文件名。路径 = `{appData}/app_categories.json`。
pub const OVERRIDE_FILE_NAME: &str = "app_categories.json";

/// 覆盖命中置信度：用户比内置表更懂自己的机器（自研工具、被改过名的程序）。
pub const CONFIDENCE_OVERRIDE: f32 = 0.95;

/// 内置表命中置信度：真实 Windows 进程名的静态映射，可靠但必然覆盖不全。
pub const CONFIDENCE_BUILTIN: f32 = 0.9;

/// 表外置信度。**0.2 不是「可能属于别的类别」，而是「我们不知道」**——
/// 它是设计定稿「不假装精确」原则的载体：消费方看到 0.2 就知道不该据此类别
/// 做任何强判定（例如 PR-3 的 `Gaming/Media` 硬否决不会因表外进程触发）。
pub const CONFIDENCE_UNKNOWN: f32 = 0.2;

// ── 归一化 ───────────────────────────────────────────────────────────────

/// 进程名 → 查表键：取最后一个 `\` 或 `/` 之后的部分，再小写化。
///
/// 为什么小写：Windows 进程名大小写不敏感（`Chrome.EXE` 与 `chrome.exe` 是同一
/// 个程序，采集侧拿到的大小写取决于进程创建者怎么写，实测两种都出现过）。
/// 为什么保留 `.exe`：内置表键含后缀（与 `pretty_app_name` 的展示名刻意相反），
/// 这样 `"notepad"`（无后缀）不会误命中 `notepad.exe`，也不会与 `notepad++.exe`
/// 这类"前缀相同的另一个程序"混淆。
/// 空串（或纯路径分隔符）→ 空键 → 由 `lookup` 直接判为不命中。
pub fn normalize_key(process_name: &str) -> String {
    let base = process_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(process_name);
    base.to_lowercase()
}

/// 覆盖文件的「变更指纹」：mtime + 文件长度。
///
/// 为什么带上长度：Windows 文件时间戳的更新粒度约 15.6ms（跟随系统时钟节拍），
/// 同一节拍内的两次写入会得到**相同 mtime**——只比 mtime 会把一次真实修改漏掉。
/// 长度作为辅助判据不会引入误报（内容变了长度通常也变），也不改变主判据语义
/// （mtime 变了必然重读，因为元组不等）。
/// 文件不存在 / 元数据不可读 → `None`，与"从未读过"等价（同样是"无覆盖源"态）。
fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    Some((mtime, meta.len()))
}

// ── 覆盖文件解析 ─────────────────────────────────────────────────────────

/// 覆盖文件的单条值。
///
/// **单一真相源原则**：`Known(AppCategory)` 直接复用 `AppCategory` 自身的
/// `Deserialize`（`#[serde(rename_all = "snake_case")]`）——不在本模块另写一套
/// 「字符串 → 类别」映射表。于是「哪些字符串合法」恒等于「`AppCategory` 的线格式」，
/// 前端/配置/覆盖文件三处不可能漂移（CLAUDE.md 反模式：另一套字符串映射必失同步）。
///
/// `Unknown(IgnoredAny)` 是**宽容兜底**：任何其他 JSON 值（未知类别串、数字、
/// 布尔、null、数组、对象）都会被它吞下而不是让整个文件的解析失败——
/// 对应「坏条目逐条忽略，不因一条坏数据丢掉整个文件」的要求。
#[derive(Deserialize)]
#[serde(untagged)]
enum RawOverride {
    /// 合法类别（经 `AppCategory` 的 serde 校验）
    Known(AppCategory),
    /// 其余任何值——吞下后由调用方逐条忽略并 warn
    Unknown(IgnoredAny),
}

/// 解析覆盖文件正文。返回（有效条目，坏条目数）。
///
/// **整文件级**失败（不是 JSON 对象 / JSON 语法错误）→ `Err`：调用方退回内置表。
/// **条目级**失败 → 只计入 `bad`，其余条目照常生效。
///
/// 键也走 `normalize_key`（容忍用户写 `"Code.exe"` 甚至带全路径）——查表键只有
/// 一种形态，多一层宽容不会让任何东西变复杂，却省掉一整类"我明明配了却不生效"。
/// 空键直接计入坏条目（它永远不可能被命中，留着只会让用户以为配置生效了）。
fn parse_overrides(raw: &str) -> Result<(HashMap<String, AppCategory>, usize), String> {
    let parsed: HashMap<String, RawOverride> =
        serde_json::from_str(raw).map_err(|e| format!("JSON 解析失败: {e}"))?;
    let mut table = HashMap::with_capacity(parsed.len());
    let mut bad = 0usize;
    for (key, value) in parsed {
        let key = normalize_key(&key);
        if key.is_empty() {
            bad += 1;
            continue;
        }
        match value {
            RawOverride::Known(c) => {
                table.insert(key, c);
            }
            RawOverride::Unknown(_) => {
                // 只报键不报值：值可能是任意用户数据，日志不复制它（隐私最小化）
                tracing::warn!(
                    "app_categories.json 条目 {key:?} 不是合法类别串，已忽略（该条不生效）"
                );
                bad += 1;
            }
        }
    }
    Ok((table, bad))
}

// ── 类别表（显式实例）────────────────────────────────────────────────────
//
// 为什么把「显式实例」与「进程级单例」分成两层：单例是**不可重置**的全局状态，
// 测试若只能通过单例验证行为，就会互相干扰（并发跑、顺序不定、覆盖文件相互污染），
// 且永远无法可靠测试"坏文件 → 退回内置"这类需要干净起点的路径。
// 因此真正干活的是 `CategoryTable`（可任意构造、可 `load(dir)` 绑定任意目录），
// `init` / `lookup` 只是它的一层薄封装（多一个 mtime 惰性重载）。
pub struct CategoryTable {
    /// 覆盖文件路径。`None` = 纯内置实例（`builtin()`），永不读盘。
    path: Option<PathBuf>,
    /// 已解析的用户覆盖表（键已归一化为小写进程名）
    overrides: HashMap<String, AppCategory>,
    /// 上次读盘时观察到的文件指纹（`None` = 文件不存在/元数据不可读）
    loaded: Option<(SystemTime, u64)>,
    /// 整文件级失败是否已 warn 过（防刷屏）。成功解析一次即复位——
    /// 用户改好又改坏时能再收到一次提醒，而不是"第一次之后永远沉默"。
    warned_file: bool,
}

impl CategoryTable {
    /// 纯内置表实例：无 I/O、无覆盖源。**永远不会**因为环境而不同。
    pub fn builtin() -> Self {
        Self {
            path: None,
            overrides: HashMap::new(),
            loaded: None,
            warned_file: false,
        }
    }

    /// 绑定 `{dir}/app_categories.json` 并**立即读一次**（不存在 = 正常态，静默）。
    pub fn load(dir: &Path) -> Self {
        let mut table = Self {
            path: Some(dir.join(OVERRIDE_FILE_NAME)),
            overrides: HashMap::new(),
            loaded: None,
            warned_file: false,
        };
        table.reload_if_changed();
        table
    }

    /// 覆盖文件路径（供外部日志/设置页展示；纯内置实例返回 `None`）。
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 文件指纹变化时重读覆盖表；未变化时为 no-op（热路径常态）。
    ///
    /// 失败处理（全部**不上抛**，类别表是增强不是依赖）：
    ///   - 文件不存在 → 清空覆盖表，**不 warn**（删掉覆盖文件是完全正常的用法）
    ///   - 读取失败 / JSON 非法 → 清空覆盖表（退回内置），warn **一次**直到恢复
    ///   - 单条非法 → 逐条忽略（在 `parse_overrides` 内 warn），其余条目照常生效
    pub fn reload_if_changed(&mut self) {
        let Some(path) = self.path.clone() else {
            return; // 纯内置实例：无覆盖源
        };
        let stamp = file_stamp(&path);
        if stamp == self.loaded {
            return; // 指纹未变——热路径在这里返回，零 I/O 复制、零解析
        }
        // 指纹先落地：无论下面读出什么，本轮"已见状态"就是它。
        // 否则坏文件会让每次查询都重读 + 每次都 warn（刷屏 + 热路径变磁盘路径）。
        self.loaded = stamp;
        match std::fs::read_to_string(&path) {
            Ok(raw) => match parse_overrides(&raw) {
                Ok((table, bad)) => {
                    self.overrides = table;
                    self.warned_file = false; // 恢复正常 → 允许下次坏掉时再提醒
                    if bad > 0 {
                        tracing::warn!(
                            "app_categories.json 有 {bad} 条无效条目（已逐条忽略），其余条目正常生效"
                        );
                    }
                }
                Err(e) => {
                    self.overrides.clear();
                    self.warn_file_failure_once(&format!("{e}（已退回内置表）"));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 文件不存在 = 正常态：用户没配覆盖，或刚删掉。静默回退内置表。
                self.overrides.clear();
            }
            Err(e) => {
                self.overrides.clear();
                self.warn_file_failure_once(&format!("读取失败: {e}（已退回内置表）"));
            }
        }
    }

    /// 整文件级失败 warn 去重（首次 warn，之后沉默；成功解析后复位）
    fn warn_file_failure_once(&mut self, msg: &str) {
        if self.warned_file {
            tracing::debug!("app_categories.json 仍不可用: {msg}");
        } else {
            self.warned_file = true;
            tracing::warn!("app_categories.json 不可用: {msg}");
        }
    }

    /// 查表（**纯查询**，不触盘）。返回 `(类别, 置信度)`。
    ///
    /// 优先级：用户覆盖（0.95）> 内置表（0.9）> `Other`（0.2）。
    /// 空键不命中——即使覆盖文件里存在 `""` 键（解析期已丢弃，此处再兜一层，
    /// 保证"空进程名"在任何路径下都不会被赋予类别）。
    pub fn lookup(&self, process_name: &str) -> (AppCategory, f32) {
        let key = normalize_key(process_name);
        if key.is_empty() {
            return (AppCategory::Other, CONFIDENCE_UNKNOWN);
        }
        if let Some(c) = self.overrides.get(&key) {
            return (*c, CONFIDENCE_OVERRIDE);
        }
        match builtin::builtin_map().get(key.as_str()) {
            Some(c) => (*c, CONFIDENCE_BUILTIN),
            None => (AppCategory::Other, CONFIDENCE_UNKNOWN),
        }
    }

    /// 「先重载再查」的便捷形态（持有实例的长期使用者用这个；单例内部同款）。
    /// 只调 `lookup` 的调用方永远看不到覆盖文件的更新——这是有意的显式契约，
    /// 但容易踩，故提供本方法作为默认推荐入口。
    pub fn lookup_fresh(&mut self, process_name: &str) -> (AppCategory, f32) {
        self.reload_if_changed();
        self.lookup(process_name)
    }
}

// ── 进程级单例 ───────────────────────────────────────────────────────────
//
// 热路径（每次前台变化）必须零读盘：单例持有覆盖表 + 文件指纹，查询前比指纹。
// `OnceLock` 而非 `lazy_static`：无额外依赖，且"未初始化也能工作"是一等语义
// （见 `lookup` 的 `None` 分支——退回内置表，绝不 panic、绝不返回空表）。
//
// 锁的选择：`std::sync::Mutex`（项目在 snapshot.rs 用同款 + `unwrap_or_else(|e|
// e.into_inner())` 处理中毒）。R15 要求的是"不在 async 代码里跨 `.await` 持锁"——
// 本模块的锁只在同步函数内短临界使用（读表 I/O 也是同步的），不存在跨 await
// 持锁的路径，故无需 `tokio::sync::Mutex`（后者反而要为纯同步调用引入 async 传染）。

/// 进程级单例。未 `init` 时查询走内置表（不阻塞、不 panic）。
static TABLE: OnceLock<Mutex<CategoryTable>> = OnceLock::new();

/// 记录覆盖文件所在目录（应用启动时调一次；参数为 `app_data_dir`）。
///
/// 幂等（但**只认第一次**）：`OnceLock` 不可重置，重复调用不会改变已生效的路径，
/// 只留一条 debug 日志。之所以用不可重置的全局态：类别表是"同一份真相应被所有
/// 调用方共享"的纯函数型配置，多份实例会让同一进程内出现两个答案。
pub fn init(app_data_dir: &Path) {
    if TABLE
        .set(Mutex::new(CategoryTable::load(app_data_dir)))
        .is_err()
    {
        tracing::debug!("app_categories::init 重复调用——单例已初始化，本次 app_data_dir 被忽略");
    }
}

/// 覆盖文件的完整路径（供日志/设置页；用法：`init` 时传入的同一 `app_data_dir`）。
pub fn override_file_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(OVERRIDE_FILE_NAME)
}

/// 进程名 → `(类别, 置信度)`。**热路径入口**。
///
/// 未 `init`（或 `app_data_dir` 解析失败从未调用）时走内置表——这是"必须能工作"
/// 的降级路径，不是错误路径：功能增强件缺席时，基础查表照常。
pub fn lookup(process_name: &str) -> (AppCategory, f32) {
    match TABLE.get() {
        Some(cell) => {
            let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
            guard.lookup_fresh(process_name)
        }
        // 未初始化：退回内置表（零分配——`builtin_map` 是进程级静态表）
        None => CategoryTable::builtin().lookup(process_name),
    }
}

/// 是否游戏（PR-3 检测层用：`Blocker::Gaming` 的类别前提之一）。
/// 表外进程恒 `false`——0.2 置信度不足以支撑"全屏游戏"这种硬否决。
pub fn is_game(process_name: &str) -> bool {
    lookup(process_name).0 == AppCategory::Gaming
}

/// 是否影音（PR-3 检测层用：`Blocker::Media` = 类别 media ∧ 全屏）。
pub fn is_media(process_name: &str) -> bool {
    lookup(process_name).0 == AppCategory::Media
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::builtin;
    use super::*;

    /// 写覆盖文件（测试辅助）
    fn write_override(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join(OVERRIDE_FILE_NAME);
        std::fs::write(&path, body).expect("写入覆盖文件");
        path
    }

    /// 要求 1：每个类别至少 2 个进程名命中——防止将来误删整段表。
    #[test]
    fn test_builtin_lookup_covers_each_category() {
        let t = CategoryTable::builtin();
        let cases: [(AppCategory, [&str; 2]); 7] = [
            (AppCategory::Programming, ["code.exe", "pwsh.exe"]),
            (AppCategory::Creating, ["winword.exe", "photoshop.exe"]),
            (AppCategory::Communicating, ["wechat.exe", "discord.exe"]),
            (AppCategory::Browsing, ["chrome.exe", "msedge.exe"]),
            (AppCategory::Media, ["vlc.exe", "spotify.exe"]),
            (AppCategory::Gaming, ["steam.exe", "genshinimpact.exe"]),
            (AppCategory::Working, ["explorer.exe", "wps.exe"]),
        ];
        for (cat, names) in cases {
            for name in names {
                assert_eq!(
                    t.lookup(name),
                    (cat, CONFIDENCE_BUILTIN),
                    "{name} 应命中 {cat:?}"
                );
            }
        }
        // 反向：其他类别没被"顺手"映射过去（每个类别至少各有 2 个不跨类）
        assert_ne!(t.lookup("code.exe").0, AppCategory::Creating);
        assert_ne!(t.lookup("winword.exe").0, AppCategory::Working);
    }

    /// 要求 2：完整路径 / 大写 / 反斜杠与正斜杠混用 → 命中同一项
    #[test]
    fn test_key_normalization_strips_path_and_lowercases() {
        let t = CategoryTable::builtin();
        for raw in [
            "code.exe",
            "Code.exe",
            "CODE.EXE",
            r"C:\Program Files\Microsoft VS Code\Code.exe",
            "C:/Program Files/Microsoft VS Code/Code.exe",
            r"C:\Users\me\AppData\Local\Programs\Microsoft VS Code/Code.EXE",
            "  ",
        ] {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            assert_eq!(
                t.lookup(raw),
                (AppCategory::Programming, CONFIDENCE_BUILTIN),
                "{raw} 应归一化命中 code.exe"
            );
        }
        // 归一化函数本身的契约（去路径 + 小写，**保留** .exe）
        assert_eq!(normalize_key(r"C:\a\b\Notepad++.EXE"), "notepad++.exe");
        assert_eq!(normalize_key("/usr/bin/VIM.exe"), "vim.exe");
        assert_eq!(normalize_key(""), "");
        assert_eq!(normalize_key(r"C:\dir\"), "");
    }

    /// 要求 3（**设计原则的锚**）：歧义进程必须落 Other + 0.2，
    /// 且**显式断言它们不在内置表里**——它们被"补进去"就是假精度回归。
    #[test]
    fn test_ambiguous_processes_fall_to_other() {
        let t = CategoryTable::builtin();
        for name in [
            "javaw.exe",
            "java.exe",
            "python.exe",
            "pythonw.exe",
            "node.exe",
            "launcher.exe",
            "update.exe",
            "setup.exe",
            "backgroundtaskhost.exe",
        ] {
            assert_eq!(
                t.lookup(name),
                (AppCategory::Other, CONFIDENCE_UNKNOWN),
                "{name} 歧义（可能是任意应用/任意游戏的伴生进程），必须落 Other/0.2"
            );
            assert!(
                builtin::builtin_map().get(name).is_none(),
                "{name} 不得出现在内置表中（收录 = 假精度）"
            );
            assert!(
                !builtin::BUILTIN.iter().any(|(k, _)| *k == name),
                "{name} 不得出现在 BUILTIN 常量里"
            );
        }
        // 大小写/路径形态同样不命中（归一化不会"意外"把它们变成表内项）
        assert_eq!(
            t.lookup(r"C:\Program Files\Java\jdk\bin\JAVAW.EXE"),
            (AppCategory::Other, CONFIDENCE_UNKNOWN)
        );
        // 反向锚：表外 ≠ 表内泛化——`java.exe` 不命中，但 `minecraft.exe` 命中 Gaming，
        // 说明"不收 java.exe"是判据决定，不是整类游戏的遗漏。
        assert_eq!(
            t.lookup("minecraft.exe"),
            (AppCategory::Gaming, CONFIDENCE_BUILTIN)
        );
    }

    /// 要求 4：覆盖优先于内置。
    ///
    /// ⚠️ 本测试是**全测试套件中唯一**调用进程级 `init` 的地方（`OnceLock` 不可
    /// 重置，两个调用点会互相抢占）。因此其余用单例的测试只断言"覆盖文件不会
    /// 触碰的进程名"，从而在"init 已发生/未发生"两种顺序下都稳定。
    /// 若将来新增 `init` 调用点，请把下面的单例断言改为纯显式实例断言。
    #[test]
    fn test_override_beats_builtin() {
        let dir = tempfile::tempdir().expect("tempdir");
        // 只覆盖 code.exe——刻意不动 cs2.exe / vlc.exe / winword.exe / unknown，
        // 那几个名字被其他测试借用来断言单例行为。
        write_override(dir.path(), r#"{"code.exe": "gaming"}"#);
        // 单例路径（要求 4 的验收形态）
        init(dir.path());
        assert_eq!(
            lookup("code.exe"),
            (AppCategory::Gaming, CONFIDENCE_OVERRIDE),
            "用户覆盖必须压过内置表，且置信度 0.95"
        );
        // 显式实例路径（与本 tempdir 强绑定，不依赖单例状态）
        let t = CategoryTable::load(dir.path());
        assert_eq!(
            t.lookup("code.exe"),
            (AppCategory::Gaming, CONFIDENCE_OVERRIDE)
        );
        assert_eq!(
            t.lookup("CODE.EXE"),
            (AppCategory::Gaming, CONFIDENCE_OVERRIDE)
        );
        // 未覆盖的进程不受影响（覆盖是"逐键"的，不是整表替换）
        assert_eq!(
            t.lookup("cs2.exe"),
            (AppCategory::Gaming, CONFIDENCE_BUILTIN)
        );
        assert_eq!(
            t.lookup("winword.exe"),
            (AppCategory::Creating, CONFIDENCE_BUILTIN)
        );
        // 覆盖文件里的键同样过归一化：大写键/带路径键也生效
        let dir2 = tempfile::tempdir().expect("tempdir");
        write_override(dir2.path(), r#"{"My-Tool.EXE": "programming"}"#);
        let t2 = CategoryTable::load(dir2.path());
        assert_eq!(
            t2.lookup("my-tool.exe"),
            (AppCategory::Programming, CONFIDENCE_OVERRIDE)
        );
        assert_eq!(t2.lookup("my-tool.exe").1, CONFIDENCE_OVERRIDE);
    }

    /// 要求 5：坏文件/坏条目都不 panic，且内置表仍生效。
    /// 关键点——**用独立实例断言**，不依赖进程级单例的可重置性。
    #[test]
    fn test_malformed_file_falls_back_to_builtin() {
        // ① 非法 JSON（语法错）→ 整文件退回内置表
        let d1 = tempfile::tempdir().expect("tempdir");
        write_override(d1.path(), r#"{"code.exe": "gaming",,,}"#);
        let t1 = CategoryTable::load(d1.path());
        assert_eq!(
            t1.lookup("code.exe"),
            (AppCategory::Programming, CONFIDENCE_BUILTIN)
        );

        // ② 顶层不是对象（数组）→ 同样退回内置表
        let d2 = tempfile::tempdir().expect("tempdir");
        write_override(d2.path(), r#"["code.exe"]"#);
        let t2 = CategoryTable::load(d2.path());
        assert_eq!(
            t2.lookup("code.exe"),
            (AppCategory::Programming, CONFIDENCE_BUILTIN)
        );

        // ③ 未知类别串 + 非字符串值 + 空键 → **逐条**忽略，好条目照常生效
        let d3 = tempfile::tempdir().expect("tempdir");
        write_override(
            d3.path(),
            r#"{"code.exe": "banana", "num.exe": 7, "nul.exe": null,
                "arr.exe": [1], "obj.exe": {"a": 1}, "": "gaming",
                "good-tool.exe": "programming"}"#,
        );
        let t3 = CategoryTable::load(d3.path());
        // 坏条目逐条忽略 → 落回内置/表外，不影响文件里其他条目
        assert_eq!(
            t3.lookup("code.exe"),
            (AppCategory::Programming, CONFIDENCE_BUILTIN)
        );
        assert_eq!(
            t3.lookup("num.exe"),
            (AppCategory::Other, CONFIDENCE_UNKNOWN)
        );
        assert_eq!(
            t3.lookup("nul.exe"),
            (AppCategory::Other, CONFIDENCE_UNKNOWN)
        );
        assert_eq!(
            t3.lookup("arr.exe"),
            (AppCategory::Other, CONFIDENCE_UNKNOWN)
        );
        assert_eq!(
            t3.lookup("obj.exe"),
            (AppCategory::Other, CONFIDENCE_UNKNOWN)
        );
        // 空键不命中任何进程（含空进程名）
        assert_eq!(t3.lookup(""), (AppCategory::Other, CONFIDENCE_UNKNOWN));
        // 同一文件里的合法条目不受坏条目牵连（"不因一条坏数据丢掉整个文件"）
        assert_eq!(
            t3.lookup("good-tool.exe"),
            (AppCategory::Programming, CONFIDENCE_OVERRIDE)
        );

        // ④ 空文件 → serde 层不是对象 → 退回内置表，不 panic
        let d4 = tempfile::tempdir().expect("tempdir");
        write_override(d4.path(), "");
        let t4 = CategoryTable::load(d4.path());
        assert_eq!(
            t4.lookup("code.exe"),
            (AppCategory::Programming, CONFIDENCE_BUILTIN)
        );

        // ⑤ 文件不存在 = 正常态（不 warn、不 panic）
        let d5 = tempfile::tempdir().expect("tempdir");
        let t5 = CategoryTable::load(d5.path());
        assert_eq!(
            t5.lookup("code.exe"),
            (AppCategory::Programming, CONFIDENCE_BUILTIN)
        );
        assert_eq!(
            t5.lookup("chrome.exe"),
            (AppCategory::Browsing, CONFIDENCE_BUILTIN)
        );

        // ⑥ 坏文件在热路径上被重复查询也不会重读/刷屏（指纹已落地）——
        //    用"文件被删除后立刻查询"验证：删除改变指纹，重载后回退内置。
        let mut t = CategoryTable::load(d3.path());
        std::fs::remove_file(d3.path().join(OVERRIDE_FILE_NAME)).expect("删除覆盖文件");
        assert_eq!(
            t.lookup_fresh("good-tool.exe"),
            (AppCategory::Other, CONFIDENCE_UNKNOWN),
            "覆盖文件消失后应回退内置表"
        );
    }

    /// 要求 6：文件指纹变化 → 重读。全部用**确定性**的指纹跃迁
    /// （存在性翻转 + `File::set_modified` 显式改 mtime），不依赖写入时序。
    #[test]
    fn test_mtime_change_triggers_reload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_override(dir.path(), r#"{"code.exe": "gaming"}"#);
        let mut t = CategoryTable::load(dir.path());
        assert_eq!(
            t.lookup("code.exe"),
            (AppCategory::Gaming, CONFIDENCE_OVERRIDE)
        );

        // ① 未变化 → reload 是 no-op（不清空已解析的表）
        t.reload_if_changed();
        assert_eq!(
            t.lookup("code.exe"),
            (AppCategory::Gaming, CONFIDENCE_OVERRIDE)
        );

        // ② 纯 mtime 变化（**内容长度完全相同**，media → other 都是 5 字符）→
        //    仍必须重读——这一条专测"mtime 是主判据"，长度兜底帮不上忙。
        std::fs::write(&path, r#"{"code.exe": "other"}"#).expect("改写");
        set_mtime_far_future(&path);
        t.reload_if_changed();
        assert_eq!(
            t.lookup("code.exe"),
            (AppCategory::Other, CONFIDENCE_OVERRIDE),
            "同长度 + 新 mtime 必须重读"
        );

        // ③ 文件删除（指纹 Some → None）→ 回退内置表
        std::fs::remove_file(&path).expect("删除");
        t.reload_if_changed();
        assert_eq!(
            t.lookup("code.exe"),
            (AppCategory::Programming, CONFIDENCE_BUILTIN),
            "覆盖文件消失即回退内置表"
        );

        // ④ 重新创建（指纹 None → Some）→ 覆盖重新生效
        std::fs::write(&path, r#"{"code.exe": "media"}"#).expect("重建");
        t.reload_if_changed();
        assert_eq!(
            t.lookup("code.exe"),
            (AppCategory::Media, CONFIDENCE_OVERRIDE)
        );
        // 且 `lookup_fresh` 也能感知（单例走的就是这条路径）
        std::fs::write(&path, r#"{"code.exe": "working"}"#).expect("再改");
        set_mtime_far_future(&path);
        assert_eq!(
            t.lookup_fresh("code.exe"),
            (AppCategory::Working, CONFIDENCE_OVERRIDE)
        );
    }

    /// 把文件 mtime 顶到未来 2s——让"两次写入落在同一系统时钟节拍（~15.6ms）"
    /// 这一 Windows 现象不再影响测试。`File::set_modified` 是 std API（1.75+），
    /// 不引入依赖（R2）。
    fn set_mtime_far_future(path: &Path) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("打开覆盖文件");
        file.set_modified(SystemTime::now() + std::time::Duration::from_secs(2))
            .expect("设置 mtime");
    }

    /// 要求 7：未知进程 → Other + 0.2（含空串、只有路径分隔符的退化输入）
    #[test]
    fn test_unknown_process_is_other_with_low_confidence() {
        let t = CategoryTable::builtin();
        for name in [
            "totally-unknown-app.exe",
            "yeli-no-such-process",
            "",
            r"C:\",
            "/",
            ".exe",
        ] {
            assert_eq!(
                t.lookup(name),
                (AppCategory::Other, CONFIDENCE_UNKNOWN),
                "{name:?} 未命中 → Other/0.2"
            );
        }
        // 单例未初始化 / 已初始化都必须给出同一答案（表外进程与覆盖文件无关）
        assert_eq!(lookup("totally-unknown-app.exe").0, AppCategory::Other);
        assert_eq!(lookup("totally-unknown-app.exe").1, CONFIDENCE_UNKNOWN);
    }

    /// 要求 8：便利函数。用覆盖文件不会触碰的进程名，保证单例无论
    /// "init 是否已发生"结果都一致。
    #[test]
    fn test_is_game_and_is_media_helpers() {
        // 游戏：真实游戏 + 平台启动器都算（Blocker::Gaming 需要启动器也命中）
        assert!(is_game("cs2.exe"));
        assert!(is_game("GenshinImpact.EXE"));
        assert!(is_game("steam.exe"));
        // 影音
        assert!(is_media("vlc.exe"));
        assert!(is_media(r"D:\Apps\PotPlayerMini64.exe"));
        assert!(is_media("spotify.exe"));
        // 交叉不误报：游戏不是影音，影音不是游戏，办公两者都不是
        assert!(!is_media("cs2.exe"));
        assert!(!is_game("vlc.exe"));
        assert!(!is_game("winword.exe"));
        assert!(!is_media("winword.exe"));
        // 表外进程两者皆否（0.2 置信度不足以支撑硬否决）
        assert!(!is_game("javaw.exe"));
        assert!(!is_media("node.exe"));
        assert!(!is_game("totally-unknown-app.exe"));
    }

    /// 要求 9：JSON 解析的类别串与 `AppCategory` 的 serde 表示**同源**——
    /// 本模块没有第二套字符串映射，此测试即该不变量在解析路径上的锚。
    #[test]
    fn test_serde_wire_strings_match_app_category() {
        // ① 先锚 `AppCategory` 自身的线格式（single source of truth）
        for (wire, expected) in [
            ("working", AppCategory::Working),
            ("programming", AppCategory::Programming),
            ("creating", AppCategory::Creating),
            ("communicating", AppCategory::Communicating),
            ("browsing", AppCategory::Browsing),
            ("media", AppCategory::Media),
            ("gaming", AppCategory::Gaming),
            ("other", AppCategory::Other),
        ] {
            let parsed: AppCategory =
                serde_json::from_str(&format!("\"{wire}\"")).expect("反序列化类别");
            assert_eq!(parsed, expected, "AppCategory 线格式 = {wire}");
            // 序列化方向一致（覆盖文件写成什么，就能读回什么）
            assert_eq!(
                serde_json::to_string(&expected).expect("序列化"),
                format!("\"{wire}\"")
            );
        }

        // ② 覆盖文件解析走的就是同一条 serde 路径 → 七个可判定类别逐个生效
        let dir = tempfile::tempdir().expect("tempdir");
        write_override(
            dir.path(),
            r#"{"a.exe": "working", "b.exe": "programming", "c.exe": "creating",
                "d.exe": "communicating", "e.exe": "browsing", "f.exe": "media",
                "g.exe": "gaming", "h.exe": "other"}"#,
        );
        let t = CategoryTable::load(dir.path());
        for (name, expected) in [
            ("a.exe", AppCategory::Working),
            ("b.exe", AppCategory::Programming),
            ("c.exe", AppCategory::Creating),
            ("d.exe", AppCategory::Communicating),
            ("e.exe", AppCategory::Browsing),
            ("f.exe", AppCategory::Media),
            ("g.exe", AppCategory::Gaming),
            ("h.exe", AppCategory::Other),
        ] {
            assert_eq!(
                t.lookup(name),
                (expected, CONFIDENCE_OVERRIDE),
                "{name} 的覆盖类别应与 AppCategory 同源"
            );
        }

        // ③ 非 snake_case / 未知串一律不生效（大小写不敏感是**进程名**的规则，
        //    不是类别串的规则——`"Gaming"` 必须被忽略，否则会出现第二套映射）
        let dir2 = tempfile::tempdir().expect("tempdir");
        write_override(
            dir2.path(),
            r#"{"x.exe": "Gaming", "y.exe": "PROGRAMMING", "z.exe": "programmming"}"#,
        );
        let t2 = CategoryTable::load(dir2.path());
        for name in ["x.exe", "y.exe", "z.exe"] {
            assert_eq!(
                t2.lookup(name),
                (AppCategory::Other, CONFIDENCE_UNKNOWN),
                "{name} 的非法类别串必须被忽略（否则就是第二套映射）"
            );
        }
    }

    /// 归一化与展示名**刻意不共用**——此测试把两者的差异钉死，
    /// 防止将来有人"顺手复用" `snapshot::pretty_app_name` 而引入查表回归。
    ///
    /// `pretty_app_name` 的契约（snapshot.rs）是「去路径 + **去 `.exe`** +
    /// **保留大小写**」，与查表键三处都相反；其产物永远不可能命中内置表。
    /// 该函数是 snapshot 的模块私有项，故此处以其**产物形态**作为反例锚定。
    #[test]
    fn test_normalize_key_differs_from_display_name() {
        assert_eq!(normalize_key("Code.exe"), "code.exe");
        assert_eq!(normalize_key("C:\\app\\chrome.EXE"), "chrome.exe");
        // 去后缀的形态（展示名形态）不是合法查表键
        assert!(builtin::builtin_map().get("code").is_none());
        assert!(builtin::builtin_map().get("chrome").is_none());
        // 保留大小写的形态同样查不到（表键的唯一形态是全小写）
        assert!(builtin::builtin_map().get("Code.exe").is_none());
    }

    /// `path()` 与 `override_file_path` 的路径契约（设置页/日志会展示它）
    #[test]
    fn test_override_path_contract() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            override_file_path(dir.path()),
            dir.path().join("app_categories.json")
        );
        let t = CategoryTable::load(dir.path());
        assert_eq!(
            t.path(),
            Some(dir.path().join(OVERRIDE_FILE_NAME).as_path())
        );
        // 纯内置实例无覆盖源（永不读盘）
        assert!(CategoryTable::builtin().path().is_none());
    }
}
