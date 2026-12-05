// scripts/rust-fmt.test.mjs
// Rust 格式门禁（2026-11-26，全仓 cargo fmt 之后立）。
// 为什么挂在 test:db 而不是只写进 ci.yml：本仓没有 remote ⇒ CI 从未真跑过（ci.yml 头注与 G7 都记过），
//   真正每次都会跑的是本地 `npm run test:db`；CI 里 test:db 也在 Rust 工具链装好之后 ⇒ 一处判据两边生效。
// 口径 = `cargo fmt --all -- --check`（workspace 根在 src-tauri/，仓库根没有 Cargo.toml）。没有 rustfmt.toml ⇒
//   用 rustfmt 默认风格；工具链版本与 ci.yml 固定的 1.97.1 一致，否则不同版本的 rustfmt 可能对同一文件判不同。
// ⚠️ 找不到 cargo / rustfmt 时是**红**，不是 skip：静默跳过等于这道门在没有工具链的机器上不存在。
import test from 'node:test'
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const ROOT = process.cwd()
const run = (cmd, args, cwd) => spawnSync(cmd, args, { cwd, encoding: 'utf8', timeout: 120_000, windowsHide: true })
const missing = (r, what) => r.error ? `${what} 跑不起来（${r.error.code ?? r.error.message}）⇒ 先装 Rust 工具链（含 rustfmt 组件）` : ''

test('F1 src-tauri 全 workspace 必须已按 rustfmt 格式化（cargo fmt --all -- --check）', () => {
  const r = run('cargo', ['fmt', '--all', '--', '--check', '-l'], join(ROOT, 'src-tauri'))
  const why = missing(r, 'cargo fmt')
  assert.equal(why, '', why)
  const files = r.stdout.split(/\r?\n/).map((l) => l.trim().replace(/^\\\\\?\\/, '')).filter(Boolean)
  assert.ok(r.status === 0 && files.length === 0,
    `有 ${files.length} 个 Rust 文件没按 rustfmt 格式化（exit ${r.status}）⇒ 在 src-tauri/ 下跑 \`cargo fmt --all\`：\n${files.join('\n')}${r.stderr ? `\n${r.stderr.trim()}` : ''}`)
})

test('F0 判据自检：同一个 rustfmt 对一份没格式化的夹具必须判红，对格式化好的必须判绿', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'yeli-rustfmt-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const bad = join(dir, 'bad.rs')
  const good = join(dir, 'good.rs')
  writeFileSync(bad, 'fn main( ){let x=1;println!("{}",x)}\n')
  writeFileSync(good, 'fn main() {\n    let x = 1;\n    println!("{}", x)\n}\n')
  const rb = run('rustfmt', ['--edition', '2021', '--check', bad], dir)
  const why = missing(rb, 'rustfmt')
  assert.equal(why, '', why)
  assert.notEqual(rb.status, 0, '没格式化的夹具 rustfmt --check 却判绿 ⇒ F1 的绿不能信')
  const rg = run('rustfmt', ['--edition', '2021', '--check', good], dir)
  assert.equal(rg.status, 0, `格式化好的夹具被判红（${rg.stdout}${rg.stderr}）⇒ F1 会诬红`)
})
