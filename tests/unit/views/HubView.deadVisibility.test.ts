// 批 262 · 刀三：hub 可见性链的**零生产者**部分必须清干净（前端侧）
//
// 取证（F 域《可见性事件取证》+ 我方复核）：
//   · `tauri://minimized` / `tauri://unminimized` **零生产者**——全仓 Rust 0 命中、cargo registry
//     0 次、`tauri::WindowEvent` 枚举**没有 Minimized 变体**、`@tauri-apps/api` 内置名单无 ⇒
//     `HubView` 那两条 `listen(...)` 从写下那天起就**永远不会触发**；
//   · `isWindowHidden` 的唯一读取点（`:paused="isWindowHidden"`）已在刀一删除 ⇒ 现在只剩赋值；
//   · `.ambient-*` / `.orb*` / `@keyframes orb-drift` 整族在模板里**零引用**（且
//     `--ambient-orb-1/2/3` 在暗亮两套主题里都是 `transparent` ⇒ 就算绑上也看不见）。
//
// 本文件钉两件事：
//   ① **清理**：这四项不许再出现在 HubView（防止"有人再把它们加回来"）；
//   ② **反过度删除**：`focus` 监听与 `character.refresh()` 必须留下——那是**真行为**，
//      与可见性无关，删过头会让"聊天窗演化写盘后 hub 拿不到新亲密度"（批 261 记录过的缺陷）。
import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '../../../src')
const HUB = readFileSync(resolve(SRC, 'views/HubView.vue'), 'utf8')
// 断言只判**代码**，不判注释：删除处留了墓碑注释（写明为什么删、取证在哪），
// 注释里必然出现被删的名字；否则"解释为什么要删"反而会把门禁弄红。
const CODE = HUB
  .replace(/\/\*[\s\S]*?\*\//g, '')   // 块注释（含 CSS 注释与 <!-- --> 里的 HTML 注释不受影响）
  .replace(/^\s*\/\/.*$/gm, '')       // 整行行注释（不碰行内字符串里的 //）

describe('批 262 刀三 · hub 可见性链（零生产者部分清扫）', () => {
  it('不得监听两个零生产者事件 tauri://minimized / tauri://unminimized', () => {
    expect(CODE).not.toMatch(/tauri:\/\/minimized/)
    expect(CODE).not.toMatch(/tauri:\/\/unminimized/)
  })

  it('不得再保留只写不读的 isWindowHidden（唯一读者已在刀一删除）', () => {
    expect(CODE).not.toMatch(/isWindowHidden/)
  })

  it('死 CSS 族必须清除：.ambient-bg / .orb-N / .ambient-paused / @keyframes orb-drift', () => {
    expect(CODE).not.toMatch(/\.ambient-bg\b/)
    expect(CODE).not.toMatch(/\.ambient-paused\b/)
    expect(CODE).not.toMatch(/\.orb-\d\b/)
    expect(CODE).not.toMatch(/@keyframes\s+orb-drift/)
  })

  it('`yeli://visibility-changed` 那条只剩写变量的监听也必须走（它唯一动作就是写 isWindowHidden）', () => {
    expect(CODE).not.toMatch(/WINDOW_VISIBILITY_CHANGED/)
  })

  // ── 反过度删除（这两条改前就是绿的，作用是防止我把真行为一起删掉）──
  it('聚焦仍必须刷新角色状态：character.refresh() 不得被顺手删掉', () => {
    expect(CODE).toMatch(/character\.refresh\(\)/)
  })

  it('focus 监听必须仍在（refresh 挂在它上面）', () => {
    expect(CODE).toMatch(/addEventListener\(\s*'focus'/)
  })
})
