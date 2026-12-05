// scripts/lib-sql-scan.mjs —— SQL 文本采集器（从 scripts/sql-text.test.mjs 搬出，第一百一十四批）
//
// 为什么搬出来：判据那一半在批 108–114 里一路长到 818 行，越过 `file-size` 的 800 上限；
// 采集器这一半（注释掩码 → 字面量 → 逐槽分类 → 全仓扫描）是**纯函数 + 一张口径表**，
// 与"哪些算债、登记表长什么样"没有共享一行代码。搬出来不是审美，是让两边各自还能长。
//
// ⚠️ 这份 `stripComments` 与 `scripts/lib-mask.mjs` 那份**不是同一个等价类**（批 110 实测
// 10 份掩码实现分属 8 个行为类）：本份额外认 Rust 原始串 `r#"…"#` 与生命周期撇号，
// 换过去会改变 sql-text 的读数。两份各自被自己的锚钉着，别"顺手合并"。
//
// 口径（什么算一条 SQL 字面量、什么算一个槽）的全部细节都写在下面的注释里，搬运一字未改。

import { readFileSync, readdirSync, existsSync } from 'node:fs'
import { join, extname, relative, sep } from 'node:path'
const ROOT = process.env.SQLTEXT_ROOT || process.cwd()
const SCAN_PREFIXES = ['src', 'src-tauri/src', 'src-tauri/crates']
const EXT_OK = new Set(['.ts', '.vue', '.rs'])
const SKIP_DIRS = new Set(['target', 'vendor', 'node_modules', 'dist', '.git'])

const STMT_KW = /\b(SELECT|INSERT\s+(?:OR\s+\w+\s+)?INTO|UPDATE\s+(?:OR\s+\w+\s+)?\w+\s+SET|DELETE\s+FROM|CREATE\s+TABLE|ALTER\s+TABLE|DROP\s+TABLE|CREATE\s+INDEX|DROP\s+INDEX|REPLACE\s+INTO|PRAGMA\s+\w+|VALUES\s*\(|WHERE)\b/i
// ↑ `INSERT\s+(?:OR\s+\w+\s+)?INTO` / `UPDATE\s+(?:OR\s+\w+\s+)?\w+\s+SET`（阶段三收尾，2026-12-05）：原先是 `INSERT\s+INTO`，认不出 SQLite 的冲突策略前缀
//   `INSERT OR IGNORE|ABORT|FAIL|ROLLBACK INTO`（`OR REPLACE` 只是靠内部的 `REPLACE INTO` 碰巧被抓到）——
//   它们的 `format!` 站点**整类隐形**，并且 `VALUES ({x})` 的 `VALUES\s*\(` 后面跟 `{` 没有 `\b`，没有第二道网兜底。
//   实测踩到的是 db_merge.rs 的 `format!("INSERT OR IGNORE INTO {table} ({col_list}) VALUES ({placeholders})")`（表名来自模块常量、
//   列名只取目标库里真有的列并加引号，不是注入面，但**没有账目就不算证据**）。
// ↑ PRAGMA 必须后接词：否则 `format!("pragma: {e}")` 这类**错误文案**会被当成 SQL 站点
//   （实测 todo.rs:135、chat_index.rs:364 两处误报就是这么来的）。
const FRAGMENT_KW = /\b(AND|OR)\s+[\w.]+\s*(=|<|>|!=|<>|\bLIKE\b|\bIN\b|\bIS\b)/i
const VALUE_POS = /(>=|<=|!=|<>|[=<>]|\bIN\s*\(|\bLIKE\b|\bVALUES\s*\(|\bLIMIT\b|\bOFFSET\b|\bIS\b|\bBETWEEN\b|SET\s+[\w.]+\s*=)\s*['"]?$/i
// ↑ `\bIS\b|\bBETWEEN\b` 是评审批次 84 的 B4 补的：FRAGMENT_KW 一直把 `IS`/`IN`/`<`/`>` 认成
//   谓词算符，值档名单却不认 ⇒ 两条规则自相矛盾，`kind IS {k}` / `BETWEEN {lo} AND {hi}` 零信号。
//   本批只补这两个（`ORDER BY {col}` 属于标识符位、参数化救不了，仍走 G3 棘轮 + 人审）。
// ↑ `[=<>]` 这一支是评审批次 84 的 N1 补的：`WHERE strength > ${min}` 这类**数值比较**没有引号
//   可挡（`> 1 OR 1=1` 是标准注入面），旧名单只有 `=` ⇒ 它被归进"已审的标识符位"，人从计数
//   漂移里看不出它是值。而 FRAGMENT_KW 早就认 `>`/`<` 为谓词算符 —— 两条规则原先互相矛盾。
const IDENT_POS = /\b(FROM|INTO|UPDATE|TABLE|INDEX|COLUMN|JOIN|SELECT|PRAGMA\s+\w+)\s+['"`]?$/i
// 第一百一十二批 G5 第二问：IDENT_POS / VALUE_POS 都不认、但**插的确实不是值**的那些槽。
// 七个分支是照着实测 15 处逐条归纳的（不是"看起来该有"的清单）：PRAGMA 参数、DDL 的
// IF [NOT] EXISTS 目标、裸布尔词后面的整段谓词、已命名表之后的尾随文本、写完的数值谓词之后、
// `?NNN` 的序号后缀、`;` 后续接的语句文本。
// ⚠️ 这一档**不判危险**（它把 `WHERE {scope}` 和 `DROP TABLE {t}` 放一起），它只保证一件事：
//    新长出来的结构插值必须进账、由人判一次。把用户输入插到 `WHERE ` 后面会落进这一档而不是
//    值档 ⇒ 登记项带上**被插表达式的名字**（head），读者看到的是 `scope` / `where_clause`，
//    不是一个笼统的"structural"。名字来自文本，不是来自白名单，所以它不能自我声明。
const STRUCT_POS = /(?:\bPRAGMA\s+\w+\(|\b(?:CREATE|DROP|ALTER)\s+(?:TABLE|INDEX)\s+(?:IF\s+(?:NOT\s+)?EXISTS\s+)?|\b(?:WHERE|AND|OR|ON|USING)\s+|\b(?:FROM|INTO|UPDATE|JOIN)\s+[\w.]+\s+|\bINTO\s+(?:[\w.]+|\{[^{}]*\}|\$\{[^{}]*\})\s*\(|\b\d+\s|\?|;)\s*['"`]?$/i
// ↑ 第四支 `INTO <表名或表名槽> (` 是阶段三收尾新增的「INSERT 列清单」位：紧跑在 `INTO t (` 之后的整段列名。
//   只在槽**紧贴**那个 `(` 之后才成立（`INTO t (a) VALUES (` 的 `VALUES (` 不落在这支上，仍走值位），
//   且非值档只认裸标识符（classifyHole）——所以它只是「这一形不再落进未归类」，不放行任何表达式，也不免登记。
const STRUCTURAL_EXPR = /(placeholder|in_place|paramlist|phlist|in_clause|_SQL_LIST\b|\.join\()/i
// 名单抑制位的**形状闸**：整个表达式必须就是"一个引用"或"一层调用（可嵌套括号）"。
// 评审批次 115 的 m-115-5：STRUCTURAL_EXPR 是**子串**测试且先于位置判断，于是
// `{in_place ? req.user_pred : in_place}` 与 `{placeholders(n) || req.evil}` 都被整段吞成抑制位，
// 身份还取首 token ⇒ 用户可控分支从这条缝里过。⚠️ 它只管**顶层**运算符：`placeholders(req.evil)`
// 仍是抑制位（名单白名单的固有 fail-open，见锚 G4 头注 —— 缓解是每次抑制都进账，不是这里）。
const NAME_OR_CALL = /^[A-Za-z_][\w.]*(\((?:[^()]|\([^()]*\))*\))?$/
// 保守的"结构"名单：不在名单上就按值处理（fail-closed）⇒ 新形状一律先变红、由人判定，
// 而不是让采集器靠猜把真值放过去。
const RUST_FMM = /(format!|write!|writeln!|push_str\(\s*&?)\s*\(\s*$/
// 日志上下文：紧跟在字面量之前的"这是一个 log 调用"的证据。日志里的 SQL 字样**不会执行**，
// 不是注入面（实测 Database.ts:356/379 两条 console.error 文案被误采成站点）。
const LOG_CTX = /(console\.(?:log|info|warn|error)|addLog|emit_log|log(?:ger)?::\w+|tracing::\w+|debug!|info!|warn!|error!|eprintln!|println!)[!?( ]*(?:format!|write!)?[!?( ]*$/

/** 状态机抹注释：字符串里的 // 不算注释；行号偏移保持不动（换成空格）。
 *  ⚠️ 评审批次 88 的 B-2 之后，这里必须先处理两件事，否则**整个文件后半段会被无声抹掉**：
 *  ① **Rust 原始字符串 `r#"…"#`**：内容里出现 `/*`（实测是一条 glob，两个星号加斜杠）就会开进块注释态、
 *     一路抹到文件尾 —— 本仓真实命中两处（ai_chat/tools/path_gate.rs:161、
 *     `runtime/agent_loop.rs:6132`），合计 **1279 行**生产代码对 G1–G4 隐形，在那里新加
 *     `format!("… LIKE '%{}%'", q)` 门禁一声不响（评审实测 4/4 绿）。
 *  ② **生命周期撇号 `&'static str`**：把 `'` 一律当字符串开头，会去找下一个 `'`（可能在一百公里外），
 *     中间的真实代码全被当成"串内"。Rust 侧因此只在 6 个字符内能配对时才认字符字面量；
 *     TS 侧（`rust=false`）保持原样 —— 那边的 `'…'` 真是字符串。 */
export function stripComments(src, rust = true, raws = null) {
  const out = src.split('')
  let i = 0, n = src.length
  while (i < n) {
    const c = src[i], d = src[i + 1]
    if (c === '/' && d === '/') { while (i < n && src[i] !== '\n') { out[i] = ' '; i++ } continue }
    if (c === '/' && d === '*') {
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) { if (src[i] !== '\n') out[i] = ' '; i++ }
      out[i] = ' '; out[i + 1] = ' '; i += 2; continue
    }
    if (rust && c === 'r' && (d === '"' || (d === '#' && /^#+"/.test(src.slice(i + 1, i + 9))))) {
      const hashes = (/^#+/.exec(src.slice(i + 1)) || [''])[0].length
      const open = i + 1 + hashes
      if (src[open] === '"') {
        const close = '"' + '#'.repeat(hashes)
        let j = open + 1
        while (j < n && !src.startsWith(close, j)) j++
        const end = Math.min(j + close.length, n)
        // 抹白是必要的（正文里可能就有 `/*`，评审批次 88 的 B-2 那样能把整个文件后半段吃掉），
        // 但"抹白"顺手把具名槽的 SQL 也从这扇门上抹掉了（评审批次 92 的 B1：旧版能报两条判据，
        // 改完一声不响）。所以把**精确跨度**交回给 analyze，由它按同一套门槛补采成字面量 ——
        // 状态机这边一律不放开。未闭合的原始串不交（宁可少采也不猜跨度）。
        if (raws && src.startsWith(close, j)) raws.push({ start: i, end, text: src.slice(open + 1, j) })
        for (let k = i; k < end; k++) if (out[k] !== '\n') out[k] = ' '
        i = end
        continue
      }
      i++; continue
    }
    if (c === `'` && rust && !/[A-Za-z0-9_]/.test(src[i - 1] || '')) {
      // 字符字面量：`'a'` / `'\n'` / `''`；配不上就当生命周期撇号，不改变状态
      const closeAt = src.slice(i + 1, i + 6).indexOf("'")
      if (closeAt >= 0 && src[i + 1 + closeAt] === "'") { i += closeAt + 2; continue }
      i++; continue
    }
    if (c === '"' || c === "'" || c === '`') {
      const q = c; i++
      while (i < n) { if (src[i] === '\\') { i += 2; continue } if (src[i] === q) { i++; break } i++ }
      continue
    }
    i++
  }
  return out.join('')
}

/** 从 `format!("…", a, b)` 的字面量之后切出实参表。
 *  ⚠️ 不能拿"第一个 `)`"当结束（评审批次 84 的 N2）：实参里带嵌套调用时（
 *  `placeholders(page_ids.len())`）第一个 `)` 是**内层**的 ⇒ 实参表被截断 ⇒ 后面的位置槽取不到
 *  实参 ⇒ 占位符表被误判成值档（实测 graph.rs:376/435 两处假阳）。这里按括号深度走到宏的
 *  收尾 `)` 才停，顶层逗号才切。 */
function argsAfter(src, fromIdx) {
  const out = []
  let depth = 0, q = null, cur = ''
  const end = Math.min(src.length, fromIdx + 4000)
  for (let i = fromIdx; i < end; i++) {
    const ch = src[i]
    if (q) {
      cur += ch
      if (ch === '\\') { cur += src[i + 1] ?? ''; i++; continue }
      if (ch === q) q = null
      continue
    }
    if (ch === '"' || ch === '\'' || ch === '`') { q = ch; cur += ch; continue }
    if (ch === '(' || ch === '[' || ch === '{') { depth++; cur += ch; continue }
    if (ch === ')' || ch === ']' || ch === '}') {
      // 深度回到 0 时遇到的这个闭括号**属于宏自己** ⇒ 先收尾再退出。
      // 旧写法是"先 append 再判断"，于是宏的收尾 `)` 与后面的 `;` 被吃进最后一个实参 ⇒
      // 槽的身份文本变成 `user_id)`（评审批次 88 的 m-5）；豁免表按 `slot` 逐字相等匹配，
      // 这截垃圾会让人要么把垃圾抄进表里、要么豁免永不命中 —— 判据的键不该依赖解析运气。
      if (depth === 0) { if (cur.trim()) out.push(cur.trim()); cur = ''; break }
      depth--; cur += ch; continue
    }
    // 注意 `fromIdx` 指向闭引号之后，那里**必定是一个逗号**（宏的参数分隔符）⇒ 空段不推进实参表，
    // 否则 args[0] 是空串、位置槽取不到实参 ⇒ 占位符表又被判回值档（本批实测踩过一次）。
    if (ch === ',' && depth === 0) { if (cur.trim()) out.push(cur.trim()); cur = ''; continue }
    cur += ch
  }
  if (cur.trim()) out.push(cur.trim())
  return out
}

/** 开引号（或原始串的 `r`）上方是不是格式宏的参数位。`{}` 只有在 format! 家族里才会插值，
 *  所以这条是语义而非妥协。模块级是因为 `analyze` 补采原始串正文时要按**同一套**门槛走
 *  （评审批次 92 的 B1）—— 两处各写一份迟早会漂移。 */
const MACRO_ARG = /(?:format!|write!|writeln!)\s*\(\s*(?:[\w.&' ]+\s*,\s*)?$/

/** 找出所有"像 SQL 且含插值"的字符串字面量。返回 {start, text, rustFmt, cat, args} */
export function sqlLiterals(src) {
  const out = []
  // ── 多行 Rust 字面量专项（评审批次 84 的 B1）────────────────────────────────
  // Rust 的 `"…"` **可以**跨行书写（长 SQL 的常见排版），而通用那条 `"` 正则不许换行 ⇒ 整类
  // 对 G2/G3 隐形（实测 11 处看不见、生产代码 10 处）。
  // 不敢直接把 `\n` 放进通用正则的字符类：文件里只要出现一个游离的 `"`（char 字面量 `'"'`、
  // TS 里的引号混用），左起右配的配对就会从那里整体漂移 —— 实测那样会把 graph.rs:375/435 的
  // 字面量并入前一处，`argsAfter` 从错误的闭引号出发 ⇒ 占位符表被判成值档（假阳）。
  // 所以这里只在**开引号**处进入：要求那个引号紧跟在格式宏的参数位上（`{}` 只有在 format!
  // 家族里才会插值，这是语义而非妥协），再逐字符找未转义的闭引号。跨行就跨行。
  const starts = new Set()
  for (let i = src.indexOf('"'); i >= 0; i = src.indexOf('"', i + 1)) {
    if (!MACRO_ARG.test(src.slice(Math.max(0, i - 40), i))) continue
    let j = i + 1, text = ''
    while (j < src.length) {
      const ch = src[j]
      if (ch === '\\') { text += src.slice(j, j + 2); j += 2; continue }
      if (ch === '"') break
      text += ch
      j++
    }
    if (j >= src.length) continue // 没找到闭引号 ⇒ 不猜
    starts.add(i)
    if (!(STMT_KW.test(text) || FRAGMENT_KW.test(text))) continue
    if (!/\{\s*[^{}]*\s*\}/.test(text)) continue // 没有任何槽 ⇒ format! 里没插东西 ⇒ 不是站点
    //   （实测 `format!("SAVEPOINT …; INSERT …")` 这种纯静态多行 SQL 会被本趟误采：chat_index.rs:204）
    if (LOG_CTX.test(src.slice(Math.max(0, i - 40), i))) continue
    out.push({ start: i, text, rustFmt: true, args: argsAfter(src, j + 1) })
  }
  // ── 通用两趟（单行；TS 模板允许跨行，一直如此）──────────────────────────────
  const LITS = [
    { q: '"', re: /"((?:[^"\\\n]|\\.)*)"/g },
    { q: '`', re: /`([^`]*)`/g },
  ]
  for (const L of LITS) {
    L.re.lastIndex = 0
    let m
    while ((m = L.re.exec(src)) !== null) {
      const text = m[1]
      if (!text) continue
      if (L.q === '"' && starts.has(m.index)) continue // 同一开引号已由多行专项采走 ⇒ 不重复计站点
      const lookStart = Math.max(0, m.index - 40)
      const before = src.slice(lookStart, m.index)
      if (LOG_CTX.test(before)) continue
      const rustFmt = L.q === '"' && RUST_FMM.test(before)
      const named = /\{\s*[^{}]+\s*\}|\$\{\s*[^{}]*\s*\}/.test(text)
      const any = /\{\s*[^{}]*\s*\}|\$\{\s*[^{}]*\s*\}/.test(text)
      if (!(rustFmt ? any : named)) continue
      if (!STMT_KW.test(text) && !FRAGMENT_KW.test(text)) continue
      out.push({
        start: m.index, text, rustFmt,
        args: rustFmt ? argsAfter(src, m.index + m[0].length) : [],
      })
    }
  }
  // "…SQL… " + expr 形：加号左侧文本决定值位置。
  // ⚠️ **操作数的文本必须采出来**（评审批次 115 的 B-115-1，blocking）：原先这里只匹配"有没有加号"
  // （操作数写成 `[\w.$[\]]+` 且不捕获），登记身份于是在 evalLiteral 里被写死成常量 `(拼接操作数)`
  // ⇒ 把已审的 `+ scope` 原地换成 `+ req.raw_sql` 账上一字不动；而 `+ (a ? b : req.evil)`、`+ !flag`
  // 这类开头不是 `\w` 的操作数**连站点都不产出**（实测 sites=0，四桶全空）。
  // 口径：操作数读到语句边界（`;` / 换行）或 `,` `)` 为止 ⇒ 一条拼接链算**一个**洞位，文本是整条链
  // （`a + " = " + b` 会整段进账）；带括号的操作数会被截在第一个 `)` / `,` 之前，那不影响判定方向
  // （不是裸标识符 ⇒ 必须有人读一次），只影响红因里那段文本有多长。不做逐操作数拆分：那要写一个
  // 表达式解析器，而这条尺子需要的只是"换任何操作数都会改登记 key"。
  // 操作数首字符**可以**是引号，但"整条链只拼常量文本"不算洞：把字符串字面量剔掉后什么都不剩 ⇒ 跳过
  // （批 115 的牙 CAT_CONST 钉住 `"… SQL … " + " AND x=1"` 不许产出站点，那是假红）。
  // 反过来 `"… SQL … " + "常量" + req.evil` 必须**整段**进账：如果只在字面量后面取一段非引号文本，
  // 那个真操作数会因为常量段过不了 SQL 门槛而整个丢掉（评审批次 115 的 B-115-1 的附带形状）。
  const cat = /(["'])((?:(?!\1)[^\n])*?)\1\s*\+\s*([^\n;]+?)(?=\s*(?:[;\n)]|,|$))/g
  let c
  while ((c = cat.exec(src)) !== null) {
    if (!STMT_KW.test(c[2]) && !FRAGMENT_KW.test(c[2])) continue
    if (!/[^\s+]/.test(c[3].replace(/(["'])(?:(?!\1)[^\n])*?\1/g, ''))) continue
    out.push({ start: c.index, text: c[2], cat: true, catOperands: [c[3].trim()], args: [] })
  }
  return out
}

const SLOT = /\{\s*([^{}]*)\s*\}|\$\{\s*([^{}]*)\s*\}/g
// G5 的"另一把尺子"：同一个字面量里到底有几个槽，用一条**只看形状、不看内容**的正则单独数一遍。
// 它和 SLOT 不是同一条代码路径（SLOT 要取捕获组、要按位置推进 posIdx），所以"某个分支忘了归类"
// 会让两者对不上。⚠️ 别把这句话读成"完全独立测量"：两条正则都住在这个文件里，真正独立的是
// **计数口径**（一个数槽的个数、一个数分类的结果），能抓的是"漏归类"，不是"整条 SLOT 写坏"。
const SLOT_COUNT = /(\{\s*[^{}]*\s*\}|\$\{\s*[^{}]*\s*\})/g
/** 一个洞归档到四桶之一。`e` = 被插的表达式文本（插槽取实参/具名，拼接取 `+` 右边的操作数），
 *  `before`/`after` = 该洞在 SQL 文本里左右两侧的文本（拼接操作数没有右侧 ⇒ `''`）。
 *  ⚠️ **插槽臂与拼接臂必须共用这一条**（评审批次 115 的 B-115-1，blocking）：批 112 把"非值档只认
 *  裸标识符"的闸只装在插槽臂，拼接臂却把**任意**操作数登记成同一个常量身份 `(拼接操作数)` ⇒
 *  原地把已审的 `+ scope` 换成 `+ req.raw_sql` 账上一字不动。同一条尺子住两处，迟早又一处先烂。 */
function classifyHole(e, before, after) {
  const bare = /^[A-Za-z_][A-Za-z0-9_]*$/.test(e)
  // 名单抑制要**先过形状闸**（批 115 的 m-115-5）：STRUCTURAL_EXPR 是子串测试且原先排在这里，
  // 于是 `in_place ? req.user_pred : in_place`、`placeholders(n) || req.evil` 整段被吞成抑制位。
  // 身份只取首 token 是排版考虑（实测同一处占位符表会切出 `placeholders(page_ids.len())` 与带
  // `\r\n        )` 的两种尾巴），有了形状闸它才不再是"借名过账"的通道。
  if (NAME_OR_CALL.test(e) && STRUCTURAL_EXPR.test(e)) {
    return { b: 'structural', head: e.split(/[^A-Za-z0-9_]/)[0] || '?', why: '名字落在结构名单上' }
  }
  // 引号包住：允许引号与槽之间是 LIKE 通配符 `%`/`_`（评审批次 84 的 B2 —— 旧规则要求槽紧邻
  // 引号 ⇒ 最主流的模糊查询 `LIKE '%${q}%'` 被判成"非值位"，零信号）。
  // 参数化写法 `'%' || ?N || '%'` 不受影响：槽（序号）前面是 `?`，不落在 `/'[%_]*\s*$/` 上。
  if (/'[%_]*\s*$/.test(before) && /^\s*[%_]*'/.test(after)) return { b: 'value', expr: e.slice(0, 24), why: '值被引号包住拼进 SQL 文本' }
  if (VALUE_POS.test(before) && !IDENT_POS.test(before)) return { b: 'value', expr: e.slice(0, 24), why: '插值落在值位置' }
  // 值位不认、名单不认 ⇒ 只剩两种可能：非值位（可登记），或谁也不认识（必须为 0）。
  // ⚠️ 非值档**只认裸标识符**（评审批次 112 的 B1，blocking）：登记身份原先取"表达式的第一个
  // token"，于是 `{scope ? scope : req.user_predicate}` 的首 token 仍是已在册的 `scope` ⇒ 账上一片绿，
  // 而用户可控的分支已经进了 SQL 文本。插的是表达式就不是"某个 schema 名"，这条尺子判不了 ⇒
  // 落进"未归类"逼人判一次。（名字白名单的固有 fail-open 见 G4 头注；这里能守的是**形状**。）
  const kind = IDENT_POS.test(before) ? 'ident' : STRUCT_POS.test(before) ? 'clause' : ''
  if (bare && kind) return {
    b: 'nonvalue', head: e, kind,
    why: kind === 'ident' ? '标识符位（表名/列名/索引名）' : '非值位（谓词/序号/语句尾）',
  }
  return {
    b: 'unclassified', expr: e.slice(0, 24), why: bare
      ? `槽前文本落在 ${JSON.stringify(before.slice(-24))} ⇒ 采集器不认识这一形`
      : `插的是表达式 ${JSON.stringify(e.slice(0, 24))} 而不是裸标识符 ⇒ 名字在册也证明不了它不含用户数据`,
  }
}
export function evalLiteral(lit) {
  const value = []
  // 抑制位**不算值档**（否则今天的 7 处合法占位符表全变红），但也不许静默消失 ⇒ 进 G4 的账
  // 被"结构名单"放过去的槽要**留痕**，不能静默消失（评审批次 84 的 N2）：名单是按实参**文本**
  // 子串匹配的 ⇒ 一个叫 `placeholders` 的变量装着用户输入也能自我声明成"占位符表"。
  // 修不了名字白名单的固有 fail-open，但可以让每一次抑制都进账（G4 按文件棘轮）。
  const structural = []
  // 第一百一十二批（G5）：原先"既不是值位也不在结构名单上"的槽走的是**裸 continue**，
  // 于是标识符位插值（表名/列名/索引名，SQLite 救不了、只能人审）与分类器根本不认识的槽
  // 一起掉进同一个黑洞 —— G3 只数"站点数"，看不出某一形没归类。这两桶就是把那个黑洞拆开：
  //   nonvalue     非值位（标识符 / 谓词 / 序号 / 语句尾）：登记进 NONVALUE_LEDGER 逐文件对账（只能缩短）
  //   unclassified 谁也不认识：必须为 0，出现即红（它意味着采集器被新写法绕过了）
  const nonvalue = []
  const unclassified = []
  // Rust 的 `{{` / `}}` 是**转义的花括号**（渲染出一个字面 `{`），不是洞：评审批次 112 的 m2 实测
  // `VALUES ('{{optimize}}')` 会凭空多出一个"未归类的槽"。等长替换成两个空格 ⇒ 所有偏移一位不动，
  // 且只抹 `format!` 口径（JS 模板没有这层转义，`{{` 在那边是真的嵌套）。
  const text = lit.rustFmt ? lit.text.replace(/\{\{/g, '  ').replace(/\}\}/g, '  ') : lit.text
  const braces = (text.match(SLOT_COUNT) || []).length
  // cat 的"洞"是字面量**外面**的操作数，文本里数不出来 ⇒ 条数来自采集器实采的 `catOperands`
  // （批 115 的 B-115-1 之前这里写死 `+1` 且身份是常量）。⚠️ 一条拼接链算**一个**洞位（口径见
  // sqlLiterals 里那条 cat 正则的注释）⇒ 这是定义，不是独立计数，别和上面那条 braces 混为一谈。
  // 但 cat 的文本里**也可以**有 `${}` 洞 —— 评审 112 的 m3：原先这里早退，那些洞没人归档
  // ⇒ 普通新代码就会撞出"恒等式破了"的假红。所以操作数与下面的插槽循环各记各的。
  const catHoles = lit.cat ? (lit.catOperands || []) : []
  const slotTotal = braces + catHoles.length
  for (const op of catHoles) {
    // ⚠️ 真实语料里 cat 字面量实测 **0 处** ⇒ 这一档只有合成夹具能判（评审 112 的 m3）。
    // 归档走**和插槽臂同一条** classifyHole：拼接操作数拼在文本末尾 ⇒ before 就是整段文本、after 为空。
    const r = classifyHole(op, text, '')
    if (r.b === 'value') value.push({ expr: r.expr, why: r.why })
    else if (r.b === 'structural') structural.push({ head: r.head, why: r.why })
    else if (r.b === 'nonvalue') nonvalue.push({ expr: op, head: r.head, kind: r.kind, why: r.why })
    else unclassified.push({ expr: r.expr, why: r.why })
  }
  let m, posIdx = 0
  SLOT.lastIndex = 0
  while ((m = SLOT.exec(text)) !== null) {
    const named = (m[1] ?? m[2] ?? '').trim()
    // 位置槽：拿 format! 的第 N 个实参当"被插值的表达式"。采集器四处产出的字面量**都**带 args 数组
    // ⇒ 评审批次 112 的 m5：原先那条 `!lit.args`（"实参未知，保守按值算"）是死臂，已删。
    const e = (named || lit.args[posIdx] || '').trim()
    if (!named) posIdx++
    const r = classifyHole(e, text.slice(0, m.index), text.slice(m.index + m[0].length))
    if (r.b === 'value') value.push({ expr: r.expr, why: r.why })
    else if (r.b === 'structural') structural.push({ head: r.head, why: r.why })
    else if (r.b === 'nonvalue') nonvalue.push({ expr: e, head: r.head, kind: r.kind, why: r.why })
    else unclassified.push({ expr: r.expr, why: r.why })
  }
  return { site: true, value, structural, nonvalue, unclassified, slotTotal }
}

function walk(dir, out = []) {
  if (!existsSync(dir)) return out
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name)
    if (e.isDirectory()) { if (!SKIP_DIRS.has(e.name)) walk(p, out) }
    else if (EXT_OK.has(extname(e.name))) out.push(p)
  }
  return out
}
const rel = f => relative(ROOT, f).split(sep).join('/')
const lineOf = (src, pos) => src.slice(0, pos).split('\n').length

export function analyze(raw, rust = true) {
  const raws = []
  const src = stripComments(raw, rust, raws)
  const lits = sqlLiterals(src)
  // 原始串正文被 stripComments 整体抹白（状态机必须这么做），所以这里按**同一套门槛**把它补采
  // 回来。少了这一步，具名槽写在 `r#"…"#` 里的 SQL 就从这扇门上消失了（评审批次 92 的 B1：
  // 同一形在批 88 的门禁下红两条判据，改完一声不响）。门槛抄 sqlLiterals 那三关，不另发明。
  for (const r of raws) {
    const before = src.slice(Math.max(0, r.start - 40), r.start)
    if (!(MACRO_ARG.test(before) || RUST_FMM.test(before))) continue
    if (LOG_CTX.test(before)) continue
    if (!(STMT_KW.test(r.text) || FRAGMENT_KW.test(r.text))) continue
    if (!/\{\s*[^{}]*\s*\}/.test(r.text)) continue
    lits.push({ start: r.start, text: r.text, rustFmt: true, args: argsAfter(src, r.end) })
  }
  const sites = []
  for (const lit of lits) {
    const r = evalLiteral(lit)
    // `pos` 是字面量起始偏移：豁免的"证据之后不许重绑"要按**偏移**开闭区间，只给行号会漏掉
    // 同一行里的重绑（评审批次 92 的 m2）。
    for (const v of r.value) sites.push({ line: lineOf(src, lit.start), pos: lit.start, expr: v.expr, why: v.why, sql: lit.text.slice(0, 200) })
    for (const t of r.structural) sites.push({ line: lineOf(src, lit.start), pos: lit.start, structural: true, head: t.head })
    for (const t of r.nonvalue) sites.push({ line: lineOf(src, lit.start), pos: lit.start, nonvalue: true, head: t.head, kind: t.kind, why: t.why, expr: t.expr })
    for (const t of r.unclassified) sites.push({ line: lineOf(src, lit.start), pos: lit.start, unclassified: true, expr: t.expr, why: t.why })
    // 站点条目顺带把**这一条字面量**的账带出去：G5 要按"每个洞都归了档"来断，光有按文件的
    // 汇总数看不出一条字面量里少归了一个（同一条 SQL 两处槽、一处归类一处掉缝，总数照样对得上）。
    sites.push({ line: lineOf(src, lit.start), pos: lit.start, siteOnly: true,
      slots: r.slotTotal, n: { value: r.value.length, structural: r.structural.length, nonvalue: r.nonvalue.length, unclassified: r.unclassified.length } })
  }
  return sites
}

/** 采集器按文件分派的**唯一**入口（扩展名 ⇒ 用不用 Rust 口径）。G1 给它两条对照用例：
 *  「整类文件被用错的尺子量」不像「整类文件消失」那样会被 byExt 下限抓到（评审批次 92 的 m3）。 */
export function analyzeFile(f, src) { return analyze(src, extname(f).toLowerCase() === '.rs') }

function scan() {
  const perFile = {}, valueSites = [], suppressed = [], nonvalue = [], mismatch = [], unclassified = []
  const files = SCAN_PREFIXES.flatMap(p => walk(join(ROOT, p)))
  const byExt = {}
  for (const f of files) byExt[extname(f).toLowerCase()] = (byExt[extname(f).toLowerCase()] || 0) + 1
  for (const f of files) {
    const src = readFileSync(f, 'utf8')
    const r = rel(f)
    let count = 0
    for (const s of analyzeFile(f, src)) {
      if (s.siteOnly) {
        count++
        // 逐**字面量**留账：G5 断 `slots === 四桶之和`。这里只做加法，不做任何"看起来合理"的
        // 修正 —— 在这一层补平一次，恒等式就退化成"用第二次分类去掩盖第一次分类的漏"。
        const sum = s.n.value + s.n.structural + s.n.nonvalue + s.n.unclassified
        if (sum !== s.slots) mismatch.push({ file: r, line: s.line, slots: s.slots, ...s.n })
      }
      // 抑制位**不算值档**（否则今天的 7 处合法占位符表全变红），但也不许静默消失 ⇒ 进 G4 的账
      else if (s.structural) suppressed.push({ file: r, line: s.line, head: s.head })
      else if (s.nonvalue) nonvalue.push({ file: r, line: s.line, head: s.head, kind: s.kind, why: s.why })
      else if (s.unclassified) unclassified.push({ file: r, line: s.line, expr: s.expr, why: s.why })
      else valueSites.push({ file: r, ...s })
    }
    if (count) perFile[r] = count
  }
  return { perFile, valueSites, suppressed, nonvalue, mismatch, unclassified, scanned: files.length, byExt }
}
export { ROOT, lineOf, scan }
