//! Port of `src/widgets/builtin/providers2/` (index.ts): LumaBar-style providers: DeepSeek, Z.ai GLM
//! Coding Plan, DataFast, Gemini CLI, OpenCode plan.
//!
//! The keyed tiles are built from `finance/shared.tsx` pieces (TileTitle, Badge, Bars, Delta,
//! changeText, momentLabel and finance-providers' errorText), taken from the finance port. Their
//! poll keeps a handle for "Odśwież teraz" (Refresher), so it stays here.

pub mod keyed;
pub mod local;

use std::cell::RefCell;
use std::rc::Rc;

use crate::menu::MenuItem;
use crate::net::remote::{RefreshLoop, refresh_widget, reload_on_settings};
use crate::ui::El;
use crate::widgets::{Ctx, Definition};

pub use crate::widgets::builtin::finance::shared::{badge, bars, change_text, moment_label, tile_title};

/// The providers2 widgets (the original's `providers2/index.ts`).
pub fn definitions() -> Vec<Definition> {
    let mut out = local::definitions();
    out.extend(keyed::definitions());
    out
}

// ---------------------------------------------------------------- finance/shared helpers

/// finance-providers' `errorText`, for a failed request's message.
pub fn error_text(message: &str) -> &'static str {
    crate::services::finance_providers::error_text_of(message)
}

/// finance/shared's Delta as these tiles place it: it takes the rest of its row.
pub fn delta(value: f64, digits: usize) -> El {
    crate::widgets::builtin::finance::shared::delta(value, Some(digits), false)
}

/// Each keyed tile's "Odśwież teraz".
#[derive(Clone, Default)]
pub struct Refresher(Rc<RefCell<Option<RefreshLoop>>>);

impl Refresher {
    pub fn now(&self) {
        if let Some(l) = self.0.borrow().as_ref() {
            l.now();
        }
    }
}

pub fn refresh_item(r: &Refresher) -> MenuItem {
    let r = r.clone();
    MenuItem::new("Odśwież teraz", move || r.now()).icon("download")
}

/// Loads now, again every config.refresh minutes (default `minutes`), and about a second after any
/// setting changes (debounced so typing a key does not fire a request per keystroke). The period is
/// the remote refresh loop: it rests while the dock is covered and backs off after a failed load.
pub fn poll(
    ctx: &Ctx,
    load: impl Fn(Box<dyn FnOnce()>) + 'static,
    minutes: f64,
    failed: impl Fn() -> bool + 'static,
) -> Refresher {
    let load = Rc::new(load);
    let run: crate::net::remote::Run = Rc::new(move |done| load(Box::new(move || done(Ok(())))));
    let c = ctx.clone();
    let period = Rc::new(move || {
        let m = c.get_f64("refresh", minutes);
        let m = if m == 0.0 || m.is_nan() { minutes } else { m };
        (m * 60_000.0) as u64
    });
    let l = refresh_widget(ctx, period, run, Some(Rc::new(failed)));
    reload_on_settings(ctx, &l);
    let r = Refresher(Rc::new(RefCell::new(Some(l))));
    let slot = r.0.clone();
    ctx.on_dispose(move || drop(slot.borrow_mut().take()));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_and_changes() {
        assert_eq!(error_text("DeepSeek 401: Authentication Fails"), "nieprawidłowy klucz");
        assert_eq!(error_text("Z.ai 429"), "limit użycia");
        assert_eq!(error_text("DataFast 404: not found"), "nie znaleziono");
        assert_eq!(error_text("x4010"), "brak połączenia");
        assert_eq!(error_text("send: timeout"), "brak połączenia");
        assert_eq!(change_text(1.336, 2), "▲ 1,34%");
        assert_eq!(change_text(-0.25, 1), "▼ 0,3%");
        // finance/shared's dayLabel, as these tiles use it through momentLabel.
        let now = crate::services::clock::now_ms();
        assert!(moment_label(now).starts_with("dziś o "));
        assert!(moment_label(now - 86_400_000.0).starts_with("wczoraj o "));
    }
}
