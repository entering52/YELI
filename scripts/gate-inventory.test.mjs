// scripts/gate-inventory.test.mjs
// 「谁来检查检查器」——评审 §7.43，批次 36。
// 前六批一直在给"两端靠运气对齐的契约"加锚，但**门禁自身**今天没有锚：
//   · `npm run test:db` = `node --test "scripts/*.test.mjs"` 是自动 glob ⇒ 新锚放进来就生效（好事），
//     可反面是"文件名即注册"这条隐性契约没人守：往 scripts/ 丢一个非锚的 `.test.mjs`，CI 就当测试跑；
//     反过来把某个工具改名成不带 `.test.mjs`，它就从门禁里**静默消失**。
//   · ci.yml 里那 9 条 `run:`（其中 7 条是本仓库声称的门禁，wiki/12 记过）少一步、或顺序变了都没有
//     任何东西会响：codegen 晚于 build ⇒ 全新 clone 没有 bindings/，vue-tsc 直接 67 个 TS2307 恒红；
//     codegen 晚于 test:db ⇒ bindings-contract 那把锚看不到产出闭包。
//   · 锚用 `t.skip()` 静默跳过 = 该锚在 CI 里一条都没判，但总数照样绿。
// 这些都属于"检查器坏了比没检查器更糟"，所以判据都取**静态可证**的形状，不依赖运行时输出。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { stripComments } from './config-contract.mjs'

const ROOT = fileURLToPath(new URL('../', import.meta.url)).replace(/\/+$/, '')
const SCRIPTS = join(ROOT, 'scripts')
const anchors = readdirSync(SCRIPTS).filter((f) => f.endsWith('.test.mjs')).sort()

/** 仓库里所有前端测试文件（跳过依赖与产物目录），用于 G4 判"新测试放错位置就永远不跑" */
function walkTestTs(dir, acc = [], depth = 0) {
  if (depth > 6 || acc.length > 400) return acc
  for (const name of readdirSync(join(ROOT, dir))) {
    if (['node_modules', '.git', 'target', 'dist', '.claude', '.vite', 'vitest-temp'].includes(name)) continue
    const rel = dir === '.' ? name : `${dir}/${name}`
    const st = statSync(join(ROOT, rel))
    if (st.isDirectory()) walkTestTs(rel, acc, depth + 1)
    else if (/\.((test)|(spec))\.ts$/.test(name)) acc.push(rel)
  }
  return acc
}

/** 块标量头的**唯一一份**语法（评审 b166r 的 M-166-3/M-166-4）：
 *  · 两种指示子顺序都合法（YAML 1.2.2 [162] + Example 8.1）⇒ `|-2` 与 `|2-`、`|+2` 与 `|2+`；
 *  · 缩进指示子的字符集是 `x31-x39`（[163]）⇒ **`0` 不合法**（原先 `\d` 多认 `|0`/`|-0` = 承认不存在的形状）；
 *  · 两个指示子各自都可省略 ⇒ 四个分支是 `c-…`(chomping+缩进)、`…c`、`…`、`c`（本批自错：第一版只写了
 *    前两个，于是 `working-directory: |-` 这种**只有 chomping** 的合法头部读不到值 ⇒ 两格既有夹具当场红）。
 *  · 头部后可以跟行尾注释。
 *  ⚠️ 为什么必须共享：原先 `run:` 头写 `[|>][-+]?\d*`（只认"先 chomping 后数字"），而 wd 头认两种顺序
 *  ⇒ 一条 `run: |2-` 的 cargo 门禁在采集器里**整块不可见**（实测 cargoSeen=0 而锚全绿）。两把尺子反向不等价
 *  就是"共享了提取函数却没共享读的那一层"的同一族病。
 *  ⚠️ 声明位置必须在 `runSteps` 之前：`const` 有 TDZ，而模块顶层就调用了采集器（本批自错：先把它放在
 *  runCommandsWithLines 上方 ⇒ `ReferenceError: Cannot access 'BLOCK_HEAD_SRC' before initialization`）。 */
const BLOCK_HEAD_SRC = '[|>](?:[-+][1-9]|[1-9][-+]|[1-9]|[-+])?(?:[ \\t]+#.*)?'
const BLOCK_HEADER_RE = new RegExp('^' + BLOCK_HEAD_SRC + '$')

// 两把尺子（shell 分段/掩码 + gitignore 语义模型）在 ./lib-ci-shell.mjs —— 搬出去是为了给这张夹具表留 CAP 余量
import { shellSegments, executedNeedles, npmScriptsCalled, gitConsumed, gitIgnoreVerdict } from './lib-ci-shell.mjs'

const CI = readFileSync(join(ROOT, '.github/workflows/ci.yml'), 'utf8')
const PKG = JSON.parse(readFileSync(join(ROOT, 'package.json'), 'utf8'))
const VITE = readFileSync(join(ROOT, 'vite.config.ts'), 'utf8')
// ⚠️ 第一百六十一批（返工 b160r 的同族格子）：这里原来是本文件里**第三条** `run:` 正则
//   （`/^\s*run:\s*(.+)$/gm`）⇒ 块标量与 `- run:` 列表项两种形状 G1 都看不见，而那两种写法下
//   REQUIRED 会被判成"缺失"（方向是假红，不是静默）。同一条尺子只留一份实现 ⇒ 直接吃 collectRunCommands。
const runSteps = collectRunCommands(CI)

/** scripts/ 里**不是锚**的文件：必须有出处。新增不带 `.test.mjs` 的脚本 ⇒ 未登记即红。 */
const NON_ANCHOR = {
  'config-contract.mjs': '两侧配置键采集器（§7.37）：被两把锚 import，故意不带 .test.mjs 以免被 node --test 当锚跑',
  'lib-mask.mjs': '注释/字符串掩码的规范实现（第一百十批，从两份逐字节相同的副本合成一份）：`stripComments` 被 ts-hygiene 等调用方 import，`skipString` 被 event-payload / rpc-wire 两把锚 import（批 265 从两份逐字相同的副本收进来）；行为由同名锚 lib-mask.test.mjs 钉住（含三条已知盲区与 skipString 的表征断言）',
  'lib-walk.mjs': '目录遍历的唯一一份实现（减法重构：合并 ipc-surface / rpc-wire / window-labels 三份逐字节相同的 walk）。行为由这三把锚的采集数下限断言钉住（读不到文件那几条会当场红），不另起同名锚。',
  'lib-sql-scan.mjs': 'SQL 文本采集器（第一百一十四批从 sql-text 锚里整块搬出：注释掩码 → 字面量 → 逐槽分类 → 全仓扫描）。锚那一半只剩登记表与 G1–G5，因为判据加到 818 行会破 `file-size` 的 800 上限。行为由 sql-text.test.mjs 那五条判据钉住（含 G1 采集器自检），所以不再另起同名锚；被 measure-comment-residue.mjs 一并 import。⚠️ 它的 stripComments 与 lib-mask.mjs **不是同一个等价类**（批 110 实测：本份额外认 Rust 原始串与生命周期撇号），别"顺手合并"。',
  'lib-test-scope.mjs': '「这一段 Rust 只进测试构建」的共用判别器（maskNonCode 等长掩码 + testScopeRanges + cfgTestOnModDecl/isTestOnlyFile 这条父声明链，第一百九十批整块搬入）。第一百一十七批从 no-hardcoded-secrets 锚里整块搬出：http-auth-surface 的 H3 要问同一个问题（"包住**这一个** bind 的是哪个 #[cfg(test)]"），而自己写一份括号扫描器当场重踩了生命周期撇号那一坑（泛型参数里的撇号被当字符串开头 ⇒ stream.rs 测试块里的 bind 被判成生产代码）。⚠️ 同一条尺子只留一份实现（评审批 115/116 的 B-116-6/7 与批 116 的病名同源）；行为由 no-hardcoded-secrets 的 N1–N5 与 http-auth-surface 的 H3 共同钉住，与 lib-mask.mjs / lib-sql-scan.mjs 是不同等价类，别合并。',
  'lib-ci-shell.mjs': 'CI/shell 与 .gitignore 两把尺子的规范实现（#15 从本锚整块搬出）：锚正文要留夹具表 ⇒ 共用件外置；行为由本锚 G1/G8 的 SHELL/CALL/IG 三张表钉住，**搬动不许改期望值**\n',
  'gitignore-referee.mjs': '.gitignore 语义的**裁判**（评审 b170r 的 B-170-2：那句"若干形/分歧 N/假绿 M"原先只能由仓外脚本复算 ⇒ 语料与裁判落仓）。一次性审计报告用、不是锚：它要在 `os.tmpdir()` 里 `git init` 一个 scratch 仓真跑 `git add -A`，而本锚整体是**只读文件系统**的（这是 G6b/G7 能在无 .git 的副本树里变异自证的前提）⇒ 不能挂进 `node --test`。IG 表的期望值来源就是它。',
  'import-walk.mjs': '前端 import 图采集工具（被 import 的模块，非锚）',
  'ensure-bindings-stub.cjs': '`npm run build` 第一步的 bindings 兜底（只补缺失、不覆盖已存在）',
  'css-conflict-probe.mjs': 'CSS 冲突探针（一次性审计报告用，⚠️ 未挂任何门禁）',
  'extract-api-inventory.mjs': '生成 docs/api-inventory.md 的采集脚本（人工跑）',
  'calibrate-care-weights.mjs': '关怀权重标定脚本（人工跑；同名 .test.mjs 才是锚）',
  'im-verify-qq.mjs': 'QQ 渠道手工验证书写脚本（要真凭据，不进 CI）',
  'im-verify-wechat.mjs': '微信渠道手工验证书写脚本（要真凭据，不进 CI）',
  'yeli-win-test.ps1': 'PowerShell 辅助脚本（不是 JS，node --test 不会吃）',
  'measure-comment-residue.mjs': '「注释文本没被抹白」的复算脚本（评审批次 92 的 m4：自记账的数字要能被别人重算）；无断言、人工跑，读数打 stderr',
  'e2e-cdp': '真机 E2E 工具目录（CDP 驱动 WebView2：截图/点击/console 采集）。**不能进 CI**：需要真实 GUI 会话、要 `tauri dev` 起的编译产物、02 场景会真实调用 LLM 计费、05 会起 powershell 子进程 ⇒ 人工跑。目录内 run-all.mjs 是入口，行为由 scenarios/ 下的场景自证，故不另起同名锚。',
  'delegation-sdk': '四个编程 Agent 的项目本地 SDK NDJSON 桥接与 runner；bridge.mjs 是 Rust 每任务启动的真实入口，startup-smoke.mjs 只在人工验证初始化/清理时运行（需要本机 CLI 登录态），故不挂自动锚。',
  'prepare-delegation-runtime.mjs': 'Tauri `beforeBuildCommand` 的打包步骤：把 SDK 锁文件、桥接、runner 与当前平台 Node/原生依赖装入 `resources/delegation-runtime`；生成物被 .gitignore 排除，不适合作为独立测试锚。',
}

/** 允许出现 `skip()` 的锚：必须同时写明"同文件里哪条断言会在同一条件下红"，否则就是静默失效。 */
const SKIP_GUARDED = [
  { file: 'bindings-contract.test.mjs', guard: 'bindings/ 必须存在（否则本锚等于没在看）', why: '缺 src-tauri/bindings/ 时两条 BFS 判据先 skip，但同文件那条守卫测试 assert.fail ⇒ 整套照红，skip 只是避免级联噪声' },
  { file: 'instructions-size.test.mjs', guard: '规则目录必须存在、按域分份且每份尺寸在口径内', why: 'docs/rules/ 尚未建立时"索引双向不悬空"无从判定 ⇒ 走 skip；该条件下「语言特定规则目录必须存在且有内容」以 assert.fail 真红，skip 不是静默失效' },
]

test('G1 ci.yml 引用的每条 npm script 都必须存在，且 7 步门禁一步不少、codegen 早于 test:db', () => {
  // ⚠️ 评审 b167r 的 M-167-5：这里原先是**第二条**取名尺（`/npm run ([\w:.-]+)/g` 直接吃整份 ci.yml 文本）。
  // G8 那侧按 M-166-1 放宽成认 `npm -s run build` / `npm run "build"` 之后，这一侧没跟着改 ⇒
  // 副本树把步骤写成 `run: npm -s run build` 实测"新增红=G1、G8 绿"：同一条失效在整套门禁里仍然会诬红，
  // 而 §7.176 的在册清单没登记。同一条尺子只留一份实现（本仓 B-160-1 的规矩）。
  const called = npmScriptsCalled(runSteps)
  const missing = called.filter((s) => !PKG.scripts[s])
  assert.deepEqual([...new Set(missing)], [], 'CI 里 npm run 了 package.json 不存在的脚本')
  const NPM_REQUIRED = ['codegen', 'build', 'test:db']
  const OTHER_REQUIRED = ['npx vitest run', 'cargo test -p yeli-core', 'cargo test -p yeli --lib', 'cargo check --all-targets', 'cargo clippy']
  const absent = [...NPM_REQUIRED.filter((n) => !called.includes(n)).map((n) => `npm run ${n}`),
    ...OTHER_REQUIRED.filter((r) => !runSteps.some((s) => s === r || s.startsWith(r)))]
  assert.deepEqual(absent, [], 'CI 缺了声称的门禁步骤 ⇒ 那一类测试从此不在任何自动化里跑（wiki/12 记过"1799 个 Rust 测试从未被跑"就是这么来的）'
    + '⚠️ npm 那一半按**脚本名**点名（不再用 startsWith）：`npm run build:prod` 曾以"字符串前缀匹配"满足 `npm run build` ⇒ 评审 b165r 的失效通道②')
  const idx = (n) => runSteps.findIndex((s) => npmScriptsCalled([s]).includes(n))
  assert.ok(idx('codegen') < idx('build'), 'codegen 必须早于 build：全新 clone 没有 src-tauri/bindings/（被 gitignore），stub 只补 7 个而 src/ 引用 63 个 @bindings 类型 ⇒ build 第一步的 vue-tsc 会报一批 TS2307（当时实测 67）⇒ CI 恒红')
  assert.ok(idx('codegen') < idx('test:db'), 'codegen 必须早于 test:db：bindings-contract 锚要看得到产出闭包')
})

test('G2 scripts/ 里每个文件要么是锚（被 test:db 通配吃到），要么登记为工具并写明为什么', () => {
  const others = readdirSync(SCRIPTS).filter((f) => !f.endsWith('.test.mjs')).sort()
  const unregistered = others.filter((f) => !NON_ANCHOR[f])
  assert.deepEqual(unregistered, [], 'scripts/ 里出现未登记的非锚文件 ⇒ "文件名即注册"这条隐性契约被破坏：带 .test.mjs 会被 CI 当锚跑，不带就可能永远不跑；要么改名成锚，要么进登记表写清去向')
  const stale = Object.keys(NON_ANCHOR).filter((f) => !existsSync(join(SCRIPTS, f)))
  assert.deepEqual(stale, [], '登记表里有已经不存在的文件 ⇒ 该删，别让表烂成随便加的口子')
  // 下限取"实测 30（第四十三批）减一"：删一条锚就该红，而"实测"这个数本来就会随批次漂 ——
  // 第三十六批写下 27 之后加了 window-position / feature-gate 两条都没回来同步，就是这种漂移。
  assert.ok(anchors.length >= 29, `锚只有 ${anchors.length} 个（实测 30，含本锚）⇒ 采集或文件名规则变了，或有锚被删`)
  assert.equal(PKG.scripts['test:db'], 'node --test "scripts/*.test.mjs"', '`test:db` 的通配形状是"新锚无需登记"的前提 ⇒ 改了就要连带改本锚')
})

test('G3 锚里的 skip() 必须有同文件的红守卫配对（否则 CI 里它一条都没判）', () => {
  // 扫**剥掉注释后**的代码：本文件头注里就写着 `t.skip()`，用原文扫会把自己扫成违规（实测红过一次，
  // 与 §7.10"注释喂绿判据"同族，只是这次方向反过来）。采集器默认剥注释是 §7.14 那条的落地。
  const SKIP_NEEDLE = '.sk' + 'ip('
  const skipping = anchors.filter((f) => stripComments(readFileSync(join(SCRIPTS, f), 'utf8'), true).includes(SKIP_NEEDLE))
  // ★ 评审 b170r 的 M-170-4：上面那句"红过一次"**不是设计属性，是位置巧合** —— 评审把我第一版的坏正则注回
  //   本文件 :51 重跑 ⇒ G3 不红（EXIT=0、tests 10），而 stripComments 确实断了（它埋的 CANARY 留在剥完的文本里）。
  //   ⇒ 这条失效方向从此有**设计性**的牙：下面那行注释里的哨兵串只该活在注释里；谁把本文件的注释剥离弄坏
  //     （最常见来源：某个正则里有**奇数个引号**，见 lib-ci-shell.mjs 里 `\x22|\x27` 那处绕过），它就留在剥完的文本里 ⇒ 当场红。
  // MASK-CANARY-9q3 这一行只该被 stripComments 看到，不该出现在剥完的文本里
  const CANARY = 'MASK-CANARY-9q' + '3' // 拼起来写 ⇒ 这条断言自己的代码行不会把哨兵留在剥完的文本里（否则恒红）
  const ownStripped = stripComments(readFileSync(join(SCRIPTS, 'gate-inventory.test.mjs'), 'utf8'), true)
  assert.ok(!ownStripped.includes(CANARY), '注释剥完的文本里还剩哨兵 ⇒ 本文件的注释剥离断了 ⇒ 所有"存在性判据"正在把注释当代码读（评审 b170r 的 M-170-4）')
  const unguarded = skipping.filter((f) => !SKIP_GUARDED.some((g) => g.file === f))
  assert.deepEqual(unguarded, [], '出现没有守卫的 skip ⇒ 该锚在条件不满足时静默不算，总数照样绿（"检查器坏了比没检查器更糟"）')
  const problems = []
  for (const g of SKIP_GUARDED) {
    if (!skipping.includes(g.file)) { problems.push(`${g.file} 登记写着有 skip，实测已没有 ⇒ 该删登记`); continue }
    const src = readFileSync(join(SCRIPTS, g.file), 'utf8')
    const gi = src.indexOf(g.guard)
    if (gi < 0) { problems.push(`${g.file} 找不到登记的守卫测试「${g.guard}」⇒ 守卫被改名或删了，skip 就没人兜底了`); continue }
    if (!/assert\.fail|throw/.test(src.slice(gi, gi + 700))) problems.push(`${g.file} 的守卫测试里没有 assert.fail/throw ⇒ 它不会红，skip 等于静默放行`)
  }
  assert.deepEqual(problems, [], 'skip 与红守卫的配对关系不成立')
})

test('G4 vitest 的采集面必须真的覆盖全部前端测试文件，且不把 node:test 锚当自己的用例', () => {
  const files = walkTestTs('.').sort()
  const misplaced = files.filter((f) => !f.startsWith('src/') && !f.startsWith('tests/'))
  assert.deepEqual(misplaced, [], 'src/ 与 tests/ 之外存在 *.test.ts ⇒ vitest 的 include 收不到（或被 exclude 掉），这个文件永远不会跑')
  assert.ok(/exclude:\s*\[[\s\S]{0,600}'scripts\/\*\*'/.test(VITE.replace(/"/g, "'")), 'vite.config.ts 不再排除 scripts/** ⇒ node:test 锚会被 vitest 再跑一遍（同名用例出现两次，计数与失败点都开始说谎，同 §7.37 那条）')
  assert.ok(files.length >= 90, `只扫到 ${files.length} 个前端测试文件（实测 97）⇒ 遍历被深度/黑名单截断了，这条判据正在空转`)
})

test('G5 CI 注释声称"必须 ≥22.18"的那条能力（node:sqlite），仓库里必须真的在用', () => {
  const v = /node-version:\s*'(\d+)(?:\.(\d+))?/.exec(CI)
  assert.ok(v, '解析不到 CI 的 node-version ⇒ 注释与配置换了写法')
  const major = Number(v[1]), minor = Number(v[2] ?? 0)
  assert.ok(major > 22 || (major === 22 && minor >= 18), `CI 的 node-version 是 ${v[1]}.${v[2] ?? 0}，低于 22.18 ⇒ 下面那条能力不存在`)
  const srcs = anchors.map((f) => readFileSync(join(SCRIPTS, f), 'utf8'))
  const usesSqlite = anchors.filter((_, i) => /node:sqlite/.test(srcs[i]))
  // 阶段三 Commit 3（2026-12-05）：原第二半断言「至少一把锚 import .ts 源码（依赖类型擦除）」随前端旧库合并实现
  // （src/core/dbMerge.ts 及其 6 把引用锚）退役而失去依据，已移除；CI 注释同步改写。这里不为让它变绿而硬造一个 import .ts 的锚。
  assert.ok(usesSqlite.length >= 1, `没有锚用 node:sqlite ⇒ CI 注释里仅剩的那条依据也过时了（实测 ${usesSqlite.length}）——该改 CI 注释、考虑放宽 node-version 下限`)
})

/** 第一百三十七批（任务 #34 的剩余半条）：第一百三十五批只修了 CI 那一行，**那一行本身没有判据**
 *  —— 把 `fetch-depth: 0` 删掉，今天没有任何检查会响。这一条把它变成会响的。
 *  形状：凡判据代码（node 锚 **与** vitest 用例）在剥掉注释后引用 `HEAD~1` / `HEAD^`（= 拿父提交做对照），
 *  那么**跑门禁的那份 workflow 里每一个 checkout 步骤**都必须 `fetch-depth: 0`。
 *  ⚠️ 三处刻意的设计（每一处都是离线自证逼出来的，不是先想好再写注释）：
 *  ① 采集要**两侧都扫**：`scripts/*.test.mjs` 与 `tests/**` 的 vitest 用例。只扫前者会漏掉
 *    `tests/unit/errorSinkRatchet.test.ts`（它就拿 `HEAD~1` 做对照，且 CI 经 `npx vitest run` 跑它）
 *    ⇒ 那等于给"以后往 vitest 里加父提交棘轮"留一条无声的路。
 *  ② 用 `stripComments`：判据串不许由自己的注释喂绿，也不许被 `# fetch-depth: 0` 这种注释行喂绿。
 *  ③ 非空哨兵 + 语义断言：没有一份判据依赖父提交 ⇒ 这条判据在空集合上恒真 = 它在睡觉 ⇒ 直接红；
 *    而 `fetch-depth: 1` 虽然"写了字段"仍然要红（要的是全历史这个语义，不是那个键的存在）。 */
const PARENT_REF_RE = /HEAD~\d|HEAD\^/
const WORKFLOW_DIR = '.github/workflows'
/** 判据代码 = node 锚 + vitest 用例（两侧都要扫，见上面 ①）。
 *  ⚠️ 一律返回**正斜杠**相对路径：Windows 上 `join('scripts', f)` 给 `scripts\x.mjs`，
 *    于是任何按 `startsWith('scripts/')` 的分侧判断都会假失败（自证第一次就是这么挂的）。 */
function judgeFiles() {
  const out = []
  for (const f of readdirSync(SCRIPTS)) if (f.endsWith('.test.mjs')) out.push(`scripts/${f}`)
  const walk = (rel) => {
    for (const e of readdirSync(join(ROOT, ...rel.split('/')), { withFileTypes: true })) {
      const r = `${rel}/${e.name}`
      if (e.isDirectory()) walk(r)
      else if (/\.(test|spec)\.(ts|tsx|js|mjs)$/.test(e.name)) out.push(r)
    }
  }
  if (existsSync(join(ROOT, 'tests'))) walk('tests')
  return out.sort()
}
const parentDependentJudges = () => judgeFiles().filter((rel) => {
  let raw
  try { raw = readFileSync(join(ROOT, rel), 'utf8') } catch { return false }
  return PARENT_REF_RE.test(stripComments(raw, true))
})
/** 一份 workflow 里**所有** checkout 步骤的 fetch-depth：null = 没写，空数组 = 根本没有 checkout */
function checkoutDepths(text) {
  const blocks = text.split(/\n\s*-\s+(?=(?:name:|uses:|run:))/)
  return blocks.filter((b) => /uses:\s*[^#\n]*\bcheckout\b/i.test(b)).map((b) => {
    const dep = [...b.matchAll(/^\s*fetch-depth:\s*'?([0-9]+)'?\s*$/gm)].pop()
    return dep ? Number(dep[1]) : null
  })
}
/** 哪些 workflow 会跑 node 门禁（只看 `run:` 里出现 test:db / vitest / node --test 的） */
// 第一百五十七批（返工 b151r B-153-1）：采集抽成**纯函数**，这样四种 `run:` 形状有夹具可喂
// （原来只能拿真树验，夹具用完就删 ⇒ 三种形状的静默漏没人钉）。
// `run:` 有**两种**写法 —— 同行与**块标量**（`run: |` / `run: >`，命令在下面按缩进排）；
// 且两种都可以出现在**列表项**里（`- run: …`，GitHub Actions 的 steps 惯用形状），
// 块标量头还可以带行尾注释（`run: | # gate`）。
// ⚠️ 行首的 `- ` 前缀必须一并收：漏了它 ⇒ 判成"这份 workflow 不跑门禁" ⇒ 它缺 fetch-depth
// 也不报 —— 方向是**静默漏**（少算），比假红贵。
// 块内按**缩进**收行，遇到同级或更浅的缩进即结束（`if [ x ]` 之类本身也会被收进来，
// 那没关系 —— 门禁关键词匹配即可）。在册（第一百五十八批按评审 b152r 的 M-152-2 纠正了原说法）：
// 列表项形状下缩进基准取的是 `run` 之前整段前缀长度，而同项兄弟键缩进**恒等于**它 ⇒ 内层 `<= ind`
// 必 break，**兄弟键进不来**；真正会多收的是**块标量内容里再现一行 `run:`**（块分支推一次 + 同行
// 分支又抓一次 ⇒ gates 多算，方向是假红，今天 0 实例）。
// ⚠️ 评审 b161r 的 M-161-3：这里原来与 runCommandsWithLines 各有一份**循环**（三条正则字面量逐字相同、
//   今天行为等价，但"复制而非共享"正是 B-160-1 的病名）⇒ 现在只留一份实现，本函数是它的投影。
// ⚠️ **在册盲区**（评审 b163r 的 M-163-3，方向是**静默漏**）：**flow 风格**的步骤
//   `- { run: cargo fmt --all }` 本采集器整条看不见（实测：往 ci.yml 加这一步 ⇒ cargoSeen 不变、
//   G7 exit=0），而它没有 working-directory ⇒ 真 CI 里 exit 101 = 一条死门禁。
//   为什么不顺手加"宽口径数 `cargo` 与 cargoSeen 对账"这条哨兵：本仓 ci.yml 里**含 `cargo` 的行 12 行**
//   只有 **4 行**是真 cargo 命令（其余在注释、`~/.cargo/registry` 与缓存 key 里 —— 口径：
//   `grep -c cargo .github/workflows/ci.yml` 对比"run 行且子命令在白名单"的计数）⇒ 对账要先剥注释与
//   非 run 行，那条尺子的正确性又依赖另一把尺子，收益不成比例。处置 = 谁要用 flow 风格写步骤，
//   先把采集器扩到那一形（并补 G7b 格子），别靠这条注释兜。
function collectRunCommands(text) {
  return runCommandsWithLines(text).map((r) => r.cmd)
}

/** 唯一一份 `run:` 采集实现（第一百六十三批起）：带行号 ⇒ G7 能把命令关联回它所在的步骤。
 *  collectRunCommands / gateWorkflows / G7 全部是这份的投影，不再各写一条正则。 */
function runCommandsWithLines(text) {
  const out = []
  const ls = text.split(/\r?\n/)
  for (let q = 0; q < ls.length; q++) {
    const blk = new RegExp('^([ \\t]*(?:-[ \\t]*)?)run:\\s*' + BLOCK_HEAD_SRC + '[ \\t]*$').exec(ls[q])
    if (blk) {
      const ind = blk[1].length
      for (let z = q + 1; z < ls.length; z++) {
        if (ls[z].trim() === '') continue
        if (ls[z].match(/^\s*/)[0].length <= ind) break
        out.push({ line: z, cmd: ls[z].trim(), runLine: q })
      }
      continue
    }
    const one = /^([ \t]*(?:-[ \t]*)?)run:\s*(\S.*)$/.exec(ls[q])
    if (one) out.push({ line: q, cmd: one[2], runLine: q })
  }
  return out
}

/** 一条 run 所属**步骤**的区间：GitHub Actions 里 `working-directory` 可以写在 `run:` 之前**或之后**
 *  （评审 b160r 的 M-160-1a：旧实现只从 run 行往前看 12 行 ⇒ 写在后面的被判成"没有 wd"，方向是**假红**）。
 *  ⚠️ 步骤边界取列表项 `- ` 的缩进，不是 run 的缩进：`- run: x` 这种自项形状里两者差 2。 */
function stepWindow(lines, runLine) {
  const dashAt = (ln) => {
    const m = /^[ \t]*-(?:[ \t]|$)/.exec(ln)
    return m ? m[0].search(/-/gi) : null
  }
  const selfItem = dashAt(lines[runLine]) !== null
  const itemIndent = selfItem ? dashAt(lines[runLine]) : null
  let start = runLine, startIndent = itemIndent
  if (!selfItem) {
    const runIndent = lines[runLine].match(/^\s*/)[0].length
    start = 0
    startIndent = 0
    for (let z = runLine - 1; z >= 0; z--) {
      const d = dashAt(lines[z])
      if (d !== null && d < runIndent) { start = z; startIndent = d; break }
    }
  }
  let end = lines.length
  for (let z = runLine + 1; z < lines.length; z++) {
    const d = dashAt(lines[z])
    if (d !== null && startIndent !== null && d <= startIndent) { end = z; break }
  }
  // keyIndent = 本步骤**键列** = run 行自己那段前缀（`[ \t]*(?:-[ \t]*)?`）的长度。
  // ⚠️ 评审 b163r 的 M-163-1：原先写死 `itemIndent + 2`（假定 dash 后恰好一个空格）⇒ 合法 YAML 的
  //   `-  run:`（dash 后两个空格）把兄弟键列算短一格，四条真步骤被判"没有 working-directory" =
  //   **本批新引入的假红**（同一突变喂 ba9ed0e 是 exit=0）。取匹配前缀的长度后：单空格写法结果
  //   与逐字相同（18 格期望值不动），`-  run:` 与 `-\trun:` 也各自对齐到 run 的起始列。
  const keyIndent = lines[runLine].match(/^[ \t]*(?:-[ \t]*)?/)[0].length
  return { start, end, itemIndent: startIndent, keyIndent }
}

/** 把 `working-directory:` 的右半边解析成**真值**（评审 b163r 的 M-163-2：行尾注释与块标量原先被
 *  整段当路径 ⇒ `src-tauri # pinned by batch 160` 判成"底下没有 Cargo.toml"= 假红；`|-` 判成值是
 *  `|-`）。三条 YAML 口径：引号内的 `#` 属于值；plain scalar 里 **` #`（前面须有空白）**起是行尾注释；
 *  `|`/`>` 是块标量头，真值在下面**缩进更深**的行里，且**必须恰好一行**。头部按 YAML 1.2.2 [162]
 *  认两种指示子顺序（`|-2` 与 `|2-` 都合法）**并且可以跟行尾注释**（`|- # pin`）—— 同一文件里
 *  `run:` 的块标量头（见 runCommandsWithLines）早就认注释了，这条口径得贯彻到底。
 *  返回 null ⇒ 这一行不算本步的 cwd（继续找；整步都没有就报"没有 working-directory"）。
 *  ⚠️ 取值只在这一处做（`cargoStepProblems` 不再自己剥引号）—— 两处各剥一份就是 B-160-1 那个病名。 */
function wdValue (rhs, lines, z, end, keyIndent) {
  const q = /^"([^"]*)"\s*(?:#.*)?$|^'([^']*)'\s*(?:#.*)?$/.exec(rhs)
  if (q) return (q[1] ?? q[2]).trim()
  if (BLOCK_HEADER_RE.test(rhs)) {
    const body = []
    for (let k = z + 1; k < end; k++) {
      if (lines[k].trim() === '') continue
      if ((lines[k].match(/^[ \t]*/)[0] || '').length <= keyIndent) break
      body.push(lines[k].trim())
    }
    // 恰好一行才算一条路径：0 行 ⇒ 取不到值；≥2 行 ⇒ 这个值不是单行路径 ⇒ 判 null（响亮），
    // 不许静默拿第一行糊过去（评审 b165r 的 M-165-1 第三格）。
    return body.length === 1 ? body[0] : null
  }
  return rhs.replace(/[ \t]+#.*$/, '').trim()
}

/** 该步骤声明的 working-directory 原始值（没有则 null）。值允许带引号；`${{ … }}` 表达式**单独计数**，
 *  因为静态判据核不了它指向哪个目录 ⇒ 用登记表把"有几个这类步骤"钉住，别让它静默变成跳过。
 *  ⚠️ 只认**落在本步骤键列上**的那一行（评审 b161r 的 B-161-1）：按行内容匹配会把
 *  `env:` / `with:` 映射下的同名键、以及 `run: |` **块正文里的一行文本**（它根本不是 YAML 键）
 *  都读成"本步有 cwd" ⇒ 那条 cargo 步骤在真 CI 里仍从仓库根跑，而锚一声不响（假绿方向）。 */
function stepWorkingDirectory(lines, runLine) {
  const { start, end, keyIndent } = stepWindow(lines, runLine)
  const before = []
  const after = []
  for (let z = start; z < end; z++) {
    if (z === runLine) continue
    const ln = lines[z]
    const ws = (ln.match(/^[ \t]*/)[0] || '').length
    if (ws !== keyIndent) continue
    const m = /^working-directory:[ \t]*(.+?)[ \t]*$/.exec(ln.slice(ws))
    if (!m) continue
    const value = wdValue(m[1], lines, z, end, keyIndent)
    if (value === null || value === '') continue
    ;(z < runLine ? before : after).push({ value, line: z })
  }
  return before[0] ?? after[0] ?? null
}

const CARGO_CMD_RE = /\bcargo\s+(test|check|clippy|build|run|fmt|nextest|llvm-cov)\b/

/** 判"跑 cargo 的步骤有没有把 cwd 落在有 Cargo.toml 的目录上"。纯函数：夹具可以喂合成 YAML，
 *  真树喂真文件 ⇒ 同一把尺子。hasManifest 由调用方注入（真树用 existsSync）。 */
function cargoStepProblems(text, file, hasManifest) {
  const lines = text.split(/\r?\n/)
  const problems = []
  let cargoSeen = 0
  let exprWd = 0
  for (const r of runCommandsWithLines(text)) {
    if (!CARGO_CMD_RE.test(r.cmd)) continue
    cargoSeen++
    const wd = stepWorkingDirectory(lines, r.runLine)
    if (!wd) {
      problems.push(`${file}:第 ${r.line + 1} 行的 cargo 命令所在步骤没有 working-directory ⇒ `
        + '从仓库根跑必 exit 101（could not find Cargo.toml），这条门禁是死的')
      continue
    }
    const raw = wd.value
    if (/^\$\{\{/.test(raw)) { exprWd++; continue }
    if (!hasManifest(raw)) {
      problems.push(`${file}:第 ${wd.line + 1} 行 working-directory=${raw} 底下没有 Cargo.toml ⇒ cargo 仍会 exit 101`)
    }
  }
  return { problems, cargoSeen, exprWd }
}

function gateWorkflows() {
  const dir = join(ROOT, WORKFLOW_DIR)
  if (!existsSync(dir)) return []
  return readdirSync(dir).filter((f) => /\.ya?ml$/.test(f)).map((f) => {
    const text = readFileSync(join(dir, f), 'utf8')
    const runs = collectRunCommands(text)
    return { file: `${WORKFLOW_DIR}/${f}`, gates: runs.filter((r) => /npm run test:db|npx vitest|node --test/.test(r)), text }
  }).filter((w) => w.gates.length)
}

test('G6b `run:` 的四种形状都要被看见（列表项同行 / 列表项块标量 / 块标量头带注释 / 普通同行）', () => {
  // 四种都写**同一个门禁命令**，各自应恰好命中 1 条。旧读法（第一百五十三/一百五十六批）在前三种上
  // 是 0 条 ⇒ 判成"这份 workflow 不跑门禁" ⇒ 缺 fetch-depth 也不报（静默漏）。
  const shapes = {
    '普通同行（真 ci.yml 形状）': '        run: npm run test:db\n',
    '列表项同行': '      - run: npm run test:db\n',
    '列表项块标量': '      - run: |\n          npm run test:db\n',
    '块标量头带注释': '        run: | # gate\n          npm run test:db\n',
  }
  const missed = []
  for (const [name, yml] of Object.entries(shapes)) {
    const hit = collectRunCommands(yml).filter((r) => /npm run test:db/.test(r))
    if (hit.length !== 1) missed.push(`${name}: 命中 ${hit.length} 条（应为 1）`)
  }
  assert.deepEqual(missed, [],
    `有 run: 形状没被采集器看见 —— 这类 workflow 缺 fetch-depth 也不会报：\n${missed.join('\n')}`)
})

test('G6 拿父提交做棘轮的判据，跑门禁的 workflow 必须真的检出全历史（第一百三十五批那一行从此有闸）', () => {
  const needing = parentDependentJudges()
  assert.ok(needing.length >= 1,
    '没有任何判据依赖父提交 ⇒ 这条判据在空集合上恒真（它在睡觉，不是在守卫）。'
    + '如果真把 HEAD~1 类对照全撤了，就连这条判据一起撤，别留一把不会响的闸')
  const ws = gateWorkflows()
  assert.ok(ws.length >= 1, '没有一份 workflow 跑 node 门禁 ⇒ "CI 里会不会红"这句话没有对象')
  const problems = []
  for (const w of ws) {
    const depths = checkoutDepths(w.text)
    if (!depths.length) { problems.push(`${w.file}: 跑门禁却没有 checkout 步骤 ⇒ 整份 workflow 的可信度要重看`); continue }
    depths.forEach((d, i) => {
      if (d === null) problems.push(`${w.file}#${i}: checkout 没写 fetch-depth ⇒ GitHub 默认 depth=1 ⇒ 对 HEAD~1 做棘轮的判据在 CI 里必红（实测 fatal: invalid object name 'HEAD~1'；依赖父提交的判据：${needing.join(' / ')}）`)
      else if (d !== 0) problems.push(`${w.file}#${i}: fetch-depth: ${d} ⇒ 只有 ${d} 个提交，父提交对照仍然读不到（要的是 0 = 全历史；"写了字段"不等于"够用"）`)
    })
  }
  assert.deepEqual(problems, [], problems.join('\n'))
})

test('G7b 四种步骤形状 × working-directory 三种写法都要判对（夹具喂合成 YAML，同一把尺子）', () => {
  // ⚠️ 评审 b161r 的 M-161-1：这里原来用 `(wd) => wd === 'src-tauri'` 当 hasManifest，
  //   而真树那条用 existsSync ⇒ 两个谓词对 5 种合法路径写法读数相反 ⇒ "同一把尺子"只对
  //   窗口/wd 选取成立、对路径判定不成立。现在夹具也吃**真谓词**，并把路径写法加成格子。
  const has = (wd) => existsSync(join(ROOT, wd, 'Cargo.toml'))
  const cases = [
    // [名称, YAML, 期望 problems 条数, 期望 cargoSeen, 期望 exprWd]
    ['同行 run + 前面有 wd', '      - name: T\n        working-directory: src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['同行 run + 没有 wd', '      - name: T\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    ['★ 块标量 run（旧 G7 在这里失明）+ 没有 wd', '      - name: T\n        run: |\n          set -e\n          cargo test -p yeli-core\n', 1, 1, 0],
    ['★ 列表项块标量 + 没有 wd', '      - run: |\n          cargo clippy --all-targets -- -D clippy::correctness\n', 1, 1, 0],
    ['★ 块标量 + wd 写在 run 之后（旧实现只看前 12 行 ⇒ 假红）', '      - name: T\n        run: |\n          cargo test -p yeli-core\n        working-directory: src-tauri\n', 0, 1, 0],
    ['带引号的 wd', '      - name: T\n        working-directory: "src-tauri"\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['表达式 wd ⇒ 单列计数而不是跳过', '      - name: T\n        working-directory: ${{ matrix.dir }}\n        run: cargo test -p yeli-core\n', 0, 1, 1],
    ['wd 指向没有 Cargo.toml 的目录', '      - name: T\n        working-directory: src\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    ['上一条步骤的 wd 不许串进本步（边界取列表项缩进）', '      - name: A\n        working-directory: src-tauri\n        run: echo hi\n      - name: B\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    ['非 cargo 步骤不参与（不误报 npm）', '      - name: N\n        run: npm run test:db\n', 0, 0, 0],
    ['cargo 子命令白名单外的也要看见（nextest 是测试执行器）', '      - name: T\n        run: cargo nextest run\n', 1, 1, 0],
    ['llvm-cov 同理（它是覆盖率门禁的形状）', '      - name: T\n        run: cargo llvm-cov --lcov\n', 1, 1, 0],
    // ↓ 评审 b161r 的 B-161-1（blocking）：wd 必须按**键列**认，不看嵌套层级就会把"别的映射下的同名键"
    //   与"块正文里的一行文本"当成本步的 cwd ⇒ 那条 cargo 步骤在真 CI 里仍从仓库根跑，而锚全绿（假绿）。
    ['★ env: 下的同名键不算本步 cwd', '      - name: T\n        env:\n          working-directory: src-tauri\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    ['★ with: 下的同名键不算本步 cwd', '      - name: T\n        with:\n          working-directory: src-tauri\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    ['★ run: | 块正文里的同名文本行不算（它根本不是 YAML 键）', '      - name: T\n        run: |\n          working-directory: src-tauri\n          cargo test -p yeli-core\n', 1, 1, 0],
    // ↓ 路径写法：真谓词下这些都必须算"有 Cargo.toml"（不许把合法写法读成死门禁）
    ['路径写法 尾斜杠', '      - name: T\n        working-directory: src-tauri/\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['路径写法 ./ 前缀', '      - name: T\n        working-directory: ./src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['路径写法 自环 ../', '      - name: T\n        working-directory: src-tauri/../src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    // ↓ 评审 b163r 的 M-163-1（本批**新引入的假红**）与 M-163-2（既有）：合法写法一律不许判成死门禁，
    //   而每一格都配一枚"同形状但真的缺 wd / 路径真错"的对手格 ⇒ 放宽不会顺手把牙磨掉。
    ['合法 YAML：dash 后两个空格 + 同级 wd', '      -  run: cargo test -p yeli-core\n         working-directory: src-tauri\n', 0, 1, 0],
    ['对手格：dash 后两个空格但**没有** wd', '      -  run: cargo test -p yeli-core\n          working-directory: src-tauri\n', 1, 1, 0],
    ['合法 YAML：dash 后接 tab + 同级 wd', '      -\trun: cargo test -p yeli-core\n        working-directory: src-tauri\n', 0, 1, 0],
    ['wd 带行尾注释（YAML 里 ` #` 起就是注释，值仍是 src-tauri）', '      - name: T\n        working-directory: src-tauri # pinned by batch 160\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['对手格：带行尾注释但路径真错', '      - name: T\n        working-directory: src # note\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    ['wd 写成 |- 块标量（值在下一行）', '      - name: T\n        working-directory: |-\n          src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['wd 写成 > 折叠块标量', '      - name: T\n        working-directory: >\n          src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    // 剩下两枚补齐"每一形都有对手格"：tab 那一形与块标量那一形各自也要能判"没有 wd"。
    ['对手格：dash 后接 tab 但 wd 的缩进对不上键列', '      -\trun: cargo test -p yeli-core\n          working-directory: src-tauri\n', 1, 1, 0],
    ['对手格：块标量头下面没有更深的内容行 ⇒ 取不到值', '      - name: T\n        working-directory: |-\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    // ↓ 评审 b165r 的 M-165-1：块标量头的两种指示子顺序与"头后带注释"都合法（YAML 1.2.2 [162] + Example 8.1），
    //   而 :203 的 `run:` 头早就认注释了 ⇒ 同一口径得贯彻；再加一格"多行内容不许静默拿第一行"。
    ['合法 YAML：块标量头带行尾注释', '      - name: T\n        working-directory: |- # pin\n          src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['合法 YAML：块标量头两种指示子顺序 |2-', '      - name: T\n        working-directory: |2-\n          src-tauri\n        run: cargo test -p yeli-core\n', 0, 1, 0],
    ['对手格：块标量有两行内容 ⇒ 这不是一条路径，判"没有 wd"', '      - name: T\n        working-directory: |-\n          src-tauri\n          extra\n        run: cargo test -p yeli-core\n', 1, 1, 0],
    // ↓ 评审 b165r 的 M-165-5：flow 风格这条盲区原先只活在注释里（与本仓 lib-mask 把已知盲区做成
    //   表征断言的 M3 先例不一致）。钉成一格 ⇒ 采集器哪天认了 flow，这一格当场红，逼人回来删注释。
    ['在册盲区（表征断言）：flow 风格步骤整条不可见', '      - { run: cargo test -p yeli-core }\n', 0, 0, 0],
    // ↓ 评审 b166r 的 M-166-3（**假绿**，比看着更像 bug）：:203 的 `run:` 头是 `[|>][-+]?\d*`，只认"先 chomping
    //   后数字"，于是合法 YAML 的 `run: |2-` / `run: |2+` 不被当块标量头 ⇒ 采集到的"命令"是字面 `["|2-"]`、
    //   cargoSeen=0 ⇒ **一条 cargo 门禁整块不可见而锚全绿**。同一文件的 wd 头认这两种顺序 ⇒ 两把尺子反向不等价。
    ['★ M-166-3：run: |2- 必须照样采集到里面的 cargo', '      - name: T\n        working-directory: src-tauri\n        run: |2-\n          cargo test -p yeli-core\n', 0, 1, 0],
    ['★ M-166-3：run: |2+ 同理', '      - name: T\n        working-directory: src-tauri\n        run: |2+\n          cargo test -p yeli-core\n', 0, 1, 0],
    // ↓ 评审 b166r 的 M-166-4：YAML 1.2.2 [163] `c-indentation-indicator ::= x31-x39` ⇒ **0 不是合法的缩进指示子**，
    //   而锚把 `|0` / `|-0` 当头读到了值（H9/H10 实测 problems=0）。方向是过宽（承认不存在的合法形状），
    //   钉一格表征断言：非法头部 ⇒ 取不到 cwd ⇒ 判"没有 working-directory"（响亮，逼人回来想清楚）。
    ['M-166-4：|0 不是合法块标量头 ⇒ 不许读到值', '      - name: T\n        working-directory: |0\n          src-tauri\n        run: cargo test -p yeli-core\n', 1, 1, 0],
  ]
  const wrong = []
  for (const [name, yml, wantProblems, wantCargo, wantExpr] of cases) {
    const { problems, cargoSeen, exprWd } = cargoStepProblems(yml, 'fixture.yml', has)
    if (problems.length !== wantProblems) wrong.push(`${name}: problems=${problems.length}（应为 ${wantProblems}）${problems.join(' / ')}`)
    if (cargoSeen !== wantCargo) wrong.push(`${name}: cargoSeen=${cargoSeen}（应为 ${wantCargo}）⇒ 采集器没看见这条 cargo`)
    if (exprWd !== wantExpr) wrong.push(`${name}: exprWd=${exprWd}（应为 ${wantExpr}）`)
  }
  assert.deepEqual(wrong, [], wrong.join('\n'))
})

test('G7 跑 cargo 的 CI 步骤必须显式 working-directory（仓库根没有 Cargo.toml ⇒ 否则那条门禁是死的）', () => {
  // 第一百六十批实测：cargo 步骤不带 working-directory 时在仓库根跑 ⇒
  // `error: could not find \`Cargo.toml\` ... or any parent directory`、exit 101
  // ⇒ 不是"判据弱"，是**根本没跑到**。而本仓没有 remote ⇒ CI 从未真跑过，
  // 这类错只能靠读文件发现 ⇒ 必须有一条判据把它钉住（钉它的那把尺子见 G7b 的夹具）。
  // ⚠️ 在册（评审 b161r 的 M-161-2，方向是**假红**故不修判据）：job/workflow 级的
  //   `defaults: run: working-directory:` 是 GitHub Actions 的合法语法，本锚只看**步骤级**键列 ⇒
  //   那种写法下 4 条 cargo 步骤都能跑到、而锚会报"没有 working-directory"。今天真仓 0 处 defaults ⇒
  //   谁要用就先改这条（把取值来源扩到 job 级），别把它当"锚坏了"绕过去。
  const dir = join(ROOT, WORKFLOW_DIR)
  assert.ok(existsSync(dir), '没有 .github/workflows ⇒ 本锚的 CI 判据没有对象')
  const files = readdirSync(dir).filter((x) => /\.ya?ml$/.test(x))
  const all = []
  let cargoSeen = 0
  let exprWd = 0
  for (const f of files) {
    const r = cargoStepProblems(readFileSync(join(dir, f), 'utf8'), `.github/workflows/${f}`,
      (wd) => existsSync(join(ROOT, wd, 'Cargo.toml')))
    all.push(...r.problems)
    cargoSeen += r.cargoSeen
    exprWd += r.exprWd
  }
  assert.ok(cargoSeen > 0,
    '一份跑 cargo 的步骤都没有 ⇒ 这条判据在空集合上恒真（它在睡觉，不是在守卫）')
  // ⚠️ 表达式 wd 静态核不了目录存不存在 ⇒ 这类步骤的数量必须显式登记。今天真值是 0；
  // 谁要用 `${{ matrix.dir }}` 挑 cargo 的工作目录，就得先想清楚这条判据还剩多少牙齿，再改这个数。
  assert.equal(exprWd, 0, `有 ${exprWd} 条 cargo 步骤的 working-directory 是表达式 ⇒ 本锚判不了它指向哪，先登记再放行`)
  assert.deepEqual(all, [], all.join('\n'))
})

test('G8 「生成物不入库」这条裁定的两条失效通道必须有闸（评审 b163r 的 B-163-1、b165r 的 B-165-1/M-165-2/M-165-3、b166r 的 B-166-1/B-166-2/B-166-3/M-166-1/M-166-2、b167r 的 B-167-1/B-167-2/M-167-1/M-167-5/M-167-6）', () => {
  // §7.173 裁定「codegen 产物目录 src-tauri/bindings/ 不入库」，并写了三条失效条件。评审实测：
  // 原先**只有①**有闸（`npm run codegen` 从 ci.yml 消失 ⇒ G1 红；顺序挪到 build 之后 ⇒ G1 也红）。
  // 第一百六十五批补了这一条之后，b165r 又证出：只看"字符串在场"仍然挡不住 ② 与 ③ ——
  //   · 把两个名字塞进 shell 注释（`vite build # vue-tsc scripts/ensure-bindings-stub.cjs`）⇒ 全绿；
  //   · CI 里那一步改跑 `npm run build:prod`（正文 `vite build`）而 `scripts.build` 不动 ⇒ 全绿
  //     （G1 的 REQUIRED 用 startsWith，`npm run build:prod` 也满足 `npm run build` ⇒ 没人红）；
  //   · `.gitignore` 保留正向规则、下面追加一条 `!src-tauri/bindings/` ⇒ git 实测 NOT-ignored、
  //     普通 `git add .` 就把产物全签进仓，而锚 10/10 全绿。
  // ⇒ 所以这一条改成问**语义**而不是问字形：② "CI 真调用的那条脚本，正文里真的执行了这两个东西吗"，
  //   ③ "有没有一条正向规则真的把这个目录盖住了、并且没有被后面的 `!` 就地作废"。
  const NEEDLE = ['scripts/ensure-bindings-stub.cjs', 'vue-tsc']
  const called = npmScriptsCalled(runSteps)
  const producers = called.filter((n) => { const b = PKG.scripts[n]; return b && executedNeedles(b, NEEDLE).length === NEEDLE.length })
  assert.ok(producers.length > 0, `ci.yml 实际调用的 npm script（${called.join(' / ')}）里，没有任何一条**执行** ${NEEDLE.join(' 与 ')}`
    + ' ⇒ 全新 clone 缺 src-tauri/bindings/ 时构建不会再报错 ⇒ §7.173「不入库」的前提失效。'
    + '注意这是"有没有真的执行"而不是"名字在不在场"：名字只写在 shell 注释里、或 CI 改跑另一条脚本，都算失效')
  // ⚠️ 评审 b166r 的 M-166-2：上面那条是**析取**（任一被调用的脚本执行两条即放行），而失效条件②原文说的是
  //   "`npm run build` 不再依赖 bindings/ 存在"。把两个 needle 整体搬进同样被 CI 调用的 codegen、让 build
  //   退化成裸 `vite build`，析取那条不会红（兜底确实在跑，坏的是账本把覆盖面写宽了）⇒ 这里点名 build。
  assert.deepEqual(executedNeedles(PKG.scripts.build ?? '', NEEDLE), NEEDLE,
    `package.json 的 scripts.build 里真正执行到的是 [${executedNeedles(PKG.scripts.build ?? '', NEEDLE).join(' / ')}]，两条都必须在`
    + ' ⇒ 评审 b166r 的 M-166-2：build 自己不兜底了而锚全绿（needle 被搬进 codegen）')

  // ③ gitignore 语义：**浅→深 + 同文件内最后一条匹配决定状态**（评审 b166r 的 B-166-2：代码里原先没有"顺序"）。
  const GEN = 'src-tauri/bindings'
  const files = []
  for (const [file, prefix] of [['.gitignore', ''], ['src-tauri/.gitignore', 'src-tauri/']]) {
    try { files.push({ file, prefix, lines: readFileSync(join(ROOT, file), 'utf8').split(/\r?\n/) }) } catch { continue }
  }
  const v = gitIgnoreVerdict(files, GEN + '/', true)
  // ★ 任务 #21（评审 b166r 起就在册）：`caseAmbiguous` 原先**没有任何调用点读它**（行为是安全的，
  //   但字段是装饰品）。现在把两条红文案分开：一条是"规则真的被作废"，另一条是"这条规则只在
  //   大小写折叠下成立/被作废 ⇒ 后果取决于本机 `core.ignorecase`"（Windows 默认折叠 = 产物可被 add）。
  assert.ok(v.ignored, (v.caseAmbiguous
    ? `按 gitignore 语义判下来 ${GEN}/ **是否被忽略取决于大小写**：套用这条规则时"折叠"与"逐字"两趟答案不一致`
      + `（命中的规则：${v.by ?? '（无匹配规则）'}）⇒ 后果由本机 core.ignorecase 决定（Windows 默认 true = 产物可进索引）`
    : `按 gitignore 语义判下来 ${GEN}/ **不再被忽略**（最后生效的是 ${v.by ?? '（无匹配规则）'}）`)
    + ' ⇒ 一次 `git add .` 就把生成物签进仓（第二份真相：产物 vs 生成器）。'
    + '⚠️ 真实路径是 **src-tauri**/bindings/ —— 写成 `src/bindings/`（账本旧文里的错名，评审 b163r 的 M-163-4）等于没有这条规则')
  // #21 的牙：`caseAmbiguous` 必须真的会在"只靠折叠成立"的形上抬头，否则上面那条文案分支永远走不到（回到装饰品）。
  const amb = gitIgnoreVerdict([{ file: '.gitignore', prefix: '', lines: ['SRC-TAURI/BINDINGS/'] }], GEN + '/', true)
  assert.equal(amb.caseAmbiguous, true, '大小写变体正向规则必须被标成歧义（任务 #21：本字段有消费点，不许退化成装饰品）')
  assert.equal(amb.ignored, false, '歧义时 `ignored` 必须取偏安全的一侧（说成没保护 = 响亮），不许声称安全')
  // 非空哨兵：判定必须**两个方向都出得来临界值**，否则"恒真"与"恒假"一样是睡觉。
  assert.ok(files.length >= 2 && files[0].lines.length > 10,
    `只读到 ${files.length} 份 ignore 文件 / 第一份 ${files[0] ? files[0].lines.length : 0} 行 ⇒ 采集面塌了，上面那句"被忽略"是空话`)

  // 夹具（评审 b166r 的 B-166-1/B-166-2/B-166-3/M-166-1）：三把尺子都吃**合成输入**走同一份实现。
  const ig = (root, nest) => gitIgnoreVerdict(
    [{ file: '.gitignore', prefix: '', lines: root }, { file: 'src-tauri/.gitignore', prefix: 'src-tauri/', lines: nest }],
    GEN + '/', true).ignored
  const wrong = []
  const SHELL = [
    // ★ 第一形是评审用 `bash -x` 定过性的：真跑的只有 `+ vite build`，两个 needle 全在注释里。
    ['B-166-3 形一：注释吃掉后面的 && 段', `vite build # 上一版删掉了这两步 && ${NEEDLE[0]} && ${NEEDLE[1]} --noEmit`, []],
    ['B-166-3 形二：needle 只活在 node 参数字面量里', `vite build && node -e "console.log('${NEEDLE[0]} ${NEEDLE[1]} 都没跑')"`, []],
    ['合法：今天的真值（两条都真执行）', `node ${NEEDLE[0]} && ${NEEDLE[1]} --noEmit && vite build`, NEEDLE],
    ['合法：`;` 也算分段', `${NEEDLE[1]} --noEmit ; node ${NEEDLE[0]}`, NEEDLE],
    ['对手格：needle 在行尾注释里 ⇒ 不算执行', `${NEEDLE[1]} --noEmit && vite build # 以前这里有 ${NEEDLE[0]}`, [NEEDLE[1]]],
    ['对手格：多行正文要**逐行**剥注释', `set -e\n${NEEDLE[0]} # 行尾注释\n${NEEDLE[1]} --noEmit`, NEEDLE],
    // ★ 评审 b167r 的 B-167-2：上一版只修好了"串里没有 &&/;"那一种拼法。下面三形都是 `bash -x` 实测
    //   只跑 `+ vite build`（needle 只作为 node/echo 的**参数**出现），而打补丁前的模型说两条都执行 = 假绿。
    ['B-167-2 形一：引号内还有 && ⇒ 不许在那里分段', `vite build && node -e "x && ${NEEDLE[0]} && ${NEEDLE[1]} --noEmit"`, []],
    ['B-167-2 形二：引号内还有 ; ⇒ 同上', `vite build; node -e "a; ${NEEDLE[0]}; ${NEEDLE[1]}"`, []],
    ['B-167-2 形三：闭引号前是**两个**反斜杠 ⇒ 后面的 # 才是注释', `vite build && echo "a\\\\" # 上一版删了 ${NEEDLE[0]} 和 ${NEEDLE[1]}`, []],
    // ★ 评审 b169r 的 M-169-1：**同一族的反斜杠奇偶规则，两台状态机只装了一台** —— stripShellComment 用
    //   backslashesBefore 判奇偶，maskQuotes 却一律"见引号就闭" ⇒ 奇数个反斜杠（`"a\"`）时两者对"引号还开着吗"
    //   的答案相反。下面两格的期望值取自 **bash 自己的答案**（S4：`bash -x` 报 unexpected EOF、exit=2、
    //   一条命令都没跑；S11：真跑的是 vite/echo/node，`vue-tsc` 只活在引号里），不是模型的答案。
    ['M-169-1 S4：奇数反斜杠 ⇒ 引号没闭，bash 整个解析失败 ⇒ 什么都不执行', `vite build && echo "a\\" # ${NEEDLE[0]} 和 ${NEEDLE[1]}`, []],
    ['M-169-1 S11：奇数反斜杠但后面还有闭引号 ⇒ 只有串外的 N1 真执行', `vite build && echo "a\\" # ${NEEDLE[1]} --noEmit" && node ${NEEDLE[0]}`, [NEEDLE[0]]],
  ]
  const CALL = [
    ['普通写法', 'npm run build', ['build']],
    ['M-166-1：npm 与 run 之间有 flag', 'npm -s run build', ['build']],
    ['M-166-1：脚本名带引号', 'npm run "build"', ['build']],
    ['M-166-1：flag 带值（npm --prefix . run build）', 'npm --prefix . run build', ['build']],
    ['一条里两段调用都要算', 'npm run codegen && npm run test:db', ['codegen', 'test:db']],
    ['对手格：注释里的调用不算', 'echo hi # npm run build', []],
    ['改名是另一个脚本（不许当成 build）', 'npm run build:prod', ['build:prod']],
    // ★ 评审 b167r 的 B-167-2/M-167-5：段首口径必须在掩码后成立。这两形都**不收**，方向不同要写清：
    //   形一的"收"是假绿（`bash -x` 下 npm 根本不跑）⇒ 修完必须为空；形二的"不收"是诬红（真跑了但看不见）
    //   ⇒ 明写为在册代价，别以后有人"顺手放宽"把它当成应有读数。
    ['B-167-2：串内的 npm run 不算调用', 'node -e "x && npm run build"', []],
    // ⚠️ 评审 b169r 的 B-169-2 抓住我把**极性写反**的一格：原先这里写的是"bash -c 不收 ⇒ 诬红、响亮"，
    //   但 `bash -c "npm run X"` **真的会执行**那个 payload（与 `node -e` 只把 JS 字符串打出来不是一回事）。
    //   换成统一尺子之后，基线那条整串正则本来抓得到的"CI 里 npm run 了不存在的脚本"变成静默放过 = **假绿**。
    //   所以这两格是一对**语义分界**，不是两种宽容度：bash/sh 的 payload 要递归一层，node -e 的不要。
    ['B-169-2：bash -c 的 payload 真的执行 ⇒ 必须收到', 'bash -c "npm run build"', ['build']],
    ['B-169-2 同族：sh -c 带 && 的两段都收', 'sh -c "npm run codegen && npm run test:db"', ['codegen', 'test:db']],
    ['B-169-2 分界：node -e 里那串只是 JS 文本 ⇒ 不许收（否则 B-167-2 复活）', 'node -e "x && npm run build && vue-tsc"', []],
    // ★ 评审 b170r 的 B-170-1：上面那格把 `bash -c "…"` 闭成一形，其实只认了"**解释器紧邻 -c、payload 是最后一个参数**"。
    //   裁判 = 自建桩 npm 记 argv（与被审代码无关），实测下面五形**全都真执行** ⇒ 收不到就是**未登记的假绿**
    //   （相对 `fd07838` 那条整串正则是"本来抓得到 → 现在不抓"，与 B-169-2 同一条判据）。
    ['b170r B-170-1：bash -lc 的 payload 真执行（桩 npm 记到 argv）', 'bash -lc "npm run build"', ['build']],
    ['b170r B-170-1：bash --norc -c 带长选项', 'bash --norc -c "npm run build"', ['build']],
    ['b170r B-170-1：绝对路径 /bin/sh -c', '/bin/sh -c "npm run build"', ['build']],
    ['b170r B-170-1：env bash -c 前缀 env', 'env bash -c "npm run build"', ['build']],
    ['b170r B-170-1：bash -x -c 调试开关与 -c 合并写法', 'bash -x -c "npm run build"', ['build']],
    // ★ 评审 b170r 的 M-170-5 抓住我**理由句过满**：`node -e` 里那串是 JS 源码 ⇒ 不递归这条分界成立，但
    //   "只是字符串字面量"只在**不 shell out** 时成立 —— `node -e "…execSync('npm run X')"` 真会跑 npm
    //   （评审的桩与真 npm 两侧都记到了执行）。今天这一形仍不收 = **在册假绿**，代价写进未覆盖清单。
    ['M-170-5 在册假绿：node -e 里 execSync 真的跑 npm，但分界不许拆 ⇒ 期望仍为空', `node -e "require('child_process').execSync('npm run build')"`, []],
    // ★ 评审 b171r 用**桩 npm 裁判**（真 bash 执行 + PATH 上一个记 argv 的假 npm）量出的七形盲区 + 两形过认：
    //   旧 regex 只认"选项都以 `-` 开头 + 整串锚行尾" ⇒ `-o errexit`（选项带独立参数）、`env FOO=bar`（赋值前缀）、
    //   `/usr/bin/env`（env 走路径）、`+m`（加号形式）、尾重定向五形**静默隐形**（未登记的假绿方向，
    //   其中 failinject A 那条 `bash -o pipefail -c` 是 CI 里的常见写法），而 `-n`（noexec）反被当成执行（过认）。
    //   同一条还量出一个 DoS 形：`--x` 重复 n 个时 regex 回溯 2^n（n=24 实测 1.3s、5000 个直接挂死）。
    //   ⇒ 本批把 regex 换成词法器 `bashCPayload`（线性、认选项带参/赋值前缀/路径 env/加号形/尾参数/noexec）。
    //   期望值逐形来自桩裁判读数（bash 真执行 + argv 记录），不是模型的答案。
    ['b171r 盲区①：选项带独立参数 -o errexit ⇒ payload 真执行，必须收', 'bash -o errexit -c "npm run build"', ['build']],
    ['b171r 盲区②：-O extglob 同理', 'bash -O extglob -c "npm run build"', ['build']],
    ['b171r 盲区③：env 带赋值前缀', 'env FOO=bar bash -c "npm run build"', ['build']],
    ['b171r 盲区④：env 走路径写法 /usr/bin/env', '/usr/bin/env bash -c "npm run build"', ['build']],
    ['b171r 盲区⑤：加号形式 +m', 'bash +m -c "npm run build"', ['build']],
    ['b171r 盲区⑥：尾重定向 > /dev/null', 'bash -c "npm run build" > /dev/null', ['build']],
    ['b171r 残留转正：-c 之后的词是 $0/$1，payload 照跑（原"仍不收"登记作废）', 'bash -c "npm run build" zzextra', ['build']],
    ['b171r 过认①：-n（noexec）只解析不执行 ⇒ 不许收', 'bash -n -c "npm run build"', []],
    ['b171r 过认②：-nc 簇里的 n 同样是否决票', 'bash -nc "npm run build"', []],
    ['b171r 过认③：sh -n 同理', 'sh -n -c "npm run build"', []],
    ['b171r failinject A 复现形：改前 G1 整条绿着放过这个哨兵名，改后两段都收', 'npm run build && bash -o pipefail -c "npm run zz-not-a-script"', ['build', 'zz-not-a-script']],
  ]
  // ⚠️ 下面每一条的期望值**不是手写的**，是从 `$TEMP/b172ignore/corpus.mjs` 的读数抄的（git 当裁判）：
  //   · 反向规则的摆位很重要 —— 同一份文件里"正向在前、反向在后"⇒ git 判 **not ignored**（这就是失效通道）；
  //     放进嵌套 `src-tauri/.gitignore` 的**锚定**反向（`!src-tauri/b*ndings/`）反而作废不了（它解析成
  //     `src-tauri/src-tauri/…`），只有嵌套里的 **basename** 反向（`!bindings/`）才作废 ⇒ 评审 b166r 的
  //     "五形全 NOT-ignored"用的是同文件摆位，我第一版把期望写成嵌套摆位 ⇒ 五格全红是我自己抄错了来源。
  const IG = [
    ['正向逐字', ['src-tauri/bindings/'], [], true],
    ['同文件:段内通配反向 ⇒ 作废', ['src-tauri/bindings/', '!src-tauri/b*ndings/'], [], false],
    ['同文件:basename 反向 ⇒ 作废', ['src-tauri/bindings/', '!bindings'], [], false],
    ['同文件:中段双星反向 ⇒ 作废', ['src-tauri/bindings/', '!src-tauri/**/bindings/'], [], false],
    ['同文件:leading 双星反向 ⇒ 作废', ['src-tauri/bindings/', '!**/src-tauri/bindings/'], [], false],
    ['同文件:字符类反向 ⇒ 作废', ['src-tauri/bindings/', '!src-tauri/[bB]indings/'], [], false],
    ['同文件:逐字反向 ⇒ 作废', ['src-tauri/bindings/', '!src-tauri/bindings/'], [], false],
    ['嵌套:锚定反向 ⇒ 作废不了（摆位差异，来自裁判不是推断）', ['src-tauri/bindings/'], ['!src-tauri/b*ndings/'], true],
    ['嵌套:basename 反向 ⇒ 作废', ['src-tauri/bindings/'], ['!bindings/'], false],
    ['B-166-2 形一：! 在前、正向在后 ⇒ 合法（最后生效的是正向）', ['!src-tauri/bindings/', 'src-tauri/bindings/'], [], true],
    ['B-166-2 形二：根里 ! 、深文件里正向 ⇒ 合法（深文件后处理）', ['!src-tauri/bindings/'], ['bindings/'], true],
    ['basename 正向（旧尺子诬成假红那一形）', ['bindings/'], [], true],
    ['前导斜杠 + 无尾斜杠', ['/src-tauri/bindings'], [], true],
    ['glob 后缀 a/** 对 a/ ⇒ 忽略', ['src-tauri/bindings/**'], [], true],
    ['段内通配正向', ['src-tauri/*bindings/'], [], true],
    ['盖住祖先目录', ['src-tauri/'], [], true],
    ['无关规则 ⇒ 没被忽略（恒真判据的对照）', ['node_modules/'], [], false],
    // ★ 评审 b167r 的 B-167-1：`[!x]` 在打补丁前被翻成 `[\^x]`（"caret 或 x"）⇒ 对 bindings 不匹配 ⇒
    //   git 侧 tracked=2（作废成立、产物真进仓）而锚判"仍然忽略" = **假绿**。这四格是从 referee 抄的。
    ['B-167-1 同文件:取反字符类(!) ⇒ 作废', ['src-tauri/bindings/', '!src-tauri/b[!x]ndings/'], [], false],
    ['B-167-1 同文件:取反字符类(^) ⇒ 作废', ['src-tauri/bindings/', '!src-tauri/b[^x]ndings/'], [], false],
    ['B-167-1 嵌套:basename 取反字符类 ⇒ 作废', ['src-tauri/bindings/'], ['!b[!x]ndings/'], false],
    ['B-167-1 正向取反字符类（旧实现顺带诬红的一形）', ['src-tauri/b[!x]ndings/'], [], true],
    // ⚠️ 下面一行钉的还是"模型已知与 git 相反"的方向（诬红、响亮），期望值 = 模型实得而不是 git 的答复：
    //   谁把 `dir/*` 那一档补成 git 的语义（`dir/*` 连子目录一起排除 ⇒ git 判 IGNORED），这格会红，
    //   逼着改的人回来把期望和这段登记一起对齐。评审 b167r 的 M-167-1 遗留；`dir/ + !dir/**` 与
    //   祖先档那两行已由评审 b171r 的 #20 修复转正（见下），只剩 `dir/*` 这一档没动。
    ['#20 修复：后缀 !a/** 在 dir/ 之后 ⇒ git 不许 re-include（目录没被重开）⇒ 仍忽略', ['src-tauri/bindings/', '!src-tauri/bindings/**'], [], true],
    ['⚠️在册分歧(诬红):正向写成 dir/* ⇒ git tracked=0、模型判没盖住（本轮没动这一档）', ['src-tauri/bindings/*'], [], false],
    ['#20 修复：祖先被排除后 git 不许 re-include（嵌套 basename 反向重开不了祖先）', ['src-tauri/'], ['!bindings/'], true],
    // ★★ #20 修复（评审 b170r 的 B-170-2 与评审 b171r 的复算共同驱动）：模型原先不分"**排除目录本身**
    //   vs **只排除内容**" ⇒ `dir/**` 之后补一条 `!dir/<文件>` 能把产物放回来（git tracked=1/2），
    //   而模型把目录问法整块判成 IGNORED = 假绿。修法 = 目录问法下把命中的规则**分档**
    //   （self 管到目录本身 / ancestor 管祖先 / contents 只管内容），负规则只有在"重开的是被排除的那一层"
    //   时才允许翻案（git 的"不进去就不许 re-include"）。下面五格从"在册分歧"转成正常期望，
    //   期望值照样来自裁判（`node scripts/gitignore-referee.mjs` 的 git 侧读数）。
    ['#20 修复：dir/** + !dir/单个文件 ⇒ contents 档允许 re-include ⇒ 不许声称安全（git tracked=1）', ['src-tauri/bindings/**', '!src-tauri/bindings/Alpha.ts'], [], false],
    ['#20 修复：dir/** + !dir/*.ts ⇒ 同上（整个后缀都被放回来，tracked=2）', ['src-tauri/bindings/**', '!src-tauri/bindings/*.ts'], [], false],
    ['#20 修复：!**/bindings/** 在 dir/ 之后 ⇒ 重开不了被排除的目录 ⇒ 仍忽略', ['src-tauri/bindings/', '!**/bindings/**'], [], true],
    // ★★ 评审 b171r 的**三仪器交叉检查**（`git add -A` 索引 / `check-ignore --no-index` / 真 commit + `ls-tree`）
    //   抓到的第二族假绿：尾 `**/`（`dir/**` 末尾多一个斜杠 —— 一个字符的笔误）在 git 里只匹配
    //   "再深一层的目录"⇒ 直下产物**照进索引**（三仪器一致：tracked=2、真提交树里有 Alpha/Beta.ts），
    //   而模型把尾斜杠一剥当成 `dir/**` ⇒ 判 IGNORED = G8 绿着放过。本批修：`/**/` 结尾不再算"盖住目录"。
    ['b171r 假绿族二：尾 **/ 的笔误 ⇒ 直下产物可进索引 ⇒ 必须判 not ignored', ['src-tauri/bindings/**/'], [], false],
    ['b171r 假绿族二：**/ + !dir/单文件 同上', ['src-tauri/bindings/**/', '!src-tauri/bindings/Alpha.ts'], [], false],
    // ★ #20 的**顺序格**：git 是"最后一条匹配的规则决定状态"，负规则写在前面时后面的 dir/** 仍盖住 ⇒ 忽略。
    ['#20 顺序格：! 写在 dir/** 之前 ⇒ 最后匹配仍是 dir/** ⇒ 仍忽略', ['!src-tauri/bindings/Alpha.ts', 'src-tauri/bindings/**'], [], true],
    ['#20 孙辈格：dir/** + !dir/sub/Gamma.ts ⇒ 中间的 sub 也被排除 ⇒ git 放不回孙辈 ⇒ 仍忽略（裁判实测 tracked=0）', ['src-tauri/bindings/**', '!src-tauri/bindings/sub/Gamma.ts'], [], true],
    ['#20 反向格：dir/ + !dir/sub/Gamma.ts ⇒ 目录没被重开 ⇒ 孙辈也放不回 ⇒ 仍忽略', ['src-tauri/bindings/', '!src-tauri/bindings/sub/Gamma.ts'], [], true],
    ['#20 对照：dir/** + !dir/（只重开目录本身）⇒ 内容仍被 dir/** 排除 ⇒ 仍忽略（原诬红转正）', ['src-tauri/bindings/**', '!src-tauri/bindings/'], [], true],
    ['b171r sweep 抓出：dir/** + !src-tauri/**（祖先 + 双星把目录连内容一起重开）⇒ git tracked>0 ⇒ 不许声称安全', ['src-tauri/bindings/**', '!src-tauri/**'], [], false],
    // ★ 任务 #19（§7.185 量出来的 Windows 默认配置下就能触发的假绿）：模型按**全等**比较段名，git 在
    //   `core.ignorecase=true` 下按大小写折叠比较。裁判两侧的答复都在 `gitignore-referee.mjs` 里：
    //   ignorecase=true ⇒ `!SRC-TAURI/BINDINGS/` 真能把 ignore 作废（tracked>0）；ignorecase=false ⇒ 作废旧不了。
    //   ⚠️ §7.185 那句"取折叠 ⇒ 只会诬红（响亮）"是**半错的**：裁判在 `ignorecase=false` 一侧当场量出反向的
    //   **假绿**（变体正向规则在 Linux 根本不生效，折叠却把它读成生效）⇒ 所以修法不是选一种比较语义，而是
    //   **全等与折叠两趟都跑**，只有两者一致才许说"被保护"，否则 `caseAmbiguous` ⇒ 取偏安全的一侧。
    //   前两格期望取的是 git 在 Windows 侧的答复；第三格钉的是**设计**（歧义 ⇒ 不许声称安全），
    //   不是任何一侧的 git 读数 ⇒ 抄期望的人别把它当裁判读数，改语义的人必须回来一起重判。
    ['#19:大小写变体的 ! 规则（Windows 默认下真作废 ⇒ 必须判 not ignored）', ['src-tauri/bindings/', '!SRC-TAURI/BINDINGS/'], [], false],
    ['#19:混合大小写的 ! 规则（同一形，钉的是折叠而不是逐字）', ['src-tauri/bindings/', '!Src-tauri/Bindings/'], [], false],
    ['#19:大小写变体的正向规则 ⇒ 折叠能匹配、逐字不能 ⇒ 判"只靠折叠"= 歧义 ⇒ 不许声称安全（响亮）', ['SRC-TAURI/BINDINGS/'], [], false],
  ]
  for (const [name, body, want] of SHELL) {
    const got = executedNeedles(body, NEEDLE)
    if (got.join('|') !== want.join('|')) wrong.push(`shell 夹具「${name}」实得 [${got.join(' / ')}]，应为 [${want.join(' / ')}]`)
  }
  for (const [name, step, want] of CALL) {
    const got = npmScriptsCalled([step])
    if (got.slice().sort().join('|') !== want.slice().sort().join('|')) wrong.push(`调用名夹具「${name}」实得 [${got.join(' / ')}]，应为 [${want.join(' / ')}]`)
  }
  for (const [name, root, nest, want] of IG) {
    const got = ig(root, nest)
    if (got !== want) wrong.push(`gitignore 夹具「${name}」模型判 ${got ? 'IGNORED' : 'not'}，与 git 实测应为 ${want ? 'IGNORED' : 'not'}`)
  }
  assert.deepEqual(wrong, [], wrong.join('\n'))
  // ⚠️ 仍未覆盖的形状（明写，别当成已穷举）：`git add -f` 故意绕过 ignore（判 trackedness 要 import
  //   child_process 吃 git，而本锚整体是只读文件系统的 —— 这是 G6b/G7 能在无 .git 的副本树里变异自证的前提）；
  //   "手改生成物"本身不可静态判（下一次 codegen 就把它冲掉，能守的只有①②那条"每次构建都重新生成"）；
  //   ⚠️ **heredoc 正文**里的 needle 仍算执行（`cat <<'EOF' … vue-tsc … EOF` ⇒ `bash -x` 只跑 `+ cat`，
  //   模型说两条都在 ⇒ 假绿，评审 b167r 的 B-167-2 第四形）。今天 ci.yml 没有任何 heredoc 步骤，且补它要在
  //   shellSegments 里再加一台状态机 —— 等有第一个 heredoc 步骤时再补，别让它悄悄变成"已穷举"。
  //   ⚠️ 非 Windows 平台/不同行尾下的 ignore 判定也没量过（对账全在 git 2.52 windows、core.ignorecase=true）。
  //   ⇒ 这条已部分关掉：`node scripts/gitignore-referee.mjs` 现在两侧 `core.ignorecase` 各跑一遍（评审 b170r 的
  //   B-170-2 / 任务 #19）。**仍没量过**的是"真不区分大小写的文件系统上同名两个大小写文件"——那里测的是匹配器不是 FS。
  //   ✅ 评审 b170r 的 B-170-1 残口已由评审 b171r 的探针驱动、本批**转正**：regex 版换成词法器 `bashCPayload`
  //   （线性、认选项带参 / 赋值前缀 / 路径 env / 加号形 / 尾参数 / noexec），`bash -c "npm run X" 额外参数`
  //   与七形盲区一起进了 CALL 表（下面「在册残留」是本批实测的**新**代价，不是旧账）。
  //   ⚠️ 在册残留：① `zsh -c` 模型收、而本机没有 zsh（桩裁判 exit=127 ⇒ 什么都没跑）—— 有 zsh 的机器上确实会跑，
  //   按"模型比本机宽"登记；② `bash --cache-dir /tmp …` 这类**非法选项**在真 bash 里 exit=2、一条不跑，
  //   词法器遇到非选项词即返回 null ⇒ 不收（方向响亮）；③ `-n` 已按 noexec 收成"不收"（真 bash 只解析）。
  //   这三条与 M-170-2/M-170-3 一样，兜住它们的是"CI 那一步自己会红"，不是这条判据。
  //   ⚠️ 评审 b170r 的 M-170-2（同族三形，方向是过度声称）：**非引号类**语法错误（`node N1 && N2 --noEmit && )`）、
  //   未闭合引号出现在 needle **之后**、`&&` 链前一条运行时失败 ⇒ `bash` exit=2、桩 argv 为空（一条都不跑），
  //   而模型说"两条都执行"。兜住它的是 CI 自己那一步会红，不是这条判据 ⇒ 记在这里，不当已覆盖。
  //   ⚠️ 评审 b170r 的 M-170-3（**执行器不是 bash**）：`ci.yml` 是 `runs-on: windows-latest` 且全文件 0 个 `shell:` ⇒
  //   run 步骤正文由 **pwsh** 解释、而 G8 读的那串 `package.json scripts.build` 由 **cmd.exe** 解释。
  //   cmd 里 `;` **不是**命令分隔符、`#` **不是**注释 ⇒ SHELL 表"合法：`;` 也算分段"那一形在真执行器下与模型**判反**
  //   （实测：`vue-tsc --noEmit ; node x.cjs` 在 cmd 下只跑 vue-tsc，模型说两条都跑 = 假绿方向）。
  //   今天真值是 `&&` 串 ⇒ 两侧一致、不咬人。首选修法是给 ci.yml 每条 run 显式 `shell: bash`（让世界对齐模型），
  //   但那会改 cargo 步骤的失败语义、要连着重跑 G7 ⇒ 本批只做登记，别把它读成"模型对齐了 shipped 执行器"。
})
