<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import type { IMChannelStatus, ImConfig } from '@/types/im'
import { imStop, imRestart, imRequestStatus, imLogin, imLoginPoll, imLoginInput, imLoginCancel, imPairingConfirm } from '@/api/im'
import { listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'
import QRCode from 'qrcode'
import { getErrorMessage } from '@/core/errors'
import { useSettingsHydration } from '@/composables/useSettingsHydration'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'

/**
 * 控制面调用（阶段四 Commit 3：强类型 RPC，取代 im://* 控制事件）的不等待结果调用：结果仍由 im://status-changed /
 * im://login* / im://pairing* 事件驱动界面；RPC 自身失败（如管理器尚未就绪）要留痕，不能吞掉。
 */
function fireIm(task: Promise<unknown>, what: string): void {
  task.catch((e) => console.error(`[im-settings] ${what} 调用失败:`, getErrorMessage(e)))
}

/**
 * 登录提示 → 可显示的图片 URL：Rust 侧 ImManager 不渲染二维码（无 QR 编码依赖），
 * promptUrl 是二维码内容串；已经是 data URL 的原样返回。
 */
async function promptToImageUrl(prompt: string): Promise<string> {
  if (prompt.startsWith('data:')) return prompt
  return QRCode.toDataURL(prompt, { width: 300, margin: 2, color: { dark: '#000000', light: '#ffffff' } })
}

const qqEnabled = ref(false)
const qqAppId = ref('')
const qqAppSecret = ref('')
const qqBotToken = ref('')
const qqSandbox = ref(false)
const qqOwnerOpenId = ref('')
const qqStatus = ref<IMChannelStatus>('disconnected')
const wechatEnabled = ref(false)
const wechatStatus = ref<IMChannelStatus>('disconnected')
const wechatOwnerIlinkUserId = ref('')
const qqAppSecretExists = ref(false)
const qqBotTokenExists = ref(false)
const plainTextReply = ref(true)
const listeners = createUnlistenRegistry()
// 水合期：配置读完前开关不播过渡动画（enabled / plainTextReply 的默认值与真实值相反时不会滑一下）
const { hydrating, hydrate } = useSettingsHydration()
const scanning = ref(false)
const qrcodeUrl = ref('')
const qrError = ref('')
const wechatLoggedIn = ref(false)
/** 登录时长展示（响应式会话：有效期由服务器判定，前端只展示已登录时长） */
const wechatLoginTime = ref(0)
const sessionNow = ref(Date.now())
/** 配对验证码输入（扫码后服务器要求验证时显示） */
const verifyNeeded = ref(false)
const verifyHint = ref('')
const verifyCode = ref('')
/** 保存反馈：qqSaved/wechatSaved 淡入后自动淡出 */
const qqSaved = ref(false)
const qqSaveError = ref('')
const wechatSaved = ref(false)

/** ── 主人配对（2026-11-02 IM 接入安全加固；单用户口径）──
 * 渠道尚未绑定 owner 时收到 IM 消息 → router 发 6 位配对码到该会话 →
 * IM_PAIRING_PENDING 唤起本卡片 → 主人在此输入码确认（显式放行）→
 * 确认通过即绑定 owner。配对码只确认"这就是主人本人"，不产生新用户。 */
const pairingChannel = ref('')
const pairingUserId = ref('')
const pairingExpiresAt = ref(0)
const pairingCodeInput = ref('')
const pairingError = ref('')
const pairingBusy = ref(false)
const pairingSaved = ref(false)

const CHANNEL_LABELS: Record<string, string> = {
  qq: 'QQ',
  wechat: '微信',
}
let savedFlashTimer: ReturnType<typeof setTimeout> | null = null
let pollTimer: ReturnType<typeof setInterval> | null = null
let qrTimeout: ReturnType<typeof setTimeout> | null = null
let sessionTimer: ReturnType<typeof setInterval> | null = null
let loginFeedbackTimer: ReturnType<typeof setTimeout> | null = null
const POLL_INTERVAL = 2000
/** 前端安全网兜底：真实过期由服务器状态（expired）+ adapter 自动换码驱动 */
const QR_TIMEOUT = 300000

const STATUS_LABELS: Record<IMChannelStatus, string> = {
  connected: '已连接',
  connecting: '连接中',
  reconnecting: '重连中',
  disconnected: '未连接',
  error: '异常',
}

function statusLabel(s: IMChannelStatus): string {
  return STATUS_LABELS[s] ?? s
}

/** 已登录时长（10s 走表驱动 computed） */
const wechatSessionLabel = computed(() => {
  if (!wechatLoginTime.value) return '已登录'
  return `已登录 ${formatDuration(sessionNow.value - wechatLoginTime.value)}`
})

function formatDuration(ms: number): string {
  if (ms < 0) ms = 0
  const hours = Math.floor(ms / 3600000)
  const minutes = Math.floor((ms % 3600000) / 60000)
  if (hours > 0) return `${hours} 小时 ${minutes} 分`
  if (minutes > 0) return `${minutes} 分`
  return '不到 1 分钟'
}

function startSessionTicker() {
  if (sessionTimer) { clearInterval(sessionTimer); sessionTimer = null }
  sessionTimer = setInterval(() => { sessionNow.value = Date.now() }, 10000)
}

function resetVerifyState() {
  verifyNeeded.value = false
  verifyHint.value = ''
  verifyCode.value = ''
}

function flashSaved(which: 'qq' | 'wechat') {
  if (savedFlashTimer) clearTimeout(savedFlashTimer)
  qqSaved.value = false
  wechatSaved.value = false
  if (which === 'qq') qqSaved.value = true
  else wechatSaved.value = true
  savedFlashTimer = setTimeout(() => {
    qqSaved.value = false
    wechatSaved.value = false
  }, 1500)
}

onMounted(async () => {
  // 1. 先注册事件监听器（onMounted 异步不阻塞挂载，但 listen 调用本身是同步注册）
  listeners.track(
    await listen<{ channel: string; status: IMChannelStatus }>(EVENT.IM_STATUS_CHANGED, (e) => {
      if (e.payload.channel === 'qq') qqStatus.value = e.payload.status
      if (e.payload.channel === 'wechat') {
        wechatStatus.value = e.payload.status
      }
    })
  )

  listeners.track(
    await listen<{ channel: string; promptUrl: string }>(EVENT.IM_LOGIN_PROMPT, async (e) => {
      if (e.payload.channel !== 'wechat') return
      if (loginFeedbackTimer) { clearTimeout(loginFeedbackTimer); loginFeedbackTimer = null }
      try {
        qrcodeUrl.value = await promptToImageUrl(e.payload.promptUrl)
      } catch (err) {
        qrError.value = `二维码图片生成失败: ${getErrorMessage(err)}`
        return
      }
      scanning.value = true
      qrError.value = ''
      resetVerifyState()
      startPolling()
    })
  )

  listeners.track(
    await listen<{ channel: string; confirmed: boolean; error?: string }>(EVENT.IM_LOGIN_RESULT, async (e) => {
      if (e.payload.channel !== 'wechat') return
      if (e.payload.confirmed) {
        if (!scanning.value) return
        stopPolling()
        scanning.value = false
        wechatLoggedIn.value = true
        qrError.value = ''
        resetVerifyState()
        // 扫码成功后 Rust 侧 poll_login 会自动 restart('wechat') 连上微信：开关与持久化配置同步置 true，
        // 否则界面开关仍为关、重启应用后微信不会自启动。
        if (!wechatEnabled.value) {
          wechatEnabled.value = true
          await useRustConfig()
            .set('im.wechat.enabled', true)
            .catch((err) => console.warn('[im] 自动开启微信开关持久化失败:', getErrorMessage(err)))
        }
        const cfg = await useRustConfig().getImConfig()
        wechatLoginTime.value = cfg.wechat.loginTime || Date.now()
        startSessionTicker()
      } else if (e.payload.error) {
        stopPolling()
        qrError.value = e.payload.error
        console.error('[im] wechat poll failed:', e.payload.error)
      }
    })
  )

  listeners.track(
    await listen<{ channel: string; error: string }>(EVENT.IM_LOGIN_FAIL, (e) => {
      if (e.payload.channel !== 'wechat') return
      if (loginFeedbackTimer) { clearTimeout(loginFeedbackTimer); loginFeedbackTimer = null }
      stopPolling()
      qrError.value = e.payload.error || '网络异常，请重试'
    })
  )

  // 登录流程需要用户补充输入（微信配对验证码）：扫码弹窗内展示输入框
  listeners.track(
    await listen<{ channel: string; hint?: string }>(EVENT.IM_LOGIN_INPUT_REQUIRED, (e) => {
      if (e.payload.channel !== 'wechat') return
      verifyNeeded.value = true
      verifyHint.value = e.payload.hint || '请输入配对验证码'
    })
  )

  // 服务器判定会话过期（响应式，非前端定时）：标记未登录，续期扫码弹窗由 IM_LOGIN_PROMPT 驱动
  listeners.track(
    await listen<{ channel: string; reason?: string }>(EVENT.IM_LOGIN_REQUIRED, (e) => {
      if (e.payload.channel !== 'wechat') return
      wechatLoggedIn.value = false
    })
  )

  // ── 主人配对：router 发出挑战后本卡片出现（详见上方 refs 注释） ──
  listeners.track(
    await listen<{ channel: string; externalUserId: string; expiresAt: number }>(EVENT.IM_PAIRING_PENDING, (e) => {
      pairingChannel.value = e.payload.channel
      pairingUserId.value = e.payload.externalUserId
      pairingExpiresAt.value = e.payload.expiresAt
      pairingCodeInput.value = ''
      pairingError.value = ''
      pairingSaved.value = false
    })
  )

  listeners.track(
    await listen<{ channel: string; ok: boolean; externalUserId?: string | null; error?: string | null }>(EVENT.IM_PAIRING_RESULT, (e) => {
      if (e.payload.channel !== pairingChannel.value) return
      applyPairingResult(e.payload.channel, e.payload)
    })
  )

  // 2. Load persisted state（包进水合期：读完、值落到 DOM 之后才放开开关动画）
  await hydrate(async () => {
    const rc = useRustConfig()
    const cfg: ImConfig = await rc.getImConfig()
    const plainTextReplyFromConfig = (await rc.get<boolean>('im.plainTextReply')) ?? true

    qqEnabled.value = cfg.qq.enabled
    qqAppId.value = cfg.qq.appId
    qqAppSecretExists.value = cfg.qq.appSecretExists
    qqBotTokenExists.value = cfg.qq.botTokenExists
    qqSandbox.value = cfg.qq.sandbox
    qqOwnerOpenId.value = cfg.qq.ownerOpenId ?? ''
    wechatEnabled.value = cfg.wechat.enabled
    wechatOwnerIlinkUserId.value = cfg.wechat.ownerIlinkUserId ?? ''
    plainTextReply.value = plainTextReplyFromConfig

    // 3. Check persisted credentials
    wechatLoggedIn.value = cfg.wechat.botTokenExists && cfg.wechat.loginTime > 0
    if (wechatLoggedIn.value) {
      wechatLoginTime.value = cfg.wechat.loginTime
      startSessionTicker()
    }
  })

  // 4. 向 Rust ImManager 请求当前状态（经 im://status-changed 回传）
  fireIm(imRequestStatus('qq'), 'request_status')
  fireIm(imRequestStatus('wechat'), 'request_status')
})

onUnmounted(() => {
  listeners.dispose()
  stopPolling()
  if (sessionTimer) { clearInterval(sessionTimer); sessionTimer = null }
  if (loginFeedbackTimer) clearTimeout(loginFeedbackTimer)
  if (savedFlashTimer) clearTimeout(savedFlashTimer)
})

async function toggleQQ() {
  const enabled = !qqEnabled.value
  qqEnabled.value = enabled
  try {
    await useRustConfig().set('im.qq.enabled', enabled)
  } catch (e) {
    console.error('[im] 保存 QQ 开关失败:', e)
    qqEnabled.value = !enabled // 失败回滚
    return
  }
  // 乐观展示状态：RPC 调用本身失败（如管理器尚未就绪）时必须回滚，否则永远卡在「连接中」
  // （真实状态由 Rust 的 im://status-changed 事件推进，成功路径不在这里改状态）。
  const prevStatus = qqStatus.value
  qqSaveError.value = ''
  try {
    if (enabled) {
      qqStatus.value = 'connecting'
      await imRestart('qq')
    } else {
      qqStatus.value = 'disconnected'
      await imStop('qq')
    }
  } catch (e) {
    console.error(`[im-settings] ${enabled ? 'restart' : 'stop'} 调用失败:`, getErrorMessage(e))
    qqStatus.value = prevStatus
    qqSaveError.value = `${enabled ? '启动' : '停止'} QQ 渠道失败：${getErrorMessage(e)}`
  }
}

async function saveQQ() {
  qqSaveError.value = ''
  try {
    await useRustConfig().set('im.qq.appId', qqAppId.value)
    if (qqAppSecret.value) await useRustConfig().set('im.qq.appSecret', qqAppSecret.value)
    if (qqBotToken.value) await useRustConfig().set('im.qq.botToken', qqBotToken.value)
    await useRustConfig().set('im.qq.sandbox', qqSandbox.value)
    await useRustConfig().set('im.qq.ownerOpenId', qqOwnerOpenId.value || null)
  } catch (e) {
    console.error('[im] 保存 QQ 配置失败:', e)
    qqSaveError.value = '保存失败，请检查配置服务'
    return // 不重启通道，避免用半保存配置
  }
  // After saving, re-read exists flags (appSecret/botToken may have changed)
  try {
    const cfg = await useRustConfig().getImConfig()
    qqAppSecretExists.value = cfg.qq.appSecretExists
    qqBotTokenExists.value = cfg.qq.botTokenExists
  } catch (e) {
    console.warn('[im] 读取 QQ 配置回读失败:', e)
  }
  flashSaved('qq')
  fireIm(imRestart('qq'), 'restart')
}

async function toggleWechat() {
  const enabled = !wechatEnabled.value
  wechatEnabled.value = enabled
  try {
    await useRustConfig().set('im.wechat.enabled', enabled)
  } catch (e) {
    console.error('[im] 保存微信开关失败:', e)
    wechatEnabled.value = !enabled // 失败回滚
    return
  }
  // 同 toggleQQ：RPC 失败回滚乐观状态，不卡在「连接中」
  const prevStatus = wechatStatus.value
  try {
    if (enabled) {
      wechatStatus.value = 'connecting'
      await imRestart('wechat')
    } else {
      // 关停不清除已登录态：凭证仍在配置里，界面与后端凭证保持一致
      wechatStatus.value = 'disconnected'
      await imStop('wechat')
    }
  } catch (e) {
    console.error(`[im-settings] ${enabled ? 'restart' : 'stop'} 调用失败:`, getErrorMessage(e))
    wechatStatus.value = prevStatus
    qrError.value = `${enabled ? '启动' : '停止'}微信渠道失败：${getErrorMessage(e)}`
  }
}

type PairingOutcome = { ok: boolean; externalUserId?: string | null; error?: string | null }

/**
 * 配对结果落到界面。RPC 返回值与 im://pairing-result 事件两条路径共用（幂等），
 * 无论哪条先到都会把 pairingBusy 复位，不会只靠事件到达才解锁。
 */
function applyPairingResult(channel: string, r: PairingOutcome) {
  pairingBusy.value = false
  if (r.ok) {
    pairingSaved.value = true
    pairingError.value = ''
    pairingCodeInput.value = ''
    // owner 已绑定 → 渠道 owner 字段同步展示（QQ openid 可由此自动填入）
    const bound = r.externalUserId
    if (channel === 'qq' && bound) qqOwnerOpenId.value = bound
    if (channel === 'wechat' && bound) wechatOwnerIlinkUserId.value = bound
  } else {
    pairingError.value = r.error || '配对失败，请重试'
  }
}

/** 主人配对：提交 6 位码给 Rust ImManager 校验（imPairingConfirm）——返回值即强类型结果，同时仍会有 im://pairing-result 广播 */
async function confirmPairing() {
  const code = pairingCodeInput.value.trim()
  if (!code || pairingBusy.value) return
  const channel = pairingChannel.value
  pairingBusy.value = true
  pairingError.value = ''
  try {
    const result = await imPairingConfirm(channel, code)
    // 等待期间用户已切到另一个渠道的挑战/关闭卡片：不把旧结果套到新状态上
    if (channel === pairingChannel.value) applyPairingResult(channel, result)
  } catch (e) {
    // RPC 自身失败（管理器未就绪 / 超时等）：不会有 im://pairing-result 事件，必须在这里解锁并展示错误
    console.error('[im-settings] pairing-confirm 调用失败:', getErrorMessage(e))
    if (channel === pairingChannel.value) {
      pairingError.value = `确认失败：${getErrorMessage(e)}`
    }
  } finally {
    pairingBusy.value = false
  }
}

/** 主人配对：放弃本次挑战（渠道保持未绑定，下次消息会重新挑战） */
function dismissPairing() {
  pairingChannel.value = ''
  pairingUserId.value = ''
  pairingExpiresAt.value = 0
  pairingCodeInput.value = ''
  pairingError.value = ''
  pairingSaved.value = false
}

async function togglePlainTextReply() {
  const enabled = !plainTextReply.value
  plainTextReply.value = enabled
  try {
    await useRustConfig().set('im.plainTextReply', plainTextReply.value)
  } catch (e) {
    console.error('[im] 保存纯文本回复开关失败:', e)
    plainTextReply.value = !enabled // 失败回滚
  }
}

async function startWechatLogin() {
  qrError.value = ''
  if (loginFeedbackTimer) clearTimeout(loginFeedbackTimer)
  loginFeedbackTimer = setTimeout(() => {
    if (!scanning.value && !qrError.value) {
      qrError.value = '未收到服务响应，请确认 IM 服务已启动'
    }
  }, 5000)
  try {
    await imLogin('wechat')
  } catch (e) {
    console.error('[im] imLogin 调用失败:', e)
    if (loginFeedbackTimer) { clearTimeout(loginFeedbackTimer); loginFeedbackTimer = null }
    qrError.value = '发送登录请求失败，请重试'
  }
}

function startPolling() {
  stopPolling()
  qrTimeout = setTimeout(() => {
    stopPolling()
    qrError.value = '二维码已过期，请重新获取'
  }, QR_TIMEOUT)
  pollTimer = setInterval(() => {
    fireIm(imLoginPoll('wechat'), 'login_poll')
  }, POLL_INTERVAL)
}

function stopPolling() {
  if (pollTimer) { clearInterval(pollTimer); pollTimer = null }
  if (qrTimeout) { clearTimeout(qrTimeout); qrTimeout = null }
}

function submitVerifyCode() {
  const code = verifyCode.value.trim()
  if (!code) return
  fireIm(imLoginInput('wechat', code), 'login-input')
  verifyCode.value = ''
  // 输入框保留：验证码错误时服务端会再次 need_verifycode（经 IM_LOGIN_INPUT_REQUIRED 更新提示）
}

function cancelScan() {
  stopPolling()
  scanning.value = false
  qrcodeUrl.value = ''
  qrError.value = ''
  resetVerifyState()
  fireIm(imLoginCancel('wechat'), 'login_cancel')
}

async function saveWechatOwner() {
  try {
    await useRustConfig().set('im.wechat.ownerIlinkUserId', wechatOwnerIlinkUserId.value || null)
    flashSaved('wechat')
  } catch (e) {
    console.error('[ImSettings] 保存微信 Owner 失败:', e)
  }
}


</script>

<template>
  <div class="settings-page" :class="{ 'settings-hydrating': hydrating }">
    <SettingsPageHeader title="IM 接入" desc="把夜璃接入 QQ 与微信，在聊天客户端里与她对话。" />

    <!-- ═══ QQ 渠道 ═══ -->
    <div class="settings-card im-card" :class="{ 'is-off': !qqEnabled }">
      <div class="im-card-head">
        <div class="im-channel-id">
          <span class="im-channel-name">QQ 机器人</span>
          <span class="im-status" :class="qqStatus" :title="`通道状态：${statusLabel(qqStatus)}`">
            <span class="status-dot" :class="qqStatus"></span>{{ statusLabel(qqStatus) }}
          </span>
        </div>
        <button
          class="im-toggle toggle-track"
          :class="{ on: qqEnabled }"
          role="switch"
          :aria-checked="qqEnabled"
          aria-label="QQ 机器人开关"
          :title="qqEnabled ? '点击停用' : '点击启用'"
          @click="toggleQQ"
        >
          <span class="im-knob toggle-knob"></span>
        </button>
      </div>

      <div v-if="qqEnabled" class="settings-fields">
        <div class="im-field">
          <label for="qq-app-id">AppID</label>
          <input id="qq-app-id" v-model="qqAppId" class="im-input mono" placeholder="QQ 开放平台应用的 AppID" @change="saveQQ" />
        </div>
        <div class="im-field">
          <label for="qq-app-secret">
            AppSecret
            <span v-if="qqAppSecretExists" class="im-field-hint">已设置，留空保持不变</span>
          </label>
          <input id="qq-app-secret" v-model="qqAppSecret" type="password" class="im-input mono" placeholder="QQ 开放平台应用的 AppSecret" @change="saveQQ" />
        </div>
        <div class="im-field">
          <label for="qq-bot-token">
            BotToken
            <span class="im-field-hint">可选 · WebSocket 鉴权</span>
          </label>
          <input id="qq-bot-token" v-model="qqBotToken" type="password" class="im-input mono" :placeholder="qqBotTokenExists ? '已设置，留空保持不变' : '未设置'" @change="saveQQ" />
        </div>
        <label class="im-checkbox">
          <input v-model="qqSandbox" type="checkbox" @change="saveQQ" />
          <span>沙箱模式<span class="im-checkbox-note">开发调试用，绕过 IP 白名单</span></span>
        </label>
        <div class="im-field">
          <label for="qq-owner-openid">
            Owner OpenID
            <span class="im-field-hint">限定主人身份 · 可经配对码自动填入</span>
          </label>
          <input id="qq-owner-openid" v-model="qqOwnerOpenId" class="im-input mono" placeholder="留空时，首个发消息并完成配对确认的账号将成为主人" @change="saveQQ" />
        </div>
        <p class="hint">个人开发者仅限沙箱调试，生产环境需企业主体认证。IP 白名单需在 QQ 开放平台配置。</p>
        <Transition name="save-fade">
          <p v-if="qqSaveError" class="im-save-feedback error">{{ qqSaveError }}</p>
          <p v-else-if="qqSaved" class="im-save-feedback ok">配置已保存</p>
        </Transition>
      </div>
    </div>

    <!-- ═══ 微信渠道 ═══ -->
    <div class="settings-card im-card" :class="{ 'is-off': !wechatEnabled }">
      <div class="im-card-head">
        <div class="im-channel-id">
          <span class="im-channel-name">微信 ClawBot</span>
          <span class="im-status" :class="wechatStatus" :title="`通道状态：${statusLabel(wechatStatus)}`">
            <span class="status-dot" :class="wechatStatus"></span>{{ statusLabel(wechatStatus) }}
          </span>
        </div>
        <button
          class="im-toggle toggle-track"
          :class="{ on: wechatEnabled }"
          role="switch"
          :aria-checked="wechatEnabled"
          aria-label="微信 ClawBot 开关"
          :title="wechatEnabled ? '点击停用' : '点击启用'"
          @click="toggleWechat"
        >
          <span class="im-knob toggle-knob"></span>
        </button>
      </div>

      <div v-if="wechatEnabled" class="settings-fields">
        <!-- 未登录：扫码 CTA -->
        <template v-if="!wechatLoggedIn">
          <button class="im-primary-btn" @click="startWechatLogin">
            <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true">
              <path d="M3 3h6v6H3V3zm2 2v2h2V5H5zM15 3h6v6h-6V3zm2 2v2h2V5h-2zM3 15h6v6H3v-6zm2 2v2h2v-2H5zM15 15h2v2h-2v-2zm4 0h2v2h-2v-2zm-4 4h2v2h-2v-2zm4 0h2v2h-2v-2z" fill="currentColor"/>
            </svg>
            扫码登录
          </button>
          <p class="hint">使用微信扫码获取登录凭证，会话过期后会自动弹出续期扫码</p>
        </template>

        <!-- 已登录：会话面板（响应式会话：有效期由服务器判定，此处展示登录时长） -->
        <template v-else>
          <div class="im-session">
            <div class="im-session-row">
              <span class="im-session-state">登录有效</span>
              <span class="im-session-remaining">{{ wechatSessionLabel }}</span>
            </div>
          </div>
          <div class="im-field">
            <label for="wechat-owner">
              Owner IlinkUserId
              <span class="im-field-hint">限定主人身份 · 通常扫码登录后自动绑定</span>
            </label>
            <input id="wechat-owner" v-model="wechatOwnerIlinkUserId" class="im-input mono" placeholder="登录者本人即主人；换账号需重新配对确认" @change="saveWechatOwner" />
          </div>
          <Transition name="save-fade">
            <p v-if="wechatSaved" class="im-save-feedback ok">配置已保存</p>
          </Transition>
        </template>
      </div>
    </div>

    <!-- ═══ 主人配对（2026-11-02 加固：仅在渠道未绑定 owner 且收到 IM 消息挑战时出现）═══ -->
    <div v-if="pairingChannel" class="settings-card im-card">
      <div class="im-card-head">
        <div class="im-channel-id">
          <span class="im-channel-name">主人配对</span>
          <span class="im-status connecting"><span class="status-dot connecting"></span>等待确认</span>
        </div>
        <button class="glass-btn" @click="dismissPairing">忽略</button>
      </div>
      <div class="settings-fields">
        <p class="hint">
          {{ CHANNEL_LABELS[pairingChannel] ?? pairingChannel }} 上收到来自
          <code class="mono">{{ pairingUserId }}</code> 的消息，但它还不被承认为主人。
          请对照该会话里收到的 6 位配对码，在这里输入确认是主人本人——确认后此身份即绑定为该渠道的主人。
          其余来源的消息一律不回应。
        </p>
        <div class="im-field">
          <label for="pairing-code">配对码</label>
          <input
            id="pairing-code"
            v-model="pairingCodeInput"
            class="im-input mono"
            inputmode="numeric"
            maxlength="6"
            placeholder="6 位数字（在该 IM 会话里收到的码）"
            :disabled="pairingBusy || pairingSaved"
            @keyup.enter="confirmPairing"
          />
        </div>
        <div class="im-verify-row">
          <button class="im-primary-btn" :disabled="pairingBusy || pairingSaved || pairingCodeInput.trim().length !== 6" @click="confirmPairing">
            {{ pairingSaved ? '已确认' : pairingBusy ? '确认中…' : '确认是主人本人' }}
          </button>
        </div>
        <Transition name="save-fade">
          <p v-if="pairingError" class="im-save-feedback error">{{ pairingError }}</p>
          <p v-else-if="pairingSaved" class="im-save-feedback ok">已绑定为主人，之后只有这个身份能和我说话</p>
        </Transition>
      </div>
    </div>

    <!-- ═══ 纯文本回复 ═══ -->
    <div class="settings-card im-card">
      <div class="im-card-head">
        <div class="im-channel-id">
          <span class="im-channel-name">纯文本回复</span>
        </div>
        <button
          class="im-toggle toggle-track"
          :class="{ on: plainTextReply }"
          role="switch"
          :aria-checked="plainTextReply"
          aria-label="纯文本回复"
          @click="togglePlainTextReply"
        >
          <span class="im-knob toggle-knob"></span>
        </button>
      </div>
      <p class="hint">QQ/微信不渲染 Markdown，开启后发送前自动剥离 **、#、代码块等标记（聊天室内显示不受影响）</p>
    </div>

    <!-- .settings-popup：经 Teleport 挂到 body，吃不到 .settings-container 里的统一按压基线，靠这个类并入同一条规则（styles/settings-shared.css） -->
    <Teleport to="body">
      <Transition name="modal-fade">
        <div v-if="scanning || qrError" class="modal-overlay settings-popup" @click.self="cancelScan">
          <div class="qr-modal" role="dialog" aria-label="微信扫码登录">
            <div class="qr-modal-header">
              <span class="qr-modal-title">微信扫码登录</span>
              <button class="modal-close" aria-label="关闭" @click="cancelScan">
                <svg viewBox="0 0 256 256" width="14" height="14"><line x1="40" y1="40" x2="216" y2="216" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="20" /><line x1="216" y1="40" x2="40" y2="216" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="20" /></svg>
              </button>
            </div>
            <div v-if="qrcodeUrl" class="qr-code-area">
              <img :src="qrcodeUrl" alt="微信扫码登录" class="qr-image" />
            </div>
            <p v-if="!qrError" class="qr-hint">请使用微信扫描二维码</p>
            <p v-else class="qr-error">{{ qrError }}</p>
            <!-- 配对验证码：扫码后服务器要求输入手机微信上显示的数字 -->
            <div v-if="verifyNeeded && !qrError" class="qr-verify">
              <label class="qr-verify-label" for="qr-verify-input">{{ verifyHint }}</label>
              <div class="qr-verify-row">
                <input
                  id="qr-verify-input"
                  v-model="verifyCode"
                  class="qr-verify-input"
                  inputmode="numeric"
                  autocomplete="one-time-code"
                  placeholder="手机微信上显示的数字"
                  @keyup.enter="submitVerifyCode"
                />
                <button class="glass-btn" :disabled="!verifyCode.trim()" @click="submitVerifyCode">提交</button>
              </div>
            </div>
            <div class="qr-modal-actions">
              <button v-if="!qrError" class="glass-btn" @click="cancelScan">取消</button>
              <template v-else>
                <button class="glass-btn" @click="cancelScan">取消</button>
                <button class="glass-btn" @click="startWechatLogin">重新获取</button>
              </template>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.settings-card { background: var(--panel-bg); border-radius: var(--radius-md); padding: 12px 14px; margin-bottom: 12px; border: 0.5px solid var(--panel-border); transition: border-color var(--duration-fast) var(--ease-smooth), opacity var(--duration-normal) var(--ease-smooth); }
.im-card:hover { border-color: var(--border-strong); }
.im-card.is-off { opacity: 0.72; }

/* ── 卡片头：渠道名 + 状态 + 开关 ── */
.im-card-head { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.im-channel-id { display: flex; align-items: center; gap: 10px; min-width: 0; flex-wrap: wrap; }
.im-channel-name { font-size: 14px; font-weight: 600; color: var(--text-primary); }

.im-status {
  display: inline-flex; align-items: center; gap: 5px;
  font-size: 11px; color: var(--text-tertiary);
  background: var(--interactive-hover);
  padding: 2px 8px; border-radius: var(--radius-full);
  line-height: 16px;
}
.im-status.connected { color: var(--status-success); background: rgba(102, 187, 106, 0.10); }
.im-status.connecting, .im-status.reconnecting { color: var(--status-warning); background: rgba(255, 167, 38, 0.10); }
.im-status.error { color: var(--status-danger); background: rgba(255, 180, 171, 0.10); }

.status-dot { width: 6px; height: 6px; border-radius: var(--radius-full); display: inline-block; flex-shrink: 0; }
.status-dot.connected { background: var(--status-success); }
.status-dot.connecting, .status-dot.reconnecting { background: var(--status-warning); animation: dot-breath 1.6s var(--ease-smooth) infinite; }
.status-dot.disconnected { background: var(--status-info); }
.status-dot.error { background: var(--status-danger); }
@keyframes dot-breath {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.3; }
}

/* ── 滑动开关（与 McpSettings 范式一致，on 态点亮品牌色） ── */
/* ── 滑动开关外观由 SettingsView 非 scoped 块的 .toggle-track / .toggle-knob 统一提供
      （设置窗口内所有开关共用一套规格，此处只保留本页私有的焦点环） ── */
.im-toggle:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }

/* ── 结构化字段 ── */
.settings-fields { margin-top: 10px; display: flex; flex-direction: column; gap: 10px; }
.im-field label { display: flex; align-items: baseline; gap: 6px; font-size: 11px; color: var(--text-tertiary); margin-bottom: 4px; font-weight: 600; letter-spacing: 0.02em; }
.im-field-hint { font-weight: 400; color: var(--text-tertiary); font-size: 10px; }
.im-input {
  width: 100%; box-sizing: border-box;
  padding: 6px 10px; border: 0.5px solid var(--input-border); border-radius: var(--radius-sm);
  background: var(--input-bg); font-size: 13px; color: var(--input-text); font-family: inherit; outline: none;
  transition: border-color var(--duration-fast) var(--ease-smooth);
}
.im-input.mono { font-family: var(--font-mono); font-size: 12px; }
.im-input:focus { border-color: var(--border-focus); }
.im-input::placeholder { color: var(--input-placeholder); font-family: var(--font-body); font-size: 12px; }

.im-checkbox { display: flex; align-items: flex-start; gap: 8px; font-size: 13px; cursor: pointer; color: var(--text-secondary); }
.im-checkbox input[type="checkbox"] { width: 14px; height: 14px; margin-top: 2px; cursor: pointer; accent-color: var(--yeli-accent); flex-shrink: 0; }
.im-checkbox-note { display: block; font-size: 11px; color: var(--text-tertiary); }

.hint { font-size: 12px; color: var(--text-tertiary); margin: 4px 0 0; line-height: 1.5; }

/* ── 保存反馈 ── */
.im-save-feedback { margin: 0; font-size: 11px; }
.im-save-feedback.ok { color: var(--status-success); }
.im-save-feedback.error { color: var(--status-danger); }
.save-fade-enter-active, .save-fade-leave-active { transition: opacity var(--duration-normal) var(--ease-smooth); }
.save-fade-enter-from, .save-fade-leave-to { opacity: 0; }

/* ── 主 CTA（扫码登录） ── */
.im-primary-btn {
  height: 30px; padding: 0 16px;
  display: inline-flex; align-items: center; justify-content: center; gap: 7px;
  background: var(--yeli-accent); border: none; border-radius: var(--radius-sm);
  color: var(--text-on-accent); font-size: 12px; font-weight: 600; cursor: pointer; font-family: inherit;
  transition: filter var(--duration-fast) var(--ease-smooth), transform var(--duration-instant) var(--ease-out);
}
.im-primary-btn:hover { filter: brightness(1.1); }
.im-primary-btn:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }

/* ── 微信会话面板 ── */
.im-session {
  display: flex; flex-direction: column; gap: 6px;
  background: var(--interactive-hover); border-radius: var(--radius-sm); padding: 8px 10px;
}
.im-session-row { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.im-session-state { font-size: 11px; font-weight: 600; color: var(--status-success); }
.im-session-remaining { font-size: 11px; color: var(--text-tertiary); }

/* ── 主人配对卡片 ── */
.im-verify-row { display: flex; gap: 8px; }
.im-verify-row code.mono { font-family: var(--font-mono); font-size: 11px; }
.hint code.mono { font-family: var(--font-mono); font-size: 11px; color: var(--text-secondary); }

/* ── 扫码弹窗 ── */
.modal-overlay {
  position: fixed;
  inset: 0;
  z-index: 100;
  background: var(--overlay-bg);
  backdrop-filter: blur(2px);
  display: flex;
  align-items: center;
  justify-content: center;
}

.qr-modal {
  background: var(--clr-surface-container-highest);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: 0.5px solid var(--border-strong);
  border-radius: var(--radius-xl);
  box-shadow: var(--glass-shadow);
  padding: 20px;
  min-width: 280px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  transition: all 0.3s cubic-bezier(0.16, 1, 0.3, 1);
}

.qr-modal-header {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.qr-modal-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
}

.modal-close {
  width: 28px;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-sm);
  color: var(--icon-secondary);
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.modal-close:hover {
  background: var(--btn-glass-hover);
  color: var(--icon-primary);
}

.qr-code-area {
  position: relative;
  background: #FFFFFF;
  border-radius: var(--radius-md);
  padding: 12px 12px 0;
  overflow: hidden;
}

.qr-image {
  display: block;
  width: 200px;
  height: 200px;
  image-rendering: pixelated;
}

.qr-hint {
  font-size: 11px;
  color: var(--text-secondary);
  margin: 0;
}

/* ── 配对验证码输入（need_verifycode 状态） ── */
.qr-verify { width: 100%; display: flex; flex-direction: column; gap: 6px; }
.qr-verify-label { font-size: 11px; color: var(--status-warning); font-weight: 600; }
.qr-verify-row { display: flex; gap: 8px; }
.qr-verify-input {
  flex: 1; min-width: 0; box-sizing: border-box;
  padding: 6px 10px; border: 0.5px solid var(--input-border); border-radius: var(--radius-sm);
  background: var(--input-bg); font-size: 13px; color: var(--input-text);
  font-family: var(--font-mono); letter-spacing: 0.12em; outline: none;
  transition: border-color var(--duration-fast) var(--ease-smooth);
}
.qr-verify-input:focus { border-color: var(--border-focus); }
.qr-verify-input::placeholder { font-family: var(--font-body); letter-spacing: normal; font-size: 11px; color: var(--input-placeholder); }

.qr-error {
  font-size: 11px;
  color: var(--status-danger);
  margin: 0;
}

.qr-modal-actions {
  display: flex;
  gap: 8px;
}

.glass-btn {
  height: 28px;
  padding: 0 12px;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-sm);
  color: var(--text-secondary);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}

.glass-btn:hover {
  background: var(--btn-glass-hover);
  color: var(--text-primary);
}

.glass-btn:active {
  background: var(--btn-glass-active);
}

.glass-btn:disabled {
  opacity: 0.35;
  cursor: default;
}

.modal-fade-enter-active {
  transition: opacity 0.25s cubic-bezier(0.16, 1, 0.3, 1);
}

.modal-fade-leave-active {
  transition: opacity 0.2s ease-in;
}

.modal-fade-enter-from,
.modal-fade-leave-to {
  opacity: 0;
}

/* ── 动效弱化（无障碍） ── */
@media (prefers-reduced-motion: reduce) {
  .status-dot.connecting,
  .status-dot.reconnecting { animation: none; }
}
</style>
