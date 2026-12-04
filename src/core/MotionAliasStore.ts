import { configGet } from '@/api/config'
import { motionAliasSet } from '@/api/motion'

/** 动作重命名存储 — 通过 Rust ConfigManager 持久化到 yeli_rust.json */
export class MotionAliasStore {
  private modelId: string

  constructor(modelUrl: string) {
    const pathParts = modelUrl.split(/[/\\]/)
    this.modelId = pathParts.length > 1 ? pathParts[pathParts.length - 2] : 'default_model'
  }

  /** 获取该模型的所有重命名数据 */
  public async getAliases(): Promise<Record<string, string>> {
    const allAliases = (await configGet<Record<string, Record<string, string>>>('motion_aliases')) ?? {}
    return allAliases?.[this.modelId] ?? {}
  }

  /** 保存整个动作重命名清单 — P2-11: atomic Rust-side write, no read-modify-write race */
  public async saveAliases(aliases: Record<string, string>) {
    await motionAliasSet(this.modelId, aliases)
  }

  /** 获取单个动作的显示名（兜底返回原名） */
  public async getDisplayName(originalName: string): Promise<string> {
    const aliases = await this.getAliases()
    return aliases[originalName] || originalName
  }
}
