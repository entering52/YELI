// L5 — 窗口句柄竞态守卫（账本 §7.280「window not found 族」的统一收口）。
//
// 判据（tauri 2.10.3 源码，非推测）：core:window:* 命令在 Rust 侧 window/plugin.rs:39-47
// 经 `manager().get_window(label)` 查表，label 未注册即抛 `Error::WindowNotFound`，
// 序列化到 JS 侧就是字符串 "window not found"。两种时序会踩中：
//  ① 创建中被取用：WebviewWindow 构造只发起异步 create invoke，Rust 注册 label
//     完成前对句柄的任何操作（setPosition/setShadow…）查表落空 —— 2026-10-22 03:49:58
//     实锤（deskpet setPosition）；
//  ② 销毁后被取用：缓存的句柄在窗口被其它路径销毁后成为野句柄，close/show 同样落空
//     —— 2026-10-31 13:00:37 实锤（deskpet close）。
// 本模块把两种情况都转成**明确的返回值**（'gone' / 'already-gone'），不再让异常沿
// 调用链炸出去把整条功能链打断。
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'

/** 窗口操作结局：ok = 正常完成；gone = 窗口已不存在（销毁后被取用）。 */
export type WindowOpStatus = 'ok' | 'gone'

/** close 的三态：closed = 主动关掉；already-gone = 窗口本来就不在（等效达成）；error = 其它失败。 */
export type WindowCloseStatus = 'closed' | 'already-gone' | 'error'

/** 识别 tauri 的 WindowNotFound 错误（invoke reject 的载荷是字符串或 Error）。 */
export function isWindowGone(err: unknown): boolean {
  const msg = typeof err === 'string' ? err : err instanceof Error ? err.message : String(err ?? '')
  return msg.includes('window not found')
}

/**
 * 等待窗口在 Rust 侧完成注册（tauri://created），创建超时/失败时 reject。
 * 创建中被取用的根治前置：created 之前对句柄的一切操作都会 "window not found"。
 */
export function waitForCreated(win: WebviewWindow, timeoutMs = 10_000, label = 'window'): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label} 窗口创建超时（${timeoutMs / 1000}s）`)), timeoutMs)
    win.once('tauri://created', () => { clearTimeout(timer); resolve() })
    win.once('tauri://error', (event) => { clearTimeout(timer); reject(new Error(String(event.payload))) })
  })
}

/**
 * unminimize → show → setFocus 恢复链的守卫版。
 * - unminimize 单独宽容（缺 capability 不阻断，与本仓其余调用点约定一致）；
 * - show/setFocus 的 "window not found" → 返回 'gone'（销毁后被取用，不算错误）；
 *   其它错误照常抛（真故障不该被吞）。
 */
export async function activateWindowSafely(win: WebviewWindow): Promise<WindowOpStatus> {
  await win.unminimize().catch((e) => { console.warn(`[windowGuard] unminimize 被拒（缺 capability），继续 show/focus：${win.label}`, e); })
  try {
    await win.show()
    await win.setFocus()
    return 'ok'
  } catch (err) {
    if (isWindowGone(err)) return 'gone'
    throw err
  }
}

/**
 * close 的守卫版：窗口已不存在时返回 'already-gone'（等效达成，不吓人），
 * 其它失败返回 'error' 并由调用方决定日志。绝不因 window-not-found 抛出。
 */
export async function closeWindowQuietly(win: WebviewWindow): Promise<WindowCloseStatus> {
  try {
    await win.close()
    return 'closed'
  } catch (err) {
    if (isWindowGone(err)) return 'already-gone'
    console.warn(`[windowGuard] close 失败（非窗口不存在）：${win.label}`, err)
    return 'error'
  }
}
