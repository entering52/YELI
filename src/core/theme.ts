// L6/L7 - shared appearance registry; configuration remains owned by Rust.
export const THEME_REGISTRY = [
  { id: 'dark', name: '墨黑' },
  { id: 'light', name: '纯白' },
] as const

export type ThemeId = typeof THEME_REGISTRY[number]['id']

export function normalizeTheme(value: unknown): ThemeId {
  return value === 'light' ? 'light' : 'dark'
}

export function applyTheme(value: unknown): ThemeId {
  const theme = normalizeTheme(value)
  const root = document.documentElement
  root.classList.remove('theme-starglass', 'theme-candleglass')
  root.classList.toggle('light-theme', theme === 'light')
  if (root.dataset.theme !== theme) root.dataset.theme = theme
  return theme
}

export function getCurrentTheme(): ThemeId {
  return document.documentElement.classList.contains('light-theme') ? 'light' : 'dark'
}
