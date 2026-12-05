// .gitignore 语义的**裁判**：在系统临时目录里 `git init` 一个 scratch 仓，真跑 `git add -A` 数产物进没进索引，
// 与 shipped 模型（`scripts/lib-ci-shell.mjs` 的 `gitIgnoreVerdict`，**只用公开面**）对账。
// 为什么要落仓（评审 b167r 的 M-167-2、b170r 的 B-170-2）：`lib-ci-shell.mjs` 头上那句"若干形 / 分歧 N / 假绿 M"
// 原先只能由一份 **仓外**脚本复算 ⇒ 读者无法判断自己新写的反向规则在不在册。现在：语料、判据、裁判都在仓里。
// 用法：`node scripts/gitignore-referee.mjs`（一次性审计报告用，不是锚 ⇒ 登记在 gate-inventory 的 NON_ANCHOR）
// 当次读数（2026-09-29 第一百七十二批，语料 39 形 × 两侧 ignorecase）：**两侧假绿 0** ——
//   Windows `AGREE 36 / 假绿 0 / 诬红 3`、Linux `AGREE 35 / 假绿 0 / 诬红 4`；剩余的诬红都在 IG 表/本节里在册。
// ⚠️ 收尾走 `finally`：评审 b171r 的泄漏探针实测（注入一次循环内 throw ⇒ 旧版把 scratch 仓留在系统临时目录），
//   现在任何一步抛都会照样清理，且异常继续外抛（不吞）。
//
// 判据口径：守卫真正关心的是"**有没有任何一个生成物文件能被提交**"，所以
//   git 侧 = `git ls-files` 里落在 bindings 目录下的条数 > 0 ⇒ ignore 被作废（不安全）；
//   模型侧 = `gitIgnoreVerdict(...).ignored`。
//   两者相反即分歧，方向按**后果**命名：git 不安全而模型说安全 = **假绿**（G8 绿着放过产物入库）；反向 = 诬红（响亮）。
// ⚠️ 裁判为什么数 `git add -A` 而不是读 `git check-ignore` 的退出码：追加反向规则时 check-ignore 会报
//   exit 0 且 pattern 列为空（= "没被忽略"），与真实后果相反 —— 这条坑是仓内自己记下的，照它做就会自证。
// ⚠️ 绝不在本仓跑 `git init` / `git add`；scratch 建在 os.tmpdir()，跑完删掉（脚本自己所在目录之外）。
import { mkdtempSync, writeFileSync, mkdirSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { execFileSync } from 'node:child_process'
import { gitIgnoreVerdict } from './lib-ci-shell.mjs'

const GEN = 'src-tauri/bindings'
const ASK = GEN + '/' // 目录问法（与 G8 的两处生产调用、IG 表全部夹具一致）
// `sub/Gamma.ts` 是"孙辈"——#20 那一维（re-include 的靶子是直接孩子还是孙辈）要靠它才量得出来。
const FILES = [`${GEN}/Alpha.ts`, `${GEN}/Beta.ts`, `${GEN}/sub/Gamma.ts`, 'src-tauri/keep.ts']

// 语料 = IG 表那些形的逐字对应 + 各轮评审新增（b170r 的 B-170-2 四形 + #19 三形 + #20 与 b171r 的十形）共 **39 形**。
// 每条形如 [名字, 根 .gitignore 规则, 嵌套 src-tauri/.gitignore 规则]；FILES 里刻意放了孙辈 `sub/Gamma.ts`
// （#20 那一维"re-include 的靶子是直接孩子还是孙辈"要靠它才量得出来）。
const CORPUS = [
  ['正向逐字', ['src-tauri/bindings/'], []],
  ['同文件:段内通配反向', ['src-tauri/bindings/', '!src-tauri/b*ndings/'], []],
  ['同文件:basename 反向', ['src-tauri/bindings/', '!bindings'], []],
  ['同文件:中段双星反向', ['src-tauri/bindings/', '!src-tauri/**/bindings/'], []],
  ['同文件:leading 双星反向', ['src-tauri/bindings/', '!**/src-tauri/bindings/'], []],
  ['同文件:字符类反向', ['src-tauri/bindings/', '!src-tauri/[bB]indings/'], []],
  ['同文件:逐字反向', ['src-tauri/bindings/', '!src-tauri/bindings/'], []],
  ['嵌套:锚定反向（作废不了）', ['src-tauri/bindings/'], ['!src-tauri/b*ndings/']],
  ['嵌套:basename 反向', ['src-tauri/bindings/'], ['!bindings/']],
  ['! 在前、正向在后', ['!src-tauri/bindings/', 'src-tauri/bindings/'], []],
  ['根里 ! 、深文件里正向', ['!src-tauri/bindings/'], ['bindings/']],
  ['basename 正向', ['bindings/'], []],
  ['前导斜杠 + 无尾斜杠', ['/src-tauri/bindings'], []],
  ['glob 后缀 a/**', ['src-tauri/bindings/**'], []],
  ['段内通配正向', ['src-tauri/*bindings/'], []],
  ['盖住祖先目录', ['src-tauri/'], []],
  ['无关规则', ['node_modules/'], []],
  ['取反字符类(!)', ['src-tauri/bindings/', '!src-tauri/b[!x]ndings/'], []],
  ['取反字符类(^)', ['src-tauri/bindings/', '!src-tauri/b[^x]ndings/'], []],
  ['嵌套:basename 取反字符类', ['src-tauri/bindings/'], ['!b[!x]ndings/']],
  ['正向取反字符类', ['src-tauri/b[!x]ndings/'], []],
  ['后缀 !a/**', ['src-tauri/bindings/', '!src-tauri/bindings/**'], []],
  ['正向写成 dir/*', ['src-tauri/bindings/*'], []],
  ['祖先被排除后 re-include', ['src-tauri/'], ['!bindings/']],
  // ★ b170r 的 B-170-2 与本机裁判新量出的一族：`dir/**` 只排除**内容** ⇒ git 允许再补一条 `!dir/<文件>`
  //   把产物放回来；`dir/`（排除目录本身）则不许。模型今天不分这一维 ⇒ 前两形是假绿（任务 #20）。
  ['b170r X2:dir/** 之后 !dir/单个文件', ['src-tauri/bindings/**', '!src-tauri/bindings/Alpha.ts'], []],
  ['b170r X2b:dir/** 之后 !dir/*.ts', ['src-tauri/bindings/**', '!src-tauri/bindings/*.ts'], []],
  ['b170r X3:反向写成 !**/bindings/**', ['src-tauri/bindings/', '!**/bindings/**'], []],
  ['b170r X4:祖先 dir/ 之后 !dir/单个文件', ['src-tauri/bindings/', '!src-tauri/bindings/Alpha.ts'], []],
  // ★ 评审 b171r 的三仪器复算（批 172 修复驱动）：第二族假绿 —— 尾"双星 + 斜杠"只匹配更深一层的目录，
  //   直下产物照进索引（`git add -A` tracked=2、真 commit 树里就有），旧模型把尾斜杠一剥当成 `dir/**`。
  ['b171r:尾双星 + 斜杠的笔误', ['src-tauri/bindings/**/'], []],
  ['b171r:尾双星 + 斜杠 + !dir/单文件', ['src-tauri/bindings/**/', '!src-tauri/bindings/Alpha.ts'], []],
  // ★ #20 那一维（批 172 修复）：re-include 的靶子是**直接孩子**还是**孙辈**，以及"谁被排除"决定能不能放回。
  ['#20:dir/** + !sub/Gamma.ts（孙辈 ⇒ 中间的 sub 也被排除 ⇒ git 放不回）', ['src-tauri/bindings/**', '!src-tauri/bindings/sub/Gamma.ts'], []],
  ['#20:dir/ + !sub/Gamma.ts（目录没被重开 ⇒ 孙辈也放不回）', ['src-tauri/bindings/', '!src-tauri/bindings/sub/Gamma.ts'], []],
  ['#20:dir/** + 双星深反向（模型取响亮侧；本语料没有直下同名文件 ⇒ 本行登记成诬红）', ['src-tauri/bindings/**', '!**/Gamma.ts'], []],
  ['#20:dir/** + !dir/（只重开目录本身 ⇒ 内容仍被排除）', ['src-tauri/bindings/**', '!src-tauri/bindings/'], []],
  ['#20:顺序 —— ! 在 dir/** 之前（最后匹配仍是 dir/**）', ['!src-tauri/bindings/Alpha.ts', 'src-tauri/bindings/**'], []],
  ['b171r sweep:dir/** + !src-tauri/**（祖先 + 双星把目录连内容一起重开）', ['src-tauri/bindings/**', '!src-tauri/**'], []],
  // ★ 任务 #19 的三形（大小写变体），两侧 ignorecase 各跑一遍才能看出"这是平台默认配置而不是抽象保留"。
  ['#19:大小写变体反向', ['src-tauri/bindings/', '!SRC-TAURI/BINDINGS/'], []],
  ['#19:混合大小写反向', ['src-tauri/bindings/', '!Src-tauri/Bindings/'], []],
  ['#19:大小写变体正向', ['SRC-TAURI/BINDINGS/'], []],
]

const git = (dir, args) => execFileSync('git', ['-c', 'core.autocrlf=false', '-C', dir, ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] })

function trackedCount (dir, root, nest) {
  writeFileSync(join(dir, '.gitignore'), root.join('\n') + '\n')
  writeFileSync(join(dir, 'src-tauri', '.gitignore'), nest.join('\n') + '\n')
  git(dir, ['rm', '-rf', '--cached', '-q', '--ignore-unmatch', '.'])
  git(dir, ['add', '-A'])
  return git(dir, ['ls-files']).split('\n').filter((p) => p.startsWith(GEN + '/')).length
}

const modelSays = (root, nest) => gitIgnoreVerdict(
  [{ file: '.gitignore', prefix: '', lines: root }, { file: 'src-tauri/.gitignore', prefix: 'src-tauri/', lines: nest }],
  ASK, true).ignored

const base = mkdtempSync(join(tmpdir(), 'igreferee-'))
let divergences = 0
// ⚠️ 泄漏探针（评审 b171r）的修法：收尾必须进 `finally` —— 循环里任何一步抛（git 起不来、语料写坏）
//   旧版都会跳过最后那句 rmSync，把 `igreferee-*` scratch 仓留在系统临时目录；throw 照旧往外冒（不吞）。
try {
  for (const ic of ['true', 'false']) {
    const dir = join(base, 'ic' + ic)
    mkdirSync(join(dir, 'src-tauri', 'bindings', 'sub'), { recursive: true })
    git(dir, ['init', '-q'])
    for (const k of ['core.ignorecase', 'core.autocrlf']) git(dir, ['config', k, k === 'core.ignorecase' ? ic : 'false'])
    git(dir, ['config', 'user.email', 'referee@localhost'])
    git(dir, ['config', 'user.name', 'referee'])
    for (const f of FILES) writeFileSync(join(dir, f), 'x\n')
    console.log(`\n### core.ignorecase=${ic} — ${ic === 'true' ? 'Windows 默认（开发者真敲 git add 的那一侧）' : 'Linux/macOS 区分大小写'}`)
    let agree = 0, greens = 0, reds = 0
    for (const [name, root, nest] of CORPUS) {
      const unsafe = trackedCount(dir, root, nest) > 0
      const model = modelSays(root, nest)
      if (model === !unsafe) { agree++; continue }
      divergences++
      if (model && unsafe) { greens++; console.log(`  ❌假绿  ${name} ⇒ git 有产物进索引，模型判 IGNORED（G8 会绿着放过）`) } else { reds++; console.log(`  ⚠️诬红  ${name} ⇒ git tracked=0，模型判没盖住`) }
    }
    console.log(`  合计 ${CORPUS.length} 形：AGREE ${agree} / 假绿 ${greens} / 诬红 ${reds}`)
  }
} finally {
  rmSync(base, { recursive: true, force: true })
}
console.log(`\nSHAPES ${CORPUS.length}  DIVERGENCES ${divergences}`)
