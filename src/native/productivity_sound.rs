//! Port of `src/native/productivity-sound.ts`: MessageBeep plays the sound the user picked in
//! Windows' sound scheme (Asterisk / Exclamation).

use std::cell::Cell;

use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONASTERISK, MB_ICONEXCLAMATION};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Asterisk,
    Exclamation,
}

thread_local! {
    /// Set once MessageBeep failed: it is not tried again.
    static BROKEN: Cell<bool> = const { Cell::new(false) };
}

pub fn system_sound(kind: Sound) {
    if BROKEN.with(Cell::get) {
        return;
    }
    let style = match kind {
        Sound::Asterisk => MB_ICONASTERISK,
        Sound::Exclamation => MB_ICONEXCLAMATION,
    };
    if let Err(e) = unsafe { MessageBeep(style) } {
        elog!("[productivity] MessageBeep {e}");
        BROKEN.with(|b| b.set(true));
    }
}
