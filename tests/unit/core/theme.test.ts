// L6/L7 - registry compatibility and semantic contrast contracts.
import { beforeEach, describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve as resolvePath } from 'node:path'
const css = readFileSync(resolvePath('src/styles/yeli-tokens.css'), 'utf8')
import { THEME_REGISTRY, applyTheme, getCurrentTheme, normalizeTheme } from '../../../src/core/theme'

const blocks = css.split(':root.light-theme {')
function tokens(block: string) {
  return Object.fromEntries([...block.matchAll(/--([\w-]+):\s*([^;]+);/g)].map(m => [m[1], m[2]]))
}
function resolve(map: Record<string, string>, key: string): string {
  const value = map[key]
  const alias = value?.match(/^var\(--([\w-]+)\)$/)
  return alias ? resolve(map, alias[1]) : value
}
function luminance(hex: string) {
  const [r, g, b] = hex.slice(1).match(/../g)!.map(v => {
    const c = parseInt(v, 16) / 255
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  })
  return r * 0.2126 + g * 0.7152 + b * 0.0722
}
function contrast(a: string, b: string) {
  const values = [luminance(a), luminance(b)].sort((x, y) => y - x)
  return (values[0] + 0.05) / (values[1] + 0.05)
}

describe('shared themes', () => {
  beforeEach(() => { document.documentElement.className = ''; delete document.documentElement.dataset.theme })
  it('registers exactly two themes and normalizes removed/malformed preferences', () => {
    expect(THEME_REGISTRY.map(t => t.id)).toEqual(['dark', 'light'])
    for (const saved of ['starglass', 'candleglass', '', 'unknown', null, undefined, {}]) {
      expect(normalizeTheme(saved)).toBe('dark')
    }
    expect(normalizeTheme('light')).toBe('light')
  })
  it('switches mutually exclusively while preserving unrelated root classes', () => {
    document.documentElement.className = 'unrelated theme-starglass theme-candleglass'
    applyTheme('light')
    expect(getCurrentTheme()).toBe('light')
    expect(document.documentElement.className).toBe('unrelated light-theme')
    applyTheme('starglass')
    expect(getCurrentTheme()).toBe('dark')
    expect(document.documentElement.className).toBe('unrelated')
    expect(document.documentElement.dataset.theme).toBe('dark')
  })
  for (const [name, map] of [['dark', tokens(blocks[0])], ['light', { ...tokens(blocks[0]), ...tokens(blocks[1]) }]] as const) {
    it(`${name} has neutral surfaces and readable text/accent pairs`, () => {
      for (const key of ['clr-primary', 'clr-background', 'clr-surface-container', 'clr-on-surface']) {
        expect(resolve(map, key)).toMatch(/^#([0-9a-f]{2})\1\1$/i)
      }
      expect(contrast(resolve(map, 'yeli-accent'), resolve(map, 'text-on-accent'))).toBeGreaterThanOrEqual(4.5)
      expect(contrast(resolve(map, 'clr-background'), resolve(map, 'text-secondary'))).toBeGreaterThanOrEqual(4.5)
      expect(resolve(map, 'status-danger')).not.toBe(resolve(map, 'status-success'))
      for (const key of ['red', 'green', 'yellow', 'blue', 'magenta', 'cyan']) {
        expect(contrast(resolve(map, 'terminal-background'), resolve(map, `terminal-${key}`))).toBeGreaterThanOrEqual(4.5)
      }
    })
  }
})
