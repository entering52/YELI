import { ref } from 'vue'
import { getDatabaseStats } from '@/core/Database'
import { useRustConfig } from '@/composables/useRustConfig'
import { isConfigDegradedError } from '@/api/rpc'
import { animaGetMood, animaStats } from '@/api/anima'

export function useAppInit() {
  const isInitialized = ref(false)
  const companionDays = ref(0)
  const currentMood = ref('')
  const memoryCount = ref(0)
  const interactionCount = ref(0)

  async function loadData() {
    const installDate = (await useRustConfig().get<string>('yeli_install_date')) ?? ''
    if (installDate) {
      const days = Math.floor((Date.now() - new Date(installDate).getTime()) / (1000 * 60 * 60 * 24))
      companionDays.value = Math.max(0, days)
    } else {
      try {
        await useRustConfig().set('yeli_install_date', new Date().toISOString())
      } catch (err) {
        if (!isConfigDegradedError(err)) {
          console.error('[AppInit] 保存安装日期失败（非配置降级）:', err)
        }
        // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉；初始化流程照常继续
      }
    }
    // P5: mood 与 anima stats 相互独立，并行拉取（各自 catch 回退）省一次 IPC 往返
    const [mood, anima] = await Promise.all([
      animaGetMood().catch(() => null),
      animaStats().catch(() => null),
    ])
    // yeli_current_mood：优先取 Rust Anima 实时心境（真实数据源），成功后回写配置让死键复活
    if (mood) {
      currentMood.value = mood.description
      try {
        await useRustConfig().set('yeli_current_mood', mood.description)
      } catch (err) {
        if (!isConfigDegradedError(err)) {
          console.error('[AppInit] 写回心境配置失败（非配置降级）:', err)
        }
      }
    } else {
      currentMood.value = (await useRustConfig().get<string>('yeli_current_mood')) ?? '开心'
    }
    // 记忆计数：Anima 记忆总条数（活跃 + 潜意识），Anima 未就绪时回退聊条数
    if (anima) {
      memoryCount.value = anima.active_count + anima.subconscious_count
    } else {
      const stats = await getDatabaseStats()
      memoryCount.value = stats.total
    }
  }

  async function initialize() {
    const perf = import.meta.env.DEV

    // 前端不再初始化任何数据库（阶段三 Commit 3）：旧库合并 + schema 迁移（原 initDB）由 Rust
    // `db_merge::run_startup` 在 app setup 里、窗口创建前同步幂等执行完毕；task / task_event /
    // delegation_verification 的建表在 Rust `task_store` 每个入口幂等 ensure。
    // （initMemoryTables 已随文件记忆索引整链退役，2026-09-23 裁决 D3——两表由迁移 v8/v9 DROP。）

    if (perf) performance.mark('load-data-start')
    await loadData()
    if (perf) { performance.mark('load-data-end'); performance.measure('loadData', 'load-data-start', 'load-data-end') }

    isInitialized.value = true
  }

  return { isInitialized, companionDays, currentMood, memoryCount, interactionCount, initialize }
}
