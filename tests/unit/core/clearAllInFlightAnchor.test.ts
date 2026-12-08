// 批次 252：`src/main.ts` 里那处「`config://changed {key:"*"}` ⇒ 刷新整窗」的站点，必须走
// `core/clearAllInFlight.reloadOrDefer()` 而不是裸 `window.location.reload()` —— 那次广播是
// Rust `ConfigManager::clear_all()`（`commit("*")`）在**返回响应之前**发的，设置窗若立刻刷新，
// `clearAllDataAndReload()` 的后半段（清 5 张前端表 + 半清通知）就连同文档一起没了。
//
// 为什么这条只能做成源码锚：`main.ts` 的 `bootstrap()` 会建 Vue 应用、按窗口 label 去拉
// Live2D SDK 与 IM 生命周期，jsdom 里跑它等于把整个启动流程重演一遍。流程侧的四条真机形状
// （广播抢在响应之前 / 半清通知不被抢掉 / 压掉的广播要补 / 守卫不许把窗口打聋）由
// `tests/unit/views/MemorySettings.clearAll.test.ts` 的 ⑩–⑬ 驱动**生产的那个 `reloadOrDefer`**
// 跑出来；本锚只补 main.ts 这一处调用点。
//
// 判据带正反夹具（裸 `window.location.reload()` 那一形必须被认出来），否则它是一条恒真的字符串检查。
import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

/** `key === '*'` 那枚 if 的身体（到本块收尾的 `}` 为止） */
const STAR_BRANCH = /key === '\*'\s*\)\s*\{([\s\S]*?)\n\s*\}/g

function starBranches(source: string): string[] {
  return [...source.matchAll(STAR_BRANCH)].map((m) => m[1])
}

/** 一个合规站点：延后判断在生产函数里，站点只负责调它 */
const isGuarded = (branch: string) =>
  branch.includes('reloadOrDefer()') && !branch.includes('window.location.reload()')

describe('config://changed {key:"*"} 的整窗刷新必须走带守卫的那一个出口', () => {
  it('夹具自检：走 reloadOrDefer 的算合规，裸刷新的必须被抓出来', () => {
    const guarded = `if (event.payload.key === '*') {\r\n      reloadOrDefer() // 见 core/clearAllInFlight\r\n      return\r\n    }`
    const naked = `if (event.payload.key === '*') {\r\n      window.location.reload()\r\n      return\r\n    }`
    expect(starBranches(guarded)).toHaveLength(1)
    expect(isGuarded(starBranches(guarded)[0])).toBe(true)
    expect(starBranches(naked)).toHaveLength(1)
    expect(isGuarded(starBranches(naked)[0])).toBe(false)
  })

  it('src/main.ts 的 * 站点走 reloadOrDefer（否则它会自己拆掉清除流程的后半段）', () => {
    const source = readFileSync(resolve(process.cwd(), 'src/main.ts'), 'utf8')
    const branches = starBranches(source)
    // 采到 0 处同样是问题：形状变了（比如换成 switch）这条锚就静默失效了
    expect(branches, 'main.ts 里应当存在 key === "*" → 刷新整窗的站点').toHaveLength(1)
    expect(isGuarded(branches[0]), `站点身体是：${branches[0].trim()}`).toBe(true)
  })

  it('设置视图（外壳 + 抽出的常规 / 记忆页）不再重复挂一枚 * 刷新（同一扇窗两个触发点，延后逻辑就会漏一半）', () => {
    for (const f of ['src/views/SettingsView.vue', 'src/views/settings/GeneralSettings.vue', 'src/views/settings/MemorySettings.vue']) {
      const source = readFileSync(resolve(process.cwd(), f), 'utf8')
      expect(starBranches(source), `${f}：刷新只由入口那处负责`).toHaveLength(0)
    }
  })
})
