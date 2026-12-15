import { describe, it, expect } from 'vitest'
import {
  clampToWorkArea, findWorkAreaContaining, presetPosition, resolveWindowPosition,
  EDGE_MARGIN, MIN_VISIBLE_HEIGHT, MIN_VISIBLE_WIDTH,
} from '@/core/windowPosition'

const work = { x: 0, y: 0, width: 1920, height: 1040 }

describe('windowPosition（镜像 Rust yeli_window 纯函数）', () => {
  it('7 个预设方位', () => {
    expect(presetPosition('center', work, 800, 600)).toEqual({ x: 560, y: 220 })
    expect(presetPosition('left', work, 800, 600)).toEqual({ x: EDGE_MARGIN, y: 220 })
    expect(presetPosition('right', work, 800, 600)).toEqual({ x: 1104, y: 220 })
    expect(presetPosition('top_left', work, 800, 600)).toEqual({ x: 16, y: 16 })
    expect(presetPosition('top_right', work, 800, 600)).toEqual({ x: 1104, y: 16 })
    expect(presetPosition('bottom_left', work, 800, 600)).toEqual({ x: 16, y: 424 })
    expect(presetPosition('bottom_right', work, 800, 600)).toEqual({ x: 1104, y: 424 })
  })

  it('多屏选屏：按点 / 窗口当前位置找到所在显示器工作区', () => {
    const secondary = { x: 1920, y: 0, width: 1920, height: 1040 }
    expect(findWorkAreaContaining([work, secondary], 2500, 100)).toEqual(secondary)
    expect(findWorkAreaContaining([work, secondary], 100, 100)).toEqual(work)
    expect(findWorkAreaContaining([work, secondary], 5000, 100)).toBeNull()
  })

  it('偏移显示器工作区与钳制边界', () => {
    const offset = { x: 1920, y: -100, width: 1600, height: 900 }
    expect(presetPosition('center', offset, 800, 600)).toEqual({ x: 2320, y: 50 })
    expect(clampToWorkArea(-5000, -5000, 800, 600, work)).toEqual({
      x: -(800 - MIN_VISIBLE_WIDTH),
      y: -(600 - MIN_VISIBLE_HEIGHT),
    })
    expect(clampToWorkArea(5000, 5000, 800, 600, work)).toEqual({
      x: 1920 - MIN_VISIBLE_WIDTH,
      y: 1040 - MIN_VISIBLE_HEIGHT,
    })
  })

  it('精确坐标优先于 position，缺省坐标用 fallback', () => {
    expect(resolveWindowPosition(
      { position: 'center', x: 9000, y: -9000 }, work, 800, 600, { x: 0, y: 0 },
    )).toEqual({ x: 1820, y: -540 })
    expect(resolveWindowPosition(
      { x: 100 }, work, 800, 600, { x: 0, y: 300 },
    )).toEqual({ x: 100, y: 300 })
    expect(resolveWindowPosition(
      { position: 'top_left' }, work, 800, 600, { x: 0, y: 0 },
    )).toEqual({ x: 16, y: 16 })
    expect(resolveWindowPosition({}, work, 800, 600, { x: 0, y: 0 })).toBeNull()
  })
})
