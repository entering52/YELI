//! L5 前端服务层 — 记忆星图输入交互（v1.3）— 从 useStarMap 拆出（2026-12-09 大文件拆分 Step 2 收尾）
//! 职责: 画布指针/滚轮/键盘/双击事件与绑定清理；悬停命中 + 星座揭示（hover 点亮、移开 600ms 渐隐）；
//!       拖拽平移 / Shift 框选 / 滚轮缩放 / 方向键焦点 / 选中详情回落缓存。
//! 与 useStarMap 的衔接：所需 ref 与回调经 `StarMapInputDeps` 显式传入，本模块不自建数据状态、
//!       不注册生命周期钩子——`attach` / `dispose` 由 useStarMap 在原来的挂载/清理位置调用（顺序不变）。
//! 规则: R5.2.3（onUnmounted 清理，经 dispose）, R8.3（pointermove rAF 节流、hover 走命中网格）

import type { Ref, ShallowRef } from 'vue'

import { animaGraphDetail, animaWander } from '@/api/anima'
import type { GraphNode } from '@/api/anima'
import {
  hitTest,
  nodesInRect,
  nearestInDirection,
  constellationFor,
  pointInRect,
  type HitGrid,
  type StarMapCamera,
  type StarMapRect,
} from '@/core/starMapHitGrid'
import { zoomAt, canvasPoint } from '@/core/starMapCanvas'

const HOVER_MS = 200 // 悬停节流
const CONSTELLATION_FADE_MS = 600 // 星座揭示移开后渐隐时长

/// useStarMap 交给输入层的 ref 与回调（只读数据 / 回写目标 / 视图与数据动作）
export interface StarMapInputDeps {
  canvasRef: { value: HTMLCanvasElement | null }
  nodes: ShallowRef<GraphNode[]>
  positions: ShallowRef<Float32Array>
  selectedIds: ShallowRef<string[]>
  detailNode: ShallowRef<GraphNode | null>
  focusId: Ref<string>
  showHelp: Ref<boolean>
  offsetX: Ref<number>
  offsetY: Ref<number>
  constellationNodeId: Ref<string | null>
  constellationEdges: Ref<Set<string>>
  constellationAlpha: Ref<number>
  hitGrid: HitGrid
  adjacencyMap: ReadonlyMap<string, string[]>
  loadBtnRect: () => StarMapRect | null // 上一帧绘制的「加载更多」按钮命中区
  reducedMotion: () => boolean
  camera: () => StarMapCamera
  setCamera: (c: StarMapCamera) => void
  invalidate: () => void
  maybeAutoLoad: () => void
  loadMore: () => void
  zoomToFit: () => void
  deleteSelected: () => Promise<void>
}

export function useStarMapInput(deps: StarMapInputDeps) {
  // ── 交互状态 ──
  let hoverTimer: ReturnType<typeof setTimeout> | null = null
  let hoveredId = ''
  // pointermove rAF 节流：同帧多次移动只处理最新坐标（R8.3 主线程帧预算）
  let pointerMovePending = false
  let pointerSX = 0
  let pointerSY = 0
  let pointerMoveRaf = 0
  let interactUntil = 0 // 滚轮缩放等无连续事件源的瞬时交互 → 150ms 60fps 平滑窗口
  let dragMode: 'pan' | 'select' | null = null
  let dragStart = { x: 0, y: 0, ox: 0, oy: 0, sx: 0, sy: 0 }
  let selectionRect: StarMapRect | null = null
  let constellationNeighbors = new Set<string>() // 星座邻居（微光）
  let constellationFading = false
  let constellationFadeStart = 0
  let focusDetailCache: GraphNode | null = null // 已选中节点的详情缓存（hover 移开回落）

  /// 屏幕坐标命中节点（网格懒重建 + 视口剔除，见 core/starMapHitGrid.ts::hitTest）
  function hitNodeAt(sx: number, sy: number): GraphNode | null {
    const canvas = deps.canvasRef.value
    if (!canvas) return null
    const view = deps.camera()
    return hitTest(deps.hitGrid, deps.nodes.value, deps.positions.value, view, canvas.clientWidth, canvas.clientHeight, sx, sy)
  }

  /// 星座揭示：hover 节点 → 点亮关联边 + 邻居微光；移开 → 600ms 渐隐
  function updateConstellation(id: string) {
    if (id) {
      deps.constellationNodeId.value = id
      deps.constellationAlpha.value = 1
      constellationFading = false
      constellationFadeStart = 0
      // v1.4：走邻接索引 O(邻居数)，替代逐边扫描 O(E)；索引仅含 strength ≥ 0.3 关联边
      const revealed = constellationFor(deps.adjacencyMap, id)
      deps.constellationEdges.value = revealed.edges
      constellationNeighbors = revealed.neighbors
      deps.invalidate() // 脏驱动循环下 hover 高亮必须显式置脏
    } else if (deps.constellationNodeId.value) {
      if (deps.reducedMotion()) {
        clearConstellation() // reduced-motion：跳过 600ms 渐隐动画，直接清空
      } else {
        // 移开 → 开始 600ms 渐隐（constellationFading 计入 hasMotion，连续帧推进）
        constellationFading = true
        constellationFadeStart = performance.now()
      }
      deps.invalidate()
    }
  }

  /// 渐隐推进：600ms 内 constellationAlpha 1→0，结束后清空星座状态
  function updateConstellationFade(now: number) {
    if (!constellationFading) return
    const t = (now - constellationFadeStart) / CONSTELLATION_FADE_MS
    if (t >= 1) clearConstellation()
    else deps.constellationAlpha.value = 1 - t
  }

  /// 清空星座揭示状态（渐隐结束 / reduced-motion 直接清空共用）
  function clearConstellation() {
    constellationFading = false
    deps.constellationNodeId.value = null
    deps.constellationEdges.value = new Set()
    constellationNeighbors = new Set()
    deps.constellationAlpha.value = 0
  }

  /// 是否悬停在「加载更多」按钮上
  function isOverLoadBtn(sx: number, sy: number): boolean {
    return pointInRect(deps.loadBtnRect(), sx, sy)
  }

  function onPointerDown(e: PointerEvent) {
    // 左键(0) 选中/框选/平移；中键(1) 平移（备选方案）
    if (e.button !== 0 && e.button !== 1) return
    const canvas = deps.canvasRef.value
    if (!canvas) return
    if (e.button === 1) e.preventDefault() // 阻止中键自动滚动
    const [sx, sy] = canvasPoint(canvas, e)
    // 悬停节流取消
    if (hoverTimer) {
      clearTimeout(hoverTimer)
      hoverTimer = null
    }
    // 加载更多按钮优先命中（左键）
    if (e.button === 0 && isOverLoadBtn(sx, sy)) {
      deps.loadMore()
      return
    }
    const hit = hitNodeAt(sx, sy)
    if (hit && !e.shiftKey && e.button === 0) {
      // 点击节点 → 选中（focus + 详情卡）；双击才 wander
      deps.selectedIds.value = [hit.id]
      deps.focusId.value = hit.id
      deps.detailNode.value = null
      void animaGraphDetail(hit.id)
        .then((d) => {
          // 仅当焦点仍为此节点才写入，避免连续点击/悬停竞态覆盖
          if (deps.focusId.value === hit.id) {
            deps.detailNode.value = d
            focusDetailCache = d
          }
        })
        .catch((e) => { console.warn('[starmap] 点击后取节点详情失败，右侧详情面板不会更新:', e); })
      dragMode = null
      deps.invalidate() // 选中/焦点环变化 → 重绘
    } else if (e.shiftKey && e.button === 0) {
      dragMode = 'select'
      dragStart = { x: sx, y: sy, ox: 0, oy: 0, sx, sy }
      selectionRect = { x: sx, y: sy, w: 0, h: 0 }
      deps.invalidate() // 启动框选连续帧（hasMotion: dragMode）
    } else {
      dragMode = 'pan'
      dragStart = { x: sx, y: sy, ox: deps.offsetX.value, oy: deps.offsetY.value, sx, sy }
    }
  }

  /// 悬停处理（光标 + 命中 + 星座揭示 + 详情节流），rAF 合并后调用
  function processHover(sx: number, sy: number) {
    const canvas = deps.canvasRef.value
    if (!canvas) return
    // 悬停光标：加载更多按钮 → pointer
    if (isOverLoadBtn(sx, sy)) {
      if (canvas.style.cursor !== 'pointer') canvas.style.cursor = 'pointer'
    } else if (canvas.style.cursor === 'pointer') {
      canvas.style.cursor = ''
    }

    // 悬停节流 200ms → 详情（星座揭示同步点亮）
    const hit = hitNodeAt(sx, sy)
    const id = hit?.id ?? ''
    if (id !== hoveredId) {
      hoveredId = id
      updateConstellation(id)
      if (hoverTimer) clearTimeout(hoverTimer)
      hoverTimer = null
      if (id) {
        hoverTimer = setTimeout(async () => {
          try {
            // 仅当仍悬停该节点才写详情，避免与点击选中/快速移走竞态
            if (hoveredId === id) deps.detailNode.value = await animaGraphDetail(id)
          } catch (e) {
            console.warn('[starmap] 悬停取节点详情失败，详情面板保持上一次内容（不打扰用户，但控制台留痕）:', e)
          }
        }, HOVER_MS)
      } else {
        // 移出节点 → 回落到已选中节点的详情缓存
        deps.detailNode.value = focusDetailCache
      }
    }
  }

  function onPointerMove(e: PointerEvent) {
    const canvas = deps.canvasRef.value
    if (!canvas) return
    const [sx, sy] = canvasPoint(canvas, e)

    if (dragMode === 'pan') {
      deps.offsetX.value = dragStart.ox + (sx - dragStart.x)
      deps.offsetY.value = dragStart.oy + (sy - dragStart.y)
      deps.invalidate()
      deps.maybeAutoLoad() // 平移贴近边缘 → 自动翻页
      return
    }
    if (dragMode === 'select') {
      selectionRect = {
        x: Math.min(dragStart.sx, sx),
        y: Math.min(dragStart.sy, sy),
        w: Math.abs(sx - dragStart.sx),
        h: Math.abs(sy - dragStart.sy),
      }
      updateSelection()
      return
    }

    // 悬停路径 rAF 节流：同帧多次 pointermove 只处理最新坐标（R8.3 主线程帧预算）
    pointerSX = sx
    pointerSY = sy
    if (pointerMovePending) return
    pointerMovePending = true
    cancelAnimationFrame(pointerMoveRaf)
    pointerMoveRaf = requestAnimationFrame(() => {
      pointerMovePending = false
      processHover(pointerSX, pointerSY)
    })
  }

  function updateSelection() {
    const rect = selectionRect
    if (!rect) return
    deps.selectedIds.value = nodesInRect(deps.nodes.value, deps.positions.value, deps.camera(), rect)
  }

  function onPointerUp() {
    dragMode = null
    selectionRect = null
    deps.invalidate() // 清除框选矩形残影
  }

  function onWheel(e: WheelEvent) {
    e.preventDefault()
    const canvas = deps.canvasRef.value
    if (!canvas) return
    const [sx, sy] = canvasPoint(canvas, e)
    const factor = e.deltaY < 0 ? 1.1 : 1 / 1.1
    deps.setCamera(zoomAt(deps.camera(), sx, sy, factor)) // 光标锚点
    interactUntil = performance.now() + 150 // 连续滚轮期间保持 60fps 平滑
    deps.invalidate()
    deps.maybeAutoLoad() // 缩放贴近边缘 → 自动翻页
  }

  function onKeydown(e: KeyboardEvent) {
    const list = deps.nodes.value
    if (list.length === 0) return
    if (e.key === 'Escape') {
      deps.selectedIds.value = []
      deps.detailNode.value = null
      selectionRect = null
      deps.focusId.value = ''
      focusDetailCache = null
      deps.showHelp.value = false
      deps.invalidate() // 焦点环/框选矩形清除
      return
    }
    if (e.key === 'Delete' || e.key === 'Backspace') {
      if (deps.selectedIds.value.length > 0) {
        e.preventDefault()
        void deps.deleteSelected()
      }
      return
    }
    if (e.key === 'Enter') {
      if (deps.focusId.value) {
        animaGraphDetail(deps.focusId.value)
          .then((d) => {
            deps.detailNode.value = d
            focusDetailCache = d
          })
          .catch((e) => { console.warn('[starmap] 取焦点节点详情失败，详情面板不会刷新:', e); })
      }
      return
    }
    // 方向键移动焦点到最近节点
    const pos = deps.positions.value
    const idx = list.findIndex((n) => n.id === deps.focusId.value)
    if (idx < 0 || pos.length < list.length * 2) return
    const best = nearestInDirection(pos, list.length, idx, e.key)
    if (best >= 0) {
      deps.focusId.value = list[best].id
      deps.invalidate() // 焦点环移动
    }
  }

  /// 双击：节点 → wander BFS 展开关联（涟漪动画）；空白 → zoom-to-fit 重置视图
  function onDblClick(e: MouseEvent) {
    const canvas = deps.canvasRef.value
    if (!canvas) return
    const [sx, sy] = canvasPoint(canvas, e)
    const hit = hitNodeAt(sx, sy)
    deps.detailNode.value = null
    if (hit) {
      deps.invalidate()
      deps.focusId.value = hit.id
      animaWander(hit.id, 4).catch((e) => { console.warn('[starmap] 触发光点游走失败，点击节点后没有反馈:', e); })
    } else {
      deps.zoomToFit()
    }
  }

  // ── 事件绑定（useStarMap.onMounted / cleanup 在原位置调用）──
  function attach(canvas: HTMLCanvasElement) {
    canvas.addEventListener('pointerdown', onPointerDown)
    canvas.addEventListener('pointermove', onPointerMove)
    canvas.addEventListener('pointerup', onPointerUp)
    canvas.addEventListener('wheel', onWheel, { passive: false })
    canvas.addEventListener('dblclick', onDblClick)
    canvas.tabIndex = 0
    canvas.addEventListener('keydown', onKeydown)
  }

  /// 清理：悬停节流计时器 / pointermove rAF 无条件释放；画布在时解绑全部监听
  function dispose(canvas: HTMLCanvasElement | null) {
    if (hoverTimer) clearTimeout(hoverTimer)
    if (pointerMoveRaf) cancelAnimationFrame(pointerMoveRaf)
    pointerMoveRaf = 0
    pointerMovePending = false
    if (!canvas) return
    canvas.removeEventListener('pointerdown', onPointerDown)
    canvas.removeEventListener('pointermove', onPointerMove)
    canvas.removeEventListener('pointerup', onPointerUp)
    canvas.removeEventListener('wheel', onWheel)
    canvas.removeEventListener('dblclick', onDblClick)
    canvas.removeEventListener('keydown', onKeydown)
  }

  return {
    attach,
    dispose,
    /// 渲染循环读取：拖拽中（平移/框选）需要连续帧
    isDragging: () => dragMode !== null,
    /// 渲染循环读取：滚轮缩放后的 60fps 平滑窗口截止时刻
    interactUntil: () => interactUntil,
    selectionRect: () => selectionRect,
    constellationNeighbors: () => constellationNeighbors,
    isConstellationFading: () => constellationFading,
    advanceConstellationFade: updateConstellationFade,
    /// 删除焦点节点后清空详情回落缓存（deleteSelected 调用）
    clearFocusDetailCache: () => {
      focusDetailCache = null
    },
  }
}
