//! A per-user secret store for API keys the user types, after opentaskbar's `AiSecretStore` (MIT):
//! each secret is a Windows DPAPI blob (CryptProtectData, current user, with this app's entropy) in
//! `%LOCALAPPDATA%\windows-bar-rs\secrets\<name>.bin`. Secrets never enter `config.json` or a
//! backup of it, and are never logged.

use std::cell::Cell;
use std::path::PathBuf;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

use crate::ui::store::Store;
use crate::util::{Listeners, Unsub, subscribe};

const ENTROPY: &[u8] = b"WindowsBarRs.SecretStore.v1";
const MAX_FILE: u64 = 1 << 16;

thread_local! {
    /// Bumped on every change, so views and pollers that read a secret follow it.
    pub static SECRETS_VERSION: Store<u64> = Store::default();
    static ROOT_OVERRIDE: Cell<Option<&'static str>> = const { Cell::new(None) };
    static CHANGED: Listeners<String> = Listeners::default();
}

/// Called with a secret's name after it is saved or removed.
pub fn on_change(f: impl Fn(&str) + 'static) -> Unsub {
    subscribe(&CHANGED, move |name: &String| f(name))
}

fn root() -> PathBuf {
    if let Some(r) = ROOT_OVERRIDE.with(|r| r.get()) {
        return PathBuf::from(r);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("windows-bar-rs").join("secrets")
}

/// `<root>\<name>.bin`, the name reduced to letters, digits, '-' and '_'.
fn path_of(name: &str) -> Option<PathBuf> {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    (!clean.is_empty()).then(|| root().join(format!("{clean}.bin")))
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(HLOCAL(out.pbData as *mut _));
    }
    bytes
}

pub fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(ENTROPY);
    unsafe {
        CryptProtectData(
            &blob(plain),
            PCWSTR::null(),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }
    .ok()?;
    let bytes = take(out);
    (!bytes.is_empty()).then_some(bytes)
}

pub fn unprotect(cipher: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(ENTROPY);
    unsafe {
        CryptUnprotectData(
            &blob(cipher),
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }
    .ok()?;
    Some(take(out))
}

/// Whether a secret is saved (a file check: no decryption).
pub fn has(name: &str) -> bool {
    path_of(name).is_some_and(|p| p.is_file())
}

/// The secret, decrypted; None when none is saved or it cannot be read (another user's blob).
pub fn get(name: &str) -> Option<String> {
    let path = path_of(name)?;
    let len = std::fs::metadata(&path).ok()?.len();
    if len == 0 || len > MAX_FILE {
        return None;
    }
    let plain = unprotect(&std::fs::read(&path).ok()?)?;
    let text = String::from_utf8(plain).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Saves the secret (an empty value deletes it). Call from the UI thread: it bumps the version.
pub fn set(name: &str, value: &str) -> bool {
    let Some(path) = path_of(name) else { return false };
    let value = value.trim();
    let ok = if value.is_empty() {
        !path.exists() || std::fs::remove_file(&path).is_ok()
    } else {
        match protect(value.as_bytes()) {
            Some(cipher) => {
                let tmp = path.with_extension("bin.tmp");
                path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok())
                    && std::fs::write(&tmp, cipher).is_ok()
                    && std::fs::rename(&tmp, &path).is_ok()
            }
            None => false,
        }
    };
    if !ok {
        elog!("[secrets] could not save {name}");
    }
    SECRETS_VERSION.with(|v| v.update(|n| *n += 1));
    CHANGED.with(|l| l.emit(&name.to_string()));
    ok
}

/// The version of the store, read by views so they redraw when a secret changes.
pub fn version() -> u64 {
    SECRETS_VERSION.with(|v| *v.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("wbrs-secrets-{}", std::process::id()));
        ROOT_OVERRIDE.with(|r| r.set(Some(Box::leak(dir.to_string_lossy().into_owned().into_boxed_str()))));
        let cipher = protect(b"sk-or-v1-test").unwrap();
        assert!(!cipher.windows(8).any(|w| w == b"sk-or-v1"));
        assert_eq!(unprotect(&cipher).unwrap(), b"sk-or-v1-test");
        assert!(!has("openrouter/../x"));
        assert!(set("test-key", "  sk-or-v1-abc  "));
        assert!(has("test-key"));
        assert_eq!(get("test-key").as_deref(), Some("sk-or-v1-abc"));
        let raw = std::fs::read(path_of("test-key").unwrap()).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"sk-or-"));
        assert!(set("test-key", ""));
        assert!(!has("test-key") && get("test-key").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
