// 「绝不静默吞掉错误」在 Rust 侧的零位线：**把写入类调用的结果丢掉**。
// 第一百零五批先做 `fs::write`（实测 4 处，全修）；第一百零六批把口径扩到同一后果的另三族：
// **SQL 写入**（`execute` / `execute_batch`）、**进程间写入**（`write_all` / `flush`）、**格式化写入**
// （`write!` / `writeln!`）；第一百零八批再加四族 `sync_all` / `sync_data`、`to_writer`、`fs::copy`、
// `set_len` —— 它们与"write 失败 = 用户数据没落盘"是同一条后果（fsync 失败尤其直接）。
//
// 数都是量出来的，复算口径（与 W1 同一张面）：
//   git ls-files -z '*.rs' 去 vendor/node_modules/dist/target/docs-backup 后逐行扫；
//   第一百零八批实测：被跟踪 .rs = 175，含写入类 callee 的文件 = 61，写入族丢弃 = 13 处（全部已登记），
//   新增四族的丢弃 = 0 处（`let _ = f.sync_all()` 那一条本来在 goal_checkpoint.rs:189，本批已改成留痕）。
//   历史口径留此备查：批 106 记的"298 处 let _ 里写入族 20 处"是当时的数，之后 3 处被修、13 处登记。
//   第一百九十五批：DB_VERB 动词组并入 `execute` / `ensure` ⇒ 面 72 → 74（+ai_chat/tools/mod.rs、
//   +plugins/builtin.rs），**站点 0 → 0**。⚠️ 批 187/192 写在队列里的预言"并入 ⇒ anima/e2e.rs 与
//   real_machine_verify.rs 立刻变成未登记站点"经现树复算**不成立**（那两处是点号 `conn.execute_batch`
//   + `.expect`：既不匹配 DB_VERB 的路径形，也不是四种丢弃形态）——账本已就地更正（§7.215）。
//   并入今天没有现症 ⇒ 判据的牙不能指望真树，只能由 W2 的注入夹具证（§7.214 同款三断言）。
//
// 为什么 SQL 那一族今天**不留豁免**（第一百零六批留了 12 处，第一百三十一批把它们全改成留痕）：
// "PRAGMA 失败=保持默认、不改数据"是真的，但它不是"可以不吭声"的理由 —— 后果是**随机** `database is locked`
// 与"事务没回滚成而在错误臂里继续用同一条连接"，排查时没人会想到去问 busy_timeout 有没有设上。
// 一处 `if let Err(e) = … { tracing::warn!(…) }` 比一条"为什么丢掉是安全的"的论证便宜，所以选择留痕。
// 推论保留：`stmtKind` 必须**先判 MUTATION** —— `execute_batch("PRAGMA …; INSERT …")` 这种混句如果先撞上
// PRAGMA，就会拿着"尽力而为"的免死牌丢掉真数据（第一百零八批评审复现出来的 fail-open 方向）。
//
// 两条判据：
//   W0 采集器自检（合成输入、不读仓库）：每族各一枚正例 + "已经处理过的写法"反例 ——
//      反例不许被算成丢弃（`if let Err(e) = …`、`…?`、注释行），正例钉"换一种丢弃写法也要被抓"。
//   W1 零位线 + 豁免账对账：未登记的丢弃一律红；DISPOSALS 每条按 (文件, 族, 语句种类) 对上
//      **实际条数** —— 多一处 ⇒ 未登记红，少一处 ⇒ 僵尸红。不按行号记（行号一动就凭空造僵尸）。
// 已知盲区（实测真仓今天各 0 处，别当已覆盖）：跨行 `let _ =\n  <callee>(…)`（按行扫 ⇒ 只认 callee
// 出现的那一行；仓里现有 2 处跨行丢弃，callee 一个是 repository 调用、一个是 WS `send`，都不在写入族里）、
// `if let Ok(_) = <write>(…) {}` 与 `match <write>(…) { Err(_) => {} }` —— 后两种的丢弃形态是
// "分支里不处理"，与"把结果丢掉"是两把尺子（要判的是分支覆盖，不是行形状），下一刀另做。
//
// **形状天花板（第二百一十六批把数补齐 —— 此前账本只有一句"617 处"）**：本锚只认"丢掉**族内**调用的结果"，
// 另一半（命中丢弃形态但**归不了族**的行）现测 **491 处**；已归族 **52** = fs-remove 44 + fs-mkdir 7 + fmt-write 1。
// ⚠️ 那个 617 是**坏尺子量出来的**：`DISCARD_FORMS` 里的 `.ok();` 与 `.unwrap_or_default()` 原本是**裸子串测试**，
// 于是 `let s = x.as_str().unwrap_or_default();`（值被用掉了、根本没丢）也被算成"丢弃形态" ⇒ 旧门命中 810 行，
// 锚到语句位后只剩 543（**虚高 267 行**）。真未归族 498 的三分构成：**方法调用（本条尺子解析不出类型）309**、
// 裸调/路径调用但查不到定义 173、其余 16。⇒ **不追**，理由是"后果不同"而不是"看不见就当干净"：占前排的
// `app.emit()`(86)、`try_send`(34)、`send`(22) 是**事件投递**；`kill`/`start_kill`/`shutdown`/`cancel` 是
// **进程生命周期**；`drop(guard)` 是**守卫**；`spawn_blocking` 是**任务脱离** —— 与"用户数据没落盘"不是同一条后果，
// 各有主人；按名字追这 491 处 = 171 个桶，没有一个能自证是"写入族"，只会把零位线变成诬指。
// 能机械判定的那一半本批已收口（`fs-mkdir`：建目录与批 197 接的删除是同一条后果的**两端**）。
// 另记一条**误报候选**（现测 0 处 ⇒ 够不到就不改判据，§7.214 的"无牙判据"纪律）：
// `let _ = <族调用>…?;` 走的是 `?` 传错、只丢值，却被 `let _ =` 认成丢弃 —— 等它真出现再改。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join, extname } from 'node:path'
import { execFileSync } from 'node:child_process'

const ROOT = process.env.SILENT_WRITE_ROOT || process.cwd()
// 第三方与**非编译产物**：`docs/backup/` 是被移出编译的旧代码副本（2 个 .rs，里面 3 处 `let _ =` 永远
// 不会再执行）⇒ 不算面，但把这条排除写在这里，别让它变成"看不见就当干净"的那一格。
const THIRD = ['src-tauri/vendor', 'node_modules', 'dist', 'target', 'docs/backup']

const LET_DISCARD = /(?:^|[^\w:$])let\s+_(?:\s*:[^=]+)?\s*=/
/** 各族"被丢掉结果的那个调用"长什么样。跨行调用按行扫 ⇒ 只认 callee 出现的那一行。 */
const FAMILY_RE = [
  ['fs-write', /[\w:]*fs::write\s*\(/],
  ['sql-exec', /\.(?:execute|execute_batch)\s*\(/],
  ['proc-write', /\.(?:write_all|flush)\s*\(/],
  ['fmt-write', /(?:^|[^\w:$])(?:writeln!|write!)\s*\(/],
  // 第一百零八批：评审用合成树量的盲区里，这几族与上面同一条后果（"数据没落盘而程序以为写完了"）。
  // 实测今天各 0-1 处 ⇒ 一起进零位线，不用登记。
  ['fsync', /\.(?:sync_all|sync_data)\s*\(/],
  ['to-writer', /to_writer(_pretty)?\s*\(/],
  ['fs-copy', /[\w:]*fs::copy\s*\(/],
  ['set-len', /\.set_len\s*\(/],
  ['fs-create', /[\w:]*File::create\s*\(/],
  // 第一百九十七批：**删除**也是状态变更。旧面里 fs 族只有 write/copy/create/set_len ⇒
  // `DB_VERB` 认得 `delete*` 包装函数的丢弃，而真的 `std::fs::remove_file()` 被丢掉不算（同一条
  // 后果："程序以为状态已经改了，其实磁盘上还在"）。复算见账本 §7.216。
  ['fs-remove', /[\w:]*fs::remove_(?:file|dir(?:_all)?)\s*\(/],
  // 第二百一十六批：**建目录**也是状态变更。批 197 把"删除"接进面时漏了它的对偶 —— `fs::create_dir_all`
  // 与 `fs::remove_*` 是同一条后果的两端（"程序以为目录在了，其实没建出来"），而当时的复算口径
  //（账本 §7.216）**已经把它算进 fs 变更类 57 处里**，却因为没有独立族而留在天花板下：
  // 现测 7 处，逐条读过全部有下游响亮失败或在测试代码里（见 DISPOSALS）。⚠️ 这一族与 `fs-create`
  // （`File::create`）不是同一形：`create_dir` 不带 `File::`，旧正则一条都不认。
  ['fs-mkdir', /[\w:]*fs::create_dir(?:_all)?\s*\(/],
]
/**
 * "丢弃形态"。第一百零八批从两种扩到四种：评审的合成树里 `drop(std::fs::write(…))`、
 * `fs::write(…).unwrap_or_default()` 这两种与 `let _ =` / `.ok();` 完全同一条后果，
 * 而它们当时一声不响（实测真仓今天各 0 处 ⇒ 加上不欠登记，只是别再留成隐形盲区）。
 */
const DISCARD_FORMS = [
  ['let _ =', LET_DISCARD],
  ['.ok();', /\.ok\(\)\s*;/],
  ['drop()', /(?:^|[^\w:$])drop\(/],
  ['.unwrap_or_default()', /\.unwrap_or_default\(\)/],
]
/** 面下限用**这一张表**算，不许再手抄一条正则（手抄那份会随 FAMILY_RE 演化而静默失真）。
 *  ⚠️ 任务 #7：一方写库包装（`DB_VERB`）与上面各族是同一条后果（"数据没落库而程序以为写完了"）⇒ 必须
 *  一起进这张面，否则"只被新族盖住"的文件会从下限里悄悄掉出去 —— 批 106 那条"手抄的面比门禁自己更窄"的病名，
 *  方向反着再来一次。 */
const DB_VERB = /(?:^|[^\w:])((?:\w+::)+)((?:insert|update|delete|purge|mark|bump|record|persist|save|upsert|execute|ensure)\w*)\s*\(/
const fileHasWrite = src => FAMILY_RE.some(([, re]) => re.test(src)) || DB_VERB.test(src)
/** fn 名 -> 该名字**所有**定义的返回类型集合。跨 crate 同名很常见（预演实测 144 组冲突）⇒ 取"全集"而不是
 *  第一条：拿一条 `Option` 版本去豁免另一条 `Result` 版本就是 fail-open。解析不出类型记 `UNPARSED` ⇒
 *  后面一律计数 —— **"没读到"绝不当成"不是 Result"**。 */
const FN_HEAD = /(?:^|[^\w:])fn\s+([a-z0-9_]+)\s*(?:<[^<>]*>)?\s*\(/
function fnReturnTypes(files) {
  const map = new Map()
  for (const f of files) {
    let src
    try { src = readFileSync(join(ROOT, f), 'utf8') } catch { continue }
    const lines = src.split('\n')
    for (let i = 0; i < lines.length; i++) {
      const m = FN_HEAD.exec(lines[i])
      if (!m) continue
      // 从 `fn name(` 的左括号做**配平**，走到真正与它匹配的 `)` 再往右取 `-> T`。
      // 上一版找"第一条含 ) 的行" ⇒ 多行参数里 `parts: Option<TurnParts>,` 那种**内层**闭括号先被当收尾，
      // 类型解析失败得到 UNPARSED，而 UNPARSED 又被当成"不是 Result ⇒ 跳过" = 解析失败伪装成正确排除。
      let depth = 0, j = i, k = lines[i].indexOf('(', m.index)
      scan: for (;; j++) {
        const row = lines[j] ?? ''
        for (let p = j === i ? k : 0; p < row.length; p++) {
          const c = row[p]
          if (c === '(') depth++
          else if (c === ')') { depth--; if (depth === 0) { k = p; break scan } }
        }
        if (j + 1 >= lines.length) break
      }
      const tail = lines.slice(j, Math.min(j + 2, lines.length)).join(' ').slice(k + 1)
      const r = /^\s*(?:async\s*)?->\s*([^{;\n]+)/.exec(tail)
      const set = map.get(m[1]) ?? new Set()
      set.add(r ? r[1].trim() : 'UNPARSED')
      map.set(m[1], set)
    }
  }
  return map
}
/** 一行的分类：'族名 丢弃形态' 或 null。注释行不算（那是叙述，不是代码）。
 *  `fnRets` 省略 ⇒ 不判新族（W0 老格子按这个走；新族的格子自己喂一张合成映射）。
 *  ⚠️ 已有族**优先**：同一行既有 `conn.execute(` 又有 `store::insert_(` 时归 sql-exec ⇒ 新族只补缝，
 *  不许把旧族的计数悄悄搬走（那会让豁免账与真实后果对不上）。 */
function discardOf(line, fnRets) {
  if (/^\s*\/\//.test(line)) return null
  const hit = DISCARD_FORMS.find(([, re]) => re.test(line))
  if (!hit) return null
  for (const [fam, re] of FAMILY_RE) if (re.test(line)) return `${fam} ${hit[0]}`
  if (!fnRets) return null
  const m = DB_VERB.exec(line)
  if (!m) return null
  const rets = fnRets.get(m[2])
  const known = rets && [...rets].every(t => t !== 'UNPARSED')
  if (known && ![...rets].some(t => /^Result\b/.test(t))) return null
  return `db-wrapper ${hit[0]}`
}
/**
 * SQL 一族要看语句种类：数据变更类不给豁免。
 * **MUTATION 必须第一个判**：`execute_batch("PRAGMA x=1; INSERT …")` 这种混句如果先撞上 PRAGMA，
 * 就会拿到一张"尽力而为、可以丢"的免死牌，而它其实正在丢数据 ⇒ 分类的顺序是**后果重的那个赢**。
 */
function stmtKind(joined) {
  const s = joined.toUpperCase()
  if (/\b(?:INSERT|UPDATE|DELETE|REPLACE|CREATE|DROP|ALTER|VACUUM)\b/.test(s)) return 'MUTATION'
  if (/ROLLBACK/.test(s)) return 'ROLLBACK'
  if (/PRAGMA/.test(s)) return 'PRAGMA'
  return 'OTHER'
}

/**
 * 豁免账（`n` = 登记当天的实际条数，与真仓由 W1 双向对账 ⇒ 表外不再重述"今天有几处"，那会成第二份真相）。
 * 理由必须回答"为什么这一处丢掉是安全的"，不许写"这里没处理"。**只能缩短**：SQL 那一族第一百零六批登记的
 * 12 处已在第一百三十一批改成留痕，剩下的这一处与"用户数据没落盘"不是同一条后果。
 */
const DISPOSALS = [
  { file: 'src-tauri/crates/yeli-core/src/session_loop/perception/snapshot.rs', fam: 'fmt-write', kind: 'OTHER', n: 1, why: '写 Formatter（Display impl），错误类型是 fmt::Error，由 std 在输出边界统一处理' },
  // ── 第一百九十七批：`fs-remove` 一族入面后逐条判过的 45 处（分侧依据见账本 §7.216/§7.217）。
  //   三条**不能**登记、已改成留痕的站点不在这里：snapshot 的"剪到空后删条目文件"与 thread_store 的
  //   "线程级联删除 rollout 段/压缩副本" ⇒ 那些位置调用方随后就按"已删除"往下走（`crate::fs_discard::remove_file_logged`）。
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/tools/image_store.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: 'rename 失败分支里清自己的 tmp；该分支随后按"并发写者已落盘"或真错误返回，tmp 残留只是多一个文件' },
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/tools/mcp_tool.rs', fam: 'fs-remove', kind: 'OTHER', n: 4, why: '第二百二十五批新增：四条 mcp action=doc 拉取通道测试的收尾（批 26x 补了"空白名单必须明说没有已注入工具"那条），删各用例自己在 temp_dir 造的 mock MCP server 脚本，残留只是 %TEMP% 多一个文件，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/tools/tool_sweep.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: '整文件是测试夹具模块（父侧按 cfg(test) 声明），删的是本次造的临时目录' },
  // 批 303 补登记：CUA 批（§7.296–§7.302）给 desktop_task.rs 的 e2e 用例加的收尾，收口批漏了这一行 ⇒
  // test:db 在 HEAD 上就是红的（本批开工前实测 rust-silent-write 6 pass / 1 fail）。同类：cfg(test) 模块里
  // 删用例自己 temp_dir 造的临时目录，残留只是 %TEMP% 多一个目录，不进产物。
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/tools/desktop_task.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: 'cfg(test) 模块里 e2e_tool_creates_goal_and_pump_drives_one_step 的收尾，删的是该用例自己 temp_dir 造的临时目录，残留只是 %TEMP% 多一个目录，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/anima/embedder.rs', fam: 'fs-remove', kind: 'OTHER', n: 3, why: '回归夹具目录（fixture_* 一族测试函数），删不掉的后果是 %TEMP% 残留，不影响断言' },
  { file: 'src-tauri/crates/yeli-core/src/config.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: '替换成功后的 .bak 收尾（新配置已落定，残留是一份旧备份）；2026-11-26 内联测试迁到 config/tests.rs，另两处随之搬走' },
  { file: 'src-tauri/crates/yeli-core/src/config/tests.rs', fam: 'fs-remove', kind: 'OTHER', n: 2, why: '整文件测试模块（父侧 cfg(test)，已登记 A1），备份失败用例清自己造的 bak 目录与 store 文件，残留只在测试数据目录' },
  { file: 'src-tauri/crates/yeli-core/src/feature_verify.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: '校验夹具的 cleanup()，函数自己的注释就写着"幂等" ⇒ 清理失败不改变校验结论' },
  { file: 'src-tauri/crates/yeli-core/src/git_history.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: '重试耗尽的失败路径里清 tmp，同一分支紧接着返回 Err ⇒ 调用方拿到的就是失败' },
  // keyring.rs 那行（2026-11-26 退场）：「rename 前先删旧 secret 文件」是按「Windows rename 目标存在即失败」写的，
  //   实测 Rust 1.97 的 std::fs::rename 直接替换 ⇒ 那次删除只制造了密钥文件不存在的窗口，已删。
  { file: 'src-tauri/crates/yeli-core/src/keyring/tests.rs', fam: 'fs-remove', kind: 'OTHER', n: 6, why: '整文件测试模块（cfg(test) 挂在父文件的 mod 声明上），删的是各用例自己造的临时目录/文件' },
  { file: 'src-tauri/crates/yeli-core/src/media/store.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: 'content-addressed 对象的 rename 失败分支：同 id 必同字节，并发写者已落盘 ⇒ 保留既有对象，清的是自己的 tmp' },
  { file: 'src-tauri/crates/yeli-core/src/mcp_policy.rs', fam: 'fs-remove', kind: 'OTHER', n: 2, why: '第二百二十四批新增：两条真实 node 子进程 enumerate 集成测试的收尾，删各用例自己 temp_dir 造的 mock MCP 脚本，残留只是 %TEMP% 多一个文件，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/real_machine_verify.rs', fam: 'fs-remove', kind: 'OTHER', n: 2, why: '真机验证夹具：清自己造的 db 边车文件与 mock 数据目录，结论由同段断言给出 ⇒ 残留只占临时目录' },
  { file: 'src-tauri/crates/yeli-core/src/runtime/mcp_connection/tests.rs', fam: 'fs-remove', kind: 'OTHER', n: 29, why: '第二百二十六/二十八/三十六批：十五条 MCP 持久连接测试 + 批 228 两条白名单执行侧测试 + 批 236 常驻 reader 用例的收尾，删各用例自己在 temp_dir 造的 mock MCP server 脚本/marker/计数器文件，残留只是 %TEMP% 多一个文件，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/runtime/mcp_connection/tests/reader.rs', fam: 'fs-remove', kind: 'OTHER', n: 8, why: '5733a6f 把常驻 reader 用例拆出本文件时带过来的收尾：删各用例自己在 temp_dir 造的 mock server 脚本与 marker，残留只是 %TEMP% 多一个文件，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/runtime/rollout.rs', fam: 'fs-remove', kind: 'OTHER', n: 5, why: '产品那处是"压缩成功后删明文"：读侧优先明文、内容一致，下次压缩会覆写副本 ⇒ 自愈；其余四处是测试清临时目录' },
  { file: 'src-tauri/crates/yeli-core/src/runtime/thread_store.rs', fam: 'fs-remove', kind: 'OTHER', n: 3, why: '两处"解压/降级到新位置成功后删源"（字节已在新文件里，残留只是同一份内容多一份）+ 一处失败路径清 tmp，同分支返回 Err' },
  { file: 'src-tauri/crates/yeli-core/src/skill_evolution/tests.rs', fam: 'fs-remove', kind: 'OTHER', n: 3, why: '2026-11-24 Harness² 进化重写新增（n=2）、2026-11-25 自身回合信号端到端用例 +1：整文件测试模块（父侧 cfg(test) 声明、已登记 A1），各 mock app 用例收尾删自己的临时数据目录，残留只是 %TEMP% 多一个目录，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/session_loop/goal_checkpoint.rs', fam: 'fs-remove', kind: 'OTHER', n: 2, why: '一处是落盘重试耗尽的失败路径清 tmp（紧接着返回 Err）；一处按 mtime 判 TTL，条件不是一次性标记 ⇒ 下一轮清扫还会再遇到同一条目' },
  { file: 'src-tauri/crates/yeli-core/src/session_loop/perception/snapshot.rs', fam: 'fs-remove', kind: 'OTHER', n: 2, why: 'journal 清空（remove_ref 幂等 ⇒ 下次启动重扫）、旧版本崩溃残留的环境感知临时截图清扫（专属前缀、一次性迁移；2026-12-08 L2 截屏改内存路径后「截屏失败路径」与「读完字节后删临时截图」两处已随临时文件一起删除，4 → 2）' },
  { file: 'src-tauri/crates/yeli-core/src/test_support.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: '按 `cfg(any(test, feature = "test-helpers"))` 声明的测试支撑模块，不进产物；清的是测试数据目录' },
  { file: 'src-tauri/src/rpc/tests/media.rs', fam: 'fs-remove', kind: 'OTHER', n: 6, why: '（2026-12-05 `rpc.rs` 拆成 `rpc/` 目录后，这 6 处随内联测试原样迁入 `rpc/tests/media.rs`，条数与形态未变。）全在测试里清测试现场。⚠️ 第一百九十九/二百批之前这里是 7 处：多出的一处是 `ClearAllData` 的遗留旧库清扫（旧库本体 `yeli_memory.db` 也在删除条件里），它当时 `let _ =` 把 Err 丢掉、连它自己注释写的"失败仅日志"都没实现 ⇒ 用户要求彻底清除时旧库可能静默残留。那处已改成走 `yeli_core::fs_discard::remove_file_logged`，不再算丢弃；"删不掉时要不要向用户回报部分失败"仍挂待拍板（账本 §7.220）' },
  { file: 'src-tauri/src/logging.rs', fam: 'fs-remove', kind: 'OTHER', n: 1, why: '2026-11-02 日志迁移新增：旧 %TEMP% 日志目录搬空后的 best-effort 清理；remove_dir 只能删空目录，失败即旧目录原地残留（下次启动 migrate 再试），后果只是 %TEMP% 多一个目录，不涉用户数据落盘' },
  // ── 第二百一十六批：`fs-mkdir` 一族入面后的 7 处（现测，逐条读过）。
  //   4 处在测试代码里（前三条整文件测试模块 / 该行落在测试区间内），3 处产品侧各有**下游响亮失败**——
  //   这一族的"为什么丢掉是安全的"不是"目录不重要"，而是"建不出来的后果会在紧随的写入上显形"。
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/stream/e2e_tests/flows.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '（2026-12-05 `stream.rs` 内联 e2e 测试迁出为整文件，该处原样随 `test_e2e_tool_failure_three_times_reports` 迁入 `stream/e2e_tests/flows.rs`，条数与形态未变。）e2e 用例（`session_id = "e2e-fail"`，该行落在测试文件内）里建 `temp_dir()/yeli_e2e_fail_ws` 工作区；建不出来时是那条用例自己的断言失败，不进产物' },
  { file: 'src-tauri/crates/yeli-core/src/ai_chat/tools/tool_sweep.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '整文件是测试夹具模块（父侧按 cfg(test) 声明，`isTestOnlyFile` 现判 true）；mock app 不跑 setup ⇒ 手动建数据目录，紧随的 `ConfigManager::from_app(..).expect("ConfigManager 构建失败")` 会响亮失败' },
  { file: 'src-tauri/crates/yeli-core/src/feature_verify.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '整文件是验证夹具模块（现判 isTestOnlyFile=true，与同文件紧邻的 `cleanup()` 同属夹具）；mock app 不跑 setup ⇒ 数据目录手动建，失败会在随后的用例断言/装配上显形' },
  { file: 'src-tauri/crates/yeli-core/src/keyring/tests.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '整文件测试模块（父侧 cfg(test)）；`init_test_secrets_dir()` 给所有用例准备共用临时目录，建不出来会在各用例的 keyring 调用上失败' },
  { file: 'src-tauri/crates/yeli-core/src/git_history.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '原子写重试前的目录兜底；建不出来时紧随的 `fs::write` 以 ENOENT 失败、重试 5 次后返回 `Err`（函数注释写明"仍失败才返回 Err 交由调用方告警"）⇒ 同一个失败从调用方显形，不静默' },
  { file: 'src-tauri/crates/yeli-core/src/skill_evolution.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '技能备份目录；紧随的 `fs::write` 失败已被 `tracing::warn!("技能备份写失败 ⇒ 这次覆盖没有回滚点")` 留痕 ⇒ 目录建不出来会在这条 warn 上显形' },
  { file: 'src-tauri/src/lib.rs', fam: 'fs-mkdir', kind: 'OTHER', n: 1, why: '启动装配内置技能目录；紧随的每个 `fs::write` 失败都走 `emit_log(app, "warn", "Skills", …)`（前端可见）⇒ 建不出目录在同处显形' },
]

function trackedRust() {
  return execFileSync('git', ['ls-files', '-z'], { cwd: ROOT, encoding: 'utf8' }).split('\0').filter(Boolean)
    .filter(f => extname(f).toLowerCase() === '.rs')
    .filter(f => !THIRD.some(d => f === d || f.startsWith(d + '/')))
}

test('W0 采集器自检：每族的正例都要抓到，"已经处理过的写法"与注释不许被算成丢弃', () => {
  const POS = [
    ['let _ = std::fs::write(p, s);', 'fs-write'],
    ['fn dirty(p: &str) { let _ = std::fs::write(p, b"x"); }', 'fs-write'],
    ['std::fs::write(p, s).ok();', 'fs-write'],
    ['let _ = conn.execute("INSERT INTO t (a) VALUES (?1)", params![v]);', 'sql-exec'],
    ['let _ = conn.execute_batch("PRAGMA busy_timeout=5000;");', 'sql-exec'],
    ['let _ = stdin.write_all(line.as_bytes()).await;', 'proc-write'],
    ['let _ = stdin.flush().await;', 'proc-write'],
    ['let _ = writeln!(f, "{id}");', 'fmt-write'],
    ['child.stdin.write_all(b"x").ok();', 'proc-write'],
    ['let _ = f.sync_all();', 'fsync'],
    ['file.sync_data().ok();', 'fsync'],
    ['let _ = serde_json::to_writer(&mut f, &v);', 'to-writer'],
    ['let _ = serde_json::to_writer_pretty(&mut f, &v);', 'to-writer'],
    ['let _ = std::fs::copy(&a, &b);', 'fs-copy'],
    ['let _ = f.set_len(0);', 'set-len'],
    ['let _ = std::fs::File::create(&p);', 'fs-create'],
    // 第一百九十七批：**删除**。旧版把 `let _ = std::fs::remove_file(&tmp);` 记在 NEG 里（当时 fs 族没有
    // remove 这一支 ⇒ "认不出"被写成"不算"）。它一直被抓得到，只是抓到了不当丢弃 ⇒ 这条 NEG 搬进 POS。
    ['let _ = std::fs::remove_file(&tmp);', 'fs-remove'],
    ['std::fs::remove_dir_all(&d).ok();', 'fs-remove'],
    // 裸形（`use std::fs;` 之后不带 `std::`）也要抓 —— 真仓 45 处里有一批就是这个形状
    ['drop(fs::remove_file(&p));', 'fs-remove'],
    ['fs::remove_dir(&d).unwrap_or_default();', 'fs-remove'],
    ['drop(std::fs::write(&p, b));', 'fs-write'],
    ['std::fs::write(&p, b).unwrap_or_default();', 'fs-write'],
  ]
  const NEG = [
    'if let Err(e) = std::fs::write(p, s) { tracing::warn!("{e}"); }',
    'std::fs::write(p, s)?;',
    'let n = conn.execute(sql, params).map_err(|e| e.to_string())?;',
    'if let Err(e) = conn.execute(sql, []) { crate::emit_log(app, "error", "DB", &e.to_string()); }',
    '// 这里以前是 let _ = std::fs::write(path, kept);',
    // ↑ 第一百九十七批：这里原来还有一条 `let _ = std::fs::remove_file(&tmp);` 当反例 —— 那是"尺子认不出"
    //   被写成"不算丢弃"。它现在是正例（见 POS），留在反例位就是第二条真相。
    'if let Err(e) = std::fs::remove_file(&p) { tracing::warn!("{e}"); }',
    'std::fs::remove_file(&p).unwrap();',
    // 留痕的正规出口（`fs_discard::remove_file_logged`）不许被算成丢弃 ⇒ 否则修好的一档反而漏计数
    'crate::fs_discard::remove_file_logged(&p, "线程级联删除 rollout 段");',
    '// let _ = std::fs::remove_file(&tmp);',
    'let _ = timeout(GRACE, async { child.wait().await; }).await;',
    'let ok = file.flush().is_ok();',
    'if let Err(e) = f.sync_all() { tracing::warn!("{e}"); }',
    'let guard = self.plugins.write().unwrap(); drop(guard);',
  ]
  const bad = []
  for (const [src, want] of POS) {
    const got = discardOf(src)
    if (!got || !got.startsWith(want)) bad.push(`正例 ${want} 没被抓到（实得 ${got}）：${src}`)
  }
  for (const src of NEG) {
    const got = discardOf(src)
    if (got) bad.push(`反例被误判为丢弃 ${got}：${src}`)
  }
  assert.deepEqual(bad, [], '采集器口径变了 ⇒ 零位线与豁免账的读数都不再可信（先把这里修对）')
  // ★ 任务 #7：新族 **`db-wrapper`** —— 一方写库包装（`store::insert_decision(..)` 这类**路径调用** + 写入类动词）
  //   被丢弃。旧尺子只认 stdlib callee 名（`execute` / `fs::write` / `write_all` …），所以这一族今天**完全不在面内**：
  //   实测 shipped 那版 W1 的分布只有 1 条（snapshot.rs 的 fmt-write），而预演按返回类型量出 13 处真丢弃。
  //   这张映射是**合成的** —— W0 不许依赖真仓的声明，否则"今天恰好解析得到"会变成判据的一部分。
  const M = new Map([
    ['insert_decision', new Set(['Result<(), rusqlite::Error>'])],
    ['delete_care_event', new Set(['Result<bool, rusqlite::Error>'])],
    ['persist_turn_history', new Set(['Option<i64>'])],
    ['insert_mood_log', new Set(['Option<i64>', 'Result<(), rusqlite::Error>'])],
    ['bump_llm_budget', new Set(['UNPARSED'])],
    // 第一百九十五批（任务「execute_ / ensure_ 并进写入族」）的合成声明：真仓里 `ensure_schema` 是**私有**
    // 模块内函数、点号/裸调用居多，`DB_VERB` 要的是 `::` 路径形 ⇒ W2 的夹具走"查不到定义 ⇒ 计数"那条
    // fail-loud 分支；这里喂两张合成声明，钉住"解析得到且是 Result ⇒ 抓"与"解析得到但非 Result ⇒ 放"两侧。
    ['ensure_fts_schema', new Set(['Result<(), rusqlite::Error>'])],
    ['ensure_thread_rows', new Set(['usize'])],
    ['execute_writeback', new Set(['Result<usize, rusqlite::Error>'])],
  ])
  const POS2 = [
    ['let _ = store::insert_decision(&g, d);', 'db-wrapper', 'let _ ='],
    ['store::delete_care_event(&g, id).ok();', 'db-wrapper', '.ok();'],
    ['drop(anima::repository::insert_mood_log(&g, &e));', 'db-wrapper', 'drop()'],
    // 同名两版（跨 crate 实测 144 组冲突）：只要**集合里有一条是 Result** 就必须计数 —— 取第一条会 fail-open
    ['let _ = repository::insert_mood_log(&g, &e);', 'db-wrapper', 'let _ ='],
    // 解析不出返回类型 ⇒ 计数（响亮）。"没读到"绝不当成"不是 Result"。
    ['let _ = store::bump_llm_budget(&g, scope, day, 0, now);', 'db-wrapper', 'let _ ='],
    // 查不到定义 ⇒ 同样计数
    ['let _ = crate::window_manager::WindowManager::save_all_positions(app);', 'db-wrapper', 'let _ ='],
    // 已有族**优先**：这一行归 sql-exec，新族不许把它的计数搬走（豁免账的 key 里有族名，搬走就对不上后果）
    ['let _ = conn.execute(sql, params);', 'sql-exec', 'let _ ='],
    // 第一百九十五批：`execute_` / `ensure_` 动词形（真仓 41 处路径调用的形状）
    ['let _ = crate::chat_index::ensure_fts_schema(&g);', 'db-wrapper', 'let _ ='],
    ['crate::migration::execute_writeback(&g).ok();', 'db-wrapper', '.ok();'],
    // 查不到定义 ⇒ 计数（"没读到"绝不当成"不是 Result"），哪怕动词是 ensure
    ['let _ = db::ensure_newline_terminated(&mut f);', 'db-wrapper', 'let _ ='],
  ]
  const NEG2 = [
    'let _ = crate::chat_history::persist_turn_history(a).await;', // 解析得到、且**全部**是 Option ⇒ 不算写库丢弃
    'if let Err(e) = store::insert_decision(&g, d) { tracing::warn!("{e}"); }',
    '// let _ = store::insert_decision(&g, d);',
    'let _ = store::load_all(&g);',
    'let _ = timeout(GRACE, async { child.wait().await }).await;',
    // 第一百九十五批：动词是 ensure 但解析得到、且不是 Result ⇒ 不许计数（否则 `ensure_*` 会把纯读函数拖进零位线）
    'let _ = store::ensure_thread_rows(&g);',
  ]
  const bad2 = []
  for (const [src, wantFam, wantForm] of POS2) {
    const got = discardOf(src, M)
    const [fam, ...rest] = (got ?? '').split(' ')
    if (fam !== wantFam || rest.join(' ') !== wantForm) bad2.push(`正例 ${wantFam}/${wantForm} 实得 ${got}：${src}`)
  }
  for (const src of NEG2) {
    const got = discardOf(src, M)
    if (got) bad2.push(`反例被误判为丢弃 ${got}：${src}`)
  }
  assert.deepEqual(bad2, [], 'db-wrapper 一族的口径不对 ⇒ 要么真丢弃继续静默，要么把已有族的计数搬走（W1 的 key 会变）')
  assert.equal(discardOf('let _ = store::insert_decision(&g, d);'), null, '不喂 fnRets ⇒ 新族一律不判（W0 的老格子依赖这个行为）')
  assert.equal(stmtKind('let _ = conn.execute_batch("PRAGMA busy_timeout=5000;");'), 'PRAGMA')
  assert.equal(stmtKind('let _ = conn.execute( "INSERT INTO compaction_segments'), 'MUTATION')
  assert.equal(stmtKind('let _ = conn.execute_batch("ROLLBACK;");'), 'ROLLBACK')
  assert.equal(stmtKind('let _ = c.execute(" SELECT 1'), 'OTHER', '只读语句不许被顺手归成 MUTATION 而误红')
  // 混句：免死牌那一边绝不能赢（第一百零八批评审复现出来的 fail-open 方向）
  assert.equal(stmtKind('let _ = conn.execute_batch("PRAGMA x=1; INSERT INTO t VALUES (1)");'), 'MUTATION',
    'PRAGMA + 数据变更的混句被归成 PRAGMA ⇒ 一条真丢数据的丢弃会拿着"尽力而为"的豁免过关')
  assert.equal(stmtKind('let _ = conn.execute_batch("ROLLBACK; DELETE FROM t");'), 'MUTATION',
    '同上：ROLLBACK 打头不改变后面那条 DELETE 的后果')
})

/** W1 与 W2 共用**同一份采集器**（规则「同一条尺子只留一份实现」：不抄第二份面）。`sources` 只给 W2 的
 *  夹具用 —— **按路径整份替换**正文，面的口径（哪些文件在扫、怎么计数）不动 ⇒ 不会另起一份采集器。
 *  ⚠️ `fnReturnTypes` 永远从**真仓文件**解析：夹具名刻意不定义 ⇒ 走「查不到定义 ⇒ 一律计数」那条 fail-loud 分支。 */
function scanWrites({ sources = null } = {}) {
  const files = trackedRust()
  const fnRets = fnReturnTypes(files)
  const seen = new Map(), unregistered = []
  let writes = 0
  for (const f of files) {
    let src
    if (sources !== null && sources.has(f)) src = sources.get(f)
    else { try { src = readFileSync(join(ROOT, f), 'utf8') } catch { continue } }
    if (fileHasWrite(src)) writes++
    const lines = src.split('\n')
    lines.forEach((l, i) => {
      const fam = discardOf(l, fnRets)
      if (!fam) return
      const [family, form] = fam.split(' ')
      // 跨行调用：SQL 文本常在 callee 的下一行 ⇒ 种类判断要拼上下文
      const kind = family === 'sql-exec' ? stmtKind(l + ' ' + lines.slice(i + 1, i + 4).join(' ')) : 'OTHER'
      const key = `${f}|${family}|${kind}`
      seen.set(key, (seen.get(key) || 0) + 1)
      if (!DISPOSALS.some(d => `${d.file}|${d.fam}|${d.kind}` === key)) {
        unregistered.push(`${f}:${i + 1} [${family}/${kind}/${form}] ${l.trim().slice(0, 64)}`)
      }
    })
  }
  return { files, fnRets, seen, unregistered, writes }
}

test('W1 写入结果不许被静默丢掉：未登记即红；豁免账要能对上实际条数', () => {
  const { files, fnRets, seen, unregistered, writes } = scanWrites()
  assert.ok(files.length >= 175, `被跟踪的 .rs 只有 ${files.length} 个（本批实测 175）⇒ 采集面塌了，别把"0 处"当安全`)
  const stale = DISPOSALS.map(d => {
    const got = seen.get(`${d.file}|${d.fam}|${d.kind}`) || 0
    return got === d.n ? null : `${d.file} [${d.fam}/${d.kind}] 登记 ${d.n}，实得 ${got}`
  }).filter(Boolean)
  if (process.env.SILENT_WRITE_DUMP) {
    console.error(`W1 .rs=${files.length} 含写入调用的文件=${writes} 登记条目=${DISPOSALS.length}`)
    console.error('实得分布: ' + JSON.stringify(Object.fromEntries([...seen.entries()].sort())))
    console.error('未登记: ' + (unregistered.join(' ; ') || '（无）') + '  账不符: ' + (stale.join(' ; ') || '（无）'))
  }
  // 这条下限以前用一条**手抄的**正则算（`fs::write|execute|write_all|flush`），与 FAMILY_RE 各自演化
  // ⇒ 批 106 报的 31 其实量的是比门禁自己更窄的一张面。现在由 FAMILY_RE 自己导出一张面（`fileHasWrite`），
  // 加入 fsync/to-writer/fs-copy/set-len 四族后实测 61 ⇒ 零余量钉住：摘掉任何一族当场红。
  // ⚠️ 任务 #7 把 `DB_VERB`（一方写库包装）也接进这张面 ⇒ 实测 **61 → 72**（多出的 11 个文件里只有新族盖得住）。
  // 第一百九十五批把动词组扩到 `execute` / `ensure` ⇒ 实测 **72 → 74**（新增的两个文件
  // `ai_chat/tools/mod.rs`（23 处 `xx::execute_yy_tool(`）与 `plugins/builtin.rs`（5 处）今天**只有新族盖得住**；
  // 站点数一位不动 = 0，因为这两处的调用全在 match 臂 / `.await` 上，不在四种丢弃形态里）。
  // 第一百九十七批把 **`fs-remove`**（删除也是状态变更）接进 FAMILY_RE ⇒ 实测 **74 → 76**
  // （新增 `fs_discard.rs` 与被 `use std::fs;` 写成裸形的那批文件），站点面一次接进 **45 处**（全部逐条判定过）。
  // 下限仍取**零余量**：摘掉 `fileHasWrite` 里任何一项当场红 ⇒ 别让"新族"变成一个没人看着的分支。
  // ⚠️ 第二百一十六批现测：加 `fs-mkdir` **之前**这个数已经是 **77**（批 197 记 76 ⇒ 那句"零余量"当时起
  // 就已经有 1 的余量，只是没人现跑）。本批接进 `fs-mkdir` 后 **79**（+`shell_env/service.rs`、`+sherpa.rs`
  // 两个只有新族盖得住的文件）⇒ 下限提到当天的实测值，把余量收回去。
  assert.ok(writes >= 79, `只有 ${writes} 个文件里有写入类调用（第二百一十六批实测 79）⇒ 采集面退化，零位线成了空线`)
  assert.deepEqual(unregistered, [],
    '出现未登记的"写入结果被丢掉" ⇒ 要么处理（if let Err(e) = … { tracing::warn!/emit_log }），'
    + '要么在 DISPOSALS 里写清"为什么丢掉是安全的"。数据变更类（MUTATION）不给豁免')
  assert.deepEqual(stale, [], '豁免账与实际条数不符 ⇒ 多的要新登记，少的要删（僵尸条目会让这张表烂成随便加的口子）')
  assert.ok(DISPOSALS.every(d => d.why && !/没处理|忘了|待办/.test(d.why)), '每条豁免都必须回答"为什么这一处丢掉是安全的"')
})

test('W2 `execute`/`ensure` 并进 DB_VERB 要有行为证据：摘掉动词组 ⇒ 夹具格必红；动词组外的路径调用不许被顺手抓', () => {
  // 第一百九十四批那套三断言形状（§7.214 的纪律：**"改了判据但没有一次改动能让它红"= 无牙**）。
  // 今天的真树站点数 = 0（普查现证：41 处路径调用全在 match 臂 / `.await` / `?` 上，不沾四种丢弃形态），
  // 所以"面 72→74"只证明**采集**接上了，不证明**判据**接上了 —— 必须用注入夹具让它能单独变红。
  // 这把锚与密钥锚不同：它**不豁免任何测试文件**（W1 的面 = trackedRust 全量），所以"夹具/产品"之分没有
  // 语义 ⇒ 两发夹具都落在真产品模块（`chat_history.rs` / `turn_persist.rs`），行为证据靠**动词**分两侧：
  //   ① 组内动词（ensure_）必须被计数 —— 摘掉 `|execute|ensure` ⇒ 这一格红（突变矩阵现测）；
  //   ② 组外动词（load_）的同一形状必须**不**被计数 —— 证明计数靠的是动词白名单，不是"任意 `::` 调用"；
  //   ③ 空夹具哨兵先行：注入没进面时前两条是对空集合恒真（第一百九十四批的 M7 正是这一形）。
  // ⚠️ 夹具正文**在测试里拼**、按路径整份替换，不许落进仓库文件（账本与仓都是全仓锚的语料 —— §7.213 教训）。
  const CALLEE = 'ensure_w2_' + 'probe'   // 运行时拼名 ⇒ 真仓永远查不到定义 ⇒ 走"查不到 ⇒ 计数"那条 fail-loud 分支
  // ⚠️ `writes` 这张面与密钥锚的 `scanned` **不同**：它按正文内容判定（fileHasWrite），整份替换会让被换
  //    文件的在面状态漂移（实测把两个本来就是面文件换成纯夹具 ⇒ 74 → 73，哨兵抓到的第一次就是这个）。
  //    ⇒ 两发正文都必须**自带一条 stdlib 级写入**让文件留在面上，与夹具动词无关：
  const STD_WRITE = '  std::fs::write(&p, b"x").ok();\n'   // 面资格用；控制组只数 db-wrapper，这条不计入断言
  const F1 = 'src-tauri/crates/yeli-core/src/chat_history.rs'
  const F2 = 'src-tauri/crates/yeli-core/src/ai_chat/turn_persist.rs'
  const B1 = 'pub fn w2_fixture() {\n  let _ = crate::w2_store::' + CALLEE + '(&g);\n}\n'
  const B2 = 'pub fn w2_control() {\n' + STD_WRITE + '  let _ = crate::w2_store::load_w2_' + 'probe(&g);\n}\n'
  const { seen, writes } = scanWrites({ sources: new Map([[F1, B1], [F2, B2]]) })
  const hits = (f) => [...seen.entries()].filter(([k]) => k.startsWith(f + '|db-wrapper|'))
  assert.ok(writes >= 76 && hits(F1).length === 1,
    `注入没进面（writes=${writes}，夹具站点 ${hits(F1).length}）⇒ 夹具是空的，0 命中不等于安全`)
  assert.equal(hits(F1)[0][1], 1,
    '`ensure_` 的丢弃没有被计入 db-wrapper ⇒ 并入的那一项是死的，真丢弃会继续静默')
  assert.deepEqual(hits(F2), [],
    '动词组外的 `load_` 同形状被计数 ⇒ 尺子过宽，W1 的零位线会把非写入调用诬成站点')
})

test('W3 `fs-remove` 要有行为证据：摘掉这一族 ⇒ 注入的删除丢弃必失算；已经留痕的写法不许被算成丢弃', () => {
  // 与 W2 同一形状（§7.214 那条纪律：**改了判据却没有一次改动能让它红 = 无牙**）。
  // 这一族的特殊之处：真树**有** 45 处站点，而它们全部已逐条登记 ⇒ "摘掉族"在真树上只会让豁免账变红，
  // 量不出"新丢弃会不会被放过" ⇒ 判据的牙仍然只能由注入夹具给。
  // 夹具按**路径整份替换**、正文在测试里拼，不落进仓库文件（账本与仓都是全仓锚的语料 —— §7.213）。
  const F = 'src-tauri/crates/yeli-core/src/session_loop/perception/snapshot.rs'
  const body = [
    'pub fn w3_fixture() {',
    '  std::fs::write(&p, b"x").ok();',                        // 保面资格（§7.215 在册②）
    '  let _ = std::fs::remove_file(&p);',                     // 组内：完全限定的删除丢弃
    '  fs::remove_dir_all(&d).ok();',                          // 组内：`use std::fs;` 之后的裸形
    '  crate::fs_discard::remove_file_logged(&p, "夹具");',     // 已留痕的出口 ⇒ 不许计
    '  std::fs::remove_file(&q).unwrap();',                    // 响亮 panic ⇒ 不许计
    '}',
  ].join('\n')
  const { seen, writes } = scanWrites({ sources: new Map([[F, body]]) })
  const hits = [...seen.entries()].filter(([k]) => k.startsWith(F + '|fs-remove|'))
  assert.ok(writes >= 76 && hits.length === 1,
    `注入没进面（writes=${writes}，夹具站点 ${hits.length}）⇒ 夹具是空的，0 命中不等于安全`)
  assert.equal(hits[0][1], 2,
    `两条删除丢弃（限定形 + 裸形）应合成 2 处，实得 ${hits[0][1]} ⇒ 这一族是死的，摘掉它也不会有人响`)
  assert.ok(![...seen.keys()].some(k => k.startsWith(F + '|db-wrapper|')),
    '`remove_file_logged` / `.unwrap()` 被判成丢弃 ⇒ 面开始诬指修好的那一档，零位线会被绕开')
})

test('W4 库打开不许把"打不开"降级成"没有数据"：`.ok()?` 与 `let Ok(..) = open(..)` 两形都是零位线，摘掉判据 ⇒ 注入夹具必红', () => {
  // 第二百零四批。这一族与 W1 同一条"不许静默"的要求，但**丢的不是 Result，是原因**：
  // 六处 `Connection::open(..)` 的降级写法让聊天历史 / 压缩段 / 媒体任务 / 归档计数在库打不开时
  // 各自返回空值，而空值在 UI 上正是"没有记录"的样子 ⇒ 用户以为数据没了，日志里却一个字没有。
  // 刻意**不扩** DISCARD_FORMS：`.ok()?` 一旦进全局丢弃形态，别的族里现存的 `.ok()?` 会一夜之间
  // 变成未登记站点（面被顺手撑大 ⇒ 零位线变成诬指，下一批只能靠豁免绕开）。
  const OPEN_SHAPES = [
    ['open-ok-none', /Connection::open(?:_in_memory)?\s*\([^;]*\)\s*\.ok\(\)/],
    // 同上（批 205 补）：行首锚，`if let Ok(..)` 是分支不是丢弃 —— 今天真树没有这一形，
    // 但不锚住就是"等着被误判的洞"，与 W5 用同一条写法。
    ['open-let-else', /^\s*let\s+Ok\([^)]*\)\s*=.*Connection::open/],
  ]
  function scanOpen({ sources = null } = {}) {
    const hits = []
    for (const f of trackedRust()) {
      let src
      if (sources !== null && sources.has(f)) src = sources.get(f)
      else { try { src = readFileSync(join(ROOT, f), 'utf8') } catch { continue } }
      src.split('\n').forEach((l, i) => {
        // 与 discardOf 同一条约定：行首注释不参与形状采集（本文件的头注与本批新增那格的
        // doc 注释都**逐字写着这两种坏形状** ⇒ 不跳就是自己造出 2 处假站点）
        if (/^\s*\/\//.test(l)) return
        for (const [shape, re] of OPEN_SHAPES) {
          if (re.test(l)) hits.push(`${f}:${i + 1} [${shape}] ${l.trim().slice(0, 60)}`)
        }
      })
    }
    return hits
  }
  // ① 牙：两形各一枚必须被抓；两种已修写法不许被抓。夹具按路径整份替换，正文在测试里拼
  //    （账本与仓都是全仓锚的语料 ⇒ 不许把被测形状原样抄进文件，§7.213）。
  const F = 'src-tauri/crates/yeli-core/src/db_open.rs'
  const fixture = [
    'fn w4_bad() {',
    '  let c = Connection::open(&p).ok()?;',
    '  let Ok(c2) = Connection::open(&p) else { return };',
    '}',
    'fn w4_fixed() {',
    '  let c = Connection::open(&p).map_err(|e| format!("open: {e}"))?;',
    '  let c2 = crate::db_open::open_db_or_none(&p, "夹具");',
    '}',
  ].join('\n')
  // `sources` 只替换**那一个路径**（不是整棵树）⇒ 夹具的断言必须先按路径收窄，
  // 否则真树那 6 处会混进来，"注入 2 处"就变成"注入 8 处"（本批第一次跑就是这样红的）。
  const fix = scanOpen({ sources: new Map([[F, fixture]]) }).filter(h => h.startsWith(F + ':'))
  assert.equal(fix.length, 2,
    `注入的两形应各抓一枚，实得 ${fix.length} ⇒ 夹具是空的或被抓多了：\n${fix.join('\n')}`)
  assert.ok(fix.some(h => h.includes('[open-ok-none]')) && fix.some(h => h.includes('[open-let-else]')),
    `两形必须各有名有姓（只有一条在响 = 另一形是死的）：\n${fix.join('\n')}`)
  const sentinel = scanOpen({
    sources: new Map([[F, 'fn ok() {\n  let c = Connection::open(&p).map_err(|e| format!("open: {e}"))?;\n}']]),
  }).filter(h => h.startsWith(F + ':'))
  assert.equal(sentinel.length, 0, `已修写法被判成丢弃 ⇒ 零位线开始诬指：\n${sentinel.join('\n')}`)
  // ② 真树零位线（测试段今天 0 命中 ⇒ 不需要产品/测试分面，口径写在账本 §7.224）
  const real = scanOpen()
  assert.equal(real.length, 0,
    `产品段还有 ${real.length} 处把"库打不开"压成空值 ⇒ 用户看到的是"没有记录"：\n${real.join('\n')}`)
})

test('W5 数据目录解析失败不许静默：`.app_data_dir().ok()` 与 `let Ok(..) = app_data_dir()` 两形零位线；作者写明的豁免双向对账；摘掉判据 ⇒ 注入夹具必红', () => {
  // 第二百零五批。这一格是 W4 的**上一环**：目录都拿不到时，库必然打不开，而今天七处调用点
  // 直接把失败变成"空列表 / None" ⇒ 与"目录里真没数据"在日志里长得一模一样。
  // ⚠️ `chat_history.rs:344` 那条注释自己就写着"'没打通'和'通了但库里真没逾期行'在日志里长得一模一样"
  //    ⇒ 现症不是我推出来的，是仓里写下来却没做的。
  // 只盯**丢弃形状**：`if let Ok(dir) = …` 那 14 处是分支（后果取决于 else 体），
  // 与本锚头注写明的"分支覆盖是另一把尺子"同一口径 ⇒ 不在这里判，别把它当已覆盖。
  const DIR_SHAPES = [
    ['dir-ok-discard', /\.app_data_dir\(\)\s*\.ok\(\)/],
    // `^\s*let` 是**必须**的：`if let Ok(dir) = …app_data_dir()` 是分支（14 处，后果看 else 体），
    // 与本锚头注"分支覆盖是另一把尺子"同一口径 ⇒ 不加行首锚就会把分支误判成丢弃（本批先红时就是这样报出 22 处）。
    ['dir-let-Ok-else', /^\s*let\s+Ok\([^)]*\)\s*=.*app_data_dir\(\)/],
  ]
  // 作者写明的豁免（双向对账：少了 ⇒ 僵尸红；多了 ⇒ 未登记红）
  const DIR_EXEMPTS = [
    {
      file: 'src-tauri/crates/yeli-core/src/runtime/agent_loop.rs',
      n: 1,
      why: '该处注释（现读 :91-93）写明"白名单只放宽门，缺席不放宽任何东西"且"app_data_dir() 失败会让 DB/skills/config 全线不可用，另有明确报错点" ⇒ 在这里再记一次只会重复别人的报错',
    },
  ]
  function scanDir({ sources = null } = {}) {
    const hits = []
    for (const f of trackedRust()) {
      let src
      if (sources !== null && sources.has(f)) src = sources.get(f)
      else { try { src = readFileSync(join(ROOT, f), 'utf8') } catch { continue } }
      src.split('\n').forEach((l, i) => {
        if (/^\s*\/\//.test(l)) return // 与 W4/discardOf 同一条约定：行首注释不参与形状采集
        for (const [shape, re] of DIR_SHAPES) {
          if (re.test(l)) hits.push(`${f}:${i + 1} [${shape}] ${l.trim().slice(0, 60)}`)
        }
      })
    }
    return hits
  }
  // ① 牙：两形各一枚必须被抓；两种"已经处理过的写法"不许被抓
  const F = 'src-tauri/crates/yeli-core/src/db_open.rs'
  const fixture = [
    'fn w5_bad() {',
    '  let d = app.path().app_data_dir().ok()?;',
    '  let Ok(d2) = app.path().app_data_dir() else { return };',
    '}',
    'fn w5_fixed() {',
    '  let d = crate::db_open::app_data_dir_logged(app, "夹具")?;',
    '  let d3 = app.path().app_data_dir();',
    '}',
  ].join('\n')
  const fix = scanDir({ sources: new Map([[F, fixture]]) }).filter(h => h.startsWith(F + ':'))
  assert.equal(fix.length, 2,
    `注入的两形应各抓一枚，实得 ${fix.length} ⇒ 夹具是空的或被抓多了：\n${fix.join('\n')}`)
  assert.ok(fix.some(h => h.includes('[dir-ok-discard]')) && fix.some(h => h.includes('[dir-let-Ok-else]')),
    `两形必须各有名有姓：\n${fix.join('\n')}`)
  // ② 豁免账双向对账：每条豁免都得对上实际条数（文件没了或别人也来一条 ⇒ 红）
  const real = scanDir()
  for (const ex of DIR_EXEMPTS) {
    const got = real.filter(h => h.startsWith(ex.file + ':')).length
    assert.equal(got, ex.n,
      `豁免 "${ex.file}" 登记 ${ex.n}，实得 ${got} ⇒ ${got === 0 ? '豁免已成僵尸（该删）' : '这里又多出一处静默'}`)
  }
  // ③ 真树零位线：除豁免之外必须 0
  const unexempted = real.filter(h => !DIR_EXEMPTS.some(ex => h.startsWith(ex.file + ':')))
  assert.equal(unexempted.length, 0,
    `产品段还有 ${unexempted.length} 处把"拿不到数据目录"压成空值 ⇒ 与"没有数据"同形：\n${unexempted.join('\n')}`)
})

test('W6 `fs-mkdir` 要有行为证据：摘掉这一族 ⇒ 注入的建目录丢弃必失算；走 `?` / 已留痕的写法不许被算', () => {
  // 第二百一十六批。这一族进来是**补一条缝**：批 197 把"删除也是状态变更"接进面时，没接它的对偶
  // `fs::create_dir(_all)`（现测 7 处，全在账里）⇒ 不加这一格，"这一族是死的"没人会知道。
  // 与 W2/W3 同一形状（§7.214 的纪律：**改了判据却没有一次改动能让它红 = 无牙**）。
  // 夹具按**路径整份替换**、正文在测试里拼，不落进仓库文件（账本与仓都是全仓锚的语料 —— §7.213）。
  const F = 'src-tauri/crates/yeli-core/src/chat_history.rs'
  const body = [
    'pub fn w6_fixture() {',
    '  std::fs::write(&p, b"x").ok();',                        // 保面资格（fileHasWrite 只看内容，不看族）
    '  let _ = std::fs::create_dir_all(&d);',                  // 组内：完全限定形
    '  fs::create_dir(&d).ok();',                              // 组内：`use std::fs;` 之后的裸形 + `.ok()` 形
    '  std::fs::create_dir_all(&d)?;',                         // 走 `?` 传错 ⇒ 不许计（值丢了，错没丢）
    '  if let Err(e) = std::fs::create_dir_all(&d) { tracing::warn!("{e}"); }', // 已留痕 ⇒ 不许计
    '}',
  ].join('\n')
  const { seen, writes } = scanWrites({ sources: new Map([[F, body]]) })
  const hits = [...seen.entries()].filter(([k]) => k.startsWith(F + '|fs-mkdir|'))
  assert.ok(writes >= 79 && hits.length === 1,
    `注入没进面（writes=${writes}，夹具站点 ${hits.length}）⇒ 夹具是空的，0 命中不等于安全`)
  assert.equal(hits[0][1], 2,
    `两条建目录丢弃（限定形 + 裸形）应合成 2 处，实得 ${hits[0][1]} ⇒ 这一族是死的，摘掉它也不会有人响`)
  assert.equal(seen.get(F + '|fs-write|OTHER'), 1,
    '保面资格那条 `fs::write(…).ok();` 没被算成 fs-write ⇒ 夹具正文根本没进扫描器（这一格是正对照，不是装饰）')
})
