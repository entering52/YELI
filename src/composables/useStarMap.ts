//! L5 前端服务层 — 记忆星图（v1.3）
//! 职责: 星图数据拉取（keyset 分页）/ 布局 Worker 桥接 / Canvas2D 渲染循环 /
//!       涟漪激活扩散 / 框选删除 / 时间轴裁剪；交互（平移缩放悬停点击键盘）在 useStarMapInput
//! 规则: R3.4.3（用户可查看编辑删除）, R5.1.1（invoke 只在 api/）, R5.2.3（onUnmounted 清理）,
//!       R8.6.4, 禁 >16ms 主线程帧预算

import { ref, shallowRef, onUnmounted, onMounted, type Ref } from 'vue'

import {
  animaGraphQuery,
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
// 2026-12-09 大文件拆分 Step 2 收尾：指针/滚轮/键盘/双击交互与星座揭示拆至子 composable
import { useStarMapInput } from '@/composables/useStarMapInput'
import { getErrorMessage } from '@/core/errors'
import { readStarMapTokens, type StarMapTokens } from '@/core/starMapTokens'
import StarmapLayoutWorker from '@/workers/starmap-layout?worker'
// P9: 纯渲染辅助拆至 core/starMapRender.ts（节点绘制/半径/边 LOD 裁剪，无响应式依赖可单测）
import { createEdgeLodFilter, DEFAULT_LOD_THRESHOLDS } from '@/core/starMapRender'
// 2026-12-09 大文件拆分 Step 2：命中网格/邻接/时间轴/配置守卫与帧绘制/涟漪/相机计算拆至 core/
import {
  createHitGrid,
  createNodeIndex,
  rebuildAdjacency,
  applyTimeline,
  mergeGraphPages,
  reprojectLayout,
  normalizeStarMapConfig,
  STAR_MAP_CONFIG_KEYS,
  MAX_TOTAL_NODES_DEFAULT,
  RIPPLE_HOP_INTERVAL_MS_DEFAULT,
  RIPPLE_DECAY_DEFAULT,
  RIPPLE_DURATION_MS_DEFAULT,
  FORCE_ITERATIONS_PER_FRAME_DEFAULT,
  FORCE_TEMPERATURE_DECAY_DEFAULT,
  EDGE_MIN_STRENGTH_DEFAULT,
  type StarMapCamera,
  type StarMapConfigValues,
} from '@/core/starMapHitGrid'
import {
  createRippleState,
  buildRippleRings,
  addRipple,
  drawStarMapFrame,
  zoomAt,
  fitCamera,
  viewportNearContentEdge,
  syncCanvasSize,
} from '@/core/starMapCanvas'

/// 本文件内固定规格常量（**不在** docs/记忆系统.md §13.6 键表内 → 不接配置，裁决范围外）
const FPS_IDLE = 30
const FPS_ACTIVE = 60
const AUTO_LOAD_THROTTLE_MS = 800 // 自动翻页节流间隔

/// ── 与后端同源的默认值（配置缺失时回落；改了必须同时对齐 Rust 侧）──
/// 星座邻接过滤阈值 `EDGE_MIN_STRENGTH_DEFAULT`（= 请求体 `minStrength`）与 `anima.starmap.*` 配置默认值
/// 定义在 core/starMapHitGrid.ts。
/// 单页节点数：**必须传服务端默认值 500**（`GraphQueryRequest::default().limit`，`anima/graph.rs:38`）。
/// 后端 `anima/graph.rs:600` 的门是「请求字段 == 改造前默认值时才套用 `anima.starmap.page.limit`」，
/// 传 300 会让该配置键对星图窗口**永久失效**（本项目已静默失效过一次）。
/// 传 500 是这套设计的正确编码方式：前端以「等于默认值」表达「我无意见」。**不要去改那道门。**
const GRAPH_PAGE_LIMIT_DEFAULT = 500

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

  /// 配置字段 → ref（键表、默认值与单键归一见 core/starMapHitGrid.ts::normalizeStarMapConfig）
  const configRefs: { [K in keyof StarMapConfigValues]: Ref<StarMapConfigValues[K]> } = {
    enabled,
    colorBlind,
    maxTotalNodes,
    lodThresholds,
    rippleHopIntervalMs,
    rippleDecay,
    rippleDurationMs,
    forceIterationsPerFrame,
    forceTemperatureDecay,
  }

  /// 单键 → ref 应用；返回副作用类型（redraw = 重绘，none = 下次自然生效）
  function applyStarmapConfig(key: string, raw: unknown): 'redraw' | 'none' {
    const patch = normalizeStarMapConfig(key, raw)
    if (!patch) return 'none'
    ;(configRefs[patch.field] as Ref<unknown>).value = patch.value
    return patch.effect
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
  let graphChangedTimer: ReturnType<typeof setTimeout> | null = null
  let pendingReload = false // 窗口隐藏期间收到 graph-changed → 延迟到恢复可见时执行
  const ripples = createRippleState() // 在飞涟漪 + 上帧仍有涟漪 → 涟漪耗尽后补一帧清除残影
  // ── 布局缓存（Worker 回传的原始 id 序 + 坐标；nodes.value 变化时按 id 重投影）──
  let layoutIds: string[] = [] // Worker 侧节点顺序（idsVersion 变更包携带）
  let layoutIdsVersion = -1
  let layoutPos = new Float32Array(0) // Worker 侧顺序的坐标
  /** 事件登记器（R47）：onMounted 内逐条登记，cleanup 统一释放；竞态安全
   *  （cleanup 先于注册 resolve 时，迟到的监听器由登记器立即释放） */
  const listeners = createUnlistenRegistry()
  const cursorStyle = 'grab'

  // ── 每帧热路径缓存（R8.3：边查找 / LOD 裁剪结果仅数据变更时重建）──
  const ensureNodeIndex = createNodeIndex() // id→下标索引（draw 边绘制 / applyLayout 重投影 / 涟漪共用）
  // P9: LOD 边裁剪缓存工厂（原 lodCache + getEdgesForDraw 迁至 core/starMapRender.ts）
  const getEdgesForDraw = createEdgeLodFilter()
  // ── 星座揭示邻居邻接索引（v1.4：hover 从 O(E) 降到 O(邻居数)；仅 edges 变更时重建）──
  const adjacencyMap = new Map<string, string[]>() // nodeId → 相连节点 id（strength ≥ 0.3）

  // ── 悬停命中空间索引（R8.3：hover 从 O(n) 降到 O(邻域 cell)；网格实现见 core/starMapHitGrid.ts）──
  const hitGrid = createHitGrid()

  // ── 星座揭示 / 帮助 / 视图控件状态 ──
  const showHelp = ref(false)
  const constellationNodeId = ref<string | null>(null)
  const constellationEdges = ref<Set<string>>(new Set()) // "fromId|toId" 关联边集合
  const constellationAlpha = ref(1)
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

  /// 布局重投影（Worker 顺序 → 当前 nodes.value 顺序，见 core/starMapHitGrid.ts::reprojectLayout）
  function applyLayout() {
    const next = reprojectLayout(nodes.value, layoutIds, layoutPos, ensureNodeIndex)
    positions.value = next ?? new Float32Array(0)
    hitGrid.dirty = true
    if (next) invalidate() // 空布局分支与拆分前一致：只清坐标，不额外置脏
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
      nodes.value = applyTimeline(merged.nodes, cutoffTime.value)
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
    const merged = mergeGraphPages(page.value, p)
    rebuildAdjacency(adjacencyMap, merged.edges) // 星座邻居索引随边集变更重建（v1.4）
    return merged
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
    hitGrid.dirty = true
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
    nodes.value = applyTimeline(page.value?.nodes ?? [], cutoffTime.value)
    edges.value = page.value?.edges ?? []
    applyLayout()
  }

  // ── 涟漪（激活扩散）──
  function spawnRipple(sourceIds: string[]) {
    // prefers-reduced-motion：抑制扩散环动画（纯装饰层），激活本身仍由记忆图数据体现
    if (reducedMotion) return
    const cur = page.value
    if (!cur) return
    const rings = buildRippleRings(sourceIds, nodes.value, cur.edges, lodThresholds.value[1])
    if (!rings) return
    addRipple(ripples, rings, performance.now())
    invalidate()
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
    const tokens = cacheTokens()
    input.advanceConstellationFade(now) // 星座揭示渐隐推进（每帧按时间插值）

    const result = drawStarMapFrame(ctx, {
      width: w,
      height: h,
      now,
      startedAt: now,
      tokens,
      nodes: nodes.value,
      positions: positions.value,
      edges: edges.value,
      camera: camera(),
      lodThresholds: lodThresholds.value,
      ensureIndex: ensureNodeIndex,
      edgeFilter: getEdgesForDraw,
      colorBlind: colorBlind.value,
      focusId: focusId.value,
      constellation: {
        edges: constellationEdges.value,
        neighbors: input.constellationNeighbors(),
        alpha: constellationAlpha.value,
      },
      selectionRect: input.selectionRect(),
      ripples,
      ripple: {
        hopIntervalMs: rippleHopIntervalMs.value,
        decay: rippleDecay.value,
        durationMs: rippleDurationMs.value,
        colorBlind: colorBlind.value,
      },
      loading: loading.value,
      truncated: truncated.value,
      allLoaded: allLoaded.value,
      maxTotalNodes: maxTotalNodes.value,
    })
    // 超 16ms 帧预算提前退出时不复位按钮命中区（与拆分前同序：预算检查先于 loadBtnRect 复位）
    if (!result.budgetExceeded) loadBtnRect = result.loadBtnRect
  }

  /// 相机快照 / 回写（缩放、适配等纯计算在 core/starMapCanvas.ts）
  function camera(): StarMapCamera {
    return { scale: scale.value, offsetX: offsetX.value, offsetY: offsetY.value }
  }

  function setCamera(c: StarMapCamera) {
    scale.value = c.scale
    offsetX.value = c.offsetX
    offsetY.value = c.offsetY
  }

  // ── 视图控件（缩放 / 适配 / 自动翻页）──
  /// 以视口中心为锚点缩放 factor 倍
  function zoomBy(factor: number) {
    const canvas = canvasRef.value
    if (!canvas) return
    setCamera(zoomAt(camera(), canvas.clientWidth / 2, canvas.clientHeight / 2, factor))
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
    // 全部坐标未返回（NaN）/ 无节点 → fitCamera 返回 null，跳过
    const cam = fitCamera(nodes.value, positions.value, canvas.clientWidth, canvas.clientHeight)
    if (!cam) return
    setCamera(cam)
    invalidate()
  }

  /// 自动翻页：平移/缩放后视口贴近节点分布边缘且未全部加载 → loadMore（800ms 节流）
  function maybeAutoLoad() {
    if (allLoaded.value || loading.value || truncated.value || !cursor.value) return
    const now = performance.now()
    if (now - lastAutoLoad < AUTO_LOAD_THROTTLE_MS) return
    const canvas = canvasRef.value
    if (!canvas) return
    const cam = camera()
    if (viewportNearContentEdge(nodes.value, positions.value, cam, canvas.clientWidth, canvas.clientHeight)) {
      lastAutoLoad = now
      loadMore()
    }
  }

  // ── 交互（指针/滚轮/键盘/双击 + 悬停星座揭示，见 useStarMapInput）──
  const input = useStarMapInput({
    canvasRef, nodes, positions, selectedIds, detailNode, focusId, showHelp, offsetX, offsetY,
    constellationNodeId, constellationEdges, constellationAlpha, hitGrid, adjacencyMap,
    loadBtnRect: () => loadBtnRect,
    reducedMotion: () => reducedMotion,
    camera, setCamera, invalidate, maybeAutoLoad, loadMore, zoomToFit, deleteSelected,
  })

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
        input.clearFocusDetailCache()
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
    return input.isDragging() || ripples.list.length > 0 || input.isConstellationFading()
  }

  function frame(now: number) {
    if (!running) {
      rafId = 0
      return
    }
    const motion = hasMotion()
    if (motion) renderDirty = true
    const interactUntil = input.interactUntil() // 只由滚轮事件写入，帧内不变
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

  // ── 画布尺寸 / DPI 缩放（backing store 同步见 core/starMapCanvas.ts::syncCanvasSize）──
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

  // ── 生命周期 ──
  onMounted(() => {
    initWorker()
    cacheTokens() // 一次性读取全部 CSS Token（theme 切换时失效重建）
    resizeCanvas() // 初始 DPR 缩放 + Worker 尺寸
    const canvas = canvasRef.value
    if (canvas) input.attach(canvas)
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
    // 配置到达后按需重绘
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
    if (graphChangedTimer) clearTimeout(graphChangedTimer)
    if (resizeTimer) clearTimeout(resizeTimer)
    resizeTimer = null
    const canvas = canvasRef.value
    input.dispose(canvas) // 悬停计时器 / pointermove rAF / 画布交互监听
    if (canvas) {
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
