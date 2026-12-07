// runtime/meter.rs — Per-turn Meter（FreeHand 对齐）：把「当前上下文占用 + 上轮/本窗口消耗」
// 压成一行 `[meter]` 喂给模型，让它有依据地决定要不要调用 `context_fold`。
//
// 数据只来自供应商真实 Usage 帧与回合计时；**不估算费用**——没有模型单价表就不出金额，
// 只给真实 token 数与缓存命中率。
//
// 注入位置见 `runtime::turn::build_request`：只进 `dynamic_tail`（历史之后、当前 user 之前）。
// 内容每回合必变，若进稳定前缀会作废整段 KV 缓存；Anthropic 路径靠
// `anthropic_body::is_dynamic_system_block` 识别 `[meter]` 前缀，保证首轮也不被提进顶层 system。

/// `[meter]` 行首标记。`is_dynamic_system_block` 以此识别动态块——两处必须同源。
pub const METER_PREFIX: &str = "[meter]";

/// 单回合采样：该回合**最终**一次采样的 Usage 帧 + 回合耗时。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnSample {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `None` = 供应商没返回缓存读数据（与「命中 0」区分：前者不显示命中率，后者显示 0%）。
    pub cache_read_tokens: Option<u64>,
    /// 回合耗时（毫秒；0 = 未知，不显示）。
    pub elapsed_ms: u64,
}

impl TurnSample {
    /// 缓存命中率（%，四舍五入、封顶 100）。输入 token 在 OpenAI 兼容协议里已含缓存读部分，
    /// 分母取 `max(输入, 缓存读)`，兼容两种口径；无缓存数据或分母为 0 → `None`。
    fn cache_hit_pct(&self) -> Option<u64> {
        let read = self.cache_read_tokens?;
        let denom = self.input_tokens.max(read);
        if denom == 0 {
            return None;
        }
        Some((read.saturating_mul(100).saturating_add(denom / 2) / denom).min(100))
    }
}

/// 会话级 Meter 状态：窗口累计 + 上一轮采样。窗口 = 自上次折叠 / 压缩以来。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnMeter {
    /// 本窗口已完成的回合数。
    pub turns_in_window: u32,
    pub window_input_tokens: u64,
    pub window_output_tokens: u64,
    pub window_cache_read_tokens: u64,
    last: Option<TurnSample>,
}

impl TurnMeter {
    /// 记录一个回合的最终采样（回合结束时调用一次）。
    pub fn record(&mut self, sample: TurnSample) {
        self.turns_in_window = self.turns_in_window.saturating_add(1);
        self.window_input_tokens = self.window_input_tokens.saturating_add(sample.input_tokens);
        self.window_output_tokens = self
            .window_output_tokens
            .saturating_add(sample.output_tokens);
        self.window_cache_read_tokens = self
            .window_cache_read_tokens
            .saturating_add(sample.cache_read_tokens.unwrap_or(0));
        self.last = Some(sample);
    }

    /// 窗口推进（`context_fold` / 压缩落盘）：窗口计数与上轮采样一并清零——
    /// 折叠前的请求不再描述当前上下文。
    pub fn reset_window(&mut self) {
        *self = Self::default();
    }

    /// 上一轮采样（窗口刚推进、尚无新回合时为 `None`）。
    pub fn last(&self) -> Option<TurnSample> {
        self.last
    }

    /// 渲染 `[meter]` 单行。`est_tokens` = 当前上下文估算，`limit` = 模型上下文窗口。
    /// `limit == 0` 时占比按 0% 处理（防除零）。
    ///
    /// - 无上轮采样：`[meter] context: ~E/L (P%) | window_turns: N`
    /// - 有上轮采样：`[meter] context: ~E/L (P%) | last: in=I (cached C%) out=O Tms | window: N turns, in=SI, out=SO`
    ///   （缓存读缺失省略 `(cached …)`；耗时为 0 省略 `Tms`）
    pub fn render(&self, est_tokens: u64, limit: u64) -> String {
        let pct = if limit == 0 {
            0
        } else {
            est_tokens.saturating_mul(100).saturating_add(limit / 2) / limit
        };
        let head = format!("{METER_PREFIX} context: ~{est_tokens}/{limit} ({pct}%)");
        let Some(last) = self.last else {
            return format!("{head} | window_turns: {}", self.turns_in_window);
        };
        let mut line = format!("{head} | last: in={}", last.input_tokens);
        if let Some(hit) = last.cache_hit_pct() {
            line.push_str(&format!(" (cached {hit}%)"));
        }
        line.push_str(&format!(" out={}", last.output_tokens));
        if last.elapsed_ms > 0 {
            line.push_str(&format!(" {}ms", last.elapsed_ms));
        }
        line.push_str(&format!(
            " | window: {} turns, in={}, out={}",
            self.turns_in_window, self.window_input_tokens, self.window_output_tokens
        ));
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(input: u64, output: u64, cache: Option<u64>, ms: u64) -> TurnSample {
        TurnSample {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache,
            elapsed_ms: ms,
        }
    }

    /// 首轮无上轮 usage：只给上下文估算占比与窗口回合数 0。
    #[test]
    fn first_turn_has_no_last_section() {
        assert_eq!(
            TurnMeter::default().render(1_600, 200_000),
            "[meter] context: ~1600/200000 (1%) | window_turns: 0"
        );
    }

    /// 有上轮采样：附上轮真实数据 + 窗口累计。
    #[test]
    fn renders_last_sample_and_window_totals() {
        let mut m = TurnMeter::default();
        m.record(sample(40_000, 500, Some(30_000), 2_000));
        m.record(sample(42_100, 800, Some(35_400), 3_200));
        assert_eq!(
            m.render(42_100, 200_000),
            "[meter] context: ~42100/200000 (21%) | last: in=42100 (cached 84%) out=800 3200ms \
             | window: 2 turns, in=82100, out=1300"
        );
        assert_eq!(m.window_cache_read_tokens, 65_400);
    }

    /// 供应商没返回缓存读（None）→ 省略 cached 段；与 Some(0) 的「命中 0%」区分。
    #[test]
    fn missing_cache_read_omits_cached_but_zero_shows_zero_percent() {
        let mut none = TurnMeter::default();
        none.record(sample(1_000, 10, None, 100));
        let line = none.render(1_000, 128_000);
        assert!(!line.contains("cached"), "{line}");
        assert_eq!(none.window_cache_read_tokens, 0);

        let mut zero = TurnMeter::default();
        zero.record(sample(1_000, 10, Some(0), 100));
        assert!(zero.render(1_000, 128_000).contains("(cached 0%)"));
    }

    /// 命中率封顶 100%；输入为 0 且缓存读为 0 → 分母 0，不显示（不除零）。
    #[test]
    fn cache_hit_is_capped_and_zero_denominator_is_safe() {
        let mut m = TurnMeter::default();
        m.record(sample(5_000, 1, Some(30_000), 1));
        assert!(m.render(5_000, 200_000).contains("(cached 100%)"));

        let mut z = TurnMeter::default();
        z.record(sample(0, 5, Some(0), 1));
        assert!(!z.render(0, 200_000).contains("cached"));
    }

    /// 耗时未知（0）→ 省略 `Tms`，不出现 `0ms`。
    #[test]
    fn unknown_elapsed_is_omitted() {
        let mut m = TurnMeter::default();
        m.record(sample(100, 5, None, 0));
        let line = m.render(100, 1_000);
        assert!(!line.contains("ms"), "{line}");
        assert!(line.contains("out=5 | window: 1 turns"), "{line}");
    }

    /// limit = 0（窗口未知）→ 占比 0%，不 panic。
    #[test]
    fn zero_limit_does_not_divide_by_zero() {
        assert_eq!(
            TurnMeter::default().render(5_000, 0),
            "[meter] context: ~5000/0 (0%) | window_turns: 0"
        );
    }

    /// 占比可超过 100%（估算超窗），如实显示而不封顶——模型该折叠了。
    #[test]
    fn percent_can_exceed_hundred() {
        assert!(TurnMeter::default()
            .render(250_000, 200_000)
            .contains("(125%)"));
    }

    /// 窗口推进后：窗口计数 + 上轮采样全部清零，回到首轮格式。
    #[test]
    fn reset_window_clears_counters_and_last() {
        let mut m = TurnMeter::default();
        m.record(sample(1_000, 10, Some(500), 50));
        m.reset_window();
        assert_eq!(m, TurnMeter::default());
        assert_eq!(m.last(), None);
        assert_eq!(
            m.render(300, 200_000),
            "[meter] context: ~300/200000 (0%) | window_turns: 0"
        );
    }

    /// 累加饱和而非溢出。
    #[test]
    fn counters_saturate() {
        let mut m = TurnMeter::default();
        m.record(sample(u64::MAX, u64::MAX, Some(u64::MAX), 1));
        m.record(sample(5, 5, Some(5), 1));
        assert_eq!(m.window_input_tokens, u64::MAX);
        assert_eq!(m.turns_in_window, 2);
    }
}
