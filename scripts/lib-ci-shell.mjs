// CI/shell 与 .gitignore 两把尺子的规范实现（第一百六十九批·补记之后由 #15 从 gate-inventory 锚整块搬出）。
// 为什么搬：`file-size` 的 CAP 800 —— 锚正文那张夹具表还要长（判据必须留在锚里）⇒ 共用件外置。
// 先例：lib-mask.mjs / lib-sql-scan.mjs / lib-test-scope.mjs。
// ⚠️ 行为由 scripts/gate-inventory.test.mjs 的 G1/G8 与那三张表（SHELL/CALL/IG）钉住：搬动**不许改任何期望值**，
//    期望值一改就说明搬错了（不是"顺手更新表格"）。不另起同名锚（同一规则装第二份实现 = 第二个真相）。
/* ── shell 侧的两把尺子（评审 b166r 的 B-166-3）────────────────────────────────
 * 原先 `execSegs` 是 **先按 `&&`/`;` 分段、再在每段里剥 ` #`** ⇒ `vite build # 上一版删掉了这两步
 * && scripts/ensure-bindings-stub.cjs && vue-tsc --noEmit` 被读成"三段都执行"。shell 的注释到**行尾**
 * 为止（评审用 `bash -x` 自证真跑的只有 `+ vite build`）⇒ 这个顺序把"删掉了两步"判成安全 = **假绿**。
 * 正确顺序：整行先剥注释 → **在掩掉引号之后的文本上**找分段点 → 判 needle 时把引号内容掩掉
 * （`node -e "…vue-tsc…"` 只是打印，不是执行）。三个动作只在这一处做，G8 与夹具共用同一份。 */
/** `line[i]` 前**连续**反斜杠的条数。只看一个字符会把 `"a\\"` 的闭引号误判成转义（评审 b167r 的 B-167-2 形三）。 */
const backslashesBefore = (line, i) => { let n = 0; while (i - 1 - n >= 0 && line[i - 1 - n] === '\\') n++; return n }
function stripShellComment (line) {
  let q = null
  for (let i = 0; i < line.length; i++) {
    const c = line[i]
    if (q) { if (c === q && backslashesBefore(line, i) % 2 === 0) q = null; continue }
    if (c === '"' || c === '\'') { q = c; continue }
    if (c === '#' && (i === 0 || /[ \t]/.test(line[i - 1]))) return line.slice(0, i)
  }
  return line
}
/** 引号**内容**换成空格（长度与换行一位不动 ⇒ 行号仍然对得上）。
 *  ⚠️ 评审 b169r 的 M-169-1：闭引号要按**连续反斜杠的奇偶**判（复用上面那把 `backslashesBefore`）——
 *  原先一律"见引号就闭"，而 `stripShellComment` 已经改成了奇偶判定 ⇒ **同一族规则两台状态机答案相反**：
 *  `"a\" # …` 这一形里掩码机把引号当闭了，于是串内的 needle 变成"可见=执行"、串外的真命令反而被当成注释。
 *  实测两形都与 `bash -x` 相反（S4：bash 报 unexpected EOF、什么都不跑，模型说两条 needle 都执行；
 *  S11：真跑 vite/echo/node，模型只报串里的 vue-tsc）。SHELL 表那两格的期望值取的是 **bash 的答案**。 */
function maskQuotes (s) {
  let out = '', q = null
  for (let k = 0; k < s.length; k++) {
    const c = s[k]
    if (q) { if (c === q && backslashesBefore(s, k) % 2 === 0) { q = null; out += c } else out += ' '; continue }
    if (c === '"' || c === '\'') { q = c; out += c; continue }
    out += c
  }
  return out
}
/** ⚠️ 分段点必须在**掩码后**的文本上找（评审 b167r 的 B-167-2：原先先 `split(/&&|;/)` 再按段掩码 ⇒
 *  开引号留在上一段，引号里的 `&&`/`;` 照样把串切断，`node -e "x && vue-tsc"` 被切成一段以 needle 开头
 *  = 假绿，`bash -x` 实测只跑 `+ node -e`）。`maskQuotes` 长度守恒 ⇒ 拿掩码定位、回**原文**取值，
 *  于是 `npm run "build"` 的引号还在，取名那一步不受影响。 */
function shellSegments (body) {
  const src = body.split(/\r?\n/).map(stripShellComment).join('\n')
  const masked = maskQuotes(src)
  const out = []
  let start = 0
  for (let i = 0; i < masked.length; i++) {
    const amp = masked[i] === '&' && masked[i + 1] === '&'
    if (!amp && masked[i] !== ';') continue
    out.push(src.slice(start, i))
    if (amp) i++
    start = i + 1
  }
  out.push(src.slice(start))
  return out.map((s) => s.trim()).filter(Boolean)
}
/** 一条 shell 文本里"真的执行了"的 needle 集合（G8 与夹具共用这一个谓词）。 */
function executedNeedles (body, needles) {
  const segs = shellSegments(body).map(maskQuotes)
  return needles.filter((k) => segs.some((sg) => sg.includes(k)))
}
/** CI 调用到的 npm script 名。⚠️ M-166-1：原先写死 `^npm run ([\w:.-]+)` ⇒ `npm -s run build`、
 *  `npm run "build"`、`npm --prefix . run build` 三种合法写法都取不到名字 ⇒ **假红**（方向响亮，
 *  但没登记）。放宽成"至多 3 个前置 token 后跟 run"，且只在**段首**算（`&&` 之后另起一段）。 */
// ⚠️ 引号一律写成 `\x22`/`\x27` 而不是字面 `["']`：**任何**被 stripComments 扫到的源码里，字符类中一个
//   **未配对的 `'`** 都会让那台掩码机从此以为在字符串里、不再剥注释。评审 b170r 的 M-170-4 把我原先写在这句
//   里的因果纠正了：G3 在 `gate-inventory.test.mjs`（扫语料 = `scripts/*.test.mjs`，用的实现是
//   `config-contract.mjs` 那份 stripComments），**本文件不在它语料里** ⇒ 上一批那次"G3 当场红"是
//   **位置巧合**（评审把坏正则注回锚里重跑 ⇒ EXIT=0、G3 不红，而剥离确实断了），不是设计属性。
//   ⇒ 这条绕过是给"将来这段被搬回锚"用的保险；G3 里现在有一条**设计性 canary**，不再靠注释里恰好有 `.skip(`。
// ⚠️ 评审 b170r 的 B-170-1：上一版只认"**解释器紧邻 `-c`、payload 是最后一个参数**"这一形 ⇒ `bash -lc`、
//   `bash --norc -c`、`/bin/sh -c`、`env bash -c`、`bash -x -c` 五形（自建桩 npm 实测**全都真执行**）静默隐形
//   = 未登记的假绿。第二版改用一条 regex 放宽（认 env/路径前缀 + 任意前置选项 + 末选项以 `c` 结尾）。
//   ⚠️ 评审 b171r 的桩 npm 裁判又量出 regex 版两个方向都还坏着 —— 盲区七形（`-o errexit` / `-O extglob`
//   = 选项带独立参数、`env FOO=bar` = 赋值前缀、`/usr/bin/env` = env 走路径、`+m` = 加号形、
//   尾重定向 `> /dev/null`、`bash -c "…" 额外参数`）全部静默隐形；过认两形（`bash -n` / `sh -n` = noexec，
//   bash 只解析不跑，模型却说执行）；外加一个 DoS：`--x` 重复 n 个时 `-{1,2}[\w-]+` 的切分歧义让回溯
//   变成 2^n（实测 n=24 ⇒ 1.3s，5000 个直接挂死）。⇒ 本版换成**词法器**（线性、逐 token 决策），
//   noexec 也按 bash 语义收成"不执行"。期望值逐形由 CALL 表钉住（读数来自桩裁判：真 bash + PATH 上的假 npm）。
/** 把一段 shell 文本切成词：引号内的空白不算分隔，`\` 转义下一字符。只服务下面的兜底判定，
 *  不是通用 shell 解析器（不做展开/管道/子 shell）。 */
function shellWords (s) {
  const out = []
  let cur = '', started = false, q = null
  for (let i = 0; i < s.length; i++) {
    const c = s[i]
    if (q) { cur += c; if (c === q && backslashesBefore(s, i) % 2 === 0) q = null; continue }
    if (c === '"' || c === "'") { q = c; cur += c; started = true; continue }
    if (c === '\\' && i + 1 < s.length) { cur += c + s[i + 1]; i++; started = true; continue }
    if (c === ' ' || c === '\t' || c === '\r' || c === '\n') { if (started) { out.push(cur); cur = ''; started = false } continue }
    cur += c; started = true
  }
  if (started) out.push(cur)
  return out
}
const bashBasename = (t) => t.split('/').pop()
/** `"…"` / `'…'` 整词包着时剥一层引号（不对半包/内嵌做处理 —— payload 原样交给 shellSegments，它自带掩码）。 */
const unquoteWhole = (t) => (t.length >= 2 && (t[0] === '"' || t[0] === "'") && t[t.length - 1] === t[0] ? t.slice(1, -1) : t)
/** `<shell> [opts] -c <payload>` 这一形里 payload 的真值（没有则 null）。语义对着 bash 本身量过（桩裁判）：
 *   · 解释器 = bash|sh|zsh（可带路径前缀）；前面可挂 `env`（可带路径与 `VAR=x`）或裸的 `VAR=x` 赋值词；
 *   · 选项可带独立参数（`-o errexit`、`-O extglob`）、可写 `+m`、`-c` 之后还可以有别的词（那些是 $0/$1，
 *     payload 照跑 ⇒ 不再锚行尾）；
 *   · 唯一"不认执行"的分支是 noexec：`-n` / `--noexec` / 短选项簇里含 `n`（`-nc`）—— 只解析不跑。 */
function bashCPayload (seg) {
  const w = shellWords(seg)
  if (!w.length) return null
  let i = 0
  if (bashBasename(w[0]) === 'env') {
    i++
    while (i < w.length && (w[i][0] === '-' || /^[A-Za-z_][A-Za-z0-9_]*=/.test(w[i]))) i++
  } else while (i < w.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(w[i])) i++
  if (i >= w.length || !/^(bash|sh|zsh)$/.test(bashBasename(w[i]))) return null
  i++
  let noexec = false
  while (i < w.length) {
    const t = w[i]
    if (t === '-o' || t === '-O') { i += 2; continue }               // 选项带一个独立参数
    if (t.startsWith('--')) { if (t === '--noexec') noexec = true; i++; continue }
    if (/^\+\w+$/.test(t)) { i++; continue }                          // +m 形式（关 set 选项）
    if (/^-[a-zA-Z]+$/.test(t)) {                                     // 短选项簇：-c/-lc/-xc…/-n/-nc
      if (t.includes('n')) noexec = true
      if (t.endsWith('c')) { i++; break }
      i++; continue
    }
    return null                                                        // 非选项词（如 `bash script.sh`）⇒ 不是这一形
  }
  if (noexec || i >= w.length) return null
  return unquoteWhole(w[i])
}
function npmScriptsCalled (steps) {
  const out = new Set()
  const grab = (seg) => { const m = /^npm\b(?:[ \t]+\S+){0,3}?[ \t]+run[ \t]+["']?([\w:.-]+)/.exec(seg); if (m) out.add(m[1]) }
  for (const s of steps) {
    for (const seg of shellSegments(s)) {
      grab(seg)
      // ⚠️ 评审 b169r 的 B-169-2：只认段首 ⇒ `bash -c "npm run 不存在的脚本"` 整体隐形，而基线那条整串正则
      //   是抓得到的 ⇒ 换尺子把一条真失效改成了不抓（假绿）。`bash/sh/zsh -c` 的 payload **真的交给 shell 执行**，
      //   所以要再走一层同一套"掩码后分段 + 段首取名"。
      //   ⚠️ 但**不许**对 `node -e "…"` 递归：那里面是 JS 源码，`"npm run build"` 只是字符串字面量，
      //   递归进去等于把 B-167-2（"needle 只活在 node 参数字面量里"）又拆掉。CALL 表两格把这条分界钉住。
      const payload = bashCPayload(seg)
      if (payload !== null) for (const inner of shellSegments(payload)) grab(inner)
    }
  }
  return [...out]
}

// ── .gitignore 侧（评审 b166r 的 B-166-1 / B-166-2）──────────────────────────
// 原先 `covers()` 只认"逐段全等 + `**`"，且把两份文件的规则拍平成**无序**数组。后果两侧都有：
//  · **假绿**：`!src-tauri/b*ndings/`、`!bindings`、`!src-tauri/**` + `/bindings/`、`!` + `**/src-tauri/bindings/`、
//    `!src-tauri/[bB]indings/` 五形都能把 ignore 就地作废（git 实测 NOT-ignored、`git add -A` 后
//    tracked=2/2 ⇒ 产物真进仓），而锚因为"不认这种写法"当作没有反向规则 ⇒ 绿；
//  · **假红**：`bindings/` 这种 basename 正向规则 git 认（IGNORED、tracked=0），锚不认 ⇒ 报"没有正向规则"。
// ⇒ 换成真正的 gitignore 语义：**浅→深**处理文件、同文件内按行序、**最后一条匹配的规则**决定状态。
// 外部有效性不靠自证：裁判**在仓里** —— `node scripts/gitignore-referee.mjs`（评审 b167r 的 M-167-2 要求
// 语料与复算入口都落仓；b170r 的 B-170-2 又指出"仓外脚本"等于这句话没人能验）。它 `import` 本文件的
// **公开面** `gitIgnoreVerdict`（不碰私有的 `gitSegRe`/`gitSegMatch` ⇒ 不养第二份模型，那正是 M-167-3 的病名），
// 裁判 = 在 `os.tmpdir()` 的 scratch 仓里真 `git add -A` 数产物进没进索引（**不是** `check-ignore` 的退出码：
// 追加反向规则时它会报 exit 0 且 pattern 列为空，与真实后果相反 —— 这条坑是仓内自己记的）。
// 截至 2026-09-29（第一百七十二批，同一笔提交里跑的；语料 **39 形**、尾斜杠目录问法、两侧 ignorecase 各跑一遍）：
//   Windows 侧 **AGREE 36 / 假绿 0 / 诬红 3**；Linux 侧 **AGREE 35 / 假绿 0 / 诬红 4**。
//   剩下的诬红全是**响亮**方向且在册：`dir/*` 这一档没修（IG 表格名里写着）、"可能命中直下同名文件"的
//   双星深反向形取响亮侧（本模型不看文件集）、大小写歧义三形按设计响亮（`caseAmbiguous` 的消费点在 G8）。
// ⚠️ 历史（每一格都是当时**真出现过**的假绿形状，别读成"从来没坏过"）：b166r 五种反向写法不认；b167r 取反字符类
//   被转义成 `[\^x]`；b170r 全等比较不认大小写折叠（Windows 默认配置下就能触发）；**b171r** 三仪器复算又抓出两族：
//   ① `dir/**` 之后 `!dir/<直接孩子>` 能 re-include（tracked=1/2）而模型判 IGNORED；② 尾"双星 + 斜杠"的
//   一个字符笔误直下产物照进索引（tracked=2、真提交树里有）而模型把尾斜杠一剥当成 `dir/**`。
//   ⇒ 第一百七十二批按四档重做分派（`self` / `ancestor` / `contents` / `starAbove`，见 `gitRuleHitKind` 与状态机），
//   两族假绿一起收掉；`dir/*` 那一档**没动**（仍是响亮诬红，登记在 IG 表）。
// ⚠️ 上一版这里写的是"25 形 / 分歧 3 / **假绿 0** / 假红 3"。那句在**它自己的范围内**没错（b170r 用 24 形逐字复算过），
//   但那 25 形没入库 ⇒ 读者无法判断自己新写的反向规则在不在范围内，而"假绿 0"读起来像"这条守卫没有已知 holes"。
//   同族还有一条更早的自我误导：§7.185 断言"取折叠只会诬红（响亮）"—— 裁判在 `ignorecase=false` 一侧当场量出
//   反向假绿 ⇒ 现在改成"全等与折叠两趟都跑，不一致就 `caseAmbiguous` ⇒ 不许声称安全"（见上面 `gitSegRe` 那段）。
// 仍未量过的面（写在 IG 表末尾的清单里，别当成已穷举）：`git add -f` 绕过 ignore、heredoc 正文里的 needle、
// 不同行尾下的 ignore 判定、"同名两个大小写文件"在真不区分大小写的文件系统上的行为（这里测的是匹配器，不是 FS）。
// ⚠️ 这一段只能用 `//`：块注释里出现 glob `**/` 就是 `*/`，会把注释**当场终止**（本批自错）。
function gitSegRe (seg, ci) {
  let re = '', i = 0
  while (i < seg.length) {
    const c = seg[i]
    if (c === '\\') { re += '\\' + (seg[i + 1] ?? ''); i += 2; continue }
    if (c === '*') { re += '[^/]*'; i++; continue }
    if (c === '?') { re += '[^/]'; i++; continue }
    if (c === '[') {
      const close = seg.indexOf(']', i + 1)
      if (close < 0) { re += '\\['; i++; continue }
      let cls = seg.slice(i + 1, close)
      // ⚠️ 先**剥**取反标记、再转义剩余内容、最后才把 `^` 拼进类里。评审 b167r 的 B-167-1：原先写的是
      // `if (cls[0] === '!') cls = '^' + cls.slice(1)`，紧接着整串过转义 ⇒ 那个刚生成的 `^` 被写成 `\^`，
      // `[!x]` 的语义从"除 x 外任意字符"翻成"`^` 或 `x`" ⇒ 对 `bindings` 返回 false ⇒ git 已 NOT-ignored
      // （`git add -A` tracked=2）而锚判"仍然忽略" = **假绿**。
      const neg = cls[0] === '!' || cls[0] === '^' ? '^' : ''
      if (neg) cls = cls.slice(1)
      re += '[' + neg + cls.replace(/[^\w./-]/g, (m) => '\\' + m) + ']'
      i = close + 1; continue
    }
    re += c.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'); i++
  }
  // ★ 任务 #19（§7.185 量出、评审 b170r 的 B-170-2 独立复算）：**段名比较的大小写**。git 在
  //   `core.ignorecase=true`（Windows 默认 = 开发者真敲 `git add` 的那一侧）下折叠比较 ⇒ `!SRC-TAURI/BINDINGS/`
  //   真能把 ignore 作废（裁判 `scripts/gitignore-referee.mjs` 实测有产物进索引），逐字比较判"仍然忽略" = **假绿**。
  //   ⚠️ §7.185 写的那句"取折叠 ⇒ 只会诬红（响亮）"是**半错的**，被本仓自己的裁判当场量出来：折叠在 Linux 侧
  //   会把一条**根本不生效的大小写变体正向规则**读成生效 ⇒ 那是**假绿**，不是诬红。⇒ 只取折叠不够，
  //   必须连"这一判是否**只靠折叠**才成立"一起交出去（下面的 `caseAmbiguous`）：守卫不许靠一个自己
  //   读不到的配置（`core.ignorecase`）去声称安全 —— 歧义时一律**响亮**。
  return new RegExp('^' + re + '$', ci ? 'i' : '')
}
const gitSegMatch = (seg, actual, ci) => gitSegRe(seg, ci).test(actual)
/** 返回模式吃掉的**段数**（0 也算命中），不匹配回 null。`a/**` 盖 a 里面的东西；提问拼法带尾斜杠时
 *  连 a 本身一起算（git 对 `a/` + 规则 `a/**` 实测 IGNORED，不带尾斜杠实测 not ⇒ 本锚固定带尾斜杠问）。 */
function gitConsumed (p, a, pi = 0, ai = 0, dirContents = false, ci = true) {
  while (pi < p.length) {
    if (p[pi] === '**') {
      if (pi === p.length - 1) return ai < a.length ? a.length : (dirContents ? a.length : null)
      for (let k = ai; k <= a.length; k++) { const r = gitConsumed(p, a, pi + 1, k, dirContents, ci); if (r !== null) return r }
      return null
    }
    if (ai >= a.length || !gitSegMatch(p[pi], a[ai], ci)) return null
    pi++; ai++
  }
  return ai
}
/** 只回答**目录问法**（本锚两处生产调用与 IG 表全部夹具都固定带尾斜杠问 ⇒ 格数不写死，写死了就是一句会漂的账）。
 *  ⚠️ 评审 b167r 的 M-167-6：原先这里有个 `isDir` 参数和一条靠 `!isDir` 成立的三元支，而**所有**调用点
 *  都传 `true` ⇒ 那条支永不执行 = 没有判据看着的死支。参数与死支一起删掉，"只能问目录"写在签名上。
 *  ⚠️ 任务 #20 由评审 b171r 的探针驱动、本批**已修复**（不再是在册分歧）：目录问法下把命中的规则**分档**，
 *  见 `gitRuleHitKind` —— `dir/**` 只排除内容（负规则可放回），`dir/` 排除目录本身（负规则放不回）。
 *  本函数保留旧布尔口径，只给**文件问法**（本仓无生产调用）与文档化用。 */
function gitRuleHits (bodyRaw, relSegs, dirContents, ci = true) {
  if (/\/\*\*\/+$/.test(bodyRaw)) return false // 尾 `**/`：只匹配"再深一层的目录"，见 gitRuleHitKind
  const body = bodyRaw.endsWith('/') ? bodyRaw.slice(0, -1) : bodyRaw.replace(/\/+$/, '')
  if (!body) return false
  const anchored = body.includes('/') // 不含斜杠 ⇒ 按 basename 匹配任意深度
  const p = body.replace(/^\//, '').split('/')
  if (anchored) return gitConsumed(p, relSegs, 0, 0, dirContents, ci) !== null
  const last = p[p.length - 1]
  return relSegs.some((s) => gitSegMatch(last, s, ci))
}
/** `p` 吃完 `a` 之后还剩几段（null = 吃不完）。只用于"负规则有没有点到目录里的某个**后代**"这一问。 */
function consumesRest (p, a, pi, ai, ci) {
  while (pi < p.length && ai < a.length) {
    if (p[pi] === '**') {
      for (let k = ai; k <= a.length; k++) { const r = consumesRest(p, a, pi + 1, k, ci); if (r !== null) return r }
      return null
    }
    if (!gitSegMatch(p[pi], a[ai], ci)) return null
    pi++; ai++
  }
  return ai === a.length ? p.length - pi : null
}
/** 负规则"点到**直接孩子**"时返回 1（如 `!dir/Alpha.ts`、`!dir/*.ts`、前缀双星形的深反向那类），点到孙辈及以上回 null。
 *  为什么只认直接孩子：git 只在不排除父目录时才允许 re-include —— `dir/**` 把中间的 `sub` 也排除了
 *  ⇒ `!dir/sub/Gamma.ts` 在 git 里**放不回**（裁判实测 tracked=0）；而直接孩子的父目录就是 dir 本身
 *  （`dir/**` 不匹配 dir 自己）⇒ 放得回（`!dir/Alpha.ts` 实测 tracked=1）。只对**锚定**形有意义。
 *  ⚠️ 本模型不看文件集 ⇒ 前缀双星形那种"可能命中直下同名文件"的形取**响亮**一侧（怕某个文件集里
 *  真有直下同名文件）；裁判语料没有直下同名文件，那一行会如实登记成诬红（模型比该文件集严）。 */
function directChildRest (bodyRaw, relSegs, ci) {
  if (/\/\*\*\/+$/.test(bodyRaw)) return null
  const body = bodyRaw.endsWith('/') ? bodyRaw.slice(0, -1) : bodyRaw.replace(/\/+$/, '')
  if (!body || !body.includes('/')) return null
  const rest = consumesRest(body.replace(/^\//, '').split('/'), relSegs, 0, 0, ci)
  return rest === 1 ? 1 : null
}
/** 目录问法下一条规则的命中**档位**（评审 b171r 复算、#20 修复的核心）：
 *  · `self`     = 管到目录本身（`dir/` 这类能消费整条路径的；basename 形也算）⇒ git 不往里看
 *                 ⇒ 后代**不许**被后面的 `!` 放回来；
 *  · `ancestor` = 管的是祖先目录（如 `src-tauri/` 对 `src-tauri/bindings/`）⇒ 与 self 同效；负规则只有
 *                 **重开同一层祖先**才算数（`!src-tauri/` 可以，嵌套里的 `!bindings/` 不行 —— 裁判实测 tracked=0）；
 *  · `contents` = 只排除内容（`dir/**` 这种要靠 dirContents 扩格的）⇒ 后方 `!dir/<后代>` **可以**放回
 *                 （`dir/**` + `!dir/Alpha.ts` 实测 tracked=1 ⇒ 旧模型判 IGNORED 是假绿）；
 *  · 尾 `**` 分两义：前缀把目录吃满（`dir/**`）⇒ `contents`；前缀是祖先（`src-tauri/**`）⇒ `starAbove`
 *    （双星把剩下的段连目录本身一起吃了；负规则形态能把目录和内容一起放回）。
 *  · 尾"双星 + 斜杠"（`dir/**` 末尾多一个斜杠 = 一个字符的笔误）= 只匹配"再深一层的目录"⇒ 直下产物**照进索引**
 *    （三仪器实测 tracked=2、真 commit 树里有产物）⇒ 对"目录被盖住吗"这个问题答**否**（null）。
 *  其余不命中回 null。 */
function gitRuleHitKind (bodyRaw, relSegs, ci) {
  const ss = /\/\*\*\/+$/.exec(bodyRaw)
  if (ss) {
    const prefix = bodyRaw.slice(0, ss.index).replace(/^\//, '')
    const p0 = prefix ? prefix.split('/') : []
    const c0 = gitConsumed(p0, relSegs, 0, 0, false, ci)
    return c0 !== null && c0 === p0.length && relSegs.length > p0.length ? { kind: 'self', consumed: c0 } : null
  }
  const body = bodyRaw.endsWith('/') ? bodyRaw.slice(0, -1) : bodyRaw.replace(/\/+$/, '')
  if (!body) return null
  const p = body.replace(/^\//, '').split('/')
  if (!body.includes('/')) {
    const last = p[p.length - 1]
    const idx = relSegs.findIndex((s) => gitSegMatch(last, s, ci))
    if (idx < 0) return null
    // 不带内部斜杠的规则按 basename 匹配任意深度：命中**最后一段**才是"目录本身"；
    // 命中更靠前的段 = 排除的是祖先目录（`src-tauri/` 对 `src-tauri/bindings/`）⇒ 同样挡住 re-include。
    return idx < relSegs.length - 1 ? { kind: 'ancestor', consumed: idx + 1 } : { kind: 'self', consumed: relSegs.length }
  }
  // 收尾 `**` 的两义（评审 b171r 的 sweep 抓出第二义）：前缀把目录吃满（`dir/**`）= 只排除内容；
  // 前缀是**祖先**（`src-tauri/**`）= 双星把剩下的段连目录本身一起吃掉（starAbove）—— 对负规则来说
  // 它能把"目录本身 + 里面的东西"一起放回（裁判实测 `dir/** + !src-tauri/**` ⇒ 产物可进索引 = 假绿）。
  if (p[p.length - 1] === '**') {
    const prefix = p.slice(0, -1)
    const c = gitConsumed(prefix, relSegs, 0, 0, false, ci)
    if (c !== null && c === prefix.length && c < relSegs.length) return { kind: 'starAbove', consumed: c }
  }
  const full = gitConsumed(p, relSegs, 0, 0, false, ci)
  if (full !== null) return { kind: full === relSegs.length ? 'self' : 'ancestor', consumed: full }
  const ext = gitConsumed(p, relSegs, 0, 0, true, ci)
  return ext !== null ? { kind: 'contents', consumed: relSegs.length } : null
}
/** 单趟判定：`ci` = 段名是否按大小写折叠比较（git 的 `core.ignorecase`）。
 *  目录问法走 `gitRuleHitKind` 的三档状态机（负规则按"重开的是哪一层"决定能不能翻案）；文件问法保留旧布尔口径。 */
function verdictAt (files, path, ci) {
  const isDir = path.endsWith('/')
  let ignored = false, by = null, kind = null, consumed = 0
  for (const f of files) {
    const base = f.prefix ? f.prefix.replace(/\/$/, '').split('/') : []
    const rel = path.replace(/\/+$/, '').split('/')
    let relSegs
    if (base.length === 0) relSegs = rel
    else {
      if (base.length > rel.length || base.some((s, i) => s !== rel[i])) continue
      relSegs = rel.slice(base.length)
    }
    if (!relSegs.length) continue
    f.lines.forEach((raw, idx) => {
      const s = raw.trim()
      if (!s || s.startsWith('#')) return
      const isNeg = s.startsWith('!')
      const body = isNeg ? s.slice(1) : s
      const at = `${f.file}:${idx + 1}:${s}`
      if (!isDir) {
        if (gitRuleHits(body, relSegs, false, ci)) { ignored = !isNeg; by = at }
        return
      }
      const hit = gitRuleHitKind(body, relSegs, ci)
      if (!isNeg) {
        // 正规则里的 starAbove（`src-tauri/**` 这种祖先 + 双星）按"硬挡"记档：目录本身作为条目被排除 ⇒ 后代同样不可 re-include
        if (hit) { ignored = true; kind = hit.kind === 'starAbove' ? 'self' : hit.kind; consumed = hit.consumed; by = at }
        return
      }
      // 负规则：按"重开的是哪一层"分派（git 的"不进去就不许 re-include"）——
      // · starAbove（祖先 + 双星）：双星把目录连内容一起吃了 ⇒ self 与 contents 两档都翻得动；
      // · 重开目录本身：只在当前挡人的正是**目录本身**（self）时成立；
      // · 重开某一层祖先：只在当前挡人的也是**祖先**且深度相同那一层才成立；
      // · 只从内容侧放回（contents 档命中，或负规则点到**直接孩子**）：只在当前挡人的是 contents 档时成立。
      let unblock = false
      if (hit && hit.kind === 'starAbove') unblock = kind === 'self' || kind === 'contents'
      else if (hit && hit.kind === 'self') unblock = kind === 'self'
      else if (hit && hit.kind === 'ancestor') unblock = kind === 'ancestor' && hit.consumed === consumed
      else if ((hit && hit.kind === 'contents') || (!hit && directChildRest(body, relSegs, ci) !== null)) unblock = kind === 'contents'
      if (unblock) { ignored = false; kind = null; consumed = 0; by = at }
    })
  }
  return { ignored, by }
}
/** files = [{file,prefix,lines}]，**浅→深**。返回 {ignored, by, caseAmbiguous}。
 *  ⚠️ 为什么把 `caseAmbiguous` 交出去而不是让模型自己选一种比较语义：本锚整体是**只读文件系统**的
 *  （这是 G6b/G7 能在无 .git 的副本树里变异自证的前提）⇒ 它读不到 `core.ignorecase`，也就没资格声称知道
 *  哪一侧生效。两趟判定（折叠 / 逐字）答案不一致时，`ignored` 取**偏安全**的那一侧（说成没保护 = 诬红、响亮），
 *  并把歧义一起交调用点 ⇒ 守卫永不靠一个自己看不见的配置去报"安全"（评审 b170r 的 B-170-2 / 任务 #19）。 */
function gitIgnoreVerdict (files, path, isDir) {
  const fold = verdictAt(files, path, true)
  const exact = verdictAt(files, path, false)
  const caseAmbiguous = fold.ignored !== exact.ignored
  return { ignored: caseAmbiguous ? false : fold.ignored, by: fold.by ?? exact.by, caseAmbiguous }
}

export { shellSegments, executedNeedles, npmScriptsCalled, gitConsumed, gitIgnoreVerdict }
