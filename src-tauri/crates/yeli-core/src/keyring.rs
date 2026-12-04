//! L2 基础服务层 — 密钥链管理
//! 职责: 系统密钥链存取 API Key；keyring 不可用时退化为 DPAPI 本地加密文件兜底
//! 规则: R2.7, R8.6.4, R2.4.1（密钥安全：config 无明文，错误消息不带密钥内容）
//!
//! ## B4 (R2.4.1) failover 语义
//! - 主存储：系统 keyring（keyring crate，`windows-native` feature → Windows 真实
//!   走 Credential Manager，跨进程持久化）。
//! - 兜底存储：`<app_data_dir>/secrets/<sanitized_id>.bin`，内容为 DPAPI 加密的 key
//!   （机器绑定、免密）。仅在 keyring 不可用 / 明文迁移时承载密钥。
//! - 同一时刻 key 只存在一处：keyring 写后读回确认持有 → 删除文件；keyring 失败 /
//!   不可用 → 落文件。get 时 keyring 优先、文件兜底。
//! - SECRETS_DIR 未初始化（`init` 未调用）时 get/set/delete 仅走 keyring，不 panic。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tauri::AppHandle;

use crate::error::AppError;

const SERVICE_NAME: &str = "yeli";

/// secrets 文件根目录（`<app_data_dir>/secrets/`）。由 `init` 在启动 setup 中尽早设置。
static SECRETS_DIR: OnceLock<PathBuf> = OnceLock::new();

fn secrets_dir() -> Option<&'static PathBuf> {
    SECRETS_DIR.get()
}

/// provider_id → 安全文件名 stem（确定性）。
/// 替换非文件名字符为 `_`，附加原 id 的 4 字节哈希后缀防止 sanitize 碰撞
/// （如 "a/b" 与 "a_b" 都变 "a_b" 时互相覆盖）。结果不含路径分隔符。
fn sanitize_stem(provider_id: &str) -> String {
    let clean: String = provider_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = if clean.is_empty() {
        "default".to_string()
    } else {
        clean
    };
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(provider_id.as_bytes());
    let digest = h.finalize();
    let hash: String = digest[..4].iter().map(|b| format!("{:02x}", b)).collect();
    format!("{clean}-{hash}")
}

/// secrets 文件名（`<stem>.bin`）。pub(crate) 供 config.rs 迁移测试断言文件存在性。
pub(crate) fn secret_file_name(provider_id: &str) -> String {
    format!("{}.bin", sanitize_stem(provider_id))
}

/// DPAPI 文件层（可注入目录，便于测试隔离）
fn write_secret_file(dir: &Path, provider_id: &str, api_key: &str) -> Result<(), AppError> {
    let encrypted = crate::dpapi::encrypt(api_key.as_bytes())?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(secret_file_name(provider_id));
    let tmp = dir.join(format!("{}.tmp", secret_file_name(provider_id)));
    std::fs::write(&tmp, &encrypted)?;
    // rename 直接替换旧文件（2026-11-26 实测 Rust 1.97 / Windows：目标存在、甚至正被别的句柄读着都能替换）。
    // 此前先 remove 再 rename：两步之间密钥文件不存在 ⇒ 并发读得到 None、崩在中间就丢密钥。
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn read_secret_file(dir: &Path, provider_id: &str) -> Result<Option<String>, AppError> {
    let path = dir.join(secret_file_name(provider_id));
    if !path.exists() {
        return Ok(None);
    }
    let blob = std::fs::read(&path)?;
    let plain = crate::dpapi::decrypt(&blob)?;
    match String::from_utf8(plain) {
        Ok(s) => Ok(Some(s)),
        Err(_) => Err(AppError::Config(
            "secrets 文件内容不是合法 UTF-8（可能损坏或被篡改）".into(),
        )),
    }
}

fn delete_secret_file(dir: &Path, provider_id: &str) -> Result<(), AppError> {
    // 两个载体都要删：`<name>.bin` 是正常态，`<name>.bin.tmp` 是 `write_secret_file` 里
    // rename 失败留下的中间态，里面是同一份 DPAPI 密文。只删前者 ⇒ 撤销报成功而密文还在盘上
    // （评审批次 81-82 的 N1）。NotFound 依旧幂等。
    // ⚠️ 两个载体**都**失败时要把两条错误都带出去（评审批次 87 的 m3）：旧写法 `failed = Some(e)`
    // 会被后一次覆盖 ⇒ 诊断只报一个载体，用户不知道还有一个也没删掉。
    // 诊断里点名**真实载体名**（评审批次 89 的 m2）：以前是 ``{suffix}`` ⇒ 主载体的后缀是空串，
    // 用户看到的是「``: 拒绝访问」这样一个空 code span，既不知道是哪个文件，也对不上
    // 存在性检查那句用的 `<name>.bin`（两处指同一个东西却长两个样）。
    let name = secret_file_name(provider_id);
    let mut failed: Vec<String> = Vec::new();
    for suffix in ["", ".tmp"] {
        let path = dir.join(format!("{name}{suffix}"));
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                failed.push(format!("`{name}{suffix}`: {e}"));
            }
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(AppError::Internal(failed.join("; "))),
    }
}

// ── keyring 底层（保持原语义包装）──

fn keyring_set(provider_id: &str, api_key: &str) -> Result<(), AppError> {
    let entry = keyring::Entry::new(SERVICE_NAME, provider_id)
        .map_err(|e| AppError::Internal(format!("keyring entry create failed: {}", e)))?;
    entry
        .set_password(api_key)
        .map_err(|e| AppError::Internal(format!("keyring set_password failed: {}", e)))
}

fn keyring_get(provider_id: &str) -> Result<Option<String>, AppError> {
    let entry = keyring::Entry::new(SERVICE_NAME, provider_id)
        .map_err(|e| AppError::Internal(format!("keyring entry create failed: {}", e)))?;
    match entry.get_password() {
        Ok(pw) => Ok(Some(pw)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(AppError::Internal(format!(
            "keyring get_password failed: {}",
            e
        ))),
    }
}

fn keyring_delete(provider_id: &str) -> Result<(), AppError> {
    let entry = keyring::Entry::new(SERVICE_NAME, provider_id)
        .map_err(|e| AppError::Internal(format!("keyring entry create failed: {}", e)))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(AppError::Internal(format!(
            "keyring delete_credential failed: {}",
            e
        ))),
    }
}

/// 撤销的**终态三值**。⚠️ `Unverified` 既不是成功也不是失败 —— 它说的是"看得见的层已经
/// 干净，另一层问不到"。旧版只有 Ok/Err 两值，这种情形只能并进 Ok ⇒ **谎报"密钥肯定没了"**
/// （评审批次 81-82 的 B1：凭据在 Credential Manager 正常时写入、之后 CredMan 坏掉，撤销会
/// 显示"已删除"而凭据还在那一层里）。反过来把它并进 Err 就是批 80 犯过的"谎报失败"，
/// 两样都坏 ⇒ 第三值不能省，只能由调用方如实显示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revocation {
    /// 两层都被**看见过**且都读不到东西。
    Verified,
    /// 至少一层不可观测（keyring 报错、secrets 未初始化、文件层读不动）。
    /// 文案只带层名与错误码，不带密钥内容（R2.4.1）；可直接进用户可见日志。
    Unverified(String),
}

impl Revocation {
    /// 调用方拿去记用户可见警告的文案；`Verified` ⇒ `None`（不该有警告）。
    pub fn warning(&self) -> Option<&str> {
        match self {
            Revocation::Verified => None,
            Revocation::Unverified(note) => Some(note),
        }
    }
}

/// 把一次撤销的结果折成"要不要告诉用户、以什么级别"。
/// 「已清除」这三个字只有 `Verified` 才许说（评审批次 89 的 B89-1：a2a 那条日志当时**无条件**说
/// 「令牌已清除」，正好打在上一条「令牌撤销未完全证实」的下一行 ⇒ 同一个面板里自相矛盾，而且
/// 被引用的那句恰好是更乐观的那条）。
/// 放在本模块而不是让各调用点自己 `match`：文案的所有权在这里，判据也该能在这里被单测钉住。
pub fn cleared_wording(revoked: &Revocation) -> &'static str {
    match revoked {
        Revocation::Verified => "已清除",
        Revocation::Unverified(_) => "从可确认的位置清除（有一层当前问不到）",
    }
}

/// 分级的理由：`Err` 是**确认还有残留** ⇒ error；`Unverified` 是**有一层问不到** ⇒ warn。
/// 合成一档就会重演批 80 的反向缺陷（把"问不到"说成"没删掉"），全并成 warn 又会把
/// "密钥还在本机"这种必须响的事实降级成噪音。
pub fn revocation_problem(
    provider_id: &str,
    outcome: &Result<Revocation, AppError>,
) -> Option<(&'static str, String)> {
    match outcome {
        Ok(Revocation::Verified) => None,
        Ok(Revocation::Unverified(note)) => Some(("warn", note.clone())),
        Err(e) => Some(("error", format!("凭据撤销失败 [{provider_id}]: {e}"))),
    }
}

/// 各调用点统一走这一条：留痕按事实分级，"确认残留"那一种原样向上抛。
/// 为什么要有这条：`Revocation` 是三值，而调用方十个里有八个只写 `if let Err(..)` ⇒
/// 第三种情形会被静默并入"成功"，等于把本模块修掉的东西在调用层再丢一次。
pub fn log_revocation<R: tauri::Runtime>(
    app: &AppHandle<R>,
    provider_id: &str,
    source: &str,
    outcome: Result<Revocation, AppError>,
) -> Result<(), AppError> {
    if let Some((level, problem)) = revocation_problem(provider_id, &outcome) {
        crate::emit_log(app, level, source, &problem);
    }
    outcome.map(|_| ())
}

pub struct KeychainManager;

impl KeychainManager {
    /// 初始化密钥兜底存储目录。进程级单次生效（重复调用忽略后续值）。
    /// 必须在任何可能触发 keyring 读写的代码路径之前调用（lib.rs setup 最早）。
    pub fn init(app_data_dir: &Path) {
        let dir = app_data_dir.join("secrets");
        let _ = SECRETS_DIR.set(dir);
    }

    pub fn set_api_key(provider_id: &str, api_key: &str) -> Result<(), AppError> {
        if api_key.is_empty() {
            return Ok(());
        }
        // B4 (R2.4.1) failover，写后读回验证：keyring_set 成功不构成持久化证明
        // （Windows Credential Manager 在无桌面会话/远程服务等场景可能失败或拒绝）。
        // 必须读回确认 keyring 真实持有该 key 才删除 DPAPI 文件（保持"同 key 单处"
        // 不变式）；读回失败/无值 → key 落文件兜底。
        let keyring_holds = keyring_set(provider_id, api_key).is_ok()
            && keyring_get(provider_id)
                .map(|v| v.is_some())
                .unwrap_or(false);
        if keyring_holds {
            // keyring 真实持久化持有 → 清除 DPAPI 文件残留（不双写）。
            if let Some(dir) = secrets_dir() {
                let _ = delete_secret_file(dir, provider_id);
            }
            return Ok(());
        }
        // keyring 不可用 / 失败 → DPAPI 文件兜底（持久化、机器绑定）。
        match secrets_dir() {
            Some(dir) => write_secret_file(dir, provider_id, api_key).map_err(|ferr| {
                AppError::Config(format!(
                    "keyring 不可用且 DPAPI 兜底写入失败，凭据未保存 (dpapi: {ferr})"
                ))
            }),
            // SECRETS_DIR 未初始化：keyring 又不持久化/失败 → 报错，凭据未保存。
            None => Err(AppError::Config(
                "keyring 不可用且 secrets 目录未初始化，凭据未保存".into(),
            )),
        }
    }

    pub fn get_api_key(provider_id: &str) -> Result<Option<String>, AppError> {
        match keyring_get(provider_id) {
            // keyring 有 key → 直接返回（主存储优先）
            Ok(Some(pw)) => Ok(Some(pw)),
            // keyring 无该 key（含 mock 后端跨进程丢失）→ 检查 DPAPI 文件兜底
            Ok(None) => match secrets_dir() {
                Some(dir) => read_secret_file(dir, provider_id),
                None => Ok(None),
            },
            // keyring 不可用 → DPAPI 文件兜底；文件不存在视为无 key。
            Err(e) => match secrets_dir() {
                Some(dir) => read_secret_file(dir, provider_id),
                // 未初始化：仅 keyring，保持原语义（返回 keyring 错误）。
                None => Err(e),
            },
        }
    }

    /// 删除凭据。**判据是分层的终态回读，不是两层的返回码**：
    /// - 为什么不能拿 `keyring_delete` 的错误当残留 —— 本模块明确支持"Credential Manager
    ///   不可用 ⇒ key 只存 DPAPI 文件"的形态（见文件头 B4），而 `windows-native` 只把
    ///   `ERROR_NOT_FOUND` 折成 `NoEntry`，无桌面会话给的 `NoStorageAccess` / 其它平台错误都是
    ///   "其它错误" ⇒ 那些机器上文件删成功、key 确实没了，却会被判成"仍有残留"。谎报删除失败
    ///   与谎报删除成功同样坏（批 80 就是这么错的，用户会以为撤销没生效）。
    /// - 为什么**不再走 `get_api_key`** 判终态 —— 它在 keyring 报错时回落到文件层，于是
    ///   "keyring 问不到"被读成"keyring 没有"⇒ 那一层从未被真的看过（评审批次 81-82 的 B1）。
    ///   这里两层各问一次，问不到的那层进 `Revocation::Unverified`。
    /// - 两层都会尝试（不早退）；`Err` 只在**确认还读得到**时给出，消息里带 provider id
    ///   与 io/凭据库错误码，不带密钥内容（R2.4.1）。NoEntry / NotFound 仍在底层折叠
    ///   ⇒ "本来就没有"幂等。
    pub fn delete_api_key(provider_id: &str) -> Result<Revocation, AppError> {
        let mut residue: Vec<String> = Vec::new();
        let mut unobserved: Vec<String> = Vec::new();
        // 删除动作自己的错误只作诊断附在消息里（它既可能是"本来就没有"，也可能是那层坏了）
        let mut delete_notes: Vec<String> = Vec::new();

        match keyring_delete(provider_id) {
            Ok(()) => match keyring_get(provider_id) {
                Ok(None) => {}
                Ok(Some(_)) => residue.push("keyring: 删除后仍读得到".to_string()),
                Err(e) => unobserved.push(format!("keyring: {e}")),
            },
            // 删都删不动 ⇒ 不能据此说有残留，但也**别放弃还能做的那次观察**（评审批次 87 的 m4）：
            // 再读一次，读得到就是残留（判 Err），读不到才降级成"这一层问不到"。
            Err(e) => {
                delete_notes.push(format!("keyring: {e}"));
                match keyring_get(provider_id) {
                    Ok(None) => {}
                    Ok(Some(_)) => residue.push("keyring: 删除报错且仍读得到".to_string()),
                    Err(ge) => unobserved.push(format!("keyring: {e}（再读也失败：{ge}）")),
                }
            }
        }

        match secrets_dir() {
            Some(dir) => {
                if let Err(e) = delete_secret_file(dir, provider_id) {
                    delete_notes.push(format!("secrets 文件: {e}"));
                }
                // 文件层的终态用**存在性**问，而且两个载体一起问：`read_secret_file` 只认
                // `<name>.bin`，而 rename 失败的中间态 `<name>.bin.tmp` 里是同一份 DPAPI 密文
                // （批 85 的 N1）。只删不看 ⇒ 三值判据会把还留着密文的盘说成 Verified。
                // 只看存在性、不解密：错误与警告里都不出现密钥内容（R2.4.1）。
                let mut left: Vec<String> = Vec::new();
                let mut unreadable = false;
                let stem = secret_file_name(provider_id);
                for suffix in ["", ".tmp"] {
                    let path = dir.join(format!("{stem}{suffix}"));
                    match path.try_exists() {
                        // 点名到真实文件名（批 89 的 m2）：`<name>.bin` 这种占位写法对任何
                        // provider 都长一样 ⇒ 读了也不知道去哪儿查残留
                        Ok(true) => left.push(format!("`{stem}{suffix}`")),
                        Ok(false) => {}
                        // 连"在不在"都问不到 ⇒ 这一层不可观测，不能说干净
                        Err(_) => unreadable = true,
                    }
                }
                if !left.is_empty() {
                    residue.push(format!("secrets 文件: 删除后仍存在 {}", left.join(" 与 ")));
                } else if unreadable {
                    unobserved.push("secrets 文件: 目录状态当前问不到".to_string());
                }
            }
            // 未初始化 ⇒ 本进程不会往文件层写，但**别处**写过的文件在哪个目录无从得知
            None => unobserved.push("secrets 目录未初始化（无法确认文件层）".to_string()),
        }

        let diagnosis = if delete_notes.is_empty() {
            String::new()
        } else {
            format!("（删除报错：{}）", delete_notes.join("; "))
        };
        if !residue.is_empty() {
            return Err(AppError::Internal(format!(
                "凭据删除后仍读得到 key，密钥可能仍在本机可读 [{}]{}{}",
                provider_id,
                residue.join("; "),
                diagnosis
            )));
        }
        if unobserved.is_empty() {
            Ok(Revocation::Verified)
        } else {
            Ok(Revocation::Unverified(format!(
                "已从可确认的位置清除，但以下位置当前问不到，无法证明那里没有副本 [{}]：{}",
                provider_id,
                unobserved.join("; ")
            )))
        }
    }

    /// B4 (R2.4.1)：明文迁移专用 —— 直接写 DPAPI secrets 文件，**不经过 keyring**。
    /// 原因：迁移不应依赖 keyring 可用性（无桌面会话时 Credential Manager 可能不可用），
    /// 文件层是无条件可写的机器绑定兜底；get_api_key 会在 keyring 读空时 fallback 读到
    /// 迁移后的 key。由 config.rs `get_providers` 迁移历史明文。
    pub(crate) fn write_dpapi_secret(provider_id: &str, api_key: &str) -> Result<(), AppError> {
        let Some(dir) = secrets_dir() else {
            return Err(AppError::Config(
                "secrets 目录未初始化（KeychainManager::init 未调用）".into(),
            ));
        };
        write_secret_file(dir, provider_id, api_key)
    }
}

#[cfg(test)]
pub(crate) mod tests;
