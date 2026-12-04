#!/usr/bin/env node
// plugins/example-echo/backend.js — 最小插件后端示例（NDJSON JSON-RPC 2.0 over stdio）
//
// 线协议: 每行一个 JSON 对象。宿主 → 插件为请求（initialize / tools/list /
// tools/call / hooks/call）或通知（shutdown）；插件 → 宿主仅回响应。
// 日志写 stderr（宿主透传到 plugin://log 事件；stdout 是协议通道，禁止写日志）。

const readline = require('readline')

// ── 工具实现注册表（tools/list 与 tools/call 共用）──
const TOOLS = [
  {
    name: 'echo',
    description: '原样回显输入文本（插件系统示例工具）',
    inputSchema: {
      type: 'object',
      properties: {
        text: { type: 'string', description: '要回显的文本' },
      },
      required: ['text'],
    },
    dangerLevel: 'safe',
  },
]

function callTool(name, args) {
  if (name === 'echo') {
    return [{ type: 'text', text: `echo: ${String(args.text ?? '')}` }]
  }
  throw new Error(`未知工具: ${name}`)
}

// ── JSON-RPC 分发 ──
function handleRequest(msg) {
  const { id, method, params } = msg
  switch (method) {
    case 'initialize':
      return {
        serverInfo: { name: 'example-echo', version: '0.1.0' },
        tools: TOOLS,
        hooks: [],
      }
    case 'tools/list':
      return { tools: TOOLS }
    case 'tools/call':
      return { content: callTool(params.name, params.arguments || {}), isError: false }
    case 'hooks/call':
      // 未订阅 hook；回 continue（协议容错）
      return { decision: 'continue', message: '' }
    default:
      throw new Error(`未知方法: ${method}`)
  }
}

const rl = readline.createInterface({ input: process.stdin })
rl.on('line', (line) => {
  line = line.trim()
  if (!line) return
  let msg
  try {
    msg = JSON.parse(line)
  } catch (e) {
    process.stderr.write(`[example-echo] 非 JSON 行: ${e.message}\n`)
    return
  }
  // 通知（无 id）不回响应
  if (msg.id === undefined || msg.id === null) {
    if (msg.method === 'shutdown') process.exit(0)
    return
  }
  try {
    const result = handleRequest(msg)
    process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', id: msg.id, result })}\n`)
  } catch (e) {
    process.stdout.write(
      `${JSON.stringify({
        jsonrpc: '2.0',
        id: msg.id,
        error: { code: -32603, message: e.message },
      })}\n`,
    )
  }
})
rl.on('close', () => process.exit(0))
