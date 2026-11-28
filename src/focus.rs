//! Focus mode, as opentaskbar's: one switch that leaves the dock to apps and the time. The other
//! widgets step aside (unmounted, so their polling stops), the apps' badges and the dock's
//! animations go quiet; the saved settings stay as they are, so turning it off brings all back.

use crate::config::{self, WidgetInstance};
use crate::widgets::Category;

/// Kinds that stay in focus mode besides the app widgets and the clocks: Start, the tray, the
/// desktop corner and the timers someone focusing may be running.
const KEEP: &[&str] = &[
    "start",
    "tray",
    "tray-status",
    "tray-language",
    "actions-show-desktop",
    "productivity-pomodoro",
    "productivity-timer",
    "productivity-stopwatch",
];

pub fn on() -> bool {
    config::get(|c| c.focus_mode)
}

/// The widget steps aside while focus mode is on.
pub fn hides(w: &WidgetInstance) -> bool {
    if !on() || KEEP.contains(&w.kind.as_str()) {
        return false;
    }
    match crate::widgets::get_widget(&w.kind).map(|d| d.category) {
        Some(Category::Apps) => false,
        Some(Category::Clock) => w.kind.starts_with("weather-"),
        _ => true,
    }
}

pub fn set(enabled: bool) {
    config::update(|c| c.focus_mode = enabled);
    config::save_config();
    crate::ui::anim::set_still(enabled);
    let keep: Vec<String> = config::get(|c| c.widgets.iter().filter(|w| !hides(w)).map(|w| w.id.clone()).collect());
    crate::widgets::host::prune_widgets(&keep);
}

pub fn toggle() {
    set(!on());
}

/// At startup: the engine's animations follow the saved state.
pub fn init() {
    crate::ui::anim::set_still(on());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_apps_and_time() {
        crate::widgets::builtin::register_all();
        config::update(|c| c.focus_mode = true);
        let w = |kind: &str| WidgetInstance::new("x", kind);
        assert!(!hides(&w("apps")));
        assert!(!hides(&w("start")));
        assert!(!hides(&w("clocks-clock")));
        assert!(!hides(&w("productivity-pomodoro")));
        assert!(hides(&w("now-playing")));
        assert!(hides(&w("revenue")));
        assert!(hides(&w("weather-media-weather")));
        config::update(|c| c.focus_mode = false);
        assert!(!hides(&w("revenue")));
    }
}
