// 「无硬编码密钥」的门禁（第九十批）。目标四条要求「安全优先」里最后一格一直没有检查的。
// 口径是量出来的。开发期第一版用"前缀 + 一长串"的宽松形状，在 3962 个被跟踪文件上报 316 处（开发期，
// 本文件当时还没进仓 ⇒ 这个数不能被今天的 `git ls-files` 复现，评审批次 93 的 m2），
//   其中一半是一条 `prefix` 规则造的：它把 `skip_serializing_if`（本仓 60+ 处）、函数名
//   `skill_manager_ts_path`、字段名 `cancel_source` 当成密钥。所以形状一律按**真实凭据格式**取
//   长度与前缀变体（`sk-` + ≥16、`gh[pousr]_` + ≥30、`AIza` + 35、AKIA/ASIA + 16 …）。
// 今天的读数（复算：`SECRET_DUMP=1 node --test scripts/no-hardcoded-secrets.test.mjs`）：
//   N2 面 547 个文件、密钥形状 8 处，8 处**全部**落在 `#[cfg(test)]` 块里（钉脱敏/钉归档的用例）；
//   N3 面 965 个文本文件、"零合法用途"形状 0 处（既有那条 `ghp_` + 20 个 x 的文档占位符靠长度自然排除）；
//   N5 面 129 个配置/CI 载体、"名字+值"形状 0 处。
//   ⚠️ 面会随"新文件进仓"变：批 93 记的是 545 / 963，批 94 的 `keyring/tests.rs` 与批 96 的
//   `measure-comment-residue.mjs` 各加一个 ⇒ 547 / 965。数字属于**当天实测**，不是常量。
//
//   N4/N5 与"面"的账：N4 是**文件名**规则（不读内容）；N5 的 `trackedFace=3666` 比 N3 的 3661 多 5，
//   差的正是 N5 自己带进扩展名集合的 `.lock`×2 + `.xml`×3（其中一个 `.lock` 在 vendor 里 ⇒ 被第三方
//   规则剔掉，所以两侧账各自闭合）。
//
// 五条判据，各钉一件事：
//   N1 采集器自检（合成输入、不读仓库）：**独立的名字表** REQUIRED 保证"删掉一条形状"会红；
//      每条形状至少一个正例；外加五类本仓实测过的误报必须不认（serde 属性、`skill_*` 函数名、
//      `ghp_` + 20 个 x 的占位符、`postgres://user:password@`、读 env/模板槽）；外加测试作用域
//      识别器自己的五例 —— N2 的"这是夹具"完全靠它，它错方向的代价是**把产品代码判成测试**
//      （静默放过），所以按 fail-closed 写：`#[cfg(test)] mod x;` 是**声明**、本体在别的文件，
//      从它往后划 ⇒ 整段产品代码落进测试桶（本仓 `drift_guard.rs:604` 早就警告过这个切法）；
//      花括号不配平时**不切区间**（宁可多报，不静默放过）。
//   N2 产品代码里不得出现密钥形状的字面量（零位线）。夹具里的假值是**必要的**（它们就是用来
//      钉脱敏的），但必须能**证明**自己在测试作用域里（Rust：`#[cfg(test)]`/`#[test]` 块内；
//      TS/JS：路径本身是 tests/ 或 *.test.ts）。证明不了就算产品代码 ⇒ 红。
//      ⚠️ 不给 `scripts/` 整体豁免（草稿犯过的错：那样等于把这一格关掉）；本文件的合成正例用
//      **运行时拼接**写，所以"把真 key 粘进采集器"这件事不会因为路径而隐身。
//      采集面按语言各设一条下限：只设总数下限抓不到"整类缺席"—— 分隔符 bug（Windows `sep` 是
//      `\`，`git ls-files` 给 `/`）就是这样让 `src-tauri/crates` 下 172 个 `.rs` 一个都没扫，
//      而总数 370、命中 0，读数看着比现在更安全。
//   N3 全仓文本（除第三方）里不得出现"没有任何合法用途"的凭据形状：账本、wiki、计划文档会大段
//      粘贴真实报错与配置，`tauri.conf.json`/`Cargo.toml` 是"有人会往这儿塞 key"的地方。既有唯一
//      站点是 `docs/superpowers/specs/2026-07-04-yuki-agent-phases-1-4-design.md:410` 的
//      `"token": "ghp_" + 20 个 x` ⇒ github 阈值取 30（真 PAT 是 36 位）而不是 20，占位符靠**长度**
//      排除，不靠词表；N1 里给了一条用例把这个取舍钉住，改阈值的人会看到它。
//   N4 凭据载体文件不得进版本库（`.env*` / `*.pem` / `*.key` / `id_rsa` …，今天 0 处），并且
//      `.gitignore` 必须仍然**整行**覆盖 `.env` —— 这是"0 命中靠什么保住"的另一半。
//   N5 「名字 + 值」形态在**配置与 CI 载体**上不得出现（评审批次 93 的 B2）。此前这三条形状
//      （`kv` / `kv-pw` / `bearer`）采集器一直认得，却不在任何判据的面里：N2 只扫 CODE_EXT（没有
//      `.json`/`.toml`/`.yml`），N3 只跑 DOC_SHAPES（不含这三条）⇒ 一行 `api_key = "<真 key>"`
//      写进 `tauri.conf.json` 或 `.github/workflows/*.yml`，当时全部四道门禁沉默。N5 给这一面**不认
//      文件名、也不认 `#[cfg(test)]`** 的零位线（配置里没有"夹具"这一说），并把每条形状的归属做成
//      机器判据（N1：`DOC_SHAPES ∪ CFG_SHAPES` 必须覆盖 `SHAPES`，见那条 `unclaimed`）。
//
// 仍然**看不见**的形状（明写，别当成已覆盖）：
//   ① 变量名不像凭据、又不落在任何已知前缀格式里的**裸高熵串**。⚠️ 同一格里还包含**任何没被引号
//      包住的值**：`kv`/`kv-pw` 要求值以引号开始，所以 `api_key: <裸 44 位 base64>`（YAML 完全合法、
//      也是手改配置最常见的写法）三条形状都不认（评审批次 100 的 m1 实测：五道全绿）。名字像不像
//      凭据**不是**这一格的边界 —— 无前缀 + 无引号才是。这条不是没想到，是看过实物之后
//      **故意不做**：这类形状在本仓的样本是 `anima/embedder.rs:990`（sha256 测试向量）、
//      `media/service.rs:165`（1×1 PNG 的 data URI）、`skills-lock.json:8`（computedHash）、
//      `public/live2dcubismcore.min.js:9`（压缩的第三方 JS）、
//      `session_loop/perception/win_events.rs:27`（反引号包住的 33 字符标识符 `Register…`）——
//      要上就得同时发明"排除 hex / 排除 min.js / 排除反引号"三套规则。一把误报比 10:1 的尺比没尺
//      更坏（§7.90 的教训：精度从 22 处塌到 45+ 处 / 17 文件的门禁，最后只能挪出仓库）。
//      下一刀口径：只在"赋给右值 + 文件不是 vendor/min.js + 字符集不是纯 hex"三条同时成立时算。
//   ② 第三方内容（`src-tauri/vendor/`、`public/`、根级点目录 `.qoder/ .skill/ .superpowers/ .design/`）
//      不进断言面：随上游更新，不是本仓的提交纪律对象。代价要写明：真 key 若被粘进这些目录，本门禁
//      看不见（现量：JWT 形状 2 处就在 `.skill/`、`.qoder/` 的示例文档里 —— 排除它们才让 N3 归零）。
//   ③ 二进制与非文本不扫。这条"看不见"到底多大，本批量过（`git ls-files` 3965 个里 **299 个**不在
//      任何一条判据的扩展名面上）：`.ttf` 108 / `.png` 83 / `.diff` 64 / **无扩展名 25**（`.gitignore`、
//      `.gitattributes`、`LICENSE`…）/ `.dot` 5 / `.sh` 3 / `.skill` 2 / `.design` 1 / `.dsl` 1 /
//      `.zip` 1 / `.icns` 1 / `.ico` 1 / `.orig` 1 / `.spdx` 1 / `.0` 1 / `.svg` 1。
//      ⚠️ 别顺手把 `.sh` 加进 `CONFIG_EXT`"扩大覆盖"：这 3 个 `.sh` 全在 `.skill/` 里，而 `.skill/`
//      是第三方 ⇒ 在 `only` 之前就被剔出面，加进去买到的是**零个文件**（本批实测过这一点才没写）。
//      真要给 `.sh` 上门禁，得先决定第三方口径怎么处理，那是另一件事。
//      `git ls-files` 的采集面也意味着**未跟踪**的本地文件不在判据内（那是工作区卫生，不是提交纪律）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, existsSync } from 'node:fs'
import { join, extname, basename } from 'node:path'
import { execFileSync } from 'node:child_process'

const ROOT = process.env.SECRET_ROOT || process.cwd()
const CODE_DIRS = ['src', 'src-tauri/src', 'src-tauri/crates', 'scripts', 'tests']
// 第三方/工具内容：随上游更新、不是本仓的提交纪律对象 ⇒ 不进断言面（现量：JWT 2 处只在
// `.skill/`、`.qoder/` 的示例文档里）。列出来是因为**不列就等于悄悄扩大扫描面**，反过来也一样。
const THIRD_PARTY = ['src-tauri/vendor', 'public', '.qoder', '.skill', '.superpowers', '.design', 'node_modules', 'dist', 'target']
const CODE_EXT = new Set(['.ts', '.tsx', '.js', '.cjs', '.mjs', '.vue', '.rs'])
const TEXT_EXT = new Set([...CODE_EXT, '.md', '.txt', '.json', '.toml', '.yaml', '.yml', '.html', '.css', '.sql', '.env', '.ps1', '.py', '.csv'])

/** 真凭据格式。第二列的名字只用于报错文案与 REQUIRED 名单对账。 */
const Q = "[\"'`]"
// 占位符守卫**刻意收窄**：只排"这压根不是值"的写法（模板槽 / 环境变量 / 全 x / `<>` 角占位）。
// 词表式白名单（fake|test|dummy…）会把真 key 里恰好含这些子串的的情况放过，而本仓真命中的夹具
// 全部已经在测试作用域里 ⇒ 不需要词表。今天有多少站点由 N2 自己报，不靠白名单压低数字。
const PH = "(?:xxxx|<[^>]*>|\\$\\{|%[sd]\\b|process\\.env|import\\.meta\\.env)"
const SHAPES = [
  ['openai', /\bsk-(?:ant-|proj-)?[A-Za-z0-9]{16,}\b/g],
  ['github', /\bgh[pousr]_[A-Za-z0-9]{30,}\b/g],
  ['gitlab', /\bglpat-[A-Za-z0-9_-]{20,}\b/g],
  ['aws', /\b(?:AKIA|ASIA)[A-Z0-9]{16}\b/g],
  ['google', /\bAIza[0-9A-Za-z_-]{35}\b/g],
  ['slack', /\bxox[baprs]-[A-Za-z0-9_-]{20,}\b/g],
  // 主流提供方逐个补（第九十三批）。一把只认「我恰好想到的那几家」的尺等于没尺：加之前
  // Stripe 的私密键 `sk_live_…`（真格式）在 N2/N3 两边**完全隐形** —— 旧 openai 形状要求
  // `sk-` 后紧跟字母数字，而 Stripe 是下划线，实测 `sk_live_` + 24 位无人报。
  ['stripe', /\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}\b/g],
  ['sendgrid', /\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}\b/g],
  ['npm', /\bnpm_[A-Za-z0-9]{36}\b/g],
  ['huggingface', /\bhf_[A-Za-z0-9]{34}\b/g],
  ['telegram', /\b\d{8,10}:AA[A-Za-z0-9_-]{33}\b/g],
  ['github-fine', /\bgithub_pat_[A-Za-z0-9_]{24,}\b/g],
  ['jwt', /\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b/g],
  ['pem', /-----BEGIN [A-Z ]*PRIVATE KEY-----/g],
  ['bearer', new RegExp('\\bBearer\\s+' + Q + '?(?!' + PH + ')[A-Za-z0-9+/=_-]{24,}', 'gi')],
  // 名字与分隔符之间允许**一个收尾引号**：JSON 的键自己带引号 ⇒ `"api_key": "真值"` 里 `api_key`
  // 后面先是一个 `"` 才是 `:`。旧形状在这里**完全不匹配**（N5 的牙 T2 实测：把 44 位 base64 种进
  // `tauri.conf.json`，五道门禁全绿 —— 而这一面里按扩展名的最大桶正是 `.json`（24 个；整面最大桶是 `.mjs` 58，全部从 `.github/**` 路径进来）。
  ['kv', new RegExp(
    '\\b(?:api[_-]?key|apikey|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret)'
    + '\\s*' + Q + '?\\s*[:=]\\s*' + Q + '(?!' + PH + ')[A-Za-z0-9+/=_-]{16,}' + Q, 'gi')],
  ['kv-pw', new RegExp('\\b(?:secret|password|passwd|token)'
    + '\\s*' + Q + '?\\s*[:=]\\s*' + Q + '(?!' + PH + ')[A-Za-z0-9+/=_-]{16,}' + Q, 'gi')],
]
/** 只跑"没有任何合法文档用途"的形状（N3）。 */
// DOC_SHAPES 的机器判据在 N1 里（评审批次 93 的 B3：这张表决定「全仓文本门禁到底看哪些形状」，
// 而它此前没有任何对账 —— 一次删一个名字、4/4 全绿）。加名字要同时加正例，删名字要连带改这里。
const DOC_SHAPES = new Set(['openai', 'github', 'github-fine', 'gitlab', 'aws', 'google', 'slack', 'stripe',
    'sendgrid', 'npm', 'huggingface', 'telegram', 'jwt', 'pem'])

function shapeHits(line) {
  const out = []
  for (const [name, re] of SHAPES) {
    re.lastIndex = 0
    const m = re.exec(line)
    if (m && !/^[\s]*$/.test(m[0])) out.push({ name, sample: m[0].slice(0, 24) })
  }
  return out
}
import { maskNonCode, testScopeRanges, isTestOnlyFile } from './lib-test-scope.mjs'
/** 「这个 `.rs` 文件整体只进测试构建」——判据是**父声明链**（`#[cfg(test)] mod xxx;` 挂在父文件上），
 *  与 `lib-test-scope.mjs` 共用同一份实现（第一百九十批整块搬过去的）。为什么这里要它：`testScopeRanges`
 *  是逐文件扫的，看不见挂在父级的那道门 ⇒ 本仓那些"整文件都是测试"的模块里，**函数体外**的模块级
 *  `const` 今天被当产品码读（实测：往 `anima/e2e.rs` 末尾种一条 openai 形状字面 ⇒ N2/N3 双双报成产品站点，
 *  红项写着 `e2e.rs:2060 [openai]`，而那个文件由 `anima/mod.rs:24` 的 `#[cfg(test)] mod e2e;` 声明）。
 *  方向：这条只会**多认**测试作用域 ⇒ 风险是"把真产品文件洗成夹具"，所以候选读不到就 false，且下面 A1
 *  那条格用三件真产品模块当对照组钉住它不许翻成 true。 */
const rsForScope = (rel) => {
  const p = join(ROOT, rel)
  if (!existsSync(p)) return null
  return maskNonCode(readFileSync(p, "utf8").replace(/\r?\n/g, "\n"), true)
}
const testOnlyFileCache = new Map()

/**
 * 采集面 = **被 git 跟踪的文件**（"提交前检查清单"的对象就是提交里的东西，顺带避开兄弟会话留在
 * 工作树里的未跟踪脚本）。全程用 `/` 归一：Windows 上 `sep` 是 `\\`，而 `git ls-files -z` 给的是
 * `/` —— 混用会让 `d.includes(sep)` 恒假，本仓的 184 个 `.rs` 会**一个都不扫**而读数依然"合理"
 * （370 个文件、0 命中，看着像"很安全"）。所以 N2 额外按目录各设一条下限：总数下限抓不到整类缺席。
 */
function trackedFiles() {
  return execFileSync('git', ['ls-files', '-z'], { cwd: ROOT, encoding: 'utf8' })
    .split('\0').filter(Boolean)
}

function inScope(dirs, f) {
  return dirs.some(d => f === d || f.startsWith(d + '/'))
}

function isTestScopedPath(r) {
  return /(^|\/)(tests?|__tests__|mocks?)\//.test(r) || /\.test\.[cm]?[jt]sx?$/.test(basename(r))
}

function scan(dirs, exts, { byTestScope = false, scope = null, only = null, sources = null } = {}) {
  // scope: 'full' = 路径或 `#[cfg(test)]` 都算夹具；'rust' = **只认 `#[cfg(test)]` 区间**；
  // 'none' = 不豁免。N2 用 full（钉脱敏的前端夹具合法地需要 key 形状），N3 用 rust：
  // "文件名"不是"这里可以出现真凭据形状"的证明（评审批次 90 的 B3 —— 按路径豁免会让 149 个
  // 被跟踪文件对 N3 整批不可见，占这一面的 15%，而且那 149 个文件不进任何账）。
  // `only` 是**在排除第三方之后**再收窄的面谓词（N5：配置/CI 载体）。它必须走这条计数路径而不是
  // 另写一份采集器：另写就会把批 93 的 m8（先计数后读文件 ⇒ "读不动"看着像"干净"）在新判据里复活。
  const useScope = scope || (byTestScope ? 'full' : 'none')
  const all = trackedFiles().filter(f => exts.has(extname(f).toLowerCase()))
  const unsaid = dirs === null ? all.filter(f => !inScope(THIRD_PARTY, f)) : all.filter(f => inScope(dirs, f))
  const files = only === null ? unsaid : unsaid.filter(only)
  const excluded = all.length - files.length
  const sites = []
  const byExt = {}
  let unreadable = 0, nul = 0
  for (const f of files) {
    let src
    // `sources` 只给 A1 的夹具用：**按路径整份替换**正文，面的口径（哪些文件在扫、怎么计数）不动。
    // 有了它，"这条判定接进了 scoped"才第一次有了能单独变红的改动（见 A1 末尾）。
    if (sources !== null && sources.has(f)) src = sources.get(f)
    else { try { src = readFileSync(join(ROOT, f), 'utf8') } catch { unreadable++; continue } }
    if (src.includes('\u0000')) { nul++; continue }
    // 只有真的读到、真的在扫的文件才计入面（评审 m8：先计数会让「读不动」看着像「干净」）。
    byExt[extname(f).toLowerCase()] = (byExt[extname(f).toLowerCase()] || 0) + 1
    const isRust = extname(f).toLowerCase() === '.rs'
    const lines = src.split('\n')
    const ranges = useScope !== 'none' && isRust ? testScopeRanges(src) : []
    // 父声明链只在 Rust 上有意义（`.rs` 才有 `mod` 声明），且**每个文件问一次**而不是每行问一次
    const wholeFileTest = useScope !== 'none' && isRust && isTestOnlyFile(f, rsForScope, testOnlyFileCache)
    // 区间是**字符偏移**，直接拿行号去比会把作用域判到不相干的行上（数字看着合理、方向随机）。
    let acc = 0
    const lineStart = lines.map((l) => { const o = acc; acc += l.length + 1; return o })
    lines.forEach((l, i) => {
      for (const h of shapeHits(l)) {
        const p = lineStart[i]
        const scoped = (useScope === 'full' && isTestScopedPath(f))
          || (useScope !== 'none' && isRust && (wholeFileTest || ranges.some(([a, b]) => p >= a && p <= b)))
        sites.push({ file: f, line: i + 1, ...h, scoped })
      }
    })
  }
  return { sites, scanned: files.length - unreadable - nul, byExt, unreadable, nul, face: files.length, preOnly: unsaid.length, excluded, trackedFace: all.length }
}

const fmt = s => `${s.file}:${s.line} [${s.name}] ${s.sample}…`

test('N1 采集器自检：形状表与 DOC_SHAPES 都不许悄悄缩短，实测误报不能认，测试作用域按括号配平切', () => {
  // 评审批次 93 的 B3：`DOC_SHAPES` 决定 N3（唯一不吃文件名的那道）到底看哪些形状，此前它
  // 一个对账都没有 —— 实测把 'pem' 摘掉之后，docs 里放一条真 PEM 仍然 4/4 全绿。三条各钉一个方向：
  const DOC_NAMES = ['openai', 'github', 'github-fine', 'gitlab', 'aws', 'google', 'slack', 'stripe',
    'sendgrid', 'npm', 'huggingface', 'telegram', 'jwt', 'pem']
  const known = new Set(SHAPES.map(([n]) => n))
  assert.deepEqual([...DOC_SHAPES].filter(n => !known.has(n)), [],
    'DOC_SHAPES 里有 SHAPES 不认识的名字 ⇒ N3 在按一个不存在的形状过滤，等于少跑一族')
  assert.deepEqual(DOC_NAMES.filter(n => !DOC_SHAPES.has(n)), [],
    'DOC_SHAPES 被悄悄缩短：这些"没有任何合法文档用途"的形状不再被全仓文本门禁看（名单本身是独立的，改这里必须连带说明为什么）')
  assert.equal(DOC_SHAPES.size, DOC_NAMES.length, 'DOC_SHAPES 的大小与名单不一致 ⇒ 要么漏了名字要么多了名字')
  // 每条形状都必须被**某一道非代码载体面**认领（评审批次 93 的 B2 就是这张对账单缺位造的）：
  // N2 只扫 CODE_EXT，所以一个只在 `.json`/`.yml` 里出现的形态（kv / kv-pw / bearer）若同时不在
  // DOC_SHAPES 也不在 CFG_SHAPES，采集器认得它而**没有任何判据看它** ⇒ 全绿。删一个名字的人必须
  // 连带写明"它从此由哪道面负责"。
  const unclaimed = SHAPES.map(s => s[0]).filter(n => !DOC_SHAPES.has(n) && !CFG_SHAPES.has(n))
  assert.deepEqual(unclaimed, [],
    `这些形状没有归属任何非代码载体面（N3 的 DOC_SHAPES / N5 的 CFG_SHAPES）：${unclaimed.join(', ')} ⇒ 它们在配置与文档里是隐形的`)
  // 反向那一半（评审批次 100 的 B1）：DOC_SHAPES 一直有"名字必须是已知形状"的对账，
  // 新加的 CFG_SHAPES 当时只有单向 ⇒ **同删一条形状 + REQUIRED 里的名字 + 它的正例**（三处一起删，
  // 这正是"顺手清掉一族"的真实改法）之后，CFG_SHAPES 还留着那个名字而采集器不再产生命中 ⇒
  // N5 的零位线当场成了一条空线，而 5/5 全绿。缺的是守卫，不是机制（同样三处同删 `pem` 会被
  // DOC 那条抓住 ⇒ 对照组成立）。
  assert.deepEqual([...CFG_SHAPES].filter(n => !known.has(n)), [],
    'CFG_SHAPES 里有 SHAPES 不认识的名字 ⇒ N5 在按一个不存在的形状过滤，零位线成了空线（改这张表必须连带改形状表与 REQUIRED）')

  // 独立于 SHAPES 的名字表：删掉/改名一条形状 ⇒ 这一条先红（不是靠"少了一条用例"发现）。
  const REQUIRED = ['openai', 'github', 'github-fine', 'gitlab', 'aws', 'google', 'slack', 'stripe', 'sendgrid', 'npm',
    'huggingface', 'telegram', 'jwt', 'pem', 'bearer', 'kv', 'kv-pw']
  assert.deepEqual(SHAPES.map(s => s[0]).sort(), [...REQUIRED].sort(),
    '形状表与 REQUIRED 名单不一致 ⇒ 要么少了形状（漏判），要么多了没自测的形状（误判）')

  const POS = [
    // 正例的值由**运行时拼接**得到：本文件源码里不出现可匹配的完整形状 ⇒ "有人往采集器里粘真 key"
    // 不会因为"这是个测试文件"而隐身（N2 不给 scripts/ 整体豁免，见头注）。
    ['openai', 'sk-' + 'abcdefgh12345678ijkl'],
    ['openai', 'sk-proj-' + 'abcdefgh12345678'],
    ['openai', 'sk-ant-' + 'abcdefgh12345678'],
    ['github', 'ghp_' + 'R4nd0mT0kenV4lue1234567890abcdef'],
    ['gitlab', 'glpat-' + 'ABCDEFGHIJabcdefghij'],
    // 尾巴**不恰好 20** 的那一条：评审批次 93 的 B1 —— 批 93 的提交信息/§7.102/wiki 三处都写
    // 「改成 {20,}」，而代码一字未动，21 位尾巴实测什么都不报。边界必须有正例，否则"改了"与
    // "没改"在门禁上长一个样。前缀单独引起来 ⇒ 本文件源码里不存在可匹配的整串。
    ['gitlab', 'glpat-' + 'ABCDEFGHIJabcdefghijk'],
    // GitHub 细粒度令牌（如今的默认形态）。旧 github 规则是 `gh[pousr]_`，而 `github_pat_` 里
    // `gh` 后面跟的是 `o` ⇒ 字符类不匹配，评审实测完全隐形。
    ['github-fine', 'github_' + 'pat_' + 'aB3cD5eF7gH9iJ1kL3mN5oP7qR9sT1uV3wX5yZ6aB7c'],
    ['aws', 'AKIA' + 'ABCDEFGHIJKLMN12'],
    ['google', 'AIza' + 'SyT3nTg2nQ4sGx1zF8kLpO6rDmYqZ9aBcDe'],
    ['slack', 'xoxb-' + 'abcdefghij1234567890'],
    ['stripe', 'sk_live_' + 'abcdefghij1234567890ABCDEF'],
    ['stripe', 'rk_test_' + 'abcdefghij1234567890ABCDEF'],
    ['sendgrid', 'SG.' + 'aB3cD5eF7gH9iJ1kL3mN5o' + '.' + 'P7qR9sT1uV3wX5yZ6aB7cD8eF9gH0i'],
    ['npm', 'npm_' + 'aB3cD5eF7gH9iJ1kL3mN5oP7qR9sT1uV3wX5'],
    ['huggingface', 'hf_' + 'aB3cD5eF7gH9iJ1kL3mN5oP7qR9sT1uV3w'],
    ['telegram', '123456789:AA' + 'H9iJ1kL3mN5oP7qR9sT1uV3wX5yZ6aB7c'],
    ['jwt', 'eyJ' + 'hbGciOiJIUzI1NiIsInR5cCI6IiAi.' + 'eyJzdWIiOiIxMjM0NTY3ODkwIn0' + '.SflqRrBf9Kx0zG7YpQ2tA1s'],
    // PEM 没有可拼的前后缀 ⇒ 整串写成拼接，本文件的源码里就不存在可匹配形态。
    // 否则"门禁自己有第 9 处站点、且靠路径豁免"这两件事会同时毁掉读数的可复现性
    // （评审批次 90 的 B1：账面写 8 处、实跑 9 处，第 9 处就是这一行）。
    ['pem', '-----BEGIN RSA PRIVATE KEY' + '-----'],
    ['bearer', 'Authorization: Bearer ' + '"Zm9vYmFyMTIzNDU2Nzg5MDEyMzQ1Ng=="'],
    ['kv', 'api_key = "' + 'Zm9vYmFyS2V5MTIzNDU2Nzg5MDEyMzQ1' + '"'],
    ['kv-pw', 'password: "' + 'SuP3rS3cr3tValue12345' + '"'],
    ['kv-pw', 'token = "' + '0123456789abcdef0123' + '"'],
    // JSON 的键自带收尾引号 ⇒ `"api_key": "真值"` 在名字与 `:` 之间多了一个 `"`，是**另一种形状**。
    // N5 的牙 T2 实测到旧形状在这里完全不匹配（44 位 base64 种进 `tauri.conf.json` ⇒ 五道全绿），
    // 而 `.json` 是"按扩展名"那半边的最大桶（本批 24 个；整面最大是 `.mjs` 58，走 `.github/**` 进来）。两条分别钉"冒号后有空格"和"没有空格"。
    ['kv', '"api_' + 'key": "' + 'Zm9vYmFyS2V5MTIzNDU2Nzg5MDEyMzQ1' + '"'],
    ['kv-pw', '"pass' + 'word":"' + 'SuP3rS3cr3tValue12345' + '"'],
  ]
  const NEG = [
    ['serde 属性（实测最大的误报源：77 处里 55 处）', `#[serde(default, skip_serializing_if = "Option::is_none")]`],
    ['函数名以 sk/skill 开头（实测）', `fn skill_manager_ts_path() -> PathBuf { PathBuf::from("x") }`],
    // Stripe 的可发布键（pk_live_…）按设计出现在前端里 ⇒ 不认；认了就是把误报请进门。
    ['Stripe publishable 键不是凭据', 'pk_live_' + 'abcdefghij1234567890ABCDEF'],
    ['hf_ 前缀落在普通标识符上', 'const hf_' + 'ab = 1'],
    // 下界也要钉：尾巴只有 19 位 ⇒ 不认。没有这一条，把 {20,} 写成 {1,} 也一样全绿（上界由
    // 上面那条 21 位正例钉，两边合起来才叫"边界被测过"）。
    ['glpat 尾巴不足 20 位不认', 'glpat-' + 'ABCDEFGHIJabcdefghi'],
    ['CSS 类名 sk-（实测）', `const cls = "sk-filter-row sk-empty-icon"`],
    // 这一条**今天真在仓里**：docs/superpowers/specs/2026-07-04-yuki-agent-phases-1-4-design.md:410
    // 的 `"token": "ghp_" + 20 个 x`。github 阈值因此取 30（真 PAT 是 36 位）而不是 20 —— 改阈值
    // 的人必须同时看到这条用例，才会知道自己把哪种形状重新打开了。
    ['GitHub 占位符是纯 x（docs 实测，就是 N3 唯一的既有站点）', 'ghp_' + 'x'.repeat(20)],
    ['连接串里的字样口令（vendor 实测）', `await Database.load('postgres://postgres:password@localhost/test')`],
    ['读环境变量 ⇒ 没有值', `const apiKey = process.env.OPENAI_API_KEY`],
    ['模板槽 ⇒ 没有值', `api_key: \`\${apiKey}\``],
    ['假值占位（实测 b85）', `let KEY = "impeccable-live-interaction"`],
  ]
  const bad = []
  for (const [name, line] of POS) {
    const got = shapeHits(line).map(h => h.name)
    if (!got.includes(name)) bad.push(`正例 ${name} 没认出来（实得 ${JSON.stringify(got)}）`)
  }
  for (const [name, line] of NEG) {
    const got = shapeHits(line)
    if (got.length) bad.push(`误报 ${name} 被认成了 ${JSON.stringify(got.map(g => g.name))}`)
  }
  // 「每条形状至少有一个正例」也做成机器判据：不然『加了形状忘加正例』只有人眼能发现，
  // 而 N1 存在的全部理由就是不靠人眼（评审批次 92 的 m1/m3 与 §7.105 是这一族的最新一次（原写"批次 88 的 m-3"在账本里 grep 不到 ⇒ 引用必须能被查到））。
  const posNames = new Set(POS.map(p => p[0]))
  const noPos = REQUIRED.filter(n => !posNames.has(n))
  assert.deepEqual(noPos, [], '这些形状没有正例 ⇒ 删掉它自检也不会红：' + noPos.join(', '))
  assert.deepEqual(bad, [], '密钥采集器口径退化:\n  ' + bad.join('\n  '))

  // —— 作用域区间的**偏移对齐**自检（评审批次 90 的 B2）————————————————————————
  // 区间是拿去做偏移比较的，漂一个 UTF-16 单元就是一次静默放过。旧实现用 `[...src]`（码点数组）
  // 抹字符 ⇒ 文件里每个 emoji 让掩码输出比原文少 1 个单元 ⇒ 区间前漂、把 #[cfg(test)] **之前**的
  // 产品代码划进测试桶。本仓实测：14 个 .rs 含非 BMP 字符，276 条区间里 247 条错位。
  const EMO = String.fromCodePoint(0x1F44D).repeat(40)     // 40 个 👍 = 80 个 UTF-16 单元
  const Q = String.fromCharCode(34)
  const ALIGN = ['// ' + EMO, '#[cfg(test)]', 'mod tests {', '    #[test]',
    '    fn t() { let s = 1; }', '}',
    'const LEAK: &str = ' + Q + 'sk-' + 'abcdefgh12345678ijkl' + Q + ';',
    'fn after() {}'].join('\n')
  const ranges = testScopeRanges(ALIGN)
  assert.ok(ranges.length >= 1, 'emoji 的数量不该让区间整个消失')
  for (const [a, b] of ranges) {
    assert.equal(ALIGN.slice(a, a + 2), '#[',
      '区间起点必须落在属性本身上（漂了就是 B2）：实得 ' + JSON.stringify(ALIGN.slice(a, a + 14)))
    assert.equal(ALIGN[b], '}',
      '区间结尾必须落在收尾花括号上：实得 ' + JSON.stringify(ALIGN.slice(b - 8, b + 2)))
  }
  // 方向要钉住：泄漏点在 mod 收尾**之后** ⇒ 不许被算进测试作用域（这正是 B2 可被利用的那一侧）
  const leakAt = ALIGN.indexOf('sk-' + 'abcdefgh12345678ijkl')
  assert.ok(leakAt > 0 && !ranges.some(([a, b]) => leakAt >= a && leakAt <= b),
    '属性/块之后的产品代码不许被划进测试桶（emoji 造成的漂移就在这里放过真 key）')

  // 作用域识别器自己也要有例：它错的方向是"把产品代码划进测试桶"⇒ 静默放过。
  const scopedAt = (src, needle) => {
    const p = src.indexOf(needle)
    assert.ok(p >= 0, `夹具里没有 "${needle}" ⇒ 这条用例什么都没测`)
    return testScopeRanges(src).some(([a, b]) => p >= a && p <= b)
  }
  const S1 = 'fn prod() { let k = 1; }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { assert!(true); }\n}\nfn prod2() { let j = 2; }\n'
  assert.ok(scopedAt(S1, 'assert!(true)'), '#[cfg(test)] mod 里的用例要认作测试作用域')
  assert.ok(!scopedAt(S1, 'let j = 2'), 'mod 收尾之后的产品代码不得被划进测试桶')
  assert.ok(!scopedAt(S1, 'let k = 1'), '属性之前的产品代码同样不认')
  const S2 = '#[cfg(test)]\nmod external_tests;\nfn product_code() { let x = 1; }\n'
  assert.deepEqual(testScopeRanges(S2), [],
    '`#[cfg(test)] mod x;` 是**声明**（本体在别的文件），从它往后划会把整段产品代码判成测试 ⇒ 必须不切出区间')
  const S3 = '#[cfg(all(test, windows))]\nfn win_only() { let a = 1; }\nfn after() { let b = 2; }\n'
  assert.ok(scopedAt(S3, 'let a = 1'), 'cfg(all(test, …)) 也要认')
  assert.ok(!scopedAt(S3, 'let b = 2'), '同一行之后的下一个 fn 不得被划进去')
  const S4 = '#[cfg(test)]\nmod tests {\n    #[test]\n    fn brace_in_string() { let s = "unbalanced { { {"; assert!(s.len() > 0); }\n}\nfn later() { let z = 9; }\n'
  assert.ok(scopedAt(S4, 'assert!(s.len()'), '串里的花括号不得参与配平（1）')
  assert.ok(!scopedAt(S4, 'let z = 9'), '串里的花括号不得参与配平（2）：mod 之后的产品代码不能被吞进测试块')
  const S5 = '// #[cfg(test)] 只是注释里的例子\nfn product() { let w = 3; }\n'
  assert.ok(!scopedAt(S5, 'let w = 3'), '注释里的属性不得开出测试作用域（否则注释能把自己的站点洗白）')
})

test('N2 产品代码里不得出现密钥形状的字面量（夹具靠"可证明的测试作用域"，不靠豁免表）', () => {
  const { sites, scanned, byExt } = scan(CODE_DIRS, CODE_EXT, { byTestScope: true })
  assert.ok(scanned > 300, `扫描面异常小（${scanned} 个文件）⇒ 采集路径失效，别把"0 命中"当安全`)
  // 每种语言各一条下限：总文件数的下限抓不到"整类缺席"（分隔符 bug 就是这样把 184 个 .rs 全丢掉
  // 而总数仍然"看着合理"的）。数字取自本仓实测，下调必须连带说明为什么那一类文件真的少了。
  const MIN = { '.rs': 150, '.ts': 200, '.vue': 40, '.mjs': 20 }
  const thin = Object.entries(MIN).filter(([e, n]) => (byExt[e] || 0) < n).map(([e, n]) => `${e} 只扫到 ${byExt[e] || 0}，下限 ${n}`)
  assert.deepEqual(thin, [], `采集面按语言统计 = ${JSON.stringify(byExt)} ⇒ ` + thin.join('；'))
  const real = sites.filter(s => !s.scoped)
  if (process.env.SECRET_DUMP) {
    console.error(`N2 scanned=${scanned} byExt=${JSON.stringify(byExt)} sites=${sites.length}\n` + sites.map(s => (s.scoped ? '  scoped   ' : '  UNSCOPED ') + fmt(s)).join('\n'))
  }
  assert.deepEqual(real.map(fmt), [],
    `产品代码里出现密钥形状的字面量（共 ${real.length} 处）⇒ 改从 keyring/env 取；`
    + `确需保留（如钉脱敏的用例）就放进 #[cfg(test)] 块或 *.test.ts 里，让"这是夹具"成为可证明的事实`)
})

test('N3 全仓文本（除第三方）里不得出现"没有任何合法用途"的凭据形状', () => {
  // 面 = 除 THIRD_PARTY 之外的**所有**被跟踪文本文件：docs/wiki 会粘贴真实报错与配置，
  // `tauri.conf.json`/`Cargo.toml` 是"今天有人会往这儿塞 key"的地方，都在这儿。
  // 形状只取"零合法用途"那一族（前缀族 / JWT / PEM，见 DOC_SHAPES；它的对账在 N1）：
  // 占位符 `ghp_xxxx` 靠**长度**自然排除，不靠词表。
  // 作用域只认 `#[cfg(test)]`，**不认文件名**（`scope: 'rust'`，理由写在 scan 的注释里）：
  // 一条真 ghp_ 出现在 `scripts/foo.test.mjs` 里和出现在 wiki 里一样没有合法用途。
  const { sites, scanned, byExt, excluded, trackedFace, unreadable, nul } = scan(null, TEXT_EXT, { scope: 'rust' })
  assert.ok(scanned > 400, `文本扫描面异常小（${scanned}）⇒ 采集路径失效`)
  // 评审批次 93 的 B4：`THIRD_PARTY` 是一张没有对账的名字表 —— 实测往里加 '.github'+'wiki'
  // 会让这一面少看 123 个文件而**所有下限照样满足** ⇒ 面必须能被恒等式复算，不能只靠下限兜。
  assert.equal(scanned + unreadable + nul + excluded, trackedFace,
    `面不闭合：scanned=${scanned} + unreadable=${unreadable} + nul=${nul} + excluded=${excluded} ≠ trackedFace=${trackedFace} ⇒ 有文件既没被扫、也没被记进豁免/失败账`)
  // ⚠️ 上面那条恒等式按构造成立，抓不到"豁免表被加宽"（加了只是从左移到右）。真正有牙的是这条
  // **上限**：今天 excluded = 2696 / 面 3661 ⇒ 74% 的文本文件本来就在这道门禁之外，评审实测往里
  // 加 '.github'+'wiki' 会让所有下限照样满足。再加名字必须在这里长出来，让人看见它在变宽。
  assert.ok(excluded <= 2760,
    `第三方豁免表膨胀：excluded=${excluded}（批 97 基线 2696，上限 2760）⇒ 每加一个前缀都要写明"为什么它不该被全仓文本门禁看"`)
  const keep = sites.filter(s => DOC_SHAPES.has(s.name) && !s.scoped)
  if (process.env.SECRET_DUMP) {
    console.error(`N3 scanned=${scanned} byExt=${JSON.stringify(byExt)} 真实凭据形状(未豁免)=${keep.length}`
      + `｜excluded=${excluded} unreadable=${unreadable} nul=${nul} trackedFace=${trackedFace}\n` + keep.map(s => '  ' + fmt(s)).join('\n'))
  }
  const thin = Object.entries({ '.md': 200, '.json': 15, '.toml': 3, '.rs': 150, '.ts': 200, '.vue': 40 })
    .filter(([e, n]) => (byExt[e] || 0) < n).map(([e, n]) => `${e} 只扫到 ${byExt[e] || 0}，下限 ${n}`)
  assert.deepEqual(thin, [], `采集面按扩展名统计 = ${JSON.stringify(byExt)} ⇒ ` + thin.join('；'))
  assert.deepEqual(keep.map(fmt), [],
    `仓库文本里出现 ${keep.length} 处真实凭据形状 ⇒ 撤下并**轮换那把 key**（进了 git 历史就当已泄露）`)
})

test('N4 凭据载体文件不得进版本库，且 .gitignore 必须仍然挡住 .env', () => {
  let tracked = []
  try { tracked = trackedFiles() } catch (e) {
    assert.fail(`git ls-files 失败（这一条判据依赖它）: ${e.message}`)
  }
  assert.ok(tracked.length > 1000, `git ls-files 只给了 ${tracked.length} 个文件 ⇒ 采集面已经塌了，这一条什么都没判`)
  // 前缀式（`.env`、`.env.local`）**与后缀式**（`secrets.env`）都要认（评审批次 90 的 m1）：
  // 旧规则只认以 `.env` 开头的 basename。而 `extname('.env')` 是空串 ⇒ `.env` 本身永远进不了
  // N3 的文本面 ⇒ 这条名字规则是唯一守门人，必须写全。
  // 一条规则覆盖四种写法：`.env`、`.env.local`、`secrets.env`、`config.env.production`（评审 m7：
  // 旧的两条各管一头，`config.env.local` 这一形两头都不沾 ⇒ 被跟踪了也不报）。
  const bad = tracked.filter(f => /(^|\/)[^\/]*\.env(\.|$)/i.test(f)
    || /\.(pem|p12|pfx|key|pkey|jks|keystore)$/i.test(f)
    || /(^|\/)id_[a-z0-9]+$/.test(f) || /(^|\/)\.git-credentials$/.test(f))
  assert.deepEqual(bad, [], '被跟踪的凭据载体文件：' + bad.join(', '))
  const gi = join(ROOT, '.gitignore')
  assert.ok(existsSync(gi), '.gitignore 不见了 ⇒ 无法保证 .env 不被提交')
  const lines = readFileSync(gi, 'utf8').split(/\r?\n/).map(l => l.trim()).filter(l => l && !l.startsWith('#'))
  assert.ok(lines.includes('.env'), '.gitignore 必须仍然**整行**覆盖 .env（今天的判据是"N4 的 0 命中"由 ignore 保住）')
})

// ── N5：配置/CI 载体面（评审批次 93 的 B2）──────────────────────────────────────────
// 三条"名字 + 值"形状（kv / kv-pw / bearer）采集器一直认得，但它们既不在 DOC_SHAPES（N3 不看）
// 也不在 CODE_EXT（N2 的面里没有 .json/.toml/.yml）⇒ 一行 api_key = "<真 key>" 写进
// src-tauri/tauri.conf.json 或 .github/workflows/*.yml，全部门禁沉默（评审实测：形状命中、判据不报）。
const CONFIG_EXT = new Set(['.json', '.toml', '.yaml', '.yml', '.env', '.ini', '.conf', '.xml', '.lock', '.example'])
// 面必须自己带扩展名：N5 扫的扩展名集合比 TEXT_EXT 宽（.xml/.ini/.conf/.lock/.example 不在 TEXT_EXT 里）。
// 只按 TEXT_EXT 过滤会让 CONFIG_EXT 那五项**永远进不了面** —— 那张表就成了死名单（"列了就等于覆盖了"
// 是这座仓库反复被抓的那类谎）。本批实测 widening 买到的正是 `src-tauri/Cargo.lock` + 3 个 `.xml`
// （图标/窗口 manifest）；`.ini`/`.conf`/`.example` 今天**仓里 0 个文件**，`.env` 同样 0 个、而且
// 它**天生只覆盖后缀式**（`extname('.env')` 是空串 ⇒ 前缀式的 `.env`/`.env.local` 进不了任何按扩展名
// 的面，那一头由 N4 的文件名规则管，见本文件 :467）⇒ 列着是防御性的，但因此
// 给不出下限，别把它们算成"已覆盖"。
const CFG_FACE = new Set([...TEXT_EXT, ...CONFIG_EXT])
const CFG_SHAPES = new Set(['kv', 'kv-pw', 'bearer'])

test('N5 配置/CI 载体里不得出现"名字 + 值"形态的凭据（api_key / password / Bearer）', () => {
  const { sites, scanned, preOnly, byExt, excluded, unreadable, nul, trackedFace } = scan(null, CFG_FACE, {
    scope: 'none',
    only: f => CONFIG_EXT.has(extname(f).toLowerCase()) || f.startsWith('.github/'),
  })
  assert.ok(scanned > 100, `配置/CI 载体面异常小（${scanned}）⇒ 采集路径失效，别把"0 命中"当安全`)
  // 上限用**比例**而不是绝对数（本批实测 scanned=129 / trackedFace=3666 ⇒ 3.5%）：绝对数 400 在
  // 本仓能红，但在牙检测的合成树上永远碰不到 ⇒ 那条断言等于没牙。比例随仓库规模自缩放，合成树
  // 只要有多余的填充文本文件就能把它跑红（牙矩阵 T6 实测）。
  assert.ok(scanned * 4 < trackedFace,
    `载体面占整个跟踪面的 ${Math.round(scanned * 100 / trackedFace)}%（本批 3.5%）⇒ only 谓词失效或被改宽，N5 正在扫它不该扫的东西`)
  // 下限按扩展名各设一条：总面下限抓不到"某一类整批消失"（批 90 那个分隔符 bug 就是这样把 172 个
  // `.rs` 全丢掉而读数看着更安全的）。数字取自本批实测（面 129 = .mjs 58 / .md 29 / .json 24 /
  // .toml 4 / .yaml 3 / .xml 3 / .js 5 / .yml 2 / .lock 1）。`.lock`/`.xml` 这两条下限是**这批改宽
  // 换来的**，没有它们就没人会发现 CFG_FACE 退回 TEXT_EXT。
  const thin = Object.entries({ '.json': 20, '.toml': 2, '.yml': 1, '.yaml': 1, '.lock': 1, '.xml': 1 })
    .filter(([e, n]) => (byExt[e] || 0) < n).map(([e, n]) => `${e} 只扫到 ${byExt[e] || 0}，下限 ${n}`)
  assert.deepEqual(thin, [], `载体面按扩展名统计 = ${JSON.stringify(byExt)} ⇒ ` + thin.join('；'))
  // 面不闭合与"读不动"都要各自有账（评审批次 100 的 m6）：`scanned` 只统计**真的读到**的文件，
  // 所以一个被同名目录/权限挡住的配置就是"没看过的地方报 0 命中"。批 93 的 m8 修过 N2/N3 这一格，
  // 新面必须一起修 —— 否则同一把病在每一道新判据上重长一次。
  assert.equal(unreadable, 0, `有 ${unreadable} 个载体文件读不动 ⇒ 它们对 N5 等于"干净"，先修采集或写明确为什么不算`)
  // `only` **之前**的面（非第三方 ∧ 扩展名 ∈ CFG_FACE）只许长大、不许变小（评审 m3 那一格）。
  // 为什么不是 N3 那种 `excluded ≤ 上限`：本批实测过 —— N5 的 excluded 里本来就装着"被 only 剔掉"
  // 的 841 个文件，而且新提交一个 .md 也会让它 +1 ⇒ 能用的余量宽到吃不下真打法（评审的打法是把一个
  // 第三方前缀划进表里，只挪 4-16 个文件；我自己先装的 `excluded ≤ 3600` 对 `ui-proto`（16 个文件）
  // 完全无感，实测绿）。换成对 `preOnly`（only 之前的面）取**零余量下限** ⇒ 任何把文件移出面外的动作都当场红。
  // 966 是**批 102 当时**量的数，评审批次 101 复算出 970 ⇒ 那 4 格余量正好把上面这句话变成假的：
  // 划进一个吃掉 4 个载体的第三方前缀仍然全绿（评审 B2）。现在钉在本批实测值 972。
  // 代价说明白：这是一条**随面长大要往上抬**的线，新增载体文件的那一批要顺手把它 +N —— 抬数字是例行动作，
  // "这些文件为什么该离面"才是要人写的判断（复算命令见账本 §7.115）。
  assert.ok(preOnly >= 972, `非第三方的载体候选面（only 之前）${preOnly} < 基线 972 ⇒ THIRD_PARTY 变宽 / 面谓词变窄 / 载体被删，三者都要重新对账；若只是新增了一批载体文件，就把这个数抬到新实测值`)
  assert.equal(scanned + unreadable + nul + excluded, trackedFace, '面不闭合 ⇒ 有文件既没被扫也没被记账')
  const keep = sites.filter(s => CFG_SHAPES.has(s.name))
  if (process.env.SECRET_DUMP) {
    console.error(`N5 scanned=${scanned} byExt=${JSON.stringify(byExt)} 命中=${keep.length}`
      + `｜excluded=${excluded} unreadable=${unreadable} nul=${nul} trackedFace=${trackedFace}\n` + keep.map(s => '  ' + fmt(s)).join('\n'))
  }
  // scope:'none' ⇒ 这一面**不认文件名、也不认 #[cfg(test)]**：配置文件里出现凭据形状没有合法用途，
  // 所以不给"证明这是夹具"那条通道。要放占位符就写成模板槽 ${...} / <...> / 全 x —— PH 守卫本来就
  // 排掉那几种（这是 N5 与 N3 的差别，也是它敢做零位线的原因）。
  assert.deepEqual(keep.map(fmt), [],
    `配置/CI 载体里出现 ${keep.length} 处"名字+值"形态的凭据 ⇒ 移进 keyring/env，并**轮换那把 key**（进了 git 历史就当已泄露）`)
})

test('A1「整文件只进测试构建」这条判定要有真对照组 —— 它只会多认夹具，所以"该 false 的没 false"才是危险方向', () => {
  // 名单 = 这条判定在**当前全仓 Rust 面**上认出的完整集合。门挂在父文件的 `#[cfg(test)] mod xxx;` 上
  // （批 191 补了顶层普通模块的 `lib.rs`/`main.rs` 候选之后，`feature_verify` / `real_machine_verify` 才认得出来）。
  // 上一版只点了其中几件 ⇒ 实测"从名单里删掉一件"后 A1 照绿 = 守卫可以被悄悄拆掉；下面改成与识别集**双向**对账。
  const TEST_ONLY = [
    'src-tauri/crates/yeli-core/src/ai_chat/anthropic_body/tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/harness_prompt/tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/merged_tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/task_tools/action_tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/task_tools/tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/tool_sweep.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/tool_sweep_body.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/tools/recall_tool/tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/turn_persist/immune_tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/turn_persist/tests.rs',
    'src-tauri/crates/yeli-core/src/anima/commands/tests.rs',
    'src-tauri/crates/yeli-core/src/anima/db/late/archive_migration_tests.rs',
    'src-tauri/crates/yeli-core/src/anima/e2e.rs',
    'src-tauri/crates/yeli-core/src/anima/memory_book/tests.rs',
    'src-tauri/crates/yeli-core/src/chat_history/tests.rs',
    'src-tauri/crates/yeli-core/src/companion_smoke.rs',
    'src-tauri/crates/yeli-core/src/companion_smoke_body.rs',
    'src-tauri/crates/yeli-core/src/config/tests.rs',
    'src-tauri/crates/yeli-core/src/feature_verify.rs',
    'src-tauri/crates/yeli-core/src/keyring/tests.rs',
    'src-tauri/crates/yeli-core/src/media/live_probe.rs',
    'src-tauri/crates/yeli-core/src/media/mock.rs',
    'src-tauri/crates/yeli-core/src/media/video/tests.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/acp/smoke.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/agent_registry/detection/tests.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/claude_cli/tests.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/claude_cli/background/tests.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/process_manager/tests.rs',
    'src-tauri/crates/yeli-core/src/anima/spontaneous/tests.rs',
    'src-tauri/crates/yeli-core/src/real_machine_verify.rs',
    'src-tauri/crates/yeli-core/src/runtime/context/tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/turn/tool_set_tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/turn/meter_tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/cua_goal/acl_gate_tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/cua_goal/tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/mcp_connection/tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/mcp_connection/tests/fixtures.rs',
    'src-tauri/crates/yeli-core/src/runtime/mcp_connection/tests/reader.rs',
    'src-tauri/crates/yeli-core/src/runtime/session/cua_recovery_tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/session/listener_tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/session/tests.rs',
    'src-tauri/crates/yeli-core/src/runtime/turn/tests.rs',
    'src-tauri/crates/yeli-core/src/session_loop/perception/snapshot/care_dedupe_tests.rs',
    'src-tauri/crates/yeli-core/src/session_loop/perception/snapshot/screen_tests.rs',
    'src-tauri/crates/yeli-core/src/skill_evolution/tests.rs',
    'src-tauri/src/drift_guard.rs',
    'src-tauri/src/acl/tests/checks.rs',
    'src-tauri/src/acl/tests/mod.rs',
    'src-tauri/src/rpc/tests/task_store.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/task_store/tests.rs',
    'src-tauri/crates/yeli-core/src/orchestrator/task_store/verification_tests.rs',
    'src-tauri/crates/yeli-core/src/db_merge/concurrency_tests.rs',
    'src-tauri/crates/yeli-core/src/db_merge/copy_values_tests.rs',
    'src-tauri/crates/yeli-core/src/db_merge/schema_tests.rs',
    'src-tauri/crates/yeli-core/src/db_merge/startup_tests.rs',
    'src-tauri/crates/yeli-core/src/db_merge/test_kit.rs',
    'src-tauri/crates/yeli-core/src/db_merge/tests.rs',
    // 2026-12-07 阶段四 Commit 2/1：IM 模块测试支撑整文件只进测试构建（父声明 `#[cfg(test)] mod tests;` / `mod test_doubles;`）
    'src-tauri/crates/yeli-core/src/im/router/tests.rs',
    'src-tauri/crates/yeli-core/src/im/test_doubles.rs',
    'src-tauri/crates/yeli-core/src/im/mock_net.rs', // Commit 2：本地 mock HTTP/WS 服务器，父声明 `#[cfg(test)] mod mock_net;`
    // 2026-12-07 阶段四 Commit 2/3：渠道适配器 / 生命周期 / RPC 控制面的整文件测试模块（父声明 `#[cfg(test)] mod tests;`）
    'src-tauri/crates/yeli-core/src/im/channels/qq/tests.rs',
    'src-tauri/crates/yeli-core/src/im/channels/wechat/adapter/tests.rs',
    'src-tauri/crates/yeli-core/src/im/channels/wechat/ilink/tests.rs',
    'src-tauri/crates/yeli-core/src/im/manager/tests.rs',
    'src-tauri/crates/yeli-core/src/im/manager/tests/concurrency.rs', // 阶段四审计第一批：从 manager/tests.rs 拆出的并发治理用例（父声明 `#[cfg(test)] mod concurrency;`）
    'src-tauri/src/rpc/tests/im.rs',
    'src-tauri/src/rpc/tests/chat.rs',
    'src-tauri/src/rpc/tests/chat_history.rs',
    'src-tauri/crates/yeli-core/src/chat_history/frontend_tests.rs',
    'src-tauri/src/rpc/tests/config.rs',
    'src-tauri/src/rpc/tests/files.rs',
    'src-tauri/src/rpc/tests/media.rs',
    'src-tauri/src/rpc/tests/mod.rs',
    'src-tauri/src/rpc/tests/provider.rs',
    'src-tauri/src/rpc/tests/routing.rs',
    'src-tauri/src/rpc/tests/wire.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/e2e_tests/basics.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/e2e_tests/flows.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/e2e_tests/mod.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/integration_tests/mock_stream.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/integration_tests/mod.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/integration_tests/probe_behaviors.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/integration_tests/probe_golden.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/integration_tests/stream_usage_tests.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/tests/classify_and_request_body.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/tests/emotion_and_header.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/tests/injection_and_stripper.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/tests/mod.rs',
    'src-tauri/crates/yeli-core/src/ai_chat/stream/tests/step_and_messages.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/batch_and_doom.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/budget_fuse.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/dispatch_bash_and_ask.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/dispatch_gates.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/feedback_golden.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/mod.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/sliding_window.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/source_anchors.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/tool_contract.rs',
    'src-tauri/crates/yeli-core/src/runtime/agent_loop/tests/tool_limits_and_danger.rs',
  ].sort()
  // 真产品模块当**对照组**：它们和上面那些文件同目录树、同样有 `#[cfg(test)] mod tests`，
  // 唯一区别是"父声明没有 gate 整个文件"⇒ 判成 true 就等于给 N 面开一个"往里种凭据不报"的洞。
  const PROD = [
    'src-tauri/crates/yeli-core/src/media/client.rs',
    'src-tauri/crates/yeli-core/src/anima/spontaneous.rs',
    'src-tauri/crates/yeli-core/src/chat_history.rs',
  ]
  const cache = new Map()
  const missing = TEST_ONLY.filter((f) => !isTestOnlyFile(f, rsForScope, cache))
  assert.deepEqual(missing, [], `${missing.length}/${TEST_ONLY.length} 个整文件测试模块没被认出来（${missing.join(', ')}）⇒ 父声明链又断了，#25 的残留会回来`)
  const washed = PROD.filter((f) => isTestOnlyFile(f, rsForScope, cache))
  assert.deepEqual(washed, [], `真产品模块被判成"只进测试"：${washed.join(', ')} ⇒ N2/N3 的零位线可以往里塞凭据而不报`)

  // `a/b/mod.rs` 那一支候选今天在全仓 **0 个实例** ⇒ 名单证不到它：实测把那一支的判断整个作废，A1 照绿。
  // 用假 reader 造形状（`isTestOnlyFile` 的读文件是注入式参数，正好可以拿真实现判假树），
  // 正例给"认得出"、反例给"父侧没 gate 就不许认" —— 两个方向各一次，别让死代码顶着"有对照组"的名字。
  const modShape = (parentBody) => isTestOnlyFile('p/q/deep/mod.rs',
    (rel) => (rel === 'p/q/mod.rs' ? parentBody : null), new Map())
  assert.equal(modShape('#[cfg(test)]\nmod deep;\n'), true,
    '`mod.rs` 形状的整文件测试模块认不出来 ⇒ 那一支候选是死代码，将来出现实例时会重新误报')
  assert.equal(modShape('mod deep;\n'), false,
    '父侧没有 `#[cfg(test)]` 也判成"只进测试" ⇒ 这一支在往危险方向偏')

  // 双向对账的第一侧（名单被悄悄减负 / 新模块没登记）：识别集用**同一份实现**、走 scan 的同一个面重算。
  // 认出来却不在名单里 ⇒ 要么真新增了整文件测试模块（把它列进来，让"谁不进产物"是一份可评审的清单），
  // 要么有人删名单拆守卫 —— 两种都必须由人做一次明确决定，不能静默通过。
  const rustFace = trackedFiles().filter((f) => extname(f) === '.rs' && !inScope(THIRD_PARTY, f))
  const derived = rustFace.filter((f) => isTestOnlyFile(f, rsForScope, cache)).sort()
  const extra = derived.filter((f) => !TEST_ONLY.includes(f))
  const stale = TEST_ONLY.filter((f) => !derived.includes(f))
  assert.deepEqual([extra, stale], [[], []],
    `名单与识别集不符：未登记 ${extra.join(', ') || '（无）'}；名单里已不成立 ${stale.join(', ') || '（无）'}`)

  // 接线的行为证据：把一条密钥形状**在运行时拼装**后整份灌进两个真实存在的文件的正文。
  // ⚠️ 不许把字面写进仓 —— N3 扫的是全仓被跟踪文本，锚自己也在面里（第一百九十三批就是这么红的）。
  // 正文里刻意不写 `#[cfg(test)]` ⇒ `#[cfg(test)]` 区间那一支覆盖不到这个站点，能把它划成夹具的
  // 只剩"父声明链"那一项 ⇒ 摘掉接线，这一格必红；反过来同一份正文放进真产品模块必须仍然报产品。
  const BODY = 'fn injected() { let k = "' + ['sk', 'k'.repeat(24)].join('-') + '"; }\n'
  const FIXTURE_TEST_ONLY = 'src-tauri/crates/yeli-core/src/anima/e2e.rs'
  const FIXTURE_PROD = 'src-tauri/crates/yeli-core/src/chat_history.rs'
  const { sites, scanned } = scan(null, new Set(['.rs']),
    { scope: 'rust', sources: new Map([[FIXTURE_TEST_ONLY, BODY], [FIXTURE_PROD, BODY]]) })
  const at = (f) => sites.filter(s => s.file === f)
  assert.ok(scanned > 100 && at(FIXTURE_TEST_ONLY).length === 1 && at(FIXTURE_PROD).length === 1,
    `注入没进面（scanned=${scanned}，夹具站点 ${at(FIXTURE_TEST_ONLY).length}/${at(FIXTURE_PROD).length}）⇒ 夹具是空的，0 命中不等于安全`)
  assert.equal(at(FIXTURE_TEST_ONLY)[0].scoped, true,
    '#25 的现症形状回来了：整文件只进测试的模块被当成产品站点报 ⇒ scoped 里的接线被摘掉了')
  assert.equal(at(FIXTURE_PROD)[0].scoped, false,
    '同一条字面在真产品模块里被划成夹具 ⇒ 接线在往危险方向偏（N 面可以往里塞凭据而不报）')
})

test('A2「路径像测试」那一支要有行为证据 —— 它只吃非 Rust 夹具，两半子谓词各由一枚夹具单独证（账本 §7.214 在册）', () => {
  // 在册原文（§7.214）：`scoped` 的第一个析取项
  //   `useScope === 'full' && isTestScopedPath(f)`（路径豁免那一支）**无牙** —— 把它改成常量假
  //   ⇒ 当时实测 6/6 照绿，原因是 §7.214 当时量到的 12 处站点**全在 `.rs`**、无一靠路径豁免
  //   （Rust 站点走 `#[cfg(test)]` 区间 / 整文件测试那一支）。**那是那一次量到的数，不是常量。**
  // 本批先复现、再装牙。复现口径（**gitignored 一次性探针、非耐用入口**：本地要把它重建出来才跑得动）：
  //   把本文件拷进 `node_modules/`，只把第一析取项改常量假、并把 `./lib-test-scope.mjs` 换成绝对
  //   `file:///…` 说明符（副本住在 `node_modules/` 下，相对 import 解析不到），再 `node <副本>`
  //   ⇒ 当时读数 `tests 6 / pass 6 / fail 0 / EXIT=0`（**不响** = 确认没牙）。⚠️ 别用 `node --test`
  //   —— 它按设计跳过 `node_modules`，只会跑出"空输出"。
  // 方向 = **响亮假阳性**（摘掉它 ⇒ 前端钉脱敏的夹具被当产品码报），不是洗白；但"不会红"的防线等于没有，
  // 所以按 A1 那套量法补：**注入夹具 + 面下限 + 空夹具哨兵**。
  // ⚠️ `isTestScopedPath` 里是**两个**子谓词（目录段 `(tests?|__tests__|mocks?)/` 与文件名尾 `*.test.*`）
  //    且对同一路径是**或**的关系 ⇒ 两半必须各有自己的一枚夹具，否则后一半会被前一半替掉：
  //    · 目录那一半单独承重：`tests/mocks/tauri-core.ts`（路径段 ∈ `tests/mocks`，文件名尾**不是** `*.test.*`）；
  //    · 文件名尾那一半单独承重：`scripts/*.test.mjs`（路径段不是 `tests/` ⇒ **只有文件名尾**能豁免它；
  //      本批现测 45 个这样的文件（复算：`git ls-files` 过「命中文件名尾 ∧ 不命中目录段」）。
  //    ⚠️ 两枚都必须选"只命中一半"的文件：拿 `tests/unit/api/config.test.ts` 当目录那枚不行
  //      —— 它的 basename 也命中文件名尾，于是**文件名尾支替目录支把牙吃掉**（本批第一版就是这么漏的，
  //      与评审 R3 指出的"目录支替文件名支吃牙"是同一个病的两个方向）。
  // ⚠️ 为什么必须用**非 Rust**文件：第二个析取项带 `isRust` ⇒ 对 `.ts`/`.mjs`/`.vue` 恒假，
  //    路径这一支是它们**唯一**能拿到夹具豁免的通道（取 `.rs` 会走区间/父声明链，证不到它）。
  const BODY = 'const k = "' + ['sk', 'k'.repeat(24)].join('-') + '"\n'   // 运行时拼装 ⇒ 字面不进仓
  const FIX_DIR = 'tests/mocks/tauri-core.ts'       // 路径段 ∈ tests/mocks ⇒ **只**目录段命中
  const FIX_NAME = 'scripts/config-keys.test.mjs'   // 路径段不是 tests/ ⇒ **只**文件名尾命中
  const FIX_PROD = 'src/api/fs.ts'                  // 同面、同扩展名，两半都不命中
  const { sites, scanned } = scan(CODE_DIRS, CODE_EXT,
    { byTestScope: true, sources: new Map([[FIX_DIR, BODY], [FIX_NAME, BODY], [FIX_PROD, BODY]]) })
  const at = (f) => sites.filter(s => s.file === f)
  const n = (f) => at(f).length
  // 空夹具哨兵 + 面下限：注入通道被忽略、或面塌了 ⇒ 这一格红（不是"0 命中 = 安全"）
  assert.ok(scanned > 300 && n(FIX_DIR) === 1 && n(FIX_NAME) === 1 && n(FIX_PROD) === 1,
    `注入没进面（scanned=${scanned}，夹具站点 ${n(FIX_DIR)}/${n(FIX_NAME)}/${n(FIX_PROD)}）⇒ 夹具是空的，0 命中不等于安全`)
  assert.equal(at(FIX_DIR)[0].scoped, true,
    '目录段 `tests/` 那一半没判成夹具 ⇒ 摘掉"或"里的目录支会在这里红而不是静默放过')
  assert.equal(at(FIX_NAME)[0].scoped, true,
    '文件名尾 `*.test.*` 那一半没判成夹具（只有目录支命中它）⇒ 单改文件名子谓词会在这里红')
  assert.equal(at(FIX_PROD)[0].scoped, false,
    '路径不像测试的产品 TS 被划成夹具 ⇒ 路径谓词被放宽（把真产品码洗成夹具）')
})
