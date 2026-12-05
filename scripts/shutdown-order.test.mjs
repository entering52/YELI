// scripts/shutdown-order.test.mjs
// 「关机预算 3s ⇒ 顺序就是预算分配」——评审 §7.44（批次 37）+ §7.45（批次 38）。
// `request_ordered_shutdown` 用 timeout(3s, ordered_shutdown()) 兜着整段，超时直接
// `app.exit(0)`。整段里"错过就丢"的只有两件：
//   · 窗口位置 —— **全仓唯一**写点，且排在两处**无界**等待（启动 worker 完成轮询、
//     轮询线程 join）之后就永远做不到 ⇒ 必须放最前面（§7.45）
//   · WAL checkpoint(TRUNCATE) —— 必须晚于所有写者停止（否则边写边收口，TRUNCATE 只会
//     拿不到锁而空转），又必须早于那六处外部回收（否则 2s + 回收把预算吃光，§7.44）
// 这类判据没法用行为测试廉价覆盖（要真 AppHandle），所以取静态形状：**按下标比位置**。
// 两条防自欺的硬约束：
//   ① 函数边界取"到下一个 `fn request_ordered_shutdown(` 为止"，边界一旦消失就红 ——
//      否则切片会悄悄漂到别的函数上，判据在空集上永远绿（§7.14 那族整类缺席）。
//   ② 每个阶段标记都必须**恰好出现一次**：0 次=整类缺席，2 次=substring 撞车
//      （本仓真实踩过 `pm.shutdown` vs `pm.shutdown_all`、`running.store` vs
//      `anima_running.store`）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stripComments } from './config-contract.mjs'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const LIB = join(ROOT, 'src-tauri/src/lib.rs')
const APP_SERVER = join(ROOT, 'src-tauri/crates/yeli-core/src/runtime/app_server.rs')

/** 取 `from` 起、到下一个 `next` 标记前的那段。**不做花括号配平**：本仓 Rust 的 format! 串里
 *  就有 `{}`，配平会被字符串骗（§7.39 同族）；而"下一个函数定义"这个边界本身唯一且够用。 */
function fnBody(src, from, next, where) {
  const a = src.indexOf(from)
  assert.ok(a >= 0, `${where}：找不到函数起点「${from}」⇒ 签名改过，本锚等于在看空气`)
  const b = src.indexOf(next, a + from.length)
  assert.ok(b > a, `${where}：找不到函数终点标记「${next}」⇒ 切片边界失效，判据正在看别处`)
  return src.slice(a, b)
}

// 必须剥注释再扫：本函数的说明里就写着 app.exit(0) 与 checkpoint，扫原文会把注释当成代码
const libCode = stripComments(readFileSync(LIB, 'utf8'), false)
const ORDERED = fnBody(libCode, 'async fn ordered_shutdown(', 'fn request_ordered_shutdown(', 'lib.rs')
const REQUEST = fnBody(libCode, 'fn request_ordered_shutdown(', '#[tauri::command]', 'lib.rs')

/** 四个阶段：**后一阶段的每个标记都必须晚于前一阶段的每个标记** */
const PHASES = [
  { name: '① 放行关闭 + 存窗口位置', marks: [/\*guard = true/, /save_all_positions\(app\)/] },
  { name: '② 停写者（含两处无界等待）', marks: [/startup\.cancelled\.store\(true/, /worker_finished\.load/, /\brunning\.store\(false/, /handle\.join\(\)/, /\.shutdown_all\(app\)/, /anima_running\.store\(false/, /reembed_cancel\.store\(true/, /env_cache\.stop\(\)/] },
  { name: '③ 数据库收口', marks: [/wal_checkpoint\(TRUNCATE\)/] },
  { name: '④ 尽力而为的回收与退出', marks: [/shell_mgr\.kill_all\(\)/, /pm\.shutdown_all\(\)/, /shell_svc\.shutdown\(\)/, /pty\.kill_all\(\)/, /a2a_svc\.stop\(\)/, /pm\.shutdown\(\)/, /from_millis\(200\)/, /EVENT_APP_SHUTDOWN/, /app\.exit\(0\)/] },
]

const at = (body, re) => body.search(re)
const hits = (body, re) => (body.match(new RegExp(re.source, 'g')) || []).length
const src = (re) => re.source

/** 阶段判据：**后一阶段出现的每个标记都必须晚于前一阶段出现的每个标记**。
 *  标记缺席不在这里报 —— "整类缺席"是 completeness，归 T1（每个标记恰好一次）管；
 *  这里只管次序，这样夹具可以用**最小子集**来表达一种顺序，而不必抄齐 21 个标记。 */
function auditPhases(body) {
  const problems = []
  for (let i = 0; i < PHASES.length; i++) {
    for (const re of PHASES[i].marks) {
      const mine = at(body, re)
      if (mine < 0) continue
      for (let j = i + 1; j < PHASES.length; j++)
        for (const later of PHASES[j].marks) {
          const l = at(body, later)
          if (l >= 0 && l < mine) problems.push(`${src(re)}（阶段${i}）排在了 ${src(later)}（阶段${j}）之后`)
        }
    }
  }
  return problems
}

test('判别器自检：阶段标记在 ordered_shutdown 里各恰好出现一次', () => {
  const all = PHASES.flatMap((p) => p.marks)
  const bad = all.map((re) => [src(re), hits(ORDERED, re)]).filter(([, n]) => n !== 1)
  assert.deepEqual(bad, [], '标记出现 0 次或多次 ⇒ 顺序判据会在没在看的地方永远绿（0=整类缺席，2=substring 撞车，如 pm.shutdown 与 pm.shutdown_all）')
  assert.equal(hits(REQUEST, /from_secs\(3\)/), 1, '3s 预算标记应只在 request_ordered_shutdown 里出现一次')
  assert.equal(PHASES.length, 4, '阶段数被改 ⇒ 下面的夹具计数要一起改')
})

test('四阶段整体推进：位置最先 → 停写者 → 数据库收口 → 尽力而为的回收', () => {
  assert.deepEqual(auditPhases(ORDERED), [], '关机阶段不再按 ①②③④ 整体推进')
})

test('整段关机被硬超时兜着，超时那条支路必须显式 log（否则"没收口"是静默的）', () => {
  assert.match(REQUEST, /timeout\(\s*StdDuration::from_secs\((\d+)\)/, 'request_ordered_shutdown 不再包 timeout ⇒ 关机会无界等待')
  assert.match(REQUEST, /Shutdown timed out/, '超时支路没有 emit_log ⇒ 用户只看到"位置没记住"，日志里什么都没有')
  assert.equal(hits(REQUEST, /app\.exit\(0\)/), 1, '超时支路仍要自己 exit（否则超时后进程挂住）')
})

test('跨文件预算契约：内层线程关机 bound 必须严格小于外层总预算（收口就排在它后面）', () => {
  const inner = /shutdown_all_threads_bounded\(\s*std::time::Duration::from_secs\((\d+)\)/.exec(
    stripComments(readFileSync(APP_SERVER, 'utf8'), false))
  assert.ok(inner, 'app_server.rs 那处 shutdown_all_threads_bounded 换了写法 ⇒ 读不到 bound')
  const outer = /timeout\(\s*StdDuration::from_secs\((\d+)\)/.exec(REQUEST)
  assert.ok(outer, '读不到外层总预算')
  const i = Number(inner[1]), o = Number(outer[1])
  assert.ok(i < o, `内层 bound ${i}s ≥ 外层预算 ${o}s ⇒ 数据库收口必然在它被掐断之前做不到`)
})

test('夹具：阶段判据分辨得出三种顺序，且判别器不是照抄仓库', () => {
  const good = [
    'async fn ordered_shutdown(app: &AppHandle) {',
    '  { *guard = true; }',
    '  WindowManager::save_all_positions(app).ok();',
    '  startup.cancelled.store(true, Ordering::SeqCst);',
    '  while !startup.worker_finished.load(Ordering::SeqCst) {}',
    '  let _ = handle.join();',
    '  runtime.inner().shutdown_all(app).await;',
    '  anima_running.store(false, Ordering::SeqCst);',
    '  env_cache.stop();',
    '  conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");',
    '  shell_mgr.kill_all().await;',
    '  tokio::time::sleep(Duration::from_millis(200)).await;',
    '  app.exit(0);',
    '}',
  ].join('\n')
  // 批次 37 之前的形状：位置与收口都压在回收后面
  const preBatch37 = [
    'async fn ordered_shutdown(app: &AppHandle) {',
    '  { *guard = true; }',
    '  startup.cancelled.store(true, Ordering::SeqCst);',
    '  while !startup.worker_finished.load(Ordering::SeqCst) {}',
    '  let _ = handle.join();',
    '  runtime.inner().shutdown_all(app).await;',
    '  anima_running.store(false, Ordering::SeqCst);',
    '  env_cache.stop();',
    '  shell_mgr.kill_all().await;',
    '  tokio::time::sleep(Duration::from_millis(200)).await;',
    '  conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");',
    '  WindowManager::save_all_positions(app).ok();',
    '  app.exit(0);',
    '}',
  ].join('\n')
  // 批次 38 之前的形状：只有位置还在无界等待后面
  const preBatch38 = good.replace('  WindowManager::save_all_positions(app).ok();\n', '')
    .replace('  shell_mgr.kill_all().await;', '  WindowManager::save_all_positions(app).ok();\n  shell_mgr.kill_all().await;')
  assert.deepEqual(auditPhases(good), [], '当前形状必须判为干净，否则判据看不见东西会伪装成"顺序是对的"')
  const p37 = auditPhases(preBatch37)
  assert.ok(p37.length >= 2, `批次 37 之前的形状应至少报 2 条，实际 ${p37.length}`)
  assert.ok(p37.some((s) => /save_all_positions/.test(s)), '必须点名"位置排在回收之后"')
  assert.ok(p37.some((s) => /wal_checkpoint/.test(s)), '必须点名"收口排在回收之后"')
  const p38 = auditPhases(preBatch38)
  assert.ok(p38.length >= 2 && p38.every((s) => /save_all_positions/.test(s)), `批次 38 之前只有位置违规，实际：${p38.join(' | ')}`)
})
