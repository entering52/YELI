//! L5 前端服务层 — 记忆星图（v1.3）
//! 职责: 星图数据拉取（keyset 分页）/ 布局 Worker 桥接 / Canvas2D 渲染循环 /
//!       涟漪激活扩散 / 框选删除 / 时间轴裁剪 / 交互（平移缩放悬停点击键盘）
//! 规则: R3.4.3（用户可查看编辑删除）, R5.1.1（invoke 只在 api/）, R5.2.3（onUnmounted 清理）,
//!       R8.6.4, 禁 >16ms 主线程帧预算

import { ref, shallowRef, onUnmounted, onMounted } from 'vue'

import {
  animaGraphQuery,
  animaGraphDetail,
  animaWander,
  animaDeleteMemory,
  onGraphActivation,
  onGraphChanged,
} from '@/api/anima'
import type {
  GraphPage,
  GraphNode,
  GraphEdge,
  GraphCursor,
  GraphActivationPayload,
} from '@/api/anima'
import { onConfigChanged } from '@/api/events'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { useRustConfig } from '@/composables/useRustConfig'
// 批 262 刀四：删除记忆必须过确认门（P0——此前按一下 Delete 键就永久删掉选中的记忆）
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'
import { readStarMapTokens, type StarMapTokens } from '@/core/starMapTokens'
import StarmapLayoutWorker from '@/workers/starmap-layout?worker'
// P9: 纯渲染辅助拆至 core/starMapRender.ts（节点绘制/半径/边 LOD 裁剪，无响应式依赖可单测）
import {
  drawNode,
  drawEdges,
  nodeRadius,
  createEdgeLodFilter,
  RADIUS_MIN,
  RADIUS_RANGE,
  DEFAULT_LOD_THRESHOLDS,
} from '@/core/starMapRender'
// 配色公式唯一来源（2026-09-22，Q6(f)）：涟漪描边取色相锚点，节点配色由 starMapRender 内部调用
import { CB_POS_HUE, HUE_POS_BASE } from '@/core/memoryColor'

/// 本文件内固定规格常量（**不在** docs/记忆系统.md §13.6 键表内 → 不接配置，裁决范围外）
const HOVER_MS = 200 // 悬停节流
const FPS_IDLE = 30
const FPS_ACTIVE = 60
const FRAME_BUDGET_MS = 16
const CONSTELLATION_FADE_MS = 600 // 星座揭示移开后渐隐时长
const LOAD_BTN_W = 96 // 加载更多按钮宽度
const LOAD_BTN_H = 28 // 加载更多按钮高度
const LOAD_BTN_BOTTOM = 12 // 加载更多按钮距画布底部
const AUTO_LOAD_THROTTLE_MS = 800 // 自动翻页节流间隔
const CULL_MARGIN = 40 // 视口剔除余量 px（覆盖最大半径 5 + 光晕 ~13 + 描边/焦点环）

/// ── 与后端同源的默认值（配置缺失时回落；改了必须同时对齐 Rust 侧）──
/// 星座邻接过滤阈值：规格「仅 strength ≥ 0.3 的关联边」。
/// 与请求体 `minStrength` 是**同一个规格参数**，曾在本文件硬编码两份（裁决 Q6(e) 合一）。
/// 权威值仍在后端 —— 前端传 `GraphQueryRequest::default().min_strength`（`anima/graph.rs:46`）时
/// 后端才套用 `anima.starmap.minStrength` 配置，故此处只需保证两处同源，**不读配置**。
const EDGE_MIN_STRENGTH_DEFAULT = 0.3
/// 单页节点数：**必须传服务端默认值 500**（`GraphQueryRequest::default().limit`，`anima/graph.rs:38`）。
/// 后端 `anima/graph.rs:600` 的门是「请求字段 == 改造前默认值时才套用 `anima.starmap.page.limit`」，
/// 传 300 会让该配置键对星图窗口**永久失效**（本项目已静默失效过一次）。
/// 传 500 是这套设计的正确编码方式：前端以「等于默认值」表达「我无意见」。**不要去改那道门。**
const GRAPH_PAGE_LIMIT_DEFAULT = 500
/// 累计节点上限默认值：文档 §13.6 / 附录 C 均为 `maxNodes = 2000`
/// （perf_budget 明写「BFS 有 maxNodes=2000 硬顶」）。原代码自造 3000，是第二真相源，已删。
const MAX_TOTAL_NODES_DEFAULT = 2000
/// 涟漪参数默认值（文档 §13.6：hopIntervalMs=350 / decay=0.6 / durationMs=1400）
const RIPPLE_HOP_INTERVAL_MS_DEFAULT = 350
const RIPPLE_DECAY_DEFAULT = 0.6
const RIPPLE_DURATION_MS_DEFAULT = 1400
/// FR 力导向参数默认值（文档 §13.6：iterationsPerFrame=1 / temperatureDecay=0.95）
const FORCE_ITERATIONS_PER_FRAME_DEFAULT = 1
const FORCE_TEMPERATURE_DECAY_DEFAULT = 0.95

interface Ripple {
  /// 每跳 (ringIndex → nodeIds)，ring0 = 源节点 ∩ 当前页
  rings: string[][]
  startedAt: number
}

export function useStarMap(canvasRef: { value: HTMLCanvasElement | null }) {
  // ── 数据状态 ──
  const page = shallowRef<GraphPage | null>(null)
  const nodes = shallowRef<GraphNode[]>([])
  const edges = shallowRef<GraphEdge[]>([])
  const positions = shallowRef<Float32Array>(new Float32Array(0))
  const loading = ref(false)
  const error = ref('')
  const cursor = shallowRef<GraphCursor | null>(null)
  const allLoaded = ref(false)
  const truncated = ref(false) // 达到 maxNodes 上限被截断

  // ── 时间轴 ──
  // （原 `timelineBins = ref(50)` 已删——裁决 Q6(a)：该 ref 声明后**零读取点**，全库仅「定义 + 导出」
  //   两行，是一个「看起来有分桶功能」的假象；时间轴实际用原生 range 滑块按 cutoffTime 裁剪。
  //   文档 §13.6 的 `timeline.bins=50` 保留但标注「未实现」。）
  const cutoffTime = ref<number | null>(null) // null = 全量
  const timelineMax = ref(0)

  // ── 交互状态 ──
  // 批 262 刀四：删除选中记忆的确认门（见 deleteSelected）
  const { confirm } = useConfirm()
  const selectedIds = shallowRef<string[]>([])
  const detailNode = shallowRef<GraphNode | null>(null)
  const focusId = ref('') // 键盘焦点
  const colorBlind = ref(false)
  const showArchived = ref(false)

  // ── 配置（`anima.starmap.*`，裁决 Q5：只用逐键 ConfigGet，不扩 acl.rs）──
  // 星图窗口在 `acl.rs:62-70` 的 ConfigGet 七窗口白名单内，但**不在** ConfigGetBatch 的
  // hub/chat-room/deskpet/settings 白名单内；为一个只读展示窗口新开批量读权限收益≈0
  // （省几次本地 IPC）而风险非零（扩大权限面），故一律逐键 `useRustConfig().get()`，
  // 开窗时 Promise.all 并发（每键一次 invoke，共 ~10 次，仅开窗发生）。
  // 框架层无默认值兜底 → 调用方自 `?? default`（照心境/节律类设置读取的写法）。
  const enabled = ref(true) // anima.starmap.enabled（false：设置页隐藏入口 + 窗口显示禁用提示）
  const maxTotalNodes = ref(MAX_TOTAL_NODES_DEFAULT) // anima.starmap.maxNodes
  const lodThresholds = ref<readonly [number, number]>(DEFAULT_LOD_THRESHOLDS) // anima.starmap.lodThresholds
  const rippleHopIntervalMs = ref(RIPPLE_HOP_INTERVAL_MS_DEFAULT) // anima.starmap.ripple.hopIntervalMs
  const rippleDecay = ref(RIPPLE_DECAY_DEFAULT) // anima.starmap.ripple.decay
  const rippleDurationMs = ref(RIPPLE_DURATION_MS_DEFAULT) // anima.starmap.ripple.durationMs
  const forceIterationsPerFrame = ref(FORCE_ITERATIONS_PER_FRAME_DEFAULT) // anima.starmap.force.iterationsPerFrame
  const forceTemperatureDecay = ref(FORCE_TEMPERATURE_DECAY_DEFAULT) // anima.starmap.force.temperatureDecay

  /// 配置键全清单（开窗时并发读；热更新按 key 前缀匹配后再查这张表）
  const STAR_MAP_CONFIG_KEYS = [
    'anima.starmap.enabled',
    'anima.starmap.colorBlindSafe',
    'anima.starmap.showArchived',
    'anima.starmap.maxNodes',
    'anima.starmap.lodThresholds',
    'anima.starmap.ripple.hopIntervalMs',
    'anima.starmap.ripple.decay',
    'anima.starmap.ripple.durationMs',
    'anima.starmap.force.iterationsPerFrame',
    'anima.starmap.force.temperatureDecay',
  ] as const

  /// 数值守卫：配置里可能是字符串/NaN/负数（手改 yeli_rust.json），一律回落默认值并留默认行为
  function cfgNumber(raw: unknown, fallback: number): number {
    return typeof raw === 'number' && Number.isFinite(raw) ? raw : fallback
  }
  function cfgBool(raw: unknown, fallback: boolean): boolean {
    return typeof raw === 'boolean' ? raw : fallback
  }
  /// LOD 二元组守卫：必须恰好两个有限数值且升序，否则整组回落默认
  function cfgLod(raw: unknown, fallback: readonly [number, number]): readonly [number, number] {
    if (Array.isArray(raw) && raw.length === 2) {
      const [a, b] = raw
      if (typeof a === 'number' && typeof b === 'number' && Number.isFinite(a + b) && a < b) return [a, b]
    }
    return fallback
  }

  /// 单键 → ref 应用；返回副作用类型（redraw = 重绘，reload = 数据需重取，none = 下次自然生效）
  function applyStarmapConfig(key: string, raw: unknown): 'redraw' | 'reload' | 'none' {
    switch (key) {
      case 'anima.starmap.enabled':
        enabled.value = cfgBool(raw, true)
        return 'redraw'
      case 'anima.starmap.colorBlindSafe':
        colorBlind.value = cfgBool(raw, false)
        return 'redraw'
      case 'anima.starmap.showArchived':
        showArchived.value = cfgBool(raw, false)
        return 'reload'
      case 'anima.starmap.maxNodes':
        maxTotalNodes.value = Math.max(1, Math.floor(cfgNumber(raw, MAX_TOTAL_NODES_DEFAULT)))
        return 'redraw'
      case 'anima.starmap.lodThresholds':
        lodThresholds.value = cfgLod(raw, DEFAULT_LOD_THRESHOLDS)
        return 'redraw'
      case 'anima.starmap.ripple.hopIntervalMs':
        rippleHopIntervalMs.value = Math.max(1, cfgNumber(raw, RIPPLE_HOP_INTERVAL_MS_DEFAULT))
        return 'none' // 下一次涟漪起效（已在飞的涟漪保持原节奏，不闪断）
      case 'anima.starmap.ripple.decay':
        rippleDecay.value = cfgNumber(raw, RIPPLE_DECAY_DEFAULT)
        return 'none'
      case 'anima.starmap.ripple.durationMs':
        rippleDurationMs.value = Math.max(1, cfgNumber(raw, RIPPLE_DURATION_MS_DEFAULT))
        return 'none'
      case 'anima.starmap.force.iterationsPerFrame':
        // 上限 8：该值直接进 Worker 的每帧迭代循环（`starmap-layout.ts:298`），
        // 键可被手改 yeli_rust.json 写进任意大数 → 不设上限会让布局线程整帧空转（R8.6.4 帧预算）
        forceIterationsPerFrame.value = Math.min(
          8,
          Math.max(1, Math.floor(cfgNumber(raw, FORCE_ITERATIONS_PER_FRAME_DEFAULT))),
        )
        return 'none' // 随下一次 set-graph 消息下发 Worker（见 layoutNodes）
      case 'anima.starmap.force.temperatureDecay':
        // 冷却系数必须落在 (0, 1]：>1 会让温度逐帧发散（`starmap-layout.ts:284` 的
        // `temperature * temperatureDecay`）→ 节点坐标 NaN/飞散，属配置可引入的自伤
        forceTemperatureDecay.value = Math.min(
          1,
          Math.max(0.1, cfgNumber(raw, FORCE_TEMPERATURE_DECAY_DEFAULT)),
        )
        return 'none'
      default:
        return 'none'
    }
  }

  /// 开窗一次性并发拉取全部键；任一键失败按「未配置」处理（回落文档默认值 = 改造前行为）
  async function loadStarmapConfig() {
    const cfg = useRustConfig()
    const values = await Promise.all(
      STAR_MAP_CONFIG_KEYS.map((k) => cfg.get(k).catch(() => null)),
    )
    let needRedraw = false
    for (let i = 0; i < STAR_MAP_CONFIG_KEYS.length; i++) {
      const effect = applyStarmapConfig(STAR_MAP_CONFIG_KEYS[i], values[i])
      if (effect === 'redraw') needRedraw = true
    }
    if (needRedraw) invalidate()
    // showArchived 若被配置打开，首帧数据就是按 includeArchived=false 拉的 → 重取一次
    if (showArchived.value) void reload()
  }

  /// 热更新（config://changed）：`theme`/`*` 之外，只认本窗口关心的 `anima.starmap.` 前缀
  async function onStarmapConfigChanged(key: string) {
    if (!(STAR_MAP_CONFIG_KEYS as readonly string[]).includes(key)) return
    let raw: unknown = null
    try {
      raw = await useRustConfig().get(key)
    } catch {
      return // 读失败保持现值（不清零、不回落——避免一次 IPC 抖动把用户配置打回默认）
    }
    const effect = applyStarmapConfig(key, raw)
    if (effect === 'redraw') invalidate()
    else if (effect === 'reload') void reload()
  }

  // ── 视图变换（平移/缩放）──
  const scale = ref(1)
  const offsetX = ref(0)
  const offsetY = ref(0)

  // ── 内部状态 ──
  let worker: Worker | null = null
  let requestGeneration = 0 // 数据拉取代次：reload/新请求 ++，陈旧响应丢弃（R8.3 取消陈旧异步）
  let layoutGeneration = 0 // 布局代次：set-graph ++，Worker 陈旧 positions 包丢弃
  let rafId = 0
  let lastFrame = 0
  let running = true
  let renderDirty = true // 脏标记：数据/视图/交互变更置位；空闲时循环停摆 0 帧成本
  let resizeTimer: ReturnType<typeof setTimeout> | null = null
  let reducedMotion = false
  let motionQuery: MediaQueryList | null = null
  let hoverTimer: ReturnType<typeof setTimeout> | null = null
  let graphChangedTimer: ReturnType<typeof setTimeout> | null = null
  let pendingReload = false // 窗口隐藏期间收到 graph-changed → 延迟到恢复可见时执行
  let hoveredId = ''
  // pointermove rAF 节流：同帧多次移动只处理最新坐标（R8.3 主线程帧预算）
  let pointerMovePending = false
  let pointerSX = 0
  let pointerSY = 0
  let pointerMoveRaf = 0
  let ripples: Ripple[] = []
  let ripplesWereActive = false // 上帧仍有涟漪 → 涟漪耗尽后补一帧清除残影
  let interactUntil = 0 // 滚轮缩放等无连续事件源的瞬时交互 → 150ms 60fps 平滑窗口
  // ── 布局缓存（Worker 回传的原始 id 序 + 坐标；nodes.value 变化时按 id 重投影）──
  let layoutIds: string[] = [] // Worker 侧节点顺序（idsVersion 变更包携带）
  let layoutIdsVersion = -1
  let layoutPos = new Float32Array(0) // Worker 侧顺序的坐标
  let dragMode: 'pan' | 'select' | null = null
  let dragStart = { x: 0, y: 0, ox: 0, oy: 0, sx: 0, sy: 0 }
  let selectionRect: { x: number; y: number; w: number; h: number } | null = null
  /** 事件登记器（R47）：onMounted 内逐条登记，cleanup 统一释放；竞态安全
   *  （cleanup 先于注册 resolve 时，迟到的监听器由登记器立即释放） */
  const listeners = createUnlistenRegistry()
  const cursorStyle = 'grab'

  // ── 每帧热路径缓存（R8.3：边查找 / LOD 裁剪结果仅数据变更时重建）──
  let nodeIndexMap = new Map<string, number>() // id → list 下标，边绘制查 index 代替 findIndex
  let nodeIndexSrc: readonly GraphNode[] | null = null // nodeIndexMap 对应的 list 引用

  /// id→下标索引：list 引用变化时重建一次（draw 边绘制 / applyLayout 重投影 / 涟漪共用）
  function ensureNodeIndex(list: readonly GraphNode[]): Map<string, number> {
    if (nodeIndexSrc !== list) {
      nodeIndexMap.clear()
      for (let i = 0; i < list.length; i++) nodeIndexMap.set(list[i].id, i)
      nodeIndexSrc = list
    }
    return nodeIndexMap
  }
  // P9: LOD 边裁剪缓存工厂（原 lodCache + getEdgesForDraw 迁至 core/starMapRender.ts）
  const getEdgesForDraw = createEdgeLodFilter()
  // ── 星座揭示邻居邻接索引（v1.4：hover 从 O(E) 降到 O(邻居数)；仅 edges 变更时重建）──
  let adjacencyMap = new Map<string, string[]>() // nodeId → 相连节点 id（strength ≥ 0.3）

  // ── 悬停命中空间索引（R8.3：hover 从 O(n) 降到 O(邻域 cell)）──
  const HIT_CELL = 50 // 命中网格边长（世界坐标 px）
  let hitGridDirty = true
  let hitGridBounds = { x0: 0, y0: 0, cols: 1, rows: 1 }
  let hitGrid = new Map<number, number[]>()
  let hitGridSrc: readonly GraphNode[] | null = null // hitGrid 对应的 list 引用

  // ── 星座揭示 / 帮助 / 视图控件状态 ──
  const showHelp = ref(false)
  const constellationNodeId = ref<string | null>(null)
  const constellationEdges = ref<Set<string>>(new Set()) // "fromId|toId" 关联边集合
  const constellationAlpha = ref(1)
  let constellationNeighbors = new Set<string>() // 星座邻居（微光）
  let constellationFading = false
  let constellationFadeStart = 0
  let focusDetailCache: GraphNode | null = null // 已选中节点的详情缓存（hover 移开回落）
  let loadBtnRect: { x: number; y: number; w: number; h: number } | null = null
  let lastAutoLoad = 0

  // ── CSS Token 缓存（避免每帧 getComputedStyle 触发样式重计算）──
  // 批 262 刀四：读取逻辑搬到 core/starMapTokens.ts（本文件破 800 行线，加确认门必须先搬走一块）
  let cachedTokens: StarMapTokens | null = null
  function cacheTokens(): StarMapTokens {
    return (cachedTokens ??= readStarMapTokens())
  }

  // ── Worker 桥接 ──
  function initWorker() {
    if (worker) return
    worker = new StarmapLayoutWorker()
    worker.onmessage = (e: MessageEvent) => {
      if (e.data?.type === 'positions') {
        // 陈旧代次（reload/scrub 后旧图的迟到包）直接丢弃——不污染新图坐标
        if (e.data.generation !== layoutGeneration) return
        if (e.data.nodeIds) {
          layoutIds = e.data.nodeIds as string[]
          layoutIdsVersion = e.data.idsVersion as number
        } else if (e.data.idsVersion !== layoutIdsVersion) {
          // id 集合已变但携带 nodeIds 的包还没到/已丢——保守跳过这拍，等下一拍
          return
        }
        layoutPos = e.data.positions as Float32Array
        applyLayout()
      }
    }
  }

  /**
   * 布局重投影：Worker 顺序 (layoutIds/layoutPos) → 当前 nodes.value 顺序。
   * 两端顺序一致（常态：worker 保持 IPC 顺序）时零拷贝直用 transferable buffer；
   * 不一致（时间轴裁剪/本地删除后）按 id 查表重排；缺位（新节点坐标未返回）填 NaN
   * → draw/hitTest 的视口比较对 NaN 恒 false，自然跳过，不闪原点。
   */
  function applyLayout() {
    const list = nodes.value
    if (layoutIds.length === 0 || list.length === 0) {
      positions.value = new Float32Array(0)
      hitGridDirty = true
      return
    }
    let identical = layoutIds.length === list.length
    if (identical) {
      for (let i = 0; i < list.length; i++) {
        if (list[i].id !== layoutIds[i]) {
          identical = false
          break
        }
      }
    }
    if (identical) {
      positions.value = layoutPos
    } else {
      const idx = ensureNodeIndex(list)
      const aligned = new Float32Array(list.length * 2).fill(Number.NaN)
      for (let i = 0; i < layoutIds.length; i++) {
        const t = idx.get(layoutIds[i])
        if (t !== undefined) {
          aligned[t * 2] = layoutPos[i * 2]
          aligned[t * 2 + 1] = layoutPos[i * 2 + 1]
        }
      }
      positions.value = aligned
    }
    hitGridDirty = true
    invalidate()
  }

  function layoutNodes(list: GraphNode[]) {
    if (!worker || list.length === 0) return
    const canvas = canvasRef.value
    const w = canvas?.clientWidth ?? 800
    const h = canvas?.clientHeight ?? 600
    const k = Math.sqrt((w * h) / list.length) * 0.6 // v1.3: k = sqrt(w*h/N) * 0.6（常量公式，不进配置）
    worker.postMessage({
      type: 'set-graph',
      generation: ++layoutGeneration,
      nodes: list.map((n) => ({ id: n.id, createdAt: n.createdAt })),
      k,
      // 力导向参数来自配置 `anima.starmap.force.*`（worker 侧 `:369-370` 覆盖其内置默认值）
      temperatureDecay: forceTemperatureDecay.value,
      iterationsPerFrame: forceIterationsPerFrame.value,
    })
  }

  // ── 数据拉取（keyset 分页）──
  async function loadPage(c: GraphCursor | null) {
    if (loading.value || allLoaded.value) return
    // 安全上限：已加载节点达到 maxNodes → 停止翻页并提示已达上限
    // （按全量 page 计数——时间轴裁剪只是渲染过滤，Worker/内存成本以全量为准）
    if ((page.value?.nodes.length ?? nodes.value.length) >= maxTotalNodes.value) {
      allLoaded.value = true
      truncated.value = true
      return
    }
    const generation = ++requestGeneration
    loading.value = true
    error.value = ''
    try {
      const p = await animaGraphQuery({
        focalId: null,
        radiusHops: 2,
        cursor: c,
        // 500 = 服务端默认值，**不是**「随便一个大数」：后端只在该字段 == 默认值时才套用
        // `anima.starmap.page.limit` 配置（anima/graph.rs:600），传别的值会让配置永久失效
        limit: GRAPH_PAGE_LIMIT_DEFAULT,
        // 0.3 = 服务端默认值，同理（后端 `graph.rs:603` 才套用 `anima.starmap.minStrength`）；
        // 与 rebuildAdjacency 的邻接过滤共用同一常量（裁决 Q6(e)）
        minStrength: EDGE_MIN_STRENGTH_DEFAULT,
        includeArchived: showArchived.value,
        maxEdgesPerNode: 12,
      })
      // 陈旧响应（期间已 reload/再翻页）丢弃——不污染新图数据（R8.3 取消陈旧异步）
      if (generation !== requestGeneration) return
      const merged = mergePage(p)
      // Worker 布局始终喂「全量 page 节点」（时间轴裁剪只是渲染层过滤，见 scrubTimeline——
      // 裁剪不再重跑布局，坐标按 id 从布局缓存重投影，节点原位显隐）
      const prevPageNodes = page.value?.nodes ?? []
      const prevIds = new Set(prevPageNodes.map((n) => n.id))
      const newNodes = merged.nodes.filter((n) => !prevIds.has(n.id))
      page.value = merged
      nodes.value = applyTimeline(merged.nodes)
      edges.value = merged.edges
      cursor.value = p.nextCursor
      allLoaded.value = p.nextCursor === null
      timelineMax.value = merged.latestCreated
      if (worker) {
        if (prevPageNodes.length === 0) {
          // 冷启动 / 全量重建：完整 set-graph（圆盘初始化 + 温度重置）
          layoutNodes(merged.nodes)
        } else if (newNodes.length > 0) {
          // 增量翻页：仅把新节点及其「入射边」交给 worker（布局只在 add-nodes 用边做邻居质心放置，
          // 力模型无弹簧项，无需全量边列表），沿用当前布局，不重置
          const newIds = new Set(newNodes.map((n) => n.id))
          const incidentEdges = merged.edges.filter((e) => newIds.has(e.fromId) || newIds.has(e.toId))
          worker.postMessage({ type: 'add-nodes', nodes: newNodes, edges: incidentEdges })
        }
      }
      applyLayout() // nodes.value 变更 → 立即按布局缓存重投影（新节点坐标未回传前 NaN 不绘制）
    } catch (e) {
      if (generation === requestGeneration) error.value = String(e)
    } finally {
      // 仅当前代次允许清 loading——否则 reload 后新请求的 loading 被旧请求误清
      if (generation === requestGeneration) {
        loading.value = false
        invalidate()
      }
    }
  }

  function mergePage(p: GraphPage): GraphPage {
    const prev = page.value
    let merged: GraphPage
    if (!prev) {
      merged = p
    } else {
      const byId = new Map<string, GraphNode>()
      for (const n of prev.nodes) byId.set(n.id, n)
      for (const n of p.nodes) byId.set(n.id, n)
      const seen = new Set<string>()
      const edgesMerged: GraphEdge[] = []
      for (const e of [...prev.edges, ...p.edges]) {
        const key = e.fromId + '|' + e.toId
        if (!seen.has(key)) {
          seen.add(key)
          edgesMerged.push(e)
        }
      }
      merged = {
        nodes: [...byId.values()],
        edges: edgesMerged,
        nextCursor: p.nextCursor,
        truncated: p.truncated,
        totalActive: p.totalActive,
        earliestCreated: Math.min(prev.earliestCreated, p.earliestCreated),
        latestCreated: Math.max(prev.latestCreated, p.latestCreated),
      }
    }
    rebuildAdjacency(merged.edges) // 星座邻居索引随边集变更重建（v1.4）
    return merged
  }

  /// 星座揭示邻居邻接索引重建：O(E) 建一次，hover 后 O(1) 查邻居（仅 strength ≥ 默认下限的关联边）
  function rebuildAdjacency(edgeList: readonly GraphEdge[]) {
    adjacencyMap.clear()
    for (const e of edgeList) {
      if (e.strength < EDGE_MIN_STRENGTH_DEFAULT) continue // 规格：仅 strength ≥ 0.3 的关联边（与请求同源）
      const a = adjacencyMap.get(e.fromId)
      if (a) a.push(e.toId)
      else adjacencyMap.set(e.fromId, [e.toId])
      const b = adjacencyMap.get(e.toId)
      if (b) b.push(e.fromId)
      else adjacencyMap.set(e.toId, [e.fromId])
    }
  }

  function getNeighbors(nodeId: string): string[] {
    return adjacencyMap.get(nodeId) ?? []
  }

  function applyTimeline(list: GraphNode[]): GraphNode[] {
    if (cutoffTime.value === null) return list
    return list.filter((n) => n.createdAt <= cutoffTime.value!)
  }

  function loadMore() {
    if (cursor.value) loadPage(cursor.value)
  }

  function reload() {
    // 作废在途请求 + 布局缓存（陈旧响应/迟到 positions 包按代次丢弃），
    // 再解除 loading 门（否则在途请求会让 loadPage 静默 no-op → reload 丢失）
    requestGeneration++
    loading.value = false
    page.value = null
    cursor.value = null
    allLoaded.value = false
    truncated.value = false
    nodes.value = []
    edges.value = []
    layoutIds = []
    layoutIdsVersion = -1
    layoutPos = new Float32Array(0)
    positions.value = new Float32Array(0)
    hitGridDirty = true
    invalidate()
    loadPage(null)
  }

  /// 强制下一帧立即重绘（主题切换等 CSS 变量变更后调用，避免等下一帧预算窗口）
  function redraw() {
    lastFrame = 0
    invalidate()
  }

  // ── 时间轴裁剪 ──
  /// scrub 只做渲染层过滤 + 布局缓存重投影（O(n)，零 Worker 通信）：
  /// 节点原位显隐，不再全量 set-graph 重跑力导向（旧实现每次 input 事件重排整图）
  function scrubTimeline(t: number) {
    cutoffTime.value = t === 0 ? null : t
    nodes.value = applyTimeline(page.value?.nodes ?? [])
    edges.value = page.value?.edges ?? []
    applyLayout()
  }

  // ── 涟漪（激活扩散）──
  function spawnRipple(sourceIds: string[]) {
    // prefers-reduced-motion：抑制扩散环动画（纯装饰层），激活本身仍由记忆图数据体现
    if (reducedMotion) return
    const cur = page.value
    if (!cur || nodes.value.length === 0) return
    const nodeIds = new Set(nodes.value.map((n) => n.id))
    const onPage = sourceIds.filter((id) => nodeIds.has(id))
    if (onPage.length === 0) return

    const adj = new Map<string, Set<string>>()
    for (const e of cur.edges) {
      if (!nodeIds.has(e.fromId) || !nodeIds.has(e.toId)) continue
      if (!adj.has(e.fromId)) adj.set(e.fromId, new Set())
      if (!adj.has(e.toId)) adj.set(e.toId, new Set())
      adj.get(e.fromId)!.add(e.toId)
      adj.get(e.toId)!.add(e.fromId)
    }

    const rings: string[][] = [onPage]
    const visited = new Set<string>(onPage)
    let frontier = onPage
    // 超大规模图收缩涟漪跳数（配置 `lodThresholds[1]`，原为自造的 LOD_ULTRA=2000，已与节点/边 LOD 同源）
    const maxHops = nodes.value.length > lodThresholds.value[1] ? 1 : 4
    for (let hop = 0; hop < maxHops; hop++) {
      const next: string[] = []
      for (const id of frontier) {
        for (const nb of adj.get(id) ?? []) {
          if (!visited.has(nb)) {
            visited.add(nb)
            next.push(nb)
          }
        }
      }
      if (next.length === 0) break
      rings.push(next)
      frontier = next
    }

    ripples.push({ rings, startedAt: performance.now() })
    if (ripples.length > 8) ripples.shift()
    invalidate()
  }

  function drawRipples(ctx: CanvasRenderingContext2D, now: number) {
    if (ripples.length === 0 && !ripplesWereActive) return
    ripples = ripples.filter((r) => now - r.startedAt < rippleDurationMs.value)
    // 耗尽的那一帧本身已清底重绘（本函数在 draw 尾部），置位复位即可——
    // 不能在"空"分支无条件 invalidate（否则空闲时每帧自我置脏 → 循环永不停摆）
    ripplesWereActive = ripples.length > 0
    if (ripples.length === 0) return
    const pos = positions.value
    const list = nodes.value
    if (pos.length === 0) return
    const idx = ensureNodeIndex(list) // 复用 id→下标索引（原实现每涟漪帧重建全量 posMap）
    const sc = scale.value
    const ox = offsetX.value
    const oy = offsetY.value
    ctx.save()
    ctx.globalCompositeOperation = 'lighter'
    for (const r of ripples) {
      const elapsed = now - r.startedAt
      for (let ring = 0; ring < r.rings.length; ring++) {
        const t = elapsed - ring * rippleHopIntervalMs.value
        if (t < 0) continue
        const intensity = Math.max(0, 1 - t / rippleDurationMs.value) * Math.pow(rippleDecay.value, ring)
        if (intensity <= 0.02) continue
        const hue = colorBlind.value ? CB_POS_HUE : HUE_POS_BASE
        ctx.strokeStyle = `hsla(${hue}, 85%, 70%, ${intensity})`
        ctx.lineWidth = 1.5
        for (const id of r.rings[ring]) {
          const i = idx.get(id)
          if (i === undefined) continue
          const px = pos[i * 2]
          const py = pos[i * 2 + 1]
          if (!Number.isFinite(px)) continue
          const baseR = RADIUS_MIN + RADIUS_RANGE // 最大半径
          const radius = baseR + 24 * (1 - intensity)
          ctx.beginPath()
          ctx.arc(px * sc + ox, py * sc + oy, radius, 0, Math.PI * 2)
          ctx.stroke()
        }
      }
    }
    ctx.restore()
  }

  // ── 绘制主循环 ──
  function draw() {
    const canvas = canvasRef.value
    if (!canvas) return
    const ctx = canvas.getContext('2d')
    if (!ctx) return

    // DPI/尺寸同步单一入口（resize 事件与绘制帧共用，消除双份测量逻辑）
    syncCanvasSize(canvas)
    const dpr = window.devicePixelRatio || 1
    const w = canvas.clientWidth
    const h = canvas.clientHeight
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)

    const now = performance.now()
    const t0 = now
    const tokens = cacheTokens()
    updateConstellationFade(now) // 星座揭示渐隐推进（每帧按时间插值）

    const list = nodes.value
    const pos = positions.value

    // 底色（画布固定深色）
    ctx.fillStyle = tokens.bgColor
    ctx.fillRect(0, 0, w, h)

    if (list.length > 0 && pos.length >= list.length * 2) {
      const sc = scale.value
      const ox = offsetX.value
      const oy = offsetY.value
      // 节点 LOD（v1.4）：大数据集按缩放切换廉价绘制路径
      // 节点 LOD 与边 LOD 共用同一组 `lodThresholds`（裁决 Q6(b)：原节点侧自造 1000/2000）
      const lod = lodThresholds.value
      const nodeLod = list.length > lod[1] ? 2 : list.length > lod[0] ? 1 : 0

      // 视口剔除：可见世界坐标 AABB（R8.3 — 屏外节点/边直接跳过绘制）
      const margin = CULL_MARGIN / sc
      const viewL = (0 - ox) / sc - margin
      const viewR = (w - ox) / sc + margin
      const viewT = (0 - oy) / sc - margin
      const viewB = (h - oy) / sc + margin
      const inViewX = (x: number) => x >= viewL && x <= viewR
      const inViewY = (y: number) => y >= viewT && y <= viewB

      // id→index 缓存：list 引用变化时重建（消除每帧 findIndex O(E×N)，R8.3）
      ensureNodeIndex(list)

      // 归档层：最先绘制、alpha×0.3、不可交互
      // （去掉 list.some() 前置 O(n) 扫描——无归档节点时内层 if 直接跳过，等价且省一次全扫）
      ctx.save()
      ctx.globalAlpha = 0.3
      const cbMode = colorBlind.value // 帧内一次读取，热路径免重复 .value
      for (let i = 0; i < list.length; i++) {
        const n = list[i]
        if (!n.isArchived) continue
        const px = pos[i * 2]
        const py = pos[i * 2 + 1]
        if (!inViewX(px) || !inViewY(py)) continue
        drawNode(ctx, n, px * sc + ox, py * sc + oy, { colorBlind: cbMode, screenScale: sc, lod: nodeLod })
      }
      ctx.restore()

      // 边按透明度桶批量提交 path；星座高亮保留独立桶，避免每条边 beginPath/stroke。
      const edgeList = getEdgesForDraw(list, edges.value, lod)
      drawEdges(ctx, edgeList, nodeIndexMap, pos, {
        scale: sc,
        offsetX: ox,
        offsetY: oy,
        width: w,
        height: h,
        edgeColor: tokens.edgeColor,
        highlightColor: tokens.constellationColor,
        highlighted: constellationEdges.value,
        highlightAlpha: constellationAlpha.value,
      })
      ctx.globalAlpha = 1

      // 活跃节点
      const focused = focusId.value
      const constellNb = constellationNeighbors
      for (let i = 0; i < list.length; i++) {
        const n = list[i]
        if (n.isArchived) continue
        const px = pos[i * 2]
        const py = pos[i * 2 + 1]
        if (!inViewX(px) || !inViewY(py)) continue
        const x = px * sc + ox
        const y = py * sc + oy
        if (n.id === focused) {
          ctx.save()
          ctx.strokeStyle = tokens.focusColor
          ctx.lineWidth = 2
          ctx.beginPath()
          ctx.arc(x, y, nodeRadius(n) + 3, 0, Math.PI * 2)
          ctx.stroke()
          ctx.restore()
        }
        // 星座邻居微光（+2px，随渐隐衰减）
        const glowBoost = constellNb.has(n.id) ? 2 * constellationAlpha.value : 0
        drawNode(ctx, n, x, y, { colorBlind: cbMode, screenScale: sc, glowBoost, lod: nodeLod })
      }
    }

    // 帧预算检查：超 16ms 提前退出（规格 v1.3 — 跳过涟漪/框选/UI 装饰层）
    if (performance.now() - t0 > FRAME_BUDGET_MS) return

    // 涟漪在最上层
    drawRipples(ctx, now)

    // 框选矩形（颜色随主题：暗色画布用亮色、亮色画布用暗色，走 --starmap-* token）
    if (selectionRect) {
      ctx.save()
      ctx.strokeStyle = tokens.focusColor
      ctx.lineWidth = 1
      ctx.setLineDash([4, 4])
      ctx.strokeRect(selectionRect.x, selectionRect.y, selectionRect.w, selectionRect.h)
      ctx.fillStyle = tokens.edgeColor
      ctx.fillRect(selectionRect.x, selectionRect.y, selectionRect.w, selectionRect.h)
      ctx.restore()
    }

    // 加载状态提示 + 加载更多按钮（底部居中，可点击翻页）/ 已达上限提示
    loadBtnRect = null
    if (list.length > 0) {
      ctx.save()
      ctx.font = '12px system-ui, -apple-system, sans-serif'
      ctx.textAlign = 'right'
      ctx.textBaseline = 'bottom'
      if (loading.value) {
        ctx.globalAlpha = 0.8
        ctx.fillStyle = tokens.focusColor
        ctx.fillText('加载中…', w - 12, h - 12)
      }
      ctx.restore()
      if (truncated.value) {
        // 已达上限：显示 "已达上限 (N/MAX)"，不再绘制可点击的加载按钮
        ctx.save()
        ctx.font = '12px system-ui, -apple-system, sans-serif'
        const label = `已达上限 (${list.length}/${maxTotalNodes.value})`
        ctx.textAlign = 'center'
        ctx.textBaseline = 'middle'
        const tw = ctx.measureText(label).width
        const bx = (w - tw) / 2 - 12
        const by = h - LOAD_BTN_H - LOAD_BTN_BOTTOM
        ctx.globalAlpha = 0.4
        ctx.fillStyle = tokens.edgeColor
        ctx.fillRect(bx, by, tw + 24, LOAD_BTN_H)
        ctx.globalAlpha = 0.85
        ctx.strokeStyle = tokens.edgeColor
        ctx.lineWidth = 1
        ctx.strokeRect(bx + 0.5, by + 0.5, tw + 23, LOAD_BTN_H - 1)
        ctx.fillStyle = tokens.focusColor
        ctx.fillText(label, w / 2, by + LOAD_BTN_H / 2)
        ctx.restore()
      } else if (!allLoaded.value && !loading.value) {
        const bx = (w - LOAD_BTN_W) / 2
        const by = h - LOAD_BTN_H - LOAD_BTN_BOTTOM
        loadBtnRect = { x: bx, y: by, w: LOAD_BTN_W, h: LOAD_BTN_H }
        ctx.save()
        // 玻璃风格加载更多按钮
        ctx.globalAlpha = 0.5
        ctx.fillStyle = tokens.edgeColor
        ctx.fillRect(bx, by, LOAD_BTN_W, LOAD_BTN_H)
        ctx.globalAlpha = 0.85
        ctx.strokeStyle = tokens.edgeColor
        ctx.lineWidth = 1
        ctx.strokeRect(bx + 0.5, by + 0.5, LOAD_BTN_W - 1, LOAD_BTN_H - 1)
        ctx.fillStyle = tokens.focusColor
        ctx.textAlign = 'center'
        ctx.textBaseline = 'middle'
        ctx.fillText('加载更多', bx + LOAD_BTN_W / 2, by + LOAD_BTN_H / 2)
        ctx.restore()
      }
    }
  }

  function toWorld(sx: number, sy: number): [number, number] {
    return [(sx - offsetX.value) / scale.value, (sy - offsetY.value) / scale.value]
  }

  // ── 视图控件（缩放 / 适配 / 自动翻页）──
  /// 以视口中心为锚点缩放 factor 倍
  function zoomBy(factor: number) {
    const canvas = canvasRef.value
    if (!canvas) return
    const w = canvas.clientWidth
    const h = canvas.clientHeight
    const ns = Math.min(6, Math.max(0.2, scale.value * factor))
    const [wx, wy] = toWorld(w / 2, h / 2)
    offsetX.value = w / 2 - wx * ns
    offsetY.value = h / 2 - wy * ns
    scale.value = ns
    invalidate()
  }

  function zoomIn() {
    zoomBy(1.3)
  }

  function zoomOut() {
    zoomBy(1 / 1.3)
  }

  /// 视图适配：计算全部节点包围盒，40px 内边距铺满视口
  function zoomToFit() {
    const canvas = canvasRef.value
    if (!canvas) return
    const list = nodes.value
    const pos = positions.value
    if (list.length === 0 || pos.length < list.length * 2) return
    let minX = Infinity
    let minY = Infinity
    let maxX = -Infinity
    let maxY = -Infinity
    for (let i = 0; i < list.length; i++) {
      const x = pos[i * 2]
      const y = pos[i * 2 + 1]
      if (x < minX) minX = x
      if (y < minY) minY = y
      if (x > maxX) maxX = x
      if (y > maxY) maxY = y
    }
    if (!Number.isFinite(minX) || !Number.isFinite(minY)) return // 全部坐标未返回（NaN）→ 跳过
    const PADDING = 40
    const w = canvas.clientWidth
    const h = canvas.clientHeight
    const bw = Math.max(1, maxX - minX)
    const bh = Math.max(1, maxY - minY)
    const ns = Math.min(6, Math.max(0.2, Math.min((w - PADDING * 2) / bw, (h - PADDING * 2) / bh)))
    scale.value = ns
    offsetX.value = w / 2 - ((minX + maxX) / 2) * ns
    offsetY.value = h / 2 - ((minY + maxY) / 2) * ns
    invalidate()
  }

  /// 自动翻页：平移/缩放后视口贴近节点分布边缘且未全部加载 → loadMore（800ms 节流）
  function maybeAutoLoad() {
    if (allLoaded.value || loading.value || truncated.value || !cursor.value) return
    const now = performance.now()
    if (now - lastAutoLoad < AUTO_LOAD_THROTTLE_MS) return
    const canvas = canvasRef.value
    if (!canvas) return
    const list = nodes.value
    const pos = positions.value
    if (list.length === 0 || pos.length < list.length * 2) return
    let minX = Infinity
    let minY = Infinity
    let maxX = -Infinity
    let maxY = -Infinity
    for (let i = 0; i < list.length; i++) {
      const x = pos[i * 2]
      const y = pos[i * 2 + 1]
      if (x < minX) minX = x
      if (y < minY) minY = y
      if (x > maxX) maxX = x
      if (y > maxY) maxY = y
    }
    if (!Number.isFinite(minX) || !Number.isFinite(minY)) return // 全部坐标未返回（NaN）→ 跳过
    const [wx0, wy0] = toWorld(0, 0)
    const [wx1, wy1] = toWorld(canvas.clientWidth, canvas.clientHeight)
    const mX = Math.max((wx1 - wx0) * 0.5, 80)
    const mY = Math.max((wy1 - wy0) * 0.5, 80)
    // 视口任一边落在内容包围盒内且贴近其边缘 → 翻页
    // （排除视口整体位于内容外/完全包含内容的情况，避免平移远离时级联翻页）
    const nearEdge =
      (wx0 >= minX && wx0 <= maxX && wx0 < minX + mX) ||
      (wx1 >= minX && wx1 <= maxX && wx1 > maxX - mX) ||
      (wy0 >= minY && wy0 <= maxY && wy0 < minY + mY) ||
      (wy1 >= minY && wy1 <= maxY && wy1 > maxY - mY)
    if (nearEdge) {
      lastAutoLoad = now
      loadMore()
    }
  }

  // ── 交互 ──
  /// 命中网格 key：row-major 编码
  function cellKeyFor(ix: number, iy: number): number {
    return iy * hitGridBounds.cols + ix
  }

  function clampCell(v: number, max: number): number {
    return v < 0 ? 0 : v >= max ? max - 1 : v
  }

  /// 重建命中网格：按节点世界坐标分桶到 HIT_CELL 网格（O(n)；positions/list 变更时置 dirty 懒重建）
  function rebuildHitGrid() {
    const list = nodes.value
    const pos = positions.value
    const n = list.length
    hitGrid.clear()
    if (n === 0 || pos.length < n * 2) {
      hitGridBounds = { x0: 0, y0: 0, cols: 1, rows: 1 }
      hitGridSrc = list
      hitGridDirty = false
      return
    }
    // 先扫出世界包围盒，再分桶（两次 O(n)，远低于 O(n²) 全扫）
    let x0 = Infinity
    let y0 = Infinity
    let x1 = -Infinity
    let y1 = -Infinity
    for (let i = 0; i < n; i++) {
      const px = pos[i * 2]
      const py = pos[i * 2 + 1]
      if (px < x0) x0 = px
      if (py < y0) y0 = py
      if (px > x1) x1 = px
      if (py > y1) y1 = py
    }
    const cols = Math.max(1, Math.ceil((x1 - x0 + 1) / HIT_CELL))
    const rows = Math.max(1, Math.ceil((y1 - y0 + 1) / HIT_CELL))
    hitGridBounds = { x0, y0, cols, rows }
    for (let i = 0; i < n; i++) {
      const ix = clampCell(Math.floor((pos[i * 2] - x0) / HIT_CELL), cols)
      const iy = clampCell(Math.floor((pos[i * 2 + 1] - y0) / HIT_CELL), rows)
      const key = cellKeyFor(ix, iy)
      const cell = hitGrid.get(key)
      if (cell) cell.push(i)
      else hitGrid.set(key, [i])
    }
    hitGridSrc = list
    hitGridDirty = false
  }

  function hitTest(sx: number, sy: number): GraphNode | null {
    const pos = positions.value
    const list = nodes.value
    const canvas = canvasRef.value
    if (!canvas || list.length === 0 || pos.length < list.length * 2) return null
    // 视口剔除：把屏幕坐标反算到世界 AABB，屏外节点跳过（R8.3 — 5000 节点 hover 仍 O(可见数)）
    const cw = canvas.clientWidth
    const ch = canvas.clientHeight
    const safe = CULL_MARGIN + 6 // 命中半径上限
    const ox = offsetX.value
    const oy = offsetY.value
    const sc = scale.value
    const wx0 = (0 - ox) / sc - safe
    const wx1 = (cw - ox) / sc + safe
    const wy0 = (0 - oy) / sc - safe
    const wy1 = (ch - oy) / sc + safe

    // 空间索引懒重建：positions 变更（dirty）或 list 引用变化时重建一次
    if (hitGridDirty || hitGridSrc !== list) rebuildHitGrid()

    // 指针反算到世界坐标，命中半径（最大节点命中半径 8 屏 px）换算世界单位 → 圈出待查 cell
    const b = hitGridBounds
    const wpx = (sx - ox) / sc
    const wpy = (sy - oy) / sc
    const hitRWorld = (RADIUS_MIN + RADIUS_RANGE + 3) / sc
    const radiusCells = Math.max(1, Math.ceil(hitRWorld / HIT_CELL))
    const cx = Math.floor((wpx - b.x0) / HIT_CELL)
    const cy = Math.floor((wpy - b.y0) / HIT_CELL)
    let best: GraphNode | null = null
    let bestD = Infinity
    for (let gy = Math.max(0, cy - radiusCells); gy <= Math.min(b.rows - 1, cy + radiusCells); gy++) {
      for (let gx = Math.max(0, cx - radiusCells); gx <= Math.min(b.cols - 1, cx + radiusCells); gx++) {
        const cell = hitGrid.get(cellKeyFor(gx, gy))
        if (!cell) continue
        for (let k = 0; k < cell.length; k++) {
          const i = cell[k]
          const n = list[i]
          if (n.isArchived) continue
          const px = pos[i * 2]
          const py = pos[i * 2 + 1]
          if (px < wx0 || px > wx1 || py < wy0 || py > wy1) continue
          const x = px * sc + ox
          const y = py * sc + oy
          const d = Math.hypot(sx - x, sy - y)
          if (d < Math.max(6, nodeRadius(n) + 3) && d < bestD) {
            bestD = d
            best = n
          }
        }
      }
    }
    return best
  }

  /// 星座揭示：hover 节点 → 点亮关联边 + 邻居微光；移开 → 600ms 渐隐
  function updateConstellation(id: string) {
    if (id) {
      constellationNodeId.value = id
      constellationAlpha.value = 1
      constellationFading = false
      constellationFadeStart = 0
      // v1.4：走邻接索引 O(邻居数)，替代逐边扫描 O(E)；索引仅含 strength ≥ 0.3 关联边
      const nb = getNeighbors(id)
      const keys = new Set<string>()
      for (const n of nb) {
        // 双向 key 覆盖实际边的两种朝向，draw 里按真实 fromId|toId 查命中
        keys.add(id + '|' + n)
        keys.add(n + '|' + id)
      }
      constellationEdges.value = keys
      constellationNeighbors = new Set(nb)
      invalidate() // 脏驱动循环下 hover 高亮必须显式置脏
    } else if (constellationNodeId.value) {
      if (reducedMotion) {
        // reduced-motion：跳过 600ms 渐隐动画，直接清空
        constellationFading = false
        constellationNodeId.value = null
        constellationEdges.value = new Set()
        constellationNeighbors = new Set()
        constellationAlpha.value = 0
      } else {
        // 移开 → 开始 600ms 渐隐（constellationFading 计入 hasMotion，连续帧推进）
        constellationFading = true
        constellationFadeStart = performance.now()
      }
      invalidate()
    }
  }

  /// 渐隐推进：600ms 内 constellationAlpha 1→0，结束后清空星座状态
  function updateConstellationFade(now: number) {
    if (!constellationFading) return
    const t = (now - constellationFadeStart) / CONSTELLATION_FADE_MS
    if (t >= 1) {
      constellationFading = false
      constellationNodeId.value = null
      constellationEdges.value = new Set()
      constellationNeighbors = new Set()
      constellationAlpha.value = 0
    } else {
      constellationAlpha.value = 1 - t
    }
  }

  /// 是否悬停在「加载更多」按钮上
  function isOverLoadBtn(sx: number, sy: number): boolean {
    const r = loadBtnRect
    return !!r && sx >= r.x && sx <= r.x + r.w && sy >= r.y && sy <= r.y + r.h
  }

  function onPointerDown(e: PointerEvent) {
    // 左键(0) 选中/框选/平移；中键(1) 平移（备选方案）
    if (e.button !== 0 && e.button !== 1) return
    const canvas = canvasRef.value
    if (!canvas) return
    if (e.button === 1) e.preventDefault() // 阻止中键自动滚动
    const rect = canvas.getBoundingClientRect()
    const sx = e.clientX - rect.left
    const sy = e.clientY - rect.top
    // 悬停节流取消
    if (hoverTimer) {
      clearTimeout(hoverTimer)
      hoverTimer = null
    }
    // 加载更多按钮优先命中（左键）
    if (e.button === 0 && isOverLoadBtn(sx, sy)) {
      loadMore()
      return
    }
    const hit = hitTest(sx, sy)
    if (hit && !e.shiftKey && e.button === 0) {
      // 点击节点 → 选中（focus + 详情卡）；双击才 wander
      selectedIds.value = [hit.id]
      focusId.value = hit.id
      detailNode.value = null
      void animaGraphDetail(hit.id)
        .then((d) => {
          // 仅当焦点仍为此节点才写入，避免连续点击/悬停竞态覆盖
          if (focusId.value === hit.id) {
            detailNode.value = d
            focusDetailCache = d
          }
        })
        .catch((e) => { console.warn('[starmap] 点击后取节点详情失败，右侧详情面板不会更新:', e); })
      dragMode = null
      invalidate() // 选中/焦点环变化 → 重绘
    } else if (e.shiftKey && e.button === 0) {
      dragMode = 'select'
      dragStart = { x: sx, y: sy, ox: 0, oy: 0, sx, sy }
      selectionRect = { x: sx, y: sy, w: 0, h: 0 }
      invalidate() // 启动框选连续帧（hasMotion: dragMode）
    } else {
      dragMode = 'pan'
      dragStart = { x: sx, y: sy, ox: offsetX.value, oy: offsetY.value, sx, sy }
    }
  }

  /// 悬停处理（光标 + 命中 + 星座揭示 + 详情节流），rAF 合并后调用
  function processHover(sx: number, sy: number) {
    const canvas = canvasRef.value
    if (!canvas) return
    // 悬停光标：加载更多按钮 → pointer
    if (isOverLoadBtn(sx, sy)) {
      if (canvas.style.cursor !== 'pointer') canvas.style.cursor = 'pointer'
    } else if (canvas.style.cursor === 'pointer') {
      canvas.style.cursor = ''
    }

    // 悬停节流 200ms → 详情（星座揭示同步点亮）
    const hit = hitTest(sx, sy)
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
            if (hoveredId === id) detailNode.value = await animaGraphDetail(id)
          } catch (e) {
            console.warn('[starmap] 悬停取节点详情失败，详情面板保持上一次内容（不打扰用户，但控制台留痕）:', e)
          }
        }, HOVER_MS)
      } else {
        // 移出节点 → 回落到已选中节点的详情缓存
        detailNode.value = focusDetailCache
      }
    }
  }

  function onPointerMove(e: PointerEvent) {
    const canvas = canvasRef.value
    if (!canvas) return
    const rect = canvas.getBoundingClientRect()
    const sx = e.clientX - rect.left
    const sy = e.clientY - rect.top

    if (dragMode === 'pan') {
      offsetX.value = dragStart.ox + (sx - dragStart.x)
      offsetY.value = dragStart.oy + (sy - dragStart.y)
      invalidate()
      maybeAutoLoad() // 平移贴近边缘 → 自动翻页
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
    const pos = positions.value
    const list = nodes.value
    const sel: string[] = []
    const sc = scale.value
    const ox = offsetX.value
    const oy = offsetY.value
    for (let i = 0; i < list.length; i++) {
      const n = list[i]
      if (n.isArchived) continue
      // 内联坐标换算（原 toScreen 每节点分配一个 [x,y] 元组——框选拖拽热路径）
      const x = pos[i * 2] * sc + ox
      const y = pos[i * 2 + 1] * sc + oy
      if (x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h) {
        sel.push(n.id)
      }
    }
    selectedIds.value = sel
  }

  function onPointerUp() {
    dragMode = null
    selectionRect = null
    invalidate() // 清除框选矩形残影
  }

  function onWheel(e: WheelEvent) {
    e.preventDefault()
    const canvas = canvasRef.value
    if (!canvas) return
    const rect = canvas.getBoundingClientRect()
    const sx = e.clientX - rect.left
    const sy = e.clientY - rect.top
    const factor = e.deltaY < 0 ? 1.1 : 1 / 1.1
    const ns = Math.min(6, Math.max(0.2, scale.value * factor))
    // 光标锚点
    const [wx, wy] = toWorld(sx, sy)
    offsetX.value = sx - wx * ns
    offsetY.value = sy - wy * ns
    scale.value = ns
    interactUntil = performance.now() + 150 // 连续滚轮期间保持 60fps 平滑
    invalidate()
    maybeAutoLoad() // 缩放贴近边缘 → 自动翻页
  }

  function onKeydown(e: KeyboardEvent) {
    const list = nodes.value
    if (list.length === 0) return
    if (e.key === 'Escape') {
      selectedIds.value = []
      detailNode.value = null
      selectionRect = null
      focusId.value = ''
      focusDetailCache = null
      showHelp.value = false
      invalidate() // 焦点环/框选矩形清除
      return
    }
    if (e.key === 'Delete' || e.key === 'Backspace') {
      if (selectedIds.value.length > 0) {
        e.preventDefault()
        void deleteSelected()
      }
      return
    }
    if (e.key === 'Enter') {
      if (focusId.value) {
        animaGraphDetail(focusId.value)
          .then((d) => {
            detailNode.value = d
            focusDetailCache = d
          })
          .catch((e) => { console.warn('[starmap] 取焦点节点详情失败，详情面板不会刷新:', e); })
      }
      return
    }
    // 方向键移动焦点到最近节点
    const pos = positions.value
    const idx = list.findIndex((n) => n.id === focusId.value)
    if (idx < 0 || pos.length < list.length * 2) return
    const cx = pos[idx * 2]
    const cy = pos[idx * 2 + 1]
    let best = -1
    let bestD = Infinity
    for (let i = 0; i < list.length; i++) {
      if (i === idx) continue
      const dx = pos[i * 2] - cx
      const dy = pos[i * 2 + 1] - cy
      const matches =
        (e.key === 'ArrowRight' && dx > 0) ||
        (e.key === 'ArrowLeft' && dx < 0) ||
        (e.key === 'ArrowDown' && dy > 0) ||
        (e.key === 'ArrowUp' && dy < 0)
      if (!matches) continue
      const d = dx * dx + dy * dy
      if (d < bestD) {
        bestD = d
        best = i
      }
    }
    if (best >= 0) {
      focusId.value = list[best].id
      invalidate() // 焦点环移动
    }
  }

  // ── 框选删除 ──
  async function deleteSelected() {
    const ids = selectedIds.value
    if (ids.length === 0) return
    // 批 262 刀四（D 域 P0）：这里是「删除选中记忆」的**唯一咽喉**——按钮与键盘 Delete 都汇到它。
    // 改前直接开删、零确认：星图里按一下 Delete 就永久丢掉选中的记忆，而同应用的「清除全部记忆」
    // 走的是 confirm({ danger: true }) ⇒ 同类动作两套安全等级。
    const ok = await confirm({
      title: '删除记忆',
      message: `确定删除选中的 ${ids.length} 条记忆吗？此操作不可撤销。`,
      confirmText: '删除',
      danger: true,
    })
    if (!ok) return
    const canvas = canvasRef.value
    if (canvas) canvas.style.cursor = 'progress'
    try {
      for (const id of ids) {
        await animaDeleteMemory(id)
      }
      const keep = new Set(ids)
      nodes.value = nodes.value.filter((n) => !keep.has(n.id))
      if (page.value) {
        // 从全量 page 里删（而非用渲染层过滤后的 nodes.value 覆盖）——
        // 时间轴裁剪隐藏中的节点不因删除操作意外丢失
        page.value = { ...page.value, nodes: page.value.nodes.filter((n) => !keep.has(n.id)) }
      }
      selectedIds.value = []
      // 若焦点节点被删除，清空焦点与详情回落缓存
      if (focusId.value && keep.has(focusId.value)) {
        focusId.value = ''
        focusDetailCache = null
        detailNode.value = null
      }
      if (worker) {
        worker.postMessage({ type: 'remove-ids', ids })
      }
      applyLayout() // nodes.value 收缩 → 立即按 id 重投影（Worker 回包前不错位）
    } catch (e) {
      // ErrorPayload 是结构化对象：String(e) 会露成 [object Object]，用户看不出删没删成
      error.value = getErrorMessage(e)
    } finally {
      if (canvas) canvas.style.cursor = cursorStyle
      invalidate()
    }
  }

  // ── 渲染循环（脏驱动：空闲 0 帧成本；动画/拖拽期间 60fps，reduced-motion 降 30fps）──
  /// 置脏 + 按需启动循环。循环在「无动画且不脏」时自行停摆（rafId=0），
  /// 一切变更（数据/视图/交互/主题）经此重新唤起——空闲星图不再做任何每帧工作。
  function invalidate() {
    renderDirty = true
    if (running && rafId === 0) rafId = requestAnimationFrame(frame)
  }

  /// 是否存在需要连续帧的动画（涟漪扩散 / 拖拽平移框选 / 星座渐隐）
  function hasMotion(): boolean {
    return dragMode !== null || ripples.length > 0 || constellationFading
  }

  function frame(now: number) {
    if (!running) {
      rafId = 0
      return
    }
    const motion = hasMotion()
    if (motion) renderDirty = true
    // reduced-motion：连续动画帧率钳到 30fps（拖拽反馈保留——直接操纵不属于装饰动效）
    const active = motion || now < interactUntil
    const fps = active && !reducedMotion ? FPS_ACTIVE : FPS_IDLE
    const interval = 1000 / fps
    if (renderDirty && now - lastFrame >= interval) {
      lastFrame = now
      renderDirty = false
      draw()
    }
    // draw() 可能改变动画状态（涟漪耗尽/渐隐结束）→ 重新判定是否续帧
    if (hasMotion() || renderDirty || now < interactUntil) rafId = requestAnimationFrame(frame)
    else rafId = 0
  }

  function startLoop() {
    cancelAnimationFrame(rafId)
    rafId = 0
    lastFrame = 0
    invalidate()
  }

  function pauseLoop() {
    running = false
    cancelAnimationFrame(rafId)
    rafId = 0
    // 窗口隐藏/失焦 → Worker 也暂停布局迭代（R8.3 隐藏时 CPU <0.5%）
    worker?.postMessage({ type: 'pause' })
  }

  function resumeLoop() {
    if (running) return
    running = true
    // 恢复可见 → Worker 恢复布局（已 settle 时 tick 立即退出，无额外开销）
    worker?.postMessage({ type: 'resume' })
    startLoop()
    // 隐藏期间积压的 graph-changed → 恢复时一次性重载
    if (pendingReload) {
      pendingReload = false
      reload()
    }
  }

  // ── 画布尺寸 / DPI 缩放 ──
  /// backing store 与 clientSize×devicePixelRatio 同步（比较必须同单位：
  /// canvas.width/height 是设备像素，clientWidth/Height 是 CSS 像素）。
  /// resize 事件与绘制帧共用此单一入口——原实现 draw() 与 resizeCanvas() 各测一份。
  function syncCanvasSize(canvas: HTMLCanvasElement): boolean {
    const dpr = window.devicePixelRatio || 1
    const w = Math.max(1, Math.floor(canvas.clientWidth * dpr))
    const h = Math.max(1, Math.floor(canvas.clientHeight * dpr))
    if (canvas.width === w && canvas.height === h) return false
    canvas.width = w
    canvas.height = h
    return true
  }

  function resizeCanvas() {
    const canvas = canvasRef.value
    if (!canvas) return
    if (syncCanvasSize(canvas)) invalidate()
    // 布局 Worker 的坐标系是 CSS 像素；80ms 防抖——连续 resize 只喂最终尺寸（向心力中心/网格随之更新）
    if (resizeTimer !== null) clearTimeout(resizeTimer)
    resizeTimer = setTimeout(() => {
      resizeTimer = null
      worker?.postMessage({ type: 'init', width: canvas.clientWidth, height: canvas.clientHeight })
    }, 80)
  }

  /// 双击：节点 → wander BFS 展开关联（涟漪动画）；空白 → zoom-to-fit 重置视图
  function onDblClick(e: MouseEvent) {
    const canvas = canvasRef.value
    if (!canvas) return
    const rect = canvas.getBoundingClientRect()
    const sx = e.clientX - rect.left
    const sy = e.clientY - rect.top
    const hit = hitTest(sx, sy)
    detailNode.value = null
    if (hit) {
      invalidate()
      focusId.value = hit.id
      animaWander(hit.id, 4).catch((e) => { console.warn('[starmap] 触发光点游走失败，点击节点后没有反馈:', e); })
    } else {
      zoomToFit()
    }
  }

  // ── 生命周期 ──
  onMounted(() => {
    initWorker()
    cacheTokens() // 一次性读取全部 CSS Token（theme 切换时失效重建）
    resizeCanvas() // 初始 DPR 缩放 + Worker 尺寸
    const canvas = canvasRef.value
    if (canvas) {
      canvas.addEventListener('pointerdown', onPointerDown)
      canvas.addEventListener('pointermove', onPointerMove)
      canvas.addEventListener('pointerup', onPointerUp)
      canvas.addEventListener('wheel', onWheel, { passive: false })
      canvas.addEventListener('dblclick', onDblClick)
      canvas.tabIndex = 0
      canvas.addEventListener('keydown', onKeydown)
    }
    window.addEventListener('resize', resizeCanvas)
    document.addEventListener('visibilitychange', onVisibility)
    window.addEventListener('blur', pauseLoop)
    window.addEventListener('focus', resumeLoop)
    // 系统减弱动效偏好：抑制装饰动画（涟漪扩散/星座渐隐）并把动画帧率钳到 30fps；
    // 拖拽/缩放等直接操纵反馈保留（非装饰动效），静态图仍按需绘制
    motionQuery = window.matchMedia('(prefers-reduced-motion: reduce)')
    reducedMotion = motionQuery.matches
    motionQuery.addEventListener('change', onMotionPreference)

    // 先让画布开始渲染（空帧也先画，底色/加载态立刻可见），
    // 再异步订阅 + 拉数据——首帧不卡在 IPC 返回前（R8.3 进窗不白闪不顿挫）
    startLoop()

    // 主题切换 → CSS Token 缓存失效并重读 + 立即按新变量重绘
    // `anima.starmap.*` → 重读该键并更新对应 ref / 重绘（2026-09-22 接线：此前只处理 theme，
    // 配置改动要重启窗口才生效 = 接线只做了一半；本窗口只读，故只存在「外部改 → 我跟随」方向）
    listeners.track(onConfigChanged((payload) => {
      if (payload.key === 'theme' || payload.key === '*') {
        cachedTokens = null
        cacheTokens()
        redraw()
      } else if (payload.key.startsWith('anima.starmap.')) {
        void onStarmapConfigChanged(payload.key)
      }
    }))

    // 激活扩散：星图窗口内高亮
    listeners.track(onGraphActivation((p: GraphActivationPayload) => spawnRipple(p.sourceIds)))
    // graph-changed：星图失效 → 重新拉取（600ms 防抖，避免聊天时每条记忆都触发完整重载）。
    // 窗口隐藏/失焦（running=false）期间只置 pendingReload——恢复可见时一次性重载，
    // 隐藏窗口不再持续发 graph_query IPC（R8.3 隐藏时 0 后台查询）
    listeners.track(onGraphChanged(() => {
      if (graphChangedTimer !== null) clearTimeout(graphChangedTimer)
      graphChangedTimer = setTimeout(() => {
        graphChangedTimer = null
        if (!running || document.hidden) {
          pendingReload = true
          return
        }
        void reload()
      }, 600)
    }))

    // 配置并发拉取（Q5：逐键 ConfigGet + Promise.all，不扩 ACL）与首屏数据并行：
    // 首帧不等待配置（默认值与文档默认一致 → 无配置时视觉逐位等于改造前），
    // 配置到达后按需重绘；`showArchived` 被配置打开时由 loadStarmapConfig 触发一次 reload
    void loadStarmapConfig()

    // 数据异步到达后 layoutNodes → Worker 回传 positions → 画布自动补帧
    loadPage(null)
  })

  function onVisibility() {
    if (document.hidden) pauseLoop()
    else resumeLoop()
  }

  /// 减弱动效偏好：frame() 据此跳过涟漪/拖拽的持续动画帧（静态图仍按需重绘）
  function onMotionPreference(e: MediaQueryListEvent | MediaQueryList) {
    reducedMotion = e.matches
    invalidate()
  }

  function cleanup() {
    pauseLoop()
    worker?.terminate()
    worker = null
    listeners.dispose()
    if (hoverTimer) clearTimeout(hoverTimer)
    if (graphChangedTimer) clearTimeout(graphChangedTimer)
    if (resizeTimer) clearTimeout(resizeTimer)
    resizeTimer = null
    if (pointerMoveRaf) cancelAnimationFrame(pointerMoveRaf)
    pointerMoveRaf = 0
    pointerMovePending = false
    const canvas = canvasRef.value
    if (canvas) {
      canvas.removeEventListener('pointerdown', onPointerDown)
      canvas.removeEventListener('pointermove', onPointerMove)
      canvas.removeEventListener('pointerup', onPointerUp)
      canvas.removeEventListener('wheel', onWheel)
      canvas.removeEventListener('dblclick', onDblClick)
      canvas.removeEventListener('keydown', onKeydown)
      const ctx = canvas.getContext('2d')
      if (ctx) ctx.clearRect(0, 0, canvas.width, canvas.height)
    }
    window.removeEventListener('resize', resizeCanvas)
    document.removeEventListener('visibilitychange', onVisibility)
    window.removeEventListener('blur', pauseLoop)
    window.removeEventListener('focus', resumeLoop)
    motionQuery?.removeEventListener('change', onMotionPreference)
  }

  onUnmounted(cleanup)

  return {
    page,
    nodes,
    edges,
    positions,
    loading,
    error,
    allLoaded,
    truncated,
    detailNode,
    selectedIds,
    focusId,
    enabled,
    lodThresholds,
    maxTotalNodes,
    timelineMax,
    cutoffTime,
    colorBlind,
    showArchived,
    showHelp,
    constellationNodeId,
    constellationEdges,
    loadMore,
    reload,
    redraw,
    scrubTimeline,
    deleteSelected,
    zoomIn,
    zoomOut,
    zoomToFit,
  }
}
