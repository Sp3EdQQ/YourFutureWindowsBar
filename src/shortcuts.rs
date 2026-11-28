//! The dock's system-wide keyboard shortcuts, as opentaskbar's: what each one does, and keeping
//! Windows' registrations in step with the settings (`DockConfig::hotkeys`).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::config;
use crate::native::hotkeys::{Combo, set_hotkeys};

pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    run: fn(),
}

pub const ACTIONS: &[Action] = &[
    Action {
        id: "toggleDock",
        label: "Pokaż lub ukryj pasek",
        description: "Chowa pasek; ten sam skrót go przywraca.",
        run: toggle_dock,
    },
    Action {
        id: "search",
        label: "Wyszukiwanie Windows",
        description: "Otwiera wyszukiwanie, tak jak Win+S.",
        run: search,
    },
    Action {
        id: "focusMode",
        label: "Tryb skupienia",
        description: "Włącza i wyłącza tryb skupienia.",
        run: crate::focus::toggle,
    },
    Action {
        id: "settings",
        label: "Ustawienia paska",
        description: "Otwiera tę stronę.",
        run: open_settings,
    },
];

fn toggle_dock() {
    use crate::native::dock_window::DockWindow;
    if let Some(d) = DockWindow::current() {
        d.toggle_hidden_by_user();
        // The second bar goes and comes back with the dock.
        if let Some(s) = DockWindow::second()
            && s.hidden_by_user() != d.hidden_by_user()
        {
            s.toggle_hidden_by_user();
        }
    }
}

fn open_settings() {
    crate::gallery::open_gallery(crate::gallery::Page::Settings);
}

/// Win+S, once the shortcut's own keys are up (held Ctrl or Alt would join in).
fn search() {
    after_release(10, || {
        crate::native::win32::tap_keys(&[crate::native::win32::vk::LWIN, b'S'])
    });
}

fn modifiers_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    [0x10, 0x11, 0x12, 0x5B, 0x5C]
        .iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk) } < 0)
}

fn after_release(tries: u32, f: fn()) {
    if !modifiers_down() || tries == 0 {
        f();
        return;
    }
    crate::rt::set_timeout(40, move || after_release(tries - 1, f));
}

thread_local! {
    /// What Windows holds now (action id → keys), and the ones it refused.
    static APPLIED: RefCell<Option<BTreeMap<String, String>>> = const { RefCell::new(None) };
    static REFUSED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// A shortcut field is recording: every shortcut is let go so the keys reach it.
    static PAUSED: Cell<bool> = const { Cell::new(false) };
}

/// The action's keys ("" when it has none).
pub fn keys_of(id: &str) -> String {
    config::get(|c| c.hotkeys.get(id).cloned().unwrap_or_default())
}

/// Windows would not give the action its keys: another program holds them.
pub fn refused(id: &str) -> bool {
    REFUSED.with(|r| r.borrow().iter().any(|x| x == id))
}

/// The other action already using `keys`, if any.
pub fn taken_by(id: &str, keys: &str) -> Option<&'static Action> {
    let combo = Combo::parse(keys)?;
    config::get(|c| {
        ACTIONS
            .iter()
            .find(|a| a.id != id && c.hotkeys.get(a.id).and_then(|k| Combo::parse(k)) == Some(combo))
    })
}

pub fn set_keys(id: &str, keys: String) {
    config::update(|c| {
        if keys.is_empty() {
            c.hotkeys.remove(id);
        } else {
            c.hotkeys.insert(id.to_string(), keys);
        }
    });
    config::save_config();
}

pub fn pause(paused: bool) {
    if PAUSED.with(|p| p.replace(paused)) != paused {
        APPLIED.with(|a| *a.borrow_mut() = None);
        apply();
    }
}

/// Registers the configured shortcuts when they changed since the last time.
fn apply() {
    let wanted = if PAUSED.with(Cell::get) {
        BTreeMap::new()
    } else {
        config::get(|c| c.hotkeys.clone())
    };
    if APPLIED.with(|a| a.borrow().as_ref() == Some(&wanted)) {
        return;
    }
    let mut list: Vec<(Combo, Rc<dyn Fn()>)> = Vec::new();
    let mut ids: Vec<&'static str> = Vec::new();
    for action in ACTIONS {
        if let Some(combo) = wanted.get(action.id).and_then(|k| Combo::parse(k)) {
            let run = action.run;
            list.push((combo, Rc::new(run)));
            ids.push(action.id);
        }
    }
    let combos: Vec<Combo> = list.iter().map(|(c, _)| *c).collect();
    let refused = set_hotkeys(list);
    let refused_ids: Vec<String> = ids
        .iter()
        .zip(&combos)
        .filter(|(_, c)| refused.contains(c))
        .map(|(id, _)| id.to_string())
        .collect();
    if !refused_ids.is_empty() {
        elog!("[hotkeys] taken by another program: {refused_ids:?}");
    }
    let changed = REFUSED.with(|r| r.replace(refused_ids.clone())) != refused_ids;
    APPLIED.with(|a| *a.borrow_mut() = Some(wanted));
    if changed {
        crate::ui::window::invalidate_all();
    }
}

/// At startup: registers the shortcuts and follows the settings from then on.
pub fn init() {
    apply();
    std::mem::forget(config::on_config_changed(apply));
}
