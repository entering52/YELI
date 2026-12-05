// scripts/css-conflict-probe.mjs — 浏览器里的跨文件样式冲突探针（dev 工具，不参与任何测试）
//
// 用途：回答"这个元素的这个属性，究竟是哪份文件在说了算"。静态扫 CSS 判不出来 ——
// 同名类不等于同一个元素（`评审 §7.19/§7.21` 那轮粗筛给过 299 个"冲突"，绝大多数是
// `:not()` 与修饰类共现造成的假阳性）。这里改成在**真渲染的 DOM** 上逐规则跑
// `el.matches(selectorText)`，只有真会命中的规则才进比较，再按 (特异度, 后到) 判赢家。
//
// 报的是一类具体的坑：元素**自己组件**写的声明（选择器带该元素的 `data-v-*`）被**别处**
// 的规则吃掉 —— 尤其是 `SettingsView.vue` 那个非 scoped 的共享块（213 条选择器实例里
// 205 条没命名空间，含裸 `input/select/textarea/svg`）。
//
// 怎么用（vite dev 起着就行，不需要真开 Tauri 窗口）：
//   1) `npm run dev`
//   2) 浏览器打开 http://localhost:1420 ，先装一个 `window.__TAURI_INTERNALS__` 桩
//      （`metadata.currentWindow.label` 决定挂哪个视图；`invoke` 对 `plugin:event|listen`
//      回自增 id、其余回 null）—— 与 `docs/review/2026-09-25/architecture-review.md` §7.20 同配方
//   3) 控制台里 `import('/scripts/css-conflict-probe.mjs').then(m => console.table(JSON.parse(m.default()).rows))`
//   4) 换标签页/换主题后重复调用 `m.default()`，把 rows 累起来看（探针每次只看当前 DOM）
//
// ⚠️ 覆盖度上限：桩的 `invoke` 回 null ⇒ 数据驱动的面板渲染不出内容，"没报冲突"不等于
//    "没有冲突"，只等于"在当前可达的 DOM 里没有"。别拿它当全量证明。
const WATCH = new Set(['color', 'background-color', 'background', 'border-radius', 'border-color', 'padding', 'margin', 'font-size', 'font-weight', 'z-index', 'display', 'box-shadow', 'backdrop-filter', '-webkit-backdrop-filter', 'opacity', 'gap', 'transition']);

function collectRules() {
  const rules = [];
  let order = 0;
  for (const sheet of document.styleSheets) {
    let list;
    try { list = sheet.cssRules; } catch (e) { continue; } // 跨域表读不到，跳过（不静默当成"没有规则"：见返回里的 sheets 计数）
    const raw = (sheet.ownerNode && sheet.ownerNode.dataset && sheet.ownerNode.dataset.viteDevId) || sheet.href || '?';
    const short = raw.replace(/^.*[/\\]/, '').replace(/\?.*$/, '');
    const walk = (rl, cond) => {
      for (const r of rl) {
        if (r.type === 1 && r.selectorText && r.style) {
          const decls = {};
          for (let i = 0; i < r.style.length; i += 1) {
            const p = r.style[i].trim();
            if (WATCH.has(p)) { const v = r.style.getPropertyValue(p).trim(); if (v) decls[p] = v; }
          }
          if (Object.keys(decls).length) rules.push({ file: short, sel: r.selectorText, decls, order, cond });
          order += 1;
        } else if (r.cssRules) walk(r.cssRules, r.conditionText || (r.media ? r.media.mediaText : cond));
      }
    };
    walk(list, null);
  }
  return rules;
}

function specOf(sel) {
  let best = 0;
  for (const one of sel.split(',')) {
    const s = one.trim();
    const ids = (s.match(/#[A-Za-z][\w-]*/g) || []).length;
    const st = s.replace(/::[\w-]+/g, '');
    const cls = (st.match(/\.[A-Za-z][\w-]*/g) || []).length + (st.match(/\[[^\]]+\]/g) || []).length + (st.match(/:(?!:)[a-zA-Z][\w-]*/g) || []).length;
    const typ = (s.match(/(^|[\s>+~])[a-zA-Z][\w-]*/g) || []).length;
    best = Math.max(best, ids * 10000 + cls * 100 + typ);
  }
  return best;
}

function idsOf(sel) { const o = []; const re = /\[data-v-([0-9a-f]+)\]/g; let m; while ((m = re.exec(sel))) o.push(m[1]); return o; }

export default function run() {
  const rules = collectRules();
  const els = [];
  for (const e of document.querySelectorAll('*')) { const r = e.getBoundingClientRect(); if (r.width > 1 && r.height > 1) els.push(e); }
  const idx = new Map();
  for (const e of els) for (const c of e.classList) { if (!idx.has(c)) idx.set(c, []); idx.get(c).push(e); }
  const byEl = new Map();
  let hits = 0;
  for (const r of rules) {
    const sels = r.sel.split(',').map((x) => x.trim()).filter(Boolean);
    const cands = new Set();
    for (const s of sels) {
      const parts = s.split(/[\s>+~]+/);
      const cl = (parts[parts.length - 1].match(/\.-?[_a-zA-Z][\w-]*/g) || []).map((x) => x.slice(1));
      const key = cl.length ? cl[cl.length - 1] : null;
      if (key && idx.has(key)) for (const e of idx.get(key)) cands.add(e); // 用主体类名预筛，再交给 matches() 定生死
    }
    if (!cands.size) continue;
    for (const e of cands) {
      let ok = false;
      for (const s of sels) { try { if (e.matches(s)) { ok = true; break; } } catch (err) { continue; } }
      if (!ok) continue;
      hits += 1;
      if (!byEl.has(e)) byEl.set(e, new Map());
      const mm = byEl.get(e);
      for (const p of Object.keys(r.decls)) {
        if (!mm.has(p)) mm.set(p, []);
        mm.get(p).push({ file: r.file, sel: r.sel, v: r.decls[p], order: r.order, spec: specOf(r.sel), ids: idsOf(r.sel), cond: r.cond });
      }
    }
  }
  const out = [];
  for (const [e, mm] of byEl) {
    const own = [];
    for (const a of e.attributes) if (a.name.indexOf('data-v-') === 0) own.push(a.name.slice(7));
    const cs = getComputedStyle(e);
    for (const [p, list] of mm) {
      const sig = new Set(list.map((x) => [x.file, x.v].join('::')));
      if (sig.size < 2) continue;
      const win = list.slice().sort((a, b) => (b.spec - a.spec) || (b.order - a.order))[0];
      for (const l of list) {
        if (l === win || l.v === win.v) continue;
        const loserOwnsElement = l.ids.length > 0 && l.ids.some((i) => own.indexOf(i) >= 0);
        const winnerForeign = !(win.ids.length > 0 && win.ids.some((i) => own.indexOf(i) >= 0));
        if (!(loserOwnsElement && winnerForeign)) continue;
        const cls = typeof e.className === 'string' && e.className.trim() ? '.' + e.className.trim().split(/\s+/).slice(0, 3).join('.') : '';
        out.push({
          el: e.tagName.toLowerCase() + cls, prop: p,
          ownFile: l.file, ownSel: l.sel.slice(0, 48), ownVal: l.v.slice(0, 26), ownSpec: l.spec,
          byFile: win.file, bySel: win.sel.slice(0, 48), byVal: win.v.slice(0, 26), bySpec: win.spec,
          computed: String(cs[p] || '').slice(0, 26), inMedia: !!win.cond,
        });
      }
    }
  }
  const dedup = new Map();
  for (const x of out) {
    const k = [x.ownFile, x.prop, x.ownSel, x.byFile, x.bySel].join('|');
    if (dedup.has(k)) dedup.get(k).n += 1; else dedup.set(k, { ...x, n: 1 });
  }
  return JSON.stringify({ sheets: document.styleSheets.length, rules: rules.length, visibleEls: els.length, matches: hits, conflicts: dedup.size, rows: [...dedup.values()] });
}
