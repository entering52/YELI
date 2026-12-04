// src/composables/useLipsync.ts
// 口型同步控制器 — 消费后端 RMS 音量数组（docs/Live2D驱动接入设计.md 方案1）
// 由 useLive2D 在模型加载后初始化，useTTS 在播放期间驱动，useChat 在无 TTS 时提供随机动画
// 2026-09-20：移除前端 AnalyserNode 特征提取路径（D1：音频特征计算只在 Rust 一处）
import { shallowRef } from 'vue'
import { LipsyncController } from '@/live2d/lipsync'
import type { Live2DModel } from 'pixi-live2d-display/cubism4'

// 模块级共享状态：确保不同 composable 实例访问同一控制器
const controller = shallowRef<LipsyncController | null>(null)
let randomAnimTimer: ReturnType<typeof setInterval> | null = null

export function useLipsync() {
  /**
   * 在模型加载后创建 LipsyncController
   */
  const createController = (model: Live2DModel): LipsyncController => {
    destroyController()
    const ctrl = new LipsyncController(model)
    controller.value = ctrl
    return ctrl
  }

  /**
   * 播放后端 RMS 音量数组（TTS 播放期间唯一口型驱动；与 audio.play() 同时钟启动）
   */
  const playVolumes = (volumes: number[], sliceMs: number): void => {
    controller.value?.playVolumes(volumes, sliceMs)
  }

  /**
   * 关闭口型：immediate=true 立即归零（打断），false 平滑 ≤200ms 收口（自然结束）
   */
  const close = (immediate: boolean = false): void => {
    controller.value?.close(immediate)
  }

  /**
   * 文字模式（无 TTS 音频）：启动随机口型动画，模拟说话感
   * 也用作外部引擎音量缺失（空 volumes）时的降级兜底
   */
  const startRandomAnimation = (): void => {
    stopRandomAnimation()
    const ctrl = controller.value
    if (!ctrl) return
    randomAnimTimer = setInterval(() => {
      ctrl.applyRandom()
    }, 150)
  }

  /**
   * 停止随机口型动画并平滑关闭（兜底停表入口）。
   * 无条件 close(false) 是有意的：applyRandom 会把 currentValue 留在非零值，
   * 若只在计时器存在时收口，任何提前清表的路径都会让嘴型卡在张开状态。
   * close(false) 在已归零时是幂等的（lipsync.ts:127 早返回），重复调用无副作用。
   */
  const stopRandomAnimation = (): void => {
    if (randomAnimTimer !== null) {
      clearInterval(randomAnimTimer)
      randomAnimTimer = null
    }
    close(false)
  }

  /**
   * 销毁控制器和所有关联资源
   */
  const destroyController = (): void => {
    if (randomAnimTimer !== null) {
      clearInterval(randomAnimTimer)
      randomAnimTimer = null
    }
    if (controller.value) {
      controller.value.destroy()
      controller.value = null
    }
  }

  /**
   * 获取当前控制器（只读，供外部检查状态）
   */
  const getController = (): LipsyncController | null => {
    return controller.value
  }

  /**
   * 随机口型定时器是否在运行（只读诊断；供兜底停表的单测断言与外部排查）
   */
  const isRandomAnimating = (): boolean => randomAnimTimer !== null

  return {
    createController,
    playVolumes,
    close,
    startRandomAnimation,
    stopRandomAnimation,
    isRandomAnimating,
    destroyController,
    getController,
  }
}
