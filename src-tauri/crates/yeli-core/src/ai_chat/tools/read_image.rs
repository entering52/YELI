// read_image 原子工具 — Agent 识图能力
// 设计参考 D:\Cache\tex\deepseek-harness packages/fs/tool-fs/src/read-image.ts：
//   工具返回文本信封 + 附件引用（sha256），不内联 base64 进会话历史/DB；
//   base64 编码延迟到 LLM 请求体构建阶段（stream.rs expand_image_markers）。
// 存储/规范化已下沉到 image_store.rs（2026-08-22 对齐 harness v0.1.1-rc.2 持久层）：
//   - content-addressed 持久存储（app_data/attachments/img），进程重启后引用仍有效
//   - 入场规范化：长边 ≤2048px、≤2MiB、按内容重编码（GIF 取首帧）
// 本文件仅保留：路径门禁、扩展名预过滤、源字节上限、魔数校验、结果信封。

use std::path::Path;

/// 单图源字节上限（对齐 harness DEFAULT_MAX_IMAGE_BYTES；工具描述文档化约束）
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// 扩展名 → media type（入场预过滤；真实格式由 image_store 解码判定）
fn media_type_for_path(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg") | Some("jpeg") => Some("image/jpeg"),
        Some("webp") => Some("image/webp"),
        Some("gif") => Some("image/gif"),
        _ => None,
    }
}

/// read_image 工具入口：`{file_path: string}`
/// 返回文本信封（含 `[image:sha256:...]` 引用标记），图片本体在请求构建时展开。
pub(crate) async fn execute_read_image_tool(
    args: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let file_path = v["file_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("file_path 必须为非空字符串")?;

    let path =
        crate::ai_chat::tools::fs_tools::path_allowed(workspace, app_data, file_path, grant)?;
    let media_type = media_type_for_path(&path).ok_or(format!(
        "无法读取 \"{}\": read_image 仅支持 PNG/JPEG/WebP/GIF",
        file_path
    ))?;

    let meta =
        std::fs::metadata(&path).map_err(|e| format!("无法读取 \"{}\": {}", file_path, e))?;
    if meta.is_dir() {
        return Err(format!("无法读取 \"{}\": 是目录而非文件", file_path));
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "图片过大（{} 字节 > 上限 {} 字节）",
            meta.len(),
            MAX_IMAGE_BYTES
        ));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("读取失败: {}", e))?;
    // 简单魔数校验：扩展名声明与实际格式严重不符时提前失败，避免 vision 端 400
    let magic_ok = match media_type {
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G']),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF8"),
        // webp 是 RIFF 容器
        "image/webp" => bytes.starts_with(b"RIFF"),
        _ => true,
    };
    if !magic_ok {
        return Err(format!(
            "无法读取 \"{}\": 扩展名声明 {} 但文件内容是其他格式（请改名后重试）",
            file_path, media_type
        ));
    }

    // 存储根幂等初始化（工具与 RPC 各自兜底，正常路径由 app setup 先行初始化）
    crate::ai_chat::tools::image_store::init_root(app_data);
    let image = crate::ai_chat::tools::image_store::admit(&bytes)
        .map_err(|e| format!("无法读取 \"{}\": {}", file_path, e))?;
    Ok(format!(
        "<path>{}</path>\n<type>image</type>\n<content>\n{} 图片，{}×{}，{} 字节（已规范化并持久存储），已加载到本轮上下文\n</content>\n[image:{}]",
        path.display(),
        image.media_type,
        image.width,
        image.height,
        image.bytes,
        image.id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_media_type_routing() {
        assert_eq!(media_type_for_path(Path::new("a.png")), Some("image/png"));
        assert_eq!(media_type_for_path(Path::new("a.JPG")), Some("image/jpeg"));
        assert_eq!(media_type_for_path(Path::new("a.bmp")), None);
        assert_eq!(media_type_for_path(Path::new("a.txt")), None);
    }

    #[test]
    fn test_execute_rejects_bad_ext_and_missing_param() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_path_buf();
        // 缺参数
        let err = futures_block(execute_read_image_tool(
            "{}",
            ws.to_str().unwrap(),
            &ws,
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        ));
        assert!(err.unwrap_err().contains("file_path"));
        // 非图片扩展名
        let err = futures_block(execute_read_image_tool(
            r#"{"file_path":"a.bmp"}"#,
            ws.to_str().unwrap(),
            &ws,
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        ));
        assert!(err.unwrap_err().contains("仅支持"));
    }

    #[test]
    fn test_execute_admits_real_png_with_marker() {
        let _lock = crate::ai_chat::tools::image_store::TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        crate::ai_chat::tools::image_store::init_root(tmp.path());
        crate::ai_chat::tools::image_store::mem_clear();
        let png = crate::ai_chat::tools::image_store::test_png_bytes(3, 3, [0, 128, 255]);
        let src = tmp.path().join("shot.png");
        std::fs::write(&src, &png).unwrap();
        let out = futures_block(execute_read_image_tool(
            // json! 宏自动转义 Windows 路径反斜杠（裸 format! 会产出非法 \U 转义）
            &serde_json::json!({ "file_path": src.display().to_string() }).to_string(),
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        ))
        .expect("真实 PNG 应入场成功");
        assert!(out.contains("[image:sha256:"), "信封必须含引用标记: {out}");
        assert!(out.contains("3×3"), "信封应报告规范化尺寸: {out}");
        // 引用可查（入场即缓存）
        let id = out
            .split("[image:")
            .nth(1)
            .and_then(|s| s.strip_suffix(']'))
            .expect("提取 id");
        assert!(crate::ai_chat::tools::image_store::lookup(id).is_some());
    }

    /// 同步包装（工具本体无 await 点，直接 block）
    fn futures_block<F: std::future::Future<Output = Result<String, String>>>(
        fut: F,
    ) -> Result<String, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(fut)
    }
}
