// src/api/pty.ts — PTY 终端 RPC 封装（镜像 Rust exec_runtime/pty.rs）
// 职责: TerminalPanel 控制面（spawn/write/resize/kill/list/readFrom）；
//       数据面输出流走 terminal://output 事件（onTerminalOutput 订阅）
// 权限: ACL 仅 agent-space / console-room 窗口

import { invokeRpc } from '@/api/rpc'
import { listen } from '@tauri-apps/api/event'
import { EVENT, type TerminalOutputPayload, type TerminalExitPayload } from '@/types/events'

/** PTY 会话信息（镜像 Rust PtyInfo，camelCase） */
export interface PtyInfoDto {
  id: string
  shell: string
  cwd: string
  cols: number
  rows: number
  running: boolean
  exitCode: number | null
  pid: number | null
}

/** 重放读取结果（迟到 attach / 断线恢复） */
export interface PtyReadFromDto {
  /** 缓冲区绝对起点（已丢弃字节数；cursor < base 表示需整页重绘） */
  base: number
  cursor: number
  data: string
}

/** 创建终端会话。preferShell 缺省自动检测（pwsh → powershell → Git Bash → cmd） */
export function ptySpawn(opts: {
  preferShell?: string
  cwd?: string
  cols?: number
  rows?: number
}): Promise<PtyInfoDto> {
  return invokeRpc<PtyInfoDto>({
    type: 'ptySpawn',
    preferShell: opts.preferShell ?? null,
    cwd: opts.cwd ?? null,
    cols: opts.cols ?? 80,
    rows: opts.rows ?? 24,
  })
}

/** 写入用户键盘输入 */
export async function ptyWrite(id: string, data: string): Promise<void> {
  await invokeRpc<unknown>({ type: 'ptyWrite', id, data })
}

/** 尺寸调整（容器 resize 时同步 PTY，ConPTY 原生支持） */
export async function ptyResize(id: string, cols: number, rows: number): Promise<void> {
  await invokeRpc<unknown>({ type: 'ptyResize', id, cols, rows })
}

/** 终止会话 */
export async function ptyKill(id: string): Promise<void> {
  await invokeRpc<unknown>({ type: 'ptyKill', id })
}

/** 会话列表（含已退出，前端可回看） */
export function ptyList(): Promise<PtyInfoDto[]> {
  return invokeRpc<PtyInfoDto[]>({ type: 'ptyList' }, [])
}

/** 重放读取：返回 base 之后全部缓冲。cursor 传上次返回的 cursor 实现增量。 */
export function ptyReadFrom(id: string, cursor?: number): Promise<PtyReadFromDto> {
  return invokeRpc<PtyReadFromDto>({ type: 'ptyReadFrom', id, cursor: cursor ?? null })
}

/** 订阅终端输出流（数据面）。返回取消函数。 */
export function onTerminalOutput(handler: (p: TerminalOutputPayload) => void): Promise<() => void> {
  return listen<TerminalOutputPayload>(EVENT.TERMINAL_OUTPUT, (e) => handler(e.payload))
}

/** 订阅终端退出事件。返回取消函数。 */
export function onTerminalExit(handler: (p: TerminalExitPayload) => void): Promise<() => void> {
  return listen<TerminalExitPayload>(EVENT.TERMINAL_EXIT, (e) => handler(e.payload))
}
