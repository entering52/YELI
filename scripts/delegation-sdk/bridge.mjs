import readline from 'node:readline'

const agentModule = {
  opencode: './runners/opencode.mjs',
  claude: './runners/claude.mjs',
  codex: './runners/codex.mjs',
  deepseek: './runners/deepseek.mjs',
  qoder: './runners/streamcli.mjs',
  trae: './runners/streamcli.mjs',
  workbuddy: './runners/streamcli.mjs',
  pi: './runners/pi.mjs',
}

export function emit(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`)
}

function errorMessage(error) {
  return error instanceof Error ? error.stack || error.message : String(error)
}

async function main() {
  // 宿主强杀竞态下 stdout 可能 EPIPE：吞掉错误，终态以已发出的事件为准。
  process.stdout.on('error', () => {})
  const probeAgent = process.argv[2] === '--probe' ? process.argv[3] : null
  const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
  const pendingPermissions = new Map()
  let runner = null
  let promptStarted = false
  let promptTask = null
  let failed = false
  let readySent = false
  let pendingSession = null
  let closing = false
  let inflight = null

  const reportSession = info => {
    if (!info || typeof info !== 'object') return
    const event = { type: 'session', ...info }
    // createRunner 可能先建原生会话（opencode）；ready 之前的事件会被 Rust 就绪等待消费，
    // 因此暂存并在 ready 后立即补发，保证 ProcessManager 的事件 sink 能收到。
    if (readySent) emit(event)
    else pendingSession = event
  }

  if (probeAgent) {
    const modulePath = agentModule[probeAgent]
    if (!modulePath) throw new Error(`未知 agent: ${probeAgent}`)
    const module = await import(modulePath)
    emit({ type: 'probe', agent: probeAgent, ...(await module.probe()) })
    input.close()
    return
  }

  const rejectPendingPermissions = () => {
    for (const resolve of pendingPermissions.values()) resolve(false)
    pendingPermissions.clear()
  }
  const cancel = async () => {
    rejectPendingPermissions()
    await runner?.cancel()
    // 无 prompt 任务的 cancel：没有 result 可等，直接收尾退出，
    // 否则宿主 shutdown 的有界自然退出等待会空转到超时才强杀。
    if (!promptStarted) {
      closing = true
      await runner?.close().catch(() => {})
      input.close()
    }
  }
  const closed = new Promise(resolve => input.once('close', resolve))
  input.on('close', () => {
    rejectPendingPermissions()
    void runner?.cancel()
  })

  input.on('line', line => {
    if (!line.trim() || failed) return
    const handle = async () => {
      const message = JSON.parse(line)
      if (message.type === 'permission_result') {
        pendingPermissions.get(message.id)?.(Boolean(message.approved))
        pendingPermissions.delete(message.id)
        return
      }
      if (message.type === 'cancel') {
        await cancel()
        return
      }
      if (message.type === 'init') {
        if (runner || !agentModule[message.agent]) throw new Error('无效或重复的初始化请求')
        if (message.agent === 'deepseek' && message.approvalMode === 'ask') {
          throw new Error('DeepSeek dsh headless 没有权限确认回调；确认写入模式下已 fail-closed 拒绝委托')
        }
        const useClaudeBackground = message.agent === 'claude' && message.approvalMode !== 'ask'
        const module = await import(useClaudeBackground ? './runners/claude_background.mjs' : agentModule[message.agent])
        if (useClaudeBackground) {
          const capability = await module.canUseBackground(message)
          if (!capability.available) throw new Error(`Claude 原生后台委托不可用：${capability.reason}`)
        }
        runner = await module.createRunner(message, {
          emit,
          // 原生会话引用上报（opencode sessionID / claude session_id / codex thread_id）。
          // 只传 id/路径/回环地址，绝不传可执行命令——打开方式由 Rust 白名单推导。
          session: reportSession,
          async permission(id, title, paths = [], write = false) {
            emit({ type: 'permission', id, title, paths, write })
            return new Promise(resolve => pendingPermissions.set(id, resolve))
          },
        })
        // init 进行中被 cancel：runner 刚建好就要收尾，不得再发 ready 留活进程。
        if (closing) {
          await runner.close().catch(() => {})
          return
        }
        if (typeof runner.sessionInfo === 'function') {
          reportSession(await runner.sessionInfo())
        }
        emit({ type: 'ready' })
        readySent = true
        if (pendingSession) emit(pendingSession)
        pendingSession = null
        return
      }
      if (message.type === 'prompt') {
        if (!runner || promptStarted) throw new Error('委托进程尚未就绪或已执行 prompt')
        promptStarted = true
        promptTask = (async () => {
          let result
          try {
            result = await runner.run(message.text)
          } catch (error) {
            result = { stopReason: 'unknown', error: errorMessage(error) }
          }
          // 先 close 再报 result：原生清理（claude stop / opencode serve 拆除）必须先完成，
          // 否则宿主收到 result 就杀桥，会遗留后台会话或 serve 进程。清理失败按失败收尾。
          try {
            await runner.close()
          } catch (error) {
            const cleanup = `runner 清理失败: ${errorMessage(error)}`
            result = { stopReason: 'unknown', error: result.error ? `${result.error}\n${cleanup}` : cleanup }
          }
          try {
            emit({ type: 'result', ...result })
          } finally {
            input.close()
          }
        })()
      }
    }
    inflight = handle()
    inflight.catch(async error => {
      if (failed) return
      failed = true
      emit({ type: 'fatal', error: errorMessage(error) })
      process.exitCode = 1
      await runner?.close().catch(() => {})
      input.close()
    })
  })

  await closed
  if (promptTask) await promptTask
  else if (inflight) await inflight.catch(() => {})
}

main().catch(error => {
  emit({ type: 'fatal', error: errorMessage(error) })
  process.exitCode = 1
})
