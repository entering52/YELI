// src/core/live2dPreflight.ts
// L6 表现层 · Live2D 模型加载预检与容错清洗（升级：模型加载时允许缺失非必要文件）
//
// Live2D 两种模型版本（https://l2d.hacxy.cn/guide/intro/model-files.html）：
// - Cubism 2  ：入口 .model.json（.moc 网格 / .mtn 动作 / snake_case 字段 / 时间单位毫秒）
// - Cubism 3+ ：入口 .model3.json（.moc3 网格 / .motion3.json 动作 / PascalCase 字段）——当前主流
// 当前渲染核心（pixi-live2d-display/cubism4）仅支持 Cubism 3+；Cubism 2 模型在此处给出精确报错，
// 未来引入 Cubism 2 运行时（live2d.min.js）后可在本模块扩展对应清洗分支。
//
// 文件必要性分级（两版本同构，仅字段名不同）：
// - 必要：入口 JSON、模型网格（Moc/model）、贴图（Textures/textures）——缺失则无法渲染，预检精确报错
// - 非必要：物理（Physics/physics）、姿势（Pose/pose）、表情（Expressions/expressions）、
//   动作（Motions/motions）、动作音效（Sound/sound）——缺失时剥离引用后降级加载。
//   库内部对非必要文件虽有 catch 兜底，但预检剥离可让死引用不进入动作面板与预加载计数，
//   并留下明确的降级日志。

import { getFileSystem } from '@/core/fs';

/**
 * asset URL 的本地存在性探测。true/false = 已确认；null = 非 asset URL 或无权检查，
 * 调用方应回退原有 fetch 路径。先查文件系统可避免 Tauri asset 协议把可选文件 404 打成 ERROR。
 */
export async function assetFileExists(url: string): Promise<boolean | null> {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  const isAsset = parsed.protocol === 'asset:'
    || ((parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname === 'asset.localhost');
  if (!isAsset) return null;

  let path: string;
  try {
    path = decodeURIComponent(parsed.pathname);
  } catch {
    return null;
  }
  if (/^\/[a-zA-Z]:\//.test(path)) path = path.slice(1);
  try {
    return await getFileSystem().exists(path);
  } catch {
    return null;
  }
}

/** 预检失败码（明确的模型诊断结论，调用方应直接上抛给用户） */
export type PreflightErrorCode =
  | 'ENTRY_NOT_FOUND'      // 入口 json 文件不存在 / 无法访问
  | 'INVALID_SETTINGS'     // 入口内容非法（非 JSON / 无法识别的模型格式）
  | 'CUBISM2_UNSUPPORTED'  // Cubism 2 模型（.model.json），当前渲染核心不支持
  | 'ESSENTIAL_MISSING'    // 必要文件（模型网格 / 贴图）缺失
  | 'MOC_INVALID'          // 模型网格文件内容不是 moc3（导入期内容校验）

/** 模型诊断错误：携带错误码，Live2DManager 据此与"环境异常"区分（后者回退直连加载）。 */
export class Live2DPreflightError extends Error {
  constructor(public readonly code: PreflightErrorCode, message: string) {
    super(message);
    this.name = 'Live2DPreflightError';
  }
}

const CUBISM2_MESSAGE =
  '检测到 Cubism 2 旧版模型（.model.json 入口）。当前渲染核心仅支持 Cubism 3 及以上的 .model3.json 格式，请导入升级后的模型。';

/** 入口 JSON 的版本判定：按两版本的标志性字段区分。 */
export type Live2DModelVersion = 'cubism4' | 'cubism2' | 'unknown';

export function detectModelVersion(json: unknown): Live2DModelVersion {
  if (json && typeof json === 'object') {
    const j = json as { FileReferences?: { Moc?: unknown }; model?: unknown; textures?: unknown };
    // Cubism 3+：FileReferences.Moc（PascalCase）
    if (typeof j.FileReferences?.Moc === 'string') return 'cubism4';
    // Cubism 2：顶层 model + textures（snake_case）
    if (typeof j.model === 'string' && Array.isArray(j.textures)) return 'cubism2';
  }
  return 'unknown';
}

/**
 * 相对引用解析：产出与 pixi-live2d-display ModelSettings.resolveURL 一致的可请求 URL。
 * WHATWG URL 对 http(s):// 与 asset:// 基底的相对路径解析语义与库内 legacy url.resolve 相同
 * （./ ../ 回退、特殊 scheme 反斜杠归一），ASCII 文件名下结果完全一致。
 */
function resolveRef(baseUrl: string, ref: string): string {
  // 已是绝对 URL（http://、https://、asset:// 等）直接返回
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(ref)) return ref;
  try {
    return new URL(ref, baseUrl).href;
  } catch {
    // 兜底：按入口所在目录拼接
    return baseUrl.slice(0, baseUrl.lastIndexOf('/') + 1) + ref.replace(/^\.\//, '');
  }
}

/**
 * 默认文件存在性探测：fetch 响应头到达即完成判定（res.ok），
 * 尽早取消 body 读取避免整包下载。Tauri asset 协议对缺失文件返回非 2xx。
 */
async function fetchExists(url: string): Promise<boolean> {
  try {
    const res = await fetch(url);
    try { await res.body?.cancel(); } catch { /* body 取消失败不影响存在性判定 */ }
    return res.ok;
  } catch {
    return false;
  }
}

export interface PreflightResult {
  /** 清洗后的 settings JSON（含 url 字段），可直接传给 Live2DModel.from() */
  settings: Record<string, unknown>;
  /** 非必要文件缺失说明（相关引用已被剥离，模型仍可加载） */
  warnings: string[];
}

interface Cubism4FileRefs {
  Moc?: unknown;
  Textures?: unknown;
  Physics?: unknown;
  Pose?: unknown;
  Expressions?: unknown;
  Motions?: unknown;
}

/**
 * 加载前预检与容错清洗（Cubism 3+）：
 * 1. 拉取入口 .model3.json；
 * 2. 逐项探测引用文件——必要文件（Moc/Textures）缺失抛 ESSENTIAL_MISSING（含精确文件名）；
 * 3. 非必要文件（Physics/Pose/Expressions/Motions/Sound）缺失则从 settings 中剥离引用，
 *    模型以降级形态继续加载，缺失情况记入 warnings；
 * 4. 附上 url 字段（pixi-live2d-display 的 ModelSettings 构造必需，兼作相对路径解析基准）。
 *
 * 仅 fetch 网络级异常原样上抛（交由调用方回退旧的直连加载）；其余失败均抛 Live2DPreflightError。
 *
 * @param exists 文件存在性探测器（可注入，便于测试）
 */
export async function preflightModelSettings(
  entryUrl: string,
  exists: (url: string) => Promise<boolean> = fetchExists,
): Promise<PreflightResult> {
  // 1. 拉取入口 JSON（fetch 网络级异常原样上抛，调用方据此回退直连加载）
  const res = await fetch(entryUrl);
  if (!res.ok) {
    throw new Live2DPreflightError('ENTRY_NOT_FOUND', `模型配置文件不存在或无法访问：${entryUrl}`);
  }
  let json: unknown;
  try {
    json = await res.json();
  } catch {
    throw new Live2DPreflightError('INVALID_SETTINGS', '模型配置文件不是合法的 JSON 文件。');
  }

  const version = detectModelVersion(json);
  if (version === 'cubism2') {
    throw new Live2DPreflightError('CUBISM2_UNSUPPORTED', CUBISM2_MESSAGE);
  }
  if (version === 'unknown') {
    throw new Live2DPreflightError(
      'INVALID_SETTINGS',
      '无法识别的模型配置：缺少 FileReferences.Moc（Cubism 3+）或 model/textures（Cubism 2）字段。',
    );
  }

  const settings = json as Record<string, unknown>;
  const refs = settings.FileReferences as Cubism4FileRefs;
  const warnings: string[] = [];
  const missingEssential: string[] = [];

  // 2. 一次并发探测全部引用（此前逐项串行 await：一个 30+ 引用的模型要排 30+ 次
  //    asset 协议往返，全部堵在 Live2DModel.from 之前 —— 换装/冷启动的主要延迟源）。
  //    同一 URL 只探测一次（Set 去重），结果存 Map 供下面同步判定。
  //    代价：必要文件缺失时也会多发一轮非必要探测（并发，约一个往返），错误信息不变。
  const refUrls = new Set<string>();
  const collect = (ref: unknown) => {
    if (typeof ref === 'string' && ref) refUrls.add(resolveRef(entryUrl, ref));
  };
  collect(refs.Moc);
  if (Array.isArray(refs.Textures)) refs.Textures.forEach(t => collect(t as unknown));
  collect(refs.Physics);
  collect(refs.Pose);
  if (Array.isArray(refs.Expressions)) {
    (refs.Expressions as unknown[]).forEach(def => collect((def as { File?: unknown } | null)?.File));
  }
  if (refs.Motions && typeof refs.Motions === 'object' && !Array.isArray(refs.Motions)) {
    for (const list of Object.values(refs.Motions as Record<string, unknown>)) {
      if (!Array.isArray(list)) continue;
      (list as unknown[]).forEach(def => {
        collect((def as { File?: unknown } | null)?.File);
        collect((def as { Sound?: unknown } | null)?.Sound);
      });
    }
  }
  const probed = new Map<string, boolean>();
  await Promise.all([...refUrls].map(async url => { probed.set(url, await exists(url)); }));
  /** 引用文件是否存在（未声明的引用恒 false，调用点按各自的"未声明"语义分支） */
  const present = (ref: unknown): boolean =>
    typeof ref === 'string' && ref ? probed.get(resolveRef(entryUrl, ref)) === true : false;

  // 3. 必要文件：模型网格 + 全部贴图
  const moc = typeof refs.Moc === 'string' ? refs.Moc : '';
  if (!moc) {
    missingEssential.push('模型网格数据（FileReferences.Moc）未定义');
  } else if (!present(moc)) {
    missingEssential.push(`模型网格数据 ${moc}`);
  }

  const textures = Array.isArray(refs.Textures)
    ? (refs.Textures as unknown[]).filter((t): t is string => typeof t === 'string')
    : [];
  if (textures.length === 0) {
    missingEssential.push('贴图列表（FileReferences.Textures）为空或未定义');
  } else {
    const missingTex: string[] = [];
    for (const tex of textures) {
      if (!present(tex)) missingTex.push(tex);
    }
    if (missingTex.length > 0) missingEssential.push(`贴图 ${missingTex.join('、')}`);
  }
  if (missingEssential.length > 0) {
    throw new Live2DPreflightError('ESSENTIAL_MISSING', `模型必要文件缺失，无法加载：${missingEssential.join('；')}`);
  }

  // 4. 非必要文件：物理 / 姿势——缺失即删除引用
  if (typeof refs.Physics === 'string' && !present(refs.Physics)) {
    const name = refs.Physics;
    delete refs.Physics;
    warnings.push(`物理配置 ${name} 缺失（已忽略）`);
  }
  if (typeof refs.Pose === 'string' && !present(refs.Pose)) {
    const name = refs.Pose;
    delete refs.Pose;
    warnings.push(`姿势配置 ${name} 缺失（已忽略）`);
  }

  // 非必要文件：表情——剔除缺失条目
  if (Array.isArray(refs.Expressions)) {
    const kept: unknown[] = [];
    let dropped = 0;
    for (const def of refs.Expressions as unknown[]) {
      const file = (def as { File?: unknown } | null)?.File;
      if (def && typeof file === 'string' && present(file)) {
        kept.push(def);
      } else {
        dropped++;
      }
    }
    if (dropped > 0) warnings.push(`${dropped} 个表情文件缺失（已剔除）`);
    if (kept.length === 0) delete refs.Expressions;
    else refs.Expressions = kept;
  }

  // 非必要文件：动作——剔除缺失条目；条目存在但音效缺失 → 仅剥离 Sound；整组为空则删组
  if (refs.Motions && typeof refs.Motions === 'object' && !Array.isArray(refs.Motions)) {
    const groups = refs.Motions as Record<string, unknown>;
    let motionDropped = 0;
    let soundDropped = 0;
    for (const group of Object.keys(groups)) {
      const list = groups[group];
      if (!Array.isArray(list)) {
        delete groups[group];
        continue;
      }
      const kept: unknown[] = [];
      for (const def of list as unknown[]) {
        const file = (def as { File?: unknown } | null)?.File;
        if (!(def && typeof file === 'string') || !present(file)) {
          motionDropped++;
          continue;
        }
        const sound = (def as { Sound?: unknown }).Sound;
        if (typeof sound === 'string' && !present(sound)) {
          delete (def as { Sound?: unknown }).Sound;
          soundDropped++;
        }
        kept.push(def);
      }
      if (kept.length === 0) delete groups[group];
      else groups[group] = kept;
    }
    if (motionDropped > 0) warnings.push(`${motionDropped} 个动作文件缺失（已剔除）`);
    if (soundDropped > 0) warnings.push(`${soundDropped} 个动作音效缺失（已忽略）`);
    if (Object.keys(groups).length === 0) delete refs.Motions;
  }

  // 4. 附上 url：pixi-live2d-display 由对象构造 ModelSettings 时的必需字段，兼作相对路径基准
  settings.url = entryUrl;
  return { settings, warnings };
}

/** zip 相对路径拼接（不做 URL 编码，用于压缩包内文件清单比对）：归一化 ./ ../ 与反斜杠。 */
function joinRel(baseDir: string, ref: string): string {
  const parts = [
    ...(baseDir ? baseDir.split('/') : []),
    ...ref.replace(/\\/g, '/').split('/'),
  ];
  const out: string[] = [];
  for (const p of parts) {
    if (p === '' || p === '.') continue;
    if (p === '..') out.pop();
    else out.push(p);
  }
  return out.join('/');
}

/**
 * 把 `model3.json` 里的一条引用解析成**真实的 zip 条目名**（解析不到返回 null）。
 *
 * 这是批 263 刀二（C-2a）`validateModelPackage` 内 `has()` 的抽取 —— `has()` 现在就是
 * `resolvePackageRef(...) !== null`。抽出来是因为导入期还要按同一个引用去**读条目内容**
 * （C-2b 的 `.moc3` 校验），视图侧绝不能另写一份归一化：同一文件两套归一正是 C-2a 修掉的 bug 族。
 *
 * 语义（与 C-2a 逐字一致）：
 * 1. 返回值保留**原始条目名**（原始大小写与分隔符）——调用方要用它索引 `zip.files[name]`；
 *    返回归一化路径会让 JSZip 索引不到（磁盘路径归一化是另一回事）。
 * 2. 两种形态都试：**原始形态优先，百分号解码形态次之**。非法 `%` 序列只按原样比、不猜。
 * 3. 大小写不敏感；同一路径出现多个条目时**先出现者胜**（不随遍历顺序漂移）。
 * 4. 引用是相对入口所在目录解析的（反斜杠、`./`、`../` 均归一）。
 */
export function resolvePackageRef(entryPath: string, ref: string, fileList: string[]): string | null {
  const normalizedEntryPath = entryPath.replace(/\\/g, '/')
  const entryDir = normalizedEntryPath.includes('/')
    ? normalizedEntryPath.slice(0, normalizedEntryPath.lastIndexOf('/'))
    : ''
  // 归一化键 → 原始条目名（缺失才写 ⇒ 先出现者胜）
  const byPath = new Map<string, string>()
  for (const file of fileList) {
    const key = file.replace(/\\/g, '/').toLowerCase()
    if (!byPath.has(key)) byPath.set(key, file)
  }
  const match = (raw: string): string | null => byPath.get(joinRel(entryDir, raw).toLowerCase()) ?? null
  const original = match(ref)
  if (original !== null) return original
  if (!ref.includes('%')) return null
  let decoded: string
  try {
    decoded = decodeURIComponent(ref)
  } catch {
    return null // 非法百分号序列：按原样比对已失败，不猜
  }
  return decoded !== ref ? match(decoded) : null
}

/**
 * 判断字节是否是一份 moc3 模型（批 264 · C-2b：导入期内容校验）。
 *
 * 判据**刻意**只比前 4 字节 ASCII `MOC3` 且长度 ≥ 4 —— 与运行时真正执行的
 * `pixi-live2d-display@0.4.0` `dist/cubism4.es.js::isValidMoc` 完全一致：
 *   if (modelData.byteLength < 4) return false;
 *   return String.fromCharCode(...new Int8Array(modelData, 0, 4)) === 'MOC3';
 * **不校验版本字节、也不看后续任何字段**：运行时同样不看，比它更严就是新增误杀
 * （未来 Cubism 5 的 v5 moc3 运行时本可加载，我们却会拒）。
 *
 * 覆盖面边界：只治「文件根本不是 moc3」（jpg/文本/空文件/占位符）；
 * 不治「开头是 MOC3 但内容截断/损坏」——那类运行时仍会报 Invalid moc data。
 *
 * 纯函数、不做 I/O，便于单测。
 */
export function isValidMoc3Header(bytes: Uint8Array): boolean {
  if (bytes.length < 4) return false
  return (
    bytes[0] === 0x4d && // M
    bytes[1] === 0x4f && // O
    bytes[2] === 0x43 && // C
    bytes[3] === 0x33    // 3
  )
}

/**
 * 压缩包内的系统垃圾条目：macOS 的 `__MACOSX/._*` 资源分叉、`.DS_Store`，以及 Windows
 * 的 `Thumbs.db`。它们既不是模型资产，也不该落盘。
 *
 * 资源分叉的坑尤其隐蔽：`._Haru.model3.json` 同样以 `.model3.json` 结尾，但内容是
 * 二进制元数据；macOS 归档通常把它排在真实入口之后，旧逻辑「最后一个匹配项获胜」
 * 会选中影子 → JSON 解析必败 → 整个模型包被拒。
 */
export function isJunkPackageEntry(path: string): boolean {
  const parts = path.replace(/\\/g, '/').split('/').filter(Boolean)
  if (parts.some(p => p.toLowerCase() === '__macosx')) return true
  const base = (parts[parts.length - 1] ?? '').toLowerCase()
  return base.startsWith('._') || base === '.ds_store' || base === 'thumbs.db'
}

export interface ModelEntrySelection {
  /** 真实 Cubism 3+ 入口（压缩包原始路径，可直接作 zip.files 键；无则 null） */
  model3: string | null
  /** Cubism 2 入口（仅用于给出精确版本报错）；无则 null */
  cubism2: string | null
}

/**
 * 挑选模型入口：跳过系统垃圾条目，取压缩包中最先出现的真实入口。
 * 返回原始路径（不归一化分隔符）——调用方要用它索引 `zip.files`。
 */
export function selectModelEntry(files: string[]): ModelEntrySelection {
  const selection: ModelEntrySelection = { model3: null, cubism2: null }
  for (const file of files) {
    if (isJunkPackageEntry(file)) continue
    const lower = file.toLowerCase()
    if (selection.model3 === null && lower.endsWith('.model3.json')) selection.model3 = file
    else if (selection.cubism2 === null && lower.endsWith('.model.json')) selection.cubism2 = file
  }
  return selection
}

/**
 * ZIP 导入期包完整性校验（导入即失败优于运行时黑屏）：
 * - Cubism 2 入口 / 无法识别 → 抛 Live2DPreflightError；
 * - 必要文件（模型网格 / 贴图）缺失 → 抛 ESSENTIAL_MISSING（含精确文件名）；
 * - 非必要文件缺失 → 返回 warnings（加载时由 preflightModelSettings 自动剥离降级）。
 *
 * @param entryJson 入口 .model3.json 解析后的对象
 * @param fileList 压缩包内全部文件条目（zip 相对路径）
 * @param entryPath 入口文件自身的 zip 相对路径（引用按其所在目录解析）
 */
export function validateModelPackage(entryJson: unknown, fileList: string[], entryPath: string): string[] {
  const version = detectModelVersion(entryJson);
  if (version === 'cubism2') {
    throw new Live2DPreflightError('CUBISM2_UNSUPPORTED', CUBISM2_MESSAGE);
  }
  if (version === 'unknown') {
    throw new Live2DPreflightError(
      'INVALID_SETTINGS',
      '无法识别的模型配置：缺少 FileReferences.Moc（Cubism 3+）或 model/textures（Cubism 2）字段。',
    );
  }

  // 引用是**相对 URI**，包内条目是**文件名**（批 263 刀二 · C-2a 的归一规则全部收在
  // resolvePackageRef 里：原始形态优先、百分号解码次之、非法 % 不猜）。这里只做非空判定，
  // 保证「存在性」与导入期按同一引用读内容用的是同一条解析规则（视图不另写一份）。
  const has = (ref: string): boolean => resolvePackageRef(entryPath, ref, fileList) !== null;

  const refs = (entryJson as { FileReferences: Cubism4FileRefs }).FileReferences;
  const warnings: string[] = [];
  const missingEssential: string[] = [];

  const moc = typeof refs.Moc === 'string' ? refs.Moc : '';
  if (!moc) {
    missingEssential.push('模型网格数据（FileReferences.Moc）未定义');
  } else if (!has(moc)) {
    missingEssential.push(`模型网格数据 ${moc}`);
  }

  const textures = Array.isArray(refs.Textures)
    ? (refs.Textures as unknown[]).filter((t): t is string => typeof t === 'string')
    : [];
  if (textures.length === 0) {
    missingEssential.push('贴图列表（FileReferences.Textures）为空或未定义');
  } else {
    const missingTex = textures.filter(t => !has(t));
    if (missingTex.length > 0) missingEssential.push(`贴图 ${missingTex.join('、')}`);
  }
  if (missingEssential.length > 0) {
    throw new Live2DPreflightError('ESSENTIAL_MISSING', `压缩包缺少模型必要文件：${missingEssential.join('；')}`);
  }

  // 非必要文件缺失仅提示（加载时自动剥离降级）
  if (typeof refs.Physics === 'string' && !has(refs.Physics)) warnings.push(`物理配置 ${refs.Physics} 缺失`);
  if (typeof refs.Pose === 'string' && !has(refs.Pose)) warnings.push(`姿势配置 ${refs.Pose} 缺失`);
  if (Array.isArray(refs.Expressions)) {
    let dropped = 0;
    for (const def of refs.Expressions as unknown[]) {
      const file = (def as { File?: unknown } | null)?.File;
      if (!(def && typeof file === 'string' && has(file))) dropped++;
    }
    if (dropped > 0) warnings.push(`${dropped} 个表情文件缺失`);
  }
  if (refs.Motions && typeof refs.Motions === 'object' && !Array.isArray(refs.Motions)) {
    let motionDropped = 0;
    let soundDropped = 0;
    for (const list of Object.values(refs.Motions as Record<string, unknown>)) {
      if (!Array.isArray(list)) continue;
      for (const def of list as unknown[]) {
        const file = (def as { File?: unknown } | null)?.File;
        if (!(def && typeof file === 'string') || !has(file)) {
          motionDropped++;
          continue;
        }
        const sound = (def as { Sound?: unknown }).Sound;
        if (typeof sound === 'string' && !has(sound)) soundDropped++;
      }
    }
    if (motionDropped > 0) warnings.push(`${motionDropped} 个动作文件缺失`);
    if (soundDropped > 0) warnings.push(`${soundDropped} 个动作音效缺失`);
  }
  return warnings;
}
