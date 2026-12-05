import { spawn } from 'node:child_process'
import readline from 'node:readline'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../../', import.meta.url))
const bridge = process.argv[2] ? path.resolve(process.argv[2]) : fileURLToPath(new URL('./bridge.mjs', import.meta.url))
const agents = process.argv.slice(3).length ? process.argv.slice(3) : ['claude', 'codex', 'opencode', 'deepseek']

for (const agent of agents) {
  await new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [bridge], {
      cwd: root,
      stdio: ['pipe', 'pipe', 'inherit'],
      windowsHide: true,
    })
    const timeout = setTimeout(() => {
      child.kill()
      reject(new Error(`${agent} 启动冒烟超时`))
    }, 120000)
    const lines = readline.createInterface({ input: child.stdout })
    lines.on('line', line => {
      const message = JSON.parse(line)
      if (message.type === 'fatal') {
        clearTimeout(timeout)
        child.kill()
        reject(new Error(`${agent}: ${message.error}`))
      }
      if (message.type === 'ready') {
        child.stdin.write(`${JSON.stringify({ type: 'cancel' })}\n`)
        child.stdin.end()
      }
    })
    child.on('error', reject)
    child.on('exit', code => {
      clearTimeout(timeout)
      lines.close()
      if (code === 0) {
        console.log(`${agent}: ready + clean shutdown`)
        resolve()
      } else {
        reject(new Error(`${agent} 退出码 ${code}`))
      }
    })
    child.stdin.write(`${JSON.stringify({
      type: 'init',
      agent,
      cwd: root,
      approvalMode: 'auto',
      forbiddenPaths: [],
    })}\n`)
  })
}
