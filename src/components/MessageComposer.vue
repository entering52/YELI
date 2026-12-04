<script setup lang="ts">
// L6/L7 · Shared chat composer; state stays with callers. Limits §44/45/58.
import { onMounted, useTemplateRef, watch } from 'vue'

const props = withDefaults(defineProps<{
  modelValue: string
  isThinking?: boolean
  isPlayingTts?: boolean
  allowAttachments?: boolean
  allowVoice?: boolean
  isVoiceActive?: boolean
  isRecording?: boolean
  placeholder?: string
}>(), { isThinking: false, isPlayingTts: false, allowAttachments: false, allowVoice: false, isVoiceActive: false, isRecording: false, placeholder: '发消息给夜璃…' })
const emit = defineEmits<{
  'update:modelValue': [value: string]
  send: []
  stop: []
  stopTts: []
  attachMedia: []
  toggleVoice: []
}>()
const textarea = useTemplateRef<HTMLTextAreaElement>('textarea')
function autoGrow() {
  const el = textarea.value
  if (!el) return
  el.style.height = 'auto'
  el.style.height = `${el.scrollHeight}px`
}
function onKeydown(event: KeyboardEvent) {
  if (event.key !== 'Enter' || event.shiftKey || event.isComposing || event.keyCode === 229) return
  event.preventDefault()
  if (props.modelValue.trim()) emit('send')
}
watch(() => props.modelValue, autoGrow, { flush: 'post' })
onMounted(autoGrow)
defineExpose({ focus: () => textarea.value?.focus() })
</script>

<template>
  <div class="message-composer" :class="{ 'is-busy': isThinking || isPlayingTts }">
    <textarea ref="textarea" class="composer-text" :value="modelValue" rows="1"
      :placeholder="isThinking ? '夜璃正在回复…' : placeholder" aria-label="消息"
      title="Enter 发送，Shift+Enter 换行" @keydown="onKeydown"
      @input="emit('update:modelValue', ($event.target as HTMLTextAreaElement).value)"></textarea>
    <div class="composer-toolbar">
      <div class="composer-tools">
        <button v-if="allowAttachments" type="button" class="composer-tool" title="发送图片或视频"
          aria-label="发送图片或视频" @click="emit('attachMedia')">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m21 11-8.5 8.5a6 6 0 0 1-8.5-8.5L13 2a4 4 0 0 1 5.7 5.7l-9 9a2 2 0 0 1-2.8-2.8l8.5-8.5" /></svg>
        </button>
        <slot name="tools" />
        <button v-if="allowVoice" type="button" class="composer-tool voice-tool" :class="{ recording: isRecording, active: isVoiceActive }" :aria-pressed="isVoiceActive" :aria-label="isVoiceActive ? '关闭语音输入' : '开启语音输入'" :title="isVoiceActive ? '关闭语音输入' : '开启语音输入'" @click="emit('toggleVoice')">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 14a3 3 0 0 0 3-3V6a3 3 0 0 0-6 0v5a3 3 0 0 0 3 3Z"/><path d="M19 11a7 7 0 0 1-14 0M12 18v3M8 21h8"/></svg>
        </button>
      </div>
      <button v-if="isPlayingTts" type="button" class="composer-send is-stop" title="打断说话"
        aria-label="打断说话" @click="emit('stopTts')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><rect x="7" y="7" width="10" height="10" rx="1" /></svg>
      </button>
      <button v-else-if="isThinking" type="button" class="composer-send is-stop" title="停止回复"
        aria-label="停止回复" @click="emit('stop')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><rect x="7" y="7" width="10" height="10" rx="1" /></svg>
      </button>
      <button v-else type="button" class="composer-send" :disabled="!modelValue.trim()" title="发送"
        aria-label="发送" @click="emit('send')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 19V5m-6 6 6-6 6 6" /></svg>
      </button>
    </div>
  </div>
</template>

<style scoped>
.message-composer {
  box-sizing: border-box; width: 100%; min-width: 0; padding: 12px;
  border: 1px solid var(--border-default); border-radius: var(--radius-lg);
  background: var(--clr-surface-container-lowest); color: var(--text-primary);
  box-shadow: var(--shadow-sm); transition: border-color 160ms ease, box-shadow 160ms ease;
}
.message-composer:focus-within { border-color: var(--border-focus); box-shadow: 0 0 0 3px var(--interactive-focus); }
.composer-text {
  display: block; width: 100%; min-width: 0; min-height: 32px; max-height: 160px;
  box-sizing: border-box; padding: 4px; resize: none; overflow-y: auto;
  border: 0; outline: none; background: transparent; color: inherit;
  font: inherit; font-size: 13px; line-height: 1.6; letter-spacing: 0;
}
.composer-text::placeholder { color: var(--text-secondary); opacity: 1; }
.composer-toolbar { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 8px; }
.composer-tools { display: flex; align-items: center; gap: 4px; min-width: 0; }
.composer-tool, .composer-send {
  display: inline-flex; align-items: center; justify-content: center; flex: 0 0 32px;
  width: 32px; height: 32px; padding: 0; border: 0; border-radius: 8px; cursor: pointer;
  transition: background 160ms ease, color 160ms ease, transform 160ms ease;
}
.composer-tool { color: var(--text-secondary); background: transparent; }
.composer-tool:hover { background: var(--interactive-hover); color: var(--text-primary); }
.composer-send { background: var(--chat-send-active-bg); color: var(--chat-send-active-text); }
.composer-send:hover:not(:disabled) { transform: translateY(-1px); }
.composer-send:disabled { background: var(--interactive-hover); color: var(--text-tertiary); cursor: not-allowed; }
.composer-tool svg, .composer-send svg { width: 18px; height: 18px; fill: none; stroke: currentColor; stroke-width: 1.8; stroke-linecap: round; stroke-linejoin: round; }
.is-stop svg rect { fill: currentColor; stroke: none; }
button:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 3px; }
@media (prefers-reduced-motion: reduce) { .message-composer, .composer-tool, .composer-send { transition: none; } }
</style>
