// src-tauri/src/builtin_model.rs
// 所属层级：L2 基础服务层
// 职责：内置默认 Live2D 模型的资源路径解析（dev/prod 双模式），返回 model.model3.json 绝对路径
// 对应规则：限制.md #48 / R6.1.2（模型禁打包进前端 bundle；Tauri resources 随包允许，与 sherpa 同机制）

use tauri::{AppHandle, Manager};

/// 内置默认模型相对 resources 目录的固定路径。
/// 模型资产放 `src-tauri/resources/models/ele_a0/`，NSIS 经 `bundle.resources`
/// 原样拷入 `<resource_dir>/resources/models/ele_a0/`（与 sherpa 打包路径语义一致）。
const BUILTIN_MODEL_JSON: &str = "models/ele_a0/model.model3.json";

/// 内置默认模型的 model.model3.json 绝对路径。
/// - dev：`cwd/resources/models/ele_a0/model.model3.json`（cargo run 工作目录 = src-tauri）
/// - prod：`<resource_dir>/resources/models/ele_a0/model.model3.json`（随 bundle.resources 打包）
///
/// 文件不存在返回 `None` → 前端走空态引导（上传第一个模型），而非加载幻影路径进 error。
/// 解析模式与 `sherpa::resolve_model_dir` 一致——资源路径收敛在 Rust 侧，前端不猜路径。
#[tauri::command]
pub fn get_builtin_model_path(app: AppHandle) -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    let dev = cwd.join("resources").join(BUILTIN_MODEL_JSON);
    if dev.is_file() {
        return Some(dev.to_string_lossy().into_owned());
    }
    let resource_dir = app.path().resource_dir().ok()?;
    let prod = resource_dir.join("resources").join(BUILTIN_MODEL_JSON);
    if prod.is_file() {
        return Some(prod.to_string_lossy().into_owned());
    }
    None
}
