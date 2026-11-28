use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{Ordering, compiler_fence},
};

pub const DEFAULT_SSH_KEY_ENV_VAR: &str = "WIESLER_SSH_KEY_ENC";
pub const ENVELOPE_PREFIX: &str = "wiesler-dpapi-v1";
const SALT_LEN: usize = 32;
const MAX_KEY_FILE_BYTES: usize = 64 * 1024;
const ENTROPY_DOMAIN: &[u8] = b"Wiesler.SSH.Identity.v1:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvKeyStatus {
    pub env_var: String,
    pub present: bool,
    pub encrypted_valid: bool,
    pub plaintext_rejected: bool,
    pub persisted_user_env: bool,
    pub detail: String,
}

pub fn validate_env_var_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("环境变量名长度须在 1–64 个字符之间".into());
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err("环境变量名不能为空".into());
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err("环境变量名必须以英文字母或下划线开头".into());
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("环境变量名仅支持英文字母、数字与下划线".into());
    }
    Ok(trimmed.to_string())
}

fn zeroize(buf: &mut [u8]) {
    buf.fill(0);
    compiler_fence(Ordering::SeqCst);
}

fn looks_like_ssh_private_key(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----")
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return Err("Base64 密文长度无效".into());
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let c0 = val(chunk[0]).ok_or_else(|| "Base64 包含非法字符".to_string())?;
        let c1 = val(chunk[1]).ok_or_else(|| "Base64 包含非法字符".to_string())?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if pad2 && !pad3 {
            return Err("Base64 填充无效".into());
        }
        let c2 = if pad2 {
            0
        } else {
            val(chunk[2]).ok_or_else(|| "Base64 包含非法字符".to_string())?
        };
        let c3 = if pad3 {
            0
        } else {
            val(chunk[3]).ok_or_else(|| "Base64 包含非法字符".to_string())?
        };
        out.push((c0 << 2) | (c1 >> 4));
        if !pad2 {
            out.push((c1 << 4) | (c2 >> 2));
        }
        if !pad3 {
            out.push((c2 << 6) | c3);
        }
    }
    Ok(out)
}

fn build_entropy(salt: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ENTROPY_DOMAIN.len() + salt.len());
    out.extend_from_slice(ENTROPY_DOMAIN);
    out.extend_from_slice(salt);
    out
}

pub fn parse_envelope(raw: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let trimmed = raw.trim();
    if trimmed.contains("-----BEGIN") {
        return Err(
            "检测到环境变量中存在明文私钥，已拒绝加载；请先加密为 wiesler-dpapi-v1:<salt>:<cipher> 带盐密文"
                .into(),
        );
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 3 || parts[0] != ENVELOPE_PREFIX {
        return Err(
            "环境变量私钥格式无效：仅接受带盐加密格式 wiesler-dpapi-v1:<salt>:<cipher>".into(),
        );
    }
    let salt = base64_decode(parts[1])?;
    if salt.len() != SALT_LEN {
        return Err("环境变量密文的盐值长度无效（须为 32 字节随机盐）".into());
    }
    let cipher = base64_decode(parts[2])?;
    if cipher.is_empty() {
        return Err("环境变量密文数据为空".into());
    }
    Ok((salt, cipher))
}

#[cfg(windows)]
mod win_dpapi {
    use super::*;
    use std::{ffi::c_void, mem::size_of, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_TEMPORARY,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FlushFileBuffers, WriteFile,
        },
        System::{
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_EXPAND_SZ,
                RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        },
    };

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[repr(C)]
    struct CryptDataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            p_data_in: *const CryptDataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const CryptDataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut CryptDataBlob,
        ) -> i32;

        fn CryptUnprotectData(
            p_data_in: *const CryptDataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const CryptDataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut CryptDataBlob,
        ) -> i32;
    }

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetEnvironmentVariableW(lp_name: *const u16, lp_value: *const u16) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                buf.as_mut_ptr(),
                u32::try_from(buf.len()).map_err(|_| "随机盐长度溢出".to_string())?,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(format!("生成系统随机盐失败 (NTSTATUS 0x{status:08X})"));
        }
        Ok(())
    }

    pub fn dpapi_encrypt(plaintext: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
        let in_blob = CryptDataBlob {
            cb_data: u32::try_from(plaintext.len()).map_err(|_| "私钥长度超限".to_string())?,
            pb_data: plaintext.as_ptr() as *mut u8,
        };
        let ent_blob = CryptDataBlob {
            cb_data: u32::try_from(entropy.len()).map_err(|_| "盐值长度超限".to_string())?,
            pb_data: entropy.as_ptr() as *mut u8,
        };
        let mut out_blob = CryptDataBlob {
            cb_data: 0,
            pb_data: null_mut(),
        };
        let descr = wide("Wiesler SSH Salted Key");
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                descr.as_ptr(),
                &ent_blob,
                null_mut(),
                null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return Err(format!("DPAPI 加密私钥失败 (Windows {})", unsafe {
                GetLastError()
            }));
        }
        let slice =
            unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) };
        let result = slice.to_vec();
        unsafe {
            LocalFree(out_blob.pb_data.cast());
        }
        Ok(result)
    }

    pub fn dpapi_decrypt(ciphertext: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
        let in_blob = CryptDataBlob {
            cb_data: u32::try_from(ciphertext.len()).map_err(|_| "密文长度超限".to_string())?,
            pb_data: ciphertext.as_ptr() as *mut u8,
        };
        let ent_blob = CryptDataBlob {
            cb_data: u32::try_from(entropy.len()).map_err(|_| "盐值长度超限".to_string())?,
            pb_data: entropy.as_ptr() as *mut u8,
        };
        let mut out_blob = CryptDataBlob {
            cb_data: 0,
            pb_data: null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                null_mut(),
                &ent_blob,
                null_mut(),
                null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return Err(format!(
                "DPAPI 解密环境变量私钥失败（盐值不匹配、密文损坏或非当前 Windows 用户加密，Windows {}）",
                unsafe { GetLastError() }
            ));
        }
        let slice =
            unsafe { std::slice::from_raw_parts_mut(out_blob.pb_data, out_blob.cb_data as usize) };
        let result = slice.to_vec();
        zeroize(slice);
        unsafe {
            LocalFree(out_blob.pb_data.cast());
        }
        Ok(result)
    }

    pub fn set_process_env(name: &str, value: &str) -> Result<(), String> {
        let k = wide(name);
        let v = wide(value);
        let ok = unsafe { SetEnvironmentVariableW(k.as_ptr(), v.as_ptr()) };
        if ok == 0 {
            return Err(format!("写入进程环境变量失败 (Windows {})", unsafe {
                GetLastError()
            }));
        }
        Ok(())
    }

    pub fn read_hkcu_env(name: &str) -> Option<String> {
        let subkey = wide("Environment");
        let val_name = wide(name);
        let mut needed: u32 = 0;
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                val_name.as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                null_mut(),
                null_mut(),
                &mut needed,
            )
        };
        if rc != ERROR_SUCCESS || needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; (needed as usize).div_ceil(2)];
        let rc2 = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                val_name.as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut needed,
            )
        };
        if rc2 != ERROR_SUCCESS {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..end]);
        (!text.trim().is_empty()).then_some(text)
    }

    pub fn write_hkcu_env(name: &str, value: &str) -> Result<(), String> {
        let subkey = wide("Environment");
        let mut hkey: HKEY = null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("打开当前用户环境变量注册表失败 (Windows {rc})"));
        }
        let val_name = wide(name);
        let val_data = wide(value);
        let byte_len = u32::try_from(val_data.len() * 2).map_err(|_| "密文长度超限".to_string())?;
        let set_rc = unsafe {
            RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                val_data.as_ptr().cast(),
                byte_len,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if set_rc != ERROR_SUCCESS {
            return Err(format!("写入用户环境变量失败 (Windows {set_rc})"));
        }
        let env_param = wide("Environment");
        let mut _res: usize = 0;
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                env_param.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                1000,
                &mut _res,
            );
        }
        Ok(())
    }

    fn current_user_sid() -> Result<String, String> {
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err("读取当前用户令牌失败".into());
            }
            let mut needed = 0u32;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
            let mut buf = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            );
            CloseHandle(token);
            if ok == 0 {
                return Err("读取当前用户 SID 失败".into());
            }
            let user = &*buf.as_ptr().cast::<TOKEN_USER>();
            let mut sid_ptr = null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut sid_ptr) == 0 {
                return Err("转换当前用户 SID 失败".into());
            }
            let mut len = 0usize;
            while *sid_ptr.add(len) != 0 {
                len += 1;
            }
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_ptr, len));
            LocalFree(sid_ptr.cast());
            Ok(sid)
        }
    }

    /// 创建仅当前用户 SID 可访问的临时私钥文件（零继承 DACL，创建即受限，消除 TOCTOU 竞态）。
    /// Create a strictly owner-only ephemeral key file with protected DACL at creation time.
    pub fn write_owner_only_file(path: &Path, contents: &[u8]) -> Result<(), String> {
        let sid = current_user_sid()?;
        let sddl = wide(&format!("D:P(A;;FA;;;{sid})"));
        let mut descriptor: *mut c_void = null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 || descriptor.is_null() {
            return Err("构造仅所有者文件安全描述符失败".into());
        }
        let sec = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let wide_path = wide(&path.to_string_lossy());
        let handle = unsafe {
            CreateFileW(
                wide_path.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                0,
                &sec,
                CREATE_NEW,
                FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_HIDDEN,
                null_mut(),
            )
        };
        unsafe {
            LocalFree(descriptor);
        }
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("创建临时私钥文件失败 (Windows {})", unsafe {
                GetLastError()
            }));
        }

        let mut remaining = contents;
        let mut write_err: Option<String> = None;
        while !remaining.is_empty() {
            let chunk = remaining.len().min(65536) as u32;
            let mut written = 0u32;
            let w_ok =
                unsafe { WriteFile(handle, remaining.as_ptr(), chunk, &mut written, null_mut()) };
            if w_ok == 0 || written == 0 {
                write_err = Some(format!("写入临时私钥文件失败 (Windows {})", unsafe {
                    GetLastError()
                }));
                break;
            }
            remaining = &remaining[written as usize..];
        }
        unsafe {
            let _ = FlushFileBuffers(handle);
            CloseHandle(handle);
        }
        if let Some(err) = write_err {
            burn_file(path);
            return Err(err);
        }
        Ok(())
    }
}

/// 覆零并删除临时私钥文件。 / Overwrite an ephemeral key file with zeros and unlink it.
pub fn burn_file(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let len = usize::try_from(meta.len())
            .unwrap_or(0)
            .min(MAX_KEY_FILE_BYTES);
        if len > 0
            && let Ok(mut file) = OpenOptions::new().write(true).open(path)
        {
            let zeros = vec![0u8; len];
            let _ = file.write_all(&zeros);
            let _ = file.sync_all();
        }
    }
    let _ = fs::remove_file(path);
}

fn runtime_key_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Wiesler")
        .join("run")
}

/// 清理异常退出可能遗留的临时私钥文件。 / Sweep any leftover ephemeral key files from prior crashes.
pub fn sweep_stale_ephemeral_keys() {
    let dir = runtime_key_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("wiesler-ephem-") && n.ends_with(".key"))
        {
            burn_file(&p);
        }
    }
}

/// 临时私钥守卫：SSH 握手完成首帧抵达、异常或 Drop 时立刻覆零销毁。
/// Ephemeral key file guard: burns the owner-only file on first SSH frame, error, or drop.
pub struct EphemeralKeyGuard {
    path: Option<PathBuf>,
}

impl EphemeralKeyGuard {
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn burn(&mut self) {
        if let Some(p) = self.path.take() {
            burn_file(&p);
        }
    }
}

impl Drop for EphemeralKeyGuard {
    fn drop(&mut self) {
        self.burn();
    }
}

pub fn encrypt_salted_key(plaintext: &[u8]) -> Result<String, String> {
    if plaintext.is_empty() || plaintext.len() > MAX_KEY_FILE_BYTES {
        return Err("私钥内容为空或超过 64 KiB 上限".into());
    }
    if !looks_like_ssh_private_key(plaintext) {
        return Err("所选内容不是有效的 PEM / OpenSSH 私钥".into());
    }
    #[cfg(windows)]
    {
        let mut salt = [0u8; SALT_LEN];
        win_dpapi::random_bytes(&mut salt)?;
        let mut entropy = build_entropy(&salt);
        let cipher = win_dpapi::dpapi_encrypt(plaintext, &entropy);
        zeroize(&mut entropy);
        let cipher = cipher?;
        let envelope = format!(
            "{ENVELOPE_PREFIX}:{}:{}",
            base64_encode(&salt),
            base64_encode(&cipher)
        );
        zeroize(&mut salt);
        Ok(envelope)
    }
    #[cfg(not(windows))]
    {
        Err("当前平台暂不支持 Windows DPAPI 环境变量私钥加密".into())
    }
}

pub fn decrypt_salted_key(envelope: &str) -> Result<Vec<u8>, String> {
    let (mut salt, cipher) = parse_envelope(envelope)?;
    #[cfg(windows)]
    {
        let mut entropy = build_entropy(&salt);
        zeroize(&mut salt);
        let plain = win_dpapi::dpapi_decrypt(&cipher, &entropy);
        zeroize(&mut entropy);
        let mut plain = plain?;
        if !looks_like_ssh_private_key(&plain) {
            zeroize(&mut plain);
            return Err("解密后的内容不是有效的 SSH 私钥".into());
        }
        Ok(plain)
    }
    #[cfg(not(windows))]
    {
        let _ = (&mut salt, cipher);
        Err("当前平台暂不支持 Windows DPAPI 环境变量私钥解密".into())
    }
}

pub fn read_env_value(env_var: &str) -> Option<String> {
    if let Ok(v) = std::env::var(env_var)
        && !v.trim().is_empty()
    {
        return Some(v);
    }
    #[cfg(windows)]
    {
        win_dpapi::read_hkcu_env(env_var)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn inspect_env_key_status(raw_env_var: &str) -> EnvKeyStatus {
    let env_var = match validate_env_var_name(raw_env_var) {
        Ok(v) => v,
        Err(err) => {
            return EnvKeyStatus {
                env_var: raw_env_var.trim().to_string(),
                present: false,
                encrypted_valid: false,
                plaintext_rejected: false,
                persisted_user_env: false,
                detail: err,
            };
        }
    };
    #[cfg(windows)]
    let persisted = win_dpapi::read_hkcu_env(&env_var).is_some();
    #[cfg(not(windows))]
    let persisted = false;

    let Some(raw) = read_env_value(&env_var) else {
        return EnvKeyStatus {
            env_var: env_var.clone(),
            present: false,
            encrypted_valid: false,
            plaintext_rejected: false,
            persisted_user_env: persisted,
            detail: format!("未检测到环境变量 {env_var}，可选择本机私钥后一键带盐加密写入"),
        };
    };

    if raw.contains("-----BEGIN") {
        return EnvKeyStatus {
            env_var: env_var.clone(),
            present: true,
            encrypted_valid: false,
            plaintext_rejected: true,
            persisted_user_env: persisted,
            detail: format!("安全拦截：{env_var} 中检测到明文私钥，请改用带盐加密写入"),
        };
    }

    match decrypt_salted_key(&raw) {
        Ok(mut plain) => {
            zeroize(&mut plain);
            EnvKeyStatus {
                env_var: env_var.clone(),
                present: true,
                encrypted_valid: true,
                plaintext_rejected: false,
                persisted_user_env: persisted,
                detail: format!(
                    "已就绪：{env_var} 校验通过（32 字节随机盐 + Windows DPAPI{}）",
                    if persisted {
                        " · 已持久化到用户环境"
                    } else {
                        " · 仅当前进程"
                    }
                ),
            }
        }
        Err(err) => EnvKeyStatus {
            env_var,
            present: true,
            encrypted_valid: false,
            plaintext_rejected: false,
            persisted_user_env: persisted,
            detail: err,
        },
    }
}

/// 读取本地私钥文件并在内存中用随机盐 + DPAPI 加密，写入进程/用户环境变量（明文绝不返回给前端或写入日志）。
/// Encrypt a local private key file with random salt + DPAPI into an environment variable without exposing plaintext.
pub fn encrypt_file_to_env(
    key_file_path: &str,
    raw_env_var: &str,
    persist_user_env: bool,
) -> Result<EnvKeyStatus, String> {
    let env_var = validate_env_var_name(raw_env_var)?;
    let path = Path::new(key_file_path.trim());
    if !path.is_file() {
        return Err("找不到指定的本机私钥文件".into());
    }
    let meta = fs::metadata(path).map_err(|_| "无法读取私钥文件元数据".to_string())?;
    if meta.len() == 0 || meta.len() as usize > MAX_KEY_FILE_BYTES {
        return Err("私钥文件为空或超过 64 KiB 上限".into());
    }
    let mut raw_bytes = fs::read(path).map_err(|_| "无法读取私钥文件内容".to_string())?;
    let envelope = encrypt_salted_key(&raw_bytes);
    zeroize(&mut raw_bytes);
    let envelope = envelope?;

    #[cfg(windows)]
    {
        win_dpapi::set_process_env(&env_var, &envelope)?;
        if persist_user_env {
            win_dpapi::write_hkcu_env(&env_var, &envelope)?;
        }
        Ok(inspect_env_key_status(&env_var))
    }
    #[cfg(not(windows))]
    {
        let _ = (envelope, persist_user_env);
        Err("当前平台暂不支持写入 Windows DPAPI 环境变量私钥".into())
    }
}

/// 从带盐加密的环境变量解密私钥并写入仅所有者可读的临时文件，返回自动销毁守卫。
/// Decrypt a salted DPAPI env key into a strictly owner-only ephemeral file with burn-on-drop guard.
pub fn materialize_env_key(raw_env_var: &str) -> Result<EphemeralKeyGuard, String> {
    let env_var = validate_env_var_name(raw_env_var)?;
    let raw = read_env_value(&env_var).ok_or_else(|| {
        format!("未找到私钥环境变量 {env_var}，请先将本机私钥带盐加密写入环境变量")
    })?;
    let mut plain = decrypt_salted_key(&raw)?;

    #[cfg(windows)]
    {
        let dir = runtime_key_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("创建临时私钥目录失败：{e}"))?;
        let mut rand_id = [0u8; 8];
        win_dpapi::random_bytes(&mut rand_id)?;
        let hex: String = rand_id.iter().map(|b| format!("{b:02x}")).collect();
        let file_path = dir.join(format!("wiesler-ephem-{}-{hex}.key", std::process::id()));
        let res = win_dpapi::write_owner_only_file(&file_path, &plain);
        zeroize(&mut plain);
        res?;
        Ok(EphemeralKeyGuard {
            path: Some(file_path),
        })
    }
    #[cfg(not(windows))]
    {
        zeroize(&mut plain);
        Err("当前平台暂不支持临时私钥落地".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOCK_KEY: &[u8] = b"-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n-----END OPENSSH PRIVATE KEY-----\n";

    #[test]
    fn rejects_plaintext_private_keys_and_bad_env_names() {
        assert!(validate_env_var_name("WIESLER_SSH_KEY_ENC").is_ok());
        assert!(validate_env_var_name("1BAD").is_err());
        assert!(validate_env_var_name("BAD-NAME").is_err());

        let err = parse_envelope(
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----",
        )
        .unwrap_err();
        assert!(err.contains("明文私钥"));
        assert!(parse_envelope("not-a-valid-envelope").is_err());
    }

    #[test]
    fn base64_roundtrips_binary_payloads() {
        for sample in [
            b"" as &[u8],
            b"a",
            b"ab",
            b"abc",
            b"hello world!",
            &[0u8, 255, 128, 64, 1],
        ] {
            if sample.is_empty() {
                continue;
            }
            let enc = base64_encode(sample);
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, sample);
        }
    }

    #[cfg(windows)]
    #[test]
    fn salted_dpapi_roundtrip_uses_unique_salt_and_detects_tampering() {
        let env1 = encrypt_salted_key(MOCK_KEY).unwrap();
        let env2 = encrypt_salted_key(MOCK_KEY).unwrap();
        assert!(env1.starts_with("wiesler-dpapi-v1:"));
        // 每次加密必须生成不同随机盐，禁止相同密文。
        assert_ne!(env1, env2);
        assert!(!env1.contains("OPENSSH"));

        let dec1 = decrypt_salted_key(&env1).unwrap();
        let dec2 = decrypt_salted_key(&env2).unwrap();
        assert_eq!(dec1, MOCK_KEY);
        assert_eq!(dec2, MOCK_KEY);

        // 篡改盐值必须导致 DPAPI 认证解密失败。
        let parts: Vec<&str> = env1.split(':').collect();
        let mut bad_salt = base64_decode(parts[1]).unwrap();
        bad_salt[0] ^= 0xFF;
        let tampered = format!("{}:{}:{}", parts[0], base64_encode(&bad_salt), parts[2]);
        assert!(decrypt_salted_key(&tampered).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn ephemeral_key_guard_creates_and_burns_file_cleanly() {
        let env = encrypt_salted_key(MOCK_KEY).unwrap();
        let var = format!("WIESLER_TEST_KEY_{}", std::process::id());
        win_dpapi::set_process_env(&var, &env).unwrap();
        let mut guard = materialize_env_key(&var).unwrap();
        let path = guard.path().unwrap().to_path_buf();
        assert!(path.is_file());
        assert_eq!(fs::read(&path).unwrap(), MOCK_KEY);
        guard.burn();
        assert!(!path.exists());
    }
}
