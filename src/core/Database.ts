import Database from '@tauri-apps/plugin-sql';
import { appDataDir, join } from '@tauri-apps/api/path';
import { getFileSystem } from '@/core/fs';
import { getErrorMessage } from '@/core/errors';
import { LEGACY_MEMORY_DB_FILE } from '@/core/legacyDb';
import {
  MERGE_STATE_TABLE,
  MERGE_STATE_DDL,
  MERGE_COPY_TABLES,
  MERGE_TARGET_DDL,
  CHAT_HISTORY_DDL,
  SCHEMA_VERSION_DDL,
  COPY_CHUNK_SIZE,
  buildBackupName,
  inferFillValueByType,
} from '@/core/dbMerge';

let db: Database | null = null;
let dbPromise: Promise<void> | null = null;

// ─── 双库合并（一次性数据搬迁: yeli_memory.db → data/yeli.db）──────
// 背景: 前端 SQL 连接原本指向独立文件 yeli_memory.db，后端 anima 使用
// app_data_dir()/data/yeli.db。为合并为单文件，前端连接改指 data/yeli.db，
// 并把旧库全部业务表以 INSERT OR IGNORE（保留主键）并入新库。
// 全部配置（MERGE_COPY_TABLES / MERGE_TARGET_DDL / 标记表 DDL / 备份命名）
// 的唯一真相来源在 src/core/dbMerge.ts —— 升级路径测试 scripts/*.test.mjs
// 引用同一份配置，禁止在本文件复制粘贴。
// 幂等守卫: _yeli_merge_state 标记表 + 全部 INSERT OR IGNORE。
// 多窗口并发安全: 每窗口 JS 上下文独立，可能同时执行搬迁；由于写入全部
// 幂等（INSERT OR IGNORE 保留主键），重复执行结果一致；
// 备份 rename 仅一个成功，另一个失败仅告警。
// 失败兜底: 任一表复制失败则 不写标记、不重命名旧库，下次启动自动重试
// （已复制行被 OR IGNORE 跳过），绝无数据丢失，也不会白屏。

// ─── 启动耗时埋点（performance.now 计时，纯观测不改行为）──────────
// ensureMerged 各阶段耗时：合并完成/失败/跳过时输出结构化日志
//（console.log，随 useConsole 劫持进入 console-room / BROADCAST_LOG）。
// 埋点不改变任何返回值/控制流，仅附加计时与行数统计，供启动耗时审计。

interface MergeTableTiming {
  name: string
  rows: number
  ms: number
  ok: boolean
}

interface MergeTimingReport {
  outcome: 'merged' | 'no-legacy' | 'already-merged' | 'empty-legacy' | 'copy-failed' | 'rebuild-failed'
  totalMs: number
  probeMs: number
  stateMs: number
  ddlMs: number
  openLegacyMs: number
  copyMs: number
  tables: MergeTableTiming[]
  copiedRows: number
  ftsRebuildMs: number
  markerMs: number
  backupMs: number
}

function newMergeTimingReport(outcome: MergeTimingReport['outcome']): MergeTimingReport {
  return {
    outcome, totalMs: 0, probeMs: 0, stateMs: 0, ddlMs: 0, openLegacyMs: 0, copyMs: 0,
    tables: [], copiedRows: 0,
    ftsRebuildMs: 0,
    markerMs: 0, backupMs: 0,
  }
}


function logMergeTiming(r: MergeTimingReport): void {
  const tables = r.tables.map(t => `${t.name}=${t.rows}${t.ok ? '' : '(fail)'}`).join(',')
  console.log(
    `[DB][timing] ensureMerged outcome=${r.outcome} total=${r.totalMs.toFixed(1)}ms ` +
    `probe=${r.probeMs.toFixed(1)}ms state=${r.stateMs.toFixed(1)}ms ddl=${r.ddlMs.toFixed(1)}ms ` +
    `openLegacy=${r.openLegacyMs.toFixed(1)}ms copy=${r.copyMs.toFixed(1)}ms ` +
    `tables=${r.tables.length}/${r.copiedRows}rows [${tables}] ` +
    `ftsRebuild=${r.ftsRebuildMs.toFixed(1)}ms ` +
    `marker=${r.markerMs.toFixed(1)}ms backup=${r.backupMs.toFixed(1)}ms`
  )
}

export const getDB = async (): Promise<Database> => {
  if (db) return db;
  if (!dbPromise) {
    dbPromise = initDatabase().then(() => {});
  }
  await dbPromise;
  return db!;
};

/**
 * 初始化前端数据库连接（单例，幂等）。
 * 目标: app_data_dir()/data/yeli.db —— 与后端 anima 共用同一文件。
 * 启动顺序: 先加载目标库，再执行一次性搬迁 ensureMerged，最后对外暴露。
 */
async function initDatabase(): Promise<void> {
  const t0 = performance.now();
  const appData = await appDataDir();
  const dataDir = await join(appData, 'data');
  const targetPath = await join(dataDir, 'yeli.db');

  // data/ 由 Rust 侧 AnimaState::new 在 setup 阶段 create_dir_all（anima/commands.rs），
  // 打开 DB 时必然已存在。前端不得自行 mkdir：capabilities 的 fs scope 显式 deny
  // $APPDATA/data（DB 只经 sql 插件访问），该调用每次启动都必被拒。
  // 回归锚：tests/unit/core/dbInitNoForbiddenMkdir.test.ts。

  const tLoad = performance.now();
  // 连接串不带任何查询参数 —— 重要约束（2aa295f 曾加参数导致 load 恒失败，十四轮修复）：
  // - sqlx-sqlite 0.8 URL 查询参数白名单只有 mode/cache/immutable/vfs（parse.rs:103-108），
  //   追加 busy_timeout/journal_mode 等未知参数会抛 "unknown query parameter" → load 直接报错。
  // - busy_timeout 默认值即 5s（sqlx-sqlite mod.rs:195），无需显式声明。
  // - journal_mode=wal 是 SQLite 文件级持久属性，后端 rusqlite/sqlx 已设为 WAL，
  //   前端连接继承文件状态，重复设置既无效也无必要。
  const targetPool = await Database.load(`sqlite:${targetPath}`);
  const loadMs = performance.now() - tLoad;

  const tMerge = performance.now();
  await ensureMerged(targetPool);
  const mergeMs = performance.now() - tMerge;

  db = targetPool;

  console.log(
    `[DB][timing] initDatabase total=${(performance.now() - t0).toFixed(1)}ms ` +
    `load=${loadMs.toFixed(1)}ms ensureMerged=${mergeMs.toFixed(1)}ms`
  );
}

/**
 * 一次性数据搬迁: 旧 yeli_memory.db → 目标 data/yeli.db。
 * 幂等 + 多窗口并发安全；失败不写标记，下次启动自动重试。
 * @param targetPool 目标库连接（即本窗口后续使用的连接）
 */
async function ensureMerged(targetPool: Database): Promise<void> {
  const tTotal = performance.now();
  const timing = newMergeTimingReport('merged');
  const fs = getFileSystem();
  const appData = await appDataDir();
  const legacyPath = await join(appData, LEGACY_MEMORY_DB_FILE);

  // 存在性探测。部分窗口（console-room/agent-space）fs 作用域仅含 $APPLOG，
  // 对 $APPDATA 下旧库的 exists 会被拒绝而抛错 —— 此时回退到 SQLite 探测
  // （打开不存在的文件会新建空库，由下方 sqlite_master 探测兜底跳过）。
  // P0-① 语义保留（2026-09-23 更新）: fs.exists 抛错 = 本窗口无 $APPDATA fs 读
  // 权限的可靠信号（scope 权限拒绝，而非「文件确实不存在」）；fs.exists 返回
  // false 才是「文件确实不存在」。文件记忆索引退役后 fsRestricted 已无下游
  // 消费者（原消费方 memory_fts 回填已删除），但该判据仍是本函数区分两种
  // 「探测不到」的唯一依据，故保留并打进日志。
  const tProbe = performance.now();
  let legacyExists = false;
  let fsRestricted = false;
  try {
    legacyExists = await fs.exists(legacyPath);
  } catch (e) {
    fsRestricted = true;
    console.warn(`[DB] ensureMerged: fs stat denied/errored, will probe via sqlite (fsRestricted=${fsRestricted}):`, getErrorMessage(e));
    legacyExists = true;
  }
  timing.probeMs = performance.now() - tProbe;
  if (!legacyExists) {
    timing.outcome = 'no-legacy';
    timing.totalMs = performance.now() - tTotal;
    logMergeTiming(timing);
    return; // 无旧库，无需搬迁
  }

  // 幂等守卫: 标记表（建表/查询失败 → 记 copy-failed 早退，下次启动重试；
  // 绝不异常上抛 —— 否则 dbPromise 永久 rejected → 该窗口 DB 全断）
  const tState = performance.now();
  let stateRows: { merged: number }[];
  try {
    await targetPool.execute(MERGE_STATE_DDL);
    stateRows = await targetPool.select<{ merged: number }[]>(
      `SELECT EXISTS(SELECT 1 FROM ${MERGE_STATE_TABLE} WHERE id = 1) AS merged`
    );
  } catch (e) {
    console.error('[DB] ensureMerged: merge state DDL failed, will retry on next launch:', getErrorMessage(e));
    timing.stateMs = performance.now() - tState;
    timing.outcome = 'copy-failed';
    timing.totalMs = performance.now() - tTotal;
    logMergeTiming(timing);
    return;
  }
  timing.stateMs = performance.now() - tState;
  if (stateRows[0]?.merged === 1) {
    // #10 历史 P2: rename 失败后旧库仍以 yeli_memory.db 常驻，此分支曾「永不补
    // rename」→ 旧文件永久占空间。现补一次 best-effort rename（幂等；再失败只 warn，
    // 下次启动重试；绝不删除旧文件）。
    try {
      const staleExists = await fs.exists(legacyPath);
      if (staleExists) {
        const backupPath = await join(appData, buildBackupName(Date.now()));
        await fs.rename(legacyPath, backupPath);
        console.log(`[DB] legacy database backed up (deferred): ${backupPath}`);
      }
    } catch (e) {
      console.warn('[DB] deferred legacy backup rename failed (kept in place):', getErrorMessage(e));
    }
    timing.outcome = 'already-merged';
    timing.totalMs = performance.now() - tTotal;
    logMergeTiming(timing);
    return; // 已合并过（rename 失败时旧库仍在，保留作备份）
  }

  // 建目标表（幂等; FTS5 不可用等 DDL 失败仅告警，不阻断数据复制）
  const tDdl = performance.now();
  for (const ddl of MERGE_TARGET_DDL) {
    try {
      await targetPool.execute(ddl);
    } catch (e) {
      console.warn('[DB] ensureMerged DDL failed:', getErrorMessage(e));
    }
  }
  timing.ddlMs = performance.now() - tDdl;

  // 复制数据
  let allCopied = true;
  let legacyPool: Database | null = null;
  try {
    const tOpen = performance.now();
    legacyPool = await Database.load(`sqlite:${legacyPath}`);
    timing.openLegacyMs = performance.now() - tOpen;

    // 探测: 旧库是否含任何待迁移表（若文件本不存在，sqlite 会新建空库 → 无表 → 跳过）
    const probePlaceholders = MERGE_COPY_TABLES.map(() => '?').join(', ');
    const probeRows = await legacyPool.select<{ n: number }[]>(
      `SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name IN (${probePlaceholders})`,
      MERGE_COPY_TABLES
    );
    if (probeRows[0]?.n === 0) {
      // 空库（无任何前端表）—— 无数据可迁移；保留文件不动
      console.log('[DB] merge: legacy database has no frontend tables, nothing to migrate');
      timing.outcome = 'empty-legacy';
      timing.totalMs = performance.now() - tTotal;
      logMergeTiming(timing);
      return;
    }

    const tCopy = performance.now();
    for (const table of MERGE_COPY_TABLES) {
      const ok = await copyTable(legacyPool, targetPool, table, timing);
      if (!ok) allCopied = false;
    }
    timing.copyMs = performance.now() - tCopy;
    timing.copiedRows = timing.tables.reduce((s, t) => s + (t.ok ? t.rows : 0), 0);
  } catch (e) {
    console.error('[DB] ensureMerged: failed to open legacy database:', getErrorMessage(e));
    allCopied = false;
  } finally {
    if (legacyPool) {
      // 必须传具体 db 名：vendor close 无参时关闭**所有**池（含 targetPool）
      try { await legacyPool.close(`sqlite:${legacyPath}`); } catch (closeErr) { console.warn('[DB] 关闭旧库连接池失败，文件句柄/锁可能残留:', closeErr); }
    }
  }

  if (!allCopied) {
    // 失败兜底: 不写标记、不重命名 —— 下次启动自动重试，无数据丢失
    console.error('[DB] ensureMerged: some tables failed to copy; retry on next launch');
    timing.outcome = 'copy-failed';
    timing.totalMs = performance.now() - tTotal;
    logMergeTiming(timing);
    return;
  }

  // history_fts_idx 重建段已删除（2026-09-23，裁决 D3）：两张表连同其 DDL 段
  // 已从 MERGE_TARGET_DDL 移除 ⇒ 该分支恒走"表不存在"的告警路径，是死代码，
  // 且那行告警措辞会误导排查。合并后的索引一致性由 Rust 侧
  // `chat_history_fts`（external-content + trigram + 触发器）自行保证。

  // memory_fts 回填已随文件记忆索引整链退役（2026-09-23，裁决 D3）——原
  // 「从 memory_meta 读磁盘 body 逐行 INSERT(rowid, body)」及三态
  // (complete / incomplete-fs / incomplete-other) 与 resetMemoryIndex 全部删除；
  // 对话全量记录的检索索引改由 Rust 侧 chat_history_fts（触发器自动维护）承担，
  // 前端不再持有任何 FTS 索引的建表/回填/重置职责。

  // 写合并标记（无兜底时：失败 → 异常上抛 → dbPromise 永久 rejected → 窗口 DB 全断）。
  // 修复：try/catch 包裹；失败不写标记 → 下次启动重试补标，已复制数据不丢（INSERT OR IGNORE 幂等）。
  const tMarker = performance.now();
  const now = Date.now();
  let markerOk = false;
  try {
    await targetPool.execute(
      `INSERT OR REPLACE INTO ${MERGE_STATE_TABLE} (id, merged_at, source_db) VALUES (1, $1, $2)`,
      [now, legacyPath]
    );
    markerOk = true;
  } catch (e) {
    console.error('[DB] ensureMerged: merge marker write failed, will retry on next launch:', getErrorMessage(e));
  }
  timing.markerMs = performance.now() - tMarker;

  if (!markerOk) {
    timing.outcome = 'copy-failed';
    timing.totalMs = performance.now() - tTotal;
    logMergeTiming(timing);
    return; // 不写标记 = 下次启动重试补标；不 rename 旧库（保留原位待重试）
  }

  // 备份旧库: 重命名为 yeli_memory.db.bak-<timestamp>（best-effort; 绝不删除）
  const tBackup = performance.now();
  const backupPath = await join(appData, buildBackupName(now));
  try {
    await fs.rename(legacyPath, backupPath);
    console.log(`[DB] legacy database backed up: ${backupPath}`);
  } catch (e) {
    console.warn('[DB] legacy backup rename failed (kept in place):', getErrorMessage(e));
  }
  timing.backupMs = performance.now() - tBackup;

  timing.totalMs = performance.now() - tTotal;
  logMergeTiming(timing);
}

/**
 * 将旧库某表整体复制到目标库。
 * 采用显式列名 + INSERT OR IGNORE（保留主键, 幂等），分批多值插入减少 IPC。
 * 旧库无此表 → 跳过（返回 true）；复制失败 → 返回 false。
 * 目标表缺失（DDL 失败 → PRAGMA 返回空）且旧库有行 → 返回 false（fail-fast 触发外层重试，绝不静默跳过）。
 * P0-②: SELECT 失败先查 sqlite_master 区分「表缺失」vs「表损坏」。
 * P0-③: 目标「NOT NULL 且无 DEFAULT」列的值若为 NULL → 按类型补默认，防止
 *        OR IGNORE 静默吞掉整行。
 */
async function copyTable(
  legacyPool: Database,
  targetPool: Database,
  table: string,
  timing?: MergeTimingReport
): Promise<boolean> {
  const t0 = performance.now();
  const record = (ok: boolean, rows: number) => {
    timing?.tables.push({ name: table, rows, ms: performance.now() - t0, ok });
  };
  let rows: Record<string, unknown>[];
  try {
    rows = await legacyPool.select(`SELECT * FROM ${table}`);
  } catch (e) {
    // P0-②: 旧实现一律当作「表不存在」→ 跳过 → 整表静默丢弃 + 合并仍写标记 →
    // 永久丢失。现在 SELECT 失败先查 legacy 库 sqlite_master 确认表是否真的存在：
    //   表确实不存在 → 跳过（return true）；
    //   表存在但 SELECT 抛错 → 表损坏/IO 错 → return false（触发外层不写标记，
    //   下次启动重试），并在日志说明是损坏而非缺失。
    let tableExistsInLegacy = false;
    try {
      const probe = await legacyPool.select<{ n: number }[]>(
        `SELECT COUNT(*) AS n FROM sqlite_master WHERE type IN ('table','view') AND name = $1`,
        [table]
      );
      tableExistsInLegacy = (probe[0]?.n ?? 0) > 0;
    } catch (probeErr) {
      // sqlite_master 自身也查不了 → 无法判定表缺失，fail-fast 让外层重试
      console.error(`[DB] merge: sqlite_master probe failed for legacy table ${table}; fail-fast:`, getErrorMessage(probeErr));
      record(false, 0);
      return false;
    }
    if (tableExistsInLegacy) {
      console.error(`[DB] merge: legacy table ${table} EXISTS but SELECT failed (corrupt/IO); fail-fast for retry:`, getErrorMessage(e));
      record(false, 0);
      return false;
    }
    console.log(`[DB] merge: legacy table ${table} not found, skipping`);
    record(true, 0);
    return true;
  }
  if (rows.length === 0) {
    record(true, 0);
    return true;
  }

  // 只插「旧库列 ∩ 目标库列」—— 防御旧版本 schema 漂移。
  // 旧库多出的列（目标库没有）若不过滤，INSERT 会报 no such column，
  // 而 OR IGNORE 不吞 schema 错误 → 每启动都重试且永不成功。
  // 目标库多出的列则由列默认值兜底。
  let targetCols: { name: string; type: string; notnull: number; dflt_value: string | null }[];
  try {
    targetCols = await targetPool.select<{ name: string; type: string; notnull: number; dflt_value: string | null }[]>(
      `PRAGMA table_info(${table})`
    );
  } catch (e) {
    console.error(`[DB] merge: PRAGMA table_info(${table}) failed:`, getErrorMessage(e));
    record(false, 0);
    return false;
  }

  // 目标表缺失（DDL 失败 → PRAGMA table_info 返回空数组）且旧库有行：
  // 绝不能静默跳过 —— 否则整表数据丢失 + 标记照写 + 旧库 rename → 永不重试。
  // 此处 rows.length > 0 已由上方 rows.length === 0 早退保证，故仅需判断 targetCols。
  if (targetCols.length === 0) {
    console.error(`[DB] merge: target table ${table} missing (DDL failed?); fail-fast for retry`);
    record(false, rows.length);
    return false;
  }

  const targetColNames = targetCols.map(c => c.name);
  const cols = Object.keys(rows[0]).filter(c => targetColNames.includes(c));
  if (cols.length === 0) {
    console.log(`[DB] merge: no common columns for ${table}, skipping`);
    record(true, 0);
    return true;
  }

  // P0-③: 目标「NOT NULL 且无 DEFAULT」列（notnull=1 且 dflt_value 为空），若旧库
  // 行值为 NULL → INSERT 违反 NOT NULL → OR IGNORE 静默吞掉整行（该行其他列数据
  // 也一起丢）。构造补默认映射: 构造 VALUES 时 null/undefined 按类型补默认
  // （TEXT→''，INTEGER/REAL→0，策略唯一真相来源 dbMerge.inferFillValueByType），
  // 保留 OR IGNORE 幂等（主键冲突仍忽略），只消除 NOT NULL 导致的静默吞行。
  const nnFill = new Map<string, string | number>();
  for (const c of targetCols) {
    if (c.notnull && c.dflt_value == null) {
      nnFill.set(c.name, inferFillValueByType(c.type));
    }
  }

  const placeholders = cols.map((_, i) => `$${i + 1}`).join(', ');

  // 分批多值插入: 每批 COPY_CHUNK_SIZE 行（约 600 个绑定变量，远低于 SQLITE_MAX_VARIABLE_NUMBER）
  let defaultsApplied = 0;
  const defaultCols = new Set<string>();
  try {
    for (let i = 0; i < rows.length; i += COPY_CHUNK_SIZE) {
      const chunk = rows.slice(i, i + COPY_CHUNK_SIZE);
      const valuePlaceholders = chunk.map(() => `(${placeholders})`).join(', ');
      const values: unknown[] = [];
      for (const row of chunk) {
        for (const c of cols) {
          const v = row[c];
          if (v === null || v === undefined) {
            const fill = nnFill.get(c);
            if (fill !== undefined) {
              values.push(fill);
              defaultsApplied++;
              defaultCols.add(c);
              continue;
            }
          }
          values.push(v);
        }
      }
      await targetPool.execute(
        `INSERT OR IGNORE INTO ${table} (${cols.join(', ')}) VALUES ${valuePlaceholders}`,
        values
      );
    }
    if (defaultsApplied > 0) {
      console.warn(
        `[DB] merge: copy ${table} filled ${defaultsApplied} NULL value(s) with defaults for NOT NULL no-default cols: ${[...defaultCols].join(', ')}`
      );
    }
    record(true, rows.length);
    return true;
  } catch (e) {
    console.error(`[DB] merge: copy ${table} failed:`, getErrorMessage(e));
    record(false, rows.length);
    return false;
  }
}

/**
 * 事务化列迁移（v1–v4 公共骨架）：BEGIN IMMEDIATE → 缺列则 ALTER → 复核列确实存在
 * → bump schema_version → COMMIT。任一步失败 → ROLLBACK 且不写版本号（下次启动重试）。
 *
 * BEGIN IMMEDIATE 的原因：与 Rust anima 的 with_immediate_tx 并发时，deferred BEGIN +
 * SELECT 读快照后升级写会撞 SQLITE_BUSY_SNAPSHOT；IMMEDIATE 从一开始就拿写锁避免快照冲突。
 * 写版本前复核列存在，防止 ALTER 静默失败却已 bump schema_version（列已存在时跳过 ALTER，
 * 与「duplicate column」catch 等价——合并目标 DDL 可能直接建成最终形态）。
 */
async function migrateChatHistoryColumn(
  instance: Database,
  version: number,
  column: string,
  alterDdl: string,
): Promise<boolean> {
  await instance.execute('BEGIN IMMEDIATE');
  try {
    const cols = await instance.select<{ name: string }[]>(`PRAGMA table_info('chat_history')`);
    if (!cols.some(c => c.name === column)) {
      await instance.execute(alterDdl);
    }
    const verified = await instance.select<{ name: string }[]>(`PRAGMA table_info('chat_history')`);
    if (!verified.some(c => c.name === column)) {
      throw new Error(`[DB] migration v${version}: ${column} column missing after ALTER`);
    }
    await instance.execute('INSERT OR REPLACE INTO schema_version (version) VALUES ($1)', [version]);
    await instance.execute('COMMIT');
    return true;
  } catch (e) {
    try { await instance.execute('ROLLBACK'); } catch (rbErr) { console.error('[DB] 回滚失败，该事务可能仍持有写锁（不要假定库此刻是干净的）:', rbErr); }
    console.error(`[DB] migration v${version} failed, schema_version NOT bumped, will retry next launch:`, e);
    return false;
  }
}

// chat_history 列迁移清单：version → { column, ALTER DDL, 说明 }
const CHAT_HISTORY_MIGRATIONS: ReadonlyArray<{ version: number; column: string; ddl: string }> = [
  // v1: 会话隔离（合并目标 DDL 可能已直接建成含 session_id 的形态，幂等跳过）
  { version: 1, column: 'session_id', ddl: `ALTER TABLE chat_history ADD COLUMN session_id TEXT DEFAULT 'default'` },
  // v2: 消息来源（local/im）
  { version: 2, column: 'source', ddl: `ALTER TABLE chat_history ADD COLUMN source TEXT DEFAULT 'local'` },
  // v3: 回合工具条目 JSON（ToolEntry[] 序列化，见 core/chatFlow.ts）——旧「文本+offset 切片」模型
  { version: 3, column: 'tool_entries', ddl: `ALTER TABLE chat_history ADD COLUMN tool_entries TEXT` },
  // v4: parts 消息模型（2026-08-15，text/tool/reasoning 按序）——取代 tool_entries 事后切片；旧列保留供旧数据转换
  { version: 4, column: 'parts', ddl: `ALTER TABLE chat_history ADD COLUMN parts TEXT` },
  // v5: 回合标识（2026-09-01 P1）——消息级分叉边界、与 rollout turn_id 对齐、ChatEntry.id 来源统一
  { version: 5, column: 'turn_id', ddl: `ALTER TABLE chat_history ADD COLUMN turn_id TEXT` },
  // v7: 回合归因 JSON（2026-09-23，裁决 D6-d）——{"model","provider","turn_kind","status"}，
  //     让全量记录知道「哪句话是哪个模型说的」+ 失败/取消回合的落库状态（D6-a）。
  //     ⚠️ 严禁写入 provider.api_key。列名/形状与 Rust 侧 chat_history.rs 一致。
  //     ⚠️ 版本号 7 与 TABLE_MIGRATIONS 的 v6/v8/v9 共用同一 schema_version 序号空间。
  { version: 7, column: 'meta', ddl: `ALTER TABLE chat_history ADD COLUMN meta TEXT` },
]

/**
 * 事务化**删表**迁移（v6，2026-09-22）：BEGIN IMMEDIATE → DROP 索引/表 IF EXISTS
 * → 复核表确已消失 → bump schema_version → COMMIT。任一步失败 → ROLLBACK 且不写版本号
 *（下次启动重试）。与 `migrateChatHistoryColumn` 同构：BEGIN IMMEDIATE 的理由相同
 *（避免与 Rust anima 的 with_immediate_tx 撞 SQLITE_BUSY_SNAPSHOT），只把「复核列存在」
 * 换成「复核表不存在」。
 */
async function migrateDropTable(
  instance: Database,
  version: number,
  table: string,
  indexes: string[],
): Promise<boolean> {
  await instance.execute('BEGIN IMMEDIATE');
  try {
    for (const idx of indexes) {
      await instance.execute(`DROP INDEX IF EXISTS ${idx}`);
    }
    await instance.execute(`DROP TABLE IF EXISTS ${table}`);
    const left = await instance.select<{ name: string }[]>(
      `SELECT name FROM sqlite_master WHERE type='table' AND name=$1`,
      [table],
    );
    if (left.length > 0) {
      throw new Error(`[DB] migration v${version}: table ${table} still present after DROP`);
    }
    await instance.execute('INSERT OR REPLACE INTO schema_version (version) VALUES ($1)', [version]);
    await instance.execute('COMMIT');
    return true;
  } catch (e) {
    try { await instance.execute('ROLLBACK'); } catch (rbErr) { console.error('[DB] 回滚失败，该事务可能仍持有写锁（不要假定库此刻是干净的）:', rbErr); }
    console.error(`[DB] migration v${version} failed, schema_version NOT bumped, will retry next launch:`, e);
    return false;
  }
}

// 表级迁移清单（与 CHAT_HISTORY_MIGRATIONS 共用同一 version 序号空间）
const TABLE_MIGRATIONS: ReadonlyArray<{ version: number; table: string; indexes: string[] }> = [
  // v6: 移除 athenaeum 的「角色记忆」表（2026-09-22）。记忆职责已由 Rust anima 全面接管
  //     （anima_memories 走 BGE 嵌入 + 五维召回）；该表实测**恒 0 行**——唯一写入点
  //     athenaeum.store() 在「先 search 命中才写」的下游，空库自锁，故 DROP 无损。
  { version: 6, table: 'character_memories', indexes: ['idx_cm_type', 'idx_cm_strength', 'idx_cm_created'] },
  // v8: 移除文件记忆索引的元数据表（2026-09-23，裁决 D3）。该表存 .md 全文原文
  //     （人设/角色私密内容）却因「一键清除数据」提前中断而清不掉 = 隐私残留；
  //     且实测**恒 0 行**（sqlite_sequence 无该表行 ⇒ 自建表以来从未 INSERT），
  //     DROP 无数据损失。索引整链退役后无任何读者。
  { version: 8, table: 'memory_meta', indexes: ['idx_memory_meta_scope'] },
  // v9: 移除文件记忆索引的 contentless FTS5 表（2026-09-23，裁决 D3）。形态结构性坏
  //     （unicode61 对中文召回由排版决定、snippet 恒 NULL、INSERT OR REPLACE 在
  //     contentless 上是 token 累加），实测 0 行。对话「全量记录」的检索索引改由
  //     Rust 侧 chat_history_fts（external-content + trigram + 触发器）承担。
  { version: 9, table: 'memory_fts', indexes: [] },
]

export async function initDB() {
  const instance = await getDB();
  if (!instance) { console.error('[DB] initDB failed: could not load database'); return; }

  try {
    // 建表 DDL 一律取自 dbMerge.ts（本文件顶部规则）：此前 chat_history / schema_version
    // 是仅有的两处本地副本，其中 chat_history 还停在 5 列旧形状（Rust 侧 11 列）。
    await instance.execute(CHAT_HISTORY_DDL);
    await instance.execute(SCHEMA_VERSION_DDL);

    let currentVersion = 0;
    try {
      const rows = await instance.select<{ version: number }[]>(
        `SELECT COALESCE(MAX(version), 0) AS version FROM schema_version`
      );
      if (rows.length > 0) currentVersion = rows[0].version;
    } catch {
      // schema_version table may be empty
    }

    for (const m of CHAT_HISTORY_MIGRATIONS) {
      if (currentVersion < m.version) {
        const ok = await migrateChatHistoryColumn(instance, m.version, m.column, m.ddl);
        if (!ok) return; // 失败即中止：版本号未 bump，下次启动重试
      }
    }

    for (const m of TABLE_MIGRATIONS) {
      if (currentVersion < m.version) {
        const ok = await migrateDropTable(instance, m.version, m.table, m.indexes);
        if (!ok) return;
      }
    }

    await instance.execute(`
      CREATE INDEX IF NOT EXISTS idx_session_id ON chat_history(session_id)
    `);

    // history_fts 子系统已裁撤（2026-08-24）：对话历史检索由 Rust history 工具直接
    // 查询 chat_history（tool_loop::execute_anima_history_tool），此前的
    // 前端 FTS 索引「启动回填 + 增量写死 + 无读取方」是纯开销——每次 hub 启动全量
    // 扫描补索引却无人查询。
    // 2026-09-23（裁决 D3）：history_fts / history_fts_idx 连同其 DDL 段已从
    // MERGE_COPY_TABLES / MERGE_TARGET_DDL 移除（活库中不存在的死条目，连同
    // evolution_candidate / memory_meta / memory_fts）。对话「全量记录」的检索
    // 索引改由 Rust 侧 chat_history_fts（external-content + trigram + 触发器）承担。
  } catch (e) {
    console.error('[DB] initDB schema setup failed:', e);
  }
}

export async function fetchHistory(limit: number = 50, sessionId: string = 'default') {
  const instance = await getDB();
  if (!instance) return [];

  try {
    return await instance.select<{id: number, role: string, content: string, tool_entries: string | null, parts: string | null, turn_id: string | null, created_at: string, source?: string}[]>(
      `SELECT id, role, content, tool_entries, parts, turn_id, created_at, source FROM (SELECT * FROM chat_history WHERE session_id = $1 ORDER BY id DESC LIMIT $2) ORDER BY id ASC`,
      [sessionId, limit]
    );
  } catch (e) {
    console.error('[DB] fetchHistory failed:', e);
    return [];
  }
}

/** 写成功正常返回（row id 可缺省）；DB 不可用/SQL 失败一律 reject，调用方不得继续启动回合。 */
export async function insertMessage(role: string, content: string, sessionId: string = 'default', source: string = 'local', toolEntriesJson: string | null = null, partsJson: string | null = null, turnId: string | null = null): Promise<number | null> {
  const instance = await getDB();
  if (!instance) throw new Error('Chat history database unavailable');

  try {
    const result = await instance.execute(
      `INSERT INTO chat_history (role, content, session_id, source, tool_entries, parts, turn_id, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, datetime('now'))`,
      [role, content, sessionId, source, toolEntriesJson, partsJson, turnId]
    );
    return result.lastInsertId ?? null;
  } catch (e) {
    console.error('[DB] insertMessage failed:', e);
    throw e;
  }
}

/**
 * 复制整段会话历史到新会话（会话分叉的显示历史落地）。
 * reference-backed fork 只让子线程 SessionMeta.history_base 指向源 rollout 前缀，
 * 不复制条目——LLM 上下文继承了，但 chat_history 没有对应行，新会话首屏会空白。
 * 此处按 id 升序整段复制（P0 边界 = latest），新行取新的自增 id。
 * 代价：显示历史与 LLM 上下文自此是两份存储，源会话后续变化不回溯到子会话
 * （「分叉即快照」语义）。
 * @param boundary P1：消息级边界（through_turn 含该回合 / before_turn 不含）；省略 = latest 全复制
 * @returns 复制行数；DB 不可用或失败返回 null（调用方据此提示「历史未复制」而非当作成功）
 */
export async function copySessionHistory(
  sourceSessionId: string,
  targetSessionId: string,
  boundary?: { kind: 'through_turn' | 'before_turn'; turnId: string }
): Promise<number | null> {
  const instance = await getDB();
  if (!instance) return null;

  try {
    let sql = `INSERT INTO chat_history (role, content, session_id, source, tool_entries, parts, turn_id, meta, created_at)
       SELECT role, content, $2, source, tool_entries, parts, turn_id, meta, created_at
       FROM chat_history WHERE session_id = $1`;
    const params: (string | number)[] = [sourceSessionId, targetSessionId];

    if (boundary) {
      // turn_id 边界过滤（v5+）：through_turn <= / before_turn <
      // 旧库（v1–v4）turn_id 全 NULL，边界条件恒 false → 复制 0 行（预期行为：消息级分叉需 v5）
      if (boundary.kind === 'through_turn') {
        sql += ` AND (turn_id IS NULL OR turn_id <= $3)`;
      } else {
        sql += ` AND (turn_id IS NULL OR turn_id < $3)`;
      }
      params.push(boundary.turnId);
    }

    sql += ` ORDER BY id ASC`;

    const result = await instance.execute(sql, params);
    return result.rowsAffected ?? 0;
  } catch (e) {
    console.error('[DB] copySessionHistory failed:', getErrorMessage(e));
    return null;
  }
}

export async function clearHistoryDB(sessionId: string = 'default'): Promise<void> {
  const instance = await getDB();
  if (!instance) throw new Error('Chat history database unavailable');

  try {
    // history_fts 已裁撤（2026-08-24，见 initDB 注释）：旧库中的同名表不再维护，
    // 清会话只删 chat_history 行
    await instance.execute(`DELETE FROM chat_history WHERE session_id = $1`, [sessionId]);
  } catch (e) {
    console.error('[DB] clearHistoryDB failed:', e);
    throw e;
  }
}

/** 「一键清除数据」需要清空的前端业务表（顺序即执行顺序） */
const CLEAR_FRONTEND_TABLES: readonly string[] = [
  'chat_history',
  'task',
  'task_event',
  'evolution_candidate',
  'delegation_verification',
]

/**
 * 清空前端业务表（供 ClearAllData 一键清除使用）。
 * 合并后前端数据存于 data/yeli.db，Rust 侧 ClearAllData 只删旧库文件 +
 * anima 表，无法再删聊天/任务等表 —— 由前端在此补齐，保证清除行为不变。
 *
 * ⚠️ 逐表独立 try/catch（2026-09-23 修复，裁决 D6-f；沿用 TABLE_MIGRATIONS /
 * migrateDropTable 的成熟范式）：**任一张表失败都不许中断其后所有表的清理**。
 * 历史缺陷：原实现是「一串裸 await execute + 一个大 try/catch」，`evolution_candidate`
 * 抛 `no such table` 后 `delegation_verification` 及之后所有清理全部被跳过，而函数
 * 整体静默降级——「一键清除数据」实际上没清干净（属隐私承诺）。现在改为逐表隔离 +
 * 末尾汇总：真实失败会 warn「部分表未能清空」，不再有静默降级。
 * memory_meta / memory_fts 的清理已随文件记忆索引整链退役删除
 *（2026-09-23，见 TABLE_MIGRATIONS v8/v9 —— 两表已 DROP，无可清理）。
 * character_memories 已移除（2026-09-22，见 TABLE_MIGRATIONS v6）——不再清维护。
 *
 * ⚠️ 返回值是**契约**（第二百五十一批）：返回「未能清空的表名」，空数组 = 全清干净，**绝不抛出**。
 * 旧实现返回 void + 只 warn ⇒ 唯一调用方「清除全部数据」拿不到任何信息就 reload，
 * 屏幕上是一次成功刷新，库里却留着 chat_history 的行（隐私承诺静默半清）。
 * 抛出也不行：调用方会把异常读成「这一半没跑到」而丢掉到底是哪几张表。
 * 数据库打不开 = 一张都没清 ⇒ 返回全部表名（旧实现 `if (!instance) return` 读成"清干净了"）。
 */
export async function clearAllFrontendTables(): Promise<string[]> {
  let instance: Database | null = null;
  try {
    instance = await getDB();
  } catch (e) {
    console.error(`[DB] clearAllFrontendTables: 数据文件打不开，${CLEAR_FRONTEND_TABLES.length} 张前端表一张都没清掉:`, getErrorMessage(e));
    return [...CLEAR_FRONTEND_TABLES];
  }
  if (!instance) {
    console.error(`[DB] clearAllFrontendTables: 数据库句柄为空，${CLEAR_FRONTEND_TABLES.length} 张前端表一张都没清掉`);
    return [...CLEAR_FRONTEND_TABLES];
  }

  const failed: string[] = [];
  for (const table of CLEAR_FRONTEND_TABLES) {
    // 逐表独立 try/catch：任一表失败只记录后**继续**下一张表，绝不逃出循环。
    try {
      await instance.execute(`DELETE FROM ${table}`);
    } catch (e) {
      // 表不存在 = 无内容可清（等价已清空，同 migrateDropTable 的 DROP TABLE IF EXISTS）
      if (/no such table/i.test(getErrorMessage(e))) continue;
      failed.push(table);
      console.error(`[DB] clearAllFrontendTables: DELETE ${table} failed (continuing):`, getErrorMessage(e));
    }
  }

  if (failed.length > 0) {
    console.warn(
      `[DB] clearAllFrontendTables: 部分表未能清空（${failed.join(', ')}）—— 数据可能仍有残留，请重试「一键清除数据」`
    );
  }
  return failed;
}

/** 聊天总条数（useAppInit 在 Anima 未就绪时的回退数据源）。
 *  2026-08-24 清理：移除 chat_history_archive 计数——该表已不在任何建表 DDL 中
 *  （归档功能随双库合并移除），原查询每次必然抛错并被 catch 吞为 0，纯死查询。 */
export async function getDatabaseStats() {
  const instance = await getDB();
  if (!instance) return { total: 0 };

  try {
    const totalResult = await instance.select<{count: number}[]>(
      `SELECT COUNT(*) as count FROM chat_history`
    );
    return { total: totalResult[0]?.count || 0 };
  } catch (error) {
    console.error('[DB] getDatabaseStats failed:', error);
    return { total: 0 };
  }
}
