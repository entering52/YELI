// scripts/delegation-runner-mcp.test.mjs
// 「MCP 零下放锚 · runner 侧」（账本 §7.292，2026-11-02 裁定：委派出去的
// 子 agent 一律零 MCP，本机 MCP 服务器只服务夜璃宿主自己）。
//
// 拆除前史：§7.290/§7.291 曾把 Safe 级 MCP 服务器透传给四个 runner（共享
// 转换层 mcp_servers.mjs + 按 claude/opencode/codex 各 SDK 原生形状注入 +
// deepseek fail-closed）；§7.292 依 harness 同款哲学（宿主吸收工具、子
// agent 零下放）整批拆除。本锚钉住拆除不回潮：
//   ① 两份 runner 副本（scripts/delegation-sdk 与 resources 生产副本）剥注释后
//      不得出现任何 MCP 注入/消费路径——转换层的四个入口符号零命中、
//      `mcpServers`/`mcp_servers` 字样零命中（词边界，避免误伤 codex 事件流
//      的 `mcp_tool_call`）；
//   ② 转换层 mcp_servers.mjs 不得复活（两处均不存在）；
//   ③ Rust 侧恒空集锚在同目录 mcp-delegation-wiring.test.mjs。
// 防自欺约束（§7.214 同族教训）：剥注释再扫——拆除史注释里提到这些符号，
// 扫原文会把历史当接线。
import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stripComments } from './config-contract.mjs'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const RUNNER_NAMES = ['claude', 'opencode', 'codex', 'deepseek']
const COPY_DIRS = [
  join(ROOT, 'scripts/delegation-sdk/runners'),
  join(ROOT, 'src-tauri/resources/delegation-runtime/runners'),
]

/** 转换层（已删）的全部入口符号——零命中即钉死消费路径不存在。 */
const BRIDGE_SYMBOLS = ['bridgedMcpServers', 'claudeMcpServers', 'opencodeMcpConfig', 'codexMcpConfig']

test('零下放①：四个 runner（两份副本）剥注释后不存在任何 MCP 注入路径', () => {
  for (const dir of COPY_DIRS) {
    for (const name of RUNNER_NAMES) {
      const file = join(dir, `${name}.mjs`)
      const code = stripComments(readFileSync(file, 'utf8'), false)
      for (const symbol of BRIDGE_SYMBOLS) {
        assert.ok(!code.includes(symbol), `${file}：仍引用已拆除的转换层符号 ${symbol}`)
      }
      assert.ok(!/\bmcpServers\b/.test(code), `${file}：出现 mcpServers 注入路径——零下放被破坏`)
      assert.ok(!/\bmcp_servers\b/.test(code), `${file}：出现 mcp_servers 声明键——零下放被破坏`)
    }
  }
})

test('零下放②：转换层 mcp_servers.mjs 不得复活（两份副本目录均不存在）', () => {
  for (const dir of COPY_DIRS) {
    assert.ok(!existsSync(join(dir, 'mcp_servers.mjs')),
      `${dir}/mcp_servers.mjs 复活 ⇒ runner 侧又有了按 SDK 形状注入的能力，违背零下放裁定`)
  }
})
