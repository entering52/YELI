<script setup lang="ts">
import { ref, reactive, onMounted } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import { isConfigDegradedError } from '@/api/rpc'
import { copyToAppData, clearHubBackground } from '@/api/fs'
import { THEME_REGISTRY, applyTheme, normalizeTheme, type ThemeId } from '@/core/theme'

const rc = useRustConfig()

const themeRegistry = THEME_REGISTRY
const activeThemeId = ref<ThemeId>('dark')

const loadTheme = async () => {
  const saved = (await rc.get<string>('theme')) ?? 'dark'
  activeThemeId.value = normalizeTheme(saved)
}
const switchTheme = async (id: ThemeId) => {
  // 乐观更新：降级时主题本次运行仍生效，重启后回默认——正是 banner 描述的语义
  activeThemeId.value = applyTheme(id)
  try {
    await rc.set('theme', id)
  } catch (err) {
    if (!isConfigDegradedError(err)) console.error('[theme] save failed:', err)
    // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现，此处吞掉（乐观更新已生效）
  }
}

// ── 主界面背景 ──
interface HubBg { imagePath: string; bgColor: string; bgBlur: number; bgOpacity: number }
const defaultHubBg: HubBg = { imagePath: '', bgColor: '', bgBlur: 0, bgOpacity: 0.15 }
const hubBg = reactive<HubBg>({ ...defaultHubBg })

async function loadHubBg() {
  const saved = await rc.get<HubBg>('hub.background')
  if (saved) Object.assign(hubBg, saved)
}

async function saveHubBg() {
  try {
    await rc.set('hub.background', {
      imagePath: hubBg.imagePath,
      bgColor: hubBg.bgColor,
      bgBlur: hubBg.bgBlur,
      bgOpacity: hubBg.bgOpacity,
    })
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：@input 每事件触发，降级时吞掉避免未处理拒绝；降级状态由全局 banner 呈现
  }
}

async function selectHubBgImage() {
  const { open } = await import('@tauri-apps/plugin-dialog')
  const selected = await open({
    multiple: false,
    filters: [{ name: '图片', extensions: ['jpg', 'jpeg', 'png', 'gif', 'webp', 'bmp'] }],
  })
  if (!selected) return
  const ext = selected.split('.').pop() || 'jpg'
  const oldPath = hubBg.imagePath
  // 唯一文件名（时间戳）：URL 随之变化 → WebView 不再命中旧缓存，实时替换生效。
  // 前缀必须是 `hub_bg.`——Rust ClearHubBackground 的 B1 文件名门禁只放行
  // `hub_bg.` 与旧式 `hub_bg_`；用别的分隔符会导致清除/替换旧图永远失败（门禁拒绝）。
  const destPath = await copyToAppData(selected, `hub_bg.${Date.now()}.${ext}`)
  hubBg.imagePath = destPath
  await saveHubBg()
  // 新背景已生效后再删旧文件（失败不阻断切换，仅记录）
  if (oldPath && oldPath !== destPath) {
    try {
      await clearHubBackground(oldPath)
    } catch (err) {
      console.error('删除旧背景文件失败:', err)
    }
  }
}

async function clearHubBg() {
  const target = hubBg.imagePath
  if (target) {
    // 真正删除磁盘文件（幂等；失败仍清空配置并记录，避免背景残留页面显示旧图）
    try {
      await clearHubBackground(target)
    } catch (err) {
      console.error('清除背景文件失败:', err)
    }
  }
  hubBg.imagePath = ''
  await saveHubBg()
}

onMounted(loadHubBg)

defineExpose({ loadTheme })
</script>

<template>
  <div class="settings-page">
    <h2>个性化外观</h2>
    <div class="theme-grid">
      <button v-for="theme in themeRegistry" :key="theme.id" type="button"
        :class="['theme-card', { 'is-active': activeThemeId === theme.id }]"
        :aria-pressed="activeThemeId === theme.id"
        :aria-label="`${theme.name} 主题`"
        @click="switchTheme(theme.id)">
        <span class="theme-preview" :data-preview="theme.id" aria-hidden="true"></span>
        <span class="theme-name">{{ theme.name }}</span>
      </button>
    </div>

    <!-- 主界面背景 -->
    <div class="section-divider" />
    <div class="section-label">主界面背景</div>

    <div class="bg-settings-grid">
      <div class="bg-setting-card">
        <span class="bg-setting-label">背景颜色</span>
        <div class="bg-setting-row">
          <input type="color" class="color-picker" v-model="hubBg.bgColor" @input="saveHubBg" />
          <button v-if="hubBg.bgColor" class="action-text-btn" @click="hubBg.bgColor = ''; saveHubBg()">重置</button>
        </div>
      </div>

      <div class="bg-setting-card">
        <span class="bg-setting-label">背景图片</span>
        <div class="bg-setting-row">
          <button class="adapter-test-btn" @click="selectHubBgImage">选择图片</button>
          <button v-if="hubBg.imagePath" class="action-text-btn" @click="clearHubBg">清除</button>
        </div>
      </div>

      <div class="bg-setting-card">
        <span class="bg-setting-label">模糊</span>
        <div class="bg-setting-row">
          <input type="range" min="0" max="30" step="1" class="theme-slider" v-model.number="hubBg.bgBlur" @input="saveHubBg" />
          <span class="val-badge">{{ hubBg.bgBlur }}px</span>
        </div>
      </div>

      <div class="bg-setting-card">
        <span class="bg-setting-label">透明度</span>
        <div class="bg-setting-row">
          <input type="range" min="0.05" max="1" step="0.05" class="theme-slider" v-model.number="hubBg.bgOpacity" @input="saveHubBg" />
          <span class="val-badge">{{ Math.round(hubBg.bgOpacity * 100) }}%</span>
        </div>
      </div>
    </div>

    <div v-if="hubBg.imagePath" class="image-preview" @click="selectHubBgImage">
      <span>已选择背景图片 — 点击更换</span>
    </div>
  </div>
</template>

<style scoped>
.theme-grid { display: flex; gap: 12px; flex-wrap: wrap; }
.theme-card { display: flex; align-items: center; gap: 12px; padding: 12px 16px; min-width: 124px; border: 1px solid var(--border-default); border-radius: 8px; background: var(--interactive-hover); color: var(--text-primary); font: inherit; cursor: pointer; }
.theme-card.is-active { border-color: var(--text-primary); background: var(--interactive-pressed); }
.theme-preview { display: block; width: 24px; height: 24px; flex: 0 0 24px; border: 1px solid var(--border-strong); border-radius: 50%; }
.theme-preview[data-preview="dark"] { background: var(--theme-swatch-dark); }
.theme-preview[data-preview="light"] { background: var(--theme-swatch-light); }
.section-divider {
  height: 0.5px;
  background: var(--border-subtle);
  margin: 20px 0 12px;
}
.section-label {
  font-size: 11px;
  font-weight: 500;
  color: var(--text-tertiary);
  margin-bottom: 12px;
  letter-spacing: 0.02em;
}
.bg-settings-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 12px;
}
.bg-setting-card {
  padding: 14px;
  background: var(--settings-accent-bg);
  border-radius: 10px;
  border: 0.5px solid var(--border-subtle);
  transition: border-color 0.2s;
}
.bg-setting-card:hover {
  border-color: var(--border-default);
}
.bg-setting-label {
  display: block;
  font-size: 11px;
  font-weight: 500;
  color: var(--text-secondary);
  margin-bottom: 8px;
}
.bg-setting-row {
  display: flex;
  align-items: center;
  gap: 10px;
}
.color-picker {
  width: 36px;
  height: 30px;
  padding: 2px;
  border: 0.5px solid var(--border-default);
  border-radius: 8px;
  cursor: pointer;
  background: transparent;
}
.adapter-test-btn {
  padding: 4px 10px;
  border: 0.5px solid var(--border-default);
  border-radius: 8px;
  background: var(--interactive-hover);
  color: var(--text-secondary);
  font-size: 11px;
  cursor: pointer;
  transition: all 0.2s;
}
.adapter-test-btn:hover {
  background: var(--interactive-pressed);
  color: var(--text-primary);
}
.action-text-btn {
  background: transparent;
  border: none;
  color: var(--status-danger);
  cursor: pointer;
  font-size: 11px;
  font-family: inherit;
  padding: 4px 8px;
  border-radius: 6px;
}
.action-text-btn:hover {
  background: color-mix(in srgb, var(--status-danger) 10%, transparent);
}
.image-preview {
  margin-top: 8px;
  cursor: pointer;
  padding: 8px 12px;
  background: var(--clr-surface-container);
  border-radius: 8px;
  border: 0.5px dashed var(--border-default);
  display: inline-flex;
  align-items: center;
  gap: 6px;
  transition: border-color 0.2s;
}
.image-preview:hover {
  border-color: var(--border-strong);
}
.theme-slider {
  flex: 1;
  max-width: 140px;
  accent-color: var(--interactive-primary);
}
.val-badge {
  font-size: 11px;
  font-weight: 500;
  color: var(--interactive-primary);
  background: var(--settings-item-active-bg);
  padding: 2px 8px;
  border-radius: 6px;
  min-width: 36px;
  text-align: center;
}
</style>
