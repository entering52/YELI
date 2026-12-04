import defaultPrompt from './default.txt?raw'
import legacyPrompt from './legacy-default.txt?raw'

export const DEFAULT_PERSONA_PROMPT = defaultPrompt.trim()

export function resolvePersonaPrompt(prompt?: string | null): string {
  const normalized = prompt?.replace(/\r\n/g, '\n').trim()
  const builtInVersions = legacyPrompt.replace(/\r\n/g, '\n').split('\n---\n')
  return !normalized || builtInVersions.some(version => normalized === version.trim())
    ? DEFAULT_PERSONA_PROMPT
    : prompt!
}
