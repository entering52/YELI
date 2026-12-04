//! L2 基础服务层 — Windows DPAPI 本地加密存储（keyring 兜底）
//! 职责: keyring 不可用时，退化为机器绑定的本地加密存储
//!       （CryptProtectData / CryptUnprotectData，用户级、免密）。
//! 规则: R2.4.1（密钥安全）、R2.2.x（结构化错误，不 panic，错误消息不带密钥内容）
//!
//! 非 Windows 平台返回明确错误（DPAPI 仅支持 Windows），编译通过即可。

use crate::error::AppError;

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{LocalFree, BOOL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    /// 把字节切片构造成 CRYPT_INTEGER_BLOB（DATA_BLOB 的类型别名）。
    /// 空切片传空指针（cbData=0 时 API 不读取 pbData）。
    fn to_blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: if data.is_empty() {
                std::ptr::null_mut()
            } else {
                data.as_ptr() as *mut u8
            },
        }
    }

    /// 拷贝 CRYPT_INTEGER_BLOB 指向的内存（局部安全边界，出 unsafe 即释放）。
    fn from_blob(blob: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if blob.cbData == 0 || blob.pbData.is_null() {
            return Vec::new();
        }
        unsafe {
            std::slice::from_raw_parts(blob.pbData as *const u8, blob.cbData as usize).to_vec()
        }
    }

    pub fn encrypt(plain: &[u8]) -> Result<Vec<u8>, AppError> {
        // CryptProtectData 对空输入返回 ERROR_INVALID_PARAMETER (87)；
        // 空明文恒为空密文（语义平凡），set_api_key 不写空 key，此处只为函数契约完整。
        if plain.is_empty() {
            return Ok(Vec::new());
        }
        let input = to_blob(plain);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // CRYPTPROTECT_UI_FORBIDDEN: 禁止任何 UI（无凭据弹窗），headless 可用。
        let ok: BOOL = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(), // 不写描述字符串
                std::ptr::null(), // 无附加熵
                std::ptr::null(), // 保留，必为 null
                std::ptr::null(), // 无提示结构
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let code = err.raw_os_error().unwrap_or(0);
            // R2.4.1: 错误消息不含密钥内容，仅含 OS 错误码/描述
            return Err(AppError::Config(format!(
                "DPAPI 加密失败 (win32 error {code}): {err}"
            )));
        }
        let result = from_blob(&out);
        unsafe {
            LocalFree(out.pbData as _);
        }
        Ok(result)
    }

    pub fn decrypt(blob: &[u8]) -> Result<Vec<u8>, AppError> {
        // 与 encrypt 对称：空密文 → 空明文（CryptUnprotectData 同样拒空输入）
        if blob.is_empty() {
            return Ok(Vec::new());
        }
        let input = to_blob(blob);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        let ok: BOOL = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(), // 不接收描述字符串指针
                std::ptr::null(),     // 无附加熵（与加密侧对称）
                std::ptr::null(),     // 保留
                std::ptr::null(),     // 无提示结构
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let code = err.raw_os_error().unwrap_or(0);
            return Err(AppError::Config(format!(
                "DPAPI 解密失败 (win32 error {code}): {err}"
            )));
        }
        let result = from_blob(&out);
        unsafe {
            LocalFree(out.pbData as _);
        }
        Ok(result)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn encrypt(_plain: &[u8]) -> Result<Vec<u8>, AppError> {
        Err(AppError::Config("DPAPI 仅支持 Windows".into()))
    }

    pub fn decrypt(_blob: &[u8]) -> Result<Vec<u8>, AppError> {
        Err(AppError::Config("DPAPI 仅支持 Windows".into()))
    }
}

pub use imp::{decrypt, encrypt};

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// R2.4.1: DPAPI roundtrip —— 加密后必须能原样解密
    #[test]
    fn test_roundtrip() {
        let plain = b"sk-test-1234567890";
        let blob = encrypt(plain).expect("encrypt should succeed");
        let decrypted = decrypt(&blob).expect("decrypt should succeed");
        assert_eq!(decrypted, plain);
    }

    /// DPAPI 免密特性：同一调用方无需保存/传递密钥，多次独立加密各自可解密。
    /// （机器/用户绑定密钥由操作系统派生，调用方零密钥管理）
    #[test]
    fn test_across_multiple_encryptions() {
        let blob_a = encrypt(b"secret-a").expect("encrypt a");
        let blob_b = encrypt(b"secret-b").expect("encrypt b");
        assert_eq!(decrypt(&blob_a).unwrap(), b"secret-a");
        assert_eq!(decrypt(&blob_b).unwrap(), b"secret-b");
    }

    /// 空载荷 roundtrip（keyring 主路径对空 key 提前返回，此测试仅验证 DPAPI 边界行为）
    #[test]
    fn test_empty_payload_roundtrip() {
        let blob = encrypt(b"").expect("encrypt empty");
        let out = decrypt(&blob).expect("decrypt empty");
        assert_eq!(out, b"");
    }

    /// 篡改的 blob 必须解密失败（结构化错误，不 panic）
    #[test]
    fn test_tampered_blob_fails() {
        let blob = encrypt(b"secret").expect("encrypt");
        let mut tampered = blob.clone();
        tampered[0] ^= 0xFF;
        let result = decrypt(&tampered);
        assert!(result.is_err(), "篡改 blob 必须解密失败");
        let err = result.unwrap_err();
        let msg = format!("{}", err);
        assert!(!msg.contains("secret"), "错误消息不得含密钥内容");
    }
}
