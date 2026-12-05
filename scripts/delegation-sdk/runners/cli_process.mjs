import { spawn, spawnSync } from 'node:child_process'

const CMD_META = /([()\][%!^"`<>&|;, *?])/g
const MAX_LINE_CHARS = 2 * 1024 * 1024

export function stopTree(proc) {
  if (!proc || proc.exitCode !== null || proc.signalCode !== null) return
  if (process.platform === 'win32' && proc.pid) {
    const out = spawnSync('taskkill', ['/pid', String(proc.pid), '/T', '/F'], { windowsHide: true })
    if (!out.error && out.status === 0) return
  }
  proc.kill()
}

// Windows batch quoting follows cross-spawn's cmd escaping (MIT, moxystudio/node-cross-spawn).
// Npm .cmd shims re-expand %* inside the batch file, so metacharacters need two escape passes.
function escapeCommand(value) {
  return String(value).replace(CMD_META, '^$1')
}

function escapeBatchArgument(value) {
  let arg = String(value)
  arg = arg.replace(/(?=(\\+?)?)\1"/g, '$1$1\\"')
  arg = arg.replace(/(?=(\\+?)?)\1$/, '$1$1')
  arg = `"${arg}"`
  return arg.replace(CMD_META, '^$1').replace(CMD_META, '^$1')
}

export function launchCli(command, args, cwd) {
  if (process.platform === 'win32' && !/\.(?:exe|com)$/i.test(command)) {
    const shellCommand = [escapeCommand(command), ...args.map(escapeBatchArgument)].join(' ')
    return spawn(process.env.ComSpec ?? 'cmd.exe', ['/d', '/s', '/c', `"${shellCommand}"`], {
      cwd,
      windowsHide: true,
      windowsVerbatimArguments: true,
    })
  }
  return spawn(command, args, { cwd, windowsHide: true })
}

export function createLineSplitter(onLine) {
  let buffer = ''
  let discarding = false
  let overflow = false

  return {
    push(chunk) {
      let text = chunk.toString()
      while (text) {
        if (discarding) {
          const newline = text.indexOf('\n')
          if (newline < 0) return
          text = text.slice(newline + 1)
          discarding = false
          continue
        }
        const newline = text.indexOf('\n')
        const piece = newline >= 0 ? text.slice(0, newline) : text
        if (buffer.length + piece.length > MAX_LINE_CHARS) {
          overflow = true
          buffer = ''
          if (newline < 0) {
            discarding = true
            return
          }
        } else {
          buffer += piece
          if (newline >= 0) {
            const line = buffer.trim()
            buffer = ''
            if (line) onLine(line)
          }
        }
        if (newline < 0) return
        text = text.slice(newline + 1)
      }
    },
    remainder() {
      return discarding ? '' : buffer
    },
    overflowed() {
      return overflow
    },
  }
}
