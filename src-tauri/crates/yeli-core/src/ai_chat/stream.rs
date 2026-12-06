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

/// vision action=read 图片标记展开：消息文本含 `[image:sha256:<hex>]` 引用时，把该消息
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
        // （task action=wait 等子代理可能数分钟，60s/10min 必然误杀）。改为「可暂停计时器」：
        // run_chat_stream 注册计时器（不整回合 timeout），tool_loop 在回合边界检查
        // `is_expired()`，task action=wait 工具在执行期间 pause/resume 计时。
        let task_wait_exempt = effective_limits
            .as_ref()
            .map(|tl| tl.task_wait_exempt)
            .unwrap_or(false);
        if task_wait_exempt {
            let req_id = request.request_id.clone();
            // C1 修复：必须用 register_with_session 建立 session→turn 映射，
            // 否则 task_tools 的 pause_for_session 查不到映射 → task action=wait 豁免整体失效。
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
mod tests;

#[cfg(test)]
mod integration_tests;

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
mod e2e_tests;
