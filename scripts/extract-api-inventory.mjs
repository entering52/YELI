// 提取 Rust / TS 公开 API 清单（函数、结构体、trait、接口）及其文档注释，
// 输出 markdown 骨架供 repo 文档生成使用。仅读取，不修改源码。
import fs from 'node:fs';
import path from 'node:path';

const ROOTS = [
  { dir: 'src-tauri/src', lang: 'rust' },
  { dir: 'src-tauri/crates/yeli-core/src', lang: 'rust' },
  { dir: 'src-tauri/crates/yeli-protocol/src', lang: 'rust' },
  { dir: 'src/api', lang: 'ts' },
  { dir: 'src/core', lang: 'ts' },
  { dir: 'src/composables', lang: 'ts' },
  { dir: 'src/stores', lang: 'ts' },
];

const base = path.resolve(import.meta.dirname, '..');

function walk(dir, out = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p, out);
    else if (/\.(rs|ts|vue)$/.test(e.name)) out.push(p);
  }
  return out;
}

function extractRust(text) {
  const lines = text.split('\n');
  const items = [];
  let doc = [];
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (/^\s*\/\/\/\s?/.test(l)) { doc.push(l.replace(/^\s*\/\/\/\s?/, '')); continue; }
    const m = l.match(/^\s*pub\s+(?:async\s+)?fn\s+(\w+)/)
      || l.match(/^\s*pub\s+struct\s+(\w+)/)
      || l.match(/^\s*pub\s+enum\s+(\w+)/)
      || l.match(/^\s*pub\s+trait\s+(\w+)/);
    if (m) {
      // 找签名：合并后续行直到 { 或 ;
      let sig = l.trim();
      let j = i;
      while (![{ '{': 1 }, { ';': 1 }].some(o => Object.keys(o)[0] === sig[sig.length - 1]) && j < i + 6 && j < lines.length - 1) {
        sig += ' ' + lines[++j].trim();
      }
      sig = sig.replace(/\s+/g, ' ').replace(/ \{.*/, '').replace(/;$/, '');
      if (sig.length > 160) sig = sig.slice(0, 160) + '…';
      items.push({ name: m[1], kind: l.includes('fn ') ? 'fn' : l.includes('struct') ? 'struct' : l.includes('enum') ? 'enum' : 'trait', sig, doc: doc.join(' '), line: i + 1 });
    }
    if (!/^\s*\/\/\//.test(l)) doc = [];
  }
  return items;
}

function extractTs(text) {
  const items = [];
  const lines = text.split('\n');
  let doc = [];
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (/^\s*(?:\*|\/\*\*)/.test(l) || /^\s*\/\/\s?/.test(l)) { doc.push(l.replace(/^\s*(?:\*|\/\*\*|\/\/)\s?/, '').replace(/\*\//, '')); continue; }
    const m = l.match(/^\s*export\s+(?:async\s+)?function\s+(\w+)/)
      || l.match(/^\s*export\s+const\s+(\w+)\s*[:=]/)
      || l.match(/^\s*export\s+class\s+(\w+)/)
      || l.match(/^\s*export\s+interface\s+(\w+)/)
      || l.match(/^\s*export\s+type\s+(\w+)/);
    if (m) {
      let sig = l.trim();
      if (sig.length > 160) sig = sig.slice(0, 160) + '…';
      items.push({ name: m[1], kind: /function/.test(l) ? 'fn' : /class/.test(l) ? 'class' : /interface/.test(l) ? 'iface' : /type /.test(l) ? 'type' : 'const', sig, doc: doc.join(' '), line: i + 1 });
    }
    doc = [];
  }
  return items;
}

let out = [
  '> **生成物，勿手改**：本文件由 `node scripts/extract-api-inventory.mjs` 全量覆写；表里"行"列是**生成那一刻**的源码行号，源码一动就会漂。',
  '> 想知道这份有多旧：`git log -1 --format=\'%h %ad\' --date=short -- docs/api-inventory.md`。要现状就重新生成，别引用这里的行号。',
];
for (const root of ROOTS) {
  const dir = path.join(base, root.dir);
  if (!fs.existsSync(dir)) continue;
  const files = walk(dir).sort();
  out.push(`\n# ${root.dir}\n`);
  for (const f of files) {
    const text = fs.readFileSync(f, 'utf8');
    const items = root.lang === 'rust' ? extractRust(text) : extractTs(text);
    if (!items.length) continue;
    const rel = path.relative(base, f).replace(/\\/g, '/');
    out.push(`\n## ${rel} (${items.length} 项)\n`);
    out.push('| 类型 | 名称 | 签名 | 文档注释 | 行 |');
    out.push('|------|------|------|----------|----|');
    for (const it of items) {
      out.push(`| ${it.kind} | \`${it.name}\` | \`${it.sig.replace(/\|/g, '\\|')}\` | ${it.doc.replace(/\|/g, '\\|').slice(0, 200)} | ${it.line} |`);
    }
  }
}
fs.writeFileSync(path.join(base, 'docs', 'api-inventory.md'), out.join('\n'), 'utf8');
console.log('written docs/api-inventory.md');
