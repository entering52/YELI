// src/composables/useLive2D.ts
import { ref, computed, onScopeDispose } from 'vue';
import { Live2DManager } from '@/core/Live2DManager';
import type { ModelEntry } from '@/types/config';
import { useRustConfig } from '@/composables/useRustConfig';
import { isConfigDegradedError } from '@/api/rpc';
import { listen } from '@tauri-apps/api/event';
import { EVENT } from '@/types/events';
import { useLipsync } from '@/composables/useLipsync';
import { setActiveManager } from '@/live2d/bridge';
import { ensureBuiltinModel } from '@/core/modelRegistry';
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
  // L3-3: 默认注册表不再硬编码幻影路径 —— 空库由 ensureBuiltinModel 注入内置条目
  //（resources/models/ele_a0 存在）或走空态引导（不存在），首启不再加载幻影进 error。
  const modelRegistry = ref<ModelEntry[]>([]);
  const currentModelId = ref('');
  // 空库时返回 null 而不是 undefined：StatusPanel 的 model prop 声明为 Object | Null，
  // undefined 不匹配任何类型，每次启动都会刷一条 Vue 警告（2026-10-22）。
  const activeModel = computed(() => modelRegistry.value.find(m => m.id === currentModelId.value) || modelRegistry.value[0] || null);

  // ================== 2. 核心方法 ==================
  const getManager = () => manager;
  const getLipsync = () => lipsync;

  const loadRegistry = async () => {
    // L3-3: 空库先尝试内置默认模型 seed（幂等；无内置资产则走空态引导）
    await ensureBuiltinModel();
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
   */
  const initEngine = async (triggerSpeechBubble: SpeechBubbleFn): Promise<boolean> => {
    if (!live2dCanvas.value) return false;

    // R6.1.4: 防重入 —— 重复初始化（如 retryLoadModel 重试）时复用现有 manager，
    // 不 destroy 再重建：同一 canvas 上 destroyApp 会 loseContext 且无法恢复（
    // Pixi v6 ContextSystem.destroy → loseContext，webglcontextlost 处理不 restore），
    // 复用同一实例 + loadModel 内部 clearModel 即可干净重载
    manager ??= new Live2DManager(live2dCanvas.value);
    // 登记到模块级桥：useTTS 等无 manager 引用的 composable 据此驱动说话态/表情（方案2/3）
    setActiveManager(manager);

    // P11: active_id 与 models 并行读取（原 getModelById 内部再读一次 models = 3 次串行 IPC）
    const [activeId, models] = await Promise.all([
      useRustConfig().get<string>('yeli_active_id'),
      useRustConfig().get<ModelEntry[]>('yeli_models'),
    ]);
    const targetModel = (!activeId || !models?.length)
      ? null
      : (models.find((m) => m.id === activeId) ?? null);

    if (targetModel && manager) {
      try {
        await manager.loadModel(targetModel.path, targetModel.defScale ?? 0.1, targetModel.defX ?? 0, targetModel.defY ?? 0);
        ensureLipsyncCreated();
        window.clearTimeout(welcomeTimer);
        welcomeTimer = window.setTimeout(() => { triggerSpeechBubble("主人，欢迎回来！有什么吩咐吗？"); }, 1000);
        return true;
      } catch (error) {
        console.error("初始模型加载失败:", error);
        manager.clearModel();
        lipsync.destroyController();
        triggerSpeechBubble("哎呀... 启动时没能叫醒夜璃，模型文件好像出错了。");
        // error 态由 MODEL_LOAD_ERROR 事件驱动视图置 error；此处仅告知调用方未加载
        return false;
      }
    } else {
      // L3-3: 无目标模型 → 调用方据此置 'empty' 态（空态引导，不白屏）
      manager.clearModel();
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
        if (manager) {
            try {
              await manager.loadModel(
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
            } catch (error) {
              console.error("换装失败:", error);
              lipsync.destroyController();
              if (triggerSpeechBubble) {
                triggerSpeechBubble("呜呜，这件衣服好像弄脏（损坏）了，换不上去了...");
              }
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
