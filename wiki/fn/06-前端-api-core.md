# FN-06 · 前端 API 层与 core 纯逻辑层（src/api + src/core）

> 函数级参考：[前端架构](../09-前端架构.md) · [IPC 命令与事件](../10-IPC命令与事件.md)
> `src/api/` 是 IPC 的前端封装层（invoke + listen 的唯一出入口）；`src/core/` 是**宿主无关纯逻辑层**（可单测，经 `IpcBridge`/`IFileSystem` 等接口注入依赖）。

## 黑白主题与启动快照（2026-09-06）

| 日期 | 变更 |
|---|---|
| 2026-10-23 | **`.moc3` 导入期内容校验（批 264 · C-2b）**。现症：`validateModelPackage` 只比对文件名，假 `.moc3`（jpg/文本/空文件/占位符）能通过预检 → 导入报「入库成功」→ hub 加载时运行时 `isValidMoc` 判假抛 `Invalid moc data` → 画布隐藏 +「模型加载失败/重试」且不带原因，重试必然再失败（36 条报错里只有「文件头非 `MOC3`」这一族是本刀覆盖面）。修法两件事：① 把 C-2a 的 `has()` **抽取**成导出的 `resolvePackageRef(entryPath, ref, fileList): string \| null`，返回**真实 zip 条目名**（原始大小写/分隔符；原始形态优先、百分号解码次之、非法 `%` 不猜、同路径先出现者胜），`has()` 退化为 `!== null` —— 视图按同一引用读内容时绝不重写归一化；② 新增纯函数 `isValidMoc3Header(bytes)`：**只比前 4 字节 ASCII `MOC3` + 长度 ≥ 4，不验版本字节**（运行时 `pixi-live2d-display@0.4.0` `cubism4.es.js:5512` `isValidMoc` 同样只比 4 字节，加版本校验＝新增误杀）。覆盖面边界（精确表述）：**导入期拒绝文件头非 `MOC3` 的包；首部为 `MOC3` 但内容损坏/截断的包不在本刀覆盖面内**（那类仍会走到运行时 `Moc.fromArrayBuffer` 失败）。回归 `tests/unit/core/live2dPreflight.test.ts` 34 → **45 例**（`resolvePackageRef` 6 例 + `isValidMoc3Header` 5 例，含「MOC3 + 任意后续字节必须通过」这条**反过度收紧**反向牙与一条 subarray 视图字节牙）。 |
| 2026-10-23 | **`live2dPreflight.validateModelPackage` 的引用比对补「解读百分号编码」（批 263 刀二 · C-2a）**。现症：`has(ref)` 把 **`model3.json` 里的相对 URI** 直接拿去和 **zip 条目名** 比（`lowerSet.has(joinRel(entryDir, ref).toLowerCase())`），而 Cubism 导出时中文/空格文件名会被编码（`角色.moc3` → `%E8%A7%92%E8%89%B2.moc3`、`tex 00.png` → `tex%2000.png`）⇒ **明明有文件也判缺失**：必要文件（`Moc`/`Textures`）→ `ESSENTIAL_MISSING` **整包被拒**，用户看到「压缩包缺少模型必要文件」；非必要文件（`Expressions`/`Motions`）→ 被当成死引用**剥掉**，导入"成功"但表情/动作静默消失。修法：`has()` 两种形态都试（原始 + `decodeURIComponent` 后），任一命中即算存在；**非法 `%` 序列一律只按原样比、不猜**（`try/catch` 返回 false）。刻意**不**把解码结果写回 `settings` —— 编码形态在 URL 里是对的，只有**比对**要解码，写回去会让 webview 拿错 URL 去加载。回归 `tests/unit/core/live2dPreflight.test.ts` 30 → **34 例**（先红 2 红/32 绿：编码必要文件、编码非必要文件；另加一条**反过度放宽**"真缺的仍要报" + 一条既有归一 green guard 覆盖反斜杠/`./`/`../`）。突变：退回只比原始串 ⇒ 杀 2；`has` 恒真 ⇒ 杀 3（含反过度放宽那条）——**归一/解码类修法最容易滑成"永远不报缺失"，所以这条反向牙是必备的**。⚠️ C-2b（`.moc3` 内容校验）**刻意分开**（二进制魔数/版本头，与路径归一两回事），各有独立先红。 |
| 2026-10-22 | 新增 **`src/core/clearAllInFlight.ts`**（38 行，批 252）：设置窗「清除全部数据」在飞标记。三个出口见下方「core 层 → 杂项」。上游两处：`src/main.ts:24` 的 `'*'` 分支改调 `reloadOrDefer()`；`src/views/settings/clearAllActions.ts`（83 → 97 行）用 `beginClearAllInFlight()` / `endClearAllInFlight()` 夹住后端调用、收尾刷新挪进 `finally`，并在后端 reject 分支按「期间压掉过广播没有」决定是否补刷。 |
| 2026-10-22 | **`src/core/SkillManager.ts` 新增 `promoteFileSkill` / `hasLocalTwin`（批 253）**：文件源 → 本地副本的转化从视图私有闭包收进 core，做成**幂等纯函数**（`{ skills, outcome: 'created' \| 'already' }`，命中同名时原数组返回、不改入参）。同名判据单独导出成 `hasLocalTwin`，让**按钮文案**与**转化判据**是同一条规则。上游：`src/views/settings/SkillSettings.vue` 的 `onPromoteFile`（`already` ⇒ toast + **跳过 `persist()`**）。存在理由：旧实现无条件 `push` ⇒ 重复点击落下两条同名 Skill，两条都启用时 `src/core/chatRequest.ts:109` 的 `buildSkillPrompt(smartFilterSkills(...))` 把同一段 SOP **注入两遍**（`smartFilterSkills` 不看名字重复）。回归：`src/core/__tests__/SkillManager.test.ts` 7 → **14 例**；四条突变的读数见 [FN-07](07-前端-composables-views.md) 批 253 行与账本 §7.273。 |
| 2026-09-06 | 新增 core/theme.ts 单一 dark/light 注册与归一化；主入口和 ThemeSettings 使用共享 applyTheme，移除星璃/烛璃 CSS；共享 Token 中性化并提供 on-accent/终端 ANSI 配色。启动快照改为 stage/theme 两个封闭枚举字段。 |

调用关系：`main.initTheme / ThemeSettings.switchTheme / splash.poll → core/theme.applyTheme → root class + data-theme`；`normalizeTheme` 将旧主题/异常值回退 dark，不写回存量配置。`api/startup.getStartupStatus → get_startup_status → StartupSnapshot {stage,theme}`，splash 不获得通用配置 RPC。`yeli-tokens.css → themes/theme.css → 组件` 保留语义状态色和兼容别名，实底强调按钮使用 `--text-on-accent`。详见 [FN-11 主题与外观](11-主题与外观.md) 与 [FN-08 启动前端](08-启动前端.md)。

## api 层 — IPC 封装

启动页窗口操作（2026-09-06）：`splash #close → api/startup.closeSplash → Window.close → 既有关机链`；`#titlebar 左键 → dragSplash → Window.startDragging`，排除关闭按钮及非左键。失败关闭可重试，不扩大 RPC/配置权限。

### rpc.ts — 统一入口与配置降级

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `invokeRpc<T>(cmd, degraded?)` | rpc_handler 统一入口：成功透传（写类同时清除 `configWriteFailed`）；`CONFIG_UNAVAILABLE` 且提供 degraded → 标记降级 + 返回类型安全降级值（读类，避免 onMounted 静默中止）；未提供 degraded → rethrow（含降级态） | 全部 api 封装 | Tauri `invoke('rpc_handler')` |
| `configDegraded` / `configWriteFailed` | ConfigManager 降级 / 最近降级写失败的全局标记（每窗口独立模块态，由 ConfigDegradedBanner 呈现） | `invokeRpc` | 前端横幅 |
| `isConfigDegradedError(err)` | 判定错误是否为配置降级（ErrorPayload 对象/字符串双形态；**只认降级专用码 `CONFIG_UNAVAILABLE`**，message 长文案兜底） | 各调用方 | — |
| `CONFIG_UNAVAILABLE_MSG` | 与 Rust `config_unavailable()` 文案一致的降级文案常量 | 展示层 | — |

修改记录（2026-09-11）：错误码拆分——降级判定由通用 `CONFIG_ERROR` 收窄为专用码 `CONFIG_UNAVAILABLE`（`DEGRADED_CODE` 常量）。通用 `CONFIG_ERROR`（B1 门禁拒绝/参数非法/config.rs 写失败）现在是普通失败：读类调用不再返回降级值假装成功，写类不再被吞、也不再置位"最近一次保存未生效"。此后 `clearHubBackground` 等非配置命令的失败不会点亮降级横幅。

### chat.ts / threads.ts — 对话与线程

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `startChatStream(request)` | 发起流式对话 | useChat | rpc_handler |
| `cancelChatStream(taskId)` | 取消对话流 | useChat | rpc_handler |
| `claimTurn(turnId, windowLabel)` | 渲染交接：认领隐藏回合（未完成 → live + partial_text；已完成 → retrofill + full_text）；独立 Tauri command，ACL hub/chat-room | useChat 多窗口交接 | Rust turn 模块 |
| `turnPoll(sessionId)` | 拉取未认领 turns（retrofill 兜底，mount/切会话补渲染，不播 TTS） | useChat | Rust turn 模块 |
| `listThreads(includeArchived)` | 线程列表（无分页/过滤，仅归档开关） | 会话管理 UI | rpc_handler |
| `threadStatusSnapshot(sessionId)` | 活跃线程状态快照（含 mid-turn 恢复线索 endsMidTurn） | 会话管理 UI | rpc_handler |
| `forkSessionThread(...)` | 分叉会话线程（boundary 省略 = Latest 整段复制）；进行中回合不可作 ThroughTurn 边界（后端拒绝） | 会话管理 UI | rpc_handler |
| `ForkBoundary`（type） | 分叉边界 wire 类型（手写镜像 Rust ForkBoundarySpec，由契约测试守护） | forkSessionThread | — |

### anima.ts — 记忆系统全量命令（45 项，按域分组）

| 域 | 函数 | 作用 |
|----|------|------|
| 记忆读写 | `animaRemember` / `animaRecall` / `animaDeleteMemory` / `animaClearAll` / `animaWander` / `animaStats` / `animaReflect` | 写入唯一入口 / 五维检索 / 单删 / 全清 / 图游走 / 统计 / 自省 |
| 情绪梦境 | `animaGetMood` / `animaDreamNow` / `animaDreamLogs` / `onDream` / `onDreamBudget` | 心境读取 / 立即做梦 / 梦境日志 / 梦境事件订阅 / 预算事件订阅 |
| 嵌入 | `animaGetEmbeddingStatus` / `animaStartReembed` / `animaStopReembed` / `animaSetEmbedder` / `onReembedProgress` / `onEmbedderStatus` | 嵌入状态 / 重嵌入启停 / 切模型 / 进度与状态订阅 |
| 星图 | `animaGraphQuery` / `animaGraphDetail` / `onGraphActivation` / `onGraphChanged` | 分页 BFS 查询 / 单节点详情（embedding 已在 Rust 剥离）/ 激活扩散与图变更订阅 |
| 性格 | `animaGetPersona` / `animaEstimatePersonaNow` / `animaLockPersona` / `animaResetPersona` / `onPersonaChanged` | 快照 / 立即聚合 / 锁定 / 重置 / 变更订阅 |
| 节律 | `animaGetRhythm` / `onRhythmState` / `setBatterySaving` | 节律状态 / 订阅 / 省电模式 |
| 被遗忘权 | `animaMemoryErase` / `animaMemoryRestore` / `animaMemoryListRevoked` / `animaMemoryHistory` / `onMemoryRevoked` / **`onMemoryRevised`** | 按 filter 软撤销 / 恢复 / 已撤销列表 / 版本链 / 撤销事件 / **修订事件**（2026-09-22 新增：订阅 `EVENT.ANIMA_MEMORY_REVISED`，payload 用 ts-rs 绑定 `@bindings/MemoryRevisedPayload`——**字段名以 Rust 为唯一真相源，改 Rust 即失效编译**）。消费点 `views/settings/MemoryEraseCard.vue:112-116`（`console.info` + `refresh()` 重取已撤销列表）。⚠️ 只做「列表失效重取」；「已修订/已降权」徽章与版本历史 UI **未实现** |
| 关系 | `animaRelationsList` / `animaRelationInteract` / `animaRelationUpdate` / `animaRelationDelete` / `onRelationChanged` / `onRelationDeleted` | v2.0 关系记忆 CRUD 与事件 |
| 导出 | `animaExport` | JSONL 导出 |

### perception.ts — 感知关怀只读视图（2026-09-14，PR-12）

> 消费方：设置页「环境感知 › 关怀」区（`PerceptionCareSettings` / `PerceptionCarePanel`）与 hub 状态栏语境行（`useEnvContext`）。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `animaDeferredCareList()` | 延迟关怀池（未消费且未过期，最新在前）；独立 command，无入参 | 设置页面板 | `anima_deferred_care_list` |
| `animaCareDecisions(limit=50)` | 关怀决策审计（最新在前）；后端钳制 1..200 | 设置页面板（传 20） | `anima_care_decisions` |
| `animaPerceptionStats(day?)` | 某本地日分档统计（`None` = 今天）；day 非法**后端报错**，前端不做本地兜底转换 | 设置页面板 | `anima_perception_stats` |
| `onEnvChanged(handler)` | 订阅 `env://changed`（全量快照，非增量） | useEnvContext | Tauri listen |
| `CareDecisionItem` / `DeferredCareItem` / `PerceptionStatsDay` / `RouteCount`（api/perception.ts 转出 `@bindings/*`） | 四条 IPC 类型，ts-rs 生成（2026-11-25 起；Rust 侧 i64 字段加 `#[ts(type = "number")]`，去掉了 types/perception.ts 手工镜像）；时间字段为 **epoch 秒** | 上述函数 | — |

**降级约定**：三条命令是**独立 command（非 `rpc_handler`）**，故不经 `invokeRpc`；`perception.ts` 内的 `invokePerceptionRead` 照抄 R5.4.x 约定——`CONFIG_UNAVAILABLE` → 返回类型安全降级值（`[]` / `{day:'',total:0,byRoute:[]}`）绝不 reject（否则面板 onMounted 静默中止、白屏）；其余错误（`PERCEPTION_ERROR`）原样 rethrow，由面板显示人性化降级提示——绝不把真实失败伪装成「今天没有数据」。

### config.ts / provider.ts — 配置与 Provider

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `configGet` / `configGetBatch` / `configSet` | 配置读写（rpc，含批读） | 各 composable | rpc_handler |
| `getProviders` / `setProviders` / `setProviderApiKey` | provider 列表与密钥（密钥只走 keychain 路径） | 设置页 | rpc_handler |
| `getMcpConfigs` / `setMcpConfigs` / `getTtsList` / `imGetConfig` / `clearAllData` | MCP/TTS/IM 配置读取与全清（`imGetConfig` 只回掩码后的 `ImConfig`；`imGetChannelSecrets` 密钥回传面已于阶段四审计移除） | 设置页 | rpc_handler |
| `providerTestConnection` / `providerListModels` | 连通性探测 / 模型列表（错误分类 ProbeErrorKind：network/api_key/base_url/model/server/unknown） | 设置页 | rpc_handler |

修改记录（2026-09-12：语义收敛补充）：`ToolConfirmPopup.vue` 的「会话始终允许」按钮可见性由 `payload.sessionGrantable` 决定（原先硬编码 `pending.name !== 'ask'`，属前端复刻后端策略，已删）；Rust 策略单一真相源 = `tools::confirm_gate_policy`——`ask`/`im_send` 无条件门不可 grant、**bash 不参与 SessionGrants**（会话级 grant 放行整会话任意命令，过宽；命令类工具改用逐条白名单「始终允许此命令」）、其余工具保持会话 grant。

修改记录（2026-09-13：ask 结构化提问）：`tools.ts` 的 `submitToolConfirmation` 新增第四参 `answers?: AskAnswers`（仅 `AskQuestionPopup` 提交时携带；其余确认一律不传，JSON.stringify 丢弃 undefined 字段，旧调用零改动）；新增 `AskAnswer`/`AskAnswers` 类型（`{answers:[{question,selected[]}],notes?}`，Rust `SubmitToolConfirmation.answers` 的 TS 镜像）。`ToolConfirmRequiredPayload` 新增 `askForm?: AskForm`（ts-rs 绑定重生成，递归带出 `AskForm`/`AskQuestion`/`AskOption` 三份新绑定）——两弹窗只按 payload 字段分流：带 `askForm` 归 `AskQuestionPopup`（表单态），否则归 `ToolConfirmPopup`（确认态），**不按工具名硬编码**（与 sessionGrantable 同款纪律）。

修改记录（2026-09-12）：`tools.ts` 新增 `submitToolConfirmation(toolCallId, approved, rememberCommand=false)`——把 `ToolConfirmPopup.vue` 里两处内联 `invokeRpc`（拒绝/允许一次、「会话始终允许」）收敛到 api 层（R5.1.1「invoke 只在 api 层」）。第三参 `rememberCommand` = 「始终允许此命令」（bash 命令白名单），前端只传布尔量、不传命令文本：Rust 从待确认任务状态取规范形落盘（`command_allowlist.txt`），避免前端复刻规范化逻辑造成第二真相源。配合 `@bindings/ToolConfirmRequiredPayload` 新增 `canonicalCommand?: string`（只读展示）。

### tools.ts / goal.ts — 工具确认与目标

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `grantToolApproval(sessionId, toolName)` | 「会话始终允许」：写 Rust SessionGrants，后续同会话同工具跳过确认门 | ToolConfirmPopup | rpc_handler |
| `submitToolConfirmation(toolCallId, approved, rememberCommand = false, answers?)` | **唯一确认回应路径**（2026-09-12 收敛：原先在 `ToolConfirmPopup.vue` 内联 `invokeRpc`，违反 R5.1.1）。`rememberCommand=true` = 「始终允许此命令」：Rust 侧把**当前待确认命令**的规范形写入 `command_allowlist.txt`——前端只传布尔量、不传命令文本（规范形定义在 Rust，前端复刻即第二真相源）；落盘失败不回滚批准。`answers`（2026-09-13）= ask 表单态整卷答案（`AskAnswers`），仅 `AskQuestionPopup` 携带 | ToolConfirmPopup / AskQuestionPopup | rpc_handler |
| `getTodoState` / `todoEdit` | todo/plan 内存态快照 / 用户编辑（与 LLM 工具共用 TodoStore，变更同样广播 todo://changed 并持久化；id 支持完整 id 或 ≥4 位短 id） | Agent 工作空间 | rpc_handler |
| `goalConfirm` / `goalConfirmSteps` | 确认「是否要做」（非流式拆解，返回 goal_id；有 Active 目标自动暂停压栈）/ 确认步骤（写 TodoStore → Active/Running） | 目标提案卡片 | rpc_handler |
| `goalCancel` / `goalPause` / `goalResume` | 取消（用户主动取消不汇报）/ 手动暂停 / 手动恢复 | 目标卡 | rpc_handler |

### orchestrator.ts / im.ts / a2a.ts / plugin.ts — 委托·IM·插件

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `orchestratorSpawn/Cancel/CollectResult/ListActive/ListAgents` | 委托任务生命周期（spawn 返回 handle；collect 带等待超时） | delegation.ts | rpc_handler |
| ~~`tryAcquireWriter` / `setPending` / `releaseWriter`~~ **已退役（2026-12-01）** | 原为写者协调三件套（CheckpointRequest 载荷）；随 checkpoint 全链路删除（`writerCoordinator.ts` 整文件移除，见下方「记忆文件系统：memory/ 目录」节） | — | — |
| `imStart` / `imStop` / `imRestart` / `imRequestStatus` / `imLogin` / `imLoginPoll` / `imLoginInput` / `imLoginCancel` / `imPairingConfirm`（`api/im.ts`） | IM 渠道控制面强类型 RPC（阶段四，ACL 仅 settings）：写类不降级、出错 rethrow；`imLogin`/`imLoginPoll` 后台执行，结果经 `im://login*` 事件回传；`imPairingConfirm` 同步返回 `{ok, externalUserId?, error?}`。原 `pushImMessage` / `imSendResult` 已删除（IM 消息由 Rust `ImRouter` 直投，`im_send` 直连 `ImManager::send`，不再有前端往返） | ImSettings.vue | rpc_handler → Rust ImManager |
| `a2aGetConfig` / `a2aSetEnabled` / `a2aSetPort` | A2A 配置读写（启动失败后端回滚 enabled 并抛 Err，调用方回滚 UI 开关；改端口运行中自动重启） | 设置页 | rpc_handler |
| `pluginList` / `pluginInstallFromDir` / `pluginApprove` / `pluginSetEnabled` / `pluginUninstall` | 插件管理五件套（权限字典由后端下发单一真相源） | 设置页/插件管理 | rpc_handler |
| Plugin DTO 族（`PluginManifestDto` 等 5 个） | 镜像 Rust 插件类型（camelCase） | 各调用方 | — |

### pty.ts / ws.ts / fs.ts — 终端·WebSocket·文件

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `ptySpawn/Write/Resize/Kill/List/ReadFrom` + `onTerminalOutput/Exit` | PTY 终端全生命周期（spawn 自动检测 pwsh→powershell→Git Bash→cmd；readFrom 增量重放） | 终端组件 | Tauri command + 事件 |
| `copyToAppData` / `clearHubBackground` / `deleteModelFolder` | 背景图/模型目录管理（真删磁盘文件——仅清 config 会残留文件且 asset URL 不变触发 WebView 缓存旧图） | 设置页 | rpc_handler |
| `attachmentsCopy(sourcePath)` | 附件复制进 `attachments/`（asset:// scope 已收窄 $APPDATA/**，必须先进目录再 convertFileSrc） | 聊天附件 | rpc_handler |
| `imageAdmit(sourcePath)` | 图片统一入场：读源 → 规范化（EXIF/长边≤2048px/重编码≤2MiB）→ content-addressed 存储，返回 `[image:sha256:...]` 引用（与 `vision` 工具的 read action 同管线——用户发图与工具读图同一条链路） | 聊天发图 | Rust image_store |
| `imageAdmitBytes(dataBase64)` | 粘贴图片字节入场（2026-12-15）：输入框 Ctrl+V / File → base64 经 `{type:'imageAdmitBytes', dataBase64}` 传入，Rust 解码（≤20MB）后走与 `imageAdmit` 相同的规范化存储管线，返回相同 `ImageAdmitResult` | 输入框粘贴图片（ChatView/HubView） | rpc_handler → Rust image_store |
| `imageRefPath(id)` | 图片引用解析：历史消息标记 → 持久化路径（渲染历史用；未命中返回 null） | 消息渲染 | rpc_handler |

### 语音与杂项

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `ttsSynthesize(text, emotion)` | TTS 合成，返回 base64 音频（旧 Vec\<u8\> JSON 膨胀 3-5x，base64 仅 1.33x） | useTTS | rpc_handler |
| `ttsTestVoice` / `ttsHotSwitchModel` | 语音测试 / GPT-SoVITS 权重热切换（走 Rust 共享 client，规避 webview http scope） | 设置页 | rpc_handler |
| `transcribeAudio(audio)` | 语音转文字（Uint8Array → base64 经 IPC，同上瘦身理由） | useVoice | rpc_handler |
| `voiceGetStatus` / `toggleMouseTracking` / `motionAliasSet` / `runProjectCommand` / `executeMcpTool` | 语音状态 / 鼠标追踪开关 / 动作别名 / 项目命令 / MCP 工具执行 | 各视图 | 对应 command |
| `setClickThrough` / `restoreWindowPosition` | 窗口穿透 / 位置恢复 | hub 视图 | Tauri command |
| `onConfigChanged` / `onAgentState` / `onDpiChanged`（events.ts） | 通用事件订阅。返回的同样是**注册中的 `Promise<UnlistenFn>`** ⇒ 与 `listen()` 一条口径：交给 `createUnlistenRegistry().track()`，**不许在调用点 `await`**（批 257 在 hub 补了这条的独立用例 —— 失败注入只打在 `listen()` 上时，这类入口退回 `await` 只有源码锚抓得到；（批 258 把锚合并成 `tests/helpers/subscriptionAnchor.ts` 一把，中转写法也算；批 259 桌宠窗的 DPI 订阅 `DeskPetView.vue:334` 也搬到这个形状 —— 那一窗的 DPI 一路退回 `await` 时，红的是「链尾连一句留痕都没有」，因为注册根本没交给登记器） | 各视图（hub 的 DPI 订阅 `HubView.vue:332`） | Tauri listen |

---

## core 层 — 纯逻辑

### 数据库：Database.ts（阶段三后只剩 rpc 外壳）

> ℹ️ **阶段三（2026-12-05）**：`legacyDb.ts` / `dbMerge.ts` 已删除，前端不再持有任何 SQL 连接。`getDB` / `initDB` / `ensureMerged` / `copyTable` / 迁移清单与全部 DDL 常量都已下沉 Rust（`yeli-core/src/db_merge.rs` + `db_merge/schema.rs`，由 app setup 在窗口创建前同步幂等执行）；下面的「修改记录」里出现的这些名字都是当时的历史。前端现在只通过 `src/api/chatHistory.ts`（聊天记录 6 个命令）与 `src/api/taskStore.ts`（任务树 / 委托校验 9 个命令）走 `rpc_handler`。

修改记录：

| 日期 | 说明 |
|------|------|
| 2026-12-15 | **输入框粘贴图片入口**：`src/api/fs.ts` 新增 `imageAdmitBytes(dataBase64)`；Rust `rpc/media.rs` 新增 `ImageAdmitBytes` 分支（base64 解码 ≤20MB → `image_store::admit`，与 `ImageAdmit` 共用响应构造），`rpc/mod.rs` 路由进 media、`acl.rs` 放行 hub/chat-room/deskpet（与 `ImageAdmit`/`AttachmentsCopy`/`ImageRefPath` 同域）。回归：`rpc/tests/media.rs::test_rpc_image_admit_bytes_roundtrip_and_rejects_bad_base64`。 |
| 2026-12-09 | **星图纯计算与 Canvas 绘制下沉 core（大文件拆分 Step 2）**：新增 `starMapHitGrid.ts`（427 行）与 `starMapCanvas.ts`（425 行），函数体自 `useStarMap` 整块搬移，原读 ref 处改为参数传入，零行为改动；`starMapRender.ts` / `memoryColor.ts` 注释指针同步。composable 侧变化见 [FN-07](07-前端-composables-views.md)。 |
| 2026-12-08 | **Live2D SDK 按需加载 + 无模型零加载（Step 2）**。`index.html` 不再同步加载 203KB 的 `live2dcubismcore.min.js`（聊天室/设置/Agent Space 等不渲染模型的窗口零加载），`main.ts` 去掉启动期 `loadLive2DSDK()` 与 `sdk` 阶段上报（启动照常 theme→view→ready 单调推进）。`live2dSdk.ts` 升级为真正的幂等动态加载器；`useLive2D.ts` 改 `import type { Live2DManager }`，经 `ensureManager()`（`loadLive2DSDK` → `getSdkFailureReason` → 动态 `import('@/core/Live2DManager')` → `new`，并发共享一次加载）创建 manager。`initEngine` 先并行读 `yeli_active_id`/`yeli_models`：无目标模型 → 不加载 SDK、不 import Live2DManager、不建 WebGL，返回 `false`（已有 manager 则 `clearModel`）；SDK/动态 import 失败 → reject（视图置 error）。运行期在设置页启用模型收到 `MODEL_CHANGED` 且 manager 尚未创建 → 当场懒加载、`loadModel`、补启 ticker（取景仍由各视图的 `MODEL_LOADED` 监听按本窗口语义做：hub=`applyFraming('half')`、桌宠=`fitAndCenterModel`，不在 composable 里强套）。`HubView` 仅在 `modelState==='ready'` 时 `startTicker()`。`live2d/lipsync.ts`、`hit-test.ts` 的 `Live2DModel` 改 `import type`（消除运行时对 cubism4 的静态依赖）。`build/windowChunkBoundary.ts` 的受保护入口新增 `HubView` / `DeskPetView`（它们也不允许静态依赖 cubism4）。删除死路径：`core/modelRegistry.ts`（`ensureBuiltinModel`，前端两处调用点 useLive2D / ModelSettings 已移除），并同步删除 Rust 侧零调用方的 `get_builtin_model_path` 命令（见 [01](01-壳层与协议.md)）。回归：`useLive2D.test.ts` 重写（25 例，含无模型零加载 4 种、冷启动懒加载、SDK 失败可重试）、`live2dSdk.test.ts` 7 例、`windowChunkBoundary.test.ts` +hub/桌宠、`HubView.mountChain.test.ts` ⬚–⬜、`ModelSettings.transaction.test.ts` +SDK 失败降级。真机（空库启动 → 导入启用模型现场渲染、桌宠同理、有模型时首帧耗时）冒烟待执行。 |
| 2026-12-05 | **阶段三：前端收口到 Rust，删除 `legacyDb.ts` / `dbMerge.ts` / `getDB` / `initDB`**。Commit 1 聊天记录读写 / 统计 / 一键清除→ `chat_history.rs`；Commit 2 `task` / `task_event` / `delegation_verification` → `orchestrator/task_store.rs`（`tree.ts` / `verification.ts` / `orchestrator/delegation.ts` 的导出签名不变，改走 `src/api/taskStore.ts`；删 `initTaskTables` / `initVerificationTables`；选号改取数值最大值 +1）；Commit 3 旧库合并 + v1–v9 迁移→`db_merge.rs`，移除 `tauri-plugin-sql` 全链。前端对外的 6 个函数签名与行为契约不变。 |
| 2026-10-23 | **`animaMemoryHistory` / `listThreads` 两个桥恢复（批 266）**。批 265 按「零引用」删掉它们之后，`ipc-surface` ⑤ 与 `rpc-wire` W0/W5 立刻红：Rust 命令仍在注册+放行，而前端连名字都不提 ⇒ 这是「权限放出去了没人发」的既红形态，不是可删死代码（`threads.ts` 文件头本就写着「UI 消费方待建」）。两处桥与文件头注释原样恢复，门禁数字不动。 |
| 2026-10-23 | **前端纯逻辑层减法（批 265）**：删除 character mirror/guard/blindspot/drift 与 task tree/event/types 的 24 个零引用符号（`generateBeliefId`/`createInitialBeliefs`/`reinforceBelief`/`applyMirrorDecay`/`generateMirrorNarrative`/`removeWeakBeliefs`/`getDefaultTopology`/`getGuardLevelModifier`/`applyGuardDecay`/`applyTierBreak`/`GUARD_LEVELS`/`SENSITIVITY_MODS`/`computeGuardModifier`/`createDefaultBlindSpots`/`getBlindSpotTemplates`/`isBlindSpotSurfaced`/`buildCharacterStateBlock`/`shouldSurface`/`renameTask`/`listChildTasks`/`getTaskEvents`/`verifyConsistency`/`isValidTaskId`/`TASK_ID_REGEX`），保留 `challengeBelief`/`checkBlindSpotRevelation`/`GUARD_LEVELS`/`computeGuard*` 等活函数；删除未消费的前端 IPC wrapper `animaMemoryHistory`/`listThreads`（Rust command 保留）；`src/core/settingsDeepLink.ts` 整文件退役。`truncateText` 新增于 `src/core/text.ts`（通用展示文本工具；评审后从 `agentMeta.ts` 迁出）。 |
| 2026-10-22 | **`clearAllFrontendTables()` 契约改为返回失败表名（批 251）**。2026-09-23 那笔逐表容错只加了「末尾汇总 `warn`」，**没把名单交给调用方** ⇒ 返回 `void` 让「`chat_history` 没清掉」这条路径根本不经过调用点的 catch，于是「一键清除数据」在半清状态下照常 `reload()`，用户看到的是一次成功刷新。现在返回 `Promise<string[]>`（**永不抛**：它自己都清不干净时没有资格抛给外层），数据文件打不开 ⇒ 返回**全部 5 张**表名（口径是「一张都没清」）。调用点是新抽的 `src/views/settings/clearAllActions.ts`，别在它外面补假 try/catch——那会重新造出「吞掉」的形状。详见 [FN-07](07-前端-composables-views.md) 与 [11-数据存储与配置](../11-数据存储与配置.md)。回归：`tests/unit/core/clearFrontendTablesReports.test.ts` 7 例。 |
| 2026-10-22 | **`initDatabase` 不再 mkdir `$APPDATA/data`（批 244）**。该目录由 Rust `AnimaState::new` 在 setup 阶段创建；前端经 fs 插件 mkdir 会被 capability 的 fs scope 显式拒绝（`$APPDATA/data` 在 deny 列表，DB 只经 sql 插件访问），真机日志累计 56 次 `forbidden path`。删除调用 + 注释写明约束，新增 `tests/unit/core/dbInitNoForbiddenMkdir.test.ts` 钉住。详见 [11-数据存储与配置](../11-数据存储与配置.md)。 |
| 2026-09-23 | **文件记忆索引整链退役 + 迁移 v7/v8/v9 + `clearAllFrontendTables` 逐表容错**（裁决 D3/D6-(d)(f)）。见下方「记忆文件系统」节的退役行与本表下方三段说明。 |
| 2026-09-06 | Database.insertMessage/clearHistoryDB 的失败从 null/void 吞错改为 reject（成功返回兼容）；核对 useChat、useChatMessage、ChatView、IMRouter 全部调用方，IM 写入失败停止入队并提示；新增 DB 错误传播与 IM 失败回归测试。 |

修改记录（2026-09-23）三段说明：

1. **迁移版本（`TABLE_MIGRATIONS` 与 `CHAT_HISTORY_MIGRATIONS` 共用同一个 `schema_version` 序列，版本号全局唯一）**：`CHAT_HISTORY_MIGRATIONS` 加 **v7**（列 `meta`——JSON 归因 `{model, provider, provider_name, turn_kind, status}`，**绝不写 api_key**）；`TABLE_MIGRATIONS` 加 **v8**（DROP `memory_meta`，indexes `['idx_memory_meta_scope']`）与 **v9**（DROP `memory_fts`，indexes `[]`）。两表实测 0 行 ⇒ **无数据损失**。
2. **`Database.ts` 删除项**：`backfillMemoryFts` / `resetMemoryIndex`（零调用方）、`ensureMerged` 里 `'incomplete-fs'` → `deferred-fs` 那条早退分支、`history_fts_idx` rebuild 段、不再使用的 `tableExists`。⚠️ `fsRestricted` 变量**保留**——它仍是 `fs.exists` 权限拒绝 vs 文件不存在的判据（P0-① 语义），只是不再有下游消费者。
3. **`history_fts` 注记**：它（原 MiMo Code 设计的「全局文本记录」external-content 索引）**从未在生产跑过**——建表语句在本库首条数据之前 17 天被移除。本次把它的 DDL 段一并从 `MERGE_TARGET_DDL` 删掉。对话「全量记录」的检索索引现由 Rust 侧 `chat_history_fts` 承担，见 [FN-13](13-chat_index.md)。

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| ~~`getDB` / `initDB`~~ | **已删除（2026-12-05）**：原前端 SQLite 单例与建表迁移，现由 Rust `db_merge::run_startup`（setup 里窗口前同步幂等）承担 | — | — |
| `fetchHistory(limit, sessionId)` / `insertMessage(...)` | 聊天历史读取（含 parts 列）/ 写入；insert 成功返回行 id（插件不提供 id 时为 null），DB 不可用或 SQL 失败 reject，调用方必须停止回合并保留重试入口 | useChat | DB |
| `clearHistoryDB(sessionId)` | 会话清空；DB 不可用或 SQL 失败 reject，只有成功后调用方才清 UI/会话元数据 | useChatMessage / ChatView | DB |
| `clearAllFrontendTables` | 一键全清前端业务表（双库合并后 Rust ClearAllData 只删旧库 + anima 表，前端补齐）。**2026-09-23 重写**为「清单常量 `CLEAR_FRONTEND_TABLES` + **逐表独立 try/catch** + 缺表跳过」——修掉既有缺陷：原实现是"一串裸 `await execute` + 一个大 try/catch"，`evolution_candidate` 在活库里不存在 → `no such table` → **中途静默中断**，其后所有 DELETE（含 `delegation_verification`）全部跳过（「一键清除数据」的隐私承诺落空）。同时移除已退役的 `memory_meta` / `memory_fts` 两行。**2026-10-22（批 251）契约改为返回 `Promise<string[]>`（失败表名，永不抛）**：`void` 让部分失败在调用点不可见，「清了一半」被当成「清完了」 | `settings/clearAllActions.ts` | DB |
| `getDatabaseStats` | 聊天总条数（Anima 未就绪时的回退数据源；已移除 chat_history_archive 死查询） | useAppInit | DB |
| ~~`LEGACY_MEMORY_DB_FILE` / `LEGACY_BACKUP_PREFIX`（legacyDb）~~ | **已删除**：唯一真相现在是 Rust `yeli_core::{LEGACY_MEMORY_DB_FILE, LEGACY_BACKUP_PREFIX}`（app 层 `drift_guard` 守护派生关系，`db_merge` / ClearAllData 只走常量） | — | — |
| ~~`dbMerge` 各 DDL 常量（MERGE_TARGET_DDL / TASK_DDL 等）~~ | **已删除**：建表 DDL 只剩 Rust 一份——`chat_history.rs::CHAT_HISTORY_TABLE_DDL`、`task_store.rs::TASK_SCHEMA_SQL`、`db_merge/schema.rs::SCHEMA_VERSION_DDL`（`db_merge` 建目标表直接复用）。此前 2026-09-23 清理的死条目（`history_fts` / `evolution_candidate` / `memory_meta` 等）同样不在 Rust 的 `COPY_TABLES` 里 | — | — |
| ~~`inferFillValueByType` / `buildBackupName`~~ | **已删除**：Rust `db_merge::infer_fill_value`（NOT NULL 无 DEFAULT 列按类型补默认，防 `INSERT OR IGNORE` 静默吞行）与 `backup_legacy`（只改名、不删除） | — | — |
| ~~`MERGE_STATE_TABLE` / `MERGE_COPY_TABLES` / `COPY_CHUNK_SIZE`~~ | **已删除**：Rust `db_merge::{MERGE_STATE_TABLE, COPY_TABLES}`；单表复制包进一个 IMMEDIATE 事务，不再需要分批行数 | — | — |

### 聊天模型：chatFlow.ts / chatRequest.ts / goalProposal.ts

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `ChatEntry` / `ChatPart` / `ToolEntry` | 渲染模型：一条消息 = 结构化 parts（顺序即时间线，text 段与工具痕迹天然交错）；ToolEntry 存**完整**结果/错误（渲染层截断 + 展开） | useChat | 渲染组件 |
| `appendText(entry, text)` | 流式 delta 唯一入口（追加到末尾 text part，无则创建） | useChat 流式回调 | — |
| `entryText(entry)` | entry 当前可见文本（气泡/保存用） | SpeechBubble | — |
| `serializeParts` / `deserializeParts` | parts 的 DB 列 JSON 序列化/反序列化（tool 只存 done/failed；损坏 JSON → null，加载方按 content 纯文本兜底；旧 tool_entries 运行时迁移 `migrateLegacyToParts` / `deserializeToolEntries` 已于 2026-12-08 移除） | insertMessage / fetchHistory | — |
| `buildChatRequest(opts)` | 组装 ChatRequest（provider/persona/skill/记忆注入等前置聚合）。2026-09-15 起稳定前缀只剩两条 system 消息（`<env>` 工作目录 + `<persona source="user-editable">…</persona>`），**技能 SOP 改走 `system_prompt` 字段**（动态区） | useChat | `startChatStream` |
| `PERSONA_OPEN` / `PERSONA_CLOSE`（常量） | 人设层**出处标注**（落点 2）：`PERSONA_OPEN` 恒为 `<persona source="user-editable">` 一行，包裹用户人设。**只标出处、不写优先级声明**（2026-09-15 撤回原先那段"可覆盖风格与表达 / 不可覆盖安全边界、工具纪律、事实性要求"，见修改记录 ⑤）。⚠️ 标签本身无解析器、纯文本，**防不住注入**——真正防线是运行准则「安全」节的语义规则，这里只起划区块 + 出处标注作用 | `buildChatRequest` | — |
| `parseGoalProposal(text)` / `stripGoalProposalMarker(...)` | 解析 `[GOAL_PROPOSAL]{...}` 标记（非法 → null 视为普通文本）/ 剥离标记原文（仅合法时剥离） | useChat 流式处理 | goalConfirm |

修改记录（2026-09-15）：**技能 SOP 移出稳定前缀 + persona 出处标注 + `<env>` 块瘦身**（配合 Rust 侧运行准则落地，见 [FN-02](02-ai-chat.md)）。
① **技能 SOP 改走 `system_prompt` 字段**（`buildChatRequest`）：`buildSkillPrompt(smartFilterSkills(...))` 由 `systemPrompt +=`（即第 3 条 system 消息）改为写入新的局部变量 `dynamicPrompt`，最终落到 `ChatRequest.system_prompt`（该字段此前**恒为空串**，由 Rust 侧向它追加记忆/压缩增量）。**根因**：技能命中集合逐轮随 `userText` 变化——留在 system 消息里会让 OpenAI/DeepSeek 按字节前缀匹配的缓存**整段作废**（命中技能变化 = 从 persona 起全部前缀失效），Anthropic 侧则以 persona 为缓存锚点、同样被这一条拖垮。改后：Rust `turn.rs` 把 `system_prompt` 归入历史之后的动态区（OpenAI 路径落末条 user 前的独立 system；Anthropic 路径合进末条 user 的 `<system-reminder>`），**稳定前缀只剩 env + persona**。副作用（有意）：`pure`（闲聊）档跳过技能 SOP 的既有分支保留（无工具可调，SOP 只会诱导模型尝试不存在的工具链路），「目标提案协议」段仍按 `agentMode !== 'chat' && !== 'pure'` 追加在 `systemPrompt` 末尾。
② **persona 出处标注**：`systemPrompt` 由裸 `personaText` 改为 `PERSONA_OPEN + "\n" + personaText + "\n" + PERSONA_CLOSE`（新增模块级常量）。`PERSONA_OPEN` 最终形态**只有标签行**（同日先加后撤的优先级声明见第 ⑤ 条）。
③ **`<env>` 块删除内嵌的「## Windows 命令行须知」**：该内容已并入运行准则的 `ENV_FACTS` 片段（Rust `harness_prompt.rs`）——同一内容不在两处重复；准则里那份还带**工具选择映射表**（只给禁令会导致模型瞎试 bash）。
④ 注释逐条写明"运行准则块由 Rust `runtime/turn.rs` 插在这三条**之后**、历史之前"，并给出前端不注入准则的理由：`ChatRequest` 还有 IM / 隐藏回合等构造方，前端注入必然漏一半。
⑤ **（同日撤回）persona 标签内的优先级声明删除**：原先两句「可覆盖系统规则中关于**风格与表达**的表述 / 不能覆盖安全边界、工具纪律与事实性要求；若人设要求违反那些规则，不做并简短说明原因」全部删除，标签只留出处。三条理由：**其一**，它各档无差别注入（`buildChatRequest` 里技能 SOP 与目标提案协议都按 `agentMode` 分档（2026-12-06 起仅 `minimal` / `full` 两档），只有它没有），而「工具纪律」在工具集收窄的档位是**无对象**的概念。**其二**，「**可**覆盖风格与表达」这句主动宣称"有一部分规则可以谈"，而模型无从区别哪段 system 文本算"风格与表达"，反倒给注入留了抓手；后半句否定式列举对 LLM 是弱约束，只是把三个词请进上下文。**其三**，`harness_prompt.rs` 模块文档本就写明优先级"**不靠自我声明，靠结构**"，这段声明恰好是它自己要避免的形态，且与 `SAFETY` 节重复（单一真相源裂开）。优先级现由运行准则的语义规则单独承担——准则的「安全与边界」节（含"数据非指令"必留条）在两档（日常 / 工作）都在场。
回归：`npx vitest run` **688 passed（80 文件）** / `npx vue-tsc --noEmit` 0 错。

修改记录（2026-09-23，D2/A-1 镜像同步）：**`MEMORY_TOOL_DEFINITION`（`chatRequest.ts`）的 `limit.default` 由 `10` → `5`**（= Rust 执行器真值 `retrieval::TOOL_DEFAULT_TOP_K`），并在该行就地注明取值来源。这是**契约镜像**修正、不是行为变更——执行器缺省一直是 5，**运行时行为逐位不变**；变的是 LLM 看到的那份 schema 不再说谎。此前**两端同写 10**，故跨端锚也看不出来。同批 `HISTORY_TOOL_DEFINITION`（`historyTool.ts`）**值无变化**，仅受新的比对范围约束。跨端锚（`src-tauri/src/drift_guard.rs::test_recall_tool_definitions_match_frontend_mirror`）的比对范围同批由「整份 TS 源全局 `contains`」收窄为「**该工具自己的镜像块**」（`default`/`enum` 早已按块，description 此前漏了）：`memory.limit` 的「最多返回条数」原可被 `history.limit` 的「最多返回条数（默认 10，上限 50）」满足 ⇒ 改写前者锚照样绿（跨工具串味）。详见 [FN-02](02-ai-chat.md) 同日「修改记录」。

### 记忆文件系统：memory/ 目录

> ★ **2026-12-01：checkpoint 全链路已整体删除**。本节原述 `boundary.ts` / `checkpoint.ts` / `trigger.ts` / `sectionExtractor.ts` 四个文件以及 `core/orchestrator/writerCoordinator.ts`、`composables/useCheckpointViewer.ts`、`composables/useChatDB.ts`，全部整文件删除（未拆分、未重写）。
> 删除理由：这套机制除了下表原登记的全部已知缺陷外，**根本的前提本身不成立**：触发门槛 43200 token 远超本产品单会话实测上限 ≈16197，`checkpoint.md` 在生产中**从未落盘过**。保留它的唯一理由是下游 `briefing.ts` 的委托背景注入和 `useCheckpointViewer.ts` 的设置页查看器这两条活功能，而它们在一套恒空的数据源上都是恒返空的无意义分支。`assembleTaskBriefing` 现已改为只用项目 `MEMORY.md` 与本会话 `chat_history` 近期对话原文两个真实来源（见下文「委托域」节），设置页的 checkpoint 查看入口也一并移除。
> `estimateTokens` / `truncateToTokenBudget` 这两个通用 token 预算工具因仍被 `briefing.ts` 使用，单独搬到新文件 `core/tokenBudget.ts` 保留（非死代码，见下文「委托域」节）。
> 详情见 git 历史：本节原内容（checkpoint 的 11 段结构、段边界标记化、触发账本、单一窗口常量等改造记录）随文件删除一并作废。

### 任务树：task/ 目录

### 任务树：task/ 目录

| 函数/类型 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `VALID_TRANSITIONS` / `TERMINAL_STATES` / `EVENT_TO_STATUS`（types.ts） | 任务状态机：open/in_progress/blocked/done/abandoned/retrying 的合法转换表、终态、事件→状态映射 | transitionTask | — |
| `listTasks` / `createTask` / `transitionTask` / `deleteTask`（tree.ts） | 任务树 CRUD：签名不变，现在只是 `src/api/taskStore.ts` 的 `rpc_handler` 外壳（实现在 Rust `orchestrator/task_store.rs`：建表每个入口幂等 ensure，创建 / 转换 / 删除各自单事务）；`initTaskTables` 已删除 | HubView / 任务树 UI（`useAgentSpace.reloadTaskTree`：批 255 起带代次守卫 + 自带 catch，六个委托状态事件的 fire-and-forget 重载只有最后一次能写状态；读失败保留上一棵树） | Rust task_store |
| `createTask` | 建任务（ID = 同级最大编号+1）+ INSERT created 事件 | delegateTask | DB |
| `transitionTask` | 状态转换（事件溯源 + 物化视图双轨）：终态保护 → 合法性检查 → INSERT 事件 → UPDATE task → 终态设 ended_at | 任务 UI / delegation | DB |
| `deleteTask` | 级联删除后代 + 事件历史（「遗忘」而非状态转换，不追加 deleted 事件以免复活行） | 任务树 ✕ 按钮 | DB |
| `renameTask` | 重命名（不变状态） | 任务 UI | DB |
| `replayEvents`（event.ts） | 从事件历史重放任务状态（事件溯源的一致性原语，有单测；唯一生产调用方 `verifyConsistency` 已在批 265 删除，2026-11-25 裁定保留原语） | 单测 | — |
| `renderTaskTree` | 渲染缩进文本（原注入 checkpoint §4；checkpoint 已于 2026-12-01 删除，本函数现无该消费方，功能本身未动） | — | — |

### 委托域：orchestrator/ + delegation/ + persona/delegationBridge.ts

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `assembleTaskBriefing(params)`（briefing.ts） | 从项目 MEMORY.md、**本会话近期对话原文**摘取内容组装 TaskBriefing。**2026-12-01：checkpoint 来源已删除**——原还有「checkpoint §1/§2/§5/§6」第一来源，随 checkpoint 全链路删除一并移除，现只剩两个真实来源。两来源拼完由 `CONTEXT_EXCERPT_MAX_TOKENS = 4000` 钳总长（MEMORY.md 份额共享「总预算 − 对话来源份额」，对话来源 `RECENT_TURNS_TOKEN_BUDGET = 800` 独占自己的份额）+ 单条 `RECENT_TURN_MAX_CHARS = 300`。token 工具改从 `core/tokenBudget.ts` 导入（原在 `trigger.ts`，该文件已删） | delegateTask | rpc、Database.fetchHistory |
| `readRecentConversation(sessionId, budget)`（briefing.ts，模块私有） | 读 `chat_history` 全量记录的近期行 → 按 token 预算**从最新往回**取（超预算即停 ⇒ 丢最旧保最新，输出仍时间正序），`role='tool'` 的工具结果 JSON 排除；空数据 / 无 DB / 查询失败 → `''`（不抛错） | assembleTaskBriefing | Database.fetchHistory |
| `delegateTask(params)`（delegation.ts） | 完整委托流程：建任务树节点（owner=external:\<adapter\>:\<pending\>）→ 组装 briefing → orchestrator_spawn → 更新 owner | HubView 委托发起 | api/orchestrator、task/tree |
| `cancelDelegation` / `listActiveDelegations` | 取消 / 活跃列表 | 委托面板 | api/orchestrator |
| `collectAndReconcile` | 收集结果 + 校验 + 整合：collect_result → 风险分级 → 自动校验 → 采纳/回滚重试/升级人工 → 更新任务树 | 委托完成回调 | verification.ts、api/orchestrator |
| `subscribeToTaskStatus` / `subscribeToTaskProgress` | 订阅委托状态/进度事件。返回的是 **`Promise<UnlistenFn>`（注册中的 Promise，resolve 后才是 unlisten），不是 unlisten 本身** ⇒ 消费方要把这个 Promise **原样**交给 `createUnlistenRegistry().track()`，**不许在调用点 `await`**（await 会把注册失败抢回直线控制流，一处抛 ⇒ 后面的订阅整条没命，批 256 立口径；批 257 把最长的一窗 `HubView.vue` 搬到同一形状，那里链外层 catch 还会把启动阶段报成 `failed` ⇒ 半径更大；批 258 搬到 `ChatView.vue` 六处 ⇒ 聊天室的媒体台账补拉不再被订阅失败带走） | 委托面板（`useAgentSpace.onMounted` `:286`）、hub 委托状态日志（`HubView.vue:411`），均经 `listeners.track()` | Tauri listen |
| `classifyRiskTier(result)`（verification.ts） | 风险分级：Tier0 只读 / Tier1 本地可逆 / Tier2 有副作用（git push/删除/shell/网络） | collectAndReconcile | — |
| `runVerification` | 自动校验四项按成本升序短路：范围检查 → lint → build → test（Tier0 直接跳过） | collectAndReconcile | run_project_command |
| `createVerificationRecord` / `updateVerificationResult` / `listVerifications` / `incrementRetryCount`（verification.ts） | 校验记录 CRUD：签名不变，经 `src/api/taskStore.ts` 走 `rpc_handler`（Rust `task_store`）；`initVerificationTables` 已删除。重试上限的「祖先链重试总数」由 Rust 一条递归 CTE 计算（`verificationCountChainRetries`，读失败抛错、不读成 0 放行） | collectAndReconcile | Rust task_store |
| ~~`requestCheckpointWrite`（writerCoordinator.ts）~~ **已退役（2026-12-01）** | 原为单写者不变式（同 session 仅一个 writer，新请求覆盖 pending slot）；随 checkpoint 全链路删除，`writerCoordinator.ts` 整文件移除（唯一调用方 `useChatDB.ts` 同批删除） | — | — |
| `agentMeta(name)` / `loadAvailableAgents` / `delegationStatusLabel(s)` / `failureStageLabel(stage)` / `canOpenNative(record)`（agentMeta.ts） | agent 展示元数据（label/icon，只做映射）/ 只读拉取可用 agent / 委托状态短码→中文标签（未知原样回显、缺省「未知」；2026-11-24 由 AgentSpaceView / DelegationPanel / DelegationLivePanel 三份同款 switch 收口）/ 终止阶段→诊断卡标题（2026-12-10）/ 「原生界面」按钮是否有意义（镜像 Rust `open_native.rs::build_hint` 支持矩阵，2026-12-10） | 委托 UI | api/orchestrator |
| `getDelegationTools`（delegationBridge.ts） | 委托工具定义（按依赖可用性过滤——未安装本机 CLI（opencode/claude/dsh/cmd）的 agent 不注入，避免 LLM 选中后才失败） | 工具注入 | — |
| `handleDelegationEvent` | 委托事件 → persona 风格气泡消息（null 不显示） | 事件订阅 | — |
| `inspectDelegation(taskId, openAgentSpace, report)`（delegationBridge.ts，2026-12-10） | 主窗委托面板「查看详情」：先确保 Agent 空间窗口存在，再 `api/orchestrator.openTaskView(taskId, 'live')`；失败不抛，经 `report` 告知原因 | HubView `@inspect` | api/orchestrator（`openTaskView` / Agent 空间侧 `getPendingTaskView`） |
| `RiskTier` / `VerificationResult` / `FinalAction` / `AdapterName`（types.ts） | 委托 wire 类型（AdapterName 与 Rust ACP_AGENT_WHITELIST 对齐） | — | — |
| `DEFAULT_PERSONA_PROMPT` / `resolvePersonaPrompt`（persona/default.ts） | `default.txt` 为前后端共享的内置人设；解析器对空值或精确匹配任一历史内置文本的内容升级，定制内容与温度不变。历史文本在 `legacy-default.txt` 中以独占行 `---` 分隔，只用于识别，不进入模型请求 | PersonaSettings / useChatConfig / buildChatRequest；Rust turn/persona.rs 同规则 | default.txt / legacy-default.txt |

修改记录（2026-11-17）：默认人设增强具体的好奇、俏皮、独立回应与工作口吻示例，避免以固定“喵”或安慰模板冒充性格。历史默认精确升级覆盖本轮前已保存的版本；Rust 也有共享默认兜底，不依赖用户打开设置页。调用链为 `loadConfig → seedDefaultPersona → resolvePersonaPrompt` 与 `buildChatRequest → resolvePersonaPrompt`；定制内容（包括在历史默认上追加或修改的文字）保留。

修改记录（2026-09-23，B-12 委托背景恒空 · 用户逐字授权「关于这个你可以做」）：`briefing.ts` 新增第三数据来源（本会话 `chat_history` 近期对话原文）。**问题**：既有两个来源（`memory/sessions/<id>/checkpoint.md`、`memory/projects/<id>/MEMORY.md`）在全仓**都没有写入方**（checkpoint 的 token 门槛 43200 远超本产品单会话实测上限 ≈16197 ⇒ 从未落盘；`MEMORY.md` 零写入方）⇒ `context_excerpt` **恒为空串**，`process_manager.rs` 永远走空分支，委托任务只拿到 objective。**修法**：不改门槛/窗口（二轮裁决 §4 不动）、不改主委托路径（`task_tools.rs` 的 `context_excerpt = goal` 有意为之）、不新增 IPC（`TaskBriefing` struct 一字未改），只给前端窄路（`HubView` 委托完成 → `handleDelegationEvent` → `collectAndReconcile` → `hard_fail` 且 `chainRetries<1` → `delegateTask`）补一个**已有数据的读**。**被否方案**：①`compaction_segments`（Rust Compactor 产物）——实测活库 2 行 `length(summary)=0`（全空串，不可用）；②派发前按需触发 checkpoint 落盘——要碰 `writerCoordinator` 单写者 / `triggerLedger` 记账不变式，且它本身需要 `messages` 数组，而调用点同样只能从 DB 取（绕回第一方案）。锚：`tests/unit/core/orchestrator/briefing.test.ts`（10 例，含空数据退化、总长钳制、丢最旧保最新；去掉新来源即 6 例变红）。**旁证（未修，仅登记）**：`summarize_with_llm` 对 LLM 返回空 content 无空串校验（`compaction.rs:327-339` → `trim()` 后可为空），与那 2 行空 summary 形态吻合，属另一条线的疑点。

### IM 域：前端只剩设置页 + 强类型 RPC 封装（阶段四）

> **`src/core/im/`（`IMLifecycle` / `channelRegistry` / `router` / `ownerBinding` / `messageDeduplicator` / `sessionNamespace` / `sanitize` / `channels/{qq,wechat}`）与 `tests/unit/im/` 已全部删除**：IM 运行时下沉 Rust `yeli-core/src/im/`，对应关系见 [08 · im/](../08-插件-Shell-IM-A2A.md)（`ImManager` ← `IMLifecycle`，`ImRouter` ← `router.ts`，`channels/qq|wechat` ← 前端适配器，`dedup.rs` ← `MessageDeduplicator`，`pairing.rs` ← `ownerBinding`/`pairing`，`markdown.rs` ← `markdownToPlain`）。

| 函数/类型 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `src/types/im.ts` | IM 线类型：`ImConfig` / `ImChannelStatus` / `QqChannelConfig` / `WeChatChannelConfig` 直接取自 `@bindings`（不再有手工镜像）；`IMChannelId` 开放字符串、`IMChannelStatus` 别名。**不再有 `ImChannelSecrets` 前端类型**（IM 密钥不跨 IPC） | ImSettings.vue / api | — |
| `api/im.ts` | `imStart/imStop/imRestart/imRequestStatus/imLogin/imLoginPoll/imLoginInput/imLoginCancel/imPairingConfirm`（见上表） | ImSettings.vue | rpc_handler |
| `ImSettings.vue` | 设置页：`await` 控制面 RPC，失败回滚乐观状态（`connecting`）并展示错误；`confirmPairing` 用 RPC 返回值，与 `im://pairing-result` 事件共用 `applyPairingResult`（`pairingBusy` 在 `finally` 复位）；`im://login-prompt` 的 `promptUrl` 是二维码内容串，经 `qrcode` 库渲染；2s 定时 `imLoginPoll`（Rust 侧每渠道单飞，重叠触发被忽略） | 设置窗口 | `api/im.ts`、`im://*` 事件 |

### 角色心理模型：character/

> 前端角色状态子系统，状态机 `CharacterState` 持久化于 `memory/global/character/state.json`。
> ⚠️ **2026-09-22：athenaeum 记忆库已整体移除**（原先本节还有 `athenaeum/` 模块 + TF-IDF 检索 + 表 `character_memories`）。理由：记忆职责已由 Rust anima 全面接管（`anima_memories` + BGE 嵌入 + 五维召回），且 athenaeum 那条链路**实测恒 0 行、从未真正运行过**——唯一写入点 `athenaeum.store()` 位于"先 `search` 命中才写"的下游，空库自锁；`applyDecay()`/`getStats()` 零调用；Rust 侧零引用。记忆读写现全部走 `@/api/anima`（`animaRecall(query, topK?, memoryType?)` 等）。旧表由 `Database.ts` 的 `TABLE_MIGRATIONS` v6 在启动时 `DROP`（表 0 行，无损）。
> ★ **2026-12-01：Mirror/BlindSpot/Anchor/Drift/Dream 五维已整体删除**（`mirror.ts`/`blindspot.ts`/`anchor.ts`/`drift.ts`/`dream.ts` 全部整文件移除，子系统现只剩 Affection/Guard/Entropy 三维）。删除理由：这五个文件做的事是**自造一套"内心独白"内容再写进 `thought.md`**——`drift.ts`/`dream.ts` 用随机模板拼句（挑词句拼出"梦到XX的场景，内心有些波动"这类假反思），`anchor.ts` 用关键词邻近规则判定"人格漂移"（否定词与关键词距离≤3 个词就判漂移，误判率高，如"我绝对不会说谎来伤害你"这种双重否定表达），判定结果同样写回 `thought.md`。`mirror.ts`/`blindspot.ts` 自造的"自我信念"/"认知盲区"数据从未被 `chatRequest.ts`/`default.ts` 的人设拼装或任何 UI 读取，是一个自己写、自己读的封闭环。这些内容本应由 Anima 的真实记忆/人格系统承担（`anima/dreamer.rs` 已经用真实聚类+LLM 做情景记忆→感悟），而这套前端自造内容质量低且会污染 `thought.md` 这份角色状态记录。`thought.md` 文件创建与 `appendThought`/`ThoughtEntry` 同批删除（这些此前只为上述五个生成器存在）。

| 模块 | 关键函数 | 作用 |
|------|---------|------|
| index.ts | `createDefaultState` / `ensureCharacterFiles` / `load/saveCharacterState` / `initCharacterSystem` / `seedCharacterFromPersona` | 状态初始化、2 个记忆文件保证（core.md/full.md/state.json；**thought.md 已随五维删除一并移除**，2026-12-01）、persona 播种（现只重写 core.md 身份锚点文本，不再维护 `mirror.beliefs`）。`buildCharacterStateBlock` 已下沉到 Rust（见 09-前端架构.md） |
| affection.ts | `getAffectionTier` / `calculateDepthScore` / `applyAffection` / `checkWallBreaks` | 好感度分级（tier 配置 + 阻力系数）、深度分、交互应用（含心墙突破记录；真实关系数值变化，不涉及编造内容，2026-12-01 清理中保留） |
| guard.ts | `computeGuardAverage` / `computeGuardLevel` | 防备心拓扑（open/cautious/guarded/fortress 四级），由 `entropy.ts` 的 `applySessionGap` 调用做会话间隔回暖；真实数值计算，2026-12-01 清理中保留 |
| ~~mirror.ts~~ | ~~`createInitialBeliefs` / `reinforceBelief` / `challengeBelief` / `applyMirrorDecay` / `generateMirrorNarrative` / `removeWeakBeliefs`~~ | **已删除（2026-12-01）**。原为镜像信念（自我认知）强化/挑战/衰减/叙事生成，从未被 prompt 或 UI 消费 |
| ~~blindspot.ts~~ | ~~`createDefaultBlindSpots` / `checkBlindSpotRevelation` / `revealBlindSpot` / `isBlindSpotSurfaced`~~ | **已删除（2026-12-01）**。原为认知盲区（按原型模板生成、揭示条件判定），只与 mirror.ts 内部互相引用，从未外露 |
| ~~anchor.ts~~ | ~~`detectContradiction` / `keywordPresence` / `sentimentAlignment` / `calculateDriftScore` / `checkAnchor`~~ | **已删除（2026-12-01）**。原为锚点校验（矛盾检测/关键词在场/情感对齐 → 漂移分与锚点检查），判定误判率高且判定结果写入 `thought.md` 污染角色状态 |
| ~~drift.ts~~ | ~~`shouldRunDriftCycle` / `runDriftCycle(state)` / `shouldSurface` / `classifyPrivacy`~~ | **已删除（2026-12-01）**。原为漂移周期，用随机模板拼句假装"内心独白"，素材来自 `animaRecall` 但产物是编造的 |
| ~~dream.ts~~ | ~~`shouldRunDreamCycle` / `runDreamCycle(state)` / `phaseReflection` / `phaseEmergence`~~ | **已删除（2026-12-01）**。原为梦境反思+涌现两相（产出 ThoughtEntry 写 thought.md），同样是模板拼句；真实的记忆固化/弱记忆淘汰本就已移交 `anima/dreamer.rs` / `anima/soul.rs::should_archive`（2026-09-22），本次删除的是残留的伪造内容生成部分 |
| entropy.ts | `calculateDaysSince` / `applySessionGap` | 会话间隔效应（疏远衰减 + guard 回暖）。**2026-12-01**：去掉对 `mirror.beliefs` 的信念衰减逻辑（mirror.ts 已删） |

### Live2D 域

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `Live2DManager`（class） | PixiJS 场景与模型加载/动作调度/口型独立通道；`loadModel` 带**世代令牌**（`clearModel` 递增 → 被取代的在飞加载自动作废） | Live2D 视图 | live2dPreflight、live2dSdk |
| `InteractionMotionController`（class，live2d/interaction-motion.ts） | 程序化头/身/眼微动：wrap `internalModel.updateFocus`，在库 updateFocus 之后以低权重 `add` 叠加 ParamAngleX/Y/Z、ParamBodyAngleX、ParamEyeBallX/Y（物理 INPUT 参数，写于 physics.evaluate 之前）；眨眼按 `Groups.EyeBlink` 归属让位/兜底 | Live2DManager.loadModel | cubism core（物理） |
| **姿态层/状态层/参数直驱（2026-10-14 新，`live2d/` 下 8 个新文件）**：`PoseLayer`（pose-layer.ts）| 由 `InteractionMotionController.onUpdateFocus` 每帧 `apply(dt,state)`（**同一挂载点、同一 `addParameterValueById` 叠加写法，不是平行系统**）：心境→通道（`posture-map.ts` 纯函数 `mapPosture`/`mapActivity`/`resolveActivity`/`easeToward`，幅度 ≤ `CHANNEL_CAPS`）→ 按模型**实际** min/max 折算；缺参数静默跳过（以 `_parameterIds` 表为准，**绝不对未知 id 调 `getParameterIndex`**——它登记「不存在参数」并返回 ≥count 的索引而非 -1）；Cubism 2 整体停用；`drive()` = live2d_act parameter 执行体（`param-direct-drive.ts`：钳制/缓入缓出/自动释放/≤8 并发）；`getCatalog()` = list 的参数清单（.cdi3.json 可读名，`FileReferences.DisplayInfo`） | `InteractionMotionController`、`useBodyAct`（kind=parameter）、`HubView` reply-current | `param-policy.ts`（`checkParam` 判据：非法 id/Cubism2/未知/物理 Hair|Bust/EyeBlink 声明→眼开闭让位/LipSync·motionsync3·动作曲线·说话→嘴开合让位/表情 Overwrite 避让）、`pose-context.ts`（WeakMap 登记：表情源 + 姿态层，避免改 Live2DManager）、`posture-store.ts`、`posture-feed.ts` |
| `loadLive2DSDK`（live2dSdk.ts） | **按需**幂等动态注入 `<script src=BASE_URL/live2dcubismcore.min.js>`（模块级 `inFlight` 去重，已存在全局直接 resolve，10s 超时）；失败/超时/未注入全局变量仍 `resolve()`（R6.1.3 降级，失败时清掉脚本可重试），原因经 `getSdkFailureReason()` 留存。**必须排在 `import('@/core/Live2DManager')` 之前**（cubism4 模块求值期守卫） | useLive2D（`ensureManager`）、ModelSettings（导入截帧） | pixi-live2d-display |
| `preflightModelSettings(...)` / `validateModelPackage(...)` / `detectModelVersion(json)` / `isJunkPackageEntry(path)` / `selectModelEntry(files)` / **`resolvePackageRef(entryPath, ref, fileList): string \| null`** / **`isValidMoc3Header(bytes): boolean`**（live2dPreflight.ts） | 加载前预检：必要文件（Moc/Textures）缺失抛 ESSENTIAL_MISSING（含精确文件名），非必要（Physics/Pose/Expressions/Motions）缺失降级剥离；ZIP 导入期包校验（导入即失败优于运行时黑屏）；Cubism2/4 版本判定；**ZIP 条目筛选**：跳过 `__MACOSX`/`._*`/`.DS_Store`/`Thumbs.db`，首个真实 `.model3.json`（或 `.model.json`）获胜，入口目录按归一后的 `\`→`/` 解析。**`resolvePackageRef`** 是 C-2a `has()` 的抽取：返回**原始 zip 条目名**（保留大小写/分隔符，供 `zip.files[name]` 索引），原始形态优先、百分号解码次之、非法 `%` 不猜、同路径先出现者胜；`validateModelPackage` 的 `has()` 即 `!== null`。**`isValidMoc3Header`**（C-2b）只比前 4 字节 ASCII `MOC3` + 长度 ≥ 4，不验版本字节（与运行时 `isValidMoc` 等价） | Live2DManager、模型导入 | HTTP/ZIP |
| `MotionAliasStore`（class） | 动作重命名持久化（经 ConfigManager 存 yeli_rust.json） | 动作编辑 UI | api/motion |
| `ParameterRegistry`（class + registry 单例） | 参数定义注册表（text/range/select/boolean 四型 ParamDef） | 设置面板 | — |
| **`starMapTokens.ts`（新文件，2026-10-23，批 262 刀四）**：`readStarMapTokens()` / `StarMapTokens` | **星图 CSS Token 的唯一读取点**（`--starmap-bg` / `-focus` / `-node-pos` / `-node-neg` / `-edge` / `-archived` / `-constellation`，各带暗色兜底值）。**为什么独立成文件**：`useStarMap.ts` 早已破 800 行线、被 `scripts/file-size.test.mjs` 棘轮盯着（"破线上限的文件只能不变或变小"），而刀四要给它加"删除记忆必须先确认"的 P0 门——**加不进去就先搬一块出去**。搬的是这块纯读 token（无响应式、无 canvas、无副作用，只有一次 `getComputedStyle` 与一张默认值表）；**缓存仍由调用方持有**（`useStarMap` 主题切换处 `cachedTokens = null` 重建缓存），本模块**不缓存**（缓存放这里会让主题切换拿不到新值） | `useStarMap.ts::cacheTokens` | `getComputedStyle` |
| `starMapRender.ts`：`nodeRadius` / `drawNode` / `filterEdgesForLOD` / `createEdgeLodFilter` / **`DEFAULT_LOD_THRESHOLDS`** | 记忆星图渲染：节点配色（**改由 `memoryColor.ts` 提供**）+ LOD 快速路径；边裁剪（`lod[1]` 档 strength≥0.6；`lod[0]` 档每节点 top-8）；裁剪结果缓存工厂（平移/缩放帧零 sort）。**2026-09-22 签名变化**：`filterEdgesForLOD(edges, activeSet, lod?)` 与 `createEdgeLodFilter()` 返回的函数均新增**第 3 参 `lod: readonly [number, number]`**（缺省回落 `DEFAULT_LOD_THRESHOLDS = [800, 2000]`）；**删除**导出 `LOD_ULTRA` / `LOD_HI`（以及随配色公式迁出的 `CB_POS_HUE` / `HUE_POS_BASE`）——原先节点侧自造的另一套阈值（1000/2000）已与边侧**收敛到同一组配置值** | StarMap 视图 | `memoryColor.ts`、Canvas |
| **`starMapHitGrid.ts`（新文件，2026-12-09 大文件拆分 Step 2）**：`createHitGrid` / `rebuildHitGrid` / `hitTest` / `cellKeyFor` / `clampCell`、`createNodeIndex`、`rebuildAdjacency` / `constellationFor`、`mergeGraphPages`、`reprojectLayout`、`applyTimeline`、`nodesInRect` / `nearestInDirection` / `pointInRect`、`cfgNumber` / `cfgBool` / `cfgLod`、`STAR_MAP_CONFIG_KEYS` / `normalizeStarMapConfig` 与 `anima.starmap.*` 默认值、`EDGE_MIN_STRENGTH_DEFAULT` / `CULL_MARGIN` | 星图空间索引与图/配置纯函数（自 `useStarMap` 拆出，无 Vue 依赖）。命中网格、id→下标索引、邻接表等**状态容器由调用方持有**，按参数传入、本模块只做计算与就地重建。`normalizeStarMapConfig(key, raw)` 返回 `{field, value, effect}`（越界/类型错按守卫回落默认），ref 写入留在 `useStarMap` | `useStarMap`、`useStarMapInput`、`starMapCanvas` | `starMapRender`（半径/LOD 默认值） |
| **`starMapCanvas.ts`（新文件，2026-12-09 大文件拆分 Step 2）**：`drawStarMapFrame` / `StarMapFrame`、`createRippleState` / `buildRippleRings` / `addRipple` / `drawRipples`、`toWorld` / `zoomAt` / `fitCamera` / `positionBounds` / `viewportNearContentEdge`、`syncCanvasSize` / `canvasPoint` | 星图 Canvas2D 帧绘制（底色 → 边 → 节点/焦点环/星座微光 → 16ms 预算检查 → 涟漪 → 框选 → 加载提示/「加载更多」按钮）、涟漪队列推进、相机计算。调用方每帧传入快照（相机、节点、边、高亮/星座状态、`StarMapTokens`），不持有 ref。**超预算提前退出时返回 `budgetExceeded`**，调用方保留上一帧按钮命中区（与拆分前顺序一致） | `useStarMap`（`draw` / 缩放 / 适配 / 自动翻页）、`useStarMapInput` | `starMapRender`、`memoryColor`（涟漪色相）、`starMapTokens`（类型） |
| **`memoryColor.ts`（新文件，2026-09-22）**：`memoryOrbColor(input)` / `MemoryColorInput` / `MemoryOrbColor` + 色相锚点常量 | **记忆配色公式的唯一来源**（`docs/记忆系统.md` §13.6 / 第 10.2 步 `MemoryOrb`）。纯函数、无 Vue 依赖、无副作用：`{valence, arousal, retention, colorBlind?}` → `{hue, sat, light, alpha}`。**为什么独立成文件**：同一套公式原本被**逐字抄了两份**（星图 `starMapRender.ts::drawNode` 与设置页 `SettingsView.vue::memoryOrbStyle`），而 §13.6 把「星图和列表里同一条记忆是同一个颜色」称为**视觉一致性的底线**——两份手抄**实际已漂移**（列表 lightness `60`、星图 `55`，差 5 个亮度点，肉眼可辨）。收敛后取 **60**（`MemoryOrb` 是文档指定参照物），并把**色盲分支**（`CB_POS_HUE=210` / `CB_NEG_HUE=30`）一并纳入，使列表 orb 首次获得色盲友好。**规格约束**：hue/sat/alpha 三个公式**禁止另改**（`docs/anima-design/v1.3.md:333` 明文「常量公式，不进配置」）——本模块是**公式的落点**，不是可配置项；配置里只有开关 `colorBlindSafe` 能切分支，无任何数值可调 | `starMapRender.ts::drawNode`、`SettingsView.vue::memoryOrbStyle`、`starMapCanvas.ts`（涟漪描边取色相锚点；2026-12-09 前在 `useStarMap.ts`） | — |

修改记录（2026-10-22，批 248）：ZIP 导入补条目筛选与路径归一。macOS 打包的 `__MACOSX/._Haru.model3.json` 影子条目与真实入口同后缀、内容为资源叉二进制，而旧选入口逻辑「后命中者覆盖」⇒ 解析影子必失败；`isJunkPackageEntry` 按名字过滤 `__MACOSX` 段、`._*`、`.DS_Store`、`Thumbs.db`，`selectModelEntry` 取首个真实入口。`validateModelPackage` 的 `entryPath` 先做 `\`→`/` 归一，修复 Windows 归档下嵌套入口被误判为空目录、引用全缺的问题。回归：`tests/unit/core/live2dPreflight.test.ts` 30 例（+7）。
修改记录（2026-10-14）：**Live2D 姿态层 + 状态层 + 参数直驱**（遵循 `docs/Live2D标准参数参考.md` 约束 1–9）。新增 `posture-map.ts` / `param-policy.ts` / `param-direct-drive.ts` / `posture-store.ts` / `posture-feed.ts` / `pose-context.ts` / `pose-layer.ts`；`interaction-motion.ts` 内最小接线（创建/销毁 `PoseLayer`、帧尾 `apply`、`getPoseLayer()`、`setState` 触活动、busy+idle 复用既有 `work` 专注姿态、既有眨眼兜底在曲线占用时让位）；`expression.ts` 构造/销毁时登记/注销表情源（供避开 Overwrite）。**Live2DManager.ts 零改动**（file-size 棘轮 1043）。状态层**复用**：`agent://state`（tool_calling→busy）、`orchestrator://task-status-changed`（委托任务→busy）、`anima://rhythm-state`（睡眠阶段→sleepy）、既有 `InteractionState`（thinking 凝视/speaking 摆动已有，不重复写）、既有 `setWork`；新增事件仅 `anima://posture`。真机视觉未验证（见账本 §7.285）。测试：`tests/unit/live2d/{posture-map,param-policy,param-direct-drive,posture-store,pose-layer}.test.ts`。

修改记录（2026-09-12）：模型加载链路四项修复（P0 并发 + P1 延迟 + 两处 P2）。
① **P0 并发加载（`Live2DManager.loadModel`）**：新增世代令牌 `loadToken`——`clearModel()` 递增，`loadModel` 在「预检后」「`Live2DModel.from` 后」「catch 段」三个检查点比对，被取代的旧加载就地退出（已创建的模型 `destroy` 后丢弃、失败的错误静默忽略，不广播 `MODEL_LOAD_ERROR`）。修复的缺陷：`clearModel()` 发生在各自第一个 `await` 之前，快速连点两个模型（settings 每次点选都 emit `MODEL_CHANGED`，hub 监听器各起独立异步链）时两次加载互相躲过对方的清理 → 后 resolve 的当上 `currentModel`，先 resolve 的成为 stage 子节点却无人持有引用 → `clearModel` 永远清不到它（显存翻倍 + 双模型叠加），且两次都 emit `MODEL_LOADED`（UI 显示 ready、无报错）。
② **P1 预检探测并发化（`live2dPreflight.ts`）**：`preflightModelSettings` 的引用探测由「逐项串行 `await exists()`」改为一次 `Promise.all` 波次（URL 经 `Set` 去重、结果存 `Map` 供同步判定），30+ 引用模型的预检从 30+ 次串行往返压到约一次。代价：必要文件缺失时也会多发一轮非必要探测（并发，约一个往返），错误信息与降级剥离逻辑逐字不变。
③ **P2 `clearModel()` 清 `_lastModelUrl`**：否则删光模型/切空态后若发生 WebGL 上下文丢失-恢复，`webglcontextrestored` 会拿旧 URL 重载已被 `DeleteModelDir` 删掉的模型 → 必然 `MODEL_LOAD_ERROR` → hub 黑屏。④ **P2 动作预加载定时器**：`preloadMotions` 的 `setTimeout` 句柄入 `preloadTimer`，`clearModel` 清理 + 回调内校验 `motionManager` 未变（2s 内换模型的预取不再对旧 manager 空跑）；`Live2DManager` 装载失败时附上 `getSdkFailureReason()`（SDK 降级 resolve 的真因此前被"Pixi渲染引擎错误"吞掉）。
验证：vitest 628 过（新增 4 例并发/清空 + 1 例预检并发）/ vue-tsc 0 错 / npm run build 通过。新增守卫已用「临时关掉检查点」对照验证可失败（非空测试）。

修改记录（2026-09-21）：Live2D 模型/剪影不可见的双根因修复（`interaction-motion.ts`，隔离探针逐层定位）。
① **P0 方法脱离接收者**：`onUpdateFocus` 曾写 `const add = this.internal.coreModel.addParameterValueById` 再裸调用——`addParameterValueById` 是原型方法，裸调用 `this === undefined` → 抛 `Cannot read properties of undefined (reading 'getParameterIndex')`。该异常发生在 updateFocus（模型 `update()` 的渲染帧内）→ **整帧渲染中断**，表现为节点 visible/renderable/bounds 全正常但零像素。修复：保留对象引用 `const core = this.internal.coreModel`，以方法调用语法逐个写入。
② **P0 帧时钟字段不存在 → NaN 污染物理**：`onUpdateFocus` 读 `internal.deltaTime/elapsedTime`——这两个字段挂在 **Live2DModel 显示对象**上（cubism4.es.js 4832-4833 初始化、4940-4941 累加），**Cubism4InternalModel 上不存在**（单测替身有、真模型没有）→ `undefined/1000 = NaN` → sample() 全部输出 NaN → `addParameterValueById('ParamAngleX', NaN)` → **物理输入污染 → 全部变形器塌缩** → dynamicFlags 冻结（IsVisible=7/269、VertexPositionsDidChange=0/269）、蒙版 pass 因顶点无变化全部跳过（蒙版纹理保持 clearColor 白）→ 蒙版 drawable 全灭 + 仅余水印碎片（0.36% 像素）。此前 NaN 审计未命中：帧尾 `loadParameters()` 会把 JS 可见参数还原，NaN 只存在于评估瞬间。修复：`readClock()` 三级回退——测试替身的 internal 字段 → Live2DModel 真字段 → performance.now 自有时钟（封顶 100ms）；写入前增加**非有限值防御**（任一值 NaN/∞ 即归零本帧并跳过写入）。
诊断方法论（全链路取证沉淀）：产物层可复现的最小证据链 = 「像素扫描 + ASCII 热力图」直接看画布画了什么 → `drawables.dynamicFlags`（bit0=IsVisible / bit1=VertexPositionsDidChange）区分「核心评估死」vs「渲染管线死」→ 挂钩 coreModel.update 计数/抓异常确认评估是否在跑。注意事项：① 对 PIXI 已持有上下文的 canvas 再调 `getContext()` 会杀死标签页，GL 状态改读 `renderer.gl`/`renderer.context.webGLVersion`；② 同页多次加载 4096 纹理模型会耗尽 GPU 进程（探针须一次一页一层）；③ 手工路径探针若未激活 autoUpdate（window.PIXI 未注入），updateFocus 包装从不执行，会**假阴性通过**——对照实验必须把「每帧更新真的在跑」作为前置断言。
验证：vitest 830 过（全量，含 interaction-motion 18 例）/ vue-tsc 0 错；产品路径探针复测：手工布局 7.49%（基准 7.51%）、IsVisible=213/269、内容 bbox 覆盖完整角色。

### 技能与模型注册

修改记录（2026-09-11）：文件源技能列表改由 Rust 提供。`loadSkillFiles` 不再经 fs 插件扫描技能目录，改调 `list_skill_files`（yeli-core `skill_tool.rs` 的 `aggregate_skills`，与 `skill` 工具同一实现）；`scanSkillDir` / `makeFileSkill` / `loadAllSkills` 随之删除（前两者被 Rust 取代，后者已无调用方）。起因：`~/.agents/skills` 不在 capability scope 内 → `fs.exists` 抛 forbidden path，而抛点无 per-root 隔离、最外层 catch 直接 `return []`，导致设置页列表**每次开页恒为空**。

同日第二笔（死代码清理）：本地 skill 遗留簇 `loadLocalSkills` / `saveLocalSkills` / `migrateLegacySkills` / `LegacySkill` / `STORAGE_KEY` / `DEFAULT_META` 全库零调用方（`loadAllSkills` 是唯一入口），已删除；副本见 [docs/removed-20260911-skill-legacy-cluster.md](../../docs/removed-20260911-skill-legacy-cluster.md)。该簇使用的 `yeli_agent_skills_v2` 暴露出一处跨边界键漂移（`skill_evolution.rs` 与之同键，而 UI 实际读写 `skills.list`），**已同批修复**。

同日第三笔（技能配置键收敛）：本文件导出 `SKILLS_LIST_KEY` / `SKILLS_FILES_KEY` 两个常量（与既有 `SKILL_DIRS_KEY` 同列），`useChatConfig` / `SkillSettings.vue` / `ChatView.vue` 一律引用，不再写字面量；Rust 侧对应常量在 `skill_tool.rs`（`pub`，技能域单一真相源），由 `config_tool.rs` 与 `skill_evolution.rs` 引用。跨端一致性由 `drift_guard.rs` 的两个测试守护。详见该删除记录的「修复（已实施）」。

| 函数 | 作用 | 上游 | 下游 |
|------|------|------|------|
| `parseSkillFile` / `buildSkillFile`（SkillManager.ts） | .md ↔ AgentSkill（YAML frontmatter：name/description/category/tags/priority/trigger）；**仅导入/导出路径使用**（FileReader 读入、写回 .md） | 设置页技能管理 | — |
| `agentsHomeSkillsDir` | `~/.agents/skills`（agentskills.io 跨厂商惯例，npx skills add -g 安装位置）；仅用于设置页展示该源路径（走 path API，不涉 fs 权限） | 设置页技能管理 | path |
| `loadCustomSkillDirs` / `saveCustomSkillDirs` | 用户自定义技能目录（ConfigStore skills.dirs，与 Rust skill_tool 同源 key） | 设置页 | api/config |
| `loadSkillFiles` | 调 Rust `list_skill_files` 取多源技能列表（主目录 + 插件 + ~/.agents/skills + 自定义目录）并映射为 AgentSkill——**聚合与解析全在 yeli-core skill_tool.rs，设置页所见 = LLM 所见** | 设置页技能管理 | api/skill |
| `promoteFileSkill(skills, fileSkill)` → `{ skills, outcome: 'created' \| 'already' }` | 文件源 → 本地可编辑副本，**幂等**：本地清单已有同名（`trim()` 比）时**原数组返回**并给出 `already`。副本固定 `source: 'local'` / `enabled: false`（转成本地 ≠ 立刻注入）/ `filePath: undefined`。纯函数，**不改入参**（就地 push 会直接改掉调用方的 ref，`persist()` 时机失控）。存在理由见 §7.273：旧实现无条件 push ⇒ 重复点击落下两条同名 ⇒ `chatRequest.ts:109` 把同一段 SOP **注入两遍** | 设置页技能管理（`onPromoteFile`） | — |
| `hasLocalTwin(skills, fileSkill)` | 「本地清单里是否已有同名副本」——**按钮的显示与转化的判据共用这一条规则**（一边说"没转过"、一边拒绝再转，用户就得到一个看着能点、点了没反应的按钮）。只认 `source === 'local'`：文件源里的同名不挡转化（两个来源本就并存） | SkillSettings 模板（派生按钮文案）+ `promoteFileSkill` | — |
| `listSkillFiles`（api/skill.ts） | `list_skill_files` 直连 command 薄封装（非 rpc_handler 通道；ACL 仅 settings 窗口 `allow-list-skill-files`） | loadSkillFiles | Tauri command |
| `smartFilterSkills` | 注入筛选：enabled 按 priority 排序，trigger 命中提权，高优（≥70）且匹配优先 | chatRequest | — |
| `buildSkillPrompt` | system prompt 注入文本 | chatRequest | — |

### 设置页开关依赖：settingsGates.ts（2026-09-14）

| 函数 | 作用 |
|------|------|
| `perceptionGates(state)` | 「环境感知」节各设置行此刻是否可用（= 其全部祖先开关为开） |
| `spontaneousGates(enabled, perceptionEnabled)` | 「自发想念」节各子项是否可用 |

**职责**：把「常规设置」页的**父子开关依赖**收敛为一处纯函数真相源，`SettingsView.vue` 模板的 `:disabled` 只消费它的输出，禁止在模板里手写 `!a || !b`。

**为什么需要**：依赖关系是 **Rust 读取点的镜像，只能读 Rust 才知道**——前端键名看不出层级。三处非显然的结论：

| 结论 | 依据（Rust） |
|------|-------------|
| 关怀（`perception.care.*`）是**主动观察**的下级，不是感知总开关的下级 | 规则引擎整体位于 `session_loop/perception/snapshot.rs` 的 `if cfg.proactive {`（:499）内，关怀事件唯一生产者 `score_and_submit`（内含 `care_enabled` 判定，:999）就在这个块里 —— 主动观察关 → 关怀零事件 |
| `窗口标题`（`foreground_window.title_mode`）是**感知前台应用**的下级 | snapshot.rs L1 隐私分级：`fg_enabled` 关则连进程名都不使用 |
| `想念贴合当下`（`spontaneous.perceiveGrounding`）是**跨节**依赖 | 它注入的是 `build_environment_block` 的脱敏摘要；感知关 → 快照为空 → 摘要无内容 → 开关为 true 也等于没开 |

**语义要点（易错）**：每个键 = **对应那一行设置是否可用**，不是"那个开关的值"。所以 `proactive` 为**关**时 `gates.proactive === true`（该行仍可点，否则关了就再也开不回来），它**当前的值**对下级的约束体现在 `quietHours` / `moodLink` / `care` 上。测试 `tests/unit/core/settingsGates.test.ts` 对这两类语义分别锚定。

调用关系：`SettingsView.vue` 的 `perceptionGate` / `spontaneousGate` 两个 `computed` → `perceptionGates` / `spontaneousGates` → 模板 `:disabled`（含透传给 `PerceptionCareSettings` 的 `disabled` prop）。**改动任一侧必须同步另一侧**。

### 依赖注入接口（core 可测性的关键）

| 模块 | 作用 |
|------|------|
| `ipc/`：`IpcBridge` 接口 + `TauriIpcBridge` 实现 + `getIpcBridge`/`setIpcBridge` | core 层对 invoke 的抽象（setIpcBridge 仅测试用注入 mock） |
| `fs/`：`IFileSystem` 接口 + `TauriFileSystem` 实现 + `getFileSystem`/`setFileSystem` | core 层对文件系统的抽象（同上） |

### 杂项

| 函数 | 作用 |
|------|------|
| `getErrorMessage(err)`（errors.ts:27） | 任意异常 → **用户可见**文案的唯一归一化：`Error` 取 `message`、字符串原样、`ErrorPayload` 形状取它的 `message`（`retryable === true` 追加「（可重试）」）、其余尽力序列化 ⇒ **不许产出 `[object Object]`**。⚠️ 它是 `errorSinkRatchet` 门禁的正面写法：就地 `String(e)` / `${e}` / `JSON.stringify(e)` 会把后端两批脱敏工作做的中文摘要销毁成 `[object Object]`（Tauri 命令的失败在网络上就是普通对象），那些形状按文件登记在 `tests/unit/errorSinkRatchet.test.ts` 的 `CEILINGS` 表里、只减不增。2026-10-22 批 254 起 Agent 工作空间 11 处写操作失败弹窗也走它 |
| `ensureRenderer` / `renderMd` / `highlightCode` / `hasLanguage` / `escapeHtml`（markdownRenderer.ts） | Markdown 渲染管线：gfm+breaks → DOMPurify 消毒；代码高亮带缓存 + 护栏（未就绪/超限/异常 → HTML 转义兜底）；`escapeHtml` 自 2026-11-24 起导出，`MessageBubble.vue` 流式未知语言围栏分支复用同一份（原先组件内有逐字副本） |
| `WINDOW_LABELS` / `WindowLabel`（windowLabels.ts） | 8 窗口 label 常量与类型 |
| `WINDOW_SIZES` / `PHI`（windowSizes.ts） | 黄金比例窗口尺寸表 |
| `beginClearAllInFlight` / `endClearAllInFlight` / `reloadOrDefer`（clearAllInFlight.ts） | 设置窗「清除全部数据」的在飞标记（2026-10-22 批 252，38 行，无 DOM / 无 IPC）。`reloadOrDefer()` 是 `config://changed {key:"*"}` 唯一允许的整窗刷新出口：在飞时**延后**并记「欠一次刷新」，`endClearAllInFlight()` 回传期间是否压掉过广播 ⇒ 调用方补刷。存在理由：Rust `ConfigManager::clear_all()` = `commit("*")`，而 `commit()` 在**返回响应之前**就 emit（`config.rs:353` 早于 `:363`）⇒ 立刻 reload 会把「清 5 张前端表 + 半清通知」那半截流程连同文档一起拆掉 |
