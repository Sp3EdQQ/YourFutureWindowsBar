//! Port of `src/widgets/builtin/`: the widgets that come with the dock. A type no definition
//! registers shows as "? type", as the original shows an unknown one.

pub mod actions;
pub mod ai;
pub mod app_groups;
pub mod apps;
pub mod clock_weather;
pub mod clocks;
pub mod finance;
pub mod hardware;
pub mod launcher;
pub mod now_playing;
pub mod online;
pub mod productivity;
pub mod providers2;
pub mod quick_settings;
pub mod revenue;
pub mod shell_buttons;
pub mod stacks;
pub mod start;
pub mod system;
pub mod tray;
pub mod tray_status;
pub mod weather_media;

use super::register_widget;

/// Registers every built-in widget (the original's `widgets/builtin/index.ts`), in its order: the
/// gallery lists them that way.
pub fn register_all() {
    for def in [
        clock_weather::definition(),
        start::definition(),
        apps::definition(),
        stacks::definition(),
        system::definition(),
        now_playing::definition(),
        revenue::definition(),
        tray::definition(),
        tray_status::language_definition(),
        tray_status::status_definition(),
        tray_status::clock_definition(),
    ]
    .into_iter()
    .chain(clocks::definitions())
    .chain(weather_media::definitions())
    .chain(productivity::definitions())
    .chain(hardware::definitions())
    .chain(actions::definitions())
    .chain(shell_buttons::definitions())
    .chain(launcher::definitions())
    .chain(finance::definitions())
    .chain(online::definitions())
    .chain(ai::definitions())
    .chain(providers2::definitions())
    .chain(quick_settings::definitions())
    {
        register_widget(def);
    }
}
