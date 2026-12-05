// Tauri beforeBuildCommand 的打包步骤：只把轻量 Node 桥（bridge + runners + manifests + node 二进制）
// copy 覆盖到 resources/delegation-runtime。**零 npm 依赖、不 npm ci、不打包 node_modules/SDK/vendor**——
// 四个编程 agent 一律走用户本机安装的 CLI（runner 内 spawn）。
// 刻意不清空输出目录：历史遗留的 node_modules（约 1.7G）留在磁盘但不进 bundle
// （tauri.conf.json resources 用白名单逐条列出，见该文件），避免广删用户资源。
import { copyFile, cp, mkdir } from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const source = path.join(root, 'scripts', 'delegation-sdk')
const output = path.join(root, 'src-tauri', 'resources', 'delegation-runtime')

await mkdir(path.join(output, 'runners'), { recursive: true })
await cp(path.join(source, 'bridge.mjs'), path.join(output, 'bridge.mjs'))
await cp(path.join(source, 'runners'), path.join(output, 'runners'), { recursive: true })
await cp(path.join(source, 'package.json'), path.join(output, 'package.json'))
await cp(path.join(source, 'package-lock.json'), path.join(output, 'package-lock.json'))
await copyFile(process.execPath, path.join(output, path.basename(process.execPath)))
console.log(`CLI 委托运行时已准备（零 SDK 依赖）：${output}`)