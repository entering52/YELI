import * as PIXI from 'pixi.js';
import { Live2DModel, MotionPriority, config as Live2DConfig } from 'pixi-live2d-display/cubism4';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { listen, emit, emitTo, type UnlistenFn } from '@tauri-apps/api/event';
import { EVENT } from '@/types/events';
import { configGet } from '@/api/config';
import { preflightModelSettings, Live2DPreflightError } from '@/core/live2dPreflight';
import { getSdkFailureReason } from '@/core/live2dSdk';
import { DualExpressionController, loadPresetDirectoryDetailed, softCheckModelName, derivePresetsFromExpressionDefinitions, type ExpressionEventPayload } from '@/live2d/expression';
import { InteractionMotionController, type InteractionState } from '@/live2d/interaction-motion';

const appWindow = getCurrentWindow();
(window as unknown as { PIXI: typeof PIXI }).PIXI = PIXI;

// ── 增强调度常量（对齐 Cubism SDK MotionPriority 惯例）──
// 30fps idle / 60fps active：空闲呼吸 30fps 省电，交互/动作/表情期间切 60fps
const FPS_IDLE = 30;
const FPS_ACTIVE = 60;
/** 最近一次活动后维持 60fps 的时间窗口（ms） */
const ACTIVITY_WINDOW_MS = 2000;
/** 表情通道：设置表情后自动回落的时长（ms）——表情是临时覆盖，不永久钉住 */
const EXPRESSION_HOLD_MS = 8000;
/** 动作文件预加载延迟（ms）——等模型首帧渲染后再预取，避免抢首屏带宽 */
const PRELOAD_DELAY_MS = 2000;

interface MotionFile {
  File?: string
}

interface ExpressionDef {
  Name?: string
  File?: string
}

export class Live2DManager {
  private app: PIXI.Application | null = null;
  private canvasElement: HTMLCanvasElement;
  private currentModel: Live2DModel | null = null;
  private windowX = 0;
  private windowY = 0;
  private mousePending = false;
  private lastFocusX = 0;
  private lastFocusY = 0;
  private gazeIdleTimer: ReturnType<typeof setTimeout> | null = null;
  private unlistenMouse: UnlistenFn | null = null;
  private unlistenMoved: UnlistenFn | null = null;
  private unlistenToggle: UnlistenFn | null = null;
  // 鼠标追踪开关（默认与 config mouse_tracking.enabled 一致，构造后异步读取纠正）
  private mouseTrackingEnabled = true;
  // ── 增强调度状态 ──
  // 开关（live2d.enhanced_scheduler）：关闭 = 固定 30fps + 直接播放动作（与历史行为一致）
  private enhancedScheduler = false;
  private lastActivityAt = 0;
  private expressionResetTimer: ReturnType<typeof setTimeout> | null = null;
  private unlistenEnhancedCfg: UnlistenFn | null = null;
  private _lastModelUrl: string | null = null;
  private _lastScale: number = 0.1;
  private _lastX: number = 0;
  private _lastY: number = 0;
  // 加载世代令牌：clearModel() 递增。loadModel 在各 await 检查点比对，
  // 使被「更新的加载」或「清空」取代的旧加载自动作废（见 loadModel 注释）。
  private loadToken = 0;
  // 动作预加载定时器句柄：clearModel/destroyApp 时清掉，避免换模型后旧 manager 的预取白跑
  private preloadTimer: ReturnType<typeof setTimeout> | null = null;
  // 双通道表情控制器（方案2）：loadModel 成功后按约定加载 <模型目录>/expressions.json，
  // 缺失/失败则保持 null（表情系统停用，不阻断模型）
  private expressionPresets: DualExpressionController | null = null;
  // 预设通道诊断（2026-09-20）：此前失败被静默吞掉，界面误判「代码没生效」。
  // inactive = 无预设通道（模型未加载/无目录/解析失败），reason 说明原因；ready = 通道可用。
  // source：file = 来自 expressions.json；derived = 由模型自带表情名自动派生（仅 face 通道）。
  private presetStatus: {
    state: 'inactive' | 'ready';
    url: string | null;
    source: 'file' | 'derived' | null;
    reason: string | null;
  } = {
    state: 'inactive',
    url: null,
    source: null,
    reason: null,
  };
  // 未知 presetId 的日志去重（同一 ID 只提示一次，避免每回合刷屏）
  private warnedPresetIds = new Set<string>();
  // 程序化驱动（方案3）：待机微动/注意力反应/工作姿态，wrap updateFocus 挂载
  private interactionMotion: InteractionMotionController | null = null;

  constructor(canvasElement: HTMLCanvasElement) {
    this.canvasElement = canvasElement;

    // Lazy init: PIXI.Application created in ensureApp() on first model load.
    // No WebGL context allocated until a model is needed.

    appWindow.outerPosition().then(pos => {
      this.windowX = pos.x;
      this.windowY = pos.y;
    }).catch((e) => { console.warn('[live2d] 取窗口初始位置失败，视线/头部跟随会按默认原点算:', e); });
    appWindow.onMoved(({ payload: pos }) => {
      this.windowX = pos.x;
      this.windowY = pos.y;
    }).then(unlisten => {
      this.unlistenMoved = unlisten;
    }).catch((e) => { console.warn('[live2d] 订阅窗口移动失败，拖动窗口后视线目标坐标不再更新:', e); });

    // 鼠标追踪开关（R6.2.x）：Rust toggle_mouse_tracking 广播 input://mouse-move-toggle，
    // 关闭时回正视线（窗口内交互 autoInteract:false 永久禁用，头部跟随完全由全局 poller 驱动）
    configGet<boolean>('mouse_tracking.enabled').then(enabled => {
      this.mouseTrackingEnabled = enabled !== false;
      this.applyMouseTracking();
    }).catch((e) => { console.warn('[live2d] 读取 mouse_tracking.enabled 失败，沿用默认(开启):', e); });
    listen(EVENT.MOUSE_MOVE_TOGGLE, (event) => {
      this.mouseTrackingEnabled = event.payload !== false;
      this.applyMouseTracking();
    }).then(unlisten => {
      this.unlistenToggle = unlisten;
    }).catch((e) => { console.warn('[live2d] 订阅鼠标追踪开关失败，设置里切换要重开窗口才生效:', e); });

    // 增强调度开关（live2d.enhanced_scheduler）：hub/deskpet 各自读取，设置窗口改动经
    // CONFIG_CHANGED 广播实时生效（无需重开窗口）
    configGet<boolean>('live2d.enhanced_scheduler').then(enabled => {
      this.setEnhancedMode(enabled === true);
    }).catch((e) => { console.warn('[live2d] 读取 live2d.enhanced_scheduler 失败，增强调度沿用默认(关):', e); });
    listen<{ key: string }>(EVENT.CONFIG_CHANGED, (event) => {
      if (event.payload?.key !== 'live2d.enhanced_scheduler') return;
      configGet<boolean>('live2d.enhanced_scheduler').then(enabled => {
        this.setEnhancedMode(enabled === true);
      }).catch((e) => { console.warn('[live2d] 配置变更后重读 enhanced_scheduler 失败，沿用上一次的值:', e); });
    }).then(unlisten => {
      this.unlistenEnhancedCfg = unlisten;
    }).catch((e) => { console.warn('[live2d] 订阅 CONFIG_CHANGED 失败，改增强调度要重开窗口才生效:', e); });
  }

  // ================= 🌟 增强调度：30/60fps 自适应 + 优先级动作 + 表情独立通道 🌟 =================
  // 设计约束：全部触发源为本地事件（鼠标/点击/已有 emotion 事件桥），不要求 LLM 输出任何额外参数。

  /** 增强调度开关。关闭时行为与历史版本一致（固定 30fps、动作直接播放、无表情通道）。 */
  public setEnhancedMode(enabled: boolean): void {
    const changed = this.enhancedScheduler !== enabled;
    this.enhancedScheduler = enabled;
    // 表情独立通道的关键：默认动作播放会重置表情（preserveExpressionOnMotion=false
    // 且动作优先级 > IDLE 时，库内调 expressionManager.resetExpression()），
    // 增强模式下保持表情不被动作覆盖——表情与动作两条并行通道。
    // 2026-09-20：**有预设目录时同样必须保留**，否则关掉增强调度后 preset 通道的 face
    // 表情会被任何 NORMAL 动作（含情绪动作绑定）当场抹掉（见 syncPreserveExpression）。
    // 同步**先于** changed 早退：开关值未变时（如启动时读到 false）也必须让预设通道
    // 就绪后的状态收敛到正确值。
    this.syncPreserveExpression();
    if (!changed) return;
    if (!enabled) {
      // 关闭：清表情回落计时并回到固定 30fps
      if (this.expressionResetTimer) { clearTimeout(this.expressionResetTimer); this.expressionResetTimer = null; }
      this.resetExpression();
      if (this.app) this.app.ticker.maxFPS = FPS_IDLE;
      console.log('[Live2D] 增强调度已关闭（固定 30fps，直连动作播放）');
    } else {
      this.notifyActivity();
      console.log('[Live2D] 增强调度已开启（30fps idle / 60fps active + 优先级动作 + 表情通道）');
    }
  }

  /**
   * 同步 `preserveExpressionOnMotion`（pixi-live2d-display 全局静态配置）。
   *
   * 该配置为 false 时，库内 `MotionManager` 会在启动优先级 > IDLE 的动作前
   * 调 `expressionManager.resetExpression()`（cubism4.es.js `shouldOverrideExpression()`），
   * 把 face 通道表情抹掉。因此只要存在**任一**需要表情独立的通道，就必须置 true：
   * ① 增强调度开启（历史行为）；② 预设目录已就绪（方案2 双通道）。
   * 只有两者都不成立时才恢复 false，保留「动作自带表情覆盖」的旧语义。
   */
  private syncPreserveExpression(): void {
    const preserve = this.enhancedScheduler || this.expressionPresets !== null;
    if (Live2DConfig.preserveExpressionOnMotion !== preserve) {
      Live2DConfig.preserveExpressionOnMotion = preserve;
      if (import.meta.env.DEV) console.debug(`[Live2D] preserveExpressionOnMotion = ${preserve}（增强调度=${this.enhancedScheduler}，预设通道=${this.expressionPresets !== null}）`);
    }
  }

  public isEnhancedMode(): boolean {
    return this.enhancedScheduler;
  }

  /** 标记一次"活动"——之后 ACTIVITY_WINDOW_MS 内 ticker 跑 60fps，空闲回落 30fps。 */
  public notifyActivity(): void {
    this.lastActivityAt = performance.now();
  }

  /** ticker 帧回调：fps 自适应（仅在增强模式挂载）。 */
  private readonly fpsAdaptiveTick = () => {
    if (!this.app || !this.enhancedScheduler) return;
    const active = performance.now() - this.lastActivityAt < ACTIVITY_WINDOW_MS;
    const target = active ? FPS_ACTIVE : FPS_IDLE;
    if (this.app.ticker.maxFPS !== target) this.app.ticker.maxFPS = target;
  };

  /**
   * 优先级动作播放（增强模式核心入口）。
   * 优先级对齐 Cubism SDK：IDLE=1（仅空闲时生效）/ NORMAL=2（默认，可打断 idle）/
   * FORCE=3（强制立即播放）。库内 MotionManager 自带优先级裁决（低优先级请求会被拒），
   * 返回 false 表示被更高优先级动作压制——调用方据此决定是否降级/丢弃。
   * 非增强模式退化为直接播放（现状行为）。
   */
  public async playMotion(group: string, index?: number, priority: number = MotionPriority.NORMAL): Promise<boolean> {
    if (!this.currentModel) return false;
    if (this.enhancedScheduler) {
      this.notifyActivity();
      return this.currentModel.motion(group, index, priority as MotionPriority);
    }
    return this.currentModel.motion(group, index);
  }

  /**
   * 表情独立通道：设置指定表情（不影响正在播放的动作）。
   * 仅增强模式生效；EXPRESSION_HOLD_MS 后自动回落默认表情，避免表情永久钉住。
   */
  public async setExpression(name: string): Promise<boolean> {
    if (!this.currentModel || !this.enhancedScheduler || !name) return false;
    const ok = await this.currentModel.expression(name);
    if (!ok) return false;
    this.notifyActivity();
    if (this.expressionResetTimer) clearTimeout(this.expressionResetTimer);
    this.expressionResetTimer = setTimeout(() => {
      this.resetExpression();
      this.expressionResetTimer = null;
    }, EXPRESSION_HOLD_MS);
    return true;
  }

  /** 回落默认表情（清空表情通道）。 */
  public resetExpression(): void {
    this.currentModel?.internalModel.motionManager.expressionManager?.resetExpression();
  }

  /** 当前模型可用表情名列表（Cubism4 definitions[].Name）。 */
  public getExpressionList(): string[] {
    const defs = this.currentModel?.internalModel.motionManager.expressionManager?.definitions as ExpressionDef[] | undefined;
    if (!Array.isArray(defs)) return [];
    return defs.map(d => d?.Name || '').filter(Boolean);
  }

  // ================= 🌟 双通道表情预设（方案2：face + gesture 独立通道） =================

  /**
   * 加载表情预设目录并挂载双通道控制器。
   * 约定路径：<model3.json 所在目录>/expressions.json。
   * 无该文件时**自动派生**（2026-09-20，遗留 #1）：用模型自带 Expressions 的名字匹配
   * canonical 情绪（如 happy / 脸红），命中即生成 face-only 预设 —— 让「没有预设目录」
   * 的模型也能用上情绪表情，而不是整条链路 no-op。
   * 持久失败原因记入 presetStatus 并打可诊断日志（此前静默 → 误判「代码没生效」）。
   * await 后比对世代令牌，防止挂到已过期的模型上。
   */
  private async initExpressionPresets(modelUrl: string, token: number): Promise<void> {
    const idx = modelUrl.lastIndexOf('/');
    const baseUrl = idx >= 0 ? modelUrl.slice(0, idx + 1) : '';
    const url = `${baseUrl}expressions.json`;
    const result = await loadPresetDirectoryDetailed(url);
    if (token !== this.loadToken) return; // 已被更新的加载/清空取代

    let directory = result.directory;
    let source: 'file' | 'derived' = 'file';
    if (!directory) {
      const defs = this.expressionDefinitions();
      const derived = derivePresetsFromExpressionDefinitions(defs);
      if (derived) {
        directory = derived;
        source = 'derived';
      } else {
        // 诊断要点：把「没放目录」与「模型压根没声明表情」区分开 ——
        // 后者即使补 expressions.json 也只能用 gesture 通道（face 通道无 manager 可挂）
        const modelDeclaresExpressions = defs.length > 0;
        this.presetStatus = {
          state: 'inactive',
          url,
          source: null,
          reason: !modelDeclaresExpressions
            ? (result.failure === 'missing'
                ? '无 expressions.json，且模型 model3.json 的 FileReferences 未登记 Expressions → 无表情资源可用'
                : `无可用表情资源（${result.reason ?? '未知原因'}），且模型未登记 Expressions`)
            : `解析失败：${result.reason ?? '未知原因'}`,
        };
        console.log(
          `[Live2D] 双通道表情停用（${this.presetStatus.reason}）。放置 ${url} 即可启用；` +
          `目录格式：{"model":"<模型名>","presets":{"happy":{"face":"xxx.exp3.json","gesture":"yyy.exp3.json"}}}`,
        );
        return;
      }
    }
    if (!this.currentModel) return;
    if (source === 'file') {
      const settings = this.currentModel.internalModel.settings as { name?: string };
      const warn = softCheckModelName(directory, settings.name);
      if (warn) console.warn(`[Live2D] ${warn}`);
    }
    const controller = new DualExpressionController(this.currentModel, {
      directory,
      onEvent: (payload) => {
        // error 事件是本轮修复的核心可观测点：face 通道不可用时必须落到日志，
        // 而不是像以前那样静默 no-op 却报成功（2026-09-21）
        if (payload.action === 'error') {
          console.warn(`[Live2D] 表情通道 [${payload.channel}] 不可用（预设 "${payload.presetId}"）：${payload.reason ?? '未知原因'}`);
        }
        void emit(EVENT.LIVE2D_EXPRESSION, payload as ExpressionEventPayload);
      },
    });
    const availability = controller.getChannelAvailability();
    // 双通道皆不可用 → 不挂载（hasExpressionPresets 保持 false，调用方自动回退 legacy）。
    // 典型场景：模型 FileReferences 未登记 Expressions 且目录只有 face 通道。
    if (!controller.hasUsableChannel()) {
      controller.destroy();
      this.expressionPresets = null;
      this.presetStatus = {
        state: 'inactive',
        url,
        source,
        reason: '模型未声明 Expressions（model3.json 的 FileReferences 缺该字段），face 通道不可用；目录中亦无 gesture 通道',
      };
      console.warn(`[Live2D] 双通道表情停用（${this.presetStatus.reason}）`);
      return;
    }
    this.expressionPresets = controller;
    this.presetStatus = {
      state: 'ready',
      url,
      source,
      reason: availability.face
        ? null
        : 'face 通道不可用（模型未声明 Expressions），仅 gesture 通道生效',
    };
    this.warnedPresetIds.clear();
    // 预设就绪即需保护 face 通道：动作不得重置表情（关掉增强调度时同样成立）
    this.syncPreserveExpression();
    console.log(
      `[Live2D] 表情预设就绪（${source === 'derived' ? '由模型自带表情名自动派生，建议补 expressions.json 以获得 gesture 通道' : '来自 expressions.json'}，` +
      `通道 face=${availability.face} gesture=${availability.gesture}）: ` +
      `${Object.keys(directory.presets).join(', ')}`,
    );
  }

  /**
   * 模型自带的 Expressions 定义（{Name, File}；自动派生与诊断共用）。
   *
   * ⚠️ 2026-09-21 修正数据源：此前读 `motionManager.expressionManager.definitions`，
   * 但**这个 manager 本身**在 `FileReferences.Expressions` 未登记时就是 `undefined`
   * → 派生永远拿不到东西，形成「拿不到定义所以派生不了，派生不了所以判为无表情」的死结。
   * 正确的上游数据源是 `internalModel.settings.expressions`
   * （即 FileReferences.Expressions 的原始数组，ExpressionManager 由它构造）。
   * 两个来源都试，优先 settings（更原始、不依赖 manager 是否创建）。
   */
  private expressionDefinitions(): ExpressionDef[] {
    const internal = this.currentModel?.internalModel as unknown as {
      settings?: { expressions?: ExpressionDef[] };
      motionManager?: { expressionManager?: { definitions?: unknown } };
    } | undefined;
    const fromSettings = internal?.settings?.expressions;
    if (Array.isArray(fromSettings) && fromSettings.length > 0) return fromSettings;
    const defs = internal?.motionManager?.expressionManager?.definitions;
    return Array.isArray(defs) ? (defs as ExpressionDef[]) : [];
  }

  /**
   * 应用双通道表情预设（face/gesture 独立入队，互不覆盖）。
   * false = 无预设通道 / presetId 为空 / 目录里没有该键 / 已销毁——均留可诊断日志（每键一次）。
   */
  public async setExpressionPreset(presetId: string): Promise<boolean> {
    if (!this.expressionPresets || !presetId) {
      this.warnPresetOnce(presetId, this.expressionPresets ? 'presetId 为空' : `预设通道未就绪（${this.presetStatus.reason ?? '模型未加载'}）`);
      return false;
    }
    if (!this.expressionPresets.hasPreset(presetId)) {
      this.warnPresetOnce(presetId, `expressions.json 里没有键 "${presetId}"（可用：${this.getExpressionPresetList().join(', ') || '无'}）`);
      return false;
    }
    const ok = await this.expressionPresets.setPreset(presetId);
    if (ok) this.notifyActivity();
    else this.warnPresetOnce(presetId, '预设已销毁或通道文件加载失败');
    return ok;
  }

  /** 同一 presetId 的失败日志只提示一次（避免每回合刷屏） */
  private warnPresetOnce(presetId: string, reason: string): void {
    const key = presetId || '<空>';
    if (this.warnedPresetIds.has(key)) return;
    this.warnedPresetIds.add(key);
    console.warn(`[Live2D] 表情预设 "${key}" 未生效：${reason}`);
  }

  /** 清空双通道表情（两通道各自淡出回落默认）。 */
  public resetExpressionPreset(): void {
    this.expressionPresets?.stop();
  }

  /** 双通道表情：可用预设 ID 列表（无表情系统时为空数组）。 */
  public getExpressionPresetList(): string[] {
    return this.expressionPresets?.getPresetList() ?? [];
  }

  /**
   * 双通道表情是否**可用**（调用方据此决定 preset 优先还是回退旧单表情绑定）。
   *
   * 2026-09-21 修复：判据从「有没有预设控制器」升级为「有没有可用通道」。
   * 此前只看 `expressionPresets !== null` —— 模型 `FileReferences` 未登记 `Expressions`
   * 时控制器照样被创建（目录加载成功），于是这里报 true，`useEmotionExpression`
   * 走 preset 分支、拿到 setExpressionPreset=false，**既不生效也不回退 legacy**，
   * 表现为「表情完全不动、日志只报一句未生效」。
   */
  public hasExpressionPresets(): boolean {
    return this.expressionPresets !== null && this.expressionPresets.hasUsableChannel();
  }

  /** 预设通道诊断信息（界面/日志用：state=inactive 时 reason 说明原因）。 */
  public getExpressionPresetStatus(): {
    state: 'inactive' | 'ready';
    url: string | null;
    source: 'file' | 'derived' | null;
    reason: string | null;
    presets: string[];
  } {
    return { ...this.presetStatus, presets: this.getExpressionPresetList() };
  }

  // ================= 🌟 程序化驱动（方案3：待机微动/注意力/工作姿态） =================

  /** 程序化驱动状态：idle/listening/speaking/thinking（speaking 微动幅度 ×3.5） */
  public setInteractionState(state: InteractionState): void {
    this.interactionMotion?.setState(state);
  }

  /** 注意力反应：用户开口/IM 语音到达时调用（0.9s 点头 + 眨眼曲线） */
  public beginInteractionAttention(): void {
    this.interactionMotion?.beginAttention();
  }

  /** 专注工作姿态开关（覆盖待机微动为低头专注姿态） */
  public setInteractionWork(work: boolean): void {
    this.interactionMotion?.setWork(work);
  }

  /**
   * 动作文件预加载：库默认在动作首次播放时才 fetch motion3.json（首次播放卡顿来源）。
   * 模型就绪后空闲预取全部动作，之后所有动作播放零网络等待。纯加载优化，与增强开关无关。
   */
  private preloadMotions(): void {
    const mgr = this.currentModel?.internalModel?.motionManager;
    const definitions = mgr?.definitions;
    if (!mgr || !definitions) return;
    if (this.preloadTimer) clearTimeout(this.preloadTimer);
    this.preloadTimer = setTimeout(() => {
      this.preloadTimer = null;
      // 2s 内换过模型 → 本次预取已作废（mgr 属于旧模型，loadMotion 只会 reject）
      if (this.currentModel?.internalModel?.motionManager !== mgr) return;
      const tasks: Promise<unknown>[] = [];
      for (const [group, motions] of Object.entries(definitions)) {
        if (!Array.isArray(motions)) continue;
        for (let i = 0; i < motions.length; i++) {
          tasks.push(mgr.loadMotion(group, i).catch(() => undefined));
        }
      }
      Promise.allSettled(tasks).then(results => {
        const ok = results.filter(r => r.status === 'fulfilled').length;
        if (import.meta.env.DEV) console.debug(`[Live2D] 动作预加载完成: ${ok}/${tasks.length}`);
      });
    }, PRELOAD_DELAY_MS);
  }

  /** 应用鼠标追踪开关：关闭时立即回正视线（窗口内交互已永久禁用，见 loadModel 的 autoInteract:false） */
  private applyMouseTracking(): void {
    if (!this.currentModel) return;
    if (!this.mouseTrackingEnabled) {
      if (this.gazeIdleTimer) { clearTimeout(this.gazeIdleTimer); this.gazeIdleTimer = null; }
      this.resetFocus(true);
    }
  }

  /**
   * 视线回正：焦点方向向量置 (0,0)。
   * 不能用 model.focus(0,0)——它把画布坐标经 toModelPosition + atan2 转成"方向向量"，
   * (0,0) 实际指向画布左上角（归一化后 ≈(-0.707, +0.707)，头部左转 21°），而非正对前方。
   * 回正必须直接重置 focusController 方向向量，updateFocus 才映射为 0 角度（L5438-5444）。
   * @param instant true=瞬移回正（开关关闭，立即切断追踪）；false=平滑回正（鼠标静止后
   *               缓缓回视——FocusController 物理平滑，加速度限速滑回正前方）
   */
  private resetFocus(instant: boolean): void {
    this.currentModel?.internalModel.focusController.focus(0, 0, instant);
    this.lastFocusX = 0;
    this.lastFocusY = 0;
  }

  /** Lazy-create PIXI.Application + WebGL context. Idempotent. */
  private ensureApp(): PIXI.Application {
    if (this.app) return this.app;

    // ⚠️ autoStart 必须 true（对齐 yuki 原始实现）：PIXI v6 的 Application 只有在
    // autoStart:true 时才把 render 回调挂到 ticker 并启动；置 false 后，
    // 全库唯一的手动渲染入口 renderFrame() 又无人调用 → ticker 空转、一帧不渲染。
    // 懒初始化语义不变：app 仍在 loadModel 内才创建，无模型不占 GPU；
    // 隐藏/暂停仍由 stopTicker() → ticker.stop() 控制（render 回调挂着但不跑）。
    this.app = new PIXI.Application({
      view: this.canvasElement,
      autoStart: true,
      backgroundAlpha: 0,
      resizeTo: window,
      resolution: Math.min(window.devicePixelRatio || 1, 2),
      antialias: true,
      preserveDrawingBuffer: true,
    });

    // WebGL context loss recovery
    this.canvasElement.addEventListener('webglcontextlost', (event) => {
      event.preventDefault();
      this.app?.ticker.stop();
      console.warn('[Live2D] WebGL context lost');
    });
    this.canvasElement.addEventListener('webglcontextrestored', () => {
      console.log('[Live2D] WebGL context restored, reloading...');
      if (this._lastModelUrl) {
        this.loadModel(this._lastModelUrl, this._lastScale, this._lastX, this._lastY).catch((err: unknown) => {
          console.error('[Live2D] Failed to reload model after context restore:', err);
        });
      }
      this.app?.ticker.start();
    });

    return this.app;
  }

  // 🌟 修改点：支持传入 scale, x, y
  //
  // 并发安全（世代令牌）：loadModel 有两个 await 检查点，每次都比对 this.loadToken。
  // clearModel() 递增令牌 → 任何「被后一次加载或清空取代」的旧加载在下个检查点自动作废。
  // 没有它时：快速连点两个模型（settings 每次点选都 emit MODEL_CHANGED，hub 监听器各自起
  // 独立异步链），两次加载都躲过对方的 clearModel(它发生在各自第一个 await 之前)，
  // 后 resolve 的当上 currentModel，先 resolve 的那个仍是 stage 子节点却已无人持有引用
  // → clearModel 永远清不到它 → 显存翻倍 + 双模型叠加渲染，且两次都 emit MODEL_LOADED
  // → UI 显示 ready、无任何报错。
  public async loadModel(modelUrl: string, scale: number, x: number, y: number) {
    // 1+2. 深度清理：无论新模型是否加载成功，先释放旧模型占用的 WebGL 纹理；
    //      同时递增世代令牌，作废所有在飞的旧加载（这一步必须在任何 await 之前）
    this.clearModel();
    const token = this.loadToken;

    // 3. 预检查：如果路径为空，清理后跳过
    if (!modelUrl) return;

    try {
      // 4. 确保 PIXI.Application 已创建（懒初始化——首次加载模型时才分配 WebGL 上下文）
      const app = this.ensureApp();

      // 5. 预检清洗（升级：允许缺失非必要文件）——
      //    拉取入口 JSON 并逐项探测引用文件：
      //    a) 必要文件（模型网格/贴图）缺失 → Live2DPreflightError 精确报错（直接上抛）；
      //    b) 非必要文件（物理/姿势/表情/动作/音效）缺失 → 剥离引用后降级加载；
      //    c) 预检自身环境异常（fetch 不可用等）→ 回退旧的直连加载，行为不回归。
      let modelSource: string | Record<string, unknown> = modelUrl;
      try {
        const { settings, warnings } = await preflightModelSettings(modelUrl);
        if (warnings.length > 0) {
          console.warn(`[Live2D] 模型缺失非必要文件，已自动降级加载：${warnings.join('；')}`);
        }
        modelSource = settings;
      } catch (err) {
        if (err instanceof Live2DPreflightError) throw err; // 明确诊断（必要文件缺失/Cubism 2 等）
        console.warn('[Live2D] 模型预检不可用，回退直连加载:', err);
      }

      // 检查点 1（预检后）：已被更新的一次加载/清空取代 → 直接退出（尚未创建模型，无需销毁）
      if (token !== this.loadToken) {
        if (import.meta.env.DEV) console.debug(`[Live2D] 加载已被换装或清空取代，放弃: ${modelUrl}`);
        return;
      }

      // 6. 执行加载：这是最容易报错的地方（网络、文件损坏、格式不支持）
      // autoInteract:false — 永久禁用窗口内交互跟踪（PixiJS canvas pointermove → focus 与全局 poller 冗余）
      const model = await Live2DModel.from(modelSource, { autoInteract: false }).catch(err => {
        // 捕获 Pixi-Live2D 内部的加载错误；若 SDK 当初是降级 resolve 的，
        // 补上真因（否则只报"Pixi渲染引擎错误"，排查方向会全错）
        const sdkFailure = getSdkFailureReason();
        const hint = sdkFailure ? `（Live2D Core SDK 未能加载：${sdkFailure}）` : '';
        throw new Error(`Pixi渲染引擎错误: ${err.message || '模型解析失败'}${hint}`);
      });

      // 检查点 2（模型创建后）：已过期 → 就地销毁这个孤儿模型，绝不入舞台
      // （入舞台后 currentModel 会被后一次加载覆盖，它就成了永远清不掉的残留节点）
      if (token !== this.loadToken) {
        try {
          model.destroy({ children: true, texture: true, baseTexture: true });
        } catch (e) {
          console.warn('[Live2D] 丢弃过期模型时跳过异常:', e);
        }
        if (import.meta.env.DEV) console.debug(`[Live2D] 加载已被换装或清空取代，已销毁过期模型: ${modelUrl}`);
        return;
      }

      this.currentModel = model;

      // 7. 应用配置
      model.scale.set(scale);
      model.x = x;
      model.y = y;

      // 8. 存储模型参数用于 WebGL 上下文恢复
      this._lastModelUrl = modelUrl;
      this._lastScale = scale;
      this._lastX = x;
      this._lastY = y;

      // 9. 挂载到舞台
      app.stage.addChild(model);
      console.log(`✅ 模型加载成功: ${modelUrl}`);

      // 启动渲染循环兜底（2026-09-20 桌宠黑屏修复）：
      // 「启动时无模型 → 之后导入」路径下，视图层的 startTicker（DeskPetView onMounted）
      // 与 useVisibilityTicker 初始 sync 都在 app 创建前空转（if (!this.app) return），
      // 此处再无人启动 ticker → autoStart:false 下一帧不渲染 → 桌宠只剩背景图。
      // 页面可见时在此确保渲染运行；隐藏时不抢启（R6.2.1 隐藏暂停语义，切回时由
      // visibilitychange/重新聚焦的 sync 恢复）。已启动时幂等，不干扰截帧流程的显式启停。
      if (!document.hidden) this.startTicker();

      // 口型独占（2026-09-21 参数仲裁）：库内 CubismEyeBlink 的 lipSync 分支会写
      // `Groups.LipSync.Ids` 声明的参数（cubism4.es.js:1767-1774）。模型若把
      // ParamMouthOpenY 声明给它，就会与 yeli 的 LipsyncController 争同一参数
      // （双方都按 0.5 权重混合 → 开合幅度不足、随机口型与音量口型互相抵消）。
      // 这里确定性地把库的 lipSync 目标清空，确保口型只由 yeli 驱动。
      this.detachLibraryLipSync();

      // 仅通知当前窗口，避免桌宠加载成功后主窗口也重新取景。
      await emitTo(appWindow.label, EVENT.MODEL_LOADED, { modelUrl, source: appWindow.label });

      // 窗口内交互永久禁用（autoInteract:false + interactive:false）：头部跟随完全由
      // 全局 poller（input://mouse-move）驱动，开关只控制全局跟踪，无冗余路径
      model.interactive = false;
      model.cursor = 'default';

      // 动作文件预加载（延迟 PRELOAD_DELAY_MS，等首帧渲染后空闲预取全部 motion3.json）
      this.preloadMotions();

      // 双通道表情预设目录（方案2）：约定 <模型目录>/expressions.json。
      // fire-and-forget：缺失/失败静默停用表情系统，绝不阻断模型加载
      void this.initExpressionPresets(modelUrl, token);

      // 程序化驱动（方案3）：同步挂载，待机微动/注意力反应/工作姿态
      this.interactionMotion = new InteractionMotionController(model);

      // 10. 注册鼠标追踪 — 带位置变动检测 + 空闲超时 + 窗口可见性过滤
      this.unlistenMouse?.();
      this.unlistenMouse = await listen(EVENT.GLOBAL_MOUSE_MOVE, (event) => {
        if (!this.currentModel) return;
        if (!this.mouseTrackingEnabled) return;  // 双保险：Rust poller 停摆竞态期间到达的事件直接忽略
        if (document.hidden) return;
        const [globalX, globalY] = event.payload as [number, number];
        const localX = (globalX - this.windowX) / window.devicePixelRatio;
        const localY = (globalY - this.windowY) / window.devicePixelRatio;

        // 位置未显著变化 → 跳过处理（Rust poller 每 8ms 轮询/16ms 节流发射，静止时零事件；
        // 死区拦截高 DPI 下亚像素级微移，避免 focusController 目标微抖）
        const moved = Math.abs(localX - this.lastFocusX) > 2 || Math.abs(localY - this.lastFocusY) > 2;
        if (!moved) return;
        this.lastFocusX = localX;
        this.lastFocusY = localY;

        // 增强调度：视线跟随属于"活动"，标记后 ACTIVITY_WINDOW_MS 内跑 60fps（平滑跟视）
        if (this.enhancedScheduler) this.notifyActivity();

        // 空闲超时：鼠标停止移动 500ms 后平滑回正视线（resetFocus(false) 缓缓回视，
        // 而非瞬移弹回；也不能用 focus(0,0)——经 atan2 转方向向量会指向画布角落而非正前方）
        if (this.gazeIdleTimer) clearTimeout(this.gazeIdleTimer);
        this.gazeIdleTimer = setTimeout(() => {
          this.resetFocus(false);
          this.gazeIdleTimer = null;
        }, 500);

        if (!this.mousePending) {
          this.mousePending = true;
          requestAnimationFrame(() => {
            if (this.currentModel) {
              this.currentModel.focus(localX, localY);
            }
            this.mousePending = false;
          });
        }
      });

    } catch (error: unknown) {
      // --- 🌟 兜底环节 🌟 ---

      // 0. 已被更新的一次加载/清空取代 → 本次失败不属于当前状态：
      //    不清理（会摧毁后一次加载已就位的模型）、不广播 MODEL_LOAD_ERROR（会把
      //    HubView 的 modelState 打成 'error' 盖住已经正常的画面）、不上抛
      if (token !== this.loadToken) {
        if (import.meta.env.DEV) console.debug(`[Live2D] 加载失败但已被换装或清空取代，忽略本次错误: ${modelUrl}`, error);
        return;
      }

      // A. 终端记录
      console.error('❌ [Live2DManager] 资源加载灾难:', error);

      // B. 彻底清理环境，防止出现半加载状态的残留纹理
      this.clearModel();

      // C. 仅通知当前窗口，避免其它窗口的模型状态被这次失败覆盖。
      const msg = error instanceof Error ? error.message : '未知渲染错误';
      await emitTo(appWindow.label, EVENT.MODEL_LOAD_ERROR, {
        path: modelUrl,
        message: msg,
        source: appWindow.label
      });

      // D. 抛出异常，让调用它的 composable (useLive2D) 也能感知
      throw error; 
    }
  }

  /**
   * 把库内 lipSync 的目标参数清空，确保 `ParamMouthOpenY` 只由 yeli 的
   * LipsyncController 驱动（2026-09-21 参数仲裁）。
   *
   * 背景：pixi-live2d-display 的 `CubismEyeBlink.updateParameters` 内含 lipSync 分支，
   * 会写 `_lipSyncParameterIds`（来自 `settings.getLipSyncParameters()`，即
   * `Groups.LipSync.Ids`）。模型若声明了该组，库与 yeli 就争同一参数 ——
   * 双方都按 0.5 权重混合，表现是嘴部开合幅度不足。
   *
   * 实现：把 `ParamMouthOpenY` 从 `internalModel.lipSyncIds` 移除。
   * 模型未声明 `LipSync`（Ids 为空，如 llny）时本方法无副作用。
   */
  private detachLibraryLipSync(): void {
    const internal = this.currentModel?.internalModel as unknown as {
      lipSyncIds?: string[];
    } | null;
    if (!internal) return;
    const lipSyncIds = internal.lipSyncIds;
    if (!Array.isArray(lipSyncIds) || lipSyncIds.length === 0) return; // 模型未声明 → 无冲突
    if (!lipSyncIds.includes('ParamMouthOpenY')) {
      if (import.meta.env.DEV) console.debug(`[Live2D] 模型 LipSync 组声明了 ${lipSyncIds.join(', ')}（不含 ParamMouthOpenY），不予干预`);
      return;
    }
    try {
      internal.lipSyncIds = lipSyncIds.filter(id => id !== 'ParamMouthOpenY');
      if (import.meta.env.DEV) console.debug('[Live2D] 已将 ParamMouthOpenY 从库内 lipSync 目标移除（口型独占 yeli）');
    } catch (e) {
      console.warn('[Live2D] 移除库内 lipSync 目标失败（口型可能与库内混合）:', e);
    }
  }

  // 🌟 获取当前模型（供外部 hit-test/lipsync 使用）
  public getModel(): Live2DModel | null {
    return this.currentModel;
  }

  // 🌟 获取 PixiJS Application（供外部 DPI 处理使用）
  public getApp(): PIXI.Application | null {
    return this.app;
  }

  // 🌟 获取 canvas 元素（供 hit-testing 使用）
  public getCanvas(): HTMLCanvasElement | null {
    return this.app ? (this.app.view as HTMLCanvasElement | null) : this.canvasElement;
  }

  // 🌟 DPI 变更处理：重新设置渲染器分辨率和尺寸
  public handleDpiChange(scaleFactor: number): void {
    if (!this.app) return;
    const newResolution = Math.min(scaleFactor, 2);
    this.app.renderer.resolution = newResolution;
    this.app.renderer.resize(window.innerWidth, window.innerHeight);
    if (import.meta.env.DEV) console.debug(`[Live2D] DPI changed to ${scaleFactor}, resolution set to ${newResolution}`);
  }

  // ================= 🌟 动作系统核心功能 🌟 =================

  // 1. 动态获取当前模型的所有动作分类及清单
  public getMotionList() {
    // ⚠️ 修正：使用 this.currentModel
    if (!this.currentModel || !this.currentModel.internalModel) return {};
    
    const definitions = this.currentModel.internalModel.motionManager.definitions;
    if (!definitions) return {};

    const list: Record<string, string[]> = {};
    Object.keys(definitions).forEach(group => {
      const motions = definitions[group];
      if (Array.isArray(motions)) {
        list[group] = motions.map((m: MotionFile, index: number) => {
          return m.File ? m.File?.split('/').pop()?.replace('.motion3.json', '') || `动作 ${index + 1}` : `动作 ${index + 1}`;
        });
      }
    });
    return list;
  }

  // 2. 播放指定的具体动作 (供动作面板点选使用；用户主动点选 → 增强模式下走 FORCE 优先级)
  public playSpecificMotion(group: string, index: number) {
    if (!this.currentModel) return;
    if (import.meta.env.DEV) console.debug(`▶️ 正在播放具体动作: 组[${group}] 索引[${index}]`);
    void this.playMotion(group, index, MotionPriority.FORCE);
  }

  // 3. 智能播放随机非待机动作 (供按钮或点击身体使用)
  public playRandomAction() {
    if (!this.currentModel || !this.currentModel.internalModel) return;

    const definitions = this.currentModel.internalModel.motionManager.definitions;
    if (!definitions) return;

    const allGroups = Object.keys(definitions);
    if (allGroups.length === 0) return;

    // 智能过滤：尽量排除 "Idle" (待机) 组
    let candidateGroups = allGroups.filter(name => !name.toLowerCase().includes('idle'));
    if (candidateGroups.length === 0) {
      candidateGroups = allGroups; // 兜底
    }

    const randomGroup = candidateGroups[Math.floor(Math.random() * candidateGroups.length)];
    if (import.meta.env.DEV) console.debug(`▶️ 随机触发动作组: ${randomGroup}`);
    void this.playMotion(randomGroup, undefined, MotionPriority.NORMAL);
  }

  // 🌟 新增：彻底清空当前桌宠模型的方法（强化版）
  public clearModel() {
    // 世代递增：作废所有在飞的加载（loadModel 的检查点比对 this.loadToken）
    this.loadToken++;
    // 清空待恢复的模型 URL：否则「删光模型/切空态」之后若发生 WebGL 上下文丢失-恢复，
    // webglcontextrestored 会拿旧 URL 重载已被删除的模型 → 必然 MODEL_LOAD_ERROR → 黑屏
    this._lastModelUrl = null;
    if (this.preloadTimer) { clearTimeout(this.preloadTimer); this.preloadTimer = null; }
    if (this.gazeIdleTimer) { clearTimeout(this.gazeIdleTimer); this.gazeIdleTimer = null; }
    // 双通道表情：注销 beforeModelUpdate 帧回调并清空引用（destroy 内部有 try-catch，
    // 模型销毁顺序竞争也不会炸）；换装后由新一次 loadModel 重新初始化
    this.expressionPresets?.destroy();
    this.expressionPresets = null;
    // 预设通道已撤 → 重算 preserveExpressionOnMotion（无增强调度时恢复旧语义），
    // 并重置诊断状态（否则残留的 ready 会让调用方以为通道还在）
    this.presetStatus = { state: 'inactive', url: null, source: null, reason: '模型已清空' };
    this.warnedPresetIds.clear();
    this.syncPreserveExpression();
    // 程序化驱动：还原 updateFocus wrap（destroy 内部有 try-catch）
    this.interactionMotion?.destroy();
    this.interactionMotion = null;
    this.unlistenMouse?.();
    this.unlistenMouse = null;
    // 注意：unlistenMoved（窗口位置跟踪）不在此清理——它属于 Manager 生命周期
    // 而非模型生命周期。此前误在此注销后，首次换模型即永久失效，windowX/Y 冻结
    // 导致鼠标视线跟随的坐标换算错位（改由 destroyApp 统一清理）。
    if (this.currentModel) {
      try {
        this.app?.stage.removeChild(this.currentModel);
        // ⚠️ 强制释放所有子节点、纹理、基础纹理
        this.currentModel.destroy({ 
          children: true, 
          texture: true, 
          baseTexture: true 
        });
      } catch (e) {
        console.warn("清空模型时跳过异常:", e);
      }
      this.currentModel = null;
      
      // 🛡️ 清理 PixiJS 全局纹理缓存，防止内存泄漏
      PIXI.utils.clearTextureCache();
      if (import.meta.env.DEV) console.debug("🧹 模型资源已深度清理");
    }
  }
  
  // 🌟🌟🌟 新增：内存监控工具（开发模式下使用）
  public getMemoryUsage() {
    if (!this.app) return { textures: 0, baseTextures: 0, modelsInStage: 0, timestamp: new Date().toISOString() };
    const textures = Object.keys(PIXI.utils.TextureCache).length;
    const baseTextures = Object.keys(PIXI.utils.BaseTextureCache).length;
    const modelsInStage = this.app.stage.children.length;
    
    const usage = {
      textures,
      baseTextures,
      modelsInStage,
      timestamp: new Date().toISOString()
    };
    
    if (import.meta.env.DEV) console.debug(`📊 PixiJS 内存状态 | 纹理: ${textures} | 基础纹理: ${baseTextures} | 舞台对象: ${modelsInStage}`);
    return usage;
  }
  
  // 🌟 定期清理孤儿纹理（可选：在空闲时调用）
  public cleanupOrphanedTextures() {
    // 仅在开发模式下输出日志
    if (import.meta.env.DEV) {
      this.getMemoryUsage();
    }
    PIXI.utils.clearTextureCache();
  }
  // 🌟🌟🌟 新增：为后台截帧引擎准备的"自爆程序" 🌟🌟🌟
  // 连同整个 WebGL 画布上下文一起炸掉，一滴显存都不留。
  //
  // ⚠️ removeView 参数（2026-09-21 与 yuki 对齐）：
  // yuki 原版用 `destroy(true, ...)`（removeView=true，把 canvas 从 DOM 摘除）。
  // yeli 曾改成 false（保留 canvas 复用），但 PIXI v6 的 `Application.destroy`
  // 无论 removeView 真假都会走 `ContextSystem.destroy() → loseContext()` 释放 WebGL 上下文
  // —— 保留的 canvas 此时挂着一个**已丢失的 context**，若直接在其上再 `new Live2DManager()`
  // 可能拿到空白画面（剪影二次截帧为空）。
  // 这里改回 yuki 语义（removeView=true），并额外显式放弃引用：下次 `new Live2DManager`
  // 会在 Vue 常驻的 hiddenCanvas 上重新建 context（该 canvas 由模板持有，不随 destroy 移除）。
  public destroyApp() {
    this.clearModel();
    if (this.expressionResetTimer) { clearTimeout(this.expressionResetTimer); this.expressionResetTimer = null; }
    this.unlistenToggle?.();
    this.unlistenToggle = null;
    this.unlistenEnhancedCfg?.();
    this.unlistenEnhancedCfg = null;
    this.unlistenMoved?.();
    this.unlistenMoved = null;
    if (this.app) {
      // removeView: true — 对齐 yuki；canvas 本身由 Vue 模板常驻，不依赖此处保留
      this.app.destroy(true, { children: true, texture: true, baseTexture: true });
      this.app = null;
      PIXI.utils.clearTextureCache();
    }
  }
  // 🌟 新增：独立控制缩放
  public setScale(scale: number) {
    if (this.currentModel) {
      this.currentModel.scale.set(scale);
    }
  }

  // 🌟 新增：独立控制位置
  public setPosition(x: number, y: number) {
    if (this.currentModel) {
      this.currentModel.x = x;
      this.currentModel.y = y;
    }
  }

  /**
   * 桌宠模式：自适应缩放 + 居中。
   * 忽略注册表 defX/defY（那是按 hub 画布调的绝对像素，在小窗口必然偏心），
   * 按当前画布尺寸重算：先按 maxCoverage 比例缩放至完整可见，再居中。
   */
  public fitAndCenterModel(maxCoverage = 0.92): void {
    const model = this.currentModel;
    if (!model || !this.app) return;

    const canvasW = this.app.screen.width;
    const canvasH = this.app.screen.height;
    if (canvasW <= 0 || canvasH <= 0) return;

    // 以当前缩放测量边界（position 归零后 bounds 偏移即锚点偏移）
    const scale0 = model.scale.x;
    model.position.set(0, 0);
    const b0 = model.getBounds();
    if (b0.width <= 0 || b0.height <= 0 || scale0 <= 0) {
      model.scale.set(scale0);
      return;
    }

    // 边界随 scale 线性缩放 → 目标 scale 一次算出
    const fitScale = scale0 * Math.min(canvasW / b0.width, canvasH / b0.height) * maxCoverage;
    model.scale.set(fitScale);

    // 缩放后重测边界并居中（bounds.x 为 position(0,0) 下的锚点偏移）
    const b1 = model.getBounds();
    model.x = (canvasW - b1.width) / 2 - b1.x;
    model.y = (canvasH - b1.height) / 2 - b1.y;
  }

  /**
   * 画幅适配（对齐 AAAAGENT 的 framing 语义，2026-09-20）。
   *
   * 为什么不能用注册表里的 defScale：那个系数是「缩放倍率」，乘的是模型**内部像素尺寸**
   * （由 moc3 决定，与贴图无关）。实测 llny 的内部尺寸是 4165×6785（4K 级画布），
   * scale=0.26 之后仍高达 1083×1764 —— 画布只有 1225×850，模型纵向溢出 208%，
   * 可见区只剩中间一条，看起来就像「什么都没渲染」。而 0.26 对 2048 级模型是合适的，
   * 所以问题只在换用高分辨率画布模型时暴露 —— 绝对系数天然不可移植。
   *
   * AAAAGENT 的做法正是不用绝对系数：模型高度归一化（setHeight(1.9)）后只调 zoom
   * （full=1 / half=3.2），用 translateY 决定取景位置。注意 full 时模型高 1.9 单位
   * 本身就大于画布 1 单位——**是刻意溢出**：Live2D 导出画布通常远大于角色轮廓
   * （4096 画布里人物只占中间），按高度溢出反而让构图饱满；若强行「完整可见」，
   * 角色会缩成很小一块、四周大片空白。
   *
   * 因此本方法一律**以高度为基准**定 scale，再由 `zoom` 决定取景倍率：
   *   - zoom = 1   → 模型整幅高度映射到画布（构图饱满，上下边缘可能裁掉少量空白）
   *   - zoom > 1   → 放大取景，只看头肩/半身
   *
   * @param mode 'full' = 常规构图（高度贴合）；'half' = 半身取景（按视野倍率放大并上移）
   */
  public applyFraming(mode: 'full' | 'half'): void {
    const model = this.currentModel;
    if (!model || !this.app) return;

    const canvasW = this.app.screen.width;
    const canvasH = this.app.screen.height;
    if (canvasW <= 0 || canvasH <= 0) return;

    // 量出 scale=1 时的包围盒：scale 归一到 1、position 归零，bounds 即模型原始尺寸
    const prevScale = model.scale.x;
    model.scale.set(1);
    model.position.set(0, 0);
    const b = model.getBounds();
    if (b.width <= 0 || b.height <= 0) {
      model.scale.set(prevScale);
      return;
    }

    // 以高度为唯一基准（对齐 AAAAGENT 的 setHeight 归一化）
    // full: 模型高度正好等于画布高度（含上下留白，构图自然）
    // half: 放大 2.2 倍 → 可见区约为模型高度的 45%，即头部到胸口
    const zoom = mode === 'half' ? 2.2 : 1;
    const target = (canvasH / b.height) * zoom;
    model.scale.set(target);

    // 水平居中（用缩放后的包围盒宽度）
    const scaledW = b.width * target;
    model.x = (canvasW - scaledW) / 2 - b.x * target;

    // 纵向定位：full → 模型顶端贴画布顶；half → 再上移，让头部进入取景区
    const scaledH = b.height * target;
    model.y = mode === 'half'
      ? -b.y * target - scaledH * 0.06   // 上移 6% 模型高度，头顶留一点余量
      : -b.y * target;
  }

  public startDragging() {
    appWindow.startDragging();
  }

  // 🌟 供视图层节流渲染循环调用：手动渲染一帧（封装 private app，避免视图直接触碰内部）
  public renderFrame() {
    if (!this.app) return;
    this.app.renderer.render(this.app.stage);
  }

  // 🌟 启动 PixiJS ticker：默认 30fps；增强模式叠加 fps 自适应回调（活动期 60fps / 空闲回落 30fps）
  public startTicker() {
    if (!this.app) return;  // no model loaded yet
    this.app.ticker.maxFPS = this.enhancedScheduler ? FPS_ACTIVE : FPS_IDLE;
    this.app.ticker.remove(this.fpsAdaptiveTick);
    if (this.enhancedScheduler) this.app.ticker.add(this.fpsAdaptiveTick);
    this.app.ticker.start();
  }

  // 🌟 暂停 PixiJS ticker（窗口隐藏/最小化时调用，释放 GPU）
  public stopTicker() {
    this.app?.ticker.stop();
  }

}