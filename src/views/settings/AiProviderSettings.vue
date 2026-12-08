<script setup lang="ts">
import { ref, watch, nextTick } from 'vue'
import { getErrorMessage } from '@/core/errors'
import { useRustConfig } from '@/composables/useRustConfig'
import { providerTestConnection, providerListModels, type ProbeErrorKind } from '@/api/provider'
import { setProviderApiKey } from '@/api/config'
import { isConfigDegradedError } from '@/api/rpc'
import { useConfirm } from '@/composables/useConfirm'
import type { ProviderInfo, ProviderConfig } from '@/types/config'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import { useSuccessFlash } from '@/composables/useSuccessFlash'

const emit = defineEmits<{
  saved: []
}>()

// 应用内通知弹窗（AppConfirmDialog 由父级 SettingsView 挂载，本组件同窗口可直接用）
// 原生 confirm() 在本应用**静默返回 true 且没有任何 UI**（判据见 tests/unit/nativeDialogBan.test.ts）
// ⇒ 删除引擎配置这种连带写配置的确认只能走这里。
const { confirm, notify: notifyDialog } = useConfirm()

/** 错误分类 → 弹窗标题（Rust classify_probe_failure 的 errorKind，2026-08-26 上架体验：
 * 失败必须弹窗说清是网络/API Key/Base URL/模型名/服务端哪里出了问题） */
const PROBE_ERROR_TITLES: Partial<Record<ProbeErrorKind, string>> = {
  network: '连接测试失败 · 网络问题',
  api_key: '连接测试失败 · API Key 问题',
  base_url: '连接测试失败 · Base URL 问题',
  model: '连接测试失败 · 模型名称问题',
  server: '连接测试失败 · 服务端问题',
  unknown: '连接测试失败',
}

/** apiKeyExists 为 true 时输入框显示的掩码哨兵值：48 个 ●，type=password 下渲染为 48 个圆点，
 * 呈现"已存密钥"的掩码效果；真实 key 永不下发前端（R3）。
 * 注意：所有出口（保存/测试/获取模型）必须剥离哨兵，防止 48 个 ● 被当作真实 key 写入密钥链 */
const API_KEY_MASK = '●'.repeat(48)

const aiProviders = ref<ProviderConfig[]>([
  { id: '1', name: '我的 DeepSeek', provider: 'deepseek', baseUrl: 'https://api.deepseek.com/v1', apiKey: '', modelName: 'deepseek-chat', apiKeyExists: false, temperature: null, thinkingLevel: '', maxTokens: null },
  { id: '2', name: '本地 Ollama', provider: 'ollama', baseUrl: 'http://localhost:11434/v1', apiKey: 'ollama', modelName: 'qwen2:7b', apiKeyExists: false, temperature: null, thinkingLevel: '', maxTokens: null }
])
const activeAiId = ref('1')
const currentEditAi = ref<ProviderConfig | null>(null)
/** 编辑页标题「新增引擎 / 编辑引擎」的依据：显式标记，不能靠 id 前缀猜。
 *  新建引擎的 id 本身就是 `ai_<timestamp>`，保存后再点「编辑」时 id 前缀不变，
 *  按前缀判断会让已存在的引擎永远显示成「新增引擎」。 */
const isNewAi = ref(false)
// 异步按钮成功态的短暂确认反馈（~1.5s）：key = 'save'（编辑页保存）/ 'test'（测试连通性）
const { flash, isFlashing } = useSuccessFlash()
const isTesting = ref(false)
const testResult = ref<{ status: 'idle' | 'success' | 'error', message: string }>({ status: 'idle', message: '' })
/** 防止 watch 在 editAi() 加载已保存数据时覆盖 baseUrl/modelName 为默认值 */
let _skipProviderWatch = false

// ── 获取支持的模型（GET /models → 下拉选择）──
const modelOptions = ref<string[]>([])
const manualModelInput = ref(false)
const isFetchingModels = ref(false)
const modelFetchError = ref('')

const resetModelState = () => {
  modelOptions.value = []
  manualModelInput.value = false
  modelFetchError.value = ''
}

const fetchSupportedModels = async () => {
  const ai = currentEditAi.value
  if (!ai || !ai.baseUrl) { modelFetchError.value = '请先填写 Base URL'; return }
  isFetchingModels.value = true
  modelFetchError.value = ''
  try {
    const result = await providerListModels({
      base_url: ai.baseUrl,
      api_key: ai.apiKey === API_KEY_MASK ? '' : ai.apiKey,
      provider: ai.provider,
      provider_id: ai.id,
    })
    if (result.ok && result.models && result.models.length > 0) {
      modelOptions.value = result.models
      manualModelInput.value = false
    } else {
      modelOptions.value = []
      // 分类弹窗（2026-08-26）：与测试连通性同一套错误分类，失败说清哪里错
      modelFetchError.value = result.message || '未获取到模型列表'
      void notifyDialog({
        title: (PROBE_ERROR_TITLES[result.errorKind ?? 'unknown'] ?? '获取模型列表失败').replace('连接测试失败', '获取模型列表失败'),
        message: modelFetchError.value,
      })
    }
  } catch (error: unknown) {
    modelFetchError.value = `获取模型列表失败: ${getErrorMessage(error)}`
    void notifyDialog({ title: '获取模型列表失败', message: modelFetchError.value })
  } finally {
    isFetchingModels.value = false
  }
}

watch(() => currentEditAi.value?.provider, (newProvider) => {
  if (!currentEditAi.value) return
  if (_skipProviderWatch) { _skipProviderWatch = false; return }
  if (newProvider === 'openai') { currentEditAi.value.baseUrl = 'https://api.openai.com/v1'; currentEditAi.value.modelName = 'gpt-3.5-turbo' }
  if (newProvider === 'anthropic') { currentEditAi.value.baseUrl = 'https://api.anthropic.com'; currentEditAi.value.modelName = 'claude-3-haiku-20240307' }
  if (newProvider === 'deepseek') { currentEditAi.value.baseUrl = 'https://api.deepseek.com/v1'; currentEditAi.value.modelName = 'deepseek-chat' }
  if (newProvider === 'ollama') { currentEditAi.value.baseUrl = 'http://localhost:11434/v1'; currentEditAi.value.modelName = 'qwen2:7b' }
  // 提供商切换后旧模型列表失效，回到手动输入
  modelOptions.value = []
  manualModelInput.value = false
})

// Base URL 变更后旧模型列表失效（列表来自变更前的端点）
watch(() => currentEditAi.value?.baseUrl, () => {
  modelOptions.value = []
  manualModelInput.value = false
})

const loadAiProviders = async () => {
  // ponytail: use getProviders() which calls config_get_providers (strips apiKey),
  // not config action=get which blocks "providers.list" via SENSITIVE_KEY_PREFIXES
  const savedList = await useRustConfig().getProviders().catch(() => [] as ProviderInfo[])
  if (savedList && savedList.length > 0) {
    aiProviders.value = savedList.map((p: ProviderInfo) => ({
      id: p.id, name: p.name, provider: p.provider,
      baseUrl: p.baseUrl, apiKey: '',  // api_key never sent to frontend (R3)
      modelName: p.modelName, apiKeyExists: p.apiKeyExists ?? false,
      temperature: p.temperature ?? null,
      thinkingLevel: p.thinkingLevel ?? '',
      maxTokens: p.maxTokens ?? null,
    }))
  }
  // 从持久化存储恢复上次选中的 AI 引擎
  const savedActiveId = await useRustConfig().get<string>('providers.activeId').catch(() => '')
  if (savedActiveId && aiProviders.value.some(p => p.id === savedActiveId)) {
    activeAiId.value = savedActiveId
  } else if (aiProviders.value.length > 0) {
    activeAiId.value = aiProviders.value[0].id
  }
  await loadToolExecConfig()
}

// ── 工具执行配置（Rust tool_loop 滑动窗口并发上限，默认 10 = deepseek-harness 同值）──
const maxParallelInput = ref('10')
const toolExecSaved = ref(false)
const toolExecError = ref('')
const loadToolExecConfig = async () => {
  const v = await useRustConfig().get<number>('ai.tool.maxParallel').catch(() => undefined)
  if (v !== undefined && v !== null) maxParallelInput.value = String(v)
}
const saveToolExecConfig = async () => {
  const n = Number(maxParallelInput.value)
  if (!Number.isFinite(n) || n < 1 || n > 64) {
    toolExecError.value = '取值范围 1-64'
    return
  }
  toolExecError.value = ''
  try {
    await useRustConfig().set('ai.tool.maxParallel', Math.round(n))
    toolExecSaved.value = true; setTimeout(() => toolExecSaved.value = false, 2000)
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现，此处仅提示未保存
    toolExecError.value = `保存失败: ${getErrorMessage(err)}`
  }
}
const saveAiProviders = async () => {
  try {
    await useRustConfig().setProviders(aiProviders.value)
    // 持久化当前选中的 AI 引擎 ID，避免重启后丢失选择
    await useRustConfig().set('providers.activeId', activeAiId.value)
    // 只在真正保存成功后确认；下面 catch 里的降级/失败路径绝不调 flash
    flash('save')
    emit('saved')
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现，此处用面板自带 testResult 通道呈现错误（不 flash、不 emit，绝不虚报保存成功）
    testResult.value = { status: 'error', message: `配置保存失败: ${getErrorMessage(err)}` }
  }
}
const createNewAi = () => { isNewAi.value = true; currentEditAi.value = { id: 'ai_' + Date.now(), name: '新建 AI 引擎', provider: 'openai', baseUrl: 'https://api.openai.com/v1', apiKey: '', modelName: '', apiKeyExists: false, temperature: null, thinkingLevel: '', maxTokens: null }; resetModelState() }
const editAi = (ai: ProviderConfig) => {
  isNewAi.value = false
  _skipProviderWatch = true
  // 已存密钥的引擎：注入掩码哨兵值，输入框显示 48 个圆点（原生 password 掩码效果）
  currentEditAi.value = { ...ai, apiKey: ai.apiKeyExists ? API_KEY_MASK : '' }
  testResult.value = { status: 'idle', message: '' }
  resetModelState()
  nextTick(() => { _skipProviderWatch = false })
}
/** 掩码哨兵交互：聚焦时清空哨兵让用户直接输入新 key；失焦未输入则恢复掩码显示 */
const onApiKeyFocus = () => {
  if (currentEditAi.value?.apiKey === API_KEY_MASK) currentEditAi.value.apiKey = ''
}
const onApiKeyBlur = () => {
  if (currentEditAi.value && !currentEditAi.value.apiKey && currentEditAi.value.apiKeyExists) currentEditAi.value.apiKey = API_KEY_MASK
}
const deleteAi = async (id: string) => {
  // 先查「最后一个」再看要不要问：旧顺序是先弹确认、确认后才发现不能删，
  // 用户点完「确定」才被告知删不掉。
  if (aiProviders.value.length <= 1) { await notifyDialog({ title: '不能删最后一个', message: '至少要保留一个 AI 配置哦！' }); return }
  const target = aiProviders.value.find(a => a.id === id)
  const ok = await confirm({
    title: '删除 AI 引擎配置',
    message: `将移除「${target?.name ?? id}」的连接参数（Base URL、模型名等）。API Key 存在系统密钥链里，不随本次删除清理。`,
    danger: true,
  })
  if (!ok) return
  aiProviders.value = aiProviders.value.filter(a => a.id !== id)
  if (activeAiId.value === id) activeAiId.value = aiProviders.value[0].id
  await saveAiProviders()
}
const confirmSaveEditAi = async () => {
  if (!currentEditAi.value) return
  const editId = currentEditAi.value.id
  // 归一化可选参数：空值统一为 null（Rust 端 None = 不发送该参数）
  // 温度设置已从 UI 移除，已存的温度值原样透传
  if (!currentEditAi.value.thinkingLevel) currentEditAi.value.thinkingLevel = null
  const rawMt: unknown = currentEditAi.value.maxTokens
  const mtNum = rawMt === null || rawMt === undefined || rawMt === '' ? NaN : Number(rawMt)
  currentEditAi.value.maxTokens = Number.isFinite(mtNum) && mtNum > 0 ? Math.floor(mtNum) : null
  // B8 回归修复：Rust set_providers 已忽略前端 apiKey，key 不再随 setProviders 走；
  // 用户新输入的非空 key 经独立 configSetProviderApiKey 写系统密钥链。
  // 掩码哨兵 = 密钥未改动，剥离后走原有"空 key = 保持密钥链不变"流程
  const typedKey = currentEditAi.value.apiKey === API_KEY_MASK ? '' : (currentEditAi.value.apiKey ?? '').trim()
  const index = aiProviders.value.findIndex(a => a.id === editId)
  if (index >= 0) aiProviders.value[index] = { ...currentEditAi.value!, apiKey: '' }
  else { aiProviders.value.push({ ...currentEditAi.value!, apiKey: '' }); activeAiId.value = editId }
  // 已写入列表：保存后留在编辑页时，它就是「已有引擎」了，标题随之变「编辑引擎」
  isNewAi.value = false
  await saveAiProviders()
  if (typedKey) {
    try {
      await setProviderApiKey(editId, typedKey)
      if (index >= 0) { aiProviders.value[index].apiKeyExists = true; aiProviders.value[index].apiKey = '' }
      // 保存成功后恢复掩码显示（效果与用户刚输入时一致），key 已进密钥链
      currentEditAi.value.apiKey = API_KEY_MASK
      testResult.value = { status: 'success', message: 'API Key 已保存到系统密钥链' }
    } catch (error: unknown) {
      testResult.value = { status: 'error', message: `API Key 保存失败: ${getErrorMessage(error)}` }
    }
  }
  // ponytail: 保存后留在编辑页，不退出 — 用户可继续修改或手动点"返回"
}
const testAiConnection = async () => {
  const ai = currentEditAi.value
  if (!ai || !ai.baseUrl) { testResult.value = { status: 'error', message: '请先填写 Base URL' }; return }
  if (!ai.modelName) { testResult.value = { status: 'error', message: '请先填写 Model' }; return }
  isTesting.value = true; testResult.value = { status: 'idle', message: '' }
  try {
    const result = await providerTestConnection({
      base_url: ai.baseUrl,
      api_key: ai.apiKey === API_KEY_MASK ? '' : ai.apiKey,
      model_name: ai.modelName,
      provider: ai.provider,
      provider_id: ai.id,
    })
    if (result.ok) {
      testResult.value = { status: 'success', message: result.message }
      flash('test')
    } else {
      // 分类弹窗（2026-08-26）：Rust 已分类 network/api_key/base_url/model/server，
      // 消息自带修复指引 + 服务端原始返回摘要；行内 testResult 保留短句兜底
      testResult.value = { status: 'error', message: result.message }
      void notifyDialog({
        title: PROBE_ERROR_TITLES[result.errorKind ?? 'unknown'] ?? '连接测试失败',
        message: result.message,
      })
    }
  } catch (error: unknown) {
    const msg = `连接测试失败: ${getErrorMessage(error)}`
    testResult.value = { status: 'error', message: msg }
    void notifyDialog({ title: '连接测试失败', message: msg })
  } finally {
    isTesting.value = false
  }
}

const UI_PLUS = '<svg viewBox="0 0 256 256"><line x1="40" y1="128" x2="216" y2="128" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="24"></line><line x1="128" y1="40" x2="128" y2="216" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="24"></line></svg>'
const UI_EDIT = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M92.7,216H48a8,8,0,0,1-8-8V163.3a7.9,7.9,0,0,1,2.3-5.6l120-120a8,8,0,0,1,11.4,0l44.6,44.6a8,8,0,0,1,0,11.4l-120,120A7.9,7.9,0,0,1,92.7,216Z"></path><line x1="136" y1="64" x2="192" y2="120" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line></svg>'
const UI_TRASH = '<svg viewBox="0 0 256 256"><line x1="216" y1="56" x2="40" y2="56" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="104" y1="104" x2="104" y2="168" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="152" y1="104" x2="152" y2="168" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M200,56V208a8,8,0,0,1-8-8H64a8,8,0,0,1-8-8V56"></path><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M168,56V40a16,16,0,0,0-16-16H104A16,16,0,0,0,88,40V56"></path></svg>'
const UI_SAVE = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M152,208V160a8,8,0,0,0-8-8H112a8,8,0,0,0-8,8v48Zm56-160V192a16,16,0,0,1-16,16H64a16,16,0,0,1-16-16V64A16,16,0,0,1,64,48H176l32,32Z"></path></svg>'

defineExpose({ loadAiProviders })
</script>

<template>
  <div class="settings-page">
    <div v-if="!currentEditAi" class="ai-list-view">
      <SettingsPageHeader title="AI 引擎管理" desc="添加和管理各个大语言模型服务商。">
        <template #actions>
          <button class="primary-btn outline flex-center-btn" @click="createNewAi">
            <span class="btn-icon" v-html="UI_PLUS"></span>新增
          </button>
        </template>
      </SettingsPageHeader>
      <div v-if="testResult.status === 'error'" class="test-result error">{{ testResult.message }}</div>
      <div class="provider-list">
        <div v-for="ai in aiProviders" :key="ai.id" :class="['provider-card', { active: activeAiId === ai.id }]">
          <div class="provider-info" @click="activeAiId = ai.id; saveAiProviders()">
            <div class="p-header">
              <span class="p-name">{{ ai.name }}</span>
              <span v-if="activeAiId === ai.id" class="active-badge">当前使用</span>
            </div>
            <div class="p-meta">{{ ai.provider.toUpperCase() }} | {{ ai.modelName }}</div>
          </div>
          <div class="provider-actions">
            <button class="action-pill-btn edit" @click.stop="editAi(ai)">
              <span class="btn-icon" v-html="UI_EDIT"></span> 编辑
            </button>
            <button v-if="aiProviders.length > 1" class="action-pill-btn delete" @click.stop="deleteAi(ai.id)">
              <span class="btn-icon" v-html="UI_TRASH"></span> 删除
            </button>
          </div>
        </div>
      </div>

      <div class="tool-exec-section">
        <h3>工具执行</h3>
        <div class="input-field">
          <label>并行工具调用上限 {{ toolExecSaved ? '已保存 ✓' : '' }}</label>
          <input type="number" min="1" max="64" step="1" v-model="maxParallelInput" @change="saveToolExecConfig" />
          <span v-if="toolExecError" class="field-hint error">{{ toolExecError }}</span>
          <span class="field-hint">模型一次发出多个只读工具调用（read/grep 等）时的最大同时执行数，范围 1-64，默认 10。危险或有状态工具始终串行执行，不受此项影响</span>
        </div>
      </div>
    </div>

    <div v-else class="ai-edit-view">
      <SettingsPageHeader :title="isNewAi ? '新增引擎' : '编辑引擎'">
        <template #actions>
          <button class="back-btn" @click="currentEditAi = null"> 返回 </button>
          <button
            class="primary-btn flex-center-btn"
            :class="{ 'is-confirmed': isFlashing('save') }"
            @click="confirmSaveEditAi"
          >
            <span class="btn-icon" v-html="UI_SAVE"></span> {{ isFlashing('save') ? '已保存 ✓' : '保存' }}
          </button>
        </template>
      </SettingsPageHeader>
      <div class="edit-form-card">
        <div class="input-field">
          <label>配置备注名称</label>
          <input type="text" v-model="currentEditAi.name" placeholder="例如: 我的 DeepSeek" />
        </div>
        <div class="input-field">
          <label>服务提供商 (Provider)</label>
          <select v-model="currentEditAi.provider">
            <option value="openai">OpenAI (GPT系列)</option>
            <option value="anthropic">Anthropic (Claude)</option>
            <option value="deepseek">DeepSeek (深度求索)</option>
            <option value="custom">自定义中转 API</option>
            <option value="ollama">Ollama (本地模型)</option>
          </select>
        </div>
        <div class="input-field">
          <label>请求代理地址 (Base URL)</label>
          <input type="text" v-model="currentEditAi.baseUrl" placeholder="https://api.openai.com/v1" />
        </div>
        <div class="input-field">
          <label>鉴权密钥 (API Key)</label>
          <input type="password" v-model="currentEditAi.apiKey" placeholder="sk-..." @focus="onApiKeyFocus" @blur="onApiKeyBlur" />
        </div>
        <div class="input-field">
          <label>模型代码 (Model)</label>
          <div class="model-field-row">
            <select
              v-if="modelOptions.length > 0 && !manualModelInput"
              v-model="currentEditAi.modelName"
              class="model-select"
            >
              <option
                v-if="currentEditAi.modelName && !modelOptions.includes(currentEditAi.modelName)"
                :value="currentEditAi.modelName"
              >{{ currentEditAi.modelName }}（当前值）</option>
              <option v-for="m in modelOptions" :key="m" :value="m">{{ m }}</option>
            </select>
            <input v-else type="text" v-model="currentEditAi.modelName" placeholder="例如: gpt-3.5-turbo" />
            <button class="model-fetch-btn" :disabled="isFetchingModels" @click="fetchSupportedModels">
              {{ isFetchingModels ? '获取中...' : '获取模型' }}
            </button>
          </div>
          <span v-if="modelFetchError" class="field-hint error">{{ modelFetchError }}</span>
          <span v-else-if="modelOptions.length > 0 && !manualModelInput" class="field-hint">
            已获取 {{ modelOptions.length }} 个模型，可直接下拉选择；需要手动填写？
            <a class="manual-link" @click.prevent="manualModelInput = true">切换为手动输入</a>
          </span>
        </div>
        <div class="input-field">
          <label>思考强度 (Thinking Level)</label>
          <select v-model="currentEditAi.thinkingLevel">
            <option value="">默认（不发送参数）</option>
            <option value="low">低</option>
            <option value="medium">中</option>
            <option value="high">高</option>
          </select>
          <span class="field-hint">OpenAI/中转 → reasoning_effort；Anthropic → thinking budget（低/中/高 ≈ 2048/8192/16384 tokens）。DeepSeek/Ollama 不支持，选择后将忽略</span>
        </div>
        <div class="input-field">
          <label>最大输出 Tokens</label>
          <input type="number" min="1" step="1" v-model="currentEditAi.maxTokens" placeholder="留空使用默认值" />
          <span class="field-hint">单次回复的最大输出长度；开启思考后 Anthropic 会自动抬高以保证正文空间</span>
        </div>
        <div class="test-section">
          <button
            class="test-btn"
            :class="{ 'is-confirmed': isFlashing('test') }"
            :aria-busy="isTesting"
            :disabled="isTesting"
            @click="testAiConnection"
          >
            {{ isTesting ? '请求中...' : '测试连通性' }}
          </button>
          <div v-if="testResult.status !== 'idle'" :class="['test-result', testResult.status]">{{ testResult.message }}</div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* ── 模型代码：输入/下拉 + 获取按钮 同行布局 ── */
.model-field-row {
  display: flex;
  gap: 8px;
  align-items: stretch;
}
.model-field-row input,
.model-field-row .model-select {
  flex: 1;
  min-width: 0;
}
.model-fetch-btn {
  flex-shrink: 0;
  padding: 6px 14px;
  border-radius: var(--radius-md);
  border: 0.5px solid var(--border-default);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
  font-size: 12px;
  font-family: inherit;
  white-space: nowrap;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.model-fetch-btn:hover:not(:disabled) {
  background: var(--interactive-hover);
  color: var(--text-primary);
}
.model-fetch-btn:disabled {
  opacity: 0.35;
  cursor: not-allowed;
}
.manual-link {
  color: var(--interactive-primary);
  cursor: pointer;
  text-decoration: underline;
}
.tool-exec-section {
  margin-top: 24px;
  padding-top: 20px;
  border-top: 1px solid var(--border-default);
}
.tool-exec-section h3 {
  font-size: 15px;
  font-weight: 600;
  color: var(--text-primary);
  margin-bottom: 4px;
}
.field-hint {
  display: block;
  margin-top: 4px;
  font-size: 11px;
  color: var(--text-tertiary);
  line-height: 1.5;
}
.field-hint.error {
  color: var(--clr-error);
}
</style>
