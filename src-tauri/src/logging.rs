//! L2 基础服务层 — 日志系统
//! 职责: 初始化 tracing 日志; 文件日志滚动
//! 规则: R2.5, R2.4.4（日志脱敏）, R8.6.4

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tracing_appender::rolling;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

static LOG_GUARD: OnceLock<tracing_appender::non_blocking::WorkerGuard> = OnceLock::new();
/// 本次运行实际使用的日志目录（init_logging 登记，供启动失败提示等读取）。
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 行缓冲 + 脱敏写入器：tracing 逐行写出，先在缓冲里按行切分，每行经
/// `crate::redact_log_message` 脱敏后再写底层 writer。防止日志文件/终端
/// 落盘 token/secret 明文（A2 / R2.4.4）。
///
/// 注意只脱敏、**不做长度截断**：本写入器处理的是 tracing 格式化后的整行
/// （JSON 层一行含时间戳/字段包装），复用 `sanitize_log_message` 的 200 字符
/// 展示截断会把长 JSON 行截成不可解析的半行——2026-08-22 委托通知计时分析
/// 盲区的根因（task-status/notification 等带 UUID 的关键行恰好超限被毁）。
struct SanitizingWriter<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> SanitizingWriter<W> {
    fn drain_pending(&mut self) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&self.pending);
        self.inner
            .write_all(crate::redact_log_message(&line).as_bytes())?;
        self.pending.clear();
        Ok(())
    }
}

impl<W: Write> Write for SanitizingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            let mut s = String::from_utf8_lossy(&line).into_owned();
            if s.ends_with('\n') {
                s.pop();
            }
            if s.ends_with('\r') {
                s.pop();
            }
            let sanitized = crate::redact_log_message(&s);
            self.inner.write_all(sanitized.as_bytes())?;
            self.inner.write_all(b"\n")?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.drain_pending()?;
        self.inner.flush()
    }
}

/// 默认日志过滤：INFO 全局地板 + `yeli_core` 开 DEBUG。
/// 理由（2026-09-22）：全仓 `tracing::debug!`/`trace!` 仅 9 处、`emit_log(..,"debug",..)`
/// 仅 1 处（runtime/session.rs:814），默认开 debug 增量极小；用 `yeli_core=debug` 而非裸
/// `debug`，是为了不让 reqwest / candle / tungstenite 等第三方依赖的 debug 淹没日志文件。
/// 保留 `RUST_LOG` 覆盖能力（下方 `EnvFilter::try_from_default_env` 优先于本常量）。
///
/// ⚠️ **`target:` 会改写匹配用的名字，这条极易踩**：EnvFilter 的指令按 **target 前缀**
/// 匹配，而 `tracing::debug!(target: "Perception", ..)` 的 target 就是字面量
/// `Perception`——它**不带** `yeli_core` 前缀，于是只落到全局 `info` 地板上，
/// 整条 debug **一行都不落盘**（2026-09-25 真机跑出来才看见：日切保留期清理确实执行了，
/// 日志里却查无此迹）。所以凡新增"自定义 target + debug/trace"，必须同时把 target
/// 加进本常量；漏了会由 `tests::every_custom_debug_target_is_visible_in_default_filter` 拦下。
const DEFAULT_LOG_FILTER: &str =
    "info,yeli_core=debug,Perception=debug,DbGrowth=debug,mcp_stderr=debug";

/// 2026-11-02 之前的日志目录：系统临时目录下的 yeli_logs。临时目录会被磁盘
/// 清理器静默清空，且用户按提示去找"应用日志"时根本想不到在这里。
fn legacy_temp_log_dir() -> PathBuf {
    std::env::temp_dir().join("yeli_logs")
}

/// 由 Roaming 基目录拼出固定日志目录（`<base>\<identifier>\logs`，与 Tauri
/// `app_log_dir` 的布局一致）。base 为 None/空串时退回旧临时目录——仍然
/// "绝不写相对 CWD"（原 init_logging 的底线保留）。
fn log_dir_under(base: Option<&std::ffi::OsStr>) -> PathBuf {
    match base {
        Some(b) if !b.is_empty() => Path::new(b).join(crate::APP_DATA_DIR_NAME).join("logs"),
        _ => legacy_temp_log_dir(),
    }
}

/// 固定日志目录：`%APPDATA%\<identifier>\logs`。run() 在 Builder 装配前调用
/// （那时还没有 AppHandle 可走 `app.path().app_log_dir()`），identifier 用
/// drift_guard 钉住与 tauri.conf.json 一致的 `crate::APP_DATA_DIR_NAME`，不会
/// 静默漂移。
pub fn resolve_log_dir() -> PathBuf {
    log_dir_under(std::env::var_os("APPDATA").as_deref())
}

/// 把旧目录里的滚动日志搬进新目录（同名不覆盖，非日志文件不动）。
/// 返回搬移数量。搬迁失败（占用/权限）就把文件留在原地，下次启动再试。
fn migrate_logs_from(old: &Path, target: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(old) else {
        return 0;
    };
    let mut moved = 0;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !name.starts_with("yeli.log") {
            continue; // 目录里可能有别的东西，只认自己的滚动日志
        }
        let to = target.join(name);
        if to.exists() {
            continue; // 同名冲突：宁可留双份，不可覆盖已有排障材料
        }
        if std::fs::rename(entry.path(), &to).is_ok() {
            moved += 1;
        }
    }
    // 搬空了的旧目录顺手清掉；还有残余（别的东西/搬不动的文件）就保留。
    let _ = std::fs::remove_dir(old);
    moved
}

/// 启动时的日志目录准备：解析固定目录 → 建目录 → 迁移旧 %TEMP% 日志。
/// tracing 尚未初始化，这里只能 eprintln（release 无控制台则静默，搬迁是
/// best-effort 的整理动作，不影响日志可用性）。
pub fn prepare_log_dir() -> PathBuf {
    let dir = resolve_log_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let moved = migrate_logs_from(&legacy_temp_log_dir(), &dir);
        if moved > 0 {
            eprintln!(
                "migrated {moved} legacy log file(s) from {} to {}",
                legacy_temp_log_dir().display(),
                dir.display()
            );
        }
    }
    dir
}

/// 本次运行的日志目录（init_logging 之后可用；之前为 None）。
pub fn current_log_dir() -> Option<PathBuf> {
    LOG_DIR.get().cloned()
}

/// Initialise the tracing subscriber with JSON file logging + human-readable stderr.
///
/// `log_dir` is the directory for the rolling daily log file. When `None`,
/// falls back to the legacy temp-dir location so we never write
/// relative to CWD.
pub fn init_logging(log_dir: Option<&Path>) {
    let dir = match log_dir {
        Some(p) => p.to_path_buf(),
        None => legacy_temp_log_dir(),
    };
    // appender 也会自建目录，但提前建一次：失败时 stderr 层仍在，不至于全盲。
    if std::fs::create_dir_all(&dir).is_err() {
        eprintln!(
            "cannot create log dir {}: file logging may be unavailable",
            dir.display()
        );
    }
    let _ = LOG_DIR.set(dir.clone());
    let file_appender = rolling::daily(&dir, "yeli.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(SanitizingWriter {
        inner: file_appender,
        pending: Vec::new(),
    });
    let _ = LOG_GUARD.set(guard);

    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| DEFAULT_LOG_FILTER.into()))
        // stderr 层用闭包 MakeWriter（tracing_subscriber 对 `Fn() -> W, W: Write`
        // 提供 MakeWriter impl），每次取全新句柄并带脱敏
        .with(fmt::Layer::new().with_writer(|| SanitizingWriter {
            inner: std::io::stderr(),
            pending: Vec::new(),
        }))
        .with(fmt::Layer::new().with_writer(non_blocking).json())
        .init();
    // 日志记录自己的位置：启动失败提示要把它报给用户，先自证它在哪。
    tracing::info!(target: "Logging", "file logging active in {}", dir.display());
}

#[cfg(test)]
mod tests {
    use super::{legacy_temp_log_dir, log_dir_under, migrate_logs_from, DEFAULT_LOG_FILTER};

    /// 固定日志目录：Roaming 基目录 + identifier + logs；identifier 必须走
    /// drift_guard 钉住的 `crate::APP_DATA_DIR_NAME`，不许出现第二份字面量。
    #[test]
    fn log_dir_is_fixed_under_roaming_identifier() {
        let expected = std::path::Path::new("C:\\UserData")
            .join(crate::APP_DATA_DIR_NAME)
            .join("logs");
        assert_eq!(
            log_dir_under(Some(std::ffi::OsStr::new("C:\\UserData"))),
            expected
        );
        // APPDATA 缺失/为空：退回旧临时目录（原 init_logging 的兜底行为保留）
        assert_eq!(log_dir_under(None), legacy_temp_log_dir());
        assert_eq!(
            log_dir_under(Some(std::ffi::OsStr::new(""))),
            legacy_temp_log_dir()
        );
    }

    /// 旧 %TEMP% 日志迁移：只搬滚动日志、同名不覆盖、别的东西不动、空目录清掉。
    #[test]
    fn migrate_moves_only_yeli_logs_and_skips_conflicts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let old = tmp.path().join("old");
        let target = tmp.path().join("new");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(old.join("yeli.log.2026-10-01"), "a").unwrap();
        std::fs::write(old.join("yeli.log.2026-11-02"), "b").unwrap();
        std::fs::write(old.join("notes.txt"), "keep").unwrap();
        std::fs::write(target.join("yeli.log.2026-11-02"), "already here").unwrap();

        let moved = migrate_logs_from(&old, &target);

        assert_eq!(moved, 1, "只该搬走没有冲突的那一个文件");
        assert!(
            target.join("yeli.log.2026-10-01").exists(),
            "无冲突的旧日志必须搬过来"
        );
        assert!(
            std::fs::read_to_string(target.join("yeli.log.2026-11-02"))
                .unwrap()
                .contains("already"),
            "同名冲突时不得覆盖新目录里已有的日志"
        );
        assert!(
            old.join("yeli.log.2026-11-02").exists(),
            "冲突的旧文件留在原地等下次"
        );
        assert!(old.join("notes.txt").exists(), "非日志文件不许动");
        assert!(
            !old.join("yeli.log.2026-10-01").exists(),
            "搬走的文件不该在旧目录残留"
        );
    }

    /// 源目录不存在（全新安装/已被清理）：迁移是 no-op，不许 panic。
    #[test]
    fn migrate_with_missing_source_is_noop() {
        let tmp = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            migrate_logs_from(&tmp.path().join("nope"), &tmp.path().join("new")),
            0
        );
    }

    /// 过滤器里"能让 debug/trace 落盘"的 target 前缀；`all` = 存在裸级别指令（如 `debug`）。
    fn debug_prefixes(filter: &str) -> (Vec<&str>, bool) {
        let mut prefixes = Vec::new();
        let mut all = false;
        for dir in filter.split(',') {
            let dir = dir.trim();
            if dir.is_empty() {
                continue;
            }
            match dir.split_once('=') {
                Some((t, l)) if matches!(l.trim(), "debug" | "trace") => prefixes.push(t.trim()),
                // 裸级别指令对**所有** target 生效（含自定义 target），此时无需逐个登记
                None if matches!(dir, "debug" | "trace") => all = true,
                _ => {}
            }
        }
        (prefixes, all)
    }

    fn is_covered(target: &str, prefixes: &[&str]) -> bool {
        prefixes
            .iter()
            .any(|p| target == *p || target.get(p.len()..).is_some_and(|r| r.starts_with("::")))
    }

    /// 从源码文本抽出「`debug!`/`trace!` 且带自定义 target」的 target 名（含出处）。
    ///
    /// 两条口径必须守住，否则这锚会自己变成假证据：
    /// ① **注释行不算**——本文件 `DEFAULT_LOG_FILTER` 的 doc 里就抄了一句
    ///    `tracing::debug!(target: "Perception", ..)`，收进来就是"注释自证"；
    /// ② 宏名与 `target:` 可以换行（仓库里两种写法都有），所以按窗口向后看；
    /// ③ **只看生产**：测试里的 `target:` 不落盘、也不需要登记，所以从
    ///    `#[cfg(test)]` 起就停。本锚管的是"用户机器上看不看得见"。
    fn custom_debug_targets(src: &str) -> Vec<(String, String)> {
        let lines: Vec<&str> = src.split('\n').collect();
        let mut hits = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            let t = line.trim_start();
            if t.starts_with("//") || t.starts_with('*') {
                continue;
            }
            if t.starts_with("#[cfg(test)]") || t.starts_with("#[cfg(all(test") {
                break;
            }
            if !(t.contains("debug!(") || t.contains("trace!(")) {
                continue;
            }
            for w in lines[i..(i + 3).min(lines.len())].iter() {
                let wt = w.trim_start();
                if wt.starts_with("//") || wt.starts_with('*') {
                    continue;
                }
                if let Some(pos) = wt.find("target") {
                    let rest = &wt[pos + "target".len()..];
                    let Some(q1) = rest.find('"') else { continue };
                    // 串字面量里的示例代码（`"target: \"Foo\""`）前面必有 `\` ——
                    // 那不是调用点，是别人写给别人看的话。
                    if rest[..q1].contains('\\') {
                        continue;
                    }
                    let after = &rest[q1 + 1..];
                    let Some(q2) = after.find('"') else { continue };
                    let name = &after[..q2];
                    if !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        hits.push((name.to_string(), format!("{}:{}", i + 1, name)));
                    }
                    break;
                }
            }
        }
        hits
    }

    fn rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        const SKIP: [&str; 4] = ["target", "vendor", "node_modules", "gen"];
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if SKIP.contains(&name.as_str()) {
                    continue;
                }
                rs_files(&p, out);
            } else if name.ends_with(".rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn parser_fixture_catches_both_spellings_and_ignores_comments() {
        // 不读仓库的"采集器单元测试"：仓库计数断言看不见"整类漏采"，夹具可以。
        let src = [
            "tracing::debug!(",
            "    target: \"MultiLine\",",
            "    \"x\"",
            ")",
            "tracing::debug!(target = \"SameLine\", \"x\");",
            "// tracing::debug!(target: \"InComment\", \"x\");",
            "/// 例：`tracing::debug!(target: \"InDoc\", \"x\")`",
            "fn untouched() {}",
        ]
        .join("\n");
        let got: Vec<String> = custom_debug_targets(&src)
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        assert_eq!(
            got,
            vec!["MultiLine", "SameLine"],
            "采集器漏了一种写法或误收了注释"
        );
    }

    /// 锚：**拿真 EnvFilter 走一遍**，证明"登记过的 target 的 debug 真能落盘"。
    ///
    /// 上一条锚只管"源码里不许出现没登记的 target"，它绿了仍然不等于过滤器认得那些
    /// 字符串——指令语法写错（比如把 `=` 打成 `:`）时，锚照绿、日志照丢。真机跑过一次
    /// 也证明不了这条：`perception.enabled` **默认关**（`snapshot.rs:770`
    /// `unwrap_or(false)`），那条日切 debug 在默认安装上根本走不到。
    /// 所以这里直接构造订阅器、喂四条**各自独立 callsite** 的日志，断言该到的到、
    /// 不该到的不到——负向对照是必需的，否则"整条过滤器放宽到 debug 全放行"也能过。
    #[test]
    fn default_filter_actually_routes_registered_targets() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::{fmt, prelude::*, EnvFilter};

        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let cap = Arc::new(Mutex::new(Vec::new()));
        let for_writer = cap.clone();
        let filter: EnvFilter = DEFAULT_LOG_FILTER
            .parse()
            .unwrap_or_else(|e| panic!("DEFAULT_LOG_FILTER 解析失败：{e}"));
        let sub = tracing_subscriber::registry::Registry::default()
            .with(filter)
            .with(
                fmt::Layer::new()
                    .with_writer(move || Sink(for_writer.clone()))
                    .with_ansi(false),
            );
        tracing::subscriber::with_default(sub, || {
            // 每个宏都是一个**新的** callsite：tracing 按 callsite 缓存 interest，
            // 复用同一个点位会让第一个决定影响后面所有断言。
            tracing::debug!(target: "Perception", "case-registered-a");
            tracing::debug!(target: "DbGrowth", "case-registered-b");
            tracing::debug!(target: "NeverRegistered", "case-unregistered");
            tracing::info!(target: "AnythingAtAll", "case-info-floor");
            tracing::trace!(target: "Perception", "case-trace-not-asked");
        });
        let text = String::from_utf8(cap.lock().unwrap().clone()).unwrap_or_default();
        assert!(
            text.contains("case-registered-a") && text.contains("case-registered-b"),
            "登记过的 target 的 debug 没落盘 ⇒ 过滤器指令没生效（当前：{DEFAULT_LOG_FILTER}）\n实际捕获：{text}"
        );
        assert!(
            !text.contains("case-unregistered"),
            "未登记的 target 的 debug 也落了盘 ⇒ info 地板失守，日志会被第三方与自噪淹没"
        );
        assert!(
            !text.contains("case-trace-not-asked"),
            "trace 级别不该放行（默认只开到 debug）"
        );
        assert!(
            text.contains("case-info-floor"),
            "INFO 是全局地板，任何 target 都该看得见——它没了说明整个订阅器没接上"
        );
    }

    /// 锚：任何"自定义 target + debug/trace"的调用点，其 target 必须被默认过滤器放行。
    ///
    /// 由来（2026-09-25 真机取证）：`target:` 会**替换** EnvFilter 用来匹配的
    /// 模块路径，`yeli_core=debug` 覆盖不到 `target: "Perception"`，于是日切保留期
    /// 清理实际执行了、日志里却一行没有——"有日志"与"日志落盘"是两件事，
    /// 前者靠编译器，后者此前没有任何东西守着。
    #[test]
    fn every_custom_debug_target_is_visible_in_default_filter() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for sub in ["src", "crates"] {
            rs_files(&root.join(sub), &mut files);
        }
        assert!(files.len() > 50, "源码扫描为空 ⇒ 锚自己失效了");

        let (prefixes, all) = debug_prefixes(DEFAULT_LOG_FILTER);
        let mut distinct = std::collections::BTreeSet::new();
        let mut offenders = Vec::new();
        for f in &files {
            let Ok(src) = std::fs::read_to_string(f) else {
                continue;
            };
            for (target, loc) in custom_debug_targets(&src) {
                distinct.insert(target.clone());
                if !all && !is_covered(&target, &prefixes) {
                    offenders.push(format!(
                        "{} 的 target \"{target}\"（{loc}）不在 {DEFAULT_LOG_FILTER} 里 ⇒ 整条被丢弃",
                        f.file_name().and_then(|s| s.to_str()).unwrap_or("?")
                    ));
                }
            }
        }
        assert!(
            distinct.len() >= 2,
            "全仓只采到 {} 个自定义 debug target ⇒ 采集器多半被改坏了（当前过滤器：{DEFAULT_LOG_FILTER}）",
            distinct.len()
        );
        assert!(
            offenders.is_empty(),
            "把这些 target 加进 DEFAULT_LOG_FILTER，或去掉 target: 让它落到模块路径（被 yeli_core=debug 覆盖）：\n{}",
            offenders.join("\n")
        );
    }
}
