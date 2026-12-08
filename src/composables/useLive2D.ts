// src/composables/useLive2D.ts
import { ref, computed, onScopeDispose } from 'vue';
// ⚙️ Live2DManager（pixi.js + pixi-live2d-display/cubism4）绝不能在这里静态导入：cubism4 模块求值期就要求
// window.Live2DCubismCore 已存在，而 SDK 现在按需加载（index.html 不再同步注入）。这里只用 type import，
// 真实加载走 ensureManager()：loadLive2DSDK → 动态 import → new Live2DManager。
import type { Live2DManager } from '@/core/Live2DManager';
import { loadLive2DSDK, getSdkFailureReason } from '@/core/live2dSdk';
import type { ModelEntry } from '@/types/config';
import { useRustConfig } from '@/composables/useRustConfig';
import { isConfigDegradedError } from '@/api/rpc';
import { listen } from '@tauri-apps/api/event';
import { EVENT } from '@/types/events';
import { useLipsync } from '@/composables/useLipsync';
import { setActiveManager } from '@/live2d/bridge';
import type { UnlistenRegistry } from '@/composables/useTauriEvents';

// P2: shared model lookup — used by useLive2D (x2) and useMotion
export async function getModelById(activeId: string): Promise<{ id: string; path: string; defScale?: number; defX?: number; defY?: number } | null> {
  const models = (await useRustConfig().get<ModelEntry[]>('yeli_models')) ?? [];
  if (!activeId || models.length === 0) return null;
  return models.find((m) => m.id === activeId) ?? null;
}

export function useLive2D() {
  // ================== 1. 状态与引用 ==================
  const live2dCanvas = ref<HTMLCanvasElement | null>(null);
  let manager: Live2DManager | null = null;
  const lipsync = useLipsync();

  const isModelManagerOpen = ref(false);
  const isModelHidden = ref(false);

  // 模型与换装数据
  // 打包不带任何内置模型：新用户默认空库 → 走空态引导（不加载 SDK、不建 WebGL），
  // 在设置页导入并启用模型后由 MODEL_CHANGED 现场懒加载。
  const modelRegistry = ref<ModelEntry[]>([]);
  const currentModelId = ref('');
  // 空库时返回 null 而不是 undefined：StatusPanel 的 model prop 声明为 Object | Null，
  // undefined 不匹配任何类型，每次启动都会刷一条 Vue 警告（2026-10-22）。
  const activeModel = computed(() => modelRegistry.value.find(m => m.id === currentModelId.value) || modelRegistry.value[0] || null);

  // ================== 2. 核心方法 ==================
  const getManager = () => manager;
  const getLipsync = () => lipsync;

  const loadRegistry = async () => {
    // P11: models 与 active_id 相互独立，并行拉取省一次 IPC 往返
    const [saved, activeId] = await Promise.all([
      useRustConfig().get<ModelEntry[]>('yeli_models'),
      useRustConfig().get<string>('yeli_active_id'),
    ]);
    modelRegistry.value = saved ?? [];
    currentModelId.value = activeId ?? '';
  };

  const saveRegistry = async () => {
    try {
      await useRustConfig().set('yeli_models', modelRegistry.value);
      await useRustConfig().set('yeli_active_id', currentModelId.value);
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[useLive2D] 保存模型注册表失败（非配置降级）:', err);
      }
      // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
    }
  };

  const onScaleChange = async () => { if (!activeModel.value) return; manager?.setScale(activeModel.value.defScale); await saveRegistry(); };
  const onPosChange = async () => { if (!activeModel.value) return; manager?.setPosition(activeModel.value.defX, activeModel.value.defY); await saveRegistry(); };

  /**
   * 按需创建 Live2DManager（只有「确定要渲染模型」时才调用）：
   *   loadLive2DSDK → 校验失败原因 → 动态 import Live2DManager → new（绑定 canvas）→ 登记到桥。
   * - 幂等：已有 manager 直接复用；并发调用（initEngine 与 MODEL_CHANGED 撞车）共享同一次加载。
   * - R6.1.4 防重入：重复初始化复用同一实例，不 destroy 再重建——同一 canvas 上 destroyApp 会
   *   loseContext 且无法恢复（Pixi v6 ContextSystem.destroy → loseContext，webglcontextlost
   *   处理不 restore），复用同一实例 + loadModel 内部 clearModel 即可干净重载。
   * - SDK 不可用 / 动态 import 失败 → 抛错交给调用方（视图据此置 error 态）。
   * - 加载期间 canvas 已卸载 → 返回 null（不建 WebGL 上下文）。
   */
  let managerLoading: Promise<Live2DManager | null> | null = null;
  const ensureManager = (): Promise<Live2DManager | null> => {
    if (manager) return Promise.resolve(manager);
    managerLoading ??= (async () => {
      await loadLive2DSDK();
      const sdkFailure = getSdkFailureReason();
      if (sdkFailure) throw new Error(`Live2D Core SDK 未能加载：${sdkFailure}`);
      const { Live2DManager } = await import('@/core/Live2DManager');
      const canvas = live2dCanvas.value;
      if (!canvas) return null;
      manager ??= new Live2DManager(canvas);
      // 登记到模块级桥：useTTS 等无 manager 引用的 composable 据此驱动说话态/表情（方案2/3）
      setActiveManager(manager);
      return manager;
    })().finally(() => { managerLoading = null; });
    return managerLoading;
  };

  /**
   * 模型加载后创建口型同步控制器
   */
  const ensureLipsyncCreated = (): void => {
    if (!manager) return;
    const model = manager.getModel();
    if (!model) return;
    const ctrl = lipsync.getController();
    // 必须按「模型」判等而非「有无 controller」：换装成功后旧 controller 仍绑着已销毁的
    // 旧模型，旧判断（!getController()）会直接跳过重建 → 口型写进旧模型 → 换装后嘴不动。
    // createController 内部先 destroy 旧的，此处不必额外调。
    if (ctrl && ctrl.isBoundTo(model)) return;
    lipsync.createController(model);
  };

  // P15: 收敛松散 Function 类型；气泡回调统一签名（与 setupModelChangeListener 一致）
  type SpeechBubbleFn = (msg: string, duration?: number) => void;
  // P15: 欢迎语定时器句柄——重入时清旧，作用域销毁时兜底清理（避免组件卸载后 1s 仍触发回调）
  let welcomeTimer: number | undefined;

  /**
   * 初始化引擎与开机问候
   *
   * 先读配置、再决定要不要碰渲染栈：无目标模型 → 不加载 SDK、不动态 import Live2DManager、
   * 不建 WebGL 上下文，直接返回 false（调用方置 'empty' 空态）。
   * SDK / 动态 import 失败会 reject（调用方 catch 置 'error' 态）。
   */
  const initEngine = async (triggerSpeechBubble: SpeechBubbleFn): Promise<boolean> => {
    if (!live2dCanvas.value) return false;

    // P11: active_id 与 models 并行读取（原 getModelById 内部再读一次 models = 3 次串行 IPC）
    const [activeId, models] = await Promise.all([
      useRustConfig().get<string>('yeli_active_id'),
      useRustConfig().get<ModelEntry[]>('yeli_models'),
    ]);
    const targetModel = (!activeId || !models?.length)
      ? null
      : (models.find((m) => m.id === activeId) ?? null);

    if (!targetModel) {
      // 无目标模型 → 调用方据此置 'empty' 态（空态引导，不白屏）。
      // 已有 manager（重试/重入时模型被删光）才需要清场；没有就什么都不碰。
      manager?.clearModel();
      return false;
    }

    // 有目标模型：SDK → Live2DManager（动态）→ 实例；失败向上抛
    const mgr = await ensureManager();
    if (!mgr) return false; // 加载期间 canvas 已卸载

    try {
      await mgr.loadModel(targetModel.path, targetModel.defScale ?? 0.1, targetModel.defX ?? 0, targetModel.defY ?? 0);
      ensureLipsyncCreated();
      window.clearTimeout(welcomeTimer);
      welcomeTimer = window.setTimeout(() => { triggerSpeechBubble("主人，欢迎回来！有什么吩咐吗？"); }, 1000);
      return true;
    } catch (error) {
      console.error("初始模型加载失败:", error);
      mgr.clearModel();
      lipsync.destroyController();
      triggerSpeechBubble("哎呀... 启动时没能叫醒夜璃，模型文件好像出错了。");
      // error 态由 MODEL_LOAD_ERROR 事件驱动视图置 error；此处仅告知调用方未加载
      return false;
    }
  };

  /**
   * 监听换装广播
   * @param listeners 事件登记器（R47）：由调用方在卸载时 dispose，竞态安全
   */
  const setupModelChangeListener = async (listeners: UnlistenRegistry, triggerSpeechBubble?: (msg: string, duration?: number) => void) => {
    // （签名见上方 SpeechBubbleFn 定义处注释）
    listeners.track(
      await listen(EVENT.MODEL_CHANGED, async (event) => {
        const newModelId = event.payload as string;

        if (!newModelId || newModelId === '') {
          if (manager) manager.clearModel();
          lipsync.destroyController();
          return;
        }

        const targetModel = await getModelById(newModelId);
        if (!targetModel) {
          console.warn(`[useLive2D] 换装事件携带的模型 id 未在注册表中找到: ${newModelId}`);
          return;
        }
        // 启动时无模型 → manager 尚未创建：在此现场懒加载（SDK + Live2DManager），无需重启
        const coldStart = !manager;
        if (coldStart && !live2dCanvas.value) {
          console.warn(`[useLive2D] 收到换装事件但本窗口没有 Live2D 画布，跳过懒加载: ${newModelId}`);
          return;
        }
        try {
          const mgr = await ensureManager();
          if (!mgr) return; // 加载期间 canvas 已卸载
          await mgr.loadModel(
            targetModel.path,
            // 与 initEngine 同语义（?? 而非 ||）：defScale=0 是合法值，不能被吞成默认 0.1
            targetModel.defScale ?? 0.1,
            targetModel.defX ?? 0,
            targetModel.defY ?? 0
          );
          // 同步更新当前选中的模型 ID
          currentModelId.value = newModelId;
          // 刷新注册表：保证 activeModel computed 与远端配置一致（上传后自动激活场景）
          modelRegistry.value = (await useRustConfig().get<ModelEntry[]>('yeli_models')) ?? modelRegistry.value;
          ensureLipsyncCreated();
          // 冷启动：启动期 hub/桌宠因无模型没起渲染循环，这里补启。
          // 取景不在此处做：loadModel 已按窗口广播 MODEL_LOADED，由各视图自己的监听按本窗口语义取景
          //（hub = applyFraming('half')；桌宠 = fitAndCenterModel）——此处再强套 'half' 会盖掉桌宠的取景。
          if (coldStart) mgr.startTicker();
        } catch (error) {
          console.error("换装失败:", error);
          lipsync.destroyController();
          if (triggerSpeechBubble) {
            triggerSpeechBubble("呜呜，这件衣服好像弄脏（损坏）了，换不上去了...");
          }
        }
      })
    );
  };

  // ================== 3. 暴露接口 ==================
  // P15: 作用域销毁兜底——welcomeTimer 未到期时取消（调用方均在组件 setup 顶层调用本 composable）
  onScopeDispose(() => { window.clearTimeout(welcomeTimer); });

  return {
    live2dCanvas, isModelManagerOpen, isModelHidden, activeModel,
    getManager, getLipsync, loadRegistry, onScaleChange, onPosChange, initEngine, setupModelChangeListener
  };
}
