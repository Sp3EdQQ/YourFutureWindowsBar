//! Port of `src/gallery/WidgetSettings.tsx`: the dialog with the options of one placed widget,
//! drawn from its `settings` (toggle, choice, text/secret, file, folder).

use serde_json::Value;

use super::settings::{button, choice, setting, toggle};
use crate::config;
use crate::theme::ui;
use crate::ui::controls::{Modal, input, modal, select};
use crate::ui::{El, Sides, column, label, row};
use crate::widgets::host::{Ctx, mount_widget};
use crate::widgets::{EDITING_SETTINGS, Setting, SettingKind, active_settings, edit_widget_settings, get_widget};

/// The modal row (520 − 48 padding − 32 inset − 16 gap) less a 160 px label column.
const CHOICE_MAX_WIDTH: f32 = 264.0;
/// Wide enough for "Dodatkowy zegar 1 z Windows" on one line at the Select's 14 px.
const SELECT_WIDTH: f32 = 260.0;

fn set_setting(ctx: &Ctx, key: &str, value: Value) {
    ctx.set(key, value);
}

/// A text option: label above a full-width field, so long keys have room.
fn text_setting(id: &str, s: &Setting, placeholder: &str, secret: bool, value: String, ctx: Ctx) -> El {
    let key = s.key;
    column()
        .key(s.key)
        .s(|st| {
            st.gap(8)
                .shrink(0)
                .padding(Sides::from((12.0, 16.0)).bottom(14.0))
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.05)")
        })
        .child(
            column()
                .s(|st| st.gap(2))
                .child(label(s.label.clone(), 13, ui::TEXT).s(|st| st.weight(500)))
                .child(s.description.clone().map(|d| label(d, 11, ui::MUTED))),
        )
        .child(input(&format!("{id}-{key}"), &value, placeholder, secret, move |v| {
            set_setting(&ctx, key, Value::String(v))
        }))
}

thread_local! {
    /// What is typed into a secret field, kept in memory only until "Zapisz".
    static DRAFTS: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
}

/// An API key: typed into a masked field, saved encrypted for this Windows user (DPAPI) with
/// "Zapisz", removed with "Usuń". The config never holds it.
fn secret_setting(id: &str, s: &Setting, placeholder: &str) -> El {
    use crate::services::secrets;
    let name = s.key;
    let _ = secrets::version();
    let saved = secrets::has(name);
    let field = format!("{id}-{name}");
    let draft = DRAFTS.with(|d| d.borrow().get(&field).cloned().unwrap_or_default());
    let (f1, f2, f3) = (field.clone(), field.clone(), field.clone());
    let mut buttons = row()
        .s(|st| st.gap(6).shrink(0))
        .child(button("Zapisz", false, move || {
            let typed = DRAFTS.with(|d| d.borrow_mut().remove(&f1)).unwrap_or_default();
            if !typed.trim().is_empty() {
                secrets::set(name, &typed);
            }
            crate::ui::window::invalidate_all();
        }));
    if saved {
        buttons = buttons.child(button("Usuń", true, move || {
            DRAFTS.with(|d| d.borrow_mut().remove(&f2));
            secrets::set(name, "");
            crate::ui::window::invalidate_all();
        }));
    }
    let status = if saved {
        "Klucz zapisany i zaszyfrowany dla tego użytkownika Windows. Wpisz nowy, aby go zastąpić."
    } else {
        "Klucz zostanie zaszyfrowany dla tego użytkownika Windows (DPAPI), nie trafi do pliku ustawień."
    };
    column()
        .key(s.key)
        .s(|st| {
            st.gap(8)
                .shrink(0)
                .padding(Sides::from((12.0, 16.0)).bottom(14.0))
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.05)")
        })
        .child(
            column()
                .s(|st| st.gap(2))
                .child(label(s.label.clone(), 13, ui::TEXT).s(|st| st.weight(500)))
                .child(s.description.clone().map(|d| label(d, 11, ui::MUTED))),
        )
        .child(
            row()
                .s(|st| st.gap(8).align(crate::ui::Align::Center))
                .child(
                    column()
                        .s(|st| st.flex(1).min_w(0))
                        .child(input(&field, &draft, placeholder, true, move |v| {
                            DRAFTS.with(|d| d.borrow_mut().insert(f3.clone(), v));
                            crate::ui::window::invalidate_all();
                        })),
                )
                .child(buttons),
        )
        .child(label(status.to_string(), 11, if saved { ui::GREEN } else { ui::MUTED }))
}

/// A widget's own controls under the option's label, laid out as the text options are.
fn custom_setting(s: &Setting, content: El) -> El {
    column()
        .key(s.key)
        .s(|st| {
            st.gap(8)
                .shrink(0)
                .padding(Sides::from((12.0, 16.0)).bottom(14.0))
                .border_width(Sides::all(0.0).top(1.0))
                .border_color("rgba(var(--ink),0.05)")
        })
        .child(
            column()
                .s(|st| st.gap(2))
                .child(label(s.label.clone(), 13, ui::TEXT).s(|st| st.weight(500)))
                .child(s.description.clone().map(|d| label(d, 11, ui::MUTED))),
        )
        .child(content)
}

/// A file option: the chosen file's name, and buttons to pick one with the Open dialog or clear it.
fn file_setting(s: &Setting, filters: &[(String, Vec<String>)], value: String, ctx: Ctx) -> El {
    let name = value.rsplit(['\\', '/']).next().unwrap_or("").to_string();
    let key = s.key;
    let title = s.label.clone();
    let filters = filters.to_vec();
    let mut buttons = row().s(|st| st.gap(6));
    if !value.is_empty() {
        let c = ctx.clone();
        buttons = buttons.child(button("Usuń", false, move || {
            set_setting(&c, key, Value::String(String::new()))
        }));
    }
    let c = ctx.clone();
    buttons = buttons.child(button("Wybierz…", false, move || {
        let owner = super::gallery_window().map(|w| w.hwnd());
        if let Some(path) = crate::native::file_dialog::open_file_dialog(owner, &title, &filters) {
            set_setting(&c, key, Value::String(path));
        }
    }));
    let description = if value.is_empty() {
        s.description.clone()
    } else {
        Some(name)
    };
    setting(&s.label, description.as_deref(), true, buttons)
        .unwrap_or_else(crate::ui::view)
        .key(s.key)
}

/// A folder option: the chosen folder's path (or what an empty value means), and buttons to pick
/// one with the folder dialog or go back to the widget's default.
fn folder_setting(s: &Setting, placeholder: &str, value: String, ctx: Ctx) -> El {
    let key = s.key;
    let title = s.label.clone();
    let mut buttons = row().s(|st| st.gap(6));
    if !value.is_empty() {
        let c = ctx.clone();
        buttons = buttons.child(button("Domyślny", false, move || {
            set_setting(&c, key, Value::String(String::new()))
        }));
    }
    let start = value.clone();
    buttons = buttons.child(button("Wybierz…", false, move || {
        let owner = super::gallery_window().map(|w| w.hwnd());
        if let Some(path) = crate::native::file_dialog::pick_folder_dialog(owner, &title, &start) {
            set_setting(&ctx, key, Value::String(path));
        }
    }));
    let description = if value.is_empty() {
        match &s.description {
            Some(d) => format!("{placeholder}. {d}"),
            None => placeholder.to_string(),
        }
    } else {
        value
    };
    setting(&s.label, Some(&description), true, buttons)
        .unwrap_or_else(crate::ui::view)
        .key(s.key)
}

/// Segmented buttons while they fit beside the label, a drop-down otherwise, as Windows Settings
/// switches to a ComboBox for long lists.
fn choice_setting(id: &str, value: &str, options: &[(String, String)], on_change: impl Fn(String) + 'static) -> El {
    // Segment: 12 px semibold text (~6.6 px a character) + 20 px padding, 3 px apart, 3 px frame.
    let width: f32 = options
        .iter()
        .map(|(_, l)| l.chars().count() as f32 * 6.6 + 20.0)
        .sum::<f32>()
        + 3.0 * (options.len() as f32 + 1.0);
    if width <= CHOICE_MAX_WIDTH {
        return choice(&value.to_string(), options, on_change);
    }
    select(id, value, options, SELECT_WIDTH, on_change)
}

fn value_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Puts up the dialog with the options of the widget being edited (none: nothing).
pub fn widget_settings_modal() {
    let Some(editing) = EDITING_SETTINGS.with(|e| e.borrow().clone()) else {
        return;
    };
    let cfg = config::snapshot();
    let Some(instance) = cfg.widgets.iter().find(|w| w.id == editing) else {
        return;
    };
    let Some(def) = get_widget(&instance.kind) else {
        return;
    };
    if def.settings.is_empty() {
        return;
    }
    let Some(widget) = mount_widget(instance) else {
        return;
    };
    let siblings: Vec<String> = cfg
        .widgets
        .iter()
        .filter(|w| w.kind == instance.kind)
        .map(|w| w.id.clone())
        .collect();
    let ctx = widget.ctx.clone();
    let config_map = ctx.config_map();
    let settings = active_settings(&def.settings, &config_map);
    let id = instance.id.clone();
    let mut rows: Vec<El> = Vec::new();
    if siblings.len() > 1 {
        let options: Vec<(String, String)> = siblings
            .iter()
            .enumerate()
            .map(|(i, w)| (w.clone(), format!("{}.", i + 1)))
            .collect();
        rows.extend(setting(
            "Który z nich",
            Some("W docku jest więcej niż jeden taki widżet; każdy ma własne opcje."),
            true,
            choice_setting(&format!("{id}-sibling"), &id, &options, |v| {
                edit_widget_settings(Some(&v))
            }),
        ));
    }
    for s in &settings {
        let value = config_map.get(s.key).cloned().unwrap_or(Value::Null);
        let c = ctx.clone();
        let key = s.key;
        let el = match &s.kind {
            SettingKind::File { filters } => file_setting(s, filters, value_string(&value), c),
            SettingKind::Folder { placeholder } => folder_setting(s, placeholder, value_string(&value), c),
            SettingKind::Text { placeholder, secret } => {
                text_setting(&id, s, placeholder, *secret, value_string(&value), c)
            }
            SettingKind::Secret { placeholder } => secret_setting(&id, s, placeholder),
            SettingKind::Custom(view) => custom_setting(s, view()),
            SettingKind::Toggle => setting(
                &s.label,
                s.description.as_deref(),
                true,
                toggle(value == Value::Bool(true), move |v| {
                    set_setting(&c, key, Value::Bool(v))
                }),
            )
            .unwrap_or_else(crate::ui::view)
            .key(s.key),
            SettingKind::Choice(options) => setting(
                &s.label,
                s.description.as_deref(),
                true,
                choice_setting(&format!("{id}-{key}"), &value_string(&value), options, move |v| {
                    set_setting(&c, key, Value::String(v))
                }),
            )
            .unwrap_or_else(crate::ui::view)
            .key(s.key),
        };
        rows.push(el);
    }
    // shrink 0 keeps the list at its full height so the dialog's body scrolls; the right margin is
    // the scroll bar's lane, which otherwise lay over the controls' edge.
    let body = column()
        .s(|s| {
            s.gap(0)
                .shrink(0)
                .margin(Sides::all(0.0).top(4.0).right(10.0))
                .radius(12)
                .clip()
                .bg("rgba(var(--ink),0.04)")
        })
        .children(rows);
    let mut m = Modal::new(def.name, || edit_widget_settings(None));
    m.description = Some(def.description.to_string());
    m.width = 520.0;
    // As a Windows ContentDialog: only Esc or the close button dismiss it.
    m.close_on_overlay = false;
    m.background = "var(--surface)".into();
    m.border_color = "rgba(var(--ink),0.08)".into();
    modal(m, body);
}
