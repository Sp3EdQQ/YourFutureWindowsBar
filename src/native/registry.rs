//! HKEY_CURRENT_USER reads and deletes: `readUserValue` of `src/native/shell-item.ts` and the
//! registry calls of `src/services/autostart.ts`.

use std::ffi::c_void;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_ROUTINE_FLAGS, RRF_RT_REG_BINARY,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::core::PWSTR;

use super::wide::{decode_wide, encode_wide, pcwstr, utf16le_units};

fn read_raw(sub: &str, name: &str, flags: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let (sub, name) = (encode_wide(sub), encode_wide(name));
    let mut size = 0u32;
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            pcwstr(&sub),
            pcwstr(&name),
            flags,
            None,
            None,
            Some(&mut size),
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let mut data = vec![0u8; size.max(4) as usize];
        size = data.len() as u32;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            pcwstr(&sub),
            pcwstr(&name),
            flags,
            None,
            Some(data.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        ) != ERROR_SUCCESS
        {
            return None;
        }
        data.truncate(size as usize);
        Some(data)
    }
}

/// `readUserValue(sub, name, "dword")`.
pub fn read_user_dword(sub: &str, name: &str) -> Option<u32> {
    let data = read_raw(sub, name, RRF_RT_REG_DWORD)?;
    Some(u32::from_le_bytes(data.get(..4)?.try_into().ok()?))
}

/// `readUserValue(sub, name, "binary")`.
pub fn read_user_binary(sub: &str, name: &str) -> Option<Vec<u8>> {
    read_raw(sub, name, RRF_RT_REG_BINARY)
}

/// A REG_SZ value of HKCU (`RRF_RT_REG_SZ`).
pub fn read_user_string(sub: &str, name: &str) -> Option<String> {
    let data = read_raw(sub, name, RRF_RT_REG_SZ)?;
    Some(decode_wide(&utf16le_units(&data)))
}

/// The names of the subkeys of HKCU\`sub`.
pub fn user_subkeys(sub: &str) -> Vec<String> {
    let sub = encode_wide(sub);
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, pcwstr(&sub), 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        let mut name = [0u16; 256];
        for i in 0.. {
            let mut len = name.len() as u32;
            if RegEnumKeyExW(
                key,
                i,
                PWSTR(name.as_mut_ptr()),
                &mut len,
                None,
                PWSTR::null(),
                None,
                None,
            ) != ERROR_SUCCESS
            {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Writes a REG_DWORD of HKCU\`sub` (the key must exist); true on success.
pub fn write_user_dword(sub: &str, name: &str, value: u32) -> bool {
    let (sub, name) = (encode_wide(sub), encode_wide(name));
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, pcwstr(&sub), 0, KEY_SET_VALUE, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let ok = RegSetValueExW(key, pcwstr(&name), 0, REG_DWORD, Some(&value.to_le_bytes())) == ERROR_SUCCESS;
        let _ = RegCloseKey(key);
        ok
    }
}

/// Writes a REG_BINARY of HKCU\`sub` (the key must exist); true on success.
pub fn write_user_binary(sub: &str, name: &str, value: &[u8]) -> bool {
    let (sub, name) = (encode_wide(sub), encode_wide(name));
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, pcwstr(&sub), 0, KEY_SET_VALUE, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let ok = RegSetValueExW(key, pcwstr(&name), 0, REG_BINARY, Some(value)) == ERROR_SUCCESS;
        let _ = RegCloseKey(key);
        ok
    }
}

/// `RegDeleteKeyValueW(HKCU, sub, name)`; true when it was there.
pub fn delete_user_value(sub: &str, name: &str) -> bool {
    let (sub, name) = (encode_wide(sub), encode_wide(name));
    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, pcwstr(&sub), pcwstr(&name)) == ERROR_SUCCESS }
}
