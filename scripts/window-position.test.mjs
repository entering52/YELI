// scripts/window-position.test.mjs
// 锚：窗口位置的"存了必须有人恢复"闭合契约（评审 §7.47，批次 40；结论更正见 §7.48，批次 41-42）
// 实测起点：`window_manager.rs` 的 ALL_WINDOW_LABELS 把 7 个窗口的坐标**写进配置**
// （只在关机这一处写），而前端建窗收口 `createWebviewWindow()` 不调 `restoreWindowPosition`
// —— `useWindowManager` 的 open()/prewarmWindow() 两条路径都走它。
// ❗ 当时的推论"⇒ 这三个窗口每次从默认位置弹出"是**错的**（§7.48）：它们一直在
//   `useAuxWindows.ts::afterCreate` 里恢复，收口加上恢复后变成每人恢复两遍。
//   锚红只证明"某个形状不存在"，不证明"后果发生了" —— 这条判据体系现在靠第 5 条钉唯一性。
//   hub 由 Rust 自己恢复（lib.rs 的启动路径），console-room / anima-starmap 在 SettingsView 里
//   显式恢复，deskpet 位置由前端自管（见 pos_key 的特例）。
// 这类"两端各写一半、靠运气对齐"的契约不能只靠注释（本文件第三条判据就是去核那句注释）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const WM = join(ROOT, 'src-tauri/src/window_manager.rs')
const UWM = join(ROOT, 'src/composables/useWindowManager.ts')
const read = (p) => readFileSync(p, 'utf8')

const SKIP = new Set(['node_modules', '.git', 'target', 'dist', '.claude', '.vite'])
function feFiles(dir, out = [], depth = 0) {
  if (depth > 6 || out.length > 600) return out
  for (const name of readdirSync(join(ROOT, dir))) {
    if (SKIP.has(name)) continue
    const rel = dir === '.' ? name : `${dir}/${name}`
    const st = statSync(join(ROOT, rel))
    if (st.isDirectory()) feFiles(rel, out, depth + 1)
    else if (/\.(ts|vue)$/.test(name)) out.push(rel)
  }
  return out
}

/** 建窗站点：`new WebviewWindow(` 出现在哪个文件、是否被 restore 覆盖 */
const CHOKE = 'createWebviewWindow'
/** 不经收口、自己负责恢复的站点；写清去向，避免登记表烂成随便加的口子 */
const CREATION_EXEMPT = {
  'src/composables/useDeskPet.ts': 'deskpet 位置由前端自管（读 deskpet.x/y 自己 setPosition），键名契约见本锚第 4 条',
}

function auditCreationSites(sites, chokeSrc, hasChokeRestore) {
  const problems = []
  for (const [rel, src] of sites) {
    if (!src.includes('new WebviewWindow(')) continue
    if (rel === 'src/composables/useWindowManager.ts') {
      if (!src.includes(`function ${CHOKE}(`)) problems.push(`${rel} 有 new WebviewWindow( 但不在 ${CHOKE} 里`)
      if (!hasChokeRestore) problems.push(`${rel}: ${CHOKE} 未调用 restoreWindowPosition ⇒ 经它创建的窗口永远不回位`)
      continue
    }
    const exempt = CREATION_EXEMPT[rel] !== undefined
    const explicit = /restoreWindowPosition\(/.test(src)
    if (!exempt && !explicit) problems.push(`${rel} 直接 new WebviewWindow( 却没有任何 restore 路径（既不经收口，也没显式调用，也不在登记表里）`)
    // 登记表里的文件必须**真的**是它声称的那个特例（这里曾经写成 /deskpet/.test(rel) ——
    // 文件名是 useDeskPet.ts 大写 D ⇒ 判据自己红过一次，特例登记要能被证伪）
    if (exempt && !/WINDOW_LABELS\.deskpet|'deskpet'/.test(src)) problems.push(`${rel} 登记写着 deskpet 特例，但文件里找不到它建的是 deskpet 窗口 ⇒ 该重新登记`)
  }
  return problems
}

test('1 建窗收口必须回位：createWebviewWindow 里要有 restoreWindowPosition', () => {
  const src = read(UWM)
  const body = src.slice(src.indexOf(`export function ${CHOKE}(`))
  assert.ok(body.length > 200, '读不到 createWebviewWindow 函数体 ⇒ 签名或导出方式变了，本锚在看空气')
  assert.match(body, /restoreWindowPosition\(/, `${CHOKE} 不再恢复窗口位置 ⇒ 所有经它创建的窗口每次从默认位置弹出`)
  assert.match(src, /from '@\/api\/window'/, 'restoreWindowPosition 的 import 路径丢了')
})

test('2 每个 new WebviewWindow( 站点都必须有出处：经收口、显式 restore、或登记特例', () => {
  const sites = feFiles('src').filter((f) => readFileSync(join(ROOT, f), 'utf8').includes('new WebviewWindow(')).map((f) => [f, readFileSync(join(ROOT, f), 'utf8')])
  // 批次 247 后只剩两处：收口本身 + deskpet（SettingsView 的 console-room / anima-starmap
  // 已改走收口）。数量下限只用来发现遍历被截断，不是建窗站点的台账。
  assert.ok(sites.length >= 2, `只扫到 ${sites.length} 个建窗站点（实测 2：收口 + deskpet）⇒ 遍历被截断，这条判据正在空转`)
  const chokeSrc = read(UWM)
  const hasChokeRestore = /restoreWindowPosition\(/.test(chokeSrc.slice(chokeSrc.indexOf(`export function ${CHOKE}(`)))
  assert.deepEqual(auditCreationSites(sites, chokeSrc, hasChokeRestore), [], '建窗站点与恢复路径不闭合')
  const stale = Object.keys(CREATION_EXEMPT).filter((f) => !sites.some(([rel]) => rel === f))
  assert.deepEqual(stale, [], '登记表里有已经不再建窗的文件 ⇒ 该删，别让表变成随便加的口子')
})

test('3 关机保存的 label 都必须有人恢复（Rust 侧自恢复 / 前端有同名 label）', () => {
  const wm = read(WM)
  const m = /const ALL_WINDOW_LABELS\s*:\s*&\[&str\]\s*=\s*&\[(.*?)\]/s.exec(wm)
  assert.ok(m, '读不到 ALL_WINDOW_LABELS ⇒ 定义写法变了')
  const labels = [...m[1].matchAll(/"([a-z0-9-]+)"/g)].map((x) => x[1])
  assert.ok(labels.length >= 7, `只采到 ${labels.length} 个保存位置的 label（实测 7）⇒ 采集坏了`)
  // hub 由 Rust 自己恢复；其余必须在 windowLabels.ts 里有登记（前端的唯一真相来源）
  const hubRestored = /restore_position\(\s*&?app,\s*"hub"/.test(read(join(ROOT, 'src-tauri/src/lib.rs')))
  assert.ok(hubRestored, 'lib.rs 不再恢复 hub 位置 ⇒ 主窗口每次回默认位置')
  const tsLabels = read(join(ROOT, 'src/core/windowLabels.ts'))
  const unregistered = labels.filter((l) => l !== 'hub' && !tsLabels.includes(`'${l}'`))
  assert.deepEqual(unregistered, [], `这些 label 关机时会被保存位置，但前端 label 真相源里没有它 ⇒ 没人会去恢复，存档是死的：${unregistered.join(', ')}`)
})

test('5 恢复落点只有一处：走收口创建的文件不得再自行 restore（双恢复是回归）', () => {
  // 真机日志实测（评审 §7.48）：收口加了 restore 之后，useAuxWindows 的 onCreated 还在调一次
  // ⇒ settings / chat-room / agent-space 每个都被恢复两遍。判据要把"一个窗口一条恢复路径"钉住。
  // SettingsView 原先登记为豁免（自建 console-room / anima-starmap 并自行 restore）——批次 247
  // 改走收口后该豁免失效，恢复路径重新收敛成一扇门。
  const DOUBLE_OK = {}
  const files = feFiles('src')
  const offenders = [], stale = []
  for (const rel of files) {
    const src = readFileSync(join(ROOT, rel), 'utf8')
    const viaChoke = /useWindowManager\(|prewarmWindow\(|createWebviewWindow\(/.test(src)
    const selfRestore = /restoreWindowPosition\(/.test(src)
    if (rel === 'src/composables/useWindowManager.ts') continue // 收口本身
    if (viaChoke && selfRestore && DOUBLE_OK[rel] === undefined) offenders.push(rel)
    if (DOUBLE_OK[rel] !== undefined && !(viaChoke || selfRestore)) stale.push(rel)
  }
  assert.deepEqual(offenders, [], `这些文件既走收口创建、又自己再恢复一次 ⇒ 同一窗口被恢复两遍（新增豁免必须写清理由）：${offenders.join(', ')}`)
  assert.deepEqual(stale, [], '豁免表里有已经不再相关的文件 ⇒ 该删')
  assert.deepEqual(Object.keys(DOUBLE_OK), [], '豁免表被悄悄扩大 ⇒ 逐个写理由才允许')
})

test('6 位置恢复只能发生在 created 之后：视图层不得自建窗后立刻 restore', () => {
  // 真机日志实测（批次 247）：SettingsView 打开日志中心时
  // `restore console-room: 窗口不存在（调用过早或 label 拼错）` —— `new WebviewWindow(...)`
  // 返回时 Rust 还没注册 label，紧跟其后的 restore 必然扑空，存档位置被静默丢弃。
  // `createWebviewWindow` 把 restore 放进 `tauri://created` 回调里，是唯一定位落点；
  // 视图层再自建窗 + 自己 restore，就是这条竞态的下一次复发。
  const CHOKE_FILE = 'src/composables/useWindowManager.ts'
  const offenders = []
  for (const rel of feFiles('src')) {
    if (rel === CHOKE_FILE) continue
    const src = readFileSync(join(ROOT, rel), 'utf8')
    if (src.includes('new WebviewWindow(') && src.includes('restoreWindowPosition(')) offenders.push(rel)
  }
  assert.deepEqual(offenders, [], `这些文件自建窗口又自己恢复位置 ⇒ restore 跑在窗口注册前，存档必丢；请改走 createWebviewWindow：${offenders.join(', ')}`)

  // 收口内部也要钉顺序：restore 必须在 created 回调之后，不能回到"建完立刻恢复"
  const chokeBody = readFileSync(join(ROOT, CHOKE_FILE), 'utf8')
  const createdAt = chokeBody.indexOf("once('tauri://created'")
  // 2026-12-15：createWebviewWindow 改为 await restore 后再 resolve（yeli_window 首次建窗定位不被存档回位覆盖）；
  // 两种调用形态都认，位置判定不变（restore 仍必须在 created 回调之后）。
  const restoreAt = Math.max(
    chokeBody.indexOf('void restoreWindowPosition(label)'),
    chokeBody.indexOf('await restoreWindowPosition(label)'),
  )
  assert.ok(createdAt > 0 && restoreAt > 0, '收口里的 created 回调或 restore 调用不见了 ⇒ 本判据在看空气')
  assert.ok(restoreAt > createdAt, 'restore 在 created 之前被调用 ⇒ 窗口尚未注册，位置存档必丢')
})

test('4 pos_key 的 deskpet 特例必须与前端读的键逐字一致（那句 NOTE 第一次有锚来对账）', () => {
  const wm = read(WM)
  const fn = wm.slice(wm.indexOf('fn pos_key('))
  const special = /if label == "(\w+)" \{\s*format!\("([^{]+)\.\{suffix\}"\)/.exec(fn)
  assert.ok(special, '读不到 pos_key 的 deskpet 特例 ⇒ 写法变了，那句 NOTE 就没人核了')
  const [, label, prefix] = special
  assert.equal(label, 'deskpet', `pos_key 特例的 label 是 ${label} ⇒ 登记表与前端都要重看`)
  const key = `${prefix}.${'x'}`
  const fe = readFileSync(join(ROOT, 'src/composables/useDeskPet.ts'), 'utf8')
  assert.ok(fe.includes(`'${key}'`), `前端没读 '${key}' ⇒ Rust 写的键没人读（宠物位置每次重启回默认，或写了死键）`)
  assert.ok(!fe.includes(`'window.${label}.`), `前端不该读 window.${label}.* —— Rust 侧对这个 label 写的正是 ${prefix}.*`)
})
