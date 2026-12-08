// 批次 254 源码锚：Agent 工作空间的**乐观清空**必须等写操作点头之后再做。
// `submitNewTodo()` 原先在 `await todoAdd(title)` **之前**就把输入框清空 —— 批 254 之前
// todoAdd 失败只进 console，于是用户敲完回车看到的是「文字凭空消失、列表一动不动、一句错误都没有」，
// 连"我刚才写了什么"都拿不回来。批 254 让失败上屏解决了"看不见"，这条锚守住另一半：
// **失败时不许吞掉用户已经打进去的字**。
//
// 只能做成源码锚：这两处调用点由本锚盯，「失败返回 false」的契约由 `useAgentSpace.writeFailure.test.ts` 守。
// 2026-12-08（UI 优化 Step 3）：计划与待办的编辑逻辑随卡片拆到 `views/agent-space/AgentTodoBoard.vue`，
// 写函数不再是 useAgentSpace 的 `todoAdd / todoUpdate` 直调，而是外壳传进来的 `props.add / props.update`
// （同一个函数、同一份「失败返回 false」契约），所以锚点读那个文件、守卫形状按 props.* 判。
//
// 判据带正反夹具：无条件「写完就清」与「先清后写」两形都必须被认成不合规，否则这是一条恒真的字符串检查。
import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

const BOARD = 'src/views/agent-space/AgentTodoBoard.vue'
const FN = /async function (submitNewTodo|saveEditTodo)\([\s\S]*?\n\}/g

function bodies(source: string): Map<string, string> {
  const out = new Map<string, string>()
  for (const m of source.matchAll(FN)) out.set(m[1], m[0])
  return out
}

/**
 * 清理动作是否被写操作的结果守卫。两种合规形状：
 * ① 同一行守卫：`if (await todoAdd(title)) newTodoTitle.value = ''`
 * ② 取回结果再判：`const ok = await todoAdd(title)` + `if (ok) …`
 * 不合规：先清后写、写完无条件清（失败时用户输入照样没了）。
 *
 * ⚠️ 两条口径是突变 M6/M7 当场钻出来的，别改回去：
 * - **先剥行尾注释** —— `newTodoTitle.value = '' // await todoAdd(title)` 那一形，
 *   注释里的 `await todoAdd(` 会被当成守卫（第一次判据就是这么写的，突变 0 红）。
 * - **守卫必须在赋值之前、并且已经收尾** —— `await todoAdd(title); newTodoTitle.value = ''`
 *   同一行里既有 await 又有赋值，但它没有任何 if，写了等于没守卫。
 */
function clearGuardedByWrite(body: string, assign: string, fn: string): boolean {
  const clean = body.replace(/\/\/[^\n]*/g, '')
  const iAssign = clean.indexOf(assign)
  if (iAssign < 0) return false
  const lineStart = clean.lastIndexOf('\n', iAssign) + 1
  const prefix = clean.slice(lineStart, iAssign)
  if (new RegExp(`if\\s*\\([^)]*await\\s+${fn}\\s*\\([^)]*\\)\\s*\\)\\s*$`).test(prefix)) return true
  const m = clean.match(new RegExp(`const\\s+(\\w+)\\s*=\\s*await\\s+${fn}\\s*\\(`))
  return !!m && new RegExp(`if\\s*\\(\\s*${m[1]}\\s*\\)\\s*$`).test(prefix)
}

describe('Agent 工作空间：写操作没成功就不许清用户的输入', () => {
  it('夹具自检：两种合规形状认得出，四种吞字形状抓得住', () => {
    const sameLine = `async function submitNewTodo() {\r\n  const t = 'x'\r\n  if (await todoAdd(t)) newTodoTitle.value = ''\r\n}`
    const twoStep = `async function submitNewTodo() {\r\n  const t = 'x'\r\n  const ok = await todoAdd(t)\r\n  if (ok) newTodoTitle.value = ''\r\n}`
    const clearFirst = `async function submitNewTodo() {\r\n  const t = 'x'\r\n  newTodoTitle.value = ''\r\n  await todoAdd(t)\r\n}`
    const unconditional = `async function submitNewTodo() {\r\n  const t = 'x'\r\n  await todoAdd(t)\r\n  newTodoTitle.value = ''\r\n}`
    // 突变 M6 的两条钻洞路径，各自必须单独判不合规
    const commentDecoy = `async function submitNewTodo() {\r\n  const t = 'x'\r\n  newTodoTitle.value = '' // await todoAdd(t)\r\n}`
    const sameLineNoGuard = `async function submitNewTodo() {\r\n  const t = 'x'\r\n  await todoAdd(t); newTodoTitle.value = ''\r\n}`
    expect(clearGuardedByWrite(sameLine, "newTodoTitle.value = ''", 'todoAdd')).toBe(true)
    expect(clearGuardedByWrite(twoStep, "newTodoTitle.value = ''", 'todoAdd')).toBe(true)
    expect(clearGuardedByWrite(clearFirst, "newTodoTitle.value = ''", 'todoAdd'), '先清后写').toBe(false)
    expect(clearGuardedByWrite(unconditional, "newTodoTitle.value = ''", 'todoAdd'), '写完另起一行无条件清').toBe(false)
    expect(clearGuardedByWrite(commentDecoy, "newTodoTitle.value = ''", 'todoAdd'), '注释里假装有 await').toBe(false)
    expect(clearGuardedByWrite(sameLineNoGuard, "newTodoTitle.value = ''", 'todoAdd'), '同一行但没有任何 if').toBe(false)
  })

  it('两处调用点都存在且都被写结果守卫', () => {
    const source = readFileSync(resolve(process.cwd(), BOARD), 'utf8')
    const found = bodies(source)
    // 采到 0 处同样是问题：函数改名/挪走之后这条锚会静默失效
    expect([...found.keys()].sort()).toEqual(['saveEditTodo', 'submitNewTodo'])
    expect(
      clearGuardedByWrite(found.get('submitNewTodo')!, "newTodoTitle.value = ''", 'props\\.add'),
      `submitNewTodo 在失败时会吞掉用户输入：\n${found.get('submitNewTodo')}`,
    ).toBe(true)
    expect(
      clearGuardedByWrite(found.get('saveEditTodo')!, 'editingId.value = null', 'props\\.update'),
      `saveEditTodo 在失败时会关掉编辑器：\n${found.get('saveEditTodo')}`,
    ).toBe(true)
  })

  it('视图不替 todoAdd/todoUpdate 兜错误：上屏只由 composable 的一处出口负责', () => {
    const source = readFileSync(resolve(process.cwd(), BOARD), 'utf8')
    const found = bodies(source)
    for (const body of found.values()) {
      expect(body, '视图里再弹一次错误就是两处口径，composable 的出口会被稀释').not.toMatch(/notify\(|catch\s*\(/)
    }
  })
})
