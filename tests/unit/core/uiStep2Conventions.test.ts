// 设置页 UI 优化 Step 2 的静态约定（与 scripts/ 下的 node:test 门禁互补，不新增 scripts 锚以免触动 gate-inventory 登记）：
//  ① SettingsView 只剩外壳：行数 ≤ 450、没有非 scoped <style>、显式 import 共享样式；
//  ② 共享样式 settings-shared.css：主按钮 / 分段控件选中态联动品牌强调色，弹窗按钮并入同一条按压规则，危险按钮只有描边款；
//  ③ 设置中心里指定的几处不再有原生彩色 Emoji；
//  ④ 退出键文案与侧栏分组的渲染入口。
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, it, expect } from 'vitest'

const read = (rel: string) => readFileSync(resolve(process.cwd(), rel), 'utf8')
const lineCount = (rel: string) => {
  const a = read(rel).replace(/\r\n/g, '\n').split('\n')
  if (a.at(-1) === '') a.pop()
  return a.length
}
const stripCssComments = (s: string) => s.replace(/\/\*[\s\S]*?\*\//g, '')
const stripHtmlComments = (s: string) => s.replace(/<!--[\s\S]*?-->/g, '')
/** 取某个选择器（整段，逐字）对应的第一个规则体 */
function ruleBody(css: string, selector: string): string {
  const i = css.indexOf(`${selector} {`)
  if (i < 0) throw new Error(`样式里找不到「${selector}」`)
  return css.slice(i, css.indexOf('}', i))
}

describe('SettingsView 只剩外壳', () => {
  const src = read('src/views/SettingsView.vue')

  it('行数 ≤ 450（Step 2 前 2739 行）', () => {
    expect(lineCount('src/views/SettingsView.vue')).toBeLessThanOrEqual(450)
  })

  it('不再有非 scoped 的 <style>：所有样式块都是 scoped', () => {
    const blocks = [...src.matchAll(/<style([^>]*)>/g)]
    expect(blocks.length).toBeGreaterThan(0)
    for (const b of blocks) expect(b[1], '非 scoped 样式块已迁到 styles/settings-shared.css').toMatch(/\bscoped\b/)
  })

  it('显式 import 共享样式与滑块样式，并把常规 / 记忆 / 关于三页交给独立组件', () => {
    expect(src).toContain("import '@/styles/settings-shared.css'")
    expect(src).toContain("import '@/styles/settings-controls.css'")
    for (const c of ['GeneralSettings', 'MemorySettings', 'AboutSettings']) {
      expect(src, c).toContain(`import ${c} from './settings/${c}.vue'`)
    }
    // 业务状态不再留在外壳里
    for (const gone of ['perceptionEnabled', 'animaQuery', 'doClearAllMemories', 'openConsole', 'openStarmap']) {
      expect(src, gone).not.toContain(gone)
    }
  })

  it('共享样式在子页面 import 之后（保持「子页面样式先、共享样式后」的注入次序）', () => {
    expect(src.indexOf("import '@/styles/settings-shared.css'")).toBeGreaterThan(src.indexOf("import AboutSettings from"))
  })

  it('9 个 v-show 常驻子页都带 visitedTabs 懒挂载门控，且不再在 onMounted 预拉 6 个隐藏页', () => {
    const tpl = stripHtmlComments(/<template>([\s\S]*)<\/template>/.exec(src)?.[1] ?? '')
    const PAGES: Array<[comp: string, tab: string]> = [
      ['ModelSettings', 'models'], ['PersonaSettings', 'persona'], ['ThemeSettings', 'theme'],
      ['AiProviderSettings', 'ai'], ['MediaGenSettings', 'media'], ['TtsSettings', 'audio'],
      ['ImSettings', 'im'], ['A2aSettings', 'a2a'], ['EmotionLinkSettings', 'emotionLink'],
    ]
    for (const [comp, tab] of PAGES) {
      // 同一个标签里同时有 v-if=visitedTabs.has(tab) 与 v-show=activeSettingsTab===tab
      const tag = new RegExp(`<${comp}\\b[^>]*>`).exec(tpl)?.[0] ?? ''
      expect(tag, `${comp} 模板标签找不到`).not.toBe('')
      expect(tag, `${comp} 缺懒挂载门控`).toContain(`v-if="visitedTabs.has('${tab}')"`)
      expect(tag, `${comp} 切走后必须 v-show 常驻（不销毁）`).toContain(`v-show="activeSettingsTab === '${tab}'"`)
    }
    // 模板里不存在「裸 v-show」的子页：每个带 v-show 的标签都必须同时带 visitedTabs 门控
    const bareShow = [...tpl.matchAll(/<[A-Z]\w+\b[^>]*v-show=[^>]*>/g)].map(m => m[0]).filter(t => !t.includes('visitedTabs.has('))
    expect(bareShow, '还有常驻子页没带 visitedTabs 门控（打开设置中心就被实例化）').toEqual([])
    // 默认页预置进 visitedTabs，其余首次访问再添加
    expect(src).toMatch(/const visitedTabs = reactive\(new Set<string>\(\['general'\]\)\)/)
    expect(src).toMatch(/visitedTabs\.add\(newTab\)/)
    // 不再有 onMounted 一次性预拉 6 个隐藏页
    expect(src).not.toMatch(/onMounted\(/)
    expect(src).not.toMatch(/import \{[^}]*\bonMounted\b/)
    // 首次访问再触发各页的 load*（经 nextTick 等子页挂出、记录进 loadedTabs 不重复拉）
    for (const fn of ['loadModels', 'loadPersona', 'loadTheme', 'loadAiProviders', 'loadMediaConfig', 'loadTtsConfig']) {
      expect(src, fn).toContain(`.${fn}()`)
    }
    expect(src).toMatch(/loadedTabs\.add\(newTab\)\s*\n\s*await nextTick\(\)/)
    // 禁止改用 defineAsyncComponent：静态 import 顺序是 style-order-tie 的前提
    expect(src).not.toContain('defineAsyncComponent')
  })

  it('emotionLink 切入时先 await nextTick（首次挂载后 ref 才就绪）再调 4 个刷新方法', () => {
    const i = src.indexOf("if (newTab === 'emotionLink')")
    expect(i).toBeGreaterThan(0)
    const block = src.slice(i, src.indexOf('}, { immediate: true })', i))
    expect(block.indexOf('await nextTick()')).toBeGreaterThan(-1)
    for (const fn of ['loadEnhancedScheduler', 'loadEmotionPrefix', 'loadEmotionBindings', 'fetchMotionsFromMain']) {
      expect(block.indexOf(fn), fn).toBeGreaterThan(block.indexOf('await nextTick()'))
    }
  })

  it('侧栏按分组渲染（小标题 + 组内选项），退出键文案是「退出夜璃」', () => {
    // 2026-12-10 P2：导航（搜索 + 分组页签）拆到 settings/SettingsSidebarNav.vue，外壳只挂组件并 v-model 当前页
    const tpl = stripHtmlComments(/<template>([\s\S]*)<\/template>/.exec(src)?.[1] ?? '')
    expect(tpl).toContain('<SettingsSidebarNav v-model="activeSettingsTab" />')
    const nav = read('src/views/settings/SettingsSidebarNav.vue')
    const navTpl = stripHtmlComments(/<template>([\s\S]*)<\/template>/.exec(nav)?.[1] ?? '')
    expect(navTpl).toContain('v-for="group in visibleGroups"')
    expect(navTpl).toContain('class="sidebar-group-title"')
    expect(nav).toContain("import { settingsTabGroups } from './settingsTabs'")
    expect(tpl).toMatch(/退出夜璃\s*<\/button>/)
    expect(tpl).not.toMatch(/>\s*退出\s*<\/button>/)
  })

  it('侧栏 .sidebar-nav 隐藏滚动条但保留滚动：overflow-y:auto / flex:1 / min-height:0 不变，不加 scrollbar-gutter，两套隐藏写法都在', () => {
    const nav = read('src/views/settings/SettingsSidebarNav.vue')
    const css = stripCssComments(nav.slice(nav.indexOf('<style scoped>')))
    const body = ruleBody(css, '.sidebar-nav')
    expect(body).toMatch(/overflow-y:\s*auto/)
    expect(body).toMatch(/flex:\s*1;/)
    expect(body).toMatch(/min-height:\s*0/)
    expect(body).toMatch(/scrollbar-width:\s*none/)
    expect(body).not.toMatch(/scrollbar-gutter/)
    expect(body).not.toMatch(/overflow-y:\s*hidden/) // 隐藏滚动条不等于禁止滚动
    expect(ruleBody(css, '.sidebar-nav::-webkit-scrollbar')).toMatch(/display:\s*none/)
  })

  it('退出键的边框弱化到分割线同档，悬停才用危险色 Token（不写字面量 rgba）', () => {
    const css = stripCssComments(src.slice(src.indexOf('<style scoped>')))
    expect(ruleBody(css, '.exit-btn')).toMatch(/border:\s*0\.5px solid var\(--border-subtle\)/)
    const hover = ruleBody(css, '.exit-btn:hover')
    expect(hover).toContain('var(--status-danger-edge)')
    expect(hover).toContain('var(--status-danger-soft)')
  })
})

describe('settings-shared.css', () => {
  const css = stripCssComments(read('src/styles/settings-shared.css'))

  it('主按钮联动品牌强调色：底 --yeli-accent、字 --text-on-accent', () => {
    const body = ruleBody(css, '.primary-btn')
    expect(body).toContain('background: var(--yeli-accent)')
    expect(body).toContain('color: var(--text-on-accent)')
    // 不再靠后加的覆盖规则改色，也不再用中性主色
    expect(css).not.toMatch(/\.settings-container \.primary-btn:not/)
  })

  it('分段控件选中态同样走 --yeli-accent / --text-on-accent', () => {
    const body = ruleBody(css, '.seg-btn.active')
    expect(body).toContain('background: var(--yeli-accent)')
    expect(body).toContain('color: var(--text-on-accent)')
  })

  it('按压反馈：设置窗内按钮与 Teleport 弹窗（.settings-popup）走同一条规则、同一个 Token', () => {
    const i = css.indexOf('.settings-container button:not(')
    expect(i).toBeGreaterThanOrEqual(0)
    const rule = css.slice(i, css.indexOf('}', i))
    expect(rule).toContain('.settings-popup button:not(')
    expect(rule).toContain('transform: scale(var(--press-scale))')
    expect(rule).toContain(':active')
  })

  it('危险按钮只有描边款：没有实心的 .primary-btn.danger，悬停底用状态色淡底 Token', () => {
    expect(css).not.toMatch(/\.primary-btn\.danger\s*\{/)
    expect(css).not.toMatch(/\.primary-btn\.danger:hover\s*\{/)
    const outline = ruleBody(css, '.primary-btn.danger.outline')
    expect(outline).toContain('background: transparent')
    expect(ruleBody(css, '.primary-btn.danger.outline:hover')).toContain('var(--status-danger-soft)')
  })

  it('清理后的残留：没有字面量状态色、没有 transition: all、没有被删掉的全局覆盖层', () => {
    expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b/)
    expect(css).not.toMatch(/\b(?:rgb|rgba|hsl|hsla)\(/)
    expect(css).not.toMatch(/transition:\s*all\b/)
    expect(css).not.toMatch(/z-index:\s*\d{4,}/)
    expect(css).not.toMatch(/\.settings-container \.setting-desc/)
    expect(css).not.toMatch(/\.settings-container \.sidebar-item:not/)
  })

  it('状态色淡底 Token 在 yeli-tokens.css 里明暗两套都有定义', () => {
    const tokens = read('src/styles/yeli-tokens.css')
    for (const name of ['--status-success-soft', '--status-danger-soft', '--status-danger-edge']) {
      expect(tokens.split(`${name}:`).length - 1, name).toBeGreaterThanOrEqual(2)
    }
  })

  it('死样式不留：没有任何使用方的预算横幅 / 占位卡 / 取色器 / 图标按钮已删', () => {
    for (const dead of ['.budget-banner', '.placeholder-card', '.color-pickers-grid', '.picker-item', '.icon-action-btn', '.card-actions']) {
      expect(css, dead).not.toContain(dead)
    }
  })
})

describe('Teleport 弹窗并入统一按压规则', () => {
  it.each([
    ['src/views/settings/ImSettings.vue', 'scanning || qrError'],
    ['src/views/settings/SkillSettings.vue', "modal.kind !== 'none'"],
  ])('%s：弹窗根节点带 .settings-popup，且不再自己抄一份 :active 缩放', (file, cond) => {
    const src = read(file)
    expect(src).toMatch(new RegExp(`v-if="${cond.replace(/[|!'.]/g, '\\$&')}" class="modal-overlay settings-popup"`))
    expect(stripCssComments(src)).not.toMatch(/:active:not\(:disabled\)\s*\{[^}]*--press-scale/)
  })
})

describe('设置中心不再有原生彩色 Emoji', () => {
  // 原生彩色 Emoji 的码点段（不用 \p{Extended_Pictographic}：它连 © 都算，关于页脚的版权符号是合法文字）
  const EMOJI = /[\u{1F000}-\u{1FAFF}\u{2600}-\u{27BF}\u{2B00}-\u{2BFF}\u{23E9}-\u{23FA}\u{FE0F}]/u
  const FILES = [
    'src/views/SettingsView.vue',
    'src/views/settings/SettingsSidebarNav.vue',
    'src/views/settings/GeneralSettings.vue',
    'src/views/settings/MemorySettings.vue',
    'src/views/settings/AboutSettings.vue',
    'src/views/settings/EmbeddingSettings.vue',
    'src/views/settings/MemoryBookCard.vue',
    'src/views/settings/MemoryEraseCard.vue',
    'src/components/SettingsLineIcon.vue',
  ]
  // 只检查会渲染给用户的文字：代码注释里的警示符号（⚠️ 不要…）是给维护者看的，不算
  const visibleText = (s: string) =>
    s.replace(/<!--[\s\S]*?-->/g, '').replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/[^\n]*/g, '$1')
  it.each(FILES)('%s', (file) => {
    const hit = [...visibleText(read(file))].find((ch) => EMOJI.test(ch))
    expect(hit, `${file} 里还有原生 Emoji「${hit}」`).toBeUndefined()
  })

  it('记忆管理页的操作记录行也不再带 Emoji 前缀', () => {
    const src = read('src/views/settings/MemorySettings.vue')
    for (const gone of ['🪞', '💤', '📤', '❌']) expect(src).not.toContain(gone)
  })
})

describe('子 Tab 切换动效', () => {
  it('记忆管理子视图切换用 yeli-fade-rise（只动 transform/opacity），不加 fill-mode', () => {
    const src = read('src/views/settings/MemorySettings.vue')
    const css = stripCssComments(src.slice(src.indexOf('<style scoped>')))
    const body = ruleBody(css, '.memory-panel')
    expect(body).toContain('animation: yeli-fade-rise var(--duration-fast) var(--ease-out)')
    expect(body).not.toMatch(/\b(both|forwards)\b/)
  })

  describe('记忆管理：固定页头 + 单一子面板滚动区（不再用 sticky）', () => {
    const mem = () => {
      const src = read('src/views/settings/MemorySettings.vue')
      return stripCssComments(src.slice(src.indexOf('<style scoped>')))
    }

    it('.memory-head 是永远在滚动区外的普通头部块：只有 flex-shrink:0，没有 sticky / top / z-index / flow-root / box-shadow / 负 margin', () => {
      const body = ruleBody(mem(), '.memory-head')
      expect(body).toMatch(/flex-shrink:\s*0/)
      expect(body).not.toMatch(/sticky|\btop:|z-index|flow-root|box-shadow|margin-top:\s*-/)
    })

    it('.memory-page 撑满剩余高度（flex:1 + min-height:0 + 纵向 flex）；.memory-panel 是唯一滚动容器（flex:1 + min-height:0 + overflow-y:auto）', () => {
      const page = ruleBody(mem(), '.memory-page')
      expect(page).toMatch(/flex:\s*1/)
      expect(page).toMatch(/min-height:\s*0/)
      expect(page).toMatch(/display:\s*flex/)
      expect(page).toMatch(/flex-direction:\s*column/)
      expect(page).not.toMatch(/overflow/)
      const panel = ruleBody(mem(), '.memory-panel')
      expect(panel).toMatch(/flex:\s*1/)
      expect(panel).toMatch(/min-height:\s*0/)
      expect(panel).toMatch(/overflow-y:\s*auto/)
      // 滚动条位置与其他页面一致：面板向右撑过 32px 右内边距贴到窗口右缘，文字列用 padding-right 收回 720px
      expect(panel).toMatch(/margin:\s*0 -32px 0 -4px/)
      expect(panel).toMatch(/padding:\s*0 calc\(32px \+ max\(0px, 100% - 720px\)\) 24px 4px/)
      expect(ruleBody(mem(), '.memory-head')).toMatch(/max-width:\s*720px/)
      // 与 .settings-content 同款 2px 细滚动条
      expect(ruleBody(mem(), '.memory-panel::-webkit-scrollbar')).toMatch(/width:\s*2px/)
    })

    it('SettingsView：仅在「记忆管理」页给 .settings-content 加 is-locked（纵向 flex + overflow-y:hidden），内层页面容器撑满剩余高度，其余子节点（降级 banner）不被压缩', () => {
      const src = read('src/views/SettingsView.vue')
      expect(src).toMatch(/class="settings-content" :class="\{ 'is-locked': activeSettingsTab === 'memory' \}"/)
      const css = stripCssComments(src.slice(src.indexOf('<style scoped>')))
      const locked = ruleBody(css, '.settings-content.is-locked')
      expect(locked).toMatch(/display:\s*flex/)
      expect(locked).toMatch(/flex-direction:\s*column/)
      expect(locked).toMatch(/overflow-y:\s*hidden/)
      expect(ruleBody(css, '.settings-content.is-locked > :not(.settings-page-inner)')).toMatch(/flex-shrink:\s*0/)
      const inner = ruleBody(css, '.settings-content.is-locked > .settings-page-inner')
      expect(inner).toMatch(/max-width:\s*none/)
      expect(locked).toMatch(/padding-bottom:\s*0/)
      expect(inner).toMatch(/flex:\s*1 1 0/)
      expect(inner).toMatch(/min-height:\s*0/)
      expect(inner).toMatch(/flex-direction:\s*column/)
      // 默认模式不变：其他页面仍由 .settings-content 整页滚动
      expect(ruleBody(css, '.settings-content')).toMatch(/overflow-y:\s*auto/)
    })
  })
})
