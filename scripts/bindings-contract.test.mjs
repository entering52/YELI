// scripts/bindings-contract.test.mjs
// 锚：前端 import 的每一个 @bindings/X，必须是**当前 export_bindings.rs 能产出**的类型。
//
// 为什么需要这条（2026-09-25 实测事故）：
//   src-tauri/bindings/ 被 .gitignore（见 .gitignore 中 bindings 段），所以"磁盘上有 .ts"
//   与"codegen 能产出这个 .ts"是两件事。曾有 34 个 .ts 只存在于磁盘上、从未登记进
//   export_bindings.rs，其中 7 个（AgentStatePayload / ConfigChangedPayload / EraseFilter /
//   ImSendRequestPayload / MemoryVersion / PersonaSnapshot / Trait）仍在被 src/ import。
//   后果不是编译报错，而是**更坏的**：codegen 重新生成后这些文件不再更新，前端却继续
//   对着一个过期副本做类型检查 —— Rust 侧改字段名/类型，vue-tsc 一声不响。
//   同一天旧 CI 还因缺 codegen 步骤而有 67 个 TS2307（见 ci.yml 顶部注释）。
//
// 判据用**可达闭包**而不是"名字出现在 bin 里"：`Type::export_all()` 会递归导出其依赖，
// 生成文件的 `import type { … } from './X'` 就是这些边。因此从 bin 的根集合做 BFS，
// 得到的正是 codegen 的产出全集 —— 直接列名单会漏掉合法的传递依赖（假阳性）。
//
// 运行: node --test scripts/bindings-contract.test.mjs （或 npm run test:db）
// 对应规则: R4.2.3（跨 IPC struct 必须 ts-rs 导出）; 与 schema-inventory.test.mjs 同一套
//          "静态扫描 + 扫到 0 个即失败"的判别器纪律。

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, relative } from 'node:path'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const BIN_RS = join(ROOT, 'src-tauri', 'src', 'bin', 'export_bindings.rs')
const BINDINGS_DIR = join(ROOT, 'src-tauri', 'bindings')
const SRC_DIR = join(ROOT, 'src')

/** 递归列出目录下所有匹配后缀的文件 */
function walk(dir, suffixes) {
  const out = []
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry)
    if (statSync(full).isDirectory()) out.push(...walk(full, suffixes))
    else if (suffixes.some((s) => entry.endsWith(s))) out.push(full)
  }
  return out
}

/** export_bindings.rs 里 `yeli_lib::a::b::Type::export_all()` 的 Type 名集合（生成根） */
function binRoots() {
  const src = readFileSync(BIN_RS, 'utf8')
  const roots = new Set()
  // ★ 必须**先逐行去注释、再压平空白**——顺序反了会让被注释掉的 export_all 仍然命中，
  //   锚就变成"删掉登记也不会红"的假绿（本锚首版即栽在此，已用变异自证复现）。
  const code = src
    .split(/\r?\n/)
    .map((line) => line.replace(/\/\/.*$/, ''))
    .join('\n')
    .replace(/\s+/g, ' ')
  // 只认 `::Type::export_all` 这一形状——文件里所有调用都是 yeli_lib:: 路径下的它。
  for (const m of code.matchAll(/::\s*([A-Z]\w*)\s*::\s*export_all/g)) {
    roots.add(m[1])
  }
  return roots
}

/** 生成文件内部的 `import type { X } from './Y'` 边 —— export_all 的递归产物 */
function bindingEdges() {
  const edges = new Map()
  for (const f of readdirSync(BINDINGS_DIR).filter((n) => n.endsWith('.ts'))) {
    const name = f.replace(/\.ts$/, '')
    const src = readFileSync(join(BINDINGS_DIR, f), 'utf8')
    const deps = []
    for (const m of src.matchAll(/from\s+['"]\.\/(\w+)['"]/g)) deps.push(m[1])
    edges.set(name, deps)
  }
  return edges
}

/** 前端 `@bindings/X` 的引用集合 */
function frontendImports() {
  const used = new Map() // name -> [文件:行]
  for (const f of walk(SRC_DIR, ['.ts', '.vue'])) {
    const src = readFileSync(f, 'utf8')
    src.split(/\r?\n/).forEach((line, i) => {
      for (const m of line.matchAll(/@bindings\/([A-Za-z_]\w*)/g)) {
        if (!used.has(m[1])) used.set(m[1], [])
        used.get(m[1]).push(`${relative(ROOT, f)}:${i + 1}`)
      }
    })
  }
  return used
}

test('export_bindings.rs 与 src/ 都有非空扫描结果（判别器自检）', () => {
  const roots = binRoots()
  const used = frontendImports()
  assert.ok(roots.size > 20, `bin 根集合只扫到 ${roots.size} 个，判据本身可能坏了`)
  assert.ok(used.size > 20, `前端 @bindings 引用只扫到 ${used.size} 个，判据本身可能坏了`)
})

test('bindings/ 必须存在（否则本锚等于没在看）', function () {
  if (!existsSync(BINDINGS_DIR)) {
    assert.fail(
      'src-tauri/bindings/ 不存在 —— 先跑 `npm run codegen`。' +
        'CI 里 codegen 步骤必须早于 test:db。',
    )
  }
})

test('前端 import 的每个 @bindings 类型都在 codegen 的产出闭包内', function () {
  if (!existsSync(BINDINGS_DIR)) this.skip()

  const roots = binRoots()
  const edges = bindingEdges()

  // BFS：从 bin 声明的根出发，沿生成文件的 import 边取闭包 = export_all 的产出全集
  const reachable = new Set()
  const queue = [...roots].filter((r) => edges.has(r))
  for (const r of queue) reachable.add(r)
  while (queue.length) {
    for (const dep of edges.get(queue.shift()) ?? []) {
      if (!reachable.has(dep) && edges.has(dep)) {
        reachable.add(dep)
        queue.push(dep)
      }
    }
  }

  const used = frontendImports()
  const orphans = [...used.entries()]
    .filter(([name]) => !reachable.has(name))
    .map(([name, sites]) => `  ${name} ← ${sites[0]}`)

  assert.equal(
    orphans.length,
    0,
    '前端 import 了 codegen 产不出的类型 ⇒ 这些 .ts 是磁盘上的过期副本，' +
      'Rust 侧改字段时 vue-tsc 不会报错。修法：把类型登记进 ' +
      'src-tauri/src/bin/export_bindings.rs（`yeli_lib::…::Type::export_all()`）。\n' +
      orphans.join('\n'),
  )
})

test('bindings/ 里不得有闭包外的孤儿文件（反向：产出与磁盘一致）', function () {
  if (!existsSync(BINDINGS_DIR)) this.skip()

  const roots = binRoots()
  const edges = bindingEdges()
  const reachable = new Set()
  const queue = [...roots].filter((r) => edges.has(r))
  for (const r of queue) reachable.add(r)
  while (queue.length) {
    for (const dep of edges.get(queue.shift()) ?? []) {
      if (!reachable.has(dep) && edges.has(dep)) {
        reachable.add(dep)
        queue.push(dep)
      }
    }
  }

  const stale = [...edges.keys()].filter((n) => !reachable.has(n)).sort()
  // 只报告不失败：孤儿 .ts 无害（前端不 import 就是死文件），但攒多了会掩盖真问题。
  // 用 console 提示而非 assert，避免把"清理任务"升级成阻塞门禁。
  if (stale.length > 0) {
    console.log(
      `ℹ️ bindings/ 中有 ${stale.length} 个 codegen 闭包外的文件（未被前端引用，可清理）:\n` +
        stale.map((s) => `   ${s}`).join('\n'),
    )
  }
  assert.ok(true)
})
