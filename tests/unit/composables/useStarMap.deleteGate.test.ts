// 批 262 · 刀四：星图「删除选中记忆」必须过确认门（D 域 P0）
//
// 缺陷（D 域报、reviewer 判 P0 成立按 E1 在册）：`src/composables/useStarMap.ts` 的
// `deleteSelected()` 直接 `for (const id of ids) await animaDeleteMemory(id)` —— **零确认**。
// 两条入口都通到它：① 星图「删除选中」按钮（`AnimaStarMapView.vue` `sm.deleteSelected()`）；
// ② 键盘 Delete（composable 内部直接 `void deleteSelected()`）⇒ **按一下键就永久删掉记忆**，
// 而同一应用里「清除全部记忆」（`clearAllActions.ts`）走的是 `confirm({ danger: true })` ——
// **同类动作两套安全等级**。
//
// 判据为什么是「结构 + 顺序」而不是纯行为：`useStarMap` 依赖 canvas 2d 上下文与
// `?worker` 布局线程，jsdom 里没有真实画布，把整条渲染环拉起来只会测到替身。
// 因此本文件钉的是**可核验的契约**（确认在前、取消即返回、错误要说人话），
// 行为面留给真机（E3 缺口在册）。
import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '../../../src')
const FILE = readFileSync(resolve(SRC, 'composables/useStarMap.ts'), 'utf8')

/** 取 `async function deleteSelected() { … }` 的函数体（到下一个同缩进 `}` 为止） */
function deleteSelectedBody(): string {
  const start = FILE.indexOf('async function deleteSelected()')
  expect(start, 'useStarMap 里找不到 deleteSelected()').toBeGreaterThan(-1)
  const end = FILE.indexOf('\n  }', start)
  expect(end, 'deleteSelected 函数体边界没找到').toBeGreaterThan(start)
  // 断言只判**代码**：函数体里留着"为什么必须确认"的注释，注释里会引用被禁止的写法
  // （比如解释「不许 String(e)」），否则"解释为什么"反而把门禁弄红。
  return FILE.slice(start, end)
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/^\s*\/\/.*$/gm, '')
}

describe('批 262 刀四 · 星图删除记忆必须确认', () => {
  it('删除前必须弹确认，且是危险确认（danger: true）', () => {
    const body = deleteSelectedBody()
    expect(body).toMatch(/await confirm\(\{/)
    expect(body).toMatch(/danger:\s*true/)
  })

  it('确认必须早于任何删除调用，且用户取消时必须直接返回（不许删完再问）', () => {
    const body = deleteSelectedBody()
    const atConfirm = body.indexOf('await confirm(')
    const atDelete = body.indexOf('animaDeleteMemory')
    expect(atConfirm).toBeGreaterThan(-1)
    expect(atDelete).toBeGreaterThan(-1)
    expect(atConfirm, '删除调用出现在确认之前 ⇒ 用户点「取消」也已经删了').toBeLessThan(atDelete)
    expect(body, '取消分支没有 return ⇒ 会继续往下删').toMatch(/if \(!ok\) return/)
  })

  it('文案要说清「几条」与「不可撤销」（用户得知道自己在决定什么）', () => {
    const body = deleteSelectedBody()
    expect(body).toMatch(/ids\.length/)
    expect(body).toMatch(/不可撤销/)
  })

  it('错误必须是人话：用 getErrorMessage(e)，不许 String(e) 把 ErrorPayload 露成 [object Object]', () => {
    const body = deleteSelectedBody()
    expect(body).not.toMatch(/String\(e\)/)
    expect(body).toMatch(/getErrorMessage\(e\)/)
  })
})
