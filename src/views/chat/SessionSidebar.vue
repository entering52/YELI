<script setup lang="ts">
import { computed, ref } from 'vue'
import type { SessionMeta } from '@/types/session'

const props = defineProps<{
  sessions: SessionMeta[]
  activeSessionId: string
  isOpen: boolean
}>()

const emit = defineEmits<{
  createSession: []
  switchSession: [id: string]
  deleteSession: [id: string]
  forkSession: [id: string]
}>()

const UI_PLUS = '<svg viewBox="0 0 256 256"><line x1="40" y1="128" x2="216" y2="128" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="24"></line><line x1="128" y1="40" x2="128" y2="216" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="24"></line></svg>'
const UI_MESSAGE = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M216,48H40A16,16,0,0,0,24,64V224a8.1,8.1,0,0,0,13.4,6l43-34H216a16,16,0,0,0,16-16V64A16,16,0,0,0,216,48Z"></path></svg>'
const UI_FORK = '<svg viewBox="0 0 256 256"><circle cx="80" cy="56" r="24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/><circle cx="176" cy="104" r="24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/><circle cx="80" cy="200" r="24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/><line x1="80" y1="80" x2="80" y2="176" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/><path d="M104,168a24,24,0,0,0,24-24V112a24,24,0,0,1,24-24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/></svg>'
// IM 会话图标：与 UI_MESSAGE 同一规范（256×256、stroke=currentColor、stroke-width=16、圆头），取代原来的 💬 💚 ✉️ 彩色 Emoji
// （Emoji 在不同系统字体下色彩/尺寸不一，且不跟随 active 态的图标着色）
const UI_IM_QQ = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M128,32A96,96,0,0,0,44.1,175.2L32,224l48.8-12.1A96,96,0,1,0,128,32Z"/><line x1="88" y1="128" x2="88.01" y2="128" fill="none" stroke="currentColor" stroke-linecap="round" stroke-width="16"/><line x1="128" y1="128" x2="128.01" y2="128" fill="none" stroke="currentColor" stroke-linecap="round" stroke-width="16"/><line x1="168" y1="128" x2="168.01" y2="128" fill="none" stroke="currentColor" stroke-linecap="round" stroke-width="16"/></svg>'
const UI_IM_WECHAT = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M136,112c0-34-28-60-64-60S8,78,8,112c0,18,9,34,24,45l-6,27,30-14c5,1,10,2,16,2"/><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M248,160c0-28-26-48-56-48s-56,20-56,48,26,48,56,48c6,0,12-1,17-2l25,12-6-23c13-8,20-20,20-35Z"/></svg>'
const UI_IM_MAIL = '<svg viewBox="0 0 256 256"><rect x="32" y="56" width="192" height="144" rx="16" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/><polyline points="32,88 128,152 224,88" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"/></svg>'


const query = ref('')

/** 副标题（IM 会话显示渠道信息） */
const sessionSubtitle = (session: SessionMeta): string => {
  // im-owner：单用户口径统一会话（跨 QQ/微信，2026-11-02 收敛）
  if (session.type === 'im-owner') return 'IM 消息'
  if (session.type === 'im-qq') return 'QQ 消息'
  if (session.type === 'im-wechat') return '微信消息'
  return ''
}

const filteredSessions = computed(() => {
  const needle = query.value.trim().toLocaleLowerCase()
  if (!needle) return props.sessions
  return props.sessions.filter((session) =>
    session.title.toLocaleLowerCase().includes(needle) ||
    sessionSubtitle(session).toLocaleLowerCase().includes(needle),
  )
})

// 按更新时间分组（今天/昨天/更早）
const sessionGroups = computed(() => {
  const now = new Date()
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()
  const groups: { label: string; items: SessionMeta[] }[] = [
    { label: '今天', items: [] },
    { label: '昨天', items: [] },
    { label: '更早', items: [] },
  ]
  for (const s of filteredSessions.value) {
    if (s.updatedAt >= startOfToday) groups[0].items.push(s)
    else if (s.updatedAt >= startOfToday - 86400000) groups[1].items.push(s)
    else groups[2].items.push(s)
  }
  return groups.filter(g => g.items.length > 0)
})

/** 时间行（2026-08-28 整改 → 2026-12-08 下沉到副标题行）：仅「更早」分组显示具体日期，
 *  「今天/昨天」由分组标签承载。日期不再与标题挤在同一行（那样标题只剩 3–4 个字），
 *  而是与 IM 渠道信息共用同一个副标题槽位：「QQ 消息 · 12月3日」。 */
const formatSessionDate = (timestamp: number) => {
  return new Date(timestamp).toLocaleDateString('zh-CN', { month: 'short', day: 'numeric' })
}

const sessionSubline = (session: SessionMeta, groupLabel: string): string =>
  [sessionSubtitle(session), groupLabel === '更早' ? formatSessionDate(session.updatedAt) : '']
    .filter(Boolean)
    .join(' · ')

const onItemKeydown = (e: KeyboardEvent, id: string) => {
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault()
    emit('switchSession', id)
  }
}
</script>

<template>
  <aside class="sidebar" :class="{ 'is-open': isOpen }" :inert="!isOpen" aria-label="会话列表">
    <div class="sidebar-header">
      <button class="new-chat-btn" @click="emit('createSession')">
        <span class="icon-wrap" v-html="UI_PLUS"></span>
        <span>新建对话</span>
      </button>
      <label class="session-search">
        <span class="search-icon" aria-hidden="true">⌕</span>
        <input v-model="query" type="search" placeholder="搜索会话" aria-label="搜索会话" />
        <button v-if="query" type="button" class="clear-search" aria-label="清除搜索" title="清除搜索" @click="query = ''">×</button>
      </label>
    </div>

    <div class="session-list scroll-slim">
      <div v-for="group in sessionGroups" :key="group.label" class="session-group">
        <div class="group-label">{{ group.label }}</div>
        <div v-for="session in group.items" :key="session.id"
             class="session-item" :class="{ active: activeSessionId === session.id }"
             role="button" :tabindex="0"
             :aria-label="session.title"
             :aria-current="activeSessionId === session.id ? 'true' : undefined"
             @click="emit('switchSession', session.id)"
             @keydown="onItemKeydown($event, session.id)">
          <!-- 激活指示条（原型：左侧 accent 竖条） -->
          <span v-if="activeSessionId === session.id" class="s-active-bar"></span>
          <span class="s-icon-wrap">
            <span v-if="session.type === 'im-qq'" class="icon-wrap" v-html="UI_IM_QQ"></span>
            <span v-else-if="session.type === 'im-wechat'" class="icon-wrap" v-html="UI_IM_WECHAT"></span>
            <span v-else-if="session.type !== 'local'" class="icon-wrap" v-html="UI_IM_MAIL"></span>
            <span v-else class="icon-wrap" v-html="UI_MESSAGE"></span>
          </span>
          <span class="s-body">
            <span class="s-title" :title="session.title">{{ session.title }}</span>
            <span v-if="sessionSubline(session, group.label)" class="s-sub">{{ sessionSubline(session, group.label) }}</span>
          </span>
          <!-- 操作列独占宽度（不再绝对定位覆盖时间列），hover/聚焦才显形，宽度常驻不抖动 -->
          <span v-if="session.type === 'local'" class="s-actions">
            <button class="s-action-btn s-fork-btn" @click.stop="emit('forkSession', session.id)" title="分叉对话" aria-label="分叉对话">
              <span class="icon-wrap" v-html="UI_FORK"></span>
            </button>
            <button class="s-action-btn s-del-btn" @click.stop="emit('deleteSession', session.id)" title="删除对话" aria-label="删除对话">
              <svg viewBox="0 0 16 16" width="10" height="10"><path d="M2.5,2.5L13.5,13.5M13.5,2.5L2.5,13.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>
            </button>
          </span>
        </div>
      </div>
    </div>
  </aside>
</template>

<style scoped>
.sidebar {
  width: var(--sidebar-width); min-width: var(--sidebar-width);
  height: 100%;
  /* 半透明玻璃底：透出底层氛围光 */
  background: color-mix(in srgb, var(--chat-bg) 72%, transparent);
  backdrop-filter: var(--sidebar-blur);
  display: flex; flex-direction: column; border-right: 0.5px solid var(--border-subtle);
  color: var(--sidebar-text-color);
  transition: margin-left 0.3s cubic-bezier(0.4,0,0.2,1), opacity 0.3s;
  overflow: hidden;
}
.sidebar:not(.is-open) { margin-left: calc(var(--sidebar-width) * -1); opacity: 0; }

.sidebar-header { padding: 12px; }
/* 新建对话（原型：accent 描边 + 浅 accent 底 + accent 文字） */
.new-chat-btn {
  width: 100%; display: flex; align-items: center; justify-content: center; gap: 6px;
  background: var(--clr-surface-container-lowest); border: 1px solid var(--border-default);
  color: var(--chat-avatar-color); padding: 8px 14px; border-radius: var(--radius-md);
  font-size: 12.5px; font-weight: 500; cursor: pointer; transition: all 0.2s var(--ease-spring);
}
.new-chat-btn:hover { background: color-mix(in srgb, var(--yeli-accent) 20%, transparent); }
.new-chat-btn .icon-wrap { width: 14px; height: 14px; display: flex; }

.session-search {
  display: flex; align-items: center; gap: 6px; margin-top: 10px; min-height: 32px;
  padding: 0 8px; border: 1px solid var(--border-default); border-radius: 8px;
  background: var(--clr-surface-container-lowest); color: var(--text-secondary);
}
.session-search input { min-width: 0; flex: 1; border: 0; outline: 0; background: transparent; color: var(--text-primary); font: inherit; font-size: 12px; }
.session-search input::placeholder { color: var(--text-tertiary); }
.search-icon { font-size: 18px; line-height: 1; }
.clear-search { border: 0; background: transparent; color: var(--text-secondary); cursor: pointer; font-size: 16px; line-height: 1; }
.session-search:focus-within { border-color: var(--border-focus); box-shadow: 0 0 0 3px var(--interactive-focus); }


.session-list { flex: 1; overflow-y: auto; padding: 0 8px 12px; }
.session-list::-webkit-scrollbar { width: 5px; }
.session-list::-webkit-scrollbar-thumb { background: var(--border-default); border-radius: 8px; }
.session-list::-webkit-scrollbar-thumb:hover { background: var(--border-strong); }
.session-list::-webkit-scrollbar-track { background: transparent; }

.session-group { margin-bottom: 8px; }
.group-label {
  padding: 8px 8px 4px;
  font-size: 10.5px; font-weight: 500;
  text-transform: uppercase; letter-spacing: 0.08em;
  color: var(--text-tertiary); opacity: 0.6;
}

.session-item {
  position: relative;
  display: flex; align-items: flex-start; gap: 10px;
  padding: 8px 10px 8px 10px;
  border-radius: var(--radius-md); cursor: pointer; transition: background 0.15s;
  margin-bottom: 1px;
}
.session-item:hover { background: var(--interactive-hover); }
.session-item.active { background: var(--btn-glass-bg); }
/* 键盘可达（2026-08-28 整改）：会话项为可聚焦 div，聚焦时内嵌焦点环 */
.session-item:focus-visible { outline: 2px solid var(--border-focus); outline-offset: -2px; }

/* 激活竖条（原型：左缘 accent 圆头条） */
.s-active-bar {
  position: absolute; left: 0; top: 50%;
  width: 2.5px; height: 20px;
  transform: translateY(-50%);
  border-radius: var(--radius-full);
  background: var(--yeli-accent);
}

.s-icon-wrap { flex-shrink: 0; margin-top: 2px; }
.s-icon-wrap .icon-wrap { width: 14px; height: 14px; display: flex; color: var(--text-tertiary); opacity: 0.5; }
.session-item.active .s-icon-wrap .icon-wrap { color: var(--chat-avatar-color); opacity: 1; }

.s-body { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 1px; }
.s-title {
  font-size: 12.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  color: var(--sidebar-text-color);
}
.session-item.active .s-title { color: var(--text-color); }
.s-sub {
  font-size: 10.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  color: var(--text-tertiary); opacity: 0.7;
}
/* 操作列：常驻占位（宽度不随 hover 变化 → 标题/时间不位移），仅可见性变化 */
.s-actions {
  flex: 0 0 auto; align-self: center; display: flex; align-items: center; gap: 2px;
  opacity: 0; transition: opacity 0.15s;
}
.session-item:hover .s-actions,
.session-item:focus-within .s-actions { opacity: 1; }
.s-action-btn {
  width: 20px; height: 20px; flex: 0 0 20px;
  display: flex; align-items: center; justify-content: center;
  background: transparent; border: none; border-radius: var(--radius-sm);
  color: var(--text-tertiary); cursor: pointer; transition: color 0.15s, background 0.15s;
}
.s-action-btn .icon-wrap { width: 12px; height: 12px; display: flex; }
.s-fork-btn:hover { color: var(--yeli-accent); background: var(--interactive-hover); }
.s-del-btn:hover { color: var(--status-danger); background: var(--interactive-hover); }
.s-action-btn:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 1px; }
@media (prefers-reduced-motion: reduce) {
  .s-actions, .s-action-btn { transition: none; }
}
.sidebar { background: var(--clr-surface-container-low); border-right-color: var(--border-default); }
.new-chat-btn { background: var(--clr-surface-container-lowest); border-color: var(--border-default); color: var(--text-primary); }
.group-label { opacity: 1; color: var(--text-secondary); }
.s-sub { opacity: 1; }
.s-active-bar { background: var(--text-primary); }
.session-item.active { background: var(--interactive-hover); }
.s-icon-wrap .icon-wrap { opacity: 1; }
.session-item:focus-within .s-fork-btn, .session-item:focus-within .s-del-btn { opacity: 1; }
</style>
