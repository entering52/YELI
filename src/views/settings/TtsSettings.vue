<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { getErrorMessage } from '@/core/errors'
import { useTTS } from '@/composables/useTTS'
import DynamicForm from '@/components/DynamicForm/index.vue'
import '@/settings/tts-registry'
import '@/settings/voice-registry'
import { registry } from '@/core/ParameterRegistry'
import { useConsole } from '@/composables/useConsole'
import { useConfirm } from '@/composables/useConfirm'
import { useRecorder } from '@/composables/useRecorder'
import { voiceGetStatus } from '@/api/voice'
import { ttsTestVoice, ttsHotSwitchModel } from '@/api/tts'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import { useSuccessFlash } from '@/composables/useSuccessFlash'
import { useSettingsHydration } from '@/composables/useSettingsHydration'

const emit = defineEmits<{
  saved: []
}>()

const { isTtsEnabled, ttsList, activeTtsId, loadTtsConfig, saveTtsConfig, voiceEngine, setVoiceEngine, sherpaConfig, loadSherpaConfig, saveSherpaConfig } = useTTS()
const { addLog } = useConsole()
// 「单独测试此声音」播放完成后的短暂确认反馈（~1.5s）。「保存配置」保存后会收起编辑面板（按钮随之卸载），
// 确认动效没有可显示的宿主，所以这里只给测试按钮挂。
const { flash, isFlashing } = useSuccessFlash()
const { confirm, notify } = useConfirm()
const { silenceThreshold, silenceDuration, loadVadConfig, saveVadConfig } = useRecorder()

// 水合期：TTS / VAD 配置读回前，总开关与 DynamicForm 里的布尔项不播过渡动画（isTtsEnabled 的默认值与真实值相反时不会滑一下）
const { hydrating, hydrate } = useSettingsHydration()
/** 外壳首次访问该 Tab 时也会经 defineExpose 调它：同样走水合期，两条路径共用一个读取入口 */
const loadTtsConfigHydrated = () => hydrate(() => loadTtsConfig())

onMounted(() => {
  // 多窗口模块态：useTTS 的初始化只在 hub 窗口调用过，settings 是独立 JS 上下文，
  // 必须在此显式加载 sherpa 配置，否则 DynamicForm modelValue 全为 undefined（NaN warn）
  void hydrate(() => Promise.all([loadTtsConfig(), loadVadConfig()]))
})

const onUpdate = (key: string, value: unknown) => {
  if (editingTts.value) editingTts.value[key] = value
}
const onRemove = (key: string) => {
  if (editingTts.value) delete editingTts.value[key]
}

const editingTtsId = ref('')
const isTtsTesting = ref(false)
const isSwitchingModel = ref(false)
const voiceStatus = ref<{ initStatus: number; error: string } | null>(null)
const isCheckingStatus = ref(false)

const checkModelStatus = async () => {
  isCheckingStatus.value = true
  try {
    voiceStatus.value = await voiceGetStatus()
  } catch {
    voiceStatus.value = { initStatus: 2, error: '无法获取状态' }
  } finally {
    isCheckingStatus.value = false
  }
}

const onEngineChange = async () => {
  await setVoiceEngine(voiceEngine.value)
}
const onSherpaUpdate = (key: string, value: unknown) => {
  saveSherpaConfig(key, value)
}
const onVadChange = () => {
  void saveVadConfig(Number(silenceThreshold.value), Number(silenceDuration.value))
}
const editingTts = computed(() => ttsList.value.find(t => t.id === editingTtsId.value))

const editTts = (id: string) => { editingTtsId.value = id }

const cancelEdit = () => { editingTtsId.value = '' }

const saveCurrentConfig = async () => {
  await saveTtsConfig()
  editingTtsId.value = ''
  emit('saved')
}

const setActiveTts = async (id: string) => { activeTtsId.value = id; await saveTtsConfig(); emit('saved') }

const addNewTts = async () => {
  const newId = 'tts_' + Date.now()
  ttsList.value.push({ id: newId, name: '新语音配置', engineType: 'gpt-sovits', apiUrl: 'http://127.0.0.1:9880', speed: 1.0, apiKey: '', voiceId: '', gptWeightPath: '', sovitsWeightPath: '', refAudioPath: '', promptText: '', promptLang: 'zh', textLang: 'zh' })
  editingTtsId.value = newId
  await saveTtsConfig()
  emit('saved')
}

const deleteTts = async (id: string) => {
  if (ttsList.value.length <= 1) { await notify({ title: '不能删最后一个', message: '至少要保留一个语音配置哦！' }); return }
  if (!await confirm({ title: '删除语音配置', message: '这份配置连同它的参数会被一并删除，重新使用需要再填一遍。', danger: true })) return
  ttsList.value = ttsList.value.filter(t => t.id !== id)
  if (activeTtsId.value === id) activeTtsId.value = ttsList.value[0].id
  if (editingTtsId.value === id) editingTtsId.value = ttsList.value[0].id
  await saveTtsConfig()
  emit('saved')
}

const switchTTSModels = async () => {
  const config = editingTts.value
  if (!config || !config.apiUrl || (!config.gptWeightPath && !config.sovitsWeightPath)) { await notify({ title: '信息不全', message: '请先填写 API 地址和至少一个模型路径！' }); return }
  isSwitchingModel.value = true
  try {
    // S1 P1-2: 热切换从前端 fetch 迁到 Rust 侧（规避 webview http scope 拦截）
    await ttsHotSwitchModel(config.apiUrl, config.gptWeightPath, config.sovitsWeightPath)
    addLog('success', 'TTS_HotSwitch', `模型热切换成功 url=${config.apiUrl}`)
    await notify({ title: '提示', message: '模型热切换成功！' })
  } catch (err: unknown) {
    const msg = getErrorMessage(err)
    addLog('error', 'TTS_HotSwitch', `模型切换失败: ${msg}`)
    await notify({ title: '切换模型失败', message: msg })
  } finally {
    isSwitchingModel.value = false
  }
}

const testTTS = async () => {
  if (isTtsTesting.value) return
  const config = editingTts.value
  if (!config || !config.apiUrl) { await notify({ title: '信息不全', message: '请先填写 API 地址哦！' }); return }
  const engine = config.engineType || 'gpt-sovits'
  if (engine === 'gpt-sovits' && !config.refAudioPath) { await notify({ title: '信息不全', message: 'GPT-SoVITS 需要填写参考音频路径哦！' }); return }
  isTtsTesting.value = true

  const targetText = "主人你好呀！我是夜璃，很高兴能拥有自己的声音！"
  const baseUrl = config.apiUrl.replace(/\/+$/, '')

  // S1 P1-2: 测试请求从前端 fetch 迁到 Rust 侧（settings 窗口 http scope 只放行
  // openai.com，前端直连 GPT-SoVITS/MiMo 必被拦截）。Rust 返回 base64 音频。
  addLog('info', 'TTS_Test', `发起测试请求 engine=${engine} url=${baseUrl} (Rust shared client, apiKey stripped per R2.4.3)`)

  try {
    const audioBase64 = await ttsTestVoice({
      apiUrl: config.apiUrl,
      engineType: engine,
      model: (config.model as string) || '',
      voiceId: config.voiceId || '',
      textLang: config.textLang || 'zh',
      promptText: config.promptText || '',
      promptLang: config.promptLang || 'zh',
      refAudioPath: config.refAudioPath || '',
      text: targetText,
    })

    // openai 返回 mp3，其余（gpt-sovits/mimo）为 wav；与 useTTS.ts 的 MIME 判断一致
    const mime = engine === 'openai' ? 'audio/mpeg' : 'audio/wav'
    const binary = atob(audioBase64)
    const bytes = new Uint8Array(binary.length)
    for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
    const blob = new Blob([bytes], { type: mime })
    const audioUrl = URL.createObjectURL(blob)
    addLog('success', 'TTS_Test', `收到音频 ${bytes.length} 字节，开始播放`)

    const audio = new Audio(audioUrl)
    audio.onended = () => {
      if (audioUrl.startsWith('blob:')) URL.revokeObjectURL(audioUrl)
      isTtsTesting.value = false
      addLog('success', 'TTS_Test', '测试播放完成')
      flash('test')
    }
    audio.onerror = () => {
      if (audioUrl.startsWith('blob:')) URL.revokeObjectURL(audioUrl)
      isTtsTesting.value = false
      addLog('error', 'TTS_Test', '音频加载或播放失败')
      void notify({ title: '测试失败', message: '连接或播放失败！' })
    }
    await audio.play()
    addLog('success', 'TTS_Test', '播放中...')
  } catch (err: unknown) {
    const msg = getErrorMessage(err)
    addLog('error', 'TTS_Test', `请求异常: ${msg}`)
    await notify({ title: '测试请求异常', message: msg })
    isTtsTesting.value = false
  }
}

const engineTypeLabel = (t: string) =>
  t === 'gpt-sovits' ? 'GPT-SoVITS (本地专属)' :
  t === 'mimo-tts' ? 'MiMo TTS (小米)' :
  'OpenAI TTS'

defineExpose({ loadTtsConfig: loadTtsConfigHydrated, loadSherpaConfig, editingTtsId })
</script>

<template>
  <div class="settings-page" :class="{ 'settings-hydrating': hydrating }">
    <SettingsPageHeader title="语音与合成" desc="管理多个 TTS 语音配置，随时自由切换不同声线。">
      <template #actions>
        <!-- 总开关必须带可见标签：原来右上角只有一颗无文字的开关，只靠 title 悬停才知道它管什么 -->
        <span id="tts-master-label" class="tts-master-label">语音播报</span>
        <label class="switch" title="开启/关闭全局语音播报">
          <input type="checkbox" v-model="isTtsEnabled" aria-labelledby="tts-master-label" @change="saveTtsConfig">
          <span class="slider"></span>
        </label>
      </template>
    </SettingsPageHeader>

    <!-- STT 固定信息 + TTS 引擎选择器 -->
    <div class="voice-engine-section">
      <div class="stt-fixed-info">
        <span class="fixed-label">识别引擎</span>
        <strong>SenseVoice（sherpa-onnx，中/英/日/韩/粤 自动语种）</strong>
        <button class="action-btn small" @click="checkModelStatus" :disabled="isCheckingStatus">
          {{ isCheckingStatus ? '检查中...' : '检查模型状态' }}
        </button>
        <span v-if="voiceStatus" :class="['status-badge', voiceStatus.initStatus === 1 ? 'ready' : 'error']">
          {{ voiceStatus.initStatus === 1 ? '✓ 就绪' : '✗ ' + voiceStatus.error }}
        </span>
      </div>
      <div class="engine-mode-row">
        <span class="fixed-label">合成引擎</span>
        <label v-for="m in [{value:'sherpa-onnx', label:'Sherpa-ONNX VITS（默认，5 音色，离线）'}, {value:'external', label:'外部引擎（GPT-SoVITS / MiMo / OpenAI，在线）'}]" :key="m.value" class="engine-radio-label">
          <input type="radio" :value="m.value" v-model="voiceEngine" @change="onEngineChange" />
          <span>{{ m.label }}</span>
        </label>
      </div>
      <div class="vad-row">
        <span class="fixed-label">唤醒参数</span>
        <div class="vad-input-group">
          <div class="input-field vad-field">
            <label>唤醒灵敏度（0–255）</label>
            <input type="number" min="0" max="255" v-model.number="silenceThreshold" @change="onVadChange" />
          </div>
          <div class="input-field vad-field">
            <label>闭口判定延迟（ms）</label>
            <input type="number" min="100" max="5000" step="100" v-model.number="silenceDuration" @change="onVadChange" />
          </div>
        </div>
      </div>
    </div>

    <!-- sherpa 模式：简要信息 -->
    <template v-if="voiceEngine === 'sherpa-onnx'">
      <div class="tts-card">
        <h4 class="tts-card-title">Sherpa VITS 配置</h4>
        <p class="tts-hint">模型下载指引：<code>docs/语音模型下载.md</code></p>
        <DynamicForm
          :defs="registry.getByGroup('sherpa')"
          :data="sherpaConfig"
          @update="onSherpaUpdate"
        />
      </div>
    </template>

    <!-- external 模式：现有 TTS 配置 -->
    <template v-else>

    <!-- 语音配置列表 -->
    <div class="tts-section">
      <h3 class="tts-section-label">语音配置列表</h3>
      <div class="engine-list" :style="{ opacity: isTtsEnabled ? 1 : 0.5, pointerEvents: isTtsEnabled ? 'auto' : 'none' }">
        <div v-for="tts in ttsList" :key="tts.id"
          :class="['engine-item', { 'is-active': activeTtsId === tts.id, 'is-editing': editingTtsId === tts.id }]"
          @click="editTts(tts.id)">
          <div class="engine-icon">
            <svg viewBox="0 0 256 256" width="20" height="20"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M216,104v48a8,8,0,0,1-8,8H160a8,8,0,0,0-8,8v40a8,8,0,0,1-8,8H112a8,8,0,0,1-8-8V168a8,8,0,0,0-8-8H48a8,8,0,0,1-8-8V104a8,8,0,0,1,8-8H96a8,8,0,0,0,8-8V48a8,8,0,0,1,8-8h32a8,8,0,0,1,8,8V88A8,8,0,0,0,160,96h48A8,8,0,0,1,216,104Z"></path></svg>
          </div>
          <div class="engine-info">
            <span class="engine-name">{{ tts.name }}</span>
            <span class="engine-type-label">{{ engineTypeLabel(tts.engineType) }}</span>
          </div>
          <div class="engine-badges">
            <span v-if="activeTtsId === tts.id" class="active-badge">Active</span>
          </div>
          <div class="engine-actions">
            <button class="action-pill-btn edit" v-if="activeTtsId !== tts.id" @click.stop="setActiveTts(tts.id)">设为启用</button>
            <button class="action-pill-btn delete" v-if="ttsList.length > 1" @click.stop="deleteTts(tts.id)">删除</button>
          </div>
        </div>
        <button class="add-engine-btn" @click="addNewTts">+ 新增语音配置</button>
      </div>
    </div>

    <!-- 配置详情 -->
    <div v-if="editingTts" class="tts-detail-wrapper" :style="{ opacity: isTtsEnabled ? 1 : 0.4, pointerEvents: isTtsEnabled ? 'auto' : 'none' }">
      <!-- 基础设置 -->
      <div class="tts-card">
        <div class="tts-card-row cols-2">
          <div class="input-field">
            <label>配置名称标识</label>
            <input type="text" v-model="editingTts.name" placeholder="新语音配置">
          </div>
          <div class="input-field">
            <label>引擎核心类型</label>
            <select v-model="editingTts.engineType">
              <option value="gpt-sovits">GPT-SoVITS (本地专属)</option>
              <option value="openai">OpenAI TTS</option>
              <option value="mimo-tts">MiMo TTS (小米)</option>
            </select>
          </div>
        </div>
      </div>

      <!-- GPT-SoVITS 分支 -->
      <template v-if="editingTts.engineType === 'gpt-sovits'">
        <div class="tts-card">
          <h4 class="tts-card-title">基础配置</h4>
          <DynamicForm
            :defs="registry.getByGroup('tts')"
            :data="editingTts"
            @update="onUpdate"
            @remove="onRemove"
          />
        </div>

        <!-- 模型权重热切换 -->
        <div class="tts-card">
          <h4 class="tts-card-title">模型权重热切换</h4>
          <div class="input-field">
            <label>GPT 模型绝对路径 (.ckpt)</label>
            <input type="text" v-model="editingTts.gptWeightPath" placeholder="例如: D:\vits\s1bert.ckpt">
          </div>
          <div class="input-field">
            <label>SoVITS 模型绝对路径 (.pth)</label>
            <input type="text" v-model="editingTts.sovitsWeightPath" placeholder="例如: D:\vits\s2G488k.pth">
          </div>
          <button class="action-btn" @click="switchTTSModels" :disabled="isSwitchingModel">
            {{ isSwitchingModel ? '切换中...' : '应用 / 切换模型权重' }}
          </button>
        </div>

        <div class="tts-card">
          <h4 class="tts-card-title">默认基础参考音频 (Normal)</h4>
          <DynamicForm
            :defs="registry.getByGroup('gptsovits')"
            :data="editingTts"
            @update="onUpdate"
            @remove="onRemove"
          />
        </div>

        <!-- 特殊情绪差分 -->
        <div class="tts-card">
          <h4 class="tts-card-title">特殊情绪差分</h4>
          <p class="tts-hint">
            <strong>提示:</strong> 当 AI 回复开头包含情绪信息（情绪前缀，或旧式的 [happy] 等标签）时，将自动切换至下方音频。若留空，则默认使用上方的基础参考音频。
          </p>
          <div class="emotion-grid">
            <div class="emotion-card">
              <span class="emo-title happy">[happy] 开心 / 兴奋</span>
              <input type="text" v-model="editingTts.happyAudioPath" placeholder="音频绝对路径...">
              <input type="text" v-model="editingTts.happyPromptText" placeholder="音频对应的文字...">
            </div>
            <div class="emotion-card">
              <span class="emo-title sad">[sad] 悲伤 / 低落</span>
              <input type="text" v-model="editingTts.sadAudioPath" placeholder="音频绝对路径...">
              <input type="text" v-model="editingTts.sadPromptText" placeholder="音频对应的文字...">
            </div>
            <div class="emotion-card">
              <span class="emo-title angry">[angry] 生气 / 傲娇</span>
              <input type="text" v-model="editingTts.angryAudioPath" placeholder="音频绝对路径...">
              <input type="text" v-model="editingTts.angryPromptText" placeholder="音频对应的文字...">
            </div>
            <div class="emotion-card">
              <span class="emo-title shy">[shy] 害羞 / 气声</span>
              <input type="text" v-model="editingTts.shyAudioPath" placeholder="音频绝对路径...">
              <input type="text" v-model="editingTts.shyPromptText" placeholder="音频对应的文字...">
            </div>
          </div>
        </div>
      </template>

      <!-- OpenAI / MiMo 分支 (兼容协议) -->
      <template v-if="editingTts.engineType === 'openai' || editingTts.engineType === 'mimo-tts'">
        <div class="tts-card">
          <h4 class="tts-card-title">{{ editingTts.engineType === 'mimo-tts' ? 'MiMo' : 'OpenAI' }} 配置</h4>
          <DynamicForm
            :defs="registry.getByGroup('tts')"
            :data="editingTts"
            @update="onUpdate"
            @remove="onRemove"
          />
        </div>
      </template>

      <!-- 底部操作栏 -->
      <div class="tts-footer">
        <button
          class="test-btn"
          :class="{ 'is-confirmed': isFlashing('test') }"
          :aria-busy="isTtsTesting"
          :disabled="isTtsTesting"
          @click="testTTS"
        >
          {{ isTtsTesting ? '正在请求并播放...' : '▶ 单独测试此声音' }}
        </button>
        <div class="tts-footer-right">
          <button class="action-btn outline" @click="cancelEdit">取消</button>
          <button class="primary-btn" @click="saveCurrentConfig">保存配置</button>
        </div>
      </div>
    </div>
    </template>
  </div>
</template>

<style scoped>
/* 页头右上角总开关的文字标签 */
.tts-master-label { font-size: 12px; font-weight: 500; color: var(--text-secondary); }

/* ── Section ── */
.tts-section { margin-bottom: 20px; }
.tts-section-label {
  font-size: 11px; font-weight: 600; color: var(--text-tertiary);
  margin: 0 0 10px; text-transform: uppercase; letter-spacing: 0.05em;
}

/* ── Engine list item extras ── */
.engine-icon {
  width: 36px; height: 36px; border-radius: 50%;
  background: var(--settings-item-active-bg);
  display: flex; align-items: center; justify-content: center;
  color: var(--interactive-primary); flex-shrink: 0;
}
.engine-type-label {
  font-size: 10px; color: var(--text-tertiary); display: block; margin-top: 2px;
}
.engine-badges { flex-shrink: 0; }
.active-badge {
  font-size: 9px; background: var(--settings-accent-bg);
  color: var(--interactive-primary); padding: 1px 6px; border-radius: 8px;
  font-weight: 600; text-transform: uppercase;
}

/* ── Detail card wrapper ── */
.tts-detail-wrapper {
  display: flex; flex-direction: column; gap: 16px; margin-top: 16px;
}

/* ── Glass card ── */
.tts-card {
  background: var(--surface-1);
  border: 0.5px solid var(--border-default);
  border-radius: 14px; padding: 16px;
  box-shadow: inset 0 0.5px 0 var(--glass-highlight), var(--glass-shadow);
}
.tts-card-title {
  font-size: 11px; font-weight: 600; color: var(--text-tertiary);
  margin: 0 0 12px; text-transform: uppercase; letter-spacing: 0.05em;
}
.tts-card-row { display: flex; gap: 16px; }
.tts-card-row.cols-2 > * { flex: 1; }

/* ── Action button ── */
.action-btn {
  display: inline-flex; align-items: center; gap: 6px;
  padding: 6px 16px; border-radius: 10px; border: none; cursor: pointer;
  font-size: 12px; font-weight: 500; font-family: inherit;
  background: var(--settings-item-active-bg); color: var(--interactive-primary);
  border: 0.5px solid rgba(212, 135, 122, 0.2);
  transition: all 0.25s;
  margin-top: 12px;
}
.action-btn:hover:not(:disabled) { background: rgba(212, 135, 122, 0.18); }
.action-btn:disabled { opacity: 0.5; cursor: not-allowed; }
.action-btn.outline {
  background: transparent; border: 0.5px solid var(--border-default); color: var(--text-secondary);
}
.action-btn.outline:hover { background: var(--interactive-hover); color: var(--text-primary); }

/* ── Hint ── */
.tts-hint {
  font-size: 11px; color: var(--text-tertiary); margin: 0 0 16px; line-height: 1.5;
  background: rgba(255, 255, 255, 0.03); padding: 10px 12px;
  border-radius: 8px; border: 0.5px solid var(--border-subtle);
}

/* ── Emotion grid ── */
.emotion-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.emotion-card {
  background: rgba(255, 255, 255, 0.03); border: 0.5px solid var(--border-subtle);
  border-radius: 12px; padding: 12px;
}
.emo-title { display: block; font-size: 11px; font-weight: 600; margin-bottom: 8px; color: var(--text-primary); }
.emotion-card input {
  width: 100%; background: var(--input-bg); border: 0.5px solid var(--input-border);
  color: var(--input-text); padding: 5px 8px; border-radius: 8px;
  font-size: 11px; font-family: inherit; outline: none; margin-bottom: 6px; box-sizing: border-box;
}
.emotion-card input:last-child { margin-bottom: 0; }

/* ── Footer ── */
.tts-footer {
  display: flex; align-items: center; justify-content: space-between;
  padding-top: 16px; margin-top: 8px;
  border-top: 0.5px solid var(--border-subtle);
}
.tts-footer-right { display: flex; gap: 8px; }

/* ── Voice engine section ── */
.voice-engine-section {
  background: var(--surface-1);
  border: 0.5px solid var(--border-default);
  border-radius: 14px; padding: 16px; margin-bottom: 20px;
  box-shadow: inset 0 0.5px 0 var(--glass-highlight), var(--glass-shadow);
}
.stt-fixed-info {
  display: flex; align-items: center; gap: 10px; flex-wrap: wrap; margin-bottom: 12px;
}
.stt-fixed-info strong {
  font-size: 12px; color: var(--text-secondary);
}
.engine-mode-row {
  display: flex; align-items: center; gap: 16px; flex-wrap: wrap;
}
.vad-row {
  display: flex; align-items: center; gap: 16px; flex-wrap: wrap; margin-top: 12px;
}
.vad-input-group {
  display: flex; gap: 16px; flex-wrap: wrap;
}
.vad-field {
  min-width: 180px;
}
.vad-field input[type="number"] {
  width: 100%;
  background: var(--input-bg);
  border: 0.5px solid var(--input-border);
  color: var(--input-text);
  padding: 6px 12px;
  border-radius: var(--radius-md);
  font-size: 12px;          /* T2 */
  font-family: inherit;
  outline: none;
  box-sizing: border-box;
  transition: border-color 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}
.vad-field input[type="number"]:focus {
  border-color: var(--border-focus);
  box-shadow: var(--interactive-focus);
}
.fixed-label {
  font-size: 11px; font-weight: 600; color: var(--text-tertiary);
  text-transform: uppercase; letter-spacing: 0.05em; min-width: 60px;
}
.engine-radio-label {
  display: flex; align-items: center; gap: 6px;
  font-size: 12px; color: var(--text-secondary); cursor: pointer;
}
.status-badge {
  font-size: 11px; padding: 2px 8px; border-radius: 8px;
}
.status-badge.ready {
  background: rgba(82, 196, 26, 0.15); color: #52c41a;
}
.status-badge.error {
  background: rgba(255, 77, 79, 0.15); color: #ff4d4f;
}
.action-btn.small {
  padding: 3px 10px; font-size: 11px; margin-top: 0;
}
</style>
