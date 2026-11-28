//! Development aid: paints the online, AI and providers2 tiles (as the gallery mounts them: sample
//! data, no keys, nothing sent) to a PNG with the engine's offscreen renderer, for when the dock
//! cannot be started (another instance holds the single-instance mutex).
//!
//! `WIDGET_SHOT=out.png cargo test --bin windows-bar-rs -- --ignored widget_shot`
//! Point USERPROFILE, CLAUDE_CONFIG_DIR, CODEX_HOME and XDG_DATA_HOME at an empty folder first:
//! the AI pollers start once while a preview is set up.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::config::WidgetInstance;
use crate::theme::ui;
use crate::ui::d2d::{offscreen, save_png};
use crate::ui::layout::build;
use crate::ui::render::{BitmapCache, Painter, plain};
use crate::ui::{Align, El, Sides, column, row, text};
use crate::widgets::host::mount_widget;

const ROWS: [(&str, &[&str]); 3] = [
    (
        "online",
        &[
            "online-github",
            "online-github-overview",
            "online-github-activity",
            "online-leetcode",
            "online-calendar",
        ],
    ),
    (
        "online (2)",
        &[
            "online-linear",
            "online-supabase",
            "online-resend",
            "online-plausible",
            "online-dub",
        ],
    ),
    (
        "AI",
        &["ai-claude", "ai-claude-plan", "ai-codex", "ai-opencode", "ai-limits"],
    ),
];

const ROWS2: [(&str, &[&str]); 1] = [(
    "providers2",
    &[
        "ai-deepseek-balance",
        "ai-zai-coding-plan",
        "online-datafast",
        "ai-gemini-cli",
        "ai-opencode-plan",
    ],
)];

fn tile_of(kind: &str) -> El {
    let instance = WidgetInstance {
        id: format!("preview:shot:{kind}"),
        kind: kind.to_string(),
        config: Default::default(),
        place: Default::default(),
    };
    match mount_widget(&instance) {
        Some(m) => m.view(true),
        None => text(format!("? {kind}")).s(|s| s.fg(ui::DANGER)),
    }
}

fn strip(label: &str, kinds: &[&str]) -> El {
    row()
        .s(|s| {
            s.align(Align::Center)
                .gap(6)
                .padding(Sides::all(6.0))
                .radius(18)
                .bg(ui::dock::BACKGROUND)
                .h(ui::dock::height())
        })
        .child(text(label.to_string()).s(|s| s.font_size(10).fg(ui::FAINT).w(64)))
        .children(kinds.iter().map(|k| tile_of(k)))
}

#[test]
#[ignore = "development aid: paints to the file WIDGET_SHOT names"]
fn widget_shot() {
    let Some(path) = std::env::var_os("WIDGET_SHOT") else {
        return;
    };
    crate::rt::init();
    crate::widgets::builtin::register_all();
    // WIDGET_SHOT_KINDS="a,b|c,d": these widget types instead, one strip per "|" group.
    let picked: Option<Vec<Vec<String>>> = std::env::var("WIDGET_SHOT_KINDS").ok().map(|v| {
        v.split('|')
            .map(|g| g.split(',').map(|k| k.trim().to_string()).collect())
            .collect()
    });
    let strips: Vec<El> = match &picked {
        Some(groups) => groups
            .iter()
            .map(|g| strip("", &g.iter().map(String::as_str).collect::<Vec<_>>()))
            .collect(),
        None => ROWS.iter().chain(ROWS2.iter()).map(|(l, k)| strip(l, k)).collect(),
    };
    let scene = column()
        .s(|s| s.gap(8).padding(Sides::all(8.0)).bg("#2b2f36").align(Align::Start))
        .children(strips);
    let scale = 1.5f32;
    let frame = build(scene, 1180.0, 4.0 * (ui::dock::height() as f32 + 8.0) + 16.0);
    let (w, h) = (
        (frame.width * scale).ceil() as u32,
        (frame.height * scale).ceil() as u32,
    );
    let target = offscreen(w, h, 96.0 * scale).unwrap();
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
        .unwrap()
        .paint(&frame, &plain)
        .unwrap();
    unsafe { target.target.EndDraw(None, None).unwrap() };
    save_png(&target.bitmap, std::path::Path::new(&path)).unwrap();
}
