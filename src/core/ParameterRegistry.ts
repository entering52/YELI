export type ParamType = 'text' | 'range' | 'select' | 'boolean'

export interface ParamDef {
  key: string
  label: string
  type: ParamType
  group: string
  description?: string
  /** text 输入框的占位符：只放「示例值 / 空值含义」这类短提示。说明性文字写 description（渲染在输入框下方），
   *  两处不得是同一句话——原先 placeholder 直接取 description，同一段话在框里、框下各出现一遍。 */
  placeholder?: string
  /** range 滑块右侧数值徽标的单位后缀（如倍速的 'x'）。缺省不带单位；
   *  不再按 step 推断——旧逻辑把所有整数步长的滑块都显示成「2x」（音色编号、推理线程），数值并不是倍数。 */
  unit?: string
  defaultValue?: unknown
  cssClass?: string
  subgroup?: string
  options?: { label: string; value: string }[]
  min?: number
  max?: number
  step?: number

  always?: boolean
  dependsOn?: (data: Record<string, unknown>) => boolean
}

export class ParameterRegistry {
  private defs = new Map<string, ParamDef>()

  add(def: ParamDef): this {
    if (def.type !== 'text' && def.defaultValue === undefined) {
      throw new Error(`${def.key}: non-text type must provide defaultValue`)
    }
    this.defs.set(def.key, def)
    return this
  }

  get(key: string): ParamDef | undefined {
    return this.defs.get(key)
  }

  getByGroup(group: string): ParamDef[] {
    return Array.from(this.defs.values()).filter(d => d.group === group)
  }

  getAll(): ParamDef[] {
    return Array.from(this.defs.values())
  }

  getVisible(data: Record<string, unknown>): ParamDef[] {
    return Array.from(this.defs.values()).filter(def => {
      if (def.always) return true
      if (def.dependsOn) return def.dependsOn(data)
      return data[def.key] !== undefined
    })
  }

  getMissing(data: Record<string, unknown>): ParamDef[] {
    const skipKeys = new Set(['id', 'name', 'engineType'])
    return Array.from(this.defs.values()).filter(def => {
      if (skipKeys.has(def.key)) return false
      if (def.always) return false
      if (data[def.key] !== undefined) return false
      if (def.dependsOn && !def.dependsOn(data)) return false
      return true
    })
  }
}

export const registry = new ParameterRegistry()
