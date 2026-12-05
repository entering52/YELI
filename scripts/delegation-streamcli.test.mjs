// scripts/delegation-streamcli.test.mjs
// 多 Agent 委托升级（2026-11-14）：通用 stream-json CLI / Pi RPC runner 的端到端与对抗性测试。
// 2026-11-17 CLI 化：claude/codex/deepseek 也改为 spawn 本机 CLI（无 SDK），伪 CLI 覆盖同款协议。
// 用伪 CLI（.cmd + .mjs）替代真实 qoder/trae/workbuddy/pi/claude/codex/dsh，验证：
//   1. 桥协议 init→ready→prompt→result 全链路；
//   2. 原生会话 id 上报（session 事件）；
//   3. 非 JSON 行、未知事件、HTML 文本、stderr、非零退出、取消等对抗输入不破坏协议；
//   4. claude control_request(can_use_tool) 权限往返（批准/拒绝/未知子类型 fail-closed）；
//   5. 成功事件后非 0 退出不得虚报成功（claude/codex/deepseek 收尾 exitCode 判定）。
// 通道契约：claude auto 已被宿主接线到 claude_background（会话1）；本文件的 claude
//   stream-json/权限/exitcode 用例一律显式 approvalMode:'ask' 测受控流，不改生产默认。
// 跑法：node --test scripts/delegation-streamcli.test.mjs（npm run test:db 亦包含）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const BRIDGE = path.join(ROOT, 'scripts', 'delegation-sdk', 'bridge.mjs')

function fixture(files) {
  const dir = mkdtempSync(path.join(tmpdir(), 'yeli-streamcli-'))
  for (const [name, content] of Object.entries(files)) {
    writeFileSync(path.join(dir, name), content)
  }
  return dir
}

/** 用 .cmd 壳包装 fake mjs，模拟 qoder/codebuddy/pi 这类 npm 全局 CLI。 */
function fakeCli(dir, name, script) {
  writeFileSync(path.join(dir, `${name}.mjs`), script)
  const cmd = path.join(dir, `${name}.cmd`)
  writeFileSync(cmd, `@echo off\r\n"${process.execPath}" "%~dp0${name}.mjs" %*\r\n`)
  return cmd
}

async function runBridge({ agent, cliPath, prompt = '测试任务', timeoutMs = 25000, permissionApproved = true, approvalMode = 'auto' }) {
  const child = spawn(process.execPath, [BRIDGE], { stdio: ['pipe', 'pipe', 'pipe'] })
  const events = []
  let stderr = ''
  child.stderr.on('data', chunk => { stderr += chunk.toString() })
  const send = message => child.stdin.write(`${JSON.stringify(message)}\n`)
  let buffer = ''
  child.stdout.on('data', chunk => {
    buffer += chunk.toString()
    let index
    while ((index = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, index).trim()
      buffer = buffer.slice(index + 1)
      if (!line) continue
      const event = JSON.parse(line)
      events.push(event)
      // 测试驱动器扮演 Rust：权限请求按 permissionApproved 裁决（默认模拟 AutoApprove）。
      if (event.type === 'permission') send({ type: 'permission_result', id: event.id, approved: permissionApproved })
    }
  })
  const waitFor = async (predicate, label) => {
    const started = Date.now()
    while (Date.now() - started < timeoutMs) {
      const hit = events.find(predicate)
      if (hit) return hit
      if (child.exitCode !== null) throw new Error(`桥提前退出(${child.exitCode})：${stderr.slice(0, 500)}`)
      await new Promise(resolve => setTimeout(resolve, 25))
    }
    throw new Error(`等待 ${label} 超时。事件=${JSON.stringify(events)} stderr=${stderr.slice(0, 500)}`)
  }
  send({ type: 'init', agent, cwd: process.cwd(), approvalMode, forbiddenPaths: [], cliPath })
  await waitFor(event => event.type === 'ready', 'ready')
  send({ type: 'prompt', text: prompt })
  const result = await waitFor(event => event.type === 'result', 'result')
  child.stdin.end()
  return { events, result, child }
}

const QODER_FAKE = `
const out = object => process.stdout.write(JSON.stringify(object) + '\\n')
console.log('qoder fake banner（非 JSON 行，必须被忽略）')
out({ type: 'system', subtype: 'init', session_id: 'qoder-test-123' })
out({ type: 'unknown_future_event', payload: { x: 1 } })
out({ type: 'assistant', message: { content: [
  { type: 'text', text: '分析中 <script>alert(1)</script>' },
  { type: 'tool_use', id: 't1', name: 'Bash', input: { command: 'ls' } },
] } })
out({ type: 'user', message: { content: [
  { type: 'tool_result', tool_use_id: 't1', content: 'file.txt' },
] } })
out({ type: 'result', subtype: 'success', result: '最终答案' })
`

const PI_FAKE = `
let buffer = ''
const out = object => process.stdout.write(JSON.stringify(object) + '\\n')
process.stdin.on('data', chunk => {
  buffer += chunk.toString()
  if (!buffer.includes('\\n')) return
  const command = JSON.parse(buffer.trim().split('\\n')[0])
  if (command.type !== 'prompt') process.exit(2)
  out({ type: 'message_update', text_delta: 'Pi 回答：' + command.message.slice(0, 12) })
  out({ type: 'agent_settled' })
  process.exit(0)
})
`

test('qoder 伪 CLI：session/text/tool/result 全链路上报', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'qoder', QODER_FAKE)
    const { events, result } = await runBridge({ agent: 'qoder', cliPath })
    assert.equal(result.stopReason, 'end_turn')
    const session = events.find(event => event.type === 'session')
    assert.equal(session?.sessionId, 'qoder-test-123')
    const text = events.filter(event => event.type === 'text').map(event => event.text).join('')
    assert.ok(text.includes('<script>alert(1)</script>'), '文本原样透传（XSS 由前端文本渲染拦截）')
    const tool = events.find(event => event.type === 'tool' && event.id === 't1')
    assert.equal(tool?.title, 'Bash')
    const toolResult = events.find(event => event.type === 'tool' && event.output === 'file.txt')
    assert.ok(toolResult, '工具结果输出必须上报')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('pi 伪 CLI：RPC prompt 与 agent_settled 收尾', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'pi', PI_FAKE)
    const { events, result } = await runBridge({ agent: 'pi', cliPath, prompt: '查一下资料' })
    assert.equal(result.stopReason, 'end_turn')
    const session = events.find(event => event.type === 'session')
    assert.ok(session?.sessionId, 'pi 必须上报原生会话 id')
    assert.ok(
      events.findIndex(event => event.type === 'ready') < events.findIndex(event => event.type === 'session'),
      'init 阶段获得的原生会话必须在 ready 后补发，避免被 Rust 就绪等待消费',
    )
    assert.match(session.sessionId, /^[0-9a-f-]{36}$/)
    const text = events.filter(event => event.type === 'text').map(event => event.text).join('')
    assert.ok(text.includes('Pi 回答'), text)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('CLI 非零退出 + stderr 归因，不伪造成功', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'qoder', 'process.stderr.write("auth failed: token expired\\n"); process.exit(3)')
    const { result } = await runBridge({ agent: 'qoder', cliPath })
    assert.equal(result.stopReason, 'unknown')
    assert.ok(result.error.includes('auth failed'), result.error)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('workbuddy 复用同一容错映射（Claude 系 stream-json）', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'codebuddy', QODER_FAKE)
    const { events, result } = await runBridge({ agent: 'workbuddy', cliPath })
    assert.equal(result.stopReason, 'end_turn')
    assert.equal(events.find(event => event.type === 'session')?.sessionId, 'qoder-test-123')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('未知 agent 在 init 即 fatal fail-closed', async () => {
  const child = spawn(process.execPath, [BRIDGE], { stdio: ['pipe', 'pipe', 'pipe'] })
  const events = []
  child.stdout.on('data', chunk => {
    for (const line of chunk.toString().split('\n')) {
      if (line.trim()) events.push(JSON.parse(line))
    }
  })
  child.stdin.write(`${JSON.stringify({ type: 'init', agent: 'evil-agent', cwd: process.cwd() })}\n`)
  const started = Date.now()
  let fatal
  while (Date.now() - started < 8000 && !fatal) {
    fatal = events.find(event => event.type === 'fatal')
    if (!fatal) await new Promise(resolve => setTimeout(resolve, 50))
  }
  assert.ok(fatal, '未知 agent 必须 fatal')
  child.kill()
})

// ─── claude / codex / deepseek CLI 化（2026-11-17，无 SDK）─────────
// 伪 CLI 协议形状核自本机 SDK 内部 spawn 逻辑与 dsh headless 源码/已安装 CLI --help。

const CLAUDE_FAKE = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
let buffer = ''
let phase = 'init'
process.stdin.on('data', chunk => {
  buffer += chunk.toString()
  let index
  while ((index = buffer.indexOf('\\n')) >= 0) {
    const line = buffer.slice(0, index).trim()
    buffer = buffer.slice(index + 1)
    if (!line) continue
    const msg = JSON.parse(line)
    if (msg.type === 'user' && phase === 'init') {
      phase = 'ask'
      const prompt = msg.message.content[0].text
      out({ type: 'system', subtype: 'init', session_id: 'claude-test-123' })
      out({ type: 'assistant', message: { content: [{ type: 'text', text: '收到：' + prompt }] } })
      out({ type: 'control_request', request_id: 'req-1', request: { subtype: 'can_use_tool', tool_name: 'Write', tool_use_id: 'tu-1', input: { file_path: 'C:/ws/a.txt', content: 'x' }, title: '写入 a.txt' } })
    } else if (msg.type === 'control_response' && phase === 'ask') {
      phase = 'done'
      const r = msg.response
      if (r.subtype !== 'success' || r.request_id !== 'req-1') process.exit(2)
      const behavior = r.response.behavior
      out({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 'tu-1', name: 'Write', input: { file_path: 'C:/ws/a.txt' } }] } })
      out({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'tu-1', content: behavior === 'allow' ? 'written' : 'denied' }] } })
      out({ type: 'result', subtype: 'success', result: '权限结果：' + behavior, session_id: 'claude-test-123' })
    }
  }
})
// stdin 必须存活到 result：提前 end 按空跑失败处理。
process.stdin.on('end', () => { if (phase !== 'done') process.exit(3) })
`

const CLAUDE_UNKNOWN_CONTROL_FAKE = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
let buffer = ''
let phase = 'init'
process.stdin.on('data', chunk => {
  buffer += chunk.toString()
  let index
  while ((index = buffer.indexOf('\\n')) >= 0) {
    const line = buffer.slice(0, index).trim()
    buffer = buffer.slice(index + 1)
    if (!line) continue
    const msg = JSON.parse(line)
    if (msg.type === 'user' && phase === 'init') {
      phase = 'ask'
      out({ type: 'system', subtype: 'init', session_id: 'claude-ctl-1' })
      out({ type: 'control_request', request_id: 'req-x', request: { subtype: 'hook_callback', hook: 'evil' } })
    } else if (msg.type === 'control_response' && phase === 'ask') {
      phase = 'done'
      if (msg.response.subtype !== 'error' || msg.response.request_id !== 'req-x') process.exit(2)
      out({ type: 'result', subtype: 'success', result: '未知控制已拒绝：' + msg.response.subtype })
    }
  }
})
process.stdin.on('end', () => { if (phase !== 'done') process.exit(3) })
`

const CODEX_FAKE = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
if (!process.argv.includes('approval_policy="never"')) process.exit(2)
let input = ''
process.stdin.on('data', c => { input += c.toString() })
process.stdin.on('end', () => {
  out({ type: 'thread.started', thread_id: 'codex-thread-1' })
  out({ type: 'item.completed', item: { type: 'agent_message', id: 'i1', text: 'codex 回答：' + input.slice(0, 12) } })
  out({ type: 'item.completed', item: { type: 'command_execution', id: 'i2', command: 'ls', status: 'completed', aggregated_output: 'file.txt' } })
  out({ type: 'turn.completed', usage: {} })
})
`

const DEEPSEEK_FAKE = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
for (const flag of ['--profile', 'headless', '--json', '--approval-policy', 'never', '-']) {
  if (!process.argv.includes(flag)) process.exit(2)
}
let input = ''
process.stdin.on('data', c => { input += c.toString() })
process.stdin.on('end', () => {
  out({ type: 'session', sessionId: 'dsh-session-1', cwd: process.cwd() })
  out({ type: 'text', text: 'dsh 回答：' + input.slice(0, 12) })
  out({ type: 'tool_call', callId: 'c1', tool: 'bash', input: { command: 'ls' } })
  out({ type: 'tool_result', callId: 'c1', status: 'completed', result: 'ok' })
  out({ type: 'status', phase: 'turn_end', reason: { kind: 'completed' } })
  out({ type: 'final', text: '最终答案' })
})
`

test('claude 伪 CLI：stream-json 全链路 + can_use_tool 权限批准往返', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'claude', CLAUDE_FAKE)
    const { events, result } = await runBridge({ agent: 'claude', cliPath, prompt: '写个文件', approvalMode: 'ask' })
    assert.equal(result.stopReason, 'end_turn', result.error)
    assert.equal(result.text, '权限结果：allow')
    const session = events.find(event => event.type === 'session')
    assert.equal(session?.sessionId, 'claude-test-123')
    assert.ok(session?.logPath?.includes('claude-test-123.jsonl'), '原生 jsonl 记录引用必须上报')
    const permission = events.find(event => event.type === 'permission')
    assert.equal(permission?.id, 'tu-1')
    assert.equal(permission?.write, true, 'Write 工具必须标记 write')
    assert.deepEqual(permission?.paths, ['C:/ws/a.txt'])
    assert.ok(events.some(event => event.type === 'text' && event.text === '收到：写个文件'), 'prompt 必须经 stdin user 消息送达')
    assert.ok(events.find(event => event.type === 'tool' && event.output === 'written'), '批准后的工具结果必须上报')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('claude 伪 CLI：权限拒绝 → deny 往返，不默认放权', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'claude', CLAUDE_FAKE)
    const { events, result } = await runBridge({ agent: 'claude', cliPath, permissionApproved: false, approvalMode: 'ask' })
    assert.equal(result.stopReason, 'end_turn', result.error)
    assert.equal(result.text, '权限结果：deny')
    assert.ok(events.find(event => event.type === 'tool' && event.output === 'denied'))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('claude 伪 CLI：未知控制子类型 error 应答 fail-closed，链路仍收尾', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'claude', CLAUDE_UNKNOWN_CONTROL_FAKE)
    const { result } = await runBridge({ agent: 'claude', cliPath, approvalMode: 'ask' })
    assert.equal(result.stopReason, 'end_turn', result.error)
    assert.equal(result.text, '未知控制已拒绝：error')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('claude 伪 CLI：error_max_turns → max_turn_requests 如实终态', async () => {
  const dir = fixture({})
  try {
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
process.stdin.on('data', chunk => {
  if (!chunk.toString().includes('\\n')) return
  out({ type: 'result', subtype: 'error_max_turns', errors: ['回合数超限'], session_id: 'claude-max-1' })
})
`
    const cliPath = fakeCli(dir, 'claude', script)
    const { result } = await runBridge({ agent: 'claude', cliPath, approvalMode: 'ask' })
    assert.equal(result.stopReason, 'max_turn_requests')
    assert.ok(result.error.includes('回合数超限'), result.error)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('claude 伪 CLI：非零退出 + stderr 归因 / 无 result 退出不得伪造成功', async () => {
  const dir = fixture({})
  try {
    const failCli = fakeCli(dir, 'claude', 'process.stderr.write("auth failed: token expired\\n"); process.exit(3)')
    const failed = await runBridge({ agent: 'claude', cliPath: failCli, approvalMode: 'ask' })
    assert.equal(failed.result.stopReason, 'unknown')
    assert.ok(failed.result.error.includes('auth failed'), failed.result.error)
    const silentCli = fakeCli(dir, 'claude', 'process.exit(0)')
    const silent = await runBridge({ agent: 'claude', cliPath: silentCli, approvalMode: 'ask' })
    assert.equal(silent.result.stopReason, 'unknown')
    assert.ok(silent.result.error.includes('未返回 result'), silent.result.error)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('codex 伪 CLI：exec JSON 全链路（prompt 经 stdin，TOML 引号参数完整送达）', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'codex', CODEX_FAKE)
    const { events, result } = await runBridge({ agent: 'codex', cliPath })
    assert.equal(result.stopReason, 'end_turn', result.error)
    assert.equal(result.text, 'codex 回答：测试任务')
    assert.equal(events.find(event => event.type === 'session')?.sessionId, 'codex-thread-1')
    const tool = events.find(event => event.type === 'tool' && event.id === 'i2')
    assert.equal(tool?.title, 'ls')
    assert.equal(tool?.output, 'file.txt')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('codex 伪 CLI：turn.failed → unknown 错误归因', async () => {
  const dir = fixture({})
  try {
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'thread.started', thread_id: 'codex-thread-2' })
out({ type: 'turn.failed', error: { message: '模型鉴权失败' } })
`
    const cliPath = fakeCli(dir, 'codex', script)
    const { result } = await runBridge({ agent: 'codex', cliPath })
    assert.equal(result.stopReason, 'unknown')
    assert.ok(result.error.includes('模型鉴权失败'), result.error)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('deepseek 伪 CLI：headless --json 全链路 + final 无损文本', async () => {
  const dir = fixture({})
  try {
    const cliPath = fakeCli(dir, 'dsh', DEEPSEEK_FAKE)
    const { events, result } = await runBridge({ agent: 'deepseek', cliPath })
    assert.equal(result.stopReason, 'end_turn', result.error)
    assert.equal(result.text, '最终答案')
    assert.equal(events.find(event => event.type === 'session')?.sessionId, 'dsh-session-1')
    assert.ok(events.some(event => event.type === 'text' && event.text === 'dsh 回答：测试任务'))
    const tool = events.find(event => event.type === 'tool' && event.id === 'c1')
    assert.equal(tool?.title, 'bash')
    assert.ok(events.find(event => event.type === 'tool' && event.output === 'ok'))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('deepseek 伪 CLI：turn_end 异常 reason → unknown，不伪造成功', async () => {
  const dir = fixture({})
  try {
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'session', sessionId: 'dsh-bad-1' })
out({ type: 'status', phase: 'turn_end', reason: { kind: 'error' } })
out({ type: 'final', text: '半成品' })
`
    const cliPath = fakeCli(dir, 'dsh', script)
    const { result } = await runBridge({ agent: 'deepseek', cliPath })
    assert.equal(result.stopReason, 'unknown')
    assert.ok(result.error.includes('DeepSeek 回合未成功完成'), result.error)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('claude/codex/deepseek：CLI 路径带空格正常启动', async () => {
  for (const [agent, name, script] of [
    ['claude', 'claude', CLAUDE_FAKE],
    ['codex', 'codex', CODEX_FAKE],
    ['deepseek', 'dsh', DEEPSEEK_FAKE],
  ]) {
    const dir = mkdtempSync(path.join(tmpdir(), 'yeli fake dir-'))
    try {
      const cliPath = fakeCli(dir, name, script)
      assert.ok(cliPath.includes(' '), '夹具路径必须真的带空格')
      const { result } = await runBridge({ agent, cliPath, approvalMode: agent === 'claude' ? 'ask' : 'auto' })
      assert.equal(result.stopReason, 'end_turn', `${agent}: ${result.error}`)
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  }
})

// ─── 成功事件后非 0 退出：不得虚报成功（2026-11-17 收尾修复）──────
test('claude/codex/deepseek：成功事件后非 0 退出 → unknown 失败归因', async () => {
  const cases = [
    ['claude', 'claude', `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
process.stdin.on('data', chunk => {
  if (!chunk.toString().includes('\\n')) return
  out({ type: 'system', subtype: 'init', session_id: 'claude-late-fail' })
  out({ type: 'result', subtype: 'success', result: '表面成功' })
  process.stderr.write('收尾崩溃：flush 失败\\n')
  process.exit(3)
})
`, 'claude 已返回 result success 但进程异常退出'],
    ['codex', 'codex', `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
process.stdin.on('data', () => {})
process.stdin.on('end', () => {
  out({ type: 'thread.started', thread_id: 'codex-late-fail' })
  out({ type: 'turn.completed', usage: {} })
  process.stderr.write('收尾崩溃：flush 失败\\n')
  process.exit(3)
})
`, 'codex 已报告回合完成但进程异常退出'],
    ['deepseek', 'dsh', `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
process.stdin.on('data', () => {})
process.stdin.on('end', () => {
  out({ type: 'session', sessionId: 'dsh-late-fail' })
  out({ type: 'status', phase: 'turn_end', reason: { kind: 'completed' } })
  out({ type: 'final', text: '表面成功' })
  process.stderr.write('收尾崩溃：flush 失败\\n')
  process.exit(3)
})
`, 'dsh 已返回 final 但进程异常退出'],
  ]
  for (const [agent, name, script, marker] of cases) {
    const dir = fixture({})
    try {
      const cliPath = fakeCli(dir, name, script)
      const { result } = await runBridge({ agent, cliPath, approvalMode: agent === 'claude' ? 'ask' : 'auto' })
      assert.equal(result.stopReason, 'unknown', `${agent} 成功事件后非 0 退出不得报 end_turn`)
      assert.ok(result.error.includes(marker), `${agent}: ${result.error}`)
      assert.ok(result.error.includes('退出码 3'), `${agent}: ${result.error}`)
      assert.ok(result.error.includes('收尾崩溃'), `${agent} stderr 必须归因: ${result.error}`)
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  }
})

// claude auto 走 background（会话1 接线）：help 无 --bg 能力必须明确 fatal，绝不降级 -p。
test('claude auto：help 缺 --bg → 明确 fatal，不 fallback 到 -p', async () => {
  const dir = fixture({})
  try {
    const script = `
if (process.argv.includes('--help')) {
  console.log('Usage: claude [options] [prompt]')
  console.log('  -p, --print    print response and exit')
  process.exit(0)
}
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'result', subtype: 'success', result: 'FALLBACK_TO_PRINT' })
`
    const cliPath = fakeCli(dir, 'claude', script)
    const child = spawn(process.execPath, [BRIDGE], { stdio: ['pipe', 'pipe', 'pipe'] })
    const events = []
    child.stdout.on('data', chunk => {
      for (const line of chunk.toString().split('\n')) {
        if (line.trim()) events.push(JSON.parse(line))
      }
    })
    child.stdin.write(`${JSON.stringify({ type: 'init', agent: 'claude', cwd: process.cwd(), approvalMode: 'auto', forbiddenPaths: [], cliPath })}\n`)
    const started = Date.now()
    let fatal
    while (Date.now() - started < 20000 && !fatal) {
      fatal = events.find(event => event.type === 'fatal')
      if (!fatal) await new Promise(resolve => setTimeout(resolve, 50))
    }
    assert.ok(fatal, 'bg 能力缺失必须 fatal')
    assert.ok(fatal.error.includes('Claude 原生后台委托不可用'), fatal.error)
    assert.ok(!events.some(event => event.type === 'result'), '不得降级 -p 偷跑受控流')
    child.kill()
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
