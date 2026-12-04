import { createApp } from "vue";
import { createPinia } from "pinia";
import App from "./App.vue";
import "./styles/yeli-tokens.css";
import "./styles/themes/theme.css";
import { applyTheme } from '@/core/theme';
import { useRustConfig, clearConfigCache } from "@/composables/useRustConfig";
import { listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import type { Window } from '@tauri-apps/api/window'
import { useConsole } from "@/composables/useConsole";
import { WINDOW_LABELS } from '@/core/windowLabels';
import { loadLive2DSDK } from '@/core/live2dSdk';
import { reportStartupStage } from '@/api/startup';
import { showInitialWindow, waitForView, isPrewarmedWindow } from '@/core/windowStartup';
import { reloadOrDefer } from '@/core/clearAllInFlight'
import { getErrorMessage } from '@/core/errors'

async function initTheme() {
  const saved = (await useRustConfig().get<string>("theme")) ?? "dark";
  applyTheme(saved);

  const unlistenConfigChanged = await listen<{ key: string }>(EVENT.CONFIG_CHANGED, async (event) => {
    if (event.payload.key === '*') {
      reloadOrDefer() // 清除流程在飞时延后这次自刷，见 core/clearAllInFlight
      return
    }
    if (event.payload.key === 'theme') {
      clearConfigCache(event.payload.key)
      const val = (await useRustConfig().get<string>("theme")) ?? "dark";
      applyTheme(val);
    }
  });
  return unlistenConfigChanged;
}

// ponytail: dynamic Live2D SDK load — only hub & deskpet need it
// (settings window lazily loads the SDK via ModelSettings.vue on upload)
async function bootstrap() {
  let win: Window | null = null
  // float-overlay 纯展示窗（show_float 工具）：capability 只授事件/隐藏/拉取载荷，
  // 无 rpc/sql/window:show 权限——主题/FTS5/自显示全部跳过，避免 ACL 拒绝中断 mount
  // （2026-08-24 修复：此前 initTheme 的 rpc_handler 被拒 → 抛错 → mount 永不执行 → 浮窗永远不显示）
  let isFloatOverlay = false
  let app: ReturnType<typeof createApp> | null = null
  try {
    if (import.meta.env.DEV) performance.mark('bootstrap-start')

    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    win = getCurrentWindow()
    isFloatOverlay = win.label === WINDOW_LABELS.floatOverlay

    const { hijackNativeConsole, initConsoleListener } = useConsole();
    hijackNativeConsole();
    if (import.meta.env.DEV) performance.mark('hijack-end')
    initConsoleListener().catch(error => console.error('[bootstrap] console listener failed:', error));
    if (import.meta.env.DEV) {
      performance.mark('console-end')
      performance.measure('hijackNativeConsole', 'bootstrap-start', 'hijack-end')
      performance.measure('initConsoleListener', 'hijack-end', 'console-end')
    }

    // R5.2.3: intentionally not unlistened — main.ts is the window lifecycle boundary;
    // the CONFIG_CHANGED listener is naturally released on WebView destroy.
    // DEVIATION(R5.2.3): no unmount hook exists at the entry-point level
    // float-overlay 从受控展示载荷取主题，不读取配置
    if (!isFloatOverlay) {
      await initTheme();
      if (win.label === WINDOW_LABELS.hub) await reportStartupStage('theme');
    }
    if (import.meta.env.DEV) {
      performance.mark('theme-end')
      performance.measure('initTheme', 'console-end', 'theme-end')
    }

    // ponytail: load Live2D SDK before Vue mount, only for windows that use it
    if (win.label === WINDOW_LABELS.hub || win.label === WINDOW_LABELS.deskpet) {
      await loadLive2DSDK()
      if (win.label === WINDOW_LABELS.hub) await reportStartupStage('sdk');
    }

    app = createApp(App);
    app.use(createPinia());
    app.mount("#app");
    if (import.meta.env.DEV) {
      performance.mark('mount-end')
      performance.measure('createApp+mount', 'theme-end', 'mount-end')
    }

    // Auxiliary windows wait for the resolved view (or its mounted error view).
    // Hub and float-overlay keep their Rust-owned visibility paths.
    // 启动期预创建窗既不自显示也不等视图：显示时机由 hub 的激活路径决定，
    // 视图加载态交给它自己的 loading/error 组件（等待只会把提前预热变成提前弹出）。
    if (win.label !== WINDOW_LABELS.hub && !isFloatOverlay && !isPrewarmedWindow()) {
      await waitForView()
      await showInitialWindow(win)
    }

    if (win.label === WINDOW_LABELS.hub) {
      // 动态导入：IM 模块链（router + QQ/微信适配器 + ws 封装）仅 hub 窗口需要，
      // 其余 7 个窗口不再为此付出模块解析与执行开销。
      const { IMLifecycle } = await import("@/core/im/IMLifecycle");
      IMLifecycle.getInstance().init().catch(console.error);
    }
    if (import.meta.env.DEV) {
      performance.mark('im-init-end')
      performance.measure('IMLifecycle.init (fire)', 'mount-end', 'im-init-end')
      performance.measure('bootstrap (total)', 'bootstrap-start', 'im-init-end')
    }
  } catch (e) {
    console.error(`[bootstrap:${win?.label ?? 'unknown'}] init failed:`, e)
    if (win?.label === WINDOW_LABELS.hub) {
      // detail 让 Rust 侧 Startup 日志带上真实错误（initTheme/chunk 失败等），
      // 此前只有前端 console 的 F12_Error 一条线，排障时对不上号。
      // 归一化必须走 getErrorMessage：就地把 e 字符串化会把 ErrorPayload 打成
      // [object Object]，且被 errorSinkRatchet 门禁记档。
      const detail = getErrorMessage(e)
      await reportStartupStage('failed', detail).catch(error => console.error('[startup] report failed:', error))
    } else if (win && !isFloatOverlay) {
      // Stop the old async tree before replacing it: a late chunk must not repaint this fallback.
      app?.unmount()
      const root = document.getElementById('app')
      if (root) {
        const errorView = document.createElement('div')
        errorView.className = 'view-async-state view-error'
        errorView.textContent = '视图加载失败，请重启应用'
        root.replaceChildren(errorView)
        const label = win.label
        await showInitialWindow(win).catch(error => console.error(`[window:${label}] show failed:`, error))
      }
    }
  }

  // 多窗口 FTS5 初始化（initMemoryTables）已随文件记忆索引整链退役删除
  // （2026-09-23，裁决 D3）：memory_meta / memory_fts 两表由前端迁移 v8/v9
  // DROP，各窗口不再需要播种任何前端 FTS 索引（对话全量记录的索引在 Rust 侧
  // chat_history_fts，由 SQLite 触发器自动维护）。
}

bootstrap();
