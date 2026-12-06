use tauri::{AppHandle, Manager};

pub(super) fn persona_prompt(saved: Option<&str>) -> String {
    const DEFAULT: &str = include_str!("../../../../../../src/core/persona/default.txt");
    let saved = saved.unwrap_or_default();
    if saved.trim().is_empty() {
        DEFAULT.trim().to_owned()
    } else {
        saved.to_owned()
    }
}

pub(crate) fn resolve_persona<R: tauri::Runtime>(app: &AppHandle<R>) -> String {
    let saved = app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<serde_json::Value>("persona"));
    persona_prompt(
        saved
            .as_ref()
            .and_then(|v| v.get("prompt"))
            .and_then(|v| v.as_str()),
    )
}
