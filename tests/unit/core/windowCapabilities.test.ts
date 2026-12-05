// L1/L5 契约守卫：WindowControls 按钮调用的 Tauri window 命令必须在 capability 里授权。
// 未授权 → invoke 被 ACL 拒绝 → 组件里的 .catch(() => {}) 静默吞掉 → 用户看到「按钮点了没反应」，
// 控制台无报错。已踩两次：unminimize（hide 语义窗口关闭后重开不出来）、hide（agent-space 关闭按钮失效）。
// 视图→label 映射直接读 App.vue，避免在测试里另造一份会漂移的对照表。
import { describe, expect, it } from 'vitest'
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { WINDOW_LABELS } from '../../../src/core/windowLabels'

const ROOT = process.cwd()
const CAPABILITY_DIR = join(ROOT, 'src-tauri/capabilities')

/** 按钮能力 → 所需的 window 命令权限 */
const REQUIRED = {
  hide: ['core:window:allow-hide'],
  destroy: ['core:window:allow-destroy'],
  close: ['core:window:allow-close'],
  maximize: ['core:window:allow-toggle-maximize'],
} as const

/** 汇总所有 capability 文件，得到每个窗口 label 实际拿到的权限集合 */
function permissionsByLabel(): Map<string, Set<string>> {
  const byLabel = new Map<string, Set<string>>()
  for (const file of readdirSync(CAPABILITY_DIR).filter(name => name.endsWith('.json'))) {
    const capability = JSON.parse(readFileSync(join(CAPABILITY_DIR, file), 'utf8'))
    const granted: string[] = (capability.permissions ?? [])
      .map((entry: string | { identifier: string }) => typeof entry === 'string' ? entry : entry.identifier)
    for (const label of capability.windows ?? []) {
      const set = byLabel.get(label) ?? new Set<string>()
      granted.forEach(permission => set.add(permission))
      byLabel.set(label, set)
    }
  }
  return byLabel
}

/** App.vue 的窗口路由：窗口 label → 视图文件（多窗口 app 的唯一路由真相源） */
function viewFileByLabel(): Map<string, string> {
  const app = readFileSync(join(ROOT, 'src/App.vue'), 'utf8')
  const fileByComponent = new Map<string, string>()
  for (const [, component, viewPath] of app.matchAll(
    /const (\w+) = loadView\(\(\) => import\('(\.\/views\/[^']+)'\)\)/g,
  )) {
    fileByComponent.set(component, viewPath.replace('./', 'src/'))
  }
  const labelByComponent = new Map<string, string>()
  for (const [, component, labelKey] of app.matchAll(
    /<(\w+) v-(?:else-)?if="windowLabel === WINDOW_LABELS\.(\w+)"/g,
  )) {
    labelByComponent.set(component, (WINDOW_LABELS as Record<string, string>)[labelKey])
  }
  const fileByLabel = new Map<string, string>()
  for (const [component, label] of labelByComponent) {
    const file = fileByComponent.get(component)
    if (file) fileByLabel.set(label, file)
  }
  return fileByLabel
}

/** 视图里的标题栏按钮声明（close-action 缺省即组件默认值 'close'） */
function titleBarButtons(vueFile: string): Array<{ action: string; maximizable: boolean }> {
  const source = readFileSync(join(ROOT, vueFile), 'utf8')
  return [...source.matchAll(/<WindowControls\b([^>]*?)\/?>/g)].map(([, attrs]) => ({
    action: /close-action="(\w+)"/.exec(attrs)?.[1] ?? 'close',
    maximizable: /\bmaximizable\b/.test(attrs),
  }))
}

describe('window capability contract', () => {
  it('grants every window command the title-bar buttons invoke', () => {
    const byLabel = permissionsByLabel()
    const failures: string[] = []
    for (const [label, file] of viewFileByLabel()) {
      const granted = byLabel.get(label)
      if (!granted) {
        failures.push(`${file}: 窗口 "${label}" 没有对应的 capability 文件`)
        continue
      }
      for (const { action, maximizable } of titleBarButtons(file)) {
        const needed = [
          ...(REQUIRED[action as keyof typeof REQUIRED] ?? []),
          ...(maximizable ? REQUIRED.maximize : []),
        ]
        for (const permission of needed) {
          if (!granted.has(permission)) {
            failures.push(`${file}: close-action="${action}"${maximizable ? ' maximizable' : ''} 需要 ${permission}（窗口 "${label}"）`)
          }
        }
      }
    }
    expect(failures).toEqual([])
  })

  it('actually scans the views that render WindowControls', () => {
    // 防正则腐化：路由或组件名一变，上一个用例会静默退化成空检查。
    const scanned = [...viewFileByLabel().values()].filter(file => titleBarButtons(file).length > 0)
    expect(scanned.length).toBeGreaterThanOrEqual(5)
  })
})
