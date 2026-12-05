import { describe, it, expect } from 'vitest'
import { ParameterRegistry, type ParamDef } from '@/core/ParameterRegistry'

function makeDef(overrides: Partial<ParamDef> = {}): ParamDef {
  return {
    key: 'test-key',
    label: 'Test',
    type: 'text',
    group: 'main',
    ...overrides,
  }
}

describe('ParameterRegistry', () => {
  it('starts empty', () => {
    const r = new ParameterRegistry()
    expect(r.getAll()).toHaveLength(0)
  })

  it('adds a param and retrieves it by key', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'name' }))
    expect(r.get('name')).toBeDefined()
    expect(r.get('name')!.key).toBe('name')
  })

  it('throws if non-text type has no defaultValue', () => {
    const r = new ParameterRegistry()
    expect(() => r.add(makeDef({ key: 'vol', type: 'range' }))).toThrow('defaultValue')
  })

  it('allows text type without defaultValue', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'name', type: 'text' }))
    expect(r.get('name')).toBeDefined()
  })

  it('getByGroup returns only matching group', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'a', group: 'g1' }))
    r.add(makeDef({ key: 'b', group: 'g1' }))
    r.add(makeDef({ key: 'c', group: 'g2' }))
    expect(r.getByGroup('g1')).toHaveLength(2)
    expect(r.getByGroup('g2')).toHaveLength(1)
  })

  it('getAll returns all defs', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'a' }))
    r.add(makeDef({ key: 'b' }))
    expect(r.getAll()).toHaveLength(2)
  })

  it('getVisible returns always=true defs unconditionally', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'secret', always: true }))
    expect(r.getVisible({})).toHaveLength(1)
  })

  it('getVisible evaluates dependsOn when present', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({
      key: 'advanced',
      dependsOn: data => data.mode === 'expert',
    }))
    expect(r.getVisible({ mode: 'simple' })).toHaveLength(0)
    expect(r.getVisible({ mode: 'expert' })).toHaveLength(1)
  })

  it('getVisible shows defs with data present by default', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'name' }))
    expect(r.getVisible({ name: 'yuki' })).toHaveLength(1)
    expect(r.getVisible({})).toHaveLength(0)
  })

  it('getMissing returns only truly missing defs', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'name' }))
    r.add(makeDef({ key: 'age', type: 'range', defaultValue: 25 }))
    r.add(makeDef({ key: 'bio', always: true }))
    const missing = r.getMissing({ name: 'yuki' })
    expect(missing.map(m => m.key)).toEqual(['age'])
  })

  it('getMissing skips id, name, engineType', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'id' }))
    r.add(makeDef({ key: 'name' }))
    r.add(makeDef({ key: 'engineType' }))
    expect(r.getMissing({})).toHaveLength(0)
  })

  it('chaining via return this', () => {
    const r = new ParameterRegistry()
    r.add(makeDef({ key: 'a' })).add(makeDef({ key: 'b' }))
    expect(r.getAll()).toHaveLength(2)
  })

  it('get returns undefined for unknown key', () => {
    const r = new ParameterRegistry()
    expect(r.get('nonexistent')).toBeUndefined()
  })
})
