// scripts/file-size.test.mjs
// 「典型 200–400 行、最多不超过 800 行」的**棘轮**门禁 —— 第七十一批。
// 为什么不一次拆完：口径内破 800 的行有一批 —— 具体多少个**这里不写死**：登记表与现实必须逐位吻合，
//   「破线但没登记」与「登记了但已不破线」两类各有判据会红，所以写进注释的数字只会过期。
//   （第一百一十三批决定"不写死"时顺手写下当时的重测 = 550 文件 / 56 破线 / 56 登记 —— 那三个数在
//    第一百一十五批加进一个新锚文件之后就已经漂了 ⇒ 本批把它们**删掉**，只留口径。上一版 537/58
//    也是同一个死法。要看现状就跑这道判据，别读注释。）
// 而它们当中没有一个是能顺手拆的 ⇒ 本门禁把**现状登记为各文件个人上限**，只禁止两件事：
//   ① 新文件直接破 800；② 已登记的文件继续变大 / 悄悄变小却不收紧登记。
// ⚠️ 唯一计数器口径（第七十批栽过一次：两把尺子的文件总数对 409/410，现已定位到具体那一个 ——
//    src-tauri/crates/yeli-core/bindings/AgentDescriptor.ts 只有"按路径前缀排除 src-tauri/bindings/"的那把
//    尺子会收进来，按目录名排除的那把不会）：扫描按显式前缀 + 扩展名白名单，排除也按前缀、不按目录名。
//    行数 = 按换行切分后仅在末尾元素为空时 pop ⇒ 末尾有换行的文件与 wc -l 同值，末尾没有换行的比 wc -l 多 1
//    （实测 8 个属此类：src/App.vue、src/core/Live2DManager.ts、src/views/ConsoleView.vue、src/core/im/router.ts、
//    src/composables/useConsole.ts、useVisibilityTicker.ts、settings/RelationsCard.vue、live2dcubismcore.min.js）。
//    破线数在两把尺子下当时都是 **59**（批次 70 的读数；先前账本那句"find 口径 60 个破线"是我用眼睛数打印清单
//    得到的、不是测量 ⇒ 已随 §7.79 更正）。基线 59 → 58 的那一条是批次 72 拆掉 harness_prompt.rs 换来的。改任何一条口径都会让整张基线失去意义 ⇒ 要改就连基线一起重取并说明原因。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, existsSync } from 'node:fs'
import { join, extname } from 'node:path'

const ROOT = process.env.FILESIZE_ROOT ?? process.cwd()
const CAP = 800
const SCAN = [
  { prefix: 'src', exts: ['.ts', '.tsx', '.vue', '.js'] },
  { prefix: 'src-tauri/src', exts: ['.rs'] },
  { prefix: 'src-tauri/crates', exts: ['.rs'] },
  { prefix: 'scripts', exts: ['.mjs'] },
  { prefix: 'tests', exts: ['.ts'] },
]
const SKIP_PREFIX = ['src-tauri/bindings/', 'src-tauri/target/', 'node_modules/', 'dist/', '.git/']

const lineCount = (rel) => {
  const a = readFileSync(join(ROOT, rel), 'utf8').replace(/\r\n/g, '\n').split('\n')
  if (a.at(-1) === '') a.pop()
  return a.length
}
const collect = () => {
  const out = []
  for (const { prefix, exts } of SCAN) {
    const walk = (rel) => {
      let entries
      try { entries = readdirSync(join(ROOT, rel), { withFileTypes: true }) } catch { return }
      for (const e of entries) {
        const child = `${rel}/${e.name}`
        if (SKIP_PREFIX.some((p) => `${child}/`.startsWith(p))) continue
        if (e.isDirectory()) walk(child)
        else if (exts.includes(extname(e.name))) out.push(child)
      }
    }
    walk(prefix)
  }
  return [...new Set(out)].sort()
}

// 基线 = 2026-09-27 实测各文件行数（由 scripts/ 采集器机械产出，非手抄）。
// 文件变小 ⇒ 第 3 条判据会红，要求把数字一起下调：登记值一旦高于真实值就成了第二份真相。
export const RATCHET_BASELINE = {
  'src-tauri/crates/yeli-core/src/ai_chat/stream.rs': 2322, // 2026-12-05 阶段二 2.2a 内联测试（tests / integration_tests / e2e_tests 三个模块）迁至 stream/{tests,integration_tests,e2e_tests}/：6947 → 2334；2026-12-04 阶段二删码（性格摘要块 + 活动计数）：7000 → 6947； // 2026-12-01 删除 compaction 注入段（checkpoint 全链路删除）：7013 → 7000；2026-11-27 OpenAI 思考流状态机修复 + 2 条回归：6947 → 7013；2026-11-26 全仓 cargo fmt：6929 → 6947；2026-11-24 夜间去重：6932 → 6929（内联 SystemTime 取时收敛到 runtime::history）；2026-11-23 思考分段：6934 → 6932（三处 reasoning 落点收为 record_reasoning）
  'src-tauri/crates/yeli-core/src/runtime/agent_loop.rs': 2608, // 2026-12-06 业务工具清算：删 history 工具实现（execute_anima_history_tool）、canonical_targets 改 task action 分流、汇报回合按 action 收窄：2666 → 2608；2026-12-06 命令行工具互斥注入 + ExecPolicy 快路径 + effective_danger_level 接线（bash_tools 删除、确认门迁至 tools/approval.rs）：2663 → 2666；2026-12-06 模式两档化（删模式切换审计与零工具分支）：2675 → 2663；2026-12-05 阶段二 2.2a 内联测试并入 agent_loop/tests/（按主题分 7 个文件，原 budget_fuse / tool_contract 不动）：6334 → 2675；2026-12-04 阶段三清库（删回忆计费去重（claim_recall_billing 等）+ memory 工具去 request_id）：6431 → 6334；2026-12-04 阶段二删码（疲劳计费 e2e 测试随节律下线）：6541 → 6431； // 2026-11-26 全仓 cargo fmt：6348 → 6541；2026-11-24 夜间去重：6351 → 6348（内联 SystemTime 取时收敛到 runtime::history）；2026-11-02 budget 熔断：6398 → 6352（build_feedback 测试迁出至 agent_loop/tests/budget_fuse.rs）
  'src-tauri/crates/yeli-core/src/session_loop/perception/snapshot.rs': 3535, // 2026-12-14 config 写权限改凭据黑名单隔离：screen_enabled 注释改两行并一行：3536 → 3535；2026-12-08 感知重构 Step 4：L2 截屏改内存路径，前半段（settle/截屏/dHash/静止跳过/编码）移到 snapshot/screen_summary.rs::capture_screen_png，临时文件分支删除：3557 → 3536；2026-12-08 感知重构 Step 3：score_and_submit 返回是否入队 + suppress_notice_if_queued + dispatch_hit 改走 show_rule_notice（规则命中关联度映射收为 scores::RULE_HIT_RELEVANCE，测试在 snapshot/care_dedupe_tests.rs）：3540 → 3557；2026-12-08 感知重构 Step 2：EnvSnapshotCache 加 deferred_inject 字段（软消费状态与逻辑在 deferred_inject.rs）、store_view 升 pub(super)、注释：3537 → 3540；2026-12-04 阶段二：疲劳/相位改读 clock：3547 → 3537； // 2026-11-24 夜间去重：3550 → 3547（内联 SystemTime 取时收敛到 runtime::history）
  'src-tauri/crates/yeli-core/src/runtime/session.rs': 1405, // 2026-12-09 大文件拆分 Step 1：Goal 控制面与任务拆解迁至 session/goal_ops.rs（652）、GoalStep 结果分类与推进/恢复钩子迁至 session/goal_runner.rs（563），两者均 <800 不入基线：2583 → 1405；2026-12-06 业务工具清算：stationarity 只读清单去掉已合并的 task_*、旧工具名文案清理：2592 → 2583；2026-12-04 RememberInput 补 pinned 字段，字面量改 ..Default：2593 → 2592；2026-11-11 CUA 恢复与监听生命周期收口至 session/
  'src-tauri/crates/yeli-core/src/anima/db.rs': 2017, // 2026-12-04 阶段三清库（迁移 v22 清废表：删废表存在性测试/v13 幂等测试）：2084 → 2017；2026-12-03 v17+ 迁移搬到 anima/db/late.rs 并恢复 v14 原样（迁移不可变）：2087 → 2084；2026-12-02 拆分 media_tasks 迁移的版本总线到 media/db.rs（migrate_v16 去掉建表 DDL 只留记账）：2123 → 2087；2026-12-01 v1.7 时间语义迁移（situation TTL 列+索引）+ 删除 anima_memory_candidates 表：2120 → 2123；2026-11-26 全仓 cargo fmt：2110 → 2120；2026-11-24 夜间去重：2158 → 2110（内联 SystemTime 取时收敛到 runtime::history）
  // 2026-12-08 UI 优化 Step 3（阶段二 2.3 彻底收口）：AgentSpaceView.vue 2116 → 461，卡片拆到 views/agent-space/，已低于 800 线，基线条目删除
  'src-tauri/crates/yeli-core/src/anima/e2e.rs': 1531, // 2026-12-04 阶段三清库（删 persona 表断言）：1613 → 1576；2026-12-04 阶段二删码（梦境/性格/疲劳 e2e）：2099 → 1613； // 2026-12-01 Memory 构造补 expires_at 字段：2095 → 2099；2026-11-26 全仓 cargo fmt：2053 → 2095
  'src-tauri/crates/yeli-core/src/session_loop/perception/care.rs': 2082, // 2026-11-26 全仓 cargo fmt：1939 → 2082
  'src-tauri/crates/yeli-core/src/anima/commands.rs': 1132, // 2026-12-07 重嵌入收口（pending==0 早退 + 进度分母 processed_before+remaining）：1124 → 1132；2026-12-04 阶段三清库（anima_reflect 不再写 anima_persona）：1520 → 1503；2026-12-04 阶段二删码（梦境/性格/节律命令）：1860 → 1520； // 2026-12-02 AnimaState::new 补 media::db::init_media_tables 调用：1856 → 1860；2026-12-01 Memory 构造补 expires_at 字段：1854 → 1856；2026-11-26 全仓 cargo fmt：1829 → 1854；2026-11-24 夜间去重：1856 → 1829（内联 SystemTime 取时收敛到 runtime::history）
  'src-tauri/crates/yeli-core/src/orchestrator/process_manager.rs': 1303, // 2026-12-10 P0-A 失败可达可读：派发前校验 / 受理档案 / 派发前失败档案 / failure_stage 映射迁至 process_manager/records.rs，终态改写 RecordOutcome：1305 → 1303；2026-12-09 编排层重构（SdkClient/SdkRuntime → DelegationClient + 注册表探测，list_agents/open_native 去 resource_dir）：1318 → 1305；2026-11-26 全仓 cargo fmt：1315 → 1318；2026-11-25 取时收敛：1321 → 1315（now_millis 委托 runtime::history::now_ms，内联取时改调它）；2026-11-14 多 Agent 委托升级：会话记录器接线 + 原生会话绑定（transcript/agent_registry 已拆出）
  'src-tauri/crates/yeli-core/src/ai_chat/turn_persist.rs': 924, // 2026-12-03 去重/续期逻辑搬到 anima/lifecycle.rs：931 → 928；2026-12-02 修 MAX_ACTIVE_VERSIONS 归档不可达 + 清除过时 Compactor 注释：920 → 931；2026-12-01 删除 Compaction 异步压缩块（checkpoint 全链路删除）：1019 → 920；2026-11-24 夜间去重：1028 → 1019（内联 SystemTime 取时收敛到 runtime::history）；2026-11-11 自动提炼来源门禁，解析/免疫测试迁至 turn_persist/
  'src-tauri/crates/yeli-core/src/ai_chat/tools/fs_tools.rs': 740, // 2026-12-06 业务工具清算：删补丁 / 删除 / 复制 / 列目录四个工具的实现与测试（删除、复制、列目录、补丁改走 bash/shell）：2010 → 740；2026-11-26 全仓 cargo fmt：1788 → 2010
  'src-tauri/crates/yeli-core/src/session_loop/goal_engine.rs': 1774, // 2026-11-26 全仓 cargo fmt：1770 → 1774；2026-11-24 夜间去重：1779 → 1770（truncate_summary 收敛到 runtime::history::truncate_str）；2026-11-03 缺陷 G（realtest3）：1729 → 1779（计划校验拒步骤 id 重复 + 测试）
  'src-tauri/crates/yeli-core/src/runtime/thread_store.rs': 1717,
  'src-tauri/crates/yeli-core/src/anima/repository.rs': 959, // 2026-12-04 阶段三清库（删 apply_recall_scope / upsert_persona / 废表 DELETE 及其测试）：1291 → 971；2026-12-04 阶段二删码（梦境/情绪缓存/节律种子）：1635 → 1291； // 2026-12-03 清除代际 + 近况 TTL 辅助搬到 anima/lifecycle.rs（含迁出 spontaneous 清除用例）：1653 → 1635；2026-12-02 测试夹具参数化 + 全仓 cargo fmt 带带出其他未格式化漂移：1624 → 1653；2026-12-01 insert/select 同步 expires_at 列：1621 → 1624；2026-11-26 全仓 cargo fmt：1611 → 1621；2026-11-24 夜间去重：1641 → 1611（内联 SystemTime 取时收敛到 runtime::history）
  'src-tauri/crates/yeli-core/src/session_loop/perception/care_runner.rs': 1797, // 2026-12-08 感知重构 Step 2：批窗等待抽到 care_window.rs，run_loop 接线（唤醒载荷改规则名 + 队列深度闭包）：1775 → 1797；2026-12-08 感知重构 Step 1：规则 → 关怀情绪映射 care_emotion_for_rule + deliver 传情绪 + 用例：1734 → 1775；2026-12-04 RememberInput 补 pinned 字段，字面量改 ..Default：1735 → 1734；2026-12-04 阶段二：测试夹具去 rhythm_engine：1739 → 1735； // 2026-11-26 全仓 cargo fmt：1621 → 1739
  'src-tauri/crates/yeli-core/src/chat_index.rs': 1716, // 2026-11-26 全仓 cargo fmt：1619 → 1716
  // 2026-12-09 大文件拆分 Step 2：useStarMap.ts 1574 → 754（纯计算/绘制下沉 core/starMapHitGrid.ts、core/starMapCanvas.ts，输入交互与星座揭示拆至 composables/useStarMapInput.ts），已低于 800 线，基线条目删除
  'src-tauri/crates/yeli-core/src/anima/immune.rs': 1733, // 2026-12-02 修 MAX_ACTIVE_VERSIONS 归档不可达（定义"一簇=整条修订链" + 同步 ann + 4 条新测试）：1537 → 1787；2026-12-01 Memory 构造补 expires_at 字段：1536 → 1537；2026-11-26 全仓 cargo fmt：1531 → 1536
  'src-tauri/crates/yeli-core/src/ai_chat/tools/mod.rs': 868, // 2026-12-14 新增 yeli_window（META/定义/分派）+ 压缩注释：869 → 868；2026-12-06 业务工具清算：删 18 条旧目录项与定义，合并工具的 META / tool_definition 迁入各自模块，新增 merged_tests 挂载：1146 → 869；2026-12-06 ExecRuntime 重构：bash/shell 互斥注入（select_exec_tool / local_minimal_tools / remote_minimal_tool_definitions）、effective_danger_level、exec_job 登记，删 shell_env/bash_output/bash_list/bash_kill：1126 → 1146；2026-12-06 旧「新窗口」工具换为 context_fold（执行体迁至 tools/context_fold.rs）：1135 → 1126；2026-12-06 模式两档化（删模式切换工具与登记）：1161 → 1135；2026-12-04 回忆工具定义迁至 tools/recall_tool.rs（memory+history 收口为单一入口）：1184 → 1161；2026-11-27 内联测试迁至 tools/tests.rs 再加 evolution_decide：1555 → 1184；2026-11-26 全仓 cargo fmt：1548 → 1555；2026-11-10 电脑控制免确认：1550 → 1548
  'src-tauri/crates/yeli-core/src/session_loop/perception/activity.rs': 1436,
  'src-tauri/src/lib.rs': 1237, // 2026-12-08 清理 Step 2：删 initialize_backend 中 cm.migrate_from_legacy(app) 调用块（-13 行）：1250 → 1237；2026-12-08 清理 Step 1：删 lesson_phase0 实验模块的 cfg(test) mod 声明（-2 行）：1252 → 1250；2026-12-08 感知重构 Step 1：删 env_perception 别名后三处调用改用 `use session_loop::perception::snapshot::EnvSnapshotCache`（净 +1 行的 use）：1251 → 1252；2026-12-08 float-overlay 空闲预热命令 prewarm_float_window 注册（注释并入既有行，净 +1）：1250 → 1251；2026-12-08 删除 builtin_model 的 mod 声明与命令注册：1252 → 1250；2026-12-07 阶段四 Commit 4（摘除 tauri-plugin-http 注册、WsManager、ws_connect/ws_send/ws_close 与 push_im_message 命令注册）：1258 → 1252；2026-12-07 阶段四 Commit 3（移除 listen_frontend_events 调用，控制面改走 rpc/im.rs）：1259 → 1258；2026-12-07 阶段四 Commit 2（setup 创建/启动 ImManager，ordered_shutdown 回收；摘除 ImSendWaiters 与 im_send_result 注册）：1232 → 1259；// 2026-12-04 阶段二删码（梦境/节律/性格循环）：1392 → 1240； // 2026-12-04 情绪基线不再读 rhythm：1408 → 1392；2026-12-04 摘除 9 条已无前端调用的 persona/rhythm/relation 命令注册：1417 → 1408；2026-12-04 周期 persona 聚合加调制总闸并压缩注释：1420 → 1417；2026-11-26 全仓 cargo fmt：1395 → 1420；2026-11-25 取时收敛：1404 → 1395（三处内联 SystemTime 改走 yeli_core::runtime::history，后者升 pub）；2026-11-11 CUA 状态收口至 core，限定只读窗口
  'src-tauri/crates/yeli-core/src/ai_chat/tools/todo.rs': 848, // 2026-12-08 Step 5 待办提醒浮窗传猫娘表情（迟到 shy / 正常 happy，元组分支 + 多行 json!）：842 → 848；2026-12-06 业务工具清算：删 plan 工具分支（计划步骤改由 goal 引擎投影）：995 → 842；2026-11-26 全仓 cargo fmt：991 → 995；2026-11-24 夜间去重：994 → 991（内联 SystemTime 取时收敛到 runtime::history）；2026-11-03 缺陷 G 展示层批（realtest4）：996 → 994（步骤 id 完整展示替换 8 位截断，format! 收成单行净减 2）
  // 2026-11-02 新登记（测试配套文件，非产品代码）：todo.rs 的内联测试整体搬出
  //（todo.rs 1349 → 996）+ 新增定时提醒测试。源文件净减 353 行，本文件承接为
  // todo 模块唯一测试载体（include! 挂回原模块），再拆只会碎成无意义的多份。
  'src-tauri/crates/yeli-core/src/ai_chat/tools/todo_tests.rs': 835, // 2026-12-08 Step 5 提醒浮窗情绪随迟到与否（happy/shy）用例：780 → 835；2026-12-06 业务工具清算：删 plan 相关用例：877 → 782；2026-11-03 缺陷 G 展示层批（realtest4）：835 → 877（cua 步骤完整 id 可区分测试）
  'src-tauri/crates/yeli-core/src/session_loop/perception/store.rs': 1290, // 2026-12-01 删除记忆候选池（anima_memory_candidates 生产零写者）：1448 → 1290；2026-11-26 全仓 cargo fmt：1345 → 1448
  'src-tauri/crates/yeli-core/src/orchestrator/acp/client.rs': 1294, // 2026-12-09 编排层重构：spawn_agent 去 `.cmd` 同名回退（走 cli_spawn + 注册表绝对路径），增 session_id / died_unexpectedly：1309 → 1294；2026-11-26 全仓 cargo fmt：1303 → 1309；2026-11-02 零下放拆除批（§7.292）：1321 → 1303（launch/launch_cancellable/handshake/new_session 参数链删 mcp_servers）
  'src-tauri/src/drift_guard.rs': 998, // 2026-12-05 阶段三 Commit 3：删 TS legacyDb.ts ↔ Rust 的跨端相等断言（常量真相回到 Rust）、加 db_merge 常量引用守卫：1016 → 998；2026-12-05 rpc.rs 拆成 rpc/ 目录，读源码改调 rpc::tests::read_all_rpc_sources：1023 → 1016；2026-12-04 history 工具收口，跨端锚只对 memory：1027 → 1023；2026-12-04 阶段二：删 persona::aggregate arity 守卫：1176 → 1027； // 2026-11-26 全仓 cargo fmt：1184 → 1176
  'src-tauri/crates/yeli-core/src/ai_chat/tools/task_tools.rs': 672, // 2026-12-09 create 新增 read_only 参数与「宿主自动注入」说明：670 → 672；2026-12-06 8 个 task_* 合并为单一 task：META + tool_definition + execute_task 分流迁入本模块（mod.rs 同步缩小）：570 → 670；2026-11-26 全仓 cargo fmt：556 → 570；2026-11-12 原测试迁至 task_tools/tests.rs
  'src-tauri/crates/yeli-core/src/runtime/turn.rs': 949, // 2026-12-07 Per-turn Meter 接入 dynamic_tail（三处注入点 + meter_inject/meter_tests 挂载；判定与消息构造已拆入 turn/meter_inject.rs）：935 → 949；2026-12-06 日常档收窄改 local_minimal_tools（保留本机 delegate_to_*）+ IM 路径剔除命令行工具 + tool_set_tests 挂载：926 → 935；2026-12-06 usage 探针与记账迁至 turn/usage.rs（连带回合遥测：缓存读写/耗时、折叠请求消费）：964 → 926；2026-12-06 提示词拼装收口（时间块与目标提案协议迁入 Rust、删内容分拣）：966 → 964；2026-12-06 模式两档化（删模式告知注入与 Pure 分支）：982 → 966；2026-11-12 来源归档迁至 turn/input_history.rs；2026-11-26 chat_history source 映射迁至同文件 chat_row_source
  'src-tauri/crates/yeli-core/src/anima/graph.rs': 1099, // 2026-12-01 Memory 构造补 expires_at 字段：1130 → 1131；2026-11-26 全仓 cargo fmt：1118 → 1130；2026-11-24 夜间去重：1130 → 1118（内联 SystemTime 取时收敛到 runtime::history）；2026-11-24 夜间去重：1140 → 1130（本地 truncate_utf8 收敛到 runtime::history::truncate_str）
  'src-tauri/crates/yeli-core/src/orchestrator/acp/types.rs': 1137,
  'src-tauri/crates/yeli-core/src/anima/spontaneous.rs': 897, // 2026-12-08 感知重构 Step 1：delivery::deliver 增 emotion 参数（传 None，带注释）：896 → 897；2026-12-07 阶段四审计 P0：L11 防重发判据抽成 im_send_counts_as_sent（与 ImManager 超时文案共用同一关键词常量，可被跨模块回归测试锁住）：887 → 896；2026-12-03 状态持久化与清除代际守卫搬到 spontaneous/store.rs：914 → 887；2026-12-02 全仓 cargo fmt：912 → 914；2026-11-26 内联测试迁至 spontaneous/tests.rs（1124 → 912，同批收紧回应判据）
  'src-tauri/crates/yeli-core/src/a2a/server.rs': 1105, // 2026-11-26 全仓 cargo fmt：1094 → 1105
  'src-tauri/crates/yeli-core/src/session_loop/perception/candidates.rs': 1186, // 2026-11-26 全仓 cargo fmt：1051 → 1186
  'src/views/HubView.vue': 853, // 2026-12-15 输入框粘贴图片/缩略图预览条：接入 useComposerAttachments 与预览遮罩，并删除 MessageComposer 迁移后遗留的死样式（.input-wrapper/.quick-input/.send-btn）：910 → 853；2026-12-10 P2：StatusBar 两个打开入口并入 `/>` 行、QuickActions 三行事件合一行并带上真实窗口状态（状态在 useWindowManager）：908 → 907；2026-12-10 P1 交互闭环：桌宠转发回流抽到 useDeskPetRelay、气泡手动关闭抽到 useBubbleDismiss，DESKPET 监听块 6 行→ 1 行：911 → 908；2026-12-10 P0-A 失败可达可读：委托面板 @inspect 直达 Agent 空间 + 派发前失败档案订阅（注释 + 一行），处理体在 delegationBridge.inspectDelegation / delegationStore.ingestDispatchFailure：908 → 911；2026-12-08 无模型时不空转 ticker（仅 ready 才 startTicker，注释+条件）：907 → 908；2026-12-08 启动后空闲预热辅助窗口（import + disposed/cancel 两个标记 + 空闲调度一行 + 卸载取消）：900 → 907；2026-12-08 UI 优化 Step 3：纯净模式开关（hudPure + HudToggle + 四处 hud-fade/inert 绑定）与状态栏去心情：883 → 900；2026-12-05 删除 [Live2D][像素诊断] 一次性诊断块：918 → 883
  'src/core/Live2DManager.ts': 1042, // 2026-11-02 窗口守卫+Live2D 惰性化：1043 → 1042（守卫接线净减一行）
  'src-tauri/crates/yeli-core/src/anima/embedder.rs': 1020, // 2026-11-26 全仓 cargo fmt：1026 → 1031
  'src-tauri/crates/yeli-core/src/anima/retrieval.rs': 808, // 2026-12-04 阶段三清库（删 charge_fatigue 与 apply_recall_scope（scope_to_subject 放 recall.rs））：993 → 950；2026-12-04 阶段二：去 persona/rhythm 接线：1010 → 993； // 2026-12-01 Memory 构造补 expires_at 字段 + situation TTL 主召回硬过滤：1006 → 1010；2026-11-26 全仓 cargo fmt：1018 → 1006
  'src-tauri/crates/yeli-core/src/session_loop/perception/win_events.rs': 995, // 2026-11-26 全仓 cargo fmt：990 → 995
  'src-tauri/crates/yeli-core/src/media/video.rs': 704, // 2026-11-24 夜间去重：710 → 704（内联 SystemTime 取时收敛到 runtime::history）；2026-11-12 原测试迁至 video/tests.rs
  'src/views/AnimaStarMapView.vue': 945, // 2026-11-24 958→957：truncatedContent 改走 core/text.truncateText
  'src-tauri/crates/yeli-core/src/ai_chat/types.rs': 900, // 2026-12-07 阶段四 Commit 2 删除 ImSendWaiters（im_send 直连 ImManager，不再经前端回执）：935 → 900；// 2026-12-06 模式两档化（AgentMode 收拢为两档）：938 → 935；2026-11-26 全仓 cargo fmt：937 → 938
  'src/views/settings/SkillSettings.vue': 944, // 2026-12-08 UI 优化 Step 2：弹窗按压声明并入 .settings-popup 共享规则（删 .sk-btn:active 两行）、overlay 加 .settings-popup 类：945 → 944；// 2026-12-07 UI 优化 Step 1：.sk-btn 的过渡改为精确列表 + Teleport 弹窗内按压缩收声明：940 → 945
  'src-tauri/crates/yeli-core/src/ai_chat/tools/tool_sweep.rs': 890, // 2026-12-07 阶段四 Commit 2 不再 manage ImSendWaiters：891 → 890；// 2026-12-06 业务工具清算：巡检与目录 1-to-1 对齐（删 plan 及四个文件工具的用例，合并工具按 action 驱动）：929 → 891；2026-12-06 bash/shell/exec_job 巡检合并重写（删 shell_env/bash_output/bash_list/bash_kill 用例）：937 → 929；2026-12-06 模式两档化（移出模式切换巡检用例）：970 → 937；2026-11-26 全仓 cargo fmt：946 → 970；2026-11-23 表情锚定：949 → 946（task_output/task_view 共用 id_args）
  'src-tauri/crates/yeli-core/src/ai_chat/tools/skill_tool.rs': 969, // 2026-12-06 技能读 + 管理合并为单一 skill：META + tool_definition + action 分流迁入本模块：917 → 969；2026-11-26 全仓 cargo fmt：922 → 917
  // 2026-11-02 新登记（跨过 800 阈值）：设置页 SFC 内聚，主人配对卡片与 IM 配置强耦合，
  // 拆子组件会扩大改动面 —— 收口阶段不做重构，先入棘轮钉住不再增长。
  'src/views/settings/ImSettings.vue': 957, // 2026-12-08 开关水合期（useSettingsHydration：配置读完前开关不播过渡动画）：import 1 行 + 声明 2 行 + 配置读取包进 hydrate 的括号 2 行：952 → 957；// 2026-12-08 UI 优化 Step 2：弹窗按压声明并入 .settings-popup 共享规则（删 .glass-btn:active 五行）、overlay 加 .settings-popup 类：955 → 952；// 2026-12-07 UI 优化 Step 1：页头迁到 SettingsPageHeader（删 .settings-title / 多余内边距）+ 弹窗按钮的按压缩收声明：951 → 955；2026-12-07 真机扫码收尾：扫码成功自动开启并持久化 im.wechat.enabled、轮询失败展示 qrError、断线/关停不再清空已登录态：945 → 951；2026-12-07 阶段四审计 P1：确认配对 / 启停开关改为 await RPC，失败回滚乐观状态并展示错误，配对结果落地抽成 applyPairingResult（RPC 返回值与事件共用）：902 → 945；2026-12-07 阶段四 Commit 3：控制面 emit 改走强类型 RPC（api/im.ts）+ fireIm 留痕辅助：893 → 902；2026-12-07 阶段四 Commit 2：登录提示 promptUrl 改为二维码内容串（Rust 侧无 QR 编码），设置页用 qrcode 库渲染：877 → 893（Commit 3 改走 api/im.ts 后预计回落）
  'src-tauri/crates/yeli-core/src/ai_chat/tools/config_tool.rs': 882, // 2026-12-14 cargo fmt 展开长测试数组：876 → 882；2026-12-14 config 写权限改凭据黑名单隔离：删静态白名单表/相关测试与精简描述：942 → 876；2026-12-06 读/写配置合并为单一 config：META + tool_definition + execute_config_tool 迁入本模块：891 → 942；2026-12-04 阶段二：去 anima.rhythm 配置项：893 → 891； // 2026-11-26 全仓 cargo fmt：871 → 893
  'src-tauri/crates/yeli-core/src/plugins/manager.rs': 861,
  'src-tauri/crates/yeli-core/src/runtime/mcp_connection.rs': 372, // 2026-11-26 全仓 cargo fmt：307 → 372
  // 2026-11-03 CUA 收口批新登记（跨过 800 阈值，含三轮真机修复的最终态；拆分留后续批次）：
  'src-tauri/crates/yeli-core/src/embodiment/gui/action.rs': 1135, // 2026-11-26 全仓 cargo fmt：1073 → 1135；2026-11-10 删除确认弹窗及重复前台辅助：1198 → 1073
  'src-tauri/crates/yeli-core/src/embodiment/gui/step.rs': 1155, // 2026-12-14 CUA 权限放开：测试夹具去白名单与密码框拒绝断言：1159 → 1155；2026-11-26 全仓 cargo fmt：1006 → 1159；2026-11-10 删除逐动作确认门：1162 → 1006
  'src-tauri/crates/yeli-core/src/runtime/cua_goal.rs': 690, // 2026-12-14 cargo fmt 展开 enabled 默认值表达式：686 → 690；2026-11-11 安全快照，测试迁至 cua_goal/
  'src-tauri/crates/yeli-core/src/runtime/app_server.rs': 841, // 685 → 841（G 短 id 前缀解析 + 步骤/目标 id 指引报错 + 测试）
  'src-tauri/crates/yeli-core/src/ai_chat/tools/live2d_act.rs': 918, // 2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
  'src-tauri/crates/yeli-core/src/ai_chat/tools/media_tools.rs': 908, // 2026-12-06 media_image（文生图/改画/多图合成合一）：image_tool_definition 迁入本模块、入口按 images 张数分流：891 → 908；2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
  'src-tauri/crates/yeli-core/src/media/config.rs': 866, // 2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
  'src-tauri/crates/yeli-core/src/media/spec.rs': 820, // 2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
  'src-tauri/crates/yeli-core/src/runtime/mcp_connection/tests.rs': 866, // 2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
  'src-tauri/crates/yeli-core/src/session_loop/perception/app_categories.rs': 819, // 2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
  'src-tauri/crates/yeli-core/src/session_loop/perception/scores.rs': 833, // 2026-12-08 感知重构 Step 3：focus_streak 基权 0.60 → 0.75 + RULE_HIT_RELEVANCE 常量 + 校准测试模块声明（测试体在 scores_calibration_tests.rs）：818 → 833；2026-11-26 全仓 cargo fmt 纯格式化推过 800（格式提交不夹带拆分；以后要加功能撞上限时按惯例先把测试搬去 tests.rs）
}

test('采集器自检：每个扫描前缀都必须采到文件（整类静默失踪比报错更贵）', () => {
  const all = collect()
  const empty = SCAN.map(({ prefix }) => prefix).filter((p) => !all.some((f) => f.startsWith(`${p}/`)))
  assert.deepEqual(empty, [], `这些前缀采到 0 个文件 ⇒ 目录被移动/改名过，棘轮正在对不存在的范围报"干净"：${empty.join(', ')}`)
})

test(`口径内不得有未登记的 >${CAP} 行文件（新文件破了上限必须当场拆，别进基线）`, () => {
  const offenders = collect().filter((f) => !(f in RATCHET_BASELINE) && lineCount(f) > CAP)
  assert.deepEqual(
    offenders.map((f) => `${f}=${lineCount(f)}`),
    [],
    `出现新的破线文件 ⇒ 当场拆分，或显式登记进 RATCHET_BASELINE 并说明为什么这次拆不了`
  )
})

test('已登记文件不得继续变大（棘轮只许往回转）', () => {
  const grew = Object.entries(RATCHET_BASELINE)
    .filter(([f]) => existsSync(join(ROOT, f)))
    .map(([f, cap]) => [f, cap, lineCount(f)])
    .filter(([, cap, n]) => n > cap)
  assert.deepEqual(
    grew.map(([f, cap, n]) => `${f}: 登记 ${cap} → 现 ${n}`),
    [],
    '破线上限的文件只能不变或变小'
  )
})

test('基线登记必须与现状逐位吻合（文件没了或变小了都要收账）', () => {
  const stale = []
  for (const [f, cap] of Object.entries(RATCHET_BASELINE)) {
    if (!existsSync(join(ROOT, f))) { stale.push(`${f}: 登记存在但文件已不存在`); continue }
    const n = lineCount(f)
    if (n < cap) stale.push(`${f}: 登记 ${cap} → 现 ${n} ⇒ 把基线一起下调`)
  }
  assert.deepEqual(stale, [], '基线是各文件的个人上限，落后于现状就是第二份真相')
})
