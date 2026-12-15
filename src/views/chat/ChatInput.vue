<script setup lang="ts">
// L6/L7 · Chat-room adapter for the shared composer. Limits §44/45/58.
import MessageComposer from '@/components/MessageComposer.vue'
import type { ComposerAttachment } from '@/composables/useComposerAttachments'
defineProps<{ modelValue: string; isThinking: boolean; isPlayingTts: boolean; isVoiceActive: boolean; isRecording: boolean; attachments?: ComposerAttachment[] }>()
const emit = defineEmits<{
  'update:modelValue': [value: string]
  send: []
  stop: []
  stopTts: []
  attachMedia: []
  toggleVoice: []
  pasteFiles: [files: File[]]
  removeAttachment: [id: string]
  previewAttachment: [url: string]
}>()
</script>

<template>
  <footer class="chat-input-area">
    <MessageComposer :model-value="modelValue" :is-thinking="isThinking" :is-playing-tts="isPlayingTts"
      allow-attachments allow-voice :is-voice-active="isVoiceActive" :is-recording="isRecording" :attachments="attachments" @update:model-value="emit('update:modelValue', $event)" @send="emit('send')"
      @stop="emit('stop')" @stop-tts="emit('stopTts')" @attach-media="emit('attachMedia')" @toggle-voice="emit('toggleVoice')"
      @paste-files="emit('pasteFiles', $event)" @remove-attachment="emit('removeAttachment', $event)" @preview-attachment="emit('previewAttachment', $event)" />
  </footer>
</template>

<style scoped>
.chat-input-area { padding: 12px 20px 20px; flex-shrink: 0; min-width: 0; }
@media (max-width: 560px) { .chat-input-area { padding: 8px 12px 12px; } }
</style>
