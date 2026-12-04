// src/core/live2dSdk.ts
// L6 表现层 · 职责：幂等确认 Live2D Cubism Core SDK 已就绪
// 对应规则: R6.1.1（SDK 许可）、R6.1.3（加载失败降级而非阻塞）
//
// ⚠️ SDK 的实际加载已前移到 index.html 的同步 <script>（2026-09-20）。
// 原因：pixi-live2d-display/cubism4 在**模块求值期**就有顶层守卫
//   if (!window.Live2DCubismCore) throw new Error('Could not find Cubism 4 runtime...')
// 而 useLive2D.ts → Live2DManager.ts → cubism4 是静态导入链，在 main.ts 的
// bootstrap() 执行之前就跑完了。历史上本模块用 createElement('script') 动态注入，
// 永远晚于该守卫 → cubism4 模块抛错 → 组件树挂载失败 → 模型剪影空白。
// 现在改为「HTML 解析期同步注入 + 此处只做就绪确认」，与 yuki 的实现同构。
// 保留本模块是为了给模型加载失败路径提供可诊断的失败原因（不改变导出签名）。

let sdkFailure: string | null = null

/** SDK 加载失败原因（null = 未尝试或已成功）。供模型加载失败时给出可诊断的错误信息。 */
export function getSdkFailureReason(): string | null {
  return sdkFailure
}

export function loadLive2DSDK(): Promise<void> {
  const hasSdk = typeof window !== 'undefined' && !!(window as unknown as { Live2DCubismCore?: unknown }).Live2DCubismCore
  if (hasSdk) {
    sdkFailure = null
    return Promise.resolve()
  }
  // index.html 的同步脚本未能注入全局对象 —— 脚本缺失、路径错误或被 CSP 拦截
  sdkFailure = 'Live2DCubismCore 未注入（index.html 的 live2dcubismcore.min.js 未加载或被打包/路径配置排除）'
  console.warn('[live2dSdk] Live2D SDK unavailable:', sdkFailure)
  return Promise.resolve()
}
