// IM 类型层（阶段四 Commit 3 自 `src/core/im/types.ts` 迁出）。
//
// IM 运行时（渠道适配器 / router / 生命周期）已整体下沉 Rust（yeli-core/src/im/），
// 前端只剩设置页与配置读取，所以这里只保留跨 IPC 的线类型——全部直接用 ts-rs 生成物，
// 不再有手工镜像。
import type { ImConfig } from '@bindings/ImConfig'
import type { ImChannelStatus } from '@bindings/ImChannelStatus'
import type { QqChannelConfig } from '@bindings/QqChannelConfig'
import type { WeChatChannelConfig } from '@bindings/WeChatChannelConfig'

// 注：`ImChannelSecrets`（IM 密钥）不再有前端类型——阶段四审计起密钥只在 Rust 内流转，不跨 IPC。
export type { ImConfig, ImChannelStatus, QqChannelConfig, WeChatChannelConfig }

/** 渠道标识：开放字符串（新平台无需改此类型） */
export type IMChannelId = string

/** 与 Rust `ImChannelStatus`（camelCase 线格式）同形的别名，设置页展示五态 */
export type IMChannelStatus = ImChannelStatus
