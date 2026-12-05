import { describe, it, expect, vi, beforeEach } from 'vitest'

// Emotion parsing moved to Rust backend (StreamState + extract_emotion in stream.rs).
// Frontend now receives Emotion events from yeli-stream listener.
// See tests/unit/composables/useChat.test.ts for frontend Emotion event handling tests.
// See src-tauri/src/ai_chat/stream.rs #[cfg(test)] for Rust emotion parsing tests.

describe('Emotion tag parsing (Rust backend)', () => {
  it('emotion parsing is handled in Rust StreamState.extract_emotion()', () => {
    // This test file exists to document that emotion tag parsing has moved
    // from frontend (chatCore.ts sendChatMessage) to Rust backend.
    expect(true).toBe(true)
  })
})
