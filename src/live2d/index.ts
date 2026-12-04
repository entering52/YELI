export type ModelLoadState = 'idle' | 'loading' | 'ready' | 'error' | 'empty'

export { CANONICAL_EMOTIONS, RECOMMENDED_PRESET_KEYS, isCanonicalEmotion, normalizeEmotion, toPresetId } from './emotion'
export type { CanonicalEmotion } from './emotion'

export { testModelHit, testModelHitCss } from './hit-test'
export type { HitTestResult } from './hit-test'

export { LipsyncController, createLipsyncController, mapVolumeToMouth } from './lipsync'
export type { LipsyncClock } from './lipsync'

export { InteractionMotion, InteractionMotionController, ATTENTION_DURATION_S } from './interaction-motion'
export type { InteractionState, InteractionValues, InteractionSampleInput, InteractionMotionOptions } from './interaction-motion'

