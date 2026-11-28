//! Port of `src/gallery/Settings.tsx`: the taskbar's own settings page, grouped like Windows
//! Settings, and the rows and controls the widget settings dialog shares with it.

use std::rc::Rc;

use crate::config::{
    self, AutoHide, DockAlign, DockConfig, DockEdgeChoice, DockMode, DockSize, HoverEffect, Material, MultiWindowClick,
    ThemeMode, UiFont,
};
use crate::services::taskbar_prefs::{self, Align as TAlign, Edge};
use crate::theme::{BAR_HEIGHT_MAX, BAR_HEIGHT_MIN, dock_background, ui};
use crate::ui::controls::{slider, switch};
use crate::ui::{
    Align, El, Fit, Justify, Sides, StateStyle, TextAlign, Transform, column, image, label, pressable, row, view,
};
use crate::widgets::magnify::{Metrics, Row as MRow, RowId, magnify_row, magnify_styles};
use crate::widgets::ui::{GLOW_COLORS, HOVER_EFFECTS, icon_hover};

/// Sets one setting and saves.
fn set(f: impl FnOnce(&mut DockConfig)) {
    config::update(f);
    config::save_config();
}

thread_local! {
    /// The settings search, normalised (`fold`); empty shows everything.
    static SEARCH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Set while the settings page builds: only its rows are searched (the widget dialog shares
    /// `setting`).
    static SEARCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The section being built matched the search by its title: all its rows show.
    static SECTION_MATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Lower case without Polish diacritics, so "zrodlo" finds "Źródło".
fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| match c {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            c => c,
        })
        .collect()
}

/// The search hides this text's row: the page is searching, its section's title did not match,
/// and neither do the texts.
fn filtered_out(texts: &[&str]) -> bool {
    if !SEARCHING.with(|s| s.get()) || SECTION_MATCH.with(|m| m.get()) {
        return false;
    }
    let query = SEARCH.with(|s| s.borrow().clone());
    !query.is_empty() && !texts.iter().any(|t| fold(t).contains(&query))
}

/// Starts a section's rows: with the search matching its title, they all show.
fn begin_section(title: &str) {
    let query = SEARCH.with(|s| s.borrow().clone());
    SECTION_MATCH.with(|m| m.set(!query.is_empty() && fold(title).contains(&query)));
}

fn section(title: &str, description: Option<&str>, rows: impl FnOnce() -> Vec<Option<El>>) -> Option<El> {
    begin_section(title);
    let rows: Vec<El> = rows().into_iter().flatten().collect();
    SECTION_MATCH.with(|m| m.set(false));
    if rows.is_empty() {
        return None;
    }
    Some(
        column()
            .s(|s| s.gap(8))
            .child(
                column()
                    .s(|s| s.gap(2).padding(Sides::all(0.0).left(4.0)))
                    .child(label(title, 14, ui::TEXT).s(|s| s.weight(700)))
                    .child(description.map(|d| label(d, 11, ui::MUTED))),
            )
            .child(
                column()
                    .s(|s| {
                        s.radius(12)
                            .bg("rgba(var(--ink),0.04)")
                            .border_width(1)
                            .border_color("rgba(var(--ink),0.06)")
                            .clip()
                    })
                    .children(rows),
            ),
    )
}

/// One setting, name and explanation on the left and its control on the right; `when` false
/// leaves it out (it does not apply to the current choices).
pub fn setting(label_text: &str, description: Option<&str>, when: bool, control: El) -> Option<El> {
    if !when || filtered_out(&[label_text, description.unwrap_or_default()]) {
        return None;
    }
    Some(
        row()
            .s(|s| {
                s.align(Align::Center)
                    .gap(16)
                    .min_h(56)
                    .shrink(0)
                    .padding(Sides::from((10.0, 16.0)))
                    .border_width(Sides::all(0.0).top(1.0))
                    .border_color("rgba(var(--ink),0.05)")
            })
            .child(
                column()
                    .s(|s| s.flex(1).gap(2).min_w(0))
                    .child(label(label_text, 13, ui::TEXT).s(|s| s.weight(500)))
                    .child(description.filter(|d| !d.is_empty()).map(|d| label(d, 11, ui::MUTED))),
            )
            .child(view().s(|s| s.shrink(0).align(Align::End)).child(control)),
    )
}

/// Segmented buttons, one per option, the chosen one lit.
pub fn choice<T: PartialEq + Clone + 'static>(
    value: &T,
    options: &[(T, String)],
    on_change: impl Fn(T) + 'static,
) -> El {
    let on_change = Rc::new(on_change);
    row()
        .s(|s| s.gap(3).padding(3).radius(9).bg("rgba(var(--ink),0.06)"))
        .children(options.iter().enumerate().map(|(i, (v, text))| {
            let on = v == value;
            let pick = v.clone();
            let f = on_change.clone();
            pressable()
                .key(format!("o{i}"))
                .on_click(move || f(pick.clone()))
                .s(|s| {
                    s.h(28)
                        .padding(Sides::x(10.0))
                        .radius(7)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .cursor(crate::ui::Cursor::Pointer)
                        .bg(if on { "rgba(var(--ink),0.14)" } else { "rgba(0,0,0,0)" })
                        .hover(StateStyle::new().bg(if on {
                            "rgba(var(--ink),0.14)"
                        } else {
                            "rgba(var(--ink),0.07)"
                        }))
                })
                .child(label(text.clone(), 12, if on { ui::TEXT } else { ui::MUTED }).s(|s| s.weight(600).nowrap()))
        }))
}

fn range(value: f64, min: f64, max: f64, step: f64, unit: &str, on_change: impl Fn(f64) + 'static) -> El {
    let shown = if step < 1.0 {
        crate::services::hardware_perf::pl_number(value, 1)
    } else {
        format!("{}", value.round() as i64)
    };
    row()
        .s(|s| s.align(Align::Center).gap(10).w(260))
        .child(view().s(|s| s.flex(1)).child(slider(value, min, max, step, on_change)))
        .child(label(format!("{shown}{unit}"), 12, ui::MUTED).s(|s| s.tabular().w(52).text_align(TextAlign::End)))
}

/// The Windows toggle switch of a setting.
pub fn toggle(checked: bool, on_change: impl Fn(bool) + 'static) -> El {
    switch(checked, false, on_change)
}

fn toggle_disabled(checked: bool, disabled: bool, on_change: impl Fn(bool) + 'static) -> El {
    switch(checked, disabled, on_change)
}

pub fn button(text: &str, danger: bool, on_click: impl Fn() + 'static) -> El {
    pressable()
        .on_click(on_click)
        .s(|s| {
            s.h(30)
                .padding(Sides::x(12.0))
                .radius(8)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .bg(if danger {
                    "rgba(255,69,58,0.14)"
                } else {
                    "rgba(var(--ink),0.08)"
                })
                .hover(StateStyle::new().bg(if danger {
                    "rgba(255,69,58,0.22)"
                } else {
                    "rgba(var(--ink),0.13)"
                }))
                .active(StateStyle::new().transform(Transform::scale(0.97)))
        })
        .child(label(text, 12, if danger { ui::DANGER } else { ui::TEXT }).s(|s| s.weight(600).nowrap()))
}

thread_local! {
    /// The backup buttons' last outcome, shown under them.
    static BACKUP_STATUS: std::cell::RefCell<Option<(bool, String)>> = const { std::cell::RefCell::new(None) };
}

fn set_backup_status(ok: bool, text: String) {
    BACKUP_STATUS.with(|s| *s.borrow_mut() = Some((ok, text)));
    crate::ui::window::invalidate_all();
}

/// One profile: the dot of the one in use, its name to edit, and its buttons.
fn profile_row(p: &config::Profile, active: bool) -> El {
    let id = p.id.clone();
    let field = crate::ui::controls::input_with(
        &format!("profile-{}", p.id),
        &p.name,
        "Bez nazwy",
        crate::ui::controls::InputOptions {
            max_len: Some(40),
            style: Some(crate::ui::Style::new().w(220)),
            ..Default::default()
        },
        move |name| crate::profiles::rename(&id, name),
    );
    let id = p.id.clone();
    let use_it: El = if active {
        label("W użyciu", 12, ui::MUTED).s(|s| s.weight(600).padding(Sides::x(12.0)))
    } else {
        button("Użyj", false, move || crate::profiles::switch_to(&id))
    };
    let id = p.id.clone();
    row()
        .key(format!("profile-row-{}", p.id))
        .s(|s| {
            s.align(Align::Center)
                .gap(12)
                .min_h(56)
                .padding(Sides::from((10.0, 16.0)))
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.05)")
        })
        .child(view().s(move |s| {
            s.w(8)
                .h(8)
                .radius(4)
                .shrink(0)
                .bg(if active { ui::BLUE } else { "rgba(var(--ink),0.18)" })
        }))
        .child(field)
        .child(view().s(|s| s.flex(1)))
        .child(use_it)
        .child(button("Usuń", true, move || crate::profiles::delete(&id)))
}

fn profiles_section(c: &DockConfig) -> Option<El> {
    section(
        "Profile",
        Some(
            "Zestawy ustawień paska do przełączania tutaj albo z menu paska (prawy przycisk myszy). Zmiany w profilu w użyciu zapisują się przy przełączeniu.",
        ),
        || profile_rows(c),
    )
}

fn profile_rows(c: &DockConfig) -> Vec<Option<El>> {
    let mut rows: Vec<Option<El>> = c
        .profiles
        .iter()
        .filter(|p| !filtered_out(&[&p.name, "profil"]))
        .map(|p| Some(profile_row(p, p.id == c.active_profile)))
        .collect();
    let (title, description) = if c.profiles.is_empty() {
        (
            "Zapisz jako profil",
            "Zapamiętuje obecny pasek: widżety i ich kolejność, przypięte aplikacje, wygląd i motyw.",
        )
    } else if c.active_profile.is_empty() {
        (
            "Nowy profil",
            "Pasek nie należy teraz do żadnego profilu. Zapisz go jako nowy.",
        )
    } else {
        ("Nowy profil", "Kopia obecnego paska, od razu w użyciu.")
    };
    rows.push(setting(
        title,
        Some(description),
        true,
        button("Utwórz", false, crate::profiles::create),
    ));
    rows
}

fn backup_section() -> Option<El> {
    section("Kopia zapasowa", None, backup_rows)
}

fn backup_rows() -> Vec<Option<El>> {
    let status = BACKUP_STATUS.with(|s| s.borrow().clone());
    let mut rows = vec![
        setting(
            "Eksportuj ustawienia",
            Some("Zapisuje do pliku wszystkie ustawienia, profile, widżety z przypiętymi aplikacjami i własny motyw."),
            true,
            button("Eksportuj…", false, || {
                let owner = super::gallery_window().map(|w| w.hwnd());
                let Some(path) = crate::native::file_dialog::save_file_dialog(
                    owner,
                    "Eksportuj ustawienia",
                    &crate::backup::default_name(),
                    &crate::backup::filters(),
                ) else {
                    return;
                };
                match crate::backup::export_to(std::path::Path::new(&path)) {
                    Ok(()) => set_backup_status(true, format!("Zapisano: {path}")),
                    Err(e) => set_backup_status(false, format!("Nie udało się zapisać: {e}")),
                }
            }),
        ),
        setting(
            "Importuj ustawienia",
            Some("Zastępuje obecne ustawienia tymi z kopii i przywraca zapisany w niej motyw."),
            true,
            button("Importuj…", false, || {
                let owner = super::gallery_window().map(|w| w.hwnd());
                let Some(path) = crate::native::file_dialog::open_file_dialog(
                    owner,
                    "Importuj ustawienia",
                    &crate::backup::filters(),
                ) else {
                    return;
                };
                match crate::backup::import_from(std::path::Path::new(&path)) {
                    Ok(done) => {
                        let mut text = "Wczytano ustawienia".to_string();
                        if done.profiles > 0 {
                            text += &format!(
                                ", {} {}",
                                done.profiles,
                                crate::util::plural_pl(done.profiles, "profil", "profile", "profili")
                            );
                        }
                        if let Some(theme) = done.theme {
                            text += &format!(" i motyw „{theme}”");
                        }
                        set_backup_status(true, text + ".");
                    }
                    Err(e) => set_backup_status(false, e),
                }
            }),
        ),
    ];
    if let Some((ok, text)) = status.filter(|_| rows.iter().any(Option::is_some)) {
        rows.push(Some(
            row()
                .s(|s| {
                    s.padding(Sides::from((10.0, 16.0)))
                        .border_width(Sides::all(0.0).top(1.0))
                        .border_color("rgba(var(--ink),0.05)")
                })
                .child(label(text, 12, if ok { ui::MUTED } else { ui::DANGER })),
        ));
    }
    rows
}

/// A shortcut field: its keys, or a click to record new ones; Esc cancels, Backspace clears.
fn shortcut_field(action: &'static crate::shortcuts::Action) -> El {
    use crate::native::hotkeys::{Combo, key_name};
    let id = action.id;
    let recording = RECORDING.with(|r| *r.borrow() == Some(id));
    let keys = crate::shortcuts::keys_of(id);
    let text = if recording {
        "Naciśnij skrót…".to_string()
    } else if keys.is_empty() {
        "Brak".to_string()
    } else {
        keys.clone()
    };
    let stop = move || {
        RECORDING.with(|r| *r.borrow_mut() = None);
        crate::shortcuts::pause(false);
        crate::ui::window::invalidate_all();
    };
    pressable()
        .key(format!("hotkey-{id}"))
        .focusable()
        .on_click(move || {
            RECORDING.with(|r| *r.borrow_mut() = Some(id));
            set_hotkey_status(id, None);
            crate::shortcuts::pause(true);
            crate::ui::window::invalidate_all();
        })
        .on_focus(move |focused| {
            if !focused && RECORDING.with(|r| *r.borrow() == Some(id)) {
                stop();
            }
        })
        .on_key_down(move |k| {
            if RECORDING.with(|r| *r.borrow() != Some(id)) {
                return false;
            }
            let plain = !(k.ctrl || k.alt || k.shift || k.win);
            match k.vk {
                // Esc: leave the keys as they were.
                0x1B if plain => stop(),
                // Backspace or Delete alone: no shortcut.
                0x08 | 0x2E if plain => {
                    crate::shortcuts::set_keys(id, String::new());
                    stop();
                }
                // A modifier on its own: wait for the key.
                0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5 => {}
                vk => {
                    let combo = Combo {
                        vk,
                        ctrl: k.ctrl,
                        alt: k.alt,
                        shift: k.shift,
                        win: k.win,
                    };
                    if key_name(vk).is_none() {
                        set_hotkey_status(id, Some("Tego klawisza nie można użyć w skrócie.".into()));
                    } else if !combo.usable() {
                        set_hotkey_status(id, Some("Dodaj Ctrl, Alt albo Win (albo użyj klawisza F1–F24).".into()));
                    } else if let Some(other) = crate::shortcuts::taken_by(id, &combo.text()) {
                        set_hotkey_status(id, Some(format!("{} ma już skrót „{}”.", other.label, combo.text())));
                    } else {
                        set_hotkey_status(id, None);
                        crate::shortcuts::set_keys(id, combo.text());
                        stop();
                    }
                }
            }
            true
        })
        .s(move |s| {
            s.h(30)
                .min_w(150)
                .padding(Sides::x(12.0))
                .radius(8)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(crate::ui::Cursor::Pointer)
                .bg(if recording {
                    "var(--field)"
                } else {
                    "rgba(var(--ink),0.06)"
                })
                .border_width(1)
                .border_color(if recording { ui::BLUE } else { "rgba(var(--ink),0.1)" })
                .hover(StateStyle::new().bg(if recording {
                    "var(--field)"
                } else {
                    "rgba(var(--ink),0.1)"
                }))
        })
        .child(
            label(
                text,
                12,
                if recording || keys.is_empty() {
                    ui::MUTED
                } else {
                    ui::TEXT
                },
            )
            .s(|s| s.weight(600).nowrap().tabular()),
        )
}

thread_local! {
    /// The shortcut field recording keys, by action id.
    static RECORDING: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) };
    /// A field's last complaint (a key it cannot use, keys another action has).
    static HOTKEY_STATUS: std::cell::RefCell<Option<(&'static str, String)>> = const { std::cell::RefCell::new(None) };
}

fn set_hotkey_status(id: &'static str, text: Option<String>) {
    HOTKEY_STATUS.with(|s| *s.borrow_mut() = text.map(|t| (id, t)));
    crate::ui::window::invalidate_all();
}

fn shortcuts_section() -> Option<El> {
    section(
        "Skróty klawiszowe",
        Some("Działają w całym systemie. Kliknij pole i naciśnij skrót; Esc anuluje, Backspace usuwa skrót."),
        || {
            crate::shortcuts::ACTIONS
                .iter()
                .map(|a| {
                    let complaint =
                        HOTKEY_STATUS.with(|s| s.borrow().clone().filter(|(id, _)| *id == a.id).map(|(_, t)| t));
                    let description = if let Some(text) = complaint {
                        text
                    } else if crate::shortcuts::refused(a.id) {
                        "Ten skrót zajął już inny program: wybierz inny.".to_string()
                    } else {
                        a.description.to_string()
                    };
                    let reset = !crate::shortcuts::keys_of(a.id).is_empty();
                    let id = a.id;
                    let control = row()
                        .s(|s| s.gap(6).align(Align::Center))
                        .child(shortcut_field(a))
                        .child(reset.then(|| {
                            pressable()
                                .on_click(move || crate::shortcuts::set_keys(id, String::new()))
                                .s(|s| {
                                    s.w(30)
                                        .h(30)
                                        .radius(8)
                                        .align(Align::Center)
                                        .justify(Justify::Center)
                                        .cursor(crate::ui::Cursor::Pointer)
                                        .hover(StateStyle::new().bg("rgba(var(--ink),0.08)"))
                                })
                                .child(crate::ui::lucide::icon("x", 14.0, ui::MUTED, 2.0))
                        }));
                    setting(a.label, Some(&description), true, control)
                })
                .collect()
        },
    )
}

fn focus_section(c: &DockConfig) -> Option<El> {
    let on = c.focus_mode;
    section("Tryb skupienia", None, || {
        vec![setting(
            "Tryb skupienia",
            Some(
                "Zostawia na pasku aplikacje, Start, zasobnik, zegary i minutniki. Pozostałe widżety znikają i przestają się odświeżać, plakietki i animacje cichną. Ustawienia zostają bez zmian.",
            ),
            true,
            toggle(on, crate::focus::set),
        )]
    })
}

/// Sets the search as if typed (the offscreen capture).
#[cfg(debug_assertions)]
pub fn set_search(text: &str) {
    SEARCH.with(|s| *s.borrow_mut() = fold(text.trim()));
    SEARCH_TEXT.with(|s| *s.borrow_mut() = text.to_string());
}

/// The search over the page's rows.
fn search_box() -> El {
    let raw = SEARCH_TEXT.with(|s| s.borrow().clone());
    crate::ui::controls::input_with(
        "settings-search",
        &raw,
        "Szukaj w ustawieniach",
        crate::ui::controls::InputOptions {
            style: Some(crate::ui::Style::new().w(260)),
            ..Default::default()
        },
        |text| {
            SEARCH.with(|s| *s.borrow_mut() = fold(text.trim()));
            SEARCH_TEXT.with(|s| *s.borrow_mut() = text);
            crate::ui::window::invalidate_all();
        },
    )
}

thread_local! {
    /// The search field's text as typed.
    static SEARCH_TEXT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// A small dock with the apps' own icons, wearing the current hover effect.
fn hover_preview() -> El {
    let exes: Vec<String> = crate::services::windows::desktop()
        .apps
        .iter()
        .map(|a| a.exe.clone())
        .filter(|e| !e.is_empty())
        .take(4)
        .collect();
    // The row is right-aligned in its setting, so the macOS effect grows it to the left (anchor 1).
    let metrics = Metrics {
        slot: 44.0,
        icon: 30.0,
        height: 44.0,
        headroom: 14.0,
    };
    let count = exes.len();
    let row_el = row().s(|s| {
        s.gap(0)
            .padding(6)
            .radius(14)
            .bg_css(&dock_background(config::get(|c| c.opacity)))
            .align(Align::Center)
    });
    let row_el = magnify_row(
        row_el,
        RowId::Preview,
        Rc::new(move || MRow {
            count,
            slot: 44.0,
            inset: 6.0,
            anchor: 1.0,
        }),
        None,
    );
    row_el.children(exes.iter().enumerate().map(|(index, exe)| {
        let icon = crate::services::icons::icon_for(exe, 30.0);
        let magnify = magnify_styles(RowId::Preview, index, &metrics);
        let picture = match icon {
            Some(px) => image(px, 30, 30, Fit::Contain)
                .s(|s| s.radius(0))
                .style(magnify.icon.clone()),
            None => view()
                .s(|s| s.radius(8).bg("rgba(var(--ink),0.16)"))
                .style(magnify.icon.clone()),
        };
        pressable()
            .key(exe.clone())
            .s(|s| {
                s.w(44)
                    .h(44)
                    .radius(10)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .cursor(crate::ui::Cursor::Pointer)
                    .relative()
            })
            .style(icon_hover(true, true))
            .style(magnify.slot)
            .child(view().style(magnify.boxed).child(picture))
    }))
}

/// The taskbar's own settings page, grouped like Windows Settings.
pub fn settings_page() -> El {
    SEARCHING.with(|s| s.set(true));
    let c = config::snapshot();
    let floating = c.mode == DockMode::Floating;
    let strip = floating && c.reserves_space();
    let hides = c.auto_hide != AutoHide::Off;
    let effect = c.hover_effect;
    let windows_align = taskbar_prefs::with(|p| p.align);
    let windows_edge = taskbar_prefs::with(|p| p.edge);
    // Settings from before the presets keep their own height under "as in Windows".
    let size = if c.dock_size == DockSize::System && c.bar_height != 0.0 {
        DockSize::Custom
    } else {
        c.dock_size
    };
    let custom_height = if c.bar_height != 0.0 {
        c.bar_height
    } else {
        taskbar_prefs::with(|p| p.height)
    }
    .clamp(BAR_HEIGHT_MIN, BAR_HEIGHT_MAX);
    let accent = taskbar_prefs::with(|p| p.accent.clone());

    let appearance = section("Wygląd", None, || {
        vec![
            setting(
                "Styl",
                Some(
                    "Pływający dock stoi nad krawędzią ekranu; cały pasek zajmuje całą jej szerokość, jak pasek Windows.",
                ),
                true,
                choice(
                    &c.mode,
                    &[
                        (DockMode::Floating, "Pływający".into()),
                        (DockMode::Full, "Cały pasek".into()),
                    ],
                    |v| set(|c| c.mode = v),
                ),
            ),
            setting(
                "Rozmiar",
                Some(
                    "Ikony i widżety dopasowują się do wysokości paska. „Jak w Windows” ma wysokość paska zadań Windows.",
                ),
                true,
                choice(
                    &size,
                    &[
                        (DockSize::System, "Jak w Windows".into()),
                        (DockSize::Small, "Mały".into()),
                        (DockSize::Medium, "Średni".into()),
                        (DockSize::Large, "Duży".into()),
                        (DockSize::Custom, "Własny".into()),
                    ],
                    move |v| {
                        set(|c| {
                            c.dock_size = v;
                            match v {
                                DockSize::System => c.bar_height = 0.0,
                                DockSize::Custom if c.bar_height == 0.0 => {
                                    c.bar_height = (custom_height / 2.0).round() * 2.0
                                }
                                _ => {}
                            }
                        })
                    },
                ),
            ),
            setting(
                "Własna wysokość",
                None,
                size == DockSize::Custom,
                range(custom_height, BAR_HEIGHT_MIN, BAR_HEIGHT_MAX, 2.0, " px", |v| {
                    set(|c| {
                        c.dock_size = DockSize::Custom;
                        c.bar_height = (v / 2.0).round() * 2.0
                    })
                }),
            ),
            setting(
                "Skala",
                Some("Powiększa lub zmniejsza cały pasek razem z ikonami."),
                true,
                range(c.dock_scale.clamp(75.0, 150.0), 75.0, 150.0, 5.0, "%", |v| {
                    set(|c| c.dock_scale = v.round())
                }),
            ),
            setting(
                "Zaokrąglone rogi",
                None,
                floating,
                range(ui::dock::radius(), 0.0, 32.0, 1.0, " px", move |v| {
                    if floating {
                        set(|c| c.corner_radius = v.round())
                    }
                }),
            ),
            setting(
                "Materiał paska",
                Some("Szkło: półprzezroczyste tło z jasną krawędzią i połyskiem u góry."),
                true,
                choice(
                    &c.dock_material,
                    &[
                        (Material::Glass, "Szkło".into()),
                        (Material::Solid, "Pełny".into()),
                        (Material::None, "Brak".into()),
                    ],
                    |v| set(|c| c.dock_material = v),
                ),
            ),
            setting(
                "Gradient na pasku",
                Some(
                    "Szkło przechodzi od jaśniejszego koloru u góry do ciemniejszego, z połyskiem \
                     przy górnej krawędzi. Wyłączony: jednolity kolor.",
                ),
                c.dock_material == Material::Glass,
                toggle(c.dock_gradient, |v| set(|c| c.dock_gradient = v)),
            ),
            setting(
                "Tło widżetów",
                Some("Bez tła: widżety leżą wprost na pasku, rozdzielone cienkimi liniami."),
                true,
                choice(
                    &c.widget_material,
                    &[
                        (Material::None, "Bez tła".into()),
                        (Material::Glass, "Szkło".into()),
                        (Material::Solid, "Karty".into()),
                    ],
                    |v| set(|c| c.widget_material = v),
                ),
            ),
            setting(
                "Tryb kolorów",
                Some("Jak w Windows: jasny lub ciemny tak jak pasek zadań Windows."),
                true,
                choice(
                    &c.theme_mode,
                    &[
                        (ThemeMode::Dark, "Ciemny".into()),
                        (ThemeMode::Light, "Jasny".into()),
                        (ThemeMode::System, "Jak w Windows".into()),
                    ],
                    |v| set(|c| c.theme_mode = v),
                ),
            ),
            setting(
                "Motyw",
                Some("Kolory tekstu, akcentu, szkła i menu. Podglądy motywów i własny motyw są na stronie Motywy."),
                true,
                crate::ui::controls::select(
                    "theme-select",
                    &c.theme,
                    &crate::theme_packs::all()
                        .into_iter()
                        .map(|p| (p.id.to_string(), p.name))
                        .collect::<Vec<_>>(),
                    220.0,
                    |v| set(|c| c.theme = v),
                ),
            ),
            setting(
                "Czcionka",
                Some("Inter jest wbudowana w aplikację; Segoe UI to czcionka Windows."),
                true,
                choice(
                    &c.ui_font,
                    &[(UiFont::Inter, "Inter".into()), (UiFont::Segoe, "Segoe UI".into())],
                    |v| set(|c| c.ui_font = v),
                ),
            ),
            setting(
                "Menu i podglądy",
                None,
                true,
                choice(
                    &c.menu_material,
                    &[(Material::Glass, "Szkło".into()), (Material::Solid, "Pełne".into())],
                    |v| set(|c| c.menu_material = v),
                ),
            ),
            setting(
                "Krycie tła",
                Some("Ikony i widżety pozostają nieprzezroczyste."),
                c.dock_material != Material::None,
                range((c.opacity * 100.0).round(), 20.0, 100.0, 5.0, "%", |v| {
                    set(|c| c.opacity = v.round() / 100.0)
                }),
            ),
            setting(
                "Połącz widżety",
                Some("Sąsiadujące widżety tworzą jedną kartę, rozdzieloną cienkimi liniami."),
                true,
                toggle(c.join_widgets, |v| set(|c| c.join_widgets = v)),
            ),
            setting(
                "Odstęp między widżetami",
                None,
                !c.join_widgets,
                range(ui::dock::gap(), 0.0, 16.0, 1.0, " px", |v| {
                    set(|c| c.widget_gap = v.round())
                }),
            ),
        ]
    });

    let windows_side = if windows_align == TAlign::Left {
        "do lewej"
    } else {
        "do środka"
    };
    let align_description = format!(
        "Gdzie są przycisk Start i aplikacje. „Jak w Windows” korzysta z wyrównania paska zadań Windows (teraz: {windows_side}). Przy bocznej krawędzi „do lewej” to góra, a „do prawej” to dół."
    );
    let windows_place = match windows_edge {
        Edge::Bottom => "dół",
        Edge::Top => "góra",
        Edge::Left => "lewa strona",
        Edge::Right => "prawa strona",
    };
    let edge_description = format!(
        "Krawędź ekranu, przy której stoi pasek. „Jak w Windows” korzysta z położenia paska zadań Windows (teraz: {windows_place})."
    );
    let position = section("Położenie i miejsce na ekranie", None, || {
        vec![
            setting(
                "Położenie na ekranie",
                Some(&edge_description),
                true,
                choice(
                    &c.dock_edge,
                    &[
                        (DockEdgeChoice::System, "Jak w Windows".into()),
                        (DockEdgeChoice::Bottom, "Dół".into()),
                        (DockEdgeChoice::Left, "Lewa strona".into()),
                        (DockEdgeChoice::Right, "Prawa strona".into()),
                    ],
                    |v| set(|c| c.dock_edge = v),
                ),
            ),
            setting(
                "Wyrównanie",
                Some(&align_description),
                true,
                choice(
                    &c.align,
                    &[
                        (DockAlign::System, "Jak w Windows".into()),
                        (DockAlign::Left, "Do lewej".into()),
                        (DockAlign::Center, "Do środka".into()),
                        (DockAlign::Right, "Do prawej".into()),
                    ],
                    |v| set(|c| c.align = v),
                ),
            ),
            setting(
                "Odległość od krawędzi",
                Some("Odstęp między pływającym dockiem a krawędzią ekranu."),
                floating,
                range(c.bottom_margin, 0.0, 24.0, 1.0, " px", move |v| {
                    if floating {
                        set(|c| c.bottom_margin = v.round())
                    }
                }),
            ),
            setting(
                "Automatycznie ukrywaj pasek",
                Some(match c.auto_hide {
                    AutoHide::Off => "Pasek jest zawsze widoczny.",
                    AutoHide::Smart => {
                        "Pasek chowa się, gdy zasłania go okno na pierwszym planie, i wraca na pulpicie, obok innych okien i po dotknięciu krawędzi ekranu."
                    }
                    AutoHide::Always => "Pasek wysuwa się, gdy wskaźnik dotknie krawędzi ekranu.",
                }),
                true,
                choice(
                    &c.auto_hide,
                    &[
                        (AutoHide::Off, "Wyłączone".into()),
                        (AutoHide::Smart, "Inteligentne".into()),
                        (AutoHide::Always, "Zawsze".into()),
                    ],
                    |v| set(|c| c.auto_hide = v),
                ),
            ),
            setting(
                "Rezerwuj miejsce na ekranie",
                Some(if hides {
                    "Ukrywany pasek zostawia miejsce aplikacjom."
                } else {
                    "Zmaksymalizowane okna kończą się nad paskiem."
                }),
                true,
                toggle_disabled(c.reserves_space(), hides, |v| {
                    if config::get(|c| c.auto_hide) == AutoHide::Off {
                        set(|c| c.reserve_space = v)
                    }
                }),
            ),
            setting(
                "Tło pod dockiem w kolorze aplikacji",
                Some("Maluje pas pod dockiem kolorem otwartej aplikacji."),
                strip,
                toggle_disabled(c.strip_follows_app, !strip, |v| set(|c| c.strip_follows_app = v)),
            ),
            setting(
                "Animacja zmiany koloru",
                Some("Nowy kolor spływa gradientem; wyłączona zmienia się od razu."),
                strip && c.strip_follows_app,
                toggle_disabled(c.color_transition, !strip || !c.strip_follows_app, |v| {
                    set(|c| c.color_transition = v)
                }),
            ),
            setting(
                "Pokaż pulpit w rogu paska",
                Some(
                    "Kliknij prawy róg, aby pokazać pulpit lub przywrócić okna. Przeciągnięte nad niego pliki odsłaniają pulpit.",
                ),
                true,
                toggle(c.show_desktop, |v| set(|c| c.show_desktop = v)),
            ),
            setting(
                "Drugie piętro",
                Some(
                    "Drugi rząd widżetów w pasku, nad pierwszym (dalej od krawędzi ekranu); pasek robi się dwa razy wyższy. Widżet przeniesiesz z jego menu (prawy przycisk) albo przeciągając go, gdy to okno jest otwarte.",
                ),
                true,
                toggle(c.two_rows, |v| set(|c| c.two_rows = v)),
            ),
            setting(
                "Drugi pasek",
                Some(
                    "Osobny pasek widżetów przy przeciwnej krawędzi ekranu (u góry, gdy dock jest na dole), w tym samym wyglądzie co dock. Widżet przeniesiesz z jego menu (prawy przycisk) albo przeciągając go na ten pasek.",
                ),
                true,
                toggle(c.second_bar, |v| set(|c| c.second_bar = v)),
            ),
            setting(
                "Docki na innych ekranach",
                Some("Na każdym innym ekranie mały dock z aplikacjami, których okna są na tym ekranie."),
                true,
                toggle(c.secondary_docks, |v| set(|c| c.secondary_docks = v)),
            ),
        ]
    });

    let effects: Vec<(HoverEffect, String)> = HOVER_EFFECTS.iter().map(|(e, l)| (*e, l.to_string())).collect();
    let intensity_description = match effect {
        HoverEffect::Zoom => "Jak bardzo ikona się powiększa.",
        HoverEffect::Macos => "Jak bardzo ikony rosną przy wskaźniku (do wysokości paska).",
        HoverEffect::Lift => "Jak wysoko ikona się unosi.",
        HoverEffect::Glow => "Siła poświaty.",
        HoverEffect::Highlight => "Jak jasne jest tło.",
        HoverEffect::None => "",
    };
    let glow = row()
        .s(|s| s.gap(6))
        .children(GLOW_COLORS.iter().map(|(g, _name, color)| {
            let on = c.glow_color == *g;
            let g = *g;
            let fill = color.map(str::to_string).unwrap_or_else(|| accent.clone());
            pressable()
                .key(format!("{g:?}"))
                .on_click(move || {
                    if config::get(|c| c.hover_effect) == HoverEffect::Glow {
                        set(|c| c.glow_color = g)
                    }
                })
                .s(|s| {
                    s.w(26)
                        .h(26)
                        .radius(13)
                        .cursor(crate::ui::Cursor::Pointer)
                        .bg(fill.as_str())
                        .border_width(2)
                        .border_color(if on { "#fff" } else { "rgba(var(--ink),0.12)" })
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .hover(StateStyle::new().transform(Transform::scale(1.1)))
                })
                .child((g == config::GlowColor::Accent).then(|| label("W", 9, "#fff").s(|s| s.weight(800))))
        }));
    let hover = section(
        "Efekt po najechaniu myszą",
        Some("Dotyczy aplikacji, przycisku Start i ikon zasobnika."),
        || {
            vec![
                setting(
                    "Efekt",
                    None,
                    true,
                    choice(&effect, &effects, |v| set(|c| c.hover_effect = v)),
                ),
                setting(
                    "Wypróbuj",
                    Some("Najedź myszą na ikony obok."),
                    effect != HoverEffect::None,
                    hover_preview(),
                ),
                setting(
                    "Intensywność",
                    Some(intensity_description),
                    effect != HoverEffect::None,
                    range(c.hover_intensity, 25.0, 200.0, 5.0, "%", |v| {
                        if config::get(|c| c.hover_effect) != HoverEffect::None {
                            set(|c| c.hover_intensity = v.round())
                        }
                    }),
                ),
                setting(
                    "Szybkość animacji",
                    Some("Mniej to szybciej; 0 zmienia od razu."),
                    effect != HoverEffect::None,
                    range(c.hover_speed, 0.0, 500.0, 10.0, " ms", |v| {
                        if config::get(|c| c.hover_effect) != HoverEffect::None {
                            set(|c| c.hover_speed = v.round())
                        }
                    }),
                ),
                setting("Kolor poświaty", None, effect == HoverEffect::Glow, glow),
                setting(
                    "Wciśnięcie po kliknięciu",
                    Some("Ikona lekko się zmniejsza, gdy jest wciśnięta."),
                    true,
                    toggle(c.press_effect, |v| set(|c| c.press_effect = v)),
                ),
            ]
        },
    );

    let icons = section("Ikony i okna", None, || {
        vec![
            setting(
                "Rozmiar ikon",
                Some("Aplikacje, przycisk Start i zasobnik; względem wysokości paska."),
                true,
                range(c.icon_scale, 70.0, 130.0, 5.0, "%", |v| {
                    set(|c| c.icon_scale = v.round())
                }),
            ),
            setting(
                "Wskaźnik otwartych aplikacji",
                Some("Kreska pod ikoną."),
                true,
                toggle(c.running_indicator, |v| set(|c| c.running_indicator = v)),
            ),
            setting(
                "Ikony w stosie",
                Some("Kopia za ikoną, gdy aplikacja ma kilka okien."),
                true,
                toggle(c.stacked_icons, |v| set(|c| c.stacked_icons = v)),
            ),
            setting(
                "Animuj uruchamianie aplikacji",
                Some("Ikona podskakuje, gdy dock uruchamia aplikację."),
                true,
                toggle(c.launch_bounce, |v| set(|c| c.launch_bounce = v)),
            ),
            setting(
                "Kliknięcie aplikacji z kilkoma oknami",
                None,
                true,
                choice(
                    &c.multi_window_click,
                    &[
                        (MultiWindowClick::List, "Pokaż okna".into()),
                        (MultiWindowClick::Recent, "Otwórz ostatnie".into()),
                    ],
                    |v| set(|c| c.multi_window_click = v),
                ),
            ),
            setting(
                "Aplikacje, które się nie mieszczą",
                Some(if c.overflow == config::Overflow::Scroll {
                    "Przewijaj pasek kółkiem myszy z klawiszem Shift lub Ctrl albo przeciągając środkowym przyciskiem."
                } else {
                    "Przycisk „•••” na końcu otwiera ich siatkę, jak na pasku zadań Windows."
                }),
                true,
                choice(
                    &c.overflow,
                    &[
                        (config::Overflow::Grid, "Przycisk •••".into()),
                        (config::Overflow::Scroll, "Przewijanie".into()),
                    ],
                    |v| set(|c| c.overflow = v),
                ),
            ),
            setting(
                "Podgląd po najechaniu myszą",
                Some("Miniatury okien nad ikoną."),
                true,
                toggle(c.hover_preview, |v| set(|c| c.hover_preview = v)),
            ),
            setting(
                "Czas do otwarcia podglądu",
                None,
                c.hover_preview,
                range(c.preview_delay, 0.0, 1500.0, 50.0, " ms", |v| {
                    if config::get(|c| c.hover_preview) {
                        set(|c| c.preview_delay = v.round())
                    }
                }),
            ),
        ]
    });

    let version = format!("Wersja {}", env!("CARGO_PKG_VERSION"));
    let system = section("System", None, || {
        vec![
            setting(
                "Uruchamiaj z systemem Windows",
                None,
                true,
                toggle(c.autostart, |v| {
                    set(|c| c.autostart = v);
                    crate::rt::spawn(move || crate::services::autostart::set_autostart(v), |_| {});
                }),
            ),
            setting(&version, Some("Ta wersja nie aktualizuje się sama."), true, view()),
            setting(
                "Ustawienia paska zadań Windows",
                Some("Ikony zasobnika, wyrównanie i zachowania systemu Windows."),
                true,
                button("Otwórz", false, || crate::native::shell::launch("ms-settings:taskbar")),
            ),
            setting(
                "Przywróć domyślne",
                Some("Przywraca wszystkie opcje z tej strony. Widżety i przypięte aplikacje się nie zmieniają."),
                true,
                button("Przywróć", true, || {
                    let defaults = config::default_config();
                    set(|c| {
                        let widgets = std::mem::take(&mut c.widgets);
                        let autostart = c.autostart;
                        let version = c.version;
                        let extra = std::mem::take(&mut c.extra);
                        let profiles = std::mem::take(&mut c.profiles);
                        let active_profile = std::mem::take(&mut c.active_profile);
                        *c = DockConfig {
                            widgets,
                            autostart,
                            version,
                            extra,
                            profiles,
                            active_profile,
                            ..defaults
                        };
                    });
                }),
            ),
        ]
    });

    let focus = focus_section(&c);
    let shortcuts = shortcuts_section();
    let profiles = profiles_section(&c);
    let backup = backup_section();
    SEARCHING.with(|s| s.set(false));
    let sections: Vec<El> = [
        appearance, position, hover, icons, focus, shortcuts, profiles, backup, system,
    ]
    .into_iter()
    .flatten()
    .collect();
    let nothing = sections
        .is_empty()
        .then(|| label("Nic nie pasuje do wyszukiwania.", 13, ui::MUTED).s(|s| s.padding(Sides::all(0.0).left(4.0))));
    column()
        .s(|s| s.padding(24).gap(24).max_w(760))
        .child(
            row()
                .s(|s| s.gap(16).align(Align::End))
                .child(
                    column()
                        .s(|s| s.gap(4).flex(1))
                        .child(label("Pasek zadań", 22, ui::TEXT).s(|s| s.weight(700)))
                        .child(label("Zmiany działają od razu.", 12, ui::MUTED)),
                )
                .child(search_box()),
        )
        .children(sections)
        .child(nothing)
}
