// 锚：rpc_handler 的线格式契约（前端 payload ↔ Rust FrontendCmd）——评审 §7.30
// 背景：全应用只有一条 `invoke('rpc_handler', { cmd })`，命令靠 `{type:'startChatStream', …}`
// 判别。这条契约**两侧都是字符串**：Rust 侧 tag 由 serde `rename_all="camelCase"` 从变体名生成、
// 字段由 `rename_all_fields="camelCase"` 从 snake_case 生成；前端写字面量。任何一侧改名/拼错，
// 后果是**运行时反序列化失败**（`cargo` 与 `vue-tsc` 都不看这个字符串），所以只能静态钉。
// 本锚的判据：
//   W2 前端发出的每个 tag 必须是真实变体的 serde 标签；
//   W3 载荷里不得出现该变体没有的字段名（改名后前端没跟 = 字段被 serde 忽略 → 静默丢参数）；
//   W4 必填字段不得缺（缺 = 反序列化直接失败，那条功能整条坏掉）；
//   W5 凡 acl.rs 给了窗口放行的变体，前端必须真的发得出来（否则是"放行了却没人用"的死面），
//      例外必须逐条登记理由；`&[]`（fail-closed 的死命令）自动豁免。
// ⚠️ 采集器是解析器 ⇒ 先有不读仓库的夹具（`fixtures`）。上一版一次性普查在这里翻了两次车
// （把 PascalCase 变体名当 camelCase 标签 ⇒ 175 站点"全都不认识"；又漏了 camel 化 ⇒ 23 站点
// 假报"缺必填字段"），所以每条判据都配正例，且**采集数**本身要能被看住。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'
import { walk } from './lib-walk.mjs'
import { skipString } from './lib-mask.mjs'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split(sep).join('/')
const ROOTP = norm(ROOT)
const ST = ROOTP + '/src-tauri'
const snakeToCamel = (s) => s.replace(/_([a-z0-9])/g, (_, c) => c.toUpperCase())
const pascalToTag = (v) => v.charAt(0).toLowerCase() + v.slice(1)

// ───────────────────── Rust 侧：变体 + 字段 ─────────────────────

/**
 * 解析 `pub enum FrontendCmd { … }`：变体名 → 字段清单。
 * 只认本仓实际用到的三种形态：单元变体 `Name,`、结构体变体 `Name { field: Ty, }`。
 * `#[serde(default)]` / `Option<T>` 记为可选。
 */
export function parseFrontendCmd(rustSrc) {
  const at = rustSrc.indexOf('pub enum FrontendCmd')
  assert.ok(at >= 0, '找不到 pub enum FrontendCmd —— 采集器入口就错了')
  let depth = 0
  let end = -1
  for (let i = rustSrc.indexOf('{', at); i < rustSrc.length; i++) {
    if (rustSrc[i] === '{') depth++
    else if (rustSrc[i] === '}') {
      depth--
      if (depth === 0) {
        end = i
        break
      }
    }
  }
  const body = rustSrc.slice(at, end + 1)
  const out = new Map()
  let cur = null
  let pendingAttrs = []
  for (const raw of body.split('\n').slice(1, -1)) {
    const line = raw.replace(/\r$/, '')
    const am = line.match(/^\s{4,}#\[([^\]]+)\]\s*$/)
    if (am) {
      pendingAttrs.push(am[1])
      continue
    }
    const vm = line.match(/^    (?:#\[[^\]]*\]\s*)?([A-Z][A-Za-z0-9]*)\s*(\{)?\s*(?:,)?\s*$/)
    if (vm) {
      // 变体首行：`Name,`（单元）或 `Name {`
      if (cur) out.get(cur).closed = true
      cur = vm[1]
      out.set(cur, { fields: [], unit: !vm[2], closed: !!vm[2] === false, attrs: pendingAttrs })
      pendingAttrs = []
      continue
    }
    const one = line.match(/^    (?:#\[[^\]]*\]\s*)?([A-Z][A-Za-z0-9]*)\s*\{\s*(.+?)\s*\},?\s*$/)
    if (one) {
      // 单行结构体变体：`Name { a: Ty, b: Ty },` —— 不认它就会静默丢掉整个变体
      const fields = one[2]
        .split(/,(?![^<>]*>)/)
        .map((s) => s.trim())
        .filter(Boolean)
        .map((s) => s.match(/^([a-z0-9_]+)\s*:\s*(.+)$/))
        .filter(Boolean)
        .map((g) => ({ name: g[1], camel: snakeToCamel(g[1]), opt: /^Option\s*</.test(g[2].trim()) }))
      if (cur) out.get(cur).closed = true
      cur = null
      out.set(one[1], { fields, unit: false, closed: true, attrs: pendingAttrs })
      pendingAttrs = []
      continue
    }
    if (!cur) continue
    if (/^    \},?\s*$/.test(line)) {
      out.get(cur).closed = true
      cur = null
      continue
    }
    const fm = line.match(/^        ([a-z0-9_]+)\s*:\s*(.+?)\s*,?\s*$/)
    if (fm) {
      const ty = fm[2]
      const attrs = pendingAttrs.join(' ')
      out.get(cur).fields.push({
        name: fm[1],
        camel: snakeToCamel(fm[1]),
        opt: /^Option\s*</.test(ty) || /default/.test(attrs),
      })
      pendingAttrs = []
    }
  }
  return out
}

/** 解析 acl.rs `allowed_windows`：返回"对任何窗口都不放行"的变体集合（`=> &[]`） */
export function parseDeniedVariants(input) {
  // 终止符 '\n}\n' 只在 LF 下命中：工作树若是 CRLF（core.autocrlf=true 的检出、或某些编辑器写回），
  // indexOf 返回 -1 ⇒ slice 的第二参变成 -1 ⇒ 切片一路扩到文件末尾，把整个 matrix() 当成"死命令"。
  // 第二百零九批实测：同一份 acl.rs，LF 侧 4 个、CRLF 侧 66 个（W1 当场红，方向是响亮误报）。
  const aclSrc = input.replace(/\r\n/g, '\n')
  const at = aclSrc.indexOf('fn allowed_windows')
  assert.ok(at >= 0, '找不到 allowed_windows')
  const body = aclSrc.slice(at, aclSrc.indexOf('\n}\n', at))
  const denied = new Set()
  // 以 `=>` 切段：每段左侧是该臂的变体清单，右侧是窗口列表
  const parts = body.split('=>')
  for (let i = 1; i < parts.length; i++) {
    const rhs = parts[i].slice(0, parts[i].indexOf(';') < 0 ? Math.min(parts[i].length, 200) : parts[i].indexOf(';'))
    if (!/^\s*\{\s*$|^\s*\[?\s*\]?\s*$/.test(rhs) && !/^ &\[\]/.test(rhs) && !/^\s*&\[\]/.test(rhs)) continue
    const lhs = parts[i - 1]
    for (const m of lhs.matchAll(/FrontendCmd::([A-Z][A-Za-z0-9]*)/g)) denied.add(m[1])
  }
  return denied
}

/** acl.rs 测试模块里 `fn matrix()` 的变体名集合（另一张表，用来交叉核对枚举解析没漏项） */
export function parseMatrixVariants(aclSrc) {
  const at = aclSrc.indexOf('fn matrix()')
  assert.ok(at >= 0, '找不到 acl.rs 的 matrix()')
  const out = new Set()
  for (const m of aclSrc.slice(at).matchAll(/FrontendCmd::([A-Z][A-Za-z0-9]*)/g)) out.add(m[1])
  return out
}

// ───────────────────── 前端侧：invokeRpc 载荷 ─────────────────────

/** 从 index 起跳过成对符号，返回结束下标（不含）。open/close 为配对字符。 */
function skipBalanced(src, i, pairs) {
  const stack = []
  while (i < src.length) {
    const c = src[i]
    if (c === '"' || c === "'" || c === '`') {
      i = skipString(src, i)
      continue
    }
    for (const [o, cl] of pairs) {
      if (c === o) stack.push(cl)
      else if (c === cl) {
        if (stack.pop() !== cl) return i + 1
        if (!stack.length) return i + 1
      }
    }
    i++
  }
  return i
}
/** 采出文件内的具名对象绑定：`const cmd: Record<string, unknown> = { … }` ⇒ Map<name, objText> */
function collectBindings(src) {
  const out = new Map()
  const re = /^\s*(?:const|let|var)\s+([A-Za-z0-9_$]+)\s*(?::[^=\n]+)?=\s*\{/gm
  let m
  while ((m = re.exec(src))) {
    const at = src.lastIndexOf('{', m.index + m[0].length - 1)
    const end = skipBalanced(src, at, [['{', '}'], ['[', ']'], ['(', ')']])
    out.set(m[1], src.slice(at + 1, end - 1))
  }
  return out
}

/**
 * 采出一个源文件里所有 `invokeRpc(…)` 调用的**第一个实参**对象字面量。
 * 为什么要真解析而不是 grep `type:`：实测 `src/**` 里 `type:` 字面量 **175** 处，
 * 其中只有 **62** 处属于 rpc 载荷，其余 113 处是流式事件 mock、工具定义等别的带判别式的联合；
 * 而且第二实参（降级值）也是对象字面量，grep 会把它的 key 记到命令头上。
 * 载荷有三种真实形态，都要认（`tts.ts:41` 就是第三种）：
 *   A 内联 `invokeRpc<T>({ type:'x', … })`；B 泛型里含 `{}`/`;`；C 先 `const cmd = {…}` 再 `invokeRpc(cmd)`。
 * @returns [{tag, tagDynamic, keys, spread, indirect, line}]
 */
export function parseRpcSites(src) {
  const bindings = collectBindings(src)
  const out = []
  const re = /\binvokeRpc\s*(<|\()/g
  let m
  while ((m = re.exec(src))) {
    let i = m.index + m[0].length - 1
    let resp = null
    if (src[i] === '<') {
      const gs = i
      i = skipBalanced(src, i, [['<', '>'], ['(', ')'], ['[', ']'], ['{', '}']])
      resp = src.slice(gs + 1, i - 1).trim()
    }
    while (/\s/.test(src[i]) && i < src.length) i++
    if (src[i] !== '(') continue
    const argsEnd = skipBalanced(src, i, [['(', ')'], ['[', ']'], ['{', '}'], ['<', '>']])
    const args = src.slice(i + 1, argsEnd - 1)
    const trimmed = args.replace(/^\s*/, '')
    const line = src.slice(0, m.index).split('\n').length
    let obj = null
    let indirect = false
    if (trimmed[0] === '{') {
      obj = trimmed.slice(1, skipBalanced(trimmed, 0, [['{', '}'], ['[', ']'], ['(', ')']]) - 1)
    } else {
      const id = trimmed.match(/^([A-Za-z0-9_$]+)\s*(?:[,)]|$)/)
      if (id && bindings.has(id[1])) {
        obj = bindings.get(id[1])
        indirect = true
      }
    }
    if (obj === null) {
      out.push({ tag: null, tagDynamic: true, keys: [], spread: false, indirect: true, line, resp })
      continue
    }
    out.push({ ...parseObjectEntries(obj), indirect, line, resp })
  }
  return out
}

/**
 * Rust：`rpc_handler_impl` 的 match 臂 → 该臂**直接**写出的 `json!` 顶层 key。
 * 只认一跳：`FrontendCmd::X { … } => { … json!({...}) … }`。臂体取到下一条臂为止。
 * 多条 `json!`（成功/失败两种形状）→ shapes>1，判据不许拿并集糊过去。
 */
export function parseRpcArms(rustSrc) {
  const out = new Map()
  const re = /^[ \t]*FrontendCmd::([A-Z]\w*)\s*(?:\{[^{}]*\})?\s*=>/gm
  const hits = [...rustSrc.matchAll(re)]
  hits.forEach((m, k) => {
    const body = rustSrc.slice(m.index + m[0].length, k + 1 < hits.length ? hits[k + 1].index : rustSrc.length)
    const shapes = []
    for (const j of body.matchAll(/\bjson!\s*(\()/g)) {
      const open = j.index + j[0].length - 1
      const close = skipBalanced(body, open, [['(', ')'], ['[', ']'], ['{', '}'], ['<', '>']])
      const first = body.indexOf('{', open)
      if (first < 0 || first > close) continue
      const end = skipBalanced(body, first, [['{', '}'], ['[', ']'], ['(', ')']])
      shapes.push(jsonTopKeys(body.slice(first + 1, end - 1)))
    }
    const keys = new Set(shapes.flat())
    out.set(m[1], { keys, shapes: shapes.length, distinct: new Set(shapes.map((s) => [...s].sort().join(','))).size })
  })
  return out
}

/** `json!({...})` 体里的**顶层** key（深度感知；与 event-payload 同款——锚各自独立，故各留一份） */
function jsonTopKeys(body) {
  const keys = []
  let d = 0
  let i = 0
  while (i < body.length) {
    const c = body[i]
    if (c === '"' || c === "'" || c === '`') {
      const j = skipString(body, i)
      if (d === 0 && /^\s*:/.test(body.slice(j, j + 40))) keys.push(body.slice(i + 1, j - 1))
      i = j
      continue
    }
    if (c === '{' || c === '[' || c === '(') d++
    else if (c === '}' || c === ']' || c === ')') d--
    i++
  }
  return keys
}

/**
 * TS：`invokeRpc<…>` 的响应镜像。**只认内联对象字面量**形态：
 *   `<{ path: string; mediaType: string } | null>` → ['path','mediaType']
 *   `<{ tasks: MediaTask[] }>` → ['tasks']
 * 具名类型（`<PtyInfoDto[]>`）返回 null ⇒ 由 W6 的"具名镜像暂不判"分支记账，不当成通过。
 * 注意分隔符：TS 类型体用 `;` 也用 `,`，只按 `,` 切会**静默少采字段**（fs.ts:70 就是这样）。
 */
export function tsInlineResponseKeys(resp) {
  if (!resp || !resp.trim().startsWith('{')) return null
  const body = resp.trim().slice(1, skipBalanced(resp.trim(), 0, [['{', '}'], ['[', ']'], ['(', ')']]) - 1)
  const keys = []
  for (const seg of body.replace(/;/g, ',').split(',')) {
    const t = seg.trim()
    if (!t || t.startsWith('[') || t.startsWith(']')) continue
    const m = t.match(/^(['"]?)([A-Za-z0-9_$]+)\1\??\s*:/)
    if (m) keys.push(m[2])
  }
  return keys
}

/** 解析对象字面量的顶层条目：返回 {tag, tagDynamic, keys, spread} */
export function parseObjectEntries(obj) {
  const segs = []
  let cur = ''
  let d = 0
  let i = 0
  while (i < obj.length) {
    const c = obj[i]
    if (c === '"' || c === "'" || c === '`') {
      const j = skipString(obj, i)
      cur += obj.slice(i, j)
      i = j
      continue
    }
    if (c === '{' || c === '[' || c === '(') d++
    else if (c === '}' || c === ']' || c === ')') d--
    if (c === ',' && d === 0) {
      segs.push(cur)
      cur = ''
      i++
      continue
    }
    cur += c
    i++
  }
  segs.push(cur)
  const keys = []
  let tag = null
  let tagDynamic = false
  let spread = false
  for (const s of segs) {
    const t = s.trim()
    if (!t) continue
    if (t.startsWith('...')) {
      spread = true
      continue
    }
    const kv = t.match(/^(['"`])([^'"`]+)\1\s*:\s*([\s\S]*)$/) || t.match(/^([A-Za-z0-9_$]+)\s*:\s*([\s\S]*)$/)
    if (kv) {
      const key = kv.length === 4 ? kv[2] : kv[1]
      const val = kv.length === 4 ? kv[3] : kv[2]
      if (key === 'type') {
        const lit = val.trim().match(/^(['"`])([^'"`]+)\1$/)
        if (lit) tag = lit[2]
        else tagDynamic = true
      } else keys.push(key)
      continue
    }
    const sh = t.match(/^([A-Za-z0-9_$]+)$/)
    if (sh && sh[1] !== 'type') keys.push(sh[1])
  }
  return { tag, tagDynamic, keys, spread }
}

// ───────────────────── 夹具：解析器不依赖本仓 ─────────────────────

test('fixtures：两侧解析器对每种输入形态都有正例', () => {
  const rs = [
    'pub enum FrontendCmd {',
    '    StartChatStream {',
    '        request: ChatRequest,',
    '    },',
    '    ClearAllData,',
    '    ConfigSet {',
    '        key: String,',
    '        #[serde(default)]',
    '        timeout_secs: Option<u64>,',
    '        #[serde(default)]',
    '        retry: u32,',
    '    }',
    '    ProbeOneLine { x: String, y_pt: u32 },',
    '}',
    'fn after() {}',
  ].join('\n')
  const vs = parseFrontendCmd(rs)
  assert.deepEqual([...vs.keys()], ['StartChatStream', 'ClearAllData', 'ConfigSet', 'ProbeOneLine'], '四种变体形态都要认出来（含单行结构体变体）')
  assert.deepEqual(vs.get('ProbeOneLine').fields.map((f) => f.camel), ['x', 'yPt'], '单行变体的字段也要拆出来')
  assert.equal(vs.get('ProbeOneLine').unit, false)
  assert.equal(vs.get('StartChatStream').unit, false)
  assert.deepEqual(vs.get('StartChatStream').fields.map((f) => f.camel), ['request'])
  assert.equal(vs.get('ClearAllData').unit, true, '单元变体')
  const cf = vs.get('ConfigSet').fields
  assert.deepEqual(cf.map((f) => f.camel), ['key', 'timeoutSecs', 'retry'], 'snake→camel 与属性行')
  assert.deepEqual(cf.map((f) => f.opt), [false, true, true], 'Option 与 serde(default) 都算可选')
  assert.equal(pascalToTag('StartChatStream'), 'startChatStream')
  assert.equal(snakeToCamel('wait_timeout_secs'), 'waitTimeoutSecs')

  const acl = [
    'fn allowed_windows(cmd: &FrontendCmd) -> &[] {',
    '    match cmd {',
    '        FrontendCmd::AliveA { .. } | FrontendCmd::AliveB => &["hub"],',
    '        FrontendCmd::DeadA',
    '        | FrontendCmd::DeadB { .. } => &[],',
    '    }',
    '}',
  ].join('\n')
  assert.deepEqual([...parseDeniedVariants(acl)].sort(), ['DeadA', 'DeadB'], '多行 | 链 + `&[]` 判死')

  const ts = [
    "export function a() { return invokeRpc<string>({ type: 'clearAllData' }) }",
    "export function b(x: string) { return invokeRpc<{ passed: boolean; exit_code: number }>({ type: 'runProjectCommand', cmd: x, cwd: '.', timeoutSecs: 5 }) }",
    "export function c() { return invokeRpc<Foo>(\n  { type: 'mediaTestImage', group: 'image' },\n  { ok: false, message: 'x' },\n) }",
    "export function d(t: string, rest: object) { return invokeRpc<Bar>({ type: t, ...rest, taskId: '1' }) }",
    "export function e() { return invokeRpc<Baz>({ type: 'forkSessionThread', sourceSessionId: 'a', boundary: { index: 1, extra: 'y' } }) }",
    "export function f() { return otherCall({ type: 'notAnRpcSite' }) }",
    'export function g(apiUrl: string) {',
    '  const cmd: Record<string, unknown> = { type: \'ttsHotSwitchModel\', apiUrl }',
    '  return invokeRpc<void>(cmd)',
    '}',
    'export function h(x: string) {',
    '  return invokeRpc<void>({ type: \'x\', ...(x ? { a: 1 } : {}) })',
    '}',
  ].join('\n')
  const sites = parseRpcSites(ts)
  assert.equal(sites.length, 7, 'invokeRpc 的泛型/多行/第二实参/具名载荷都得正确处理，非 invokeRpc 不算站点')
  assert.deepEqual(
    sites.map((s) => s.tag),
    ['clearAllData', 'runProjectCommand', 'mediaTestImage', null, 'forkSessionThread', 'ttsHotSwitchModel', 'x'],
    'tag 只认字面量'
  )
  assert.deepEqual(sites[1].keys, ['cmd', 'cwd', 'timeoutSecs'], '泛型里的 `passed/exit_code` 不能混进来')
  assert.deepEqual(sites[2].keys, ['group'], '第二实参（降级值）的 key 不能算命令字段')
  assert.equal(sites[3].tagDynamic, true, 'type 来自变量')
  assert.equal(sites[3].spread, true, '展开 ⇒ 字段判定要让位')
  assert.deepEqual(sites[4].keys, ['sourceSessionId', 'boundary'], '嵌套对象的 key（index/extra）不能当顶层字段，但 boundary 本身是顶层字段')
  assert.equal(sites[5].indirect, true, '载荷先赋给具名 const ⇒ 仍要认出来')
  assert.deepEqual(sites[5].keys, ['apiUrl'])
  assert.equal(sites[6].spread, true, '内联展开同样标记 spread')

  // ── W6 的两个采集器：臂里的 json! key、TS 内联响应镜像 ──
  const armSrc = [
    'match cmd {',
    '    FrontendCmd::PtyList => Ok(serde_json::json!({ "items": list })),',
    '    FrontendCmd::ImageRefPath { id } => {',
    '        let v = serde_json::json!({ "path": p, "mediaType": m });',
    '        Ok(v)',
    '    }',
    '    FrontendCmd::MediaGenerate { .. } => match done {',
    '        Ok(r) => Ok(serde_json::json!({ "ok": true, "assets": a })),',
    '        Err(e) => Ok(serde_json::json!({ "ok": false, "message": e })),',
    '    },',
    '    FrontendCmd::Delegated => Ok(crate::other::handler().await?),',
    '    FrontendCmd::Ghost => Ok(Value::Null),',
    '    _ => unreachable!(),',
    '}',
  ].join('\n')
  const a = parseRpcArms(armSrc)
  assert.deepEqual([...a.get('PtyList').keys], ['items'])
  assert.deepEqual([...a.get('ImageRefPath').keys].sort(), ['mediaType', 'path'], '臂体多行也要采到（含闭包里的 json!）')
  assert.equal(a.get('MediaGenerate').distinct, 2, '成功/失败两种形状 ⇒ distinct>1，不许拿并集判定')
  assert.deepEqual([...a.get('MediaGenerate').keys].sort(), ['assets', 'message', 'ok'], '并集仍然采得到，只是不拿来判')
  assert.equal(a.get('Delegated').shapes, 0, '臂委托给别处的函数 ⇒ 一跳采不到，交给登记表')
  assert.equal(a.get('Ghost').shapes, 0, '没有 json! 的臂不算"空 key 契约"')
  assert.equal(a.size, 5, '五臂各一条，且 `_ =>` 兜底臂不造臂')

  assert.deepEqual(tsInlineResponseKeys('{ path: string; mediaType: string } | null'), ['path', 'mediaType'],
    'TS 类型体用分号分隔：只按逗号切会静默少采字段（fs.ts:70 就是这个形态）')
  assert.deepEqual(tsInlineResponseKeys('{ tasks: MediaTask[] }'), ['tasks'], '嵌套数组类型不得把元素字段当顶层')
  assert.deepEqual(tsInlineResponseKeys('{ a: 1, b: { c: 2 }, d?: string }'), ['a', 'b', 'd'], '可选标记 `?` 要吃得下')
  assert.equal(tsInlineResponseKeys('PtyInfoDto[]'), null, '具名类型不是内联镜像')
  assert.equal(tsInlineResponseKeys('void'), null)
  assert.equal(tsInlineResponseKeys(null), null)
})

// ───────────────────── 真实仓库 ─────────────────────

// 2026-12-05 `rpc.rs` 拆成 `rpc/` 目录：`FrontendCmd` 枚举在 `mod.rs`，分支体逐字搬迁到各领域文件。
// ⚠️ 分支必须**逐文件**解析、再合并：`parseRpcArms` 把每个文件的最后一条分支读到文本末尾，
//    若把多个文件拼成一份，上一文件的末分支会吞下下一个文件开头的导入/辅助函数里的 `json!`。
//    `mod.rs` 里的 `cmd @ (FrontendCmd::A { .. } | ..) => x::dispatch(..)` 是路由不是分支，不参与；
//    `tests/` 也不参与（拆分前测试里的 `match &cmd { FrontendCmd::X {..} => ..}` 会按同名覆盖生产分支，
//    这里一并纠正为只认生产分支）。
const RPC_DIR = join(ST, 'src', 'rpc')
const rpcSrc = readFileSync(join(RPC_DIR, 'mod.rs'), 'utf8')
const rpcDomainFiles = readdirSync(RPC_DIR).filter((f) => f.endsWith('.rs') && f !== 'mod.rs').sort()
const variants = parseFrontendCmd(rpcSrc)
const arms = new Map()
for (const f of rpcDomainFiles) for (const [k, v] of parseRpcArms(readFileSync(join(RPC_DIR, f), 'utf8'))) arms.set(k, v)
const denied = parseDeniedVariants(readFileSync(join(ST, 'src', 'acl.rs'), 'utf8'))
const tagOf = new Map()
for (const [v, info] of variants) {
  assert.ok(!/[A-Z]{2,}|\d/.test(v), `变体名 ${v} 含连续大写或数字 ⇒ 本锚的 pascalToTag 假设不再等价于 serde 的 camelCase，需同步`)
  const t = pascalToTag(v)
  assert.ok(!tagOf.has(t), `两个变体的 serde 标签撞车：${t}`)
  tagOf.set(t, v)
}
const feFiles = walk(join(ROOTP, 'src')).filter((f) => /\.(ts|vue|js|mjs)$/.test(f))
const sites = feFiles.flatMap((f) => parseRpcSites(readFileSync(f, 'utf8')).map((s) => ({ ...s, file: norm(f).slice(ROOTP.length + 1) })))

test('W1 采集器是活的：两侧数量与形态都符合实测基线', () => {
  assert.ok(variants.size >= 60, `只采到 ${variants.size} 个变体`)
  assert.ok(sites.length >= 63, `只采到 ${sites.length} 个 rpc 站点（实测 63）`)
  assert.ok(denied.size >= 3 && denied.size <= 10, `死命令采到 ${denied.size} 个：${[...denied].join(' ')}`)
  assert.ok(sites.filter((s) => s.tag).length >= 62, '带字面量 tag 的站点少于实测 62 ⇒ 采集器退化')
  // 两条独立文本解析对同一个集合必须给出相同答案：漏掉一类变体（如单行结构体变体）
  // 在这里就会暴露，而不是变成一个安静的"全绿"。
  // matrix() 随阶段三 Commit 1 的 acl.rs 测试外置迁到 acl/tests/mod.rs（acl.rs 自身不再含测试）
  const matrix = parseMatrixVariants(readFileSync(join(ST, 'src', 'acl', 'tests', 'mod.rs'), 'utf8'))
  assert.deepEqual(
    [...variants.keys()].filter((v) => !matrix.has(v)).sort(),
    [],
    '枚举里有、acl.rs 的 matrix() 没有 ⇒ 该变体不受任何 ACL 断言约束（评审 §7.29）'
  )
  assert.deepEqual(
    [...matrix].filter((v) => !variants.has(v)).sort(),
    [],
    'matrix() 里有、枚举解析却没有 ⇒ 要么变体已删，要么 parseFrontendCmd 漏了这种写法'
  )
})

// 第二百零九批：一次纯注释改动把这一面判红 —— 根因不是注释，是**行尾**。工作树的 acl.rs 被写成 CRLF 后，
// 切片终止符失配 ⇒ 采集范围从"allowed_windows 的函数体"静默扩成"整个文件"，死命令从 4 个变 66 个。
// 这一格钉的是"读数与检出行尾无关"，两种行尾各比一次（任一侧退化时先红在夹具那行，不许悄悄全绿）。
test('W9 采集器对行尾不敏感：同一份 acl.rs 的 LF / CRLF 两侧，死命令集合必须一致', () => {
  const raw = readFileSync(join(ST, 'src', 'acl.rs'), 'utf8')
  const lf = raw.replace(/\r\n/g, '\n')
  const crlf = lf.replace(/\n/g, '\r\n')
  assert.notEqual(lf, crlf, '夹具退化：两种行尾算出同一个串 ⇒ 这一格没有对照，先修夹具再谈读数')
  const a = [...parseDeniedVariants(lf)].sort()
  const b = [...parseDeniedVariants(crlf)].sort()
  assert.deepEqual(b, a, '两侧死命令集合不同 ⇒ parseDeniedVariants 的终止符吃行尾（失配会把切片扩到文件末尾）')
})

test('W0 变体去向必须闭合：发出的 + 判死的 + 登记的都是精确集合，谁也不多谁也不少', () => {
  const sentTags = new Set(sites.map((s) => s.tag).filter(Boolean))
  const sent = [...variants.keys()].filter((v) => sentTags.has(pascalToTag(v)))
  const reg = GRANTED_BUT_UNSENT.map((r) => r.variant)
  const dead = [...denied].filter((v) => variants.has(v))
  assert.equal(dead.length, denied.size, `acl.rs 里有 ${denied.size} 个 &[] 臂，但只有 ${dead.length} 个对得上变体 ⇒ 矩阵里留着已删的变体`)
  const unaccounted = [...variants.keys()].filter((v) => !sent.includes(v) && !dead.includes(v) && !reg.includes(v))
  const overlap = sent.filter((v) => dead.includes(v) || reg.includes(v))
  assert.deepEqual(overlap, [], `同一变体既算"已发出"又算"死/登记"：${overlap.join(' ')} ⇒ 集合判定互相偷`)
  assert.deepEqual(unaccounted, [], `这些变体既没被前端发出、也不在死命令或登记表里：${unaccounted.join(' ')}`)
  // 实测账：66 = 60 发出 + 4 判死(&[]) + 2 登记 ⇒ 任何一类数量级变化都该被上面三条抓住
  assert.equal(sent.length + dead.length + reg.length, variants.size, '账不平：三类之和必须等于变体总数')
})

test('W2 前端发出的每个 tag 都必须是真实变体的 serde 标签', () => {
  const bad = sites.filter((s) => s.tag && !tagOf.has(s.tag))
  assert.deepEqual(
    bad.map((s) => `${s.file}:${s.line} ${s.tag}`),
    [],
    '这些 rpc 站点发的 type 不是任何变体的标签 ⇒ 运行时反序列化必然失败'
  )
})

/** 逐站点比对字段：返回 {extras, missing, dynamic}；拆成两条测试判，别让先红的遮住后一条 */
function wireFieldFindings() {
  const extras = []
  const missing = []
  let dynamic = 0
  for (const s of sites) {
    const v = tagOf.get(s.tag)
    if (!v) continue
    const info = variants.get(v)
    if (s.tagDynamic || s.spread) {
      dynamic++
      continue
    }
    if (info.unit) {
      if (s.keys.length) extras.push(`${s.file}:${s.line} ${s.tag} 是单元变体却带 ${s.keys.join(',')}`)
      continue
    }
    const known = new Set(info.fields.map((f) => f.camel))
    for (const k of s.keys) if (!known.has(k)) extras.push(`${s.file}:${s.line} ${s.tag} 出现该变体没有的字段 ${k}`)
    const have = new Set(s.keys)
    for (const f of info.fields) if (!f.opt && !have.has(f.camel)) missing.push(`${s.file}:${s.line} ${s.tag} 缺必填 ${f.camel}`)
  }
  return { extras, missing, dynamic }
}

test('W3 载荷里不得出现该变体没有的字段名（改名/拼错＝参数被忽略或整条失败）', () => {
  assert.deepEqual(wireFieldFindings().extras, [])
})

test('W4 必填字段不得缺席（缺 = 反序列化直接失败，整条功能坏掉）', () => {
  const { missing, dynamic } = wireFieldFindings()
  assert.deepEqual(missing, [])
  // 采集器退化保护：让位（动态 tag / 展开构造）的站点实测只有 1 处；数量级涨了说明解析退化，
  // 那时"0 问题"是假的。
  assert.ok(dynamic <= 4, `载荷动态构造的站点有 ${dynamic} 处，超出实测数量级 ⇒ 先怀疑采集器`)
})

/**
 * W5 登记表：ACL 给了窗口放行、前端却发不出来的变体。每条都必须写清"为什么留着"；
 * 反向断言保证登记项不会烂成空壳（对齐 doc-refs 的 REGISTERED / event-contract 的 GAPS）。
 */
const GRANTED_BUT_UNSENT = [
  {
    variant: 'GetAllMcpTools',
    why: 'CLAUDE.md → docs/架构.md 的 MCP/工具发现段（2026-09-27 起细则在 docs/，此处不再按行号引）：MCP 工具发现已自驱动（stream.rs 注入段 cache miss 时惰性枚举写缓存），核心对话路径不再依赖前端先调用；`enumerate_mcp_tools`/`mcp_cache_key` 在 agent_loop.rs 共用。待拍板：要不要把 ACL 收成 &[]',
  },
  {
    variant: 'SubmitDelegationResult',
    why: 'docs/superpowers/plans/2026-08-03-async-delegation.md:16/91 断掉了 Rust 侧唯一 wait 点、只保留 handler（rpc.rs:431 仍 notify DelegationWaiters，lib.rs:280 仍 manage）。实测：前端零引用 + wait 侧已断 ⇒ 这条现在是"放行 3 窗口却没人发也没人等"的死面。待拍板：收成 &[] 还是重新接线',
  },
]

test('W5 放行了却没人发的变体必须逐条登记理由', () => {
  const sentTags = new Set(sites.map((s) => s.tag).filter(Boolean))
  const unsent = [...variants.keys()].filter((v) => !denied.has(v) && !sentTags.has(pascalToTag(v))).sort()
  const reg = GRANTED_BUT_UNSENT.map((r) => r.variant).sort()
  assert.deepEqual(
    unsent.filter((v) => !reg.includes(v)),
    [],
    `这些变体在 ACL 里被放行、前端却没有任何 rpc 站点发得出来：${unsent.filter((v) => !reg.includes(v)).join(' ')} ⇒ 收权限或补调用点，或登记理由`
  )
  assert.deepEqual(
    reg.filter((v) => !unsent.includes(v)),
    [],
    `登记项 ${reg.filter((v) => !unsent.includes(v)).join(' ')} 现在前端已能发出 ⇒ 该删了`
  )
  for (const r of GRANTED_BUT_UNSENT) assert.ok(r.why.length > 20, `${r.variant} 的登记理由太空`)
})

/**
 * W6：响应侧契约 —— 前端 `invokeRpc<{…}>` 的内联镜像 ↔ `rpc.rs` 臂里手写的 `json!` key。
 * W2–W4 管的是**请求**（前端发的参数 Rust 认不认）；这是另一半：Rust 用 `json!` 手写返回 key，
 * 前端把同一张表手抄一遍，两侧都是字符串 ⇒ 改名/漏字段编译期无感，运行时表现为 `undefined`
 * （而 `undefined !== 0` 恒真这类判断会把成功判成失败 —— 见 `verification.ts:248`）。
 *
 * 判定边界是**明写**的，不是静默空格：
 *  - 内联对象镜像 + 臂体一跳可解析 ⇒ 逐字段双向比对；
 *  - 镜像内联但臂两跳以上 ⇒ 必须落在 RESPONSE_INDIRECT 里并指出去向（含反向断言，登记烂了也红）；
 *  - 具名类型镜像（实测 22 个站点）⇒ 本锚**不判**：Rust 侧多半是 `to_value(推断类型)`，
 *    静态文本够不着。这条边界由下面 `named >= 18` 的地板盯着 —— 分类器退化时它会红。
 */
const RESPONSE_INDIRECT = [
  {
    tag: 'runProjectCommand',
    why: '两跳：`rpc.rs` 臂 → `orchestrator::commands::run_project_command` → `command_result()`（yeli-core）。' +
      'key 清单 {passed,stdout,stderr,exit_code} 由 Rust 侧测试 `command_result_wire_keys_are_exact_and_snake_case` 钉住；' +
      '`exit_code` 是全仓 IPC 响应里唯一不走 camelCase 的字段，那条测试的注释写明了为什么不许"顺手规范化"',
  },
]

test('W6 内联响应镜像必须与 rpc 臂手写的 json key 逐字段对上', () => {
  const findings = []
  const indirectTags = new Set()
  let judged = 0
  let named = 0
  for (const s of sites) {
    if (!s.tag) continue
    const mirror = tsInlineResponseKeys(s.resp)
    if (mirror === null) {
      if (/^[A-Z]/.test((s.resp || '').trim())) named++
      continue
    }
    const variant = tagOf.get(s.tag)
    if (!variant) { findings.push(`${s.tag} @${s.file}:${s.line}：tag 不是真实变体（W2 已判，这里跳过）`); continue }
    const arm = arms.get(variant)
    if (!arm || !arm.shapes) {
      indirectTags.add(s.tag)
      if (!RESPONSE_INDIRECT.some((r) => r.tag === s.tag))
        findings.push(`${s.tag} @${s.file}:${s.line}：响应镜像是内联对象，但臂里采不到 json! ⇒ 要么补进 RESPONSE_INDIRECT 并写清 key 在哪，要么镜像与臂直接对得上`)
      continue
    }
    if (arm.distinct > 1) {
      indirectTags.add(s.tag)
      if (!RESPONSE_INDIRECT.some((r) => r.tag === s.tag))
        findings.push(`${s.tag}：臂里有 ${arm.distinct} 种不同的 json! 形状（成功/失败分支），并集判定不成立 ⇒ 登记后逐分支处理`)
      continue
    }
    judged++
    const emitted = arm.keys
    for (const k of mirror) if (!emitted.has(k)) findings.push(`${s.tag} (${s.file}:${s.line}) 镜像声明了 ${k}，但臂里没发这个 key`)
    for (const k of emitted) if (!mirror.includes(k)) findings.push(`${s.tag} (${s.file}:${s.line}) 臂发了 ${k}，镜像里没声明（前端读不到）`)
  }
  const reg = RESPONSE_INDIRECT.map((r) => r.tag)
  for (const t of reg) if (!indirectTags.has(t) && !sites.some((s) => s.tag === t))
    findings.push(`登记项 ${t} 现在已能直接判定或前端已不发了 ⇒ 该删`)
  assert.deepEqual(findings, [], '响应载荷契约不符')
  // 实测：内联镜像 4 处，其中 3 处一跳可判；具名镜像 22 处（不判，但分类器一退化这个数就掉）
  assert.ok(judged >= 3, `一跳可判的内联响应镜像只剩 ${judged} 处（实测 3）⇒ 臂采集器退化`)
  assert.ok(named >= 18, `具名响应镜像只剩 ${named} 处（实测 22）⇒ invokeRpc 泛型采集退化，边界在悄悄缩小`)
  assert.ok(arms.size >= 60, `只采到 ${arms.size} 个 rpc 臂`)
})
