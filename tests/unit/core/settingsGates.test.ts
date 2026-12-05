// 常规设置页父子开关依赖（src/core/settingsGates.ts）—— 依赖图回归锚
// 覆盖：① 节根关闭 → 全节（含二级子项）不可用
//      ② 中间层关闭 → 只有其下级不可用，兄弟分支不受影响
//      ③ ★ 关键锚：care 挂的是 proactive 而**不是**感知总开关
//         （键名看起来平级，实际关怀事件只在 `if cfg.proactive` 块内生产）
//      ④ ★ 关键锚：spontaneous.grounding 是跨节依赖，需两节根同时开启
import { describe, it, expect } from 'vitest'
import {
  perceptionGates,
  spontaneousGates,
  type PerceptionSwitchState,
} from '@/core/settingsGates'

/** 三个开关全开（各用例从此处收窄，只关掉被测的那一个） */
const ALL_ON: PerceptionSwitchState = { enabled: true, foreground: true, proactive: true }

/** 关闭 state 中指定的键 */
function withOff(...keys: Array<keyof PerceptionSwitchState>): PerceptionSwitchState {
  const s = { ...ALL_ON }
  for (const k of keys) s[k] = false
  return s
}

describe('perceptionGates', () => {
  it('全部开启：所有子项可用', () => {
    expect(perceptionGates(ALL_ON)).toEqual({
      foreground: true,
      titleMode: true,
      screen: true,
      proactive: true,
      quietHours: true,
      moodLink: true,
      care: true,
    })
  })

  it('节根关闭（默认态）：整个环境感知节不可用，含二级子项', () => {
    // 注意 foreground / proactive 本身仍为 true——节根一票否决
    const gates = perceptionGates(withOff('enabled'))
    expect(Object.values(gates)).toEqual([false, false, false, false, false, false, false])
  })

  it('感知前台应用关闭：只有窗口标题不可用，其余不受影响', () => {
    const gates = perceptionGates(withOff('foreground'))
    expect(gates.titleMode).toBe(false)
    // 行自身仍可点（关了必须能再开回来）；它对下级的约束体现在 titleMode
    expect(gates.foreground).toBe(true)
    // 兄弟分支与主动观察族都不受牵连
    expect(gates.screen).toBe(true)
    expect(gates.proactive).toBe(true)
    expect(gates.quietHours).toBe(true)
    expect(gates.moodLink).toBe(true)
    expect(gates.care).toBe(true)
  })

  it('★ 主动观察关闭：勿扰时段 / 观察牵动情绪 / 关怀 一起不可用，屏幕观察不受影响', () => {
    const gates = perceptionGates(withOff('proactive'))
    expect(gates.quietHours).toBe(false)
    expect(gates.moodLink).toBe(false)
    // 关怀事件唯一生产者 score_and_submit 位于 `if cfg.proactive` 块内
    // （snapshot.rs:499 → :999），故 care 必须随 proactive 置灰
    expect(gates.care).toBe(false)
    // 屏幕观察是感知总开关的直接下级，与主动观察平级
    expect(gates.screen).toBe(true)
    // 行自身仍可点（关了必须能再开回来）
    expect(gates.proactive).toBe(true)
  })

  it('★ care 不随感知总开关单独放行——节根关闭时 proactive 为 true 也不可用', () => {
    // 反例锚：若有人把 care 改成只依赖 enabled，本用例会失败
    const gates = perceptionGates({ enabled: false, foreground: true, proactive: true })
    expect(gates.care).toBe(false)
  })
})

describe('spontaneousGates', () => {
  it('两节根全开：子项均可用', () => {
    expect(spontaneousGates(true, true)).toEqual({ grounding: true, maxPerDay: true })
  })

  it('自发想念关闭：两个子项均不可用', () => {
    expect(spontaneousGates(false, true)).toEqual({ grounding: false, maxPerDay: false })
  })

  it('★ 仅感知总开关关闭：只有「想念贴合当下」不可用，「每天最多」不受影响', () => {
    // grounding 注入的是 build_environment_block 的脱敏摘要；感知关闭 → 快照为空
    // → 摘要无内容 → 开关为 true 也等于没开。跨节依赖，非父子关系。
    expect(spontaneousGates(true, false)).toEqual({ grounding: false, maxPerDay: true })
  })
})
