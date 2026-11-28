# Port status: windows-bar (TypeScript) → windows-bar-rs (Rust)

Reference: `C:\Apps\windows-bar` at commit `195b711` (v0.5.0). Every function is ported to do
the same thing, natively. This file is the loop's to-do list: pick the next ⬜ in phase order,
port it whole, build, test, commit, update its row.

**Progress:** 31,602 of 31,602 TypeScript lines covered (done or not needed).

## Decisions

| Topic | Choice | Why |
| --- | --- | --- |
| Toolchain | Rust stable, `x86_64-pc-windows-gnu` | no Visual Studio needed |
| Win32 | `windows` 0.58 | newer versions link via raw-dylib, which on GNU needs a MinGW assembler (or breaks with llvm-dlltool + ld) |
| Event loop | `rt.rs`: Win32 message loop, JS-style timers, worker pool + `post` | the original is single-threaded JS; same model, no locks |
| Rendering (planned) | Direct2D + DirectWrite on DirectComposition | GPU, per-pixel alpha, system fonts (Segoe UI Variable, Segoe Fluent Icons) |
| Layout (planned) | `taffy` (flexbox) | the engine Tarve itself uses: same Row/Column semantics |
| HTTP (planned) | WinHTTP | system TLS and proxy, no C dependencies |
| SQLite (planned) | `winsqlite3.dll` (ships with Windows) | no C compiler needed |
| Config | same JSON shape, `%APPDATA%\windows-bar-rs` | never touches the original's file |
| Updates | none | the original's updater would pull the upstream build |
| Language | Polish UI (menus, settings, tips, widget names), pl-PL numbers ("1234,5", "12 345"), Polish plurals (`util::plural_pl`); dates and times from Windows' regional formats; code comments in English | the user's request (2026-11-26); behaviour otherwise the same as the original |

## Phases

1. **Foundation** — runtime, config, theme, registry, processes, autostart, pollers, taskbar settings. *Done.*
2. **UI engine** — what `@tarve/core` gave the original: native window, retained view tree (View/Row/Column/Text/Image), layout, text, images, input (hover, click, drag, wheel), animations, reactive stores, popups/menus, AppBar, single instance. *Done, see below.*

## UI engine (replaces `@tarve/core`)

Not a file of the original, so tracked here. Logging: stderr in the debug build, `windows-bar-rs.log` in the config folder in the release build. `cargo run -- --snapshot out.png 2` paints the test scene (`src/snapshot.rs`). `--engine-test` drives input in a real window; `--dock-capture out.png [edit]` and `--gallery-capture out.png [settings|<widget id>]` paint the dock and the gallery offscreen (`src/devtest.rs`), even while another dock runs.

| | Piece | Rust | Notes |
| --- | --- | --- | --- |
| ✅ | CSS colours | `src/ui/color.rs` | hex, rgb()/rgba(), names; premultiplied interpolation |
| ✅ | Style (protocol `Style` subset used by the original) | `src/ui/style.rs` | box, flex, paint, text, states (hover/active/groupHover), transitions |
| ✅ | Element tree: View/Row/Column/Pressable/Text/Image/Svg | `src/ui/node.rs` | keys, ids, handlers |
| ✅ | Layout: Taffy 0.14 with Tarve's mapping | `src/ui/layout.rs` | column default, stretch, `flex: N` = N 1 0, inheritance |
| ✅ | Text: DirectWrite, CSS line boxes, ellipsis, tabular, letter spacing, family lists | `src/ui/text.rs` | system-ui = Segoe UI |
| ✅ | Painting: radii, borders, opacity groups, transforms, rounded clipping, images, SVG | `src/ui/render.rs` | |
| ✅ | SVG: Path/Circle/Rect/Line/Polyline/Polygon, stroke caps/joins/dashes | `src/ui/svg.rs` | |
| ✅ | Window: DirectComposition swap chain, per-pixel alpha, per-monitor DPI v2, tool/topmost/no-activate | `src/ui/window.rs` | `cargo run -- --demo` |
| ✅ | Input: hit testing, hover/active/groupHover/focus, click, double click, context menu, wheel, pointer move/leave, cursor, `onSize`; pointer drag & drop (`draggable`, `dropTarget`, `onDragStart/Move/End/Enter/Leave`, `onDrop`); keyboard focus (`focusable`, keys, characters, `onEscape`) | `src/ui/window.rs`, `layout::hit` | plus middle click, WM_ACTIVATE, presses across windows; a drag starts past 4 px, Esc or a lost capture cancels it; `cargo run -- --engine-test` drives it in a real window |
| ✅ | Transitions: paint (colours, opacity, transform) and layout (width, height, insets), Tarve's curves, vsync frames; `motionFrom`; `animation` keyframes (iterations, alternate, easing); `onTransitionEnd` | `src/ui/anim.rs` | keyframes animate paint properties (opacity, transform, colours) |
| ✅ | Reactive stores → re-render scheduling | `src/ui/store.rs` | a write repaints every window, once per loop turn |
| ✅ | Box shadows | `src/ui/render.rs` (`shadow`) | blur drawn as stacked layers of the grown box (no Direct2D effect, so it works on every render target); not clipped under translucent boxes |
| ✅ | Scroll boxes (`<Scroll>`): content past the box, wheel, overlay scrollbar (drag) | `src/ui/layout.rs` (`apply_scroll`), `src/ui/window.rs` | vertical |
| ✅ | Files from the system (OLE drop target): `onFileDragEnter/Leave/Drop` | `src/ui/file_drop.rs` | a window registers once a frame has a file drop target |
| ✅ | Custom-frame windows (Tarve's `TitleBar`): drag regions, resize borders, min size, maximize, taskbar button | `src/ui/window.rs` (`custom_frame`) | the gallery's title bar is in `src/gallery/mod.rs` |
| ✅ | CSS linear-gradient backgrounds, SVG gradient fills | `src/ui/style.rs`, `src/ui/render.rs` | |
| ✅ | Popups, menus, tooltips, portals, modal | `src/menu/dock_menu.rs`, `src/menu/hover_tip.rs`, `src/ui/window.rs` (`portal`), `src/ui/controls.rs` (`modal`) | dock menu and hover tip windows; in-window portals for drop-down lists and dialogs |
| ✅ | AppBar, single instance, message windows, DWM thumbnails, peek | `src/ui/window.rs`, `src/native/dwm.rs`, `src/runtime/instance.rs`, `src/native/tray_icon.rs` | AppBar, screen info, single instance (second launch forwards its arguments), message windows, thumbnails, peek |
| ✅ | Controls: Slider, Switch, Input, Select, Modal; Lucide `Icon` | `src/ui/controls.rs`, `src/ui/lucide.rs` | Input: plain text entry (caret, selection, word moves, clipboard, password dots; no IME); Lucide: the names the menus and the gallery use |
3. **Shell & dock window** — `shell-events`, the rest of `win32`, `dock-window` (AppBar, hiding Explorer's taskbar, full screen) *done*; `Dock.tsx`, `dock/state`, `main.tsx` done — the dock runs (`cargo run`).
4. **Apps** — windows, pins, icons, app ids, jump lists, badges, previews (DWM thumbnails), drag & drop.
5. **System widgets** — tray host, status (network/volume/battery), media, clocks, weather, CPU/RAM, thermal.
6. **Menus, gallery, settings.**
7. **Online & providers** — HTTP, finance, AI usage, calendars, services.

## Files

| | TypeScript file | Lines | Area | Rust | Notes |
| --- | --- | ---: | --- | --- | --- |
| ✅ | `src/config.ts` | 164 | app | `src/config.rs` | same JSON; own folder %APPDATA%\windows-bar-rs, imports the original's on first start |
| ✅ | `src/dock/Dock.tsx` | 497 | dock & gallery | `src/dock/view.rs` | widget drag & drop (slots, edit-mode covers, bar sides), side peek, show desktop, the strip colour wipe (`Sweep`); the root fills the window as Tarve's does |
| ✅ | `src/dock/state.ts` | 154 | dock & gallery | `src/dock/mod.rs` | incl. widgetDragProps, sideDropProps, tileDragProps |
| ✅ | `src/dock/widget-menu.ts` | 48 | dock & gallery | `src/dock/mod.rs` |  |
| ➖ | `src/env.d.ts` | 42 | app |  | TypeScript declarations |
| ✅ | `src/gallery/Gallery.tsx` | 325 | dock & gallery | `src/gallery/mod.rs` | custom-frame window (own title bar), dock order with drag, widget cards with live previews; `cargo run -- --gallery-capture out.png [settings\|<widget id>]` paints it offscreen |
| ✅ | `src/gallery/Settings.tsx` | 528 | dock & gallery | `src/gallery/settings.rs` | no update rows (updates not ported, see Decisions): a version row instead |
| ✅ | `src/gallery/WidgetSettings.tsx` | 160 | dock & gallery | `src/gallery/widget_settings.rs`, `src/native/file_dialog.rs` | toggle, choice (segments or drop-down), text/secret, file (system Open dialog) |
| ✅ | `src/main.tsx` | 359 | app | `src/main.rs`, `src/app.rs`, `src/native/tray_icon.rs` | single instance, --quit, dock start, shell sink incl. window-list hooks, gallery (--widgets/--settings, second launch), strip colour, tray icon (Polish menu; no "check for updates": the updater is not ported) |
| ✅ | `src/menu/chart-panel.tsx` | 785 | menus & flyouts | `src/menu/chart_panel.rs` | ranges, comparisons, readout, drag/two-click spans, "Użyj na kafelku", Esc and light dismiss, the symbol box of "Porównaj z" (the engine's input with maxLength and onSubmit), the crosshair over the plot |
| ✅ | `src/menu/dock-menu.tsx` | 620 | menus & flyouts | `src/menu/dock_menu.rs`, `src/menu/mod.rs` | list and grid menus, light dismiss, Esc, focus hand-back, toggle/update, holdDockMenu, grid items dragged out, Lucide icons |
| ✅ | `src/menu/drag-ghost.tsx` | 161 | menus & flyouts | `src/menu/drag_ghost.rs` |  |
| ✅ | `src/menu/hover-tip.tsx` | 235 | menus & flyouts | `src/menu/hover_tip.rs` | tips on tiles; with_hover_tip ready for tray/status |
| ✅ | `src/menu/media-flyout.tsx` | 407 | menus & flyouts | `src/menu/media_flyout.rs` | takes no activation (the app in use keeps the keyboard), so Esc does not reach it |
| ✅ | `src/menu/widget-peek.tsx` | 203 | menus & flyouts | `src/menu/widget_peek.rs` |  |
| ✅ | `src/menu/window-preview.tsx` | 677 | menus & flyouts | `src/menu/window_preview.rs`, `src/native/dwm.rs` | live DWM thumbnails, list mode, close/middle-click, Aero Peek, click-to-list, Esc and light dismiss, file drags over icons and cards, thumbnail toolbars, SetThumbnailTooltip and SetThumbnailClip |
| ✅ | `src/native/actions-native.ts` | 375 | native | `src/native/actions.rs` | panel IOCTL / DDC/CI, Personalize + ImmersiveColorSet, ITipInvocation, SHQueryRecycleBin, IDesktopWallpaper |
| ✅ | `src/native/app-id.ts` | 71 | native | `src/native/app_info.rs` | window_app_id |
| ✅ | `src/native/clocks-zones.ts` | 147 | native | `src/native/clocks.rs` |  |
| ✅ | `src/native/clocks.ts` | 104 | native | `src/native/clocks.rs` |  |
| ✅ | `src/native/desktop.ts` | 217 | native | `src/native/desktop.rs` |  |
| ✅ | `src/native/dock-window.ts` | 595 | native | `src/native/dock_window.rs` | watchdog: this exe `--restore-taskbar` instead of PowerShell via WMI |
| ✅ | `src/native/drop-target.ts` | 131 | native | `src/native/drop_target.rs` | the window side (RegisterDragDrop) is the engine's `src/ui/file_drop.rs` |
| ➖ | `src/native/ffi-bun.ts` | 20 | native |  | as ffi.ts |
| ➖ | `src/native/ffi-common.ts` | 26 | native |  | as ffi.ts |
| ➖ | `src/native/ffi-node.ts` | 28 | native |  | as ffi.ts |
| ➖ | `src/native/ffi-tjs.ts` | 53 | native |  | as ffi.ts |
| ➖ | `src/native/ffi.ts` | 93 | native |  | FFI layer of the JS runtimes: the `windows` crate replaces it |
| ✅ | `src/native/hardware-perf.ts` | 193 | native | `src/native/hardware_perf.rs` |  |
| ✅ | `src/native/jump-list.ts` | 428 | native | `src/native/jump_list.rs` | undocumented shell interfaces through their vtables, as the original |
| ✅ | `src/native/launcher-idle.ts` | 20 | native | `src/native/launcher_idle.rs` |  |
| ✅ | `src/native/locale-format.ts` | 76 | native | `src/native/locale_format.rs` |  |
| ✅ | `src/native/process-wait.ts` | 21 | native | `src/native/process_wait.rs` |  |
| ✅ | `src/native/productivity-sound.ts` | 15 | native | `src/native/productivity_sound.rs` |  |
| ✅ | `src/native/shell-events.ts` | 747 | native | `src/native/shell_events.rs` | hooks on the UI thread; registry/folder waits on one thread |
| ✅ | `src/native/shell-icon.ts` | 379 | native | `src/native/shell_icon.rs` | factory image, icon groups, PrivateExtractIcons, image lists |
| ✅ | `src/native/shell-item.ts` | 214 | native | `src/native/shell_item.rs`, `src/native/registry.rs` | item_strings, invoke_verb, known folders, program_of_app_id |
| ✅ | `src/native/status.ts` | 578 | native | `src/native/status.rs` | Core Audio with COM sinks, connectivity/route/WLAN notifications, keyboard layouts |
| ✅ | `src/native/system-menu.ts` | 32 | native | `src/native/app_info.rs` | popup_system_menu, sys_command |
| ✅ | `src/native/taskbar-buttons.ts` | 293 | native | `src/native/taskbar_buttons.rs` | typed UIA (windows-rs), cached search; handlers on UIA threads post to the UI thread; clients leaked so nothing releases UIA at exit |
| ✅ | `src/native/thermal.ts` | 237 | native | `src/native/thermal.rs` | D3DKMT and PDH loaded at run time |
| ✅ | `src/native/tray-host.ts` | 652 | native | `src/native/tray_host.rs` | Shell_TrayWnd tree on its own thread, forwarding to Explorer, thumb bars from shared memory, clicks and popups; PNG encoding not needed (pictures stay in memory) |
| ✅ | `src/native/version-info.ts` | 59 | native | `src/native/app_info.rs` | file_description |
| ✅ | `src/native/wide.ts` | 22 | native | `src/native/wide.rs` |  |
| ✅ | `src/native/win32.ts` | 738 | native | `src/native/win32.rs` | whole file |
| ➖ | `src/runtime/perf-probe.ts` | 173 | native |  | JS-runtime timing probe; native profiling instead |
| ✅ | `src/runtime/proc.ts` | 39 | native | `src/runtime/proc.rs` | run / output / hash |
| ✅ | `src/runtime/sqlite.ts` | 31 | native | `src/runtime/sqlite.rs` | winsqlite3.dll, no library of our own |
| ✅ | `src/services/actions-state.ts` | 252 | services | `src/services/actions_state.rs` | DDC/CI, the Recycle Bin query and the theme broadcast run off the UI thread; pictures (wallpaper grid and tile) decoded by WIC on the worker pool |
| ✅ | `src/services/ai-usage.ts` | 436 | services | `src/services/ai_usage.rs` | files, database and the request read on the worker pool |
| ✅ | `src/services/app-color.ts` | 202 | services | `src/services/app_color.rs` | debug hook `WINDOWSBAR_RS_DEMO_STRIP=rgb(…)` paints the strip without sampling; the Sweep wipe is in dock/view.rs (to do) |
| ✅ | `src/services/autostart.ts` | 122 | services | `src/services/autostart.rs` | task "WindowsBar-rs (user)" |
| ✅ | `src/services/badges.ts` | 109 | services | `src/services/badges.rs` | overlay badges, packaged apps' badges (notification database), Explorer's own buttons |
| ✅ | `src/services/clock-tooltip.ts` | 22 | services | `src/services/clock_tooltip.rs` | additional clocks in every clock tip |
| ✅ | `src/services/clock.ts` | 191 | services | `src/services/clock.rs` | local boundaries via the system time zone rules |
| ✅ | `src/services/exit.ts` | 13 | services | `src/services/exit.rs` |  |
| ✅ | `src/services/explorer-buttons.ts` | 197 | services | `src/services/explorer_buttons.rs` | reads and the watch run on workers, so the flyout pause (`pauseExplorerButtonsWhile`) is not needed; progress phrase also in Polish ("procent") |
| ✅ | `src/services/finance-providers.ts` | 798 | services | `src/services/finance_providers.rs` | promises as callbacks; money and prices as Intl pl-PL formats them; Polar's time zone from the clocks' zone list (UTC otherwise) |
| ✅ | `src/services/hardware-perf.ts` | 189 | services | `src/services/hardware_perf.rs` | pt-BR number formatting by hand |
| ✅ | `src/services/icons.ts` | 37 | services | `src/services/icons.rs` |  |
| ✅ | `src/services/launcher-screen-time.ts` | 261 | services | `src/services/launcher_screen_time.rs` | same screen-time.json shape, in the Rust config folder |
| ✅ | `src/services/launcher-shortcuts.ts` | 112 | services | `src/services/launcher_shortcuts.rs` | Polish "Odinstaluj" shortcuts skipped too |
| ✅ | `src/services/media.ts` | 249 | services | `src/services/media.rs`, `src/native/media.rs` | GSMTC sessions through WinRT on the worker pool, their events, artwork through WIC |
| ✅ | `src/services/online-http.ts` | 50 | services | `src/net/http.rs` | WinHTTP; gzip only (deflate aborted reads) |
| ✅ | `src/services/online-ical.ts` | 290 | services | `src/services/online_ical.rs` | TZIDs through Windows' ICU (icu.dll), the system zone database without it; `parse_date` for the APIs' ISO stamps |
| ✅ | `src/services/poller.ts` | 111 | services | `src/services/poller.rs` | lock/screen hooks wait for shell-events |
| ✅ | `src/services/providers2-gemini.ts` | 171 | services | `src/services/providers2_gemini.rs` | POSTs on a worker |
| ✅ | `src/services/providers2-keyed.ts` | 142 | services | `src/services/providers2_keyed.rs` |  |
| ✅ | `src/services/remote.ts` | 338 | services | `src/net/remote.rs` | HTTP-date Retry-After falls back to 60 s |
| ✅ | `src/services/status.ts` | 97 | services | `src/services/status.rs` |  |
| ✅ | `src/services/system.ts` | 47 | services | `src/services/system.rs` |  |
| ✅ | `src/services/taskbar-host.ts` | 522 | services | `src/services/taskbar_host.rs` | tray icons, promoted (NotifyIconSettings), overlays, progress, thumb bars, owner popups |
| ✅ | `src/services/taskbar-pins.ts` | 132 | services | `src/services/taskbar_pins.rs` | pins dir via the Roaming AppData known folder |
| ✅ | `src/services/taskbar-prefs.ts` | 194 | services | `src/services/taskbar_prefs.rs` | change triggers wait for shell-events |
| ✅ | `src/services/thermal.ts` | 134 | services | `src/services/thermal.rs` |  |
| ➖ | `src/services/updater.ts` | 126 | services |  | self-update from the original's GitHub releases: deliberately not ported |
| ✅ | `src/services/weather-media-forecast.ts` | 134 | services | `src/services/weather_media_forecast.rs` |  |
| ✅ | `src/services/weather.ts` | 117 | services | `src/services/weather.rs` |  |
| ✅ | `src/services/windows.ts` | 491 | services | `src/services/windows.rs` | start order from Explorer's buttons: read on a worker, the UI thread waits at most 400 ms |
| ✅ | `src/theme.ts` | 161 | app | `src/theme.rs` | `ui` getters become functions |
| ✅ | `src/widgets/brand-icons.tsx` | 47 | widget system | `src/widgets/brand_icons.rs` | all 16 marks; finance uses it too |
| ✅ | `src/widgets/builtin/actions/audio-output.tsx` | 76 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/brightness.tsx` | 50 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/index.ts` | 9 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/microphone.tsx` | 58 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/recycle-bin.tsx` | 77 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/shared.tsx` | 73 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/shell-actions.tsx` | 92 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/actions/wallpaper.tsx` | 68 | widgets | `src/widgets/builtin/actions.rs` |  |
| ✅ | `src/widgets/builtin/ai/index.ts` | 3 | widgets | `src/widgets/builtin/ai/mod.rs` |  |
| ✅ | `src/widgets/builtin/ai/shared.tsx` | 193 | widgets | `src/widgets/builtin/ai/mod.rs` | meter-row labels 26 px wide for "tydz." / "dzień" |
| ✅ | `src/widgets/builtin/ai/widgets.tsx` | 388 | widgets | `src/widgets/builtin/ai/widgets.rs` |  |
| ✅ | `src/widgets/builtin/apps.tsx` | 976 | widgets | `src/widgets/builtin/apps.rs` | buttons, glom layout, overflow grid, menus, Shift/Ctrl/middle clicks, window previews, badges, progress (also from Explorer's buttons), jump lists, drag to reorder, file drops, attention and progress pulses |
| ✅ | `src/widgets/builtin/clock-weather.tsx` | 103 | widgets | `src/widgets/builtin/clock_weather.rs` |  |
| ✅ | `src/widgets/builtin/clocks/calendar.tsx` | 189 | widgets | `src/widgets/builtin/clocks.rs` |  |
| ✅ | `src/widgets/builtin/clocks/digital.tsx` | 206 | widgets | `src/widgets/builtin/clocks.rs` |  |
| ✅ | `src/widgets/builtin/clocks/index.ts` | 5 | widgets | `src/widgets/builtin/clocks.rs` |  |
| ✅ | `src/widgets/builtin/clocks/shared.tsx` | 207 | widgets | `src/widgets/builtin/clocks.rs` |  |
| ✅ | `src/widgets/builtin/clocks/world.tsx` | 158 | widgets | `src/widgets/builtin/clocks.rs` |  |
| ✅ | `src/widgets/builtin/finance/index.ts` | 5 | widgets | `src/widgets/builtin/finance/mod.rs` |  |
| ✅ | `src/widgets/builtin/finance/markets.tsx` | 764 | widgets | `src/widgets/builtin/finance/markets.rs` | Binance links in Polish (/pl/) |
| ✅ | `src/widgets/builtin/finance/providers.tsx` | 177 | widgets | `src/widgets/builtin/finance/providers.rs` |  |
| ✅ | `src/widgets/builtin/finance/shared.tsx` | 866 | widgets | `src/widgets/builtin/finance/shared.rs` | brand marks from `src/widgets/brand_icons.rs` (online-ai's port, same file) |
| ✅ | `src/widgets/builtin/finance/total.tsx` | 263 | widgets | `src/widgets/builtin/finance/total.rs` |  |
| ✅ | `src/widgets/builtin/hardware/battery.tsx` | 363 | widgets | `src/widgets/builtin/hardware/battery.rs` | debug hook `WINDOWSBAR_RS_DEMO_BATTERY` shows the faces on a desktop |
| ✅ | `src/widgets/builtin/hardware/index.ts` | 12 | widgets | `src/widgets/builtin/hardware.rs` |  |
| ✅ | `src/widgets/builtin/hardware/network.tsx` | 83 | widgets | `src/widgets/builtin/hardware.rs` |  |
| ✅ | `src/widgets/builtin/hardware/rings.tsx` | 71 | widgets | `src/widgets/builtin/hardware.rs` |  |
| ✅ | `src/widgets/builtin/hardware/shared.tsx` | 115 | widgets | `src/widgets/builtin/hardware.rs`, `hardware/battery.rs` |  |
| ✅ | `src/widgets/builtin/hardware/storage.tsx` | 60 | widgets | `src/widgets/builtin/hardware.rs` |  |
| ✅ | `src/widgets/builtin/hardware/temperature.tsx` | 167 | widgets | `src/widgets/builtin/hardware.rs` |  |
| ✅ | `src/widgets/builtin/hardware/top.tsx` | 106 | widgets | `src/widgets/builtin/hardware.rs` |  |
| ✅ | `src/widgets/builtin/index.ts` | 46 | widgets | `src/widgets/builtin/mod.rs` | registers in the original's order (the gallery lists them so) |
| ✅ | `src/widgets/builtin/launcher/commands.tsx` | 62 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/launcher/day-timeline.tsx` | 129 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/launcher/index.ts` | 7 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/launcher/recent.tsx` | 69 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/launcher/screen-time.tsx` | 74 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/launcher/search.tsx` | 122 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/launcher/shared.tsx` | 41 | widgets | `src/widgets/builtin/launcher.rs` |  |
| ✅ | `src/widgets/builtin/now-playing.tsx` | 255 | widgets | `src/widgets/builtin/now_playing.rs` |  |
| ✅ | `src/widgets/builtin/online/calendar.tsx` | 177 | widgets | `src/widgets/builtin/online/calendar.rs` | feeds parsed on a worker |
| ✅ | `src/widgets/builtin/online/common.tsx` | 95 | widgets | `src/widgets/builtin/online/mod.rs` | pl-PL compact numbers ("1,3 tys.", "1,5 mln") |
| ✅ | `src/widgets/builtin/online/github.tsx` | 337 | widgets | `src/widgets/builtin/online/github.rs` |  |
| ✅ | `src/widgets/builtin/online/index.ts` | 6 | widgets | `src/widgets/builtin/online/mod.rs` |  |
| ✅ | `src/widgets/builtin/online/leetcode.tsx` | 131 | widgets | `src/widgets/builtin/online/leetcode.rs` |  |
| ✅ | `src/widgets/builtin/online/services.tsx` | 603 | widgets | `src/widgets/builtin/online/services.rs` | Linear, Supabase, Resend, Plausible, Dub |
| ✅ | `src/widgets/builtin/productivity/index.ts` | 9 | widgets | `src/widgets/builtin/productivity.rs` |  |
| ✅ | `src/widgets/builtin/productivity/notes.tsx` | 61 | widgets | `src/widgets/builtin/productivity.rs` | editing opens the gallery's widget settings (text fields), which wait for the gallery |
| ✅ | `src/widgets/builtin/productivity/pomodoro.tsx` | 173 | widgets | `src/widgets/builtin/productivity.rs` |  |
| ✅ | `src/widgets/builtin/productivity/progress.tsx` | 221 | widgets | `src/widgets/builtin/productivity.rs` |  |
| ✅ | `src/widgets/builtin/productivity/shared.tsx` | 104 | widgets | `src/widgets/builtin/productivity.rs` |  |
| ✅ | `src/widgets/builtin/productivity/stopwatch.tsx` | 129 | widgets | `src/widgets/builtin/productivity.rs` | tenths with the Polish decimal comma |
| ✅ | `src/widgets/builtin/productivity/tasks.ts` | 26 | widgets | `src/services/todos.rs` | with the routines (see below) |
| ✅ | `src/widgets/builtin/productivity/timer.tsx` | 153 | widgets | `src/widgets/builtin/productivity.rs` |  |
| ✅ | `src/widgets/builtin/productivity/todos.tsx` | 147 | widgets | `src/widgets/builtin/productivity.rs` | a click opens the to-do panel (see below) instead of the dock menu; the gallery's text field still edits the tasks |
| ✅ | `src/widgets/builtin/providers2/index.ts` | 5 | widgets | `src/widgets/builtin/providers2/mod.rs` | keeps private copies of the finance/shared pieces it uses until the finance port lands |
| ✅ | `src/widgets/builtin/providers2/keyed.tsx` | 281 | widgets | `src/widgets/builtin/providers2/keyed.rs` |  |
| ✅ | `src/widgets/builtin/providers2/local.tsx` | 182 | widgets | `src/widgets/builtin/providers2/local.rs` |  |
| ✅ | `src/widgets/builtin/revenue.tsx` | 156 | widgets | `src/widgets/builtin/revenue.rs` |  |
| ✅ | `src/widgets/builtin/start.tsx` | 335 | widgets | `src/widgets/builtin/start.rs` | the custom image logo through services/pictures.rs (WIC; SVG drawn by Direct2D) |
| ✅ | `src/widgets/builtin/system.tsx` | 63 | widgets | `src/widgets/builtin/system.rs` |  |
| ✅ | `src/widgets/builtin/tray-clock.tsx` | 72 | widgets | `src/widgets/builtin/tray_status.rs` | additional clocks in the tip come with services/clock-tooltip |
| ✅ | `src/widgets/builtin/tray-language.tsx` | 53 | widgets | `src/widgets/builtin/tray_status.rs` |  |
| ✅ | `src/widgets/builtin/tray-status.tsx` | 124 | widgets | `src/widgets/builtin/tray_status.rs` |  |
| ✅ | `src/widgets/builtin/tray.tsx` | 513 | widgets | `src/widgets/builtin/tray.rs` | row (Windows/all/none), saved order, clicks, owner popups and tips, hidden-icons grid flyout kept up during an app's context menu, drag between row and flyout and into a new order |
| ✅ | `src/widgets/builtin/weather-media/index.ts` | 4 | widgets | `src/widgets/builtin/weather_media.rs` |  |
| ✅ | `src/widgets/builtin/weather-media/media.tsx` | 222 | widgets | `src/widgets/builtin/weather_media.rs` |  |
| ✅ | `src/widgets/builtin/weather-media/shared.tsx` | 181 | widgets | `src/widgets/builtin/weather_media.rs` |  |
| ✅ | `src/widgets/builtin/weather-media/weather.tsx` | 309 | widgets | `src/widgets/builtin/weather_media.rs` |  |
| ✅ | `src/widgets/form.ts` | 15 | widget system | `src/widgets/mod.rs` |  |
| ✅ | `src/widgets/host.ts` | 126 | widget system | `src/widgets/host.rs` |  |
| ✅ | `src/widgets/magnify.ts` | 333 | widget system | `src/widgets/magnify.rs` |  |
| ✅ | `src/widgets/registry.ts` | 16 | widget system | `src/widgets/mod.rs` |  |
| ✅ | `src/widgets/settings.ts` | 57 | widget system | `src/widgets/mod.rs` |  |
| ✅ | `src/widgets/types.ts` | 96 | widget system | `src/widgets/mod.rs` | `define(meta, setup, view)` with typed state |
| ✅ | `src/widgets/ui.tsx` | 633 | widget system | `src/widgets/ui.rs` | tiles carry their widget when dragged in the dock |

Legend: ✅ ported · 🟡 partly ported · ⬜ to do · ➖ not needed in Rust.

## Devices, GPU and AI providers from opentaskbar (github.com/alztrk/opentaskbar, MIT)

| | Feature | Rust | Notes |
| --- | --- | --- | --- |
| ✅ | GPU usage ring (`SystemSensors.SampleGpuUsage`, `PdhCounterArray`) | `src/native/gpu_usage.rs`, `src/services/gpu_usage.rs`, `hardware-gpu-ring` in `src/widgets/builtin/hardware.rs` | busiest engine of the busiest GPU; D3DKMTQueryStatistics node running times first, the PDH `GPU Engine(*)\Utilization Percentage` counters as the fallback, as opentaskbar orders them (both agree within 0.1 % here) |
| ✅ | Wireless device batteries (`WirelessBatteryAggregator`, `BluetoothBatteryWidget`, providers) | `src/native/hid.rs`, `src/services/device_batteries/`, `hardware-device-batteries` in `src/widgets/builtin/hardware/devices.rs` | Bluetooth PnP `DEVPKEY_Bluetooth_Battery` + BLE GATT Battery Service (cached reads), Logitech HID++ 2.0, Razer, SteelSeries, Corsair, HyperX, XInput; only opentaskbar's battery/status queries; type icon, charging bolt, stale (30 min, dimmed), low threshold 10/20/30 %, refresh interval, passive-only mode; readings cached in `device-batteries.json`. Left out: G HUB / SteelSeries GG loopback fallbacks, ASUS ROG, Compx ATK/VXE, generic 2.4G keyboards and the standard HID battery usage, low-battery toasts (the dock has no notification service) |
| ✅ | AI usage: GitHub Copilot, OpenRouter, Antigravity, Cursor (`AiUsageService`, `AiUsageWidget`) | `src/services/ai_providers.rs`, `src/widgets/builtin/ai/providers.rs` (`ai-copilot`, `ai-openrouter`, `ai-antigravity`, `ai-cursor`) | Copilot: `github-copilot\apps.json`, then the GitHub CLI's Credential Manager entry / `hosts.yml` / `gh auth token`; OpenRouter: typed key (DPAPI), `OPENROUTER_API_KEY`, `~/.openrouter/auth.json`; Antigravity: `agy -p /usage`, then the `gemini:antigravity` Credential Manager sign-in. Cursor reads the Cursor app's own session from `state.vscdb` read-only and never refreshes it, instead of opentaskbar's browser PKCE sign-in |
| ✅ | API keys with DPAPI (`AiSecretStore`) | `src/services/secrets.rs`, `SettingKind::Secret` in `src/widgets/mod.rs`, its field in `src/gallery/widget_settings.rs` | `%LOCALAPPDATA%\windows-bar-rs\secrets\<name>.bin`; the field keeps the typed key in memory until "Zapisz", so it never reaches `config.json` |

## Beyond the original: opentaskbar's audio and network controls

Modelled on opentaskbar (C#/WPF, MIT). `--flyout-capture out.png sound|sound:out|sound:in|media|media:next|quick|wifi|quick:demo|wifi:demo` paints the flyouts offscreen (`src/devtest.rs`).

| Feature | Rust | Notes |
| --- | --- | --- |
| Per-app volume mixer, output and input devices | `src/native/audio_sessions.rs`, `src/services/audio_mixer.rs`, `src/menu/system_flyout.rs` | Core Audio sessions on the workers, read once a second while the sound flyout is open; default device through IPolicyConfig |
| Player volume | `src/native/audio_sessions.rs` (`match_rank`, `select`), `src/menu/media_flyout.rs`, `src/widgets/builtin/now_playing.rs` | GSMTC ID → session; ambiguous or missing: slider disabled, never the master volume |
| Wheel volume | `src/services/status.rs` (`wheel_volume`) | 2% a notch on the audio, status and microphone widgets |
| Quick toggles | `src/native/{radios,night_light,wifi}.rs`, `src/services/quick_settings.rs`, `src/widgets/builtin/quick_settings.rs` | Windows.Devices.Radios, Night Light's CloudStore record, WLAN list/connect; shortcuts to Windows' own quick settings |

## Beyond the original: Garmin Connect

Garmin has no API for personal use (its Health API is for approved businesses), so the dock signs in as the Garmin Connect iOS app does, after python-garminconnect (github.com/cyberjunky/python-garminconnect, MIT) as of 0.3.21 (November 2026). Garmin changed this sign-in in March 2026 and may again: the constants (client IDs, user agents, URLs) are at the top of `src/services/garmin.rs`.

| Feature | Rust | Notes |
| --- | --- | --- |
| Sign-in | `src/services/garmin.rs`, `Session` in `src/net/http.rs` | the mobile sign-in page (for its `SESSION` / `__cf_bm` cookies, in a WinHTTP session of its own), a 2–5 s pause, `sso.garmin.com/mobile/api/login`, the e-mail/SMS/app code through `mobile/api/mfa/verifyCode` when the account has two-step verification; the service ticket traded for DI OAuth2 tokens at `diauth.garmin.com`, which are refreshed 15 min before they expire. Only the mobile flow: python-garminconnect's widget and portal fallbacks, its curl_cffi TLS impersonation and its JWT_WEB cookie fallback are left out (WinHTTP's own TLS gets through the sign-in page) |
| Storage | `garmin-tokens` in `src/services/secrets.rs` | the tokens and the profile name as JSON, DPAPI; the password is used for the sign-in only and never stored; a refresh Garmin refuses signs the account out |
| Widget | `online-garmin` in `src/widgets/builtin/online/garmin.rs` | one account for every Garmin widget, read every 15 min while one is in the dock (`services::poller`); the main number and the small ones beside it are options; the sign-in form is a `SettingKind::Custom` in the widget's options |

## Beyond the original: the to-do panel and routines

| Feature | Rust | Notes |
| --- | --- | --- |
| To-do panel | `src/menu/todo_flyout.rs` | a window over the to-do tile, opened by a click on it (as the Start menu: it takes the keyboard, closes on Esc or a click elsewhere): today's routines and the tasks, a field that adds with Enter, ticking by a click on the row, edit and remove buttons on hover, a right-click menu (edit, move up/down, repeat daily, remove), the done tasks folded under "Ukończone", "Wyczyść ukończone". `--flyout-capture out.png todo|todo:routines|todo:menu|todo:empty` paints it offscreen, `--todo-test` drives it on screen |
| Routines | `src/services/todos.rs` | things done again on chosen weekdays (daily, workdays, weekends or any days), kept in the widget's `routines` option as `{text, days, done}` (a weekday mask and the local day numbers they were done on, 400 days back); each due day starts unticked, the streak counts due days in a row (today counts once done), the "Rutyny" page shows the weekdays as toggles and the last 7 days as dots. The tile and its progress count today's routines with the tasks |
| Strikethrough | `strike` in `src/ui/style.rs`, `src/ui/text.rs` | DirectWrite's own strikethrough on the text layout, for the done items |
