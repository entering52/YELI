// 「防止 SQL 注入（使用参数化查询）」的门禁（第八十四批立尺；第八十六批补漏 = v5；第八十八批
// 按第二轮评审补漏 = v6）。下面 ①②③ 是 v3 的三处翻车，v4/v5/v6 的补充一律用普通条目写，
// 把带圈编号留给 G1 用例名（每个圈号 = 一次真实翻车，用例与账本互相指认）。
// 第一百一十四批：采集器（掩码 → 字面量 → 逐槽分类 → 全仓扫描）整块搬进 `lib-sql-scan.mjs`，
// 本文件只剩登记表与 G1–G5 —— 因为判据那一半加到 818 行会破 `file-size` 的 800 上限。
// 为什么 v3 不能落地（它自己的 G1 就报了 4 例失败，我差点把它的读数当基线登记进去）：
//   ① 槽位要求"花括号里非空" ⇒ 漏掉 `format!("… id = {}", uid)` 这种**位置槽**——最经典的注入形状；
//   ② 整文件扫字面量 ⇒ 把 `///` 文档注释里的 `{占位}` 当成 SQL 站点采进来（immune.rs 4 条全是注释）；
//   ③ 字符串相加形只算了 site 没算值档 ⇒ `"SELECT … id = " + uid` 逃过零位线。
// v4 的三处修：注释在**扫描前**按状态机抹掉（保偏移，行号不漂）；Rust 侧只在 `format!(`/`write!(`
//   上下文里认槽（这样夹具里的 JSON 字面量 `'{}'` 不会被误认），非该上下文仍要求具名槽；相加形按
//   "加号左侧文本"判定值位置。
// v5 补的四条（评审批次 84 的 B1/B2/N1/N2；一把"看起来绿、其实没看见"的尺比没尺更坏）：
//   - **多行 Rust 字面量**此前整类隐形（`"` 正则不许换行）⇒ 新开一趟，只在"格式宏的参数位上的
//     开引号"处进入、逐字符找闭引号（不把 `\n` 放进通用字符类：一个游离 `"` 会让后续配对整体漂移，
//     实测会把两处站点并进同一段、把占位符表误判成值档）；
//   - `LIKE '%${q}%'`（最主流的模糊查询）此前不算值档 ⇒ 引号与槽之间允许 `%`/`_`；
//   - `WHERE strength > ${min}` 此前不算值档，而 FRAGMENT_KW 早就认 `>` 是谓词算符 ⇒ 两条规则对齐；
//   - `argsAfter` 拿"第一个 `)`"当实参表结尾 ⇒ 实参里有嵌套调用就截断 ⇒ 判定随写法漂移。
// v6 补的三条（评审批次 84 第二轮的 B1/B4/N2）：
//   - 豁免**绑到槽**（(文件, 槽名, 字面量片段) 三元组）：只绑片段时，往一条已豁免的 SQL 里再加
//     一个真值槽就自动免检 —— 实测 `summary = '{query}'` 塞进 run_detail 那条 ⇒ G2 全绿；
//   - 值档位置补 `IS` / `BETWEEN`：FRAGMENT_KW 一直认它们是谓词算符，两条规则原先自相矛盾；
//   - 名字白名单（STRUCTURAL_EXPR）放过去的每一个槽都进 **G4 抑制账**，按 (文件, 实参首 token)
//     登记 ⇒ 新增未登记即红。名单本身是 fail-open 的（变量叫 `placeholders` 就能自我声明），
//     文本门禁做不了数据流，但至少"真值档 3 处"不再悄悄依赖一张没人看的名单。
// v7 补的两条（评审批次 115 的 **B-115-1（blocking）** 与 m-115-5，第一百一十六批）：
//   - **拼接操作数的登记身份改成取自源码文本**。v6 只给插槽臂装了"非值档只认裸标识符"的闸，
//     拼接臂却把**任意**操作数登记成同一个常量 `(拼接操作数)` ⇒ 原地把 `+ scope` 换成
//     `+ req.raw_sql` 账上一字不动；而且操作数一带括号或取反（`+ (a ? b : req.evil)`、`+ !flag`）
//     连**站点**都不产出（旧正则的操作数字符类是 `[\w.$[\]]+`）。现在两臂共用同一条 `classifyHole`
//     ⇒ 一条尺子只住一处。⚠️ 真实语料里 cat 字面量实测 **0 处**，所以这一档**只有合成夹具能判**
//     （下面的 CAT1–CAT5 就是它全部的牙）。
//   - **抑制位要过形状闸**（`NAME_OR_CALL`）：名单是子串测试且排在值位判断之前 ⇒
//     `{in_place ? req.user_pred : in_place}` 曾整段被吞成"抑制"、身份还取首 token。
//     现在表达式必须是"一个引用或一层调用"才允许抑制；`placeholders(req.evil)` 这类**实参内部**
//     仍是名单的固有 fail-open（缓解照旧是 G4 逐条进账，不是这里）。
// 仍然**看不见**的形状（明写，别当成已覆盖）：`concat!("SELECT …", "'{}'")` 与
//   `sql.push_str(user_var)`（无字面量、无槽）—— 文本口径的边界外，见账本 §7.97 的队列；
//   未闭合的 `r#"` 一律不补采（语法上不该存在，宁可少采也不猜跨度）。
//   ⚠️ raw string 里的 SQL 以前在这条名单上（批 92 修 B-2 时把正文整体抹白，顺手让"具名槽写在
//   r#"…"# 里"从红变成一声不响 —— 评审批次 92 的 B1）。**批 96 起已补采**：`analyze` 按同一套
//   门槛把正文补回成字面量，G1 的 ㉚/㉛/㉜ 钉住（含"日志宏里的原始串仍不许算站点"的反向哨兵）。
// 一处**在册未覆盖** + 一处**上一批记错的结论已推翻**（评审批次 96 的 m1 / B-2）：
//   - 生命周期撇号那条规则确实没有能单独变红它的改动：摘掉该分支后 G1 全部用例照旧绿（实测）。
//     但**不能由此推出"按扩展名分派也造不出判据"** —— 批 96 就是这么推的，错了：Rust 那条原始串
//     分支会把正文写成空格，改的**就是**输出文本。实测 analyzeFile('a.rs', ㉕形) 出站点、
//     analyzeFile('a.ts', ㉕形) 不出 ⇒ G1 现在断"两侧读数必须不同"（见 DISPATCH）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import { ROOT, lineOf, analyze, analyzeFile, scan } from './lib-sql-scan.mjs'

/** 证据行必须落在站点上方 within 行内（siteLine = 字面量起始行，1 基）。返回 `{line, pos}`，
 *  `pos` = 证据文本**结尾**的绝对偏移（0 基）—— 调用方要拿它去开"证据之后不许重绑"的窗口；
 *  未命中返回 null（不能用 0 当哨兵：文件开头第 1 行的 pos 就接近 0）。 */
function findAbove(src, siteLine, text, within) {
  const lines = src.split(/\r?\n/)
  const starts = []
  let acc = 0
  for (const l of lines) {
    starts.push(acc)
    acc += l.length
    // split 把 `\r` 丢了 ⇒ 只按 +1 推偏移会在 CRLF 文件里逐行累计漂移（实测 graph.rs 上差 208 个
    // 字符，正好把"证据行自己的行尾"当成窗口起点，于是豁免被自己判成重绑）。按真实行尾长度推进。
    acc += src[acc] === '\r' ? 2 : 1
  }
  for (let i = siteLine - 2; i >= Math.max(0, siteLine - 1 - within); i--) {
    // 行内取**最后一处**命中：一处证据在同一行出现两遍时，indexOf 会把两处之间那段本在证据
    //    之前的代码也算进窗口 ⇒ 假红（评审批次 96 的 m-3；注释说的是「以最晚那条为界」）
    const at = lines[i] ? lines[i].lastIndexOf(text) : -1
    if (at >= 0) return { line: i + 1, pos: starts[i] + at + text.length }
  }
  return null
}

/** 证据之后、站点之前，这个槽又被绑了一次 ⇒ 那条证据证的不再是**这个值的出处**
 *  （评审批次 88 的 B-1；窗口从"整行"收紧成"偏移区间"是评审批次 92 的 m2）。评审的复现：graph.rs:209
 *  的取值行保留不动，下面加一行同名重绑 ⇒ needle 仍在窗口内 ⇒ 三条判据全绿，而用户数据被拼进
 *  `is_archived = {archived}`。m2 又给出两种同行写法：重绑拼到**证据行的行尾**、或拼到**站点行
 *  的行首** —— 按整行开闭区间各漏一种，所以这里用 [证据文本结尾, 站点字面量开头) 这段偏移。
 *  口径：以**最后一条**命中的证据为界（多条证据时最晚那条才是出处声明）。纯文本、不做数据流
 *  ⇒ 宁可把"改了名又赋回来"报成红让人来判，也不放过同名重绑。返回命中行的行号，0 = 无重绑。 */
function reboundAfter(src, fromPos, toPos, slot) {
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(slot)) return 0
  // 返回值三种，不许合并（评审批次 96 的 B-1）：0 = 查过了、窗口内没有重绑；
  // -1 = **窗口开不了**（证据不在站点之前）⇒ 这是门禁的缺陷，不能读成"已确认无重绑"。
  if (!(toPos > fromPos)) return -1
  const re = new RegExp(String.raw`(?:\blet\s+(?:mut\s+)?|\b)` + slot + String.raw`\s*(?:=[^=]|:\s*[^:])`)
  const rows = src.slice(fromPos, toPos).split('\n')
  const at = rows.findIndex(l => re.test(l))
  if (at < 0) return 0
  let off = 0
  for (let k = 0; k < at; k++) off += rows[k].length + 1
  return lineOf(src, fromPos + off)
}

// ── G3 全集登记（33 → **43** 处 / 12 个文件，第八十六批）。⚠️ 这 10 处**不是新长出来的债**：
//    它们一直在那里，是旧采集器"不许字面量跨行"看不见的（评审批次 84 的 B1）。修好那一条后
//    重扫得到 43 ⇒ 逐条读过：插的全是 `{scope}`/`{in_place}`/`{}`←placeholders(n)/
//    `{NODE_COLS}`/`{ACTIVE_COLS}`/`{CHAT_FTS_STATE_TABLE}`/`?{idx}` 这类**标识符位或占位符表**，
//    真值档仍是 3 处（全在 graph.rs，见 EXEMPT）。
//    口径 = "SQL 文本由插值/拼接得到"的站点，含标识符位（表名/列名/索引名/列清单——SQLite
//    参数化救不了，只能人审）。新增一个站点就必须先写清"它插的是什么、为什么不能绑定"再登记；
//    修掉了要下调。
const BASELINE = {
  'src-tauri/crates/yeli-core/src/anima/db.rs': 3,
  'src-tauri/crates/yeli-core/src/anima/e2e.rs': 1,
  'src-tauri/crates/yeli-core/src/anima/graph.rs': 10,     // 5 → 10：5 处跨行字面量此前隐形
  'src-tauri/crates/yeli-core/src/anima/immune.rs': 2,
  'src-tauri/crates/yeli-core/src/anima/repository.rs': 8, // 9 → 8（2026-12-04 删 load_dream_memories）：7 → 9：2 处跨行（{ACTIVE_COLS} + IN({})）
  'src-tauri/crates/yeli-core/src/chat_history.rs': 2,     // 1 → 2（2026-12-05 阶段三 Commit 1：`clear_frontend_tables` 的 `DELETE FROM {table}`，表名来自本模块常量 FRONTEND_TABLES，表名不能绑定；从 Database.ts 账上搬家，净增 0）
  'src-tauri/crates/yeli-core/src/chat_history/frontend_tests.rs': 1, // 新登记：测试辅助 rows_in 的 `SELECT COUNT(*) FROM {table}`，表名只会是用例里写死的前端业务表字面量（整文件只进测试构建）
  'src-tauri/crates/yeli-core/src/chat_index.rs': 4,       // 3 → 4：1 处跨行（IN ({}) 占位符表）
  'src-tauri/crates/yeli-core/src/db_merge.rs': 1,         // 新登记（阶段三收尾，采集器认到 `INSERT OR IGNORE INTO` 之后才可见）：`copy_table` 的 `INSERT OR IGNORE INTO {table} ({col_list}) VALUES ({placeholders})`，表名∈COPY_TABLES 常量、列名经 quote_ident 且只取两库公共列、占位符是自生成的 `?1, ?2…`；表名/列名不能绑定，值全走绑定
  'src-tauri/crates/yeli-core/src/media/video.rs': 2,      // 1 → 2：1 处跨行（IN ({}) 占位符表）
  'src-tauri/crates/yeli-core/src/session_loop/perception/commands.rs': 1, // 新登记：IN ({placeholders})，值域是 `?` 串
}

// ── G2 值档零位线的豁免：按 (文件, SQL 文本片段) 绑定，**不是**按文件——否则同一文件里
//    新长出一个真值拼接会被文件级豁免悄悄吃掉。每条还须给出仍可 grep 的证据。
// 豁免**按站点绑定**（评审批次 84 的 B3）：同一段文件里两处同形 SQL 的理由可以完全不同，
// 所以每条豁免的 `match` 要选到只能命中它那一条 —— 本批第一版把 :612 挂在"scope_where 做过
// 白名单清洗"这条不相干的理由下，实测删掉 :612 的取值行门禁照样绿（牙检测 E 抓到的）。
// 豁免**按 (文件, 字面量片段, 槽) 三元组绑定**（评审批次 84 的 B1）：只绑到字面量片段的话，
// 往同一条已豁免 SQL 里再加一个真值槽就自动免检 —— 实测把 `summary = '{query}'` 塞进
// run_detail 那条字面量，G2 全绿（而同一个槽新起一条字面量则红）。真实功能演进做的正是这件事
// （graph.rs:200 的注释就预告了"v2.0 将再并入 subject"）⇒ 一个槽一条豁免，槽名改了就要重新判。
const EXEMPT = [
  {
    file: 'src-tauri/crates/yeli-core/src/anima/graph.rs',
    slot: 'model',
    match: "is_archived = {archived} AND is_revoked = 0 AND embedding_model = '{model}'", // 只有 scope_where 命中
    needles: [
      [".filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')", 14],
      'fn test_scope_where_sanitizes_injection_characters',
    ],
    why: 'scope_where 那一路的 model：过白名单清洗（清洗行要在站点上方 14 行内，防同文件别处'
      + '的清洗行喂绿），注入字符回归测试必须还在',
  },
  {
    file: 'src-tauri/crates/yeli-core/src/anima/graph.rs',
    slot: 'archived',
    match: "is_archived = {archived} AND is_revoked = 0 AND embedding_model = '{model}'",
    needles: [['let archived = if include_archived { "1" } else { "0" };', 6]],
    why: '同一条字面量的另一个槽：archived 只能是 "1"/"0" 两个字面量之一，不是外部数据',
  },
  {
    file: 'src-tauri/crates/yeli-core/src/anima/graph.rs',
    slot: 'model',
    match: "WHERE id = ?1 AND is_revoked = 0 AND embedding_model = '{model}'", // 只有 run_detail 命中
    needles: [['fn run_detail(', 24], ['let model = embedder.kind().as_str();', 12]],
    why: 'run_detail 那一路的 model：**不经过** scope_where，值取自封闭枚举 EmbedderKind::as_str()'
      + '（只有 hash / bge-small-zh / gte-small-zh 三个 &\'static 字面量）。那行取值在文件里出现两次'
      + '（:342 与 :608）⇒ 必须绑到站点上方 12 行内。⚠️ 权衡：同函数里把取值行挪出窗口会**假红**，'
      + '需要人重新判定并改这一行 —— 比"全文 grep 谁都能喂绿"贵，但方向是响而不是哑。',
  },
]

test('G1 采集器自检：四种已踩过的漏检/误检形状 + 各形态正反例，一条不许掉', () => {
  const A = (s, ts) => { const x = analyze(s, !ts); return {
    site: x.some(v => v.siteOnly),
    // 四桶互斥：ident / unclassified 是新拆出来的两桶，漏掉这两个过滤条件就会把它们**算进 value**
    // ⇒ G1 那些"value 应为 N"的夹具在分类器改动后仍然绿，而绿的原因是错的（第一百一十二批）。
    value: x.filter(v => !v.siteOnly && !v.structural && !v.nonvalue && !v.unclassified),
    structural: x.filter(v => v.structural) } }
  const cases = [
    ['rust format! 位置槽在值位置', 'let q = format!("SELECT * FROM t WHERE id = {}", uid);', true, true],
    ['rust format! 具名槽在值位置', 'let q = format!("SELECT * FROM t WHERE id = {uid}");', true, true],
    ['rust 绑定参数不误报', 'conn.query_row("SELECT * FROM t WHERE id = ?1", params![uid], row)?;', false, false],
    ['rust 标识符(ALTER 列名)', 'let d = format!("ALTER TABLE chat_history ADD COLUMN {col} TEXT");', true, false],
    ['rust 谓词片段(②曾整条漏掉)', 'format!("is_archived = {archived} AND is_revoked = 0 AND embedding_model = \'{{model}}\'")', true, true],
    ['rust 夹具里的 JSON 字面量不是槽(③)', 'conn.execute("INSERT INTO t VALUES (\'d1\', \'{}\', 1);").unwrap();', false, false],
    // `?{}` 里填的是**占位符序号**（?1/?2…），与 ${placeholders} 同类 ⇒ 结构，不是值。
    // （原本我在这里期望 value=true，是判据想错对象：插值的对象是"第几个占位符"，不是用户数据。）
    ['rust push_str 攒 SQL 要采到(①)', 'sql.push_str(&format!(" AND tags LIKE ?{}", i));', true, false],
    ['rust push_str 拼值要进值档', 'sql.push_str(&format!(" AND owner = \'{}\'", name));', true, true],
    ['rust 跨行 format! 要采到(④)', 'let s = conn.prepare(&format!(\n  "SELECT id FROM t WHERE x = ?1 AND embedding_model = \'{model}\'"\n))?;', true, true],
    ['rust 文档注释里的槽不算站点', '/// 输出：`（{memory_type}·{fact_kind}）` 形如 SELECT x FROM y', false, false],
    ['ts 模板值位置', 'await db.execute(`SELECT * FROM t WHERE id = ${uid}`);', true, true, undefined, undefined, true],
    ['ts 已参数化不误报', 'await db.execute("INSERT INTO v (version) VALUES ($1)", [version]);', false, false, undefined, undefined, true],
    ['ts 模板标识符位', 'const rows = await p.select(`SELECT * FROM ${table}`);', true, false, undefined, undefined, true],
    ['ts 引号包住的名字', 'const x = await p.select(`SELECT name FROM sqlite_master WHERE name=\'${table}\'`);', true, true, undefined, undefined, true],
    ['ts 字符串相加(③)', 'const q = "SELECT * FROM t WHERE id = " + uid;', true, true, undefined, undefined, true],
    ['ts 占位符文本算结构不算值', 'const q = `SELECT n FROM sqlite_master WHERE name IN (${placeholders})`;', true, false, undefined, undefined, true],
    ['rust 位置槽落在值位置（实参是普通变量）', 'let q = format!("SELECT * FROM t WHERE owner = {}", name);', true, true],
    ['rust 位置槽实参是占位符表 ⇒ 结构', 'let s = format!("SELECT id FROM t WHERE id IN ({})", placeholders(n));', true, false],
    ['rust 跨行位置槽实参是占位符表 ⇒ 结构', 'let s = conn.prepare(&format!(\n  "SELECT a FROM t WHERE id IN ({})",\n  placeholders(ids.len())\n))?;', true, false],
    ['rust 错误文案里的 pragma 不算 SQL 站点', 'conn.execute("PRAGMA journal_mode=WAL;").map_err(|e| format!("pragma: {e}"))?;', false, false],
    ['rust 日志里的 x = {y} 不算 SQL', 'tracing::warn!(format!("user = {name} 登录成功"));', false, false],
    ['ts console.error 里的 SQL 字样不算站点', 'console.error(`[DB] legacy table ${table} EXISTS but SELECT failed`);', false, false, undefined, undefined, true],
    ['rust 日志里的 SQL 字样不算站点', 'log::warn!(format!("SELECT * FROM {} 扫描失败", t));', false, false],
    ['ts 日志里带引号插值不算 SQL', 'addLog(`找不到配置 (activeId=\'${id}\', len=${n})`);', false, false, undefined, undefined, true],
    // ↓ 第八十六批：评审 B1/B2/N1/N2/m2/m4 各补一例。这些形状此前"能过"只是因为采集器看不见它们。
    ['rust 字面量**本身**跨行要采到(⑤)', 'let s = format!("SELECT id FROM t\n  WHERE embedding_model = \'{model}\'");', true, true],
    ['rust 跨行字面量 + 占位符表实参 ⇒ 结构(⑥)', 'let s = conn.prepare(&format!("SELECT id FROM t\n  WHERE x = ?1 AND id IN ({})",\n  placeholders(ids.len())))?;', true, false],
    ['rust 无槽的 format! 不是站点(⑦)', 'let sql = format!("SAVEPOINT p; INSERT INTO t (a) VALUES (1);");', false, false],
    ['rust write!(sink, …) 也要认(⑧)', 'write!(sql, "SELECT * FROM t WHERE owner = \'{}\'", v);', true, true],
    ['ts LIKE 通配符包住值(⑨)', 'await db.execute(`SELECT * FROM t WHERE name LIKE \'%${q}%\'`);', true, true, undefined, undefined, true],
    ['rust LIKE 通配符包住值', 'let s = format!("SELECT * FROM t WHERE name LIKE \'%{q}%\'");', true, true],
    ['ts 比较运算符落在值位置(⑩)', 'await db.execute(`SELECT * FROM t WHERE strength > ${min}`);', true, true, undefined, undefined, true],
    ['rust 谓词片段 + 真·引号包值（graph.rs:210 实形）', 'format!("is_archived = {archived} AND embedding_model = \'{model}\'")', true, true],
    // ↓ 第八十八批：评审 B4（IS/BETWEEN 仍是值档盲区）与 N2（名字白名单的抑制必须留痕）。
    ['rust IS 落在值位置(⑪)', 'format!("SELECT a FROM t WHERE kind IS {k}");', true, true],
    ['rust BETWEEN 落在值位置(⑫)', 'format!("SELECT a FROM t WHERE n BETWEEN {lo} AND {hi}");', true, true],
    ['ts IS 落在值位置(⑬)', 'await db.execute(`SELECT a FROM t WHERE x IS ${y}`);', true, true, undefined, undefined, true],
    ['像占位符表 ⇒ 不进值档，但必须进抑制账(⑭)', 'let s = format!("SELECT a FROM t WHERE id IN ({})", placeholders(n));', true, false, true],
    ['真参数化（无槽）⇒ 站点与抑制都不该有', 'await db.execute("SELECT a FROM t WHERE id = $1", [uid]);', false, false, false, undefined, true],
    // ↓ 第八十八批的评审 B-2 / m-3 / m-5：这四类形状此前**没有任何正例**，所以采集器整类看不见
    //   它们时自检照样绿（B-2 尤其坏：它不是"少采一条"，而是把同一文件后半段全部抹掉）。
    ['rust 原始串里有 glob 也不许抹掉之后的代码(㉕ B-2)', 'let pat = r#"{"pattern":"**/*.rs","path":"src"}"#;\n  let q = format!("SELECT * FROM t WHERE id = {}", uid);', true, true],
    ['rust 生命周期撇号不许当字符串开头(㉖ B-2 同族)', 'fn f(x: &str) -> String {\n  let y: &\'static str = "k";\n  format!("SELECT a FROM t WHERE b = \'{}\'", x)\n}', true, true],
    ['writeln! 的位置槽也要采(㉗ m-3)', 'writeln!(sink, "SELECT * FROM t WHERE id = {}", uid);', true, true],
    ['块注释里的 SQL 站点不许被采(㉘ m-3)', '/* let s = format!("SELECT * FROM t WHERE id = {}", uid); */\nlet ok = 1;', false, false],
    // m-5：槽的**身份文本**必须干净 —— 豁免表按 `slot` 逐字相等匹配，尾巴上带 `)`/`;` 就是
    // "登记靠解析运气"。（这一条不是新增形状，是把已有形状的键钉稳：评审实测 `槽=model )`。）
    ['位置槽的实参不许把收尾括号吃进身份(㉙ m-5)', 'let s = conn.prepare(&format!("SELECT a FROM t WHERE id = {}", user_id))?;', true, true, undefined, ['user_id']],
    // ↓ 第九十六批：评审批次 92 的 B1。批 92 修 B-2 时把原始串正文**整体抹白**（状态机必须这么做），
    //   于是"具名槽写在 r#"…"# 里"这一形从红变成一声不响 —— 评审实测同一份代码在批 88 的门禁下红两条
    //   判据、批 92 之后全绿，而我当时只把这条改动记成"修复"。补采之后用这三条把方向钉住：两条正例
    //   （㉛ 同时钉住 B-2：带 /* 的原始串不许把后面的东西吃掉）+ 一条反向哨兵（日志宏里的原始串仍然
    //   不许算站点，否则补采只是把 B-2 的另一半换成假阳）。
    ['rust 原始串里的具名槽要进值档(㉚ B1)', 'pub fn f(uid: &str) -> String { format!(r#"SELECT * FROM t WHERE id = {uid}"#) }', true, true],
    ['含 /* 的原始串之后，另一个原始串的具名槽仍要采到(㉛ B1+B-2)', 'pub fn f(uid: &str) -> String { let g = r#"path/**/*.rs"#; format!(r#"SELECT * FROM t WHERE id = {uid}"#) }', true, true],
    ['原始串套在日志宏里仍不算站点(㉜ B1 的反向哨兵)', 'pub fn f(uid: &str) { log::warn!(format!(r#"SELECT * FROM t WHERE id = {uid}"#)) }', false, false],
    // ↓ 阶段三收尾（2026-12-05）：`INSERT OR <冲突策略> INTO` 此前整类隐形（STMT_KW 只认 `INSERT INTO`），
    //   db_merge.rs 的 `INSERT OR IGNORE INTO {table} ({col_list}) VALUES ({placeholders})` 就是被这样漏掉的。
    //   正例三条（值位必须照样红，不能因为认得了前缀就放过值）+ 一条「表名/列清单/占位符」的形状 + 一条基线对照 + 两条反向哨兵。
    ['INSERT OR IGNORE INTO 的值槽要进值档(阶段三收尾)', 'let q = format!("INSERT OR IGNORE INTO t (a) VALUES ({v})", v = uid);', true, true],
    ['INSERT OR FAIL INTO 的值槽要进值档(阶段三收尾：旧采集器下 VALUES 后的引号前没有单词边界，这条会整个漏掉)', 'let q = format!("INSERT OR FAIL INTO t (a) VALUES (\'{x}\')");', true, true],
    ['UPDATE OR 冲突策略的值槽要进值档(阶段三收尾：故意不带 WHERE，否则会被 WHERE 兜底而失去区分力)', 'let q = format!("UPDATE OR IGNORE t SET a = \'{x}\'");', true, true],
    ['INSERT OR REPLACE INTO 的值槽仍要进值档(对照组：这条靠内部的 REPLACE INTO 本来就能认，防改动把它弄丢)', 'let q = format!("INSERT OR REPLACE INTO t (a, b) VALUES (1, \'{x}\')");', true, true],
    ['INSERT OR IGNORE 的 表名/列清单/占位符 三槽只进非值档与抑制账，不进值档', 'let s = format!("INSERT OR IGNORE INTO {table} ({col_list}) VALUES ({placeholders})");', true, false, true],
    ['普通 INSERT INTO 不受影响（基线对照）', 'let q = format!("INSERT INTO t (a) VALUES (\'{v}\')", v = uid);', true, true],
    ['仅含 insert or ignore 字样的错误文案不算站点(反向哨兵)', 'let m = format!("insert or ignore failed: {e}");', false, false],
    ['日志宏里的 INSERT OR IGNORE 不算站点(反向哨兵)', 'tracing::warn!("INSERT OR IGNORE INTO {table} failed");', false, false],
  ]
  const bad = []
  for (const [name, src, wantSite, wantValue, wantSuppressed, wantExprs, ts] of cases) {
    if (typeof src !== "string") bad.push(`${name}: 夹具第二项不是字符串 ⇒ 元组错位了`)
    const got = A(src, ts)
    if (got.site !== wantSite) bad.push(`${name}: site 期望 ${wantSite} 实得 ${got.site}`)
    if ((got.value.length > 0) !== wantValue) bad.push(`${name}: 值档期望 ${wantValue} 实得 ${JSON.stringify(got.value.map(v => v.why))}`)
    if (wantSuppressed !== undefined && (got.structural.length > 0) !== wantSuppressed) {
      bad.push(`${name}: 抑制账期望 ${wantSuppressed} 实得 ${got.structural.length} 条`)
    }
    if (wantExprs && JSON.stringify(got.value.map(v => v.expr)) !== JSON.stringify(wantExprs)) {
      bad.push(`${name}: 槽身份期望 ${JSON.stringify(wantExprs)} 实得 ${JSON.stringify(got.value.map(v => v.expr))}（豁免按 slot 逐字匹配 ⇒ 尾巴有垃圾就是第二份真相）`)
    }
  }
  assert.deepEqual(bad, [], '采集器口径退化（每条都对应一次真实翻车）:\n  ' + bad.join('\n  '))

  // ── 阶段三收尾：INSERT 列清单位的归档身份──────────────────────────────────────────────
  // 上面那条「三槽只进非值档与抑制账」只管「不进值档」，管不住 col_list 是不是真的被归了档（摘掉 STRUCT_POS 的「INTO t (」一支后
  // 它会掉进 unclassified，上面照样绿，只有 G5 会红）。这里把身份直接钉死：表名槽 = ident 位，列清单槽 = clause 位，未归类为 0。
  {
    const sites = analyze('let s = format!("INSERT OR IGNORE INTO {table} ({col_list}) VALUES ({placeholders})");', true)
    const idOf = x => x.filter(v => v.nonvalue).map(v => `${v.head}::${v.kind}`).sort()
    assert.deepEqual(idOf(sites), ['col_list::clause', 'table::ident'],
      'INSERT 列清单位：表名槽必须是 ident、列清单槽必须是 clause（不认识就会掉进未归类）')
    assert.equal(sites.filter(v => v.unclassified).length, 0, 'INSERT 列清单位不许落进未归类')
    assert.deepEqual(sites.filter(v => v.structural).map(v => v.head), ['placeholders'], '占位符槽走抑制账，身份 = placeholders')
  }

  // ── 第九十六批 m2/m5：豁免的"证据之后不许重绑"窗口按**偏移**开，不按整行 ──────────
  // 评审批次 92 的 m2 给出两种同行写法（重绑拼到**证据行的行尾**、拼到**站点行的行首**），
  // 旧的按整行开闭区间各漏一种；m5 说这套牙此前只活在临时目录里、仓库没东西钉它 ⇒ 四格进 G1：
  // 纯文本函数喂内联夹具就能永久钉住，不需要复制树。NED = 证据文本，第二参 = 站点所在行（1 基）。
  const NED = 'let archived = if inc { "1" } else { "0" };'
  const win = (body, siteLine) => {
    const s = 'fn f() {\n' + body + '}\n'
    const hit = findAbove(s, siteLine, NED, 8)
    if (!hit) return 'no-evidence'
    return reboundAfter(s, hit.pos, s.indexOf('"is_archived = {archived}"'), 'archived')
  }
  const wbad = []
  if (win('  ' + NED + '\n  format!("is_archived = {archived}")\n', 3) !== 0) {
    wbad.push('基线（证据与站点之间无重绑）被误报')
  }
  if (win('  ' + NED + ' let archived = req;\n  format!("is_archived = {archived}")\n', 3) !== 2) {
    wbad.push('m2/L1「重绑拼在证据行行尾」没报 —— 按整行开窗口正是漏在这里')
  }
  if (win('  ' + NED + '\n  let archived = req; format!("is_archived = {archived}")\n', 4) !== 3) {
    wbad.push('m2/L2「重绑拼在站点行行首」没报')
  }
  if (win('  ' + NED + '\n  let archived_count = 3;\n  format!("is_archived = {archived}")\n', 4) !== 0) {
    wbad.push('反向哨兵被咬：同名**前缀**变量不是重绑，不许红')
  }
  // ── 评审批次 96 的 B-2：按扩展名分派是「可判」的，上一批记成「今天造不出判据」是错的 ──────
  // 错在前提：Rust 独有那条分支会把原始串正文写成空格 ⇒ 它改的**就是**输出文本，不是只改跳过范围。
  // 同一段文本（批 88 的 B-2 原形：带 /* 的原始串 + 其后一个 format! 站点）过 .rs 与 .ts 两个假
  // 文件名，读数必须不同 ⇒ 有人把 analyzeFile 写死成 analyze(src, true)（或新增一类扩展名忘了分派）
  // 就会在这里红。断"不同"而不是断某个具体方向：方向随实现演化，"必须不同"才是分派这件事本身。
  const DISPATCH = 'let pat = r#"{"pattern":"**/*.rs"}"#;\n  let q = format!("SELECT * FROM t WHERE id = {}", uid);'
  const dRust = analyzeFile('a.rs', DISPATCH).some(v => v.siteOnly)
  const dTs = analyzeFile('a.ts', DISPATCH).some(v => v.siteOnly)
  assert.notEqual(dRust, dTs,
    `按扩展名分派失效：同一段带原始串的文本，.rs 站点=${dRust} 与 .ts 站点=${dTs} 一样 ⇒ 有一类文件正被用错的尺子量，而 byExt 下限查不出这件事`)
  // B-1 的哨兵：「窗口开不了」必须与「查过了、没有重绑」可区分，否则静默跳过就成了新的假绿。
  if (reboundAfter(DISPATCH, 100, 40, 'uid') !== -1) {
    wbad.push('窗口反向（证据偏移在站点之后）没被区分出来：reboundAfter 该返回 -1，实得别的值')
  }
  // CRLF 的偏移必须按真实行尾推进：本批自己踩过 —— split(/\r?\n/) 把 \r 丢了，只按 +1 推偏移
  // ⇒ 第 209 行的证据被推到 208 行位置上，于是**证据行自己**被判成重绑（真仓库上假红 2 处）。
  const crlf = 'fn f() {\r\n  ' + NED + '\r\n  format!("is_archived = {archived}")\r\n}\r\n'
  const ch = findAbove(crlf, 3, NED, 8)
  if (!ch || crlf.slice(ch.pos, ch.pos + 2) !== '\r\n') {
    wbad.push('CRLF 下证据结尾偏移漂了：' + JSON.stringify(ch && crlf.slice(ch.pos, ch.pos + 8)))
  }
  assert.deepEqual(wbad, [], '豁免的重绑窗口判据退化（m2/m5）：\n  ' + wbad.join('\n  '))

})

test('G2 值档零位线：可注入形状必须为 0；豁免按 (文件, 槽, 片段) 绑定且证据仍可 grep', () => {
  const { valueSites, scanned, byExt } = scan()
  // 先问"扫描面对不对"，再问"有没有失效豁免"：root 指错时 valueSites 为空 ⇒ 旧顺序会先报
  // "不许留下已经失效的豁免行"，把人往"该删豁免"的方向带（评审批次 84 的 m8）。
  assert.ok(scanned > 300, `扫描面异常小（${scanned} 个文件）⇒ SQLTEXT_ROOT 或采集路径不对，先修这个再谈豁免`)
  // 按**扩展名**各一条下限（评审批次 88 的 m-3）：总数下限抓不到"某一类整类消失"——
  // 实测把 EXT_OK 里的 `.vue` 删掉，采集面从 398 掉到 341 而四条判据全绿（57 个 .vue、
  // 其中 23 个含 SQL 字样，就这样从前门面消失了）。数字取自本仓实测，下调必须说明为什么。
  const thin = Object.entries({ '.rs': 50, '.ts': 50, '.vue': 20 })
    .filter(([e, n]) => (byExt[e] || 0) < n).map(([e, n]) => `${e} 只扫到 ${byExt[e] || 0}，下限 ${n}`)
  assert.deepEqual(thin, [], `采集面按扩展名统计 = ${JSON.stringify(byExt)} ⇒ ` + thin.join('；'))
  const unknown = [], stale = [], zombie = []
  for (const s of valueSites) {
    const ex = EXEMPT.find(e => e.file === s.file && e.slot === s.expr && s.sql.includes(e.match))
    if (!ex) { unknown.push(`${s.file}:${s.line} | ${s.why} | 槽=${s.expr} | ${s.sql.slice(0, 70)}`); continue }
    const src = readFileSync(join(ROOT, s.file), 'utf8')
    if (!Number.isFinite(s.pos)) {
      // 窗口要按偏移开，站点没带偏移就是门禁自己的缺陷 ⇒ 大声报，不许静默当成"没有重绑"（fail-open）。
      stale.push(`${s.file}:${s.line} 的站点缺 pos（采集器缺陷）⇒ 重绑窗口开不了，别把它读成"已确认无重绑"`)
      continue
    }
    let lastNeedle = 0
    for (const nd of ex.needles) {
      const [text, within] = Array.isArray(nd) ? nd : [nd, 0]
      // within>0 ⇒ 证据必须出现在**该站点上方 within 行内**：文件级 grep 会被同文件另一处的
      // 同名行喂绿（实测 :608 的取值行改成 IPC 入参后门禁照样绿，因为 :342 还有一行一模一样的）。
      if (within > 0) {
        const hit = findAbove(src, s.line, text, within)
        if (!hit) { stale.push(`${s.file}:${s.line} 的豁免证据（站点上方 ${within} 行内）已过期: ${text}`); continue }
        lastNeedle = Math.max(lastNeedle, hit.pos)
      } else if (!src.includes(text)) {
        stale.push(`${s.file}:${s.line} 的豁免证据已过期: ${text}`)
      }
      // ⚠️ within=0 的证据**不参与**窗口（评审批次 96 的 B-1）。它只回答"这条回归测试还在不在"，
      // 位置可以在站点**下方** —— graph.rs 的 model 豁免就是这种：证据 `fn test_scope_where_…`
      // 在 891 行、站点在 210 行。批 92 给它常数 1 所以永远不污染窗口；批 96 换成真实偏移之后，
      // max 被抬到站点之下 ⇒ 窗口反向 ⇒ reboundAfter 静默返回 0，那条豁免的重绑检测整个失效
      //（评审实测：证据与站点之间插一行同名重绑，批 92 红、批 96 绿）。
    }
    if (lastNeedle) {
      const re = reboundAfter(src, lastNeedle, s.pos, ex.slot)
      if (re === -1) stale.push(`${s.file}:${s.line} 的槽 ${ex.slot} 重绑窗口开不了（证据偏移 ${lastNeedle} ≥ 站点偏移 ${s.pos}）⇒ 别把它读成"已确认无重绑"`)
      else if (re) stale.push(`${s.file}:${s.line} 的槽 ${ex.slot} 在证据之后、站点之前又被绑定（第 ${re} 行）⇒ 证据证的不再是这个值的出处；把豁免改绑到新出处，或改成绑定参数`)
    }
  }
  for (const ex of EXEMPT) {
    if (!valueSites.some(s => s.file === ex.file && s.expr === ex.slot && s.sql.includes(ex.match))) {
      zombie.push(`豁免条目已无对应站点（文件+槽+片段三元组不成立），删掉它: ${ex.file} 槽=${ex.slot} :: ${ex.match}`)
    }
  }
  // 三类失败合成一次断言（评审批次 88 的 m-1）：串行 assert 时第一条红会吃掉后面的清单，
  // 实测把某条豁免的槽名改掉 ⇒ 只报"不许留下失效豁免行"，而"值被拼进 SQL"那条最该看见的
  // 事实根本没打印 —— 与 §7.95 记过的"一次运行只该问一个问题"是同族，方向相反：这里是要
  // **一次把三张清单都倒出来**。
  const drift = [...unknown.map(u => '【未豁免的值档】' + u), ...stale.map(u => '【证据过期】' + u), ...zombie.map(u => '【僵尸豁免】' + u)]
  assert.deepEqual(drift, [], drift.length ? `值被拼进 SQL 文本这一档必须为 0（或给出可 grep 的证据对，按 (文件, 槽, 片段) 三元组豁免）：\n  ${drift.join('\n  ')}` : '')
})

// ── G4 抑制账 ────────────────────────────────────────────────────────────────
// STRUCTURAL_EXPR 是按**实参文本子串**认"这是占位符表/固定片段"的名单 ⇒ 它天然 fail-open：
// 一个叫 `placeholders` 的变量装着用户输入就能自我声明成结构（评审批次 84 的 N2，实测两个夹具
// 都绿）。文本门禁没法做数据流，那就让**每一次抑制都进账**：新增一个未登记的抑制 ⇒ 红；
// 登记过但现实里没了 ⇒ 必须删条目（账只能随现实缩短）。这样"真值档 3 处"这句话就不再
// 悄悄依赖一张没人看的名单。
// 每条形如 `文件 :: 实参首 token` = 次数。登记前先读那条实参，确认它真的是 `?`/`$n` 的表。
// ⚠️ "首 token"从第一百一十六批起是**安全**的身份：批 115 的 m-115-5 实测 `in_place ? req.user_pred : in_place`
// 与 `placeholders(n) || req.evil` 都曾靠首 token 整段过账 ⇒ 现在抑制位必须先过 `NAME_OR_CALL` 形状闸
// （一个引用，或一层调用），含顶层运算符的表达式进不了这一档。
const SUPPRESS_BASELINE = {
  'src-tauri/crates/yeli-core/src/anima/graph.rs :: placeholders': 5,
  'src-tauri/crates/yeli-core/src/anima/graph.rs :: in_place': 3,
  'src-tauri/crates/yeli-core/src/anima/repository.rs :: placeholders': 2,
  'src-tauri/crates/yeli-core/src/db_merge.rs :: placeholders': 1, // copy_table：`(1..=keep.len()).map(|i| format!("?{i}"))` 自生成的序号串，不含任何外部文本
  'src-tauri/crates/yeli-core/src/media/video.rs :: LIVE_STATUS_SQL_LIST': 2,
  'src-tauri/crates/yeli-core/src/session_loop/perception/commands.rs :: placeholders': 1,
}

test('G4 抑制账：名字白名单放过去的槽必须逐条在册（新增未登记即红，消失要收账）', () => {
  const { suppressed, scanned } = scan()
  assert.ok(scanned > 300, `扫描面异常小（${scanned}）⇒ 采集路径失效，别把"0 抑制"当安全`)
  const agg = {}
  for (const s of suppressed) {
    const k = `${s.file} :: ${s.head}`
    agg[k] = (agg[k] || 0) + 1
  }
  const drift = []
  for (const [k, n] of Object.entries(agg)) {
    if (!(k in SUPPRESS_BASELINE)) drift.push(`未登记的抑制: ${k} = ${n} ⇒ 先读那条实参，确认它真是占位符表/固定片段（不是用户数据）再登记`)
    else if (SUPPRESS_BASELINE[k] !== n) drift.push(`${k}: 登记 ${SUPPRESS_BASELINE[k]} → 现 ${n}${n < SUPPRESS_BASELINE[k] ? ' ⇒ 把账一起收小' : ''}`)
  }
  for (const k of Object.keys(SUPPRESS_BASELINE)) if (!(k in agg)) drift.push(`登记已失效（现实里再无这条抑制），删掉它: ${k}`)
  assert.deepEqual(drift, [])
})

test('G3 全集按文件计数与登记逐位吻合（新增未登记即红，修掉了要收账）', () => {
  const { perFile, scanned } = scan()
  assert.ok(scanned > 300, `扫描面异常小（${scanned}）⇒ 采集路径失效，别把"0 站点"当安全`)
  const drift = []
  for (const [f, n] of Object.entries(perFile)) {
    if (!(f in BASELINE)) drift.push(`未登记: ${f} = ${n}`)
    else if (BASELINE[f] !== n) drift.push(`${f}: 登记 ${BASELINE[f]} → 现 ${n}`)
  }
  for (const f of Object.keys(BASELINE)) if (!(f in perFile)) drift.push(`登记已失效: ${f}`)
  assert.deepEqual(drift, [])
})

// ── G5 逐槽账（第一百一十二批）─────────────────────────────────────────────
// G3 数**字面量条数**、G2 只看值档、G4 只看名单抑制位 ⇒ 一条 SQL 里"既不是值、也没进名单"的槽
// 在账上根本不存在：分类器走到最后就落出循环体，洞消失了、三门判据全绿。拆开量了一下：
// **34 处**（标识符位 19 + 此前谁也不认的 15）一直在那里，而 G3 的"43 站点 / 12 文件"一个字没说过。
// 三条断言各管一件事：
//   ① 恒等式 `槽 = 值 + 名单 + 非值 + 未归类`（逐字面量）⇒ 抓"归类了却没记账"。⚠️ 它是**代码不变量**
//      而不是仓库级判据：SLOT 与 SLOT_COUNT 匹配同一批跨度、四条路径各归档一次，所以任何语料改动都
//      不会让它红（评审 112 的 m1，比我原先写的"今天没有牙"更强），只有改坏 `evalLiteral` 会 —— 变异
//      M1 实测过。别把它记成"已经在守"，守的是 ②③。
//   ② `未归类 === 0` ⇒ 抓"采集器被新写法绕过"，也抓"插的不是裸标识符"（见下面 ③ 的 B1 修法）。
//      M6（假树塞一形 `GROUPBYX {c}`）会报出来，M9（把 STRUCT_POS 改成永真）它又消失 ⇒ 红的来源是这条规则。
//   ③ `文件 :: 裸标识符 :: 位置种类` 双向对账。身份只取"表达式第一个 token"是不够的 —— 评审 112 的
//      **B1（blocking）**：`{scope ? scope : req.user_predicate}` 首 token 仍是已在册的 `scope`，
//      实测五判据全绿而用户可控分支已进 SQL ⇒ 现在非值档**只认裸标识符**，是表达式就落进 ②。
//      位置种类进 key 是因为按 head 对账看不见"同文件两条字面量互换所插的名字"（B1a 实测），
//      带上 ident/clause 之后看得见（B1fix 实测）；**同一位置种类内的同名互换仍然看不见**（在册未覆盖）。
// ②③ 的单位是"槽"，G3 的单位是"字面量" ⇒ 同一文件 5 槽 / 4 字面量是对的，别当成漂移。
// 非值档**不判危险**（`WHERE {scope}` 和 `DROP TABLE {t}` 同桶），登记身份因此用被插的表达式名本身。
// 加 STRUCT_POS 前后**值档 3→3、名单 15→15** —— 口径是**多重集**（key 含字面量偏移；原先那句"逐条比对"
// 用的是 Set，会把 15 条折成 12 个键，评审批次 112 的 m4 已就地更正），命令见账本 §7.121/§7.123。
const NONVALUE_LEDGER = {
  'src-tauri/crates/yeli-core/src/anima/db.rs :: table :: clause': 2,
  'src-tauri/crates/yeli-core/src/anima/db.rs :: table :: ident': 1,
  'src-tauri/crates/yeli-core/src/anima/e2e.rs :: table :: ident': 1,
  'src-tauri/crates/yeli-core/src/anima/graph.rs :: NODE_COLS :: ident': 2,
  'src-tauri/crates/yeli-core/src/anima/graph.rs :: scope :: clause': 4,
  'src-tauri/crates/yeli-core/src/anima/immune.rs :: where_clause :: clause': 2,
  'src-tauri/crates/yeli-core/src/anima/repository.rs :: ACTIVE_COLS :: ident': 7,
  'src-tauri/crates/yeli-core/src/chat_history.rs :: col :: ident': 1,
  'src-tauri/crates/yeli-core/src/chat_history.rs :: table :: ident': 1, // 阶段三 Commit 1：clear_frontend_tables，表名∈FRONTEND_TABLES 常量，非用户数据
  'src-tauri/crates/yeli-core/src/chat_history/frontend_tests.rs :: table :: ident': 1, // 用例辅助 rows_in，调用点都是字面量表名
  'src-tauri/crates/yeli-core/src/chat_index.rs :: CHAT_FTS_STATE_TABLE :: ident': 2,
  'src-tauri/crates/yeli-core/src/chat_index.rs :: CHAT_HISTORY_DDL :: clause': 1,
  'src-tauri/crates/yeli-core/src/chat_index.rs :: idx :: clause': 2,
  'src-tauri/crates/yeli-core/src/db_merge.rs :: col_list :: clause': 1, // INSERT 列清单：`quote_ident` 加引号、只取旧库∩目标库的列，列名不能绑定
  'src-tauri/crates/yeli-core/src/db_merge.rs :: table :: ident': 1,    // 表名∈COPY_TABLES 模块常量，非用户数据，表名不能绑定
}

test('G5 逐槽账：每个洞都要归档（恒等式 + 未归类必须为 0 + 非值位按 (文件,标识符,位置种类) 双向对账）', () => {
  const { nonvalue, mismatch, unclassified, scanned } = scan()
  assert.ok(scanned > 300, `扫描面异常小（${scanned}）⇒ 采集路径失效，别把"0 个洞"当安全`)
  const drift = []
  for (const m of mismatch) {
    drift.push(`恒等式破了 ${m.file}:${m.line} 槽 ${m.slots} ≠ 值${m.value}+名单${m.structural}+非值${m.nonvalue}+未归类${m.unclassified}`
      + ' ⇒ 有一条分类路径没把槽记账（新增了 `continue` 却没 push）')
  }
  for (const u of unclassified) drift.push(`未归类的槽 ${u.file}:${u.line} ${u.why} ⇒ 先读它插的是什么，判进值档/名单/非值档，别直接登记`)
  const agg = {}
  for (const s of nonvalue) { const k = `${s.file} :: ${s.head} :: ${s.kind}`; agg[k] = (agg[k] || 0) + 1 }
  for (const [k, n] of Object.entries(agg)) {
    if (!(k in NONVALUE_LEDGER)) drift.push(`未登记的非值位槽: ${k} = ${n} ⇒ 读那条表达式，确认它不是用户数据再登记`)
    else if (NONVALUE_LEDGER[k] !== n) drift.push(`${k}: 登记 ${NONVALUE_LEDGER[k]} → 现 ${n}${n < NONVALUE_LEDGER[k] ? ' ⇒ 把账一起收小' : ''}`)
  }
  for (const k of Object.keys(NONVALUE_LEDGER)) if (!(k in agg)) drift.push(`登记已失效（现实里再无这条），删掉它: ${k}`)
  assert.deepEqual(drift, [], drift.length ? `槽级账目漂移：\n  ${drift.join('\n  ')}` : '')

  // 合成用例：② 必须**能**报未归类（否则"未归类 === 0"是恒真命题，与 §7.10"检查器坏了比没
  // 检查器更糟"同族 —— 这一档今天全绿是因为仓库里恰好没有陌生写法，还是因为规则已经退化成
  // 万能桶？只有喂一形名单外的槽能回答）。
  const KNOWN = 'conn.execute(&format!("SELECT n FROM t WHERE id = {uid}"))?;'
  const ODD = 'conn.execute(&format!("SELECT n FROM t GROUPBYX {c}"))?;'
  const TWO = 'conn.execute(&format!("UPDATE t SET a = 1 WHERE id = {uid} AND {clause}"))?;'
  // 评审 112 的 B1（blocking）：插在**已登记名字后面**的表达式必须落进 ②，不能再靠首 token `scope` 过账
  const TERN = 'conn.execute(&format!("SELECT n FROM t WHERE id = 1 AND {scope ? scope : req.user_pred}"))?;'
  // 评审 112 的 m2：Rust 的 `{{ }}` 是转义的花括号，不是洞 —— 数出来就是一条假红
  const ESC = 'conn.execute(&format!("SELECT n FROM t WHERE x = ?{{optimize}} AND id = {uid}"))?;'
  const of = (code) => {
    const sites = analyze(code, true)
    const only = sites.find(s => s.siteOnly)
    assert.ok(only, `夹具没被采成站点 ⇒ 采集器或夹具漂移，这条合成用例正在空转: ${code}`)
    return { ...only.n, sum: only.n.value + only.n.structural + only.n.nonvalue + only.n.unclassified, slots: only.slots }
  }
  assert.deepEqual(of(KNOWN), { value: 1, structural: 0, nonvalue: 0, unclassified: 0, sum: 1, slots: 1 })
  // 这一条就是 G5-② 的牙：名单外的形状必须落在 unclassified，**不能**被 STRUCT_POS 顺手吞掉
  assert.deepEqual(of(ODD), { value: 0, structural: 0, nonvalue: 0, unclassified: 1, sum: 1, slots: 1 })
  assert.deepEqual(of(TWO), { value: 1, structural: 0, nonvalue: 1, unclassified: 0, sum: 2, slots: 2 })
  assert.deepEqual(of(TERN), { value: 0, structural: 0, nonvalue: 0, unclassified: 1, sum: 1, slots: 1 },
    '批 112 的 B1：表达式借首 token 过非值档 ⇒ 这条夹具就是那条闸的牙（第一百一十六批起它与拼接臂共用同一条 classifyHole）')
  assert.deepEqual(of(ESC), { value: 1, structural: 0, nonvalue: 0, unclassified: 0, sum: 1, slots: 1 })
  // ① 的性质要说准（评审 112 的 m1）：它是**代码不变量** —— SLOT 与 SLOT_COUNT 同跨度、四条路径各
  // 归档一次，语料怎么改都碰不到它。所以上面五条断的是**逐桶读数**，恒等式本身只有变异能抓（M1）。
  //
  // 拼接臂（评审批次 115 的 **B-115-1，blocking**）：真实语料实测 **0 处** ⇒ 下面这些就是它全部的牙。
  // 断的是**登记身份**（head、以及未归类里点名的那段文本），不是桶的**数量** —— 原地换操作数时
  // 数量一位不动，那正是 v6 的假绿所在。
  const rowsOf = (code) => {
    const sites = analyze(code, true)
    return { site: sites.some(s => s.siteOnly), rows: sites.filter(s => !s.siteOnly)
      .map(s => s.structural ? 'S:' + s.head : s.nonvalue ? 'N:' + s.head + '/' + s.kind
        : s.unclassified ? 'U:' + s.expr : 'V:' + s.expr) }
  }
  const CAT_BARE = 'let q = "SELECT * FROM t WHERE id = 1 AND " + scope;'
  const CAT_SWAP = 'let q = "SELECT * FROM t WHERE id = 1 AND " + req.raw_sql;'
  const CAT_PAREN = 'const q = "SELECT * FROM t WHERE id = 1 AND " + (a ? b : req.evil);'
  const CAT_NEG = 'let q = "SELECT * FROM t WHERE id = 1 AND " + !flag;'
  const CAT_CONST = 'let q = "SELECT * FROM t WHERE id = 1 AND " + "x = 1";'
  const CAT_CHAIN = 'let q = "SELECT * FROM t WHERE id = 1 AND " + a + " = " + b;'
  const CAT_INNER = 'let q = "SELECT * FROM t WHERE id = 1 AND " + "x = 1" + req.evil;'
  assert.deepEqual(rowsOf(CAT_BARE), { site: true, rows: ['N:scope/clause'] }, '裸标识符操作数要按**它自己的名字**登记')
  assert.deepEqual(rowsOf(CAT_SWAP).rows, ['U:req.raw_sql'], '换操作数必须换身份（v6 在这里登记的是常量 (拼接操作数)）')
  // 抑制臂的形状闸（批 115 的 m-115-5）：真实那 15 处必须继续被抑制，含顶层运算符的必须不再被抑制
  const SUPP_TERN = 'conn.execute(&format!("SELECT n FROM t WHERE id = 1 AND {in_place ? req.user_pred : in_place}"))?;'
  const SUPP_OR = 'conn.execute(&format!("SELECT n FROM t WHERE id IN ({}) ", placeholders(n) || req.evil))?;'
  const SUPP_REAL = 'conn.execute(&format!("SELECT n FROM t WHERE id IN ({}) ", placeholders(page_ids.len())))?;'
  assert.match(rowsOf(SUPP_TERN).rows[0], /^U:in_place \? req\.user_pred/, '三元整体不许借首 token `in_place` 过抑制档')
  assert.match(rowsOf(SUPP_OR).rows[0], /^V:placeholders\(n\) \|\| /, '值位上的 `在册名 || 用户输入` 必须落进值档（G2 最严那一档）而不是抑制档')
  assert.deepEqual(rowsOf(SUPP_REAL).rows, ['S:placeholders'], '真实形状（一层调用、实参可嵌套括号）必须继续在册，否则这条闸会把 15 处全弄红')
  // 采集器口径的三条边界：常量拼接不是洞、括号操作数会被截、一条链只算一个洞位（**整条文本**进账）
  assert.deepEqual(rowsOf(CAT_CONST), { site: false, rows: [] }, '拼的是常量文本 ⇒ 没有洞；算成洞就是假红')
  assert.deepEqual(rowsOf(CAT_INNER).rows, ['U:"x = 1" + req.evil'], '常量段后面的真操作数不许漏：整条链一起进账（只跳常量段会把它整个丢掉，因为常量段过不了 SQL 门槛）')
  assert.deepEqual(rowsOf(CAT_NEG).rows, ['U:!flag'], '取反形操作数曾被正则的字符类整个漏掉（站点都不产出）')
  assert.deepEqual(rowsOf(CAT_PAREN).rows, ['U:(a ? b : req.evil'], '带括号的操作数：站点必须产出，文本截在第一个 `)` 前（口径写进 lib 的注释）')
  assert.deepEqual(rowsOf(CAT_CHAIN).rows, ['U:a + " = " + b'], '一条链 = 一个洞位、文本是整条链 ⇒ 换链上任一操作数都会改 key')
  // 评审 112 的 m3 那一形（cat 的文本里**同时**有 `${}` 洞）：两条各记各的，恒等式才不是空转。
  // ⚠️ 采集器会把它采成**两个**站点（通用趟按"文本里有洞"采一次、cat 趟按"链上有操作数"采一次），
  //    所以那个 `${x}` 被归档两次 —— 多算不是漏算（方向是红，不是绿），批 112 之前就是这样。
  const CAT_BOTH = 'let q = "SELECT * FROM t WHERE a = 1 AND b = ${x} AND c = 1 " + flag;'
  {
    const ss = analyze(CAT_BOTH, true)
    assert.equal(ss.filter(s => s.siteOnly).length, 2, '一条既带 ${} 洞又带拼接操作数的字面量 = 两个站点（口径见上）')
    assert.deepEqual(rowsOf(CAT_BOTH).rows, ['V:x', 'V:x', 'N:flag/clause'], '文本里的洞与链上的操作数各按各的位置归档')
  }
})
