// scripts/delegation-adversarial.test.mjs
// 委托编排层架构契约（2026-12-09 重构：Node delegation-sdk 整体移除，改为 Rust 原生 ACP + Claude CLI）。
// 静态锚，不启动任何外部 agent、不联网、不装依赖。跑法：node --test scripts/delegation-adversarial.test.mjs
//
// 钉死的事实：
//   ① Node 桥接层不得复活：scripts/delegation-sdk、prepare-delegation-runtime.mjs、
//      src-tauri/resources/delegation-runtime 都不存在；tauri.conf.json 的 beforeBuildCommand
//      与 bundle.resources 不再引用它们；Rust 源码（剥注释）不再出现 bridge.mjs / SdkRuntime / SdkClient。
//   ② 白名单恰好 4 项，且传输协议是唯一真相源：opencode/dsh/cmd → ACP，claude → ClaudeCli。
//   ③ Windows `cmd` 撞名防护在位：command_code 打 shadows_system_command，探测走跳过系统目录的定位器。
//   ④ 前端展示表与 AdapterName 类型只列这 4 项。
// 行为层的对抗断言（坏行/巨型行、权限 fail-closed、cancel、.cmd 元字符注入、--bg 关联/清理）
// 已迁入 Rust 单测：orchestrator/claude_cli/tests.rs、claude_cli/background/tests.rs、cli_spawn.rs。

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { stripComments } from './config-contract.mjs'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const ORCH = path.join(ROOT, 'src-tauri', 'crates', 'yeli-core', 'src', 'orchestrator')
const read = (...parts) => readFileSync(path.join(...parts), 'utf8').replace(/\r\n/g, '\n')

function rustFiles(dir, out = []) {
  for (const name of readdirSync(dir)) {
    if (['target', 'vendor', 'node_modules'].includes(name)) continue
    const full = path.join(dir, name)
    if (statSync(full).isDirectory()) rustFiles(full, out)
    else if (name.endsWith('.rs')) out.push(full)
  }
  return out
}

test('① Node 桥接层与打包步骤不得复活', () => {
  for (const rel of [
    'scripts/delegation-sdk',
    'scripts/prepare-delegation-runtime.mjs',
    'src-tauri/resources/delegation-runtime',
    'src-tauri/crates/yeli-core/src/orchestrator/sdk_client.rs',
  ]) {
    assert.ok(!existsSync(path.join(ROOT, rel)), `${rel} 复活 ⇒ Node 委托运行时回来了`)
  }
  const conf = JSON.parse(read(ROOT, 'src-tauri', 'tauri.conf.json'))
  assert.equal(conf.build.beforeBuildCommand, 'npm run build', 'beforeBuildCommand 只保留前端构建')
  const stale = conf.bundle.resources.filter(entry => /delegation-runtime|bridge\.mjs|node\.exe/.test(entry))
  assert.deepEqual(stale, [], 'bundle.resources 不得再打包 Node 委托运行时')
  const offenders = []
  for (const file of rustFiles(path.join(ROOT, 'src-tauri'))) {
    const code = stripComments(readFileSync(file, 'utf8'), false)
    for (const needle of ['bridge.mjs', 'delegation-sdk', 'delegation-runtime', 'SdkRuntime', 'SdkClient', 'sdk_client']) {
      if (code.includes(needle)) offenders.push(`${path.relative(ROOT, file)}: ${needle}`)
    }
  }
  assert.deepEqual(offenders, [], 'Rust 代码仍引用 Node 桥接层')
})

test('② 白名单恰好 4 项，传输协议由注册表声明', () => {
  const registry = stripComments(read(ORCH, 'agent_registry.rs'), false)
  const block = registry.slice(registry.indexOf('pub const AGENT_WHITELIST'))
  const names = [...block.matchAll(/name:\s*"([^"]+)"/g)].map(m => m[1])
  assert.deepEqual(names, ['opencode', 'claude', 'deepseek', 'command_code'])
  const clis = [...block.matchAll(/cli:\s*Some\("([^"]+)"\)/g)].map(m => m[1])
  assert.deepEqual(clis, ['opencode', 'claude', 'dsh', 'cmd'])
  const transports = [...block.matchAll(/transport:\s*AgentTransport::(\w+)/g)].map(m => m[1])
  assert.deepEqual(transports, ['Acp', 'ClaudeCli', 'Acp', 'Acp'])
  assert.ok(/args:\s*&\["--profile",\s*"acp"\]/.test(block), 'dsh 必须以 --profile acp 启动')
  assert.equal((block.match(/unsupported_reason:\s*None/g) ?? []).length, 4, '4 项全部解锁')
  const pm = stripComments(read(ORCH, 'process_manager.rs'), false)
  assert.ok(pm.includes('DelegationClient::launch('), 'ProcessManager 必须经统一客户端抽象启动')
  const client = stripComments(read(ORCH, 'delegation_client.rs'), false)
  assert.ok(/AgentTransport::Acp\s*\{\s*args\s*\}\s*=>\s*AcpClient::launch_cancellable/.test(client), 'ACP 路由缺失')
  assert.ok(/AgentTransport::ClaudeCli\s*=>/.test(client), 'Claude CLI 路由缺失')
})

test('③ Windows cmd 撞名防护在位', () => {
  const registry = stripComments(read(ORCH, 'agent_registry.rs'), false)
  const commandCode = registry.slice(registry.indexOf('name: "command_code"'))
  assert.ok(/shadows_system_command:\s*true/.test(commandCode.slice(0, 600)), 'command_code 必须标记撞名')
  const detection = stripComments(read(ORCH, 'agent_registry', 'detection.rs'), false)
  assert.ok(detection.includes('find_cli_avoiding_system(command)'), '撞名条目必须跳过系统目录定位')
  assert.ok(detection.includes('VersionCheck::RejectWindowsShell'), '撞名条目必须校验 --version 输出')
})

test('④ 前端展示表与类型只列 4 个 agent', () => {
  const meta = read(ROOT, 'src', 'core', 'delegation', 'agentMeta.ts')
  const table = meta.slice(meta.indexOf('AGENT_META'), meta.indexOf('}\n', meta.indexOf('AGENT_META')))
  const keys = [...table.matchAll(/^\s+(\w+):\s*\{/gm)].map(m => m[1])
  assert.deepEqual(keys, ['opencode', 'claude', 'deepseek', 'command_code'])
  const types = read(ROOT, 'src', 'core', 'delegation', 'types.ts')
  const union = types.slice(types.indexOf('export type AdapterName'))
  const members = [...union.matchAll(/\|\s*'(\w+)'/g)].map(m => m[1])
  assert.deepEqual(members, ['opencode', 'claude', 'deepseek', 'command_code'])
})

test('⑤ package.json 不得重新依赖 agent SDK', () => {
  const sdkNames = ['@anthropic-ai/claude-agent-sdk', '@deepseek-ai/dsh-sdk-client', '@openai/codex-sdk', '@opencode-ai/sdk']
  const pkg = JSON.parse(read(ROOT, 'package.json'))
  for (const name of sdkNames) {
    assert.ok(!(name in (pkg.dependencies ?? {})) && !(name in (pkg.devDependencies ?? {})), `package.json 不得依赖 ${name}`)
  }
  const lock = JSON.parse(read(ROOT, 'package-lock.json'))
  const offenders = Object.keys(lock.packages ?? {}).filter(key => sdkNames.some(name => key.includes(name)))
  assert.deepEqual(offenders, [], 'package-lock.json 残留 agent SDK 条目')
})
