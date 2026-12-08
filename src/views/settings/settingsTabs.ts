//! 设置窗侧边栏 tab 目录（id / 文案 / 图标单一来源）。
//! 新增 tab 只需在此追加一项（并指定它属于哪一组）。

/** 侧栏分组（极轻的分组小标题）：基础 / 伴侣与感知 / 引擎与扩展 / 连接与系统 */
export type SettingsGroupId = 'base' | 'companion' | 'engine' | 'connect'

export interface SettingsTab {
  id: string
  label: string
  group: SettingsGroupId
  icon: string       // SVG HTML 字符串
  component?: string // 对应的动态组件名（可选）
}

const UI_GEAR = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M128,152a24,24,0,1,0-24-24A24,24,0,0,0,128,152Zm71.5-18.7,21.7-10.8a8,8,0,0,0,3.6-10.7l-13.4-23.2a8,8,0,0,0-10-3.8l-21.3,9a88.1,88.1,0,0,0-16.1-10.7L161,60.8A8,8,0,0,0,153.2,54H102.8a8,8,0,0,0-7.8,6.8L92,83.1A88.1,88.1,0,0,0,75.9,93.8l-21.3-9a8,8,0,0,0-10,3.8L31.2,111.8a8,8,0,0,0,3.6,10.7l21.7,10.8a87.1,87.1,0,0,0,0,19.4l-21.7,10.8a8,8,0,0,0-3.6,10.7l13.4,23.2a8,8,0,0,0,10,3.8l21.3-9a88.1,88.1,0,0,0,16.1,10.7l3,22.3a8,8,0,0,0,7.8,6.8h50.4a8,8,0,0,0,7.8-6.8l3-22.3a88.1,88.1,0,0,0,16.1-10.7l21.3,9a8,8,0,0,0,10-3.8l13.4-23.2a8,8,0,0,0-3.6-10.7l-21.7-10.8A87.1,87.1,0,0,0,199.5,133.3Z"></path></svg>'
const UI_USER = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M128,120a40,40,0,1,0-40-40A40,40,0,0,0,128,120Zm0,16c-53,0-96,28.7-96,64a8,8,0,0,0,8,8H216a8,8,0,0,0,8-8C224,164.7,181,136,128,136Z"></path></svg>'
const UI_PALETTE = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M128,40A88,88,0,1,0,216,128c0-22-16-40-40-40H160a24,24,0,0,1,24-24C184,52.9,157.9,40,128,40ZM84,104a12,12,0,1,1-12-12A12,12,0,0,1,84,104Zm44-28a12,12,0,1,1-12-12A12,12,0,0,1,128,76Zm44,28a12,12,0,1,1-12-12A12,12,0,0,1,172,104Z"></path></svg>'
const UI_CPU = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M80,104a12,12,0,1,1-12-12A12,12,0,0,1,80,104Zm84-12a12,12,0,1,0,12,12A12,12,0,0,0,164,92ZM224,136v40a16,16,0,0,1-16,16H184V208a16,16,0,0,1-16,16H88a16,16,0,0,1-16-16V192H48a16,16,0,0,1-16-16V136ZM168,48a8,8,0,0,0-8-8H96a8,8,0,0,0-8,8V80h80Z"></path></svg>'
const UI_MIC = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M128,176a48.1,48.1,0,0,0,48-48V64a48,48,0,0,0-96,0v64A48.1,48.1,0,0,0,128,176ZM200,128a72.1,72.1,0,0,1-144,0M128,200v40m-32,0h64"></path></svg>'
const UI_INFO = '<svg viewBox="0 0 256 256"><circle cx="128" cy="128" r="96" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></circle><polyline points="120 120 128 120 128 176 136 176" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></polyline><circle cx="126" cy="84" r="12"></circle></svg>'
const UI_PACKAGE = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M224,177.3V78.7a8.1,8.1,0,0,0-4.1-7l-88-49.5a7.8,7.8,0,0,0-7.8,0l-88,49.5a8.1,8.1,0,0,0-4.1,7v98.6a8.1,8.1,0,0,0,4.1,7l88,49.5a7.8,7.8,0,0,0,7.8,0l88-49.5A8.1,8.1,0,0,0,224,177.3Z"></path><polyline points="177 152.5 177 100.5 80 47" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></polyline><polyline points="222.9 74.6 128 128 33.1 74.6" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></polyline><line x1="128" y1="128" x2="128" y2="234.8" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line></svg>'
const UI_SMILEY = '<svg viewBox="0 0 256 256"><circle cx="128" cy="128" r="96" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></circle><circle cx="92" cy="108" r="12"></circle><circle cx="164" cy="108" r="12"></circle><path d="M160,152a40,40,0,0,1-64,0" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'
const UI_DATABASE = '<svg viewBox="0 0 256 256"><ellipse cx="128" cy="72" rx="84" ry="36" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></ellipse><path d="M44,72V184a84,36 0 0 0 168,0V72" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path><path d="M44,128a84,36 0 0 0 168,0" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'
const UI_LIGHTNING = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M152,24L64,144h56l-8,88,88-120h-56l8-88z"></path></svg>'
const UI_PLUG = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M68,24V72M188,24V72M40,96H216v16c0,39.4-39.4,72-88,72s-88-32.6-88-72V96zM128,184v48"></path></svg>'
const UI_CHAT = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M128,24A104,104,0,0,0,36.8,176L16,240l64-20.8A104,104,0,1,0,128,24Z"></path></svg>'
const UI_GLOBE = '<svg viewBox="0 0 256 256"><circle cx="128" cy="128" r="96" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></circle><line x1="32" y1="128" x2="224" y2="128" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><path d="M128,32a144,144 0 0 0 0,192a144,144 0 0 0 0-192" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'
const UI_GRID = '<svg viewBox="0 0 256 256"><rect x="40" y="40" width="72" height="72" rx="12" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></rect><rect x="144" y="40" width="72" height="72" rx="12" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></rect><rect x="40" y="144" width="72" height="72" rx="12" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></rect><rect x="144" y="144" width="72" height="72" rx="12" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></rect></svg>'
const UI_IMAGE = '<svg viewBox="0 0 256 256"><rect x="32" y="48" width="192" height="160" rx="16" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></rect><circle cx="88" cy="100" r="18" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></circle><path d="M224,168l-50.1-50.1a8,8,0,0,0-11.3,0L64,215.7" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></path></svg>'

/** 分组顺序即侧栏显示顺序 */
export const settingsGroups: { id: SettingsGroupId; label: string }[] = [
  { id: 'base', label: '基础' },
  { id: 'companion', label: '伴侣与感知' },
  { id: 'engine', label: '引擎与扩展' },
  { id: 'connect', label: '连接与系统' },
]

/** 共 15 项；数组顺序即组内显示顺序（先按组、再按组内顺序排列） */
export const settingsTabs: SettingsTab[] = [
  // 基础
  { id: 'general', label: '常规设置', group: 'base', icon: UI_GEAR },
  { id: 'theme', label: '个性化外观', group: 'base', icon: UI_PALETTE },
  { id: 'persona', label: '人格设定', group: 'base', icon: UI_USER },
  // 伴侣与感知
  { id: 'models', label: '模型管理', group: 'companion', icon: UI_PACKAGE },
  { id: 'emotionLink', label: '情绪动作联动', group: 'companion', icon: UI_SMILEY },
  { id: 'audio', label: '语音与合成', group: 'companion', icon: UI_MIC },
  { id: 'memory', label: '记忆管理', group: 'companion', icon: UI_DATABASE },
  // 引擎与扩展
  { id: 'ai', label: 'AI 引擎管理', group: 'engine', icon: UI_CPU },
  { id: 'media', label: '媒体生成', group: 'engine', icon: UI_IMAGE },
  { id: 'skills', label: 'Skill 管理', group: 'engine', icon: UI_LIGHTNING },
  { id: 'mcp', label: 'MCP 节点', group: 'engine', icon: UI_PLUG },
  { id: 'plugins', label: '插件管理', group: 'engine', icon: UI_GRID },
  // 连接与系统
  { id: 'im', label: 'IM 接入', group: 'connect', icon: UI_CHAT },
  { id: 'a2a', label: 'A2A 服务', group: 'connect', icon: UI_GLOBE },
  { id: 'about', label: '关于夜璃', group: 'connect', icon: UI_INFO },
]

/** 侧栏渲染用：按组分桶（组内顺序沿用 settingsTabs） */
export const settingsTabGroups = settingsGroups.map((g) => ({
  ...g,
  tabs: settingsTabs.filter((t) => t.group === g.id),
}))
