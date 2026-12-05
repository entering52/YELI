import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockStore, mockLoad } from '../../mocks/tauri-store'

// Mock pixi-live2d-display before useMotion's import chain (→ useLive2D → Live2DManager) tries to load Cubism 4 runtime
vi.mock('pixi-live2d-display/cubism4', () => ({
  Live2DModel: { from: vi.fn() },
}))
vi.mock('pixi.js', () => {
  const actual = { utils: { TextureCache: {}, BaseTextureCache: {}, clearTextureCache: vi.fn() } }
  return { ...actual, Application: vi.fn(() => ({
    view: {} as HTMLCanvasElement,
    stage: { addChild: vi.fn(), removeChild: vi.fn(), children: [] },
    renderer: { render: vi.fn(), resize: vi.fn(), resolution: 1 },
    ticker: { maxFPS: 30, start: vi.fn(), stop: vi.fn() },
  })) }
})

import { useMotion } from '@/composables/useMotion'

describe('useMotion', () => {
  beforeEach(() => {
    mockStore.get.mockReset()
    mockStore.set.mockReset()
    mockStore.save.mockReset()
    mockLoad.mockReset()
    mockLoad.mockResolvedValue(mockStore)
  })

  it('initial state is closed', () => {
    const motion = useMotion()
    expect(motion.isActionListOpen.value).toBe(false)
    expect(motion.isEditingActions.value).toBe(false)
    expect(motion.currentMotions.value).toEqual({})
  })

  it('openActionPanel shows bubble when manager is null', async () => {
    const motion = useMotion()
    const bubble = () => {}
    const spy = vi.fn()
    await motion.openActionPanel(null, spy, () => {})
    expect(spy).toHaveBeenCalled()
  })

  it('openActionPanel reads aliases from store', async () => {
    mockStore.get.mockResolvedValue(null)
    mockLoad.mockResolvedValue(mockStore)

    const motion = useMotion()
    const manager = {
      getMotionList: () => ({ idle: ['tap', 'wave'] }),
    }
    const closeMenu = vi.fn()
    await motion.openActionPanel(manager, () => {}, closeMenu)
    expect(motion.isActionListOpen.value).toBe(true)
    expect(motion.currentMotions.value).toEqual({ idle: ['tap', 'wave'] })
    expect(closeMenu).toHaveBeenCalled()
  })

  it('openActionPanel with active model uses its path', async () => {
    mockStore.get
      .mockResolvedValueOnce('active-1')
      .mockResolvedValueOnce([{ id: 'active-1', path: 'http://example.com/m1/m1.model3.json' }])
    mockLoad.mockResolvedValue(mockStore)

    const motion = useMotion()
    const manager = { getMotionList: () => ({}) }
    await motion.openActionPanel(manager, () => {}, () => {})
    expect(motion.isActionListOpen.value).toBe(true)
  })

  it('toggleActionEditMode switches between edit/view', () => {
    const motion = useMotion()
    motion.toggleActionEditMode()
    expect(motion.isEditingActions.value).toBe(true)
    motion.toggleActionEditMode()
    expect(motion.isEditingActions.value).toBe(false)
  })

  it('saveMotionAliases does nothing when no store initialized', async () => {
    const motion = useMotion()
    const spy = vi.fn()
    await motion.saveMotionAliases(spy)
    expect(spy).not.toHaveBeenCalled()
  })

  it('playAction calls manager.playSpecificMotion', () => {
    const motion = useMotion()
    const manager = { playSpecificMotion: vi.fn() }
    motion.playAction(manager, 'idle', 1)
    expect(manager.playSpecificMotion).toHaveBeenCalledWith('idle', 1)
  })

  it('playAction without manager does not throw', () => {
    const motion = useMotion()
    expect(() => motion.playAction(null, 'idle', 0)).not.toThrow()
  })
})
