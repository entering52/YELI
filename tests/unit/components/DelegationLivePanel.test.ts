// LivePanel：text 原地合并不改 length 时仍要自滚动；有界记录标注与按钮事件
import { describe, it, expect } from 'vitest'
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

  it('标注记录有界，且原生界面/实时页面/停止按钮按状态派发事件', async () => {
    const wrapper = mountPanel([makeEvent('a')])
    expect(wrapper.text()).toContain('单任务最多 800 条')

    const buttons = wrapper.findAll('.act-btn')
    await buttons[0].trigger('click')
    await buttons[1].trigger('click')
    await buttons[2].trigger('click')

    expect(wrapper.emitted('open-native')?.[0]).toEqual(['t1'])
    expect(wrapper.emitted('open-url')?.[0]).toEqual(['t1'])
    expect(wrapper.emitted('stop')?.[0]).toEqual(['t1'])
  })
})
