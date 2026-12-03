//! Port of `src/menu/`: the dock's menus. The menu window is in dock_menu.rs; this holds the
//! menu types the widgets and the dock build menus from, and the glyphs.

pub mod chart_panel;
pub mod dock_menu;
pub mod drag_ghost;
pub mod hover_tip;
pub mod media_flyout;
pub mod stack_flyout;
pub mod start_menu;
pub mod system_flyout;
pub mod todo_flyout;
pub mod widget_peek;
pub mod window_preview;

use std::rc::Rc;

use crate::ui::image::Pixels;
use crate::ui::{El, label};

#[allow(unused_imports)] // The tray, hover tips and peeks still to port use the rest.
pub use dock_menu::{
    activate_dock_menu, close_dock_menu, grid_cell_rect, grid_icon_size, hold_dock_menu, init_dock_menu, menu_open,
    point_on_dock_menu, show_dock_menu, show_dock_menu_with, toggle_dock_menu, update_dock_menu,
};
pub use hover_tip::{hide_tip, hover_tip, init_hover_tip};
pub use window_preview::{click_app, hide_preview, hover_app, init_window_preview, preview_open};

/// Brings a popup to the front with the keyboard. Over a full-screen app (a game) the foreground
/// may stay with the app (the popup opened without a press on the dock that took it first): the
/// popup then takes it as the Start menu does, or the app would stay in front of it.
pub fn activate_popup(win: &crate::ui::window::Window) {
    win.activate();
    if !win.is_focused() && crate::native::dock_window::over_fullscreen(win.hwnd()) {
        crate::native::win32::take_foreground(win.hwnd());
    }
}

/// A menu, preview, flyout, peek, chart, the to-do panel or the Start menu of the dock is open.
pub fn popup_open() -> bool {
    menu_open()
        || preview_open()
        || media_flyout::media_flyout_open()
        || widget_peek::peek_open()
        || system_flyout::system_flyout_open()
        || start_menu::start_menu_open()
        || chart_panel::chart_panel_open()
        || todo_flyout::todo_flyout_open()
        || stack_flyout::stack_flyout_open()
}

/// A small button at a row's end (the jump list's pin), run instead of the row's action.
#[derive(Clone)]
pub struct Trailing {
    /// A Fluent glyph.
    pub icon: String,
    pub label: String,
    pub on_select: Rc<dyn Fn()>,
}

/// Grid menus only: the item can be dragged out of the menu (the hidden-icons flyout's icons onto
/// the taskbar): the drag's start, its moves and its end (cancelled or not).
#[derive(Clone)]
pub struct MenuDrag {
    pub start: Option<Rc<dyn Fn()>>,
    pub moved: Option<Rc<dyn Fn()>>,
    pub end: Rc<dyn Fn(bool)>,
}

/// One entry of the dock's menus (the original's `DockMenuItem`).
#[derive(Clone)]
pub struct MenuItem {
    pub label: String,
    /// A name ("check", "x", "settings", "chevron-left") or a Fluent glyph ("\u{E713}").
    pub icon: Option<String>,
    /// A picture in place of the icon (an app's icon).
    pub image: Option<Rc<Pixels>>,
    pub danger: bool,
    pub on_select: Rc<dyn Fn()>,
    /// Right-click on the row.
    pub on_context_menu: Option<Rc<dyn Fn()>>,
    /// Grid menus only: a second click on the same item within a moment.
    pub on_double_select: Option<Rc<dyn Fn()>>,
    /// Grid menus only: the pointer entered (true) or left (false) the item.
    pub on_hover: Option<Rc<dyn Fn(bool)>>,
    pub trailing: Option<Trailing>,
    pub drag: Option<MenuDrag>,
}

impl MenuItem {
    pub fn new(label: &str, on_select: impl Fn() + 'static) -> MenuItem {
        MenuItem {
            label: label.to_string(),
            icon: None,
            image: None,
            danger: false,
            on_select: Rc::new(on_select),
            on_context_menu: None,
            on_double_select: None,
            on_hover: None,
            trailing: None,
            drag: None,
        }
    }
    pub fn icon(mut self, icon: &str) -> MenuItem {
        self.icon = Some(icon.to_string());
        self
    }
    pub fn icon_if(mut self, on: bool, icon: &str) -> MenuItem {
        if on {
            self.icon = Some(icon.to_string());
        }
        self
    }
    pub fn image(mut self, image: Option<Rc<Pixels>>) -> MenuItem {
        self.image = image;
        self
    }
    pub fn danger(mut self) -> MenuItem {
        self.danger = true;
        self
    }
    pub fn on_context_menu(mut self, f: impl Fn() + 'static) -> MenuItem {
        self.on_context_menu = Some(Rc::new(f));
        self
    }
    pub fn on_double_select(mut self, f: impl Fn() + 'static) -> MenuItem {
        self.on_double_select = Some(Rc::new(f));
        self
    }
    pub fn on_hover(mut self, f: impl Fn(bool) + 'static) -> MenuItem {
        self.on_hover = Some(Rc::new(f));
        self
    }
    pub fn drag(mut self, drag: Option<MenuDrag>) -> MenuItem {
        self.drag = drag;
        self
    }
    pub fn trailing(mut self, icon: &str, label: &str, f: impl Fn() + 'static) -> MenuItem {
        self.trailing = Some(Trailing {
            icon: icon.to_string(),
            label: label.to_string(),
            on_select: Rc::new(f),
        });
        self
    }
}

pub use widget_peek::{hide_peek, init_widget_peek};

/// A menu (the original's `DockMenuSpec`).
#[derive(Clone, Default)]
pub struct Menu {
    pub title: String,
    pub subtitle: String,
    /// The app's icon beside the title.
    pub image: Option<Rc<Pixels>>,
    pub sections: Vec<Vec<MenuItem>>,
    /// A heading per section (same index as sections), like the jump list's "Fixado" / "Tarefas".
    pub section_titles: Vec<Option<String>>,
    /// Icons only, five per row, no header, like the Windows hidden-icons flyout. Clicks do not
    /// close it; it closes when something else comes to the front, a press lands outside or Esc.
    pub grid: bool,
    /// Grid menus only: small 16 px icons in 32 px cells, as compact as Windows' hidden-icons
    /// flyout (the tray's). Off: 20 px icons in 40 px cells.
    pub small_icons: bool,
    /// Names a live menu, so its owner can refresh it while open (update_dock_menu).
    pub id: Option<String>,
}

/// Fluent glyphs the menus use (Segoe Fluent Icons code points).
pub mod glyph {
    /// Settings sliders, as a menu entry.
    pub const SETTINGS: &str = "\u{E9E9}";
    pub const GRID: &str = "\u{E80A}";
    pub const BAR: &str = "\u{E7F4}";
    pub const EYE: &str = "\u{E7B3}";
    pub const ACTIVITY: &str = "\u{E9D9}";
    pub const PIN: &str = "\u{E718}";
    pub const UNPIN: &str = "\u{E77A}";
    pub const WINDOW: &str = "\u{E737}";
    /// A dock profile in the bar's menu (Contact).
    pub const PERSON: &str = "\u{E77B}";
    /// Focus mode (the Focus assist moon).
    pub const FOCUS: &str = "\u{E708}";
    /// "Zakończ zadanie": the circle with a slash the taskbar menu shows (Blocked).
    pub const END_TASK: &str = "\u{E733}";
}

pub const FLUENT_FONT: &str = "Segoe Fluent Icons, Segoe MDL2 Assets";

/// `<FluentGlyph code size color>`: one glyph of the system icon font.
pub fn fluent_glyph(code: u32, size: f32, color: &str) -> El {
    let ch = char::from_u32(code).unwrap_or(' ').to_string();
    label(ch, size, color).s(|s| s.font(FLUENT_FONT).line_height(1.0))
}
