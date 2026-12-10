<script setup lang="ts">
// L6 表现层 — 工具确认弹窗（tool://confirm-required 的唯一前端消费者）
// 职责：Rust dispatch_tool 对 Confirm 级工具 emit tool://confirm-required（等待上限随 payload.timeoutSecs
//       下发，超时 fail-closed 拒绝）后，本组件自管理 listen 生命周期，呈现四选回应
//       （拒绝 / 允许一次 / 会话始终允许 / 始终允许此命令），后两个按 Rust 下发的
//       payload 字段决定是否渲染。
// 数据流：payload ToolConfirmRequiredPayload { toolCallId, name, args, riskTier,
//       sessionGrantable, canonicalCommand?, timeoutSecs }（camelCase）→ 回应路径唯一
//       submitToolConfirmation { type, toolCallId, approved, rememberCommand }（rpc_handler）
// 按钮可用性策略**全部由 Rust 决定，前端不复刻**：
//       sessionGrantable=false → 不渲染「会话始终允许」（ask/im_send/bash）；
//       canonicalCommand 缺失 → 不渲染「始终允许此命令」（仅 bash 命令白名单）。
// 多窗口：Tauri 每窗口独立 JS 上下文，HubView/ChatView 各挂一份，各自应答各自窗口的会话。
// 订阅生命周期经 useTauriEvents 收口（2026-09-16，X-1）：竞态安全，卸载先于 listen
// resolve 时迟到监听器立即释放，不再泄漏（R47）。
// 掩码纪律：args 仅展示摘要（截断带 … 标记），**永不回写**——回写只有 approved/remember 布尔量；
//       canonicalCommand 同样只读展示（Rust 是规范形唯一来源，前端不传也不复刻）。
// 排队（2026-12-10）：并发请求按 toolCallId FIFO 排队（useConfirmQueue），不再新到覆盖旧到；
//       倒计时按 payload.timeoutSecs（Rust 真实等待上限）从收到时刻起算，排队期间同样流逝。
import { computed, watch, nextTick, ref } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { EVENT, type ToolConfirmRequiredPayload, type ToolConfirmResolvedPayload } from '@/types/events'
import { grantToolApproval, submitToolConfirmation } from '@/api/tools'
import { useRustConfig } from '@/composables/useRustConfig'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { useConfirmQueue } from '@/composables/useConfirmQueue'
import { isPlainEscape, useEscapeKey } from '@/composables/useEscapeKey'
import ConfirmCountdown from '@/components/ConfirmCountdown.vue'

const { current, waitingCount, remaining, totalMs, enqueue, remove } = useConfirmQueue()
/** 当前展示的请求（队头）；其余在队列里等，但 Rust 侧已经在计时 */
const pending = computed<ToolConfirmRequiredPayload | null>(() => current.value?.payload ?? null)
const deciding = ref(false)

// ── 参数摘要（掩码纪律：只展示不回写）──
interface ArgPair {
  key: string
  value: string
}

function summarize(argsJson: string): ArgPair[] {
  try {
    const parsed: unknown = JSON.parse(argsJson)
    if (parsed !== null && typeof parsed === 'object') {
      return Object.entries(parsed as Record<string, unknown>).map(([key, val]) => {
        // 嵌套对象/数组 JSON.stringify 成可读串（String({..}) 只会得到 [object Object]）
        const raw =
          typeof val === 'object' && val !== null ? JSON.stringify(val) : String(val)
        return { key, value: raw.length > 80 ? `${raw.slice(0, 80)}…` : raw }
      })
    }
  } catch {
    // 非 JSON 串 → raw fallback
  }
  const raw = argsJson
  return [{ key: 'raw', value: raw.length > 120 ? `${raw.slice(0, 120)}…` : raw }]
}

const argPairs = computed(() => (pending.value ? summarize(pending.value.args) : []))

// 「始终允许此命令」按钮的可见性**完全由 Rust 决定**（payload 带 canonicalCommand 才渲染）：
// 不在前端硬编码 name === 'bash'——哪些工具可被记住是后端策略，前端复刻即第二真相源。
const canRememberCommand = computed(() => !!pending.value?.canonicalCommand)

// ── 键盘可达性 ──
// 本弹窗是**工具执行确认门**（决定外部/内置工具能否写文件、跑命令）。此前只有
// role=dialog + aria-modal，却既无聚焦也无按键处理 ⇒ 只用键盘或读屏的用户
// 完全无法回应，只能等 Rust 侧超时。同目录 AppConfirmDialog /
// AskQuestionPopup 早已实现该模式，此处对齐而非自造。
const cardRef = ref<HTMLElement | null>(null)

// 弹窗出现 / 队头切到下一条，都把焦点移进卡片：焦点环可见，且方向键/回车后续都在弹窗内发生
watch(() => pending.value?.toolCallId, async (id) => {
  if (!id) return
  await nextTick()
  cardRef.value?.focus()
})

function onKeydown(e: KeyboardEvent) {
  if (!pending.value || deciding.value) return
  // Escape = 拒绝，不是"关掉看看"。这是安全门，失败方向必须朝安全侧——
  // 与 Rust 侧超时 fail-closed 拒绝的语义逐字一致（不操作即拒绝）。
  // 有意**不**把 Enter 绑成「允许一次」：确认门不该离放行只差一次按键，
  // 且 Enter 落在哪个按钮取决于 Tab 顺序，等于把批准权交给焦点位置。
  if (isPlainEscape(e)) {
    e.preventDefault()
    e.stopPropagation()
    void respond(false)
  }
}

// 焦点离开卡片（点了遮罩）后的 Escape 由 window 级监听接住，语义同上；弹窗关闭 / 卸载即移除
useEscapeKey(() => pending.value !== null, () => {
  if (!deciding.value) void respond(false)
})

// ── 生命周期（useTauriEvents：onMounted 注册 / onUnmounted 释放，竞态安全）──
useTauriEvents(() => [
  listen<ToolConfirmRequiredPayload>(EVENT.TOOL_CONFIRM_REQUIRED, (e) => {
    // ask 表单态（2026-09-13）：payload 带 askForm 的结构化提问由 AskQuestionPopup
    // 渲染，本组件忽略——两弹窗只按 payload 字段分流，不按工具名硬编码
    if (e.payload.askForm?.questions?.length) return
    // 入队不覆盖：正在处理的请求保持在队头，同 id 重复广播不重复入队
    enqueue(e.payload)
  }),
  // 跨窗口收尾：confirm-required 广播到所有窗口（hub/chat-room 弹窗同时出现），
  // 任一窗口应答或 Rust 超时后回播 resolved——本窗口按 toolCallId 从队列里精确移除
  //（队头被移除就自动展示下一条；队中项被移除不影响当前弹窗）
  listen<ToolConfirmResolvedPayload>(EVENT.TOOL_CONFIRM_RESOLVED, (e) => {
    remove(e.payload.toolCallId)
  }),
])

// ── 回应路径 ──
async function respond(approved: boolean): Promise<void> {
  const req = pending.value
  if (!req) return
  deciding.value = true
  try {
    await submitToolConfirmation(req.toolCallId, approved)
  } finally {
    deciding.value = false
    remove(req.toolCallId)
  }
}

async function respondAlwaysAllow(): Promise<void> {
  const req = pending.value
  if (!req) return
  deciding.value = true
  try {
    // sessionId 必须等于 Rust dispatch 时的 request.session_id（镜像 useChatConfig.ts:42,100
    // 的 sessionId 同步逻辑：cfg.session.activeId || 'default'；标准单活跃会话流程下一致）。
    // 禁止在本组件内新建 useChatConfig()——Tauri 每窗口独立 JS 上下文，useChat() 内部自建
    // 实例，新建的是全新 ref（恒 'default'），会话切换后取不到真值；此处异步读配置。
    const sessionId =
      (await useRustConfig().get<string>('session.activeId')) ?? 'default'
    try {
      await grantToolApproval(sessionId, req.name)
    } catch (err) {
      // grant 写入失败（如 ConfigManager 降级）→ 降级为「允许一次」：仍放行本次，但后续
      // 同会话同工具不再跳过确认门（安全上无放宽，仅本次 UX 兜底）；记 warn 不静默吞
      console.warn('[ToolConfirmPopup] 会话 grant 写入失败，已降级为允许一次:', err)
    }
    await submitToolConfirmation(req.toolCallId, true)
  } finally {
    deciding.value = false
    remove(req.toolCallId)
  }
}

/**
 * 「始终允许此命令」（命令白名单，2026-09-12）：批准本次 + 让 Rust 把该命令的规范形
 * 写入 command_allowlist.txt。
 * 无需前端错误分支：落盘发生在 Rust 收到批准之后，且**写盘失败不回滚执行**
 * （只在 console-room 留 warn），所以这里的回应语义与「允许一次」相同。
 */
async function respondRememberCommand(): Promise<void> {
  const req = pending.value
  if (!req) return
  deciding.value = true
  try {
    await submitToolConfirmation(req.toolCallId, true, true)
  } finally {
    deciding.value = false
    remove(req.toolCallId)
  }
}
</script>

<template>
  <Teleport to="body">
    <Transition name="popup-fade">
      <div v-if="pending" class="confirm-backdrop" role="dialog" aria-modal="true" aria-label="工具确认">
        <div ref="cardRef" class="confirm-card" tabindex="-1" @keydown="onKeydown">
          <header class="confirm-header">
            <span class="confirm-title">工具确认</span>
            <span class="header-badges">
              <span v-if="waitingCount > 0" class="queue-badge" role="status">还有 {{ waitingCount }} 个待确认</span>
              <span class="risk-badge">{{ pending?.riskTier || 'confirm' }}</span>
            </span>
          </header>

          <ConfirmCountdown :remaining-ms="remaining" :total-ms="totalMs" />

          <p class="confirm-tool">
            <span class="tool-name">{{ pending?.name }}</span>
            <span class="tool-sub">请求执行</span>
          </p>

          <div class="args-box">
            <div v-for="pair in argPairs" :key="pair.key" class="arg-row">
              <span class="arg-key">{{ pair.key }}</span>
              <span class="arg-val">{{ pair.value }}</span>
            </div>
            <p v-if="argPairs.length === 0" class="args-empty">（无参数）</p>
          </div>

          <!-- 「始终允许此命令」将要写入白名单的原文（Rust 规范形，只读展示）——
               点击前让用户看清被持久化的到底是哪条命令 -->
          <div v-if="canRememberCommand" class="remember-box">
            <span class="remember-label">将要记住的命令</span>
            <code class="remember-cmd">{{ pending?.canonicalCommand }}</code>
            <span class="remember-hint">写入 command_allowlist.txt 后，同名命令不再询问</span>
          </div>

          <p class="confirm-hint">⚠️ 此操作需要你的确认</p>

          <footer class="confirm-actions">
            <button class="btn btn-danger" :disabled="deciding" @click="respond(false)">拒绝</button>
            <button class="btn btn-primary" :disabled="deciding" @click="respond(true)">允许一次</button>
            <!-- 「会话始终允许」的可用性由 Rust 下发（payload.sessionGrantable）：
                 ask/im_send（无条件确认门）与 bash（会话级 grant 语义过宽，改用逐条命令白名单）
                 均为 false。**前端不得按工具名硬编码**——策略唯一真相源在 Rust。 -->
            <button v-if="pending?.sessionGrantable" class="btn btn-plain" :disabled="deciding" @click="respondAlwaysAllow">会话始终允许</button>
            <!-- 命令白名单：可见性由 payload 的 canonicalCommand 决定（后端策略，前端不复刻） -->
            <button v-if="canRememberCommand" class="btn btn-plain" :disabled="deciding" @click="respondRememberCommand">始终允许此命令</button>
          </footer>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
/* ── 全屏遮罩（半透明）+ 居中毛玻璃卡片 ── */
.confirm-backdrop {
  position: fixed;
  inset: 0;
  z-index: var(--z-alert);
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--overlay-bg);
  padding: var(--spacing-lg);
}

.confirm-card {
  width: min(440px, 100%);
  max-height: 85vh;
  overflow-y: auto;
  padding: var(--spacing-lg);
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: var(--glass-border);
  border-radius: var(--radius-2xl);
  box-shadow:
    inset 0 0 0 0.5px var(--glass-rim-light),
    var(--glass-shadow);
  color: var(--text-primary);
  font-family: var(--font-family-primary);
}

.confirm-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--spacing-sm);
  margin-bottom: var(--spacing-md);
}
.confirm-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
  letter-spacing: -0.01em;
}

.risk-badge {
  font-size: 11px;
  font-weight: 600;
  padding: 2px 10px;
  border-radius: var(--radius-full);
  color: var(--status-warning);
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.header-badges {
  display: flex;
  align-items: center;
  gap: 6px;
}
.queue-badge {
  font-size: 11px;
  font-weight: 600;
  padding: 2px 8px;
  border-radius: var(--radius-full);
  color: var(--status-info);
  background: color-mix(in srgb, var(--status-info) 14%, transparent);
  white-space: nowrap;
}

.confirm-tool {
  margin: 0 0 var(--spacing-sm);
  font-size: 13px;
  color: var(--text-secondary);
}
.tool-name {
  font-weight: 600;
  color: var(--text-primary);
}
.tool-sub {
  color: var(--text-secondary);
}

/* ── 参数摘要区 ── */
.args-box {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 10px 12px;
  margin: 0 0 var(--spacing-md);
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  max-height: 180px;
  overflow-y: auto;
}
.arg-row {
  display: flex;
  gap: var(--spacing-sm);
  font-family: var(--font-mono);
  font-size: 11px;
  line-height: 1.5;
}
.arg-key {
  color: var(--text-tertiary);
  flex-shrink: 0;
  min-width: 64px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.arg-val {
  color: var(--text-primary);
  word-break: break-all;
  white-space: pre-wrap;
}
.args-empty {
  margin: 0;
  font-size: 11px;
  color: var(--text-tertiary);
}

/* ── 将要记住的命令（命令白名单）── */
.remember-box {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 10px 12px;
  margin: 0 0 var(--spacing-md);
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-strong);
  border-radius: var(--radius-lg);
}
.remember-label {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary);
}
.remember-cmd {
  font-family: var(--font-mono);
  font-size: 11px;
  line-height: 1.5;
  color: var(--text-primary);
  word-break: break-all;
  white-space: pre-wrap;
}
.remember-hint {
  font-size: 11px;
  color: var(--text-tertiary);
}

.confirm-hint {
  margin: 0 0 var(--spacing-md);
  font-size: 12px;
  color: var(--status-warning);
}

/* ── 四态按钮（全走语义 Token，禁硬编码色）；窄卡片下允许换行 ── */
.confirm-actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  align-items: center;
  gap: var(--spacing-sm);
  row-gap: 6px;
}
.btn {
  padding: 7px 16px;
  border-radius: var(--radius-md);
  border: 0.5px solid transparent;
  font-size: 12px;
  font-weight: 600;
  font-family: inherit;
  cursor: pointer;
  transition:
    background var(--duration-fast) var(--ease-out),
    border-color var(--duration-fast) var(--ease-out),
    opacity var(--duration-fast) var(--ease-out);
}
.btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}
.btn-danger {
  border-color: var(--status-danger);
  color: var(--status-danger);
  background: transparent;
}
.btn-danger:hover:not(:disabled) {
  background: var(--clr-error-container);
  border-color: var(--status-danger);
}
.btn-primary {
  background: var(--clr-primary);
  color: var(--clr-on-primary);
}
.btn-primary:hover:not(:disabled) {
  filter: brightness(1.08);
}
.btn-plain {
  background: var(--btn-glass-bg);
  border-color: var(--border-strong);
  color: var(--text-primary);
}
.btn-plain:hover:not(:disabled) {
  background: var(--btn-glass-hover);
  border-color: var(--border-focus);
}

/* ── 淡入淡出 ── */
.popup-fade-enter-active,
.popup-fade-leave-active {
  transition: opacity var(--duration-normal) var(--ease-out);
}
.popup-fade-enter-from,
.popup-fade-leave-to {
  opacity: 0;
}
</style>
