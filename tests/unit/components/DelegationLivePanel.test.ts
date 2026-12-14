// LivePanel：text 原地合并不改 length 时仍要自滚动；有界记录标注与按钮事件
import { describe, it, expect, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import DelegationLivePanel from '@/components/DelegationLivePanel.vue'
import type { DelegationSessionRecord, TaskTranscriptEvent } from '@/core/delegation/types'

function makeRecord(overrides: Partial<DelegationSessionRecord> = {}): DelegationSessionRecord {
  return {
    task_id: 't1',
    session_id: 's1',
    origin_thread_id: null,
    adapter_name: 'command_code',
    objective: '测试委托',
    workspace_root: 'D:/w',
    status: 'running',
    started_at: 1000,
    native_session_id: null,
    native_log_path: null,
    summary: null,
    transcript_path: null,
    errors: [],
    ...overrides,
  } as DelegationSessionRecord
}

function makeEvent(text: string): TaskTranscriptEvent {
  return { task_id: 't1', session_id: 's1', seq: 1, kind: 'text', text, tool_call_id: null, title: null, status: null, input: null, output: null } as TaskTranscriptEvent
}

function mountPanel(events: TaskTranscriptEvent[]) {
  return mount(DelegationLivePanel, {
    props: { records: [makeRecord()], liveTaskId: 't1', events },
  })
}

describe('DelegationLivePanel 自滚动与有界标注', () => {
  it('text 增量原地合并（events.length 不变）时仍滚到底部', async () => {
    const wrapper = mountPanel([makeEvent('a')])
    const el = wrapper.find('.live-scroll').element as HTMLElement
    Object.defineProperty(el, 'scrollHeight', { value: 480, configurable: true })
    Object.defineProperty(el, 'clientHeight', { value: 100, configurable: true })
    el.scrollTop = 0

    await wrapper.setProps({ events: [makeEvent('a'.repeat(200))] })
    await flushPromises()

    expect(el.scrollTop).toBe(480)
  })

  it('用户上翻后内容增长不强制吸底', async () => {
    const wrapper = mountPanel([makeEvent('a')])
    const el = wrapper.find('.live-scroll').element as HTMLElement
    Object.defineProperty(el, 'scrollHeight', { value: 480, configurable: true })
    Object.defineProperty(el, 'clientHeight', { value: 100, configurable: true })
    el.scrollTop = 0
    el.dispatchEvent(new Event('scroll'))

    await wrapper.setProps({ events: [makeEvent('a'.repeat(200))] })
    await flushPromises()

    expect(el.scrollTop).toBe(0)
  })

  it('档案尚未到达时仍保留当前 task 选择项，不静默清空', () => {
    const wrapper = mount(DelegationLivePanel, {
      props: { records: [], liveTaskId: 't9', events: [] },
    })
    const options = wrapper.findAll('option').map(o => o.text())
    expect(options).toContain('t9（档案同步中）')
    expect(wrapper.text()).toContain('档案同步中')
  })

  it('标注记录有界，且原生界面/停止按钮按状态派发事件', async () => {
    const wrapper = mount(DelegationLivePanel, {
      props: { records: [makeRecord({ adapter_name: 'claude', native_background_id: 'bg_1' })], liveTaskId: 't1', events: [makeEvent('a')] },
    })
    expect(wrapper.text()).toContain('单任务最多 800 条')

    const buttons = wrapper.findAll('.live-actions .act-btn')
    expect(buttons.map(b => b.text())).toEqual(['原生界面', '停止'])
    await buttons[0].trigger('click')
    await buttons[1].trigger('click')

    expect(wrapper.emitted('open-native')?.[0]).toEqual(['t1'])
    expect(wrapper.emitted('stop')?.[0]).toEqual(['t1'])
  })

  it('不再渲染「实时页面」按钮：所有委托的 live_url 恒为空，那是个点了只会报错的死按钮', () => {
    const wrapper = mount(DelegationLivePanel, {
      props: { records: [makeRecord({ adapter_name: 'opencode', status: 'success' })], liveTaskId: 't1', events: [makeEvent('a')] },
    })
    expect(wrapper.text()).not.toContain('实时页面')
    expect(wrapper.findAll('button').map(b => b.text())).not.toContain('实时页面')
  })

  it('不支持原生续接的 Agent / 无原生会话指针时不渲染「原生界面」', () => {
    for (const record of [
      makeRecord({ adapter_name: 'command_code', native_session_id: 'sess-1', status: 'completed' }),
      makeRecord({ adapter_name: 'deepseek', native_session_id: 'sess-1', status: 'failed' }),
      makeRecord({ adapter_name: 'claude', status: 'failed' }),
      makeRecord({ adapter_name: 'opencode', native_session_id: 'ses_1', status: 'running' }),
    ]) {
      const wrapper = mount(DelegationLivePanel, { props: { records: [record], liveTaskId: 't1', events: [] } })
      expect(wrapper.text(), record.adapter_name).not.toContain('原生界面')
    }
    const ok = mount(DelegationLivePanel, {
      props: { records: [makeRecord({ adapter_name: 'opencode', native_session_id: 'ses_1', status: 'completed' })], liveTaskId: 't1', events: [] },
    })
    expect(ok.text()).toContain('原生界面')
  })
})

describe('DelegationLivePanel 终态诊断卡', () => {
  const failedRecord = makeRecord({
    adapter_name: 'claude',
    status: 'failed',
    failure_stage: 'launch',
    summary: '启动委托 agent 失败: Claude CLI 未返回 result 即退出（exit code: 1）',
    errors: ['启动委托 agent 失败: Claude CLI 未返回 result 即退出（exit code: 1）', 'stderr: Not logged in'],
    diagnostic: 'Claude CLI exited 1; stderr tail: Not logged in · Please run /login',
  })

  it('transcript 为空也完整展示阶段、原因、额外 errors 与诊断；与 summary 相同的 error 不重复', () => {
    const wrapper = mount(DelegationLivePanel, { props: { records: [failedRecord], liveTaskId: 't1', events: [] } })
    const card = wrapper.get('.diag-card')
    expect(card.get('.diag-stage').text()).toBe('启动失败 · 进程或握手未完成')
    expect(card.get('.diag-summary').text()).toContain('exit code: 1')
    expect(card.findAll('.diag-errors li').map(li => li.text())).toEqual(['stderr: Not logged in'])
    expect(card.get('.diag-detail pre').text()).toContain('Please run /login')
    expect(wrapper.get('.live-empty').text()).toContain('原因见上方诊断')
    expect(wrapper.text()).not.toContain('任务产生输出后会实时出现在这里')
  })

  it('派发前失败与超时各有阶段标题；运行中/已完成不显示诊断卡', () => {
    const dispatch = mount(DelegationLivePanel, {
      props: { records: [makeRecord({ status: 'failed', failure_stage: 'dispatch', summary: 'cwd 不存在: D:/nope' })], liveTaskId: 't1', events: [] },
    })
    expect(dispatch.get('.diag-stage').text()).toContain('派发前失败')
    const timeout = mount(DelegationLivePanel, {
      props: { records: [makeRecord({ status: 'timeout', failure_stage: 'timeout', summary: '超时' })], liveTaskId: 't1', events: [] },
    })
    expect(timeout.get('.diag-stage').text()).toBe('执行超时')
    for (const status of ['running', 'completed']) {
      const w = mount(DelegationLivePanel, { props: { records: [makeRecord({ status })], liveTaskId: 't1', events: [] } })
      expect(w.find('.diag-card').exists(), status).toBe(false)
    }
  })

  it('「复制报错」写入完整诊断文本并给出状态反馈；写入失败时明确提示', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const wrapper = mount(DelegationLivePanel, { props: { records: [failedRecord], liveTaskId: 't1', events: [] } })
    await wrapper.get('.diag-copy').trigger('click')
    await flushPromises()
    const text = writeText.mock.calls[0][0] as string
    expect(text).toContain('启动失败')
    expect(text).toContain('任务：t1')
    expect(text).toContain('stderr: Not logged in')
    expect(text).toContain('Please run /login')
    expect(wrapper.get('.diag-copy').text()).toBe('已复制')

    writeText.mockRejectedValueOnce(new Error('denied'))
    await wrapper.get('.diag-copy').trigger('click')
    await flushPromises()
    expect(wrapper.get('.diag-copy').text()).toBe('复制失败')
  })
})
