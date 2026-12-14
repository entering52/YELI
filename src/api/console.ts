// src/api/console.ts — 前端本地日志上报（Step 3）：写入 Rust 内存环形缓冲供 read_console 自省
import { invokeRpc } from '@/api/rpc'

/** fire-and-forget 上报一条前端本地日志（Rust 侧统一脱敏 + 2000 字截断）。 */
export async function pushConsoleLog(level: string, source: string, message: string): Promise<void> {
  await invokeRpc<null>({ type: 'pushConsoleLog', level, source, message }, null)
}
