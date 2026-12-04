//! L3 Agent 核心层 — Anima 记忆灵魂系统
//! 职责: 记忆嵌入/灵魂引擎/仓库/检索/命令
//! 规则: R3.4.1, R3.4.2, R8.6.4
//!
//! 2026-12-04（docs/重点anima.md 阶段二）：梦境（dreamer/dream_writer/dream_store）、
//! 性格演化（persona/persona_edges）、生物节律（rhythm）三套模块已下线；
//! 本地钟点/勿扰窗/情绪基线常量见 `clock`，矛盾判定的 LLM 调用抽象见 `llm_caller`。

pub mod ann;
pub mod backup;
pub mod clock;
pub mod commands;
pub mod conn;
pub mod core_profile;
pub mod db;
pub mod embedder;
pub mod graph;
pub mod immune;
pub mod lifecycle;
pub mod llm_caller;
pub mod memory_book;
pub mod model;
pub mod recall;
pub mod relations;
pub mod repository;
pub mod retrieval;
pub mod soul;
pub mod spontaneous;

#[cfg(test)]
mod e2e;
#[cfg(test)]
#[path = "immune/revision_tests.rs"]
mod immune_revision_tests;
