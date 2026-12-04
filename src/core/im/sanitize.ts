/**
 * Sanitize log messages to prevent credential leaks.
 * - Truncates long strings to 200 chars
 * - Redacts token/secret patterns in URLs and JSON
 */

const MAX_LENGTH = 200
const TOKEN_PATTERNS = [
  /(access_token)=[^&\s]+/gi,
  /(token)=[^&\s]+/gi,
  /(secret)=[^&\s]+/gi,
  /(bot_token)=[^&\s]+/gi,
  /(clientSecret)=[^&\s,"']+/gi,
  /("access_token"\s*:\s*)"[^"]+"/gi,
  /("bot_token"\s*:\s*)"[^"]+"/gi,
]

function truncate(s: string): string {
  if (s.length <= MAX_LENGTH) return s
  return s.slice(0, MAX_LENGTH) + '...[truncated]'
}

function redactTokens(s: string): string {
  let result = s
  for (const pattern of TOKEN_PATTERNS) {
    result = result.replace(pattern, (_fullMatch: string, key: string | undefined) => {
      if (key) return `${key}***`
      return '***REDACTED***'
    })
  }
  return result
}

export function sanitizeLog(input: unknown): string {
  if (input === undefined || input === null) return String(input)
  const str = typeof input === 'string' ? input : String(input)
  return truncate(redactTokens(str))
}
