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

  it('侧栏按分组渲染（小标题 + 组内选项），退出键文案是「退出夜璃」', () => {
    const tpl = stripHtmlComments(/<template>([\s\S]*)<\/template>/.exec(src)?.[1] ?? '')
    expect(tpl).toContain('v-for="group in settingsTabGroups"')
    expect(tpl).toContain('class="sidebar-group-title"')
    expect(tpl).toMatch(/退出夜璃\s*<\/button>/)
    expect(tpl).not.toMatch(/>\s*退出\s*<\/button>/)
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

  it('记忆管理页头 + 子 Tab 用 sticky 固定：不透明底色、往上盖住 12px 空隙、flow-root 关住子 Tab 的外边距、没有负 margin（不压降级 banner）', () => {
    const src = read('src/views/settings/MemorySettings.vue')
    const body = ruleBody(stripCssComments(src.slice(src.indexOf('<style scoped>'))), '.memory-head')
    expect(body).toMatch(/position:\s*sticky/)
    expect(body).toMatch(/top:\s*12px/)
    expect(body).toMatch(/z-index:\s*var\(--z-raised\)/)
    expect(body).toMatch(/display:\s*flow-root/)
    expect(body).toMatch(/background:\s*var\(--clr-surface-container-lowest\)/)
    expect(body).toMatch(/box-shadow:\s*0 -12px 0 0 var\(--clr-surface-container-lowest\)/)
    expect(body).not.toMatch(/margin-top:\s*-/)
    expect(body).not.toMatch(/transition|animation/)
  })
})
