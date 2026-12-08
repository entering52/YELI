<script setup lang="ts">
// 设置中心 · 关于页（2026-12-08 UI 优化 Step 2：从 SettingsView.vue 抽出，外壳只留导航与 Tab 路由）。
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { createWebviewWindow } from '@/composables/useWindowManager'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { WINDOW_SIZES } from '@/core/windowSizes'

const openConsole = async () => {
  try {
    const consoleWin = await WebviewWindow.getByLabel(WINDOW_LABELS.consoleRoom)
    if (consoleWin) {
      // 统一恢复链（2026-08-26）：unminimize→show→focus；死句柄关掉重建
      try {
        await consoleWin.unminimize().catch((e) => { console.warn('[settings] 日志中心 unminimize 失败，继续走 show/focus:', e); })
        await consoleWin.show()
        await consoleWin.setFocus()
        return
      } catch (e) { console.warn('[settings] 日志中心句柄已死且 close 也失败：窗口既没恢复也没销毁，重建可能被拒:', e); await consoleWin.close().catch((e2) => { console.error('[settings] 日志中心 close 失败:', e2); }); }
    }
    // 走收口：restore 在 tauri://created 之后才执行（批次 247 —— 原先紧跟 new 的 restore
    // 跑在 Rust 注册 label 之前，日志实测 "窗口不存在（调用过早或 label 拼错）"，位置存档必丢）
    await createWebviewWindow(WINDOW_LABELS.consoleRoom, {
      url: '/', title: '夜璃 日志中心',
      ...WINDOW_SIZES.consoleRoom,
      decorations: true, transparent: false,
      resizable: true, center: true, visible: false,
    })
  } catch (e) { console.warn('获取日志窗口失败:', e) }
}
</script>

<template>
  <div class="settings-page about-page">
    <div class="about-panel">
      <div class="about-brand">
        <h1 class="about-title">夜璃 Yeli</h1>
        <span class="about-version">v1.1.3</span>
      </div>
      <p class="about-tagline">让 AI 更有温度，成为你的数字伙伴。</p>

      <div class="about-meta">
        <div class="about-meta-row"><span class="about-meta-label">应用</span><span class="about-meta-value">夜璃 AI 桌面伴侣</span></div>
        <div class="about-meta-row"><span class="about-meta-label">内核</span><span class="about-meta-value">Tauri 2 · Vue 3</span></div>
        <div class="about-meta-row"><span class="about-meta-label">角色渲染</span><span class="about-meta-value">Live2D · WebGL</span></div>
        <div class="about-meta-row"><span class="about-meta-label">记忆引擎</span><span class="about-meta-value">Anima</span></div>
      </div>

      <div class="about-actions">
        <button class="primary-btn outline" @click="openConsole">
          <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round"><polyline points="40 64 112 128 40 192"/><line x1="128" y1="200" x2="216" y2="200"/></svg>
          日志中心
        </button>
      </div>
    </div>

    <p class="about-footer">© 2026 夜璃 · 在每一个夜晚陪伴你</p>
  </div>
</template>

<style scoped>
.about-page {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 16px;
  padding-top: 32px;
  overflow-y: auto;
}

.about-panel {
  width: min(100%, 420px);
  padding: 24px;
  border-radius: var(--radius-2xl);
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-default);
  box-shadow:
    inset 0 0.5px 0 var(--glass-highlight),
    var(--glass-shadow);
}

.about-brand {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px;
}

.about-title {
  margin: 0;
  font: var(--text-display-lg-mobile);
  letter-spacing: -0.02em;
  color: var(--clr-on-surface);
  text-wrap: balance;
}

.about-version {
  display: inline-flex;
  align-items: center;
  padding: 3px 12px;
  border-radius: var(--radius-full);
  background: var(--yeli-accent-soft);
  color: var(--yeli-text-accent);
  font-size: 11px;          /* T3 */
  font-weight: 600;
  letter-spacing: 0.08em;
}

.about-tagline {
  margin: 8px 0 0;
  font-size: 13px;          /* T1 */
  line-height: 20px;
  color: var(--text-secondary);
}

.about-meta {
  margin-top: 24px;
  border-top: 0.5px solid var(--border-subtle);
}

.about-meta-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 0;
}

.about-meta-row + .about-meta-row {
  border-top: 0.5px solid var(--border-subtle);
}

.about-meta-label {
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  letter-spacing: 0.04em;
}

.about-meta-value {
  font-size: 12px;          /* T2 */
  font-weight: 500;
  color: var(--text-primary);
}

.about-actions {
  display: flex;
  justify-content: flex-end;
  margin-top: 16px;
  padding-top: 16px;
  border-top: 0.5px solid var(--border-subtle);
}

.about-footer {
  margin: 0;
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  letter-spacing: 0.04em;
}
</style>
