// 机制标注表（Phase 0 召回实验的输入）。第一百零九批从 `lesson_phase0.rs` 整块搬出：那边是
// >800 行的登记文件，尺寸棘轮只许往回转，而 `docs/rules/` 每加一条反模式，这里就必须多一条标注
// （`corpus_parses_and_annotations_cover_all` 缺标注即 panic，且只点第一条、下游 4 条同因失败 ⇒
//  补标注要逐条核对整个语料）。数据本身一字未改，只加了 `pub(crate)` 可见性。
// `domain` 新增两个取值：`gate` = 写门禁脚本自己的坑，`tooling` = shell/工具链把改动弄坏的坑；
// 原有的 frontend/rust/tauri 是产品代码的坑 —— 召回按 mechanism 走，domain 目前只做分布展示。
pub(crate) struct Annotation {
    /// 标题唯一子串（匹配用）
    pub(crate) key: &'static str,
    /// 机制层标签——召回的安全键。按「机制」而非「症状」命名，防负迁移。
    pub(crate) mechanism: &'static str,
    /// 涉及的工具名（结构化召回的第一路信号）
    pub(crate) tools: &'static [&'static str],
    /// 报错/症状里的可匹配片段（结构化召回的第二路信号）
    pub(crate) patterns: &'static [&'static str],
    /// 领域：frontend / rust / tauri
    pub(crate) domain: &'static str,
}

pub(crate) const ANNOTATIONS: &[Annotation] = &[
    Annotation {
        key: "PIXI `destroy()`",
        mechanism: "webgl-context-lifecycle",
        tools: &[],
        patterns: &["toDataURL", "canvas", "空画布", "截帧", "二次"],
        domain: "frontend",
    },
    Annotation {
        key: "并发无世代守卫",
        mechanism: "async-generation-token",
        tools: &[],
        patterns: &["loadModel", "并发", "显存", "残留", "孤儿"],
        domain: "frontend",
    },
    Annotation {
        key: "换装失败后",
        mechanism: "state-machine-no-recovery",
        tools: &[],
        patterns: &["modelState", "error", "黑屏", "刷新", "换装"],
        domain: "frontend",
    },
    Annotation {
        key: "assetProtocol.scope",
        mechanism: "glob-semantics",
        tools: &[],
        patterns: &["assetProtocol", "scope", "403", "加载失败", "glob"],
        domain: "tauri",
    },
    Annotation {
        key: "useWindowManager",
        mechanism: "promise-never-resolves",
        tools: &[],
        patterns: &["Promise", "resolve", "点击", "无反应", "静默"],
        domain: "frontend",
    },
    Annotation {
        key: "懒 key 会炸模板",
        mechanism: "lazy-reactive-key",
        tools: &[],
        patterns: &["reactive", "undefined", "白屏", "TypeError", "模板"],
        domain: "frontend",
    },
    Annotation {
        key: "透明窗口 + `visible: false`",
        mechanism: "tauri-window-visibility",
        tools: &[],
        patterns: &["visible", "show", "不显示", "窗口", "透明"],
        domain: "tauri",
    },
    Annotation {
        key: "模块级状态在每个窗口",
        mechanism: "per-window-module-state",
        tools: &[],
        patterns: &["多窗口", "模块级", "初始化", "静默", "return"],
        domain: "frontend",
    },
    Annotation {
        key: "`watch()` 无条件覆盖",
        mechanism: "watch-overwrite",
        tools: &[],
        patterns: &["watch", "覆盖", "已保存", "编辑", "表单"],
        domain: "frontend",
    },
    Annotation {
        key: "配置多 key 写入",
        mechanism: "config-key-drift",
        tools: &[],
        patterns: &["activeId", "配置", "重启", "丢失", "关联"],
        domain: "rust",
    },
    Annotation {
        key: "保存操作执行后无条件切回",
        mechanism: "ui-state-no-feedback",
        tools: &[],
        patterns: &["保存", "编辑", "退出", "无反馈", "列表"],
        domain: "frontend",
    },
    Annotation {
        key: "透明窗口首次显示时白闪",
        mechanism: "tauri-window-visibility",
        tools: &[],
        patterns: &["白闪", "显示", "透明窗口", "首帧"],
        domain: "tauri",
    },
    Annotation {
        key: "不会影响 serde",
        mechanism: "serde-vs-ts-attr",
        tools: &[],
        patterns: &[
            "unknown variant",
            "反序列化",
            "IPC",
            "camelCase",
            "ts(export",
        ],
        domain: "rust",
    },
    Annotation {
        key: "0xC0000139",
        mechanism: "windows-manifest",
        tools: &[],
        patterns: &["0xC0000139", "测试", "崩溃", "manifest", "comctl32"],
        domain: "rust",
    },
    Annotation {
        key: "裸名 = `ConfigManager<Wry>`",
        mechanism: "rust-generic-default-param",
        tools: &[],
        patterns: &["state() called before manage", "panic", "mock", "泛型"],
        domain: "rust",
    },
    Annotation {
        key: "mock e2e 事件收集",
        mechanism: "async-test-event-collection",
        tools: &[],
        patterns: &["事件", "drain", "超时", "mock e2e", "select!"],
        domain: "rust",
    },
    Annotation {
        key: "安全门静默消失",
        mechanism: "config-degradation-fail-open",
        tools: &[],
        patterns: &["unwrap_or", "降级", "confirmWrites", "fail-open", "安全侧"],
        domain: "rust",
    },
    Annotation {
        key: "一个错误码表达两种语义",
        mechanism: "error-code-overloading",
        tools: &[],
        patterns: &["CONFIG_ERROR", "横幅", "误报", "错误码", "降级"],
        domain: "frontend",
    },
    // 2026-09-20 CLAUDE.md 新增条目（桌宠/设置页模型完全不可见）—— 语料漂移的真实
    // 受害者：它一缺标注就 panic，而这发生在 `corpus_parses_and_annotations_cover_all`
    // 的**首个**断言上，后续条目全被掩盖（下游 4 条测试同因失败）。故补标注时必须逐条
    // 核对整个语料，不能只补报错的那一条。
    Annotation {
        key: "Live2D Cubism Core SDK 动态注入晚于",
        mechanism: "runtime-injection-vs-module-eval",
        tools: &[],
        patterns: &[
            "Live2DCubismCore",
            "Could not find Cubism 4 runtime",
            "cubism4",
            "剪影",
            "空白",
        ],
        domain: "frontend",
    },
    // ── 第一百零九批：`docs/rules/node-gate-scripts.md` 的 14 条（与每条 `### ❌` 一一对应）──
    // mechanism 是复用的：两条"下限/上限是估的"共用 unmeasured-threshold，两条"量了个子集就
    // 宣布全集"共用 verification-scope-mismatch —— 按机制而非症状命名，这一层才有族结构可收敛。
    Annotation {
        key: "共享采集器写进",
        mechanism: "gate-file-double-execution",
        tools: &["node --test"],
        patterns: &[".test.mjs", "import", "总数", "跑两遍", "lib-"],
        domain: "gate",
    },
    Annotation {
        key: "用\"总条数下限\"当采集面守卫",
        mechanism: "verification-scope-mismatch",
        tools: &["git ls-files"],
        patterns: &["整类", "0 命中", "下限", "path.sep", "分隔符"],
        domain: "gate",
    },
    Annotation {
        key: "给\"只会单向变化的量\"配一个带余量的上限",
        mechanism: "unmeasured-threshold",
        tools: &["git ls-files"],
        patterns: &["上限", "余量", "excluded", "零余量", "候选面"],
        domain: "gate",
    },
    Annotation {
        key: "面下限写得比当前实测值高",
        mechanism: "unmeasured-threshold",
        tools: &["node --test"],
        patterns: &["变异", "绊倒", "采集退化", "基线", "通过"],
        domain: "gate",
    },
    Annotation {
        key: "拿\"总和守恒\"的恒等式当判据",
        mechanism: "tautological-check",
        tools: &["git ls-files"],
        patterns: &["恒等式", "守恒", "trackedFace", "按构造成立", "scanned"],
        domain: "gate",
    },
    Annotation {
        key: "豁免/出处登记表按行号记",
        mechanism: "line-keyed-registry",
        tools: &["node --test"],
        patterns: &["行号", "僵尸", "豁免", "DISPOSALS", "登记表"],
        domain: "gate",
    },
    Annotation {
        key: "判据串出现在自己的注释或头注里",
        mechanism: "self-satisfying-needle",
        tools: &["node --test"],
        patterns: &["注释", "头注", "stripComments", "喂绿", "掩码"],
        domain: "gate",
    },
    Annotation {
        key: "变异脚本把 CRLF 归一成 LF 再写回",
        mechanism: "eol-writeback-corruption",
        tools: &["git show"],
        patterns: &["CRLF", "LF", "还原", "sha256", "split"],
        domain: "gate",
    },
    Annotation {
        key: "合成树里种了桩文件却没",
        mechanism: "untracked-fixture-invisible",
        tools: &["git add"],
        patterns: &["git ls-files", "合成树", "隐形", "种了", "未跟踪"],
        domain: "gate",
    },
    Annotation {
        key: "前置不满足就",
        mechanism: "skip-reported-as-pass",
        tools: &["node:test"],
        patterns: &["return", "skip", "静默", "前置", "通过"],
        domain: "gate",
    },
    Annotation {
        key: "解析测试输出时把汇总头当成一条红",
        mechanism: "output-parser-miscount",
        tools: &["node:test"],
        patterns: &["failing tests", "汇总", "解析器", "多报", "红集合"],
        domain: "gate",
    },
    Annotation {
        key: "含中文/反引号的补丁写成",
        mechanism: "shell-quoting-mangling",
        tools: &["bash", "powershell"],
        patterns: &["反引号", "parse error", "BOM", "中文", "ANSI"],
        domain: "tooling",
    },
    Annotation {
        key: "之后写\"全仓只有",
        mechanism: "verification-scope-mismatch",
        tools: &["grep"],
        patterns: &["截断", "head", "全集", "共", "眼数"],
        domain: "gate",
    },
    Annotation {
        key: "造不出会红的用例时",
        mechanism: "decorative-assertion",
        tools: &["node --test"],
        patterns: &["凑数", "恒真", "没牙", "未覆盖", "绿"],
        domain: "gate",
    },
    Annotation {
        key: "整仓格式化",
        mechanism: "command-blast-radius-exceeds-changeset",
        tools: &["cargo fmt", "rustfmt"],
        patterns: &[
            "cargo fmt",
            "--all",
            "--edition",
            "E0670",
            "退出码",
            "未提交",
        ],
        domain: "tooling",
    },
    Annotation {
        key: "assertions_on_constants",
        mechanism: "lint-output-read-as-defect",
        tools: &["cargo clippy"],
        patterns: &["constant value", "clippy", "断言", "守卫", "删"],
        domain: "tooling",
    },
    // 2026-11-02 收口批补登记：47fdfae（批 261–265）在 docs/rules/node-gate-scripts.md 加了
    // 这条 `### ❌` 却漏配标注——批协议要求改 docs/rules/** 必须同步本表，这 5 格红是**已提交
    // 批次遗留的协议漏检**，非本批语料漂移。此处补齐。
    Annotation {
        key: "用 `skip` 当逃生门",
        mechanism: "vacuous-skip-masks-broken-channel",
        tools: &["node --test"],
        patterns: &["skip", "恒成立", "取数通道", "bsdtar", "tape0"],
        domain: "gate",
    },
];
