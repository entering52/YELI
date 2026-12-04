// 懒加载 Markdown / 代码高亮重型依赖（marked + DOMPurify + highlight.js + 19 语言）
// 首次引用本模块即触发动态 import；ready 为 true 后 highlightCode/renderMd 可用。
// 加载完成前返回 HTML 转义的纯文本（安全兜底），ready 翻转后响应式重渲染。
// 设计目标：把数百 KB 的 markdown/highlight 依赖从聊天视图首屏关键路径上移出，
// 空聊天瞬时可用，首条消息渲染时再按需加载（bundle-dynamic-imports）。
import { ref } from 'vue'

export const rendererReady = ref(false)

let _marked: typeof import('marked')['marked'] | null = null
let _DOMPurify: typeof import('dompurify')['default'] | null = null
let _hljs: typeof import('highlight.js/lib/core')['default'] | null = null

let _loadPromise: Promise<void> | null = null

export function ensureRenderer(): Promise<void> {
  if (rendererReady.value) return Promise.resolve()
  if (_loadPromise) return _loadPromise
  _loadPromise = (async () => {
    const [
      markedMod, dompurifyMod, hljsMod, _css,
      bash, c, cpp, csharp, css, dart, go, java, javascript, json,
      kotlin, markdown, php, python, rust, sql, swift, typescript, xml, yaml,
    ] = await Promise.all([
      import('marked'),
      import('dompurify'),
      import('highlight.js/lib/core'),
      import('highlight.js/styles/github-dark.css'),
      import('highlight.js/lib/languages/bash'),
      import('highlight.js/lib/languages/c'),
      import('highlight.js/lib/languages/cpp'),
      import('highlight.js/lib/languages/csharp'),
      import('highlight.js/lib/languages/css'),
      import('highlight.js/lib/languages/dart'),
      import('highlight.js/lib/languages/go'),
      import('highlight.js/lib/languages/java'),
      import('highlight.js/lib/languages/javascript'),
      import('highlight.js/lib/languages/json'),
      import('highlight.js/lib/languages/kotlin'),
      import('highlight.js/lib/languages/markdown'),
      import('highlight.js/lib/languages/php'),
      import('highlight.js/lib/languages/python'),
      import('highlight.js/lib/languages/rust'),
      import('highlight.js/lib/languages/sql'),
      import('highlight.js/lib/languages/swift'),
      import('highlight.js/lib/languages/typescript'),
      import('highlight.js/lib/languages/xml'),
      import('highlight.js/lib/languages/yaml'),
    ])
    _marked = markedMod.marked
    _DOMPurify = dompurifyMod.default
    _hljs = hljsMod.default
    _hljs.registerLanguage('bash', bash.default)
    _hljs.registerLanguage('c', c.default)
    _hljs.registerLanguage('cpp', cpp.default)
    _hljs.registerLanguage('csharp', csharp.default)
    _hljs.registerLanguage('css', css.default)
    _hljs.registerLanguage('dart', dart.default)
    _hljs.registerLanguage('go', go.default)
    _hljs.registerLanguage('java', java.default)
    _hljs.registerLanguage('javascript', javascript.default)
    _hljs.registerLanguage('json', json.default)
    _hljs.registerLanguage('kotlin', kotlin.default)
    _hljs.registerLanguage('markdown', markdown.default)
    _hljs.registerLanguage('php', php.default)
    _hljs.registerLanguage('python', python.default)
    _hljs.registerLanguage('rust', rust.default)
    _hljs.registerLanguage('sql', sql.default)
    _hljs.registerLanguage('swift', swift.default)
    _hljs.registerLanguage('typescript', typescript.default)
    _hljs.registerLanguage('xml', xml.default)
    _hljs.registerLanguage('yaml', yaml.default)
    _marked.setOptions({ gfm: true, breaks: true })
    rendererReady.value = true
  })().catch((e) => {
    _loadPromise = null
    console.error('[markdownRenderer] 加载失败:', e)
    throw e
  })
  return _loadPromise
}

// 模块加载即启动（不阻塞）：首条消息渲染时大概率已就绪
void ensureRenderer()

export const escapeHtml = (s: string) =>
  s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')

const renderCache = new Map<string, string>()
function cached(key: string, fn: () => string): string {
  const hit = renderCache.get(key)
  if (hit !== undefined) return hit
  const out = fn()
  if (renderCache.size > 500) renderCache.clear()
  renderCache.set(key, out)
  return out
}

export function hasLanguage(lang: string): boolean {
  const hljs = _hljs
  if (!hljs) return false
  return !!hljs.getLanguage(normalizeLang(lang))
}

// ── codex-main 移植：语言别名解析（highlight.rs find_syntax）──
// hljs 内建已覆盖 c#/cs/golang/rs 等多数别名，此处只补它没有的
const LANG_ALIASES: Record<string, string> = {
  python3: 'python',
  cu: 'cpp', cuh: 'cpp', cppm: 'cpp', cxxm: 'cpp', ixx: 'cpp',
  'c-sharp': 'csharp',
}
function normalizeLang(lang: string): string {
  return LANG_ALIASES[lang.toLowerCase()] ?? lang
}

// ── codex-main 移植：高亮护栏（highlight.rs MAX_HIGHLIGHT_*）──
// 超大输入直接降级纯文本，防止 LLM 输出巨型代码块时 highlight.js 卡死主线程
const MAX_HIGHLIGHT_BYTES = 512 * 1024
const MAX_HIGHLIGHT_LINES = 10_000
const MAX_HIGHLIGHT_LINE_BYTES = 4 * 1024

function exceedsHighlightLimits(code: string): boolean {
  if (code.length > MAX_HIGHLIGHT_BYTES) return true
  let lines = 0
  let lineStart = 0
  for (let i = 0; i < code.length; i++) {
    if (code.charCodeAt(i) === 10) {
      lines++
      if (i - lineStart > MAX_HIGHLIGHT_LINE_BYTES) return true
      lineStart = i + 1
    }
  }
  if (code.length - lineStart > MAX_HIGHLIGHT_LINE_BYTES) return true
  return lines >= MAX_HIGHLIGHT_LINES
}

/** 代码高亮（带缓存 + 护栏 + 别名）：未就绪/超限/异常时返回 HTML 转义兜底 */
export function highlightCode(code: string, lang: string | null): string {
  const hljs = _hljs
  if (!hljs || exceedsHighlightLimits(code)) return escapeHtml(code)
  const norm = lang ? normalizeLang(lang) : null
  return cached(`hl\u0000${norm ?? ''}\u0000${code}`, () => {
    try {
      return norm && hljs.getLanguage(norm)
        ? hljs.highlight(code, { language: norm }).value
        : hljs.highlightAuto(code).value
    } catch {
      return escapeHtml(code)
    }
  })
}

// ── codex-main 移植：流式前缀保留（streaming/render.rs append）──
// 按顶层块切分 markdown，稳定块各自缓存渲染结果；流式期间只有增长的尾块重算，
// 历史块缓存命中 O(1)。原方案按完整文本做 key，每 token 都是新 key = 全文重算。
// 切分规则：围栏内不切；空行/标题行是块边界（列表项间无空行 → 保持同块）。
// 引用式链接定义 [ref]: url 可跨块影响渲染 → 检测到则回退全文单块渲染（codex 同策略）。
const REF_DEF_RE = /^[ \t]{0,3}\[[^\]]+\]:[ \t]*\S/m

function splitTopLevelBlocks(text: string): string[] {
  if (!text.includes('\n')) return [text]
  const lines = text.split('\n')
  const blocks: string[] = []
  let cur: string[] = []
  let inFence = false
  let fenceMarker = ''
  const flush = () => {
    if (cur.length) {
      blocks.push(cur.join('\n'))
      cur = []
    }
  }
  for (const line of lines) {
    if (inFence) {
      // 闭合围栏：行内只有围栏标记（CommonMark：闭合围栏不能带 info string）
      if (new RegExp(`^\\s{0,3}${fenceMarker}\\s*$`).test(line)) {
        inFence = false
        cur.push(line)
        continue
      }
      cur.push(line)
      continue
    }
    const fenceMatch = /^\s{0,3}(```|~~~)/.exec(line)
    if (fenceMatch) {
      inFence = true
      fenceMarker = fenceMatch[1]
      cur.push(line)
      continue
    }
    if (!inFence) {
      const isBlank = !line.trim()
      const isHeading = /^#{1,6} /.test(line)
      if (isHeading && cur.length) {
        // 标题行开启新块（前一行为空时 cur 已 flush）
        flush()
      }
      cur.push(line)
      if (isBlank) flush()
    } else {
      cur.push(line)
    }
  }
  flush()
  return blocks
}

/** Markdown 渲染（gfm+breaks → DOMPurify 消毒）：未就绪时返回转义纯文本 */
export function renderMd(text: string): string {
  const marked = _marked
  const purify = _DOMPurify
  if (!marked || !purify) return escapeHtml(text)
  if (!text) return ''
  // 引用式链接定义可影响任意距离的块 → 回退整段单块（与 codex recompute 同防御）
  if (REF_DEF_RE.test(text)) {
    return cached(`md1\u0000${text}`, () => purify.sanitize(marked.parse(text, { async: false })))
  }
  // 块级缓存：稳定块命中缓存，流式尾块重算（marked 对独立块解析结果与整文一致——
  // gfm 表格/围栏/列表均在块内自洽；HTML 块跨界的极端情形由块边界保守性兜底）
  const blocks = splitTopLevelBlocks(text)
  if (blocks.length === 1) {
    return cached(`md1\u0000${text}`, () => purify.sanitize(marked.parse(text, { async: false })))
  }
  const htmls = blocks.map((b) =>
    cached(`md1\u0000${b}`, () => purify.sanitize(marked.parse(b, { async: false }))),
  )
  return htmls.join('\n')
}
