<script setup lang="ts">
import { ref } from 'vue'
import { emit } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { toAssetUrl } from '@/composables/useImageRefs'
import { join, appDataDir } from '@tauri-apps/api/path'
import { writeFile, mkdir, exists, BaseDirectory } from '@tauri-apps/plugin-fs'
import { deleteModelFolder } from '@/api/fs'
import type { ModelEntry } from '@/types/config'
import { useRustConfig } from '@/composables/useRustConfig'
import { useConfirm } from '@/composables/useConfirm'
import { isConfigDegradedError } from '@/api/rpc'
import { getErrorMessage } from '@/core/errors'
import {
  isJunkPackageEntry,
  isValidMoc3Header,
  Live2DPreflightError,
  resolvePackageRef,
  selectModelEntry,
  validateModelPackage,
} from '@/core/live2dPreflight'
import JSZip from 'jszip'
// R6.1.1: Live2DManager（pixi.js + pixi-live2d-display）动态加载，
// 避免将渲染库打进 settings 窗口首屏 bundle（P6）；SDK 也只在导入截帧前才按需加载
import { loadLive2DSDK, getSdkFailureReason } from '@/core/live2dSdk'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'

const MOCK_AVATAR_SVG = `data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 300"><rect width="200" height="300" fill="%231a1b26"/><circle cx="100" cy="90" r="35" fill="%234facfe"/><path d="M50,300 L50,240 C50,190 70,160 100,160 C130,160 150,190 150,240 L150,300" fill="%234facfe" opacity="0.8"/></svg>`

const modelRegistry = ref<ModelEntry[]>([])
const activeModelId = ref('')
const fileInput = ref<HTMLInputElement | null>(null)
// 离线截帧画布（模板常驻，见 template 内注释）：生成模型封面用，不参与布局
const hiddenCanvasRef = ref<HTMLCanvasElement | null>(null)
const isDragOver = ref(false)
const isUploading = ref(false)
const uploadProgress = ref(0)
const uploadStatusText = ref('')
// 原生 confirm() 在本应用**静默返回 true 且没有任何 UI**（真机量出来的，机制见 tests/unit/nativeDialogBan.test.ts 文件头）
// ⇒ 删模型这种连带删盘的操作只能走应用内弹窗，否则「问一句」是一句空话。
const { confirm, notify } = useConfirm()

const loadModels = async () => {
  const savedModels = (await useRustConfig().get<ModelEntry[]>('yeli_models')) ?? []
  modelRegistry.value = savedModels
  // L3-3: 移除 /ele_a0/preview.png 幻影注入；无 preview 一律用 MOCK_AVATAR_SVG 兜底
  modelRegistry.value.forEach(m => { if (!m.preview) m.preview = MOCK_AVATAR_SVG })
  const savedId = (await useRustConfig().get<string>('yeli_active_id')) ?? ''
  if (savedId) activeModelId.value = savedId
}
/** 提交失败类型：`degraded` = 配置存储不可用（写被拒），`error` = 其它写入失败 */
type CommitStatus = 'ok' | 'degraded' | 'error'

/** 两类失败的用户可见原因（各调用点再补上自己那笔动作的处置结果） */
const COMMIT_FAIL_TEXT: Record<Exclude<CommitStatus, 'ok'>, string> = {
  degraded: '配置存储当前不可用（见设置页顶部的降级提示）',
  error: '配置写入失败',
}

/**
 * 把一份模型库快照写进配置。
 * `status`：'ok' = 两把键都落成（并已尽力广播）；其余两类失败由调用方决定怎么回滚。
 * `registryWritten`：`yeli_models` 那一把是否已经落成 —— 它决定新导入的目录有没有可能
 *   已被配置引用。回滚据此决定删不删盘：宁可留一个没人引用的目录，
 *   也不许制造「卡片指向已删目录」那种每点一次坏一次的引用。
 * emit 失败不改 status：配置才是权威状态，一条广播发不出去不能反过来把已存好的模型报成保存失败。
 */
const saveModelsConfig = async (registry: ModelEntry[], activeId: string): Promise<{ status: CommitStatus, registryWritten: boolean }> => {
  let registryWritten = false
  try {
    await useRustConfig().set('yeli_models', registry)
    registryWritten = true
    await useRustConfig().set('yeli_active_id', activeId)
  } catch (err) {
    if (isConfigDegradedError(err)) return { status: 'degraded', registryWritten }
    console.error('[models] 配置写入失败:', err)
    return { status: 'error', registryWritten }
  }
  try {
    await emit(EVENT.MODEL_CHANGED, activeId)
  } catch (err) {
    console.warn('[models] MODEL_CHANGED 广播失败（配置已持久化，重开窗口会重新对齐）:', err)
  }
  return { status: 'ok', registryWritten: true }
}

/** 磁盘清理一律尽力而为：配置不再引用它之后，残留目录不会再影响加载 */
const removeModelDir = async (dir: string): Promise<void> => {
  try {
    await deleteModelFolder(dir)
  } catch (err) {
    console.warn('[models] 磁盘目录清理失败（配置已不再引用该目录）:', err)
  }
}

const selectModel = async (id: string) => {
  const prev = activeModelId.value
  activeModelId.value = id
  const { status } = await saveModelsConfig(modelRegistry.value, id)
  if (status === 'ok') return
  // 配置没落成就不认这次切换：旧写法留着卡片显示「当前应用」，而 hub 从没收到
  // MODEL_CHANGED，两边各显示一个模型，用户要等到重启才发现对不上。
  activeModelId.value = prev
  await notify({ title: '切换模型失败', message: COMMIT_FAIL_TEXT[status] + '，已退回原模型。' })
}

const deleteModel = async (id: string, event: Event) => {
  event.stopPropagation()
  const target = modelRegistry.value.find(m => m.id === id)
  // L3-3: 内置默认模型不可删（origin='builtin'），避免删光后回到空态
  if (target?.origin === 'builtin') {
    await notify({ title: '内置默认模型', message: '内置默认模型不可删除，可上传其他模型替换。' })
    return
  }
  const ok = await confirm({
    title: '移除模型',
    message: `将从模型库移除「${target?.name ?? id}」，并删除它的磁盘目录 ${target?.dir ?? '（无目录）'}。\n磁盘目录删掉后无法恢复，只能重新上传压缩包。`,
    danger: true,
  })
  if (!ok) return
  // 先落配置、后删盘：删目录不可逆，而「哪些目录还在被引用」的唯一权威是配置。
  // 旧顺序里配置写失败会留下指向已删目录的卡片（点它必加载失败）；降级时更彻底 ——
  // 配置一个字没动、磁盘已经没了，重启后那张卡片永久是坏的。
  const nextRegistry = modelRegistry.value.filter(m => m.id !== id)
  const nextActiveId = activeModelId.value === id ? (nextRegistry[0]?.id ?? '') : activeModelId.value
  const { status } = await saveModelsConfig(nextRegistry, nextActiveId)
  if (status !== 'ok') {
    await notify({ title: '删除模型失败', message: COMMIT_FAIL_TEXT[status] + '，模型与文件均保持原样。' })
    return
  }
  modelRegistry.value = nextRegistry
  activeModelId.value = nextActiveId
  // 同步删除磁盘目录：仅从 registry 移除会残留磁盘文件；且同名 ZIP 重传会复用
  // 同一 asset URL 命中 WebView 缓存（删除后重传加载失败，刷新才好）。
  if (target?.dir) await removeModelDir(target.dir)
}
const triggerFileInput = () => { if (!isUploading.value && fileInput.value) fileInput.value.click() }
const handleFileSelect = (e: Event) => {
  const target = e.target as HTMLInputElement
  if (target.files && target.files.length > 0) { processUploadSimulation(target.files[0]); target.value = '' }
}
const handleDrop = (e: DragEvent) => {
  isDragOver.value = false
  if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
    const file = e.dataTransfer.files[0]
    if (file.name.toLowerCase().endsWith('.zip')) void processUploadSimulation(file)
    else void notify({ title: '格式不对', message: '请上传 .zip 格式的 Live2D 模型压缩包！' })
  }
}
const processUploadSimulation = async (file: File) => {
  let modelDirName = ''
  let registered = false
  let prevRegistry: ModelEntry[] = []
  let prevActiveId = ''
  /**
   * 撤销这次导入留下的全部痕迹：卡片、激活态、磁盘目录。
   * `registryWritten` 取自那次失败的提交：配置里可能已经写着含新目录的那一版，
   * 那种情况下除非回写彻底落成，否则保留目录（宁可孤儿，也不制造坏引用）。
   * 幂等：registered 翻回 false、modelDirName 清空后二次调用不再做事。
   */
  const rollbackImport = async (registryWritten: boolean): Promise<void> => {
    let writeBackOk = true
    if (registered) {
      registered = false
      modelRegistry.value = prevRegistry
      activeModelId.value = prevActiveId
      writeBackOk = (await saveModelsConfig(modelRegistry.value, activeModelId.value)).status === 'ok'
    }
    if (registryWritten && !writeBackOk) {
      console.warn('[models] 配置未能回写，保留模型目录以免卡片指向已删除的文件:', modelDirName)
      return
    }
    if (modelDirName) {
      const dir = modelDirName
      modelDirName = ''
      await removeModelDir(dir)
    }
  }
  try {
    isUploading.value = true; uploadProgress.value = 5; uploadStatusText.value = `正在解析压缩包: [${file.name}]...`
    const zip = await JSZip.loadAsync(file)
    const displayName = file.name.replace(/\.zip$/i, '')
    const entryNames = Object.keys(zip.files)
    // 跳过 __MACOSX/._* 等系统垃圾：影子条目与真实入口同名后缀，旧逻辑会被它劫持
    const writableEntries = entryNames.filter(name => !isJunkPackageEntry(name))
    const entry = selectModelEntry(entryNames)
    if (!entry.model3) {
      // Cubism 2 入口检测：给出精确版本报错（而非笼统的"未找到配置文件"）
      if (entry.cubism2) throw new Error('检测到 Cubism 2 旧版模型（.model.json 入口）。当前渲染核心仅支持 Cubism 3 及以上的 .model3.json 格式，请导入升级后的模型。')
      throw new Error('未找到 .model3.json 配置文件！')
    }
    const model3Entry = entry.model3
    // 先验后写：入口解析与完整性校验全部在落盘之前 —— 坏包不会留下未登记的目录。
    uploadProgress.value = 12; uploadStatusText.value = '正在校验模型包完整性...'
    let entryJson: unknown
    try { entryJson = JSON.parse(await zip.files[model3Entry].async('string')) } catch { throw new Error('.model3.json 不是合法的 JSON 文件！') }
    // 文件名单只算一次：存在性校验与下面按引用读内容必须传同一份，否则两处结论会打架
    const fileEntries = writableEntries.filter(name => !zip.files[name].dir)
    const packWarnings = validateModelPackage(entryJson, fileEntries, model3Entry)
    if (packWarnings.length > 0) console.warn('[模型导入] 压缩包缺失非必要文件（加载时将自动降级）:', packWarnings.join('；'))
    // 批 264 · C-2b：必要文件「存在」不等于「是 moc3」。假 .moc3（jpg/文本/空文件/占位符）
    // 会让导入报成功，而 hub 加载时必抛 Invalid moc data → 永远黑屏、重试必然再失败。
    // 判据与运行时 isValidMoc 一致：只比前 4 字节 ASCII MOC3 + 长度 ≥ 4，不验版本字节
    // （比运行时更严会误杀未来版本）。位置刻意在写盘循环之前：modelDirName 仍为空串，
    // 失败直接上抛即可 —— 无需回滚，也不要为此引入回滚。
    const mocRef = (entryJson as { FileReferences?: { Moc?: unknown } }).FileReferences?.Moc
    const mocEntryName = typeof mocRef === 'string' ? resolvePackageRef(model3Entry, mocRef, fileEntries) : null
    const mocBytes = mocEntryName ? await zip.files[mocEntryName].async('uint8array') : null
    if (!mocBytes || !isValidMoc3Header(mocBytes)) {
      throw new Live2DPreflightError(
        'MOC_INVALID',
        '模型主文件（.moc3）的文件头不是 MOC3 标识，已拒绝导入。常见原因是图片、文本或空文件被改名成 .moc3，或导出的不是 moc3 模型。请重新导出模型后再导入。',
      )
    }
    uploadProgress.value = 20; uploadStatusText.value = '正在提取并写入本地磁盘...'
    // 目录名唯一化（原名_时间戳）：同名 ZIP 重传落不同目录 → asset URL 全链路唯一
    // → 绕开 WebView 对 asset 响应的启发式缓存（同 URL 复用旧缓存导致加载黑屏/旧内容）。
    modelDirName = `${displayName}_${Date.now()}`
    const appDataDirPath = await appDataDir()
    const modelBaseDirRelative = `models/${modelDirName}`
    if (!(await exists('models', { baseDir: BaseDirectory.AppData }))) await mkdir('models', { baseDir: BaseDirectory.AppData, recursive: true })
    if (!(await exists(modelBaseDirRelative, { baseDir: BaseDirectory.AppData }))) await mkdir(modelBaseDirRelative, { baseDir: BaseDirectory.AppData, recursive: true })
    let processed = 0
    for (const relativePath of writableEntries) {
      const zipEntry = zip.files[relativePath]
      // 落盘路径归一化为 /：Windows 归档可能用 \，反斜杠在其它平台是合法文件名字符
      const destRelativePath = relativePath.replace(/\\/g, '/')
      const fullLocalPathRelative = `${modelBaseDirRelative}/${destRelativePath}`
      if (zipEntry.dir) { await mkdir(fullLocalPathRelative, { baseDir: BaseDirectory.AppData, recursive: true }) }
      else {
        const pathParts = destRelativePath.split('/'); pathParts.pop()
        if (pathParts.length > 0) { const parentDirRelative = `${modelBaseDirRelative}/${pathParts.join('/')}`; if (!(await exists(parentDirRelative, { baseDir: BaseDirectory.AppData }))) { await mkdir(parentDirRelative, { baseDir: BaseDirectory.AppData, recursive: true }) } }
        const content = await zipEntry.async('uint8array')
        await writeFile(fullLocalPathRelative, content, { baseDir: BaseDirectory.AppData })
      }
      processed++; uploadProgress.value = 20 + Math.floor((processed / writableEntries.length) * 50)
    }
    uploadProgress.value = 75; uploadStatusText.value = '注册引擎协议...'
    const absoluteJsonPath = await join(appDataDirPath, 'models', modelDirName, model3Entry.replace(/\\/g, '/'))
    let engineUrl = toAssetUrl(absoluteJsonPath)
    uploadProgress.value = 85; uploadStatusText.value = '启动离线渲染器，正在生成真实立绘封面...'
    let generatedPreviewBase64 = MOCK_AVATAR_SVG
    // 截帧调用序列与 yuki 逐字对齐（4 行核心语句相同）：常驻 canvas + loadModel +
    // 等 800ms + toDataURL。不动态建 canvas、不手动设 width/height 属性、不显式
    // startTicker（autoStart 已负责）、不手动 remove。
    // ⚠️ 被调方差异（2026-09-21 已修）：`Live2DManager.destroyApp()` 此前用
    // `removeView=false`（yuki 是 true），会留下带已丢失 context 的 canvas →
    // 连续导入两个模型时第二张剪影可能空白。现已改回 yuki 语义。
    // 注意 SDK 不再随 index.html 同步加载：这里的 loadLive2DSDK() 是真正的按需注入，必须排在 import Live2DManager 之前。
    // SDK 失败（缺失/被拦）时不能继续 import：cubism4 模块求值期会抛错，直接走下方「默认剪影」降级。
    try {
      await loadLive2DSDK()
      const sdkFailure = getSdkFailureReason()
      if (sdkFailure) throw new Error(`Live2D Core SDK 未能加载：${sdkFailure}`)
      if (hiddenCanvasRef.value) {
        const { Live2DManager } = await import('@/core/Live2DManager')
        const tempManager = new Live2DManager(hiddenCanvasRef.value)
        await tempManager.loadModel(engineUrl, 0.26, 20, -10)
        await new Promise(resolve => setTimeout(resolve, 800))
        generatedPreviewBase64 = hiddenCanvasRef.value.toDataURL('image/png')
        tempManager.destroyApp()
      }
    } catch (renderErr) { console.warn('离线渲染截帧失败，将使用默认剪影:', renderErr) }
    uploadProgress.value = 95; uploadStatusText.value = '正在写入模型库配置...'
    // 上传成功后自动激活新模型：emit 有效 id，hub 立即加载，而不是发空 id 导致主界面不加载。
    // 「入库」以配置真正落成为准：卡片先 push、写失败后什么都不清，是旧实现留下的
    // 第二类鬼状态 —— 弹了「导入失败」，可卡片和目录都还在，重启后卡片没了目录成孤儿。
    const newModelId = 'custom_' + Date.now()
    prevRegistry = modelRegistry.value
    prevActiveId = activeModelId.value
    modelRegistry.value = [...prevRegistry, { id: newModelId, name: displayName, path: engineUrl, dir: modelDirName, defScale: 0.15, defX: -15, defY: -10, preview: generatedPreviewBase64 }]
    registered = true
    activeModelId.value = newModelId
    const { status, registryWritten } = await saveModelsConfig(modelRegistry.value, newModelId)
    if (status !== 'ok') {
      // 就地回滚并直接收尾：不再 throw 走外层 catch —— 那里的第二次回滚拿不到
      // registryWritten，会把「配置可能已引用这个目录」这一格判丢。
      await rollbackImport(registryWritten)
      await notify({ title: '模型导入失败', message: COMMIT_FAIL_TEXT[status] + '，模型未能入库，已回滚。' })
      isUploading.value = false
      return
    }
    uploadProgress.value = 100; uploadStatusText.value = '入库成功！'
    setTimeout(() => { isUploading.value = false }, 1500)
  } catch (err: unknown) {
    console.error('模型导入失败:', err)
    await notify({ title: '模型导入失败', message: getErrorMessage(err) })
    // 校验阶段失败时 modelDirName 仍是空串（还没写盘）；写盘中途失败则删掉半成品，
    // 否则它会永远留在 AppData/models 下且不在 registry 里，用户既看不到也删不掉。
    // 走到这里必定从未提交过配置（registryWritten=false），删盘是安全的。
    await rollbackImport(false)
    isUploading.value = false
  }
}

const UI_UPLOAD_CLOUD = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M86.4,216a48.1,48.1,0,0,1-13.6-94.1A68,68,0,0,1,192,80a43.6,43.6,0,0,1,11,1.4,48,48,0,0,1,10.6,89"></path><polyline points="96 144 128 112 160 144" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></polyline><line x1="128" y1="112" x2="128" y2="216" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line></svg>'

defineExpose({ loadModels })
</script>

<template>
  <div class="settings-page">
    <SettingsPageHeader title="Live2D 模型库" desc="管理你的桌宠外观。支持拖拽导入 ZIP 压缩包。" />
    <div class="upload-dropzone" :class="{ 'is-dragover': isDragOver, 'is-uploading': isUploading }"
      @dragover.prevent="isDragOver = true" @dragleave.prevent="isDragOver = false"
      @drop.prevent="handleDrop" @click="triggerFileInput">
      <input type="file" ref="fileInput" accept=".zip" class="hidden-input" @change="handleFileSelect" />
      <div v-if="!isUploading" class="upload-idle">
        <span class="upload-icon" v-html="UI_UPLOAD_CLOUD"></span>
        <h3>点击或将 ZIP 压缩包拖拽至此处</h3>
        <p>支持包含 model3.json 的 Live2D 模型压缩包；物理、动作等非必要文件缺失时将自动降级加载</p>
      </div>
      <div v-else class="upload-progress-container">
        <div class="progress-spinner"></div>
        <h3 class="progress-text">{{ uploadStatusText }}</h3>
        <div class="progress-bar-bg"><div class="progress-bar-fill" :style="{ width: uploadProgress + '%' }"></div></div>
        <p class="progress-percent">{{ uploadProgress }}%</p>
      </div>
    </div>

    <div class="divider-line"></div>
    <h3>我的模型库</h3>
    <!-- 离线截帧画布（对齐 yuki 的实现）：常驻模板元素，不动态创建。
         yuki 用 opacity:0 也能成功 toDataURL —— 而 yeli 曾据「完全透明不参与合成」
         改成 0.01 并动态 createElement，反而引入了自己的问题（PIXI destroy 后
         同一 canvas 复用拿到已销毁 context、resizeTo 目标缺失等）。现已是 0（对齐 yuki）。
         尺寸只给 CSS（400×600），不设 width/height 属性：
         属性会写死 drawingBuffer，而 PIXI 的 resizeTo 需要按 CSS 布局尺寸分配。 -->
    <canvas ref="hiddenCanvasRef"
      style="position: absolute; width: 400px; height: 600px; opacity: 0; pointer-events: none; z-index: -999;"></canvas>
    <div class="model-library-grid">
      <div v-for="mod in modelRegistry" :key="mod.id"
        :class="['model-lib-card', { 'is-active': activeModelId === mod.id }]"
        @click="selectModel(mod.id)">
        <button class="model-delete-btn" title="删除模型" @click="deleteModel(mod.id, $event)">×</button>
        <div class="model-preview-box">
          <img v-if="mod.preview" :src="mod.preview" alt="preview" draggable="false" />
          <div v-else class="no-preview-placeholder">暂无全身预览</div>
        </div>
        <div class="model-lib-info">
          <span class="mod-name" :title="mod.name">{{ mod.name }}</span>
          <span v-if="activeModelId === mod.id" class="active-badge">当前应用</span>
        </div>
      </div>
    </div>

    <!-- L3-3: 空库占位卡（无内置资产时）—— 引导上传第一个模型，不白屏（限制#49）。
         内联样式走语义 token（--border-*/--text-label），无 scoped style 故不新增全局类 -->
    <div v-if="modelRegistry.length === 0" style="margin-top:14px;padding:28px 20px;border:1px dashed var(--border-strong);border-radius:12px;text-align:center;">
      <p style="margin:0;color:var(--text-label);font-size:13px;line-height:1.7;">还没有模型。点击上方区域导入你的第一个 Live2D 模型开始陪伴。</p>
    </div>
  </div>
</template>
