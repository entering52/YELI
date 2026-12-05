// scripts/no-sql-plugin.test.mjs
// 「前端不再持有 SQLite 连接」守卫：`tauri-plugin-sql` / `@tauri-apps/plugin-sql` / `sql:*` 权限不得回流。
//
// 背景：阶段三（2026-12-05）把前端直连 `data/yeli.db` 的全部读写收口到 Rust（rusqlite + `db_open`）：
//   Commit 1 聊天记录、Commit 2 任务树 / 委托校验记录、Commit 3 旧库合并 + schema 迁移（`db_merge.rs`），
//   随后移除 `src-tauri/vendor/tauri-plugin-sql`（vendor fork，池强制 max_connections=1）、`@tauri-apps/plugin-sql`、
//   六个 capability 里的 `sql:*` 权限。这一整条链曾经带来一批只防它自己缺陷的门禁
//   （db-transaction-atomic / db-url-no-params / db-concurrency* 等，已随依赖一并退役）——
//   本文件是它们的**替身**：不再测插件的行为，只守「插件没有回来」。
//
// 守的面（用户裁定的五处 + 两处锁文件）：
//   Cargo.toml（全部）· package.json · capabilities/*.json · src/（import 位）· Rust 源码（`tauri_plugin_sql` 标识符）
//   · tauri.conf.json 的 plugins 段 · package-lock.json / Cargo.lock · vendor 目录
// 注释里提到历史（「原先走 plugin-sql」）不算引入——只看依赖声明 / import / 权限 / 标识符。
//
// ⚠️ 切法自检（强制）：每个探测器都有合成样本证明它**分得出**正反例；且每个来源扫到 0 个直接失败
//    （那是「没在看」，不是「没有问题」）。
//
// 运行: node --test scripts/no-sql-plugin.test.mjs （或 npm run test:db）
// 对应规则: R2.5.1（单一数据库文件，唯一访问方是 Rust）; R8.1.2（内置 node:test，零新依赖）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, extname, join, relative } from 'node:path'

const __dirname = dirname(fileURLToPath(import.meta.url))
const REPO = join(__dirname, '..')
const TAURI = join(REPO, 'src-tauri')

// ─── 工具 ─────────────────────────────────────────────────────────────

function walk(dir, exts, out = []) {
  if (!existsSync(dir)) return out
  for (const name of readdirSync(dir)) {
    if (['node_modules', 'target', '.git', 'dist', 'gen'].includes(name)) continue
    const p = join(dir, name)
    const st = statSync(p)
    if (st.isDirectory()) walk(p, exts, out)
    else if (exts.includes(extname(p)) || exts.includes(name)) out.push(p)
  }
  return out
}

const rel = (p) => relative(REPO, p).replaceAll('\\', '/')

/** 去掉块注释与行注释（保留 `://`）：注释里写「原先走 plugin-sql」不算引入 */
function stripComments(src) {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/[^\n]*/g, '$1')
}

/** TOML 去 `#` 注释（Cargo.toml 里的说明文字不算依赖声明） */
function stripToml(src) {
  return src.replace(/(^|\s)#[^\n]*/g, '$1')
}

// ─── 探测器（纯函数：便于合成样本自检）──────────────────────────────────

/** Cargo.toml 依赖声明里出现 tauri-plugin-sql（`tauri-plugin-sql = …` / `name = "tauri-plugin-sql"` / path 指向 vendor） */
export function cargoMentionsSqlPlugin(toml) {
  return /tauri[-_]plugin[-_]sql/.test(stripToml(toml))
}

/** package.json / lock 里声明或解析了 `@tauri-apps/plugin-sql` */
export function jsonMentionsSqlPlugin(text) {
  return /@tauri-apps\/plugin-sql/.test(text)
}

/** capability 里的权限标识符（字符串或 `{ identifier }`），递归收集 */
export function capabilityPermissions(json) {
  const out = []
  const visit = (v) => {
    if (typeof v === 'string') out.push(v)
    else if (Array.isArray(v)) v.forEach(visit)
    else if (v && typeof v === 'object') {
      if (typeof v.identifier === 'string') out.push(v.identifier)
      for (const x of Object.values(v)) if (x && typeof x === 'object') visit(x)
    }
  }
  visit(json.permissions ?? [])
  return out
}

export function hasSqlPermission(perms) {
  return perms.filter((p) => /^sql:/.test(p))
}

/** TS / Vue 里的 import 位：`from '@tauri-apps/plugin-sql'` / `import('@tauri-apps/plugin-sql')` / `vi.mock('…')` */
export function tsImportsSqlPlugin(src) {
  return /['"]@tauri-apps\/plugin-sql['"]/.test(stripComments(src))
}

/** Rust 源码里的 `tauri_plugin_sql` 标识符（`tauri_plugin_sql::Builder` / `use tauri_plugin_sql`） */
export function rustUsesSqlPlugin(src) {
  return /\btauri_plugin_sql\b/.test(stripComments(src))
}

// ─── 判别器自检（防假绿）────────────────────────────────────────────────

test('探测器自检：合成正反例都分得开', () => {
  assert.equal(cargoMentionsSqlPlugin('tauri-plugin-sql = { path = "vendor/tauri-plugin-sql" }'), true)
  assert.equal(cargoMentionsSqlPlugin('[dependencies.tauri-plugin-sql]\nversion = "2"'), true)
  assert.equal(cargoMentionsSqlPlugin('# tauri-plugin-sql 已移除\ntauri-plugin-fs = "2"'), false, 'TOML 注释不算依赖')
  assert.equal(cargoMentionsSqlPlugin('tauri-plugin-store = "2.4.2"'), false)

  assert.equal(jsonMentionsSqlPlugin('{"dependencies":{"@tauri-apps/plugin-sql":"^2.4.0"}}'), true)
  assert.equal(jsonMentionsSqlPlugin('{"dependencies":{"@tauri-apps/plugin-store":"^2"}}'), false)

  const perms = capabilityPermissions({ permissions: ['core:default', 'sql:default', { identifier: 'sql:allow-load', allow: [] }, { identifier: 'fs:allow-read', allow: [{ path: 'x' }] }] })
  assert.deepEqual(hasSqlPermission(perms), ['sql:default', 'sql:allow-load'])
  assert.deepEqual(hasSqlPermission(capabilityPermissions({ permissions: ['core:default', 'store:default'] })), [])

  assert.equal(tsImportsSqlPlugin("import Database from '@tauri-apps/plugin-sql'"), true)
  assert.equal(tsImportsSqlPlugin("const m = await import(\"@tauri-apps/plugin-sql\")"), true)
  assert.equal(tsImportsSqlPlugin("vi.mock('@tauri-apps/plugin-sql', () => ({}))"), true)
  assert.equal(tsImportsSqlPlugin('// 原先经 `@tauri-apps/plugin-sql` 直连\nimport x from "y"'), false, '注释里的历史说明不算引入')
  assert.equal(tsImportsSqlPlugin("/* '@tauri-apps/plugin-sql' */ export {}"), false)

  assert.equal(rustUsesSqlPlugin('.plugin(tauri_plugin_sql::Builder::default().build())'), true)
  assert.equal(rustUsesSqlPlugin('use tauri_plugin_sql::Migration;'), true)
  assert.equal(rustUsesSqlPlugin('// tauri_plugin_sql 已移除\nfn main() {}'), false)
})

// ─── 守卫本体 ───────────────────────────────────────────────────────────

test('vendor fork 目录已删除，且 src-tauri/vendor 下不得再有 tauri-plugin-sql', () => {
  assert.equal(existsSync(join(TAURI, 'vendor', 'tauri-plugin-sql')), false, 'vendor/tauri-plugin-sql 不得回流')
})

test('Cargo.toml（全部）不得声明 tauri-plugin-sql', () => {
  const files = walk(TAURI, ['Cargo.toml'])
  assert.ok(files.length >= 2, `只扫到 ${files.length} 个 Cargo.toml（应至少含 src-tauri 与 yeli-core）= 扫描器坏了`)
  const bad = files.filter((f) => cargoMentionsSqlPlugin(readFileSync(f, 'utf8'))).map(rel)
  assert.deepEqual(bad, [], `Cargo.toml 里又出现了 tauri-plugin-sql：${bad.join(', ')}`)
})

test('Cargo.lock 与 package-lock.json 里没有 sql 插件及其解析记录', () => {
  const cargoLock = join(TAURI, 'Cargo.lock')
  assert.ok(existsSync(cargoLock), 'src-tauri/Cargo.lock 不存在 = 没在看')
  assert.equal(/name = "tauri-plugin-sql"/.test(readFileSync(cargoLock, 'utf8')), false, 'Cargo.lock 里还有 tauri-plugin-sql 包')
  const npmLock = join(REPO, 'package-lock.json')
  assert.ok(existsSync(npmLock), 'package-lock.json 不存在 = 没在看')
  assert.equal(jsonMentionsSqlPlugin(readFileSync(npmLock, 'utf8')), false, 'package-lock.json 里还有 @tauri-apps/plugin-sql')
})

test('package.json 不得依赖 @tauri-apps/plugin-sql', () => {
  const pkg = JSON.parse(readFileSync(join(REPO, 'package.json'), 'utf8'))
  const deps = { ...pkg.dependencies, ...pkg.devDependencies, ...pkg.optionalDependencies, ...pkg.peerDependencies }
  assert.ok(Object.keys(deps).length > 10, '依赖表读出来是空的 = 没在看')
  assert.equal('@tauri-apps/plugin-sql' in deps, false, 'package.json 里又出现了 @tauri-apps/plugin-sql')
})

test('capabilities/*.json 不得授予任何 sql:* 权限', () => {
  const dir = join(TAURI, 'capabilities')
  const files = walk(dir, ['.json'])
  assert.ok(files.length >= 6, `只扫到 ${files.length} 个 capability 文件（实测 6）= 没在看`)
  const bad = []
  for (const f of files) {
    const sql = hasSqlPermission(capabilityPermissions(JSON.parse(readFileSync(f, 'utf8'))))
    if (sql.length) bad.push(`${rel(f)}: ${sql.join(', ')}`)
  }
  assert.deepEqual(bad, [], `capability 里又出现了 sql:* 权限：\n  ${bad.join('\n  ')}`)
})

test('tauri.conf.json 的 plugins 段不得配置 sql', () => {
  const conf = JSON.parse(readFileSync(join(TAURI, 'tauri.conf.json'), 'utf8'))
  assert.equal(Boolean(conf.plugins && 'sql' in conf.plugins), false, 'tauri.conf.json plugins 里又配了 sql')
})

test('src/ 不得 import @tauri-apps/plugin-sql（含动态 import / vi.mock）', () => {
  const files = walk(join(REPO, 'src'), ['.ts', '.vue', '.tsx', '.js'])
  assert.ok(files.length > 100, `src/ 只扫到 ${files.length} 个文件 = 没在看`)
  const bad = files.filter((f) => tsImportsSqlPlugin(readFileSync(f, 'utf8'))).map(rel)
  assert.deepEqual(bad, [], `前端又 import 了 @tauri-apps/plugin-sql：${bad.join(', ')}`)
})

test('tests/ 的 mock 也不得再为 plugin-sql 搭夹具（mock 一个已卸载的包 = 旧链残骸）', () => {
  const files = walk(join(REPO, 'tests'), ['.ts', '.tsx', '.js'])
  assert.ok(files.length > 50, `tests/ 只扫到 ${files.length} 个文件 = 没在看`)
  const bad = files.filter((f) => tsImportsSqlPlugin(readFileSync(f, 'utf8'))).map(rel)
  assert.deepEqual(bad, [], `测试里又 mock 了 @tauri-apps/plugin-sql：${bad.join(', ')}`)
})

test('Rust 源码不得再引用 tauri_plugin_sql（注册 / use / Builder）', () => {
  const files = walk(TAURI, ['.rs'])
  assert.ok(files.length > 200, `src-tauri 只扫到 ${files.length} 个 .rs = 没在看`)
  const bad = files.filter((f) => rustUsesSqlPlugin(readFileSync(f, 'utf8'))).map(rel)
  assert.deepEqual(bad, [], `Rust 又引用了 tauri_plugin_sql：${bad.join(', ')}`)
})
