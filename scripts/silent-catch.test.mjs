// scripts/silent-catch.test.mjs
// 用户口径「绝不静默吞掉错误」的**棘轮**门禁 —— 第七十三批。
// 只管一档：**空体 + 一个字注释都没有**的 catch / promise-catch / `Err(_) => {}` / `if let Err(..) {}`。
//   为什么只管这档：纯机械、无措辞争议空间，不会因"这算不算有理由"反复假红；
//   "有体但无副作用"那一档（本批量出 21 处）只报告不入门禁，等人逐条读。
// ⚠️ 唯一计数器口径（这条决定基线能不能复算）：先把注释与字符串/字符字面量**按位置抹平**（换行保留 ⇒ 行号仍准），
//   再在抹平后的文本上配平花括号 ⇒ 同行写法 `try { a() } catch { /* 忽略 */ }` 不会被读成空体
//   （v1 就是靠"从下一行开始数深度"把 112 处谎报成空体，那个数字我判定不可用）。
//   扫描范围 = src/** + src-tauri/src/** + src-tauri/crates/** 的 .rs/.ts/.tsx/.vue/.js；
//   排除目录名 node_modules/target/dist/bindings/.git，另排除 vendored 压缩库 src/assets/*.min.js（别人的代码）。
//   Rust 从 #[cfg(test)] 处截断（测试里的忽略不是产品缺陷）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, existsSync } from 'node:fs'
import { join, extname } from 'node:path'

const ROOT = process.env.SILENT_ROOT ?? process.cwd()
const SKIP_DIR = new Set(['node_modules', 'target', 'dist', 'bindings', '.git'])
const VENDOR = [/^src\/assets\/[^\0]*\.min\.js$/]
const SCAN_DIRS = ['src', 'src-tauri/src', 'src-tauri/crates']

function flatten (src, isRs) {
  const out = src.split('')
  const blank = (i, n) => { for (let k = i; k < i + n && k < out.length; k++) if (out[k] !== '\n') out[k] = ' ' }
  let i = 0
  while (i < src.length) {
    const c = src[i], n2 = src.slice(i, i + 2)
    if (n2 === '/*') { let j = i + 2; while (j < src.length && src.slice(j, j + 2) !== '*/') j++; blank(i, Math.min(src.length, j + 2) - i); i += 2; continue }
    if (n2 === '//') { let j = i; while (j < src.length && src[j] !== '\n') j++; blank(i, j - i); i = j; continue }
    if (c === '"' || c === '`' || (isRs && c === "'" && src[i + 1] !== '\\')) {
      const q = c; let j = i + 1
      while (j < src.length) { if (src[j] === '\\') { j += 2; continue }; if (src[j] === q) { j++; break }; if (q !== '`' && src[j] === '\n' && isRs) break; j++ }
      blank(i + 1, Math.max(0, j - i - 2)); i = j; continue
    }
    i++
  }
  return out.join('')
}
function bodyOf (flat, openIdx) {
  let d = 0
  for (let i = openIdx; i < flat.length; i++) {
    if (flat[i] === '{') d++
    else if (flat[i] === '}') { d--; if (d === 0) return { body: flat.slice(openIdx + 1, i), start: openIdx + 1, end: i } }
  }
  return null
}
// 站点形态表：**每条都必须单独有牙**，所以按 kind 分桶计数；T1 对每一类设下限，少一类就红
const SHAPES = [
  { kind: 'catch', re: /(?:^|[^\w$.])catch\s*(?:\([^)]*\))?\s*\{/g },
  { kind: 'promise-catch', re: /\.catch\s*\(\s*(?:\([^)]*\)|\w+)\s*=>\s*\{/g },
  { kind: 'match-Err-arm', re: /\bErr\s*\([^)]*\)\s*=>\s*\{/g },
  // 只认 Err —— `if let Some(x) = y {}` 这种空体是"没用上"不是"吞掉错误"，混进来会让基线背着无关的账
  { kind: 'if-let-Err', re: /\bif\s+let\s+Err\s*\([^)]*\)\s*=\s*[^{;]*\{/g },
  // 第一百一十一批补的第五类：`if let Ok(_) = f()` 的空体 = 成功分支什么都不做、失败分支根本没有，
  // 语义上等价于 `let _ = f();`（第一百零六批 rust-silent-write 只认 callee 是写入类的那些），
  // 而这一类是**任意返回 Result 的调用**（发 WS 消息、写队列、通知子进程…）。实测全仓 0 处 ⇒
  // 没有站点就没有"数量下限"可用，它的牙在 T4 的合成夹具里（见 REQUIRED 上方那段）。
  { kind: 'if-let-Ok-discard', re: /\bif\s+let\s+Ok\s*\([^)]*\)\s*=\s*[^{;]*\{/g }
]
// ⚠️ 下限表必须**独立于 SHAPES**：T1 原先拿 SHAPES 自己的 kind 去查下限，于是"删掉一条形态"会同时
// 删掉它自己的守卫 ⇒ 突变 M4 实测只有 T3 红、T1 照绿（"判别器坏了不能伪装成通过"的新变体）。
// 下限刻意设在实测值的一半上下：它只该在"整类消失"（正则坏了 / 目录改名 / 抹平器坏了）时响，
// 不该被日常 ±几 的漂移触发。实测（2026-09-27）：catch 330、promise-catch 49、match-Err-arm 96、if-let-Err 71。
const REQUIRED = { catch: 200, 'promise-catch': 20, 'match-Err-arm': 50, 'if-let-Err': 50 }
const collectFiles = () => {
  const files = []
  const walk = (rel) => {
    let es
    try { es = readdirSync(join(ROOT, rel), { withFileTypes: true }) } catch { return }
    for (const e of es) {
      const child = `${rel}/${e.name}`
      if (SKIP_DIR.has(e.name) || VENDOR.some((r) => r.test(child))) continue
      if (e.isDirectory()) walk(child)
      else if (['.rs', '.ts', '.tsx', '.vue', '.js'].includes(extname(e.name))) files.push(child)
    }
  }
  for (const d of SCAN_DIRS) walk(d)
  return [...new Set(files)].sort()
}
// 一段代码里"空体且无理由"的吞错站点。抽成函数是为了 T4 能拿**合成输入**跑同一条判定 ——
// 原先这段逻辑长在 scan() 的循环体里，新形态又实测 0 站点，就只能靠"总数下限"守，
// 而下限对 0 站点的形态毫无办法 ⇒ 判据有没有牙，得能用一小段手写代码证明（抄一份判定逻辑
// 就是造第二份真相，所以 scan 也改成调这里）。
function swallowSites (src, isRs) {
  const byKind = {}, sites = { n: 0 }
  let cut = src
  if (isRs) { const i = cut.indexOf('#[cfg(test)]'); if (i > 0) cut = cut.slice(0, i) }
  const flat = flatten(cut, isRs)
  for (const { kind, re } of SHAPES) {
    re.lastIndex = 0
    let m
    while ((m = re.exec(flat))) {
      byKind[kind] = (byKind[kind] ?? 0) + 1
      const found = bodyOf(flat, m.index + m[0].length - 1)
      if (!found) continue
      // 口径精确到"花括号之间那一段"：抹平后为空 ⇒ 里面只有空白或注释；再看**同一段的原文**里有没有
      // ≥8 字的理由注释。⚠️ 窗口只能取这一段，取"往后 400 字符"会把后面代码的注释算成这里的理由
      // （实测把 Live2DManager 的 7 处读成 1 处 ⇒ 假绿，比假红更贵）。
      // 判"空体"必须看**原文**，不能看抹平后的文本：抹平会把字符串内容挖空，于是
      // `.catch(() => '')`（返回空串当兜底，是有意的降级）被读成空体 ⇒ 假阳性（实测 gateway.ts 就中过）。
      const rawBody = cut.slice(found.start, found.end)
      const comments = rawBody.match(/\/\*[\s\S]*?\*\/|\/\/[^\n]*/g) || []
      const codeLeft = comments.reduce((s, c) => s.split(c).join(''), rawBody).replace(/\s+/g, '')
      // 理由的长短按**去掉注释符号与空白后的字符数**算，且**不挑文字种类**：原先把 ASCII 字母也剥掉，
      // 导致 `// Ignore parameter errors`、`/* best-effort */` 这类英文理由一律不算理由（实测中过）。
      // 尾随注释（`} catch { /* x */ } // 说明`）算这里的理由，因为它在同一行、读者看得见；
      // 但**不看下一行**，否则后面代码的注释会给这里的空体发通行证。
      const nl = cut.indexOf('\n', found.end)
      const tail = cut.slice(found.end, nl < 0 ? cut.length : nl)
      const tailComments = tail.match(/\/\*[\s\S]*?\*\/|\/\/[^\n]*/g) || []
      const hasReason = [...comments, ...tailComments].some((c) => c.replace(/\/\*|\*\/|\/\/|\s/g, '').length >= 8)
      if (codeLeft === '' && !hasReason) sites.n++
    }
  }
  return { byKind, sites: sites.n }
}
const scan = () => {
  const perFile = {}, byKind = {}
  for (const f of collectFiles()) {
    let src
    try { src = readFileSync(join(ROOT, f), 'utf8') } catch { continue }
    const isRs = extname(f) === '.rs'
    const r = swallowSites(src, isRs)
    for (const [k, n] of Object.entries(r.byKind)) byKind[k] = (byKind[k] ?? 0) + n
    if (r.sites > 0) perFile[f] = r.sites
  }
  return { perFile, byKind, fileCount: collectFiles().length }
}

// 基线**已清空**（2026-09-27）：建立时是 52 处 / 17 个文件，批次 74–79 逐批改完并逐条删条目，
// 现在全仓生产代码里"空体且无理由"的吞错站点为 0 ⇒ 本锚从"棘轮"转成"零位线"：
// 任何文件出现该形状都直接红（T2 的"未登记"那一支现在对全部文件生效），不再有任何豁免。
// Rust 侧的静默历史上走 `let _ =` / `.ok();` —— 那是"丢弃 Result"，由第一百零六/零八批的
// `rust-silent-write` 按 callee 管；本锚补上第五类 `if let Ok(_) = …` 之后，
// "分支型丢弃"里"成功分支也不做什么、失败分支不存在"这一形也归这里管（两类口径不重叠，各有牙）。
const BASELINE = {}

test('T1 采集器自检：每种吞错形态都必须真的在扫（少一类 = 整类静默失踪）', () => {
  const { byKind, fileCount } = scan()
  assert.ok(fileCount > 300, `只扫到 ${fileCount} 个生产文件（实测 396）⇒ 遍历被截断或目录改名，下面的数字全部失去意义`)
  const dead = Object.entries(REQUIRED).filter(([kind, min]) => (byKind[kind] ?? 0) < min).map(([kind, min]) => `${kind}=${byKind[kind] ?? 0}（下限 ${min}）`)
  assert.deepEqual(dead, [], '这些吞错形态采到的数量低于下限 ⇒ 正则或抹平器坏了，门禁正在对不存在的范围报"干净"：' + dead.join(', '))
})

test('T2 各文件的静默吞错站点数不得超过基线（棘轮只许往回转）', () => {
  const { perFile } = scan()
  const worse = Object.entries(perFile)
    .filter(([f]) => f in BASELINE)
    .map(([f, n]) => [f, BASELINE[f], n])
    .filter(([, cap, n]) => n > cap)
  assert.deepEqual(worse.map(([f, cap, n]) => `${f}: 基线 ${cap} → 现 ${n}`), [], '已有文件的新增静默吞错站点：当场记日志/上抛，或把 UI 文案与上下文补齐')
  const fresh = Object.entries(perFile).filter(([f]) => !(f in BASELINE) && perFile[f] > 0)
  assert.deepEqual(fresh.map(([f, n]) => `${f}=${n}`), [], '未登记的文件里出现静默吞错站点 ⇒ 要么修，要么显式登记进 BASELINE 并写明为什么这次修不了')
})

test('T3 基线不得落后于现状（修完就删条目，别让表烂成随意口子）', () => {
  const { perFile } = scan()
  const stale = Object.entries(BASELINE)
    .filter(([f, cap]) => perFile[f] !== cap)
    .map(([f, cap]) => `${f}: 基线 ${cap} → 现 ${perFile[f] ?? '文件已无此类站点'}`)
  assert.deepEqual(stale, [], '基线与实测不逐位吻合：站点减少了就把条目删掉/下调，这是刻意的摩擦')
})

// T4 合成夹具：每一类形态都要能被抓到，每一类"已处理/不该抓"的写法都要不被抓到。
// 为什么要有这一条（第一百一十一批）：T1 的 REQUIRED 是**数量下限**，只能抓"整类消失"；
// 而一类形态如果今天全仓 0 处（`if let Ok(_)` 就是），它的下限只能是 0 ⇒
// 正则写坏了也不会红，那条判据就成了装饰品。唯一能给这类形态牙的办法是手写输入。
test('T4 每类形态各一枚合成正例；三类"不该抓"的写法不许被误抓', () => {
  const POS = [
    ['catch', 'rs', 'fn a() { match x { Ok(v) => v } } \ntry { foo() } catch { }'],
    ['promise-catch', 'ts', 'const p = f().then(v => v)\np.catch(() => { })'],
    ['match-Err-arm', 'rs', 'fn a() { match send(m) { Ok(v) => v, Err(_) => { } } }'],
    ['if-let-Err', 'rs', 'fn a() { if let Err(e) = flush() { } }'],
    ['if-let-Ok-discard', 'rs', 'fn a() { if let Ok(_) = ws.send(msg) { } }'],
  ]
  const NEG = [
    ['rs', 'fn a() { if let Ok(_) = ws.send(msg) { log_ok(); } }'],       // 体里有副作用 ⇒ 不是空体
    ['rs', 'fn a() { if let Ok(_) = ws.send(msg) { /* 投递失败由心跳兜底 */ } }'], // 有 ≥8 字理由
    ['ts', "f().catch(() => '')"],                                        // 返回空串是有意的降级，不是吞
    ['rs', 'fn a() { if let Ok(v) = parse(s) { use_it(v); } }'],           // 用了值且有动作
  ]
  const bad = []
  for (const [kind, ext, snippet] of POS) {
    const r = swallowSites(snippet, ext === 'rs')
    if (!(r.byKind[kind] > 0)) bad.push(`正例 ${kind} 没被抓到（byKind=${JSON.stringify(r.byKind)}）`)
    if (r.sites !== 1) bad.push(`正例 ${kind} 应当算 1 个"空体且无理由"站点，实得 ${r.sites}`)
  }
  for (const [ext, snippet] of NEG) {
    const r = swallowSites(snippet, ext === 'rs')
    if (r.sites !== 0) bad.push(`反例被误判为吞错站点（sites=${r.sites}）：${snippet.slice(0, 60)}`)
  }
  assert.deepEqual(bad, [], '采集器对形态的判别力已经不可信 ⇒ 下面的零位线读数全部失去意义：' + bad.join('; '))
  // 形态表与"哪些形态至少有合成正例"必须双向对得上：只加形态不加正例 = 新那一类其实没牙
  const covered = new Set(POS.map(([k]) => k))
  const naked = SHAPES.map(s => s.kind).filter(k => !covered.has(k))
  assert.deepEqual(naked, [], '这些形态进了 SHAPES 却没有合成正例 ⇒ 它坏了也没人知道：' + naked.join(', '))
})
