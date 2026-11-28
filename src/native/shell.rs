//! `launch` of `src/services/windows.ts` (the rest of that file comes with the apps widget).

/// Starts a program, a pinned shortcut, a document or a URI (ms-settings:, shell:AppsFolder\…)
/// with ShellExecute, as the taskbar does; a bare program starts in its own folder.
pub fn launch(path: &str) {
    launch_with_args(path, "");
}

/// `launch` with a command line for the program ("" for none).
pub fn launch_with_args(path: &str, args: &str) {
    let lower = path.to_ascii_lowercase();
    let is_exe = lower.len() > 3 && lower.as_bytes()[1] == b':' && lower.ends_with(".exe");
    let dir = if is_exe {
        std::path::Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    };
    if !super::desktop::open_with_args(path, args, dir.as_deref(), "open") {
        elog!("[windows] could not open {path}");
    }
}

/// `launch` with the "runas" verb (the UAC prompt).
pub fn launch_as_admin(path: &str) {
    if !super::desktop::open_uri(path, None, "runas") {
        elog!("[windows] could not open as administrator {path}");
    }
}
