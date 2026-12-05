// scripts/doc-line-pointers.test.mjs
// 「文档指向文档的行号坐标」的棘轮（任务 #10；底账与机理见账本 §7.178）。
// 为什么不是"再验一次行存在"：`doc-refs.test.mjs` 过去对行号只断"该行存在且非空白"⇒ 指向 `|------|------|`
// 这种**表格分隔行**照样绿（§7.178 实测；第二百零六批已在源头收紧成"必须含字母/数字/汉字"，
// 但**漂移本身仍不是 doc-refs 能判的**：它只看单行内容，不知道"顶部插行会让整批坐标集体 +1"）。
// 而 wiki 的「修改记录」是**最新在上**的 prepend 表 ⇒
// "行号坐标 + 顶部插行"这个组合**原理上不可校验**：每落地一批，指进表区的行号就集体 +1，没有任何一次
// 改动会让旧锚变红。⇒ 本锚判两件 doc-refs 判不到的事：
//   ① 指进「修改记录」式日期块的行号指针 ⇒ 棘轮（只减不增，基线 0）；
//   ② 日期式引用 `wiki/NN 修改记录 · YYYY-MM-DD「首句片段」` ⇒ 文件 / 该日期行 / 片段三者必须都在
//      （这才是要替代行号的形态：内容寻址，插多少行都不会漂）。
// 三种书写形态各自必须有夹具（§7.178 连错三次的原因都在这里：`\\w` 不含中日韩 ⇒ 最大那条不可见；
// 只认带扩展名全路径 ⇒ 账本最爱用的 `wiki/12:105` 简写一条不进面；要求以已知根目录开头 ⇒ 差 6 倍）。
//
// ═══ 批 261（2026-10-23）：本门禁连着两次「失明」，本条记的是两次改刀 ═══
//
// 【一】语料层：T2/T3 曾经**在断言之前就崩**（不是"变严"也不是"变绿"，是整段失明）
//   语料 = `git ls-files *.md`（2461 份），其中 1179 份在用户工作树里已被删除（`.qoder/skills` 928 +
//   `.qoder/repowiki` 251 ⇒ 全是 `.qoder/`）⇒ `readFileSync` 直接 ENOENT，T2 与 T3 连断言都没走到。
//   后果 = 「wiki 引用禁写行号指针」这条纪律**只能靠自律**，而本项目的 wiki 同步义务恰恰依赖它（批 260 在册）。
//   改前原文（逐字，`node --test scripts/doc-line-pointers.test.mjs`，2026-10-23）：
//     ✔ T0 … ✔ T1 … ✖ T2 … ✖ T3 … ℹ tests 4 / pass 2 / fail 2
//     ✖ T2 棘轮：指进 prepend 式表区的行号指针只许减（基线见注释）；语料非空哨兵 (69.0209ms)
//         Error: ENOENT: no such file or directory, open '<WORKSPACE>\.qoder\repowiki\
//         knowledge\zh\Tauri 2 + Vite 多语言构建与类型绑定流水线\Tauri 2 + Vite 多语言构建与类型绑定流水线.md'
//             at readFileSync (node:fs:441:20)
//             at tablesOf (file:///<WORKSPACE>/scripts/doc-line-pointers.test.mjs:77:27)
//             at file:///<WORKSPACE>/scripts/doc-line-pointers.test.mjs:83:38
//             at Array.filter (<anonymous>)
//             at tableTargets (file:///<WORKSPACE>/scripts/doc-line-pointers.test.mjs:83:24)
//             at TestContext.<anonymous> (…:136:19)      ← T2
//     ✖ T3 … 同一条栈（…/tableTargets → …:157:19）⇒ 同一个 ENOENT
//   ⇒ 现在：**跳过缺失 + 计数 + 分母守卫**（T4 与 T2 的面哨兵）。跳过量进断言文案（T4 的 `state`），
//     缺到"整类消失"就红；**读不动（非 ENOENT）一律抛出**——读不动的文件对判据等于"干净"，不许混进"缺失"。
//   ⚠️ 同日晚些时候（整理 git 的收口提交）：这批 `.qoder/` 快照**随索引一起删掉了**（`.gitignore` 收口），
//     语料回到 tracked=1298 / 可读=1298 / 缺失=0 ⇒ 跳过分支今天没有实例。**机制保留**（下次谁的工作树再少文件，
//     门禁照样不崩、并把缺量喊出来），但别把"今天 0 缺失"当"永远不会发生"。
//
// 【二】表区层：`wiki/fn/07` 那张 30 行「修改记录」表**整表不被认**
//   旧戒尺只认"数据行日期自上而下单调不增"的表。`wiki/fn/07` 的 `:143` 是 2026-09-22、`:144` 是 2026-09-15、
//   后面的行又回到 2026-09-22 ⇒ 单调性一破，**整表作废**（改前读数：该页只认出 `:8-13` 那张 4 行小表，
//   123–154 那 30 行、以及空行打断的 156–159 那 4 行**全在面外**）⇒ 指进去的行号既没人管也照样漂。
//   改后读数：该页认出 `:8-13`（表）+ `:123-154`（表）+ `:156-159`（日期行块），三块都在面内。
//   顺带量出旧戒尺**不是只漏了 `wiki/fn/07` 一张**：旧口径全仓只认 **27 张**表（其中 4 张真 prepend 表被
//   "日期逆序"整表放走 —— `wiki/fn/07`、`wiki/04`、`wiki/10`、`wiki/fn/01`）；新口径认 **34 张表 + 6 个日期行块**
//   （25 个文件、目标索引键 34 个），其中 3 张升序表被标 `prepend:false` 但**照样进面**。
//   ⇒ 判据不再是"日期单调"，而是**形状**：只要它是「修改记录」式日期块（日期表，或连续以 `| 日期 |` 开头的
//     表行块），指进去的行号就归本锚管。`prepend` 标记（首行日期是不是全块最大）只进诊断，**不再当"纳不纳入"的开关**。
//     ⚠️ 这就是"不许假装通过"：不能因为一张表长得不规范就把它整块移出面外（那是 fail-open），
//     正确做法是**照样纳入**，并让它在 `DOC_LINE_DUMP` 诊断里带上 `prepend:false` 的标记。
//
// 语料面（2026-10-23 收口后实测。复算：`node -e "…git ls-files -z '*.md'…"`，命令见 T4 的 CORPUS 注释）：
//   tracked 1298 ｜ 可读 1298 ｜ 缺失 0 ｜ `wiki/` 29/29、`wiki/fn/` 14/14、
//   `docs/` 230/230 ⇒ 三类都在，缺口为 0（`.qoder/` 的 1179 份已出索引，见【一】末尾那句）。
//
// 【三】本门禁的**管辖面**（防"以为它管了"的误读）
//   只管「**指进 `.md` 日期块**的行号指针」。`buildCorpus` 只收 `*.md`（语料 = `git ls-files '*.md'`）⇒
//   **指进 `.ts` / `.rs` / `.vue` 的行号指针不在本面内**（`useStarMap.ts:1272` 这类源码指针今天没有任何门禁管）。
//   别以为修活这条门禁就把源码行号指针也管住了 —— 那是另一把尺子。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, existsSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { join, resolve } from 'node:path'

const ROOT = process.env.DOC_LINE_ROOT || resolve(import.meta.dirname, '..')

/** 采集排除表：**每一条都必须带"管辖面理由"**，且条目数与理由是硬的（T4 对账）。
 *  为什么不是裸字符串数组：裸数组随手加一条就把一份文档移出面外，而"这些文件凭什么离面"没人写 ——
 *  `docs/rules/node-gate-scripts.md` 的「豁免表对账」就是防这一格（真仓密钥门禁 N5 被这么绕过一次）。 */
const SKIP_PREFIX = [
  { prefix: 'src-tauri/vendor/', why: '第三方 vendored 依赖源码，不是本仓自己写的文档' },
  { prefix: 'node_modules/', why: 'npm 安装产物，不是本仓文档' },
  { prefix: 'dist/', why: '前端构建产物（vite build 输出），不是本仓文档' },
  { prefix: 'src-tauri/bindings/', why: 'ts-rs 生成的类型绑定产物，不是手写文档' },
]

/** 一个"路径 + :行号"引用。形如 `a/b.md:12`、`wiki/12-构建运行与测试.md:103`、`keyring.rs:510`、`wiki/09:104`。
 *  路径段允许中日韩（\\p{Script=Han}）—— 本仓 wiki 文件名就是中文，不含它就整条看不见（§7.178 自错①）。 */
const PTR_RE = /((?:[\w.\-\p{Script=Han}]+\/)*[\w.\-\p{Script=Han}]+\.(?:md|rs|ts|vue|mjs|sql|css|html|py|ps1)|wiki\/\d{2}):(\d{1,5})(?:-(\d{1,5}))?/gu
/** 日期式引用（要替代行号的那种形态）。 */
const DATE_REF_RE = /(wiki\/\d{2})\s*修改记录\s*·\s*(20\d\d-\d\d-\d\d)「([^」]+)」/g

/** 一行的"路径 + :行号"引用（纯函数，不碰文件系统）。 */
export function linePointers (text) {
  const out = []
  for (const m of text.matchAll(PTR_RE)) out.push({ raw: m[0], path: m[1], line: Number(m[2]) })
  return out
}

const DATE_ROW_RE = /^\|\s*(20\d\d-\d\d-\d\d)\s*\|/
const DATE_TABLE_HEAD_RE = /^\|\s*日期\s*\|/
const TABLE_SEP_RE = /^\|\s*[-:| ]+\|/

/** 行号会漂的区域 = 「修改记录」式日期块。**两种形状都收**（判据是形状，不是日期顺序）：
 *  ① `kind:'table'` —— 表头首格是「日期」的 markdown 表；表体到**空行**为止
 *     （续行不以 `|` 开头也算表体：真仓 `wiki/12` 就是折行写的；截至批 180 那张表实为 103–218 行，
 *      坏尺子只认到 103–110 ⇒ 指进 111..218 的坐标全部躲过棘轮 = **锚自己的 fail-open**，被自己的牙检抓出）。
 *  ② `kind:'run'` —— 连续以 `| YYYY-MM-DD |` 开头的表行块（不看表头）。它盖住两种真仓会出现的形状：
 *     · 被空行打断的孤块（`wiki/fn/07` 的 `:156-159`、`wiki/fn/09` 的 `:31-39`…）；
 *     · 表头首格写的是别的字、但行是日期的修改记录表（`wiki/fn/10`、`wiki/fn/11`）。
 *  `prepend`（首行日期 == 全块最大）只进诊断：旧版拿"日期单调不增"当纳入开关，把 `wiki/fn/07` 那张 30 行表
 *  与另外 3 张真 prepend 表**整表**放走了 ⇒ 那个开关是 fail-open，已废。 */
export function driftRegions (lines) {
  const tables = []
  for (let i = 0; i < lines.length; i++) {
    if (!DATE_TABLE_HEAD_RE.test(lines[i])) continue
    if (!TABLE_SEP_RE.test(lines[i + 1] ?? '')) continue
    let j = i + 2, rows = 0, first = null, max = null
    for (; j < lines.length && lines[j].trim() !== ''; j++) {
      const m = DATE_ROW_RE.exec(lines[j])
      if (!m) continue                       // 续行：属于这张表，但不带日期 ⇒ 不断表、也不参与 prepend 判定
      rows++
      if (first === null) first = m[1]
      if (max === null || m[1] > max) max = m[1]
    }
    if (rows) tables.push({ start: i + 1, end: j, rows, kind: 'table', prepend: first === max })
  }
  const runs = []
  for (let i = 0; i < lines.length; i++) {
    if (!DATE_ROW_RE.test(lines[i])) continue
    let j = i, first = DATE_ROW_RE.exec(lines[i])[1], max = first
    while (j + 1 < lines.length && DATE_ROW_RE.test(lines[j + 1])) {
      j++
      const d = DATE_ROW_RE.exec(lines[j])[1]
      if (d > max) max = d
    }
    const start = i + 1, end = j + 1
    // 已经是某张表的表体 ⇒ 不重复记（表区已经把续行也包进来了）
    if (!tables.some((t) => start >= t.start && end <= t.end)) runs.push({ start, end, rows: j - i + 1, kind: 'run', prepend: first === max })
    i = j
  }
  return [...tables, ...runs]
}

/** 语料面的分母守卫（数字全部是 2026-10-23 批 261 实测，**零余量下限**：面只会长大）。
 *  复算命令（本仓根目录跑）：
 *    node -e "const{execFileSync}=require('child_process');const{existsSync}=require('fs');
 *      const S=['src-tauri/vendor/','node_modules/','dist/','src-tauri/bindings/'];
 *      const a=execFileSync('git',['ls-files','-z','*.md'],{encoding:'utf8'}).split('\0').filter(Boolean)
 *        .filter(f=>!S.some(p=>f.startsWith(p)));
 *      console.log(a.length, a.filter(f=>existsSync(f)).length)"
 *  为什么这三条是三个数而不是一条：总条数下限抓不到**整类缺席**（真仓踩过：分隔符写成 `path.sep` ⇒
 *  `startsWith('src-tauri\\')` 恒假、172 个 `.rs` 一个都没扫，而读数变成"scanned=370 / 命中 0"，比修复后更像安全）。
 *  ⚠️ 面长大（新加 .md）时把 `tracked`/`present`/对应类**顺手抬上去**——抬数字是例行动作，
 *     "这些文件凭什么离面"才是要人写的判断。 */
const CORPUS = {
  tracked: 342,           // git ls-files '*.md' 排除 SKIP_PREFIX 后（2026-11-26：.skill/ 的 956 份出索引，1298 → 342；2026-10-23：.qoder 的 1179 份出索引）
  present: 342,           // 其中在盘可读
  missingRatioMax: 0.05,  // 实测 0（收口后）；留 5% 余量给零散缺失，整类消失由 ⑤/④ 抓
  presentByPrefix: { 'wiki/': 29, 'wiki/fn/': 14, 'docs/': 230 },
}

/** 「缺口在盘的哪一类」——**按管辖面记，不按"用户删过"记**。
 *  2026-10-23 收口后这里**是空表**：唯一那条 `.qoder/` 缺口已随索引里的 1179 份一起消失（见 .gitignore）。
 *  表留着是因为 ⑤ 的判据还要用它 —— 下次哪个目录整类少文件，先问"它在不在管辖面内"，
 *  而不是顺手把那个目录加进这张表（`docs/rules/node-gate-scripts.md` 的「豁免表对账」正是防这一格）。
 *  条目数同样被 T4 的棘轮钉住：新增一条必须改断言 + 人工复核。 */
const MISSING_SCOPE = []

let _md = null
function mdFiles () {
  if (_md) return _md
  _md = execFileSync('git', ['ls-files', '-z', '*.md'], { cwd: ROOT, encoding: 'utf8' }).split('\0')
    .filter(Boolean).filter((f) => !SKIP_PREFIX.some((p) => f.startsWith(p.prefix)))
  return _md
}

/** 把「路径 → 文本」编成判据要的两张表（区域 + 目标索引）。T2 喂真语料，T5 喂合成语料——
 *  **同一把尺子**，不是两份实现（守 `docs/rules/node-gate-scripts.md` 那条"别让判据有两份真相"）。 */
function buildCorpus (texts) {
  const regions = new Map()
  for (const [f, text] of texts) regions.set(f, driftRegions(text.split(/\r?\n/)))
  const byName = new Map()
  for (const [f, rs] of regions) {
    if (!rs.length) continue
    const base = f.split('/').pop()
    byName.set(base, [...(byName.get(base) || []), f])
    const w = /^wiki\/(\d{2})-/.exec(f)
    if (w) byName.set('wiki/' + w[1], [f])          // 简写 `wiki/12` 的显式映射
  }
  return { texts, regions, byName }
}

let _corpus = null
/** 真语料：缺失（ENOENT）跳过并计数；**别的读错误一律抛**（读不动 ≠ 缺失）。 */
function corpus () {
  if (_corpus) return _corpus
  const tracked = mdFiles()
  const texts = new Map()
  const missing = []
  for (const f of tracked) {
    let text
    try {
      text = readFileSync(join(ROOT, f), 'utf8')
    } catch (e) {
      if (e.code !== 'ENOENT') throw e
      missing.push(f)
      continue
    }
    texts.set(f, text)
  }
  _corpus = { ...buildCorpus(texts), tracked, missing }
  return _corpus
}

/** 判据本体：扫描一份语料里所有"指进日期块"的行号指针。 */
export function scanHits (c) {
  const hits = []
  for (const [f, text] of c.texts) {
    text.split(/\r?\n/).forEach((line, i) => {
      for (const p of linePointers(line)) {
        const cand = c.byName.get(p.path) || c.byName.get(p.path.split('/').pop()) || []
        for (const t of cand) if (c.regions.get(t).some((r) => p.line >= r.start && p.line <= r.end)) hits.push(`${f}:${i + 1} → ${p.raw}`)
      }
    })
  }
  return hits
}

test('T0 采集自检：三种书写形态各抓得到；分离写法/时刻/端口不算；日期块识别覆盖真仓四种形状', () => {
  const bad = []
  const POS = [
    ['wiki/12-构建运行与测试.md:103', 'wiki/12-构建运行与测试.md', 103],   // 含中日韩的全名
    ['wiki/12:105', 'wiki/12', 105],                                      // 账本最爱的简写
    ['src-tauri/src/keyring.rs:510', 'src-tauri/src/keyring.rs', 510],     // ASCII 代码全名
    ['architecture-review.md:2016', 'architecture-review.md', 2016],      // 同目录裸文件名
  ]
  for (const [src, path, line] of POS) {
    const got = linePointers(src)[0]
    if (!got || got.path !== path || got.line !== line) bad.push(`正例没抓到 ${src}（实得 ${JSON.stringify(got ?? null)}）`)
  }
  // 反例：不是"路径 + 行号"的东西不许进面（端口、时刻、把坐标与路径分开写的散文）
  for (const src of ['http://127.0.0.1:8080/x', '会议 14:30 开始', '`wiki/12` 的 `:105` 那行', '版本号 2:100']) {
    const got = linePointers(src)
    if (got.length) bad.push(`反例被误判成指针 ${JSON.stringify(src)} ⇒ ${JSON.stringify(got)}`)
  }
  const inRange = (ranges, ln) => ranges.some((r) => ln >= r.start && ln <= r.end)

  // ① 规矩的 prepend 表：表体到空行为止，分隔行在表区内（doc-refs 在这里给绿，本锚必须判"在我不认可的区域里"）
  const t1 = driftRegions(['| 日期 | 变更 |', '|------|------|', '| 2026-09-26 | 新 |', '| 2026-09-25 | 旧 |', '', '正文'])
  if (t1.length !== 1 || t1[0].start !== 1 || t1[0].end !== 4) bad.push(`表区识别错（实得 ${JSON.stringify(t1)}）`)
  if (!inRange(t1, 2)) bad.push('指向表格分隔行没被判进表区 ⇒ 就是 doc-refs 那条假绿')
  if (inRange(t1, 6)) bad.push('表区外的行被判成表区（正文不许算）')
  if (t1[0] && t1[0].prepend !== true) bad.push('规矩的 prepend 表没被标成 prepend')

  // ② `wiki/fn/07` 的真形状：日期**不单调**（2026-09-22 / 2026-09-15 / 2026-09-22）⇒ 旧尺子整表作废，
  //    本锚必须照样认全 3 行（这是本批要修的那个洞，夹具就是那张表的骨架）
  const t2 = driftRegions(['| 日期 | 说明 |', '|------|------|', '| 2026-09-22 | 甲 |', '| 2026-09-15 | 乙 |', '| 2026-09-22 | 丙 |', '', '正文'])
  if (t2.length !== 1 || t2[0].rows !== 3 || t2[0].end !== 5) bad.push(`日期逆序的表必须照样认（实得 ${JSON.stringify(t2)}）`)
  if (!inRange(t2, 4)) bad.push('指进日期逆序表的中段没被判进表区 ⇒ 就是批 261 之前那个 fail-open')

  // ②b 升序表（首行是最旧的那天）：`wiki/fn/04`、`wiki/fn/14`、`docs/memory索引功能残存评估` 是这一形。
  //     它**照样进面**（行号一样会漂），只是诊断里标 `prepend:false` —— "不假装它是 prepend" 而不是 "放它出去"。
  const t2b = driftRegions(['| 日期 | 变更 |', '|------|------|', '| 2026-09-06 | 甲 |', '| 2026-09-23 | 乙 |', ''])
  if (t2b.length !== 1 || !inRange(t2b, 3)) bad.push(`升序日期表必须照样进面（实得 ${JSON.stringify(t2b)}）`)
  if (t2b[0] && t2b[0].prepend !== false) bad.push('升序表必须标 prepend:false（诊断要看得见，不许假装它是 prepend）')

  // ③ 被空行打断的孤块（无表头）：`wiki/fn/07:156-159` 的形状
  const t3 = driftRegions(['正文', '', '| 2026-09-07 | 甲 |', '| 2026-09-06 | 乙 |', '', '正文'])
  if (t3.length !== 1 || t3[0].kind !== 'run' || t3[0].start !== 3 || t3[0].end !== 4) bad.push(`日期行块没认出来（实得 ${JSON.stringify(t3)}）`)

  // ④ 表头首格不是「日期」、但行是日期（`wiki/fn/10`、`wiki/fn/11` 的形状）
  const t4 = driftRegions(['| 批次 | 说明 |', '|---|---|', '| 2026-10-22 | 甲 |'])
  if (t4.length !== 1 || t4[0].kind !== 'run' || t4[0].start !== 3) bad.push(`表头换了字的修改记录表没认出来（实得 ${JSON.stringify(t4)}）`)

  // ⑤ 不是日期表 ⇒ 不许进面（否则"函数表"里的坐标也会被误伤）
  const t5 = driftRegions(['| 函数 | 作用 |', '|------|------|', '| `f()` | 甲 |'])
  if (t5.length !== 0) bad.push(`非日期表被认成日期块（实得 ${JSON.stringify(t5)}）`)

  assert.deepEqual(bad, [], bad.join('\n'))
})

test('T1 漂移牙齿：插一行就让"行号式"指错，而"日期式"照样命中（同一张表、同一份夹具）', () => {
  const head = ['| 日期 | 变更 |', '|------|------|']
  const old = [...head, '| 2026-09-26 | 甲 |', '| 2026-09-25 | 乙 |']
  // 行号式：作者核对后写下「见第 3 行（甲）」
  if (old[2] !== '| 2026-09-26 | 甲 |') throw new Error('夹具坏了：起始行号就不对')
  const after = [...head, '| 2026-09-27 | 丙 |', ...old.slice(2)]      // 顶部插一行
  const drifted = after[2] !== '| 2026-09-26 | 甲 |'
  assert.ok(drifted, '插一行后第 3 行居然没变 ⇒ 本夹具没量到漂移，这条判据是空的')
  // 日期式：同一句话写成 `· 2026-09-26「甲」` ⇒ 不依赖行号
  const stillOk = after.some((l) => /^\|\s*2026-09-26\s*\|/.test(l) && l.includes('甲'))
  assert.ok(stillOk, '日期式引用在插行后失效 ⇒ 修法本身不成立')
})

test('T2 棘轮：指进「修改记录」式日期块的行号指针只许减（基线 0）；语料非空哨兵', () => {
  const c = corpus()
  // 面哨兵（局部；语料层的完整分母守卫在 T4）：这两个数塌了，"0 处"就是假的
  // 下限 = CORPUS.present（2026-11-26 .skill/ 出索引后从 1282 改为跟它同源，不再有第二份数字）
  assert.ok(c.texts.size >= CORPUS.present, `只读到 ${c.texts.size} 份可读 .md（基线 ${CORPUS.present}）⇒ 语料塌了，"0 处"会是假的（见 T4）`)
  assert.ok(c.byName.size >= 34, `只识别到 ${c.byName.size} 个带日期块的目标（基线 34）⇒ 日期块检测塌了，棘轮会在空面上恒真`)
  const hits = scanHits(c)
  // 基线 = **0**（零余量）。任务 #10 把 §7.178 底账里的 7 处活指针逐条处理完：5 处改成日期式
  // `wiki/NN 修改记录 · 日期「首句」`（见 T3），2 处的原句今天在全 wiki **0 命中** ⇒ 诚实写成"0 命中 + 指向 §7.178"；
  // 另外 §7.178 自己那行"报死坐标"的测量文字改成分离写法（`wiki/09` 的 `:104`）⇒ 面归零。
  // ⇒ 能单独变红的那一次改动 = 任何人在 `.md` 里新写一条指进日期块（prepend 表 / 日期行块）的行号坐标。
  // ⚠️ 批 261 把面**扩大**了（27 张表 → 34 张表 + 6 个日期行块，含 `wiki/fn/07` 那 30 行）：扩大后复算仍是 0，
  //    ⇒ 这次扩大没有把别人的活指针一次性烧掉，也没有为了变绿把基线抬高。
  assert.ok(hits.length === 0, `指进日期块的行号指针 ${hits.length} 处（基线 0）⇒ 改成日期式引用（或按 §7.178 的分离写法把坐标与路径拆开）：\n${hits.join('\n')}`)
  if (process.env.DOC_LINE_DUMP) {
    const regions = [...c.regions.entries()].filter(([, r]) => r.length).map(([f, r]) => `${f} → ${r.map((x) => `${x.kind}:${x.start}-${x.end}${x.prepend ? '' : '(prepend:false)'}`).join(', ')}`)
    console.error(`日期块 ${regions.length} 个文件（目标索引键 ${c.byName.size} 个）/ 行号指针 ${hits.length} 处:\n` + regions.join('\n'))
  }
})

test('T3 日期式引用必须真能解析（文件 / 该日期行 / 片段三者都在），且这形态确实在被使用', () => {
  const c = corpus()
  const bad = [], checked = [], goneTarget = []
  const missingSet = new Set(c.missing)
  /** 某简写/路径的**目标文件其实还在盘上但读不到**（被删）⇒ 这是"面变了"，不是"引用写错"。两者必须分开报：
   *  否则一个人在 `docs/` 里删掉一份文档、另一个人引用了它，报错会指向"引用写错了"，把方向指反。 */
  const targetGone = (p) => missingSet.has(p) || c.tracked.some((t) => !c.texts.has(t) && (t === p || t.startsWith(p + '-')))
  for (const [f, text] of c.texts) {
    for (const m of text.matchAll(DATE_REF_RE)) {
      const [, short, date, snippet] = m
      checked.push(`${f} → ${short} ${date}`)
      const target = (c.byName.get(short) || [null])[0]
      if (!target) {
        if (targetGone(short)) { goneTarget.push(`${f} → ${short}（目标文件不在盘上）`); continue }
        bad.push(`解析不到 ${short}（${f}；它没有日期块或文件名对不上）`)
        continue
      }
      // 同一天可以有**多行**（一天落几批是真的），所以取该日期的全部表行，要求片段至少命中其中一行。
      const rows = c.texts.get(target).split(/\r?\n/).filter((l) => new RegExp('^\\|\\s*' + date + '\\s*\\|').test(l))
      if (!rows.length) { bad.push(`${target} 里没有以 ${date} 开头的表行（${f} 引的「${snippet.slice(0, 18)}…」）`); continue }
      if (!rows.some((l) => l.includes(snippet))) bad.push(`${target} 的 ${date} 行（共 ${rows.length} 行）都不含片段「${snippet.slice(0, 18)}…」⇒ 内容寻址失败`)
    }
  }
  const tag = `（本次：日期式引用 ${checked.length} 条 / 目标文件缺失跳过 ${goneTarget.length} 条 / 违例 ${bad.length} 条）`
  // 下限 11 是**采集塌方哨兵**，不是棘轮：2026-10-23 批 261 实测 **11** 条（批 260 时是 6 条，
  // 那之后各批的 wiki 同步又落了几条）。零余量：这一形态不会因无害原因变少（只会越写越多）。
  // ⚠️ 别把这条读成"删一条日期式引用就会红"：删到还剩 11 条时它照样绿。**本条真正的牙在 bad**
  // —— 每一条已写下的日期式引用必须文件 / 日期行 / 片段三者都对上（改错日期、换掉片段、被引用的表行被重写 ⇒ 红）。
  assert.ok(checked.length >= 11, `只抓到 ${checked.length} 条日期式引用（2026-10-23 实测 11）⇒ 采集或形态变了，别把空面当安全${tag}`)
  // **跳过数必须可见、且不许跨出管辖面**：T3 的语义是"引用必须落到存在的 文件+行+片段"，
  // 所以"因目标文件不在盘上而跳过"这一格必须自己响 —— 否则 `wiki/` 里少一份就会被 T3 当"缺失"静默忽略。
  const strayGone = goneTarget.filter((x) => !MISSING_SCOPE.some((s) => x.includes(s.prefix)))
  assert.deepEqual(strayGone, [], `T3: ${goneTarget.length} 条日期式引用的**目标文件不在盘上**，且不在已记账的缺口类（${MISSING_SCOPE.map((s) => s.prefix).join(' ')}）里 ⇒ 别的目录少文件 = 面变了，要人看${tag}：\n${strayGone.join('\n')}`)
  assert.deepEqual(bad, [], bad.join('\n') + '\n' + tag)
  if (process.env.DOC_LINE_DUMP) console.error(`T3 ${tag}`)
})

test('T4 语料面守卫：缺失语料跳过并计数（不许静默归零）；缺到"整类消失"或比例异常必须红', () => {
  const c = corpus()
  const present = c.texts.size
  const ratio = c.missing.length / c.tracked.length
  const state = `语料 tracked=${c.tracked.length} 可读=${present} 缺失=${c.missing.length}（${(ratio * 100).toFixed(2)}%）`
  if (process.env.DOC_LINE_DUMP) console.error(state + '\n缺失前缀：' + JSON.stringify([...new Set(c.missing.map((f) => f.split('/').slice(0, 2).join('/')))]))
  // ① 采集面（只增）：`git ls-files` 塌了（空格/约定变了）时，后面每条判据都会在空面上恒真
  assert.ok(c.tracked.length >= CORPUS.tracked, `${state} ⇒ tracked < ${CORPUS.tracked}（零余量下限）：git ls-files 采集面变小了（复算命令见 CORPUS 注释）`)
  // ② 可读面（只增）：少一份就红 —— 这条才是"跳过"能被信任的分母
  assert.ok(present >= CORPUS.present, `${state} ⇒ 可读面 < ${CORPUS.present}（零余量下限）：有 .md 从工作树消失，跳过名单变长，门禁的面跟着缩小；若这次删除是有意的，改 CORPUS.present 并写明理由`)
  // ③ 缺失比例（只增反方向）：卡住"整棵树没了还自称绿"这一格
  assert.ok(ratio <= CORPUS.missingRatioMax, `${state} ⇒ 缺失比例 > ${CORPUS.missingRatioMax}（实测基线 47.91%）⇒ 要么工作树被大面积删了，要么采集谓词坏了`)
  // ④ 按类（总条数下限抓不到整类缺席）：门禁真正管的三类必须一份不缺
  const thin = Object.entries(CORPUS.presentByPrefix)
    .map(([p, n]) => [p, n, [...c.texts.keys()].filter((f) => f.startsWith(p)).length])
    .filter(([, n, got]) => got < n)
    .map(([p, n, got]) => `${p} 可读 ${got} < 下限 ${n}`)
  assert.deepEqual(thin, [], `${state} ⇒ 整类缺席：${thin.join('；')}`)
  // ⑤ 缺失必须落在已记账的缺口类里：别的目录少文件 = 面变了，要人看
  const stray = c.missing.filter((f) => !MISSING_SCOPE.some((s) => f.startsWith(s.prefix)))
  assert.deepEqual(stray, [], `${state} ⇒ 这些文件不在了，但不在已记账的缺口类（${MISSING_SCOPE.map((s) => s.prefix).join(' ')}）里 ⇒ **别的目录少文件 = 面变了，要人看**（不是"顺手把那个目录也加进表"）：\n${stray.slice(0, 10).join('\n')}`)
  // ⑥ **豁免/排除表自己的棘轮**（reviewer 批 261 要求）：两张表都必须是"带理由的条目"而不是裸字符串数组，
  //    条目数钉死 ⇒ 想加一条得同时改断言（并过人工复核）。更要紧的是第 ⑦ 条：**管辖面不许进排除表**。
  assert.equal(SKIP_PREFIX.length, 4, `采集排除表变成 ${SKIP_PREFIX.length} 条（基线 4）⇒ 有人动过面。加一条之前先问："这些文件凭什么离面？"；改断言要留理由`)
  assert.equal(MISSING_SCOPE.length, 0, `缺口记账表变成 ${MISSING_SCOPE.length} 条（基线 0）⇒ 同上，别把"某个目录最近少了几份"升级成"那个目录不属于管辖面"；2026-10-23 收口后唯一那条 .qoder/ 已随索引删除一并退场`)
  const noReason = [...SKIP_PREFIX, ...MISSING_SCOPE].filter((e) => !e.why || e.why.length < 8).map((e) => e.prefix)
  assert.deepEqual(noReason, [], `这些排除/缺口条目没有"管辖面理由"（或理由短到等于没写）⇒ 豁免表不许是裸清单：${noReason.join(', ')}`)
  // ⑦ **管辖面（wiki/ 与 docs/）不许出现在任何排除/缺口表里**：这条是本门禁的"防放水"底线 ——
  //    一旦有人把 docs/ 或 wiki/ 加进去，整本门禁就会在"面变小"的情况下继续报绿，而且没人看得见。
  const outOfScope = [...SKIP_PREFIX, ...MISSING_SCOPE].filter((e) => /^(wiki\/|docs\/)/.test(e.prefix)).map((e) => e.prefix)
  assert.deepEqual(outOfScope, [], `管辖面被写进了排除表（${outOfScope.join(', ')}）⇒ 门禁会把"自己的面被摘掉"当成正常状态，这比没有门禁更坏`)
})

test('T5 判据自检：同一把尺子喂一条假行号指针必须红；干净语料必须不红（牙与不诬红各一格）', () => {
  // ① 干净语料 ⇒ 0（防"永远红"的判据冒充牙，也防表区把正文算进去）
  assert.deepEqual(scanHits(buildCorpus(new Map([['wiki/09-x.md', '正文\n']]))), [], '干净语料居然有命中 ⇒ 尺子在诬红')
  // ② `wiki/fn/07` 那张表的真形状（日期逆序）+ 一条指进它的假指针 ⇒ 必须命中
  const bad = buildCorpus(new Map([
    ['wiki/fn/07-x.md', '| 日期 | 说明 |\n|------|------|\n| 2026-09-22 | 甲 |\n| 2026-09-15 | 乙 |\n| 2026-09-22 | 丙 |\n'],
    ['docs/a.md', '见 wiki/fn/07-x.md:3 那行\n'],
  ]))
  const hits = scanHits(bad)
  assert.deepEqual(hits, ['docs/a.md:1 → wiki/fn/07-x.md:3'], `假行号指针没被抓到（实得 ${JSON.stringify(hits)}）⇒ 本门禁又会失明`)
  // ③ 表区外的行不许被算进面（同一份语料，指到空行之后）
  const outside = buildCorpus(new Map([
    ['wiki/fn/07-x.md', '| 日期 | 说明 |\n|------|------|\n| 2026-09-22 | 甲 |\n\n正文\n'],
    ['docs/a.md', '见 wiki/fn/07-x.md:5 那行\n'],
  ]))
  assert.deepEqual(scanHits(outside), [], '表区外的行被算进了面 ⇒ 会导致无关文档被诬红')
  // ④ 日期行块（无表头）与"表头换了字"两种真仓形状，也要能抓
  const runShaped = buildCorpus(new Map([
    ['wiki/fn/10-x.md', '| 批次 | 说明 |\n|---|---|\n| 2026-10-22 | 甲 |\n'],
    ['docs/a.md', '见 wiki/fn/10-x.md:3\n'],
  ]))
  assert.deepEqual(scanHits(runShaped), ['docs/a.md:1 → wiki/fn/10-x.md:3'], '日期行块形状的假指针没被抓到')

  // ⑤ **真语料**：直接读仓库里 `wiki/fn/07` 的**未修改**内容（本门禁对 wiki 零写入），
  //    按**内容寻址**定位那张"日期逆序"表里 2026-09-15 那一行（批 261 之前整张表在面外），
  //    再往合成文档里放一条指进该行的假指针 ⇒ 必须命中。这条证明的是"新尺子对**旧漏区**生效"，
  //    不只对合成夹具生效。⚠️ 行号用内容算出来，不写死 ⇒ 那张表再插行也不影响本夹具。
  const F07 = 'wiki/fn/07-前端-composables-views.md'
  if (existsSync(join(ROOT, F07))) {
    const f07Lines = readFileSync(join(ROOT, F07), 'utf8').split(/\r?\n/)
    const rowIdx = f07Lines.findIndex((l) => /^\|\s*2026-09-15\s*\|/.test(l))     // 0 基
    assert.ok(rowIdx >= 0, `${F07} 里找不到「2026-09-15」那一行 ⇒ 本夹具的前提没了（该页被重写？）⇒ 请连带更新本锚与纪要，别静默删掉这一格`)
    const hl = rowIdx + 1
    const owner = driftRegions(f07Lines).find((r) => hl >= r.start && hl <= r.end)
    assert.ok(owner, `${F07} 的第 ${hl} 行（2026-09-15 那行）不在任何日期块内 ⇒ 旧漏区又变成面外了（批 261 修的就是这一格）`)
    // 旧尺子为什么会漏：它要求日期单调不增，而这张表里有逆序对 ⇒ 整表被废。这条断言把"旧漏区"这个前提钉在明处。
    const dates = f07Lines.slice(owner.start - 1, owner.end).map((l) => (DATE_ROW_RE.exec(l) || [])[1]).filter(Boolean)
    assert.ok(dates.some((d, i) => i > 0 && d > dates[i - 1]),
      `${F07} 表区 ${owner.start}-${owner.end} 里已没有"日期逆序"对 ⇒ 旧尺子也会认它，"旧漏区"这个前提消失（改这里要连带改纪要 §1.2 的读数）`)
    const real = buildCorpus(new Map([
      [F07, f07Lines.join('\n')],
      ['docs/zz-反转牙.md', `见 ${F07}:${hl} 那一行\n`],
    ]))
    assert.deepEqual(scanHits(real), [`docs/zz-反转牙.md:1 → ${F07}:${hl}`],
      '真语料上指进 `wiki/fn/07` 那张旧漏表的假指针没被抓到 ⇒ 本批修的那个洞又开了')
  } else if (!process.env.DOC_LINE_ROOT) {
    assert.fail(`${F07} 不在盘上 ⇒ 真语料那一格没法验（本锚的语料面守卫在 T4；这里单独炸，别让这一格悄悄消失）`)
  }
})

