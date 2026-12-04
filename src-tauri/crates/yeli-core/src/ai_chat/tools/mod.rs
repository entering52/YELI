// L3 Agent 核心 — 内置原子工具模块
// 职责: 内置工具分发（fs/bash/web/todo）+ 工具分类单一来源 TOOL_CATALOG
// 规则: R3.2.3 限制#34/#35, R8.6.4 限制#73
use crate::ai_chat::types::DangerLevel;
use tauri::Manager;

pub mod args_guard;
pub mod ask_tools;
pub mod bash_tools;
pub mod command_allowlist;
pub mod config_tool;
pub mod desktop_task;
pub mod float_window;
pub mod fs_tools;
pub mod goal_control;
pub mod im_send;
pub mod image_store;
pub mod live2d_act;
pub mod mcp_doc;
pub mod media_tools;
pub mod memory_tool;
pub mod path_gate;
pub mod read_image;
pub mod recall_tool;
pub mod screenshot;
pub mod shell_tools;
pub mod skill_tool;
pub mod speak;
pub mod sticker;
pub mod switch_mode;
pub mod task_tools;
pub mod task_view;
pub mod todo;
pub mod web_tools;
// 聊天式全工具巡检（仅测试）：模拟 agent 聊天回合驱动全部内置工具
#[cfg(test)]
mod tool_sweep;
#[cfg(test)]
mod tool_sweep_body;

/// 工具元数据 —— 全部工具分类知识的单一来源（2026-08-21，参照 dsh 单一注册表原则）。
/// 危险等级白名单 / 并行组分类器 / 汇报回合放行清单 / 闲聊集全部由此派生
/// （原先散落在 tool_danger_level 名称白名单、tool_loop::is_concurrency_safe、
/// stream::REPORT_TURN_SAFE_TOOLS、chat_tool_definitions 手拼名单四处）。
///
/// # 新增工具清单（2026-09-15 从 switch_mode 落地的实际路径反向整理）
///
/// 1. **本表加一行**（`TOOL_CATALOG`）—— 派生 danger / concurrent / report_safe / chat_tool
/// 2. **`builtin_tool_definitions()` 加一个定义**（模型看见的 schema）
/// 3. **`execute_builtin_tool` 加分派臂** —— 漏了则调用返回"未知内置工具"
/// 4. **`tool_sweep.rs` 登记 + 配套驱动用例** —— ⚠️ 两者必须**成对**，
///    详见该文件 `SWEPT_BUILTIN_TOOLS` 上方注释（2026-09-15 踩过：只登记不加用例
///    = 测试虚报覆盖，且 `sweep_covers_full_catalog` 发现不了）
/// 5. `confirm_gate_policy`：无条件门或不可 session grant 的工具必须登记。
/// 6. **快照测试**（会主动失败，属安全网而非漏点）：
///    `test_filter_builtin_tools_for_turn_matrix`（内置工具总数）、
///    `test_chat_tool_set_matches_legacy_composition`（闲聊/计划集）、
///    `test_report_safe_and_chat_tool_imply_safe_or_unconditional_gate`
/// 7. **准则同步** —— 若工具要写进运行准则（`ai_chat/harness_prompt.rs`），
///    把名字加进 `test_referenced_tool_names_exist_in_catalog` 的 `referenced` 清单
///
/// 消费方：
/// - `tool_loop::tool_danger_level` → danger（内置/回忆工具等级以本表为准，不信任前端声明）
/// - `tool_loop` 并行组分类器 → concurrent（批内并行 dispatch）
/// - 汇报回合收窄（stream 注入过滤 + tool_loop dispatch 拦截）→ report_safe
/// - `chat_tool_definitions`（AgentMode::Chat 闲聊集）→ chat_tool
/// - `plugins::builtin` 路由/claims → builtin（execute_builtin_tool 覆盖范围）
#[derive(Clone, Debug)]
pub struct ToolMeta {
    pub name: &'static str,
    /// dispatch 前危险等级兜底（前端 tools 声明缺失 danger_level 时 serde 默认 Confirm）
    pub danger: DangerLevel,
    /// 并行组：只读检索类——不写任何共享状态（fs/会话/任务表/配置）且无用户确认门
    /// （并行 dispatch 确认级工具会同时弹多个弹窗）。保守排除：screenshot（写 PNG
    /// 同名竞争）、shell_env（写会话 env）、todo/plan（状态写）、task_wait（等待语义）、
    /// skill（执行任意 skill 内容）、MCP/插件/未知工具（无法静态判定副作用 → 一律串行）。
    /// webfetch 是唯一 Confirm 级并行例外（无本地副作用）。
    pub concurrent: bool,
    /// 汇报型回合（HiddenReport/GoalCompletionReport）放行。
    /// 排除理由：todo/plan 是写操作且无用户确认（工具名不区分 action，todo complete
    /// 同样是写）；ask（无条件确认门→幽灵弹窗）；delegate_to_*（防隐藏回合递归委托）；
    /// bash/write/edit/apply_patch/webfetch/task_create/task_stop/task_update 均不放行。
    pub report_safe: bool,
    /// 闲聊模式（AgentMode::Chat）安全子集：全部 Safe 级轻量生活工具
    pub chat_tool: bool,
    /// 内置原子工具（execute_builtin_tool 路由范围）；false = 回忆工具
    /// （memory；history 为兼容别名不再注入，注入源 recall_tool_definitions，执行走专属通道）
    pub builtin: bool,
    /// 调度器级硬超时（秒）。0 = 自管超时（bash/shell 前台预算转后台、task_wait
    /// 等待语义、ask 确认门 30s）——调度器不包裹，工具内部有界。
    /// 2026-08-25 分级超时（参照 codex ExecExpiration 按调用参数分级的思路，
    /// 本项目按工具类型静态分级）：快检索 60s / 网络 150s / 记忆与图像 120s /
    /// 未知（MCP/插件）120s——取代统一 GROUP_CALL_TIMEOUT_SECS=120 的粗粒度兜底。
    pub timeout_secs: u64,
    /// 只读工具超时自动重试一次（读操作无副作用，可救回网络慢源抖动）；写/执行类永不重试。
    pub retry_on_timeout: bool,
    /// **工具级、与 args 无关、无逆操作**的静态标记（2026-09-18 新增，纯数据）。
    ///
    /// 语义边界（设计稿 §2.4）：只给「操作本身不可逆、且不依赖参数」的工具置 true。
    /// bash / shell / copy_files / apply_patch / write / edit **一律 false**——前者是**工具类别**
    /// （shell 跑 cargo test 与 shell 删文件不是同一种不可逆性），后者的不可逆性由**参数**决定
    /// （copy_files 的 move=true / apply_patch 的多文件 rename）。
    ///
    /// ⚠️ **本列不是 D4 的门集**：D4 的「每次必弹」名单定义在 confirm_gate_policy 里，且当前
    /// **只含 delete_file**（task_stop / bash_kill 是急停安全阀——「确认后才能停」是反模式）。
    /// 把本列当门集用 = **跨语义复用**：以后给本列加一条，弹窗面就会静默扩大。
    pub irreversible: bool,
}

/// 调度器级硬超时取值：快检索类（本地 fs / 任务表查询，秒级完成）。
pub const TOOL_TIMEOUT_FAST_SECS: u64 = 60;
/// 调度器级硬超时取值：网络类（webfetch/websearch，慢源 + 一次超时重试的余量）。
pub const TOOL_TIMEOUT_NET_SECS: u64 = 150;
/// 调度器级硬超时取值：记忆/图像/未知工具（MCP/插件，内部各有 30-60s 超时）。
pub const TOOL_TIMEOUT_SLOW_SECS: u64 = 120;
/// 自管超时标记（调度器不包裹）。
pub const TOOL_TIMEOUT_SELF_MANAGED: u64 = 0;

/// 工具元数据总表（内置 + memory/history 回忆工具；分类集合有迁移快照单测锚定，总数只由测试断言、不进生产逻辑）。
pub static TOOL_CATALOG: &[ToolMeta] = &[
    // ── 文件系统 ──
    ToolMeta {
        name: "read",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "write",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "edit",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "bash",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "grep",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "glob",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 文件系统批量 2（2026-09-13）：delete_file / copy_files / list_files ──
    ToolMeta {
        name: "delete_file",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: true,
    },
    ToolMeta {
        name: "copy_files",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "list_files",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── Web ──
    ToolMeta {
        name: "websearch",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_NET_SECS,
        retry_on_timeout: true,
        irreversible: false,
    },
    ToolMeta {
        name: "webfetch",
        danger: DangerLevel::Confirm,
        concurrent: true,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_NET_SECS,
        retry_on_timeout: true,
        irreversible: false,
    },
    // ── 待办/计划 ──
    ToolMeta {
        name: "todo",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "plan",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 任务管理 + 提问 ──
    ToolMeta {
        name: "task_create",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "task_list",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "task_get",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "task_output",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "task_stop",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: true,
    },
    ToolMeta {
        name: "task_update",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "ask",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        // 2026-09-15：对计划模式开放。计划档常用的就是"向用户确认方案"，而 ask 是
        // 该档位唯一的结构化提问通道；它本就是无条件门 + 不可 grant，开放不扩大
        // 静默授权面。闲聊档仍无（零工具契约）。
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 模式自我切换（2026-09-15）：计划档唯一的能力提升通道 ──
    ToolMeta {
        name: "switch_mode",
        danger: DangerLevel::Confirm,
        concurrent: false,
        // 汇报回合不得请求扩权——与 delegate_to_* 同理，防"汇报→扩权→再汇报"循环
        report_safe: false,
        // ⚠️ 命名易混：chat_tool = 属于 AgentMode::Chat（UI 标签「计划」）的工具集。
        // 所以这里 true **正是**"只给计划模式"，与闲聊/干活无关。
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── apply_patch / skill / memory_write / task_wait ──
    ToolMeta {
        name: "apply_patch",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "skill",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "memory_write",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: true,
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "task_wait",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── L2 goal_control（Safe；Normal/GoalStep 放行，汇报型回合由注入过滤收窄）──
    ToolMeta {
        name: "goal_control",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 新上下文窗口请求（codex new_context；写会话窗口标志 → 非并行组）──
    ToolMeta {
        name: "new_context_window",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── CUA 桌面任务入口：总开关与白名单即授权，不走确认门 ──
    ToolMeta {
        name: "desktop_task",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 自我配置 ──
    ToolMeta {
        name: "config_get",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "config_set",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "mcp_manage",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 批 225：MCP 工具说明按需拉取（注入面摘要化后，模型调研工具时取完整
    //    手册的只读通道；截断标记指路本工具）──
    ToolMeta {
        name: "mcp_doc",
        danger: DangerLevel::Safe,
        // 并行保守排除：cache miss 时写 McpToolCache + spawn server 进程
        //（并行组不变式：不写任何共享状态）
        concurrent: false,
        // 汇报回合不注入 MCP（P1-1）→ 无说明可拉，不放行
        report_safe: false,
        chat_tool: false,
        builtin: true,
        // 未知组（MCP/插件 120s）：cache miss 需 spawn server + tools/list
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        // 只读幂等（仅 tools/list，永不 tools/call）→ 超时自动重试
        retry_on_timeout: true,
        irreversible: false,
    },
    ToolMeta {
        name: "skill_manage",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // 自我进化提案的主人裁决（2026-11-27）：Safe + 闲聊集——主人在聊天里的回答就是确认；
    // “不替主人决定”由 skill_evolution/offer.rs 的 offered 闸确定性拦住，采纳前仍备份技能清单
    ToolMeta {
        name: "evolution_decide",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: true,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 多模态 + 屏幕感知 ──
    ToolMeta {
        name: "read_image",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    screenshot::META,
    float_window::META,
    live2d_act::META,
    speak::META,
    sticker::META,
    task_view::META,
    // ── 媒体生成（2026-09-24）：文生图 / 图生图 / 多图合成 ──
    // timeout 取 SELF_MANAGED 而不是 SLOW(120s)：真机实测单张图 10–26s，高画质
    // 可达数分钟，调度器的 120s 档会掐死生成请求（设计稿 R1/C1）。工具内部由
    // media::client 的 300s 档位自管有界，符合本标记的既有语义（bash/task_wait 同族）。
    // danger=Confirm 但**不进 confirm_gate_policy**（R7）：默认关闭 + 预算闸才是主门，
    // 加进无条件门族会破坏门语义并打红门家族快照。
    ToolMeta {
        name: "media_generate_image",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "media_edit_image",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    // 视频生成（2026-09-25）：一条工具承载文生视频/图生视频/首尾帧，差异由输入图张数判定。
    // timeout 同样 SELF_MANAGED，但机制与图像不同——media::video 在 90s 前台预算内轮询，
    // 超预算返回「已转后台」并继续跑（真机视频队列本来就慢，纯阻塞会撞 120s 那道墙）。
    ToolMeta {
        name: "media_generate_video",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── Shell 环境（2026-08-18）：会话 shell + 后台任务 + 会话 env ──
    ToolMeta {
        name: "shell",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SELF_MANAGED,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "shell_env",
        danger: DangerLevel::Safe,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "bash_output",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "bash_list",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    ToolMeta {
        name: "bash_kill",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: true,
    },
    // ── IM 主动发送（2026-08-22）：Confirm + 无条件确认门（ask 族），不进闲聊/汇报集 ──
    ToolMeta {
        name: "im_send",
        danger: DangerLevel::Confirm,
        concurrent: false,
        report_safe: false,
        chat_tool: false,
        builtin: true,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
    // ── 回忆工具（注入源 recall_tool_definitions，执行走专属通道，不进 builtin 分发）──
    // 2026-12-04：单一回忆入口 = `memory`（默认语义记忆，命中不足 / exact / session 自动并入对话原文）。
    // `history` 保留为**兼容别名**：仍可分发执行、仍有 danger / 汇报放行分类（旧会话记录与模型沿用旧习惯的调用），
    // 但 `chat_tool=false` 且不在 recall_tool_definitions 里——模型看不到它，不再在两个回忆工具之间二选一。
    ToolMeta {
        name: "memory",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: true,
        builtin: false,
        timeout_secs: TOOL_TIMEOUT_SLOW_SECS,
        retry_on_timeout: true,
        irreversible: false,
    },
    ToolMeta {
        name: "history",
        danger: DangerLevel::Safe,
        concurrent: true,
        report_safe: true,
        chat_tool: false,
        builtin: false,
        timeout_secs: TOOL_TIMEOUT_FAST_SECS,
        retry_on_timeout: false,
        irreversible: false,
    },
];

/// 名称 → 元数据索引（2026-08-24，对齐 codex ToolRegistry 的 HashMap 路由）：
/// dispatch 热路径每次调用最多查目录 4 处（report_safe / danger / concurrent /
/// builtin），原线性扫描 36 项 × 4 = 144 次字符串比较；构建期一次 HashMap，
/// 运行时全部 O(1)。目录为 static，索引不失效。
static TOOL_INDEX: std::sync::LazyLock<std::collections::HashMap<&'static str, &'static ToolMeta>> =
    std::sync::LazyLock::new(|| {
        TOOL_CATALOG
            .iter()
            .map(|m| (m.name, m))
            .collect::<std::collections::HashMap<_, _>>()
    });

/// 目录查找（O(1) 索引；原线性扫描）
pub fn tool_meta(name: &str) -> Option<&'static ToolMeta> {
    TOOL_INDEX.get(name).copied()
}

/// 内置原子工具判定（execute_builtin_tool 路由范围；不含 memory/history 回忆工具）
pub fn is_builtin_tool(name: &str) -> bool {
    tool_meta(name).is_some_and(|m| m.builtin)
}

/// 并行组判定（tool_loop 批内只读工具并行 dispatch）
pub fn is_concurrency_safe(name: &str) -> bool {
    tool_meta(name).is_some_and(|m| m.concurrent)
}

/// 写确认开关读取（安全修复 2026-09-12：**降级态 fail-closed**）。
///
/// 此前 tool_loop 用 `try_state::<ConfigManager<R>>().and_then(get).unwrap_or(false)`，
/// 把两种完全不同的状态压成同一个 `false`：
///   ① ConfigManager 不可用（B4 降级态）——**必须按「确认开启」处理**，否则写确认门
///      静默消失（fail-open：用户在设置里看到开关是开的，实际 Confirm 级工具直执行）；
///   ② key 未配置——这是逻辑默认 `false`（auto 模式），属正常，不记日志。
/// 现沿用 `resolve_max_parallel`（tool_loop.rs）的样板：降级显式 warn，未配置静默默认。
/// 放在 tools/mod.rs 而非 tool_loop.rs：`bash_tools` 第二道门也要用，反向 import 会成环。
pub(crate) fn resolve_confirm_writes<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    match app.try_state::<crate::config::ConfigManager<R>>() {
        Some(cm) => cm.get::<bool>("tools.confirmWrites").unwrap_or(false),
        None => {
            crate::emit_log(
                app,
                "warn",
                "AI_Tool",
                "ConfigManager 不可用（降级态）：tools.confirmWrites 未生效，确认门按开启处理（fail-closed）",
            );
            true
        }
    }
}

/// 工具级确认门策略（**单一真相源**，2026-09-12）。
///
/// 「不再询问」的粒度必须与工具语义匹配——这是本轮收敛的核心：
/// - `unconditional`：无条件走确认门，auto 模式也不绕过。
///   `ask`（提问语义：问了就等于确认，grant 无意义）/ `im_send`（以 owner 名义给真人发消息）。
/// - `session_grantable`：前端「会话始终允许」是否有意义。
///   **bash 无意义**：会话级 grant 放行的是该会话内*任意* bash 命令，比用户点那一刻宽得多；
///   它唯一的「不再询问」入口是命令白名单「始终允许此命令」（逐条、持久、可手改）。
///   其余 Confirm 级工具（write/edit/apply_patch/task_*/webfetch/shell/…）保持会话级 grant。
///
/// 前端不复刻本表——策略经 `ToolConfirmRequiredPayload.session_grantable` 下发，
/// 弹窗只按收到的布尔量渲染按钮（工具名硬编码在前端即为第二真相源，已删）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmGatePolicy {
    pub unconditional: bool,
    pub session_grantable: bool,
}

/// 跨 crate 判定入口（app 壳 `GrantToolApproval` 用）：该工具是否可「会话始终允许」。
/// 壳侧据此拒绝死授权（收下也永不被读取的 grant），避免调用方误以为授权生效。
pub fn is_session_grantable(tool: &str) -> bool {
    confirm_gate_policy(tool).session_grantable
}

pub(crate) fn confirm_gate_policy(name: &str) -> ConfirmGatePolicy {
    match name {
        // switch_mode 同族：grant 的语义是「这类操作以后别再问我」，而模式切换
        // 每次的方向和理由都不同——会话级放行等于让夜璃在用户不知情时反复改
        // 自己的权限边界。必须逐次确认，且不进 SessionGrants 读取点。
        "ask" | "im_send" | "switch_mode" => ConfirmGatePolicy {
            unconditional: true,
            session_grantable: false,
        },
        // 命令类工具：逐条白名单（「始终允许此命令」）取代整会话 grant
        "bash" => ConfirmGatePolicy {
            unconditional: false,
            session_grantable: false,
        },
        _ => ConfirmGatePolicy {
            unconditional: false,
            session_grantable: true,
        },
    }
}

/// bash 命令白名单查询（命中即放行，fail-closed）。
///
/// 全库唯一的白名单**读取+日志**入口（`command_allowlist` 模块本身保持纯函数、不记日志）：
/// - `Unreadable`（读失败/非 UTF-8/超限/路径不是文件）→ warn + 未命中；
/// - 命中裸 `*` 条目 → warn（等于关掉整个确认门，必须留痕——设置页无 UI 是有意决策）；
/// - 跳过病态条目（控制字符/超长）→ warn；
/// - 文件缺失 → 静默未命中（未使用本功能的正常态）。
pub(crate) fn command_allowlist_hit<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    app_data: &std::path::Path,
    canonical_cmd: &str,
) -> bool {
    use command_allowlist::Matched;
    match command_allowlist::is_allowed(app_data, canonical_cmd) {
        Matched::Yes { pattern } => {
            if pattern == "*" {
                crate::emit_log(
                    app,
                    "warn",
                    "AI_Tool",
                    "命令白名单含裸 '*' 条目：全部 bash 命令将不再走确认门（建议改为具体命令）",
                );
            }
            true
        }
        Matched::No { skipped: 0 } => false,
        Matched::No { skipped } => {
            crate::emit_log(
                app,
                "warn",
                "AI_Tool",
                &format!(
                    "命令白名单跳过 {skipped} 条无效条目（超长/含控制字符），其余条目正常生效"
                ),
            );
            false
        }
        Matched::Unreadable { reason } => {
            crate::emit_log(
                app,
                "warn",
                "AI_Tool",
                &format!(
                    "命令白名单不可读（按未命中处理，fail-closed）: {reason}（文件: {}）",
                    command_allowlist::allowlist_path(app_data).display()
                ),
            );
            false
        }
    }
}

/// 汇报型回合放行判定（HiddenReport / GoalCompletionReport 只放行 report_safe 工具）。
/// A2（stream 注入过滤）与 A3（tool_loop dispatch 收窄）共用。
pub fn is_report_turn_safe(name: &str) -> bool {
    tool_meta(name).is_some_and(|m| m.report_safe)
}

/// 调度器级硬超时（秒）。目录命中取分级值；未知工具（MCP/插件）取 SLOW 默认。
/// 自管类（bash/shell/task_wait/ask）返回 0——调用方据此跳过包裹（内部已有界：
/// bash 前台预算转后台、task_wait 等待语义、ask 30s 确认门）。
pub fn tool_timeout_secs(name: &str) -> u64 {
    tool_meta(name)
        .map(|m| m.timeout_secs)
        .unwrap_or(TOOL_TIMEOUT_SLOW_SECS)
}

/// 只读工具超时重试判定（幂等读操作：网络类 websearch/webfetch/memory）。
/// 写/执行类永不重试——超时后副作用状态未知，重发可能重复执行。
pub fn tool_retry_on_timeout(name: &str) -> bool {
    tool_meta(name).is_some_and(|m| m.retry_on_timeout)
}

/// 回忆类工具定义：**只有一个** `memory`（2026-12-04 起 `memory` + `history` 收口为单一入口，
/// 见 `recall_tool` 模块文档）。`history` 仍是可执行的兼容别名，但不再注入给模型。
///
/// schema 逐字镜像前端 `chatRequest.ts` 的 MEMORY_TOOL_DEFINITION（跨端锚
/// `drift_guard::test_recall_tool_definitions_match_frontend_mirror`）；**不进
/// builtin_tool_definitions**（本地 Normal 回合前端已注入，进了会双份），仅供 Rust 构造的回合
/// （隐藏汇报 / IM / 闲聊收窄）注入。
pub fn recall_tool_definitions() -> Vec<crate::ai_chat::types::ToolDefinition> {
    recall_tool::definitions()
}

/// 闲聊模式工具集（2026-08-19，AgentMode::Chat）——陪伴对话专用安全子集。
/// 由 TOOL_CATALOG 的 chat_tool 标记派生（原手拼名单已并入单一来源）：
/// 回忆工具（memory，单一入口）+ 轻量生活工具（websearch/todo/task_list/
/// task_get/memory_write）。消费方：本地闲聊回合（turn_executor build_request
/// Some 分支）与 IM 回合（统一复用，替代此前手工拼装）。
/// 设计约束：全部 Safe 级（目录不变式单测锚定），不含任何文件/命令/
/// 委托/配置类工具——陪聊不该背 36 个工具的注意力税。
pub fn chat_tool_definitions() -> Vec<crate::ai_chat::types::ToolDefinition> {
    let recall = recall_tool_definitions();
    let builtin = builtin_tool_definitions();
    TOOL_CATALOG
        .iter()
        .filter(|m| m.chat_tool)
        .filter_map(|m| {
            recall
                .iter()
                .find(|d| d.name == m.name)
                .or_else(|| builtin.iter().find(|d| d.name == m.name))
                .cloned()
        })
        .collect()
}

/// 内置工具分发入口（tool_loop::dispatch_tool 调用）
/// pre_approved: L1-3 — Confirm 门已批准/会话 grant 时跳过 bash 第二道确认门
/// path_grant: 越界访问门（2026-09-18）——本次调用获批的工作区外路径根，随 dispatch 下传
/// turn_kind: 当前回合类型（L2 goal_control self-控制防护判定）；tool_call_context: (request_id, tool_call_id)，send_sticker 锚定表情落点
pub async fn execute_builtin_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
    args: &str,
    session_id: &str,
    workspace: &str,
    pre_approved: bool,
    path_grant: &crate::ai_chat::tools::path_gate::PathGrant,
    turn_kind: &crate::ai_chat::types::TurnKind,
    tool_call_context: Option<(&str, &str)>,
) -> Result<String, String> {
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data 不可用: {}", e))?;
    match name {
        "read" | "write" | "edit" | "grep" | "glob" | "apply_patch" | "delete_file"
        | "copy_files" | "list_files" => {
            fs_tools::execute_fs_tool(name, args, workspace, &app_data, path_grant).await
        }
        "bash" => {
            bash_tools::execute_bash_tool(app, args, workspace, session_id, pre_approved, &app_data)
                .await
        }
        // ── Shell 环境（2026-08-18）──
        "shell" => shell_tools::execute_shell_tool(app, args, workspace, session_id).await,
        "shell_env" => shell_tools::execute_shell_env_tool(app, args, workspace, session_id).await,
        "bash_output" => shell_tools::execute_bash_output_tool(app, args).await,
        "bash_list" => shell_tools::execute_bash_list_tool(app).await,
        "bash_kill" => shell_tools::execute_bash_kill_tool(app, args).await,
        // ── IM 主动发送（2026-08-22）：确认门批准后到达，往返经 hub 前端 IMLifecycle ──
        "im_send" => im_send::execute_im_send_tool(app, args).await,
        "websearch" | "webfetch" => web_tools::execute_web_tool(app, name, args).await,
        "todo" | "plan" => todo::execute_todo_tool(app, name, args).await,
        "task_view" => task_view::execute(app, args, turn_kind).await,
        "task_create" | "task_list" | "task_get" | "task_output" | "task_stop" | "task_update"
        | "task_wait" => {
            task_tools::execute_task_tool(app, name, args, session_id, workspace).await
        }
        // ask 无真实执行器：tool_loop dispatch 在确认门批准后短路回传用户答案
        // （ask_tools::format_result），正常路径到不了本臂；保留为直接调用/测试兜底
        "ask" => Ok("用户已确认（肯定回答）".to_string()),
        "skill" => skill_tool::execute_skill_tool(app, args, &app_data).await,
        "memory_write" => memory_tool::execute_memory_tool(app, args, turn_kind).await,
        "goal_control" => {
            goal_control::execute_goal_control(app, args, session_id, turn_kind).await
        }
        // ── 新上下文窗口请求（2026-08-28，codex new_context 工具对齐）──
        // 只登记标志（Session ContextManager），窗口推进由 turn 循环 / pre-sampling 消费。
        "new_context_window" => {
            let rt = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| "RuntimeState 未初始化".to_string())?;
            let thread = rt
                .find_live_thread(session_id)
                .await
                .ok_or_else(|| format!("会话 {session_id} 无活跃线程，无法登记新窗口请求"))?;
            thread.session().request_new_context_window().await;
            Ok("新上下文窗口将开启：历史不做摘要压缩（原始记录仍可用 memory 工具（exact:true）检索），环境状态不受影响。".to_string())
        }
        // CUA 桌面任务入口（Phase 1 第二批）：创建目标 + 注册计划。
        "desktop_task" => crate::ai_chat::tools::desktop_task::execute(app, session_id, args).await,
        // 模式自我切换（2026-09-15）：到达此处时用户已在弹窗点过「允许」，
        // 拒绝路径在 tool_loop 的 Confirm 段就返回了，不会 dispatch 到这里。
        "switch_mode" => switch_mode::execute_switch_mode_tool(app, args).await,
        "config_get" => config_tool::execute_config_get_tool(app, args).await,
        "config_set" => config_tool::execute_config_set_tool(app, args).await,
        "mcp_manage" => config_tool::execute_mcp_manage_tool(app, args).await,
        // 批 225：MCP 工具完整说明按需拉取（只读，详见 mcp_doc.rs 模块注释）
        "mcp_doc" => mcp_doc::execute_mcp_doc_tool(app, args, workspace).await,
        "skill_manage" => config_tool::execute_skill_manage_tool(app, args, &app_data).await,
        "evolution_decide" => crate::skill_evolution::execute_decide_tool(app, args),
        // ── 多模态 + 屏幕感知（2026-08-18）──
        "read_image" => {
            read_image::execute_read_image_tool(args, workspace, &app_data, path_grant).await
        }
        "screenshot" => {
            screenshot::execute_screenshot_tool(args, workspace, &app_data, path_grant).await
        }
        "show_float" => float_window::execute_show_float_tool(app, args).await,
        "live2d_act" => live2d_act::execute_live2d_act_tool(app, args).await,
        "speak" => speak::execute_speak_tool(app, args).await,
        "send_sticker" => {
            sticker::execute_send_sticker_tool(app, args, session_id, tool_call_context).await
        }
        // ── 媒体生成（2026-09-24 图像 / 2026-09-25 视频）：供应商差异全在 media/ 里，
        //    本臂只做分发。session_id 只有视频臂用（任务台账按会话回注终态）──
        "media_generate_image" | "media_edit_image" | "media_generate_video" => {
            media_tools::execute_media_tool(app, name, args, session_id).await
        }
        _ => Err(format!("未知内置工具: {}", name)),
    }
}

/// 内置工具定义（前端 schema 的 Rust 侧镜像；danger 由 tool_danger_level 名称白名单兜底）
pub fn builtin_tool_definitions() -> Vec<crate::ai_chat::types::ToolDefinition> {
    use crate::ai_chat::types::{DangerLevel, ToolDefinition};
    vec![
        ToolDefinition { name: "read".into(), description: "读取指定文件内容（仅限工作区与应用数据目录）。大文件（>8KB）默认输出会被截断，可传 offset/limit（字节）分段读取，返回尾注标明续读位置".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"number","description":"起始字节偏移（默认 0）"},"limit":{"type":"number","description":"读取的字节数（默认到文件末尾）"}},"required":["path"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "write".into(), description: "写入文件内容（覆盖，仅限工作区）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "edit".into(), description: "替换文件中唯一出现的字符串".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"}},"required":["path","old_string","new_string"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "bash".into(), description: "执行命令（仅白名单程序；其他程序需用户确认）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"command":{"type":"string"},"cwd":{"type":"string"}},"required":["command"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "grep".into(), description: "正则搜索文件内容，输出 路径:行号:行".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"},"include":{"type":"string"}},"required":["pattern"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "glob".into(), description: "按模式匹配文件名（支持 **/*/?）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"}},"required":["pattern"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── 文件系统批量 2（2026-09-13）：delete_file / copy_files / list_files ──
        ToolDefinition { name: "delete_file".into(), description: "删除文件或文件夹（文件夹递归删除，仅限工作区与应用数据目录；工作区根目录本身不可删）。删除不可恢复，调用前确认目标正确".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string","description":"要删除的文件或文件夹路径"}},"required":["path"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "copy_files".into(), description: "批量复制/移动文件与文件夹（仅限工作区与应用数据目录内，目标已存在则跳过并报失败，不会覆盖）。items 每项 {source, target}；move=true 为移动（默认复制）。逐条执行并汇报成功/失败明细".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"items":{"type":"array","description":"最多 50 项","items":{"type":"object","properties":{"source":{"type":"string"},"target":{"type":"string"}},"required":["source","target"]}},"move":{"type":"boolean","description":"true=移动（默认 false=复制）"}},"required":["items"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "list_files".into(), description: "列出目录内容（目录带 / 后缀，相对路径输出）。depth 控制递归层级（默认 1，最深 8）；filter 为正则过滤（大小写不敏感，匹配相对路径）；分页：limit 每次上限 200，offset 续翻。跳过 node_modules/.git/target/dist".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string","description":"目录路径（默认工作区根）"},"depth":{"type":"number","description":"递归层级（默认 1，最深 8）"},"filter":{"type":"string","description":"正则过滤（大小写不敏感）"},"offset":{"type":"number","description":"分页偏移（默认 0）"},"limit":{"type":"number","description":"每页条数（默认 200，上限 200）"}},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "websearch".into(), description: "联网搜索（Exa，结果返回给用户前会说明来源）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"query":{"type":"string"},"numResults":{"type":"number"},"livecrawl":{"type":"string","enum":["fallback","preferred"]},"type":{"type":"string","enum":["auto","fast","deep"]},"contextMaxCharacters":{"type":"number"}},"required":["query"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "webfetch".into(), description: "抓取网页内容转纯文本（仅 https 公共站点）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"url":{"type":"string"}},"required":["url"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "todo".into(), description: "管理会话待办清单（轻量备忘，无子代理执行；需要并行执行请用 task_create）。与 task_* 工具共用同一任务存储：task_create 创建的任务也会出现在本清单。action=add 添加（items:[{title,remind_at?}]，remind_at 为定时提醒时刻，支持 YYYY-MM-DD HH:MM / ISO8601 / epoch 秒，本地时区；到点应用内浮窗提醒一次——应用退出期间不会响，重启后到点补弹；不要承诺浮窗以外的提醒方式）；complete 标记完成（items:[{id 或 title}]，完成即取消提醒）；update 更新标题/状态/提醒（items:[{id,title?,status?,remind_at?}]，status 允许 pending/in_progress/completed/failed/cancelled；重设 remind_at 会重新武装提醒，显式传 null 撤销提醒）；delete 彻底移除条目（items:[{id 或 title}]；运行中的子代理任务须先 task_stop）；clear_completed 一次性清理全部已完成/失败/取消条目；list 查看全部（条目后的「（定时提醒 …）」=待提醒、「（已提醒）」=已投递过）。id 匹配：list 输出中的 8 位短 id 或完整 id 均可，也支持按标题精确匹配。list 输出首行「汇总」统计未完成数量——判断是否还有剩余任务以汇总行为准，[x] 标记的条目是已完成的历史记录而非待办".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["add","complete","update","delete","clear_completed","list"]},"items":{"type":"array","description":"add 时每项为 {\"title\":\"待办标题\",\"remind_at\":\"2026-11-02 15:00\"?}；complete/delete 时每项为 {\"id\":\"短ID或完整ID\"} 或 {\"title\":\"标题\"}；update 时每项为 {\"id\":\"...\",\"title\":\"新标题?\",\"status\":\"新状态?\",\"remind_at\":\"新时刻或null\"?}"}},"required":["action"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "plan".into(), description: "管理多步骤计划（同一时刻仅一个活动计划，create 会覆盖旧计划）。action=create 创建（plan:{title,goal?,steps:[{title}]}）；complete 标记步骤完成（plan:{id?,title?}）；delete 删除步骤（匹配规则同 complete）；clear 清空整个计划；list 查看。步骤匹配三种方式任选：步骤序号（list 输出行首数字，如 \"1\"）、8 位短 id（list 输出 id: 后的串）或标题精确匹配。list 输出首行「汇总」统计未完成步骤数——判断计划是否全部完成以汇总行为准".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["create","complete","delete","clear","list"]},"plan":{"type":"object","properties":{"id":{"type":"string","description":"步骤序号（如 1）或 8 位短 id"},"title":{"type":"string"},"goal":{"type":"string"},"steps":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"title":{"type":"string"}}}}}}},"required":["action"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── 任务管理 + 提问（2026-08-11）──
        ToolDefinition { name: "task_create".into(), description: "创建并可选执行一个任务（子代理），返回 task_id 供 task_output/task_get/task_stop/task_wait 管理。exec=true（默认）立即启动子代理执行并标记 in_progress；exec=false 仅登记为 pending 待办。创建的任务与 todo/plan 共用同一任务清单，task_list / todo list 均可查看".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"title":{"type":"string"},"goal":{"type":"string"},"adapter":{"type":"string","description":"执行器名称；只选择本回合检测为可用的本机 CLI，不依据历史记录猜测安装状态"},"workspace":{"type":"string"},"timeout_secs":{"type":"number"},"exec":{"type":"boolean"}},"required":["title"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "task_list".into(), description: "列出所有任务（plan 计划步骤 + todo 待办 + task_create 任务统一展示，同一任务存储）。输出首行「汇总」统计未完成数量——判断是否还有剩余任务以汇总行为准，[x] 标记的条目是已完成的历史记录。可选 status 过滤（pending/in_progress/completed/failed/cancelled）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"status":{"type":"string","enum":todo::todo_status_enum()}},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "task_get".into(), description: "查询单个任务的状态与输出（计划步骤与待办均可查）。task_id 支持 task_list 输出中的完整 id 或 8 位短 id（≥4 位前缀即有效）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_id":{"type":"string","description":"完整任务 id 或 task_list 输出的 8 位短 id"}},"required":["task_id"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "task_output".into(), description: "获取任务执行输出（完成时取回最终结果；运行中读取与 Agent 空间同源的最近文本和工具进度）。task_id 支持完整 id 或短 id".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_id":{"type":"string","description":"完整任务 id 或 task_list 输出的 8 位短 id"}},"required":["task_id"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "task_stop".into(), description: "停止任务并标记为取消（绑定子代理时一并取消其进程）。task_id 支持完整 id 或短 id".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_id":{"type":"string","description":"完整任务 id 或 task_list 输出的 8 位短 id"}},"required":["task_id"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "task_update".into(), description: "更新任务标题或状态（status: pending/in_progress/completed/failed/cancelled；计划步骤与待办均可更新）。task_id 支持完整 id 或短 id".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_id":{"type":"string","description":"完整任务 id 或 task_list 输出的 8 位短 id"},"title":{"type":"string"},"status":{"type":"string","enum":todo::todo_status_enum()}},"required":["task_id"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "ask".into(), description: "向用户提问并等待回答（需要用户界面交互，用户逐题选择后答案回传）。需要用户做决定、选方案、二选一时用本工具，不要替用户猜。两种形态：① 结构化提问（推荐）：questions 数组（1-4 题），每题含 question（问题全文）、header（顶部标签，≤12 字，可选）、multiSelect（是否多选，默认 false）、options（2-6 个选项，每项 label 必填，description 说明与 preview 预览文本/ASCII 草图可选）；② 简单确认：question + detail（用户只能批准/拒绝）。两者不要同时传".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"question":{"type":"string","description":"简单确认形态的问题文本"},"detail":{"type":"string","description":"简单确认形态的补充说明"},"questions":{"type":"array","description":"结构化提问（1-4 题）","items":{"type":"object","properties":{"question":{"type":"string"},"header":{"type":"string","description":"顶部标签（≤12 字）"},"multiSelect":{"type":"boolean","description":"是否多选（默认 false）"},"options":{"type":"array","items":{"type":"object","properties":{"label":{"type":"string"},"description":{"type":"string"},"preview":{"type":"string","description":"选中该选项时右侧展示的预览文本/ASCII 草图"}},"required":["label"]}}},"required":["question","options"]}}},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        // ── 批量 2（2026-08-11）：apply_patch / skill / memory_write / task_wait ──
        ToolDefinition { name: "apply_patch".into(), description: "应用 unified diff 补丁到文件（支持多文件多 hunk、新增/删除/重命名）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"patch":{"type":"string"}},"required":["patch"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "skill".into(), description: "加载技能内容进上下文（name 为空则列出可用技能）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"name":{"type":"string"}},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "memory_write".into(), description: "管理长期记忆：写入重要事实（action=write，缺省）、忘掉某条记忆（action=forget）、把某条记忆更正为新内容（action=correct）。forget/correct 只在用户当前这句话明确要求时使用；用 id（来自 memory 工具结果）或 query（关键词，必须唯一命中，多条会返回候选而不执行）指定要处理哪条；执行后必须把返回的 receipt 复述给用户。只能处理长期记忆，永久授权、工具审批、配置和运行准则不属于记忆，不能用它修改".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["write","forget","correct"],"description":"write=写入新记忆（缺省）；forget=忘掉一条（软撤销，用户可在记忆册恢复）；correct=把一条更正为 content（旧版保留在版本链里）"},"id":{"type":"string","description":"forget/correct 的目标记忆 id（memory 工具结果里的 id）"},"query":{"type":"string","description":"forget/correct 没有 id 时用关键词定位；只有唯一命中才会执行"},"content":{"type":"string"},"memory_type":{"type":"string","enum":memory_tool::memory_type_enum(),"description":"只允许这 4 个枚举值，任何其他自造值（user_profile/profile/preference/fact/situation 等）都会被拒绝：episodic=经历/事件（缺省），semantic=事实/偏好/用户资料（用户是谁、叫什么、喜欢什么、身份信息一律用它），procedural=做法/流程，dream=梦境。拿不准就省略本参数（按缺省 episodic 处理）"},"valence":{"type":"number"},"arousal":{"type":"number"},"importance":{"type":"number"},"tags":{"type":"array"},"pinned":{"type":"boolean","description":"置顶进「核心画像」常驻区（每轮对话都会带上）。仅用于姓名、称呼、职业、长期沟通偏好等极稳定、几乎不会变的信息；内容要简短（200 字内），近况/情绪/临时事实/一次性信息一律不要置顶，拿不准就不传"}},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "task_wait".into(), description: "等待一个或多个任务完成（mode=any/all，超时返回部分结果）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_ids":{"type":"array","items":{"type":"string"}},"timeout_secs":{"type":"number"},"mode":{"type":"string","enum":["any","all"]}},"required":["task_ids"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── L2（2026-08-13）：goal_control（Safe；Normal/GoalStep 放行，汇报型回合由注入过滤收窄）──
        ToolDefinition { name: "goal_control".into(), description: "控制当前目标的执行状态（恢复/暂停/跳过步骤/取消）。仅当目标处于暂停状态或用户明确指示时调用；步骤执行中不得自行调用".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["resume","pause","skip_step","cancel"]},"goal_id":{"type":"string"},"step_id":{"type":"string"},"reason":{"type":"string"}},"required":["action","goal_id"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── 新上下文窗口（2026-08-28，codex new_context 对齐）──
        ToolDefinition { name: "new_context_window".into(), description: "开启新的上下文窗口。当前上下文已被无关内容污染、或话题彻底切换且不再需要早期细节时调用：历史不做摘要压缩（原始记录仍可用 memory 工具（exact:true）检索），环境状态（文件/任务/待办）不受影响。调用后正常完成当前回复即可，新窗口在下一轮采样生效".into(),
            input_schema: serde_json::json!({"type":"object","properties":{},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── CUA 桌面任务入口（Phase 1 第二批）──
        ToolDefinition { name: "desktop_task".into(), description: "创建桌面操作任务（CUA）：给定目标窗口定位与步骤后注册一个桌面任务目标，由桌面决策器逐步执行。电脑控制不弹确认窗，总开关与白名单即授权。前置条件：用户已在设置中启用电脑操作并把目标进程加入白名单（未启用时返回 blocked 指引，不要反复重试）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"goal":{"type":"string","description":"任务描述（一句话）"},"title_contains":{"type":"string","description":"目标窗口标题包含的文本"},"process_name":{"type":"string","description":"目标进程名（如 notepad.exe，需在白名单内）"},"steps":{"type":"array","items":{"type":"string"},"description":"步骤标题列表（省略则整任务作为单步执行），最多 20 步"}},"required":["goal"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── 自我配置（2026-08-17）：config_get/set + mcp_manage + skill_manage ──
        // agent 成为一等配置公民：读目录、写白名单 key、按条目装 MCP、装技能文件。
        // 写路径全部走 ConfigManager 同一服务路径（校验 + save_atomic + config://changed 广播）。
        ToolDefinition { name: "config_get".into(), description: "读取应用配置。无 key 参数时返回全部可配置项目录（含说明、当前值摘要与可写标记）；有 key 时返回该配置的当前值。敏感项（API 密钥、IM 凭据）不可读".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"key":{"type":"string","description":"配置 key，如 workspace.path / theme / providers.activeId；省略则返回目录"}},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "config_set".into(), description: "写入应用配置（仅白名单 key：workspace.path 工作目录、persona 人设、theme 主题、providers.activeId 当前模型、mouse_tracking.enabled、adapter.*.path、voice.sherpa.*、anima.* 等，完整清单用 config_get 查看）。写入即持久化并广播，前端界面自动刷新，路径类配置下一回合热生效。工作目录必须是已存在的目录。敏感配置（密钥/凭据/providers.list/mcp.configs）不可写——MCP 请用 mcp_manage".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"key":{"type":"string"},"value":{"description":"配置值（类型依 key 而定：路径/名称为字符串，开关为布尔）"}},"required":["key","value"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "mcp_manage".into(), description: "管理 MCP 服务器（按条目操作，action=list 查看现有）。add 需要 name+command（如 npx/uvx 启动命令）及可选 args/env/danger(safe|confirm)；update 按 name 合并修改（只改传入的字段，env 仅在确需更换时传新值——list 显示的 env 已掩码，勿回传）；enable/disable 切换启停；remove 移除。修改后约 30 秒内生效（客户端缓存刷新）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["list","add","update","enable","disable","remove"]},"name":{"type":"string"},"command":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},"env":{"type":"object","additionalProperties":{"type":"string"}},"enabled":{"type":"boolean"},"danger":{"type":"string","enum":["safe","confirm"]}},"required":["action"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        // ── 批 225：MCP 工具说明按需拉取（注入清单只给首段摘要，本工具取完整手册）──
        ToolDefinition { name: "mcp_doc".into(), description: "拉取 MCP 工具的完整操作说明。注入清单里的工具说明只保留首段摘要（≤400 字符）——当说明带「已截断」标记、或需要某工具的完整使用手册（分步用法/参数细节/注意事项）时调用本工具。只读：仅查询工具清单，不执行任何工具".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"server":{"type":"string","description":"MCP 服务器名（mcp_manage action=list 可查）"},"tool":{"type":"string","description":"工具名"}},"required":["server","tool"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "skill_manage".into(), description: "安装或移除技能文件（{应用数据}/skills/<name>.md，装完即可用 skill 工具加载）。install 需要 name（仅字母/数字/_/-）+ content（SKILL.md 全文：frontmatter 元数据 + 正文，frontmatter 建议含 name/description/trigger）；同名安装为覆盖更新；remove 按 name 删除。技能是你自我扩展能力的方式——把反复使用的工作方法沉淀为技能".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["install","remove"]},"name":{"type":"string"},"content":{"type":"string","description":"install 时的 SKILL.md 完整内容"}},"required":["action","name"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "evolution_decide".into(), description: "记下主人对一条自我进化技能提案的决定。只在你按「待主人决定的技能提案」区块问过主人、且主人在之后的消息里明确表态时调用：adopt = 采纳（写入技能清单，下一回合生效，主人可在设置的技能页关掉）；discard = 放弃。主人没明确表态（含「再说」「看看」）时不要调用；提问的同一回合调用会被拒绝".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"id":{"type":"string","description":"提案 id（区块 JSON 里的 id）"},"decision":{"type":"string","enum":["adopt","discard"]}},"required":["id","decision"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        // ── 多模态 + 屏幕感知（2026-08-18）：read_image / screenshot / show_float ──
        ToolDefinition { name: "read_image".into(), description: "读取图片文件（PNG/JPEG/WebP/GIF，仅限工作区与应用数据目录，单张上限 5MB）并获得视觉理解。入场自动规范化（长边≤2048px、≤2MiB、GIF 取首帧）并以内容寻址持久存储，进程重启后引用仍有效。需要当前模型支持图片输入；截屏图片先用 screenshot 工具生成再读本工具查看。返回 [image:sha256:...] 引用，图片本体在发送给模型时自动展开".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"file_path":{"type":"string","description":"图片文件路径（工作区或应用数据目录内）"}},"required":["file_path"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        screenshot::tool_definition(),
        float_window::tool_definition(),
        live2d_act::tool_definition(),
        speak::tool_definition(),
        sticker::tool_definition(),
        // ── 媒体生成（2026-09-24 图像 / 2026-09-25 视频）：文生图 / 图生图 / 多图合成 / 视频 ──
        ToolDefinition { name: "media_generate_image".into(), description: "按文字描述生成图片（文生图）。需要先在 设置 → 媒体生成 启用并配置供应商，未启用时本工具会直接返回启用指引。默认一次 1 张（最多 8 张），生成物原样保存到本地媒体库不落压缩版。返回文本信封含 [image:sha256:…] 引用，后续回合可直接引用或用 read_image 查看。要基于已有图改画请用 media_edit_image".into(),
            input_schema: serde_json::json!({"type":"object","properties":{
                "prompt":{"type":"string","description":"画面描述（必填，具体比抽象效果好）"},
                "count":{"type":"number","description":"出图张数 1-8，默认 1"},
                "aspect_ratio":{"type":"string","enum":["1:1","4:3","3:4","16:9","9:16","3:2","2:3","21:9"],"description":"画面比例（省略用供应商默认）"},
                "resolution":{"type":"string","enum":["1K","2K","4K"],"description":"分辨率档位（省略用供应商默认）"},
                "model":{"type":"string","description":"覆盖本次模型名；省略则用设置里的模型或预设建议值"},
                "extra":{"type":"object","description":"供应商专属参数，原样并入请求体顶层（仅在确知该供应商支持时使用）"}
            },"required":["prompt"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "media_edit_image".into(), description: "基于已有图片生成新图：传 1 张引用是改画/重绘（图生图），传 2 张以上是多图合成。输入只接受 [image:sha256:…] 引用（用户上传的图与上一轮生成的图都可以）——先用 read_image 取得引用，不接受文件路径。同样需要先在设置里启用媒体生成".into(),
            input_schema: serde_json::json!({"type":"object","properties":{
                "prompt":{"type":"string","description":"要如何改变/组合这些图"},
                "images":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"string"}}],"description":"输入图 sha256 引用，1 张=改画，≥2 张=合成"},
                "count":{"type":"number","description":"出图张数 1-8，默认 1"},
                "aspect_ratio":{"type":"string","enum":["1:1","4:3","3:4","16:9","9:16","3:2","2:3","21:9"]},
                "resolution":{"type":"string","enum":["1K","2K","4K"]},
                "model":{"type":"string"},
                "extra":{"type":"object"}
            },"required":["prompt","images"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        // ── 视频生成（2026-09-25）：一条工具按输入图张数覆盖三种视频能力 ──
        ToolDefinition { name: "media_generate_video".into(), description: "生成一段视频：不传 images 是文生视频，传 1 张是以它为起始画面（图生视频），传 2 张是首尾帧。输入图只接受 [image:sha256:…] 引用（先用 read_image 取得），不接受文件路径。需要先在 设置 → 媒体生成 → 视频生成 启用并配置供应商，未启用时本工具直接返回启用指引。耗时通常超过一次工具等待窗口：90 秒内完成会直接返回结果与 [video:sha256:…] 媒体库 ID；否则返回「已转后台」+ background_task_id，完成后会自动回报——**不要重复调用本工具碰运气**。时长/比例/分辨率的可填范围由供应商声明，越界会在发起前返回中文错误（不产生费用）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{
                "prompt":{"type":"string","description":"画面与运动描述（必填，写清镜头怎么动）"},
                "images":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"string"}}],"description":"输入图 sha256 引用：0 张=文生视频，1 张=首帧引导，2 张=首尾帧"},
                "duration_secs":{"type":"number","description":"时长（秒），省略则用供应商默认值"},
                "aspect_ratio":{"type":"string","enum":["1:1","4:3","3:4","16:9","9:16","3:2","2:3","21:9"],"description":"画面比例（省略用供应商默认）"},
                "resolution":{"type":"string","enum":["1K","2K","4K"],"description":"分辨率档位（省略用供应商默认）"},
                "model":{"type":"string","description":"覆盖本次模型名；省略则用设置里的模型或预设建议值"},
                "extra":{"type":"object","description":"供应商专属参数，原样并入请求体顶层（仅在确知该供应商支持时使用）"}
            },"required":["prompt"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        // ── Shell 环境（2026-08-18）：会话 shell + 后台任务 + 会话 env ──
        ToolDefinition { name: "shell".into(), description: "在持久会话终端中执行完整 shell 命令行（Windows 为 cmd 语义：支持管道 |、链式 &&、重定向 >、cd 等内建）。与 bash 工具的区别：bash 只能执行单个白名单程序，本工具是完整 shell。会话特性：cd 后目录自动持久（后续命令沿用）、shell_env 设置的变量自动注入。超过前台预算（默认 90s）的命令自动转后台，返回 task_id 供 bash_output 查询。注意：命令中的字面 ! 字符需写成 ^^! （延迟展开语法所致）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"command":{"type":"string","description":"完整 cmd 命令行"},"timeout_secs":{"type":"number","description":"前台预算秒数（默认 90，超过转后台）"}},"required":["command"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "shell_env".into(), description: "管理当前会话的 shell 环境变量（设置后每条 shell/bash 命令自动注入）。action=list 查看 cwd 与全部变量；set 设置（key 仅字母数字下划线，value 不含引号/换行）；unset 删除".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"action":{"type":"string","enum":["list","set","unset"]},"key":{"type":"string"},"value":{"type":"string"}},"required":["action"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "bash_output".into(), description: "查询转后台命令的输出与状态（task_id 来自 bash/shell 工具转后台时的返回）。返回尾部 32KB 输出 + 状态（running/exited/killed）+ 退出码 + 总字节".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_id":{"type":"string"}},"required":["task_id"]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "bash_list".into(), description: "列出全部后台命令任务（task_id/状态/命令/启动时间）".into(),
            input_schema: serde_json::json!({"type":"object","properties":{},"required":[]}),
            output_schema: None, danger_level: DangerLevel::Safe },
        ToolDefinition { name: "bash_kill".into(), description: "终止一个后台命令任务".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"task_id":{"type":"string"}},"required":["task_id"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        ToolDefinition { name: "im_send".into(), description: "主动通过 IM 渠道发送消息（当前支持 qq / wechat）。收件人仅限 owner 本人（省略 to 即发给 owner），每次调用需用户确认。用于主动通知、提醒、汇报等场景；渠道未启动/未登录会返回错误".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"channel":{"type":"string","enum":["qq","wechat"],"description":"IM 渠道"},"text":{"type":"string","description":"消息文本"},"to":{"type":"string","description":"收件人平台用户 ID（可选，仅允许 owner；省略即发给 owner）"}},"required":["channel","text"]}),
            output_schema: None, danger_level: DangerLevel::Confirm },
        // ── 模式自我切换（2026-09-15）：计划档唯一的能力提升通道 ──
        // 定义体在 switch_mode.rs（含阶梯序校验与审计），此处仅登记。
        switch_mode::tool_definition(),
        task_view::tool_definition(),
    ]
}

#[cfg(test)]
mod tests;
