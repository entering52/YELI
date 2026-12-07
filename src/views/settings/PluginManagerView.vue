<script setup lang="ts">
// src/views/settings/PluginManagerView.vue — 插件管理面板
// 职责: 已安装插件列表 + 生命周期操作（安装/审批/启停/卸载）
// 数据源: pluginList RPC + plugin://changed 事件驱动刷新
// 权限: 本组件挂 settings 窗口（ACL 写操作仅 settings 放行）

import { ref, onMounted } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { useConfirm } from '@/composables/useConfirm'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import {
  pluginList, pluginInstallFromDir, pluginApprove, pluginSetEnabled, pluginUninstall,
  type PluginInfoDto,
} from '@/api/plugin'

// 原生 window.confirm() 在本应用静默返回 true 且没有任何 UI（判据见 tests/unit/nativeDialogBan.test.ts）
// ⇒ 卸载插件（连带删目录与授权）必须走应用内确认，否则这道闸门形同不存在。
const { confirm } = useConfirm()

const plugins = ref<PluginInfoDto[]>([])
/** 权限 id → 中文说明（后端 PluginList 下发，单一真相源） */
const knownPermissions = ref<Record<string, string>>({})
const loading = ref(false)
const actionError = ref('')
/** 审批弹层：插件 id → 勾选的权限集 */
const approvingId = ref('')
const approveSelection = ref<Record<string, boolean>>({})

async function refresh() {
  loading.value = true
  try {
    const r = await pluginList()
    plugins.value = r.plugins
    knownPermissions.value = r.knownPermissions ?? {}
    actionError.value = ''
  } catch (e) {
    actionError.value = String(e)
  } finally {
    loading.value = false
  }
}

/** 安装：选择目录（须含 manifest.json）→ 复制入库 → 进入审批流程 */
async function installFromDir() {
  try {
    actionError.value = ''
    const { open } = await import('@tauri-apps/plugin-dialog')
    const dir = await open({ directory: true, multiple: false })
    if (!dir || typeof dir !== 'string') return
    const manifest = await pluginInstallFromDir(dir)
    await refresh()
    // 安装完成直接进入审批弹层（待批权限全选）
    openApprove(manifest.id, manifest.permissions)
  } catch (e) {
    actionError.value = String(e)
  }
}

function openApprove(pluginId: string, perms: string[]) {
  approvingId.value = pluginId
  const sel: Record<string, boolean> = {}
  for (const p of perms) sel[p] = true
  approveSelection.value = sel
}

async function confirmApprove() {
  const id = approvingId.value
  if (!id) return
  const perms = Object.entries(approveSelection.value)
    .filter(([, v]) => v)
    .map(([k]) => k)
  try {
    await pluginApprove(id, perms)
    approvingId.value = ''
    await refresh()
  } catch (e) {
    actionError.value = String(e)
  }
}

async function toggleEnabled(p: PluginInfoDto, enabled: boolean) {
  try {
    actionError.value = ''
    await pluginSetEnabled(p.manifest.id, enabled)
    await refresh()
  } catch (e) {
    actionError.value = String(e)
  }
}

async function uninstall(p: PluginInfoDto) {
  const ok = await confirm({
    title: '卸载插件',
    message: `将卸载插件「${p.manifest.name}」：它的插件目录和已审批的权限一并删除，重新使用需要重新安装并重新授权。`,
    danger: true,
  })
  if (!ok) return
  try {
    actionError.value = ''
    await pluginUninstall(p.manifest.id)
    await refresh()
  } catch (e) {
    actionError.value = String(e)
  }
}

function permLabel(perm: string): string {
  return knownPermissions.value[perm] ?? perm
}

onMounted(async () => {
  await refresh()
})

// 外部变化（Rust 启动加载/卸载广播）→ 静默刷新
// （订阅生命周期经 useTauriEvents 收口，卸载必释放）
useTauriEvents(() => [
  listen(EVENT.PLUGIN_CHANGED, () => {
    refresh()
  }),
])
</script>

<template>
  <div class="plugin-manager">
    <SettingsPageHeader title="插件管理" desc="为夜璃扩展外部工具、技能与 hook——安装后逐项审批权限，AI 即可调用。">
      <template #actions>
        <button class="pm-install-btn" @click="installFromDir">从目录安装…</button>
      </template>
    </SettingsPageHeader>
    <p v-if="actionError" class="pm-error">{{ actionError }}</p>
    <p v-if="!loading && !plugins.length" class="pm-empty">
      暂无已安装插件。插件目录须包含 manifest.json（apiVersion: "1"）。
    </p>

    <div v-for="p in plugins" :key="p.manifest.id" class="pm-card">
      <div class="pm-card-head">
        <div class="pm-meta">
          <span class="pm-name">{{ p.manifest.name }}</span>
          <span class="pm-version">v{{ p.manifest.version }}</span>
          <span class="pm-badge" :class="p.loaded ? 'ok' : 'off'">
            {{ p.loaded ? '已加载' : p.enabled ? '未加载' : '已停用' }}
          </span>
        </div>
        <label class="pm-toggle" title="启用/停用">
          <input
            type="checkbox"
            :checked="p.enabled"
            @change="toggleEnabled(p, ($event.target as HTMLInputElement).checked)"
          />
          <span>启用</span>
        </label>
      </div>
      <p class="pm-desc">{{ p.manifest.description || '（无描述）' }}</p>
      <div class="pm-row">
        <span class="pm-label">ID:</span><code>{{ p.manifest.id }}</code>
      </div>
      <div v-if="p.toolNames.length" class="pm-row">
        <span class="pm-label">工具:</span>
        <code class="pm-tools">{{ p.toolNames.join('、') }}</code>
      </div>
      <div v-if="p.manifest.skills.length" class="pm-row">
        <span class="pm-label">技能目录:</span><code>{{ p.manifest.skills.join('、') }}</code>
      </div>
      <div class="pm-row">
        <span class="pm-label">权限:</span>
        <template v-if="p.manifest.permissions.length">
          <span
            v-for="perm in p.manifest.permissions"
            :key="perm"
            class="pm-perm"
            :class="{ granted: p.grantedPermissions.includes(perm) }"
          >
            {{ permLabel(perm) }}
          </span>
        </template>
        <span v-else class="pm-perm none">无</span>
      </div>
      <div class="pm-card-actions">
        <button
          v-if="p.pendingPermissions.length"
          class="pm-btn primary"
          @click="openApprove(p.manifest.id, p.pendingPermissions)"
        >
          审批 {{ p.pendingPermissions.length }} 项待授权限
        </button>
        <button class="pm-btn danger" @click="uninstall(p)">卸载</button>
      </div>
    </div>

    <!-- 审批弹层 -->
    <div v-if="approvingId" class="pm-approve-mask" @click.self="approvingId = ''">
      <div class="pm-approve">
        <h3>权限审批</h3>
        <p class="pm-approve-hint">勾选授予的权限；未授权能力在加载时被跳过（fail-closed）。</p>
        <label
          v-for="(_checked, perm) in approveSelection"
          :key="perm"
          class="pm-approve-item"
        >
          <input type="checkbox" v-model="approveSelection[perm]" />
          <span><code>{{ perm }}</code> — {{ permLabel(perm) }}</span>
        </label>
        <div class="pm-approve-actions">
          <button class="pm-btn" @click="approvingId = ''">取消</button>
          <button class="pm-btn primary" @click="confirmApprove">授予并加载</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.plugin-manager {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.pm-install-btn {
  padding: 6px 14px;
  border: 1px solid var(--border-default);
  border-radius: 8px;
  background: transparent;
  color: var(--text-primary);
  font-size: 13px;
  cursor: pointer;
}
.pm-install-btn:hover {
  background: var(--interactive-hover);
}
.pm-error {
  color: var(--clr-error);
  font-size: 12px;
  margin: 0;
  word-break: break-all;
}
.pm-empty {
  color: var(--text-tertiary);
  font-size: 13px;
  margin: 0;
}
.pm-card {
  border: 1px solid var(--border-default);
  border-radius: 10px;
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.pm-card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.pm-meta {
  display: flex;
  align-items: center;
  gap: 8px;
}
.pm-name {
  font-size: 14px;
  font-weight: 600;
}
.pm-version {
  font-size: 12px;
  color: var(--text-tertiary);
}
.pm-badge {
  font-size: 11px;
  padding: 1px 8px;
  border-radius: 999px;
}
.pm-badge.ok {
  background: color-mix(in srgb, var(--clr-success) 15%, transparent);
  color: var(--clr-success);
}
.pm-badge.off {
  background: rgba(108, 112, 134, 0.2);
  color: var(--text-tertiary);
}
.pm-toggle {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--text-secondary);
  cursor: pointer;
}
.pm-desc {
  margin: 0;
  font-size: 12px;
  color: var(--text-secondary);
}
.pm-row {
  display: flex;
  align-items: baseline;
  gap: 6px;
  font-size: 12px;
  flex-wrap: wrap;
}
.pm-label {
  color: var(--text-tertiary);
  flex-shrink: 0;
}
.pm-tools {
  word-break: break-all;
}
.pm-perm {
  font-size: 11px;
  padding: 1px 8px;
  border-radius: 999px;
  border: 1px solid var(--border-default);
  color: var(--text-tertiary);
}
.pm-perm.granted {
  border-color: color-mix(in srgb, var(--clr-success) 50%, transparent);
  color: var(--clr-success);
}
.pm-perm.none {
  border: none;
}
.pm-card-actions {
  display: flex;
  gap: 8px;
  margin-top: 4px;
}
.pm-btn {
  padding: 4px 12px;
  border: 1px solid var(--border-default);
  border-radius: 8px;
  background: transparent;
  color: var(--text-primary);
  font-size: 12px;
  cursor: pointer;
}
.pm-btn.primary {
  border-color: color-mix(in srgb, var(--clr-info) 60%, transparent);
  color: var(--clr-info);
}
.pm-btn.danger:hover {
  border-color: color-mix(in srgb, var(--clr-error) 60%, transparent);
  color: var(--clr-error);
}
.pm-approve-mask {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.5);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 100;
}
.pm-approve {
  background: var(--clr-surface-container-high);
  border: 1px solid var(--border-default);
  border-radius: 12px;
  padding: 18px 20px;
  width: 360px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.pm-approve h3 {
  margin: 0;
  font-size: 15px;
}
.pm-approve-hint {
  margin: 0;
  font-size: 12px;
  color: var(--text-tertiary);
}
.pm-approve-item {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  cursor: pointer;
}
.pm-approve-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 6px;
}
</style>
