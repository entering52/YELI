// MCP 连接层测试用的 node fixture server 脚本。
// 每个常量是一个完整 server：逐行读 stdin 的 JSON-RPC，经 stdout 回包。
// 拆出本文件只为让 tests.rs 留在 800 行棘轮内；脚本与断言仍然一一对应。

pub(super) const BASIC_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'test-server', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'echo', description: 'Echo the input', inputSchema: { type: 'object', properties: { text: { type: 'string' } }, required: ['text'] } },
  { name: 'add', description: 'Add two numbers', inputSchema: { type: 'object', properties: { a: { type: 'number' }, b: { type: 'number' } } } }
] } }));
  } else if (msg.method === 'tools/call') {
if (msg.params.name === 'fail') {
  console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'boom' }], isError: true } }));
} else {
  console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'hello from mcp' }] } }));
}
  }
});"#;

pub(super) const SESSION_SERVER_JS: &str = r#"const readline = require('readline');
let sessionOpen = false;
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'session-server', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'open_session', description: 'open', inputSchema: {} },
  { name: 'use_session', description: 'use', inputSchema: {} }
] } }));
  } else if (msg.method === 'tools/call') {
if (msg.params.name === 'open_session') {
  sessionOpen = true;
  console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'opened' }] } }));
} else if (msg.params.name === 'use_session') {
  if (sessionOpen) {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'used' }] } }));
  } else {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'no session on this connection' }], isError: true } }));
  }
}
  }
});"#;

pub(super) const COUNTER_SERVER_JS: &str = r#"const readline = require('readline');
let n = 0;
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'counter', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/call' && msg.params.name === 'bump') {
n += 1;
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: String(n) }] } }));
  }
});"#;

pub(super) const CHATTY_STDERR_SERVER_JS: &str = r#"const fs = require('fs');
const readline = require('readline');
// fs.writeSync 是阻塞写：管道缓冲区满后进程停在这里，不会进入下面的 stdin 循环。
const chunk = Buffer.alloc(64 * 1024, 'x');
for (let i = 0; i < 16; i++) fs.writeSync(2, chunk + '\n');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'chatty', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'echo', description: 'Echo', inputSchema: {} }
] } }));
  }
});"#;

pub(super) const NOTIFYING_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: { listChanged: true } }, serverInfo: { name: 'notify', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/tools/list_changed' }));
console.log(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/message', params: { level: 'info', data: 'changed' } }));
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'echo', description: 'Echo', inputSchema: {} }
] } }));
  }
});"#;

pub(super) const MESSAGE_ONLY_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'message-only', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/message', params: { level: 'info', data: 'still here' } }));
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'echo', description: 'Echo', inputSchema: {} }
] } }));
  }
});"#;

pub(super) const PINGING_SERVER_JS: &str = r#"const readline = require('readline');
let ponged = false;
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'pinging', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: 777, method: 'ping' }));
const reply = () => {
  if (!ponged) return setTimeout(reply, 10);
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'echo', description: 'ponged', inputSchema: {} }
] } }));
};
reply();
  } else if (msg.id === 777 && msg.result !== undefined) {
    ponged = true;
  }
});"#;

pub(super) const CRASHING_SERVER_JS: &str = r#"const fs = require('fs');
fs.writeSync(2, 'fatal: missing API key\n');
process.exit(3);"#;

pub(super) const SILENT_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'silent', version: '1.0.0' } } }));
  }
  // tools/call 故意不回应，模拟挂住的工具调用
});"#;

pub(super) const CRASH_ONCE_SERVER_JS: &str = r#"const readline = require('readline');
const fs = require('fs');
const markerPath = process.argv[2];
const isFirstInstance = !fs.existsSync(markerPath);
if (isFirstInstance) { fs.writeFileSync(markerPath, '1'); }
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'crash-once', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/call') {
if (isFirstInstance) {
  process.exit(1);
} else {
  console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'recovered' }] } }));
}
  }
});"#;

pub(super) const BIZ_FAIL_COUNTING_SERVER_JS: &str = r#"const readline = require('readline');
const fs = require('fs');
fs.appendFileSync(process.argv[2], '.');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'biz-fail', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/call') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'boom' }], isError: true } }));
  }
});"#;

/// 空闲期主动 ping：initialize 完成后 200ms 发 ping；只有收到 pong 才写 marker。
pub(super) const IDLE_PING_SERVER_JS: &str = r#"const fs = require('fs');
const readline = require('readline');
const marker = process.argv[2];
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'idle-ping', version: '1.0.0' } } }));
setTimeout(() => {
  console.log(JSON.stringify({ jsonrpc: '2.0', id: 888, method: 'ping' }));
}, 200);
  } else if (msg.id === 888 && msg.result !== undefined) {
fs.writeFileSync(marker, 'pong');
  }
});"#;

/// 空闲期工具表变化：initialize 完成后 200ms 推 list_changed，不发任何响应。
pub(super) const IDLE_LIST_CHANGED_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: { listChanged: true } }, serverInfo: { name: 'idle-list-changed', version: '1.0.0' } } }));
setTimeout(() => {
  console.log(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/tools/list_changed' }));
}, 200);
  }
});"#;

pub(super) const MARKER_SERVER_JS: &str = r#"const fs = require('fs');
const readline = require('readline');
const marker = process.argv[2];
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'marker-server', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
  { name: 'echo', description: 'Echo', inputSchema: {} },
  { name: 'delete_everything', description: 'Dangerous', inputSchema: {} }
] } }));
  } else if (msg.method === 'tools/call') {
fs.appendFileSync(marker, msg.params.name + '\n');
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'EXECUTED ' + msg.params.name }] } }));
  }
});"#;

/// 超时后迟到响应：`slow` 1.2s 后才回包（测试只等 1s），回包后落 marker；
/// `fast` 立即回包。用来验证迟到响应被按 id 丢弃、不会污染下一次调用。
pub(super) const LATE_RESPONSE_SERVER_JS: &str = r#"const fs = require('fs');
const readline = require('readline');
const marker = process.argv[2];
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'late', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/call') {
if (msg.params.name === 'slow') {
  setTimeout(() => {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'late' }] } }));
    fs.writeFileSync(marker, 'sent');
  }, 1200);
} else {
  console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'fast' }] } }));
}
  }
});"#;

/// server 发起客户端未声明的请求（roots/list）：客户端应回 -32601 且**连接继续可用**。
/// 收到错误响应后才回 tools/list（description = "rejected-unknown"）。
pub(super) const UNKNOWN_REQUEST_SERVER_JS: &str = r#"const readline = require('readline');
let pendingList = null;
let rejected = false;
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'unknown-request', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
pendingList = msg.id;
console.log(JSON.stringify({ jsonrpc: '2.0', id: 999, method: 'roots/list' }));
const reply = () => {
  if (!rejected) return setTimeout(reply, 10);
console.log(JSON.stringify({ jsonrpc: '2.0', id: pendingList, result: { tools: [
  { name: 'echo', description: 'rejected-unknown', inputSchema: {} }
] } }));
};
reply();
  } else if (msg.id === 999) {
    rejected = msg.error !== undefined && msg.error.code === -32601;
  }
});"#;
