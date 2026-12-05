// 注释/字符串掩码的**规范实现**。第一百零九批的等价类测量（18 个输入 × 10 份实现）显示：
// `scripts/` 里那 10 份"掏空注释"并不是十份副本，而是 **8 个互不相同的行为**
// （只有 `checkpoint-session-source` 与 `checkpoint-window-constant` 这两份逐字节相同）。
// 所以这里先收编**唯一那一对真正重复的实现**，其余的要么行为不同、要么牙依赖它自己那版输出，
// 必须一次迁一份、每迁一份重跑那道锚自己的牙（不许盲合）。
// 函数体是从 `checkpoint-session-source.test.mjs:33-65` 逐字节搬过来的，一位未改。
//
// ⚠️ 这份实现**刻意保留**的已知边界（都在 lib-mask.test.mjs 里当断言钉住，不是没测到）：
//   · 块注释不认嵌套（`/* outer /* inner */` 会在第一个 `*/` 就结束）
//   · 不认 Rust 原始串 `r#"…"#` ⇒ 串里的 `//` 会被当注释
//   · 掩码后**不保留长度与偏移**（注释整段删掉）⇒ 想按偏移定位的判据别用它，
//     那需要 `no-hardcoded-secrets` 里 `maskNonCode` 那种等长掩码
export function stripComments(src) {
  let out = ''
  let quote = null
  for (let i = 0; i < src.length; i++) {
    const ch = src[i]
    if (quote) {
      out += ch
      if (ch === '\\') {
        out += src[i + 1] ?? ''
        i++
      } else if (ch === quote) quote = null
      continue
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      quote = ch
      out += ch
      continue
    }
    if (ch === '/' && src[i + 1] === '/') {
      while (i < src.length && src[i] !== '\n') i++
      out += '\n'
      continue
    }
    if (ch === '/' && src[i + 1] === '*') {
      i += 2
      while (i < src.length && !(src[i] === '*' && src[i + 1] === '/')) i++
      i++
      continue
    }
    out += ch
  }
  return out
}

/** 从下标 i（指向引号字符）跳到配对引号**之后**；反斜杠转义按两字符吞。
 *  原先 `event-payload.test.mjs:314-326` 与 `rpc-wire.test.mjs:169-181` 各有一份逐字节相同的副本
 *  ⇒ 收进本文件（同一族「字符串/注释扫描」的共用件），调用点一律 import 用。
 *  与 `stripComments` 不同：它不处理注释，只负责走完一个字符串字面量。 */
export function skipString(src, i) {
  const q = src[i]
  i++
  while (i < src.length) {
    if (src[i] === '\\') {
      i += 2
      continue
    }
    if (src[i] === q) return i + 1
    i++
  }
  return i
}
