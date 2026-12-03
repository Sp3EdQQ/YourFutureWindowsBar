//! Port of `src/widgets/builtin/hardware/` (rings, top, network, storage, temperature): the hardware
//! widgets. A CPU core temperature is left out: Windows has no public API for it without a driver;
//! "Temperatura" uses the GPU (D3DKMT) and the ACPI thermal zones.
//! The battery faces are in hardware/battery.rs.

mod battery;
mod devices;

use serde_json::Value;

use crate::menu::MenuItem;
use crate::native::desktop::open_quick_settings;
use crate::services::gpu_usage::{gpu_poller, gpu_usage};
use crate::services::hardware_perf::{
    TopProcess, format_bytes, format_rate, network, network_poller, pl_number, process_poller, processes, storage,
    storage_poller,
};
use crate::services::icons::icon_for;
use crate::services::system::{system, system_poller};
use crate::services::thermal::{GpuTemperature, Hottest, gpu_thermal, hottest_sensor, thermal, zone_thermal};
use crate::services::windows::launch;
use crate::theme::{device_px, ui};
use crate::ui::svg::{LineCap, LineJoin, Svg, circle, path, polyline};
use crate::ui::{Align, Easing, El, Fit, Justify, Length, Prop, Sides, TextAlign, column, image, row, svg, text, view};
use crate::widgets::ui::{Tile, compact_view, meter, sparkline};
use crate::widgets::{Category, Ctx, Definition, Meta, define};

pub const AMBER: &str = ui::ORANGE;

/// Load colour: green, amber from 65 %, red from 85 % (as the "CPU i RAM" tile).
pub fn load_tone(v: f64) -> &'static str {
    if v >= 85.0 {
        ui::DANGER
    } else if v >= 65.0 {
        AMBER
    } else {
        ui::GREEN
    }
}

/// SVG arc path of `fraction` of a circle, clockwise from 12 o'clock.
fn arc_path(cx: f32, cy: f32, r: f32, fraction: f32) -> String {
    let a = fraction * std::f32::consts::TAU;
    let (x, y) = (cx + r * a.sin(), cy - r * a.cos());
    format!(
        "M {cx} {} A {r} {r} 0 {} 1 {x:.2} {y:.2}",
        cy - r,
        if fraction > 0.5 { 1 } else { 0 }
    )
}

/// A progress ring with optional content centred inside.
pub fn ring(value: f64, color: &str, size: Option<f32>, stroke: Option<f32>, content: Option<El>) -> El {
    let size = size.unwrap_or(ui::tile::control() as f32);
    let stroke = stroke.unwrap_or(3.0);
    let r = (size - stroke) / 2.0;
    let c = size / 2.0;
    let f = value.clamp(0.0, 1.0) as f32;
    let mut s = Svg::with_box([0.0, 0.0, size, size])
        .shape(circle(c, c, r).fill("none").stroke(ui::TRACK).stroke_width(stroke));
    if f >= 0.999 {
        s = s.shape(circle(c, c, r).fill("none").stroke(color).stroke_width(stroke));
    } else if f > 0.005 {
        s = s.shape(
            path(&arc_path(c, c, r, f))
                .fill("none")
                .stroke(color)
                .stroke_width(stroke)
                .cap(LineCap::Round),
        );
    }
    let mut out = view()
        .s(|st| st.relative().w(size).h(size).shrink(0))
        .child(svg(s, size, size));
    if let Some(content) = content {
        out = out.child(
            view()
                .s(|st| {
                    st.absolute()
                        .left(0)
                        .top(0)
                        .w(size)
                        .h(size)
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(content),
        );
    }
    out
}

/// Label above, value below: the two text lines of a metric tile.
pub fn metric(label: &str, value: String, color: Option<&str>, width: Option<f32>) -> El {
    let l = ui::tile::lines();
    let color = color.unwrap_or(ui::TEXT).to_string();
    let mut col = column().s(|s| s.justify(Justify::Center).gap(l.gap).shrink(0));
    if let Some(w) = width {
        col = col.s(|s| s.w(w));
    }
    col.child(text(label.to_string()).s(|s| {
        s.font_size(l.secondary - 1.0)
            .weight(600)
            .fg(ui::MUTED)
            .line_height(l.line_height)
    }))
    .child(text(value).s(move |s| {
        s.font_size(l.primary)
            .weight(700)
            .fg(color.as_str())
            .tabular()
            .line_height(l.line_height)
    }))
}

fn task_manager() {
    launch("taskmgr.exe");
}

fn perf_menu() -> Vec<Vec<MenuItem>> {
    vec![vec![
        MenuItem::new("Menedżer zadań", task_manager).icon("info"),
        MenuItem::new("Monitor zasobów", || launch("resmon.exe")).icon("search"),
    ]]
}

fn is_preview(ctx: &Ctx) -> bool {
    ctx.instance_id().starts_with("preview:")
}

// ---------------------------------------------------------------- rings

fn ring_tile(
    ctx: &Ctx,
    preview: bool,
    label: &str,
    percent: u32,
    detail: String,
    tip: impl Fn() -> Vec<String> + 'static,
) -> El {
    let tone = load_tone(percent as f64);
    Tile::new()
        .lead_round()
        .on_click(task_manager)
        .preview(preview)
        .tip(&format!("tip:{}", ctx.instance_id()), tip)
        .child(ring(
            percent as f64 / 100.0,
            tone,
            None,
            None,
            Some(text(percent.to_string()).s(|s| s.font_size(9).weight(700).fg(ui::TEXT).tabular())),
        ))
        .child(metric(label, detail, None, None))
        .build()
}

fn cpu_ring() -> Definition {
    define(
        Meta {
            kind: "hardware-cpu-ring",
            name: "Pierścień CPU",
            description: "Użycie procesora w pierścieniu, z wartością pośrodku.",
            category: Category::System,
        },
        |ctx| ctx.hold(system_poller().acquire()),
        |_, ctx, preview| {
            let s = system();
            let cpu = if preview && s.cpu_history.is_empty() { 23 } else { s.cpu };
            let tip = || {
                vec![
                    format!("Procesor: {}% użycia (wszystkie rdzenie)", system().cpu),
                    "Kliknięcie: Menedżer zadań".into(),
                ]
            };
            ring_tile(ctx, preview, "CPU", cpu, format!("{cpu}%"), tip)
        },
    )
    .menu(|_: &(), _| perf_menu())
}

fn gb(n: f64) -> String {
    pl_number(n, 1)
}

fn ram_ring() -> Definition {
    define(
        Meta {
            kind: "hardware-ram-ring",
            name: "Pierścień RAM",
            description: "Użyta pamięć w pierścieniu, z GB użytymi i łącznie.",
            category: Category::System,
        },
        |ctx| ctx.hold(system_poller().acquire()),
        |_, ctx, preview| {
            let s = system();
            let demo = preview && s.ram_total_gb == 0.0;
            let (load, used, total) = if demo {
                (58, 9.3, 16.0)
            } else {
                (s.ram, s.ram_used_gb, s.ram_total_gb)
            };
            let tip = || {
                let s = system();
                vec![
                    format!(
                        "Pamięć: {} z {} GB w użyciu ({}%)",
                        gb(s.ram_used_gb),
                        gb(s.ram_total_gb),
                        s.ram
                    ),
                    "Kliknięcie: Menedżer zadań".into(),
                ]
            };
            ring_tile(
                ctx,
                preview,
                "RAM",
                load,
                format!("{}/{} GB", gb(used), total.round()),
                tip,
            )
        },
    )
    .menu(|_: &(), _| perf_menu())
}

fn gpu_ring() -> Definition {
    define(
        Meta {
            kind: "hardware-gpu-ring",
            name: "Pierścień GPU",
            description: "Użycie procesora GPU w pierścieniu: najbardziej obciążony aparat GPU, tak jak w Menedżerze zadań.",
            category: Category::System,
        },
        |ctx| ctx.hold(gpu_poller()),
        |_, ctx, preview| {
            let g = gpu_usage();
            let percent = if preview && !g.ready { 12 } else { g.percent };
            let tip = move || {
                let g = gpu_usage();
                let mut lines = vec![format!(
                    "Procesor GPU: {}% użycia (najbardziej obciążony aparat)",
                    if preview && !g.ready { 12 } else { g.percent }
                )];
                // The names are known from the kernel statistics only; the PDH fallback has none.
                if g.gpus.len() > 1 || g.gpus.first().is_some_and(|(n, _)| n != "GPU") {
                    lines.extend(g.gpus.iter().map(|(name, p)| format!("{name}: {p}%")));
                }
                lines.push("Kliknięcie: Menedżer zadań".into());
                lines
            };
            ring_tile(ctx, preview, "GPU", percent, format!("{percent}%"), tip)
        },
    )
    .menu(|_: &(), _| perf_menu())
    .hidden(|_: &(), ctx| !is_preview(ctx) && gpu_usage().missing)
}

// ---------------------------------------------------------------- top processes

fn demo_cpu() -> Vec<TopProcess> {
    let p = |name: &str, count, value| TopProcess {
        name: name.into(),
        path: String::new(),
        count,
        value,
    };
    vec![p("chrome", 14, 12.4), p("Code", 9, 6.1), p("explorer", 1, 1.8)]
}

fn demo_ram() -> Vec<TopProcess> {
    let p = |name: &str, count, value| TopProcess {
        name: name.into(),
        path: String::new(),
        count,
        value,
    };
    let gib = 1024f64.powi(3);
    let mib = 1024f64.powi(2);
    vec![
        p("chrome", 14, 1.9 * gib),
        p("Code", 9, 812.0 * mib),
        p("Teams", 4, 420.0 * mib),
    ]
}

fn process_icon(item: &TopProcess) -> El {
    let size = device_px(16.0, true) as f32;
    if !item.path.is_empty()
        && let Some(icon) = icon_for(&item.path, size)
    {
        return image(icon, size, size, Fit::Contain).s(|s| s.shrink(0).radius(0));
    }
    let first: String = item
        .name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    view()
        .s(|s| {
            s.w(size)
                .h(size)
                .radius(4)
                .bg(ui::TRACK)
                .align(Align::Center)
                .justify(Justify::Center)
                .shrink(0)
        })
        .child(text(first).s(|s| s.font_size(9).weight(700).fg(ui::MUTED)))
}

fn entry(item: &TopProcess, value: String, color: &str) -> El {
    let color = color.to_string();
    row()
        .key(item.name.clone())
        .s(|s| s.align(Align::Center).gap(5).w(76).shrink(0))
        .child(process_icon(item))
        .child(
            column()
                .s(|s| s.gap(0).flex(1).min_w(0))
                .child(
                    text(item.name.clone()).s(|s| s.font_size(10).weight(600).fg(ui::TEXT).nowrap().clip().ellipsis()),
                )
                .child(text(value).s(move |s| s.font_size(10).weight(700).fg(color.as_str()).tabular().nowrap())),
        )
}

fn pct_text(v: f64) -> String {
    format!("{}%", pl_number(v, if v < 10.0 { 1 } else { 0 }))
}

fn top_definition(kind: &'static str, name: &'static str, description: &'static str, ram: bool) -> Definition {
    define(
        Meta {
            kind,
            name,
            description,
            category: Category::System,
        },
        |ctx| ctx.hold(process_poller()),
        move |_, _, preview| {
            let p = processes();
            let list = if ram {
                if preview && p.top_ram.is_empty() {
                    demo_ram()
                } else {
                    p.top_ram
                }
            } else if preview && !p.ready {
                demo_cpu()
            } else {
                p.top_cpu
            };
            let entries = list.iter().map(|p| {
                if ram {
                    entry(
                        p,
                        format_bytes(p.value, if p.value >= 1024f64.powi(3) { 1 } else { 0 }),
                        ui::TEXT,
                    )
                } else {
                    entry(p, pct_text(p.value), load_tone(p.value))
                }
            });
            Tile::new()
                .width(256)
                .padding(Sides::x(10.0))
                .gap(6)
                .on_click(task_manager)
                .preview(preview)
                .children(entries)
                .build()
        },
    )
    .menu(|_: &(), _| perf_menu())
}

// ---------------------------------------------------------------- network

const DOWN: &str = ui::BLUE;
const UP: &str = "#bf5af2";

fn demo_down() -> Vec<f64> {
    [
        2., 3., 2.5, 6., 9., 7., 12., 10., 8., 14., 18., 15., 11., 9., 13., 20., 24., 19., 16., 12., 10., 14., 17.,
        21., 18., 15., 22., 26., 23., 20.,
    ]
    .iter()
    .map(|v| v * 120_000.0)
    .collect()
}

fn demo_up() -> Vec<f64> {
    [
        1., 1.2, 0.8, 1.5, 2., 1.6, 2.4, 2., 1.8, 2.6, 3., 2.2, 1.9, 1.7, 2.1, 3.2, 3.6, 2.8, 2.4, 2., 1.9, 2.3, 2.7,
        3.1, 2.6, 2.2, 3.3, 3.8, 3.1, 2.9,
    ]
    .iter()
    .map(|v| v * 60_000.0)
    .collect()
}

/// Download (filled) and upload (line) on one scale, from zero, as Task Manager's adapter graph.
fn chart(down: &[f64], up: &[f64], width: f32, height: f32) -> El {
    if down.len().max(up.len()) < 2 {
        return view().s(|s| s.w(width).h(height));
    }
    let max = down.iter().chain(up).fold(1.0f64, |m, &v| m.max(v)) * 1.1;
    let pt = |v: f64, i: usize, len: usize| {
        let x = i as f32 / (len - 1) as f32 * width;
        let y = height - 1.0 - (v / max) as f32 * (height - 2.0);
        (x, y)
    };
    let line = |vs: &[f64]| {
        vs.iter()
            .enumerate()
            .map(|(i, &v)| {
                let (x, y) = pt(v, i, vs.len());
                format!("{x:.1},{y:.1}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut s = Svg::with_box([0.0, 0.0, width, height]);
    if down.len() > 1 {
        let pts: Vec<String> = down
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let (x, y) = pt(v, i, down.len());
                format!("{x:.1} {y:.1}")
            })
            .collect();
        s = s
            .shape(
                path(&format!("M 0 {height} L {} L {width} {height} Z", pts.join(" L ")))
                    .fill(DOWN)
                    .fill_opacity(0.22),
            )
            .shape(
                polyline(&line(down))
                    .fill("none")
                    .stroke(DOWN)
                    .stroke_width(1.4)
                    .join(LineJoin::Round),
            );
    }
    if up.len() > 1 {
        s = s.shape(
            polyline(&line(up))
                .fill("none")
                .stroke(UP)
                .stroke_width(1.4)
                .join(LineJoin::Round),
        );
    }
    svg(s, width, height)
}

fn rate(arrow: &str, color: &str, value: f64) -> El {
    let color = color.to_string();
    row()
        .s(|s| s.align(Align::Center).gap(3))
        .child(text(arrow.to_string()).s(move |s| s.font_size(10).weight(800).fg(color.as_str())))
        .child(text(format_rate(value)).s(|s| s.font_size(10).weight(600).fg(ui::TEXT).tabular().nowrap()))
}

fn network_speed() -> Definition {
    define(
        Meta {
            kind: "hardware-network",
            name: "Sieć",
            description: "Prędkość pobierania i wysyłania na żywo z wykresem, suma podłączonych fizycznych kart sieciowych.",
            category: Category::System,
        },
        |ctx| ctx.hold(network_poller()),
        |_, _, preview| {
            let n = network();
            let demo = preview && !n.ready;
            let (down, up) = if demo { (demo_down(), demo_up()) } else { (n.down_history.clone(), n.up_history.clone()) };
            let h = (ui::tile::height() - 14.0).max(16.0) as f32;
            let (d, u) = if demo { (*down.last().unwrap_or(&0.0), *up.last().unwrap_or(&0.0)) } else { (n.down, n.up) };
            Tile::new()
                .width(176)
                .padding(Sides::x(10.0))
                .gap(8)
                .on_click(open_quick_settings)
                .preview(preview)
                .child(chart(&down, &up, 64.0, h))
                .child(column().s(|s| s.gap(1).flex(1)).child(rate("↓", DOWN, d)).child(rate("↑", UP, u)))
                .build()
        },
    )
    .menu(|_: &(), _| {
        vec![vec![
            MenuItem::new("Menedżer zadań", task_manager).icon("info"),
            MenuItem::new("Sieć i Internet", || launch("ms-settings:network")).icon("settings"),
            MenuItem::new("Użycie danych", || launch("ms-settings:datausage")).icon("settings"),
        ]]
    })
}

// ---------------------------------------------------------------- storage

fn storage_space() -> Definition {
    define(
        Meta {
            kind: "hardware-storage",
            name: "Magazyn",
            description: "Wolne miejsce na dysku systemowym z paskiem zajętości. Kliknięcie otwiera Czujnik pamięci.",
            category: Category::System,
        },
        |ctx| ctx.hold(storage_poller()),
        |_, ctx, preview| {
            let st = storage();
            let gib = 1024f64.powi(3);
            let (total, free) = if st.ready {
                (st.total as f64, st.free as f64)
            } else {
                (512.0 * gib, 148.0 * gib)
            };
            let used = if total > 0.0 { 1.0 - free / total } else { 0.0 };
            let tone = if used >= 0.9 {
                ui::DANGER
            } else if used >= 0.8 {
                AMBER
            } else {
                ui::BLUE
            };
            let drive = st.root.trim_end_matches('\\').to_string();
            let l = ui::tile::lines();
            let d2 = drive.clone();
            let tip = move || {
                vec![
                    format!(
                        "Dysk {d2}: {} wolne z {}",
                        format_bytes(free, 0),
                        format_bytes(total, 0)
                    ),
                    format!("{}% zajęte", (used * 100.0).round()),
                    "Kliknięcie: ustawienia magazynu".into(),
                ]
            };
            Tile::new()
                .width(132)
                .on_click(|| launch("ms-settings:storagesense"))
                .preview(preview)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .child(
                    column()
                        .s(|s| s.justify(Justify::Center).gap(l.gap + 3.0).flex(1))
                        .child(
                            row()
                                .s(|s| s.align(Align::Center).gap(4))
                                .child(text(drive).s(|s| {
                                    s.font_size(l.secondary)
                                        .weight(600)
                                        .fg(ui::MUTED)
                                        .line_height(l.line_height)
                                }))
                                .child(text(format!("{} wolne", format_bytes(free, 0))).s(|s| {
                                    s.font_size(l.primary)
                                        .weight(700)
                                        .fg(ui::TEXT)
                                        .tabular()
                                        .line_height(l.line_height)
                                        .flex(1)
                                        .text_align(TextAlign::End)
                                        .nowrap()
                                })),
                        )
                        .child(meter(used, 110.0, Some(tone), None)),
                )
                .build()
        },
    )
    .menu(|_: &(), _| {
        let root = storage().root;
        vec![vec![
            MenuItem::new("Czujnik pamięci", || launch("ms-settings:storagesense")).icon("settings"),
            MenuItem::new("Otwórz dysk", move || launch(&root)).icon("search"),
            MenuItem::new("Oczyszczanie dysku", || launch("cleanmgr.exe")).icon("settings"),
        ]]
    })
}

// ---------------------------------------------------------------- temperatures

/// Temperature colour: green, amber from 70 °C (or the driver's warning level), red from 85 °C.
fn heat_tone(celsius: f64, warning_c: f64) -> &'static str {
    let hot = if warning_c > 0.0 { warning_c.min(85.0) } else { 85.0 };
    if celsius >= hot {
        ui::DANGER
    } else if celsius >= 70.0 {
        AMBER
    } else {
        ui::GREEN
    }
}

fn degrees(celsius: f64) -> String {
    format!("{}°", celsius.round())
}

/// Open ring (270°, gap at the bottom) filled clockwise from its lower-left end, like a gauge.
fn arc_gauge(value: f64, color: &str, size: f32, content: El) -> El {
    let stroke = (size / 9.0).round().max(3.0);
    let r = (size - stroke) / 2.0;
    let c = size / 2.0;
    let start = 0.75 * std::f32::consts::PI;
    let sweep = 1.5 * std::f32::consts::PI;
    let at = |a: f32| format!("{:.2} {:.2}", c + r * a.cos(), c + r * a.sin());
    let arc = |from: f32, to: f32| {
        format!(
            "M {} A {r} {r} 0 {} 1 {}",
            at(from),
            if to - from > std::f32::consts::PI { 1 } else { 0 },
            at(to)
        )
    };
    let f = value.clamp(0.0, 1.0) as f32;
    let mut s = Svg::with_box([0.0, 0.0, size, size]).shape(
        path(&arc(start, start + sweep))
            .fill("none")
            .stroke(ui::TRACK)
            .stroke_width(stroke)
            .cap(LineCap::Round),
    );
    if f > 0.005 {
        s = s.shape(
            path(&arc(start, start + sweep * f))
                .fill("none")
                .stroke(color)
                .stroke_width(stroke)
                .cap(LineCap::Round),
        );
    }
    view()
        .s(|st| st.relative().w(size).h(size).shrink(0))
        .child(svg(s, size, size))
        .child(
            view()
                .s(|st| {
                    st.absolute()
                        .left(0)
                        .top(0)
                        .w(size)
                        .h(size)
                        .align(Align::Center)
                        .justify(Justify::Center)
                })
                .child(content),
        )
}

/// A load on one line: label, a thin bar that grows with it, the percentage.
fn load_bar(label: &str, value: f64) -> El {
    let v = value.clamp(0.0, 100.0);
    row()
        .s(|s| s.align(Align::Center).gap(6).h(13))
        .child(text(label.to_string()).s(|s| s.font_size(10).weight(600).fg(ui::MUTED).w(24).line_height(1.0)))
        .child(
            view()
                .s(|s| s.flex(1).min_w(0).h(4).radius(2).bg(ui::TRACK))
                .child(view().s(|s| {
                    s.w(Length::Pct(v.max(4.0) as f32))
                        .h(4)
                        .radius(2)
                        .bg(ui::BLUE)
                        .transition(Prop::Width, 400.0, Easing::EaseOut)
                })),
        )
        .child(text(format!("{}%", v.round())).s(|s| {
            s.font_size(10)
                .weight(700)
                .fg(ui::TEXT)
                .tabular()
                .w(28)
                .text_align(TextAlign::End)
                .line_height(1.0)
        }))
}

fn temperature() -> Definition {
    define(
        Meta {
            kind: "hardware-temperature",
            name: "Temperatura",
            description: "Najcieplejszy czujnik, który podaje Windows (GPU albo strefa termiczna ACPI), z użyciem CPU i RAM.",
            category: Category::System,
        },
        |ctx| {
            // The gallery shows demo values: no sensor is opened there.
            if !is_preview(ctx) {
                ctx.hold(gpu_thermal());
                ctx.hold(zone_thermal());
                ctx.hold(system_poller().acquire());
            }
        },
        |_, ctx, preview| {
            let live = hottest_sensor();
            let demo = preview && live.is_none();
            let Some(hot) = live.or_else(|| {
                preview.then_some(Hottest {
                    celsius: 62.0,
                    source: "GPU",
                    max_c: 100.0,
                })
            }) else {
                return Tile::new().width(64).build();
            };
            let s = system();
            let (cpu, ram) = if demo { (23, 58) } else { (s.cpu, s.ram) };
            let tone = heat_tone(hot.celsius, 0.0);
            let size = (ui::tile::height() - 6.0) as f32;
            let h2 = hot.clone();
            let tip = move || {
                vec![
                    format!(
                        "Najcieplejszy czujnik: {}C (maks. {}C)",
                        degrees(h2.celsius),
                        degrees(h2.max_c)
                    ),
                    format!("Procesor {cpu}% · Pamięć {ram}% w użyciu"),
                    "Kliknięcie: Menedżer zadań".into(),
                ]
            };
            let mut t = Tile::new()
                .lead_round()
                .gap(8)
                .on_click(task_manager)
                .preview(preview)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .child(arc_gauge(
                    hot.celsius / hot.max_c,
                    tone,
                    size,
                    text(degrees(hot.celsius)).s(|s| {
                        s.font_size((size * 0.3).round())
                            .weight(700)
                            .fg(ui::TEXT)
                            .tabular()
                            .line_height(1.0)
                    }),
                ));
            // Compact: the ring alone; the loads stay in the hover tip.
            if !compact_view(preview) {
                t = t.child(
                    column()
                        .s(|s| s.justify(Justify::Center).gap(ui::tile::lines().gap + 2.0).w(112))
                        .child(load_bar("CPU", cpu as f64))
                        .child(load_bar("RAM", ram as f64)),
                );
            }
            t.build()
        },
    )
    .menu(|_: &(), _| vec![vec![MenuItem::new("Menedżer zadań", task_manager).icon("info")]])
    .hidden(|_: &(), ctx| !is_preview(ctx) && hottest_sensor().is_none())
}

fn gpu_temperature() -> Definition {
    define(
        Meta {
            kind: "hardware-gpu-temperature",
            name: "Temperatura GPU",
            description: "Temperatura GPU tak, jak pokazuje ją Menedżer zadań, z historią i wentylatorem, gdy sterownik je podaje.",
            category: Category::System,
        },
        |ctx| {
            if !is_preview(ctx) {
                ctx.hold(gpu_thermal());
            }
        },
        |_, ctx, preview| {
            let t = thermal();
            let live = t.gpus.first().cloned();
            let demo = GpuTemperature { name: "GPU".into(), celsius: 58.0, warning_c: 0.0, max_c: 89.0, fan_rpm: Some(1450) };
            let Some(gpu) = live.clone().or_else(|| preview.then_some(demo)) else {
                return Tile::new().width(64).build();
            };
            let history = if live.is_some() { t.gpu_history } else { vec![52., 53., 55., 54., 57., 59., 58., 60., 58., 57., 58.] };
            let tone = heat_tone(gpu.celsius, gpu.warning_c);
            // The fan is not a heat reading: it goes on the label line.
            let fan = gpu.fan_rpm.map(|f| format!(" · {} obr./min", pl_number(f as f64, 0))).unwrap_or_default();
            let celsius = format!("{} °C", pl_number(gpu.celsius, 0));
            let g2 = gpu.clone();
            let c2 = celsius.clone();
            let tip = move || {
                vec![
                    format!("{}: {c2}{}", g2.name, if g2.max_c > 0.0 { format!(" (maks. {} °C)", g2.max_c) } else { String::new() }),
                    g2.fan_rpm.map(|f| format!("Wentylator: {} obr./min", pl_number(f as f64, 0))).unwrap_or_default(),
                    "Wykres: ostatnie minuty".into(),
                    "Kliknięcie: Menedżer zadań".into(),
                ]
            };
            let spark_h = (ui::tile::height() - 16.0).round().clamp(14.0, 24.0) as f32;
            Tile::new()
                .on_click(task_manager)
                .preview(preview)
                .tip(&format!("tip:{}", ctx.instance_id()), tip)
                .child(metric(&format!("GPU{fan}"), celsius, Some(tone), None))
                .child(view().s(|s| s.shrink(0)).child(sparkline(&history, 44.0, spark_h, tone)))
                .build()
        },
    )
    .menu(|_: &(), _| vec![vec![MenuItem::new("Menedżer zadań", task_manager).icon("info")]])
    .hidden(|_: &(), ctx| !is_preview(ctx) && thermal().gpus.is_empty())
}

/// The hardware widgets ported so far, in the gallery's order.
pub fn definitions() -> Vec<Definition> {
    let _ = Value::Null;
    vec![
        cpu_ring(),
        ram_ring(),
        gpu_ring(),
        network_speed(),
        storage_space(),
        top_definition(
            "hardware-top-cpu",
            "Top CPU",
            "3 programy, które teraz najbardziej obciążają procesor, zgrupowane według pliku wykonywalnego. Kliknięcie otwiera Menedżer zadań.",
            false,
        ),
        top_definition(
            "hardware-top-ram",
            "Top RAM",
            "3 programy z największą pamięcią (prywatny zestaw roboczy), zgrupowane według pliku wykonywalnego jak w Menedżerze zadań.",
            true,
        ),
        temperature(),
        gpu_temperature(),
    ]
    .into_iter()
    .chain(battery::definitions())
    .chain([devices::definition()])
    .collect()
}
