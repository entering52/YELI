// src/core/__tests__/errorPresentation.test.ts
// 要求②「在 UI 代码中提供用户友好的消息」的契约测试（第一百一十八批）。
//
// 起因：后端 `#[tauri::command]` 的错误类型是 `ErrorPayload`（**struct** ⇒ 过 IPC wire 是一个 JSON
// 对象 `{code, message, retryable}`），而 `src/api/rpc.ts` 对普通错误是 `throw err` 原样 rethrow。
// 于是归一化函数收到的是"普通对象"，不是 `Error` 实例：
//   · 走旧实现 ⇒ `JSON.stringify(payload)` ⇒ 用户看到裸 JSON；
//   · 而 77 处 `String(e)` / `${e}` 更糟 ⇒ `[object Object]`（后端辛苦做出的中文摘要在最后一被销毁）。
// 所以这里断的是**最终呈现给用户的那一行字**，不是"有没有捕获到错误"。

import { describe, it, expect } from 'vitest'
import { getErrorMessage } from '../errors'

describe('getErrorMessage：后端 ErrorPayload 必须呈现为人能读的一句话', () => {
  it('ErrorPayload 形状 ⇒ 取 message，全等（不许被子串满足）', () => {
    const payload = { code: 'CONFIG_ERROR', message: '配置存储不可用，已切换为默认值', retryable: false }
    expect(getErrorMessage(payload)).toBe('配置存储不可用，已切换为默认值')
  })

  it('呈现里不许出现裸 JSON 或 [object Object]', () => {
    const payload = { code: 'DB', message: '数据读写异常', retryable: false }
    const out = getErrorMessage(payload)
    expect(out).not.toContain('{')
    expect(out).not.toContain('[object')
    expect(out).not.toContain('retryable')
  })

  it('retryable 是真的时候，不能把"可重试"这件事丢掉', () => {
    const out = getErrorMessage({ code: 'NET', message: '网络请求失败', retryable: true })
    expect(out).toContain('网络请求失败')
    expect(out).toMatch(/重试/)
  })

  it('三条既有行为一位不许动（Error / 字符串 / 空值）', () => {
    expect(getErrorMessage(new Error('本地异常'))).toBe('本地异常')
    expect(getErrorMessage('字符串错误')).toBe('字符串错误')
    expect(getErrorMessage(null)).toBe('未知错误')
    expect(getErrorMessage(undefined)).toBe('未知错误')
  })

  it('没有 message 的普通对象：宁可给结构化文本，也不许是 [object Object]', () => {
    const out = getErrorMessage({ foo: 1, bar: 'x' })
    expect(out).not.toBe('[object Object]')
    expect(out.length).toBeGreaterThan(0)
  })

  it('message 不是字符串时不许把对象拼出来（防 `String(对象)` 从这条路复发）', () => {
    const out = getErrorMessage({ code: 'X', message: { nested: true } })
    expect(out).not.toContain('[object')
  })

  it('JSON.stringify 帮不上忙的输入（函数 / 循环引用）落到"未知错误"，而不是 undefined', () => {
    const circular: Record<string, unknown> = { name: 'loop' }
    circular.self = circular
    expect(getErrorMessage(() => 1)).toBe('未知错误')
    expect(getErrorMessage(circular)).toBe('未知错误')
    expect(typeof getErrorMessage(Symbol('s'))).toBe('string')
  })
})
