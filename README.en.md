# WindowsBar

<a href="README.md"><img src="zrzuty/jezyk/pl.svg" alt="Polski" height="34"></a> <a href="README.en.md"><img src="zrzuty/jezyk/en-wybrany.svg" alt="English (selected)" height="34"></a>

## Contents

- [What it does](#what-it-does)
- [How to install](#how-to-install)
- [How to use](#how-to-use)
- [Help](#help)
- [Technology](#technology)

## What it does

Does your Windows 11 taskbar only show icons and a clock? This program replaces it with a bar that can also hold the weather, your music, a calendar and anything else you want at hand.

For example, next to your open apps you can see what is playing, how much memory is in use and how much battery your headphones have left. Hover over an app to preview its windows. Drag one app onto another to group them.

The normal taskbar lets you change very little. This one goes on any edge of the screen, and you can hide it, resize it and dress it in one of the ready-made themes. When you close it, the Windows taskbar comes back.

## How to install

1. Download **windows-bar-rs.exe** from the [latest release](https://github.com/Sp3EdQQ/YourFutureWindowsBar/releases/latest).
2. Move the file to a folder of its own, for example `C:\WindowsBar`.
3. Run it. If Windows shows a warning, click **More info**, then **Run anyway**. It appears because the program has no paid signature.

You need 64-bit Windows 11. There is nothing else to install.

The program is in Polish. The button names below come with a translation.

## How to use

1. Right-click an empty spot on the bar and choose **Widżety…** (Widgets). Click **Dodaj** (Add) next to the ones you want.
2. Drag them along the bar to where you want them. While that window is open, the red “−” removes a widget.
3. From the same menu choose **Ustawienia paska…** (Bar settings) to change the position, size, hiding and theme.
4. Turn on **Uruchamiaj z systemem Windows** (Start with Windows) to have the bar appear with your computer.

There are about 100 widgets: clocks, weather, music, volume, computer status, tasks, notes, currency and stock prices, calendars, GitHub, Garmin, AI assistant limits and more. Some of them, such as GitHub, ask for your account details.

## Help

- **The Windows taskbar didn't come back:** press Win+R and type the path to the program followed by `--restore`, for example `"C:\WindowsBar\windows-bar-rs.exe" --restore`.
- **You want the normal taskbar back:** right-click an empty spot on the bar and choose **Zamknij WindowsBar** (Close WindowsBar).
- **Something doesn't work:** [describe the problem](https://github.com/Sp3EdQQ/YourFutureWindowsBar/issues) and attach `windows-bar-rs.log` from the `%APPDATA%\windows-bar-rs` folder.
- **Updating:** close the bar and replace the exe with the newer one. The program doesn't update itself, and your settings stay.
- **Removing:** turn off **Uruchamiaj z systemem Windows**, close the bar and delete the exe. Settings are in `%APPDATA%\windows-bar-rs`, saved keys in `%LOCALAPPDATA%\windows-bar-rs`.

## Technology

The program is written in Rust. Direct2D and DirectWrite draw it on DirectComposition, and the Taffy library works out the layout. Fonts and themes are inside the single exe. Only widgets that need the internet use it, such as weather (Open-Meteo) and prices. Keys to your accounts are encrypted with DPAPI, the protection built into Windows, and never reach the settings file.

### One program instead of a runtime in the background

This bar is a native version of windows-bar, a project written in TypeScript. A program like that needs a JavaScript runtime, which has to keep running for as long as the bar does.

Here every function was rewritten in Rust, together with the engine for windows, layout and animation. It behaves the same, without the extra runtime. [PORTING.md](PORTING.md) shows file by file what came from where and explains the technical decisions.

### The Windows taskbar always comes back

A program that hides the taskbar can crash and leave you without one.

- **A second process keeps watch.** If the bar stops working, it brings back the Windows taskbar and the screen space.
- **There is an emergency exit.** `--restore` works even when the program isn't running.

### Command line options

Only one bar runs at a time. Starting the program again opens its settings.

| Option | What it does |
|---|---|
| `--settings` | opens the settings |
| `--widgets` | opens the list of widgets |
| `--quit` | closes the bar |
| `--restore` | brings the Windows taskbar back |
| `--autostart on\|off` | turns starting with Windows on or off |
| `--probe` | prints what the program read from this computer |
| `--dock-bench [frames]` | measures how long drawing the bar takes |

Put your own themes in `%APPDATA%\windows-bar-rs\themes\<name>`. The format is the same as in [opentaskbar](https://github.com/alztrk/opentaskbar).

### Building from source

You need [Rust](https://rustup.rs) with the GNU toolchain. Visual Studio is not needed.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo build --release
```

The finished file appears in `target\release\windows-bar-rs.exe`. Running it hides the Windows taskbar straight away.

`cargo run` starts a debug build that logs to the console. It can draw the bar to a PNG file without touching one that is already running:

```powershell
cargo run -- --dock-capture dock.png
```

`--gallery-capture` (settings) and `--flyout-capture` (fly-out panels) work the same way, while `--engine-test`, `--hotkey-check` and `--backup-check` test mouse input, shortcuts and backups. They read your real settings, so for experiments point `APPDATA` at a folder with a copy.

The code is formatted with `rustfmt`. GitHub Actions builds the exe on every change to `master`, and a tag matching the version in `Cargo.toml`, such as `v0.1.0`, publishes a release with the file and its checksum.

| Folder | Contents |
|---|---|
| `src/ui`, `src/rt.rs` | engine for windows, layout, drawing and animation, and the event loop |
| `src/native` | Windows features: tray icons, window previews, sound, Wi-Fi |
| `src/services` | data for the widgets |
| `src/dock`, `src/menu`, `src/gallery` | the bar, menus and the settings window |
| `src/widgets` | the widgets |
| `assets` | fonts, icon and themes |

### Third-party parts

- [Inter](https://github.com/rsms/inter) font, [SIL Open Font License 1.1](assets/fonts/LICENSE.txt).
- The themes, default colours and some features are modelled on [opentaskbar](https://github.com/alztrk/opentaskbar), [MIT License](assets/themes/LICENSE-opentaskbar.txt).
- [Lucide](https://lucide.dev) icons, ISC License.
