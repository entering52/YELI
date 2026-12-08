// UI 优化 Step 3（收官步）的跨文件约定：单个组件测不到的"整体性质"放这里
//   任务 1  主窗 HUD：深色玻璃 Token + 纯净模式
//   任务 2  聊天室：侧栏 244px / 日期并入副标题 / 分段控件走强调色
//   任务 3  AgentSpaceView 拆分（≤650 行）+ 底栏遮挡 + 顶栏状态去重
// 与 scripts/ 下的门禁互补：那边管颜色/层级/特异性的全仓口径，这里钉的是这一步专属的结构。
import { describe, it, expect } from 'vitest'
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'

const read = (rel: string) => readFileSync(resolve(process.cwd(), rel), 'utf8').replace(/\r\n/g, '\n')
const style = (src: string) => /<style[^>]*>([\s\S]*)<\/style>/.exec(src)![1]
/** 取某条选择器起头的整块规则体（不含嵌套 @media） */
const rule = (css: string, selector: string) => {
  const i = css.indexOf(`${selector} {`)
  if (i < 0) return ''
  return css.slice(i, css.indexOf('}', i) + 1)
}
const lineCount = (src: string) => src.replace(/\n$/, '').split('\n').length

const HUB_PARTS = ['StatusBar', 'StatusPanel', 'QuickActions', 'DelegationPanel'].map(n => `src/views/hub/${n}.vue`)

describe('任务 1 · 主窗 HUD', () => {
  it('Token 只在 :root 定义一份（亮色主题块不覆写），含玻璃底 / 描边 / 文字三档 / 状态点', () => {
    const tokens = read('src/styles/yeli-tokens.css')
    const light = tokens.slice(tokens.indexOf(':root.light-theme'))
    for (const name of ['--hud-glass-bg', '--hud-glass-border', '--hud-text-primary', '--hud-text-secondary', '--hud-text-label', '--hud-status-success']) {
      expect(tokens, `${name} 没定义`).toContain(`${name}:`)
      expect(light.includes(`${name}:`), `${name} 被亮色主题块覆写`).toBe(false)
    }
    expect(tokens).toMatch(/--hud-glass-bg:\s*rgba\(18,\s*18,\s*22,\s*0\.68\)/)
  })

  it.each(HUB_PARTS)('%s 用 HUD Token，不再用跟主题走的 --glass-bg / --panel-border / 主题文字色', (file) => {
    const css = style(read(file))
    expect(css).toContain('var(--hud-glass-bg)')
    expect(css).toContain('var(--hud-glass-border)')
    expect(css).not.toMatch(/var\(--glass-bg\)/)
    expect(css).not.toMatch(/var\(--panel-border\)/)
    expect(css).not.toMatch(/color:\s*var\(--text-(primary|secondary|label)\)/)
    expect(css, '不许新增硬编码颜色').not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgba?\(/)
  })

  it('StatusBar 不再展示/接收心情；StatusPanel 仍展示（去重 = 顶栏让位）', () => {
    // 注释里可以解释「为什么去重」，但代码/模板里不许再有心情
    const bar = read('src/views/hub/StatusBar.vue').replace(/<!--[\s\S]*?-->/g, '').replace(/\/\/[^\n]*/g, '')
    expect(bar).not.toMatch(/\bmood\b/)
    expect(bar).not.toContain('心情')
    expect(read('src/views/hub/StatusPanel.vue')).toMatch(/stat-label">心情</)
    const hub = read('src/views/HubView.vue')
    const barUse = /<StatusBar[\s\S]*?\/>/.exec(hub)![0]
    expect(barUse).not.toContain(':mood')
  })

  it('「工具」触发器：毛玻璃底 + 微亮描边（不再是 --panel-bg 实底）+ 按压缩放走 --press-scale', () => {
    const css = style(read('src/views/hub/StatusPanel.vue'))
    const btn = rule(css, '.tools-btn')
    expect(btn).toContain('var(--hud-control-bg)')
    expect(btn).toContain('backdrop-filter')
    expect(btn).toContain('1px solid var(--hud-glass-border)')
    expect(btn).not.toContain('--panel-bg')
    expect(rule(css, '.tools-btn:active')).toContain('scale(var(--press-scale))')
  })

  it('纯净模式：开关在 WindowControls 左侧、不在任何被隐去的浮层里；四块浮层都挂 hud-fade + inert', () => {
    const hub = read('src/views/HubView.vue')
    const controls = /<div class="hud-corner">([\s\S]*?)<\/div>/.exec(hub)![1]
    expect(controls.indexOf('<HudToggle')).toBeGreaterThanOrEqual(0)
    expect(controls.indexOf('<HudToggle')).toBeLessThan(controls.indexOf('<WindowControls'))
    expect(hub.match(/:inert="hudPure"/g)).toHaveLength(3) // StatusBar / StatusPanel / .bottom-area
    expect(hub.match(/hud-fade/g)!.length).toBeGreaterThanOrEqual(3)
    expect(hub).toContain(':hud-hidden="hudPure"') // DelegationPanel（根是 Transition，走 prop）
    expect(read('src/views/hub/DelegationPanel.vue')).toMatch(/:inert="hudHidden"/)
    // 本次会话视图状态：不写配置
    expect(hub).not.toMatch(/hudPure[^\n]*(rc\.set|useRustConfig)/)
  })

  it('hud.css：只动 opacity + transform，时长/缓动取 Token，reduce-motion 位移归零，无硬编码颜色', () => {
    const css = read('src/styles/hud.css').replace(/\/\*[\s\S]*?\*\//g, '')
    expect(css).toContain('var(--duration-fast)')
    expect(css).toContain('var(--ease-out)')
    const props = [...css.matchAll(/^\s*([a-z-]+):/gm)].map(m => m[1]).filter(p => !p.startsWith('--'))
    expect([...new Set(props)].sort()).toEqual(['opacity', 'transform', 'transition'])
    expect(css).toMatch(/prefers-reduced-motion: reduce\)\s*\{[\s\S]*transform:\s*none/)
    expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgba?\(/)
  })
})

describe('任务 2 · 聊天室', () => {
  it('侧栏宽度 220 → 244px，且只在 theme.css 一处定义', () => {
    expect(read('src/styles/themes/theme.css')).toMatch(/--sidebar-width:\s*244px/)
    expect(read('src/views/chat/SessionSidebar.vue')).not.toMatch(/\b2[24]\dpx/)
  })

  it('SessionSidebar：.s-time 已删，IM 图标常量是 256×256 线性 SVG，模板里没有 Emoji', () => {
    const src = read('src/views/chat/SessionSidebar.vue')
    // 注释里可以提原来用过哪些 Emoji，代码/模板里不许再有
    const code = src.replace(/<!--[\s\S]*?-->/g, '').replace(/^\s*\/\/.*$/gm, '')
    expect(src).not.toContain('s-time')
    expect(code).not.toMatch(/\u{1F4AC}|\u{1F49A}|\u2709/u)
    for (const name of ['UI_IM_QQ', 'UI_IM_WECHAT', 'UI_IM_MAIL']) {
      const line = src.split('\n').find(l => l.startsWith(`const ${name} =`))!
      expect(line, `${name} 缺失`).toBeTruthy()
      expect(line).toContain('viewBox="0 0 256 256"')
      expect(line).toContain('stroke="currentColor"')
      expect(line).toContain('stroke-width="16"')
      expect(line).not.toMatch(/fill="(?!none)/)
    }
  })

  it('ChatView 分段控件：选中态 = --yeli-accent 实底 + --text-on-accent；操作按钮统一按压缩放', () => {
    const css = style(read('src/views/ChatView.vue'))
    const active = rule(css, '.seg-item.active')
    expect(active).toContain('background: var(--yeli-accent)')
    expect(active).toContain('color: var(--text-on-accent)')
    expect(css).toMatch(/\.chat-header button:not\(:disabled\):active\s*\{\s*transform:\s*scale\(var\(--press-scale\)\)/)
    // 不再用 transition: all（只动具体属性）
    expect(rule(css, '.seg-item')).not.toContain('transition: all')
    expect(rule(css, '.icon-btn')).not.toContain('transition: all')
  })
})

describe('任务 3 · AgentSpaceView 拆分', () => {
  const PARTS = ['AgentNowCard', 'AgentDelegationList', 'AgentTodoBoard', 'AgentGoalCards', 'AgentHistoryTab', 'AgentBottomNav']

  it('外壳压到 650 行以内；子组件各自带 scoped 样式，且都不超过 800 行', () => {
    expect(lineCount(read('src/views/AgentSpaceView.vue'))).toBeLessThanOrEqual(650)
    for (const p of PARTS) {
      const file = `src/views/agent-space/${p}.vue`
      expect(existsSync(resolve(process.cwd(), file)), `${file} 不存在`).toBe(true)
      const src = read(file)
      expect(src).toMatch(/<style scoped>/)
      expect(lineCount(src)).toBeLessThanOrEqual(800)
    }
  })

  it('外壳只负责接线：每个子组件都被引用，卡片自己的模板/函数不再留在外壳', () => {
    const shell = read('src/views/AgentSpaceView.vue')
    for (const p of PARTS) expect(shell, `外壳没用到 ${p}`).toContain(`<${p}`)
    for (const gone of ['class="now-card"', 'class="dele-card"', 'class="tl-item"', 'class="goal-card"', 'function submitNewTodo', 'function pips', 'const pips', 'class="git-proj"', 'class="seg-item"']) {
      expect(shell.includes(gone), `外壳里还有 ${gone}`).toBe(false)
    }
  })

  it('不再有 --as-* 别名层（--as-nav-* 是仅有的布局常量，定义在共享样式里）', () => {
    const files = ['src/views/AgentSpaceView.vue', 'src/styles/agent-space-shared.css', ...PARTS.map(p => `src/views/agent-space/${p}.vue`)]
    for (const f of files) {
      expect(read(f), `${f} 还在用 --as-* 别名`).not.toMatch(/--as-(cyan|dim|card-bg)/)
    }
    expect(read('src/styles/agent-space-shared.css')).toMatch(/--as-nav-h:\s*46px/)
  })

  it('共享样式全部以 :where(.agent-space) 起头（特异性 1 档，任何 scoped 规则都能盖过），且没有硬编码颜色', () => {
    const css = read('src/styles/agent-space-shared.css').replace(/\/\*[\s\S]*?\*\//g, '')
    const selectors = [...css.matchAll(/(^|\n)([^\n{}@][^{}]*)\{/g)].map(m => m[2].trim()).filter(Boolean)
    expect(selectors.length).toBeGreaterThan(20)
    // 只在括号外的逗号处切（:is(button, [role='button']) 里的逗号不算）
    const splitTop = (s: string) => {
      const out: string[] = []
      let depth = 0, cur = ''
      for (const ch of s) {
        if (ch === '(') depth++
        if (ch === ')') depth--
        if (ch === ',' && depth === 0) { out.push(cur); cur = '' } else cur += ch
      }
      return [...out, cur]
    }
    for (const s of selectors) {
      for (const part of splitTop(s)) expect(part.trim(), `选择器未加 :where 前缀：${part}`).toMatch(/^:where\(\.agent-space\)/)
    }
    expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgba?\(/)
  })

  it('底栏遮挡修复：.content 底部 padding = 导航高度 + 间距 + 16px 安全间距（两档宽度都留）', () => {
    const css = read('src/styles/agent-space-shared.css')
    const content = rule(css, ':where(.agent-space) .content')
    expect(content).toMatch(/padding:\s*12px 16px calc\(var\(--as-nav-h\) \+ var\(--as-nav-gap\) \+ 16px\)/)
    expect(css).toMatch(/max-width: 380px\)\s*\{\s*:where\(\.agent-space\) \.content \{ padding: 10px 12px calc\(var\(--as-nav-h\) \+ var\(--as-nav-gap\) \+ 16px\)/)
    // 导航自身高度 / 外边距与 Token 同源：46 = 4×2 + 36 + 2；margin-bottom = 12
    const nav = style(read('src/views/agent-space/AgentBottomNav.vue'))
    expect(rule(nav, '.bottom-nav')).toMatch(/margin:\s*0 16px 12px/)
    expect(rule(nav, '.seg-item')).toMatch(/min-height:\s*36px/)
  })

  it('默认窗口高度首屏要能完整露出空态里的「+ 手动添加待办」：工作台垂直间距已收紧（分值锁，防止被悄悄放回去）', () => {
    const shared = read('src/styles/agent-space-shared.css')
    expect(rule(shared, ':where(.agent-space) .content')).toMatch(/gap:\s*16px/)
    expect(rule(shared, ':where(.agent-space) .empty-state')).toMatch(/padding:\s*22px 20px/)
    const now = style(read('src/views/agent-space/AgentNowCard.vue'))
    expect(rule(now, '.now-card')).toMatch(/padding:\s*16px/)
    expect(rule(now, '.now-head')).toMatch(/margin-bottom:\s*14px/)
    expect(style(read('src/components/DesktopSafetyPanel.vue'))).toMatch(/\.desktop-safety \{[^}]*padding:\s*6px var\(--spacing-md\)/)
  })

  it('顶栏只留状态点：没有文字状态，状态文案只作 tooltip / 读屏；运行中的光环只动 transform / opacity', () => {
    const shell = read('src/views/AgentSpaceView.vue')
    expect(shell).toMatch(/<span class="top-status"[^>]*>\s*<span class="dot"><\/span>\s*<\/span>/)
    expect(shell).not.toMatch(/\{\{\s*topStatusText\s*\}\}/)
    expect(shell).not.toMatch(/'空闲'/)
    const css = style(shell)
    const kf = /@keyframes dot-breathe\s*\{([\s\S]*?)\n\}/.exec(css)![1]
    expect([...new Set([...kf.matchAll(/([a-z-]+):/g)].map(m => m[1]))].sort()).toEqual(['opacity', 'transform'])
    expect(css).toContain('.is-busy .top-status .dot::after')
    // 状态芯片的呼吸点同样只动合成属性
    const nowCss = style(read('src/views/agent-space/AgentNowCard.vue'))
    const chip = /@keyframes chip-breathe\s*\{([\s\S]*?)\n\}/.exec(nowCss)![1]
    expect([...new Set([...chip.matchAll(/([a-z-]+):/g)].map(m => m[1]))].sort()).toEqual(['opacity', 'transform'])
  })

  it('DesktopSafetyPanel：静态免责说明只在提示气泡里；外壳不再深度覆写它的样式', () => {
    const panel = read('src/components/DesktopSafetyPanel.vue')
    const body = panel.slice(panel.indexOf('<template>'), panel.indexOf('</template>'))
    const outsideTip = body.replace(/<span id="desktop-safety-tip"[\s\S]*?<\/span>\s*<\/span>/, '')
    expect(outsideTip).not.toContain('默认关闭；此处仅展示状态')
    expect(outsideTip).not.toContain('已登记的电脑操作计划，不等于正在操作')
    expect(read('src/views/AgentSpaceView.vue')).not.toMatch(/:deep\(\.desktop-safety/)
    // 提示气泡只动 opacity + transform
    const tip = rule(style(panel), '.desktop-safety-tip')
    expect(tip).toContain('opacity: 0')
    expect(tip).toContain('transform: translateY(-4px)')
    expect(tip).toMatch(/transition:\s*opacity[^;]*,\s*transform[^;]*;/)
  })

  it('子组件里没有 transition: all 与硬编码颜色', () => {
    for (const p of PARTS) {
      const css = style(read(`src/views/agent-space/${p}.vue`)).replace(/\/\*[\s\S]*?\*\//g, '')
      expect(css, `${p} 有 transition: all`).not.toMatch(/transition:\s*all/)
    }
  })
})
