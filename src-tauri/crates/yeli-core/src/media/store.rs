// 媒体生成 — 原样字节落盘
//
// 为什么不复用 `ai_chat/tools/image_store.rs`（它已经是「图片附件统一入场」的单一真相源）：
//   1. 它的 `normalize()`（image_store.rs:214-226）**白名单只有 PNG/JPEG/WebP/GIF**，
//      生成的 MP4 直接被拒；
//   2. 它会把长边 >2048px 或 >2MiB 的图**重编码**（image_store.rs:260-315）。用户花
//      供应商的钱生成一张 4K 图，落盘却变成 2K 压缩版，是产品级错误（验收 B1）；
//   3. 它的 `ext_of` 对未识别格式一律写 `.png`（image_store.rs:83-89），容器语义会错。
//   → 媒体走**独立 bucket**（app_data/media），content-addressed 沿用同一套 sha256 语义，
//     但**不碰任何重编码路径**。
//
// ⚠️ 落盘根必须在 `$APPDATA` 内：`src/api/fs.ts:30-33` 记录 asset:// scope 已收窄到
//    `$APPDATA/**`，工作区路径走 `convertFileSrc` 必然破图。所以生成物**不**落工作区。
//
// ⚠️ id 格式与图片附件保持同构（`sha256:<64 hex>`），**扩展名不进 id**：模型要在后续
//    回合里引用生成物，只有引用语法一致才能复用 [image:sha256:…] 那条通路（验收 B4）。

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use sha2::{Digest, Sha256};

use super::error::{MediaError, MediaErrorKind};
use super::types::AssetKind;

/// 单资产落盘上限。生成物可能是几 MB 的 PNG 到上百 MB 的 MP4；这条上限的意义是
/// **挡住被劫持/配置错的供应商端点把响应体撑爆磁盘**，不是限制正常产物。
const MAX_ASSET_BYTES: u64 = 512 * 1024 * 1024;
const SHA256_HEX_LEN: usize = 64;

/// 媒体 bucket 根（app_data/media）。未初始化时降级为不落盘（单测/降级路径）。
static ROOT: LazyLock<parking_lot::RwLock<Option<PathBuf>>> =
    LazyLock::new(|| parking_lot::RwLock::new(None));

/// 初始化 bucket 根（幂等）。
pub fn init_root(app_data: &Path) {
    *ROOT.write() = Some(app_data.join("media"));
}

/// 落盘结果 —— 一份「引用事实」，工具信封与前端 media part 都从这里出。
#[derive(Clone, Debug)]
pub struct StoredMedia {
    /// `sha256:<hex>`
    pub id: String,
    pub media_type: &'static str,
    pub kind: AssetKind,
    pub bytes: u64,
    /// **从字节解出来的真实**宽高（验收 B7：不信任响应里的任何尺寸字段。
    /// 实测 Agnes 把 1024x768 标准化成 1152x864，见修订稿 V5）
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// 视频时长（秒），取自 MP4 mvhd；取不到为 None（不猜）
    pub duration_secs: Option<f64>,
    /// 绝对路径（root 未初始化时为 PathBuf::new()）
    pub path: PathBuf,
}

/// 魔数识别结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sniffed {
    pub media_type: &'static str,
    pub ext: &'static str,
    pub kind: AssetKind,
}

/// 只认**容器自证**的格式。不做扩展名/声明 MIME 推断——生成结果来自 HTTP，
/// 按服务端声明信任会被错标带偏（实测有供应商把 webp 标成 png）。
pub fn sniff(bytes: &[u8]) -> Option<Sniffed> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some(Sniffed {
            media_type: "image/png",
            ext: "png",
            kind: AssetKind::Image,
        });
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(Sniffed {
            media_type: "image/jpeg",
            ext: "jpg",
            kind: AssetKind::Image,
        });
    }
    if bytes.starts_with(b"GIF8") {
        return Some(Sniffed {
            media_type: "image/gif",
            ext: "gif",
            kind: AssetKind::Image,
        });
    }
    // RIFF .... WEBP
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(Sniffed {
            media_type: "image/webp",
            ext: "webp",
            kind: AssetKind::Image,
        });
    }
    // ISO-BMFF：4 字节 size + "ftyp"（验收 B2）
    if bytes.len() > 12 && &bytes[4..8] == b"ftyp" {
        return Some(Sniffed {
            media_type: "video/mp4",
            ext: "mp4",
            kind: AssetKind::Video,
        });
    }
    // EBML（部分供应商给 webm）
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(Sniffed {
            media_type: "video/webm",
            ext: "webm",
            kind: AssetKind::Video,
        });
    }
    None
}

/// 原样落盘：魔数校验 → sha256 → tmp+rename 原子写 → 从字节解真实元数据。
/// 与 `image_store::admit` 的**唯一**行为差异是不重编码；content-addressed 与
/// 并发落败容忍（同 id = 同字节，另一个写者已写完）沿用同一套语义。
pub fn admit(bytes: &[u8], expect: AssetKind) -> Result<StoredMedia, MediaError> {
    if bytes.is_empty() {
        return Err(MediaError::new(
            MediaErrorKind::EmptyResult,
            "供应商返回了 0 字节资产",
        ));
    }
    if (bytes.len() as u64) > MAX_ASSET_BYTES {
        return Err(MediaError::new(
            MediaErrorKind::EmptyResult,
            format!(
                "生成资产 {} 字节，超过上限 {MAX_ASSET_BYTES} 字节，已拒绝落盘",
                bytes.len()
            ),
        ));
    }
    let sniffed = sniff(bytes).ok_or_else(|| {
        MediaError::new(
            MediaErrorKind::EmptyResult,
            "供应商返回的内容不是可识别的图片/视频格式（魔数校验失败）",
        )
    })?;
    if sniffed.kind != expect {
        let wanted = match expect {
            AssetKind::Image => "图片",
            AssetKind::Video => "视频",
        };
        return Err(MediaError::new(
            MediaErrorKind::EmptyResult,
            format!("请求的是{wanted}，但供应商返回的是 {}", sniffed.media_type),
        ));
    }

    let hex = format!("{:x}", Sha256::digest(bytes));
    let id = format!("sha256:{hex}");
    let mut stored_path = PathBuf::new();
    if let Some(root) = ROOT.read().clone() {
        let dir = root.join(&hex[..2]);
        let path = dir.join(format!("{hex}.{}", sniffed.ext));
        if !path.exists() {
            std::fs::create_dir_all(&dir).map_err(|e| {
                MediaError::new(MediaErrorKind::Transport, format!("媒体目录创建失败: {e}"))
            })?;
            let tmp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
            std::fs::write(&tmp, bytes).map_err(|e| {
                MediaError::new(MediaErrorKind::Transport, format!("媒体写入失败: {e}"))
            })?;
            if let Err(e) = std::fs::rename(&tmp, &path) {
                let _ = std::fs::remove_file(&tmp);
                // rename 失败（不是因为目标已存在——std rename 会直接替换；如杀软占住句柄）：
                // content-addressed 下同 id 必同字节，对象已在盘上 → 保留既有对象，不是错误
                if !path.exists() {
                    return Err(MediaError::new(
                        MediaErrorKind::Transport,
                        format!("媒体持久化失败: {e}"),
                    ));
                }
            }
        }
        stored_path = path;
    }

    let (width, height, duration_secs) = probe_metadata(bytes, sniffed.kind);
    Ok(StoredMedia {
        id,
        media_type: sniffed.media_type,
        kind: sniffed.kind,
        bytes: bytes.len() as u64,
        width,
        height,
        duration_secs,
        path: stored_path,
    })
}

/// 按引用 id 解析 (绝对路径, media_type)。
///
/// id 形状**必须**先校验：它是前端可控字符串，直接 `&hex[..2]` 会让
/// `"sha256:"` 这类输入 panic；带 `/` 或 `..` 的输入则是在拼文件路径。
/// 扩展名靠扫 bucket 得到——这样进程重启后无需任何内存表也能解析。
pub fn resolve(id: &str) -> Option<(PathBuf, &'static str)> {
    let hex = safe_hex(id)?;
    let root = ROOT.read().clone()?;
    let dir = root.join(&hex[..2]);
    let entries = std::fs::read_dir(dir).ok()?;
    // ⚠️ 这里原本写的是 `for entry in … { let x = …?; return … }`：`?` 在循环体里是
    //    **从函数返回**，不是跳过这一项 —— bucket 里只要有任意一个文件排在目标之前
    //    （扩展名不认、或另一个 hex 的前两位相同），解析就直接失败。而 read_dir 的顺序
    //    是操作系统决定的 ⇒ 同一份内容换个机器/换个目录状态就可能"这次解得出、下次解不出"。
    //    先排序再 find_map：闭包里的 `?` 只跳过当前项，且扫描顺序在所有平台一致。
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    paths.into_iter().find_map(|path| {
        let name = path.file_name()?.to_string_lossy().into_owned();
        let ext = name.strip_prefix(hex)?.strip_prefix('.')?;
        Some((path, media_type_for_ext(ext)?))
    })
}

/// 校验并返回 64 位小写 hex；任何偏差都返回 None（不 panic、不拼路径）。
fn safe_hex(id: &str) -> Option<&str> {
    let hex = id.strip_prefix("sha256:")?;
    if hex.len() != SHA256_HEX_LEN || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex)
}

fn media_type_for_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => return None,
    })
}

/// 从字节解元数据。**只在能确定时给值**，任何解析失败都给 None。
fn probe_metadata(bytes: &[u8], kind: AssetKind) -> (Option<u32>, Option<u32>, Option<f64>) {
    match kind {
        AssetKind::Image => {
            // into_dimensions 只读头部、不解码全图——落盘一张 4K 图不该再付一次全解码成本
            let Ok(reader) =
                image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()
            else {
                return (None, None, None);
            };
            match reader.into_dimensions() {
                Ok((w, h)) => (Some(w), Some(h), None),
                Err(_) => (None, None, None),
            }
        }
        AssetKind::Video => mp4_probe(bytes),
    }
}

/// 极简 MP4 box 遍历：`moov/mvhd` 时长 + 首个非零 `moov/trak/tkhd` 宽高。
/// 为什么自己走这 60 行：`image` crate 不管视频，symphonia 只管音频，为读一个宽高
/// 拉进 ffmpeg / mp4 crate 与「不依赖本机环境」的产品约定冲突（设计稿 §2 必须规避）。
/// 输入来自公网，故全程带长度守卫、深度上限，且任何异常都只导致 None 而非 panic。
fn mp4_probe(bytes: &[u8]) -> (Option<u32>, Option<u32>, Option<f64>) {
    let mut dims = None;
    let mut duration = None;
    walk_boxes(
        bytes,
        0,
        bytes.len(),
        1,
        &mut |name, body, depth| match name {
            b"mvhd" if depth == 2 => duration = parse_mvhd_duration(body),
            b"tkhd" if depth == 3 => {
                if let Some((w, h)) = parse_tkhd_size(body) {
                    if w > 0 && h > 0 && dims.is_none() {
                        dims = Some((w, h));
                    }
                }
            }
            _ => {}
        },
    );
    let (w, h) = dims.unwrap_or((0, 0));
    ((w > 0).then_some(w), (h > 0).then_some(h), duration)
}

const MAX_BOX_DEPTH: usize = 4;
/// 有子盒的容器类型（其余一律当叶子）
const CONTAINERS: [&[u8; 4]; 4] = [b"moov", b"trak", b"mdia", b"minf"];

fn walk_boxes(
    bytes: &[u8],
    start: usize,
    end: usize,
    depth: usize,
    visit: &mut dyn FnMut(&[u8], &[u8], usize),
) {
    if depth > MAX_BOX_DEPTH {
        return;
    }
    let mut i = start;
    while i < end.saturating_sub(7) {
        let size =
            u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let name_end = i + 8;
        if name_end > end {
            break;
        }
        let name = &bytes[i + 4..name_end];
        // header 至少 8 字节；size 比头还小 = 自相矛盾，停止（不猜剩余布局）
        let (body_start, total) = match size {
            0 => break, // 0 = 延伸到文件尾；本探针只处理完整文件里的具长盒
            1 => {
                if i + 16 > end {
                    break;
                }
                let large = u64::from_be_bytes(bytes[i + 8..i + 16].try_into().unwrap_or([0u8; 8]));
                let large = usize::try_from(large).unwrap_or(usize::MAX);
                (i + 16, large)
            }
            n if n < 8 => break,
            n => (name_end, n),
        };
        let Some(body_end) = i.checked_add(total) else {
            break;
        };
        if body_end > end || body_start > body_end {
            break;
        }
        let body = &bytes[body_start..body_end];
        visit(name, body, depth);
        if CONTAINERS.iter().any(|c| c.as_slice() == name) {
            walk_boxes(bytes, body_start, body_end, depth + 1, visit);
        }
        i = body_end;
    }
}

/// mvhd: version(1) flags(3) ctime(4|8) mtime(4|8) timescale(4) duration(4|8)
fn parse_mvhd_duration(body: &[u8]) -> Option<f64> {
    let (timescale_off, duration_off) = match *body.first()? {
        0 => (12, 16),
        1 => (20, 24),
        _ => return None,
    };
    if body.len() < duration_off + 4 {
        return None;
    }
    let timescale =
        u32::from_be_bytes(body[timescale_off..timescale_off + 4].try_into().ok()?) as f64;
    let duration = u32::from_be_bytes(body[duration_off..duration_off + 4].try_into().ok()?) as f64;
    (timescale > 0.0).then_some(duration / timescale)
}

/// tkhd 尾部固定 8 字节 = width(16.16) + height(16.16)。
fn parse_tkhd_size(body: &[u8]) -> Option<(u32, u32)> {
    if body.len() < 8 {
        return None;
    }
    let tail = &body[body.len() - 8..];
    let w = u32::from_be_bytes(tail[0..4].try_into().ok()?) >> 16;
    let h = u32::from_be_bytes(tail[4..8].try_into().ok()?) >> 16;
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    /// 1x1 不透明 PNG —— 合法到能让 image crate 解出宽高
    fn tiny_png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .unwrap()
    }

    /// `ROOT` 是进程级静态，并发测试各自 `init_root` 到不同 tempdir 时会互相换掉
    /// 对方的落盘路径（id 相同、path 指向已被删掉的目录，断言随机红）。
    /// 与 `image_store::TEST_LOCK` 同一动机，这里用同一把锁。
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn isolated<T>(f: impl FnOnce() -> T) -> T {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        init_root(tmp.path());
        let out = f();
        drop(tmp);
        out
    }

    #[test]
    fn sniff_recognizes_each_supported_container() {
        assert_eq!(sniff(&tiny_png()).unwrap().media_type, "image/png");
        assert_eq!(
            sniff(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap().media_type,
            "image/jpeg"
        );
        assert_eq!(sniff(b"GIF89a").unwrap().media_type, "image/gif");
        let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8 ".to_vec();
        webp[4..8].copy_from_slice(&36u32.to_le_bytes());
        assert_eq!(sniff(&webp).unwrap().media_type, "image/webp");
        let mp4 = [
            0u8, 0, 0, 0x18, b'f', b't', b'y', b'p', 0, 0, 0, 0, 1, 2, 3, 4,
        ];
        assert_eq!(sniff(&mp4).unwrap().kind, AssetKind::Video);
        assert_eq!(
            sniff(&[0x1A, 0x45, 0xDF, 0xA3]).unwrap().media_type,
            "video/webm"
        );
    }

    /// B2 的反面：未识别容器必须拒，不能让垃圾进 bucket。
    #[test]
    fn sniff_rejects_unknown_and_truncated() {
        assert!(sniff(b"<html>502 Bad Gateway</html>").is_none());
        assert!(sniff(b"RIFF").is_none(), "RIFF 但不足 12 字节不得判为 webp");
        assert!(sniff(b"ftyp").is_none(), "缺 4 字节 size 前缀不得判为 mp4");
        assert!(sniff(&[]).is_none());
        assert!(
            sniff(b"\x89PNG").is_none(),
            "PNG 签名后 4 字节缺一项不得判为 png"
        );
    }

    #[test]
    fn admit_rejects_empty_and_kind_mismatch() {
        let e = admit(&[], AssetKind::Image).unwrap_err();
        assert_eq!(e.kind, MediaErrorKind::EmptyResult);
        assert!(e.message.contains("0 字节"));

        isolated(|| {
            let e = admit(&tiny_png(), AssetKind::Video).unwrap_err();
            assert!(e.message.contains("image/png"), "要说清实际返回了什么: {e}");
            assert!(e.message.contains("视频"), "要说清请求的是什么: {e}");
        });
    }

    /// B1 的正面断言：**原样落盘**。image_store 对大图会重编码，这里必须证明没有。
    #[test]
    fn admit_stores_bytes_verbatim_and_reports_real_dimensions() {
        isolated(|| {
            let png = tiny_png();
            let expected_len = png.len();
            let stored = admit(&png, AssetKind::Image).unwrap();
            assert_eq!(
                stored.bytes as usize, expected_len,
                "落盘字节数必须等于源字节数"
            );
            assert_eq!(
                std::fs::read(&stored.path).unwrap(),
                png,
                "落盘内容必须逐字节相同"
            );
            assert_eq!(stored.media_type, "image/png");
            assert_eq!(
                (stored.width, stored.height),
                (Some(1), Some(1)),
                "宽高从字节解出（B7）"
            );
            assert!(stored.id.starts_with("sha256:"), "{}", stored.id);
            assert_eq!(stored.id.len(), 7 + 64);
            assert!(
                stored.path.components().any(|c| c.as_os_str() == "media"),
                "必须落在独立 bucket: {}",
                stored.path.display()
            );
        });
    }

    #[test]
    fn admit_is_idempotent_and_content_addressed() {
        isolated(|| {
            let png = tiny_png();
            let a = admit(&png, AssetKind::Image).unwrap();
            let b = admit(&png, AssetKind::Image).unwrap();
            assert_eq!(
                (a.id.as_str(), a.path.as_path()),
                (b.id.as_str(), b.path.as_path())
            );
        });
    }

    #[test]
    fn resolve_roundtrips_a_stored_asset() {
        isolated(|| {
            let stored = admit(&tiny_png(), AssetKind::Image).unwrap();
            let (path, media_type) = resolve(&stored.id).unwrap();
            assert_eq!(path, stored.path);
            assert_eq!(media_type, "image/png");
        });
    }

    /// bucket 里排在目标**前面**的无关文件不得让解析失败。
    /// 原先的循环体用 `?` 提前返回 —— 那是**从函数返回**而不是跳过当前项 —— 于是第一个
    /// 不匹配项就终止整次扫描；而 `read_dir` 的返回顺序由操作系统决定 ⇒ 同一条媒体引用
    /// 换个机器/换个 bucket 状态就可能"这次解得出、下次解不出"（评审 §7.24）。
    #[test]
    fn resolve_scans_the_whole_bucket_instead_of_stopping_at_the_first_miss() {
        isolated(|| {
            let stored = admit(&tiny_png(), AssetKind::Image).unwrap();
            let hex = stored.id.strip_prefix("sha256:").unwrap();
            let head = &hex[..2];
            let bucket = stored.path.parent().unwrap();
            assert_eq!(bucket.file_name().and_then(|s| s.to_str()), Some(head));

            // 三条干扰项：第一条要能被当成"形状合法的 id"去解析（所以补足成 64 字符），
            // 后两条只负责制造"bucket 里还有别人"的现场，包括一个畸形文件名。
            let before = (hex.as_bytes()[2] - 1) as char; // 字典序一定在目标之前
            let after = (hex.as_bytes()[2] + 1) as char;
            let decoy_bin = format!("{head}{before}{}", "0".repeat(61));
            std::fs::write(bucket.join(format!("{decoy_bin}.bin")), b"junk").unwrap();
            std::fs::write(
                bucket.join(format!("{head}{before}{}..png", "1".repeat(61))),
                b"junk",
            )
            .unwrap();
            std::fs::write(
                bucket.join(format!("{head}{after}{}..png", "2".repeat(61))),
                b"junk",
            )
            .unwrap();

            let (path, media_type) = resolve(&stored.id)
                .unwrap_or_else(|| panic!("bucket 里有干扰项时解析失败（目标 {hex}）"));
            assert_eq!(path, stored.path);
            assert_eq!(media_type, "image/png");

            // 反向对照：文件确实在 bucket 里，但扩展名不在白名单 ⇒ None（不是 panic，也不是猜个类型）
            assert!(resolve(&format!("sha256:{decoy_bin}")).is_none());
        });
    }

    /// resolve 的输入是**前端可控字符串**：形状不合既不能 panic，也不能去拼路径。
    #[test]
    fn resolve_rejects_malformed_ids_without_panicking() {
        isolated(|| {
            for bad in [
                "",
                "sha256:",
                "sha256:zz",
                "../../etc/passwd",
                "sha256:../../windows/system32",
                &format!("sha256:{}", "a".repeat(63)),
                &format!("sha256:{}", "a".repeat(65)),
                &format!("sha256:{}", "g".repeat(64)),
                &format!("sha256:{}", "a".repeat(63)),
                "sha256:deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbee",
            ] {
                assert!(resolve(bad).is_none(), "{bad:?} 必须被拒绝而不是被拼成路径");
            }
            // 形状合法但 bucket 里没有 → None（不是 panic，也不是 Some）
            assert!(resolve(&format!("sha256:{}", "a".repeat(64))).is_none());
        });
    }

    fn box_of(name: &[u8; 4], body: Vec<u8>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn mp4_probe_reads_duration_and_track_size() {
        let mut mvhd = vec![0u8; 4]; // version + flags
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // ctime
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // mtime
        mvhd.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd.extend_from_slice(&5000u32.to_be_bytes()); // duration → 5.0s
        mvhd.extend_from_slice(&[0u8; 80]);

        // tkhd v0：4(version+flags)+8+8+8+2+2+4+4+36(matrix)+4+4 = 尾 8 字节是宽高
        let mut tkhd = vec![0u8; 4];
        tkhd.extend_from_slice(&[0u8; 76]);
        tkhd.extend_from_slice(&(1280u32 << 16).to_be_bytes());
        tkhd.extend_from_slice(&(720u32 << 16).to_be_bytes());

        let mut moov_body = box_of(b"mvhd", mvhd);
        moov_body.extend_from_slice(&box_of(b"trak", box_of(b"tkhd", tkhd)));
        let mut file = vec![0u8, 0, 0, 20]; // ftyp 盒总长 = 8 头 + 4 major + 8 补 = 20
        file.extend_from_slice(b"ftypisom");
        file.extend_from_slice(&[0u8; 8]);
        file.extend_from_slice(&box_of(b"moov", moov_body));

        let (w, h, dur) = mp4_probe(&file);
        assert_eq!((w, h), (Some(1280), Some(720)));
        assert_eq!(dur, Some(5.0));
    }

    #[test]
    fn mp4_probe_survives_garbage_without_panicking() {
        for junk in [
            vec![0u8; 4],
            b"ftyp\x00\x00\x00\x00".to_vec(),
            vec![0xFFu8; 64],
            // 声称很大但被截断
            vec![0u8, 0, 2, 0, b'm', b'o', b'o', b'v', 1, 2, 3],
            // size 小于盒头
            vec![0u8, 0, 0, 1, b'm', b'o', b'o', b'v', 0, 0, 0, 0],
            // size = 0（延伸到文件尾的写法）
            vec![0u8, 0, 0, 0, b'm', b'o', b'o', b'v'],
            // largesize 声称超过 usize
            {
                let mut v = vec![0u8, 0, 0, 1];
                v.extend_from_slice(b"moov");
                v.extend_from_slice(&u64::MAX.to_be_bytes());
                v
            },
        ] {
            let (w, h, d) = mp4_probe(&junk);
            // 关键断言是「没 panic」；这里再要求不产出荒谬值
            assert!(
                (w, h, d) == (None, None, None) || (w, h) == (None, None),
                "{junk:?}"
            );
        }
    }

    #[test]
    fn zero_dims_are_not_reported_as_real() {
        // 全 0 的 tkhd 尾（母带轨常见）不得被当成 0x0 真实尺寸
        assert_eq!(parse_tkhd_size(&[0u8; 8]), Some((0, 0)));
        assert_eq!(
            mp4_probe(&{ box_of(b"moov", box_of(b"trak", box_of(b"tkhd", vec![0u8; 8]))) }),
            (None, None, None)
        );
    }
}
