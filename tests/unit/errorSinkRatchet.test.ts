// 「错误值被当文案发出去」的只减不增账 —— 第一百二十五批装，第一百二十八批改口径。
//
// 为什么现在装它：第一百一十八批到一百二十四批，同一个缺陷我修了五批、每一次的**普查都数错**：
// 批 118 按关键词 `String(e)` 数 ⇒ 看不见具名副本；批 119 按具名数 ⇒ 看不见内联抄写（评审在 RelationsCard 上抓回来）；
// 批 122 写"同类剩余 6 处 / 4 文件" ⇒ 评审复算实为 13 处 / 5 文件；而我为了装这道账先跑的粗 grep 又混进
// `finish_reason=${reason}` 这种**根本不是错误**的假阳性 ⇒ 靠人按形状 grep 数这件事已被证伪五次，判据必须自己拿口径去数。
//
// 第一百二十八批按评审批 125 的 B-125-1 把口径**收紧了一格**，因为上一版的口径犯了我自己列过的那条错：
// 它把"整文件里该名字的每次出现"当成"这个 catch 的值流进了文案"——绑定名只在**文件级**生效，没有作用域。
// 实测五处假阳性（评审点名、我逐条复现）：`drift.ts` 与 `expression.ts` 的命中挂在**函数形参** `e`/`err` 上，
// `Live2DManager.ts:700` 是唯一正确的兜底写法（`… ? error.message : '未知渲染错误'`），
// `ilinkClient.ts:272` 拿 `instanceof Error` 做**比较**，`briefing.ts:185` 的 `String(e).includes('ENOENT')` 是**分类判定**不是文案。
// ⇒ 三处改动：① 只在 **catch 作用域内**数（按括号配平切块）；② **摘掉 `instanceof` 这一形**
//   —— 它单独出现时既可能是比较也可能是正确兜底，而真正的内联副本一定同时带 `String(n)` 那一形（实测两条都这样），
//   所以摘掉它不丢任何真站点，只去掉假阳性；③ `String(n)` 若处在**谓词位置**（后面接 `.includes(` 之类、
//   或前面是 `/.test(`）⇒ 那是分类不是文案，跳过并配夹具。
// 顺带 B-125-2：表与现状对账只证明"表抄对了"，挡不住"代码加绕行 + 同一批把表一起抬上去"⇒
// 新加判据④：本文件里的表必须**逐档 ≤ `git show HEAD:` 那份表**（键不许新增），"只减不增"从此才是门禁而不是文档约定。
//
// 第一百三十二批按评审批 127/128 的三条 blocking 改了三处，其中前两处都是**我自己那道判据的空转**：
// **B-1278-1**：判据④的对照取 HEAD，而"检出某个 rev 再跑"（CI 的 `actions/checkout` 默认 fetch-depth=1 就是这种）
//   里 HEAD **就是被测那一版** ⇒ 断言退化成"表 ≤ 自己"、恒真。实测（`$TEMP/b132/vitrep.mjs` v1/v2）：同一处
//   "加绕行 + 抬表"，**不提交时④红**，**提交之后 4/4 绿** ⇒ 一笔污染能永久洗白。
//   补判据⑤：同一份 baseline 再对 **`HEAD~1`** 比一次 ⇒ 提交之后仍然响。表那一半的对照取的是
//   "**父版 `src/` 代码 + 现在这把尺子**"，不是"父版那张表"—— 后者会误伤**正当**上涨（采集器变强 ⇒ 判据③逼我抬表、
//   ④ 又不许抬 ⇒ 那一笔没有任何绿色出路；这条是动手前发现的自己设计里的缺陷）。
//   `HEAD~1` 读不到 ⇒
//   **显式 skip**（`it.skipIf`，汇总里看得见），不算通过 —— 深历史里有牙，浅克隆里是"没跑"而不是"绿"。
// **B-1278-2**：② 的语料下限原来钉的是"**有 catch 绑定名**的文件数 = 80"，零余量 —— 而还债最常见的写法之一
//   就是让 binder 消失（`catch (e) {` → `catch {`），实测 v3 那一格：**一笔正确方向的还债被②判红**。
//   改法：下限换成**与 binder 无关**的"文本里出现 `catch` 的文件数"（实测 **95**，binder 数 80 只是它的一个子集），
//   并把 binder 数降级成 `SINK_DUMP` 打印。同时 (b) 那两个下限常数**当时没有任何判据钉**（v4：改成 1/0 全绿）
//   ⇒ ④⑤现在比的是"表 + 两个下限"整份 baseline，把下限**调低**当场红（要合理下调就得让那一笔红一次、并在账本写明为什么面变小了）。
// **B-1278-3**：`mask()` 不认正则字面量 ⇒ `src/core/SkillManager.ts:215` 那个字符类 `/[<>:"/\\|?*]/g` 里未配对的 `"`
//   把**第 215 行到文件尾**（实测被抹掉 1593 个非空格字符）整体抹平 ⇒ 在那一段里新加一处真绕行，门禁 4/4 绿（实测 countIn=0，人判 1）。
//   补正则字面量分支（带"闭引号前遇到换行就判回除法"的止损），并给形状各留夹具；`.vue` **模板事件属性**里的
//   `.catch(e => …)`（`AgentSpaceView.vue:650`）仍在掩码后不可见 —— 那一格钉成**在册盲区**（见文件末尾清单），别当已覆盖。
import { readFileSync, readdirSync, mkdirSync, rmSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { tmpdir } from 'node:os'
import { createHash } from 'node:crypto'
import { join, extname } from 'node:path'
import { describe, it, expect } from 'vitest'

const ROOT = process.cwd()
const SELF = 'tests/unit/errorSinkRatchet.test.ts'
const SCAN = ['src']
// helper 本体当然允许出现这些形状；测试夹具/快照也不算产品码
const EXCLUDE = /[/\\]core[/\\]errors\.ts$|[/\\]__tests__[/\\]|\.test\.ts$/

// catch (e) { … }、.catch(e => …) / .catch((err) => …)、`.catch?.(e => …)`（真仓 useChatConfig.ts:160 那一形），
// 以及**错误回调的形参** `onWriteError: (e) => …`（真仓 useChatDB.ts:40 那一形）—— 按键名限定，不是按变量名，
// 所以挡得住 drift.ts 那种"普通形参恰好叫 e"。
const CATCH_RE = /catch\s*\(\s*([A-Za-z_$][\w$]*)\s*\)\s*\{/g
const THEN_CATCH_RE = /\.catch\s*(?:\?\.)?\(\s*(?:async\s+)?(?:\(\s*)?([A-Za-z_$][\w$]*)\s*(?::[^)=]*)?\)?\s*=>/g
const ERR_CALLBACK_RE = /(?:on[A-Za-z]*[Ee]rror|errorHandler|onFail\w*)\s*[:=]\s*(?:async\s+)?(?:\(\s*)?([A-Za-z_$][\w$]*)\s*(?::[^)=]*)?\)?\s*=>/g
// 谓词位置：String(n) 被拿来"判"而不是"说"。前看 = 它是某个判定调用的实参；后看 = 判定挂在它自己身上。
const PRED_BEFORE = /(?:\.test|\.includes|\.indexOf|\.search|\.match)\s*\(\s*$/
const PRED_AFTER = /^\s*\.\s*(?:includes|startsWith|endsWith|indexOf|lastIndexOf|match|search|test|localeCompare)\s*\(/

function skipWs(s: string, i: number): number {
  while (i < s.length && /\s/.test(s[i])) i++
  return i
}
/** 从 open 处的 `{` 起按括号配平找到块的收尾下标（字符串/模板里的括号由掩码先抹掉） */
function blockEnd(masked: string, open: number): number {
  let d = 0
  for (let i = open; i < masked.length; i++) {
    if (masked[i] === '{') d++
    else if (masked[i] === '}') { d--; if (d === 0) return i }
  }
  return -1
}
/** 注释与字符串抹成等长空格（偏移不漂 ⇒ 行号仍可报）。只处理 .ts/.vue 里够用的两形：`//`、`/* *​/`、引号三种。 */
/** 掩码前的原文里，从 i 往前第一个非空白字符（判"这个 `/` 是正则还是除号"用） */
function prevMeaningful(src: string, i: number): string | null {
  for (let k = i - 1; k >= 0; k--) if (!/\s/.test(src[k])) return src[k]
  return null
}
/** 从 i 往前取整个标识符：只看单个字符会把"关键字之后可以接正则"这一形判成除号（`return /re/.test(x)`）
 *  ⚠️ 要先跳过空白 —— `return /re/` 的 `/` 前面是空格，直接从 i-1 往回走会立刻停下、取到空串（第一次就栽在这儿） */
function wordBefore(src: string, i: number): string {
  let k = i - 1
  while (k >= 0 && /\s/.test(src[k])) k--
  const end = k + 1
  while (k >= 0 && /[\w$]/.test(src[k])) k--
  return src.slice(k + 1, end)
}
/** 值位上的关键字：这些词之后出现的 `/` 一定是正则起点，不可能是除法 */
const REGEX_AFTER_KEYWORDS = new Set(['return', 'typeof', 'instanceof', 'in', 'of', 'case', 'do', 'else', 'void', 'delete', 'yield', 'await'])
/** 从开引号扫到正则字面量的闭引号（含尾部 flags）；**同一行内**没有闭引号 ⇒ 返回 -1，判回除号。 */
function regexEnd(src: string, open: number): number {
  let inClass = false
  for (let k = open + 1; k < src.length; k++) {
    const c = src[k]
    if (c === '\n' || c === '\r') return -1     // 止损：正则字面量不跨行 ⇒ 误判最多影响本行，不会抹掉后半棵文件
    if (c === '\\') { k++; continue }
    if (inClass) { if (c === ']') inClass = false; continue }
    if (c === '[') { inClass = true; continue }
    if (c === '/') { while (k + 1 < src.length && /[gimsuyvd]/.test(src[k + 1])) k++; return k }
  }
  return -1
}
function mask(src: string): string {
  const o = src.split('')
  let i = 0
  while (i < o.length) {
    const c = o[i], n = o[i + 1]
    if (c === '/' && n === '/') { while (i < o.length && o[i] !== '\n') { o[i] = ' '; i++ }; continue }
    if (c === '/' && n === '*') {
      // ⚠️ 终止符必须**先看原文再抹**（上一版先抹再判 ⇒ 终止符永远读不到 ⇒ 整文件抹平）。
      // ⚠️ 第一百三十四批：**去掉"嵌套计数"**。JS/TS/Vue 的块注释根本不嵌套，而本采集器只扫 `.ts/.tsx/.vue`
      //   （见 walk 的扩展名筛）⇒ depth 计数只会造假阳性失明：真仓 `src/api/fs.ts:31` 的文档注释里写了
      //   glob `$APPDATA/**` ⇒ 那个 `/*` 把 depth 顶到 2、该注释自己的终止符（`:35` 的 `*/`）只带回 1
      //   ⇒ **从 `:29` 那条注释起一路抹到 EOF**（实测抹掉 **1327** 个非空格字符；在其后追加一处真站点，旧版
      //   `countIn` 增量 **0**、新版 **1**）。机制用两行合成复现，不必依赖整份真文件：
      //   `/** … $APPDATA/** … */` + 一处站点 ⇒ 旧版 0 / 新版 1，而普通 doc 注释、连条两条 doc 注释两版都正常。
      //   方向也要说清：真嵌套（Rust 风格）在这里会被**提前结束**注释 ⇒ 之后的代码留在文本里 ⇒ 只会多数不会放过。
      // ⚠️ 第一百三十七批（评审 m-134-1）：起点是 `i` 而不是 `i + 2` —— 上一批从 `i + 2` 起抹 ⇒ `/*` 这两个字符
      //   **留在掩码文本里**（343 文件口径下有 202 个文件的掩码文本仍含标记），而文件头那句"注释与字符串抹成等长空格"
      //   说的不是这个意思。由 ① 末尾那条"掩码文本里不许留着注释标记"的断言钉住。
      let j = i
      while (j < o.length && !(o[j] === '*' && o[j + 1] === '/')) { if (o[j] !== '\n') o[j] = ' '; j++ }
      if (j < o.length) { o[j] = ' '; o[j + 1] = ' '; j += 2 }
      i = j; continue
    }
    // 第一百三十二批（B-1278-3）：正则字面量里的 `"` 曾把后续整段代码抹平（`SkillManager.ts:215` 的字符类），
    // 因为掩码器把那个引号当字符串起点。⇒ 先判正则：只有"前一个非空白是运算符/开括号/文件起始"时 `/` 才当正则。
    if (c === '/' && n !== '/' && n !== '*') {
      const prev = prevMeaningful(src, i)
      // ⚠️ 第一百三十四批放回 `<`/`>`、第一百三十七批**只留 `>`**：上一批我以"`/>` 的前一个非空白是 `>`"为由剔掉两个字符，
      //    那个理由本身是错的（自闭合标签里那个 `/` 前面是 `"` 或 `)`）—— 但我只查了 `/>` 一形就下结论，**没查 `</x>`**：
      //    闭合标签 `</div>` 里的 `/` 前面正是 `<` ⇒ 放回 `<` 让它被判成正则起点，同一行第二个 `</` 提供"闭引号"
      //    ⇒ 两个闭合标签之间的模板码整段隐形（实测同一串：批 132 版 1 / 批 134 版 0 / 本批 1；评审 B-134-1）。
      //    `>` 一侧反过来成立：`(x) => /a"b/.test(x)` 旧版 0、有 `>` 才 1 ⇒ 两个字符各有一格夹具钉着，不许再一起处理。
      // ② 词字符之后还要看**整个词**：`return /re/.test(x)` 这类"关键字 + 空格 + 正则"的形状，只按单字符判会当成除号。
      //    ⚠️ 上一批我拿真仓 `SkillSettings.vue:155` 当"旧版全瞎"的证据，那是**过满**：旧版那一形也数得到
      //    （old=1/new=1，343 文件逐档读数两边零差异），真正有鉴别力的是"正则串里带引号"那一形（见 ① 的夹具表）。
      const word = prev !== null && /\w/.test(prev) ? wordBefore(src, i) : ''
      if (prev === null || '([{,=:!&|?;+-*%~^>'.includes(prev) || REGEX_AFTER_KEYWORDS.has(word)) {
        const end = regexEnd(src, i)
        if (end > i) {
          for (let k = i; k <= end; k++) if (o[k] !== '\n') o[k] = ' '
          i = end + 1; continue
        }
      }
    }
    if (c === '"' || c === "'" || c === '`') {
      let j = i + 1, closed = false
      while (j < o.length) { if (o[j] === '\\') { j += 2; continue }; if (c !== '`' && o[j] === '\n') break; if (o[j] === c) { closed = true; j++; break }; j++ }
      // 整段抹平，**`${…}` 插值段也一起抹**（上一版这行注释写的是"插值段恢复原文"，而代码从来没做过 ⇒ 注释与实现不一致）。
      // 真实后果（sinksIn 扫的是**原文**，所以数得到的仍然数得到）：字符串里的代码**永远不会成为一个 catch 作用域**
      // ⇒ `.vue` 模板事件属性里的 `.catch(e => …)` 对判据隐形（实测 `AgentSpaceView.vue:650`：原文 4 个 binder / 掩码后 3 个）。
      // 反过来"catch 块里的模板插值"仍然算得到 —— 那一形的正例在 ① 的 `${ e }` 夹具里，别把它当盲区。
      if (!closed && c !== '`') { i++; continue }   // 先判后抹：未闭合 ⇒ **整串一字不动**（连着本行尾巴一起留着）
      for (let k = i; k < Math.min(j, o.length); k++) if (o[k] !== '\n') o[k] = ' '
      i = j; continue // 第一百四十三批（评审 M-138-7）同行止损：闭合只在本行找，找不到的那对引号不当字符串（否则从它一路抹到下一个同种引号，中间整段代码隐形）
    }
    i++
  }
  return o.join('')
}

/** 该文件里每个 catch 绑定名各自覆盖的字符区间。区间之外不许算数。 */
function catchScopes(src: string): Array<{ name: string, from: number, to: number }> {
  const masked = mask(src)
  const out: Array<{ name: string, from: number, to: number }> = []
  for (const re of [CATCH_RE, THEN_CATCH_RE, ERR_CALLBACK_RE]) {
    re.lastIndex = 0
    let m
    while ((m = re.exec(masked))) {
      const i = skipWs(masked, m.index + m[0].length)
      if (re === CATCH_RE) {
        const end = blockEnd(masked, m.index + m[0].length - 1)
        if (end < 0) continue
        out.push({ name: m[1], from: i, to: end })
      } else if (masked[i] === '{') {
        // `.catch(e => { … })` / `onWriteError: (e) => { … }` 都取那个块
        const end = blockEnd(masked, i)
        if (end < 0) continue
        out.push({ name: m[1], from: i, to: end })
      } else if (re === THEN_CATCH_RE) {
        // `.catch(e => expr)`：取到**该调用的右括号**为止（`lastIndexOf('(')` 认的是 `.catch(` 或 `.catch?.(` 那个开括号）
        let d = 1, j = masked.lastIndexOf('(', m.index + m[0].length)
        for (; j < masked.length; j++) { if (masked[j] === '(') d++; else if (masked[j] === ')' && --d === 0) break }
        out.push({ name: m[1], from: i, to: j })
      } else {
        // 表达式形的错误回调：停在**同深度的 `,` 或 `}`**（对象字面量/参数表的边界），不外扩到别人的作用域
        let d = 0
        for (let j = i; j < masked.length; j++) {
          const c = masked[j]
          if (c === '(' || c === '[') d++
          else if (c === ')' || c === ']') { if (d === 0) { out.push({ name: m[1], from: i, to: j }); break }; d-- }
          else if (d === 0 && (c === ',' || c === '}')) { out.push({ name: m[1], from: i, to: j }); break }
          if (j === masked.length - 1) out.push({ name: m[1], from: i, to: j })
        }
      }
    }
  }
  return out
}

function sinksIn(src: string, masked: string, name: string, from: number, to: number, seen: Set<number>): number {
  const n = name.replace(/[$]/g, '\\$')
  let total = 0
  // 形状一：String(n)
  for (const m of src.matchAll(new RegExp(`String\\(\\s*${n}\\s*\\)`, 'g'))) {
    const at = m.index ?? 0
    if (at < from || at >= to || seen.has(at)) continue
    const before = masked.slice(Math.max(0, at - 24), at)
    const after = masked.slice(at + m[0].length, at + m[0].length + 24)
    if (PRED_BEFORE.test(before) || PRED_AFTER.test(after)) continue   // 分类判定，不是文案
    seen.add(at); total++
  }
  // 形状二：`${n}`（允许插值里两侧留空格 ⇒ 评审批 125 的 m-125-2 那一形）
  for (const m of src.matchAll(new RegExp(`\\$\\{\\s*${n}\\s*\\}`, 'g'))) {
    const at = m.index ?? 0
    if (at < from || at >= to || seen.has(at)) continue
    seen.add(at); total++
  }
  // 形状三：JSON.stringify(n) —— 整枚错误对象进文案
  for (const m of src.matchAll(new RegExp(`JSON\\.stringify\\(\\s*${n}\\s*\\)`, 'g'))) {
    const at = m.index ?? 0
    if (at < from || at >= to || seen.has(at)) continue
    seen.add(at); total++
  }
  return total
}

function countIn(src: string): number {
  const masked = mask(src)
  const seen = new Set<number>()
  let total = 0
  // 一个站点只能算一次：`.catch(e => …)` 嵌在 `catch (e) { … }` 里时两段区间重叠 ⇒ 不去重就是虚报
  for (const sc of catchScopes(src)) total += sinksIn(src, masked, sc.name, sc.from, sc.to, seen)
  return total
}

function walk(dir: string, out: string[] = [], root: string = ROOT): string[] {
  for (const e of readdirSync(join(root, dir), { withFileTypes: true })) {
    const child = `${dir}/${e.name}`
    if (e.isDirectory()) walk(child, out, root)
    else if (['.ts', '.vue', '.tsx'].includes(extname(e.name)) && !EXCLUDE.test(child)) out.push(child)
  }
  return out
}

/** 上限表 = 本文件里那个采集器**机械产出**的，不是手抄（判据③红的时候会把该贴回来的表打印出来）。
 *  ⚠️ 这里不写"今天几档几处"：那张表与现状必须双向零差，注释里的数就是第二份真相（批 115/116 踩过）。
 *  改了代码就重跑 `npx vitest run tests/unit/errorSinkRatchet.test.ts` 把打印出来的表贴回来。
 *  判据④另外要求这张表逐档不高于**上一批提交里的那份** ⇒ "代码加绕行 + 同批把表抬上去"从此会红。 */
const CEILINGS: Record<string, number> = {
  'src/components/TerminalPanel.vue': 2,
  'src/composables/useAnima.ts': 8, // 9 → 8（2026-12-04 删 dream()）
  'src/composables/useChatConfig.ts': 7,
  'src/composables/useChatStream.ts': 1,
  'src/composables/useEmotionExpression.ts': 1,
  'src/composables/useStarMap.ts': 1,
  'src/composables/useTTS.ts': 1,
  'src/core/orchestrator/delegation.ts': 1,
  'src/live2d/expression.ts': 1,
  'src/views/HubView.vue': 1, // 2026-12-10 P1：桌宠转发块抽到 useDeskPetRelay（改用 getErrorMessage），2 → 1
  'src/views/settings/McpSettings.vue': 1,
  'src/views/settings/PluginManagerView.vue': 5,
  'src/views/settings/SkillSettings.vue': 4,
}

// 两个语料下限。⚠️ FACE_FLOOR 不是"零余量"（第一百二十八批那句标签贴错了）：实扫 213、下限 200 ⇒ 差 13 档。
// CATCH_FACE_FLOOR 在第一百三十二批**换了口径**：原来钉"有 catch 绑定名的文件数"（实测 80、零余量），但
// **还债最常见的写法就是让 binder 消失**（`catch (e) {` → `catch {`）⇒ 一笔正确改动被②判红（评审 v3 复现，我自己也复现了）。
// 现在钉"掩码后文本里出现 `catch` 的文件数"（2026-12-01 checkpoint 全链路删除后实测 93；删除前实测 94；按**原文**算是 95，那个差集就是 `src/api/tts.ts:23`
// —— 唯一一处只在行注释里写 `try/catch` 的文件）⇒ 与 binder 无关，只有文件被删/改名/整段 try 被拆走才会掉。
// binder 数仍然在 `SINK_DUMP` 里打印，只是不再当判据。
// 这两个常数**由判据④⑤对账**：只许降到"今天真实看见的数"，再低就是主动放过"整类消失"。
// ⚠️ 常数名不许改：④⑤按名字从历史版本里取值，改名等于把对照断掉。
const FACE_FLOOR = 200
// 2026-12-04 性格/作息/关系三张设置卡随阶段二删除（各含 catch）：CATCH_FACE_FLOOR 93 → 90，等于实测，未低于实测。
// 2026-12-07 阶段四 Commit 3：src/core/im/ 整目录（含 4 个带 catch 的渠道文件）下沉 Rust 后删除：CATCH_FACE_FLOOR 90 → 86，等于实测，未低于实测。
// 2026-12-07 阶段四 Commit 4：孤儿 src/api/ws.ts（含 catch）与 src/core/http.ts 删除：CATCH_FACE_FLOOR 86 → 85，等于实测，未低于实测。
const CATCH_FACE_FLOOR = 85

type Baseline = { counts: Map<string, number>, faceFloor: number, catchFloor: number }
/**
 * 取某个 rev 的**对照**：两样东西 ——
 *  ① 那个 rev 的文件里两个语料下限常数（只许抬高、不许调低）；
 *  ② 那个 rev 的 **`src/` 代码**在**现在这把尺子**下的逐档读数。
 * ②是重点：拿"父版表"当对照会误伤**正当**的上涨（采集器变强 ⇒ 同一份代码量出更多站点 ⇒ 判据③逼你把表抬上去，
 * 而 ④ 又不许抬 ⇒ 那一笔没有任何绿色出路）。改成"父版代码 + 现尺"之后，上涨只可能来自**代码变差**，红得有意义。
 * 取不到 ⇒ null：④ 当红（对照没了就是这句话没依据），⑤ 当**显式 skip**（浅克隆里读不到父提交是环境限制，不是缺陷）。
 */
function baselineOf(ref: string): Baseline | null {
  let raw: string
  try { raw = execFileSync('git', ['show', `${ref}:${SELF}`], { cwd: ROOT, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 }) } catch { return null }
  // ⚠️ 第一百三十四批（评审 B-132-2）：抠常数**必须锚行首并且只在行尾收尾**。上一版用 `new RegExp('const FACE_FLOOR = (\\d+)')`
  //   不锚位、取第一处命中 ⇒ 父提交里只要有一句注释写着"旧值备注：const FACE_FLOOR = 1 曾经够用"，
  //   对照就被读到 1 ⇒ 把下限调到 1 的那一笔**5/5 全绿**（评审端到端复现过）。本仓有"在散文里引用已废常数"的习惯 ⇒ 这不是攻击场景，是一次事故距离。
  const num = (name: string) => {
    const ms = [...raw.matchAll(new RegExp(`^[ \\t]*(?:const|let)\\s+${name}\\s*=\\s*(\\d+)[ \\t]*\\r?$`, 'gm'))]
    return Number(ms.length ? ms[ms.length - 1][1] : NaN)
  }
  const faceFloor = num('FACE_FLOOR'), catchFloor = num('CATCH_FACE_FLOOR')
  if (!Number.isFinite(faceFloor) || !Number.isFinite(catchFloor)) return null
  // ⚠️ 临时目录必须**按仓 + 进程**分开（评审 B-132-3）：原来叫 `error-sink-baseline-HEAD_1`，
  //   两份仓（本人 + 副本 / 两个 worktree）同时跑 ⑤ 会互相覆盖 ⇒ 实测"该红那一版"10 轮里 6 轮读到了**另一棵树**的父版代码而变绿。
  const tag = createHash('sha256').update(ROOT).digest('hex').slice(0, 8)
  const dir = join(tmpdir(), `error-sink-baseline-${ref.replace(/[^\w.-]/g, '_')}-${tag}-${process.pid}`)
  try {
    rmSync(dir, { recursive: true, force: true })
    mkdirSync(dir, { recursive: true })
    // Git 自带的 tar 会把 `C:/…` 当 `host:path` ⇒ 一律 cwd + 相对路径，且 archive 只取 SCAN 那几个顶层目录
    execFileSync('tar', ['-xf', '-'], { cwd: dir, input: execFileSync('git', ['archive', ref, '--', ...SCAN], { cwd: ROOT, maxBuffer: 128 * 1024 * 1024 }) })
    const counts = new Map<string, number>()
    for (const top of SCAN) for (const rel of walk(top, [], dir)) {
      const n = countIn(readFileSync(join(dir, rel), 'utf8'))
      if (n > 0) counts.set(rel, n)
    }
    return { counts, faceFloor, catchFloor }
  } catch { return null } finally { try { rmSync(dir, { recursive: true, force: true }) } catch { /* 临时目录留给下次 */ } }
}
/** 面与语料的**实测值**（同一把尺子、今天）。②④⑤ 共用一份，避免"三处各自数一遍"数出三个数。 */
function measureFace() {
  const files = SCAN.flatMap((d) => walk(d))
  let catchWord = 0
  for (const rel of files) if (/\bcatch\b/.test(mask(readFileSync(join(ROOT, rel), 'utf8')))) catchWord++
  return { files, face: files.length, catchWord }
}
/** 表逐档不得高于对照读数；两个下限只许降到"今天真实看见的数"为止（低于 `min(对照值, 实测值)` 就是放过"整类消失"）。 */
function loosenings(base: Baseline, what: string, m: { face: number, catchWord: number }): string[] {
  const worse: string[] = []
  for (const [rel, n] of Object.entries(CEILINGS)) {
    const prev = base.counts.get(rel) ?? 0
    if (n > prev) worse.push(`${what} ${rel}: 登记 ${n} > 同一把尺子量${what === 'vs HEAD' ? '上一版' : '父版'}代码的读数 ${prev} ⇒ 要么代码真的变差了（那就去还债），要么表被凭空抬上去`)
  }
  for (const [name, now, was, meas] of [
    ['FACE_FLOOR', FACE_FLOOR, base.faceFloor, m.face],
    ['CATCH_FACE_FLOOR', CATCH_FACE_FLOOR, base.catchFloor, m.catchWord],
  ] as const) {
    // 允许"跟着实测降"（面真的变小了，例如整个文件的 catch 被改好），但不许降到实测以下 ——
    // 第一百三十二批那版是"只许抬高"，于是**把某个文件最后一处 catch 改好**就没有绿色出路（评审 m-132 抓到同一结构）。
    const floor = Math.min(was, meas)
    if (now < floor) worse.push(`${what} ${name}: ${was} → ${now}，而今天实测 ${meas} ⇒ 下限只能跟着实测降到 ${floor}；再低就是主动放过"整类消失"，那要在账本单独说明并把这一笔留红`)
  }
  return worse
}
const AT_HEAD = baselineOf('HEAD')
const AT_PARENT = baselineOf('HEAD~1')

describe('错误值被当文案发出去的只减不增账', () => {
  it('① 采集器自检：该数的都数到、不该数的一个不许数', () => {
    const cases: Array<[string, number, string]> = [
      [`try { x() } catch (e) { addLog('error', 'T', String(e)) }`, 1, 'String(e) 在 catch 块内'],
      ['try { x() } catch (e) { addLog("error", "T", `失败: ${e}`) }', 1, '模板里插 catch 变量'],
      [`promise.catch((err) => log(String(err)))`, 1, '.catch 箭头函数的绑定名'],
      [`try { x() } catch (e) { error.value = e instanceof Error ? e.message : String(e) }`, 1, '内联副本：靠 String(e) 那一形认，不再靠 instanceof'],
      ['const reason = 1; addLog("info", "T", `finish_reason=${reason}`)', 0, '非 catch 绑定 ⇒ 不算（挡假阳性）'],
      [`try { x() } catch { y() }`, 0, '无绑定 catch ⇒ 无数可数'],
      [`const e = 1; addLog('info', 'T', String(e))`, 0, '不是 catch 绑定的同名变量不算'],
      // ↓ 评审批 125 的 B-125-1 点名的四种形状，逐条按"被审对象自己的采集器"复现过：修前全计 1，修后必须计 0
      ['const g = (s: string, e: string) => `前半${s}，后半${e}`; try { x() } catch (e) { console.warn(e) }', 0, '同名**形参**的模板插值不许算（drift.ts:80 那一形）'],
      [`function f(err: unknown) { return /HTTP 404/i.test(String(err)) } try { x() } catch (err) { log(String(err)) }`, 1, '谓词位置的那次不计，块内真文案那次仍要计（expression.ts:130 + 一处真站点）'],
      [`try { x() } catch (e) { if (!String(e).includes('ENOENT')) { warn(String(e)) } }`, 1, '分类判定不计数，块内另一处进文案的才计数（briefing.ts:185 那一形）'],
      [`try { x() } catch (e) { if (e instanceof Error && e.message === 'Canceled') return } y()`, 0, 'instanceof 当**比较**用不算绕行（ilinkClient.ts:272 那一形）'],
      [`let error: unknown; const m = error instanceof Error ? error.message : '未知渲染错误'`, 0, '正确兜底不算绕行（Live2DManager.ts:700 那一形）'],
      ['try { x() } catch (e) { addLog("error", "T", `失败: ${ e }`) }', 1, '插值里两侧带空格也要认（评审 m-125-2 的第一形）'],
      // ↓ 本批自己踩的一格：掩码器先抹字符再判块注释终止符 ⇒ 第一个 /* */ 之后整个文件被抹平 ⇒ 真站点全数归零
      ['/* 头注释 */\ntry { x() } catch (e) { log(String(e)) }', 1, '块注释**之后**的 catch 必须还看得见（抹平整文件就是静默放过）'],
      ['// 行注释\ntry { x() } catch (e) { log(String(e)) }\n/* 尾注释 */ try { y() } catch (f) { log(String(f)) }', 2, '行注释、块注释、注释在中间三种共存 ⇒ 两处都要计'],
      ['p.then(a => a).catch?.(e => addLog("warning", "PersonaSeed", String(e)))', 1, '可选链 `.catch?.(e => …)` 也要认（真仓 useChatConfig.ts:160 就是这一形）'],
      ['register({ onWriteError: (e) => { addLog("error", "Checkpoint", String(e)) }, retry: 3 })', 1, '错误回调的形参要认（真仓 useChatDB.ts:40 那一形）'],
      ['register({ onChange: (e) => { addLog("info", "X", String(e)) } })', 0, '但**不是**错误回调的形参不算 ⇒ 键名限定，别把任何叫 e 的入参都收进来'],
      ['try { a().catch(e => log(String(e))) } catch (e) { log(String(e)) }', 2, '嵌套 binder 下的**两处**各算一次；同一条站点被两个区间同时覆盖时不许算两遍（去重按位置）'],
      // ↓ 第一百三十二批（B-1278-3）：`mask()` 以前不认正则字面量 ⇒ `SkillManager.ts:215` 字符类里那个未配对的 `"`
      //   把第 215 行到**文件尾**整体抹平（实测被抹掉 1593 个非空格字符），在那一段里新加一处真绕行门禁照旧 4/4 绿。
      [`const safe = name.replace(/[<>:"|?*]/g, '_'); try { x() } catch (e) { log(String(e)) }`, 1, '正则字符类里的引号**不许**把后续代码抹成字符串（真仓 SkillManager.ts:215 那一形；修前计 0 = 静默放过）'],
      [`const re = /x{2,3}/g; try { x() } catch (e) { log(String(e)) }`, 1,
        '正则里带花括号也不能干扰 catch 作用域的括号配平'],
      [`const q = a / b / c; try { x() } catch (e) { log(String(e)) }`, 1, '除号不许被当成正则起点（反向护栏：判据只能去盲区，不能顺手把代码当字面量抹掉）'],
      [`const src2 = /a"b/.source; try { x() } catch (e) { log(String(e)) }`, 1, '正则里的引号也一样（`=` 之后那个 `/` 才是正则）'],
      // ↓ 钉成**在册盲区**的两格（明写"数不到"，别让注释继续说一件代码没做的事）：
      [`<template><div @deleted="tree.reload().catch(e => console.warn(String(e)))" /></template>`, 0,
        '已知盲区：`.vue` 模板事件属性里的 `.catch(e => …)` 在掩码后不可见（真仓 AgentSpaceView.vue:650）⇒ 这一形今天判不到'],
      [`<script setup>\ntry { tree.reload() } catch (e) { console.warn(String(e)) }\n</script>`, 1,
        '反向护栏（与上面那格同侧）：同一处代码写在 `<script>` 里必须数得到 ⇒ 上面那个 0 是"字符串里的代码不成作用域"，不是采集器漏了 `.catch(e =>' ],
      [`try { x() } catch ({ message }) { log(String(message)) }`, 0, '已知盲区：解构形 binder `catch ({ message })` 不认（实测真仓 0 处 ⇒ 今天不丢，别当已覆盖）'],
      // ↓ 第一百三十四批（评审 B-132-1）：批 132 的 mask 修只治了"正则里的引号"，漏了两条同样能把后半棵文件抹平的路径
      ['/** 附件复制进 app_data_dir()，asset scope 收窄到 $APPDATA/**：先复制再 convertFileSrc */\ntry { y() } catch (e) { log(String(e)) }', 1,
        '块注释**不许自嵌套**：文档注释里的 glob `$APPDATA/**` 那个 `/*` 会把深度顶到 2 ⇒ 真仓 `src/api/fs.ts:31` 起后半棵文件隐形（修前计 0）'],
      ['function f(p: string){ return /a"b[\\\\/]/.test(p) }\ntry { y() } catch (e) { log(String(e)) }', 1,
        '关键字之后的正则要认：`return /re/.test(x)` 的前一个非空白是词字符 ⇒ 单字符判会当除号，而**串里带引号**才会暴露后果（真仓 `SkillSettings.vue:155` 同形；⚠️ 夹具必须带那个引号 —— 不带引号时这条即使判据坏了也照样绿，我第一次就写了个不 Discriminating 的夹具）'],
      ['const q = a / b / c; const r = (x) / 2\ntry { y() } catch (e) { log(String(e)) }', 1,
        '反向护栏：词字符与 `)` 之后的 `/` 仍是除号 ⇒ 加了关键字判断不许把除法也当成正则（那会吞掉后续代码）'],
      ['const v = (x) => /a"b/.test(x)\ntry { y() } catch (e) { log(String(e)) }', 1,
        '`>` 之后那一形要认（第一百三十二批把 `<` 与 `>` 一起剔掉，第一百三十四批只该放回 `>`）：拿 87d5a70 那版量这一串得 **0**、有 `>` 的版本得 **1**（引号被当字符串起点、一路吞到 EOF）。这格是"`>` 必须留在集合里"的出处'],
      ['<template>\n<div></div><span>{{ q().catch(e => console.warn(String(e))) }}</span>\n</template>', 1,
        '闭合标签**不许被当正则起点**（评审 B-134-1）：`</div>` 里那个 `/` 的前一个非空白正是 `<` ⇒ 放回 `<` 就判成正则起点、同一行第二个 `</` 提供"闭引号" ⇒ 两个闭合标签之间的模板码整段隐形。同一串实测 87d5a70 版 **1** / 910e893 版（含 `<`）**0** / 本批 **1**'],
      ['const v = (a, b) => a > b / 2\ntry { y() } catch (e) { log(String(e)) }', 1,
        '`>` 之后的除号不许被吞（与上面那格同侧的反向护栏）。⚠️ 这一格**今天不鉴别**：两版都得 1，量过 ⇒ 它只是围栏，不是牙'],
      [`try { x() } catch (e) { list.forEach(e => log(String(e))) }`, 1,
        '已知**多数**方向：块内同名内层箭头遮蔽仍会被算一处（人判 0）⇒ 方向是响不是放过。批 127/128 的评审把 43 处逐条打原文核对过，没有一条落在这形状（转述其读数，本批未独立复算）'],
      [`const s = 1 < 2 / "游离引号\ntry { x() } catch (e) { log(String(e)) }`, 1, '第一百四十三批的真牙（评审 M-138-7）：单/双引号**不许跨行找闭合** —— 旧版从那游离 `"` 一直抹到下一个同种引号（这一串里没有 ⇒ 抹到 EOF）⇒ 后面的真站点隐形。这一串实测 修前 **0** / 修后 **1**；真仓那一形 = `HubView.vue` 的 `:style="{` 与 `RelationsCard.vue` 的 `@change="(e) => {`（多行属性引号）。数字口径见账本 §7.153'],
      [`const s = "catch (e) { log(String(e)) }"\ntry { x() } catch (e) { log(String(e)) }`, 1, '反向护栏（与上面那格同侧）：止损不许把**真字符串**当成代码 —— 串里那句 catch 文案不算作用域，只有后面那处真的算。同一串止损前后都得 **1** ⇒ 这格是围栏、不是牙，量过'],
      [`const a = 1 < 2 / "x try { q() } catch (e) { log(String(e)) }`, 1, '第一百五批的真牙二（评审 B-143-2）：未闭合的引号**连本行尾巴都不许抹** —— 先抹后判那一版把同一行后半段的真站点吃掉（实测得 0），先判后抹才得 1。这一格钉的是**顺序**，不是那句注释；顺序倒退它就红'],
      [`const t = \`line1\ncatch (e) { log(String(e)) }\nline3\`\ntry { q() } catch (e) { log(String(e)) }`, 1, '反引号过满围栏（评审 M-143-2）：跨行模板串**整段**都是字符串 ⇒ 只许数到后面那个真站点 1 处；把"换行就停"也作用到反引号 ⇒ 模板文本变成作用域、数成 2。这一格是活体哨兵的另一侧：止损只准管单双引号'],
    ]
    // 一次 deepEqual 而不是逐条 assert：一串 `expect` 里**只有第一条**失败的文案会进输出 ⇒ "哪一格被修好抓住"不可归因
    // （第一百三十批在同一条上栽过，这次踩在自己刚写的夹具表上）
    const got = cases.map(([src]) => countIn(src))
    const mismatch = cases
      .map(([, want, why], i) => (got[i] === want ? null : `${why} ⇒ 期望 ${want}，实得 ${got[i]}`))
      .filter((x): x is string => x !== null)
    expect(mismatch, `${mismatch.length}/${cases.length} 格不符：\n${mismatch.join('\n')}`).toEqual([])
    // 掩码契约四格：**逐格断“掩码后的整串输出逐字等于期望”**，期望取自 mask() 的当次读数（不是对着注释猜的）。
    // ⚠️ 原来四格共用一条“输出里不许留注释标记”，其中**两格从来没有鉴别力**：`行注释` 与 `比较运算符` 的输入里本来
    //   就不含那两个串 ⇒ 任何实现都通过（评审 M-138-1 只点了第四格，第二格同病）；“留标记就红”（m-134-1）现被整串
    //   比对包含。四格各自的牙分别量过：关掉行注释分支 ⇒ 只 `行注释` 红；块注释起点退回 `i + 2` ⇒ 只 `块注释` 红。
    // ⚠️ 一次 expect 而不是逐条，但**同一 `it` 里前一条 expect 会先抛** ⇒ 本组不跑（实测 M3：把反引号从字符串起点里摘掉，红的是上面那条 `1/37 格不符`）⇒ 归因先看首红在哪组，**别把“本组没红”读成“这四格没牙”**。
    const maskCells: Array<[string, string, string]> = [
      ['块注释', '/** 说明 */\nconst a = 1', '         \nconst a = 1'],
      ['行注释', '// 说明\nconst a = 1', '     \nconst a = 1'],
      ['模板串里的注释样式文本', 'const a = \`// 这是文本 /* 也是文本 */\`\nconst b = 1', 'const a =                     \nconst b = 1'],
      ['\`<\` 与 \`>\` 当比较运算符', 'const n = 3 < 5 / 2 > 1\nconst c = 1', 'const n = 3 < 5 / 2 > 1\nconst c = 1'],
    ]
    const maskBad = maskCells.filter(([, s, want]) => mask(s) !== want).map(([name]) => `${name} ⇒ 掩码输出与期望逐字不符`)
    expect(maskBad, maskBad.join('\n')).toEqual([])
  })

  it('② 扫描面没有塌', () => {
    const m = measureFace()
    expect(m.face).toBeGreaterThan(FACE_FLOOR)
    // 光"src 还在"不够：语料若是空的，判据③会恒真地绿（`lesson_phase0` 红了三十大批那一课）。
    // ⇒ 再量一条语料下限。第一百三十二批换的口径：**掩码后文本里出现 `catch` 的文件数** ——
    //   原来钉的是"有 catch 绑定名的文件数"，那个数会随**正确还债**变小（`catch (e)` → `catch`）⇒ 把对的改动判红。
    if (process.env.SINK_DUMP) {
      const withBinder = m.files.filter((rel) => catchScopes(readFileSync(join(ROOT, rel), 'utf8')).length > 0)
      console.log(`DEBUG 掩码后含 catch 的文件数 = ${m.catchWord}（下限 ${CATCH_FACE_FLOOR}）；有 catch 绑定名的 = ${withBinder.length}`)
    }
    expect(m.catchWord).toBeGreaterThanOrEqual(CATCH_FACE_FLOOR)
  })

  it('③ 每个文件的现状计数必须与登记值逐位吻合（变多红、变少也红）', () => {
    const found = new Map<string, number>()
    for (const rel of SCAN.flatMap((d) => walk(d))) {
      const n = countIn(readFileSync(join(ROOT, rel), 'utf8'))
      if (n > 0) found.set(rel, n)
    }
    const drift: string[] = []
    for (const [rel, n] of found) {
      if (!(rel in CEILINGS)) { drift.push(`未登记的绕行文件（新代码不许带这个形状进来）: ${rel} ${n} 处`); continue }
      if (n > CEILINGS[rel]) drift.push(`${rel}: ${CEILINGS[rel]} → ${n} ⇒ 只减不增，变红是对的`)
      if (n < CEILINGS[rel]) drift.push(`${rel}: 现状 ${n} < 登记 ${CEILINGS[rel]} ⇒ 你把绕行改好了，把登记值一起下调（否则这张表成了第二份真相）`)
    }
    for (const rel of Object.keys(CEILINGS)) if (!found.has(rel)) drift.push(`登记里这一行已经没有对应的绕行了，删掉它: ${rel}`)
    if (drift.length || process.env.SINK_DUMP) console.log('实际计数（贴回 CEILINGS 用）:\n' + JSON.stringify(Object.fromEntries(found), null, 2))
    expect(drift, drift.join('\n')).toEqual([])
  })

  it('④ 表与两个语料下限不得比"上一次提交"那份更宽（挡"加绕行 + 抬表 / 调低下限"）', () => {
    expect(AT_HEAD, `读不到 HEAD 那份 ${SELF} 的下限常数，或取不到 HEAD 的 src/ 代码 ⇒ 判据④失去对照，不许静默放过`).not.toBeNull()
    const worse = loosenings(AT_HEAD as Baseline, 'vs HEAD', measureFace())
    expect(worse, worse.join('\n')).toEqual([])
  })

  // 评审批 127/128 的 B-1278-1：④ 只比 HEAD，而**提交之后 HEAD 就是被测那一版** ⇒ 断言退化成"表 ≤ 自己"、恒真
  // （实测 v2：同一处"加绕行 + 抬表"提交后 4/4 绿）。补这一条把对照再往前挪一个提交 ⇒ 污染洗不白：
  // 任何人在下一批、或评审在检出的 rev 上跑，都会拿"这一版"对"它的父版本"。
  // 浅克隆（`git archive` 出来的树根本没有 .git、CI 默认 fetch-depth=1）里读不到父提交 ⇒ **显式 skip**，
  // 汇总里看得见 skipped 数，不伪装成通过。
  it.skipIf(AT_PARENT === null)(
    '⑤ 同一份对照再对**父提交**比一次（提交之后仍然响；读不到父提交时是 skip 不是绿）', () => {
      const worse = loosenings(AT_PARENT as Baseline, 'vs HEAD~1', measureFace())
      expect(worse, worse.join('\n')).toEqual([])
    })
})

// ── 在册未覆盖（这把尺子今天量不到的，别当已覆盖）────────────────────────────────
// ① `.vue` **模板事件属性**里的代码：字符串里的 `.catch(e => …)` 成不了 catch 作用域 ⇒ 判不到。
//    现证：`AgentSpaceView.vue:650` 原文 4 个 binder / 掩码后 3 个；第一百三十二批的牙矩阵 t6 把一处真绕行
//    种进那一形 ⇒ **5/5 全绿**（这条不是"没测"，是"测过确实不响"）。① 的夹具表里钉着同形（期望 0 + 反向护栏期望 1）。
// ② 解构形 binder `catch ({ message })` 不认 —— 本批实测 `src/**` 里 **0 处** ⇒ 今天不丢，出现即需扩 CATCH_RE。
// ③ `.catch(function (e) { … })` 不认 —— 同样实测 **0 处**（第一百二十八批也记过这条）。
// ④ 块内同名**内层箭头遮蔽**会多数一处（人判 0 / 机器 1）：方向是"响"不是"放过"，但账会偏大。
// ⑤ 只判"错误值流进了用户可见文本"，**不判那一行会不会上屏**：批 127 那两个用例断的是 `animaDreams` 这个 ref，
//    DOM 那一跳由批 127/128 的评审实测过（`.dream-entry` 文本、渲染点 `SettingsView.vue:1209`），本批没有把它钉成判据。
// ⑥ 面只含 `src/`：`plugins/`、`scripts/`、`tests/` 里同款写法不在这张账上。
// ⑦ 判据⑤在无 git / 单提交的树里是 **skip**（汇总里能看到 skipped 数）—— 那不是"通过"，别拿它当"这一格已覆盖"。
// ⑧ 拿掉 `<` 之后**重开了**第一百三十四批关掉的那条通道（评审 M-138-7）：`/` 的前一个非空白是 `<` ⇒ 判成除法，于是同一行后面那个游离引号开字符串、抹到 EOF。⚠️ 本条已按后续批次改口两次（别再照旧文读）：**"字符串分支没有同行止损"不再成立**（批 143 给了"单/双引号只在本行找闭合、找不到就判回原状"），**"修法与牙排在批 141"是过期排期句**（`<` 已由批 137 放回运算符集合，牙由批 143/145 补上）。
//    今天代价实测为 0（EOF 抹平的文件集合与"含 `<`"版**完全相同 = 12 个文件、同一张名单**），但**方向只被单侧钉住**：判据①的新夹具只测"多抹"，没有一格测"少抹到看不见"（这一句第一百五十四批复读后保留）。
// ⑨ `mask()` 不认 HTML 注释 `<!-- … -->`（评审 M-138-8）⇒ 343 个文件里仍有 **1 个**在掩码文本里留着标记：
//    `src/views/settings/ModelSettings.vue:223` 的 `<!-- … --border-*/--text-label … -->` 里那个 `*/`。
//    先于本批改动作存在（87d5a70 同样留着）；面里 57 个 `.vue`、其中 45 个含 `/*` ⇒ 这一形整体无人处理。
// ⑩ **上一版把这条写反了**（评审批 141 的 B-141-1，我方复现 `exit=1` / `1 failed | 4 passed`）：把掩码器换成
//    空转 ⇒ 判据①**转红**在 `1/33 格不符`（批 142 当时的 33 格表；第一百五十五批现测该表 **37** 格 ⇒ 这一格的读数要带日期）（`.vue` 模板事件属性那格期望 0、实得 1）⇒ 那张夹具表本身就是活体哨兵。
