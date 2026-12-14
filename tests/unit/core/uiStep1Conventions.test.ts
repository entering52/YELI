// 设置页 UI 优化 Step 1 的静态约定（与 scripts/ 下的 node:test 门禁互补，不新增 scripts 锚以免触动 gate-inventory 登记）：
//  ① 全部设置页统一走 SettingsPageHeader，旧的页头写法（.page-title / .settings-title / .page-header-flex / 裸 <h2>）不得回流；
//  ② 本轮新增/改写的样式只用 Token：不新增字面量颜色、不用 `transition: all`、不写裸 z-index；
//  ③ 语音/音色注册表：单位只在显式声明时显示（音色编号不再被拼上「x」）、description 与 placeholder 不是同一句话。
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, it, expect } from 'vitest'
import '@/settings/tts-registry'
import '@/settings/voice-registry'
import { registry } from '@/core/ParameterRegistry'

const read = (rel: string) => readFileSync(resolve(process.cwd(), rel), 'utf8')

const SETTINGS_PAGES = [
  // 2026-12-08 Step 2：常规 / 记忆管理从 SettingsView 抽成独立组件，页头规则随它们走
  'src/views/settings/GeneralSettings.vue',
  'src/views/settings/MemorySettings.vue',
  'src/views/settings/A2aSettings.vue',
  'src/views/settings/AiProviderSettings.vue',
  'src/views/settings/EmotionLinkSettings.vue',
  'src/views/settings/ImSettings.vue',
  'src/views/settings/MediaGenSettings.vue',
  'src/views/settings/ModelSettings.vue',
  'src/views/settings/PersonaSettings.vue',
  'src/views/settings/PluginManagerView.vue',
  'src/views/settings/ThemeSettings.vue',
  'src/views/settings/TtsSettings.vue',
]

/** 抹掉 HTML 注释，避免注释里的旧写法造成误报 */
const stripHtmlComments = (s: string) => s.replace(/<!--[\s\S]*?-->/g, '')
const templateOf = (src: string) => stripHtmlComments(/<template>([\s\S]*)<\/template>\s*(?:<style|$)/.exec(src)?.[1] ?? src)

describe('设置页统一页头（SettingsPageHeader）', () => {
  it.each(SETTINGS_PAGES)('%s 使用 SettingsPageHeader，且没有旧页头写法', (file) => {
    const src = read(file)
    const tpl = templateOf(src)
    expect(tpl, '页头必须走统一组件').toContain('<SettingsPageHeader')
    expect(src).toContain("import SettingsPageHeader from '@/components/SettingsPageHeader.vue'")
    expect(tpl).not.toMatch(/class="[^"]*\b(page-title|settings-title|page-header-flex|header-with-back)\b/)
    expect(tpl).not.toMatch(/<h2[\s>]/)
  })

  it('SettingsView 内联页（Skill/MCP）用 SettingsPageHeader，插件页的页头由 PluginManagerView 自己渲染（不重复）', () => {
    const tpl = templateOf(read('src/views/SettingsView.vue'))
    expect(tpl).not.toMatch(/class="page-title"/)
    expect(tpl).not.toMatch(/class="page-desc"/)
    for (const title of ['Skill 管理', 'MCP 节点']) {
      expect(tpl).toContain(`<SettingsPageHeader title="${title}"`)
    }
    // 插件管理标题只出现一次：在 PluginManagerView 里，不在 SettingsView 的包裹层里
    expect(tpl).not.toContain('title="插件管理"')
    expect(read('src/views/settings/PluginManagerView.vue')).toContain('title="插件管理"')
  })

  it('IM / A2A 不再自带 .settings-title 与多余内边距', () => {
    for (const f of ['src/views/settings/ImSettings.vue', 'src/views/settings/A2aSettings.vue']) {
      const src = read(f)
      expect(src).not.toMatch(/\.settings-title\s*\{/)
      expect(src).not.toMatch(/\.settings-section\s*\{\s*padding:\s*16px/)
    }
  })

  it('P0 文案：常规设置页不再有裸 Markdown 星号，「不读窗口标题」用 <strong>', () => {
    const tpl = templateOf(read('src/views/settings/GeneralSettings.vue'))
    expect(tpl).not.toContain('**')
    expect(tpl).toContain('<strong>不读窗口标题</strong>')
  })
})

describe('本轮新增样式只用 Token', () => {
  const NEW_STYLE_FILES = [
    'src/styles/settings-controls.css',
    'src/styles/settings-shared.css', // Step 2：原 SettingsView 非 scoped 块迁出后的归宿，已清掉字面量颜色与 transition: all
    'src/components/SettingsPageHeader.vue',
    'src/components/SettingsLineIcon.vue',
    'src/views/SettingsView.vue',
    'src/views/settings/SettingsSidebarNav.vue',
    'src/views/settings/GeneralSettings.vue',
    'src/views/settings/MemorySettings.vue',
    'src/views/settings/AboutSettings.vue',
  ]
  const stripCssComments = (s: string) => s.replace(/\/\*[\s\S]*?\*\//g, '')

  it.each(NEW_STYLE_FILES)('%s：无字面量颜色 / 无 transition: all / 无裸 z-index', (file) => {
    const css = stripCssComments(read(file))
    expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b/)
    expect(css).not.toMatch(/\b(?:rgb|rgba|hsl|hsla)\(/)
    expect(css).not.toMatch(/transition:\s*all\b/)
    expect(css).not.toMatch(/z-index:\s*\d{4,}/)
  })

  it('tokens 里新增的动效基线只动 transform / opacity，且减少动效有明确兜底', () => {
    const css = read('src/styles/yeli-tokens.css')
    const block = css.slice(css.indexOf('交互动效基线'))
    // 三个新 keyframes 只含 transform / opacity 两种属性
    for (const name of ['yeli-fade-rise', 'yeli-confirm-pop', 'yeli-confirm-ring']) {
      const m = new RegExp(`@keyframes ${name}\\s*\\{([\\s\\S]*?)\\n\\}`).exec(block)
      expect(m, `${name} 缺失`).toBeTruthy()
      const props = [...m![1].matchAll(/([a-z-]+)\s*:/g)].map(x => x[1])
      expect(new Set(props)).toEqual(new Set(props.filter(p => p === 'transform' || p === 'opacity')))
    }
    expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)\s*\{\s*:root\s*\{\s*--press-scale:\s*1;/)
  })
})

describe('语音/音色注册表', () => {
  it('音色编号 / 推理线程是整数步长滑块，没有声明单位 → 不显示「x」', () => {
    expect(registry.get('ttsSpeakerId')?.unit).toBeUndefined()
    expect(registry.get('numThreads')?.unit).toBeUndefined()
  })

  it('语速（倍数）显式声明单位 x', () => {
    expect(registry.get('speed')?.unit).toBe('x')
    expect(registry.get('ttsSpeed')?.unit).toBe('x')
  })

  it('任何输入框的 placeholder 与 description 都不是同一句话，也不互相包含（框内/框下不重复）', () => {
    for (const def of registry.getAll()) {
      if (!def.placeholder || !def.description) continue
      expect(def.description, def.key).not.toContain(def.placeholder)
      expect(def.placeholder, def.key).not.toContain(def.description)
    }
  })

  it('SenseVoice / VITS 目录：placeholder 是短提示，说明只在 description 里', () => {
    const asr = registry.get('asrModelDir')!
    const vits = registry.get('ttsModelDir')!
    expect(asr.placeholder).toBe('留空使用默认资源目录')
    expect(asr.description).toBe('含 model.int8.onnx + tokens.txt')
    expect(vits.placeholder).toBe('模型所在文件夹的绝对路径')
    expect(vits.description).toBe('含 model.onnx + tokens.txt + lexicon.txt')
  })
})
