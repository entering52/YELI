import { describe, it, expect } from 'vitest'
import {
  CANONICAL_EMOTIONS,
  RECOMMENDED_PRESET_KEYS,
  isCanonicalEmotion,
  normalizeEmotion,
  toPresetId,
} from '@/live2d/emotion'

describe('emotion 词表归一化（三套词表收口）', () => {
  it('canonical 情绪原样通过（R3.5.2 封闭枚举）', () => {
    for (const e of CANONICAL_EMOTIONS) expect(normalizeEmotion(e)).toBe(e)
  })

  it('大小写与空白容错', () => {
    expect(normalizeEmotion('  HAPPY ')).toBe('happy')
    expect(normalizeEmotion('Shy')).toBe('shy')
  })

  it('SenseVoice 额外标签映射到最接近的 canonical', () => {
    expect(normalizeEmotion('laugh')).toBe('happy')
    expect(normalizeEmotion('fearful')).toBe('surprised')
    expect(normalizeEmotion('disgusted')).toBe('angry')
  })

  it('无情绪标记 → null（回落默认表情），且与 neutral 区分', () => {
    expect(normalizeEmotion('normal')).toBeNull()
    expect(normalizeEmotion('unknown')).toBeNull()
    expect(normalizeEmotion('未知')).toBeNull()
    expect(normalizeEmotion('')).toBeNull()
    expect(normalizeEmotion('   ')).toBeNull()
    expect(normalizeEmotion(null)).toBeNull()
    expect(normalizeEmotion(undefined)).toBeNull()
    // neutral 是「平静」这一情绪，不能与 normal（无情绪）混为一谈
    expect(normalizeEmotion('neutral')).toBe('neutral')
    expect(normalizeEmotion('normal')).not.toBe('neutral')
  })

  it('中文别名可用（人设/用户手写配置）', () => {
    expect(normalizeEmotion('开心')).toBe('happy')
    expect(normalizeEmotion('难过')).toBe('sad')
    expect(normalizeEmotion('生气')).toBe('angry')
    expect(normalizeEmotion('惊讶')).toBe('surprised')
    expect(normalizeEmotion('脸红')).toBe('shy')
    expect(normalizeEmotion('困')).toBe('sleepy')
    expect(normalizeEmotion('平静')).toBe('neutral')
  })

  it('未识别串 → null（不猜）', () => {
    expect(normalizeEmotion('furious')).toBeNull()
    expect(normalizeEmotion('🙂')).toBeNull()
  })

  it('isCanonicalEmotion 只认 canonical', () => {
    expect(isCanonicalEmotion('happy')).toBe(true)
    expect(isCanonicalEmotion('laugh')).toBe(false)
    expect(isCanonicalEmotion('normal')).toBe(false)
  })

  it('toPresetId 与 normalizeEmotion 同语义（预设键即 canonical）', () => {
    expect(toPresetId('脸红')).toBe('shy')
    expect(toPresetId('normal')).toBeNull()
  })

  it('推荐预设键 = canonical 全集（模板/文档同步）', () => {
    expect([...RECOMMENDED_PRESET_KEYS]).toEqual([...CANONICAL_EMOTIONS])
  })
})
