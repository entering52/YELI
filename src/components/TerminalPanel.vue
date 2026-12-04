<script setup lang="ts">
// src/components/TerminalPanel.vue — PTY 终端面板（xterm.js 多会话）
// 职责: 会话 tab 管理（spawn/kill/切换）+ xterm 渲染 + 双向数据流
//   - 输出数据面: terminal://output 事件（按会话 id 过滤写入对应 term）
//   - 输入控制面: ptyWrite RPC；resize: FitAddon + ptyResize
//   - 迟到 attach: 切回 tab 时 ptyReadFrom 重放缓冲（cursor 增量）
// 权限: 本组件仅 agent-space / console-room 窗口挂载（ACL 对应放行）

import { Terminal, type ITheme } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import '@xterm/xterm/css/xterm.css'
import { ref, watch, onMounted, onBeforeUnmount, nextTick } from 'vue'
import {
  ptySpawn, ptyWrite, ptyResize, ptyKill, ptyList, ptyReadFrom,
  onTerminalOutput, onTerminalExit,
  type PtyInfoDto,
} from '@/api/pty'
import { useRustConfig } from '@/composables/useRustConfig'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'

interface TermSession {
  info: PtyInfoDto
  term: Terminal
  fit: FitAddon
  /** 已重放到的绝对游标（切回 tab 时增量重放；null = 尚未读过） */
  cursor: number | null
  /** 输出事件落盘标记：非激活 tab 的事件直接写 term（xterm 离屏仍保留行） */
}

const props = defineProps<{ pendingSessionId?: string }>()
const sessions = ref<TermSession[]>([])
const activeId = ref<string>('')
const attachError = ref('')
const containerRefs = ref<Record<string, HTMLElement>>({})
/** 事件登记器（R47）：挂载时逐条登记，卸载统一释放；竞态安全 */
const listeners = createUnlistenRegistry()
let resizeObserver: ResizeObserver | null = null
const bootError = ref('')
let themeObserver: MutationObserver | null = null

/** xterm paints outside CSS; resolve the shared palette for every session. */
function terminalTheme(): ITheme {
  const css = getComputedStyle(document.documentElement)
  const color = (name: string) => css.getPropertyValue(`--terminal-${name}`).trim()
  return {
    background: color('background'), foreground: color('foreground'),
    cursor: color('cursor'), cursorAccent: color('background'),
    selectionBackground: color('selection'),
    black: color('black'), red: color('red'), green: color('green'),
    yellow: color('yellow'), blue: color('blue'), magenta: color('magenta'),
    cyan: color('cyan'), white: color('white'),
    brightBlack: color('bright-black'), brightRed: color('bright-red'),
    brightGreen: color('bright-green'), brightYellow: color('bright-yellow'),
    brightBlue: color('bright-blue'), brightMagenta: color('bright-magenta'),
    brightCyan: color('bright-cyan'), brightWhite: color('bright-white'),
  }
}

/** 新建会话：cwd 缺省取工作区配置 */
async function createSession() {
  try {
    bootError.value = ''
    const cwd = (await useRustConfig().get<string>('workspacePath')) || undefined
    const info = await ptySpawn({ cwd: cwd || undefined, cols: 80, rows: 24 })
    const term = new Terminal({
      fontSize: 13,
      fontFamily: 'Consolas, "Courier New", monospace',
      cursorBlink: true,
      convertEol: false,
      scrollback: 5000,
      theme: terminalTheme(),
    })
    const fit = new FitAddon()
    term.loadAddon(fit)
    term.onData((data) => {
      ptyWrite(info.id, data).catch((e) => term.write(`\r\n[写入失败: ${String(e)}]`))
    })
    sessions.value.push({ info, term, fit, cursor: null })
    activeId.value = info.id
    await nextTick()
    mountActive()
    // QA 2026-08-23：PowerShell banner 可能数秒后才到，空白屏幕易被误判为终端卡死；
    // 直接写本地提示行（不进 PTY 缓冲，切 tab 重放不会重复）
    term.write('\x1b[90m—— PowerShell 会话已启动，输入命令后回车执行 ——\x1b[0m\r\n')
  } catch (e) {
    bootError.value = String(e)
  }
}

/** 激活会话：DOM 挂载 + fit + 重放缓冲（增量） */
async function mountActive() {
  const s = sessions.value.find((x) => x.info.id === activeId.value)
  const el = containerRefs.value[activeId.value]
  if (!s || !el) return
  if (s.term.element !== el || !s.term.element) {
    // xterm.open 幂等性差：已 open 到别处（tab 切换 DOM 重建）→ 重建实例代价高，
    // 实际方案：容器 v-show 切换（不销毁 DOM），此处仅首次 open
    if (!s.term.element) s.term.open(el)
  }
  s.fit.fit()
  ptyResize(s.info.id, s.term.cols, s.term.rows).catch((e) => { console.warn('[terminal] ptyResize 失败，PTY 尺寸与前端不一致（换行/光标列会错）:', e); })
  s.term.focus()
  // 迟到重放：上次读点之后的缓冲
  try {
    const r = await ptyReadFrom(s.info.id, s.cursor ?? undefined)
    if (r.cursor > (s.cursor ?? 0)) {
      s.term.write(r.data)
      s.cursor = r.cursor
    }
  } catch {
    /* 会话刚退出等情况——忽略 */
  }
}

function switchSession(id: string) {
  activeId.value = id
  nextTick(() => mountActive())
}

async function closeSession(id: string) {
  const idx = sessions.value.findIndex((x) => x.info.id === id)
  if (idx < 0) return
  const s = sessions.value[idx]
  await ptyKill(id).catch((e) => { console.error('[terminal] ptyKill 失败，子进程可能还活着（会话已从界面移除 ⇒ 泄漏进程）:', e); })
  s.term.dispose()
  sessions.value.splice(idx, 1)
  if (activeId.value === id) {
    activeId.value = sessions.value[0]?.info.id ?? ''
    if (activeId.value) nextTick(() => mountActive())
  }
}

function setContainerRef(id: string, el: unknown) {
  if (el) containerRefs.value[id] = el as HTMLElement
}

/** 启动时恢复既有会话（窗口隐藏复用后重开 / 前端刷新但后端会话仍在） */
async function restoreSessions() {
  const list = await ptyList().catch(() => [] as PtyInfoDto[])
  // pendingSessionId 来自 openNative：必须精确选中新 PTY，不能靠随机 ptyList 顺序兜底。
  const preferred = props.pendingSessionId ? list.find(x => x.id === props.pendingSessionId) : undefined
  const ordered = preferred
    ? [preferred, ...list.filter(x => x.id !== preferred.id).slice(0, 4)]
    : list.slice(0, 5)
  attachError.value = props.pendingSessionId && !preferred
    ? '未找到刚打开的终端会话（可能已退出）；请从上方标签选择会话。'
    : ''
  for (const info of ordered) {
    if (sessions.value.some(x => x.info.id === info.id)) continue
    const term = new Terminal({
      fontSize: 13,
      fontFamily: 'Consolas, "Courier New", monospace',
      cursorBlink: info.running,
      scrollback: 5000,
      theme: terminalTheme(),
    })
    const fit = new FitAddon()
    term.loadAddon(fit)
    term.onData((data) => {
      if (info.running) ptyWrite(info.id, data).catch((e) => { console.error('[terminal] ptyWrite 失败，用户键入的字符丢了:', e); })
    })
    sessions.value.push({ info, term, fit, cursor: null })
  }
  if (preferred) {
    activeId.value = preferred.id
  } else if (props.pendingSessionId) {
    // 明确要附着的新会话不在列表里：不把别的终端冒充成它。
    activeId.value = ''
  } else {
    activeId.value = sessions.value[0]?.info.id ?? ''
  }
  if (activeId.value) {
    await nextTick()
    mountActive()
  }
}

watch(() => props.pendingSessionId, async (id) => {
  if (!id) return
  if (sessions.value.some(s => s.info.id === id)) {
    switchSession(id)
    return
  }
  await restoreSessions()
})

onMounted(async () => {
  themeObserver = new MutationObserver(() => {
    const theme = terminalTheme()
    for (const s of sessions.value) s.term.options.theme = theme
  })
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'data-theme'] })
  // 数据面订阅：按 id 分发（非激活会话也写入——xterm 离屏保留 scrollback）
  listeners.track(await onTerminalOutput((p) => {
    const s = sessions.value.find((x) => x.info.id === p.id)
    if (s) {
      s.term.write(p.data)
      s.cursor = (s.cursor ?? 0) + p.data.length
    }
  }))
  listeners.track(await onTerminalExit((p) => {
    const s = sessions.value.find((x) => x.info.id === p.id)
    if (s) {
      s.info.running = false
      s.info.exitCode = p.exitCode
      s.term.write(`\r\n\x1b[90m[进程已退出 exit=${p.exitCode ?? '?'}]\x1b[0m\r\n`)
    }
  }))
  await restoreSessions()
  if (!sessions.value.length && !props.pendingSessionId) await createSession()
  // 容器尺寸变化 → fit + resize 通知 PTY
  resizeObserver = new ResizeObserver(() => {
    const s = sessions.value.find((x) => x.info.id === activeId.value)
    if (s && s.term.element) {
      try {
        s.fit.fit()
        ptyResize(s.info.id, s.term.cols, s.term.rows).catch((e) => { console.warn('[terminal] 尺寸变化时 ptyResize 失败，重排后 PTY 仍是旧尺寸:', e); })
      } catch {
        /* fit 在 display:none 容器上会抛——忽略 */
      }
    }
  })
  const root = document.querySelector('.terminal-root')
  if (root) resizeObserver.observe(root)
})

onBeforeUnmount(() => {
  listeners.dispose()
  resizeObserver?.disconnect()
  themeObserver?.disconnect()
  for (const s of sessions.value) s.term.dispose()
  // 会话本体不 kill：后端保留（用户可在其它窗口/重开后回看）
})
</script>

<template>
  <div class="terminal-root" role="region" aria-label="终端会话">
    <div class="terminal-toolbar">
      <div class="session-tabs">
        <div
          v-for="s in sessions"
          :key="s.info.id"
          class="session-tab"
          :class="{ active: s.info.id === activeId }"
        >
          <button class="session-select" type="button" :aria-label="`${s.info.shell} 会话`" :aria-pressed="s.info.id === activeId" @click="switchSession(s.info.id)">
            <span class="dot" :class="s.info.running ? 'running' : 'exited'" :title="s.info.running ? '运行中' : '已退出'"></span>
            <span class="tab-label">{{ s.info.shell.split(/[\\/]/).pop() }}</span>
          </button>
          <button class="tab-close" title="关闭终端" aria-label="关闭终端" @click="closeSession(s.info.id)">×</button>
        </div>
      </div>
      <button type="button" class="new-session-btn" title="新建终端" aria-label="新建终端" @click="createSession">＋ 终端</button>
    </div>
    <div v-if="bootError" class="terminal-error">终端启动失败：{{ bootError }}</div>
    <div v-if="attachError" class="terminal-error">{{ attachError }}</div>
    <div class="terminal-body">
      <div
        v-for="s in sessions"
        v-show="s.info.id === activeId"
        :key="s.info.id"
        :ref="(el) => setContainerRef(s.info.id, el)"
        class="term-container"
      ></div>
      <div v-if="!sessions.length" class="terminal-empty">暂无终端会话</div>
    </div>
  </div>
</template>

<style scoped>
.terminal-root {
  height: 100%;
  min-height: 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  background: var(--terminal-background);
  color: var(--terminal-foreground);
  border: 1px solid var(--border-default);
  border-radius: 8px;
  overflow: hidden;
}
.terminal-toolbar {
  flex: 0 0 auto;
  min-height: 44px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  background: var(--clr-surface-container-low);
  border-bottom: 1px solid var(--border-default);
}
.session-tabs { display: flex; gap: 4px; min-width: 0; overflow-x: auto; scrollbar-width: thin; }
.session-tab {
  display: flex;
  align-items: center;
  flex-shrink: 0;
  gap: 2px;
  padding: 2px;
  border: 1px solid transparent;
  border-radius: 8px;
  background: transparent;
  color: var(--text-secondary);
  font-size: 12px;
}
.session-tab.active {
  background: var(--interactive-hover);
  border-color: var(--border-default);
  color: var(--text-primary);
}
.session-select {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  min-height: 32px;
  padding: 4px 8px;
  border: 0;
  background: transparent;
  color: inherit;
  font: inherit;
  cursor: pointer;
}
.tab-label { overflow: hidden; max-width: 180px; text-overflow: ellipsis; white-space: nowrap; }
.dot { width: 7px; height: 7px; flex: 0 0 7px; border-radius: 50%; }
.dot.running { background: var(--status-success); box-shadow: 0 0 0 3px color-mix(in srgb, var(--status-success) 15%, transparent); }
.dot.exited { background: var(--text-secondary); }
.tab-close {
  width: 28px;
  height: 28px;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--text-secondary);
  font-size: 13px;
  cursor: pointer;
}
.tab-close:hover, .new-session-btn:hover { background: var(--interactive-hover); color: var(--text-primary); }
.new-session-btn {
  min-height: 32px;
  flex: 0 0 auto;
  padding: 4px 10px;
  border: 1px solid var(--border-default);
  border-radius: 8px;
  background: var(--clr-surface-container-lowest);
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
}
.terminal-error { flex: 0 0 auto; padding: 8px 12px; color: var(--status-danger); font-size: 12px; overflow-wrap: anywhere; }
.terminal-body { flex: 1 1 auto; min-height: 0; position: relative; padding: 8px; background: var(--terminal-background); }
.term-container { height: 100%; min-height: 0; }
.term-container :deep(.xterm) { height: 100%; padding: 2px; }
.term-container :deep(.xterm-viewport) { overflow-y: auto !important; }
.terminal-empty { position: absolute; inset: 0; display: flex; align-items: center; justify-content: center; color: var(--text-secondary); font-size: 13px; }
.terminal-root button:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
@media (max-width: 520px) {
  .terminal-toolbar { align-items: stretch; flex-direction: column; }
  .new-session-btn { width: 100%; }
  .tab-label { max-width: 130px; }
}

</style>
