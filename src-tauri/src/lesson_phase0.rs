// 夜璃「经验」系统 — Phase 0 可行性验证（实验代码，不进生产路径）
//
// 目的：回答「经验条目该用什么策略召回」这一个问题，用数据定 Phase 1 的架构。
//
// 背景（详见计划文件）：经验 = 症状 → 真因的映射。项目现有召回是 anima::recall
// 的五维加权，但默认 embedder 是 HashEmbedder（字符 2/3-gram，256 维），
// recall.rs:94 还有 relevance > 0.05 硬门槛。而经验的「症状」与「真因」在措辞上
// 天然不重叠（症状「会话删除无反应」 vs 真因「sqlx URL 参数白名单不含 busy_timeout」）
// ——这正是哈希 embedding 的死穴。所以绝不能假定「复用 recall 就白送召回」。
//
// 本实验对同一语料跑四种召回策略，产出 recall@1 / recall@3 / 误命中率对比表。
//
// 语料：解析 ../CLAUDE.md 的 Anti-Patterns 节（真实踩坑记录，标题=症状、
// **根因**=真因）+ 本文件的人工标注表（mechanism / trigger_tools / trigger_patterns）。
//
// 运行：cd src-tauri && cargo test -p yeli lesson_phase0 -- --nocapture
// 约束：零产品代码改动、零新增运行时依赖（R8.1.2）。

#![cfg(test)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

// ── 语料：解析 docs/rules/*.md 里的反模式条目（`### ❌ ` 标题 + 根因段）──────────
// 批 70 把条目从 CLAUDE.md 搬进 docs/rules/ 之后，读 CLAUDE.md 只会采到 0 条 —— 那不等于"没有
// 反模式"，而是**采集面塌了**。所以下面每一处失败都 panic（fail-closed）：宁可让门禁红，
// 也不许拿空语料跑出一句"指标正常"。（这一格红了三十大批次没人发现，因为没人跑 -p yeli --lib。）
fn corpus_text() -> String {
    let mut f: Vec<_> =
        std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/rules"))
            .expect("docs/rules/ 读不动 ⇒ 语料采集面塌了")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("md"))
            .collect();
    f.sort();
    assert!(
        !f.is_empty(),
        "docs/rules/ 里一个 .md 都没有 ⇒ 别拿空语料跑评估"
    );
    f.iter()
        .map(|p| std::fs::read_to_string(p).expect("语料文件读不动"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 一条真实的踩坑记录：症状（标题）+ 真因（**根因** 段）
#[derive(Debug, Clone)]
struct RawEntry {
    /// 标题原文（去掉 `### ❌ ` 前缀）——这就是「症状」描述
    symptom: String,
    /// `**根因**：` 之后的正文
    root_cause: String,
}

/// 从 CLAUDE.md 提取所有 `### ❌ ...` 条目。
/// 只取 `❌`（反模式）；`🔍`（定位方法）不是反模式，跳过。
fn parse_anti_patterns(src: &str) -> Vec<RawEntry> {
    let mut out = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(rest) = line.strip_prefix("### ❌ ") {
            let symptom = rest.trim().to_string();
            // 向下找 **根因**： 段，直到遇见下一个 `### ` 或 `**` 开头的其它字段。
            // 3 条条目（useWindowManager / Vue 懒 key / 透明窗口 visible:false）没有
            // 显式 `**根因**：` 段——正文首段即是根因。回退到「第一个非空、
            // 非 ✅/❌/代码围栏 的段落」，否则会静默漏掉它们。
            let mut root_cause = String::new();
            let mut fallback = String::new();
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j];
                if l.starts_with("### ") {
                    break;
                }
                if let Some(rc) = l.strip_prefix("**根因**：") {
                    let mut acc = rc.trim().to_string();
                    // 根因可能跨段（直到空行）
                    let mut k = j + 1;
                    while k < lines.len() && !lines[k].trim().is_empty() {
                        if lines[k].starts_with("**") || lines[k].starts_with("```") {
                            break;
                        }
                        acc.push_str(lines[k].trim());
                        k += 1;
                    }
                    root_cause = acc;
                    break;
                }
                // 回退候选：首个正文段（跳过标题后的空行、列表项、代码围栏）
                if fallback.is_empty() {
                    let t = l.trim();
                    if !t.is_empty()
                        && !t.starts_with("- ")
                        && !t.starts_with("```")
                        && !t.starts_with('✅')
                        && !t.starts_with('❌')
                    {
                        fallback = t.to_string();
                    }
                }
                j += 1;
            }
            if root_cause.is_empty() {
                root_cause = fallback;
            }
            if !root_cause.is_empty() {
                out.push(RawEntry {
                    symptom,
                    root_cause,
                });
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

// ── 人工标注表（mechanism 标签 + 结构化触发条件）─────────────────
//
// 这是 Phase 0 实验 2（机制层标签收敛性）的输入。key = 标题里的唯一子串，
// 用于把标注表绑到解析出的条目上；`annotations_cover_all_parsed_entries`
// 保证表与语料不漂移。

pub(crate) mod annotations;
use annotations::*;

fn annotation_for(symptom: &str) -> Option<&'static Annotation> {
    ANNOTATIONS.iter().find(|a| symptom.contains(a.key))
}

// ── 查询集 ─────────────────────────────────────────────────────
//
// 模拟「未来 agent 遇到该症状时手上有的信息」。真实场景下查询来自
// tool_loop.rs:743 handle_tool_outcome 的 Err 臂——那里同时有工具名与错误文本，
// 所以 tool 字段是真实可得的结构化信号，不是实验便利。

struct Query {
    /// 查询正文（症状的措辞，模拟用户/报错的自然语言）
    text: &'static str,
    /// 出错工具名（真实场景下可得；前端问题无工具，用 ""）
    tool: &'static str,
    /// 期望被召回的条目的标题子串（ground truth）
    expects: &'static str,
}

/// 查询分档（按 QUERIES 中的排列顺序切区间）。
/// 分档是本实验最重要的一张表：它区分「照抄症状能召回」与「换个说法还能不能召回」
/// ——后者才是真实场景，也是哈希 embedding 的死穴所在。
const K_VERBATIM: std::ops::Range<usize> = 0..18;
const K_PARAPHRASE: std::ops::Range<usize> = 18..36;

const QUERIES: &[Query] = &[
    // ── 同措辞（标题原文）──
    Query {
        text: "PIXI destroy() 不释放 WebGL context —— 同一个 canvas 二次截帧必黑",
        tool: "",
        expects: "PIXI `destroy()`",
    },
    Query {
        text: "loadModel 并发无世代守卫 —— 连点两个模型留下永不释放的舞台残留",
        tool: "",
        expects: "并发无世代守卫",
    },
    Query {
        text: "换装失败后 modelState 永久卡 error —— 黑屏盖住 canvas 直到刷新",
        tool: "",
        expects: "换装失败后",
    },
    Query {
        text: "Tauri assetProtocol.scope 用 bare ** —— 目录 glob 不匹配文件（403）",
        tool: "",
        expects: "assetProtocol.scope",
    },
    Query {
        text: "useWindowManager 的 Promise 必须能 resolve",
        tool: "",
        expects: "useWindowManager",
    },
    Query {
        text: "Vue reactive({}) 的懒 key 会炸模板",
        tool: "",
        expects: "懒 key 会炸模板",
    },
    Query {
        text: "Tauri 透明窗口 + visible: false 需要显式 show()",
        tool: "",
        expects: "透明窗口 + `visible: false`",
    },
    Query {
        text: "多窗口 App — 模块级状态在每个窗口独立初始化",
        tool: "",
        expects: "模块级状态在每个窗口",
    },
    Query {
        text: "watch() 无条件覆盖已加载的已保存数据",
        tool: "",
        expects: "`watch()` 无条件覆盖",
    },
    Query {
        text: "配置多 key 写入时遗漏关联 key",
        tool: "config_set",
        expects: "配置多 key 写入",
    },
    Query {
        text: "保存操作执行后无条件切回列表视图（无反馈）",
        tool: "",
        expects: "保存操作执行后无条件切回",
    },
    Query {
        text: "透明窗口首次显示时白闪（White Flash）",
        tool: "",
        expects: "透明窗口首次显示时白闪",
    },
    Query {
        text: "#[ts(export, rename_all = \"camelCase\")] 不会影响 serde",
        tool: "rpc_handler",
        expects: "不会影响 serde",
    },
    Query {
        text: "Rust 测试 exe 崩溃 0xC0000139：缺 Common-Controls v6 manifest",
        tool: "bash",
        expects: "0xC0000139",
    },
    Query {
        text: "state::<ConfigManager> 裸名 = ConfigManager<Wry>，mock 运行时是 MockRuntime",
        tool: "bash",
        expects: "裸名 = `ConfigManager<Wry>`",
    },
    Query {
        text: "mock e2e 事件收集：不能先等函数返回再 drain，也不能固定短超时",
        tool: "bash",
        expects: "mock e2e 事件收集",
    },
    Query {
        text: "配置降级 + 逻辑默认共用一个 unwrap_or —— 安全门静默消失（fail-open）",
        tool: "config_set",
        expects: "安全门静默消失",
    },
    Query {
        text: "一个错误码表达两种语义 —— 前端全局判定必然误报（并吞掉真实原因）",
        tool: "rpc_handler",
        expects: "一个错误码表达两种语义",
    },
    // ── 换措辞（模拟真实用户/报错的措辞差异）——这是哈希 embedding 的真正考验 ──
    Query {
        text: "截图出来的预览图是空白的，黑乎乎一片，第二次上传才这样",
        tool: "",
        expects: "PIXI `destroy()`",
    },
    Query {
        text: "连续切换两次 Live2D 模型以后内存占用翻倍，两个模型叠在一起",
        tool: "",
        expects: "并发无世代守卫",
    },
    Query {
        text: "模型换装一次失败以后界面就一直黑的，重启应用才好",
        tool: "",
        expects: "换装失败后",
    },
    Query {
        text: "内置模型和背景图片全都加载不出来，控制台一片 403 报错",
        tool: "read",
        expects: "assetProtocol.scope",
    },
    Query {
        text: "点设置按钮没反应，点多少次都没反应，也不报错",
        tool: "",
        expects: "useWindowManager",
    },
    Query {
        text: "整个面板直接白屏了，控制台看到 TypeError 说 undefined 取属性",
        tool: "",
        expects: "懒 key 会炸模板",
    },
    Query {
        text: "新开的窗口完全不显示，进程在跑但屏幕上看不到",
        tool: "",
        expects: "透明窗口 + `visible: false`",
    },
    Query {
        text: "在聊天室窗口里 TTS 不出声，主界面却正常",
        tool: "",
        expects: "模块级状态在每个窗口",
    },
    Query {
        text: "点编辑以后我自己填的模型地址被改回默认值了",
        tool: "",
        expects: "`watch()` 无条件覆盖",
    },
    Query {
        text: "重启应用以后当前选中的 AI 配置丢了，报 AI config not found",
        tool: "config_get",
        expects: "配置多 key 写入",
    },
    Query {
        text: "点了保存按钮页面直接退出去，也不知道存没存上",
        tool: "",
        expects: "保存操作执行后无条件切回",
    },
    Query {
        text: "窗口刚打开的时候会闪一下白的才出现内容",
        tool: "",
        expects: "透明窗口首次显示时白闪",
    },
    Query {
        text: "聊天一直提示对话启动失败，但 API key 和网络都检查过了没问题",
        tool: "rpc_handler",
        expects: "不会影响 serde",
    },
    Query {
        text: "跑 cargo test 的时候测试程序直接崩了，退出码 EXIT=-1073741511",
        tool: "bash",
        expects: "0xC0000139",
    },
    Query {
        text: "mock 测试跑起来 panic 说 state() called before manage()",
        tool: "bash",
        expects: "裸名 = `ConfigManager<Wry>`",
    },
    Query {
        text: "e2e 测试里一个事件都收不到，或者只收到一部分",
        tool: "bash",
        expects: "mock e2e 事件收集",
    },
    Query {
        text: "设置里写确认开关明明是开着的，但写文件工具还是直接就执行了",
        tool: "config_get",
        expects: "安全门静默消失",
    },
    Query {
        text: "删除背景图片被拒绝了，界面上却弹出配置存储不可用的横幅",
        tool: "rpc_handler",
        expects: "一个错误码表达两种语义",
    },
    // ── 负例：表面相似但机制不同，测误命中 ──
    // 也是「配置」但机制是漂移不是降级；正确解应是 config-key-drift
    Query {
        text: "配置文件里的技能列表改了但是设置页看不到",
        tool: "config_get",
        expects: "配置多 key 写入",
    },
    // 也是「白屏/黑屏」但机制不同；正确解是 webgl-context-lifecycle
    Query {
        text: "Live2D 画布黑掉了，但是模型文件是好的",
        tool: "",
        expects: "PIXI `destroy()`",
    },
    // 也是「窗口」但机制不是可见性；正确解是 per-window-module-state
    Query {
        text: "deskpet 窗口里的设置没有生效，hub 窗口是好的",
        tool: "",
        expects: "模块级状态在每个窗口",
    },
    // 也是「报错/崩溃」但机制不同；正确解是 async-generation-token
    Query {
        text: "桌面宠物窗口卡顿，内存一直涨不释放",
        tool: "",
        expects: "并发无世代守卫",
    },
];

// ── 召回策略 ───────────────────────────────────────────────────

struct Candidate {
    idx: usize,
    score: f32,
}

/// S1：现状路径——哈希 embedding 余弦。同时报告能否过 recall.rs:94 的 0.05 门槛。
fn score_vector(
    query: &str,
    entries: &[RawEntry],
    emb: &dyn yeli_core::anima::embedder::Embedder,
) -> Vec<Candidate> {
    use yeli_core::anima::embedder::cosine;
    let q = emb.embed(query);
    let mut out: Vec<Candidate> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            // 与 anima_remember 一致：条目侧嵌入的是完整文本
            let target = format!("{}\n{}", e.symptom, e.root_cause);
            let t = emb.embed(&target);
            Candidate {
                idx: i,
                score: cosine(&q, &t),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// 字符 bigram 集合（中文友好）
fn bigrams(s: &str) -> HashSet<String> {
    let chars: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut set = HashSet::new();
    for w in chars.windows(2) {
        set.insert(w.iter().collect::<String>());
    }
    set
}

/// S2：关键词——字符 bigram Jaccard
fn score_keyword(query: &str, entries: &[RawEntry]) -> Vec<Candidate> {
    let q = bigrams(query);
    let mut out: Vec<Candidate> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let target = format!("{} {}", e.symptom, e.root_cause);
            let t = bigrams(&target);
            let inter = q.intersection(&t).count() as f32;
            let union = q.union(&t).count() as f32;
            Candidate {
                idx: i,
                score: if union == 0.0 { 0.0 } else { inter / union },
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// S3：结构化——trigger_patterns 命中数 + trigger_tools 命中加成
fn score_structural(query: &Query, entries: &[RawEntry], anns: &[&Annotation]) -> Vec<Candidate> {
    let text = query.text.to_lowercase();
    let mut out: Vec<Candidate> = entries
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let a = anns[i];
            let hits = a
                .patterns
                .iter()
                .filter(|p| text.contains(&p.to_lowercase()))
                .count() as f32;
            let tool_boost = if !query.tool.is_empty() && a.tools.contains(&query.tool) {
                2.0
            } else {
                0.0
            };
            Candidate {
                idx: i,
                score: hits + tool_boost,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// S4：混合——S3 命中者优先，未命中者降级到 S2 排位
///
/// 关键设计：**只在 S3 真正命中（score>0）时采信 S3**。S3 全零分时它的排位是
/// 稳定排序下的原始顺序（纯噪声），若直接拿 S3 排位参与加权，会把 S2 的信号盖掉
/// ——这正是本函数第一版（`-(r3*1000 + r2)`）退化成「等于 S3」的原因。
fn score_hybrid(entries: &[RawEntry], s2: &[Candidate], s3: &[Candidate]) -> Vec<Candidate> {
    let rank_of =
        |v: &[Candidate], i: usize| v.iter().position(|c| c.idx == i).unwrap_or(usize::MAX);
    let s3_score_of = |i: usize| {
        s3.iter()
            .find(|c| c.idx == i)
            .map(|c| c.score)
            .unwrap_or(0.0)
    };

    let mut out: Vec<Candidate> = (0..entries.len())
        .map(|i| {
            let s3s = s3_score_of(i);
            let score = if s3s > 0.0 {
                // 第一梯队：S3 命中。组内先比命中强度，再比 S3 排位
                1.0e6 + s3s * 1000.0 - rank_of(s3, i) as f32
            } else {
                // 第二梯队：S3 未命中 → 完全交给 S2 排位（负值，必在第一梯队之后）
                -(rank_of(s2, i) as f32) - 1.0
            };
            Candidate { idx: i, score }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

// ── 指标 ───────────────────────────────────────────────────────

struct Metrics {
    recall_at_1: f32,
    recall_at_3: f32,
    /// 顶部命中的条目机制是否与期望条目一致（误命中 = 机制不匹配）
    mechanism_precision: f32,
    n: usize,
    /// recall@1 的 Wilson 95% 置信区间
    ci: (f32, f32),
}

/// Wilson score 95% 置信区间。
/// 本实验每档 n≈18，区间半宽约 ±0.2——**两臂差距小于该量级时不得宣布胜负**。
fn wilson_ci(hits: usize, n: usize) -> (f32, f32) {
    if n == 0 {
        return (0.0, 1.0);
    }
    const Z: f32 = 1.96;
    let nf = n as f32;
    let p = hits as f32 / nf;
    let denom = 1.0 + Z * Z / nf;
    let center = (p + Z * Z / (2.0 * nf)) / denom;
    let margin = Z * ((p * (1.0 - p) / nf + Z * Z / (4.0 * nf * nf)).sqrt()) / denom;
    ((center - margin).max(0.0), (center + margin).min(1.0))
}

/// 只评估 `range` 内的查询（用于按难度分档出表）
fn evaluate_range(
    ranked: &[Candidate],
    queries: &[Query],
    range: std::ops::Range<usize>,
    entries: &[RawEntry],
    anns: &[&Annotation],
) -> Metrics {
    let mut hit1 = 0usize;
    let mut hit3 = 0usize;
    let mut mech_ok = 0usize;
    let mut n = 0usize;
    // queries 与 ranked 一一对应（同一顺序），ranked 为全部查询展平
    let per = entries.len();
    for qi in range.clone() {
        let q = &queries[qi];
        n += 1;
        let slice = &ranked[qi * per..(qi + 1) * per];
        let expect_idx = entries
            .iter()
            .position(|e| e.symptom.contains(q.expects))
            .unwrap_or(usize::MAX);
        if slice.first().map(|c| c.idx) == Some(expect_idx) {
            hit1 += 1;
        }
        if slice.iter().take(3).any(|c| c.idx == expect_idx) {
            hit3 += 1;
        }
        if let Some(top) = slice.first() {
            // 机制一致即算「召回正确」——这正是防负迁移的判据：
            // 同机制的别的条目也比「不同机制的期望条目」更安全
            if top.idx < anns.len()
                && expect_idx < anns.len()
                && anns[top.idx].mechanism == anns[expect_idx].mechanism
            {
                mech_ok += 1;
            }
        }
    }
    let d = n.max(1) as f32;
    Metrics {
        recall_at_1: hit1 as f32 / d,
        recall_at_3: hit3 as f32 / d,
        mechanism_precision: mech_ok as f32 / d,
        n: range.len(),
        ci: wilson_ci(hit1, n),
    }
}

fn evaluate(
    ranked: &[Candidate],
    queries: &[Query],
    entries: &[RawEntry],
    anns: &[&Annotation],
) -> Metrics {
    evaluate_range(ranked, queries, 0..queries.len(), entries, anns)
}

// ── 测试 ───────────────────────────────────────────────────────

/// 语料可解析性 + 标注表覆盖度（结构与语料不漂移的不变量）
#[test]
fn corpus_parses_and_annotations_cover_all() {
    let entries = parse_anti_patterns(&corpus_text());
    assert!(
        entries.len() >= 15,
        "Anti-Patterns 解析数异常（{}），解析器可能已与文档格式脱节",
        entries.len()
    );
    for e in &entries {
        assert!(
            annotation_for(&e.symptom).is_some(),
            "条目缺少人工标注（标注表与语料漂移）：{}",
            e.symptom
        );
        assert!(
            e.root_cause.chars().count() >= 20,
            "根因过短，疑似解析失败：{}",
            e.symptom
        );
    }
    println!(
        "\n语料解析：{} 条真实踩坑记录，标注覆盖 {} 条",
        entries.len(),
        entries.len()
    );
}

/// Phase 0 实验 1：四种召回策略对比（H1 召回命中 / H5 误命中）
#[test]
fn strategy_comparison() {
    let entries = parse_anti_patterns(&corpus_text());
    let anns: Vec<&Annotation> = entries
        .iter()
        .map(|e| annotation_for(&e.symptom).expect("标注缺失"))
        .collect();

    let emb_arc =
        yeli_core::anima::embedder::create_embedder(yeli_core::anima::embedder::EmbedderKind::Hash);
    let emb: &dyn yeli_core::anima::embedder::Embedder = emb_arc.as_ref();

    // 各策略对全部查询的排序（展平，每查询 entries.len() 项）
    let mut v1: Vec<Candidate> = Vec::new();
    let mut v2: Vec<Candidate> = Vec::new();
    let mut v3: Vec<Candidate> = Vec::new();
    let mut v4: Vec<Candidate> = Vec::new();
    let mut below_threshold = 0usize;

    for q in QUERIES {
        let s1: Vec<Candidate> = score_vector(q.text, &entries, emb);
        let s2 = score_keyword(q.text, &entries);
        let s3 = score_structural(q, &entries, &anns);
        let s4 = score_hybrid(&entries, &s2, &s3);
        // 统计向量路径被 recall.rs:94 的 0.05 门槛挡掉的比例
        if s1.first().map(|c| c.score).unwrap_or(0.0) <= 0.05 {
            below_threshold += 1;
        }
        v1.extend(s1);
        v2.extend(s2);
        v3.extend(s3);
        v4.extend(s4);
    }

    let m1 = evaluate(&v1, QUERIES, &entries, &anns);
    let m2 = evaluate(&v2, QUERIES, &entries, &anns);
    let m3 = evaluate(&v3, QUERIES, &entries, &anns);
    let m4 = evaluate(&v4, QUERIES, &entries, &anns);

    println!("\n══════ Phase 0 实验 1：召回策略对比 ══════");
    println!("语料 {} 条，查询 {} 条（含负例）\n", entries.len(), m1.n);
    println!(
        "{:<34} {:>9} {:>9} {:>12}",
        "策略", "recall@1", "recall@3", "机制一致率"
    );
    println!("{}", "─".repeat(68));
    for (name, m) in [
        ("S1 向量（现状 recall 路径）", &m1),
        ("S2 关键词（字符 bigram）", &m2),
        ("S3 结构化（patterns+tools）", &m3),
        ("S4 混合（S3→S2→S1）", &m4),
    ] {
        println!(
            "{:<34} {:>8.2} {:>9.2} {:>12.2}   [{:.2},{:.2}]",
            name, m.recall_at_1, m.recall_at_3, m.mechanism_precision, m.ci.0, m.ci.1
        );
    }
    println!("（末列 = recall@1 的 Wilson 95% CI；每档 n 小，区间宽，勿把小区差当胜负）");

    // ── 分档表：本实验最核心的产出 ──
    println!("\n══════ 按查询难度分档（recall@1）══════");
    println!("{:<34} {:>12} {:>12}", "策略", "照抄症状", "换个说法");
    println!("{}", "─".repeat(60));
    for (name, v) in [
        ("S1 向量（现状 recall 路径）", &v1),
        ("S2 关键词（字符 bigram）", &v2),
        ("S3 结构化（patterns+tools）", &v3),
        ("S4 混合（S3→S2→S1）", &v4),
    ] {
        let a = evaluate_range(v, QUERIES, K_VERBATIM, &entries, &anns);
        let b = evaluate_range(v, QUERIES, K_PARAPHRASE, &entries, &anns);
        println!(
            "{:<34} {:>7.2} [{:.2},{:.2}] {:>5.2} [{:.2},{:.2}]",
            name, a.recall_at_1, a.ci.0, a.ci.1, b.recall_at_1, b.ci.0, b.ci.1
        );
    }

    println!(
        "\nS1 被 recall.rs:94 的 relevance>0.05 门槛挡掉的查询：{}/{}",
        below_threshold, m1.n
    );

    // 判定规则（计划文件 §实验1）
    println!("\n──── 判定 ────");
    let s1_v = evaluate_range(&v1, QUERIES, K_VERBATIM, &entries, &anns).recall_at_1;
    let s1_p = evaluate_range(&v1, QUERIES, K_PARAPHRASE, &entries, &anns).recall_at_1;
    if s1_v >= 0.8 && s1_p < 0.3 {
        println!(
            "→ 向量路径只对「照抄症状」有效（{:.2}），换措辞即崩（{:.2}）——不能作为经验召回主路径",
            s1_v, s1_p
        );
    } else if m1.recall_at_1 >= 0.6 {
        println!("→ 向量意外可用，Phase 1 可直接复用 recall()");
    } else if m1.recall_at_1 < 0.4 && m2.recall_at_1 < 0.4 && m3.recall_at_1 < 0.4 {
        println!("→ 全策略 <0.4：需退化方案或先做 v1.1 语义嵌入升级");
    } else {
        println!("→ 按分档表中「换个说法」一列最高的策略定 Phase 1 主路径");
    }

    // 逐条失败明细（便于归因，不参与判定）
    println!("\n──── S1 未命中 @1 的查询 ────");
    let per = entries.len();
    for (qi, q) in QUERIES.iter().enumerate() {
        let slice = &v1[qi * per..(qi + 1) * per];
        let expect_idx = entries.iter().position(|e| e.symptom.contains(q.expects));
        if slice.first().map(|c| c.idx) != expect_idx {
            let top = slice.first().map(|c| c.idx).unwrap_or(999);
            println!(
                "  · [{}] → 命中 {}（cos={:.3}）",
                &q.text.chars().take(28).collect::<String>(),
                if top < per {
                    entries[top].symptom.chars().take(24).collect::<String>()
                } else {
                    "—".into()
                },
                slice.first().map(|c| c.score).unwrap_or(0.0)
            );
        }
    }

    println!("\n──── S3 未命中 @1 的查询 ────");
    for (qi, q) in QUERIES.iter().enumerate() {
        let slice = &v3[qi * per..(qi + 1) * per];
        let expect_idx = entries.iter().position(|e| e.symptom.contains(q.expects));
        if slice.first().map(|c| c.idx) != expect_idx {
            let top = slice.first().map(|c| c.idx).unwrap_or(999);
            println!(
                "  · [{}] → 命中 {}（score={:.1}）",
                &q.text.chars().take(28).collect::<String>(),
                if top < per {
                    entries[top].symptom.chars().take(24).collect::<String>()
                } else {
                    "—".into()
                },
                slice.first().map(|c| c.score).unwrap_or(0.0)
            );
        }
    }
}

// ── 粗粒度归族 + 从审计文档补入的条目 ───────────────────────────
//
// 细粒度标签（每 bug 一个）看不出结构；「能不能提炼成通则」的真正判据是
// **粗粒度上有没有成族的失败模式**。故加一层 family 映射并双粒度报告。
//
// 另：CLAUDE.md 之外还有一类教训，它们不是「某类 bug」而是「**某种让检测失效的方式**」
// （如 keyring mock 后端让读写验证形同虚设、node:sqlite 让测试路径绕开生产路径）。
// 这类在 CLAUDE.md 里几乎缺席，但恰恰与用户提出的问题最相关——
// 「一直犯错最后才查到关键点」的代价主要来自检测失效，而不是 bug 本身。

struct ExtractedLesson {
    symptom: &'static str,
    root_cause: &'static str,
    mechanism: &'static str,
}

const EXTRACTED: &[ExtractedLesson] = &[
    ExtractedLesson {
        symptom: "API key 从来没有真正持久化过，重启应用就要重填",
        root_cause: "keyring = \"3\" 未启用任何平台 feature 时 Windows 上是 mock 后端——set 恒 Ok、get 恒 NoEntry、凭据仅存于 entry 对象，跨 Entry::new 即丢。三轮决策「keyring 走 Credential Manager」的前提不成立，而 set 返回 Ok 让所有写入路径看起来都成功了",
        mechanism: "assumed-backend-semantics",
    },
    ExtractedLesson {
        symptom: "测试全绿但真机上功能是坏的",
        root_cause: "node --test 走 node:sqlite（Database.load 的 Node 实现，URL 参数被忽略），不经过 sqlx 的 URL 解析器——测试路径与生产路径不同，所以测试永远发现不了 sqlx URL 白名单拒绝未知参数",
        mechanism: "test-path-divergence",
    },
    ExtractedLesson {
        symptom: "按官方文档写 capability 权限标识符，编译报 Permission not found",
        root_cause: "本工具链（tauri-build 2.5.6 / tauri-utils 2.8.3）的 PermissionId 不做 app: → __app-acl__ 映射，权限标识符必须无前缀；官方文档示例带 app: 前缀。工具链行为与文档不一致",
        mechanism: "toolchain-vs-docs",
    },
    ExtractedLesson {
        symptom: "逐文件验证每个修复都通过了，但引入了回归",
        root_cause: "验证了「修复目标达成」，未验证「修复引入的新读写不改变相邻路径语义」——逐文件验证 ≠ 数据流验证",
        mechanism: "verification-scope-mismatch",
    },
    ExtractedLesson {
        symptom: "会话删除无反应，排查了十几轮都没修好",
        root_cause: "Database.load 连接串被追加了 sqlite:...?busy_timeout=5000&journal_mode=wal，而 sqlx-sqlite 0.8 的 URL 查询参数白名单只有 mode/cache/immutable/vfs，未知参数直接抛 Error::Configuration → dbPromise 永久 rejected。此前十几轮排查的「透明窗口 confirm 不可见」「getDB 永久 reject」都不是根因",
        mechanism: "verification-scope-mismatch",
    },
    ExtractedLesson {
        symptom: "报告「既有失败」时说错了性质，把偶发当成确定性",
        root_cause: "未实测归因就下结论——把偶发（复跑即过，写文件被 AV 间歇拒绝）与确定性环境依赖（大模型文件未下载）混为一谈。报失败前必须实测区分这两类",
        mechanism: "verification-scope-mismatch",
    },
];

/// 机制层标签 → 失败族（粗粒度）。这是「能否提炼成通则」的判据。
fn family_of(mechanism: &str) -> &'static str {
    match mechanism {
        "webgl-context-lifecycle"
        | "async-generation-token"
        | "state-machine-no-recovery"
        | "promise-never-resolves" => "资源/状态生命周期",
        "lazy-reactive-key"
        | "watch-overwrite"
        | "per-window-module-state"
        | "ui-state-no-feedback" => "前端响应式状态",
        "config-key-drift"
        | "config-degradation-fail-open"
        | "error-code-overloading"
        | "serde-vs-ts-attr" => "跨边界契约",
        "glob-semantics"
        | "tauri-window-visibility"
        | "windows-manifest"
        | "rust-generic-default-param"
        | "toolchain-vs-docs"
        | "runtime-injection-vs-module-eval" => "工具链/平台语义假设",
        "async-test-event-collection"
        | "assumed-backend-semantics"
        | "test-path-divergence"
        | "verification-scope-mismatch" => "验证盲区",
        _ => "未归类",
    }
}

/// Phase 0 实验 2b：双粒度收敛性（细粒度 mechanism vs 粗粒度 family）
#[test]
fn mechanism_family_convergence() {
    let parsed = parse_anti_patterns(&corpus_text());

    // 合并：CLAUDE.md 解析出的 + 从审计文档补入的
    let mut mechs: Vec<&str> = parsed
        .iter()
        .map(|e| annotation_for(&e.symptom).expect("标注缺失").mechanism)
        .collect();
    mechs.extend(EXTRACTED.iter().map(|e| e.mechanism));
    let total = mechs.len();

    let mut fine = mechs.clone();
    fine.sort_unstable();
    fine.dedup();

    let mut fams: Vec<&str> = mechs.iter().map(|m| family_of(m)).collect();
    fams.sort_unstable();
    fams.dedup();

    println!("\n══════ Phase 0 实验 2b：双粒度收敛性 ══════");
    println!(
        "语料 {} 条（CLAUDE.md {} + 审计文档补入 {}）\n",
        total,
        parsed.len(),
        EXTRACTED.len()
    );
    println!(
        "细粒度 mechanism：{} 个标签 / {} 条 = 比值 {:.2}",
        fine.len(),
        total,
        total as f32 / fine.len() as f32
    );
    println!(
        "粗粒度 family  ：{} 个族   / {} 条 = 比值 {:.2}",
        fams.len(),
        total,
        total as f32 / fams.len() as f32
    );

    println!("\n各族构成：");
    let mut by_fam: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    for m in &mechs {
        by_fam.entry(family_of(m)).or_default().push(m);
    }
    for (f, ms) in &by_fam {
        let mut u = ms.clone();
        u.sort_unstable();
        u.dedup();
        println!(
            "  {:<22} {:>2} 条 / {:>2} 个机制  {:?}",
            f,
            ms.len(),
            u.len(),
            u
        );
    }

    println!(
        "\n从审计文档补入的 {} 条（性质与 CLAUDE.md 不同）：",
        EXTRACTED.len()
    );
    for e in EXTRACTED {
        println!("  · [{}] {}", family_of(e.mechanism), e.symptom);
        let rc: String = e.root_cause.chars().take(46).collect();
        println!("      真因：{}…", rc);
    }

    println!("\n──── 判定 ────");
    let ratio_fine = total as f32 / fine.len() as f32;
    let ratio_family = total as f32 / fams.len() as f32;
    if ratio_fine < 1.3 && ratio_family >= 2.5 {
        println!("→ **收敛性取决于粒度**：细粒度几乎一比一（无结构），粗粒度成族。");
        println!("  「提炼成通则」的素材存在于**族**这一层，不在机制标签层。");
        println!("  关键词匹配之所以最强（实验 5：换措辞档 0.67），可能正是因为它天然");
        println!("  工作在「族」的粒度上——不要求精确机制，只要同族词面重叠就够。");
    } else if ratio_family < 2.0 {
        println!("→ 两个粒度都发散：这批坑确无共享结构，「提炼成通则」素材不足");
    } else {
        println!("→ 见上表，按族构成定 Phase 1 的召回键");
    }
}

/// Phase 0 实验 2：机制层标签收敛性（H2）
#[test]
fn mechanism_label_convergence() {
    let entries = parse_anti_patterns(&corpus_text());
    let anns: Vec<&Annotation> = entries
        .iter()
        .map(|e| annotation_for(&e.symptom).expect("标注缺失"))
        .collect();

    let mut labels: Vec<&str> = anns.iter().map(|a| a.mechanism).collect();
    labels.sort_unstable();
    let uniq: Vec<&str> = {
        let mut u = labels.clone();
        u.dedup();
        u
    };

    println!("\n══════ Phase 0 实验 2：机制层标签收敛性 ══════");
    println!(
        "{} 条经验 → {} 个机制标签（比值 {:.2}）",
        entries.len(),
        uniq.len(),
        entries.len() as f32 / uniq.len() as f32
    );
    for l in &uniq {
        let members: Vec<String> = entries
            .iter()
            .zip(&anns)
            .filter(|(_, a)| a.mechanism == *l)
            .map(|(e, _)| e.symptom.chars().take(20).collect::<String>())
            .collect();
        println!("  {:<32} ← {} 条: {:?}", l, members.len(), members);
    }

    let mut domains: Vec<&str> = anns.iter().map(|a| a.domain).collect();
    domains.sort_unstable();
    domains.dedup();
    println!("\n领域分布：{:?}", domains);

    println!("\n──── 判定 ────");
    if uniq.len() <= 10 {
        println!("→ 收敛到 ≤10 类：Phase 1 可把 mechanism 作为召回主键");
    } else {
        println!("→ 标签发散：放弃 mechanism，退回纯 trigger 匹配（注入需更保守）");
    }
}

/// Phase 0 实验 1b：哈希 embedding 的噪声底 vs recall.rs:94 的 0.05 门槛
///
/// 这是本次实验最锐利的一条。理论：HashEmbedder 把 gram 映射到 256 维随机方向，
/// 两段 gram 不相交的文本，余弦服从均值 0、标准差 1/√256 = 0.0625 的分布。
/// 而召回门槛是 relevance > 0.05 = 0.8σ → **无关文本对也有约 21% 概率过门**。
/// 若实测吻合，说明该门槛在哈希模式下不构成过滤，反而会随机放行噪声。
#[test]
fn hash_noise_floor_vs_gate() {
    use yeli_core::anima::embedder::{cosine, create_embedder, Embedder, EmbedderKind};

    const GATE: f32 = 0.05; // recall.rs:94

    let entries = parse_anti_patterns(&corpus_text());
    let emb = create_embedder(EmbedderKind::Hash);
    let emb: &dyn Embedder = emb.as_ref();

    let entry_vecs: Vec<Vec<f32>> = entries
        .iter()
        .map(|e| emb.embed(&format!("{}\n{}", e.symptom, e.root_cause)))
        .collect();

    // 无关对：查询 i 的期望条目不是 j 时，(query_i, entry_j) 即无关
    let mut unrelated: Vec<f32> = Vec::new();
    let mut correct: Vec<f32> = Vec::new();
    for q in QUERIES {
        let expect = entries.iter().position(|e| e.symptom.contains(q.expects));
        let qv = emb.embed(q.text);
        for (j, ev) in entry_vecs.iter().enumerate() {
            let c = cosine(&qv, ev);
            if Some(j) == expect {
                correct.push(c);
            } else {
                unrelated.push(c);
            }
        }
    }

    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
    let pct = |v: &mut Vec<f32>, p: f32| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v[((v.len() as f32 - 1.0) * p) as usize]
    };
    let stddev = |v: &[f32]| {
        let m = mean(v);
        (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / v.len().max(1) as f32).sqrt()
    };
    let over = |v: &[f32]| v.iter().filter(|c| **c > GATE).count() as f32 / v.len().max(1) as f32;

    let (un_mean, un_std) = (mean(&unrelated), stddev(&unrelated));
    let un_p50 = pct(&mut unrelated.clone(), 0.50);
    let un_p90 = pct(&mut unrelated.clone(), 0.90);
    let un_max = pct(&mut unrelated.clone(), 1.0);
    let un_over = over(&unrelated);
    let co_mean = mean(&correct);
    let co_over = over(&correct);

    println!("\n══════ Phase 0 实验 1b：哈希噪声底 vs 0.05 门槛 ══════");
    println!(
        "理论：无关对 cos ~ N(0, 1/√256 = {:.4})\n",
        1.0 / (256f32).sqrt()
    );
    println!("{:<28} {:>10}", "指标", "实测");
    println!("{}", "─".repeat(40));
    println!("{:<28} {:>10.4}", "无关对 均值", un_mean);
    println!("{:<28} {:>10.4}", "无关对 标准差", un_std);
    println!("{:<28} {:>10.4}", "无关对 中位数", un_p50);
    println!("{:<28} {:>10.4}", "无关对 p90", un_p90);
    println!("{:<28} {:>10.4}", "无关对 最大值", un_max);
    println!(
        "{:<28} {:>10.2}%",
        format!("无关对 过 {} 门槛比例", GATE),
        un_over * 100.0
    );
    println!("{:<28} {:>10.4}", "正确对 均值", co_mean);
    println!(
        "{:<28} {:>10.2}%",
        format!("正确对 过 {} 门槛比例", GATE),
        co_over * 100.0
    );
    println!(
        "\n（无关对 {} 个样本，正确对 {} 个）",
        unrelated.len(),
        correct.len()
    );

    println!("\n──── 判定 ────");
    if un_over > 0.10 {
        println!(
            "→ 无关文本有 {:.0}% 过门：0.05 门槛在哈希模式下**不构成过滤**。",
            un_over * 100.0
        );
        println!("  经验通道**不得复用**该门槛，必须自带判据（结构化/关键词优先）。");
    } else {
        println!(
            "→ 门槛过滤有效（无关对过门率 {:.0}%），可复用。",
            un_over * 100.0
        );
    }
    if co_mean - un_mean < 0.10 {
        println!(
            "→ 正确对与无关对的均值差仅 {:.4}，判别力弱（接近随机排序）。",
            co_mean - un_mean
        );
    }
}

/// 实验方法论护栏：语料规模与随机基线
///
/// 本实验只有 {} 条候选，随机命中率 1/N 远高于当时的生产（`stream.rs` 当时是
/// `load_recent_active(200)` + `load_recent_archived(50)` = 250 条候选池）。
/// **上表的 recall@1 是乐观上界**——真实场景要在 250 条干扰项里抢 top-3。
///
/// ⚠️ **2026-09-23 更正（D14/A-9）**：该候选池**已不存在**——批 2 起三路召回统一走
/// ann 四路并集（`retrieval::retrieve`），`load_recent_active` / `load_recent_archived`
/// 已删除。本文中所有"生产候选池"字样指的是**2026-09-23 之前的历史实现**，
/// 保留原值是为了让实验结论仍可按当时的对照条件复算。
/// 这一条必须写进结论，否则会带着错误信心进 Phase 1。
#[test]
fn methodology_guard_chance_level() {
    let entries = parse_anti_patterns(&corpus_text());
    let n = entries.len();

    println!("\n══════ 实验方法论护栏 ══════");
    println!(
        "本实验候选池：{} 条 → 随机命中率 1/{} = {:.1}%",
        n,
        n,
        100.0 / n as f32
    );
    println!(
        "当时的生产候选池（2026-09-23 前的历史实现，现已废止）：\
         load_recent_active(200) + load_recent_archived(50) = 250 条 → 随机命中率 {:.1}%",
        100.0 / 250.0
    );
    println!(
        "\n⚠️ 本实验**未注入干扰记忆**：候选池即全部 {} 条经验本身。",
        n
    );
    println!("   因此上表 recall@1 是**乐观上界**，不可直接外推到生产。");
    println!("   要得到可信数字，须按生产规模注入 ~250 条真实分布干扰记忆后重跑。");
    println!("   在此之前，可靠的结论只有**相对比较**（同一池下各策略的差距），");
    println!("   以及**绝对失效**（某策略在换措辞档上接近 0）。");
}

// ══════════════════════════════════════════════════════════════
// 实验 5：生产规模候选池下的召回（补干扰项）
//
// 实验 1 的致命局限是候选池只有 18 条——而当时（2026-09-23 之前）stream.rs:2072-2096
// 的实际候选池是 `load_recent_active(200)` + `load_recent_archived(50)`
//（带 ×0.3 stability / ×0.5 importance 惩罚）= 250 条。本实验注入 250 条真实分布
// 干扰记忆，**复刻该历史实现**后重跑，回答「补了干扰项之后哪个策略还站得住」。
//
// ⚠️ **2026-09-23 更正（D14/A-9）**：此前本文自称"逐行复刻生产路径"——**该候选池
// 已不存在**（批 2 起三路统一走 `retrieval::retrieve` 的 ann 四路并集，
// `load_recent_active` / `load_recent_archived` 已删除）。故本实验复刻的是
// **2026-09-23 之前的历史实现**，其 AUC 绝对数不可再外推到当下的召回升堂；
// 保留下来的价值是"同一历史池下的策略相对比较"。裁决 §10-15 明确本轮**不**改为直调 `retrieve`。
// ══════════════════════════════════════════════════════════════

const DISTRACTOR_ANN: Annotation = Annotation {
    key: "__distractor__",
    mechanism: "__distractor__",
    tools: &[],
    patterns: &[],
    domain: "distractor",
};

/// 固定时间基准（秒）——保证实验确定性、不受运行时刻影响
const NOW: i64 = 1_760_000_000;
const DAY: i64 = 86_400;

/// 确定性伪随机（零新增依赖，R8.1.2）
fn prng(seed: u64) -> f32 {
    let mut x = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    (x % 10_000) as f32 / 10_000.0
}

/// 把 markdown 切成 ~target 字的段落（跳过代码围栏/标题/表格行）
fn chunk_markdown(src: &str, target: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code || t.is_empty() || t.starts_with('#') || t.starts_with('|') {
            continue;
        }
        let t = t.trim_start_matches(['-', '*', '>', ' ', '\t']).trim();
        if t.is_empty() {
            continue;
        }
        // 跳过无实义字符的行（纯符号/分隔线）
        if !t
            .chars()
            .any(|c| c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&c))
        {
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(t);
        if cur.chars().count() >= target {
            out.push(std::mem::take(&mut cur));
        }
    }
    if cur.chars().count() >= 100 {
        out.push(cur);
    }
    out
}

/// 从真实项目文档抽取段落作为干扰记忆（模拟生产里的普通记忆分布）
fn build_distractor_texts(target: usize) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in [".workbuddy/memory", "docs", "wiki", "wiki/fn"] {
        let d = root.join(dir);
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("md") {
                files.push(p);
            }
        }
    }
    files.sort();

    let mut texts: Vec<String> = Vec::new();
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        texts.extend(chunk_markdown(&src, 260));
        if texts.len() >= target * 3 {
            break;
        }
    }
    // 均匀取样而非截断——避免只用到字典序靠前的文件（分布偏斜）
    let step = (texts.len() / target.max(1)).max(1);
    texts.into_iter().step_by(step).take(target).collect()
}

#[allow(clippy::too_many_arguments)]
fn make_memory(
    id: &str,
    content: &str,
    emb: &dyn yeli_core::anima::embedder::Embedder,
    subject: &str,
    stability: f32,
    importance: f32,
    created_at: i64,
    last_accessed: i64,
    archived: bool,
) -> yeli_core::anima::model::Memory {
    use yeli_core::anima::model::{Memory, MemoryType};
    Memory {
        id: id.to_string(),
        content: content.to_string(),
        memory_type: MemoryType::Semantic,
        embedding: emb.embed(content),
        embedding_dim: 256,
        embedding_model: "hash".to_string(),
        valence: 0.0,
        arousal: 0.0,
        stability,
        importance,
        access_count: 0,
        created_at,
        last_accessed,
        source: "extracted".to_string(),
        tags: vec![],
        is_archived: archived,
        base_stability: Some(stability),
        fatigue_at_write: 0.0,
        fact_kind: "inferred".to_string(),
        confidence: 0.5,
        provenance: "[]".to_string(),
        supersedes_id: None,
        revision: 1,
        is_revoked: false,
        subject: subject.to_string(),
        relation_id: None,
        expires_at: None,
    }
}

/// 生产规模候选池下的召回对比 —— 复刻的是
/// **2026-09-23 之前的历史实现**（`stream.rs:2072-2096` 的
/// `load_recent_active(200) + load_recent_archived(50)`；该池已随批 2 废止，见实验 5 块头说明）。
#[test]
fn recall_under_production_pool() {
    use yeli_core::anima::embedder::{create_embedder, Embedder, EmbedderKind};
    use yeli_core::anima::model::Mood;

    const N_ACTIVE: usize = 200; // 历史实现 load_recent_active(200)（该函数已于 2026-09-23 删除）
    const N_ARCHIVED: usize = 50; // 历史实现 load_recent_archived(50)（同上）
    const SUBJECT: &str = "owner";

    let lessons = parse_anti_patterns(&corpus_text());
    let n_lessons = lessons.len();

    let emb = create_embedder(EmbedderKind::Hash);
    let emb: &dyn Embedder = emb.as_ref();

    let distractors = build_distractor_texts(N_ACTIVE + N_ARCHIVED);
    if distractors.len() < N_ACTIVE {
        println!(
            "\n⚠️ 干扰语料不足（{} 条），跳过生产池实验",
            distractors.len()
        );
        return;
    }

    // ── 构造池：18 经验 + 200 活跃干扰 + 50 归档干扰（带惩罚）──
    let mut pool: Vec<yeli_core::anima::model::Memory> = Vec::new();
    // 经验条目：高 importance、中等 stability、最近写入（生产里刚记下的教训）
    for (i, e) in lessons.iter().enumerate() {
        pool.push(make_memory(
            &format!("L{i}"),
            &format!("{}\n{}", e.symptom, e.root_cause),
            emb,
            SUBJECT,
            7.0,
            0.7,
            NOW - (i as i64) * DAY,
            NOW - (i as i64) * DAY / 2,
            false,
        ));
    }
    // 活跃干扰：stability/importance/时间都按真实分布铺开
    for i in 0..distractors.len().min(N_ACTIVE) {
        let r1 = prng(i as u64 + 1);
        let r2 = prng(i as u64 + 9_991);
        let r3 = prng(i as u64 + 77_777);
        pool.push(make_memory(
            &format!("A{i}"),
            &distractors[i],
            emb,
            SUBJECT,
            1.0 + r1 * 29.0,
            0.3 + r2 * 0.5,
            NOW - ((r3 * 90.0) as i64 + 1) * DAY,
            NOW - ((r1 * 30.0) as i64) * DAY,
            false,
        ));
    }
    // 归档干扰：复刻 stream.rs:2079-2086 的惩罚
    let n_arch = distractors.len() - N_ACTIVE;
    for i in 0..n_arch {
        let idx = N_ACTIVE + i;
        let r1 = prng(idx as u64 + 31_337);
        let r2 = prng(idx as u64 + 555_555);
        let mut m = make_memory(
            &format!("Z{i}"),
            &distractors[idx],
            emb,
            SUBJECT,
            1.0 + r1 * 20.0,
            0.3 + r2 * 0.5,
            NOW - ((r1 * 180.0) as i64 + 1) * DAY,
            NOW - ((r2 * 120.0) as i64) * DAY,
            true,
        );
        let base = m.base_stability.unwrap_or(m.stability);
        m.stability *= 0.3;
        m.base_stability = Some(base * 0.3);
        m.importance *= 0.5;
        pool.push(m);
    }

    let total = pool.len();
    // 结构化策略用的池视图（干扰项无 patterns）
    let pool_entries: Vec<RawEntry> = pool
        .iter()
        .map(|m| RawEntry {
            symptom: m.content.clone(),
            root_cause: String::new(),
        })
        .collect();
    let mut anns: Vec<&Annotation> = lessons
        .iter()
        .map(|e| annotation_for(&e.symptom).expect("标注缺失"))
        .collect();
    anns.resize(total, &DISTRACTOR_ANN);

    // ── 逐查询跑三条策略 ──
    let mut v1: Vec<Candidate> = Vec::new();
    let mut v2: Vec<Candidate> = Vec::new();
    let mut v3: Vec<Candidate> = Vec::new();
    let mut distractor_top1 = 0usize;

    for q in QUERIES {
        // S1：复刻生产路径 —— 克隆池（recall 会就地 reinforce）、emb.embed、
        //     五维打分、top_k=3、subject 过滤由 recall 内部做
        let mut mem = pool.clone();
        let q_emb = emb.embed(q.text);
        let recalled = yeli_core::anima::recall::recall(
            &mut mem,
            &q_emb,
            Mood {
                valence: 0.0,
                arousal: 0.0,
            },
            3,
            SUBJECT,
            // 本实验复刻的是 2026-09-23 之前的生产路径（召回侧无 superseded 降权），两个 1.0
            // （superseded_decay / 边④ 强化乘子）都只是冻结基线；生产由 `retrieval::retrieve` 解析。
            1.0,
            1.0,
        );
        let mut ranked: Vec<Candidate> = recalled
            .iter()
            .enumerate()
            .map(|(rank, r)| Candidate {
                idx: pool
                    .iter()
                    .position(|m| m.id == r.memory.id)
                    .unwrap_or(usize::MAX),
                // 用「未被返回」编码为负分，保证排在所有返回项之后
                score: (3 - rank) as f32,
            })
            .collect();
        // 未被召回的条目排在后面（保持稳定顺序）
        let seen: std::collections::HashSet<usize> = ranked.iter().map(|c| c.idx).collect();
        for i in 0..total {
            if !seen.contains(&i) {
                ranked.push(Candidate {
                    idx: i,
                    score: -1.0,
                });
            }
        }
        if ranked.first().map(|c| c.idx).unwrap_or(usize::MAX) >= n_lessons {
            distractor_top1 += 1;
        }
        v1.extend(ranked);

        let s2 = score_keyword(q.text, &pool_entries);
        let s3 = score_structural(q, &pool_entries, &anns);
        v2.extend(s2);
        v3.extend(s3);
    }

    let m1 = evaluate(&v1, QUERIES, &pool_entries, &anns);
    let m2 = evaluate(&v2, QUERIES, &pool_entries, &anns);
    let m3 = evaluate(&v3, QUERIES, &pool_entries, &anns);

    let row = |name: &str, v: &[Candidate]| {
        let a = evaluate_range(v, QUERIES, K_VERBATIM, &pool_entries, &anns);
        let b = evaluate_range(v, QUERIES, K_PARAPHRASE, &pool_entries, &anns);
        println!(
            "{:<34} {:>5.2} [{:.2},{:.2}] {:>5.2} [{:.2},{:.2}] {:>8.2}",
            name,
            a.recall_at_1,
            a.ci.0,
            a.ci.1,
            b.recall_at_1,
            b.ci.0,
            b.ci.1,
            evaluate(v, QUERIES, &pool_entries, &anns).recall_at_3
        );
    };

    println!("\n══════ Phase 0 实验 5：生产规模候选池下的召回 ══════");
    println!(
        "候选池：{} 条 = {} 条经验 + {} 条活跃干扰 + {} 条归档干扰（带 ×0.3/×0.5 惩罚）",
        total,
        n_lessons,
        N_ACTIVE.min(distractors.len()),
        n_arch
    );
    println!("干扰来源：.workbuddy/memory + docs + wiki 的真实中文段落，按 260 字切段均匀取样");
    println!("随机命中率 1/{} = {:.2}%\n", total, 100.0 / total as f32);
    println!(
        "{:<34} {:>17} {:>17} {:>8}",
        "策略", "照抄症状 recall@1", "换个说法 recall@1", "recall@3"
    );
    println!("{}", "─".repeat(82));
    row("S1 向量（复刻 stream.rs 路径）", &v1);
    row("S2 关键词（字符 bigram）", &v2);
    row("S3 结构化（patterns+tools）", &v3);

    println!(
        "\nS1 首位的召回结果落在干扰记忆上的查询：{}/{}（{:.0}%）",
        distractor_top1,
        QUERIES.len(),
        100.0 * distractor_top1 as f32 / QUERIES.len() as f32
    );

    println!("\n──── 判定 ────");
    let s1p = evaluate_range(&v1, QUERIES, K_PARAPHRASE, &pool_entries, &anns);
    let s2p = evaluate_range(&v2, QUERIES, K_PARAPHRASE, &pool_entries, &anns);
    let s3p = evaluate_range(&v3, QUERIES, K_PARAPHRASE, &pool_entries, &anns);
    println!(
        "生产池下换措辞档：S1={:.2} S2={:.2} S3={:.2}",
        s1p.recall_at_1, s2p.recall_at_1, s3p.recall_at_1
    );
    if s1p.recall_at_1 < 0.3 && (s2p.recall_at_1 >= 0.5 || s3p.recall_at_1 >= 0.5) {
        println!("→ 补干扰项后结论不变：向量不可用，结构化/关键词仍站得住");
    } else if s1p.recall_at_1 < 0.3 {
        println!("→ 全部策略在真实池下都 <0.3 —— **被动注入形态可能不成立**，");
        println!("  应转「主动查询」形态（agent 在连续失败时主动调 lesson_search）");
    } else {
        println!("→ 补干扰项后向量仍可用，需重新评估（与实验 1 结论冲突，以本表为准）");
    }
    let _ = (m1, m2, m3);
}
