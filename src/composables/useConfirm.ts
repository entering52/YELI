// src/composables/useConfirm.ts
// 应用内确认/通知对话框 — 替代原生 alert/confirm（原生弹窗样式与应用割裂、阻塞且不可定制）
// 用法：
//   const { confirm, notify } = useConfirm()
//   if (!(await confirm({ title: '删除', message: '…', danger: true }))) return
//   notify({ title: '提示', message: '…' })          // 返回值只表示「流程结束」，不表示「用户看过」
//
// ⚠️ 渲染端挂载位置（批 262 刀二）：**窗口外壳 `src/App.vue` 挂一次**，8 个窗口全覆盖。
// 视图层（`src/views/**`）一个都不许挂——同窗口双挂会让两个渲染器共享同一份模块级 `active`，
// 用户看到**两个一模一样的弹窗**。
//
// ⚠️ 不可挂死契约（批 262 刀二，此前是批 261 在册的 L-1）：
//   - 本窗口**没有渲染端**时，`confirm()` / `notify()` **立刻**按「未获授权 / 已告知」结算，
//     不等超时（此前 `request()` 只建 Promise、无任何超时 ⇒ `await confirm()` **永久挂起**）；
//   - 有渲染端但用户离席 ⇒ **超时**兜底，且**必须清掉 `active`**：否则用户回来会看到一个
//     「点了没反应」的幽灵弹窗（`settle()` 在 `active` 已清时幂等早返回）——比一直挂着更糟；
//   - 两条失败路径都 `console.error` + `addLog('error', …)` 留痕：**静默兜底当场红**。

import { ref, readonly } from 'vue'

export interface ConfirmOptions {
  /** 标题（缺省时不渲染标题行） */
  title?: string
  /** 正文（支持 \n 换行） */
  message: string
  /** 确认按钮文案（confirm 默认「确定」，alert 默认「知道了」） */
  confirmText?: string
  /** 取消按钮文案（默认「取消」，仅 confirm 显示） */
  cancelText?: string
  /** 危险操作：确认按钮红色 */
  danger?: boolean
  /** 等待上限（毫秒，仅 confirm 生效；缺省 5 分钟）。超时按「未获授权」结算 */
  timeoutMs?: number
}

interface ActiveRequest {
  kind: 'confirm' | 'alert'
  options: ConfirmOptions
  /** alert 无决策语义，仍保留 resolve 以便 settle 统一收口（alert 的 resolve 是空实现） */
  resolve: (value: boolean) => void
  timer: ReturnType<typeof setTimeout> | null
  /**
   * 身份令牌。⚠️ **不能用对象身份比较**：`active.value = req` 之后读回来的是 Vue 的
   * **响应式 Proxy**，`active.value !== req` 恒为真 —— 超时回调会因此静默早返回、
   * `resolve` 永不执行（批 262 刀二：这条被"超时结算"用例当场抓出）。
   */
  token: symbol
}

/** 确认框等待上限：5 分钟没人动 = 离席，按「未获授权」结算 */
const DEFAULT_CONFIRM_TIMEOUT_MS = 300_000

/** 渲染端计数：每个 `<AppConfirmDialog>` onMounted +1 / onUnmounted −1（每窗口一个 Vue 应用，天然单窗口） */
const renderers = ref(0)

/** 模块级单例：同窗口多处调用共享一个弹窗状态（重复请求时旧的自动按取消结算） */
const active = ref<ActiveRequest | null>(null)

function dropActive(result: boolean): void {
  const cur = active.value
  if (!cur) return
  if (cur.timer) { clearTimeout(cur.timer); cur.timer = null }
  active.value = null
  cur.resolve(result)
}

function noRendererMessage(what: string): string {
  return `确认框无渲染端：本窗口未挂载 <AppConfirmDialog />（${what} 已按「未获授权」处理，不阻塞调用方）`
}

function timeoutMessage(ms: number): string {
  return `确认框等待超时（${Math.round(ms / 1000)}s 无人操作）：按「未获授权」结算，弹窗已关闭`
}

export function useConfirm() {
  /**
   * 失败留痕：`console.error` 即可——`useConsole()` 里给 `console.error` 挂了 F12 钩子
   * （真机日志里那条 `[ERROR] <F12_Error> …` 就是它），会落进前端日志文件。
   * ⚠️ 刻意**不** import `useConsole`：那会把 `@tauri-apps/api/event` + `createUnlistenRegistry`
   * + plugin-fs 全套依赖拖进每一个 `useConfirm()` 消费者（批 262 刀二实测：一引入就
   * 打穿了 `McpSettings.test.ts` 对 `useTauriEvents` 的 mock）。
   */
  const traceFail = (_tag: string, message: string) => {
    console.error(`[useConfirm] ${message}`)
  }

  return {
    /** 当前弹窗请求（AppConfirmDialog 渲染数据源，只读） */
    active: readonly(active),

    /** confirm 替代：resolve(true)=确认 / resolve(false)=取消（ESC/遮罩/超时/无渲染端） */
    confirm: (options: ConfirmOptions): Promise<boolean> => {
      dropActive(false) // 重复请求：旧的那个按取消结算
      if (renderers.value === 0) {
        traceFail('Confirm_NoRenderer', noRendererMessage('confirm'))
        return Promise.resolve(false)
      }
      return new Promise<boolean>((resolve) => {
        const token = Symbol('confirm-request')
        const req: ActiveRequest = { kind: 'confirm', options, resolve, timer: null, token }
        const limit = options.timeoutMs ?? DEFAULT_CONFIRM_TIMEOUT_MS
        req.timer = setTimeout(() => {
          if (active.value?.token !== token) return // 已被 settle 收口，超时不再二次结算
          active.value = null
          req.timer = null
          // 先结算再留痕：留痕本身出问题也不能让调用方挂死
          resolve(false)
          traceFail('Confirm_Timeout', timeoutMessage(limit))
        }, limit)
        active.value = req
      })
    },

    /**
     * alert 替代：单「知道了」按钮，任意方式关闭。
     * 返回 `Promise<void>` —— **只表示流程结束，不表示用户看过**（超时/无渲染端也照样结束）。
     * 需要对「用户确实点过」做判断时，请另加显式 API，不要复用这个返回值。
     */
    notify: (options: ConfirmOptions): Promise<void> => {
      dropActive(false)
      if (renderers.value === 0) {
        traceFail('Notify_NoRenderer', noRendererMessage('notify'))
        return Promise.resolve()
      }
      return new Promise<void>((resolve) => {
        active.value = {
          kind: 'alert',
          options,
          resolve: () => { resolve() },
          timer: null,
          token: Symbol('notify-request'),
        }
      })
    },

    /** 结算当前弹窗（AppConfirmDialog 专用） */
    settle: (result: boolean) => dropActive(result),

    /**
     * 渲染端登记（AppConfirmDialog 专用）：返回注销函数。
     * ⚠️ 不登记就收不到弹窗——`request()` 会因「无渲染端」立刻结算。
     */
    registerRenderer: (): (() => void) => {
      renderers.value += 1
      return () => { renderers.value = Math.max(0, renderers.value - 1) }
    },
  }
}
