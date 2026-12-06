import defaultPrompt from './default.txt?raw'

export const DEFAULT_PERSONA_PROMPT = defaultPrompt.trim()

/** 空白（未设置）回落到内置默认人设；非空一律原样采用。 */
export function resolvePersonaPrompt(prompt?: string | null): string {
  return prompt?.trim() ? prompt : DEFAULT_PERSONA_PROMPT
}
