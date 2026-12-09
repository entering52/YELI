// scripts/ensure-bindings-stub.js
// 首次 clone 后 cargo build 前，bindings/ 目录不存在。
// 此脚本创建最小 stub，防止 vue-tsc --noEmit 报 "Cannot find module"。
const fs = require('fs');
const path = require('path');

const bindingsDir = path.join(__dirname, '..', 'src-tauri', 'bindings');
if (!fs.existsSync(bindingsDir)) {
  fs.mkdirSync(bindingsDir, { recursive: true });
}

// Stub 格式对齐 ts-rs v10 实际输出（export type 别名，snake_case 枚举值）
const files = {
  'DelegationStatus.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
export type DelegationStatus = "success" | "failure" | "timeout" | "cancelled";
`,
  'ChangeType.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
export type ChangeType = "created" | "modified" | "deleted";
`,
  'FileChange.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
import type { ChangeType } from "./ChangeType";

export type FileChange = { path: string, change_type: ChangeType, };
`,
  'TaskBriefing.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
export type TaskBriefing = {
  task_id: string,
  session_id: string,
  objective: string,
  context_excerpt: string,
  workspace_root: string,
  forbidden_paths: Array<string>,
  timeout_secs: number,
  adapter_cmd: string | null,
  read_only: boolean,
};
`,
  'DelegationResult.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
import type { DelegationStatus } from "./DelegationStatus";
import type { FileChange } from "./FileChange";

export type DelegationResult = {
  status: DelegationStatus,
  summary: string,
  file_changes: Array<FileChange>,
  errors: Array<string>,
  raw_log_path: string | null,
  boundary_violations: Array<string>,
};
`,
  'ExternalTaskHandle.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
export type ExternalTaskHandle = {
  task_id: string,
  adapter_name: string,
  session_id: string,
  started_at: number,
};
`,
  'TaskStatusEvent.ts': `// Stub — run \`cargo run --bin export_bindings\` to generate real types.
import type { DelegationResult } from "./DelegationResult";

export type TaskStatusEvent = {
  task_id: string,
  adapter_name: string,
  session_id: string,
  status: string,
  summary: string | null,
  result: DelegationResult | null,
};
`,
};

// 只补缺失的 stub，绝不覆盖已存在的文件：
// `cargo run --bin export_bindings` 生成的是权威类型（含 ACP 委托契约 TaskBriefing /
// DelegationResult 等），而本脚本里是手抄副本。`npm run build` 每次都会先跑本脚本，
// 无条件写入会把真实生成结果覆盖成手抄本 —— 前端于是对着过期契约做类型检查，
// Rust 侧改字段名/单位时 vue-tsc 不会报错。
let created = 0;
let skipped = 0;
for (const [name, content] of Object.entries(files)) {
  const target = path.join(bindingsDir, name);
  if (fs.existsSync(target)) {
    skipped++;
    continue;
  }
  fs.writeFileSync(target, content);
  created++;
}

if (created > 0) {
  console.log(`✅ bindings stubs created: ${created}（已存在 ${skipped} 个保持不动）`);
  console.log('   ⚠️ stub 是手抄副本，类型检查不等于校验真实契约。请跑 `npm run codegen` 生成权威类型。');
} else {
  console.log(`✅ bindings 已就绪（${skipped} 个均为真实生成，未写入任何 stub）`);
}
