// src/core/errors.ts
// R5.1.2: 禁止 any。catch 变量统一用 unknown + 类型守卫，
// 通过本工具把未知异常归一化为可读字符串，避免各处 `catch (e: any)`。

/** 后端 `#[tauri::command]` 的错误类型（`src-tauri/crates/yeli-core/src/error.rs` 的 `ErrorPayload`）。
 *  它是 **struct** ⇒ 过 IPC wire 是个 JSON 对象，而 `src/api/rpc.ts` 对普通错误 `throw err` 原样 rethrow
 *  ⇒ 前端 catch 到的是普通对象（不是 `Error` 实例）。`detail` 带 `#[serde(skip)]` ⇒ 不会到这里。 */
interface RpcErrorPayload {
  code?: unknown
  message?: unknown
  retryable?: unknown
}

const asPayload = (err: object): RpcErrorPayload => err as RpcErrorPayload

/**
 * 把任意捕获到的异常归一化为**给人读的一句**（要求②：UI 层要给人类可读的消息）。
 * - `Error` 实例取 `message`
 * - 字符串直接返回
 * - **`ErrorPayload` 形状取它的 `message`**（← 第一百一十八批补的分支：旧实现落到最后一支
 *   `JSON.stringify` ⇒ 用户看到的是 `{"code":"DB","message":"数据读写异常",…}` 这种裸 JSON，
 *   而绕开本函数、直接 `String(e)` / `${e}` 的 77 处更糟 —— `[object Object]`，
 *   后端两批脱敏工作做的中文摘要在最后一被销毁）
 * - `retryable` 是真的时候把"可重试"说出来（这个字段本来就是给 UI 用的，之前被整段丢掉）
 * - 其余尽力序列化，失败则 `String()` 兜底（**不许**产出 `[object Object]`）
 */
export function getErrorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  if (err == null) return '未知错误';
  if (typeof err === 'object') {
    const { message, retryable } = asPayload(err);
    if (typeof message === 'string' && message.trim()) {
      return retryable === true ? `${message}（可重试）` : message;
    }
  }
  const json = safeStringify(err);
  if (typeof json === 'string' && json.length > 0 && json !== '[object Object]') return json;
  return '未知错误';
}

function safeStringify(err: unknown): string | null {
  try {
    const out = JSON.stringify(err);
    return typeof out === 'string' ? out : null;      // 函数 / symbol 会返回 undefined ⇒ 走兜底
  } catch {
    return null;                                      // 循环引用 ⇒ 走兜底
  }
}
