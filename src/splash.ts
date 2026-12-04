// L7 startup-only entry. Rules: retained snapshot, bounded polling, no sensitive errors.
import { closeSplash, dragSplash, getStartupStatus, showSplash } from '@/api/startup'
import { applyTheme } from '@/core/theme'
import type { StartupStage } from '@/types/startup'

// 窗口首帧后再自显示：tauri.conf.json 中 splash visible:false，避免 WebView2
// 初始化期间（冷启动 1-3s，杀软扫描更久）只显示 backgroundColor 纯色矩形。
// 双 rAF：第一帧完成布局，第二帧确保样式/进度条已提交到屏幕。
requestAnimationFrame(() =>
  requestAnimationFrame(() => {
    showSplash().catch((error) => console.error('[splash] show failed', error))
  })
)

const stages: Record<Exclude<StartupStage, 'failed'>, [number, string]> = {
  starting: [0, '正在准备本地服务'],
  config: [15, '配置已就绪，正在恢复会话'],
  runtime: [30, '会话已就绪，正在装配服务'],
  services: [45, '服务已装配，正在初始化记忆'],
  backend: [60, '本地初始化完成，正在加载界面'],
  theme: [70, '外观已就绪，正在加载角色引擎'],
  sdk: [80, '角色引擎检查完成，正在加载主界面'],
  view: [90, '主界面已挂载，正在准备角色'],
  ready: [100, '启动完成'],
}

const progress = document.querySelector<HTMLProgressElement>('#progress')!
const stageText = document.querySelector<HTMLElement>('#stage')!
const detail = document.querySelector<HTMLElement>('#detail')!
let timer: ReturnType<typeof setTimeout> | undefined
let stopped = false
const closeButton = document.querySelector<HTMLButtonElement>('#close')!
const titlebar = document.querySelector<HTMLElement>('#titlebar')!
// 启动失败提示用的真实日志目录（每次成功快照后更新；IPC 从未通过时保持 null）
let logDir: string | null = null

closeButton.addEventListener('click', async () => {
  if (closeButton.disabled) return
  closeButton.disabled = true
  try {
    // Native close requests reuse the existing cancellation and ordered shutdown path.
    await closeSplash()
  } catch (error) {
    console.error('[splash] close failed', error)
    closeButton.disabled = false
    detail.textContent = '关闭未成功，请重试。'
  }
})
titlebar.addEventListener('mousedown', async (event) => {
  if (event.button !== 0 || (event.target as Element).closest('button')) return
  try { await dragSplash() }
  catch (error) { console.error('[splash] drag failed', error) }
})

function stop() {
  stopped = true
  clearTimeout(timer)
  clearTimeout(deadline)
}

function fail() {
  stop()
  document.body.dataset.failed = ''
  stageText.textContent = '启动未完成'
  // 给出真实路径而不说"应用日志"（2026-11-02 前：日志在 %TEMP%\yeli_logs，
  // 用户找不到且会被磁盘清理器删掉）。路径可选中复制，粘贴到资源管理器即达。
  detail.textContent = logDir
    ? `请关闭此窗口后重新启动夜璃。详细原因已记录在日志中（可复制打开）：${logDir}`
    : '请关闭此窗口后重新启动夜璃。详细原因已记录在应用日志中。'
}

// 110s 只兜「IPC 挂死/一直无响应」；每收到一次快照就续期。固定值曾小于
// dev 侧 180s 看门狗预算 ⇒ 冷启动慢时 splash 先自行宣布失败（2026-11-02
// desktop-01-startup-failed.png），而 Rust 侧还有自动重载 hub 的重试机会。
let deadline = setTimeout(fail, 110_000)
function resetDeadline() {
  clearTimeout(deadline)
  deadline = setTimeout(fail, 110_000)
}
async function poll() {
  try {
    const snapshot = await getStartupStatus()
    if (stopped) return
    if (snapshot.logDir) logDir = snapshot.logDir
    resetDeadline()
    applyTheme(snapshot.theme)
    const stage = snapshot.stage
    if (stage === 'failed') { fail(); return }
    const [value, label] = stages[stage]
    progress.value = Math.max(progress.value, value)
    stageText.textContent = stage === 'ready' ? '启动完成' : '正在启动…'
    detail.textContent = label
    if (stage === 'ready') { stop(); return }
    timer = setTimeout(() => { void poll() }, 200)
  } catch (error) {
    console.error('[splash] status unavailable', error)
    fail()
  }
}
window.addEventListener('pagehide', stop, { once: true })
void poll()
