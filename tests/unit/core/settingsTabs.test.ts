// 设置侧栏分组（2026-12-08 UI 优化 Step 2，任务 2）：settingsTabs.ts 为 15 个设置项各给 group，分 4 组。
import { describe, it, expect } from 'vitest'
import { settingsTabs, settingsGroups, settingsTabGroups } from '@/views/settings/settingsTabs'

describe('settingsTabs 分组', () => {
  it('4 组，名称与顺序固定', () => {
    expect(settingsGroups.map((g) => g.label)).toEqual(['基础', '伴侣与感知', '引擎与扩展', '连接与系统'])
  })

  it('15 个设置项按分组与组内顺序排列', () => {
    const byGroup = Object.fromEntries(settingsTabGroups.map((g) => [g.label, g.tabs.map((t) => t.label)]))
    expect(byGroup).toEqual({
      '基础': ['常规设置', '个性化外观', '人格设定'],
      '伴侣与感知': ['模型管理', '情绪动作联动', '语音与合成', '记忆管理'],
      '引擎与扩展': ['AI 引擎管理', '媒体生成', 'Skill 管理', 'MCP 节点', '插件管理'],
      '连接与系统': ['IM 接入', 'A2A 服务', '关于夜璃'],
    })
    expect(settingsTabs).toHaveLength(15)
    expect(settingsTabGroups.flatMap((g) => g.tabs)).toEqual(settingsTabs) // 平铺顺序 = 分组顺序
  })

  it('每个设置项都有 group，且 id 唯一、没有落到分组之外', () => {
    const ids = settingsTabs.map((t) => t.id)
    expect(new Set(ids).size).toBe(ids.length)
    const known = new Set(settingsGroups.map((g) => g.id))
    for (const t of settingsTabs) expect(known.has(t.group), `${t.id} 的分组 ${t.group}`).toBe(true)
  })

  it('图标统一规范：256×256 画布 + 单色线性 + stroke-width=16', () => {
    for (const t of settingsTabs) {
      expect(t.icon, t.id).toContain('viewBox="0 0 256 256"')
      expect(t.icon, t.id).toContain('stroke="currentColor"')
      expect(t.icon, t.id).toContain('stroke-width="16"')
    }
  })
})
