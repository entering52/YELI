import { it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import TaskTreeNode from '@/components/TaskTreeNode.vue'
import type { TaskRow } from '@/core/task/types'

const baseTask: TaskRow = {
  id: 'T1', sessionId: 's1', parentTaskId: null, status: 'in_progress',
  summary: 'Main task', owner: 'orchestrator', createdAt: 0, lastEventAt: 0, endedAt: null,
}

const childTask: TaskRow = {
  id: 'T1.1', sessionId: 's1', parentTaskId: 'T1', status: 'done',
  summary: 'Sub task', owner: null, createdAt: 0, lastEventAt: 0, endedAt: 100,
}

it('renders task summary and id', () => {
  const wrapper = mount(TaskTreeNode, { props: { task: baseTask, allTasks: [], depth: 0 } })
  expect(wrapper.text()).toContain('Main task')
  expect(wrapper.text()).toContain('T1')
})

it('shows themed status icon per status', () => {
  // 状态图标为主题化 SVG（跟随 status-* 类着色），断言行类名 + svg 渲染
  const statuses: Array<TaskRow['status']> = ['done', 'in_progress', 'blocked', 'open', 'abandoned', 'retrying']
  for (const status of statuses) {
    const task = { ...baseTask, status }
    const wrapper = mount(TaskTreeNode, { props: { task, allTasks: [], depth: 0 } })
    const row = wrapper.find('.tree-row')
    expect(row.classes()).toContain(`status-${status}`)
    expect(row.find('.tree-icon svg').exists()).toBe(true)
  }
})

it('renders children when expanded', () => {
  const allTasks = [baseTask, childTask]
  const wrapper = mount(TaskTreeNode, { props: { task: baseTask, allTasks, depth: 0 } })
  expect(wrapper.text()).toContain('Sub task')
})

it('hides children on toggle', async () => {
  const allTasks = [baseTask, childTask]
  const wrapper = mount(TaskTreeNode, { props: { task: baseTask, allTasks, depth: 0 } })
  expect(wrapper.text()).toContain('Sub task')
  await wrapper.find('.tree-row').trigger('click')
  expect(wrapper.text()).not.toContain('Sub task')
})

it('expands by default when depth < 2', () => {
  const wrapper = mount(TaskTreeNode, { props: { task: baseTask, allTasks: [childTask], depth: 1 } })
  expect(wrapper.text()).toContain('Sub task')
})

it('collapses by default when depth >= 2', () => {
  const wrapper = mount(TaskTreeNode, { props: { task: baseTask, allTasks: [childTask], depth: 2 } })
  expect(wrapper.text()).not.toContain('Sub task')
})

it('shows chevron only when has children', () => {
  const withChild = mount(TaskTreeNode, { props: { task: baseTask, allTasks: [childTask], depth: 0 } })
  expect(withChild.find('.tree-toggle').exists()).toBe(true)

  const withoutChild = mount(TaskTreeNode, { props: { task: baseTask, allTasks: [], depth: 0 } })
  expect(withoutChild.find('.tree-toggle.placeholder').exists()).toBe(true)
})

it('applies correct indent based on depth', () => {
  const wrapper = mount(TaskTreeNode, { props: { task: baseTask, allTasks: [], depth: 2 } })
  expect(wrapper.find('.tree-row').attributes('style')).toContain('padding-left: 44px')
})
