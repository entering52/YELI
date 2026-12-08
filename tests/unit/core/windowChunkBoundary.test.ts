// Build regression: traverse static edges, never on-demand preview imports.
import { describe, expect, it } from 'vitest'
import { checkWindowChunks, type WindowChunk } from '../../../build/windowChunkBoundary'

const SOURCES = [
  'main.ts', 'splash.ts',
  'views/HubView.vue', 'views/deskpet/DeskPetView.vue',
  'views/SettingsView.vue', 'views/ChatView.vue', 'views/AgentSpaceView.vue',
]

function entries(): WindowChunk[] {
  return SOURCES.map((source, index) => ({ fileName: `${index}.js`, imports: [], moduleIds: [`D:/yeli/src/${source}`] }))
}
const at = (source: string) => SOURCES.indexOf(source)
const CUBISM = '/node_modules/pixi-live2d-display/dist/cubism4.es.js'

describe('window chunk boundary', () => {
  it('allows an isolated Live2D preview chunk', () => {
    const chunks = entries()
    chunks.push({ fileName: 'preview.js', imports: [], moduleIds: [CUBISM] })
    expect(checkWindowChunks(chunks)).toEqual([])
  })

  it('rejects a shared helper pulling the plugin into an ordinary window', () => {
    const chunks = entries()
    const chat = at('views/ChatView.vue')
    chunks[chat].imports = ['shared.js']
    chunks.push({ fileName: 'shared.js', imports: ['vendor.js'], moduleIds: [] })
    chunks.push({ fileName: 'vendor.js', imports: [], moduleIds: [CUBISM] })
    expect(checkWindowChunks(chunks)).toEqual([
      `Live2D static dependency in /src/views/ChatView.vue: ${chat}.js -> shared.js -> vendor.js`,
    ])
  })

  // SDK 按需注入后，hub / 桌宠的模块求值期同样不允许碰 cubism4（守卫要求 SDK 先就绪），
  // 它们只能走 useLive2D 的「loadLive2DSDK → 动态 import(Live2DManager)」。
  it.each(['views/HubView.vue', 'views/deskpet/DeskPetView.vue'])('rejects a static Live2D dependency in %s', (source) => {
    const chunks = entries()
    const index = at(source)
    chunks[index].imports = ['live2d-manager.js']
    chunks.push({ fileName: 'live2d-manager.js', imports: [], moduleIds: [CUBISM] })
    expect(checkWindowChunks(chunks)).toEqual([
      `Live2D static dependency in /src/${source}: ${index}.js -> live2d-manager.js`,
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
    expect(checkWindowChunks([])).toHaveLength(SOURCES.length)
  })
})
