//! Port of `src/widgets/types.ts`, `registry.ts`, `settings.ts` and `form.ts`: the widget system.
//! A widget type defines `setup` (once per placed instance, returns its state) and `view` (draws
//! the tile from that state); the dock mounts instances (`host`) and lays them out.

pub mod brand_icons;
pub mod builtin;
pub mod host;
pub mod magnify;
pub mod ui;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Map, Value};

use crate::menu::MenuItem;
use crate::ui::El;

pub use host::Ctx;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Clock,
    Apps,
    System,
    Media,
    Finance,
    Productivity,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Clock => "Zegar i pogoda",
            Category::Apps => "Aplikacje",
            Category::System => "System",
            Category::Media => "Multimedia",
            Category::Finance => "Finanse",
            Category::Productivity => "Produktywność",
        }
    }
}

/// One option of a widget, stored in its instance config under `key`.
#[derive(Clone)]
pub enum SettingKind {
    Toggle,
    Choice(Vec<(String, String)>),
    Text {
        placeholder: String,
        secret: bool,
    },
    /// An API key kept with DPAPI (`services::secrets`) under the setting's key, never in the
    /// config: typed into a draft and saved with a button.
    Secret {
        placeholder: String,
    },
    /// A file picked with the system Open dialog; stored as its full path ("" = none).
    File {
        filters: Vec<(String, Vec<String>)>,
    },
    /// A folder picked with the system folder dialog; stored as its full path ("" = the widget's
    /// default, which `placeholder` names).
    Folder {
        placeholder: String,
    },
    /// A widget's own controls under the label (a sign-in form): nothing in the config.
    Custom(Rc<dyn Fn() -> El>),
}

/// A setting's visibility test.
type When = Rc<dyn Fn(&Map<String, Value>) -> bool>;
type MenuFn = Box<dyn Fn(&State, &Ctx) -> Vec<Vec<MenuItem>>>;
type HiddenFn = Box<dyn Fn(&State, &Ctx) -> bool>;
type ViewFn = Box<dyn Fn(&State, &Ctx, bool) -> El>;

#[derive(Clone)]
pub struct Setting {
    pub key: &'static str,
    pub label: String,
    pub description: Option<String>,
    pub kind: SettingKind,
    /// Shown only when this returns true (e.g. depends on another option).
    pub when: Option<When>,
}

impl Setting {
    pub fn toggle(key: &'static str, label: &str) -> Setting {
        Setting {
            key,
            label: label.into(),
            description: None,
            kind: SettingKind::Toggle,
            when: None,
        }
    }
    pub fn choice(key: &'static str, label: &str, options: &[(&str, &str)]) -> Setting {
        let options = options.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
        Setting {
            key,
            label: label.into(),
            description: None,
            kind: SettingKind::Choice(options),
            when: None,
        }
    }
    pub fn text(key: &'static str, label: &str, placeholder: &str, secret: bool) -> Setting {
        let kind = SettingKind::Text {
            placeholder: placeholder.into(),
            secret,
        };
        Setting {
            key,
            label: label.into(),
            description: None,
            kind,
            when: None,
        }
    }
    /// An API key saved encrypted for the current Windows user (`services::secrets`), by `key`.
    pub fn secret(key: &'static str, label: &str, placeholder: &str) -> Setting {
        Setting {
            key,
            label: label.into(),
            description: None,
            kind: SettingKind::Secret {
                placeholder: placeholder.into(),
            },
            when: None,
        }
    }
    /// A folder, picked with the system folder dialog; `placeholder` names what an empty value
    /// means ("Pobrane (domyślnie)").
    pub fn folder(key: &'static str, label: &str, placeholder: &str) -> Setting {
        Setting {
            key,
            label: label.into(),
            description: None,
            kind: SettingKind::Folder {
                placeholder: placeholder.into(),
            },
            when: None,
        }
    }
    /// The widget's own controls, drawn by `view` each time the dialog renders.
    pub fn custom(key: &'static str, label: &str, view: impl Fn() -> El + 'static) -> Setting {
        Setting {
            key,
            label: label.into(),
            description: None,
            kind: SettingKind::Custom(Rc::new(view)),
            when: None,
        }
    }
    pub fn describe(mut self, d: &str) -> Setting {
        self.description = Some(d.into());
        self
    }
    pub fn when(mut self, f: impl Fn(&Map<String, Value>) -> bool + 'static) -> Setting {
        self.when = Some(Rc::new(f));
        self
    }
}

type State = Rc<dyn Any>;

/// A widget type (the original's `defineWidget({...})`).
pub struct Definition {
    pub kind: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: Category,
    pub default_config: fn() -> Map<String, Value>,
    pub settings: Vec<Setting>,
    /// On a side edge: drawn whole and stacked (the taskbar's own items); others are minimal.
    pub side_form_full: bool,
    setup: Box<dyn Fn(&Ctx) -> State>,
    view: ViewFn,
    menu: Option<MenuFn>,
    hidden: Option<HiddenFn>,
}

/// What every widget type declares.
pub struct Meta {
    pub kind: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: Category,
}

fn no_config() -> Map<String, Value> {
    Map::new()
}

/// `defineWidget`: `setup` makes the state (share it with `Rc`/`Store` so changes re-render),
/// `view` draws the tile (`preview`: inside the gallery).
pub fn define<S: 'static>(
    meta: Meta,
    setup: impl Fn(&Ctx) -> S + 'static,
    view: impl Fn(&S, &Ctx, bool) -> El + 'static,
) -> Definition {
    Definition {
        kind: meta.kind,
        name: meta.name,
        description: meta.description,
        category: meta.category,
        default_config: no_config,
        settings: Vec::new(),
        side_form_full: false,
        setup: Box::new(move |ctx| Rc::new(setup(ctx)) as State),
        view: Box::new(move |s, ctx, preview| match s.downcast_ref::<S>() {
            Some(s) => view(s, ctx, preview),
            None => crate::ui::view(),
        }),
        menu: None,
        hidden: None,
    }
}

impl Definition {
    pub fn config(mut self, f: fn() -> Map<String, Value>) -> Self {
        self.default_config = f;
        self
    }
    pub fn settings(mut self, s: Vec<Setting>) -> Self {
        self.settings = s;
        self
    }
    pub fn side_form_full(mut self) -> Self {
        self.side_form_full = true;
        self
    }
    /// The widget's own right-click entries, in sections (the dock appends move/widgets/remove).
    pub fn menu<S: 'static>(mut self, f: impl Fn(&S, &Ctx) -> Vec<Vec<MenuItem>> + 'static) -> Self {
        self.menu = Some(Box::new(move |s, ctx| {
            s.downcast_ref::<S>().map(|s| f(s, ctx)).unwrap_or_default()
        }));
        self
    }
    /// True while the widget has nothing to show: the dock leaves it out (except in edit mode).
    pub fn hidden<S: 'static>(mut self, f: impl Fn(&S, &Ctx) -> bool + 'static) -> Self {
        self.hidden = Some(Box::new(move |s, ctx| s.downcast_ref::<S>().is_some_and(|s| f(s, ctx))));
        self
    }

    pub(crate) fn run_setup(&self, ctx: &Ctx) -> State {
        (self.setup)(ctx)
    }
    pub fn run_view(&self, state: &State, ctx: &Ctx, preview: bool) -> El {
        (self.view)(state, ctx, preview)
    }
    pub fn run_menu(&self, state: &State, ctx: &Ctx) -> Vec<Vec<MenuItem>> {
        self.menu.as_ref().map(|f| f(state, ctx)).unwrap_or_default()
    }
    pub fn run_hidden(&self, state: &State, ctx: &Ctx) -> bool {
        self.hidden.as_ref().is_some_and(|f| f(state, ctx))
    }
}

// ---------------------------------------------------------------- registry

thread_local! {
    static REGISTRY: RefCell<Vec<Rc<Definition>>> = const { RefCell::new(Vec::new()) };
    static BY_KIND: RefCell<HashMap<&'static str, Rc<Definition>>> = RefCell::new(HashMap::new());
}

pub fn register_widget(def: Definition) {
    let def = Rc::new(def);
    BY_KIND.with(|m| {
        if m.borrow().contains_key(def.kind) {
            panic!("widget type \"{}\" registered twice", def.kind);
        }
        m.borrow_mut().insert(def.kind, def.clone());
    });
    REGISTRY.with(|r| r.borrow_mut().push(def));
}

pub fn get_widget(kind: &str) -> Option<Rc<Definition>> {
    BY_KIND.with(|m| m.borrow().get(kind).cloned())
}

pub fn all_widgets() -> Vec<Rc<Definition>> {
    REGISTRY.with(|r| r.borrow().clone())
}

// ---------------------------------------------------------------- settings (settings.ts)

thread_local! {
    /// Which placed widget has its options open in the gallery.
    pub static EDITING_SETTINGS: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn edit_widget_settings(id: Option<&str>) {
    EDITING_SETTINGS.with(|e| *e.borrow_mut() = id.map(str::to_string));
    crate::ui::window::invalidate_all();
}

/// The settings that apply to this config right now.
pub fn active_settings(settings: &[Setting], config: &Map<String, Value>) -> Vec<Setting> {
    settings
        .iter()
        .filter(|s| s.when.as_ref().is_none_or(|w| w(config)))
        .cloned()
        .collect()
}

/// A choice goes in the menu only with this many options or fewer…
const MENU_CHOICE_OPTIONS: usize = 4;
/// …and only this many choices: the rest are in the settings dialog.
const MENU_CHOICES: usize = 2;

/// Menu sections for a widget's options: toggles together, then a section per short choice; long
/// choices and text options are left to the settings dialog (`more` says something was left out).
pub fn settings_menu(widget: &host::Mounted) -> (Vec<Vec<MenuItem>>, bool) {
    let ctx = &widget.ctx;
    let config = ctx.config_map();
    let settings = active_settings(&widget.def.settings, &config);
    let mut toggles = Vec::new();
    let mut sections: Vec<Vec<MenuItem>> = Vec::new();
    let mut more = false;
    for s in settings {
        match &s.kind {
            SettingKind::Toggle => {
                let on = config.get(s.key) == Some(&Value::Bool(true));
                let c = ctx.clone();
                let key = s.key;
                toggles.push(MenuItem::new(&s.label, move || c.set(key, Value::Bool(!on))).icon_if(on, "check"));
            }
            SettingKind::Choice(options) if options.len() <= MENU_CHOICE_OPTIONS && sections.len() < MENU_CHOICES => {
                sections.push(
                    options
                        .iter()
                        .map(|(value, label)| {
                            let c = ctx.clone();
                            let key = s.key;
                            let v = value.clone();
                            let chosen = config.get(s.key).and_then(Value::as_str) == Some(value.as_str());
                            MenuItem::new(&format!("{}: {label}", s.label), move || {
                                c.set(key, Value::String(v.clone()))
                            })
                            .icon_if(chosen, "check")
                        })
                        .collect(),
                );
            }
            _ => more = true,
        }
    }
    if !toggles.is_empty() {
        sections.insert(0, toggles);
    }
    (sections, more)
}

// ---------------------------------------------------------------- form (form.ts)

thread_local! {
    static FULL_FORM: Cell<bool> = const { Cell::new(false) };
}

/// Which form the widgets being rendered take: the dock on a side edge draws them minimal, the
/// hover peek draws the hovered one in full. Each window's view sets it at the start of its render.
pub fn set_full_form(on: bool) {
    FULL_FORM.with(|f| f.set(on));
}

pub fn full_form() -> bool {
    FULL_FORM.with(|f| f.get())
}
