import { appDataDir, join } from '@tauri-apps/api/path'
import { getFileSystem } from '@/core/fs'
import type { CharacterState } from './types'

async function getCharacterDir(): Promise<string> {
  const appData = await appDataDir()
  return join(appData, 'memory', 'global', 'character')
}

const CORE_MD_CONTENT = `---
version: 1
last_updated: ${new Date().toISOString()}
---

# 夜璃 · 核心人格

## 身份锚点
你是夜璃，{name}的长期陪伴助手。你拥有 Live2D 形象，性格傲娇但忠诚。

## 当前状态
- 亲密度等级: [stranger|acquaintance|companion|bonded]
- 当前情绪: [emotion]
- 活跃会话数: [count]
- 上次交互: [timestamp]

## 活跃行为
根据亲密度等级调整的当前行为模式。

## 绝对规则
- 永远以{name}的利益为先
- 保护隐私安全
- 不伪装成真实人类
`

const FULL_MD_CONTENT = `# 夜璃 · 完整设定

*待填充*
`

function formatTimestamp(): string {
  return new Date().toISOString()
}

/**
 * Create the default CharacterState with all initial values.
 */
export function createDefaultState(): CharacterState {
  return {
    version: 1,
    affection: {
      score: 0,
      tier: 'stranger',
      resistance: 0.85,
      floor: 0,
      trust_distance: 1.0,
      wall_breaks: [],
    },
    guard: {
      level: 'open',
      modifier: 1.0,
      topology: {
        tactical_analysis: 0.0,
        vulnerability: 0.0,
        power_dynamics: 0.0,
        self_as_construct: 0.0,
        relationships: 0.0,
        past_weakness: 0.0,
        mortality_grief: 0.0,
        existential_cost: 0.0,
      },
      sensitivity: 'balanced',
      wall_breaks_history: [],
    },
    entropy: {
      last_session_at: null,
      days_since_last: 0,
      last_decay_applied_at: null,
    },
    interaction: {
      total_messages: 0,
      total_sessions: 0,
      last_interaction_at: null,
      recent_delta_affection: 0,
      cumulative_delta: 0,
      recent_positive_at: [],
    },
  }
}

/**
 * Ensure the 2 character memory files exist under memory/global/character/.
 * Creates core.md, full.md, and state.json if they are missing.
 *
 * 2026-12-01：不再创建 thought.md——它此前只由 drift.ts/dream.ts 的模板拼句阶段写入
 * （随机挑词句拼成假的"内心独白"），那两个生成器已删除，没有任何写入方了。
 */
export async function ensureCharacterFiles(): Promise<void> {
  const fs = getFileSystem()
  const dir = await getCharacterDir()

  const hasDir = await fs.exists(dir)
  if (!hasDir) {
    await fs.mkdir(dir, { recursive: true })
  }

  const corePath = await join(dir, 'core.md')
  const exists = await fs.exists(corePath)
  if (exists) {
    return
  }

  const fullPath = await join(dir, 'full.md')
  const statePath = await join(dir, 'state.json')

  await Promise.all([
    fs.writeTextFile(corePath, CORE_MD_CONTENT),
    fs.writeTextFile(fullPath, FULL_MD_CONTENT),
    fs.writeTextFile(statePath, JSON.stringify(createDefaultState(), null, 2)),
  ])
}

/**
 * Load CharacterState from state.json.
 * Returns null if the file doesn't exist or is malformed.
 */
export async function loadCharacterState(): Promise<CharacterState | null> {
  try {
    const fs = getFileSystem()
    const dir = await getCharacterDir()
    const statePath = await join(dir, 'state.json')
    const raw = await fs.readTextFile(statePath)
    const parsed = JSON.parse(raw) as Record<string, unknown>
    if (typeof parsed.version !== 'number') {
      return null
    }
    return parsed as unknown as CharacterState
  } catch (e) {
    console.warn('[Character] load state failed:', e)
    return null
  }
}

/**
 * Serialize and write CharacterState to state.json.
 */
export async function saveCharacterState(state: CharacterState): Promise<void> {
  const fs = getFileSystem()
  const dir = await getCharacterDir()
  const statePath = await join(dir, 'state.json')
  const content = JSON.stringify(state, null, 2)
  await fs.writeTextFile(statePath, content)
}

/**
 * Initialize the character system:
 * 1. Ensure character files exist
 * 2. Load existing state or create default
 * 3. Save if default was created
 * Returns the resulting CharacterState.
 */
export async function initCharacterSystem(): Promise<CharacterState> {
  await ensureCharacterFiles()

  let state = await loadCharacterState()
  if (!state) {
    state = createDefaultState()
    await saveCharacterState(state)
  }

  return state
}

function extractPersonaSummary(prompt: string): string {
  const sentences = prompt.split(/[。！？\n]+/).filter(s => s.trim().length > 0)
  return sentences.slice(0, 3).join('。').trim()
}

function extractPersonaRules(prompt: string): string[] {
  const rules: string[] = [
    '永远以{name}的利益为先',
    '保护隐私安全',
    '不伪装成真实人类',
  ]
  const lines = prompt.split('\n')
  for (const line of lines) {
    const trimmed = line.trim()
    if (trimmed.startsWith('-') || trimmed.startsWith('·')) {
      const rule = trimmed.replace(/^[-·]\s*/, '')
      if (!rules.includes(rule)) rules.push(rule)
    }
  }
  return rules
}

function guessRoleDescription(prompt: string): string {
  const descriptors = ['助手', '伙伴', '朋友', '桌宠', '管家', '秘书', '向导', '老师', '妹妹']
  for (const d of descriptors) {
    if (prompt.includes(d)) return d
  }
  return '长期陪伴助手'
}

/**
 * 2026-12-01：不再维护 mirror.beliefs（mirror.ts 已删除，前端自造信念与 Anima
 * 记忆重复，且从未被 prompt/UI 读取）。本函数现在只做它真正有用户可见效果的
 * 那部分：重写 core.md 的身份锚点文本。
 */
export async function seedCharacterFromPersona(personaPrompt: string): Promise<void> {
  const fs = getFileSystem()
  const dir = await getCharacterDir()
  const corePath = await join(dir, 'core.md')

  const summary = extractPersonaSummary(personaPrompt)
  const rules = extractPersonaRules(personaPrompt)
  const roleDesc = guessRoleDescription(personaPrompt)
  const now = formatTimestamp()

  const identitySection = summary || `你是夜璃，{name}的${roleDesc}。`
  const rulesList = rules.map(r => `- ${r}`).join('\n')
  const coreContent = `---
version: 1
last_updated: ${now}
---

# 夜璃 · 核心人格

## 身份锚点
${identitySection}

## 当前状态
- 亲密度等级: [stranger|acquaintance|companion|bonded]
- 当前情绪: [emotion]
- 活跃会话数: [count]
- 上次交互: [timestamp]

## 活跃行为
根据亲密度等级调整的当前行为模式。

## 绝对规则
${rulesList}
`

  await fs.writeTextFile(corePath, coreContent)
}
