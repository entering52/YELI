// scripts/chat-history-index.test.mjs
// 「全量对话记录」前端侧门禁（裁决 §9.2 C1–C5 中仍属前端 / 跨语言的两条：C3 / C5）。
//
// 背景: 2026-09-23 改造把「全量对话记录」的检索索引从「从未写入过一行的前端
// contentless memory_fts」换成 Rust 侧 chat_history_fts（external-content +
// trigram + 触发器），并**整链退役**前端「文件记忆索引」（memory_meta /
// memory_fts 物理 DROP）。
//
// 阶段三 Commit 3（2026-12-05）：旧库合并 + schema 迁移整体下沉到 Rust（`db_merge`），
// 原本在这里的三条随之**搬进 Rust 单测，测的是真实迁移器而不是复刻品**：
//   C1 迁移清单（v7 meta 列 / v8 DROP memory_meta / v9 DROP memory_fts / 版本号全局唯一）
//        → yeli-core/src/db_merge/schema_tests.rs::c1_migration_list_has_v7_meta_v8_v9_drops_and_globally_unique_versions
//   C2 MERGE 配置不含死条目、表级 DDL 自洽
//        → yeli-core/src/db_merge/tests.rs::config_is_self_consistent
//   C4 迁移 v8/v9 在 0 行库上成功且幂等
//        → yeli-core/src/db_merge/schema_tests.rs::c4_drop_migrations_on_a_zero_row_database_succeed_and_are_idempotent
// 本文件留下:
//   C3 clearAllFrontendTables 的**逐表独立容错**语义（守住 (f) 隐私承诺:
//      任一张表失败都不许中断其后所有表的清理）——Rust 结构锚 + TS 外壳锚 + 清单一致;
//   C5 会话分叉边界: assistant 行必须带 turn_id。
//
// 为什么 static-scan src/core/Database.ts 而不是直接 import: 外壳函数的唯一真相就是那份源码，
// 故用「源码静态抽取 + node:sqlite 复刻其 SQL 语义」的组合。
//
// 运行: node --test scripts/chat-history-index.test.mjs  （或 npm run test:db）
// 对应规则: R2.5（单一数据库文件）; R8.1.2（内置 node:sqlite/node:test，零新依赖）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'

const __dirname = dirname(fileURLToPath(import.meta.url))
const DB_SOURCE = readFileSync(join(__dirname, '../src/core/Database.ts'), 'utf8')

// ─── 源码静态抽取工具 ─────────────────────────────────────

/** 取 `const <name> ... = [...]` 的数组字面量内部文本（方括号配平）
 *  ⚠️ 必须锚定 `= [`：类型标注里也有 `[`（如 `string[]` / `ReadonlyArray<...>`），
 *  直接找第一个 `[` 会命中类型而不是字面量。 */
function extractArrayLiteral(src, name) {
  const start = src.indexOf(`const ${name}`)
  assert.ok(start >= 0, `Database.ts 中找不到 ${name}`)
  const eq = src.indexOf('= [', start)
  assert.ok(eq >= 0, `${name} 不是数组字面量`)
  const open = eq + 2
  let depth = 0
  for (let i = open; i < src.length; i++) {
    if (src[i] === '[') depth++
    else if (src[i] === ']') {
      depth--
      if (depth === 0) return src.slice(open + 1, i)
    }
  }
  assert.fail(`${name} 数组未闭合`)
}

/** 取 `function <name>(...) { ... }` 的函数体（花括号配平） */
function extractFunctionBody(src, name) {
  const sig = src.indexOf(`function ${name}(`)
  assert.ok(sig >= 0, `Database.ts 中找不到 function ${name}`)
  const open = src.indexOf('{', sig)
  let depth = 0
  for (let i = open; i < src.length; i++) {
    if (src[i] === '{') depth++
    else if (src[i] === '}') {
      depth--
      if (depth === 0) return src.slice(open + 1, i)
    }
  }
  assert.fail(`${name} 函数体未闭合`)
}

function tableExists(db, name) {
  return db.prepare(`SELECT COUNT(*) AS n FROM sqlite_master WHERE type IN ('table','view') AND name = ?`).get(name).n > 0
}

function makeDb() {
  const db = new DatabaseSync(':memory:')
  db.exec(`CREATE TABLE schema_version (version INTEGER PRIMARY KEY)`)
  return db
}

// ─── C3 ───────────────────────────────────────────────────

// 阶段三 Commit 1（2026-12-05）：清理本体从 `Database.ts` 搬进 Rust
// （`yeli-core/src/chat_history.rs::clear_frontend_tables`），所以「清理循环自带逐表隔离」这条
// **结构锚**换了被扫的文件——契约一字未松：
//   · Rust 侧扫循环体：逐表 `match conn.execute`、`no such table` ⇒ continue、其余失败 push 后**继续**，
//     循环体内不许有 `?` / `return`（它们会让一张表的失败逃出循环 = 回到批 208 之前的形状）；
//   · TS 侧扫外壳：只经 `clearFrontendTables()` 命令，**不许**再有 plugin-sql 的 execute / getDB 旁路，
//     命令没送达 ⇒ 返回 `[...CLEAR_FRONTEND_TABLES]`（全部没清），且仍汇总 warn；
//   · 两侧表清单逐项一致。
// 行为语义（下面的 node:sqlite 复刻）不变；Rust 侧另有跑真 SQLite 的单测（chat_history/frontend_tests.rs）。
const RUST_CHAT_HISTORY = readFileSync(join(__dirname, '../src-tauri/crates/yeli-core/src/chat_history.rs'), 'utf8')

/** 取 Rust 源里 `name … { … }` 的花括号体（从签名后的第一个 `{` 起配平） */
function rustFnBody(src, name) {
  const sig = src.indexOf(`fn ${name}(`)
  assert.ok(sig >= 0, `chat_history.rs 中找不到 fn ${name}`)
  const open = src.indexOf('{', src.indexOf(')', sig))
  let depth = 0
  for (let i = open; i < src.length; i++) {
    if (src[i] === '{') depth++
    else if (src[i] === '}') { depth--; if (depth === 0) return src.slice(open + 1, i) }
  }
  assert.fail(`fn ${name} 花括号不配平`)
}

/** 「一键清除」的表清单（顺序即执行顺序）：以 Rust `FRONTEND_TABLES` 为准，TS 兜底清单必须与之一致 */
function clearTables() {
  const at = RUST_CHAT_HISTORY.indexOf('pub const FRONTEND_TABLES')
  assert.ok(at >= 0, 'chat_history.rs 中找不到 FRONTEND_TABLES')
  const open = RUST_CHAT_HISTORY.indexOf('[', RUST_CHAT_HISTORY.indexOf('=', at))
  const close = RUST_CHAT_HISTORY.indexOf(']', open)
  const rust = [...RUST_CHAT_HISTORY.slice(open, close).matchAll(/"([^"]+)"/g)].map(m => m[1])
  const ts = [...extractArrayLiteral(DB_SOURCE, 'CLEAR_FRONTEND_TABLES').matchAll(/'([^']+)'/g)].map(m => m[1])
  assert.deepEqual(ts, rust, 'Database.ts 的兜底清单与 Rust FRONTEND_TABLES 必须逐项一致（IPC 失败时报的「全部表名」才是真实清理面）')
  return rust
}

test('C3 clearAllFrontendTables 逐表独立容错：某表缺失/失败不中断后续表清理', () => {
  const tables = clearTables()
  assert.ok(tables.includes('chat_history'), '清理清单必须含 chat_history')
  assert.ok(tables.includes('delegation_verification'), '清理清单必须含 delegation_verification')
  // 本用例的前提：被模拟为「缺失」的表必须排在其后要断言的表之前（否则证明不了「不中断」）
  assert.ok(
    tables.indexOf('task_event') < tables.indexOf('delegation_verification'),
    'task_event 必须排在 delegation_verification 之前（依赖顺序的容错断言才成立）'
  )

  // ① Rust 结构锚：清理循环体内逐表隔离（本体在 Rust）
  const rust = rustFnBody(RUST_CHAT_HISTORY, 'clear_frontend_tables')
  const loopSig = rust.indexOf('for table in FRONTEND_TABLES')
  assert.ok(loopSig >= 0, '清理必须是遍历 FRONTEND_TABLES 的逐表循环')
  const loopOpen = rust.indexOf('{', loopSig)
  let depth = 0
  let loopEnd = -1
  for (let i = loopOpen; i < rust.length; i++) {
    if (rust[i] === '{') depth++
    else if (rust[i] === '}') { depth--; if (depth === 0) { loopEnd = i; break } }
  }
  assert.ok(loopEnd > loopOpen, '循环体花括号不配平')
  const loopBody = rust.slice(loopOpen, loopEnd)
  assert.match(loopBody, /match\s+conn\.execute\(/, '循环体内必须逐表 match conn.execute（失败在这一格消化，不外逃）')
  assert.match(loopBody, /Err\(e\)\s*=>/, '循环体内必须有逐表的 Err 臂')
  assert.match(loopBody, /no such table/, '`no such table` 必须在循环体内判为「无内容可清」')
  assert.match(loopBody, /continue;/, '缺表要 continue 到下一张')
  assert.match(loopBody, /failed\.push\(/, '真失败要记进失败清单后继续')
  assert.doesNotMatch(loopBody, /\?\s*[;)\]]|\breturn\b/, '循环体内不许有 `?` / return：一张表的失败逃出循环 = 其后所有表被跳过（批 208 之前的形状）')
  assert.match(rust.slice(loopEnd), /tracing::warn!/, '函数末尾必须汇总 warn')
  assert.match(rust, /部分表未能清空/, '汇总文案必须说明「部分表未能清空」')
  // 库打不开 = 一张都没清（旧 TS `if (!instance) return` 会读成清干净了）
  const at = rustFnBody(RUST_CHAT_HISTORY, 'clear_frontend_tables_at')
  assert.match(at, /Err\(reason\)\s*=>[\s\S]*all_frontend_tables\(\)/, '库打不开必须返回全部表名')

  // ② TS 外壳锚：只经 Rust 命令，不留 plugin-sql 旁路；命令没送达 ⇒ 全部没清
  const body = extractFunctionBody(DB_SOURCE, 'clearAllFrontendTables')
  assert.match(body, /clearFrontendTables\(\)/, '必须经 clearFrontendTables 命令清理')
  assert.doesNotMatch(body, /\bgetDB\s*\(|\.execute\s*\(|DELETE\s+FROM/, '前端不许再有 plugin-sql 的清理旁路')
  assert.match(body, /catch\b[\s\S]*return \[\.\.\.CLEAR_FRONTEND_TABLES\]/, '命令没送达必须返回全部表名（不许读成清干净了）')
  assert.match(body, /console\.warn\(/, '函数末尾必须汇总 warn「部分表未能清空」')
  assert.match(body, /部分表未能清空/, '汇总文案必须说明「部分表未能清空」')

  // 行为语义（node:sqlite 复刻）：库中缺 task_event，其后各表仍必须被清空
  const db = makeDb()
  try {
    db.exec(`CREATE TABLE chat_history (id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, content TEXT)`)
    db.exec(`CREATE TABLE task (id TEXT PRIMARY KEY, session_id TEXT)`)
    db.exec(`CREATE TABLE delegation_verification (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT)`)
    db.exec(`CREATE TABLE evolution_candidate (id INTEGER PRIMARY KEY AUTOINCREMENT)`)
    // 故意不建 task_event（模拟「该表不存在」）
    db.exec(`INSERT INTO chat_history (role, content) VALUES ('user','残留对话')`)
    db.exec(`INSERT INTO task (id, session_id) VALUES ('t1','s1')`)
    db.exec(`INSERT INTO delegation_verification (session_id) VALUES ('s1')`)
    db.exec(`INSERT INTO evolution_candidate DEFAULT VALUES`)

    const failed = []
    for (const table of tables) {
      try {
        db.exec(`DELETE FROM ${table}`)
      } catch (e) {
        // 与生产同语义：表不存在 = 无内容可清（等价已清空）；其余失败记录后继续。
        if (!/no such table/i.test(String(e.message))) failed.push(table)
      }
    }
    assert.ok(tableExists(db, 'task_event') === false, '前置：task_event 确实不存在')
    assert.equal(db.prepare('SELECT COUNT(*) c FROM chat_history').get().c, 0, 'chat_history 必须被清空')
    assert.equal(db.prepare('SELECT COUNT(*) c FROM task').get().c, 0, 'task 必须被清空')
    assert.equal(
      db.prepare('SELECT COUNT(*) c FROM delegation_verification').get().c, 0,
      '关键：缺 task_event 不得中断其后 delegation_verification 的清理（旧实现在此静默跳过）'
    )
    assert.equal(db.prepare('SELECT COUNT(*) c FROM evolution_candidate').get().c, 0, 'evolution_candidate 必须被清空')
    assert.deepEqual(failed, [], '缺表不算失败（无内容可清），不得计入失败汇总')
  } finally {
    db.close()
  }
})

// ─── C5 ───────────────────────────────────────────────────

// 「全量对话记录」改造的**既有缺陷修复锚**（裁决 D6-(d2)）:
// assistant 行的 turn_id 此前恒 NULL（Rust 落库 INSERT 的列清单里没有它），
// 而 copySessionHistory 的边界条件是 `turn_id IS NULL OR turn_id <= $3` ⇒
// **对 assistant 行恒真** ⇒ 会话分叉会把「边界回合之后」的助手回复也复制进去。
// 本次起 assistant 行带 turn_id，边界从此对其生效。
//
// 本用例镜像 Database.ts::copySessionHistory 的两条边界 SQL，断言：
//   ① 带 turn_id 的 assistant 行会被边界正确排除（修复后的行为）；
//   ② 若 assistant 行仍是 NULL（修复前的形状），则会被**错误地全部复制**进来
//      —— 这条负向断言是本锚的"牙"：它证明"assistant 必须写 turn_id"不是装饰。
test('C5 会话分叉边界：assistant 行必须带 turn_id，否则 through_turn/before_turn 对其恒真', () => {
  function seed(db, assistantTurnIdIsNull) {
    db.exec(`CREATE TABLE chat_history (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      role TEXT, content TEXT,
      created_at DATETIME DEFAULT (datetime('now')),
      session_id TEXT DEFAULT 'default', source TEXT DEFAULT 'local',
      tool_entries TEXT, parts TEXT, turn_id TEXT, meta TEXT
    )`)
    const ins = db.prepare(
      `INSERT INTO chat_history (role, content, session_id, source, turn_id) VALUES (?, ?, 'src', 'local', ?)`
    )
    for (const t of ['A', 'B', 'C']) {
      ins.run('user', `用户第${t}轮`, t)
      ins.run('assistant', `助手第${t}轮`, assistantTurnIdIsNull ? null : t)
    }
  }

  /** 镜像 Database.ts::copySessionHistory 的边界 SQL（boundary 省略 = 全量复制） */
  function copyThroughTurn(db, boundaryTurnId) {
    const where = boundaryTurnId == null ? '' : ` AND (turn_id IS NULL OR turn_id <= '${boundaryTurnId}')`
    db.exec(`DELETE FROM chat_history WHERE session_id = 'dst'`)
    db.exec(`INSERT INTO chat_history (role, content, session_id, source, tool_entries, parts, turn_id, created_at)
             SELECT role, content, 'dst', source, tool_entries, parts, turn_id, created_at FROM chat_history
             WHERE session_id = 'src'${where} ORDER BY id ASC`)
    return db.prepare(`SELECT role, turn_id FROM chat_history WHERE session_id = 'dst' ORDER BY id`).all()
  }

  // ① 修复后：assistant 带 turn_id ⇒ 边界生效，C 轮整轮被排除
  {
    const db = makeDb()
    try {
      seed(db, false)
      const rows = copyThroughTurn(db, 'B')
      assert.equal(rows.length, 4, `through_turn='B' 应只复制 A/B 两轮共 4 行，实际: ${JSON.stringify(rows)}`)
      assert.ok(rows.every(r => r.turn_id <= 'B'), '副本里不得出现边界之后的回合')
      assert.ok(
        rows.some(r => r.role === 'assistant' && r.turn_id === 'B'),
        '边界回合**自身**的助手回复应被包含（<= 而非 <）'
      )
    } finally {
      db.close()
    }
  }

  // ② 修复前形状（assistant.turn_id=NULL）⇒ 边界对助手行失效
  {
    const db = makeDb()
    try {
      seed(db, true)
      const rows = copyThroughTurn(db, 'B')
      // A(user) / A(assistant) / B(user) / B(assistant) / C(assistant=NULL) = 5 行
      // —— 只有 C 轮的 **user** 行被 `turn_id <= 'B'` 挡住，而 C 轮的**助手回复**
      // 因 turn_id IS NULL 穿透了边界。这正是本次修复的缺陷现场。
      assert.equal(
        rows.length, 5,
        `前置：NULL 助手行不受边界约束，应比修复后多出 C 轮的助手回复，实际: ${JSON.stringify(rows)}`
      )
      assert.ok(
        rows.filter(r => r.role === 'assistant').length === 3,
        '修复前：三轮的助手回复全部被复制进来（边界只挡住了 user 行）'
      )
      assert.ok(
        rows.some(r => r.role === 'assistant' && r.turn_id === null),
        'NULL turn_id 的助手行会穿透边界 —— 这正是本次要修的缺陷'
      )
    } finally {
      db.close()
    }
  }
})
