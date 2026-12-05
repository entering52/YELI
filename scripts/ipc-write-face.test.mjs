// scripts/ipc-write-face.test.mjs —— 零位线：**带路径参数且会写文件的 #[tauri::command] 必须服务端校验**
//
// 这一格为什么值得一条门（用户要求③「验证所有用户输入」在本仓的唯一真候选链）：
// `anima_export` 过去把前端对话框给的字符串直接当落点用（`File::create(<path>.tmp)` → `rename` →
// 还顺手写 `<path>.care.jsonl`），命令侧零校验 ⇒ "导出到哪里"完全由外部输入决定。第一百四十四批
// 补了 `validate_export_path`，但**那十几行今天没有任何东西盯着** —— 删掉它，全仓一声不响。
// 本锚就是把那句话变成会红的检查。
//
// 口径三档（都是"缺一档就整格失真"的形状，不是看起来该有）：
// ① 参数里要有**路径类名字**（PATH_PARAM）—— 否则 `fn set_volume(level: u32)` 也进账，面大到没人看；
// ② 函数体里要真有**写盘 API**（WRITE_API）—— 否则只读命令被误判，逼出一长串豁免表；
// ③ 函数体里要有**校验的证据**（VALIDATOR）—— 按名字认，这是个**明写的 fail-open**：
//    换一个叫 `check_out_file` 的等价守卫会被判"未校验"⇒ 假红（人判一次，登记或改名），
//    而不是静默放过。方向选假红不选放过，是本项目一贯的取舍。
//
// ⚠️ `docs/` 下的归档死代码**不算产品面**（实测 2 处在 `docs/backup/`）：把它们算进来会逼人去给
//    一份归档文件补校验，而那条改动的唯一效果就是让门变绿。
//
// ⚠️ 属性必须**从行首开始被匹配**（`^[ \t]*` + `m`），且行首到属性之间允许别的属性段。那段容忍里的两个
//    分支都不是讲究（`(?:#\[(?:[^\]"\\]|\\.|"[^"\\]*(?:\\.[^"\\]*)*")*\]\s*)*`）：
//    ① 引号分支认 `]`：`#[doc = "[指南](x.md)"] #[tauri::command]` 这种**值里带 `]`** 的前缀属性，
//       若写成 `[^\]]*` 会在 `"[指南]` 处提前闭合 ⇒ 整行匹配失败 ⇒ 真命令被静默漏（第一百四十八批复现并修掉）；
//    ② 引号分支还得认**转义引号**：`#[doc = "带 \" 引号"]`（引号计数为奇数）下 `"[^"]*"` 会在 `\"` 处错配
//       ⇒ 同样静默漏 —— **那是 ① 的修法自己新开的通道**（第一百五十一批按评审 B-150-1 复现：`c96c146` 扫原文
//       看得见、`577227c` 的 `[^\]]*` 也看得见、批 148 那版看不见）⇒ 现在写成 `\\.[^"\\]*` 收尾。
//    同族形状提醒：批 134 的 `<!`、批 137 的 `<`，再到这两刀 —— **装一条止损顺手新开一条通道**已经是第四次。
//    已免疫：行注释里的字样、以及任何**不在行首**的字样。
//    ⚠️ 未免疫（在册；方向是**假红**，本仓今天有没有这种写法看账本 §7.158/§7.159 的带日期读数）：
//    块注释里独占一行或缩进续行的字样、嵌套块注释的内层、多行普通字符串与原始串 `r#"…"#` 的行首 ——
//    这些形状仍然进面，而且同族锚 `ipc-surface` 也一样进（它按"整行像不像属性行"判，分不清行首的字样
//    是在注释里还是代码里）。挡它们要先在锚里做**等长**掩码（`scripts/lib-mask.mjs` 不能用：它删字符
//    ⇒ 偏移全塌，且按自身注释不认 Rust 嵌套块注释与原始串 ⇒ 可能抹掉真代码，那是静默放过，比假红危险）。
//    另一格残留：`#[foo([1; 2])]` 这种**值里嵌套方括号**的前缀属性仍不认（Rust 属性里没这种现实写法）。
//    具体几处、哪几格形状这类**数**只出现在账本 §7.158/§7.159（带日期与复算命令），锚不许抄成第二份真相。
//    ⚠️ 未免疫（在册；方向是**假红**，本仓今天有没有这种写法看账本 §7.158/§7.159 的带日期读数）：
//    块注释里独占一行或缩进续行的字样、嵌套块注释的内层、多行普通字符串与原始串 `r#"…"#` 的行首 ——
//    这些形状仍然进面，而且同族锚 `ipc-surface` 也一样进（它按"整行像不像属性行"判，分不清行首的字样
//    是在注释里还是代码里）。挡它们要先在锚里做**等长**掩码（`scripts/lib-mask.mjs` 不能用：它删字符
//    ⇒ 偏移全塌，且按自身注释不认 Rust 嵌套块注释与原始串 ⇒ 可能抹掉真代码，那是静默放过，比假红危险）。
//    另一格残留：`#[foo([1; 2])]` 这种**值里嵌套方括号**的前缀属性仍不认（Rust 属性里没这种现实写法）。
//    具体几处、哪几格形状这类**数**只出现在账本 §7.158/§7.159（带日期与复算命令），锚不许抄成第二份真相。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { execFileSync } from 'node:child_process'

const ROOT = process.cwd()
const CMD_HEAD = /^[ \t]*(?:#!?\[(?:[^\]"\\]|\\.|"[^"\\]*(?:\\.[^"\\]*)*")*\]\s*|\/\*[\s\S]*?\*\/\s*)*#\[tauri::command\][\s\S]{0,400}?\bfn\s+([a-z0-9_]+)(?:<[^>()]*>)?\s*\(([\s\S]*?)\)\s*(?:->([^;{]*))?\{/gm
// ⚠️ `(?:<[^>()]*>)?` 那段不是装饰：`fn anima_export<R: tauri::Runtime>(` 的泛型段夹在名字与括号之间，
//    没有它 ⇒ 采集器对**真实站点** 0 命中，整把闸变成装饰品（第一百四十二批实测过这个坏法）。
const PATH_PARAM = /\b(?:path|dest|target_path|out|output|file|filename|dir)\w*\s*:\s*(?:String|PathBuf|&str|std::path::PathBuf|Option<String>)/
const WRITE_API = /\b(?:File::create|File::options|OpenOptions|fs::write|fs::rename|create_dir_all|std::fs::File::create)\b/
const VALIDATOR = /\bvalidate_[a-z0-9_]*path\b|ExportPathReject\b/

/** 例外登记表：每条必须带**能在该文件里 grep 到的证据 needle** + 够长的理由。今天为空。 */
const EXEMPTIONS = []

function collect(items) {
  const out = []
  for (const { path, text } of items) {
    if (path.startsWith('docs/') || path.includes('/docs/')) continue
    for (const m of text.matchAll(new RegExp(CMD_HEAD.source, 'gm'))) {
      const [, name, params, ret] = m
      if (!PATH_PARAM.test(params)) continue
      const open = text.indexOf('{', m.index)
      let depth = 0, end = text.length
      for (let i = open; i < text.length; i++) {
        if (text[i] === '{') depth++
        else if (text[i] === '}') { depth--; if (depth === 0) { end = i + 1; break } }
      }
      const body = text.slice(open, end)
      if (!WRITE_API.test(body)) continue
      out.push({ path, name, validated: VALIDATOR.test(body), returns: /Result\s*</.test(ret || '') })
    }
  }
  return out.sort((a, b) => `${a.path}:${a.name}`.localeCompare(`${b.path}:${b.name}`))
}

function judge(items, registry) {
  const found = collect(items)
  const problems = []
  const key = (x) => `${x.path}#${x.name}`
  for (const c of found) {
    if (c.validated) continue
    const ex = registry.find((r) => r.key === key(c))
    if (!ex) { problems.push(`未校验且未登记：${key(c)}（返回错误=${c.returns}）`); continue }
    const raw = items.find((i) => i.path === c.path)?.text ?? ''
    if (!raw.includes(ex.needle)) problems.push(`登记的证据 needle 在该文件里找不到：${ex.key}`)
    if (ex.reason.trim().length < 12) problems.push(`例外理由太短，不构成理由：${ex.key}`)
  }
  for (const r of registry) if (!found.some((c) => key(c) === r.key)) problems.push(`登记表里有已经不存在的行 ⇒ 该删：${r.key}`)
  return { problems, found: found.map(key) }
}

const realItems = execFileSync('git', ['ls-files', '-z', '*.rs'], { cwd: ROOT, encoding: 'utf8' })
  .split('\0').filter(Boolean).map((p) => ({ path: p, text: readFileSync(`${ROOT}/${p}`, 'utf8') }))
const BK = 'src-tauri/crates/yeli-core/src/anima/backup.rs'

test('W1 采集面非空哨兵：连已知真站点都看不见 ⇒ 口径坏了，别把"0 问题"当安全', () => {
  const got = collect(realItems)
  assert.ok(got.some((c) => c.name === 'anima_export'),
    '采集器在真仓里看不见 anima_export ⇒ CMD_HEAD/PATH_PARAM/WRITE_API 至少一档与代码脱节')
  assert.equal(got.length, 1,
    `候选面今天恰好 1 处，实得 ${got.length}（${got.map((c) => `${c.path}#${c.name}`).join(', ')}）`
    + ' ⇒ 面变了：逐条读原文再决定是扩面还是收面，别直接改这条上限')
})

test('W2 零位线本体：带路径参数且会写文件的命令必须服务端校验（例外逐条在册、证据可 grep）', () => {
  const { problems, found } = judge(realItems, EXEMPTIONS)
  assert.deepEqual(problems, [], `未通过的命令（面上共 ${found.length} 处）：\n${problems.join('\n')}`)
})

test('W3 牙·摘掉真守卫：把批 144 那段校验从 backup.rs 里删掉 ⇒ 必须红并点名 anima_export', () => {
  const items = realItems.map((i) => {
    if (i.path !== BK) return i
    const a = i.text.indexOf('if let Err(reject) = validate_export_path(&path)')
    const b = i.text.indexOf('let conn = state.conn.clone();')
    assert.ok(a >= 0 && b > a, '守卫定位失败：批 144 那段形状变了 ⇒ 这格失去意义，先去改它')
    return { ...i, text: i.text.slice(0, a) + i.text.slice(b) }
  })
  const { problems } = judge(items, EXEMPTIONS)
  assert.equal(problems.length, 1, `摘掉守卫后应当恰好 1 条问题，实得 ${problems.length}`)
  assert.match(problems[0], /anima_export/, `红的必须是 anima_export，实得：${problems[0]}`)
})

test('W4 牙·正确方向不能有阻力：新增一条同形但带校验的命令 ⇒ 不许红', () => {
  const items = [...realItems, { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_ok.rs',
    text: '#[tauri::command]\npub async fn dump_notes(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_notes_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }]
  const { problems, found } = judge(items, EXEMPTIONS)
  assert.deepEqual(problems, [], `带校验的新写法被判红了（等于逼人去写豁免）：\n${problems.join('\n')}`)
  assert.equal(found.length, 2, '合成站点必须真的进了面，否则这格什么都没测')
})

test('W5 牙·登记绕不开：理由够长但证据 needle 在文件里找不到 ⇒ 红', () => {
  const bad = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_bad.rs',
    text: '#[tauri::command]\npub async fn dump_notes(path: String) -> Result<(), String> {\n    std::fs::File::create(&path).unwrap();\n    Ok(())\n}\n' }
  const reg = [{ key: 'src-tauri/crates/yeli-core/src/anima/synthetic_bad.rs#dump_notes',
    reason: '这一条由调用方保证路径安全，已人工确认过', needle: '信任调用方' }]
  const { problems } = judge([...realItems, bad], reg)
  assert.equal(problems.length, 1, `假证据豁免应当恰好红一条，实得 ${problems.length}`)
  assert.match(problems[0], /needle/, `红的必须是"证据找不到"，实得：${problems[0]}`)
})

test('W6 牙·僵尸豁免要收账：登记表里留着一行现实已不存在的例外 ⇒ 红（双向对账）', () => {
  const reg = [{ key: 'src-tauri/crates/yeli-core/src/anima/gone.rs#gone', reason: '早就删掉的旧豁免，留着会误导', needle: 'x' }]
  const { problems } = judge(realItems, reg)
  assert.equal(problems.length, 1, `僵尸行应当恰好红一条，实得 ${problems.length}`)
  assert.match(problems[0], /已经不存在/, `红的必须是收账，实得：${problems[0]}`)
})

test('W7 归档不是产品面：docs/ 下的同形死代码不许进账', () => {
  const items = [...realItems, { path: 'docs/backup/anima_old.rs',
    text: '#[tauri::command]\npub async fn old_dump(path: String) -> Result<(), String> {\n    std::fs::File::create(&path).unwrap();\n    Ok(())\n}\n' }]
  const { found } = judge(items, EXEMPTIONS)
  assert.ok(!found.some((k) => k.startsWith('docs/')), `归档文件被判进了产品面：${found.filter((k) => k.startsWith('docs/')).join(', ')}`)
})

test('W8 牙·属性行的口径两侧都要有牙：行注释里的字样不许进面，同行带前缀属性的真命令不许漏', () => {
  // 这格有**两个方向**，各自"单独能红的那次改动"都在突变里量过（M-147-1/-3 与 M-148-4）：
  //   放过方向（静默漏）= 行首到属性之间不让别属性段、或容忍段不认引号里的 `]` ⇒ 真命令不进面；
  //   假红方向（多算）= 摘掉行锚退回扫原文 ⇒ 注释里那个字样被当成属性（实仓 `rpc.rs` 真就这么被算过一次）。
  const real = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_real.rs',
    text: '#[tauri::command]\npub async fn dump_notes(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_notes_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  const prefixed = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_prefixed.rs',
    text: '#[allow(dead_code)] #[tauri::command]\npub async fn dump_prefixed(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_prefixed_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  const phantomLine = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_cmt_line.rs',
    text: '// 另有 `#[tauri::command]` 不走统一入口，见评审记录。\npub async fn phantom_line(path: String) -> Result<(), String> {\n    std::fs::File::create(&path).unwrap();\n    Ok(())\n}\n' }
  const phantomBlock = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_cmt_block.rs',
    // ⚠️ 这一格钉的是"字样与 `/*` **同行**"那一型（它确实不进面）。块注释里**独占一行/缩进续行**的字样
    //    仍会进面，那是头注里明写的在册形状 —— 别把这格读成"块注释已整体免疫"（第一百四十八批评审抓到过这句）。
    text: '/* 迁移说明：#[tauri::command]\n   下面这个函数不是命令。 */\npub async fn phantom_block(path: String) -> Result<(), String> {\n    std::fs::File::create(&path).unwrap();\n    Ok(())\n}\n' }
  // 第一百四十八批补的牙：前缀属性的**值里带 `]`**（`#[doc = "[指南](x.md)"]` 这种 markdown 链接是 Rust 文档里
  // 最常见的写法之一）。容忍段若写成 `[^\]]*`，它在 `"[指南]` 处提前闭合 ⇒ 整行匹配失败 ⇒ 一条带路径参数
  // 又会写文件的**真命令**不进面 = 静默漏；这一格就是把那条通道钉回能红（突变：把引号分支退回 `[^\]]*`）。
  const quotedBracket = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_docbracket.rs',
    text: '#[doc = "[指南](wiki/x.md)"] #[tauri::command]\npub async fn dump_docbracket(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_docbracket_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  // 第一百五十一批补的牙（评审 b150r 的 B-150-1）：值里带**转义引号**且引号总数为奇数时，
  // `"[^"]*"` 会在 `\"` 处错配 ⇒ 整行不匹配 ⇒ 真命令**静默漏**。实测三版：`c96c146`（扫原文）看得见、
  // `577227c`（`[^\]]*`）看得见、**批 148 那版看不见** ⇒ 那是"修法"自己新开的通道；现在容忍段认转义。
  const escapedQuote = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_escquote.rs',
    text: '#[doc = "带 \\" 引号的值"] #[tauri::command]\npub async fn dump_escquote(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_escquote_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  // 第一百五十二批补的三格（评审 b150r 的 M-150-3，三版采集器对照实测：**现版看不见、扫原文那版看得见**
  // ⇒ 都是**少算**方向的静默漏，比假红贵）：① 属性段之间夹块注释；② 行首块注释后跟真属性；
  // ③ 同行内属性 `#![…]` 前缀（它在文件/模块首是合法的）。逗号那格 `#[foo([1; 2])]` 仍是唯一残留（在册）。
  const attrWithBlockComment = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_midcomment.rs',
    text: '#[allow(dead_code)] /* 说明 */ #[tauri::command]\npub async fn dump_midcomment(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_midcomment_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  const leadingBlockComment = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_leadcomment.rs',
    text: '/* 迁移说明：这条命令只允许 settings 窗调用 */ #[tauri::command]\npub async fn dump_leadcomment(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_leadcomment_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  const innerAttrSameLine = { path: 'src-tauri/crates/yeli-core/src/anima/synthetic_innerattr.rs',
    text: '#![allow(dead_code)] #[tauri::command]\npub async fn dump_innerattr(path: String) -> Result<(), ExportPathReject> {\n    let t = validate_innerattr_path(&path)?;\n    std::fs::File::create(t)?;\n    Ok(())\n}\nenum ExportPathReject { Bad }\n' }
  const { problems, found } = judge([...realItems, real, prefixed, quotedBracket, escapedQuote, attrWithBlockComment, leadingBlockComment, innerAttrSameLine, phantomLine, phantomBlock], EXEMPTIONS)
  assert.deepEqual(problems, [], `注释里的字样被判成了未校验命令（假红），或某条真属性站被判成未校验：\n${problems.join('\n')}`)
  // 两侧各钉一条断言（按实得改写过这句：多算红在**第一条** problems，少算红在**第二条**成员表，不是同一条）：
  // 幻影进面 ⇒ problems 非空；真命令没进面 ⇒ 成员表少一项。
  assert.deepEqual([...found].sort(), [
    `${BK}#anima_export`,
    'src-tauri/crates/yeli-core/src/anima/synthetic_docbracket.rs#dump_docbracket',
    'src-tauri/crates/yeli-core/src/anima/synthetic_escquote.rs#dump_escquote',
    'src-tauri/crates/yeli-core/src/anima/synthetic_innerattr.rs#dump_innerattr',
    'src-tauri/crates/yeli-core/src/anima/synthetic_leadcomment.rs#dump_leadcomment',
    'src-tauri/crates/yeli-core/src/anima/synthetic_midcomment.rs#dump_midcomment',
    'src-tauri/crates/yeli-core/src/anima/synthetic_prefixed.rs#dump_prefixed',
    'src-tauri/crates/yeli-core/src/anima/synthetic_real.rs#dump_notes',
  ].sort(), `面必须恰好是"真站点 + 六条真属性站（同行前缀属性 / 值里带方括号 / 值里带转义引号 / 属性间夹块注释 / 行首块注释 / 同行内属性）"，实得：${found.join(', ')}`)
})
