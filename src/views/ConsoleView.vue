<script setup lang="ts">
import { ref, watch, nextTick, onMounted, onUnmounted, computed } from 'vue';
import { useConsole } from '@/composables/useConsole';
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue';

const { logs, clearLogs, addLog, initConsoleListener, destroyConsoleListener } = useConsole();
const terminalRef = ref<HTMLElement | null>(null);
const isAutoScroll = ref(true);

// 🌟 新增：当前激活的过滤器
const allLevels = ['info', 'success', 'warning', 'error', 'system'];
const activeFilters = ref([...allLevels]);

// ==========================================
// 🌟 1. 控制台专属主题管理系统
// ==========================================
const isSettingsOpen = ref(false);

function readDefaultTheme() {
  const css = getComputedStyle(document.documentElement);
  const color = (name: string) => css.getPropertyValue(`--terminal-${name}`).trim();
  return {
    fontFamily: "'Consolas', 'Monaco', 'Courier New', monospace",
    fontSize: 13,
    lineHeight: 1.6,
    bgColor: color('background'),
    colorInfo: color('foreground'),
    colorSuccess: color('green'),
    colorWarning: color('yellow'),
    colorError: color('red'),
    colorSystem: color('foreground'),
    colorTime: color('bright-black'),
    colorSource: color('foreground'),
  };
}
let defaultTheme = readDefaultTheme();
let themeObserver: MutationObserver | null = null;

const consoleTheme = ref({ ...defaultTheme });

// 计算 CSS 变量，绑定到根节点上
const themeVars = computed(() => ({
  '--console-font': consoleTheme.value.fontFamily,
  '--console-size': `${consoleTheme.value.fontSize}px`,
  '--console-line': consoleTheme.value.lineHeight,
  '--console-bg': consoleTheme.value.bgColor,
  '--color-info': consoleTheme.value.colorInfo,
  '--color-success': consoleTheme.value.colorSuccess,
  '--color-warning': consoleTheme.value.colorWarning,
  '--color-error': consoleTheme.value.colorError,
  '--color-system': consoleTheme.value.colorSystem,
  '--color-time': consoleTheme.value.colorTime,
  '--color-source': consoleTheme.value.colorSource,
}));

// 保存主题到本地
const saveTheme = () => {
  const overrides = Object.fromEntries(Object.entries(consoleTheme.value).filter(
    ([key, value]) => value !== defaultTheme[key as keyof typeof defaultTheme],
  ));
  localStorage.setItem('yeli_console_theme', JSON.stringify(overrides));
};

// 恢复默认主题
const resetTheme = () => {
  consoleTheme.value = { ...defaultTheme };
  saveTheme();
};

// 监听主题变化，随时保存
watch(consoleTheme, saveTheme, { deep: true });

// ==========================================
// 🌟 2. 滚动与初始化逻辑
// ==========================================
watch(logs, () => {
  if (isAutoScroll.value) {
    nextTick(() => {
      if (terminalRef.value) {
        terminalRef.value.scrollTop = terminalRef.value.scrollHeight;
      }
    });
  }
}, { deep: true });

// 🌟 新增：切换过滤器的函数
const toggleFilter = (level: string) => {
  const index = activeFilters.value.indexOf(level);
  if (index > -1) {
    // 如果已经在里面，就删掉（隐藏）
    if (activeFilters.value.length > 1) { // 至少保留一个，防止全空
      activeFilters.value.splice(index, 1);
    }
  } else {
    // 如果不在，就加上（显示）
    activeFilters.value.push(level);
  }
};

// 🌟 关键：计算过滤后的日志列表
const filteredLogs = computed(() => {
  return logs.value.filter(log => activeFilters.value.includes(log.level));
});

onMounted(async () => {
  // 加载本地保存的主题
  const savedTheme = localStorage.getItem('yeli_console_theme');
  if (savedTheme) {
    try { consoleTheme.value = { ...defaultTheme, ...JSON.parse(savedTheme) }; } catch (e) { console.warn('[console] yeli_console_theme 里的 JSON 已损坏，本次回落到默认主题:', e); }
  }

  themeObserver = new MutationObserver(() => {
    const previous = defaultTheme;
    defaultTheme = readDefaultTheme();
    for (const key of Object.keys(defaultTheme) as (keyof typeof defaultTheme)[]) {
      if (consoleTheme.value[key] === previous[key]) {
        Object.assign(consoleTheme.value, { [key]: defaultTheme[key] });
      }
    }
  });
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'data-theme'] });

  await initConsoleListener();
  if (logs.value.length === 0) {
    addLog('system', 'System', '夜璃 Developer Console Initialized.');
    addLog('info', 'System', 'Waiting for incoming data streams...');
  }
});

onUnmounted(() => {
  // R5.2.3: 窗口卸载时清理事件监听
  themeObserver?.disconnect()
  destroyConsoleListener()
})
</script>

<template>
  <div class="console-container" :style="themeVars">
    <header class="console-header">
      <div class="header-left">
        <h2 class="title">夜璃 Console</h2>
        <div class="filter-chips">
          <button 
            v-for="level in allLevels" 
            :key="level"
            :class="['chip', `chip-${level}`, { 'inactive': !activeFilters.includes(level) }]"
            @click="toggleFilter(level)"
                >
            {{ level.toUpperCase() }}
          </button>
        </div>
      </div>
      <div class="header-right">
        <button class="action-btn config-btn" @click="isSettingsOpen = !isSettingsOpen" :class="{ 'active': isSettingsOpen }">
          <span class="icon-wrap" v-html="'⚙️'"></span> CONFIG
        </button>
        <label class="auto-scroll-toggle">
          <input type="checkbox" v-model="isAutoScroll">
          <span>Auto Scroll</span>
        </label>
        <button class="action-btn clear-btn" @click="clearLogs">CLEAR [ x ]</button>
      </div>
    </header>

    <!-- 配置存储降级提示（ConfigManager 初始化失败时全局 banner） -->
    <!-- 冗余挂载：本窗口暂无 config IPC 调用（grep 无 useRustConfig/configGet/configSet），保留防未来加 config 调用忘挂 -->
    <ConfigDegradedBanner :top="48" />

      <main class="terminal-body" ref="terminalRef">
        <div v-for="log in filteredLogs" :key="log.id" :class="['log-row', `level-${log.level}`]">
          <span class="log-time">[{{ log.time }}]</span>
          <span class="log-source">&lt;{{ log.source }}&gt;</span>
          <span class="log-message">{{ log.message }}</span>
        </div>
      </main>

    <transition name="fade-slide">
      <div v-if="isSettingsOpen" class="settings-drawer">
        <div class="drawer-header">
          <h3>UI Preferences</h3>
          <button class="close-btn" @click="isSettingsOpen = false">×</button>
        </div>
        
        <div class="drawer-content">
          <div class="setting-item">
            <label>字体族 (Font Family)</label>
            <input type="text" v-model="consoleTheme.fontFamily" class="theme-input">
          </div>
          <div class="setting-item">
            <label>文字大小 (Size: {{ consoleTheme.fontSize }}px)</label>
            <input type="range" v-model="consoleTheme.fontSize" min="10" max="24" class="theme-slider">
          </div>
          <div class="setting-item">
            <label>行间距 (Line Height: {{ consoleTheme.lineHeight }})</label>
            <input type="range" v-model="consoleTheme.lineHeight" min="1.0" max="2.5" step="0.1" class="theme-slider">
          </div>
          
          <div class="divider"></div>
          <h4>🎨 颜色映射器 (Color Mapping)</h4>
          
          <div class="color-grid">
            <div class="color-item"><input type="color" v-model="consoleTheme.bgColor"><label>背景色</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorTime"><label>时间戳</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorSource"><label>来源标签</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorInfo"><label>Info (信息)</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorSuccess"><label>Success (成功)</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorWarning"><label>Warning (警告)</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorError"><label>Error (错误)</label></div>
            <div class="color-item"><input type="color" v-model="consoleTheme.colorSystem"><label>System (系统)</label></div>
          </div>

          <button class="reset-btn" @click="resetTheme">恢复默认主题</button>
        </div>
      </div>
    </transition>
  </div>
</template>

<style scoped>
/* 🌟 应用全局 CSS 变量 */
.console-container {
  width: 100vw;
  height: 100vh;
  display: flex;
  flex-direction: column;
  background-color: var(--console-bg);
  color: var(--color-success);
  font-family: var(--console-font);
  overflow: hidden;
  position: relative;
  transition: background-color 0.3s;
}

.console-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px 16px;
  background: var(--surface-1);
  border-bottom: 0.5px solid var(--border-default);
  backdrop-filter: blur(4px);
  z-index: 10;
}

.header-left { display: flex; align-items: center; gap: 10px; }

.title { margin: 0; font-size: 12px; font-weight: bold; letter-spacing: 1px; color: var(--text-primary); font-family: sans-serif;}

.header-right { display: flex; align-items: center; gap: 12px; }

.auto-scroll-toggle { font-size: 12px; color: var(--text-tertiary); display: flex; align-items: center; gap: 6px; cursor: pointer; font-family: sans-serif;}
.auto-scroll-toggle input { cursor: pointer; }

.action-btn {
  background: transparent;
  border: 0.5px solid var(--border-strong);
  color: var(--text-secondary);
  font-family: sans-serif;
  font-size: 11px;
  padding: 4px 10px;
  cursor: pointer;
  border-radius: 8px;
  transition: all 0.2s;
  display: flex;
  align-items: center;
  gap: 4px;
}
.action-btn:hover { background: var(--btn-glass-hover); color: var(--text-primary); }
.config-btn.active { background: rgba(124,58,237,0.15); border-color: var(--interactive-primary); color: var(--interactive-primary); }
.clear-btn:hover { background: rgba(239,68,68,0.15); border-color: var(--status-danger); color: var(--status-danger); }

/* 🌟 动态字体排版 */
.terminal-body {
  flex: 1;
  padding: 12px 16px;
  overflow-y: auto;
  font-size: var(--console-size);
  line-height: var(--console-line);

  /* 🌟 新增这两行，强行开启这段区域的文本复制权限！ */
  user-select: text;
  -webkit-user-select: text;
}
.terminal-body::-webkit-scrollbar { width: 8px; }
.terminal-body::-webkit-scrollbar-thumb { background: var(--surface-2); border-radius: 8px; }

.log-row { display: flex; align-items: flex-start; gap: 10px; word-break: break-all; margin-bottom: 4px; }
.log-row:hover { background-color: rgba(255, 255, 255, 0.05); }

/* 🌟 动态颜色注入 */
.log-time { color: var(--color-time); flex-shrink: 0; }
.log-source { color: var(--color-source); flex-shrink: 0; font-weight: bold; }
.log-message { flex: 1; white-space: pre-wrap; }

.level-info .log-message { color: var(--color-info); }
.level-success .log-message { color: var(--color-success); }
.level-warning .log-message { color: var(--color-warning); }
.level-error .log-message { color: var(--color-error); font-weight: bold; }
.level-system .log-message { color: var(--color-system); font-style: italic; }

/* =======================================
   🌟 悬浮设置面板样式
   ======================================= */
.settings-drawer {
  position: absolute; top: 45px; right: 16px;
  width: 320px; max-height: calc(100vh - 80px); overflow-y: auto;
  background: var(--surface-3);
  border: 0.5px solid var(--border-default);
  border-radius: 14px;
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.8);
  backdrop-filter: blur(10px);
  display: flex; flex-direction: column;
  font-family: sans-serif;
  z-index: 100;
}

.drawer-header {
  display: flex; justify-content: space-between; align-items: center;
  padding: 12px 16px;
  border-bottom: 0.5px solid var(--border-subtle);
}
.drawer-header h3 { margin: 0; font-size: 12px; color: var(--text-primary); }
.close-btn { background: none; border: none; color: var(--text-tertiary); font-size: 13px; cursor: pointer; }
.close-btn:hover { color: var(--text-primary); }

.drawer-content { padding: 16px; display: flex; flex-direction: column; gap: 16px; }

.setting-item { display: flex; flex-direction: column; gap: 8px; }
.setting-item label { font-size: 12px; color: var(--text-tertiary); }
.theme-input {
  background: var(--input-bg); border: 0.5px solid var(--border-default);
  color: var(--text-primary); padding: 6px 10px; border-radius: 8px; outline: none; font-family: monospace; font-size: 12px;
}
.theme-slider { width: 100%; }

.divider { height: 0.5px; background: rgba(255, 255, 255, 0.05); margin: 4px 0; }
.drawer-content h4 { margin: 0; font-size: 13px; color: var(--text-primary); }

.color-grid { display: grid; grid-template-columns: repeat(2, 1fr); gap: 12px; }
.color-item { display: flex; align-items: center; gap: 8px; }
.color-item input[type="color"] {
  width: 24px; height: 24px; padding: 0; border: none; border-radius: 8px; cursor: pointer; background: none;
}
.color-item input[type="color"]::-webkit-color-swatch-wrapper { padding: 0; }
.color-item input[type="color"]::-webkit-color-swatch { border: 0.5px solid var(--border-strong); border-radius: 8px; }
.color-item label { font-size: 12px; color: var(--text-secondary); cursor: pointer; }

.reset-btn {
  margin-top: 8px; padding: 8px;
  background: var(--btn-glass-bg); border: 0.5px solid var(--border-default);
  color: var(--text-secondary); border-radius: 8px; cursor: pointer; font-size: 12px; transition: 0.2s;
}
.reset-btn:hover { background: var(--btn-glass-hover); color: var(--text-primary); }

/* 动画 */
.fade-slide-enter-active, .fade-slide-leave-active { transition: all 0.3s cubic-bezier(0.25, 0.8, 0.25, 1); }
.fade-slide-enter-from, .fade-slide-leave-to { opacity: 0; transform: translateY(-10px) scale(0.98); }

/* =======================================
   过滤器样式
   ======================================= */
.filter-chips {
  display: flex;
  gap: 6px;
  margin-left: 20px;
}

.chip {
  padding: 2px 8px;
  border-radius: 8px;
  font-size: 10px;
  font-weight: bold;
  cursor: pointer;
  border: 0.5px solid transparent;
  transition: all 0.2s;
  background: rgba(255, 255, 255, 0.05);
  color: var(--text-tertiary);
}

/* 激活状态使用主题色 */
.chip-info:not(.inactive)    { color: var(--color-info);    border-color: var(--color-info);    background: rgba(139, 233, 253, 0.1); }
.chip-success:not(.inactive) { color: var(--color-success); border-color: var(--color-success); background: rgba(80, 250, 123, 0.1); }
.chip-warning:not(.inactive) { color: var(--color-warning); border-color: var(--color-warning); background: rgba(241, 250, 140, 0.1); }
.chip-error:not(.inactive)   { color: var(--color-error);   border-color: var(--color-error);   background: rgba(255, 85, 85, 0.1); }
.chip-system:not(.inactive)  { color: var(--color-system);  border-color: var(--color-system);  background: rgba(189, 147, 249, 0.1); }

/* 未激活状态 */
.chip.inactive {
  opacity: 0.4;
  filter: grayscale(1);
}

.chip:hover {
  transform: translateY(-1px);
  filter: brightness(1.2);
}

/* Neutral chrome stays separate from user-configurable log colors. */
.console-container { color: var(--text-primary); border: 1px solid var(--border-default); box-sizing: border-box; border-radius: 8px; }
.console-header { flex-wrap: wrap; flex-shrink: 0; gap: 12px; padding: 12px 16px; background: var(--clr-surface-container-low); backdrop-filter: none; }
.header-left, .header-right { flex-wrap: wrap; gap: 8px; min-width: 0; }
.title { font-size: 13px; letter-spacing: 0; }
.filter-chips { flex-wrap: wrap; margin-left: 0; gap: 4px; }
.action-btn, .chip { min-height: 32px; padding: 4px 12px; font-size: 12px; }
.console-container .chip { background: var(--interactive-hover); color: var(--text-primary); border-color: var(--border-strong); }
.console-container .chip.inactive { opacity: 1; background: transparent; color: var(--text-secondary); border-color: var(--border-default); filter: none; }
.console-container .chip:hover { transform: none; filter: none; background: var(--interactive-hover); }
.config-btn.active { background: var(--interactive-primary); border-color: transparent; color: var(--text-on-accent); }
.clear-btn:hover { background: var(--clr-error-container); }
.auto-scroll-toggle, .setting-item label { color: var(--text-secondary); }
.auto-scroll-toggle input, .theme-slider { accent-color: var(--interactive-primary); }
.terminal-body { min-height: 0; }
.log-row:hover { background: var(--interactive-hover); }
.log-source { max-width: 30%; overflow-wrap: anywhere; flex-shrink: 1; }
.log-message { min-width: 0; overflow-wrap: anywhere; }
.settings-drawer { position: relative; top: auto; right: auto; align-self: flex-end; width: 320px; max-width: calc(100% - 32px); max-height: 65%; flex-shrink: 0; margin: 0 16px 16px; background: var(--clr-surface-container-lowest); border: 1px solid var(--border-default); border-radius: 8px; box-shadow: var(--shadow-md); backdrop-filter: none; }
.close-btn { width: 32px; height: 32px; }
.divider { background: var(--border-default); }
.color-item input[type="color"] { width: 32px; height: 32px; flex-shrink: 0; }
.console-container :is(button, input):focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
@media (prefers-reduced-motion: reduce) {
  .console-container, .action-btn, .chip, .fade-slide-enter-active, .fade-slide-leave-active { transition: none; }
}
</style>