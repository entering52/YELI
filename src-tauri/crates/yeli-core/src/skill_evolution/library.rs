// skill_evolution/library.rs — Harness² 的「改进库」（harnessing 级递归的持久记忆）
//
// 对应 Harness² core/library.py：每完成一轮改进，把「每条编辑的观察效果」与至多一条可迁移经验
// （cue / lesson / evidence / confidence）写进库；下一轮的 INV / DOM 提案与合成阶段先读库再动手。
// 与原版的差异：
// - 原版按 domain 分目录、存整棵 harness 树；夜璃只有一个「域」（本机用户），harness 就是技能清单，
//   终稿已经进 staging，所以库里只存经验与编辑行，不重复存技能全文。
// - 原版的「选择」由盲选 LLM 完成；夜璃的选择是**用户采纳/放弃**（evolution_adopt / evolution_discard），
//   所以每条经验带 status（pending → adopted / discarded），渲染给下一轮时已采纳的排在前面、被否决的标注谨慎参考。
// 持久化：`{appData}/evolution_library.json`，失败只 warn 不阻断（与 harvest / staging 同一契约）。

use serde::{Deserialize, Serialize};

const MAX_ENTRIES: usize = 60;
/// 渲染进提示词的最多条数（已采纳的先列，其余按新到旧补满）
const RENDER_LIMIT: usize = 8;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EditRow {
    pub component: String,
    #[serde(default)]
    pub candidates: String,
    #[serde(default)]
    pub change: String,
    #[serde(default)]
    pub observed: String,
    /// helped | hurt | no observed effect | confounded
    #[serde(default)]
    pub verdict: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Experience {
    pub cue: String,
    pub lesson: String,
    pub evidence: String,
    #[serde(default)]
    pub confidence: String,
}

impl Experience {
    /// 与 library.py::has_experience 同义：三个核心字段都非空才算一条经验
    pub fn is_complete(&self) -> bool {
        !self.cue.trim().is_empty()
            && !self.lesson.trim().is_empty()
            && !self.evidence.trim().is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryEntry {
    pub id: String,
    pub created_at: u64,
    /// 本轮作为基线证据的任务 ID
    pub task_ids: Vec<String>,
    /// 终稿进入 staging 的提案 ID（用户裁决时据此回写 status）
    pub proposal_ids: Vec<String>,
    pub edits: Vec<EditRow>,
    pub experience: Option<Experience>,
    /// pending | adopted | discarded | kept_base
    pub status: String,
}

#[derive(Default)]
pub struct Library {
    entries: Vec<LibraryEntry>,
}

impl Library {
    pub fn load(app_data: &std::path::Path) -> Self {
        let entries = std::fs::read_to_string(app_data.join("evolution_library.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<LibraryEntry>>(&t).ok())
            .unwrap_or_default();
        Self { entries }
    }

    pub fn save(&self, app_data: &std::path::Path) {
        match serde_json::to_string_pretty(&self.entries) {
            Ok(text) => {
                if let Err(e) = std::fs::write(app_data.join("evolution_library.json"), text) {
                    tracing::warn!(target: "SkillEvolution", "改进库落盘失败（本轮经验下次启动就没了）: {e}");
                }
            }
            Err(e) => tracing::warn!(target: "SkillEvolution", "改进库序列化失败: {e}"),
        }
    }

    #[cfg(test)]
    pub fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    pub fn push(&mut self, entry: LibraryEntry) {
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_ENTRIES);
    }

    /// 用户裁决回写：含该提案的条目改为 adopted / discarded。返回是否有条目被改动。
    pub fn mark_proposal(&mut self, proposal_id: &str, status: &str) -> bool {
        let mut changed = false;
        for e in self.entries.iter_mut() {
            if e.proposal_ids.iter().any(|p| p == proposal_id) && e.status != status {
                // 同一轮有多条提案：任一被采纳即整轮记为 adopted（采纳比放弃信息量大，不被后续放弃覆盖）
                if e.status == "adopted" && status == "discarded" {
                    continue;
                }
                e.status = status.to_string();
                changed = true;
            }
        }
        changed
    }

    /// 渲染给下一轮提案/合成阶段读的文本（库为空 ⇒ 空串）
    pub fn render(&self) -> String {
        let mut picked: Vec<&LibraryEntry> = self
            .entries
            .iter()
            .filter(|e| e.status == "adopted" && e.experience.is_some())
            .take(RENDER_LIMIT)
            .collect();
        for e in &self.entries {
            if picked.len() >= RENDER_LIMIT {
                break;
            }
            if e.status != "adopted" && e.experience.is_some() {
                picked.push(e);
            }
        }
        let mut out = Vec::new();
        for e in picked {
            let Some(x) = &e.experience else { continue };
            let tag = match e.status.as_str() {
                "adopted" => "用户已采纳",
                "discarded" => "用户放弃了这一轮的提案，谨慎参考",
                "kept_base" => "这一轮最终未改动 harness",
                _ => "待用户裁决",
            };
            out.push(format!(
                "- [{tag}] cue：{}\n  lesson：{}\n  evidence：{}\n  confidence：{}",
                x.cue.trim(),
                x.lesson.trim(),
                x.evidence.trim(),
                x.confidence.trim()
            ));
        }
        out.join("\n")
    }
}
