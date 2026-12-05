// Claude Code CLI runner —— spawn 用户本机安装的 claude CLI（stream-json 双向协议，无 SDK）。
// argv 与控制消息形状核自 @anthropic-ai/claude-agent-sdk 0.3.x 内部 spawn 逻辑（CLI 2.1.302 同款）：
//   -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool=stdio
// prompt 经 stdin 的 user 消息写入，stdin 保持存活直到 result（提前 end 会让 CLI 空跑退出）；
// 权限走 control_request(can_use_tool) → context.permission（Rust PermissionPolicy 裁决）→ control_response，
// 未知控制子类型一律 error 应答 fail-closed，绝不默认放权。
// 会话上报只是原生 jsonl 记录引用（-p 一次性会话），不是可 attach 的后台会话。

import os from 'node:os'
import path from 'node:path'
import { createLineSplitter, launchCli, stopTree } from './cli_process.mjs'

function pathsFromInput(input, blockedPath) {
  const paths = new Set()
  if (blockedPath) paths.add(blockedPath)
  for (const [key, value] of Object.entries(input || {})) {
    if (!/(?:^|_)(?:file_?path|path|notebook_path|paths|files)$/i.test(key)) continue
    for (const item of Array.isArray(value) ? value : [value]) {
      if (typeof item === 'string') paths.add(item)
    }
  }
  return [...paths]
}

function isWriteTool(name) {
  return /^(?:Write|Edit|MultiEdit|NotebookEdit)$/i.test(name)
}

function errorText(error) {
  if (error instanceof Error) return error.stack || error.message
  return String(error)
}

export async function probe() {
  return { available: true, detail: 'Claude Code CLI stream-json runner（无 SDK）' }
}

export async function createRunner(config, context) {
  const command = config.cliPath || 'claude'
  let child = null
  let cancelled = false
  let reportedSession = false

  function reportSession(sessionId) {
    if (reportedSession || !sessionId || typeof sessionId !== 'string') return
    reportedSession = true
    // Claude Code 原生记录：~/.claude/projects/<cwd 非字母数字→'-'>/<sessionId>.jsonl
    const slug = String(config.cwd || '').replace(/[^a-zA-Z0-9]/g, '-')
    const logPath = path.join(os.homedir(), '.claude', 'projects', slug, `${sessionId}.jsonl`)
    context.session({ sessionId, logPath })
  }

  return {
    async run(prompt) {
      const args = [
        '-p',
        '--input-format', 'stream-json',
        '--output-format', 'stream-json',
        '--verbose',
        '--permission-prompt-tool=stdio',
        '--permission-mode', 'default',
        '--setting-sources', 'user,project,local',
      ]
      child = launchCli(command, args, config.cwd)
      // 进程被杀后 stdin 可能 EPIPE：吞掉错误，终态由 close/error 事件如实给出。
      child.stdin?.on('error', () => {})
      let stderr = ''
      child.stderr?.on('data', chunk => {
        if (stderr.length < 8192) stderr += chunk.toString()
      })
      const state = { finalText: '', stopReason: null, error: null, resultSeen: false }
      // request_id → 取消器：control_cancel_request / runner.cancel 时把待决权限按拒绝收尾。
      const pendingPermissions = new Map()
      const writeMessage = message => {
        if (cancelled || !child?.stdin?.writable) return
        child.stdin.write(`${JSON.stringify(message)}\n`)
      }
      const respondControl = (requestId, response) => {
        writeMessage({ type: 'control_response', response: { subtype: 'success', request_id: requestId, response } })
      }
      const handleControlRequest = async event => {
        const requestId = event.request_id
        const request = event.request || {}
        if (request.subtype !== 'can_use_tool') {
          writeMessage({
            type: 'control_response',
            response: { subtype: 'error', request_id: requestId, error: `不支持的控制请求子类型: ${request.subtype}` },
          })
          return
        }
        let cancelPending
        const cancelledPromise = new Promise(resolve => { cancelPending = () => resolve(false) })
        pendingPermissions.set(requestId, cancelPending)
        let approved = false
        try {
          approved = await Promise.race([
            context.permission(
              request.tool_use_id || requestId,
              request.title || `${request.tool_name}: ${request.decision_reason || '请求工具权限'}`,
              pathsFromInput(request.input, request.blocked_path),
              isWriteTool(request.tool_name) || Boolean(request.blocked_path),
            ),
            cancelledPromise,
          ])
        } catch {
          approved = false
        }
        pendingPermissions.delete(requestId)
        if (cancelled) approved = false
        respondControl(requestId, approved
          ? { behavior: 'allow', updatedInput: request.input }
          : { behavior: 'deny', message: '用户或工作区权限策略拒绝了此工具调用' })
      }
      const mapEvent = event => {
        if (!event || typeof event !== 'object') return
        if (event.session_id) reportSession(event.session_id)
        if (event.type === 'control_request') {
          void handleControlRequest(event)
          return
        }
        if (event.type === 'control_cancel_request') {
          pendingPermissions.get(event.request_id)?.()
          pendingPermissions.delete(event.request_id)
          return
        }
        if (event.type === 'assistant') {
          for (const block of event.message?.content || []) {
            if (block.type === 'text' && block.text) {
              state.finalText += block.text
              context.emit({ type: 'text', text: block.text })
            }
            if (block.type === 'tool_use') {
              context.emit({ type: 'tool', id: block.id, title: block.name, status: 'running', input: block.input })
            }
          }
          return
        }
        if (event.type === 'user') {
          for (const block of event.message?.content || []) {
            if (block.type !== 'tool_result') continue
            const output = typeof block.content === 'string'
              ? block.content
              : (block.content || []).map(part => part?.text || '').join('')
            context.emit({
              type: 'tool',
              id: block.tool_use_id,
              title: '工具结果',
              status: block.is_error ? 'error' : 'completed',
              output,
            })
          }
          return
        }
        if (event.type === 'result') {
          state.resultSeen = true
          if (event.subtype === 'success' && !event.is_error) {
            state.finalText = event.result || state.finalText
            state.stopReason = 'end_turn'
          } else {
            state.stopReason = event.subtype === 'error_max_turns' ? 'max_turn_requests' : 'unknown'
            state.error = (event.errors || []).join('\n') || event.result || event.subtype || 'unknown'
          }
          // result 已到手：结束 stdin 让 CLI 正常退出（stream-json 输入模式默认等待后续输入）。
          child.stdin?.end()
        }
      }
      const done = new Promise(resolve => {
        child.once('error', error => {
          state.error = errorText(error)
          resolve(null)
        })
        child.once('close', code => resolve(code))
      })
      const lines = createLineSplitter(line => {
        try {
          mapEvent(JSON.parse(line))
        } catch {
          // 非 JSON 行（banner/进度）不视为错误，忽略
        }
      })
      child.stdout?.on('data', chunk => lines.push(chunk))
      // stdin 存活：prompt 作为 user 消息写入，不 end（避免 CLI 空跑）。
      writeMessage({
        type: 'user',
        session_id: '',
        message: { role: 'user', content: [{ type: 'text', text: prompt }] },
        parent_tool_use_id: null,
      })
      const exitCode = await done
      for (const cancelPending of pendingPermissions.values()) cancelPending()
      pendingPermissions.clear()
      if (cancelled) return { stopReason: 'cancelled', text: state.finalText }
      if (lines.overflowed()) {
        return { stopReason: 'unknown', error: 'claude 单行输出超过 2MB，已丢弃，本次任务按失败处理' }
      }
      if (!state.resultSeen) {
        return {
          stopReason: 'unknown',
          error: state.error || `claude 未返回 result 即退出（退出码 ${exitCode}）：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      if (state.stopReason !== 'end_turn') {
        return { stopReason: state.stopReason, error: state.error || stderr.slice(0, 2000) }
      }
      // result success 后仍可能非 0 退出（如收尾崩溃）：不得虚报成功。
      if (exitCode !== 0) {
        return {
          stopReason: 'unknown',
          error: `claude 已返回 result success 但进程异常退出（退出码 ${exitCode}）：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      return { stopReason: 'end_turn', text: state.finalText }
    },
    async cancel() {
      cancelled = true
      stopTree(child)
    },
    async close() {
      stopTree(child)
    },
  }
}