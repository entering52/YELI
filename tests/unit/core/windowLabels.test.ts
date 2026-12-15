import { describe, it, expect } from 'vitest'
import { WINDOW_LABELS, isFloatOverlayLabel } from '@/core/windowLabels'

describe('isFloatOverlayLabel', () => {
  it('matches slot 0 and numbered pool windows', () => {
    expect(isFloatOverlayLabel(WINDOW_LABELS.floatOverlay)).toBe(true)
    expect(isFloatOverlayLabel('float-overlay-1')).toBe(true)
    expect(isFloatOverlayLabel('float-overlay-7')).toBe(true)
  })

  it('rejects other windows and lookalikes', () => {
    expect(isFloatOverlayLabel('hub')).toBe(false)
    expect(isFloatOverlayLabel('float-overlayx')).toBe(false)
    expect(isFloatOverlayLabel('my-float-overlay-1')).toBe(false)
    expect(isFloatOverlayLabel('')).toBe(false)
  })
})
