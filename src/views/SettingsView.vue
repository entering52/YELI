<script setup lang="ts">
// 设置中心外壳：标题栏 + 分组侧栏 + Tab 路由。
// 2026-12-08 UI 优化 Step 2（阶段二 2.3 收口）：「常规设置」「记忆管理」「关于」各自抽成 views/settings/ 下的独立组件，
// 末尾那块 1180 行的非 scoped 全局样式迁到 styles/settings-shared.css；这里只留外壳。
import { ref, reactive, watch, nextTick } from 'vue'
import { requestAppExit } from '@/api/window'
import WindowControls from '@/components/WindowControls.vue'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import { useDrag } from '@/composables/useDrag'
import { useConfirm } from '@/composables/useConfirm'
import { confirmExitIfBusy } from '@/core/exitGuard'
// 滑块（range）的统一外观：全部滑块都在设置窗里，随设置窗 chunk 加载
import '@/styles/settings-controls.css'
// 子页面
import GeneralSettings from './settings/GeneralSettings.vue'
import PersonaSettings from './settings/PersonaSettings.vue'
import ThemeSettings from './settings/ThemeSettings.vue'
import ModelSettings from './settings/ModelSettings.vue'
import AiProviderSettings from './settings/AiProviderSettings.vue'
import MediaGenSettings from './settings/MediaGenSettings.vue'
import TtsSettings from './settings/TtsSettings.vue'
import ImSettings from './settings/ImSettings.vue'
import A2aSettings from './settings/A2aSettings.vue'
import EmotionLinkSettings from './settings/EmotionLinkSettings.vue'
import MemorySettings from './settings/MemorySettings.vue'
import PluginManagerView from './settings/PluginManagerView.vue'
import SkillSettings from './settings/SkillSettings.vue'
import McpSettings from './settings/McpSettings.vue'
import AboutSettings from './settings/AboutSettings.vue'
import { settingsTabGroups } from './settings/settingsTabs'
// 设置中心共享样式（非 scoped，各子页隐式依赖）。放在子页面 import 之后：保持「子页面样式先注入、共享样式后注入」的次序，
// style-order-tie.test.mjs 的 ORDER 登记依赖这一点。
import '@/styles/settings-shared.css'

// 应用内通知对话框（确认弹窗由窗口外壳 App.vue 统一挂载，此处不再挂，否则同窗口双弹窗）
const { notify: notifyDialog, confirm: confirmDialog } = useConfirm()

const activeSettingsTab = ref('general')

// refs（v-show 常驻的子页：外壳在「首次访问」时按需触发它们的首屏加载）
const personaRef = ref<InstanceType<typeof PersonaSettings> | null>(null)
const themeRef = ref<InstanceType<typeof ThemeSettings> | null>(null)
const modelRef = ref<InstanceType<typeof ModelSettings> | null>(null)
const aiRef = ref<InstanceType<typeof AiProviderSettings> | null>(null)
const mediaRef = ref<InstanceType<typeof MediaGenSettings> | null>(null)
const ttsRef = ref<InstanceType<typeof TtsSettings> | null>(null)
const emotionLinkRef = ref<InstanceType<typeof EmotionLinkSettings> | null>(null)

// 常驻子页「首次访问才挂载」：打开设置中心只实例化默认页，其余 9 个 v-show 子页（含 ImSettings / A2aSettings 各自的
// onMounted IPC）等用户第一次点到它才挂载；挂载后保留 v-show 常驻（切走不销毁、保住未保存的编辑态与切回动画）。
const visitedTabs = reactive(new Set<string>(['general']))
/** 已触发过首屏加载的 Tab（避免重复拉取） */
const loadedTabs = new Set<string>()

/** 需要外壳经 defineExpose 触发首屏加载的常驻子页 */
const FIRST_VISIT_LOADERS: Record<string, () => Promise<void> | void> = {
  models: () => modelRef.value?.loadModels(),
  persona: () => personaRef.value?.loadPersona(),
  theme: () => themeRef.value?.loadTheme(),
  ai: () => aiRef.value?.loadAiProviders(),
  media: () => mediaRef.value?.loadMediaConfig(),
  audio: () => ttsRef.value?.loadTtsConfig(),
}

// 监听侧边栏切换
watch(activeSettingsTab, async (newTab) => {
  visitedTabs.add(newTab)
  const firstVisitLoad = FIRST_VISIT_LOADERS[newTab]
  if (firstVisitLoad && !loadedTabs.has(newTab)) {
    loadedTabs.add(newTab)
    await nextTick() // 首次访问：等 v-if 把子页挂出来、ref 就绪
    await firstVisitLoad()
  }
  if (newTab === 'emotionLink') {
    await nextTick() // 首次挂载后 ref 才就绪；之后每次切入照旧刷新
    emotionLinkRef.value?.loadEnhancedScheduler()
    emotionLinkRef.value?.loadEmotionPrefix()
    emotionLinkRef.value?.loadEmotionBindings()
    emotionLinkRef.value?.fetchMotionsFromMain()
  }
}, { immediate: true })

// ── 窗口控制 ──
const { startDrag } = useDrag()

// ── 退出夜璃（退出整个应用，不是关闭设置窗口——关闭走标题栏右上角的窗口控制）──
const isExiting = ref(false)
async function exitApp() {
  if (isExiting.value) return
  isExiting.value = true
  try {
    // 有运行中的委托 / 目标先二次确认（查询失败也问，绝不静默退出或卡死）
    if (!(await confirmExitIfBusy(confirmDialog))) {
      isExiting.value = false
      return
    }
    await requestAppExit()
  } catch (error) {
    isExiting.value = false
    console.error('[settings] application exit failed:', error)
    await notifyDialog({ title: '退出未成功', message: '请重试退出夜璃。' })
  }
}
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
        <!-- 4 组：基础 / 伴侣与感知 / 引擎与扩展 / 连接与系统（分组定义见 settings/settingsTabs.ts） -->
        <div
          v-for="group in settingsTabGroups"
          :key="group.id"
          class="sidebar-group"
          role="group"
          :aria-labelledby="`sb-group-${group.id}`"
        >
          <div :id="`sb-group-${group.id}`" class="sidebar-group-title">{{ group.label }}</div>
          <button
            v-for="tab in group.tabs"
            :key="tab.id"
            type="button"
            :aria-current="activeSettingsTab === tab.id ? 'page' : undefined"
            :class="['sidebar-item', { active: activeSettingsTab === tab.id }]"
            @click="activeSettingsTab = tab.id"
          >
            <span class="sb-icon" aria-hidden="true" v-html="tab.icon"></span> {{ tab.label }}
          </button>
        </div>
      </nav>
      <div class="sidebar-footer">
        <button class="exit-btn" :disabled="isExiting" title="退出整个夜璃应用（不是关闭设置窗口）" @click="exitApp">
          <svg viewBox="0 0 256 256" width="16" height="16"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M136,40V88a8,8,0,0,1-8,8H104a8,8,0,0,1-8-8V40a8,8,0,0,0-8-8H56a8,8,0,0,0-8,8V208a8,8,0,0,0,8,8H88a8,8,0,0,0,8-8V168a8,8,0,0,1,8-8h24a8,8,0,0,1,8,8v40a8,8,0,0,0,8,8h32a8,8,0,0,0,8-8V40a8,8,0,0,0-8-8H144A8,8,0,0,0,136,40Z"></path></svg>
          退出夜璃
        </button>
      </div>
    </div>

    <div class="settings-content" :class="{ 'is-locked': activeSettingsTab === 'memory' }">
      <!-- ConfigManager 降级 banner（R2.x：静态块置顶，随内容滚动） -->
      <ConfigDegradedBanner :fixed="false" />
      <div class="settings-page-inner">
        <GeneralSettings v-if="activeSettingsTab === 'general'" />

        <!-- 以下 9 个常驻页首次访问才挂载（v-if=visitedTabs），挂载后 v-show 常驻（切走不销毁，保住未保存的编辑态） -->
        <ModelSettings v-if="visitedTabs.has('models')" v-show="activeSettingsTab === 'models'" ref="modelRef" />
        <PersonaSettings v-if="visitedTabs.has('persona')" v-show="activeSettingsTab === 'persona'" ref="personaRef" />
        <ThemeSettings v-if="visitedTabs.has('theme')" v-show="activeSettingsTab === 'theme'" ref="themeRef" />
        <AiProviderSettings v-if="visitedTabs.has('ai')" v-show="activeSettingsTab === 'ai'" ref="aiRef" />
        <!-- 媒体生成（文生图/图生图/多图合成 + 视频；密钥独立命令，永不进 config） -->
        <MediaGenSettings v-if="visitedTabs.has('media')" v-show="activeSettingsTab === 'media'" ref="mediaRef" />
        <TtsSettings v-if="visitedTabs.has('audio')" v-show="activeSettingsTab === 'audio'" ref="ttsRef" />
        <ImSettings v-if="visitedTabs.has('im')" v-show="activeSettingsTab === 'im'" />
        <!-- A2A 服务（2026-08-21：Agent2Agent 协议服务端开关） -->
        <A2aSettings v-if="visitedTabs.has('a2a')" v-show="activeSettingsTab === 'a2a'" />
        <EmotionLinkSettings v-if="visitedTabs.has('emotionLink')" v-show="activeSettingsTab === 'emotionLink'" ref="emotionLinkRef" />

        <!-- Skill 管理（2026-08-19 自聊天室 SkillPanel 迁入） -->
        <div v-if="activeSettingsTab === 'skills'" class="settings-page">
          <SettingsPageHeader title="Skill 管理" desc="编写夜璃的「行为说明书」——开启的 Skill 作为规则注入她的潜意识。" />
          <SkillSettings />
        </div>

        <!-- MCP 节点（2026-08-19 自聊天室 McpPanel 迁入） -->
        <div v-if="activeSettingsTab === 'mcp'" class="settings-page">
          <SettingsPageHeader title="MCP 节点" desc="管理本地 MCP 技能节点——为夜璃接入文件系统、浏览器等外部工具进程。" />
          <McpSettings />
        </div>

        <!-- 插件管理（2026-08-18：安装/审批/启停/卸载）——页头由 PluginManagerView 自己渲染 -->
        <div v-if="activeSettingsTab === 'plugins'" class="settings-page">
          <PluginManagerView />
        </div>

        <MemorySettings v-if="activeSettingsTab === 'memory'" />
        <AboutSettings v-if="activeSettingsTab === 'about'" />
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
  /* 隐藏滚动条但保留滚轮 / 键盘滚动：覆盖 yeli-tokens.css 的全局 6px 滚动条。
     scrollbar-width:none 同时去掉轨道，不占宽，所以 .sidebar-item.active 右侧 2px 指示条仍贴齐侧栏右缘。 */
  scrollbar-width: none;
}

.sidebar-nav::-webkit-scrollbar {
  display: none;
  width: 0;
  height: 0;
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

/* 分组小标题：极轻——小字号、窄字距，不抢选项卡的视线；颜色用二级文字色（三级文字色在侧栏表面上对比度不达标） */
.sidebar-group + .sidebar-group {
  margin-top: 6px;
}

.sidebar-group-title {
  padding: 8px 20px 2px;
  font-size: 10px;          /* T4 */
  font-weight: 500;
  letter-spacing: 0.08em;
  color: var(--text-secondary);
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
  /* 未选中项用二级文字色：三级文字色在侧栏表面上对比度不达标（原先靠一条全局覆盖规则压，现在直接写在这里） */
  color: var(--text-secondary);
  /* 仅背景/文字颜色平滑过渡（原 “all 0.25s” 会把布局类属性也卷进去） */
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth);
  letter-spacing: -0.01em;
}

.sidebar-item:hover {
  background: var(--interactive-hover);
  color: var(--text-primary);
}

.sidebar-item.active {
  background: var(--interactive-hover);
  color: var(--interactive-primary);
  font-weight: 500;
  /* 指示条即选项卡右边界：选项卡宽 = 侧栏宽，故 2px 边框天然贴齐侧栏右边缘。
     指示条取品牌微光强调色，文字仍保持中性主色以维持对比度。
     ⚠️ 不要再加 margin-right 负值外扩：那会让行宽超出滚动端口（哪怕 0.5px），
     导航里就会冒出横向滚动条。 */
  border-right: 2px solid var(--yeli-accent);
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
  color: var(--yeli-text-accent);
}

.sb-icon :deep(svg) {
  width: 100%;
  height: 100%;
}

/* ── 侧边栏底部：退出夜璃 ── */
.sidebar-footer {
  margin-top: auto;
  padding: 12px 16px 8px;
  border-top: 0.5px solid var(--border-subtle);
}

/* 「退出夜璃」退出的是整个应用，不是关闭设置窗口：文案写全名，边框弱化到分割线同档，悬停才露出危险色 */
.exit-btn {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 8px;
  border-radius: 10px;
  border: 0.5px solid var(--border-subtle);
  background: transparent;
  color: var(--text-secondary);
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}

.exit-btn:hover {
  color: var(--status-danger);
  border-color: var(--status-danger-edge);
  background: var(--status-danger-soft);
}

/* ═══════════════════════════════════════════════════════════════════
   内容区
   ═══════════════════════════════════════════════════════════════════ */
.settings-content {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  padding: 36px 32px 24px;
}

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

.settings-page-inner {
  max-width: 720px;
}

/* 锁高模式（目前只有「记忆管理」）：.settings-content 不再滚动，改成纵向 flex 把剩余高度交给页面，
   页面自己把页头固定在上、只让子面板滚动（整个右侧仍然只有一条滚动条）。
   其他子节点（降级 banner）不许被压缩，按自身高度占位。 */
.settings-content.is-locked {
  display: flex;
  flex-direction: column;
  overflow-y: hidden;
  /* 底部 24px 留白改放进子面板里，让滚动条一直走到窗口底边（与整页滚动的其他页面一致） */
  padding-bottom: 0;
}
.settings-content.is-locked > :not(.settings-page-inner) {
  flex-shrink: 0;
}
.settings-content.is-locked > .settings-page-inner {
  /* 不在这里限宽：滚动容器要和其他页面一样贴到窗口右缘，720px 列宽由页面自己在内部控制 */
  max-width: none;
  flex: 1 1 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

/* Tab 切换的渐入微位移（opacity 0→1 + translateY 4px→0，150ms ease-out）。
   为什么直接挂在「页面根」上、而不是给内容区加 :key 或 <Transition>：
   · v-show 页面（模型/人格/外观/AI/媒体/语音/IM/A2A/情绪）从 display:none 切回显示时 CSS 动画会自动重新开始；
     v-if 页面（常规/Skill/MCP/插件/记忆/关于）每次重建也会播。不需要任何 JS，跟手。
   · 给内容区加 :key 会销毁重建全部 v-show 子组件（丢未保存的编辑态、重跑加载），不可取。
   无滚动条闪烁：transform 会计入滚动溢出，但 translateY(4px) 小于 .settings-content 底部的 24px 内边距，
   页面底边超不出滚动区域，所以不会让原本没有滚动条的页面瞬间冒出一条。
   ⚠️ 不要改成 fill-mode: both/forwards —— 见 yeli-tokens.css 里 @keyframes yeli-fade-rise 的说明。 */
.settings-page-inner > * {
  animation: yeli-fade-rise var(--duration-fast) var(--ease-out);
}
</style>
