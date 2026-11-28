//! Port of `src/native/launcher-idle.ts`: how long the user has been away, from GetLastInputInfo
//! against GetTickCount, as Windows' own idle timers measure it.

use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

/// Milliseconds since the last keyboard or mouse input in this session; 0 when Windows cannot tell.
pub fn idle_ms() -> f64 {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return 0.0;
    }
    let now = unsafe { GetTickCount() };
    // Both wrap every 49.7 days; the unsigned difference stays right across the wrap.
    now.wrapping_sub(info.dwTime) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_is_a_plain_duration() {
        let idle = idle_ms();
        assert!((0.0..=u32::MAX as f64).contains(&idle));
    }
}
