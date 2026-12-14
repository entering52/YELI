<script setup lang="ts">
// 设置中心侧栏导航：搜索框 + 分组页签（2026-12-10 P2 自 SettingsView 拆出，外壳有 450 行上限）。
// 过滤只影响侧栏显示哪些页签，**绝不改动当前激活页**：右侧内容区按 v-model 原样保持，
// 正在编辑、尚未保存的页面不会因为搜索把它滤掉而被切走或销毁。
import { computed, ref } from 'vue'
import { settingsTabGroups } from './settingsTabs'

const active = defineModel<string>({ required: true })

const query = ref('')
const inputEl = ref<HTMLInputElement | null>(null)

/** 归一化：去首尾空白、忽略大小写、去掉内部空格（「ai引擎」也能搜到「AI 引擎管理」） */
const norm = (s: string) => s.trim().toLowerCase().replace(/\s+/g, '')

/** 命中规则：页签名包含关键词，或分组名包含关键词（搜「连接」列出整组） */
const visibleGroups = computed(() => {
  const q = norm(query.value)
  if (!q) return settingsTabGroups
  return settingsTabGroups
    .map((g) => (norm(g.label).includes(q) ? g : { ...g, tabs: g.tabs.filter((t) => norm(t.label).includes(q)) }))
    .filter((g) => g.tabs.length > 0)
})

const noMatch = computed(() => visibleGroups.value.length === 0)

function clearQuery(): void {
  query.value = ''
  inputEl.value?.focus()
}

function onSearchKeydown(e: KeyboardEvent): void {
  // 输入法合成中的 Escape 是在取消候选词，不是复位搜索
  if (e.key !== 'Escape' || e.isComposing || e.keyCode === 229) return
  if (!query.value) return
  e.preventDefault()
  e.stopPropagation()
  query.value = ''
}
</script>

<template>
  <div class="sidebar-search">
    <svg class="search-icon" viewBox="0 0 256 256" width="14" height="14" aria-hidden="true"><circle cx="116" cy="116" r="76" fill="none" stroke="currentColor" stroke-width="20"/><line x1="170" y1="170" x2="224" y2="224" fill="none" stroke="currentColor" stroke-linecap="round" stroke-width="20"/></svg>
    <input
      ref="inputEl"
      v-model="query"
      class="search-input"
      type="search"
      placeholder="搜索设置"
      aria-label="搜索设置项"
      spellcheck="false"
      @keydown="onSearchKeydown"
    />
    <button v-if="query" type="button" class="search-clear" aria-label="清空搜索" title="清空（Esc）" @click="clearQuery">×</button>
  </div>
  <nav class="sidebar-nav" aria-label="设置分类">
    <!-- 4 组：基础 / 伴侣与感知 / 引擎与扩展 / 连接与系统（分组定义见 settings/settingsTabs.ts）；搜索时只留命中的组与页签 -->
    <div
      v-for="group in visibleGroups"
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
        :aria-current="active === tab.id ? 'page' : undefined"
        :class="['sidebar-item', { active: active === tab.id }]"
        @click="active = tab.id"
      >
        <span class="sb-icon" aria-hidden="true" v-html="tab.icon"></span> {{ tab.label }}
      </button>
    </div>
    <div v-if="noMatch" class="sidebar-empty" role="status">
      <span>没有找到「{{ query.trim() }}」</span>
      <button type="button" class="sidebar-empty-clear" @click="clearQuery">清空搜索</button>
    </div>
  </nav>
</template>

<style scoped>
/* ── 搜索框：标题下方，轻量一行；清空键只在有输入时出现 ── */
.sidebar-search {
  position: relative;
  display: flex;
  align-items: center;
  margin: 4px 12px 6px;
}
.search-icon {
  position: absolute;
  left: 9px;
  color: var(--icon-secondary);
  pointer-events: none;
}
.search-input {
  width: 100%;
  box-sizing: border-box;
  height: 28px;
  padding: 0 26px 0 28px;
  border: 0.5px solid var(--border-subtle);
  border-radius: var(--radius-md);
  background: var(--interactive-hover);
  color: var(--text-primary);
  font-family: inherit;
  font-size: 12px;
  outline: none;
  transition: border-color var(--duration-fast) var(--ease-smooth);
}
.search-input::placeholder { color: var(--text-secondary); }
.search-input:focus-visible { border-color: var(--border-focus); }
/* 去掉 WebView2 自带的 search 清空叉，统一用下面这一个 */
.search-input::-webkit-search-cancel-button { appearance: none; display: none; }
.search-clear {
  position: absolute;
  right: 4px;
  width: 20px;
  height: 20px;
  padding: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: var(--radius-full);
  background: transparent;
  color: var(--text-secondary);
  font-size: 14px;
  line-height: 1;
  cursor: pointer;
}
.search-clear:hover { background: var(--interactive-hover); color: var(--text-primary); }
.search-clear:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 1px; }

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

/* ── 无匹配：温和空态 + 清空入口 ── */
.sidebar-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 24px 16px;
  font-size: 12px;
  color: var(--text-secondary);
  text-align: center;
  word-break: break-word;
  overflow-wrap: anywhere;
}
.sidebar-empty-clear {
  padding: 4px 12px;
  border: 0.5px solid var(--border-subtle);
  border-radius: var(--radius-full);
  background: transparent;
  color: var(--text-primary);
  font-family: inherit;
  font-size: 12px;
  cursor: pointer;
}
.sidebar-empty-clear:hover { background: var(--interactive-hover); }
.sidebar-empty-clear:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }

@media (prefers-reduced-motion: reduce) {
  .search-input, .sidebar-item { transition: none; }
}
</style>
