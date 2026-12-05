// 锚：事件载荷字段契约（评审 §7.32）——emit 实际发出的 key ↔ 前端手写镜像声明的字段
// 已有锚 event-contract 管的是**事件名**（两侧名字对不对）。名字对了不代表载荷对：
// 载荷有两条路 —— ① Rust struct 带 `#[derive(TS)] #[ts(export)]` → ts-rs 生成 src-tauri/bindings/*.ts（自动一致）；
// ② `serde_json::json!({...})` 里手写 key（或 struct 没走 codegen）→ 前端只能**手抄**。
// 手抄那批没有任何东西担保：本批实测就抓到两条注释把线格式写成 `exit_code` 而实际发的是
// `exitCode`（代码是对的、文档是错的 —— 而读文档的人会去"修"对的代码）。
// 判据：TS 侧 `listen<手写镜像>(EVENT.K)` 的每个字段，必须在该事件的某个 Rust emit 站点的
// 载荷里真的出现；反向亦然。ts-rs codegen 类型豁免，但**豁免要有出处**（该类型名确实从
// `@bindings/…` 被 import/再导出过）；既不是本地定义又拿不出 codegen 出处 ⇒ 红，
// 免得"解析器读不到类型"和"这类型天生不用判"混成同一个绿色空格。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'
import { skipString } from './lib-mask.mjs'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split(sep).join('/')
const ROOTP = norm(ROOT)
const ST = ROOTP + '/src-tauri'
const SKIP = new Set(['target', 'node_modules', 'dist', 'bindings', '.git', 'gen'])
const camel = (s) => s.replace(/_([a-z0-9])/g, (_, c) => c.toUpperCase())

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) {
      if (!SKIP.has(name)) walk(p, out)
    } else out.push(norm(p))
  }
  return out
}
/** 从 open 下标（指向 open 字符）走到配对闭合，返回闭合下标；找不到返回 -1 */
export function matchBalanced(src, open, a, b) {
  let d = 0
  for (let i = open; i < src.length; i++) {
    if (src[i] === a) d++
    else if (src[i] === b) {
      d--
      if (d === 0) return i
    }
  }
  return -1
}

/**
 * 剥掉注释（保留行号对齐的换行），用于"按名字采站点"的扫描。
 * 不剥的后果是实测到的：`src/composables/useTauriEvents.ts:65` 的文档注释里写着
 * `listen<SomePayload>(EVENT.FOO, …)` 的**示例**，被当成真站点采了进来
 * （§7.29 里 `// generate_handler![fake]` 是同一个洞换了个解析器）。
 */
export function stripComments(src) {
  let out = ''
  let i = 0
  while (i < src.length) {
    const c = src[i]
    if (c === '"' || c === "'" || c === '`') {
      const j = skipString(src, i)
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

// ───────── 解析器（纯函数，不吃文件系统） ─────────

/** TS：`export const EVENT = { K: 'a://b' } as const` */
export function parseTsEventTable(src) {
  const at = src.indexOf('export const EVENT')
  if (at < 0) return new Map()
  const open = src.indexOf('{', at)
  const body = src.slice(open + 1, matchBalanced(src, open, '{', '}'))
  const out = new Map()
  for (const line of body.split('\n')) {
    if (/^\s*(\/\/|\/\*|\*)/.test(line)) continue
    const m = line.match(/^\s*([A-Z0-9_]+)\s*:\s*['"]([^'"]+)['"]/)
    if (m) out.set(m[1], m[2])
  }
  return out
}

/** TS：interface / `export type X = {…}` → 字段名（`?` 记可选）；跳过注释行 */
export function parseTsTypes(src) {
  const out = new Map()
  const re = /export (?:interface|type)\s+(\w+)(?:<[^>]*>)?\s*(?:=\s*)?\{/g
  let m
  while ((m = re.exec(src))) {
    const open = src.indexOf('{', m.index)
    const close = matchBalanced(src, open, '{', '}')
    const body = src.slice(open + 1, close)
    const fields = []
    for (const line of body.split('\n')) {
      if (/^\s*(\/\/|\/\*|\*|\])/.test(line)) continue
      const f = line.match(/^\s*(?:readonly\s+)?([A-Za-z0-9_$]+)(\??)\s*:/)
      if (f) fields.push({ name: f[1], opt: f[2] === '?' })
    }
    if (!out.has(m[1])) out.set(m[1], { fields, end: close })
    re.lastIndex = close
  }
  return out
}

/** TS：`listen<T>(EVENT.K, …)` 与 `listen<T>('a://b', …)`；注释里的示例不算站点 */
export function parseListenSites(src, table) {
  const out = []
  const re = /listen(?:To)?\s*<\s*([A-Z]\w*)\s*>\s*\(\s*(?:EVENT\.(\w+)|['"]([^'"]+)['"])/g
  for (const m of stripComments(src).matchAll(re)) {
    const wire = m[2] ? table.get(m[2]) : m[3]
    out.push({ type: m[1], wire: wire || null, key: m[2] || m[3] })
  }
  return out
}

/**
 * TS：一个文件从 `@bindings/...`（ts-rs 生成目录，已 gitignore、树里根本不存在）带进来的类型名。
 * 两种形态：`import type { A, B } from '@bindings/A'` 与再导出
 * `export type { TaskStatusEvent } from '@bindings/TaskStatusEvent'`。
 * 用途不是"跳过"，而是**给跳过一个可核对的来源**：解不出的类型若既不是本地手写定义、
 * 又拿不出本文件的 codegen 出处，就是没登记的豁免 ⇒ 红（§7.14"整类缺席"的防线：豁免必须有出处）。
 * 注意：`as` 两侧都记 —— 使用点看到的是本地名。
 */
export function parseBindingsNames(src) {
  const out = new Set()
  for (const m of stripComments(src).matchAll(/(?:import|export)\s+(?:type\s+)?\{([^}]*)\}\s*from\s*['"][^'"]*bindings\/[^'"]+['"]/g)) {
    for (const part of m[1].split(',')) {
      const [imported, local] = part.trim().replace(/^type\s+/, '').split(/\s+as\s+/).map((x) => x.trim())
      for (const n of [imported, local]) if (n && /^[A-Z]\w*$/.test(n)) out.add(n)
    }
  }
  return out
}

/** TS：`import [type] { A, B as C } from '<spec>'` / `export type { A } from '<spec>'` → 命名来源表 */
export function parseNamedSources(src) {
  const out = []
  const re = /(?:^|\n)\s*(?:import|export)\s+(?:type\s+)?\{([^}]*)\}\s*from\s*['"]([^'"]+)['"]/g
  for (const m of stripComments(src).matchAll(re)) {
    const names = []
    for (const part of m[1].split(',')) {
      const p = part.trim().replace(/^type\s+/, '')
      if (!p) continue
      const [imported, local] = p.split(/\s+as\s+/).map((x) => x.trim())
      names.push({ imported: imported || local, local: local || imported })
    }
    if (names.length) out.push({ from: m[2], names })
  }
  return out
}

/**
 * codegen 出处判定：**按文件**追，不按全局名字表。
 * 全局名表的漏洞是实测出来的 —— 把 `src/api/anima.ts` 的 `@bindings/DreamPayload`
 * 改成别的模块，锚照样绿（因为 `src/types/events.ts` 还从 bindings 引着同名类型）。
 * 于是"这一处的豁免"其实由"别处的同名 import"担保 ⇒ 递归到使用点所在文件的真实来源。
 * @param index Map<rel, {bindings:Set<string>, sources:[{from,names:[{imported,local}]}]}>
 * @param resolve (spec, fromRel) => rel|null
 */
export function codegenOrigin(index, resolve, rel, name, seen = new Set()) {
  const e = index.get(rel)
  if (!e) return false
  if (e.bindings.has(name)) return true
  for (const s of e.sources) {
    const hit = s.names.find((n) => n.local === name)
    if (!hit) continue
    const target = resolve(s.from, rel)
    if (!target || seen.has(target + '#' + hit.imported)) continue
    seen.add(target + '#' + hit.imported)
    if (codegenOrigin(index, resolve, target, hit.imported, seen)) return true
  }
  return false
}

/** Rust：`pub const EVENT_X: &str = "a://b"` */
export function parseRustEventConsts(src) {
  const out = new Map()
  for (const m of src.matchAll(/pub const (EVENT_\w+)\s*:\s*&\s*str\s*=\s*"([^"]+)"/g)) out.set(m[1], m[2])
  return out
}

/**
 * Rust：emit 站点的载荷字段。两种真实形态都要认（§7.32 实测）：
 *   `app.emit(EVENT_X, json!({ "a": … }))` → 字面量 key 原样（线格式就是它）
 *   `app.emit(EVENT_X, FooPayload { … })` → 取 FooPayload 的 struct 字段，
 *     并按该 struct 的 `#[serde(rename_all = "camelCase")]` 决定线上是 snake 还是 camel
 * @param structs Map<name, {fields:[name], camel:bool}>
 * @param constWire Map<EVENT_名, 线名>
 */
export function parseEmitSites(src, structs, constWire) {
  const out = new Map() // wire -> [{keys:Set, kind}]
  const re = /(?:\bemit|\bemit_to|Emitter::emit)\s*\(/g
  let m
  while ((m = re.exec(src))) {
    const open = src.indexOf('(', m.index)
    const close = matchBalanced(src, open, '(', ')')
    if (close < 0) break
    const args = src.slice(open + 1, close)
    const ev = args.match(/(EVENT_\w+)/)
    if (ev) {
      const rest = args.slice(args.indexOf(ev[1]) + ev[1].length)
      const wireArg = rest.match(/^\s*,\s*"([^"]+)"/)
      const jAt = rest.indexOf('json!')
      const stAt = rest.search(/,\s*[&]?(?:[\w:]+::)?([A-Z]\w*)\s*\{/)
      let rec = null
      if (wireArg) rec = { kind: 'literal', keys: new Set() }
      else if (jAt >= 0 && (stAt < 0 || jAt < stAt)) {
        const bo = rest.indexOf('{', jAt)
        const body = rest.slice(bo + 1, matchBalanced(rest, bo, '{', '}'))
        rec = { kind: 'json', keys: new Set(topLevelJsonKeys(body)), spread: /(^|[^.])\.\.[^.]/.test(body) }
      } else if (stAt >= 0) {
        const tn = rest.match(/,\s*[&]?(?:[\w:]+::)?([A-Z]\w*)\s*\{/)[1]
        const st = structs.get(tn)
        // ⚠️ 零字段一律当"没读到"而不是"发了空载荷"。实测：`agent://stream` 的 emit 站点写的是
        // `YeliStreamEvent::Finish { … }` 这种**枚举变体**，结构体解析器按同名 struct 去查
        // 会捞到一条 fields=[] 的记录 ⇒ 若承认它，判据就变成"镜像里任何字段都算多余"，
        // 假红与假绿同时成立。读不出字段 ⇒ 不产出记录，交给登记表说明为什么判不了。
        if (st && st.fields.length) rec = { kind: 'struct', type: tn, keys: new Set(st.fields.map((f) => (st.camel ? camel(f) : f))) }
      } else {
        // 载荷是变量（实测形态：`let payload = json!({...}); app.emit(EVENT_X, &payload)`）。
        // 注意 args 已经剥掉最外层括号 ⇒ 变量后面可能直接到结尾，别要求那里一定有 `,`/`)`。
        const idm = rest.match(/^\s*,\s*&?([a-z_]\w*)\s*(?:[,)]|$)/)
        if (idm) rec = resolveVarPayload(src, m.index, idm[1], structs)
      }
      if (rec && (wireArg || constWire.get(ev[1]))) {
        const wire = wireArg ? wireArg[1] : constWire.get(ev[1])
        if (!out.has(wire)) out.set(wire, [])
        out.get(wire).push(rec)
      }
    }
    re.lastIndex = close
  }
  return out
}

/** Rust：`pub struct X {…}` → 字段 + 是否 camel 化（只看紧邻的属性行） */
export function parseRustStructs(src) {
  const out = new Map()
  const re = /((?:#[^\n]*\n\s*)*)pub struct (\w+)\s*\{/g
  let m
  while ((m = re.exec(src))) {
    const open = src.indexOf('{', m.index)
    const body = src.slice(open + 1, matchBalanced(src, open, '{', '}'))
    const fields = [...body.matchAll(/^\s*(?:pub\s+)?([a-z0-9_]+)\s*:/gm)].map((x) => x[1])
    if (!out.has(m[2])) out.set(m[2], { fields, camel: /rename_all\s*=\s*"camelCase"/.test(m[1]) })
    re.lastIndex = open + body.length
  }
  return out
}

/** 变量载荷回溯：`let payload = json!({…})` / `let payload = FooPayload {…}`（同一文件内向上找最近一次赋值） */
function resolveVarPayload(src, emitIndex, varName, structs) {
  const re = new RegExp(`(?:let|let\\s+mut)\\s+${varName}\\s*(?::[^=;\\n]+)?=\\s*`, 'g')
  let last = null
  let mm
  while ((mm = re.exec(src)) && mm.index < emitIndex) last = mm
  if (!last) return null
  const rest = src.slice(last.index + last[0].length)
  const jAt = rest.indexOf('json!')
  const structHead = rest.match(/^[\s&]*(?:crate::[\w:]+::)?([A-Z]\w*)\s*\{/)
  if (jAt >= 0 && jAt < 40) {
    const bo = rest.indexOf('{', jAt)
    const body = rest.slice(bo + 1, matchBalanced(rest, bo, '{', '}'))
    return { kind: 'json', keys: new Set(topLevelJsonKeys(body)), spread: /(^|[^.])\.\.[^.]/.test(body) }
  }
  const tn = structHead ? structHead[1] : null
  if (tn && structs.has(tn) && structs.get(tn).fields.length) {
    const st = structs.get(tn)
    return { kind: 'struct', type: tn, keys: new Set(st.fields.map((f) => (st.camel ? camel(f) : f))) }
  }
  return null
}

/**
 * 取 json! 对象体里的**顶层** key。
 * 必须按深度取：实测 `media://generated` 的载荷是
 * `json!({ "capability": …, "assets": [ json!({ "id":…, "width":… }) ] })`，
 * 无深度版会把资产对象的 7 个字段也当成事件载荷字段（假红 7 条）。
 */
function topLevelJsonKeys(body) {
  const keys = []
  let d = 0
  let i = 0
  while (i < body.length) {
    const c = body[i]
    if (c === '"' || c === "'" || c === '`') {
      const j = skipString(body, i)
      if (d === 0) {
        const after = body.slice(j, j + 40)
        if (/^\s*:/.test(after)) keys.push(body.slice(i + 1, j - 1))
      }
      i = j
      continue
    }
    if (c === '{' || c === '[' || c === '(') d++
    else if (c === '}' || c === ']' || c === ')') d--
    i++
  }
  return keys
}
// ───────── 夹具 ─────────

test('fixtures：两侧解析器对每种真实形态都有正例', () => {
  const table = parseTsEventTable("export const EVENT = {\n  /** payload { id, exit_code } */\n  TERMINAL_EXIT: 'terminal://exit',\n  HOOL: 'hool://a',\n} as const")
  assert.deepEqual([...table], [['TERMINAL_EXIT', 'terminal://exit'], ['HOOL', 'hool://a']], '注释行不得算事件')

  const tsIf = parseTsTypes('export interface P { id: string\n exitCode?: number\n /** nested */\n ok: boolean }\nexport type Q = { a: string }')
  assert.deepEqual(tsIf.get('P').fields.map((f) => f.name + (f.opt ? '?' : '')), ['id', 'exitCode?', 'ok'])
  assert.deepEqual(tsIf.get('Q').fields.map((f) => f.name), ['a'], 'export type 形态也要认（ts-rs 就是这么写的）')

  const sites = parseListenSites("listen<P>(EVENT.TERMINAL_EXIT, x)\nlisten<Q>('hool://a', y)\nlisten(RAW)", table)
  assert.deepEqual(sites, [{ type: 'P', wire: 'terminal://exit', key: 'TERMINAL_EXIT' }, { type: 'Q', wire: 'hool://a', key: 'hool://a' }])

  const consts = parseRustEventConsts('pub const EVENT_A: &str = "a://1";\npub const EVENT_B: &str = "b://2";')
  assert.deepEqual([...consts], [['EVENT_A', 'a://1'], ['EVENT_B', 'b://2']])

  const rs = [
    '#[derive(Serialize)]',
    '#[serde(rename_all = "camelCase")]',
    'pub struct CamelPayload {',
    '    pub turn_id: String,',
    '    pub reply_text: String,',
    '}',
    '#[derive(Serialize)]',
    'pub struct SnakePayload {',
    '    pub tool_name: String,',
    '}',
  ].join('\n')
  const st = parseRustStructs(rs)
  assert.deepEqual([...st.get('CamelPayload').fields], ['turn_id', 'reply_text'])
  assert.equal(st.get('CamelPayload').camel, true)
  assert.equal(st.get('SnakePayload').camel, false, '没有 rename_all ⇒ 线上是 snake_case')

  const e1 = parseEmitSites('let _ = app.emit(EVENT_A, json!({ "id": 1, "exitCode": c }));', st, consts)
  assert.deepEqual([...e1.get('a://1')[0].keys], ['id', 'exitCode'], 'json! 的字面量 key 原样')
  const e2 = parseEmitSites('app.emit_to(w, EVENT_A, CamelPayload { turn_id: t, reply_text: r });', st, consts)
  assert.deepEqual([...e2.get('a://1')[0].keys], ['turnId', 'replyText'], 'struct 字段按 rename_all 转成线格式')
  const e3 = parseEmitSites('app.emit(EVENT_B, SnakePayload { tool_name: n });', st, consts)
  assert.deepEqual([...e3.get('b://2')[0].keys], ['tool_name'], 'snake struct 不 camel 化')
  const e4 = parseEmitSites('app.emit(EVENT_B, json!({ "a": 1, ..extra }));', st, consts)
  assert.equal(e4.get('b://2')[0].spread, true, 'Rust 的 ..base 展开必须标出来，否则字段判定是假的')
  const e5 = parseEmitSites('app.emit(EVENT_B, json!({ "a": 1 })); // EVENT_B 不在常量表里 ⇒ 不凭空造事件', st, new Map())
  assert.equal(e5.size, 0, '常量查不到线名 ⇒ 不凭空造事件')
  const e6 = parseEmitSites('let payload = json!({ "content": c, "theme": th });\napp.emit(EVENT_A, &payload);', st, consts)
  assert.deepEqual([...e6.get('a://1')[0].keys], ['content', 'theme'], '载荷是变量 ⇒ 回溯同文件里的赋值')
  const e7 = parseEmitSites('let p = SnakePayload { tool_name: n };\napp.emit(EVENT_B, p);', st, consts)
  assert.deepEqual([...e7.get('b://2')[0].keys], ['tool_name'], '变量指向 struct ⇒ 一样能拿到线字段')
  const e8 = parseEmitSites('app.emit(EVENT_B, from_them_elsewhere);', st, consts)
  assert.equal(e8.size, 0, '解不出的载荷不许假装成"没有字段"，直接不产出（交给登记表判覆盖）')
  const e9 = parseEmitSites('app.emit(EVENT_A, json!({ "capability": c, "assets": [{ "id": 1, "width": 2 }], "n": {"deep": {"x": 1}} }));', st, consts)
  assert.deepEqual([...e9.get('a://1')[0].keys], ['capability', 'assets', 'n'], '只取顶层 key：嵌套对象/数组里的字段不算事件载荷字段')
  // 零字段的 struct 记录 = 解析器没读到东西，不许当成"发了空载荷"（agent://stream 实测形态）
  const e10 = parseEmitSites('app.emit(EVENT_B, YeliStreamEvent::Finish { finish_reason: r });', st, consts)
  assert.equal(e10.size, 0, '查不到该类型 ⇒ 不产出记录（而不是产出空字段集）')
  const e11 = parseEmitSites('pub struct NoFields {\n}\napp.emit(EVENT_B, NoFields { });', parseRustStructs('pub struct NoFields {\n}'), consts)
  assert.equal(e11.size, 0, '零字段 struct 同样不算证据')

  const bare = parseBindingsNames("import type { DreamPayload } from '@bindings/DreamPayload'\n" +
    "import { createApp } from 'vue'\n" +
    "export type { TaskStatusEvent, TaskProgressEvent as TPE } from '@bindings/TaskStatusEvent'\n" +
    "import type { Memory } from '@/types/memory'")
  assert.deepEqual([...bare].sort(), ['DreamPayload', 'TPE', 'TaskProgressEvent', 'TaskStatusEvent'],
    'codegen 出处两种形态都要认，非 bindings 模块不算；`as` 之后的本地名也要在（使用点看到的是它）')

  // 出处要按**文件**追：a 从 bindings 拿 X，b 从 a 转手拿 X ⇒ b 的 X 也算 codegen；
  // c 从别处拿同名 X 则不算（这一条正是 M2 突变暴露的洞：全局名表会替 c 担保）
  const idx = new Map([
    ['src/a.ts', { bindings: new Set(['X']), sources: parseNamedSources("import type { X } from '@bindings/X'") }],
    ['src/b.ts', { bindings: new Set(), sources: parseNamedSources("import type { X } from './a'") }],
    ['src/c.ts', { bindings: new Set(), sources: parseNamedSources("import type { X } from '@/types/other'") }],
    ['src/d.ts', { bindings: new Set(), sources: parseNamedSources("import type { X as Z } from './b'") }],
    ['src/types/other.ts', { bindings: new Set(), sources: [] }],
  ])
  const res = (spec, from) => (spec.startsWith('@/') ? 'src/' + spec.slice(2)
    : spec.startsWith('./') ? 'src/' + spec.slice(2) : 'src/' + spec) + '.ts'
  assert.equal(codegenOrigin(idx, res, 'src/b.ts', 'X'), true, '转手一道的 codegen 出处要认')
  assert.equal(codegenOrigin(idx, res, 'src/c.ts', 'X'), false, '别处来的同名类型不算 codegen 豁免')
  assert.equal(codegenOrigin(idx, res, 'src/a.ts', 'X'), true)
  assert.equal(codegenOrigin(idx, res, 'src/nope.ts', 'X'), false, '文件不在索引里 ⇒ 不豁免')
  assert.equal(codegenOrigin(idx, res, 'src/d.ts', 'Z'), true, '`as` 之后的本地名也要能顺着链追到')

  const commented = parseListenSites('/**\n * listen<SomePayload>(EVENT.FOO, e => { ... }),\n */\nlisten<P>(EVENT.TERMINAL_EXIT, x)', table)
  assert.deepEqual(commented, [{ type: 'P', wire: 'terminal://exit', key: 'TERMINAL_EXIT' }], '文档注释里的示例不得被采成站点')
  // 注释里带撇号（don't）时，"跳字符串"与"跳注释"的先后不能互相打断
  assert.deepEqual(parseListenSites("// 别听 listen<Ghost>(EVENT.TERMINAL_EXIT) 的，don't 信它\nlisten<P>(EVENT.TERMINAL_EXIT, y)", table).length, 1,
    '行注释里的示例不算站点，且注释内的撇号不得把后面真实代码吞掉')
})

// ───────── 真实仓库 ─────────

const rustFiles = walk(join(ST, 'src'), []).concat(walk(join(ST, 'crates')))
const rsTexts = rustFiles.filter((f) => f.endsWith('.rs')).map((f) => readFileSync(f, 'utf8'))
const constWire = new Map()
const structs = new Map()
for (const s of rsTexts) {
  for (const [k, v] of parseRustEventConsts(s)) constWire.set(k, v)
  for (const [k, v] of parseRustStructs(s)) if (!structs.has(k)) structs.set(k, v)
}
const emitsByWire = new Map()
for (const s of rsTexts) {
  for (const [wire, recs] of parseEmitSites(s, structs, constWire)) {
    if (!emitsByWire.has(wire)) emitsByWire.set(wire, [])
    emitsByWire.get(wire).push(...recs)
  }
}
const feFiles = walk(join(ROOTP, 'src')).filter((f) => /\.(ts|vue)$/.test(f))
const relOf = (f) => norm(f).slice(ROOTP.length + 1)
const feRel = new Set(feFiles.map(relOf))
const collapse = (p) => {
  const out = []
  for (const seg of p.split('/')) {
    if (seg === '..') out.pop()
    else if (seg !== '.' && seg !== '') out.push(seg)
  }
  return out.join('/')
}
function resolveSpec(spec, fromRel) {
  let base
  if (spec.startsWith('@/')) base = 'src/' + spec.slice(2)
  else if (spec.startsWith('./') || spec.startsWith('../')) base = collapse(fromRel.replace(/[^/]*$/, '') + spec)
  else return null
  for (const c of [base, base + '.ts', base + '.vue', base + '/index.ts']) if (feRel.has(c)) return c
  return null
}
const table = new Map()
const tsTypesAll = new Map()
const tsIndex = new Map()
const listenSites = []
for (const f of feFiles) {
  const s = readFileSync(f, 'utf8')
  const rel = relOf(f)
  for (const [k, v] of parseTsEventTable(s)) if (!table.has(k)) table.set(k, v)
  tsIndex.set(rel, { bindings: parseBindingsNames(s), sources: parseNamedSources(s) })
}
for (const f of feFiles) {
  const s = readFileSync(f, 'utf8')
  const rel = relOf(f)
  for (const [name, d] of parseTsTypes(s)) if (!tsTypesAll.has(name)) tsTypesAll.set(name, { ...d, file: rel })
  for (const x of parseListenSites(s, table)) listenSites.push({ ...x, file: rel })
}
// 每个 listen 站点先分类：本地手写定义 → 要判；拿得出 codegen 出处 → 豁免；都没有 → 孤儿（E2 要求登记）
const counts = { handwritten: 0, codegen: 0, orphan: 0 }
for (const s of listenSites) {
  if (tsTypesAll.has(s.type)) { counts.handwritten++; continue }
  if (codegenOrigin(tsIndex, resolveSpec, s.file, s.type)) { counts.codegen++; continue }
  counts.orphan++
  s.orphan = true
}

test('E1 采集器是活的：六个来源的量级都要符合实测基线', () => {
  // 实测基线（2026-09-26）：Rust .rs 170 个 / EVENT 常量 85 / TS 事件表 80 / Rust struct 368 /
  // 可读 emit 线名 38 / listen<T> 站点 42（手写 14 + codegen 豁免 25 + 孤儿 3）。地板取 ~八五折：
  // 地板过松 ⇒ 解析器少读一半也没人喊；过紧 ⇒ 正常重构就红。
  assert.ok(constWire.size >= 70, `Rust EVENT 常量只读到 ${constWire.size}（实测 85）`)
  assert.ok(table.size >= 65, `TS EVENT 表只读到 ${table.size}（实测 80）`)
  assert.ok(emitsByWire.size >= 30, `Rust emit 站点只覆盖 ${emitsByWire.size} 个事件名（实测 38，零字段记录已剔除）`)
  assert.ok(listenSites.length >= 35, `listen<T> 站点只读到 ${listenSites.length}（实测 42）`)
  assert.ok(structs.size >= 300, `Rust struct 只读到 ${structs.size}（实测 368）`)
  // codegen 面必须"看得见"：它掉下去说明 import 链解析退化，届时大半站点会静默变成孤儿
  assert.ok(counts.codegen >= 20, `codegen 出处只认到 ${counts.codegen} 个站点（实测 25）⇒ import 链解析退化`)
  assert.ok(counts.handwritten >= 12, `手写镜像只认到 ${counts.handwritten} 个站点（实测 14）⇒ 判据面在缩小`)
})

/**
 * 静态采不到载荷 emit 站点的事件，必须落进下面四条**已核实**的通道之一；
 * 凭空跳过不算判定（采集器退化时，覆盖率断言会红）。每条都带核实方式。
 */
// (2) Rust 确实发了，但载荷经变量传递、类型要跨函数推断 ⇒ 人工指定镜像的 struct，按它判
// （实测目前没有事件需要走这条通道：变量载荷都能在同文件回溯到 `let x = json!({...})`
//  或 `let x = FooPayload {…}`。保留通道，但反向断言会阻止空登记。）
const VIA_STRUCT = []
// (3) 前端自己 emit 的事件：契约在 TS 两侧，不经 Rust ⇒ 本锚不判
const FRONTEND_EMITTED = [
  { wire: 'im://message', why: 'src/core/im/router.ts:274 由前端 emit（IM 路由内部总线），Rust 侧除 events.rs:26 的常量声明外零引用' },
  { wire: 'im://status-changed', why: 'src/core/im/IMLifecycle.ts:100/110/120/127/248 由前端 emit，' +
    'IMStatusChangedEvent 也在 TS 侧声明；Rust 侧除 events.rs:27 的常量声明外零引用 ⇒ 不经 Rust' },
]
// (4) Rust 侧确实没有 emit 站点（核实方式：按常量名与线名各 grep 一遍 src-tauri，只命中常量声明）
// 实测当前为空：本轮曾把 media://generated / float://show / anima://* 四条误登记成"永不发出"，
// 是反向断言（"登记项现在能直接判定 ⇒ 该删"）逼我去核实——它们其实都有 emit 站点，只是载荷走变量。
const NEVER_EMITTED = []

// (4) 类型两侧都解得出、但**顶层字段比对本身不成立**的镜像：必须写明为什么不判
// （不登记就红；登记项过期也红。这条通道存在的意义是"判不了"要留名，不许静默跳过）
const UNJUDGED = [
  {
    wire: 'agent://stream',
    why: '载荷是 `StreamEventEnvelope { request_id, #[serde(flatten)] event: YeliStreamEvent }' +
      '（ai_chat/types.rs:109）+ 17 个内部标签变体，TS 侧镜像 `StreamEvent = StreamEventInner & { request_id?: string }`' +
      '（types/config.ts:149-167）是同样的判别式联合 ⇒ "顶层字段集合"两侧都不是良定义的，逐变体比对需要联合感知（待拍板）',
  },
]

test('E2 手写镜像声明的字段，必须真的出现在该事件的 emit 载荷里', () => {
  const findings = []
  let checked = 0
  let codegen = 0
  const unresolved = []
  for (const s of listenSites) {
    const d = tsTypesAll.get(s.type)
    if (!d) {
      // codegen 镜像由 ts-rs 从 Rust 生成 ⇒ 结构上不可能漂，豁免但**这一处**要有出处
      if (!s.orphan) { codegen++; continue }
      // 消息里必须带线名：登记表按线名匹配，漏了就等于"登记了却对不上"（假绿）
      unresolved.push(`${s.wire || s.key} → ${s.type} @${s.file}：本文件既没手写这个类型，也追不到 @bindings 出处 ⇒ 判不了又没登记`)
      continue
    }
    if (!s.wire) { unresolved.push(`${s.key} → ${s.type} @${s.file}：EVENT 表里查不到这个 key`); continue }
    let recs = emitsByWire.get(s.wire)
    const via = VIA_STRUCT.find((v) => v.wire === s.wire)
    if (!recs && via) {
      const st = structs.get(via.struct)
      if (!st || !st.fields.length) { findings.push(`${s.wire}：登记的 struct ${via.struct} 在 Rust 侧解不出字段`); continue }
      recs = [{ kind: 'struct-via', keys: new Set(st.fields.map((f) => (st.camel ? camel(f) : f))) }]
    }
    if (!recs) { unresolved.push(`${s.wire} → ${s.type}（无 emit 站点，也未登记四条通道）`); continue }
    checked++
    const emitted = new Set()
    let spread = false
    for (const r of recs) {
      if (r.keys) for (const k of r.keys) emitted.add(k)
      if (r.spread) spread = true
    }
    if (spread) continue
    for (const f of d.fields) if (!emitted.has(f.name)) findings.push(`${s.wire} (${s.type}@${d.file}) 声明了 ${f.name}，但 emit 载荷里没有`)
    for (const k of emitted) if (!d.fields.some((f) => f.name === k)) findings.push(`${s.wire} (${s.type}@${d.file}) emit 发了 ${k}，镜像里没声明（前端读不到）`)
  }
  const covered = [...FRONTEND_EMITTED, ...VIA_STRUCT, ...NEVER_EMITTED, ...UNJUDGED].map((r) => r.wire)
  const unregistered = unresolved.filter((x) => !covered.some((w) => x.includes(w)))
  assert.deepEqual(unregistered, [], `这些手写镜像没法判定且没登记理由：\n  ${unregistered.join('\n  ')}`)
  const stale = covered.filter((w) => !unresolved.some((x) => x.includes(w)))
  assert.deepEqual(stale, [], `登记表里的 ${stale.join(' ')} 现在能直接判定或已不存在 ⇒ 该删`)
  assert.ok(checked >= 10, `只判定了 ${checked} 个手写镜像站点（实测 12）⇒ 采集器退化`)
  assert.ok(codegen >= 20, `codegen 豁免只剩 ${codegen} 个站点（实测 25）⇒ @bindings import 解析退化，豁免在静默扩大`)
  assert.deepEqual(findings, [], '载荷字段契约不符')
})

test('E3 载荷里带 `..base` 展开而跳过字段判定的事件，必须为 0 或逐条登记', () => {
  const spreadWires = [...emitsByWire].filter(([, recs]) => recs.some((r) => r.spread)).map(([w]) => w).sort()
  // 展开意味着字段集合不完整 ⇒ 判"字段对得上"是假的。实测 0 条：一旦有人加 json! 展开，
  // 这里会红，届时要么补全字面量 key，要么在消息里写清为什么可以放过。
  assert.deepEqual(spreadWires, [], `这些事件的载荷用了结构体更新展开，字段判定不成立：${spreadWires.join(' ')}`)
})
