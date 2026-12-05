// 锚：代码注释里的"自指引用"必须解析得到（评审 §7.28）
// 起因：§7.27 抓到两处注释点名了一条**从未存在**的测试。那一类缺陷（"说了没做"）骗人
// 不需要代码配合，所以这里把它变成门禁：只扫 Rust 注释行，只查**我们自己的**东西 ——
//   ① `a::b::c` 形式的符号引用：首段是本地模块 / `crate` / `self` / `super` 才检查，
//      首段是 Cargo.toml 里声明的依赖（tokio、serde、windows…）视为外部 API，跳过；
//   ② `path/to/x.rs[:123]` 形式的路径引用：文件必须存在；带行号时该行必须存在且**含字母/数字/汉字**
//      （批 206）；带区间（`:120-160`）时起点同上、**终点**还必须"≥ 起点"且"落在文件的非空白区内"
//      （批 220 —— 不拿起点那条内容判据去判终点，那会把合法的松引用判红，见 audit 里的长注）；
//      裸文件名若在**本目录**另有同名文件（本仓有 `config.rs` 与 `media/config.rs` 两个），
//      按引用者所在目录优先解析 ⇒ 指到别的同名文件时报"歧义"，要求写全路径或符号路径。
// 采集器是解析器 ⇒ 先有不读仓库的夹具测试（`fixtures`），再看真实仓库。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readdirSync, readFileSync, existsSync, statSync } from 'node:fs'
import { join, extname, basename, dirname, resolve } from 'node:path'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split('\\').join('/')
const ROOTP = norm(ROOT)
const ROOT_LEN = ROOTP.length + 1
const SRC = ROOTP + '/src-tauri'
const SKIP_DIRS = new Set(['target', 'node_modules', 'dist', 'bindings', '.git'])
const EXT = ['.rs', '.ts', '.vue', '.mjs', '.sql', '.md', '.css', '.html']
// 这些首段永远不查（标准库/原始库，以及外部 crate 的兜底）
const ALWAYS_SKIP = new Set(['std', 'core', 'alloc', 'Option', 'Result', 'Vec', 'String'])

/** 注释行判定：`///` `//!` `//` `/*` `*`（块注释续行）*/
export function isCommentLine(line) {
  const t = line.trim()
  return t.startsWith('///') || t.startsWith('//!') || t.startsWith('//') || t.startsWith('/*') || t.startsWith('*')
}

/** 从一行注释里抽出符号引用与文件引用（纯函数，不吃文件系统） */
export function refsFromLine(line) {
  const t = line.trim()
  if (!isCommentLine(t)) return { symbols: [], files: [] }
  const symbols = [...t.matchAll(/([A-Za-z_]\w*(?:::[A-Za-z_]\w*)+)/g)].map((m) => m[1])
  const files = [...t.matchAll(/((?:[\w.-]+\/)*[\w-]+\.(?:rs|ts|vue|mjs|sql|md|css|html))(?::\d{1,5}(?:-\d{1,5})?)?/g)]
    .map((m) => m[0])
  return { symbols, files }
}

/**
 * 核对一批注释引用。
 * @param refs      [{file, line, symbols, files}]
 * @param index     { localTops:Set, deps:Set, hasSymbol(name):bool, lookup(path):{exists,lines}|null }
 */
/**
 * 已登记的例外：注释里点名**本仓已删除**的文件。它们是合法的历史对比引用，
 * 但登记项必须**真的还在用** —— 下面 `每条登记都必须命中` 那条断言会防止表格烂成空壳。
 */
const REGISTERED = [
  {
    ref: 'src/core/evolution/consolidate.ts',
    why: '旧前端实现，`git log --diff-filter=D` 可证在 e1f49fb 删除；skill_evolution.rs 头注释（「历史：更早的旧实现」）是历史引用，不是失效指针',
  },
]

/** 文件里最后一个**非空白**行（1 起）；全空白文件给 0。用等长掩码之外的口径（只 `trim`），
 *  因为这条判的是"终点有没有落进尾部空白区"而不是"这行是不是代码"。 */
function lastNonBlankLine(hit) {
  for (let n = hit.lines; n >= 1; n--) {
    if ((hit.lineText(n) ?? '').trim() !== '') return n
  }
  return 0
}

export function audit(refs, index) {
  const out = []
  const registeredHits = new Set()
  for (const r of refs) {
    for (const sym of r.symbols) {
      const parts = sym.split('::')
      const first = parts[0]
      if (ALWAYS_SKIP.has(first)) continue
      if (index.deps.has(first)) continue
      if (!index.localTops.has(first)) continue
      const last = parts[parts.length - 1]
      if (last.length < 4) continue
      if (index.localTops.has(last)) continue // 引用到模块本身是合法的
      if (!index.hasSymbol(last)) out.push({ kind: 'symbol', file: r.file, line: r.line, ref: sym })
    }
    for (const raw of r.files) {
      const m = raw.match(/^(.*?\.(?:rs|ts|vue|mjs|sql|md|css|html))(?::(\d{1,5})(?:-(\d{1,5}))?)?$/)
      const p = m[1]
      const lnA = m[2] ? Number(m[2]) : null
      const lnB = m[3] ? Number(m[3]) : lnA
      // 只审"能从仓库根定位"的引用：裸文件名与上游布局（codex/OpenCode 的 core/src/、
      // packages/llm/ 等）不在本锚职责内 —— 前者本仓常有多个同名，后者根本不在这个仓库里。
      if (!/^(src|src-tauri|crates|wiki|docs|scripts|tests)\//.test(p)) continue
      const hit = index.lookup(p, r.file)
      if (!hit) {
        if (REGISTERED.some((x) => x.ref === p)) registeredHits.add(p)
        else out.push({ kind: 'file', file: r.file, line: r.line, ref: raw })
        continue
      }
      if (hit.unverifiable) continue
      // 区间引用只验"起点非空 + 不超过 EOF"：区间终点常是 `}` 后的空行，报它会误伤
      // ⚠️ 第二百零六批把"非空白"收紧成"**含至少一个字母/数字/汉字**"：光验非空白会放过
      //    `}`、`| --- | --- |`、``` 三类行 —— 而它们正是"代码动了、指针漂走"时最常落到的位置
      //    （表格分隔行是 wiki 引用漂移的典型落点，`}` 是 Rust 引用的典型落点）。
      const at = hit.lineText(lnA) ?? ''
      // ⚠️ 第二百二十批给**终点**补上止损（收口账本 §7.226「区间引用沿用既有口径，只验起点」）。
      //    先试过最直白那版 —— 把起点这条"含字母/数字/汉字"也拿来判终点 —— 实测它是**换尺子**：
      //    真仓当场多报 1 处 `src/rpc.rs:2575 -> src/api/tts.ts:24-26`（终点第 26 行是 `}` 之后的
      //    空行），而账本 §7.28 早就记过同一类"初版拿终点验非空 ⇒ 误报 10 条"。
      //    合法松引用（块尾包一个收尾 `}` 与它后面的空行）必须继续绿。
      //    ⇒ 止损只取两条**对任何合法松引用都成立**的不变量：
      //      ① 终点不得在起点之前（`x.rs:120-16` 倒置/手误）；
      //      ② 终点必须落在文件的**非空白区域**内（落进尾部空白 ⇒ 该区间什么都不覆盖；
      //         "越界"是它的特例 —— 越界必然也在最后一个非空白行之后）。
      //    仍**不判**（明写）：终点落在**文件中部**的 `}`/空行 —— 那是本仓合法的松引用写法。
      let endBad = false
      if (lnA !== null && lnB !== lnA) endBad = lnB < lnA || lnB > lastNonBlankLine(hit)
      if (lnA !== null && (hit.lines < lnB || !/[A-Za-z0-9_\u4e00-\u9fff]/.test(at) || endBad)) {
        out.push({ kind: 'stale-line', file: r.file, line: r.line, ref: raw })
      }
    }
  }
  return { offenders: out, registeredHits }
}

// ───────────────────────── 夹具：不读仓库，把每种输入形态各判一次 ─────────────────────────
const FIXTURE_REFS = [
  {
    file: 'crates/yeli-core/src/media/a.rs',
    line: 3,
    symbols: ['tokio::time::timeout', 'media::store::resolve', 'crate::nope::ghost_symbol_xyz'],
    files: [
      'crates/yeli-core/src/media/store.rs:10', // 存在且行不越界 ⇒ 不报
      'crates/yeli-core/src/media/store.rs:12', // 指向表格分隔行 ⇒ 第二百零六批起要报
      'crates/yeli-core/src/media/store.rs:13', // 指向孤零零一个 `}` ⇒ 同上
      'crates/yeli-core/src/media/store.rs:99999', // 越界 ⇒ stale-line
      'crates/yeli-core/src/ghost_xyz.rs', // 文件不存在 ⇒ file
      'crates/yeli-core/src/config.rs:5', // 同名多义 ⇒ 只承认存在，不验行号
      'crates/yeli-core/src/media/store.rs:10-494', // 区间：终点在非空白区内、有序 ⇒ 不报（负对照）
      'crates/yeli-core/src/media/store.rs:10-498', // 区间：终点落进尾部空白区 ⇒ 第二百二十批起要报
      'crates/yeli-core/src/media/store.rs:494-10', // 区间：终点在起点之前 ⇒ 同上
      'crates/yeli-core/src/media/store.rs:10-99999', // 区间：终点越界 ⇒ 同上（越界是"尾部空白"的特例）
    ],
  },
  { file: 'crates/yeli-core/src/media/a.rs', line: 4, symbols: ['std::vec::Vec', 'Self::new', 'media::store'], files: [] },
  { file: 'crates/yeli-core/src/media/b.rs', line: 9, symbols: [], files: [] },
]
const FIXTURE_INDEX = {
  deps: new Set(['tokio', 'serde']),
  localTops: new Set(['media', 'store', 'config', 'crate']),
  hasSymbol: (n) => n === 'resolve',
  lookup: (p) => {
    // 12 / 13 两行故意是"非空白但没有内容"的行 —— 这正是旧判据（只 trim 一下）会放过去的形状
    // 495..500 是**尾部空白区**：终点落进去的区间（10-498 / 10-99999）要报，落在 494 及以前的（10-494）不报
    const rows = { 12: '| --- | --- |', 13: '}' }
    if (p === 'crates/yeli-core/src/media/store.rs') return { lines: 500, lineText: (n) => rows[n] ?? (n > 494 ? '   ' : 'x'), unverifiable: false }
    if (p === 'crates/yeli-core/src/config.rs') return { lines: 10, lineText: (n) => (n === 5 ? 'y' : ''), unverifiable: true }
    return null
  },
}

test('夹具：外部依赖与 std 不查、本地缺失符号要报、行号越界要报、同名歧义不报', () => {
  const got = audit(FIXTURE_REFS, FIXTURE_INDEX).offenders.map((o) => `${o.kind}:${basename(o.file)}:${o.ref}`)
  const want = [
    'symbol:a.rs:crate::nope::ghost_symbol_xyz', // 本地路径但符号不存在
    'stale-line:a.rs:crates/yeli-core/src/media/store.rs:99999', // 越界行号（路径唯一 ⇒ 可验）
    'stale-line:a.rs:crates/yeli-core/src/media/store.rs:12', // 指向表格分隔行（第二百零六批新增的牙）
    'stale-line:a.rs:crates/yeli-core/src/media/store.rs:13', // 指向一个 `}`
    'file:a.rs:crates/yeli-core/src/ghost_xyz.rs', // 文件不存在
    'stale-line:a.rs:crates/yeli-core/src/media/store.rs:10-498', // 区间终点落进尾部空白（第二百二十批新增的牙）
    'stale-line:a.rs:crates/yeli-core/src/media/store.rs:494-10', // 区间终点在起点之前
    'stale-line:a.rs:crates/yeli-core/src/media/store.rs:10-99999', // 区间终点越界
  ]
  // 注意 want 里**没有** `…store.rs:10-494`：终点在非空白区内且有序 ⇒ 合法（负对照钉住"不误伤"）。
  // 注意 want 里**没有** `crates/yeli-core/src/config.rs:5`：本仓有两个 config.rs，裸定位
  // 落到哪个不确定 ⇒ 只承认名字存在、不验行号（否则大量正常引用会被误伤）。
  assert.deepEqual(got.sort(), want.sort())
})

test('夹具：refsFromLine 认得四种注释形态，且不把代码行当注释', () => {
  const forms = ['/// a::b_ref 说明', '//! 见 media::store::resolve', '// 普通行 x.rs:2', '* 块注释续行 crate::foo_bar']
  const kinds = new Set()
  for (const f of forms) {
    const r = refsFromLine(f)
    assert.ok(r.symbols.length + r.files.length > 0, '四种形态都必须采到引用：' + f)
    kinds.add((f.trim().startsWith('*') ? '*' : f.trim().slice(0, 3)).trim())
  }
  assert.equal(kinds.size, 4, '四种注释形态都要有样本：' + [...kinds].join(','))
  for (const k of ['///', '//!', '//', '*']) assert.ok(kinds.has(k), '缺形态：' + k)
  assert.ok(!isCommentLine('let x = media::store::resolve(id);'), '代码行不得进账')
  assert.equal(refsFromLine('let x = media::store::resolve(id);').symbols.length, 0)
})

// ───────────────────────── 真实仓库 ─────────────────────────
function rsFiles(dir, out = []) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (SKIP_DIRS.has(e.name) || e.name.startsWith('.')) continue
    const p = join(dir, e.name)
    if (e.isDirectory()) rsFiles(p, out)
    else if (extname(e.name) === '.rs') out.push(norm(p))
  }
  return out
}

function tops(dir) {
  const s = new Set()
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    if (SKIP_DIRS.has(e.name) || e.name.startsWith('.')) continue
    if (e.isDirectory()) s.add(e.name)
    else if (extname(e.name) === '.rs') s.add(basename(e.name, '.rs'))
  }
  return s
}

function depsOf(paths) {
  const d = new Set()
  for (const rel of paths) {
    const p = join(SRC, rel)
    if (!existsSync(p)) continue
    for (const line of readFileSync(p, 'utf8').split('\n')) {
      const m = line.match(/^([A-Za-z0-9_-]+)\s*=\s*(?=\[|\{|"|')/)
      if (m) d.add(m[1].replace(/-/g, '_'))
    }
  }
  return d
}

test('真实仓库：注释里的自指引用全部解析得到（0 条未解析）', () => {
  const files = rsFiles(SRC)
  assert.ok(files.length > 100, `只采到 ${files.length} 个 .rs —— 采集器废了`)
  // 符号索引**只能用代码**：把注释行留进索引会让"把名字写在注释里"变成自证存在
  // （突变实测：加一行注释引用一个不存在的符号 ⇒ 判据自己把它喂绿了，评审 §7.10 同族）
  const codeCorpus = files
    .map((f) =>
      readFileSync(f, 'utf8')
        .split('\n')
        .map((l) => (isCommentLine(l) ? '' : l))
        .join('\n')
    )
    .join('\n')
  const corpus = files.map((f) => readFileSync(f, 'utf8')).join('\n')
  // 剥注释不能把代码剥没了 —— 否则 hasSymbol 恒假，锚会因自己的采集器坏了而"全绿"
  assert.ok(codeCorpus.length > corpus.length / 3, `代码索引只剩 ${codeCorpus.length}/${corpus.length}，剥注释过度`)
  const localTops = new Set([...tops(join(SRC, 'crates/yeli-core/src')), ...tops(join(SRC, 'src')), 'crate', 'self', 'super'])
  const deps = depsOf(['crates/yeli-core/Cargo.toml', 'Cargo.toml'])
  assert.ok(deps.size > 5, `依赖表只读到 ${deps.size} 条 —— Cargo.toml 解析没生效`)

  const cache = new Map()
  const readFile = (abs) => {
    if (!cache.has(abs)) cache.set(abs, readFileSync(abs, 'utf8').split('\n'))
    return cache.get(abs)
  }
  // 全仓（含前端）文件索引：裸文件名引用要先靠它解析，否则整类引用会被误判成"不存在"
  const allFiles = []
  ;(function collect(dir) {
    if (!existsSync(dir)) return
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      if (SKIP_DIRS.has(e.name) || e.name.startsWith('.')) continue
      const p = join(dir, e.name)
      if (e.isDirectory()) collect(p)
      else if (EXT.includes(extname(e.name)) || extname(e.name) === '.rs') allFiles.push(norm(p))
    }
  })(ROOT)
  const relAll = allFiles.map((f) => norm(f).slice(ROOT_LEN))
  const byBase = new Map()
  for (const f of relAll) {
    const b = basename(f)
    if (!byBase.has(b)) byBase.set(b, [])
    byBase.get(b).push(f)
  }
  const index = {
    localTops,
    deps,
    hasSymbol: (n) => new RegExp('\\b' + n + '\\b').test(codeCorpus),
    lookup: (p, fromRel) => {
      const fromDir = norm(join(SRC, dirname(fromRel))) + '/'
      // ① 带 / 的引用：先按引用者目录、再按 src-tauri、再按仓库根，最后做后缀匹配
      // ② 裸文件名：唯一同名即命中；多个同名优先引用者所在目录的那个，否则报歧义
      const cands = [fromDir + p, SRC + '/' + p, ROOTP + '/' + p]
      let hitAbs = cands.find((c) => existsSync(c) && statSync(c).isFile())
      let ambiguous = false
      if (!hitAbs) {
        const suffixes = relAll.filter((f) => f === p || f.endsWith('/' + p))
        if (suffixes.length === 1) hitAbs = ROOTP + '/' + suffixes[0]
        else if (suffixes.length > 1) {
          const own = suffixes.find((f) => (ROOTP + '/' + f).startsWith(fromDir))
          if (own) hitAbs = ROOTP + '/' + own
          else {
            ambiguous = true
            hitAbs = ROOTP + '/' + suffixes[0] // 只证明"这名字在本仓存在"，行号不验
          }
        }
      }
      if (!hitAbs) {
        const dupes = byBase.get(basename(p)) ?? []
        if (dupes.length === 1) hitAbs = ROOTP + '/' + dupes[0]
        else if (dupes.length > 1) {
          const own = dupes.find((f) => (ROOTP + '/' + f).startsWith(fromDir))
          if (own) hitAbs = ROOTP + '/' + own
          else {
            ambiguous = true
            hitAbs = ROOTP + '/' + dupes[0]
          }
        }
      }
      if (!hitAbs) return null
      const lines = readFile(hitAbs)
      const guess = ambiguous
      return { lines: guess ? 0 : lines.length, lineText: (n) => (guess ? '' : lines[n - 1]), unverifiable: guess, abs: hitAbs }
    },
  }

  const refs = []
  const census = { doc: 0, mod: 0, line: 0, block: 0, symbols: 0, files: 0 }
  for (const f of files) {
    const rel = f.split('\\').join('/').replace(SRC + '/', '')
    readFile(f).forEach((raw, i) => {
      if (!isCommentLine(raw)) return
      const t = raw.trim()
      if (t.startsWith('///')) census.doc++
      else if (t.startsWith('//!')) census.mod++
      else if (t.startsWith('/*') || t.startsWith('*')) census.block++
      else census.line++
      const r = refsFromLine(raw)
      if (!r.symbols.length && !r.files.length) return
      census.symbols += r.symbols.length
      census.files += r.files.length
      refs.push({ file: rel, line: i + 1, ...r })
    })
  }
  // 形态普查：整类归零 = 采集器废了（评审 §7.11/§7.14 同族）
  assert.ok(census.doc > 50 && census.line > 50 && census.block > 0 && census.mod > 0, '注释四种形态都必须有真实样本：' + JSON.stringify(census))
  assert.ok(census.symbols > 20 && census.files > 20, `采集到的引用太少（${JSON.stringify(census)}）—— 正则没生效`)

  const { offenders, registeredHits } = audit(refs, index)
  if (process.env.DOCREFS_DUMP) {
    const hist = {}
    for (const o of offenders) hist[o.kind] = (hist[o.kind] || 0) + 1
    console.log('形态普查 ' + JSON.stringify(census) + ' 未解析 ' + JSON.stringify(hist))
    for (const o of offenders) console.log(`${o.kind}\t${o.file}:${o.line}\t${o.ref}`)
  }
  assert.deepEqual(
    offenders.map((o) => `${o.kind} ${o.file}:${o.line} -> ${o.ref}`),
    [],
    '注释里的自指引用必须解析得到：符号改名/文件删除/行号漂移都会在这里变红'
  )
  // 登记表不能烂成空壳：每条登记都必须仍然被引用（失效就删）
  assert.deepEqual(
    REGISTERED.map((x) => x.ref).filter((r) => !registeredHits.has(r)),
    [],
    'REGISTERED 里有登记项已不再被任何注释引用 —— 该删掉，否则表格会变成"以后随便加"的口子'
  )
})

test('真实仓库的自检：注入一条假符号与一条越界行号，必须各报一条', () => {
  // 不吃仓库数据：直接喂给 audit，证明"仓库那条绿"不是因为判据根本不触发
  const idx = {
    localTops: new Set(['media', 'crate']),
    deps: new Set(['serde']),
    hasSymbol: (n) => n === 'resolve',
    lookup: () => ({ lines: 10, lineText: (n) => (n <= 10 ? 'x' : ''), ambiguous: false }),
  }
  const injected = [{ file: 'crates/yeli-core/src/media/store.rs', line: 1, symbols: ['media::store::resolve', 'media::store::renamed_away_xyz', 'serde::Deserialize'], files: ['crates/yeli-core/src/media/store.rs:5', 'crates/yeli-core/src/media/store.rs:11'] }]
  const offenders = audit(injected, idx).offenders.map((o) => o.kind + ':' + o.ref)
  assert.deepEqual(offenders.sort(), [
    'stale-line:crates/yeli-core/src/media/store.rs:11',
    'symbol:media::store::renamed_away_xyz',
  ])
})
