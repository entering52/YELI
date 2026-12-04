// screenshot 原子工具 — Windows GDI 原生截屏（主屏）
// 成熟实现选型：GDI BitBlt + GetDIBits 是 Win32 经典截屏路径（零新重型依赖，
// windows-sys 已在依赖树）；PNG 编码用 png crate（纯 Rust）。
// 输出默认落 {appData}/screenshots/shot_<ts>.png，随后用 read_image 工具查看。

use std::path::{Path, PathBuf};

use crate::ai_chat::types::{DangerLevel, ToolDefinition};

/// TOOL_CATALOG 登记项（定义放本文件：mod.rs 受文件行数棘轮约束只许变小）
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "screenshot",
    danger: DangerLevel::Confirm,
    concurrent: false,
    report_safe: false,
    chat_tool: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// 模型看见的 schema（builtin_tool_definitions 引用）
pub fn tool_definition() -> ToolDefinition {
    ToolDefinition { name: "screenshot".into(), description: "截取主屏幕画面保存为 PNG（默认存到应用数据 screenshots 目录，可传 path 指定工作区内路径）。配合 read_image 工具即可查看屏幕内容（如确认界面状态、读取可视化结果）。注意：截图会捕获屏幕全部可见内容，仅在有实际需要时使用".into(),
        input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string","description":"输出 PNG 路径（可选，默认自动命名到应用数据目录）"}},"required":[]}),
        output_schema: None, danger_level: DangerLevel::Confirm }
}

/// GDI 截屏主屏 → RGBA 像素 + 尺寸
#[cfg(windows)]
fn capture_primary_screen() -> Result<(Vec<u8>, i32, i32), String> {
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, RGBQUAD, SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics;

    unsafe {
        let w = GetSystemMetrics(0); // SM_CXSCREEN
        let h = GetSystemMetrics(1); // SM_CYSCREEN
        if w <= 0 || h <= 0 {
            return Err("获取屏幕尺寸失败".into());
        }
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return Err("GetDC 失败".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
        let old = SelectObject(mem_dc, bmp);

        // SRCCOPY | CAPTUREBLT：含层叠窗口（部分硬件光标不捕获，属正常行为）
        let blit = BitBlt(mem_dc, 0, 0, w, h, screen_dc, 0, 0, SRCCOPY | CAPTUREBLT);

        let mut ok = blit != 0;
        let mut rgba: Vec<u8> = Vec::new();
        if ok {
            // 32bpp top-down（biHeight 取正 = top-down，免行序翻转）
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbReserved: 0,
                }; 1],
            };
            let buf_len = (w as usize) * (h as usize) * 4;
            let mut buf = vec![0u8; buf_len];
            let got = GetDIBits(
                mem_dc,
                bmp,
                0,
                h as u32,
                buf.as_mut_ptr().cast(),
                &mut bi,
                DIB_RGB_COLORS,
            );
            if got != 0 {
                // BGRA → RGBA（逐 4 字节交换 B/R）
                rgba = buf;
                for px in rgba.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
            } else {
                ok = false;
            }
        }

        // GDI 资源清理（失败路径同样走这里）
        SelectObject(mem_dc, old);
        DeleteObject(bmp as _);
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);

        if !ok {
            return Err("屏幕捕获失败（BitBlt/GetDIBits）".into());
        }
        Ok((rgba, w, h))
    }
}

/// RGBA → PNG
fn encode_png(rgba: &[u8], w: i32, h: i32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc
            .write_header()
            .map_err(|e| format!("PNG 头写入失败: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG 编码失败: {e}"))?;
    }
    Ok(out)
}

/// screenshot 工具入口：`{path?: string}`（默认 {appData}/screenshots/shot_<ts>.png）
pub(crate) async fn execute_screenshot_tool(
    args: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;

    let out_path: PathBuf = match v["path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => crate::ai_chat::tools::fs_tools::path_allowed(workspace, app_data, p, grant)?,
        _ => {
            let dir = app_data.join("screenshots");
            std::fs::create_dir_all(&dir).map_err(|e| format!("创建截图目录失败: {}", e))?;
            let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
            dir.join(format!("shot_{}.png", ts))
        }
    };

    #[cfg(windows)]
    {
        let (rgba, w, h) = capture_primary_screen()?;
        let png = encode_png(&rgba, w, h)?;
        std::fs::write(&out_path, &png).map_err(|e| format!("写入失败: {}", e))?;
        Ok(format!(
            "截屏完成：{}\n尺寸 {}x{}，PNG {} 字节。用 read_image 工具（file_path 参数传上述路径）查看画面内容。",
            out_path.display(),
            w,
            h,
            png.len()
        ))
    }
    #[cfg(not(windows))]
    Err("当前平台不支持截屏（仅 Windows）".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn test_encode_png_roundtrip() {
        // 2x1 红绿像素
        let rgba: Vec<u8> = vec![255, 0, 0, 255, 0, 255, 0, 255];
        let png = encode_png(&rgba, 2, 1).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        assert!(png.len() > 8);
    }

    #[test]
    fn test_capture_primary_screen_real() {
        // 真实 GDI 调用（测试机有桌面会话即通过；CI 无桌面时忽略）
        match capture_primary_screen() {
            Ok((rgba, w, h)) => {
                assert!(w > 0 && h > 0);
                assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
            }
            Err(e) => {
                // 无桌面会话环境（纯 CI）跳过而非失败
                eprintln!("capture skipped: {e}");
            }
        }
    }

    #[tokio::test]
    async fn test_screenshot_default_path_in_app_data() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = execute_screenshot_tool(
            "{}",
            tmp.path().to_str().unwrap(),
            tmp.path(),
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        )
        .await;
        // 有桌面会话：成功且文件在 appData 下；无会话：报捕获失败（也算路径逻辑正确）
        match ok {
            Ok(msg) => assert!(msg.contains("screenshots") && msg.contains("read_image")),
            Err(e) => assert!(e.contains("捕获") || e.contains("GetDC") || e.contains("平台")),
        }
    }
}
