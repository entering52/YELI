<script setup lang="ts">
import { entryText, type ChatEntry } from '@/core/chatFlow'

defineProps<{
  isChatHistoryOpen: boolean
  chatHistory: ChatEntry[]
  isPlayingTts: boolean
}>()

const emit = defineEmits<{
  stopTTS: []
  toggleHistory: []
  openChatWindow: []
  clearHistory: []
}>()

const UI_EXPAND = '<svg viewBox="0 0 256 256" fill="currentColor"><path d="M216,48V88a8,8,0,0,1-16,0V56H168a8,8,0,0,1,0-16h40A8,8,0,0,1,216,48ZM88,200H56V168a8,8,0,0,0-16,0v40a8,8,0,0,0,8,8H88a8,8,0,0,0,0-16Zm112-40a8,8,0,0,0-8,8v32H168a8,8,0,0,0,0,16h40a8,8,0,0,0,8-8V168A8,8,0,0,0,200,160ZM56,88V56H88a8,8,0,0,0,0-16H48a8,8,0,0,0-8,8V88a8,8,0,0,0,16,0Z"></path></svg>'
const UI_TRASH = '<svg viewBox="0 0 256 256" fill="currentColor"><path d="M216,48H176V40a24,24,0,0,0-24-24H104A24,24,0,0,0,80,40v8H40a8,8,0,0,0,0,16h8V208a16,16,0,0,0,16,16H192a16,16,0,0,0,16-16V64h8a8,8,0,0,0,0-16ZM96,40a8,8,0,0,1,8-8h48a8,8,0,0,1,8,8v8H96Zm96,168H64V64H192ZM112,104v64a8,8,0,0,1-16,0V104a8,8,0,0,1,16,0Zm48,0v64a8,8,0,0,1-16,0V104a8,8,0,0,1,16,0Z"></path></svg>'
</script>

<template>
  <div class="chat-history-wrap">
    <!-- 向上展开的历史记录 -->
    <Transition name="history-expand">
      <div v-if="isChatHistoryOpen" class="chat-history-panel">
        <div class="history-header">
          <span> 历史记忆</span>
          <div class="header-actions">
            <button v-if="isPlayingTts" class="icon-btn-small stop-tts" @click="emit('stopTTS')" title="打断说话">
              <span style="font-size: 14px; line-height: 1;">🛑</span>
            </button>
            <button class="icon-btn-small expand" @click="emit('openChatWindow')" title="在独立窗口中打开">
              <span class="icon-wrap" v-html="UI_EXPAND"></span>
            </button>
            <button class="icon-btn-small delete" @click="emit('clearHistory')" title="清空记忆">
              <span class="icon-wrap" v-html="UI_TRASH"></span>
            </button>
          </div>
        </div>
        <div class="history-content">
          <div v-for="(msg, index) in chatHistory" :key="index" :class="['msg-bubble', msg.role]">
            {{ entryText(msg) }}
          </div>
          <div v-if="chatHistory.length === 0" class="empty-history">脑袋空空的，暂无记录~</div>
        </div>
      </div>
    </Transition>

    <!-- 矢量线把手：点击向上展开历史记录 -->
    <button
      class="history-handle"
      :class="{ expanded: isChatHistoryOpen }"
      @click="emit('toggleHistory')"
      :title="isChatHistoryOpen ? '收起历史记录' : '展开历史记录'"
    >
      <span class="handle-line"></span>
    </button>
  </div>
</template>

<style scoped>
.icon-wrap { display: flex; justify-content: center; align-items: center; width: 22px; height: 22px; }
.icon-wrap svg { width: 100%; height: 100%; display: block; }

.chat-history-wrap {
  width: 440px;
  max-width: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 4px;
}

.chat-history-panel {
  width: 440px;
  max-width: 100%;
  max-height: 240px;
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: 0.5px solid var(--border-strong);
  border-radius: var(--radius-lg);
  box-shadow: var(--glass-shadow);
  display: flex;
  flex-direction: column;
  overflow: hidden;
  pointer-events: auto;
}
.history-header {
  flex: none;
  padding: var(--spacing-sm) var(--spacing-md);
  border-bottom: 0.5px solid var(--border-default);
  display: flex; justify-content: space-between; align-items: center;
  font-size: 13px; font-weight: 500; color: var(--text-primary);
}
.header-actions { display: flex; gap: 12px; align-items: center; }
.icon-btn-small {
  background: transparent; border: none; cursor: pointer;
  transition: 0.2s; display: flex;
}
.icon-btn-small .icon-wrap { width: 16px; height: 16px; }
.icon-btn-small:hover { transform: scale(1.15); }
.icon-btn-small.expand { color: var(--icon-primary); }
.icon-btn-small.expand:hover { color: var(--text-primary); }
.icon-btn-small.delete { color: var(--status-danger); opacity: 0.8; }
.icon-btn-small.delete:hover { opacity: 1; }
.icon-btn-small.stop-tts { color: var(--status-danger); }
.icon-btn-small.stop-tts:hover { transform: scale(1.2); }

.history-content {
  flex: 1; overflow-y: auto; padding: var(--spacing-md);
  display: flex; flex-direction: column; gap: var(--spacing-md);
  min-height: 0;
}
.history-content::-webkit-scrollbar { width: 4px; }
.history-content::-webkit-scrollbar-thumb { background: var(--border-strong); border-radius: var(--radius-md); }

.msg-bubble {
  max-width: 85%; padding: 10px 14px; border-radius: var(--radius-lg);
  font-size: 13px; line-height: 1.5; color: var(--text-primary);
  /* 英文单词不从中间断开；超长 URL / 路径仍可任意处换行，不撑破气泡 */
  word-break: break-word; overflow-wrap: anywhere;
}
.msg-bubble.user {
  align-self: flex-end; background: var(--settings-accent-bg); border-bottom-right-radius: var(--radius-md);
}
.msg-bubble.assistant {
  align-self: flex-start; background: var(--border-strong);
  border-bottom-left-radius: var(--radius-md); border: 0.5px solid var(--border-default);
}
.empty-history { text-align: center; color: var(--text-tertiary); font-size: 13px; margin-top: 20px; }

/* 矢量线把手 */
.history-handle {
  flex: none;
  width: 440px;
  max-width: 100%;
  height: 18px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: transparent;
  border: none;
  cursor: pointer;
  padding: 0;
  transition: transform 0.2s ease;
}
.history-handle:hover { transform: translateY(-1px); }
.history-handle:active { transform: translateY(0) scale(0.98); }
.history-handle .handle-line {
  display: block;
  width: 64px;
  height: 3px;
  border-radius: var(--radius-md);
  background: var(--border-strong);
  transition: background 0.25s ease, width 0.25s ease;
}
.history-handle:hover .handle-line { background: var(--icon-muted); width: 72px; }
.history-handle.expanded .handle-line { background: var(--interactive-primary); }

.history-expand-enter-active, .history-expand-leave-active {
  transition: all 0.3s cubic-bezier(0.34, 1.56, 0.64, 1);
}
.history-expand-enter-from, .history-expand-leave-to {
  opacity: 0;
  transform: translateY(16px) scale(0.96);
  max-height: 0;
}
</style>
