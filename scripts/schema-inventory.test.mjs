// scripts/schema-inventory.test.mjs
// 表清单静态锚：谁建了哪张表、两栈共用的表形状是否一致，必须一眼可查且只有一处真相。
//
// 背景一（孤儿 SQL）：仓库长期存在 `src-tauri/migrations/001-003.sql` 三个**从未被执行**
// 的建表脚本——无代码引用、未打进 bundle resources、`tauri-plugin-sql` 用 default Builder
// 且从不调 `add_migrations`，而 `wiki/11` 把它写成「前端管理表」。照它改表结构会得到一个
// 静默不生效的改动。文件已删除（2026-09-24），本锚负责防止第二次长出孤儿 SQL。
//
// 背景二（跨语言参数副本，**已于阶段三 Commit 3 消除**）：曾经 Rust rusqlite 与前端 tauri-plugin-sql 打的是
// **同一个** yeli.db（R2.5.1），而 `chat_history` / task 三表两边都建。`CREATE TABLE IF NOT EXISTS` 下**谁先跑
// 谁定形状**，同一张表有多份形状描述，任何一处漏改都只是「下次再炸」。现在前端不再持有任何 SQL 连接、也没有
// 任何 DDL（`@tauri-apps/plugin-sql` 与 vendor fork 整条链已移除，`scripts/no-sql-plugin.test.mjs` 守住不回流），
// 所有表只由 Rust 建；本锚改为守「前端栈建表清单恒为空」与「Rust 里每张前端遗留表恰好一个建表点」。
//
// ⚠️ 为什么静态扫描而不连真库：`npm run test:db` 要在 CI 里跑，CI 没有用户数据目录；
//    且连库只能看到"建了什么"，看不到"还有一份没人执行的建表脚本"这类问题。
//
// ⚠️ 切法自检（强制，本项目出过真实事故）：`split("#[cfg(test)]")` 曾让否定式断言假绿
//    （生产项被切掉却报"干净"）。故本文件 ① 用合成样本证明判别器能分辨；
//    ② 任一来源扫到 0 个直接失败（那是"没在看"，不是"没有问题"）；
//    ③ 与冻结清单逐字比对（新增表必须显式改 EXPECTED_*，逼一次 review）。
//
// 运行: node --test scripts/schema-inventory.test.mjs （或 npm run test:db）
// 对应规则: R8.1.2（内置 node:test，零新依赖）; R2.5.1（单一数据库文件）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { basename, dirname, join, relative, extname } from 'node:path'

const __dirname = dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = join(__dirname, '..')

/** 两栈**有意**共用的表：不禁止重名，但强制列集一致。
 *  阶段三 Commit 3 起前端栈不再建任何表 ⇒ 恒为空：任何一张表再出现「两栈各建一份」都会被下面的锚抓到。 */
const SHARED_TABLES = []

/** 前端遗留表（原先由前端 dbMerge.ts / Database.ts 建，现在 Rust 是唯一建表方）：每张在 Rust 生产代码里恰好一个建表点 */
const LEGACY_FRONTEND_TABLES = [
  '_yeli_merge_state',
  'chat_history',
  'delegation_verification',
  'schema_version',
  'task',
  'task_event',
]

// ─── 提取器 ───────────────────────────────────────────────────────────────

/** 去掉块注释与行注释：注释里举例的 `CREATE TABLE foo` 不该被当成建表点 */
function stripComments(src) {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/[^\n]*/g, '$1')
}

/** Rust：截掉 `#[cfg(test)]` 之后的测试区，再从生产代码提表名 */
function rustTables(src) {
  const prod = src.split('#[cfg(test)]')[0]
  return [...stripComments(prod)
    .matchAll(/CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([A-Za-z_][A-Za-z0-9_]*)/gi)]
    .map(m => m[1])
}

/** 同文件内的 `export const NAME = 'value'`，用于解析模板插值表名 */
function stringConsts(src) {
  const map = new Map()
  for (const m of src.matchAll(/export\s+const\s+([A-Za-z0-9_]+)\s*(?::\s*string\s*)?=\s*'([^']+)'/g)) {
    map.set(m[1], m[2])
  }
  return map
}

/** TS：提建表点。表名允许 `${CONST}` 形态（dbMerge 用常量拼 DDL）；解析不出的
 *  计入 `unresolved:` 而非静默丢弃 —— 漏扫比误报危险。 */
function tsTables(src) {
  const consts = stringConsts(src)
  return [...stripComments(src)
    .matchAll(/CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([A-Za-z_][A-Za-z0-9_]*|\$\{[A-Za-z0-9_]+\})/gi)]
    .map(m => {
      const interp = /^\$\{([A-Za-z0-9_]+)\}$/.exec(m[1])
      if (!interp) return m[1]
      return consts.get(interp[1]) ?? `unresolved:${interp[1]}`
    })
}

/** 从一条 CREATE TABLE 文本提列名（跳过约束行与右括号） */
function columnsOf(ddlText) {
  const open = ddlText.indexOf('(')
  if (open < 0) return []
  const cols = []
  for (const rawLine of ddlText.slice(open + 1).split('\n')) {
    const line = rawLine.replace(/--.*$/, '').trim().replace(/,+$/, '')
    if (!line || /^\)/i.test(line)) continue
    if (/^(PRIMARY|UNIQUE|FOREIGN|CHECK|CONSTRAINT)\b/i.test(line)) continue
    const m = /^([A-Za-z_][A-Za-z0-9_]*)\s+\S+/.exec(line)
    if (m) cols.push(m[1])
  }
  return cols
}

/** Rust 整文件测试模块：父文件里有 `#[cfg(test)] mod <name>;` 的 `<name>.rs`。
 *  这类文件里的 `CREATE TABLE` 是测试夹具（`rustTables` 只会按**同文件**里的 `#[cfg(test)]` 截断，
 *  认不出「整个文件都只进测试构建」）⇒ 不计入生产建表点。只认**直接父声明**（同级 mod.rs / 同名 .rs /
 *  crate 根），宁可漏认（夹具被当生产 ⇒ 门红，逼人看一眼）也不多认。 */
function isWholeFileTestModule(file) {
  const name = basename(file, '.rs')
  if (['mod', 'lib', 'main'].includes(name)) return false
  const dir = dirname(file)
  const parents = [
    join(dirname(dir), `${basename(dir)}.rs`),
    join(dir, 'mod.rs'),
    join(dir, 'lib.rs'),
    join(dir, 'main.rs'),
  ]
  const re = new RegExp(`#\\[cfg\\(test\\)\\]\\s*(?:pub(?:\\([^)]*\\))?\\s+)?mod\\s+${name}\\s*;`)
  return parents.some(p => existsSync(p) && re.test(readFileSync(p, 'utf8')))
}

function walk(dir, exts, out = []) {
  for (const name of readdirSync(dir)) {
    if (['node_modules', 'target', '.git', 'dist', 'gen'].includes(name)) continue
    const p = join(dir, name)
    const st = statSync(p)
    if (st.isDirectory()) walk(p, exts, out)
    else if (exts.includes(extname(p))) out.push(p)
  }
  return out
}

/** 全仓建表点 → Map<table, [{file, stack}]> */
function collectInventory() {
  const map = new Map()
  const add = (table, file, stack) => {
    if (!map.has(table)) map.set(table, [])
    map.get(table).push({ file: relative(REPO_ROOT, file).replaceAll('\\', '/'), stack })
  }
  for (const f of walk(join(REPO_ROOT, 'src-tauri'), ['.rs'])) {
    if (isWholeFileTestModule(f)) continue
    for (const t of rustTables(readFileSync(f, 'utf8'))) add(t, f, 'rust')
  }
  for (const f of walk(join(REPO_ROOT, 'src'), ['.ts'])) {
    for (const t of tsTables(readFileSync(f, 'utf8'))) add(t, f, 'frontend')
  }
  return map
}

// ─── 判别器自检（防假绿）────────────────────────────────────────────────

test('提取器自检：测试区/注释里的 CREATE 不计入，生产区的计入', () => {
  const rs = [
    'fn init() { conn.execute("CREATE TABLE IF NOT EXISTS prod_a (id INTEGER)"); }',
    '// CREATE TABLE IF NOT EXISTS commented_out (id INTEGER)',
    '/* CREATE TABLE blocked_out (id INTEGER) */',
    '#[cfg(test)]',
    'mod tests { fn t() { "CREATE TABLE test_only (id INTEGER)" } }',
  ].join('\n')
  const got = rustTables(rs)
  assert.ok(got.includes('prod_a'), '生产建表点必须被认出（判别器过严 = 假绿）')
  assert.ok(!got.includes('commented_out'), '行注释里的示例不得被当成建表点')
  assert.ok(!got.includes('blocked_out'), '块注释里的示例不得被当成建表点')
  assert.ok(!got.includes('test_only'), '#[cfg(test)] 之后不得计入')

  // 整文件测试模块的判别：真对照组（认得出夹具文件，且不把它的父模块/生产文件也吞掉）
  assert.equal(
    isWholeFileTestModule(join(REPO_ROOT, 'src-tauri/crates/yeli-core/src/chat_history/frontend_tests.rs')),
    true,
    '`#[cfg(test)] mod frontend_tests;` 挂的整文件测试模块必须被认出（否则夹具 DDL 会污染生产清单）',
  )
  assert.equal(
    isWholeFileTestModule(join(REPO_ROOT, 'src-tauri/crates/yeli-core/src/chat_history.rs')),
    false,
    '生产模块不得被判成整文件测试模块（否则它的建表点会被悄悄放过）',
  )
  assert.equal(
    isWholeFileTestModule(join(REPO_ROOT, 'src-tauri/crates/yeli-core/src/media/db.rs')),
    false,
    '真建表的生产文件不得被判成测试模块',
  )

  const ts = [
    "export const X_TABLE = 'x_real'",
    'export const D = `CREATE TABLE IF NOT EXISTS ${X_TABLE} (\\n  id INTEGER PRIMARY KEY\\n)`',
    'export const E = `CREATE TABLE IF NOT EXISTS y_plain (\\n  id INTEGER\\n)`',
    'export const F = `CREATE TABLE ${NO_SUCH_CONST} (\\n  id INTEGER\\n)`',
    '// CREATE TABLE IF NOT EXISTS ts_commented (id INTEGER)',
  ].join('\n')
  const fe = tsTables(ts)
  assert.ok(fe.includes('x_real'), `插值表名必须解析成常量值，实得 ${fe.join(',')}`)
  assert.ok(fe.includes('y_plain'))
  assert.ok(fe.some(t => t.startsWith('unresolved:')), '解析不出的插值必须留痕，不得静默丢弃')
  assert.ok(!fe.includes('ts_commented'), '注释里的 DDL 不计入')

  const cols = columnsOf(
    'CREATE TABLE t (\n  id INTEGER PRIMARY KEY AUTOINCREMENT,\n  role TEXT,\n' +
    "  created_at DATETIME DEFAULT (datetime('now')),\n  CHECK (id > 0)\n)",
  )
  assert.deepEqual(cols, ['id', 'role', 'created_at'], `列提取要跳过约束行，实得 ${cols.join(',')}`)
})

// ─── 锚 1：不得再有无人执行的 .sql ─────────────────────────────────────

test('src-tauri 下不得存在游离的 .sql 建表脚本', () => {
  const found = walk(join(REPO_ROOT, 'src-tauri'), ['.sql'])
    .map(p => relative(REPO_ROOT, p).replaceAll('\\', '/'))
  assert.deepEqual(
    found,
    [],
    `发现未被任何执行路径引用的 SQL 文件：${found.join(', ')}。` +
    '要么接线到真实迁移器（anima db.rs / db_merge 的 schema 版本迁移），' +
    '要么删除。表结构真相源只有 Rust：crates/yeli-core 的 anima/db.rs、db_merge、chat_history.rs 等。',
  )
})

// ─── 锚 2：清单冻结（新增/删除表必须显式过一次 review）──────────────────

/** Rust 栈建的表（生产路径）。FTS5 影子表（`*_fts*`）由 SQLite 自动生成，不在清单内。 */
const EXPECTED_RUST_TABLES = [
  '_yeli_chat_fts_state',
  '_yeli_merge_state', // 2026-12-05 阶段三 Commit 3：旧库合并幂等守卫标记表，搬进 db_merge.rs
  'anima_activity_hours',
  'anima_associations',
  'anima_audit_log',
  'anima_care_decisions',
  'anima_care_queue',
  'anima_deferred_care',
  'anima_dream_budget',
  'anima_dream_clusters',
  'anima_dream_log',
  'anima_emotion_cache',
  'anima_fatigue',
  'anima_llm_budget',
  'anima_memories',
  // v14 已发布、迁移不可变：它仍会建这张表（候选机制早已删除，表恒为空），由后继迁移 v19 DROP。
  'anima_memory_candidates',
  'anima_memory_subjects',
  'anima_mood_log',
  'anima_perception_stats',
  'anima_persona',
  'anima_persona_audit',
  'anima_persona_traits',
  'anima_relations',
  'anima_schema_migrations',
  'anima_sleep_windows',
  'chat_history',
  'delegation_verification', // 2026-12-05 阶段三 Commit 2：任务树 / 校验记录搬进 Rust（orchestrator/task_store.rs）
  'media_schema_migrations', // 2026-12-02 媒体任务台账的独立迁移总线（与 anima 的解耦），建表在 media/db.rs
  'media_tasks', // 2026-09-24 媒体生成接入（0f2e534）新增；2026-12-02 建表语句从 anima/db.rs 搬迁到 media/db.rs
  'schema_version', // 2026-12-05 阶段三 Commit 3：原前端 initDB 建的版本表，搬进 db_merge/schema.rs
  'spontaneous_state',
  'task', // 同上（Commit 2）
  'task_event', // 同上（Commit 2）
  'threads',
  'todo_state',
]

/** 前端栈建的表：阶段三 Commit 3 起恒为空（前端没有 SQL 连接，也没有任何 DDL） */
const EXPECTED_FRONTEND_TABLES = []

test('两栈建表清单与冻结清单一致', () => {
  const inv = collectInventory()
  assert.ok(inv.size > 20, `只扫到 ${inv.size} 张表 = 扫描器坏了，不是库变小了`)
  const inStack = stack =>
    [...inv.entries()].filter(([, s]) => s.some(x => x.stack === stack)).map(([t]) => t).sort()
  assert.deepEqual(inStack('rust'), EXPECTED_RUST_TABLES, 'Rust 栈表清单漂移')
  assert.deepEqual(inStack('frontend'), EXPECTED_FRONTEND_TABLES, '前端栈表清单漂移')
})

test('表名解析不得留下 unresolved 残项', () => {
  const leftover = [...collectInventory().keys()].filter(t => t.startsWith('unresolved:'))
  assert.deepEqual(leftover, [], `有建表点的表名解析不出来：${leftover.join('；')}。给提取器补常量解析，别放宽断言`)
})

// ─── 锚 3：共用表列集必须一致，非共用表不得两栈各建 ─────────────────────

test('除显式声明的共用表外，两栈不得各建同名表', () => {
  const clashes = [...collectInventory().entries()]
    .filter(([, sites]) => new Set(sites.map(s => s.stack)).size > 1)
    .map(([t]) => t)
    .filter(t => !SHARED_TABLES.includes(t))
  assert.deepEqual(
    clashes,
    [],
    `两栈在同一 yeli.db 上各建了 ${clashes.join(', ')}：列集不同 ⇒ 后跑一方的 CREATE 被 ` +
    'IF NOT EXISTS 跳过，其后的列查询静默失败。要么归一方所有，要么加进 SHARED_TABLES 并保证列一致。',
  )
})

test('SHARED_TABLES 恒为空：前端不再与 Rust 共同建任何表', () => {
  assert.deepEqual(SHARED_TABLES, [], '要恢复「两栈共用表」必须先走 review：列集逐字一致的比对已随前端 DDL 一起退役')
})

// ─── 锚 4：Rust 是前端遗留表的唯一建表方，且每张恰好一个建表点 ────────────────

test('前端遗留表在 Rust 生产代码里恰好一个建表点（单一真相，不再有副本）', () => {
  const inv = collectInventory()
  for (const table of LEGACY_FRONTEND_TABLES) {
    const sites = (inv.get(table) ?? []).filter(s => s.stack === 'rust')
    assert.equal(
      sites.length, 1,
      `${table} 在 Rust 生产代码里有 ${sites.length} 个建表点（${sites.map(s => s.file).join(', ')}）——` +
      '多份 DDL 副本会让「谁先跑谁定形状」再次出现；把它抽成共用常量（参见 chat_history.rs 的 CHAT_HISTORY_TABLE_DDL）',
    )
  }
})

// ─── 锚 5：前端源码里不得再有任何建表 DDL ───────────────────────────────────

test('src/ 下的 .ts / .vue 不得再有任何 CREATE TABLE', () => {
  const offenders = walk(join(REPO_ROOT, 'src'), ['.ts', '.vue'])
    .filter(f => /CREATE\s+(?:VIRTUAL\s+)?TABLE/i.test(stripComments(readFileSync(f, 'utf8'))))
    .map(f => relative(REPO_ROOT, f).replaceAll('\\', '/'))
  assert.deepEqual(offenders, [], `前端不再拥有任何建表点（所有表只由 Rust 建）：${offenders.join(', ')}`)
})
