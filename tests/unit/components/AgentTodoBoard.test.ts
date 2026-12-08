import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import AgentTodoBoard from '@/views/agent-space/AgentTodoBoard.vue'
import type { TodoRow, TodoState, TodoStats } from '@/views/agent-space/types'

// useConfirm 是模块单例（AppConfirmDialog 渲染那份 active）：这里直接把确认结果定死
const confirmMock = vi.fn()
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => ({ confirm: confirmMock }) }))

const item = (id: string, status: string, order = 0) => ({ id, title: `条目 ${id}`, status, order, output: null, exec_task_id: null })
const board = (...items: ReturnType<typeof item>[]): TodoRow[] => items.map(i => ({ item: i as unknown as TodoRow['item'] }))
const stats = (over: Partial<TodoStats> = {}): TodoStats => ({ total: 2, done: 1, run: 0, fail: 0, rest: 1, ...over })
const todoState = { plan_title: '我的计划', plan_goal: 'G', steps: [], todos: [] } as unknown as TodoState

function mountBoard(over: Record<string, unknown> = {}) {
  const fns = {
    add: vi.fn().mockResolvedValue(true),
    remove: vi.fn().mockResolvedValue(true),
    update: vi.fn().mockResolvedValue(true),
    clearCompleted: vi.fn().mockResolvedValue(true),
    clearPlan: vi.fn().mockResolvedValue(true),
  }
  const w = mount(AgentTodoBoard, {
    props: {
      todoState, board: board(item('a', 'completed'), item('b', 'pending', 1)), stats: stats(), editing: false,
      'onUpdate:editing': (v: boolean) => { void w.setProps({ editing: v }) },
      ...fns, ...over,
    },
  })
  return { w, ...fns }
}

beforeEach(() => { confirmMock.mockReset() })

describe('AgentTodoBoard', () => {
  it('空清单且不在编辑模式 → 整块不渲染；进入编辑模式才出现（空态下也能添加首条）', async () => {
    const { w } = mountBoard({ board: [], stats: stats({ total: 0, done: 0, rest: 0 }) })
    expect(w.find('.plan-section').exists()).toBe(false)
    await w.setProps({ editing: true })
    expect(w.find('.plan-section.editing').exists()).toBe(true)
    expect(w.find('.todo-add input').exists()).toBe(true)
  })

  it('标题和计数文案：用计划标题，全部条目 done/total', () => {
    const { w } = mountBoard()
    expect(w.get('.sec-title').text()).toBe('我的计划')
    expect(w.get('.sec-count').text()).toContain('1/2 完成')
    expect(w.findAll('.tl-item').map(i => i.classes().filter(c => c !== 'tl-item')[0] ?? '')).toEqual(['done', ''])
  })

  it('「编辑」按钮通过 v-model 把状态抛给外壳（外壳的全空态按钮也靠它打开编辑）', async () => {
    const { w } = mountBoard()
    await w.findAll('.sec-head-actions .mini-btn').at(-1)!.trigger('click')
    expect(w.emitted('update:editing')).toEqual([[true]])
  })

  it('新增：后端收下才清空输入；被拒时那行字必须还在框里', async () => {
    const { w, add } = mountBoard({ editing: true })
    const input = w.get('.todo-add input')
    await input.setValue('写测试')
    add.mockResolvedValueOnce(false)
    await w.get('.tl-act.add').trigger('click')
    await flushPromises()
    expect(add).toHaveBeenCalledWith('写测试')
    expect((input.element as HTMLInputElement).value).toBe('写测试')
    await w.get('.tl-act.add').trigger('click')
    await flushPromises()
    expect((input.element as HTMLInputElement).value).toBe('')
  })

  it('状态循环 pending → in_progress → completed → pending（failed 归 pending）', async () => {
    const { w, update } = mountBoard({ editing: true, board: board(item('p', 'pending'), item('i', 'in_progress'), item('c', 'completed'), item('f', 'failed')) })
    const cycles = w.findAll('.tl-act[title="切换状态"]')
    for (const c of cycles) await c.trigger('click')
    expect(update.mock.calls).toEqual([
      ['p', { status: 'in_progress' }], ['i', { status: 'completed' }], ['c', { status: 'pending' }], ['f', { status: 'pending' }],
    ])
  })

  it('破坏性操作先走确认：取消就不执行，确认才调用写函数', async () => {
    const { w, clearCompleted, clearPlan } = mountBoard({ editing: true })
    const findBtn = (text: string) => w.findAll('.mini-btn.danger').find(b => b.text() === text)!

    confirmMock.mockResolvedValueOnce(false)
    await findBtn('清理已完结').trigger('click')
    await flushPromises()
    expect(clearCompleted).not.toHaveBeenCalled()

    confirmMock.mockResolvedValueOnce(true)
    await findBtn('清理已完结').trigger('click')
    await flushPromises()
    expect(clearCompleted).toHaveBeenCalledTimes(1)
    expect(confirmMock.mock.calls[1][0].message).toContain('将移除 1 条')

    confirmMock.mockResolvedValueOnce(true)
    await findBtn('清空计划').trigger('click')
    await flushPromises()
    expect(clearPlan).toHaveBeenCalledTimes(1)
  })

  it('退出编辑模式丢弃未提交的草稿', async () => {
    const { w } = mountBoard({ editing: true })
    await w.get('.todo-add input').setValue('半句话')
    await w.setProps({ editing: false })
    await w.setProps({ editing: true })
    expect((w.get('.todo-add input').element as HTMLInputElement).value).toBe('')
  })
})
