//! Port of `src/widgets/builtin/finance/`: revenue tiles per payment provider and their total,
//! crypto, stocks, a watchlist and currency pairs, each with its chart panel (menu/chart_panel.rs).

pub mod markets;
pub mod providers;
pub mod shared;
pub mod total;
pub mod xtb;

use crate::widgets::Definition;

/// The finance widgets, in the original's order (`finance/index.ts`).
pub fn definitions() -> Vec<Definition> {
    vec![
        providers::stripe_chart(),
        providers::polar(),
        providers::lemon(),
        providers::paddle(),
        providers::gumroad(),
        providers::shopify(),
        providers::dodo(),
        total::definition(),
        markets::crypto(),
        markets::stock_chart(),
        markets::watchlist(),
        markets::currency(),
        xtb::definition(),
    ]
}

#[cfg(test)]
mod live {
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

    use super::*;
    use crate::menu::chart_panel::{ChartSource, chart_panel, hover_fraction, set_chart_source};
    use crate::theme::ui;
    use crate::ui::d2d::{offscreen, save_png};
    use crate::ui::layout::build;
    use crate::ui::render::{BitmapCache, Painter, plain};
    use crate::ui::{Align, El, view};
    use crate::widgets::host::{Mounted, mount_widget};
    use crate::widgets::register_widget;

    /// Paints `el` laid out in `width` × `height` to a PNG, off screen.
    pub(super) fn paint(el: El, width: f32, height: f32, path: &Path) {
        let scale = crate::native::shell_icon::system_scale() as f32;
        let frame = build(el, width, height);
        let (w, h) = (
            (frame.width * scale).ceil() as u32,
            (frame.height * scale).ceil() as u32,
        );
        let target = offscreen(w, h, 96.0 * scale).expect("offscreen target");
        let mut bitmaps = BitmapCache::default();
        unsafe {
            target.target.BeginDraw();
            target.target.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
        }
        Painter::new(&target.target, &mut bitmaps)
            .and_then(|mut p| p.paint(&frame, &plain))
            .expect("paint");
        unsafe { target.target.EndDraw(None, None).expect("EndDraw") };
        save_png(&target.bitmap, path).expect("save png");
        println!("{} ({w}×{h})", path.display());
    }

    pub(super) fn tiles(mounted: &[Rc<Mounted>]) -> El {
        view()
            .s(|s| {
                s.row()
                    .align(Align::Center)
                    .align_self(Align::Start)
                    .gap(6)
                    .padding(6)
                    .h(ui::dock::height() as f32)
                    .bg(ui::dock::BACKGROUND)
                    .radius(ui::dock::radius() as f32)
            })
            .children(mounted.iter().map(|m| m.view(false)))
    }

    /// The panel as it is now, cut to its own height.
    pub(super) fn paint_panel(path: &Path) {
        let height = build(view().child(chart_panel()), 380.0, 900.0)
            .find_id("chart-panel")
            .map_or(600.0, |n| n.rect.h);
        paint(view().child(chart_panel()), 380.0, height, path);
    }

    /// The tiles of the instances in `%APPDATA%\windows-bar-rs\config.json`, with live data, painted
    /// off screen (no dock, so no single-instance lock) to `$FINANCE_CAPTURE/tiles.png` after
    /// `$WINDOWSBAR_RS_CAPTURE_MS` ms, then the chart panels of the crypto, stock, currency and total
    /// tiles to `chart-<type>.png`.
    /// `APPDATA=<tmp> FINANCE_CAPTURE=<dir> cargo test live_capture -- --ignored --test-threads=1`.
    #[test]
    #[ignore = "network"]
    fn live_capture() {
        let Ok(dir) = std::env::var("FINANCE_CAPTURE") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let wait = std::env::var("WINDOWSBAR_RS_CAPTURE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(2500);
        crate::rt::init();
        crate::config::init();
        crate::services::poller::init();
        for def in definitions() {
            register_widget(def);
        }
        register_widget(super::super::revenue::definition());
        let instances = crate::config::get(|c| c.widgets.clone());
        let mounted: Vec<Rc<Mounted>> = instances.iter().filter_map(mount_widget).collect();
        let sources: Vec<(String, ChartSource)> = mounted
            .iter()
            .filter_map(|m| {
                let source = match m.kind.as_str() {
                    "finance-crypto" => markets::crypto_source(&m.ctx),
                    "finance-stock" => markets::single_stock_source(&m.ctx),
                    "finance-currency" => markets::currency_source(&m.ctx),
                    "finance-total" => total::total_source(&m.ctx),
                    _ => return None,
                };
                Some((m.kind.clone(), source))
            })
            .collect();
        let path = dir.join("tiles.png");
        crate::rt::set_timeout(wait, move || {
            paint(tiles(&mounted), 1700.0, ui::dock::height() as f32, &path)
        });
        let n = sources.len() as u64;
        for (i, (kind, source)) in sources.into_iter().enumerate() {
            let at = wait + 200 + i as u64 * 3000;
            crate::rt::set_timeout(at, move || set_chart_source(source));
            let path = dir.join(format!("chart-{kind}.png"));
            crate::rt::set_timeout(at + 2500, move || {
                hover_fraction(0.6);
                paint_panel(&path);
            });
        }
        crate::rt::set_timeout(wait + 400 + n * 3000, || crate::rt::quit(0));
        crate::rt::run();
    }
}
