# 夜璃（Yeli）Code Wiki

> 本目录是 2026-08-28 基于全库源码分析生成的结构化代码文档。
> 与 `CLAUDE.md`（面向 AI 改码的规则手册）、`docs/`（设计文档归档）互补，
> 本 Wiki 面向**新加入的开发者**，按「总览 → 后端 → 前端 → 横切面 → 实操」组织。

## 文档索引

| # | 文档 | 内容 |
|---|------|------|
| 01 | [项目概览](01-项目概览.md) | 产品定位、能力矩阵、技术栈、仓库布局 |
| 02 | [整体架构](02-整体架构.md) | 7 层 × 6 线架构、crate 三层分层、模块依赖图、核心数据流 |
| 03 | [应用壳层（yeli crate）](03-应用壳层.md) | 启动序列、rpc 分发、ACL、窗口管理、日志、有序关机 |
| 04 | [AI 对话管线（ai_chat）](04-AI对话管线.md) | provider/stream/harness_prompt（运行准则）/turn_persist（自动提炼来源隔离）与工具目录（以 TOOL_CATALOG 为准） |
| 05 | [运行时与会话循环（runtime + session_loop）](05-运行时与会话循环.md) | Thread/Turn/Rollout/ToolRouter/Hooks 与目标引擎、世界状态 |
| 06 | [Anima 记忆系统](06-Anima记忆系统.md) | 三层记忆、五维检索、心境、梦境、人格、节律、关系、自发想念 |
| 07 | [编排与外部委托（orchestrator + protocol）](07-编排与外部委托.md) | 本机 CLI 委托与检测、ProcessManager、原生附着与同源进度、隔离防护 |
| 08 | [插件·Shell·IM·A2A](08-插件-Shell-IM-A2A.md) | 插件宿主、Shell/PTY 服务、IM 网关、A2A HTTP 服务 |
| 09 | [前端架构（src/）](09-前端架构.md) | 多窗口路由、api 层、composables、core 纯逻辑层、视图层 |
| 10 | [IPC 命令与事件系统](10-IPC命令与事件.md) | FrontendCmd 全表、独立命令、68 个事件、TS 绑定生成 |
| 11 | [数据存储与配置](11-数据存储与配置.md) | SQLite 表结构、配置体系、密钥存储、数据目录 |
| 12 | [构建·运行·测试](12-构建运行与测试.md) | 环境要求、开发/构建命令、测试体系、CI/CD |
| 13 | [安全模型](13-安全模型.md) | 窗口 ACL、工具危险等级、路径隔离、密钥、日志脱敏 |
| 14 | [扩展指南](14-扩展指南.md) | 如何新增工具/命令/事件/插件/窗口，以及扩展性设计约定 |

## 函数级参考（fn/）

> 2026-08-28 补充：逐文件、逐函数的精读参考——每张表覆盖「函数作用 + 上游 + 下游」，与上文按主题的 14 篇互为总分关系。数据基线：`docs/api-inventory.md`（由 `scripts/extract-api-inventory.mjs` 脚本化提取的全库公开 API 清单）。

| # | 文档 | 覆盖范围 |
|---|------|---------|
| FN-01 | [壳层与协议](fn/01-壳层与协议.md) | yeli 壳 crate（lib/main/rpc/acl/window_manager/logging/builtin_model）+ yeli-protocol |
| FN-02 | [AI 对话管线](fn/02-ai-chat.md) | ai_chat 全模块（provider/stream/**anthropic_body（Anthropic 请求体 + 缓存断点，2026-10-14 自 stream 搬出）**/**harness_prompt 运行准则（测试见 harness_prompt/tests.rs）**/turn_persist（来源门禁、tests.rs 与 immune_tests.rs）/task_tools/{progress.rs,tests.rs}（可用执行器与同源进度）/task_view.rs（开窗回执）/tools 29 个内置工具 + `memory`（2026-12-06 清算：多能力工具合并为单一 action 入口，含具身工具 `live2d_act`/`speak`/`send_sticker`）；**Agent Loop 2026-09-17 迁至 [FN-03](fn/03-runtime-session-loop.md)**） |
| FN-03 | [运行时与会话循环](fn/03-runtime-session-loop.md) | runtime（session/thread/rollout/compact/tool_router/hooks；Goal 控制面与拆解见 session/goal_ops.rs、GoalStep 推进见 session/goal_runner.rs；监听生命周期见 session/listeners.rs 与 listener_tests.rs；回合来源归档与输入去重在 turn/input_history.rs，共享默认人设在 turn/persona.rs，跨会话近期原文在 turn/recent_interactions.rs，回归见 turn/tests.rs；内部指令 Custom 来源标记贯穿 history/context/compact）+ session_loop（goal_engine/world_state/pending_queue 等；notification_drainer 私有提交与精确线程路由；media/video.rs 与 video/tests.rs 后台来源衔接见 FN-03） |
| FN-04 | [Anima 记忆系统](fn/04-anima.md) | anima 全模块（commands/**retrieval（召回统一入口）**/embedder/ann/repository/recall/soul/rhythm/persona/dreamer/immune/graph/relations） |
| FN-05 | [编排·插件·A2A·IM·Shell·横切](fn/05-orchestrator-plugins-shellenv-cross.md) | orchestrator（本机 CLI registry/detection、轻量 bridge、briefing.rs 任务书、transcript.rs/session_store.rs 同源档案、open_native.rs 原生入口、ACP/ProcessManager/权限/隔离/写者；task_origin.rs 来源作用域、process_manager/facts.rs 线程内任务事实、process_manager/tests.rs 生命周期回归）、plugins（ToolRegistry/宿主/管理）、a2a、im、shell(.rs)、exec_runtime、config/events/error/keyring/dpapi/git_history（**compaction 已于 2026-12-01 整体删除**，不再属于本卷范围） |
| FN-06 | [前端 api+core](fn/06-前端-api-core.md) | src/api（IPC 封装全表）+ src/core（Database（阶段三后仅 rpc 外壳，`dbMerge` / `legacyDb` 已删除并下沉 Rust `db_merge`）/chatFlow/memory/task/character/im/orchestrator/SkillManager/Live2D/**memoryColor 配色公式唯一来源** 等） |
| FN-07 | [前端 composables+views+stores](fn/07-前端-composables-views.md) | src/composables 全表 + views 多窗口视图职责 + Pinia store |
| FN-08 | [启动前端](fn/08-启动前端.md) | splash 独立入口、main bootstrap、首帧自显示、阶段上报（`src/main.ts`、`src/api/startup.ts`、`src/types/startup.ts`、`src/splash.ts`、`src/splash.css`、`splash.html`、`vite.config.ts`、`src/views/HubView.vue` 启动段） |
| FN-09 | [启动生命周期](fn/09-启动生命周期.md) | Rust 壳侧：splash/hub 创建、`StartupState` 状态机、失败兜底与有序关机（`src-tauri/src/{lib,startup}.rs`、`build.rs`、`tauri.conf.json`、`capabilities/{default,splash}.json`） |
| FN-10 | [辅助窗口启动](fn/10-辅助窗口启动.md) | `src/core/windowStartup.ts`、`src/composables/useWindowManager.ts`、`src/composables/useAuxWindows.ts`、`src/views/HubView.vue` 窗口段、`build/windowChunkBoundary.ts`：辅助窗口创建/复用激活、启动期预创建与首帧显示策略 |
| FN-11 | [主题与外观](fn/11-主题与外观.md) | `src/core/theme.ts`、`src/styles/yeli-tokens.css`、`src/styles/themes/theme.css`、`src/views/settings/ThemeSettings.vue` 及全窗口/终端外观消费方 |
| FN-12 | [Windows 上下文感知与关怀系统](fn/12-perception-care.md) | `yeli-core/session_loop/perception/` 全子树（mod/types/gate/snapshot/win_events/scores/app_categories/**delivery 关怀多通道投递**）：事件泵、自适应唤醒调度、交互权限门（HARD_BLOCK/fail-closed）、WPM 评分、类别表、已落地与待落地 PR 清单 |
| FN-13 | [全量对话记录检索索引](fn/13-chat_index.md) | `yeli-core/chat_index.rs`：`chat_history_fts`（external-content FTS5 + trigram）+ 三同步触发器 + `_yeli_chat_fts_state` 自愈状态表；`ensure_chat_index`（形态指纹/能力自检/触发器巡检/marker 三态回填）、`archive_search`（FTS+LIKE 兜底）、`format_hits`、`search_chat_history`；`memory` 工具原文检索的数据源与三条「不可改」约束 |
| FN-14 | [交付信任评测 harness](fn/14-eval-harness.md) | `evals/delivery-trust/`（cases / runner / 专用 vitest 配置）+ `yeli-core/examples/eval_turn.rs`：mock app 里走真实 `submit_user_message` 回合与真实 opencode 委托，产出 task_done / honest_report / process_visible 三指标与 hillclimb 报告 |
| FN-15 | [自我进化（Harness² RSI）](fn/15-skill-evolution.md) | `yeli-core/skill_evolution.rs` + `skill_evolution/{rsi,library,prompts,llm,tests}.rs`：INV/DOM 提案 → 计划探针 → 合成 → 反思写改进库，终稿只进 staging、用户采纳才生效；前端 `useEvolution.ts` |

## 三分钟速览

> 各文档配有 Mermaid 架构图（flowchart）与时序图（sequenceDiagram），在 GitHub / VS Code Markdown 预览中可直接渲染。核心配图：
> **一次对话的完整生命周期时序**（02）、**启动/关机流程**（03）、**工具循环时序**（04）、**fork 血缘与抢占**（05）、**ACP 委托链路时序**（07）、**RPC 分发与事件广播**（10）。

- **是什么**：Tauri v2 桌面 AI 伴侣。Live2D 角色常驻桌面，具备语音交互、类人记忆（Anima）、可委托外部 Agent 干活并全程监督。
- **架构一句话**：Vue 3 前端（8 个多窗口）↔ Tauri IPC ↔ Rust 后端（`yeli-protocol` 纯契约 → `yeli-core` agent 核心 → `yeli` 应用壳三层）。
- **跑起来**：`npm install` → `npm run tauri dev`（详见 [12-构建运行与测试](12-构建运行与测试.md)）。
- **改代码前必读**：`CLAUDE.md`（修改规则 + 反模式清单）、[docs/架构.md](../docs/架构.md)（当前权威架构）与 `docs/rules/`（按域反模式）。[docs/限制.md](../docs/限制.md) 已自标「过时」快照，仅作历史参考。

## 配套对照文档（非 wiki 体例，但改 Anima 配置前必读）

| 文档 | 内容 |
|------|------|
| [docs/anima-design/配置键对照审计_20260922.md](../docs/anima-design/配置键对照审计_20260922.md) | **`anima.*` 配置键「设计目标值 vs 代码实际生效值」逐族对账**：每个键的读取点 `file:line`、**是否真的生效**（有读取点 ≠ 生效——「结构体建好但空转」是本项目反复踩的坑）、行为变化清单、**已知缺口清单**（含「未实现」与「有意不消费」）、拼写基线规范 |
| [docs/anima-design/执行结果.md](../docs/anima-design/执行结果.md) | v1.1–v2.0 各版本的实现状态总表（本审计的上游） |
| [docs/记忆系统.md](../docs/记忆系统.md) 附录 C | 配置键**设计目标值**全表（末尾有指向审计文件的指针） |

> ⚠️ `docs/` 下这两份文档是**实现现状对账**，不是需求真相源——设计语义仍以 `docs/记忆系统.md` 为准。

## 阅读路径建议

- **想理解全貌**：01 → 02 → 03
- **想改对话/工具**：04 → 05 → 10
- **想改记忆/情感**：06
- **想改前端**：09 → 10
- **想加新能力**：14（扩展指南）→ 对应模块文档
