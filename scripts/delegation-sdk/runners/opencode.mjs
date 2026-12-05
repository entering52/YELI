// OpenCode runner — 直接 spawn CLI 处理 wire（无 SDK）。
//
// 为什么不用 @opencode-ai/sdk：SDK 1.19.x（npm latest，无 2.x）与 CLI 2.2.x 存在三层断层，
// 实测 2026-11-02（详见账本 §7.294）：
//   ① 握手 banner：CLI 2.2.5 输出 "server listening on <url>"，SDK 等 "opencode server listening" ⇒ 永远超时；
//   ② 路由：CLI 2.2.5 真实 API 在 /api/* 下，SDK v2 生成的路由无 /api 前缀（打到无前缀路径返回前端 SPA 的 HTML 假 200）；
//   ③ 鉴权：CLI 2.2.5 强制 Basic auth（固定用户名 "opencode" + 密码），密码来自 OPENCODE_PASSWORD 环境变量
//      或随机生成（banner 仅在未注入环境密码时回显 "server password <pw>"，注入后不回显）。
// 请求/响应形状也与 SDK 声明面不同：session 创建的 permission 规则是 {action, resource, effect}
// （last-match-wins，effect ∈ allow|deny|ask），事件流是 /api/event SSE，事件负载在 data 字段。

import { randomBytes } from 'node:crypto'
import { launchCli, stopTree } from './cli_process.mjs'

function errorText(error) {
  if (error instanceof Error) return error.stack || error.message
  return error?.data?.message || error?.message || JSON.stringify(error)
}

// v2 Ruleset 规则（schema/permission.ts Rule = {action, resource, effect}）。
// last-match-wins：只 deny 不 allow，无需排序技巧。
function permissionRules(forbiddenPaths) {
  const rules = []
  for (const path of forbiddenPaths || []) {
    const bare = path.replace(/[\\/]$/, '')
    for (const action of ['read', 'edit', 'write']) {
      rules.push({ action, resource: path, effect: 'deny' })
      rules.push({ action, resource: `${bare}/**`, effect: 'deny' })
    }
  }
  return rules
}

function redactSecrets(text, secrets) {
  let output = String(text)
  for (const secret of secrets || []) {
    if (typeof secret !== 'string' || secret.length < 8) continue
    output = output.split(secret).join('<redacted>')
  }
  return output
}

// 复用 cli_process.launchCli：Windows 下 .exe 直启，.cmd/.bat 经 cmd 安全转义，
// 路径含空格也不拆词。密码/配置只经环境变量传给 serve，绝不进命令行。
export function launchServe(command, password, configContent, cwd) {
  const overrides = {
    OPENCODE_PASSWORD: password,
    OPENCODE_CONFIG_CONTENT: JSON.stringify(configContent ?? {}),
  }
  const previous = {}
  for (const [key, value] of Object.entries(overrides)) {
    previous[key] = process.env[key]
    process.env[key] = value
  }
  try {
    return launchCli(command, ['serve', '--hostname=127.0.0.1', '--port=0'], cwd)
  } finally {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  }
}

async function waitForBanner(proc, timeoutMs, secrets = []) {
  return new Promise((resolve, reject) => {
    let output = ''
    const timer = setTimeout(() => {
      cleanup()
      stopTree(proc)
      reject(new Error(`opencode serve 启动超时（${timeoutMs}ms）。输出：${redactSecrets(output.slice(0, 2000), secrets)}`))
    }, timeoutMs)
    const onData = chunk => {
      output += chunk.toString()
      // 兼容 1.x 旧前缀 "opencode server listening"，防 CLI 回退
      const match = output.match(/(?:opencode )?server listening on (https?:\/\/\S+)/)
      if (match) {
        cleanup()
        resolve(match[1])
      }
    }
    const onExit = code => {
      cleanup()
      reject(new Error(`opencode serve 提前退出（code ${code}）。输出：${redactSecrets(output.slice(0, 2000), secrets)}`))
    }
    const onError = error => {
      cleanup()
      reject(new Error(redactSecrets(errorText(error), secrets)))
    }
    function cleanup() {
      clearTimeout(timer)
      proc.stdout?.off('data', onData)
      proc.stderr?.off('data', onData)
      proc.off('exit', onExit)
      proc.off('error', onError)
    }
    proc.stdout?.on('data', onData)
    proc.stderr?.on('data', onData)
    proc.on('exit', onExit)
    proc.on('error', onError)
  })
}

// Web UI 的 serverKey 是 origin 的 base64url（实测 2.2.5：/server/:serverKey/session/:id）。
export function buildSessionWebUrl(origin, sessionID, token) {
  const serverKey = Buffer.from(origin).toString('base64url')
  const authToken = Buffer.from(`opencode:${token}`).toString('base64')
  return `${origin}/server/${serverKey}/session/${encodeURIComponent(sessionID)}?auth_token=${encodeURIComponent(authToken)}`
}

// pair 一次性 code 只能在浏览器里兑换到首页；runner 在服务端兑换成会话 token，
// 再用 Web 端支持的 auth_token 深链直接落到同一 session。Basic 密码绝不进 URL。
export async function createSessionLiveUrl(origin, sessionID, headers) {
  const paired = await fetch(`${origin}/api/pair`, {
    method: 'POST',
    headers: { ...headers, 'Content-Type': 'application/json', Accept: 'application/json' },
    body: '{}',
  })
  if (!paired.ok) throw new Error(`pair 创建失败 HTTP ${paired.status}`)
  const pair = await paired.json().catch(() => null)
  if (!pair?.code) throw new Error('pair 响应缺少 code')
  const redeemed = await fetch(`${origin}/auth/connect/${encodeURIComponent(pair.code)}`, {
    headers: { Accept: 'application/json' },
  })
  if (!redeemed.ok) throw new Error(`pair 兑换失败 HTTP ${redeemed.status}`)
  const session = await redeemed.json().catch(() => null)
  if (!session?.token) throw new Error('pair 兑换响应缺少 token')
  return buildSessionWebUrl(origin, sessionID, session.token)
}

export async function probe() {
  return { available: true, detail: 'OpenCode 直连 wire（CLI 2.x，无 SDK）' }
}

export async function createRunner(config, context) {
  const abortController = new AbortController()
  const password = randomBytes(32).toString('base64url')
  const command = config.cliPath || 'opencode'
  const proc = launchServe(command, password, { permission: { external_directory: 'deny' } }, config.cwd)
  const url = await waitForBanner(proc, 120000, [password])
  const origin = new URL(url).origin
  const auth = 'Basic ' + Buffer.from(`opencode:${password}`).toString('base64')
  const headers = { Authorization: auth }

  const directory = config.cwd
  let sessionID = null
  let eventTask = null
  let sessionError = null
  let streamedText = false
  let executionDone = null
  let executionResult = null

  async function api(path, options = {}) {
    return fetch(origin + path, {
      ...options,
      headers: { ...headers, 'Content-Type': 'application/json', ...(options.headers || {}) },
      signal: options.signal ?? undefined,
    })
  }

  try {
    const created = await api('/api/session', {
      method: 'POST',
      body: JSON.stringify({ directory, permissions: permissionRules(config.forbiddenPaths) }),
    })
    const createdBody = await created.text()
    if (!created.ok) throw new Error(`会话创建失败 HTTP ${created.status}: ${redactSecrets(createdBody.slice(0, 500), [password])}`)
    const createdData = JSON.parse(createdBody).data
    sessionID = createdData.id
    if (!sessionID) throw new Error(`会话创建响应缺少 data.id: ${redactSecrets(createdBody.slice(0, 500), [password])}`)
    // 原生界面：同 serve、同 session 的 Web 深链。pair code 在服务端兑换成会话 token，
    // 以 auth_token 交给 Web 端（地址栏会自动清除），Basic 密码/凭据绝不进 URL。
    // pair 失败时只上报 sessionId，不降级泄露 Basic 密码。
    let liveUrl = null
    try {
      liveUrl = await createSessionLiveUrl(origin, sessionID, headers)
    } catch { /* 保留原生会话 ID 即可；打开方式由 Rust 侧推导 */ }
    context.session({ sessionId: sessionID, ...(liveUrl ? { liveUrl } : {}) })

    const subscribed = await fetch(`${origin}/api/event`, {
      headers,
      signal: abortController.signal,
    })
    if (!subscribed.ok) throw new Error(`事件订阅失败 HTTP ${subscribed.status}`)

    eventTask = (async () => {
      const reader = subscribed.body.getReader()
      const decoder = new TextDecoder()
      let buffer = ''
      while (true) {
        const { done, value } = await reader.read()
        if (done) break
        buffer += decoder.decode(value, { stream: true })
        let index
        while ((index = buffer.indexOf('\n\n')) >= 0) {
          const chunk = buffer.slice(0, index)
          buffer = buffer.slice(index + 2)
          for (const line of chunk.split('\n')) {
            if (!line.startsWith('data:')) continue
            let event
            try { event = JSON.parse(line.slice(5).trim()) } catch { continue }
            const data = event.properties || event.data || {}
            if (data.sessionID && data.sessionID !== sessionID) continue
            // CLI 2.2.x 实测：文本流是 session.text.delta（见 wire 探针 2026-11-14）；
            // 兼容旧版 message.part.delta / message.delta。
            if (event.type === 'session.text.delta') {
              const delta = data.delta ?? data.text
              if (typeof delta === 'string' && delta) {
                streamedText = true
                context.emit({ type: 'text', text: delta })
              }
            }
            if (event.type === 'message.part.delta' && data.field === 'text' && data.delta) {
              streamedText = true
              context.emit({ type: 'text', text: data.delta })
            }
            if (event.type === 'message.delta' && typeof data.delta === 'string' && data.delta) {
              streamedText = true
              context.emit({ type: 'text', text: data.delta })
            }
            // 工具生命周期（2.2.x）：input.started/called/progress/success/failed
            if (event.type?.startsWith('session.tool.')) {
              const status = event.type === 'session.tool.success'
                ? 'completed'
                : event.type === 'session.tool.failed'
                  ? 'error'
                  : 'running'
              context.emit({
                type: 'tool',
                id: data.callID ?? data.callId ?? data.id ?? data.toolCallId,
                title: data.tool ?? data.name ?? data.title ?? 'tool',
                status,
                input: data.input ?? data.args ?? data.parameters,
                output: data.output ?? data.result ?? data.error,
              })
            }
            if (event.type === 'message.part.updated' && data.part?.type === 'tool') {
              const part = data.part
              context.emit({
                type: 'tool',
                id: part.callID,
                title: part.state?.title || part.tool,
                status: part.state?.status,
                input: part.state?.input,
                output: part.state?.output ?? part.state?.error,
              })
            }
            if (event.type === 'permission.asked') {
              const paths = [...new Set([
                ...(data.resources || []),
                ...Object.values(data.metadata || {}).filter(value => typeof value === 'string'),
              ])]
              const approved = await context.permission(
                data.id,
                `OpenCode ${data.action}: ${(data.resources || []).join(', ')}`,
                paths,
                ['edit', 'write', 'bash', 'external_directory'].includes(data.action),
              )
              await api(`/api/session/${sessionID}/permission/${data.id}/reply`, {
                method: 'POST',
                body: JSON.stringify({ reply: approved ? 'once' : 'reject' }),
              }).catch(() => {})
            }
            // CLI 2.2.x 执行生命周期：started → (step.*) → succeeded | failed | interrupted
            if (event.type === 'session.execution.succeeded' && executionDone) {
              executionResult = { stopReason: 'end_turn' }
              executionDone()
            }
            if (event.type === 'session.execution.failed' && executionDone) {
              executionResult = { stopReason: 'unknown', error: redactSecrets(errorText(data.error), [password]) }
              executionDone()
            }
            if (event.type === 'session.execution.interrupted' && executionDone) {
              executionResult = { stopReason: 'cancelled' }
              executionDone()
            }
          }
        }
      }
    })().catch(error => {
      if (!abortController.signal.aborted) sessionError = redactSecrets(errorText(error), [password])
      if (executionDone) {
        executionResult = { stopReason: 'unknown', error: sessionError }
        executionDone()
      }
    })
  } catch (error) {
    abortController.abort()
    stopTree(proc)
    throw new Error(redactSecrets(errorText(error), [password]))
  }

  return {
    async run(prompt) {
      // prompt 路由 200 只代表 user message 入队（delivery:"steer"），
      // 回复要等 session.execution.* 终态事件。
      streamedText = false
      executionResult = null
      const finished = new Promise(resolve => { executionDone = resolve })
      const response = await api(`/api/session/${sessionID}/prompt`, {
        method: 'POST',
        body: JSON.stringify({ text: prompt }),
      })
      const bodyText = await response.text()
      if (!response.ok) return { stopReason: 'unknown', error: redactSecrets(`HTTP ${response.status}: ${bodyText.slice(0, 500)}`, [password]) }
      if (sessionError) return { stopReason: 'unknown', error: sessionError }
      // 上层（task_wait）有 240s 预算，这里给同量级上限防悬挂。
      const timer = setTimeout(() => {
        executionResult = { stopReason: 'unknown', error: 'opencode 执行超时（300s）未收到终态事件' }
        executionDone?.()
      }, 300000)
      await finished
      clearTimeout(timer)
      executionDone = null
      const result = executionResult || { stopReason: 'unknown', error: 'opencode 事件流提前断开' }
      if (result.error) return { ...result, error: redactSecrets(result.error, [password]) }
      // 文本兜底：模型未走流式（streamedText=false）时从消息列表取 assistant 文本。
      let text = ''
      if (!streamedText) {
        const listed = await api(`/api/session/${sessionID}/message`).catch(() => null)
        if (listed?.ok) {
          const body = await listed.text().catch('')
          try {
            const messages = JSON.parse(body).data || []
            const assistant = messages.filter(m => m.type === 'assistant')
            text = assistant
              .flatMap(m => {
                if (m.payload?.text) return [m.payload.text]
                // CLI 2.2.x 实测：assistant 消息的文本在 content[]（旧版为 parts[]）
                const parts = m.parts || m.content || []
                return parts.filter(p => p.type === 'text').map(p => p.text)
              })
              .join('')
          } catch { /* 无兜底文本，返回流式收集结果（可能为空） */ }
        }
      }
      return { stopReason: result.stopReason, text }
    },
    async cancel() {
      if (sessionID) await api(`/api/session/${sessionID}/interrupt`, { method: 'POST', body: '{}' }).catch(() => {})
      abortController.abort()
    },
    async close() {
      abortController.abort()
      stopTree(proc)
      await eventTask
    },
  }
}
