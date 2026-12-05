// scripts/z-index-scale.test.mjs
// 层叠档位静态锚：`z-index` 的高值必须来自 `yeli-tokens.css` 的档位表，不许再写裸数字。
//
// 背景（评审 R12 的第一刀，2026-09-25）：全仓 68 处 `z-index` 里没有刻度，四个
// `position: fixed` 遮罩各写 `99999`——ChatView 的图片预览、MediaParts 的素材灯箱、
// ToolConfirmPopup、AskQuestionPopup。**同值 = 平手 = 由 DOM 顺序决定谁在上面**，
// 而 ChatView 一个窗口里同时挂着这五个（AppConfirmDialog 也挂在 ChatView.vue:444）。
// 落在确认门上的后果不是难看，是**功能断**：素材预览盖住 ToolConfirmPopup，
// 用户看不见要批什么，agent 在 Rust 侧 30s 超时后静默放弃。
//
// ⚠️ 为什么静态扫描而不是截图比对：CI 里没有 Tauri 窗口，而"档位之间是否有重叠"
//    是纯文本就能判的性质；真机看只能看到"这一次谁在上面"，看不到"下一次顺序变了"。
//
// ⚠️ 自检三件（本仓库出过真实事故，见 schema-inventory.test.mjs 同款说明）：
//    ① 判别器有**不吃仓库数据**的夹具（整类漏采是静默的，计数看不见）；
//    ② 仓库扫描采到 0 个 `z-index` 直接失败 —— 那是"没在看"，不是"没有问题"；
//    ③ 断言方向两边都测：既拦"裸高值"，也拦"档位表被改小以至于 alert 不是最大"。
//
// 运行: node --test scripts/z-index-scale.test.mjs （或 npm run test:db）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, extname } from 'node:path'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const TOKENS = 'src/styles/yeli-tokens.css'
/** 裸值阈值：低于它的 z-index 属于组件内部层叠（同文件里比大小），不归本锚管。 */
const RAW_THRESHOLD = 1000

function walk(dir, out = []) {
  for (const e of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    if (e.name === 'node_modules' || e.name === 'dist' || e.name.startsWith('.')) continue
    const p = join(dir, e.name)
    if (e.isDirectory()) walk(p, out)
    else if (['.vue', '.css', '.ts'].includes(extname(e.name))) out.push(p)
  }
  return out
}

/** 去掉注释——锚的第一原则：注释里的数字不是声明。
 *  必须**跨行**跟块注释状态：`/* ... *\/` 的续行在本仓库的写法里不带前导 `*`
 *  （档位表的说明就是这么写的），只按行首判断会把自己写的解释文字当成违规值。 */
function stripComments(src) {
  let inBlock = false
  return src
    .split('\n')
    .map((l) => {
      let out = ''
      let i = 0
      while (i < l.length) {
        if (inBlock) {
          const end = l.indexOf('*/', i)
          if (end === -1) return ''
          inBlock = false
          i = end + 2
          continue
        }
        if (l.startsWith('/*', i)) {
          inBlock = true
          i += 2
          continue
        }
        if (l.startsWith('//', i)) break
        out += l[i]
        i++
      }
      return out
    })
    .join('\n')
}

/** 采裸的、≥ 阈值的 z-index。返回 [{file, line, value}] */
function rawHighZIndexes(src, label) {
  const hits = []
  src.split('\n').forEach((l, i) => {
    const t = l.trim()
    if (t.startsWith('//') || t.startsWith('/*') || t.startsWith('*')) return
    const cleaned = l.replace(/\/\*.*?\*\//g, '')
    const m = cleaned.match(/z-index:\s*(-?\d+)\b/)
    if (m && Number(m[1]) >= RAW_THRESHOLD) hits.push({ file: label, line: i + 1, value: m[1] })
  })
  return hits
}

/** 从档位表解析 `--z-xxx: <int>`（只认 yeli-tokens.css 的 :root 段） */
function parseScale(src) {
  const scale = new Map()
  for (const m of src.matchAll(/--z-([a-z]+)\s*:\s*(\d+)\s*;/g)) scale.set(m[1], Number(m[2]))
  return scale
}

test('夹具：判别器要能分辨裸高值 / var 档位 / 低值 / 注释里的数字', () => {
  // 不读仓库的一条：每个方向各给一个样本，任何一个采错都会红。
  const fixture = [
    '.a { z-index: 99999; }', // 1 收
    '.b { z-index: 1000 }', // 2 收（无分号也要认）
    '.c { z-index: var(--z-alert); }', // 3 不收
    '.d { z-index: 100; }', // 4 不收（组件内部层叠）
    '/* z-index: 88888 */', // 5 不收（单行块注释）
    '// z-index: 77777', // 6 不收（行注释）
    '/* 档位表说明：', // 7 块注释起
    '   四个遮罩曾各写 z-index: 99999，那是未定义行为', // 8 不收（跨行续写，无前导 *）
    '   本轮只拆开平手 */', // 9 块注释止
    '.e { z-index: 5000; }', // 10 收
    '.f { z-index: -1; }', // 11 不收
  ].join('\n')
  const got = rawHighZIndexes(stripComments(fixture), 'fixture')
  assert.deepEqual(
    got.map((h) => [h.line, h.value]),
    [[1, '99999'], [2, '1000'], [10, '5000']],
    `判别器采错：${JSON.stringify(got)}`,
  )
  assert.deepEqual([...parseScale(fixture).entries()], [], '夹具里没有 --z-* 声明，解析器不该凭空产出')
  const scale = parseScale(['--z-overlay: 1000;', '--z-alert: 4000', '--z-raised: 10;'].join('\n'))
  assert.deepEqual([...scale.entries()], [['overlay', 1000], ['raised', 10]], '档位解析漏了分号这一维')
})

test('档位表存在、齐全，且按角色严格递增', () => {
  const scale = parseScale(readFileSync(join(ROOT, TOKENS), 'utf8'))
  const want = ['raised', 'overlay', 'toast', 'dialog', 'lightbox', 'alert']
  for (const k of want) assert.ok(scale.has(k), `${TOKENS} 缺少 --z-${k}（组件里在引用的档位不能缺定义）`)
  // 角色次序：这是本轮把"平手"拆开时定下的语义，改它=改设计，必须显式改这里。
  const order = [
    ['raised', 'overlay'],
    ['overlay', 'toast'],
    ['toast', 'dialog'],
    ['dialog', 'lightbox'],
    ['lightbox', 'alert'],
  ]
  for (const [lo, hi] of order) {
    assert.ok(
      scale.get(lo) < scale.get(hi),
      `--z-${lo}(${scale.get(lo)}) 必须小于 --z-${hi}(${scale.get(hi)})——次序反了等于把${hi}降级`,
    )
  }
})

test('确认门用最高档，且它真的是表里的最大值', () => {
  const scale = parseScale(readFileSync(join(ROOT, TOKENS), 'utf8'))
  const top = Math.max(...scale.values())
  assert.equal(scale.get('alert'), top, '--z-alert 必须是最大档，否则"要用户回答的东西"会被别的东西盖住')
  // 两个弹层是"agent 能不能往下走"的门：它们掉出最高档 = 回到本轮修掉的缺陷
  for (const f of ['src/components/ToolConfirmPopup.vue', 'src/components/AskQuestionPopup.vue']) {
    const src = stripComments(readFileSync(join(ROOT, f), 'utf8'))
    assert.match(src, /z-index:\s*var\(--z-alert\)/, `${f} 的遮罩必须走 --z-alert（最高档）`)
  }
})

test('全仓不得再有 ≥1000 的裸 z-index', () => {
  const files = walk('src')
  assert.ok(files.length > 50, `src 下只扫到 ${files.length} 个文件 ⇒ 采集器自己失效了`)
  const all = []
  let declarations = 0
  for (const f of files) {
    const src = readFileSync(join(ROOT, f), 'utf8')
    const stripped = stripComments(src)
    declarations += (stripped.match(/z-index:/g) || []).length
    for (const h of rawHighZIndexes(stripped, f)) all.push(h)
  }
  // 正向对照：仓库里确实有 z-index 声明（数量级 60+），否则"零违规"没有意义
  assert.ok(declarations > 40, `全仓只采到 ${declarations} 条 z-index 声明 ⇒ 扫描范围错了，不是"没有问题"`)
  assert.deepEqual(
    all,
    [],
    `这些裸高值不在档位表里，会把"谁压住谁"重新变成 DOM 顺序决定的平手：\n` +
      all.map((h) => `  ${h.file}:${h.line}  z-index: ${h.value}`).join('\n') +
      `\n改法：用 var(--z-*)（新增档位要在 yeli-tokens.css 里说明它压住谁、被谁压住）`,
  )
})
