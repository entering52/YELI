// scripts/theme-mount.test.mjs
// 主题挂载点静态锚：`.light-theme` 只能挂在 <html> 上，且不许留下"看着像适配、其实没人消费"的壳。
//
// 背景（评审 R11 被高估的那一半，§7.19）：R11 原文写「HubView.vue:546 把 light-theme 类绑在
// div 上，而 CSS 规则是 `:root.light-theme` ⇒ 永不匹配」，读起来像"亮色适配失效"。
// 实测机制是好的：`core/theme.ts:applyTheme()` 把类加在 `document.documentElement` 上，
// 而 `main.ts:initTheme()` 在**唯一的 SPA 入口**里调用它并监听 `theme` 配置变更
// （仓库只有 `index.html`/`splash.html` 两个 input ⇒ 八个窗口共用同一份 main.ts）。
// 亮色覆盖也确实成体系：dark 的 137 个颜色型 token 里，`:root.light-theme` 覆盖了 133 个，
// 未覆盖的 4 个按定义就不该随主题变（两个主题色板本身 + 两个 `var()` 派生位）。
//
// 真正坏的是**另一件事**：组件里各自维护一份 `isLightTheme` 并把类绑在自己的 div 上
// （HubView、SettingsView），而**没有任何规则消费它**——SettingsView 里唯一相关的那条
// `.settings-container.light-theme {}` 还是个**空规则**。这不是"适配失效"（适配在 :root 层
// 已经完成），而是"看起来像适配的死代码"：它误导了上一轮评审（把死类读成失效），
// 也让下一个作者以为在组件里绑类就能改主题。已删除，本锚负责不让它长回来。
//
// ⚠️ 自检纪律（本项目出过真实事故）：① 判别器有不吃仓库数据的夹具；② 仓库扫描采到 0 条
//    直接失败——那是"没在看"，不是"没有问题"。
//
// 运行: node --test scripts/theme-mount.test.mjs （或 npm run test:db）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, extname } from 'node:path'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const SKIP_DIRS = new Set(['node_modules', 'dist', '.git'])

function walk(dir, out = []) {
  for (const e of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    if (e.isDirectory()) {
      if (!SKIP_DIRS.has(e.name)) walk(join(dir, e.name), out)
    } else if (['.vue', '.ts', '.css'].includes(extname(e.name))) out.push(join(dir, e.name))
  }
  return out
}

/** 抽出 `<style>` 块（组件的 CSS 真相只在这里） */
function styleBlocks(src) {
  return [...src.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((m) => m[1])
}

/** 去掉注释。两条纪律：块注释**跨行带状态**（续行不带 `*` 是本仓库写法）；
 *  行注释只在"行首"或"引号配对为偶"时生效——否则 `https://x` 会被从中间截断，
 *  采集器就会**静默少看半行**（这类"整类看不见"的洞本项目栽过三次）。 */
function stripComments(src) {
  let inBlock = false
  return src
    .split('\n')
    .map((l) => {
      if (inBlock) {
        const end = l.indexOf('*/')
        if (end === -1) return ''
        inBlock = false
        l = l.slice(end + 2)
      }
      let out = ''
      let i = 0
      while (i < l.length) {
        if (inBlock) {
          const end = l.indexOf('*/', i)
          if (end === -1) return out
          inBlock = false
          i = end + 2
          continue
        }
        if (l.startsWith('/*', i)) {
          inBlock = true
          i += 2
          continue
        }
        if (l.startsWith('//', i)) {
          const before = l.slice(0, i)
          const quotes = (before.match(/["']/g) || []).length
          if (quotes % 2 === 0 && (i === 0 || /\s/.test(before[i - 1]))) return out
        }
        out += l[i]
        i++
      }
      return out
    })
    .join('\n')
}

/** 违规一：组件在自己的元素上绑主题类（`:class="{ 'light-theme': ... }"` / `class="... light-theme"`） */
function localThemeBindings(cssFreeSrc) {
  const hits = []
  cssFreeSrc.split('\n').forEach((l, i) => {
    const t = l.trim()
    if (/class="[^"]*\blight-theme\b/.test(t) || /:class="[^']*\blight-theme\b/.test(t)) hits.push(i + 1)
  })
  return hits
}

/** 违规二：`.light-theme` 选择器没锚在 :root/html 上 */
function misplacedThemeSelectors(css) {
  const bad = []
  for (const m of css.matchAll(/(^|\n|\}|\s)([^{}\n]*\.light-theme[^{}\n]*)\{/g)) {
    const sel = m[2].trim()
    if (!/^(:root|html)(\.light-theme|\s*,)/.test(sel) && sel !== ':root.light-theme' && !/^:root\.light-theme/.test(sel)) bad.push(sel)
  }
  return bad
}

/** 违规三：空规则（`selector { }`）——本轮那条死适配就是以空规则的形式留在那儿的 */
function emptyRules(css) {
  return [...css.matchAll(/([^{}\/\n]+)\{\s*\}/g)].map((m) => m[1].trim())
}

test('夹具：三种违规各抓一次，且 :root 写法与注释不误伤', () => {
  const vue = [
    '<template>',
    "  <div class=\"a light-theme\">x</div>", // 1 违规（静态类名）
    "  <div :class=\"{ 'light-theme': on }\">y</div>", // 2 违规（绑定）
    '  <div :class="{ \'other\': on }">z</div>', // 不误伤
    '</template>',
    '<style scoped>',
    '.settings-container.light-theme {', // 违规（选择器没锚在 :root）
    '}',
    ':root.light-theme .panel { color: red }', // 正解，不许误伤
    '/* .whatever.light-theme { 这是注释里的例子 } */',
    '</style>',
  ].join('\n')
  const bindings = localThemeBindings(vue)
  assert.deepEqual(bindings, [2, 3], `类绑定采集错：${bindings}`)
  const css = styleBlocks(vue).map(stripComments).join('\n')
  assert.deepEqual(misplacedThemeSelectors(css), ['.settings-container.light-theme'], '选择器判定漏了或误伤 :root')
  assert.deepEqual(emptyRules(css), ['.settings-container.light-theme'], '空规则没抓到')
  // 非空的 :root 规则不该被当成空规则
  const ok = stripComments('.a { color: red }\n:root.light-theme .b { color: blue }')
  assert.deepEqual(emptyRules(ok), [], '非空规则被判成空')
})

test('主题类只能挂在 <html> 上：组件里不许再出现本地 light-theme 绑定', () => {
  const offenders = []
  for (const f of walk('src')) {
    const src = stripComments(readFileSync(join(ROOT, f), 'utf8'))
    for (const line of localThemeBindings(src)) offenders.push(`${f}:${line}`)
  }
  assert.deepEqual(
    offenders,
    [],
    '组件在自己的元素上绑 `.light-theme` 是死代码：亮色覆盖住在\n' +
      '`yeli-tokens.css` 的 `:root.light-theme` 段，而那个类只由 core/theme.ts:applyTheme() 加在 <html> 上（main.ts 每个窗口都跑）。\n' +
      `要按主题改样式就写 :root.light-theme .你的选择器 {}：\n  ${offenders.join('\n  ')}`,
  )
})

test('`.light-theme` 选择器必须锚在 :root/html；组件里不许留空规则', () => {
  const misplaced = []
  const empties = []
  let sawThemeRule = false
  for (const f of walk('src')) {
    const src = readFileSync(join(ROOT, f), 'utf8')
    const blocks = f.endsWith('.vue') ? styleBlocks(src) : f.endsWith('.css') ? [src] : []
    for (const b of blocks.map(stripComments)) {
      for (const s of misplacedThemeSelectors(b)) {
        misplaced.push(`${f}: ${s}`)
        sawThemeRule = true
      }
      for (const e of emptyRules(b)) empties.push(`${f}: ${e} {}`)
      if (/:root\.light-theme/.test(b)) sawThemeRule = true
    }
  }
  assert.ok(sawThemeRule, '一条 `.light-theme` 规则都没采到 ⇒ 扫描器或文件布局变了，不是"没有问题"')
  assert.deepEqual(misplaced, [], '这些主题选择器永远不会命中（类只在 <html> 上）：\n  ' + misplaced.join('\n  '))
  assert.deepEqual(empties, [], '空规则是"看着像做过"的形态，删掉或写完整：\n  ' + empties.join('\n  '))
})

test('applyTheme 是唯一挂载点，且每个入口都会调它', () => {
  const theme = readFileSync(join(ROOT, 'src/core/theme.ts'), 'utf8')
  assert.match(theme, /documentElement[\s\S]{0,160}classList\.toggle\('light-theme'/, 'applyTheme 必须在 <html> 上切 light-theme')
  assert.match(theme, /dataset\.theme\s*=\s*theme/, 'applyTheme 还要写 data-theme（终端/预览等按它取色）')
  const main = readFileSync(join(ROOT, 'src/main.ts'), 'utf8')
  assert.match(main, /applyTheme\(saved\)/, 'SPA 入口必须在启动时应用主题（八个窗口共用这个入口）')
  assert.match(main, /key === 'theme'[\s\S]{0,200}applyTheme\(/, '入口要监听 theme 变更')
  const vueFiles = walk('src').filter((f) => f.endsWith('.vue'))
  assert.ok(vueFiles.length > 40, `只扫到 ${vueFiles.length} 个组件 ⇒ 采集范围错了`)
})
