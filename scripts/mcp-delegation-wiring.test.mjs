// scripts/mcp-delegation-wiring.test.mjs
// 「MCP 零下放锚 · Rust 侧」（账本 §7.292，2026-11-02 裁定：委派出去的
// 子 agent 一律零 MCP，本机 MCP 服务器只服务夜璃宿主自己）。
//
// 演变史：§7.239 建透传桥（mcp_bridge.rs 三元分区 + Confirm 级确认门）→
// §7.290 把 resolve_bridged_mcp_servers 接进 ProcessManager::spawn →
// §7.291 runner 侧消费落地 → §7.292 **整批拆除**（债 C/D 以拆除方案销账）。
// 本锚从"接线锚"翻转为"零下放锚"：钉死拆除不回潮——
//   ① process_manager 不再解析/透传 MCP 清单（resolve_bridged_mcp_servers 调用零命中）；
//   ② Claude Code CLI 驱动不向子进程传任何 MCP 配置（claude_cli.rs 无 --mcp-config + 纪律注释在位；
//      2026-12-09 Node delegation-sdk 桥移除，原「桥 init mcpServers 恒空集」随桥一起退役）；
//   ③ ACP session/new 的 mcpServers 恒为空集（client.rs 写死 + 注释在位）；
//   ④ 透传桥 mcp_bridge.rs 与 args 凭据校验 validate_mcp_args 不得复活。
// 防自欺约束（§7.214/§7.290 同族教训）：剥注释再扫——拆除史注释里提到这些
// 符号，扫原文会把历史当接线；反向断言（"不得出现"）尤其如此。
import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stripComments } from './config-contract.mjs'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const PM = join(ROOT, 'src-tauri/crates/yeli-core/src/orchestrator/process_manager.rs')
const CLAUDE_CLI = join(ROOT, 'src-tauri/crates/yeli-core/src/orchestrator/claude_cli.rs')
const CLAUDE_BG = join(ROOT, 'src-tauri/crates/yeli-core/src/orchestrator/claude_cli/background.rs')
const ACP_CLIENT = join(ROOT, 'src-tauri/crates/yeli-core/src/orchestrator/acp/client.rs')
const MCP_BRIDGE = join(ROOT, 'src-tauri/crates/yeli-core/src/orchestrator/acp/mcp_bridge.rs')
const MCP_POLICY = join(ROOT, 'src-tauri/crates/yeli-core/src/mcp_policy.rs')

const pm = stripComments(readFileSync(PM, 'utf8'), false)
const claudeCli = stripComments(readFileSync(CLAUDE_CLI, 'utf8'), false)
const claudeBg = stripComments(readFileSync(CLAUDE_BG, 'utf8'), false)
const acpClient = stripComments(readFileSync(ACP_CLIENT, 'utf8'), false)
const mcpPolicy = stripComments(readFileSync(MCP_POLICY, 'utf8'), false)
// 注释锚用原文：stripComments 会把注释剥掉，注释本身就是要钉的东西。
const claudeCliRaw = readFileSync(CLAUDE_CLI, 'utf8')
const acpClientRaw = readFileSync(ACP_CLIENT, 'utf8')

/** 恰好一次：0 次=锚失效（被改掉），≥2 次=substring 撞车（§7.44 那族踩过）。 */
function exactlyOnce(code, needle, where) {
  const first = code.indexOf(needle)
  assert.ok(first >= 0, `${where}：找不到「${needle}」⇒ 恒空集锚被改掉，零下放纪律悬空`)
  assert.ok(
    code.indexOf(needle, first + needle.length) < 0,
    `${where}：「${needle}」出现多次 ⇒ 漂移或撞车，锚在数错东西`,
  )
}

test('零下放①：ProcessManager 不再解析/透传 MCP 清单', () => {
  assert.ok(!pm.includes('resolve_bridged_mcp_servers'),
    'process_manager.rs 又在解析 MCP 清单 ⇒ 透传链路复活，违背零下放裁定（§7.292）')
})

test('零下放②：Claude Code CLI 驱动不向子进程传 MCP 配置', () => {
  for (const [where, code] of [['claude_cli.rs', claudeCli], ['claude_cli/background.rs', claudeBg]]) {
    assert.ok(!/--mcp-config|mcpServers|mcp_servers/.test(code),
      `${where} 出现 MCP 配置透传 ⇒ 违背零下放裁定（§7.292）`)
  }
  exactlyOnce(claudeCliRaw, '零下放：不向子进程传任何 MCP 配置', 'claude_cli.rs 零下放注释')
})

test('零下放③：ACP session/new 的 mcpServers 恒为空集', () => {
  exactlyOnce(acpClient, 'mcpServers: Vec::new()', 'acp/client.rs new_session')
  exactlyOnce(acpClientRaw, '刻意空集，不下降到子 agent', 'acp/client.rs 零下放注释')
})

test('零下放④：透传桥与 args 凭据校验不得复活', () => {
  assert.ok(!existsSync(MCP_BRIDGE), 'mcp_bridge.rs 复活 ⇒ 透传桥回来了（§7.292 已整文件拆除）')
  assert.ok(!mcpPolicy.includes('validate_mcp_args'),
    'validate_mcp_args 复活 ⇒ args 凭据校验是透传专用件（债 C 已以拆除销账），本机侧用不到')
})
