// `scripts/lib-mask.mjs` 的表征测试（characterization test）。
// 目的不是夸新功能，而是**把行为钉成一张表**：下面每条断言都写"它现在怎么表现"，
// 包括三条已知盲区（不认嵌套块注释、不认 Rust 原始串、不保留偏移）。
// 为什么要单独钉：`scripts/` 里另有 7 份互不等价掩码实现（第一百零九批测出 8 个等价类），
// 以后谁想把别的锚迁过来，必须先过这张表 —— 迁不过去就说明那道锚的牙依赖自己那版输出，
// 那是要写清楚的差异，不是顺手统一掉的理由。
import test from 'node:test'
import assert from 'node:assert/strict'
import { skipString, stripComments } from './lib-mask.mjs'

test('M0 skipString 走完一个字符串字面量（含转义；批 265 从两把锚收进来）', () => {
  const src = 'x = "a\\"b//c" + 1'
  const end = skipString(src, 4) // 4 = 开引号下标
  assert.equal(src.slice(4, end), '"a\\"b//c"', '转义引号没被当成结束符')
  assert.equal(skipString('"unterminated', 0), 13, '未闭合字符串必须走到末尾而不是抛错')
})

test('M1 该删的删、该留的留（正例各一枚）', () => {
  assert.equal(stripComments('let a = 1 // 尾注释\nlet b = 2').replace(/\s+/g, ' ').trim(), 'let a = 1\nlet b = 2'.replace(/\s+/g, ' ').trim())
  assert.ok(!stripComments('/* 块注释 */ let x = 1').includes('块注释'), '块注释没被删')
  assert.ok(stripComments('/* 块注释 */ let x = 1').includes('let x = 1'), '块注释后面的代码被一起吞了')
  assert.ok(stripComments('let s = "// 这不是注释"').includes('// 这不是注释'), '字符串里的 // 被当注释删了')
  assert.ok(stripComments('let t = `a /* 也不是 */ b`').includes('/* 也不是 */'), '模板串里的块注释被当注释删了')
  assert.ok(stripComments("let c = '/* 单引号里也不是 */'").includes('/* 单引号里也不是 */'), '单引号串被误处理')
})

test('M2 转义不会让引号状态跑偏（跑偏的方向是"后续整片被吞"）', () => {
  const src = 'let a = "he said \\"hi\\" ok"; let b = 2 // tail'
  const out = stripComments(src)
  assert.ok(out.includes('let b = 2'), `闭合引号被转义吃掉 ⇒ 后面的代码被当字符串吞了：${out}`)
  assert.ok(!out.includes('tail'), '转义后的行注释没被删')
})

test('M3 三条已知盲区要显式钉住（不是"没测到"，是"知道、且知道错往哪边错"）', () => {
  // 盲区一：块注释不认嵌套 ⇒ 注释尾部的文字**漏进代码**。方向是"把注释当代码"，
  // 会让按形状认针的判据采到本不该采的东西（假阳性），不会让真缺陷变隐形。
  const nested = '/* outer /* inner */ tail1 */ let real = 1'
  assert.equal(stripComments(nested), ' tail1 */ let real = 1',
    '嵌套块注释的行为变了：现在是第一个 */ 就结束 ⇒ 注释尾巴落进代码')
  // 盲区二：不认 Rust 原始串 r#"…"# ⇒ 串里的引号把状态机带偏，**后半段代码被整片吞掉**。
  // 方向与盲区一相反（少看代码 = 判据可能隐形），所以这一条更要钉住：消费者都是 .ts/.vue，
  // 目前仓库里没有 r#"…"# 出现在它们读的文件里；要拿去吃 .rs 必须先修这条。
  const raw = 'let s = r#"{"u":"http://x /* not"}"#; let after = 2'
  assert.equal(stripComments(raw), 'let s = r#"{"u":"http:\n',
    'Rust 原始串的处理变了：现在整段后续代码被吞 ⇒ 迁 .rs 消费者之前必须先解掉这条')
  // 盲区三：删除式掩码 ⇒ 不保留长度与偏移。想按偏移定位的判据要用等长掩码（另一份实现）。
  const offsets = 'let a = 1\n/* 三行\n注释\n*/\nlet b = 2'
  assert.ok(stripComments(offsets).length < offsets.length,
    '它不再走删除式 ⇒ 按偏移定位的消费者会整体错位，必须同步改它们')
})
