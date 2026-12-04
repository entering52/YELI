import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'

// ── 模块 mock：聚焦 L2 goal 确认路径，隔离 IPC（goal_confirm_steps 等）──
const { goalConfirmStepsMock } = vi.hoisted(() => ({
  goalConfirmStepsMock: vi.fn(),
}))
vi.mock('@/api/goal', () => ({
  goalConfirmSteps: goalConfirmStepsMock,
  goalPause: vi.fn(),
  goalResume: vi.fn(),
  goalCancel: vi.fn(),
}))

import { useAgentSpace } from '../useAgentSpace'

describe('useAgentSpace — L2 目标确认（M-3 最终评审必修）', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    goalConfirmStepsMock.mockReset()
  })

  it('编辑标题/删除步骤后确认执行 → goal_confirm_steps 收到编辑数组（非原始拆解）', async () => {
    const { goalPending, editStepTitle, removeStep, toTodoItems, confirmGoalSteps } = useAgentSpace()

    // 拆解待确认清单（goal://decomposition 注入后）
    goalPending.value = {
      goalId: 'g1',
      goal: '写 README',
      steps: [
        { id: 's1', title: '旧标题' },
        { id: 's2', title: '保留步骤' },
        { id: 's3', title: '待删除' },
      ],
    }

    // 用户显式编辑：改标题 + 删步骤
    editStepTitle(goalPending.value.steps[0], '新标题')
    removeStep('s3')

    // 「确认执行」按钮的调用路径（与 AgentSpaceView 模板对称：传 toTodoItems(编辑后数组)，不传 null）
    await confirmGoalSteps(goalPending.value.goalId, toTodoItems(goalPending.value.steps), false)

    expect(goalConfirmStepsMock).toHaveBeenCalledWith(
      'g1',
      [
        { id: 's1', title: '新标题', status: 'pending', order: 0, exec_task_id: null, output: null, remind_at: null, reminded_at: null },
        { id: 's2', title: '保留步骤', status: 'pending', order: 1, exec_task_id: null, output: null, remind_at: null, reminded_at: null },
      ],
      false,
    )
  })

  it('toTodoItems 将 wire 步骤映射为 TodoItem（snake_case + pending + 保序）', () => {
    const { toTodoItems } = useAgentSpace()
    const items = toTodoItems([
      { id: 'a', title: '步骤A' },
      { id: 'b', title: '步骤B' },
    ])
    expect(items).toEqual([
      { id: 'a', title: '步骤A', status: 'pending', order: 0, exec_task_id: null, output: null, remind_at: null, reminded_at: null },
      { id: 'b', title: '步骤B', status: 'pending', order: 1, exec_task_id: null, output: null, remind_at: null, reminded_at: null },
    ])
  })
})
