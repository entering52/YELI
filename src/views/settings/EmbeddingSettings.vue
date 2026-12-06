<script setup lang="ts">
import { computed, ref } from 'vue'
import type { useAnima } from '@/composables/useAnima'
import { useRustConfig } from '@/composables/useRustConfig'
import { useConfirm } from '@/composables/useConfirm'
import { animaOpenEmbeddingDir } from '@/api/anima'
import { getErrorMessage } from '@/core/errors'

// 复用父组件的 Anima 状态与事件订阅；这里只维护嵌入设置的表单状态。
const { anima } = defineProps<{ anima: ReturnType<typeof useAnima> }>()
const { notify: notifyDialog } = useConfirm()

// ── 语义嵌入状态 ──
const showEmbedderModal = ref(false)
const embedderModel = ref('hash')
const embedderSha256 = ref('')
const embedderConfigLoading = ref(false)
const embedderConfigError = ref('')
const embeddingDirOpening = ref(false)
const embeddingDirError = ref('')
const embeddingFiles = ['config.json', 'tokenizer.json', 'model.safetensors']
const embedderModalBusy = computed(() => embedderConfigLoading.value || anima.embedderLoading.value)
const reembedding = computed(() => anima.embedStatus.value?.status === 'reembedding')
const embedderSwitchDisabled = computed(() => embedderModalBusy.value || reembedding.value)
// 降级后不能手动用哈希向量覆盖已有语义向量；恢复模型后再重嵌入。
const reembedDisabled = computed(() => anima.embedderLoading.value || reembedding.value
  || !!anima.embedStatus.value?.degraded || anima.embedStatus.value?.status === 'degraded')

const embedPillLabel = computed(() => {
  const s = anima.embedStatus.value
  if (!s) return '未知'
  switch (s.status) {
    case 'hash': return '哈希嵌入'
    case 'ready': return s.degraded ? '已降级' : '就绪'
    case 'reembedding': return '重嵌入中'
    case 'degraded': return '已降级'
    case 'error': return '错误'
    default: return s.status
  }
})
const embedPillTone = computed(() => {
  const s = anima.embedStatus.value
  if (!s) return 'neutral'
  switch (s.status) {
    case 'ready': return s.degraded ? 'warn' : 'ok'
    case 'reembedding': return 'busy'
    case 'hash': return 'neutral'
    default: return 'warn'
  }
})

async function doStartReembed() {
  if (reembedDisabled.value) return
  try { await anima.startReembed() } catch (e) { console.error('启动重嵌入失败:', e) }
}
async function doStopReembed() {
  try { await anima.stopReembed() } catch (e) { console.error('停止重嵌入失败:', e) }
}
async function doOpenEmbeddingDir() {
  if (embeddingDirOpening.value) return
  embeddingDirOpening.value = true
  embeddingDirError.value = ''
  try { await animaOpenEmbeddingDir() }
  catch (e) { embeddingDirError.value = `打开目录失败：${getErrorMessage(e)}` }
  finally { embeddingDirOpening.value = false }
}
async function openEmbedderModal() {
  if (embedderSwitchDisabled.value) return
  showEmbedderModal.value = true
  embedderConfigLoading.value = true
  embedderConfigError.value = ''
  anima.embedderError.value = null
  try {
    const config = useRustConfig()
    const [model, sha256] = await Promise.all([
      config.get<string>('anima.embedding.model'),
      config.get<string>('anima.embedding.modelSha256'),
    ])
    // 实际 kind 可能已降级为 hash；表单必须回填用户配置而不是运行状态。
    embedderModel.value = model ?? 'hash'
    embedderSha256.value = sha256 ?? ''
  } catch (e) { embedderConfigError.value = `读取模型配置失败：${getErrorMessage(e)}` }
  finally { embedderConfigLoading.value = false }
}
async function doSetEmbedder() {
  if (embedderSwitchDisabled.value || embedderConfigError.value) return
  try {
    const resp = await anima.setEmbedder(embedderModel.value, embedderSha256.value.trim())
    showEmbedderModal.value = false
    // 后端负责切换成功后的自动重嵌入，前端不重复启动。
    if (embedderModel.value !== 'hash' && resp.degraded) {
      await notifyDialog({
        title: '嵌入模型不可用',
        message: `${embedderModel.value} 不可用（${resp.reason || '未知原因'}），已降级为哈希嵌入。请检查模型文件后重试。`,
      })
    }
  } catch (e) { console.error('切换模型失败:', e) }
}
</script>

<template>
  <!-- ── 分区3：语义引擎 ── -->
  <section class="memory-section">
    <h4 class="section-title">语义引擎</h4>
    <div class="settings-section">
      <div class="section-divider" />
      <div class="section-label">🧠 语义嵌入</div>
      <div class="embed-card">
        <div class="embed-head">
          <span class="embed-pill" :class="`pill-${embedPillTone}`">{{ embedPillLabel }}</span>
          <span v-if="anima.embedStatus.value" class="embed-meta">
            {{ anima.embedStatus.value.kind }} · {{ anima.embedStatus.value.dim }} 维
          </span>
        </div>
        <template v-if="anima.embedStatus.value">
          <div class="embed-model-dir">
            <span>模型目标目录</span>
            <code>{{ anima.embedStatus.value.model_dir }}</code>
          </div>
          <ul class="embed-files" aria-label="模型文件状态">
            <li v-for="file in embeddingFiles" :key="file">
              <code>{{ file }}</code>
              <span :class="anima.embedStatus.value.missing_files.includes(file) ? 'file-missing' : 'file-ready'">
                {{ anima.embedStatus.value.missing_files.includes(file) ? '缺失' : '就绪' }}
              </span>
            </li>
          </ul>
          <p class="embed-hint">将 bge-small-zh-v1.5 的三个文件放入此目录，刷新后切换模型。文件就绪不代表模型加载成功。</p>
        </template>
        <p v-else class="embed-hint">{{ anima.embeddingStatusLoading.value ? '正在获取模型目录与文件状态...' : '尚未获取模型状态，请刷新。' }}</p>
        <div v-if="anima.embedStatus.value?.degraded" class="embed-banner" role="status">
          已降级为哈希嵌入。原因：{{ anima.embedStatus.value.reason || '未知原因' }}
        </div>
        <div v-if="embeddingDirError || anima.embedderError.value" class="embed-banner" role="alert">
          {{ embeddingDirError || anima.embedderError.value }}
        </div>
        <div v-if="anima.reembedProgress.value && reembedding" class="embed-progress">
          <div class="progress-track">
            <div class="progress-fill" :style="{ width: `${anima.reembedProgress.value.percent}%` }" />
          </div>
          <span class="progress-text">
            重嵌入中 {{ anima.reembedProgress.value.processed }}/{{ anima.reembedProgress.value.total }}（{{ anima.reembedProgress.value.percent.toFixed(0) }}%）
          </span>
        </div>
        <div class="embed-actions">
          <button class="embed-btn outline" :disabled="embeddingDirOpening" @click="doOpenEmbeddingDir()">{{ embeddingDirOpening ? '打开中...' : '打开目录' }}</button>
          <button class="embed-btn outline" :disabled="anima.embeddingStatusLoading.value || anima.embedderLoading.value" @click="anima.refreshEmbeddingStatus()">{{ anima.embeddingStatusLoading.value ? '刷新中...' : '刷新状态' }}</button>
          <button class="embed-btn outline" :disabled="reembedDisabled" @click="doStartReembed()">
            {{ reembedding ? '重嵌入中...' : '🔄 重嵌入记忆' }}
          </button>
          <button class="embed-btn outline" :disabled="!reembedding" @click="doStopReembed()">⏹ 停止</button>
          <button class="embed-btn outline" :disabled="embedderSwitchDisabled" @click="openEmbedderModal()">切换模型</button>
        </div>
      </div>
    </div>

    <!-- 切模型确认弹窗 -->
    <div v-if="showEmbedderModal" class="modal-overlay" @click.self="!embedderModalBusy && (showEmbedderModal = false)">
      <div class="modal-box" role="dialog" aria-modal="true" aria-labelledby="embedder-modal-title">
        <div id="embedder-modal-title" class="modal-title">切换语义嵌入模型</div>
        <p class="modal-desc">切换成功后会自动在后台重嵌入记忆，可随时停止。</p>
        <p v-if="embedderConfigLoading" class="modal-desc" role="status">正在读取已保存的模型配置...</p>
        <div v-if="embedderConfigError || anima.embedderError.value" class="embed-banner" role="alert">{{ embedderConfigError || anima.embedderError.value }}</div>
        <label class="modal-label" for="embedder-model">模型</label>
        <select id="embedder-model" class="setting-input" v-model="embedderModel" :disabled="embedderSwitchDisabled || !!embedderConfigError">
          <option value="hash">hash（内置，无需模型文件）</option>
          <option value="bge-small-zh">bge-small-zh-v1.5（512 维，需模型文件）</option>
        </select>
        <label class="modal-label" for="embedder-sha256">模型 SHA-256（可选，留空跳过校验）</label>
        <input id="embedder-sha256" class="setting-input" v-model="embedderSha256" :disabled="embedderSwitchDisabled || !!embedderConfigError" placeholder="hex sha256 校验和" />
        <div class="modal-actions">
          <button class="embed-btn outline" :disabled="embedderModalBusy" @click="showEmbedderModal = false">取消</button>
          <button class="embed-btn" :disabled="embedderSwitchDisabled || !!embedderConfigError" @click="doSetEmbedder()">{{ embedderConfigLoading ? '加载中...' : anima.embedderLoading.value ? '保存中...' : '确定切换' }}</button>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
/* 保留父面板的分区、按钮和输入样式；父 scoped 规则不会穿透子组件。 */
.memory-section {
  margin-bottom: 20px;
}
.section-title {
  font-size: 11px; font-weight: 600;
  text-transform: uppercase; letter-spacing: 0.06em;
  color: var(--text-tertiary);
  margin: 0 0 var(--spacing-sm) 0;
  padding: 0;
}
.settings-section {
  margin-bottom: 20px;
}
.section-divider {
  height: 0.5px;
  background: var(--border-subtle);
  margin: 12px 0 8px;
}
.section-label {
  font-size: 11px;
  font-weight: 500;
  color: var(--text-tertiary);
  margin-bottom: 10px;
  letter-spacing: 0.02em;
}
.setting-input {
  flex: 1;
  /* background-color（非 background 简写）：保住全局 select 基线的自绘箭头 */
  background-color: var(--input-bg);
  border: 0.5px solid var(--input-border);
  color: var(--input-text);
  padding: 6px 12px;
  border-radius: 8px;
  font-size: 12px;
  font-family: inherit;
  outline: none;
  transition: border-color 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}
select.setting-input {
  padding-right: 26px;
}
.setting-input:focus {
  border-color: var(--border-focus);
  box-shadow: var(--interactive-focus);
}
.setting-input::placeholder {
  color: var(--input-placeholder);
}
.embed-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 16px;
  border-radius: var(--radius-md);
  border: none;
  cursor: pointer;
  font-size: 12px;
  font-weight: 500;
  font-family: inherit;
  background: var(--interactive-primary);
  color: var(--text-on-accent);
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}
.embed-btn.outline {
  background: transparent;
  border: 0.5px solid var(--interactive-primary);
  color: var(--interactive-primary);
}
.embed-btn.outline:hover:not(:disabled) {
  background: var(--interactive-hover);
}
.embed-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.embed-btn:active {
  transform: scale(0.97);
}
:is(button, input, select):focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: 3px;
}

/* ── 语义嵌入卡片 ── */
.embed-card {
  display: flex; flex-direction: column; gap: 10px;
  padding: 12px 16px; border-radius: 10px;
  background: var(--clr-surface-container-high);
}
.embed-head {
  display: flex; align-items: center; gap: 10px; justify-content: space-between;
}
.embed-pill {
  font-size: 11px; font-weight: 600;
  padding: 3px 10px; border-radius: 999px;
}
.pill-ok { background: color-mix(in srgb, var(--status-success) 18%, transparent); color: var(--status-success); }
.pill-warn { background: color-mix(in srgb, var(--status-warning) 18%, transparent); color: var(--status-warning); }
.pill-busy { background: color-mix(in srgb, var(--status-info) 18%, transparent); color: var(--status-info); }
.pill-neutral { background: var(--clr-surface-container); color: var(--text-tertiary); }
.embed-meta {
  font-size: 11px; color: var(--text-tertiary);
}
.embed-model-dir, .embed-files, .embed-hint {
  font: var(--text-body-sm); color: var(--text-secondary);
}
.embed-model-dir { display: flex; flex-direction: column; gap: var(--spacing-xs); min-width: 0; }
.embed-model-dir code { overflow-wrap: anywhere; user-select: text; }
.embed-model-dir code, .embed-files code { font-family: var(--font-mono); }
.embed-files { list-style: none; padding: 0; margin: 0; }
.embed-files li { display: flex; justify-content: space-between; gap: var(--spacing-sm); }
.embed-files code { overflow-wrap: anywhere; min-width: 0; }
.file-missing { color: var(--status-warning); flex-shrink: 0; }
.file-ready { color: var(--status-success); flex-shrink: 0; }
.embed-hint { margin: 0; }
.embed-banner {
  font: var(--text-body-sm); color: var(--status-warning);
  padding: var(--spacing-sm); border-radius: var(--radius-sm);
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
  overflow-wrap: anywhere;
}
.embed-progress {
  display: flex; flex-direction: column; gap: 6px;
}
.progress-track {
  height: 6px; border-radius: 3px;
  background: var(--clr-surface-container);
  overflow: hidden;
}
.progress-fill {
  height: 100%; border-radius: 3px;
  background: var(--accent);
  transition: width 0.3s ease;
}
.progress-text {
  font-size: 11px; color: var(--text-tertiary);
}
.embed-actions {
  display: flex; gap: 8px; flex-wrap: wrap;
}

.modal-overlay {
  position: fixed; inset: 0; z-index: var(--z-overlay);
  display: flex; align-items: center; justify-content: center;
  background: rgba(0, 0, 0, 0.45);
}
.modal-box {
  width: 340px; padding: 20px;
  border-radius: 14px;
  background: var(--clr-surface-container-high);
  display: flex; flex-direction: column; gap: 10px;
}
.modal-title { font-size: 15px; font-weight: 600; color: var(--text-primary); }
.modal-desc { font-size: 12px; color: var(--text-secondary); margin: 0; line-height: 1.5; }
.modal-label { font-size: 12px; color: var(--text-secondary); }
.modal-actions { display: flex; gap: 8px; justify-content: flex-end; margin-top: 6px; }
</style>
