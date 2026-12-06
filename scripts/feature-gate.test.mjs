// scripts/feature-gate.test.mjs
// 锚：非默认 cargo feature 的"谁把它编出来"必须是可 grep 的事实，不是推理（评审 §7.49，批次 43）
// 起因（实测）：CI 与本地的三条 cargo 门跑的都是**默认特性**（读 .github/workflows/ci.yml 的 run 行），
// 而 `yeli-core` 的 `semantic-embed` 不在 default 里 ⇒ `embedder.rs` 里的 `mod semantic`
// （BgeEmbedder，实测 121 行 —— 真正的语义嵌入实现，§7.46 那条"锁内做嵌入"讲的就是它的量级）
// **今天不在任何自动化里编译**。
// 本批把两个未挂门禁的构建变体都实跑了一遍，代价是量出来的不是猜的：
//   --features semantic-embed --all-targets  冷编 5m39s，0 error 0 warning
//   --no-default-features      --all-targets 冷编 46s，  0 error 0 warning
// ⇒ 今天两侧都是好的；但"今天能编译"≠"会一直能编译"——没有自动化跑它，下次改 embedder.rs 的人
//   收不到任何信号。挂不挂进 CI 是**时长决策**（5m39s 那侧尤其），所以本锚只管四件事：
//   登记必须全 / 站点数必须对 / "有人编译"这句话必须有 grep 得到的证据 / 没门禁那侧必须写理由。
// 这类洞最坏的版本不是"没覆盖"，是"注释里写着已覆盖"（§7.47 的镜像）：证据不在就是红。
// 判据一律按站点计数（不做括号匹配：`any(test, feature = "…")` 与 `not(feature = "…")` 都要数到）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const TAURI = join(ROOT, 'src-tauri')
const read = (p) => readFileSync(p, 'utf8')
const rel = (p) => p.replace(/\\/g, '/').replace(/^.*?src-tauri\//, 'src-tauri/')

/** workspace 里所有声明了包清单的 crate（vendor 的 fork 不算：它不发布，特性由上游决定） */
function crates() {
  const out = []
  const app = join(TAURI, 'Cargo.toml')
  if (existsSync(app)) out.push({ name: 'yeli', manifest: app })
  const dir = join(TAURI, 'crates')
  for (const name of readdirSync(dir)) {
    const m = join(dir, name, 'Cargo.toml')
    if (existsSync(m)) out.push({ name, manifest: m })
  }
  return out.sort((a, b) => a.name.localeCompare(b.name))
}

/** 取 Cargo.toml 里 [features] 段：{ 特性名: 值原文 }，以及 default 数组里的名字 */
function parseFeatures(src) {
  const i = src.indexOf('[features]')
  if (i < 0) return { table: {}, inDefault: [] }
  const rest = src.slice(i + '[features]'.length)
  const stop = rest.search(/^\s*\[/m)
  const block = stop < 0 ? rest : rest.slice(0, stop)
  const table = {}
  for (const line of block.split(/\r?\n/)) {
    const t = line.trim()
    if (!t || t.startsWith('#')) continue
    const m = t.match(/^([A-Za-z0-9_-]+)\s*=\s*(.+)$/)
    if (m) table[m[1]] = m[2]
  }
  const inDefault = (table.default ?? '')
    .match(/"([^"]+)"/g)
    ?.map((s) => s.replace(/"/g, '')) ?? []
  return { table, inDefault }
}

/** 遍历 Rust 源码（跳过 vendor/target/gen），按特性数 cfg 站点 */
function rustFiles(dir, acc = [], depth = 0) {
  const SKIP = new Set(['target', 'vendor', 'node_modules', 'gen', 'bindings'])
  if (depth > 8 || acc.length > 500) return acc
  for (const name of readdirSync(dir)) {
    if (SKIP.has(name)) continue
    const p = join(dir, name)
    const st = statSync(p)
    if (st.isDirectory()) rustFiles(p, acc, depth + 1)
    else if (name.endsWith('.rs')) acc.push(p)
  }
  return acc
}

/** 这个 .rs 文件属于哪个包清单（按**路径**判，不是按特性名 —— 同一特性可被两个 crate 各自声明） */
function ownerCrate(file) {
  const r = rel(file)
  const m = r.match(/^src-tauri\/crates\/([^/]+)\//)
  if (m) return m[1]
  if (r.startsWith('src-tauri/src/')) return 'yeli'
  return null
}

const RS = rustFiles(TAURI)
/** key = `crate/feature`，与登记表同一套键 —— 站点归属按文件所在 crate 算 */
const MEASURED = {}
for (const file of RS) {
  const crate = ownerCrate(file)
  if (!crate) continue
  const src = read(file).replace(/\/\/[^\n]*/g, '') // 注释里的例子不算站点
  for (const m of src.matchAll(/feature\s*=\s*"([A-Za-z0-9_-]+)"/g)) {
    const k = `${crate}/${m[1]}`
    const before = src.slice(Math.max(0, m.index - 40), m.index).replace(/\s+/g, '')
    const rec = (MEASURED[k] ??= { sites: 0, neg: 0, files: new Set() })
    rec.sites += 1
    if (before.endsWith('not(')) rec.neg += 1
    rec.files.add(rel(file))
  }
}

const UNCOVERED = '未挂门禁'

/** 语义嵌入那 121 行所在的文件（T5 只看它） */
const EMBEDDER = join(TAURI, 'crates/yeli-core/src/anima/embedder.rs')
/** Rust 注释剥掉再判 —— 本锚自己写在注释里的"旧形状"文字不能反过来把锚喂红 */
const stripCommentsRaw = (s) => s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/[^\n]*/g, '')

/**
 * 登记表。`opens`：每条都是**能在指定文件里 grep 到的字面证据**（谁会把这条特性打开）；
 * 拿不出证据就填 UNCOVERED，并在 `why` 里写清"为什么今天可以没门禁"。
 * `default:true` ⇒ 它在 crate 的 default 里，默认构建就是它的 on 侧。
 */
const REGISTERED = {
  'yeli-core/native-audio': {
    default: true, sites: 4, neg: 0, files: ['src-tauri/crates/yeli-core/src/lib.rs'],
    opens: [
      { file: 'src-tauri/crates/yeli-core/Cargo.toml', needle: 'default = ["native-audio"]' },
      { file: '.github/workflows/ci.yml', needle: 'cargo test -p yeli-core' },
    ],
    // off 侧（关掉它）是文档里让人**手跑**的绕 sherpa-onnx 链接配方，不是任何自动化命令
    offWhy: 'lib.rs:34 明写这条构建是为了隔离 0xC0000139（wiki/12:53、docs/CUA电脑操作接入设计.md 的门禁段都在教人跑它）；但没有任何自动化跑 ⇒ §7.49 实测它今天能编译（`--all-targets` 46s），要不要挂进 CI 属 CI 时长决策。',
  },
  'yeli-core/semantic-embed': {
    default: false, sites: 5, neg: 1, files: ['src-tauri/crates/yeli-core/src/anima/commands/tests.rs', 'src-tauri/crates/yeli-core/src/anima/embedder.rs'],
    opens: [
      { file: 'src-tauri/Cargo.toml', needle: 'default = ["semantic-embed"]' },
      { file: 'src-tauri/Cargo.toml', needle: 'semantic-embed = ["yeli-core/semantic-embed"]' },
    ],
  },
  'yeli-core/test-helpers': {
    // 实测 6 处 `cfg(any(test, feature = "test-helpers"))`；`test_support.rs` 里只提到名字、
    // 没有 cfg 站点（整个模块由 lib.rs 那条 cfg 门控）⇒ 登记数字一律以本锚的采集为准，别照抄 grep。
    default: false, sites: 6, neg: 0,
    files: [
      'src-tauri/crates/yeli-core/src/ai_chat/tools/image_store.rs',
      'src-tauri/crates/yeli-core/src/lib.rs',
    ],
    opens: [
      // app 壳的 dev-dependency 显式开它 —— 这才是"谁在用"的事实，不是注释
      { file: 'src-tauri/Cargo.toml', needle: 'features = ["test-helpers"]' },
      { file: '.github/workflows/ci.yml', needle: 'cargo test -p yeli --lib' },
    ],
  },
  'yeli/semantic-embed': {
    default: true, sites: 0, neg: 0, files: [],
    opens: [{ file: 'src-tauri/Cargo.toml', needle: 'default = ["semantic-embed"]' }],
    offWhy: '应用默认编译本地语义嵌入；关闭特性仅供显式轻量构建，仍保留 Hash 降级路径。',
  },
}

const key = (crate, feat) => `${crate}/${feat}`

test('1 非默认特性全集必须逐个登记（新增不登记即红，表里不许留已消失的条目）', () => {
  const actual = {}
  for (const c of crates()) {
    const { table, inDefault } = parseFeatures(read(c.manifest))
    for (const f of Object.keys(table)) {
      if (f === 'default') continue
      actual[key(c.name, f)] = inDefault.includes(f)
    }
  }
  const missing = Object.keys(actual).filter((k) => !REGISTERED[k])
  const stale = Object.keys(REGISTERED).filter((k) => !(k in actual))
  const wrongDefault = Object.keys(REGISTERED).filter(
    (k) => k in actual && REGISTERED[k].default !== actual[k],
  )
  // cfg 里出现了没在 [features] 声明过的名字 ⇒ 那条 cfg 恒假，代码是静默死代码（Cargo 只会 warn）
  const ghost = Object.keys(MEASURED).filter((k) => !(k in actual))
  // 在 default 里的特性：它的 **off 侧**默认没人构建 —— 必须写明"为什么可以不挂"，
  // 否则"默认构建覆盖了"会被误读成"这条特性两侧都有门禁"（§7.48 那类误读的镜像）。
  const noOffWhy = Object.entries(REGISTERED)
    .filter(([k, r]) => r.default && (!r.offWhy || r.offWhy.length < 20) && k in actual)
    .map(([k]) => k)
  // 下限：登记表空了/采集挂了也要红（"判据在空集上永远绿"是踩过的）
  assert.ok(Object.keys(REGISTERED).length >= 4, `登记表只剩 ${Object.keys(REGISTERED).length} 条 ⇒ 采集或表被删坏了`)
  assert.deepEqual(missing, [], `新出现的 cargo 特性没有登记谁编译它 ⇒ 静默扩大"没人编译"的面积：${missing.join(', ')}`)
  assert.deepEqual(stale, [], `登记表里有已经不存在的特性 ⇒ 该删，别让表烂成随便加的口子：${stale.join(', ')}`)
  assert.deepEqual(wrongDefault, [], `登记表的 default 布尔与 Cargo.toml 实读不符（决定"默认构建是不是它的 on 侧"）：${wrongDefault.join(', ')}`)
  assert.deepEqual(ghost, [], `源码里有 cfg(feature = "…") 用的名字没在任何包的 [features] 里声明 ⇒ 该分支恒不编译（拼错的特性名不会报错）：${ghost.join(', ')}`)
  assert.deepEqual(noOffWhy, [], `默认特性没写 off 侧的交代 ⇒ "on 侧被默认构建覆盖"不等于"两侧都有门禁"：${noOffWhy.join(', ')}`)
})

test('2 每个特性的 cfg 站点数与文件集合必须与实测逐字一致（门控代码漂了要重新登记）', () => {
  const drift = []
  for (const [k, reg] of Object.entries(REGISTERED)) {
    const got = MEASURED[k] ?? { sites: 0, neg: 0, files: new Set() }
    if (got.sites !== reg.sites) drift.push(`${k}.sites 登记 ${reg.sites} / 实测 ${got.sites}`)
    if (got.neg !== reg.neg) drift.push(`${k}.not() 侧 登记 ${reg.neg} / 实测 ${got.neg}`)
    const gotFiles = [...got.files].sort()
    const regFiles = [...reg.files].sort()
    if (JSON.stringify(gotFiles) !== JSON.stringify(regFiles)) {
      drift.push(`${k}.files 登记 [${regFiles}] / 实测 [${gotFiles}]`)
    }
  }
  assert.ok(RS.length >= 150, `只扫到 ${RS.length} 个 .rs ⇒ 遍历被黑名单截断了，这条判据已经在空集上跳舞`)
  assert.deepEqual(drift, [], `特性门控的代码变了，登记表没跟上（新增 cfg 站点 = 新增"没人编译"的代码）：${drift.join('; ')}`)
})

test('3 "谁开这条特性"必须是能在文件里 grep 到的证据，或明写未挂门禁（手写"已覆盖"骗不过）', () => {
  const broken = []
  const uncoveredNoWhy = []
  for (const [k, reg] of Object.entries(REGISTERED)) {
    assert.ok(Array.isArray(reg.opens) && reg.opens.length >= 1, `${k} 没有 opens`)
    const uncovered = reg.opens.includes(UNCOVERED)
    if (uncovered) {
      assert.strictEqual(reg.opens.length, 1, `${k} 既写"未挂门禁"又写了证据 ⇒ 二者只能择一`)
      if (!reg.why || reg.why.length < 20) uncoveredNoWhy.push(k)
      continue
    }
    for (const ev of reg.opens) {
      const p = join(ROOT, ev.file)
      if (!existsSync(p)) { broken.push(`${k}: 证据文件不存在 ${ev.file}`); continue }
      if (!read(p).includes(ev.needle)) broken.push(`${k}: ${ev.file} 里找不到「${ev.needle}」`)
    }
  }
  assert.deepEqual(broken, [], `登记为"有人编译"但那条命令/声明在文件里已经不存在 ⇒ 这条特性其实掉出门禁了：${broken.join('; ')}`)
  assert.deepEqual(uncoveredNoWhy, [], `标了未挂门禁却没写理由 ⇒ 理由才是允许它存在的条件：${uncoveredNoWhy.join(', ')}`)
})

test('5 语义嵌入那条分支里的 candle bert forward 调用形状不能被悄悄改回去（§7.52 的回归网）', () => {
  // 理由：这 121 行**没有任何门禁会执行**（默认特性不含它，且没有假权重夹具 ⇒ 零断言）。
  // 而 §7.52 修的那条 bug 恰好是"两个同类型相邻参数被用反"—— 编译器帮不上忙，
  // 运行时也不会报错（注意力退化成均匀 ⇒ 只是向量质量塌）。所以至少把调用形状钉住。
  const src = stripCommentsRaw(read(EMBEDDER))
  const m = src.match(/\.forward\(\s*&([a-z_0-9]+)\s*,\s*&([a-z_0-9]+)\s*,\s*([A-Za-z_:()&\s]*?)\s*\)/g) ?? []
  const bertCalls = m.filter((c) => /ids|type_ids/.test(c))
  assert.ok(bertCalls.length >= 1, `embedder.rs 里找不到 bert forward 调用 ⇒ 签名变了，本判据已失效（不是好事，来改它）`)
  const bad = []
  for (const c of bertCalls) {
    const args = c.slice(c.indexOf('(') + 1, c.lastIndexOf(')')).split(',').map((s) => s.trim())
    if (args.length !== 3) bad.push(`参数个数不是 3（candle 是 input_ids/token_type_ids/attention_mask）：${c}`)
    if (args[1] === args[2] && args[2] !== 'None') bad.push(`第 2、3 个参数是同一个张量 ⇒ attention_mask 会被算成 (1-0)*f32::MIN，注意力退化成均匀：${c}`)
    if (!/^(&?[a-z_0-9]+|None)$/.test(args[2])) bad.push(`attention_mask 位置（第 3 参）不是 None 也不是简单变量：${c}`)
  }
  assert.deepEqual(bad, [], `semantic-embed 分支里的 forward 调用不满足"token_type_ids 与 attention_mask 各归各"：${bad.join(' ; ')}`)
  // 第 2 参必须是"全 0 的那把"（type ids），第 3 参必须交给 candle 填 ones
  assert.ok(
    /let type_ids = ids\.zeros_like\(\)/.test(src),
    'type_ids 应当由 ids.zeros_like() 得到（单条序列无 padding）⇒ 名字或来源变了就要重新核对语义',
  )
})

test('4 没有任何自动化命令跑 --no-default-features（它只是文档里的手动配方）⇒ off 侧无门禁这条现状写在账上', () => {
  const ci = read(join(ROOT, '.github/workflows/ci.yml'))
  const pkg = JSON.parse(read(join(ROOT, 'package.json')))
  const cmds = [
    ...[...ci.matchAll(/^\s*run:\s*(.*)$/gm)].map((m) => m[1].trim()),
    ...Object.values(pkg.scripts ?? {}),
  ]
  const cargoCmds = cmds.filter((c) => /\bcargo\b/.test(c))
  assert.ok(cargoCmds.length >= 3, `只收到 ${cargoCmds.length} 条 cargo 命令 ⇒ CI 步骤表变了，本锚的推导前提失效`)
  const noDefault = cargoCmds.filter((c) => /--no-default-features/.test(c))
  assert.deepEqual(noDefault, [], 'CI/脚本里出现了 --no-default-features ⇒ native-audio 的 off 侧第一次有了门禁，登记表与 §7.49 要跟着改（这条断言就是逼别让它悄悄发生）')
  const opensAny = cargoCmds.filter((c) => /--features/.test(c))
  assert.deepEqual(opensAny, [], `CI 里出现显式 --features（${opensAny.join(' | ')}）⇒ 有特性被自动化打开了，登记表里的"未挂门禁"必须改掉`)
  // 反向证据：这条配方确实在教人**手跑**（不是本锚凭空发明的风险）—— 文档里必须还点得到它
  const docs = ['wiki/12-构建运行与测试.md', 'docs/CUA电脑操作接入设计.md']
    .filter((f) => existsSync(join(ROOT, f)) && read(join(ROOT, f)).includes('--no-default-features'))
  assert.ok(docs.length >= 1, '文档里已经不再提 --no-default-features ⇒ native-audio 的 offWhy 那句依据过期了，要么改依据要么把它挂进 CI')
})
