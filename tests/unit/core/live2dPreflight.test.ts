import { describe, it, expect, afterEach, vi } from 'vitest'
import {
  detectModelVersion,
  isJunkPackageEntry,
  isValidMoc3Header,
  preflightModelSettings,
  resolvePackageRef,
  selectModelEntry,
  validateModelPackage,
  Live2DPreflightError,
} from '@/core/live2dPreflight'

const ENTRY = 'http://asset.localhost/models/Haru/Haru.model3.json'

// ================= fetch 桩 =================
const entryOk = (json: unknown) =>
  vi.stubGlobal('fetch', vi.fn(async () => ({
    ok: true,
    json: async () => json,
    body: { cancel: async () => {} },
  } as unknown as Response)))

const entryNotFound = () =>
  vi.stubGlobal('fetch', vi.fn(async () => ({
    ok: false,
    body: { cancel: async () => {} },
  } as unknown as Response)))

const entryBadJson = () =>
  vi.stubGlobal('fetch', vi.fn(async () => ({
    ok: true,
    json: async () => { throw new SyntaxError('Unexpected token') },
    body: { cancel: async () => {} },
  } as unknown as Response)))

/** 存在性探测器桩：按 resolveRef 同语义解析后与 present 集合比对 */
const R = (ref: string) => new URL(ref, ENTRY).href
const mkExists = (present: string[]) => {
  const set = new Set(present.map(R))
  return async (url: string) => set.has(url)
}

afterEach(() => {
  vi.unstubAllGlobals()
})

const baseJson = () => ({
  FileReferences: {
    Moc: 'Haru.moc3',
    Textures: ['Haru.2048/texture_00.png'],
    Physics: 'Haru.physics3.json',
    Pose: 'Haru.pose3.json',
    Expressions: [
      { Name: 'f01', File: 'expressions/f01.exp3.json' },
      { Name: 'dead', File: 'expressions/dead.exp3.json' },
    ],
    Motions: {
      Idle: [
        { File: 'motions/m01.motion3.json', Sound: 'sounds/missing.ogg' },
        { File: 'motions/dead.motion3.json', Sound: 'sounds/dead.ogg' },
      ],
      TapBody: [{ File: 'motions/dead2.motion3.json' }],
    },
  },
})

const ALL_PRESENT = [
  'Haru.moc3',
  'Haru.2048/texture_00.png',
  'Haru.physics3.json',
  'Haru.pose3.json',
  'expressions/f01.exp3.json',
  'expressions/dead.exp3.json',
  'motions/m01.motion3.json',
  'motions/dead.motion3.json',
  'motions/dead2.motion3.json',
  'sounds/missing.ogg',
  'sounds/dead.ogg',
]

describe('detectModelVersion（两种模型版本识别）', () => {
  it('Cubism 3+：FileReferences.Moc（.model3.json）', () => {
    expect(detectModelVersion({ FileReferences: { Moc: 'a.moc3', Textures: [] } })).toBe('cubism4')
  })

  it('Cubism 2：顶层 model + textures（.model.json）', () => {
    expect(detectModelVersion({ model: 'shizuku.moc', textures: ['t.png'] })).toBe('cubism2')
  })

  it('无法识别：空对象 / 缺关键字段', () => {
    expect(detectModelVersion({})).toBe('unknown')
    expect(detectModelVersion({ FileReferences: {} })).toBe('unknown')
    expect(detectModelVersion(null)).toBe('unknown')
    expect(detectModelVersion('str')).toBe('unknown')
  })
})

describe('preflightModelSettings（加载预检与容错清洗）', () => {
  it('完整模型：引用原样保留且无告警，附上 url 基准', async () => {
    const json = baseJson()
    entryOk(json)
    const { settings, warnings } = await preflightModelSettings(ENTRY, mkExists(ALL_PRESENT))
    expect(warnings).toEqual([])
    expect(settings.url).toBe(ENTRY)
    const refs = settings.FileReferences as Record<string, unknown>
    expect(refs.Physics).toBe('Haru.physics3.json')
    expect(refs.Pose).toBe('Haru.pose3.json')
    expect(refs.Expressions).toEqual(baseJson().FileReferences.Expressions)
    expect(refs.Motions).toEqual(baseJson().FileReferences.Motions)
  })

  it('缺失非必要文件：物理/姿势剥离、死表情与死动作剔除、缺失音效仅剥离 Sound、空动作组删除', async () => {
    const json = baseJson()
    entryOk(json)
    const present = ALL_PRESENT.filter(f =>
      !['Haru.physics3.json', 'Haru.pose3.json', 'expressions/dead.exp3.json', 'motions/dead.motion3.json', 'motions/dead2.motion3.json', 'sounds/missing.ogg'].includes(f),
    )
    const { settings, warnings } = await preflightModelSettings(ENTRY, mkExists(present))
    const refs = settings.FileReferences as Record<string, unknown>

    expect(refs.Physics).toBeUndefined()
    expect(refs.Pose).toBeUndefined()
    // 表情：仅保留存在的 f01
    expect(refs.Expressions).toEqual([{ Name: 'f01', File: 'expressions/f01.exp3.json' }])
    // 动作：死条目剔除；存活条目的缺失音效仅剥离 Sound；整组死亡的 TapBody 删除
    expect(refs.Motions).toEqual({ Idle: [{ File: 'motions/m01.motion3.json' }] })

    expect(warnings.join('；')).toContain('物理配置 Haru.physics3.json')
    expect(warnings.join('；')).toContain('姿势配置 Haru.pose3.json')
    expect(warnings.join('；')).toContain('1 个表情文件缺失')
    expect(warnings.join('；')).toContain('2 个动作文件缺失')
    expect(warnings.join('；')).toContain('1 个动作音效缺失')
  })

  it('全部表情缺失：Expressions 引用整体删除', async () => {
    const json = baseJson()
    entryOk(json)
    const present = ALL_PRESENT.filter(f => !f.startsWith('expressions/'))
    const { settings, warnings } = await preflightModelSettings(ENTRY, mkExists(present))
    expect((settings.FileReferences as Record<string, unknown>).Expressions).toBeUndefined()
    expect(warnings.join('；')).toContain('2 个表情文件缺失')
  })

  it('引用探测并发发出（一次往返），且同一 URL 只探测一次', async () => {
    entryOk(baseJson())
    const issued: string[] = []
    let release!: () => void
    const gate = new Promise<void>(r => { release = r })
    // 探测器被「扣住」直到全部探测都发出：串行实现此刻只会有 1 条 issued
    const gatedExists = async (url: string) => { issued.push(url); await gate; return true }

    const p = preflightModelSettings(ENTRY, gatedExists)
    await new Promise(r => setTimeout(r, 0))   // 排空微任务：所有探测应已发出
    const issuedBeforeRelease = [...issued]
    release()
    await p

    // baseJson 的全部引用：Moc 1 + Textures 1 + Physics 1 + Pose 1 + Expressions 2 + Motions 5
    expect(issuedBeforeRelease.length).toBe(11)
    expect(new Set(issuedBeforeRelease).size).toBe(11)   // 去重后仍 11 → 无重复探测
  })

  it('必要文件缺失（模型网格）：抛 ESSENTIAL_MISSING 且报错含精确文件名', async () => {
    entryOk(baseJson())
    const present = ALL_PRESENT.filter(f => f !== 'Haru.moc3')
    await expect(preflightModelSettings(ENTRY, mkExists(present))).rejects.toMatchObject({
      code: 'ESSENTIAL_MISSING',
      message: expect.stringContaining('Haru.moc3'),
    })
  })

  it('必要文件缺失（贴图）：抛 ESSENTIAL_MISSING 且报错含精确文件名', async () => {
    entryOk(baseJson())
    const present = ALL_PRESENT.filter(f => f !== 'Haru.2048/texture_00.png')
    await expect(preflightModelSettings(ENTRY, mkExists(present))).rejects.toMatchObject({
      code: 'ESSENTIAL_MISSING',
      message: expect.stringContaining('Haru.2048/texture_00.png'),
    })
  })

  it('贴图列表为空：视为必要文件缺失', async () => {
    entryOk({ FileReferences: { Moc: 'Haru.moc3', Textures: [] } })
    await expect(preflightModelSettings(ENTRY, mkExists(['Haru.moc3']))).rejects.toMatchObject({
      code: 'ESSENTIAL_MISSING',
    })
  })

  it('Cubism 2 模型：抛 CUBISM2_UNSUPPORTED 精确版本报错', async () => {
    entryOk({ model: 'shizuku.moc', textures: ['shizuku.1024/texture_00.png'] })
    await expect(preflightModelSettings(ENTRY)).rejects.toMatchObject({
      code: 'CUBISM2_UNSUPPORTED',
      message: expect.stringContaining('Cubism 2'),
    })
  })

  it('入口文件不存在：抛 ENTRY_NOT_FOUND', async () => {
    entryNotFound()
    await expect(preflightModelSettings(ENTRY)).rejects.toMatchObject({ code: 'ENTRY_NOT_FOUND' })
  })

  it('入口不是合法 JSON：抛 INVALID_SETTINGS', async () => {
    entryBadJson()
    await expect(preflightModelSettings(ENTRY)).rejects.toMatchObject({ code: 'INVALID_SETTINGS' })
  })

  it('无法识别的模型格式：抛 INVALID_SETTINGS', async () => {
    entryOk({ hello: 'world' })
    await expect(preflightModelSettings(ENTRY)).rejects.toMatchObject({ code: 'INVALID_SETTINGS' })
  })

  it('fetch 网络级异常：原样上抛（调用方据此回退直连加载）', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch') }))
    await expect(preflightModelSettings(ENTRY)).rejects.toThrow('Failed to fetch')
  })

  it('诊断错误为 Live2DPreflightError 实例（区别于环境异常）', async () => {
    entryNotFound()
    const err = await preflightModelSettings(ENTRY).catch(e => e)
    expect(err).toBeInstanceOf(Live2DPreflightError)
  })
})

describe('validateModelPackage（ZIP 导入期包完整性校验）', () => {
  it('完整包：通过且无告警', () => {
    const warnings = validateModelPackage(baseJson(), ALL_PRESENT, 'Haru.model3.json')
    expect(warnings).toEqual([])
  })

  it('嵌套入口目录：引用按入口所在目录解析', () => {
    const json = { FileReferences: { Moc: 'Haru.moc3', Textures: ['Haru.2048/texture_00.png'] } }
    const files = ['sub/Haru.model3.json', 'sub/Haru.moc3', 'sub/Haru.2048/texture_00.png']
    expect(() => validateModelPackage(json, files, 'sub/Haru.model3.json')).not.toThrow()
  })

  it('反斜杠路径的入口目录同样参与解析（Windows 生成的压缩包）', () => {
    const json = { FileReferences: { Moc: 'Haru.moc3', Textures: ['Haru.2048/texture_00.png'] } }
    const files = ['sub\\Haru.model3.json', 'sub\\Haru.moc3', 'sub\\Haru.2048\\texture_00.png']
    expect(() => validateModelPackage(json, files, 'sub\\Haru.model3.json')).not.toThrow()
  })

  it('大小写不敏感匹配（Windows 文件系统语义）', () => {
    const json = { FileReferences: { Moc: 'Haru.moc3', Textures: ['Haru.2048/texture_00.png'] } }
    const files = ['haru.moc3', 'HARU.2048/Texture_00.PNG']
    expect(() => validateModelPackage(json, files, 'Haru.model3.json')).not.toThrow()
  })

  it('必要文件缺失：导入即失败且报错含精确文件名', () => {
    const files = ALL_PRESENT.filter(f => f !== 'Haru.moc3')
    expect(() => validateModelPackage(baseJson(), files, 'Haru.model3.json')).toThrow(/Haru\.moc3/)
  })

  it('非必要文件缺失：返回告警而不阻断导入（加载时自动降级）', () => {
    const files = ALL_PRESENT.filter(f =>
      !['Haru.physics3.json', 'expressions/dead.exp3.json', 'motions/dead2.motion3.json'].includes(f),
    )
    const warnings = validateModelPackage(baseJson(), files, 'Haru.model3.json')
    expect(warnings.join('；')).toContain('物理配置 Haru.physics3.json 缺失')
    expect(warnings.join('；')).toContain('1 个表情文件缺失')
    expect(warnings.join('；')).toContain('1 个动作文件缺失')
  })

  // ── 批 263 刀二 · C-2a：引用是 **URL**，包内条目是**文件名**，两者必须归一后再比 ──
  // model3.json 的 FileReferences 按 Cubism 规范是相对 URI：中文/空格名会被导出成百分号编码
  // （`角色.moc3` → `%E8%A7%92%E8%89%B2.moc3`），而 zip 条目保留原始文件名。
  // 改前 `has()` 直接拿编码串去比对 ⇒ 明明有文件也判缺失：必要文件 → 整包被拒（ESSENTIAL_MISSING）；
  // 非必要文件 → 被当成"死引用"剥掉（表情/动作静默消失）。用户视角是「导入明明完好的模型包却报缺文件」。
  it('百分号编码的必要文件引用：按解码后的名字比对，不许误判缺文件', () => {
    const json = {
      Version: 3,
      FileReferences: {
        Moc: '%E8%A7%92%E8%89%B2.moc3',
        Textures: ['%E8%A7%92%E8%89%B2.2048/tex%2000.png'],
      },
    }
    const files = ['角色/角色.moc3', '角色/角色.2048/tex 00.png']
    expect(() => validateModelPackage(json, files, '角色/角色.model3.json')).not.toThrow()
  })

  it('百分号编码的非必要文件引用：不许报「缺失」（否则包内正常表情被当成死引用剥掉）', () => {
    const json = {
      Version: 3,
      FileReferences: {
        Moc: 'Haru.moc3',
        Textures: ['tex.png'],
        Expressions: [{ Name: '笑', File: '%E7%AC%91.exp3.json' }],
        Motions: { Idle: [{ File: 'motions/idle%201.motion3.json' }] },
      },
    }
    const files = ['Haru.model3.json', 'Haru.moc3', 'tex.png', '笑.exp3.json', 'motions/idle 1.motion3.json']
    const warnings = validateModelPackage(json, files, 'Haru.model3.json').join('；')
    expect(warnings).not.toContain('表情文件缺失')
    expect(warnings).not.toContain('动作文件缺失')
  })

  // 反向哨兵：解码不能过头——真·坏引用仍然必须被认出来（否则这条判据会变成"永远不报缺失"）
  it('反过度放宽：真缺的文件（哪怕长得像编码）仍然报缺失', () => {
    const json = { Version: 3, FileReferences: { Moc: 'Haru.moc3', Textures: ['tex.png'] } }
    expect(() => validateModelPackage(json, ['tex.png'], 'Haru.model3.json')).toThrow(/Haru\.moc3/)
  })

  // 既有归一行为（改前就是绿的）：反斜杠 / `./` / `../` 三种写法
  it('引用里的反斜杠、./ 前缀、../ 上跳都要归一', () => {
    const json = {
      Version: 3,
      FileReferences: { Moc: '../Haru.moc3', Textures: ['../textures\\tex_00.png'] },
    }
    const files = ['Haru.model3.json', 'Haru.moc3', 'textures/tex_00.png']
    expect(() => validateModelPackage(json, files, 'sub/Haru.model3.json')).not.toThrow()
  })

  it('Cubism 2 包：抛 CUBISM2_UNSUPPORTED', () => {
    expect(() =>
      validateModelPackage({ model: 's.moc', textures: ['t.png'] }, ['s.moc', 't.png'], 's.model.json'),
    ).toThrow(/Cubism 2/)
  })

  it('无法识别的配置：抛 INVALID_SETTINGS', () => {
    expect(() => validateModelPackage({ foo: 1 }, ['a'], 'a.model3.json')).toThrow(/无法识别/)
  })
})

// ── 批 264 · C-2b：`has()` 抽取成 resolvePackageRef（返回真实 zip 条目名） + moc3 内容魔数 ──
describe('resolvePackageRef（引用 → 真实 zip 条目名）', () => {
  const FILES = ['Haru.model3.json', 'Haru.moc3', 'Haru.2048/texture_00.png']

  it('命中时返回原始条目名（保留大小写与分隔符，供 zip.files 索引）', () => {
    expect(resolvePackageRef('Haru.model3.json', 'Haru.moc3', FILES)).toBe('Haru.moc3')
  })

  it('大小写不敏感匹配，但返回的是包里的原始名', () => {
    expect(resolvePackageRef('Haru.model3.json', 'haru.MOC3', ['haru.moc3'])).toBe('haru.moc3')
  })

  it('百分号编码引用按解码后的名字命中（C-2a 语义保持）', () => {
    const files = ['角色/角色.model3.json', '角色/角色.moc3', '角色/角色.2048/tex 00.png']
    expect(resolvePackageRef('角色/角色.model3.json', '%E8%A7%92%E8%89%B2.moc3', files)).toBe('角色/角色.moc3')
    expect(resolvePackageRef('角色/角色.model3.json', '%E8%A7%92%E8%89%B2.2048/tex%2000.png', files)).toBe('角色/角色.2048/tex 00.png')
  })

  it('反斜杠、./ 前缀、../ 上跳都归一后再命中', () => {
    expect(resolvePackageRef('sub\\Haru.model3.json', 'Haru.moc3', ['sub\\Haru.moc3'])).toBe('sub\\Haru.moc3')
    expect(resolvePackageRef('sub/Haru.model3.json', './Haru.moc3', ['sub/Haru.moc3'])).toBe('sub/Haru.moc3')
    expect(resolvePackageRef('sub/Haru.model3.json', '../Haru.moc3', ['Haru.moc3'])).toBe('Haru.moc3')
  })

  it('原始形态优先于解码形态；同一路径多条目时先出现者胜', () => {
    // 解码形态（`a b.moc3`）排在前面也不影响：原始形态命中就返回
    const bothForms = ['a b.moc3', 'a%20b.moc3']
    expect(resolvePackageRef('m.model3.json', 'a%20b.moc3', bothForms)).toBe('a%20b.moc3')
    // 同一归一化路径的两个条目：先出现者胜（返回原始名，不随遍历顺序漂移）
    expect(resolvePackageRef('m.model3.json', 'a.moc3', ['A.MOC3', 'a.moc3'])).toBe('A.MOC3')
  })

  it('找不到 / 非法 % 序列 ⇒ null（只按原样比，不猜）', () => {
    expect(resolvePackageRef('Haru.model3.json', 'Nope.moc3', FILES)).toBeNull()
    expect(resolvePackageRef('Haru.model3.json', 'bad%ZZ.moc3', FILES)).toBeNull()
  })
})

describe('isValidMoc3Header（.moc3 内容魔数，批 264 · C-2b）', () => {
  it('合法 MOC3 头：恰好 4 字节也通过', () => {
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43, 0x33]))).toBe(true)
  })

  it('长度 < 4：拒绝（空文件 / 截断的头）', () => {
    expect(isValidMoc3Header(new Uint8Array([]))).toBe(false)
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43]))).toBe(false)
  })

  it('魔数不对：MOC4 / 只对前两字节的 MOxx / 全零 / 小写都不算 moc3', () => {
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43, 0x34]))).toBe(false)
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x78, 0x78]))).toBe(false) // "MOxx"：后两字节也必须对
    expect(isValidMoc3Header(new Uint8Array([0, 0, 0, 0]))).toBe(false)
    expect(isValidMoc3Header(new Uint8Array([0x6d, 0x6f, 0x63, 0x33]))).toBe(false)
  })

  // 反向牙（防过度收紧）：运行时 isValidMoc 也只比前 4 字节 ⇒ 后面是什么都必须放行。
  // 谁偷偷加版本字节校验，这条会当场咬住 —— 否则未来 v5 的 moc3 运行时能加载、我们却拒。
  it('MOC3 + 任意后续字节（模拟未知版本 / 任意内容）必须通过', () => {
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43, 0x33, 0x05, 0xff, 0x00, 0xaa]))).toBe(true)
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43, 0x33, 0xff]))).toBe(true) // 非 ASCII 尾巴
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43, 0x33, 0x04]))).toBe(true) // 假设的版本字节 4
    expect(isValidMoc3Header(new Uint8Array([0x4d, 0x4f, 0x43, 0x33, 0x00]))).toBe(true)
  })

  // 读的是「视图字节」而非底层 buffer 的偏移 0：subarray(1) 后的第 0 个元素是 0x4D。
  it('subarray 视图按自身长度与首字节判断（不读底层 buffer 偏移 0）', () => {
    const view = new Uint8Array([0x00, 0x4d, 0x4f, 0x43, 0x33]).subarray(1)
    expect(view.length).toBe(4)
    expect(isValidMoc3Header(view)).toBe(true)
  })
})

describe('ZIP 条目筛选（macOS 垃圾条目不得劫持入口）', () => {
  it('识别 __MACOSX / AppleDouble / 系统缓存条目（含反斜杠路径）', () => {
    expect(isJunkPackageEntry('__MACOSX/Haru/._Haru.model3.json')).toBe(true)
    expect(isJunkPackageEntry('__MACOSX\\Haru\\._Haru.model3.json')).toBe(true)
    expect(isJunkPackageEntry('Haru/._Haru.moc3')).toBe(true)
    expect(isJunkPackageEntry('Haru/.DS_Store')).toBe(true)
    expect(isJunkPackageEntry('Haru/Thumbs.db')).toBe(true)
    expect(isJunkPackageEntry('Haru/Haru.model3.json')).toBe(false)
    expect(isJunkPackageEntry('Haru/.._texture.png')).toBe(false)
  })

  it('macOS 打包：真实入口胜过后置的影子条目', () => {
    const sel = selectModelEntry([
      'Haru/Haru.model3.json',
      'Haru/Haru.moc3',
      '__MACOSX/Haru/._Haru.model3.json',
      '__MACOSX/Haru/._Haru.moc3',
    ])
    expect(sel).toEqual({ model3: 'Haru/Haru.model3.json', cubism2: null })
  })

  it('只有影子入口：视为没有入口（不把二进制影子当 JSON 去解析）', () => {
    expect(selectModelEntry(['__MACOSX/Haru/._Haru.model3.json'])).toEqual({
      model3: null,
      cubism2: null,
    })
  })

  it('Cubism 2 入口可供调用方给出精确版本报错', () => {
    const sel = selectModelEntry(['Old/Shizuku.model.json', 'Old/Shizuku.moc', 'Old/.DS_Store'])
    expect(sel).toEqual({ model3: null, cubism2: 'Old/Shizuku.model.json' })
  })

  it('反斜杠路径与大小写不同的入口也能识别', () => {
    const sel = selectModelEntry(['Haru\\HARU.MODEL3.JSON', 'Haru\\Haru.moc3'])
    expect(sel.model3).toBe('Haru\\HARU.MODEL3.JSON')
  })

  it('多个模型入口：取压缩包中最先出现的真实入口', () => {
    const sel = selectModelEntry(['B/B.model3.json', 'A/A.model3.json'])
    expect(sel.model3).toBe('B/B.model3.json')
  })
})
