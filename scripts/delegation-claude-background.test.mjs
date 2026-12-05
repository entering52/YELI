import test from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { canUseBackground, createRunner } from './delegation-sdk/runners/claude_background.mjs'
const FAKE_CLI = String.raw`
const fs = require('node:fs')
const path = require('node:path')
const statePath = path.join(__dirname, 'state.json')
const stopsPath = path.join(__dirname, 'stops.jsonl')
const read = () => JSON.parse(fs.readFileSync(statePath, 'utf8'))
const write = state => {
  const tmp = statePath + '.tmp'
  fs.writeFileSync(tmp, JSON.stringify(state))
  // Windows：测试每 10ms readFileSync 这个文件，覆盖恰好撞上那次读就 EPERM（2026-11-26 实测：带 10ms 轮询的 agents
  // 调用 400 次崩 1 次，计数没写进去）。崩在基线 agents 上 = runner 拒绝启动 = 「launch 阶段取消竞态」的偶发红。
  for (let i = 0; ; i++) {
    try { fs.renameSync(tmp, statePath); return } catch (e) {
      if (i >= 100 || !['EPERM', 'EBUSY', 'EACCES'].includes(e.code)) throw e
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5)
    }
  }
}
const args = process.argv.slice(2)
const state = read()
const mode = state.mode
if (args[0] === '--help' || args[0] === '-h') {
  process.stdout.write('--bg, --background Start a background session\nCommands:\n  agents\n  attach\n  logs\n  stop\n')
  process.exit(mode === 'helpfail' ? 1 : 0)
}
if (args[0] === '--bg') {
  state.launchCount = (state.launchCount || 0) + 1
  state.bgArgs = args
  const index = args.indexOf('--name')
  state.name = index >= 0 ? args[index + 1] : ''
  state.dispatched = mode !== 'trust'
  write(state)
  if (mode === 'trust') {
    process.stderr.write('Workspace not trusted. Run claude in ' + state.cwd + ' once and accept the trust prompt, then retry.\n')
    process.exit(1)
  }
  process.stdout.write('backgrounded · bg_1 · ' + state.name + '\n')
  if (mode === 'slowstart') { setTimeout(() => process.exit(0), 30000); return }
  process.exit(0)
}
if (args[0] === 'agents') {
  state.agentsCalls = (state.agentsCalls || 0) + 1
  if (state.dispatched) state.observedCalls = (state.observedCalls || 0) + 1
  write(state)
  const other = { cwd: path.join(state.cwd, 'other'), kind: 'background', id: 'other-1', name: 'YELI-OTHER', state: 'working', status: 'busy', startedAt: 1 }
  const own = { cwd: state.cwd, kind: 'background', id: 'bg_1', name: state.name, sessionId: 'sess_1', startedAt: 2, status: 'busy' }
  if (!state.dispatched) {
    process.stdout.write(JSON.stringify([other]))
    process.exit(0)
  }
  if (mode === 'ambiguous') {
    process.stdout.write(JSON.stringify([other, own, { ...own, id: 'bg_2', sessionId: 'sess_2' }]))
    process.exit(0)
  }
  if (mode === 'noagents' || (mode === 'disappear' && state.observedCalls > 1)) {
    process.stdout.write(JSON.stringify([other]))
    process.exit(0)
  }
  if (mode === 'blocked') {
    if (state.observedCalls <= 2) {
      own.state = 'blocked'
      own.waitingFor = 'permission prompt'
      own.status = 'waiting'
    } else if (state.observedCalls === 3) {
      own.state = 'working'
    } else {
      own.state = 'done'
      own.status = 'idle'
    }
  } else if (mode === 'cancel' || mode === 'stopfail') {
    own.state = 'working'
  } else if (state.observedCalls >= 3) {
    own.state = 'done'
    own.status = 'idle'
  } else {
    own.state = 'working'
  }
  process.stdout.write(JSON.stringify([other, own]))
  process.exit(0)
}
if (args[0] === 'logs') {
  state.logsCalls = (state.logsCalls || 0) + 1
  write(state)
  if (mode === 'normal') {
    const sequence = ['A\n', 'A\nB\n', 'A\nB\nC\n']
    process.stdout.write(sequence[Math.min(state.logsCalls - 1, sequence.length - 1)])
  }
  process.exit(0)
}
if (args[0] === 'stop') {
  fs.appendFileSync(stopsPath, JSON.stringify(args[1]) + '\n')
  if (mode === 'stopfail') {
    process.stderr.write('stop failed\n')
    process.exit(1)
  }
  process.stdout.write('stopped\n')
  process.exit(0)
}
process.stderr.write('unknown fake command\n')
process.exit(1)
`
function fakeCli(dir) {
  const js = join(dir, 'fake-claude.js')
  writeFileSync(js, FAKE_CLI)
  if (process.platform === 'win32') {
    const cmd = join(dir, 'fake claude.cmd')
    writeFileSync(cmd, `@echo off\r\n"${process.execPath}" "%~dp0fake-claude.js" %*\r\n`)
    return cmd
  }
  const sh = join(dir, 'fake claude.sh')
  writeFileSync(sh, `#!/bin/sh\nexec "${process.execPath}" "$(dirname "$0")/fake-claude.js" "$@"\n`)
  chmodSync(sh, 0o755)
  return sh
}
function config(cliPath, cwd) {
  return {
    cliPath,
    cwd,
    forbiddenPaths: [join(cwd, 'forbidden')],
    backgroundPollMs: 20,
    backgroundLaunchTimeoutMs: 10_000,
    backgroundInitTimeoutMs: 10_000,
    backgroundTimeoutMs: 30_000,
    backgroundRecoverMs: 300,
    backgroundAgentsTimeoutMs: 10_000,
    backgroundLogsTimeoutMs: 10_000,
    helpTimeoutMs: 3_000,
  }
}
async function setup(t, mode, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'yeli claude bg '))
  const statePath = join(dir, 'state.json')
  const stopsPath = join(dir, 'stops.jsonl')
  writeFileSync(statePath, JSON.stringify({ mode, cwd: dir, bgArgs: [], agentsCalls: 0, observedCalls: 0, logsCalls: 0, launchCount: 0, dispatched: false }))
  writeFileSync(stopsPath, '')
  const events = []
  const context = {
    events,
    sessionInfo: null,
    permissionCalls: 0,
    emit: event => events.push(event),
    session: info => { context.sessionInfo = info },
    permission: async () => { context.permissionCalls += 1; return false },
  }
  const cliPath = fakeCli(dir)
  const runner = await createRunner({ ...config(cliPath, dir), ...overrides }, context)
  const state = () => JSON.parse(readFileSync(statePath, 'utf8'))
  const stops = () => readFileSync(stopsPath, 'utf8').split('\n').filter(Boolean).map(line => JSON.parse(line))
  t.after(async () => {
    try { await runner.close() } catch {}
    try { rmSync(dir, { recursive: true, force: true }) } catch {}
  })
  return { dir, cliPath, runner, context, events, state, stops }
}
// 条件等待：条件一成立就返回，上限只算兜底，放宽不削弱断言。上限曾是 10s，2026-11-26 放到 30s 时归因为
// 「负载下冷启动超 10s」——**这个归因是错的**：真因是上面假 CLI `write` 的 EPERM（实测冷启动 p50 ~140ms、最慢 ~1s）。
// 上限保留 30s 无害。超时时把 diag() 的快照带出来。
async function waitFor(fn, { timeout = 30_000, diag = null } = {}) {
  const started = Date.now()
  while (Date.now() - started < timeout) {
    if (fn()) return
    await new Promise(resolve => setTimeout(resolve, 10))
  }
  let snapshot = ''
  try { snapshot = diag ? ` — ${JSON.stringify(diag())}` : '' } catch (e) { snapshot = ` — diag 失败: ${e.message}` }
  throw new Error(`waitFor timeout (${timeout}ms)${snapshot}`)
}
// 等「任务还在跑时」的某个条件；任务先结束了就立刻带着它的结果报错，不干等。此前基线 agents 一失败，
// run 就按设计返回「启动前无法读取 claude agents 快照」、--bg 从未启动，测试却等满 30s 的 dispatched，
// 把真因（假 CLI 的 EPERM，见 write）藏成一个超时。
async function waitWhileRunning(task, fn, diag) {
  let settled = null
  task.then(result => { settled = { result } }, error => { settled = { error: String(error) } })
  await waitFor(() => fn() || settled !== null, { diag })
  if (!fn()) throw new Error('任务在条件成立前就结束了：' + JSON.stringify(settled) + ' — ' + JSON.stringify(diag()))
}
test('canUseBackground 只读 help 判定 --bg/agents/attach/logs/stop + exit code', async t => {
  const env = await setup(t, 'normal')
  const result = await canUseBackground({ cliPath: env.cliPath, cwd: env.dir, helpTimeoutMs: 3_000 })
  assert.equal(result.available, true)
  assert.equal(env.state().launchCount, 0)
  const failed = await setup(t, 'helpfail')
  const bad = await canUseBackground({ cliPath: failed.cliPath, cwd: failed.dir, helpTimeoutMs: 3_000 })
  assert.equal(bad.available, false)
  assert.match(bad.reason, /退出 1/)
})
test('正常：按 cwd/name 选唯一新会话，logs 增量不重复，done 警告进 text', async t => {
  const env = await setup(t, 'normal')
  const result = await env.runner.run('测试任务')
  assert.equal(result.stopReason, 'end_turn')
  assert.equal(result.backgroundId, 'bg_1')
  assert.equal(result.sessionId, 'sess_1')
  assert.equal(result.evidence, 'claude-bg-logs-only')
  assert.match(result.text, /state=done|人工核对/)
  assert.equal(env.context.sessionInfo.backgroundId, 'bg_1')
  assert.equal(env.context.sessionInfo.sessionId, 'sess_1')
  assert.equal(env.context.permissionCalls, 0)
  const texts = env.events.filter(event => event.type === 'text').map(event => event.text)
  assert.deepEqual(texts.slice(0, 3), ['A\n', 'B\n', 'C\n'])
  assert.match(texts.at(-1), /state=done|人工核对/)
  const terminal = env.events.find(event => event.type === 'tool' && event.id === 'claude-background-result')
  assert.match(terminal.output, /logs|无结构化|不是成功/)
  const state = env.state()
  await env.runner.close()
  await env.runner.cancel()
  assert.equal(env.stops().length, 0)
  const args = state.bgArgs
  assert.ok(args.includes('--bg'))
  assert.ok(args.includes('--'))
  assert.ok(!args.includes('-p') && !args.includes('--print'))
  assert.ok(!args.includes('--dangerously-skip-permissions'))
  assert.ok(!args.includes('--allow-dangerously-skip-permissions'))
  assert.ok(!args.includes('--permission-mode'))
  assert.ok(!args.includes('--resume') && !args.includes('--continue'))
  const nameIndex = args.indexOf('--name')
  assert.match(args[nameIndex + 1], /^YELI-[0-9A-F-]+$/)
  const settings = JSON.parse(args[args.indexOf('--settings') + 1])
  const deny = settings.permissions.deny.join('\n')
  assert.match(deny, /Read\([^\n]*forbidden/)
  assert.match(deny, /Edit\([^\n]*forbidden/)
})
test('blocked：发出原生界面审批进度，不调用 permission/stop', async t => {
  const env = await setup(t, 'blocked')
  const result = await env.runner.run('阻塞测试')
  assert.equal(result.stopReason, 'end_turn')
  const tools = env.events.filter(event => event.type === 'tool' && event.id === 'claude-background-status')
  assert.ok(tools.some(event => event.status === 'running' && /permission prompt/.test(event.output)))
  assert.ok(tools.some(event => event.status === 'completed'))
  assert.equal(env.context.permissionCalls, 0)
  assert.equal(env.stops().length, 0)
})
test('已绑定会话突然消失：不报成功，close 精确清理自身后台 ID', async t => {
  const env = await setup(t, 'disappear')
  const result = await env.runner.run('测试任务')
  assert.equal(result.stopReason, 'unknown')
  assert.match(result.error, /消失/)
  await env.runner.close()
  assert.deepEqual(env.stops(), ['bg_1'])
})
test('关联歧义：两个 name/cwd 候选拒绝接管且不 stop', async t => {
  const env = await setup(t, 'ambiguous')
  const result = await env.runner.run('歧义测试')
  assert.equal(result.stopReason, 'unknown')
  assert.match(result.error, /多个|拒绝接管/)
  assert.equal(env.context.sessionInfo, null)
  assert.equal(env.stops().length, 0)
})
test('取消：只 stop 自己的 ID，结果 cancelled，close 幂等', async t => {
  const env = await setup(t, 'cancel')
  const task = env.runner.run('取消测试')
  await waitWhileRunning(task, () => env.context.sessionInfo !== null, env.state)
  await env.runner.cancel()
  const result = await task
  assert.equal(result.stopReason, 'cancelled')
  assert.deepEqual(env.stops(), ['bg_1'])
  assert.ok(!env.stops().includes('other-1'))
  await env.runner.close()
  assert.deepEqual(env.stops(), ['bg_1'])
})
test('信任拒绝：明确阻碍，不重试，不静默降级 -p', async t => {
  const env = await setup(t, 'trust')
  const result = await env.runner.run('信任测试')
  assert.equal(result.stopReason, 'unknown')
  assert.match(result.error, /Workspace not trusted/)
  const state = env.state()
  assert.equal(state.launchCount, 1)
  assert.ok(state.agentsCalls >= 1)
  assert.equal(env.stops().length, 0)
  assert.ok(!state.bgArgs.includes('-p') && !state.bgArgs.includes('--print'))
  assert.equal(env.context.sessionInfo, null)
})
test('stop 失败：取消不假报已停止，明确未确认并保留自身 ID', async t => {
  const env = await setup(t, 'stopfail')
  const task = env.runner.run('stop 失败测试')
  await waitWhileRunning(task, () => env.context.sessionInfo !== null, env.state)
  await env.runner.cancel()
  const result = await task
  assert.equal(result.stopReason, 'unknown')
  assert.match(result.error, /未确认停止|stop/)
  assert.deepEqual(env.stops(), ['bg_1'])
  assert.ok(!env.stops().includes('other-1'))
  await env.runner.close()
  assert.deepEqual(env.stops(), ['bg_1', 'bg_1'])
})
test('启动已派出后超时：按 name/cwd 找到新 ID 并精确 stop', async t => {
  const env = await setup(t, 'slowstart', { backgroundLaunchTimeoutMs: 10_000, backgroundRecoverMs: 500, backgroundPollMs: 10 })
  const result = await env.runner.run('启动超时测试')
  assert.equal(result.stopReason, 'unknown')
  assert.match(result.error, /启动超时/)
  assert.match(result.error, /已精确停止/)
  assert.deepEqual(env.stops(), ['bg_1'])
})
test('launch 阶段取消竞态：后台已派出时核查新 ID 并 stop 自己', async t => {
  const env = await setup(t, 'slowstart', { backgroundLaunchTimeoutMs: 10_000, backgroundInitTimeoutMs: 10_000, backgroundRecoverMs: 500, backgroundPollMs: 10 })
  const task = env.runner.run('launch 取消竞态')
  await waitWhileRunning(task, () => env.state().dispatched === true, env.state)
  await env.runner.cancel()
  const result = await task
  assert.equal(result.stopReason, 'cancelled')
  assert.deepEqual(env.stops(), ['bg_1'])
  assert.ok(!env.stops().includes('other-1'))
})
