// 模型库的每次变更必须是「一笔事务」：配置先落盘，落成功了才认这张卡片、才动不可逆的磁盘目录。
// 旧实现有三处会留下鬼状态：
// ① 导入 —— 卡片 push 后 `registered=true`，配置写失败时清理条件 `!registered` 直接跳过，
//    于是弹了「导入失败」但卡片和磁盘目录都还在（重启后卡片消失、目录变孤儿）。
// ② 删除 —— 先 `deleteModelFolder` 再写配置，写失败后配置里仍留着指向已删目录的卡片，
//    点它必然加载失败；降级时更彻底：配置根本没写，磁盘却已经没了。
// ③ `saveModelsConfig` 把 emit 和两次配置写放同一个 try —— 配置已存成功、只是广播失败，
//    也会被当成「保存失败」上抛，导入路径据此回滚一个已经存好的模型。
//
// 第二百五十批在同一个文件里补了三条：删除前的确认**必须问得到、也退得回**。
// 起因不是读代码，是真机量出来的 —— 原生 `confirm()` 在本应用静默返回 true 且完全没有 UI，
// 所以旧代码里那句 `if (!confirm(...)) return` 一直是空转（详见 `nativeDialogBan.test.ts` 文件头）。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { mockConvertFileSrc } from '../../mocks/tauri-core'
import { mockMkdir, mockWriteFile } from '../../mocks/tauri-fs'
import { mockAppDataDir, mockJoin } from '../../mocks/tauri-path'
import { mockEmit } from '../../mocks/tauri-event'
import { EVENT } from '@/types/events'
import type { ModelEntry } from '@/types/config'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  set: vi.fn(),
  deleteModelFolder: vi.fn(),
  loadAsync: vi.fn(),
  loadLive2DSDK: vi.fn(),
  getSdkFailureReason: vi.fn(),
  confirm: vi.fn(),
  notify: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: mocks.get, set: mocks.set }),
}))
// 破坏性操作的确认与失败提示必须走应用内弹窗。原生 `confirm()` 在本应用**静默返回 true 且没有 UI**
// （真机：点删除后 5 秒 / 20 次 list_windows 轮询零新窗口，模型已删），所以「有没有问用户」
// 这件事只能由这个 mock 的调用记录来证明，不能由"代码里写了 confirm"来证明。
vi.mock('@/composables/useConfirm', () => ({
  useConfirm: () => ({ confirm: mocks.confirm, notify: mocks.notify, active: { value: null }, settle: vi.fn() }),
}))
// imageRefPath 是 useImageRefs 的传递依赖（ModelSettings 复用 toAssetUrl）；这里补个替身，
// 防将来测试走到解析分支时因「mock 工厂缺导出」整文件红。
vi.mock('@/api/fs', () => ({ deleteModelFolder: mocks.deleteModelFolder, imageRefPath: vi.fn() }))
vi.mock('@/core/live2dSdk', () => ({ loadLive2DSDK: mocks.loadLive2DSDK, getSdkFailureReason: mocks.getSdkFailureReason }))
vi.mock('jszip', () => ({ default: { loadAsync: mocks.loadAsync } }))
// 离线截帧用的临时渲染器：真 PIXI 在 jsdom 起不来，且这里只关心事务顺序
vi.mock('@/core/Live2DManager', () => ({
  Live2DManager: vi.fn(function () {
    return { loadModel: vi.fn(async () => {}), destroyApp: vi.fn() }
  }),
}))

import ModelSettings from '@/views/settings/ModelSettings.vue'

/** 写类失败（非降级）：配置键存在但写入被后端拒绝 */
const HARD_FAIL = { code: 'CONFIG_ERROR', message: '配置写入失败：sqlite busy' }
/** 降级：ConfigManager 不可用（写类路径 rethrow，由 isConfigDegradedError 识别） */
const DEGRADED = { code: 'CONFIG_UNAVAILABLE', message: '配置存储不可用，已按默认值降级' }

const ENTRY_JSON = {
  Version: '3.0.0',
  FileReferences: { Moc: 'Haru.moc3', Textures: ['Haru.2048/texture_00.png'] },
  Layouts: {},
  Groups: [],
}

const ZIP_ENTRIES = ['Haru.model3.json', 'Haru.moc3', 'Haru.2048/texture_00.png']

/** 合法 moc3 头 = ASCII `MOC3` + 4 个任意字节（批 264 · C-2b 起导入期会校验内容魔数） */
const MOC3_BYTES = new Uint8Array([0x4d, 0x4f, 0x43, 0x33, 0, 0, 0, 0])

/** 伪 ZIP：只实现 ModelSettings 用到的 files 表 + async() —— 真 jszip 不必进单测。
 *  条目名逐字保留（含反斜杠/中文/编码形态），用来验证调用方拿的是不是真实 zip 键。 */
const fakeZipFrom = (entries: Record<string, Uint8Array | string>) => ({
  files: Object.fromEntries(
    Object.entries(entries).map(([name, content]) => [name, { dir: false, async: async () => content }]),
  ),
})

/** 默认包；`mocBytes` 可覆盖，用来构造「文件存在但内容不是 moc3」的假包。 */
const fakeZip = (mocBytes: Uint8Array = MOC3_BYTES) => fakeZipFrom(
  Object.fromEntries(ZIP_ENTRIES.map(name => [
    name,
    name.endsWith('.model3.json')
      ? JSON.stringify(ENTRY_JSON)
      : name.endsWith('.moc3')
        ? mocBytes
        : new Uint8Array([1, 2, 3]),
  ])),
)

/** Moc 引用是百分号编码的相对 URI，zip 条目保留原始中文名（C-2a 的归一规则） */
const ENCODED_ENTRY_JSON = {
  Version: '3.0.0',
  FileReferences: { Moc: '%E8%A7%92%E8%89%B2.moc3', Textures: ['角色.2048/texture_00.png'] },
  Layouts: {},
  Groups: [],
}

const model = (id: string, name: string, dir: string): ModelEntry => ({
  id,
  name,
  path: `http://asset.localhost/models/${dir}/${name}.model3.json`,
  dir,
  defScale: 0.15,
  defX: -15,
  defY: -10,
  preview: 'data:image/png;base64,AAA',
})

let wrapper: VueWrapper | null = null

async function mountLibrary(registry: ModelEntry[], activeId: string): Promise<VueWrapper> {
  mocks.get.mockImplementation(async (key: string) => (key === 'yeli_models' ? registry : activeId))
  const w = mount(ModelSettings)
  await (w.vm as unknown as { loadModels: () => Promise<void> }).loadModels()
  await flushPromises()
  return w
}

/** 走真实的 <input type=file> change 链：defineProperty 注入 files，再 trigger */
async function pickZip(w: VueWrapper, fileName = 'haru.zip'): Promise<void> {
  const input = w.find('input[type="file"]')
  Object.defineProperty(input.element, 'files', {
    value: [new File(['zipbytes'], fileName, { type: 'application/zip' })],
    configurable: true,
  })
  await input.trigger('change')
  // 导入链里有一个真实的 800ms 截帧等待 + 1500ms 进度复位，用 fake timers 一次推平
  await vi.advanceTimersByTimeAsync(3000)
  await flushPromises()
}

/** 应用内提示的文案（迁移前是原生 alert，原生弹窗在本应用样式割裂且 confirm 那一形根本不出现）。
 *  标题和正文拼在一起断言 —— 迁移后「模型导入失败」这类关键词在标题上，只看 message 会断错地方。 */
const notifyMessages = () => mocks.notify.mock.calls.map(c => {
  const o = c[0] as { title?: string, message?: string }
  return `${o?.title ?? ''}\n${o?.message ?? ''}`
})

function deleteCard(w: VueWrapper, id: string) {
  const cards = w.findAll('.model-lib-card')
  const index = registryIds.findIndex(x => x === id)
  return cards[index].find('.model-delete-btn')
}

let registryIds: string[] = []

beforeEach(() => {
  vi.useFakeTimers()
  mocks.get.mockReset()
  mocks.set.mockReset()
  mocks.deleteModelFolder.mockReset().mockResolvedValue(true)
  mocks.loadAsync.mockReset().mockResolvedValue(fakeZip())
  mocks.loadLive2DSDK.mockReset().mockResolvedValue(undefined)
  mocks.getSdkFailureReason.mockReset().mockReturnValue(null)
  mocks.confirm.mockReset().mockResolvedValue(true)
  mocks.notify.mockReset().mockResolvedValue(true)
  mockEmit.mockReset().mockResolvedValue(undefined)
  mockConvertFileSrc.mockReset().mockImplementation((p: string) => `http://asset.localhost/${p}`)
  mockAppDataDir.mockReset().mockResolvedValue('C:/Users/test/AppData/yuki')
  mockJoin.mockReset().mockImplementation((...segments: string[]) => Promise.resolve(segments.join('/')))
  // 原生弹窗留作**绊线**而不是桩件：迁移后若还有任何一处按原生走，`native*Called()` 就非零，
  // 由「确认必须可取消」那两条测试当场抓住。
  vi.stubGlobal('alert', vi.fn())
  vi.stubGlobal('confirm', vi.fn(() => true))
  // jsdom 没有 canvas 后端：截帧那步的 toDataURL 会打 "Not implemented"（组件里已被 catch 兜住），
  // 桩掉它既消噪音也让 preview 走真实赋值分支
  HTMLCanvasElement.prototype.toDataURL = vi.fn(() => 'data:image/png;base64,AAAA')
  wrapper?.unmount()
  wrapper = null
  registryIds = []
})

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('ModelSettings 导入事务', () => {
  it('好包 + 配置落成功：卡片入库、激活、广播 MODEL_CHANGED，且不删任何目录', async () => {
    wrapper = await mountLibrary([], '')
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(wrapper.findAll('.model-lib-card.is-active')).toHaveLength(1)
    const written = mocks.set.mock.calls.find(([key]) => key === 'yeli_models')
    expect(written).toBeTruthy()
    expect((written![1] as ModelEntry[])).toHaveLength(1)
    expect(mockEmit).toHaveBeenCalledWith(EVENT.MODEL_CHANGED, expect.any(String))
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    expect(notifyMessages()).toHaveLength(0)
  })

  it('SDK 按需加载在截帧前、且排在 import Live2DManager 之前；SDK 失败 → 不渲染，导入照常成功（默认剪影降级）', async () => {
    const { Live2DManager } = await import('@/core/Live2DManager')
    const constructed = Live2DManager as unknown as ReturnType<typeof vi.fn>

    // 成功路径：SDK 已加载 → 才创建临时渲染器
    wrapper = await mountLibrary([], '')
    constructed.mockClear()
    await pickZip(wrapper)
    expect(mocks.loadLive2DSDK).toHaveBeenCalledTimes(1)
    expect(constructed).toHaveBeenCalledTimes(1)
    wrapper.unmount()

    // 失败路径：loadLive2DSDK resolve 但带失败原因 → 绝不 import/构造 Live2DManager（cubism4 求值期会抛）
    mocks.loadLive2DSDK.mockClear()
    mocks.getSdkFailureReason.mockReturnValue('文件缺失')
    constructed.mockClear()
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    wrapper = await mountLibrary([], '')
    await pickZip(wrapper)
    expect(mocks.loadLive2DSDK).toHaveBeenCalledTimes(1)
    expect(constructed).not.toHaveBeenCalled()
    expect(warn).toHaveBeenCalledWith(expect.stringContaining('离线渲染截帧失败'), expect.anything())
    // 截帧只是封面：降级不影响入库与激活
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(wrapper.findAll('.model-lib-card.is-active')).toHaveLength(1)
    expect(notifyMessages()).toHaveLength(0)
    warn.mockRestore()
  })

  it('配置写入硬失败：卡片必须撤回、激活态回退，且刚写的目录一并删掉', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    wrapper = await mountLibrary([m1], 'm1')
    mocks.set.mockRejectedValue(HARD_FAIL)
    await pickZip(wrapper)
    // 卡片回到导入前的那一张，且仍然激活
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(wrapper.findAll('.model-lib-card.is-active')).toHaveLength(1)
    // 半成品目录不能留给用户当孤儿
    expect(mocks.deleteModelFolder).toHaveBeenCalledTimes(1)
    expect(String(mocks.deleteModelFolder.mock.calls[0][0])).toMatch(/^haru_\d+$/)
    expect(notifyMessages().join('\n')).toContain('导入失败')
  })

  it('配置降级（CONFIG_UNAVAILABLE）：同样按失败处理并回滚，绝不虚报入库', async () => {
    wrapper = await mountLibrary([], '')
    mocks.set.mockRejectedValue(DEGRADED)
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(0)
    expect(mocks.deleteModelFolder).toHaveBeenCalledTimes(1)
    expect(notifyMessages().join('\n')).toContain('导入失败')
  })

  it('部分落盘（yeli_models 已写、yeli_active_id 才失败）：保留目录，绝不制造指向已删文件的卡片', async () => {
    wrapper = await mountLibrary([], '')
    // 两把键分开写 ⇒ 中间失败时配置里已经留着含新目录的那一版，而回写同样会失败
    mocks.set.mockImplementation(async (key: string) => {
      if (key === 'yeli_active_id') throw HARD_FAIL
    })
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(0)
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    expect(notifyMessages().join('\n')).toContain('导入失败')
  })

  it('配置已存成功、只有广播失败：算成功，不回滚也不弹「导入失败」', async () => {
    wrapper = await mountLibrary([], '')
    mockEmit.mockRejectedValue(HARD_FAIL)
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    expect(notifyMessages()).toHaveLength(0)
  })

  // 批 264 · C-2b：假 .moc3 必须在**写盘之前**被拒 —— 否则导入报成功、hub 永远黑屏且重试必失败。
  it('假 .moc3（内容不是 MOC3）：导入即拒绝，一个文件都不写，错误上屏', async () => {
    wrapper = await mountLibrary([], '')
    mocks.loadAsync.mockResolvedValue(fakeZip(new Uint8Array([1, 2, 3, 4])))
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(0)
    expect(mockWriteFile, '内容校验在写盘循环之前，失败时磁盘一个字节都不能动').not.toHaveBeenCalled()
    expect(mockMkdir).not.toHaveBeenCalled()
    expect(mocks.set).not.toHaveBeenCalled()
    // modelDirName 从未赋值 ⇒ 无需回滚，也不该有删除动作
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    const text = notifyMessages().join('\n')
    expect(text).toContain('模型导入失败')
    expect(text).toContain('文件头不是 MOC3 标识')
  })

  it('魔数错（MOC4）：同样拒绝，文案只说诊断与下一步，不写实现边界', async () => {
    wrapper = await mountLibrary([], '')
    mocks.loadAsync.mockResolvedValue(fakeZip(new Uint8Array([0x4d, 0x4f, 0x43, 0x34, 0, 0, 0, 0])))
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(0)
    expect(mockWriteFile).not.toHaveBeenCalled()
    const text = notifyMessages().join('\n')
    expect(text).toContain('模型导入失败')
    expect(text).toContain('文件头')
    expect(text).toContain('MOC3')
    expect(text).not.toContain('模型必要文件')
    // 反向牙：判据只认文件头 ⇒ 文案不许回退成「内容损坏/截断」这种过度断言
    expect(text, '只认文件头的判据不配说「内容损坏」').not.toContain('损坏')
  })

  // R1 不变式：内容读取必须按解码后的原名命中 zip 键（与存在性校验同一条解析规则）。
  // 改前（C-2b 之前）预期绿（没有内容校验也照样成功）；突变「内容读取改用未解码的 ref」时红。
  // ⚠️ 覆盖面只到这里：本夹具的 3 个条目在 entryNames/writableEntries/fileEntries 三份名单里相同，
  // 所以「换成另一份名单」这个突变**不会**被这条用例咬住（批 264 终审在册）。
  // R1 的「只算一次 + 两处传同一 const」目前只由代码结构保证，没有行为牙。
  it('百分号编码的 Moc 引用：解码后命中真实条目并成功导入', async () => {
    wrapper = await mountLibrary([], '')
    mocks.loadAsync.mockResolvedValue(fakeZipFrom({
      '角色.model3.json': JSON.stringify(ENCODED_ENTRY_JSON),
      '角色.moc3': MOC3_BYTES,
      '角色.2048/texture_00.png': new Uint8Array([1, 2, 3]),
    }))
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(notifyMessages()).toHaveLength(0)
    expect(mockWriteFile).toHaveBeenCalledTimes(3)
  })

  // 扩展名无关：判据是字节内容，不是文件名后缀。
  // 改前（C-2b 之前）预期红：没有内容校验时坏 Haru.bin 照样入库（卡片 1 张、notify 0 条）；
  // 现在绿。突变「加 .endsWith('.moc3') 门控」时也会红（坏 Haru.bin 被放行）。
  it('Moc 指向 Haru.bin 且内容为垃圾：照样按内容拒绝', async () => {
    wrapper = await mountLibrary([], '')
    mocks.loadAsync.mockResolvedValue(fakeZipFrom({
      'Haru.model3.json': JSON.stringify({
        Version: '3.0.0',
        FileReferences: { Moc: 'Haru.bin', Textures: ['Haru.2048/texture_00.png'] },
      }),
      'Haru.bin': new Uint8Array([1, 2, 3, 4]),
      'Haru.2048/texture_00.png': new Uint8Array([1, 2, 3]),
    }))
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(0)
    expect(mockWriteFile).not.toHaveBeenCalled()
    expect(notifyMessages().join('\n')).toContain('文件头不是 MOC3 标识')
  })

  // 只校验被引用的 Moc 条目，不扫全包。
  // 改前（C-2b 之前）预期绿（本来就不看内容）；突变「遍历包内所有 .moc3 做校验」时红。
  it('包内另有未被引用的坏 .moc3：不影响导入', async () => {
    wrapper = await mountLibrary([], '')
    mocks.loadAsync.mockResolvedValue(fakeZipFrom({
      'Haru.model3.json': JSON.stringify(ENTRY_JSON),
      'Haru.moc3': MOC3_BYTES,
      'Haru.2048/texture_00.png': new Uint8Array([1, 2, 3]),
      'Unused.moc3': new Uint8Array([9, 9, 9, 9]),
    }))
    await pickZip(wrapper)
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(notifyMessages()).toHaveLength(0)
  })
})

describe('ModelSettings 删除事务', () => {
  it('配置写入硬失败：磁盘一个字节都不动，卡片与激活态保持原样', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    const m2 = model('m2', 'Haru', 'haru_1')
    wrapper = await mountLibrary([m1, m2], 'm1')
    registryIds = ['m1', 'm2']
    mocks.set.mockRejectedValue(HARD_FAIL)
    await deleteCard(wrapper, 'm2').trigger('click')
    await flushPromises()
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(2)
    expect(wrapper.findAll('.model-lib-card.is-active')).toHaveLength(1)
  })

  it('配置降级：拒绝删除并留档说明，不允许「磁盘没了但配置还引用」', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    const m2 = model('m2', 'Haru', 'haru_2')
    wrapper = await mountLibrary([m1, m2], 'm1')
    registryIds = ['m1', 'm2']
    mocks.set.mockRejectedValue(DEGRADED)
    await deleteCard(wrapper, 'm2').trigger('click')
    await flushPromises()
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(2)
  })

  it('删除成功：先落两把配置键（含新 registry 与顺延的激活 id），落成了才删目录', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    const m2 = model('m2', 'Haru', 'haru_2')
    wrapper = await mountLibrary([m1, m2], 'm1')
    registryIds = ['m1', 'm2']
    // 记录 deleteModelFolder 被调用时配置已经写了几次
    const setCallsAtDelete: number[] = []
    mocks.deleteModelFolder.mockImplementation(async () => {
      setCallsAtDelete.push(mocks.set.mock.calls.length)
      return true
    })
    await deleteCard(wrapper, 'm1').trigger('click')
    await flushPromises()

    expect(setCallsAtDelete).toEqual([2])
    const writtenModels = mocks.set.mock.calls.find(([key]) => key === 'yeli_models')
    expect((writtenModels![1] as ModelEntry[]).map(m => m.id)).toEqual(['m2'])
    const writtenActive = mocks.set.mock.calls.find(([key]) => key === 'yeli_active_id')
    expect(writtenActive![1]).toBe('m2')
    expect(mocks.deleteModelFolder).toHaveBeenCalledWith('yeli_1')
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(wrapper.findAll('.model-lib-card.is-active')).toHaveLength(1)
    expect(mockEmit).toHaveBeenCalledWith(EVENT.MODEL_CHANGED, 'm2')
  })

  it('磁盘目录删除失败不回滚配置：卡片消失、目录留档（配置是权威）', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    const m2 = model('m2', 'Haru', 'haru_2')
    wrapper = await mountLibrary([m1, m2], 'm1')
    registryIds = ['m1', 'm2']
    mocks.deleteModelFolder.mockRejectedValue(new Error('目录被占用'))
    await deleteCard(wrapper, 'm1').trigger('click')
    await flushPromises()
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(1)
    expect(notifyMessages()).toHaveLength(0)
  })
})

/** 原生 `confirm()` 在本应用**静默返回 true 且没有任何 UI**（真机量出来，见 nativeDialogBan 文件头），
 *  所以「删之前问一句」这件事必须能被证明 —— 证明方式是应用内弹窗被调用、且取消有真实后果。 */
describe('ModelSettings 删除前的确认必须问得到、也退得回', () => {
  const nativeDialogCalls = () => {
    const calls: string[] = []
    const a = globalThis.alert as unknown as { mock?: { calls: unknown[][] } } | undefined
    const c = globalThis.confirm as unknown as { mock?: { calls: unknown[][] } } | undefined
    calls.push(...(a?.mock?.calls ?? []).map(() => 'alert'), ...(c?.mock?.calls ?? []).map(() => 'confirm'))
    return calls
  }

  it('点删除：先弹应用内危险确认，一次都不许调原生弹窗', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    const m2 = model('m2', 'Haru', 'haru_2')
    wrapper = await mountLibrary([m1, m2], 'm1')
    registryIds = ['m1', 'm2']
    await deleteCard(wrapper, 'm1').trigger('click')
    await flushPromises()
    expect(mocks.confirm).toHaveBeenCalledTimes(1)
    const asked = mocks.confirm.mock.calls[0][0] as { title?: string, message?: string, danger?: boolean }
    expect(asked.danger, '删模型 + 删盘是不可逆操作，确认框必须标成危险态').toBe(true)
    expect(String(asked.message)).toContain('yeli_1')
    expect(nativeDialogCalls(), `确认/提示不许走原生弹窗：${JSON.stringify(nativeDialogCalls())}`).toEqual([])
  })

  it('用户点「取消」：配置一个键都不写、磁盘一个字节都不动、两张卡片都在', async () => {
    const m1 = model('m1', 'Yeli', 'yeli_1')
    const m2 = model('m2', 'Haru', 'haru_2')
    wrapper = await mountLibrary([m1, m2], 'm1')
    registryIds = ['m1', 'm2']
    mocks.confirm.mockResolvedValue(false)
    await deleteCard(wrapper, 'm1').trigger('click')
    await flushPromises()
    expect(mocks.set).not.toHaveBeenCalled()
    expect(mocks.deleteModelFolder).not.toHaveBeenCalled()
    expect(wrapper.findAll('.model-lib-card')).toHaveLength(2)
    expect(wrapper.findAll('.model-lib-card.is-active')).toHaveLength(1)
    expect(mockEmit).not.toHaveBeenCalled()
  })

  it('内置模型不可删：走应用内提示，且连确认都不必问', async () => {
    const builtin = { ...model('b1', 'Yeli', 'yeli_builtin'), origin: 'builtin' } as ModelEntry
    const m2 = model('m2', 'Haru', 'haru_2')
    wrapper = await mountLibrary([builtin, m2], 'b1')
    registryIds = ['b1', 'm2']
    await deleteCard(wrapper, 'b1').trigger('click')
    await flushPromises()
    expect(mocks.confirm, '不可删的分支不该先问一遍再拒').not.toHaveBeenCalled()
    expect(notifyMessages().join('\n')).toContain('不可删除')
    expect(mocks.set).not.toHaveBeenCalled()
    expect(nativeDialogCalls()).toEqual([])
  })
})
