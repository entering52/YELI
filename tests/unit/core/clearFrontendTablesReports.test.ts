// 批次 251 之一：`clearAllFrontendTables` 必须把「哪几张表没清掉」交给调用方。
//
// 现症：函数逐表 try/catch（批 208 的裁决 D6-f 修的"一张表失败中断全部清理"），
// 但失败只落进 `console.warn`，返回值是 `void` ⇒ 唯一调用方 `SettingsView.doClearAllData`
// 拿不到任何信息，紧接着 `window.location.reload()` ⇒
// 屏幕上只剩一次"成功刷新"，库里却留着 chat_history 的行。
// 「一键清除数据」是隐私承诺，静默半清 = 承诺没兑现。
//
// 这几格钉的是**契约**：返回未能清空的表名列表（空表 = 全清干净）、**绝不抛出**
// （抛出会让调用方读成"这一半没跑到"而丢掉清单），且不为了汇总而丢掉批 208 那条
// （一张表失败必须继续清后面的表）。
//
// 阶段三 Commit 1（2026-12-05）：清理本体搬进 Rust（`yeli_core::chat_history::clear_frontend_tables`），
// 前端函数成了 `clearFrontendTables` 命令的 wire 外壳。契约一条没松，只是**证据换了位置**：
//   · 逐表隔离 / 忽略 `no such table` / 库打不开 = 全部表名 —— 由 Rust 单测钉在行为层
//     （`chat_history/frontend_tests.rs`，跑真 SQLite：视图 DELETE 造真失败、缺表造 no-such-table）；
//   · 本文件钉前端这一半：清单透传、顺序保持、warn 可读、IPC 整体失败/形状异常 ⇒ 全部表名且不抛、
//     不再有任何 SQL 经 plugin-sql 发出，以及 **TS 兜底清单与 Rust 清单逐项一致**。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { mockInvoke } from '../../mocks/tauri-core'
import { clearAllFrontendTables } from '@/core/Database'

/** 执行顺序即清单顺序，文案按这个顺序念给用户（`Database.ts` 的 CLEAR_FRONTEND_TABLES = Rust 的 FRONTEND_TABLES） */
const ALL_TABLES = ['chat_history', 'task', 'task_event', 'evolution_candidate', 'delegation_verification']

const sentCmds = () =>
  mockInvoke.mock.calls
    .filter((c: unknown[]) => c[0] === 'rpc_handler')
    .map((c: unknown[]) => (c[1] as { cmd: Record<string, unknown> }).cmd)

describe('clearAllFrontendTables 把失败清单交回调用方', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
  })

  it('① 有表清空失败 ⇒ 返回那张表的名字（此前返回 undefined，调用方无从得知）', async () => {
    mockInvoke.mockResolvedValue(['chat_history'])
    expect(await clearAllFrontendTables()).toEqual(['chat_history'])
  })

  it('② 全清成功 ⇒ 返回空表（调用方据此判"清干净了"，不去读有没有 warn 日志）', async () => {
    mockInvoke.mockResolvedValue([])
    expect(await clearAllFrontendTables()).toEqual([])
  })

  it('③ 只发一条 clearFrontendTables 命令，且前端不再有任何其它 IPC 旁路（阶段三 Commit 3 起前端根本没有 SQL 连接）', async () => {
    // 「表不存在不算失败 / 失败不短路」现在是 Rust 的事（frontend_tests.rs 跑真 SQLite 钉着）；
    // 前端这半要保证的是：没有第二条旁路——rpc_handler 上只有这一条命令。
    mockInvoke.mockResolvedValue([])
    await clearAllFrontendTables()
    expect(sentCmds()).toEqual([{ type: 'clearFrontendTables' }])
    expect(mockInvoke).toHaveBeenCalledTimes(1)
  })

  it('④ 返回的清单原样透传（Rust 已按执行顺序给出，前端不排序、不去重、不过滤）', async () => {
    mockInvoke.mockResolvedValue(['task_event', 'delegation_verification'])
    expect(await clearAllFrontendTables()).toEqual(['task_event', 'delegation_verification'])
  })

  it('⑤ 多张表失败 ⇒ 清单齐全且保持执行顺序，warn 文案点名每一张', async () => {
    mockInvoke.mockResolvedValue(['chat_history', 'delegation_verification'])
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {})
    expect(await clearAllFrontendTables()).toEqual(['chat_history', 'delegation_verification'])
    expect(warned.mock.calls.map((c: unknown[]) => String(c[0])).join(''))
      .toContain('chat_history, delegation_verification')
    warned.mockRestore()
  })

  it('⑤b 全清干净时不 warn（上一条不许把"每次都警告"也带进来）', async () => {
    mockInvoke.mockResolvedValue([])
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {})
    await clearAllFrontendTables()
    expect(warned).not.toHaveBeenCalled()
    warned.mockRestore()
  })
})

describe('clearAllFrontendTables：命令没送达 / 响应异常 = 一张都没清，绝不静默读成"清干净了"', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
  })

  it('⑥ IPC 整体失败（ErrorPayload）⇒ 返回全部表名 + 不抛出（旧实现返回 undefined，界面读成成功）', async () => {
    mockInvoke.mockRejectedValue({ code: 'FORBIDDEN', message: '当前窗口无权调用该命令', retryable: false })
    const err = vi.spyOn(console, 'error').mockImplementation(() => {})
    await expect(clearAllFrontendTables()).resolves.toEqual(ALL_TABLES)
    // 日志里读得出真实原因（批 118/119 同一条尺子：ErrorPayload 不许糊成 [object Object]）
    expect(err.mock.calls.flat().map(String).join('')).toContain('当前窗口无权调用该命令')
    err.mockRestore()
  })

  it('⑥b IPC 以 Error / 字符串 reject 同样 ⇒ 全部表名 + 不抛', async () => {
    const err = vi.spyOn(console, 'error').mockImplementation(() => {})
    mockInvoke.mockRejectedValueOnce(new Error('无法打开数据文件'))
    await expect(clearAllFrontendTables()).resolves.toEqual(ALL_TABLES)
    mockInvoke.mockRejectedValueOnce('boom')
    await expect(clearAllFrontendTables()).resolves.toEqual(ALL_TABLES)
    err.mockRestore()
  })

  it('⑥c 响应不是数组（null / 对象 / 字符串）⇒ 不知道清没清 ⇒ 按全部没清处理', async () => {
    const err = vi.spyOn(console, 'error').mockImplementation(() => {})
    for (const bad of [null, undefined, { failed: [] }, 'ok']) {
      mockInvoke.mockResolvedValueOnce(bad)
      await expect(clearAllFrontendTables()).resolves.toEqual(ALL_TABLES)
    }
    err.mockRestore()
  })

  it('⑦ 护栏：命令成功且没有失败 ⇒ 空表（⑥ 不许把"打不开"顺带改成永远全表）', async () => {
    mockInvoke.mockResolvedValue([])
    expect(await clearAllFrontendTables()).toEqual([])
  })
})

describe('两侧清单一致：TS 兜底清单 = Rust FRONTEND_TABLES（逐项、同序）', () => {
  const HERE = dirname(fileURLToPath(import.meta.url))
  const RUST = readFileSync(
    resolve(HERE, '../../../src-tauri/crates/yeli-core/src/chat_history.rs'),
    'utf8'
  )
  const TS = readFileSync(resolve(HERE, '../../../src/core/Database.ts'), 'utf8')

  /** 取 `NAME … = [ 'a', 'b', … ]` / `NAME: [&str; N] = [ "a", … ];` 的字符串字面量（顺序即执行顺序） */
  const literals = (src: string, name: string, quote: "'" | '"') => {
    const at = src.indexOf(name)
    expect(at, `找不到 ${name}`).toBeGreaterThanOrEqual(0)
    const open = src.indexOf('[', src.indexOf('=', at))
    const close = src.indexOf(']', open)
    return [...src.slice(open, close).matchAll(new RegExp(`${quote}([^${quote}]+)${quote}`, 'g'))].map((m) => m[1])
  }

  it('Rust 清单读得到、且就是 ALL_TABLES（采集器不是空转）', () => {
    expect(literals(RUST, 'pub const FRONTEND_TABLES', '"')).toEqual(ALL_TABLES)
  })

  it('TS 兜底清单与 Rust 清单逐项一致 ⇒ IPC 失败时报的"全部表名"与真实清理面是同一张表', () => {
    expect(literals(TS, 'const CLEAR_FRONTEND_TABLES', "'")).toEqual(
      literals(RUST, 'pub const FRONTEND_TABLES', '"')
    )
  })
})
