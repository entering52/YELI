// 图片附件统一存储（2026-08-22，参考 deepseek-harness attachment-local 三层架构的持久层）：
//   1) 入场规范化：解码 → EXIF 方向 → 长边 ≤2048px 降采样 → 按内容重编码
//      （低色彩→PNG/WebP、透明→WebP/PNG、不透明→JPEG，质量 85/80 阶梯）→ ≤2MiB
//      字节上限（超限按最小产物等比收缩重试）；干净源（8-bit、无方向变换、限内）
//      原字节直通，保留内容寻址去重性质。GIF 取首帧。
//   2) content-addressed 持久存储：app_data/attachments/img/<hex[0:2]>/<hex>.<ext>，
//      sha256 即 id；进程重启后历史中的 [image:sha256:...] 引用仍然有效。
//   3) 内存 LRU base64 缓存（容量 8）前置，磁盘按需回填——请求构建期 lookup 免解码。
// 与 harness 的差异（按本项目规模裁剪）：无 prepare/commit 两段式批量发布、无请求
// 版本 variantId 缓存层（本地单路由，规范化结果即请求版本，见 stream.rs 预算裁剪）。

use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader,
};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// 入场源字节上限（解码前；vision action=read 工具另有 5MB 文档化限制）
const MAX_SOURCE_BYTES: usize = 20 * 1024 * 1024;
/// 规范化长边上限（像素）
const NORM_MAX_DIMENSION: u32 = 2048;
/// 规范化产物字节上限
const NORM_MAX_BYTES: usize = 2 * 1024 * 1024;
/// 重编码质量阶梯（对齐 harness NORMALIZATION_QUALITIES 前两档）
const QUALITIES: [u8; 2] = [85, 80];
/// 内存 base64 缓存容量（FIFO 淘汰最旧；磁盘兜底故无需更大）
const MEM_CAP: usize = 8;

// ── 全局状态 ──

/// 存储根（app_data/attachments/img）。setup 与 ImageAdmit RPC 幂等初始化；
/// 未初始化时降级为纯内存（单测/降级路径），此时引用不跨重启。
static ROOT: LazyLock<parking_lot::RwLock<Option<PathBuf>>> =
    LazyLock::new(|| parking_lot::RwLock::new(None));

struct CachedImage {
    media_type: &'static str,
    data_b64: String,
    seq: u64,
}

static MEM: LazyLock<parking_lot::Mutex<(HashMap<String, CachedImage>, u64)>> =
    LazyLock::new(|| parking_lot::Mutex::new((HashMap::new(), 0)));

/// 初始化存储根（幂等）。root = app_data/attachments/img。
pub fn init_root(app_data: &Path) {
    *ROOT.write() = Some(app_data.join("attachments").join("img"));
}

fn root() -> Option<PathBuf> {
    ROOT.read().clone()
}

/// 入场结果：引用事实（对齐 harness ImageAttachmentRef 的本项目裁剪版）
pub struct ImageRef {
    pub id: String,
    pub media_type: &'static str,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    /// 持久化绝对路径（root 未初始化时为空 PathBuf）
    pub path: PathBuf,
}

fn media_type_of_format(f: ImageFormat) -> &'static str {
    match f {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::WebP => "image/webp",
        ImageFormat::Gif => "image/gif",
        _ => "application/octet-stream",
    }
}

fn ext_of(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => "png",
    }
}

fn media_type_of_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// 校验引用 id 形状（sha256:<64 hex>），返回 hex 部分
fn parse_id(id: &str) -> Option<&str> {
    let hex = id.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

// ── 规范化 ──

struct Normalized {
    data: Vec<u8>,
    media_type: &'static str,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy)]
enum OutFormat {
    Png,
    Jpeg(u8),
    /// image 0.25 的 WebPEncoder 仅支持无损编码（无质量参数）——低色彩/透明
    /// 场景无损通常不劣于 PNG/JPEG 有损，超限时由 normalize 收缩逻辑降尺寸重试
    WebP,
}

impl OutFormat {
    fn media_type(self) -> &'static str {
        match self {
            OutFormat::Png => "image/png",
            OutFormat::Jpeg(_) => "image/jpeg",
            OutFormat::WebP => "image/webp",
        }
    }
}

fn encode_with(img: &DynamicImage, fmt: OutFormat) -> Result<Vec<u8>, String> {
    match fmt {
        OutFormat::Png => {
            let mut out = Vec::new();
            if img.color().has_alpha() {
                let res = img.to_rgba8();
                PngEncoder::new(&mut out).write_image(
                    res.as_raw(),
                    res.width(),
                    res.height(),
                    ExtendedColorType::Rgba8,
                )
            } else {
                let res = img.to_rgb8();
                PngEncoder::new(&mut out).write_image(
                    res.as_raw(),
                    res.width(),
                    res.height(),
                    ExtendedColorType::Rgb8,
                )
            }
            .map_err(|e| format!("PNG 编码失败: {e}"))?;
            Ok(out)
        }
        OutFormat::Jpeg(q) => {
            let mut out = Vec::new();
            let res = img.to_rgb8();
            JpegEncoder::new_with_quality(&mut out, q)
                .write_image(
                    res.as_raw(),
                    res.width(),
                    res.height(),
                    ExtendedColorType::Rgb8,
                )
                .map_err(|e| format!("JPEG 编码失败: {e}"))?;
            Ok(out)
        }
        OutFormat::WebP => {
            let mut out = Vec::new();
            let res = img.to_rgba8();
            WebPEncoder::new_lossless(&mut out)
                .write_image(
                    res.as_raw(),
                    res.width(),
                    res.height(),
                    ExtendedColorType::Rgba8,
                )
                .map_err(|e| format!("WebP 编码失败: {e}"))?;
            Ok(out)
        }
    }
}

/// 低色彩采样分类（对齐 harness hasLowColourCount）：≤128px 最近邻缩样，5-bit 量化
/// 颜色数 ≤256 视为低色彩（截图/图表类）→ PNG 优先保文字锐度。
fn is_low_colour(img: &DynamicImage) -> bool {
    let thumb = img.resize(128, 128, FilterType::Nearest);
    let rgba = thumb.to_rgba8();
    let mut colours = std::collections::HashSet::with_capacity(257);
    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        colours.insert(
            ((r >> 3) as u16) << 12
                | ((g >> 3) as u16) << 8
                | ((b >> 3) as u16) << 4
                | (a >> 3) as u16,
        );
        if colours.len() > 256 {
            return false;
        }
    }
    true
}

/// 确定性规范化（provider 无关）：同输入必同输出（固定滤波器/质量/编码器），
/// content-address 稳定的前提。
fn normalize(bytes: &[u8]) -> Result<Normalized, String> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "无法识别图片格式".to_string())?;
    let format = reader
        .format()
        .ok_or("无法识别图片格式（仅支持 PNG/JPEG/WebP/GIF）")?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return Err(format!("不支持的图片格式: {format:?}"));
    }
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("图片解码失败: {e}"))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("图片解码失败: {e}"))?;
    // image 0.25：apply_orientation 原地变换（返回 ()）
    img.apply_orientation(orientation);

    // 直通：干净源（非 GIF/动画常见载体、无方向变换、8-bit、限内）原字节入库。
    // 同源文件 → 同 id（去重），且免去一次重编码质量损失。
    let is_8bit = matches!(
        img.color(),
        image::ColorType::L8
            | image::ColorType::La8
            | image::ColorType::Rgb8
            | image::ColorType::Rgba8
    );
    if matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) && orientation == Orientation::NoTransforms
        && is_8bit
        && bytes.len() <= NORM_MAX_BYTES
        && img.width().max(img.height()) <= NORM_MAX_DIMENSION
    {
        return Ok(Normalized {
            data: bytes.to_vec(),
            media_type: media_type_of_format(format),
            width: img.width(),
            height: img.height(),
        });
    }

    // 初始目标尺寸：长边 ≤2048 等比缩（不放大）
    let long = img.width().max(img.height()).max(1);
    let (mut w, mut h) = if long <= NORM_MAX_DIMENSION {
        (img.width(), img.height())
    } else {
        let s = NORM_MAX_DIMENSION as f64 / long as f64;
        (
            (((img.width() as f64) * s).round() as u32).max(1),
            (((img.height() as f64) * s).round() as u32).max(1),
        )
    };
    let has_alpha = img.color().has_alpha();
    let low_colour = is_low_colour(&img);

    loop {
        let resized = if w == img.width() && h == img.height() {
            img.clone()
        } else {
            img.resize_exact(w, h, FilterType::Lanczos3)
        };
        // 编码次序（对齐 harness encodingAttemptsAtSize）：低色彩 PNG 优先、
        // 透明 WebP 优先（PNG 兜底）、不透明 JPEG 优先
        let attempts: Vec<OutFormat> = if low_colour {
            vec![OutFormat::Png, OutFormat::WebP]
        } else if has_alpha {
            vec![OutFormat::WebP, OutFormat::Png]
        } else {
            vec![OutFormat::Jpeg(QUALITIES[0]), OutFormat::Jpeg(QUALITIES[1])]
        };
        let mut smallest: Option<usize> = None;
        for a in attempts {
            let Ok(data) = encode_with(&resized, a) else {
                continue;
            };
            if data.len() <= NORM_MAX_BYTES {
                return Ok(Normalized {
                    data,
                    media_type: a.media_type(),
                    width: w,
                    height: h,
                });
            }
            smallest = Some(smallest.map_or(data.len(), |s: usize| s.min(data.len())));
        }
        if w == 1 && h == 1 {
            break;
        }
        // 全部超限 → 依据最小产物等比收缩（sqrt×0.95 缓冲，步长 ≥10%，对齐 harness）
        let base = smallest.unwrap_or(NORM_MAX_BYTES).max(1);
        let scale = ((NORM_MAX_BYTES as f64 / base as f64).sqrt() * 0.95).clamp(0.1, 0.9);
        w = (((w as f64) * scale).floor() as u32).max(1);
        h = (((h as f64) * scale).floor() as u32).max(1);
    }
    Err("图片无法在字节上限内编码".to_string())
}

// ── 存取 ──

fn mem_insert(id: &str, media_type: &'static str, data_b64: String) {
    let mut guard = MEM.lock();
    let (map, seq) = &mut *guard;
    *seq += 1;
    map.insert(
        id.to_string(),
        CachedImage {
            media_type,
            data_b64,
            seq: *seq,
        },
    );
    while map.len() > MEM_CAP {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| v.seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        } else {
            break;
        }
    }
}

fn mem_get(id: &str) -> Option<(&'static str, String)> {
    let guard = MEM.lock();
    guard.0.get(id).map(|s| (s.media_type, s.data_b64.clone()))
}

/// 图片入场：规范化 → sha256 → 持久化（tmp+rename 原子落盘，同 id 并发去重）
/// → 内存缓存。返回引用事实。
pub fn admit(bytes: &[u8]) -> Result<ImageRef, String> {
    if bytes.is_empty() {
        return Err("图片为空".to_string());
    }
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(format!(
            "图片过大（{} 字节 > 上限 {} 字节）",
            bytes.len(),
            MAX_SOURCE_BYTES
        ));
    }
    let normalized = normalize(bytes)?;
    let hex = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(&normalized.data))
    };
    let id = format!("sha256:{hex}");

    let mut stored_path = PathBuf::new();
    if let Some(root) = root() {
        let dir = root.join(&hex[..2]);
        let path = dir.join(format!("{hex}.{}", ext_of(normalized.media_type)));
        if !path.exists() {
            std::fs::create_dir_all(&dir).map_err(|e| format!("附件目录创建失败: {e}"))?;
            let tmp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
            std::fs::write(&tmp, &normalized.data).map_err(|e| format!("附件写入失败: {e}"))?;
            if let Err(e) = std::fs::rename(&tmp, &path) {
                let _ = std::fs::remove_file(&tmp);
                // rename 失败（不是因为目标已存在——std rename 会直接替换；如杀软占住句柄）：同 id = 同内容，
                // 对象已在盘上 → 保留既有对象；否则才是真失败
                if !path.exists() {
                    return Err(format!("附件持久化失败: {e}"));
                }
            }
        }
        stored_path = path;
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(&normalized.data);
    mem_insert(&id, normalized.media_type, b64);
    Ok(ImageRef {
        id,
        media_type: normalized.media_type,
        bytes: normalized.data.len() as u64,
        width: normalized.width,
        height: normalized.height,
        path: stored_path,
    })
}

/// 按引用 id 取附件（media_type, base64）：内存命中 → 磁盘回填。
/// 未命中（文件缺失/损坏）返回 None（序列化端标记失效）。
pub fn lookup(id: &str) -> Option<(&'static str, String)> {
    if let Some(hit) = mem_get(id) {
        return Some(hit);
    }
    let (path, media_type) = ref_path(id)?;
    let bytes = std::fs::read(&path).ok()?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    mem_insert(id, media_type, b64.clone());
    Some((media_type, b64))
}

/// 按引用 id 移除附件（内存缓存逐出 + 持久化文件删除）。
/// 消费方：env_perception L2 屏幕摘要（安全审查 F1，2026-08-31）——屏幕截图
/// 只活在摘要请求体内，不永久留档。返回 true = 至少删除了一个存储层。
///
/// ⚠️ content-addressed 语义边界：同 sha256 = 同字节。若用户聊天中恰好发过
/// 与某张截图**逐字节相同**的图片（全屏截图场景概率≈0——需像素级一致），
/// 移除后该历史消息的图片标记会按既有失效语义显示占位。这是隐私优先的
/// 有意取舍：屏幕历史不留档 > 极端同哈希碰撞下的历史回看。
pub fn remove_ref(id: &str) -> bool {
    let mut removed = false;
    {
        let mut guard = MEM.lock();
        removed |= guard.0.remove(id).is_some();
    }
    if let Some((path, _)) = ref_path(id) {
        removed |= std::fs::remove_file(&path).is_ok();
    }
    removed
}

/// 按引用 id 查字节量（预算规划用，不解码不读盘体）：内存 b64 折算 → 磁盘 metadata。
pub fn lookup_bytes(id: &str) -> Option<u64> {
    if let Some((_, b64)) = mem_get(id) {
        return Some((b64.len() / 4 * 3) as u64);
    }
    let (path, _) = ref_path(id)?;
    std::fs::metadata(&path).ok().map(|m| m.len())
}

/// 按引用 id 解析持久化路径与 media type（前端渲染历史消息用）：bucket 目录扫描
/// `<hex>.*`，ext → media type。id 形状非法 / 根未初始化 / 对象缺失 → None。
///
/// 本 bucket 未命中时回落**外部 bucket 解析钩子**（见 EXTERNAL_RESOLVER）。
pub fn ref_path(id: &str) -> Option<(PathBuf, &'static str)> {
    match ref_path_local(id) {
        Some(hit) => Some(hit),
        None => EXTERNAL_RESOLVER.get().and_then(|f| f(id)),
    }
}

/// 媒体生成物（`app_data/media`）的解析钩子，由 media 模块在 setup 时注册。
///
/// 为什么不把生成图直接 admit 进本模块的 bucket：本模块的不变式是「进来的字节都
/// 经过 `normalize()`」（image_store.rs:214-226 + 235-315），4K 原图塞进来会被重压缩
/// （用户拿不到原图，验收 B1 破），而绕过 normalize 又会让请求体图片预算失控。
/// 但 `[image:sha256:…]` 这个引用命名空间**必须统一**，否则模型下一轮引用不到自己
/// 生成的图（验收 B4）。→ 两个 bucket、一个命名空间，靠这一个回落点缝合。
///
/// 用 `fn` 指针而不是 trait/object：只有一个实现、无状态，且依赖方向保持正确
/// （media 反向注册进来，image_store 不认识 media）。
static EXTERNAL_RESOLVER: std::sync::OnceLock<fn(&str) -> Option<(PathBuf, &'static str)>> =
    std::sync::OnceLock::new();

/// 注册外部 bucket 解析器（进程级一次；重复注册被忽略）。
pub fn set_external_resolver(f: fn(&str) -> Option<(PathBuf, &'static str)>) {
    let _ = EXTERNAL_RESOLVER.set(f);
}

fn ref_path_local(id: &str) -> Option<(PathBuf, &'static str)> {
    let hex = parse_id(id)?;
    let root = root()?;
    let bucket = root.join(&hex[..2]);
    let prefix = format!("{hex}.");
    let entry = std::fs::read_dir(&bucket)
        .ok()?
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with(&prefix))?;
    let ext = entry.path().extension()?.to_str()?.to_ascii_lowercase();
    let media_type = media_type_of_ext(&ext)?;
    Some((entry.path(), media_type))
}

/// 提取消息文本中全部 `[image:sha256:<hex>]` 引用 id（stream.rs 序列化端扫描用）
pub fn extract_image_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("[image:sha256:") {
        let after = &rest[pos + "[image:sha256:".len()..];
        if let Some(end) = after.find(']') {
            let hex = &after[..end];
            if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                ids.push(format!("sha256:{hex}"));
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    ids
}

// ── 测试 ──
// test-helpers feature：app 壳 rpc.rs 的 ImageAdmit 集成测试跨 crate 复用
// 这些辅助项（dev-dependencies 启用该 feature；生产构建不编译）。

/// 全局 ROOT/MEM 并行测试串行化（同 config::TEST_STORE_LOCK 模式）
#[cfg(any(test, feature = "test-helpers"))]
pub static TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// TEST_LOCK guard 包装：guard 需持有至测试结束（跨 await 正是串行化的目的），
/// 裸 parking_lot::MutexGuard 会触发 clippy::await_holding_lock 误报——newtype 隔离
/// （该 lint 按类型路径匹配，type alias 透明故不生效）。
#[cfg(any(test, feature = "test-helpers"))]
pub struct TestLockGuard(#[allow(dead_code)] parking_lot::MutexGuard<'static, ()>);

/// 获取 image_store 测试串行锁 guard（跨 await 持有的异步测试用）。
#[cfg(any(test, feature = "test-helpers"))]
pub fn test_lock() -> TestLockGuard {
    TestLockGuard(TEST_LOCK.lock())
}

#[cfg(any(test, feature = "test-helpers"))]
pub fn mem_clear() {
    MEM.lock().0.clear();
}

/// 构造真实 PNG 字节（测试用；png 0.17 为主依赖）
#[cfg(any(test, feature = "test-helpers"))]
pub fn test_png_bytes(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..w * h {
            data.extend_from_slice(&color);
        }
        writer.write_image_data(&data).expect("png pixels");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_admit_lookup_roundtrip_and_persist() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        mem_clear();
        let png = test_png_bytes(4, 4, [255, 0, 0]);
        let r = admit(&png).expect("直通 PNG 应入场成功");
        // 干净小图直通：字节不变 → id = 原字节摘要
        assert_eq!(r.media_type, "image/png");
        assert_eq!(r.width, 4);
        assert_eq!(r.height, 4);
        assert_eq!(r.bytes as usize, png.len());
        assert!(r.path.exists(), "必须落盘: {}", r.path.display());
        let (mt, b64) = lookup(&r.id).expect("内存命中");
        assert_eq!(mt, "image/png");
        assert_eq!(b64, base64::engine::general_purpose::STANDARD.encode(&png));
        // 重启模拟：清内存 → 磁盘回填
        mem_clear();
        let (mt2, b642) = lookup(&r.id).expect("磁盘回填命中");
        assert_eq!(mt2, "image/png");
        assert_eq!(b642, b64, "磁盘内容与内存一致");
        // ref_path 解析
        let (path, mt3) = ref_path(&r.id).expect("ref_path 命中");
        assert_eq!(mt3, "image/png");
        assert!(path.ends_with(format!("{}.png", &r.id["sha256:".len()..])));
    }

    /// remove_ref 往返（F1 回归锚定）：admit → remove_ref → 双层（内存+磁盘）
    /// 均不可见；幂等重删返回 false；未知 id 安全 no-op。
    #[test]
    fn test_remove_ref_evicts_both_layers() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        mem_clear();
        let png = test_png_bytes(6, 6, [0, 200, 100]);
        let r = admit(&png).expect("入场成功");
        assert!(r.path.exists());
        // 双层在场
        assert!(lookup(&r.id).is_some());
        // 移除 → 返回 true（至少一层命中；此处两层都有）
        assert!(remove_ref(&r.id));
        // 双层均不可见
        assert!(lookup(&r.id).is_none(), "内存已逐出");
        mem_clear(); // 保险清内存后仍无磁盘可回填
        assert!(lookup(&r.id).is_none(), "磁盘已删除");
        assert!(!r.path.exists(), "持久化文件已删除");
        // 幂等：再次移除同 id → false；未知 id no-op 不 panic
        assert!(!remove_ref(&r.id));
        assert!(!remove_ref("sha256:deadbeef"));
        // 移除不影响其他附件
        let r2 = admit(&test_png_bytes(8, 8, [90, 20, 180])).unwrap();
        assert!(lookup(&r2.id).is_some());
    }

    #[test]
    fn test_admit_downscales_large_source() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        mem_clear();
        // 3000x2000 单色 PNG：直通条件不满足（长边超限）→ 规范化路径。
        // 单色 → 低色彩 → PNG 编码；3000→2048 降采样。
        let png = test_png_bytes(3000, 2000, [10, 20, 30]);
        let r = admit(&png).expect("大图应入场成功");
        assert!(
            r.width.max(r.height) <= NORM_MAX_DIMENSION,
            "{}x{}",
            r.width,
            r.height
        );
        assert!(r.bytes as usize <= NORM_MAX_BYTES);
        // 原图宽高比 3:2 → 缩后仍 3:2
        assert_eq!(r.width, 2048);
        assert_eq!(r.height, 1365);
    }

    #[test]
    fn test_admit_rejects_garbage_and_oversize() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        mem_clear();
        assert!(admit(b"not an image").is_err(), "非图片字节必须拒绝");
        assert!(admit(&[]).is_err(), "空字节必须拒绝");
        let big = vec![0u8; MAX_SOURCE_BYTES + 1];
        assert!(admit(&big).is_err(), "超源上限必须拒绝");
    }

    #[test]
    fn test_mem_cap_fifo() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        mem_clear();
        for i in 0..(MEM_CAP + 2) {
            let png = test_png_bytes(2, 2, [i as u8, 0, 0]);
            let r = admit(&png).expect("入场");
            assert!(lookup(&r.id).is_some(), "刚入场必命中");
        }
        let guard = MEM.lock();
        assert_eq!(guard.0.len(), MEM_CAP, "内存缓存按容量淘汰");
    }

    #[test]
    fn test_extract_image_ids() {
        let hex = "a".repeat(64);
        let text = format!("前文 [image:sha256:{hex}] 后文 [image:sha256:bad] 尾");
        let ids = extract_image_ids(&text);
        assert_eq!(ids, vec![format!("sha256:{hex}")]);
        assert!(extract_image_ids("纯文本").is_empty());
        assert!(extract_image_ids("[image:sha256:xyz]").is_empty());
    }

    #[test]
    fn test_ref_path_rejects_bad_ids() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        assert!(ref_path("sha256:short").is_none());
        assert!(ref_path("md5:abc").is_none());
        let hex = "b".repeat(64);
        assert!(ref_path(&format!("sha256:{hex}")).is_none(), "不存在的对象");
    }

    #[test]
    fn test_normalize_gif_takes_first_frame() {
        let _lock = TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        mem_clear();
        // GIF 最小流（1x1 白，全局色板）——GIF 永不直通，走重编码
        let gif = [
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xFF,
            0xFF, 0xFF, 0x00, 0x00, 0x00, 0x21, 0xF9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2C,
            0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00,
            0x3B,
        ];
        let r = admit(&gif).expect("GIF 首帧应入场");
        assert_ne!(r.media_type, "image/gif", "GIF 必须重编码为静态格式");
        assert_eq!(r.width, 1);
        assert_eq!(r.height, 1);
    }
}
