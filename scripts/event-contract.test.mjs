// scripts/event-contract.test.mjs
// 事件名契约锚（评审 R3 / 处置批次 4）。
//
// 为什么要这条锚：`events.rs` 的事件常量与 `src/types/events.ts` 的 EVENT 表是
// **手工镜像**的两套清单，而事件名是裸字符串字面量——vue-tsc 抓不到、cargo 抓不到、
// `drift_guard.rs` 也不覆盖（它守的是 DB merge 命名 / app-data dir / skill keys /
// persona 参数 / starmap 分页 / recall-tool 镜像，**没有事件名**）。
// 一个漂移掉的名字 = 某块 UI 从此不更新，且**任何地方都不报错**。
//
// 本文件同时产出评审 §5-V3/V4 要求但没做完的那件事：**逐条分类**，
// 而不是"看起来没接线就当死代码"。每条已知偏差都要带理由登记在 KNOWN_GAPS，
// 没有理由的偏差直接判红。
//
// 跑法：`npm run test:db`（node --test "scripts/*.test.mjs"，CI 已包含）
import { test, describe } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dirname, '..')
const SKIP_DIRS = new Set(['target', 'node_modules', 'dist', 'bindings', '.git'])

function walk(dir, exts, out = []) {
  for (const e of fs.readdirSync(path.join(ROOT, dir), { withFileTypes: true })) {
    const p = path.join(dir, e.name)
    if (e.isDirectory()) {
      if (SKIP_DIRS.has(e.name)) continue
      walk(p, exts, out)
    } else if (exts.some((x) => e.name.endsWith(x))) {
      // 一律返回正斜杠的相对路径。Windows 上 `path.join` 给的是 `src\a\b.ts`，
      // 而下游按 `'src/'` 前缀筛文件 ⇒ 前端**一个文件都不进**，`feEmit` 恒空，
      // "谁在前端发事件"这半张账整个缺席（2026-09-25 并入 im://login* 时被新的正例自检抓到）。
      out.push(p.split(path.sep).join('/'))
    }
  }
  return out
}

/** 采 `pub const EVENT_X: &str = "域://动作"`；判据只认这一种形状（别放宽成"含关键字的行"） */
const RUST_CONST_RE = /pub const (?<name>EVENT_[A-Z0-9_]+)\s*(?::\s*(?:&'static str|&str))?\s*=\s*"(?<evt>[^"]+)"/g
/** 采一个 emit 调用的实参串（Rust/TS 同一套规则；引号与路径分隔符两侧都要能吃下） */
const EMIT_CALL_RE = /\.?emit(?:_to|_filter|_without)?\s*\(([^;]{0,220}?)\)/gs
/** emit 的第 0 个实参是字符串字面量（单双引号都认；真正的事件名一律含 `://`） */
const EMIT_LITERAL_RE = /^\s*['"]([^'"]+)['"]/

const read = (p) => fs.readFileSync(path.join(ROOT, p), 'utf8')

// ── 采集 ──────────────────────────────────────────────────────────────

/** events.rs 里的注册表：`pub const EVENT_X: &str = "域://动作"` */
function rustRegistry() {
  const src = read('src-tauri/crates/yeli-core/src/events.rs')
  const map = new Map()
  for (const m of src.matchAll(RUST_CONST_RE)) {
    map.set(m.groups.evt, { key: m.groups.name })
  }
  return map
}

/** 扫 emit 点（按文件路径）。 */
function emitSites(files, keyToName) {
  return emitSitesFromSources(files.map(read), keyToName)
}

/**
 * 扫 emit 点。两侧同一套规则：`emit("字面量")` / `emit(EVENT_X, ..)` / `emit(name, ..)`。
 * 拆成"吃源码文本"的形态是故意的：采集器本质是个解析器，解析器必须能用夹具自证，
 * 不能只在"当前仓库恰好有可采的东西"时才算通过（本轮的三个洞全都长在真实数据看不见的地方）。
 */
function emitSitesFromSources(sources, keyToName) {
  const literals = new Set()
  const viaConst = new Set()
  for (const src of sources) {
    // emit / emit_to / emit_filter / emit_to_without —— 事件名可能是第 1 或第 2 个实参
    for (const m of src.matchAll(EMIT_CALL_RE)) {
      const args = m[1]
      // 引号必须两种都认：TS 全仓用单引号，只认 `"…"` 会让**前端那半边的裸字面量**
      // 一条都采不到 ⇒ "禁止裸字面量漂移"这条断言在 JS 侧一直是空转的。
      // 但只收 `域://动作` 形态——否则 Vue 组件自己的 `emit('update', …)` / `emit('send', …)`
      // 会全被判成"没注册的事件名"，把真信号淹掉。
      const lit = args.match(EMIT_LITERAL_RE)
      if (lit) {
        if (lit[1].includes('://')) literals.add(lit[1])
        continue
      }
      // emit_to(label, EVT, payload) 的 EVT 在第 2 位；按每个位置试
      for (const part of args.split(',')) {
        // 分隔符必须**同时**认 `::`（Rust 路径）与 `.`（JS 成员）：只认 `::` 时，
        // 前端 `emit(EVENT.IM_LOGIN, …)` 取到的"标识符"是整串 `EVENT.IM_LOGIN`，
        // 查表必然落空 ⇒ 所有经前端 EVENT 表发出的事件在"谁在发"这张账上隐身，
        // 注册了它们反而会被判成"两侧都不发出"。2026-09-25 并入 im://login* 时撞出来。
        const id = part.trim().split(/::|\./).pop()
        if (id && keyToName.has(id)) viaConst.add(keyToName.get(id))
      }
    }
  }
  return { literals, viaConst }
}

/** 前端 EVENT 表：`KEY: '域://动作'` */
function frontendRegistry() {
  const src = read('src/types/events.ts')
  const start = src.indexOf('export const EVENT = {')
  assert.ok(start >= 0, '找不到 frontend EVENT 表，锚本身失效')
  const block = src.slice(start, start + 12000)
  const map = new Map()
  // 域里必须有连字符：`git-history://changed` 是本仓库唯一带连字符的域，而它曾被
  // 这个字符类悄悄挡在采集之外 ⇒ 前端无论怎么镜像都进不了账，rustOnly 登记永远"成立"。
  for (const m of block.matchAll(/^\s*([A-Z0-9_]+)\s*:\s*['"]([a-z0-9_-]+:\/\/[^'"]+)['"]/gm)) {
    map.set(m[2], { key: m[1] })
  }
  return map
}

/** 前端引用点：`EVENT.KEY` 或字面量（listen 与 emit 都算"在用"） */
function frontendUsage(feMap) {
  const used = new Set()
  const files = walk('src', ['.ts', '.vue']).filter((f) => !f.endsWith('types/events.ts'))
  const sources = files.map((f) => read(f))
  for (const [name, { key }] of feMap) {
    if (sources.some((s) => s.includes(`EVENT.${key}`) || s.includes(`'${name}'`) || s.includes(`"${name}"`))) {
      used.add(name)
    }
  }
  return { used, files }
}

// ── 已知偏差登记（每条必须有理由；没登记的新偏差 = 判红）──────────────────
//
// 这份表就是评审 §5-V3/V4 要求、上一轮承认没做完的**逐条分类**。理由必须是查过的
// 事实（哪个提交、哪一行在发/在听），不是"看起来没接线"——本项目有过教训：
// 零调用者的函数多半是**没落完的规格验收项**，不是死代码。
//
// kind 取值：
//  - rustOnly     Rust 注册了，前端 EVENT 表没镜像
//  - feOnly       前端 EVENT 表有，Rust 注册表没有
//  - neverEmitted 注册了、也镜像了，但两侧都没真正发出也没人引用
//
// 2026-09-25 销掉十二条：`git-history://changed`、`evolution://changed`、`float://show`
// （常量搬进 events.rs、前端改引 EVENT 表），以及 `im://login*` 九条前端内部总线名
// （Rust 不发出，但注册了才有两侧拼写对账——见 events.rs 里那组的注释）。
// **"登记的必须仍然成立"那条自检会立刻把留下的空壳判红**，所以销账必须是真销。别再补回来。
const GAPS = {
  'audio://stop': ['rustOnly', '有序关机序列专用（src-tauri/src/lib.rs:185），那一刻窗口已销毁 ⇒ 无监听是设计使然，评审 §7.1 已核验'],
  'live2d://expression': ['feOnly', '前端内部广播（Live2DManager 桥接，见 src/live2d/expression.ts:221 的注释），不经 Rust'],
  'live2d://model-loaded': ['feOnly', '⚠️ 未核实：前端 EVENT 表有镜像但**两侧零引用**；该名字最后一次被 8d649a0（live2d 渲染修复）触及。可能是历史消费者被删，也可能是没落完的规格 ⇒ 不擅自删，留红在这里等人判定'],
  'app://open-settings': ['neverEmitted', '自 Initial commit 就在，两侧零引用、也无删除记录 ⇒ 打开设置可能改走窗口管理器直调；判死前先查桌宠托盘/窗口规格'],
  'app://toggle-mute': ['neverEmitted', '自 Initial commit 就在且两侧零引用；语音开关现在走 TTS/麦克风各自的 setter，托盘是否还广播此名未核实'],
  'app://toggle-always-on-top': ['neverEmitted', '自 Initial commit 就在且两侧零引用；置顶开关疑似改为前端直接调 window API，未经事件'],
  'stats://update': ['neverEmitted', '自 Initial commit 就在且两侧零引用；统计更新现由 anima/embedder 各自的进度事件承担'],
}

const gapOf = (name, kind) => {
  const hit = GAPS[name]
  if (!hit) return false
  const kinds = Array.isArray(hit[0]) ? hit[0] : [hit[0]]
  assert.ok(
    kinds.includes(kind),
    `「${name}」登记为 ${kinds.join('/')}，但本轮按 ${kind} 判它——分类变了请改登记`,
  )
  assert.ok(hit[1] && hit[1].length > 12, `「${name}」的理由不是一条可核对的事实（别写"同上"）`)
  return true
}

// ── 采集实际值 ────────────────────────────────────────────────────────
const rust = rustRegistry()
const rustKeyToName = new Map([...rust].map(([n, v]) => [v.key, n]))
const rustEmit = emitSites(walk('src-tauri', ['.rs']), rustKeyToName)
const fe = frontendRegistry()
const feUsage = frontendUsage(fe)
const feEmit = emitSites(feUsage.files.filter((f) => f.startsWith('src/')), new Map([...fe].map(([n, v]) => [v.key, n])))

const allNames = new Set([...rust.keys(), ...fe.keys(), ...rustEmit.literals, ...rustEmit.viaConst, ...feEmit.literals, ...feEmit.viaConst])

describe('事件名契约（R3）', () => {
  test('采集器自检：三组数据都非空，否则后面的断言全是空转', () => {
    assert.ok(rust.size > 50, `events.rs 常量数异常：${rust.size}`)
    assert.ok(fe.size > 50, `前端 EVENT 表条目数异常：${fe.size}`)
    assert.ok(rustEmit.viaConst.size + rustEmit.literals.size > 20, 'Rust emit 点采集为空')
    // 两种"发出"的写法各留一个正例（§7.11 的教训：按总数设下限抓不到"某一类整体缺席"）。
    // 前端这一路此前恒为 0 却没人发现——因为 Rust 侧那一半一直是满的，总数照样过阈值。
    assert.ok(
      feEmit.viaConst.size >= 3,
      `前端经 EVENT.KEY 发出的事件只解析出 ${feEmit.viaConst.size} 个 ⇒ emit 采集的标识符拆分又只认 :: 了（应同时认 .）`,
    )
    assert.ok(feUsage.used.size > 10, '前端引用采集为空（锚自身失效的信号）')
  })

  test('采集器自检：夹具里四种写法各采到一条，且 Vue 组件 emit 不算事件', () => {
    // 这条不读仓库，只喂文本给采集器 ⇒ 它是"解析器的单元测试"。
    // 前面三个洞（路径分隔符、`::`-only、`"`-only）全都只在真实数据里看不见，
    // 靠"当前仓库恰好采得到东西"式的计数断言抓不住——它们得靠固定夹具。
    const keys = new Map([
      ['EVENT_TOOL_CONFIRM_REQUIRED', 'tool://confirm-required'],
      ['IM_LOGIN', 'im://login'],
    ])
    const src = [
      'app.emit("tool://confirm-required", p);',
      'let _ = app.emit_to(label, EVENT_TOOL_CONFIRM_REQUIRED, p);',
      "await emit('im://login', { channel })",
      "emit(EVENT.IM_LOGIN, { channel })",
      "defineEmits(['update']); emit('update', v); emit('send')",
    ].join('\n')
    const { literals, viaConst } = emitSitesFromSources([src], keys)
    assert.deepEqual([...literals].sort(), ['im://login', 'tool://confirm-required'], '字面量采集漏了引号或误收了 Vue emit')
    assert.deepEqual([...viaConst].sort(), ['im://login', 'tool://confirm-required'], '常量采集漏了 :: 或 . 分隔符')

    // 注册表采集器的同名夹具：带与不带 `&str` 标注的两种写法都得进账
    const reg = new Map()
    for (const m of 'pub const EVENT_A: &str = "a://x"\npub const EVENT_B = "b://y"'.matchAll(RUST_CONST_RE)) {
      reg.set(m.groups.evt, { key: m.groups.name })
    }
    assert.deepEqual([...reg.keys()].sort(), ['a://x', 'b://y'], '注册表采集器漏了一种常量写法')
  })

  test('采集器自检：域里带连字符的事件名不得被漏采', () => {
    // 这条自检的由来：前端采集正则一度把域写成 `[a-z0-9_]+`，于是全仓唯一的连字符域
    // `git-history://changed` **永远进不了 fe 表**——它在 GAPS 里登记的 rustOnly 理由
    // 因此"恒成立"，怎么补镜像都消不掉这张债。字符类写窄 = 静默的采集盲区，
    // 而盲区里的名字不会报错，只会一直"已登记"。
    // 判据不写死名字：只要求「前端 EVENT 表里至少采到一个连字符域」。
    const hyphenInFe = [...fe.keys()].filter((n) => n.split('://')[0].includes('-'))
    assert.ok(
      hyphenInFe.length >= 1,
      '一个连字符域都没采到 ⇒ 采集正则的字符类又不接受连字符了（应为 `[a-z0-9_-]+`）',
    )
    // 并集侧同一件事：Rust 注册表里的连字符域，若前端也写了它就必须被 fe 看到
    const hyphenInRust = [...rust.keys()].filter((n) => n.split('://')[0].includes('-'))
    const feSrc = read('src/types/events.ts')
    for (const n of hyphenInRust) {
      if (feSrc.includes(`'${n}'`)) {
        assert.ok(fe.has(n), `前端 EVENT 表写了 ${n} 却没被采集到 ⇒ 采集器漏了它`)
      }
    }
  })

  test('凡是被真正发出的名字，必须在 events.rs 注册（禁止裸字面量漂移）', () => {
    const emitted = new Set([...rustEmit.literals, ...rustEmit.viaConst, ...feEmit.literals, ...feEmit.viaConst])
    const unregistered = [...emitted].filter((n) => !rust.has(n) && !gapOf(n, 'feOnly')).sort()
    assert.deepEqual(
      unregistered,
      [],
      `这些事件名有人在发但没在 events.rs 注册：${unregistered.join(', ')}；` +
        '注册的意义就是让第二侧能镜像到，写裸字面量等于绕开这张表',
    )
  })

  test('前端 EVENT 表引用的每个名字都在 Rust 注册表里（偏差须登记理由）', () => {
    const orphans = [...fe.keys()]
      .filter((n) => !rust.has(n) && !gapOf(n, 'feOnly'))
      .sort()
    assert.deepEqual(orphans, [], `前端镜像了 Rust 没有的名字：${orphans.join(', ')}；确属前端内部总线请登记进 GAPS 并写理由`)
  })

  test('Rust 注册的每个名字在前端有镜像，或已登记为预留/专用（偏差须带理由）', () => {
    const missing = [...rust.keys()]
      .filter((n) => !fe.has(n) && !gapOf(n, 'rustOnly'))
      .sort()
    assert.deepEqual(missing, [], `Rust 有而前端 EVENT 表没有：${missing.join(', ')}；每条要么补镜像，要么登记理由`)
  })

  test('登记的每条理由都必须仍然成立（事实过期也要红）', () => {
    const emittedAll = new Set([...rustEmit.literals, ...rustEmit.viaConst, ...feEmit.literals, ...feEmit.viaConst])
    const stale = []
    for (const [name, [kind]] of Object.entries(GAPS)) {
      if (kind === 'rustOnly' && fe.has(name)) stale.push(`${name} 现在前端已有镜像`)
      if (kind === 'feOnly' && rust.has(name)) stale.push(`${name} 现在 Rust 已注册`)
      if (kind === 'neverEmitted' && (emittedAll.has(name) || feUsage.used.has(name)))
        stale.push(`${name} 现在有人在用`)
    }
    assert.deepEqual(stale, [], `这些登记已不成立，请删掉条目：${stale.join('；')}`)
  })

  test('被注册、被镜像，但两侧都不发出的名字要逐条给出去向（不许"看起来没接线就删")', () => {
    const emittedAll = new Set([...rustEmit.literals, ...rustEmit.viaConst, ...feEmit.literals, ...feEmit.viaConst])
    const dead = [...rust.keys()]
      .filter((n) => !emittedAll.has(n) && !gapOf(n, 'neverEmitted'))
      // 引用了但没人发是另一类问题（UI 在等一个不会来的事件），由上面两条断言覆盖
      .filter((n) => !feUsage.used.has(n))
      .sort()
    assert.deepEqual(dead, [], `两侧都没在用的注册名：${dead.join(', ')}；判死之前先查是不是预留常量，再登记理由`)
  })

  test('数量对账（快照）：这套清单的规模变化必须是有意的', () => {
    assert.ok(
      rust.size >= 73 && rust.size <= 120,
      `events.rs 常量数 ${rust.size} 越界——2026-09-25 的轨迹是 71 → 73（media:// 两条）→ 76（三个模块局部常量搬回来）→ 85（im://login* 九条前端内部总线登记）→ 76（减法重构：删 settings://open-tab、wechat://* 六条、deskpet://chat-response、im://chat-incoming，均为零生产者/零消费者），大幅增减请连注释一起改`,
    )
    assert.ok(allNames.size >= rust.size, '并集应当包住注册表，否则采集器有问题')
  })
})
