<script setup lang="ts">
// L6 表现层 — ask 结构化提问弹窗（2026-09-13，Claude Code AskUserQuestion 风格）
// 职责：Rust ask 工具 questions[] 参数经 tool://confirm-required 下发（payload.askForm，
//       已由 Rust ask_tools::parse_form 校验归一化）后，本组件渲染表单态：
//       顶部题 tab（☑/□）+ ✓ Submit →、Qn · 题干、❯ 选项列表、右侧预览面板、
//       Notes 备注；逐题作答后整卷答案经 SubmitToolConfirmation.answers 回传。
// 数据流：payload ToolConfirmRequiredPayload { toolCallId, name:'ask', askForm }
//       → 作答 → submitToolConfirmation(toolCallId, true, false, AskAnswers)
//       取消 → submitToolConfirmation(toolCallId, false)
// 分工：带 askForm 的载荷一律由本组件消费，ToolConfirmPopup 见 askForm 直接忽略
//       （题面唯一真相源在 Rust，前端两弹窗只按 payload 字段分流，不按工具名硬编码）。
// 多窗口：HubView/ChatView 各挂一份；任一窗口作答后 Rust 回播 tool://confirm-resolved，
//       其余窗口按 toolCallId 匹配关闭。Rust 侧表单态等待上限随 payload.timeoutSecs 下发（600s，ask_tools），
//       超时 fail-closed 按取消处理。订阅生命周期经 useTauriEvents 收口（2026-09-16，
//       X-1）：卸载先于 listen resolve 时迟到监听器立即释放，不再泄漏（R47）。
// 排队（2026-12-10）：与 ToolConfirmPopup 同一套 useConfirmQueue——并发表单按 toolCallId FIFO 排队，
//       队头变化才重置作答状态（后到的表单不再清掉正在填的那一份）。
import { ref, computed, watch, nextTick } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { EVENT, type ToolConfirmRequiredPayload, type ToolConfirmResolvedPayload } from '@/types/events'
import type { AskForm } from '@bindings/AskForm'
import type { AskQuestion } from '@bindings/AskQuestion'
import { submitToolConfirmation, type AskAnswers } from '@/api/tools'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { useConfirmQueue } from '@/composables/useConfirmQueue'
import { isPlainEscape, useEscapeKey } from '@/composables/useEscapeKey'
import ConfirmCountdown from '@/components/ConfirmCountdown.vue'

const { current: head, waitingCount, remaining, totalMs, enqueue, remove } = useConfirmQueue()
/** 当前作答的表单（队头）；其余在队列里等，但 Rust 侧已经在计时 */
const pending = computed<ToolConfirmRequiredPayload | null>(() => head.value?.payload ?? null)
const deciding = ref(false)
const cardRef = ref<HTMLElement | null>(null)

// ── 作答状态（reset 时按表单重建）──
const currentIndex = ref(0)
const cursor = ref(0)
const selections = ref<string[][]>([])
const notes = ref('')
const notesOpen = ref(false)

const form = computed<AskForm | null>(() => pending.value?.askForm ?? null)
const current = computed<AskQuestion | null>(() => form.value?.questions[currentIndex.value] ?? null)

/** 预览面板内容：光标所在选项的 preview，缺省退到 description */
const previewText = computed(() => {
  const opt = current.value?.options[cursor.value]
  return opt?.preview ?? opt?.description ?? ''
})

function isAnswered(i: number): boolean {
  return (selections.value[i]?.length ?? 0) > 0
}
function isSelected(optIndex: number): boolean {
  const label = current.value?.options[optIndex]?.label
  return label !== undefined && (selections.value[currentIndex.value] ?? []).includes(label)
}
const allAnswered = computed(
  () => !!form.value && form.value.questions.every((_, i) => isAnswered(i)),
)

function reset(f: AskForm): void {
  currentIndex.value = 0
  cursor.value = 0
  selections.value = f.questions.map(() => [])
  notes.value = ''
  notesOpen.value = false
  deciding.value = false
}

// ── 选择逻辑 ──
function pick(optIndex: number): void {
  const q = current.value
  if (!q) return
  const label = q.options[optIndex]?.label
  if (label === undefined) return
  cursor.value = optIndex
  const sel = selections.value[currentIndex.value] ?? []
  if (q.multiSelect) {
    selections.value[currentIndex.value] = sel.includes(label)
      ? sel.filter(l => l !== label)
      : [...sel, label]
    return
  }
  // 单选：选定即答，自动跳到下一道未答题（Claude Code 同款流转）
  selections.value[currentIndex.value] = [label]
  const next = form.value?.questions.findIndex((_, i) => i > currentIndex.value && !isAnswered(i)) ?? -1
  if (next >= 0) {
    currentIndex.value = next
    cursor.value = 0
  }
}

// ── 键盘导航（textarea 内按键只放行 Escape，其余 stop 冒泡，互不干扰）──
function onKeydown(e: KeyboardEvent): void {
  // 防重入：提交/取消的异步往返未返回前，连按 Enter / Escape 不得再发第二次回应；
  // 输入法合成态的按键属于候选词操作，不是表单操作
  if (deciding.value || e.isComposing || e.keyCode === 229) return
  const q = current.value
  if (!q) return
  switch (e.key) {
    case 'ArrowUp':
      cursor.value = (cursor.value - 1 + q.options.length) % q.options.length
      e.preventDefault()
      break
    case 'ArrowDown':
      cursor.value = (cursor.value + 1) % q.options.length
      e.preventDefault()
      break
    case 'ArrowLeft':
      if (form.value) {
        currentIndex.value = (currentIndex.value - 1 + form.value.questions.length) % form.value.questions.length
        cursor.value = 0
      }
      e.preventDefault()
      break
    case 'ArrowRight':
      if (form.value) {
        currentIndex.value = (currentIndex.value + 1) % form.value.questions.length
        cursor.value = 0
      }
      e.preventDefault()
      break
    case ' ':
    case 'Enter':
      // 全部作答完毕后 Enter = Submit（表单惯例）；否则确认当前选项
      if (allAnswered.value && e.key === 'Enter') {
        void submit()
      } else {
        pick(cursor.value)
      }
      e.preventDefault()
      break
    case 'n':
    case 'N':
      notesOpen.value = !notesOpen.value
      e.preventDefault()
      break
    case 'Escape':
      void cancel()
      e.preventDefault()
      e.stopPropagation()
      break
  }
}

/** 备注框：打字不驱动表单导航（stop 冒泡），但非合成态的 Escape 仍然是「取消」 */
function onNotesKeydown(e: KeyboardEvent): void {
  e.stopPropagation()
  if (!isPlainEscape(e) || deciding.value) return
  e.preventDefault()
  void cancel()
}

// ── 回应路径（与 ToolConfirmPopup 同一命令，answers 为本组件专属载荷）──
async function submit(): Promise<void> {
  const req = pending.value
  const f = form.value
  if (!req || !f || !allAnswered.value || deciding.value) return
  deciding.value = true
  const answers: AskAnswers = {
    answers: f.questions.map((q, i) => ({
      question: q.question,
      selected: selections.value[i] ?? [],
    })),
  }
  const trimmed = notes.value.trim()
  if (trimmed) answers.notes = trimmed
  try {
    await submitToolConfirmation(req.toolCallId, true, false, answers)
  } finally {
    deciding.value = false
    remove(req.toolCallId)
  }
}

async function cancel(): Promise<void> {
  const req = pending.value
  if (!req || deciding.value) return
  deciding.value = true
  try {
    await submitToolConfirmation(req.toolCallId, false)
  } finally {
    deciding.value = false
    remove(req.toolCallId)
  }
}

// ── 生命周期 ──
// 队头变化（首条到达 / 上一条应答或被 resolved 移除）才按新表单重建作答状态并聚焦；
// 排在后面的表单入队不触发这里，正在填的那一份不会被清空
watch(() => pending.value?.toolCallId, async id => {
  const f = pending.value?.askForm
  if (!id || !f) return
  reset(f)
  await nextTick()
  cardRef.value?.focus()
})

// 焦点离开卡片（点了遮罩）后的 Escape 由 window 级监听接住：语义同卡片内 Escape = 取消
useEscapeKey(() => pending.value !== null, () => { void cancel() })

// ── 生命周期（useTauriEvents：onMounted 注册 / onUnmounted 释放，竞态安全）──
useTauriEvents(() => [
  listen<ToolConfirmRequiredPayload>(EVENT.TOOL_CONFIRM_REQUIRED, e => {
    // 只消费表单态载荷（askForm 由 Rust 校验归一化后下发）；确认态归 ToolConfirmPopup
    const f = e.payload.askForm
    if (!f?.questions?.length) return
    enqueue(e.payload)
  }),
  // 跨窗口收尾：任一窗口作答或 Rust 侧超时后回播 resolved，按 toolCallId 从队列精确移除
  listen<ToolConfirmResolvedPayload>(EVENT.TOOL_CONFIRM_RESOLVED, e => {
    remove(e.payload.toolCallId)
  }),
])
</script>

<template>
  <Teleport to="body">
    <Transition name="ask-fade">
      <div v-if="pending && form && current" class="ask-backdrop" role="dialog" aria-modal="true" aria-label="提问">
        <div ref="cardRef" class="ask-card" tabindex="-1" @keydown="onKeydown">
          <!-- 队列徽标 + 倒计时（按 Rust 下发的 timeoutSecs，排队期间同样流逝） -->
          <div class="ask-meta">
            <span v-if="waitingCount > 0" class="ask-queue" role="status">还有 {{ waitingCount }} 个待确认</span>
            <ConfirmCountdown class="ask-countdown" :remaining-ms="remaining" :total-ms="totalMs" />
          </div>
          <!-- 顶部：上一题 ← · 题 tab（☑ 已答）· ✓ Submit → -->
          <div class="ask-topbar">
            <button
              class="ask-nav"
              :disabled="currentIndex === 0"
              title="上一题"
              @click="currentIndex--; cursor = 0"
            >←</button>
            <div class="ask-tabs">
              <button
                v-for="(q, i) in form.questions"
                :key="i"
                class="ask-tab"
                :class="{ active: i === currentIndex, done: isAnswered(i) }"
                @click="currentIndex = i; cursor = 0"
              >
                <span class="tab-check">{{ isAnswered(i) ? '☑' : '□' }}</span>
                {{ q.header }}
              </button>
            </div>
            <button class="ask-submit" :disabled="!allAnswered || deciding" @click="submit">
              ✓ Submit →
            </button>
          </div>

          <!-- 题干 -->
          <div class="ask-question">
            Q{{ currentIndex + 1 }} · {{ current.question }}
            <span v-if="current.multiSelect" class="multi-badge">多选</span>
          </div>

          <!-- 选项列表 + 右侧预览面板 -->
          <div class="ask-body" :class="{ 'no-preview': !previewText }">
            <div class="ask-options">
              <div
                v-for="(opt, i) in current.options"
                :key="i"
                class="ask-option"
                :class="{ cursor: i === cursor, selected: isSelected(i) }"
                @click="pick(i)"
                @mouseenter="cursor = i"
              >
                <span class="opt-cursor">{{ i === cursor ? '❯' : ' ' }}</span>
                <span v-if="current.multiSelect" class="opt-mark">{{ isSelected(i) ? '☑' : '□' }}</span>
                <span class="opt-index">{{ i + 1 }}.</span>
                <span class="opt-label">{{ opt.label }}</span>
                <span v-if="opt.description && !opt.preview" class="opt-desc">{{ opt.description }}</span>
              </div>
            </div>
            <div v-if="previewText" class="ask-preview">
              <pre>{{ previewText }}</pre>
              <div class="preview-underline"></div>
            </div>
          </div>

          <!-- 备注 -->
          <div class="ask-notes">
            <span v-if="!notesOpen" class="notes-hint">Notes: press <kbd>n</kbd> to add notes</span>
            <textarea
              v-else
              v-model="notes"
              rows="2"
              placeholder="补充说明（可选）…"
              @keydown="onNotesKeydown"
            ></textarea>
          </div>

          <!-- 底部：快捷键提示 + 取消 -->
          <div class="ask-footer">
            <span class="ask-keys">↑↓ 选择 · ←→ 切换题目 · Enter 确认 · n 备注 · Esc 取消</span>
            <button class="ask-cancel" :disabled="deciding" @click="cancel">取消</button>
          </div>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
/* ── Claude Code 终端风：自成一体的暗色卡片（与应用亮/暗主题无关，刻意为之——
     用户指定的目标样式即终端暗色 UI；调色板收敛在本组件作用域变量内）── */
.ask-backdrop {
  --ask-bg: #131318;
  --ask-surface: #1b1b22;
  --ask-border: #2e2e3a;
  --ask-text: #e8e8f0;
  --ask-dim: #8b8b9c;
  --ask-accent: #a78bfa;
  --ask-accent-bg: rgba(167, 139, 250, 0.16);
  --ask-gold: #d9a514;
  --ask-green: #4ade80;
  position: fixed;
  inset: 0;
  z-index: var(--z-alert);
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--overlay-bg);
  padding: var(--spacing-lg);
}

.ask-card {
  width: min(720px, 100%);
  max-height: 85vh;
  overflow-y: auto;
  padding: 14px 18px;
  background: var(--ask-bg);
  border: 1px solid var(--ask-border);
  border-radius: var(--radius-lg);
  box-shadow: 0 12px 40px rgba(0, 0, 0, 0.55);
  color: var(--ask-text);
  font-family: var(--font-mono);
  font-size: 13px;
  line-height: 1.55;
  outline: none;
}

.ask-meta {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-bottom: 10px;
}
.ask-queue {
  flex-shrink: 0;
  font-size: 11px;
  padding: 1px 8px;
  border-radius: var(--radius-full);
  color: var(--status-info);
  border: 1px solid color-mix(in srgb, var(--status-info) 40%, transparent);
}
.ask-meta .ask-countdown {
  flex: 1;
  margin: 0;
  /* 倒计时条的底色/文字沿用本卡片的终端调色板（比子组件根选择器更具体，覆盖其默认值）；
     进度色仍走语义 token（info / warning / danger） */
  --cd-track: var(--ask-border);
  --cd-text: var(--ask-dim);
}

/* ── 顶部条 ── */
.ask-topbar {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-bottom: 12px;
}
.ask-nav {
  background: none;
  border: none;
  color: var(--ask-dim);
  font: inherit;
  cursor: pointer;
  padding: 0 4px;
}
.ask-nav:disabled {
  opacity: 0.3;
  cursor: default;
}
.ask-tabs {
  display: flex;
  gap: 6px;
  flex: 1;
  flex-wrap: wrap;
}
.ask-tab {
  font: inherit;
  font-size: 12px;
  padding: 2px 10px;
  border-radius: 4px;
  border: 1px solid transparent;
  background: none;
  color: var(--ask-dim);
  cursor: pointer;
}
.ask-tab .tab-check {
  margin-right: 2px;
}
.ask-tab.active {
  background: var(--ask-accent-bg);
  color: var(--ask-accent);
  border-color: var(--ask-accent);
}
.ask-tab.done:not(.active) {
  color: var(--ask-text);
}
.ask-submit {
  font: inherit;
  font-size: 12px;
  font-weight: 600;
  background: none;
  border: none;
  color: var(--ask-green);
  cursor: pointer;
  padding: 2px 6px;
  white-space: nowrap;
}
.ask-submit:disabled {
  color: var(--ask-dim);
  opacity: 0.45;
  cursor: not-allowed;
}

/* ── 题干 ── */
.ask-question {
  font-size: 14px;
  font-weight: 600;
  margin-bottom: 12px;
}
.multi-badge {
  margin-left: 8px;
  font-size: 11px;
  font-weight: 400;
  color: var(--ask-gold);
  border: 1px solid var(--ask-gold);
  border-radius: 4px;
  padding: 0 6px;
}

/* ── 选项 + 预览 ── */
.ask-body {
  display: flex;
  gap: 18px;
  align-items: flex-start;
  margin-bottom: 12px;
}
.ask-body.no-preview {
  display: block;
}
.ask-options {
  flex: 1;
  min-width: 0;
}
.ask-option {
  display: flex;
  align-items: baseline;
  gap: 6px;
  padding: 2px 6px;
  border-radius: 4px;
  cursor: pointer;
  color: var(--ask-text);
}
.ask-option.cursor {
  color: var(--ask-accent);
}
.ask-option.selected .opt-label {
  color: var(--ask-accent);
  font-weight: 600;
}
.opt-cursor {
  width: 14px;
  flex-shrink: 0;
  color: var(--ask-accent);
}
.opt-mark {
  flex-shrink: 0;
}
.opt-index {
  color: var(--ask-dim);
  flex-shrink: 0;
}
.ask-option.cursor .opt-index {
  color: var(--ask-accent);
}
.opt-label {
  word-break: break-all;
}
.opt-desc {
  color: var(--ask-dim);
  font-size: 12px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ask-preview {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--ask-border);
  border-radius: 6px;
  padding: 10px 12px 0;
  background: var(--ask-surface);
}
.ask-preview pre {
  margin: 0 0 8px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.5;
  color: var(--ask-text);
  white-space: pre-wrap;
  word-break: break-all;
}
/* Claude Code 预览框底部金色分隔线 */
.preview-underline {
  height: 2px;
  margin: 0 -12px;
  background: var(--ask-gold);
  border-radius: 0 0 6px 6px;
}

/* ── 备注 ── */
.ask-notes {
  margin-bottom: 10px;
  min-height: 22px;
}
.notes-hint {
  color: var(--ask-dim);
  font-size: 12px;
}
.notes-hint kbd {
  border: 1px solid var(--ask-border);
  border-radius: 3px;
  padding: 0 4px;
  font: inherit;
}
.ask-notes textarea {
  width: 100%;
  box-sizing: border-box;
  background: var(--ask-surface);
  border: 1px solid var(--ask-border);
  border-radius: 6px;
  color: var(--ask-text);
  font: inherit;
  font-size: 12px;
  padding: 6px 8px;
  resize: vertical;
  outline: none;
}
.ask-notes textarea:focus {
  border-color: var(--ask-accent);
}

/* ── 底部 ── */
.ask-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.ask-keys {
  color: var(--ask-dim);
  font-size: 11px;
}
.ask-cancel {
  font: inherit;
  font-size: 12px;
  background: none;
  border: 1px solid var(--ask-border);
  border-radius: 4px;
  color: var(--ask-dim);
  cursor: pointer;
  padding: 2px 12px;
}
.ask-cancel:hover:not(:disabled) {
  color: var(--ask-text);
  border-color: var(--ask-dim);
}
.ask-cancel:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

/* ── 淡入淡出 ── */
.ask-fade-enter-active,
.ask-fade-leave-active {
  transition: opacity var(--duration-normal) var(--ease-out);
}
.ask-fade-enter-from,
.ask-fade-leave-to {
  opacity: 0;
}
</style>
