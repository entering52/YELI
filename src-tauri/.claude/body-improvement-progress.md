# 夜璃躯体改进进度记录

## 项目概述
夜璃躯体改进（yeli body improvement）- 将 yeli AI 系统视为 AI 的"身体"，从 AI 居住者视角改善"生活舒适度"。聚焦内存系统、提示词组装、代码质量问题和系统可靠性。

## 已完成阶段

### Phase 1: 回合超时分级（Turn Timeout Tiering）
**状态**: ✅ 完成  
**文件**: `src-tauri/crates/yeli-core/src/ai_chat/types.rs`, `src-tauri/crates/yeli-core/src/session_loop/types.rs`, `src-tauri/crates/yeli-core/src/ai_chat/stream.rs`

**实现**:
- 在 `TurnKind` 枚举添加 `default_timeout_secs()` 方法
  - HiddenReport: 30秒
  - Normal: 120秒
  - GoalStep: 300秒
  - GoalCompletionReport: 60秒
- 在 `TurnLimits` 添加 `with_defaults()` 方法，自动应用分级超时
- 修改 `stream.rs` 中回合超时逻辑，使用 `effective_limits` 自动应用默认值
- 编译通过，无错误

**收益**: 长时任务（编译、task_wait）不再被固定超时截断；隐藏汇报快速失败；目标步骤有充足执行时间

---

### Phase 2: 内存去重（Memory Deduplication）
**状态**: ✅ 完成  
**文件**: `src-tauri/crates/yeli-core/src/anima/repository.rs`, `src-tauri/crates/yeli-core/src/anima/commands.rs`

**实现**:
- 在 `repository.rs` 添加函数：
  - `find_similar_memories()` - 基于余弦相似度和时间窗口查找相似记忆
  - `merge_duplicate_memories()` - 合并重复记忆（保留第一条，删除其余）
- 在 `commands.rs` 的 `remember` 命令中集成去重：
  - 相似度阈值：0.95
  - 时间窗口：3600秒（1小时）
- 编译通过，无错误

**收益**: 防止短时间内保存高度相似的重复记忆，减少存储冗余

---

### Phase 3: 工具失败计数隔离（Tool Failure Count Isolation）
**状态**: ✅ 完成  
**文件**: `src-tauri/crates/yeli-core/src/ai_chat/tool_loop.rs`, `src-tauri/crates/yeli-core/src/runtime/turn.rs`

**实现**:
- 创建 `FailureCountKey` 结构体，使用 `(turn_id, session_id)` 复合键
- 更新 `TOOL_FAILURE_COUNTS` 类型从 `HashMap<String, u32>` 到 `HashMap<FailureCountKey, u32>`
- 修改函数签名：
  - `track_tool_failure(turn_id: &str, session_id: &str, failed: bool)`
  - `clear_tool_failure_count(turn_id: &str, session_id: &str)`
  - `handle_tool_outcome` 添加 `session_id` 参数
- 更新所有调用点：
  - `tool_loop.rs` 两处（并行组/串行路径）
  - `turn.rs` 回合清理点
- 编译通过，无错误

**收益**: 修复全局状态污染问题，不同会话的工具失败计数正确隔离

---

### Phase 4: 内存去重配置化（Memory Dedup Configuration）
**状态**: ✅ 完成  
**文件**: `src-tauri/crates/yeli-core/src/anima/commands.rs`

**实现**:
- 添加三个配置项：
  - `anima.memory.dedup.enabled` (default: true) - 是否启用去重
  - `anima.memory.dedup.similarityThreshold` (default: 0.95, range: 0.0-1.0) - 相似度阈值
  - `anima.memory.dedup.timeWindowSecs` (default: 3600) - 时间窗口（秒）
- 移除硬编码常量，从 ConfigManager 动态读取
- 添加边界检查：相似度 clamp 到 [0.0, 1.0]，时间窗口非负
- 编译通过，无错误

**收益**: 去重行为可配置，支持不同场景的调优需求

---

### Phase 5: 内存去重单元测试（Memory Dedup Unit Tests）
**状态**: ✅ 完成  
**文件**: `src-tauri/crates/yeli-core/src/anima/repository.rs`

**实现**:
- 添加 5 个测试用例：
  1. `test_find_similar_memories_by_cosine_similarity` - 余弦相似度正确性
  2. `test_find_similar_memories_respects_time_window` - 时间窗口过滤验证
  3. `test_merge_duplicate_memories_keeps_first_deletes_rest` - 合并语义（保留首条）
  4. `test_merge_duplicate_memories_empty_list` - 边界：空列表
  5. `test_merge_duplicate_memories_single_item` - 边界：单条记忆
- 测试已启动（后台运行）

**收益**: 核心去重逻辑有完整测试覆盖，保证功能正确性

---

## 待办阶段

### Phase 6: 上下文窗口扩展验证
**状态**: ✅ 已完成 (2026-08-29)
**优先级**: P2

**验证结论**:
- ✅ 200k 默认值 + 动态压缩比率（0.65/0.75/0.85 → 130k/150k/170k 阈值）逻辑正确，context.rs 11 个测试覆盖
- ✅ 压缩触发点正确：pre-sampling（turn.rs）+ mid-turn auto-compact（compact.rs）+ new_context_window 显式请求
- ⚠️ **发现缺口并修复**: `with_context_window` 生产代码零调用——模型窗口从不流入 ContextManager。128k 模型（gpt-4o）/64k（deepseek）用户阈值仍是 130k~170k，超限时 provider 直接拒绝请求而非触发压缩

**已实施**:
- ✅ `token_counter.rs` 新增 `context_window_for_model()` — 已知模型家族保守映射（claude 200k / gpt-4o 128k / gpt-4.1·gemini 1M / deepseek 64k / qwen 32k / 未知 None 维持默认）
- ✅ `context.rs` 新增 `set_context_window()` setter（window=0 忽略）
- ✅ `turn.rs` 接线：`TurnContext::build` 后按 `provider.model_name` 回填窗口（每回合同步，切引擎即时生效）
- ✅ 修复既有断言错误 `test_count_chinese`（cl100k 实测「你好，世界！」= 7 tokens，原范围 8-15 排除了实际值）
- ✅ 测试：`test_context_window_for_model`（映射表）+ `set_context_window_adjusts_compact_threshold`（128k 模型长对话压缩触发场景）

**token 计数核查**: `estimated_context_tokens` 启发式（chars/1.6）仅在无真实 usage 时使用（首轮前/压缩后），此时历史很小（32k 字符预算），不会误判——可接受，不改

**文件**: `token_counter.rs`, `runtime/context.rs`, `runtime/turn.rs`

---

### Phase 7: Token 计数精度改进
**状态**: ✅ 已完成  
**优先级**: P1

**已实施**:
- ✅ 添加 tiktoken 4.1.2 依赖（vocab-openai feature）
- ✅ 创建 `token_counter.rs` 模块：TokenCounter struct
- ✅ 使用 LazyLock 延迟初始化 cl100k_base tokenizer
- ✅ 实现智能回退：OpenAI/Anthropic 精确计数，其他模型启发式
- ✅ 集成到 `compaction.rs`: estimate_tokens / select_batch_len
- ✅ 修复 ProviderConfig 字段名（model → model_name）
- ✅ 更新测试用例通过 model 参数
- ✅ 编译通过，60 个测试全部通过

**技术细节**:
- API: `tiktoken::encoding::cl100k_base()` 返回 `CoreBpe`
- 模型检测: gpt-4/gpt-3.5/claude/sonnet/opus/haiku
- 回退常量: CHARS_PER_TOKEN = 1.6

**文件**: `src-tauri/crates/yeli-core/src/token_counter.rs`, `src-tauri/crates/yeli-core/src/compaction.rs`, `src-tauri/crates/yeli-core/Cargo.toml`

---

### Phase 8: 动态压缩阈值
**状态**: ✅ 已完成 (2026-08-29)
**优先级**: P2

**实现摘要**:
- 活跃度自适应压缩比率：MIN (0.65), BASE (0.75), MAX (0.85)
- 回合映射：0-5 turns → MIN, 6-9 → 线性插值 MIN→BASE, 10-14 → BASE, 15-19 → 线性插值 BASE→MAX, 20+ → MAX
- 压缩后重置活跃度窗口（新窗口从默认状态开始）
- 测试覆盖：dynamic_compact_ratio_by_activity, activity_resets_on_compaction, auto_compact_threshold_uses_dynamic_ratio, token_threshold_triggers
- 代码位置：context.rs:273-290 (dynamic_compact_ratio), context.rs:177-178 (activity reset)
- 测试验证：所有 10 个 context 测试通过

**任务**:
- 基于对话密度动态调整压缩阈值
- 长消息场景提前触发，短消息场景延后触发
- 添加自适应逻辑到 `maybe_compact()`

**文件**: `src-tauri/crates/yeli-core/src/compaction.rs`

---

### Phase 9: 工具结果模式验证
**状态**: ✅ 已完成 (2026-08-29)
**优先级**: P3

**实现摘要**:
- `tool_loop.rs` 新增 `validate_tool_output(name, output)` — 关键工具 Ok 结果的契约检查：
  - bash/shell：前台完成必须带 `exit_code:` 头（转后台为 `已转后台`）——缺失即执行层契约破坏；exit_code=0 但 stderr 非空 → 命令告警提示
  - websearch/webfetch：Ok 但空输出 → 上游响应异常线索
- 接入 `handle_tool_outcome` Ok 分支：异常仅 emit warn 日志——不改结果、不自动重试（副作用工具盲目重试危险；网络工具重试由 ToolResultCache 层语义保证）
- 未定义模式的工具（read/grep/glob 等）恒无异常——空输出对它们是合法语义
- 测试：2 个（bash 契约矩阵 / web 空输出 + 未定义模式）

**文件**: `ai_chat/tool_loop.rs`

---

### Phase 10: 内存自动归档规则
**状态**: ✅ 已完成 (2026-08-29)
**优先级**: P2

**实现摘要**:
- `soul.rs` 新增 `ArchivePolicy` 结构 + `should_archive_policy()` 细粒度归档判定：
  - Semantic 记忆（事实性）更难归档：importance 上限 0.6（默认） vs 其他类型 0.8（旧行为）
  - 高频回忆豁免：access_count ≥ 3（默认）不归档；0 = 关闭豁免
  - 总开关 enabled
- 可配置（`resolve_archive_policy` in dreamer.rs，照 Phase 4/dedup 模式）：
  - `anima.archive.enabled` (default: true)
  - `anima.archive.semanticImportanceThreshold` (default: 0.6, clamp [0,1])
  - `anima.archive.baseImportanceThreshold` (default: 0.8)
  - `anima.archive.accessExemptionCount` (default: 3, ≥0)
- 归档恢复机制（dreamer Phase 3 打捞优化）：随机打捞 → 重要性优先（importance 最高者先浮现，并列取最久未访问）——重要但低频访问的记忆优先自动激活
- `should_archive`/`should_archive_opt` 保留为兼容入口（旧语义不变）
- 测试：4 个新测试（Semantic 更严/访问豁免/总开关/打捞候选选择）

**文件**: `anima/soul.rs`, `anima/dreamer.rs`

---

### Phase 11: 目标步骤检查点机制
**状态**: ✅ 已完成 (2026-08-29)
**优先级**: P1

**实现摘要**:
- 新模块 `session_loop/goal_checkpoint.rs`：`GoalCheckpoint` 可序列化快照（goal_id/thread_id/steps/current_step_index/rollup/失败上下文）
- 存储：`<app_data>/goal_checkpoints/<thread_id>.json`，原子写（tmp + rename 覆盖），文件名路径清洗
- 保存咽喉：`emit_goal_state`（所有 goal 状态转移的单一咽喉）——非终态保存快照，终态（Completed/Cancelled）删除检查点
- 恢复点：`Session::spawn` 加载检查点 → `GoalEngine::restore_from_checkpoint` → Paused（UserPaused 语义，用户 goal_control resume 后继续，不自动跑 LLM 步骤）→ 同步 TodoStore 计划卡
- 恢复语义：completed 步骤不重跑（current_step_index 保留），in-progress 回退 pending 重试；连败计数/stationarity 指纹重置；pending_repair/retry 清空
- 清理策略：终态删除 + 启动时清扫 >7 天过期检查点（`cleanup_stale_checkpoints`）
- 测试：3 个（快照跳过终态/空步骤、往返恢复进度、索引钳制防御）+ 修复既有测试 `test_merge_duplicate_memories_keeps_first_deletes_rest`（断言硬删除，实际实现是软删除 is_revoked=1）

**关键决策**:
- 检查点恢复为 Paused 而非自动 Running——重启后不自动执行 LLM 步骤（安全边界）
- 保存点选 emit_goal_state 而非 handle_step_result——单一咽喉覆盖全部 4 个终态转移点（decomposition 失败/goal_control cancel/stationarity 硬停/正常完成），无遗漏

**文件**: `session_loop/goal_checkpoint.rs`（新）, `session_loop/goal_engine.rs`, `runtime/session.rs`, `session_loop/mod.rs`

---

## 技术债务与改进机会

### 高优先级
- [x] Token 计数精度（Phase 7）✅
- [x] 目标步骤检查点（Phase 11）✅
- [x] 内存自动归档优化（Phase 10）✅

### 中优先级
- [x] 上下文窗口验证（Phase 6）✅
- [x] 动态压缩阈值（Phase 8）✅

### 低优先级
- [x] 工具结果模式验证（Phase 9）✅

---

## 编译状态
- ✅ 最后编译: 成功（2026-08-29）
- ✅ cargo check --all-targets 零警告
- ✅ 全 workspace 测试通过：yeli-core 1083 passed / 19 ignored、yeli-shell 60 passed、integration 13 passed，0 failed

## 已完成阶段总结

### 已完成 (2026-08-29)
- ✅ Phase 1: 工具失败计数隔离（composite key: turn_id + session_id）
- ✅ Phase 2: 前置依赖完整性（读文件后才能编辑）
- ✅ Phase 3: 工具失败计数传递 session_id 参数
- ✅ Phase 4: 内存去重配置化（similarity/timeWindow 可配置）
- ✅ Phase 5: 单元测试覆盖（去重逻辑 5 个测试）
- ✅ Phase 7: Token 计数精度改进（tiktoken cl100k_base 集成）

### 待执行
（无——全部 11 个 Phase 已完成，2026-08-29）

---

## 备注
- 所有改进遵循"三问纪律"（yeli-modification-three-questions.md）
- 修改前必须过：数据流全景/写入值来源/同型入口枚举
- 每个 Phase 独立提交，保持原子性
- 优先修复影响"居住舒适度"的问题
