// 视频任务卡（MediaTaskStrip）—— 2026-09-25 首测。
// 钉三件"卡片会不会说谎"的事：
// ① progress=null 必须画成不确定态，不能画成 0%（那是在谎称"刚开始"）；
// ② 只有仍在跑的任务才有取消按钮，且点一次就把 taskId 原样交给上层；
// ③ 取消已受理（cancelling）时按钮禁用并改文案——真停下来要等下一轮轮询。
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import MediaTaskStrip from '@/views/chat/MediaTaskStrip.vue'
import type { MediaTaskEntry } from '@/composables/useMediaTasks'

const task = (over: Partial<MediaTaskEntry> = {}): MediaTaskEntry => ({
  taskId: 't-1',
  capability: 'text_to_video',
  model: 'agnes-video-v2',
  sessionId: 's-1',
  status: 'running',
  progress: 42,
  createdAt: Math.floor(Date.now() / 1000) - 12,
  error: null,
  cancelling: false,
  ...over,
})

const mountStrip = (tasks: MediaTaskEntry[], error: string | null = null) =>
  mount(MediaTaskStrip, { props: { tasks, error } })

describe('MediaTaskStrip', () => {
  it('无任务时整块不渲染（不留一个空壳占位）', () => {
    const w = mountStrip([])
    expect(w.find('.media-task-strip').exists()).toBe(false)
  })

  it('有百分比时画确定进度', () => {
    const w = mountStrip([task({ progress: 42 })])
    const fill = w.get('.mt-fill')
    expect(fill.attributes('style')).toContain('width: 42%')
    expect(w.get('.mt-bar').classes()).not.toContain('indeterminate')
  })

  it('progress=null 画不确定态，绝不出现 0% 进度条', () => {
    const w = mountStrip([task({ progress: null })])
    expect(w.get('.mt-bar').classes()).toContain('indeterminate')
    expect(w.find('.mt-fill').exists()).toBe(false)
  })

  it('进度超过 100 会被夹住（供应商有时先报 120 再报完成）', () => {
    const w = mountStrip([task({ progress: 137 })])
    expect(w.get('.mt-fill').attributes('style')).toContain('width: 100%')
  })

  it('终态没有取消按钮；在跑的状态才有，并把 taskId 交出去', async () => {
    const w = mountStrip([task({ status: 'failed' }), task({ taskId: 't-2', status: 'queued' })])
    const buttons = w.findAll('.mt-cancel')
    expect(buttons).toHaveLength(1)
    await buttons[0].trigger('click')
    expect(w.emitted('cancel')).toEqual([['t-2']])
  })

  it('取消受理后按钮禁用并显示"正在取消…"，状态位仍是 running', () => {
    const w = mountStrip([task({ cancelling: true })])
    const btn = w.get('.mt-cancel')
    expect(btn.attributes('disabled')).toBeDefined()
    expect(btn.text()).toBe('取消中')
    expect(w.get('.mt-status').text()).toBe('正在取消…')
  })

  it('供应商原因必须原样出现在卡上（失败不能只说"失败"）', () => {
    const w = mountStrip([task({ status: 'failed', error: 'video queue is full' })])
    expect(w.get('.mt-error').text()).toContain('video queue is full')
  })

  it('取消 RPC 失败时由上层给文案，卡片不静默', () => {
    const w = mountStrip([task()], '取消失败：ACL_DENIED（任务仍在运行）')
    expect(w.get('.mt-notice').text()).toContain('任务仍在运行')
  })

  it('能力文案来自共享映射表，未知能力说"生成媒体"而不是编一个具体的', () => {
    const w = mountStrip([task({ capability: 'image_to_video' }), task({ taskId: 't-2', capability: '' })])
    const titles = w.findAll('.mt-title').map((n) => n.text())
    expect(titles[0]).toBe('图生视频')
    expect(titles[1]).toBe('生成媒体')
  })
})
