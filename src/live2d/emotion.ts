// src/live2d/emotion.ts
// 情绪词表归一化（单一事实源）—— 2026-09-20 收口三套不一致的词表：
//   ① LLM 标签侧（Rust ai_chat/stream.rs VALID_EMOTIONS）：neutral/happy/sad/angry/surprised/shy/thinking/sleepy
//   ② 语音识别侧（Rust sherpa.rs SENSE_VOICE_EMOTION_TAGS）：额外有 laugh/fearful/disgusted
//   ③ 旧设置页（EmotionLinkSettings）：happy/sad/angry/shy/**normal**
// 归一化后只产出 R3.5.2 的 8 个 canonical 值，或 null（= 无情绪 → 回落默认表情）。
// 预设目录（expressions.json）的键因此只需覆盖 CANONICAL_EMOTIONS，不必覆盖别名全集。
//
// 命名区分（勿合并）：`neutral` 是 canonical 情绪（平静），可有自己的预设；
// `normal` 是旧设置页的"无情绪"标记 → 归一化为 null 表示回落到默认表情。

/** R3.5.2 封闭情绪枚举（与 Live2D 表情一一映射） */
export const CANONICAL_EMOTIONS = [
  'neutral',
  'happy',
  'sad',
  'angry',
  'surprised',
  'shy',
  'thinking',
  'sleepy',
] as const

export type CanonicalEmotion = (typeof CANONICAL_EMOTIONS)[number]

/** 别名 → canonical；null = 语义为「无情绪」（回落到默认表情 / 停止表情通道） */
const EMOTION_ALIASES: Readonly<Record<string, CanonicalEmotion | null>> = {
  // canonical 自身
  neutral: 'neutral',
  happy: 'happy',
  sad: 'sad',
  angry: 'angry',
  surprised: 'surprised',
  shy: 'shy',
  thinking: 'thinking',
  sleepy: 'sleepy',
  // 无情绪标记（旧设置页 normal / 未知 / 空）
  normal: null,
  unknown: null,
  未知: null,
  未确定: null,
  // SenseVoice 额外标签（②）：按语义映射到最接近的 canonical
  laugh: 'happy',
  开心: 'happy',
  高兴: 'happy',
  快乐: 'happy',
  兴奋: 'happy',
  fearful: 'surprised',
  害怕: 'surprised',
  恐惧: 'surprised',
  disgusted: 'angry',
  厌恶: 'angry',
  // 中文别名（人设/用户手写配置可能出现）
  平静: 'neutral',
  中性: 'neutral',
  自然: 'neutral',
  难过: 'sad',
  伤心: 'sad',
  悲伤: 'sad',
  生气: 'angry',
  愤怒: 'angry',
  惊讶: 'surprised',
  惊喜: 'surprised',
  害羞: 'shy',
  脸红: 'shy',
  思考: 'thinking',
  困: 'sleepy',
  困倦: 'sleepy',
  睡: 'sleepy',
}

/** 是否 canonical 情绪（供需要严格判定的调用方使用） */
export function isCanonicalEmotion(value: string): value is CanonicalEmotion {
  return (CANONICAL_EMOTIONS as readonly string[]).includes(value)
}

/**
 * 任意来源的情绪串 → canonical 情绪 | null（null = 无情绪，统一由调用方回落）。
 * 未知串一律 null（对 L3.5.2「未知情绪降级」的**前端侧**补充：Rust 侧 LLM 标签仍降级为
 * neutral 以保留"模型表达了情绪但词不合法"的信息，前端不再二次猜测）。
 */
export function normalizeEmotion(raw: string | null | undefined): CanonicalEmotion | null {
  if (typeof raw !== 'string') return null
  const key = raw.trim().toLowerCase()
  if (!key) return null
  const hit = EMOTION_ALIASES[key]
  return hit === undefined ? null : hit
}

/** 预设查找：归一化后取 presetId；无情绪返回 null（调用方据此 resetExpressionPreset） */
export function toPresetId(raw: string | null | undefined): CanonicalEmotion | null {
  return normalizeEmotion(raw)
}

/**
 * expressions.json 的推荐键集（文档/模板用）：canonical 全集。
 * 缺键不算错误——未命中的 presetId 由调用方按「无可用预设」处理并留日志。
 */
export const RECOMMENDED_PRESET_KEYS: readonly string[] = CANONICAL_EMOTIONS
