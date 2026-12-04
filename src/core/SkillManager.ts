// src/core/SkillManager.ts
// 夜璃 Agent Skill 管理系统 — 灵感来自 Hermes Agent 的 skill 工作流
// 提供结构化数据模型、文件加载、智能注入、导入导出

import { useRustConfig } from '@/composables/useRustConfig'
import { getFileSystem } from '@/core/fs'
import { listSkillFiles } from '@/api/skill'
import type { SkillFileEntry } from '@bindings/SkillFileEntry'
import { appDataDir, homeDir, join } from '@tauri-apps/api/path'

// ─── 数据模型 ───────────────────────────────────────────────

export interface AgentSkill {
  name: string
  description: string
  content: string        // 核心规则 / 提示词正文
  category: string       // 分类，如 'chat', 'development', 'knowledge'
  tags: string[]         // 标签，用于搜索和匹配
  priority: number       // 优先级（1-100），越高越优先注入
  trigger: string        // 触发关键词（逗号分隔），AI 可根据此判断是否需要启用
  enabled: boolean
  isExpanded: boolean
  source: 'local' | 'file'  // local=ConfigStore `skills.list`（与 Rust config_tool 白名单同键）; file=技能目录 *.md
  filePath?: string      // 如果 source=file，对应文件路径
  sourceDir?: string     // 如果 source=file，所在扫描目录（多源时区分来源）
  isCustomCat?: boolean  // UI 状态：是否处于自定义分类输入模式
}

/** 用户自定义技能目录配置 key（ConfigStore 字符串数组；与 Rust skill_tool SKILL_DIRS_KEY 同源） */
export const SKILL_DIRS_KEY = 'skills.dirs'

/**
 * 本地技能清单配置 key（ConfigStore `AgentSkill[]`；设置页读写、对话注入读取，
 * Rust 侧 `config_tool` 也对 LLM 开放同一键）。
 *
 * **前端唯一真相源**：设置页 / useChatConfig / ChatView 一律引用本常量，勿再写字面量。
 * 跨端一致性（本常量 ↔ Rust `skill_tool::SKILLS_LIST_KEY`）由
 * `src-tauri/src/drift_guard.rs` 的测试守护。
 */
export const SKILLS_LIST_KEY = 'skills.list'

/**
 * 技能文件变更广播 key（`config://changed` payload 的 `key`）。
 * Rust `config_tool` 的 skill_manage 安装/删除技能文件后发它，前端据此热重载
 * 文件源列表。与 Rust `skill_tool::SKILLS_FILES_KEY` 同源。
 */
export const SKILLS_FILES_KEY = 'skills.files'

// ─── YAML Frontmatter 解析 ──────────────────────────────

/**
 * 从 .md 文件内容中解析 YAML frontmatter
 * 输入示例：
 *   ---
 *   name: 代码审查
 *   description: 审查规范
 *   category: development
 *   tags: [code-review, quality]
 *   priority: 80
 *   trigger: 审查, review, code
 *   ---
 *   正文内容...
 *
 * 返回 { metadata, body }
 */
export function parseSkillFile(content: string): {
  metadata: Partial<AgentSkill>
  body: string
} {
  const metadata: Partial<AgentSkill> = {}
  let body = content

  // 检查 frontmatter 边界
  const fmMatch = content.match(/^---\n([\s\S]*?)\n---\n([\s\S]*)$/)
  if (!fmMatch) return { metadata: {}, body: content }

  const fmLines = fmMatch[1].split('\n')
  body = fmMatch[2].trim()

  for (const line of fmLines) {
    const colonIdx = line.indexOf(':')
    if (colonIdx === -1) continue
    const key = line.slice(0, colonIdx).trim()
    const rawVal = line.slice(colonIdx + 1).trim()

    switch (key) {
      case 'name':
      case 'description':
      case 'category':
        metadata[key] = rawVal
        break
      case 'priority':
        metadata.priority = parseInt(rawVal, 10) || 50
        break
      case 'trigger':
        metadata.trigger = rawVal
        break
      case 'tags':
        // 支持 [a, b, c] 或 a, b, c
        const cleaned = rawVal.replace(/[[\]\s]/g, '')
        metadata.tags = cleaned ? cleaned.split(',').filter(Boolean) : []
        break
    }
  }

  return { metadata, body }
}

/**
 * 将 Skill 构建为带 frontmatter 的 .md 文件内容
 */
export function buildSkillFile(skill: AgentSkill): string {
  const tagsStr = skill.tags.length > 0
    ? `tags: [${skill.tags.join(', ')}]`
    : 'tags: []'

  return `---
name: ${skill.name}
description: ${skill.description}
category: ${skill.category}
${tagsStr}
priority: ${skill.priority}
trigger: ${skill.trigger}
---

${skill.content}
`
}

// ─── 文件系统操作 ──────────────────────────────────────────

/**
 * ~/.agents/skills —— agentskills.io 跨厂商惯例目录（`npx skills add -g` 安装位置，
 * Codex/Cursor/Goose 等共用）。不可用时返回 null。
 */
export async function agentsHomeSkillsDir(): Promise<string | null> {
  try {
    const home = await homeDir()
    return await join(home, '.agents', 'skills')
  } catch {
    return null
  }
}

/** 读取用户自定义技能目录列表（ConfigStore skills.dirs；设置页维护） */
export async function loadCustomSkillDirs(): Promise<string[]> {
  try {
    const raw = await useRustConfig().get<unknown>(SKILL_DIRS_KEY)
    if (!Array.isArray(raw)) return []
    return raw.filter((d): d is string => typeof d === 'string' && d.trim() !== '')
  } catch {
    return []
  }
}

/** 保存用户自定义技能目录列表 */
export async function saveCustomSkillDirs(dirs: string[]): Promise<void> {
  await useRustConfig().set(SKILL_DIRS_KEY, dirs)
}

/** Rust `SkillFileEntry` → 前端 `AgentSkill`（补 UI 运行态默认值） */
function dtoToAgentSkill(dto: SkillFileEntry): AgentSkill {
  return {
    name: dto.name,
    description: dto.description,
    content: dto.content,
    category: dto.category || 'general',
    tags: dto.tags,
    priority: dto.priority,
    trigger: dto.trigger,
    // UI 运行态：文件源默认不启用注入、不展开（只读快照语义，与旧实现一致）
    enabled: false,
    isExpanded: false,
    source: 'file',
    filePath: dto.filePath,
    sourceDir: dto.sourceDir,
  }
}

/**
 * 加载所有文件源 skill —— 多源聚合由 Rust 侧 `list_skill_files` 完成
 * （与 `skill` 工具同一实现：yeli-core/src/ai_chat/tools/skill_tool.rs
 * `aggregate_skills`），主目录优先同名去重：
 * 1. {appData}/skills/（主目录）
 * 2. 已加载插件的 skill 目录
 * 3. ~/.agents/skills/（agentskills.io 惯例，npx skills add -g 安装位置）
 * 4. 用户自定义目录（skills.dirs 配置）
 *
 * 2026-09-11 起改走 IPC。此前前端经 fs 插件自扫：`~/.agents/skills` 不在
 * capability scope 内 → 抛 forbidden path；抛点（fs.exists）又无 per-root 隔离，
 * 最外层 catch 直接返回空表 → **每次开页列表恒为空**。改由 Rust 提供后天然按源
 * 隔离（单个源失效只少该源），前端也不再需要覆盖技能目录的 fs 权限。
 *
 * 返回：从文件加载的 skill 列表（只读快照，不保存到 ConfigStore）
 */
export async function loadSkillFiles(): Promise<AgentSkill[]> {
  try {
    return (await listSkillFiles()).map(dtoToAgentSkill)
  } catch (e) {
    console.warn('[SkillManager] 加载 Skill 列表失败:', e)
    return []
  }
}

/**
 * 导出单个 skill 到 {appData}/skills/{name}.md
 */
export async function exportSkillToFile(skill: AgentSkill): Promise<string> {
  const appDataPath = await appDataDir()
  const skillsDir = await join(appDataPath, 'skills')

  const hasDir = await getFileSystem().exists(skillsDir)
  if (!hasDir) await getFileSystem().mkdir(skillsDir, { recursive: true })

  const safeName = skill.name.replace(/[<>:"/\\|?*]/g, '_')
  const filePath = await join(skillsDir, `${safeName}.md`)
  const content = buildSkillFile(skill)
  await getFileSystem().writeTextFile(filePath, content)
  return filePath
}

// ─── 文件源 → 本地副本（「转为本地 Skill」）───────────────

export type PromoteSkillResult = { skills: AgentSkill[]; outcome: 'created' | 'already' }

/** 本地清单里是否已有同名（trim 后）副本 —— 转化的判据与按钮的显示共用这一条规则 */
export function hasLocalTwin(skills: AgentSkill[], fileSkill: AgentSkill): boolean {
  const name = fileSkill.name.trim()
  return skills.some(s => s.source === 'local' && s.name.trim() === name)
}

/**
 * 把文件源 Skill 转成本地可编辑副本，**幂等**：本地清单里已有同名条目时原数组返回。
 *
 * 为什么必须有这条：设置页的文件卡片转成副本后**不会消失、按钮也不变**，用户会再点一次；
 * 旧实现无条件 `push` ⇒ `skills.list` 里落下两条同名 Skill，两条都勾选启用时
 * `chatRequest` 的 `buildSkillPrompt(smartFilterSkills(...))` 会把同一段 SOP **注入两遍**。
 * `outcome === 'already'` 同时是界面用来提示、跳过 `persist()` 的事实来源。
 *
 * 口径：去重只看 `source === 'local'`（文件源与本地副本本就并存），名字按 `trim()` 比。
 */
export function promoteFileSkill(skills: AgentSkill[], fileSkill: AgentSkill): PromoteSkillResult {
  if (hasLocalTwin(skills, fileSkill)) return { skills, outcome: 'already' }
  return {
    skills: [...skills, { ...fileSkill, source: 'local', enabled: false, isExpanded: true, filePath: undefined }],
    outcome: 'created',
  }
}

// ─── 智能注入（关键词匹配）──────────────────────────────

/**
 * 根据用户输入和所有技能，返回应该注入的 skill 列表
 * 逻辑：
 * 1. 所有 enabled 的 skill 按 priority 排序
 * 2. 如果 skill 有 trigger 关键词，且用户输入匹配，则提升优先级
 * 3. 高优先级（>=70）且匹配触发词的优先注入
 * 4. 低优先级始终注入，但放在后面
 */
export function smartFilterSkills(
  allSkills: AgentSkill[],
  userInput: string,
): AgentSkill[] {
  const enabled = allSkills.filter(s => s.enabled)
  if (enabled.length === 0) return []

  const inputLower = userInput.toLowerCase()

  // 按优先级分组
  const highPriority: AgentSkill[] = []  // >= 70
  const normalPriority: AgentSkill[] = [] // 30-69
  const lowPriority: AgentSkill[] = []    // < 30

  for (const skill of enabled) {
    let matched = false
    if (skill.trigger) {
      const keywords = skill.trigger.split(',').map(k => k.trim().toLowerCase())
      matched = keywords.some(k => k && inputLower.includes(k))
    }

    // 触发词命中仅在 priority>=70 时实际提升分组；其余按 priority 归组
    if (skill.priority >= 70 && matched) {
      highPriority.push(skill)
    } else if (skill.priority >= 30) {
      normalPriority.push(skill)
    } else {
      lowPriority.push(skill)
    }
  }

  // 每组内按 priority 降序
  const sortByPriority = (a: AgentSkill, b: AgentSkill) => b.priority - a.priority
  highPriority.sort(sortByPriority)
  normalPriority.sort(sortByPriority)
  lowPriority.sort(sortByPriority)

  return [...highPriority, ...normalPriority, ...lowPriority]
}

/**
 * 构建注入到 system prompt 的 Skill 文本
 */
export function buildSkillPrompt(skills: AgentSkill[]): string {
  if (skills.length === 0) return ''

  let prompt = '\n\n## Agent Skill SOP（行为规则书）\n'

  for (const skill of skills) {
    prompt += `\n### ${skill.name}`
    if (skill.description) prompt += ` — ${skill.description}`
    prompt += `\n${skill.content}\n`
  }

  return prompt
}
