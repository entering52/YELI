// src/api/plugin.ts — 插件系统 RPC 封装（镜像 Rust plugins/manager.rs + manifest.rs）
// 职责: PluginManagerView 数据源 + 生命周期操作（列表/安装/审批/启停/卸载）
// 权限: ACL 写操作仅 settings 窗口；PluginList 亦允许 agent-space

import { invokeRpc } from '@/api/rpc'

/** 后端进程入口（镜像 Rust BackendEntry，camelCase） */
export interface PluginBackendEntry {
  command: string
  args: string[]
  env: Record<string, string>
  cwd?: string | null
}

/** 插件入口（镜像 Rust PluginEntry） */
export interface PluginEntry {
  backend?: PluginBackendEntry | null
  frontend?: string | null
}

/** 插件清单（镜像 Rust PluginManifest） */
export interface PluginManifestDto {
  id: string
  name: string
  version: string
  description: string
  author: string
  apiVersion: string
  entry: PluginEntry
  permissions: string[]
  toolPrefix?: string | null
  skills: string[]
  hooks: string[]
  homepage?: string | null
}

/** 插件状态快照（镜像 Rust PluginInfo，管理 UI 数据源） */
export interface PluginInfoDto {
  manifest: PluginManifestDto
  /** 进程已加载（工具可被 agent 调用） */
  loaded: boolean
  enabled: boolean
  grantedPermissions: string[]
  /** 已声明但未授权（审批面板高亮） */
  pendingPermissions: string[]
  toolNames: string[]
  error?: string | null
}

/** PluginList 响应（权限字典由后端下发——单一真相源，前端不维护镜像） */
export interface PluginListResult {
  plugins: PluginInfoDto[]
  /** 权限 id → 中文说明（镜像 Rust permission.rs KNOWN_PERMISSIONS） */
  knownPermissions: Record<string, string>
}

/** 已安装插件列表（含未加载）+ 权限字典 */
export function pluginList(): Promise<PluginListResult> {
  return invokeRpc<PluginListResult>({ type: 'pluginList' })
}

/** 从本地目录安装（复制到 {appData}/plugins/<id>；返回 manifest 供审批） */
export function pluginInstallFromDir(sourceDir: string): Promise<PluginManifestDto> {
  return invokeRpc<PluginManifestDto>({ type: 'pluginInstallFromDir', sourceDir })
}

/** 审批权限（全量替换授权）；已启用则自动尝试加载 */
export async function pluginApprove(pluginId: string, permissions: string[]): Promise<void> {
  await invokeRpc<unknown>({ type: 'pluginApprove', pluginId, permissions })
}

/** 启用/禁用（enabled 且权限齐全 → 加载；disabled → 卸载） */
export async function pluginSetEnabled(pluginId: string, enabled: boolean): Promise<void> {
  await invokeRpc<unknown>({ type: 'pluginSetEnabled', pluginId, enabled })
}

/** 卸载（关进程 + 删目录 + 撤销授权与启用状态） */
export async function pluginUninstall(pluginId: string): Promise<void> {
  await invokeRpc<unknown>({ type: 'pluginUninstall', pluginId })
}
