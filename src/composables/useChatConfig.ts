// P2-1: extracted from useChat.ts — config loading, provider/workspace/skills/MCP refs
import { ref } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import { useConsole, type LogLevel } from '@/composables/useConsole'
import { exists, mkdir, BaseDirectory } from '@tauri-apps/plugin-fs'
import { appDataDir, join } from '@tauri-apps/api/path'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import type { PersonaConfig, McpConfig, ProviderInfo } from '@/types/config'
import { SKILLS_LIST_KEY, type AgentSkill } from '@/core/SkillManager'
import { resolvePersonaPrompt } from '@/core/persona/default'
import { isConfigDegradedError } from '@/api/rpc'

/** Agent 模式三态：chat=闲聊（安全工具子集）/ build=干活（全量）/ pure=纯粹（零工具） */
export type AgentModeValue = 'chat' | 'build' | 'pure'

export function useChatConfig() {
  const rc = useRustConfig()
  const { addLog } = useConsole()

  const sessionId = ref('default')
  const aiList = ref<ProviderInfo[]>([])
  const activeAiId = ref('')
  const persona = ref<PersonaConfig | null>(null)
  const workspacePath = ref('')
  const agentSkills = ref<AgentSkill[]>([])
  const mcpConfigs = ref<McpConfig[]>([])

  async function loadConfig() {
    const [_sid, aid, _p, providers, wp] = await Promise.all([
      rc.get<string>('session.activeId'),
      rc.get<string>('providers.activeId').catch((e: unknown) => {
        addLog('warning', 'Config_Load', `无法读取 activeId: ${e}`)
        return ''
      }),
      rc.get<PersonaConfig>('persona'),
      rc.getProviders().catch((e: unknown) => {
        addLog('error', 'Config_Load', `无法读取 providers: ${e}`)
        return [] as ProviderInfo[]
      }),
      rc.getWorkspacePath().catch((e: unknown) => {
        addLog('error', 'Config_Load', `无法读取 workspacePath: ${e}`)
        return ''
      }),
    ])
    sessionId.value = _sid ?? 'default'
    activeAiId.value = aid ?? ''
    aiList.value = providers
    await seedDefaultPersona(_p ?? null)
    workspacePath.value = wp ?? ''
    if (!activeAiId.value) {
      addLog('warning', 'Config_Load', 'activeAiId 为空，发送消息前请先配置 AI 引擎')
    }
    addLog('info', 'Config_Load', `已加载 ${providers.length} 个 AI 引擎, activeId='${activeAiId.value}'`)
  }

  // 仅更新空值或逐字匹配的旧内置人设，保留用户定制及温度。
  async function seedDefaultPersona(saved: PersonaConfig | null): Promise<void> {
    const prompt = resolvePersonaPrompt(saved?.prompt)
    if (saved?.prompt === prompt) {
      persona.value = saved
      return
    }
    const seeded: PersonaConfig = { ...saved, prompt }
    persona.value = seeded
    try {
      await rc.set('persona', seeded)
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[ChatConfig] 内置默认人设写入失败（非配置降级）:', err)
      }
      // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉；
      // 内存态已置默认人设，本窗口本次运行仍可用
    }
  }

  async function loadSkills() {
    agentSkills.value = (await rc.get<AgentSkill[]>(SKILLS_LIST_KEY)) ?? []
  }
  async function saveSkills() {
    try {
      await rc.set(SKILLS_LIST_KEY, agentSkills.value)
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[ChatConfig] 保存失败（非配置降级）:', err)
        return
      }
      // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
    }
  }
  async function loadMcpConfigs() {
    try { mcpConfigs.value = (await rc.getMcpConfigs()) ?? [] }
    catch (e) { addLog('warning', 'Config_Load', `MCP 配置读取失败: ${e}`); mcpConfigs.value = [] }
  }
  async function saveMcpConfigs() {
    try {
      await rc.setMcpConfigs(mcpConfigs.value)
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[ChatConfig] 保存失败（非配置降级）:', err)
        return
      }
      // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
    }
  }

  async function initYukiFolders() {
    try {
      if (!await exists('mcp_plugins', { baseDir: BaseDirectory.AppData })) {
        await mkdir('mcp_plugins', { baseDir: BaseDirectory.AppData, recursive: true })
      }
      addLog('system', 'FileSystem', `MCP 插件目录已就绪: ${await join(await appDataDir(), 'mcp_plugins')}`)
    } catch (e) { addLog('warning', 'FileSystem', String(e)) }
  }

  // ── Agent 模式（2026-08-19）：chat=闲聊（安全工具子集）/ build=干活（全量）──
  // 纯粹模式（2026-08-26，聊天室三态第三档）：pure=一问一答零工具，干净纯粹
  // 持久化于 chat.mode；默认 build 保持现状行为（静默切换工具集会让人困惑）
  const agentMode = ref<AgentModeValue>('build')

  async function loadAgentMode() {
    try {
      const v = await rc.get<string>('chat.mode')
      agentMode.value = v === 'chat' || v === 'pure' ? v : 'build'
    } catch {
      agentMode.value = 'build'
    }
  }

  async function setAgentMode(v: AgentModeValue) {
    agentMode.value = v
    try {
      await rc.set('chat.mode', v)
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[ChatConfig] 保存 agentMode 失败（非配置降级）:', err)
        return
      }
    }
  }

  async function initConfigSync(character: { onPersonaChange?: (prompt: string) => Promise<void>, isInitialized: { value: boolean } }, addLog: (level: LogLevel, tag: string, msg: string) => void | Promise<void>): Promise<UnlistenFn> {
    return listen<{ key: string }>(EVENT.CONFIG_CHANGED, async (event) => {
      const { key } = event.payload
      if (key === '*') {
        window.location.reload()
        return
      }
      if (key === 'session.activeId') {
        sessionId.value = (await rc.get('session.activeId')) ?? 'default'
      }
      if (key === 'persona') {
        persona.value = await rc.get('persona')
        if (persona.value?.prompt) {
          character.onPersonaChange?.(persona.value.prompt)?.catch?.(e => addLog('warning', 'PersonaSeed', String(e)))
        }
      }
      if (key === 'providers.list') {
        aiList.value = await rc.getProviders()
      }
      if (key === 'providers.activeId') {
        const aid = await rc.get<string>('providers.activeId')
        if (aid) activeAiId.value = aid
      }
      // ── 以下两键是 agent 可写配置（config_set / switch_mode 工具）的**回灌点** ──
      // 两者都是 per-window 模块态（agentMode / workspacePath 均为 ref），因此
      // 每个窗口都要各自注册这条监听（CLAUDE.md「多窗口 App — 模块级状态在每个
      // 窗口独立初始化」）。不回灌 = 配置写了等于没写。
      //
      // chat.mode（2026-09-15）：AI 经 switch_mode 工具切模式后回灌 agentMode。
      // 不回灌则下一回合 buildChatRequest 仍带旧 agent_mode，工具集不会变——
      // 而工具返回给 LLM 的话是"已切换"，模型会据此认为自己切成功了。
      if (key === 'chat.mode') {
        await loadAgentMode()
        addLog('info', 'Config_Sync', `模式已切换为 ${agentMode.value}（来自 config://changed）`)
      }
      // workspace.path（2026-09-15）：修复一处真实缺陷——本键此前**没有任何**监听方，
      // 而 useChat.ts 每回合都把它塞进 ChatRequest.workspace_path。于是 AI 用
      // config_set 改了工作目录后：落盘成功、config_get 读得到新值（AI 据此认为
      // 改成功了），但之后每一回合实际用的是旧目录——工具在旧目录里找不到它以为
      // 在新目录的文件。平台骗模型，比模型骗人更难查。
      if (key === 'workspace.path') {
        workspacePath.value =
          (await rc.getWorkspacePath().catch((e: unknown) => {
            addLog('warning', 'Config_Sync', `回灌 workspacePath 失败: ${e}`)
            return ''
          })) ?? ''
        addLog('info', 'Config_Sync', `工作目录已更新为 ${workspacePath.value || '(空)'}`)
      }
    })
  }

  return {
    sessionId, aiList, activeAiId, persona, workspacePath,
    agentSkills, mcpConfigs, agentMode,
    loadConfig, loadSkills, saveSkills, loadMcpConfigs, saveMcpConfigs,
    loadAgentMode, setAgentMode,
    initYukiFolders, initConfigSync,
  }
}
