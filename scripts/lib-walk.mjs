// scripts/lib-walk.mjs
// 目录遍历的**唯一一份**实现（减法重构：合并三份逐字节相同的 walk）。
//
// 原先是 `ipc-surface.test.mjs:25-33` / `rpc-wire.test.mjs:26-34` / `window-labels.test.mjs:25-33`
// 三份逐字节相同的副本（`config-contract.mjs` 与 `event-payload.test.mjs` 是**另一个**变体，
// 黑名单集合与调用形状不同，刻意不动）。函数体从副本逐字搬入，只把 `SKIP_DIRS` 与 `norm`
// 收进本文件（它们原本也只在 walk 里使用）。
//
// 行为契约（三份副本一致，搬动未改）：
//   · 递归收集目录下的**文件**，目录按 SKIP_DIRS 跳过；
//   · 返回值是**正斜杠**路径（Windows 上 join 给反斜杠 ⇒ 所有按 startsWith/相对切片都用它）；
//   · `out` 可由调用方传入（window-labels 用 `.concat(walk(...))` 拼多棵树）。
import { readdirSync, statSync } from 'node:fs'
import { join, sep } from 'node:path'

const norm = (p) => p.split(sep).join('/')
const SKIP_DIRS = new Set(['target', 'node_modules', 'dist', 'bindings', '.git', 'gen'])

export function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) {
      if (!SKIP_DIRS.has(name)) walk(p, out)
    } else out.push(norm(p))
  }
  return out
}
