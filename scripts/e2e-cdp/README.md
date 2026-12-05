# 真机 E2E（CDP 驱动）

驱动真实「夜璃」窗口，做三件单元测试做不到的事：**截图、模拟点击、采集控制台**。

## 为什么是 CDP 而不是 WebDriver

`tests/e2e/smoke.test.ts` 头注释写着「Tauri WebDriver 在 Windows 上不可靠（WebView2 DLL 问题）」——
这条结论已经过时。WebView2 本身实现了 Chrome DevTools Protocol，加一个启动参数就能连：

```
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222
```

零依赖（node 22 自带 `WebSocket` / `fetch`），不用装 playwright / msedgedriver。

## ⚠️ 必须经 `tauri dev` 启动，不能裸跑 exe

直接跑 `src-tauri/target/debug/yeli.exe`，窗口会**静默停在 `about:blank`**：

- `Page.getNavigationHistory` 只有一条 `about:blank` ⇒ Tauri 从未发起导航
- 手动 `Page.navigate` 到 `localhost:1420` 后所有资源 200 正常 ⇒ 不是网络 / CSP / 代理
- 根因：裸跑时 `cfg(dev)` 不成立，Tauri 不按 dev 模式加载 `devUrl`

所以测试前必须先起：

```bash
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222 npm run tauri dev
```

## 跑

```bash
# 复用已运行的实例（推荐，先按上面起好）
node scripts/e2e-cdp/run-all.mjs

# 只跑指定场景（可多个）
node scripts/e2e-cdp/run-all.mjs 02-chat-send 03-chat-mode

# 自己拉起（会等编译，首次较慢）
node scripts/e2e-cdp/run-all.mjs --launch

# 只做连通性冒烟（截图 + 点击 + 输入 + 日志）
node scripts/e2e-cdp/probe.mjs
```

产物在 `tests/e2e-cdp/artifacts/<时间戳>/`：

```
summary.md          人读汇总（每步结论 + 截图清单 + 前端异常）
summary.json        机读汇总
<场景名>/*.png      证据截图
```

## 场景清单

| 场景 | 覆盖 | 是否产生副作用 |
|---|---|---|
| `01-hub` | 主控台渲染、状态卡数据、5 个导航入口、时钟时区 | 无 |
| `02-chat-send` | 新建对话 → 输入 → 发送 → 等 LLM 回复 → 校验渲染 | **真实调用 LLM（计费）**，写入一个新会话 |
| `03-chat-mode` | 闲聊 / 计划 / 干活 三态切换 + `aria-pressed` | 改 `chat.mode` 配置（结束恢复「干活」） |
| `04-settings` | 15 个设置页签逐个切换 + 内容非空 + 内容互异 | 无（只读浏览） |
| `05-agent-space` | Agent 空间主界面、终端、历史 | 会起一个 `powershell.exe` 子进程 |
| `06-hub-interact` | 桌宠开关往返（创建/销毁）、工具菜单三项、Esc 收起 | 起/销毁 deskpet 窗口 |
| `07-windows` | deskpet / console-room / anima-starmap 三个非主流程窗口 | 起三个窗口 |
| `08-chat-advanced` | 会话搜索/切换/删除/分叉、思考过程、工具详情、侧栏收起 | 只走到确认框然后取消，不删数据 |
| `09-settings-deep` | 15 页签控件级巡检、主题切换往返 | 主题切回原值 |
| `10-agent-terminal` | 终端真执行 `echo`，连跑两条验证 PTY 链路 | 起 `powershell.exe` |
| `11-float-overlay` | LLM 调 `show_float` 触发浮窗 | **真实调用 LLM（计费）** |

覆盖矩阵与已知问题见 [COVERAGE.md](../../tests/e2e-cdp/COVERAGE.md)。

## 诊断脚本

```bash
# 冷启动时间线：从 spawn 起每 400ms 采样首屏，读 performance.measure 定位空白期
node scripts/e2e-cdp/diag-coldstart.mjs          # dev 模式（会自己起 tauri dev）
node scripts/e2e-cdp/diag-coldstart.mjs --prod   # 生产构建 exe（需先 tauri build --debug）

# 白屏诊断：导航历史 / 网络事件 / 异常
node scripts/e2e-cdp/diagnose.mjs
```

⚠️ 诊断脚本用 9223 端口，跑之前要先关掉 9222 的实例（Tauri 单实例锁）。

## 加场景

在 `scenarios/` 下放一个 `.mjs`，默认导出一个对象：

```js
export default {
  name: '06-xxx',
  title: '人类可读标题',
  async run(ctx) {
    const win = await ctx.window('chat-room')   // 按 label 取窗口，不存在会等
    await ctx.app.waitFor(win, () => win.cdp.eval(`...`), { label: '条件' })
    ctx.step('断言名', true, '细节')             // 记一步结论
    await ctx.shot(win, '01-xxx')                // 截图落场景目录
  },
}
```

`ctx` 提供：`window(label)` / `app` / `step(name, ok, detail)` / `shot(win, name)` /
`waitText(win, text)` / `refresh()` / `newErrors`（本场景新增的前端异常）。

## 已知约束

- **窗口 label 只能从页面内取**：所有 CDP target 的 URL 几乎相同（`?yeli-prewarm=1`），
  唯一可靠来源是 `window.__TAURI_INTERNALS__.metadata.currentWindow.label`。
- **console 采集只在 attach 之后有效**。要覆盖完整启动过程，必须用 `--launch` 模式尽早连；
  复用实例时早期日志会漏。
- **Rust 侧日志**（`tracing`）走子进程 stderr，只有 `--launch` 模式能接管；复用实例拿不到。
- 冷启动后有一段**空数据期**：首屏状态卡显示「已陪伴 0 日 / 记忆 0 条」，约数十秒后才填入真实值。
  断言数据类字段时要先等非默认值。
- 截图是 CDP viewport 像素（CSS px），不受 DPI 缩放影响；透明窗区域截出来是白色底。
