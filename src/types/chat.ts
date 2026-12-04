// P2-3: Canonical ChatMessage type — single source of truth
// Superset of all ChatMessage usage across the project (chatCore, boundary, chatRequest, useChat, IpcBridge)
export interface ChatMessage {
  role: 'user' | 'assistant' | 'system'
  content: string
  /** 是否包含 tool_use 块 */
  toolUse?: boolean
  /** 是否包含 tool_result 块 */
  toolResult?: boolean
  /** 是否包含 thinking 块 */
  thinking?: boolean
}
