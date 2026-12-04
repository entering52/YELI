// src/composables/useTTS.ts
import { ref, shallowRef } from 'vue';
import { useRustConfig } from '@/composables/useRustConfig';
import { useConsole } from '@/composables/useConsole';
import { useLipsync } from '@/composables/useLipsync';
import { getActiveManager } from '@/live2d/bridge';
import { normalizeEmotion } from '@/live2d/emotion';
import { applyEmotionToModel } from '@/composables/useEmotionExpression';
import { broadcastEmotion } from '@/api/emotion';
import type { TtsConfigEntry } from '@/types/config';
import { ttsSynthesize } from '@/api/tts';
import { isConfigDegradedError } from '@/api/rpc';

// 全局状态：确保在不同组件间共享同一个播放队列
interface AudioTask {
  text: string;
  emotion: string;
}

const audioQueue = shallowRef<AudioTask[]>([]);
const isPlayingTTS = ref(false);
const isTtsEnabled = ref(false);

// TTS 配置列表（全局共享，设置面板和主窗口都能访问）
const ttsList = ref<TtsConfigEntry[]>([]);
const activeTtsId = ref('');
const voiceEngine = ref<'sherpa-onnx' | 'external'>('sherpa-onnx')
const sherpaConfig = ref<Record<string, unknown>>({})

let isProcessingQueue = false;
let currentAudio: HTMLAudioElement | null = null;
let currentBlobUrl: string | null = null;

/** 情绪 → 表情（方案2 B3）：统一走 useEmotionExpression 的预设优先/旧绑定回退逻辑。
 *  只做**表情**复核（playMotions=false，避免与 EMOTION_TRIGGER 双播动作）。
 *  无情绪（normal/未识别）时**不动**表情——不要把它当成"清空表情"，
 *  否则回合末衰减为 normal 会把已经生效的面部表情抹掉。 */
const applyEmotionPreset = (emotion: string): void => {
  if (!normalizeEmotion(emotion)) return;
  void applyEmotionToModel(emotion, { playMotions: false }).catch(() => { /* 表情失败不影响放音 */ });
};

/** 表情回落（两窗口一致）：本窗口立即回落不等 IPC，其余窗口经全局事件回落。
 *  2026-09-20 遗留 #4：此前只落本窗口 → 另一个窗口的表情会一直钉住。 */
const resetExpressionEverywhere = (): void => {
  getActiveManager()?.resetExpressionPreset();
  void broadcastEmotion('normal');
};

export function useTTS() {
  const rc = useRustConfig()
  const { addLog } = useConsole();
  const lipsync = useLipsync();

  /**
   * 加载配置：从数据库同步 TTS 开关状态 + 配置列表
   */
  const loadTtsConfig = async () => {
    isTtsEnabled.value = (await rc.get<boolean>('tts.enabled')) ?? false;
    ttsList.value = (await rc.getTtsList()) ?? [];
    activeTtsId.value = (await rc.get<string>('tts.activeId')) ?? '';
    voiceEngine.value = (await rc.get<'sherpa-onnx' | 'external'>('voice.engine')) ?? 'sherpa-onnx'

    // 如果列表不为空但没有选中的配置，默认选中第一个
    if (ttsList.value.length > 0 && !activeTtsId.value) {
      activeTtsId.value = ttsList.value[0].id;
    }

    addLog('info', 'TTS', `语音引擎状态: ${isTtsEnabled.value ? '已开启' : '已关闭'}`);
    await loadSherpaConfig();
  };

  /**
   * 加载 Sherpa 引擎参数
   */
  const loadSherpaConfig = async () => {
    const sherpaKeys = [
      'voice.sherpa.asrModelDir',
      'voice.sherpa.ttsModelDir',
      'voice.sherpa.ttsSpeakerId',
      'voice.sherpa.ttsSpeed',
      'voice.sherpa.numThreads',
    ]
    const batch = await rc.getBatch(sherpaKeys)
    sherpaConfig.value = {
      asrModelDir: (batch?.['voice.sherpa.asrModelDir'] as string) ?? '',
      ttsModelDir: (batch?.['voice.sherpa.ttsModelDir'] as string) ?? '',
      ttsSpeakerId: (batch?.['voice.sherpa.ttsSpeakerId'] as number) ?? 2,
      ttsSpeed: (batch?.['voice.sherpa.ttsSpeed'] as number) ?? 1.0,
      numThreads: (batch?.['voice.sherpa.numThreads'] as number) ?? 2,
    }
  }

  /**
   * 保存 Sherpa 引擎参数
   */
  const saveSherpaConfig = async (key: string, value: unknown) => {
    try {
      await rc.set(`voice.sherpa.${key}`, value)
    } catch (err) {
      if (!isConfigDegradedError(err)) throw err
      // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现；本地值仍乐观更新（本次运行生效）
    }
    if (sherpaConfig.value) {
      sherpaConfig.value[key] = value
    }
  }

  /**
   * 获取当前启用的 TTS 配置
   */
  const getActiveTtsConfig = () => {
    if (!activeTtsId.value || ttsList.value.length === 0) return null;
    return ttsList.value.find((t) => t.id === activeTtsId.value) || ttsList.value[0];
  };

  /**
   * 保存 TTS 配置列表 + 活跃 ID
   */
  const saveTtsConfig = async () => {
    try {
      await rc.set('tts.list', ttsList.value);
      await rc.set('tts.activeId', activeTtsId.value);
      await rc.set('tts.enabled', isTtsEnabled.value);
      await rc.set('voice.engine', voiceEngine.value)
    } catch (err) {
      if (!isConfigDegradedError(err)) throw err
      // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现；此处吞掉避免未处理拒绝（绝不虚报保存成功）
    }
  };

  /**
   * 核心：停止播放并重置队列
   */
  const stopTTS = () => {
    // 用户主动中断 → 立即关闭口型（A2：≤200ms）
    lipsync.close(true);
    // 兜底停表：纯文字模式的随机口型定时器不归 volumes 路径管，
    // 若此处不停，计时器会跨越本回合继续写 ParamMouthOpenY（口型泄漏到下一回合）。
    lipsync.stopRandomAnimation();
    // 程序化驱动回到待机 + 表情回落（方案2/3）
    getActiveManager()?.setInteractionState('idle');
    resetExpressionEverywhere();
    if (currentAudio) {
      currentAudio.pause();
      currentAudio.src = '';
      currentAudio = null;
    }
    if (currentBlobUrl) {
      URL.revokeObjectURL(currentBlobUrl);
      currentBlobUrl = null;
    }
    audioQueue.value = [];
    isProcessingQueue = false;
    isPlayingTTS.value = false;
    addLog('info', 'TTS', '🛑 语音播放已强制停止，队列已清空');
  };

  /**
   * 文字模式（无 TTS）的口型随机动画
   */
  const startTextLipsync = (): void => {
    lipsync.startRandomAnimation();
    getActiveManager()?.setInteractionState('speaking');
  };

  const stopTextLipsync = (): void => {
    lipsync.stopRandomAnimation();
    getActiveManager()?.setInteractionState('idle');
    resetExpressionEverywhere();
  };

  const setVoiceEngine = async (mode: 'sherpa-onnx' | 'external') => {
    voiceEngine.value = mode
    try {
      await rc.set('voice.engine', mode)
    } catch (err) {
      if (!isConfigDegradedError(err)) throw err
      // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现；voiceEngine 乐观更新（本次运行生效）
    }
    await loadTtsConfig()
  }

  /**
   * 对外暴露的入队接口
   */
  const speakSentence = (text: string, emotion: string = 'normal'): Promise<void> => {
    if (!isTtsEnabled.value) {
      // 无 TTS：启动随机口型动画模拟说话
      startTextLipsync();
      return Promise.resolve();
    }

    const cleanText = text.trim();
    if (!cleanText) return Promise.resolve();

    audioQueue.value.push({ text: cleanText, emotion });
    return processQueue();
  };

  /**
   * 队列调度器
   */
  const processQueue = async () => {
    if (isProcessingQueue || audioQueue.value.length === 0) return;

    isProcessingQueue = true;
    isPlayingTTS.value = true;
    // 程序化驱动进入说话态（方案3 C1：说话时微动幅度 ×3.5）
    getActiveManager()?.setInteractionState('speaking');

    while (audioQueue.value.length > 0) {
      const task = audioQueue.value.shift();
      if (!task) continue;

      try {
        await playSingleSentence(task);
      } catch (err) {
        addLog('error', 'TTS', `播放异常: ${err}`);
        lipsync.close(true);
        lipsync.stopRandomAnimation();
      }
    }

    isProcessingQueue = false;
    isPlayingTTS.value = false;
    // 队列播完 → 停随机口型兜底（纯文字模式下 startRandomAnimation 的定时器
    // 不归 volumes 路径管，必须在此显式收口），再回待机 + 表情回落。
    lipsync.stopRandomAnimation();
    getActiveManager()?.setInteractionState('idle');
    resetExpressionEverywhere();
  };

  /** 释放当前音频资源（Blob URL/audio 引用；immediate=true 时瞬移收口口型） */
  const releaseAudioResources = (immediate: boolean): void => {
    lipsync.close(immediate);
    if (currentBlobUrl) {
      URL.revokeObjectURL(currentBlobUrl);
      currentBlobUrl = null;
    }
    currentAudio = null;
  };

  /** 播放失败统一收口：清资源 + 解除队列阻塞 + 记日志 */
  const abortPlayback = (context: string, detail?: unknown): void => {
    releaseAudioResources(true);
    // 兜底停表：失败路径必须一并停随机口型，否则文字模式兜底的定时器会残留
    lipsync.stopRandomAnimation();
    isProcessingQueue = false;
    isPlayingTTS.value = false;
    addLog('error', 'TTS', detail === undefined ? context : `${context}: ${detail}`);
  };

  /**
   * 播放单句逻辑：通过 Rust command 获取音频（API 密钥不经过前端）。
   * 音频以 base64 往返（2026-08-24，见 api/tts.ts），此处解码后建 Blob。
   */
  const playSingleSentence = async (task: AudioTask): Promise<void> => {
    // 本地 sherpa 引擎使用 voice.sherpa.* 配置，不需要 tts.list 外部 provider 条目；
    // 仅 external 模式要求有效的 provider 配置（对应 Rust tts.rs 的 engine 分发）。
    const isSherpa = voiceEngine.value === 'sherpa-onnx';
    const config = isSherpa ? null : getActiveTtsConfig();
    if (!isSherpa && !config) {
      addLog('warning', 'TTS', '没有可用的 TTS 配置，请先在设置中配置');
      return;
    }

    // 音频 MIME 由引擎决定：openai 返回 mp3，其余（sherpa/gpt-sovits/mimo）返回 wav
    const isOpenAi = !isSherpa && config?.engineType === 'openai';
    const result = await ttsSynthesize(task.text, task.emotion);

    // base64 → Uint8Array
    const bin = atob(result.audioBase64);
    const uint8 = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) uint8[i] = bin.charCodeAt(i);

    const blob = new Blob([uint8], { type: isOpenAi ? 'audio/mpeg' : 'audio/wav' });
    currentBlobUrl = URL.createObjectURL(blob);
    const audioUrl = currentBlobUrl;

    const audio = new Audio(audioUrl);
    currentAudio = audio;

    audio.onended = () => {
      // 自然播放结束 → 平滑关闭口型
      releaseAudioResources(false);
    };

    audio.onerror = () => {
      // 播放出错 → 解除队列阻塞（DOM 事件处理器内不能 throw，否则成为未捕获异常卡死队列）
      abortPlayback('音频播放失败');
    };

    try {
      await audio.play();
    } catch (err) {
      // 播放被拒绝（自动播放策略/解码错误）→ 清理资源，避免队列卡死
      abortPlayback('播放失败', err);
      return;
    }

    // 情绪 → 表情预设（方案2 B3）：该句情绪随其音频一起生效
    applyEmotionPreset(task.emotion);

    // 口型驱动（方案1）：后端 RMS 音量数组按播放时钟消费（D1：前端无 AnalyserNode）；
    // 空 volumes（外部引擎解码失败等）→ 降级随机口型兜底
    if (result.volumes && result.volumes.length > 0) {
      lipsync.playVolumes(result.volumes, result.sliceMs);
    } else {
      lipsync.startRandomAnimation();
    }
  };

  return {
    isPlayingTTS,
    isTtsEnabled,
    ttsList,
    activeTtsId,
    loadTtsConfig,
    saveTtsConfig,
    stopTTS,
    speakSentence,
    startTextLipsync,
    stopTextLipsync,
    voiceEngine,
    setVoiceEngine,
    sherpaConfig,
    loadSherpaConfig,
    saveSherpaConfig,
  };
}
