<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'
import type { A2aStatusPayload } from '@/types/events'
import {
  a2aGetConfig,
  a2aSetEnabled,
  a2aSetPort,
  a2aSetToken,
  a2aSetBind,
  a2aSetMaxCalls,
} from '@/api/a2a'
import type { A2aConfig } from '@bindings/A2aConfig'
import { useSettingsHydration } from '@/composables/useSettingsHydration'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'

const enabled = ref(false)
const running = ref(false)
const port = ref('')
const cardUrl = ref('')
const errorMsg = ref('')
/** 令牌是否已设置。★ 后端不回传令牌值，所以这里是「已设置 / 未设置」而非回填 */
const tokenSet = ref(false)
/** 待保存的令牌（写入后清空——它读不回来，留着显示反而像泄露） */
const tokenDraft = ref('')
/** 初值对齐后端默认（DEFAULT_BIND = loopback，2026-11-02 加固）；真实值由 applyConfig 回读 */
const bind = ref<'lan' | 'loopback'>('loopback')
/** 实际绑定地址与可达性说明，一律由后端给出：前端不得再自己拼 localhost */
const listensOn = ref('')
const listenNote = ref('')
const maxCalls = ref(0)
/** 开关切换进行中（防止连点 + 端口输入框在启停窗口期误提交） */
const toggling = ref(false)
const savingPort = ref(false)
const savingToken = ref(false)
const savedFlash = ref(false)
let savedTimer: ReturnType<typeof setTimeout> | null = null
const listeners = createUnlistenRegistry()
// 水合期：初始快照读回前开关不播过渡动画（enabled 初值 false，服务已启用时不会从关滑向开）
const { hydrating, hydrate } = useSettingsHydration()

/** 未设置令牌时禁止启用：判据在后端 `preflight`，这里只负责让按钮别误导人 */
const canEnable = computed(() => enabled.value || tokenSet.value)

/** 应用后端返回的快照（command 返回值 / 事件回读二合一入口） */
function applyConfig(cfg: A2aConfig) {
  enabled.value = cfg.enabled
  running.value = cfg.running
  port.value = String(cfg.port)
  cardUrl.value = cfg.cardUrl
  tokenSet.value = cfg.tokenSet
  bind.value = cfg.bind === 'loopback' ? 'loopback' : 'lan'
  listensOn.value = cfg.listensOn
  listenNote.value = cfg.listenNote
  // maxCallsPerDay 因 i64 被 ts-rs 映射成 bigint；Number() 对这个量级完全安全
  maxCalls.value = Number(cfg.maxCallsPerDay)
}

/** 回读权威快照（启停、异常退出后都用它，避免前端凭事件 payload 猜测状态） */
async function refresh() {
  try {
    applyConfig(await a2aGetConfig())
  } catch (e) {
    console.error('[a2a] 读取配置失败:', e)
    errorMsg.value = '读取配置失败，请检查后端服务'
  }
}

function flashSaved() {
  if (savedTimer) clearTimeout(savedTimer)
  savedFlash.value = false
  savedFlash.value = true
  savedTimer = setTimeout(() => { savedFlash.value = false }, 1500)
}

onMounted(async () => {
  // 1. 注册状态事件（后端启停/异常退出广播）。
  //    ★ 这里只用来触发回读，不再自己拼 Agent Card 地址——旧实现写死
  //      `http://localhost:${port}`，而服务其实可能绑在 0.0.0.0 上。
  listeners.track(
    await listen<A2aStatusPayload>(EVENT.A2A_STATUS_CHANGED, (e) => {
      running.value = e.payload.running
      if (e.payload.error) errorMsg.value = e.payload.error
      else if (!e.payload.running) errorMsg.value = ''
      if (!e.payload.running) cardUrl.value = ''
      void refresh()
    })
  )

  // 2. 拉取初始快照（refresh 自带 try/catch，失败也算读完）
  await hydrate(refresh)
})

onUnmounted(() => {
  listeners.dispose()
  if (savedTimer) clearTimeout(savedTimer)
})

async function toggle() {
  if (toggling.value) return
  toggling.value = true
  errorMsg.value = ''
  const next = !enabled.value
  // 乐观更新：事件广播兜底回正
  enabled.value = next
  try {
    applyConfig(await a2aSetEnabled(next))
  } catch (e) {
    // 启动失败（含"未设置令牌"）：后端已回滚 enabled=false，回读快照回正 UI
    console.error('[a2a] 切换服务状态失败:', e)
    errorMsg.value = typeof e === 'string' ? e : '服务操作失败'
    await refresh()
  } finally {
    toggling.value = false
  }
}

async function savePort() {
  if (savingPort.value) return
  const p = Number.parseInt(port.value, 10)
  if (!Number.isInteger(p) || p < 1 || p > 65535) {
    errorMsg.value = '端口必须为 1-65535 的整数'
    return
  }
  errorMsg.value = ''
  savingPort.value = true
  try {
    applyConfig(await a2aSetPort(p))
    flashSaved()
  } catch (e) {
    // 端口失败：后端已回滚旧端口配置，回读回正
    errorMsg.value = typeof e === 'string' ? e : '端口设置失败'
    console.error('[a2a] 保存端口失败:', e)
    await refresh()
  } finally {
    savingPort.value = false
  }
}

/**
 * 保存令牌。长度校验**不在这里做**：判据（最短 16 字符）属于后端
 * `a2a::TOKEN_MIN_LEN` 的单一真相源，前端复制一份常量就是制造第二套口径。
 */
async function saveToken() {
  if (savingToken.value) return
  const value = tokenDraft.value.trim()
  if (!value) {
    errorMsg.value = '令牌不能为空；要撤销请点「清除令牌」'
    return
  }
  errorMsg.value = ''
  savingToken.value = true
  try {
    applyConfig(await a2aSetToken(value))
    tokenDraft.value = ''
    flashSaved()
  } catch (e) {
    errorMsg.value = typeof e === 'string' ? e : '令牌保存失败'
    console.error('[a2a] 保存令牌失败:', e)
  } finally {
    savingToken.value = false
  }
}

/** 清除令牌。正在运行的服务沿用启动时的旧令牌（后端会 warn），停用后再启用需重设 */
async function clearToken() {
  if (savingToken.value) return
  errorMsg.value = ''
  savingToken.value = true
  try {
    applyConfig(await a2aSetToken(''))
    tokenDraft.value = ''
  } catch (e) {
    errorMsg.value = typeof e === 'string' ? e : '令牌清除失败'
    console.error('[a2a] 清除令牌失败:', e)
  } finally {
    savingToken.value = false
  }
}

async function chooseBind(next: 'lan' | 'loopback') {
  if (next === bind.value) return
  const prev = bind.value
  bind.value = next
  errorMsg.value = ''
  try {
    applyConfig(await a2aSetBind(next))
    flashSaved()
  } catch (e) {
    errorMsg.value = typeof e === 'string' ? e : '监听模式设置失败'
    bind.value = prev
    await refresh()
  }
}

async function saveMaxCalls() {
  const n = Number.parseInt(String(maxCalls.value), 10)
  if (!Number.isInteger(n) || n < 0) {
    errorMsg.value = '每日调用上限需为不小于 0 的整数（0 = 禁止调用）'
    return
  }
  errorMsg.value = ''
  try {
    applyConfig(await a2aSetMaxCalls(n))
    flashSaved()
  } catch (e) {
    errorMsg.value = typeof e === 'string' ? e : '调用上限设置失败'
    await refresh()
  }
}

async function copyCardUrl() {
  if (!cardUrl.value) return
  try {
    await navigator.clipboard.writeText(cardUrl.value)
    flashSaved()
  } catch (e) {
    console.error('[a2a] 复制 Agent Card 地址失败:', e)
  }
}
</script>

<template>
  <div class="settings-page" :class="{ 'settings-hydrating': hydrating }">
    <SettingsPageHeader title="A2A 服务" desc="让其它 Agent 通过 Agent2Agent 协议调用夜璃。" />

    <div class="settings-card a2a-card" :class="{ 'is-off': !enabled }">
      <div class="a2a-card-head">
        <div class="a2a-channel-id">
          <span class="a2a-channel-name">Agent2Agent 协议服务端</span>
          <span
            class="a2a-status"
            :class="running ? 'connected' : enabled ? 'error' : 'disconnected'"
            :title="running ? '服务监听中' : enabled ? '已启用但未监听' : '服务未开启'"
          >
            <span class="status-dot" :class="running ? 'connected' : enabled ? 'error' : 'disconnected'"></span>
            {{ running ? '运行中' : enabled ? '未监听' : '未开启' }}
          </span>
        </div>
        <button
          class="a2a-toggle toggle-track"
          :class="{ on: enabled }"
          role="switch"
          :aria-checked="enabled"
          aria-label="A2A 服务开关"
          :disabled="toggling || !canEnable"
          :title="!canEnable ? '请先设置访问令牌' : enabled ? '点击停用' : '点击启用'"
          @click="toggle"
        >
          <span class="a2a-knob toggle-knob"></span>
        </button>
      </div>
      <p class="hint">把夜璃暴露为 A2A 协议的 Remote Agent，供其他 Agent 客户端对话调用（仅对话，不开放本地工具）</p>
      <p class="hint a2a-exposure" :class="{ wide: bind === 'lan' }">
        <span class="mono">{{ listensOn || '—' }}</span> · {{ listenNote }}
      </p>

      <div class="settings-fields">
        <!-- 访问令牌：只写不读（后端存 keyring，读不回显），所以未启用时也要能设 -->
        <div class="a2a-field">
          <label for="a2a-token">
            访问令牌
            <span class="a2a-field-hint">
              {{ tokenSet ? '已设置（出于安全不回显；重设即覆盖）' : '未设置 · 必须先设置才能启用' }}
            </span>
          </label>
          <div class="a2a-port-row">
            <input
              id="a2a-token"
              v-model="tokenDraft"
              class="a2a-input mono grow"
              type="password"
              autocomplete="new-password"
              spellcheck="false"
              :placeholder="tokenSet ? '输入新令牌以覆盖' : '至少 16 个字符，仅本机与其他设备约定'"
              :disabled="savingToken"
              @keyup.enter="saveToken"
            />
            <button class="a2a-apply-btn" :disabled="savingToken || !tokenDraft.trim()" @click="saveToken">
              {{ tokenSet ? '覆盖' : '保存' }}
            </button>
            <button v-if="tokenSet" class="a2a-apply-btn" :disabled="savingToken" @click="clearToken">
              清除
            </button>
          </div>
          <div class="a2a-card-url-hint">
            远端设备需在请求头带 <code class="mono">Authorization: Bearer &lt;令牌&gt;</code>。
            令牌存系统钥匙串，不写进配置文件。
          </div>
        </div>
      </div>

      <div v-if="enabled" class="settings-fields">
        <div class="a2a-field">
          <label>
            监听范围
            <span class="a2a-field-hint">运行中修改会自动重启服务</span>
          </label>
          <div class="a2a-radio-row">
            <label class="a2a-radio">
              <input type="radio" name="a2a-bind" :checked="bind === 'lan'" @change="chooseBind('lan')" />
              局域网（所有网卡）
            </label>
            <label class="a2a-radio">
              <input type="radio" name="a2a-bind" :checked="bind === 'loopback'" @change="chooseBind('loopback')" />
              仅本机（127.0.0.1）
            </label>
          </div>
        </div>

        <div class="a2a-field">
          <label for="a2a-port">
            监听端口
            <span class="a2a-field-hint">1-65535 · 修改后运行中的服务会自动重启</span>
          </label>
          <div class="a2a-port-row">
            <input
              id="a2a-port"
              v-model="port"
              class="a2a-input mono"
              type="number"
              min="1"
              max="65535"
              :disabled="savingPort"
              @keyup.enter="savePort"
              @change="savePort"
            />
            <button class="a2a-apply-btn" :disabled="savingPort" @click="savePort">应用</button>
          </div>
        </div>

        <div class="a2a-field">
          <label for="a2a-max-calls">
            每日调用上限
            <span class="a2a-field-hint">远端调用花的是你的 API 额度 · 0 = 暂停接受调用</span>
          </label>
          <div class="a2a-port-row">
            <input
              id="a2a-max-calls"
              v-model.number="maxCalls"
              class="a2a-input mono"
              type="number"
              min="0"
              step="10"
              @keyup.enter="saveMaxCalls"
            />
            <button class="a2a-apply-btn" @click="saveMaxCalls">应用</button>
          </div>
        </div>

        <div v-if="running && cardUrl" class="a2a-card-url">
          <div class="a2a-card-url-label">Agent Card 地址（本机）</div>
          <button class="a2a-card-url-value mono" :title="`点击复制：${cardUrl}`" @click="copyCardUrl">
            {{ cardUrl }}
          </button>
          <div class="a2a-card-url-hint">
            其他 Agent 通过该地址发现夜璃的能力（RFC 8615 well-known 位置）。
            {{ bind === 'lan' ? '其他设备请把 localhost 换成本机的局域网地址。' : '当前仅本机可达。' }}
          </div>
        </div>

        <p v-if="errorMsg" class="a2a-feedback error" role="alert">{{ errorMsg }}</p>
        <Transition name="save-fade">
          <p v-if="!errorMsg && savedFlash" class="a2a-feedback ok">已保存 / 已复制</p>
        </Transition>
      </div>
      <p v-else-if="errorMsg" class="a2a-feedback error settings-fields" role="alert">{{ errorMsg }}</p>
    </div>
  </div>
</template>

<style scoped>
.settings-card { background: var(--panel-bg); border-radius: var(--radius-md); padding: 12px 14px; margin-bottom: 12px; border: 0.5px solid var(--panel-border); transition: border-color var(--duration-fast) var(--ease-smooth), opacity var(--duration-normal) var(--ease-smooth); }
.a2a-card:hover { border-color: var(--border-strong); }
.a2a-card.is-off { opacity: 0.72; }

/* ── 卡片头：名称 + 状态 + 开关 ── */
.a2a-card-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.a2a-channel-id { display: flex; align-items: center; gap: 10px; min-width: 0; flex-wrap: wrap; }
.a2a-channel-name { font-size: 14px; font-weight: 600; color: var(--text-primary); }

.a2a-status {
  display: inline-flex; align-items: center; gap: 5px;
  font-size: 11px; color: var(--text-tertiary);
  background: var(--interactive-hover);
  padding: 2px 8px; border-radius: var(--radius-full);
  line-height: 16px;
}
.a2a-status.connected { color: var(--status-success); background: rgba(102, 187, 106, 0.10); }
.a2a-status.error { color: var(--status-danger); background: rgba(255, 180, 171, 0.10); }

.status-dot { width: 6px; height: 6px; border-radius: var(--radius-full); display: inline-block; flex-shrink: 0; }
.status-dot.connected { background: var(--status-success); }
.status-dot.disconnected { background: var(--status-info); }
.status-dot.error { background: var(--status-danger); animation: dot-breath 1.6s var(--ease-smooth) infinite; }
@keyframes dot-breath {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.3; }
}

/* ── 滑动开关外观由 SettingsView 非 scoped 块的 .toggle-track / .toggle-knob 统一提供
      （设置窗口内所有开关共用一套规格，此处只保留本页私有的等待光标） ── */
.a2a-toggle:disabled { cursor: not-allowed; opacity: 0.55; }

/* ── 可达性一行：绑址是安全事实，视觉上必须比 hint 更抢眼 ── */
.a2a-exposure { font-family: var(--font-mono); font-size: 11px; color: var(--text-tertiary); }
.a2a-exposure.wide { color: var(--status-danger); }
.a2a-exposure .mono { color: var(--text-secondary); }

/* ── 令牌 / 单选项 ── */
.a2a-input.grow { width: auto; flex: 1; min-width: 0; }
.a2a-port-row { align-items: center; }
.a2a-radio-row { display: flex; gap: 14px; flex-wrap: wrap; }
.a2a-radio { display: inline-flex; align-items: center; gap: 6px; font-size: 12px; color: var(--text-secondary); font-weight: 400; cursor: pointer; }
.a2a-radio input { accent-color: var(--border-focus); }
.a2a-card-url-hint code { padding: 0 3px; background: var(--interactive-hover); border-radius: var(--radius-sm); }

/* ── 字段 ── */
.settings-fields { margin-top: 10px; display: flex; flex-direction: column; gap: 10px; }
.a2a-field label { display: flex; align-items: baseline; gap: 6px; font-size: 11px; color: var(--text-tertiary); margin-bottom: 4px; font-weight: 600; letter-spacing: 0.02em; }
.a2a-field-hint { font-weight: 400; color: var(--text-tertiary); font-size: 10px; }
.a2a-port-row { display: flex; gap: 8px; }
.a2a-input {
  width: 120px; box-sizing: border-box;
  padding: 6px 10px; border: 0.5px solid var(--input-border); border-radius: var(--radius-sm);
  background: var(--input-bg); font-size: 13px; color: var(--input-text); font-family: inherit; outline: none;
  transition: border-color var(--duration-fast) var(--ease-smooth);
}
.a2a-input.mono { font-family: var(--font-mono); font-size: 12px; }
.a2a-input:focus { border-color: var(--border-focus); }
.a2a-input:disabled { opacity: 0.6; }

.a2a-apply-btn {
  height: 30px; padding: 0 14px;
  display: inline-flex; align-items: center; justify-content: center;
  background: var(--btn-glass-bg); border: 0.5px solid var(--border-default); border-radius: var(--radius-sm);
  color: var(--text-secondary); font-size: 11px; font-weight: 500; cursor: pointer; font-family: inherit;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.a2a-apply-btn:hover { background: var(--btn-glass-hover); color: var(--text-primary); }
.a2a-apply-btn:disabled { opacity: 0.35; cursor: default; }

.hint { font-size: 12px; color: var(--text-tertiary); margin: 4px 0 0; line-height: 1.5; }

/* ── Agent Card 地址展示 ── */
.a2a-card-url {
  display: flex; flex-direction: column; gap: 4px;
  background: var(--interactive-hover); border-radius: var(--radius-sm); padding: 8px 10px;
}
.a2a-card-url-label { font-size: 11px; font-weight: 600; color: var(--text-tertiary); }
.a2a-card-url-value {
  text-align: left; border: none; background: transparent; cursor: copy;
  font-size: 12px; color: var(--status-info); padding: 0;
  text-decoration: underline dotted; text-underline-offset: 3px;
}
.a2a-card-url-value:hover { color: var(--border-focus); }
.a2a-card-url-hint { font-size: 10px; color: var(--text-tertiary); }

/* ── 反馈 ── */
.a2a-feedback { margin: 0; font-size: 11px; }
.a2a-feedback.ok { color: var(--status-success); }
.a2a-feedback.error { color: var(--status-danger); }
.save-fade-enter-active, .save-fade-leave-active { transition: opacity var(--duration-normal) var(--ease-smooth); }
.save-fade-enter-from, .save-fade-leave-to { opacity: 0; }

/* ── 动效弱化（无障碍） ── */
@media (prefers-reduced-motion: reduce) {
  .status-dot.error { animation: none; }
}
</style>
