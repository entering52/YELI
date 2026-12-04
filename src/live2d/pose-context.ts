// src/live2d/pose-context.ts
// 姿态层需要读、但归属在别处的运行时信息的「按模型登记」小表（WeakMap：模型销毁即回收）。
// 目的：避免为了让姿态层读到双通道表情控制器的当前表情而去改 Live2DManager（file-size 棘轮：>800 行文件只许变小）。
//   - DualExpressionController（expression.ts）构造时登记「当前活跃表情运动」的读取函数；
//   - PoseLayer（pose-layer.ts）读取，用于避开 Blend=Overwrite 的参数。

type Source = () => unknown[]

const expressionSources = new WeakMap<object, Source>()

export function registerExpressionSource(model: object, source: Source): void {
  expressionSources.set(model, source)
}

export function unregisterExpressionSource(model: object): void {
  expressionSources.delete(model)
}

/** 该模型当前所有活跃表情运动（face + gesture）；未登记返回空数组。读取失败不抛 */
export function getExpressionMotions(model: object): unknown[] {
  try {
    return expressionSources.get(model)?.() ?? []
  } catch {
    // 表情队列在换装销毁瞬间可能处于半析构态：读不到就当没有，姿态层下一拍重读
    return []
  }
}

// ── PoseLayer 按模型登记（interaction-motion / useBodyAct / HubView 通过模型找到它；
//    值类型刻意为 unknown，类型化出口在 pose-layer.ts::getPoseLayer，避免本文件与 pose-layer 循环依赖）──

const poseLayers = new WeakMap<object, unknown>()

export function registerPoseLayer(model: object, layer: unknown): void {
  poseLayers.set(model, layer)
}

export function unregisterPoseLayer(model: object): void {
  poseLayers.delete(model)
}

export function getPoseLayerFor(model: object): unknown {
  return poseLayers.get(model) ?? null
}

/** CubismMotionQueueManager 里尚未结束的运动对象（`_motions[i]._motion`，跳过 `_finished`）；形状不符返回空数组 */
export function queuedMotions(queueManager: unknown): unknown[] {
  const list = (queueManager as { _motions?: unknown } | null | undefined)?._motions
  if (!Array.isArray(list)) return []
  const out: unknown[] = []
  for (const entry of list) {
    const e = entry as { _motion?: unknown; _finished?: unknown } | null
    if (e && e._motion && e._finished !== true) out.push(e._motion)
  }
  return out
}
