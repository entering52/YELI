# E2E 覆盖矩阵

> 口径：**自动** = 跑 `run-all.mjs` 会验；**人工** = 机器判断不了，必须人看；**未覆盖** = 还没有场景。
> 更新日期：2026-10-23

## 窗口覆盖

| 窗口 | label | 状态 | 覆盖场景 | 说明 |
|---|---|---|---|---|
| 主控台 | `hub` | ✅ 自动 | 01, 06 | 状态卡数据、5 个导航入口、桌宠开关、工具菜单、时钟时区 |
| 聊天室 | `chat-room` | ✅ 自动 | 02, 03, 08 | 发真消息收 LLM 回复、三态模式、搜索/切换/删除/分叉、思考过程、工具详情、侧栏收起 |
| 设置中心 | `settings` | ✅ 自动 | 04, 09 | 15 个页签切换 + 控件级巡检 + 主题切换往返 |
| Agent 空间 | `agent-space` | ✅ 自动 | 05, 10 | 主界面、终端真执行命令（PTY 链路） |
| 桌宠 | `deskpet` | ⚠️ 部分 | 07 | 开关/创建/销毁已验证；**渲染质量无法自动判断**（见问题 3） |
| 日志中心 | `console-room` | ⚠️ 部分 | 07 | 入口（设置→关于夜璃）+ 窗口渲染已验证；日志内容正确性未验 |
| 记忆星图 | `anima-starmap` | ⚠️ 部分 | 07 | 入口（设置→记忆管理→数据管理）+ canvas 渲染已验证；节点交互未验 |
| Agent 浮窗 | `float-overlay` | ⚠️ 部分 | 11 | 由 LLM 调 `show_float` 触发，**触发与否取决于模型** |

## 必须人工确认的清单

这些机器判断不了，或者判断了也不可信：

| 项目 | 为什么机器不行 | 怎么看 |
|---|---|---|
| Live2D 渲染质量 | canvas 有内容 ≠ 画对了；模型缺失/穿模/抖动只有眼睛能判 | 看 `07-windows/01-deskpet.png`；**当前无模型，窗口是纯空白** |
| 透明窗边缘/圆角/阴影 | 截图会丢 alpha 通道，边缘毛刺在 PNG 里看不出来 | 实际看屏幕，尤其是贴边和换壁纸后 |
| 拖拽手感 | CDP 能派发 mousedown/mousemove，但拖拽跟手度是主观的 | 手动拖 hub 和桌宠 |
| 系统级对话框 | 文件选择器、剪贴板权限弹窗由 OS 渲染，不在 CDP 里 | 手动点「选择图片」 |
| IM 真实收发 | 需要真实 QQ/微信账号和在线状态 | `scripts/im-verify-qq.mjs` / `im-verify-wechat.mjs` |
| A2A 服务 | 需要外部 agent 对端 | 手动配一个对端 |
| 语音输入/合成 | 需要麦克风和 Whisper 模型（`ggml-base.bin` 148MB 未入库） | 手动说话 |
| 托盘菜单 / 开机自启 | 系统壳层，不在 WebView 内 | 手动 |

## 场景清单

| 场景 | 覆盖 | 副作用 |
|---|---|---|
| `01-hub` | 主控台渲染、状态卡、入口、时钟 | 无 |
| `02-chat-send` | 新建对话 → 输入 → 发送 → 等 LLM 回复 | **真实调 LLM（计费）**，写一个新会话 |
| `03-chat-mode` | 闲聊/计划/干活 三态 + `aria-pressed` | 改 `chat.mode`，结束恢复「干活」 |
| `04-settings` | 15 个页签切换 + 内容互异 | 无 |
| `05-agent-space` | Agent 空间主界面 + 子页签 | 起 `powershell.exe` |
| `06-hub-interact` | 桌宠开关往返、工具菜单三项、Esc 收起 | 起/销毁 deskpet |
| `07-windows` | deskpet / console-room / anima-starmap | 起三个窗口 |
| `08-chat-advanced` | 会话搜索/切换/删除/分叉、思考过程、工具详情、侧栏 | 只到确认框，全部取消，不删数据 |
| `09-settings-deep` | 15 页签控件巡检、主题切换往返 | 主题切回原值 |
| `10-agent-terminal` | 终端真执行 `echo`，连跑两条 | 起 `powershell.exe` |
| `11-float-overlay` | LLM 调 `show_float` 触发浮窗 | **真实调 LLM（计费）** |

## 已知问题

### 1. 冷启动首屏「空账号」期 —— 已排除，是 dev 模式开销（不是用户问题）

**最初结论是错的，这里更正。**

dev 模式下测到冷启动后首屏显示「已陪伴 0 日 / 记忆 0 条 / 亲密度 Lv.1」约 40 秒，看起来像严重问题。
用生产构建复测后结论反转：

| 指标 | dev 模式 | 生产构建 |
|---|---|---|
| CDP 端口就绪 | 12079ms | **940ms** |
| hub target 就绪 | 13161ms | **2214ms** |
| `#app` 挂载 | 46560ms | **2680ms** |
| 背景图加载 | 54470ms | **3088ms** |
| 状态卡有数据 | 54470ms | **3492ms** |
| DOMContentLoaded | 33394ms | **199ms** |
| **空白期（挂载→有数据）** | 7.9s | **0.8s** |

dev 的 40 秒拆开看：

| 阶段 | 耗时 | 性质 |
|---|---|---|
| `IMLifecycle.init (fire)` | 7304ms | 几乎全是 `await import("@/core/im/IMLifecycle")` 的 vite 按需编译 |
| `createApp+mount` | 23ms | 应用代码 |
| `hub > initialize()` | 305ms | 应用代码（initDB 149 + initTaskTables 49 + initVerificationTables 39 + loadData 68） |
| `navigation` DOMContentLoaded | 33394ms | vite dev 冷编译 |

**结论**：用户装的版本冷启动 3.5 秒出数据，空白期 0.8 秒。原报告的「40-70 秒」全部是 vite 编译开销。
剩下 0.8 秒的默认值闪现可以优化（骨架屏 / 等 `isInitialized` 再渲染状态卡），但不是缺陷。

> 教训：dev 模式测出的启动性能不能直接当用户体验。凡涉及启动耗时的结论，必须用生产构建复测。

### 2. 启动必现 WARN：数据库只读

```
WARN yeli_lib: record_activity 没落库（活跃度节奏少一次）：attempt to write a readonly database
```

每次启动都出现。写 `record_activity` 时数据库处于只读状态（或文件被锁）。影响：活跃度节奏少采样一次。

### 3. 无 Live2D 模型时桌宠窗口是纯空白

`07-windows` 实测：

```
canvas: 300x150, class="live2d-canvas canvas-hidden"
body 背景: rgba(0,0,0,0)
文本: 0 字
```

300x150 是 canvas 未初始化时的默认尺寸，`canvas-hidden` 说明被隐藏了。用户打开桌宠开关后看到的是一片**什么都没有的透明窗口**，没有任何「未配置模型」提示。

## 跑法

```bash
# 必须先起（裸跑 exe 会白屏）
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222 npm run tauri dev

node scripts/e2e-cdp/run-all.mjs                 # 全部 11 个场景
node scripts/e2e-cdp/run-all.mjs 08 10           # 指定场景
node scripts/e2e-cdp/diag-coldstart.mjs          # 冷启动时间线（自己 spawn，需先关掉实例）
```
