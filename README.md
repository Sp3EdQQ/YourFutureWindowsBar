# windows-bar-rs

A dock with widgets that replaces the Windows 11 taskbar, written in Rust.

It is a native port of **windows-bar**, a TypeScript taskbar, done function by function so that it
behaves the same but runs without a JavaScript runtime. It draws with Direct2D and DirectWrite on
DirectComposition. Everything it needs, fonts and themes included, is built into a single `.exe`.
The interface is in Polish.

> [PORTING.md](PORTING.md) maps every file of the TypeScript original to its Rust port, records
> the technical decisions, and lists the features added on top of the original.

## Download

Get `windows-bar-rs.exe` from the
[latest release](https://github.com/Sp3EdQQ/YourFutureWindowsBar/releases/latest) and run it. It is
one portable exe for Windows 11 x64: no installer, and nothing else to install (neither Rust nor
the Visual C++ runtime). Running it starts the dock and hides Windows' taskbar.

- The exe is not signed, so on first run SmartScreen may say "Windows protected your PC". Click
  **More info**, then **Run anyway**. The release also has a `.sha256` file to compare with
  `Get-FileHash windows-bar-rs.exe`.
- To quit, right-click an empty spot on the dock and choose **Zamknij WindowsBar**, or run
  `windows-bar-rs.exe --quit`. Windows' taskbar comes back when the dock closes; if it ever does
  not, run `windows-bar-rs.exe --restore`.
- Settings live in `%APPDATA%\windows-bar-rs` (see [Files](#files)), not next to the exe.
- Move the exe to a folder of its own before you turn on "start with Windows": the autostart entry
  starts the exe from where it is.
- To build it yourself, see [Requirements](#requirements) and [Build and run](#build-and-run).

## Features

**The dock**

- Takes over from Windows' taskbar: Explorer's taskbar stays hidden while the dock runs. If the
  dock dies, a watchdog process brings the taskbar back.
- Sits on any screen edge, with its own alignment, size presets and scale. It can float, with a
  macOS-style magnification effect.
- Auto-hide: off, smart (it hides when a window touches it) or always.
- Optional docks on the other displays, a second row of widgets, and a second bar along the
  opposite edge of the screen.
- The strip under a floating dock takes on the colour of the app in front.

**Apps and the shell**

- Running windows and taskbar pins, with live DWM thumbnail previews, Aero Peek, jump lists,
  badges, progress bars and thumbnail toolbars.
- Drag to reorder, drop files on apps, hold one app on another to group them, folder stacks, a
  bounce when an app starts.
- The notification area is hosted in the dock, with a flyout for hidden icons. Network, volume,
  battery, keyboard layout and clock sit next to it.
- Start, Search, Task View with virtual desktops, and Show desktop.

**Widgets**

| Group | Widgets |
| --- | --- |
| Clocks | digital, world clocks, calendar, clock with weather |
| Weather and media | Open-Meteo forecast, now playing with a media flyout and the player's own volume |
| Sound and quick settings | per-app volume mixer, output and input devices, Wi-Fi, Bluetooth, Night Light |
| Hardware | CPU, RAM and GPU rings, temperatures, storage, network, top processes, battery, wireless device batteries (Bluetooth, Logitech, Razer, SteelSeries, Corsair, HyperX, Xbox controllers) |
| Productivity | pomodoro, timer, stopwatch, tasks, to-dos, notes, progress |
| Launcher | search, commands, recent files, screen time, day timeline |
| Actions | audio output, microphone, brightness, Recycle Bin, wallpaper, shell actions |
| Finance | markets, crypto, stocks, watchlist, currencies, totals with a chart panel, revenue (Stripe and other providers), XTB account |
| Online | GitHub, LeetCode, iCal calendars, Linear, Supabase, Resend, Plausible, Dub, Garmin Connect (steps, Body Battery, sleep, resting heart rate, stress, training readiness, HRV, last activity) |
| AI usage | Claude, ChatGPT (Codex), Gemini CLI, GitHub Copilot, OpenRouter, Cursor, Antigravity, OpenCode, DeepSeek, Z.ai |

**Look and settings**

- A settings window with a widget gallery, the dock's settings and a theme page.
- Themes: a default palette and six bundled packs (Catppuccin, Gruvbox, Nord, Prism, Solarized,
  Tokyo Night). You can add your own themes and icon packs in
  [opentaskbar](https://github.com/alztrk/opentaskbar)'s format.
- Light and dark mode, and glass materials for the bar, widgets and popups.
- Keyboard shortcuts, focus mode, dock profiles, settings backup, start with Windows.
- API keys are encrypted with DPAPI and never written to `config.json`.

## Requirements

- Windows 11, 64-bit.
- To build: Rust stable with the GNU toolchain (`x86_64-pc-windows-gnu`). Visual Studio is not
  needed.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
```

## Build and run

```powershell
cargo build --release
```

The program is then at `target\release\windows-bar-rs.exe`. Running it starts the dock and hides
Windows' taskbar. `cargo run` starts a debug build, which logs to the console.

Only one dock runs per user: starting the program again opens the settings window of the dock that
is already running.

### Command line

| Option | What it does |
| --- | --- |
| `--settings` | opens the dock's settings |
| `--widgets` | opens the widget gallery |
| `--quit` | closes the running dock |
| `--restore` | brings Windows' taskbar back, closing a running dock first; works with no dock running too |
| `--autostart on\|off` | turns "start with Windows" on or off, then exits |
| `--probe` | prints what the dock reads on this PC (settings, scale, taskbar preferences) |
| `--dock-bench [frames]` | measures the dock's frame cost offscreen while a pointer moves across its icons |

If the taskbar does not come back for any reason, run:

```powershell
windows-bar-rs.exe --restore
```

## Files

| What | Where |
| --- | --- |
| Settings | `%APPDATA%\windows-bar-rs\config.json` (on first start, the TypeScript original's `%APPDATA%\windows-bar\config.json` is imported if it exists) |
| Log (release build) | `%APPDATA%\windows-bar-rs\windows-bar-rs.log` |
| Your own themes | `%APPDATA%\windows-bar-rs\themes\<name>\` |
| API keys, the Garmin sign-in tokens | `%LOCALAPPDATA%\windows-bar-rs\secrets\` (DPAPI) |

## Development

Debug builds have extra options that draw parts of the app to a PNG without touching a dock that is
already running:

| Option | What it draws or tests |
| --- | --- |
| `--snapshot out.png [scale]` | the UI engine's test scene |
| `--demo`, `--demo-capture out.png` | the UI engine in a real window |
| `--engine-test` | runs input through the engine in a real window |
| `--dock-capture out.png [edit]` | the dock, optionally in edit mode |
| `--gallery-capture out.png [settings\|<widget id>]` | the settings window or a widget's settings |
| `--gallery-live out.png [settings\|themes]` | the real settings window on screen, screenshot once it settles |
| `--flyout-capture out.png sound\|media\|quick\|wifi…` | the flyouts |
| `--hotkey-check` | registers a shortcut, presses it, and says whether it arrived |
| `--backup-check dir` | exports a backup, switches profiles and imports it back |

The capture options read the live `config.json`. To test with other settings, point `APPDATA` at a
scratch folder that holds a copy of `windows-bar-rs\config.json`.

```powershell
cargo run -- --dock-capture dock.png
```

Code style: `rustfmt` with `max_width = 120` ([rustfmt.toml](rustfmt.toml)). Code comments are in
English, the user interface is in Polish.

`build.rs` embeds the icon (`assets/icon.ico`) and the version from `Cargo.toml` into the exe.
GitHub Actions builds the release exe on every push and pull request to `master`
([build.yml](.github/workflows/build.yml)). Pushing a tag that matches the version in `Cargo.toml`,
such as `v0.1.0`, publishes a GitHub Release with the exe and its checksum
([release.yml](.github/workflows/release.yml)).

### Layout

| Folder | Contents |
| --- | --- |
| `src/ui` | the UI engine: element tree, styles, Taffy layout, DirectWrite text, Direct2D painting, windows, input, animations, controls |
| `src/rt.rs` | the event loop: Win32 messages, JavaScript-style timers, a worker pool |
| `src/native` | Windows APIs: shell, tray, DWM, audio, Wi-Fi, HID, media, jump lists… |
| `src/services` | what the widgets read: windows, pins, status, weather, finance, AI usage… |
| `src/dock` | the dock's view and state, the other displays' docks, the second bar |
| `src/widgets` | the widget system and the built-in widgets (`builtin/`) |
| `src/menu` | menus, tips, flyouts, window previews, the chart panel |
| `src/gallery` | the settings window: widgets, settings, themes |
| `assets` | fonts, the tray icon and the bundled themes (all built into the `.exe`) |

## Third-party

- [Inter](https://github.com/rsms/inter) font, SIL Open Font License 1.1
  ([assets/fonts/LICENSE.txt](assets/fonts/LICENSE.txt)).
- Theme packs, the default palette and several features (GPU ring, device batteries, AI providers,
  sound and network flyouts) are modelled on [opentaskbar](https://github.com/alztrk/opentaskbar),
  MIT License ([assets/themes/LICENSE-opentaskbar.txt](assets/themes/LICENSE-opentaskbar.txt)).
- [Lucide](https://lucide.dev) icons, ISC License.
