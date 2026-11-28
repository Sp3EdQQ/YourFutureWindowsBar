//! Port of `src/services/badges.ts`: unread counts and other badges apps put on their taskbar
//! button. Two sources:
//! - Win32 apps (Discord, Telegram, Electron apps) draw an overlay icon with ITaskbarList3, which
//!   reaches the dock while it hosts the task band (services/taskbar_host.rs).
//! - Packaged apps (WhatsApp, Teams, Mail) post a badge notification; Windows keeps it in the
//!   notification database, read here again whenever Windows writes to its folder.
//!
//! Apps started before the dock badge Explorer's button only: their count comes from there
//! (services/explorer_buttons.rs, UI Automation).

use std::cell::Cell;
use std::collections::HashMap;

use crate::native::shell_events::{WatchId, on_watch_change};
use crate::runtime::sqlite::ReadonlyDatabase;
use crate::services::explorer_buttons::{acquire_explorer_buttons, explorer_state_for};
use crate::services::taskbar_host::{Img, OVERLAYS, acquire_taskbar_host};
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Debug, PartialEq)]
pub struct Badge {
    /// "44", "99+", or "" when the badge is a picture or a dot.
    pub text: String,
    /// Overlay icon: Win32 apps draw their badge (count included) as a small icon.
    pub image: Option<Img>,
}

thread_local! {
    /// Badge value by package family name (`Name_publisherId`).
    pub static PACKAGE_BADGES: Store<HashMap<String, String>> = Store::default();
    static READING: Cell<bool> = const { Cell::new(false) };
}

fn db_path() -> String {
    format!(
        "{}\\Microsoft\\Windows\\Notifications\\wpndatabase.db",
        std::env::var("LOCALAPPDATA").unwrap_or_default()
    )
}

/// `value="44"` in a badge notification's XML payload.
fn badge_value(payload: &str) -> Option<String> {
    let at = payload.find("value")?;
    let rest = payload[at + 5..]
        .trim_start()
        .strip_prefix('=')?
        .trim_start()
        .strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

fn read_package_badges() -> Result<HashMap<String, String>, String> {
    let path = db_path();
    if !std::path::Path::new(&path).exists() {
        return Ok(HashMap::new());
    }
    let db = ReadonlyDatabase::open(&path)?;
    let rows = db.all(
        "select h.PrimaryId as id, cast(n.Payload as text) as payload from Notification n join NotificationHandler h on h.RecordId = n.HandlerId where n.Type = 'badge'",
    )?;
    let mut next = HashMap::new();
    for row in rows {
        let (Some(id), Some(payload)) = (row.first(), row.get(1)) else {
            continue;
        };
        let family = id.split('!').next().unwrap_or("").to_string();
        if let Some(value) = badge_value(payload)
            && value != "none"
            && value != "0"
        {
            next.insert(family, value);
        }
    }
    Ok(next)
}

/// Reads the notification database's badges (on a worker); runs when Windows writes the database.
fn refresh_badges() {
    if READING.with(|r| r.replace(true)) {
        return;
    }
    crate::rt::spawn(read_package_badges, |result| {
        READING.with(|r| r.set(false));
        match result {
            Ok(next) => PACKAGE_BADGES.with(|b| b.update_if_changed(|b| *b = next)),
            // The database is busy now and then (Windows writes to it); read again on its next write.
            Err(error) if !error.contains("locked") && !error.contains("busy") => {
                crate::log::write(format_args!("[badges] {error}"))
            }
            Err(_) => {}
        }
    });
}

/// Starts both badge sources; returns the release function.
pub fn acquire_badges() -> Unsub {
    let host = acquire_taskbar_host();
    let explorer = acquire_explorer_buttons();
    refresh_badges();
    let writes = on_watch_change(&[WatchId::Notifications], refresh_badges, 300);
    Box::new(move || {
        host();
        explorer();
        writes();
    })
}

/// The package family of a packaged app: from its AppUserModelID ("shell:AppsFolder\Name_publisher!App"),
/// else a WindowsApps path (`…\WindowsApps\Name_1.2.3.0_x64__publisher\App.exe` → `Name_publisher`).
pub fn package_family_of(exe: &str) -> Option<String> {
    const APPS: &str = "shell:AppsFolder\\";
    if exe.get(..APPS.len()).is_some_and(|p| p.eq_ignore_ascii_case(APPS)) {
        let id = &exe[APPS.len()..];
        return id.find('!').map(|i| id[..i].to_string());
    }
    const DIR: &[u8] = b"\\windowsapps\\";
    let at = exe
        .as_bytes()
        .windows(DIR.len())
        .position(|w| w.eq_ignore_ascii_case(DIR))?;
    // "Name_version_arch_resource__publisher", a folder holding the program.
    let (folder, _) = exe[at + DIR.len()..].split_once('\\')?;
    let (name, tail) = folder.split_once('_')?;
    let (_, publisher) = tail.split_once("__")?;
    (!name.is_empty() && !publisher.is_empty()).then(|| format!("{name}_{publisher}"))
}

fn count_text(n: u64) -> String {
    if n > 99 { "99+".into() } else { n.to_string() }
}

/// The badge to draw on an app icon. Reads stores, so the icon follows changes.
pub fn badge_for(exe: &str) -> Option<Badge> {
    if let Some(family) = package_family_of(exe) {
        let value = PACKAGE_BADGES.with(|b| {
            b.get()
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&family))
                .map(|(_, v)| v.clone())
        });
        if let Some(v) = value {
            let text = v.parse::<u64>().map(count_text).unwrap_or_default();
            return Some(Badge { text, image: None });
        }
    }
    let key = exe.to_lowercase();
    let overlay = OVERLAYS.with(|o| {
        o.get().values().find(|o| o.key == key).map(|o| Badge {
            text: String::new(),
            image: Some(o.image.clone()),
        })
    });
    // Apps started before the dock badge Explorer's button only: take the count from there.
    overlay.or_else(|| explorer_state_for(exe)?.badge.map(|text| Badge { text, image: None }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_and_values() {
        assert_eq!(
            package_family_of("shell:AppsFolder\\5319275A.WhatsAppDesktop_cv1t1ezwj8rmp!App").as_deref(),
            Some("5319275A.WhatsAppDesktop_cv1t1ezwj8rmp")
        );
        assert_eq!(
            package_family_of("C:\\Program Files\\WindowsApps\\MSTeams_24.1.0.0_x64__8wekyb3d8bbwe\\ms-teams.exe")
                .as_deref(),
            Some("MSTeams_8wekyb3d8bbwe")
        );
        assert_eq!(package_family_of("C:\\Program Files\\App\\app.exe"), None);
        assert_eq!(badge_value(r#"<badge value="44"/>"#).as_deref(), Some("44"));
        assert_eq!(badge_value(r#"<badge value = "none" />"#).as_deref(), Some("none"));
        assert_eq!(count_text(120), "99+");
    }

    /// The real notification database (needs a Windows session).
    #[test]
    #[ignore]
    fn reads_the_notification_database() {
        let badges = read_package_badges().unwrap();
        eprintln!("{badges:?}");
    }
}
