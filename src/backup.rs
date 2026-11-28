//! Backups, as opentaskbar's `.otbackup`: one file with all settings, the profiles, the widgets
//! with their pinned apps, and the active theme's files when it is the user's own. Importing
//! checks the file, restores the theme's folder and puts the settings on.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config;
use crate::theme_packs::{is_user, reload_user_themes, user_dir};
use crate::util::{base64_decode, base64_encode};

const FORMAT: &str = "windows-bar-rs-backup";
pub const EXTENSION: &str = "wbbackup";
/// A theme folder bigger than this is left out of the backup (icon packs are small images).
const THEME_LIMIT: u64 = 16 * 1024 * 1024;

/// The file types for the Open and Save dialogs.
pub fn filters() -> Vec<(String, Vec<String>)> {
    vec![("Kopia zapasowa WindowsBar".into(), vec![EXTENSION.into()])]
}

/// "WindowsBar 2026-11-27.wbbackup".
pub fn default_name() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("WindowsBar {:04}-{:02}-{:02}.{EXTENSION}", t.wYear, t.wMonth, t.wDay)
}

/// The theme folder's files, by their path inside it ("icons/pack.json"), in base64.
fn theme_files(folder: &str) -> Option<Value> {
    let root = user_dir().join(folder);
    let mut files = Map::new();
    let mut total = 0u64;
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            total += meta.len();
            if total > THEME_LIMIT {
                elog!("[backup] theme {folder} is over {THEME_LIMIT} bytes: left out");
                return None;
            }
            let rel = path.strip_prefix(&root).ok()?.to_string_lossy().replace('\\', "/");
            files.insert(rel, Value::String(base64_encode(&std::fs::read(&path).ok()?)));
        }
    }
    Some(json!({ "folder": folder, "files": files }))
}

/// Writes the backup to `path`.
pub fn export_to(path: &Path) -> Result<(), String> {
    let mut c = config::snapshot();
    crate::profiles::store_active(&mut c);
    let theme = c
        .theme
        .strip_prefix("user:")
        .filter(|_| is_user(&c.theme))
        .and_then(theme_files)
        .unwrap_or(Value::Null);
    let doc = json!({
        "format": FORMAT,
        "version": 1,
        "app": env!("CARGO_PKG_VERSION"),
        "config": serde_json::to_value(&c).map_err(|e| e.to_string())?,
        "theme": theme,
    });
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// A file's place inside the theme folder, refused when it would land outside it.
fn inside(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel);
    let safe = rel.components().all(|c| matches!(c, Component::Normal(_)));
    (safe && rel.components().next().is_some()).then(|| root.join(rel))
}

/// What an import found in the file, for the line under the buttons.
pub struct Imported {
    pub profiles: usize,
    pub theme: Option<String>,
}

/// Checks the backup at `path`, restores its theme folder and puts its settings on. Autostart
/// stays as it is on this machine.
pub fn import_from(path: &Path) -> Result<Imported, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let doc: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "To nie jest plik kopii zapasowej WindowsBar.".to_string())?;
    if doc.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("To nie jest plik kopii zapasowej WindowsBar.".into());
    }
    let Some(settings @ Value::Object(_)) = doc.get("config").cloned() else {
        return Err("W pliku nie ma ustawień.".into());
    };
    // The theme first, so the settings that name it find it.
    let mut theme = None;
    if let Some(t) = doc.get("theme").filter(|t| t.is_object()) {
        let folder = t.get("folder").and_then(Value::as_str).unwrap_or_default();
        let root = inside(&user_dir(), folder).ok_or("Nieprawidłowa nazwa motywu w pliku.")?;
        let files = t.get("files").and_then(Value::as_object).cloned().unwrap_or_default();
        for (rel, data) in &files {
            let target = inside(&root, rel).ok_or("Nieprawidłowa ścieżka pliku motywu.")?;
            let bytes = data.as_str().and_then(base64_decode).ok_or("Uszkodzony plik motywu.")?;
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&target, bytes).map_err(|e| e.to_string())?;
        }
        reload_user_themes();
        theme = Some(folder.to_string());
    }
    let mut next = config::from_value(settings);
    let profiles = next.profiles.len();
    config::update(|c| {
        next.autostart = c.autostart;
        *c = next;
    });
    config::save_config();
    Ok(Imported { profiles, theme })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        let root = Path::new("C:\\themes\\mine");
        assert_eq!(inside(root, "icons/pack.json"), Some(root.join("icons/pack.json")));
        assert_eq!(inside(root, "../other/theme.json"), None);
        assert_eq!(inside(root, "C:\\Windows\\x.dll"), None);
        assert_eq!(inside(root, "\\x"), None);
        assert_eq!(inside(root, ""), None);
    }
}
