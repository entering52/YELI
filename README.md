# 夜璃 Yeli

> 桌面上常驻的 AI 伴侣——她记得你、有心境、会做梦；也是一位可靠的任务监督者——你把长时任务交给她，她指挥外部 Agent 干活，并对交付结果负责。

**夜璃**是一个 Windows 单机桌面 AI 伴侣（Tauri v2 + Vue 3 + Rust），以 Live2D 角色形态常驻桌面。她不是玩具桌宠，也不是又一个聊天框：她有持续演化的记忆与情绪（Anima 系统），具备真正的 Agent 能力（内置工具循环 + 目标引擎），并能通过 ACP 协议把长时编程任务委派给市场上成熟的外部 CLI Agent（opencode / claude / codex），全程监督直到交付。

品牌气质：**安静、克制、通透**（calm / restrained / luminous）。情绪价值来自结构清晰与行为诚实，不靠像素风与荧光色。

## 这个项目想成为什么

读完全部代码后，我理解夜璃的最终愿景是三层叠加的：

1. **一个"活着"的伴侣** —— 不满足于"会回复的聊天机器人"。Anima 记忆系统让她的记忆会像人一样遗忘、被情绪标记、在"做梦"时自主整理成感悟；心境是连续演化的 EMA 状态，坏消息的冲击大于好消息；她会主动发消息找你（昼夜节律调度的非齐次泊松过程 + 冗余/价值双门控），会感知你是否离开、是否深夜还在工作（三级隐私 opt-in 的环境感知）。目标是长期陪伴中积累出**值得信任的、有连续性的关系**。

2. **一双"能干活的手"** —— 不重造 Agent 轮子。她以指挥者姿态，通过 ACP 协议驱动 opencode / claude / codex 等成熟 CLI Agent，把自己的"陪伴"升级为"交付"：用户一句话下达长时任务（写代码、批量改、查资料），她负责调度、实时进度流、优雅取消、超时兜底、边界防护（工作区限定 + 禁路径 + 越界检测）和验证门。

3. **一张更大的 Agent 网络中的节点** —— 通过 A2A 协议（JSON-RPC，默认端口 8420）她也能被其他应用当作远程 Agent 编排，同时保持安全边界（远程消息不注入任何工具）。

一句话：**情感上的伴侣 + 生产上的指挥官**，全部本地优先、隐私可控。用户对她的信任有两种——"愿意长期陪伴"的信任与"敢把任务交出去"的信任（交付信任），两者的共同前提是行为诚实与过程可见。

## 核心能力

### AI 伴侣体验
- **Live2D 常驻桌面**：PixiJS WebGL 渲染（空闲 30fps / 活跃 60fps），优先级动作调度（强制 > 对话 > 交互 > 待机）、表情与动作独立通道、口型同步（Web Audio RMS → ParamMouthOpenY）、视线跟随鼠标、点击穿透命中测试、DPI 变化与 WebGL 上下文丢失自动恢复。
- **全双工语音**：Whisper STT（sidecar）+ sherpa-onnx 本地 TTS，支持模型热切换。
- **关系演化**：好感度浮点存储 + 抗性衰减（陌生期 0.85 → 熟悉期 0.7），本地交互经 `evolve_local_relation` 持久化。
- **世界状态（WorldState）**：心境（EMA）、精力/时段、亲密度/信任度、目标进度、未完成待办，汇聚为单一 `<world>` 块注入上下文。
- **自发消息**：基于 Gamma-Poisson 后验 × 昼夜节律 × 亲密度 × 交互衰减 × 心境的强度调度，带不应期与每日上限；发送前过冗余检查（余弦相似度）与角色人格价值检查双重门控。
- **环境感知**：L0（空闲/电源，默认开）/ L1（前台应用，默认关）/ L2（屏幕视觉理解，默认关）三级隐私模型，六类触发规则（离开归来、解锁、专注、拔电源、分心、深夜工作）。

### Anima 记忆系统
- **遗忘**：Ebbinghaus 曲线 + 情绪调制（`effective_stability` 由 arousal / valence 调整保留率）。
- **情绪印记**：写入时自动估计情感 valence/arousal；心境是带负面偏差的 EMA（坏事件冲击 0.25 > 好事件 0.15），每 5 分钟向基线回归。
- **联想**：写入时自动建相似边；检索结果相邻两两 Hebbian 增强（回忆即强化）。
- **梦境整合**：每 30 分钟一次三阶段——遗忘归档 → 聚类 ≥3 条生成 dream 感悟 → 30% 概率潜意识打捞。
- **五维加权召回**：语义 40% + 鲜活 20% + 重要 15% + 近因 10% + 心境一致 15%。
- **记忆星图**（`anima-starmap` 窗口）：星是记忆、线是联想、涟漪是回忆——Anima 的诚实可视化，Worker 力导向布局 + LOD 裁剪保 60fps。

### 长时任务监督（Agent Hub）
- **ACP 编排**：`ProcessManager` 经 ACP v1 协议驱动外部 CLI Agent，白名单见 `orchestrator/process_manager.rs` 的 `ACP_AGENT_WHITELIST`（opencode / claude / codex…，含安装提示与自动发现）。
- **统一任务模型**：todo / task 共用 TodoStore（计划步骤由 goal 引擎投影进 TodoStore）；`task` 工具以 `action` 区分 create/list/get/output/update/stop/wait/view，`create` 可选 spawn 子代理执行，任务五态（pending / in_progress / completed / failed / cancelled），`todo://changed` 实时推送前端任务卡。
- **GoalEngine**：目标状态机、多级暂停栈（用户消息可抢占）、失败指纹、平稳性控制、检查点崩溃恢复。
- **验证与防护**：scope check → lint → build → test 验证门；`isolation.rs` 路径穿越防护；命令白名单；Writer 互斥协调；子进程优雅关机清理。

### 工具系统（Agent Harness）
- **31 个内置原子工具**（另有 `memory` 回忆工具，`TOOL_CATALOG` 共 32 条），单一真相源为 `ai_chat/tools/mod.rs` 的 `TOOL_CATALOG`：文件（read/write/edit/grep/glob）、命令行（bash/shell 按 `exec.backend` 互斥只注入一个 + `exec_job` 后台命令任务）、联网（websearch/webfetch）、任务（todo/task/goal_control）、提问（ask，无条件确认门）、上下文（context_fold）、技能（skill）、配置（config/mcp）、记忆（memory_write/memory）、媒体（media_image/media_generate_video）、视觉（vision：read/screenshot）、桌面任务（desktop_task）、夜璃窗口控制（yeli_window）、日志自省（read_console）、表现（show_float/live2d_act/speak/send_sticker）、IM（im_send）、技能进化裁决（evolution_decide）。多数多能力工具为单一 `action` 入口，危险等级按 action 分级（只读 action Safe、写类 Confirm）。
- **两档模式**：聊天顶栏「日常 / 工作」。日常档（Minimal，默认）17 件套（bash 或 shell + memory + memory_write + todo + ask + evolution_decide + send_sticker + read + glob + edit + write + vision + speak + websearch + read_console + yeli_window + show_float，本地回合另叠加 `delegate_to_<agent>`；IM 剔除命令行 16 件）；工作档（Full）开放全部内置工具。
- **三级危险分级**：Safe / Confirm / Forbidden；确认弹窗支持"允许一次 / 会话始终允许 / 始终允许此命令（落盘白名单）"，30s 超时 **fail-closed**。
- **bash 命令白名单**：`{appData}/command_allowlist.txt` 逐条管理，每次执行现读盘，支持 `*` 通配。
- **MCP 插件**：按 server 配置 danger 等级与工具白名单过滤。
- **双模式**：`日常`（安全工具子集）/ `工作`（全量工具）。
- **成本控制**：Prompt cache 前缀稳定化（动态内容后置）、幂等外部调用结果缓存（300s TTL）、上下文压缩（compaction）、记忆 25 条阈值压缩对齐前端窗口。

### IM 与 A2A
- **QQ / 微信接入**：QQ 走官方 WebSocket 网关（Rust 侧 URL 门禁，仅 wss + `api.sgroup.qq.com`）；消息去重、Owner 绑定强制（非 owner + 未开委托 = 静默忽略）、速率限制、日志脱敏。
- **远程委托**：在 IM 里也能给夜璃下任务，由她调度子代理执行并回报。
- **A2A 服务端**：`GET /.well-known/agent.json`（Agent Card）+ `POST /`（JSON-RPC 2.0：message/send、tasks/get…）；远程消息走 AI 引擎 + 人格，**不注入任何工具**。

## 架构

### 7 层纵向 + 6 条数据流线

```
L7 用户可见层   透明窗口 · Live2D 角色 · 气泡 · 设置 · 托盘
L6 表现层       Vue 3 + Pinia · Live2D 渲染 · 动画调度 · 口型
L5 前端服务     IPC 封装 · 事件总线 · 音频队列 · 流式渲染
──────────────── Tauri IPC (L4) ────────────────
L3 Agent 核心   LLM 流式 · 工具系统 · 记忆(Anima) · 情绪 · 编排
L2 基础服务     SQLite · 配置 · 日志 · 密钥存储 · HTTP
L1 系统层       窗口管理 · 托盘 · 快捷键 · 自启动 · 单实例
L0 物理层(预留)  传感器 · 执行器 · IoT · 机器人
```

```
① AI 对话线    输入 → run_chat_stream → LLM(SSE) → 工具循环 → 流式渲染
② 记忆线       embedding + 遗忘 + 情绪印记 + 梦境 → 五维召回
③ Live2D 线    PixiJS WebGL → 优先级动作 → 表情/口型/视线
④ 编排线       TaskBriefing → ProcessManager → ACP → 外部 Agent → 验证门
⑤ IM 通信线    QQ/微信 → 去重 → Owner 绑定 → 路由 → AI 对话
⑥ 生命周期线   单实例锁 → 配置 → DB 迁移 → 后台任务 → 有序关机
```

### Rust Workspace 三层（对齐 codex-rs 定位）

| Crate | 职责 |
|---|---|
| `yeli-protocol` | 纯契约层（零 tauri 依赖，serde + ts-rs，TS 类型镜像的唯一来源） |
| `yeli-core` | agent 核心：session_loop / 工具循环 / anima 记忆 / orchestrator 编排 / IM / A2A / 媒体 / 插件 |
| `yeli`（src-tauri） | Tauri app 壳：组装 / RPC 分发 / 窗口管理 / 日志 |

### 多窗口

| 窗口 | 视图 | 用途 |
|---|---|---|
| `hub` | HubView | 主面板：Live2D 画布、气泡、快捷操作（关闭它 = 退出应用） |
| `chat-room` | ChatView | 独立聊天：消息列表、会话侧栏、MCP / Skill 面板 |
| `agent-space` | AgentSpaceView | 任务工作台：五态任务卡、执行进度 |
| `anima-starmap` | AnimaStarMapView | 记忆星图 |
| `deskpet` | DeskPetView | 桌宠模式 |
| `float-overlay` | FloatOverlayView | 悬浮泡（纯展示窗，最小权限：无 rpc/sql） |
| `settings` | SettingsView | 配置：Provider / TTS / 情绪 / 人设 / 主题 |
| `console-room` | ConsoleView | 开发者控制台 |

## 技术栈

**前端**：Vue 3.5 · TypeScript · Pinia · Vite 6 · PixiJS 6 + pixi-live2d-display · xterm · vue-i18n · marked / highlight.js
**后端**：Rust（edition 2021）· Tauri v2 · tokio · SQLite（rusqlite，库文件统一经 `db_open` 打开；前端不持有任何 SQL 连接，写事务在 Rust 侧单连接内严格原子）· reqwest · tracing
**语音**：whisper-cli sidecar（STT）· sherpa-onnx（本地 TTS）
**构建**：NSIS（perMachine → `C:\Program Files\yeli\`），release 优化 lto=thin / codegen-units=1 / strip

## 快速开始

**前置条件**：Windows · Node.js v18+ · Rust stable · Visual Studio Build Tools（"Desktop development with C++"）
**Whisper 模型**：`src-tauri/resources/ggml-base.bin`（约 148MB）不在仓库中，需单独下载。
**外部 Agent（可选）**：`npm i -g opencode-ai`，或让夜璃自动发现已安装的 claude / codex。

```bash
npm install                # 安装前端依赖
npm run tauri dev          # 开发模式（前端热重载；Rust 改动后重启）
npm run tauri build        # 生产构建 → src-tauri/target/release/bundle/

npm run dev                # 纯前端开发服务器（端口 1420，无 Rust 后端）

cargo build -p yeli        # 构建 Rust workspace
cargo test -p yeli-core    # 后端测试（单测 + e2e）
npm run test:all           # 全量测试：cargo test + vitest + node --test
```

应用数据存放于 `%APPDATA%\com.fg.yeli\`（配置、SQLite、技能、附件、背景、命令白名单）。

## 安全与隐私设计

这个项目在安全上的投入远超一般桌宠应用：

- **密钥隔离**：API Key 存 OS 钥匙串；`SENSITIVE_KEY_PREFIXES` 拦截敏感配置进入模型上下文；DPAPI 辅助保护。
- **最小权限**：capabilities 精确域名白名单（禁止 `https://**`）；每窗口按用途裁剪权限（float-overlay 无 RPC/SQL）；WS 连接 Rust 侧 URL 门禁。
- **工具安全**：三级危险分级 + 确认门 30s fail-closed + bash 逐条白名单 + 会话级授权不可覆盖不可授权工具。
- **边界防护**：子代理工作区限定、路径穿越归一化检测、ACP Agent 白名单、命令白名单。
- **隐私分级**：环境感知三级 opt-in，屏幕视觉理解（L2）的临时截图用后即毁 + 崩溃残留启动清理。
- **日志脱敏**：先脱敏再截断，覆盖 token / `sk-` / `Bearer` 形态。

## 文档导航

- [CLAUDE.md](CLAUDE.md) — 修改规则与约定总入口
- [docs/架构.md](docs/架构.md) — 7 层架构与 6 条数据流线权威文档
- [docs/记忆系统.md](docs/记忆系统.md) — Anima 记忆系统设计
- [docs/rules/](docs/rules/) — 按域反模式（Live2D / Tauri 窗口 / Vue / Rust 后端）
- [wiki/](wiki/README.md) — 14 篇主题总览 + 函数级参考（函数关系图、已知问题、修改记录）
- [PRODUCT.md](PRODUCT.md) — 产品定义与设计原则

## 起源

夜璃 fork 自 GitHub 上的 [Yuki](https://github.com/FGXYX/yuki)，此后经历三次完整重写（自底层向上），原始代码已不可辨认——如今它是一个独立演进的项目。

## License

[GPL-3.0-only](LICENSE)
