// SkillManager.loadSkillFiles —— 文件源技能列表自 2026-09-11 起由 Rust
// `list_skill_files` 提供（聚合与解析在 yeli-core skill_tool.rs）。
// 本测试锁死「SkillFileEntry → AgentSkill」映射与失败降级语义。
//
// 回归背景：旧实现由前端经 fs 插件自扫技能目录，~/.agents/skills 不在
// capability scope 内 → 抛 forbidden path，且抛点无 per-root 隔离导致
// 整表清空（列表恒为空）。改走 IPC 后此路径不再存在。
import { describe, it, expect, vi, beforeEach } from 'vitest'

const { mockListSkillFiles } = vi.hoisted(() => ({ mockListSkillFiles: vi.fn() }))

vi.mock('@/api/skill', () => ({ listSkillFiles: mockListSkillFiles }))
// 以下模块仅在其它导出函数的调用路径上触达 Tauri，此处置空避免测试初始化副作用
vi.mock('@/core/fs', () => ({ getFileSystem: () => ({}) }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: vi.fn(), set: vi.fn() }),
}))

import {
  loadSkillFiles, agentsHomeSkillsDir, promoteFileSkill, hasLocalTwin, smartFilterSkills, buildSkillPrompt,
  type AgentSkill,
} from '../SkillManager'
import { mockHomeDir, mockJoin } from '../../../tests/mocks/tauri-path'

const DTO = {
  name: 'review',
  description: '代码审查规范',
  category: 'development',
  content: '正文',
  tags: ['code-review', 'quality'],
  priority: 80,
  trigger: '审查, review',
  filePath: 'C:\\app\\skills\\review.md',
  sourceDir: 'C:\\app\\skills',
}

describe('loadSkillFiles（Rust list_skill_files → AgentSkill）', () => {
  beforeEach(() => {
    mockListSkillFiles.mockReset()
  })

  it('DTO 字段直通，并补 UI 运行态默认值', async () => {
    mockListSkillFiles.mockResolvedValue([DTO])
    const [s] = await loadSkillFiles()
    expect(s.name).toBe('review')
    expect(s.description).toBe('代码审查规范')
    expect(s.content).toBe('正文')
    expect(s.category).toBe('development')
    expect(s.tags).toEqual(['code-review', 'quality'])
    expect(s.priority).toBe(80)
    expect(s.trigger).toBe('审查, review')
    expect(s.filePath).toBe('C:\\app\\skills\\review.md')
    expect(s.sourceDir).toBe('C:\\app\\skills')
    // 文件源为只读快照：默认不启用注入、不展开
    expect(s.source).toBe('file')
    expect(s.enabled).toBe(false)
    expect(s.isExpanded).toBe(false)
  })

  it('category 为空 → 回落 general（与旧 makeFileSkill 语义一致）', async () => {
    mockListSkillFiles.mockResolvedValue([{ ...DTO, category: '' }])
    const [s] = await loadSkillFiles()
    expect(s.category).toBe('general')
  })

  it('保留多源顺序（Rust 侧已按名排序，前端不再重排）', async () => {
    mockListSkillFiles.mockResolvedValue([
      { ...DTO, name: 'alpha' },
      { ...DTO, name: 'zebra' },
    ])
    const list = await loadSkillFiles()
    expect(list.map(s => s.name)).toEqual(['alpha', 'zebra'])
  })

  it('空列表 → 空数组', async () => {
    mockListSkillFiles.mockResolvedValue([])
    expect(await loadSkillFiles()).toEqual([])
  })

  it('命令失败 → 降级空列表且不抛出（页面不因此崩溃）', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    mockListSkillFiles.mockRejectedValue(new Error('boom'))
    await expect(loadSkillFiles()).resolves.toEqual([])
    expect(warn).toHaveBeenCalled()
    warn.mockRestore()
  })
})

// 设置页「agents 惯例目录」那一行的数据源。此前全局 mock 的 path factory 没有 homeDir
// ⇒ 这个函数里的 try/catch 把 TypeError 咽成 null ⇒ 设置页那条路径在测试里恒不显示
//（评审 §7.58）。断言落在**参数表**上，不依赖 mockJoin 怎么拼。
describe('agentsHomeSkillsDir', () => {
  it('拼出 <home>/.agents/skills', async () => {
    await expect(agentsHomeSkillsDir()).resolves.toContain('.agents')
    expect(mockJoin).toHaveBeenCalledWith(await mockHomeDir(), '.agents', 'skills')
  })

  it('homeDir 不可用时降级为 null（不抛给设置页）', async () => {
    mockHomeDir.mockRejectedValueOnce(new Error('no home'))
    await expect(agentsHomeSkillsDir()).resolves.toBeNull()
  })
})

// 批次 253：文件源 Skill 的「转为本地 Skill」必须幂等。
// 现症（`src/views/settings/SkillSettings.vue:247-251`，本批改前）：`promoteFileSkill(fs)` 无条件
// `skills.value.push(副本)` + `persist()`，而**转完之后那张文件卡片不会消失、按钮文案与可点性也不变**
// （模板里始终是「转为本地 Skill（可编辑并注入）」）⇒ 用户再点一次就多一条同名本地 Skill，
// `skills.list` 里落下两条同样的内容；两条都启用时 `src/core/chatRequest.ts:109` 的
// `buildSkillPrompt(smartFilterSkills(...))` 会把**同一段 SOP 注入两遍**（提示词里指令自我重复、
// 该 Skill 的相对权重翻倍）。设置页则出现两张一模一样的卡，没有任何一处说明"这是重复"。
// 判据落在**纯函数**上：转化幂等，且「已经转过」这条事实要能被界面拿去禁用按钮 ——
// 「不重复」是数据层承诺，按钮态只是它的显示，两者分开测。
describe('promoteFileSkill（转为本地 Skill 必须幂等）', () => {
  beforeEach(() => {
    // 上面那组用例留了 mockResolvedValue（常驻），这里必须清干净，否则 once 队列会被它兜底
    mockListSkillFiles.mockReset()
  })

  /** 用生产映射造一份真实的文件源 Skill（避免手写字段与 dtoToAgentSkill 漂移） */
  const fileSkill = async (over: Record<string, unknown> = {}) => {
    mockListSkillFiles.mockResolvedValueOnce([{ ...DTO, ...over }])
    const [s] = await loadSkillFiles()
    return s
  }

  it('首次转化：返回新数组，原数组一字未动，副本是本地可编辑态', async () => {
    const fs = await fileSkill()
    const before: AgentSkill[] = []
    const res = promoteFileSkill(before, fs)
    expect(res.outcome).toBe('created')
    expect(before).toHaveLength(0)          // 就地 push 会把调用方的 ref 直接改掉（persist 时机失控）
    expect(res.skills).not.toBe(before)
    expect(res.skills).toHaveLength(1)
    const copy = res.skills[0]
    expect(copy.source).toBe('local')
    expect(copy.enabled).toBe(false)        // 转成本地 ≠ 立刻注入，必须留给用户勾选
    expect(copy.isExpanded).toBe(true)
    expect(copy.filePath).toBeUndefined()   // 本地副本不再绑定磁盘文件
    expect(copy.name).toBe(fs.name)
    expect(copy.content).toBe(fs.content)
  })

  it('同名再转化：outcome=already 且数组是同一个实例（界面据此跳过 persist，不做无谓写盘）', async () => {
    const fs = await fileSkill()
    const first = promoteFileSkill([], fs)
    expect(first.outcome).toBe('created')
    const again = promoteFileSkill(first.skills, fs)
    expect(again.outcome).toBe('already')
    expect(again.skills).toBe(first.skills)
    expect(again.skills).toHaveLength(1)
  })

  it('名字带首尾空格也算同一个 Skill（文件名解析出的 name 常带空格）', async () => {
    const fs = await fileSkill({ name: '  review  ' })
    const one = promoteFileSkill([], fs)
    const plain = await fileSkill({ name: 'review', filePath: 'C:\\app\\skills\\other.md' })
    const dup = promoteFileSkill(one.skills, plain)
    expect(dup.outcome).toBe('already')
    expect(dup.skills).toHaveLength(1)
  })

  // 两个方向都得测：`fileSkill.name.trim()` 与 `s.name.trim()` 是两处独立的 trim，
  // 只造一边带空格的话，另一处的 trim 被删掉照样全绿（突变 C1 当场钻了这个洞）。
  it('空格可以在任一侧：本地条目带空格、新来的不带，或反过来', async () => {
    const spaced = await fileSkill({ name: '  review  ' })
    const plain = await fileSkill({ name: 'review', filePath: 'C:\\app\\skills\\other.md' })

    const first = promoteFileSkill([], spaced)          // 本地存下的是**原始**名字（含空格）
    expect(first.outcome).toBe('created')
    expect(promoteFileSkill(first.skills, plain).outcome).toBe('already')

    const second = promoteFileSkill([], plain)          // 反过来：本地干净、新来的带空格
    expect(second.outcome).toBe('created')
    expect(promoteFileSkill(second.skills, spaced).outcome).toBe('already')
  })

  it('去重只看本地清单：文件源里的同名条目不挡转化（两个来源本就并存）', async () => {
    const fs = await fileSkill()
    const other = await fileSkill({ name: 'review', filePath: 'C:\\x\\review.md', sourceDir: 'C:\\x' })
    // 入参里放一条同名的**文件源**记录（模拟调用方误传混合列表），仍应允许转出本地副本
    const res = promoteFileSkill([{ ...other, source: 'file' }], fs)
    expect(res.outcome).toBe('created')
    expect(res.skills).toHaveLength(2)
  })

  it('端到端：连点两次之后，启用的 SOP 在提示词里只出现一遍', async () => {
    const fs = await fileSkill()
    const once = promoteFileSkill([], fs)
    const twice = promoteFileSkill(once.skills, fs)          // 用户第二次点击
    const enabled = twice.skills.map(s => ({ ...s, enabled: true }))
    const prompt = buildSkillPrompt(smartFilterSkills(enabled, '随便说点'))
    expect(prompt.split(fs.content).length - 1).toBe(1)      // 正文被注入两遍就是本批的现症
    expect(enabled).toHaveLength(1)
  })

  // 按钮的显示与转化的判据必须是**同一条规则**：一边说"没转过"、一边拒绝再转，
  // 用户就会点一个看起来能点、点了没反应的按钮（提示与行为分叉）。
  it('hasLocalTwin 与 promoteFileSkill 的判定逐条一致', async () => {
    const fs = await fileSkill()
    const one = promoteFileSkill([], fs)
    expect(hasLocalTwin([], fs)).toBe(false)
    expect(hasLocalTwin(one.skills, fs)).toBe(true)
    const two = promoteFileSkill(one.skills, fs)
    expect(two.outcome).toBe('already')
    expect(hasLocalTwin(two.skills, fs)).toBe(true)
    // 只认本地条目：文件源里的同名不算"已转过"
    expect(hasLocalTwin([{ ...fs, source: 'file' }], fs)).toBe(false)
  })
})
