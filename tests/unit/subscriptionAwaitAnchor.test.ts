// 批次 258：「订阅注册不许在调用点 await」的**源码锚**（跨窗共用一份）。
//
// 为什么要有这条锚：这个缺陷在**运行时是看不见的** —— 注册失败被外层 catch 咽成一句 console，
// 界面照常渲染，只是从此不再刷新（批 256 的 Agent 空间、批 257 的 hub、批 258 的聊天室各一种死法）。
// 行为用例锁得住「这一窗这一次挂载」，锁不住「下一个窗口又把 await 加回来」⇒ 锚按**文件列表**跑，
// 逐窗搬的时候只往下面这张表里加一个名字，不复制断言（尺子在 `tests/helpers/subscriptionAnchor.ts`，只此一份）。
//
// ⚠️ 分母守卫：每条判据先确认这个文件里**真的有 `track(`**。文件被改名或搬空 ⇒ `awaitsSubscription`
// 会读成 0 ⇒ 「干净」的假绿。批 257 的教训（"0 收集不是干净"）同一形状。
import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { awaitsSubscription, hasRegistryTrack } from '../helpers/subscriptionAnchor'

/** 已按「Promise 原样交给登记器」搬完的文件 —— 加一个名字就多一扇窗的闸。 */
const MIGRATED: string[] = [
  'src/composables/useAgentSpace.ts', // 批 256：Agent 空间六路订阅
  'src/views/HubView.vue',            // 批 257：hub 十五处 track（裹 17 个注册）
  'src/views/ChatView.vue',           // 批 258：聊天主窗六路订阅 + 链尾媒体台账与搜索跳转
  'src/views/deskpet/DeskPetView.vue', // 批 259：桌宠窗六处注册（链上还挂着 initEngine 与穿透热区）
]

const read = (rel: string) => readFileSync(resolve(process.cwd(), rel), 'utf8')

describe('订阅注册锚：已搬完的窗口不许把 await 加回调用点', () => {
  it('尺子自检：两种形状抓得到、干净形状与注释里的形状不误伤（不带夹具的锚是恒真的字符串检查）', () => {
    // ① 直接形
    expect(awaitsSubscription('listeners.track(await listen(EVENT.A, cb))')).toHaveLength(1)
    expect(awaitsSubscription('listeners.track(\n  await subscribeToTaskStatus(cb),\n)')).toHaveLength(1)
    expect(awaitsSubscription('listeners.track(\n  await appWindow.onMoved(() => save()),\n)')).toHaveLength(1)
    // ② 中转形（track 后面是个变量名，只能靠入口名认）
    expect(awaitsSubscription('const off = await onDpiChanged(cb); listeners.track(off)')).toHaveLength(1)
    // 干净形状
    expect(awaitsSubscription('listeners.track(listen(EVENT.A, cb))')).toHaveLength(0)
    expect(awaitsSubscription('listeners.track(onMoved(cb))')).toHaveLength(0)
    expect(awaitsSubscription('listeners.track(listen(A, cb)) // await listen 早收走了')).toHaveLength(0)
    // 链上合法的 await 不许算：数据读取、以及 useLive2D 的内部注册（批 257 在册）
    expect(awaitsSubscription('await loadSessions(); await initSessionListener()')).toHaveLength(0)
    expect(awaitsSubscription('await setupModelChangeListener(listeners, canvas)')).toHaveLength(0)
    // Vue 生命周期钩子名不是订阅入口
    expect(awaitsSubscription('await onMounted(setup)')).toHaveLength(0)
  })

  it('MIGRATED 表非空且每条都读得到（表塌了 ⇒ 下面逐条断言全在空面上恒真）', () => {
    expect(MIGRATED.length).toBeGreaterThanOrEqual(4)
    for (const rel of MIGRATED) expect(() => read(rel), `锚表里的文件读不到：${rel}`).not.toThrow()
  })

  it.each(MIGRATED)('%s：有登记器调用，且注册失败全部由登记器负责', (rel) => {
    const source = read(rel)
    expect(hasRegistryTrack(source), `${rel} 里一个 track( 都没有 ⇒ 锚在对不存在的范围报"干净"`).toBeGreaterThan(0)
    expect(
      awaitsSubscription(source),
      `${rel} 又出现「先 await 订阅结果再交给登记器」⇒ 一路注册失败会带走其后全部订阅：\n`
      + awaitsSubscription(source).join('\n'),
    ).toEqual([])
  })
})
