// tests/unit/components/TaskTreeNode.deleteFailure.test.ts
// 批次 254：任务树节点删除失败必须上屏。旧实现 catch 里只有 console.error ⇒
// 确认弹窗关了、节点仍在原地、屏幕上一句道歉都没有，用户只会再点一次删除。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import TaskTreeNode from '@/components/TaskTreeNode.vue'
import { useConfirm } from '@/composables/useConfirm'
import type { TaskRow } from '@/core/task/types'

const mocks = vi.hoisted(() => ({ deleteTask: vi.fn() }))
vi.mock('@/core/task/tree', () => ({ deleteTask: mocks.deleteTask }))

const dlg = useConfirm()
const task: TaskRow = {
  id: 'T1', sessionId: 's1', parentTaskId: null, status: 'in_progress',
  summary: '红测任务', owner: 'orchestrator', createdAt: 0, lastEventAt: 0, endedAt: null,
}

let wrapper: VueWrapper | null = null

function mountNode() {
  wrapper = mount(TaskTreeNode, { props: { task, allTasks: [task], depth: 0 } })
  return wrapper
}

function clearDialog() {
  if (dlg.active.value) dlg.settle(true)
}

describe('TaskTreeNode 删除失败上屏（批次 254）', () => {
  // 批 262 刀二：`useConfirm` 现在要求「本窗口有渲染端」才接受请求（无渲染端 ⇒ 立刻按未获授权结算并留痕）。
  // 这些用例断言的是「用户真的看得到这句」，所以必须先模拟一个渲染端在场。
  let unregisterRenderer: (() => void) | null = null

  beforeEach(() => {
    unregisterRenderer = dlg.registerRenderer()
    vi.clearAllMocks()
    clearDialog()
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    clearDialog()
    unregisterRenderer?.()
    unregisterRenderer = null
  })

  it('deleteTask 失败：确认之后弹出「删除任务失败」并带上后端原因', async () => {
    const w = mountNode()
    mocks.deleteTask.mockRejectedValue({ code: 'DB', message: '任务表写入失败', retryable: true })

    await w.find('.tree-del-btn').trigger('click')
    await flushPromises()
    // 第一只弹窗：删除确认
    expect(dlg.active.value?.kind).toBe('confirm')
    dlg.settle(true)
    await flushPromises()

    const req = dlg.active.value
    expect(req, '删除失败必须让用户看见').not.toBeNull()
    expect(req!.kind).toBe('alert')
    expect(req!.options.title).toBe('删除任务失败')
    expect(req!.options.message).toContain('任务表写入失败（可重试）')
    expect(req!.options.message).not.toContain('[object Object]')
    // 没删成却发 deleted ⇒ 父级会重载并让人以为删掉了
    expect(w.emitted('deleted')).toBeUndefined()
  })

  it('用户按「取消」：不删、也不报错', async () => {
    const w = mountNode()
    await w.find('.tree-del-btn').trigger('click')
    await flushPromises()
    dlg.settle(false)
    await flushPromises()

    expect(mocks.deleteTask).not.toHaveBeenCalled()
    expect(dlg.active.value).toBeNull()
    expect(w.emitted('deleted')).toBeUndefined()
  })

  it('删除成功：发 deleted 冒泡刷新，且不弹任何东西', async () => {
    const w = mountNode()
    mocks.deleteTask.mockResolvedValue(undefined)

    await w.find('.tree-del-btn').trigger('click')
    await flushPromises()
    dlg.settle(true)
    await flushPromises()

    expect(w.emitted('deleted')).toHaveLength(1)
    expect(dlg.active.value).toBeNull()
  })
})
