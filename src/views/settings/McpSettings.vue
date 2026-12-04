<script setup lang="ts">
// src/views/settings/McpSettings.vue — MCP 节点管理页（2026-08-19 自聊天室 McpPanel 迁入）
// 职责: 本地 MCP 技能节点的增删改/启停/安全等级，配置持久化于 mcp.configs
// 数据流: settings 窗口独立读写 → config://changed 广播 → 聊天窗口热同步

import { ref, computed, onMounted } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { useRustConfig } from '@/composables/useRustConfig'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { useConfirm } from '@/composables/useConfirm'
import type { McpConfig } from '@/types/config'
import { isConfigDegradedError } from '@/api/rpc'

const rc = useRustConfig()

// 原生 window.confirm() 在本应用静默返回 true 且没有任何 UI（判据见 tests/unit/nativeDialogBan.test.ts）
const { confirm, notify } = useConfirm()

const configs = ref<McpConfig[]>([])
const loading = ref(true)
const saveError = ref('')
/** 自我写抑制：persist() 触发的 config://changed 不回环重载（防编辑态被重置） */
let selfWriteUntil = 0

// ── 统计 ──
const enabledCount = computed(() => configs.value.filter(c => c.enabled).length)
const confirmCount = computed(() => configs.value.filter(c => c.danger === 'confirm').length)
const restrictedCount = computed(() => configs.value.filter(c => c.tools != null).length)

async function load() {
  loading.value = true
  try {
    configs.value = (await rc.getMcpConfigs()) ?? []
    saveError.value = ''
  } finally {
    loading.value = false
  }
}

/** 每次变更即持久化（与旧面板 saveMcpConfigs 语义一致） */
async function persist() {
  selfWriteUntil = Date.now() + 800
  try {
    await rc.setMcpConfigs(configs.value)
    saveError.value = ''
  } catch (err) {
    if (!isConfigDegradedError(err)) saveError.value = String(err)
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉
  }
}

function addNew() {
  const item: McpConfig = {
    name: '新节点 (如 Filesystem)',
    command: 'node',
    args: [],
    env: null,
    enabled: false,
    danger: 'safe',
    isExpanded: true,
  }
  configs.value.push(item)
  persist()
}

async function remove(index: number) {
  const item = configs.value[index]
  if (!item) return
  const ok = await confirm({
    title: '删除 MCP 节点',
    message: `将删除节点「${item.name}」（命令：${item.command}）。\n它的参数、环境变量、安全等级和工具白名单一起消失，重新接入要全部再填一遍。`,
    danger: true,
  })
  if (!ok) return
  // 弹窗挂起期间 config://changed 可能整表重载（他窗口改了配置），那时按 index 删会删错节点
  // ⇒ 回来时按身份重新定位；已经找不到说明这次删除不成立，说清楚而不是静默
  const at = configs.value.findIndex(c => c === item || (c.name === item.name && c.command === item.command))
  if (at < 0) {
    void notify({ title: '未删除', message: `节点「${item.name}」已不在当前列表里（配置被其他窗口刷新过），本次删除没有执行。` })
    return
  }
  configs.value.splice(at, 1)
  await persist()
}

function toggle(index: number) {
  configs.value[index] = { ...configs.value[index], enabled: !configs.value[index].enabled }
  persist()
}

function setDanger(index: number, danger: McpConfig['danger']) {
  configs.value[index] = { ...configs.value[index], danger }
  persist()
}

/** 工具白名单范围：全部工具（null）↔ 仅白名单（数组）。开启即 fail-closed——
 *  空数组 = 该节点一个工具都不注入/执行，由用户显式填入工具名。 */
function setToolsScope(index: number, mode: 'all' | 'whitelist') {
  const item = configs.value[index]
  if (mode === 'all') {
    if (item.tools == null) return
    configs.value[index] = { ...item, tools: null }
  } else {
    if (item.tools != null) return
    configs.value[index] = { ...item, tools: [] }
  }
  persist()
}

/** 名单输入：逗号/换行分隔，去空白去重（Rust 侧精确匹配，不做大小写折叠） */
function onToolsInput(index: number, raw: string) {
  const names = [...new Set(raw.split(/[,\n]/).map(s => s.trim()).filter(Boolean))]
  configs.value[index] = { ...configs.value[index], tools: names }
}

function whitelistLabel(config: McpConfig): string {
  const n = config.tools?.length ?? 0
  return n === 0 ? '工具全禁用' : `${n} 工具`
}

function whitelistTitle(config: McpConfig): string {
  const n = config.tools?.length ?? 0
  return n === 0
    ? '白名单已开启但为空：该节点全部工具不注入、不执行'
    : `仅注入/执行名单内 ${n} 个工具`
}

/** 参数编辑：英文逗号分隔 ↔ string[] */
function onArgsInput(index: number, raw: string) {
  configs.value[index] = {
    ...configs.value[index],
    args: raw.split(',').map(s => s.trim()).filter(Boolean),
  }
}

/** 展开/收起——isExpanded 存于节点对象（旧面板语义，编辑名称不影响展开态） */
function toggleExpand(index: number) {
  const item = configs.value[index]
  configs.value[index] = { ...item, isExpanded: !item.isExpanded }
}

onMounted(async () => {
  await load()
})

// Agent 经对话改 MCP（mcp_manage 工具）→ config://changed → 此处热刷新
// （订阅生命周期经 useTauriEvents 收口，卸载必释放）
useTauriEvents(() => [
  listen<{ key: string }>(EVENT.CONFIG_CHANGED, (event) => {
    if (event.payload.key !== 'mcp.configs') return
    if (Date.now() < selfWriteUntil) return // 自己写的，跳过
    load()
  }),
])
</script>

<template>
  <div class="mcp-settings">
    <!-- 工具条：统计 + 添加 -->
    <div class="ms-toolbar">
      <div class="ms-stats">
        <span class="ms-stat"><b>{{ configs.length }}</b> 个节点</span>
        <span class="ms-stat ok" v-if="enabledCount > 0"><b>{{ enabledCount }}</b> 已启用</span>
        <span class="ms-stat warn" v-if="confirmCount > 0"><b>{{ confirmCount }}</b> 需确认</span>
        <span class="ms-stat" v-if="restrictedCount > 0"><b>{{ restrictedCount }}</b> 限工具</span>
      </div>
      <button class="ms-add-btn" @click="addNew">＋ 添加节点</button>
    </div>

    <p v-if="saveError" class="ms-error">保存失败：{{ saveError }}</p>

    <!-- 空状态 -->
    <div v-if="!loading && configs.length === 0" class="ms-empty">
      <div class="ms-empty-icon">⌘</div>
      <p class="ms-empty-title">还没有 MCP 节点</p>
      <p class="ms-empty-desc">
        MCP 节点是夜璃的外部工具进程（文件系统、浏览器、数据库等）。<br/>
        添加一个节点，填写启动命令即可让 AI 获得对应能力。
      </p>
    </div>

    <!-- 节点卡片 -->
    <div
      v-for="(config, index) in configs"
      :key="index"
      class="ms-card"
      :class="{ 'is-disabled': !config.enabled }"
    >
      <div class="ms-card-head clickable" @click="toggleExpand(index)">
        <button class="ms-expand-btn" :aria-expanded="!!config.isExpanded" @click.stop="toggleExpand(index)">
          <svg class="ms-chevron" :class="{ open: config.isExpanded }" viewBox="0 0 16 16" width="12" height="12">
            <path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>
          </svg>
        </button>
        <input
          type="text"
          v-model="config.name"
          class="ms-name-input"
          placeholder="节点名称"
          @click.stop
          @change="persist()"
        >
        <span class="ms-danger-badge" :class="config.danger === 'confirm' ? 'warn' : 'ok'">
          {{ config.danger === 'confirm' ? '需确认' : '直执行' }}
        </span>
        <span
          v-if="config.tools != null"
          class="ms-whitelist-badge"
          :class="{ empty: config.tools.length === 0 }"
          :title="whitelistTitle(config)"
        >
          {{ whitelistLabel(config) }}
        </span>
        <button class="ms-toggle toggle-track" :class="{ on: config.enabled }" @click.stop="toggle(index)" :title="config.enabled ? '点击停用' : '点击启用'">
          <span class="ms-knob toggle-knob"></span>
        </button>
      </div>

      <div v-show="config.isExpanded" class="ms-card-body">
        <div class="ms-field">
          <label>执行器</label>
          <input type="text" v-model="config.command" class="ms-input" placeholder="如 node, python, npx.cmd" @change="persist()">
        </div>
        <div class="ms-field">
          <label>运行参数 <span class="ms-hint">英文逗号分隔</span></label>
          <input
            type="text"
            class="ms-input mono"
            :value="config.args.join(', ')"
            placeholder="如 D:/scripts/plugin.js, --port=3000"
            @change="onArgsInput(index, ($event.target as HTMLInputElement).value); persist()"
          >
        </div>
        <div class="ms-field">
          <label>安全等级</label>
          <div class="ms-danger-group" role="radiogroup" aria-label="安全等级">
            <button
              class="ms-danger-btn ok"
              :class="{ on: (config.danger ?? 'safe') === 'safe' }"
              role="radio"
              :aria-checked="(config.danger ?? 'safe') === 'safe'"
              @click="setDanger(index, 'safe')"
            >安全直执行</button>
            <button
              class="ms-danger-btn warn"
              :class="{ on: config.danger === 'confirm' }"
              role="radio"
              :aria-checked="config.danger === 'confirm'"
              @click="setDanger(index, 'confirm')"
            >每次调用需确认</button>
          </div>
          <p class="ms-field-note">「需确认」的节点每次调用前会弹窗征求你的同意，适合有写入或删除能力的工具。</p>
        </div>
        <div class="ms-field">
          <label>工具白名单 <span class="ms-hint">限制该节点暴露给 AI 的工具</span></label>
          <div class="ms-scope-group" role="radiogroup" aria-label="工具范围">
            <button
              class="ms-scope-btn"
              :class="{ on: config.tools == null }"
              role="radio"
              :aria-checked="config.tools == null"
              @click="setToolsScope(index, 'all')"
            >全部工具</button>
            <button
              class="ms-scope-btn"
              :class="{ on: config.tools != null }"
              role="radio"
              :aria-checked="config.tools != null"
              @click="setToolsScope(index, 'whitelist')"
            >仅白名单</button>
          </div>
          <textarea
            v-if="config.tools != null"
            class="ms-input mono ms-tools-input"
            :value="(config.tools ?? []).join(', ')"
            placeholder="如 click, type_text, hotkey（逗号或换行分隔，精确匹配）"
            rows="3"
            @change="onToolsInput(index, ($event.target as HTMLTextAreaElement).value); persist()"
          ></textarea>
          <p class="ms-field-note">
            「全部工具」不限制。「仅白名单」只注入并允许执行名单内工具；名单为空 = 该节点全部禁用（fail-closed）。
            委托给外部 Agent 的会话不受此名单约束（ACP 透传整台 server）。
          </p>
        </div>
        <button class="ms-delete-btn" @click="remove(index)">删除此节点</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.mcp-settings { display: flex; flex-direction: column; gap: 10px; }

/* ── 工具条 ── */
.ms-toolbar { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
.ms-stats { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.ms-stat {
  font-size: 11px; color: var(--text-tertiary);
  background: var(--interactive-hover);
  padding: 3px 10px; border-radius: 999px;
}
.ms-stat b { color: var(--text-primary); font-weight: 600; }
.ms-stat.ok b { color: #8CB87A; }
.ms-stat.warn b { color: #C9A050; }
.ms-add-btn {
  padding: 6px 14px; border-radius: 8px; cursor: pointer;
  background: var(--interactive-secondary); color: var(--text-primary);
  border: none; font-size: 12px; transition: filter 0.15s;
}
.ms-add-btn:hover { filter: brightness(1.15); }

.ms-error {
  margin: 0; font-size: 12px; color: #D47A7A;
  word-break: break-all;
}

/* ── 空状态 ── */
.ms-empty {
  text-align: center; padding: 36px 20px;
  border: 1px dashed var(--border-default); border-radius: 12px;
}
.ms-empty-icon { font-size: 26px; color: var(--text-disabled); }
.ms-empty-title { margin: 8px 0 4px; font-size: 13px; font-weight: 600; color: var(--text-secondary); }
.ms-empty-desc { margin: 0; font-size: 12px; color: var(--text-tertiary); line-height: 1.6; }

/* ── 卡片 ── */
.ms-card {
  background: var(--interactive-hover);
  border: 1px solid var(--border-default);
  border-radius: 10px; padding: 10px 14px;
  transition: opacity 0.2s, border-color 0.15s;
}
.ms-card:hover { border-color: var(--border-strong, var(--border-default)); }
.ms-card.is-disabled { opacity: 0.55; }

.ms-card-head { display: flex; align-items: center; gap: 8px; }
.ms-card-head.clickable { cursor: pointer; }
.ms-expand-btn {
  background: transparent; border: none; cursor: pointer;
  color: var(--text-tertiary); padding: 4px; border-radius: 6px;
  display: flex; align-items: center;
}
.ms-expand-btn:hover { color: var(--text-primary); background: var(--interactive-hover); }
.ms-chevron { transition: transform 0.2s; }
.ms-chevron.open { transform: rotate(180deg); }

.ms-name-input {
  flex: 1; min-width: 0; background: transparent; border: none; outline: none;
  color: var(--text-primary); font-size: 13px; font-weight: 600;
  padding: 2px 4px; border-radius: 4px;
}
.ms-name-input:focus { background: var(--interactive-hover); }

.ms-danger-badge {
  flex-shrink: 0; font-size: 10px; padding: 2px 8px; border-radius: 999px;
}
.ms-danger-badge.ok { color: #8CB87A; background: rgba(140,184,122,0.12); }
.ms-danger-badge.warn { color: #C9A050; background: rgba(201,160,80,0.12); }

.ms-whitelist-badge {
  flex-shrink: 0; font-size: 10px; padding: 2px 8px; border-radius: 999px;
  color: var(--text-tertiary); background: var(--interactive-hover);
  border: 1px solid var(--border-default);
}
.ms-whitelist-badge.empty { color: #C9A050; border-color: rgba(201,160,80,0.5); }

/* ── 滑动开关外观由 SettingsView 非 scoped 块的 .toggle-track / .toggle-knob 统一提供
      （设置窗口内所有开关共用一套规格） ── */

/* ── 展开区 ── */
.ms-card-body { margin-top: 12px; border-top: 1px dashed var(--border-default); padding-top: 12px; }
.ms-field { margin-bottom: 12px; }
.ms-field:last-of-type { margin-bottom: 0; }
.ms-field label { display: block; font-size: 11px; color: var(--text-tertiary); margin-bottom: 4px; }
.ms-hint { font-weight: normal; color: var(--text-tertiary); }
.ms-input {
  width: 100%; box-sizing: border-box;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-primary); padding: 7px 10px; border-radius: 8px; font-size: 12px; outline: none;
  transition: border-color 0.15s;
}
.ms-input:focus { border-color: var(--interactive-secondary); }
.ms-input.mono { font-family: 'JetBrains Mono', Consolas, monospace; font-size: 11px; }
.ms-field-note { margin: 6px 0 0; font-size: 11px; color: var(--text-tertiary); line-height: 1.5; }

.ms-danger-group { display: flex; gap: 8px; }
.ms-danger-btn {
  flex: 1; padding: 7px 10px; border-radius: 8px; cursor: pointer; font-size: 12px;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-tertiary); transition: all 0.15s;
}
.ms-danger-btn:hover { color: var(--text-primary); }
.ms-danger-btn.ok.on { color: #8CB87A; border-color: rgba(140,184,122,0.5); background: rgba(140,184,122,0.1); }
.ms-danger-btn.warn.on { color: #C9A050; border-color: rgba(201,160,80,0.5); background: rgba(201,160,80,0.1); }

.ms-scope-group { display: flex; gap: 8px; }
.ms-scope-btn {
  flex: 1; padding: 7px 10px; border-radius: 8px; cursor: pointer; font-size: 12px;
  background: var(--input-bg); border: 1px solid var(--border-default);
  color: var(--text-tertiary); transition: all 0.15s;
}
.ms-scope-btn:hover { color: var(--text-primary); }
.ms-scope-btn.on {
  color: var(--text-primary); border-color: var(--interactive-secondary);
  background: var(--interactive-hover);
}
.ms-tools-input { margin-top: 8px; resize: vertical; min-height: 64px; line-height: 1.5; }

.ms-delete-btn {
  width: 100%; margin-top: 12px; padding: 7px;
  background: transparent; border: 1px solid rgba(212,122,122,0.5);
  color: #D47A7A; border-radius: 8px; cursor: pointer; font-size: 12px; transition: all 0.15s;
}
.ms-delete-btn:hover { background: rgba(212,122,122,0.1); border-color: #D47A7A; }
</style>
