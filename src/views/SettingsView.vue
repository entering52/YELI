<script setup lang="ts">
import { ref, watch, onMounted, onUnmounted, computed } from 'vue'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { useRustConfig } from '@/composables/useRustConfig'
import type { ThinkingDisplay } from '@/types/config'
import { isConfigDegradedError } from '@/api/rpc'
import { toggleMouseTracking as toggleMouseTrackingApi } from '@/api/mouse'
import { requestAppExit } from '@/api/window'
import { createWebviewWindow } from '@/composables/useWindowManager'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { WINDOW_SIZES } from '@/core/windowSizes'
import { perceptionGates, spontaneousGates } from '@/core/settingsGates'
// 记忆配色唯一来源（Q6(f)）：列表 orb 与星图节点同一函数，防两处手抄公式再次漂移
import { memoryOrbColor, memoryOrbBorder } from '@/core/memoryColor'
import { listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'
import WindowControls from '@/components/WindowControls.vue'
import { getErrorMessage } from '@/core/errors'
// 子组件
import PersonaSettings from './settings/PersonaSettings.vue'
import ThemeSettings from './settings/ThemeSettings.vue'
import ModelSettings from './settings/ModelSettings.vue'
import AiProviderSettings from './settings/AiProviderSettings.vue'
import MediaGenSettings from './settings/MediaGenSettings.vue'
import TtsSettings from './settings/TtsSettings.vue'
import ImSettings from './settings/ImSettings.vue'
import A2aSettings from './settings/A2aSettings.vue'
import EmotionLinkSettings from './settings/EmotionLinkSettings.vue'
import MemoryBookCard from './settings/MemoryBookCard.vue'
import PerceptionCareSettings from './settings/PerceptionCareSettings.vue'
import PerceptionCarePanel from './settings/PerceptionCarePanel.vue'
import PluginManagerView from './settings/PluginManagerView.vue'
import SkillSettings from './settings/SkillSettings.vue'
import McpSettings from './settings/McpSettings.vue'
import { settingsTabs } from './settings/settingsTabs'
import { clearAllMemories, clearAllDataAndReload } from './settings/clearAllActions'
import CollapsibleCard from '@/components/CollapsibleCard.vue'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import { useAnima } from '@/composables/useAnima'
import { animaDeleteMemory, animaRecall, animaExport } from '@/api/anima'
import { useDrag } from '@/composables/useDrag'
import { useConfirm } from '@/composables/useConfirm'
// 批 262 刀二：确认弹窗改由窗口外壳 App.vue 统一挂载（此处不再挂，否则同窗口双弹窗）
import type { RecalledMemory } from '@/api/anima'

// 应用内确认/通知对话框
const { confirm: confirmDialog, notify: notifyDialog } = useConfirm()

// 状态
const activeSettingsTab = ref('general')
const settingsLoaded = ref(false)  // 全局加载状态，防止开关从默认值滑向配置值

const workspacePath = ref('')

async function selectWorkspace() {
  const { open } = await import('@tauri-apps/plugin-dialog')
  const selected = await open({ directory: true, multiple: false })
  if (selected) {
    workspacePath.value = selected
    try {
      await useRustConfig().setWorkspacePath(selected)
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[settings] 保存工作区路径失败（非配置降级）:', err)
        return
      }
      // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
    }
  }
}

async function clearWorkspace() {
  workspacePath.value = ''
  try {
    await useRustConfig().setWorkspacePath('')
  } catch (err) {
    if (!isConfigDegradedError(err)) {
      console.error('[settings] 保存工作区路径失败（非配置降级）:', err)
      return
    }
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
  }
}

// 监听侧边栏切换
watch(activeSettingsTab, (newTab) => {
  if (newTab === 'emotionLink') {
    emotionLinkRef.value?.loadEnhancedScheduler()
    emotionLinkRef.value?.loadEmotionPrefix()
    emotionLinkRef.value?.loadEmotionBindings()
    emotionLinkRef.value?.fetchMotionsFromMain()
  }
}, { immediate: true })

// refs
const personaRef = ref<InstanceType<typeof PersonaSettings> | null>(null)
const themeRef = ref<InstanceType<typeof ThemeSettings> | null>(null)
const modelRef = ref<InstanceType<typeof ModelSettings> | null>(null)
const aiRef = ref<InstanceType<typeof AiProviderSettings> | null>(null)
const mediaRef = ref<InstanceType<typeof MediaGenSettings> | null>(null)
const ttsRef = ref<InstanceType<typeof TtsSettings> | null>(null)
const emotionLinkRef = ref<InstanceType<typeof EmotionLinkSettings> | null>(null)

// ── Anima 记忆系统 ──
const anima = useAnima()
const animaQuery = ref('')
const animaResults = ref<RecalledMemory[]>([])
const animaSearchLoading = ref(false)
const animaSearched = ref(false)
const animaLoading = ref(false)
const animaDreams = ref<string[]>([]) // 操作日志（反思/导出/清除的结果行；变量名沿用，梦境功能已下线）
const exporting = ref(false)
/** 事件订阅登记器（R47）：onMounted 链中逐条登记，onUnmounted 统一释放；
 *  竞态安全——卸载先于 listen resolve 时迟到的监听器立即释放 */
const listeners = createUnlistenRegistry()

// ── 语义嵌入状态 ──
const showEmbedderModal = ref(false)
const embedderModel = ref('hash')
const embedderSha256 = ref('')

const embedPillLabel = computed(() => {
  const s = anima.embedStatus.value
  if (!s) return '未知'
  switch (s.status) {
    case 'hash': return '哈希嵌入'
    case 'ready': return s.degraded ? '已降级' : '就绪'
    case 'reembedding': return '重嵌入中'
    case 'degraded': return '已降级'
    case 'error': return '错误'
    default: return s.status
  }
})
const embedPillTone = computed(() => {
  const s = anima.embedStatus.value
  if (!s) return 'neutral'
  switch (s.status) {
    case 'ready': return s.degraded ? 'warn' : 'ok'
    case 'reembedding': return 'busy'
    case 'hash': return 'neutral'
    default: return 'warn'
  }
})

async function doStartReembed() {
  try { await anima.startReembed() } catch (e) { console.error('启动重嵌入失败:', e) }
}
async function doStopReembed() {
  try { await anima.stopReembed() } catch (e) { console.error('停止重嵌入失败:', e) }
}
function openEmbedderModal() {
  embedderModel.value = anima.embedStatus.value?.kind ?? 'hash'
  showEmbedderModal.value = true
}
async function doSetEmbedder() {
  try {
    const resp = await anima.setEmbedder(embedderModel.value, embedderSha256.value.trim())
    showEmbedderModal.value = false
    if (embedderModel.value !== 'hash' && resp.degraded) {
      await notifyDialog({
        title: '嵌入模型不可用',
        message: `${embedderModel.value} 不可用（${resp.reason || '模型文件缺失'}），已降级为哈希嵌入。请放置模型文件后重试。`,
      })
    }
  } catch (e) { console.error('切换模型失败:', e) }
}

/// 列表 orb 配色：**必须**走 core/memoryColor.ts 的同一函数（2026-09-22，裁决 Q6(f)）——
/// 此处原先逐字手抄星图的 hue/sat 公式，且 lightness 与星图不同（60 vs 55），
/// 而文档 §13.6 把「星图和列表里同一条记忆是同一个颜色」称为视觉一致性的底线。
/// 附带收益：色盲分支（`anima.starmap.colorBlindSafe`）此前在列表侧完全缺失，现在一并生效。
function memoryOrbStyle(m: RecalledMemory) {
  const c = memoryOrbColor({
    valence: m.valence,
    arousal: m.arousal,
    retention: m.retention,
    colorBlind: starmapColorBlindSafe.value,
  })
  return {
    // 归档（潜意识）走虚线边框：形状维度承载归档语义。
    // **不动 opacity** —— 它已被 retention 占用为「鲜活度」，再叠归档系数会让两个语义混淆。
    borderLeft: memoryOrbBorder(c, m.is_archived),
    opacity: c.alpha,
  }
}

async function doAnimaRecall() {
  if (!animaQuery.value.trim()) return
  animaSearchLoading.value = true
  animaSearched.value = true
  try {
    animaResults.value = await animaRecall(animaQuery.value.trim(), 20)
  } catch (e) { console.error('回忆失败:', e) }
  finally { animaSearchLoading.value = false }
}

async function deleteAnimaMemory(id: string) {
  try {
    await animaDeleteMemory(id)
    animaResults.value = animaResults.value.filter(m => m.id !== id)
  } catch (e) { console.error('删除记忆失败:', e) }
}

async function doAnimaReflect() {
  animaLoading.value = true
  try {
    const text = await anima.reflect()
    animaDreams.value.unshift(`🪞 ${text}`)
  } catch (e) { console.error('反思失败:', e) }
  finally { animaLoading.value = false }
}

async function doClearAllMemories() {
  const outcome = await clearAllMemories({ confirm: confirmDialog, notify: notifyDialog })
  if (outcome !== 'cleared') return
  animaResults.value = []
  animaDreams.value.unshift('💤 所有记忆已清除')
  await anima.refreshStats()
}

async function doClearAllData() {
  await clearAllDataAndReload({ confirm: confirmDialog, notify: notifyDialog })
}

/** 导出全部活跃记忆（后端写 JSONL 文件，返回条数） */
async function doExportMemories() {
  exporting.value = true
  try {
    const { save } = await import('@tauri-apps/plugin-dialog')
    const path = await save({
      title: '导出记忆（JSONL）',
      defaultPath: `yeli-memories-${Date.now()}.jsonl`,
      filters: [{ name: 'JSONL', extensions: ['jsonl'] }],
    })
    if (!path) return // 用户取消
    const count = await animaExport(path)
    animaDreams.value.unshift(`📤 已导出 ${count} 条记忆 → ${path}`)
  } catch (e) {
    console.error('导出记忆失败:', e)
    animaDreams.value.unshift(`❌ 导出记忆失败: ${getErrorMessage(e)}`)
  } finally {
    exporting.value = false
  }
}

// ── Agent 工具开关（tools.confirmWrites，写类 fire-and-forget R5.4.3）──
// 2026-08-21：移除 tools.enabled 总开关——与日常/工作模式职责重叠（日常=安全子集、
// 工作=全量），且关闭会连带剥掉隐藏汇报/GoalStep 回合的安全工具，弊大于利。
// 2026-08-26：移除 sessionLoop.enabled 开关——B4 收口后 SessionLoop 是唯一对话
// 驱动器，常开（chat.mode 两档：日常/工作 覆盖了差异化场景）。
const agentConfirmWrites = ref(false)

// ── 命令行后端（exec.backend：git-bash 默认 | powershell）──
// 决定 AI 用哪个终端执行命令：Rust 侧据此互斥注入 bash（Git Bash）或 shell（PowerShell）工具，
// 同一回合绝不同时暴露。下一回合生效，无需重启。
type ExecBackendValue = 'git-bash' | 'powershell'
const execBackend = ref<ExecBackendValue>('git-bash')

// ── 桌宠交互（mouse_tracking.enabled，2026-08-22）──
// Rust toggle_mouse_tracking 单一入口：启停全局 poller + 持久化 + 广播
// input://mouse-move-toggle（hub/deskpet 的 Live2DManager 实时生效，无需重开窗口）
const mouseTrackingEnabled = ref(true)
async function onMouseTrackingChange(event: Event) {
  const checked = (event.target as HTMLInputElement).checked
  const prev = mouseTrackingEnabled.value
  mouseTrackingEnabled.value = checked
  try {
    await toggleMouseTrackingApi(checked)
  } catch (err) {
    if (isConfigDegradedError(err)) return  // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，保持乐观（本次运行生效）
    mouseTrackingEnabled.value = prev  // rollback
    console.error('[Settings] 鼠标追踪切换失败:', err)
  }
}

// ── 聊天显示开关（chat.showToolTrace / chat.thinkingDisplay，2026-08-16）──
// 工具轨迹显隐 + 思考过程三态（hidden/collapsed/expanded——旧 chat.showThinking 与
// chat.autoExpandThinking 两开关语义重叠，合并为一个三态选择）
const chatShowToolTrace = ref(true)
const chatThinkingDisplay = ref<ThinkingDisplay>('expanded')

// ── 环境感知（perception.*，具身智能阶段 2 · PR1）──
// Rust env-sampler 线程每 30s tick 重读配置自动生效，前端只落库无需额外通知；
// 总开关关 = 零采样（线程跳过全部 Win32 调用并清空快照）。2026-10-14 起总开关与主动观察默认开（前台应用/屏幕仍默认关）。
// PR2：proactive 主动观察——规则命中（离开返回/长专注）时夜璃默默记观察笔记
// 或发一次性轻气泡；产出不进对话（用户无感），深夜自动静默。
const perceptionEnabled = ref(true)
const perceptionFgEnabled = ref(true)
const perceptionTitleMode = ref<'app_only' | 'app_and_title'>('app_only')
const perceptionProactive = ref(true)
const perceptionScreen = ref(false)
// PR5：勿扰时段自定义（"HH:MM" 字符串；空 = 跟随节律深夜）+ 心境联动
const perceptionQuietStart = ref('')
const perceptionQuietEnd = ref('')
const perceptionMoodLink = ref(true)

/** 环境感知开关/模式——L6 修复（code review 2026-08-31）：
 *  保存失败回滚 ref（UI 与存储一致，绝不虚报已开启）；
 *  子开关由模板 :disabled 随总开关置灰（Rust 侧 fail-closed，总开关关闭时零采样）。 */
function saveWithRollback<T extends boolean | string | number>(key: string, val: T, r: { value: T }) {
  const prev = r.value
  r.value = val
  void saveAgentTools(key, val).then((ok) => {
    if (!ok) r.value = prev
  })
}
function onPerceptionChange(event: Event) {
  saveWithRollback('perception.enabled', (event.target as HTMLInputElement).checked, perceptionEnabled)
}
function onPerceptionFgChange(event: Event) {
  saveWithRollback('perception.foreground_window.enabled', (event.target as HTMLInputElement).checked, perceptionFgEnabled)
}
function onPerceptionTitleModeChange(mode: 'app_only' | 'app_and_title') {
  saveWithRollback('perception.foreground_window.title_mode', mode, perceptionTitleMode)
}
function onPerceptionProactiveChange(event: Event) {
  saveWithRollback('perception.proactive.enabled', (event.target as HTMLInputElement).checked, perceptionProactive)
}
function onPerceptionScreenChange(event: Event) {
  saveWithRollback('perception.screen.enabled', (event.target as HTMLInputElement).checked, perceptionScreen)
}
function onPerceptionQuietStartChange(event: Event) {
  saveWithRollback('perception.proactive.quiet_hours_start', (event.target as HTMLInputElement).value, perceptionQuietStart)
}
function onPerceptionQuietEndChange(event: Event) {
  saveWithRollback('perception.proactive.quiet_hours_end', (event.target as HTMLInputElement).value, perceptionQuietEnd)
}
function onPerceptionMoodLinkChange(event: Event) {
  saveWithRollback('perception.proactive.moodLink', (event.target as HTMLInputElement).checked, perceptionMoodLink)
}

/** 父子开关依赖（含「关怀挂主动观察」这类只能读 Rust 才知道的关系）——
 *  单一真相源在 `@/core/settingsGates`，模板只消费这里的结果，禁止手写 `!a || !b`。 */
const perceptionGate = computed(() =>
  perceptionGates({
    enabled: perceptionEnabled.value,
    foreground: perceptionFgEnabled.value,
    proactive: perceptionProactive.value,
  }),
)

// ── 自发想念（spontaneous.*，anima/spontaneous.rs，2026-08-31）──
// 泊松过程随机触发「突然想你了」：Rust 守护循环 60s tick 重读配置热生效，
// 前端只落库。深夜/睡眠窗硬静默 + 不应期 4h + 日限频 + 冗余闸门多重前置；
// 触发频率由贝叶斯后验自适应（主人常回应 → 略多想；常冷落 → 更克制，
// 钳制 [0.2, 3] 条/天）。所有路径都进聊天记录（source=spontaneous）。
const spontaneousEnabled = ref(true)
const spontaneousGrounding = ref(true)
const spontaneousMaxPerDay = ref(3)

function onSpontaneousChange(event: Event) {
  saveWithRollback('spontaneous.enabled', (event.target as HTMLInputElement).checked, spontaneousEnabled)
}
function onSpontaneousGroundingChange(event: Event) {
  saveWithRollback('spontaneous.perceiveGrounding', (event.target as HTMLInputElement).checked, spontaneousGrounding)
}
function onSpontaneousMaxChange(n: number) {
  saveWithRollback('spontaneous.maxPerDay', n, spontaneousMaxPerDay)
}

/** 自发想念节：子项可用性（grounding 另有跨节依赖，见 core/settingsGates.ts） */
const spontaneousGate = computed(() => spontaneousGates(spontaneousEnabled.value, perceptionEnabled.value))

/** 写类：返回是否落库成功（L6：perception 处理器据此回滚 UI）；CONFIG_UNAVAILABLE 由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）；非降级错误记录（fire-and-forget 不 rethrow） */
async function saveAgentTools(key: string, val: boolean | string | number): Promise<boolean> {
  try {
    await useRustConfig().set(key, val)
    return true
  } catch (err) {
    if (!isConfigDegradedError(err)) {
      console.error(`[Settings] 保存 ${key} 失败:`, err)
    }
    return false
  }
}

/** 命令行后端切换：保存失败回滚 ref（UI 与存储一致） */
function onExecBackendChange(value: ExecBackendValue) {
  saveWithRollback<ExecBackendValue>('exec.backend', value, execBackend)
}

/** 手动同步开关 ref（:checked 单向绑定不自更新）+ 落库 */
function onAgentToolChange(key: 'tools.confirmWrites', event: Event) {
  const checked = (event.target as HTMLInputElement).checked
  agentConfirmWrites.value = checked
  void saveAgentTools(key, checked)
}

/** 工具轨迹开关（同 onAgentToolChange 模式：手动同步 + fire-and-forget 落库） */
function onChatDisplayChange(key: 'chat.showToolTrace', event: Event) {
  const checked = (event.target as HTMLInputElement).checked
  chatShowToolTrace.value = checked
  void saveAgentTools(key, checked)
}

/** 思考过程三态（segmented 选择）：手动同步 + fire-and-forget 落库 */
function onThinkingDisplayChange(mode: ThinkingDisplay) {
  chatThinkingDisplay.value = mode
  void saveAgentTools('chat.thinkingDisplay', mode)
}

const openConsole = async () => {
  try {
    const consoleWin = await WebviewWindow.getByLabel(WINDOW_LABELS.consoleRoom)
    if (consoleWin) {
      // 统一恢复链（2026-08-26）：unminimize→show→focus；死句柄关掉重建
      try {
        await consoleWin.unminimize().catch((e) => { console.warn('[settings] 日志中心 unminimize 失败，继续走 show/focus:', e); })
        await consoleWin.show()
        await consoleWin.setFocus()
        return
      } catch (e) { console.warn('[settings] 日志中心句柄已死且 close 也失败：窗口既没恢复也没销毁，重建可能被拒:', e); await consoleWin.close().catch((e2) => { console.error('[settings] 日志中心 close 失败:', e2); }); }
    }
    // 走收口：restore 在 tauri://created 之后才执行（批次 247 —— 原先紧跟 new 的 restore
    // 跑在 Rust 注册 label 之前，日志实测 "窗口不存在（调用过早或 label 拼错）"，位置存档必丢）
    await createWebviewWindow(WINDOW_LABELS.consoleRoom, {
      url: '/', title: '夜璃 日志中心',
      ...WINDOW_SIZES.consoleRoom,
      decorations: true, transparent: false,
      resizable: true, center: true, visible: false,
    })
  } catch (e) { console.warn('获取日志窗口失败:', e) }
}

// ── 星图配置（`anima.starmap.*`，本窗口只关心两键）──
// `enabled=false` → 隐藏「记忆星图」入口（文档 §13.6 语义：设置页隐藏入口 + 窗口显示禁用提示）；
// `colorBlindSafe` → 列表 orb 与星图节点**共用**色盲配色（Q6(f) 的一致性要求，见 memoryOrbStyle）。
// 读类降级（CONFIG_UNAVAILABLE）时 configGet 返回 null → 保持文档默认值（enabled=true / 色盲关）。
const starmapEnabled = ref(true)
const starmapColorBlindSafe = ref(false)
async function refreshStarmapConfig() {
  const cfg = useRustConfig()
  try {
    const [enabled, cbSafe] = await Promise.all([
      cfg.get<boolean>('anima.starmap.enabled'),
      cfg.get<boolean>('anima.starmap.colorBlindSafe'),
    ])
    if (typeof enabled === 'boolean') starmapEnabled.value = enabled
    if (typeof cbSafe === 'boolean') starmapColorBlindSafe.value = cbSafe
  } catch { /* 读失败保持现值（不把用户配置打回默认） */ }
}
void refreshStarmapConfig()

/** v1.3 记忆星图 — 独立可视化窗口（透明圆角 + 深色画布 + 首帧后统一 show 防白闪） */
const openStarmap = async () => {
  try {
    const existing = await WebviewWindow.getByLabel(WINDOW_LABELS.animaStarmap)
    if (existing) {
      // 统一恢复链（2026-08-26）：unminimize→show→focus；死句柄关掉重建
      try {
        await existing.unminimize().catch((e) => { console.warn('[settings] 记忆星图 unminimize 失败，继续走 show/focus:', e); })
        await existing.show()
        await existing.setFocus()
        return
      } catch (e) { console.warn('[settings] 记忆星图句柄已死且 close 也失败：窗口既没恢复也没销毁:', e); await existing.close().catch((e2) => { console.error('[settings] 记忆星图 close 失败:', e2); }); }
    }
    // 同 openConsole：位置恢复由收口在 created 后统一执行，视图层不再自己抢跑
    const win = await createWebviewWindow(WINDOW_LABELS.animaStarmap, {
      url: '/', title: '夜璃 · 记忆星图',
      ...WINDOW_SIZES.animaStarmap,
      decorations: false, transparent: true,
      resizable: true, center: true, visible: false,
      shadow: false, // 玻璃圆角窗口：禁用系统阴影（对齐 hub/settings/chat 透明窗口）
    })
    setTimeout(() => { void win.setShadow(false).catch((e) => { console.warn('[settings] 记忆星图 setShadow(false) 失败，可能残留系统阴影边框:', e); }) }, 100)
  } catch (e) { console.warn('获取记忆星图窗口失败:', e) }
}

// ── 窗口控制 ──
const { startDrag } = useDrag()

// ── 退出 ──
const isExiting = ref(false)
async function exitApp() {
  if (isExiting.value) return
  isExiting.value = true
  try {
    await requestAppExit()
  } catch (error) {
    isExiting.value = false
    console.error('[settings] application exit failed:', error)
    await notifyDialog({ title: '退出未成功', message: '请重试退出夜璃。' })
  }
}

onMounted(async () => {
  // 批量读取常规开关（一次 RPC 取代 5+ 次串行 await，缩短开关默认值→持久化值的翻转窗口）
  const cfg = await useRustConfig().getBatch([
    'theme',
    'tools.confirmWrites',
    'exec.backend',
    'chat.showToolTrace',
    'chat.thinkingDisplay',
    'chat.showThinking',      // 旧开关迁移：readThinkingDisplay 同款回退链
    'chat.autoExpandThinking',
    'mouse_tracking.enabled',
    'perception.enabled',
    'perception.foreground_window.enabled',
    'perception.foreground_window.title_mode',
    'perception.proactive.enabled',
    'perception.proactive.quiet_hours_start',
    'perception.proactive.quiet_hours_end',
    'perception.proactive.moodLink',
    'perception.screen.enabled',
    'spontaneous.enabled',
    'spontaneous.perceiveGrounding',
    'spontaneous.maxPerDay',
  ])

  // Agent 工具开关：读类降级 null → 默认值兜底，不中止（R5.4.1）
  agentConfirmWrites.value = (cfg['tools.confirmWrites'] as boolean | null) ?? false
  execBackend.value =
    ((cfg['exec.backend'] as string | null) ?? 'git-bash') === 'powershell' ? 'powershell' : 'git-bash'

  // 聊天显示开关（读类降级同上；未配置 → 默认显示轨迹 + 思考展开；三态含旧开关迁移）
  chatShowToolTrace.value = (cfg['chat.showToolTrace'] as boolean | null) ?? true
  const td = cfg['chat.thinkingDisplay']
  chatThinkingDisplay.value =
    td === 'hidden' || td === 'collapsed' || td === 'expanded'
      ? td
      : cfg['chat.showThinking'] === false
        ? 'hidden'
        : cfg['chat.autoExpandThinking'] === false
          ? 'collapsed'
          : 'expanded'

  // 桌宠交互开关（读类降级 null → 默认开启兜底，R5.4.1）
  mouseTrackingEnabled.value = (cfg['mouse_tracking.enabled'] as boolean | null) ?? true

  // 环境感知（读类降级 null → 总开关/前台应用/主动观察默认开、屏幕视觉默认关兜底；title_mode 未知值回退 app_only）
  perceptionEnabled.value = (cfg['perception.enabled'] as boolean | null) ?? true
  perceptionFgEnabled.value = (cfg['perception.foreground_window.enabled'] as boolean | null) ?? true
  const ptm = cfg['perception.foreground_window.title_mode']
  perceptionTitleMode.value = ptm === 'app_and_title' ? 'app_and_title' : 'app_only'
  perceptionProactive.value = (cfg['perception.proactive.enabled'] as boolean | null) ?? true
  perceptionScreen.value = (cfg['perception.screen.enabled'] as boolean | null) ?? false
  perceptionQuietStart.value = (cfg['perception.proactive.quiet_hours_start'] as string | null) ?? ''
  perceptionQuietEnd.value = (cfg['perception.proactive.quiet_hours_end'] as string | null) ?? ''
  perceptionMoodLink.value = (cfg['perception.proactive.moodLink'] as boolean | null) ?? true

  // 自发想念（读类降级 null → enabled 开 / grounding 开 / 日限 3 兜底；
  // maxPerDay 非法值（<1 或 >6）由 Rust 侧钳制，前端展示原值即可）
  spontaneousEnabled.value = (cfg['spontaneous.enabled'] as boolean | null) ?? true
  spontaneousGrounding.value = (cfg['spontaneous.perceiveGrounding'] as boolean | null) ?? true
  const smd = cfg['spontaneous.maxPerDay']
  spontaneousMaxPerDay.value = typeof smd === 'number' && smd >= 1 && smd <= 6 ? smd : 3

  // 配置加载完成，显示开关（防止从默认值滑向配置值）
  settingsLoaded.value = true

  await Promise.all([
    themeRef.value?.loadTheme(),
    aiRef.value?.loadAiProviders(),
    mediaRef.value?.loadMediaConfig(),
    personaRef.value?.loadPersona(),
    modelRef.value?.loadModels(),
    ttsRef.value?.loadTtsConfig(),
    useRustConfig().getWorkspacePath().then(v => { workspacePath.value = v ?? '' }),
  ])

  // 启动 Anima 轮询
  anima.startPolling()
  anima.initEmbeddingEvents()
  anima.refreshEmbeddingStatus()

  // `*`（整窗清空）不在此处理：入口 `main.ts` 已为每扇窗监听它，同一份刷新不需要两个触发点。
  listeners.track(await listen<{ key: string }>(EVENT.CONFIG_CHANGED, async (event) => {
    // `theme` 不在这里处理：main.ts 的 initTheme() 已在每个窗口监听它
    //（clearConfigCache + applyTheme），这里再读一遍只会与那次读取抢先后顺序。
    // 星图配置热更新：`enabled` 决定入口按钮的显隐、`colorBlindSafe` 决定列表 orb 配色分支
    if (event.payload.key.startsWith('anima.starmap.')) await refreshStarmapConfig()
  }))

  // 鼠标追踪开关跨窗口同步：hub 菜单切换时经 input://mouse-move-toggle 广播，
  // 设置中心开关状态实时跟随（本窗口自身切换时事件回环无害——值一致）
  listeners.track(await listen<boolean>(EVENT.MOUSE_MOVE_TOGGLE, (event) => {
    mouseTrackingEnabled.value = event.payload !== false
  }))
})

onUnmounted(() => {
  anima.stopPolling()
  listeners.dispose()
})
</script>

<template>
  <div class="settings-container window-root">
    <!-- 自定义标题栏 -->
    <header class="top-bar">
      <div class="drag-region" @mousedown="startDrag"></div>
      <div class="top-bar-left">
        <span class="top-bar-title">夜璃 设置中心</span>
      </div>
      <div class="top-bar-right">
        <WindowControls close-action="hide" />
      </div>
    </header>

    <div class="settings-sidebar" role="navigation" aria-label="设置分类">
      <div class="sidebar-title">设置中心</div>
      <nav class="sidebar-nav" aria-label="设置分类">
      <button
        v-for="tab in settingsTabs"
        :key="tab.id"
        type="button"
        :aria-current="activeSettingsTab === tab.id ? 'page' : undefined"
        :class="['sidebar-item', { active: activeSettingsTab === tab.id }]"
        @click="activeSettingsTab = tab.id"
      >
        <span class="sb-icon" aria-hidden="true" v-html="tab.icon"></span> {{ tab.label }}
      </button>
      </nav>
      <div class="sidebar-footer">
        <button class="exit-btn" :disabled="isExiting" @click="exitApp">
          <svg viewBox="0 0 256 256" width="16" height="16"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M136,40V88a8,8,0,0,1-8,8H104a8,8,0,0,1-8-8V40a8,8,0,0,0-8-8H56a8,8,0,0,0-8,8V208a8,8,0,0,0,8,8H88a8,8,0,0,0,8-8V168a8,8,0,0,1,8-8h24a8,8,0,0,1,8,8v40a8,8,0,0,0,8,8h32a8,8,0,0,0,8-8V40a8,8,0,0,0-8-8H144A8,8,0,0,0,136,40Z"></path></svg>
          退出
        </button>
      </div>
    </div>

    <div class="settings-content">
      <!-- ConfigManager 降级 banner（R2.x：静态块置顶，随内容滚动） -->
      <ConfigDegradedBanner :fixed="false" />
      <div class="settings-page-inner">
        <!-- 常规 -->
        <div v-if="activeSettingsTab === 'general'" class="settings-page general-page">
          <div class="page-title">常规设置</div>
          <p class="page-desc">配置桌宠基础功能与系统行为。</p>

          <!-- Agent 工具（tools.confirmWrites 开关，写类 fire-and-forget R5.4.3；
               tools.enabled 已移除：日常/工作模式切换即工具权限的唯一开关） -->
          <div v-if="settingsLoaded" class="settings-section">
            <div class="section-label">AI 工具权限</div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">危险操作需确认</span>
                <div class="setting-desc">写文件、运行命令等高风险操作会先确认再执行。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :checked="agentConfirmWrites" @change="onAgentToolChange('tools.confirmWrites', $event)" />
                <span class="slider"></span>
              </label>
            </div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">命令行后端</span>
                <div class="setting-desc">AI 执行命令时使用的终端。Git Bash 支持完整 POSIX 语法（需已安装 Git for Windows）；PowerShell 使用系统自带的 Windows PowerShell。下一回合生效。</div>
              </div>
              <div class="seg-group">
                <button class="seg-btn" :class="{ active: execBackend === 'git-bash' }" @click="onExecBackendChange('git-bash')">Git Bash</button>
                <button class="seg-btn" :class="{ active: execBackend === 'powershell' }" @click="onExecBackendChange('powershell')">PowerShell</button>
              </div>
            </div>

            <div class="section-note">联网搜索会将查询发送到 Exa 服务。</div>
          </div>

          <!-- 聊天显示（chat.showToolTrace / chat.thinkingDisplay，2026-08-16） -->
          <div v-if="settingsLoaded" class="settings-section">
            <div class="section-label">聊天显示</div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">显示工具轨迹</span>
                <div class="setting-desc">聊天室显示工具调用气泡；关闭后更干净，工具仍执行。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :checked="chatShowToolTrace" @change="onChatDisplayChange('chat.showToolTrace', $event)" />
                <span class="slider"></span>
              </label>
            </div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">思考过程显示</span>
                <div class="setting-desc">仅影响聊天室展示，不影响模型实际推理。</div>
              </div>
              <div class="seg-group">
                <button class="seg-btn" :class="{ active: chatThinkingDisplay === 'hidden' }" @click="onThinkingDisplayChange('hidden')">隐藏</button>
                <button class="seg-btn" :class="{ active: chatThinkingDisplay === 'collapsed' }" @click="onThinkingDisplayChange('collapsed')">收起</button>
                <button class="seg-btn" :class="{ active: chatThinkingDisplay === 'expanded' }" @click="onThinkingDisplayChange('expanded')">展开</button>
              </div>
            </div>

          </div>

          <!-- 桌宠交互（mouse_tracking.enabled 视线跟随开关，2026-08-22） -->
          <div v-if="settingsLoaded" class="settings-section">
            <div class="section-label">桌宠交互</div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">鼠标追踪（视线跟随）</span>
                <div class="setting-desc">视线与头部平滑跟随鼠标，静止后缓缓回正。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :checked="mouseTrackingEnabled" @change="onMouseTrackingChange" />
                <span class="slider"></span>
              </label>
            </div>
          </div>

          <!-- 环境感知（perception.*，具身智能阶段 2 · PR1） -->
          <div v-if="settingsLoaded" class="settings-section">
            <div class="section-label">环境感知</div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">感知用户环境</span>
                <div class="setting-desc">默认开启：只在本地感知你是否在电脑前、电源与全屏状态；前台应用名由下一项单独控制（默认也开，标题仍不读）；关闭后零采样。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :checked="perceptionEnabled" @change="onPerceptionChange" />
                <span class="slider"></span>
              </label>
            </div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">感知前台应用</span>
                <div class="setting-desc">默认开启：只读你在用的应用名，**不读窗口标题**；选「应用名+标题」时标题也经隐私黑名单打码；隐私名单内只显示进程名。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :disabled="!perceptionGate.foreground" :checked="perceptionFgEnabled" @change="onPerceptionFgChange" />
                <span class="slider"></span>
              </label>
            </div>

            <!-- 挂在「感知前台应用」之下的细项（同名键前缀 perception.foreground_window.*） -->
            <div class="setting-subgroup">
              <div class="setting-row">
                <div class="setting-text">
                  <span class="setting-label">窗口标题</span>
                </div>
                <div class="seg-group">
                  <button class="seg-btn" :disabled="!perceptionGate.titleMode" :class="{ active: perceptionTitleMode === 'app_only' }" @click="onPerceptionTitleModeChange('app_only')">仅应用名</button>
                  <button class="seg-btn" :disabled="!perceptionGate.titleMode" :class="{ active: perceptionTitleMode === 'app_and_title' }" @click="onPerceptionTitleModeChange('app_and_title')">应用名+标题</button>
                </div>
              </div>
            </div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">屏幕观察（视觉感知）</span>
                <div class="setting-desc">每 5 分钟用视觉模型概括屏幕，只留一句话摘要；仅限你在此处开启。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :disabled="!perceptionGate.screen" :checked="perceptionScreen" @change="onPerceptionScreenChange" />
                <span class="slider"></span>
              </label>
            </div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">主动观察</span>
                <div class="setting-desc">默认开启：留意你回来、长时间专注等变化，记观察笔记或弹一次轻提醒；不进对话；随时可在此一键关闭。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :disabled="!perceptionGate.proactive" :checked="perceptionProactive" @change="onPerceptionProactiveChange" />
                <span class="slider"></span>
              </label>
            </div>

            <!-- 挂在「主动观察」之下（同名键前缀 perception.proactive.*；关怀事件唯一生产者
                 score_and_submit 也位于 Rust 侧 `if cfg.proactive` 块内 → 关怀同属此组） -->
            <div class="setting-subgroup">
              <div class="setting-row">
                <div class="setting-text">
                  <span class="setting-label">勿扰时段</span>
                  <div class="setting-desc">时段内暂停观察与提醒；支持跨午夜，留空则跟随昼夜节律。</div>
                </div>
                <div class="time-pair">
                  <input class="setting-input" type="time" :disabled="!perceptionGate.quietHours" :value="perceptionQuietStart" @change="onPerceptionQuietStartChange" />
                  <span class="time-sep">至</span>
                  <input class="setting-input" type="time" :disabled="!perceptionGate.quietHours" :value="perceptionQuietEnd" @change="onPerceptionQuietEndChange" />
                </div>
              </div>

              <div class="setting-row">
                <div class="setting-text">
                  <span class="setting-label">观察牵动情绪</span>
                  <div class="setting-desc">她注意到的变化会轻微牵动心情（幅度很小）。</div>
                </div>
                <label class="switch">
                  <input type="checkbox" :disabled="!perceptionGate.moodLink" :checked="perceptionMoodLink" @change="onPerceptionMoodLinkChange" />
                  <span class="slider"></span>
                </label>
              </div>

              <!-- 关怀（perception.care.*，PR-12）：总开关 + 8 项节奏参数 + 隐私明示（R65） -->
              <PerceptionCareSettings :disabled="!perceptionGate.care" />
            </div>

            <!-- 感知关怀（三条只读命令，PR-12）：今日统计 / 最近决策 / 延迟素材。
                 只读诊断面板——**不随父开关置灰**：正是「什么都没发生」时要靠它看原因。 -->
            <PerceptionCarePanel />
          </div>

          <!-- 自发想念（spontaneous.*，anima/spontaneous.rs） -->
          <div v-if="settingsLoaded" class="settings-section">
            <div class="section-label">自发想念</div>

            <div class="setting-row">
              <div class="setting-text">
                <span class="setting-label">让她偶尔主动想你</span>
                <div class="setting-desc">默认开启：偶尔主动发来一句消息，深夜不打扰，每天有上限，内容接着最近话题；随时可一键关闭。</div>
              </div>
              <label class="switch">
                <input type="checkbox" :checked="spontaneousEnabled" @change="onSpontaneousChange" />
                <span class="slider"></span>
              </label>
            </div>

            <div class="setting-subgroup">
              <div class="setting-row">
                <div class="setting-text">
                  <span class="setting-label">想念贴合当下</span>
                  <div class="setting-desc">主动消息结合你当下在做的事；需开启「感知用户环境」。</div>
                </div>
                <label class="switch">
                  <input type="checkbox" :disabled="!spontaneousGate.grounding" :checked="spontaneousGrounding" @change="onSpontaneousGroundingChange" />
                  <span class="slider"></span>
                </label>
              </div>

              <div class="setting-row">
                <div class="setting-text">
                  <span class="setting-label">每天最多</span>
                </div>
                <div class="seg-group">
                  <button
                    v-for="n in 6"
                    :key="n"
                    class="seg-btn"
                    :disabled="!spontaneousGate.maxPerDay"
                    :class="{ active: spontaneousMaxPerDay === n }"
                    @click="onSpontaneousMaxChange(n)"
                  >{{ n }} 条</button>
                </div>
              </div>
            </div>
          </div>

          <!-- 工作目录 -->
          <div class="settings-section">
            <div class="section-label">工作目录</div>
            <div class="setting-row">
              <input
                class="setting-input"
                :value="workspacePath"
                readonly
                placeholder="未设置 — 点击选择文件夹"
              />
              <button class="settings-action-btn" @click="selectWorkspace">选择</button>
              <button v-if="workspacePath" class="settings-action-btn" @click="clearWorkspace">清除</button>
            </div>
            <div class="section-note">设置后，MCP 工具将以此目录为工作根目录运行。</div>
          </div>
        </div>

        <!-- 模型管理 -->
        <ModelSettings v-show="activeSettingsTab === 'models'" ref="modelRef" />

        <!-- 人格设定 -->
        <PersonaSettings v-show="activeSettingsTab === 'persona'" ref="personaRef" />

        <!-- 主题 -->
        <ThemeSettings v-show="activeSettingsTab === 'theme'" ref="themeRef" />

        <!-- AI 引擎 -->
        <AiProviderSettings v-show="activeSettingsTab === 'ai'" ref="aiRef" />

        <!-- 媒体生成（文生图/图生图/多图合成 + 视频；密钥独立命令，永不进 config） -->
        <MediaGenSettings v-show="activeSettingsTab === 'media'" ref="mediaRef" />

        <!-- 语音合成 -->
        <TtsSettings v-show="activeSettingsTab === 'audio'" ref="ttsRef" />

        <ImSettings v-show="activeSettingsTab === 'im'" />

        <!-- A2A 服务（2026-08-21：Agent2Agent 协议服务端开关） -->
        <A2aSettings v-show="activeSettingsTab === 'a2a'" />

        <!-- 情绪动作联动 -->
        <EmotionLinkSettings v-show="activeSettingsTab === 'emotionLink'" ref="emotionLinkRef" />

        <!-- Skill 管理（2026-08-19 自聊天室 SkillPanel 迁入） -->
        <div v-if="activeSettingsTab === 'skills'" class="settings-page">
          <div class="page-title">Skill 管理</div>
          <p class="page-desc">编写夜璃的「行为说明书」——开启的 Skill 作为规则注入她的潜意识。</p>
          <SkillSettings />
        </div>

        <!-- MCP 节点（2026-08-19 自聊天室 McpPanel 迁入） -->
        <div v-if="activeSettingsTab === 'mcp'" class="settings-page">
          <div class="page-title">MCP 节点</div>
          <p class="page-desc">管理本地 MCP 技能节点——为夜璃接入文件系统、浏览器等外部工具进程。</p>
          <McpSettings />
        </div>

        <!-- 插件管理（2026-08-18：安装/审批/启停/卸载） -->
        <div v-if="activeSettingsTab === 'plugins'" class="settings-page">
          <div class="page-title">插件管理</div>
          <p class="page-desc">为夜璃扩展外部工具、技能与 hook——安装后逐项审批权限，AI 即可调用。</p>
          <PluginManagerView />
        </div>

        <!-- 记忆管理 -->
        <div v-if="activeSettingsTab === 'memory'" class="settings-page">
          <div class="page-title">记忆管理</div>
          <p class="page-desc">管理夜璃的 Anima 记忆系统——查看、搜索与反思。</p>

          <!-- ── 分区1：心境状态 ── -->
          <section class="memory-section">
            <h4 class="section-title">心境状态</h4>
            <div class="settings-section">
              <div class="section-divider" />
              <div class="section-label">🌗 此刻心境</div>
              <div class="mood-card">
                <span class="mood-label">{{ anima.mood.value.description }}</span>
                <span class="mood-meta">效价 {{ anima.mood.value.valence.toFixed(2) }} · 唤醒 {{ anima.mood.value.arousal.toFixed(2) }}</span>
              </div>
            </div>
          </section>

          <!-- ── 分区2：记忆数据 ── -->
          <section class="memory-section">
            <h4 class="section-title">记忆数据</h4>
            <!-- 统计概览 -->
            <div class="settings-section" v-if="anima.stats.value">
              <div class="section-divider" />
              <div class="section-label">📊 统计</div>
              <div class="about-card" style="margin-bottom:12px">
                <p style="margin:0">
                  活跃记忆: {{ anima.stats.value.active_count }} ·
                  潜意识: {{ anima.stats.value.subconscious_count }} ·
                  梦境感悟: {{ anima.stats.value.dream_insights }} ·
                  平均鲜活度: {{ (anima.stats.value.avg_retention * 100).toFixed(0) }}%
                </p>
              </div>
            </div>
            <!-- 记忆搜索 orb -->
            <div class="settings-section">
              <div class="section-divider" />
              <div class="section-label">搜索记忆</div>
              <div style="display:flex;gap:8px;margin-bottom:10px">
                <input class="setting-input" v-model="animaQuery" placeholder="输入关键词，让夜璃回忆..." @keyup.enter="doAnimaRecall()" />
                <button class="primary-btn" :disabled="animaSearchLoading" @click="doAnimaRecall()">
                  {{ animaSearchLoading ? '回忆中...' : '🔍 回忆' }}
                </button>
              </div>

              <div v-if="animaSearched && animaResults.length === 0" class="empty-state">
                没有找到相关的记忆
              </div>
              <div v-else-if="animaResults.length > 0" class="engine-list">
                <div
                  v-for="m in animaResults"
                  :key="m.id"
                  class="memory-orb"
                  :class="{ 'is-archived': m.is_archived }"
                  :style="memoryOrbStyle(m)"
                >
                  <div class="orb-content">
                    <span class="orb-text">{{ m.content }}</span>
                    <span class="orb-feeling">{{ m.feeling }}</span>
                  </div>
                  <div class="orb-meta">
                    <span>鲜活度 {{ (m.retention * 100).toFixed(0) }}%</span>
                    <span>回忆 {{ m.access_count }} 次</span>
                    <span>相关度 {{ (m.relevance * 100).toFixed(0) }}%</span>
                    <!-- 归档（潜意识）标识：与虚线边框、退后底色共同构成三重视觉编码。
                         title 说明「可被打捞但不因被想起而增强」——这是归档的核心语义 -->
                    <span
                      v-if="m.is_archived"
                      class="orb-archived-badge"
                      title="已沉入潜意识，仍可被回忆打捞（不因被想起而增强）"
                    >🌙 潜意识</span>
                    <span v-if="m.memory_type === 'Dream'" style="color:var(--accent)">✨ 梦中感悟</span>
                  </div>
                  <button class="action-pill-btn" style="position:absolute;top:8px;right:8px;font-size:10px" @click="deleteAnimaMemory(m.id)" title="删除此记忆">🗑</button>
                </div>
              </div>
            </div>
          </section>

          <!-- ── 分区3：语义引擎 ── -->
          <section class="memory-section">
            <h4 class="section-title">语义引擎</h4>
            <div class="settings-section">
              <div class="section-divider" />
              <div class="section-label">🧠 语义嵌入</div>
              <div class="embed-card">
                <div class="embed-head">
                  <span class="embed-pill" :class="`pill-${embedPillTone}`">{{ embedPillLabel }}</span>
                  <span v-if="anima.embedStatus.value" class="embed-meta">
                    {{ anima.embedStatus.value.kind }} · {{ anima.embedStatus.value.dim }} 维
                  </span>
                </div>
                <div v-if="anima.embedStatus.value?.degraded" class="embed-banner">
                  ⚠️ 语义模型不可用（{{ anima.embedStatus.value.reason || '未知原因' }}），已降级为哈希嵌入。请放置模型文件后重试。
                </div>
                <div v-if="anima.reembedProgress.value && anima.embedStatus.value?.status === 'reembedding'" class="embed-progress">
                  <div class="progress-track">
                    <div class="progress-fill" :style="{ width: `${anima.reembedProgress.value.percent}%` }" />
                  </div>
                  <span class="progress-text">
                    重嵌入中 {{ anima.reembedProgress.value.processed }}/{{ anima.reembedProgress.value.total }}（{{ anima.reembedProgress.value.percent.toFixed(0) }}%）
                  </span>
                </div>
                <div class="embed-actions">
                  <button class="primary-btn outline" :disabled="anima.embedderLoading.value || anima.embedStatus.value?.status === 'reembedding'" @click="doStartReembed()">
                    {{ anima.embedStatus.value?.status === 'reembedding' ? '重嵌入中...' : '🔄 重嵌入记忆' }}
                  </button>
                  <button class="primary-btn outline" :disabled="anima.embedStatus.value?.status !== 'reembedding'" @click="doStopReembed()">⏹ 停止</button>
                  <button class="primary-btn outline" @click="openEmbedderModal()">⚙️ 切换模型</button>
                </div>
              </div>
            </div>

            <!-- 切模型确认弹窗 -->
            <div v-if="showEmbedderModal" class="modal-overlay" @click.self="showEmbedderModal = false">
              <div class="modal-box">
                <div class="modal-title">切换语义嵌入模型</div>
                <p class="modal-desc">切换后需要重新嵌入全部记忆（后台执行，可随时停止）。</p>
                <label class="modal-label">模型</label>
                <select class="setting-input" v-model="embedderModel">
                  <option value="hash">hash（内置，无需模型文件）</option>
                  <option value="bge-small-zh">bge-small-zh-v1.5（512 维，需模型文件）</option>
                  <option value="gte-small-zh">gte-small-zh（需模型文件）</option>
                </select>
                <label class="modal-label">模型 sha256（可选，留空不校验）</label>
                <input class="setting-input" v-model="embedderSha256" placeholder="hex sha256 校验和" />
                <div class="modal-actions">
                  <button class="primary-btn outline" @click="showEmbedderModal = false">取消</button>
                  <button class="primary-btn" :disabled="anima.embedderLoading.value" @click="doSetEmbedder()">确定切换</button>
                </div>
              </div>
            </div>
          </section>

          <!-- ── 分区4：记忆册（含被遗忘权 / 已撤销恢复）── -->
          <section class="memory-section">
            <h4 class="section-title">记忆册</h4>

            <CollapsibleCard title="记忆册" icon="📒" desc="查看、置顶、更正、删除她记住的内容" :defaultOpen="false">
              <MemoryBookCard />
            </CollapsibleCard>
          </section>

          <!-- ── 分区5：数据管理 ── -->
          <section class="memory-section">
            <h4 class="section-title">数据管理</h4>
            <div class="settings-section">
              <div class="section-divider" />
              <div class="section-label">🪞 记忆操作</div>
              <div class="memory-actions">
                <div class="action-group">
                  <button class="primary-btn outline" :disabled="animaLoading" @click="doAnimaReflect()">
                    <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round"><path d="M128 32v40m0 112v40M32 128h40m112 0h40"/></svg>
                    自我反思
                  </button>
                  <button v-if="starmapEnabled" class="primary-btn outline" @click="openStarmap()">
                    <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round"><circle cx="128" cy="128" r="40"/><circle cx="200" cy="56" r="12"/><circle cx="56" cy="200" r="12"/><circle cx="200" cy="200" r="12"/><circle cx="56" cy="56" r="12"/></svg>
                    记忆星图
                  </button>
                </div>
                <div class="danger-group">
                  <button class="primary-btn outline" :disabled="exporting" @click="doExportMemories()">
                    <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round"><polyline points="176 88 128 40 80 88"/><line x1="128" y1="136" x2="128" y2="216"/><line x1="40" y1="216" x2="216" y2="216"/></svg>
                    {{ exporting ? '导出中...' : '导出记忆' }}
                  </button>
                  <button class="primary-btn danger outline" @click="doClearAllMemories()">
                    <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round"><path d="M216 56H40m136 0v152a8 8 0 0 1-8 8H88a8 8 0 0 1-8-8V56M96 56V40a8 8 0 0 1 8-8h48a8 8 0 0 1 8 8v16"/></svg>
                    清除全部记忆
                  </button>
                  <button class="primary-btn danger" @click="doClearAllData()">
                    <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round"><path d="M216 56H40m136 0v152a8 8 0 0 1-8 8H88a8 8 0 0 1-8-8V56M96 56V40a8 8 0 0 1 8-8h48a8 8 0 0 1 8 8v16"/></svg>
                    清除全部数据
                  </button>
                </div>
              </div>
              <div v-if="animaDreams.length > 0" class="dream-log">
                <div v-for="(d, i) in animaDreams" :key="i" class="dream-entry">{{ d }}</div>
              </div>
              <div v-else class="empty-state" style="padding:12px">暂无操作记录。</div>
            </div>
          </section>
        </div>

        <!-- 关于 -->
        <div v-if="activeSettingsTab === 'about'" class="settings-page about-page">
          <div class="about-panel">
            <div class="about-brand">
              <h1 class="about-title">夜璃 Yeli</h1>
              <span class="about-version">v1.1.3</span>
            </div>
            <p class="about-tagline">让 AI 更有温度，成为你的数字伙伴。</p>

            <div class="about-meta">
              <div class="about-meta-row"><span class="about-meta-label">应用</span><span class="about-meta-value">夜璃 AI 桌面伴侣</span></div>
              <div class="about-meta-row"><span class="about-meta-label">内核</span><span class="about-meta-value">Tauri 2 · Vue 3</span></div>
              <div class="about-meta-row"><span class="about-meta-label">角色渲染</span><span class="about-meta-value">Live2D · WebGL</span></div>
              <div class="about-meta-row"><span class="about-meta-label">记忆引擎</span><span class="about-meta-value">Anima</span></div>
            </div>

            <div class="about-actions">
              <button class="primary-btn outline" @click="openConsole">
                <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round"><polyline points="40 64 112 128 40 192"/><line x1="128" y1="200" x2="216" y2="200"/></svg>
                日志中心
              </button>
            </div>
          </div>

          <p class="about-footer">© 2026 夜璃 · 在每一个夜晚陪伴你</p>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.settings-container {
  display: flex;
  height: 100vh;
  background: var(--clr-surface-container-lowest);
  color: var(--text-primary);
  font-family: var(--font-family-primary);
  border-radius: 16px;
  overflow: hidden;
}

/* ── 自定义标题栏 ── */
.top-bar {
  position: absolute; top: 0; left: 0; right: 0; z-index: 10;
  height: 36px;
  display: flex; align-items: center; justify-content: space-between;
  padding: 0 12px;
  flex-shrink: 0;
}

.drag-region {
  position: absolute; inset: 0; z-index: 0;
  -webkit-app-region: drag;
}

.top-bar-left { display: flex; align-items: center; gap: 8px; z-index: 1; }

.top-bar-title {
  font-size: 12px; font-weight: 500;
  color: var(--text-secondary);
}

.top-bar-right { display: flex; align-items: center; z-index: 1; }

/* 窗口控制按钮样式统一在 WindowControls 组件（主界面同款去边框） */

/* ═══════════════════════════════════════════════════════════════════
   侧边栏
   ═══════════════════════════════════════════════════════════════════ */
.settings-sidebar {
  width: 200px;
  min-width: 200px;
  background: var(--clr-surface-container);
  backdrop-filter: blur(var(--glass-blur)) saturate(180%);
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(180%);
  border-right: 0.5px solid var(--border-default);
  padding: 36px 0 20px;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.sidebar-nav {
  min-height: 0;
  overflow-y: auto;
  /* 撑满「标题下分割线 → 页脚上分割线」之间的全部高度（内容不足时也不留空档）。
     只决定滚动区高度，不改变每个选项卡自身高度。
     ⚠️ 不要在这里加 scrollbar-gutter: stable：它会把滚动条宽度（--scrollbar-width）
     从内容盒里扣掉，使 .sidebar-item 的 width:100% 到不了侧栏右边缘；若再用
     calc(100% + 槽宽) 去补，槽宽经设备像素取整后可能小于名义值，反而溢出成横向滚动条。 */
  flex: 1;
}

.sidebar-title {
  padding: 0 20px 12px;
  font-size: 13px;          /* T1 */
  font-weight: 600;
  color: var(--text-primary);
  letter-spacing: 0.02em;
  border-bottom: 0.5px solid var(--border-subtle);
  margin-bottom: 4px;
}

.sidebar-item {
  appearance: none;
  border: 0;
  border-radius: 0;
  background: transparent;
  font-family: inherit;
  text-align: left;
  /* button 按 fit-content 收缩，必须显式撑满侧栏宽。
     内容盒宽 = 侧栏宽（导航不再预留滚动条槽），所以这里就是侧栏宽，无需再加 calc。 */
  width: 100%;
  box-sizing: border-box;
  flex-shrink: 0;
  padding: 8px 20px 8px 28px;
  cursor: pointer;
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;          /* T2 */
  font-weight: 400;
  color: var(--text-tertiary);
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  letter-spacing: -0.01em;
}

.sidebar-item:hover {
  background: var(--interactive-hover);
  color: var(--text-secondary);
}

.sidebar-item.active {
  background: var(--interactive-hover);
  color: var(--interactive-primary);
  font-weight: 500;
  /* 指示条即选项卡右边界：选项卡宽 = 侧栏宽，故 2px 边框天然贴齐侧栏右边缘。
     ⚠️ 不要再加 margin-right 负值外扩：那会让行宽超出滚动端口（哪怕 0.5px），
     导航里就会冒出横向滚动条。 */
  border-right: 2px solid var(--interactive-primary);
}

.sb-icon {
  width: 16px;
  height: 16px;
  display: flex;
  align-items: center;
  flex-shrink: 0;
  color: var(--icon-secondary);
}

.sidebar-item.active .sb-icon {
  color: var(--interactive-primary);
}

.sb-icon :deep(svg) {
  width: 100%;
  height: 100%;
}

/* ═══════════════════════════════════════════════════════════════════
   内容区
   ═══════════════════════════════════════════════════════════════════ */
.settings-content {
  flex: 1;
  overflow-y: auto;
  padding: 36px 32px 24px;
}

.settings-page-inner {
  max-width: 720px;
}

/* 页面标题 — T1 + Semibold，替代 h2 */
.page-title {
  margin: 0 0 4px;
  font-size: 13px;          /* T1 */
  font-weight: 600;
  color: var(--text-primary);
  letter-spacing: -0.01em;
}

.page-desc {
  margin: 0 0 20px;
  font-size: 11px;          /* T3 */
  font-weight: 400;
  /* 与下方「共享对比度层」（`.settings-container .page-desc`）同值：那条按层叠顺序恒压过
     本条（同为 0,2,0 但它在后），写 tertiary 只会让人以为这里是三级灰。别改回去。 */
  color: var(--text-secondary);
}

/* ═══════════════════════════════════════════════════════════════════
   常规设置 — Section 布局
   ═══════════════════════════════════════════════════════════════════ */
.settings-section {
  margin-bottom: 20px;
}

.section-divider {
  height: 0.5px;
  background: var(--border-subtle);
  margin: 12px 0 8px;
}

.section-label {
  font-size: 11px;          /* T3 */
  font-weight: 500;
  color: var(--text-tertiary);
  margin-bottom: 10px;
  letter-spacing: 0.02em;
}

.setting-row {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-bottom: 8px;
}

.setting-label {
  width: 100px;
  font-size: 12px;          /* T2 */
  font-weight: 400;
  color: var(--text-secondary);
  flex-shrink: 0;
}

/* 左侧文字列（标签 + 说明）：开关类设置行使用，替代固定宽度标签 */
.setting-text {
  flex: 1;
  min-width: 0;
}

.setting-text .setting-label {
  width: auto;
}

.setting-desc {
  font-size: 11px;
  /* 同 .page-desc：下方共享对比度层恒压过本条，这里写 secondary 才是实际渲染值。 */
  color: var(--text-secondary);
  margin-top: 3px;
  line-height: 1.5;
}

/* ═══════════════════════════════════════════════════════════════════
   常规设置页（.general-page）布局覆写
   单列分区：分区标题 + 「标签/说明居左 · 控件居右」；
   以留白与行内 padding 取代 hairline 分隔线，形成稳定扫描节奏。
   仅作用于常规页，其他页面沿用 Section 布局基线。
   ═══════════════════════════════════════════════════════════════════ */
.general-page .page-desc { margin-bottom: 0; }

.general-page .settings-section {
  margin-top: 26px;
  margin-bottom: 0;
}

.general-page .section-label {
  margin-bottom: 2px;
  font-weight: 600;
  letter-spacing: 0.06em;
}

.general-page .setting-row {
  gap: 16px;
  margin-bottom: 0;
  padding: 9px 0;
}

.general-page .setting-label {
  width: auto;
  flex: none;
  font-weight: 500;
}

.general-page .setting-desc { margin-top: 2px; }

/* 子项分组：左侧竖线导轨把「挂在上一行开关之下的设置」连成一组，
   让父子关系不靠猜——父开关关闭时整组控件置灰（文字仍可读，见 disabled 规则）。
   导轨只包「某一行的下级」，节根开关的直接子项保持齐平，避免整节右缩进。 */
.general-page .setting-subgroup {
  margin-left: 1px;
  padding-left: 15px;                 /* 合计 16px 缩进（4px 网格） */
  border-left: 0.5px solid var(--border-default);
}

/* 分区脚注：隐私 / 数据流向等一行补充说明 */
.general-page .section-note {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  line-height: 1.5;
  margin-top: 2px;
}

/* 勿扰时段：起止时间成组右置，与开关/分段控件右缘对齐 */
.general-page .time-pair {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}
.general-page .time-pair .setting-input {
  flex: none;
  width: 96px;
  text-align: center;
}
.general-page .time-sep {
  color: var(--text-tertiary);
  font-size: 12px;          /* T2 */
}

/* 勿扰时段（父开关关闭时）置灰但保留可见内容——用户要看得到自己设过什么 */
.general-page .setting-input:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

/* 三态分段选择器（思考过程显示方式：隐藏 / 收起 / 展开） */
.seg-group {
  display: inline-flex;
  border: 0.5px solid var(--border-subtle);
  border-radius: 8px;
  overflow: hidden;
}
.seg-btn {
  padding: 4px 14px;
  font-size: 12px;          /* T2 */
  background: transparent;
  color: var(--text-secondary);
  border: none;
  cursor: pointer;
  transition: background 0.15s cubic-bezier(0.4, 0, 0.2, 1), color 0.15s;
}
.seg-btn + .seg-btn { border-left: 0.5px solid var(--border-subtle); }
.seg-btn.active {
  background: var(--interactive-primary);
  color: var(--text-on-accent);
  font-weight: 500;
}
.seg-btn:not(.active):hover { background: var(--btn-glass-hover); }
/* 置灰：必须在上面 hover 规则**之后**——两者特异性相同（0,3,0），靠顺序取胜。
   放前面会被 hover 覆盖，表现为"看着能点"。 */
.seg-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}
.seg-btn:disabled:hover { background: transparent; }

.setting-input {
  flex: 1;
  /* background-color（非 background 简写）：保住全局 select 基线的自绘箭头 */
  background-color: var(--input-bg);
  border: 0.5px solid var(--input-border);
  color: var(--input-text);
  padding: 6px 12px;
  border-radius: 8px;       /* radius-sm */
  font-size: 12px;          /* T2 */
  font-family: inherit;
  outline: none;
  transition: border-color 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

/* select 变体：padding 简写吃掉全局基线的右侧让位，单独补回（箭头区） */
select.setting-input {
  padding-right: 26px;
}

.setting-input:focus {
  border-color: var(--border-focus);
  box-shadow: var(--interactive-focus);
}

.setting-input::placeholder {
  color: var(--input-placeholder);
}

/* ── 设置操作按钮（工作目录选择/清除等）── */
.settings-action-btn {
  padding: 4px 10px;
  border: 0.5px solid var(--border-default);
  border-radius: 8px;
  background: var(--interactive-hover);
  color: var(--text-secondary);
  font-size: 11px;
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}
.settings-action-btn:hover:not(:disabled) {
  background: var(--interactive-pressed);
  color: var(--text-primary);
}
.settings-action-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

/* ═══════════════════════════════════════════════════════════════════
   侧边栏底部
   ═══════════════════════════════════════════════════════════════════ */
.sidebar-footer {
  margin-top: auto;
  padding: 12px 16px 8px;
  border-top: 0.5px solid var(--border-subtle);
}

.exit-btn {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 8px;
  border-radius: 10px;
  border: 0.5px solid var(--border-default);
  background: transparent;
  color: var(--text-tertiary);
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.exit-btn:hover {
  color: var(--status-danger);
  border-color: rgba(212, 122, 122, 0.3);
  background: rgba(212, 122, 122, 0.06);
}

/* ═══════════════════════════════════════════════════════════════════
   关于页（面板式规格页：品牌行 + 规格列表 + 操作区）
   ═══════════════════════════════════════════════════════════════════ */
.about-page {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 16px;
  padding-top: 32px;
  overflow-y: auto;
}

.about-panel {
  width: min(100%, 420px);
  padding: 24px;
  border-radius: var(--radius-2xl);
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  box-shadow:
    inset 0 0.5px 0 var(--glass-highlight),
    var(--glass-shadow);
}

.about-brand {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
}

.about-title {
  margin: 0;
  font: var(--text-display-lg-mobile);
  letter-spacing: -0.02em;
  color: var(--clr-on-surface);
  text-wrap: balance;
}

.about-version {
  display: inline-flex;
  align-items: center;
  padding: 3px 12px;
  border-radius: var(--radius-full);
  background: var(--yeli-accent-soft);
  color: var(--yeli-text-accent);
  font-size: 11px;          /* T3 */
  font-weight: 600;
  letter-spacing: 0.08em;
}

.about-tagline {
  margin: 8px 0 0;
  font-size: 13px;          /* T1 */
  line-height: 20px;
  color: var(--text-secondary);
}

.about-meta {
  margin-top: 24px;
  border-top: 0.5px solid var(--border-subtle);
}

.about-meta-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 0;
}

.about-meta-row + .about-meta-row {
  border-top: 0.5px solid var(--border-subtle);
}

.about-meta-label {
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  letter-spacing: 0.04em;
}

.about-meta-value {
  font-size: 12px;          /* T2 */
  font-weight: 500;
  color: var(--text-primary);
}

.about-actions {
  display: flex;
  justify-content: flex-end;
  margin-top: 16px;
  padding-top: 16px;
  border-top: 0.5px solid var(--border-subtle);
}

.memory-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 12px;
}
.memory-actions .action-group {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  width: 100%;
}
.memory-actions .danger-group {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  padding-top: 8px;
  border-top: 0.5px solid var(--border-subtle);
  width: 100%;
}

.about-footer {
  margin: 0;
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  letter-spacing: 0.04em;
}

/* ═══════════════════════════════════════════════════════════════════
   关于页（旧样式保留兼容）
   ═══════════════════════════════════════════════════════════════════ */
.about-card {
  background: var(--clr-surface-container);
  backdrop-filter: blur(var(--glass-blur)) saturate(180%);
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(180%);
  border: 0.5px solid var(--border-default);
  border-radius: 16px;      /* radius-xl */
  padding: 20px;
  box-shadow:
    inset 0 0.5px 0 var(--glass-highlight),
    var(--glass-shadow);
}

.about-card p {
  margin: 8px 0;
  font-size: 12px;          /* T2 */
  color: var(--text-secondary);
}
</style>

<!-- ═══════════════════════════════════════════════════════════════════
 全局设置面板样式（非 scoped — 透传到子组件）
 所有组件通过此块消费夜璃语义 Token
 ═══════════════════════════════════════════════════════════════════ -->
<style>
/* Shared contrast and keyboard adaptation; child layouts retain their own styles. */
.settings-container .settings-sidebar { overflow: hidden; }
.settings-container .settings-content { min-width: 0; }
.settings-container .sidebar-item:not(.active),
.settings-container .page-desc,
.settings-container .setting-desc { color: var(--text-secondary); }
.settings-container .primary-btn:not(.outline):not(.danger) { background: var(--interactive-primary); color: var(--text-on-accent); border-color: transparent; }
.settings-container :is(button, input, select, textarea, [role=button]):focus-visible { outline: 2px solid var(--border-focus); outline-offset: 3px; }
.settings-container .card-actions { flex-wrap: wrap; }
/* ── 页面通用 ── */
.page-header-flex {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 20px;
  gap: 16px;
}

.header-with-back {
  display: flex;
  align-items: center;
  gap: 12px;
}

.back-btn {
  background: transparent;
  border: 0.5px solid var(--border-default);
  color: var(--text-tertiary);
  padding: 6px 12px;
  border-radius: var(--radius-md);
  cursor: pointer;
  font-size: 11px;          /* T3 */
  font-family: inherit;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.back-btn:hover {
  color: var(--text-primary);
  background: var(--interactive-hover);
}

.flex-center-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
}

.btn-icon {
  width: 16px;
  height: 16px;
  display: flex;
  align-items: center;
}

.btn-icon svg {
  width: 100%;
  height: 100%;
}

.divider-line {
  height: 0.5px;
  background: var(--border-subtle);
  margin: 12px 0 8px;
}

/* ── 输入域 ── */
.input-field {
  margin-bottom: 12px;
}

.input-field label {
  display: block;
  font-size: 11px;          /* T3 */
  font-weight: 400;
  color: var(--text-tertiary);
  margin-bottom: 6px;
}

.input-field input[type="text"],
.input-field input[type="password"],
.input-field input[type="number"],
.input-field input[type="email"],
.input-field select,
.input-field textarea {
  width: 100%;
  background-color: var(--input-bg);
  border: 0.5px solid var(--input-border);
  color: var(--input-text);
  padding: 6px 12px;
  border-radius: var(--radius-md);
  font-size: 12px;          /* T2 */
  font-family: inherit;
  outline: none;
  box-sizing: border-box;
  transition: border-color 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

/* 数字输入：隐藏原生 spinner，与其他输入域视觉统一 */
.input-field input[type="number"]::-webkit-outer-spin-button,
.input-field input[type="number"]::-webkit-inner-spin-button {
  -webkit-appearance: none;
  margin: 0;
}

.input-field input[type="number"] {
  -moz-appearance: textfield;
  appearance: textfield;
}

/* 下拉框：外观/自绘箭头/option 弹层底色由 yeli-tokens.css 全局 select 基线
   统一提供（2026-08-26），此处仅补右侧让位（padding 简写覆盖基线 26px） */
.input-field select {
  padding-right: 30px;
}

.input-field input:hover,
.input-field select:hover,
.input-field textarea:hover {
  border-color: var(--border-default);
}

.input-field input:focus,
.input-field select:focus,
.input-field textarea:focus {
  border-color: var(--border-focus);
  box-shadow: var(--interactive-focus);
}

.input-field input::placeholder,
.input-field textarea::placeholder {
  color: var(--input-placeholder);
}

.flex-label {
  display: flex;
  justify-content: space-between;
  align-items: center;
}

.val-badge {
  font-size: 11px;          /* T3 */
  font-weight: 500;
  color: var(--interactive-primary);
  background: var(--settings-item-active-bg);
  padding: 2px 8px;
  border-radius: var(--radius-md);
}

.large-textarea {
  min-height: 140px;
  resize: vertical;
  font-family: inherit;
  line-height: 1.6;
}

.persona-container {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.flex-grow {
  flex: 1;
}

.theme-slider {
  width: 100%;
  accent-color: var(--interactive-primary);
}

.range-marks {
  display: flex;
  justify-content: space-between;
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
  margin-top: 2px;
}

/* ── 按钮 ── */
.primary-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 16px;
  border-radius: var(--radius-md);
  border: none;
  cursor: pointer;
  font-size: 12px;          /* T2 */
  font-weight: 500;
  font-family: inherit;
  background: var(--interactive-primary);
  color: var(--text-on-accent);
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.primary-btn.outline {
  background: transparent;
  border: 0.5px solid var(--interactive-primary);
  color: var(--interactive-primary);
}

.primary-btn.outline:hover {
  background: var(--interactive-hover);
}

.primary-btn.danger {
  background: var(--clr-error);
  color: var(--clr-on-error);
  border-color: transparent;
}
.primary-btn.danger:hover {
  filter: brightness(1.12);
}
.primary-btn.danger.outline {
  background: transparent;
  border: 0.5px solid var(--clr-error);
  color: var(--clr-error);
}
.primary-btn.danger.outline:hover {
  background: var(--clr-error-container);
}

.primary-btn:active {
  transform: scale(0.97);
}

.test-section {
  margin-top: 16px;
  display: flex;
  align-items: center;
  gap: 12px;
}

.test-btn {
  padding: 6px 16px;
  border-radius: var(--radius-md);
  border: 0.5px solid var(--border-default);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
  font-size: 12px;          /* T2 */
  font-family: inherit;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.test-btn:hover {
  background: var(--interactive-hover);
  color: var(--text-primary);
}

.test-btn:disabled {
  opacity: 0.35;
  cursor: not-allowed;
}

.test-result {
  font-size: 11px;          /* T3 */
  padding: 4px 10px;
  border-radius: var(--radius-md);
}

.test-result.success {
  background: rgba(34, 197, 94, 0.12);
  color: var(--status-success);
}

.test-result.error {
  background: rgba(239, 68, 68, 0.12);
  color: var(--status-danger);
}

.edit-form-card {
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-lg);
  padding: 20px;
  box-shadow:
    inset 0 0.5px 0 var(--glass-highlight),
    var(--glass-shadow);
}

.icon-action-btn {
  background: transparent;
  border: none;
  color: var(--icon-secondary);
  cursor: pointer;
  padding: 4px;
  border-radius: var(--radius-md);
  display: inline-flex;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.icon-action-btn:hover {
  color: var(--icon-primary);
  background: var(--interactive-hover);
}

.icon-action-btn.delete:hover {
  color: var(--status-danger);
}

.action-text-btn {
  background: transparent;
  border: none;
  color: var(--interactive-primary);
  cursor: pointer;
  font-size: 11px;          /* T3 */
  font-family: inherit;
  padding: 4px 8px;
  border-radius: var(--radius-md);
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.action-text-btn:hover {
  background: var(--interactive-hover);
}

.action-text-btn.danger {
  color: var(--status-danger);
}

.action-text-btn.danger:hover {
  background: rgba(239, 68, 68, 0.1);
}

.action-pill-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 4px 10px;
  border-radius: var(--radius-md);
  border: 0.5px solid var(--border-default);
  background: transparent;
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 11px;          /* T3 */
  font-family: inherit;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  line-height: 1.2;
}

.action-pill-btn:hover {
  color: var(--text-primary);
  background: var(--interactive-hover);
}

.action-pill-btn.edit:hover {
  color: var(--interactive-primary);
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

.action-pill-btn.delete:hover {
  color: var(--status-danger);
  border-color: var(--status-danger);
  background: rgba(239, 68, 68, 0.06);
}

.action-pill-btn .btn-icon {
  width: 14px;
  height: 14px;
}

.status-badge {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
}

/* ── 主题选择 ── */
.theme-grid {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  gap: 12px;
  margin-bottom: 20px;
}

.theme-card {
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-lg);      /* radius-lg */
  padding: 12px;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  text-align: center;
  background: var(--clr-surface-container);
}

.theme-card:hover {
  border-color: var(--border-strong);
  background: var(--clr-surface-container-high);
}

.theme-card.is-active {
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

/* 键盘可达（2026-08-28 整改）：主题卡片为可聚焦项 */
.theme-card:focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: 2px;
}

.theme-preview {
  width: 100%;
  height: 60px;
  border-radius: var(--radius-md);
  margin-bottom: 8px;
}

.theme-name {
  font-size: 12px;          /* T2 */
  color: var(--text-primary);
}

.custom-color-editor {
  margin-top: 16px;
}

.custom-color-editor h3 {
  font-size: 12px;          /* T2 */
  font-weight: 600;
  margin: 0 0 12px;
}

.color-pickers-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}

.picker-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 6px 10px;
  background: var(--input-bg);
  border-radius: var(--radius-md);
}

.picker-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.picker-label {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
}

.picker-code {
  font-size: 9px;           /* T5 */
  font-family: monospace;
  color: var(--text-secondary);
}

.picker-item input[type="color"] {
  width: 32px;
  height: 28px;
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-md);
  cursor: pointer;
  padding: 2px;
  background: transparent;
}

/* ── AI Provider ── */
.provider-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.provider-card {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 12px 16px;
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-lg);      /* radius-lg */
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.provider-card:hover {
  background: var(--clr-surface-container-high);
}

.provider-card.active {
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

.provider-info {
  flex: 1;
  cursor: pointer;
}

.p-header {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 4px;
}

.p-name {
  font-size: 13px;          /* T1 */
  font-weight: 600;
  color: var(--text-primary);
}

.active-badge {
  font-size: 9px;           /* T5 */
  background: var(--settings-accent-bg);
  color: var(--interactive-primary);
  padding: 0 6px;
  border-radius: var(--radius-md);
  line-height: 18px;
}

.p-meta {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
}

.provider-actions {
  display: flex;
  gap: 4px;
  flex-shrink: 0;
}

/* ── TTS 引擎列表 ── */
.engine-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.engine-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 12px 16px;
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-lg);      /* radius-lg */
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.engine-item:hover {
  background: var(--clr-surface-container-high);
}

.engine-item.is-active {
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

.engine-item.is-editing {
  border-color: var(--status-success);
}

.engine-info {
  display: flex;
  align-items: center;
  gap: 8px;
}

.engine-name {
  font-size: 12px;          /* T2 */
  color: var(--text-primary);
}

.engine-actions {
  display: flex;
  gap: 8px;
  flex-shrink: 0;
}

.add-engine-btn {
  width: 100%;
  padding: 8px;
  border: 0.5px dashed var(--border-default);
  border-radius: var(--radius-md);      /* radius-md */
  background: transparent;
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 12px;          /* T2 */
  font-family: inherit;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.add-engine-btn:hover {
  color: var(--interactive-primary);
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

/* ── Toggle Switch · 设置窗口开关的基准样式 ──
   结构：label.switch > input[type=checkbox] + span.slider（状态由 input:checked 判定）。
   尺寸/配色即本窗口所有开关的统一规格，按钮结构的同款实现在下方 .toggle-track / .toggle-knob。 */
.switch {
  position: relative;
  display: inline-block;
  width: 44px;
  height: 24px;
  flex-shrink: 0;
}

.switch input {
  opacity: 0;
  width: 0;
  height: 0;
}

.switch .slider {
  position: absolute;
  cursor: pointer;
  top: 0;
  left: 0;
  right: 0;
  bottom: 0;
  background: var(--border-strong);
  border-radius: var(--radius-2xl);
  transition: 0.3s;
}

/* 圆点 16px；关态左留白 5px、开态右留白 4px（刻意不等），行程 = 44 − 5 − 16 − 4 = 19px。
   为什么关态多 1px：关态是「白圆点在深轨道上」，亮色圆点视觉上会膨胀、留白看着比实际小；
   开态是「深圆点在浅轨道上」，圆点显小，4px 已经足够。这 1px 差用来抵消视觉膨胀。
   注：5px 在 125% 缩放下折合 6.25 设备像素（非整数，会吸附到 6 或 7），
   4px = 5 设备像素可整除；若要求两态都严格落在整设备像素上，则需两态同为 4px。 */
.switch .slider::before {
  content: '';
  position: absolute;
  height: 16px;
  width: 16px;
  left: 5px;
  top: 50%;
  transform: translateY(-50%);
  background: var(--toggle-knob-bg);
  border-radius: var(--radius-full);
  transition: 0.3s;
}

.switch input:checked + .slider {
  background: var(--interactive-primary);
}

/* 开态圆点转「强调色上的文字色」：暗色主题里 --interactive-primary 是 #ededed、
   圆点是 #ffffff，亮度只差 2%，不改这一条「开」态就是一块看不出圆点的白胶囊。
   亮色主题下该值为 #ffffff，与圆点原色一致，等于无变化。 */
.switch input:checked + .slider::before {
  transform: translate(19px, -50%);
  background: var(--text-on-accent);
}

/* 置灰（父开关关闭 / 无权限）：checkbox 本体是 opacity:0，没有这条则 :disabled
   **完全没有视觉效果**——用户看到一个像能点、点了没反应的开关。
   0.6 而非更低：`--toggle-knob-bg` 在明暗两主题都是 #ffffff，亮色主题下「关」
   态本身就是浅灰胶囊 + 白圆钮，再压到 0.45 圆钮会整个消失在白底上。
   取值对齐项目既有的 disabled 开关先例 `.a2a-toggle:disabled`（A2aSettings.vue）。
   ⚠️ 必须留在本非 scoped 块内：子组件（PerceptionCareSettings）的开关也吃这条。 */
.switch input:disabled + .slider {
  opacity: 0.6;
  cursor: not-allowed;
}

/* ── 统一滑动开关 · 按钮/div 结构（与上面 .switch 同一套外观）──
   「常规设置」页的 .switch 是设置窗口的开关基准样式：轨道 44×24、圆点 18、
   关态留边 3px、开态位移 20px、轨道关 --border-strong / 开 --interactive-primary、圆点 --toggle-knob-bg。
   Im / Mcp / Skill / A2a 的开关是 button[role=switch]（靠 .on 类而非 :checked 判定状态），
   情感链接是 div，结构不同但外观必须一致，故几何与配色在这里统一定义一次。
   ⚠️ 各组件的私有用例只保留布局与焦点环，不得再写 width/height/left/background 等外观属性。 */
.toggle-track {
  appearance: none;
  position: relative;
  flex-shrink: 0;
  width: 44px;
  height: 24px;
  padding: 0;
  border: 0;
  border-radius: var(--radius-2xl);
  background: var(--border-strong);
  cursor: pointer;
  transition: background 0.3s;
}
.toggle-track.on {
  background: var(--interactive-primary);
}
.toggle-track:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}
.toggle-knob {
  position: absolute;
  top: 50%;
  left: 5px;
  width: 16px;
  height: 16px;
  border-radius: var(--radius-full);
  background: var(--toggle-knob-bg);
  transform: translateY(-50%);
  transition: transform 0.3s;
}
.toggle-track.on .toggle-knob {
  transform: translate(19px, -50%); /* 同 .switch：5 + 19 + 16 + 4 = 44 */
  background: var(--text-on-accent); /* 同 .switch：暗色主题下保证开态圆点可辨 */
}

/* ── 上传区 ── */
.upload-dropzone {
  border: 2px dashed var(--border-default);
  border-radius: var(--radius-xl);
  padding: 32px;
  text-align: center;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  margin-bottom: 16px;
}

.upload-dropzone:hover {
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

.upload-dropzone.is-dragover {
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

.upload-dropzone.is-uploading {
  border-color: var(--interactive-primary);
  cursor: not-allowed;
}

.upload-icon {
  font-size: 40px;
  display: block;
  margin-bottom: 8px;
}

.upload-icon svg {
  width: 48px;
  height: 48px;
  color: var(--interactive-primary);
}

.upload-idle h3 {
  font-size: 13px;          /* T1 */
  font-weight: 600;
  margin: 8px 0;
  color: var(--text-primary);
}

.upload-idle p {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  margin: 0;
}

.hidden-input {
  display: none;
}

.upload-progress-container {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.progress-spinner {
  width: 36px;
  height: 36px;
  border: 3px solid var(--border-default);
  border-top-color: var(--interactive-primary);
  border-radius: var(--radius-full);
  animation: spin 0.8s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

.progress-text {
  font-size: 12px;          /* T2 */
  color: var(--text-primary);
  margin: 0;
}

.progress-bar-bg {
  width: 100%;
  max-width: 300px;
  height: 4px;
  background: var(--input-bg);
  border-radius: 2px;
  overflow: hidden;
}

.progress-bar-fill {
  height: 100%;
  background: var(--gradient-brand);
  border-radius: 2px;
  transition: width 0.3s;
}

.progress-percent {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  margin: 0;
}

/* ── 模型库 ── */
.model-library-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(160px, 1fr));
  gap: 12px;
  margin-top: 12px;
}

.model-lib-card {
  position: relative;
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-lg);      /* radius-lg */
  padding: 12px;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  text-align: center;
}

.model-lib-card:hover {
  background: var(--clr-surface-container-high);
}

.model-lib-card.is-active {
  border-color: var(--interactive-primary);
  background: var(--interactive-hover);
}

.model-delete-btn {
  position: absolute;
  top: 6px;
  right: 6px;
  background: var(--overlay-bg);
  border: none;
  color: var(--text-tertiary);
  width: 22px;
  height: 22px;
  border-radius: var(--radius-full);
  cursor: pointer;
  font-size: 13px;
  display: flex;
  align-items: center;
  justify-content: center;
  opacity: 0;
  transition: opacity 0.15s;
  line-height: 1;
}

.model-lib-card:hover .model-delete-btn {
  opacity: 1;
}

.model-delete-btn:hover {
  color: var(--status-danger);
  background: rgba(239, 68, 68, 0.3);
}

.model-preview-box {
  width: 100%;
  height: 140px;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  margin-bottom: 8px;
  border-radius: var(--radius-md);
  background: var(--panel-bg);
}

.model-preview-box img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
}

.no-preview-placeholder {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
}

.model-lib-info {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.mod-name {
  font-size: 12px;          /* T2 */
  color: var(--text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

/* ── Emotion Link ── */
.emotion-tabs {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 16px;
}

.emo-tab {
  padding: 6px 12px;
  border-radius: var(--radius-md);      /* radius-md */
  border: 0.5px solid var(--border-default);
  background: var(--clr-surface-container);
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 12px;          /* T2 */
  font-family: inherit;
  display: flex;
  align-items: center;
  gap: 6px;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.emo-tab:hover {
  background: var(--clr-surface-container-high);
  color: var(--text-secondary);
}

.emo-tab.active {
  background: var(--settings-item-active-bg);
  border-color: var(--interactive-primary);
  color: var(--interactive-primary);
}

.emo-tab .badge {
  background: var(--interactive-hover);
  padding: 0 6px;
  border-radius: var(--radius-md);
  font-size: 10px;          /* T4 */
  line-height: 18px;
}

.emo-tab.active .badge {
  background: var(--settings-accent-bg);
}

.motion-grid {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.motion-group {
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-lg);      /* radius-lg */
  padding: 12px;
}

.group-name {
  margin: 0 0 8px;
  font-size: 12px;          /* T2 */
  color: var(--text-tertiary);
}

.motion-items {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.motion-check-item {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 4px 10px;
  background: var(--input-bg);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-md);
  font-size: 11px;          /* T3 */
  font-family: inherit;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  color: var(--text-tertiary);
}

.motion-check-item:hover {
  background: var(--interactive-hover);
}

.motion-check-item.checked {
  background: var(--interactive-hover);
  border-color: var(--interactive-primary);
  color: var(--interactive-primary);
}

.motion-check-item input {
  display: none;
}

.empty-state {
  padding: 40px;
  text-align: center;
  color: var(--text-tertiary);
  font-size: 12px;          /* T2 */
}

/* ── 过渡动画 ── */
.slide-fade-enter-active,
.slide-fade-leave-active {
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.slide-fade-enter-from,
.slide-fade-leave-to {
  opacity: 0;
  transform: translateY(-8px);
}

/* ── 滚动条 ── */
.settings-content::-webkit-scrollbar {
  width: 2px;
}

.settings-content::-webkit-scrollbar-track {
  background: transparent;
}

.settings-content::-webkit-scrollbar-thumb {
  background: var(--border-subtle);
  border-radius: 2px;
}

/* ── Anima 记忆管理 ── */
.mood-card {
  display: flex; flex-direction: column; gap: 4px;
  padding: 12px 16px; border-radius: 10px;
  background: var(--clr-surface-container-high);
}
.mood-label {
  font-size: 15px; font-weight: 600;
  color: var(--text-primary);
}
.mood-meta {
  font-size: 11px; color: var(--text-tertiary);
}
.memory-orb {
  position: relative;
  display: flex; flex-direction: column; gap: 6px;
  padding: 12px 16px; border-radius: 10px;
  background: var(--clr-surface-container);
  transition: opacity 0.6s ease;
  margin-bottom: 6px;
}
/* 归档（潜意识）记忆：底色退后一档 —— 与虚线左边框、🌙 徽章共同构成三重视觉编码。
   底色走 token 而非硬编码，自动适配 light / dark 双主题（token 语义即「低一档的容器面」）。 */
.memory-orb.is-archived {
  background: var(--clr-surface-container-low);
}
.orb-archived-badge {
  color: var(--text-secondary);
}
.orb-content {
  display: flex; flex-direction: column; gap: 2px;
}
.orb-text {
  font-size: 13px; color: var(--text-primary);
  line-height: 1.4;
}
.orb-feeling {
  font-size: 11px; color: var(--text-tertiary);
  font-style: italic;
}
.orb-meta {
  display: flex; gap: 12px; flex-wrap: wrap;
  font-size: 10px; color: var(--text-tertiary);
}
.dream-log {
  max-height: 200px; overflow-y: auto;
  display: flex; flex-direction: column; gap: 4px;
}
.dream-entry {
  font-size: 12px; color: var(--text-secondary);
  padding: 4px 8px; border-radius: 6px;
  background: var(--clr-surface-container);
}
.budget-banner {
  font-size: 12px; color: #ffa726;
  padding: 8px 10px; border-radius: 8px;
  background: rgba(255, 167, 38, 0.12);
  margin-bottom: 8px; line-height: 1.4;
}

/* ── 语义嵌入卡片 ── */
.embed-card {
  display: flex; flex-direction: column; gap: 10px;
  padding: 12px 16px; border-radius: 10px;
  background: var(--clr-surface-container-high);
}
.embed-head {
  display: flex; align-items: center; gap: 10px; justify-content: space-between;
}
.embed-pill {
  font-size: 11px; font-weight: 600;
  padding: 3px 10px; border-radius: 999px;
}
.pill-ok { background: rgba(76, 175, 80, 0.18); color: #4caf50; }
.pill-warn { background: rgba(255, 167, 38, 0.18); color: #ffa726; }
.pill-busy { background: rgba(33, 150, 243, 0.18); color: #2196f3; }
.pill-neutral { background: var(--clr-surface-container); color: var(--text-tertiary); }
.embed-meta {
  font-size: 11px; color: var(--text-tertiary);
}
.embed-banner {
  font-size: 12px; color: #ffa726;
  padding: 8px 10px; border-radius: 8px;
  background: rgba(255, 167, 38, 0.12);
  line-height: 1.4;
}
.embed-progress {
  display: flex; flex-direction: column; gap: 6px;
}
.progress-track {
  height: 6px; border-radius: 3px;
  background: var(--clr-surface-container);
  overflow: hidden;
}
.progress-fill {
  height: 100%; border-radius: 3px;
  background: var(--accent);
  transition: width 0.3s ease;
}
.progress-text {
  font-size: 11px; color: var(--text-tertiary);
}
.embed-actions {
  display: flex; gap: 8px; flex-wrap: wrap;
}

/* ── 记忆管理分区 ── */
.memory-section {
  margin-bottom: 20px;
}
.section-title {
  font-size: 11px; font-weight: 600;
  text-transform: uppercase; letter-spacing: 0.06em;
  color: var(--text-tertiary);
  margin: 0 0 var(--spacing-sm) 0;
  padding: 0;
}
.placeholder-card {
  display: flex; align-items: center; gap: 10px;
  padding: 14px var(--spacing-md);
  background: var(--glass-bg);
  border: 1px dashed var(--border-subtle);
  border-radius: var(--radius-lg);
  opacity: 0.6;
  transition: opacity 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}
.placeholder-card:hover { opacity: 0.9; }
.placeholder-icon { font-size: 18px; }
.placeholder-label { font-size: 12px; color: var(--text-secondary); flex: 1; }
.placeholder-badge {
  font-size: 10px; font-weight: 600;
  padding: 2px 8px; border-radius: var(--radius-full);
  background: var(--yeli-accent-soft);
  color: var(--yeli-text-accent);
}
.modal-overlay {
  position: fixed; inset: 0; z-index: var(--z-overlay);
  display: flex; align-items: center; justify-content: center;
  background: rgba(0, 0, 0, 0.45);
}
.modal-box {
  width: 340px; padding: 20px;
  border-radius: 14px;
  background: var(--clr-surface-container-high);
  display: flex; flex-direction: column; gap: 10px;
}
.modal-title { font-size: 15px; font-weight: 600; color: var(--text-primary); }
.modal-desc { font-size: 12px; color: var(--text-secondary); margin: 0; line-height: 1.5; }
.modal-label { font-size: 12px; color: var(--text-secondary); }
.modal-actions { display: flex; gap: 8px; justify-content: flex-end; margin-top: 6px; }

</style>
