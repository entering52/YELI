// L3 Agent 核心 — 视觉原子工具 `vision`（读图 + 截屏，action 区分）
// 职责: Agent 识图能力。
//   - action=read：读取图片文件 → 规范化入库 → 返回 `[image:sha256:...]` 引用；
//   - action=screenshot：Windows GDI 原生截屏（主屏）→ 落 PNG → **直接入库**并返回同样的引用，
//     省掉「先截屏、再读图」两次调用。
// 设计参考 D:\Cache\tex\deepseek-harness packages/fs/tool-fs/src/read-image.ts：
//   工具返回文本信封 + 附件引用（sha256），不内联 base64 进会话历史/DB；
//   base64 编码延迟到 LLM 请求体构建阶段（stream.rs expand_image_markers）。
// 存储/规范化已下沉到 image_store.rs（2026-08-22 对齐 harness v0.1.1-rc.2 持久层）：
//   - content-addressed 持久存储（app_data/attachments/img），进程重启后引用仍有效
//   - 入场规范化：长边 ≤2048px、≤2MiB、按内容重编码（GIF 取首帧）
// 截屏成熟实现选型：GDI BitBlt + GetDIBits 是 Win32 经典截屏路径（零新重型依赖，
// windows-sys 已在依赖树）；PNG 编码用 png crate（纯 Rust）。

use std::path::{Path, PathBuf};

use crate::ai_chat::types::{DangerLevel, ToolDefinition};

/// TOOL_CATALOG 登记项（读图 + 截屏合并为单一 `vision`；定义放本文件：
/// mod.rs 受文件行数棘轮约束只许变小）。目录等级取最严的 Confirm（截屏捕获全部可见内容）；
/// 实际等级由 `effective_danger_level` 按 action 细分（read → Safe；screenshot → Confirm）。
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "vision",
    danger: DangerLevel::Confirm,
    concurrent: false,
    report_safe: false,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_SLOW_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// `vision` 的全部 action（schema 枚举、错误提示与危险分级单测共用）。
pub(crate) const VISION_ACTIONS: &[&str] = &["screenshot", "read"];

/// 模型看见的 schema（builtin_tool_definitions 引用）。
pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "vision".into(),
        description: "视觉工具，用 action 选择：read 读取图片文件（PNG/JPEG/WebP/GIF，仅限工作区与应用数据目录，单张上限 5MB）并获得视觉理解，需 file_path；screenshot 截取主屏幕画面（默认存到应用数据 screenshots 目录，可传 path 指定工作区内的 PNG 保存路径），截屏后直接入库并返回 [image:sha256:...] 引用，无需再调用 read——注意截图会捕获屏幕全部可见内容，仅在有实际需要时使用（如确认界面状态、读取可视化结果）。图片入场自动规范化（长边≤2048px、≤2MiB、GIF 取首帧）并以内容寻址持久存储，进程重启后引用仍有效；返回的 [image:sha256:...] 引用在发送给模型时自动展开成图片本体，需要当前模型支持图片输入".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":VISION_ACTIONS,"description":"read=读图片文件；screenshot=截主屏"},
            "file_path":{"type":"string","description":"read：图片文件路径（工作区或应用数据目录内）"},
            "path":{"type":"string","description":"screenshot：输出 PNG 路径（可选，默认自动命名到应用数据目录）"}
        },"required":["action"]}),
        output_schema: None,
        danger_level: DangerLevel::Confirm,
    }
}

/// `vision` 工具入口：按 `action` 分流。
pub(crate) async fn execute_vision_tool(
    args: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    match v["action"].as_str().map(str::trim).unwrap_or_default() {
        "read" => read_image_file(args, workspace, app_data, grant).await,
        "screenshot" => screenshot_and_admit(args, workspace, app_data, grant).await,
        "" => Err(format!("缺少 action 参数（{}）", VISION_ACTIONS.join("/"))),
        other => Err(format!(
            "未知 action: {other}（允许 {}）",
            VISION_ACTIONS.join("/")
        )),
    }
}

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

/// `vision` 的 read action：`{file_path: string}`
/// 返回文本信封（含 `[image:sha256:...]` 引用标记），图片本体在请求构建时展开。
async fn read_image_file(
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
        "无法读取 \"{}\": vision read 仅支持 PNG/JPEG/WebP/GIF",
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

/// 单次截屏的像素数上限（8K×8K 级，RGBA 约 256MiB）：挡住「脏矩形 / 溢出尺寸」把内存吃光。
const MAX_CAPTURE_PIXELS: u64 = 64 * 1024 * 1024;

/// 截屏尺寸校验（纯函数，各平台可测）：宽高必须为正，且像素总数不超上限。
fn validate_capture_size(w: i32, h: i32) -> Result<(), String> {
    if w <= 0 || h <= 0 {
        return Err(format!("截屏尺寸无效：{w}x{h}"));
    }
    if (w as u64) * (h as u64) > MAX_CAPTURE_PIXELS {
        return Err(format!("截屏尺寸过大：{w}x{h}"));
    }
    Ok(())
}

/// 显示器矩形 (left, top, right, bottom) → 截屏参数 (left, top, w, h)。
/// 退化 / 反向 / 溢出的矩形返回 None（调用方回退主屏）。
fn monitor_capture_rect(l: i32, t: i32, r: i32, b: i32) -> Option<(i32, i32, i32, i32)> {
    let w = r.checked_sub(l)?;
    let h = b.checked_sub(t)?;
    (w > 0 && h > 0).then_some((l, t, w, h))
}

/// GDI 截屏主屏 → RGBA 像素 + 尺寸（主屏恒在虚拟桌面原点 (0,0)）
#[cfg(windows)]
fn capture_primary_screen() -> Result<(Vec<u8>, i32, i32), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics;
    // SAFETY: 只读系统度量查询。
    let (w, h) = unsafe { (GetSystemMetrics(0), GetSystemMetrics(1)) }; // SM_CXSCREEN / SM_CYSCREEN
    if w <= 0 || h <= 0 {
        return Err("获取屏幕尺寸失败".into());
    }
    capture_rect_rgba(0, 0, w, h)
}

/// `hwnd` 所在显示器的完整矩形（虚拟桌面坐标）；句柄为 0 / 查询失败 → None。
#[cfg(windows)]
fn monitor_rect_for_hwnd(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    if hwnd == 0 {
        return None;
    }
    // SAFETY: MonitorFromWindow 对失效句柄按 DEFAULTTONEAREST 返回最近显示器（不会崩溃）；
    // MONITORINFO 为纯数据结构，cbSize 按要求填写后由系统写入。
    unsafe {
        let mon = MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return None;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return None;
        }
        let r = mi.rcMonitor;
        monitor_capture_rect(r.left, r.top, r.right, r.bottom)
    }
}

/// 截取 `hwnd` 所在**显示器**的全屏画面 → 内存 RGBA + 尺寸（不编码、不落盘）。
/// 副屏上的窗口截的是副屏而不是主屏；`hwnd == 0` 或显示器查询失败时安全回退主屏。
/// 非 Windows 平台返回明确错误。
pub(crate) fn capture_monitor_rgba_for_hwnd(hwnd: isize) -> Result<(Vec<u8>, i32, i32), String> {
    #[cfg(windows)]
    {
        match monitor_rect_for_hwnd(hwnd) {
            Some((l, t, w, h)) => capture_rect_rgba(l, t, w, h),
            None => capture_primary_screen(),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Err("当前平台不支持截屏（仅 Windows）".into())
    }
}

/// GDI 截取虚拟桌面上的一块矩形 → RGBA 像素 + 尺寸。
/// 坐标是虚拟桌面坐标（副屏可为负值）；宽高必须为正且不超 `MAX_CAPTURE_PIXELS`。
pub(crate) fn capture_rect_rgba(
    left: i32,
    top: i32,
    w: i32,
    h: i32,
) -> Result<(Vec<u8>, i32, i32), String> {
    validate_capture_size(w, h)?;
    #[cfg(windows)]
    {
        capture_rect_gdi(left, top, w, h)
    }
    #[cfg(not(windows))]
    {
        let _ = (left, top);
        Err("当前平台不支持截屏（仅 Windows）".into())
    }
}

#[cfg(windows)]
fn capture_rect_gdi(left: i32, top: i32, w: i32, h: i32) -> Result<(Vec<u8>, i32, i32), String> {
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, RGBQUAD, SRCCOPY,
    };

    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return Err("GetDC 失败".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
        let old = SelectObject(mem_dc, bmp);

        // SRCCOPY | CAPTUREBLT：含层叠窗口（部分硬件光标不捕获，属正常行为）
        let blit = BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            screen_dc,
            left,
            top,
            SRCCOPY | CAPTUREBLT,
        );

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
pub(crate) fn encode_png(rgba: &[u8], w: i32, h: i32) -> Result<Vec<u8>, String> {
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

/// 一次截屏的产物：落盘路径 + 尺寸 + PNG 字节（入库免二次读盘）。
struct Shot {
    path: PathBuf,
    width: i32,
    height: i32,
    png: Vec<u8>,
}

/// 截屏落盘：`{path?: string}`（默认 {appData}/screenshots/shot_<ts>.png）。
/// 仅 action=screenshot 使用（主屏）；环境感知 L2 直接走 `capture_monitor_rgba_for_hwnd` 的内存路径。
async fn capture_shot(
    args: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<Shot, String> {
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
        let (rgba, width, height) = capture_primary_screen()?;
        let png = encode_png(&rgba, width, height)?;
        std::fs::write(&out_path, &png).map_err(|e| format!("写入失败: {}", e))?;
        Ok(Shot {
            path: out_path,
            width,
            height,
            png,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = out_path;
        Err("当前平台不支持截屏（仅 Windows）".into())
    }
}

/// `vision` 的 screenshot action：截屏落盘 → 规范化入库 → 返回 `[image:sha256:...]` 引用
/// （信封与 read 同形，模型无需再调一次读图）。
async fn screenshot_and_admit(
    args: &str,
    workspace: &str,
    app_data: &Path,
    grant: &crate::ai_chat::tools::path_gate::PathGrant,
) -> Result<String, String> {
    let shot = capture_shot(args, workspace, app_data, grant).await?;
    crate::ai_chat::tools::image_store::init_root(app_data);
    let image = crate::ai_chat::tools::image_store::admit(&shot.png)
        .map_err(|e| format!("截屏已保存到 {}，但入库失败: {}", shot.path.display(), e))?;
    Ok(format!(
        "<path>{}</path>\n<type>image</type>\n<content>\n截屏完成：屏幕 {}x{}，已规范化为 {} 图片 {}×{}（{} 字节）并持久存储，已加载到本轮上下文\n</content>\n[image:{}]",
        shot.path.display(),
        shot.width,
        shot.height,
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
        let err = futures_block(read_image_file(
            "{}",
            ws.to_str().unwrap(),
            &ws,
            &crate::ai_chat::tools::path_gate::PathGrant::none(),
        ));
        assert!(err.unwrap_err().contains("file_path"));
        // 非图片扩展名
        let err = futures_block(read_image_file(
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
        let out = futures_block(read_image_file(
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

    #[test]
    fn test_vision_dispatch_rejects_missing_and_unknown_action() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        let none = crate::ai_chat::tools::path_gate::PathGrant::none();
        for bad in ["{}", r#"{"action":""}"#, r#"{"action":"zoom"}"#] {
            let err = futures_block(execute_vision_tool(bad, ws, tmp.path(), &none)).unwrap_err();
            for a in VISION_ACTIONS {
                assert!(err.contains(a), "错误文案应列出允许的 action `{a}`: {err}");
            }
        }
    }

    #[test]
    fn test_vision_read_action_routes_to_file_reader() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap();
        let none = crate::ai_chat::tools::path_gate::PathGrant::none();
        // read 缺 file_path → 走读图分支的参数校验（而非 screenshot）
        let err = futures_block(execute_vision_tool(
            r#"{"action":"read"}"#,
            ws,
            tmp.path(),
            &none,
        ))
        .unwrap_err();
        assert!(err.contains("file_path"), "{err}");
    }

    #[test]
    fn test_validate_capture_size_rejects_bad_rects() {
        assert!(validate_capture_size(1920, 1080).is_ok());
        for (w, h) in [(0, 10), (10, 0), (-1, 10), (10, -5), (0, 0), (i32::MIN, 1)] {
            let e = validate_capture_size(w, h).unwrap_err();
            assert!(e.contains("无效"), "{w}x{h}: {e}");
        }
        // 像素总数超上限（用 u64 乘法，i32::MAX² 也不溢出）
        for (w, h) in [(i32::MAX, i32::MAX), (16_385, 16_385)] {
            let e = validate_capture_size(w, h).unwrap_err();
            assert!(e.contains("过大"), "{w}x{h}: {e}");
        }
        assert!(validate_capture_size(8192, 8192).is_ok(), "恰到上限放行");
    }

    /// 参数校验先于任何平台调用：脏参数在各平台都是 Err，不会碰 GDI。
    #[test]
    fn test_capture_rect_rgba_validates_before_capturing() {
        assert!(capture_rect_rgba(0, 0, 0, 100)
            .unwrap_err()
            .contains("无效"));
        assert!(capture_rect_rgba(-1920, 0, 100, -1)
            .unwrap_err()
            .contains("无效"));
        assert!(capture_rect_rgba(0, 0, i32::MAX, i32::MAX)
            .unwrap_err()
            .contains("过大"));
    }

    #[test]
    fn test_monitor_capture_rect_handles_secondary_and_degenerate() {
        // 主屏 / 右侧副屏 / 左侧副屏（负坐标）
        assert_eq!(
            monitor_capture_rect(0, 0, 1920, 1080),
            Some((0, 0, 1920, 1080))
        );
        assert_eq!(
            monitor_capture_rect(1920, 0, 3840, 1080),
            Some((1920, 0, 1920, 1080))
        );
        assert_eq!(
            monitor_capture_rect(-1280, -200, 0, 824),
            Some((-1280, -200, 1280, 1024))
        );
        // 退化 / 反向 / 溢出 → None（调用方回退主屏）
        assert_eq!(monitor_capture_rect(0, 0, 0, 1080), None);
        assert_eq!(monitor_capture_rect(100, 0, 50, 10), None);
        assert_eq!(monitor_capture_rect(i32::MIN, 0, i32::MAX, 10), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn test_capture_is_a_clear_error_off_windows() {
        assert!(capture_monitor_rgba_for_hwnd(0)
            .unwrap_err()
            .contains("仅 Windows"));
        assert!(capture_rect_rgba(0, 0, 10, 10)
            .unwrap_err()
            .contains("仅 Windows"));
    }

    #[cfg(windows)]
    mod screenshot_tests {
        use super::super::*;

        /// hwnd=0 / 无效句柄 → 回退主屏（或最近显示器），尺寸与像素长度自洽；
        /// 无桌面会话环境（纯 CI）跳过而非失败。
        #[test]
        fn test_capture_monitor_for_hwnd_falls_back_safely() {
            for hwnd in [0isize, 0x7fff_ffff] {
                match capture_monitor_rgba_for_hwnd(hwnd) {
                    Ok((rgba, w, h)) => {
                        assert!(w > 0 && h > 0, "hwnd={hwnd:#x}");
                        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
                    }
                    Err(e) => eprintln!("capture skipped: {e}"),
                }
            }
            // 主屏小块真实截取：origin 取 (0,0) 一块 8x8，像素长度严格等于 w*h*4
            if let Ok((rgba, w, h)) = capture_rect_rgba(0, 0, 8, 8) {
                assert_eq!((w, h, rgba.len()), (8, 8, 8 * 8 * 4));
            }
        }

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

        /// 截屏 action：直接入库并返回 `[image:sha256:…]` 引用（无需再调 read）；
        /// 无桌面会话环境报捕获失败也算路径逻辑正确。
        #[tokio::test]
        async fn test_vision_screenshot_returns_image_ref() {
            let _lock = crate::ai_chat::tools::image_store::TEST_LOCK.lock();
            let tmp = tempfile::tempdir().unwrap();
            let ok = execute_vision_tool(
                r#"{"action":"screenshot"}"#,
                tmp.path().to_str().unwrap(),
                tmp.path(),
                &crate::ai_chat::tools::path_gate::PathGrant::none(),
            )
            .await;
            match ok {
                Ok(msg) => {
                    assert!(
                        msg.contains("screenshots"),
                        "默认落 appData/screenshots: {msg}"
                    );
                    assert!(msg.contains("[image:sha256:"), "应直接给出图片引用: {msg}");
                }
                Err(e) => assert!(e.contains("捕获") || e.contains("GetDC") || e.contains("平台")),
            }
        }
    }
}
