# 08 · 插件 · Shell · IM · A2A

四个横切子系统，均在 `yeli-core`。

## plugins/ — 本地插件宿主

自有插件系统（区别于 MCP）：Node.js 后端进程 + NDJSON 协议。

| 文件 | 职责 |
|------|------|
| `manager.rs` | **`PluginManager`**：安装（复制到 `{appData}/plugins/<id>`）、审批、启停、卸载（关进程+删目录+撤授权）、`load_all`（启动时加载已启用且权限齐全的插件，含子进程 spawn + NDJSON 握手）、`shutdown_all` |
| `host.rs` | 插件宿主：后端进程生命周期、NDJSON 消息泵 |
| `protocol.rs` | 进程协议（camelCase `inputSchema`/`dangerLevel`，对齐 MCP 约定）|
| `manifest.rs` | manifest.json 解析与校验 |
| `permission.rs` | 权限模型与审批 |
| `registry.rs` | **`ToolRegistry`**：全部工具源单一真相源——`BuiltinProvider`（优先级 0）+ `PluginProvider`（优先级 100）；stream 注入与 `runtime/agent_loop.rs` 分发都走它 |
| `builtin.rs` | `BuiltinProvider`：内置原子工具提供者（路由 `execute_builtin_tool` 覆盖范围 = TOOL_CATALOG builtin=true）|
| `types.rs` | 插件类型定义 |

插件还能通过 `PluginTurnHookBridge` 桥接进 `TurnHookRegistry`，订阅 `turn.stop` / `turn.after_agent` 事件（可阻断回合收束/强制停止）。

### 工具三源路由

```mermaid
flowchart LR
    subgraph REG["ToolRegistry（工具源单一真相源）"]
        BP["BuiltinProvider<br/>优先级 0（TOOL_CATALOG）"]
        PP["PluginProvider<br/>优先级 100"]
    end
    subgraph TR["ToolRouter（runtime，请求级路由表，按 request_id 登记）"]
        R1["builtin 直连"]
        R2["MCP server 直连"]
        R3["plugin Dynamic"]
    end
    REG -->|"stream 注入段组装路由"| TR
    TR -->|"工具 schema 注入"| LLM["LLM"]
    TR -->|"agent_loop dispatch<br/>（优先查表，miss 回退 builtin）"| EXEC["执行"]
```

前端命令：`PluginList / PluginInstallFromDir / PluginApprove / PluginSetEnabled / PluginUninstall`；事件：`plugin://changed`、`plugin://log`。示例插件见 `plugins/example-echo/`。

## exec_runtime/ — 命令执行运行时与 PTY

`bash` / `shell` / `exec_job` 工具与终端面板的后端。三层：`ExecBackend`（Git Bash / PowerShell，**不再有 cmd**）/ `ExecPolicy`（单程序白名单免确认）/ `ExecSessionState`（持久 cwd）；由配置键 `exec.backend` 选择后端并互斥注入工具。

| 文件 | 职责 |
|------|------|
| `backend.rs` | **`ExecBackend`** trait + `GitBashBackend`（默认）/ `PowerShellBackend`；Git Bash 探测；`resolve_backend_kind` 读 `exec.backend` |
| `policy.rs` | **`ExecPolicy`**：单程序白名单免确认快路径、「始终允许此命令」落盘校验 |
| `state.rs` | **`ExecSessionState`**：按会话持久 cwd（不持久环境变量）|
| `runtime.rs` | **`ExecRuntime`**：组合后端/状态/执行器/后台表，`run` 入口 + `job_*` |
| `marker.rs` | cwd marker 回收协议 |
| `executor.rs` | 命令执行器（超时转后台/30KB 头尾截断/GBK 回退解码/密钥环境变量清洗）|
| `background.rs` | 后台任务（前台预算超时自动转后台；kill 连进程树）|
| `pty.rs` | **`PtyService`**：PTY 终端会话（spawn/write/resize/kill/list/readFrom；输出流走 `terminal://output` 事件）|
| `truncate.rs` | 输出截断策略 |

另有 `shell.rs`（根级 `ShellManager`，旧的托管子进程，关机 kill_all）。

前端命令：`PtySpawn / PtyWrite / PtyResize / PtyKill / PtyList / PtyReadFrom`（迟到 attach / 断线恢复重放读取）。

## im/ — IM 通信线（Rust 侧）

| 文件 | 职责 |
|------|------|
| `ws.rs` | **`WsManager`**：QQ 网关受控 WebSocket。Rust 侧 URL 门禁——仅 wss + `api.sgroup.qq.com`/`sandbox.api.sgroup.qq.com` 主机白名单（替代 `@tauri-apps/plugin-websocket`，其 connect 权限无 URL scope → SSRF 面）。前端命令：`ws_connect(url, onMessage)` / `ws_send` / `ws_close` |

前端侧管线（`src/core/im/`）：Channel Adapter（QQ/微信）→ `messageDeduplicator`（持久化 TTL 1h）→ `ownerBinding`（Owner 绑定强制）→ `router`（IMRouter）→ AI 对话（带历史摘要 + Safe 工具子集）。安全：非 owner + delegation 关闭 = 静默忽略；速率限制 10 条/分钟/用户；日志脱敏（sanitize.ts）。微信会话过期自动重连（指数退避 3 次上限）。

⚠️ **owner 读取必须走 `imGetConfig`（Rust 结构体），不得走 `configGet`**：`im.qq` / `im.wechat` 命中 `config.rs` 的 `SENSITIVE_KEY_PREFIXES`，而 `rpc.rs` 读侧 `ConfigGet` 对敏感前缀一律返回 `Null`（写侧对这两个前缀有豁免、读侧没有——读/写门禁不对称）。走 `configGet` 会恒读回 `null` → `isOwner` 恒 false → router 把登录者本人的消息当「非 owner」静默丢弃（表现为手机能发消息、日志出现 `[im-router] Non-owner message received`、但永不回复）。同一门禁此前还使 `WeChatChannelAdapter.boot` 对 `im.wechat.baseUrl` / `im.wechat.contextTokens` 的 `ctx.get` 恒为 null —— 这三个键（含更早的 `syncBuf`）都是**前端自产自用、重启后需回读以恢复出站路由的运行时状态，而非用户配置的凭据**（值本就由前端从入站响应产生并写入，经回传面返回不增加前端已知信息量，R2.4.2 不受影响）。2026-09-11 已全部统一到 `getImChannelSecrets` 回传面（`sec.wechatSyncBuf` / `sec.wechatBaseUrl` / `sec.wechatContextTokens`），adapter 不再对 `im.wechat.*` 调用 `ctx.get`；**写入侧**不变，仍走 `ctx.persist` → `configSet`（该前缀写侧有豁免）。新增此类运行时状态字段时必须保证**始终序列化**（空态输出 `""` / `{}`，不得省略），否则前端读到 `undefined` 会静默丢恢复。配置状态面板（`IM_STATUS_CHANGED`）的唯一广播出口是 lifecycle：命令处理器（IM_START/STOP/RESTART）事后 emit、登录确认后 emit，渠道内部跃迁则经 `IMChannelAdapter.onStatusChange?`（可选方法）回调上报后由 lifecycle 转发——渠道不自行 emit（事件总线单一归属）。渠道侧状态赋值必须走集中出口（微信 `setStatus()`、QQ `gateway.setStatus()`），否则长轮询/心跳期间的 `connecting→connected` 恢复、断线重连成功将无人上报，设置页徽标会停在「连接中」。QQ 的 `'resuming'` 由 `toChannelStatus()` 归入 `reconnecting`（`IMChannelStatus` 只定义五态，UI 的 `STATUS_LABELS` 与 `.im-status.*` 只覆盖五态）。

`im_send` 工具（Confirm + 无条件确认门）让 LLM 可主动发 IM 消息。另有一个内部调用方：anima `spontaneous`（自发想念）直接调 `execute_im_send_tool` 分发 IM 路由消息——渠道/owner 白名单与限流全部生效，但不经 `runtime/agent_loop.rs` 的确认门（`dispatch_tool`）（设计依据见 [13 · 执行边界](13-安全模型.md)）。

## a2a/ — A2A HTTP 服务

跨应用/远端 Agent 协作（预留路线图项，已可运行）。因定位是"别人从网络调用夜璃"，服务默认绑 `0.0.0.0`，故 **2026-09-24 起鉴权是启用的前提**（此前无任何鉴权、无速率限制，而设置页展示 `http://localhost`）。

- 配置键（单一真相源 `a2a::KEY_*`，`src/lib.rs` 自启动路径共用同一组常量，不再各写字面量）：
  `a2a.enabled`（默认 false）/ `a2a.port`（默认 8420）/ `a2a.bind`（`lan` 默认 = `0.0.0.0`，`loopback` = `127.0.0.1`）/ `a2a.max_calls_per_day`（默认 200，**0 = 紧急刹车**）。
  访问令牌 **`a2a.token` 不在配置里** —— 存 keyring/DPAPI（`KeychainManager` + `TOKEN_ACCOUNT="a2a"`）。
  理由：`ConfigSet` 无 key 白名单且 `acl.rs` 放行 5 窗、`fs:scope` 的 deny 只覆盖已 allow `$APPDATA/**` 的 capability ⇒ 放 store 挡不住读写。前端因此**只能写不能读回**（`A2aConfig` 只回 `tokenSet: bool`，绝不回传令牌值）。
- Tauri 命令：`a2a_get_config / a2a_set_enabled / a2a_set_port / a2a_set_token / a2a_set_bind / a2a_set_max_calls`。
- **闸门位置是刻意的**：`enabled=true 且无令牌 ⇒ 拒绝启动`，判据在 `A2aService::start` 内部（`preflight`），**不在 command 层**——开机自启（`src/lib.rs`）是第三条调用路径，它失败时既不回滚配置也不广播状态，放在 command 层等于给自启动开一个无鉴权服务的口子。三条路径现共享同一判据。
- 端点：`GET /.well-known/agent.json`（Agent Card，**免鉴权**：发现端点、不含用户数据，且已在 `securitySchemes`/`security` 里声明需要 Bearer）+ `POST /`（含 `/a2a` 别名；JSON-RPC 2.0：message/send、tasks/send、tasks/get、tasks/cancel）。
- 鉴权实现：`Authorization: Bearer <token>`，scheme 大小写不敏感、**拒绝缺 scheme / 非 Bearer / 空令牌值**；常量时间比较（`constant_time_eq`，R2 零新增依赖）；失败 = HTTP 401 + JSON-RPC `-32003`。
- **请求体封顶 256 KiB**（`read_body_limited` 逐帧累加，判断在 `extend` **之前**）：`hyper` 不限制 body 长度，用 `collect().to_bytes()` 会把整个流先收进内存——那是在鉴权之外另开一条免鉴权 DoS 面。
- 预算与审计：`handle_send` 先查 `anima_llm_budget`（`scope="a2a"`，复用 `perception::store` 的 `llm_budget_allows`/`bump_llm_budget`，**不新建表**——新表必须同步 `repository.rs` 的 clear_all 清单），超上限返回 `-32005`；预算检查放在 `store_task` **之前**，否则被拒调用会留下永远 `working` 的僵尸任务。逐请求 `emit_log` 记录结果/字节/耗时/**对端地址**（accept 的 `remote` 此前被丢弃）。
- **安全边界**：消息只走活动 AI 引擎 + persona，**不注入任何工具**（`tools: vec![]` + `tools_curated: true`）。该属性现已有回归锁：`build_a2a_chat_request` 是纯函数，`a2a_request_never_carries_tools` 断言其 `tools.is_empty()`；另有 `real_http_requires_bearer_and_serves_agent_card_without_it` 走**真 TCP** 验证「缺令牌 401 → 合法令牌进到分发器 → 错令牌仍 401 → Card 免鉴权」。
- 端口上报：`spawn` 回传 `listener.local_addr()` 的**实际**端口（旧实现回传入参，`port=0` 时 UI 会拿到 0）。
- 优先级常量 `PRIORITY_REMOTE = 200` 预留给远端 Agent 适配器；权限 `a2a:connect`；工具命名 `a2a_<endpoint>_<tool>`。
- 关机：`A2aService.stop()` accept loop 退出 + 端口释放。
- ⚠️ 与 `wiki/08` 旧表述的更正：「启动失败自动回滚配置」此前**只对用户切换与改端口成立**；现校验上移到 `start()`，自启动路径失败仍只 `emit_log`（不回滚 `enabled`，下次启动会再试一次并再失败——这是已知取舍，非静默无鉴权服务）。

## 修改记录

| 日期 | 变更 |
|------|------|
| 2026-09-24 | **A2A 鉴权与暴露面收口**：新增 `a2a.token`（keyring）+ `a2a.bind` + `a2a.max_calls_per_day` 三个配置项与 `a2a_set_token/set_bind/set_max_calls` 三个命令（需同步 `build.rs` 与 `capabilities/settings.json`，权限名为 kebab-case）；`preflight` 使"启用必须有令牌"覆盖三条启动路径；Bearer 常量时间校验 + `-32003`；请求体 256 KiB 上限（修掉鉴权之外的免鉴权 DoS 面）；`anima_llm_budget` 记账 + `-32005`；逐请求审计含对端地址；`spawn` 改回传实际绑定端口；Agent Card 声明 `securitySchemes`；配置键提为 `a2a::KEY_*` 单一真相源（`src/lib.rs` 自启动不再写 `"a2a.enabled"` 字面量）。 |
| 2026-09-24 | 更正本文旧表述两处：①「启动失败自动回滚配置」仅对切换/改端口成立；②设置页与 `read_config` 的 `card_url` 都曾硬编码 `localhost`，现由后端下发 `listensOn`/`listenNote`，前端事件回调改为回读权威快照。 |

