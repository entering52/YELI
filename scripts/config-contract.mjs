// 共享采集器：配置键与默认值契约的两侧解析器（评审 §7.34 / §7.35 / §7.37）
//
// 谁在用：`scripts/config-keys.test.mjs`（C1-C3b 全部判据）与 `scripts/settings-gates.test.mjs`
// （G3 要把门控入参的 ref 对到"具体哪个配置键、Rust 有没有读它"）。
// ⚠️ 文件名故意不带 `.test.mjs`：`npm run test:db` = `node --test "scripts/*.test.mjs"` 是自动 glob，
//    两个锚互相 import 对方的话，node --test 会把被导入那份的测试**再跑一遍**（同名测试出现两次，
//    总数与失败点都会说谎）。共享逻辑放这里 ⇒ 解析器只有一份，不会出现"看起来复用了其实各改各的"。
// 这里只放**采集**，不放判据：判据必须留在锚文件里，这样"某个形态采不到"永远表现为具体那条锚红，
// 而不是一个没人读的模块返回了空集合。
//
// 准入规则（§7.38）：一句话——**只采能证明是配置调用的站点**。`map.set('a.b.c', v)` 和
// `rc.set('a.b.c', v)` 在语法上不可分辨，所以 `get` / `set` 这两个通用方法名必须配一个
// 由本文件证明的 receiver（`useRustConfig()` 或 `const rc = useRustConfig()`）才进账；
// `configGet` / `configSet` / `getBatch` / `getOrInit` 名字本身已经无歧义，不需要 receiver。
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split(sep).join('/')
const ROOTP = norm(ROOT)
const SKIP = new Set(['target', 'node_modules', 'dist', 'bindings', '.git', 'gen'])

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) {
      if (!SKIP.has(name)) walk(p, out)
    } else out.push(norm(p))
  }
  return out
}
export const relOf = (f) => f.slice(ROOTP.length + 1)
const lineOf = (src, idx) => src.slice(0, idx).split('\n').length
/**
 * 从引号起点走出这个字符串/字符字面量，返回**结束后**的下标；不是合法起点返回 -1。
 * `singleString=false`（Rust 文本）时 `'a` 是生命周期 ⇒ 只认 `'x'` / `'\n'` 字符字面量，
 * 其余当普通字符前进一格（否则扫描器会一路找到行尾之外：实测把整锚拖成
 * `RangeError: Invalid string length`）。
 */
function quoteEnd(src, i, singleString) {
  const q = src[i]
  if (q === '"' || q === '`' || (q === "'" && singleString)) {
    let j = i + 1
    while (j < src.length) {
      if (src[j] === '\\') { j += 2; continue }
      if (src[j] === q) return j + 1
      j++
    }
    return -1
  }
  if (q === "'") {
    const lit = /^'(?:[^'\\]|\\.)'/.exec(src.slice(i, i + 6))
    return lit ? i + lit[0].length : i + 1
  }
  return -1
}

/**
 * 从 open（指向 open 字符）走到配对闭合，返回闭合后的下标；找不到返回 -1。
 * a===b 即"走到下一个同名引号"；否则按深度配对，途中整段跳过字符串（字符串里的
 * `(` `)` 不参与计数）。
 */
function skipBalanced(src, open, a, b, singleString = false) {
  if (a === b) return quoteEnd(src, open, singleString)
  let d = 0
  for (let i = open; i < src.length; i++) {
    const c = src[i]
    if (c === '"' || c === "'" || c === '`') {
      const j = quoteEnd(src, i, singleString)
      if (j < 0) return -1
      i = j - 1
      continue
    }
    if (c === a) d++
    else if (c === b) {
      d--
      if (d === 0) return i + 1
    }
  }
  return -1
}

// ───────── Rust 侧 ─────────

/**
 * 剥注释（保行数）。字符串里的 `//` 不误伤，块注释整体空化。
 * 这是采集器的**默认动作**而不是事后补丁：本锚夹具里的 `// key: 'in.comment'`
 * 第一版就被当成真配置键采了进来（§7.32 的 `listen<SomePayload>` 同族，第三次登场）。
 */
export function stripComments(src, singleString = false) {
  let out = ''
  let i = 0
  while (i < src.length) {
    const c = src[i]
    if (c === '"' || c === "'" || c === '`') {
      const j = quoteEnd(src, i, singleString)
      if (j < 0) { out += c; i++; continue }
      out += src.slice(i, j)
      i = j
      continue
    }
    if (c === '/' && src[i + 1] === '/') {
      const nl = src.indexOf('\n', i)
      i = nl < 0 ? src.length : nl
      continue
    }
    if (c === '/' && src[i + 1] === '*') {
      const end = src.indexOf('*/', i + 2)
      const body = src.slice(i, end < 0 ? src.length : end + 2)
      out += body.replace(/[^\n]/g, ' ')
      i += body.length
      continue
    }
    out += c
    i++
  }
  return out
}

/**
 * Rust：配置键的读/写点 + 生效默认与钳制窗口。
 * 形态实测有两种，都必须认（§7.34）：
 *   单行 `cm.get::<i64>("k").unwrap_or(8)`
 *   多行链式 `.get::<u64>("k")` ↵ `.unwrap_or(120)` ↵ `.clamp(30, 3600)`
 * 以及 `unwrap_or(d.field)`：默认值住在 `impl Default for X` 里，X 由"往前找最近的 impl"确定。
 * @returns Map<key, {reads, writes, sites, def, defField, lo, hi, src}>
 */
/**
 * Rust：配置键的读/写点 + 生效默认与钳制窗口。
 * 实测必须认的四种形态（§7.34 / §7.40）：
 *   单行 `cm.get::<i64>("k").unwrap_or(8)`
 *   多行链式 `.get::<u64>("k")` ↵ `.unwrap_or(120)` ↵ `.clamp(30, 3600)`
 *   **局部 helper 闭包**：`let b = |k: &str| cm.get::<bool>(k).unwrap_or_default();`
 *     之后 `b("im.qq.enabled")` —— 这一型是第一版整批漏采的原因（`im/*` 全走 helper，
 *     差点被 C2 报成"三个设了没人读的死开关"）。helper 名按文件解析，不猜。
 *   **`const NAME: &str = "a.b"` 当键传**：`cm.get(SKILLS_LIST_KEY)` —— 与上一型同族，
 *     但常量**定义在别的文件**（`skill_tool.rs` 定义、`skill_evolution.rs` 用），所以按
 *     crate 全局解析而不是同文件。TS 侧早有这条（`const KEY = 'a.b'`），Rust 侧漏了一手：
 *     实测 9 个键的 Rust 读写点因此完全不在账上（`skills.list` / `skills.dirs` / `a2a.*` /
 *     `media.usage` / `compaction.*`），"Rust 有没有人读这个键"这个问题对它们是瞎的。
 * `unwrap_or(d.field)`：默认住在 `impl Default for X`，C3 再去那张表取值。
 * @returns Map<key, {reads, writes, sites, def, defField, lo, hi, src, fromConst, defSigs}>
 */
export function parseRustConfigKeys(sources) {
  const out = new Map()
  const constKeys = new Map()
  const esc = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  // 第一遍：crate 全局的「大写常量 → 点分键」。同名不同值 ⇒ 标记冲突，两边都不解析（宁漏不猜）
  for (const { src: raw } of sources) {
    const src = stripComments(raw)
    for (const c of src.matchAll(/\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&str\s*=\s*"([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)"/g)) {
      const got = constKeys.get(c[1])
      if (got === undefined) constKeys.set(c[1], c[2])
      else if (got !== c[2]) constKeys.set(c[1], null)
    }
  }
  for (const { src: raw, f } of sources) {
    // 试过按"文件里出现 ConfigManager"预筛：静默少采 8 个键（44 vs 52）⇒ 撤回。
    const src = stripComments(raw)
    const helpers = new Map()
    for (const h of src.matchAll(/let\s+(\w+)\s*=\s*\|(\w+)[^|]*\|\s*([^;\n]{0,200})/g)) {
      const body = h[3]
      if (!body.includes(h[2])) continue
      if (/\.(get|get_raw|get_or_default|get_string)\b/.test(body)) helpers.set(h[1], 'read')
      else if (/\.(set|set_raw|update|insert|commit)\b/.test(body)) helpers.set(h[1], 'write')
    }
    const helperCalls = [...helpers]
      .filter(([, kind]) => kind === 'read')
      .map(([n]) => n)
      .sort()
    const record = (key, kind, idx, chain, viaConst) => {
      const rec = out.get(key) || { reads: 0, writes: 0, sites: [], def: null, defField: null, lo: null, hi: null, src: null, fromConst: 0 }
      if (kind === 'read') rec.reads++
      else rec.writes++
      if (viaConst) rec.fromConst++
      if (rec.sites.length < 3) rec.sites.push(`${relOf(f)}:${lineOf(src, idx)}`)
      if (chain) {
        const got = chain
        if (got.def !== undefined) rec.def = got.def
        if (got.defField !== undefined) rec.defField = got.defField
        if (got.lo !== undefined) rec.lo = got.lo
        if (got.hi !== undefined) rec.hi = got.hi
        if (got.def !== undefined || got.defField !== undefined) {
          rec.src = `${relOf(f)}:${lineOf(src, idx)}`
          // `def` 本身是"最后一条链赢"，所以同一个键在两个调用点抄了两个默认时，锚只看得到后者。
          // 这里另存一份**去重后的全部生效默认**，让"一个键两套默认"变成能红出来的东西。
          const sig = JSON.stringify([got.def ?? null, got.defField ?? null])
          rec.defSigs ??= []
          if (!rec.defSigs.includes(sig)) rec.defSigs.push(sig)
        }
      }
      out.set(key, rec)
    }
    /** 记一个调用点：从调用位置取出后面那段链（`.unwrap_or(..).clamp(..)`）再入账 */
    const recordCall = (key, fn, idx, viaConst) => {
      const parenClose = skipBalanced(src, src.indexOf('(', idx), '(', ')')
      let end = parenClose
      while (end < src.length && end < parenClose + 400) {
        const c = src[end]
        if (c === ';' || (c === '\n' && /^\s*[})]/.test(src.slice(end + 1, end + 40)))) break
        if (c === '(' || c === '[' || c === '{') {
          const e = skipBalanced(src, end, c, c === '(' ? ')' : c === '[' ? ']' : '}')
          if (e < 0) break
          end = e
          continue
        }
        end++
      }
      record(key, /^get/.test(fn) ? 'read' : 'write', idx, chainFacts(src.slice(parenClose, end)), viaConst)
    }
    // 每个文件各建一份正则：`g` 正则的 lastIndex 跨文件残留会静默吃掉开头的匹配
    const RE = new RegExp('\\.(get|get_raw|set|set_raw|update|get_or_default|get_string)\\s*(?:::[^()]*)?\\(\\s*&?"([A-Za-z0-9_]+(?:\\.[A-Za-z0-9_]+)+)"', 'g')
    for (const m of src.matchAll(RE)) recordCall(m[2], m[1], m.index, false)
    // 同一个调用位、键换成大写常量：只解析**点分**常量（`&str` 常量里没点的大多是别的字符串），
    // 小写标识符（`cm.get(k)`，helper 体内部）一律不认——那是参数不是键。
    const REID = new RegExp('\\.(get|get_raw|set|set_raw|update|get_or_default|get_string)\\s*(?:::[^()]*)?\\(\\s*([A-Z][A-Z0-9_]*)\\s*[,)]', 'g')
    for (const m of src.matchAll(REID)) {
      const key = constKeys.get(m[2])
      if (key) recordCall(key, m[1], m.index, true)
    }
    // helper 调用（`b("im.qq.enabled")` / `b(SKILLS_LIST_KEY)`）：链上没默认值可采，只记账号
    if (helperCalls.length) {
      const H = new RegExp('\\b(?:' + helperCalls.map(esc).join('|') + ')\\(\\s*(?:"([A-Za-z0-9_]+(?:\\.[A-Za-z0-9_]+)+)"|([A-Z][A-Z0-9_]*))\\s*[,)]', 'g')
      for (const h of src.matchAll(H)) {
        const key = h[1] ?? constKeys.get(h[2])
        if (key) record(key, 'read', h.index, null, !h[1])
      }
    }
  }
  return out
}

/** 同一条链上取生效默认与钳制窗口（`.unwrap_or(8)` / `.unwrap_or(d.field)` / `.unwrap_or_else(|| "x".into())` / `.clamp(a,b)` / `.max(n)` / `.min(n)`） */
function chainFacts(seg) {
  const got = {}
  // 数组默认（字符串向量）：`unwrap_or_else(|| vec!["bubble".to_string()])` / `unwrap_or(vec!["a"])`。
  // 先于标量分支判：`vec!` 否则会被字段分支当成标识符 `vec!`。
  const arr = /\.unwrap_or(?:_with|_else)?\(\s*(?:\|\|\s*)?vec!\[([^\]]*)\]/.exec(seg)
  // 字面量默认：闭包形态 `unwrap_or_else(|| "app_only".into())` 与直写 `unwrap_or("app_only")` 同义
  const lit = arr ? null : /\.unwrap_or(?:_with|_else)?\(\s*(?:\{\s*)?(?:\|\|\s*)?(-?\d+|true|false|"[^"]*")/.exec(seg)
  // 字段默认：`unwrap_or(d.field)`。**排除**闭包里的函数调用（`|| format!(…)` 不是可比默认值）
  const fld = arr || lit ? null : /\.unwrap_or(?:_with|_else)?\(\s*(?!\|\|)(?:\{\s*)?([A-Za-z_][\w.?!]*)/.exec(seg)
  if (arr) got.def = [...arr[1].matchAll(/"([^"]*)"/g)].map((x) => x[1])
  const v = lit ? lit[1] : fld ? fld[1] : null
  if (v) {
    if (/^-?\d+$/.test(v)) got.def = Number(v)
    else if (/^(true|false)$/.test(v)) got.def = v === 'true'
    else if (/^"[^"]*"$/.test(v)) got.def = v.slice(1, -1)
    else got.defField = v.replace(/\?\./g, '.').replace(/^[^.]*\./, '')
  }
  const cl = seg.match(/\.clamp\(\s*(-?\d+)\s*,\s*(-?\d+)\s*\)/)
  if (cl) { got.lo = Number(cl[1]); got.hi = Number(cl[2]) }
  const mx = seg.match(/\.max\(\s*(-?\d+)\s*\)/)
  if (mx) got.lo = Math.max(got.lo ?? -Infinity, Number(mx[1]))
  const mn = seg.match(/\.min\(\s*(-?\d+)\s*\)/)
  if (mn) got.hi = Math.min(got.hi ?? Infinity, Number(mn[1]))
  return Object.keys(got).length ? got : null
}

/** `impl Default for X { fn default() -> Self { Self { field: 300, … } } }` → Map<`X.field`, 数字> */
export function collectDefaultLiterals(sources) {
  const out = new Map()
  for (const { src } of sources) {
    for (const m of src.matchAll(/impl\s+Default\s+for\s+(\w+)/g)) {
      const brace = src.indexOf('{', m.index)
      const body = src.slice(brace, skipBalanced(src, brace, '{', '}'))
      const lit = body.match(/Self\s*\{([\s\S]*)\}/)
      if (!lit) continue
      for (const f of lit[1].matchAll(/(\w+)\s*:\s*(-?\d+)\s*,/g)) out.set(`${m[1]}.${f[1]}`, Number(f[2]))
    }
  }
  return out
}

// ───────── TS 侧 ─────────

/**
 * TS：配置 key 的字面量用法，四种形态都要认：
 *   A 直接调用 `configGet('workspace.path')` / `configSet('mcp.configs', …)`
 *   B 表驱动 `{ key: 'perception.…', fallback: 8, min: 0, max: 50 }`（设置页常见）
 *   C **批量读**：`const cfg = await rc.getBatch(['a.b', 'c.d'])` ⇒ 数组里每个键都是一个读点
 *   D **结果索引 + 兜底**：`cfg['a.b'] as boolean | null ?? false` ⇒ 这里的 `false` 就是
 *     UI 抄的一份后端默认，和 B 的 `fallback` 同罪同罚（C3 一视同仁）
 *   以及 **键名住在常量里**：`const CARE_ENABLED_KEY = 'perception.care.enabled'` 之后
 *   `cfg[CARE_ENABLED_KEY]` —— 与 Rust 侧 helper 闭包同族（§7.34），不解析就会把
 *   "有 UI 的开关"误判成"无人读写的死键"（实测这一型造出 22 条假阳性，见 §7.35）。
 *   常量表**按文件**建，不猜跨文件导入；名字不在表里 ⇒ 不记（宁漏不误，漏由 C1 地板兜）。
 * @returns Map<key, {sites, nums:{fallback,min,max,step}}[]>
 */
export function parseTsConfigKeys(sources) {
  const out = new Map()
  const esc = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  for (const { src: raw, f } of sources) {
    const src = stripComments(raw, true)
    const consts = new Map()
    for (const c of src.matchAll(/\b(?:const|let)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*['"]([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)['"]/g))
      consts.set(c[1], c[2])
    /** 键槽可以是字面量，也可以是"值形如 a.b 的常量名"；其它标识符（参数/属性）⇒ null */
    const keyOf = (lit, ident) => (lit !== undefined && lit !== '' ? lit : (ident ? (consts.get(ident) ?? null) : null))
    const addKey = (key, site, kind, nums = null) => { if (key !== null) add(out, key, site, nums, kind) }
    // 哪些 receiver 真的是配置 API：**由本文件的声明决定**，不猜跨文件别名。
    //   `timers.set(taskId, …)` 与 `rc.set('perception.enabled', …)` 语法完全一样；此前用
    //   `(?:^|[^\w$])get` 这种"前面不是单词字符"当判据，等于把**所有** Map 都当成配置句柄。
    //   实测本仓有 ~40 个 `xxx.get(` / `xxx.set(` 站点属于 Map/缓存/渲染索引，今天没造假键
    //   只是因为它们的实参恰好是变量（`map.get('a.b')` 一旦出现就会静默进账，§7.37）。
    const cfgReceivers = new Set(['useRustConfig'])
    for (const d of src.matchAll(/(?:const|let)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:await\s+)?useRustConfig\s*\(\s*\)/g)) cfgReceivers.add(d[1])
    const cfgCall = (recv, callee) =>
      callee === 'configGet' || callee === 'configSet' || callee === 'getBatch' || callee === 'getOrInit'
        ? true
        : recv !== undefined && cfgReceivers.has(recv)
    // 每个文件各建一份正则：`g` 正则的 lastIndex 跨文件残留会静默吃掉开头的匹配
    const READ = /(?:(\w+)\s*(?:\(\s*\))?\s*\.\s*)?\b(configGet|getOrInit|getBatch|get)\s*(?:<[^<>]*>)?\(\s*(?:['"]([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)['"]|([A-Za-z_$][\w$]*))\s*[),]/g
    const WRITE = /(?:(\w+)\s*(?:\(\s*\))?\s*\.\s*)?\b(configSet|set)\s*(?:<[^<>]*>)?\(\s*(?:['"]([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)['"]|([A-Za-z_$][\w$]*))\s*[,)]/g
    const KEYFIELD = /key:\s*['"]([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)['"]/g
    // 本地**透传包装函数**：把一个参数原样喂给配置读写函数（含二阶转发）。
    //   `saveWithRollback('perception.enabled', v, ref)` → `saveAgentTools(key, val)` → `useRustConfig().set(key, val)`
    //   → `configSet(key, val)`。只认最内层时，这条链上的写点**一个都看不见** ⇒ 有人新加一个拼错的键，
    //   C2 连"它被写过"都不知道，红点根本不会出现（§7.36 记的那条边界就是从这里来的）。
    // 只匹配**同文件**的调用点（跨文件的 `useRustConfig().get('k')` 本来就是 A 型通用形态）；
    // 名字与 A 型已覆盖的那几个重合时跳过，免得同一个站点记两遍。
    const localFns = new Map()
    const DECL = /(?:function|const|let)\s+([A-Za-z_$][\w$]*)\s*(?:<[^<>]*>)?\s*\(([^)]*)\)\s*(?::[^={;]*)?\s*(?:=>\s*)?\{/g
    for (const d of src.matchAll(DECL)) {
      const open = src.indexOf('{', d.index + d[0].length - 1)
      let depth = 0, end = -1
      for (let j = open; j >= 0 && j < src.length && j - open < 2000; j++) {
        if (src[j] === '{') depth++
        else if (src[j] === '}') { depth--; if (depth === 0) { end = j; break } }
      }
      if (end < 0) continue
      localFns.set(d[1], { params: d[2].split(',').map((p) => p.trim().split(/[:?\s=]/)[0]).filter(Boolean), body: src.slice(open + 1, end) })
    }
    // （cfgReceivers 在上面 A 型判据之前就算好了，两处共用同一份派生）
    const WRAP_KIND = /^(configSet|setRaw|update)$/
    const WRAP_READ = /^(configGet|getRaw|getBatch|getOrDefault)$/
    const FEED = /(?:([A-Za-z_$][\w$]*)(?:\s*\(\s*\))?\s*\.\s*)?([A-Za-z_$][\w$]*)\s*(?:<[^<>]*>)?\(\s*([A-Za-z_$][\w$]*)\s*[,)]/g
    const feedKind = (recv, callee) => {
      if (WRAP_KIND.test(callee) || callee === 'set' && recv && cfgReceivers.has(recv)) return 'write'
      if (WRAP_READ.test(callee) || callee === 'get' && recv && cfgReceivers.has(recv)) return 'read'
      return null
    }
    // A 型（`configGet('k')` / `x.get('k')` / `x.set('k', v)`）已经能看见这些名字的调用点，
    // 再从"包装"这条路记一遍会让同一站点重复入账 ⇒ 只补 A 型看不见的自定义包装名。
    const ALREADY = /^(get|set|configGet|configSet|getBatch|getOrDefault|getRaw|setRaw|update)$/
    const wrappers = new Map()
    const merge = (a, b) => (!a ? b : a === b ? a : 'rw')
    for (const pass of [0, 1, 2]) {
      for (const [name, fn] of localFns) {
        for (const c of fn.body.matchAll(FEED)) {
          if (!fn.params.includes(c[3])) continue
          const kind = feedKind(c[1], c[2]) ?? wrappers.get(c[2]) ?? null
          if (!kind) continue
          wrappers.set(name, merge(wrappers.get(name), kind))
        }
      }
    }
    for (const [name, kind] of wrappers) {
      if (ALREADY.test(name)) continue
      const RE = new RegExp('\\b' + name.replace(/\$/g, '\\$') + '\\s*\\(\\s*(?:\'([A-Za-z0-9_.]+)\'|"([A-Za-z0-9_.]+)")\\s*[,)]', 'g')
      for (const c of src.matchAll(RE)) {
        const key = c[1] ?? c[2]
        if (!/\./.test(key)) continue
        for (const k of kind === 'rw' ? ['read', 'write'] : [kind])
          addKey(key, `${relOf(f)}:${lineOf(src, c.index)}`, k)
      }
    }
    let m
    while ((m = READ.exec(src))) {
      const key = keyOf(m[3], m[4])
      if (key === null || !cfgCall(m[1], m[2])) continue
      // 直接读的 `?? <字面量>` 同样是"UI 抄了一份后端默认"（`(await rc.get<boolean>('k')) ?? false`），
      // 与表驱动的 `fallback` 同罪同罚。只认同一语句内的兜底：跨行的 `!== false` 不是兜底。
      const tail = src.slice(m.index + m[0].length, m.index + m[0].length + 120).split(/[;\n]/)[0]
      const fb = FB_RE.exec(tail)
      const site = `${relOf(f)}:${lineOf(src, m.index)}`
      if (!fb) addKey(key, site, 'read')
      else addKey(key, site, 'read', { fallback: boolNumStr(fb[1]) })
    }
    while ((m = WRITE.exec(src))) {
      const key = keyOf(m[3], m[4])
      if (key === null || !cfgCall(m[1], m[2])) continue
      addKey(key, `${relOf(f)}:${lineOf(src, m.index)}`, 'write')
    }
    while ((m = KEYFIELD.exec(src))) {
      const brace = src.lastIndexOf('{', m.index)
      const end = skipBalanced(src, brace, '{', '}', true)
      const body = src.slice(brace + 1, end)
      const nums = {}
      for (const n of body.matchAll(/\b(fallback|min|max|step)\s*:\s*(-?\d+)/g)) nums[n[1]] = Number(n[2])
      addKey(m[1], `${relOf(f)}:${lineOf(src, m.index)}`, 'field', Object.keys(nums).length ? nums : null)
    }
    // C 批量读：声明式取回 Map 变量名（不维护全局别名表），数组元素逐键记为读点
    const BATCH = /(?:const|let)\s+([A-Za-z_$][\w$]*)\s*=\s*[^;\n]*?\bgetBatch\s*\(\s*\[/g
    while ((m = BATCH.exec(src))) {
      const mapVar = m[1]
      const open = src.lastIndexOf('[', m.index + m[0].length - 1)
      const close = skipBalanced(src, open, '[', ']', true)
      if (close < 0) continue
      const at = `${relOf(f)}:${lineOf(src, m.index)}`
      for (const part of src.slice(open + 1, close - 1).split(',')) {
        const t = part.trim()
        // `...EXPR` 展开：键集是运行时算出来的（表驱动页面就这型）——那些键由 B 形态采到
        if (!t || t.startsWith('...')) continue
        // 点分约束在这里同样生效：`get('id')` 之类是 Map/JSON 取值，不是配置键。
        // 代价实测记账：`theme` 是唯一一个不带点的配置键，它落在本锚的采集范围之外。
        const lit = /^['"]([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)+)['"]$/.exec(t)
        const key = keyOf(lit ? lit[1] : undefined, lit ? undefined : t)
        if (key === null) continue
        addKey(key, at, 'batchKey')
      }
      // D 索引读 + 兜底：`MAP['k'] as T | null ?? <lit>` / `MAP[K] … ?? <lit>`
      const IDX = new RegExp(`\\b${esc(mapVar)}\\[\\s*(?:['"]([A-Za-z0-9_]+(?:\\.[A-Za-z0-9_]+)+)['"]|([A-Za-z_$][\\w$]*))\\s*\\]([^;\\n]{0,140})`, 'g')
      let x
      while ((x = IDX.exec(src))) {
        const key = keyOf(x[1], x[2])
        if (key === null) continue
        const fb = FB_RE.exec(x[3])
        const at2 = `${relOf(f)}:${lineOf(src, x.index)}`
        if (!fb) addKey(key, at2, 'index')
        else addKey(key, at2, 'index', { fallback: boolNumStr(fb[1]) })
      }
    }
  }
  return out
}
/** `?? <字面量>` 兜底：布尔 / 数字 / 字符串 / 字符串数组（`?? ['bubble']`，对撞 Rust 的 `vec!["bubble"]`） */
const FB_RE = /\?\?\s*(true|false|-?\d+(?:\.\d+)?|'[^']*'|"[^"]*"|\[[^\]\n]*\])/
/** 兜底字面量 ⇒ JS 值（布尔/数字/字符串/字符串数组），都可与 Rust 默认对撞 */
function boolNumStr(tok) {
  if (/^(true|false)$/.test(tok)) return tok === 'true'
  if (/^-?\d+(\.\d+)?$/.test(tok)) return Number(tok)
  if (tok.startsWith('[')) return [...tok.matchAll(/'([^']*)'|"([^"]*)"/g)].map((x) => x[1] ?? x[2])
  return tok.slice(1, -1)
}
function add(map, key, site, nums, kind) {
  if (!map.has(key)) map.set(key, [])
  const arr = map.get(key)
  const hit = arr.find((x) => x.kind === kind && x.nums === nums)
  if (hit) hit.sites.push(site)
  else arr.push({ kind, sites: [site], nums })
}


/**
 * `pub const SENSITIVE_KEY_PREFIXES: &[&str] = &[ "a.b", // 说明 … ];` → 前缀表
 * 必须**从 Rust 源码读**而不是在锚里手抄一份：手抄的那份会在有人加条目时静默失效，
 * 而"加了敏感前缀、前端却还在 configGet 这个键"正好是"设置页改了没反应"的静默成因
 * （批量与单键路径都返回 `Value::Null`，UI 于是永远用手抄的兜底值）。
 *
 * 只认**定义**（`const NAME :`）而不是"文件里出现过这个名字"：同一 crate 里
 * `config_tool.rs:12` 的 `use crate::config::{… SENSITIVE_KEY_PREFIXES}` 会把名字带进
 * 另一个文件，按"出现过"去找等号就会一路撞到该文件里的下一张表
 * （`AGENT_WRITABLE_EXACT_KEYS`），于是 agent 白名单被当成掩码表读出来——
 * 实测假阳性把 `workspace.path / mouse_tracking.enabled / providers.activeId` 报成"前端在读敏感键"。
 * @returns Array<{prefix, src}>
 */
export function parseSensitivePrefixes(sources) {
  const out = []
  for (const { src: raw, f } of sources) {
    const src = stripComments(raw)
    const def = /\bconst\s+SENSITIVE_KEY_PREFIXES\s*:/g
    for (const m of src.matchAll(def)) {
      const eq = src.indexOf('=', m.index)
      const open = eq < 0 ? -1 : src.indexOf('[', eq)
      const close = open < 0 ? -1 : skipBalanced(src, open, '[', ']')
      if (close < 0) continue
      for (const s of src.slice(open + 1, close - 1).matchAll(/"([A-Za-z0-9_]+(?:\.[A-Za-z0-9_]*)*)"/g))
        out.push({ prefix: s[1], src: `${relOf(f)}:${lineOf(src, open + 1 + s.index)}` })
    }
  }
  return out
}

/** Rust 侧全部 `.rs` 源（带缓存）：两个锚共用，避免各扫一遍磁盘 */
let rustCache = null
export function rustSources() {
  if (!rustCache) rustCache = walk(join(ROOTP, 'src-tauri')).filter((f) => f.endsWith('.rs')).map((f) => ({ src: readFileSync(f, 'utf8'), f }))
  return rustCache
}
/** 前端全部 `.ts` / `.vue` 源（带缓存） */
let feCache = null
export function feSources() {
  if (!feCache) feCache = walk(join(ROOTP, 'src')).filter((f) => /\.(ts|vue)$/.test(f)).map((f) => ({ src: readFileSync(f, 'utf8'), f }))
  return feCache
}
