// 0xC0000139 修复（与 app 壳 build.rs 同源，见其 L97-113 注释）：
// tauri-build 的 embed-resource 只给主 exe 嵌 manifest（rustc-link-arg-bins），
// `cargo test -p yeli-core` 的 lib 测试 exe 没有 manifest → 加载器绑定
// comctl32 v5.82 → TaskDialogIndirect 等 v6 导出不存在 →
// STATUS_ENTRYPOINT_NOT_FOUND，测试进程启动即崩（此前一度误判为
// sherpa-onnx 静态库问题）。
// 骨架对齐拆出 yeli-core crate 后，其 libtest exe 脱离了 app 壳 build.rs
// 的覆盖范围，需在包内复刻同一嵌入逻辑；manifest 字节与 app 壳共用同一份。
// 参考: tauri-apps/tauri#13419 / #13948 / #13954
fn main() {
    #[cfg(windows)]
    embed_windows_manifest();
    emit_builtin_stickers();
}

/// 内置表情字节表（send_sticker 的 IM 通道要用图片字节上传 QQ 富媒体）：
/// public/stickers 是 webview 静态资源，打包后后端读不到文件，故编译期嵌入。
/// 生成到 OUT_DIR（不污染工作区），sticker.rs 经 include! 引入。
fn emit_builtin_stickers() {
    use std::fmt::Write as _;
    let dir =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
            .join("../../../public/stickers");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .expect("public/stickers 目录缺失")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .collect();
    entries.sort();
    let mut code = String::from("pub static BUILTIN_STICKER_BYTES: &[(&str, &[u8])] = &[\n");
    for p in entries {
        let name = p
            .file_name()
            .expect("file_name")
            .to_string_lossy()
            .to_string();
        // 不 canonicalize（Windows 会引入 \\?\ 前缀）；CARGO_MANIFEST_DIR 已是绝对路径，
        // 带 .. 的绝对路径 include_bytes! 可正常打开。统一正斜杠避免转义。
        let path = p.to_string_lossy().replace('\\', "/");
        writeln!(code, "    (\"{name}\", include_bytes!(\"{path}\")),")
            .expect("写生成代码缓冲失败");
    }
    code.push_str("];\n");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"))
        .join("stickers_builtin.rs");
    std::fs::write(out, code).expect("写 stickers_builtin.rs 失败");
}

#[cfg(windows)]
fn embed_windows_manifest() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .ok()
        .and_then(|dir| {
            let m = dir.join("..").join("..").join("windows-app-manifest.xml");
            m.exists().then_some(m)
        })
        .expect("windows-app-manifest.xml not found at src-tauri root");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
}
