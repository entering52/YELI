// L5 前端服务层 — yeli_window 位置计算纯函数（镜像 Rust tools/yeli_window.rs）
// 预设方位带 16px 边距；精确坐标/预设最终都经边界钳制，保证至少 100×60 可见。

export const EDGE_MARGIN = 16
export const MIN_VISIBLE_WIDTH = 100
export const MIN_VISIBLE_HEIGHT = 60

export interface WorkArea {
  x: number
  y: number
  width: number
  height: number
}

export interface WindowPositionRequest {
  position?: string | null
  x?: number | null
  y?: number | null
}

export function hasPositionRequest(req: WindowPositionRequest): boolean {
  return req.position != null || req.x != null || req.y != null
}

/** 在给定工作区列表中查找包含点 (x,y) 的显示器（镜像 Rust `available_monitors` 选屏口径） */
export function findWorkAreaContaining(areas: WorkArea[], x: number, y: number): WorkArea | null {
  return areas.find(a => x >= a.x && y >= a.y && x < a.x + a.width && y < a.y + a.height) ?? null
}

export function presetPosition(
  preset: string,
  work: WorkArea,
  winWidth: number,
  winHeight: number,
): { x: number; y: number } | null {
  const centerX = work.x + Math.trunc((work.width - winWidth) / 2)
  const centerY = work.y + Math.trunc((work.height - winHeight) / 2)
  const left = work.x + EDGE_MARGIN
  const right = work.x + work.width - winWidth - EDGE_MARGIN
  const top = work.y + EDGE_MARGIN
  const bottom = work.y + work.height - winHeight - EDGE_MARGIN
  switch (preset) {
    case 'center': return { x: centerX, y: centerY }
    case 'left': return { x: left, y: centerY }
    case 'right': return { x: right, y: centerY }
    case 'top_left': return { x: left, y: top }
    case 'top_right': return { x: right, y: top }
    case 'bottom_left': return { x: left, y: bottom }
    case 'bottom_right': return { x: right, y: bottom }
    default: return null
  }
}

export function clampToWorkArea(
  x: number,
  y: number,
  winWidth: number,
  winHeight: number,
  work: WorkArea,
): { x: number; y: number } {
  const visW = Math.min(MIN_VISIBLE_WIDTH, Math.max(1, winWidth))
  const visH = Math.min(MIN_VISIBLE_HEIGHT, Math.max(1, winHeight))
  const minX = work.x - (winWidth - visW)
  const maxX = work.x + work.width - visW
  const minY = work.y - (winHeight - visH)
  const maxY = work.y + work.height - visH
  const cx = minX > maxX ? work.x : Math.min(Math.max(x, minX), maxX)
  const cy = minY > maxY ? work.y : Math.min(Math.max(y, minY), maxY)
  return { x: cx, y: cy }
}

export function resolveWindowPosition(
  req: WindowPositionRequest,
  work: WorkArea,
  winWidth: number,
  winHeight: number,
  fallback: { x: number; y: number },
): { x: number; y: number } | null {
  if (req.x != null || req.y != null) {
    const rx = req.x ?? fallback.x
    const ry = req.y ?? fallback.y
    return clampToWorkArea(rx, ry, winWidth, winHeight, work)
  }
  if (req.position) {
    const p = presetPosition(req.position, work, winWidth, winHeight)
    return p ? clampToWorkArea(p.x, p.y, winWidth, winHeight, work) : null
  }
  return null
}
