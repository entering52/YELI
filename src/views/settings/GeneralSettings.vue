<script setup lang="ts">
// 设置中心 · 常规设置页（2026-12-08 UI 优化 Step 2：从 SettingsView.vue 抽出）。
// 范围：AI 工具权限 / 聊天显示 / 桌宠交互 / 环境感知 / 自发想念 / 工作目录。
// 配置在本组件自己的 onMounted 里批量读取；SettingsView 只负责外壳与 Tab 路由。
import { ref, computed, onMounted, onUnmounted } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import type { ThinkingDisplay } from '@/types/config'
import { isConfigDegradedError } from '@/api/rpc'
import { toggleMouseTracking as toggleMouseTrackingApi } from '@/api/mouse'
import { perceptionGates, spontaneousGates } from '@/core/settingsGates'
import { listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import PerceptionCareSettings from './PerceptionCareSettings.vue'
import PerceptionCarePanel from './PerceptionCarePanel.vue'

const settingsLoaded = ref(false)  // 配置加载完成前不渲染开关，防止开关从默认值滑向配置值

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

/** 事件订阅登记器（R47）：onMounted 链中逐条登记，onUnmounted 统一释放；
 *  竞态安全——卸载先于 listen resolve 时迟到的监听器立即释放 */
const listeners = createUnlistenRegistry()

onMounted(async () => {
  // 批量读取常规开关（一次 RPC 取代 5+ 次串行 await，缩短开关默认值→持久化值的翻转窗口）
  const cfg = await useRustConfig().getBatch([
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

  workspacePath.value = (await useRustConfig().getWorkspacePath()) ?? ''

  // 鼠标追踪开关跨窗口同步：hub 菜单切换时经 input://mouse-move-toggle 广播，
  // 设置中心开关状态实时跟随（本窗口自身切换时事件回环无害——值一致）
  listeners.track(await listen<boolean>(EVENT.MOUSE_MOVE_TOGGLE, (event) => {
    mouseTrackingEnabled.value = event.payload !== false
  }))
})

onUnmounted(() => listeners.dispose())
</script>

<template>
  <div class="settings-page general-page">
    <SettingsPageHeader title="常规设置" desc="配置桌宠基础功能与系统行为。" />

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
          <div class="setting-desc">默认开启：只读你在用的应用名，<strong>不读窗口标题</strong>；选「应用名+标题」时标题也经隐私黑名单打码；隐私名单内只显示进程名。</div>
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
</template>

<style scoped>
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
  /* 说明文字一律用二级文字色：三级文字色在设置窗表面上对比度不达标（不再靠全局覆盖层压）。 */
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
</style>
