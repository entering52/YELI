//! 一次性对照实验探针（2026-12-02）：验证语义嵌入三前提条件是否真的凑齐，
//! 并对比 Hash 与 BGE 在真实中文句子上的召回区分度差异。
//! 用法: cargo run -p yeli-core --example embed_probe --features semantic-embed
//!
//! ⚠️ **证据边界（2026-12-03 核验）**：这只是方向性实验——输入是下面 5 条手写句子，不读数据库、
//! 不跑真实记忆召回，模型目录与 SHA 也硬编码为本机路径。它**不能**证明「真实记忆召回明显更优」。
//! 默认构建不启用 `semantic-embed`（壳 crate 与 core 的默认 feature 都不含它），未启用时即使配置了
//! BGE 也会回退 Hash（`resolve_embedder` 返回 degraded + reason）。因此语义嵌入当前是**实验性、非生产默认**能力。
//! 若要宣称生产语义召回，需要：启用 feature + 用真实记忆库做 Hash/BGE 召回对照。

use std::path::Path;
use yeli_core::anima::embedder::{self, Embedder, EmbedderKind};

fn main() {
    let model_dir = Path::new("D:/Files/claude/Project/yeli/.semantic-models");
    let sha256 = "354763b9b1357bc9c44f62c6be2276321081ed2567773608c0d0785b61d5a026";

    let resolved = embedder::resolve_embedder(EmbedderKind::BgeSmallZh, model_dir, sha256);
    println!("kind = {:?}", resolved.kind);
    println!("degraded = {}", resolved.degraded);
    println!("reason = {:?}", resolved.reason);
    if resolved.degraded {
        println!("❌ 三前提条件没有真正凑齐——提前退出");
        return;
    }
    println!("✅ 三前提条件已凑齐，语义嵌入真的在跑");

    // 对照：同一批真实中文句子，分别用 Hash 与 BGE 算相似度矩阵。
    let hash = embedder::create_embedder(EmbedderKind::Hash);
    let sentences = [
        "今天天气真好，我们去公园散步吧",
        "今天天气真不错，适合出门走走",   // 与①语义接近、字面也接近
        "昨晚加班到很晚，项目终于上线了", // 与①②语义无关
        "昨天晚上工作到很晚，系统终于发布了", // 与③语义接近、字面不同（同义词替换）
        "猫喜欢躺在阳光下睡觉",           // 完全不相关的第三类
    ];

    let hash_embs: Vec<Vec<f32>> = sentences.iter().map(|s| hash.embed(s)).collect();
    let bge_embs: Vec<Vec<f32>> = sentences.iter().map(|s| resolved.embed(s)).collect();

    println!("\n== Hash 余弦相似度矩阵 ==");
    print_matrix(&hash_embs);
    println!("\n== BGE 余弦相似度矩阵 ==");
    print_matrix(&bge_embs);

    println!("\n== 关键对照：②与①(字面接近,语义接近) vs ④与③(字面远,语义接近,同义替换) ==");
    let hash_21 = embedder::cosine(&hash_embs[1], &hash_embs[0]);
    let hash_43 = embedder::cosine(&hash_embs[3], &hash_embs[2]);
    let bge_21 = embedder::cosine(&bge_embs[1], &bge_embs[0]);
    let bge_43 = embedder::cosine(&bge_embs[3], &bge_embs[2]);
    println!(
        "Hash: ②vs① = {hash_21:.4}   ④vs③(同义替换,字面远) = {hash_43:.4}   差值 = {:.4}",
        hash_21 - hash_43
    );
    println!(
        "BGE : ②vs① = {bge_21:.4}   ④vs③(同义替换,字面远) = {bge_43:.4}   差值 = {:.4}",
        bge_21 - bge_43
    );
    println!("\n解读：Hash 是字符 n-gram，对④vs③这种同义词替换、字面重叠很少的情况应该明显失灵（相似度骤降）；");
    println!("若 BGE 真的理解语义，④vs③应该仍然保持较高相似度（接近②vs①的水平）。");
    println!("若两者在④vs③上表现接近，说明这批样本还不够区分，需要换更强的同义改写样本。");
}

fn print_matrix(embs: &[Vec<f32>]) {
    for i in 0..embs.len() {
        let row: Vec<String> = (0..embs.len())
            .map(|j| format!("{:.3}", embedder::cosine(&embs[i], &embs[j])))
            .collect();
        println!("  [{i}] {}", row.join("  "));
    }
}
