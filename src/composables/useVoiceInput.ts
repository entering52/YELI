import { useRecorder } from '@/composables/useRecorder'
import { getIpcBridge } from '@/core/ipc'

/** Shared VAD + Whisper input used by Hub and chat-room composers. */
export function useVoiceInput(onText: (text: string) => void | Promise<void>) {
  const recorder = useRecorder()

  const toggle = async () => {
    if (recorder.isAutoVoiceMode.value) {
      recorder.stopAutoVoice()
      return
    }
    await recorder.startAutoVoice(async (wavBytes) => {
      try {
        const { text } = await getIpcBridge().transcribeAudio(wavBytes)
        const clean = text.trim()
        if (clean) await onText(clean)
      } catch (error) {
        console.error('[VoiceInput] transcription failed:', error)
      }
    })
  }

  return { ...recorder, toggleVoice: toggle }
}
