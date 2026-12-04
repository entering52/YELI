// 「清除全部数据」在飞标记 —— 为什么需要它：
// Rust `ConfigManager::clear_all()` 走 `commit("*")`，而 `commit()` 的**成功路径先 `app.emit`
// 再返回响应**（`yeli-core/src/config.rs`：emit 在 `Ok(())` 之前）。设置窗入口 `main.ts` 的那句
// `key === '*' → 刷新整窗` 会在 `await clearAllData()` 落地之前把文档拆掉 ⇒ 流程后半段（清 5 张前端表
// + 「只清除了一部分」那句必须让用户看到的话）在真机上根本执行不到，用户看到的是一次成功刷新，
// 库里 `chat_history` 一行没少。
//
// 语义是**延后**而不是丢弃：压掉的那次广播会被记住（`endClearAllInFlight()` 回传），由流程在
// 自己该刷新的时候补上。理由 —— 广播到达意味着配置已经真的被清空了，而 RPC 之后仍可能失败
// （`app_data_dir()` 解析、`spawn_blocking` join），此时若把"压制"当成"取消"，窗口就会站在
// 一份已清空的配置上继续跑。
//
// 标记只在设置窗被置位（每个窗口是独立 JS 上下文）⇒ hub / chat-room 等照常跟随广播刷新，
// 它们手里没有前端表要清。
let inFlight = false
let starSeen = false

export function beginClearAllInFlight(): void {
  inFlight = true
  starSeen = false
}

/** 结束在飞状态，返回**期间是否压掉过一次 `*` 广播**（调用方据此决定是否补一次刷新）。 */
export function endClearAllInFlight(): boolean {
  inFlight = false
  const missed = starSeen
  starSeen = false
  return missed
}

/** `config://changed {key:"*"}` 的整窗刷新走这里：清除流程在飞时只记「欠一次刷新」，不自拆。 */
export function reloadOrDefer(): void {
  if (inFlight) {
    starSeen = true
    return
  }
  window.location.reload()
}
