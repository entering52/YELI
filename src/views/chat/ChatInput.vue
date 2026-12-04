<script setup lang="ts">
// L6/L7 · Chat-room adapter for the shared composer. Limits §44/45/58.
import MessageComposer from '@/components/MessageComposer.vue'
defineProps<{ modelValue: string; isThinking: boolean; isPlayingTts: boolean; isVoiceActive: boolean; isRecording: boolean }>()
const emit = defineEmits<{
  'update:modelValue': [value: string]
  send: []
  stop: []
  stopTts: []
  attachMedia: []
  toggleVoice: []
}>()
</script>

<template>
  <footer class="chat-input-area">
    <MessageComposer :model-value="modelValue" :is-thinking="isThinking" :is-playing-tts="isPlayingTts"
      allow-attachments allow-voice :is-voice-active="isVoiceActive" :is-recording="isRecording" @update:model-value="emit('update:modelValue', $event)" @send="emit('send')"
      @stop="emit('stop')" @stop-tts="emit('stopTts')" @attach-media="emit('attachMedia')" @toggle-voice="emit('toggleVoice')" />
  </footer>
</template>

<style scoped>
.chat-input-area { padding: 12px 20px 20px; flex-shrink: 0; min-width: 0; }
@media (max-width: 560px) { .chat-input-area { padding: 8px 12px 12px; } }
</style>
