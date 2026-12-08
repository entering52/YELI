import type { Live2DModel } from 'pixi-live2d-display/cubism4'

export interface HitTestResult {
  isHit: boolean
  hitAreaName?: string
}

/**
 * 使用 canvas 物理像素坐标进行 hit test
 * canvasX/canvasY 是相对于 canvas 元素的物理像素坐标
 */
export function testModelHit(
  model: Live2DModel,
  canvasX: number,
  canvasY: number,
): HitTestResult {
  const dpr = window.devicePixelRatio || 1
  const stageX = canvasX / dpr
  const stageY = canvasY / dpr

  const localX = (stageX - model.x) / model.scale.x
  const localY = (stageY - model.y) / model.scale.y

  const hitAreas = model.hitTest(localX, localY)
  return {
    isHit: hitAreas.length > 0,
    hitAreaName: hitAreas.length > 0 ? hitAreas[0] : undefined,
  }
}

/**
 * 使用 CSS 像素坐标进行 hit test（直接用于鼠标事件 clientX - rect）
 * CSS 像素坐标等同于 PixiJS stage 坐标（resizeTo: window）
 */
export function testModelHitCss(
  model: Live2DModel,
  cssX: number,
  cssY: number,
): HitTestResult {
  // CSS 坐标即 stage 坐标（PixiJS 自动缩放）
  const localX = (cssX - model.x) / model.scale.x
  const localY = (cssY - model.y) / model.scale.y

  const hitAreas = model.hitTest(localX, localY)
  return {
    isHit: hitAreas.length > 0,
    hitAreaName: hitAreas.length > 0 ? hitAreas[0] : undefined,
  }
}
