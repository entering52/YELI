// 批次 251 之二：设置页两个最不可逆的按钮 —— 失败必须说得出，且不许"半清"当成"清完"。
//
// 现症（改前这两个动作写在 SettingsView.vue 里；批 251 把它们搬到 `src/views/settings/clearAllActions.ts`，
// 2026-12-08 UI 优化 Step 2 起记忆管理页整体抽成 `src/views/settings/MemorySettings.vue`，本文件改为直接挂它）：
// - `doClearAllMemories`：确认框过了、按钮点了，`anima_clear_all` 失败时**只有 console.error**，
//   屏幕上什么都不变 ⇒ 用户只能重复点，或误以为已经清了。
// - `doClearAllData`：更糟。`clearAllFrontendTables()` 把逐表失败咽进 console.warn 后返回 void，
//   于是"聊天表没清掉"这条路径**根本不经过 catch** ⇒ 函数照常 `window.location.reload()`，
//   用户看到的是一次成功刷新，库里却留着 chat_history 的行。（同批的 `clearFrontendTablesReports.test.ts` 修那份契约。）
// - 同一条 catch 还把"后端那半已删、前端这半失败"与"什么都没开始就失败"压成同一句日志。
//
// 阶段三 Commit 1（2026-12-05）：前端五张表的清理从 plugin-sql 的逐表 DELETE 换成一条 Rust 命令
// `clearFrontendTables`（应答 = 「未能清空的表名」数组）。契约与弹窗文案**一字未改**；变的只是夹具：
// 以前靠让 `DELETE FROM x` 抛错来造「某表没清掉」，现在直接让那条命令回对应的表名清单，
// 前端已不持有任何 SQL 连接（阶段三 Commit 3），清理前端表的唯一通道 = `clearFrontendTables`。
//
// 断言读的是**屏幕上真有的那句话**：既查 `useConfirm` 的单例状态（渲染数据源），也查 body 上那枚
// overlay 的 `.confirm-title` / `.confirm-message`（证明真上屏，不是只改了 ref）。文案 `toEqual` 全等
// —— 子串满足是评审批 91 抓过的口径缺陷。`window.location` 整只换成替身来数 reload
// （jsdom 里 `location` 的 window 属性 configurable=true，实测可行）。
//
// ⚠️ 四条夹具纪律，都是这一版踩出来的（第 ④ 条最贵：它让①②④⑦ 绿了三轮却全是假绿）：
// ① 失败通知 `await` 在动作里（点「知道了」之前不许刷新）⇒ 动作 Promise 一直跨到用户读完弹窗为止，
//    所以 helper 只负责"等到哪枚弹窗 + 点它的按钮"，收尾由用例自己排。
// ② 上一枚弹窗退场时 body 里可能同时存在旧壳 ⇒ "是哪一枚"按**标题**认领，绝不 querySelector 取第一个。
// ③ 卡住要报得出来 ⇒ `waitDialog()` / `finish()` 都有轮数上限，到顶就把**当时的单例标题 + body 上的弹窗
//    清单**写进错误里；不拿 runner 的 5s opaque 超当我排查的起点。
// ④ `async function` 里 `return 一个 Promise` 会被外层 `await` **收养**（要等它 settle 才拿到值）。
//    动作恰恰要等用户点掉失败弹窗才 settle ⇒ "起动作"和"点弹窗"互等 = 整条用例 5s 超时；
//    而 `Promise.race([undefined, …])` 又把没落地当成通过。所以 `start()` 返回 `{ action }`（包一层非 thenable），
//    `finish()` 读动作自己写的落地标记。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import MemorySettings from '@/views/settings/MemorySettings.vue'
import AppConfirmDialog from '@/components/AppConfirmDialog.vue'
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'
import { mockInvoke } from '../../mocks/tauri-core'
import { endClearAllInFlight, reloadOrDefer } from '@/core/clearAllInFlight'

const payload = (message: string, over: Record<string, unknown> = {}) => ({
  code: 'INTERNAL_ERROR',
  message,
  retryable: false,
  ...over,
})

/** 默认应答：记忆管理页挂载即读心境 / 统计 / 记忆册 / 嵌入状态，页内的卡片会渲染它们，其余命令回 `[]`
 *  （按键读配置与 .map 两面都不炸，同批 127 的理由）。**形状必须对**：shallow 的桩只在首次挂载时生效，
 *  页面之后重渲染（比如清除成功后追加一行操作记录）会把记忆册 / 嵌入引擎换成真组件，形状错了模板直接抛 TypeError。 */
const emptyAnswer = (cmd: string) => {
  if (cmd === 'anima_get_mood') return Promise.resolve({ valence: 0, arousal: 0, description: '宁静' })
  if (cmd === 'anima_stats') return Promise.resolve(null)
  if (cmd === 'anima_memory_book_list') {
    return Promise.resolve({ items: [], total: 0, pinnedCount: 0, profileChars: 0, profileMaxChars: 1200, itemMaxChars: 200 })
  }
  if (cmd === 'anima_get_embedding_status') {
    return Promise.resolve({
      kind: 'hash', dim: 512, status: 'degraded', degraded: true, reason: null,
      pending: 0, processed: 0, model_dir: '', missing_files: [],
    })
  }
  return Promise.resolve([])
}

let reload: ReturnType<typeof vi.fn>
let realLocation: Location
let view: ReturnType<typeof mount>
let dialog: ReturnType<typeof mount>

const pending = () => useConfirm().active.value
const titleOf = (o: HTMLElement) => o.querySelector('.confirm-title')?.textContent ?? ''
/** body 上全部 overlay（含退场中的旧壳）；按标题认领，不取第一个 */
const overlays = () => Array.from(document.querySelectorAll<HTMLElement>('.confirm-overlay'))
const overlayOf = (title: string) => overlays().find((o) => titleOf(o) === title) ?? null

/** 让出一轮：先排微任务（Vue 调度 + 已就绪的 Promise），再让一个真实宏任务（动态 `import()` 的
 *  解析要走 vite-node 的 I/O，纯微任务永远等不到它 —— 批 251 的⑥⑦⑧ 就是这么卡在 `await import('@/core/Database')` 上的）。 */
async function tick() {
  await flushPromises()
  await new Promise((r) => setTimeout(r, 5))
  await flushPromises()
}

/** 等到标题为 `title` 的弹窗既挂上单例、也真渲染进 body，返回那一枚 overlay。
 *  等待有上限，到顶就把**当时的单例标题 + body 上的弹窗清单**写进错误里（失败自己会说话，
 *  不拿 runner 的 5s opaque 超当我排查的起点）。 */
async function waitDialog(title: string, rounds = 60) {
  for (let i = 0; i < rounds; i++) {
    if (pending()?.options.title === title && overlayOf(title)) return overlayOf(title)!
    await tick()
  }
  throw new Error(`等了 ${rounds} 轮仍没有「${title}」｜单例=${pending()?.options.title ?? 'null'}`
    + `｜body 上的弹窗=${overlays().map(titleOf).join('/') || '无'}`
    + `｜弹窗正文=${document.querySelector('.confirm-message')?.textContent?.slice(0, 40) ?? '无'}`)
}

const readDialog = (o: HTMLElement) => ({
  title: titleOf(o),
  message: o.querySelector('.confirm-message')?.textContent ?? '',
  danger: !!o.querySelector('.confirm-btn.ok.danger'),
  hasCancel: !!o.querySelector('.confirm-btn.cancel'),
})

/** 通知弹窗应有的样子（单「知道了」+ 红色，没有取消键） */
const notice = (title: string, message: string) => ({ title, message, danger: true, hasCancel: false })

async function clickIn(o: HTMLElement, which: 'ok' | 'cancel') {
  const sel = which === 'ok' ? '.confirm-btn.ok' : '.confirm-btn.cancel'
  const el = o.querySelector(sel) as HTMLElement | null
  if (!el) throw new Error(`「${titleOf(o)}」这枚弹窗里没有 ${sel}`)
  el.click()
  await flushPromises()
}

/** 动作要落地（resolve）才算完成；卡住/抛错时把当时的弹窗状态写进错误里。
 *  ⚠️ 不用 `setTimeout` 做竞速上限：旧版那条上限定时器在用例通过后仍会 reject 一次，
 *  变成漏网的 unhandled rejection 去毒化后面的用例 —— 改成读动作自己的落地标记（reject 也先接住再看）。 */
async function finish(p: Promise<void>, what: string, rounds = 60) {
  let outcome = '未落地'
  void p.then(() => { if (outcome === '未落地') outcome = '已落地' },
    (e) => { if (outcome === '未落地') outcome = `动作自己抛了：${getErrorMessage(e)}` })
  for (let i = 0; i < rounds; i++) {
    await tick()
    if (outcome !== '未落地') break
  }
  if (outcome !== '已落地') {
    throw new Error(`${what} ${outcome}｜单例=${pending()?.options.title ?? 'null'}`
      + `｜body 上的弹窗=${overlays().map(titleOf).join('/') || '无'}`)
  }
}

/** 起一个清除动作：等到确认框渲染出来、按 `which` 点掉，返回动作 Promise 供用例收尾。
 *  ⚠️ 返回值必须**包一层对象**：`async function` 里 `return promise` 会被外层 await「收养」
 *  （await 要等这只 Promise settle 才拿到它的值），而动作恰恰要等用户点掉失败弹窗才 settle
 *  ⇒ `await start()` 和"点掉失败弹窗"互相等死，表现为整条用例 5s opaque 超时。
 *  批 251 排查这 3 条用例就是栽在这里，不是产品代码的问题（独立探针已验证链路正常）。 */
async function start(fn: 'doClearAllMemories' | 'doClearAllData', which: 'ok' | 'cancel' = 'ok') {
  const title = fn === 'doClearAllMemories' ? '清除全部记忆' : '清除全部数据'
  const action = (view.vm as Record<string, () => Promise<void>>)[fn]()
  await clickIn(await waitDialog(title), which)
  return { action }
}

const invoked = (cmd: string) => mockInvoke.mock.calls.filter((c: unknown[]) => c[0] === cmd).length
/** rpc_handler 的 cmd.type 命中（clearAllData 走 RPC 信封，不是裸命令名） */
const rpcTypes = () => mockInvoke.mock.calls
  .filter((c: unknown[]) => c[0] === 'rpc_handler')
  .map((c: unknown[]) => (c[1] as { cmd: { type: string } }).cmd.type)
/** `clearFrontendTables` 命令发了几次（前端表清理的唯一通道） */
const clearTablesSent = () => rpcTypes().filter((t: string) => t === 'clearFrontendTables').length
/** 让 `clearFrontendTables` 回 `failed`（Rust 的「未能清空的表名」），其余 rpc 命令按 `over` 或默认 [] 应答 */
const answerTables = (
  failed: string[],
  over?: (type: string) => Promise<unknown> | undefined,
) => mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
  const type = cmd === 'rpc_handler' ? (args as { cmd: { type: string } }).cmd.type : cmd
  if (type === 'clearFrontendTables') return Promise.resolve(failed)
  return over?.(type) ?? emptyAnswer(cmd)
})

describe('清除全部 / 清除全部数据：失败说得出、半清不许当清完', () => {
  beforeEach(async () => {
    // 上一条用例的成功路径把标记留在"在飞"（它自己以 reload 收尾，真机上文档随即销毁）
    // ⇒ 每条用例从干净状态起，否则 ⑫ 的"守卫不许打聋"会读到上一条的残留
    endClearAllInFlight()
    reloadsAtBroadcast = -1
    realLocation = window.location
    reload = vi.fn()
    Object.defineProperty(window, 'location', {
      configurable: true,
      writable: true,
      value: { href: 'http://localhost:1420/', reload },
    })

    mockInvoke.mockReset()
    // 默认应答见 emptyAnswer
    mockInvoke.mockImplementation((cmd: string) => emptyAnswer(cmd))

    view = mount(MemorySettings, { shallow: true })
    await flushPromises()
    // 确认弹窗由窗口外壳 App.vue 挂载，本页自己不挂；useConfirm 是模块级单例
    // ⇒ 另挂一枚真的，断言 body 上真渲染出来的那句话。
    dialog = mount(AppConfirmDialog, { attachTo: document.body })
    await flushPromises()
  })

  afterEach(async () => {
    // 用例若中途失败，动作链可能还挂在弹窗上 ⇒ 先结算掉、让漏掉的微任务跑完，
    // 再换回真的 window.location —— 否则漏出来的那一次 reload 会打到下一条用例的替身上
    useConfirm().settle(false)
    await flushPromises()
    dialog.unmount()
    view.unmount()
    document.querySelectorAll('.confirm-overlay').forEach((el) => el.remove())
    Object.defineProperty(window, 'location', { configurable: true, writable: true, value: realLocation })
  })

  // ── 清除全部记忆 ──
  it('① anima_clear_all 失败 ⇒ 弹窗念出后端那句中文，并说明记忆没删', async () => {
    mockInvoke.mockImplementation((cmd: string) =>
      cmd === 'anima_clear_all' ? Promise.reject(payload('记忆库正被另一处写入占用')) : emptyAnswer(cmd))
    const { action } = await start('doClearAllMemories')
    const el = await waitDialog('清除全部记忆失败')
    expect(readDialog(el)).toEqual(notice('清除全部记忆失败',
      '记忆库正被另一处写入占用\n\n后端事务已回滚：一条记忆都没有删除，可以重试。'))
    await clickIn(el, 'ok')
    await finish(action, '① 清除全部记忆')
  })

  it('② 失败时不许写「所有记忆已清除」那行假成功（此前只 console.error，屏幕上静默）', async () => {
    mockInvoke.mockImplementation((cmd: string) =>
      cmd === 'anima_clear_all' ? Promise.reject(payload('磁盘只读')) : emptyAnswer(cmd))
    const { action } = await start('doClearAllMemories')
    const clearedLine = (s: string) => s.includes('所有记忆已清除')
    expect((view.vm as any).animaDreams.filter(clearedLine)).toEqual([])
    await clickIn(await waitDialog('清除全部记忆失败'), 'ok')
    await finish(action, '② 清除全部记忆')
    expect((view.vm as any).animaDreams.filter(clearedLine)).toEqual([])
  })

  it('③ 取消 ⇒ 一次清除都不发（确认过了才能动手）', async () => {
    await start('doClearAllMemories', 'cancel')
    expect(invoked('anima_clear_all')).toBe(0)
    expect(reload).toHaveBeenCalledTimes(0)
    expect(pending()).toBeNull()
  })

  it('④ 清除成功 ⇒ 不弹任何东西，只留那一行已清除', async () => {
    const { action } = await start('doClearAllMemories')
    await finish(action, '④ 清除全部记忆')
    expect(pending()).toBeNull()
    expect((view.vm as any).animaDreams[0]).toBe('所有记忆已清除')
  })

  // ── 清除全部数据 ──
  it('⑤ 后端步骤失败 ⇒ 说清楚"没刷新、数据可能还在"，不 reload，也不碰前端表', async () => {
    mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
      if (cmd === 'rpc_handler' && (args as { cmd: { type: string } }).cmd.type === 'clearAllData') {
        return Promise.reject(payload('配置存储写入被拒绝'))
      }
      return emptyAnswer(cmd)
    })
    const { action } = await start('doClearAllData')
    const el = await waitDialog('清除全部数据失败')
    expect(readDialog(el)).toEqual(notice('清除全部数据失败',
      '配置存储写入被拒绝\n\n清除没有完成：记忆、AI 配置与密钥、IM 配置、前端表都可能还在。\n窗口没有刷新，可以再点一次「清除全部数据」。'))
    await clickIn(el, 'ok')
    await finish(action, '⑤ 清除全部数据')
    expect(reload).toHaveBeenCalledTimes(0)
    // 后端没清成功就绝不往前端这半走（否则"清了一半"从两步里都读不出来）
    expect(clearTablesSent()).toBe(0)
  })

  it('⑥ 后端清了、前端表没清干净 ⇒ 逐张点名，用户点头之后才刷新', async () => {
    answerTables(['chat_history'])   // Rust：chat_history 的 DELETE 失败（database is locked），其余清干净
    const { action } = await start('doClearAllData')
    const el = await waitDialog('只清除了一部分')
    expect(readDialog(el)).toEqual(notice('只清除了一部分',
      '后端数据（记忆、AI 配置与密钥、IM 配置）已清除；\n但 1 张前端表没清干净：chat_history。\n它可能仍留有聊天记录与任务数据，可以再点一次「清除全部数据」。\n点「知道了」后窗口会刷新。'))
    // 刷新会连这句一起带走 ⇒ 必须先让用户看到
    expect(reload).toHaveBeenCalledTimes(0)
    await clickIn(el, 'ok')
    await finish(action, '⑥ 清除全部数据')
    expect(reload).toHaveBeenCalledTimes(1)
    expect(rpcTypes()).toContain('clearAllData')
    expect(clearTablesSent()).toBe(1)
  })

  it('⑦ 两步都干净 ⇒ 不弹任何东西，直接刷新', async () => {
    const { action } = await start('doClearAllData')
    await finish(action, '⑦ 清除全部数据')
    expect(pending()).toBeNull()
    expect(reload).toHaveBeenCalledTimes(1)
    // 顺序契约：后端那半（clearAllData）先于前端表这半（clearFrontendTables）
    expect(rpcTypes().filter((t: string) => t === 'clearAllData' || t === 'clearFrontendTables'))
      .toEqual(['clearAllData', 'clearFrontendTables'])
  })

  it('⑧ 前端五张表全失败 ⇒ 清单逐张点名（隐私承诺没兑现时不许含糊）', async () => {
    answerTables(['chat_history', 'task', 'task_event', 'evolution_candidate', 'delegation_verification'])
    const { action } = await start('doClearAllData')
    const el = await waitDialog('只清除了一部分')
    expect(readDialog(el)).toEqual(notice('只清除了一部分',
      '后端数据（记忆、AI 配置与密钥、IM 配置）已清除；\n但 5 张前端表没清干净：chat_history、task、task_event、evolution_candidate、delegation_verification。\n它们可能仍留有聊天记录与任务数据，可以再点一次「清除全部数据」。\n点「知道了」后窗口会刷新。'))
    await clickIn(el, 'ok')
    await finish(action, '⑧ 清除全部数据')
    expect(reload).toHaveBeenCalledTimes(1)
  })

  it('⑨ 取消「清除全部数据」⇒ 后端 RPC 与前端表都没碰，也不刷新', async () => {
    await start('doClearAllData', 'cancel')
    expect(rpcTypes()).not.toContain('clearAllData')
    expect(rpcTypes()).not.toContain('clearFrontendTables')
    expect(reload).toHaveBeenCalledTimes(0)
    expect(pending()).toBeNull()
  })

  // ── ⑩–⑬ 自我广播 ──
  // 现症（真机形状，批 251 的 mock 看不见）：Rust `ConfigManager::clear_all()` 走 `commit("*")`，
  // 而 `commit()` **成功路径上先 `app.emit(config://changed {key:"*"})` 再返回响应**
  // （`yeli-core/src/config.rs:353` 的 emit 早于 `Ok(())`）⇒ 设置窗入口 `src/main.ts:23` 那句
  // `key === '*' → reload` 在 `await clearAllData()` 落地**之前**就把文档拆了。
  // 于是 `clearAllDataAndReload()` 的后半段（动态 import + 5 张前端表的 DELETE + 「只清除了一部分」通知）
  // 在真机上根本执行不到 ⇒ 用户点「清除全部数据」，`chat_history` 一行没少，看到的却是一次成功刷新。
  // 广播用**生产的那个函数**打（`core/clearAllInFlight.reloadOrDefer` = main.ts 监听器的那一行身体），
  // 这样"延后"与"补刷"两条语义都是真跑出来的，不是测试自己模拟的平行实现；
  // main.ts 真的调用它由 `tests/unit/core/clearAllInFlightAnchor.test.ts` 的源码锚钉住。
  let reloadsAtBroadcast = -1
  const broadcastStar = () => {
    reloadOrDefer()
    reloadsAtBroadcast = reload.mock.calls.length
  }

  it('⑩ 后端成功那一刻的 `*` 广播不许打断前端清表（五张表都要删到）', async () => {
    answerTables([], (type) => type === 'clearAllData'
      // 真机顺序：先 emit，后返回响应
      ? Promise.resolve().then(async () => {
        broadcastStar()
        return null
      })
      : undefined)
    const { action } = await start('doClearAllData')
    await finish(action, '⑩ 清除全部数据')
    expect(reloadsAtBroadcast, '广播到达时窗口就该还站着').toBe(0)
    // 五张表由那一条 Rust 命令一次清完（逐表隔离在 Rust 单测里钉）；前端 plugin-sql 上不许有旁路 DELETE
    expect(clearTablesSent()).toBe(1)
    // 刷新由流程自己发起，且只有一次
    expect(reload).toHaveBeenCalledTimes(1)
    expect(pending()).toBeNull()
  })

  it('⑪ 半清通知不许被这次广播抢掉（点「知道了」后才刷新，且只一次）', async () => {
    answerTables(['chat_history'], (type) => type === 'clearAllData'
      ? Promise.resolve().then(async () => {
        broadcastStar()
        return null
      })
      : undefined)
    const { action } = await start('doClearAllData')
    const el = await waitDialog('只清除了一部分')
    expect(readDialog(el)).toEqual(notice('只清除了一部分',
      '后端数据（记忆、AI 配置与密钥、IM 配置）已清除；\n但 1 张前端表没清干净：chat_history。\n它可能仍留有聊天记录与任务数据，可以再点一次「清除全部数据」。\n点「知道了」后窗口会刷新。'))
    expect(reload).toHaveBeenCalledTimes(0)
    await clickIn(el, 'ok')
    await finish(action, '⑪ 清除全部数据')
    expect(reload).toHaveBeenCalledTimes(1)
  })

  it('⑫ 守卫不许把设置窗打聋：后端失败（没广播）之后，真实的 `*` 广播仍要刷新', async () => {
    mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
      if (cmd === 'rpc_handler' && (args as { cmd: { type: string } }).cmd.type === 'clearAllData') {
        return Promise.reject(payload('配置存储写入被拒绝'))   // commit 失败 ⇒ Rust 不 emit
      }
      return emptyAnswer(cmd)
    })
    const { action } = await start('doClearAllData')
    await clickIn(await waitDialog('清除全部数据失败'), 'ok')
    await finish(action, '⑫ 清除全部数据')
    expect(reload).toHaveBeenCalledTimes(0)
    // 别把"在飞时不刷新"写成"以后都不刷新"：下一次真正的清空必须跟得上
    broadcastStar()
    expect(reload).toHaveBeenCalledTimes(1)
  })

  it('⑬ 压掉的那次广播不许丢：配置已清空后 RPC 才失败 ⇒ 读完通知仍要补一次刷新', async () => {
    // 真机形状：`cfg.clear_all()` 成功（emit 已发生、广播被我们延后），随后 `app_data_dir()` 解析
    // 或 `spawn_blocking` join 失败 ⇒ 整个 RPC 仍 reject。这时配置是真的没了，窗口不能站着。
    mockInvoke.mockImplementation((cmd: string, args?: unknown) => {
      if (cmd === 'rpc_handler' && (args as { cmd: { type: string } }).cmd.type === 'clearAllData') {
        return Promise.resolve().then(async () => {
          broadcastStar()
          return Promise.reject(payload('app_data_dir 解析失败: 拒绝访问'))
        })
      }
      return emptyAnswer(cmd)
    })
    const { action } = await start('doClearAllData')
    const el = await waitDialog('清除全部数据失败')
    expect(reloadsAtBroadcast).toBe(0)
    await clickIn(el, 'ok')
    await finish(action, '⑬ 清除全部数据')
    expect(reload).toHaveBeenCalledTimes(1)
  })
})
