// scripts/lib-test-scope.mjs —— 「这一段 Rust 代码只进测试构建」的共用判别器。
//
// 为什么要有共用件（第一百一十七批）：`testScopeRanges` 原先住在 no-hardcoded-secrets 锚里，
// 而 http-auth-surface 的 H3 也要问同一个问题（"包住这一个 TcpListener::bind 的是哪个 #[cfg(test)]"）。
// 自己再写一份括号扫描器的代价我当场付过一次：第一版把 `State<'_, T>` 里的撇号当字符串开头，
// 于是吃到下一个 `'` 为止 —— 把 stream.rs 测试块里的 bind 误判成"在生产代码里"。
// 生命周期撇号、原始字符串 `r#"…"#`、非 BMP 字符这三件事，这里每一样都曾是一条真缺陷（评审批 90 的 B2、
// 批 99 的 B-2），所以**只留一份实现**。第一百一十九批之后连"这条 cfg 算不算测试门"也只剩一份
// （`isCfgTestAttr`）—— 上一批我在锚里另抄了一条 cfg 正则，两边同错同改的代价见下。
//
// 口径：maskNonCode 是**等长掩码**（注释与字符串换成空格 ⇒ 偏移与行号一位不动），
// 与 lib-sql-scan.mjs 里那份 stripComments **不是同一个等价类**（批 110 量出 8 个行为类）⇒ 别合并。
//
// 第一百二十一批评审（B-120-3/5）打掉的三条，都在这份文件里，写下来免得下次又"优化"回去：
// · `cfg_attr` 不是测试段的证据（它只条件地加属性，从不 gate 编译）—— 真仓 `turn_persist.rs:971` 正踩；
// · 文件首内属性可以**有很多条且任意顺序**（`#![allow(dead_code)]` 在 `#![cfg(test)]` 前面是合法写法）
//   ⇒ 只看"第一条"会误报，要扫**开头的内属性段**；
// · cfg 谓词里有嵌套括号（`all(not(feature = "y"), test)`、裸 `cfg(test, feature = "x")`）
//   ⇒ 用 `[^)]*` 匹配跨不过去，那些**真只进测试**的写法会被判成产品码 = 响亮误报。
// 规则：R73（文件头注释）、R2（不新增依赖）、R12（不 panic）
import { dirname } from 'node:path'

/**
 * 把注释与字符串字面量**抹成等长空格**（偏移不漂，行号仍对得上）。
 * Rust 的原始字符串 `r#"…"#` 与生命周期 `'a` 都要认：前者不认会让闭引号漂到下一行，
 * 后者把 `'` 当字符串开头会一路吃到下一个 `'` 为止 —— 两个方向都会把整段产品代码划成"串内"。
 */
export function maskNonCode(src, isRust) {
  // 必须按 **UTF-16 单元**切（`src.split('')`），不能用 `[...src]`（码点数组）：后者会让每个非 BMP
  // 字符（emoji）在输出里少 1 个单元 ⇒ 返回串比原文短 ⇒ 我拿这些偏移去和**原始串**上算出的行起点
  // 比较时整体前漂，漂进测试桶的方向是静默放过（评审批次 90 的 B2）。
  // 本仓实测：14 个 `.rs` 含非 BMP 字符，`testScopeRanges` 的 276 条区间里 247 条错位。
  const o = src.split('')
  let i = 0
  while (i < o.length) {
    const c = o[i], n = o[i + 1]
    if (c === '/' && n === '/') { while (i < o.length && o[i] !== '\n') { o[i] = ' '; i++ }; continue }
    if (c === '/' && n === '*') {
      let depth = 0
      do {
        if (o[i] === '/' && o[i + 1] === '*') { depth++; o[i] = ' '; o[i + 1] = ' '; i += 2; continue }
        if (o[i] === '*' && o[i + 1] === '/') { depth--; o[i] = ' '; o[i + 1] = ' '; i += 2; continue }
        o[i] = ' '; i++
      } while (i < o.length && depth > 0)
      continue
    }
    if (isRust && c === 'r' && /[#"]/.test(n || '')) {
      let hashes = 0, j = i + 1
      while (o[j] === '#') { hashes++; j++ }
      if (o[j] !== '"') { i++; continue }
      const close = '"' + '#'.repeat(hashes)
      j++
      while (j < o.length) { if (o[j] === '"' && o.slice(j, j + close.length).join('') === close) { j += close.length; break } j++ }
      for (let k = i; k < Math.min(j, o.length); k++) o[k] = ' '
      i = j
      continue
    }
    if (c === '"' || (isRust && c === `'` && !/[A-Za-z0-9_]/.test(o[i - 1] || '') && !/\s/.test(n || '') && o[i + 2] === `'`) || (!isRust && c === `'`)) {
      const q = c
      let j = i + 1
      while (j < o.length) { if (o[j] === '\\') { j += 2; continue }; if (o[j] === q) { j++; break }; j++ }
      for (let k = i; k < Math.min(j, o.length); k++) if (o[k] !== '\n') o[k] = ' '
      i = j
      continue
    }
    i++
  }
  return o.join('')
}

/** 配平地摘掉 `arg` 里所有 `pred(...)` 子表达式（任意深度）。找不到配平就整串放弃（宁缺勿误判）。 */
function dropPredicate(arg, pred) {
  let out = ''
  for (let i = 0; i < arg.length;) {
    const isWord = i === 0 || !/[\w]/.test(arg[i - 1])
    if (isWord && arg.startsWith(pred, i) && /^\s*\(/.test(arg.slice(i + pred.length))) {
      let j = i + pred.length
      while (arg[j] === ' ' || arg[j] === '\t' || arg[j] === '\n' || arg[j] === '\r') j++
      if (arg[j] !== '(') { out += arg[i++]; continue }
      let d = 0
      for (; j < arg.length; j++) { if (arg[j] === '(') d++; else if (arg[j] === ')' && --d === 0) { j++; break } }
      if (d !== 0) return null                       // 括号不配平 ⇒ 不猜，判"不是测试门"
      out += ' '
      i = j
      continue
    }
    out += arg[i++]
  }
  return out
}

/**
 * `cfg( … )` 的参数串是否**证明这段只进测试构建**。保守向（判错的代价分两种，选响亮的那种）：
 * - 先摘掉 `not(...)`（那里面的 `test` 意思是"产品才要"）与 `any(...)`（"测试或别的"，不必然测试），
 * - 剩下的部分里还有 `test` 这个词，才算测试门。
 * ⇒ `cfg(test)`、`cfg(all(not(feature = "y"), test))`、裸 `cfg(test, feature = "x")` = **真**；
 *   `cfg(not(test))`、`cfg(all(feature = "x", not(test)))`、`cfg(any(test, feature = "z"))` = **假**。
 */
export function isCfgTestArg(arg) {
  const noNot = dropPredicate(arg, 'not')
  if (noNot === null) return false
  const noAny = dropPredicate(noNot, 'any')
  if (noAny === null) return false
  return /\btest\b/.test(noAny)
}

/** 一条**完整属性文本**（`#[…]` 或 `#![…]`）是不是测试门。`cfg_attr` 恒为假（见文件头）。
 *  ⚠️ 先把**字符串字面量抹成空格**再找那个词：调用方喂进来的可能是"只抹了注释"的文本，
 *  于是 `#[cfg(feature = "test")]`（特性名里带 test）与 `#[doc = "…cfg(test)…"]`（文档串里引用了一下）
 *  都会被我原本的正则当成测试门 ⇒ 一条"这段只进测试"的**静默放过**通道（评审批 123 的 B-123-1）。
 *  字符串外真有 `test` 才算：`cfg(all(feature = "mock", test))` 仍是**真**。 */
export function isCfgTestAttr(rawText) {
  const text = maskNonCode(rawText, true)
  if (!/^#!?\[/.test(text)) return false
  if (/\bcfg_attr\s*\(/.test(text)) return false
  const m = /\bcfg\s*\(/.exec(text)
  if (!m) return false
  let i = m.index + m[0].length, d = 1
  while (i < text.length) { if (text[i] === '(') d++; else if (text[i] === ')' && --d === 0) break; i++ }
  if (d !== 0) return false
  return isCfgTestArg(text.slice(m.index + m[0].length, i))
}

/** 文件**开头那段内属性**（Rust 只允许内属性出现在文件最前、任何条目之前）里有没有测试门。 */
function leadingInnerGate(masked) {
  const run = /^\s*((?:#!\[[^\]]*\]\s*)+)/.exec(masked)
  if (!run) return false
  return [...run[1].matchAll(/#!\[[^\]]*\]/g)].some(x => isCfgTestAttr(x[0]))
}

const ATTR = /#!?\[[^\]]*\]|#\[test\]/g
/** **测试函数属性**：`#[test]` 与它的异步变体 `#[tokio::test]` / `#[test_log::test]` / `#[a::b::test(…)]`。
 *  ⚠️ 为什么这条要单独认（任务 #25）：本仓有**若干"整文件都是测试"的模块**（形状如 `anima/e2e.rs`、
 *  `media/mock.rs`、`keyring/tests.rs`、`src/drift_guard.rs`；条数会漂 ⇒ 要数就现跑 `isTestOnlyFile`，别在这里写死），
 *  它们的门在**父级的 `#[cfg(test)] mod xxx;`** 上，而本尺子是**逐文件**扫的 ⇒ 看不见那道门，
 *  于是那 48 个 `#[tokio::test]` 函数体今天被当产品代码读（截至 `9c27a87` 实测：全仓异步测试属性 **393** 处，
 *  其中 345 处本来就落在同文件某个 `#[cfg(test)] mod` 区间内 ⇒ 缺的就是这 48 处；本改动把它们全接上 ⇒ 0 处）。
 *  ⇒ 十格夹具（含"名字里带 test 但不是 test"与"cfg_attr 从不 gate"两条反例）钉在 http-auth-surface 的 ⑬。
 *  方向 = **响亮误报**（测试夹具里的假 token 会被 N 面报成"产品硬编码密钥"），不是静默放过。
 *  ⚠️ 不许扩到 `cfg_attr`（那条从不 gate 编译，见上）也不许认名字里带 test 的别的属性：
 *  正则把 `test` 钉成**最后一个路径段**且整条属性到此结束 ⇒ `#[test_case]` / `#[rustfmt::skip]` 不匹配。 */
const TEST_FN_ATTR = /^#\[\s*(?:\w+\s*::\s*)*test\s*(?:\([^\]]*\)\s*)?\]$/

/**
 * 返回该 `.rs` 文件里**被测试属性覆盖的字符区间**。按括号配平切，不按"第一条标记串的位置"切：
 * `#[cfg(test)] mod x;` 是声明，本体在别的文件 ⇒ 进块前遇到 `;` 就放弃这个区间。
 * 花括号不配平时**不返回区间**（宁可多报一处、把产品代码当产品代码，也不静默放过）。
 */
export function testScopeRanges(src) {
  const masked = maskNonCode(src, true)
  if (leadingInnerGate(masked)) return [[0, masked.length]]
  const ranges = []
  let m
  ATTR.lastIndex = 0
  while ((m = ATTR.exec(masked))) {
    const t = m[0]
    const gated = TEST_FN_ATTR.test(t) || (t[1] !== '!' && isCfgTestAttr(t))
    if (!gated) continue
    let i = m.index + t.length
    let depth = -1
    while (i < masked.length) {
      const c = masked[i]
      if (depth === -1 && (c === ';' || c === '}')) break     // 声明或属性挂在非块上 ⇒ 不切区间
      if (c === '{' && depth === -1) depth = 0
      if (depth >= 0) {
        if (c === '{') depth++
        else if (c === '}') { depth--; if (depth === 0) { ranges.push([m.index, i]); break } }
      }
      i++
    }
  }
  return ranges
}

/** 以下两支自 `http-auth-surface` 整块搬来（第一百九十批）。搬动不许改行为：锚那边 H1 的 ⑧/⑩/⑪ 夹具格
 *  继续钉它们。为什么搬：`no-hardcoded-secrets` 的 N 面要问同一个问题（"这个整文件都是测试的模块算不算
 *  产品码"），而它今天看不见挂在**父文件**上的 `#[cfg(test)] mod xxx;` ⇒ 5 个整文件测试模块里的字面被
 *  当产品码读（任务 #25 的残留）。同一把尺子只留一份实现（第一百一十七批为 `testScopeRanges` 立的那条）
 *  ⇒ 第二把锚接的是这里，不是再抄一份。reader 刻意留在各锚里（它吃各自的 ROOT），这里只收注入式的
 *  `(relPath, read, cache)`。⚠️ 第三参数是进程级 memo 缓存：同一 relPath 跨两个不同 ROOT 共享缓存会串
 *  ⇒ 换 ROOT 要换一个新的 Map。
 */
/** 这条 `mod <name>;` 声明**自身**挂着 cfg(test) 吗？正向扫：拿每条 `#[cfg(...test...)]`，
 *  跳过其后紧接的空白与别的属性，第一个 token 必须就是 `mod <name>;`（可以带 `pub`/`pub(..)`）。
 *  ⚠️ 上一版写成"属性与 `mod` 之间允许 ≤80 个任意字符" ⇒ 把 `pub mod mock;` 改成无条件
 *  （mock HTTP 服务器真的编进产物）、上面留着一条不相干的 `#[cfg(test)] mod x;`，锚照样 4/4 全绿
 *  ——评审批 117 的 B-117-R1，我自己复现过：变异落地后 H3 仍然绿。 */
export function cfgTestOnModDecl(src, modName) {
  const esc = modName.replace(/[\\^$*+?.()|[\]{}]/g, '\\$&')
  const decl = new RegExp(`^(?:pub(?:\\([^)]*\\))?[ \\t]+)?mod[ \\t]+${esc}[ \\t]*;`)
  const attrRe = /#\[[^\]]*\]/g
  let m
  while ((m = attrRe.exec(src))) {
    // 谓词判断只留一份实现（共用件），这条锚里不再另抄 cfg 正则 —— 上一批两处同错，
    // `all(not(feature = "y"), test)` 与裸 `cfg(test, feature = "x")` 两形都被判成"不是测试门"
    //（评审 B-120-5：那是**真只进测试**的写法，误报方向响亮，但会逼人把判据改松）
    if (!isCfgTestAttr(m[0])) continue
    if (src[m.index + 1] === '!') continue                       // `#![…]` 是文件级内属性，不归这条管
    // 属性之后只许再出现空白与**别的属性**；跳完之后第一个 token 必须就是这条 `mod` 声明
    let j = m.index + m[0].length
    for (;;) {
      while (j < src.length && /\s/.test(src[j])) j++
      if (src[j] !== '#' || src[j + 1] === '!' || src[j + 1] !== '[') break
      const close = src.indexOf(']', j + 2)
      if (close < 0) break
      j = close + 1
    }
    if (decl.test(src.slice(j))) return true
  }
  return false
}

/** 递归找父声明：`a/b.rs` 的父在现代布局是 `a/mod.rs`、旧布局是 `a.rs` ⇒ 两种都要试。
 *  命中挂在**这条 `mod` 上**的 `#[cfg(test)]` 即真；父自己又只进测试（再往上一层）也算真。 */
export function isTestOnlyFile(relPath, read, cache = new Map()) {
  if (cache.has(relPath)) return cache.get(relPath)
  cache.set(relPath, false)                                   // 先占位，防递归
  const dir = dirname(relPath), base = relPath.slice(dir.length + 1).replace(/\.rs$/, '')
  // `a/b/mod.rs` 的声明者在 `a/` 那一层：`a.rs`（旧布局）、`a/mod.rs`（现代），
  // **以及 crate 根的 `a/lib.rs` / `a/main.rs`** —— 上一版没有后两个，于是真仓形状
  // （`yeli-core/src/media/mod.rs` 由 `src/lib.rs` 的 `pub mod media;` 声明）这条链在 crate 根
  // 断掉，合法写法被误报"进了产物"（评审 B-120-4 第二半）。多出来的候选读不到就 continue，
  // 不会把假的说成真的。
  const cands = base === 'mod'
    ? [`${dirname(dir)}.rs`, `${dirname(dir)}/mod.rs`, `${dirname(dir)}/lib.rs`, `${dirname(dir)}/main.rs`]
    // 顶层**普通**模块（`src/x.rs`）的父同样可能是 crate 根的 `lib.rs`/`main.rs` —— 第一百九十批
    // 搬完用真仓量才发现只补了 `mod.rs` 那一支：`feature_verify.rs`、`real_machine_verify.rs`
    // 由 `yeli-core/src/lib.rs` 的 `#[cfg(test)] mod …;` 声明，却被读成"产品文件"。
    // 多出来的候选读不到就 continue ⇒ 只会**少判**不会误判成 true。
    : [`${dir}/mod.rs`, `${dir}.rs`, `${dir}/lib.rs`, `${dir}/main.rs`]
  // `a/b/mod.rs` 这个文件的模块名是 **`b`**（目录名），不是空串 —— 上一版留成 '' 后立刻 break，
  // 于是"父自己又只进测试"那句注释在 `mod.rs` 这一支上是**死代码**（评审批 117 的 B-117-R2 第二半）。
  const modName = base === 'mod' ? dir.split('/').pop() : base
  let r = false
  for (const parentRel of cands) {
    const src = read(parentRel)
    if (src === null) continue
    if (cfgTestOnModDecl(src, modName)) { r = true; break }
    if (isTestOnlyFile(parentRel, read, cache)) { r = true; break }
  }
  cache.set(relPath, r)
  return r
}
