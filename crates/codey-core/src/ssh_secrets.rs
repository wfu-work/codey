//! Platform OS keychain / credential-manager storage for SSH passwords, with
//! seamless fallback to `0600` file storage on headless servers.
//!
//! Secrets are never passed on process command-line arguments:
//! - macOS: `/usr/bin/security -i` reads a pure-ASCII base64url-encoded payload
//!   from stdin (`-U` atomic upsert) under service `ai.codey.ssh`.
//! - Linux: `secret-tool` (freedesktop Secret Service / GNOME Keyring / KWallet)
//!   reads the payload from stdin when a D-Bus session is available.
//! - Windows: native Win32 Credential Manager (`advapi32.dll` `CredWriteW` /
//!   `CredReadW` / `CredDeleteW`).
//! - Headless / locked keyring / `CODEY_SSH_KEYRING=off`: returns
//!   [`SecretError::Unavailable`] so callers fall back cleanly to `0600`
//!   `ssh.json`.

use std::{
    collections::HashMap,
    path::Path,
    sync::Mutex,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use sha2::{Digest as _, Sha256};

/// Keychain / credential-service identifier shared across all Codey instances.
pub const SERVICE_NAME: &str = "ai.codey.ssh";

const PAYLOAD_PREFIX: &str = "b64:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// OS keychain/keyring is absent, locked, disabled, or non-interactive.
    Unavailable(String),
    /// Keychain is available, but the stored payload could not be decoded.
    Corrupt(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "OS credential store unavailable: {msg}"),
            Self::Corrupt(msg) => write!(f, "stored SSH credential is corrupt: {msg}"),
        }
    }
}

impl std::error::Error for SecretError {}

/// Abstraction over OS credential stores so persistence and migration logic can
/// be tested deterministically without touching the developer's login keychain.
pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, SecretError>;
    fn set(&self, account: &str, secret: &str) -> Result<(), SecretError>;
    fn delete(&self, account: &str) -> Result<(), SecretError>;
}

/// Deterministic, shell-safe account identifier scoped to `(codey_home, server_id)`.
/// Isolates `~/.codey`, `~/.codey-dev`, and custom `$CODEY_HOME` profiles.
pub fn account_key(home: &Path, server_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(home.to_string_lossy().as_bytes());
    let home_digest = hasher.finalize();
    let home_hex: String = home_digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let safe_id: String = server_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .take(64)
        .collect();
    format!("{home_hex}.{safe_id}")
}

pub(crate) fn encode_payload(secret: &str) -> String {
    format!("{PAYLOAD_PREFIX}{}", B64.encode(secret.as_bytes()))
}

pub(crate) fn decode_payload(raw: &str) -> Result<String, SecretError> {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if let Some(encoded) = trimmed.strip_prefix(PAYLOAD_PREFIX) {
        let bytes = B64
            .decode(encoded)
            .map_err(|err| SecretError::Corrupt(err.to_string()))?;
        String::from_utf8(bytes).map_err(|err| SecretError::Corrupt(err.to_string()))
    } else {
        Ok(trimmed.to_string())
    }
}

fn keyring_disabled_by_env() -> bool {
    if let Ok(val) = std::env::var("CODEY_SSH_KEYRING") {
        let lower = val.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "0" | "off" | "false" | "disabled" | "file") {
            return true;
        }
        if matches!(lower.as_str(), "1" | "on" | "true" | "enabled" | "os") {
            return false;
        }
    }
    // Never touch the developer's real OS login keychain during `cargo test`.
    cfg!(test)
}

/// The default OS-backed secret store.
#[derive(Default)]
pub struct OsSecretStore;

impl SecretStore for OsSecretStore {
    fn get(&self, account: &str) -> Result<Option<String>, SecretError> {
        if keyring_disabled_by_env() {
            return Err(SecretError::Unavailable("disabled".into()));
        }
        platform::get(account)
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), SecretError> {
        if keyring_disabled_by_env() {
            return Err(SecretError::Unavailable("disabled".into()));
        }
        platform::set(account, secret)
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        if keyring_disabled_by_env() {
            return Err(SecretError::Unavailable("disabled".into()));
        }
        platform::delete(account)
    }
}

/// In-memory secret store for deterministic unit tests.
#[derive(Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.lock().unwrap().is_empty()
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, account: &str) -> Result<Option<String>, SecretError> {
        Ok(self.entries.lock().unwrap().get(account).cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), SecretError> {
        self.entries
            .lock()
            .unwrap()
            .insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        self.entries.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Always-unavailable store simulating headless servers without a keyring daemon.
#[derive(Default)]
pub struct UnavailableSecretStore;

impl SecretStore for UnavailableSecretStore {
    fn get(&self, _account: &str) -> Result<Option<String>, SecretError> {
        Err(SecretError::Unavailable("headless".into()))
    }

    fn set(&self, _account: &str, _secret: &str) -> Result<(), SecretError> {
        Err(SecretError::Unavailable("headless".into()))
    }

    fn delete(&self, _account: &str) -> Result<(), SecretError> {
        Err(SecretError::Unavailable("headless".into()))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{
        io::Write as _,
        process::{Command, Stdio},
    };

    use super::{SERVICE_NAME, SecretError, decode_payload, encode_payload};

    pub(super) fn get(account: &str) -> Result<Option<String>, SecretError> {
        let output = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", SERVICE_NAME, "-a", account, "-w"])
            .stdin(Stdio::null())
            .output()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if output.status.success() {
            let stdout = String::from_utf8(output.stdout)
                .map_err(|err| SecretError::Corrupt(err.to_string()))?;
            return decode_payload(&stdout).map(Some);
        }
        // Exit code 44 == errSecItemNotFound
        if output.status.code() == Some(44) {
            return Ok(None);
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(SecretError::Unavailable(stderr))
    }

    pub(super) fn set(account: &str, secret: &str) -> Result<(), SecretError> {
        let payload = encode_payload(secret);
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if let Some(mut stdin) = child.stdin.take() {
            let line = format!(
                "add-generic-password -U -s {SERVICE_NAME} -a {account} -w {payload}\n"
            );
            stdin
                .write_all(line.as_bytes())
                .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.success() && stderr.is_empty() {
            Ok(())
        } else {
            Err(SecretError::Unavailable(if stderr.is_empty() {
                format!("security exited with {}", output.status)
            } else {
                stderr
            }))
        }
    }

    pub(super) fn delete(account: &str) -> Result<(), SecretError> {
        let output = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", SERVICE_NAME, "-a", account])
            .stdin(Stdio::null())
            .output()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if output.status.success() || output.status.code() == Some(44) {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(SecretError::Unavailable(stderr))
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        io::Write as _,
        process::{Command, Stdio},
    };

    use super::{SERVICE_NAME, SecretError, decode_payload, encode_payload};

    fn has_session_bus() -> bool {
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty())
    }

    pub(super) fn get(account: &str) -> Result<Option<String>, SecretError> {
        if !has_session_bus() {
            return Err(SecretError::Unavailable("no D-Bus session bus".into()));
        }
        let output = Command::new("secret-tool")
            .args(["lookup", "service", SERVICE_NAME, "account", account])
            .stdin(Stdio::null())
            .output()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if output.status.success() {
            let stdout = String::from_utf8(output.stdout)
                .map_err(|err| SecretError::Corrupt(err.to_string()))?;
            if stdout.is_empty() {
                return Ok(None);
            }
            return decode_payload(&stdout).map(Some);
        }
        // secret-tool returns exit 1 with empty stderr when no matching item exists.
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.code() == Some(1) && stderr.is_empty() {
            return Ok(None);
        }
        Err(SecretError::Unavailable(stderr))
    }

    pub(super) fn set(account: &str, secret: &str) -> Result<(), SecretError> {
        if !has_session_bus() {
            return Err(SecretError::Unavailable("no D-Bus session bus".into()));
        }
        let payload = encode_payload(secret);
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label=Codey SSH",
                "service",
                SERVICE_NAME,
                "account",
                account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload.as_bytes())
                .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(SecretError::Unavailable(stderr))
        }
    }

    pub(super) fn delete(account: &str) -> Result<(), SecretError> {
        if !has_session_bus() {
            return Err(SecretError::Unavailable("no D-Bus session bus".into()));
        }
        let output = Command::new("secret-tool")
            .args(["clear", "service", SERVICE_NAME, "account", account])
            .stdin(Stdio::null())
            .output()
            .map_err(|err| SecretError::Unavailable(err.to_string()))?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(SecretError::Unavailable(stderr))
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    use super::{SERVICE_NAME, SecretError, decode_payload, encode_payload};

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: u32 = 1168;

    #[repr(C)]
    struct FileTime {
        low_date_time: u32,
        high_date_time: u32,
    }

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: FileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
        fn CredReadW(
            target_name: *const u16,
            cred_type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
        fn CredFree(buffer: *const c_void);
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    fn wide_target(account: &str) -> Vec<u16> {
        format!("{SERVICE_NAME}:{account}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn get(account: &str) -> Result<Option<String>, SecretError> {
        let target = wide_target(account);
        let mut ptr: *mut CredentialW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated UTF-16 and `ptr` is valid writable out-pointer.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 {
            // SAFETY: thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(SecretError::Unavailable(format!("CredReadW failed (error {err})")));
        }
        // SAFETY: `CredReadW` succeeded so `ptr` is valid until `CredFree`.
        let result = unsafe {
            let cred = &*ptr;
            let bytes = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
            };
            let text = std::str::from_utf8(bytes)
                .map_err(|err| SecretError::Corrupt(err.to_string()))
                .and_then(decode_payload);
            CredFree(ptr.cast::<c_void>());
            text
        };
        result.map(Some)
    }

    pub(super) fn set(account: &str, secret: &str) -> Result<(), SecretError> {
        let mut target = wide_target(account);
        let mut user: Vec<u16> = account.encode_utf16().chain(std::iter::once(0)).collect();
        let mut blob = encode_payload(secret).into_bytes();
        let cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            last_written: FileTime { low_date_time: 0, high_date_time: 0 },
            credential_blob_size: blob.len() as u32,
            credential_blob: blob.as_mut_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: std::ptr::null_mut(),
            target_alias: std::ptr::null_mut(),
            user_name: user.as_mut_ptr(),
        };
        // SAFETY: all pointers inside `cred` remain valid for the duration of `CredWriteW`.
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok != 0 {
            Ok(())
        } else {
            // SAFETY: thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            Err(SecretError::Unavailable(format!("CredWriteW failed (error {err})")))
        }
    }

    pub(super) fn delete(account: &str) -> Result<(), SecretError> {
        let target = wide_target(account);
        // SAFETY: `target` is NUL-terminated UTF-16.
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok != 0 {
            return Ok(());
        }
        // SAFETY: thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        if err == ERROR_NOT_FOUND {
            Ok(())
        } else {
            Err(SecretError::Unavailable(format!("CredDeleteW failed (error {err})")))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use super::SecretError;

    pub(super) fn get(_account: &str) -> Result<Option<String>, SecretError> {
        Err(SecretError::Unavailable("unsupported platform".into()))
    }

    pub(super) fn set(_account: &str, _secret: &str) -> Result<(), SecretError> {
        Err(SecretError::Unavailable("unsupported platform".into()))
    }

    pub(super) fn delete(_account: &str) -> Result<(), SecretError> {
        Err(SecretError::Unavailable("unsupported platform".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_round_trips_unicode_spaces_and_newlines() {
        let secret = "p@ss w0rd\n'quoted' \"中文\" 🔐";
        let encoded = encode_payload(secret);
        assert!(encoded.starts_with(PAYLOAD_PREFIX));
        assert!(encoded.bytes().all(|b| b.is_ascii_graphic()));
        assert_eq!(decode_payload(&format!("{encoded}\n")).unwrap(), secret);
        assert_eq!(decode_payload("legacy-plain\r\n").unwrap(), "legacy-plain");
    }

    #[test]
    fn account_key_is_scoped_by_home_and_sanitized() {
        let a = account_key(Path::new("/Users/alice/.codey"), "srv 1/2");
        let b = account_key(Path::new("/Users/alice/.codey-dev"), "srv 1/2");
        assert_ne!(a, b);
        assert!(a.ends_with(".srv_1_2"));
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')));
    }
}
