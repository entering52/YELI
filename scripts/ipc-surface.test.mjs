// 锚：Tauri IPC「四张表」必须互相对得上（评审 §7.29）
// 起因：普查 `#[tauri::command]` 时发现 11 个函数带命令属性却没进 generate_handler!，
// 顺着查出一串**只写在注释里、没有门禁**的契约（build.rs:11「必须与 lib.rs generate_handler!
// 注册的命令一一对应、只多不少，否则未列出的命令在所有窗口静默失效」）。
// 本仓的 IPC 有四张表，任何一张漏项都不会编译失败：
//   ① `#[tauri::command] fn`         定义
//   ② `generate_handler![…]`         注册（不注册 = 前端 invoke 直接 not found）
//   ③ `build.rs AppManifest.commands`权限白名单（漏 = 该命令**在所有窗口静默失效**，
//      因为 manifest 一旦存在，has_app_acl_manifest 为真，未声明的命令拿不到 allow-* 权限）
//   ④ `capabilities/*.json` 的 `allow-<kebab>`（漏 = 同上，只是从"所有窗口"变成"该窗口"）
//   ⑤ 前端 `invoke('name')` 字面量（多 = 这条调用在运行时必然 reject，功能静默残缺）
// ②③④⑤ 都是文本 ⇒ 纯静态可查；rpc_handler 那条路径的**行为**由 acl.rs 的 Rust 测试查。
// 采集器是解析器 ⇒ 先有不读仓库的夹具测试（`fixtures`），再看真实仓库。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'
import { walk } from './lib-walk.mjs'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split(sep).join('/')
const ROOTP = norm(ROOT)
const ST = ROOTP + '/src-tauri'
const strip = (s) => s.replace(/\/\/[^\n]*/g, '')
/**
 * 整行 + 行尾 `//` 注释一起剥掉。
 * 必要性（夹具抓到的）：`// generate_handler![fake]` 这种**注释掉的示例**会让
 * 括号扫描从注释行起步，把注释里的名字当成注册项 —— 一张根本不存在的表就这么"活"了。
 * 只用在纯标识符列表（generate_handler / commands 白名单）上：里面没有字符串，
 * 不会因为 `http://` 这类字面量误伤。
 */
const stripLineComments = (src) =>
  src
    .split('\n')
    .filter((l) => !/^\s*\/\//.test(l))
    .map((l) => l.replace(/\/\/.*$/, ''))
    .join('\n')
const kebab = (n) => n.split('_').join('-')

// ────────────────────────── 解析器（纯函数） ──────────────────────────

/** ① `#[tauri::command]` 属性后面（可隔 #[allow] 等行）的 fn 名 */
export function parseDefinedCommands(src) {
  const lines = src.split('\n')
  const out = []
  for (let i = 0; i < lines.length; i++) {
    if (!/^\s*#\[.*tauri::command.*\]\s*(?:\/\/[^\n]*)?$/.test(lines[i])) continue
    for (let j = i + 1; j < Math.min(i + 10, lines.length); j++) {
      const m = lines[j].match(/^\s*(?:pub\s+)?(?:async\s+)?fn\s+([a-z0-9_]+)/)
      if (m) { out.push(m[1]); break }
      if (/^\s*(?:pub\s+)?(?:async\s+)?(?:struct|enum|trait|impl|mod)\b/.test(lines[j])) break
    }
  }
  return out
}

/** ② `generate_handler![…]`（可多个）里的路径末段；跳过注释里的示例 */
export function parseGeneratedHandlers(rawSrc) {
  const src = stripLineComments(rawSrc)
  const out = []
  const re = /generate_handler!\s*\[/g
  let m
  while ((m = re.exec(src))) {
    let depth = 1
    let k = re.lastIndex - 1
    while (depth > 0 && k < src.length) {
      k += 1
      if (src[k] === '[') depth += 1
      else if (src[k] === ']') depth -= 1
    }
    const body = src.slice(m.index, k + 1)
    for (const tok of strip(body.slice(body.indexOf('[') + 1, body.lastIndexOf(']'))).split(/[\s,]+/)) {
      if (!tok) continue
      const name = tok.split('::').pop()
      if (name) out.push(name)
    }
  }
  return out
}

/** ③ build.rs `AppManifest::new().commands(&["a", …])` */
export function parseManifestCommands(src) {
  const at = src.indexOf('.commands(&[')
  if (at < 0) return []
  // 收尾按"任意缩进的 ]"认，且找不到就响：原来的 '\n        ]' 把缩进写死，一改版式就 miss，
  // 而 miss 的老实现回退成读到文件末尾 ⇒ 数组之后的字面量全被当成 manifest 声明的命令（fail-open，
  // 第二百零九批的夹具实测：+ 'not_a_command'，而真仓那几格当时全绿）。
  const close = /\n[ \t]*\]/.exec(src.slice(at))
  assert.ok(close, '.commands(&[ 找到了但收尾的 ] 没找到 ⇒ 不许回退成"读完整份 build.rs"')
  const body = strip(src.slice(at, at + close.index))
  return [...body.matchAll(/"([a-z0-9_]+)"/g)].map((m) => m[1])
}

/** rpc.rs 里 `pub enum FrontendCmd` 的体（第二百零九批：终止符 `'\n}\n'` 对行尾敏感 ——
 *  CRLF 检出下 indexOf 返回 -1，`slice(at, -1)` 会把体**静默**扩到文件末尾 ⇒ 用"体里有没有这个名字"的
 *  判据全部变成真（实测：CRLF 下本锚 10/10 全绿，含那条"死属性"判据）。⇒ 归一 + 找不到收尾就红。 */
export function frontendCmdEnumBody(rpcSrc) {
  const src = rpcSrc.replace(/\r\n/g, '\n')
  const at = src.indexOf('pub enum FrontendCmd')
  assert.ok(at >= 0, '找不到 FrontendCmd 定义')
  const end = src.indexOf('\n}\n', at)
  assert.ok(end > at, 'FrontendCmd 的收尾 } 没找到 ⇒ 切片终止符失效（不许拿整个文件当体，那是假绿）')
  return src.slice(at, end)
}

/** ④ capability JSON 的 permissions：返回 `{plain:[…allow-*…], namespaced:[…带冒号的插件/内核权限…]}` */
export function parseCapabilityPerms(obj) {
  const plain = []
  const namespaced = []
  for (const p of obj?.permissions ?? []) {
    const id = typeof p === 'string' ? p : p?.identifier
    if (typeof id !== 'string') continue
    if (id.includes(':')) namespaced.push(id)
    else if (id.startsWith('allow-')) plain.push(id.slice('allow-'.length))
  }
  return { plain, namespaced }
}

/** ⑤ 前端 `invoke('name')` / `invoke<T>('name')` 字面量 */
export function parseInvokes(src) {
  return [...src.matchAll(/\binvoke(?:<[^()]*?>)?\s*\(\s*['"`]([a-z0-9_]+)['"`]/g)].map((m) => m[1])
}

/**
 * ⑤b 前端里出现过的**所有** snake_case 字符串字面量。
 * 必要性（实测）：感知只读三命令走 `invokePerceptionRead('anima_care_decisions', …)`
 * 这类封装 ⇒ 名字是参数而不是 invoke 的字面量，只看 invoke 会把它们误判成死面。
 * 代价：只要命令名以任何形态出现过就算"被引用"，判定偏松 ⇒ 用它只做"有没有人知道这个命令"，
 * 不做"调用是否合法"（后者仍由 invoke 字面量那条查）。
 */
export function parseQuotedNames(src) {
  const out = new Set()
  for (const m of src.matchAll(/['"`]([a-z][a-z0-9]*(?:_[a-z0-9]+)+)['"`]/g)) out.add(m[1])
  return out
}

/**
 * ⑥ 窗口 label → 视图文件（App.vue 的两个文本事实：loadView 的 import 目标 + 模板里的 WINDOW_LABELS key）。
 * 用来把「某个窗口挂了什么 composable」变成可检的静态事实：四张表只说明「有窗口放行了」，
 * 不说明「**调用它的那个**窗口放行了」（2026-10-22 日志：deskpet 的 turn_poll、chat-room 的 anima_recall、
 * hub 的 set_position 全部在运行时报 not allowed，而 ⑤ 只看并集 ⇒ 全绿）。
 */
/** 模板里以 windowLabel 为参数的判定函数 → WINDOW_LABELS 的 key（动态窗口池共用视图） */
const VIEW_LABEL_PREDICATES = { isFloatOverlayLabel: 'floatOverlay' }
export function parseWindowViewMap(appSrc, labelsSrc) {
  const labels = new Map()
  for (const m of labelsSrc.matchAll(/^\s*([A-Za-z]\w*):\s*'([^']+)'/gm)) labels.set(m[1], m[2])
  const loaders = new Map()
  for (const m of appSrc.matchAll(/const\s+(\w+)\s*=\s*loadView\(\s*\(\)\s*=>\s*import\(\s*['"]([^'"]+)['"]\s*\)\s*\)/g)) {
    loaders.set(m[1], m[2])
  }
  const out = new Map()
  const bind = (comp, key) => {
    const label = labels.get(key)
    assert.ok(label, `App.vue 绑定了 WINDOW_LABELS.${key}，但 windowLabels.ts 里没有这个 key`)
    const rel = loaders.get(comp)
    assert.ok(rel, `App.vue 模板用了 <${comp}>，但没找到它的 loadView(() => import(...))`)
    out.set(label, rel.replace(/^\.\//, 'src/').replace(/^@\//, 'src/'))
  }
  for (const m of appSrc.matchAll(/<(\w+)[^>]*windowLabel\s*===\s*WINDOW_LABELS\.(\w+)/g)) {
    bind(m[1], m[2])
  }
  for (const m of appSrc.matchAll(/<(\w+)[^>]*\b([A-Za-z]\w*)\(\s*windowLabel\s*\)/g)) {
    const key = VIEW_LABEL_PREDICATES[m[2]]
    if (key) bind(m[1], key)
  }
  return out
}

/**
 * ⑥c 窗口命令 → capability 权限 id。**只收 mutating 命令**：`core:window:default` 自带的是 getters
 * （allow-outer-position / allow-title / …，实测于本仓构建产物 `src-tauri/gen/schemas/acl-manifests.json`
 * 的 default_permission.permissions），那些不需要重复放行 ⇒ 下面的表如果混进 getter，夹具那条守卫断言会响。
 */
export const WINDOW_CMD_PERMS = {
  startDragging: 'core:window:allow-start-dragging',
  setPosition: 'core:window:allow-set-position',
  setOuterPosition: 'core:window:allow-set-outer-position',
  setAlwaysOnTop: 'core:window:allow-set-always-on-top',
  setAlwaysOnBottom: 'core:window:allow-set-always-on-bottom',
  setShadow: 'core:window:allow-set-shadow',
  setFocus: 'core:window:allow-set-focus',
  setMovable: 'core:window:allow-set-movable',
  setResizable: 'core:window:allow-set-resizable',
  setDecorations: 'core:window:allow-set-decorations',
  setSkipTaskbar: 'core:window:allow-set-skip-taskbar',
  setIgnoreCursorEvents: 'core:window:allow-set-ignore-cursor-events',
  setTitle: 'core:window:allow-set-title',
  setFullscreen: 'core:window:allow-set-fullscreen',
  setMaximized: 'core:window:allow-set-maximized',
  maximize: 'core:window:allow-maximize',
  unmaximize: 'core:window:allow-unmaximize',
  toggleMaximize: 'core:window:allow-toggle-maximize',
  minimize: 'core:window:allow-minimize',
  unminimize: 'core:window:allow-unminimize',
  show: 'core:window:allow-show',
  hide: 'core:window:allow-hide',
  close: 'core:window:allow-close',
  destroy: 'core:window:allow-destroy',
  center: 'core:window:allow-center',
}
/** `core:window:default` 的成员（照抄自 acl-manifests 的 default_permission，见上面注释的出处）。 */
const WINDOW_DEFAULT_SET_MEMBERS = new Set([
  'allow-get-all-windows', 'allow-scale-factor', 'allow-inner-position', 'allow-outer-position',
  'allow-inner-size', 'allow-outer-size', 'allow-is-fullscreen', 'allow-is-minimized', 'allow-is-maximized',
  'allow-is-focused', 'allow-is-decorated', 'allow-is-resizable', 'allow-is-maximizable', 'allow-is-minimizable',
  'allow-is-closable', 'allow-is-visible', 'allow-is-enabled', 'allow-title', 'allow-current-monitor',
  'allow-primary-monitor', 'allow-monitor-from-point', 'allow-available-monitors', 'allow-cursor-position',
  'allow-theme', 'allow-is-always-on-top', 'allow-internal-toggle-maximize',
])

/**
 * ⑥c 从一段源码里取出**对窗口句柄发起的**命令。
 * 牙在接收者：本仓视图里有 `agentState.destroy()`、`evo.destroy()` 这种非窗口对象的方法名，
 * 光按方法名扫会 demanded 出 `core:window:allow-destroy` ⇒ 逼人来一次过度授权（§7.280 实测）。
 * 认三种句柄形态：`getCurrentWindow().X()` / `appWindow.X()` / 由 `getCurrentWindow()`、
 * `new WebviewWindow(…)`、`WebviewWindow.getByLabel(…)` 赋值来的变量（声明式与再赋值式都算）。
 */
export function parseWindowCommandCalls(src) {
  const handles = new Set(['appWindow', 'getCurrentWindow'])
  const PRODUCER = /(?:const|let|var)?\s*(\w+)\s*(?::[^=]+)?=\s*(?:await\s+)?(?:getCurrentWindow\s*\(|new\s+WebviewWindow\s*\(|[\w.]*WebviewWindow\.getByLabel\s*\()/g
  for (const m of src.matchAll(PRODUCER)) handles.add(m[1])
  const out = new Set()
  for (const h of handles) {
    for (const m of src.matchAll(new RegExp(`\\b${h}\\s*(?:\\(\\s*\\))?\\s*(?:\\?\\.|\\.)\\s*(\\w+)\\s*\\(`, 'g'))) {
      const perm = WINDOW_CMD_PERMS[m[1]]
      if (perm) out.add(perm)
    }
  }
  return out
}

/**
 * ⑥c `<WindowControls>` 挂载点 → 该组件**在自己的窗口上**会发起的命令。
 * 组件本体用 `getCurrentWindow()` ⇒ 发起窗 = 挂载它的那扇窗；按钮渲染与 close 语义全由 props 决定，
 * 所以要求必须按挂载点的 props 推导（不按 props 一律要全套 = 过度授权，settings 不该有 toggle-maximize）。
 */
export function parseWindowControlsMounts(src) {
  const out = []
  for (const m of src.matchAll(/<WindowControls([^>]*?)\/?>/g)) {
    const attrs = m[1]
    // 静态不知道绑的是什么 ⇒ 只要绑了就算"会渲染最大化按钮"（宁可多要一条权限，也不要漏一条运行时拒绝）；
    // 只有字面 "false" 才当它不渲染。裸 `maximizable` = 显式 true。
    const bound = /(?:^|\s):maximizable\s*=\s*"([^"]*)"/.exec(attrs)
    const maximizable = bound ? bound[1] !== 'false' : /(?:^|\s)maximizable(?![\w-])/.test(attrs)
    const am = /(?::close-action|close-action)="'?([a-z]+)'?"/.exec(attrs)
    out.push({ maximizable, closeAction: am ? am[1] : 'close' })
  }
  return out
}

// ────────────────────────── 夹具：不读仓库先证明解析器本身对 ──────────────────────────


const fixtures = () => {
  const rs = [
    '#[tauri::command]',
    'async fn alpha_cmd() -> i32 { 0 }',
    '#[tauri::command]',
    '#[allow(dead_code)]',
    'pub fn beta_cmd() {}',
    'fn not_a_cmd() {}',
    '#[tauri::command] // 属性同行带注释',
    'fn gamma_cmd() {}',
    '/* #[tauri::command] */',
    'fn commented_out() {}',
  ].join('\n')
  assert.deepEqual(parseDefinedCommands(rs), ['alpha_cmd', 'beta_cmd', 'gamma_cmd'], '命令定义解析：跨 #[allow] 行、同行注释、块注释')

  const lib = [
    '    let builder = Builder::new(); // generate_handler![fake_not_here]',
    '        .invoke_handler(tauri::generate_handler![',
    '            alpha_cmd,',
    '            plugin::beta_cmd,',
    '            // gamma_cmd,',
    '        ]);',
    '    // 第二处 generate_handler![',
    '    other_cmd,',
    '    ]',
  ].join('\n')
  assert.deepEqual(parseGeneratedHandlers(lib), ['alpha_cmd', 'beta_cmd'], '注册表解析：注释里的示例不算，路径取末段')

  const build = ['.commands(&[', '            "alpha_cmd", // 行内注释', '            "beta_cmd",', '        ]),'].join('\n')
  assert.deepEqual(parseManifestCommands(build), ['alpha_cmd', 'beta_cmd'], 'manifest 解析：吃掉行内注释')

  // 第二百零九批在册⑨：收尾方括号原本按**八个空格**认（'\n        ]'）。缩进一改就找不到 ⇒ 老实现回退成"读到文件末尾"，
  // 数组之后的字面量会被一起当成 manifest 声明的命令 —— 而 ④⊆③ 那类"能力必须在 manifest 里声明"的判据
  // 会对着这个膨胀后的集合通过（fail-open）。⇒ 一格钉缩进、一格钉"找不到收尾必须响"。
  const buildShallow = ['.commands(&[', '    "alpha_cmd",', '  ],', '  .something_else(&[', '    "not_a_command",', '  ])'].join('\n')
  assert.deepEqual(parseManifestCommands(buildShallow), ['alpha_cmd'], 'manifest 解析：收尾方括号缩进不同也算闭合（数组之后的字面量不许进面）')
  assert.throws(
    () => parseManifestCommands('.commands(&[\n    "alpha_cmd",\n'),
    /收尾|没找到/,
    'manifest 解析：找不到收尾 ] 时必须响亮失败，不许回退成"读完整份文件"'
  )

  const cap = parseCapabilityPerms({
    permissions: ['allow-alpha-cmd', 'core:window:allow-create', { identifier: 'allow-beta-cmd' }, 'fs:scope', 'deny-gamma-cmd', 42],
  })
  assert.deepEqual(cap.plain, ['alpha-cmd', 'beta-cmd'], 'capability 解析：只取裸 allow-*')
  assert.deepEqual(cap.namespaced, ['core:window:allow-create', 'fs:scope'], '带冒号的按插件/内核权限归类')

  const fe = [
    "await invoke('alpha_cmd', { a: 1 })",
    "const x = await invoke<Foo>('beta_cmd', { n: invokeCount('skip') })",
    "invoke(`gamma_cmd`)",
    "invoke<'a | b'>('delta_cmd')",
    "invokePlugin('nope_cmd')",
  ].join('\n')
  assert.deepEqual(parseInvokes(fe), ['alpha_cmd', 'beta_cmd', 'gamma_cmd', 'delta_cmd'], 'invoke 解析：泛型/模板串都算，非 invoke 前缀不算')
  assert.deepEqual(parseInvokes("invoke('bad-name')"), [], '非 snake_case 的字面量不该被静默吞掉')

  const q = parseQuotedNames(
    [
      "invokePerceptionRead('anima_care_decisions', { limit }, [])",
      'const k = `a_b`',
      "const label = 'Human Readable'",
      "const p = 'no_underscore_needed_but_class_names_excluded'",
      "invoke('x_one')",
      "const n = 1 // 'in_comment_not_counted' 是 Rust 风格注释，前端 // 行里的引号不算字面量？算 —— 见下条说明",
    ].join('\n'),
  )
  assert.ok(q.has('anima_care_decisions'), '作为参数传递的命令名必须被认出来')
  assert.ok(q.has('x_one') && q.has('no_underscore_needed_but_class_names_excluded'), '任何位置的 snake_case 字面量都算')
  assert.ok(!q.has('Human Readable'), '非 snake_case 不算')

  const app = [
    "const HubView = loadView(() => import('./views/HubView.vue'));",
    "const ChatView = loadView(() => import('./views/ChatView.vue'));",
    "const FloatOverlayView = loadView(() => import('./views/FloatOverlayView.vue'));",
    '<HubView v-if="windowLabel === WINDOW_LABELS.hub" />',
    '<ChatView v-else-if="windowLabel === WINDOW_LABELS.chatRoom" />',
    '<FloatOverlayView v-else-if="isFloatOverlayLabel(windowLabel)" />',
  ].join('\n')
  const labels = ["export const WINDOW_LABELS = {", "  hub: 'hub',", "  chatRoom: 'chat-room',", "  floatOverlay: 'float-overlay',", '} as const'].join('\n')
  assert.deepEqual(
    parseWindowViewMap(app, labels),
    new Map([
      ['hub', 'src/views/HubView.vue'],
      ['chat-room', 'src/views/ChatView.vue'],
      ['float-overlay', 'src/views/FloatOverlayView.vue'],
    ]),
    '窗口→视图解析：loadView 目标与模板 label 两个事实都要对上（含动态池判定函数）'
  )
  assert.throws(
    () => parseWindowViewMap('<NewView v-if="windowLabel === WINDOW_LABELS.newRoom" />', labels),
    /WINDOW_LABELS\.newRoom/,
    '模板引用了未登记的 label key 时必须响，不许静默跳过该窗口'
  )
  assert.throws(
    () => parseWindowViewMap('<GhostView v-if="windowLabel === WINDOW_LABELS.hub" />', labels),
    /GhostView/,
    '模板组件没有对应 loadView 时必须响，不许静默跳过该窗口'
  )

  // ⑥c 采集器：算不算窗口命令由**接收者**决定。假正例是本仓真有的两行（agentState/evo 的 teardown），
  // 以及非窗口对象上的同名方法；真正该抓的是句柄形态：直接 getCurrentWindow()、赋值来的变量、可选链。
  const winSrc = [
    'const win = getCurrentWindow()',
    'void win.minimize()',
    'await win.hide().catch(() => {})',
    'appWindow.startDragging();',
    'getCurrentWindow().setPosition(new PhysicalPosition(1, 2))',
    "const pet = new WebviewWindow('deskpet', {})",
    'await pet?.setShadow(false)',
    'agentState.destroy()',
    'evo.destroy()',
    'model.toggleMaximize()',
  ].join('\n')
  assert.deepEqual(
    [...parseWindowCommandCalls(winSrc)].sort(),
    [
      'core:window:allow-hide', 'core:window:allow-minimize', 'core:window:allow-set-position',
      'core:window:allow-set-shadow', 'core:window:allow-start-dragging',
    ].sort(),
    '⑥c 采集：窗口句柄上的调用都要抓到（含 ?. 与直接 getCurrentWindow()），非窗口接收者的同名方法不许进面'
  )
  assert.deepEqual(
    parseWindowControlsMounts([
      '<WindowControls close-action="hide" />',
      '<WindowControls maximizable close-action="hide" />',
      '<WindowControls maximizable close-action="close" />',
      '<WindowControls />',
      '<WindowControls :maximizable="isWide" close-action="destroy" />',
    ].join('\n')),
    [
      { maximizable: false, closeAction: 'hide' },
      { maximizable: true, closeAction: 'hide' },
      { maximizable: true, closeAction: 'close' },
      { maximizable: false, closeAction: 'close' },
      { maximizable: true, closeAction: 'destroy' },
    ],
    '⑥c 挂载解析：maximizable（含 : 绑定）与 close-action 都按字面 props 认，缺省 = close'
  )
  // 只该要求 mutating 命令：getter 由 core:window:default 自带，重复要求 = 逼人过度授权
  const dupDefault = Object.values(WINDOW_CMD_PERMS).filter((p) => WINDOW_DEFAULT_SET_MEMBERS.has(p.replace('core:window:', '')))
  assert.deepEqual(dupDefault, [], `权限表里的 ${dupDefault.join(' ')} 已在 core:window:default 里 ⇒ 本规则会 demanded 出不需要放行的权限`)

  assert.equal(kebab('a2a_get_config'), 'a2a-get-config')
  assert.equal(kebab('rpc_handler'), 'rpc-handler')
}
test('fixtures：解析器不依赖本仓也能给出正确结果', fixtures)

// ────────────────────────── 真实仓库 ──────────────────────────

const rustSrc = [...walk(join(ST, 'src')), ...walk(join(ST, 'crates'))]
  .filter((f) => f.endsWith('.rs'))
  .map((f) => ({ f, src: readFileSync(f, 'utf8') }))
const defined = parseDefinedCommands(rustSrc.map((x) => x.src).join('\n'))
const handlers = parseGeneratedHandlers(readFileSync(join(ST, 'src', 'lib.rs'), 'utf8'))
const manifest = parseManifestCommands(readFileSync(join(ST, 'build.rs'), 'utf8'))
const capFiles = walk(join(ST, 'capabilities')).filter((f) => f.endsWith('.json'))
const capOf = new Map() // permission -> Set(capability file)
const capWindows = new Map() // window label -> Set(capability file)
const namespacedPerms = new Set()
for (const f of capFiles) {
  const j = JSON.parse(readFileSync(f, 'utf8'))
  const { plain, namespaced } = parseCapabilityPerms(j)
  for (const p of namespaced) namespacedPerms.add(p)
  for (const p of plain) {
    if (!capOf.has(p)) capOf.set(p, new Set())
    capOf.get(p).add(f.slice(ROOTP.length + 1))
  }
  for (const w of j.windows ?? []) {
    if (!capWindows.has(w)) capWindows.set(w, new Set())
    capWindows.get(w).add(f.slice(ROOTP.length + 1))
  }
}
const feSrc = walk(join(ROOTP, 'src')).filter((f) => /\.(ts|vue|js|mjs)$/.test(f))
const invoked = parseInvokes(feSrc.map((f) => readFileSync(f, 'utf8')).join('\n'))

// ⑥ 的按窗口视图：capability 的 windows 是唯一的窗口归属事实（同一窗口可被多份 capability 覆盖 ⇒ 取并集）
const viewByWindow = parseWindowViewMap(
  readFileSync(join(ROOTP, 'src', 'App.vue'), 'utf8'),
  readFileSync(join(ROOTP, 'src', 'core', 'windowLabels.ts'), 'utf8')
)
const permsByWindow = new Map()
for (const f of capFiles) {
  const j = JSON.parse(readFileSync(f, 'utf8'))
  const { plain, namespaced } = parseCapabilityPerms(j)
  for (const w of j.windows ?? []) {
    if (!permsByWindow.has(w)) permsByWindow.set(w, new Set())
    const set = permsByWindow.get(w)
    for (const p of plain) set.add(p)
    for (const p of namespaced) set.add(p)
  }
}

const uniq = (a) => [...new Set(a)]
const dupes = (a) => a.filter((v, i) => a.indexOf(v) !== i)

test('采集器是活的：每张表都读到东西，且形状符合实测基线', () => {
  // 下限 70/60 → 70/50（2026-12-04：阶段二摘除 persona/rhythm/relation/dream 共 11 条命令后 handlers=59；这只是"采集器没坏"的存活门槛）
  // 下限 70 → 65（2026-12-08：删掉零调用方的 get_builtin_model_path 后 defined=69；仍只是存活门槛，留 4 条余量）
  assert.ok(defined.length >= 65, `只读到 ${defined.length} 个命令定义 —— 解析器或目录遍历坏了`)
  assert.ok(handlers.length >= 50, `只读到 ${handlers.length} 项注册`)
  assert.ok(manifest.length >= 50, `只读到 ${manifest.length} 项 manifest 声明`)
  assert.ok(capOf.size >= 50, `只读到 ${capOf.size} 个裸 allow-* 权限`)
  // 下限 60 → 50（2026-12-04：性格/作息/关系三张设置卡下线后实测 58；这只是"采集器没坏"的存活门槛，不是业务基线）
  assert.ok(invoked.length >= 50, `只读到 ${invoked.length} 个前端 invoke 字面量`)
  assert.ok(capFiles.length >= 8, `只读到 ${capFiles.length} 份 capability`)
})

test('② ⊆ ①：generate_handler 里每一项都得是真实的 #[tauri::command]', () => {
  const set = new Set(defined)
  assert.deepEqual(dupes(handlers), [], '同一命令注册两次')
  assert.deepEqual(handlers.filter((n) => !set.has(n)).sort(), [], '注册了不存在的命令')
})

test('③ = ②：AppManifest 白名单与注册表一一对应（build.rs 注释承诺的契约）', () => {
  assert.deepEqual(dupes(manifest), [], 'manifest 里有重复命令')
  const miss = handlers.filter((n) => !manifest.includes(n)).sort()
  assert.deepEqual(
    miss,
    [],
    `这些命令注册了却没进 AppManifest：${miss.join(' ')} ⇒ 拿不到 allow-* 权限，` +
      '在所有窗口**静默失效**（build.rs:11 的契约）'
  )
  const extra = manifest.filter((n) => !handlers.includes(n)).sort()
  assert.deepEqual(extra, [], `manifest 声明了未注册的命令：${extra.join(' ')} ⇒ 生成的权限对应不上任何实现`)
})

test('④ ⊆ ③：capability 里的裸 allow-* 必须是 manifest 声明过的命令', () => {
  const kebabSet = new Set(manifest.map(kebab))
  const orphan = [...capOf.keys()].filter((k) => !kebabSet.has(k)).sort()
  assert.deepEqual(orphan, [], `capability 放行了不存在的权限：${orphan.join(' ')}`)
})

test('④ 覆盖 ③：每个注册命令至少被一个窗口放行，否则等于没注册', () => {
  const dead = manifest.filter((n) => !capOf.has(kebab(n))).sort()
  assert.deepEqual(dead, [], `这些命令在所有 capability 里都没放行：${dead.join(' ')} ⇒ 任何窗口都调不到`)
})

test('⑤ ⊆ ④：前端 invoke 的字面量必须真的被放行（否则运行时必然 reject）', () => {
  const bad = uniq(invoked).filter((n) => !capOf.has(kebab(n))).sort()
  assert.deepEqual(bad, [], `前端直接 invoke 了没有 capability 放行的命令：${bad.join(' ')} ⇒ 调用必然失败`)
})

/**
 * ⑥ 按窗口核对「谁在调用」。⑤ 只证明**有某个窗口**放行了命令；Tauri 的 capability 是
 * 按窗口生效的，并集漂亮不代表调用方那一侧放行。2026-10-22 的日志给出三处反例：
 *   deskpet  → turn_poll / (claim_turn)   not allowed on window "deskpet"
 *   chat-room → anima_recall             not allowed on window "chat-room"
 *   hub      → window.set_position       not allowed (useDeskPet 从 hub 摆桌宠)
 * 这里只钉**挂了某个 composable 就必然发生**的原生命令（无条件调用），不做全图可达性 ——
 * 那会把 settings 共用的 anima 面板误算成每个窗口都要开全部记忆权限（过度授权）。
 */
const CHAT_WINDOW_NATIVE_PERMS = [
  ['claim_turn', 'claim-turn'],
  ['turn_poll', 'turn-poll'],
  // ★ 2026-12-01：`anima_recall` 已从此表移除——它的唯一无条件调用点是 `character/drift.ts`
// 的漂移周期（每次周期都调 animaRecall 拼假“内心独白”种子），该文件已删除
// （2026-12-01 角色伪造心理活动系统清理）。全仓复查 `animaRecall`：不再被
// useChat/useCharacter 调用链中的任何一条调用，唯二调用方是 `useAnima.ts`
// 与 `SettingsView.vue`（记忆搜索框）。按本测试自己的设计标准（只钉
// “挂了某 composable 就必然发生的原生命令”），这条要求已过期：hub/chat-room
// 的 capability 里的 `allow-anima-recall` 现在转为未被使用的过权，是另一个
// 可以单独收权的收窄机会（本批次未动，留给后续）。
]
const chatViewRe = /from\s+['"]@\/composables\/useChat['"]/
const deskpetViewRe = /from\s+['"]@\/composables\/useDeskPet['"]/

test('⑥ 按窗口：挂了 useChat 的窗口必须放行 claim_turn / turn_poll', () => {
  const useChat = readFileSync(join(ROOTP, 'src', 'composables', 'useChat.ts'), 'utf8')
  assert.match(useChat, /from\s+['"]@\/composables\/useClaimedTurn['"]/, 'useChat 不再挂 useClaimedTurn ⇒ 先改本规则再删要求')
  assert.match(useChat, /from\s+['"]@\/composables\/useCharacter['"]/, 'useChat 不再挂 useCharacter ⇒ 先改本规则再删要求')
  const claimed = readFileSync(join(ROOTP, 'src', 'composables', 'useClaimedTurn.ts'), 'utf8')
  assert.ok(
    claimed.includes('claimTurn(') && claimed.includes('turnPoll(') && /from\s+['"]@\/api\/chat['"]/.test(claimed),
    'claim_turn/turn_poll 已不在 useClaimedTurn ⇒ 该条要求过期'
  )

  const chatWindows = [...viewByWindow].filter(([, view]) =>
    chatViewRe.test(readFileSync(join(ROOTP, view), 'utf8'))
  )
  assert.ok(chatWindows.length >= 3, `只找到 ${chatWindows.length} 个挂 useChat 的窗口 ⇒ 解析器或视图映射坏了`)
  for (const [label, view] of chatWindows) {
    const allowed = permsByWindow.get(label) ?? new Set()
    for (const [cmd, perm] of CHAT_WINDOW_NATIVE_PERMS) {
      assert.ok(
        allowed.has(perm),
        `${label}（${view}）挂了 useChat ⇒ 启动/回复时必然调用 ${cmd}，但没有任何覆盖 ${label} 的 capability 放行 ${perm}` +
          ' ⇒ 运行时 not allowed，功能静默残缺'
      )
    }
  }
})

test('⑥ 按窗口：挂了 useDeskPet 的窗口必须放行 core:window:allow-set-position', () => {
  const src = readFileSync(join(ROOTP, 'src', 'composables', 'useDeskPet.ts'), 'utf8')
  assert.ok(src.includes('.setPosition('), 'useDeskPet 不再 setPosition ⇒ 该条要求过期（先改规则，再收权限）')
  const hosts = [...viewByWindow].filter(([, view]) =>
    deskpetViewRe.test(readFileSync(join(ROOTP, view), 'utf8'))
  )
  assert.ok(hosts.length >= 1, '找不到挂 useDeskPet 的窗口 ⇒ 解析器或视图映射坏了')
  for (const [label, view] of hosts) {
    const allowed = permsByWindow.get(label) ?? new Set()
    assert.ok(
      allowed.has('core:window:allow-set-position'),
      `${label}（${view}）挂了 useDeskPet ⇒ 建桌宠窗时必然 setPosition，但 ${label} 的 capability 没放行 ` +
        'core:window:allow-set-position ⇒ 桌宠只会落在默认位置'
    )
  }
})

/**
 * ⑥c 按发起窗核对**窗口命令**（`core:window:*`）的放行。判据同 ⑥（tauri 2.10.3：capability 的 `windows`
 * 匹配发起 invoke 的那扇窗，被操作的目标 label 只是 `manager().get_window()` 查表、不参与鉴权），
 * 差别是把要求从两条手写规则扩成从视图与挂载点静态推导。三条来源，各自都要「挂了就必然发生」才进面：
 *   A 视图文件自己在窗口句柄上发的命令；
 *   B `<WindowControls>` 挂载点的 props（组件内部用 `getCurrentWindow()` ⇒ 发起窗就是挂它的那扇窗）；
 *   C 显式白名单：视图 import 了「内部对当前窗发命令」的 composable —— 本仓只有 `useDrag`，
 *     它 `getCurrentWindow().startDragging()`，返回值绑在视图模板的 mousedown 上。
 * ⚠️ 不做整图可达性：那会把从未执行的路径也算成要求（§7.280 实测：按方法名扫会 demanded `allow-destroy`，
 * 因为视图里有 `agentState.destroy()`；按两跳扫会 demanded `allow-toggle-maximize`，因为 settings 的
 * WindowControls 没开 maximizable）。⇒ 新增来源必须同时新增"为什么必然发生"的理由。
 */
const VIEW_BOUND_WINDOW_CMD_COMPOSABLES = [
  ['useDrag', 'getCurrentWindow().startDragging()', 'core:window:allow-start-dragging'],
]

test('⑥c 按发起窗：视图与挂载点必然发起的窗口命令，必须在该窗的 capability 里', () => {
  assert.ok(viewByWindow.size >= 8, `只解析到 ${viewByWindow.size} 个窗口 ⇒ 视图映射坏了，本条会在空面上恒真`)
  for (const [hook, needle, perm] of VIEW_BOUND_WINDOW_CMD_COMPOSABLES) {
    const src = readFileSync(join(ROOTP, 'src', 'composables', `${hook}.ts`), 'utf8')
    assert.ok(src.includes(needle), `${hook} 里已没有 ${needle} ⇒ ${perm} 这条要求过期（先改规则，再收权限）`)
  }
  const bad = []
  for (const [label, view] of viewByWindow) {
    const src = readFileSync(join(ROOTP, view), 'utf8')
    const allowed = permsByWindow.get(label) ?? new Set()
    const need = new Map()
    for (const p of parseWindowCommandCalls(src)) need.set(p, '视图文件自己在窗口句柄上调')
    for (const m of parseWindowControlsMounts(src)) {
      need.set('core:window:allow-minimize', '<WindowControls> 的最小化按钮恒渲染')
      if (m.maximizable) need.set('core:window:allow-toggle-maximize', '<WindowControls maximizable>')
      const byAction = {
        close: 'core:window:allow-close',
        hide: 'core:window:allow-hide',
        destroy: 'core:window:allow-destroy',
      }
      const p = byAction[m.closeAction]
      assert.ok(p, `${view} 给 <WindowControls> 传了 close-action="${m.closeAction}"，组件不认识这个取值 ⇒ 先改组件再改规则`)
      need.set(p, `<WindowControls close-action="${m.closeAction}">`)
    }
    for (const [hook, , perm] of VIEW_BOUND_WINDOW_CMD_COMPOSABLES) {
      if (new RegExp(`from\\s+['"]@/composables/${hook}['"]`).test(src)) need.set(perm, `import ${hook} 并绑到本窗交互`)
    }
    for (const [perm, why] of need) {
      if (!allowed.has(perm)) {
        bad.push(`${label}（${view}）缺 ${perm} ← ${why} ⇒ 运行时 not allowed，功能静默残缺（发起窗 = ${label}，别的窗口放行也没用）`)
      }
    }
  }
  assert.deepEqual(bad, [], `按发起窗核对窗口命令放行，缺 ${bad.length} 条：\n${bad.join('\n')}`)
})

test('⑤ 之外的放行必须说明理由：注册+放行但前端**从未按名字提到**的命令清单是显式的', () => {
  // 判定偏松是有意的：名字以任何字面量形态出现就算"有人知道它"（见 parseQuotedNames 注释）。
  // 剩下的就是"给了权限却没人知道"的命令 —— 它们只增大攻击面，不带来任何功能。
  const quoted = parseQuotedNames(feSrc.map((f) => readFileSync(f, 'utf8')).join('\n'))
  assert.ok(quoted.size >= 100, `只收集到 ${quoted.size} 个 snake_case 字面量 —— 采集器坏了`)
  for (const n of manifest) {
    assert.ok(n.includes('_'), `${n} 没有下划线，parseQuotedNames 认不出它，本测试会漏判`)
  }
  const unknown = manifest.filter((n) => !quoted.has(n)).sort()
  /**
   * 已登记：capability 里放行、但前端一次都没按名字用过的命令。
   * 每条都必须写清"为什么留着"，且下面反向断言保证登记项不会烂成空壳。
   */
  const REGISTERED = []
  const reg = REGISTERED.map((r) => r.cmd).sort()
  assert.deepEqual(
    unknown.filter((c) => !reg.includes(c)),
    [],
    `这些命令已注册+放行但前端没有任何按名字的引用：${unknown.filter((c) => !reg.includes(c)).join(' ')}；` +
      '要么补调用点/收权限，要么进 REGISTERED 写清理由'
  )
  assert.deepEqual(
    reg.filter((c) => !unknown.includes(c)),
    [],
    `REGISTERED 里的 ${reg.filter((c) => !unknown.includes(c)).join(' ')} 现在已被前端引用，登记表该删了`
  )
})

test('带 #[tauri::command] 却没注册的函数，必须有 rpc_handler 那条路（否则是死属性）', () => {
  const h = new Set(handlers)
  const orphans = defined.filter((n) => !h.has(n))
  const rpc = readFileSync(join(ST, 'src', 'rpc', 'mod.rs'), 'utf8')
  const body = frontendCmdEnumBody(rpc)
  const pascal = (n) => n.split('_').map((s) => s[0].toUpperCase() + s.slice(1)).join('')
  for (const name of orphans) {
    assert.ok(
      new RegExp(`\\b${pascal(name)}\\b`).test(body),
      `${name} 带命令属性但不在 generate_handler，且 ${pascal(name)} 不是 FrontendCmd 变体 ⇒ 两条 IPC 路径都不通`
    )
  }
  assert.ok(orphans.length >= 10, `只找到 ${orphans.length} 个"rpc-only"命令 —— 采集器可能坏了`)
  const acl = readFileSync(join(ST, 'src', 'acl.rs'), 'utf8')
  for (const name of orphans) {
    assert.ok(acl.includes(`FrontendCmd::${pascal(name)}`), `${pascal(name)} 在 rpc/mod.rs 有变体却没进 acl.rs 矩阵`)
  }
})

// 第二百零九批实测：把 rpc.rs 换成 CRLF 之后，上面那条"死属性"判据**静默全绿**（切片终止符失配 ⇒ enum 体
// 扩到文件末尾 ⇒ 任何名字都"在体里"）。所以这一格钉的不是"读数对不对"，而是"读数与检出行尾无关"。
test('enum 体切片对行尾不敏感：LF / CRLF 两侧必须同形（钉的是静默假绿那一类）', () => {
  const raw = readFileSync(join(ST, 'src', 'rpc', 'mod.rs'), 'utf8').replace(/\r\n/g, '\n')
  const lf = frontendCmdEnumBody(raw)
  const crlf = frontendCmdEnumBody(raw.replace(/\n/g, '\r\n'))
  // 2026-12-05 `rpc.rs` 拆成 `rpc/` 后，`mod.rs` 只剩 enum + 路由，枚举体占文件约一半（拆分前约 5%）。
  // 原上限 `/ 3` 会把正常情况判红；真正要抓的是「终止符失配 ⇒ 切片扩到文件末尾」，那种情形下
  // 体长≈整个文件减去 enum 之前的头部（≥ 90%）。上限改 70%，仍能清楚分开两者。
  assert.ok(lf.length > 500 && lf.length < raw.length * 0.7, `LF 侧 enum 体长 ${lf.length} / 文件 ${raw.length} ⇒ 采集面不像样，先修尺子再谈不变性`)
  assert.equal(crlf, lf, 'CRLF 侧与 LF 侧不同形 ⇒ 终止符吃行尾（归一之前这一格是全绿的，那才是事故）')
})

test('capability 的 windows 标签拼写受控：每份 capability 至少覆盖一个已知窗口', () => {
  // 已知窗口集 = capability 里出现过的 label ∪ tauri.conf.json；这里查的是"空 windows"这种
  // 会让 capability 永不生效的配置错误（deny-by-default 下没人会注意到）
  for (const f of capFiles) {
    const j = JSON.parse(readFileSync(f, 'utf8'))
    const label = norm(f).split('/').pop()
    if (!Array.isArray(j.windows) || j.windows.length === 0) {
      assert.ok(j.windows === undefined, `${label} 的 windows 是空数组 ⇒ 该 capability 永不匹配任何窗口`)
    }
    for (const w of j.windows ?? []) {
      if (typeof w === 'string' && w.endsWith('-*')) {
        assert.match(w.slice(0, -2), /^[\w-]+$/, `${label} 里的动态窗口池通配 ${JSON.stringify(w)} 含可疑字符`)
      } else {
        assert.match(w, /^[\w-]+$/, `${label} 里的窗口标签 ${JSON.stringify(w)} 含可疑字符`)
      }
    }
  }
  assert.ok(capWindows.size >= 7, `只收集到 ${capWindows.size} 个窗口标签`)
})
