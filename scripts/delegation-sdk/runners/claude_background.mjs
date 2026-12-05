// Claude background runner: native `--bg` + agents/logs/stop; no host permission callbacks; blocked needs native UI.
// `--bg` is mutually exclusive with `-p`; never fall back to headless/stream.
import { randomUUID } from 'node:crypto'
import path from 'node:path'
import { launchCli, stopTree } from './cli_process.mjs'
const DEFAULT_INIT_TIMEOUT_MS = 30_000
const DEFAULT_OBSERVE_TIMEOUT_MS = 30 * 60_000
const DEFAULT_POLL_MS = 1_000
const MAX_STDOUT = 2 * 1024 * 1024
const MAX_LOG_STATE = 256 * 1024
const MAX_LOG_DELTA = 32 * 1024
const MAX_RESULT_TEXT = 4_000
const DONE_EVIDENCE_NOTE = '[Claude 后台] 回合已结束（state=done），但仅有 logs 文本，无结构化成功/失败证明；请人工核对结果。'
function sleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms))
}
function cap(text, max, keepTail = false) {
  const value = String(text ?? '')
  if (value.length <= max) return value
  return keepTail ? value.slice(-max) : value.slice(0, max)
}
function appendCapped(current, chunk, max, keepTail) {
  return cap(current + chunk, max, keepTail)
}
function samePath(left, right) {
  try {
    const a = path.resolve(String(left))
    const b = path.resolve(String(right))
    return process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b
  } catch {
    return String(left) === String(right)
  }
}
// Claude file rules use POSIX paths on Windows (C:\x -> //c/x); Read deny also blocks Edit/Write; Edit covers NotebookEdit. Tool-level deny, not OS sandbox.
function claudePathPattern(value, cwd) {
  let absolute = path.resolve(cwd, String(value))
  absolute = absolute.replace(/\\/g, '/')
  if (/^[A-Za-z]:\//.test(absolute)) absolute = `/${absolute[0].toLowerCase()}${absolute.slice(2)}`
  return `//${absolute.replace(/^\/+/, '').replace(/\/+$/, '')}`
}
function buildDenySettings(forbiddenPaths, cwd) {
  const deny = new Set()
  for (const value of forbiddenPaths || []) {
    if (typeof value !== 'string' || !value.trim()) continue
    const base = claudePathPattern(value, cwd)
    deny.add(`Read(${base})`)
    deny.add(`Read(${base}/**)`)
    deny.add(`Edit(${base})`)
    deny.add(`Edit(${base}/**)`)
  }
  return { permissions: { deny: [...deny] } }
}
function runCli(command, args, cwd, options = {}) {
  const {
    timeoutMs = 15_000,
    maxBytes = MAX_STDOUT,
    keepTail = false,
    onChild,
  } = options
  return new Promise(resolve => {
    let child
    try {
      child = launchCli(command, args, cwd)
    } catch (error) {
      resolve({ code: null, stdout: '', stderr: String(error), timedOut: false, error: String(error) })
      return
    }
    onChild?.(child)
    let stdout = ''
    let stderr = ''
    let settled = false
    let timedOut = false
    let timer = null
    const finish = (code, error) => {
      if (settled) return
      settled = true
      if (timer) clearTimeout(timer)
      resolve({ code, stdout, stderr, timedOut, error })
    }
    timer = setTimeout(() => {
      timedOut = true
      stopTree(child)
      finish(null, `timeout ${timeoutMs}ms`)
    }, timeoutMs)
    child.stdout?.on('data', chunk => {
      stdout = appendCapped(stdout, chunk.toString(), maxBytes, keepTail)
    })
    child.stderr?.on('data', chunk => {
      stderr = appendCapped(stderr, chunk.toString(), Math.min(maxBytes, 64 * 1024), keepTail)
    })
    child.once('error', error => finish(null, String(error)))
    child.once('close', code => finish(code))
  })
}
function parseAgents(text) {
  try {
    const value = JSON.parse(text)
    return Array.isArray(value) ? value : null
  } catch {
    return null
  }
}
function selectNewOwn(sessions, name, cwd, baselineIds) {
  return (sessions || []).filter(
    item =>
      item &&
      typeof item === 'object' &&
      item.kind === 'background' &&
      typeof item.id === 'string' &&
      /^[A-Za-z0-9][A-Za-z0-9._-]{0,255}$/.test(item.id) && !item.id.includes('..') &&
      !baselineIds.has(item.id) &&
      !(typeof item.sessionId === 'string' && baselineIds.has(item.sessionId)) &&
      item.name === name &&
      samePath(item.cwd, cwd),
  )
}
export async function canUseBackground(config = {}) {
  const command = config.cliPath || 'claude'
  const cwd = config.cwd || process.cwd()
  const result = await runCli(command, ['--help'], cwd, {
    timeoutMs: config.helpTimeoutMs ?? 15_000,
    maxBytes: 512 * 1024,
  })
  if (result.error) return { available: false, reason: `claude --help 失败：${cap(result.error, 300)}` }
  if (result.code !== 0) return { available: false, reason: `claude --help 退出 ${result.code}` }
  const help = `${result.stdout}\n${result.stderr}`
  const missing = []
  if (!/--bg, --background/.test(help)) missing.push('--bg')
  for (const commandName of ['agents', 'attach', 'logs', 'stop']) {
    if (!new RegExp(`\\b${commandName}\\b`).test(help)) missing.push(commandName)
  }
  return missing.length
    ? { available: false, reason: `当前 CLI help 缺少：${missing.join(', ')}` }
    : { available: true, reason: 'claude --bg + agents/attach/logs/stop 均在 help 中' }
}
export async function probe() {
  const result = await canUseBackground()
  return { available: result.available, detail: result.reason }
}
export async function createRunner(config, context) {
  const command = config.cliPath || 'claude'
  const cwd = config.cwd || process.cwd()
  const name = `YELI-${randomUUID().toUpperCase()}`
  const settings = JSON.stringify(buildDenySettings(config.forbiddenPaths, cwd))
  const initTimeoutMs = config.backgroundInitTimeoutMs ?? DEFAULT_INIT_TIMEOUT_MS
  const launchTimeoutMs = config.backgroundLaunchTimeoutMs ?? initTimeoutMs
  const observeTimeoutMs = config.backgroundTimeoutMs ?? DEFAULT_OBSERVE_TIMEOUT_MS
  const pollMs = Math.max(10, config.backgroundPollMs ?? DEFAULT_POLL_MS)
  const recoverMs = config.backgroundRecoverMs ?? 5_000
  const agentsTimeoutMs = config.backgroundAgentsTimeoutMs ?? 15_000
  const logsTimeoutMs = config.backgroundLogsTimeoutMs ?? 15_000
  let backgroundId = null
  let fullSessionId = null
  let lastLogs = ''
  let lastWaiting = ''
  let waitingOpen = false
  let cancelRequested = false
  let runStarted = false
  let terminal = false
  let launchChild = null
  let currentState = null
  let stopPromise = null
  let stopPromiseId = null
  let cleanupPending = false
  let cleanupTried = false
  const emit = message => {
    if (typeof context.emit === 'function') context.emit(message)
  }
  const report = info => {
    if (typeof context.session === 'function') context.session(info)
  }
  function emitWaiting(entry) {
    const waiting = String(entry.waitingFor || '需要原生界面处理')
    if (waitingOpen && waiting === lastWaiting) return
    waitingOpen = true
    lastWaiting = waiting
    emit({
      type: 'tool',
      id: 'claude-background-status',
      title: 'Claude 后台等待原生界面处理',
      status: 'running',
      output: `等待：${waiting}。请用 claude attach ${backgroundId} 或 agent view 审批；runner 不会代答。`,
    })
  }
  function clearWaiting(note = '原生界面已处理等待') {
    if (!waitingOpen) return
    waitingOpen = false
    lastWaiting = ''
    emit({
      type: 'tool',
      id: 'claude-background-status',
      title: 'Claude 后台等待已结束',
      status: 'completed',
      output: note,
    })
  }
  function emitTerminal(state, output) {
    emit({
      type: 'tool',
      id: 'claude-background-result',
      title: 'Claude 后台终态证据',
      status: state === 'done' ? 'completed' : 'error',
      output,
    })
  }
  function emitLogs(text) {
    if (!text) return
    let delta = ''
    if (!lastLogs) delta = text
    else if (text.startsWith(lastLogs)) delta = text.slice(lastLogs.length)
    else {
      let shared = 0
      const length = Math.min(lastLogs.length, text.length)
      while (shared < length && lastLogs.charCodeAt(shared) === text.charCodeAt(shared)) shared += 1
      delta = `${shared === 0 ? '[claude logs 窗口更新]\n' : ''}${text.slice(shared)}`
    }
    lastLogs = cap(text, MAX_LOG_STATE, true)
    delta = cap(delta, MAX_LOG_DELTA, true)
    if (delta) emit({ type: 'text', text: delta })
  }
  async function readAgents() {
    const result = await runCli(command, ['agents', '--json', '--all'], cwd, {
      timeoutMs: agentsTimeoutMs,
      maxBytes: MAX_STDOUT,
    })
    if (result.error) return { error: `claude agents 失败：${cap(result.error, 300)}` }
    if (result.code !== 0) return { error: `claude agents 退出 ${result.code}：${cap(result.stderr || result.stdout, 500)}` }
    const sessions = parseAgents(result.stdout)
    return sessions ? { sessions } : { error: 'claude agents --json 输出不是 JSON 数组' }
  }
  async function readLogs() {
    if (!backgroundId) return { text: '' }
    const result = await runCli(command, ['logs', backgroundId], cwd, {
      timeoutMs: logsTimeoutMs,
      maxBytes: MAX_LOG_STATE,
      keepTail: true,
    })
    if (result.error) return { error: `claude logs 失败：${cap(result.error, 300)}` }
    if (result.code !== 0) return { error: `claude logs 退出 ${result.code}：${cap(result.stderr, 500)}` }
    return { text: result.stdout }
  }
  async function stopId(id, retry = false) {
    if (!id) return { ok: false, error: '后台 ID 尚未确定，未停止任何会话' }
    if (retry && stopPromise && stopPromiseId === id) await stopPromise.catch(() => {})
    if (retry) {
      stopPromise = null
      stopPromiseId = null
    }
    if (!stopPromise || stopPromiseId !== id) {
      stopPromiseId = id
      stopPromise = runCli(command, ['stop', id], cwd, {
        timeoutMs: 15_000,
        maxBytes: 8 * 1024,
      }).then(result =>
        result.code === 0
          ? { ok: true }
          : { ok: false, error: result.error || `claude stop 退出 ${result.code}` },
      )
    }
    return stopPromise
  }
  async function stopOwn() {
    return stopId(backgroundId)
  }
  async function findNewOwn(baselineIds, timeoutMs) {
    const deadline = Date.now() + timeoutMs
    let lastError = ''
    while (Date.now() < deadline) {
      const result = await readAgents()
      if (result.error) lastError = result.error
      else {
        const matches = selectNewOwn(result.sessions, name, cwd, baselineIds)
        if (matches.length === 1) return { match: matches[0] }
        if (matches.length > 1) {
          return { ambiguous: true, error: `找到 ${matches.length} 个 name/cwd 匹配的新后台会话，拒绝接管；未停止任何会话，需人工处理` }
        }
      }
      await sleep(pollMs)
    }
    return { error: lastError || `未在 claude agents 中找到本任务唯一新后台会话（${name}）` }
  }
  async function recoverOwn(baselineIds, timeoutMs) {
    const found = await findNewOwn(baselineIds, timeoutMs)
    if (!found.match) return { found, stopped: null }
    backgroundId = found.match.id
    const stopped = await stopId(found.match.id)
    cleanupPending = !stopped.ok
    if (stopped.ok) cleanupTried = false
    return { found, stopped }
  }
  function cleanupText(recovery) {
    if (recovery.stopped?.ok) return `已精确停止本任务会话 ${recovery.found.match.id}`
    if (recovery.stopped) return `找到本任务会话但未能确认停止（${recovery.stopped.error || 'unknown'}）`
    if (recovery.found?.ambiguous) return '发现多个本任务候选，未停止任何会话，需人工处理'
    return '未发现本任务会话，未停止任何会话'
  }
  async function cancelResult() {
    const stopped = await stopOwn()
    cleanupPending = !stopped.ok
    if (stopped.ok) cleanupTried = false
    const logs = await readLogs()
    if (!logs.error) emitLogs(logs.text)
    if (!stopped.ok) {
      emitTerminal('cancel-failed', `取消后未能确认停止（${stopped.error || 'unknown'}）；后台会话可能仍在运行，请人工处理`)
      return {
        stopReason: 'unknown',
        error: `取消后未能确认停止（${stopped.error || 'unknown'}）；后台会话可能仍在运行，请人工处理`,
        backgroundId: backgroundId || undefined,
        state: 'unknown',
        evidence: 'claude-bg-logs-only',
      }
    }
    emitTerminal('cancelled', '已取消并 stop 本任务后台会话；这不是成功结果')
    return {
      stopReason: 'cancelled',
      text: cap(lastLogs, MAX_RESULT_TEXT, true),
      backgroundId: backgroundId || undefined,
      state: 'stopped',
      evidence: 'claude-bg-logs-only',
    }
  }
  async function observe() {
    const deadline = Date.now() + observeTimeoutMs
    let missing = 0
    let lastError = ''
    while (true) {
      if (cancelRequested) return cancelResult()
      if (Date.now() >= deadline) {
        const stopped = await stopOwn()
        cleanupPending = !stopped.ok
        if (stopped.ok) cleanupTried = false
        const cleanup = stopped.ok
          ? '已停止本任务后台会话'
          : `未能确认停止（${stopped.error || 'unknown'}）；后台会话可能仍在运行，请人工处理`
        emitTerminal(stopped.ok ? 'timeout' : 'timeout-failed', `观察超时，${cleanup}；这不是成功结果`)
        return {
          stopReason: 'unknown',
          error: `Claude 后台观察超时（${observeTimeoutMs}ms），${cleanup}${lastError ? `；${lastError}` : ''}`,
          backgroundId: backgroundId || undefined,
          state: currentState,
          evidence: 'claude-bg-logs-only',
        }
      }
      const agents = await readAgents()
      if (agents.error) {
        lastError = agents.error
        await sleep(pollMs)
        continue
      }
      const entry = (agents.sessions || []).find(item => item && item.id === backgroundId)
      if (!entry) {
        missing += 1
        if (missing >= 3) {
          return {
            stopReason: 'unknown',
            error: `Claude 后台会话 ${backgroundId} 已从 agents 中消失`,
            backgroundId: backgroundId || undefined,
            state: currentState,
          }
        }
        await sleep(pollMs)
        continue
      }
      missing = 0
      if (entry.name !== name || !samePath(entry.cwd, cwd)) {
        return {
          stopReason: 'unknown',
          error: 'agents 中本任务会话的 name/cwd 不匹配；停止观察，未接管其他会话',
          backgroundId: backgroundId || undefined,
          state: currentState,
        }
      }
      currentState = entry.state || currentState
      if (entry.state === 'blocked') emitWaiting(entry)
      else clearWaiting()
      const logs = await readLogs()
      if (!logs.error) emitLogs(logs.text)
      else lastError = logs.error
      if (entry.state === 'done' || entry.state === 'failed' || entry.state === 'stopped') {
        cleanupPending = false
        const finalLogs = await readLogs()
        if (!finalLogs.error) emitLogs(finalLogs.text)
        clearWaiting('后台会话已结束')
        if (entry.state === 'done') {
          emit({ type: 'text', text: DONE_EVIDENCE_NOTE })
          emitTerminal('done', 'state=done；仅有 claude logs 文本，无结构化成功/失败证明；请人工核对结果')
          return {
            stopReason: 'end_turn',
            text: DONE_EVIDENCE_NOTE,
            backgroundId: backgroundId || undefined,
            sessionId: fullSessionId || undefined,
            state: 'done',
            evidence: 'claude-bg-logs-only',
            note: DONE_EVIDENCE_NOTE,
          }
        }
        if (entry.state === 'failed') {
          emitTerminal('failed', 'state=failed；logs 不是成功证明')
          return {
            stopReason: 'unknown',
            error: cap(lastLogs, MAX_RESULT_TEXT, true) || 'Claude 后台状态 failed',
            backgroundId: backgroundId || undefined,
            state: 'failed',
            evidence: 'claude-bg-logs-only',
          }
        }
        if (cancelRequested) return cancelResult()
        emitTerminal('stopped', 'state=stopped（外部停止）；这不是成功结果')
        return {
          stopReason: 'unknown',
          error: 'Claude 后台会话被外部停止（非本 runner cancel）',
          backgroundId: backgroundId || undefined,
          state: 'stopped',
        }
      }
      if (lastError) lastError = ''
      await sleep(pollMs)
    }
  }
  async function cancel() {
    cancelRequested = true
    if (launchChild) {
      stopTree(launchChild)
      launchChild = null
    }
    if (terminal && !cleanupPending) return
    if (!backgroundId) return
    const retry = terminal && cleanupPending && !cleanupTried
    const stopped = await stopId(backgroundId, retry)
    if (retry) cleanupTried = true
    cleanupPending = !stopped.ok
    if (stopped.ok) cleanupTried = false
  }
  return {
    async run(prompt) {
      if (runStarted) {
        return { stopReason: 'unknown', error: 'claude_background runner 只能执行一次；不自动重启任务' }
      }
      runStarted = true
      if (cancelRequested) {
        return { stopReason: 'cancelled', text: '', state: 'stopped', evidence: 'claude-bg-logs-only' }
      }
      try {
        const baseline = await readAgents()
        if (baseline.error) {
          return { stopReason: 'unknown', error: `启动前无法读取 claude agents 快照；为避免误接管，未启动任务：${baseline.error}` }
        }
        if (cancelRequested) {
          return { stopReason: 'cancelled', text: '', state: 'stopped', evidence: 'claude-bg-logs-only' }
        }
        const baselineIds = new Set(
          (baseline.sessions || []).flatMap(item => [item.id, item.sessionId].filter(value => typeof value === 'string')),
        )
        const args = ['--bg', '--name', name, '--settings', settings, '--', String(prompt)]
        const launched = await runCli(command, args, cwd, {
          timeoutMs: launchTimeoutMs,
          maxBytes: 512 * 1024,
          onChild: child => { launchChild = child },
        })
        launchChild = null
        if (launched.timedOut || launched.code !== 0) {
          const recovery = await recoverOwn(baselineIds, recoverMs)
          const cleanup = cleanupText(recovery)
          if (cancelRequested) {
            return recovery.stopped?.ok
              ? { stopReason: 'cancelled', text: '', backgroundId: recovery.found?.match?.id, state: 'stopped', evidence: 'claude-bg-logs-only' }
              : { stopReason: 'unknown', error: `启动取消后${cleanup}`, backgroundId: recovery.found?.match?.id, evidence: 'claude-bg-logs-only' }
          }
          if (launched.timedOut) {
            return { stopReason: 'unknown', error: `claude --bg 启动超时（${launchTimeoutMs}ms）；${cleanup}；未自动重试` }
          }
          const text = cap(`${launched.stderr}\n${launched.stdout}`, 4_000)
          const base = /Workspace not trusted/i.test(text)
            ? `Workspace not trusted：Claude 需要先在 ${cwd} 的人工终端接受 workspace trust；本 runner 不会自动接受 trust，也不会降级 -p。`
            : `claude --bg 启动失败（exit ${launched.code}）：${text}`
          return { stopReason: 'unknown', error: `${base}；${cleanup}` }
        }
        const found = await findNewOwn(baselineIds, initTimeoutMs)
        if (found.ambiguous) return { stopReason: 'unknown', error: found.error }
        if (!found.match) {
          const recovery = await recoverOwn(baselineIds, recoverMs)
          const cleanup = cleanupText(recovery)
          if (cancelRequested) {
            return recovery.stopped?.ok
              ? { stopReason: 'cancelled', text: '', backgroundId: recovery.found?.match?.id, state: 'stopped', evidence: 'claude-bg-logs-only' }
              : { stopReason: 'unknown', error: `取消后${cleanup}`, backgroundId: recovery.found?.match?.id, evidence: 'claude-bg-logs-only' }
          }
          return { stopReason: 'unknown', error: `${found.error}；${cleanup}` }
        }
        const entry = found.match
        backgroundId = entry.id
        cleanupPending = true
        fullSessionId = typeof entry.sessionId === 'string' ? entry.sessionId : null
        report({
          ...(fullSessionId ? { sessionId: fullSessionId } : {}),
          backgroundId,
        })
        if (cancelRequested) return cancelResult()
        return await observe()
      } catch (error) {
        const stopped = backgroundId ? await stopOwn() : null
        if (stopped) {
          cleanupPending = !stopped.ok
          if (stopped.ok) cleanupTried = false
        }
        const suffix = stopped ? (stopped.ok ? '；已停止本任务会话' : `；未能确认停止（${stopped.error || 'unknown'}）`) : ''
        return {
          stopReason: 'unknown',
          error: `claude_background 异常：${cap(error && (error.stack || error.message) || error, 4_000)}${suffix}`,
          backgroundId: backgroundId || undefined,
        }
      } finally {
        terminal = true
        launchChild = null
        clearWaiting('runner 已结束观察')
      }
    },
    cancel,
    async close() {
      if (terminal && !cleanupPending) return
      await cancel()
    },
  }
}
