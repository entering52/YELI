//! L3 Agent 核心层 — Anima 语义嵌入引擎
//! 职责: n-gram 哈希嵌入 / 语义模型降级链 / 余弦相似度 / 向量序列化 / 阈值查表
//! 规则: R3.4.1, R8.6.4, R2.5.4（模型缺失降级不 panic）

use std::path::Path;
use std::sync::Arc;

pub const EMBED_DIM: usize = 256;

/// BGE 查询侧指令前缀（官方要求：查询文本需加前缀，文档文本不加）
pub const BGE_QUERY_PREFIX: &str = "为这个句子生成表示以用于检索相关文章：";

/// Embedding 实现种类 — 支持从配置选择不同算法。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum EmbedderKind {
    /// 字符 2/3-gram 哈希（默认，256 维，无外部依赖）
    Hash,
    /// BAAI/bge-small-zh-v1.5（512 维，需 semantic-embed feature + 模型文件）
    BgeSmallZh,
    /// GTE-small-zh（512 维，占位，v1.2+ 落地）
    GteSmallZh,
}

impl EmbedderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EmbedderKind::Hash => "hash",
            EmbedderKind::BgeSmallZh => "bge-small-zh",
            EmbedderKind::GteSmallZh => "gte-small-zh",
        }
    }

    /// DB/配置字符串解析（带兜底；命名避开 std FromStr —— clippy::should_implement_trait）。
    pub fn parse_kind(s: &str) -> Self {
        match s {
            "bge-small-zh" => EmbedderKind::BgeSmallZh,
            "gte-small-zh" => EmbedderKind::GteSmallZh,
            _ => EmbedderKind::Hash,
        }
    }

    pub fn dim(&self) -> usize {
        match self {
            EmbedderKind::Hash => 256,
            EmbedderKind::BgeSmallZh => 512,
            EmbedderKind::GteSmallZh => 512,
        }
    }

    /// 模型权重文件名（Hash 无文件）
    pub fn model_file(&self) -> &'static str {
        match self {
            EmbedderKind::Hash => "",
            EmbedderKind::BgeSmallZh => "model.safetensors",
            EmbedderKind::GteSmallZh => "model.safetensors",
        }
    }
}

/// 工厂：根据 EmbedderKind 创建对应的 Embedder 实现（测试/兼容路径，生产走 resolve_embedder）。
pub fn create_embedder(kind: EmbedderKind) -> Arc<dyn Embedder> {
    match kind {
        EmbedderKind::Hash => Arc::new(HashEmbedder),
        EmbedderKind::BgeSmallZh | EmbedderKind::GteSmallZh => Arc::new(HashEmbedder),
    }
}

pub trait Embedder: Send + Sync {
    fn embed(&self, text: &str) -> Vec<f32>;
    /// 查询侧嵌入：BGE 指令前缀由 trait 默认方法统一注入（Hash 无副作用，语义模型必须走此入口）
    fn embed_query(&self, text: &str) -> Vec<f32> {
        self.embed(&format!("{BGE_QUERY_PREFIX}{text}"))
    }
    /// 返回 embedding 向量维度。
    fn dimension(&self) -> usize {
        EMBED_DIM
    }
    fn kind(&self) -> EmbedderKind;
}

/// 解析结果：降级时 inner 回落 Hash，degraded=true + reason 说明。
#[derive(Clone)]
pub struct ResolvedEmbedder {
    pub kind: EmbedderKind,
    pub inner: Arc<dyn Embedder>,
    pub degraded: bool,
    pub reason: Option<String>,
}

/// 转发实现：调用点（commands/rpc/dreamer）持有 Arc<ResolvedEmbedder> 时
/// 可直接调用 embed/embed_query/dimension/kind，无需到处解包 .inner。
/// kind() 返回解析后的实际种类（降级时为 Hash）。
impl Embedder for ResolvedEmbedder {
    fn embed(&self, text: &str) -> Vec<f32> {
        self.inner.embed(text)
    }
    fn embed_query(&self, text: &str) -> Vec<f32> {
        self.inner.embed_query(text)
    }
    fn dimension(&self) -> usize {
        self.inner.dimension()
    }
    fn kind(&self) -> EmbedderKind {
        self.kind
    }
}

/// 降级链三路径：文件缺失 / sha256 不匹配 / 加载失败 → 全部降级 Hash + degraded + reason，
/// 绝不 panic、绝不返回 Err。模型缺失是预期环境差异（R2.5.4）。
pub fn resolve_embedder(kind: EmbedderKind, model_dir: &Path, sha256: &str) -> ResolvedEmbedder {
    let degrade = |reason: String| ResolvedEmbedder {
        kind: EmbedderKind::Hash,
        inner: Arc::new(HashEmbedder),
        degraded: true,
        reason: Some(reason),
    };

    match kind {
        EmbedderKind::Hash => ResolvedEmbedder {
            kind: EmbedderKind::Hash,
            inner: Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        },
        EmbedderKind::BgeSmallZh | EmbedderKind::GteSmallZh => {
            let model_path = model_dir.join(kind.model_file());
            if !model_path.exists() {
                return degrade(format!("模型文件缺失: {}", model_path.display()));
            }
            if let Err(e) = verify_sha256(&model_path, sha256) {
                return degrade(format!("sha256 校验失败: {e}"));
            }
            match try_load_semantic(kind, model_dir) {
                Ok(inner) => ResolvedEmbedder {
                    kind,
                    inner,
                    degraded: false,
                    reason: None,
                },
                Err(e) => degrade(format!("语义模型加载失败: {e}")),
            }
        }
    }
}

/// 每次加载前重算比对；expected 为空串一律不合法（信任边界不给默认放行）
fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    if expected.is_empty() {
        return Err("sha256 为空串，不允许放行".to_string());
    }
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).map_err(|e| format!("读取失败: {e}"))?;
    let digest = Sha256::digest(&bytes);
    let hex = digest
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>();
    if hex == expected.to_lowercase() {
        Ok(())
    } else {
        Err("sha256 不匹配".to_string())
    }
}

#[cfg(feature = "semantic-embed")]
fn try_load_semantic(kind: EmbedderKind, model_dir: &Path) -> Result<Arc<dyn Embedder>, String> {
    semantic::load(kind, model_dir)
}

#[cfg(not(feature = "semantic-embed"))]
fn try_load_semantic(_kind: EmbedderKind, _model_dir: &Path) -> Result<Arc<dyn Embedder>, String> {
    Err("semantic-embed feature disabled".to_string())
}

pub struct HashEmbedder;

impl Embedder for HashEmbedder {
    fn embed(&self, text: &str) -> Vec<f32> {
        let chars: Vec<char> = text
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let mut vec = vec![0f32; EMBED_DIM];
        for n in 2..=3 {
            if chars.len() < n {
                continue;
            }
            for window in chars.windows(n) {
                let gram: String = window.iter().collect();
                use std::hash::Hasher;
                let mut h = std::collections::hash_map::DefaultHasher::new();
                std::hash::Hash::hash(&gram, &mut h);
                let hash = h.finish();
                let idx = (hash % EMBED_DIM as u64) as usize;
                let sign = if (hash >> 32) & 1 == 1 { 1.0 } else { -1.0 };
                vec[idx] += sign;
            }
        }
        normalize(&mut vec);
        vec
    }

    fn kind(&self) -> EmbedderKind {
        EmbedderKind::Hash
    }
}

pub fn normalize(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// 与 from_blob 同行为，但维度由调用方按行传入（读 embedding_dim 列）。
/// 维度不符 → 零向量 + 警告，不 panic。
pub fn from_blob_len(b: &[u8], expected: usize) -> Vec<f32> {
    let floats: Vec<f32> = b
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    if floats.len() != expected {
        eprintln!(
            "[Anima embedder] from_blob_len: dimension mismatch: got {} floats, expected {}. \
             Data may be corrupt — returning zero vector.",
            floats.len(),
            expected
        );
        return vec![0.0f32; expected];
    }
    floats
}

/// 兼容入口：固定按 EMBED_DIM(256) 校验。
pub fn from_blob(b: &[u8]) -> Vec<f32> {
    from_blob_len(b, EMBED_DIM)
}

/// 阈值查表 — 一处真相源（v1.2 新颖度 / v1.6 矛盾检测都读这里，禁止各自写死）
#[derive(Debug, Clone, PartialEq)]
pub struct Thresholds {
    pub cluster: f32,
    pub association: f32,
    pub dedup: f32,
}

pub fn thresholds_for(model: &str) -> Thresholds {
    match model {
        "bge-small-zh" => Thresholds {
            cluster: 0.85,
            association: 0.55,
            dedup: 0.92,
        },
        _ => Thresholds {
            cluster: 0.75,
            association: 0.40,
            dedup: 0.85, // hash 默认
        },
    }
}

/// 阈值配置覆盖 — 从 `anima.embedding.threshold_*` 读取（未配置为 `None` → 保留查表值）。
///
/// 设计: `thresholds_for(model)` 为默认表（一处真相源，v1.2 新颖度 / v1.6 矛盾检测都读这里）；
/// `ThresholdOverrides` 仅覆盖用户显式配置的键；所有 `None` 字段回退到默认表，保证
/// 「用户未配置」时与改造前逐位相等（见 `test_thresholds_with_cfg_is_bit_equal_to_table`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThresholdOverrides {
    pub cluster: Option<f32>,
    pub association: Option<f32>,
    pub dedup: Option<f32>,
}

impl ThresholdOverrides {
    /// 单处真相源：配置键 → 字段映射只在这里。
    /// `anima.embedding.threshold_cluster` / `threshold_association` / `threshold_dedup`；
    /// 读取失败或未配置 → `None`（不覆盖，行为不变）。
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        let get = |key: &str| cm.get::<f64>(key).map(|v| v as f32);
        Self {
            cluster: get("anima.embedding.threshold_cluster"),
            association: get("anima.embedding.threshold_association"),
            dedup: get("anima.embedding.threshold_dedup"),
        }
    }

    /// 从 AppHandle 解析（无 ConfigManager 时兜底全 `None` = 不覆盖，行为与改造前一致）。
    pub fn resolve<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Self {
        use tauri::Manager;
        app.try_state::<crate::config::ConfigManager<R>>()
            .map(|cm| Self::from_config(&cm))
            .unwrap_or_default()
    }

    /// 把覆盖应用到一张基础 `Thresholds`（`None` 字段保留原值）。
    pub fn apply(&self, base: Thresholds) -> Thresholds {
        Thresholds {
            cluster: self.cluster.unwrap_or(base.cluster),
            association: self.association.unwrap_or(base.association),
            dedup: self.dedup.unwrap_or(base.dedup),
        }
    }
}

/// 带配置覆盖的阈值查表入口（v1.2 新颖度 / v1.6 矛盾检测统一走这里）。
/// 未配置任何覆盖键时，结果与 `thresholds_for(model)` 逐位相等。
pub fn thresholds_with_cfg(model: &str, ov: &ThresholdOverrides) -> Thresholds {
    ov.apply(thresholds_for(model))
}

/// 语义模型加载（candle + tokenizers，semantic-embed feature 门控）
#[cfg(feature = "semantic-embed")]
mod semantic {
    use super::*;
    use candle_core::{Device, Tensor};
    use candle_nn::VarBuilder;
    use candle_transformers::models::bert::{BertModel, Config as BertConfig, DTYPE};
    use tokenizers::Tokenizer;

    /// A2 / R2.4.4：语义嵌入错误路径统一先脱敏再写 stderr（BgeEmbedder 无 AppHandle 可取）。
    /// 错误串为 tokenizer/candle 库内部信息，不含请求/响应体，但统一复用同一正则防后续演变泄漏。
    fn embed_err(msg: &str) {
        eprintln!("{}", crate::sanitize_log_message(msg));
    }

    pub struct BgeEmbedder {
        model: BertModel,
        tokenizer: Tokenizer,
        device: Device,
        kind: EmbedderKind,
    }

    pub fn load(kind: EmbedderKind, model_dir: &Path) -> Result<Arc<dyn Embedder>, String> {
        let device = Device::Cpu;
        let config_path = model_dir.join("config.json");
        let tokenizer_path = model_dir.join("tokenizer.json");
        let weights_path = model_dir.join(kind.model_file());

        let config_json: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&config_path).map_err(|e| format!("读取 config.json: {e}"))?,
        )
        .map_err(|e| format!("解析 config.json: {e}"))?;
        let config: BertConfig =
            serde_json::from_value(config_json).map_err(|e| format!("转换 BertConfig: {e}"))?;

        let tokenizer = Tokenizer::from_file(&tokenizer_path)
            .map_err(|e| format!("加载 tokenizer.json: {e}"))?;

        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(&[weights_path], DTYPE, &device)
                .map_err(|e| format!("加载 safetensors: {e}"))?
        };
        let model = BertModel::load(vb, &config).map_err(|e| format!("构建 BertModel: {e}"))?;

        Ok(Arc::new(BgeEmbedder {
            model,
            tokenizer,
            device,
            kind,
        }))
    }

    impl Embedder for BgeEmbedder {
        fn embed(&self, text: &str) -> Vec<f32> {
            let tokens = match self.tokenizer.encode(text, true) {
                Ok(t) => t,
                Err(e) => {
                    embed_err(&format!("[Anima embedder] tokenize failed: {e}"));
                    return vec![0.0f32; self.dimension()];
                }
            };
            let ids = match Tensor::new(tokens.get_ids().to_vec(), &self.device) {
                Ok(t) => t.unsqueeze(0),
                Err(e) => {
                    embed_err(&format!("[Anima embedder] ids tensor failed: {e}"));
                    return vec![0.0f32; self.dimension()];
                }
            };
            let ids = match ids {
                Ok(t) => t,
                Err(e) => {
                    embed_err(&format!("[Anima embedder] unsqueeze failed: {e}"));
                    return vec![0.0f32; self.dimension()];
                }
            };
            // candle 的签名是 `forward(input_ids, **token_type_ids**, attention_mask)`。
            // 单条序列（`encode(text, true)` 带模板、无 padding）⇒ type ids 全 0 是对的，
            // 而 attention_mask 应当**传 None**，让 candle 自己填 `ones_like`。
            // 原实现把同一个全 0 张量同时当这两样用，于是 `get_extended_attention_mask` 算出
            // `(1-0) * f32::MIN`：每个位置的注意力分数都被加上同一个 MIN（f32 下 `score + MIN`
            // 精度全丢，全成 MIN）⇒ softmax 退化成**对全序列的均匀注意力**，CLS 位拿到的是
            // "所有 value 的平均"而不是语义表征。数值有限 ⇒ 任何错误路径都不会触发，
            // 所以这条 bug 只会静默降级向量质量（评审 §7.52）。
            let type_ids = ids.zeros_like();
            let type_ids = match type_ids {
                Ok(t) => t,
                Err(e) => {
                    embed_err(&format!("[Anima embedder] token_type_ids failed: {e}"));
                    return vec![0.0f32; self.dimension()];
                }
            };
            let out = match self.model.forward(&ids, &type_ids, None) {
                Ok(o) => o,
                Err(e) => {
                    embed_err(&format!("[Anima embedder] forward failed: {e}"));
                    return vec![0.0f32; self.dimension()];
                }
            };
            // BGE 官方：CLS pooling（首 token 输出）+ L2 归一化
            let cls = match out
                .squeeze(0)
                .and_then(|t| t.narrow(0, 0, 1))
                .and_then(|t| t.squeeze(0))
            {
                Ok(t) => t,
                Err(e) => {
                    embed_err(&format!("[Anima embedder] cls extract failed: {e}"));
                    return vec![0.0f32; self.dimension()];
                }
            };
            match cls.to_vec1::<f32>() {
                Ok(mut v) => {
                    normalize(&mut v);
                    v
                }
                Err(e) => {
                    embed_err(&format!("[Anima embedder] to_vec1 failed: {e}"));
                    vec![0.0f32; self.dimension()]
                }
            }
        }

        fn dimension(&self) -> usize {
            self.kind.dim()
        }

        fn kind(&self) -> EmbedderKind {
            self.kind
        }
    }
}

/// 假权重夹具（评审 §7.52 / §7.54）：那 121 行 `mod semantic` 今天**没有任何一条断言** ——
/// CI 跑默认特性（不编译它），打开 feature 跑全套也只是"编译过"（§7.51 实测条数一条没多），
/// 因为真 BGE 权重既不在仓库也不在机器上。这里用一份**自造的极小 BERT**（config.json +
/// 手写但立刻 `Tokenizer::from_file` 回读校验的 tokenizer.json + 自己序列化的 safetensors）
/// 把整条链跑通：`resolve_embedder` 必须**不降级**，`BgeEmbedder::embed` 必须真的做前向。
///
/// 夹具跑起来后第一件事就是钉 §7.52：**语序不同的两句必须给出不同向量**。
/// 掩码被用反时（全 0 ⇒ candle 算成 `(1-0)*f32::MIN` ⇒ softmax 退化为均匀注意力），
/// 输出是 `mean_j(W_v x_j)`，而 `x_j = token_j + position_j`，取平均后语序信息相消
/// ⇒ 两句**逐维相等**。这条断言因此能把那个静默错误直接打成红。
#[cfg(all(test, feature = "semantic-embed"))]
mod semantic_fixture_tests {
    use super::{resolve_embedder, Embedder, EmbedderKind};
    use std::path::Path;

    // hidden_size 必须等于 EmbedderKind::BgeSmallZh.dim()，否则 dimension() 与实际输出长度
    // 不一致（那本身又是一个值得单独钉的坑）。
    const HIDDEN: usize = 512;
    const VOCAB: usize = 12;
    const HEADS: usize = 2;
    const INTER: usize = 64;
    const MAXPOS: usize = 32;
    const LAYERS: usize = 1;

    /// 确定性伪随机（夹具要可复现，且权重值本身没有语义）
    fn det(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (((s >> 40) as f64 / (1u64 << 24) as f64) - 0.5) as f32 * 0.04
            })
            .collect()
    }

    /// 手写 safetensors：8 字节小端头长 + JSON 头（补空格到 8 对齐）+ 拼接的 f32 数据段。
    fn safetensors_bytes(tensors: &[(String, Vec<usize>, Vec<f32>)]) -> Vec<u8> {
        let mut entries: Vec<String> = Vec::with_capacity(tensors.len());
        let mut body: Vec<u8> = Vec::new();
        let mut off: usize = 0;
        for (name, shape, data) in tensors {
            let start = off;
            for v in data {
                body.extend_from_slice(&v.to_le_bytes());
            }
            off += data.len() * 4;
            entries.push(format!(
                "\"{}\":{{\"dtype\":\"F32\",\"shape\":[{}],\"data_offsets\":[{},{}]}}",
                name,
                shape
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                start,
                off
            ));
        }
        let mut header = entries.join(",").into_bytes();
        header.insert(0, b'{');
        header.push(b'}');
        while (header.len() + 8) % 8 != 0 {
            header.push(b' ');
        }
        let mut out = Vec::with_capacity(8 + header.len() + body.len());
        out.extend_from_slice(&(header.len() as u64).to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(&body);
        out
    }

    fn w(name: &str, shape: &[usize], seed: u64) -> (String, Vec<usize>, Vec<f32>) {
        let n = shape.iter().product();
        (name.to_string(), shape.to_vec(), det(n, seed))
    }

    /// 张量名逐字照 candle `BertModel`（0.9.2）的 `BertEmbeddings::load` /
    /// `BertEncoder::load` / `BertLayer::load` 拼出来的路径 —— 它**没有 pooler**。
    fn tensors() -> Vec<(String, Vec<usize>, Vec<f32>)> {
        let h = [HIDDEN];
        let hh = [HIDDEN, HIDDEN];
        let ih = [INTER, HIDDEN];
        let hi = [HIDDEN, INTER];
        let mut t = vec![
            w("embeddings.word_embeddings.weight", &[VOCAB, HIDDEN], 1),
            w(
                "embeddings.position_embeddings.weight",
                &[MAXPOS, HIDDEN],
                2,
            ),
            w("embeddings.token_type_embeddings.weight", &[2, HIDDEN], 3),
            w("embeddings.LayerNorm.weight", &h, 4),
            w("embeddings.LayerNorm.bias", &h, 5),
        ];
        for l in 0..LAYERS {
            let p = format!("encoder.layer.{l}");
            let push = |t: &mut Vec<(String, Vec<usize>, Vec<f32>)>,
                        suffix: &str,
                        shape: [usize; 2],
                        seed: u64| {
                t.push(w(&(p.clone() + suffix), &shape, seed));
            };
            push(&mut t, ".attention.self.query.weight", hh, 10);
            push(&mut t, ".attention.self.key.weight", hh, 12);
            push(&mut t, ".attention.self.value.weight", hh, 14);
            push(&mut t, ".attention.output.dense.weight", hh, 16);
            push(&mut t, ".intermediate.dense.weight", ih, 20);
            push(&mut t, ".output.dense.weight", hi, 22);
            let push1 = |t: &mut Vec<(String, Vec<usize>, Vec<f32>)>,
                         suffix: &str,
                         shape: [usize; 1],
                         seed: u64| {
                t.push(w(&(p.clone() + suffix), &shape, seed));
            };
            push1(&mut t, ".attention.self.query.bias", h, 11);
            push1(&mut t, ".attention.self.key.bias", h, 13);
            push1(&mut t, ".attention.self.value.bias", h, 15);
            push1(&mut t, ".attention.output.dense.bias", h, 17);
            push1(&mut t, ".attention.output.LayerNorm.weight", h, 18);
            push1(&mut t, ".attention.output.LayerNorm.bias", h, 19);
            push1(&mut t, ".output.dense.bias", h, 23);
            push1(&mut t, ".output.LayerNorm.weight", h, 24);
            push1(&mut t, ".output.LayerNorm.bias", h, 25);
            t.push(w(&(p.clone() + ".intermediate.dense.bias"), &[INTER], 21));
        }
        // q/k 权重放大：det() 给的幅值是 ±0.02，512 维点积出来的分数接近 0 ⇒ softmax 本来就
        // 几乎均匀，"真实注意力"和"退化成均匀"的差异会小到与浮点噪声同量级（实测只差 1.2e-5，
        // 快照判据必然抖）。放大 80 倍让分数到 O(数十) ⇒ 注意力起尖峰，两者才分得开。
        for n in ["query", "key"] {
            let name = format!("encoder.layer.0.attention.self.{n}.weight");
            let e = t
                .iter_mut()
                .find(|e| e.0 == name)
                .expect("q/k 权重张量应当已建好");
            for v in e.2.iter_mut() {
                *v *= 80.0;
            }
        }
        t
    }

    fn write_fixture(dir: &Path) -> Vec<u8> {
        let cfg = serde_json::json!({
            "vocab_size": VOCAB,
            "hidden_size": HIDDEN,
            "num_hidden_layers": LAYERS,
            "num_attention_heads": HEADS,
            "intermediate_size": INTER,
            "hidden_act": "gelu",
            "hidden_dropout_prob": 0.0,
            "max_position_embeddings": MAXPOS,
            "type_vocab_size": 2,
            "initializer_range": 0.02,
            "layer_norm_eps": 1e-12,
            "pad_token_id": 0,
            "position_embedding_type": "absolute",
            "use_cache": false,
            "classifier_dropout": null,
            "model_type": "bert",
        });
        std::fs::write(dir.join("config.json"), cfg.to_string()).expect("写 config.json");

        // tokenizer.json：手写 HF 那套 schema（WordLevel + Whitespace 预分词 + [CLS]/[SEP] 模板），
        // 写完**立刻用同一个 crate 读回来** —— 读不回来就是夹具错，别让它冒充"模型加载失败"。
        let words = [
            "[UNK]", "[CLS]", "[SEP]", "cat", "dog", "chase", "chased", "the", "quick", "a", "b",
            "c",
        ];
        let mut vocab = serde_json::Map::new();
        for (i, wd) in words.iter().enumerate() {
            vocab.insert(wd.to_string(), serde_json::json!(i));
        }
        let added = |id: u32, content: &str| {
            serde_json::json!({
                "id": id, "content": content, "single_word": false,
                "lstrip": false, "rstrip": false, "normalized": false, "special": true
            })
        };
        let tk = serde_json::json!({
            "version": "1.0",
            "truncation": null,
            "padding": null,
            "added_tokens": [added(1, "[CLS]"), added(2, "[SEP]")],
            "normalizer": null,
            "pre_tokenizer": { "type": "Whitespace" },
            "post_processor": null,
            "decoder": null,
            "model": { "type": "WordLevel", "vocab": vocab, "unk_token": "[UNK]" }
        });
        std::fs::write(dir.join("tokenizer.json"), tk.to_string()).expect("写 tokenizer.json");
        tokenizers::Tokenizer::from_file(dir.join("tokenizer.json"))
            .expect("tokenizer.json 必须能被 tokenizers 读回来（读不回=夹具错，不是模型问题）");

        let bytes = safetensors_bytes(&tensors());
        std::fs::write(dir.join(EmbedderKind::BgeSmallZh.model_file()), &bytes).expect("写权重");
        bytes
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    }

    fn fixture_dir(tag: usize) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("yeli-semfixture-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建夹具目录");
        dir
    }

    #[test]
    fn fixture_makes_the_semantic_path_actually_run() {
        let dir = fixture_dir(1);
        let bytes = write_fixture(&dir);

        let resolved = resolve_embedder(EmbedderKind::BgeSmallZh, &dir, &sha256_hex(&bytes));
        assert!(
            !resolved.degraded,
            "假权重应当让 BGE 这条路真的加载成功（degraded 就说明夹具不合 candle 的期望）：reason={:?}",
            resolved.reason
        );
        assert_eq!(resolved.kind(), EmbedderKind::BgeSmallZh);

        let a = resolved.embed("cat chase dog");
        let b = resolved.embed("dog chase cat");
        assert_eq!(
            a.len(),
            EmbedderKind::BgeSmallZh.dim(),
            "输出维度必须等于 kind.dim()"
        );
        assert!(
            a.iter().any(|x| *x != 0.0),
            "全 0 输出说明 embed 走了某条降级分支（六条 Err 分支都返回 zeros）"
        );
        let norm = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!(
            (norm - 1.0).abs() < 1e-3,
            "BGE 出口必须 L2 归一化，实测 norm={norm}"
        );
        // 摘要：位置加权求和，对"每个分量的值与次序"都敏感（用来做 §7.52 的快照判据）
        let digest = a
            .iter()
            .enumerate()
            .fold(0f64, |acc, (i, x)| acc + (*x as f64) * (i as f64 + 1.0));
        // §7.52 的**行为级**回归钉（快照型）。两个数都是实跑量出来的，不是推算：
        //   正确形状（attention_mask 传 None ⇒ candle 填 ones）      → -67.378662623
        //   §7.52 的形状（把全 0 张量当 attention_mask）  →  -67.331785096
        // 差距 4.7e-2（相对量级 67）远大于浮点噪声 ⇒ 容差 1e-4 足够分开。
        // ⚠️ 这是快照，不是语义性质：candle 版本或 CPU 归约顺序变了都可能破；破了就重取快照
        //    并在提交说明里写清为什么变（别把断言删掉了事 —— 那等于把 §7.52 放回无人看守）。
        const GOLD_OK: f64 = -67.378662_623;
        const GOLD_BUG: f64 = -67.331785_096;
        assert!(
            (digest - GOLD_OK).abs() < 1e-4,
            "embed 输出摘要漂了：{digest:.9}（期望 {GOLD_OK:.9}）。若是实现真的变了，重取快照并说明原因"
        );
        assert!(
            (digest - GOLD_BUG).abs() > 1e-3,
            "输出摘要正好等于\"全 0 掩码\"那一版的值 ⇒ attention_mask 又被当成 token_type_ids 用了（§7.52）"
        );
        // ⚠️ 这里原本还钉着一条「语序不同的两句必须给出不同向量」，用来抓 §7.52 那条掩码 bug ——
        // 实测**否掉了**：把 attention_mask 换回全 0 张量后这条断言照样通过（2 passed）。
        // 原因是我漏了残差连接：每个 sublayer 都是 `x + LayerNorm(sublayer(x))`，位置 0 的
        // token 身份由残差直接带下去，所以即使注意力退化成均匀，置换语序仍然会改变输出。
        // ⇒ §7.52 的回归网目前只有静态锚（feature-gate 第 5 条）；行为级判据需要一个能区分
        //   "均匀注意力 vs 真实注意力"的量（例如手搭同权重的两层模型比对 attention 分布），
        //   这条没做，别把本测试当成"抓住了那个 bug"。

        // 全 0 输出说明走了某条降级分支（六条 Err 分支都返回 zeros）
        assert!(
            a.iter().any(|x| *x != 0.0),
            "embed 返回全 0 ⇒ 命中了某条静默降级分支"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 夹具本身也要被钉住：sha256 被改坏必须降级（信任边界不放行），
    /// 不能被"这份夹具能加载成功"反向掩盖。
    #[test]
    fn fixture_still_degrades_on_wrong_sha256() {
        let dir = fixture_dir(2);
        let bytes = write_fixture(&dir);
        let mut wrong = sha256_hex(&bytes);
        let last = if wrong.ends_with('0') { '1' } else { '0' };
        wrong.pop();
        wrong.push(last);
        let resolved = resolve_embedder(EmbedderKind::BgeSmallZh, &dir, &wrong);
        assert!(resolved.degraded, "sha256 被改坏却不降级 ⇒ 信任边界漏了");
        assert_eq!(resolved.kind(), EmbedderKind::Hash);
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_same_text_cosine_one() {
        let e1 = HashEmbedder.embed("我喜欢吃苹果");
        let e2 = HashEmbedder.embed("我喜欢吃苹果");
        let sim = cosine(&e1, &e2);
        assert!((sim - 1.0).abs() < 1e-4);
    }

    #[test]
    fn test_similar_text_higher_than_different() {
        let e1 = HashEmbedder.embed("我喜欢吃苹果");
        let e2 = HashEmbedder.embed("我爱吃苹果");
        let e3 = HashEmbedder.embed("今天天气不错");
        let sim_similar = cosine(&e1, &e2);
        let sim_diff = cosine(&e1, &e3);
        assert!(sim_similar > sim_diff);
    }

    #[test]
    fn test_blob_roundtrip() {
        let mut original = vec![0.0f32; EMBED_DIM];
        original[0] = 0.5;
        original[1] = -0.3;
        original[2] = 0.0;
        original[3] = 1.0;
        let blob = to_blob(&original);
        let restored = from_blob(&blob);
        assert_eq!(original.len(), restored.len());
        for (a, b) in original.iter().zip(restored.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn test_embed_dim() {
        let v = HashEmbedder.embed("测试");
        assert_eq!(v.len(), EMBED_DIM);
    }

    #[test]
    fn test_normalize_zero() {
        let mut v = vec![0f32; 10];
        normalize(&mut v);
        assert!(v.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn test_create_embedder_hash() {
        let e = create_embedder(EmbedderKind::Hash);
        let emb = e.embed("测试");
        assert_eq!(emb.len(), EMBED_DIM);
        assert_eq!(e.dimension(), EMBED_DIM);
    }

    #[test]
    fn test_hash_embedder_deterministic() {
        let e1 = HashEmbedder.embed("相同输入");
        let e2 = HashEmbedder.embed("相同输入");
        assert_eq!(e1, e2);
    }

    #[test]
    fn test_embedder_trait_object() {
        let e: Arc<dyn Embedder> = Arc::new(HashEmbedder);
        assert_eq!(e.dimension(), EMBED_DIM);
    }

    // ---- v1.1 语义升级新增 API ----

    #[test]
    fn test_embedder_kind_as_str() {
        assert_eq!(EmbedderKind::Hash.as_str(), "hash");
        assert_eq!(EmbedderKind::BgeSmallZh.as_str(), "bge-small-zh");
        assert_eq!(EmbedderKind::GteSmallZh.as_str(), "gte-small-zh");
    }

    #[test]
    fn test_embedder_kind_parse_kind() {
        assert_eq!(EmbedderKind::parse_kind("hash"), EmbedderKind::Hash);
        assert_eq!(
            EmbedderKind::parse_kind("bge-small-zh"),
            EmbedderKind::BgeSmallZh
        );
        assert_eq!(
            EmbedderKind::parse_kind("gte-small-zh"),
            EmbedderKind::GteSmallZh
        );
        assert_eq!(
            EmbedderKind::parse_kind("unknown-model"),
            EmbedderKind::Hash
        );
        assert_eq!(EmbedderKind::parse_kind(""), EmbedderKind::Hash);
    }

    #[test]
    fn test_embedder_kind_dim() {
        assert_eq!(EmbedderKind::Hash.dim(), 256);
        assert_eq!(EmbedderKind::BgeSmallZh.dim(), 512);
        assert_eq!(EmbedderKind::GteSmallZh.dim(), 512);
    }

    #[test]
    fn test_embedder_kind_model_file() {
        assert_eq!(EmbedderKind::Hash.model_file(), "");
        assert_eq!(EmbedderKind::BgeSmallZh.model_file(), "model.safetensors");
        assert_eq!(EmbedderKind::GteSmallZh.model_file(), "model.safetensors");
    }

    #[test]
    fn test_embed_query_uses_bge_prefix() {
        let q = "我家有只猫咪";
        let v_query = HashEmbedder.embed_query(q);
        let v_prefixed = HashEmbedder.embed(&format!("{BGE_QUERY_PREFIX}{q}"));
        assert_eq!(v_query, v_prefixed);
        let v_plain = HashEmbedder.embed(q);
        assert_ne!(v_query, v_plain, "query 侧必须注入 BGE 指令前缀");
    }

    #[test]
    fn test_embedder_kind_returns_kind() {
        let e = create_embedder(EmbedderKind::Hash);
        assert_eq!(e.kind(), EmbedderKind::Hash);
    }

    #[test]
    fn test_thresholds_for_hash() {
        let t = thresholds_for("hash");
        assert!((t.cluster - 0.75).abs() < 1e-6);
        assert!((t.association - 0.40).abs() < 1e-6);
        assert!((t.dedup - 0.85).abs() < 1e-6);
    }

    #[test]
    fn test_thresholds_for_bge() {
        let t = thresholds_for("bge-small-zh");
        assert!((t.cluster - 0.85).abs() < 1e-6);
        assert!((t.association - 0.55).abs() < 1e-6);
        assert!((t.dedup - 0.92).abs() < 1e-6);
    }

    #[test]
    fn test_thresholds_for_unknown_falls_back_to_hash() {
        let t = thresholds_for("no-such-model");
        assert!((t.cluster - 0.75).abs() < 1e-6);
        assert!((t.association - 0.40).abs() < 1e-6);
        assert!((t.dedup - 0.85).abs() < 1e-6);
    }

    /// 回归锚：未配置任何覆盖键时，`thresholds_with_cfg` 必须与 `thresholds_for` 逐位相等
    /// （否则「用户未配置」路径会发生行为漂移）。覆盖三种模型分支。
    #[test]
    fn test_thresholds_with_cfg_is_bit_equal_to_table_when_unset() {
        for m in ["hash", "bge-small-zh", "no-such-model"] {
            assert_eq!(
                thresholds_with_cfg(m, &ThresholdOverrides::default()),
                thresholds_for(m)
            );
        }
    }

    #[test]
    fn test_threshold_overrides_apply_only_set_keys() {
        let ov = ThresholdOverrides {
            cluster: Some(0.9),
            association: None,
            dedup: Some(0.95),
        };
        let t = thresholds_with_cfg("bge-small-zh", &ov);
        assert!((t.cluster - 0.9).abs() < 1e-6);
        assert!((t.association - 0.55).abs() < 1e-6, "未覆盖键保留查表值");
        assert!((t.dedup - 0.95).abs() < 1e-6);
    }

    #[test]
    fn test_threshold_overrides_default_is_all_none() {
        assert_eq!(
            ThresholdOverrides::default(),
            ThresholdOverrides {
                cluster: None,
                association: None,
                dedup: None
            }
        );
    }

    #[test]
    fn test_from_blob_len_roundtrip() {
        let mut original = vec![0.0f32; 512];
        original[0] = 0.5;
        original[1] = -0.3;
        original[511] = 1.0;
        let blob = to_blob(&original);
        let restored = from_blob_len(&blob, 512);
        assert_eq!(restored.len(), 512);
        for (a, b) in original.iter().zip(restored.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn test_from_blob_len_mismatch_returns_zero_vector() {
        let mut original = vec![0.0f32; 256];
        original[3] = 1.0;
        let blob = to_blob(&original);
        let restored = from_blob_len(&blob, 512);
        assert_eq!(restored.len(), 512);
        assert!(restored.iter().all(|x| *x == 0.0), "维度不符必须返回零向量");
    }

    #[test]
    fn test_from_blob_legacy_delegates_to_256() {
        let mut original = vec![0.0f32; EMBED_DIM];
        original[2] = 0.7;
        let blob = to_blob(&original);
        let restored = from_blob(&blob);
        assert_eq!(restored.len(), EMBED_DIM);
        assert!((restored[2] - 0.7).abs() < 1e-6);
    }

    #[test]
    fn test_verify_sha256_empty_expected_is_invalid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("model.safetensors");
        std::fs::write(&path, b"not-a-model").expect("write");
        assert!(verify_sha256(&path, "").is_err());
    }

    #[test]
    fn test_verify_sha256_missing_file_is_err() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("absent.safetensors");
        assert!(verify_sha256(&path, "abc123").is_err());
    }

    #[test]
    fn test_verify_sha256_match_and_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("model.safetensors");
        std::fs::write(&path, b"hello").expect("write");
        // sha256("hello")
        let good = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_sha256(&path, good).is_ok());
        assert!(verify_sha256(&path, &"deadbeef".repeat(8)).is_err());
    }

    #[test]
    fn test_resolve_embedder_hash_is_clean() {
        let r = resolve_embedder(EmbedderKind::Hash, std::path::Path::new(""), "");
        assert_eq!(r.kind, EmbedderKind::Hash);
        assert!(!r.degraded);
        assert!(r.reason.is_none());
    }

    #[test]
    fn test_resolve_embedder_bge_missing_file_degrades() {
        let dir = tempfile::tempdir().expect("tempdir");
        let r = resolve_embedder(EmbedderKind::BgeSmallZh, dir.path(), "");
        assert!(r.degraded, "模型文件缺失必须降级而非崩溃");
        assert_eq!(r.kind, EmbedderKind::Hash, "降级后必须回落 Hash");
        assert!(r.reason.is_some());
    }

    #[test]
    fn test_resolve_embedder_bge_sha_mismatch_degrades() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("model.safetensors");
        std::fs::write(&path, b"corrupted-model-bytes").expect("write");
        let r = resolve_embedder(
            EmbedderKind::BgeSmallZh,
            dir.path(),
            "0000000000000000000000000000000000000000000000000000000000000000",
        );
        assert!(r.degraded, "sha256 不匹配必须降级");
        assert_eq!(r.kind, EmbedderKind::Hash);
        assert!(r.reason.is_some());
    }
}
