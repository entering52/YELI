// src/composables/useMotion.ts
import { ref } from 'vue';
import { getErrorMessage } from '@/core/errors';
import { MotionAliasStore } from '@/core/MotionAliasStore';
import { useRustConfig } from '@/composables/useRustConfig';
import { getModelById } from '@/composables/useLive2D';
import type { Live2DManager } from '@/core/Live2DManager';

export function useMotion() {
  // ================== 1. 状态定义 ==================
  const isActionListOpen = ref(false);
  const currentMotions = ref<Record<string, string[]>>({});
  const isEditingActions = ref(false);
  const savedAliases = ref<Record<string, string>>({});
  const editingAliases = ref<Record<string, string>>({});

  let motionAliasStore: MotionAliasStore | null = null;

  // ================== 2. 核心方法 ==================

  // 打开动作面板并读取硬盘数据
  const openActionPanel = async (manager: Live2DManager | null, triggerSpeechBubble: Function, closeMenuFn: Function) => {
    if (!manager) {
      triggerSpeechBubble('模型还没准备好哦~', 3000);
      return;
    }

    try {
      currentMotions.value = manager.getMotionList();

      let targetModelUrl = 'default_model';
      const activeId = (await useRustConfig().get<string>('yeli_active_id')) ?? '';
      const model = await getModelById(activeId);
      if (model?.path) targetModelUrl = model.path;

      motionAliasStore = new MotionAliasStore(targetModelUrl);
      const rawData = await motionAliasStore.getAliases();

      savedAliases.value = JSON.parse(JSON.stringify(rawData || {}));
      editingAliases.value = JSON.parse(JSON.stringify(rawData || {}));

      isActionListOpen.value = true;
      isEditingActions.value = false;

      closeMenuFn();

    } catch (err: unknown) {
      console.error("❌ 动作面板崩溃:", err);
      triggerSpeechBubble(`呜...读取动作列表失败了: ${getErrorMessage(err)}`, 6000);
    }
  };

  // 切换编辑/展示模式
  const toggleActionEditMode = () => {
    if (isEditingActions.value) {
      isEditingActions.value = false;
      editingAliases.value = { ...savedAliases.value };
    } else {
      isEditingActions.value = true;
    }
  };

  // 保存动作重命名到硬盘
  const saveMotionAliases = async (triggerSpeechBubble: Function) => {
    if (motionAliasStore) {
      const plainData = JSON.parse(JSON.stringify(editingAliases.value));
      await motionAliasStore.saveAliases(plainData);

      savedAliases.value = { ...plainData };
      isEditingActions.value = false;
      triggerSpeechBubble('好耶！所有的动作都被贴上专属标签啦！', 4000);
    }
  };

  // 播放指定的动作
  const playAction = (manager: Live2DManager | null, group: string, index: number) => {
    if (manager) {
      manager.playSpecificMotion(group, index);
    }
  };

  // ================== 3. 对外暴露接口 ==================
  return {
    isActionListOpen, currentMotions, isEditingActions, savedAliases, editingAliases,
    openActionPanel, toggleActionEditMode, saveMotionAliases, playAction
  };
}
