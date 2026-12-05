// scripts/tauri-mock-surface.test.mjs
// 全局测试 mock 的 API 面 vs 生产调用面 —— 只判「会被吞掉的那一类」。
//
// 起因（2026-09-26，评审 §7.58）：src/core/fs/TauriFileSystem.ts 具名 import 了 plugin-fs 的
// `rename`，而 tests/setup.ts 的 factory 没有这个键 ⇒ 调用即 `TypeError: rename is not a function`。
// 单看这行错没什么危险（响就好）。危险在 Database.ts 的搬迁备份把它包在
// `try { … } catch (e) { console.warn(…) }` 里 ⇒ TypeError 被咽成一行 warn ⇒
// 「旧库改名备份」这条不变量在 936 个用例全绿的状态下**一次都没有执行过**，
// 只在 vitest 的 stdout 里留下一句 `legacy backup rename failed (kept in place)`。
//
// 所以本锚的判据不是「mock 缺键就红」（缺键且调用点会响 = 安全），而是：
//   缺键 + 该文件里有至少一个不 rethrow 的 catch ⇒ 红。
// 采集器全部自己数（grep 的结论不当真数），判红前先量。
// 运行: node --test scripts/tauri-mock-surface.test.mjs  （或 npm run test:db）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, relative } from 'node:path'

const REPO = process.cwd()
const realRead = (rel) => readFileSync(join(REPO, rel), 'utf8')

// 入参是绝对目录，产出是仓库相对路径（正斜杠），两边不混用
function walk(absDir, out = []) {
  for (const e of readdirSync(absDir)) {
    if (e === 'node_modules' || e === 'dist' || e.startsWith('.')) continue
    const p = join(absDir, e)
    if (statSync(p).isDirectory()) walk(p, out)
    else if (/\.(ts|vue)$/.test(e)) out.push(relative(REPO, p).replace(/\\/g, '/'))
  }
  return out
}

// setup 文件从 vite.config.ts 的 setupFiles 读出来，不写死路径：
// 改名/增删时锚要跟着看得到，否则会静默扫一个不存在的文件 ⇒ 全员豁免。
function setupFiles() {
  const cfg = realRead('vite.config.ts')
  const m = cfg.match(/setupFiles:\s*\[([^\]]*)\]/)
  assert.ok(m, 'vite.config.ts 里找不到 test.setupFiles ⇒ 判据无从谈起')
  return [...m[1].matchAll(/['"]\.?\/?([^'"]+\.ts)['"]/g)].map(x => x[1])
}

// vi.mock('mod', () => ({ key: impl, … })) ⇒ Map<mod, Set<key>>
function mockedKeys(file) {
  const src = realRead(file)
  const out = new Map()
  const re = /vi\.mock\(\s*['"]([^'"]+)['"]\s*,\s*\(\)\s*=>\s*\(\{([\s\S]*?)\n\s*\}\)/g
  let m
  while ((m = re.exec(src))) {
    const keys = new Set()
    for (const mm of m[2].matchAll(/(?:^|[{,\s])([A-Za-z_$][\w$]*)\s*:/g)) keys.add(mm[1])
    out.set(m[1], keys)
  }
  return out
}

// catch 体里没有 throw ⇒ 异常到此为止（只 warn / 只给默认值 / 只 return null 都算）。
// 粒度是**文件**而非调用点：调用点粒度要把 try 块和字符串/模板字面量配对，判错的代价是漏报，
// 而漏报正是本锚要防的东西 —— 宁可多登记一条带理由的豁免。
function hasSwallowingCatch(src) {
  for (const m of src.matchAll(/\bcatch\b\s*(\([^)]*\))?\s*\{/g)) {
    let i = m.index + m[0].length - 1
    let depth = 0
    const body = []
    for (; i < src.length; i++) {
      const c = src[i]
      if (c === '{') depth++
      else if (c === '}') { if (--depth === 0) break }
      body.push(c)
    }
    if (!/\bthrow\b/.test(body.join(''))) return true
  }
  return false
}

// 生产侧两件事分开量，因为危险是跨文件的：
//   imported —— 谁 import 了某个 tauri 导出（Map<mod, Set<名>>）。只算在该文件里以调用形态
//     （`name(` / `new name`）出现过的名字，纯类型位置的（UnlistenFn / WindowOptions /
//     import type）运行时不存在，收了就是假缺口。
//   risky     —— 某个名字最终被谁在**吞错 catch** 附近调用。这一跳必须跨文件：
//     plugin-fs 的 rename 由 TauriFileSystem 直接 import（那个文件没有 catch），
//     真正咽掉 TypeError 的是调 getFileSystem().rename() 的 Database.ts。
//     只看 importer 的锚抓不到自己的起因，那就不是锚。
// 「这个文件里到底调没调用这个名字」的唯一判据。两处采集必须共用它：
// 之前 importer 用 `name(` 或 `new name`、caller 只用 `name(`，于是 ws.ts 的
// `new Channel<WsMessage>()`（泛型实参把 name 和 ( 隔开了）被漏掉 —— 采集器各写一份
// 谓词，正是假绿的生产方式。
const calledIn = (src, name) => new RegExp(`\\b${name}\\s*\\(|\\bnew\\s+${name}\\b`).test(src)

function importedNames(files, read) {
  const byMod = new Map()
  for (const f of files) {
    if (f.includes('__tests__')) continue
    const src = read(f)
    for (const m of src.matchAll(/import\s+(?:type\s+)?\{([^}]*)\}\s+from\s+['"]([^'"]+)['"]/g)) {
      for (const raw of m[1].split(',')) {
        const spec = raw.trim()
        if (!spec || /^type\s/.test(spec)) continue
        const name = spec.split(/\s+as\s+/)[0].trim()
        if (!calledIn(src, name)) continue
        if (!byMod.has(m[2])) byMod.set(m[2], new Set())
        byMod.get(m[2]).add(name)
      }
    }
  }
  return byMod
}

function swallowingCallers(files, name, read) {
  const hit = []
  for (const f of files) {
    if (f.includes('__tests__')) continue
    const src = read(f)
    if (!calledIn(src, name)) continue
    if (hasSwallowingCatch(src)) hit.push(f)
  }
  return hit
}

function judge(files, factoryKeys, read) {
  const offenders = []
  for (const [mod, names] of importedNames(files, read)) {
    const keys = factoryKeys.get(mod)
    if (!keys) continue
    for (const name of names) {
      if (keys.has(name)) continue
      for (const f of swallowingCallers(files, name, read)) offenders.push({ mod, name, file: f })
    }
  }
  return offenders
}

// 量到但**不红**的缺口：每条必须带 why，且必须仍被量到（修掉了还留着 = 陈旧，红）。
const REGISTERED = [
  {
    mod: '@tauri-apps/api/window', name: 'primaryMonitor', file: 'src/composables/useDeskPet.ts',
    why: '桌宠初始位置的回退分支（catch { /* 默认值 */ } ⇒ 恒落 (100,100)）。要修就得连「按 ' +
      'workArea 右下角摆放」这条行为一起测，而 useDeskPet 一个测试都没有 ⇒ 只补 mock 键是装饰性的。',
  },
  {
    mod: '@tauri-apps/api/core', name: 'Channel', file: 'src/api/ws.ts',
    why: '唯一消费者 gateway 的测试用 vi.mock("@/api/ws") 把整模块置空 ⇒ 今天不触达。真要触达就' +
      '按 new Channel() + 可写 onmessage 的契约补桩（ws.ts:43-45 是唯一用法）。',
  },
]

const SETUP = setupFiles()
const FACTORY = new Map()
for (const f of SETUP) for (const [k, v] of mockedKeys(f)) FACTORY.set(k, v)
const PROD_FILES = walk(join(REPO, 'src'))
const MEASURED = judge(PROD_FILES, FACTORY, realRead)

// ── T1 判别器自检：合成数据两向都要分得开（先证明锚有判别力，再谈它的结论）──
test('T1 判别器能分辨跨文件吞错 / 有键 / 只 rethrow / 纯类型位置 / 泛型构造', () => {
  const SYNTH = new Map([
    // alpha 的 importer：自己不带 catch —— 单看 importer 就会漏掉本锚的起因
    ['a.ts', "import { alpha, beta } from 'm'\nexport function f() { return alpha() }\nexport function g() { return beta() }"],
    // 真正的危险面：另一个文件调 alpha() 且 catch 只给默认值 ⇒ offender
    ['b.ts', 'export async function h() { try { return await alpha() } catch { return null } }'],
    // loud 缺键，但没有任何吞错调用点 ⇒ 会响亮地抛，不算缺口
    ['c.ts', "import { loud } from 'm'\nexport function f() { return loud() }"],
    ['f.ts', "import { loud } from 'm'\nexport async function f() { try { return await loud() } catch (e) { throw e } }"],
    // beta 有键 ⇒ 即便被吞也不算
    ['d.ts', "import { beta } from 'm'\nexport async function f() { try { return await beta() } catch { return null } }"],
    // 纯类型位置 ⇒ 运行时不存在
    ['e.ts', "import { type alpha } from 'm'\nexport function f(x: alpha) { return 1 }"],
    // 带泛型实参的构造（`new gen<Msg>()`）：泛型把名字和 ( 隔开了，
    // 谓词只写 `name(` 就会漏 —— 这个形状漏掉过一次真缺陷，钉在判别器里。
    ['g.ts', "import { gen } from 'm'\nexport async function f() { try { return new gen<Msg>() } catch { return null } }"],
  ])
  const read = (f) => SYNTH.get(f)
  const files = [...SYNTH.keys()]
  const caught = judge(files, new Map([['m', new Set(['beta'])]]), read)
    .map(o => `${o.mod}#${o.name}@${o.file}`).sort()
  assert.deepEqual(caught, ['m#alpha@b.ts', 'm#gen@g.ts'], `判别器分错了：${caught.join(', ') || '（一个都没抓到）'}`)
})

// ── T2 采集面非空洞（下限贴实测）+ 本轮补过的两个键必须真在 factory 里 ──
test('T2 采集面非空洞，且 rename/homeDir 两个键在场', () => {
  assert.ok(FACTORY.size >= 7, `setup 里解析到 ${FACTORY.size} 个 vi.mock 模块，低于 7（实测 9）⇒ vi.mock 解析式子漂了`)
  let names = 0
  for (const s of importedNames(PROD_FILES, realRead).values()) names += s.size
  assert.ok(names >= 350, `调用形态名字只扫到 ${names} 个，低于 350（实测 368）⇒ import/调用采集局部烂掉了`)
  const swallowing = PROD_FILES.filter(f => hasSwallowingCatch(realRead(f))).length
  assert.ok(swallowing >= 80, `只有 ${swallowing} 个生产文件带吞错 catch，低于 80（实测 86/224）⇒ catch 体配对烂掉了`)
  // 两条具名断言堵的是"形状即豁免"：mockedKeys 只认 `vi.mock('m', () => ({…}))` 一种写法，
  // factory 少解析到一个模块就走 `if (!keys) continue` 全员放行 —— 光靠模块数下限抓不到
  // "少掉的恰好是装着这两个键的那两个"。
  assert.ok(FACTORY.get('@tauri-apps/plugin-fs')?.has('rename'), 'plugin-fs 的 rename 键不见了 —— §7.58 的起因原样复发')
  assert.ok(FACTORY.get('@tauri-apps/api/path')?.has('homeDir'), 'api/path 的 homeDir 键不见了')
})

// ── T3 主判：量到的缺口必须与登记表逐条对上 ──
test('T3 缺键且会被吞的调用点，必须已修复或已登记理由', () => {
  const key = (o) => `${o.mod}#${o.name}@${o.file}`
  const measured = MEASURED.map(key).sort()
  const registered = REGISTERED.map(key).sort()
  const unknown = measured.filter(k => !registered.includes(k))
  const stale = registered.filter(k => !measured.includes(k))
  assert.deepEqual(unknown, [], `新出现的静默降级缺口（补 mock 键 + 断言那条分支，或登记理由）：\n  ${unknown.join('\n  ')}`)
  assert.deepEqual(stale, [], `登记表里有已经修掉的陈旧条目，删掉它：\n  ${stale.join('\n  ')}`)
  // 只查 why 在不在（散文质量锚判不了，长度阈值是假判据）；"登记了却没被量到"归上面
  // 那条 stale 断言管，不再重复一条永不单独红的推论。
  for (const r of REGISTERED) assert.ok(r.why, `${key(r)} 没有 why —— 豁免要留得下理由`)
})

// ── T4 补了 mock 键 ≠ 修完：那条分支必须真的有人在测 ──
test('T4 已修复的静默降级分支，测试里要真的断言到', () => {
  // 阶段三 Commit 3（2026-12-05）：原第一条「plugin-fs rename 的搬迁备份」（tests/unit/core/dbMergeRename.test.ts）随旧库合并
  // 下沉到 Rust 一并退役——前端已无任何 `fs.rename` 调用点，备份改名由 Rust `std::fs::rename` 完成，
  // 其「只改名不删除 / 什么时候绝不改名」判据在 yeli-core/src/db_merge/tests.rs 的 c01–c06（真文件改名）。
  const need = [
    { what: 'path homeDir 的 agents 目录', file: 'src/core/__tests__/SkillManager.test.ts', needles: ['agentsHomeSkillsDir', 'mockHomeDir'] },
  ]
  for (const n of need) {
    const src = realRead(n.file)
    for (const needle of n.needles) {
      assert.ok(src.includes(needle), `${n.what} 的断言不见了（缺 ${needle}）—— 光有 mock 键会让这条分支重新变成静默的`)
    }
  }
})
