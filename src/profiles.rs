//! Dock profiles, as opentaskbar's: named snapshots of the whole dock (the widgets in their
//! order, pinned apps, look, theme and behaviour) to switch between from the settings or the
//! bar's menu. The live configuration is the active profile's working copy: it is written back
//! into the profile on each switch and backup, so changes made meanwhile are kept.

use serde_json::{Map, Value};

use crate::config::{self, DockConfig, Profile};

/// Keys that belong to this machine, not to a profile.
const MACHINE: &[&str] = &[
    "version",
    "profiles",
    "activeProfile",
    "autostart",
    "autoUpdate",
    "focusMode",
];

/// The profile part of a configuration.
fn capture(c: &DockConfig) -> Map<String, Value> {
    let Ok(Value::Object(mut map)) = serde_json::to_value(c) else {
        return Map::new();
    };
    for key in MACHINE {
        map.remove(*key);
    }
    map
}

/// `settings` over the defaults, with this machine's keys taken from `c`.
fn restore(c: &DockConfig, settings: &Map<String, Value>) -> DockConfig {
    let mut map = settings.clone();
    if let Ok(Value::Object(own)) = serde_json::to_value(c) {
        for key in MACHINE {
            if let Some(v) = own.get(*key) {
                map.insert((*key).to_string(), v.clone());
            }
        }
    }
    config::from_value(Value::Object(map))
}

/// Writes the live configuration into the active profile.
pub fn store_active(c: &mut DockConfig) {
    if c.active_profile.is_empty() {
        return;
    }
    let settings = capture(c);
    let id = c.active_profile.clone();
    if let Some(p) = c.profiles.iter_mut().find(|p| p.id == id) {
        p.settings = settings;
    }
}

/// "Profil 1", "Profil 2"…: the first one not taken.
fn next_name(list: &[Profile]) -> String {
    (1..)
        .map(|n| format!("Profil {n}"))
        .find(|name| !list.iter().any(|p| &p.name == name))
        .unwrap_or_default()
}

/// The profile's name as shown: "Bez nazwy" while its field is empty.
pub fn shown_name(p: &Profile) -> String {
    if p.name.trim().is_empty() {
        "Bez nazwy".into()
    } else {
        p.name.clone()
    }
}

/// Saves the dock as it is now as a new profile and makes it the one in use.
pub fn create() {
    config::update(|c| {
        store_active(c);
        let id = config::new_instance_id("profile");
        let name = next_name(&c.profiles);
        let settings = capture(c);
        c.profiles.push(Profile {
            id: id.clone(),
            name,
            settings,
        });
        c.active_profile = id;
    });
    config::save_config();
}

/// Keeps the dock as it is in the profile in use, then puts on the profile `id`.
pub fn switch_to(id: &str) {
    config::update(|c| {
        if c.active_profile == id {
            return;
        }
        store_active(c);
        let Some(target) = c.profiles.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let mut next = restore(c, &target.settings);
        next.active_profile = target.id;
        *c = next;
    });
    config::save_config();
    // The widgets the other profile had stop now.
    let keep: Vec<String> = config::get(|c| c.widgets.iter().map(|w| w.id.clone()).collect());
    crate::widgets::host::prune_widgets(&keep);
}

pub fn rename(id: &str, name: String) {
    config::update(|c| {
        if let Some(p) = c.profiles.iter_mut().find(|p| p.id == id) {
            p.name = name;
        }
    });
    config::save_config();
}

/// Removes a profile; deleting the one in use keeps the dock as it is, outside any profile.
pub fn delete(id: &str) {
    config::update(|c| {
        c.profiles.retain(|p| p.id != id);
        if c.active_profile == id {
            c.active_profile.clear();
        }
    });
    config::save_config();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_and_restore() {
        let mut c = config::default_config();
        c.autostart = true;
        c.corner_radius = 4.0;
        let settings = capture(&c);
        assert!(!settings.contains_key("autostart"));
        assert!(!settings.contains_key("profiles"));
        assert_eq!(settings.get("cornerRadius"), Some(&Value::from(4.0)));

        // A profile never changes this machine's keys.
        let mut other = config::default_config();
        other.autostart = false;
        other.profiles.push(Profile {
            id: "p".into(),
            name: "A".into(),
            settings: Map::new(),
        });
        let back = restore(&other, &settings);
        assert_eq!(back.corner_radius, 4.0);
        assert!(!back.autostart);
        assert_eq!(back.profiles.len(), 1);
    }

    #[test]
    fn names() {
        let p = |name: &str| Profile {
            id: name.into(),
            name: name.into(),
            settings: Map::new(),
        };
        assert_eq!(next_name(&[]), "Profil 1");
        assert_eq!(next_name(&[p("Profil 1"), p("Profil 3")]), "Profil 2");
        assert_eq!(shown_name(&p(" ")), "Bez nazwy");
    }
}
