// scripts/anchor-registration.test.mjs
// 「文件名即注册」这条隐性契约的两把闸（任务 #37）。
//
// 为什么要独立成一份：`npm run test:db` = `node --test "scripts/*.test.mjs"` 是**自动 glob** ⇒
// 新锚丢进 `scripts/` 就生效，不需要登记（好事）。反面是同一枚硬币：
//   · 一份 `.test.mjs` 如果一条测试都没注册，它会被加载、跑完、**一声不响** —— 比"没有锚"更坏，
//     因为目录里看着有闸；
//   · 一个工具如果**其实**注册了测试却被登记成"非锚"，那条判据永远不会在任何门禁里跑。
// 这两格今天都没有机器判据（`gate-inventory` 的 G2 只管"文件有没有被登记"，不管"登记成锚的东西
// 里面有没有东西"）。本锚补的就是这两格。
//
// 为什么不在 gate-inventory 里加：加完 G9 那份就到 **808 行**，破 `file-size` 的 800 未登记上限
// （当场红，且那条 assert 的文案就是"新文件破了上限必须当场拆，别进基线"）⇒ 按第一百一十五批
// 搬 `lib-ci-shell.mjs` 的同一个办法拆出来，而不是往登记表里塞一个超标文件。
//
// 口径与 `gate-inventory` 的 G2 **刻意不同源**：G2 用 `NON_ANCHOR` 那张表，本锚直接列目录。
// 理由是反向那一格要问的是"scripts/ 里所有不是锚的东西都不许有注册形状"——用表就把"没登记的文件"
// 排除在问题之外了，而那恰恰是 G2 已经管的事；两把闸各问各的，不互相掩盖。
// 规则：R2（不新增依赖）、R12（不 panic）
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const SCRIPTS = join(ROOT, 'scripts')

/** 静态"测试注册调用"尺子 = **行级 + 要求实参以引号开头**（裁判 = `node --test` 自己，逐锚对表见下）。
 *  两个条件各挡一类误读：
 *  ① 行级（跳过 `//`、`*`、`/*` 开头的行）挡行注释与 JSDoc 里的散文 —— 真仓 `db-concurrency:129`
 *    就有一句"若 worker 线程也调用 test()，会注册一个永不运行的测试"，不挡它就是一条假注册。
 *  ② 要求 `(` 后面紧跟引号挡**字符串/模板里的形状**：登记为非锚的 `extract-api-inventory.mjs` 里那句
 *    `${it.sig.replace(` 不带这个要求时会被读成一条注册 ⇒ A1 的反向那格（"工具必须 0 条"）当场诬红。
 *  ③ 校准：`node node_modules/b183anchor/pick.mjs` 把三种候选尺子的**逐锚读数与 `node --test` 的运行时读数**
 *    并排对表 —— 本尺子（不掩码）在 44 份锚上**逐锚差分 0 格**，唯一一格是本锚自己（12/2，见下面的自指）。
 *  ⚠️ **刻意不接掩码器**，这不是偷懒，是三份现成品都被量过更差：
 *    · `lib-mask.stripComments` 是**删字符**式（实测 gate-inventory 原文 739 行 → 掩码后 **691 行**）⇒
 *      配行级规则会把行号对错位置，实测把 gate-inventory 的 **10 条真注册读成 9 条**（少算 = 诬红方向）；
 *    · `config-contract.stripComments` 保行数，但实测把**本锚自己两条真注册读成一条**（同样是诬红）；
 *    · `lib-test-scope.maskNonCode` 保长度却把块注释里的换行也换成空格 ⇒ 行号照样塌。
 *    ⇒ 仓里**没有**"既保位又不动字符串"的 JS 掩码件，所以这条尺子选择不掩码，代价记在下面那条。
 *  ⚠️ 在册盲区两条，方向相反，都要看清：
 *    · **过算（= 假绿方向）**：跨行块注释（开头斜星 … 收尾星斜）中间那行 `test('a', …` 会被读成一条注册。
 *      今天全仓 0 处这种写法；A2 有一格把它**表征**下来（期望 1，不是 0）。
 *    · **少算（= 诬红方向）**：跨行写的注册（`test(` 换行再给标题）读 0。今天也 0 处（证据 = 44 份逐锚差分 0）。
 *    出现任一种的那天，要改的是尺子（配一份真正保位又不吃字符串的掩码件），不是把判据改松。
 *  ⚠️ 一次已被证伪的归因（写下来防下次重犯）：我第一版把 rpc-wire 的 17 处 `test(` 读成 **0**，当时写下的是
 *  "`lib-mask` 的掩码器把整份锚抹没了"。**那是错的** —— 现测：原文 17 → `stripComments` 后 **8**（正好等于
 *  运行时的 8）→ 再被**我自己多加的那刀**"把整段模板串抹白"归零。⇒ 罪名不在掩码器，在"尺子上叠了一刀
 *  没验过的后处理"，而我差点据此把一条**可用**的共用件写进"别用"（那是会把下一批引向错误方向的假话）。
 *  ⚠️ 自指（本锚的已知限度）：A2 的夹具文本本身就长在会被采集的位置上 ⇒ 本锚静态 **12** > 运行时 **2**。
 *    方向 = 多算 = 假绿方向 ⇒ "空锚"那格对**本文件**没有牙、对其他 44 份有牙。拆成关键词拼接可消掉自指，
 *    代价是十四行不可读的夹具 ⇒ 选了可读，并把这条写在这里而不是藏起来。 */
export function jsTestRegistrations (src) {
  let n = 0
  for (const line of src.split('\n')) {
    const t = line.trim()
    if (!t || t.startsWith('//') || t.startsWith('*') || t.startsWith('/*')) continue
    if (/(?:^|[^\w.])(?:test|it)(?:\.\w+)*(?:\([^()]*\))?\s*\(\s*['"`]/.test(line)) n++
  }
  return n
}

test('A1 每份被 test:db 通配吃到的锚都必须真的注册至少一条测试；scripts/ 里不是锚的东西必须一条都没有', () => {
  const all = readdirSync(SCRIPTS)
  const anchors = all.filter((f) => f.endsWith('.test.mjs'))
  assert.ok(anchors.length >= 40, `只看到 ${anchors.length} 份锚 ⇒ 采集面塌了，"全都有测试"这句会是空面上的恒真`)
  const empty = anchors.filter((f) => jsTestRegistrations(readFileSync(join(SCRIPTS, f), 'utf8')) === 0)
  assert.deepEqual(empty, [],
    '这些锚一条测试都没注册 ⇒ `node --test "scripts/*.test.mjs"` 会加载它们却一条都不跑，'
    + '而"文件名即注册"这条契约让人以为那一格有闸（比"没有锚"更坏：它看着像有）')
  const tools = all.filter((f) => /\.(?:mjs|cjs|js)$/.test(f) && !f.endsWith('.test.mjs'))
  assert.ok(tools.length >= 8, `只看到 ${tools.length} 份非锚 JS ⇒ 目录读法坏了，反向那格会在空面上恒真`)
  const smuggling = tools.filter((f) => jsTestRegistrations(readFileSync(join(SCRIPTS, f), 'utf8')) > 0)
  assert.deepEqual(smuggling, [],
    '不是锚的文件里出现注册调用 ⇒ 它其实是一条判据，却永远不会被任何门禁跑（要么改名成 .test.mjs 进面，'
    + '要么把断言删掉；留在中间就是"写了但从不执行"）')
})

test('A2 注册采集器的十四形形状逐格对账（期望值来自本尺子自己，不是对着正则猜的）', () => {
  const cells = [
    ["test('a', () => {})", 1, '标准形'],
    ["if (isMainThread) test('a', async () => {})", 1, '注册挂在语句后面（真仓 db-concurrency 就是这一形）'],
    ["describe('x', () => {\n  test('a', () => {})\n})", 1, 'describe 自己不算一条测试，里面的 test 才算'],
    ["test.each([1, 2])('a', () => {})", 1, '带修饰与前置实参组'],
    ['it(`模板标题`, () => {})', 1, '标题用反引号'],
    ["  it('a', () => {})", 1, '缩进里的注册'],
    ["// test('a', () => {})", 0, '行注释里的注册不算'],
    ['  // 若 worker 线程也调用 test()，会注册一个永不运行的测试', 0, '注释里的散文（真仓 db-concurrency:129 原句）'],
    ['const ok = /x/.test(str)', 0, '`RegExp.test` 不是注册'],
    ["assert.equal(re.test('s'), true)", 0, '同上，带引号也不许算'],
    ["out.push(`| ${it.kind} | ${it.sig.replace(/\\|/g, 'x')} |`)", 0, '模板串里的 `${it.x.replace(` —— 不要求引号时这条会误判（真非锚脚本的形状）'],
    ["const s = '见 test( 那一节'", 0, '字符串里的 `test(` 后面不是引号 ⇒ 不算'],
    ["/* 块注释里的例子\n   test('a', () => {})\n   收尾 */", 1, '跨行块注释中间那一行 —— **已知过算**（假绿方向；三份现成掩码件都被量过更差，所以不接掩码器，见上面尺子那段）'],
    ["test(\n  '跨行写的标题',\n  () => {}\n)", 0, '跨行注册：读不到 = **在册盲区**（方向 = 诬红），今天全仓 0 处'],
  ]
  assert.deepEqual(cells.map(([src, , label]) => `${jsTestRegistrations(src)} ${label}`),
    cells.map(([, want, label]) => `${want} ${label}`),
    '注册采集器的形状变了 ⇒ 逐格见上面 diff（1 那几格塌了 = 锚会被判成空 = 诬红；0 那几格翻了 = 注释与字符串里的形状被当判据）')
})
