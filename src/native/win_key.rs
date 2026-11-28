//! The Win key pressed and released on its own opens the dock's Start menu instead of Windows'
//! one. A low-level keyboard hook, on a thread of its own so a busy UI thread never delays typing
//! anywhere, watches for that tap. It holds back the key's release and replays it behind an
//! unassigned key, so the shell sees Win used in a shortcut and leaves its Start menu closed (as
//! AutoHotkey's menu mask key does). Win with any other key (Win+E, Win+Shift+S, …) passes as is.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
    SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WM_KEYUP, WM_SYSKEYUP,
};

/// Whether a lone Win tap is taken (the dock's Start menu is in use).
static ENABLED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
/// Runs on the UI thread after each taken tap.
static ON_TAP: OnceLock<fn()> = OnceLock::new();

/// Unassigned (0xE8): sent between the Win key's press and release, it means nothing to any app
/// but tells the shell the press was a shortcut.
const MASK: u16 = 0xE8;
/// Marks the keys this module sends (they are injected, and the hook lets injected keys be).
const MARK: usize = 0x5742_574B;

/// Takes lone Win taps while `on` (starting the hook the first time), calling `on_tap` on the
/// UI thread for each; while off, every key passes untouched.
pub fn follow(on: bool, on_tap: fn()) {
    let _ = ON_TAP.set(on_tap);
    ENABLED.store(on, Ordering::Relaxed);
    if on && !STARTED.swap(true, Ordering::Relaxed) {
        let spawned = std::thread::Builder::new().name("win-key".into()).spawn(run);
        if spawned.is_err() {
            STARTED.store(false, Ordering::Relaxed);
            elog!("[win-key] could not start the keyboard hook thread");
        }
    }
}

/// The hook's thread: installs it and pumps the messages its calls arrive by.
fn run() {
    unsafe {
        let module = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        if SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), module, 0).is_err() {
            STARTED.store(false, Ordering::Relaxed);
            elog!("[win-key] SetWindowsHookExW failed");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

thread_local! {
    static TAP: Cell<Tap> = const { Cell::new(Tap { win: 0, spoiled: false }) };
}

/// The Win key being held, if any, and whether anything else happened meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tap {
    /// VK_LWIN or VK_RWIN while it is down; 0 otherwise.
    win: u32,
    /// Another key went down or up while it was held (or a modifier was held when it went down):
    /// a shortcut, which Windows handles.
    spoiled: bool,
}

fn is_win(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

/// One key event through the tap tracker; true when it ends a lone tap (the Win key's release).
/// Injected Win keys (the Windows-menu mode's own taps, ours) never count.
fn step(t: &mut Tap, vk: u32, up: bool, injected: bool, modifiers: impl FnOnce() -> bool) -> bool {
    if !is_win(vk) {
        if t.win != 0 {
            t.spoiled = true;
        }
        return false;
    }
    if injected {
        return false;
    }
    if !up {
        if t.win == 0 {
            *t = Tap {
                win: vk,
                spoiled: modifiers(),
            };
        } else if t.win != vk {
            t.spoiled = true;
        }
        return false;
    }
    if t.win != vk {
        if t.win != 0 {
            t.spoiled = true;
        }
        return false;
    }
    let tap = !t.spoiled;
    *t = Tap::default();
    tap
}

fn modifiers_held() -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU]
        .iter()
        .any(|k| unsafe { GetAsyncKeyState(i32::from(k.0)) } < 0)
}

fn key(vk: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MARK,
            },
        },
    }
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lp.0 != 0 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
        let tapped = TAP.with(|cell| {
            let mut t = cell.get();
            let tapped = step(&mut t, k.vkCode, up, injected, modifiers_held);
            cell.set(t);
            tapped
        });
        if tapped && ENABLED.load(Ordering::Relaxed) {
            // The release is held back and replayed behind the mask key. Only when all of it is
            // queued: a release that never arrives would leave Win held down for every key after.
            let inputs = [
                key(MASK, KEYBD_EVENT_FLAGS(0)),
                key(MASK, KEYEVENTF_KEYUP),
                key(k.vkCode as u16, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY),
            ];
            let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
            if sent as usize == inputs.len() {
                if let Some(&f) = ON_TAP.get() {
                    crate::rt::post(f);
                }
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(HHOOK::default(), code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LWIN: u32 = 0x5B;
    const RWIN: u32 = 0x5C;
    const E: u32 = 0x45;
    const SHIFT: u32 = 0x10;

    /// Runs (vk, up) events with nothing injected; the taps they end.
    fn taps(events: &[(u32, bool)], modifiers: bool) -> usize {
        let mut t = Tap::default();
        events
            .iter()
            .filter(|&&(vk, up)| step(&mut t, vk, up, false, || modifiers))
            .count()
    }

    #[test]
    fn lone_taps_only() {
        assert_eq!(taps(&[(LWIN, false), (LWIN, true)], false), 1);
        assert_eq!(taps(&[(RWIN, false), (RWIN, true)], false), 1);
        // Held down: the key repeats before its release.
        assert_eq!(
            taps(&[(LWIN, false), (LWIN, false), (LWIN, false), (LWIN, true)], false),
            1
        );
        // Win+E and Win+Shift+S are shortcuts.
        assert_eq!(taps(&[(LWIN, false), (E, false), (E, true), (LWIN, true)], false), 0);
        assert_eq!(
            taps(&[(LWIN, false), (SHIFT, false), (SHIFT, true), (LWIN, true)], false),
            0
        );
        // Shift held before Win went down.
        assert_eq!(taps(&[(LWIN, false), (LWIN, true)], true), 0);
        // Both Win keys at once.
        assert_eq!(
            taps(&[(LWIN, false), (RWIN, false), (RWIN, true), (LWIN, true)], false),
            0
        );
        // A shortcut does not spoil the next tap.
        assert_eq!(
            taps(
                &[
                    (LWIN, false),
                    (E, false),
                    (LWIN, true),
                    (E, true),
                    (LWIN, false),
                    (LWIN, true)
                ],
                false
            ),
            1
        );
    }

    #[test]
    fn injected_win_keys_never_tap() {
        let mut t = Tap::default();
        assert!(!step(&mut t, LWIN, false, true, || false));
        assert!(!step(&mut t, LWIN, true, true, || false));
        // An injected key while the real Win is held still makes it a shortcut.
        assert!(!step(&mut t, LWIN, false, false, || false));
        assert!(!step(&mut t, E, false, true, || false));
        assert!(!step(&mut t, LWIN, true, false, || false));
    }
}
