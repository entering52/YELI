// Codex CLI runner —— spawn 用户本机安装的 codex CLI（exec --experimental-json，无 SDK）。
// argv 与事件形状核自 @openai/codex-sdk 0.164.x 内部 CodexExec：prompt 经 stdin 写入后 end，
// stdout 为 JSONL（thread.started / item.completed / turn.completed / turn.failed / error）。
// vendor 目录里的 codex.exe 不算安装——只认 config.cliPath（Rust find_cli）或 PATH 上的 codex。

import { createLineSplitter, launchCli, stopTree } from './cli_process.mjs'

const toolTypes = new Set(['command_execution', 'file_change', 'mcp_tool_call', 'web_search'])

function toolTitle(item) {
  if (item.type === 'command_execution') return item.command
  if (item.type === 'file_change') return `修改 ${item.changes.map(change => change.path).join(', ')}`
  if (item.type === 'mcp_tool_call') return `${item.server}/${item.tool}`
  return item.query || item.type
}

function errorText(error) {
  if (error instanceof Error) return error.stack || error.message
  return String(error)
}

export async function probe() {
  return { available: true, detail: 'Codex CLI exec --experimental-json runner（无 SDK）' }
}

export async function createRunner(config, context) {
  const command = config.cliPath || 'codex'
  let child = null
  let cancelled = false
  let reportedSession = false

  function reportSession(id) {
    if (reportedSession || !id || typeof id !== 'string') return
    reportedSession = true
    context.session({ sessionId: id })
  }

  return {
    async run(prompt) {
      const args = [
        'exec', '--experimental-json',
        '--sandbox', 'workspace-write',
        '--cd', config.cwd,
        '--skip-git-repo-check',
        '--config', 'approval_policy="never"',
      ]
      child = launchCli(command, args, config.cwd)
      child.stdin?.on('error', () => {})
      let stderr = ''
      child.stderr?.on('data', chunk => {
        if (stderr.length < 8192) stderr += chunk.toString()
      })
      const state = { finalText: '', stopReason: null, error: null }
      const mapEvent = event => {
        if (!event || typeof event !== 'object') return
        if (event.type === 'thread.started') reportSession(event.thread_id)
        if (event.type === 'item.completed') {
          const item = event.item
          if (item.type === 'agent_message') {
            state.finalText = item.text
            context.emit({ type: 'text', text: item.text })
          }
          if (toolTypes.has(item.type)) {
            context.emit({
              type: 'tool',
              id: item.id,
              title: toolTitle(item),
              status: item.status === 'failed' ? 'error' : 'completed',
              input: item.type === 'mcp_tool_call' ? item.arguments : undefined,
              output: item.aggregated_output ?? item.output ?? item.error,
            })
          }
          if (item.type === 'error') {
            state.stopReason = 'unknown'
            state.error = item.message
          }
        }
        if (event.type === 'turn.completed' && !state.stopReason) state.stopReason = 'end_turn'
        if (event.type === 'turn.failed') {
          state.stopReason = 'unknown'
          state.error = event.error?.message || 'Codex 回合失败'
        }
        if (event.type === 'error') {
          state.stopReason = 'unknown'
          state.error = event.message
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
      // prompt 经 stdin（SDK 同款）：避免超长 prompt 与命令行元字符问题。
      if (child.stdin?.writable) {
        child.stdin.write(prompt)
        child.stdin.end()
      }
      const exitCode = await done
      if (cancelled) return { stopReason: 'cancelled', text: state.finalText }
      if (lines.overflowed()) {
        return { stopReason: 'unknown', error: 'codex 单行输出超过 2MB，已丢弃，本次任务按失败处理' }
      }
      if (state.stopReason === 'unknown' || state.error) {
        return { stopReason: 'unknown', error: state.error || stderr.slice(0, 2000) }
      }
      if (!state.stopReason) {
        return {
          stopReason: 'unknown',
          error: `Codex 事件流在回合完成前结束（退出码 ${exitCode}）：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      // turn.completed 后仍可能非 0 退出：不得虚报成功。
      if (exitCode !== 0) {
        return {
          stopReason: 'unknown',
          error: `codex 已报告回合完成但进程异常退出（退出码 ${exitCode}）：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      return { stopReason: state.stopReason, text: state.finalText }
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