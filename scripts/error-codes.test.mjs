// scripts/error-codes.test.mjs
// 跨端契约锚第 5 把：**错误码与对外文案**（评审 §7.42，批次 35）。
// 为什么这一族值得单独一把：`ErrorPayload{code,message,retryable}` 是仓库里唯一一条
// "后端决定用户看见什么文字"的通道，而它今天有 **3 份手抄**：
//   ① Rust `config_unavailable()` 的 message 字面量（`src-tauri/src/rpc.rs:372`）
//   ② 前端 `CONFIG_UNAVAILABLE_MSG`（`src/api/rpc.ts:11`）——注释自己写着"与 ①保持一致"
//   ③ vitest 夹具里的 message（`tests/unit/api/rpc.test.ts:13`）——它喂的是**假 payload**
// 三份抄本 + 一个"文案子串兜底"（`isConfigDegradedError` 在 code 丢失时按「配置存储不可用」识别），
// 却没有一条门禁核其中任何一处：改了 Rust 文案，vitest 照绿（夹具是假的）、锚照绿（没人比过），
// 于是"降级横幅说的是谎"与"兜底分支变成死分支"都会静默发生。
//
// 判据与采集都在本文件（不与其他锚共享 ⇒ 不存在跨锚 import 的问题）。
// ⚠️ 下面这些 `g` 正则**只经 matchAll 使用**：matchAll 内部复制正则、不写回 lastIndex，
//    所以跨文件复用安全；若改成 `exec` 循环，就必须每个文件重建一份（见 §7.35 那条老账）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { feSources, relOf, rustSources, stripComments } from './config-contract.mjs'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const readRel = (rel) => readFileSync(`${ROOT}/${rel}`, 'utf8')

/** `#[cfg(test)]` 之后的字面量是测试自己写的断言，不是"后端会发出的码" */
const prod = (src) => {
  const i = src.indexOf('#[cfg(test)]')
  return i < 0 ? src : src.slice(0, i)
}
const at = (s, i) => s.slice(0, i).split('\n').length

// (code, message, retryable) 三元组 ⇒ 这条形状就是 `to_payload` 的 match 臂，别的元组匹配不进来
const RE_TO_PAYLOAD = /=>\s*\(\s*"([A-Z][A-Z0-9_]{2,})"\s*,\s*"[^"]*"(?:\s*\.\s*(?:into|to_string)\(\))?\s*,\s*(?:true|false)\s*\)/g
// 手搓 payload：限定 `ErrorPayload {` 之后 240 字符内的 `code:` —— 裸 `code:` 在别处也是常见字段名
const RE_LITERAL = /ErrorPayload\s*\{[\s\S]{0,240}?\bcode:\s*"([A-Z][A-Z0-9_]{2,})"/g
const RE_CMP = /([A-Za-z_$][\w$.]*)\s*(?:===|==|!==)\s*['"]([A-Z][A-Z0-9_]{2,})['"]/g
const RE_CASE = /case\s+['"]([A-Z][A-Z0-9_]{2,})['"]/g
const RE_DEF = /(?:const|let)\s+([A-Za-z_$][\w$]*(?:[Cc]ode|CODE))\s*=\s*['"]([A-Z][A-Z0-9_]{2,})['"]/g

/** Rust 侧生产代码能发出的码 → 发射点（form@file:line） */
function rustEmittedCodes() {
  const out = new Map()
  const put = (code, where) => {
    if (!out.has(code)) out.set(code, [])
    const hit = out.get(code)
    if (hit.length < 6 && !hit.includes(where)) hit.push(where)
  }
  for (const { src: raw, f } of rustSources()) {
    const s = prod(stripComments(raw))
    for (const m of s.matchAll(RE_TO_PAYLOAD)) put(m[1], `to_payload@${relOf(f)}:${at(s, m.index)}`)
    for (const m of s.matchAll(RE_LITERAL)) put(m[1], `literal@${relOf(f)}:${at(s, m.index)}`)
  }
  return out
}

/** 前端**按码名分支**的站点：直接比较、`switch case`，或 `const *_CODE = 'X'` 再拿去比较（一跳） */
function frontendCodeBranches() {
  const out = new Map()
  const site = (code, where) => {
    if (!out.has(code)) out.set(code, [])
    if (!out.get(code).includes(where)) out.get(code).push(where)
  }
  for (const { src: raw, f } of feSources()) {
    const s = stripComments(raw, true)
    for (const m of s.matchAll(RE_CMP)) if (/code/i.test(m[1])) site(m[2], `${relOf(f)}:${at(s, m.index)}`)
    for (const m of s.matchAll(RE_CASE)) site(m[1], `${relOf(f)}:${at(s, m.index)}`)
    for (const m of s.matchAll(RE_DEF)) {
      // 定义了常量却没有任何 code 比较用到它 ⇒ 那个码漂了没人响，正是本锚要抓的形态
      const used = new RegExp(`[Cc]ode\\s*(?:===|==|!==|\\.includes\\()\\s*${m[1]}\\b|\\b${m[1]}\\s*(?:===|==|!==)`).test(s)
      site(m[2], `${relOf(f)}:${at(s, m.index)}${used ? '' : '（未被使用）'}`)
    }
  }
  return out
}

const RUST_CODES = rustEmittedCodes()
const FE_BRANCHES = frontendCodeBranches()

/**
 * 每个 Rust 码在**前端**的去向都要登记（判据与 C3 的 NO_RUST_DEFAULT 同形：未登记即红、失效必须删）。
 * "只显示 message、不按键名分支"是合法归宿——但那必须是**核对过**的结论，而不是"锚没管到"。
 */
const DISPOSITION = {
  CONFIG_UNAVAILABLE: '降级专用码：`src/api/rpc.ts` 按名识别 → 一次性降级横幅 + 类型安全降级值（写类 rethrow）',
  CONFIG_ERROR: '普通失败：故意**不**被前端按名识别（rpc.ts:14-17 写明"不得据此降级"，否则文件名门禁会被显示成 ConfigManager 初始化失败并吞掉真因）',
  LLM_ERROR: '唯一 retryable=true 的码；前端不分支，只显示 message',
  DB_ERROR: '前端不分支，只显示 message',
  IO_ERROR: '前端不分支，只显示 message',
  INTERNAL_ERROR: '前端不分支，只显示 message（Serde 与 Internal 两个变体共用它，是有意收敛）',
  FORBIDDEN: 'ACL 拒绝（`acl.rs:18` 手搓、不走 to_payload）；前端不分支，只显示 message',
  AUTH_ERROR: '凭据探测失败（`rpc.rs:2029`）：故意与降级码分开，Rust 侧另有断言',
  INVALID_MEDIA_GROUP: '媒体分组名非法（`rpc.rs:360` 手搓）；前端不分支，只显示 message',
  ANIMA_ERROR: '记忆命令失败；前端不分支，只显示 message',
  ANIMA_EXPORT_ERROR: '记忆导出失败；前端不分支，只显示 message',
  PERCEPTION_ERROR: '感知命令失败；前端不分支，只显示 message',
}

test('夹具：两侧采集的形状各有正例，测试段/同名字段/注释都不得进账', () => {
  const rs = [
    'impl AppError {',
    '  pub fn to_payload(&self) -> ErrorPayload {',
    '    let (code, message, retryable) = match self {',
    '      AppError::Db(_) => ("DB_ERROR", "数据读写异常".into(), false),',
    '      AppError::Llm(_) => ("LLM_ERROR", "AI 服务响应异常", true),',
    '    }',
    '    ErrorPayload { code: code.into(), message, retryable }',
    '  }',
    '}',
    'fn forbidden() -> ErrorPayload { ErrorPayload { code: "FORBIDDEN".into(), message: "没权限".into(), retryable: false } }',
    'struct Resp { code: String }',
    'fn noise() { let r = Resp { code: "NOT_A_CODE".into() }; }',
    '#[cfg(test)] mod tests { fn t() { assert_eq!(p.code, "ONLY_IN_TEST"); } }',
  ].join('\n')
  const s = prod(stripComments(rs))
  const set = new Set()
  for (const m of s.matchAll(RE_TO_PAYLOAD)) set.add(m[1])
  for (const m of s.matchAll(RE_LITERAL)) set.add(m[1])
  assert.deepEqual([...set].sort(), ['DB_ERROR', 'FORBIDDEN', 'LLM_ERROR'],
    'to_payload 臂（带不带 `.into()` 都要认）与手搓 payload 都算；**结构体字段** `code:`（不是 ErrorPayload）与 `#[cfg(test)]` 段都不算——测试里的字面量是断言不是发射点')

  const ts = [
    "const DEGRADED_CODE = 'CONFIG_UNAVAILABLE'",
    "if (e.code === DEGRADED_CODE) return true",
    "if (err.code === 'AUTH_ERROR') x()",
    "switch (k) { case 'RATE_LIMITED': break }",
    "const HTTP_FIELD = 'API_ERROR' // 名字里没 code ⇒ 不该被当成错误码常量",
    "if (res.channelId === 'QQ') y()",
    "// if (e.code === 'IN_COMMENT') 不算",
  ].join('\n')
  const t = stripComments(ts, true)
  const cmp = [...t.matchAll(RE_CMP)].filter((m) => /code/i.test(m[1])).map((m) => m[2])
  const cas = [...t.matchAll(RE_CASE)].map((m) => m[1])
  const defs = [...t.matchAll(RE_DEF)].map((m) => `${m[1]}=${m[2]}`)
  assert.deepEqual(cmp, ['AUTH_ERROR'], '只有左侧名字含 code 的比较才算；`res.channelId ===` 不是错误码分支')
  assert.deepEqual(cas, ['RATE_LIMITED'], 'switch case 算')
  assert.deepEqual(defs, ['DEGRADED_CODE=CONFIG_UNAVAILABLE'], '只认名字里带 code 的常量定义，注释里的那条不得进账')
  assert.equal(new RegExp(`[Cc]ode\\s*(?:===|==|!==|\\.includes\\()\\s*${'DEGRADED_CODE'}\\b`).test(t), true, '一跳引用要能被 used 判据认出来')
})

test('E1 降级文案的三处手抄必须逐字一致，且兜底短语真是它的子串', () => {
  const rust = prod(stripComments(readRel('src-tauri/src/rpc/mod.rs')))
  const m = /fn config_unavailable\(\)[\s\S]{0,700}?message:\s*"([^"]+)"/.exec(rust)
  assert.ok(m, '没解析出 `config_unavailable()` 的 message 字面量 ⇒ Rust 侧写法变了，这条锚要吃新形状')
  const rustMsg = m[1]
  const api = stripComments(readRel('src/api/rpc.ts'), true)
  const tsMsg = /CONFIG_UNAVAILABLE_MSG\s*=\s*'([^']+)'/.exec(api.replace(/\n\s*/g, ' '))
  assert.ok(tsMsg, '前端 `CONFIG_UNAVAILABLE_MSG` 的写法变了 ⇒ 判不了，别让它静默逃过对账')
  const spec = stripComments(readRel('tests/unit/api/rpc.test.ts'), true)
  const fixture = /code:\s*'CONFIG_UNAVAILABLE',\s*message:\s*'([^']+)'/.exec(spec.replace(/\n\s*/g, ' '))
  assert.ok(fixture, 'vitest 夹具里没有这份文案 ⇒ 那条"假 payload"测试换了写法，夹具与真实码的对账要重新接')
  assert.equal(tsMsg[1], rustMsg, '横幅文案与后端发出的 message 已经不同 ⇒ 用户看到的不是后端说的那句话')
  assert.equal(fixture[1], rustMsg, '测试夹具抄的文案与真实后端不一致 ⇒ 这条测试测的是一个不存在的响应')
  const fallbacks = [...api.matchAll(/includes\(\s*'([^']{4,})'\s*\)/g)].map((x) => x[1]).filter((x) => !/[A-Z]{3,}/.test(x))
  assert.deepEqual(fallbacks.length >= 1, true, `一条文案兜底短语都没采到（实测 1：配置存储不可用）⇒ isConfigDegradedError 的形状变了`)
  for (const f of fallbacks) assert.ok(rustMsg.includes(f), `code 丢失时的文案兜底短语「${f}」不是后端 message 的子串 ⇒ 这条兜底分支永远不会命中`)
})

test('E2 降级专用码与通用 CONFIG_ERROR 不得合并（两端各守一半）', () => {
  assert.ok(RUST_CODES.has('CONFIG_UNAVAILABLE'), '降级码不在 Rust 发射集合里 ⇒ 前端在认一个后端发不出的码')
  assert.ok(RUST_CODES.has('CONFIG_ERROR'), '通用配置错误码不在集合里 ⇒ to_payload 的 Config 臂换了写法')
  const err = prod(stripComments(readRel('src-tauri/crates/yeli-core/src/error.rs')))
  const arm = /AppError::Config\(_\)\s*=>\s*\(\s*"([A-Z_]+)"/.exec(err)
  assert.equal(arm?.[1], 'CONFIG_ERROR', 'AppError::Config 映射到的码变了 ⇒「勿再合并」这条语义被破坏（rpc.rs:341 与 src/api/rpc.ts:14 两处注释都在说这件事）')
  const api = stripComments(readRel('src/api/rpc.ts'), true)
  assert.ok(!/CONFIG_ERROR/.test(api), '前端降级模块里出现了 CONFIG_ERROR ⇒ 通用失败会被当成降级态，真实原因被吞')
  assert.ok((FE_BRANCHES.get('CONFIG_UNAVAILABLE') ?? []).length >= 1, '没有任何前端站点按 CONFIG_UNAVAILABLE 分支 ⇒ 降级识别整条链断了')
})

test('E3 前端按码名分支的码，后端必须真能发出', () => {
  const orphans = []
  for (const [code, sites] of [...FE_BRANCHES].sort())
    if (!RUST_CODES.has(code)) orphans.push(`${code} 被前端按名字分支（${sites.join(', ')}），但 Rust 生产代码里没有发射点 ⇒ 这条分支永远不会进`)
  assert.deepEqual(orphans, [], '前端在按一个后端发不出的错误码分支（死分支）')
  assert.equal(FE_BRANCHES.size, 1, `前端按码名分支的码有 ${FE_BRANCHES.size} 个（实测恰 1：CONFIG_UNAVAILABLE）⇒ 数量变了就要重新核对"每个名字分支都有发射点"这条判据是否还成立`)
  const dead = [...FE_BRANCHES.entries()].filter(([, s]) => s.some((x) => x.includes('未被使用')))
  assert.deepEqual(dead.map(([c]) => c), [], '常量定义了码却没有任何 code 比较用到它 ⇒ 码名漂了不会有人发现')
})

test('E4 后端每个可发出的码都要登记前端去向（新增未登记即红、失效必须删）', () => {
  const unregistered = [...RUST_CODES.keys()].filter((c) => !DISPOSITION[c])
  assert.deepEqual(unregistered, [], 'Rust 能发出但没登记前端处置方式的码 ⇒ 要么补登记（写清谁消费），要么说明它不该存在')
  const stale = Object.keys(DISPOSITION).filter((c) => !RUST_CODES.has(c))
  assert.deepEqual(stale, [], '登记表里有指向不存在的码的条目 ⇒ 该删，别让表烂成随便加的口子')
  assert.ok(RUST_CODES.size >= 10, `只读到 ${RUST_CODES.size} 个码（实测 12）⇒ 采集退化`)
})
