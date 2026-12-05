// 锚：配置键契约（评审 §7.34 / §7.35）—— 前端写/读的配置 key、兜底值、滑杆区间 ↔ Rust 侧真实读取点
//
// 为什么值得单独一条：配置键是**跨端字符串**，值又是**跨端手抄的数字**。`ConfigManager::get`
// 走的是扁平 map（config.rs:308 `self.store.get(key)`），既没有 schema 也不校验键名 ⇒
// 键名拼错不会报错，只会：写侧存下一个没人读的死键、读侧永远 `unwrap_or` 兜底。
// 表现是"设置页改了没反应"，而不是崩溃 —— 这类缺陷没有任何编译期或运行期信号。
//
// 三条判据：
//   C2 名字存在性：前端用的每个字面量 key，必须能在 src-tauri 的读/写点里找到同名 key；
//   C3 数值契约：设置项的 `fallback` 必须等于 Rust 生效默认（`unwrap_or(字面量)`，
//      或 `unwrap_or(d.field)` 时取 `impl Default` 里那个字面量）；且 UI 的
//      [min,max] 必须落在 Rust 的 clamp/max/min 窗口内 —— 滑杆能拖到后端会压掉的区间
//      等于UI 在说谎（实测抓到 1 处，见 §7.34）；
//      2026-09-26 起判定的输入面从"表驱动 fallback"扩到**批量读的索引兜底**
//      `cfg['a.b'] as boolean | null ?? false` 与**直接读的兜底** `get<boolean>('a.b') ?? false`
//      （§7.35）：布尔和字符串默认同样可比，实测判定项 8 → 24。判不了的（Rust 走 helper
//      闭包、UI 写成三目链、纯前端键）必须逐条登记 + 写清人工核对的证据，新增即红 ——
//      不许静默当成"契约已符合"；
//   C1 采集器活性 + 夹具：两侧解析器各自的正例（多行链式调用、`::<T>` turbofish、
//      `.map(|v| …).unwrap_or(…)` 中间形态、键名住在常量里、**键名经本地包装函数透传**
//      `saveWithRollback('k', v, ref)` → `saveAgentTools(key,val)` → `configSet(key,val)`）
//      必须由不吃仓库数据的夹具钉住。包装这一型 §7.37 才补上：写点 33 → 47，
//      在此之前"用包装写一个拼错的键"连 C2 都不会红（C2 根本不知道它被写过）。
//   ⚠️ 采集的**准入**规则（§7.38）：`x.get('a.b')` / `x.set('a.b', v)` 只在 `x` 能被本文件
//      证明是配置 API（`useRustConfig()` 本体，或 `const rc = useRustConfig()` 这种同文件声明）
//      时才进账——`map.get('a.b.c')` 与它语法完全一样，实测本仓有 ~40 个 Map/缓存/渲染索引
//      这类站点，此前"没造假键"只是因为它们恰好传变量。收紧后实测计数一字不变
//      （131 / 61 / read 52 / write 47）⇒ 这是**行为中性**的收紧，靠夹具与四条突变自证。

// 解析器住在 `scripts/config-contract.mjs`（非 .test.mjs ⇒ 不被 node --test 当锚跑），
// 因为 `settings-gates.test.mjs` 也要用同一份 Rust 键集合：两边各写一份必然漂移。
import test from 'node:test'
import assert from 'node:assert/strict'
import { collectDefaultLiterals, feSources, parseRustConfigKeys, parseSensitivePrefixes, parseTsConfigKeys, relOf, rustSources, stripComments } from './config-contract.mjs'

// ───────── 夹具 ─────────

test('夹具：两侧解析器各自形态都要有正例，且注释/别的字符串不造键', () => {
  const rs = [
    'impl Foo {',
    '  fn a(cm: &ConfigManager) -> i64 {',
    '    cm.get::<i64>("perception.care.llm.min_interval_secs")',
    '      .unwrap_or(d.min_interval_secs)',
    '      .max(1)',
    '  }',
    '  fn b(cfg: &ConfigManager) {',
    '    let x = cfg.get::<u64>("perception.activity.idle_pause_secs").unwrap_or(120).clamp(30, 3600);',
    '    cfg.set_raw("perception.screen.enabled", json!(true));',
    '    let mode = cfg.get::<String>("perception.foreground_window.title_mode").unwrap_or_else(|| "app_only".into());',
    '    let dyn = cfg.get::<String>("a2a.bind").unwrap_or_else(|| format!("{}:0", DEFAULT_BIND));',
    '    // 注释里提到 "fake.in-comment" 不该算键',
    '    log("not a config call: %s", "unrelated.string");',
    // 数组默认：`vec!["a", "b"]` 要被当成可比默认（对撞前端 `?? ['a', 'b']`）
    '    let arr = cfg.get::<Vec<String>>("array.default.key").unwrap_or_else(|| vec!["bubble".to_string(), "float".to_string()]);',
    '  }',
    '  fn load(cfg: &ConfigManager) -> Cfg {',
    '    let b = |k: &str| cfg.get::<bool>(k).unwrap_or_default();',
    '    Cfg { on: b("im.qq.enabled"), other: b("im.qq.sandbox"), raw: cfg.get::<bool>("im.qq.raw").unwrap_or(false) }',
    '  }',
    // 键住在 `const NAME: &str = "a.b"` 里（定义在**另一个文件**，见 rsDefs）
    '  fn c(cfg: &ConfigManager) {',
    '    let byConst = cfg.get::<u64>(CFG_MEDIA).unwrap_or(50);',
    '    let viaHelper = b(K_HELPER);',
    '    let amb = cfg.get::<bool>(DUP).unwrap_or(false);',
    '    let unknown = cfg.get::<bool>(NOT_A_KEY_CONST).unwrap_or(false);',
    '    let lower = cfg.get::<bool>(k_local).unwrap_or(false);',
    '  }',
    '  const DUP: &str = "two.key";',
    '}',
    'impl Default for GateCfg { fn default() -> Self { Self { min_interval_secs: 300, other: 7, } } }',
  ].join('\n')
  const rsDefs = [
    'pub const CFG_MEDIA: &str = "media.usage.limit";',
    'pub const K_HELPER: &str = "im.qq.helpped";',
    'pub const DUP: &str = "one.key";',
    'pub const SKILLS_LIST_KEY: &str = "skills.list";',
  ].join('\n')
  const srcs = [{ src: rs, f: 'src-tauri/crates/x/mod.rs' }, { src: rsDefs, f: 'src-tauri/crates/y/keys.rs' }]
  const k = parseRustConfigKeys(srcs)
  assert.ok(k.has('perception.care.llm.min_interval_secs'), '多行链式 + turbofish 必须认')
  const mi = k.get('perception.care.llm.min_interval_secs')
  assert.equal(mi.defField, 'min_interval_secs', 'unwrap_or(d.field) ⇒ 记字段名')
  assert.equal(mi.lo, 1, '.max(1) ⇒ 下界 1')
  const idle = k.get('perception.activity.idle_pause_secs')
  assert.deepEqual([idle.def, idle.lo, idle.hi], [120, 30, 3600], '单行 unwrap_or + clamp 全采到')
  assert.equal(k.get('perception.screen.enabled').writes, 1, 'set_raw 记写点')
  assert.equal(k.get('im.qq.enabled').reads, 1, 'helper 闭包 `b("im.qq.enabled")` 也是读点（第一版整批漏采过）')
  assert.equal(k.get('im.qq.sandbox').reads, 1)
  assert.equal(k.get('im.qq.enabled').def, null, 'helper 形态不携带默认值 ⇒ 留给 C3 的"无可解析默认"分支')
  assert.equal(k.get('im.qq.raw').def, false, '同文件里两种形态并存')
  assert.equal(k.get('perception.foreground_window.title_mode').def, 'app_only', '闭包里的字面量默认 `unwrap_or_else(|| "x".into())` 必须解析成 "x"')
  assert.ok(!k.get('a2a.bind').def && !k.get('a2a.bind').defField, '`unwrap_or_else(|| format!(…))` 不是可比默认 ⇒ 两者都留空（C3 会把它登记成"判不了"，不会当"契约已符合"）')
  assert.ok(!k.has('fake.in-comment'), '注释里的字符串不算键')
  assert.deepEqual(k.get('array.default.key').def, ['bubble', 'float'], '`unwrap_or_else(|| vec!["a".to_string(), …])` ⇒ 数组默认必须解析成字符串数组（否则 Vec 型键只能靠 unwrap_or_default 绕过 C3，历史上就这么绕过一次）')
  assert.equal(k.get('array.default.key').defField, null, '`vec!` 不得被字段分支当成标识符')
  // 常量键（§7.40）：定义在另一个文件也要解出来，且链上的默认值一起记
  const byc = k.get('media.usage.limit')
  assert.deepEqual([byc?.reads, byc?.def, byc?.fromConst], [1, 50, 1], '`cfg.get::<u64>(CFG_MEDIA).unwrap_or(50)` ⇒ 跨文件常量 + 链式默认都要在账上')
  assert.equal(k.get('im.qq.helpped')?.reads, 1, 'helper 调用位传常量 `b(K_HELPER)` 同样是读点')
  assert.ok(!k.has('one.key') && !k.has('two.key'), '`DUP` 在两个文件里指两个不同键 ⇒ 冲突不猜，两边都不进账（宁可漏采也不造假事实）')
  assert.ok(!k.has('NOT_A_KEY_CONST') && !k.has('skills.list'), '常量名不在点分常量表里 ⇒ 不解析；`SKILLS_LIST_KEY` 自己没被当键名收进来')
  assert.ok(!k.has('k_local'), '小写标识符（`cm.get(k)`，helper 的参数）不是键 ⇒ 放宽就会把参数当键')
  assert.ok(!k.has('unrelated.string'), '非配置调用的字符串参数不算键（log(...) 不在函数白名单里）')
  assert.equal(collectDefaultLiterals(srcs).get('GateCfg.min_interval_secs'), 300, 'impl Default 字面量表')
  assert.equal(collectDefaultLiterals(srcs).get('GateCfg.other'), 7)

  const ts = [
    "export function g() { return configGet<number>('workspace.path') }",
    "const ITEMS = [{ key: 'perception.care.max_proactive_per_day', min: 0, max: 50, step: 1, fallback: 8 }]",
    "const S = { key: 'chat.mode', value: 'x' }",
    "// key: 'in.comment' 不该算",
    "export function w(cfg) { useRustConfig().set('only.written.key', 1); useRustConfig().get<boolean>('read.by.cm.key') }",
    // E 形态（§7.37）：键经**本地透传包装函数**写下去，最深两跳（外层连 configSet 的字面量都摸不到）
    "async function oneStep(key, v) { await useRustConfig().set(key, v); return true }",
    "function twoStep(key, v, r) { void oneStep(key, v).then((ok) => { if (!ok) r.value = 0 }) }",
    "twoStep('wrapped.via.two', true, refA); oneStep('wrapped.via.one', 2)",
    // 反例：`x.set(id, …)` 长得一模一样，但 receiver 是 Map ⇒ 认不出 receiver 就会造出假键
    "const timers = new Map(); function dropTimer(id) { timers.set(id, 1) } dropTimer('not.via.map', 2)",
    // 反例（A 型同一条规则）：`map.set('a.b.c', v)` 与 `rc.set('a.b.c', v)` 语法不可分辨
    "timers.set('not.via.map.direct', 1); new Map().get('also.not.a.key')",
    // C/D 形态（§7.35）：批量读数组 + 结果索引兜底 + 键名住在常量里
    "const ENABLED_KEY = 'perception.care.enabled'",
    "async function load(rc) {",
    "  const cfg = await rc.getBatch([ENABLED_KEY, 'tools.confirmWrites', 'theme', ...ITEMS.map((i) => i.key)])",
    "  careOn.value = (cfg[ENABLED_KEY] as boolean | null) ?? false",
    "  confirmOn.value = (cfg['tools.confirmWrites'] as boolean | null) ?? false",
    "  const tm = cfg['perception.foreground_window.title_mode']",
    "  ping.value = cfg[RUNTIME_ONLY] as string | null ?? ''",
    "  const chans = (cfg['array.default.key'] as string[] | null) ?? ['bubble', 'float']",
    "}",
  ].join('\n')
  const t = parseTsConfigKeys([{ src: ts, f: 'src/views/x.ts' }])
  assert.deepEqual([...t.keys()].sort(), ['array.default.key', 'chat.mode', 'only.written.key', 'perception.care.enabled',
    'perception.care.max_proactive_per_day', 'perception.foreground_window.title_mode', 'read.by.cm.key', 'tools.confirmWrites', 'workspace.path',
    'wrapped.via.one', 'wrapped.via.two'],
    '注释里的键不算；`x.get(` / `x.set(` 形态要能分辨读与写；常量键/批量数组/索引读点都要认，而 `...EXPR` 与不在常量表里的标识符不得造键')
  assert.ok(!t.has('not.via.map'), 'Map 的 `x.set(id, …)` 形状与配置写点一模一样 ⇒ 只认**本文件里能证明是配置 API 的 receiver**；认不出 receiver 就凭空造键')
  assert.ok(!t.has('not.via.map.direct') && !t.has('also.not.a.key'),
    'A 型走同一条 receiver 规则：`map.set("a.b.c", v)` / `new Map().get("a.b")` 不得进账（§7.37 实测本仓有 ~40 个这种站点）')
  assert.equal(t.get('wrapped.via.one')[0].kind, 'write', '一跳包装（oneStep → configSet）记为写点')
  assert.equal(t.get('wrapped.via.two')[0].kind, 'write', '两跳包装（twoStep → oneStep → configSet）也要记到 ⇒ 透传要迭代到不动点')
  assert.ok(!t.has('theme'), '不带点的键**故意**不采：`.get("id")` 绝大多数是 Map/JSON 取值，放宽会灌进假键（代价：真键 theme 落在范围外，已记在 C1 注释里）')
  assert.deepEqual(t.get('perception.care.max_proactive_per_day')[0].nums, { min: 0, max: 50, step: 1, fallback: 8 })
  assert.equal(t.get('workspace.path')[0].nums, null, '直接调用没有区间信息')
  assert.equal(t.get('workspace.path')[0].kind, 'read')
  assert.equal(t.get('only.written.key')[0].kind, 'write')
  assert.ok(t.get('perception.care.enabled').some((e) => e.kind === 'batchKey'), '常量名出现在 getBatch 数组里 ⇒ 记为读点')
  assert.deepEqual(t.get('tools.confirmWrites').find((e) => e.kind === 'index').nums, { fallback: false }, '索引读的 `?? false` 就是 UI 抄的后端默认')
  assert.ok(t.get('perception.foreground_window.title_mode').find((e) => e.kind === 'index').nums === null, '没有 `??` 的索引读 ⇒ nums 留空，由 C3 的未登记即红接手')
  assert.deepEqual(t.get('array.default.key').find((e) => e.kind === 'index').nums, { fallback: ['bubble', 'float'] }, '索引读的 `?? [字符串数组]` 就是 UI 抄的数组默认 ⇒ 要能与 Rust 的 vec![…] 对撞，而不是掉进"取不到兜底"')

  // 单引号在 Rust 与 TS 里含义不同：Rust 的 `'a` 是生命周期，按字符串扫会一路找到行尾之外
  const rustQuotes = 'fn f<\'a>(s: &\'a str, brace: char) { let c = \'{\'; g("k//l", s); } // 尾注释'
  assert.equal(stripComments(rustQuotes).replace(/\s+/g, ' ').trim(),
    'fn f<\'a>(s: &\'a str, brace: char) { let c = \'{\'; g("k//l", s); }',
    'Rust 模式：生命周期与字符字面量不得被当字符串；字符串里的 // 不得被当注释；行尾注释要剥')
  assert.equal(stripComments("const u = 'a//b'; // cmt", true).trim(), "const u = 'a//b';",
    'TS 模式：单引号字符串里的 // 不得被当注释')

  // 敏感前缀表：真实仓库里有两张长得一样的表，且第二张就在**引用**第一张的那个文件中
  const sensSrcs = [{ src: [
    'use crate::config::{ConfigManager, SENSITIVE_KEY_PREFIXES};',
    'pub const SENSITIVE_KEY_PREFIXES: &[&str] = &["a.secret", /* 块注释 */ "b.token"];',
    'pub const AGENT_WRITABLE_EXACT_KEYS: &[&str] = &["c.not.secret"];',
  ].join('\n'), f: 'src-tauri/crates/x/mod.rs' }]
  assert.deepEqual(parseSensitivePrefixes(sensSrcs).map((p) => p.prefix), ['a.secret', 'b.token'],
    '只认 `const NAME :` 那条**定义**：`use` 树里的引用会把名字带进别的文件，按"出现过"去找等号就会一路撞到下一张表（实测假阳性把 agent 可写白名单读成掩码表）')
  assert.deepEqual(parseSensitivePrefixes([{ src: '// const SENSITIVE_KEY_PREFIXES: &[&str] = &["dead.key"];', f: 'src-tauri/c/y.rs' }]), [],
    '整张表被注释掉 ⇒ 不得复活')
})

// ───────── 真实仓库 ─────────

// 两侧源由 config-contract.mjs 统一读盘（带缓存）：解析退化会红在 C1 的地板上，而不是静默少采

const rustKeys = parseRustConfigKeys(rustSources())
const tsKeys = parseTsConfigKeys(feSources())
const defaultLiterals = collectDefaultLiterals(rustSources())

test('C1 采集器是活的：两侧键数量符合实测基线（掉了就是解析退化，不是契约变好）', () => {
  // 实测（2026-09-26）：Rust 侧 140 个键 / 前端 61 个字面量键 / impl Default 字面量 30 条。
  // Rust 那 140 里有 **9 个键、24 个调用点**是靠 `const NAME: &str = "a.b"` 传进去的
  // （§7.40）：这一型以前整批不在账上，"Rust 有没有人读这个键"对它们是瞎的。
  // 前端按形态再各给一条地板（实测 read 52 / write 47 / field 12 / batchKey 18 / index 18）——
  // 只看总键数不够：新形态整批漏采时总数可能反而上升（§7.35 就栽过一次）。
  // write 从 33 → 47 是 §7.37 补的**本地透传包装**（`saveWithRollback` → `saveAgentTools` →
  // `configSet`）：这 14 个写点以前完全看不见，写错键名连 C2 都不会红。
  // 地板取 ~八五折。⚠️ 别加"文件里出现 ConfigManager"这类预筛：实测静默少采 8 个键。
  const n = (kind) => [...tsKeys.values()].flat().filter((e) => e.kind === kind).reduce((s, e) => s + e.sites.length, 0)
  const c = (f) => [...rustKeys.values()].reduce((s, r) => s + f(r), 0)
  // 2026-12-04：阶段二删码后 persona / dream / rhythm / archive 配置键随模块下线，Rust 侧 140 → 106（地板 118 → 90，仍取约八五折）。
  assert.ok(rustKeys.size >= 90, `Rust 侧配置键只读到 ${rustKeys.size}（实测 106）`)
  assert.ok(c((r) => r.fromConst) >= 20, `常量键调用点只采到 ${c((r) => r.fromConst)}（实测 24 个站点、9 个键）⇒ \`cm.get(SKILLS_LIST_KEY)\` 这一型又看不见了`)
  assert.ok([...rustKeys.values()].filter((r) => r.fromConst).length >= 7, `常量解析覆盖的键只剩 ${[...rustKeys.values()].filter((r) => r.fromConst).length} 个（实测 9）⇒ 多半是跨文件定义那条断了（常量在 skill_tool.rs、用在 skill_evolution.rs）`)
  assert.ok(tsKeys.size >= 52, `TS 侧配置键只读到 ${tsKeys.size}（实测 61）`)
  // impl Default 字面量 30 → 22（2026-12-04：PersonaConfig/RhythmConfig/DreamConfig 等 Default 随模块下线），地板 25 → 18
  assert.ok(defaultLiterals.size >= 18, `impl Default 字面量只读到 ${defaultLiterals.size}（实测 22）`)
  assert.ok(n('read') >= 44, `直接读点只采到 ${n('read')}（实测 52）`)
  assert.ok(n('write') >= 40, `写点只采到 ${n('write')}（实测 47，含 14 个经本地包装函数的）⇒ 透传解析退化了`)
  assert.ok(n('field') >= 10, `表驱动 key: 字段只采到 ${n('field')}（实测 12）`)
  assert.ok(n('batchKey') >= 15, `getBatch 数组里的键只采到 ${n('batchKey')}（实测 18）`)
  assert.ok(n('index') >= 15, `批量结果索引读点只采到 ${n('index')}（实测 18）`)
})

/** 前端用了、Rust 侧没有任何读/写点的键。每条都必须写清去向（动态键调用点、或确实待接）。 */
const KEYS_UNMATCHED = [
  // 实测当前为空。留这条登记表的意义是：将来加开关忘了接线，红的是这里而不是用户的投诉。
]

/** 算"有人读"的三种形态：直接读、批量读数组、批量结果索引 */
const READ_KINDS = new Set(['read', 'batchKey', 'index'])

test('C2 前端用的键必须有人读：Rust 读点或前端读点，二者皆无 = 设了没人读的死控件', () => {
  const missing = []
  for (const key of [...tsKeys.keys()].sort()) {
    const rk = rustKeys.get(key)
    const rustRead = !!rk && rk.reads > 0
    const tsRead = tsKeys.get(key).some((e) => READ_KINDS.has(e.kind))
    if (rustRead || tsRead) continue
    if (KEYS_UNMATCHED.some((r) => r.key === key)) continue
    const how = tsKeys.get(key).map((e) => `${e.kind}@${e.sites.join(',')}`).join(' ')
    missing.push(`${key}：只有写点（${how}）⇒ Rust 与前端都没有读点，这个开关改了没有任何效果`)
  }
  assert.deepEqual(missing, [], `这些配置键没有任何读点：\n  ${missing.join('\n  ')}`)
  const stale = KEYS_UNMATCHED.filter((r) => rustKeys.has(r.key) && rustKeys.get(r.key).reads > 0).map((r) => r.key)
  assert.deepEqual(stale, [], `登记表里的 ${stale.join(' ')} 现在 Rust 已有读点 ⇒ 该删`)
})

/**
 * C3 判不了的两类，逐条登记（新增即红，逼一次人工核对；条目失效也必须删）。
 * `why` 里写的是**人工核对过的证据**，不是"应该没事"。
 */
const NO_RUST_DEFAULT = [
  { key: 'chat.showToolTrace', why: '聊天轨迹显示纯前端消费（MessageList.vue:73/82 读，Rust 不读）⇒ 无后端默认值可比' },
  { key: 'deskpet.alwaysOnTop', why: '桌宠窗口置顶由前端 `appWindow.setAlwaysOnTop` 消费（useDeskPet.ts:50），Rust 侧 `grep "deskpet.` 零命中 ⇒ 前端自有键' },
  { key: 'deskpet.enabled', why: '同上（useDeskPet.ts:110 读、75/90 写），Rust 无读点' },
  { key: 'im.plainTextReply', why: '同上，消费者是 router.ts:285（前端出站前剥 markdown）。⚠️ 已登记待裁决：Rust `im_send` 工具这条路不读此键，agent 主动发的消息不受该开关约束（见 §7.35）' },
  { key: 'live2d.enhanced_scheduler', why: 'Rust 零引用；消费点是 Live2DManager.ts:119/124 + EmotionLinkSettings.vue:26 ⇒ 纯前端调度开关' },
  { key: 'perception.proactive.quiet_hours_start', why: 'Rust 侧经 `quiet()` 局部闭包读（snapshot.rs:785），helper 形态不携带默认值；两侧语义已核：UI `?? ""` = 未配置，Rust `None` = 回退夜间节律' },
  { key: 'perception.proactive.quiet_hours_end', why: '同上（snapshot.rs:786）' },
  { key: 'session.activeId', why: 'Rust 侧只出现在旧键改名表（config.rs:270）与工具清单（config_tool.rs:67），没有 `.get` 读点；会话指针由前端持有（ChatView/useAgentSpace）' },
  { key: 'tts.activeId', why: 'Rust 读点 tts.rs:48 是 `unwrap_or_default()` ⇒ String 空串；UI `?? ""` 已人工核对**相等**，只是 `unwrap_or_default` 的默认值不写在字面量里，采集器不推断类型' },
]
/** 前端读了键、但兜底写成三目/等值链而非 `??` ⇒ 采集器取不到值，只能人工保证 */
const FALLBACK_UNPARSED = [
  { key: 'chat.thinkingDisplay', why: 'SettingsView.vue:614-622 三态迁移链（含两个旧键）；这三个键 Rust 不读，无契约可比' },
  { key: 'chat.showThinking', why: '同一条迁移链上的旧键（SettingsView.vue:618）' },
  { key: 'chat.autoExpandThinking', why: '同一条迁移链上的旧键（SettingsView.vue:620）' },
  { key: 'perception.foreground_window.title_mode', why: 'SettingsView.vue:631 `ptm === "app_and_title" ? … : "app_only"`；人工核对 == Rust `unwrap_or_else(\|\| "app_only")`（snapshot.rs:776）' },
  { key: 'spontaneous.maxPerDay', why: 'SettingsView.vue:643 范围守卫三目 `>=1 && <=6 ? v : 3`；人工核对 == Rust `unwrap_or(3).clamp(1,6)`（`spontaneous.rs::read_config`）' },
]

test('C3 设置项的兜底值与区间必须等于 Rust 生效值（滑杆能拖进被后端压掉的区间 = UI 说谎）', () => {
  const findings = []
  const unjudgeable = []
  const unparsed = []
  let checked = 0
  for (const [key, entries] of [...tsKeys].sort()) {
    const withFb = entries.filter((e) => e.nums && e.nums.fallback !== undefined)
    if (!withFb.length) {
      if (entries.some((e) => e.kind === 'index') && !NO_RUST_DEFAULT.some((r) => r.key === key)) unparsed.push(key)
      continue
    }
    const rk = rustKeys.get(key)
    if (!rk || (rk.def === null && !rk.defField)) { unjudgeable.push(key); continue }
    let rustDef = rk.def
    if (rustDef === null) {
      const hit = [...defaultLiterals.entries()].find(([k]) => k.endsWith(`.${rk.defField}`))
      if (!hit) { findings.push(`${key}：Rust 默认来自 \`d.${rk.defField}\`，但 impl Default 表里找不到该字段 ⇒ 解析器该补形态`); continue }
      rustDef = hit[1]
    }
    checked += withFb.length
    for (const e of withFb) {
      if (JSON.stringify(e.nums.fallback) !== JSON.stringify(rustDef))
        findings.push(`${key}：UI fallback=${JSON.stringify(e.nums.fallback)}（${e.kind}@${e.sites[0]}），Rust 生效默认=${JSON.stringify(rustDef)}（${rk.src}）`)
      const { min, max } = e.nums
      if (min !== undefined && rk.lo !== null && min < rk.lo)
        findings.push(`${key}：UI min=${min} 低于 Rust 下界 ${rk.lo} ⇒ 这段拖了等于没拖（${rk.src}）`)
      if (max !== undefined && rk.hi !== null && max > rk.hi)
        findings.push(`${key}：UI max=${max} 超过 Rust 上界 ${rk.hi} ⇒ 滑杆右端被后端静默压回 ${rk.hi}（${rk.src}）`)
    }
    // 同一个键在前端抄了两遍且互相矛盾：读它的两处代码会得到不同的"未配置"含义
    const distinct = [...new Set(withFb.map((e) => String(e.nums.fallback)))]
    if (distinct.length > 1)
      findings.push(`${key}：前端内部就不一致，兜底有 ${distinct.join(' / ')} 两种写法（${withFb.map((e) => e.sites[0]).join(' vs ')}）`)
  }
  assert.deepEqual(findings, [], '配置数值契约不符')
  assert.deepEqual(unjudgeable, NO_RUST_DEFAULT.map((r) => r.key).sort(), '这些键有 UI 兜底却无可比的 Rust 默认 ⇒ 要么登记去向，要么补采集器形态')
  assert.deepEqual(unparsed, FALLBACK_UNPARSED.map((r) => r.key).sort(), '这些索引读点的兜底形态采集器取不到 ⇒ 要么登记，要么补形态（别让它静默逃出 C3）')
  for (const r of NO_RUST_DEFAULT) {
    const rk = rustKeys.get(r.key)
    assert.ok(!rk || (rk.def === null && !rk.defField), `${r.key} 登记写着"Rust 侧无可解析默认"，实测已能采到 ${JSON.stringify(rk?.def)} ⇒ 该删，让它回到比对里`)
  }
  assert.ok(checked >= 22, `只判了 ${checked} 个带 fallback 的设置项（实测 24）⇒ 采集器退化`)
  // 前端那一侧的"同键两套兜底"早就有判据（上面 `distinct.length > 1`）；Rust 这一侧此前**没有**：
  // `def` 是"最后一条链赢"，两处抄了不同默认时锚只看得见后写的那条 ⇒ "UI 该抄哪个"没有答案。
  const dupDef = [...rustKeys].filter(([, r]) => (r.defSigs?.length ?? 0) > 1)
  assert.deepEqual(dupDef.map(([k, r]) => `${k}: ${r.defSigs.join(' | ')}`), [],
    '同一个键在 Rust 两个调用点抄了两套生效默认 ⇒ 先决定哪个是真的（今天实测 0 条，这条是防将来漂）')
})

/**
 * C3 登记成"取不到兜底"的三目/等值链形态，不能完全放过：把索引读点所在语句（该行 + 紧邻下一行）
 * 里出现的所有字面量取出来，要求 **Rust 生效默认必须在其中**。
 * 抓得住的是"后端改了默认、前端链没跟上"（实测 mutation MA8 验证）；
 * 抓不住的是"前端把值搬去别处算"——那种形态换了会红在 unjudgeable/unparsed 两条集合等式上。
 */
test('C3b 三目链形态：Rust 生效默认必须出现在那条兜底语句里（漂移即红）', () => {
  const byFile = new Map(feSources().map((s) => [relOf(s.f), s.src]))
  const problems = []
  let judged = 0
  for (const r of FALLBACK_UNPARSED) {
    const rk = rustKeys.get(r.key)
    if (!rk) continue // Rust 根本不读这个键 ⇒ 没有可比对象（这类键的去向由 NO_RUST_DEFAULT 记）
    if (rk.def === null && !rk.defField) { problems.push(`${r.key} 登记在"形态取不到"里，而 Rust 读点的默认又采不到 ⇒ 两头都判不了，必须补形态`); continue }
    let rustDef = rk.def
    if (rustDef === null) {
      const hit = [...defaultLiterals.entries()].find(([k]) => k.endsWith(`.${rk.defField}`))
      if (!hit) { problems.push(`${r.key}：Rust 默认来自 \`d.${rk.defField}\`，impl Default 表里没有该字段`); continue }
      rustDef = hit[1]
    }
    const entry = tsKeys.get(r.key)?.find((e) => e.kind === 'index')
    if (!entry) { problems.push(`${r.key} 登记在"形态取不到"里，但已没有索引读点 ⇒ 登记表该删`); continue }
    const [file, line] = entry.sites[0].split(':')
    const src2 = byFile.get(file)
    if (!src2) { problems.push(`${r.key}：索引读点指向 ${file}，但文件不在采集范围内`); continue }
    // 只取"该行 + 紧邻下一行"：窗口越宽，越可能捡到别的语句的字面量而假通过
    const stmt = src2.split(/\r?\n/).slice(Number(line) - 1, Number(line) + 1).join(' ')
    const lits = new Set([...stmt.matchAll(/'([^'\\]*)'|"([^"\\]*)"|(?<![\w.])(-?\d+)(?![\w.])/g)].map((x) => x[1] ?? x[2] ?? x[3]))
    judged++
    if (!lits.has(String(rustDef)))
      problems.push(`${r.key}：Rust 生效默认=${JSON.stringify(rustDef)}（${rk.src}）没有出现在前端兜底语句里（${entry.sites[0]}）⇒ 要么后端默认漂了，要么这条形态真的不再是三目链`)
  }
  assert.deepEqual(problems, [], '三目链兜底与 Rust 默认脱钩')
  assert.ok(judged >= 2, `三目链形态只判了 ${judged} 个（实测 2：title_mode / maxPerDay）⇒ 登记表或采集器退化`)
})

const SENS_PREFIXES = parseSensitivePrefixes(rustSources())

/** 取 `FrontendCmd::NAME … =>` 起、到下一个 `FrontendCmd::` 止的那段臂（注释已剥）
 *
 * 2026-12-05 `rpc.rs` 拆成 `rpc/` 目录后，臂体在各领域文件里（逐字搬迁）。必须**排除 `mod.rs`**（那里的
 * `cmd @ (FrontendCmd::ConfigGet { .. } | …) => settings::dispatch(..)` 是路由，会被同一条正则
 * 当成臂头匹配到）和 `tests/`。 */
function rpcArm(name) {
  const isDomain = (rel) => /^src-tauri\/src\/rpc\/[^/]+\.rs$/.test(rel) && !rel.endsWith('/mod.rs')
  const src = rustSources().filter((s) => isDomain(relOf(s.f))).map((s) => stripComments(s.src)).join('\n')
  const m = new RegExp(`FrontendCmd::${name}\\b[\\s\\S]{0,220}?=>`).exec(src)
  if (!m) return ''
  const j = src.indexOf('FrontendCmd::', m.index + m[0].length)
  return src.slice(m.index, j < 0 ? src.length : j)
}
const GUARD = 'SENSITIVE_KEY_PREFIXES'
const EQ_BRANCH = /if\s+key\s*==\s*"([A-Za-z0-9_.]+)"/g
const isMasked = (arm, k) => /mask_/.test(arm.slice(eqAt(arm, k), eqAt(arm, k) + 200))
// "命中表但没被拦"的唯一形态：这条臂里有一个**先于表拦截**的 `if key == "k"` 特判分支
// （它 return 掉了，generic 拦截根本看不到这个键）。按**位置**判而不是按 `return` 字样判——
// 分支体里 `format!("Invalid tts.list: {e}")` 这种带花括号的字符串会让"取到下一个 } 为止"的
// 正则提前截断，实测把 ConfigSet 的三个特判全读成"没有 return"。
const eqAt = (arm, k) => [...arm.matchAll(EQ_BRANCH)].find((m) => m[1] === k && m.index < arm.indexOf(GUARD))?.index ?? -1
const handledEarly = (arm, k) => eqAt(arm, k) >= 0
const prefixExempts = (arm) => [...arm.slice(arm.indexOf(GUARD)).matchAll(/!\s*key\.starts_with\(\s*"([A-Za-z0-9_.]+)"/g)].map((m) => m[1])
// `key: 'a.b'` 这一种是 RPC 报文里的字段（`{ type: 'configGet', key: 'mcp.configs' }`），
// 采集器分不出读还是写 ⇒ 判定时**按站点**回看那一行的 `type:`。
// 注意不能按条目判：同一个键的读写两个 field 站点会被并成一条 sites，用 `.some()` 判读
// 就把 `configGet` 那条也吞进"写"里——实测 `mcp.configs` 的读点因此消失、豁免变成空转。
const FE_LINES = new Map(feSources().map((s) => [relOf(s.f), stripComments(s.src).split('\n')]))
const isSetSite = (site) => {
  const i = site.lastIndexOf(':')
  return /type:\s*['"]configSet['"]/.test((FE_LINES.get(site.slice(0, i)) ?? [])[Number(site.slice(i + 1)) - 1] ?? '')
}
const readSites = (entries) => entries.flatMap((e) => (READ_KINDS.has(e.kind) ? e.sites : e.kind === 'field' ? e.sites.filter((s) => !isSetSite(s)) : []))
const writeSites = (entries) => entries.flatMap((e) => (e.kind === 'write' ? e.sites : e.kind === 'field' ? e.sites.filter(isSetSite) : []))

/**
 * 后端对敏感前缀是**三条路径各自处理**的：读侧 ConfigGet / ConfigGetBatch 命中表就返回
 * `Value::Null`，写侧 ConfigSet 命中表就直接 `Err`（只有 `im.qq` / `im.wechat` 与几个
 * 提前 return 的特判分支例外）。所以：
 *   · 前端去读命中表的键 ⇒ 永远 null ⇒ 页面永远显示手抄的兜底值，**没有任何错误信号**
 *     ——症状与 §7.34 那两处"滑杆拖了没反应"一模一样，成因却在另一张表上；
 *   · 前端去写不在豁免里的表内键 ⇒ 每次都硬报错。
 * 两条豁免集都**从 rpc.rs 现推**（锚里一个字都没抄）：`if key == "mcp.configs" { … mask_ … }`
 * 的分支在表拦截**之前**返回 ⇒ 读到的是掩码结构不是 null，这类键才允许被前端读；
 * 写侧豁免 = 同一条臂里提前 `return` 的特判键 + `!key.starts_with("im.xx")` 的显式豁免。
 * 于是"有人把掩码分支挪到表拦截后面"这种改法会让 `mcp.configs` 的豁免自动失效、锚立刻红。
 * 实测：读点只有 `src/api/config.ts:31` 的 `{ type: 'configGet', key: 'mcp.configs' }`（豁免命中，
 * 且全仓库就这一个 ⇒ 上面那条 exemptReads 恰等于 1 的基线守的就是"豁免不是空转"）；
 * 写侧命中表的 10 个键全在豁免里（`tts.list` / `mcp.configs` 走特判分支，`im.qq.*` 6 个 +
 * `im.wechat.*` 2 个走 `!key.starts_with` 豁免）。
 */
test('C4 前端读/写命中后端敏感前缀表时必须有 Rust 侧的豁免分支', () => {
  assert.ok(SENS_PREFIXES.length >= 5, `敏感前缀只读到 ${SENS_PREFIXES.length}（实测 6）⇒ 表的定义形态变了，采集器要吃` + '`const NAME :`' + `而不是"文件里出现过这个名字"`)
  assert.equal(new Set(SENS_PREFIXES.map((p) => p.prefix)).size, SENS_PREFIXES.length, '同一前缀读出来两遍 ⇒ 存在两处定义，锚不知道哪张表生效')
  const arms = ['ConfigGet', 'ConfigGetBatch', 'ConfigSet'].map((n) => [n, rpcArm(n)])
  for (const [n, arm] of arms) {
    assert.ok(arm.length > 0, `rpc.rs 里找不到 ${n} 臂 ⇒ 命令改了名/换了写法，豁免集判不了`)
    assert.ok(arm.includes(GUARD), `${n} 臂里没有 ${GUARD} 判据 ⇒ 拦截位置变了，"谁被豁免"要按新位置重推，别默认全豁免`)
  }
  const arm = Object.fromEntries(arms)
  // 读豁免要**两条读路径都在**：单键与批量的分支顺序是两处独立代码，历史上就修过一次"只补一边"
  const early = (a) => [...new Set([...a.matchAll(EQ_BRANCH)].map((m) => m[1]))].filter((k) => handledEarly(a, k))
  const masked = early(arm.ConfigGet).filter((k) => handledEarly(arm.ConfigGetBatch, k) && isMasked(arm.ConfigGetBatch, k))
  assert.ok(masked.length >= 1, `推导出 0 条掩码读豁免（实测 1：mcp.configs）⇒ 分支写法变了，读侧判据会退化成"什么都红"`)
  const writable = new Set(early(arm.ConfigSet))
  const prefixEx = prefixExempts(arm.ConfigSet)
  assert.ok(prefixEx.length >= 2, `写侧前缀豁免只推到 ${prefixEx.length} 条（实测 2：im.qq / im.wechat）⇒ ConfigSet 臂的豁免写法变了`)
  const hits = []
  let exemptReads = 0
  for (const [key, entries] of [...tsKeys].sort()) {
    const pref = SENS_PREFIXES.find((s) => key.startsWith(s.prefix))
    if (!pref) continue
    const rd = readSites(entries)
    const wr = writeSites(entries)
    if (rd.length && !masked.includes(key))
      hits.push(`${key} 被前端读（${rd.join(', ')}）却命中 ${pref.prefix}（${pref.src}）⇒ 后端必返 null，页面显示的永远是兜底值`)
    if (rd.length && masked.includes(key)) exemptReads++
    if (wr.length && !writable.has(key) && !prefixEx.some((p) => key.startsWith(p)))
      hits.push(`${key} 被前端写（${wr.join(', ')}）但 ConfigSet 对它没有豁免分支 ⇒ 后端每次直接 Err`)
  }
  assert.deepEqual(hits, [], '前端配置读写与后端敏感表对不上')
  assert.equal(exemptReads, 1, `读侧豁免命中 ${exemptReads} 个键（实测 1：mcp.configs）⇒ 要么前端不再读表内键（判据空转，先查采集器），要么豁免集漂了`)
  const written = [...tsKeys].filter(([k, e]) => writeSites(e).length && SENS_PREFIXES.some((s) => k.startsWith(s.prefix)))
  assert.ok(written.length >= 8, `写侧命中敏感前缀的键只有 ${written.length}（实测 10）⇒ 这条判据的邻域没在被使用，先怀疑采集器`)
})
