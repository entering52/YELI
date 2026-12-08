// 设置页开关「水合期禁动画」的静态约定：
//  ① 样式：settings-shared.css 的 .settings-hydrating 把两套开关（.switch / .toggle-track）的
//     所有子元素与伪元素过渡全部关掉，且不引入 transition: all / 字面量颜色；
//  ② 凡是含开关的设置页，要么根节点挂 settings-hydrating 并通过 useSettingsHydration 包住首次读配置，
//     要么在下面的「已有更强门控」名单里登记理由——新增带开关的页面不处理就会红；
//  ③ 名单里的页面（常规 / 关怀 / MCP / Skill）确实是「开关在配置读完后才挂载」，名单不是白名单摆设。
import { readdirSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, it, expect } from 'vitest'

const read = (rel: string) => readFileSync(resolve(process.cwd(), rel), 'utf8').replace(/\r\n/g, '\n')
const stripCssComments = (s: string) => s.replace(/\/\*[\s\S]*?\*\//g, '')

/** 纳入水合期的页面（根节点必须挂 settings-hydrating，且读取经 hydrate 包裹） */
const HYDRATED_PAGES = [
  'EmotionLinkSettings',
  'ImSettings',
  'TtsSettings',
  'MediaGenSettings',
  'A2aSettings',
] as const

/** 开关只在配置读完后才挂载（不渲染默认值，更强的保证），因此不需要水合期。键 = 文件名，值 = 理由 */
const GATED_PAGES: Record<string, string> = {
  GeneralSettings: '开关全部在 v-if="settingsLoaded" 区块内，getBatch 读完才挂载',
  PerceptionCareSettings: '整个组件 v-if="loaded"，读完才挂载',
  McpSettings: '开关在 v-for 节点列表里，列表读完才有节点',
  SkillSettings: '开关在 v-for Skill 列表里，列表读完才有节点',
}

/** 只看模板里真实使用的 class（注释、样式里提到类名不算） */
const templateOf = (src: string) =>
  src.slice(src.indexOf('<template>'), src.indexOf('<style')).replace(/<!--[\s\S]*?-->/g, '')
const hasSwitch = (src: string) => /class="[^"]*\b(switch|toggle-track)\b/.test(templateOf(src))

describe('水合期样式（settings-shared.css）', () => {
  const css = stripCssComments(read('src/styles/settings-shared.css'))
  const start = css.indexOf('.settings-hydrating .switch .slider,')
  const body = start < 0 ? '' : css.slice(start, css.indexOf('}', start) + 1)

  it('存在 .settings-hydrating 规则，覆盖两套开关的全部子元素与伪元素', () => {
    expect(body).not.toBe('')
    for (const sel of [
      '.settings-hydrating .switch .slider',
      '.settings-hydrating .switch .slider::before',
      '.settings-hydrating .switch .slider::after',
      '.settings-hydrating .toggle-track',
      '.settings-hydrating .toggle-track::after',
      '.settings-hydrating .toggle-knob',
    ]) {
      expect(body, sel).toContain(sel)
    }
  })

  it('规则体只做 transition: none（不用 all、不引入颜色）', () => {
    const decl = body.slice(body.indexOf('{') + 1, body.lastIndexOf('}')).trim()
    expect(decl).toBe('transition: none;')
  })

  it('被关掉的过渡确实存在于开关本体样式里（规则不是对着空气写的）', () => {
    for (const sel of ['.switch .slider', '.switch .slider::before', '.switch .slider::after', '.toggle-track', '.toggle-track::after', '.toggle-knob']) {
      const i = css.indexOf(`\n${sel} {`)
      expect(i, `${sel} 的基础规则`).toBeGreaterThan(-1)
      expect(css.slice(i, css.indexOf('}', i)), `${sel} 带 transition`).toMatch(/transition:/)
    }
  })
})

describe('各设置页接入水合期', () => {
  for (const name of HYDRATED_PAGES) {
    it(`${name}：根节点挂 settings-hydrating，读取经 useSettingsHydration 的 hydrate 包裹`, () => {
      const src = read(`src/views/settings/${name}.vue`)
      expect(src).toContain("import { useSettingsHydration } from '@/composables/useSettingsHydration'")
      expect(src).toMatch(/const \{ hydrating, hydrate \} = useSettingsHydration\(/)
      expect(src).toMatch(/<div class="settings-page[^"]*" :class="\{ 'settings-hydrating': hydrating \}">/)
      expect(src).toMatch(/\bhydrate\(/)
    })
  }

  it('带开关的设置页必须二选一：接入水合期，或在名单里登记「开关读完才挂载」的理由', () => {
    const dir = 'src/views/settings'
    const files = readdirSync(resolve(process.cwd(), dir)).filter((f) => f.endsWith('.vue'))
    const unhandled: string[] = []
    for (const f of files) {
      const name = f.replace(/\.vue$/, '')
      if (!hasSwitch(read(`${dir}/${f}`))) continue
      if ((HYDRATED_PAGES as readonly string[]).includes(name)) continue
      if (name in GATED_PAGES) continue
      unhandled.push(name)
    }
    expect(unhandled, '这些页面有开关但既没接入水合期也没登记门控理由').toEqual([])
  })
})

describe('「已有更强门控」名单的页面确实如此', () => {
  it('GeneralSettings：每一个 .switch 都落在 v-if="settingsLoaded" 区块内', () => {
    const lines = read('src/views/settings/GeneralSettings.vue').split('\n')
    let gated = false
    let switches = 0
    for (const line of lines) {
      if (/^ {4}<div v-if="settingsLoaded"/.test(line)) gated = true
      else if (/^ {4}<div[ >]/.test(line)) gated = false // 其它顶层区块（无门控）
      if (/class="switch"/.test(line)) {
        switches++
        expect(gated, `未受 settingsLoaded 门控的开关：${line.trim()}`).toBe(true)
      }
    }
    expect(switches).toBeGreaterThan(0)
  })

  it('PerceptionCareSettings：根节点 v-if="loaded"', () => {
    expect(read('src/views/settings/PerceptionCareSettings.vue')).toMatch(/<div v-if="loaded" class="care-group">/)
  })

  it('McpSettings / SkillSettings：开关位于 v-for 列表项内', () => {
    for (const name of ['McpSettings', 'SkillSettings']) {
      const tpl = templateOf(read(`src/views/settings/${name}.vue`))
      const toggleAt = tpl.search(/class="[^"]*\btoggle-track\b/)
      expect(toggleAt, `${name} 模板里有开关`).toBeGreaterThan(-1)
      expect(tpl.slice(0, toggleAt), `${name} 的开关之前有 v-for`).toMatch(/v-for=/)
    }
  })
})
