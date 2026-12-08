// L5 build boundary: windows must not execute the Cubism plugin before SDK loading.
// Rules: isolated window contexts; retain dynamic import boundaries rather than preload every window.
// SDK 现在按需动态注入（index.html 不再同步加载），所以连 hub / 桌宠也不允许静态依赖 cubism4：
// 它们必须经 useLive2D.ensureManager 的「loadLive2DSDK → 动态 import(Live2DManager)」才能碰渲染栏。
import type { Plugin } from 'vite'

export interface WindowChunk {
  fileName: string
  imports: string[]
  moduleIds: string[]
}

const protectedModules = [
  '/src/main.ts',
  '/src/splash.ts',
  '/src/views/HubView.vue',
  '/src/views/deskpet/DeskPetView.vue',
  '/src/views/SettingsView.vue',
  '/src/views/ChatView.vue',
  '/src/views/AgentSpaceView.vue',
]

export function checkWindowChunks(chunks: WindowChunk[]): string[] {
  const errors: string[] = []
  const byName = new Map(chunks.map(chunk => [chunk.fileName, chunk]))
  const normalize = (id: string) => id.replace(/\\/g, '/').split('?')[0]

  for (const source of protectedModules) {
    const roots = chunks.filter(chunk => chunk.moduleIds.some(id => normalize(id).endsWith(source)))
    if (!roots.length) {
      errors.push(`Window entry missing from bundle: ${source}`)
      continue
    }
    const visited = new Set<string>()
    const visit = (chunk: WindowChunk, chain: string[]) => {
      if (visited.has(chunk.fileName)) return
      visited.add(chunk.fileName)
      const path = [...chain, chunk.fileName]
      if (chunk.moduleIds.some(id => normalize(id).includes('/pixi-live2d-display/'))) {
        errors.push(`Live2D static dependency in ${source}: ${path.join(' -> ')}`)
        return
      }
      for (const name of chunk.imports) {
        const dependency = byName.get(name)
        if (dependency) visit(dependency, path)
      }
    }
    // Follow static imports only: loading ModelSettings' preview on demand is intentional.
    roots.forEach(root => visit(root, []))
  }
  return errors
}

export function windowChunkBoundary(): Plugin {
  return {
    name: 'yeli-window-chunk-boundary',
    apply: 'build',
    generateBundle(_options, bundle) {
      const chunks: WindowChunk[] = []
      for (const output of Object.values(bundle)) {
        if (output.type !== 'chunk') continue
        chunks.push({ fileName: output.fileName, imports: output.imports, moduleIds: Object.keys(output.modules) })
      }
      const errors = checkWindowChunks(chunks)
      if (errors.length) this.error(errors.join('\n'))
    },
  }
}
