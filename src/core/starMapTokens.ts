// src/core/starMapTokens.ts
// 星图的 CSS Token 读取（从 useStarMap 拆出，批 262 刀四）。
//
// 为什么拆：`useStarMap.ts` 早已破 800 行线、被 `scripts/file-size.test.mjs` 的棘轮盯着
// （"破线上限的文件只能不变或变小"）。刀四要给它加"删除记忆必须先确认"的门（P0），
// 加不进去就必须先把一块自洽的东西搬出去——这里搬的是**纯读 token**：
// 无响应式、无 canvas、无副作用，只有一次 `getComputedStyle` 与一张默认值表。
//
// 缓存由调用方持有（`useStarMap` 的主题切换处会把缓存置空重建，见其 `cachedTokens = null`）。

export interface StarMapTokens {
  bgColor: string
  focusColor: string
  nodePos: string
  nodeNeg: string
  edgeColor: string
  archivedColor: string
  constellationColor: string
}

/** 读一次全部星图 Token（缺省值 = 暗色主题的兜底，避免首帧取不到值就画不出来） */
export function readStarMapTokens(): StarMapTokens {
  const style = getComputedStyle(document.documentElement)
  return {
    bgColor: style.getPropertyValue('--starmap-bg').trim() || '#141516',
    focusColor: style.getPropertyValue('--starmap-focus').trim() || 'rgba(240,241,241,0.90)',
    nodePos: style.getPropertyValue('--starmap-node-pos').trim() || '#ffb4ab',
    nodeNeg: style.getPropertyValue('--starmap-node-neg').trim() || '#aac7ff',
    edgeColor: style.getPropertyValue('--starmap-edge').trim() || 'rgba(255,255,255,0.12)',
    archivedColor: style.getPropertyValue('--starmap-archived').trim() || 'rgba(255,255,255,0.04)',
    constellationColor: style.getPropertyValue('--starmap-constellation').trim() || 'rgba(167,139,250,0.35)',
  }
}
