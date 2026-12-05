// 批 263 · 刀一（task-10）：`yeli://visibility-changed` 零消费者广播必须整块消失
//
// 链条（批 262 收口时的现场）：
//   · 批 262 刀一：`StatusBar` 的挂钟与窗口可见性解耦 ⇒ `HubView` 的 `isWindowHidden` 失去唯一读者；
//   · 批 262 刀三：`HubView` 删掉 `isWindowHidden` 整条链 + 哪两条零生产者 `tauri://` 监听
//     ⇒ `yeli://visibility-changed` 的**唯一消费者**没了；
//   · 于是 Rust 那两个 `emit`（`lib.rs` 里 hub CloseRequested→hide、托盘 show）变成**零消费者广播**。
//
// 本文件钉的是「删干净」：常量 / payload / 两处 emit / ts-rs 生成物 / 前端镜像常量**一件都不许留**。
// 留半截比全留更坏——下一个人会以为事件还活着，又去写一个新消费者，
// 那会让「零消费者」这个删除前提永久失效（`lib.rs` 里那行注释锚就是为了防这个）。
import { describe, it, expect } from 'vitest'
import { readFileSync, existsSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

// ⚠️ 本文件在 `tests/unit/` 下 ⇒ 只需上**两级**到仓库根（三级会指到仓库父目录，
// 于是 `existsSync` 恒假、"生成物已删"这条会假绿——第一版就栽在这里）
const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..')

/** 只判代码，不判注释（删除处留了墓碑注释，注释里必然出现被删的名字）。
 *  ⚠️ 按**行**过滤：不要用「块注释开符 + 非贪婪 + 块注释闭符」的多行正则去剥注释——
 *  Rust 文件里只要有一处配对错位，它会把整段代码一起吞掉（本文件第一版就这样把
 *  `EVENT_APP_SHUTDOWN` 吃没了 ⇒ 假红）。同理，注释里也不要写出块注释闭符这两个字符。 */
const codeOnly = (text: string) => text
  .split('\n')
  .filter((l) => {
    const t = l.trim()
    return !(t.startsWith('//') || t.startsWith('*') || t.startsWith('/*'))
  })
  .map((l) => l.replace(/\/\*.*?\*\//g, ''))
  .join('\n')

const read = (rel: string) => readFileSync(resolve(ROOT, rel), 'utf8')

describe('批 263 刀一 · visibility-changed 广播已整块删除', () => {
  it('Rust 侧常量与 payload 必须不存在（yeli-core/events.rs）', () => {
    const src = codeOnly(read('src-tauri/crates/yeli-core/src/events.rs'))
    expect(src).not.toMatch(/EVENT_WINDOW_VISIBILITY_CHANGED/)
    expect(src).not.toMatch(/WindowVisibilityPayload/)
    expect(src).not.toMatch(/yeli:\/\/visibility-changed/)
  })

  it('Rust 侧两处 emit 与 import 必须不存在（src-tauri/src/lib.rs）', () => {
    const src = codeOnly(read('src-tauri/src/lib.rs'))
    expect(src).not.toMatch(/EVENT_WINDOW_VISIBILITY_CHANGED/)
    expect(src).not.toMatch(/WindowVisibilityPayload/)
  })

  it('前端镜像常量与接口必须不存在（src/types/events.ts）', () => {
    const src = codeOnly(read('src/types/events.ts'))
    expect(src).not.toMatch(/WINDOW_VISIBILITY_CHANGED/)
    expect(src).not.toMatch(/WindowVisibilityPayload/)
    expect(src).not.toMatch(/yeli:\/\/visibility-changed/)
  })

  it('ts-rs 生成物必须删掉（两处绑定目录；含正向哨兵防路径写错成假绿）', () => {
    // 正向哨兵：同一目录里真实存在的生成物 —— 路径上溯写错时这条会先红，
    // 否则「不存在」断言在错误路径上恒真（批 263 踩过这个假绿）。
    // 2026-11-24：哨兵从 `crates/yeli-core/bindings/` 改指 `src-tauri/bindings/`。前者是统一
    // `TS_RS_EXPORT_DIR` 之前的遗留目录（gitignore，`npm run codegen` 不再写它）⇒ 新 clone / worktree /
    // CI（ci.yml：codegen → test:db → vitest）里都不存在，哨兵恒红；只有留着旧目录的机器才绿。
    // 后者是 codegen 的唯一产出目录（tsconfig `@bindings/*` 的指向）。旧目录的「不存在」断言保留：
    // 哪台机器还留着它，里面也不许有这份死产物。
    expect(existsSync(resolve(ROOT, 'src-tauri/bindings/AgentDescriptor.ts'))).toBe(true)
    for (const rel of [
      'src-tauri/bindings/WindowVisibilityPayload.ts',
      'src-tauri/crates/yeli-core/bindings/WindowVisibilityPayload.ts',
    ]) {
      expect(existsSync(resolve(ROOT, rel)), rel).toBe(false)
    }
  })

  // 反过度删除：这条事件死了，不代表别的窗口类事件也死
  it('反过度删除：别的窗口/生命周期事件常量必须还在（抽查三条）', () => {
    const src = codeOnly(read('src-tauri/crates/yeli-core/src/events.rs'))
    expect(src).toMatch(/EVENT_APP_SHUTDOWN/)
    expect(src).toMatch(/EVENT_AUDIO_STOP/)
    expect(src).toMatch(/EVENT_TOOL_CONFIRM_REQUIRED/)
  })
})
