// src/api/skill.ts — 设置页技能管理直连 command 封装（SkillSettings 消费）
// 职责：list_skill_files 的类型化薄包装。
//
// 文件源技能列表由 Rust 侧聚合（与 `skill` 工具同一实现），前端不再用 fs 插件
// 扫描技能目录——旧实现受 capability scope 限制（~/.agents 越界必抛），且抛点
// 无 per-root 隔离导致整表清空。
//
// 直连 command（非 rpc_handler 通道）：失败时后端返回 Err 字符串，由调用方呈现，
// 不降级吞错。

import { invoke } from '@tauri-apps/api/core'
import type { SkillFileEntry } from '@bindings/SkillFileEntry'

/**
 * 拉取全部文件源技能：
 * 主目录 {appData}/skills/ + 插件 skill 目录 + ~/.agents/skills/ + 自定义目录。
 *
 * 只读。ACL 仅 settings 窗口放行（capabilities/settings.json
 * `allow-list-skill-files`）；调用方需为 settings 窗口。
 */
export function listSkillFiles(): Promise<SkillFileEntry[]> {
  return invoke<SkillFileEntry[]>('list_skill_files')
}
