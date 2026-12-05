// Build regression: traverse static edges, never on-demand preview imports.
import { describe, expect, it } from 'vitest'
import { checkWindowChunks, type WindowChunk } from '../../../build/windowChunkBoundary'

function entries(): WindowChunk[] {
  return ['main.ts', 'splash.ts', 'views/SettingsView.vue', 'views/ChatView.vue', 'views/AgentSpaceView.vue']
    .map((source, index) => ({ fileName: `${index}.js`, imports: [], moduleIds: [`D:/yeli/src/${source}`] }))
}

describe('window chunk boundary', () => {
  it('allows an isolated Live2D preview chunk', () => {
    const chunks = entries()
    chunks.push({ fileName: 'preview.js', imports: [], moduleIds: ['/node_modules/pixi-live2d-display/dist/cubism4.es.js'] })
    expect(checkWindowChunks(chunks)).toEqual([])
  })

  it('rejects a shared helper pulling the plugin into an ordinary window', () => {
    const chunks = entries()
    chunks[3].imports = ['shared.js']
    chunks.push({ fileName: 'shared.js', imports: ['vendor.js'], moduleIds: [] })
    chunks.push({ fileName: 'vendor.js', imports: [], moduleIds: ['/node_modules/pixi-live2d-display/dist/cubism4.es.js'] })
    expect(checkWindowChunks(chunks)).toEqual([
      'Live2D static dependency in /src/views/ChatView.vue: 3.js -> shared.js -> vendor.js',
    ])
  })

  it('handles cycles and Windows module paths', () => {
    const chunks = entries()
    chunks[0].moduleIds = ['D:\\yeli\\src\\main.ts']
    chunks[0].imports = ['1.js']
    chunks[1].imports = ['0.js']
    expect(checkWindowChunks(chunks)).toEqual([])
  })

  it('fails closed when protected entries are missing', () => {
    expect(checkWindowChunks([])).toHaveLength(5)
  })
})
