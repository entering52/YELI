<script setup lang="ts">
// src/views/settings/SkillSettings.vue — Skill 管理页（2026-08-19 自聊天室 SkillPanel 迁入）
// 职责: Agent Skill SOP 的编写/导入/导出/启停，配置持久化于 skills.list
// 数据流: settings 窗口独立读写 → config://changed 广播 → 聊天窗口热同步

import { ref, computed, watch, nextTick, onMounted, onUnmounted } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { useRustConfig } from '@/composables/useRustConfig'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { isConfigDegradedError } from '@/api/rpc'
import {
  loadSkillFiles, exportSkillToFile, parseSkillFile, promoteFileSkill, hasLocalTwin,
  loadCustomSkillDirs, saveCustomSkillDirs, agentsHomeSkillsDir,
  SKILL_DIRS_KEY, SKILLS_FILES_KEY, SKILLS_LIST_KEY,
  type AgentSkill,
} from '@/core/SkillManager'

// ── Phosphor 线性图标（与全项目 UI_* 同风格：256 viewBox / stroke 16）──
const UI_FOLDER = '<svg viewBox="0 0 256 256"><path d="M216.7,81.8A16,16,0,0,0,204,76H148.5l-25.7-21a16.1,16.1,0,0,0-10.3-3.8H40a16,16,0,0,0-16,16v128a16,16,0,0,0,16,16H204a16,16,0,0,0,16-16V92A16.3,16.3,0,0,0,216.7,81.8Z" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'
const UI_FOLDER_PLUS = '<svg viewBox="0 0 256 256"><path d="M216.7,81.8A16,16,0,0,0,204,76H148.5l-25.7-21a16.1,16.1,0,0,0-10.3-3.8H40a16,16,0,0,0-16,16v128a16,16,0,0,0,16,16H204a16,16,0,0,0,16-16V92A16.3,16.3,0,0,0,216.7,81.8Z" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path><line x1="176" y1="128" x2="176" y2="184" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="148" y1="156" x2="204" y2="156" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line></svg>'
const UI_KEYBOARD = '<svg viewBox="0 0 256 256"><rect x="24" y="64" width="208" height="128" rx="16" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></rect><line x1="56" y1="104" x2="56" y2="104" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="104" y1="104" x2="104" y2="104" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="152" y1="104" x2="152" y2="104" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="200" y1="104" x2="200" y2="104" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="56" y1="144" x2="56" y2="144" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="104" y1="144" x2="104" y2="144" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="152" y1="144" x2="152" y2="144" stroke="currentColor" stroke-linecap="round" stroke-width="24"></line><line x1="176" y1="168" x2="200" y2="168" stroke="currentColor" stroke-linecap="round" stroke-width="16"></line></svg>'
const UI_FILE_MD = '<svg viewBox="0 0 256 256"><path d="M200,88l-56-56H56A16,16,0,0,0,40,48V208a16,16,0,0,0,16,16H184a16,16,0,0,0,16-16Z" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path><path d="M144,32V88h56" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path><path d="M92,168l14-40,14,40" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'
const UI_TRASH = '<svg viewBox="0 0 256 256"><path d="M216,56H176V48a24,24,0,0,0-24-24H104A24,24,0,0,0,80,48v8H40a8,8,0,0,0,0,16h8V208a16,16,0,0,0,16,16H192a16,16,0,0,0,16-16V64h8a8,8,0,0,0,0-16ZM112,168a8,8,0,0,1-16,0V120a8,8,0,0,1,16,0Zm48,0a8,8,0,0,1-16,0V120a8,8,0,0,1,16,0Zm-8-112H104V48h48Z" fill="currentColor"></path></svg>'
const UI_CHECK = '<svg viewBox="0 0 256 256"><polyline points="216 72.005 104 184 48 128.005" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></polyline></svg>'
const UI_X = '<svg viewBox="0 0 256 256"><line x1="56" y1="56" x2="200" y2="200" stroke="currentColor" stroke-linecap="round" stroke-width="16"></line><line x1="200" y1="56" x2="56" y2="200" stroke="currentColor" stroke-linecap="round" stroke-width="16"></line></svg>'
const UI_PATH = '<svg viewBox="0 0 256 256"><path d="M200,88l-56-56H56A16,16,0,0,0,40,48V208a16,16,0,0,0,16,16H184a16,16,0,0,0,16-16Z" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path><path d="M144,32V88h56" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'

const rc = useRustConfig()

const skills = ref<AgentSkill[]>([])
const fileSkills = ref<AgentSkill[]>([])
const loading = ref(true)
const saveError = ref('')
/** 自我写抑制：persist() 触发的 config://changed 不回环重载（防编辑态被重置） */
let selfWriteUntil = 0
const filterCat = ref('all')                    // 分类筛选
const search = ref('')                         // 名称/描述/标签搜索

// ── 技能目录管理（额外扫描源）──
const customDirs = ref<string[]>([])            // 用户自定义目录（skills.dirs）
const agentsDir = ref<string | null>(null)      // ~/.agents/skills（内置源，只读展示）
const mainSkillsDir = ref('')                   // {appData}/skills 主目录（「外部」徽标判断基准）
const dirsError = ref('')

// ── 分类体系（与 SkillPanel 保持一致，中文 label）──
const CATEGORY_COLORS: Record<string, string> = {
  general: '#D4877A', chat: '#E8927C', development: '#8CB87A',
  knowledge: '#C9A050', creative: '#D4B0A8', tool: '#A09890', custom: '#5E544B',
}
const PRESET_CATS = [
  { value: 'general', label: '通用' }, { value: 'chat', label: '对话' },
  { value: 'development', label: '开发' }, { value: 'knowledge', label: '知识' },
  { value: 'creative', label: '创意' }, { value: 'tool', label: '工具' },
]
const catColor = (cat: string) => CATEGORY_COLORS[cat] ?? CATEGORY_COLORS.custom
const catLabel = (cat: string) => PRESET_CATS.find(c => c.value === cat)?.label ?? cat
const priorityColor = (p: number) => p >= 70 ? '#8CB87A' : p >= 40 ? '#C9A050' : '#5E544B'
const priorityHint = (p: number) => p >= 70 ? '高优先' : p >= 30 ? '常规' : '低优先'

// ── 统计 ──
const enabledCount = computed(() => skills.value.filter(s => s.enabled).length)

// ── 搜索 + 筛选 ──
const filtered = computed(() => {
  const q = search.value.trim().toLowerCase()
  return skills.value.filter(s => {
    if (filterCat.value !== 'all' && (s.category || 'general') !== filterCat.value) return false
    if (!q) return true
    return [s.name, s.description, ...(s.tags ?? [])].join(' ').toLowerCase().includes(q)
  })
})

// 分类分组（保持定义序，未识别分类归入 custom 色）
const groups = computed(() => {
  const out: { cat: string; items: AgentSkill[] }[] = []
  for (const s of filtered.value) {
    const cat = s.category || 'general'
    const g = out.find(x => x.cat === cat)
    if (g) g.items.push(s)
    else out.push({ cat, items: [s] })
  }
  return out.sort((a, b) =>
    PRESET_CATS.findIndex(c => c.value === a.cat) - PRESET_CATS.findIndex(c => c.value === b.cat))
})

async function load() {
  loading.value = true
  try {
    skills.value = (await rc.get<AgentSkill[]>(SKILLS_LIST_KEY)) ?? []
    fileSkills.value = await loadSkillFiles()
    customDirs.value = await loadCustomSkillDirs()
    agentsDir.value = await agentsHomeSkillsDir()
    const { appDataDir, join } = await import('@tauri-apps/api/path')
    mainSkillsDir.value = await join(await appDataDir(), 'skills')
    saveError.value = ''
  } finally {
    loading.value = false
  }
}

/** 每次变更即持久化（与旧面板 saveSkills 语义一致） */
async function persist() {
  selfWriteUntil = Date.now() + 800
  try {
    await rc.set(SKILLS_LIST_KEY, skills.value)
    saveError.value = ''
  } catch (err) {
    if (!isConfigDegradedError(err)) saveError.value = String(err)
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉
  }
}

// ── 自定义技能目录管理（skills.dirs；改动即持久化并重载文件源）──

/** 目录去重后保存 + 热重载文件源列表 */
async function persistDirs(dirs: string[]) {
  selfWriteUntil = Date.now() + 800
  const deduped = [...new Set(dirs.map(d => d.trim()).filter(Boolean))]
  customDirs.value = deduped
  try {
    await saveCustomSkillDirs(deduped)
    dirsError.value = ''
  } catch (err) {
    if (!isConfigDegradedError(err)) dirsError.value = String(err)
  }
  fileSkills.value = await loadSkillFiles()
}

/** 目录选择器添加（系统对话框，可多选） */
async function addDirViaPicker() {
  try {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const picked = await open({ directory: true, multiple: true, title: '选择技能扫描目录' })
    if (!picked) return
    const list = Array.isArray(picked) ? picked : [picked]
    await persistDirs([...customDirs.value, ...list])
  } catch (e) {
    dirsError.value = String(e)
  }
}

// ── 模态框（替代原生 prompt/confirm，风格与应用统一：Teleport + 渐隐过渡）──
type ModalState =
  | { kind: 'none' }
  | { kind: 'addDir' }
  | { kind: 'confirmDelete'; skill: AgentSkill }
const modal = ref<ModalState>({ kind: 'none' })
const dirInput = ref('')
const dirInputRef = ref<HTMLInputElement | null>(null)

/** 输入的路径是否为绝对路径（Windows 盘符 / UNC / POSIX 根） */
const dirInputAbsolute = computed(() => {
  const p = dirInput.value.trim()
  return /^[A-Za-z]:[\\/]/.test(p) || p.startsWith('\\\\') || p.startsWith('/')
})

/** 打开「输入路径添加目录」模态框（替代 window.prompt） */
function openAddDirModal() {
  dirInput.value = ''
  modal.value = { kind: 'addDir' }
}

/** 模态框入场后聚焦输入框（addDir 时） */
async function onModalShown() {
  if (modal.value.kind !== 'addDir') return
  await nextTick()
  dirInputRef.value?.focus()
}

/** 确认添加（输入合法时）——Enter 提交等价 */
async function confirmAddDir() {
  if (!dirInputAbsolute.value) return
  const p = dirInput.value.trim()
  modal.value = { kind: 'none' }
  await persistDirs([...customDirs.value, p])
}

function closeModal() { modal.value = { kind: 'none' } }

/** Esc 关闭（window 级监听——确认框内无可聚焦元素，按键必须落在窗口上） */
function onModalKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') closeModal()
}
watch(() => modal.value.kind, (k, old) => {
  if (k === old) return
  if (k === 'none') window.removeEventListener('keydown', onModalKeydown)
  else window.addEventListener('keydown', onModalKeydown)
})
onUnmounted(() => window.removeEventListener('keydown', onModalKeydown))

// ── 轻提示（替代 window.alert，非阻塞自动消失）──
const toast = ref<{ msg: string; ok: boolean } | null>(null)
let toastTimer: ReturnType<typeof setTimeout> | undefined
function showToast(msg: string, ok = true) {
  toast.value = { msg, ok }
  clearTimeout(toastTimer)
  toastTimer = setTimeout(() => { toast.value = null }, 2800)
}
onUnmounted(() => clearTimeout(toastTimer))

async function removeDir(dir: string) {
  await persistDirs(customDirs.value.filter(d => d !== dir))
}

function addNew() {
  const skill: AgentSkill = {
    name: '新 Skill', description: '', content: '', category: 'general',
    tags: [], priority: 50, trigger: '', enabled: false,
    isExpanded: true, isCustomCat: false, source: 'local',
  }
  skills.value.push(skill)
  persist()
}

/** 删除走自定义确认模态框（替代 window.confirm） */
function remove(skill: AgentSkill) {
  modal.value = { kind: 'confirmDelete', skill }
}

/** 确认删除——执行移除并持久化 */
function confirmRemove() {
  const m = modal.value
  if (m.kind !== 'confirmDelete') return
  modal.value = { kind: 'none' }
  skills.value = skills.value.filter(s => s !== m.skill)
  persist()
}

function update(skill: AgentSkill, updates: Partial<AgentSkill>) {
  const idx = skills.value.indexOf(skill)
  if (idx === -1) return
  skills.value[idx] = { ...skills.value[idx], ...updates }
  persist()
}

function toggle(skill: AgentSkill) { update(skill, { enabled: !skill.enabled }) }

/** 展开/收起——isExpanded 存于 skill 对象（旧面板语义，编辑名称不影响展开态） */
function toggleExpand(skill: AgentSkill) { update(skill, { isExpanded: !skill.isExpanded }) }

function setCustomCat(skill: AgentSkill, on: boolean) {
  update(skill, { isCustomCat: on, ...(on && !skill.category ? { category: '' } : {}) })
}

function onTagsInput(skill: AgentSkill, raw: string) {
  update(skill, { tags: raw.split(',').map(t => t.trim()).filter(Boolean) })
}

// ── 导入 .md ──
const fileInput = ref<HTMLInputElement | null>(null)
function triggerImport() { fileInput.value?.click() }
function onImportFile(event: Event) {
  const file = (event.target as HTMLInputElement).files?.[0]
  if (!file) return
  const reader = new FileReader()
  reader.onload = (e) => {
    const { metadata, body } = parseSkillFile(e.target?.result as string)
    skills.value.push({
      name: metadata.name || file.name.replace(/\.[^/.]+$/, ''),
      description: metadata.description || '',
      content: body,
      category: metadata.category || 'general',
      tags: metadata.tags || [],
      priority: metadata.priority || 50,
      trigger: metadata.trigger || '',
      enabled: true,
      isExpanded: false,
      source: 'local',
    })
    persist()
    if (fileInput.value) fileInput.value.value = ''
  }
  reader.readAsText(file, 'utf-8')
}

// ── 导出 .md（写入 {appData}/skills/）──
async function doExport(skill: AgentSkill) {
  try {
    const path = await exportSkillToFile(skill)
    fileSkills.value = await loadSkillFiles()
    showToast(`已导出到 ${path}`)  // 轻提示替代 window.alert，不打断操作流
  } catch (e) {
    showToast('导出失败: ' + String(e), false)
  }
}

/** 文件源 Skill 移除入口：从 UI 隐藏（不删磁盘文件，与旧面板语义一致） */
function hideFileSkill(idx: number) { fileSkills.value.splice(idx, 1) }

/** 文件源展开/收起——运行时态，不落盘（文件源为只读快照） */
function toggleFileExpand(fs: AgentSkill) { fs.isExpanded = !fs.isExpanded }

/** 转为本地副本：core 的 promoteFileSkill 幂等 ⇒ 重复点击不再产生同名重复，也不再写盘 */
function onPromoteFile(fs: AgentSkill) {
  const res = promoteFileSkill(skills.value, fs)
  if (res.outcome === 'already') { showToast(`「${fs.name}」已经在本地清单里了`); return }
  skills.value = res.skills
  persist()
}

onMounted(load)

// Agent 经对话改 Skill（config action=set 写 skills.list / skill 写 skills/*.md）
// → config://changed → 此处热刷新（订阅生命周期经 useTauriEvents 收口，卸载必释放）
useTauriEvents(() => [
  listen<{ key: string }>(EVENT.CONFIG_CHANGED, (event) => {
    const k = event.payload.key
    if (k !== SKILLS_LIST_KEY && k !== SKILLS_FILES_KEY && k !== SKILL_DIRS_KEY) return
    if (Date.now() < selfWriteUntil) return // 自己写的，跳过
    load()
  }),
])
</script>

<template>
  <div class="sk-settings">
    <!-- 智能注入说明 -->
    <p class="sk-intro">
      Skill 是夜璃的「行为说明书」——开启后对应规则将注入她的潜意识。
      设置了<code>触发词</code>的高优先级 Skill 只在对话命中关键词时注入，节省 Token。
    </p>

    <!-- 工具条：统计 + 搜索 + 筛选 + 动作 -->
    <div class="sk-toolbar">
      <div class="sk-stats">
        <span class="sk-stat"><b>{{ skills.length + fileSkills.length }}</b> 个 Skill</span>
        <span class="sk-stat ok" v-if="enabledCount > 0"><b>{{ enabledCount }}</b> 已注入</span>
        <span class="sk-stat" v-if="fileSkills.length > 0"><b>{{ fileSkills.length }}</b> 文件源</span>
      </div>
      <div class="sk-actions">
        <button class="sk-btn" @click="triggerImport">导入 .md</button>
        <button class="sk-btn primary" @click="addNew">＋ 新建 Skill</button>
        <input ref="fileInput" type="file" accept=".md,.txt" style="display:none" @change="onImportFile">
      </div>
    </div>

    <div class="sk-filter-row" v-if="skills.length > 0">
      <input v-model="search" class="sk-search" type="search" placeholder="搜索名称、描述或标签…">
      <div class="sk-cat-chips" role="tablist" aria-label="分类筛选">
        <button class="sk-chip" :class="{ on: filterCat === 'all' }" @click="filterCat = 'all'">全部</button>
        <button
          v-for="c in PRESET_CATS" :key="c.value"
          class="sk-chip" :class="{ on: filterCat === c.value }"
          :style="{ '--cat-clr': catColor(c.value) }"
          @click="filterCat = c.value"
        >{{ c.label }}</button>
      </div>
    </div>

    <p v-if="saveError" class="sk-error">保存失败：{{ saveError }}</p>

    <!-- 空状态：本地与文件源均为空才提示「创建第一个」 -->
    <div v-if="!loading && skills.length === 0 && fileSkills.length === 0" class="sk-empty">
      <div class="sk-empty-icon">✦</div>
      <p class="sk-empty-title">还没有 Skill</p>
      <p class="sk-empty-desc">
        用一两段规则描述你希望夜璃如何做事（如「写代码前先列计划」），<br/>
        开启后她会把它当作自己的行为准则。
      </p>
      <button class="sk-btn primary" @click="addNew">＋ 新建第一个 Skill</button>
    </div>

    <!-- 搜索/筛选无结果 -->
    <div v-if="skills.length > 0 && filtered.length === 0" class="sk-empty small">
      <p class="sk-empty-title">没有匹配的 Skill</p>
      <p class="sk-empty-desc">换个关键词，或切换分类筛选。</p>
    </div>

    <!-- 分类分组列表 -->
    <div v-for="group in groups" :key="group.cat" class="sk-group">
      <div class="sk-group-head" :style="{ '--cat-color': catColor(group.cat) }">
        <span class="sk-cat-dot"></span>
        <span class="sk-cat-name">{{ catLabel(group.cat) }}</span>
        <span class="sk-cat-count">{{ group.items.length }}</span>
      </div>

      <div v-for="(skill, si) in group.items" :key="group.cat + '-' + si" class="sk-card" :class="{ 'is-disabled': !skill.enabled }">
        <div class="sk-card-head clickable" @click="toggleExpand(skill)">
          <button class="sk-expand-btn" :aria-expanded="!!skill.isExpanded" @click.stop="toggleExpand(skill)">
            <svg class="sk-chevron" :class="{ open: skill.isExpanded }" viewBox="0 0 16 16" width="12" height="12">
              <path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>
            </svg>
          </button>
          <input
            type="text" v-model="skill.name" class="sk-name-input"
            placeholder="Skill 名称" @click.stop @change="persist()"
          >
          <span class="sk-priority" :style="{ background: priorityColor(skill.priority) }" :title="'优先级 ' + skill.priority + '（' + priorityHint(skill.priority) + '）'">
            P{{ skill.priority }}
          </span>
          <button class="sk-icon-btn" title="导出为 .md 到 skills 目录" @click.stop="doExport(skill)">
            <svg viewBox="0 0 256 256" width="13" height="13"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="20" d="M128,144V32M80,88l48,48 48-48M40,144v56a16,16,0,0,0,16,16H200a16,16,0,0,0,16-16V144"/></svg>
          </button>
          <button class="sk-toggle toggle-track" :class="{ on: skill.enabled }" @click.stop="toggle(skill)" :title="skill.enabled ? '点击停用' : '点击启用'">
            <span class="sk-knob toggle-knob"></span>
          </button>
        </div>

        <p v-if="skill.description" class="sk-desc" :class="{ ellipsis: !skill.isExpanded }">{{ skill.description }}</p>

        <div v-show="skill.isExpanded" class="sk-card-body">
          <div class="sk-field">
            <label>描述</label>
            <input type="text" v-model="skill.description" class="sk-input" placeholder="简要描述这个 Skill 的作用" @change="persist()">
          </div>

          <div class="sk-field-row">
            <div class="sk-field half">
              <label>分类</label>
              <div class="sk-cat-selector">
                <button
                  v-for="opt in PRESET_CATS" :key="opt.value"
                  class="sk-cat-opt" :class="{ on: skill.category === opt.value }"
                  :style="{ '--cat-clr': catColor(opt.value) }"
                  @click="update(skill, { category: opt.value, isCustomCat: false })"
                ><span class="sk-opt-dot"></span>{{ opt.label }}</button>
                <button
                  class="sk-cat-opt" :class="{ on: skill.isCustomCat }"
                  :style="{ '--cat-clr': CATEGORY_COLORS.custom }"
                  @click="setCustomCat(skill, true)"
                >自定义</button>
                <input
                  v-if="skill.isCustomCat" type="text" v-model="skill.category"
                  class="sk-cat-input" placeholder="分类名" @change="persist()"
                >
              </div>
            </div>
            <div class="sk-field half">
              <label>优先级 <span class="sk-hint">1-100，越高越先注入</span></label>
              <input type="number" v-model.number="skill.priority" class="sk-input" min="1" max="100" @change="persist()">
            </div>
          </div>

          <div class="sk-field">
            <label>触发词 <span class="sk-hint">逗号分隔，命中对话关键词时优先注入</span></label>
            <input type="text" v-model="skill.trigger" class="sk-input mono" placeholder="如 代码, review, bug" @change="persist()">
          </div>

          <div class="sk-field">
            <label>标签</label>
            <input
              type="text" class="sk-input" placeholder="逗号分隔，如 code-review, quality"
              :value="(skill.tags || []).join(', ')"
              @change="onTagsInput(skill, ($event.target as HTMLInputElement).value)"
            >
          </div>

          <div class="sk-field">
            <label>SOP 规则 / 提示词</label>
            <textarea v-model="skill.content" class="sk-input mono sk-rule" placeholder="例如：当你被要求查阅文件时，必须输出三段式的 Markdown 报告…" @change="persist()"></textarea>
          </div>

          <button class="sk-delete-btn" @click="remove(skill)">删除此 Skill</button>
        </div>
      </div>
    </div>

    <!-- 技能目录（多源扫描：主目录 + ~/.agents/skills + 自定义目录） -->
    <div class="sk-dirs-section">
      <div class="sk-section-head">
        <span class="sk-section-icon" v-html="UI_FOLDER"></span>
        <span class="sk-section-title">技能目录</span>
        <span class="sk-section-count">{{ 2 + customDirs.length }} 个源</span>
        <span class="sk-section-hint">扁平 *.md 与 agentskills.io &lt;name&gt;/SKILL.md 均可识别</span>
      </div>

      <div class="sk-dir-list">
        <!-- 主目录（导出目标，只读） -->
        <div class="sk-dir-row builtin" :title="mainSkillsDir">
          <span class="sk-dir-icon" v-html="UI_FOLDER"></span>
          <span class="sk-dir-path mono">{{ mainSkillsDir || '…' }}</span>
          <span class="sk-dir-pill">主目录</span>
          <span class="sk-dir-tag">导出的 .md 落在这里</span>
        </div>
        <!-- ~/.agents/skills（agentskills.io 惯例，只读） -->
        <div class="sk-dir-row builtin" :title="agentsDir ?? '~/.agents/skills'">
          <span class="sk-dir-icon" v-html="UI_FOLDER"></span>
          <span class="sk-dir-path mono">{{ agentsDir ?? '~/.agents/skills' }}</span>
          <span class="sk-dir-pill">内置</span>
          <span class="sk-dir-tag">npx skills add -g 安装位置</span>
        </div>
        <!-- 自定义目录（可移除） -->
        <div v-for="dir in customDirs" :key="dir" class="sk-dir-row" :title="dir">
          <span class="sk-dir-icon" v-html="UI_FOLDER"></span>
          <span class="sk-dir-path mono">{{ dir }}</span>
          <button class="sk-icon-btn danger" title="移除此扫描目录（不删磁盘文件）" @click="removeDir(dir)">
            <span v-html="UI_X"></span>
          </button>
        </div>
      </div>

      <div class="sk-dir-actions">
        <button class="sk-btn with-icon" @click="addDirViaPicker">
          <span class="sk-btn-icon" v-html="UI_FOLDER_PLUS"></span>浏览添加目录…
        </button>
        <button class="sk-btn with-icon" @click="openAddDirModal">
          <span class="sk-btn-icon" v-html="UI_KEYBOARD"></span>输入路径添加…
        </button>
      </div>
      <p v-if="dirsError" class="sk-error">目录保存失败：{{ dirsError }}</p>
    </div>

    <!-- 文件源 Skills（只读，来自全部扫描目录） -->
    <div v-if="fileSkills.length > 0" class="sk-file-section">
      <div class="sk-section-head">
        <span class="sk-section-icon" v-html="UI_FILE_MD"></span>
        <span class="sk-section-title">文件源 Skills</span>
        <span class="sk-section-count">{{ fileSkills.length }}</span>
        <span class="sk-section-hint">主目录优先，同名去重</span>
      </div>
      <div v-for="(fs, fi) in fileSkills" :key="'file-' + fi" class="sk-card is-file">
        <div class="sk-card-head clickable" @click="toggleFileExpand(fs)">
          <button class="sk-expand-btn" :aria-expanded="!!fs.isExpanded" @click.stop="toggleFileExpand(fs)">
            <svg class="sk-chevron" :class="{ open: fs.isExpanded }" viewBox="0 0 16 16" width="12" height="12">
              <path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>
            </svg>
          </button>
          <span class="sk-file-name">{{ fs.name }}</span>
          <span v-if="fs.sourceDir && fs.sourceDir !== mainSkillsDir" class="sk-dir-badge" :title="fs.sourceDir">外部</span>
          <span class="sk-priority" :style="{ background: priorityColor(fs.priority) }">P{{ fs.priority }}</span>
          <button class="sk-icon-btn danger" title="从列表隐藏（不删磁盘文件）" @click.stop="hideFileSkill(fi)">
            <span v-html="UI_X"></span>
          </button>
        </div>
        <p class="sk-desc" :class="{ ellipsis: !fs.isExpanded }">{{ fs.description || fs.content }}</p>
        <div v-show="fs.isExpanded" class="sk-card-body">
          <p v-if="fs.sourceDir" class="sk-desc">来源目录：<span class="mono">{{ fs.sourceDir }}</span></p>
          <pre class="sk-file-content">{{ fs.content }}</pre>
          <button class="sk-promote-btn" @click="onPromoteFile(fs)">{{ hasLocalTwin(skills, fs) ? '已转为本地 Skill（在上方清单可编辑）' : '转为本地 Skill（可编辑并注入）' }}</button>
        </div>
      </div>
    </div>

    <!-- 模态框（替代原生 prompt/confirm；Teleport 到 body 避免被滚动容器裁切） -->
    <Teleport to="body">
      <Transition name="modal-pop" @after-enter="onModalShown">
        <div v-if="modal.kind !== 'none'" class="modal-overlay" @click.self="closeModal">
          <!-- 输入路径添加目录 -->
          <div v-if="modal.kind === 'addDir'" class="modal-box" role="dialog" aria-modal="true" aria-label="添加技能目录">
            <div class="modal-head">
              <span class="modal-head-icon" v-html="UI_PATH"></span>
              <span class="modal-title">添加技能目录</span>
            </div>
            <p class="modal-desc">
              输入目录的绝对路径，保存后立即扫描。<br/>
              目录内支持扁平 <code>*.md</code> 与 agentskills.io 布局 <code>&lt;name&gt;/SKILL.md</code>。
            </p>
            <form @submit.prevent="confirmAddDir">
              <input
                ref="dirInputRef" v-model="dirInput" class="modal-input mono" type="text"
                placeholder="如 D:\skills 或 /home/user/skills"
                spellcheck="false" autocomplete="off"
              >
              <p v-if="dirInput.trim() && !dirInputAbsolute" class="modal-warn">
                请输入绝对路径（Windows 盘符 D:\… 或 POSIX 根 /… 开头）
              </p>
            </form>
            <div class="modal-actions">
              <button class="sk-btn" @click="closeModal">取消</button>
              <button class="sk-btn primary" :disabled="!dirInputAbsolute" @click="confirmAddDir">添加目录</button>
            </div>
          </div>

          <!-- 删除确认 -->
          <div v-else-if="modal.kind === 'confirmDelete'" class="modal-box" role="alertdialog" aria-modal="true" aria-label="删除 Skill">
            <div class="modal-head">
              <span class="modal-head-icon danger" v-html="UI_TRASH"></span>
              <span class="modal-title">删除 Skill「{{ modal.skill.name }}」？</span>
            </div>
            <p class="modal-desc">
              将从注入列表中移除该 Skill；若曾导出到技能目录，磁盘文件不受影响。此操作不可撤销。
            </p>
            <div class="modal-actions">
              <button class="sk-btn" @click="closeModal">取消</button>
              <button class="sk-btn danger" @click="confirmRemove">删除</button>
            </div>
          </div>
        </div>
      </Transition>

      <!-- 轻提示（替代原生 alert，非阻塞自动消失） -->
      <Transition name="toast-slide">
        <div v-if="toast" class="sk-toast" :class="{ err: !toast.ok }" role="status">
          <span class="sk-toast-icon" v-html="toast.ok ? UI_CHECK : UI_X"></span>
          <span class="sk-toast-msg" :title="toast.msg">{{ toast.msg }}</span>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.sk-settings { display: flex; flex-direction: column; gap: 10px; }

.sk-intro {
  margin: 0; font-size: 12px; color: var(--text-tertiary); line-height: 1.6;
}
.sk-intro code {
  background: var(--interactive-hover);
  padding: 1px 5px; border-radius: 4px; font-size: 11px;
}

/* ── 工具条 ── */
.sk-toolbar { display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; }
.sk-stats { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.sk-stat {
  font-size: 11px; color: var(--text-tertiary);
  background: var(--interactive-hover);
  padding: 3px 10px; border-radius: 999px;
}
.sk-stat b { color: var(--text-primary); font-weight: 600; }
.sk-stat.ok b { color: #8CB87A; }
.sk-actions { display: flex; gap: 8px; }
.sk-btn {
  padding: 6px 14px; border-radius: 8px; cursor: pointer; font-size: 12px;
  background: transparent; border: 1px solid var(--border-default); color: var(--text-primary);
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.sk-btn:hover { background: var(--interactive-hover); border-color: var(--border-strong, var(--border-default)); }
/* 新建/删除确认弹窗通过 <Teleport to="body"> 挂到 .settings-container 之外，吃不到设置窗的统一按压基线，这里用同一个 Token 单独声明。 */
.sk-btn:active:not(:disabled) { transform: scale(var(--press-scale)); }
.sk-btn.primary { background: var(--interactive-secondary); border-color: transparent; }
.sk-btn.primary:hover { filter: brightness(1.15); }

/* ── 搜索 + 筛选 ── */
.sk-filter-row { display: flex; flex-direction: column; gap: 8px; }
.sk-search {
  width: 100%; box-sizing: border-box;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-primary); padding: 7px 10px; border-radius: 8px; font-size: 12px; outline: none;
}
.sk-search:focus { border-color: var(--interactive-secondary); }
.sk-cat-chips { display: flex; gap: 6px; flex-wrap: wrap; }
.sk-chip {
  padding: 3px 10px; border-radius: 999px; cursor: pointer; font-size: 11px;
  background: transparent; border: 1px solid var(--border-default);
  color: var(--text-tertiary); transition: all 0.15s;
}
.sk-chip:hover { color: var(--text-primary); border-color: var(--border-strong, var(--border-default)); }
.sk-chip.on {
  color: var(--text-primary); font-weight: 600;
  border-color: var(--cat-clr, var(--interactive-secondary));
  background: color-mix(in srgb, var(--cat-clr, var(--interactive-secondary)) 14%, transparent);
}

.sk-error { margin: 0; font-size: 12px; color: #D47A7A; word-break: break-all; }

/* ── 空状态 ── */
.sk-empty {
  text-align: center; padding: 36px 20px;
  border: 1px dashed var(--border-default); border-radius: 12px;
  display: flex; flex-direction: column; align-items: center; gap: 6px;
}
.sk-empty.small { padding: 20px; }
.sk-empty-icon { font-size: 26px; color: var(--text-disabled); }
.sk-empty-title { margin: 4px 0 0; font-size: 13px; font-weight: 600; color: var(--text-secondary); }
.sk-empty-desc { margin: 0 0 6px; font-size: 12px; color: var(--text-tertiary); line-height: 1.6; }

/* ── 分组 ── */
.sk-group { display: flex; flex-direction: column; gap: 6px; }
.sk-group-head {
  display: flex; align-items: center; gap: 6px;
  padding: 2px 0; position: relative; padding-left: 10px;
}
.sk-group-head::before {
  content: ''; position: absolute; left: 0; top: 2px; bottom: 2px; width: 3px;
  border-radius: 2px; background: var(--cat-color, var(--text-tertiary));
}
.sk-cat-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--cat-color, var(--text-tertiary)); }
.sk-cat-name { font-size: 11px; font-weight: 700; color: var(--text-secondary); letter-spacing: 0.3px; }
.sk-cat-count {
  font-size: 10px; color: var(--text-tertiary);
  background: var(--interactive-hover);
  padding: 1px 7px; border-radius: 999px;
}

/* ── 卡片 ── */
.sk-card {
  background: var(--interactive-hover);
  border: 1px solid var(--border-default);
  border-radius: 10px; padding: 9px 14px;
  transition: opacity 0.2s, border-color 0.15s;
}
.sk-card:hover { border-color: var(--border-strong, var(--border-default)); }
.sk-card.is-disabled { opacity: 0.55; }
.sk-card.is-file { border-left: 3px solid rgba(232,146,124,0.35); }

.sk-card-head { display: flex; align-items: center; gap: 8px; }
.sk-card-head.clickable { cursor: pointer; }
.sk-expand-btn {
  background: transparent; border: none; cursor: pointer;
  color: var(--text-tertiary); padding: 4px; border-radius: 6px; display: flex; align-items: center;
}
.sk-expand-btn:hover { color: var(--text-primary); background: var(--interactive-hover); }
.sk-chevron { transition: transform 0.2s; }
.sk-chevron.open { transform: rotate(180deg); }

.sk-name-input {
  flex: 1; min-width: 0; background: transparent; border: none; outline: none;
  color: var(--text-primary); font-size: 13px; font-weight: 600; padding: 2px 4px; border-radius: 4px;
}
.sk-name-input:focus { background: var(--interactive-hover); }
.sk-file-name { flex: 1; font-size: 13px; font-weight: 600; color: var(--text-primary); }

.sk-priority {
  flex-shrink: 0; font-size: 10px; font-weight: 700; color: var(--text-primary);
  padding: 1px 6px; border-radius: 999px;
}

.sk-icon-btn {
  flex-shrink: 0; background: transparent; border: none; cursor: pointer;
  color: var(--icon-secondary, var(--text-tertiary)); padding: 4px 6px; border-radius: 6px;
  display: flex; align-items: center; transition: all 0.15s;
}
.sk-icon-btn:hover { color: var(--text-primary); background: var(--interactive-hover); }
.sk-icon-btn.danger:hover { color: #D47A7A; background: rgba(212,122,122,0.1); }

/* ── 滑动开关外观由 SettingsView 非 scoped 块的 .toggle-track / .toggle-knob 统一提供
      （设置窗口内所有开关共用一套规格） ── */

.sk-desc { margin: 6px 0 0 26px; font-size: 11px; color: var(--text-tertiary); line-height: 1.5; }
.sk-desc.ellipsis { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

/* ── 展开区 ── */
.sk-card-body { margin-top: 10px; border-top: 1px dashed var(--border-default); padding-top: 10px; }
.sk-field { margin-bottom: 10px; }
.sk-field label { display: block; font-size: 11px; color: var(--text-tertiary); margin-bottom: 4px; }
.sk-hint { font-weight: normal; color: var(--text-tertiary); }
.sk-field-row { display: flex; gap: 10px; }
.sk-field.half { flex: 1; min-width: 0; }
.sk-input {
  width: 100%; box-sizing: border-box;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-primary); padding: 7px 10px; border-radius: 8px; font-size: 12px; outline: none;
  transition: border-color 0.15s;
}
.sk-input:focus { border-color: var(--interactive-secondary); }
.sk-input.mono { font-family: 'JetBrains Mono', Consolas, monospace; font-size: 11px; }
.sk-rule { min-height: 110px; line-height: 1.5; resize: vertical; }

/* 分类选择器 */
.sk-cat-selector { display: flex; flex-wrap: wrap; gap: 4px; }
.sk-cat-opt {
  display: inline-flex; align-items: center; gap: 4px;
  padding: 3px 8px; border-radius: 999px; cursor: pointer; font-size: 10px;
  border: 1px solid var(--border-default); background: var(--input-bg);
  color: var(--text-tertiary); transition: all 0.15s;
}
.sk-cat-opt:hover { color: var(--text-primary); }
.sk-cat-opt.on {
  color: var(--text-primary); font-weight: 600;
  border-color: var(--cat-clr);
  background: color-mix(in srgb, var(--cat-clr) 16%, transparent);
}
.sk-opt-dot { width: 6px; height: 6px; border-radius: 50%; background: var(--cat-clr); }
.sk-cat-input {
  width: 76px; padding: 3px 8px; border-radius: 999px;
  border: 1px solid var(--border-strong); background: var(--input-bg);
  color: var(--text-primary); font-size: 10px; outline: none; box-sizing: border-box;
}

.sk-delete-btn {
  width: 100%; margin-top: 4px; padding: 7px;
  background: transparent; border: 1px solid rgba(212,122,122,0.5);
  color: #D47A7A; border-radius: 8px; cursor: pointer; font-size: 12px; transition: all 0.15s;
}
.sk-delete-btn:hover { background: rgba(212,122,122,0.1); border-color: #D47A7A; }

/* ── 文件源 ── */
.sk-file-section {
  margin-top: 10px; padding-top: 12px;
  border-top: 1px solid var(--border-default);
  display: flex; flex-direction: column; gap: 6px;
}

/* ── 区块头（技能目录 / 文件源共用：图标 + 标题 + 计数 + 右侧提示）── */
.sk-section-head { display: flex; align-items: center; gap: 8px; min-width: 0; }
.sk-section-icon {
  flex-shrink: 0; display: flex; align-items: center;
  color: var(--text-tertiary);
}
.sk-section-icon svg { width: 15px; height: 15px; }
.sk-section-title { flex-shrink: 0; font-size: 12px; font-weight: 600; color: var(--text-secondary); }
.sk-section-count {
  flex-shrink: 0; font-size: 10px; color: var(--text-tertiary);
  background: var(--interactive-hover);
  padding: 1px 7px; border-radius: 999px;
}
.sk-section-hint {
  margin-left: auto; font-size: 10px; color: var(--text-tertiary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}

/* ── 技能目录 ── */
.sk-dirs-section {
  margin-top: 10px; padding-top: 12px;
  border-top: 1px solid var(--border-default);
  display: flex; flex-direction: column; gap: 8px;
}
.sk-dir-list { display: flex; flex-direction: column; gap: 5px; }
.sk-dir-row {
  display: flex; align-items: center; gap: 9px;
  padding: 7px 11px; border-radius: 9px;
  background: var(--interactive-hover);
  border: 1px solid var(--border-default);
  transition: border-color 0.15s;
}
.sk-dir-row:hover { border-color: var(--border-strong, var(--border-default)); }
.sk-dir-row.builtin { border-style: dashed; background: transparent; }
.sk-dir-row.builtin:hover { border-color: var(--border-default); }
.sk-dir-icon {
  flex-shrink: 0; display: flex; align-items: center;
  color: #C9A050; opacity: 0.75;
}
.sk-dir-row.builtin .sk-dir-icon { color: var(--text-disabled); }
.sk-dir-icon svg { width: 15px; height: 15px; }
.sk-dir-path {
  flex: 1; min-width: 0; font-size: 11px; color: var(--text-secondary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.sk-dir-pill {
  flex-shrink: 0; font-size: 10px; font-weight: 600; color: var(--text-tertiary);
  border: 1px solid var(--border-default);
  padding: 1px 8px; border-radius: 999px;
}
.sk-dir-tag { flex-shrink: 0; font-size: 10px; color: var(--text-tertiary); }
.sk-dir-actions { display: flex; gap: 8px; }
.sk-dir-badge {
  flex-shrink: 0; font-size: 10px; color: #C9A050;
  background: color-mix(in srgb, #C9A050 16%, transparent);
  padding: 1px 7px; border-radius: 999px;
}
.mono { font-family: 'JetBrains Mono', Consolas, monospace; }

/* 带图标的按钮 */
.sk-btn.with-icon { display: inline-flex; align-items: center; gap: 6px; }
.sk-btn-icon { display: flex; align-items: center; color: var(--text-tertiary); }
.sk-btn-icon svg { width: 13px; height: 13px; }
.sk-btn:hover .sk-btn-icon { color: var(--text-primary); }
.sk-btn.danger {
  border-color: rgba(212,122,122,0.5); color: #D47A7A;
}
.sk-btn.danger:hover { background: rgba(212,122,122,0.1); border-color: #D47A7A; }
.sk-btn:disabled { opacity: 0.4; cursor: not-allowed; }
.sk-btn:disabled:hover { background: transparent; border-color: var(--border-default); }

.sk-file-content {
  margin: 0; padding: 10px 12px; border-radius: 8px;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-secondary); font-size: 11px; line-height: 1.6;
  white-space: pre-wrap; word-break: break-word; max-height: 260px; overflow-y: auto;
  font-family: 'JetBrains Mono', Consolas, monospace;
}
.sk-promote-btn {
  width: 100%; margin-top: 8px; padding: 7px;
  background: transparent; border: 1px solid var(--border-strong);
  color: var(--text-secondary); border-radius: 8px; cursor: pointer; font-size: 12px;
  transition: all 0.15s;
}
.sk-promote-btn:hover { color: var(--text-primary); border-color: var(--interactive-secondary); }

/* ── 模态框（Teleport 到 body；约定与 SettingsView/ImSettings 一致）── */
.modal-overlay {
  position: fixed; inset: 0; z-index: var(--z-overlay);
  display: flex; align-items: center; justify-content: center;
  background: rgba(0, 0, 0, 0.45);
  backdrop-filter: blur(3px);
}
.modal-box {
  width: 380px; max-width: calc(100vw - 48px);
  padding: 20px 22px 18px;
  border-radius: 14px;
  background: var(--clr-surface-container-high);
  border: 1px solid var(--border-default);
  box-shadow: 0 16px 48px rgba(0, 0, 0, 0.4);
  display: flex; flex-direction: column; gap: 12px;
}
.modal-head { display: flex; align-items: center; gap: 9px; }
.modal-head-icon {
  display: flex; align-items: center;
  color: var(--text-secondary);
}
.modal-head-icon svg { width: 17px; height: 17px; }
.modal-head-icon.danger { color: #D47A7A; }
.modal-head-icon.danger svg { width: 15px; height: 15px; }
.modal-title {
  font-size: 15px; font-weight: 600; color: var(--text-primary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.modal-desc { margin: 0; font-size: 12px; color: var(--text-secondary); line-height: 1.6; }
.modal-desc code {
  background: var(--interactive-hover);
  padding: 1px 5px; border-radius: 4px; font-size: 11px;
}
.modal-input {
  width: 100%; box-sizing: border-box;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-primary); padding: 8px 11px; border-radius: 9px; font-size: 12px;
  outline: none; transition: border-color 0.15s;
}
.modal-input:focus { border-color: var(--interactive-secondary); }
.modal-warn { margin: 7px 0 0; font-size: 11px; color: #C9A050; line-height: 1.5; }
.modal-actions { display: flex; gap: 8px; justify-content: flex-end; margin-top: 2px; }

/* 模态框过渡：渐隐 + 轻微上浮放大 */
.modal-pop-enter-active { transition: opacity 0.18s ease-out; }
.modal-pop-enter-active .modal-box { transition: transform 0.18s cubic-bezier(0.2, 0.9, 0.3, 1.2); }
.modal-pop-leave-active { transition: opacity 0.14s ease-in; }
.modal-pop-enter-from, .modal-pop-leave-to { opacity: 0; }
.modal-pop-enter-from .modal-box { transform: translateY(8px) scale(0.97); }

/* ── 轻提示（toast：底部居中悬浮，自动消失）── */
.sk-toast {
  position: fixed; left: 50%; bottom: 36px; transform: translateX(-50%);
  z-index: var(--z-toast);
  display: flex; align-items: center; gap: 8px;
  max-width: calc(100vw - 64px);
  padding: 9px 16px; border-radius: 10px;
  background: var(--clr-surface-container-high);
  border: 1px solid var(--border-default);
  box-shadow: 0 8px 28px rgba(0, 0, 0, 0.35);
}
.sk-toast-icon { display: flex; align-items: center; color: #8CB87A; flex-shrink: 0; }
.sk-toast-icon svg { width: 13px; height: 13px; }
.sk-toast.err .sk-toast-icon { color: #D47A7A; }
.sk-toast-msg {
  font-size: 12px; color: var(--text-secondary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.toast-slide-enter-active { transition: opacity 0.2s ease-out, transform 0.2s ease-out; }
.toast-slide-leave-active { transition: opacity 0.15s ease-in, transform 0.15s ease-in; }
.toast-slide-enter-from, .toast-slide-leave-to { opacity: 0; transform: translateX(-50%) translateY(10px); }

/* 动效减弱偏好：模态框/toast 只保留淡入淡出 */
@media (prefers-reduced-motion: reduce) {
  .modal-pop-enter-active .modal-box,
  .toast-slide-enter-active, .toast-slide-leave-active { transition: opacity 0.15s; }
  .modal-pop-enter-from .modal-box { transform: none; }
  .toast-slide-enter-from, .toast-slide-leave-to { transform: translateX(-50%); }
}
</style>
