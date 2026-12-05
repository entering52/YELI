// scripts/delegation-adversarial.test.mjs
// 第二轮对抗性测试（2026-11-14）—— 全部使用伪 CLI（.cmd + .mjs）与本地桥进程，
// 绝不启动真实外部 agent，不联网、不安装依赖。跑法：
//   node --test scripts/delegation-streamcli.test.mjs scripts/delegation-adversarial.test.mjs
//
// 覆盖：生产/开发副本逐字节一致、非 JSON 行、巨型单行 JSON、无换行兜底、未知事件类型、
//       伪造 sessionId（--flag / ../ / 对象 / 超长）透传、stderr 中文与非法 UTF-8、
//       进程拒绝退出时 cancel 经 stopTree 强杀进程树、桥对畸形 stdin / 未就绪 prompt /
//       deepseek+ask 的 fail-closed。
// 2026-11-17 CLI 化追加：claude 待决权限下 cancel、control_cancel_request 拒绝收尾、
//       packaged 资源白名单不含 node_modules/SDK（manifest 零依赖、prepare 不再 npm）。
// 2026-11-17 收尾次序追加：桥副本+stub runner 验证 result 前 await close、close 失败按失败、
//       无任务/未 init 的 cancel 自然退出（配合 Rust shutdown 有界等待）。
//
// 说明：runner 侧对 sessionId 只做 String() 透传，真正的注入/穿越拦截在 Rust
//       is_safe_native_id（yeli-protocol）。本文件验证「透传不崩溃」，并标注 Rust 才是闸门。

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, readdirSync, rmSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const BRIDGE = path.join(ROOT, 'scripts', 'delegation-sdk', 'bridge.mjs')
const DEV_SDK = path.join(ROOT, 'scripts', 'delegation-sdk')
const PROD_SDK = path.join(ROOT, 'src-tauri', 'resources', 'delegation-runtime')

function fixture(files) {
  const dir = mkdtempSync(path.join(tmpdir(), 'yeli-adversarial-'))
  for (const [name, content] of Object.entries(files)) writeFileSync(path.join(dir, name), content)
  return dir
}

/** 用 .cmd 壳包装 fake mjs，模拟 qoder/codebuddy/pi 这类 npm 全局 CLI（Windows 经 cmd /c 启动）。 */
function fakeCli(dir, name, script) {
  writeFileSync(path.join(dir, `${name}.mjs`), script)
  const cmd = path.join(dir, `${name}.cmd`)
  writeFileSync(cmd, `@echo off\r\n"${process.execPath}" "%~dp0${name}.mjs" %*\r\n`)
  return cmd
}

/** 低层桥控制：不自动 init，交给各测试自行驱动协议。bridgePath 可指向副本（stub runner 测试）。 */
function startBridge(timeoutMs = 25000, bridgePath = BRIDGE) {
  const child = spawn(process.execPath, [bridgePath], { stdio: ['pipe', 'pipe', 'pipe'] })
  const events = []
  let stderr = ''
  let buffer = ''
  const drain = () => {
    let index
    while ((index = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, index).trim()
      buffer = buffer.slice(index + 1)
      if (line) events.push(JSON.parse(line))
    }
  }
  child.stderr.on('data', chunk => { stderr += chunk.toString() })
  child.stdout.on('data', chunk => { buffer += chunk.toString(); drain() })
  const exited = new Promise(resolve => child.once('close', code => { drain(); resolve(code) }))
  const send = message => child.stdin.write(`${JSON.stringify(message)}\n`)
  const sendRaw = text => child.stdin.write(text)
  const waitFor = async (predicate, label) => {
    const started = Date.now()
    while (Date.now() - started < timeoutMs) {
      const hit = events.find(predicate)
      if (hit) return hit
      if (child.exitCode !== null) {
        const late = events.find(predicate)
        if (late) return late
        throw new Error(`桥提前退出(${child.exitCode}) 等待 ${label}：${stderr.slice(0, 500)}`)
      }
      await new Promise(resolve => setTimeout(resolve, 20))
    }
    throw new Error(`等待 ${label} 超时。事件类型=${events.map(e => e.type).join(',')} stderr=${stderr.slice(0, 500)}`)
  }
  return { child, events, send, sendRaw, waitFor, exited, getStderr: () => stderr }
}

/** 标准链路：init→ready→prompt→result。 */
async function runFake({ agent, script, name = 'qoder', prompt = '测试任务', timeoutMs = 25000, approvalMode = 'auto' }) {
  const dir = fixture({})
  const bridge = startBridge(timeoutMs)
  try {
    const cliPath = fakeCli(dir, name, script)
    bridge.send({ type: 'init', agent, cwd: process.cwd(), approvalMode, forbiddenPaths: [], cliPath })
    await bridge.waitFor(e => e.type === 'ready', 'ready')
    bridge.send({ type: 'prompt', text: prompt })
    const result = await bridge.waitFor(e => e.type === 'result', 'result')
    bridge.child.stdin.end()
    return { events: bridge.events, result, child: bridge.child, stderr: bridge.getStderr() }
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
}

// ─── 1. 生产副本与开发副本逐字节一致 ──────────────────────────────
test('生产/开发 SDK 副本逐字节一致（bridge + 7 runner）', () => {
  const files = [
    'bridge.mjs',
    'runners/cli_process.mjs',
    'runners/streamcli.mjs',
    'runners/pi.mjs',
    'runners/claude.mjs',
    'runners/codex.mjs',
    'runners/deepseek.mjs',
    'runners/opencode.mjs',
  ]
  for (const rel of files) {
    const dev = readFileSync(path.join(DEV_SDK, rel))
    const prod = readFileSync(path.join(PROD_SDK, rel))
    assert.ok(dev.equals(prod), `${rel} 生产副本与开发副本不一致（打包漂移）`)
  }
})

// ─── 2. 非 JSON 行 + 未知事件类型不破坏协议 ───────────────────────
test('非 JSON banner / 坏 JSON / 未知事件类型被忽略，链路仍 end_turn', async () => {
  const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
console.log('启动横幅（非 JSON）')
process.stdout.write('{ 这不是合法 JSON\\n')
process.stdout.write('进度条 42%\\r\\n')
out({ type: 'unknown_future_event', payload: { nested: { x: 1 } } })
out({ type: 'system', subtype: 'init', session_id: 'adv-session-1' })
out({ type: 'assistant', message: { content: [{ type: 'text', text: '正常文本' }] } })
out({ type: 'result', subtype: 'success', result: '完成' })
`
  const { events, result } = await runFake({ agent: 'qoder', script })
  assert.equal(result.stopReason, 'end_turn')
  assert.equal(events.find(e => e.type === 'session')?.sessionId, 'adv-session-1')
  assert.ok(events.some(e => e.type === 'text' && e.text === '正常文本'))
  assert.ok(!events.some(e => e.type === 'fatal'), '坏行不得触发 fatal')
})

// ─── 3. 巨型单行 JSON（~1.5MB）正常解析不崩溃 ─────────────────────
test('巨型单行 JSON（1.5MB 文本字段）被完整解析上报', async () => {
  const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'system', session_id: 'big-session' })
out({ type: 'assistant', message: { content: [{ type: 'text', text: 'A'.repeat(1500000) }] } })
out({ type: 'result', subtype: 'success' })
`
  const { events, result } = await runFake({ agent: 'qoder', script, timeoutMs: 40000 })
  assert.equal(result.stopReason, 'end_turn')
  const big = events.find(e => e.type === 'text' && e.text && e.text.length === 1500000)
  assert.ok(big, '1.5MB 文本字段必须完整透传（runner 无字段上限，截断在 Rust 侧）')
})

// ─── 4. 无换行巨型输出：close 兜底，不悬挂 ────────────────────────
test('无换行巨型输出在进程结束后作为兜底文本，不悬挂', async () => {
  // 自然退出（不调用 process.exit）以保证 stdout 完整 flush。
  const script = `process.stdout.write('B'.repeat(500000))`
  const { result } = await runFake({ agent: 'qoder', script, timeoutMs: 40000 })
  assert.equal(result.stopReason, 'end_turn')
  assert.equal(result.text?.length, 500000, '无换行 buffer 在 close 后兜底为 finalText')
})

// ─── 5. 伪造 sessionId 透传（Rust 才是闸门）────────────────────────
test('伪造 sessionId（--flag / ../ / 对象 / 超长）String 透传不崩溃', async () => {
  const variants = [
    { raw: '--resume', expect: '--resume' },
    { raw: '../evil', expect: '../evil' },
    { raw: 'a"b\'c', expect: 'a"b\'c' },
    { raw: 'x'.repeat(200), expect: 'x'.repeat(200) },
  ]
  for (const { raw, expect } of variants) {
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'system', session_id: ${JSON.stringify(raw)} })
out({ type: 'result', subtype: 'success', result: 'ok' })
`
    const { events, result } = await runFake({ agent: 'qoder', script })
    assert.equal(result.stopReason, 'end_turn', `sessionId=${raw.slice(0, 20)} 不应崩溃`)
    assert.equal(events.find(e => e.type === 'session')?.sessionId, expect)
  }
  // 非字符串 session_id：String() 强转，不抛异常。
  const objScript = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'system', session_id: { evil: 1 } })
out({ type: 'result', subtype: 'success', result: 'ok' })
`
  const { events, result } = await runFake({ agent: 'qoder', script: objScript })
  assert.equal(result.stopReason, 'end_turn')
  assert.equal(events.find(e => e.type === 'session')?.sessionId, '[object Object]')
})

// ─── 6. stderr 中文 + 非法 UTF-8 字节：归因不崩溃 ─────────────────
test('stderr 中文与非法 UTF-8 字节 + 非零退出：错误归因不崩溃', async () => {
  const script = `
process.stderr.write(Buffer.from([0xE4, 0xBD, 0xA0, 0xE5, 0xA5, 0xBD, 0xFF]))
process.stderr.write(' 鉴权失败：token 过期\\n')
process.exitCode = 3
`
  const { result } = await runFake({ agent: 'qoder', script })
  assert.equal(result.stopReason, 'unknown')
  assert.ok(result.error.includes('退出码 3'), result.error)
  assert.ok(result.error.includes('你好'), '中文 stderr 必须保留（0xFF 替换为 U+FFFD）')
  assert.ok(result.error.includes('鉴权失败'), result.error)
})

// ─── 7. 进程拒绝退出时 cancel 经 stopTree 强杀进程树 ──────────────
test('伪 CLI 忽略 SIGTERM 永不退出：cancel 经 stopTree 强杀，桥正常收尾', async () => {
  const dir = fixture({})
  const bridge = startBridge(30000)
  try {
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'system', session_id: 'cancel-session' })
out({ type: 'assistant', message: { content: [{ type: 'text', text: 'working' }] } })
process.on('SIGTERM', () => {})
process.on('SIGINT', () => {})
setInterval(() => {}, 1000)
`
    const cliPath = fakeCli(dir, 'qoder', script)
    bridge.send({ type: 'init', agent: 'qoder', cwd: process.cwd(), approvalMode: 'auto', forbiddenPaths: [], cliPath })
    await bridge.waitFor(e => e.type === 'ready', 'ready')
    bridge.send({ type: 'prompt', text: '永不结束的任务' })
    await bridge.waitFor(e => e.type === 'text' && e.text === 'working', '运行中文本')
    bridge.send({ type: 'cancel' })
    const result = await bridge.waitFor(e => e.type === 'result', 'cancel result')
    assert.equal(result.stopReason, 'cancelled', 'cancel 必须返回 cancelled 而非悬挂')
    const code = await bridge.exited
    assert.notEqual(code, null, '桥进程必须退出（stopTree 强杀进程树成功）')
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
})

// ─── 8. 桥对畸形 stdin 零容忍 → fatal（记录现状）──────────────────
test('畸形 stdin 行触发 fatal 并退出 1（宿主必须发送合法 JSON）', async () => {
  const bridge = startBridge(15000)
  try {
    bridge.sendRaw('this is not json\n')
    const fatal = await bridge.waitFor(e => e.type === 'fatal', 'fatal')
    assert.ok(fatal.error, 'fatal 必须带错误信息')
    const code = await bridge.exited
    assert.equal(code, 1)
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
  }
})

// ─── 9. 未就绪即 prompt → fatal fail-closed ───────────────────────
test('未 init 即发送 prompt：fatal fail-closed', async () => {
  const bridge = startBridge(15000)
  try {
    bridge.send({ type: 'prompt', text: '抢跑' })
    const fatal = await bridge.waitFor(e => e.type === 'fatal', 'fatal')
    assert.ok(fatal.error.includes('尚未就绪') || fatal.error.includes('prompt'), fatal.error)
    await bridge.exited
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
  }
})

// ─── 10. deepseek + ask 模式 init 即 fatal ────────────────────────
test('deepseek + approvalMode=ask：init 即 fatal（无权限回调，fail-closed）', async () => {
  const bridge = startBridge(15000)
  try {
    bridge.send({ type: 'init', agent: 'deepseek', cwd: process.cwd(), approvalMode: 'ask', forbiddenPaths: [] })
    const fatal = await bridge.waitFor(e => e.type === 'fatal', 'fatal')
    assert.ok(fatal.error.includes('DeepSeek') || fatal.error.includes('fail-closed'), fatal.error)
    await bridge.exited
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
  }
})

test('Windows .cmd：cmd 元字符原样传入 prompt，不触发命令注入', { skip: process.platform !== 'win32' }, async () => {
  const guardDir = fixture({})
  try {
    const marker = path.join(guardDir, 'injected.txt')
    const prompt = `只读 & echo INJECTED > "${marker}" & %PATH% !COMSPEC! ^ | < > "` + String.fromCharCode(92)
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
out({ type: 'result', subtype: 'success', result: process.argv[process.argv.length - 1] })
`
    const { result } = await runFake({ agent: 'qoder', script, prompt })
    assert.equal(result.stopReason, 'end_turn', result.error)
    assert.equal(result.text, prompt)
    assert.equal(existsSync(marker), false, 'prompt 中的 & 不得执行第二条命令')
  } finally {
    rmSync(guardDir, { recursive: true, force: true })
  }
})

test('单行超过 2MB 被丢弃并按失败处理，后续事件仍能收尾', async () => {
  const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
process.stdout.write('X'.repeat(2 * 1024 * 1024 + 100) + '\\n')
out({ type: 'result', subtype: 'success', result: '不得因超限行伪造成功' })
`
  const { result } = await runFake({ agent: 'qoder', script, timeoutMs: 40000 })
  assert.equal(result.stopReason, 'unknown')
  assert.match(result.error, /2MB/)
})

// ─── 11. claude CLI：待决权限下 cancel → 拒绝收尾 + 强杀进程树 ─────
test('claude 伪 CLI 挂起待决权限：cancel 按拒绝收尾并强杀，桥正常退出', async () => {
  const dir = fixture({})
  const bridge = startBridge(30000)
  try {
    const script = `
const out = o => process.stdout.write(JSON.stringify(o) + '\\n')
let fired = false
process.stdin.on('data', chunk => {
  if (fired || !chunk.toString().includes('\\n')) return
  fired = true
  out({ type: 'system', subtype: 'init', session_id: 'claude-cancel-1' })
  out({ type: 'assistant', message: { content: [{ type: 'text', text: 'working' }] } })
  out({ type: 'control_request', request_id: 'req-c', request: { subtype: 'can_use_tool', tool_name: 'Bash', input: { command: 'ls' } } })
})
process.on('SIGTERM', () => {})
process.on('SIGINT', () => {})
setInterval(() => {}, 1000)
`
    const cliPath = fakeCli(dir, 'claude', script)
    bridge.send({ type: 'init', agent: 'claude', cwd: process.cwd(), approvalMode: 'ask', forbiddenPaths: [], cliPath })
    await bridge.waitFor(e => e.type === 'ready', 'ready')
    bridge.send({ type: 'prompt', text: '永不结束的任务' })
    await bridge.waitFor(e => e.type === 'permission', '待决权限请求')
    bridge.send({ type: 'cancel' })
    const result = await bridge.waitFor(e => e.type === 'result', 'cancel result')
    assert.equal(result.stopReason, 'cancelled', 'cancel 必须返回 cancelled 而非悬挂')
    const code = await bridge.exited
    assert.notEqual(code, null, '桥进程必须退出（stopTree 强杀进程树成功）')
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
})

// ─── 12. claude CLI：control_cancel_request → 待决权限按拒绝应答 ────
test('claude 伪 CLI：control_cancel_request 把待决权限按 deny 收尾，链路完成', async () => {
  const script = `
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
      out({ type: 'control_request', request_id: 'req-1', request: { subtype: 'can_use_tool', tool_name: 'Write', input: { file_path: 'x' } } })
      setTimeout(() => out({ type: 'control_cancel_request', request_id: 'req-1' }), 100)
    } else if (msg.type === 'control_response' && phase === 'ask') {
      phase = 'done'
      if (msg.response.response?.behavior !== 'deny') process.exit(2)
      out({ type: 'result', subtype: 'success', result: '控制已取消并按拒绝收尾' })
    }
  }
})
process.stdin.on('end', () => { if (phase !== 'done') process.exit(3) })
`
  const { result } = await runFake({ agent: 'claude', script, name: 'claude', approvalMode: 'ask' })
  assert.equal(result.stopReason, 'end_turn', result.error)
  assert.equal(result.text, '控制已取消并按拒绝收尾')
})

// ─── 13. packaged 资源白名单：不含 node_modules/SDK ─────────────────
test('packaged 资源白名单不含 node_modules，manifest 零 SDK 依赖，prepare 不再 npm', () => {
  const conf = JSON.parse(readFileSync(path.join(ROOT, 'src-tauri', 'tauri.conf.json'), 'utf8'))
  const delegation = conf.bundle.resources.filter(entry => entry.includes('delegation-runtime'))
  assert.ok(delegation.length >= 4, 'delegation-runtime 白名单必须逐条列出')
  for (const entry of delegation) {
    assert.ok(!entry.includes('node_modules'), `资源白名单不得覆盖 node_modules: ${entry}`)
    assert.ok(!entry.endsWith('/**/*') || entry.endsWith('runners/**/*'), `只允许 runners 子树通配: ${entry}`)
  }
  assert.ok(delegation.some(entry => entry.endsWith('bridge.mjs')), '桥入口必须在白名单')
  assert.ok(delegation.some(entry => entry.endsWith('node.exe')), 'node 二进制必须在白名单')
  const sdkNames = ['@anthropic-ai/claude-agent-sdk', '@deepseek-ai/dsh-sdk-client', '@openai/codex-sdk', '@opencode-ai/sdk']
  for (const manifest of [path.join(ROOT, 'package.json'), path.join(DEV_SDK, 'package.json'), path.join(PROD_SDK, 'package.json')]) {
    const pkg = JSON.parse(readFileSync(manifest, 'utf8'))
    for (const name of sdkNames) {
      assert.ok(!(name in (pkg.dependencies ?? {})), `${manifest} 不得依赖 ${name}`)
      assert.ok(!(name in (pkg.devDependencies ?? {})), `${manifest} 不得 devDependency ${name}`)
    }
  }
  for (const lock of [path.join(ROOT, 'package-lock.json'), path.join(DEV_SDK, 'package-lock.json'), path.join(PROD_SDK, 'package-lock.json')]) {
    const parsed = JSON.parse(readFileSync(lock, 'utf8'))
    const offenders = Object.keys(parsed.packages ?? {}).filter(key => sdkNames.some(name => key.includes(name)))
    assert.deepEqual(offenders, [], `${lock} 残留 SDK 条目`)
  }
  const prepare = readFileSync(path.join(ROOT, 'scripts', 'prepare-delegation-runtime.mjs'), 'utf8')
  assert.ok(!prepare.includes('node:child_process'), 'prepare 不得再调 npm/子进程')
  assert.ok(!prepare.includes('rm('), 'prepare 不得广删资源目录')
  const devRunners = readdirSync(path.join(DEV_SDK, 'runners')).sort()
  const prodRunners = readdirSync(path.join(PROD_SDK, 'runners')).sort()
  assert.deepEqual(prodRunners, devRunners, '生产 runners 目录不得有多余/缺失文件')
})

// ─── 14. 桥收尾次序：result 前 await close / 无任务 cancel 退出（2026-11-17）───
// 桥副本 + stub runner（只替换 runners/opencode.mjs，bridge.mjs 逐字节复制真品）：
// 宿主收到 result 就会走 shutdown，清理必须先于 result 完成，否则遗留后台会话/serve。

function stubBridge(runnerSource) {
  const dir = mkdtempSync(path.join(tmpdir(), 'yeli-bridge-order-'))
  mkdirSync(path.join(dir, 'runners'))
  const bridgeCopy = path.join(dir, 'bridge.mjs')
  writeFileSync(bridgeCopy, readFileSync(BRIDGE))
  writeFileSync(path.join(dir, 'runners', 'opencode.mjs'), runnerSource)
  return { dir, bridge: startBridge(25000, bridgeCopy) }
}

async function waitExit(child, ms = 10000) {
  const started = Date.now()
  while (child.exitCode === null && Date.now() - started < ms) {
    await new Promise(resolve => setTimeout(resolve, 20))
  }
  return child.exitCode
}

test('result 必须在 runner.close 完成之后发出（慢清理被等待）', async () => {
  const { dir, bridge } = stubBridge(`
export async function probe() { return { available: true, detail: 'stub' } }
export async function createRunner(config, context) {
  return {
    async run() { return { stopReason: 'end_turn', text: 'ok' } },
    async cancel() {},
    async close() {
      await new Promise(resolve => setTimeout(resolve, 120))
      context.emit({ type: 'text', text: 'CLEANUP_DONE' })
    },
  }
}
`)
  try {
    bridge.send({ type: 'init', agent: 'opencode', cwd: process.cwd(), approvalMode: 'auto', forbiddenPaths: [] })
    await bridge.waitFor(e => e.type === 'ready', 'ready')
    bridge.send({ type: 'prompt', text: '任务' })
    const result = await bridge.waitFor(e => e.type === 'result', 'result')
    assert.equal(result.stopReason, 'end_turn')
    const cleanupIndex = bridge.events.findIndex(e => e.type === 'text' && e.text === 'CLEANUP_DONE')
    const resultIndex = bridge.events.findIndex(e => e.type === 'result')
    assert.ok(cleanupIndex >= 0, 'close 必须真的执行')
    assert.ok(cleanupIndex < resultIndex, '清理事件必须先于 result（收到 result 即杀桥不得打断清理）')
    assert.equal(await waitExit(bridge.child), 0, 'result 后桥必须自然退出')
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('runner.close 失败：result 按失败收尾，不得虚报成功', async () => {
  const { dir, bridge } = stubBridge(`
export async function probe() { return { available: true, detail: 'stub' } }
export async function createRunner() {
  return {
    async run() { return { stopReason: 'end_turn', text: '表面成功' } },
    async cancel() {},
    async close() { throw new Error('清理爆炸') },
  }
}
`)
  try {
    bridge.send({ type: 'init', agent: 'opencode', cwd: process.cwd(), approvalMode: 'auto', forbiddenPaths: [] })
    await bridge.waitFor(e => e.type === 'ready', 'ready')
    bridge.send({ type: 'prompt', text: '任务' })
    const result = await bridge.waitFor(e => e.type === 'result', 'result')
    assert.equal(result.stopReason, 'unknown', 'close 失败不得报 end_turn')
    assert.ok(result.error.includes('runner 清理失败'), result.error)
    assert.ok(result.error.includes('清理爆炸'), result.error)
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('无 prompt 任务的 cancel：桥收尾并自然退出，不发 result', async () => {
  const { dir, bridge } = stubBridge(`
export async function probe() { return { available: true, detail: 'stub' } }
export async function createRunner(config, context) {
  return {
    async run() { return { stopReason: 'end_turn', text: '不应执行' } },
    async cancel() { context.emit({ type: 'text', text: 'CANCEL_CALLED' }) },
    async close() { context.emit({ type: 'text', text: 'CLOSE_CALLED' }) },
  }
}
`)
  try {
    bridge.send({ type: 'init', agent: 'opencode', cwd: process.cwd(), approvalMode: 'auto', forbiddenPaths: [] })
    await bridge.waitFor(e => e.type === 'ready', 'ready')
    bridge.send({ type: 'cancel' })
    assert.equal(await waitExit(bridge.child), 0, '无任务 cancel 后桥必须自然退出（宿主有界等待不得空转）')
    assert.ok(bridge.events.some(e => e.type === 'text' && e.text === 'CANCEL_CALLED'), 'runner.cancel 必须执行')
    assert.ok(bridge.events.some(e => e.type === 'text' && e.text === 'CLOSE_CALLED'), 'runner.close 必须执行')
    assert.ok(!bridge.events.some(e => e.type === 'result'), '无任务 cancel 不发 result')
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('init 之前的 cancel：桥也直接收尾退出', async () => {
  const { dir, bridge } = stubBridge(`
export async function probe() { return { available: true, detail: 'stub' } }
export async function createRunner() { throw new Error('不应初始化') }
`)
  try {
    bridge.send({ type: 'cancel' })
    assert.equal(await waitExit(bridge.child), 0, '未 init 的 cancel 也必须退出')
    assert.ok(!bridge.events.some(e => e.type === 'fatal'), '正常收尾不是 fatal')
  } finally {
    if (bridge.child.exitCode === null) bridge.child.kill()
    rmSync(dir, { recursive: true, force: true })
  }
})