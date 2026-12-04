// L6 表现层 — 记忆星图布局 Worker（Fruchterman-Reingold 力导向）
// 职责: 主线程外跑节点布局迭代，Float32Array transferable 回传位置
// 规则: R8.3 性能预算（20fps 节流 / 单次迭代 / 温度冷却）, R8.6.4

interface InitMsg { type: 'init'; width: number; height: number }
interface SetGraphMsg {
  type: 'set-graph'
  generation: number
  nodes: { id: string; createdAt: number }[]
  k: number
  temperatureDecay: number
  iterationsPerFrame: number
}
interface AddNodesMsg {
  type: 'add-nodes'
  nodes: { id: string; createdAt: number }[]
  // 仅「新增节点的入射边」（比全量边列表小），worker 累积成邻接表供邻居质心放置
  edges?: { fromId: string; toId: string; strength: number }[]
}
/// positions 回传：generation 标识图代次（陈旧回包丢弃）；nodeIds 仅在 idsVersion 变更时随包发送
interface PositionsMsg {
  type: 'positions'
  generation: number
  idsVersion: number
  nodeIds?: string[]
  positions: Float32Array
}
interface RemoveIdsMsg { type: 'remove-ids'; ids: string[] }
interface PauseMsg { type: 'pause' }
interface ResumeMsg { type: 'resume' }
interface SettledMsg { type: 'settled' }

type MainMsg = InitMsg | SetGraphMsg | AddNodesMsg | RemoveIdsMsg | PauseMsg | ResumeMsg | SettledMsg

const REPULSION = 8000
const MAX_DIST = 260
const SETTLE_THRESHOLD = 0.05 // 收敛判定：单次位移 < 0.05px（规格 v1.3 — 布局结果可静置）
const SETTLE_FRAMES = 3 // 连续 3 tick 安静即冻结
const ADD_REHEAT_TEMP = 1.5 // 增量加节点时的温和回温（d3-force alphaTarget 语义：非全量 temp=10 重置，让新节点融入而非冻住）
const APPROX_THRESHOLD = 800 // 超过则斥力走「近邻精确 + 远 cell 质心聚合」近似（Barnes-Hut 思路）

let generation = 0
let idsVersion = 0 // 节点 id 集合版本：仅变更后的下一个 positions 包携带 nodeIds（省 20fps × N 字符串克隆）
let idsDirty = true
let width = 800
let height = 600
let k = 40
let temperature = 10
let temperatureDecay = 0.95
let iterationsPerFrame = 1
let paused = false
let settled = false
let quietTicks = 0
// 自驱动循环：setTimeout 链（settled/paused 后不再安排下一拍，替代常驻 setInterval 空转）
let timerId: ReturnType<typeof setTimeout> | null = null

// 空间网格（R8.3 — 斥力从 O(n²) 剪枝到 O(n·邻域密度)）
const GRID_CELL = 100 // 网格边长 px
const GRID_RADIUS = 3 // 邻域圈数：ceil(MAX_DIST / GRID_CELL) = ceil(260/100) = 3，覆盖全部 <MAX_DIST 的配对
let gridCols = 1
let gridRows = 1
let grid: number[][] = []

let nodeIds: string[] = []
let positions = new Float32Array(0)
let velocities = new Float32Array(0)
let snapshot = new Float32Array(0) // 快照复用：尺寸不变且未 transfer 时直接 set，省一次分配
let adjacency = new Map<string, Set<string>>() // 邻接表：add-nodes 把新节点放到已存在邻居的质心附近（cytoscape-lu 启发）

// 大图近似斥力的可复用缓冲（CSR 网格 + cell 质心；避免每 tick 分配 ~N 个数组/字符串 key）
let aggHead = new Int32Array(0) // cell → 首节点（-1 空）
let aggNext = new Int32Array(0) // 节点 → 同 cell 下一节点（-1 尾）
let aggCount = new Int32Array(0) // cell → 节点数
let aggCx = new Float64Array(0) // cell → 质心 x（先累和后除）
let aggCy = new Float64Array(0)

/**
 * 首屏初始化位置：按 created_at 序（规格 v1.3）铺 Vogel 圆盘（黄金角螺线）。
 * 旧记忆在盘心、新记忆在盘缘——时间语义保留；
 * ⚠️ DEVIATION(v1.3 环形)：单圈环在 N=3000 时点距 <0.5px，斥力爆炸 → 收敛慢且初期抖动；
 * 圆盘种子等价传达时间序且起始即近似均匀密度，实测收敛 tick 数大幅下降。
 * nodeIds 保持 IPC 顺序（主线程按 id 对齐，见 useStarMap.applyLayout），仅“位置”按时间 rank 分配。
 */
function startPositions(): Float32Array {
  const n = nodeIds.length
  if (n === 0) return new Float32Array(0)
  const out = new Float32Array(n * 2)
  const R = Math.min(width, height) * 0.42
  for (let i = 0; i < n; i++) {
    const rank = createdRank.length === n ? createdRank[i] : i
    const angle = rank * 2.399963229728653 // 黄金角 ≈ 137.5°
    const radius = Math.sqrt((rank + 0.5) / n) * R
    out[i * 2] = width / 2 + Math.cos(angle) * radius
    out[i * 2 + 1] = height / 2 + Math.sin(angle) * radius
  }
  return out
}

let createdRank = new Int32Array(0) // 节点下标 → created_at 升序名次（种子位置用）

function computeCreatedRank(nodes: { id: string; createdAt: number }[]) {
  const n = nodes.length
  const order = Array.from({ length: n }, (_, i) => i).sort(
    (a, b) => nodes[a].createdAt - nodes[b].createdAt,
  )
  createdRank = new Int32Array(n)
  for (let r = 0; r < n; r++) createdRank[order[r]] = r
}

/// 网格 key：row-major 编码
function cellKey(cx: number, cy: number): number {
  return cy * gridCols + cx
}

/// 重建空间网格：按当前位置把节点下标分桶（每次 stepOnce 前重建，O(n)）
function rebuildGrid() {
  const n = nodeIds.length
  gridCols = Math.max(1, Math.ceil(width / GRID_CELL))
  gridRows = Math.max(1, Math.ceil(height / GRID_CELL))
  grid = new Array(gridCols * gridRows)
  for (let c = 0; c < grid.length; c++) grid[c] = []
  for (let i = 0; i < n; i++) {
    // 越界坐标钳到边缘 cell（迭代中位移可能短暂越出画布）
    const gx = clamp(Math.floor(positions[i * 2] / GRID_CELL), 0, gridCols - 1)
    const gy = clamp(Math.floor(positions[i * 2 + 1] / GRID_CELL), 0, gridRows - 1)
    grid[cellKey(gx, gy)].push(i)
  }
}

function stepOnce(): number {
  const n = nodeIds.length
  if (n === 0) return 0
  for (let i = 0; i < n; i++) {
    velocities[i * 2] = 0
    velocities[i * 2 + 1] = 0
  }
  // 斥力：n ≤ APPROX_THRESHOLD 走精确网格剪枝；大图走「本 cell 定步采样 + 远 cell 质心聚合」
  // （Barnes-Hut 思路：远处一整 cell 视作质心处 mass=cell 节点数的单点；
  //  本 cell 内按确定性 stride 采样 ≤24 个精确对，力 ×stride 补偿——O(n·49) 且零字符串/零分配）
  if (n > APPROX_THRESHOLD) {
    // 1) 节点分桶到 CSR 网格（数值 key，缓冲跨 tick 复用）
    const cols = Math.max(1, Math.ceil(width / GRID_CELL))
    const rows = Math.max(1, Math.ceil(height / GRID_CELL))
    const cellCount = cols * rows
    if (aggHead.length !== cellCount) {
      aggHead = new Int32Array(cellCount)
      aggCount = new Int32Array(cellCount)
      aggCx = new Float64Array(cellCount)
      aggCy = new Float64Array(cellCount)
    }
    if (aggNext.length !== n) aggNext = new Int32Array(n)
    aggHead.fill(-1)
    aggCount.fill(0)
    aggCx.fill(0)
    aggCy.fill(0)
    for (let i = 0; i < n; i++) {
      const x = positions[i * 2]
      const y = positions[i * 2 + 1]
      const c = clamp(Math.floor(y / GRID_CELL), 0, rows - 1) * cols + clamp(Math.floor(x / GRID_CELL), 0, cols - 1)
      aggNext[i] = aggHead[c]
      aggHead[c] = i
      aggCount[c]++
      aggCx[c] += x
      aggCy[c] += y
    }
    for (let c = 0; c < cellCount; c++) {
      if (aggCount[c] > 0) {
        aggCx[c] /= aggCount[c]
        aggCy[c] /= aggCount[c]
      }
    }
    // 2) 每节点：远 cell 用质心聚合力，本 cell 定步采样精确力
    const maxD2 = MAX_DIST * MAX_DIST
    for (let i = 0; i < n; i++) {
      const xi = positions[i * 2]
      const yi = positions[i * 2 + 1]
      let fx = 0
      let fy = 0
      const bx = clamp(Math.floor(xi / GRID_CELL), 0, cols - 1)
      const by = clamp(Math.floor(yi / GRID_CELL), 0, rows - 1)
      const gy0 = Math.max(0, by - GRID_RADIUS)
      const gy1 = Math.min(rows - 1, by + GRID_RADIUS)
      const gx0 = Math.max(0, bx - GRID_RADIUS)
      const gx1 = Math.min(cols - 1, bx + GRID_RADIUS)
      for (let gy = gy0; gy <= gy1; gy++) {
        for (let gx = gx0; gx <= gx1; gx++) {
          const c = gy * cols + gx
          const cnt = aggCount[c]
          if (cnt === 0) continue
          if (gx !== bx || gy !== by) {
            // 远 cell → 质心单点，mass = cell 节点数
            let dx = xi - aggCx[c]
            let dy = yi - aggCy[c]
            let d2 = dx * dx + dy * dy
            if (d2 > maxD2) continue
            if (d2 < 1e-4) {
              dx = Math.sin(i + 1)
              dy = Math.cos(i + 1)
              d2 = 1
            }
            const f = (REPULSION * cnt) / (d2 * Math.sqrt(d2))
            fx += dx * f
            fy += dy * f
          } else {
            // 本 cell → 确定性 stride 采样（≤24 个精确对，力 ×stride 补偿密度）
            const stride = Math.max(1, Math.ceil(cnt / 24))
            let idx = 0
            for (let j = aggHead[c]; j !== -1; j = aggNext[j], idx++) {
              if (idx % stride !== i % stride || j === i) continue
              let dx = xi - positions[j * 2]
              let dy = yi - positions[j * 2 + 1]
              let d2 = dx * dx + dy * dy
              if (d2 > maxD2) continue
              if (d2 < 1e-4) {
                dx = Math.sin(i + 1)
                dy = Math.cos(i + 1)
                d2 = 1
              }
              const f = (REPULSION * stride) / (d2 * Math.sqrt(d2))
              fx += dx * f
              fy += dy * f
            }
          }
        }
      }
      velocities[i * 2] = fx
      velocities[i * 2 + 1] = fy
    }
  } else {
  rebuildGrid()
  for (let i = 0; i < n; i++) {
    const xi = positions[i * 2]
    const yi = positions[i * 2 + 1]
    const baseCx = clamp(Math.floor(xi / GRID_CELL), 0, gridCols - 1)
    const baseCy = clamp(Math.floor(yi / GRID_CELL), 0, gridRows - 1)
    // 只遍历 i 所在 cell 及周边 GRID_RADIUS 圈，且仅处理 j>i（每对斥力只算一次）
    const gx0 = Math.max(0, baseCx - GRID_RADIUS)
    const gx1 = Math.min(gridCols - 1, baseCx + GRID_RADIUS)
    const gy0 = Math.max(0, baseCy - GRID_RADIUS)
    const gy1 = Math.min(gridRows - 1, baseCy + GRID_RADIUS)
    for (let gy = gy0; gy <= gy1; gy++) {
      for (let gx = gx0; gx <= gx1; gx++) {
        const cell = grid[gx + gy * gridCols]
        for (let k = 0; k < cell.length; k++) {
          const j = cell[k]
          if (j <= i) continue
          let dx = xi - positions[j * 2]
          let dy = yi - positions[j * 2 + 1]
          let d2 = dx * dx + dy * dy
          if (d2 < 1e-4) {
            dx = (Math.random() - 0.5) * 2
            dy = (Math.random() - 0.5) * 2
            d2 = 2
          }
          if (d2 > MAX_DIST * MAX_DIST) continue
          const f = REPULSION / d2
          const fx = (dx / Math.sqrt(d2)) * f
          const fy = (dy / Math.sqrt(d2)) * f
          velocities[i * 2] += fx
          velocities[i * 2 + 1] += fy
          velocities[j * 2] -= fx
          velocities[j * 2 + 1] -= fy
        }
      }
    }
  }
  }
  // 向心力：把散开的图拉回画布中心
  const cx = width / 2
  const cy = height / 2
  let maxMove = 0
  for (let i = 0; i < n; i++) {
    velocities[i * 2] += (cx - positions[i * 2]) * 0.02
    velocities[i * 2 + 1] += (cy - positions[i * 2 + 1]) * 0.02
    // 温度限速
    const vx = clamp(velocities[i * 2], -temperature, temperature)
    const vy = clamp(velocities[i * 2 + 1], -temperature, temperature)
    positions[i * 2] += vx
    positions[i * 2 + 1] += vy
    const m = Math.max(Math.abs(vx), Math.abs(vy))
    if (m > maxMove) maxMove = m
  }
  // 温度地板 0.03：收敛后位移低于阈值可达到真正静止（原 0.5 永不停）
  temperature = Math.max(0.03, temperature * temperatureDecay)
  return maxMove
}

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v
}

let lastTick = 0
function tick(now: number) {
  if (paused || settled) return
  if (now - lastTick < 50) return // 20fps 节流
  lastTick = now
  let maxMove = 0
  for (let i = 0; i < iterationsPerFrame; i++) {
    const m = stepOnce()
    if (m > maxMove) maxMove = m
  }
  // 收敛判定：位移 < 0.05px 连续 SETTLE_FRAMES → 冻结回传，停止迭代（R8.3 空闲 0 计算）
  if (maxMove < SETTLE_THRESHOLD) quietTicks++
  else quietTicks = 0
  if (quietTicks >= SETTLE_FRAMES) {
    settled = true
    ;(self as unknown as Worker).postMessage({ type: 'settled' } satisfies SettledMsg)
    return
  }
  publishPositions()
}

function publishPositions() {
  // 复制一份 transfer 给主线程，Worker 本地保留 positions 继续下一帧力导向迭代
  // （直接 transfer positions.buffer 会 detach ArrayBuffer → length=0 → 后续 stepOnce 全 NaN）
  // 快照复用：transfer 会 detach 上一个 buffer（byteLength→0），检测到或尺寸变化时再重建
  if (snapshot.length !== positions.length || snapshot.buffer.byteLength === 0) {
    snapshot = new Float32Array(positions.length)
  }
  snapshot.set(positions)
  const msg: PositionsMsg = { type: 'positions', generation, idsVersion, positions: snapshot }
  if (idsDirty) {
    // id 集合变更后的首个包携带 nodeIds（主线程按 idsVersion 缓存，后续包省 N 次字符串克隆）
    msg.nodeIds = nodeIds
    idsDirty = false
  }
  ;(self as unknown as Worker).postMessage(msg, [snapshot.buffer as ArrayBuffer])
}

/// 安排下一拍；paused/settled 时不再安排（替代常驻 setInterval 空转，冻结后 0 计算）
function scheduleNext() {
  if (paused || settled) return
  timerId = setTimeout(() => {
    timerId = null
    tick(performance.now())
    scheduleNext()
  }, 50)
}

/// 启动/重启自驱动循环（新图/增删节点/恢复可见时调用）
function restartLoop() {
  if (timerId !== null) clearTimeout(timerId)
  timerId = null
  scheduleNext()
}

;(self as unknown as Worker).onmessage = (e: MessageEvent<MainMsg>) => {
  const msg = e.data
  switch (msg.type) {
    case 'init':
      width = msg.width
      height = msg.height
      break
    case 'set-graph':
      // 首屏 Vogel 圆盘初始化：位置按 created_at 名次分配（时间序保留），
      // nodeIds 保持 IPC 顺序（主线程 applyLayout 按 id 对齐，不依赖两端顺序一致）
      generation = msg.generation
      nodeIds = msg.nodes.map((n) => n.id)
      computeCreatedRank(msg.nodes)
      idsVersion++
      idsDirty = true
      positions = startPositions()
      velocities = new Float32Array(nodeIds.length * 2)
      adjacency.clear()
      k = msg.k
      temperature = 10
      settled = false
      quietTicks = 0
      temperatureDecay = msg.temperatureDecay
      iterationsPerFrame = msg.iterationsPerFrame
      publishPositions() // 首屏立即可见，力导向在后台渐进修正
      restartLoop() // 新图到达 → 重启迭代循环
      break
    case 'add-nodes': {
      const existing = new Set(nodeIds) // O(n+m)；原 nodeIds.includes 是 O(n·m)
      const added = msg.nodes.filter((n) => !existing.has(n.id))
      if (added.length === 0) break
      idsVersion++
      idsDirty = true
      // 累积邻接表（主线程只传「新节点相关边」，见 useStarMap.loadPage；用于邻居质心放置）
      if (msg.edges) {
        for (const e of msg.edges) {
          if (!adjacency.has(e.fromId)) adjacency.set(e.fromId, new Set())
          if (!adjacency.has(e.toId)) adjacency.set(e.toId, new Set())
          adjacency.get(e.fromId)!.add(e.toId)
          adjacency.get(e.toId)!.add(e.fromId)
        }
      }
      const idIndex = new Map<string, number>()
      for (let i = 0; i < nodeIds.length; i++) idIndex.set(nodeIds[i], i)
      const oldLen = nodeIds.length
      nodeIds = nodeIds.concat(added.map((n) => n.id))
      const old = positions
      positions = new Float32Array(nodeIds.length * 2)
      velocities = new Float32Array(nodeIds.length * 2)
      positions.set(old)
      // 邻居质心放置（cytoscape-lu 启发）：新节点放到已放置邻居的几何中心附近，避免叠在画布原点/中心
      for (let i = 0; i < added.length; i++) {
        const id = added[i].id
        const idx = oldLen + i
        const nbrs = adjacency.get(id)
        let sx = 0
        let sy = 0
        let cnt = 0
        if (nbrs) {
          for (const nb of nbrs) {
            const k = idIndex.get(nb)
            if (k !== undefined && k < idx) {
              sx += positions[k * 2]
              sy += positions[k * 2 + 1]
              cnt++
            }
          }
        }
        if (cnt > 0) {
          positions[idx * 2] = sx / cnt + (Math.random() - 0.5) * 20
          positions[idx * 2 + 1] = sy / cnt + (Math.random() - 0.5) * 20
        } else {
          positions[idx * 2] = width / 2 + (Math.random() - 0.5) * 100
          positions[idx * 2 + 1] = height / 2 + (Math.random() - 0.5) * 100
        }
        idIndex.set(id, idx) // 本批次先放置的新节点也能被后续新节点引用
      }
      // 温和回温：非全量 temp=10 重置，也不是冻结在 0.03 地板——让新节点在 ~2-3s 融入已收敛布局
      temperature = Math.max(temperature, ADD_REHEAT_TEMP)
      settled = false
      quietTicks = 0
      restartLoop() // 新增节点 → 重启迭代循环
      break
    }
    case 'remove-ids': {
      // 压缩：用旧 id 列表过滤，保留对应旧坐标（先前版本误用压缩后下标 → 位置错位）
      const rm = new Set(msg.ids)
      const n = nodeIds.length
      const oldIds = nodeIds
      const old = positions
      const keep: number[] = []
      for (let i = 0; i < n; i++) {
        if (!rm.has(oldIds[i])) keep.push(i)
      }
      nodeIds = keep.map((i) => oldIds[i])
      idsVersion++
      idsDirty = true
      positions = new Float32Array(keep.length * 2)
      velocities = new Float32Array(keep.length * 2)
      for (let w = 0; w < keep.length; w++) {
        const i = keep[w]
        positions[w * 2] = old[i * 2]
        positions[w * 2 + 1] = old[i * 2 + 1]
      }
      settled = false
      quietTicks = 0
      restartLoop() // 删除节点 → 重启迭代循环
      break
    }
    case 'pause':
      paused = true
      // 取消待执行的下一拍，冻结期间 0 计算（R8.3 隐藏时 CPU <0.5%）
      if (timerId !== null) clearTimeout(timerId)
      timerId = null
      break
    case 'resume':
      paused = false
      lastTick = 0
      restartLoop()
      break
  }
}

// 主线程 start() 之前先让布局跑起来（Worker 内自驱动循环，setTimeout 链，settled 自动停）
restartLoop()
