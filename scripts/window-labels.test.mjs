// 锚：窗口 label 的"全集"必须闭合（评审 §7.31）
// 起因：acl.rs 的穷举拒绝测试靠一个手写清单 ALL_WINDOWS 枚举窗口 —— 与评审 §7.29 抓到的
// `matrix()` 同一族缺陷：**驱动判据的集合自己没人核**。实测本仓真有 9 个窗口
//（capabilities 9 个 label；`src/core/windowLabels.ts` 8 个 + `tauri.conf.json` 的 splash +
//  Rust 常量 `FLOAT_WINDOW_LABEL = "float-overlay"` 补齐成 9），而 ALL_WINDOWS 只列了 7 个
// ⇒ `float-overlay`（由 show_float 工具 = LLM 可控创建）与 `splash` 的"拒绝方向"**从未被证明过**。
// 运行时不是漏洞：`window_allows_app_cmd` 用 allowed_windows(cmd).contains(label)，未列即拒。
// 真正的债两条，都可证 ——
//   ① 证明覆盖缺块：ALL_WINDOWS 只列 7 个 ⇒ 66 变体 × 9 窗口 = 594 条"该拒"里只跑过 462 条，
//      float-overlay 那 66 条一条都没断言过（今天靠得住是因为代码写对了，不是因为有人证明过）；
//   ② 合法授权被误判：label 合法性断言拿 ALL_WINDOWS 当真值 ⇒ 正经把命令授给 float-overlay，
//      红消息是"不在已知窗口集中（拼写错误?）"，而错误的修法看起来像"把这行删掉"。
// 本锚把五处 label 来源做成一个闭合集合，双向核三张表（capability 面 / ALL_WINDOWS / 声明长度）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'
import { walk } from './lib-walk.mjs'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split(sep).join('/')
const ROOTP = norm(ROOT)
const ST = ROOTP + '/src-tauri'

// ────────────────────────── 解析器（纯函数） ──────────────────────────

/** `export const WINDOW_LABELS = { a: 'label-a', /** doc *\/ b: 'label-b' } as const` */
export function parseTsWindowLabels(src) {
  const at = src.indexOf('export const WINDOW_LABELS')
  if (at < 0) return []
  const end = src.indexOf('}', at)
  const body = src.slice(at, end)
  const out = []
  for (const line of body.split('\n')) {
    const m = line.match(/^\s*[A-Za-z0-9_$]+\s*:\s*['"]([\w-]+)['"]/)
    if (m) out.push(m[1])
  }
  return out
}

/** tauri.conf.json：v2 的 app.windows[].label（v1 的顶层 windows 也一并认） */
export function parseConfWindows(conf) {
  const list = conf?.app?.windows ?? conf?.windows ?? []
  return list.map((w) => w.label).filter((l) => typeof l === 'string')
}

/** Rust：`pub const XXX_LABEL: &str = "float-overlay";`（含带 #[allow] 之类前缀行） */
export function parseRustLabelConsts(src) {
  const out = []
  for (const m of src.matchAll(/(?:pub\s+)?const\s+([A-Z0-9_]*LABEL[A-Z0-9_]*)\s*:\s*&str\s*=\s*"([\w-]+)"/g)) {
    out.push({ name: m[1], value: m[2] })
  }
  return out
}

/** capability JSON 的 windows 数组 */
export function parseCapabilityWindows(obj) {
  return Array.isArray(obj?.windows) ? obj.windows.filter((w) => typeof w === 'string') : []
}

/**
 * 把 capability 的 windows 拆成静态 label 与动态窗口池通配（`<base>-*`）。
 * 通配不是"没人建的死窗口"，而是按前缀覆盖的窗口池授权（如 float-overlay-1..7）；
 * 它的合法性由 L2 对照基础 label 是否在窗口全集中判定。
 */
export function splitCapabilityWindows(windows) {
  const labels = []
  const wildcards = []
  for (const w of windows) {
    if (w.endsWith('-*') && w.length > 2) {
      wildcards.push({ pattern: w, base: w.slice(0, -2) })
    } else {
      labels.push(w)
    }
  }
  return { labels, wildcards }
}

/** acl.rs 的 ALL_WINDOWS：返回 {labels, declaredCount}，declaredCount 是 `[&str; N]` 里的 N */
export function parseAclAllWindows(src) {
  const at = src.indexOf('const ALL_WINDOWS')
  if (at < 0) return { labels: [], declaredCount: -1 }
  const declared = Number(src.slice(at).match(/\[\s*&str\s*;\s*(\d+)\s*\]/)?.[1] ?? -1)
  const end = src.indexOf('];', at)
  const body = src.slice(at, end)
  const labels = []
  for (const line of body.split('\n')) {
    if (/^\s*(\/\/|\/\*|\*)/.test(line)) continue
    const m = line.match(/^\s*"([\w-]+)"\s*,?\s*$/)
    if (m) labels.push(m[1])
  }
  return { labels, declaredCount: declared }
}

// ────────────────────────── 夹具 ──────────────────────────

test('fixtures：五处来源的解析各有正例，且注释/形态不会造出幽灵 label', () => {
  const ts = [
    'export const WINDOW_LABELS = {',
    "  hub: 'hub',",
    "  chatRoom: 'chat-room',",
    '  /** Agent 浮窗（show_float 工具） */',
    "  floatOverlay: 'float-overlay',",
    "} as const",
    "export const OTHER = { nope: 'not-a-label-source' } as const",
  ].join('\n')
  assert.deepEqual(parseTsWindowLabels(ts), ['hub', 'chat-room', 'float-overlay'], '块内注释行不得算 label')

  assert.deepEqual(parseConfWindows({ app: { windows: [{ label: 'hub' }, { title: 'no label' }, { label: 'splash' }] } }), ['hub', 'splash'])
  assert.deepEqual(parseConfWindows({ windows: [{ label: 'legacy-v1' }] }), ['legacy-v1'], 'v1 形态也要认（否则整个来源为空）')
  assert.deepEqual(parseConfWindows({ app: {} }), [], '没有 windows 时返回空，不抛')

  const rs = ['pub const FLOAT_WINDOW_LABEL: &str = "float-overlay";', 'const MAIN_WINDOW_LABEL: &str = "hub";', 'pub const NOT_A_LABEL: u32 = 7;'].join('\n')
  assert.deepEqual(parseRustLabelConsts(rs), [
    { name: 'FLOAT_WINDOW_LABEL', value: 'float-overlay' },
    { name: 'MAIN_WINDOW_LABEL', value: 'hub' },
  ])

  assert.deepEqual(parseCapabilityWindows({ windows: ['hub', 'deskpet'] }), ['hub', 'deskpet'])
  assert.deepEqual(parseCapabilityWindows({}), [], '缺 windows ⇒ 空')

  assert.deepEqual(
    splitCapabilityWindows(['hub', 'float-overlay', 'float-overlay-*']),
    {
      labels: ['hub', 'float-overlay'],
      wildcards: [{ pattern: 'float-overlay-*', base: 'float-overlay' }],
    },
    '动态窗口池通配（后缀 -*）与静态 label 要拆开'
  )

  const acl = [
    '    /// 说明提到 "ghost-in-doc"',
    '    const ALL_WINDOWS: [&str; 3] = [',
    '        "hub",',
    '        // "commented-out",',
    '        "float-overlay",',
    '        "splash",',
    '    ];',
  ].join('\n')
  const got = parseAclAllWindows(acl)
  assert.deepEqual(got.labels, ['hub', 'float-overlay', 'splash'], '文档注释与注释行里的 label 不算')
  assert.equal(got.declaredCount, 3)
})

// ────────────────────────── 真实仓库 ──────────────────────────

const capFiles = walk(join(ST, 'capabilities')).filter((f) => f.endsWith('.json'))
const capLabels = new Set()
const capWildcards = []
const capOfLabel = new Map()
for (const f of capFiles) {
  const j = JSON.parse(readFileSync(f, 'utf8'))
  const { labels, wildcards } = splitCapabilityWindows(parseCapabilityWindows(j))
  for (const w of labels) {
    capLabels.add(w)
    if (!capOfLabel.has(w)) capOfLabel.set(w, [])
    capOfLabel.get(w).push(norm(f).slice(ROOTP.length + 1))
  }
  for (const w of wildcards) {
    capWildcards.push({ ...w, file: norm(f).slice(ROOTP.length + 1) })
  }
}
const tsLabels = new Set(parseTsWindowLabels(readFileSync(join(ROOTP, 'src/core/windowLabels.ts'), 'utf8')))
const confLabels = new Set(parseConfWindows(JSON.parse(readFileSync(join(ST, 'tauri.conf.json'), 'utf8'))))
const rustConsts = walk(join(ST, 'src'), []).concat(walk(join(ST, 'crates')))
  .filter((f) => f.endsWith('.rs'))
  .flatMap((f) => parseRustLabelConsts(readFileSync(f, 'utf8')))
// ALL_WINDOWS 随阶段三 Commit 1 的 acl.rs 测试外置迁到 acl/tests/mod.rs
const acl = parseAclAllWindows(readFileSync(join(ST, 'src', 'acl', 'tests', 'mod.rs'), 'utf8'))

/**
 * "真实存在的窗口" = 会被**建出来**的窗口：前端 WINDOW_LABELS（`new WebviewWindow(label,…)`
 * 全部取自它）∪ tauri.conf.json 的窗口 ∪ Rust 侧用 `*LABEL` 常量建的窗口。
 * capabilities 不在这个并集里，它是"授权面"，被 L2 双向核对（多一份 = 失效配置，少一份 = 死窗口）。
 */
const universe = new Set([...tsLabels, ...confLabels, ...rustConsts.map((c) => c.value)])

test('L1 采集器是活的：五个来源都读到东西，且数量符合实测基线', () => {
  assert.ok(capFiles.length >= 8, `只读到 ${capFiles.length} 份 capability`)
  assert.ok(capLabels.size >= 9, `capability 里只读到 ${capLabels.size} 个窗口 label`)
  assert.ok(tsLabels.size >= 8, `WINDOW_LABELS 只读到 ${tsLabels.size} 个`)
  assert.ok(confLabels.size >= 1, `tauri.conf.json 只读到 ${confLabels.size} 个窗口`)
  assert.ok(rustConsts.length >= 1, 'Rust 侧一个 *LABEL 常量都没读到 —— 解析器或遍历坏了')
  assert.ok(acl.labels.length >= 9, `acl.rs 的 ALL_WINDOWS 只读到 ${acl.labels.length} 个`)
  assert.equal(acl.labels.length, acl.declaredCount, `ALL_WINDOWS 数组长度与声明的 [&str; ${acl.declaredCount}] 不符`)
  assert.equal(universe.size, 9, `窗口全集实测应为 9，现在 ${universe.size}：${[...universe].join(' ')}`)
})

test('L2 窗口全集、capability 授权面、acl.rs 穷举清单三者必须一一对上', () => {
  const miss = (set) => [...universe].filter((l) => !set.has(l)).sort()
  const extra = (set) => [...set].filter((l) => !universe.has(l)).sort()
  const coveredByWildcard = (label) => capWildcards.some((w) => label.startsWith(`${w.base}-`))
  const missingCaps = [...universe].filter((l) => !capLabels.has(l) && !coveredByWildcard(l)).sort()
  // (a) 每个会被建出来的窗口都得有 capability，否则它 invoke 不动任何 app 命令 = 建出来是死窗口
  assert.deepEqual(missingCaps, [], `这些窗口没有任何 capability 授权：${missingCaps.join(' ')}`)
  // (b) capability 里出现却没人建的窗口 = 失效配置（deny-by-default 下不会报错，只会一直躺着）
  assert.deepEqual(extra(capLabels), [], `这些 capability 放行的是没人建的窗口：${extra(capLabels).join(' ')}`)
  // (b2) 动态窗口池通配：基础 label 已在窗口全集中即视为合法授权；否则同样是失效配置
  const badWildcards = capWildcards
    .filter((w) => !universe.has(w.base))
    .map((w) => `${w.pattern}@${w.file}`)
    .sort()
  assert.deepEqual(
    badWildcards,
    [],
    `这些动态窗口池通配的基础 label 不在窗口全集里（失效配置）：${badWildcards.join(' ')}`
  )
  // (c) acl.rs 的穷举拒绝测试只遍历 ALL_WINDOWS ⇒ 漏一个真实窗口就等于没证明它被拒
  assert.deepEqual(miss(new Set(acl.labels)), [], `这些真实窗口不在 acl.rs 的 ALL_WINDOWS 里：${miss(new Set(acl.labels)).join(' ')} ⇒ 拒绝方向从未被穷举证明（§7.31）`)
  assert.deepEqual(extra(new Set(acl.labels)), [], `ALL_WINDOWS 里有窗口全集之外的 label：${extra(new Set(acl.labels)).join(' ')} ⇒ 拼写错误或窗口已删`)
})

test('L3 label 命名与拼写形态受控：不能有空白/大小写/斜杠之类的伪 label', () => {
  for (const l of universe) {
    assert.match(l, /^[a-z][a-z0-9-]*$/, `窗口 label ${JSON.stringify(l)} 不符合 kebab 小写形态`)
  }
  assert.ok(universe.size >= 9, `全集只有 ${universe.size} 个窗口`)
})

test('L4 Rust 侧用常量当 label 的，常量值必须真的落在窗口全集里', () => {
  const bad = rustConsts.filter((c) => !universe.has(c.value))
  assert.deepEqual(bad.map((c) => `${c.name}="${c.value}"`), [], '常量指向了一个没人授权的窗口')
  for (const c of rustConsts) {
    assert.ok(capOfLabel.has(c.value), `${c.name}="${c.value}" 这个窗口没有 capability ⇒ 建出来也调不到任何命令`)
  }
})
