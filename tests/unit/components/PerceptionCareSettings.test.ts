// 设置页「环境感知 › 关怀」分组（PR-12）—— 置灰语义 + 不可配置性回归锚 + R65 隐私明示
// 覆盖：① 总开关关闭时 8 项数值**置灰但可见**（不得隐藏——用户要知道有什么可调）
//      ② 组件内**只允许存在总开关一个 checkbox**：绝不提供任何「禁止弹窗」类开关
//         （游戏/全屏/演示/会议的硬否决是 Rust 编译期常量，此处只能有只读说明）
//      ③ R65：开启即上传活动上下文 → 必须有一句**可见**说明文字（不藏在 tooltip 里）
//      ④ 数值落库/非法输入不写配置/总开关落库
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  getBatch: vi.fn(),
  set: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ getBatch: mocks.getBatch, set: mocks.set }),
}))

import PerceptionCareSettings from '@/views/settings/PerceptionCareSettings.vue'

/** 与组件内 CARE_NUMBERS 一一对应的 9 个配置键（总开关 + 8 项数值） */
const CARE_ENABLED_KEY = 'perception.care.enabled'
const CARE_CHANNELS_KEY = 'perception.care.channels'
const NUMBER_KEYS = [
  'perception.care.llm.min_interval_secs',
  'perception.care.llm.max_calls_per_hour',
  'perception.care.llm.max_calls_per_day',
  'perception.care.llm.batch_window_secs',
  'perception.care.max_proactive_per_day',
  'perception.activity.min_session_secs',
  'perception.activity.min_switch_secs',
  'perception.activity.idle_pause_secs',
]

/** 「禁止弹窗」类开关的标签关键词——出现任意一个即视为违规（不可配置性被破坏） */
const FORBIDDEN_LABEL_WORDS = ['弹窗', '禁止', '沉浸', '全屏', '会议', '演示', '游戏', '打扰', '屏蔽']

async function mountSettings(
  cfg: Record<string, unknown> = {},
  props: Record<string, unknown> = {},
): Promise<VueWrapper> {
  mocks.getBatch.mockResolvedValue(cfg)
  mocks.set.mockResolvedValue(undefined)
  const wrapper = mount(PerceptionCareSettings, { props })
  await flushPromises()
  return wrapper
}

/** 直接改 DOM 值再触发 change：绕开 VTU setValue 对 number 只发 input 的差异 */
async function setNumberValue(input: ReturnType<VueWrapper['find']>, value: string): Promise<void> {
  const el = input.element as HTMLInputElement
  el.value = value
  await input.trigger('change')
}

/** 每个 checkbox 所在设置行的标签文本（模板结构：label.switch 的同级 .care-text > .care-title） */
function checkboxLabels(wrapper: VueWrapper): string[] {
  return wrapper.findAll('input[type="checkbox"]').map((input) => {
    const row = input.element.closest('.care-row')
    return row?.querySelector('.care-title')?.textContent?.trim() ?? ''
  })
}

describe('PerceptionCareSettings', () => {
  beforeEach(() => {
    mocks.getBatch.mockReset()
    mocks.set.mockReset()
  })

  it('挂载后批量读取 10 个关怀配置键（总开关 + 通道 + 8 项数值），渲染总开关 + 8 项数值输入', async () => {
    const wrapper = await mountSettings()
    expect(mocks.getBatch).toHaveBeenCalledTimes(1)
    expect((mocks.getBatch.mock.calls[0] as unknown[])[0]).toEqual([CARE_ENABLED_KEY, CARE_CHANNELS_KEY, ...NUMBER_KEYS])

    expect(wrapper.findAll('input[type="checkbox"]')).toHaveLength(1)
    expect(wrapper.findAll('input[type="number"]')).toHaveLength(8)
    // 每项都给出单位
    expect(wrapper.text()).toContain('秒')
    expect(wrapper.text()).toContain('次')
  })

  it('通道多选：默认 [bubble]；点选落库；最后一个不可取消；非法/未知存量值被过滤', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: true })
    const chips = () => wrapper.findAll('button.care-chip')
    expect(chips().map((c) => c.attributes('aria-pressed'))).toEqual(['true', 'false', 'false', 'false']) // bubble 默认开
    await chips()[2].trigger('click') // act
    expect(mocks.set).toHaveBeenLastCalledWith(CARE_CHANNELS_KEY, ['bubble', 'act'])
    mocks.set.mockClear()
    await chips()[0].trigger('click') // 取消 bubble，还剩 act
    expect(mocks.set).toHaveBeenLastCalledWith(CARE_CHANNELS_KEY, ['act'])
    mocks.set.mockClear()
    await chips()[2].trigger('click') // 试图取消最后一个 ⇒ 不写
    expect(mocks.set).not.toHaveBeenCalled()

    const w2 = await mountSettings({ [CARE_ENABLED_KEY]: true, [CARE_CHANNELS_KEY]: ['tts', 'rm -rf', 'tts'] })
    expect(w2.findAll('button.care-chip').map((c) => c.attributes('aria-pressed'))).toEqual(['false', 'false', 'false', 'true'])
  })

  it('浮窗与轻气泡二选一：选一个自动取消另一个；至少保留一个；存量同时含两者只保留先出现的（与 Rust parse_channels 同规则）', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: true }) // 默认 [bubble]
    const chips = () => wrapper.findAll('button.care-chip')
    // chips 顺序：bubble / float / act / tts（以 aria-pressed 校验，不假设顺序）
    const chip = (label: string) => chips().find((c) => c.text() === label)!
    await chip('浮窗').trigger('click')
    expect(mocks.set).toHaveBeenLastCalledWith(CARE_CHANNELS_KEY, ['float']) // bubble 被自动取消
    mocks.set.mockClear()
    await chip('轻气泡').trigger('click')
    expect(mocks.set).toHaveBeenLastCalledWith(CARE_CHANNELS_KEY, ['bubble']) // 反向同理
    mocks.set.mockClear()
    await chip('Live2D 动作').trigger('click')
    expect(mocks.set).toHaveBeenLastCalledWith(CARE_CHANNELS_KEY, ['bubble', 'act']) // 与 act/tts 不互斥
    mocks.set.mockClear()
    await chip('浮窗').trigger('click')
    expect(mocks.set).toHaveBeenLastCalledWith(CARE_CHANNELS_KEY, ['act', 'float']) // 换掉 bubble、act 保留

    // 存量脏数据：同时含 float 与 bubble → 先出现者胜
    const w2 = await mountSettings({ [CARE_ENABLED_KEY]: true, [CARE_CHANNELS_KEY]: ['float', 'bubble', 'tts'] })
    const pressed = (w: VueWrapper) => Object.fromEntries(w.findAll('button.care-chip').map((c) => [c.text(), c.attributes('aria-pressed')]))
    expect(pressed(w2)).toEqual({ 轻气泡: 'false', 浮窗: 'true', 'Live2D 动作': 'false', 语音: 'true' })
    const w3 = await mountSettings({ [CARE_ENABLED_KEY]: true, [CARE_CHANNELS_KEY]: ['bubble', 'float'] })
    expect(pressed(w3)).toMatchObject({ 轻气泡: 'true', 浮窗: 'false' })
  })

  it('默认开（2026-10-14 用户决策）：配置缺失 → 总开关勾选、8 项可编辑；用户显式存过 false → 保持关（只改默认，不翻转既有选择）', async () => {
    const fresh = await mountSettings()
    expect((fresh.find('input[type="checkbox"]').element as HTMLInputElement).checked).toBe(true)
    expect((fresh.findAll('input[type="number"]')[0].element as HTMLInputElement).disabled).toBe(false)
    // null（getBatch 对缺失键返回 null）与缺失同义
    const nul = await mountSettings({ [CARE_ENABLED_KEY]: null })
    expect((nul.find('input[type="checkbox"]').element as HTMLInputElement).checked).toBe(true)
    // 老用户显式 false：必须保持关
    const explicitOff = await mountSettings({ [CARE_ENABLED_KEY]: false })
    expect((explicitOff.find('input[type="checkbox"]').element as HTMLInputElement).checked).toBe(false)
    expect((explicitOff.findAll('input[type="number"]')[0].element as HTMLInputElement).disabled).toBe(true)
  })

  it('一键关：默认态取消勾选 → 落库 perception.care.enabled = false', async () => {
    const wrapper = await mountSettings()
    const master = wrapper.find('input[type="checkbox"]')
    ;(master.element as HTMLInputElement).checked = false
    await master.trigger('change')
    await flushPromises()
    expect(mocks.set).toHaveBeenCalledWith(CARE_ENABLED_KEY, false)
  })

  it('总开关关闭（显式 false）：8 项数值置灰但**仍然可见**', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: false })

    const inputs = wrapper.findAll('input[type="number"]')
    expect(inputs).toHaveLength(8)
    for (const input of inputs) {
      expect((input.element as HTMLInputElement).disabled).toBe(true)
    }
    // 置灰 ≠ 隐藏：标签与说明必须留在页面上
    expect(wrapper.text()).toContain('两次关心的最短间隔')
    expect(wrapper.text()).toContain('每天最多主动打扰')
    expect(wrapper.text()).toContain('活动最短记录时长')
  })

  it('总开关开启：8 项数值恢复可编辑，并回显已保存的数值', async () => {
    const wrapper = await mountSettings({
      [CARE_ENABLED_KEY]: true,
      'perception.care.llm.min_interval_secs': 600,
    })

    const inputs = wrapper.findAll('input[type="number"]')
    for (const input of inputs) {
      expect((input.element as HTMLInputElement).disabled).toBe(false)
    }
    expect((inputs[0].element as HTMLInputElement).value).toBe('600')
  })

  it('回归锚：不存在任何「禁止弹窗」相关开关，硬否决只有只读说明文字', async () => {
    // 总开关开/关两种状态都必须成立
    for (const enabled of [false, true]) {
      const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: enabled })
      const labels = checkboxLabels(wrapper)

      // 组件内唯一 checkbox = 关怀总开关
      expect(labels).toEqual(['主动关怀'])
      for (const label of labels) {
        for (const word of FORBIDDEN_LABEL_WORDS) {
          expect(label).not.toContain(word)
        }
      }
      // 不可配置性只能以只读说明存在
      expect(wrapper.text()).toContain('沉浸状态下不会打扰（不可关闭）')
      expect(wrapper.find('input[type="checkbox"]').exists()).toBe(true)
    }
  })

  it('R65：开启即上传活动上下文 —— 同一处必须有可见说明文字', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: true })
    const disclosure = wrapper.find('.care-disclosure')

    expect(disclosure.exists()).toBe(true)
    expect(disclosure.text()).toContain('发送给你配置的 LLM 服务')
    expect(disclosure.text()).toContain('正在用什么应用')
    expect(disclosure.text()).toContain('不含窗口标题与内容')
    // 不是 tooltip/属性藏话：是正常渲染的可见文本
    expect(disclosure.attributes('title')).toBeUndefined()
  })

  it('切换总开关 → 落库 perception.care.enabled', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: false })
    const master = wrapper.find('input[type="checkbox"]')
    ;(master.element as HTMLInputElement).checked = true
    await master.trigger('change')
    await flushPromises()

    expect(mocks.set).toHaveBeenCalledWith(CARE_ENABLED_KEY, true)
  })

  it('修改数值 → 落库对应 key；非法/越界输入不写配置且回滚显示', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: true })
    const input = wrapper.findAll('input[type="number"]')[0]

    await setNumberValue(input, '900')
    await flushPromises()
    expect(mocks.set).toHaveBeenCalledWith('perception.care.llm.min_interval_secs', 900)

    mocks.set.mockClear()
    // 越界（最小间隔上限 3600）：不落库，且输入框回滚为已生效值
    await setNumberValue(input, '99999')
    await flushPromises()
    expect(mocks.set).not.toHaveBeenCalled()
    expect((input.element as HTMLInputElement).value).toBe('900')

    // 空值（parseInt → NaN）：同样不落库
    await setNumberValue(input, '')
    await flushPromises()
    expect(mocks.set).not.toHaveBeenCalled()
    expect((input.element as HTMLInputElement).value).toBe('900')
  })

  it('读取失败：不白屏、不显示错误码，用默认值继续并给出人话提示', async () => {
    mocks.getBatch.mockRejectedValue({ code: 'PERCEPTION_ERROR', message: '内部细节' })
    mocks.set.mockResolvedValue(undefined)
    const wrapper = mount(PerceptionCareSettings)
    await flushPromises()

    expect(wrapper.find('.care-group').exists()).toBe(true)
    expect(wrapper.text()).toContain('关怀设置读取失败')
    expect(wrapper.text()).not.toContain('PERCEPTION_ERROR')
    // 降级为默认值：仍渲染 8 项；默认开启 → 可编辑（与 Rust `care_enabled` 的缺省 true 一致）
    const numbers = wrapper.findAll('input[type="number"]')
    expect(numbers).toHaveLength(8)
    expect((numbers[0].element as HTMLInputElement).disabled).toBe(false)
  })

  // ── 祖先开关传 disabled（本组件整体挂在「主动观察」之下，见 core/settingsGates.ts）──
  it('祖先关闭（disabled prop = true）：总开关与 8 项数值全部置灰，但全部仍然可见', async () => {
    // 自身总开关是开的——仍须被祖先压住
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: true }, { disabled: true })

    const master = wrapper.find('input[type="checkbox"]')
    expect((master.element as HTMLInputElement).disabled).toBe(true)
    for (const input of wrapper.findAll('input[type="number"]')) {
      expect((input.element as HTMLInputElement).disabled).toBe(true)
    }
    // 置灰 ≠ 隐藏：标签、说明、隐私明示都必须留在页面上
    expect(wrapper.text()).toContain('主动关怀')
    expect(wrapper.text()).toContain('两次关心的最短间隔')
    expect(wrapper.text()).toContain('每天最多主动打扰')
    expect(wrapper.find('.care-disclosure').exists()).toBe(true)
  })

  it('disabled 默认 false：不传 prop 时行为与历史一致（自身总开关说了算）', async () => {
    const onWrapper = await mountSettings({ [CARE_ENABLED_KEY]: true })
    expect((onWrapper.find('input[type="checkbox"]').element as HTMLInputElement).disabled).toBe(false)
    expect((onWrapper.findAll('input[type="number"]')[0].element as HTMLInputElement).disabled).toBe(false)

    const offWrapper = await mountSettings({ [CARE_ENABLED_KEY]: false })
    expect((offWrapper.find('input[type="checkbox"]').element as HTMLInputElement).disabled).toBe(false)
    expect((offWrapper.findAll('input[type="number"]')[0].element as HTMLInputElement).disabled).toBe(true)
  })

  it('回归锚（沿用）：disabled prop 不引入任何新的 checkbox', async () => {
    const wrapper = await mountSettings({ [CARE_ENABLED_KEY]: true }, { disabled: true })
    expect(checkboxLabels(wrapper)).toEqual(['主动关怀'])
  })
})
