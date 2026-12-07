// scripts/http-auth-surface.test.mjs —— 要求③清单里「启用 CSRF 保护 / 验证认证/授权」这一格的第一条判据。
//
// 为什么不是"装个 CSRF 中间件然后查它在不在"：本仓只有 **1 个真网络监听面**（a2a 的 HTTP JSON-RPC），
// 它的鉴权是 `Authorization: Bearer <token>` 走**请求头** ⇒ 跨站表单根本发不出这个头（表单只能发
// urlencoded / multipart / text/plain，三种都是"简单请求"不走预检，但也带不上自定义头），
// 而全仓 `Access-Control-*` 头实测 **0 处**（H4 把这条钉成 0 位线）。所以这一格真正的风险不是
// "少了一个 token"，而是这几件事悄悄变了形：
//   ① 出现一条**不鉴权又能改状态**的路径 —— 注意是"路径"，不一定是 `match` 的一条 arm：
//      评审 115/116 的 B-116-2 就是在 `match` **之前**插一句 `if path == "/backdoor" { …; return … }`
//      而四条判据全绿。所以 H2 现在管的是**整个处理函数体**，不再只看臂表；
//   ② 把鉴权挪到"已经付了代价"之后 —— 同理，臂体里第一个 `.await` 就是代价，而它**叫什么名字不重要**
//      （B-116-4：把 `read_body_limited` 全文改名，旧判据就瞎了）；
//   ③ 兜底臂（`_`）从"返回 404"变成"会写状态" —— 臂的身份来自**模式**，`_` 永远不匹配
//      `Method::POST`，所以"会改状态的路由必须鉴权"这条对它天然无效（B-116-3），而正面 needle
//      `404` 可以被一句 `let code = 404;` 白拿 ⇒ 兜底臂改成**负向**判据：里面不许出现写状态信号；
//   ④ 监听面：只看每个文件的**第一个** bind、`testOnly` 只看文件里**第一个** `#[cfg(test)]`
//      （B-116-6/7）⇒ 现在逐 occurrence 登记，且 `testOnly` 要问"包住**这一个** bind 的是哪个 cfg(test)"。
//   ⑤ **采集面自己**被换掉：第一百三十三批按评审批 129 的 B-129-2 补 —— 白名单式筛法下往 `.jsx`/`.py`/`.sh`/
//      无扩展名的 `Dockerfile`/`.github/actions/` 里插一条 ACAO 全绿（实测 5 格一声不响），而 `server: { cors: true }`
//      这种"不出现头名字面量却真放开跨源"的写法也全绿 ⇒ 面改成"去掉二进制与散文"的黑名单 + 配置旗标形状，
//      并由 H4c（合成输入自检）钉住"新类型默认在面上"。
//      同批还把 H4 的"零余量精确面下限"（B-129-3：删两个组件就被判成采集器坏了）换成塌方哨兵 + 逐前缀 + 逐类别，
//      并把 `CORS_EXEMPT` 从"三向咬住其实是自指闭环"（B-129-1）改成"出处要在**抹掉声明块之后**的正文里找 +
//      条数全等 + 新增豁免必须存在于 `HEAD~1` 那张表里"（H4d）。
//
// ⚠️ 一处**上一批写错的账已撤回**（评审批 115/116 的 B-116-1）：`media/mod.rs:28` 就是 `#[cfg(test)]`，
//    紧贴第 29 行的 `pub mod mock;` ⇒ 批 115 那句"mock.rs 的头注与事实不符、MockApi 其实编进了产物"
//    **是幻影缺陷**，本文件 BIND_FACE 里那句 why 也跟着改掉了。教训与批 93 的 B1 同族：
//    "看了一眼声明就宣布它与注释矛盾"，而没有把那三行原文打出来。
//
// 采集器在仓库外预检时连错三次同一类（臂边界只认 `;` ⇒ 三臂并成一臂；块体臂后没逗号 ⇒ 兜底臂漏掉；
// 宏 `json!({…})` 里的 `}` ⇒ 兜底臂被截断），于是 H1 把"切臂"本身当成被测对象。
// 规则：R73（文件头注释）、R12（不 panic）、R2（不新增依赖）
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, existsSync } from 'node:fs'
import { join, extname, dirname } from 'node:path'
import { execFileSync } from 'node:child_process'
import { stripComments } from './lib-sql-scan.mjs'
// 测试作用域的判别器只留一份实现（第一百一十七批）：自己写括号扫描器会重踩生命周期撇号那一坑
// —— 我第一版的本地副本就把 stream.rs 测试块里的 bind 判成"在生产代码里"（`State<'_, T>` 的撇号
// 被当字符串开头，一路吃到下一个 `'`）。
import { testScopeRanges, isCfgTestAttr, cfgTestOnModDecl, isTestOnlyFile as isTestOnlyFileOf } from './lib-test-scope.mjs'

const ROOT = process.env.HTTPAUTH_ROOT || process.cwd()
const HANDLER = 'src-tauri/crates/yeli-core/src/a2a/server.rs'
const SCAN = ['src', 'src-tauri/src', 'src-tauri/crates']
const SKIP = new Set(['target', 'vendor', 'node_modules', 'dist', '.git'])

/** 从 `match (...) {` 的 `{` 之后抽每一臂，返回 {pat, body}。
 *  臂边界 = 所有括号深度为 0 处的 `,`、`;`，以及**把臂体收尾的那个 `}`**：
 *  Rust 允许块体臂后面不写逗号，只认逗号/分号就会把后一臂并进前一臂（实测错过两次）。 */
function matchArms(src, openBrace) {
  const arms = []
  const n = src.length
  let i = openBrace + 1, start = i, br = 0, pa = 0, sq = 0
  const push = (chunk) => {
    const at = chunk.indexOf('=>')
    if (at < 0) return
    arms.push({ pat: chunk.slice(0, at).replace(/\s+/g, ' ').trim(), body: chunk.slice(at + 2) })
  }
  while (i < n) {
    const c = src[i]
    if (c === '"' || c === "'" || c === '`') {
      i++
      while (i < n && src[i] !== c) { if (src[i] === '\\') i++; i++ }
    } else if (c === '{') { br++ } else if (c === '}') {
      const at0 = br === 0 && pa === 0 && sq === 0
      if (at0) { push(src.slice(start, i)); break }   // match 自身的收尾 `}`
      br--
      // 臂体是块且**所有括号深度也回到 0** ⇒ 这一臂结束（Rust 允许块体臂后面不写逗号）。
      // ⚠️ 必须同时要求 pa/sq 为 0：`json!({ … })` 里那个 `}` 收尾时 br 也会回到 0，
      // 早先版本据此切臂，把兜底臂截断在 `404` 之前（H1 ⑤ 钉住的就是这一形）。
      if (br === 0 && pa === 0 && sq === 0) { push(src.slice(start, i)); start = i + 1 }
    } else if (c === '(') pa++; else if (c === ')') pa--
    else if (c === '[') sq++; else if (c === ']') sq--
    else if ((c === ',' || c === ';') && br === 0 && pa === 0 && sq === 0) { push(src.slice(start, i)); start = i + 1 }
    i++
  }
  return arms
}
const MUTATING = /Method::(POST|PUT|PATCH|DELETE)/
/** 会改状态 / 会付代价的信号。**只看形状不看名字**，所以改名逃不掉（B-116-4）。
 *  ⚠️ 这张表是"今天为真"的实测结果（`$TEMP/b117/measure-signals.mjs`：真 handler 里
 *     第一次 `authorize(` 之前，**9 个信号**出现次数全为 0）⇒ 加一条就必须先重测，别凭感觉扩。
 *     ⚠️ 上一版这里写着"13 个"（评审批 117 的 B-117-R3）：13 是我**候选清单**的条数，
 *     落地的是 9 条，而账本/wiki/提交信息都抄了候选清单的数。第一百一十九批之后逐条重测：
 *     真 handler 函数体 2354 字符、第一次 `authorize(` 在第 685 字符 ⇒ 那 685 个字符里
 *     这 9 条**逐条**出现 0 次（量的脚本 `$TEMP/b120/measure.mjs`，不是凭感觉）。 */
const DANGER = [
  [/\.await\b/, '`.await`（任何可阻塞/可消耗资源的异步工作）'],
  [/\breturn\b/, '`return`（提前把响应发出去 = 一条不走鉴权的路径）'],
  [/\.(lock|read|write)\(\s*\)/, '取锁/拿写权限'],
  [/\.insert\(/, '`.insert(`（往共享状态里写）'],
  [/\.push(_str)?\(/, '`.push(`'],
  [/\bexecute(_batch|_cached)?\s*\(/, '执行 SQL'],
  [/\.(save|store|set_[a-z_]+)\s*\(/, '持久化/写字段'],
  [/\bspawn\s*\(/, '起任务'],
  [/\b(fs|std::fs)::/, '碰文件系统'],
]
/** 函数体（从 `fn <name>` 的 `{` 到配平收尾）+ 里面的臂表 + 第一次 authorize 的位置。 */
function handlerOf(src, fnName) {
  const at = src.indexOf(`fn ${fnName}`)
  if (at < 0) throw new Error(`找不到 \`${fnName}\` ⇒ 函数被改名/搬走，判据不许在"读不到"上装绿`)
  const open = src.indexOf('{', at)
  if (open < 0) throw new Error(`${fnName} 后面没有 { ⇒ 签名形状变了`)
  let depth = 0, end = -1
  for (let i = open; i < src.length; i++) {
    const c = src[i]
    if (c === '"' || c === "'" || c === '`') { i++; while (i < src.length && src[i] !== c) { if (src[i] === '\\') i++; i++ } }
    else if (c === '{') depth++
    else if (c === '}') { depth--; if (depth === 0) { end = i; break } }
  }
  if (end < 0) throw new Error(`${fnName} 的函数体括号不配平 ⇒ 采集器不能猜它到哪结束`)
  const body = src.slice(open, end + 1)
  const m = body.indexOf('match (')
  const arms = m < 0 ? [] : matchArms(body, body.indexOf('{', m))
  return {
    body, arms,
    authAt: body.search(/authorize\(/),
    routes: arms.map(a => {
      const auth = a.body.indexOf('authorize(')
      const awaitAt = a.body.search(/\.await\b/)
      return {
        pat: a.pat, body: a.body, mutating: MUTATING.test(a.pat), catchAll: !/Method::/.test(a.pat),
        authed: auth >= 0,
        // 名字无关的顺序：臂体里**第一个 `.await`** 必须在 `authorize(` 之后（没 await 也算通过）
        order: auth < 0 ? '无鉴权' : awaitAt < 0 ? '不await' : auth < awaitAt ? '先鉴权' : '乱序',
      }
    }),
  }
}
const dangerIn = (text) => DANGER.filter(([re]) => re.test(text)).map(([, name]) => name)
function walk(d, out = []) {
  if (!existsSync(d)) return out
  for (const e of readdirSync(d, { withFileTypes: true })) {
    if (e.isDirectory()) { if (!SKIP.has(e.name)) walk(join(d, e.name), out) }
    else if (['.rs', '.ts', '.vue'].includes(extname(e.name))) out.push(join(d, e.name))
  }
  return out
}
const declaredTestOnly = new Map()
const readMaskedRs = (relPath) => {
  const pf = join(ROOT, relPath)
  if (!existsSync(pf)) return null
  return stripComments(readFileSync(pf, 'utf8').replace(/\r\n/g, '\n'), true)
}
/** lib 那份 `isTestOnlyFile` 的本地绑壳：reader 与进程级 memo 缓存都吃**本锚的 ROOT**，
 *  所以注入留在锚里、判定逻辑在共用件（第一百九十批整块搬过去，行为一位未改）。
 *  ⚠️ 默认缓存 `declaredTestOnly` 是本锚专属 —— 换 ROOT（例如夹具里那棵合成树）必须像 ⑪ 那样显式传一个新 Map。 */
const isTestOnlyFile = (relPath, read = readMaskedRs, cache = declaredTestOnly) => isTestOnlyFileOf(relPath, read, cache)

// 免鉴权路由登记表。**每条都要给一条仍可 grep 的证据**，否则"只读/兜底"就成了随口一说。
const AUTH_FREE = [
  { pat: '(Method::GET, "/.well-known/agent.json")', needle: 'agent_card(&st', why: 'RFC 8615 发现端点：内容只有能力声明，不碰任何任务/会话状态' },
  { pat: '_', needle: 'not found', why: '路由兜底 arm：返回 404 + "not found"，不改状态。⚠️ 这条**只是正面证据**；'
    + '"它不改状态"由 H2 的负向判据守（兜底臂里出现任何写状态信号即红）—— 上一版拿 `404` 当唯一证据，'
    + '被 `let code = 404;` 白拿（评审 B-116-3）' },
]
// 监听面登记表：**每一个 bind occurrence 一条**（key = 文件 + 该处前 60 字符里的 needle）。
// ⚠️ 三条 why 都改成本批实测过的话：上一版里 mock.rs 那条（"它其实编进了产物"）是**假的**，见文件头。
const BIND_FACE = [
  { file: 'src-tauri/crates/yeli-core/src/a2a/server.rs', needle: 'TcpListener::bind((host, port))', testOnly: false,
    why: '唯一可绑非回环的面（host 来自配置）⇒ 必须 Bearer 鉴权，这条由 H2 守' },
  { file: 'src-tauri/crates/yeli-core/src/media/mock.rs', needle: '"127.0.0.1", 0', testOnly: true,
    why: '媒体供应商的本地 mock：回环 + 随机端口，无鉴权。它不进产物是靠**父声明**（`media/mod.rs:28` 的 `#[cfg(test)] pub mod mock;`）'
    + '⇒ H3 因此要看父链，只看本文件的标记会把它读成产品代码' },
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/stream/integration_tests/mock_stream.rs', needle: '"127.0.0.1:0"', testOnly: true,
    why: '集成测试用的假上游：回环 + 随机端口；2026-12-05 起该测试模块拆成整文件（`stream.rs` 里 `#[cfg(test)] mod integration_tests;` ⇒ `stream/integration_tests/mock_stream.rs`），bind 点靠父声明链判定只进测试构建' },
  // 第一百八十六批（#55 的确定性修法）新加的那一格 bind：回环、随机端口、绑完立刻 drop。
  // ⚠️ 这句 testOnly 靠的是包住它的 `#[cfg(test)] mod tests`（本文件的标准形），**不是**异步测试属性那条
  // —— 我第一版把它写成"#25 的真载体证据"，是**假归因**：把 `TEST_FN_ATTR` 退回 false 跑一遍，
  // 红的是 H1（⑬ 那十格），H3 照样绿 ⇒ 这一行对 #25 没有鉴别力。#25 的真载体仍是那些"整文件都是测试"
  // 的模块（门挂在父级；条数会漂 ⇒ 要数就现跑 `isTestOnlyFile`）。
  // 2026-10-14 陪伴与身体 mock-app 冒烟：关怀链打到本机假 LLM（OpenAI 兼容应答）。整文件是 `#[cfg(test)] mod companion_smoke;`
  // （lib.rs 末尾声明，父链可证），回环 + 随机端口，无鉴权，不进产物。
  { file: 'src-tauri/crates/yeli-core/src/companion_smoke.rs', needle: '"127.0.0.1:0"', testOnly: true,
    why: '关怀链冒烟的假 LLM 对端：回环 + 随机端口，无鉴权；整文件只在测试构建里（父声明 `#[cfg(test)] mod companion_smoke;`）' },
  // 2026-12-07 阶段四 Commit 2：IM 渠道协议回归用的本地 mock 网络层（mock HTTP 服务器 + mock QQ 网关 WS 监听）。
  // 整文件是 `im/mod.rs` 里 `#[cfg(test)] pub(crate) mod mock_net;`（父声明链可证），回环 + 随机端口，无鉴权，不进产物。
  // 生产路径的 WebSocket 仍必经 `validate_ws_url`（只放行 QQ 网关域名的 wss://）；这里的本地 WS 监听只能经
  // 测试构建独有的 LocalWsConnector 接入。
  { file: 'src-tauri/crates/yeli-core/src/im/mock_net.rs', needle: '"127.0.0.1:0"', testOnly: true,
    why: 'mock HTTP 服务器（iLink / QQ OpenAPI 回归）：回环 + 随机端口，无鉴权，只在测试构建里' },
  { file: 'src-tauri/crates/yeli-core/src/im/mock_net.rs', ord: 1, needle: '"127.0.0.1", 0', testOnly: true,
    why: 'mock QQ 网关 WS 监听（bind_ws）：回环 + 随机端口，无鉴权，只在测试构建里；生产 WS 出站门禁不受影响' },
  { file: 'src-tauri/crates/yeli-core/src/media/client.rs', needle: '"127.0.0.1:0"', testOnly: true,
    why: '传输失败用例的"占位端口"：绑随机端口后立刻 drop ⇒ 断的是"没人听"，回环、无鉴权、只在测试构建里' },
]

test('H1 采集器自检：切臂 / 函数级守卫 / 作用域识别与父链 / 字符串里的词不算谓词，各钉一条（条数不写在标题里 ⇒ 加一格不用改标题）', () => {
  const R = (s) => handlerOf(s, 'handle_request').routes
  // ⑧ 「这条 mod 声明自身挂没挂着 cfg(test)」——第一百一十九批评审 B-117-R1 的那一格
  assert.equal(cfgTestOnModDecl('#[cfg(test)]\npub mod mock;\n', 'mock'), true,
    '正常一形都不认 ⇒ 父链判据整个是死的')
  assert.equal(cfgTestOnModDecl('#[cfg(test)]\n#[allow(dead_code)]\npub mod mock;\n', 'mock'), true,
    '属性叠了两条时必须仍然认得出来（紧邻声明的不是 cfg 那条，不等于它上面没有）')
  assert.equal(cfgTestOnModDecl('#[cfg(test)]\nmod unrelated;\npub mod mock;\n', 'mock'), false,
    '不相干的 #[cfg(test)] 遮不住它下面那条**无条件**的 `pub mod mock;` ⇒ 判 true 就等于"mock 进了产物而锚照样绿"')
  assert.equal(cfgTestOnModDecl('#[cfg(test)]\npub(crate) mod mock;\n', 'mock'), true,
    '`pub(crate) mod` 也是声明 ⇒ 多了可见性就读不到，等于把这条判据按可见性漏放')
  assert.equal(cfgTestOnModDecl('#![cfg(test)]\npub mod mock;\n', 'mock'), false,
    '文件级内属性不归这个函数管（它 gate 的是整个文件，由 testScopeRanges 认）⇒ 两处各判各的，不许重叠')
  // ⑨ `testScopeRanges` 的两条新口径（B-117-R2 + 我自己复查这条尺子时发现的 cfg_attr 方向错）
  const wholeFile = '#![cfg(test)]\nfn f() { bind() }\n'
  const rs = testScopeRanges(wholeFile)
  assert.equal(rs.length, 1, '文件首 `#![cfg(test)]` ⇒ 整个文件是**一段**测试作用域')
  assert.ok(rs[0][0] === 0 && rs[0][1] >= wholeFile.length,
    `区间没盖到文件尾（实得 ${JSON.stringify(rs)}）⇒ bind 仍被当产品码，就是 B-117-R2 那个误报`)
  assert.deepEqual(testScopeRanges('#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]\nfn f() { bind() }\n'), [],
    '`#![…` 不等于测试段：`cfg_attr` 从不 gate 编译（main.rs:2 就是这一形，判错等于整个 main.rs 隐形）')
  assert.deepEqual(testScopeRanges('#[cfg_attr(not(test), allow(dead_code))]\npub async fn f() { bind() }\n'), [],
    '真仓 `ai_chat/turn_persist.rs:971` 正是这一形 —— 拿 cfg_attr 划段会把**生产构建里的函数**判成只进测试，方向是静默放过')
  // ⑩ 评审 B-120-3/5 的那三种**合法写法**（全都是"真只进测试被判成产品码"= 响亮误报，会逼人把判据改松）
  assert.ok((() => { const r = testScopeRanges('#![allow(dead_code)]\n#![cfg(test)]\nfn f() { bind() }\n'); return r.length === 1 && r[0][0] === 0; })(),
    '文件首有**多条**内属性时 cfg(test) 不在第一条也得认 —— Rust 本来就允许内属性任意顺序')
  assert.equal(cfgTestOnModDecl('#[cfg(all(not(feature = "y"), test))]\npub mod mock;\n', 'mock'), true,
    'cfg 谓词里有嵌套括号：`[^)]*` 跨不过 `not(...)` 的右括号 ⇒ all(not(feature), test) 被漏判')
  assert.equal(cfgTestOnModDecl('#[cfg(test, feature = "x")]\npub mod mock;\n', 'mock'), true,
    '裸多谓词 `cfg(test, feature = "x")` 在 Rust 里就是 AND，真只进测试')
  assert.equal(cfgTestOnModDecl('#[cfg(not(test))]\npub mod mock;\n', 'mock'), false,
    '反向不许失守：`not(test)` 是"产品才编译"，判成测试段就等于静默放过')
  assert.equal(cfgTestOnModDecl('#[cfg(any(test, feature = "z"))]\npub mod mock;\n', 'mock'), false,
    '`any(...)` 里的 test 不必然成立 ⇒ 保守判"不是测试门"（宁可误报，不可放过）')
  // ⑫ 评审批 123 的 B-123-1：**字符串里的词不许当 cfg 谓词**。
  // ⚠️ 第一百三十批按评审批 126 的 B-126-1 改口：原写"这三格修前全判 true"是**假话**。
  //    在**消费方** `cfgTestOnModDecl` 这一层用两版 lib 实测（切片脚本 `$TEMP/b130/consumer.mjs`）：
  //    feature 两格 = 旧 true / 新 false（有牙）；而我原来那格 doc 串里带 `]` 的夹具 = 旧 false / 新 false ——
  //    属性切片 `#\[[^\]]*\]` 在字符串内部就把 `]` 当收尾，截出来的半截串里没有配平的 `cfg(…)` ⇒ 缺陷被侥幸抵消，
  //    那一格从来不是牙。⇒ 真正可达、修前为 true 的是**串内不带 `]`** 那一形，下面补上并断 false。
  // ⚠️ 这一组**故意不用一串 assert.equal**：串起来只有第一条失败的文案会出现在输出里 ⇒ "哪一格被修好抓住"没法归因
  //   （第一百一十四批那条"多臂共用一条断言会互相掩盖"的同族）。改成整组一次 deepEqual，标签逐格对账，
  //   红的时候输出里同时出现**所有**不该为 true 的格子。
  const strCells = [
    ['#[cfg(feature = "test")]\npub mod mock;\n', false, 'feature 名里带 test ⇒ 不是"只进测试"的证明（feature 可默认开启，那就在产物里）'],
    ['#[cfg(feature = "test-utils")]\npub mod mock;\n', false, '带后缀的同形：`\\btest\\b` 在串内照样命中，词边界挡不住'],
    ['#[doc = "示例见 cfg(test) 一节"]\npub mod mock;\n', false, 'doc 串里引用 cfg(test)（串内无 ] ⇒ 切片不截断；批 126 实测修前 true）'],
    ['#[doc = "用法见 #[cfg(test)] 一节"]\npub mod mock;\n', false, '同上一形但串内带 ]：切片会截断 ⇒ 修前就 false，这格只记录行为、不是牙（批 126 的 B-126-1）'],
    ['#[cfg(all(feature = "mock", test))]\npub mod mock;\n', true, '反向护栏：抹字符串不许把真谓词一起抹掉 —— 串外那个 test 还在，必须仍 true'],
  ]
  assert.deepEqual(strCells.map(([s, , label]) => `${cfgTestOnModDecl(s, 'mock')} ${label}`),
    strCells.map(([ , want, label]) => `${want} ${label}`),
    '字符串里的词被当成 cfg 谓词（或反向护栏失守）⇒ 逐格见上面 diff')
  // ⑬ **异步测试属性**（任务 #25）：`#[tokio::test]` / `#[test_log::test]` 与带参数的 `#[tokio::test(…)]`
  //    也是"这段只进测试构建"的证明。缺它的时候本仓 5 个"整文件都是测试"的模块（门在父级
  //    `#[cfg(test)] mod xxx;` 上、逐文件扫的尺子看不见）里 **48 个**异步测试函数体被当产品码读。
  // 期望值**全部来自裁判读数**（`node node_modules/b182async/cells.mjs`，同一份 shipped lib），不是我对着自己的正则猜的。
  const asyncCells = [
    ['#[tokio::test]\nasync fn f() { bind() }\n', true, 'tokio 裸形'],
    ['#[tokio::test(start_paused = true)]\nasync fn f() { bind() }\n', true, '带参数的异步测试属性（真仓 10 处）'],
    ['#[test_log::test]\nasync fn f() { bind() }\n', true, '别的 crate 的同族形'],
    ['#[tokio::test]\n#[ignore]\nasync fn f() { bind() }\n', true, '属性叠了两条也必须认得'],
    ['#[cfg(test)]\nmod t {\n    #[tokio::test]\n    async fn f() { bind() }\n}\n', true, '套在 cfg(test) mod 里：外层已覆盖，内层再切一段不冲突'],
    ['#[test_case(1, 2)]\nfn f() { bind() }\n', false, '`test_case` 名字里带 test 但**不是**测试属性 ⇒ 不许把匹配面扩到"含 test 的名字"'],
    ['#[rustfmt::skip]\nfn f() { bind() }\n', false, '路径段里没 test 收尾 ⇒ 不是门'],
    ['#[cfg_attr(not(test), test)]\nfn f() { bind() }\n', false, 'cfg_attr 从不 gate 编译（本文件 ⑨ 那条同族反例，换个宿主再钉一次）'],
    ['#[tokio::test]\nasync fn f() { bind()\n', false, '花括号不配平 ⇒ 不猜区间（宁可误报也不静默放过）'],
    ['#[tokio::test]\nmod x;\nfn f() { bind() }\n', false, '属性挂在**声明**（分号收尾）上 ⇒ 本体在别处，不许把后面的码划进测试段'],
  ]
  const coversBind = (src) => {
    const at = src.indexOf('bind()')
    return testScopeRanges(src).some(([a, b]) => at >= a && at <= b)
  }
  assert.deepEqual(asyncCells.map(([s, , label]) => `${coversBind(s)} ${label}`),
    asyncCells.map(([ , want, label]) => `${want} ${label}`),
    '异步测试属性的覆盖面变了 ⇒ 逐格见上面 diff（true 那几格塌了 = 测试夹具被当产品码 = 响亮误报；false 那几格翻了 = 打开静默放过通道）')
  // ⑪ 父声明链。上一批我只测了 `cfgTestOnModDecl` 的字符串，**链本身**退回旧写法时四条判据全绿
  //    = 修了等于没修（评审 B-120-4）⇒ 这里注入一棵合成树，把两级链与 crate 根那两种形状钉住。
  const askTree = (files) => (rel) => {
    const read = (r) => (r in files ? files[r] : null)
    return isTestOnlyFile(rel, read, new Map())
  }
  const twoLevel = askTree({ 'a.rs': '#[cfg(test)]\npub mod b;\n', 'a/b/mod.rs': 'pub mod c;\n', 'a/b/c.rs': '' })
  assert.equal(twoLevel('a/b/mod.rs'), true,
    '`a/b/mod.rs` 的模块名是目录名 b ⇒ a.rs 上的 cfg(test) 必须传到它（这一支的 modName 以前留成空串）')
  const crateRoot = askTree({ 'crate/src/lib.rs': '#[cfg(test)]\npub mod media;\n', 'crate/src/media/mod.rs': 'pub mod mock;\n' })
  assert.equal(crateRoot('crate/src/media/mod.rs'), true,
    '顶层模块的父是 **crate 根的 lib.rs** —— 上一版候选里没有 lib/main，这条链在根上断掉 ⇒ 合法写法误报')
  const ungated = askTree({ 'crate/src/lib.rs': 'pub mod media;\n', 'crate/src/media/mod.rs': '' })
  assert.equal(ungated('crate/src/media/mod.rs'), false,
    '父没 gate 就必须 false —— 不许把"读不到/没匹配"当成"有测试门"（那是放过方向）')
  // ⑫ 第一百九十批搬完顺手量真仓时抓到的误判：`src/x.rs` 这种**顶层普通模块**（真仓 `feature_verify.rs`、
  //    `real_machine_verify.rs`，都由 `yeli-core/src/lib.rs` 的 `#[cfg(test)] mod …;` 声明）今天读成 false，
  //    因为"补 lib.rs/main.rs 候选"那一步当初只加在 `base === 'mod'` 那一支（B-120-4 修的是 `a/b/mod.rs` 形状）。
  //    ⇒ 期望 **true**；这条先红，修的是候选表，不是这条期望。
  const topPlain = askTree({ 'crate/src/lib.rs': '#[cfg(test)]\nmod feature_verify;\n', 'crate/src/feature_verify.rs': '' })
  assert.equal(topPlain('crate/src/feature_verify.rs'), true,
    '顶层普通模块的父是 `src/lib.rs` —— 非 mod 分支不补这两个候选，"整文件都是测试"的模块就被下游锚当产品码读')
  // ① 块体臂后面**没有逗号**也必须切开 —— 真文件就是这个形状
  const blocky = `async fn handle_request<R>(req: Request) -> Result {
    match (method, path.as_str()) {
        (Method::GET, "/x") => Ok(a()),
        (Method::POST, "") => { let ok = authorize(h, t); if !ok { return b() } let x = read_body_limited(req).await; c(x) }
        _ => Ok(not_found(404)),
    }
}`
  const a1 = R(blocky)
  assert.equal(a1.length, 3, `块体臂后没逗号时被并成 ${a1.length} 臂 ⇒ 免鉴权臂这件事根本没在量`)
  assert.deepEqual(a1.map(r => r.pat), ['(Method::GET, "/x")', '(Method::POST, "")', '_'])
  assert.deepEqual(a1.map(r => r.order), ['无鉴权', '先鉴权', '无鉴权'])
  assert.deepEqual(a1.map(r => r.mutating), [false, true, false])
  assert.deepEqual(a1.map(r => r.catchAll), [false, false, true], '`_` 必须被认成兜底臂（它的模式里没有 Method）')
  assert.equal(a1[1].pat, '(Method::POST, "")', '元组里的逗号把臂切断了')
  // ③ 顺序判据**不比名字**：读 body 的函数改名成任意名字，只要 `.await` 在 authorize 之前就必须报乱序
  const renamed = R(`async fn handle_request<R>(req: Request) -> Result {
    match (method, path.as_str()) {
        (Method::POST, "") => { let body = slurp_whatever(req.into_body()).await; if !authorize(h, t) { return deny() } ok(body) }
        _ => Ok(404),
    }
}`)
  assert.deepEqual(renamed.map(r => r.order), ['乱序', '无鉴权'], '改名就失明 = 评审 B-116-4 那一格')
  // ④ 注释里的 `authorize(` 不算数（注释已被 stripComments 抹平）
  const commented = R(`async fn handle_request<R>(req: Request) -> Result {
    match (method, path.as_str()) {
        // 这里本来会 authorize(h, t)，但那行被删了
        (Method::POST, "") => { let body = read_body_limited(req).await; ok(body) }
        _ => Ok(404),
    }
}`)
  assert.deepEqual(commented.map(r => r.authed), [false, false], '注释里的 authorize 被当成真鉴权 ⇒ 这条判据就白装了')
  assert.equal(commented.filter(r => r.mutating && !r.authed).length, 1, '未鉴权的写方法路由必须被抓到')
  // ⑤ 宏调用里的块（`json!({ … })`）收尾那个 `}` **不是**臂边界
  const macro = R(`async fn handle_request<R>(req: Request) -> Result {
    match (method, path.as_str()) {
        (Method::POST, "/p") => { authorize(h, t); ok() }
        _ => err(json!({ "error": "not found" }), 404),
    }
}`)
  assert.equal(macro.length, 2)
  assert.ok(macro[1].body.includes('404'), `兜底臂被截断成 ${JSON.stringify(macro[1].body)} ⇒ 括号里的块当成了臂边界`)
  // ⑥⑦ 函数级守卫：`match` **之前**的提前 return 也要被抓（B-116-2 那一格），以及没有 authorize 的函数
  const guarded = `async fn handle_request<R>(req: Request) -> Result {
    if path == "/backdoor" { st.tasks.lock().unwrap().insert("x", 1); return Ok(ok(1)) }
    match (method, path.as_str()) {
        (Method::POST, "") => { authorize(h, t); read_body(req).await; ok() }
        _ => Ok(404),
    }
}`
  const h = handlerOf(guarded, 'handle_request')
  assert.ok(h.authAt > 0, '夹具里 authorize 应该在')
  assert.deepEqual(dangerIn(h.body.slice(0, h.authAt)).length >= 2, true,
    `match 之前的 return + 写状态必须被函数级守卫看到，实得 ${JSON.stringify(dangerIn(h.body.slice(0, h.authAt)))}`)
  const noauth = handlerOf(`async fn handle_request<R>(req: Request) -> Result {
    match (method, path.as_str()) { (Method::POST, "") => { ok() } _ => Ok(404) }
}`, 'handle_request')
  assert.equal(noauth.authAt, -1, '整个函数里没有 authorize( ⇒ 必须报"读不到"，不许当"无需鉴权"')
})

test('H2 免鉴权路由零位线：臂表逐条在册 + 兜底臂不许改状态 + authorize 之前不许付代价/提前返回', () => {
  const src = stripComments(readFileSync(join(ROOT, HANDLER), 'utf8').replace(/\r\n/g, '\n'), true)
  const h = handlerOf(src, 'handle_request')
  const drift = []
  assert.ok(h.arms.length >= 3, `只切出 ${h.arms.length} 臂 ⇒ 采集面比现实少，零位线会是假的绿`)
  if (h.authAt < 0) drift.push('handle_request 里根本没有 `authorize(` ⇒ 整个面变成不鉴权')
  // ① 函数级：第一次 authorize 之前不许出现"付代价 / 提前返回 / 写状态"（**这条管的是 match 之外的路径**）
  for (const name of dangerIn(h.body.slice(0, Math.max(0, h.authAt)))) {
    drift.push(`authorize() 之前出现 ${name} ⇒ 未鉴权方无需通过路由表就能触发它（函数级守卫）`)
  }
  // ② 臂级：免鉴权臂逐条在册，且在册的正面证据仍可 grep
  const free = h.routes.filter(r => !r.authed)
  for (const r of free) {
    const e = AUTH_FREE.find(x => x.pat === r.pat)
    if (!e) { drift.push(`未登记的免鉴权臂: ${r.pat} ⇒ 要么补鉴权，要么写清"它为什么不改状态"再登记`); continue }
    if (!r.body.includes(e.needle)) drift.push(`${r.pat} 的在册证据「${e.needle}」不在臂体里了 ⇒ 那句"只读/兜底"不再成立，重新判`)
  }
  for (const e of AUTH_FREE) if (!free.some(r => r.pat === e.pat)) drift.push(`在册免鉴权臂已消失（现在它鉴权了？删掉这条登记）: ${e.pat}`)
  for (const r of h.routes.filter(r => r.mutating && !r.authed)) drift.push(`会改状态的路由不鉴权: ${r.pat}`)
  for (const r of h.routes.filter(r => r.order === '乱序')) drift.push(`${r.pat}: 臂体里第一个 .await 排在 authorize() 之前 ⇒ 未鉴权方仍可先付代价`)
  // ③ 兜底臂（模式里没有 Method 的臂）**负向**判据：不许出现任何写状态信号 —— 正面 needle 挡不住
  //    `let code = 404;` 这种白拿（B-116-3），而 `mutating` 按模式永远判不到 `_`。
  for (const r of h.routes.filter(r => r.catchAll && !r.authed)) {
    const d = dangerIn(r.body)
    if (d.length) drift.push(`兜底臂 \`${r.pat}\` 里出现 ${JSON.stringify(d)} ⇒ "它只返回 404"这句话不再成立（它会改状态又不鉴权）`)
  }
  assert.deepEqual(drift, [], drift.length ? `\n  ${drift.join('\n  ')}` : '')
})

test('H3 监听面：**逐 bind occurrence** 在册，"只绑回环 / 只在测试里"两句话都要仍可证', () => {
  const seen = {}
  for (const f of walk(join(ROOT, 'src-tauri'))) {
    const relPath = f.slice(ROOT.length + 1).split('\\').join('/')
    const src = stripComments(readFileSync(f, 'utf8').replace(/\r\n/g, '\n'), true)
    const scopes = testScopeRanges(src)
    let k = 0
    for (const m of src.matchAll(/TcpListener::bind/g)) {
      seen[`${relPath}#${k++}`] = {
        at: src.slice(m.index, m.index + 60),
        // 包住**这一个** bind 的 cfg(test) 块；文件或父声明整块是测试段时也算
        testOnly: scopes.some(([a, b]) => m.index > a && m.index < b) || isTestOnlyFile(relPath),
      }
    }
  }
  const drift = []
  const face = new Set(BIND_FACE.map(e => `${e.file}#${e.ord ?? 0}`))
  for (const [key, v] of Object.entries(seen)) {
    const [file, n] = key.split('#')
    const e = BIND_FACE.find(x => x.file === file && Number(x.ord ?? 0) === Number(n))
    if (!e) { drift.push(`未登记的监听点: ${key} ⇒ 绑在哪个接口？谁鉴权？能不能只绑回环？说清再登记（今天这里读到 ${JSON.stringify(v.at.slice(0, 40))}）`)
      continue }
    if (!v.at.includes(e.needle)) drift.push(`${key}: bind 处的在册证据「${e.needle}」不在了（现在是 ${JSON.stringify(v.at)}）⇒ 登记里那句"${e.testOnly ? '只在测试里' : '可对外，所以必须鉴权'}"不再成立`)
    if (e.testOnly && !v.testOnly) drift.push(`${key}: 登记说这个 bind 在测试作用域里，现在不是 ⇒ 这个监听者进了产物代码`)
  }
  for (const e of BIND_FACE) if (!face.has(e.file + '#' + (e.ord ?? 0))) throw new Error('BIND_FACE 内部 key 构造错了')
  for (const e of BIND_FACE) if (!(e.file + '#' + (e.ord ?? 0) in seen)) drift.push(`在册监听点已消失（改名、删了，或它已经不是该文件的第 ${(e.ord ?? 0) + 1} 个 bind？把这条收掉）: ${e.file}#${e.ord ?? 0}`)
  assert.ok(Object.keys(seen).length >= 3, `只扫到 ${Object.keys(seen).length} 个 bind（<3）⇒ 扫描路径或扩展名变了，"没有新监听者"是假话`)
  assert.deepEqual(drift, [], drift.length ? `\n  ${drift.join('\n  ')}` : '')
})

/** H4/H4b 的采集面 = **tracked** 文件（`git ls-files -z`）。
 *  换成 tracked 口径是第一百二十九批做的，因为工作树遍历的读数会随本地忽略产物漂移
 *  （评审批 123 的 B-123-2：面 525 = tracked 404 + 121 个 `src-tauri/bindings/` 忽略产物，把 vendor 放回来又是 535
 *  ⇒ 三个数说的是三件事）。`-z` 是必须的：默认输出会给非 ASCII 路径**加引号** ⇒ 中文文件名整批漏采。
 *  ⚠️ 第一百三十三批把筛法从**扩展名白名单**换成**二进制/文档黑名单**：白名单是评审批 129 的 B-129-2 点名的洞
 *  ——往 `.jsx`/`.py`/`.sh`/无扩展名的 `Dockerfile`/`.github/actions/` 里插一条 ACAO 全绿（实测 5 格一声不响），
 *  因为采集器根本不认识那些文件。黑名单的方向是"新增任何源码类型默认在面上"，代价是要显式排掉二进制与散文。
 *  这张面**当前有多少文件、分成哪些类别**不写在注释里 —— 那是第二份真相（本项目为这条删过三次）。
 *  数量由判据自己现算：H4c 逐类断"至少一个文件在面上"，H4e 断"面上出现的每一类都必须被认领或被排除"。
 *  要看当次读数：`CORS_DUMP=1 node --test scripts/http-auth-surface.test.mjs`（H4e 会打印类别表）。 */
const CORS_BINARY_EXT = new Set(['.png', '.jpg', '.jpeg', '.gif', '.webp', '.ico', '.icns', '.woff', '.woff2', '.ttf', '.eot', '.otf',
  '.zip', '.gz', '.tgz', '.7z', '.pdf', '.wasm', '.exe', '.dll', '.so', '.dylib', '.mp3', '.mp4', '.webm', '.bin', '.lock', '.orig', '.spdx', '.0'])
/** 散文类：写一句"服务端应返回 Access-Control-Allow-Origin"的教程不是 CORS 代码。排除它们 = 一个**明写的**取舍，
 *  代价是"文档里真长出可执行片段"看不见 —— 记进 H4c 的在册未覆盖，别当已覆盖。 */
const CORS_PROSE_EXT = new Set(['.md', '.txt'])
// 剥注释只对"有注释语法"的扩展名做；其余（.toml/.yaml/.json/.html/无扩展名…）按原文扫 ⇒ 宁响不哑
const CORS_COMMENT_EXT = new Set(['.rs', '.ts', '.tsx', '.vue', '.js', '.mjs', '.cjs', '.jsx'])
const CORS_PRODUCT_PREFIX = ['src/', 'src-tauri/', 'scripts/', '.github/workflows/', '.github/actions/']
// `.qoder/skills/` 于 2026-10-23 连同生成的知识库快照一起从索引里移除（Agent 工具安装的第三方 skill 包，
// 见 .gitignore）⇒ 这一棵不再在面上。`.skill/` 于 2026-11-26 同理移出索引（同一批第三方 skill 包的 qoder 版本地副本，
// 见 .gitignore）⇒ 只剩 `.github/skills/` 这一棵在面上。
const CORS_VENDORED_PREFIX = ['.github/skills/']
/** 面内代码类别（H4c 逐类断"至少一个文件在面上"——总数量抓不到"整类缺席"，那是本项目栽过两次的一格）。
 *  "只许变长"从第一百三十九批起**由 H4e 钉住**（此前只是注释 ⇒ 两行锚内编辑就能把一类悄悄挪出面，
 *  那是一次全绿的洗白提交；评审批 133 的 B-133-1）。`.svg` 归**代码类**而不是二进制类：它是 XML 文本、
 *  能内嵌 `<script>`，而且就在扫描面上（`.png`/`.ico` 那类位图才是二进制）。 */
const CORS_CODE_CATEGORIES = ['.rs', '.ts', '.vue', '.mjs', '.cjs', '.json', '.html', '.yml', '.yaml', '.css', '.toml', '.ps1', '.xml', '.svg']
/** **退役类别**（阶段三 Commit 3，2026-12-05）：曾在认领表里、但面上已**没有任何文件**的扩展名。
 *  认领表（上面那行）要求每一类在面上≥ 1 个文件（H4），而 H4e ③ 又规定认领表“只许变长”——于是“那一类的最后一个文件被合法删掉”
 *  这件事两头都过不去。本表是**唯一**的出口，且收得很紧：
 *   ① 退役类别在面上必须真的**一个文件都没有**（H4e ④）——有就说明它该被认领，不是退役 ⇒ 退役不可能把任何受扫文件挪出面；
 *   ② 不得同时留在认领表或黑名单里（二选一，不给“到底扫不扫”留歧义）；
 *   ③ 每条必须写明 `why`（哪个文件、因何移除），且条目形状固定（`ext` + `why`）。
 *  ⚠️ 退役 ≠ 放行：该扩展名一旦再次出现在面上，H4e ①（未认领扩展名）照旧变红，必须重新认领它。 */
const CORS_RETIRED_CATEGORIES = [
  { ext: '.js', why: '唯一的 .js 是 src-tauri/vendor/tauri-plugin-sql/api-iife.js（vendor fork 的构建产物）；阶段三 Commit 3 移除 tauri-plugin-sql 整条链时该文件随 vendor 目录一并删除，面上再无 .js' },
]
/** 无扩展名文件（`.gitignore`/`LICENSE`/`.gitattributes`…）没有 `extname`，三张扩展名表都盖不住 ⇒ 当成单独一类认领。
 *  下限只断"这一类存在且确实在面上"，不写"今天有几个" —— 那个数一旦落进注释就是第二份真相。 */
const CORS_NOEXT_MIN = 1
/** 塌方哨兵（不是快照）：这一档只有"采集器整个坏了"才碰得到 —— 实测面 520 余，删掉一整类也不会掉到 100 以下。 */
const CORS_COLLAPSE_FLOOR = 100
/** vendored 面的塌方哨兵（同样不是快照）。与产品面分开：2026-11-26 `.skill/` 退出索引后 vendored 面只剩 `.github/skills/impeccable`
 *  一棵（当时实测 64 个可扫文件），再拿 100 去卡会把一次正常的退索引诬成「采集失效」。这一档只报「面全空或近乎全空」；
 *  登记文件确实在面上那条（H4b 末尾）才是真正钉账的。 */
const CORS_VENDORED_COLLAPSE_FLOOR = 20
/** 面内（含根级）的无扩展名文件、以及"整张面有多大"都不再钉精确值；精确值只留**vendored 树**那一档（H4b 自己有账）。 */
/** 面内的豁免行：每条必须带**可在该文件里 grep 到的证据 needle**，且这一行不许变成僵尸（H4 里双向对账）。
 *  ⚠️ 第一百三十三批（B-129-1）：这三项检查原来**全由这一行自己满足** —— needle 就写在声明里 ⇒ 把 H4 自检数组
 *  里那条 `http::header::ACCESS_CONTROL_ALLOW_METHODS` 整段删掉照样 5/5 绿；needle 换成只存在于声明里的随机 token
 *  也照样绿；给产品码插一条真 ACAO 再加一行豁免 = 全绿 ⇒ "零成本自批通道"。修 = ① 出处检查在**抹掉声明块之后**的
 *  文本里找 needle；② 每行带 `hits` 并与实得条数**全等**；③ 新增豁免必须能在 **`HEAD~1` 那张表**里找到（H4d 的棘轮）。 */
const CORS_EXEMPT = [
  { file: 'scripts/http-auth-surface.test.mjs', needle: 'http::header::ACCESS_CONTROL_ALLOW_METHODS', hits: 7,
    why: '本锚自己的"三种拼法"正则自检字符串 ⇒ 它必然命中，但那是判据不是产品码（2026-10-23：.qoder/skills 那条 vendored 登记退场，自指命中从 9 降到 8；2026-11-26：.skill 那条同理退场，8 → 7）' },
]
/** vendored 树的 CORS 现状（第三方 impeccable 的开发期 live-server，md5 e71cc1ca）。曾是三棵树各一份逐字相同的副本；
 *  `.qoder/skills/`（2026-10-23）与 `.skill/`（2026-11-26）先后退出索引，只剩这一行。 */
const CORS_VENDORED = [
  { file: '.github/skills/impeccable/scripts/live-server.mjs', hits: 3, needle: "res.setHeader('Access-Control-Allow-Origin', '*')" },
]
const corsTracked = () => {
  let out
  try { out = execFileSync('git', ['ls-files', '-z'], { cwd: ROOT, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 }) }
  catch (e) { assert.fail(`git ls-files 失败 ⇒ 面取不到，"零 CORS"这句话没有依据：${e.message}`) }
  return out.split('\0').filter(Boolean)
}
/** 按前缀 + **黑名单**筛面；`rootLevel = true` 时**根级**文件（`vite.config.ts`、`index.html`、`Dockerfile`、`LICENSE`…）
 *  也算面内 —— 第一百二十九批第一版把这两个条件写成互斥三元 ⇒ `vite.config.ts` 被自己的筛法筛掉，
 *  即"要堵的那条通道恰好被采集器漏掉"（H4 里有一条专门断它在面上）。 */
const corsFace = (all, prefixes, rootLevel = false) => all.filter((p) => {
  const e = extname(p).toLowerCase()
  if (CORS_BINARY_EXT.has(e) || CORS_PROSE_EXT.has(e)) return false
  return (prefixes && prefixes.some((x) => p.startsWith(x))) || (rootLevel && !p.includes('/'))
})
/** 头名字面量（`Access-Control-*` / `ACCESS_CONTROL_*`）**或**"配置里直接把跨源打开"的旗标。
 *  后者是第一百三十三批按评审批 129 的 B-129-2 补的：`vite.config.ts` 写 `server: { cors: true }` 不出现任何头名，
 *  但效果就是放开跨源（实测当时全仓 **0 处** ⇒ 加这一形不假红）。 */
const CORS_RE = /access-control-[a-z-]+|ACCESS_CONTROL_[A-Z_]+|(?<![.\w])cors\s*:\s*(?:true|\{)/gi
const corsHits = (rel) => {
  const raw = readFileSync(join(ROOT, rel), 'utf8').replace(/\r\n/g, '\n')
  const src = CORS_COMMENT_EXT.has(extname(rel)) ? stripComments(raw, extname(rel) === '.rs') : raw
  return [...src.matchAll(CORS_RE)].map((m) => m[0])
}

test('H4 CORS 零位线：产品与构建面（src/** + src-tauri/** + scripts/** + .github/** + 根配置）不得出现 Access-Control-* 或 cors 旗标', () => {
  const all = corsTracked()
  const files = corsFace(all, CORS_PRODUCT_PREFIX, true)
  const byExt = new Map()
  for (const p of files) { const e = extname(p).toLowerCase() || '（无扩展名）'; byExt.set(e, (byExt.get(e) || 0) + 1) }
  if (process.env.CORS_DUMP) console.log(`CORS 面：产品/构建 ${files.length} 个、vendored ${corsFace(all, CORS_VENDORED_PREFIX).length} 个、tracked 全集 ${all.length} 个\n类别分布: ` + JSON.stringify(Object.fromEntries([...byExt].sort((a, b) => b[1] - a[1]))))
  // ⚠️ 第一百三十三批（B-129-3）：这里原来是两条**零余量**的精确下限（≥500 / ≥299）。精确下限钉住的是"今天有多少文件"，
  // 而那个数会**合法变小**（删两个 .vue 组件 ⇒ 498 ⇒ 报"采集路径失效"，把一次正常删除诬成采集器坏了）。
  // 换成三样更有意义也更便宜的检查：① 塌方哨兵（只有采集器整个坏掉才碰得到）；② 每个前缀都必须贡献文件；
  // ③ 每个**代码类别**都必须有文件在面上 —— 总数量抓不到"整类缺席"，这一格本项目栽过两次。
  assert.ok(files.length >= CORS_COLLAPSE_FLOOR, `面上只有 ${files.length} 个文件（塌方哨兵 ${CORS_COLLAPSE_FLOOR}）⇒ 采集路径失效，别把"0 处 CORS"当安全。当前分布：${JSON.stringify(Object.fromEntries(byExt))}`)
  for (const pre of CORS_PRODUCT_PREFIX) {
    const inRepo = all.filter((f) => f.startsWith(pre)).length
    const n = files.filter((f) => f.startsWith(pre)).length
    // 只在"这个前缀今天有文件"时要求它贡献到面上：`.github/actions/` 是**前瞻**加进来的（实测 tracked 0 个），
    // 要求它 ≥1 会让这条判据今天就红 —— 那类"为了形状而断"的断言不是覆盖。它由 H4c 的合成夹具钉住。
    if (inRepo === 0) continue
    assert.ok(n >= 1, `前缀 ${pre} 有 ${inRepo} 个 tracked 文件却一个都没进面 ⇒ 这一整块没人扫`)
  }
  for (const ext of CORS_CODE_CATEGORIES) {
    assert.ok(byExt.get(ext) >= 1, `类别 ${ext} 今天不在面上 ⇒ 采集器不认识它（B-129-2 那一型：换扩展名就整体漏采）`)
  }
  assert.ok(byExt.get('（无扩展名）') >= CORS_NOEXT_MIN, '根级无扩展名文件（Dockerfile / LICENSE 那一类）不在面上')
  // ⚠️ 自检还得挡住**面本身被掏空**这一形：只扫 `src/` 时往根 `vite.config.ts` 加一条 ACAO 全绿
  //   （评审批 120 之后一直挂着的任务 #29）⇒ 这里显式要求根配置与 `scripts/` 确实在面上。
  assert.ok(files.includes('vite.config.ts'), '根 `vite.config.ts` 不在面上 ⇒ "开发期放开跨源"这条通道无人看')
  assert.ok(files.some((f) => f.startsWith('scripts/')), 'scripts/ 不在面上 ⇒ 构建期脚本里设 CORS 头无人看')
  const exempt = new Set(CORS_EXEMPT.map((e) => e.file))
  const hits = []
  for (const rel of files) {
    if (exempt.has(rel)) continue
    for (const h of corsHits(rel)) hits.push(`${rel} ${h}`)
  }
  // 豁免行也不许变成僵尸：needle 还在（**在抹掉声明块之后**的文本里找，见 B-129-1）、条数与登记全等，否则这一行是空位
  for (const e of CORS_EXEMPT) {
    assert.ok(files.includes(e.file), `豁免行指的文件不在面上（改名/删了就把这一行收掉）: ${e.file}`)
    assert.ok(withoutExemptBlock(readFileSync(join(ROOT, e.file), 'utf8')).includes(e.needle),
      `豁免依据的 needle 不在 ${e.file} 的**正文**里了（声明块自己不算证据）⇒ 这条豁免失去出处，删掉它或换新证据`)
    const n = corsHits(e.file).length
    assert.ok(n === e.hits, `${e.file}: 豁免登记 ${e.hits} 处 CORS 形状，实得 ${n} 处 ⇒ 豁免不许悄悄吸收新站点`)
  }
  // 0 处是**现状**，不是"永远该 0"：本面靠 Bearer 头，任何 ACAO 都是在给跨站开口子。
  // 真要引入 CORS，就得改这条判据并把允许的来源/方法逐条登记进来（届时不许只删断言）。
  assert.deepEqual(hits, [], '出现了 CORS 响应头或 cors 旗标：a2a 面是 Bearer-in-header，放开跨源等于让浏览器带着凭据打本机')
})

/** 把 `const CORS_EXEMPT = [ … ]` 那一段从文本里抠掉 —— 证据不许由声明自己提供（B-129-1 的自指闭环）。 */
function withoutExemptBlock(text) {
  const start = text.indexOf('const CORS_EXEMPT = [')
  if (start < 0) return text
  const end = text.indexOf('\n]', start)
  return end < 0 ? text.slice(0, start) : text.slice(0, start) + text.slice(end + 2)
}
/** 从某个 rev 的这份锚里抠出当时的豁免表（键 = `file|needle`）。取不到 ⇒ null。 */
function shippedExempt(ref) {
  let raw
  try { raw = execFileSync('git', ['show', `${ref}:${SELF}`], { cwd: ROOT, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 }) } catch { return null }
  const start = raw.indexOf('const CORS_EXEMPT = [')
  if (start < 0) return null
  const block = raw.slice(start, raw.indexOf('\n]', start))
  return [...block.matchAll(/\{\s*file:\s*'([^']+)',\s*needle:\s*'([^']+)'/g)].map((m) => `${m[1]}|${m[2]}`)
}
const SELF = 'scripts/http-auth-surface.test.mjs'

test('H4c 采集面自检（合成输入、不读仓库）：新扩展名/新目录**默认在面上**，二进制与散文默认不在', () => {
  const probe = ['src/App.jsx', 'src/x.css', 'scripts/launder.py', 'scripts/launder.sh', 'Dockerfile', '.github/actions/launder.js',
    'vite.config.ts', 'src/a.png', 'src-tauri/x.woff2', 'docs/readme.md', 'src/README.md', 'src-tauri/vendor/x.rs',
    'src/a.toml', 'index.html', 'src/main.ts', 'src-tauri/src/lib.rs', 'LICENSE', 'package-lock.json']
  const product = corsFace(probe, CORS_PRODUCT_PREFIX, true)
  // 评审 B-129-2 点名的每一类都要有正例：白名单时代它们整体掉出面
  for (const must of ['src/App.jsx', 'scripts/launder.py', 'scripts/launder.sh', 'Dockerfile', '.github/actions/launder.js', 'vite.config.ts', 'index.html', 'package-lock.json']) {
    assert.ok(product.includes(must), `合成夹具 ${must} 不在产品/构建面上 ⇒ 这一类文件对判据隐形（白名单老病）`)
  }
  for (const mustNot of ['src/a.png', 'src-tauri/x.woff2', 'src/README.md', 'docs/readme.md']) {
    assert.ok(!product.includes(mustNot), `${mustNot} 被算进面 ⇒ 二进制/散文会把判据变成假红制造机`)
  }
  // `src-tauri/vendor/**` 是**要编进产物的**第三方 Rust ⇒ 故意留在产品面上（与 `.github/skills/` 那三棵
  // 不进产物的 vendored 树不是一回事，那三棵由 H4b 单独记账）。这一格第一版我按"vendor 都不该在面上"写，
  // 那会把"第三方码里长出 ACAO"这条通道从两个方向一起关掉。
  assert.ok(product.includes('src-tauri/vendor/x.rs'), 'vendor 的 .rs 不在产品面上 ⇒ 编进产物的第三方码没人扫')
  // 该数的形状：三种拼法 + 配置旗标，各留一条。
  // ⚠️ 大小写不敏感 + 也认 `http::header::ACCESS_CONTROL_*` 常量名（评审 B-116-5：上一版正则区分大小写，
  //    于是 `insert("access-control-allow-origin", "*")` 与常量写法两种拼法都逃掉了）。
  // ⚠️ 那句"大小写不敏感"在第一百一十七批落地时**并没有真的落地**：`RE` 缺 `i` 标志 ⇒ 现实里最常见的
  //    `Access-Control-Allow-Origin` 从判据上完全隐形，而注释、账本 §7.126 与 wiki 三处都写着已经改了
  //    （第一百一十九批评审之后我自己复查正则时发现的）⇒ 判据的自检必须跑在真数据之前，少一个标志就红。
  const shapes = ['insert("access-control-allow-origin", "*")', 'set("Access-Control-Allow-Origin", origin)',
    'http::header::ACCESS_CONTROL_ALLOW_METHODS', 'server: { cors: true }', 'cors: { origin: "https://evil.example" }']
  const seen = shapes.filter((s) => new RegExp(CORS_RE.source, CORS_RE.flags).test(s))
  assert.deepEqual(seen, shapes, `CORS_RE 认不到 ${JSON.stringify(shapes.filter((s) => !seen.includes(s)))} ⇒ 这一族形状从面上隐形`)
  // 反向：除号与字段名里的 "cors" 不许被当成正则/旗标（`a / cors/` 之类在真实码里出现就会假红）
  for (const no of ['const q = a / b / c', 'const corsMode = "same-origin"', 'corsHeader(name)']) {
    assert.equal(new RegExp(CORS_RE.source, CORS_RE.flags).test(no), false, `${no} 被判成 CORS ⇒ 判据过宽`)
  }
})

test('H4d 豁免表不许新增条目（缩短随时可以）：每一行都必须能在 HEAD 与 HEAD~1 的表里找到', () => {
  const today = CORS_EXEMPT.map((e) => `${e.file}|${e.needle}`)
  const atHead = shippedExempt('HEAD')
  const atParent = shippedExempt('HEAD~1')
  assert.ok(atHead !== null && atParent !== null,
    `读不到 HEAD/HEAD~1 那份 ${SELF} 里的 CORS_EXEMPT ⇒ 这一判据失去对照，不许静默放过（提交后单独跑请在有 ≥2 个提交的树里跑）`)
  const worse = []
  for (const k of today) {
    if (!atHead.includes(k)) worse.push(`vs HEAD 新增豁免: ${k} ⇒ 同批"插站点 + 发豁免"正是要挡的那一格`)
    if (!atParent.includes(k)) worse.push(`vs HEAD~1 新增豁免: ${k} ⇒ 提交之后 HEAD 就是被测版，只有父提交能抓住它（B-129-1）`)
  }
  // 反向**故意不钉**：删豁免是正确方向（第一百三十一批删 SQL 那 12 行就是这种），
  // 删掉之后那个文件里的 CORS 形状会立刻撞上"H4 零位线"那条硬要求 ⇒ 不需要额外的对账。
  assert.deepEqual(worse, [], worse.join('\n'))
})

test('H4b vendored 树的 CORS 也必须有账（新增/消失/条数变了都要收账，"全仓零 CORS"不许只是一句话）', () => {
  const all = corsTracked()
  const found = new Map()
  for (const rel of corsFace(all, CORS_VENDORED_PREFIX)) {
    const n = corsHits(rel).length
    if (n > 0) found.set(rel, n)
  }
  const drift = []
  for (const [rel, n] of found) {
    const e = CORS_VENDORED.find((x) => x.file === rel)
    if (!e) { drift.push(`vendored 树里冒出没登记的 CORS 站点: ${rel} ${n} 处 ⇒ 谁引入的？要不要进产物？说清再登记`); continue }
    if (n !== e.hits) drift.push(`${rel}: 登记 ${e.hits} 处，现在 ${n} 处 ⇒ 逐条对账不许靠"差不多"`)
  }
  for (const e of CORS_VENDORED) {
    if (!found.has(e.file)) drift.push(`登记的 vendored 文件已经没有 CORS 命中了，收掉这一行: ${e.file}`)
    else if (!readFileSync(join(ROOT, e.file), 'utf8').includes(e.needle)) drift.push(`${e.file}: 登记依据的 needle 不在 ⇒ 这一行的出处断了`)
  }
  // 第三棵树的类别分布不钉（它是 skill 刷出来的第三方内容）；钉的是"登记的 vendored 文件确实在面上"+ 塌方哨兵。
  // 数字备查（第一百三十三批实测，`CORS_DUMP=1` 可复算）：三棵树 tracked 共 **2585** 个文件（锚注释此前写 2589
  //   ⇒ 复算不出的数被当账面证据，评审批 129 的 B-129-4），去掉二进制与散文后可扫 **392** 个。
  const vface = corsFace(all, CORS_VENDORED_PREFIX)
  assert.ok(vface.length >= CORS_VENDORED_COLLAPSE_FLOOR, `vendored 面只有 ${vface.length} 个可扫文件（塌方哨兵 ${CORS_VENDORED_COLLAPSE_FLOOR}）⇒ 采集失效，"那几处第三方 CORS"这句话没依据`)
  // 第三棵树的**类别**分布不钉：它是 skill 刷新出来的第三方内容，今天有 `.py/.csv/.txt/无扩展名`、明天可能没有
  // （第一百三十三批第一版我按"今天有"列了 `.css`，实得 0 ⇒ 一次自己造的假红）。要钉的是"登记的文件确实在面上"。
  for (const e of CORS_VENDORED) {
    assert.ok(vface.includes(e.file), `登记的 vendored 文件不在面上 ⇒ H4b 这张账成了空账：${e.file}`)
  }
  if (drift.length || process.env.CORS_DUMP) console.log('vendored CORS 实际（贴回 CORS_VENDORED 用）:\n' + JSON.stringify(Object.fromEntries(found), null, 2))
  assert.deepEqual(drift, [], drift.join('\n'))
})

/** 第一百三十五批（评审批 133 的 B-133-1）：上面那句"只许变长"此前**只是注释**，没有任何判据钉着。
 *  实测两行锚内编辑（`.vue` 从 `CORS_CODE_CATEGORIES` 出表 + `.vue` 进 `CORS_BINARY_EXT`）就能做成一次
 *  全绿的洗白提交，之后往真产品组件插 `Access-Control-Allow-Origin` 仍 7/7 全绿；而漂移**当天就在**：
 *  `.svg` 在面上（实测 1 个文件）却不在认领表里。⇒ 三条不对称的规矩：认领只能变多、排除只能变少、
 *  两者不许重叠；反向（把一类从黑名单放出来 = 扩大扫描面）是正确方向，但**必须同时认领它**（预演 t4/t5）。
 *  ⚠️ 与 H4d 同一形状：`HEAD` 与 `HEAD~1` 都读不到就判**红**，不 skip —— 那两条对照正是这一判据的全部
 *  内容。代价：这道闸依赖父提交 ⇒ 跑它的 workflow 必须给全历史（第一百三十五批已给
 *  `.github/workflows/ci.yml` 的 checkout 加 `fetch-depth: 0`，见账本 §7.145；"依赖 HEAD~1 的锚必须有
 *  workflow 声明 fetch-depth"这件事本身还没判据，排任务 #34）。 */
const CORS_NOEXT_CLASS = '（无扩展名）'
/** 从某个 rev 的这份锚里抠出三张扩展名表。三条硬规矩（第一百三十四批 B-132-2 同一课）：
 *  ① 锚行首 ⇒ 散文里引用一句 `const CORS_CODE_CATEGORIES = [...]` 不会被当成声明；
 *  ② 要求在行尾收尾（本仓 blob 是 LF，但 `\r?` 让 CRLF 检出也不至于假失败）；
 *  ③ 命中数必须恰为 1、成员必须都像扩展名 ⇒ 形状变了是**红**，不许当成"上一版没这张表"而静默放过。 */
function shippedExtTables(ref) {
  let raw
  try { raw = execFileSync('git', ['show', `${ref}:${SELF}`], { cwd: ROOT, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 }) } catch { return null }
  const grab = (name, kind) => {
    const src = kind === 'set'
      ? `^const ${name} = new Set\\(\\[([^\\]]*)\\]\\)[ \\t]*\\r?$`
      : `^const ${name} = \\[([^\\]]*)\\][ \\t]*\\r?$`
    const ms = [...raw.matchAll(new RegExp(src, 'gm'))]
    if (ms.length !== 1) return null
    const body = ms[0][1]
    const items = [...body.matchAll(/['"]([^'"]+)['"]/g)].map((x) => x[1])
    if (items.length === 0 || items.some((x) => !/^\.[a-z0-9]+$/.test(x))) return null
    return new Set(items)
  }
  const code = grab('CORS_CODE_CATEGORIES', 'arr')
  const bin = grab('CORS_BINARY_EXT', 'set')
  const prose = grab('CORS_PROSE_EXT', 'set')
  return code && bin && prose ? { code, bin, prose } : null
}
const EXT_TABLES_AT_HEAD = shippedExtTables('HEAD')
const EXT_TABLES_AT_PARENT = shippedExtTables('HEAD~1')

test('H4e 类别表必须完整认领这一张面，且"认领/排除"只能朝安全方向变（B-133-1：这张表此前只由注释管着）', () => {
  assert.ok(EXT_TABLES_AT_HEAD && EXT_TABLES_AT_PARENT,
    `读不到 HEAD/HEAD~1 那份 ${SELF} 里的三张扩展名表 ⇒ "只许变长"这句话没有对照，不许静默放过（提交后单独跑请在有 ≥2 个提交的树里）`)
  const all = corsTracked()
  const files = corsFace(all, CORS_PRODUCT_PREFIX, true)
  const byExt = new Map()
  for (const p of files) { const e = extname(p).toLowerCase() || CORS_NOEXT_CLASS; byExt.set(e, (byExt.get(e) || 0) + 1) }
  // ① 认领完备：面上出现的每一类都得有人认领 —— 这一条把"类别表"从文书变成"采集器知道自己扫了什么"
  const claimed = new Set([...CORS_CODE_CATEGORIES, CORS_NOEXT_CLASS])
  const unclaimed = [...byExt.keys()].filter((e) => !claimed.has(e)).sort()
  assert.deepEqual(unclaimed, [], `面上出现了没被 CORS_CODE_CATEGORIES 认领的扩展名 ${JSON.stringify(unclaimed)}（各有 ${unclaimed.map((e) => byExt.get(e)).join('/')} 个文件）⇒ 要么进认领表（新语言本来就该进），要么排进二进制/散文黑名单并写明为什么`)
  // ② 互斥：同一类既认领又排除 ⇒ "到底扫不扫"没有答案（黑名单赢，认领是假的）
  const overlap = CORS_CODE_CATEGORIES.filter((e) => CORS_BINARY_EXT.has(e) || CORS_PROSE_EXT.has(e)).sort()
  assert.deepEqual(overlap, [], `同一扩展名既在认领表又在黑名单 ${JSON.stringify(overlap)} ⇒ 面筛法会把它剔掉，认领就成了假账`)
  // ③ 方向不对称：认领不许缩小、排除不许变大（两版对照各查一次 ⇒ 提交之后仍然响）
  // ④ 退役表的三条闸（见 CORS_RETIRED_CATEGORIES 注释）：形状固定 + 面上确无文件 + 与认领表/黑名单互斥。
  //   这三条合起来使“退役”不可能被拿来洗白：退役的类别面上没有文件，所以没有任何受扫文件被挪出面。
  const retired = new Set(CORS_RETIRED_CATEGORIES.map((r) => r.ext))
  assert.equal(retired.size, CORS_RETIRED_CATEGORIES.length, '退役表里有重复扩展名')
  for (const r of CORS_RETIRED_CATEGORIES) {
    assert.deepEqual(Object.keys(r).sort(), ['ext', 'why'], `退役条目形状固定为 { ext, why }：${JSON.stringify(r)}`)
    assert.match(r.ext, /^\.[a-z0-9]+$/, `退役条目的 ext 不像扩展名：${r.ext}`)
    assert.ok(typeof r.why === 'string' && r.why.trim().length > 0, `退役 ${r.ext} 没有 why —— 豁免要留得下理由`)
    assert.equal(byExt.get(r.ext) ?? 0, 0, `退役类别 ${r.ext} 在面上还有 ${byExt.get(r.ext)} 个文件 ⇒ 它不是退役，该重新认领（进 CORS_CODE_CATEGORIES）`)
    assert.ok(!CORS_CODE_CATEGORIES.includes(r.ext) && !CORS_BINARY_EXT.has(r.ext) && !CORS_PROSE_EXT.has(r.ext), `退役类别 ${r.ext} 还留在认领表/黑名单里 ⇒ 到底扫不扫没有答案`)
  }
  const worse = []
  for (const [label, shipped] of [['vs HEAD', EXT_TABLES_AT_HEAD], ['vs HEAD~1', EXT_TABLES_AT_PARENT]]) {
    for (const e of [...shipped.code].sort()) if (!CORS_CODE_CATEGORIES.includes(e) && !retired.has(e)) worse.push(`${label} 类别表缩小：${e} 上一版还认领着 ⇒ 那一类文件从此没人认领（若它在面上确已没有文件，请登记进 CORS_RETIRED_CATEGORIES 并写明 why）`)
    for (const e of [...CORS_BINARY_EXT].sort()) if (!shipped.bin.has(e)) worse.push(`${label} 黑名单变大：${e} 进二进制 ⇒ 这类文件整块挪出扫描面（批 133 评审演示的正是这一手）`)
    for (const e of [...CORS_PROSE_EXT].sort()) if (!shipped.prose.has(e)) worse.push(`${label} 黑名单变大：${e} 进散文 ⇒ 这类文件整块挪出扫描面`)
  }
  if (process.env.CORS_DUMP) console.log('H4e 面内类别 ' + JSON.stringify(Object.fromEntries([...byExt].sort((a, b) => b[1] - a[1]))))
  assert.deepEqual(worse, [], worse.join('\n'))
})
