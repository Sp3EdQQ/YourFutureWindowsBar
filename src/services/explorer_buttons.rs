//! Port of `src/services/explorer-buttons.ts`: badges and progress as Explorer shows them on its own
//! taskbar buttons (native/taskbar_buttons.rs). Apps started before the dock talk to Explorer only,
//! so this is what lets their counts and progress show up on the dock too.
//!
//! Explorer's UIA events (a button's HelpText changed, buttons added or removed) trigger a read of
//! the buttons, one cross-process UIA search. A burst of events (a progress bar moving, a window
//! opening) is one read, never closer than GAP to the last one. Nothing is read while the dock
//! cannot be seen (covered, locked, screen off): the change waits until it can.
//!
//! The read runs on a worker, so it never stalls the UI thread; the original paused it while a
//! flyout was open (`pauseExplorerButtonsWhile`) because there it blocked the JavaScript thread.

use std::cell::RefCell;
use std::sync::Mutex;
use std::time::Instant;

use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::native::shell_item::program_of_app_id;
use crate::native::taskbar_buttons::{ExplorerButton, ExplorerWatch, read_explorer_buttons, watch_explorer_buttons};
use crate::rt::{self, TimerId};
use crate::services::poller::{dock_covered, on_dock_covered_change};
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ButtonState {
    /// Count from the overlay description ("1 Unread Notification" → "1"), "" for a plain dot, None without a badge.
    pub badge: Option<String>,
    /// 0..1 while the app reports progress.
    pub progress: Option<f64>,
}

const GAP: u64 = 1000;
const SETTLE: u64 = 250;

#[derive(Default)]
struct State {
    users: usize,
    timer: Option<TimerId>,
    retry: Option<TimerId>,
    last_read: Option<Instant>,
    /// A change came while the dock could not be seen; read when it can again.
    waiting: bool,
    /// A read is on a worker; `again` reads once more after it (a change came meanwhile).
    reading: bool,
    again: bool,
    /// Bumped by every watch and release, so a late subscription of an old one is dropped.
    generation: u64,
    offs: Vec<Unsub>,
}

/// The UIA subscription, in a static that never drops at exit: removing the handlers then (when
/// the UI thread's thread-locals drop, after UIA's own threads are gone) would wait forever.
static WATCH: Mutex<Option<ExplorerWatch>> = Mutex::new(None);

fn take_watch() -> Option<ExplorerWatch> {
    WATCH.lock().unwrap_or_else(|e| e.into_inner()).take()
}

thread_local! {
    /// Only the buttons Explorer shows something on (overlay or progress).
    pub static EXPLORER_BUTTONS: Store<Vec<ExplorerButton>> = Store::default();
    static S: RefCell<State> = RefCell::new(State::default());
}

fn debug() -> bool {
    std::env::var_os("TRAY_DEBUG").is_some()
}

/// Unsubscribes on a worker: removing UIA handlers blocks, and wants the multithreaded apartment.
fn drop_watch(watch: Option<ExplorerWatch>) {
    if let Some(w) = watch {
        rt::spawn_detached(move || drop(w));
    }
}

/// One button's HelpText changed (the event carries the button and its new text): no search needed.
fn help_changed(button: ExplorerButton) {
    if S.with(|s| s.borrow().users) == 0 {
        return;
    }
    let shown = !button.help.trim().is_empty();
    EXPLORER_BUTTONS.with(|store| {
        let index = store.get().iter().position(|b| b.app_id == button.app_id);
        match index {
            Some(i) if shown && store.get()[i].help == button.help => return,
            None if !shown => return,
            _ => {}
        }
        if debug() {
            crate::log::write(format_args!("[explorer-buttons] help {button:?}"));
        }
        store.update(|list| match index {
            Some(i) if shown => list[i] = button,
            Some(i) => {
                list.remove(i);
            }
            None => list.push(button),
        });
    });
}

/// Explorer changed a button: read once the burst settles.
fn changed() {
    let delay = S.with(|s| {
        let s = s.borrow();
        if s.users == 0 || s.waiting || s.timer.is_some() {
            return None;
        }
        let since = s.last_read.map_or(u64::MAX, |t| t.elapsed().as_millis() as u64);
        Some(SETTLE.max(GAP.saturating_sub(since)))
    });
    if let Some(ms) = delay {
        let timer = rt::set_timeout(ms, read);
        S.with(|s| s.borrow_mut().timer = Some(timer));
    }
}

fn read() {
    let go = S.with(|s| {
        let mut s = s.borrow_mut();
        s.timer = None;
        if dock_covered() {
            s.waiting = true;
            return false;
        }
        if s.reading {
            s.again = true;
            return false;
        }
        s.reading = true;
        s.last_read = Some(Instant::now());
        true
    });
    if !go {
        return;
    }
    rt::spawn(read_explorer_buttons, |buttons| {
        let (users, again) = S.with(|s| {
            let mut s = s.borrow_mut();
            s.reading = false;
            (s.users, std::mem::take(&mut s.again))
        });
        if users == 0 {
            return;
        }
        if let Some(buttons) = buttons {
            let count = buttons.len();
            let list: Vec<ExplorerButton> = buttons.into_iter().filter(|b| !b.help.trim().is_empty()).collect();
            EXPLORER_BUTTONS.with(|store| {
                if *store.get() != list {
                    if debug() {
                        crate::log::write(format_args!("[explorer-buttons] {count} {list:?}"));
                    }
                    store.set(list);
                }
            });
        }
        if again {
            changed();
        }
    });
}

/// Subscribes to Explorer's taskbar (again after Explorer restarts) and reads it once.
fn watch(tries: u32) {
    let generation = S.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(t) = s.retry.take() {
            rt::clear(t);
        }
        s.generation += 1;
        s.generation
    });
    let old = take_watch();
    rt::spawn(
        move || {
            drop(old);
            watch_explorer_buttons(changed, help_changed)
        },
        move |subscribed| {
            let current = S.with(|s| {
                let s = s.borrow();
                s.users > 0 && s.generation == generation
            });
            if !current {
                drop_watch(subscribed);
                return;
            }
            // A restarted Explorer announces TaskbarCreated before its XAML taskbar is up.
            let retry = (subscribed.is_none() && tries < 5).then(|| {
                rt::set_timeout(2000, move || {
                    if S.with(|s| s.borrow().users) > 0 {
                        watch(tries + 1);
                    }
                })
            });
            S.with(|s| s.borrow_mut().retry = retry);
            if let Some(w) = subscribed {
                drop_watch(WATCH.lock().unwrap_or_else(|e| e.into_inner()).replace(w));
            }
        },
    );
    S.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(t) = s.timer.take() {
            rt::clear(t);
        }
        s.waiting = false;
    });
    read();
}

/// Starts reading Explorer's buttons; returns the release function.
pub fn acquire_explorer_buttons() -> Unsub {
    let first = S.with(|s| {
        let mut s = s.borrow_mut();
        s.users += 1;
        s.users == 1
    });
    if first {
        let shell = on_shell_event(|e| {
            if matches!(e, ShellEvent::ExplorerRestarted) {
                watch(0);
            }
        });
        let cover = on_dock_covered_change(|| {
            let read_now = S.with(|s| {
                let mut s = s.borrow_mut();
                if dock_covered() || !s.waiting || s.users == 0 {
                    return false;
                }
                s.waiting = false;
                if let Some(t) = s.timer.take() {
                    rt::clear(t);
                }
                true
            });
            if read_now {
                read();
            }
        });
        S.with(|s| s.borrow_mut().offs = vec![shell, cover]);
        watch(0);
    }
    let mut released = false;
    Box::new(move || {
        if std::mem::replace(&mut released, true) {
            return;
        }
        let rest = S.with(|s| {
            let mut s = s.borrow_mut();
            s.users -= 1;
            if s.users > 0 {
                return None;
            }
            for t in [s.timer.take(), s.retry.take()].into_iter().flatten() {
                rt::clear(t);
            }
            s.generation += 1;
            Some(std::mem::take(&mut s.offs))
        });
        if let Some(offs) = rest {
            for off in offs {
                off();
            }
            drop_watch(take_watch());
        }
    })
}

const UNITS: [&str; 5] = ["%", "porcent", "percent", "prozent", "procent"];

/// The progress phrase in a HelpText, as the original's regular expression
/// `[^\d,;.]*?(\d+(?:[.,]\d+)?)\s*(?:%|porcent\w*|percent\w*|pour\s*cent\w*|prozent\w*)[^,;]*` (case
/// insensitive) finds it, plus the Polish "procent": the char range it spans and the number.
/// "Operação 29.999695 porcentagem concluída", "Operation 30 percent complete", "30%".
fn find_progress(chars: &[char]) -> Option<(usize, usize, f64)> {
    let is_digit = |i: usize| chars.get(i).is_some_and(|c| c.is_ascii_digit());
    let starts_with = |at: usize, word: &str| {
        let mut i = at;
        for w in word.chars() {
            if chars.get(i).is_none_or(|c| !c.eq_ignore_ascii_case(&w)) {
                return None;
            }
            i += 1;
        }
        Some(i)
    };
    for d in 0..chars.len() {
        if !is_digit(d) {
            continue;
        }
        let mut i = d;
        while is_digit(i) {
            i += 1;
        }
        if matches!(chars.get(i), Some('.' | ',')) && is_digit(i + 1) {
            i += 1;
            while is_digit(i) {
                i += 1;
            }
        }
        let number: String = chars[d..i].iter().map(|&c| if c == ',' { '.' } else { c }).collect();
        while chars.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        let unit = UNITS.iter().find_map(|u| starts_with(i, u)).or_else(|| {
            let mut j = starts_with(i, "pour")?;
            while chars.get(j).is_some_and(|c| c.is_whitespace()) {
                j += 1;
            }
            starts_with(j, "cent")
        });
        if unit.is_none() {
            continue;
        }
        // The lazy prefix: back over anything but digits and , ; . before the number.
        let start = chars[..d]
            .iter()
            .rposition(|c| c.is_ascii_digit() || matches!(c, ',' | ';' | '.'))
            .map_or(0, |p| p + 1);
        let end = chars[i..]
            .iter()
            .position(|c| matches!(c, ',' | ';'))
            .map_or(chars.len(), |p| i + p);
        return Some((start, end, number.parse().unwrap_or(0.0)));
    }
    None
}

fn parse(help: &str) -> ButtonState {
    let chars: Vec<char> = help.chars().collect();
    let mut state = ButtonState::default();
    let mut rest = help.to_string();
    if let Some((start, end, value)) = find_progress(&chars) {
        state.progress = Some((value / 100.0).clamp(0.0, 1.0));
        rest = chars[..start].iter().chain(&chars[end..]).collect();
    }
    let rest = rest.trim_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '.'));
    if !rest.is_empty() {
        let digits: String = rest
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let n = if digits.is_empty() {
            None
        } else {
            Some(digits.parse::<u64>().unwrap_or(u64::MAX))
        };
        // "0 Unread Notifications": the app keeps a description at zero, Windows shows no count then.
        state.badge = match n {
            Some(0) => None,
            Some(n) if n > 99 => Some("99+".into()),
            Some(n) => Some(n.to_string()),
            None => Some(String::new()),
        };
    }
    state
}

/// Does Explorer's button `b` belong to the app at `exe` (a path, or shell:AppsFolder\<AUMID>)?
/// The button carries the app's AppUserModelID; the shell resolves it to its program.
fn matches_button(exe: &str, b: &ExplorerButton) -> bool {
    let path = exe.to_lowercase();
    if let Some(id) = path.strip_prefix("shell:appsfolder\\") {
        return b.app_id.to_lowercase() == id;
    }
    let program = program_of_app_id(&b.app_id);
    if program == path {
        return true;
    }
    // File Explorer's ID resolves to its shell folder, not to explorer.exe.
    if b.app_id.eq_ignore_ascii_case("microsoft.windows.explorer") {
        return path.ends_with("\\windows\\explorer.exe");
    }
    // Squirrel-installed apps (GitHub Desktop, Discord): the Start entry starts a launcher of the
    // same name one folder up, which runs the versioned copy ("…\app-3.6.11\GitHubDesktop.exe").
    match program.rfind('\\') {
        Some(slash) if slash > 0 => path.starts_with(&program[..=slash]) && path.ends_with(&program[slash..]),
        _ => false,
    }
}

/// What Explorer shows on the app's button, or None when it shows nothing. Reads the store, so a
/// badge or bar drawn from it follows changes.
pub fn explorer_state_for(exe: &str) -> Option<ButtonState> {
    EXPLORER_BUTTONS.with(|s| s.get().iter().find(|b| matches_button(exe, b)).map(|b| parse(&b.help)))
}

/// How long the start order may hold the UI thread: a read takes 15–20 ms, but a busy Explorer can
/// keep UIA waiting for seconds, and then the apps keep the window order.
const RANK_WAIT: std::time::Duration = std::time::Duration::from_millis(400);

/// The order of Explorer's own taskbar buttons (pinned and running, as the user arranged them), as
/// a rank for an app at `exe`: the dock places the apps open at start the same way. usize::MAX for
/// an app without a button; None when Explorer's buttons cannot be read. One UIA read, made on a
/// worker (UIA on the UI thread can wait on the dock's own windows) that the UI thread waits for.
pub fn explorer_button_rank() -> Option<impl Fn(&str) -> usize> {
    let (tx, rx) = std::sync::mpsc::channel();
    rt::spawn_detached(move || {
        let _ = tx.send(read_explorer_buttons());
    });
    let buttons = rx.recv_timeout(RANK_WAIT).ok().flatten().filter(|b| !b.is_empty())?;
    Some(move |exe: &str| {
        buttons
            .iter()
            .position(|b| matches_button(exe, b))
            .unwrap_or(usize::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(badge: Option<&str>, progress: Option<f64>) -> ButtonState {
        ButtonState {
            badge: badge.map(str::to_string),
            progress,
        }
    }

    #[test]
    fn parses_help_texts() {
        assert_eq!(parse("1 Unread Notification"), state(Some("1"), None));
        assert_eq!(parse("0 Unread Notifications"), state(None, None));
        assert_eq!(parse("250 new messages"), state(Some("99+"), None));
        assert_eq!(parse("New activity"), state(Some(""), None));
        assert_eq!(parse("Operation 30 percent complete"), state(None, Some(0.3)));
        assert_eq!(parse("30%"), state(None, Some(0.3)));
        let p = parse("Operação 29.999695 porcentagem concluída").progress.unwrap();
        assert!((p - 0.29999695).abs() < 1e-12);
        assert_eq!(parse("Opération 45,5 pour cent terminée"), state(None, Some(0.455)));
        assert_eq!(parse("Postęp: 70 procent"), state(None, Some(0.7)));
        assert_eq!(parse("3 Unread, 40 percent complete"), state(Some("3"), Some(0.4)));
        assert_eq!(parse("120%"), state(None, Some(1.0)));
    }

    #[test]
    fn matches_packaged_and_explorer_buttons() {
        let b = |id: &str| ExplorerButton {
            app_id: id.into(),
            name: String::new(),
            help: String::new(),
        };
        assert!(matches_button(
            "shell:AppsFolder\\5319275A.WhatsAppDesktop_cv1t1ezwj8rmp!App",
            &b("5319275A.WhatsAppDesktop_cv1t1ezwj8rmp!App")
        ));
        assert!(matches_button(
            "C:\\Windows\\explorer.exe",
            &b("Microsoft.Windows.Explorer")
        ));
        assert!(matches_button("C:\\Tools\\app.exe", &b("C:\\Tools\\app.exe")));
    }
}
