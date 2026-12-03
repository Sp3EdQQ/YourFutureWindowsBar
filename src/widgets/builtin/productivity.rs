//! Port of `src/widgets/builtin/productivity/` (shared, tasks, pomodoro, timer, stopwatch, todos,
//! notes, day/month/year progress): focus timers, tasks, notes and time progress. The timers move
//! on the shared clock only when the value they show changes. Notes are edited in the gallery's
//! widget settings (their text field); tasks and routines in the to-do panel over their tile
//! (menu::todo_flyout), their model is services::todos.

use std::f64::consts::PI;
use std::rc::Rc;

use serde_json::{Map, Value, json};
use windows::Win32::Foundation::SYSTEMTIME;

use crate::config::on_config_saved;
use crate::dock::open_widget_settings;
use crate::menu::todo_flyout::{open_for, open_todo_flyout, toggle_todo_flyout};
use crate::menu::{Menu, MenuItem, show_dock_menu};
use crate::native::locale_format::format_time;
use crate::native::productivity_sound::{Sound, system_sound};
use crate::rt;
use crate::services::clock::local::{from_local, local_time};
use crate::services::clock::{ClockUnit, every, now_ms, on_clock};
use crate::services::todos::{self as todo, Day, Item, Routine, Task};
use crate::services::windows::launch;
use crate::theme::ui;
use crate::ui::store::Store;
use crate::ui::svg::{LineCap, LineJoin, Svg, circle, path};
use crate::ui::{Align, Dir, El, Sides, column, row, svg, text, view};
use crate::util::{js_to_fixed, plural_pl};
use crate::widgets::builtin::launcher::glyph as boxed_glyph;
use crate::widgets::ui::{Tile, glyphs, meter, round_button};
use crate::widgets::{Category, Ctx, Definition, Meta, Setting, SettingKind, define};

// ---------------------------------------------------------------- shared

fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

/// m:ss, or h:mm:ss from an hour on.
pub fn clock(ms: f64) -> String {
    let total = (ms / 1000.0).ceil().max(0.0) as i64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Stopwatch format with tenths: m:ss,d (h:mm:ss,d from an hour on), the decimal comma of pl-PL.
pub fn clock_tenths(ms: f64) -> String {
    let t = (ms / 100.0).floor().max(0.0) as i64;
    let tenth = t % 10;
    let sec = t / 10;
    let (h, m, s) = (sec / 3600, (sec % 3600) / 60, sec % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02},{tenth}")
    } else {
        format!("{m}:{s:02},{tenth}")
    }
}

/// A progress ring (track + arc from 12 o'clock), drawn with straight segments.
fn progress_ring(value: f64, size: f32, color: &str, label: Option<String>) -> El {
    let w = 3.0f32;
    let r = ((size - w) / 2.0) as f64;
    let c = (size / 2.0) as f64;
    let v = clamp01(value);
    let steps = ((v * 64.0).ceil() as usize).max(2);
    let pts: Vec<String> = (0..=steps)
        .map(|i| {
            let a = -PI / 2.0 + (i as f64 / steps as f64) * v * PI * 2.0;
            format!(
                "{} {}",
                js_to_fixed(c + r * a.cos(), 2),
                js_to_fixed(c + r * a.sin(), 2)
            )
        })
        .collect();
    let mut shape = Svg::with_box([0.0, 0.0, size, size]).shape(
        circle(c as f32, c as f32, r as f32)
            .fill("none")
            .stroke(ui::TRACK)
            .stroke_width(w),
    );
    if v > 0.001 {
        shape = shape.shape(
            path(&format!("M {}", pts.join(" L ")))
                .fill("none")
                .stroke(color)
                .stroke_width(w)
                .cap(LineCap::Round)
                .join(LineJoin::Round),
        );
    }
    let mut out = view()
        .s(|s| {
            s.w(size)
                .h(size)
                .shrink(0)
                .align(Align::Center)
                .justify(crate::ui::Justify::Center)
        })
        .child(view().s(|s| s.absolute().left(0).top(0)).child(svg(shape, size, size)));
    if let Some(label) = label.filter(|l| !l.is_empty()) {
        let font = (size * 0.3).round().max(8.0);
        out = out.child(text(label).s(move |s| s.font_size(font).weight(700).fg(ui::TEXT).tabular()));
    }
    out
}

pub const FLASH_MS: f64 = 10_000.0;

/// Ends a countdown: the Windows sound-scheme beep (if enabled) and a flashing tile.
fn ring_end(flash_until: &mut f64, sound: bool) {
    *flash_until = now_ms() + FLASH_MS;
    if sound {
        system_sound(Sound::Asterisk);
    }
}

/// The tile background while it flashes (alternating every half second), else None.
fn flash_background(now: f64, flash_until: f64) -> Option<&'static str> {
    if now >= flash_until {
        return None;
    }
    Some(if (now / 500.0).floor() as i64 % 2 != 0 {
        "#5a3a12"
    } else {
        "#3a2a12"
    })
}

fn minute_options(values: &[u32]) -> Vec<(String, String)> {
    values.iter().map(|v| (v.to_string(), format!("{v} min"))).collect()
}

fn choice(key: &'static str, label: &str, options: Vec<(String, String)>) -> Setting {
    Setting {
        key,
        label: label.into(),
        description: None,
        kind: SettingKind::Choice(options),
        when: None,
    }
}

/// The options of the caption-over-value lines.
#[derive(Default)]
struct StackStyle {
    label_color: Option<&'static str>,
    value_color: Option<&'static str>,
    value_weight: Option<u16>,
    value_size: Option<f32>,
    /// Plain text (a note, a task) rather than figures.
    text_value: bool,
}

/// A caption over a value, the two text lines of the productivity tiles. Sized from the tile so
/// both fit without clipping at every bar height (the 40 px bar's 28 px tile included): the 48 px
/// bar keeps the 10/15 px pair, a short tile shrinks the value and tightens the lines.
fn stack(label: &str, value: &str, o: StackStyle) -> El {
    let h = ui::tile::height();
    let short = h < 32.0;
    let big = o.value_size.unwrap_or(if short {
        13.0
    } else if h >= 46.0 {
        16.0
    } else {
        15.0
    });
    let small = if short { 9.0 } else { 10.0 };
    column()
        .s(|s| s.flex(1).min_w(0).gap(0).justify(crate::ui::Justify::Center))
        .child(text(label.to_string()).s(|s| {
            s.font_size(small)
                .weight(600)
                .fg(o.label_color.unwrap_or(ui::MUTED))
                .line_height(1.15)
                .nowrap()
                .clip()
                .ellipsis()
        }))
        .child(text(value.to_string()).s(|s| {
            let s = s
                .font_size(big)
                .weight(o.value_weight.unwrap_or(700))
                .fg(o.value_color.unwrap_or(ui::TEXT))
                .line_height(1.15)
                .nowrap()
                .clip()
                .ellipsis();
            if o.text_value { s } else { s.tabular() }
        }))
}

/// The wall clock `ms` from now, in Windows' short time format ("15:42").
fn ends_at(ms: f64) -> String {
    format_time(now_ms() + ms.max(0.0), false, false)
}

/// The side of the round buttons inside a productivity tile: 22 px, 26 px on tall bars.
fn button_size() -> f32 {
    let h = ui::tile::height() as f32;
    (if h >= 46.0 { 26.0f32 } else { 22.0 }).min(h - 6.0)
}

/// Text sizes of a note or task line, by tile height.
fn line_size() -> f32 {
    let h = ui::tile::height();
    if h < 32.0 {
        11.0
    } else if h >= 46.0 {
        13.0
    } else {
        12.0
    }
}

/// When a countdown's face changes next: the next whole second while it counts (its end even
/// behind a full-screen app), each half-second frame of the end flash; None when idle.
fn countdown_wake(running: bool, ends: f64, shown: f64, flash_until: f64, now: f64, covered: bool) -> Option<f64> {
    let left = ends - now;
    if running {
        return Some(if covered || left <= 0.0 {
            ends
        } else {
            let rest = left % 1000.0;
            now + if rest == 0.0 { 1000.0 } else { rest }
        });
    }
    if shown < flash_until {
        return if covered {
            None
        } else {
            Some(((now / 500.0).floor() * 500.0 + 500.0).min(flash_until))
        };
    }
    None
}

/// While counting, the shown second; while flashing, each frame and its end.
fn countdown_redraw(running: bool, ends: f64, shown: &mut f64, flash_until: f64, now: f64) {
    if running {
        if ((ends - now) / 1000.0).ceil() != ((ends - *shown) / 1000.0).ceil() {
            *shown = now;
        }
    } else if *shown < flash_until {
        *shown = now;
    }
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn tip_id(ctx: &Ctx) -> String {
    format!("tip:{}", ctx.instance_id())
}

/// `Number(config[key]) || fallback`.
fn number_or(ctx: &Ctx, key: &str, fallback: f64) -> f64 {
    let v = ctx.get_f64(key, f64::NAN);
    if v.is_nan() || v == 0.0 { fallback } else { v }
}

type Action = Rc<dyn Fn()>;

fn run(a: &Action) -> impl Fn() + 'static {
    let a = a.clone();
    move || a()
}

// ---------------------------------------------------------------- notes (tasks.ts)

/// Notes live in one text option, separated by ";": the gallery's text field is one line.
pub fn parse_notes(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------- pomodoro

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Focus,
    Short,
    Long,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Phase::Focus => "Skupienie",
            Phase::Short => "Przerwa",
            Phase::Long => "Długa przerwa",
        }
    }
    fn color(self) -> &'static str {
        match self {
            Phase::Focus => ui::DANGER,
            Phase::Short => ui::GREEN,
            Phase::Long => ui::BLUE,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Phase::Focus => "focus",
            Phase::Short => "short",
            Phase::Long => "long",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Pomo {
    phase: Phase,
    running: bool,
    ends_at: f64,
    left: f64,
    total: f64,
    round: u32,
    now: f64,
    flash_until: f64,
}

struct Pomodoro {
    s: Store<Pomo>,
    toggle: Action,
    skip: Action,
    reset: Action,
}

fn phase_ms(ctx: &Ctx, phase: Phase) -> f64 {
    number_or(ctx, phase.key(), 1.0).max(1.0) * 60_000.0
}

fn pomo_start(p: &mut Pomo) {
    p.ends_at = now_ms() + p.left;
    p.running = true;
}

fn pomo_pause(p: &mut Pomo) {
    p.left = (p.ends_at - now_ms()).max(0.0);
    p.running = false;
}

fn pomo_next(p: &mut Pomo, ctx: &Ctx, finished: bool) {
    if p.phase == Phase::Focus {
        p.round += 1;
        let every = number_or(ctx, "rounds", 4.0).max(1.0) as u32;
        p.phase = if p.round.is_multiple_of(every) {
            Phase::Long
        } else {
            Phase::Short
        };
    } else {
        p.phase = Phase::Focus;
    }
    p.total = phase_ms(ctx, p.phase);
    p.left = p.total;
    let keep = if finished { ctx.get_bool("autoStart") } else { p.running };
    p.running = false;
    if keep {
        pomo_start(p);
    }
}

fn pomodoro_setup(ctx: &Ctx) -> Pomodoro {
    let total = phase_ms(ctx, Phase::Focus);
    let s = Store::new(Pomo {
        phase: Phase::Focus,
        running: false,
        ends_at: 0.0,
        left: total,
        total,
        round: 0,
        now: now_ms(),
        flash_until: 0.0,
    });
    // On the shared clock, only when the shown value changes; an idle one wakes nothing.
    let (read, write, c) = (s.clone(), s.clone(), ctx.clone());
    let sub = Rc::new(on_clock(
        Rc::new(move |now, covered| {
            let p = read.get();
            countdown_wake(p.running, p.ends_at, p.now, p.flash_until, now, covered)
        }),
        move |now| {
            write.update_if_changed(|p| {
                if p.running && now >= p.ends_at {
                    ring_end(&mut p.flash_until, c.get_bool("sound"));
                    pomo_next(p, &c, true);
                }
                countdown_redraw(p.running, p.ends_at, &mut p.now, p.flash_until, now);
            })
        },
    ));
    let cancel = sub.clone();
    ctx.on_dispose(move || cancel.cancel());
    // Durations changed in the settings while idle: show the new length.
    let (saved, c) = (s.clone(), ctx.clone());
    ctx.hold(on_config_saved(move || {
        saved.update_if_changed(|p| {
            let ms = phase_ms(&c, p.phase);
            if !p.running && p.left == p.total && p.total != ms {
                p.total = ms;
                p.left = ms;
            }
        })
    }));
    // Each action re-plans the wake (started, paused, cancelled).
    let act = |f: Box<dyn Fn(&mut Pomo)>| -> Action {
        let (s, sub) = (s.clone(), sub.clone());
        Rc::new(move || {
            s.update(|p| f(p));
            sub.update();
        })
    };
    let toggle = act(Box::new(|p| {
        p.flash_until = 0.0;
        if p.running {
            pomo_pause(p)
        } else {
            pomo_start(p)
        }
        p.now = now_ms();
    }));
    let c = ctx.clone();
    let skip = act(Box::new(move |p| {
        p.flash_until = 0.0;
        let was = p.running;
        if was {
            pomo_pause(p);
        }
        p.running = was;
        pomo_next(p, &c, false);
        p.now = now_ms();
    }));
    let c = ctx.clone();
    let reset = act(Box::new(move |p| {
        p.running = false;
        p.flash_until = 0.0;
        p.phase = Phase::Focus;
        p.round = 0;
        p.total = phase_ms(&c, Phase::Focus);
        p.left = p.total;
        p.now = now_ms();
    }));
    Pomodoro { s, toggle, skip, reset }
}

fn pomodoro() -> Definition {
    define(
        Meta {
            kind: "productivity-pomodoro",
            name: "Pomodoro",
            description: "Rundy skupienia i przerwy. Kliknij, aby rozpocząć lub wstrzymać; pomiń fazę przyciskiem lub z menu.",
            category: Category::Productivity,
        },
        pomodoro_setup,
        |st: &Pomodoro, ctx, preview| {
            let p = st.s.get().clone();
            let left = if preview && !p.running {
                17.0 * 60_000.0 + 42_000.0
            } else if p.running {
                p.ends_at - p.now
            } else {
                p.left
            };
            let progress = if p.total != 0.0 { 1.0 - left / p.total } else { 0.0 };
            let size = 30f32.min(ui::tile::control() as f32);
            let round = (p.round % 100) + u32::from(p.phase == Phase::Focus);
            let button = button_size();
            let (s, c) = (st.s.clone(), ctx.clone());
            let label = if p.running || p.left != p.total {
                p.phase.label().to_string()
            } else {
                format!("{} · gotowe", p.phase.label())
            };
            let mut tile = Tile::new()
                .width(if ui::tile::height() >= 46.0 { 160 } else { 150 })
                .on_click(run(&st.toggle))
                .padding(Sides::x(8.0))
                .preview(preview)
                .tip(&tip_id(ctx), move || {
                    let p = s.get().clone();
                    let rest = p.ends_at - now_ms();
                    vec![
                        format!("{} · runda {round} z {}", p.phase.label(), c.get_str("rounds")),
                        if p.running {
                            format!("Zostało {} · koniec o {}", clock(rest), ends_at(rest))
                        } else {
                            format!(
                                "{} · {}",
                                clock(p.left),
                                if p.left == p.total { "gotowe do startu" } else { "wstrzymane" }
                            )
                        },
                        if p.running { "Kliknij, aby wstrzymać" } else { "Kliknij, aby rozpocząć" }.into(),
                    ]
                })
                .child(progress_ring(progress, size, p.phase.color(), Some(round.to_string())))
                .child(stack(&label, &clock(left), StackStyle::default()))
                .child(round_button(
                    Some(button),
                    None,
                    run(&st.skip),
                    glyphs::next((button / 2.0).round(), "#fff"),
                ));
            if let Some(bg) = flash_background(p.now, p.flash_until) {
                tile = tile.background(bg);
            }
            tile.build()
        },
    )
    .config(|| {
        obj(json!({ "focus": "25", "short": "5", "long": "15", "rounds": "4", "autoStart": false, "sound": true }))
    })
    .settings(vec![
        choice("focus", "Skupienie", minute_options(&[15, 20, 25, 30, 45, 50, 60, 90])),
        choice("short", "Przerwa", minute_options(&[3, 5, 10, 15])),
        choice("long", "Długa przerwa", minute_options(&[10, 15, 20, 30])),
        choice(
            "rounds",
            "Długa przerwa co",
            (2..=6usize)
                .map(|n| (n.to_string(), format!("{n} {}", plural_pl(n, "runda", "rundy", "rund"))))
                .collect(),
        ),
        Setting::toggle("autoStart", "Automatycznie rozpoczynaj następną fazę"),
        Setting::toggle("sound", "Dźwięk na koniec fazy"),
    ])
    .menu(|st: &Pomodoro, _| {
        let p = st.s.get().clone();
        vec![vec![
            MenuItem::new(if p.running { "Wstrzymaj" } else { "Rozpocznij" }, run(&st.toggle)).icon(if p.running {
                "pause"
            } else {
                "play"
            }),
            MenuItem::new(
                &format!(
                    "Przejdź do {}",
                    if p.phase == Phase::Focus { "przerwy" } else { "skupienia" }
                ),
                run(&st.skip),
            )
            .icon("skip-forward"),
            MenuItem::new("Zacznij cykl od nowa", run(&st.reset)).icon("skip-back"),
        ]]
    })
}

// ---------------------------------------------------------------- timer

const PRESETS: [u32; 10] = [1, 3, 5, 10, 15, 20, 25, 30, 45, 60];

#[derive(Clone, Debug, PartialEq)]
struct Countdown {
    active: bool,
    running: bool,
    ends_at: f64,
    left: f64,
    total: f64,
    now: f64,
    flash_until: f64,
}

struct Timer {
    s: Store<Countdown>,
    click: Action,
    toggle: Action,
    cancel: Action,
    start_for: Rc<dyn Fn(f64)>,
    add: Rc<dyn Fn(f64)>,
}

fn timer_start_for(p: &mut Countdown, min: f64) {
    p.total = min * 60_000.0;
    p.left = p.total;
    p.ends_at = now_ms() + p.left;
    p.running = true;
    p.active = true;
    p.flash_until = 0.0;
    p.now = now_ms();
}

fn timer_toggle(p: &mut Countdown, preset: f64) {
    if !p.active {
        return timer_start_for(p, preset);
    }
    if p.running {
        p.left = (p.ends_at - now_ms()).max(0.0);
        p.running = false;
    } else {
        p.ends_at = now_ms() + p.left;
        p.running = true;
    }
    p.now = now_ms();
}

fn timer_setup(ctx: &Ctx) -> Timer {
    let s = Store::new(Countdown {
        active: false,
        running: false,
        ends_at: 0.0,
        left: 0.0,
        total: 1.0,
        now: now_ms(),
        flash_until: 0.0,
    });
    let (read, write, c) = (s.clone(), s.clone(), ctx.clone());
    let sub = Rc::new(on_clock(
        Rc::new(move |now, covered| {
            let p = read.get();
            countdown_wake(p.running, p.ends_at, p.now, p.flash_until, now, covered)
        }),
        move |now| {
            write.update_if_changed(|p| {
                if p.running && now >= p.ends_at {
                    p.running = false;
                    p.active = false;
                    p.left = 0.0;
                    ring_end(&mut p.flash_until, c.get_bool("sound"));
                }
                countdown_redraw(p.running, p.ends_at, &mut p.now, p.flash_until, now);
            })
        },
    ));
    let cancel_sub = sub.clone();
    ctx.on_dispose(move || cancel_sub.cancel());
    let preset = {
        let c = ctx.clone();
        move || number_or(&c, "preset", 5.0)
    };
    let act = |f: Box<dyn Fn(&mut Countdown)>| -> Action {
        let (s, sub) = (s.clone(), sub.clone());
        Rc::new(move || {
            s.update(|p| f(p));
            sub.update();
        })
    };
    let act_min = |f: fn(&mut Countdown, f64)| -> Rc<dyn Fn(f64)> {
        let (s, sub) = (s.clone(), sub.clone());
        Rc::new(move |min| {
            s.update(|p| f(p, min));
            sub.update();
        })
    };
    let p1 = preset.clone();
    let click = act(Box::new(move |p| {
        if now_ms() < p.flash_until {
            p.flash_until = 0.0;
            p.now = now_ms();
        } else {
            timer_toggle(p, p1());
        }
    }));
    let toggle = act(Box::new(move |p| timer_toggle(p, preset())));
    let cancel = act(Box::new(|p| {
        p.running = false;
        p.active = false;
        p.flash_until = 0.0;
        p.now = now_ms();
    }));
    let start_for = act_min(timer_start_for);
    let add = act_min(|p, min| {
        if !p.active {
            return timer_start_for(p, min);
        }
        p.total += min * 60_000.0;
        if p.running {
            p.ends_at += min * 60_000.0;
        } else {
            p.left += min * 60_000.0;
        }
        p.now = now_ms();
    });
    Timer {
        s,
        click,
        toggle,
        cancel,
        start_for,
        add,
    }
}

fn timer() -> Definition {
    define(
        Meta {
            kind: "productivity-timer",
            name: "Czasomierz",
            description: "Odliczanie jednym kliknięciem. Inne czasy i +1 min w menu.",
            category: Category::Productivity,
        },
        timer_setup,
        |st: &Timer, ctx, preview| {
            let p = st.s.get().clone();
            let idle = !p.active;
            let preset = number_or(ctx, "preset", 5.0);
            let left = if preview && idle {
                3.0 * 60_000.0 + 12_000.0
            } else if idle {
                preset * 60_000.0
            } else if p.running {
                p.ends_at - p.now
            } else {
                p.left
            };
            let progress = if preview && idle {
                0.36
            } else if idle {
                0.0
            } else {
                1.0 - left / p.total
            };
            let flashing = p.now < p.flash_until;
            let b = button_size();
            let (s, c) = (st.s.clone(), ctx.clone());
            let label = if flashing {
                "Czas minął"
            } else if idle && !preview {
                "Czasomierz"
            } else if p.running || preview {
                "Zostało"
            } else {
                "Wstrzymany"
            };
            let mut tile = Tile::new()
                .width(124)
                .on_click(run(&st.click))
                .preview(preview)
                .tip(&tip_id(ctx), move || {
                    let p = s.get().clone();
                    let preset = number_or(&c, "preset", 5.0);
                    if now_ms() < p.flash_until {
                        return vec!["Czas minął".into(), "Kliknij, aby wyciszyć".into()];
                    }
                    if !p.active {
                        return vec![
                            format!("Czasomierz {preset} min"),
                            "Kliknij, aby rozpocząć · inne czasy w menu".into(),
                        ];
                    }
                    let rest = if p.running { p.ends_at - now_ms() } else { p.left };
                    vec![
                        format!(
                            "Zostało {} z {} ({}% gotowe)",
                            clock(rest),
                            clock(p.total),
                            (clamp01(1.0 - rest / p.total) * 100.0).floor()
                        ),
                        if p.running {
                            format!("Koniec o {}", ends_at(rest))
                        } else {
                            "Wstrzymany".into()
                        },
                        if p.running {
                            "Kliknij, aby wstrzymać"
                        } else {
                            "Kliknij, aby wznowić"
                        }
                        .into(),
                    ]
                })
                .child(progress_ring(
                    if flashing { 1.0 } else { progress },
                    26f32.min(ui::tile::control() as f32),
                    if flashing { ui::ORANGE } else { ui::BLUE },
                    None,
                ))
                .child(stack(
                    label,
                    &if flashing { "0:00".to_string() } else { clock(left) },
                    StackStyle {
                        value_color: Some(if idle && !preview { ui::MUTED } else { ui::TEXT }),
                        ..Default::default()
                    },
                ));
            if p.active {
                let icon = if p.running {
                    glyphs::pause((b * 0.45).round(), "#fff")
                } else {
                    glyphs::play((b * 0.45).round(), "#fff")
                };
                tile = tile.child(round_button(Some(b), None, run(&st.toggle), icon));
            }
            if let Some(bg) = flash_background(p.now, p.flash_until) {
                tile = tile.background(bg);
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "preset": "5", "sound": true })))
    .settings(vec![
        choice("preset", "Czas po kliknięciu", minute_options(&PRESETS)),
        Setting::toggle("sound", "Dźwięk po zakończeniu"),
    ])
    .menu(|st: &Timer, _| {
        let p = st.s.get().clone();
        let mut control = Vec::new();
        if p.active {
            let (add1, add5) = (st.add.clone(), st.add.clone());
            control = vec![
                MenuItem::new(if p.running { "Wstrzymaj" } else { "Wznów" }, run(&st.toggle)).icon(if p.running {
                    "pause"
                } else {
                    "play"
                }),
                MenuItem::new("+1 min", move || add1(1.0)).icon("plus"),
                MenuItem::new("+5 min", move || add5(5.0)).icon("plus"),
                MenuItem::new("Anuluj", run(&st.cancel)).icon("x").danger(),
            ];
        }
        let presets = PRESETS
            .iter()
            .map(|&m| {
                let start = st.start_for.clone();
                MenuItem::new(&format!("Uruchom {m} min"), move || start(m as f64)).icon("play")
            })
            .collect();
        vec![control, presets]
    })
}

// ---------------------------------------------------------------- stopwatch

#[derive(Clone, Debug, PartialEq)]
struct Sw {
    running: bool,
    start_at: f64,
    acc: f64,
    laps: Vec<f64>,
    now: f64,
}

impl Sw {
    fn elapsed(&self) -> f64 {
        self.acc + if self.running { now_ms() - self.start_at } else { 0.0 }
    }
}

struct Stopwatch {
    s: Store<Sw>,
    toggle: Action,
    lap: Action,
    reset: Action,
    show_laps: Action,
}

/// Segoe Fluent Icons glyphs, as the Windows Clock app's stopwatch draws its lap and reset buttons.
fn fluent_text(code: u32, size: f32, color: &str) -> El {
    let ch = char::from_u32(code).map(String::from).unwrap_or_default();
    let color = color.to_string();
    text(ch).s(move |s| {
        s.font_size(size)
            .fg(color.as_str())
            .font(crate::menu::FLUENT_FONT)
            .line_height(1.0)
    })
}

const FLAG: u32 = 0xe7c1;
const REFRESH: u32 = 0xe72c;

fn laps_menu(s: &Store<Sw>) {
    let sw = s.get().clone();
    let n = sw.laps.len();
    let subtitle = if n > 0 {
        format!(
            "{n} {} · łącznie {}",
            plural_pl(n, "okrążenie", "okrążenia", "okrążeń"),
            clock_tenths(sw.elapsed())
        )
    } else {
        "Brak okrążeń".into()
    };
    let mut items: Vec<MenuItem> = sw
        .laps
        .iter()
        .enumerate()
        .map(|(i, &t)| {
            let prev = if i > 0 { sw.laps[i - 1] } else { 0.0 };
            MenuItem::new(
                &format!(
                    "Okrążenie {}   {}   ({})",
                    i + 1,
                    clock_tenths(t - prev),
                    clock_tenths(t)
                ),
                || {},
            )
        })
        .collect();
    items.reverse();
    show_dock_menu(Menu {
        title: "Okrążenia".into(),
        subtitle,
        sections: vec![items],
        ..Default::default()
    });
}

fn stopwatch_setup(ctx: &Ctx) -> Stopwatch {
    let s = Store::new(Sw {
        running: false,
        start_at: 0.0,
        acc: 0.0,
        laps: Vec::new(),
        now: now_ms(),
    });
    // Tenths only move while it runs and the dock is visible: the shared clock wakes on the next
    // tenth of the elapsed time only then (a covered dock catches up once when it is back).
    let (read, write) = (s.clone(), s.clone());
    let sub = Rc::new(on_clock(
        Rc::new(move |now, covered| {
            let p = read.get();
            (p.running && !covered).then(|| now + 100.0 - ((p.acc + now - p.start_at) % 100.0))
        }),
        move |now| {
            write.update_if_changed(|p| {
                if p.running {
                    p.now = now;
                }
            })
        },
    ));
    let cancel = sub.clone();
    ctx.on_dispose(move || cancel.cancel());
    let (s1, sub1) = (s.clone(), sub.clone());
    let toggle: Action = Rc::new(move || {
        s1.update(|p| {
            if p.running {
                p.acc = p.elapsed();
                p.running = false;
            } else {
                p.start_at = now_ms();
                p.running = true;
            }
            p.now = now_ms();
        });
        sub1.update();
    });
    let s2 = s.clone();
    let lap: Action = Rc::new(move || {
        s2.update(|p| {
            if p.running {
                let t = p.elapsed();
                p.laps.push(t);
            }
        })
    });
    let (s3, sub3) = (s.clone(), sub.clone());
    let reset: Action = Rc::new(move || {
        s3.update(|p| {
            p.running = false;
            p.acc = 0.0;
            p.laps.clear();
            p.now = now_ms();
        });
        sub3.update();
    });
    let s4 = s.clone();
    let show_laps: Action = Rc::new(move || laps_menu(&s4));
    Stopwatch {
        s,
        toggle,
        lap,
        reset,
        show_laps,
    }
}

fn stopwatch() -> Definition {
    define(
        Meta {
            kind: "productivity-stopwatch",
            name: "Stoper",
            description: "Start, pauza i okrążenia. Okrążenia są w menu.",
            category: Category::Productivity,
        },
        stopwatch_setup,
        |st: &Stopwatch, ctx, preview| {
            let p = st.s.get().clone();
            let demo = preview && !p.running && p.acc == 0.0;
            let ms = if demo {
                83_400.0
            } else {
                p.acc + if p.running { p.now - p.start_at } else { 0.0 }
            };
            let laps = if demo { 2 } else { p.laps.len() };
            let lap_time = if laps > 0 && !demo {
                p.laps[laps - 1] - if laps >= 2 { p.laps[laps - 2] } else { 0.0 }
            } else {
                41_200.0
            };
            let b = button_size();
            let value_color = if ms > 0.0 || p.running { ui::TEXT } else { ui::MUTED };
            let s = st.s.clone();
            let label = if laps > 0 {
                format!("Okrążenie {laps} · {}", clock_tenths(lap_time))
            } else if p.running || ms == 0.0 {
                "Stoper".into()
            } else {
                "Wstrzymany".into()
            };
            let mut buttons = row().s(|s| s.gap(4));
            if p.running || demo {
                buttons = buttons.child(round_button(
                    Some(b),
                    None,
                    run(&st.lap),
                    fluent_text(FLAG, (b / 2.0).round(), "#fff"),
                ));
            } else if ms > 0.0 {
                buttons = buttons.child(round_button(
                    Some(b),
                    None,
                    run(&st.reset),
                    fluent_text(REFRESH, (b / 2.0).round(), "#fff"),
                ));
            }
            let play = if p.running {
                glyphs::pause((b * 0.45).round(), "#fff")
            } else {
                glyphs::play((b * 0.45).round(), "#fff")
            };
            buttons = buttons.child(round_button(
                Some(b),
                Some(if p.running { "rgba(var(--ink),0.1)" } else { ui::GREEN }),
                run(&st.toggle),
                play,
            ));
            Tile::new()
                .icon(boxed_glyph(0xe916, ui::app::icon() as f32 - 4.0, None))
                .value(clock_tenths(ms), Some(value_color))
                .width(156)
                .on_click(run(&st.toggle))
                .preview(preview)
                .tip(&tip_id(ctx), move || {
                    let p = s.get().clone();
                    let total = p.elapsed();
                    let mut tip = vec![format!(
                        "Łącznie {}{}",
                        clock_tenths(total),
                        if p.running {
                            ""
                        } else if total > 0.0 {
                            " · wstrzymany"
                        } else {
                            ""
                        }
                    )];
                    let n = p.laps.len();
                    for i in n.saturating_sub(3)..n {
                        let prev = if i > 0 { p.laps[i - 1] } else { 0.0 };
                        tip.push(format!("Okrążenie {}: {}", i + 1, clock_tenths(p.laps[i] - prev)));
                    }
                    tip.push(
                        if p.running {
                            "Kliknij, aby wstrzymać · flaga zaznacza okrążenie"
                        } else {
                            "Kliknij, aby rozpocząć"
                        }
                        .into(),
                    );
                    tip
                })
                .child(stack(
                    &label,
                    &clock_tenths(ms),
                    StackStyle {
                        value_color: Some(value_color),
                        ..Default::default()
                    },
                ))
                .child(buttons)
                .build()
        },
    )
    .menu(|st: &Stopwatch, _| {
        let p = st.s.get().clone();
        let mut items = vec![
            MenuItem::new(
                if p.running {
                    "Wstrzymaj"
                } else if p.acc > 0.0 {
                    "Wznów"
                } else {
                    "Rozpocznij"
                },
                run(&st.toggle),
            )
            .icon(if p.running { "pause" } else { "play" }),
        ];
        if p.running {
            items.push(MenuItem::new("Zaznacz okrążenie", run(&st.lap)).icon("star"));
        }
        let show = st.show_laps.clone();
        items.push(
            MenuItem::new(&format!("Pokaż okrążenia ({})", p.laps.len()), move || {
                let show = show.clone();
                rt::set_timeout(0, move || show());
            })
            .icon("info"),
        );
        items.push(MenuItem::new("Wyzeruj", run(&st.reset)).icon("x"));
        vec![items]
    })
}

// ---------------------------------------------------------------- todos

/// How long the tile cheers once a tick has finished the day.
const CHEER_MS: f64 = 2_600.0;

/// The tile's state: a store moved at midnight (the routines start afresh and the tile redraws)
/// and the moment a tick on the tile finished the day, until which it cheers.
struct Todos {
    _day: Store<f64>,
    cheer: Store<f64>,
}

fn demo_day() -> Day {
    let today = todo::today();
    let task = |text: &str, done| Task {
        text: text.into(),
        done,
    };
    let mut water = Routine::new("Wypić 2 l wody", todo::DAILY);
    for d in today - 6..=today {
        water.set_done(d, true);
    }
    let mut reading = Routine::new("Czytać 20 min", todo::DAILY);
    for d in today - 4..today {
        reading.set_done(d, true);
    }
    Day::new(
        vec![
            task("Przejrzeć pull request", true),
            task("Zaplanować sprint", false),
            task("Zadzwonić do klienta", false),
        ],
        vec![water, reading],
        today,
    )
}

fn todos_title(ctx: &Ctx) -> String {
    let title = ctx.get_str("title");
    if title.trim().is_empty() {
        "Zadania".into()
    } else {
        title
    }
}

fn todos_tip(day: &Day) -> Vec<String> {
    let (done, total) = (day.done(), day.total());
    if total == 0 {
        return vec!["Nic na dziś".into(), "Kliknij, aby dodać zadania i rutyny".into()];
    }
    let mut tip = vec![format!(
        "Dziś: ukończono {done} z {total} ({}%)",
        crate::util::js_round(done as f64 / total as f64 * 100.0)
    )];
    let open = day.open();
    for (item, text) in open.iter().take(5) {
        tip.push(match item {
            Item::Task(_) => format!("• {text}"),
            Item::Routine(i) => {
                let streak = day
                    .routines
                    .iter()
                    .find(|(j, _)| j == i)
                    .map_or(0, |(_, r)| r.streak(day.today));
                if streak >= 2 {
                    format!("• {text} · seria {streak} dni")
                } else {
                    format!("• {text} · rutyna")
                }
            }
        });
    }
    if open.len() > 5 {
        tip.push(format!("i jeszcze {}", open.len() - 5));
    }
    tip.push(
        if open.is_empty() {
            "Wszystko zrobione · kliknij, aby otworzyć listę"
        } else {
            "Kliknij, aby otworzyć listę · ✓ odhacza następne"
        }
        .into(),
    );
    tip
}

/// Ticks the next item off from the tile; the one that finishes the day makes the tile cheer.
fn tick_next(ctx: &Ctx, item: Item, cheer: &Store<f64>) {
    todo::set_done(ctx, item, todo::today(), true);
    if Day::read(ctx).all_done() {
        cheer.set(now_ms() + CHEER_MS);
        let c = cheer.clone();
        rt::set_timeout(CHEER_MS as u64 + 50, move || c.set(0.0));
    }
}

fn open_list(ctx: &Ctx) {
    let c = ctx.clone();
    // After the dock menu has closed, so the panel keeps the focus it takes.
    rt::set_timeout(0, move || open_todo_flyout(c.instance_id(), &tip_id(&c)));
}

fn todos_menu(ctx: &Ctx) -> Vec<Vec<MenuItem>> {
    let day = Day::read(ctx);
    let open: Vec<MenuItem> = day
        .open()
        .into_iter()
        .take(8)
        .map(|(item, text)| {
            let (c, today) = (ctx.clone(), day.today);
            MenuItem::new(text, move || todo::set_done(&c, item, today, true)).icon("\u{E739}")
        })
        .collect();
    let c = ctx.clone();
    let mut list = vec![MenuItem::new("Otwórz listę zadań…", move || open_list(&c)).icon("\u{E8FD}")];
    if day.tasks.iter().any(|(_, t)| t.done) {
        let c = ctx.clone();
        list.push(MenuItem::new("Wyczyść ukończone", move || todo::clear_done(&c)).icon("x"));
    }
    [open, list].into_iter().filter(|s| !s.is_empty()).collect()
}

fn todos() -> Definition {
    define(
        Meta {
            kind: "productivity-todos",
            name: "Zadania",
            description: "Zadania i rutyny na dziś: następne do zrobienia i postęp dnia. Kliknij, aby otworzyć listę: dodawaj, odhaczaj i układaj zadania prosto z docka.",
            category: Category::Productivity,
        },
        |ctx| Todos {
            _day: ticking(ctx, ClockUnit::Day),
            cheer: Store::new(0.0),
        },
        |st: &Todos, ctx, preview| {
            let saved = Day::read(ctx);
            let day = if preview && saved.total() == 0 {
                demo_day()
            } else {
                saved
            };
            let (done, total) = (day.done(), day.total());
            let next = day.next();
            let empty = total == 0;
            let all = day.all_done();
            let cheering = !preview && st.cheer.value() > now_ms();
            let size = 26f32.min(ui::tile::control() as f32);
            let b = button_size();
            let title = todos_title(ctx);
            let mut ring = progress_ring(
                if empty { 0.0 } else { done as f64 / total as f64 },
                size,
                if all { ui::GREEN } else { ui::BLUE },
                (!empty && !all).then(|| day.left().to_string()),
            );
            if all {
                ring = ring.child(fluent_text(0xe73e, (size * 0.42).round(), ui::GREEN));
            } else if empty {
                ring = ring.child(fluent_text(0xe710, (size * 0.38).round(), ui::MUTED));
            }
            let value = match (&next, empty) {
                (_, true) => "Dodaj zadania".to_string(),
                (Some((_, text)), _) => text.clone(),
                (None, _) if cheering => "Wszystko zrobione!".into(),
                (None, _) => "Wszystko zrobione".into(),
            };
            let tip_day = day.clone();
            let mut tile = Tile::new()
                .width(204)
                .preview(preview)
                .tip(&tip_id(ctx), move || todos_tip(&tip_day))
                .child(ring)
                .child(stack(
                    &if empty {
                        title.clone()
                    } else {
                        format!("{title} · {done}/{total}")
                    },
                    &value,
                    StackStyle {
                        value_color: Some(if cheering {
                            ui::GREEN
                        } else if next.is_some() {
                            ui::TEXT
                        } else {
                            ui::MUTED
                        }),
                        value_weight: Some(600),
                        value_size: Some(line_size()),
                        text_value: true,
                        ..Default::default()
                    },
                ));
            if !preview {
                let c = ctx.clone();
                tile = tile.on_click(move || toggle_todo_flyout(c.instance_id(), &tip_id(&c)));
                if open_for(ctx.instance_id()) {
                    tile = tile.background(&ui::tile::hover());
                }
            }
            if cheering {
                tile = tile.background("rgba(var(--good),0.2)");
            }
            if let (Some((item, _)), false) = (next, preview) {
                let (c, cheer) = (ctx.clone(), st.cheer.clone());
                tile = tile.child(round_button(
                    Some(b),
                    Some("rgba(var(--ink),0.1)"),
                    move || tick_next(&c, item, &cheer),
                    fluent_text(0xe73e, (b * 0.55).round(), ui::GREEN),
                ));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "title": "Zadania", "tasks": "", "routines": [], "hideWhenDone": false })))
    .settings(vec![
        Setting::text("title", "Tytuł", "Zadania", false),
        Setting::text(
            "tasks",
            "Zadania",
            "Przejrzeć PR; Odpowiedzieć na e-maile; x Zaplanować sprint",
            false,
        )
        .describe("Oddziel znakiem „;”, „x ” na początku oznacza wykonane. Wygodniej: kliknij kafelek w docku, lista ma pole do dodawania zadań i rutyn."),
        Setting::toggle("hideWhenDone", "Ukryj, gdy wszystko na dziś zrobione"),
    ])
    .hidden(|_: &Todos, ctx| ctx.get_bool("hideWhenDone") && Day::read(ctx).all_done())
    .menu(|_: &Todos, ctx| todos_menu(ctx))
}

// ---------------------------------------------------------------- notes

fn notes() -> Definition {
    define(
        Meta {
            kind: "productivity-notes",
            name: "Notatki",
            description: "Pokazuje najnowszą notatkę. Kliknij, aby edytować.",
            category: Category::Productivity,
        },
        |_| (),
        |_, ctx, preview| {
            let notes = parse_notes(&ctx.get_str("notes"));
            let demo = preview && notes.is_empty();
            let last = if demo {
                Some("Zadzwonić do Ani o 15:00".to_string())
            } else {
                notes.last().cloned()
            };
            let count = if demo { 3 } else { notes.len() };
            let tip_notes = notes.clone();
            let mut tile = Tile::new()
                .icon(boxed_glyph(0xe70b, ui::app::icon() as f32 - 4.0, Some("#ffd60a")))
                .width(168)
                .background("#2a2614")
                .preview(preview)
                .tip(&tip_id(ctx), move || {
                    if tip_notes.is_empty() {
                        return vec!["Kliknij, aby napisać notatkę".into()];
                    }
                    let mut tip: Vec<String> = tip_notes.iter().rev().take(5).cloned().collect();
                    tip.push("Kliknij, aby edytować".into());
                    tip
                })
                .child(stack(
                    &if count > 1 {
                        format!("Notatka · {count}")
                    } else {
                        "Notatka".into()
                    },
                    last.as_deref().unwrap_or("Kliknij, aby napisać"),
                    StackStyle {
                        label_color: Some("#c9b458"),
                        value_color: Some(if last.is_some() { ui::TEXT } else { ui::MUTED }),
                        value_weight: Some(600),
                        value_size: Some(line_size()),
                        text_value: true,
                    },
                ));
            if count > 0 {
                tile = tile.value(count.to_string(), None);
            }
            if !preview {
                let id = ctx.instance_id().to_string();
                tile = tile.on_click(move || open_widget_settings(&id));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "notes": "" })))
    .settings(vec![
        Setting::text("notes", "Notatki", "Kupić kawę; Zadzwonić do Ani o 15:00", false)
            .describe("Oddziel notatki znakiem „;”. Dock pokazuje ostatnią."),
    ])
    .menu(|_: &(), ctx| {
        let notes = parse_notes(&ctx.get_str("notes"));
        let mut drops: Vec<MenuItem> = notes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let (c, all) = (ctx.clone(), notes.clone());
                MenuItem::new(&format!("Usuń: {n}"), move || {
                    let kept: Vec<&str> = all
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, n)| n.as_str())
                        .collect();
                    c.set("notes", Value::String(kept.join("; ")));
                })
                .icon("x")
            })
            .collect();
        drops.reverse();
        drops.truncate(8);
        let id = ctx.instance_id().to_string();
        let edit = MenuItem::new(
            if notes.is_empty() {
                "Nowa notatka…"
            } else {
                "Edytuj notatki…"
            },
            move || open_widget_settings(&id),
        )
        .icon("plus");
        vec![drops, vec![edit]]
    })
}

// ---------------------------------------------------------------- progress

const MONTHS: [&str; 12] = [
    "sty", "lut", "mar", "kwi", "maj", "cze", "lip", "sie", "wrz", "paź", "lis", "gru",
];
const DAY_MS: f64 = 86_400_000.0;

/// A store with `now`, moved by the shared clock only on the `unit` boundary the face shows (the
/// minute, the hour, the day): the year's ~365 dots are redrawn once a day, not on a 30 s check.
fn ticking(ctx: &Ctx, unit: ClockUnit) -> Store<f64> {
    let s = Store::new(now_ms());
    let w = s.clone();
    let sub = on_clock(every(unit), move |now| w.set(now));
    ctx.on_dispose(move || sub.cancel());
    s
}

fn percent(v: f64) -> String {
    format!("{}%", (clamp01(v) * 100.0).floor())
}

fn exact(v: f64) -> String {
    format!("{}%", js_to_fixed(clamp01(v) * 100.0, 1).replace('.', ","))
}

fn style_setting() -> Setting {
    Setting::choice("style", "Styl", &[("bar", "Pasek"), ("ring", "Pierścień")])
}

/// Local midnight of a date (month 1-12, rolling over into the next year).
fn local_date(year: i32, month: i32, day: u16) -> f64 {
    let (y, m) = (year + (month - 1).div_euclid(12), (month - 1).rem_euclid(12) + 1);
    from_local(&SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDay: day,
        ..Default::default()
    })
}

/// "1 dzień", "3 dni".
fn days_pl(n: i64) -> &'static str {
    if n == 1 { "dzień" } else { "dni" }
}

struct BarSpec {
    id: String,
    preview: bool,
    title: String,
    detail: String,
    tip: Vec<String>,
    value: f64,
    color: &'static str,
    width: f32,
    ring: bool,
}

/// Title and share over a meter, the detail line under it when the tile has room (a 36 px tile or
/// taller; on the 40 px bar it moves to the tooltip). "ring" draws the share as a ring beside two
/// lines. A click opens the calendar flyout, as the taskbar clock does.
fn progress_bar(b: BarSpec) -> El {
    let inner = b.width - 20.0;
    let tall = ui::tile::height() >= 34.0;
    let mut tip = vec![format!("{}: {}", b.title, exact(b.value))];
    tip.extend(b.tip.iter().cloned());
    tip.push("Kliknij, aby otworzyć kalendarz".into());
    let open = |tile: Tile| {
        if b.preview {
            tile
        } else {
            tile.on_click(|| launch("ms-actioncenter:"))
        }
    };
    if b.ring {
        let tile = Tile::new()
            .padding(Sides::x(8.0).right(12.0))
            .preview(b.preview)
            .tip(&b.id, move || tip.clone())
            .child(progress_ring(
                b.value,
                30f32.min(ui::tile::control() as f32),
                b.color,
                Some(((clamp01(b.value) * 100.0).floor() as i64).to_string()),
            ))
            .child(stack(
                &b.title,
                &b.detail,
                StackStyle {
                    value_size: Some(if ui::tile::height() < 32.0 { 11.0 } else { 12.0 }),
                    value_weight: Some(600),
                    ..Default::default()
                },
            ));
        return open(tile).build();
    }
    let mut col = column()
        .s(|s| {
            s.flex(1)
                .gap(if tall { 4 } else { 3 })
                .justify(crate::ui::Justify::Center)
        })
        .child(
            row()
                .s(|s| s.align(Align::Center).gap(6))
                .child(text(b.title.clone()).s(|s| s.font_size(11).weight(600).fg(ui::TEXT).flex(1).line_height(1.15)))
                .child(
                    text(percent(b.value)).s(|s| s.font_size(11).weight(700).fg(ui::TEXT).tabular().line_height(1.15)),
                ),
        )
        .child(meter(b.value, inner, Some(b.color), None));
    if tall {
        col = col.child(text(b.detail.clone()).s(|s| s.font_size(9).fg(ui::MUTED).tabular().line_height(1.15)));
    }
    let tile = Tile::new()
        .width(b.width)
        .padding(Sides::x(10.0))
        .preview(b.preview)
        .tip(&b.id, move || tip.clone())
        .child(col);
    open(tile).build()
}

fn work_window(range: &str) -> (f64, f64) {
    match range {
        "work" => (9.0, 18.0),
        "work8" => (8.0, 17.0),
        "work10" => (10.0, 19.0),
        _ => (0.0, 24.0),
    }
}

fn day_progress() -> Definition {
    define(
        Meta {
            kind: "productivity-day",
            name: "Postęp dnia",
            description: "Ile minęło z dnia (lub z godzin pracy).",
            category: Category::Productivity,
        },
        |ctx| ticking(ctx, ClockUnit::Minute),
        |state: &Store<f64>, ctx, preview| {
            let (from, to) = work_window(&ctx.get_str("range"));
            let d = local_time(state.value());
            let hours = d.wHour as f64 + d.wMinute as f64 / 60.0;
            let value = (hours - from) / (to - from);
            let left_min = crate::util::js_round((to - hours) * 60.0).max(0.0) as i64;
            let end = (to as i64) % 24;
            let detail = if value >= 1.0 {
                if from == 0.0 { "Koniec dnia" } else { "Koniec pracy" }.to_string()
            } else if value < 0.0 {
                format!("Początek o {from}:00")
            } else {
                format!("Jeszcze {} h {:02} min", left_min / 60, left_min % 60)
            };
            let span = format!("{:02}:00–{end:02}:00", from as i64);
            let tip = vec![
                format!(
                    "Okres: {}",
                    if from == 0.0 {
                        "cały dzień (00:00–24:00)".to_string()
                    } else {
                        span
                    }
                ),
                if !(0.0..1.0).contains(&value) {
                    detail.clone()
                } else {
                    format!("Jeszcze {} h {} min (do {end:02}:00)", left_min / 60, left_min % 60)
                },
            ];
            progress_bar(BarSpec {
                id: tip_id(ctx),
                preview,
                title: if from == 0.0 { "Dziś" } else { "Godziny pracy" }.into(),
                detail,
                tip,
                value,
                color: ui::BLUE,
                width: 132.0,
                ring: ctx.get_str("style") == "ring",
            })
        },
    )
    .config(|| obj(json!({ "range": "full", "style": "bar" })))
    .settings(vec![
        style_setting(),
        Setting::choice(
            "range",
            "Okres",
            &[
                ("full", "Cały dzień"),
                ("work8", "8:00–17:00"),
                ("work", "9:00–18:00"),
                ("work10", "10:00–19:00"),
            ],
        ),
    ])
}

fn month_progress() -> Definition {
    define(
        Meta {
            kind: "productivity-month",
            name: "Postęp miesiąca",
            description: "Ile minęło z miesiąca.",
            category: Category::Productivity,
        },
        // The month's bar moves under 1 px an hour (112 px for ~720 h).
        |ctx| ticking(ctx, ClockUnit::Hour),
        |state: &Store<f64>, ctx, preview| {
            let now = state.value();
            let d = local_time(now);
            let start = local_date(d.wYear as i32, d.wMonth as i32, 1);
            let end = local_date(d.wYear as i32, d.wMonth as i32 + 1, 1);
            let days = crate::util::js_round((end - start) / DAY_MS) as i64;
            let value = (now - start) / (end - start);
            let left = days - d.wDay as i64;
            let month = MONTHS[(d.wMonth as usize).clamp(1, 12) - 1];
            let mut chars = month.chars();
            let title = format!(
                "{}{} {}",
                chars.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(),
                chars.as_str(),
                d.wYear
            );
            progress_bar(BarSpec {
                id: tip_id(ctx),
                preview,
                title,
                detail: format!(
                    "Dzień {} z {days} · {}",
                    d.wDay,
                    if left == 0 {
                        "ostatni dzień".to_string()
                    } else {
                        format!("jeszcze {left}")
                    }
                ),
                tip: vec![
                    format!("Dzień {} z {days}", d.wDay),
                    if left == 0 {
                        "Ostatni dzień miesiąca".into()
                    } else {
                        format!("Jeszcze {left} {}", days_pl(left))
                    },
                ],
                value,
                color: ui::GREEN,
                width: 132.0,
                ring: ctx.get_str("style") == "ring",
            })
        },
    )
    .config(|| obj(json!({ "style": "bar" })))
    .settings(vec![style_setting()])
}

/// The year as GitHub-style columns of weeks (rows Sunday–Saturday), one dot per day.
fn year_progress() -> Definition {
    define(
        Meta {
            kind: "productivity-year",
            name: "Postęp roku",
            description: "Rok jako siatka kropek, po jednej na dzień; minione dni się świecą.",
            category: Category::Productivity,
        },
        |ctx| ticking(ctx, ClockUnit::Day),
        |state: &Store<f64>, ctx, preview| {
            let d = local_time(state.value());
            let y = d.wYear as i32;
            let jan1 = local_date(y, 1, 1);
            let days = crate::util::js_round((local_date(y + 1, 1, 1) - jan1) / DAY_MS) as i64;
            let midnight = local_date(y, d.wMonth as i32, d.wDay);
            let today = ((midnight - jan1) / DAY_MS + 0.5).floor() as i64;
            let offset = local_time(jan1).wDayOfWeek as i64;
            let cols = (days + offset + 6) / 7;
            let h = ui::tile::height();
            let cell = ((h - 10.0) / 7.0).floor().clamp(3.0, 5.0) as f32;
            let r = cell * 0.36;
            let (w, hh) = (cols as f32 * cell, 7.0 * cell);
            let color = match ctx.get_str("color").as_str() {
                "green" => ui::GREEN,
                "orange" => ui::ORANGE,
                _ => ui::BLUE,
            };
            let mut dots = Svg::with_box([0.0, 0.0, w, hh]);
            for i in 0..days {
                let k = i + offset;
                let fill = if i < today {
                    color
                } else if i == today {
                    "#ffffff"
                } else {
                    "rgba(var(--ink),0.14)"
                };
                dots = dots.shape(
                    circle(
                        (k / 7) as f32 * cell + cell / 2.0,
                        (k % 7) as f32 * cell + cell / 2.0,
                        r,
                    )
                    .fill(fill)
                    .stroke("none"),
                );
            }
            let left = days - today - 1;
            // Three lines from a 44 px tile; from 34 px the year and the share share a line over
            // the days left; below that (the 40 px bar) only the first line fits and the rest is
            // in the tooltip.
            let stacked = h >= 44.0;
            let show_left = h >= 34.0;
            let share = today as f64 / days as f64;
            let figures = |content: String, fg: &'static str| {
                text(content).s(move |s| {
                    s.font_size(11)
                        .weight(700)
                        .fg(fg)
                        .tabular()
                        .line_height(1.2)
                        .align_self(Align::End)
                })
            };
            let mut col = column()
                .s(|s| s.gap(0).align(Align::End).justify(crate::ui::Justify::Center))
                .child(
                    row()
                        .s(|s| {
                            s.gap(if stacked { 0 } else { 4 })
                                .align(Align::Baseline)
                                .direction(if stacked { Dir::Column } else { Dir::Row })
                                .align_self(Align::End)
                        })
                        .child(figures(y.to_string(), ui::TEXT))
                        .child(figures(percent(share), color)),
                );
            if show_left {
                col = col.child(
                    text(format!("jeszcze {left} d")).s(|s| s.font_size(9).fg(ui::MUTED).tabular().line_height(1.2)),
                );
            }
            let mut tile = Tile::new()
                .padding(Sides::x(10.0))
                .gap(8)
                .preview(preview)
                .tip(&tip_id(ctx), move || {
                    vec![
                        format!("{y}: {} roku", exact(share)),
                        format!("Dzień {} z {days}", today + 1),
                        if left == 0 {
                            "Ostatni dzień roku".into()
                        } else {
                            format!("Jeszcze {left} {}", days_pl(left))
                        },
                    ]
                })
                .child(svg(dots, w, hh))
                .child(col);
            if !preview {
                tile = tile.on_click(|| launch("ms-actioncenter:"));
            }
            tile.build()
        },
    )
    .config(|| obj(json!({ "color": "accent" })))
    .settings(vec![Setting::choice(
        "color",
        "Kolor",
        &[
            ("accent", "Niebieski"),
            ("green", "Zielony"),
            ("orange", "Pomarańczowy"),
        ],
    )])
}

/// The productivity widgets, in the original's order (`productivity/index.ts`).
pub fn definitions() -> Vec<Definition> {
    vec![
        pomodoro(),
        timer(),
        stopwatch(),
        todos(),
        notes(),
        day_progress(),
        month_progress(),
        year_progress(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(61_001.0), "1:02");
        assert_eq!(clock(3_600_000.0), "1:00:00");
        assert_eq!(clock(-5.0), "0:00");
        assert_eq!(clock_tenths(83_400.0), "1:23,4");
        assert_eq!(clock_tenths(3_723_450.0), "1:02:03,4");
    }

    #[test]
    fn notes_split() {
        assert_eq!(parse_notes(" a ;; b "), vec!["a", "b"]);
    }

    #[test]
    fn countdown_wakes() {
        // Counting: the next whole second left; covered: the end itself.
        assert_eq!(countdown_wake(true, 10_500.0, 0.0, 0.0, 1_000.0, false), Some(1_500.0));
        assert_eq!(countdown_wake(true, 10_000.0, 0.0, 0.0, 1_000.0, false), Some(2_000.0));
        assert_eq!(countdown_wake(true, 10_000.0, 0.0, 0.0, 1_000.0, true), Some(10_000.0));
        // Flashing: half-second frames up to its end; idle: nothing.
        assert_eq!(
            countdown_wake(false, 0.0, 1_000.0, 1_700.0, 1_100.0, false),
            Some(1_500.0)
        );
        assert_eq!(
            countdown_wake(false, 0.0, 1_000.0, 1_200.0, 1_100.0, false),
            Some(1_200.0)
        );
        assert_eq!(countdown_wake(false, 0.0, 2_000.0, 1_000.0, 2_100.0, false), None);
        assert_eq!(flash_background(1_000.0, 900.0), None);
        assert_eq!(percent(0.999), "99%");
        assert_eq!(exact(0.4567), "45,7%");
        assert_eq!(work_window("work"), (9.0, 18.0));
    }

    #[test]
    fn calendar_math() {
        let jan1 = local_date(2024, 1, 1);
        let next = local_date(2025, 1, 1);
        assert_eq!(crate::util::js_round((next - jan1) / DAY_MS), 366.0);
        assert_eq!(local_date(2024, 13, 1), next);
        assert_eq!(local_time(jan1).wDayOfWeek, 1); // a Monday
    }
}
