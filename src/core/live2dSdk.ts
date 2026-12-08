// src/core/live2dSdk.ts
// L6 表现层 · 职责：按需、幂等地加载 Live2D Cubism Core SDK（live2dcubismcore.min.js）
// 对应规则: R6.1.1（SDK 许可）、R6.1.3（加载失败降级而非阻塞）
//
// 加载时机（2026-12-08 起）：只在真正要渲染 Live2D 模型时才动态注入 <script>——
//   · hub / 桌宠：initEngine 查到目标模型后、MODEL_CHANGED 冷启动懒加载时（useLive2D.ts）；
//   · 设置页模型预览：导入模型截帧前（ModelSettings.vue）。
// 聊天室 / 设置页 / Agent Space 等不渲染模型的窗口、以及无模型的 hub / 桌宠，一律零加载。
//
// ⚠️ 顺序硬约束：pixi-live2d-display/cubism4 在**模块求值期**就有顶层守卫
//   if (!window.Live2DCubismCore) throw new Error('Could not find Cubism 4 runtime...')
// 所以任何 import('@/core/Live2DManager') 都必须排在 `await loadLive2DSDK()` 之后，
// 且 Live2DManager / cubism4 绝不能出现在普通窗口的静态依赖链上
// （build/windowChunkBoundary.ts 在构建期守这条线）。

let sdkFailure: string | null = null
let inFlight: Promise<void> | null = null

/** 脚本加载的最长等待（本地同源文件，正常毫秒级；超时即按失败降级，不让调用方挂死）。 */
const LOAD_TIMEOUT_MS = 10_000

/** SDK 加载失败原因（null = 未尝试或已成功）。供模型加载失败时给出可诊断的错误信息。 */
export function getSdkFailureReason(): string | null {
  return sdkFailure
}

function hasSdk(): boolean {
  return typeof window !== 'undefined' && !!(window as unknown as { Live2DCubismCore?: unknown }).Live2DCubismCore
}

/**
 * 确保 Live2D Cubism Core 已注入 `window.Live2DCubismCore`。
 * - 幂等：已存在直接 resolve；并发调用共享同一次脚本加载（`inFlight`）。
 * - 永不 reject（R6.1.3）：加载失败 / 超时 / 脚本未注入全局变量 → 记录 `sdkFailure` 后 resolve，
 *   调用方用 `getSdkFailureReason()` 判断是否真的可用。失败后再次调用会重新尝试加载。
 */
export function loadLive2DSDK(): Promise<void> {
  if (hasSdk()) {
    sdkFailure = null
    return Promise.resolve()
  }
  if (inFlight) return inFlight

  inFlight = new Promise<void>((resolve) => {
    const url = `${import.meta.env.BASE_URL}live2dcubismcore.min.js`
    let script: HTMLScriptElement | null = null
    let timer: ReturnType<typeof setTimeout> | undefined
    const settle = (failure: string | null) => {
      clearTimeout(timer)
      if (failure) {
        script?.remove() // 失败的 <script> 不留在 DOM 里，下一次调用才能干净重试
        sdkFailure = failure
        console.warn('[live2dSdk] Live2D SDK unavailable:', failure)
      } else {
        sdkFailure = null
      }
      inFlight = null
      resolve()
    }

    if (typeof document === 'undefined') {
      settle('Live2D SDK 需要浏览器环境（document 不可用）')
      return
    }
    script = document.createElement('script')
    script.src = url
    script.async = true
    script.onload = () => {
      if (hasSdk()) settle(null)
      else settle(`Live2DCubismCore 未注入（${url} 已加载但没有定义全局对象，文件可能损坏或被替换）`)
    }
    script.onerror = () => settle(`${url} 加载失败（文件缺失、被打包/路径配置排除，或被 CSP 拦截）`)
    timer = setTimeout(() => settle(`${url} 加载超时（${LOAD_TIMEOUT_MS / 1000}s）`), LOAD_TIMEOUT_MS)
    document.head.appendChild(script)
  })
  return inFlight
}
