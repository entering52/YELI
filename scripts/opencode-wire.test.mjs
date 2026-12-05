// scripts/opencode-wire.test.mjs
// 「opencode wire 锚」（账本 §7.294，2026-11-02）：SDK 1.19.x 与 CLI 2.2.5 三层断层
// （握手 banner 前缀 / /api 路由前缀 / Basic 鉴权）实测确诊后，runner 改为直连 wire、
// 弃 @opencode-ai/sdk。本锚把诊断出的协议假设钉进源码，防止下次 CLI/SDK 升级又静默断掉：
//   ① runner（两份副本）不得回引 @opencode-ai/sdk——npm 上 latest 1.19.5 仍等旧 banner
//      前缀 "opencode server listening"，CLI 2.2.5 实际输出 "server listening on"；
//   ② 鉴权 wire：OPENCODE_PASSWORD 注入 + Basic（固定用户名 "opencode"）；
//   ③ 路由 wire：/api/session、/api/session/:id/prompt（prompt 返回的是 user message，
//      回复要等事件）、/api/session/:id/interrupt（不是 abort）、/api/event（SSE）、
//      /api/session/:id/permission/:rid/reply；
//   ④ permission 规则形状 {action, resource, effect}（v2 Ruleset，last-match-wins），
//      终态事件 session.execution.succeeded|failed|interrupted；
//   ⑤ 两份副本（scripts 与 resources 生产副本）逐字节一致。
// 依据：2026-11-02 真机抓包（起 opencode serve 2.2.5 逐路由实测）+ sst/opencode v2.2.5
// 源码（server-process.ts banner 行、auth.ts authorized、schema/permission.ts Rule）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stripComments } from './config-contract.mjs'
import { buildSessionWebUrl, createSessionLiveUrl, createRunner, launchServe } from './delegation-sdk/runners/opencode.mjs'
import { stopTree } from './delegation-sdk/runners/cli_process.mjs'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const DEV = join(ROOT, 'scripts/delegation-sdk/runners/opencode.mjs')
const PROD = join(ROOT, 'src-tauri/resources/delegation-runtime/runners/opencode.mjs')

test('wire①：runner 弃 SDK——不得回引 @opencode-ai/sdk（1.19.5 仍等旧 banner 前缀，回引即断层复现）', () => {
  for (const file of [DEV, PROD]) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    assert.ok(!code.includes('@opencode-ai/sdk'), `${file}：回引了 @opencode-ai/sdk——该 SDK 与 CLI 2.x 存在三层断层（banner/路由/鉴权），回引即静默断掉`)
  }
})

test('wire②：握手与鉴权假设在位——banner 兼容前缀 + OPENCODE_PASSWORD + Basic(opencode:*)', () => {
  for (const file of [DEV, PROD]) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    assert.ok(code.includes('OPENCODE_PASSWORD'), `${file}：缺少 OPENCODE_PASSWORD 注入——CLI 2.x serve 强制鉴权，无密码无法通过 /api`)
    assert.ok(code.includes('opencode:'), `${file}：缺少 Basic auth 用户名 "opencode"——auth.ts authorized() 校验固定用户名`)
    // banner 正则须容忍 CLI 2.x 无前缀形态（1.x 旧前缀兼容保留）
    assert.ok(/\(\?:opencode \)\?server listening on/.test(code), `${file}：banner 匹配须为 /(?:opencode )?server listening on/——钉死 CLI 2.x 前缀形态`)
  }
})

test('wire③：路由假设在位——/api 前缀 + prompt/interrupt（非 message/abort）', () => {
  for (const file of [DEV, PROD]) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    assert.ok(code.includes(`'/api/session'`), `${file}：会话创建路由须为 /api/session`)
    assert.ok(code.includes('/prompt'), `${file}：发消息路由须为 /api/session/:id/prompt——POST .../message 是 404，GET 才存在`)
    assert.ok(code.includes('/interrupt'), `${file}：取消路由须为 /api/session/:id/interrupt——abort 路由在 CLI 2.x 不存在`)
    assert.ok(code.includes('/api/event'), `${file}：事件流须为 /api/event（SSE）——无前缀 /event 返回前端 SPA 的 HTML 假 200`)
    assert.ok(code.includes('/permission/'), `${file}：权限回复路由须为 /api/session/:id/permission/:rid/reply`)
  }
})

test('wire④：请求形状与终态事件假设在位——{action,resource,effect} + session.execution.*', () => {
  for (const file of [DEV, PROD]) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    assert.ok(code.includes('effect'), `${file}：permission 规则须带 effect 字段（v2 Rule = {action, resource, effect}，缺字段 400）`)
    assert.ok(code.includes('resource:'), `${file}：permission 规则须带 resource 字段（旧 permission/pattern 形状已失效）`)
    assert.ok(code.includes('session.execution.succeeded'), `${file}：须等 session.execution.succeeded 终态`)
    assert.ok(code.includes('session.execution.failed'), `${file}：须处理 session.execution.failed 终态`)
    assert.ok(code.includes('session.execution.interrupted'), `${file}：须处理 session.execution.interrupted 终态`)
  }
})

test('wire⑥：2.2.x 实测事件映射——session.text.delta / session.tool.* / assistant.content 兜底', () => {
  for (const file of [DEV, PROD]) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    assert.ok(code.includes('session.text.delta'), `${file}：缺少 session.text.delta 文本流映射（2.2.x 实测唯一文本增量事件）`)
    assert.ok(code.includes("event.type?.startsWith('session.tool.')"), `${file}：缺少 session.tool.* 生命周期映射（called/progress/success/failed）`)
    assert.ok(code.includes('m.parts || m.content || []'), `${file}：消息兜底须兼容 assistant.content[]（2.2.x 实测结构）`)
  }
})

test('wire⑦：launchServe 使用 config.cliPath + 共享 launchCli（含空格路径），密码只走环境变量', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'yeli opencode path '))
  const isWindows = process.platform === 'win32'
  const fake = join(dir, isWindows ? 'fake opencode.cmd' : 'fake opencode.sh')
  const body = isWindows
    ? [
        '@echo off',
        'echo ARGS=%*',
        'if defined OPENCODE_PASSWORD (echo HAS_PASSWORD=1) else (echo HAS_PASSWORD=0)',
        'if defined OPENCODE_CONFIG_CONTENT (echo HAS_CONFIG=1) else (echo HAS_CONFIG=0)',
        'echo server listening on http://127.0.0.1:9',
        'ping -n 6 127.0.0.1 >nul',
        '',
      ].join('\r\n')
    : [
        '#!/bin/sh',
        'echo "ARGS=$*"',
        'if [ -n "$OPENCODE_PASSWORD" ]; then echo HAS_PASSWORD=1; else echo HAS_PASSWORD=0; fi',
        'if [ -n "$OPENCODE_CONFIG_CONTENT" ]; then echo HAS_CONFIG=1; else echo HAS_CONFIG=0; fi',
        'echo "server listening on http://127.0.0.1:9"',
        'sleep 5',
        '',
      ].join('\n')
  writeFileSync(fake, body)
  if (!isWindows) chmodSync(fake, 0o755)
  const previousPassword = process.env.OPENCODE_PASSWORD
  const previousConfig = process.env.OPENCODE_CONFIG_CONTENT
  let child = null
  try {
    child = launchServe(fake, 'fake-password-123', { permission: { external_directory: 'deny' } }, dir)
    const output = await new Promise((resolve, reject) => {
      let text = ''
      const timer = setTimeout(() => reject(new Error(`fake CLI 未输出 banner：${text.slice(0, 500)}`)), 15000)
      const onData = chunk => {
        text += chunk.toString()
        if (text.includes('server listening on')) {
          clearTimeout(timer)
          resolve(text)
        }
      }
      child.stdout?.on('data', onData)
      child.stderr?.on('data', onData)
      child.once('error', error => { clearTimeout(timer); reject(error) })
    })
    assert.match(output, /ARGS=.*serve.*--hostname=127\.0\.0\.1.*--port=0/, 'cliPath 含空格时参数仍应完整传入')
    assert.match(output, /HAS_PASSWORD=1/, 'OPENCODE_PASSWORD 应经环境变量注入')
    assert.match(output, /HAS_CONFIG=1/, 'OPENCODE_CONFIG_CONTENT 应经环境变量注入')
    assert.equal(process.env.OPENCODE_PASSWORD, previousPassword, 'launchServe 后父进程密码环境变量必须还原')
    assert.equal(process.env.OPENCODE_CONFIG_CONTENT, previousConfig, 'launchServe 后父进程配置环境变量必须还原')
  } finally {
    stopTree(child)
    rmSync(dir, { recursive: true, force: true })
  }
})

test('wire⑧：liveUrl 指向同 serve/同 session，且不含 Basic 密码/userinfo', () => {
  const origin = 'http://127.0.0.1:4567'
  const sessionID = 'ses_abc123'
  const token = 'pair-token-xyz'
  const url = buildSessionWebUrl(origin, sessionID, token)
  const parsed = new URL(url)
  assert.equal(parsed.origin, origin)
  assert.equal(parsed.username, '')
  assert.equal(parsed.password, '')
  assert.equal(parsed.pathname, `/server/${Buffer.from(origin).toString('base64url')}/session/${sessionID}`)
  assert.equal(parsed.searchParams.get('auth_token'), Buffer.from(`opencode:${token}`).toString('base64'))
  assert.ok(!url.includes('://opencode:'), 'liveUrl 不得使用 Basic userinfo')
  assert.ok(!url.includes('Basic '), 'liveUrl 不得出现 Basic 认证字面量')
  assert.ok(!url.includes('fake-password'), 'liveUrl 不得出现 serve Basic 密码')
})

test('wire⑨：pair code 在服务端兑换 token 后生成同 session 深链；Basic 密码不进 URL', async () => {
  const secret = 'server-password-abc'
  const headers = { Authorization: 'Basic ' + Buffer.from(`opencode:${secret}`).toString('base64') }
  let pairAuth = ''
  let redeemSeen = false
  const server = createServer((req, res) => {
    if (req.method === 'POST' && req.url === '/api/pair') {
      pairAuth = req.headers.authorization || ''
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ code: 'c0de', expires_in: 300 }))
      return
    }
    if (req.method === 'GET' && req.url === '/auth/connect/c0de') {
      redeemSeen = true
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ token: 'pair-token-xyz' }))
      return
    }
    res.writeHead(404)
    res.end()
  })
  await new Promise((resolve, reject) => server.listen(0, '127.0.0.1', error => error ? reject(error) : resolve()))
  try {
    const origin = `http://127.0.0.1:${server.address().port}`
    const url = await createSessionLiveUrl(origin, 'ses_abc', headers)
    const parsed = new URL(url)
    assert.equal(parsed.origin, origin)
    assert.equal(parsed.pathname, `/server/${Buffer.from(origin).toString('base64url')}/session/ses_abc`)
    assert.equal(parsed.searchParams.get('auth_token'), Buffer.from('opencode:pair-token-xyz').toString('base64'))
    assert.equal(pairAuth, headers.Authorization, 'pair 创建应使用 Basic 鉴权')
    assert.ok(redeemSeen, 'pair code 必须被兑换一次')
    assert.ok(!url.includes(secret), 'Basic 密码不得出现在 liveUrl')
    assert.ok(!url.includes('://opencode:'), 'liveUrl 不得使用 Basic userinfo')
  } finally {
    await new Promise(resolve => server.close(resolve))
  }
})

test('wire⑩：runner 源码钉死 cliPath/launchCli，禁止回退硬编码 cmd/open userinfo', () => {
  for (const file of [DEV, PROD]) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    assert.ok(code.includes('config.cliPath'), `${file}：launchServe 必须使用后端解析的 config.cliPath`)
    assert.ok(code.includes('launchCli('), `${file}：必须复用 cli_process.launchCli 处理 .exe/.cmd 与空格路径`)
    assert.ok(code.includes("from './cli_process.mjs'"), `${file}：缺少 cli_process 复用`)
    assert.ok(!code.includes('cmd.exe'), `${file}：不得回退硬编码 cmd.exe 启动`)
    assert.ok(!code.includes('://opencode:'), `${file}：禁止把 Basic 凭据拼进 URL userinfo`)
  }
})

test('终态 SSE 先于 prompt HTTP 返回时不丢失完成事件', async () => {
  let stream
  const server = createServer((req, res) => {
    if (req.url === '/api/session') {
      res.setHeader('Content-Type', 'application/json')
      res.end(JSON.stringify({ data: { id: 'ses_fast' } }))
    } else if (req.url === '/api/event') {
      stream = res
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      res.write(': ready\n\n')
    } else if (req.url === '/api/session/ses_fast/prompt') {
      stream.write(`data: ${JSON.stringify({ type: 'session.text.delta', data: { sessionID: 'ses_fast', delta: '完成文本' } })}\n\n`)
      stream.write(`data: ${JSON.stringify({ type: 'session.execution.succeeded', data: { sessionID: 'ses_fast' } })}\n\n`)
      setTimeout(() => res.end('{}'), 100)
    } else {
      res.writeHead(404)
      res.end()
    }
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const dir = mkdtempSync(join(tmpdir(), 'yeli-wire-race-'))
  const windows = process.platform === 'win32'
  const fake = join(dir, windows ? 'opencode.cmd' : 'opencode')
  const origin = `http://127.0.0.1:${server.address().port}`
  writeFileSync(fake, windows
    ? `@echo off\r\necho server listening on ${origin}\r\nping -n 6 127.0.0.1 >nul\r\n`
    : `#!/bin/sh\necho 'server listening on ${origin}'\nsleep 5\n`)
  if (!windows) chmodSync(fake, 0o755)
  let runner
  let deadline
  const events = []
  try {
    runner = await createRunner({ cliPath: fake, cwd: dir }, { emit: e => events.push(e), session() {} })
    const result = await Promise.race([
      runner.run('只返回文本'),
      new Promise((_, reject) => { deadline = setTimeout(() => reject(new Error('终态事件丢失')), 2000) }),
    ])
    assert.equal(result.stopReason, 'end_turn')
    assert.ok(events.some(e => e.text === '完成文本'))
  } finally {
    clearTimeout(deadline)
    await runner?.close()
    stream?.end()
    server.closeAllConnections()
    await new Promise(resolve => server.close(resolve))
    rmSync(dir, { recursive: true, force: true })
  }
})

test('wire⑤：两份副本逐字节一致（scripts 开发副本 = resources 生产副本）', () => {
  assert.equal(readFileSync(DEV, 'utf8'), readFileSync(PROD, 'utf8'), 'opencode runner 两份副本不一致——生产副本漂移')
})
