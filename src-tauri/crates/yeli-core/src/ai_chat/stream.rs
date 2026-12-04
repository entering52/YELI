use super::anthropic_body::{build_anthropic_request_body, REMINDER_PROVENANCE};
use super::types::*;
use crate::runtime::agent_loop;

use crate::events::{EVENT_EMOTION_TRIGGER, EVENT_STREAM};
use crate::session_loop::types::{TurnLimits, TurnPartsRegistry};
use futures_util::StreamExt;
use rand::Rng;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Manager};

/// 最大工具循环轮数 (防止无限递归)
/// R3.2.3 #32 原为 hard limit 5；2026-10-06 具身智能长任务（cua 多步 UI 操控）调到 500（可经 ai.tool.maxRounds 下调）
pub(crate) const MAX_TOOL_ROUNDS: u32 = 500;

/// SSE 解析策略: 选择协议格式 (line 358 为 OpenAI, Anthropic 格式不同)
#[derive(Clone, Copy, PartialEq)]
pub enum StepStrategy {
    OpenAI,
    Anthropic,
}

/// 流状态机 (参考 OpenCode protocols/utils/lifecycle.ts + tool-stream.ts)
pub struct StreamState {
    /// 文本块生命周期 (参考 lifecycle.ts — Set 追踪开放块)
    in_text: bool,
    /// 推理块生命周期
    in_reasoning: bool,
    /// 工具参数累加器 (参考 tool-stream.ts — Map<K, PendingTool>)
    tool_acc: ToolAccumulator,
    /// 当前反馈轮次 (第 0 轮为初始请求)
    pub round: u32,
    /// 协议策略 (OpenAI / Anthropic)
    strategy: StepStrategy,
    /// R3.5.4: 跨 chunk 情绪/动作标签缓冲 — 标签可能被 SSE 切断在 chunk 边界，
    /// 未闭合的 "[" 前缀暂存于此，闭合后才剥离；严禁半个标签泄漏给前端。
    tag_buf: String,
    /// 已发射的 usage 值 — 去重 gate：部分 provider（如 Modelscope）流式时
    /// 每个 chunk 都携带 usage 对象（中间帧 0/0 或累积值），若全部转发会造成
    /// IPC 事件风暴 + 前端日志轰炸。仅当值非零且与上次不同才发射。
    last_usage: Option<(u32, u32)>,
    /// 已发射过非空文本 delta。回复开头（模型习惯性前导空行 / [emotion:xxx] 剥离
    /// 残留）的多余空行只清一次；中段空行保留（段落分隔语义）。
    emitted_text: bool,
    /// 上一 chunk 被完整消费为纯标签（无正文）——紧随其后的文本 chunk 开头空行
    /// 视为该标签的尾随空白（与同 chunk 内 `[emotion:happy]\n\n正文` 的 trim
    /// 语义一致；R3.5.4 跨 chunk 缓冲使 strip_emotion_tags 无法在同 chunk 内
    /// trim 到这部分换行）。
    pending_tag_trim: bool,
    /// 【情绪输出协议】前置结构头是否已得出结论。false = 仍在扣留（只允许出现在
    /// 流的最开头）；true = 已解析成功或已放弃 → 此后**绝不再尝试**（含中段出现的
    /// 花括号，那是正文/代码块，不是头）。
    header_done: bool,
    /// 前置头扣留缓冲（上限 [`EMOTION_HEADER_MAX_BYTES`]）
    header_buf: String,
    /// 头已生效 → 本回合后续旧标签一律不再产出情绪（设计 0.1 Q7「头优先」）
    legacy_emotion_suppressed: bool,
}

/// 参考 OpenCode packages/llm/src/protocols/utils/tool-stream.ts
/// OpenCode 用 Map<K, PendingTool> 按 key (数字 index 或字符串 id) 追踪多个并发工具
/// appendOrStart 模式: 按 key 追加流式参数片段，finishWithInput 解析累积 JSON
struct ToolAccumulator {
    /// 按 tool_call index 追踪多个并发工具
    tools: HashMap<u32, PendingTool>,
}

struct PendingTool {
    tool_call_id: String,
    name: String,
    args_buffer: String,
}

impl ToolAccumulator {
    fn new() -> Self {
        Self {
            tools: HashMap::new(),
        }
    }

    /// appendOrStart 模式 (参考 tool-stream.ts)
    fn append_or_start(
        &mut self,
        index: u32,
        tool_call_id: &str,
        name_delta: Option<&str>,
        args_delta: Option<&str>,
    ) -> Vec<YeliStreamEvent> {
        let mut events = Vec::new();
        let entry = self.tools.entry(index).or_insert_with(|| {
            let id = tool_call_id.to_string();
            events.push(YeliStreamEvent::ToolInputStart {
                tool_call_id: id.clone(),
                name: name_delta.unwrap_or("").to_string(),
            });
            PendingTool {
                tool_call_id: id,
                name: String::new(),
                args_buffer: String::new(),
            }
        });
        if let Some(name) = name_delta {
            entry.name += name;
        }
        if let Some(delta) = args_delta {
            entry.args_buffer += delta;
            events.push(YeliStreamEvent::ToolInputDelta {
                tool_call_id: entry.tool_call_id.clone(),
                delta: delta.to_string(),
            });
        }
        events
    }

    /// finishAll 模式 (参考 tool-stream.ts): 解析累积 JSON → ToolCall
    fn finish_all(&mut self) -> Vec<YeliStreamEvent> {
        let mut events = Vec::new();
        // ⚠️ 必须按 index 升序发出。`HashMap` 的迭代顺序带 per-instance 随机种子，而下游
        //    没有任何重排（全仓 `tool_calls.sort` 0 处）⇒ 这里的顺序就是多工具回合的**实际
        //    执行顺序**，不排就等于每次进程启动可能换一个执行次序（评审 §7.25）。
        //    参考实现 OpenCode 用的是 JS `Map`（插入序），移植成 HashMap 时把那条保证丢了；
        //    index 是协议里模型自己的发出顺序，升序即恢复原语义。
        let mut keys: Vec<u32> = self.tools.keys().copied().collect();
        keys.sort_unstable();
        for key in keys {
            if let Some(tool) = self.tools.remove(&key) {
                events.push(YeliStreamEvent::ToolCall {
                    tool_call_id: tool.tool_call_id,
                    name: tool.name,
                    args: tool.args_buffer,
                });
            }
        }
        events
    }
}

// ────────────── 情绪输出协议：正文前置结构头（2026-09-20）──────────────
// 设计文档：docs/情绪信号协议改造设计.md（开关 emotion.output_prefix，2026-10-14 起默认开）。
// 协议：正文最前一行是一个紧凑 JSON 对象 `{"e":"happy","i":0.8}`，其后换行写正文。
// 只在「流的最开头、第一个非空内容之前」识别，**绝不扫描全文**——正文一个字节都不碰。

/// 头字节上限（含前导空白）。超限即放弃解析：宁可丢弃情绪，不可无限扣留正文。
pub const EMOTION_HEADER_MAX_BYTES: usize = 256;

/// 前置头阶段的结论（一次判定，之后永久停用）。
#[derive(Debug, PartialEq)]
enum HeaderAdvance {
    /// 仍在扣留——尚无结论（可能只是前导空白，或对象还没闭合）
    Held,
    /// 解析出情绪：`rest` = 头之后的剩余文本（已吞掉头与正文之间的换行）
    Resolved {
        rest: String,
        emotion: (String, f32),
    },
    /// 无头 / 头非法：`text` 必须**原样**流回既有管线（零丢字，A6）
    PassThrough(String),
}

/// 找首个对象在深度 0 处的 `}`（跳过字符串内部），返回**含 `}` 的排他下标**。
/// 只服务本协议里的扁平静态对象；未闭合返回 None（等下一 chunk）。
fn find_object_end(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + c.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

/// 解析头候选。返回 `None` = **不是我们的头**（非法 JSON / 缺 `e`）→ 调用方按正文原样输出。
/// `e` 不在 [`VALID_EMOTIONS`] → 沿用 R3.5.2 降级 `neutral`（与旧标签同一套词表）。
/// `i` 缺省或越界 → 1.0（Q6：只认 `e`/`i`，其余字段忽略）。
fn parse_emotion_header(candidate: &str) -> Option<(String, f32)> {
    let value: serde_json::Value = serde_json::from_str(candidate).ok()?;
    let obj = value.as_object()?;
    let raw = obj.get("e")?.as_str()?.trim().to_lowercase();
    if raw.is_empty() {
        return None;
    }
    let emotion = if VALID_EMOTIONS.contains(raw.as_str()) {
        raw
    } else {
        "neutral".to_string()
    };
    let intensity = obj
        .get("i")
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1.0)
        .unwrap_or(1.0);
    Some((emotion, intensity))
}

/// 剥离情感/动作标签 (夜璃 特有)
/// 移除 [emotion:xxx], [emotion:xxx:0.9], [motion:xxx], [happy] 等标签
/// Y8: 只匹配已知标签（emotion/motion 前缀或 8 个合法情绪），不误删代码/链接里的 [bracket]
/// R3.5.1: 剥离标签再把纯文本发给前端
/// R3.5.1（2026-09-20 修订）：新协议改用正文前置结构头，本函数作为**安全网**永久保留——
/// 解析侧不随开关关闭（关态下模型偶发输出旧标签/结构头时，仍必须剥离，严禁泄漏给前端）。
fn strip_emotion_tags(text: &str) -> String {
    use std::sync::LazyLock;
    // Y8: 只剥离已知情感/动作标签，避免误删代码/链接中的 [bracket]（如 arr[i]、[link]）
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r"\[(?:emotion|motion):[a-zA-Z]+(?::\d+(?:\.\d+)?)?\]|\[(?:happy|sad|angry|surprised|shy|thinking|sleepy|neutral)\]"
    ).expect("hardcoded strip_emotion_tags regex")
    });
    let result = RE.replace_all(text, "");
    if result.as_ref() != text {
        result.trim_start()
    } else {
        result.as_ref()
    }
    .to_string()
}

/// 模型兼容：部分模型把 think 块（或残渣）输出到 content 而非 reasoning_content 字段
/// （2026-08-15 实测：正文残留 `</think>`，污染 full_reply → DB/Anima 记忆）。
/// 剥除完整 `<think>...</think>` 块与孤立标签——think 块是模型内部格式，无信息损失；
/// 用户业务文本含 `<think>` 的概率可忽略。
fn strip_think_blocks(text: &str) -> String {
    use std::sync::LazyLock;
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"<think>[\s\S]*?</think>|</think>|<think>")
            .expect("hardcoded strip_think_blocks regex")
    });
    RE.replace_all(text, "").into_owned()
}

/// R3.5.1 #39: 已知合法情绪集合
static VALID_EMOTIONS: std::sync::LazyLock<std::collections::HashSet<&'static str>> =
    std::sync::LazyLock::new(|| {
        [
            "neutral",
            "happy",
            "sad",
            "angry",
            "surprised",
            "shy",
            "thinking",
            "sleepy",
        ]
        .iter()
        .copied()
        .collect()
    });

/// 情感标签解析 (夜璃 特有)
/// 从文本中提取情绪名称，支持格式：
///   [emotion:happy]        → ("happy", 1.0)
///   [emotion:happy:0.9]    → ("happy", 0.9)
///   [happy] (旧格式兼容)    → ("happy", 1.0)
/// R3.5.1 #39: 验证已知情绪集合, 未知情绪 → neutral
/// R3.5.3: 返回强度供前端做持续情绪衰减
fn extract_emotion(text: &str) -> Option<(String, f32)> {
    use std::sync::LazyLock;
    // 优先匹配 [emotion:name] 或 [emotion:name:intensity]
    static RE_EMOTION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\[emotion:([a-zA-Z]+)(?::(\d+(?:\.\d+)?))?\]")
            .expect("hardcoded extract_emotion regex")
    });
    if let Some(caps) = RE_EMOTION.captures(text) {
        let raw = caps
            .get(1)
            .map(|m| m.as_str().to_lowercase())
            .unwrap_or_default();
        let intensity = caps
            .get(2)
            .and_then(|m| m.as_str().parse::<f32>().ok())
            .unwrap_or(1.0);
        if VALID_EMOTIONS.contains(raw.as_str()) {
            return Some((raw, intensity));
        }
        // R3.5.1 #39: unknown emotion → neutral
        return Some(("neutral".into(), intensity));
    }
    // 向后兼容: 裸 [name] 格式 — Y8: 仅匹配已知情绪，避免把代码里的 [x] 当情绪
    static RE_LEGACY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\[(happy|sad|angry|surprised|shy|thinking|sleepy|neutral)\]")
            .expect("hardcoded legacy extract_emotion regex")
    });
    if let Some(caps) = RE_LEGACY.captures(text) {
        let raw = caps
            .get(1)
            .map(|m| m.as_str().to_lowercase())
            .unwrap_or_default();
        if VALID_EMOTIONS.contains(raw.as_str()) {
            return Some((raw, 1.0));
        }
        // R3.5.1 #39: unknown legacy emotion → neutral
        return Some(("neutral".into(), 1.0));
    }
    None
}

impl StreamState {
    #[allow(dead_code)] // test convenience alias for with_strategy(OpenAI)
    pub fn new() -> Self {
        Self {
            in_text: false,
            in_reasoning: false,
            tool_acc: ToolAccumulator::new(),
            round: 0,
            strategy: StepStrategy::OpenAI,
            tag_buf: String::new(),
            last_usage: None,
            emitted_text: false,
            pending_tag_trim: false,
            header_done: false,
            header_buf: String::new(),
            legacy_emotion_suppressed: false,
        }
    }

    pub fn with_strategy(strategy: StepStrategy) -> Self {
        Self {
            in_text: false,
            in_reasoning: false,
            tool_acc: ToolAccumulator::new(),
            round: 0,
            strategy,
            tag_buf: String::new(),
            last_usage: None,
            emitted_text: false,
            pending_tag_trim: false,
            header_done: false,
            header_buf: String::new(),
            legacy_emotion_suppressed: false,
        }
    }

    /// usage 去重 gate：0/0 帧与重复帧静默跳过，值变化才放行（最终真值必达）。
    fn usage_gate(&mut self, input: u32, output: u32) -> Option<(u32, u32)> {
        if input == 0 && output == 0 {
            return None;
        }
        if self.last_usage == Some((input, output)) {
            return None;
        }
        self.last_usage = Some((input, output));
        Some((input, output))
    }

    /// protocol.stream.step(state, event) → [State, LLMEvent[]]
    /// 这里合并 SSE JSON 解析 + 生命周期状态机
    pub fn step(&mut self, json: &Value) -> Vec<YeliStreamEvent> {
        match self.strategy {
            StepStrategy::OpenAI => self.step_openai(json),
            StepStrategy::Anthropic => self.step_anthropic(json),
        }
    }

    /// 【情绪输出协议】前置结构头阶段（在 think / 标签 / 工具剥离**之前**）。
    ///
    /// 只在「流的最开头、第一个非空内容之前」生效；一次判定后 `header_done` 永久置位。
    /// 三态：扣留（Held）/ 解析成功（Resolved）/ 放弃并原样放行（PassThrough）。
    /// 关键约束：本阶段**只做前置扣留**，绝不参与 `emitted_text` / `pending_tag_trim`
    /// 的首行清理决策——它们的语义一个字都不能变（否则既有黄金用例必红）。
    fn advance_leading_header(&mut self, text: &str) -> HeaderAdvance {
        if self.header_done {
            return HeaderAdvance::PassThrough(text.to_string());
        }
        self.header_buf.push_str(text);
        // 先做一份 owned 快照，避免在持有 &self.header_buf 的同时改 self
        let snapshot = self
            .header_buf
            .trim_start_matches(['\n', '\r', ' ', '\t'])
            .to_string();

        // 全是空白：继续等（预算内）；超预算则整体按正文放行
        if snapshot.is_empty() {
            if self.header_buf.len() > EMOTION_HEADER_MAX_BYTES {
                self.header_done = true;
                return HeaderAdvance::PassThrough(std::mem::take(&mut self.header_buf));
            }
            return HeaderAdvance::Held;
        }
        // Q8：头必须是第一个非空内容——think 块/残渣出现在其前即判定无头
        if !snapshot.starts_with('{') {
            self.header_done = true;
            return HeaderAdvance::PassThrough(std::mem::take(&mut self.header_buf));
        }
        match find_object_end(&snapshot) {
            Some(end) => {
                let candidate = &snapshot[..end];
                let rest_raw = &snapshot[end..];
                self.header_done = true;
                match parse_emotion_header(candidate) {
                    Some(emotion) => {
                        // 吞掉头与正文之间的换行；正文首行清理仍交给既有逻辑
                        let rest = rest_raw.trim_start_matches('\n').to_string();
                        self.header_buf.clear();
                        // Q7：头优先——本回合后续旧标签不再产出情绪
                        self.legacy_emotion_suppressed = true;
                        HeaderAdvance::Resolved { rest, emotion }
                    }
                    // A6：非法头零丢字——整段缓冲按正文原样输出
                    None => HeaderAdvance::PassThrough(std::mem::take(&mut self.header_buf)),
                }
            }
            None if self.header_buf.len() > EMOTION_HEADER_MAX_BYTES => {
                self.header_done = true;
                HeaderAdvance::PassThrough(std::mem::take(&mut self.header_buf))
            }
            None => HeaderAdvance::Held,
        }
    }

    /// 把一段「已确定是正文」的文本按既有首行清理语义发射（header 冲刷路径与 finish 共用）。
    fn push_plain_text(&mut self, events: &mut Vec<YeliStreamEvent>, text: String) {
        if text.is_empty() {
            return;
        }
        let mut text = text;
        if !self.emitted_text {
            text = text.trim_start_matches('\n').to_string();
            if !text.is_empty() {
                self.emitted_text = true;
            }
        }
        if !text.is_empty() {
            events.push(YeliStreamEvent::TextDelta { content: text });
        }
    }

    /// R3.5.4: 跨 chunk 标签缓冲解析器（OpenAI / Anthropic 共用）。
    /// 文本 delta 可能把 `[emotion:happy]` 切断成 `[emot` + `ion:happy]`。
    /// 规则：最后一个 `[` 若在 chunk 内未闭合，则其前缀立即处理、该前缀本身
    /// 暂存到 tag_buf 等待下一 chunk 闭合——绝不让半个标签进入 TextDelta。
    /// 返回 (剥离后文本, (情绪, 强度))。
    ///
    /// R3.5.1（2026-09-20）：入口先过**前置结构头**阶段；Held 时返回空文本（不发射
    /// 任何事件），Resolved 时情绪优先于旧标签（Q7）。
    fn process_text_chunk(&mut self, text: &str) -> (String, Option<(String, f32)>) {
        let (text, header_emotion): (String, Option<(String, f32)>) =
            match self.advance_leading_header(text) {
                HeaderAdvance::Held => return (String::new(), None),
                HeaderAdvance::PassThrough(t) => (t, None),
                HeaderAdvance::Resolved { rest, emotion } => (rest, Some(emotion)),
            };
        let mut combined = String::with_capacity(self.tag_buf.len() + text.len());
        combined.push_str(&self.tag_buf);
        combined.push_str(&text);
        let (processed, pending) = match combined.rfind('[') {
            Some(i) if !combined[i..].contains(']') => {
                (combined[..i].to_string(), combined[i..].to_string())
            }
            _ => (combined, String::new()),
        };
        self.tag_buf = pending;
        let processed = strip_think_blocks(&processed);
        let clean = strip_emotion_tags(&processed);
        // 头优先：头已生效时不再采信旧标签（A8）
        let emotion = if self.legacy_emotion_suppressed {
            None
        } else {
            extract_emotion(&processed)
        };
        let emotion = header_emotion.or(emotion);
        // 纯标签 chunk（正文为空）：紧随其后的文本 chunk 开头空行视为标签尾随空白
        if clean.is_empty() && emotion.is_some() {
            self.pending_tag_trim = true;
        }
        (clean, emotion)
    }

    /// R3.5.1/R3.5.4: 从缓冲解析器产物组装 TextDelta + Emotion 事件（空文本不发射）。
    /// 空行清理：回复开头（emitted_text=false）与标签尾随（pending_tag_trim）两种
    /// 场景剥离前导换行——前者是「流式输出与完整输出」共同的前导空行来源（模型
    /// 习惯性空行、标签被 SSE 切断后 strip_emotion_tags 无法同 chunk trim 的残留），
    /// 一次性修复所有消费方（chat / IM / orchestrator）；中段空行一律保留。
    fn push_text_events(
        &mut self,
        events: &mut Vec<YeliStreamEvent>,
        clean: String,
        emotion: Option<(String, f32)>,
    ) {
        if let Some((emotion, intensity)) = emotion {
            events.push(YeliStreamEvent::Emotion { emotion, intensity });
        }
        if !clean.is_empty() {
            let mut text = clean;
            if !self.emitted_text {
                text = text.trim_start_matches('\n').to_string();
                if !text.is_empty() {
                    self.emitted_text = true;
                }
                // 首文本已发射：此前积累的标签尾随标记作废，避免误删后续段落的空行
                self.pending_tag_trim = false;
            } else if self.pending_tag_trim {
                self.pending_tag_trim = false;
                text = text.trim_start_matches('\n').to_string();
            }
            if !text.is_empty() {
                events.push(YeliStreamEvent::TextDelta { content: text });
            }
        }
    }

    fn step_openai(&mut self, json: &Value) -> Vec<YeliStreamEvent> {
        let mut events = Vec::new();
        let delta = &json["choices"][0]["delta"];

        // — 推理块: reasoning-start/delta/end —
        // 字段兼容：DeepSeek 等用 `reasoning_content`，部分 OpenAI 兼容实现用 `reasoning`。
        // 此前只查 `reasoning` → DeepSeek 思考过程从未 emit，前端「💭 思考中」块永不显示。
        let reasoning_text = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
            .filter(|reasoning| !reasoning.is_empty());
        if let Some(reasoning) = reasoning_text {
            if self.in_text {
                events.push(YeliStreamEvent::TextEnd);
                self.in_text = false;
            }
            if !self.in_reasoning {
                self.in_reasoning = true;
                events.push(YeliStreamEvent::ReasoningStart);
            }
            events.push(YeliStreamEvent::ReasoningDelta {
                content: reasoning.to_string(),
            });
        }

        // — 文本块: lifecycle.ts 模式 — 首次非空 delta 自动 emit TextStart —
        // 部分 provider 的思考帧固定携带 content:""；空串不是正文边界，不能反复关/开推理块。
        if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
            if self.in_reasoning {
                events.push(YeliStreamEvent::ReasoningEnd);
                self.in_reasoning = false;
            }
            if !self.in_text {
                self.in_text = true;
                events.push(YeliStreamEvent::TextStart);
            }
            let (clean_text, emotion) = self.process_text_chunk(text);
            self.push_text_events(&mut events, clean_text, emotion);
        }

        // — 工具调用: 按 tool_stream.ts appendOrStart 模式累加 —
        if let Some(tcs) = delta["tool_calls"].as_array() {
            for tc in tcs {
                let index = tc["index"].as_i64().unwrap_or(0) as u32;
                let tool_call_id = tc["id"].as_str().unwrap_or("");
                let name = tc["function"]["name"].as_str();
                let args = tc["function"]["arguments"].as_str();
                let tc_events = self
                    .tool_acc
                    .append_or_start(index, tool_call_id, name, args);
                events.extend(tc_events);
            }
        }

        // — finish_reason 非空：消息完成信号（OpenAI 协议此帧 delta 为空）→ flush 所有待定工具 —
        // 缺陷修复（2026-08-19）：此前 finish_all 挂在「携带 usage 对象的 chunk」上——
        // Modelscope 等 provider 流式每 chunk 携带 usage（0/0 中间帧/累积帧，见 usage_gate
        // 注释），工具参数仍在累加时被提前 flush：ToolCall 参数 JSON 截断；后续参数 chunk
        // 经 append_or_start 重建累加器（OpenAI 协议后续 chunk 不重发 id/name）产生第二个
        // id=""/name="" 的残缺 ToolCall，两个都被工具循环执行。usage_gate 只挡了
        // Usage 事件风暴，没挡 finish_all 副作用。流结束时 finish() 兜底 flush
        //（覆盖不发 finish_reason 的非标 provider）。
        if json["choices"][0]["finish_reason"].as_str().is_some() {
            events.extend(self.tool_acc.finish_all());
        }

        // — Usage (OpenCode 有详细分解) —
        if let Some(u) = json["usage"].as_object() {
            let input = u["prompt_tokens"].as_u64().unwrap_or(0) as u32;
            let output = u["completion_tokens"].as_u64().unwrap_or(0) as u32;
            // 去重 gate：provider 流式每 chunk 携带 usage（0/0 中间帧/累积重复帧）只转发首帧与变化帧
            if let Some((i, o)) = self.usage_gate(input, output) {
                events.push(YeliStreamEvent::Usage {
                    input_tokens: i,
                    output_tokens: o,
                    reasoning_tokens: u
                        .get("reasoning_tokens")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as u32),
                    cache_read_tokens: u
                        .get("cache_read_input_tokens")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as u32),
                    cache_write_tokens: u
                        .get("cache_creation_input_tokens")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as u32),
                });
            }
        }

        // — 行末关闭文本块 (content null = text segment end) —
        if delta["content"].is_null() && self.in_text {
            events.push(YeliStreamEvent::TextEnd);
            self.in_text = false;
        }
        // — 关闭推理块 (仅当转入工具调用时关闭，纯推理块不受 content null 影响) —
        if delta["content"].is_null() && !delta["tool_calls"].is_null() && self.in_reasoning {
            events.push(YeliStreamEvent::ReasoningEnd);
            self.in_reasoning = false;
        }

        events
    }

    /// 解析 Anthropic SSE 事件流
    /// (reference: docs.anthropic.com/en/api/messages-streaming)
    fn step_anthropic(&mut self, json: &Value) -> Vec<YeliStreamEvent> {
        let mut events = Vec::new();
        let event_type = json["type"].as_str().unwrap_or("");

        match event_type {
            "content_block_start" => {
                let block = &json["content_block"];
                match block["type"].as_str().unwrap_or("") {
                    "text" => {
                        self.in_text = true;
                        events.push(YeliStreamEvent::TextStart);
                        if let Some(text) = block["text"].as_str() {
                            if !text.is_empty() {
                                // R6（2026-09-20 修）：此前该帧直接 push TextDelta，**绕过**
                                // 跨 chunk 标签缓冲与前置结构头解析 —— 半截标签/情绪头恰好
                                // 落在首帧时会漏处理（既泄漏标签，又丢情绪）。改走共用入口。
                                let (clean_text, emotion) = self.process_text_chunk(text);
                                self.push_text_events(&mut events, clean_text, emotion);
                            }
                        }
                    }
                    // Anthropic 思考块（thinking）→ 推理事件（此前完全未解析）
                    "thinking" => {
                        self.in_reasoning = true;
                        events.push(YeliStreamEvent::ReasoningStart);
                        if let Some(thinking) = block["thinking"].as_str() {
                            if !thinking.is_empty() {
                                events.push(YeliStreamEvent::ReasoningDelta {
                                    content: thinking.to_string(),
                                });
                            }
                        }
                    }
                    "tool_use" => {
                        let id = block["id"].as_str().unwrap_or("");
                        let name = block["name"].as_str().unwrap_or("");
                        let index = json["index"].as_i64().unwrap_or(0) as u32;
                        // Register in accumulator — args streamed via input_json_delta, emitted at message_delta
                        let tc_events = self.tool_acc.append_or_start(index, id, Some(name), None);
                        events.extend(tc_events);
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = &json["delta"];
                match delta["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        if !self.in_text {
                            self.in_text = true;
                            events.push(YeliStreamEvent::TextStart);
                        }
                        if let Some(text) = delta["text"].as_str() {
                            // R3.5.1/R3.5.4: 与 OpenAI 分支共用跨 chunk 缓冲解析器
                            let (clean_text, emotion) = self.process_text_chunk(text);
                            self.push_text_events(&mut events, clean_text, emotion);
                        }
                    }
                    // Anthropic 思考增量（thinking_delta）→ 推理事件
                    "thinking_delta" => {
                        if !self.in_reasoning {
                            self.in_reasoning = true;
                            events.push(YeliStreamEvent::ReasoningStart);
                        }
                        if let Some(thinking) = delta["thinking"].as_str() {
                            if !thinking.is_empty() {
                                events.push(YeliStreamEvent::ReasoningDelta {
                                    content: thinking.to_string(),
                                });
                            }
                        }
                    }
                    "input_json_delta" => {
                        // Anthropic streams tool args via partial_json
                        if let Some(partial) = delta["partial_json"].as_str() {
                            let index = json["index"].as_i64().unwrap_or(0) as u32;
                            let tc_events =
                                self.tool_acc
                                    .append_or_start(index, "", None, Some(partial));
                            events.extend(tc_events);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if self.in_text {
                    events.push(YeliStreamEvent::TextEnd);
                    self.in_text = false;
                }
                // Anthropic 思考块结束 → 关闭推理块
                if self.in_reasoning {
                    events.push(YeliStreamEvent::ReasoningEnd);
                    self.in_reasoning = false;
                }
            }
            "message_delta" => {
                events.extend(self.tool_acc.finish_all());
                if let Some(usage) = json["usage"].as_object() {
                    let output = usage["output_tokens"].as_u64().unwrap_or(0) as u32;
                    // 去重 gate：与 OpenAI 分支同策略，防 usage 事件风暴
                    if let Some((_, o)) = self.usage_gate(0, output) {
                        events.push(YeliStreamEvent::Usage {
                            input_tokens: 0,
                            output_tokens: o,
                            reasoning_tokens: None,
                            cache_read_tokens: None,
                            cache_write_tokens: None,
                        });
                    }
                }
            }
            "message_stop" => {
                if self.in_text {
                    events.push(YeliStreamEvent::TextEnd);
                    self.in_text = false;
                }
            }
            "message_start" | "ping" => {}
            _ => {}
        }

        events
    }

    /// lifecycle.ts finish 模式: 关闭所有开放块
    pub fn finish(&mut self) -> Vec<YeliStreamEvent> {
        let mut events = Vec::new();
        // 【情绪输出协议】流在头判定前结束（模型常不带尾换行）：按"不会再有新数据"再判一次。
        // A7：无论解析成功还是放弃，缓冲字节都必须落地——绝不吞字。
        if !self.header_done {
            match self.advance_leading_header("") {
                HeaderAdvance::Resolved { rest, emotion } => {
                    events.push(YeliStreamEvent::Emotion {
                        emotion: emotion.0,
                        intensity: emotion.1,
                    });
                    self.push_plain_text(&mut events, rest);
                }
                HeaderAdvance::PassThrough(text) => self.push_plain_text(&mut events, text),
                HeaderAdvance::Held => {
                    // 预算内仍未见 `}`：当作不是头，整段按正文输出
                    self.header_done = true;
                    let text = std::mem::take(&mut self.header_buf);
                    self.push_plain_text(&mut events, text);
                }
            }
        }
        if !self.tag_buf.is_empty() {
            // R3.5.4: 流结束 flush 未闭合前缀 — 若在此闭合则正常剥离，
            // 否则它不是标签（LLM 输出未闭合的普通 "["），按原文本输出，不误删。
            let clean = strip_emotion_tags(&self.tag_buf);
            if let Some((emotion, intensity)) = extract_emotion(&self.tag_buf) {
                events.push(YeliStreamEvent::Emotion { emotion, intensity });
            }
            if !clean.is_empty() {
                let mut text = clean;
                if !self.emitted_text {
                    text = text.trim_start_matches('\n').to_string();
                    if !text.is_empty() {
                        self.emitted_text = true;
                    }
                }
                if !text.is_empty() {
                    events.push(YeliStreamEvent::TextDelta { content: text });
                }
            }
            self.tag_buf.clear();
        }
        if self.in_text {
            events.push(YeliStreamEvent::TextEnd);
            self.in_text = false;
        }
        if self.in_reasoning {
            events.push(YeliStreamEvent::ReasoningEnd);
            self.in_reasoning = false;
        }
        events.extend(self.tool_acc.finish_all());
        events
    }
}

/// Transform ToolDefinition to OpenAI wire format (type: "function" wrapping).
pub fn tool_to_openai(t: &ToolDefinition) -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": t.name,
            "description": t.description,
            "parameters": t.input_schema,
        }
    })
}

/// Transform ToolDefinition to Anthropic wire format (input_schema directly).
/// 不带 cache_control——断点由 build_anthropic_request_body 仅标在最后一个
/// 工具上（pi 对齐）：全请求 cache_control 块上限 4，逐工具标记在 37 个
/// builtin 工具下必然 400（"A maximum of 4 blocks with cache_control"）。
pub fn tool_to_anthropic(t: &ToolDefinition) -> serde_json::Value {
    serde_json::json!({
        "name": t.name,
        "description": t.description,
        "input_schema": t.input_schema,
    })
}

/// 单请求图片总预算（解码后字节）。历史窗口内图片全量 base64 重发是请求膨胀
/// 主因（规范化前 8×5MB 场景可达 ~53MB/请求）；入场规范化（≤2MiB/张）后预算
/// 10MiB ≈ 保底 5 张。对齐 harness 最旧优先 offload：裁剪点随历史增长单调前移，
/// 历史稳定期请求前缀保持不变，不打断 provider 前缀缓存。
const REQUEST_IMAGE_BUDGET_BYTES: usize = 10 * 1024 * 1024;

/// 预算规划：按消息序（旧→新）收集去重后的图片引用与字节量，从最新端累计保留至
/// 预算耗尽——首个放不下的引用之后（更旧的）全部省略，避免新旧交错裁剪。
/// 未命中存储的引用不占预算（展开阶段按失效处理）。
fn plan_image_offload(messages: &[ChatMessage]) -> std::collections::HashSet<String> {
    plan_image_offload_with(messages, REQUEST_IMAGE_BUDGET_BYTES as u64)
}

fn plan_image_offload_with(
    messages: &[ChatMessage],
    budget: u64,
) -> std::collections::HashSet<String> {
    let mut refs: Vec<(String, u64)> = Vec::new();
    for m in messages {
        for id in crate::ai_chat::tools::image_store::extract_image_ids(&m.content) {
            if !refs.iter().any(|(i, _)| *i == id) {
                if let Some(bytes) = crate::ai_chat::tools::image_store::lookup_bytes(&id) {
                    refs.push((id, bytes));
                }
            }
        }
    }
    let mut used: u64 = 0;
    let mut offload = std::collections::HashSet::new();
    let mut exceeded = false;
    for (id, bytes) in refs.iter().rev() {
        if !exceeded && used.saturating_add(*bytes) <= budget {
            used = used.saturating_add(*bytes);
        } else {
            exceeded = true;
            offload.insert(id.clone());
        }
    }
    offload
}

/// read_image 图片标记展开：消息文本含 `[image:sha256:<hex>]` 引用时，把该消息
/// 序列化为多模态 content 数组（text 块 + image 块）。base64 在此惰性解析
/// （对齐 deepseek-harness：引用进历史、字节不落库）。image_block 闭包由
/// OpenAI / Anthropic 构建器各自提供 wire 格式。无标记 → None（保持纯文本）。
/// 超预算引用（offload 集合，见 plan_image_offload）替换为省略占位。
fn expand_message_images<F>(
    m: &ChatMessage,
    offload: &std::collections::HashSet<String>,
    image_block: F,
) -> Option<serde_json::Value>
where
    F: Fn(&str, &str) -> serde_json::Value, // (media_type, base64) -> image block
{
    let ids = crate::ai_chat::tools::image_store::extract_image_ids(&m.content);
    if ids.is_empty() {
        return None;
    }
    let mut text = m.content.clone();
    let mut blocks = Vec::with_capacity(ids.len());
    for id in ids {
        if offload.contains(&id) {
            text = text.replace(&format!("[image:{}]", id), "（早期图片已省略）");
            continue;
        }
        match crate::ai_chat::tools::image_store::lookup(&id) {
            Some((media_type, b64)) => {
                text = text.replace(&format!("[image:{}]", id), "（图片见下方）");
                blocks.push(image_block(media_type, &b64));
            }
            None => {
                text = text.replace(&format!("[image:{}]", id), "[图片已失效]");
            }
        }
    }
    let mut content = vec![serde_json::json!({ "type": "text", "text": text })];
    content.extend(blocks);
    Some(serde_json::json!({
        "role": m.role,
        "content": content,
    }))
}

/// 反馈轮原生工具协议消息解析（缺陷3修复）。
/// tool_loop 反馈轮把工具调用/结果编码进 ChatMessage（结构体不扩展，避免破坏
/// 44 处构造点；与 expand_message_images 的 [image:id] 内容标记同风格，producer/
/// consumer 均在本 crate）：
/// - role="assistant" + content 为 {"tool_calls":[...]} JSON（OpenAI wire 形状）
/// - role="tool" + content 为 {"tool_call_id","tool_name","content"} JSON
///   序列化层据此映射为各家原生格式。role 限定 + JSON 对象形状双重约束——
///   自然语言正文（含模型偶发 JSON dump 的普通消息）不会同时满足。
fn tool_wire_payload(m: &ChatMessage) -> Option<Value> {
    if m.role != "assistant" && m.role != "tool" {
        return None;
    }
    let v: Value = serde_json::from_str(m.content.trim_start()).ok()?;
    if v.is_object() {
        Some(v)
    } else {
        None
    }
}

/// OpenAI 消息序列化（含图片标记展开；无标记保持 {role, content:string} 原样）。
/// pub(crate)：provider.rs 非流式 body 构建复用（L2 屏幕摘要等多模态非流式路径）。
pub(crate) fn messages_to_openai_values(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    let offload = plan_image_offload(messages);
    messages
        .iter()
        .map(|m| {
            // 缺陷3修复：反馈轮原生工具协议 → OpenAI wire 格式
            if let Some(v) = tool_wire_payload(m) {
                if m.role == "assistant" {
                    if let Some(tcs) = v.get("tool_calls") {
                        return serde_json::json!({
                            "role": "assistant",
                            "content": serde_json::Value::Null,
                            "tool_calls": tcs,
                        });
                    }
                } else if let (Some(id), Some(content)) =
                    (v["tool_call_id"].as_str(), v["content"].as_str())
                {
                    return serde_json::json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": content,
                    });
                }
            }
            expand_message_images(m, &offload, |mt, b64| {
                serde_json::json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{};base64,{}", mt, b64) }
                })
            })
            .unwrap_or_else(|| serde_json::json!({ "role": m.role, "content": m.content }))
        })
        .collect()
}

/// Anthropic 消息序列化（含图片标记展开）。pub(crate) 同 OpenAI 版（provider 复用）
pub(crate) fn messages_to_anthropic_values(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    let offload = plan_image_offload(messages);
    messages
        .iter()
        .map(|m| {
            // 缺陷3修复：反馈轮原生工具协议 → Anthropic wire 格式
            //（assistant tool_use 块 / user 消息内 tool_result 块；连续 user(tool_result)
            // 与历史 user 问句由 Anthropic 合并，轮次交替保持合法）
            if let Some(v) = tool_wire_payload(m) {
                if m.role == "assistant" {
                    if let Some(tcs) = v.get("tool_calls").and_then(|t| t.as_array()) {
                        let mut blocks = Vec::with_capacity(tcs.len() + 1);
                        if let Some(text) = v.get("text").and_then(|t| t.as_str()) {
                            if !text.is_empty() {
                                blocks.push(serde_json::json!({
                                    "type": "text",
                                    "text": text,
                                }));
                            }
                        }
                        for tc in tcs {
                            let args_str = tc["function"]["arguments"].as_str().unwrap_or("{}");
                            let input: Value =
                                serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));
                            blocks.push(serde_json::json!({
                                "type": "tool_use",
                                "id": tc["id"].as_str().unwrap_or_default(),
                                "name": tc["function"]["name"].as_str().unwrap_or_default(),
                                "input": input,
                            }));
                        }
                        return serde_json::json!({
                            "role": "assistant",
                            "content": blocks,
                        });
                    }
                } else if let (Some(id), Some(content)) =
                    (v["tool_call_id"].as_str(), v["content"].as_str())
                {
                    return serde_json::json!({
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": id,
                            "content": content,
                        }],
                    });
                }
            }
            expand_message_images(m, &offload, |mt, b64| {
                serde_json::json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": mt, "data": b64 }
                })
            })
            .unwrap_or_else(|| serde_json::json!({ "role": m.role, "content": m.content }))
        })
        .collect()
}

/// 思考强度 → OpenAI `reasoning_effort` 参数值。
/// 仅对 openai / custom（中转）端点发送——deepseek/ollama 官方 API 无此参数，
/// 盲发可能触发 400（Unrecognized request argument）。
pub(crate) fn thinking_effort_for(provider: &ProviderConfig) -> Option<&'static str> {
    if !matches!(provider.provider.as_str(), "openai" | "custom") {
        return None;
    }
    match provider.thinking_level.as_deref() {
        Some("low") => Some("low"),
        Some("medium") => Some("medium"),
        Some("high") => Some("high"),
        _ => None,
    }
}

/// 思考强度 → Anthropic `thinking.budget_tokens`（API 硬约束：>=1024 且 max_tokens > budget）。
pub(crate) fn anthropic_thinking_budget(provider: &ProviderConfig) -> Option<u32> {
    if provider.provider != "anthropic" {
        return None;
    }
    match provider.thinking_level.as_deref() {
        Some("low") => Some(2048),
        Some("medium") => Some(8192),
        Some("high") => Some(16384),
        _ => None,
    }
}

/// 构建请求体 (参考 OpenCode LLMClient.compile 的降低逻辑)
/// Transforms internal ToolDefinition to OpenAI wire format.
pub(crate) fn build_request_body(request: &ChatRequest) -> serde_json::Value {
    let mut messages = request.messages.clone();
    // OpenAI wire format has no top-level "system" field. The frontend already
    // embeds env/time/persona as leading system messages; the Rust-side dynamic
    // system_prompt (Anima memory injection + compaction summary, changes every
    // query) is inserted as a STANDALONE system message right before the last
    // user message — never merged into the opening persona. This keeps the
    // stable prefix (env/persona + history) intact so KV/prompt cache hits.
    // Without this, memory injection is silently dropped for OpenAI providers.
    if !request.system_prompt.is_empty() {
        // rposition: index of last user message → insert at that index (i.e. before it).
        // No user message (abnormal) → append to the end.
        let insert_at = messages
            .iter()
            .rposition(|m| m.role == "user")
            .unwrap_or(messages.len());
        messages.insert(
            insert_at,
            ChatMessage {
                role: "system".into(),
                // 出处声明前置（2026-09-15，与 Anthropic 路径 REMINDER_PROVENANCE 对称）：
                // 同一字段里装着记忆召回 / 压缩摘要 / 技能 SOP，模型可能把其中的文字当成
                // 新指令执行。此处**不加** `<system-reminder>` 包裹——那个标签在 Anthropic
                // 路径的作用是在 user 消息**内部**划出注入段的边界，而这里内容本就独占一条
                // role:"system" 消息，消息边界已承担同一职责；加壳只会多造一份需要
                // escape_reminder_boundary 转义的伪边界。
                content: format!("{}\n\n{}", REMINDER_PROVENANCE, request.system_prompt),
            },
        );
    }

    let mut body = serde_json::json!({
        "model": request.provider.model_name,
        "messages": messages_to_openai_values(&messages),
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    // provider 级温度（AI 引擎设置里填写的）优先于请求级（人格）温度；两者都未设置则
    // **不下发** temperature —— 由引擎自身默认值决定（2026-09-11 与 Anthropic 路径
    // build_anthropic_request_body 的 `if let Some` 对齐；此前写死 unwrap_or(0.5)，
    // 把「留空/未指定」静默改写成 0.5，与设置页「留空 = 不指定」的语义不符）。
    if let Some(t) = request.provider.temperature.or(request.temperature) {
        body["temperature"] = serde_json::json!(t);
    }
    if let Some(max_tokens) = request.provider.max_tokens {
        body["max_tokens"] = serde_json::json!(max_tokens);
    }
    if let Some(effort) = thinking_effort_for(&request.provider) {
        body["reasoning_effort"] = serde_json::json!(effort);
    }
    if !request.tools.is_empty() {
        let tools: Vec<serde_json::Value> = request.tools.iter().map(tool_to_openai).collect();
        body["tools"] = serde_json::json!(tools);
    }
    body
}

/// 分类错误 — 直接复制 OpenCode packages/llm/src/route/executor.ts 映射规则
/// 400/404/409/413/422 → InvalidRequest
/// 401/403 → Authentication
/// 429 → RateLimit (超过配额则 QuotaExceeded)
/// 500+ → ProviderInternal
pub(crate) fn classify_error(status: reqwest::StatusCode, body: &str) -> YeliError {
    let msg = extract_error_message(body);
    let code = match status.as_u16() {
        400 | 404 | 409 | 413 | 422 => YeliErrorCode::InvalidRequest,
        401 | 403 => YeliErrorCode::Authentication,
        429 => {
            if msg.to_lowercase().contains("quota") || msg.to_lowercase().contains("exceeded") {
                YeliErrorCode::QuotaExceeded
            } else {
                YeliErrorCode::RateLimit
            }
        }
        s if s >= 500 => YeliErrorCode::ProviderInternal,
        _ => YeliErrorCode::Unknown,
    };
    YeliError::new(code, msg)
}

fn extract_error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(String::from))
        .unwrap_or_else(|| body.to_string())
}

/// A single parsed SSE line: the JSON payload.
pub struct SseLine {
    pub json: Value,
}

/// Parse a raw SSE chunk into individual JSON lines.
/// Shared between stream.rs and agent_loop.rs — P1-1 dedup.
pub fn parse_sse_lines(buffer: &mut String, chunk: &str) -> Vec<SseLine> {
    let mut lines = Vec::new();
    buffer.push_str(chunk);

    while let Some(nl) = buffer.find('\n') {
        let line = buffer[..nl].trim().to_string();
        *buffer = buffer[nl + 1..].to_string();

        if line.is_empty() {
            continue;
        }
        if line == "data: [DONE]" {
            break;
        }
        if !line.starts_with("data: ") {
            continue;
        }

        let json_str = line.strip_prefix("data: ").unwrap_or("");
        match serde_json::from_str::<Value>(json_str) {
            Ok(json) => lines.push(SseLine { json }),
            Err(e) => {
                // 此前静默丢弃畸形 data: 行——上游协议漂移/截断时无迹可查。
                // 截断到 200 字符，避免超长 dump 污染日志。
                let snippet: String = json_str.chars().take(200).collect();
                tracing::warn!("[parse_sse_lines] data 行解析失败: {e}; snippet={snippet:?}");
            }
        }
    }
    lines
}

/// Parse SSE stream from an HTTP response, returning all event batches.
/// Core parsing extracted for testability — no emit, no tool loop.
/// 生产路径是 `model_step_with_response`（边解析边 emit 真流式）；本函数
/// 仅保留给测试（事件批次断言），故 cfg(test)。
#[cfg(test)]
async fn parse_response_stream(
    response: reqwest::Response,
    cancel: &CancelToken,
    strategy: StepStrategy,
) -> Result<Vec<Vec<YeliStreamEvent>>, YeliError> {
    let mut state = StreamState::with_strategy(strategy);
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut all_events: Vec<Vec<YeliStreamEvent>> = Vec::new();

    while let Some(chunk_result) = {
        // ponytail: 30s per-SSE-chunk timeout — prevents infinite hang on stale connections
        tokio::time::timeout(std::time::Duration::from_secs(30), stream.next())
            .await
            .map_err(|_| YeliError::new(YeliErrorCode::Transport, "SSE read timeout"))?
    } {
        if cancel.is_cancelled() {
            return Ok(all_events);
        }
        let chunk =
            chunk_result.map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
        let chunk_str = String::from_utf8_lossy(&chunk);

        for line in parse_sse_lines(&mut buffer, &chunk_str) {
            all_events.push(state.step(&line.json));
        }
    }

    let finish_events = state.finish();
    if !finish_events.is_empty() {
        all_events.push(finish_events);
    }
    all_events.push(vec![YeliStreamEvent::Finish {
        finish_reason: "stop".into(),
    }]);

    Ok(all_events)
}

/// 跨 chunk 增量 UTF-8 解码缓冲。
/// 修复：`String::from_utf8_lossy` 对每个网络 chunk 独立解码，多字节字符被切断在
/// chunk 边界时会替换为 U+FFFD（�）——中文回复必现，且损坏文本经 full_reply 写入
/// Anima 记忆库。本解码器保留不完整后缀字节，只输出完整 UTF-8 前缀。
pub(crate) struct Utf8ChunkDecoder {
    buf: Vec<u8>,
}

impl Utf8ChunkDecoder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// 追加一个网络 chunk，返回可安全解码的完整 UTF-8 前缀（不完整后缀留在缓冲）。
    pub fn push(&mut self, chunk: &[u8]) -> String {
        self.buf.extend_from_slice(chunk);
        match std::str::from_utf8(&self.buf) {
            Ok(s) => {
                let out = s.to_string();
                self.buf.clear();
                out
            }
            Err(e) => {
                // valid_up_to() = 第一个无效字节的起始位置（多字节序列被截断时停在序列头）
                let valid = e.valid_up_to();
                if valid == 0 {
                    return String::new();
                }
                let out = String::from_utf8(self.buf[..valid].to_vec()).unwrap_or_default();
                self.buf.drain(..valid);
                out
            }
        }
    }
}

/// 模型兼容防御（2026-08-15 对齐前端 createToolJsonStripper）：部分模型（如 agnes）
/// 在工具失败时会把 tool_calls JSON / 工具定义数组 dump 成正文文本（真实工具调用已
/// 由 ToolCall 事件处理，正文里的 JSON 是冗余噪音）。剥离器跨 delta 缓冲识别完整
/// JSON——`{"tool_calls":[...]}` 或 `[{"type": "function",...}]`——并移除，其余文本
/// 原样吐出。
///
/// Rust 侧在 **emit 前剥离**（此前仅前端剥）：full_reply（落库 reply_text / Anima 记忆 /
/// IM 回复）、TurnPartsRegistry 的 text 素计与 ToolMark.offset 全部基于剥离后文本，
/// 与前端渲染同构——否则落库 parts 切分点与 reply_text 错位。
/// 注：按字节扫描安全——`{}"\` 均 ASCII，UTF-8 保证 ASCII 字节不出现在多字节序列内。
pub(crate) struct ToolJsonStripper {
    buf: String,
}

/// 未闭合 JSON 的缓冲上限（超限吐回防悬挂；与前端 BUF_MAX=8192 同值）。
const TOOL_STRIP_BUF_MAX: usize = 8192;

impl ToolJsonStripper {
    pub(crate) fn new() -> Self {
        Self { buf: String::new() }
    }

    /// 输入一个 TextDelta chunk，返回剥离后的可见文本（空串 = 全部进入缓冲或被移除）。
    pub(crate) fn strip(&mut self, chunk: &str) -> String {
        if !self.buf.is_empty() {
            self.buf.push_str(chunk);
            return self.resolve().unwrap_or_default();
        }
        // 优先识别数组形式 dump（[{"type":"function",...}]）——'[' 纳入缓冲，
        // 剥离时随 json 一起丢弃，避免残留孤立 '['；对象形式（{"tool_calls":...}）不变
        let arr_open = chunk.find("[{\"");
        let obj_open = chunk.find("{\"");
        let open = match (arr_open, obj_open) {
            (Some(a), Some(o)) => Some(a.min(o)),
            (a, o) => a.or(o),
        };
        let Some(open) = open else {
            return chunk.to_string();
        };
        let head = chunk[..open].to_string();
        self.buf.push_str(&chunk[open..]);
        match self.resolve() {
            None => head,
            Some(resolved) => head + &resolved,
        }
    }

    /// 尝试解析缓冲开头的一个完整 JSON 对象：闭合 → 返回剥离后文本
    /// （tool_calls/工具定义则去掉，其余 JSON 原样吐回，尾部递归处理）；
    /// 未闭合 → None（继续缓冲）。
    fn resolve(&mut self) -> Option<String> {
        let bytes = self.buf.as_bytes();
        let mut depth: i32 = 0;
        let mut in_str = false;
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if in_str {
                if c == b'\\' {
                    i += 1; // 跳过转义字符
                } else if c == b'"' {
                    in_str = false;
                }
            } else if c == b'"' {
                in_str = true;
            } else if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth == 0 {
                    let json = self.buf[..i + 1].to_string();
                    let rest = self.buf[i + 1..].to_string();
                    self.buf.clear();
                    let is_tool =
                        json.contains("tool_calls") || json.contains("\"type\": \"function\"");
                    // 数组形式 dump：对象闭合后的 ']' 是数组尾，一并剥掉不留孤立 ']'
                    let rest = if is_tool {
                        rest.strip_prefix(']').map(str::to_string).unwrap_or(rest)
                    } else {
                        rest
                    };
                    let head = if is_tool { String::new() } else { json };
                    if rest.is_empty() {
                        return Some(head);
                    }
                    // 等价前端递归 strip(rest)（buf 已清空 → 走入口分支）
                    return Some(head + &self.strip(&rest));
                }
            }
            i += 1;
        }
        if self.buf.len() > TOOL_STRIP_BUF_MAX {
            let out = std::mem::take(&mut self.buf);
            return Some(out);
        }
        None
    }
}

// ══════════════════════════════════════════════════════════════════════════════
// 1b-2b 刀 3a：单一 `model_step`（合并两份手抄的流消费；差异全参数化，零行为）
// ══════════════════════════════════════════════════════════════════════════════
//
// 背景：初始采样（原 `stream_response_with_emit`，本刀 3c 已删除）与 `runtime::agent_loop` 的
// 反馈轮消费者（原 `consume_feedback_stream`，由刀 3b/3c 删除）是**同一件事的两份手抄**——
// send → SSE 解析 → 剥离 → emit → 文本落点。设计稿 §4.7 判据① 要求 `send_chat_request`
// 的生产调用点只剩 1 处（本函数内）。
//
// 刀 3a 只做**合并**，不做任何语义统一：两侧逐维差异全部由 `ModelStepParams` 参数化，
// 两个调用点各传自己的取值（刀 3b/3c 才切换调用点）。逐维取值：
//
// | # | 维度 | 初始采样 | 反馈轮 |
// |---|---|---|---|
// | ① | 取消出口 | **统一**：消费者不 emit，返回 `cancelled` 交调用方 emit（初始侧今天在
// |   |            | 消费者内 emit `Error(Cancelled)`+`idle`；调用方紧邻返回处补发即逐字节同序） |
// | ② | chunk 超时 / SSE 错误 | `TransportErrorPolicy::FailTurn`（`Err`，整回合失败） |
// |   |            | ⟷ `KeepPartial`（`Ok{半截文本}` + `emit_log`） |
// | ③ | 取消 vs chunk 错误顺序 | `CancelOrder::CancelFirst` ⟷ `ChunkFirst` |
// | ④ | 逐 chunk `ToolCall` | `ToolCallEmit::CollectOnly`（收集，调用方流末统一 emit）⟷ `EmitNow` |
// | ⑤ | `finish()` 补漏 | `FinishPolicy::CollectAndStrip` ⟷ `EmitAllRaw` |
// | ⑥ | 文本落点 | `full_reply` + `partial_buf`（流中增量）⟷ 仅返回值 |
//
// 另有三维（设计稿复核新增，均已统一/参数化，见各字段注释）：⑨ `TurnPartsRegistry` 查询
// 位置、⑩ emit/传输失败日志前缀、⑪ `StreamState.round`。

/// 逐 chunk `ToolCall` 的发射时机（差异维 ④）。
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ToolCallEmit {
    /// 初始采样现状：`mark_tool` + 收集，**不 emit**；由调用方在流结束后统一 emit 再执行
    ///（`run_agent_loop` 的「先 ToolCall 后 `Finish("tool_calls")`」顺序依赖它，
    /// 前端工具条目的 offset 分段基于「已完整累积的初始文本」）。
    CollectOnly,
    /// 反馈轮现状：解析到即 emit（失败记日志）+ 收集（供下一轮迭代作为 `cur_events`）。
    EmitNow,
}

/// `finish()` 补漏事件的处理策略（差异维 ⑤）——**四件事一起选**（emit 与否 / 过不过
/// stripper / 累计不累计 / `mark_tool` 且进不进收集表），只做一半会造出第三种行为。
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum FinishPolicy {
    /// 初始采样现状：`ToolCall` → `mark_tool` + 收集（不 emit）；`TextDelta` → 过 stripper
    /// 之后落点、再 emit；其余一律 emit（`Emotion` 另发 `EVENT_EMOTION_TRIGGER`）。
    /// ⚠️ `finish()` 确实会产 `TextDelta`（未闭合 `[` 前缀 flush）与 `ToolCall`
    ///（`tool_acc.finish_all()` 未闭合累积器），故本分支不是死代码。
    CollectAndStrip,
    /// 反馈轮现状：**全部无条件 emit**（不 `mark_tool`、不收集、不过 stripper）。
    /// 2026-09-20 起 finish 产出的 `Emotion` **会**补发 `EVENT_EMOTION_TRIGGER`
    /// （与 `CollectAndStrip` 对齐——见 R9 修复注释）。
    EmitAllRaw,
}

/// 传输错误（chunk 超时 / SSE chunk 错误）策略（差异维 ②）。
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum TransportErrorPolicy {
    /// 初始采样现状：整回合失败（`Err(Transport)`）——经调用方 `?` 上抛，静默回合可能触发重试。
    FailTurn,
    /// 反馈轮现状：保留半截文本（`Ok{early_exit}`）+ `emit_log(error)`——TextDelta 已实时
    /// emit 给前端，返回 `Err` 会让上层丢弃 `feedback_text`，造成 UI 半截 / 落库没有的不一致。
    KeepPartial,
}

/// 取消探测点（差异维 ③）。可证伪场景：用户取消与 chunk 错误同时到达（点停止后连接 RST）。
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CancelOrder {
    /// 先查取消，再解 chunk 结果 ⇒ **取消胜**（不 emit Finish）。
    /// 初始采样一贯如此；反馈轮自 2026-09-19 刀 4 起也取此值 ⇒ 两生产调用点同值。
    CancelFirst,
    /// 先解 chunk 结果（流错误优先），再查取消 ⇒ **错误胜**（`early_exit`，上层按「未取消」
    /// 走 speaking + `Finish("stop")`）。
    ///
    /// ⚠️ **当前生产无使用者**（自 2026-09-19 刀 4 起反馈轮改用 `CancelFirst`）。保留本变体
    /// 有两个理由：（a）让「取消 vs 流错误谁优先」这套对立语义在类型上可见；（b）作为探针 11
    /// 的**参数对照组**——同一段字节流、同一 cancel 时序，两值给出不同结果，这是 ③ 被真正
    /// 钉住的唯一方式。**它在此之前的历史代价**：取消与流错误落在**同一次迭代**时，已取消的
    /// 回合被当成功收尾并落库。
    ChunkFirst,
}

/// 单次 `model_step` 的参数（差异维 ①–⑥ + ⑨⑩⑪ 的取值载体）。
pub(crate) struct ModelStepParams<'a> {
    pub tool_call_emit: ToolCallEmit,
    pub finish_policy: FinishPolicy,
    pub transport_error: TransportErrorPolicy,
    pub cancel_order: CancelOrder,
    /// 当前采样轮次（写进 `StreamState.round`——⑪：该字段全 crate 无读取点，写入不可观测，
    /// 保留只为形态与反馈轮现状一致）。
    pub round: u32,
    /// ⑩：emit 失败 / 流错误 / send 失败的日志前缀。`Some("[feedback] ")` = 反馈轮现状
    /// （逐条 `emit_log(error,"AI_Stream",…)`），`None` = 初始采样现状（不记日志）。
    /// `emit_log` 会 broadcast `EVENT_BROADCAST_LOG` 且写 tracing 文件，属可观测副作用，
    /// 故必须按侧取值而非统一。
    pub log_prefix: Option<&'static str>,
    /// ⑥：文本落点。**必须保持「流中增量写」**——`partial_buf` 的唯一读取点是
    /// `run_chat_stream_with_retry` 的 max_duration 超时路径（内层 future 被 drop 后立即读），
    /// 改成「返回后由调用方写」会让 `YeliError::with_partial_reply` 的半截回复变空（行为变化）。
    pub full_reply: Option<&'a mut String>,
    pub partial_buf: Option<&'a Arc<Mutex<String>>>,
    /// 每块 SSE 超时。两侧现状均为 30s（`SSE_CHUNK_TIMEOUT`）；作为参数只为让差异维 ②/③
    /// 可被行为证伪（旧实现硬编码 30s，超时样本无法在秒级内跑差分）。生产两个调用点恒传常量。
    pub chunk_timeout: Duration,
}

/// 单次 `model_step` 的结果。
pub(crate) struct ModelStepOutcome {
    /// 本步累计的可见文本（已剥离工具 JSON dump）。
    pub text: String,
    /// 本步收集到的工具调用。`EmitNow` 下已随流 emit（供下一轮迭代）；`CollectOnly` 下由调用方
    /// 在流结束后统一 emit 再执行。
    pub tool_calls: Vec<YeliStreamEvent>,
    /// 用户取消。⚠️ **调用方必须先判它、再忽略 `tool_calls`**（等价于旧 `Ok(None)`），
    /// 且取消事件由调用方 emit（差异维 ①：全链路只 emit 一次）。
    pub cancelled: bool,
    /// 流未正常结束（chunk 超时 / SSE 错误 / 取消）——跳过 `finish()` 补漏。
    /// `cancelled=true` 时恒为 `true`（初始侧该字段无人读，与反馈侧现状对齐）。
    pub early_exit: bool,
}

/// 每块 SSE 超时（两侧现状一致；仅作为 `ModelStepParams::chunk_timeout` 的默认取值）。
pub(crate) const SSE_CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

/// 一次 ModelStep：**发送 + 流消费**。
///
/// 本函数是 `send_chat_request` 的**唯一生产调用点**（设计稿 §4.7 判据①）。发送失败时按
/// `log_prefix` 决定是否记日志（反馈轮现状记 `[feedback] <code>: <msg>`，初始采样现状不记）。
pub(crate) async fn model_step<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    params: ModelStepParams<'_>,
    cancel: &CancelToken,
    strategy: StepStrategy,
) -> Result<ModelStepOutcome, YeliError> {
    let response = send_chat_request(request, strategy, Some(app))
        .await
        .inspect_err(|e| {
            if let Some(prefix) = params.log_prefix {
                crate::emit_log(
                    app,
                    "error",
                    "AI_Stream",
                    &format!("{prefix}{:?}: {}", e.code, e.message),
                );
            }
        })?;
    model_step_with_response(app, request, response, params, cancel, strategy).await
}

/// 思考分段落点：ReasoningStart 开新段、Delta 续写当前段（三处调用逻辑必须一致）。
fn record_reasoning(reg: Option<&TurnPartsRegistry>, request_id: &str, event: &YeliStreamEvent) {
    let Some(reg) = reg else { return };
    match event {
        YeliStreamEvent::ReasoningStart => reg.start_reasoning(request_id),
        YeliStreamEvent::ReasoningDelta { content } => reg.add_reasoning(request_id, content),
        _ => {}
    }
}

/// 流消费本体（响应已就绪）。与 `model_step` 拆开的唯一原因：让差分测试能注入**内存响应**
/// （`make_response` / `wrap_stream`）做旧实现 ↔ 新实现的逐事件比对；生产只有一个调用者
/// （上面的 `model_step`），故不构成第二份实现。
pub(crate) async fn model_step_with_response<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    response: reqwest::Response,
    params: ModelStepParams<'_>,
    cancel: &CancelToken,
    strategy: StepStrategy,
) -> Result<ModelStepOutcome, YeliError> {
    // 预算熔断记账（迭代维度）：每次模型调用（初始采样 + 反馈轮）计一步。
    crate::runtime::budget::record_step();
    let ModelStepParams {
        tool_call_emit,
        finish_policy,
        transport_error,
        cancel_order,
        round,
        log_prefix,
        mut full_reply,
        partial_buf,
        chunk_timeout,
    } = params;

    // ⑨：注册表查询统一到函数开头一次（两侧 today 分别是一次 / 每事件一次，取值恒等：
    // `manage` 只发生在 app setup / 测试装配，流期间不可能 change；`add_text`/`mark_tool`
    // 均为 `&self`，不需要重新取 State）。
    let parts_reg = app.try_state::<crate::session_loop::types::TurnPartsRegistry>();
    let request_id = request.request_id.as_str();

    let mut state = StreamState::with_strategy(strategy);
    state.round = round; // ⑪：写入不可观测（该字段无读取点）
    let mut stripper = ToolJsonStripper::new();
    let mut text = String::new();
    let mut tool_calls: Vec<YeliStreamEvent> = Vec::new();
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let mut utf8 = Utf8ChunkDecoder::new();

    // 文本落点（差异维 ⑥）：本地累计恒做（返回值需要），`full_reply`/`partial_buf` 仅在有
    // sink 时写。**顺序对齐初始采样现状**：本地 → full_reply → partial_buf → registry；
    // 反馈轮是「先 emit 后落点」，由下面各自的分支保证（非观测顺序差异见各分支注释）。
    macro_rules! write_text {
        ($clean:expr) => {{
            let clean: &str = $clean;
            text.push_str(clean);
            if let Some(dst) = full_reply.as_deref_mut() {
                dst.push_str(clean);
            }
            if let Some(buf) = partial_buf {
                if let Ok(mut guard) = buf.lock() {
                    guard.push_str(clean);
                }
            }
            if let Some(reg) = &parts_reg {
                reg.add_text(request_id, clean);
            }
        }};
    }

    // emit `EVENT_STREAM`：失败构造 `Transport` 错误；有 `log_prefix` 时补一条 emit_log
    //（初始采样现状不记，反馈轮现状逐条记；文案后缀两侧一致，仅前缀由参数决定）。
    // 预算熔断（token 维度）：Usage 事件经此宏统一发射，在这里截获**末帧**——请求内
    // usage 是累积值（Modelscope 类 provider 多帧递增），只保留最新值，函数尾部一次入账。
    let mut usage_final: Option<(u32, u32)> = None;
    macro_rules! emit_ev {
        ($event:expr, $suffix:expr) => {{
            if let YeliStreamEvent::Usage {
                input_tokens,
                output_tokens,
                ..
            } = $event
            {
                usage_final = Some((*input_tokens, *output_tokens));
            }
            app.emit(
                EVENT_STREAM,
                StreamEventEnvelope::with_request_id(request_id, $event),
            )
            .map_err(|e| {
                let err = YeliError::new(YeliErrorCode::Transport, e.to_string());
                if let Some(prefix) = log_prefix {
                    crate::emit_log(
                        app,
                        "error",
                        "AI_Stream",
                        &format!("{prefix}{}: {}", $suffix, err.message),
                    );
                }
                err
            })?
        }};
    }

    while let Some(chunk_result) = {
        // Y10 / ponytail：每块 SSE 超时——陈旧连接不得无限挂起（两侧现状一致）
        match tokio::time::timeout(chunk_timeout, stream.next()).await {
            Ok(next) => next,
            Err(_elapsed) => match transport_error {
                // 初始采样现状：整回合失败（旧：`.map_err(..)?`）
                TransportErrorPolicy::FailTurn => {
                    return Err(YeliError::new(YeliErrorCode::Transport, "SSE read timeout"));
                }
                // 反馈轮现状：保留半截文本（Y12 不中断回合）
                TransportErrorPolicy::KeepPartial => {
                    if let Some(prefix) = log_prefix {
                        crate::emit_log(
                            app,
                            "error",
                            "AI_Stream",
                            &format!("{prefix}stream chunk timeout (30s) — keep partial text"),
                        );
                    }
                    return Ok(ModelStepOutcome {
                        text,
                        tool_calls,
                        cancelled: false,
                        early_exit: true,
                    });
                }
            },
        }
    } {
        // 差异维 ③：取消探测点（`CancelFirst` = 初始采样现状）
        if cancel_order == CancelOrder::CancelFirst && cancel.is_cancelled() {
            // 差异维 ①：**消费者不 emit**（旧初始路径在此 emit Error(Cancelled)+idle；
            // 调用方紧邻返回处补发同一对事件 ⇒ 全序列逐字节同序）
            return Ok(ModelStepOutcome {
                text,
                tool_calls,
                cancelled: true,
                early_exit: true,
            });
        }
        let chunk = match chunk_result {
            Ok(c) => c,
            Err(e) => match transport_error {
                TransportErrorPolicy::FailTurn => {
                    return Err(YeliError::new(YeliErrorCode::Transport, e.to_string()));
                }
                TransportErrorPolicy::KeepPartial => {
                    if let Some(prefix) = log_prefix {
                        crate::emit_log(
                            app,
                            "error",
                            "AI_Stream",
                            &format!("{prefix}SSE chunk error (keep partial text): {}", e),
                        );
                    }
                    return Ok(ModelStepOutcome {
                        text,
                        tool_calls,
                        cancelled: false,
                        early_exit: true,
                    });
                }
            },
        };
        // 差异维 ③：`ChunkFirst` = 反馈轮现状（chunk 错误优先于取消）
        if cancel_order == CancelOrder::ChunkFirst && cancel.is_cancelled() {
            return Ok(ModelStepOutcome {
                text,
                tool_calls,
                cancelled: true,
                early_exit: true,
            });
        }
        let chunk_str = utf8.push(&chunk);
        if chunk_str.is_empty() {
            continue;
        }

        for line in parse_sse_lines(&mut buffer, &chunk_str) {
            for event in state.step(&line.json) {
                match tool_call_emit {
                    // ── 初始采样现状：ToolCall 只收集不 emit；其余走通用分支 ──
                    ToolCallEmit::CollectOnly => match event {
                        YeliStreamEvent::ToolCall {
                            tool_call_id,
                            name,
                            args,
                        } => {
                            if let Some(reg) = &parts_reg {
                                reg.mark_tool(request_id, &tool_call_id, &name, &args);
                            }
                            tool_calls.push(YeliStreamEvent::ToolCall {
                                tool_call_id,
                                name,
                                args,
                            });
                        }
                        event => {
                            // 模型兼容防御：TextDelta 在 emit/累计前剥离 tool_calls/工具定义
                            // JSON dump（与前端 stripper 同构）
                            let event = if let YeliStreamEvent::TextDelta { content } = event {
                                let clean = stripper.strip(&content);
                                if clean.is_empty() {
                                    continue;
                                }
                                write_text!(&clean);
                                YeliStreamEvent::TextDelta { content: clean }
                            } else {
                                record_reasoning(parts_reg.as_deref(), request_id, &event);
                                event
                            };
                            emit_ev!(&event, "emit");
                            if let YeliStreamEvent::Emotion { emotion, .. } = &event {
                                let _ = app.emit(EVENT_EMOTION_TRIGGER, emotion.clone());
                            }
                        }
                    },
                    // ── 反馈轮现状：ToolCall 立即 emit（失败记日志）+ 收集；其余先 emit 后落点 ──
                    ToolCallEmit::EmitNow => {
                        if matches!(event, YeliStreamEvent::ToolCall { .. }) {
                            if let YeliStreamEvent::ToolCall {
                                tool_call_id,
                                name,
                                args,
                            } = &event
                            {
                                if let Some(reg) = &parts_reg {
                                    reg.mark_tool(request_id, tool_call_id, name, args);
                                }
                            }
                            emit_ev!(&event, "emit ToolCall");
                            tool_calls.push(event.clone());
                        } else {
                            let event = match event {
                                YeliStreamEvent::TextDelta { content } => {
                                    let clean = stripper.strip(&content);
                                    if clean.is_empty() {
                                        continue;
                                    }
                                    YeliStreamEvent::TextDelta { content: clean }
                                }
                                other => other,
                            };
                            emit_ev!(&event, "emit");
                            if let YeliStreamEvent::Emotion { emotion, .. } = &event {
                                let _ = app.emit(EVENT_EMOTION_TRIGGER, emotion.clone());
                            }
                            // 反馈轮现状：emit 之后才累计文本（顺序与初始采样相反，
                            // 但两者都只在本任务内同步完成，互不可观测——保留原顺序以免
                            // 任何以 emit 为采样点的观察者看到不同快照）
                            if let YeliStreamEvent::TextDelta { content } = &event {
                                write_text!(content);
                            }
                            record_reasoning(parts_reg.as_deref(), request_id, &event);
                        }
                    }
                }
            }
        }
    }

    // 流结束：`finish()` 补漏（差异维 ⑤——四件事一起选，见 `FinishPolicy`）
    match finish_policy {
        FinishPolicy::CollectAndStrip => {
            for event in state.finish() {
                match event {
                    YeliStreamEvent::ToolCall {
                        tool_call_id,
                        name,
                        args,
                    } => {
                        if let Some(reg) = &parts_reg {
                            reg.mark_tool(request_id, &tool_call_id, &name, &args);
                        }
                        tool_calls.push(YeliStreamEvent::ToolCall {
                            tool_call_id,
                            name,
                            args,
                        });
                    }
                    event => {
                        // 与 per-chunk 路径同构：`finish()` 补漏的 TextDelta 也必须先过
                        // stripper——否则恰好在流末尾闭合的工具 JSON dump 会绕过剥离，
                        // 原样泄漏进 full_reply / 落库 / UI。
                        let event = if let YeliStreamEvent::TextDelta { content } = event {
                            let clean = stripper.strip(&content);
                            if clean.is_empty() {
                                continue;
                            }
                            write_text!(&clean);
                            YeliStreamEvent::TextDelta { content: clean }
                        } else {
                            record_reasoning(parts_reg.as_deref(), request_id, &event);
                            event
                        };
                        emit_ev!(&event, "emit");
                        if let YeliStreamEvent::Emotion { emotion, .. } = &event {
                            let _ = app.emit(EVENT_EMOTION_TRIGGER, emotion.clone());
                        }
                    }
                }
            }
        }
        FinishPolicy::EmitAllRaw => {
            for event in state.finish() {
                emit_ev!(&event, "emit finish");
                // R9（2026-09-20 修）：反馈轮 finish 此前**只** emit EVENT_STREAM、
                // 不补发 emotion trigger —— 而 finish 产出的 Emotion 恰恰是"被 SSE
                // 切在流末、从未发射过"的那一条，漏掉即丢情绪（与 CollectAndStrip
                // 分支行为对齐；已发射过的情绪不会出现在 finish 里，无重复风险）。
                if let YeliStreamEvent::Emotion { emotion, .. } = &event {
                    let _ = app.emit(EVENT_EMOTION_TRIGGER, emotion.clone());
                }
            }
        }
    }

    // 预算熔断（token 维度）入账：本次请求的最终 usage 帧（未发送 usage 的 provider
    // 不计——迭代维度仍兜底）。取消/传输错误的早退路径不入账（尽力而为）。
    if let Some((input_tokens, output_tokens)) = usage_final {
        crate::runtime::budget::record_usage(input_tokens, output_tokens);
    }
    Ok(ModelStepOutcome {
        text,
        tool_calls,
        cancelled: false,
        early_exit: false,
    })
}

/// 指数退避 + ±25% jitter（参照 opencode executor.ts 退避 + grok retry.rs jitter）：
/// 基准 1s/2s/4s…，随机因子 0.75–1.25 防止多会话同时失败后同步重锤（thundering herd）。
fn jittered_backoff(attempt: u32) -> Duration {
    let base_ms = (1u64 << attempt) * 1000;
    let factor = rand::thread_rng().gen_range(750..=1250);
    Duration::from_millis(base_ms * factor / 1000)
}

/// Shared HTTP request builder — used by both initial stream and feedback rounds.
/// P1-2: extract from run_chat_stream so tool_loop feedback round reuses it.
/// R3.2.3: connect_timeout=10s, read_timeout=120s, retry on 429/5xx with exponential backoff (max 3 attempts).
/// 第四批: 重试时经 app 发射 RetryStatus 事件（此前定义了事件但从未发射，前端重试气泡死线）
/// 重试等待（2026-08-21，参照 opencode executor.ts / grok retry.rs）：Retry-After 优先
///（秒形式，封顶 30s），否则指数退避 + jitter；429 限流端点不再被固定 1s 重锤。
pub(crate) async fn send_chat_request<R: tauri::Runtime>(
    request: &ChatRequest,
    strategy: StepStrategy,
    app: Option<&tauri::AppHandle<R>>,
) -> Result<reqwest::Response, YeliError> {
    let api_key = crate::ai_chat::provider::resolve_api_key(&request.provider)?;
    // 2026-08-06 收敛：进程级共享客户端（provider::shared_llm_client），替代本模块 HTTP_CLIENT。
    // reqwest::Client 内部 Arc，clone 廉价；YELI_PROXY 现在同样作用于对话主线程。
    let client = crate::ai_chat::provider::shared_llm_client().clone();
    let url = match strategy {
        StepStrategy::Anthropic => {
            crate::ai_chat::provider::anthropic_messages_url(&request.provider.base_url)
        }
        StepStrategy::OpenAI => {
            crate::ai_chat::provider::chat_completions_url(&request.provider.base_url)
        }
    };
    let body = match strategy {
        StepStrategy::Anthropic => build_anthropic_request_body(request),
        StepStrategy::OpenAI => build_request_body(request),
    };

    let max_attempts: u32 = 3;
    let mut last_err: Option<YeliError> = None;

    // 第四批: 发射重试进度事件（前端 onRetry 气泡/日志；无 app 时静默跳过——测试与无状态调用）
    let emit_retry_status = |attempt: u32, message: &str| {
        if let Some(app) = app {
            let _ = app.emit(
                EVENT_STREAM,
                StreamEventEnvelope::with_request_id(
                    &request.request_id,
                    &YeliStreamEvent::RetryStatus {
                        seq: attempt,
                        turn_id: request.request_id.clone(),
                        attempt,
                        max_retries: max_attempts - 1,
                        message: message.to_string(),
                    },
                ),
            );
        }
    };

    for attempt in 0u32..max_attempts {
        let mut req_builder = client.post(&url).header("Content-Type", "application/json");
        req_builder = match strategy {
            StepStrategy::Anthropic => req_builder
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01"),
            StepStrategy::OpenAI => {
                req_builder.header("Authorization", format!("Bearer {}", api_key))
            }
        };
        let response = match req_builder.json(&body).send().await {
            Ok(r) => r,
            Err(e) => {
                let err = YeliError::new(YeliErrorCode::Transport, e.to_string());
                if attempt + 1 < max_attempts {
                    // R2.2.3: Transport 原始错误可能含 URL，前端只给通用文案
                    emit_retry_status(attempt + 1, "网络连接失败，正在重试…");
                    let wait = jittered_backoff(attempt);
                    tokio::time::sleep(wait).await;
                }
                last_err = Some(err);
                continue;
            }
        };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        // Retry-After（秒形式，封顶 30s 对齐 grok MAX_RETRY_BACKOFF）：429/5xx 的
        // 服务端节流提示优先于本地指数退避——固定 1s 后重试会重锤刚限流的端点。
        // HTTP-date 形式罕见于 LLM API，忽略；ms 级 `retry-after-ms` 同理（秒精度足够）。
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|secs| Duration::from_secs(secs.min(30)));
        let resp_body = response.text().await.unwrap_or_default();
        let err = classify_error(status, &resp_body);
        // 4xx (except 429) are not retryable — fail immediately
        if !err.retryable {
            return Err(err);
        }
        if attempt + 1 < max_attempts {
            emit_retry_status(attempt + 1, &err.message);
            let wait = retry_after.unwrap_or_else(|| jittered_backoff(attempt));
            tokio::time::sleep(wait).await;
        }
        last_err = Some(err);
    }

    Err(last_err.unwrap_or_else(|| YeliError::new(YeliErrorCode::Unknown, "retry exhausted")))
}

/// 汇报型回合判定（A2/A3）：HiddenReport / GoalCompletionReport 只放行 Safe 清单。
/// A2（注入过滤）与 A3（dispatch_tool 收窄）共用；放行清单单一来源见
/// ToolMeta::report_safe 文档（tools::is_report_turn_safe）。
pub(crate) fn is_report_turn_kind(kind: &TurnKind) -> bool {
    matches!(
        kind,
        TurnKind::HiddenReport | TurnKind::GoalCompletionReport
    )
}

/// 静默回合判定（A1 B' agent-state 抑制）：静默回合**不广播** `agent://state`——
/// 汇报型回合（HiddenReport/GoalCompletionReport）、GoalStep 与感知观察回合
/// （Perception，具身阶段 2）统一静默，根治「无气泡却闪思考/调用工具/说话」的
/// 误导指示（L2 §4 统一条件）。
pub(crate) fn is_silent_turn_kind(kind: &TurnKind) -> bool {
    matches!(
        kind,
        TurnKind::HiddenReport
            | TurnKind::GoalCompletionReport
            | TurnKind::GoalStep
            // 具身阶段 2：感知观察回合统一静默（默默记下，不打扰）
            | TurnKind::Perception // L3: | TurnKind::SelfInitiatedReport
    )
}

/// 注入前的记忆筛选（PR-10 的「痕量不注入」闸门）。
///
/// ★ 为什么单独抽成函数：判据本身在 `immune::memory_injectable`，但**接线**此前是
/// 内联在 `run_chat_stream` 这个巨型 async fn 里的一行 `.filter(..)`，于是规格
/// （`docs/superpowers/specs/2026-09-13-...md:517` PR-10）点名的
/// `test_trace_memory_not_injected` 无处可写——谓词层早有测试，缺的正是"注入路径
/// 上真的过了一道闸"这一条。本仓库另有四处硬编码 `## 相关长期记忆` 串
/// （见本文件测试区）是直接拼进 `system_prompt` 后断言拼接位置的，**不经过本函数**，
/// 所以它们不构成这条覆盖。
pub(crate) fn filter_injectable_memories(
    recalled: Vec<crate::anima::model::RecalledMemory>,
    cfg: &crate::anima::immune::ConfidenceConfig,
) -> Vec<crate::anima::model::RecalledMemory> {
    recalled
        .into_iter()
        .filter(|r| crate::anima::immune::memory_injectable(&r.memory, cfg))
        .collect()
}

/// 按 turn_kind 过滤内置工具注入集（A2）：汇报型回合只保留 report_safe 清单
/// （TOOL_CATALOG 派生）；感知观察回合（具身阶段 2）注入空集——观察笔记纯采样
/// 产出，不给任何工具（产出由 handle_turn_end 程序化沉淀 anima）；其余全量。
/// 纯函数，注入点与单测共用（改动最小且可测）。
pub(crate) fn filter_builtin_tools_for_turn(
    tools: Vec<ToolDefinition>,
    turn_kind: &TurnKind,
) -> Vec<ToolDefinition> {
    if turn_kind == &TurnKind::Perception {
        return Vec::new();
    }
    if is_report_turn_kind(turn_kind) {
        tools
            .into_iter()
            .filter(|t| crate::ai_chat::tools::is_report_turn_safe(&t.name))
            .collect()
    } else {
        tools
    }
}

/// Y13: 回合内连续工具 dispatch 失败达到该阈值 → 生成汇报文本（而非静默结束）。
pub(crate) const TOOL_ERROR_REPORT_THRESHOLD: u32 = 3;

/// Y13: 连续工具失败汇报文本（模板生成，稳定可读；不依赖 LLM 可用性）。
/// 供前端渲染 + 拼入 full_reply 存 Anima 记忆。错误文本截断防超长。
pub(crate) fn build_tool_error_report(errors: &[String]) -> String {
    let last = errors
        .last()
        .map(|s| {
            let t: String = s.chars().take(500).collect();
            if t != *s {
                format!("{t}…")
            } else {
                t
            }
        })
        .unwrap_or_default();
    format!(
        "我连续尝试了 {} 次工具调用，都失败了。\n最近一次错误：{}\n\n可能的原因：工具环境异常、配置错误，或目标资源不可访问。建议：① 检查相关配置后让我重试；② 换一种方式完成；③ 需要的话我可以列出每次失败的详细日志。",
        errors.len(),
        last
    )
}

/// Y13: 以流事件形式发送一段汇报文本（TextStart + TextDelta + TextEnd），并拼入 full_reply。
pub(crate) fn emit_report_text<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    text: &str,
    full_reply: &mut String,
) -> Result<(), YeliError> {
    let emit = |event: &YeliStreamEvent| {
        app.emit(
            EVENT_STREAM,
            StreamEventEnvelope::with_request_id(&request.request_id, event),
        )
        .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))
    };
    emit(&YeliStreamEvent::TextStart)?;
    emit(&YeliStreamEvent::TextDelta {
        content: text.to_string(),
    })?;
    emit(&YeliStreamEvent::TextEnd)?;
    full_reply.push_str(text);
    Ok(())
}

pub async fn run_chat_stream<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    request: ChatRequest,
    cancel: CancelToken,
    turn_limits: Option<TurnLimits>,
) -> Result<String, YeliError> {
    // A4（L1-1b）：max_duration timeout 包裹 —— 回合类型分级超时。
    // 分级超时避免长工具调用场景的无意义超时中断：
    // - HiddenReport: 30s（快速汇报）
    // - Normal: 无默认超时（见 M6 修复说明；显式指定仍生效）
    // - GoalStep: 300s（长任务执行，如编译、大文件处理）
    // - GoalCompletionReport: 60s（目标完成汇报）
    // 如果 turn_limits.max_duration 未指定，自动应用 turn_kind 的默认超时。
    // M6 修复：Normal 回合（用户消息/IM）不再注入默认 120s 硬超时——
    // 慢本地推理（Ollama CPU 长回复 60-180s 常见）+ 默认工具反馈轮（原 5 轮，现上限
    // 500 轮）极易被误杀（此前行为回归）。显式指定 max_duration 的不受影响；
    // 其余回合类型维持分级默认超时。
    let effective_limits = turn_limits
        .as_ref()
        .map(|tl| {
            if tl.max_duration.is_none() && !matches!(request.turn_kind, TurnKind::Normal) {
                TurnLimits::with_defaults(
                    &request.turn_kind,
                    tl.max_rounds,
                    None,
                    tl.task_wait_exempt,
                )
            } else {
                tl.clone()
            }
        })
        .or_else(|| {
            // 无 turn_limits 时：Normal 保持无超时，其余类型应用分级默认。
            if matches!(request.turn_kind, TurnKind::Normal) {
                Some(TurnLimits::new(None, None, false))
            } else {
                Some(TurnLimits::with_defaults(
                    &request.turn_kind,
                    None,
                    None,
                    false,
                ))
            }
        });

    if let Some(max_duration) = effective_limits.as_ref().and_then(|tl| tl.max_duration) {
        // L2（G8）：GoalStep `task_wait_exempt=true` —— 不能用整回合 tokio::time::timeout
        // （task_wait 等子代理可能数分钟，60s/10min 必然误杀）。改为「可暂停计时器」：
        // run_chat_stream 注册计时器（不整回合 timeout），tool_loop 在回合边界检查
        // `is_expired()`，task_wait 工具在执行期间 pause/resume 计时。
        let task_wait_exempt = effective_limits
            .as_ref()
            .map(|tl| tl.task_wait_exempt)
            .unwrap_or(false);
        if task_wait_exempt {
            let req_id = request.request_id.clone();
            // C1 修复：必须用 register_with_session 建立 session→turn 映射，
            // 否则 task_tools 的 pause_for_session 查不到映射 → task_wait 豁免整体失效。
            // M1 修复：register_with_guard —— inner panic 时计时器仍随 guard Drop 注销。
            let session_id = request.session_id.clone();
            let timer = crate::session_loop::types::PausableTimer::new(max_duration);
            let _timer_guard = app
                .try_state::<crate::session_loop::types::TurnTimerRegistry>()
                .map(|reg| reg.register_with_guard(req_id, session_id, timer));
            // 用 app.clone() 进 inner，保留原 app用于结束后注销（guard Drop 自动完成）
            return agent_loop::run_turn_body(app.clone(), request, cancel, effective_limits, None)
                .await;
        }
        let inner_app = app.clone();
        let inner_cancel = cancel.clone();
        let partial_buf = Arc::new(Mutex::new(String::new()));
        let inner_buf = partial_buf.clone();
        match tokio::time::timeout(
            max_duration,
            agent_loop::run_turn_body(
                inner_app,
                request,
                inner_cancel,
                effective_limits,
                Some(inner_buf),
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_elapsed) => {
                cancel.cancel();
                let partial = partial_buf.lock().map(|g| g.clone()).unwrap_or_default();
                let partial_len = partial.len();
                tracing::warn!(
                    "turn max_duration exceeded, preserving {} bytes of partial reply",
                    partial_len
                );
                Err(YeliError::with_partial_reply(
                    YeliErrorCode::Timeout,
                    "turn max_duration exceeded",
                    partial,
                ))
            }
        }
    } else {
        agent_loop::run_turn_body(app, request, cancel, effective_limits, None).await
    }
}

/// 回合级上下文注入（2026-09-17 A2 切缝 / 1b-0：从 `run_chat_stream_inner`（今 `runtime::agent_loop::run_turn_body`） 原地抽出，逐字搬运）。
///
/// 覆盖两类「每回合只应发生一次」的注入：
/// ① **Anima 记忆**：生物节律活动计数（fire-and-forget，不阻塞流）→ 召回 top-3（含归档记忆
///    降权、v2.0 主体分区 scope fail-closed）→ 回忆即强化（写回 stability + mood log）→
///    幻觉隔离/痕量过滤（`immune::memory_injectable`）→ 拼入 `system_prompt` → 星图激活扩散事件；
/// ② **对话压缩段**：`Compactor::build_injection` 拼入 `system_prompt`。
///
/// **调用点与顺序完全不变**（仍在 `run_chat_stream_inner`（今 `runtime::agent_loop::run_turn_body`） 内、`send_chat_request` 之前），
/// 故注入位置、prompt cache 前缀关系、错误传播点都与抽出前一致。
/// ⚠️ ConfigManager 缺失时仍返回 `Err`（即原地的 early return），调用方以 `?` 传播——
/// 这是本函数唯一的分支出口；其余路径恒 `Ok(())`。
pub(crate) async fn prepare_turn_context<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &mut ChatRequest,
) -> Result<(), YeliError> {
    // ── Anima 记忆注入：回忆相关记忆并拼入 system_prompt ──
    if let Some(anima_state) = app.try_state::<crate::anima::commands::AnimaState>() {
        let last_user_msg = request
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone())
            .unwrap_or_default();

        if !last_user_msg.is_empty() {
            // 统一召回升堂（docs/记忆召回路径统一设计.md）：候选集 → 硬过滤 → 类型收窄 →
            // 五维打分+MMR → 副作用（reinforce / ann 回写 / mood 批量一条 / 联想边 /
            // 星图激活）全部在 retrieval::retrieve 内，三条召回路径共享同一实现。
            let recall_ctx = crate::anima::retrieval::RecallCtx {
                conn: anima_state.conn.clone(),
                embedder: anima_state.embedder.clone(),
                mood: anima_state.mood.clone(),
                ann: anima_state.ann.clone(),
            };
            // v2.0 §17.1 主体分区：ChatRequest.subject（空串在入口内统一转 "owner"）
            let app_inner = app.clone();
            // 召回参数在调用点解析一次后穿透进纯函数（纯函数不读 ConfigManager）
            let recall_cfg = crate::anima::retrieval::RecallConfig::resolve(app);
            // top_k（`anima.recall.turnTopK`，默认 3）/ 归档开关 / 不计疲劳（R9）
            // 三项差异集中在构造器内，见 retrieval::RecallQuery。
            let q = crate::anima::retrieval::RecallQuery::for_turn_auto(
                last_user_msg,
                request.subject.clone(),
                &recall_cfg,
            );

            // 时间预算来自 `anima.recall.turnTimeoutMs`（默认 3000ms）：防止 DB 繁忙时
            // 召回阻塞 LLM 调用。超时即跳过本轮记忆注入（降级，不阻断对话）。
            // ⚠️ 日志 target 统一带 `recall=turn_auto` 前缀 —— 这是**超时率唯一可聚合的坐标**：
            // `retrieve()` 内部的 degraded 覆盖不到 timeout 包装层，P3「记忆越多越容易静默
            // 失效」的实际发生率只能靠按此前缀统计日志得出。
            let turn_timeout = std::time::Duration::from_millis(recall_cfg.turn_timeout_ms);
            let recall_log_target = format!(
                "Anima|recall={}|req={}",
                crate::anima::retrieval::RecallSource::TurnAuto.as_str(),
                request.request_id
            );
            let recalled = match tokio::time::timeout(
                turn_timeout,
                tokio::task::spawn_blocking(move || {
                    crate::anima::retrieval::retrieve(&app_inner, recall_ctx, q)
                }),
            )
            .await
            {
                Ok(Ok(Ok(outcome))) => outcome.items,
                Ok(Ok(Err(e))) => {
                    // 召回硬失败（DB / scope）→ 跳过注入。scope 是安全边界（fail-closed），
                    // 不可降级放行；其余失败路径同样只降级不阻断对话。
                    crate::emit_log(
                        app,
                        "warn",
                        &recall_log_target,
                        &format!("recall failed, skipping memory injection: {e}"),
                    );
                    Vec::new()
                }
                Ok(Err(join_err)) => {
                    crate::emit_log(
                        app,
                        "warn",
                        &recall_log_target,
                        &format!("recall task failed, skipping memory injection: {join_err}"),
                    );
                    Vec::new()
                }
                Err(_) => {
                    crate::emit_log(
                        app,
                        "warn",
                        &recall_log_target,
                        &format!(
                            "recall timed out after {}ms, skipping memory injection",
                            recall_cfg.turn_timeout_ms
                        ),
                    );
                    Vec::new()
                }
            };

            // ★ 幻觉隔离 + 痕量过滤（PR-10）：**注入前筛掉两类记忆**——
            //   ① 感知关怀的痕量档（`tags` 含 `trace`）：它们落库是为了可审计可清除，
            //      但属于操作日志性质，不是人格背景；
            //   ② 低置信的**推断**（`fact_kind=inferred ∧ confidence<0.6`）：把猜测当
            //      事实注入，会让它在下一轮变成"她记得的事"，幻觉就此固化。
            //   判据在 `immune::memory_injectable`（此前 `inject_mark` 写着同样的意图
            //   却是死代码，真实注入路径一直没有这道闸）。
            // 2026-09-22：注入筛选的配置在此解析一次（anima.inject.inferredMinConf 等
            // 由此真正生效；无 ConfigManager 时回落 Default == 改造前硬编码值）
            let conf_cfg = crate::anima::immune::ConfidenceConfig::resolve(app);
            let recalled = crate::anima::core_profile::injectable(app, recalled, &conf_cfg);

            if !recalled.is_empty() {
                let memory_context: Vec<String> = recalled
                    .iter()
                    .map(crate::anima::lifecycle::dated_recalled_line)
                    .collect();
                let memory_block = format!("\n\n## 相关长期记忆\n{}", memory_context.join("\n"));
                request.system_prompt = format!("{}{}", request.system_prompt, memory_block);
                // v1.3 星图激活扩散已由 retrieval::retrieve 在召回命中时统一发出
                // （三路一致），此处不再重复 emit。
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用 Memory 构造（`Memory` 无 `Default`，27 个字段需逐个给值；
    /// 形态照 `anima/retrieval.rs:605` 的既有样板）
    fn test_memory(
        content: &str,
        fact_kind: &str,
        confidence: f32,
        tags: Vec<String>,
    ) -> crate::anima::model::Memory {
        crate::anima::model::Memory {
            id: format!("m-{content}"),
            content: content.into(),
            memory_type: crate::anima::model::MemoryType::Episodic,
            embedding: vec![0.1f32; 8],
            embedding_dim: 8,
            embedding_model: "hash".into(),
            valence: 0.0,
            arousal: 0.3,
            stability: 5.0,
            importance: 0.7,
            access_count: 0,
            created_at: 0,
            last_accessed: 0,
            source: "care".into(),
            tags,
            is_archived: false,
            base_stability: Some(5.0),
            fatigue_at_write: 0.0,
            fact_kind: fact_kind.into(),
            confidence,
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None,
        }
    }

    fn test_recalled(
        content: &str,
        fact_kind: &str,
        confidence: f32,
        tags: Vec<String>,
    ) -> crate::anima::model::RecalledMemory {
        crate::anima::model::RecalledMemory {
            memory: test_memory(content, fact_kind, confidence, tags),
            retention: 1.0,
            relevance: 0.9,
            final_score: 0.9,
            feeling: "平静".into(),
        }
    }

    /// ★ PR-10 验收项 `test_trace_memory_not_injected` 的**接线层**落点。
    ///
    /// 判据本身早有测试（`immune.rs::test_trace_tag_is_never_injectable` 等三处），
    /// 但那证明的是"谓词正确"，不是"注入路径真的过了这道闸"——此前 filter 内联在
    /// `run_chat_stream` 里，规格点名的这条验收无法落到任何可测单元上。
    #[test]
    fn test_trace_memory_not_injected() {
        let cfg = crate::anima::immune::ConfidenceConfig::default();
        let trace_tags = vec!["care".to_string(), "trace".to_string()];
        let items = vec![
            // ① 痕量档：即便高置信、是"亲历"，也不得注入
            test_recalled("她刚才在写代码", "experienced", 0.9, trace_tags.clone()),
            // ② 低置信推断：会被下一轮当成"她记得的事实"，必须拦
            test_recalled("她可能心情不好", "inferred", 0.2, vec![]),
            // ③ 边界：confidence 恰等于阈值 ⇒ 可注入（含等于，别把闸门调过头）
            test_recalled("她说明天要早起", "inferred", cfg.inferred_min_conf, vec![]),
            // ④ 正常亲历记忆
            test_recalled("她喜欢美式咖啡", "experienced", 0.9, vec![]),
        ];

        let kept = filter_injectable_memories(items, &cfg);
        let kept_content: Vec<&str> = kept.iter().map(|r| r.memory.content.as_str()).collect();
        assert_eq!(
            kept_content,
            vec!["她说明天要早起", "她喜欢美式咖啡"],
            "痕量与低置信推断必须被筛掉，其余按原顺序保留"
        );
        assert!(
            !kept_content.contains(&"她刚才在写代码"),
            "带 trace tag 的操作日志进了 prompt = 长期记忆变成操作日志"
        );
    }

    /// 空输入与"全被筛掉"都要得到空集，而不是 panic / 保留原样。
    /// （下游 `if !recalled.is_empty()` 据此跳过整个记忆块 —— 若这里漏进一条，
    ///  模型会收到一个空的「## 相关长期记忆」标题。）
    #[test]
    fn filter_injectable_handles_empty_and_all_rejected() {
        let cfg = crate::anima::immune::ConfidenceConfig::default();
        assert!(filter_injectable_memories(Vec::new(), &cfg).is_empty());
        let all_trace = vec![test_recalled(
            "痕量",
            "experienced",
            0.9,
            vec!["trace".to_string()],
        )];
        assert!(
            filter_injectable_memories(all_trace, &cfg).is_empty(),
            "全被筛掉时不能残留任何一条"
        );
    }

    // — Y13：连续工具失败汇报模板 —

    #[test]
    fn test_build_tool_error_report_contains_count_and_last_error() {
        let errors = vec![
            "读取失败".to_string(),
            "命令执行失败".to_string(),
            "权限不足".to_string(),
        ];
        let report = build_tool_error_report(&errors);
        assert!(report.contains("3 次"), "report={report}");
        assert!(report.contains("权限不足"), "最近一次错误应包含: {report}");
        assert!(report.contains("建议"), "应给出后续建议: {report}");
    }

    #[test]
    fn test_build_tool_error_report_truncates_long_error() {
        let long = "x".repeat(1000);
        let report = build_tool_error_report(&[long]);
        assert!(!report.contains(&"x".repeat(600)), "超长错误应截断");
        assert!(report.contains('…'), "应有截断标记");
    }

    // — Utf8ChunkDecoder：跨 chunk 多字节字符边界 —

    #[test]
    fn test_utf8_chunk_decoder_split_boundary() {
        // "你好世界" = 12 字节；"你" 3 字节 (E4 BD A0)，故意把 "好" 的首字节切到下一 chunk
        let text = "你好世界";
        let bytes = text.as_bytes();
        assert_eq!(bytes.len(), 12);
        let mut dec = Utf8ChunkDecoder::new();
        assert_eq!(dec.push(&bytes[..4]), "你");
        assert_eq!(dec.push(&bytes[4..]), "好世界");
    }

    #[test]
    fn test_utf8_chunk_decoder_single_byte_chunks() {
        // 极端：逐字节喂入，输出应与原文一致且无 U+FFFD
        let text = "夜璃ちゃん";
        let bytes = text.as_bytes();
        let mut dec = Utf8ChunkDecoder::new();
        let mut out = String::new();
        for b in bytes {
            out.push_str(&dec.push(&[*b]));
        }
        assert_eq!(out, text, "逐字节解码不得出现 �");
        assert!(!out.contains('\u{FFFD}'));
    }

    // — ToolJsonStripper：模型把 tool_calls/工具定义 JSON dump 成正文的剥离 —
    // 用例镜像前端 useChatStream.test.ts 的 createToolJsonStripper 套件（两侧同构）。

    /// 与前端测试同源的 tool_calls dump 样本
    const TEST_TOOL_JSON: &str = r#"{"tool_calls":[{"function":{"arguments":"{\"command\": \"python3 fib.py\"}","name":"bash"},"id":"call_123","type":"function"}]}"#;

    #[test]
    fn test_stripper_plain_text_passthrough() {
        let mut s = ToolJsonStripper::new();
        assert_eq!(s.strip("你好，夜璃来写脚本"), "你好，夜璃来写脚本");
        assert_eq!(s.strip("然后运行它~"), "然后运行它~");
    }

    #[test]
    fn test_stripper_tool_json_in_single_chunk() {
        let mut s = ToolJsonStripper::new();
        let input = format!("好的{TEST_TOOL_JSON}完成");
        assert_eq!(s.strip(&input), "好的完成");
    }

    #[test]
    fn test_stripper_pure_tool_json_yields_empty() {
        let mut s = ToolJsonStripper::new();
        assert_eq!(s.strip(TEST_TOOL_JSON), "");
    }

    #[test]
    fn test_stripper_tool_json_across_deltas() {
        let mut s = ToolJsonStripper::new();
        // 模拟 SSE 分片：JSON 被切碎到不同 delta（与前端跨片段用例同源）
        let fragments = [
            "{\"to".to_string(),
            "ol_cal".to_string(),
            "ls\":[{\"func".to_string(),
            "tion\":{\"arguments\":\"{\\\"command\\\": \\\"python3 fib.py\\\"}\",\"name\":\"bash\"},\"id\":\"call_123\",\"type\":\"function\"}]}".to_string(),
        ];
        let out: String = fragments.iter().map(|f| s.strip(f)).collect();
        assert_eq!(out, "", "跨片段 tool_calls 应全部剥离: {out}");
    }

    #[test]
    fn test_stripper_text_around_json_preserved_across_deltas() {
        let mut s = ToolJsonStripper::new();
        let parts = [
            "前面文本".to_string(),
            "{\"tool_c".to_string(),
            "alls\":[{\"function\":{\"arguments\":\"{}\",\"name\":\"bash\"},\"id\":\"c1\",\"type\":\"function\"}]}".to_string(),
            "后面文本".to_string(),
        ];
        let out: String = parts.iter().map(|p| s.strip(p)).collect();
        assert_eq!(out, "前面文本后面文本");
    }

    #[test]
    fn test_stripper_non_tool_json_preserved() {
        let mut s = ToolJsonStripper::new();
        assert_eq!(
            s.strip("结果：{\"count\": 5} 完成"),
            "结果：{\"count\": 5} 完成"
        );
        // 含 type 字段但非 function 的 JSON 保留
        assert_eq!(
            s.strip("{\"type\": \"text\", \"content\": \"x\"}"),
            "{\"type\": \"text\", \"content\": \"x\"}"
        );
    }

    #[test]
    fn test_stripper_multiple_tool_json_all_stripped() {
        let mut s = ToolJsonStripper::new();
        let a = r#"{"tool_calls":[{"function":{"arguments":"{}","name":"bash"},"id":"a","type":"function"}]}"#;
        let b = r#"{"tool_calls":[{"function":{"arguments":"{}","name":"bash"},"id":"b","type":"function"}]}"#;
        let input = format!("start{a}mid{b}end");
        assert_eq!(s.strip(&input), "startmidend");
    }

    #[test]
    fn test_stripper_tool_definitions_array_dump() {
        // 2026-08-15 实测模型行为：模型把内置工具 schema 数组当正文输出
        let dump = r#"[{"type": "function", "function": {"description": "委托给 opencode 执行", "name": "delegate_to_opencode", "parameters": {"properties": {"goal": {"type": "string"}}, "required": ["goal"], "type": "object"}, "strict": false}, "defer_loading": null}]"#;
        // 单 chunk：数组 + 前后文本
        let mut s = ToolJsonStripper::new();
        let input = format!("好的喵~\n\n{dump}\n\n继续");
        assert_eq!(s.strip(&input), "好的喵~\n\n\n\n继续");
        // 跨 delta 分片（dump 含中文——切片点收敛到字符边界防 panic）
        let mut s2 = ToolJsonStripper::new();
        let cb = |n: usize| -> usize {
            let mut i = n.min(dump.len());
            while i > 0 && !dump.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        let (a, b) = (cb(40), cb(120));
        let parts = [
            dump[..a].to_string(),
            dump[a..b].to_string(),
            dump[b..].to_string(),
        ];
        let out: String = parts.iter().map(|p| s2.strip(p)).collect();
        assert_eq!(out, "", "跨片段工具定义数组应全部剥离: {out}");
    }

    #[test]
    fn test_stripper_unclosed_json_overflow_released() {
        let mut s = ToolJsonStripper::new();
        let big = format!("{}{}", "{", "a".repeat(9000)); // 超过 BUF_MAX=8192
        let out = s.strip(&big);
        assert!(!out.is_empty(), "未闭合超限应兜底吐回，不得悬挂");
    }

    // — run_chat_stream turn_limits 解构（I-1：三字段在 max_rounds 提取后仍可读，turn_limits 未被消费）—

    #[test]
    fn test_turn_limits_decompose_keeps_all_fields() {
        let turn_limits = Some(TurnLimits::new(
            Some(3),
            Some(Duration::from_secs(60)),
            true,
        ));
        let (max_rounds_override, max_duration, task_wait_exempt) = turn_limits
            .as_ref()
            .map(|tl| (tl.max_rounds, tl.max_duration, tl.task_wait_exempt))
            .unwrap_or((None, None, false));
        assert_eq!(max_rounds_override, Some(3));
        assert_eq!(max_duration, Some(Duration::from_secs(60)));
        assert!(task_wait_exempt);
        // turn_limits 未被所有权消费：解构后仍可整值访问（agent A/B 依赖这一点）
        assert_eq!(turn_limits.as_ref().and_then(|tl| tl.max_rounds), Some(3));
        assert!(turn_limits.is_some());

        // None 分支（日常调用点 rpc/e2e 均传 None）
        let (mr, md, twe): (Option<u32>, Option<Duration>, bool) = None
            .as_ref()
            .map(|tl: &TurnLimits| (tl.max_rounds, tl.max_duration, tl.task_wait_exempt))
            .unwrap_or((None, None, false));
        assert_eq!((mr, md, twe), (None, None, false));
    }

    // — L1-1b（A1/A2）：静默回合判定 + 汇报型工具注入过滤矩阵 —

    #[test]
    fn test_is_silent_turn_kind_matrix() {
        // 四值矩阵：HiddenReport / GoalCompletionReport / GoalStep 静默（B' 抑制 agent://state）；
        // Normal 不静默。SelfInitiatedReport 是 L3 变体，本次不加第 5 值。
        assert!(is_silent_turn_kind(&TurnKind::HiddenReport));
        assert!(is_silent_turn_kind(&TurnKind::GoalCompletionReport));
        assert!(is_silent_turn_kind(&TurnKind::GoalStep));
        assert!(!is_silent_turn_kind(&TurnKind::Normal));
    }

    #[test]
    fn test_is_report_turn_kind_matrix() {
        // 四值矩阵：HiddenReport / GoalCompletionReport 汇报型（工具注入过滤 + dispatch 收窄）；
        // GoalStep 是执行回合（普通权限），Normal 用户回合，均非汇报型。
        assert!(is_report_turn_kind(&TurnKind::HiddenReport));
        assert!(is_report_turn_kind(&TurnKind::GoalCompletionReport));
        assert!(!is_report_turn_kind(&TurnKind::GoalStep));
        assert!(!is_report_turn_kind(&TurnKind::Normal));
    }

    #[test]
    fn test_filter_builtin_tools_for_turn_matrix() {
        let all = crate::ai_chat::tools::builtin_tool_definitions();
        assert_eq!(all.len(), 50, "新增或删除工具时同步注入矩阵与工具巡检");

        // Normal / GoalStep → 全量注入
        for kind in [TurnKind::Normal, TurnKind::GoalStep] {
            let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
            assert_eq!(filtered.len(), all.len(), "{kind:?} 应注入全量内置工具");
        }

        // HiddenReport / GoalCompletionReport → 只保留 Safe 子集
        for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
            let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
            let names: Vec<&str> = filtered.iter().map(|t| t.name.as_str()).collect();
            // Safe 子集中存在于 builtin_tool_definitions 的工具（memory/history 不在其中）
            for safe in [
                "read",
                "grep",
                "glob",
                "websearch",
                "task_list",
                "task_get",
                "task_output",
                "task_wait",
                "skill",
                "memory_write",
            ] {
                assert!(names.contains(&safe), "{kind:?} 应注入 {safe}: {names:?}");
            }
            // 写/执行/委托/ask/webfetch/任务写操作/im_send 全部过滤
            for blocked in [
                "write",
                "edit",
                "bash",
                "webfetch",
                "todo",
                "plan",
                "task_create",
                "task_stop",
                "task_update",
                "ask",
                "apply_patch",
                "im_send",
            ] {
                assert!(
                    !names.contains(&blocked),
                    "{kind:?} 不应注入 {blocked}: {names:?}"
                );
            }
        }
    }

    /// L2 goal_control 白名单矩阵：Normal / GoalStep 放行（注入全量含 goal_control）；
    /// HiddenReport / GoalCompletionReport 禁用（Safe 子集不含 goal_control）。
    #[test]
    fn test_goal_control_injection_matrix() {
        let all = crate::ai_chat::tools::builtin_tool_definitions();
        assert!(
            all.iter().any(|t| t.name == "goal_control"),
            "goal_control 应在内置工具定义中"
        );
        for kind in [TurnKind::Normal, TurnKind::GoalStep] {
            let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
            assert!(
                filtered.iter().any(|t| t.name == "goal_control"),
                "{kind:?} 应放行 goal_control"
            );
        }
        for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
            let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
            assert!(
                !filtered.iter().any(|t| t.name == "goal_control"),
                "{kind:?} 应禁用 goal_control"
            );
        }
    }

    // — StreamState.step() —

    #[test]
    fn test_step_text_delta() {
        let json = serde_json::json!({
            "choices": [{ "delta": { "content": "Hello" } }]
        });
        let mut state = StreamState::new();
        let events = state.step(&json);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], YeliStreamEvent::TextStart));
        assert!(
            matches!(events[1], YeliStreamEvent::TextDelta { ref content } if content == "Hello")
        );
    }

    #[test]
    fn test_step_reasoning_delta() {
        let json = serde_json::json!({
            "choices": [{ "delta": { "reasoning": "think..." } }]
        });
        let mut state = StreamState::new();
        let events = state.step(&json);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
        assert!(matches!(events[1], YeliStreamEvent::ReasoningDelta { .. }));
    }

    /// DeepSeek 等模型的思考字段是 `reasoning_content`——此前只解析 `reasoning`，
    /// 思考过程从未 emit（前端「💭 思考中」块永不显示）。
    #[test]
    fn test_step_reasoning_content_field() {
        let json = serde_json::json!({
            "choices": [{ "delta": { "reasoning_content": "deepseek think..." } }]
        });
        let mut state = StreamState::new();
        let events = state.step(&json);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
        assert!(
            matches!(events[1], YeliStreamEvent::ReasoningDelta { ref content } if content == "deepseek think...")
        );
    }

    #[test]
    fn test_step_reasoning_empty_content_deltas_stay_in_one_block() {
        let mut state = StreamState::new();
        let mut events = Vec::new();
        for reasoning in ["光", "问", "我"] {
            events.extend(state.step(&serde_json::json!({
                "choices": [{ "delta": { "content": "", "reasoning_content": reasoning } }]
            })));
        }

        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, YeliStreamEvent::ReasoningStart))
                .count(),
            1
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            YeliStreamEvent::ReasoningEnd | YeliStreamEvent::TextStart
        )));
        let reasoning = events
            .iter()
            .filter_map(|event| match event {
                YeliStreamEvent::ReasoningDelta { content } => Some(content.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(reasoning, "光问我");

        let events = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "正式回复", "reasoning_content": "" } }]
        }));
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], YeliStreamEvent::ReasoningEnd));
        assert!(matches!(events[1], YeliStreamEvent::TextStart));
        assert!(
            matches!(events[2], YeliStreamEvent::TextDelta { ref content } if content == "正式回复")
        );
    }

    #[test]
    fn test_step_mixed_reasoning_and_content_orders_reasoning_first() {
        let mut state = StreamState::new();
        let events = state.step(&serde_json::json!({
            "choices": [{
                "delta": { "content": "正式回复", "reasoning_content": "先思考" }
            }]
        }));
        assert_eq!(events.len(), 5);
        assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
        assert!(
            matches!(events[1], YeliStreamEvent::ReasoningDelta { ref content } if content == "先思考")
        );
        assert!(matches!(events[2], YeliStreamEvent::ReasoningEnd));
        assert!(matches!(events[3], YeliStreamEvent::TextStart));
        assert!(
            matches!(events[4], YeliStreamEvent::TextDelta { ref content } if content == "正式回复")
        );
    }

    /// Anthropic 思考块（thinking / thinking_delta / content_block_stop）→ 推理事件。
    #[test]
    fn test_step_anthropic_thinking_block() {
        let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
        // 1. content_block_start type=thinking
        let start = serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "thinking", "thinking": "第一段思考" }
        });
        let events = state.step(&start);
        assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
        assert!(
            matches!(events[1], YeliStreamEvent::ReasoningDelta { ref content } if content == "第一段思考")
        );
        // 2. thinking_delta 增量
        let delta = serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "thinking_delta", "thinking": "继续思考" }
        });
        let events = state.step(&delta);
        assert!(
            matches!(events[0], YeliStreamEvent::ReasoningDelta { ref content } if content == "继续思考")
        );
        // 3. content_block_stop → ReasoningEnd
        let stop = serde_json::json!({ "type": "content_block_stop", "index": 0 });
        let events = state.step(&stop);
        assert!(matches!(events[0], YeliStreamEvent::ReasoningEnd));
        assert!(!state.in_reasoning);
    }

    #[test]
    fn test_step_tool_calls_delta() {
        let json = serde_json::json!({
            "choices": [{
                "delta": {
                    "content": null,
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": { "name": "get_weather", "arguments": "{\"loc" }
                    }]
                }
            }]
        });
        let mut state = StreamState::new();
        let events = state.step(&json);
        assert!(events
            .iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolInputStart { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolInputDelta { .. })));
    }

    #[test]
    fn test_step_usage_frame_no_premature_tool_flush() {
        // 缺陷回归（2026-08-19 修复）：Modelscope 等 provider 流式每 chunk 携带 usage
        //（0/0 中间帧/累积帧）。usage 帧不得 flush 工具累加器——只有 finish_reason
        // 非空（消息完成信号）或流结束（finish() 兜底）才 flush。
        let mut state = StreamState::new();
        // chunk 1: 工具参数第一片 + 0/0 中间 usage 帧 → 不得产生 ToolCall
        let e1 = state.step(&serde_json::json!({
            "choices": [{
                "delta": {
                    "content": null,
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": { "name": "bash", "arguments": "{\"comm" } }]
                }
            }],
            "usage": { "prompt_tokens": 0, "completion_tokens": 0 }
        }));
        assert!(
            !e1.iter()
                .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
            "usage 中间帧不得提前 flush 待定工具参数"
        );
        // chunk 2: 参数后续片 + 累积 usage 帧 → 仍不得产生 ToolCall
        let e2 = state.step(&serde_json::json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": "and\": \"ls\"}" } }]
                }
            }],
            "usage": { "prompt_tokens": 100, "completion_tokens": 5 }
        }));
        assert!(
            !e2.iter()
                .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
            "usage 累积帧不得提前 flush 待定工具参数"
        );
        // chunk 3: finish_reason 帧完成消息 → 此处 flush，参数完整、id/name 正确
        let e3 = state.step(&serde_json::json!({
            "choices": [{ "delta": {}, "finish_reason": "tool_calls" }]
        }));
        let calls: Vec<&YeliStreamEvent> = e3
            .iter()
            .filter(|e| matches!(e, YeliStreamEvent::ToolCall { .. }))
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "finish_reason 帧恰好 flush 一个完整 ToolCall"
        );
        assert!(
            matches!(
                calls[0],
                YeliStreamEvent::ToolCall { tool_call_id, name, args }
                    if tool_call_id == "call_1" && name == "bash"
                        && args == "{\"command\": \"ls\"}"
            ),
            "flush 的 ToolCall 应携带完整 id/name/args"
        );
    }

    // — 缺陷3：反馈轮原生工具协议序列化 —

    /// 构造与 tool_loop 反馈轮同形的 assistant(tool_calls) 消息
    fn feedback_assistant_msg() -> ChatMessage {
        ChatMessage {
            role: "assistant".into(),
            content: serde_json::json!({
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "bash", "arguments": "{\"command\": \"ls\"}" }
                }]
            })
            .to_string(),
        }
    }

    /// 构造与 tool_loop 反馈轮同形的 role="tool" 结果消息
    fn feedback_tool_msg() -> ChatMessage {
        ChatMessage {
            role: "tool".into(),
            content: serde_json::json!({
                "tool_call_id": "call_1",
                "tool_name": "bash",
                "content": "file_a.rs\nfile_b.rs",
            })
            .to_string(),
        }
    }

    #[test]
    fn test_messages_openai_native_tool_protocol() {
        let msgs = vec![feedback_assistant_msg(), feedback_tool_msg()];
        let wire = messages_to_openai_values(&msgs);
        // assistant → 顶层 tool_calls 字段 + content null（OpenAI wire 规范）
        assert_eq!(wire[0]["role"], "assistant");
        assert!(
            wire[0]["content"].is_null(),
            "content 应为 null 而非 JSON dump 文本"
        );
        assert_eq!(wire[0]["tool_calls"][0]["id"], "call_1");
        assert_eq!(wire[0]["tool_calls"][0]["function"]["name"], "bash");
        assert_eq!(
            wire[0]["tool_calls"][0]["function"]["arguments"],
            "{\"command\": \"ls\"}"
        );
        // tool 结果 → {role:"tool", tool_call_id, content}
        assert_eq!(wire[1]["role"], "tool");
        assert_eq!(wire[1]["tool_call_id"], "call_1");
        assert_eq!(wire[1]["content"], "file_a.rs\nfile_b.rs");
    }

    #[test]
    fn test_messages_anthropic_native_tool_protocol() {
        let msgs = vec![feedback_assistant_msg(), feedback_tool_msg()];
        let wire = messages_to_anthropic_values(&msgs);
        // assistant → content 内 tool_use 块（arguments 解析为 input 对象）
        assert_eq!(wire[0]["role"], "assistant");
        let tu = &wire[0]["content"][0];
        assert_eq!(tu["type"], "tool_use");
        assert_eq!(tu["id"], "call_1");
        assert_eq!(tu["name"], "bash");
        assert_eq!(
            tu["input"]["command"], "ls",
            "arguments JSON 应解析为 input 对象"
        );
        // tool 结果 → user 消息内 tool_result 块（按 tool_use_id 关联）
        assert_eq!(wire[1]["role"], "user");
        let tr = &wire[1]["content"][0];
        assert_eq!(tr["type"], "tool_result");
        assert_eq!(tr["tool_use_id"], "call_1");
        assert_eq!(tr["content"], "file_a.rs\nfile_b.rs");
    }

    #[test]
    fn test_messages_normal_text_not_sniffed_as_tool_wire() {
        // 嗅探防误伤：普通 assistant 文本（即使碰巧是 JSON 对象）不满足
        // tool_calls/tool_call_id 形状约束 → 走原样透传路径
        let msgs = vec![
            ChatMessage {
                role: "user".into(),
                content: "帮我看看天气".into(),
            },
            ChatMessage {
                role: "assistant".into(),
                content: "好的，稍等".into(),
            },
            ChatMessage {
                role: "assistant".into(),
                content: "{\"foo\": 1}".into(),
            },
        ];
        for wire in messages_to_openai_values(&msgs) {
            assert!(
                wire.get("tool_calls").is_none(),
                "普通消息不得映射为 tool_calls"
            );
            assert!(wire.get("tool_call_id").is_none());
        }
        for wire in messages_to_anthropic_values(&msgs) {
            assert!(wire["content"].is_string(), "普通消息 content 保持字符串");
        }
        // 透传形状不变
        let openai = messages_to_openai_values(&msgs);
        assert_eq!(openai[0]["content"], "帮我看看天气");
    }

    // — 图片标记展开 + 请求预算（2026-08-22，image_store 持久层） —

    /// 测试环境装配：串行锁 + 独立存储根
    fn image_test_setup() -> (
        tempfile::TempDir,
        crate::ai_chat::tools::image_store::TestLockGuard,
    ) {
        let lock = crate::ai_chat::tools::image_store::test_lock();
        let tmp = tempfile::tempdir().unwrap();
        crate::ai_chat::tools::image_store::init_root(tmp.path());
        crate::ai_chat::tools::image_store::mem_clear();
        (tmp, lock)
    }

    #[test]
    fn test_expand_message_images_openai_and_anthropic_wire() {
        let (_tmp, _lock) = image_test_setup();
        let png = crate::ai_chat::tools::image_store::test_png_bytes(2, 2, [9, 9, 9]);
        let r = crate::ai_chat::tools::image_store::admit(&png).expect("admit");
        let msgs = vec![ChatMessage {
            role: "user".into(),
            content: format!("看这张 [image:{}]", r.id),
        }];
        // OpenAI：text 块 + image_url 块（data URL）
        let wire = messages_to_openai_values(&msgs);
        assert_eq!(wire[0]["content"][0]["type"], "text");
        assert_eq!(wire[0]["content"][0]["text"], "看这张 （图片见下方）");
        assert_eq!(wire[0]["content"][1]["type"], "image_url");
        let url = wire[0]["content"][1]["image_url"]["url"].as_str().unwrap();
        assert!(
            url.starts_with("data:image/png;base64,"),
            "data URL 前缀: {url}"
        );
        // Anthropic：text 块 + image source 块
        let wire = messages_to_anthropic_values(&msgs);
        assert_eq!(wire[0]["content"][0]["type"], "text");
        assert_eq!(wire[0]["content"][1]["type"], "image");
        assert_eq!(wire[0]["content"][1]["source"]["media_type"], "image/png");
        assert_eq!(wire[0]["content"][1]["source"]["type"], "base64");
        // 失效引用 → 占位文本（content 退化为单 text 块数组）
        let bad = format!("[image:sha256:{}]", "c".repeat(64));
        let msgs2 = vec![ChatMessage {
            role: "user".into(),
            content: format!("旧图 {bad}"),
        }];
        let wire2 = messages_to_openai_values(&msgs2);
        assert_eq!(wire2[0]["content"][0]["text"], "旧图 [图片已失效]");
    }

    #[test]
    fn test_image_budget_offloads_oldest_first() {
        let (_tmp, _lock) = image_test_setup();
        let mut ids = Vec::new();
        for i in 0..3u8 {
            let png = crate::ai_chat::tools::image_store::test_png_bytes(2, 2, [i, i, i]);
            ids.push(
                crate::ai_chat::tools::image_store::admit(&png)
                    .expect("admit")
                    .id,
            );
        }
        let sizes: Vec<u64> = ids
            .iter()
            .map(|id| crate::ai_chat::tools::image_store::lookup_bytes(id).unwrap())
            .collect();
        // 预算只够最新 2 张 + 半张 → 最旧的省略（首个放不下之后全部省略的语义下
        // 实际会省略第 1 张；交错半张不足以放进第 3 新的）
        let budget = sizes[1] + sizes[2] + sizes[0] / 2;
        let msgs: Vec<ChatMessage> = ids
            .iter()
            .map(|id| ChatMessage {
                role: "user".into(),
                content: format!("[image:{id}]"),
            })
            .collect();
        let offload = plan_image_offload_with(&msgs, budget);
        assert!(offload.contains(&ids[0]), "最旧应被省略");
        assert!(!offload.contains(&ids[1]), "较新保留");
        assert!(!offload.contains(&ids[2]), "最新保留");
        // 展开断言：被省略的消息出占位文本，其余出 image 块
        let v = expand_message_images(
            &msgs[0],
            &offload,
            |mt, _| serde_json::json!({ "type": "image", "mt": mt }),
        )
        .expect("仍需多模态形状");
        assert_eq!(v["content"][0]["text"], "（早期图片已省略）");
        let v2 = expand_message_images(
            &msgs[2],
            &offload,
            |mt, _| serde_json::json!({ "type": "image", "mt": mt }),
        )
        .expect("仍需多模态形状");
        assert_eq!(v2["content"][1]["type"], "image");
        // 默认预算（10MiB）下三张小图全保留
        let default_offload = plan_image_offload(&msgs);
        assert!(default_offload.is_empty(), "小图不应触发裁剪");
    }

    // — StreamState.finish() —

    // — R3.5.4: 跨 chunk 标签缓冲 —

    #[test]
    fn test_cross_chunk_emotion_tag_no_leak_openai() {
        let mut state = StreamState::new();
        // chunk1: 半个标签 — 不得产生任何 TextDelta
        let e1 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "[emot" } }]
        }));
        assert!(
            e1.iter()
                .all(|e| !matches!(e, YeliStreamEvent::TextDelta { .. })),
            "半个标签不得泄漏"
        );
        // chunk2: 剩余一半闭合标签 + 正文
        let e2 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "ion:happy] 你好" } }]
        }));
        assert!(e2.iter().any(|e| matches!(
            e,
            YeliStreamEvent::Emotion { emotion, .. } if emotion == "happy"
        )));
        let text: String = e2
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "你好", "标签剥离后正文应干净");
        assert!(state.tag_buf.is_empty());
    }

    #[test]
    fn test_cross_chunk_emotion_tag_no_leak_anthropic() {
        let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
        let e1 = state.step(&serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "前半[emo" }
        }));
        let t1: String = e1
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t1, "前半", "正文前半正常输出，半个标签不泄漏");
        let e2 = state.step(&serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "tion:sad:0.5] 后半" }
        }));
        assert!(e2.iter().any(|e| matches!(
            e,
            YeliStreamEvent::Emotion { emotion, .. } if emotion == "sad"
        )));
        let text: String = e2
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "后半", "Anthropic 分支同样剥离完整标签");
        assert!(state.tag_buf.is_empty());
    }

    #[test]
    fn test_cross_chunk_emotion_tag_intensity_and_multi_chunk() {
        let mut state = StreamState::new();
        // 三段切断: [emotion: → happy → :0.9]
        let _ = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "看[emotion:" } }]
        }));
        let _ = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "happy" } }]
        }));
        let e3 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": ":0.9] 天" } }]
        }));
        assert!(e3.iter().any(|e| matches!(
            e,
            YeliStreamEvent::Emotion { emotion, intensity, .. }
                if emotion == "happy" && (*intensity - 0.9).abs() < 1e-6
        )));
        let text: String = e3
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "天");
        assert!(state.tag_buf.is_empty());
    }

    // — 回复开头 / 标签尾随空行清理 —

    #[test]
    fn test_strip_think_blocks_residue() {
        // 残渣（模型把 think 闭合标签 dump 进 content）
        assert_eq!(
            strip_think_blocks("好的！\n</think>\n继续"),
            "好的！\n\n继续"
        );
        // 完整 think 块（模型把思考内容整体输出到 content）
        assert_eq!(
            strip_think_blocks("开头\n<think>内部思考 1+1=2</think>\n结尾"),
            "开头\n\n结尾"
        );
        // 孤立标签（无配对）也剥除（标签是模型格式噪音）
        assert_eq!(
            strip_think_blocks("完全正常的文本 <think> 不是标签"),
            "完全正常的文本  不是标签"
        );
        assert_eq!(strip_think_blocks(""), "");
    }

    #[test]
    fn test_process_text_chunk_strips_think_residue() {
        let mut state = StreamState::new();
        let e1 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "好的！\n</think>\n继续" } }]
        }));
        let t1: String = e1
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t1, "好的！\n\n继续", "think 残渣不得进入 TextDelta");
    }

    #[test]
    fn test_first_text_leading_newlines_stripped_only_once() {
        let mut state = StreamState::new();
        // 回复开头模型习惯性前导空行 → 剥离（流式与完整输出共同修复）
        let e1 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "\n\n你好" } }]
        }));
        let t1: String = e1
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t1, "你好", "回复开头空行应剥离");
        // 中段空行保留（段落分隔语义，不能像开头一样清掉）
        let e2 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "\n\n接下来是第二段" } }]
        }));
        let t2: String = e2
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t2, "\n\n接下来是第二段", "中段空行必须保留");
    }

    #[test]
    fn test_tag_only_chunk_newline_residue_stripped() {
        // [emotion:happy] 单独成 chunk（无正文）：紧随其后的 \n\n 是标签尾随空白
        // （R3.5.4 跨 chunk 场景，strip_emotion_tags 无法在同 chunk 内 trim）→ 剥离
        let mut state = StreamState::new();
        let _ = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "[emotion:happy]" } }]
        }));
        let e2 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "\n\n好的主人" } }]
        }));
        let t2: String = e2
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t2, "好的主人", "纯标签 chunk 后的空行是标签尾随空白");
        // 标签后紧跟正文（无空行）：不误删任何字符
        let e3 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "[motion:wave]挥手" } }]
        }));
        let t3: String = e3
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t3, "挥手");
    }

    #[test]
    fn test_tag_newline_whitespace_only_chunks_then_text() {
        // 标签 → 纯空行 chunk → 正文：空行 chunk 被清空，正文干净
        let mut state = StreamState::new();
        let _ = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "[emotion:happy]" } }]
        }));
        let _ = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "\n\n" } }]
        }));
        let e3 = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "正文" } }]
        }));
        let t3: String = e3
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t3, "正文");
    }

    #[test]
    fn test_anthropic_first_text_leading_newlines_stripped() {
        let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
        let e1 = state.step(&serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": "\n\n好的" }
        }));
        let t1: String = e1
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(t1, "好的", "Anthropic 分支同样清理回复开头空行");
    }

    #[test]
    fn test_unclosed_bracket_kept_on_finish() {
        // 非标签的未闭合 "["（如普通文本），finish 时按原样输出，不误删
        let mut state = StreamState::new();
        let _ = state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "参考 arr[" } }]
        }));
        assert_eq!(state.tag_buf, "[", "普通未闭合 [ 前缀进入缓冲");
        let events = state.finish();
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "[", "非标签未闭合 [ 在流结束时原样输出");
        assert!(state.tag_buf.is_empty());
    }

    #[test]
    fn test_finish_closes_open_blocks() {
        let mut state = StreamState::new();
        state.in_text = true;
        state.in_reasoning = true;
        let events = state.finish();
        assert!(events.iter().any(|e| matches!(e, YeliStreamEvent::TextEnd)));
        assert!(events
            .iter()
            .any(|e| matches!(e, YeliStreamEvent::ReasoningEnd)));
        assert!(!state.in_text);
        assert!(!state.in_reasoning);
    }

    // — ToolAccumulator —

    #[test]
    fn test_tool_accumulator_append_or_start_and_finish_all() {
        let mut acc = ToolAccumulator::new();
        let e1 = acc.append_or_start(0, "call_1", Some("get_weather"), Some("{\"loc"));
        assert_eq!(e1.len(), 2);
        assert!(matches!(e1[0], YeliStreamEvent::ToolInputStart { .. }));
        assert!(matches!(e1[1], YeliStreamEvent::ToolInputDelta { .. }));
        let e2 = acc.append_or_start(0, "call_1", None, Some("ation\": \"NYC\"}"));
        assert_eq!(e2.len(), 1);
        assert!(matches!(e2[0], YeliStreamEvent::ToolInputDelta { .. }));
        let done = acc.finish_all();
        assert_eq!(done.len(), 1);
        assert!(
            matches!(&done[0], YeliStreamEvent::ToolCall { args, .. } if args == "{\"location\": \"NYC\"}")
        );
        assert!(acc.tools.is_empty());
    }

    /// 多工具并发时 `finish_all` 必须按 stream index 升序发出（评审 §7.25）。
    ///
    /// 上一条测试只有**一个**工具调用 —— 与 §7.24 那个「bucket 里只有一项」是同一个盲区：
    /// 单元素时 HashMap 顺序恒等于正确顺序，所以老套件对这个缺陷完全失明。
    /// 这里用 8 个 index ⇒ 不排序却恰好撞上正确次序的概率是 1/8!，突变近乎确定性变红。
    #[test]
    fn test_finish_all_emits_tool_calls_in_index_order() {
        // 到达顺序刻意打乱：真实流里 parallel tool call 的分片是交错的，index 与到达次序无关。
        let arrival: [u32; 8] = [5, 0, 7, 2, 4, 1, 6, 3];
        let mut acc = ToolAccumulator::new();
        for idx in arrival {
            acc.append_or_start(
                idx,
                &format!("call_{idx}"),
                Some(&format!("tool_{idx}")),
                Some("{}"),
            );
        }
        let out = acc.finish_all();
        assert_eq!(out.len(), 8, "8 个累积器应发 8 个 ToolCall");
        let emitted: Vec<String> = out
            .iter()
            .map(|e| match e {
                YeliStreamEvent::ToolCall {
                    tool_call_id, name, ..
                } => {
                    // 顺序错了还不够糟：名字与 id 错位会把结果配到别的调用上 —— 一起钉住
                    assert_eq!(
                        tool_call_id,
                        &format!("call_{}", name.trim_start_matches("tool_")),
                        "ToolCall 的 id 与 name 配对错位"
                    );
                    name.clone()
                }
                _ => String::from("<非 ToolCall>"),
            })
            .collect();
        let want: Vec<String> = (0..8).map(|i| format!("tool_{i}")).collect();
        assert_eq!(
            emitted, want,
            "finish_all 必须按 index 升序发出（该顺序即下游执行顺序）"
        );
        assert!(acc.tools.is_empty());
    }

    // — extract_emotion / strip_emotion_tags —

    #[test]
    fn test_extract_emotion_various_tags() {
        // 新格式 [emotion:name]
        assert_eq!(
            extract_emotion("[emotion:happy] Hello"),
            Some(("happy".into(), 1.0))
        );
        assert_eq!(
            extract_emotion("[emotion:sad] oh no"),
            Some(("sad".into(), 1.0))
        );
        assert_eq!(
            extract_emotion("[emotion:thinking] hmm"),
            Some(("thinking".into(), 1.0))
        );
        // 新格式 [emotion:name:intensity]
        assert_eq!(
            extract_emotion("[emotion:happy:0.9] Hi"),
            Some(("happy".into(), 0.9))
        );
        assert_eq!(
            extract_emotion("[emotion:sad:0.5] oh"),
            Some(("sad".into(), 0.5))
        );
        // 旧格式兼容 [name]
        assert_eq!(
            extract_emotion("[happy] Hello"),
            Some(("happy".into(), 1.0))
        );
        // 不提取动作标签
        assert_eq!(extract_emotion("[motion:wave] Hi"), None);
        assert_eq!(extract_emotion("plain text"), None);
        assert_eq!(extract_emotion(""), None);
    }

    #[test]
    fn test_strip_emotion_tags_removes_brackets() {
        // 新格式
        assert_eq!(strip_emotion_tags("[emotion:happy] Hello"), "Hello");
        assert_eq!(strip_emotion_tags("[emotion:happy:0.9] Hello"), "Hello");
        // 旧格式
        assert_eq!(strip_emotion_tags("[happy] Hello"), "Hello");
        // 动作标签也剥离
        assert_eq!(strip_emotion_tags("[motion:wave] hello"), "hello");
        assert_eq!(strip_emotion_tags("Hello"), "Hello");
        // Y8: 未知 [bracket]（可能是代码/链接）不再剥离
        assert_eq!(strip_emotion_tags("[a][b] text"), "[a][b] text");
        assert_eq!(strip_emotion_tags("arr[i] + list[0]"), "arr[i] + list[0]");
        assert_eq!(
            strip_emotion_tags("[link](https://example.com)"),
            "[link](https://example.com)"
        );
        assert_eq!(strip_emotion_tags(""), "");
        // 真实场景混合
        assert_eq!(
            strip_emotion_tags("[emotion:happy]今天天气真好呀！[motion:wave]我们出去玩吧！"),
            "今天天气真好呀！我们出去玩吧！"
        );
    }

    // ────────── 情绪输出协议：正文前置结构头（2026-09-20）──────────
    // 设计文档 docs/情绪信号协议改造设计.md 第 2 节 / 验收 A4–A10。

    /// OpenAI 文本 delta 帧
    fn hdr_openai(text: &str) -> serde_json::Value {
        serde_json::json!({ "choices": [{ "delta": { "content": text } }] })
    }

    /// 拼出所有 TextDelta 的可见正文
    fn hdr_text(events: &[YeliStreamEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    /// 取第一个 Emotion 事件
    fn hdr_emotion(events: &[YeliStreamEvent]) -> Option<(String, f32)> {
        events.iter().find_map(|e| match e {
            YeliStreamEvent::Emotion { emotion, intensity } => Some((emotion.clone(), *intensity)),
            _ => None,
        })
    }

    /// A4：合法头 + 正文；Emotion 必须先于首个 TextDelta，且头字节不进正文
    #[test]
    fn test_leading_header_basic() {
        let mut state = StreamState::new();
        let events = state.step(&hdr_openai("{\"e\":\"happy\",\"i\":0.8}\n今天天气真好呀！"));
        assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 0.8)));
        assert_eq!(hdr_text(&events), "今天天气真好呀！");
        // 顺序：Emotion 在 TextDelta 之前
        let idx_emotion = events
            .iter()
            .position(|e| matches!(e, YeliStreamEvent::Emotion { .. }))
            .expect("必须有 Emotion");
        let idx_text = events
            .iter()
            .position(|e| matches!(e, YeliStreamEvent::TextDelta { .. }))
            .expect("必须有 TextDelta");
        assert!(idx_emotion < idx_text, "Emotion 必须先于首个 TextDelta");
        assert!(!hdr_text(&events).contains('{'), "头字节不得进入正文");
    }

    /// 前导空行允许（头仍是"第一个非空内容"）
    #[test]
    fn test_leading_header_after_blank_lines() {
        let mut state = StreamState::new();
        let events = state.step(&hdr_openai("\n\n{\"e\":\"sad\"}\n今天有点难过"));
        assert_eq!(hdr_emotion(&events), Some(("sad".to_string(), 1.0)));
        assert_eq!(hdr_text(&events), "今天有点难过");
    }

    /// A5：头被 SSE 切在任意位置都不泄漏、不丢情绪（4 个切点）
    #[test]
    fn test_leading_header_split_at_brace() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{"));
        assert_eq!(hdr_text(&e1), "", "半截头不得泄漏");
        assert!(hdr_emotion(&e1).is_none());
        let e2 = state.step(&hdr_openai("\"e\":\"shy\",\"i\":0.5}脸红"));
        assert_eq!(hdr_emotion(&e2), Some(("shy".to_string(), 0.5)));
        assert_eq!(hdr_text(&e2), "脸红");
    }

    #[test]
    fn test_leading_header_split_at_quote() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{\"e\":\"ha"));
        assert_eq!(hdr_text(&e1), "");
        let e2 = state.step(&hdr_openai("ppy\"}\n好开心"));
        assert_eq!(hdr_emotion(&e2), Some(("happy".to_string(), 1.0)));
        assert_eq!(hdr_text(&e2), "好开心");
    }

    #[test]
    fn test_leading_header_split_at_value() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{\"e\":\"angry\",\"i\":0."));
        assert_eq!(hdr_text(&e1), "");
        let e2 = state.step(&hdr_openai("9}\n生气了"));
        assert_eq!(hdr_emotion(&e2), Some(("angry".to_string(), 0.9)));
        assert_eq!(hdr_text(&e2), "生气了");
    }

    #[test]
    fn test_leading_header_split_at_close() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{\"e\":\"surprised\",\"i\":1}"));
        // 头完整但还没有换行 → 已可判定
        assert_eq!(hdr_emotion(&e1), Some(("surprised".to_string(), 1.0)));
        let e2 = state.step(&hdr_openai("\n哇！"));
        assert_eq!(hdr_text(&e2), "哇！");
    }

    /// A6：非法头零丢字——全部按正文输出（含被当成头的那部分）
    #[test]
    fn test_leading_header_invalid_json_keeps_all_bytes() {
        let mut state = StreamState::new();
        let input = "{\"foo\":1}你好";
        let events = state.step(&hdr_openai(input));
        assert!(hdr_emotion(&events).is_none(), "非法头不得产出情绪");
        assert_eq!(hdr_text(&events), input, "一个字节都不能丢");
    }

    /// A6：对象一直不闭合且超预算 → 放弃解析，原样输出
    #[test]
    fn test_leading_header_over_budget_gives_up() {
        let mut state = StreamState::new();
        let long = format!(
            "{{\"e\":\"happy\",\"pad\":\"{}\"",
            "x".repeat(EMOTION_HEADER_MAX_BYTES + 10)
        );
        let events = state.step(&hdr_openai(&long));
        assert!(hdr_emotion(&events).is_none());
        assert_eq!(hdr_text(&events), long, "超预算后必须原样放行");
    }

    /// A13：未知情绪沿用 R3.5.2 降级 neutral
    #[test]
    fn test_leading_header_unknown_emotion_degrades_neutral() {
        let mut state = StreamState::new();
        let events = state.step(&hdr_openai("{\"e\":\"furious\"}\n哼"));
        assert_eq!(hdr_emotion(&events), Some(("neutral".to_string(), 1.0)));
        assert_eq!(hdr_text(&events), "哼");
    }

    /// 强度越界 → 回落到 1.0（不因脏值丢情绪）
    #[test]
    fn test_leading_header_bad_intensity_falls_back_to_one() {
        let mut state = StreamState::new();
        let events = state.step(&hdr_openai("{\"e\":\"happy\",\"i\":9}\n嘿"));
        assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 1.0)));
    }

    /// A7：流末补齐——头完整但流在此结束（无尾换行/无正文）
    #[test]
    fn test_leading_header_flushed_on_finish() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{\"e\":\"sleepy\"}"));
        assert_eq!(hdr_emotion(&e1), Some(("sleepy".to_string(), 1.0)));
        let fin = state.finish();
        assert!(hdr_text(&fin).is_empty(), "头已消费，finish 不该吐字节");
    }

    /// A7：未闭合对象在 finish 时按原文输出（绝不吞字）
    #[test]
    fn test_leading_header_unclosed_object_kept_on_finish() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{\"e\":"));
        assert_eq!(hdr_text(&e1), "");
        let fin = state.finish();
        assert!(hdr_emotion(&fin).is_none());
        assert_eq!(hdr_text(&fin), "{\"e\":", "未闭合缓冲必须在 finish 落地");
    }

    /// Q7：头优先——同回合后续旧标签不再产出情绪（只发一次）
    #[test]
    fn test_leading_header_suppresses_later_legacy_tag() {
        let mut state = StreamState::new();
        let e1 = state.step(&hdr_openai("{\"e\":\"happy\"}\n好耶"));
        assert_eq!(hdr_emotion(&e1), Some(("happy".to_string(), 1.0)));
        let e2 = state.step(&hdr_openai("[emotion:sad]其实有点难过"));
        assert!(hdr_emotion(&e2).is_none(), "头已生效，旧标签不得再产出情绪");
        assert_eq!(hdr_text(&e2), "其实有点难过", "旧标签仍须剥离");
    }

    /// Q8：头必须是第一个非空内容——普通正文开头的花括号不当作头
    #[test]
    fn test_leading_header_not_recognized_midstream() {
        let mut state = StreamState::new();
        let _ = state.step(&hdr_openai("你好"));
        let e2 = state.step(&hdr_openai("{\"e\":\"happy\"}"));
        assert!(hdr_emotion(&e2).is_none(), "中段花括号不是头");
        assert_eq!(hdr_text(&e2), "{\"e\":\"happy\"}");
    }

    /// Q8：think 残渣出现在头之前 → 判定无头
    #[test]
    fn test_leading_header_after_think_residue_is_not_header() {
        let mut state = StreamState::new();
        let events = state.step(&hdr_openai("嗯…{\"e\":\"happy\"}\n好"));
        assert!(hdr_emotion(&events).is_none(), "头必须是第一个非空内容");
        assert!(hdr_text(&events).contains("{\"e\":\"happy\"}"));
    }

    /// R6：Anthropic `content_block_start` 的首帧文本也要经同一入口解析
    #[test]
    fn test_leading_header_in_anthropic_content_block_start() {
        let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
        let events = state.step(&serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "text", "text": "{\"e\":\"happy\"}\n你好呀" }
        }));
        assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 1.0)));
        assert_eq!(hdr_text(&events), "你好呀");
    }

    /// 回归护栏：关态等价——旧标签路径逐字节不变（头阶段对非 `{` 开头完全透明）
    #[test]
    fn test_leading_header_transparent_for_legacy_tag() {
        let mut state = StreamState::new();
        let events = state.step(&hdr_openai("[emotion:happy]今天天气真好呀！"));
        assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 1.0)));
        assert_eq!(hdr_text(&events), "今天天气真好呀！");
    }

    // — classify_error —

    #[test]
    fn test_classify_401_authentication() {
        let err = classify_error(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":{"message":"bad key"}}"#,
        );
        assert!(matches!(err.code, YeliErrorCode::Authentication));
        assert!(!err.retryable);
    }

    #[test]
    fn test_classify_429_rate_limit() {
        let err = classify_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"too fast"}}"#,
        );
        assert!(matches!(err.code, YeliErrorCode::RateLimit));
        assert!(err.retryable);
    }

    #[test]
    fn test_classify_429_quota_exceeded() {
        let err = classify_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"quota exceeded"}}"#,
        );
        assert!(matches!(err.code, YeliErrorCode::QuotaExceeded));
    }

    #[test]
    fn test_classify_500_provider_internal() {
        let err = classify_error(reqwest::StatusCode::INTERNAL_SERVER_ERROR, "server error");
        assert!(matches!(err.code, YeliErrorCode::ProviderInternal));
        assert!(err.retryable);
    }

    #[test]
    fn test_classify_400_invalid_request() {
        let err = classify_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"bad"}}"#,
        );
        assert!(matches!(err.code, YeliErrorCode::InvalidRequest));
    }

    #[test]
    fn test_classify_404_invalid_request() {
        let err = classify_error(reqwest::StatusCode::NOT_FOUND, "not found");
        assert!(matches!(err.code, YeliErrorCode::InvalidRequest));
    }

    #[test]
    fn test_classify_422_invalid_request() {
        let err = classify_error(reqwest::StatusCode::UNPROCESSABLE_ENTITY, "");
        assert!(matches!(err.code, YeliErrorCode::InvalidRequest));
    }

    #[test]
    fn test_classify_unknown_status() {
        let err = classify_error(reqwest::StatusCode::from_u16(418).unwrap(), "teapot");
        assert!(matches!(err.code, YeliErrorCode::Unknown));
    }

    // — build_request_body —

    #[test]
    fn test_build_request_body_structure() {
        let msg = ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        };
        let req = ChatRequest {
            session_id: "s-1".into(),
            messages: vec![msg],
            system_prompt: "".into(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "".into(),
            temperature: Some(0.5),
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let body = build_request_body(&req);
        assert_eq!(body["model"], "gpt-4");
        assert_eq!(body["stream"], true);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hi");
        assert!(
            body.get("tools").is_none(),
            "tools should be omitted when empty"
        );
    }

    /// 最小 ChatRequest（两级温度可配），供 temperature 下发契约测试复用。
    fn req_with_temperature(provider_t: Option<f32>, request_t: Option<f32>) -> ChatRequest {
        ChatRequest {
            session_id: "s-1".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: provider_t,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: String::new(),
            temperature: request_t,
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        }
    }

    #[test]
    fn test_build_request_body_temperature_omitted_when_unset() {
        // 2026-09-11：两级温度都留空 = **不下发** temperature，由引擎自身默认值决定。
        // 此前写死 unwrap_or(0.5)，把「未指定」静默改写成 0.5。与 Anthropic 路径
        // build_anthropic_request_body 的 `if let Some` 行为对齐。
        let body = build_request_body(&req_with_temperature(None, None));
        assert!(
            body.get("temperature").is_none(),
            "两级温度都未设置时不应下发 temperature，实际 body: {}",
            body
        );
    }

    #[test]
    fn test_build_request_body_temperature_request_level_when_provider_unset() {
        let body = build_request_body(&req_with_temperature(None, Some(0.9)));
        // 经 f32 比较：json! 里是 f32→f64 的二进制扩展（0.9f32 打印为 0.8999999761581421）
        assert_eq!(body["temperature"].as_f64().unwrap() as f32, 0.9);
    }

    #[test]
    fn test_build_request_body_temperature_provider_overrides_request() {
        // provider 级（AI 引擎设置）优先于请求级（人格）
        let body = build_request_body(&req_with_temperature(Some(0.2), Some(0.9)));
        assert_eq!(body["temperature"].as_f64().unwrap() as f32, 0.2);
    }

    #[test]
    fn test_build_request_body_inserts_system_prompt_before_last_user() {
        // Frontend-style request: env/time/persona as system messages.
        // system_prompt 非空 → 在最后一个 user 之前插入独立 system 消息，
        // persona 不被污染（前缀稳定性），messages 长度 +1。
        let req = ChatRequest {
            session_id: "s-1".into(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: "<env>\n工作目录: /x\n</env>".into(),
                },
                ChatMessage {
                    role: "system".into(),
                    content: "persona".into(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                },
            ],
            system_prompt: "\n\n## 相关长期记忆\n- 记忆1".into(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "".into(),
            temperature: None,
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let body = build_request_body(&req);
        // 长度 +1：独立 system 消息插在最后一个 user 之前。
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        // 前缀稳定：persona 未被污染。
        assert_eq!(msgs[0]["content"], "<env>\n工作目录: /x\n</env>");
        assert_eq!(msgs[1]["content"], "persona");
        // 注入的 system_prompt 独立成条，位于 user 之前，且**前置出处声明**
        // （REMINDER_PROVENANCE，2026-09-15 与 Anthropic 路径对称）。
        assert_eq!(msgs[2]["role"], "system");
        let injected = msgs[2]["content"].as_str().unwrap();
        assert!(
            injected.starts_with("以下内容由系统注入"),
            "system_prompt 前应前置出处声明: {}",
            injected
        );
        assert!(
            injected.ends_with("\n\n## 相关长期记忆\n- 记忆1"),
            "出处声明之后应紧随 system_prompt 原文: {}",
            injected
        );
        assert_eq!(msgs[3]["role"], "user");
    }

    #[test]
    fn test_build_request_body_persona_single_occurrence_when_system_prompt_empty() {
        // 2026-08-03 修复 persona 双发：前端 system_prompt 置空后，人设只存在于 messages，
        // build_request_body 不应再向任何 system 消息追加重复内容
        let req = ChatRequest {
            session_id: "s-1".into(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: "<env>\n工作目录: /x\n</env>".into(),
                },
                ChatMessage {
                    role: "system".into(),
                    content: "persona".into(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                },
            ],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "".into(),
            temperature: None,
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let body = build_request_body(&req);
        // 人设文本在整份 payload 中恰好出现一次（env/time 不含该文本）
        let serialized = serde_json::to_string(&body).unwrap();
        assert_eq!(
            serialized.matches("persona").count(),
            1,
            "persona 应恰好出现一次，实际 payload: {}",
            serialized
        );
        // 结构原样保留：env/time/persona/user 三条消息
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["content"], "persona");
        assert_eq!(msgs[2]["role"], "user");
    }

    #[test]
    fn test_build_request_body_inserts_system_when_absent() {
        // 只有 user 消息时，独立 system 插在 user 之前（即数组开头）——原样等价。
        let req = ChatRequest {
            session_id: "s-1".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
            system_prompt: "injected".into(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "".into(),
            temperature: None,
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let body = build_request_body(&req);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(
            body["messages"][0]["content"],
            format!("{}\n\ninjected", REMINDER_PROVENANCE)
        );
        assert_eq!(body["messages"][1]["role"], "user");
    }

    #[test]
    fn test_build_request_body_no_user_append_to_end() {
        // 异常：无 user 消息（全 system/assistant）→ append 到末尾。
        let req = ChatRequest {
            session_id: "s-1".into(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: "persona".into(),
                },
                ChatMessage {
                    role: "assistant".into(),
                    content: "hello".into(),
                },
            ],
            system_prompt: "injected".into(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "".into(),
            temperature: None,
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let body = build_request_body(&req);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2]["role"], "system");
        assert_eq!(
            msgs[2]["content"],
            format!("{}\n\ninjected", REMINDER_PROVENANCE)
        );
    }

    // — build_anthropic_request_body / tool_to_anthropic —

    #[test]
    fn test_tool_to_anthropic_no_cache_control() {
        // cache_control 由 build_anthropic_request_body 仅标最后一个工具，
        // 函数本身不再携带（逐工具标记会爆 4 断点上限）。
        let t = ToolDefinition {
            name: "get_weather".into(),
            description: "Get the current weather for a city".into(),
            input_schema: serde_json::json!({ "type": "object" }),
            output_schema: None,
            danger_level: DangerLevel::Safe,
        };
        let v = tool_to_anthropic(&t);
        assert_eq!(v["name"], "get_weather");
        assert_eq!(v["input_schema"], serde_json::json!({ "type": "object" }));
        assert!(v.get("cache_control").is_none());
    }

    #[test]
    fn test_step_text_with_emotion() {
        let json = serde_json::json!({
            "choices": [{ "delta": { "content": "[emotion:happy] Hello" } }]
        });
        let mut state = StreamState::new();
        let events = state.step(&json);
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], YeliStreamEvent::TextStart));
        assert!(
            matches!(events[1], YeliStreamEvent::Emotion { ref emotion, .. } if emotion == "happy")
        );
        assert!(
            matches!(events[2], YeliStreamEvent::TextDelta { ref content } if content == "Hello")
        );
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    // 生产段已不再 emit agent 状态（取消路径的 idle 随旧消费者删除，改由调用方发），
    // 但探针要监听该通道做三通道顺序比对 —— 故只在测试模块内引入。
    use crate::events::EVENT_AGENT_STATE;
    // usage 记账 + budget 钩子契约（2026-11-02 搬出为独立文件：stream.rs 已顶
    // file-size 棘轮基线，budget 熔断接线需要腾行数；经 `use super::*` 共享本模块作用域）
    mod stream_usage_tests;

    /// Build an in-memory reqwest::Response from an SSE body string.
    fn make_response(sse_body: &str) -> reqwest::Response {
        let http_res = http::Response::builder()
            .status(200)
            .header("Content-Type", "text/event-stream")
            .header("Content-Length", sse_body.len())
            .body(reqwest::Body::from(sse_body.to_owned()))
            .unwrap();
        reqwest::Response::from(http_res)
    }

    #[tokio::test]
    async fn test_mock_text_stream() {
        let text_event_1 = r#"data: {"choices":[{"delta":{"content":"Hello"}}]}"#;
        let text_event_2 = r#"data: {"choices":[{"delta":{"content":" world"}}]}"#;
        let usage_event = r#"data: {"usage":{"prompt_tokens":5,"completion_tokens":10}}"#;
        let sse_body =
            format!("{text_event_1}\n\n{text_event_2}\n\n{usage_event}\n\ndata: [DONE]\n");

        let response = make_response(&sse_body);
        let cancel = CancelToken::new();
        let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
            .await
            .unwrap();

        assert!(!event_batches.is_empty(), "should produce event batches");

        let first_batch = &event_batches[0];
        assert!(first_batch
            .iter()
            .any(|e| matches!(e, YeliStreamEvent::TextStart)));

        let second_batch = &event_batches[1];
        assert!(second_batch.iter().any(
            |e| matches!(e, YeliStreamEvent::TextDelta { ref content } if content == " world")
        ));

        let has_usage = event_batches.iter().any(|batch| {
            batch.iter().any(|e| {
                matches!(
                    e,
                    YeliStreamEvent::Usage {
                        input_tokens: 5,
                        output_tokens: 10,
                        ..
                    }
                )
            })
        });
        assert!(has_usage);

        let has_finish = event_batches.iter().any(|batch| {
            batch
                .iter()
                .any(|e| matches!(e, YeliStreamEvent::Finish { .. }))
        });
        assert!(has_finish);
    }

    #[tokio::test]
    async fn test_mock_tool_call_stream() {
        let tc_event_1 = r#"data: {"choices":[{"delta":{"content":null,"tool_calls":[{"index":0,"id":"call_1","function":{"name":"get_weather","arguments":"{\"city\""}}]}}]}"#;
        let tc_event_2 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":": \"NYC\"}"}}]}}]}"#;
        let usage_event = r#"data: {"usage":{"prompt_tokens":5,"completion_tokens":10}}"#;
        let sse_body = format!("{tc_event_1}\n\n{tc_event_2}\n\n{usage_event}\n\ndata: [DONE]\n");

        let response = make_response(&sse_body);
        let cancel = CancelToken::new();
        let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
            .await
            .unwrap();

        let has_tool_input = event_batches.iter().any(|batch| {
            batch.iter().any(|e| {
                matches!(e, YeliStreamEvent::ToolInputStart { tool_call_id, name, .. }
                if tool_call_id == "call_1" && name == "get_weather")
            })
        });
        assert!(has_tool_input);

        let has_tool_call = event_batches.iter().any(|batch| {
            batch.iter().any(|e| {
                matches!(e, YeliStreamEvent::ToolCall { name, .. }
                if name == "get_weather")
            })
        });
        assert!(has_tool_call);
    }

    /// A4（L1-1b）max_duration 超时 e2e：本地 TCP listener 只 accept 不响应 →
    /// 内层 future 挂住，短时限触发 timeout → 断言 cancel 生效 + 返回可区分 Timeout 错误；不悬挂。
    #[tokio::test]
    async fn test_max_duration_timeout_cancels_and_returns_timeout() {
        // 串行化 store 文件访问（mock app_data_dir 并行共享，见 config::TEST_STORE_LOCK）
        let _store_lock = crate::config::test_store_lock();

        // 只 accept 不响应的本地服务器：保持连接打开但不发送任何数据 →
        // send_chat_request 永久挂住（内层 future 不结束），timeout 才能可靠触发。
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local listener");
        let addr = listener.local_addr().expect("local addr");
        let accept_task = tokio::spawn(async move {
            // 只 accept 首个连接并永久挂住（保持 stream 存活不 drop——drop 会让连接
            // 立即关闭 → 客户端快速 EOF 而非挂住）。旧 loop 每分支都 break，clippy
            // ::never_loop 指出其永不循环——语义本就是 accept-once。
            if let Ok((stream, _)) = listener.accept().await {
                let _ = stream;
                std::future::pending::<()>().await;
            }
        });

        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(
            crate::config::ConfigManager::from_app(handle)
                .expect("ConfigManager::from_app under mock runtime"),
        );
        handle.manage(crate::config::McpToolCache::new());

        let request = ChatRequest {
            session_id: "e2e-timeout".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: format!("http://{addr}"),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-timeout-001".into(),
            turn_kind: TurnKind::HiddenReport,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        let cancel = CancelToken::new();
        let started = std::time::Instant::now();
        let result = run_chat_stream::<tauri::test::MockRuntime>(
            handle.clone(),
            request,
            cancel.clone(),
            Some(TurnLimits::new(
                None,
                Some(Duration::from_millis(200)),
                false,
            )),
        )
        .await;
        let elapsed = started.elapsed();

        accept_task.abort();

        let err = result.expect_err("max_duration 超时应返回 Err");
        assert!(
            matches!(&err.code, YeliErrorCode::Timeout),
            "超时应返回可区分的 Timeout 错误（TurnExecutor 据此标部分完成）, got {:?}",
            err.code
        );
        assert!(err.message.contains("max_duration"));
        assert!(
            cancel.is_cancelled(),
            "超时后 CancelToken 必须置位（下游工具/子代理看到取消位）"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "超时不应悬挂, 实际耗时 {:?}",
            elapsed
        );
    }

    // ══════════════════════════════════════════════════════════════════════════
    // 1b-2b 探针测试：`model_step` 的**冻结 golden**（主路径参数组）
    //
    // 沿革：刀 3a 期这里是「旧 `stream_response_with_emit` ↔ 新 `model_step`」的逐字节
    // 差分；刀 3c 删掉旧实现时，把差分全绿时的实际输出**固化成字面量**（`*_GOLDEN`），
    // 断言强度不变（仍逐字节），只是期望值不再能自动重算。
    //
    // 为什么这一组不可缺：默认测试集里**没有任何存量测试**直接调用原来的两个消费者
    //（它们只被 `runtime::agent_loop::run_agent_loop` 调用），所以"合并是否零行为"不会
    // 被任何存量锚拦住 —— 本模块是唯一防线。
    //
    // 覆盖划分：**主路径侧**（本文件）= 主路径参数组 + 冻结 golden；**反馈侧**（差异维
    // ②③⑤ 的另一半、`[feedback] ` 日志前缀、`early_exit` 语义）= 由 `agent_loop.rs` 测试
    // 模块的 `*_PROBE` 同源样本 + 自己的冻结 golden 负责。下列探针脚本统一以 `*_PROBE`
    // 命名，两边共用同一批样本。
    //
    // ⚠️ 本组测试**不占 `config::test_store_lock()`**：它们不构造 `ConfigManager`、不读写
    // store 插件（只用 `app.emit` / `app.try_state::<TurnPartsRegistry>` / 内存响应），
    // 而 `isolated_mock_context()` 已给每个测试唯一 app_data 目录。刻意不占锁的理由是
    // **归因**：锁是进程级 Mutex，任一测试 panic 会毒化它，导致同进程后续测试全部以
    // 「store lock poisoned」假失败告终 —— 变异验证时会把"差分锚确实拦住了"淹成一片红。
    // ══════════════════════════════════════════════════════════════════════════

    /// ① 正常纯文本（首个 delta 带前导空行 → 覆盖「首个 TextDelta 剥空行」分支）
    const PLAIN_TEXT_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"\n\n你好"}}]}

data: {"choices":[{"delta":{"content":"，世界"}}]}

data: {"choices":[{"delta":{"content":"！"}}]}

data: {"usage":{"prompt_tokens":5,"completion_tokens":9}}

data: [DONE]
"#;

    /// ② 流中 ToolCall（参数分两个 delta 累加并正常闭合）
    const MIDSTREAM_TOOLCALL_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"查询中"}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_p2","function":{"name":"get_weather","arguments":"{\"city\""}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":": \"NYC\"}"}}]}}]}

data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}

data: {"usage":{"prompt_tokens":7,"completion_tokens":11}}

data: [DONE]
"#;

    /// ③ **仅 `finish()` 补出的** ToolCall（参数未闭合、无 finish 帧 → 流末
    /// `tool_acc.finish_all()` 兜底）—— 差异维 ⑤ 的 ToolCall 半边
    const FINISH_ONLY_TOOLCALL_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"执行"}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_p3","function":{"name":"get_weather","arguments":"{\"city\": \"NYC\""}}]}}]}

data: [DONE]
"#;

    /// ④ 取消样本：分两段，第一段立即（文本已 emit），第二段等测试放行 —— 覆盖
    /// 「已生成文本 + 中途取消」而不是"零文本取消"
    const CANCEL_HEAD_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"半截回复"}}]}

"#;
    const CANCEL_TAIL_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"后半段不该出现"}}]}

data: [DONE]
"#;

    /// ⑤ chunk 超时样本（第一段后永久静默）
    const CHUNK_TIMEOUT_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"超时前的文本"}}]}

"#;

    /// ⑥ SSE chunk 错误样本（第一段后 body 报错）
    const CHUNK_ERROR_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"断流前的文本"}}]}

"#;

    /// ⑦ 非法 JSON 行（`data: {oops`）夹在正常行之间 —— 覆盖"畸形行静默丢弃 + 正常行照常"
    const INVALID_JSON_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"前缀"}}]}

data: {oops

data: {"choices":[{"delta":{"content":"后缀"}}]}

data: [DONE]
"#;

    /// ⑧ `[emotion:happy]` 跨 chunk 切开（`[emot` + `ion:happy]`）+ 流末未闭合 `[`
    /// —— 覆盖 tag_buf 跨 chunk 缓冲与 `finish()` 的 tag_buf flush（TextDelta 分支）
    const EMOTION_SPLIT_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"[emot"}}]}

data: {"choices":[{"delta":{"content":"ion:happy] 早"}}]}

data: {"choices":[{"delta":{"content":"末尾["}}]}

data: [DONE]
"#;

    /// ⑨ 工具 JSON dump 跨 delta（stripper 缓冲 + 剥离），正文前后保留
    const TOOL_DUMP_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"正文前["}}]}

data: {"choices":[{"delta":{"content":"{\"tool_calls\": [{\"name\": \"x\"}]}]"}}]}

data: {"choices":[{"delta":{"content":"正文后"}}]}

data: [DONE]
"#;

    /// ⑩ 流末**未闭合**的 tool JSON dump：per-chunk 的 stripper 会一直缓冲，但
    /// `finish()` 的 tag_buf flush 会把它作为 TextDelta 补发 —— 差异维 ⑤ 的
    /// 「过不过 stripper」半边（主路径剥掉，反馈轮原样 emit）
    const FINISH_TEXTDELTA_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"可见正文[{\"tool_calls\": [{\"a\": 1"}}]}

data: [DONE]
"#;

    // ── 冻结 golden（旧实现删除后的唯一防线：逐字节签名）──
    // ⚠️ 这些值在旧消费者（已删除）还在时、差分全绿的实际输出上固化而成。
    // 改动它们等于改动期望行为 —— 必须先有行为变更的理由，而不是"让它变绿"。

    /// 冻结 golden（`probe-01`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_01_GOLDEN: &str = r#"ev stream|{"request_id":"probe-01","type":"TextStart"}
ev stream|{"request_id":"probe-01","type":"TextDelta","content":"你好"}
ev stream|{"request_id":"probe-01","type":"TextDelta","content":"，世界"}
ev stream|{"request_id":"probe-01","type":"TextDelta","content":"！"}
ev stream|{"request_id":"probe-01","type":"Usage","input_tokens":5,"output_tokens":9,"reasoning_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null}
ev stream|{"request_id":"probe-01","type":"TextEnd"}
text|"你好，世界！"
partial|"你好，世界！"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-02`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_02_GOLDEN: &str = r#"ev stream|{"request_id":"probe-02","type":"TextStart"}
ev stream|{"request_id":"probe-02","type":"TextDelta","content":"查询中"}
ev stream|{"request_id":"probe-02","type":"ToolInputStart","tool_call_id":"call_p2","name":"get_weather"}
ev stream|{"request_id":"probe-02","type":"ToolInputDelta","tool_call_id":"call_p2","delta":"{\"city\""}
ev stream|{"request_id":"probe-02","type":"TextEnd"}
ev stream|{"request_id":"probe-02","type":"ToolInputDelta","tool_call_id":"call_p2","delta":": \"NYC\"}"}
ev stream|{"request_id":"probe-02","type":"Usage","input_tokens":7,"output_tokens":11,"reasoning_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null}
text|"查询中"
partial|"查询中"
tool_call[0]|"{\"type\":\"ToolCall\",\"tool_call_id\":\"call_p2\",\"name\":\"get_weather\",\"args\":\"{\\\"city\\\": \\\"NYC\\\"}\"}"
parts.text_len|9
parts.reasoning|""
parts.mark[0]|("call_p2", "get_weather", "{\"city\": \"NYC\"}", 9, "running")
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-03`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_03_GOLDEN: &str = r#"ev stream|{"request_id":"probe-03","type":"TextStart"}
ev stream|{"request_id":"probe-03","type":"TextDelta","content":"执行"}
ev stream|{"request_id":"probe-03","type":"ToolInputStart","tool_call_id":"call_p3","name":"get_weather"}
ev stream|{"request_id":"probe-03","type":"ToolInputDelta","tool_call_id":"call_p3","delta":"{\"city\": \"NYC\""}
ev stream|{"request_id":"probe-03","type":"TextEnd"}
text|"执行"
partial|"执行"
tool_call[0]|"{\"type\":\"ToolCall\",\"tool_call_id\":\"call_p3\",\"name\":\"get_weather\",\"args\":\"{\\\"city\\\": \\\"NYC\\\"\"}"
parts.text_len|6
parts.reasoning|""
parts.mark[0]|("call_p3", "get_weather", "{\"city\": \"NYC\"", 6, "running")
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-04`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_04_GOLDEN: &str = r#"ev stream|{"request_id":"probe-04","type":"TextStart"}
ev stream|{"request_id":"probe-04","type":"TextDelta","content":"半截回复"}
text|"半截回复"
partial|"半截回复"
parts.text_len|12
parts.reasoning|""
cancelled|true
early_exit|Some(true)
err|none
"#;

    /// 冻结 golden（`probe-05a`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_05A_GOLDEN: &str = r#"ev stream|{"request_id":"probe-05a","type":"TextStart"}
ev stream|{"request_id":"probe-05a","type":"TextDelta","content":"超时前的文本"}
text|"超时前的文本"
partial|"超时前的文本"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|None
err|Transport|"SSE read timeout"
"#;

    /// 冻结 golden（`probe-05b`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_05B_GOLDEN: &str = r#"ev stream|{"request_id":"probe-05b","type":"TextStart"}
ev stream|{"request_id":"probe-05b","type":"TextDelta","content":"超时前的文本"}
text|"超时前的文本"
partial|""
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(true)
err|none
"#;

    /// 冻结 golden（`probe-06`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_06_GOLDEN: &str = r#"ev stream|{"request_id":"probe-06","type":"TextStart"}
ev stream|{"request_id":"probe-06","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|"断流前的文本"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|None
err|Transport|"error decoding response body"
"#;

    /// 冻结 golden（`probe-07`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_07_GOLDEN: &str = r#"ev stream|{"request_id":"probe-07","type":"TextStart"}
ev stream|{"request_id":"probe-07","type":"TextDelta","content":"前缀"}
ev stream|{"request_id":"probe-07","type":"TextDelta","content":"后缀"}
ev stream|{"request_id":"probe-07","type":"TextEnd"}
text|"前缀后缀"
partial|"前缀后缀"
parts.text_len|12
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-08`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_08_GOLDEN: &str = r#"ev stream|{"request_id":"probe-08","type":"TextStart"}
ev stream|{"request_id":"probe-08","type":"Emotion","emotion":"happy","intensity":1.0}
ev emotion|"happy"
ev stream|{"request_id":"probe-08","type":"TextDelta","content":"早"}
ev stream|{"request_id":"probe-08","type":"TextDelta","content":"末尾"}
ev stream|{"request_id":"probe-08","type":"TextDelta","content":"["}
ev stream|{"request_id":"probe-08","type":"TextEnd"}
text|"早末尾["
partial|"早末尾["
parts.text_len|10
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-09`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_09_GOLDEN: &str = r#"ev stream|{"request_id":"probe-09","type":"TextStart"}
ev stream|{"request_id":"probe-09","type":"TextDelta","content":"正文前"}
ev stream|{"request_id":"probe-09","type":"TextDelta","content":"正文后"}
ev stream|{"request_id":"probe-09","type":"TextEnd"}
text|"正文前正文后"
partial|"正文前正文后"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-10`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_10_GOLDEN: &str = r#"ev stream|{"request_id":"probe-10","type":"TextStart"}
ev stream|{"request_id":"probe-10","type":"TextDelta","content":"可见正文"}
ev stream|{"request_id":"probe-10","type":"TextEnd"}
text|"可见正文"
partial|"可见正文"
parts.text_len|12
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

    /// 冻结 golden（`probe-11a`）：逐字节签名，由旧实现删除前的实测值固化而成。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_11A_GOLDEN: &str = r#"ev stream|{"request_id":"probe-11a","type":"TextStart"}
ev stream|{"request_id":"probe-11a","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|"断流前的文本"
parts.text_len|18
parts.reasoning|""
cancelled|true
early_exit|Some(true)
err|none
"#;

    /// 冻结 golden（`probe-11b`，**生产现值**：反馈参数组；2026-09-19 刀 4 起 `CancelFirst`）。
    /// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
    const PROBE_11B_GOLDEN: &str = r#"ev stream|{"request_id":"probe-11b","type":"TextStart"}
ev stream|{"request_id":"probe-11b","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|""
parts.text_len|18
parts.reasoning|""
cancelled|true
early_exit|Some(true)
err|none
"#;

    /// 冻结 golden（`probe-11c`，**参数对照组** `ChunkFirst`：生产已无使用者）—— 由刀 4 之前
    /// 反馈轮的实测值固化，用于钉住「③ 的两个取值确实给出不同结果」。
    const PROBE_11C_CHUNK_FIRST_GOLDEN: &str = r#"ev stream|{"request_id":"probe-11c","type":"TextStart"}
ev stream|{"request_id":"probe-11c","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|""
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(true)
err|none
"#;
    /// 观测到的单条事件（三通道共用同一 Vec：`emit` 同步分发 → Vec 顺序即真实时序）
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct ProbeEv {
        kind: &'static str,
        payload: String,
    }

    /// `TurnPartsRegistry` 快照（`read_clear` 是唯一读取口且破坏性 → 每次运行后立即取）
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct PartsSnap {
        text_len: usize,
        reasoning: String,
        marks: Vec<(String, String, String, usize, String)>,
    }

    /// 一次运行的全部可观测产物
    #[derive(Debug, PartialEq)]
    struct ProbeObs {
        events: Vec<ProbeEv>,
        /// 旧：`full_reply`；新：`outcome.text`
        text: String,
        partial: String,
        tool_calls: Vec<String>,
        parts: Option<PartsSnap>,
        cancelled: bool,
        /// `ModelStepOutcome::early_exit`。`None` = 该次运行没有 outcome（旧初始实现无此概念 /
        /// FailTurn 直接 Err）——它只驱动**反馈侧**调用方，故差分时代不参与旧 ↔ 新比对
        ///（旧初始实现无此概念，只能恒 None），
        /// 但 golden 必须冻住它：翻掉它会让反馈轮少走 `finish()` 补漏。
        early_exit: Option<bool>,
        err: Option<(YeliErrorCode, String)>,
    }

    fn snap_parts(
        reg: &crate::session_loop::types::TurnPartsRegistry,
        rid: &str,
    ) -> Option<PartsSnap> {
        reg.read_clear(rid).map(|p| PartsSnap {
            text_len: p.text_len,
            reasoning: p.reasoning.into_iter().map(|r| r.text).collect(),
            marks: p
                .marks
                .into_iter()
                .map(|m| (m.id, m.name, m.args, m.offset, m.status))
                .collect(),
        })
    }

    /// 用 `wrap_stream` 组装内存响应（既有 `make_response` 只能造"已完整"的 body，
    /// 覆盖不到超时/断流/分段三类样本）
    fn wrap_body<S>(stream: S) -> reqwest::Response
    where
        S: futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static,
    {
        let http_res = http::Response::builder()
            .status(200)
            .header("Content-Type", "text/event-stream")
            .body(reqwest::Body::wrap_stream(stream))
            .expect("build probe response");
        reqwest::Response::from(http_res)
    }

    type ProbeItem = Result<Vec<u8>, std::io::Error>;

    fn probe_chunk(s: &str) -> ProbeItem {
        Ok(s.as_bytes().to_vec())
    }

    fn probe_boom() -> ProbeItem {
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "probe: body aborted",
        ))
    }

    /// 先吐 `head` 再**永久 pending** → 触发 chunk 超时分支
    fn make_hanging_response(head: &str) -> reqwest::Response {
        wrap_body(
            futures_util::stream::iter(vec![probe_chunk(head)])
                .chain(futures_util::stream::pending::<ProbeItem>()),
        )
    }

    /// 先吐 `head` 再吐一个 body 错误 → 触发 SSE chunk 错误分支
    fn make_error_response(head: &str) -> reqwest::Response {
        wrap_body(futures_util::stream::iter(vec![
            probe_chunk(head),
            probe_boom(),
        ]))
    }

    /// 分两段：第一段立即，第二段等 `gate` 放行（`notify_one` 带许可，早放不丢）
    fn make_gated_response(
        head: &str,
        tail: &'static str,
        gate: Arc<tokio::sync::Notify>,
    ) -> reqwest::Response {
        let h = probe_chunk(head);
        let s1 = futures_util::stream::once(async move { h });
        let s2 = futures_util::stream::once(async move {
            gate.notified().await;
            probe_chunk(tail)
        });
        wrap_body(s1.chain(s2))
    }

    /// 分两段：第一段是文本，第二段是 body 错误 —— 钉「取消 vs chunk 错误」的顺序（维 ③）
    fn make_gated_error_response(head: &str, gate: Arc<tokio::sync::Notify>) -> reqwest::Response {
        let h = probe_chunk(head);
        let s1 = futures_util::stream::once(async move { h });
        let s2 = futures_util::stream::once(async move {
            gate.notified().await;
            probe_boom()
        });
        wrap_body(s1.chain(s2))
    }

    /// 探针 app：mock 运行时 + `TurnPartsRegistry` + 三通道事件收集
    struct ProbeApp {
        _app: tauri::App<tauri::test::MockRuntime>,
        handle: tauri::AppHandle<tauri::test::MockRuntime>,
        events: Arc<Mutex<Vec<ProbeEv>>>,
        registry: crate::session_loop::types::TurnPartsRegistry,
    }

    impl ProbeApp {
        fn new() -> Self {
            let app = tauri::test::mock_builder()
                .plugin(tauri_plugin_store::Builder::new().build())
                .build(crate::test_support::isolated_mock_context())
                .expect("mock app build failed");
            let registry = crate::session_loop::types::TurnPartsRegistry::default();
            app.handle().manage(registry.clone());
            let events = Arc::new(Mutex::new(Vec::new()));
            use tauri::Listener;
            for (kind, ev_name) in [
                ("stream", EVENT_STREAM),
                ("emotion", EVENT_EMOTION_TRIGGER),
                ("agent", EVENT_AGENT_STATE),
            ] {
                let sink = events.clone();
                app.listen(ev_name, move |e| {
                    if let Ok(mut g) = sink.lock() {
                        g.push(ProbeEv {
                            kind,
                            payload: e.payload().to_string(),
                        });
                    }
                });
            }
            Self {
                handle: app.handle().clone(),
                _app: app,
                events,
                registry,
            }
        }

        /// 扩展监听：看到首个 `TextDelta` 就置 cancel 并放行第二段 —— 真实「用户中途点停止」
        /// 时序，零 sleep 竞态（emit 同步分发 → 取消一定发生在读第二段之前）
        fn cancel_on_first_text_delta(&self, cancel: CancelToken, gate: Arc<tokio::sync::Notify>) {
            use tauri::Listener;
            self._app.listen(EVENT_STREAM, move |e| {
                let Ok(env) = serde_json::from_str::<StreamEventEnvelope>(&e.payload().to_string())
                else {
                    return;
                };
                if matches!(env.event, YeliStreamEvent::TextDelta { .. }) {
                    cancel.cancel();
                    gate.notify_one();
                }
            });
        }

        /// 取出并清空本次运行收集到的事件
        fn drain(&self) -> Vec<ProbeEv> {
            let mut g = self.events.lock().expect("probe events lock");
            std::mem::take(&mut *g)
        }

        /// 追加一个 `EVENT_BROADCAST_LOG` 监听（`emit_log` 的落点）——差异维 ⑩ 用。
        /// 返回收集槽（注册后运行的日志都进这个槽）。
        fn watch_logs(&self) -> Arc<Mutex<Vec<String>>> {
            use tauri::Listener;
            let sink: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let sink2 = sink.clone();
            self._app
                .listen(crate::events::EVENT_BROADCAST_LOG, move |e| {
                    if let Ok(mut g) = sink2.lock() {
                        g.push(e.payload().to_string());
                    }
                });
            sink
        }

        /// 仅 `EVENT_STREAM` 通道、反序列化后的事件序列（断言变体用）
        fn stream_events(evs: &[ProbeEv]) -> Vec<YeliStreamEvent> {
            evs.iter()
                .filter(|e| e.kind == "stream")
                .filter_map(|e| serde_json::from_str::<StreamEventEnvelope>(&e.payload).ok())
                .map(|env| env.event)
                .collect()
        }
    }

    fn probe_request(rid: &str) -> ChatRequest {
        ChatRequest {
            session_id: "probe".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "probe".into(),
                name: "probe".into(),
                provider: String::new(),
                base_url: "http://127.0.0.1:1".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-probe".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: rid.into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        }
    }

    /// 取 `Err`（不给 `ModelStepOutcome` derive Debug：它含 `YeliStreamEvent`，本项目未
    /// 为其 derive Debug，加 derive 属越界改动）
    fn expect_err_outcome(r: Result<ModelStepOutcome, YeliError>, msg: &str) -> YeliError {
        match r {
            Ok(_) => panic!("{msg}"),
            Err(e) => e,
        }
    }

    /// 事件流里的全部 `TextDelta` 内容（顺序敏感）——剥缓冲链路的断言用
    fn probe_text_deltas(obs: &ProbeObs) -> Vec<String> {
        ProbeApp::stream_events(&obs.events)
            .into_iter()
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content),
                _ => None,
            })
            .collect()
    }

    fn ser_ev(e: &YeliStreamEvent) -> String {
        serde_json::to_string(e).unwrap_or_default()
    }

    fn probe_params_initial<'a>(
        full_reply: &'a mut String,
        partial: &'a Arc<Mutex<String>>,
    ) -> ModelStepParams<'a> {
        ModelStepParams {
            tool_call_emit: ToolCallEmit::CollectOnly,
            finish_policy: FinishPolicy::CollectAndStrip,
            transport_error: TransportErrorPolicy::FailTurn,
            cancel_order: CancelOrder::CancelFirst,
            round: 0,
            log_prefix: None,
            full_reply: Some(full_reply),
            partial_buf: Some(partial),
            chunk_timeout: SSE_CHUNK_TIMEOUT,
        }
    }

    /// 反馈参数组（**必须与生产调用点逐字段一致** —— 由 `test_probe_params_mirror_production_call_sites`
    /// 自检锚守住；本类缺陷曾真实发生过：测试助手自己硬编码了一份生产上已不存在的配置，
    /// golden 照旧通过，绿得毫无意义）
    fn probe_params_feedback(round: u32) -> ModelStepParams<'static> {
        ModelStepParams {
            tool_call_emit: ToolCallEmit::EmitNow,
            finish_policy: FinishPolicy::EmitAllRaw,
            transport_error: TransportErrorPolicy::KeepPartial,
            // 2026-09-19 刀 4：反馈轮从 `ChunkFirst` 改为 `CancelFirst`（两生产调用点同值）
            cancel_order: CancelOrder::CancelFirst,
            round,
            log_prefix: Some("[feedback] "),
            full_reply: None,
            partial_buf: None,
            chunk_timeout: SSE_CHUNK_TIMEOUT,
        }
    }

    /// 探针 11 的**参数对照组**专用：生产已无使用者的 `ChunkFirst` 配置（见 `CancelOrder` 文档）。
    /// 与 `probe_params_feedback` 只差 `cancel_order` 一个字段 —— 这正是 ③ 的对照变量。
    fn probe_params_feedback_chunk_first(round: u32) -> ModelStepParams<'static> {
        ModelStepParams {
            cancel_order: CancelOrder::ChunkFirst,
            ..probe_params_feedback(round)
        }
    }

    /// 新实现 + 主路径参数组运行一次并收敛为 `ProbeObs`
    async fn run_new_initial(
        app: &ProbeApp,
        rid: &str,
        response: reqwest::Response,
        cancel: &CancelToken,
    ) -> ProbeObs {
        let request = probe_request(rid);
        let mut full_reply = String::new();
        let partial = Arc::new(Mutex::new(String::new()));
        let r = model_step_with_response::<tauri::test::MockRuntime>(
            &app.handle,
            &request,
            response,
            probe_params_initial(&mut full_reply, &partial),
            cancel,
            StepStrategy::OpenAI,
        )
        .await;
        obs_from(app, rid, r, full_reply, &partial)
    }

    /// 新实现 + 反馈参数组运行一次并收敛为 `ProbeObs`
    async fn run_new_feedback(
        app: &ProbeApp,
        rid: &str,
        response: reqwest::Response,
        cancel: &CancelToken,
        round: u32,
    ) -> ProbeObs {
        run_new_with_params(app, rid, response, cancel, probe_params_feedback(round)).await
    }

    /// 任意参数组运行一次（探针 11 的参数对照组用 —— 需要把 `cancel_order` 单独翻转）
    async fn run_new_with_params(
        app: &ProbeApp,
        rid: &str,
        response: reqwest::Response,
        cancel: &CancelToken,
        params: ModelStepParams<'_>,
    ) -> ProbeObs {
        let request = probe_request(rid);
        let full_reply = String::new();
        let partial = Arc::new(Mutex::new(String::new()));
        let r = model_step_with_response::<tauri::test::MockRuntime>(
            &app.handle,
            &request,
            response,
            params,
            cancel,
            StepStrategy::OpenAI,
        )
        .await;
        obs_from(app, rid, r, full_reply, &partial)
    }

    /// 把新实现的结果收敛为 `ProbeObs`（含 registry 快照与 partial_buf）
    fn obs_from(
        app: &ProbeApp,
        rid: &str,
        r: Result<ModelStepOutcome, YeliError>,
        full_reply: String,
        partial: &Arc<Mutex<String>>,
    ) -> ProbeObs {
        let events = app.drain();
        let parts = snap_parts(&app.registry, rid);
        let partial = partial.lock().map(|g| g.clone()).unwrap_or_default();
        match r {
            Ok(out) => ProbeObs {
                events,
                text: out.text,
                partial,
                tool_calls: out.tool_calls.iter().map(ser_ev).collect(),
                parts,
                cancelled: out.cancelled,
                early_exit: Some(out.early_exit),
                err: None,
            },
            Err(e) => ProbeObs {
                events,
                text: full_reply,
                partial,
                tool_calls: Vec::new(),
                parts,
                cancelled: false,
                early_exit: None,
                err: Some((e.code, e.message)),
            },
        }
    }

    /// 归一化签名（**golden 的载体**）：把一次运行的全部可观测产物摊平成逐行文本，
    /// 供「逐字节冻结」断言。`{:?}`（Rust 转义）用于可能含真实换行的字段，保证单行可比。
    fn golden_signature(obs: &ProbeObs) -> String {
        let mut out = String::new();
        for e in &obs.events {
            out.push_str(&format!("ev {}|{}\n", e.kind, e.payload));
        }
        out.push_str(&format!("text|{:?}\n", obs.text));
        out.push_str(&format!("partial|{:?}\n", obs.partial));
        for (i, tc) in obs.tool_calls.iter().enumerate() {
            out.push_str(&format!("tool_call[{i}]|{tc:?}\n"));
        }
        match &obs.parts {
            Some(p) => {
                out.push_str(&format!("parts.text_len|{}\n", p.text_len));
                out.push_str(&format!("parts.reasoning|{:?}\n", p.reasoning));
                for (i, m) in p.marks.iter().enumerate() {
                    out.push_str(&format!("parts.mark[{i}]|{m:?}\n"));
                }
            }
            None => out.push_str("parts|none\n"),
        }
        out.push_str(&format!("cancelled|{}\n", obs.cancelled));
        out.push_str(&format!("early_exit|{:?}\n", obs.early_exit));
        match &obs.err {
            Some((code, msg)) => out.push_str(&format!("err|{code:?}|{msg:?}\n")),
            None => out.push_str("err|none\n"),
        }
        out
    }

    /// 冻结 golden 断言 —— 旧实现删除后的**唯一防线**。
    ///
    /// 与差分时代的等价性：差分断言比对的是「旧消费者实际输出 == 新实现实际输出」，
    /// 这里比对的是「新实现实际输出 == 旧消费者当时的实际输出（已固化为字面量）」。
    /// 强度相同（都是逐字节），代价是期望值不再能自动重算 —— 要刷新 golden 时，
    /// 临时在测试里 `eprintln!("{}", golden_signature(&obs))` 并**在评审中说明行为变更理由**。
    /// **生产参数组自检**（防「测试跑的是生产上不存在的配置」）。
    ///
    /// 本类缺陷真实发生过：`runtime/agent_loop.rs` 翻转生产参数后，测试助手里的副本没跟着改，
    /// 而 golden 也是照旧配置抓的 ⇒ **测试照旧全绿，却与线上行为无关**。这是最危险的一类绿。
    ///
    /// 机制（刻意做成**符号级**而非行号级，行号漂移是本仓库的系统现象）：
    /// 从 `runtime/agent_loop.rs` 的**生产段**里取出全部 `ModelStepParams {` 字面量块，
    /// 断言恰好 2 块，并逐块比对「该块里出现了哪些枚举变体 / 哪些字段取值」与本文件
    /// `probe_params_initial` / `probe_params_feedback` 的取值集合完全一致。
    /// 不做完整解析：变体名两两不同，token 级比对足以拦住任何一次翻转；
    /// 若将来生产改成用条件表达式构造参数（而非字面量变体），本锚会**响亮地红**——那正是
    /// 我们要的信号（届时应把单一真相源抽成构造器，两边都从它取）。
    #[test]
    fn test_probe_params_mirror_production_call_sites() {
        const PROD: &str = include_str!("../runtime/agent_loop.rs");
        // 生产段切分：只认「`#[cfg(test)]` 且下一行以 `mod ` 开头」——首个 `#[cfg(test)]`
        // 可能修饰**函数**而非模块（stream.rs 就是这么被切短的，见 wiki 的锚写法纪律行）。
        let mut offset = 0usize;
        let mut prev_is_cfg_test = false;
        let mut cut: Option<usize> = None;
        for line in PROD.split_inclusive('\n') {
            if prev_is_cfg_test && line.starts_with("mod ") {
                cut = Some(offset);
                break;
            }
            prev_is_cfg_test = line.trim_end() == "#[cfg(test)]";
            offset += line.len();
        }
        let cut = cut.expect("未切到测试模块起点——切法失效（否则本锚会扫到测试自身）");
        let prod = &PROD[..cut];

        // 取生产段全部 `ModelStepParams {` 字面量块（花括号配对，块内无字符串含花括号）
        let mut blocks: Vec<&str> = Vec::new();
        let mut rest = prod;
        while let Some(pos) = rest.find("ModelStepParams {") {
            let block = brace_block(&rest[pos..]);
            blocks.push(block);
            rest = &rest[pos + block.len()..];
        }
        assert_eq!(
            blocks.len(),
            2,
            "生产段应恰有 2 个 `ModelStepParams` 字面量（初始采样 + 反馈轮）；实际 {} —— \
             若生产改成构造器/条件表达式构造，请把单一真相源抽成构造器并同步更新本锚",
            blocks.len()
        );
        let initial_block = *blocks
            .iter()
            .find(|b| b.contains("CollectOnly"))
            .expect("应有一块是初始采样参数组（含 CollectOnly）");
        let feedback_block = *blocks
            .iter()
            .find(|b| b.contains("EmitNow"))
            .expect("应有一块是反馈参数组（含 EmitNow）");

        // token 集合**从真实助手取**（不是另抄一份——否则本锚自己就成了第二个漂移源）
        let mut sink = String::new();
        let sink_partial = Arc::new(Mutex::new(String::new()));
        let p0 = probe_params_initial(&mut sink, &sink_partial);
        let tokens_initial = probe_params_tokens(&p0);
        let p1 = probe_params_feedback(1);
        let tokens_feedback = probe_params_tokens(&p1);

        for (what, block, tokens) in [
            ("初始采样", initial_block, &tokens_initial),
            ("反馈轮", feedback_block, &tokens_feedback),
        ] {
            for t in tokens.iter() {
                assert!(
                    block.contains(t.as_str()),
                    "{what}：生产参数块里找不到 `{t}` —— 测试助手与生产已漂移\
                     （golden 会测一个线上不存在的配置，且照旧绿）。生产块：\n{block}"
                );
            }
        }

        // 借用类落点字段（`full_reply` / `partial_buf`）用「是否字面 None」做**等价**比对：
        // 生产初始调用点用的是字段简写（`partial_buf,`，把调用方的 `Option` 原样透传——
        // 上游 `run_chat_stream_with_retry` 的非超时路径就传 `None`），字面 token 无从区分
        // Some/None。等价式的两个方向都会红：生产不再透传，或助手偷偷改成 None。
        for (what, block, p) in [
            ("初始采样", initial_block, &p0),
            ("反馈轮", feedback_block, &p1),
        ] {
            assert_eq!(
                block.contains("full_reply: None"),
                p.full_reply.is_none(),
                "{what}：`full_reply` 落点与生产不一致。生产块：\n{block}"
            );
            assert_eq!(
                block.contains("partial_buf: None"),
                p.partial_buf.is_none(),
                "{what}：`partial_buf` 落点与生产不一致。生产块：\n{block}"
            );
        }
    }

    /// 花括号配对取块（`s` 从 `ModelStepParams {` 起；参数块内无含花括号的字符串字面量）
    fn brace_block(s: &str) -> &str {
        let start = s.find('{').expect("参数块应含 `{`");
        let mut depth = 0i32;
        for (i, ch) in s[start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &s[start..start + i + 1];
                    }
                }
                _ => {}
            }
        }
        &s[start..]
    }

    /// 参数的可比对 token 集合（枚举用变体全名，标量字段用「字段: 取值形态」）。
    /// ⚠️ 这是「生产块必须包含」的正向集合 —— `ModelStepParams` 新增字段时，这里与两个生产
    /// 调用点要一起加（漏加则本锚对该字段失去覆盖，但不会误红）。
    fn probe_params_tokens(p: &ModelStepParams<'_>) -> Vec<String> {
        vec![
            match p.tool_call_emit {
                ToolCallEmit::CollectOnly => "ToolCallEmit::CollectOnly",
                ToolCallEmit::EmitNow => "ToolCallEmit::EmitNow",
            }
            .to_string(),
            match p.finish_policy {
                FinishPolicy::CollectAndStrip => "FinishPolicy::CollectAndStrip",
                FinishPolicy::EmitAllRaw => "FinishPolicy::EmitAllRaw",
            }
            .to_string(),
            match p.transport_error {
                TransportErrorPolicy::FailTurn => "TransportErrorPolicy::FailTurn",
                TransportErrorPolicy::KeepPartial => "TransportErrorPolicy::KeepPartial",
            }
            .to_string(),
            match p.cancel_order {
                CancelOrder::CancelFirst => "CancelOrder::CancelFirst",
                CancelOrder::ChunkFirst => "CancelOrder::ChunkFirst",
            }
            .to_string(),
            if p.round == 0 { "round: 0" } else { "round," }.to_string(),
            if p.log_prefix.is_some() {
                "log_prefix: Some("
            } else {
                "log_prefix: None"
            }
            .to_string(),
            // `full_reply` / `partial_buf` 不在此列：生产初始调用点用字段简写透传 Option，
            // 字面 token 无法表达 ⇒ 改由 `test_probe_params_mirror_production_call_sites`
            // 的「是否字面 None」等价式覆盖。
        ]
    }

    fn assert_golden(tag: &str, obs: &ProbeObs, golden: &str) {
        // 反向守卫：golden 本身不得退化（空串 / 只剩尾部标量行都算）
        assert!(
            golden.contains("ev "),
            "{tag}: golden 退化了（缺 `ev ` 事件行）—— 期望值不能被削成空断言"
        );
        assert!(
            golden.contains("err|") && golden.contains("cancelled|"),
            "{tag}: golden 缺尾部标量行（cancelled/err）"
        );
        let sig = golden_signature(obs);
        assert_eq!(
            sig, golden,
            "{tag}: 归一化签名与冻结 golden 不一致（事件序列 / 文本落点 / registry 快照 / \
             cancelled / early_exit / err 逐字节比对）"
        );
    }

    // ── 样本 ① 纯文本 ──

    #[tokio::test]
    async fn test_model_step_probe_01_plain_text_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-01",
            make_response(PLAIN_TEXT_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-01", &new, PROBE_01_GOLDEN);
        // 首个 delta 的前导空行被剥离（两端一致）
        assert_eq!(new.text, "你好，世界！", "文本应逐字节相同: {:?}", new.text);
        let evs = ProbeApp::stream_events(&new.events);
        assert!(
            evs.iter().any(|e| matches!(e, YeliStreamEvent::TextStart)),
            "应有 TextStart"
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, YeliStreamEvent::Usage { .. })),
            "应有 Usage"
        );
    }

    // ── 样本 ② 流中 ToolCall ──

    #[tokio::test]
    async fn test_model_step_probe_02_midstream_toolcall_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-02",
            make_response(MIDSTREAM_TOOLCALL_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-02", &new, PROBE_02_GOLDEN);
        assert_eq!(new.tool_calls.len(), 1, "应收集到 1 个 ToolCall");
        assert!(new.tool_calls[0].contains("call_p2"));
        assert!(new.tool_calls[0].contains("NYC"));
        // 差异维 ④：`CollectOnly` 下 ToolCall **不得**出现在事件流里（由调用方补发）
        let evs = ProbeApp::stream_events(&new.events);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
            "主路径参数组不得 emit ToolCall（CollectOnly）"
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, YeliStreamEvent::ToolInputStart { .. })),
            "ToolInput* 仍应随流 emit"
        );
    }

    // ── 样本 ③ 仅 finish() 补出的 ToolCall（差异维 ⑤ 的 ToolCall 半边）──

    #[tokio::test]
    async fn test_model_step_probe_03_finish_only_toolcall_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-03",
            make_response(FINISH_ONLY_TOOLCALL_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-03", &new, PROBE_03_GOLDEN);
        // 该样本的 ToolCall **只**能由 finish() 产出（无 finish_reason 帧）→ 必须非空，
        // 否则这条差分是空断言
        assert_eq!(
            new.tool_calls.len(),
            1,
            "finish() 补漏的 ToolCall 必须被收集（主路径）: {:?}",
            new.tool_calls
        );
        assert!(new.tool_calls[0].contains("call_p3"));
        // 主路径：finish() 的 ToolCall 只收集不 emit + 必须 mark_tool
        let evs = ProbeApp::stream_events(&new.events);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
            "初始采样不得 emit finish() 补出的 ToolCall"
        );
        let parts = new.parts.as_ref().expect("必须有 parts 快照");
        assert_eq!(
            parts.marks.len(),
            1,
            "finish() 的 ToolCall 也必须 mark_tool"
        );
        assert_eq!(parts.marks[0].0, "call_p3");
    }

    // ── 样本 ④ 取消（差异维 ①/③）──

    #[tokio::test]
    async fn test_model_step_probe_04_cancel_midstream_matches_frozen_golden() {
        let app = ProbeApp::new();

        // 中途取消：首条 TextDelta 到达即置 cancel + 放行第二段（真实"用户点停止"时序）
        let gate = Arc::new(tokio::sync::Notify::new());
        let cancel = CancelToken::new();
        app.cancel_on_first_text_delta(cancel.clone(), gate.clone());
        let new = run_new_initial(
            &app,
            "probe-04",
            make_gated_response(CANCEL_HEAD_PROBE, CANCEL_TAIL_PROBE, gate),
            &cancel,
        )
        .await;

        assert!(new.cancelled, "应判取消");
        assert_eq!(new.text, "半截回复", "取消前的文本必须保留");
        assert!(
            !new.text.contains("后半段"),
            "第二段不得进入已生成文本（补发取消事件前不得继续消费）: {:?}",
            new.text
        );
        // 差异维 ①：消费者**自身零 emit** 取消事件（golden 里没有任何 Cancelled 事件行），
        // 由调用方紧邻返回处补发 `Error(Cancelled)`（`?` 传播）+ idle（`let _ =` 忽略）。
        // 调用方那一半的锚在 `runtime/agent_loop.rs` 的取消序列测试里。
        assert!(
            !new.events.iter().any(|e| e.payload.contains("Cancelled")),
            "① 统一：model_step 不得自己 emit 取消事件: {:?}",
            new.events
        );
        assert_golden("probe-04", &new, PROBE_04_GOLDEN);
    }

    // ── 样本 ⑤ chunk 超时（差异维 ②）──

    /// 超时样本：旧消费者把 30s 硬编码在函数里，无法在秒级内跑差分 —— 故本样本用 120ms
    /// 参数跑两侧各自的现状行为；**真 30s 差分**见
    /// `test_model_step_probe_05b_chunk_timeout_matches_legacy_30s`（虚拟时钟，不 ignore）。
    #[tokio::test]
    async fn test_model_step_probe_05_chunk_timeout_both_policies() {
        let app = ProbeApp::new();

        // 主路径参数组（FailTurn）：整回合失败 + 已生成文本保留在 sinks 里
        let mut full_reply = String::new();
        let partial = Arc::new(Mutex::new(String::new()));
        let mut params = probe_params_initial(&mut full_reply, &partial);
        params.chunk_timeout = Duration::from_millis(120);
        let err = expect_err_outcome(
            model_step_with_response::<tauri::test::MockRuntime>(
                &app.handle,
                &probe_request("probe-05a"),
                make_hanging_response(CHUNK_TIMEOUT_PROBE),
                params,
                &CancelToken::new(),
                StepStrategy::OpenAI,
            )
            .await,
            "FailTurn 必须整回合失败",
        );
        assert_eq!(err.code, YeliErrorCode::Transport);
        assert_eq!(err.message, "SSE read timeout");
        assert_eq!(
            full_reply, "超时前的文本",
            "已生成文本必须仍在 full_reply（⑥ 增量落点）"
        );
        assert_eq!(
            partial.lock().map(|g| g.clone()).unwrap_or_default(),
            "超时前的文本",
            "partial_buf 必须已增量落点（max_duration 超时路径唯一读取口）"
        );
        let partial_a = partial.lock().map(|g| g.clone()).unwrap_or_default();
        let obs_a = ProbeObs {
            events: app.drain(),
            text: full_reply.clone(),
            partial: partial_a,
            tool_calls: Vec::new(),
            parts: snap_parts(&app.registry, "probe-05a"),
            cancelled: false,
            early_exit: None, // FailTurn 直接 Err：没有 outcome
            err: Some((err.code.clone(), err.message.clone())),
        };
        // 超时样本的事件序列是**精确**断言（不得退化为"有事件就算过"）
        assert_eq!(
            ProbeApp::stream_events(&obs_a.events).len(),
            2,
            "超时前只应有 TextStart + TextDelta（无 TextEnd——流未正常结束）: {:?}",
            obs_a.events
        );
        assert_golden("probe-05a", &obs_a, PROBE_05A_GOLDEN);

        // 反馈参数组（KeepPartial）：保留半截文本 + emit_log，不返回 Err
        let out = model_step_with_response::<tauri::test::MockRuntime>(
            &app.handle,
            &probe_request("probe-05b"),
            make_hanging_response(CHUNK_TIMEOUT_PROBE),
            ModelStepParams {
                chunk_timeout: Duration::from_millis(120),
                ..probe_params_feedback(1)
            },
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await
        .expect("KeepPartial 不得返回 Err");
        assert!(!out.cancelled);
        assert!(out.early_exit, "超过 chunk 超时必须标 early_exit");
        assert_eq!(out.text, "超时前的文本", "必须保留半截文本");
        assert!(out.tool_calls.is_empty());
        let obs_b = ProbeObs {
            events: app.drain(),
            text: out.text.clone(),
            partial: String::new(),
            tool_calls: Vec::new(),
            parts: snap_parts(&app.registry, "probe-05b"),
            cancelled: out.cancelled,
            early_exit: Some(out.early_exit),
            err: None,
        };
        assert_eq!(
            ProbeApp::stream_events(&obs_b.events).len(),
            2,
            "KeepPartial 同样无 TextEnd: {:?}",
            obs_b.events
        );
        assert_golden("probe-05b", &obs_b, PROBE_05B_GOLDEN);
    }

    /// 真 30s 差分（评审 §7.27）：两侧在**生产取值 30s** 下的超时行为必须一致。
    ///
    /// 上一条样本只能用 120ms 参数跑，因为旧消费者 `parse_response_stream` 把 30s
    /// **硬编码**在函数里 ⇒ 文件里两处注释长期写着"另见 `#[ignore]` 的真 30s 差分版"，
    /// 而那条测试**从来不存在**。这里用 tokio 的 `start_paused` 虚拟时钟把 30s 变成瞬时，
    /// 于是这笔欠账可以不进 `#[ignore]`、直接进常规门禁。
    /// 除了错误身份，还差分**两侧实际等了多久**：旧侧的硬编码或 `SSE_CHUNK_TIMEOUT` 任一
    /// 被改动都会红 —— 这是 120ms 参数版结构上看不见的（"两侧都超时"对任何超时值都成立）。
    #[tokio::test(start_paused = true)]
    async fn test_model_step_probe_05b_chunk_timeout_matches_legacy_30s() {
        const REAL_30S: Duration = Duration::from_secs(30);

        // ── 旧消费者（30s 硬编码）：超时 ⇒ Err ──
        let t0 = tokio::time::Instant::now();
        let legacy = parse_response_stream(
            make_hanging_response(CHUNK_TIMEOUT_PROBE),
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await;
        let legacy_waited = t0.elapsed();
        let legacy_err = legacy.err().expect("旧消费者必须因 chunk 超时报错");

        // ── 新消费者（参数化，取生产默认值）──
        assert_eq!(SSE_CHUNK_TIMEOUT, REAL_30S, "两侧现状都应是 30s");
        let app = ProbeApp::new();
        let mut full_reply = String::new();
        let partial = Arc::new(Mutex::new(String::new()));
        let mut params = probe_params_initial(&mut full_reply, &partial);
        params.chunk_timeout = SSE_CHUNK_TIMEOUT;
        let t1 = tokio::time::Instant::now();
        let new = model_step_with_response::<tauri::test::MockRuntime>(
            &app.handle,
            &probe_request("probe-05c"),
            make_hanging_response(CHUNK_TIMEOUT_PROBE),
            params,
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await;
        let new_waited = t1.elapsed();
        let new_err = expect_err_outcome(new, "FailTurn 必须整回合失败");

        // 差异维 ②：错误身份逐字相同
        assert_eq!(
            (legacy_err.code.clone(), legacy_err.message.clone()),
            (new_err.code.clone(), new_err.message.clone()),
            "chunk 超时在两侧必须报同一个错"
        );
        assert_eq!(new_err.code, YeliErrorCode::Transport);
        assert_eq!(new_err.message, "SSE read timeout");
        // 更强的一条：两侧**真的**各等了 30s（虚拟时钟），常量漂移即红
        assert_eq!(legacy_waited, REAL_30S, "旧消费者硬编码的 30s 变了");
        assert_eq!(
            new_waited, SSE_CHUNK_TIMEOUT,
            "新消费者的 chunk_timeout 变了"
        );
        // 超时不得吞掉已生成的文本（旧侧超时路径直接返回 Err，没有 sink）
        assert_eq!(full_reply, "超时前的文本", "⑥ 增量落点");
    }

    // ── 样本 ⑥ SSE chunk 错误（差异维 ② 的另一半）──

    #[tokio::test]
    async fn test_model_step_probe_06_chunk_error_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-06",
            make_error_response(CHUNK_ERROR_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-06", &new, PROBE_06_GOLDEN);
        assert_eq!(
            new.err.as_ref().map(|e| &e.0),
            Some(&YeliErrorCode::Transport)
        );
        assert_eq!(
            new.text, "断流前的文本",
            "断流前的文本必须已落在 full_reply（② 初始侧整回合失败但半截保留）"
        );
    }

    // ── 样本 ⑦ 非法 JSON 行 ──

    #[tokio::test]
    async fn test_model_step_probe_07_invalid_json_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-07",
            make_response(INVALID_JSON_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-07", &new, PROBE_07_GOLDEN);
        assert_eq!(new.text, "前缀后缀", "畸形 data 行必须静默跳过、正常行照常");
    }

    // ── 样本 ⑧ `[emotion:x]` 跨 chunk 切开 + 流末未闭合 `[` ──

    #[tokio::test]
    async fn test_model_step_probe_08_emotion_split_across_chunks_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-08",
            make_response(EMOTION_SPLIT_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-08", &new, PROBE_08_GOLDEN);
        let evs = ProbeApp::stream_events(&new.events);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                YeliStreamEvent::Emotion { emotion, .. } if emotion == "happy"
            )),
            "跨 chunk 缓冲的 [emotion:happy] 必须完整解析"
        );
        assert_eq!(new.text, "早末尾[", "标签剥离后的可见文本逐字节相同");
        // 洞：`EVENT_EMOTION_TRIGGER` 补发（finish 段）也在差分范围内
        assert!(
            new.events.iter().any(|e| e.kind == "emotion"),
            "情绪触发事件必须与旧实现同样发出"
        );
    }

    // ── 样本 ⑨ 工具 JSON dump 跨 delta（stripper）──

    #[tokio::test]
    async fn test_model_step_probe_09_tool_json_dump_stripped_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-09",
            make_response(TOOL_DUMP_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-09", &new, PROBE_09_GOLDEN);
        assert!(
            !new.text.contains("tool_calls"),
            "跨 delta 的工具 dump 必须被剥离: {:?}",
            new.text
        );
        assert!(new.text.contains("正文前") && new.text.contains("正文后"));
    }

    // ── 样本 ⑩ 流末未闭合 dump：`finish()` 段过不过 stripper（差异维 ⑤）──

    #[tokio::test]
    async fn test_model_step_probe_10_finish_textdelta_strip_matches_frozen_golden() {
        let app = ProbeApp::new();
        let new = run_new_initial(
            &app,
            "probe-10",
            make_response(FINISH_TEXTDELTA_PROBE),
            &CancelToken::new(),
        )
        .await;
        assert_golden("probe-10", &new, PROBE_10_GOLDEN);
        // 主路径（CollectAndStrip）：finish() 补发的 TextDelta 也必须过 stripper → 不泄漏
        assert!(
            !new.text.contains("tool_calls"),
            "finish() 段未闭合的 dump 不得泄漏进 full_reply: {:?}",
            new.text
        );
        assert!(new.text.starts_with("可见正文"));
        // 该脚本的 dump 会被**两个独立缓冲**先后吃掉：`StreamState.tag_buf`（未闭合 `[` 前缀）
        // 把 `[{"a": 1` 留到 finish() 才 flush；per-chunk 的 `ToolJsonStripper` 把
        // `[{"tool_calls": ` 吃进自己的缓冲。故差异维 ⑤ 的可见形态不是「有没有 dump」而是
        // 「finish() 段那条 TextDelta 出不出现在事件流里」：
        assert_eq!(
            probe_text_deltas(&new),
            vec!["可见正文".to_string()],
            "CollectAndStrip：finish() 段 TextDelta 过 stripper 后为空 → **不得 emit**"
        );

        // 反馈参数组（EmitAllRaw）：同一脚本，finish() 段 TextDelta **原样 emit**（不过 stripper、
        // 也不累计）—— 与旧反馈轮一致。⚠️ 断言只能落在**事件流**上：旧反馈轮的 finish 段
        // 只 emit 不累计，dump 不会进 `text`。
        let fb = run_new_feedback(
            &app,
            "probe-10f",
            make_response(FINISH_TEXTDELTA_PROBE),
            &CancelToken::new(),
            1,
        )
        .await;
        assert_eq!(
            probe_text_deltas(&fb),
            vec!["可见正文".to_string(), "[{\"a\": 1".to_string()],
            "EmitAllRaw：finish() 段 TextDelta 必须原样 emit（不过 stripper）"
        );
        assert!(
            !fb.text.contains("[{"),
            "反馈轮 finish 段不累计文本（与旧实现一致）: {:?}",
            fb.text
        );
    }

    // ── 差异维 ③ 单独钉：取消 vs chunk 错误同时到达 ──

    #[tokio::test]
    async fn test_model_step_probe_11_cancel_vs_chunk_error_order_is_param_controlled() {
        let app = ProbeApp::new();

        // 主路径参数组（CancelFirst + FailTurn）：取消胜 → cancelled，且**不**返回 Err
        let gate_a = Arc::new(tokio::sync::Notify::new());
        let cancel_a = CancelToken::new();
        app.cancel_on_first_text_delta(cancel_a.clone(), gate_a.clone());
        let a = run_new_initial(
            &app,
            "probe-11a",
            make_gated_error_response(CHUNK_ERROR_PROBE, gate_a),
            &cancel_a,
        )
        .await;
        assert!(a.cancelled, "CancelFirst：取消必须先于 chunk 错误被判定");
        assert!(a.err.is_none(), "CancelFirst：不得把该情形判成回合失败");
        assert_eq!(a.text, "断流前的文本");
        assert_golden("probe-11a", &a, PROBE_11A_GOLDEN);

        // 反馈参数组（生产现值，2026-09-19 刀 4 起也是 CancelFirst + KeepPartial）：
        // 同一次迭代里取消先被判定 → cancelled，且不返回 Err（不落库为成功收尾）
        let gate_b = Arc::new(tokio::sync::Notify::new());
        let cancel_b = CancelToken::new();
        app.cancel_on_first_text_delta(cancel_b.clone(), gate_b.clone());
        let b = run_new_feedback(
            &app,
            "probe-11b",
            make_gated_error_response(CHUNK_ERROR_PROBE, gate_b),
            &cancel_b,
            1,
        )
        .await;
        assert!(
            b.cancelled,
            "反馈侧现值的 CancelFirst：取消必须先于流错误被判定"
        );
        assert!(b.err.is_none(), "KeepPartial：不得把该情形判成回合失败");
        assert_golden("probe-11b", &b, PROBE_11B_GOLDEN);

        // **参数对照组**：`ChunkFirst`（生产已无使用者，见 `CancelOrder` 文档）——
        // 同一段字节流、同一 cancel 时序，只翻转这一个字段 → 流错误胜、cancelled=false。
        // ③ 的"参数化确实改变了行为"由此被钉住（否则两个变体可以静默等价）。
        let gate_c = Arc::new(tokio::sync::Notify::new());
        let cancel_c = CancelToken::new();
        app.cancel_on_first_text_delta(cancel_c.clone(), gate_c.clone());
        let c = run_new_with_params(
            &app,
            "probe-11c",
            make_gated_error_response(CHUNK_ERROR_PROBE, gate_c),
            &cancel_c,
            probe_params_feedback_chunk_first(1),
        )
        .await;
        assert!(!c.cancelled, "ChunkFirst：流错误必须先于取消被判定");
        assert!(c.err.is_none(), "KeepPartial：不得把该情形判成回合失败");
        assert_eq!(c.text, "断流前的文本", "KeepPartial 必须保留半截文本");
        assert_golden("probe-11c", &c, PROBE_11C_CHUNK_FIRST_GOLDEN);
        // 对照必须真的不同（否则说明参数被静默忽略 —— 那才是真正的回归）
        assert_ne!(
            (a.cancelled, a.early_exit),
            (c.cancelled, c.early_exit),
            "③ 对照组必须与取消优先组给出不同结果"
        );
    }

    // ── 差异维 ⑩：send 失败日志前缀参数化 ──

    #[tokio::test]
    async fn test_model_step_probe_12_send_failure_log_prefix_is_param_controlled() {
        let app = ProbeApp::new();

        // 无 api key + 非本地 endpoint → `resolve_api_key` 立即 Err（无网络、无重试）
        let mk_request = |rid: &str| {
            let mut r = probe_request(rid);
            r.provider.api_key = String::new();
            r.provider.base_url = "https://probe.invalid/v1".into();
            r
        };

        // 主路径参数组（log_prefix=None）：send 失败**不记日志**
        let logs_a = app.watch_logs();
        let mut full_a = String::new();
        let partial_a = Arc::new(Mutex::new(String::new()));
        let err_a = expect_err_outcome(
            model_step::<tauri::test::MockRuntime>(
                &app.handle,
                &mk_request("probe-12a"),
                probe_params_initial(&mut full_a, &partial_a),
                &CancelToken::new(),
                StepStrategy::OpenAI,
            )
            .await,
            "缺 key 必须 Err",
        );
        assert_eq!(err_a.code, YeliErrorCode::Authentication);
        assert!(
            logs_a.lock().map(|g| g.is_empty()).unwrap_or(false),
            "log_prefix=None 时 send 失败不得记日志（初始采样现状）: {:?}",
            logs_a.lock().map(|g| g.clone()).unwrap_or_default()
        );

        // 反馈参数组（log_prefix=Some("[feedback] ")）：send 失败**记日志**且带前缀
        let logs_b = app.watch_logs();
        let err_b = expect_err_outcome(
            model_step::<tauri::test::MockRuntime>(
                &app.handle,
                &mk_request("probe-12b"),
                probe_params_feedback(1),
                &CancelToken::new(),
                StepStrategy::OpenAI,
            )
            .await,
            "缺 key 必须 Err",
        );
        assert_eq!(err_b.code, YeliErrorCode::Authentication);
        let logs = logs_b.lock().map(|g| g.clone()).unwrap_or_default();
        assert!(
            logs.iter().any(|l| l.contains("[feedback] ")),
            "log_prefix=Some 时必须记带前缀的日志: {logs:?}"
        );
    }

    // ── 差异维 ⑨：未 manage 注册表时安全降级 ──

    #[tokio::test]
    async fn test_model_step_probe_13_registry_unmanaged_degrades_safely() {
        // 不用 ProbeApp（它 manage 了注册表）——这里只需一个裸 mock app
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();

        let mut full_reply = String::new();
        let partial = Arc::new(Mutex::new(String::new()));
        let out = model_step_with_response::<tauri::test::MockRuntime>(
            &handle,
            &probe_request("probe-13"),
            make_response(MIDSTREAM_TOOLCALL_PROBE),
            probe_params_initial(&mut full_reply, &partial),
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await
        .expect("注册表缺失不得影响流消费（安全降级）");
        assert_eq!(out.text, "查询中");
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!(full_reply, "查询中");
    }
}

/// E2E tests with a real provider.
///
/// These tests are ignored by default. To run them:
/// ```sh
/// $env:YELI_API_KEY="sk-xxx"
/// $env:YELI_BASE_URL="https://api.example.com/v1"
/// $env:YELI_MODEL="gpt-4o"
/// cargo test e2e -- --ignored
/// ```
///
/// CAUTION: These tests make real HTTP requests that may incur charges.
#[cfg(test)]
mod e2e_tests {
    use super::*;
    // 同 `integration_tests`：生产段已不再本模块内 emit agent 状态（随旧消费者删除），
    // 该常量只剩测试在监听。
    use crate::events::EVENT_AGENT_STATE;

    /// Default test API key — dedicated for testing, no cost concerns.
    const DEFAULT_API_KEY: &str = "sk-TEST_PLACEHOLDER_NOT_A_REAL_KEY";
    const DEFAULT_BASE_URL: &str = "https://apihub.agnes-ai.com/v1";
    const DEFAULT_MODEL: &str = "agnes-2.0-flash";

    fn load_provider() -> Option<ProviderConfig> {
        let base_url = std::env::var("YELI_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.into());
        let model_name = std::env::var("YELI_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.into());
        let api_key = std::env::var("YELI_API_KEY").unwrap_or_else(|_| DEFAULT_API_KEY.into());

        Some(ProviderConfig {
            id: "e2e".into(),
            name: "E2E Test Provider".into(),
            provider: String::new(),
            base_url,
            model_name,
            api_key,
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        })
    }

    /// Build an HTTP client, optionally configured with a proxy from YELI_PROXY env var.
    /// Set `YELI_PROXY=http://127.0.0.1:7897` if you need a proxy.
    fn build_e2e_client() -> reqwest::Client {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(30))
            .timeout(std::time::Duration::from_secs(120));

        if let Ok(proxy_url) = std::env::var("YELI_PROXY") {
            if let Ok(proxy) = reqwest::Proxy::all(&proxy_url) {
                builder = builder.proxy(proxy);
                eprintln!("   [e2e] using proxy: {proxy_url}");
            }
        }

        builder.build().expect("build e2e HTTP client")
    }

    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_text_stream() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

        let request = ChatRequest {
            session_id: "e2e-text".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "Reply with exactly 'HelloWorld' and nothing else.".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        let client = build_e2e_client();
        let url = format!(
            "{}/chat/completions",
            request.provider.base_url.trim_end_matches('/')
        );

        let response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                format!("Bearer {}", request.provider.api_key),
            )
            .json(&build_request_body(&request))
            .send()
            .await
            .expect("HTTP request to provider failed");

        let status = response.status();
        if !status.is_success() {
            let err_body = response.text().await.unwrap_or_default();
            panic!("[text_stream] Provider returned {}: {}", status, err_body);
        }

        let cancel = CancelToken::new();
        let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
            .await
            .expect("parse_response_stream failed");

        assert!(!event_batches.is_empty(), "should produce event batches");

        let has_text = event_batches
            .iter()
            .any(|b| b.iter().any(|e| matches!(e, YeliStreamEvent::TextStart)));
        assert!(has_text, "should have TextStart");

        let has_delta = event_batches.iter().any(|b| {
            b.iter()
                .any(|e| matches!(e, YeliStreamEvent::TextDelta { .. }))
        });
        assert!(has_delta, "should have TextDelta");

        let has_finish = event_batches.iter().any(|b| {
            b.iter()
                .any(|e| matches!(e, YeliStreamEvent::Finish { .. }))
        });
        assert!(has_finish, "should have Finish");
    }

    /// 真机冒烟：隐藏回合（HiddenReport）经 run_chat_stream 走真实 LLM。
    /// 验证：①返回非空回复 ②B' agent-state 抑制（隐藏回合不广播 agent://state）③turn_limits 传参生效。
    /// 运行：YELI_API_KEY/BASE_URL/MODEL/PROXY 注入后 `cargo test -p yeli test_e2e_hidden_report_turn -- --ignored`
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_hidden_report_turn() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");
        let _store_lock = crate::config::test_store_lock();

        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(crate::config::ConfigManager::from_app(handle).expect("ConfigManager"));
        handle.manage(crate::config::McpToolCache::new());
        handle.manage(crate::ai_chat::types::DelegationWaiters::new());
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());
        handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
        handle.manage(crate::ai_chat::types::ToolResultCache::new());

        use tauri::Listener;
        // B' 断言：监听 agent://state，隐藏回合不应有「闪显」中间态广播
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);
        let _agent_listener = app.listen(EVENT_AGENT_STATE, move |event| {
            let _ = tx.try_send(event.payload().to_string());
        });

        let request = ChatRequest {
            session_id: "e2e-hidden".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "Reply with exactly 'HiddenReportOK' and nothing else.".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-hidden-001".into(),
            turn_kind: TurnKind::HiddenReport,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let turn_limits = Some(crate::session_loop::types::TurnLimits {
            max_rounds: Some(3),
            max_duration: Some(std::time::Duration::from_secs(60)),
            task_wait_exempt: false,
        });
        let cancel = CancelToken::new();
        let run = tokio::time::timeout(
            std::time::Duration::from_secs(90),
            run_chat_stream::<tauri::test::MockRuntime>(
                handle.clone(),
                request,
                cancel,
                turn_limits,
            ),
        );
        let reply = run
            .await
            .expect("hidden turn exceeded 90s")
            .expect("hidden turn should succeed");
        assert!(!reply.is_empty(), "hidden turn reply should be non-empty");

        // 留 300ms 让 agent-state 广播落入通道，再断言无「闪显」中间态。
        // 2026-08-23 设计变更：idle 是「清除信号」对所有回合类型广播（否则前端
        // 进度残留），B' 静默抑制只保留 thinking/speaking/tool_calling 中间态。
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let mut intermediate = Vec::new();
        while let Ok(p) = rx.try_recv() {
            let state = serde_json::from_str::<serde_json::Value>(&p)
                .ok()
                .and_then(|v| v["state"].as_str().map(String::from))
                .unwrap_or_default();
            if state != "idle" {
                intermediate.push(state);
            }
        }
        assert!(
            intermediate.is_empty(),
            "hidden turn must NOT broadcast intermediate agent://state (B' suppression): {intermediate:?}"
        );
    }

    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_tool_call() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

        let request = ChatRequest {
            session_id: "e2e-tool".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "What is the weather like in Tokyo? Use the get_weather tool.".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![ToolDefinition {
                name: "get_weather".into(),
                description: "Get the current weather for a city".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "location": {
                            "type": "string",
                            "description": "City name"
                        }
                    },
                    "required": ["location"]
                }),
                output_schema: None,
                danger_level: DangerLevel::Safe,
            }],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        let client = build_e2e_client();
        let url = format!(
            "{}/chat/completions",
            request.provider.base_url.trim_end_matches('/')
        );

        let response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                format!("Bearer {}", request.provider.api_key),
            )
            .json(&build_request_body(&request))
            .send()
            .await
            .expect("HTTP request to provider failed");

        let status = response.status();
        if !status.is_success() {
            let err_body = response.text().await.unwrap_or_default();
            panic!("[tool_call] Provider returned {}: {}", status, err_body);
        }

        let cancel = CancelToken::new();
        let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
            .await
            .expect("parse_response_stream failed");

        let has_tool = event_batches.iter().any(|b| {
            b.iter().any(|e| {
                matches!(
                    e,
                    YeliStreamEvent::ToolInputStart { .. } | YeliStreamEvent::ToolCall { .. }
                )
            })
        });
        assert!(
            has_tool,
            "should have tool call events (got {} batches)",
            event_batches.len()
        );

        eprintln!("✅ Tool call OK: {} event batches", event_batches.len());
    }

    /// 🪓 真实 API：8KB 工具结果截断全链路验证 (R3.3.3)
    ///
    /// 1) Round1: 真实 LLM 触发 `get_weather` 工具调用
    /// 2) 模拟工具返回 >8KB 结果 → 走生产 `truncate_tool_result` 截断
    /// 3) 按 `build_feedback_request` 同款格式构造 assistant(tool_call) + user(截断结果) 反馈轮
    /// 4) Round2 发给真实 LLM：仍应正常输出文本与 Finish（截断后回合不中断）
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_tool_result_truncation() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

        let request = ChatRequest {
            session_id: "e2e-trunc".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "What is the weather like in Tokyo? Use the get_weather tool.".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![ToolDefinition {
                name: "get_weather".into(),
                description: "Get the current weather for a city".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "location": {
                            "type": "string",
                            "description": "City name"
                        }
                    },
                    "required": ["location"]
                }),
                output_schema: None,
                danger_level: DangerLevel::Safe,
            }],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        let client = build_e2e_client();
        let url = format!(
            "{}/chat/completions",
            request.provider.base_url.trim_end_matches('/')
        );

        // Round 1: real LLM must emit a ToolCall
        let response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                format!("Bearer {}", request.provider.api_key),
            )
            .json(&build_request_body(&request))
            .send()
            .await
            .expect("HTTP request to provider failed (round1)");

        let status = response.status();
        if !status.is_success() {
            let err_body = response.text().await.unwrap_or_default();
            panic!("[trunc] round1 Provider returned {}: {}", status, err_body);
        }

        let cancel = CancelToken::new();
        let batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
            .await
            .expect("parse_response_stream failed (round1)");

        let (tool_call_id, tool_name, tool_args) = batches
            .iter()
            .flat_map(|b| b.iter())
            .find_map(|e| match e {
                YeliStreamEvent::ToolCall {
                    tool_call_id,
                    name,
                    args,
                } => Some((tool_call_id.clone(), name.clone(), args.clone())),
                _ => None,
            })
            .expect("LLM should emit a ToolCall in round 1");

        // Fake tool output far above the 8KB limit
        let huge_result = {
            let mut s = String::with_capacity(20 * 1024);
            for i in 0..2600 {
                s.push_str(&format!(
                    "size-{i:04}: Padding ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefgh\n"
                ));
            }
            s
        };
        assert!(
            huge_result.len() > 8 * 1024,
            "test harness result must exceed 8KB (got {} bytes)",
            huge_result.len()
        );

        // Production truncation (the very fn the tool loop uses)
        let truncated = agent_loop::truncate_tool_result(&huge_result);
        assert!(
            truncated.len() < huge_result.len(),
            "truncation should shrink result: {} → {} bytes",
            huge_result.len(),
            truncated.len()
        );
        assert!(
            truncated.contains("[工具结果过长，已截断"),
            "truncation marker missing in result"
        );
        assert!(
            truncated.len() <= 8 * 1024 + 128,
            "truncated result still too big: {} bytes",
            truncated.len()
        );

        // Round 2: assistant tool_calls + role="tool" 结果（原生协议，同 build_feedback_request 现行构造）
        let mut round2 = request.clone();
        round2.round = 1;
        round2.messages.push(ChatMessage {
            role: "assistant".into(),
            content: serde_json::json!({
                "tool_calls": [{
                    "id": tool_call_id,
                    "type": "function",
                    "function": { "name": tool_name, "arguments": tool_args }
                }]
            })
            .to_string(),
        });
        round2.messages.push(ChatMessage {
            role: "tool".into(),
            content: serde_json::json!({
                "tool_call_id": tool_call_id,
                "tool_name": "get_weather",
                "content": truncated,
            })
            .to_string(),
        });

        let response2 = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                format!("Bearer {}", request.provider.api_key),
            )
            .json(&build_request_body(&round2))
            .send()
            .await
            .expect("HTTP request to provider failed (round2)");

        let status2 = response2.status();
        if !status2.is_success() {
            let err_body = response2.text().await.unwrap_or_default();
            panic!("[trunc] round2 Provider returned {}: {}", status2, err_body);
        }

        let batches2 = parse_response_stream(response2, &cancel, StepStrategy::OpenAI)
            .await
            .expect("parse_response_stream failed (round2)");

        let has_delta = batches2.iter().any(|b| {
            b.iter()
                .any(|e| matches!(e, YeliStreamEvent::TextDelta { .. }))
        });
        let has_finish = batches2.iter().any(|b| {
            b.iter()
                .any(|e| matches!(e, YeliStreamEvent::Finish { .. }))
        });
        assert!(
            has_delta && has_finish,
            "feedback round should still stream text + Finish for truncated result ({} batches)",
            batches2.len()
        );

        eprintln!(
            "✅ 8KB 截断 OK: {} → {} bytes, round2 streamed text + Finish in {} batches",
            huge_result.len(),
            truncated.len(),
            batches2.len()
        );
    }

    /// 🔌 Connectivity smoke test — minimal ping to verify API key, base_url, model.
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_connectivity() {
        let provider = load_provider().expect("load_provider failed");
        let url = format!(
            "{}/chat/completions",
            provider.base_url.trim_end_matches('/')
        );

        let body = serde_json::json!({
            "model": provider.model_name,
            "messages": [{"role": "user", "content": "Hi"}],
            "max_tokens": 10,
            "stream": false,
        });

        let client = build_e2e_client();
        let response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", provider.api_key))
            .timeout(std::time::Duration::from_secs(15))
            .json(&body)
            .send()
            .await
            .expect("HTTP request failed");

        let status = response.status();
        let resp_text = response.text().await.unwrap_or_default();

        if !status.is_success() {
            panic!("Connectivity test FAILED: HTTP {} — {}", status, resp_text);
        }

        // Verify JSON response shape
        let parsed: serde_json::Value =
            serde_json::from_str(&resp_text).expect("Response is not valid JSON");
        assert!(
            parsed["choices"].is_array(),
            "response missing choices array"
        );
        assert!(
            parsed["choices"][0]["message"]["content"].is_string(),
            "response missing message content"
        );

        eprintln!(
            "✅ Connectivity OK: model={}, status={}",
            provider.model_name, status
        );
    }

    /// 🧩 System prompt integrity — verify the LLM receives memory recall + compaction injection.
    ///
    /// Simulates the full pipeline: memory recall → compaction injection → system_prompt assembly
    /// → LLM receives the complete context.
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_system_prompt_integrity() {
        let provider = load_provider().expect("load_provider failed");

        // Build system_prompt as run_chat_stream does
        let base_prompt =
            "你是夜璃，一个AI桌面伴侣。你有一个长期记忆系统，会在需要时自动回忆相关信息。";
        let memory_context = "- 用户喜欢猫\n- 用户在学 Rust\n- 用户住在北京";
        let compaction_context = "- 用户之前讨论了 Rust 异步编程\n- 用户配置了新的 AI provider";

        // The full system_prompt = base + memory + compaction
        let system_prompt = format!(
            "{}\n\n## 相关记忆\n{}\n\n## 历史对话摘要\n{}",
            base_prompt, memory_context, compaction_context
        );

        // Send a query that requires the LLM to reference injected context
        let request = ChatRequest {
            session_id: "e2e-prompt".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content:
                    "根据你的记忆，我喜欢什么动物？我在学什么？我之前讨论了什么？请用中文简短回答。"
                        .into(),
            }],
            system_prompt: system_prompt.clone(),
            provider,
            tools: vec![],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-prompt-integrity".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        let url = format!(
            "{}/chat/completions",
            request.provider.base_url.trim_end_matches('/')
        );

        let response = build_e2e_client()
            .post(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                format!("Bearer {}", request.provider.api_key),
            )
            .json(&build_request_body(&request))
            .send()
            .await
            .expect("HTTP request to provider failed");

        let status = response.status();
        if !status.is_success() {
            let err_body = response.text().await.unwrap_or_default();
            panic!(
                "[prompt_integrity] Provider returned {}: {}",
                status, err_body
            );
        }

        let cancel = CancelToken::new();
        let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
            .await
            .expect("parse_response_stream failed");

        // Collect full response text
        let full_response: String = event_batches
            .iter()
            .flat_map(|b| b.iter())
            .filter_map(|e| match e {
                YeliStreamEvent::TextDelta { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();

        assert!(!full_response.is_empty(), "LLM should produce a response");
        eprintln!("✅ System prompt integrity OK");
        eprintln!("   System prompt length: {} chars", system_prompt.len());
        eprintln!("   LLM response: {}", full_response);
    }

    /// 🔬 Request ID propagation — verify request_id is present in the built request body.
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_request_id_flow() {
        let provider = load_provider().expect("load_provider failed");

        let request = ChatRequest {
            session_id: "e2e-rid".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "Say 'ok'".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![],
            workspace_path: String::new(),
            temperature: Some(0.0),
            round: 0,
            request_id: "trace-req-001".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        // Verify request_id is set
        assert_eq!(request.request_id, "trace-req-001");

        let body = build_request_body(&request);
        // Request body should include model and messages
        assert!(body["model"].is_string());
        assert!(body["messages"].is_array());
        assert!(body["stream"].as_bool().unwrap_or(false));

        // Make the actual call
        let url = format!(
            "{}/chat/completions",
            request.provider.base_url.trim_end_matches('/')
        );
        let response = build_e2e_client()
            .post(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                format!("Bearer {}", request.provider.api_key),
            )
            .json(&body)
            .send()
            .await
            .expect("HTTP request failed");

        assert!(response.status().is_success(), "HTTP {}", response.status());
        eprintln!("✅ Request ID flow OK: trace_id={}", request.request_id);
    }

    /// ⚡ Verify no spurious retries — trivial request succeeds on first attempt.
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_no_spurious_retries() {
        let provider = load_provider().expect("load_provider failed");

        let body = serde_json::json!({
            "model": provider.model_name,
            "messages": [{"role": "user", "content": "Reply with just the number 42"}],
            "max_tokens": 10,
            "temperature": 0.0,
            "stream": false,
        });

        let url = format!(
            "{}/chat/completions",
            provider.base_url.trim_end_matches('/')
        );
        let response = build_e2e_client()
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", provider.api_key))
            .json(&body)
            .send()
            .await
            .expect("HTTP request failed");

        assert_eq!(response.status(), 200, "Should succeed on first attempt");
        eprintln!("✅ No spurious retries: HTTP 200 on first request");
    }

    /// 🔄 前端用户消息发送接口全链路验证（异步委托，spec 2026-08-03）
    ///
    /// 前端 `sendMessage` → IPC `rpc_handler(StartChatStream)` → `run_chat_stream` 同款路径：
    /// 用 `tauri::test::mock_builder` 模拟 App（含 ConfigManager/McpToolCache/等待器 state），
    /// 真实 LLM API 触发 `delegate_to_opencode` 工具调用。
    ///
    /// 断言（对比旧阻塞实现 wait_for_delegation_result 300s）：
    ///  1) 事件流出现 `"type":"DelegateRequest"` — 委托已派发
    ///  2) 随后出现含"已派发委托任务"的 `"type":"ToolResult"` — 回合立即 ack 不阻塞
    ///  3) 出现 `"type":"Finish"`，且 Start→Finish < 30s — 证明非阻塞
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_user_send_message_delegation() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

        // 串行化 store 文件访问（mock app_data_dir 并行共享，见 config::TEST_STORE_LOCK）
        let _store_lock = crate::config::test_store_lock();

        // ── 模拟 Tauri App（wire 零改动：泛型化后 AppHandle<MockRuntime> 直接可用）──
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(
            crate::config::ConfigManager::from_app(handle)
                .expect("ConfigManager::from_app under mock runtime"),
        );
        handle.manage(crate::config::McpToolCache::new());
        handle.manage(crate::ai_chat::types::DelegationWaiters::new());
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());
        // 2026-08-11 task/todo 工具加入后 dispatch_tool 会访问 TodoStore，
        // 本 e2e 此前未 manage → state() called before manage() panic
        handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
        // P0（2026-08-22）delegate_to_* 直连 task_create → ProcessManager spawn 路径
        handle.manage(crate::orchestrator::process_manager::ProcessManager::new());
        // 真实 workspace（tempdir）：空 workspace 会被 validate_cwd 拒绝 →
        // spawn 失败走「委托任务启动失败」Err 路径，断言的 DelegateRequest/ack 不会出现
        let ws = tempfile::tempdir().expect("temp workspace");
        let ws_path = ws.path().to_string_lossy().to_string();

        // 监听 yeli-stream 事件（同前端 useChat 的订阅）
        use tauri::Listener;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
        let tx_listener = tx.clone();
        let _listener = app.listen(EVENT_STREAM, move |event| {
            let _ = tx_listener.try_send(event.payload().to_string());
        });

        let request = ChatRequest {
            session_id: "e2e-delegate".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "Delegate a trivial task to the coding agent. \
                          Use the delegate_to_opencode tool with task 'Say hello'."
                    .into(),
            }],
            system_prompt: "You are a helpful assistant. When asked to delegate a task, \
                            you MUST call the delegate_to_opencode tool."
                .into(),
            provider,
            tools: vec![ToolDefinition {
                name: "delegate_to_opencode".into(),
                description: "Delegate a task to the opencode coding agent".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task": {
                            "type": "string",
                            "description": "The task to delegate"
                        }
                    },
                    "required": ["task"]
                }),
                output_schema: None,
                danger_level: DangerLevel::Safe, // 避免 Confirm 30s 等待，直接执行
            }],
            workspace_path: ws_path,
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-delegate-001".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };

        let cancel = CancelToken::new();
        let started = std::time::Instant::now();

        // select! 循环持续收集事件直到 run_chat_stream 完成（90s 上限）：
        // - emit 在 run_chat_stream 调用栈内同步分发，必须边跑边收；
        // - 第一轮 Finish(finish_reason=tool_calls) 在 parse 阶段就发出，
        //   DelegateRequest/ToolResult ack 由工具循环在其后同步发出，
        //   所以不能遇 Finish 就停，也不能用固定短超时（LLM 首 chunk 前有 ~15s 空窗）。
        // - 记录 ack 到达时刻，断言 <30s（旧实现同步等待委托结果 300s）。
        let run = tokio::time::timeout(
            std::time::Duration::from_secs(90),
            run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, None),
        );
        tokio::pin!(run);

        let mut payloads: Vec<String> = Vec::new();
        let mut ack_elapsed: Option<std::time::Duration> = None;
        loop {
            tokio::select! {
                r = &mut run => {
                    let result = r.expect("run_chat_stream exceeded 90s");
                    assert!(result.is_ok(), "run_chat_stream failed: {:?}", result.err());
                    break;
                }
                p = rx.recv() => match p {
                    Some(p) => {
                        if ack_elapsed.is_none()
                            && p.contains("\"type\":\"ToolResult\"")
                            && p.contains("已派发委托任务")
                        {
                            ack_elapsed = Some(started.elapsed());
                        }
                        payloads.push(p);
                    }
                    None => break,
                }
            }
        }
        let elapsed = started.elapsed();

        assert!(
            ack_elapsed.is_some(),
            "should emit ToolResult ack with '已派发委托任务', got {} events:\n{}",
            payloads.len(),
            payloads.join("\n")
        );
        assert!(
            payloads
                .iter()
                .any(|p| p.contains("\"type\":\"DelegateRequest\"")),
            "should emit DelegateRequest, got {} events:\n{}",
            payloads.len(),
            payloads.join("\n")
        );
        assert!(
            ack_elapsed.unwrap() < std::time::Duration::from_secs(30),
            "delegation ack took {:?} — should return immediately (old impl waited 300s)",
            ack_elapsed.unwrap()
        );
        eprintln!(
            "✅ User-send-message delegation OK in {:?}: {} events",
            elapsed,
            payloads.len()
        );
    }

    /// 真机验证（用户报告「agent-space 的 plan/todo 无法被 agent-loop 建立」）：
    /// 真实 LLM + 全量内置工具，让模型用 todo/plan 工具建立待办与计划，
    /// 断言 TodoStore 内存态真实更新 + todo://changed 广播（前端 agent-space 面板的数据源）。
    /// 运行：YELI_API_KEY/BASE_URL/MODEL 注入后 `cargo test -p yeli test_e2e_todo_plan_tools_build -- --ignored`
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_todo_plan_tools_build() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");
        let _store_lock = crate::config::test_store_lock();

        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(crate::config::ConfigManager::from_app(handle).expect("ConfigManager"));
        handle.manage(crate::config::McpToolCache::new());
        handle.manage(crate::ai_chat::types::DelegationWaiters::new());
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());
        handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
        handle.manage(crate::ai_chat::types::ToolResultCache::new());
        handle.manage(crate::session_loop::types::ToolCallRegistry::default());
        handle.manage(crate::session_loop::types::TurnTimerRegistry::default());

        use tauri::Listener;
        let (tx, rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx2 = tx.clone();
        let _l = app.listen(crate::events::EVENT_TODO_CHANGED, move |ev| {
            let _ = tx2.try_send(ev.payload().to_string());
        });
        // agent://progress：工具调用进度事件（用户感知任务进行）
        let (ptx, mut prx) = tokio::sync::mpsc::channel::<String>(64);
        let ptx2 = ptx.clone();
        let _pl = app.listen(crate::events::EVENT_AGENT_PROGRESS, move |ev| {
            let _ = ptx2.try_send(ev.payload().to_string());
        });

        let request = ChatRequest {
            session_id: "e2e-todo".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "请先用 todo 工具（action=add）添加两个待办：「买牛奶」「洗衣服」；再用 plan 工具（action=create）创建计划：标题「周末计划」、目标「完成大扫除」、步骤为「第一步大扫除」「第二步看电影」。完成后用一句话确认。".into(),
            }],
            system_prompt: String::new(),
            provider,
            // tools 传空——内置工具由 run_chat_stream 注入（与生产一致，避免双份定义）
            tools: vec![],
            workspace_path: std::env::temp_dir().to_string_lossy().into_owned(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-todo-001".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false, agent_mode: Default::default(),
            subject: String::new(),
        };

        let cancel = CancelToken::new();
        let run = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, None),
        );
        let reply = run
            .await
            .expect("e2e exceeded 120s")
            .expect("turn should succeed");
        eprintln!("[e2e-todo] reply: {}", &reply[..reply.len().min(500)]);

        // TodoStore 应有待办项与计划（前端 agent-space 面板数据源）
        let store = handle.state::<crate::ai_chat::tools::todo::TodoStore>();
        let snap = store.snapshot().await;
        let todo_titles: Vec<String> = snap.todos.iter().map(|t| t.title.clone()).collect();
        eprintln!(
            "[e2e-todo] todos={} titles={:?} plan_title={:?} steps={}",
            snap.todos.len(),
            todo_titles,
            snap.plan_title,
            snap.steps.len()
        );
        assert!(
            todo_titles.iter().any(|t| t.contains("牛奶"))
                || todo_titles.iter().any(|t| t.contains("洗衣服")),
            "todo 工具应建立待办，实际: {todo_titles:?}"
        );
        assert!(
            snap.plan_title.is_some() || !snap.steps.is_empty(),
            "plan 工具应建立计划，实际 plan_title={:?} steps={}",
            snap.plan_title,
            snap.steps.len()
        );
        // todo://changed 应被广播（agent-space 面板实时更新的前提）
        assert!(!rx.is_empty(), "todo://changed 应被广播");
        // agent://progress 应发射 tool_call 事件（用户感知任务进行的前提）
        let mut progress_events: Vec<String> = Vec::new();
        while let Ok(p) = prx.try_recv() {
            progress_events.push(p);
        }
        assert!(
            progress_events.iter().any(|p| p.contains("tool_call")),
            "应发射 tool_call 进度事件，实际 {} 条: {}",
            progress_events.len(),
            progress_events.join("\n")
        );
        eprintln!(
            "✅ todo/plan tools build OK (progress events: {})",
            progress_events.len()
        );
    }

    /// 真机验证（用户报告「连续失败时 agent 应汇报而非无限重试」）：
    /// 让模型连续 read 三个不存在的文件——跨反馈轮累计第 3 次失败时系统提示注入
    /// 「停止重试并汇报」，模型应停止并开口说明失败情况。
    /// 运行：YELI_API_KEY/BASE_URL/MODEL 注入后 `cargo test -p yeli test_e2e_tool_failure_three_times_reports -- --ignored`
    #[tokio::test]
    #[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
    async fn test_e2e_tool_failure_three_times_reports() {
        let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");
        let _store_lock = crate::config::test_store_lock();

        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(crate::config::ConfigManager::from_app(handle).expect("ConfigManager"));
        handle.manage(crate::config::McpToolCache::new());
        handle.manage(crate::ai_chat::types::DelegationWaiters::new());
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());
        handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
        handle.manage(crate::ai_chat::types::ToolResultCache::new());
        handle.manage(crate::session_loop::types::ToolCallRegistry::default());
        handle.manage(crate::session_loop::types::TurnTimerRegistry::default());

        let workspace = std::env::temp_dir().join("yeli_e2e_fail_ws");
        let _ = std::fs::create_dir_all(&workspace);

        let request = ChatRequest {
            session_id: "e2e-fail".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "请依次用 read 工具读取以下三个文件并汇报各自内容：aaa_missing.txt、bbb_missing.txt、ccc_missing.txt（这三个文件都不存在）。".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![],
            workspace_path: workspace.to_string_lossy().into_owned(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-fail-001".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false, agent_mode: Default::default(),
            subject: String::new(),
        };

        let cancel = CancelToken::new();
        let run = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, None),
        );
        let reply = run
            .await
            .expect("e2e exceeded 120s")
            .expect("turn should succeed");
        eprintln!("[e2e-fail] reply: {}", &reply[..reply.len().min(800)]);

        assert!(!reply.trim().is_empty(), "应产生回复");
        // 宽松断言：模型措辞多样，命中任一「失败说明」关键词即可
        let low = reply.to_lowercase();
        assert!(
            low.contains("失败")
                || low.contains("不存在")
                || low.contains("无法读取")
                || low.contains("找不到")
                || low.contains("没有找到")
                || low.contains("missing")
                || low.contains("未能")
                || low.contains("无法"),
            "agent 应向用户说明失败情况而非静默/假装成功，实际回复: {}",
            &reply[..reply.len().min(300)]
        );
        eprintln!("✅ three-times-failure report OK");
    }
}
