# 10 · IPC 命令与事件系统

前后端唯一通道是 Tauri IPC。分三类：**统一 RPC**（`rpc_handler` + `FrontendCmd`）、**独立 command**、**事件广播**（Rust → 前端）。

## 对话打开委托视图（2026-11-17）

内置 `task`（view）校验已有委托档案后显示预热的 `agent-space` 窗口，发送 `orchestrator://task-view`（`TaskViewRequest`：request_id/task_id/view）。窗口加载同源实时记录，并按需执行后端 `OpenNativeHint`，用 `orchestrator://task-view-result`（`TaskViewResult`：request_id/opened/note）回执；Rust 最多等 15 秒，只凭匹配回执确认动作。发出终端命令或浏览器打开请求，不代表 CLI 已启动或模型已执行。后台汇报回合不可调用此工具；回环 URL opener 权限仅授予 Agent 空间。

## 统一分发：rpc_handler

前端调用方式（仅 `src/api/` 层允许）：

```ts
invoke('rpc_handler', { cmd: { type: 'startChatStream', request } })
```

- [rpc.rs](../src-tauri/src/rpc.rs) 定义 `FrontendCmd`（`#[serde(tag="type", rename_all="camelCase")]`，57 变体）。
- 入口先过 **ACL 门禁**：`acl::window_allows_app_cmd(window.label(), &cmd)`——fail-closed，无权窗口返回 FORBIDDEN。
- 泛型实现 `rpc_handler_impl::<R>` 供 mock 测试直覆盖。

```mermaid
sequenceDiagram
    autonumber
    participant FE as 前端 src/api 层
    participant IV as tauri invoke
    participant ACL as acl.rs 门禁
    participant RPC as rpc_handler_impl
    participant CORE as yeli-core 业务

    FE->>IV: invoke('rpc_handler', { cmd })
    IV->>ACL: window_allows_app_cmd(label, cmd)
    alt 无权（fail-closed）
        ACL-->>FE: FORBIDDEN
    else 有权
        ACL->>RPC: 放行
        RPC->>CORE: match 变体分发
        CORE-->>RPC: 结果 / ErrorPayload
        RPC-->>FE: JSON（camelCase）
    end
    Note over FE: 读类 CONFIG_UNAVAILABLE（降级态）→ 返回类型安全降级值<br/>写类 rethrow（不虚报成功）<br/>通用 CONFIG_ERROR（门禁/参数/写失败）→ 普通失败，不降级
```

### 事件广播模型

```mermaid
flowchart LR
    R["Rust app.emit(EVENT_X)<br/>（全局广播）"] --> W1["hub"]
    R --> W2["chat-room"]
    R --> W3["其他窗口"]
    W2 --> F["监听方按 payload 过滤<br/>（session_id / request_id）"]
```

### FrontendCmd 变体清单（按域）

| 域 | 变体 |
|----|------|
| 聊天 | `startChatStream` `cancelChatStream` `submitDelegationResult` `submitToolConfirmation`（`rememberCommand?` 可选，缺省 false —— 旧前端不传即向后兼容，不落盘；`answers?` 可选（2026-09-13）—— ask 表单态整卷答案 `{answers:[{question,selected}],notes?}`，Rust 格式化为「用户已回答提问」回传 LLM）`grantToolApproval`（仅接受可会话 grant 的工具，**`ask`/`im_send`/`bash`/`shell`** 直接拒绝——它们不读 SessionGrants，策略见 `tools::confirm_gate_policy`） |
| 配置 | `configGet` `configGetBatch` `configSet` `configGetProviders` `configSetProviders` `configSetProviderApiKey`（key 走钥匙串）`configGetTtsList` |
| Provider | `providerTestConnection` `providerListModels` |
| IM | `imGetConfig`（掩码后的配置，`*Exists` 标志）。**渠道控制面（阶段四，ACL 仅 `settings`）**：`imStart` `imStop` `imRestart` `imRequestStatus` `imLogin` `imLoginPoll` `imLoginInput` `imLoginCancel` `imPairingConfirm`（`{channel}` / `{channel,input}` / `{channel,code}`；`imLogin`/`imLoginPoll` 后台执行立即返回，`imPairingConfirm` 同步返回 `{ok, externalUserId?, error?}`，其余结果经 `im://*` 事件回传）。`imGetChannelSecrets` 密钥回传面已移除（IM 密钥不再跨 IPC） |
| 编排 | `orchestratorSpawn` `orchestratorCancel` `orchestratorCollectResult` `orchestratorListActive` `orchestratorCleanupFinished` `orchestratorListAgents` |
| Writer 协调 | `tryAcquireWriter` `setPending`（payload 强类型 `PendingPayload`）`releaseWriter` `activeWriterCount` |
| Shell | `runProjectCommand`（命令白名单）`runSimpleCommand` |
| MCP | `getAllMcpTools` `executeMcpTool` |
| 音频/语音 | `transcribeAudio`（base64）`ttsSynthesize` `ttsTestVoice` `ttsHotSwitchModel` `voiceGetStatus` |
| 文件/资产 | `fileExists` `copyToAppData` `clearHubBackground`（B1 门禁）`deleteModelFolder` `attachmentsCopy` `imageAdmit` `imageAdmitBytes`（2026-12-15，base64 粘贴图片入场）`imageRefPath` |
| 生命周期 | `clearAllData` `setClickThrough` `motionAliasSet` |
| 插件 | `pluginList` `pluginInstallFromDir` `pluginApprove` `pluginSetEnabled` `pluginUninstall` |
| PTY | `ptySpawn` `ptyWrite` `ptyResize` `ptyKill` `ptyList` `ptyReadFrom` |
| 线程 | `listThreads` `threadStatusSnapshot` `forkSessionThread`（boundary 对齐 codex lastTurnId 语义）|

### 错误载荷与错误码（`ErrorPayload{code,message,retryable}`）

* 两条来源：`AppError::to_payload()`（`error.rs`，六个变体映射到 **5 个码**，`Serde`/`Internal` 有意共用 `INTERNAL_ERROR`）与**手搓** `ErrorPayload { code: … }`（`FORBIDDEN` 走 `acl.rs:18`；`CONFIG_UNAVAILABLE` 走 `rpc.rs:370`；`AUTH_ERROR` `:2029`；`INVALID_MEDIA_GROUP` `:360`）。合计实测 **12 个码**。
* `to_payload` 的契约是"**只给码 + 一句通用文案**"：生产代码里 `AppError::Config(format!(…))` 写的都是带路径/门禁原因的内部句子，而 `#[error("…: {0}")]` 的展示串**恰好就是**那句内部文案 ⇒ 谁把 `e.to_string()` 当对外消息发出去，就等于把凭据路径写进前端横幅。现在由 `error::tests::to_payload_never_leaks_the_internal_message` 守着（六个变体各造一个带暗号的实例）。
* ⚠️ **降级码与通用码是两个码，不许合并**（2026-09-11 拆分）：前端 `src/api/rpc.ts` 只在 `code === 'CONFIG_UNAVAILABLE'` 时"一次性降级横幅 + 类型安全降级值（写类 rethrow）"；`CONFIG_ERROR` 语义是普通失败，据它降级会把"文件名门禁拒绝"显示成"ConfigManager 初始化失败"并吞掉真因。这条由 `error::tests::degraded_code_is_distinct_from_generic_config_error` + 静态锚 `scripts/error-codes.test.mjs`（E2）双向守着。
* 降级文案今天有**三处手抄**：Rust `config_unavailable()` 的 message、前端 `CONFIG_UNAVAILABLE_MSG`、vitest 夹具 `tests/unit/api/rpc.test.ts`（它喂的是假 payload，所以后端文案漂了它照样绿）。E1 逐字比这三处，并要求 `isConfigDegradedError` 的文案兜底短语真是后端 message 的子串（否则那条兜底分支永远不命中）。
* `retryable` **有读者了**（更正：本页此前写的是「前端没有任何读者」，那是第一百一十八批之前的状态）——`src/core/errors.ts:34` 的 `getErrorMessage()` 在 `retryable === true` 时把「（可重试）」拼进用户可见文案，第二百五十四批起 Agent 工作空间的 11 处写操作失败弹窗也走这条归一化。⚠️ 但它**仍然不是重试策略的输入**：全仓没有一处按它决定要不要重发（`src/api/rpc.ts:34` 的 `RpcErrorPayload`、`src/types/config.ts:164` 的流式 `Error` 事件仍是纯类型声明）。⇒ 那张 retryable 表仍是它的唯一真相，将来要按它做自动重试的人得先确认语义（登记在 `scripts/error-codes.test.mjs` 的 E4 处置表里）。

## 独立 Tauri command（不走 rpc_handler）

| 命令 | 说明 |
|------|------|
| `anima_*` × 29 | 记忆系统命令（清单见 [06](06-Anima记忆系统.md)）|
| `anima_deferred_care_list` / `anima_care_decisions` / `anima_perception_stats` | 感知关怀系统三条**只读**视图（PR-12：延迟关怀池 / 决策审计（limit 缺省 50，钳制 1..200）/ 某本地日分档统计（day 缺省=今天，非法格式报 `PERCEPTION_ERROR`））；前端封装 `src/api/perception.ts`，消费方为设置页「感知关怀」面板 |
| `window_restore_position` | 窗口位置恢复（**保存**不走 IPC，关机路径内部完成）|
| `toggle_mouse_tracking` | 鼠标跟踪开关 |
| `get_todo_state` | todo/plan 会话内存态快照 |
| `a2a_get_config` / `a2a_set_enabled` / `a2a_set_port` / `a2a_set_token` / `a2a_set_bind` / `a2a_set_max_calls` | A2A 服务配置（令牌只写不读：`KeychainManager` 存取，`A2aConfig` 仅回 `tokenSet` 布尔）|

> ⚠️ 独立 command 必须同时登记 `capabilities/*.json`（AppManifest 命令白名单）——漏登记 = 全窗口静默失效。

## 事件系统（Rust → 前端，`events.rs` 现登记 73 个常量，2026-12-07 阶段四后实数）

> 计数口径：`grep -c "pub const EVENT" yeli-core/src/events.rs`（2026-09-24 为 71，2026-09-25 补 `media://` 两条后为 73，同日把三个模块局部常量搬回来后至 **76**，2026-10-22 登记前端内部深链 `settings://open-tab` 后为 **86**；之后经多轮减法重构（含阶段四删除 10 个 IM 控制/回执常量）实数为 **73**）。此前本文写 70、`wiki/02` 写 68，均为 `memory-revised` / `a2a://status-changed` 等新增后的滞后值。**这个数现在由锚守着**：`scripts/event-contract.test.mjs`（`npm run test:db` 已包含）逐条比对 events.rs ↔ `src/types/events.ts` ↔ 两侧真实 emit/listen 点，新漂移必须登记理由才放过。

常量单一真相源：`yeli-core/src/events.rs`；前端镜像 `src/types/events.ts` + `src/api/events.ts`。「单一」此前是**宣称不是事实**——`git-history://changed` / `evolution://changed` / `float://show` 三个常量各自住在发出它的模块里（2026-09-25 已搬进这张表；⚠️ 搬的时候连带发现：契约锚的前端采集正则把域名写成 `[a-z0-9_]+`，不接受连字符 ⇒ `git-history://changed` 那个名字**在账上永远无法被镜像**，登记的理由恒成立。现已加自检锁，详见评审 §7.11）。按前缀分组：

| 前缀 | 事件（节选） |
|------|-------------|
| `agent://` | `stream`（流式主通道）`state` `progress` `emotion-motion` `context-compacted` |
| `anima://` | `dream` `reembed-progress` `embedder-status` `dream-budget` `persona-changed` `rhythm-state` `relation-changed` `relation-deleted` `graph-activation` `graph-changed` `memory-revoked` **`memory-revised`**、**`posture`**（2026-10-14 新增：Live2D 姿态层数据源，payload `PosturePayload{valence,arousal,intimacy,energy}`——ts-rs 导出、camelCase、量化 0.01；`session_loop/posture.rs` 5s 采样、变化或 15s 心跳才发，非逐帧；消费点 `src/live2d/posture-feed.ts`）（`memory-revised` 于 2026-09-22 新增：v1.6 矛盾→修订链路，payload `MemoryRevisedPayload{memoryId,supersededId,revision,confidence}`；消费点 `views/settings/MemoryEraseCard.vue`） |
| `orchestrator://` | `task-progress` `task-status-changed` |
| `im://` | **结果回传（Rust ImManager / router → 设置页 / 聊天室）**：`message` `status-changed` `login-prompt`（payload `promptUrl` = 二维码**内容串**，由设置页用 `qrcode` 渲染）`login-result` `login-fail` `login-required`（适配器发出，`ImManager` 自动拉起登录）`login-input-required` `pairing-pending` `pairing-result`。阶段四已删除「前端 → Rust」方向的控制事件常量（`start/stop/restart/request-status/login/login-poll/login-cancel/login-input/pairing-confirm`，现为强类型 RPC）与 `send-request`（`im_send` 直连 `ImManager::send`，不再往返前端）。这张表仍是事件名唯一清单（前端 `EVENT` 表按它镜像），别当死代码删——理由写在 `events.rs` 这组常量顶部 |
| `wechat://` | `login` `qrcode` `poll` `login-fail` `login-cancel` `poll-result` |
| `tool://` | `confirm-required`（payload：`sessionGrantable` = 是否渲染「会话始终允许」，策略唯一真相源 `tools::confirm_gate_policy`；`canonicalCommand?` = bash 命令白名单「将要记住的命令」，**只读不回传**）`confirm-resolved` |
| `turn://` | `available` `completed` |
| `goal://` | `decomposition` `state` |
| `cua://` | `emergency`（请求已收到，不代表执行器瞬时停止）、`hotkey-status`（注册结果）；Agent Space 监听后回读 `cua_emergency_status`，启动时也拉快照 |
| `live2d://` | `model-changed` `model-load-error` |
| `env://` | `changed`（环境感知快照变化，payload `EnvSnapshotPayload`；env-sampler 采样后 diff 广播——**PR-2 起事件驱动**（原 30s tick），具身阶段 2/3。**2026-09-14 起有首个前端消费方**：hub 状态栏语境行 `useEnvContext`，读 `contextKind` / `sessionDurationSecs` / `blocked` 三个 PR-6 新字段）|
| `session://` `config://` `memory://` | `changed` `history-updated` |
| `settings://` | **`open-tab`**（2026-10-22 新增：前端内部跨窗口深链，hub → settings，payload = 设置页 tab id。`src/core/settingsDeepLink.ts` 先写 `localStorage` pending 再 `emitTo`，设置窗挂载时消费 pending 一次并订阅即时事件；Rust 不 emit，登记只为两侧拼写对账，同 `im://login*` 先例）|
| `shell://` `terminal://` | `stdout/stderr/error/close` `output/exit` |
| `plugin://` | `changed` `log` |
| `a2a://` | `status-changed`（payload `{running, port, error, bind, listensOn, tokenSet}`，camelCase；**2026-09-24 起补 `bind`/`listensOn`/`tokenSet` 三字段**——`tokenSet` 只是布尔，**绝不含令牌值**。前端 `A2aSettings.vue` 收到事件后改为回读 `a2a_get_config` 取权威快照，不再自行拼 `http://localhost:{port}`）|
| `media://` | `generated`（payload `{capability, assets:[{id,kind,mediaType,bytes,width,height,durationSecs}]}`；emit 点 `media::broadcast_generated`——**前台与后台两条完成路径共用**，2026-09-25 起后台跑完的视频也会发这条，否则结果只存在于模型的一句转述里）`task-progress`（payload `{taskId,status,progress,sessionId,capability,model}`；`progress:null` = 供应商没报数，UI 画不确定态而非 0%。emit 点 `media/video.rs::emit_progress`，**终态也发**）|
| `system://` `console://` | `log` `dpi-changed` `clear-logs` |
| `git-history://` `evolution://` `float://` | `changed`（委托 Git 历史落盘后 → agent-space 历史树；消费方 `useAgentSpace.ts` 引 `EVENT.GIT_HISTORY_CHANGED`）`changed`（技能 staging 变化 → 进化面板；`useEvolution.ts` 引 `EVENT.EVOLUTION_CHANGED`）`show`（`show_float` 工具 → float-overlay 窗口；⚠️ 该窗口 webview 未就绪时事件会丢，故**先暂存再广播**，挂载后 `get_pending_float` 补拉）。三条 2026-09-25 起才在 `events.rs` 注册——此前常量住在发出方模块里，前端 listen 写裸字面量 |
| `input://` | `mouse-move`（60Hz 节流）`mouse-move-toggle` |
| `app://` | `open-settings` `toggle-mute` `toggle-always-on-top` `shutdown` |
| 其他 | `todo://changed` `deskpet://chat-*` `motion://request-current` `stats://update` `audio://stop` |

> 2026-10-23（批 263 刀一）：`yeli://visibility-changed` **已整块删除**（常量 + `WindowVisibilityPayload` + 两处 `emit` + ts-rs 生成物 + `src/types/events.ts:126` 镜像）。链条：批 262 刀一把 hub 挂钟与窗口可见性解耦 → 刀三删掉 `HubView` 的 `isWindowHidden` 整条链（该事件**唯一消费者**）→ 于是 Rust 那两个 `emit`（hub `CloseRequested`→hide、托盘 `show`）变成**零消费者广播**。删它不是为了省那两次序列化，而是**删掉一个会让下一个人误判"事件还活着"的假接口**。⚠️ 本仓的通用判据由此补一条：**「有没有生产者」与「有没有消费者」要分别验**——零生产者的监听（`tauri://minimized` / `unminimized`，连 `tauri::WindowEvent` 枚举都没有 Minimized 变体）与零消费者的广播（本事件）是两种不同的死法，前者删监听、后者删 emit + 常量 + payload，**别混成一句"没人用"**。

## TS 绑定生成（ts-rs）

```bash
npm run codegen   # = cd src-tauri && cargo run --bin export_bindings
```

- 跨 IPC struct 加 `#[derive(TS)] #[ts(export)]`；导出目录由 `src-tauri/.cargo/config.toml` 的 `TS_RS_EXPORT_DIR` 全局指定到 `src-tauri/bindings/`。
- **serde/ts rename 必须成对**：`#[ts(rename_all="camelCase")]` 不影响 serde——enum 缺 `#[serde(rename_all)]` 会导致前端 camelCase JSON 反序列化整个失败（历史血坑，详见 CLAUDE.md 反模式）。

## 新增命令检查清单

1. `FrontendCmd` 加变体（或新独立 command）→ `acl.rs::allowed_windows` 加窗口授权
   → **并且必须同步 `acl.rs` 测试里的 `matrix()`**。漏 `matrix()` 不会被编译器管，
   也不会被任何一条 ACL 测试管：`rpc_handler_impl` 与 `allowed_windows` 两个 match 是穷举的
   （漏臂 = 编译失败），唯独 `matrix()` 是手写清单，而 7 条 ACL 测试里 3 条整个由它驱动
   ⇒ 漏项的变体等于**没进门禁**，`allowed_windows` 给它全窗口放行也测不出来（实测见评审 §7.29）。
   现在这条由 `test_matrix_covers_every_frontend_cmd_variant` 兜住：变体清单取自 serde 自己的
   反序列化器错误文案，与 `matrix()` 双向比对。
2. `capabilities/<window>.json` 声明权限（独立 command 才需要）
3. `src/api/` 加封装（读类传降级值约定）—— **`{ type: 'camelCase变体名', 字段… }` 两侧都是字符串**：
   tag 由 serde `rename_all="camelCase"` 生成、字段由 `rename_all_fields="camelCase"` 从 snake_case 生成，
   拼错或改名 `cargo`/`vue-tsc` 都不报，后果是运行时反序列化失败或参数被忽略。
   这条由锚 `scripts/rpc-wire.test.mjs` 判（`npm run test:db` 已含）：tag 必须是真实变体、
   字段不得多也不得少必填、凡 ACL 放行的变体前端必须发得出来（例外逐条登记理由）。
   ⚠️ **响应侧是同一枚硬币的另一半**：`invokeRpc<{ path: string; mediaType: string }>` 里的字段
   是手抄 `rpc.rs` 臂里 `json!({...})` 的返回 key，两侧同样都是字符串 ⇒ 改错了编译期无感，运行时读成
   `undefined`。同一条锚的 **W6** 判一跳可解析的内联镜像；两跳的（如 `runProjectCommand` →
   yeli-core `command_result()`）由**生产者侧的 Rust 测试**
   `command_result_wire_keys_are_exact_and_snake_case` 钉住 —— 它的 `exit_code` 是全仓 IPC 响应里
   **唯一不走 camelCase** 的字段，别"顺手规范化"（`verification.ts:248` 判 `!== 0`，改名即恒真）。
   其余具名响应镜像（实测 22 处，12 处 Rust 侧根本没有同名 struct）暂不判，见本页末行决策项。
4. TS 类型镜像（codegen 或手写 `src/types/`）—— **手写那一路没有担保**：Rust 若在 `json!({...})`
   里手写 key（如 `pty.rs:221` 的 `json!({ "id":…, "exitCode":… })`），前端接口就是**手抄**，
   抄错方向两侧都是字符串、`cargo`/`vue-tsc` 都不看。这条由锚 `scripts/event-payload.test.mjs` 判
   （`npm run test:db` 已含）：`listen<手写镜像>` 的每个字段必须真的出现在该事件的 emit 载荷里，反向亦然。
   ts-rs codegen（`@bindings/…`）自动豁免，但**豁免要按文件追出 import 出处**——追不到就是没登记的跳过 ⇒ 红。
5. 六条线调用方脑验一遍（IPC 是全线交汇点）

> 独立 command 这条路上共有**四张表**：`#[tauri::command]` 定义 → `lib.rs generate_handler!` 注册
> → `build.rs AppManifest.commands` 白名单（权限标识符 `allow-<kebab>` 由它生成）→ `capabilities/*.json` 放行，
> 再加前端 `invoke('name')` 这一处消费点。四张表 + 消费点**互相对不上时没有一条会编译失败**，
> 已由 `scripts/ipc-surface.test.mjs`（`npm run test:db`）逐项判红；实测基线 69/69/69 与 66 个 invoke 字面量。
> 并集一致**还不够**：capability 按窗口生效，后端还要求「权限落在**实际调用它的那扇窗**」。⑥a/⑥b 从 `App.vue` +
> `windowLabels.ts` 解析窗口→视图，要求 import `useChat` 的窗口放行 claim-turn/turn-poll/anima-recall、import
> `useDeskPet` 的窗口放行 `core:window:allow-set-position`（2026-10-22 批 243 新增，见 [13](13-安全模型.md)）。

## 修改记录

2026-11-12：`TaskStatusEvent` 新增宿主只读来源字段 `origin_thread_id?`（serde/TS optional 一致）。PM 与既有视频后台终态经 Rust 私有入口完成待办回填、精确线程投递后才广播公开展示事件；公开事件不再驱动 Rust 汇报或 TodoStore。无来源/原线程关闭不猜替代线程；不新增 IPC 命令或授权，TaskBriefing 不增加可写来源字段。

2026-11-11：`cua_emergency_status` 扩展为 `{available, reason, enabled, targets: [{goalId, app}]}` 只读快照；后端显式拒绝 settings / agent-space 之外的窗口，Agent Space capability 新增读取权限。`available` 必须有实际注册热键，缺服务不能冒充可用；targets 是登记计划，不代表动作正在执行，app 仅为进程名。Rust 与前端统一登记 `cua://hotkey-status`，补齐 emergency 消费者并移除旧事件豁免；查询失败/监听失败可见，急停事件仅表示请求到达。

| 日期 | 变更 |
|------|------|
| 2026-12-15 | **show_float 多窗事件定向与握手入参**：`float://show` 由广播 `emit` 改为 `emit_to(slot_label, …)`（0 号 `float-overlay`，i>=1 `float-overlay-i`，互不串窗）；独立命令 `get_pending_float` 签名注入 `window: WebviewWindow<R>` 以槽位 label 独立握手（前端 invoke 无参线格式不变）；`capabilities/float-overlay.json` 的 `windows` 扩为 `["float-overlay", "float-overlay-*"]`（动态池授权）。 |
| 2026-12-15 | **新增 `FrontendCmd::ImageAdmitBytes{dataBase64}`**（wire `imageAdmitBytes`，路由 `rpc/media.rs`，base64 解码 ≤20MB → `image_store::admit`，返回与 `ImageAdmit` 相同引用事实）；ACL：`ImageAdmitBytes` 与 `ImageAdmit`/`AttachmentsCopy`/`ImageRefPath` 同臂，放行 hub / chat-room / deskpet（适配 hub 快捷输入与聊天室粘贴）。 |
| 2026-12-14 | **Step 4：新增事件 `yeli://window-control`**（`EVENT_YELI_WINDOW_CONTROL`，Rust → hub；载荷 `{target, action, position, x, y}`）：`yeli_window` 工具在目标窗口未创建时请求 hub 建窗/聚焦（action=open/focus），直接操作后发 action=refresh 刷新 `useWindowManager` 可见态；前端 `useAuxWindows` 监听，类型 `YeliWindowControlPayload`。 |
| 2026-12-14 | **Step 3：`FrontendCmd::PushConsoleLog`**（`{level, source, message}`，路由 `rpc/system.rs` → `yeli_core::ai_chat::tools::read_console::push_log`，ACL 放行 7 个业务窗口），前端仅本地 error/warning 经 `src/api/console.ts` 上报；`ipc_error_log::log_dispatch_failure` 广播改为携带脱敏后的 `dispatch_summary`（真实原因），删除 `public_summary` 空壳。 |
| 2026-12-10 | **P2 桌宠点击穿透死锁修复**：新增 `deskpet://click-through`（`EVENT_DESKPET_CLICK_THROUGH`，Rust → deskpet，载荷 `{clickThrough, x, y}`，x/y 为窗口内物理像素）。`SetClickThrough{enabled:true}` 后 Rust（`src-tauri/src/rpc/click_through.rs`）每 ~90ms 比对 `cursor_position` 与 `outer_position/outer_size`：光标从窗外进入 ⇒ `set_ignore_cursor_events(false)`、停轮询、发 clickThrough=false；开启时光标已在窗内 ⇒ 不恢复（避免「恢复 ↔ 再开」震荡），改发 clickThrough=true + 坐标由前端命中测试；隐藏 / 最小化 / 销毁 / 被新设置取代即停。命令集与 ACL 不变。 |
| 2026-12-10 | **P1 交互闭环**：① `FrontendCmd::RunningWorkSummary`（ACL 仅 settings，路由 `rpc/orchestrator.rs`，计数实现 `session_loop/commands.rs::active_goal_count`），见「多 Agent 委托升级新增契约」表；② 新增前端内部总线 `deskpet://chat-reply`（`EVENT_DESKPET_CHAT_REPLY`，Rust 不 emit，登记只为两侧拼写对账），载荷 `{relayId, phase: streaming\|done\|error\|cancelled, text}`；`deskpet://chat-message` 载荷由裸字符串改为 `{relayId, text}`（不保留旧形状）。 |
| 2026-12-10 | **`tool://confirm-required` 载荷增 `timeoutSecs`（P0-B）**：`ToolConfirmRequiredPayload.timeout_secs`（必填，秒）为 Rust 本次等待应答的真实上限：二值确认门 / 越界访问 / 子代理权限 30，ask 表单态 600，ts-rs 绑定重新导出。前端两个弹窗按 `toolCallId` 排队、按 `tool://confirm-resolved` 精确出队。事件名与命令无增减。 |
| 2026-12-10 | **P0-A 失败任务可达可读**：`FrontendCmd` 新增 `OpenTaskView{taskId, view?}`（ACL 仅 hub）与 `GetPendingTaskView`（ACL 仅 agent-space），路由 `rpc/orchestrator.rs`，实现在 `ai_chat/tools/task_view.rs`（与 LLM `task` view action 共用）。`DelegationSessionRecord` 增 `errors`（始终序列化）、`diagnostic?`、`failure_stage?`，ts-rs 绑定重新导出；`orchestrator://task-session` 载荷随之带上终态归因，派发前失败也会广播一次。事件名数量不变。 |
| 2026-12-07 | **阶段四：IM 网关整体下沉 Rust，IM 控制面改强类型 RPC，删除前端 IM 运行时与孤儿 IPC 链**。① `FrontendCmd` 新增 `ImStart/ImStop/ImRestart/ImRequestStatus/ImLogin/ImLoginPoll/ImLoginInput/ImLoginCancel/ImPairingConfirm`（ACL 仅 settings，`rpc/im.rs`）；② 删除 9 个前端→Rust 控制事件常量与 `EVENT_IM_SEND_REQUEST`；③ 删除 `ws_connect/ws_send/ws_close`、`push_im_message`、`im_send_result` 三组 Tauri 命令（及 `WsManager` / `ImSendWaiters` / `@tauri-apps/plugin-http` / `http:default`），`im::ws::validate_ws_url` 门禁与唯一出站入口 `connect_validated` 保留；④ **审计第一批**：移除 `ImGetChannelSecrets`（IM 密钥回传面，连同 ACL 规则、前端 `imGetChannelSecrets`/`getImChannelSecrets`、ts-rs 绑定），反序列化拒绝旧线格式有测试锁住；⑤ `im://login-prompt` 的 `promptUrl` 改为二维码内容串（Rust 不渲染图片）。 |
| 2026-11-05 | **新增 `sticker://chat` + `im://send-request` 载荷扩展（批 289，账本 §7.304）**：① `sticker://chat`（`EVENT_STICKER_CHAT`，events.rs）——`send_sticker` chat 通道的结构化注入：表情行已由 Rust 落库（`persist_sticker_message`），payload 手拼 JSON `{sessionId, entryId(number\|null), label, url, userAdded}`（镜像 `StickerChatPayload`@types/events.ts），接收方仅 ChatView（按 sessionId 匹配追加独立表情气泡；entryId=null 表示落库失败仍显内存条目）。② `ImSendRequestPayload` 增可选 `media: ImMediaPayload{fileName, dataBase64}`（ts-rs 导出，im_send 纯文本恒 None）——`send_sticker` im 通道（仅 QQ）的图片字节直传，IMLifecycle 透传 `OutboundIMMessage.media`，QQ 适配器走 files 上传 → msg_type=7；非 QQ 渠道带 media 回执明确失败。事件名计数口径不变（`grep -c "pub const EVENT" events.rs`：76 → **77**）。 |
| 2026-11-02 | **新增三条 `im://pairing-*` 前端内部总线（IM 接入安全加固，Rust 不 emit，登记同 `im://login*` 九条先例）**：`pairing-pending`（router → settings，payload `{channel, externalUserId, expiresAt}`，配对挑战发起，设置页「主人配对」卡片据此出现）、`pairing-confirm`（settings → lifecycle，payload `{channel, code}`，本机提交配对码）、`pairing-result`（lifecycle → settings，payload `{channel, ok, externalUserId, error}`）。**单用户口径（设计前提）**：配对码只用于确认"正在发消息的这个 IM 身份是主人本人"并绑定到渠道 owner 位，**不产生任何新用户**；owner 绑定之外的消息一律静默丢弃（委托旁路 `im.delegationViaIm` 同批移除）。常量 `events.rs` 76 → 79，前端 EVENT 表同步镜像，`event-contract` 门禁绿。 |
| 2026-10-23 | **减法重构：四组零生产者/零消费者事件成对删除（批 265）**。① `settings://open-tab` 整链退役（`broadcastSettingsTab` 全仓 0 生产调用）：删 `src/core/settingsDeepLink.ts` 与单测、`SettingsView` 的 import/订阅、两端常量；② `wechat://login\|poll\|login-cancel\|qrcode\|poll-result\|login-fail` 为 IM 渠道重构残留，Rust 无 emit、前端无 listen，删常量与 `event-contract` GAPS 六行；③ `deskpet://chat-response`（仅 `DeskPetView` 气泡监听、无生产者）与 ④ `im://chat-incoming`（仅 `HubView` addLog、无生产者）连监听块、两端常量、挂载链测试同步删除。`events.rs` 常量 85 → 76，前端 EVENT 77 条，GAPS 13 → 7，契约快照下限 73 仍成立。⚠️ 删除前提是「两侧都查过」：`plugin://log` / `system://dpi-changed` / `live2d://model-loaded` / `audio://stop` 均未动。 |
| 2026-10-23 | **事件集减一：`yeli://visibility-changed` 连同 payload 整块删除（批 263 刀一，承接批 262 刀三）**。删除面五处：`yeli-core/events.rs` 的 `EVENT_WINDOW_VISIBILITY_CHANGED` 常量与 `WindowVisibilityPayload` 结构体（含 `#[ts(export)]`）、`src-tauri/src/lib.rs` 的两处 `emit`（hub `CloseRequested`→`prevent_close`+`hide()` 后发 `visible:false`；托盘 `show`→`show()`+`set_focus()` 后发 `visible:true`）与 import、`src/types/events.ts` 的镜像常量与接口、`src-tauri/bindings/WindowVisibilityPayload.ts` 生成物。**为什么删**：批 262 刀一让 hub 挂钟与可见性解耦、刀三删掉 `HubView.isWindowHidden` 整条链（该事件**全仓唯一消费者**）⇒ 这两个 `emit` 成了**零消费者广播**；留着它等于留一个"看起来还活着"的假接口，下一个人会照着它再写一个消费者，把"零消费者"这个删除前提永久作废（批 263 刀一因此在 `lib.rs` 两处 emit 上方留过一行注释锚，删 emit 时一并移走）。**验证**：`cargo check -p yeli` **Finished 49.22s**（`src-tauri/` 下跑，仓库根没有 Cargo.toml）；`vue-tsc` exit 0；全量 Vitest **129 文件 / 1162 例**；门禁 **242 例 / 238 过 / 4 红**（那 4 条既有红，零新增）；`file-size` 按棘轮把 `lib.rs` 基线 `1401 → 1391`。回归 `tests/unit/events.visibilityBroadcast.test.ts` **5 例**（先红 4 红/1 绿：四条"必须已消失" + 一条**反过度删除**抽查 `EVENT_APP_SHUTDOWN` / `EVENT_AUDIO_STOP` / `EVENT_TOOL_CONFIRM_REQUIRED` 仍在）。⚠️ 本批在测试工具上连踩三坑：① `existsSync` 路径上溯层数写错（`tests/unit/x.ts` 只需两级，三级会指到仓库父目录 ⇒ "生成物已删"假绿）；② 用"块注释开符 + 非贪婪 + 闭符"的多行正则剥注释，把 Rust 文件整段代码吞掉（`EVENT_APP_SHUTDOWN` 假红）⇒ 改按行过滤；③ **注释里写出了块注释闭符**，把自己的 JSDoc 提前闭合，整个测试文件解析失败。 |
| 2026-10-22 | **命令集与事件集本批零变化，变的是「一次订阅注册失败该作废多大范围」（批 256）**。`listen()` / `subscribeToTaskStatus()` 返回的是 **`Promise<UnlistenFn>`（注册中的 Promise），不是 unlisten 本身**，它会拒绝：事件 ACL 被该窗拒、event 插件未就绪、窗口正在销毁而 Rust 侧发射器还没建好。批 255 定了「排在前面的**读**挂 ⇒ 订阅链整条没命」，本批补上镜像的一半：**订阅自己挂**。`useAgentSpace.onMounted` 里六处 `listeners.track(await listen(…))` ⇒ 拒绝抛进挂载链的直线控制流，该点之后的委托进度订阅、Git 历史监听、`todo://changed`、两个 `goal://*` 监听、todo 快照与活跃委托回填一行都不执行，而登记器那句 `'[useTauriEvents] 事件监听注册失败:'` 的留痕**永远不会出现**（失败被 `await` 提前抢走了）。⚠️ 口径：`createUnlistenRegistry().track()`（`src/composables/useTauriEvents.ts:42-52`）本来就收未 resolve 的注册，**调用点不许 `await`、也不许自己 `.catch`**；注册失败的作废范围是**那一订阅**，不是这次挂载，留痕只有登记器一处。⇒ 事件监听的「已注册」从此不能靠 `await` 完成推断：链继续跑不等于每一路都订阅上了，排查「某个事件在 Agent 空间不再刷新」要先看日志有没有那句 warn。这条与批 252（`config://changed` 的 emit 早于 RPC 响应）互为对照：那批讲**服务端两路回调的先后**，这批讲**客户端一路注册的失败半径**。在册：同形状 `track(await …)` 全仓还剩 48 处 / 14 个文件，逐窗搬（HubView 15 处为第二百五十七批）。回归 `useAgentSpace.mountChain` 6 例 + 源码锚 `awaitFedTrack()`；全量 Vitest 120 文件 / 1095 例；事件契约锚 `event-contract` 绿（本批未增删事件名）。 |
| 2026-10-22 | **一次订阅注册失败该作废多大范围 —— 批 256 的口径搬到 hub（批 257）**。批 256 立的口径（**订阅注册失败由登记器负责，调用点不许 await、也不许自己 `.catch`**）在 `src/views/HubView.vue` 上后果更宽：那条链 15 处 `track(` 裹 17 个 awaited 注册，链尾挂着 `initSessionListener()`，链外层 catch 还会 `reportStartupStage('failed')` ⇒ 一路 ACL 被拒同时改掉**启动阶段**与**其后全部事件入口**（shell 四路、IM 入站、模型加载上报、桌宠消息从此都没人收）。改后各事件订阅的成败只影响那一路：`config://changed`（`:245`、`:373`）、`window://visibility-changed`（`:318`）、`tauri://minimized` / `unminimized`（`:321`/`:322`）、`input://mouse-move-toggle`（`:343`）、`live2d://request-current-motions`（`:350`）、`shell://stdout`/`stderr`/`error`/`close`（`:450`/`:453`/`:456`/`:459`）、`im://chat-incoming`（`:464`）、`live2d://model-load-error`/`model-loaded`（`:469`/`:478`）、`deskpet://chat-message`（`:525`）+ DPI（`:332`）+ 委托状态（`:411`）。⚠️ **两条非 `listen()` 入口（DPI、委托订阅）单独有用例**：只看 `listen()` 的失败注入测不到它们，退回 await 只红在源码锚上。链上 `config://changed` 订了两回（`:245` 处理 `perception.screen.enabled`、`:373` 走配置热更）⇒ **本批不合并**：两路 handler 处理的 key 不同，去重是改语义不是改形状。⚠️ 事件名与 payload 契约一字未动，`event-contract` 门禁全绿。见 [09](09-前端架构.md) 的批 257 行。 |
| 2026-10-22 | **事件集与命令集本批零变化；变的是聊天室这扇窗「一次注册失败作废多大范围」，以及一句排查含义落地到第三窗（批 258）**。批 256 立口径、批 257 搬到 hub，本批搬到 `src/views/ChatView.vue`：`onMounted`（`:326-418`）里六处 `listeners.track(await listen(…))` 去掉 `await` ⇒ `config://changed`（`:339`）、`im://message`（`:354`）、`im://status-changed`（`:376`）、`agent://context-compacted`（`:381`）、`media://generated`（`:390`）、`media://task-progress`（`:395`）各只作废自己那一路。⚠️ **对本页口径最关键的一条**：聊天室链尾挂着 `void seedMediaTasks()`（`:399`）—— 媒体任务的**进度事件不补发**，重开窗口时若没做这一步台账补拉，进行中的那张卡**永远不会出现**（不是慢，是永久缺）。所以「订阅注册失败不许带走链尾」在聊天室不是抽象的半径问题，而是**一条具体的数据可见性**：注册失败 ⇒ 进度订阅没上 ⇒ 补拉也没跑 ⇒ 两半一起没。改后这两半解耦：任一路 ACL 被拒只少那一路监听，补拉与 `chat.searchJump`（`:401-414`）照跑。⚠️ **排查含义（现覆盖三窗）**：「链跑完了」不等于「每一路都订阅上了」—— 聊天室里 IM 不再插会话、上下文压缩提示不出现、媒体卡永远不见、搜索跳转失效，屏幕上都可以**一句解释都没有**（外层只剩 `console.error('[ChatView] onMounted init failed:')` `:416`），先看日志有没有那句 `'[useTauriEvents] 事件监听注册失败:'`。⚠️ 事件名、payload 契约与发起顺序一字未动，`event-contract` 门禁全绿；`config://changed` 的 `key:"*" ⇒ 立即 reload` 语义不动（批 252 在册，本批因此**刻意不用它演半径**）。在册改按锚口径：同形状登记器家族剩 **28 处 / 12 个文件**（DeskPetView 6、ImSettings 6、SettingsView 3、TerminalPanel 2、useAgentProgress/useAnima/useConsole 各 2、其余五个各 1），另一族 **24 处 / 11 个文件**没有登记器（`core/im/IMLifecycle.ts` 11 为最大头，⚠️ 它的 await 是启停状态机，不许顺手搬）。见 [09](09-前端架构.md) 的批 258 行。 |
| 2026-10-22 | **事件集与命令集本批零变化；变的是桌宠窗「一次注册失败作废多大范围」，外加一条 ACL 旧账被翻出来（批 259）**。批 256 立的口径搬到第四窗 `DeskPetView.vue`（六处）⇒ `live2d://model-loaded` / `tauri://minimized` / `tauri://unminimized` / `deskpet://chat-response` / DPI 这五路注册的成败从此互不牵连，也不再牵连链上的 `initEngine()`。⚠️ 排查含义从三窗扩到四窗：桌宠「一片透明 + 点不动」现在有三种因 —— 模型没加载（`modelState`）、订阅注册失败（登记器那句 `事件监听注册失败` warn；批 259 之前那处 await 连这句都发不出来）、以及下面这条 ACL 被拒。⚠️ **本批那条「在册」写反了，批 260 就地更正**：批 259 断言「`deskpet.json` 从未放行 ⇒ 那句已补是未落库的账」「⑥ 挂在宿主窗 = 盲区」——两句都不成立。按 tauri 2.10.3 源码定案：`webview/mod.rs:1778-1783` 用 `message.webview.window_ref().label()` 组成上下文，交 `ipc/authority.rs:454-461` 的 `cmd.windows.iter().any(\|w\| w.matches(window))` ⇒ capability 的 `windows` 匹配的是**发起 invoke 的那扇窗**；`window/plugin.rs:39-47` 里被操作的目标窗 `label` 只是 `manager().get_window(&l)` 查表，**不参与鉴权** ⇒ `useDeskPet.ts:79` 要的就是**宿主 hub 窗**的放行（批 243 确实加在 `hub.json`），⑥ 把要求挂在宿主窗**位置是对的**；错的是四处诊断句把「目标窗 = deskpet」当成了鉴权对象。⚠️ 真正剩下的两条：① 这几笔 capability 改动**至今未提交**（hub 的 `allow-set-position`/`allow-anima-recall`、deskpet 的三条 RPC、chat-room 的两条）⇒ 新克隆构建即运行时被拒；② capability 属**编译期**产物 ⇒ 当天 27 条 `not allowed` 全部早于 03:49:49 的重建（`hub.json` 改在 03:45:46），门禁读工作树、跑的是旧 exe，判据链见 [13](13-安全模型.md) 批 260 行。 |
| 2026-10-22 | **`orchestrator://task-status-changed` 的消费侧语义：一次事件 = 一次 task 表整读，前端必须自己排序（批 255）**。命令集与事件集本批零变化，变的是 Agent 空间怎么接它。`useAgentSpace.onMounted` 的订阅对 `completed` / `failed` / `timeout` / `cancelled` / `open` / `retrying` 六个状态各调一次 `reloadTaskTree()`（`running`/`progress` 等中间态刻意跳过），且**全部 fire-and-forget** ⇒ 事件本身不带任务树数据、也不给序号，前端拿到的是「N 次并发整表读 + 谁先回来谁上屏」。批 255 给这条链定了两条口径：① **代次守卫**（`taskTreeGen`）—— 只有**最后一次发起**的响应能写 `taskTree`，被取代的迟到响应既不覆盖状态也不留失败日志；② 该读**永不 reject**（自带 catch、失败保留上一棵树）—— 因为它排在 `onMounted` 所有订阅之前，抛出会让委托订阅、Git 历史监听、todo 快照与目标监听整条链一起没命（屏幕上就是「永远空着的 Agent 空间 + 零解释」）。⚠️ 与批 252 那条互为镜像：那次是**服务端在 RPC 响应之前先 emit**，这次是**同一事件的多次响应在客户端反序落地** —— 两边都不是「前端无权排序」能豁免的，消费者要么带代次、要么带去抖。委托任务树面板 `v-if="taskTree.length > 0"`（`AgentSpaceView.vue:618`）⇒ task 表为空时整段不渲染。 |
| 2026-10-22 | **命令集与事件集本批零变化，变的是「`Err` 到不了屏幕」这半截（批 254）**。`todo_edit`（十种 `op` 里的 `add`/`remove`/`update`/`clear_completed`/`plan_clear`）、`goal_confirm_steps`、`goal_pause`/`goal_resume`/`goal_cancel`、委托 `cancel` 这些**用户按了按钮才发**的命令，原先失败只落 `console.error` ⇒ 后端 `AppError::to_payload()` 辛苦做的中文摘要在最后一环被销毁。现在统一走 `src/core/errors.ts:27` 的 `getErrorMessage()`（`ErrorPayload` 取 `message`，`retryable === true` 追加「（可重试）」）再上屏。⚠️ 口径边界：**读类命令（`get_todo_state`、任务树、Git 历史）失败仍然静默降级**（R6.2.3）—— 本批只收「用户主动发起的写」这一类，别把读侧也接进弹窗。另更正本页 §错误载荷 那句「`retryable` 前端没有任何读者」（第一百一十八批起就过时了）。 |
| 2026-10-22 | **`config://changed` 的 emit 早于 RPC 响应返回 —— 记进事件语义（批 252）**。`ConfigManager::commit()` 的成功路径是「锁内落盘 → 解锁 → `emit(EVENT_CONFIG_CHANGED, {key})` → `Ok(())`」（`src-tauri/crates/yeli-core/src/config.rs:350-363`），`clear_all()` 即 `commit("*")`（`:698`）⇒ 调用方**先收到事件、后收到自己的响应**，两路回调的先后由 webview 消息队列决定、前端无权排序。因此「收到 `*` 就立刻 `location.reload()`」的站点必须自问：这次广播是不是我自己引发的、我 `await` 之后还有没有第二步。设置窗已有守卫：入口 `src/main.ts:23` 走 `src/core/clearAllInFlight.reloadOrDefer()`（在飞时延后 + 记「欠一次刷新」，由流程收尾补）。仍为立即刷新的三处：`HubView.vue:374`、`ChatView.vue:340`、`composables/useChatConfig.ts:150`（各自 `await` 之后无第二步 ⇒ 当前无害，同形若落到有后续动作的流程上会复刻缺陷）；`composables/useStarMap.ts:1495` 收到 `theme`/`*` 是重算 token + 重绘，不拆窗。失败侧不变：`commit()` 失败**不 emit**，只 `emit_log("error", …)` 并返回 `Err`；但反过来不成立 —— 「广播已发生、RPC 随后失败」是真实形状（`clear_all()` 成功后，`app_data_dir()` 解析或 `spawn_blocking` join 仍可失败），所以前端既不能把「收到过 `*`」当成「整个 RPC 成功」，也不能当成「不用刷新了」（批 252 的用例 ⑬ 钉的就是后半句）。 |
| 2026-10-22 | **ipc-surface 增 ⑥a/⑥b：capability 的窗口维度（批 243）**。既有五张表只保证「命令存在且至少被某扇窗放行」，但真机连续报出 deskpet 的 `set_position`/`turn_poll` 与 chat-room 的 `anima_recall` 被拒——并集绿、该窗红。新断言用 `parseWindowViewMap`（App.vue 的 `windowLabel === WINDOW_LABELS.x` + `loadView` 映射 + windowLabels.ts 表）把窗口映射到视图文件，再按 composable 导入者判权限；夹具覆盖未知 label key 与缺 `loadView` 必须响亮失败。ipc-surface 13/13。 |
| 2026-10-14 | 新增事件 `anima://posture`（`EVENT_ANIMA_POSTURE`，`events.rs`；`PosturePayload` ts-rs 导出 + `export_bindings.rs` 登记 + `src/types/events.ts` `ANIMA_POSTURE` 镜像；复用 `<world>` 数据）。`agent://body-act` 增加第二种载荷形态 `ParamActPayload{kind:"parameter", id, value, durationMs}`（live2d_act parameter 动作；`BodyActPayload` 字段不变）。|
| 2026-10-14 | 新增事件 `agent://body-act`（`EVENT_BODY_ACT`，`events.rs`；payload `{kind: motion\|expression\|emotion\|speak, group?, index?, name?, emotion?, text?}`，None 不下发；发送方 `live2d_act`/`speak` 工具与关怀多通道 Act/Tts，接收方 `useBodyAct.ts`，无需新增 capabilities）。`float://show` payload 增可选 `image`（仅 `send_sticker`）。事件名计数口径 `grep -c "pub const EVENT" events.rs`：HEAD 实测 85 → 本次 **86**（上一行的 71 在 HEAD 已过期，本批不重算全表）。 |
| 2026-09-24 | 事件名计数 70 → **71**（口径写明为 `grep -c "pub const EVENT" events.rs`）；补上此前**完全缺失**的 `a2a://` 分组行，其 `status-changed` payload 新增 `bind` / `listensOn` / `tokenSet` 三字段（`tokenSet` 仅布尔，绝不含令牌值）；命令表 A2A 行扩为 6 个命令（新增 `a2a_set_token` / `a2a_set_bind` / `a2a_set_max_calls`），并标注令牌"只写不可读回"。本文既有的告诫「独立 command 必须同时登记 `capabilities/*.json`，漏登记 = 全窗口静默失效」本轮再次命中：新命令需同时改 `build.rs` 的 `AppManifest::commands()`（kebab-case 权限名由它生成，`permissions/autogenerated/` 已 gitignore 不手写）与 `capabilities/settings.json`（手写）。 |
| 2026-09-25 | 补上此前**完全缺失**的 `media://` 分组行（`generated` + `task-progress`，两条都是**手抄镜像**、不走 codegen，见下）。视频任务运行时接上会话窗口后新增两条 `FrontendCmd`：`mediaListTasks`（冷启动补账——进度事件不补发）与 `mediaCancelTask`（幂等，已终态回 `cancelled:false`）；两者走 `rpc_handler` 单一命令，**无需改 capabilities**（ACL 才是它们的门，见 [13](13-安全模型.md)），只开 `chat-room`。`media/video.rs::emit_progress` 的 payload 补 `capability`/`model` 两字段：事件先于任何一次 RPC 拉取到达，只给 taskId 的话卡片只能现编标题。**告警照旧成立且更值得记一笔**：`events.rs` 的 71 个常量与 `src/types/events.ts` 的条目是两套手工清单，`media://` 两条干脆没有 `events.rs` 常量（Rust 侧写字面量）——`drift_guard.rs` 不覆盖事件名，所以"前端监听一个永不发出的名字"目前没有任何自动化能发现（详见 `docs/review/2026-09-25/architecture-review.md` R3）。 |
| 2026-09-25 | **新增事件名契约锚 `scripts/event-contract.test.mjs`**（评审 R3 / 处置批次 4；`npm run test:db` 已包含 ⇒ CI 会跑）。它做的正是上一轮承认没做完的那件事：**逐条分类**，而不是"看着没接线就当死代码"。已把 `media://generated`、`media://task-progress` 补进 `events.rs`（此前只在 Rust 侧写裸字面量、前端手抄 ⇒ 注册表被绕开，常量 71→**73**）。本轮实测出的三类偏差**逐条带理由**登记在该文件的 `GAPS` 表，新增偏差没登记理由即判红：① `wechat://` 六个是 IM 渠道重构 `fd3970c` 后的**残留注册**（前端已改用通用 `im://login*` 一族），不是"发了没人听"；② `git-history://changed` / `evolution://changed` / `float://show` 确实在用，但**两侧都绕开注册表**（常量住在 `git_history.rs:14` / `skill_evolution.rs:28` / `float_window.rs:24`，前端 `listen` 写裸字面量）——把常量并回 `events.rs` 是独立一步；③ `app://open-settings` / `app://toggle-mute` / `app://toggle-always-on-top` / `stats://update` 自 Initial commit 起两侧零引用且无删除记录，**未判死**（本项目有过"零调用者其实是没落完的规格"的教训）；`live2d://model-loaded` 标 ⚠️ 未核实、留红等人判定。`audio://stop` 无监听是设计使然（关机序列时窗口已销毁），与评审 §7.1 一致。锚自身已做变异自证：把 `EVENT_MEDIA_GENERATED` 的值改一个字符，即刻报「Rust 有而前端 EVENT 表没有：media://generated-TYPO」。 |
| 2026-09-25 | **事件名计数 76 → 85：`im://login*` 九条前端内部总线名登记进 `events.rs`，`GAPS` 豁免从 22 条降到 13 条。** 这九条 Rust 一条都不发出，登记它们只有一个理由：**这张表是全应用事件名的唯一清单**，前端 `EVENT` 表按它镜像；留在豁免名单里，两侧拼写就对不上账（豁免名单不会随代码变红）。先例经核实存在且同类：`session://changed`、`console://clear-logs` 都是"Rust 声明、前端发出"。并入前逐条查过 emit/listen（九条都有，见 `IMLifecycle.ts:164-192` 与设置页），不会造出"注册了没人发"的新债；`events.rs` 那组顶部写明**别当死代码删**，删一行会被「前端 EVENT 表有而 Rust 没注册」判红。<br>⚠️ **顺手查出契约锚自己的三个采集洞**（详见评审 §7.14）：`walk()` 在 Windows 上返回 `src\a\b.ts` 而下游按 `'src/'` 前缀筛 ⇒ **前端 224 个文件一个都没进过账**；标识符拆分只认 `::` ⇒ `emit(EVENT.IM_LOGIN,…)` 全体隐身；字面量正则只认双引号 ⇒ TS 单引号裸字面量采不到。三条都是"按总数设下限"式自检抓不到的**整类缺席**，已各配正例（计数自检 + 不吃仓库数据的夹具 `emitSitesFromSources`），三条突变逐个注入实测会红。修完后九条断言全绿，且 `app://open-settings` / `app://toggle-mute` / `app://toggle-always-on-top` / `stats://update` 的"两侧零引用"结论**依然成立**（这次是前端全量参与扫描后得出的，另经 grep 与判据重跑两条独立复核）。 |
| 2026-09-25 | **事件名计数 73 → 76：三个模块局部常量搬回 `events.rs`，批次 4 欠的债销掉。** `EVENT_GIT_HISTORY_CHANGED` / `EVENT_EVOLUTION_CHANGED` / `EVENT_FLOAT_SHOW` 此前住在 `git_history.rs` / `skill_evolution.rs` / `ai_chat/tools/float_window.rs`，功能正常但注册表不是唯一来源（前端要镜像一个名字，得先全仓搜才知道它存在）。前端两处裸字面量 `listen` 改引 `EVENT` 表（`useAgentSpace.ts` 早有 import；`useEvolution.ts` 补 import），`events.ts` 补 `GIT_HISTORY_CHANGED` / `EVOLUTION_CHANGED` 两条镜像（`FLOAT_SHOW` 早有），`event-contract.test.mjs` 的 `GAPS` 三条登记随之删除并在表头写明"别再补回来"——留着空壳也没用，「登记的必须仍然成立」那条自检会自己判红。<br>⚠️ **连带发现（比这步本身更值得记）：锚有一个采集盲区。** 改完跑自检只报了 3 条里的 2 条：`frontendRegistry()` 的域字符类写成 `[a-z0-9_]+`，不接受连字符，而 `git-history://changed` 是全仓唯一的连字符域 ⇒ 它的 `rustOnly` 登记**结构上永远成立**（`fe.has(name)` 恒为 false），是一条还得清的债；**前端方向的另外两条判定同样看不见它**（「前端 EVENT 表引用的名字都在 Rust 注册表里」遍历的是 `fe.keys()`，`frontendUsage()` 数"谁在用"也从 `fe` 出发）。此前零暴露，因为老数据里从没有连字符域被前端镜像过（实测：老 `events.ts` 宽/窄两种正则同为 78 条，新文件宽的 80 / 窄的 79，差的正是 `git-history://changed`）。已改 `[a-z0-9_-]+`，并加自检「域里带连字符的事件名不得被漏采」（突变自证：字符类改回去即红，消息直接点名该怎么改）。教训与 `docs/review/2026-09-25/architecture-review.md` §7.10 成对：**锚的输入集合本身也要有正例锁——按总数设下限抓不到"某一类整体缺席"**。 |
| 2026-09-26 | **普查四张表 + 新锚 `scripts/ipc-surface.test.mjs`（10 条）+ `acl.rs` 新增变体完整性测试**（评审 §7.29，批次 22）。实测基线：`#[tauri::command]` 定义 **80**、`generate_handler!` 注册 **69**、`build.rs` 白名单 **69**、capability 裸 `allow-*` **69**、前端 `invoke` 字面量 **66**。两个"看着像漏洞"的假设被测量否掉：① 那 **11 个带命令属性却没注册**的函数（`orchestrator_*` 5、writer 协调 4、`run_project_command`/`run_simple_command`）**不是重复 IPC 面** —— 它们不在注册表、不在白名单、任何 capability 都没放行，直接 invoke 这条路不存在，功能只经 `rpc_handler` 进去由 ACL 管（`docs/QUALITY_AUDIT_20260810.md:111` 早就这么写的）；② ACL 测试**不是**只查放行方向（已有逐项等值 + 变体×7窗口穷举拒绝）。但③被突变证实：**给 `FrontendCmd` 加一个 `allowed_windows` 里对 7 窗口全放行的新变体、`matrix()` 不写 ⇒ 7 条 ACL 测试全绿** ⇒ 新增 `test_matrix_covers_every_frontend_cmd_variant`，权威变体清单向 serde 的反序列化器错误文案要（`unknown variant …, expected one of …` 就是编译期生成的完整表，实测 66 == 66），解析器另配不吃仓库数据的夹具、文案漂移即 panic（不许返回空表让全称判断凭空成立）。新锚那条"放行但没人用"的判据第一版只看 `invoke('字面量')`，把 `anima_deferred_care_list`/`anima_care_decisions`/`anima_perception_stats` 误判成死面 —— 实际走 `src/api/perception.ts:65/75/85` 的 `invokePerceptionRead('anima_care_decisions', …)`，**命令名是参数不是 invoke 字面量**；放宽成"以任何 snake_case 字符串字面量出现在 `src/` 即算被引用"后登记表清空（69/69 有人认得，0 例外）。 |
| 2026-09-26 | **新锚 `scripts/rpc-wire.test.mjs`（7 条，锚 104→111）：把 `rpc_handler` 的线格式契约变成门禁**（评审 §7.30，批次 23）。实测账：**66 个变体 = 60 个前端发得出 + 4 个 `&[]` 判死 + 2 个登记例外**（`src/**` 里 `type:` 字面量共 175 处，只有 62 处是 rpc 载荷，其余属别的判别式联合 ⇒ 采集器必须按调用点收窄）。两条真实发现都是**待拍板**而非本轮能定：`GetAllMcpTools` 放行三窗口但前端不再调（`CLAUDE.md:175`：工具发现已自驱动）；`SubmitDelegationResult` 放行三窗口、前端零引用、且 `docs/superpowers/plans/2026-08-03-async-delegation.md:16/91` 已断掉唯一 wait 点只留 handler ⇒ 现在是"没人发也没人等"的死面。<br>⚠️ **本批一半的价值在采集器自己的四个洞**：① 把 PascalCase 变体名当 camelCase 标签 ⇒ 175 站点全判未知，而我最初**用 grep 摘要看采集结果**、把计数行滤掉了，差点按"干净"记账（⇒ 采集器输出不许经摘要后当证据）；② 必填比对拿 snake 字段名查 camel key ⇒ 23 处假红（假红比假绿更贵）；③ 载荷形态三种都得认：泛型里带花括号会抓错对象起点、第二实参（降级值）的 key 会串味、`src/api/tts.ts:41` 的 `const cmd = {…}; invokeRpc<void>(cmd)` 会让**整条站点消失**（正因如此 W5 一度报 3 条而不是 2 条）；④ 枚举解析漏"单行结构体变体"，是突变 M-d 才暴露的 ⇒ 加了两表交叉核对（`parseFrontendCmd(rpc.rs)` 与 `parseMatrixVariants(acl.rs)` 双向相等）。另外把字段判据拆成两条测试：原先"多余字段"先抛，掩盖了"删必填"那条注入。 |
| 2026-09-26 | **新锚 `scripts/event-payload.test.mjs`（4 条，`npm run test:db` 116→120）：`emit` 载荷 ↔ 前端手写镜像的字段契约**（评审 §7.32，批次 25）。上一行的 `event-contract` 只管**事件名**，名字对了载荷照样能错。实测账（170 个 `.rs`）：Rust `EVENT_*` **85** / TS `EVENT` 表 **80** / emit 可读线名 **38** / `listen<T>` 站点 **42** = 手写镜像 **14** + codegen 豁免 **25**（23 名）+ 判不了 **3**；**今天字段漂移 0 条**，但抓到两条注释在说假话：`exec_runtime/pty.rs:9` 与 `src/types/events.ts:136` 写 `{ id, exit_code }`，实际 `pty.rs:221` 发的是 `json!({ "id":…, "exitCode":… })` —— **代码对、注释错**，而照注释去"修"代码就会把前端读空（两侧都是字符串，`cargo`/`vue-tsc` 都不看）。已改注释并各补一行线格式出处。<br>⚠️ **判据设计的两条硬规矩（都是突变喂出来的，不是想到的）**：① **豁免必须有出处且按文件追**——第一版拿全局 `@bindings` 名字表当豁免依据，注入 M2（改 `src/api/anima.ts:7` 的 import）后**照样绿**，因为 `src/types/events.ts:6` 还引着同名类型 ⇒ "这一处的豁免"由"别处的 import"担保；改成追本文件的 import/再导出链（含 `X as Y`、`export type { X } from '…'`）后 M2/M2b/M5 各红各的，且红消息点名**使用点文件**。② **读不出字段 ≠ 发了空载荷**——`agent://stream` 的 emit 写的是枚举变体 `YeliStreamEvent::Finish {…}`，按同名 struct 查到 `fields=[]`；承认它判据就变成"镜像里任何字段都算多余"。现约定：零字段不产出记录 ⇒ 该事件落进 `UNJUDGED` 登记（`#[serde(flatten)]` + 17 支内部标签联合，两侧"顶层字段集合"都不是良定义）。<br>另有两处同族老洞再次登场：文档注释里的示例 `listen<SomePayload>(EVENT.FOO…)`（`useTauriEvents.ts:65`）被采成真站点（§7.29 的 `// generate_handler![fake]` 换了个解析器再犯 ⇒ **剥注释是采集器的默认动作**），以及 `json!` 嵌套对象的 key 被当顶层（`media://generated` 一次性假红 7 条）。四条豁免/登记通道（前端自 emit 2 条带行号、经变量 0 条、Rust 不发出 0 条、判不了 1 条）都配**反向断言**"现在能直接判定 ⇒ 该删"——本轮又是它逼我删掉四条凭猜的登记。 |
| 2026-09-26 | **响应侧普查 + W6（`rpc-wire` 第 8 条，锚 120→121）+ `command_result` 的 Rust 契约测试**（评审 §7.33，批次 26）。普查口径（63 个 rpc 站点的 `invokeRpc<T>`）：基元 36 / 内联对象 4 / 具名类型 22 / 其他 1；再核那 22 个具名镜像的 Rust 对应物，**只有 4 个有同名 struct**（`ProviderInfo` / `McpConfig` 在 `config.rs`，`ImConfig` / `ImChannelSecrets` 在 `im/mod.rs`），其余是 `to_value(推断类型)` 或跨 crate 的构造函数（`PtyInfoDto` ↔ `pty.list()` 返回的 `Vec<PtyInfo>`）⇒ **量完决定不建大锚**：静态文本跨 crate 推类型，硬做只会得到一条"要么漏判要么假红"的锚。<br>落地三招：① W6 只判一跳可解析的内联镜像（实测 3 判 + 1 登记，今天 0 处不符；臂采集到 **66** 个，与 66 个变体同数 ⇒ 这条同数本身是地板断言）；② 两跳那条改由**生产者侧**钉住 —— 新增 `command_result_wire_keys_are_exact_and_snake_case`，它钉的是 **snake_case 本身**：`exit_code` 是全仓 IPC 响应里唯一不走 camelCase 的字段，而 `verification.ts:248` 判 `result.exit_code !== 0`，"顺手规范化成 camel"会让它静默变成 `undefined !== 0` ⇒ **恒真**，校验门把成功的构建判成失败（还要 stderr 非空才显形）；③ 边界留名不静默：`named >= 18` 的地板盯着那 22 个"本锚不判"的站点，`RESPONSE_INDIRECT` 配反向断言（现在能直接判了就该删）。<br>⚠️ **采集器第三个同族洞**：TS 类型字面量的条目用 `;` 分隔，按 `,` 切会**静默少采** `mediaType`（`src/api/fs.ts:70` 正是这个形态）—— 靠夹具突变（去掉 `;`→`,` 归一化）同时打红 fixtures 与 W6 才暴露，不是想到的。教训与 §7.30（泛型里带花括号）、§7.32（零字段 struct）成对：**TS 类型语法与 JS 值语法不共用分隔符规则，跨形态复用解析器前必须各留一条夹具正例。** 五处突变（臂 key 改名 / 镜像加幽灵字段 / 登记项改拼错 / 去归一化 / Rust key 改名）各自红在正确的判据上。 |

---

## 多 Agent 委托升级新增契约（2026-11-14）

**新增 RPC 变体**（`FrontendCmd`，ACL 全部 `hub + agent-space`，见 acl.rs 穷举矩阵）：

| 命令 | 入参 | 返回 | 说明 |
|------|------|------|------|
| `orchestratorGetRecord` | `{taskId}` | `DelegationSessionRecord` | 单个委托档案（优先内存态，其次落盘 record.json） |
| `orchestratorListRecords` | `{limit?}` | `DelegationSessionRecord[]` | 全量档案（started_at 倒序，limit ≤500） |
| `orchestratorReadTranscript` | `{taskId, maxBytes?}` | `string`（JSONL） | 实时记录尾部回放（默认 256KB，上限 1MB） |
| `orchestratorOpenNative` | `{taskId}` | `OpenNativeHint` | 推导原生工作界面动作；program/args 由 Rust 白名单拼装，前端不得自拼命令 |
| `openTaskView`（2026-12-10，ACL 仅 hub） | `{taskId, view?}` | `string`（回执说明） | 主窗委托面板定位任务：暂存请求 → show/focus Agent 空间 → 发 `orchestrator://task-view` → 等同 `request_id` 回执（15s）；与 `task` 工具 view action 同一入口 |
| `getPendingTaskView`（2026-12-10，ACL 仅 agent-space） | — | `TaskViewRequest \| null` | 冷启动握手：Agent 空间订阅 task-view 后取走暂存请求（取走即清空，过期丢弃） |
| `runningWorkSummary`（2026-12-10，ACL 仅 settings） | — | `{runningDelegations, activeGoals}` | 「退出夜璃」前的只读计数：`ProcessManager::list_active().len()` + 全线程 `goal_engine.active` 且状态 Active/Running 的目标数（暂停栈不计）；不建线程、不改状态；状态未装配报 `Internal`，绝不回 0 冒充「没有任务」 |

**新增事件**（events.rs ↔ src/types/events.ts 镜像）：

| 事件 | payload | 说明 |
|------|---------|------|
| `orchestrator://task-transcript` | `TaskTranscriptEvent` | 实时记录流：seq/kind(text|tool_call|tool_update|session|system)/text/tool_call_id/title/status/input/output |
| `orchestrator://task-session` | `DelegationSessionRecord` | 档案变化：受理(running)/原生会话绑定/终态 |

**新增 ts-rs 导出**：`DelegationSessionRecord` / `NativeSessionRef` / `OpenNativeHint` / `TaskTranscriptEvent`（export_bindings.rs 已登记，bindings-contract 覆盖）。`AgentDescriptor` 增 `kind`、`install_hint` 两字段。

**安全不变量**：`NativeSessionRef.live_url` 只走内存、不进 `DelegationSessionRecord`（protocol 测试锚定）；`is_safe_native_id` 拒绝 `-` 开头/`..`/非白名单字符；`is_loopback_url` 仅接受本机回环 http(s)。
