// src/api/emotion.ts
// 情绪广播（2026-09-20 遗留 #4：跨窗口 realm 隔离修复）
//
// 背景：Live2D 的 active manager 是**模块级单例**而模块态是 per-window 的
//（Tauri 每窗口独立 JS 上下文，见 src/live2d/bridge.ts），因此前端直接调用
// manager.setExpressionPreset() 只会改变「当前窗口」的模型。LLM 标签路径不受影响
//（Rust 全局 emit agent://emotion-motion），但 STT 语音情绪是纯前端感知的。
//
// 做法：把前端感知到的情绪交回 Rust，由 Rust 以**与 LLM 标签完全相同的事件**广播，
// 所有窗口经统一的 useEmotionExpression 监听落地业务（表情 + 动作 + 词表归一化）。
import { invokeRpc } from './rpc'

/**
 * 广播一次情绪（全窗口生效）。
 * 失败不抛出：情绪是表现层信号，不应打断录音/对话主流程。
 * @returns 是否成功交给 Rust 广播
 */
export async function broadcastEmotion(emotion: string): Promise<boolean> {
  const label = emotion?.trim()
  if (!label) return false
  try {
    await invokeRpc<void>({ type: 'broadcastEmotion', emotion: label })
    return true
  } catch (err) {
    console.warn('[emotion] 情绪广播失败（不阻断主流程）:', err)
    return false
  }
}
