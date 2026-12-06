use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
pub async fn anima_open_embedding_dir(app: AppHandle) -> Result<(), crate::error::ErrorPayload> {
    let dir = crate::anima::commands::resolve_model_dir(&app);
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)
            .map_err(|e| crate::error::AppError::Internal(e.to_string()))?;
        app.opener()
            .open_path(dir.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|e| crate::error::AppError::Internal(e.to_string()))
    })
    .await
    .map_err(|e| crate::error::AppError::Internal(e.to_string()))?
    .map_err(Into::into)
}
