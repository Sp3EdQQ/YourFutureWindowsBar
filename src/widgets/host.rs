//! Port of `src/widgets/host.ts`: mounts widget instances, with the context each one gets.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Value};

use super::{Definition, get_widget};
use crate::config::{self, WidgetInstance};
use crate::services::clock::{ClockSubscription, on_clock};

struct CtxInner {
    instance_id: String,
    preview: bool,
    /// A preview's config (gallery samples): not in the dock's config.
    local: RefCell<Option<Map<String, Value>>>,
    disposers: RefCell<Vec<Box<dyn FnOnce()>>>,
    disposed: Cell<bool>,
}

/// What a widget instance gets (the original's `WidgetContext`).
#[derive(Clone)]
pub struct Ctx(Rc<CtxInner>);

/// A timer that runs only between `start` and `stop` (and never after the widget is removed).
#[derive(Clone)]
pub struct Ticker {
    ms: f64,
    fire: Rc<dyn Fn()>,
    sub: Rc<RefCell<Option<ClockSubscription>>>,
    due: Rc<Cell<f64>>,
    ctx: Ctx,
}

impl Ticker {
    /// Starts ticking (no-op while running); the first tick comes after `ms`.
    pub fn start(&self) {
        if self.sub.borrow().is_some() || self.ctx.0.disposed.get() || self.ctx.0.preview {
            return;
        }
        self.due.set(crate::services::clock::now_ms() + self.ms);
        let due = self.due.clone();
        let due2 = self.due.clone();
        let ms = self.ms;
        let fire = self.fire.clone();
        let label = self.ctx.0.instance_id.clone();
        let sub = on_clock(Rc::new(move |_, _| Some(due.get())), move |now| {
            due2.set((due2.get() + ms).max(now + 1.0));
            crate::rt::guard(&format!("widget {label}"), || fire());
        });
        *self.sub.borrow_mut() = Some(sub);
    }
    pub fn stop(&self) {
        if let Some(sub) = self.sub.borrow_mut().take() {
            sub.cancel();
        }
    }
    pub fn running(&self) -> bool {
        self.sub.borrow().is_some()
    }
}

impl Ctx {
    pub fn instance_id(&self) -> &str {
        &self.0.instance_id
    }

    pub fn is_preview(&self) -> bool {
        self.0.preview
    }

    /// A copy of the instance's saved config.
    pub fn config_map(&self) -> Map<String, Value> {
        if let Some(local) = self.0.local.borrow().as_ref() {
            return local.clone();
        }
        let id = &self.0.instance_id;
        config::get(|c| {
            c.widgets
                .iter()
                .find(|w| &w.id == id)
                .map(|w| w.config.clone())
                .unwrap_or_default()
        })
    }

    pub fn get(&self, key: &str) -> Value {
        self.config_map().get(key).cloned().unwrap_or(Value::Null)
    }
    pub fn get_bool(&self, key: &str) -> bool {
        self.get(key).as_bool().unwrap_or(false)
    }
    pub fn get_str(&self, key: &str) -> String {
        match self.get(key) {
            Value::String(s) => s,
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }
    /// The original's `Number(config[key])`, with `fallback` for what is not a number.
    pub fn get_f64(&self, key: &str, fallback: f64) -> f64 {
        match self.get(key) {
            Value::Number(n) => n.as_f64().unwrap_or(fallback),
            Value::String(s) => s.trim().parse().unwrap_or(fallback),
            Value::Bool(b) => b as u8 as f64,
            _ => fallback,
        }
    }

    /// Changes one config key (re-renders) and saves.
    pub fn set(&self, key: &str, value: Value) {
        self.set_quiet(key, value);
        self.save();
    }

    /// Changes one config key without saving.
    pub fn set_quiet(&self, key: &str, value: Value) {
        if let Some(local) = self.0.local.borrow_mut().as_mut() {
            local.insert(key.to_string(), value);
            crate::ui::window::invalidate_all();
            return;
        }
        let id = self.0.instance_id.clone();
        config::update(|c| {
            if let Some(w) = c.widgets.iter_mut().find(|w| w.id == id) {
                w.config.insert(key.to_string(), value);
            }
        });
        crate::ui::window::invalidate_all();
    }

    pub fn save(&self) {
        config::save_config();
    }

    fn run(&self, f: &dyn Fn()) {
        crate::rt::guard(&format!("widget {}", self.0.instance_id), f);
    }

    /// Runs `f` now and then every `ms` while the widget is mounted, on the shared clock: behind a
    /// full-screen app the tick rests and runs once when the dock is back.
    pub fn every(&self, ms: u64, f: impl Fn() + 'static) {
        self.run(&f);
        if self.0.preview {
            return;
        }
        let ms = ms as f64;
        let due = Rc::new(Cell::new(crate::services::clock::now_ms() + ms));
        let d = due.clone();
        let label = self.0.instance_id.clone();
        let sub = on_clock(
            Rc::new(move |_, covered| if covered { None } else { Some(d.get()) }),
            move |now| {
                due.set((due.get() + ms).max(now + 1.0));
                crate::rt::guard(&format!("widget {label}"), &f);
            },
        );
        self.on_dispose(move || sub.cancel());
    }

    /// A timer that runs only while started: for clocks that tick only while something counts.
    pub fn ticker(&self, ms: u64, f: impl Fn() + 'static) -> Ticker {
        let t = Ticker {
            ms: ms as f64,
            fire: Rc::new(f),
            sub: Rc::new(RefCell::new(None)),
            due: Rc::new(Cell::new(0.0)),
            ctx: self.clone(),
        };
        let stop = t.clone();
        self.on_dispose(move || stop.stop());
        t
    }

    pub fn on_dispose(&self, f: impl FnOnce() + 'static) {
        self.0.disposers.borrow_mut().push(Box::new(f));
    }

    /// `ctx.onDispose(release)` for an `acquire()` that returns its release function.
    pub fn hold(&self, release: crate::util::Unsub) {
        self.on_dispose(release);
    }
}

/// A placed, set-up widget.
pub struct Mounted {
    pub instance_id: String,
    pub kind: String,
    pub def: Rc<Definition>,
    pub ctx: Ctx,
    pub state: Rc<dyn Any>,
}

impl Mounted {
    pub fn view(&self, preview: bool) -> crate::ui::El {
        self.def.run_view(&self.state, &self.ctx, preview)
    }
    pub fn hidden(&self) -> bool {
        self.def.run_hidden(&self.state, &self.ctx)
    }
    fn dispose(&self) {
        let c = &self.ctx.0;
        c.disposed.set(true);
        let disposers = std::mem::take(&mut *c.disposers.borrow_mut());
        for f in disposers {
            crate::rt::guard(&format!("widget {}", c.instance_id), f);
        }
    }
}

thread_local! {
    static MOUNTED: RefCell<HashMap<String, Rc<Mounted>>> = RefCell::new(HashMap::new());
}

pub fn mounted(id: &str) -> Option<Rc<Mounted>> {
    MOUNTED.with(|m| m.borrow().get(id).cloned())
}

/// Mounts an instance (once): fills in config keys added since it was saved, runs its setup.
pub fn mount_widget(instance: &WidgetInstance) -> Option<Rc<Mounted>> {
    if let Some(m) = mounted(&instance.id) {
        return Some(m);
    }
    let def = get_widget(&instance.kind)?;
    // A gallery preview is a still picture with sample data: it reads once and never ticks.
    let preview = instance.id.starts_with("preview:");
    let defaults = (def.default_config)();
    let missing: Vec<(String, Value)> = defaults
        .iter()
        .filter(|(k, _)| !instance.config.contains_key(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let local = if preview {
        let mut c = instance.config.clone();
        c.extend(missing.iter().cloned());
        Some(c)
    } else {
        if !missing.is_empty() {
            let id = instance.id.clone();
            config::update(|c| {
                if let Some(w) = c.widgets.iter_mut().find(|w| w.id == id) {
                    for (k, v) in &missing {
                        w.config.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            });
        }
        None
    };
    let ctx = Ctx(Rc::new(CtxInner {
        instance_id: instance.id.clone(),
        preview,
        local: RefCell::new(local),
        disposers: RefCell::new(Vec::new()),
        disposed: Cell::new(false),
    }));
    let state = crate::rt::guard(&format!("widget {}", instance.id), || def.run_setup(&ctx))?;
    let m = Rc::new(Mounted {
        instance_id: instance.id.clone(),
        kind: instance.kind.clone(),
        def,
        ctx,
        state,
    });
    // Whatever a preview acquired in setup is let go at once: its first reading is in the state.
    if preview {
        let disposers = std::mem::take(&mut *m.ctx.0.disposers.borrow_mut());
        for f in disposers {
            crate::rt::guard("widget preview", f);
        }
    }
    MOUNTED.with(|map| map.borrow_mut().insert(instance.id.clone(), m.clone()));
    Some(m)
}

pub fn dispose_widget(id: &str) {
    if let Some(m) = MOUNTED.with(|map| map.borrow_mut().remove(id)) {
        m.dispose();
    }
}

/// Drops mounted dock widgets whose instance is not in `keep` (the gallery's previews stay: the
/// gallery drops them itself).
pub fn prune_widgets(keep: &[String]) {
    let keep: HashSet<&String> = keep.iter().collect();
    let gone: Vec<String> = MOUNTED.with(|m| {
        m.borrow()
            .keys()
            .filter(|id| !keep.contains(id) && !id.starts_with("preview:"))
            .cloned()
            .collect()
    });
    for id in gone {
        dispose_widget(&id);
    }
}
