// src/core/chatRequest.ts — single ChatRequest construction entry point
import type { ChatRequest, ChatRequestMessage, ToolDefinition, ProviderInfo, PersonaConfig, FunctionToolDef } from '@/types/config'
import { getDelegationTools } from '@/core/persona/delegationBridge'
import { smartFilterSkills, buildSkillPrompt } from '@/core/SkillManager'
import type { AgentSkill } from '@/core/SkillManager'
import { resolvePersonaPrompt } from '@/core/persona/default'

// ⚠️ schema 必须与 Rust recall_tool_definitions（tools/recall_tool.rs）逐字对齐（跨端锚 drift_guard）：
// memory 由 Rust execute_recall_tool 执行，只认这里声明的参数。此前前端声明过 scope/scope_id/type 等
// 执行器不认的参数——LLM 按富 schema 调用时 Rust 会把整段 JSON 当 query（垃圾召回）。
// 2026-12-04：memory + history 收口为**单一回忆入口**（默认语义记忆，命中不足 / exact / session 自动并入
// 对话原文），前端不再注入 history（memory/historyTool.ts 已删；history 在 Rust 侧仅作不注入的兼容别名）。
const MEMORY_TOOL_DEFINITION: FunctionToolDef = {
  type: 'function',
  function: {
    name: 'memory',
    description: '回忆工具（唯一入口）：默认检索语义蒸馏记忆库——对过往对话提炼、去重、合并后的结论，适合回忆「用户的偏好、共同的决定、稳定的长期事实」，但可能不是原话。命中不足，或传了 exact:true / session / role / around 时，会自动并入「全量对话记录」逐字原文（跨会话，不去重、不摘要）。每条结果都带绝对日期与来源（source=memory 蒸馏记忆 / source=history 对话原文）。查找顺序：先看自己上下文里已有的消息，再调用本工具；要找回逐字原话、确认某句话是谁在什么时候说的，就传 exact:true。想看最近聊了什么，直接看上下文，不要调本工具。',
    parameters: {
      type: 'object',
      properties: {
        query: { type: 'string', description: '检索关键词（必填非空；找原文时建议 3 个字以上的实词）' },
        // default 5 = Rust 执行器真值 `retrieval::TOOL_DEFAULT_TOP_K`（2026-09-23 D2/A-1）
        limit: { type: 'number', default: 5, description: '每一路最多返回条数（默认 5；原文最多 50，带 around 时最多 5）' },
        exact: { type: 'boolean', description: 'true=强制并入对话原文检索，要逐字原话时用' },
        session: { type: 'string', description: '限定原文检索范围："all"=全部会话；"current"=仅当前会话；也可填具体 session id。传了就会并入原文检索' },
        role: { type: 'string', enum: ['user', 'assistant'], description: '只看某一方的原文（会并入原文检索）' },
        around: { type: 'number', default: 0, description: '为原文命中附带同会话前后各 N 条（默认 0；最大 3；非 0 时 limit 上限降为 5）' },
      },
      required: ['query'],
    },
  },
}

// 注：builtin 工具（read/write/bash/...共 37 个）由 Rust 单真相源注入
// （ai_chat/tools/mod.rs:913 builtin_tool_definitions → runtime/agent_loop.rs:351 注入），
// 前端不逐字镜像——旧 AGENT_TOOL_DEFINITIONS 已漂移过半（缺 task_*/ask/apply_patch/
// shell_env 等 19 个），2026-08-19 删除。前端只声明 memory（本文件），danger 由 dangerForTool 白名单标注。

// 与 Rust tool_loop::tool_danger_level 名称白名单保持同步
const SAFE_TOOL_NAMES = ['memory', 'history', 'read', 'grep', 'glob', 'websearch', 'todo', 'plan', 'task_list', 'task_get', 'task_output', 'skill', 'memory_write', 'task_wait', 'config_get', 'read_image', 'show_float', 'send_sticker']
function dangerForTool(name: string): 'safe' | 'confirm' | 'forbidden' {
  if (SAFE_TOOL_NAMES.includes(name)) return 'safe'
  return 'confirm'
}

// 人设层出处标注（落点 2，2026-09-15）。**只标出处，不写优先级声明**——原先标签后
// 带的「可覆盖风格与表达 / 不可覆盖安全边界、工具纪律、事实性要求」两句已于
// 2026-09-15 删除：它主动宣称"有一部分规则可以谈"，而模型无从区别哪段 system 文本
// 算"风格与表达"，反倒给注入留了抓手；后半句否定式列举对 LLM 也是弱约束。且它三档
// 无差别注入，而「工具纪律」在 pure（零工具）/ chat（工具收窄）两档是无对象的概念
// ——正是 harness_prompt 分档砍 ENV_FACTS / SAFETY 的同一判据。
// 优先级由运行准则的语义规则保证（harness_prompt.rs 的 SAFETY / SAFETY_MIN，三档在场）。
//
// ⚠️ 标签本身没有任何解析器，纯文本，**防不住注入**——人设里写一行 `</persona>`
// 就能伪造边界。真正的防线是运行准则「安全」节的语义规则：外部来源的内容一律
// 当数据。这里只起"划区块 + 出处标注"的作用。
const PERSONA_OPEN = '<persona source="user-editable">'
const PERSONA_CLOSE = '</persona>'

export interface ChatRequestOptions {
  sessionId: string
  userText: string
  aiList: ProviderInfo[]
  activeAiId: string
  persona: PersonaConfig | null
  workspacePath: string
  agentSkills: AgentSkill[]
  /** 是否包含工具定义，默认 true */
  includeTools?: boolean
  /** 额外的 system prompt 前缀，默认从 persona + 技能构建 */
  systemPromptOverride?: string
  /** Agent 模式：'chat' = 闲聊（工具集由 Rust 侧收窄）；'build' = 干活全量（默认）；
   * 'pure' = 纯粹（一问一答零工具） */
  agentMode?: 'chat' | 'build' | 'pure'
}

export async function buildChatRequest(opts: ChatRequestOptions): Promise<ChatRequest | null> {
  const aiConfig = opts.aiList.find(a => a.id === opts.activeAiId)
  if (!aiConfig) {
    console.error('[chatRequest] AI config not found:', opts.activeAiId)
    return null
  }

  let systemPrompt: string
  // 每轮随 userText 变化的内容（技能 SOP）不进系统消息，改走 system_prompt 字段——
  // Rust 侧把它归入历史之后的动态区（OpenAI: 末条 user 前的独立 system；Anthropic:
  // 合进末条 user 的 <system-reminder>）。留在系统消息里会随命中技能集合逐轮变化，
  // 导致 OpenAI/DeepSeek 按字节前缀匹配的缓存整段作废、Anthropic 的 persona 锚点失效。
  // 2026-09-15 从 persona 消息拆出（此前二者合成同一条 system，无法只移动技能）。
  let dynamicPrompt = ''
  if (opts.systemPromptOverride !== undefined) {
    systemPrompt = opts.systemPromptOverride
  } else {
    // 2026-08-19：移除 provider 前缀注入（原 OpenCode 模式 getProviderPrompt，按模型
    // ID 拼 "You are running on DeepSeek / Communication preferences..."）——全局
    // markdown/JSON 格式指令与 persona 角色风格冲突，闲聊模式下尤其多余。输出风格
    // 完全由 persona 决定；结构化输出由工具 schema 按需约束。
    const personaText = resolvePersonaPrompt(opts.persona?.prompt)
    systemPrompt = `${PERSONA_OPEN}\n${personaText}\n${PERSONA_CLOSE}`
    // 纯粹模式（2026-08-26）：干净纯粹——跳过技能 SOP 注入（无工具可调，
    // SOP 只会诱导模型尝试不存在的工具链路），仅保留 persona 风格
    if (opts.agentMode !== 'pure') {
      // 一次性构建全部命中技能的 SOP 段（逐个调用会为每个 skill 重复输出
      // 「## Agent Skill SOP」标题头，浪费 token 且结构混乱）
      dynamicPrompt += buildSkillPrompt(smartFilterSkills(opts.agentSkills, opts.userText))
    }
    // L2 目标提案格式约束（QA 2026-08-23）：模型不吐 [GOAL_PROPOSAL] 标记时提案卡
    // 无法渲染（goalProposal.ts 只认标记对），闲聊/纯粹模式无目标工具链路不注入
    if (opts.agentMode !== 'chat' && opts.agentMode !== 'pure') {
      systemPrompt += `\n\n## 目标提案协议\n仅当用户明确要求建立需要持续自主推进的长期目标时，在回复末尾独占一行输出提案（严格 JSON，勿加代码块围栏）：\n[GOAL_PROPOSAL]{"goal":"目标的一句话描述"}[/GOAL_PROPOSAL]\n此提案需用户确认。普通多步骤任务直接规划或委托执行，不因任务复杂就停在提案卡；同一任务已派发时不要再输出目标提案。`
    }
  }

  let tools: ToolDefinition[] = []
  // 闲聊模式（2026-08-19）：工具集由 Rust 侧统一收窄（chat_tool_definitions，
  // 单一真相源——前端不镜像定义，避免重蹈 AGENT_TOOL_DEFINITIONS 漂移覆辙），
  // 此处跳过前端注入（delegation/memory）防双份。
  // 纯粹模式（2026-08-26）：零工具——前端跳过注入，Rust turn_executor 清空全部并置 curated。
  const toolsSkipped = opts.agentMode === 'chat' || opts.agentMode === 'pure'
  if (opts.includeTools !== false && !toolsSkipped) {
    const delegationTools = await getDelegationTools()
    const allTools = [...delegationTools]
    // memory 执行在 Rust（anima 召回 + 对话原文融合），与前端 FTS5 可用性无关——
    // 此前 isFts5Available() 门控是前端执行时代的遗留，FTS5 不可用时错误禁用召回。
    allTools.push(MEMORY_TOOL_DEFINITION)
    tools = allTools.map((t) => ({
      name: t.function.name,
      description: t.function.description,
      input_schema: t.function.parameters,
      // 必须显式声明 danger_level：Rust 侧 serde default=Confirm，
      // memory 漏传会被误判 Confirm 而触发确认弹窗卡对话
      danger_level: dangerForTool(t.function.name),
    }))
  }

  // Prompt Cache 前缀稳定性：工作目录 + persona 在前（可缓存），当前时间（分钟级
  // 变化）仍排在前导区末尾——Rust turn.rs 会把含「当前时间」的块后移到历史之后
  // （Anthropic 路径合并进末条 user 消息），前端无需自行重排。
  // 星期感知（2026-08-16）：「今天是周末吗」「周五之前做完」类判断不再靠猜
  // 周末标注（2026-08-17）：日期→星期→是否周末的两跳推理直接给答案
  const now = new Date()
  const weekday = ['日', '一', '二', '三', '四', '五', '六'][now.getDay()]
  const weekend = now.getDay() === 0 || now.getDay() === 6 ? '（周末）' : '（工作日）'
  const timeStr = `${now.toLocaleDateString('zh-CN')} 星期${weekday}${weekend} ${now.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })}`
  const messages: ChatRequestMessage[] = [
    // 只留环境事实。原先内嵌的「## Windows 命令行须知」已并入运行准则的
    // ENV_FACTS 片段（Rust 侧 ai_chat/harness_prompt.rs）——同一内容不在两处重复，
    // 准则里那份还带工具映射表（只给禁令会导致模型瞎试 bash）。
    {
      role: 'system', content: `<env>\n工作目录: ${opts.workspacePath || ''}\n操作系统: Windows\n</env>`,
    },
    { role: 'system', content: systemPrompt },   // persona（含出处标注，稳定）+ 目标提案协议
    { role: 'system', content: `<env>\n当前时间: ${timeStr}\n</env>` },  // 动态，后置不破坏前缀
  ]
  // ↑ 运行准则块由 Rust 侧 runtime/turn.rs 插在这三条**之后**、历史之前
  //   （位置理由：缓存锚点取稳定区末块，准则放人设之后对 position/rposition
  //    两种锚点实现都不破坏；且靠后 = 离用户消息更近）。前端不注入准则——
  //    ChatRequest 还有 IM/隐藏回合等构造方，前端注入必然漏一半。

  // 历史**不在前端拼**：Rust turn.rs build_request 只取本数组的前导 system 块与末条 user，
  // 历史由 ContextManager（prompt_history_messages）持有——前端再塞历史只是被丢弃的死数据。

  // R3.2.3 #fix: the current user message MUST be appended after history.
  // Previously `opts.userText` was only used for skill filtering — it was
  // never added to `messages`. The first message of any session sent an
  // empty (system-only) message array to the LLM, which returned 400
  // InvalidRequest → frontend showed "大脑断网了".
  messages.push({ role: 'user', content: opts.userText })

  return {
    session_id: opts.sessionId || 'default',
    messages,
    // persona 已在 messages 中（第 3 条 system），Rust 侧向 system_prompt 追加记忆/压缩增量
    // （spec 2026-08-03 修复 persona 双发）。dynamicPrompt（技能 SOP）由此进入动态区，
    // 与记忆/压缩摘要同处历史之后——稳定前缀只剩 env + persona，缓存不再逐轮作废（2026-09-15）
    system_prompt: dynamicPrompt,
    provider: {
      id: aiConfig.id || '',
      name: aiConfig.name || '',
      provider: aiConfig.provider || '',
      baseUrl: aiConfig.baseUrl || '',
      modelName: aiConfig.modelName || '',
      apiKey: '',
    },
    tools,
    workspace_path: opts.workspacePath || '',
    temperature: opts.persona?.temperature ?? null,
    round: 0,
    // 模式标记：Rust turn_executor 据此处理——chat 替换为 chat_tool_definitions + curated，
    // pure 清空全部工具 + curated；build（含未传默认）走全量注入
    agent_mode: opts.agentMode ?? 'build',
  }
}
