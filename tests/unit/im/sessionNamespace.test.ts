import { describe, it, expect } from 'vitest'
import { sessionNamespace } from '@/core/im/sessionNamespace'

describe('sessionNamespace', () => {
  it('formats qq namespace', () => {
    expect(sessionNamespace('qq', 'openid_123')).toBe('im-qq-openid_123')
  })

  it('formats wechat namespace', () => {
    expect(sessionNamespace('wechat', 'wx_session_abc')).toBe('im-wechat-wx_session_abc')
  })
})
