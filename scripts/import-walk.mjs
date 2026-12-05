// 临时脚本：解析各窗口视图 → 传递闭包内的 api 模块（支持相对导入，ACL 矩阵构建用）
import fs from 'fs'
import path from 'path'

const ROOT = path.resolve(import.meta.dirname, '../src')
const VIEWS = {
  hub: 'views/HubView.vue',
  settings: 'views/SettingsView.vue',
  'chat-room': 'views/ChatView.vue',
  'console-room': 'views/ConsoleView.vue',
  deskpet: 'views/deskpet/DeskPetView.vue',
  'agent-space': 'views/AgentSpaceView.vue',
  'anima-starmap': 'views/AnimaStarMapView.vue',
}

function resolveImports(file) {
  const abs = path.resolve(ROOT, file)
  if (!fs.existsSync(abs)) return []
  if (fs.statSync(abs).isDirectory()) return []
  const src = fs.readFileSync(abs, 'utf8')
  const imports = []
  const re = /from ['"]([^'"]+)['"]/g
  let m
  while ((m = re.exec(src))) imports.push(m[1])
  // also catch `import x from "..."` with double quotes single line, and dynamic import()
  const re2 = /import\(['"]([^'"]+)['"]\)/g
  while ((m = re2.exec(src))) imports.push(m[1])
  return imports
}

function resolveModule(fromFile, spec) {
  let base
  if (spec.startsWith('@/')) {
    base = path.resolve(ROOT, spec.replace('@/', ''))
  } else if (spec.startsWith('./') || spec.startsWith('../')) {
    base = path.resolve(path.dirname(path.resolve(ROOT, fromFile)), spec)
  } else {
    return null
  }
  const candidates = [
    base + '.vue',
    base + '.ts',
    base + '.tsx',
    base + '.js',
    base + '/index.vue',
    base + '/index.ts',
    base + '/index.js',
  ]
  for (const c of candidates) {
    if (fs.existsSync(c) && !fs.statSync(c).isDirectory()) {
      return path.relative(ROOT, c).replace(/\\/g, '/')
    }
  }
  return null
}

for (const [win, view] of Object.entries(VIEWS)) {
  const queue = [view]
  const visited = new Set()
  const apiModules = new Set()
  while (queue.length) {
    const f = queue.pop()
    if (visited.has(f)) continue
    visited.add(f)
    const imports = resolveImports(f)
    for (const spec of imports) {
      const resolved = resolveModule(f, spec)
      if (!resolved) continue
      if (resolved.startsWith('api/')) apiModules.add(resolved)
      if (!visited.has(resolved)) queue.push(resolved)
    }
  }
  console.log(`===== ${win} (${view}) — 共 ${visited.size} 文件 =====`)
  console.log([...apiModules].sort().join('  '))
  console.log()
}
