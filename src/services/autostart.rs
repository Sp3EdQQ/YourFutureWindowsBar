//! Port of `src/services/autostart.ts`.
//!
//! "Start with Windows" through a Task Scheduler task with a logon trigger, chosen over the
//! per-user Run key: Explorer starts the Run key's apps one after another, throttled, long after
//! logon, while a logon task starts the dock as the session starts. The cost: the dock is not
//! listed under Settings > Apps > Startup; the task can be turned off in Task Scheduler, and this
//! switch follows that (the task's Enabled flag).
//!
//! Names differ from the original ("WindowsBar-rs") so both can be installed side by side.
//! All functions block (schtasks): call them from a worker (`rt::spawn`) on the UI path.

use std::path::PathBuf;

use crate::native::registry::{delete_user_value, read_user_binary, read_user_string};
use crate::runtime::proc::output;

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
const NAME: &str = "WindowsBar-rs";

fn schtasks() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    PathBuf::from(root)
        .join("System32")
        .join("schtasks.exe")
        .to_string_lossy()
        .into_owned()
}

fn user() -> String {
    let name = std::env::var("USERNAME").unwrap_or_default();
    match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{name}"),
        _ => name,
    }
}

/// One task per user: Task Scheduler's root folder is shared by every account on the PC.
fn task_name() -> String {
    format!(
        "{NAME} ({})",
        std::env::var("USERNAME").unwrap_or_else(|_| "user".into())
    )
}

/// The exe starts itself, in its own folder (a task otherwise starts in System32).
fn command() -> (String, String) {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    (exe.to_string_lossy().into_owned(), dir)
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The task: at this user's logon, no delay, as the user (no elevation), on battery too, never
/// stopped for running long, normal priority (a task's default, 7, is below normal for CPU and I/O),
/// one dock at a time.
fn task_xml() -> String {
    let (exe, dir) = command();
    let user = xml(&user());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts WindowsBar (Rust) when you sign in.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><WorkingDirectory>{}</WorkingDirectory></Exec></Actions>
</Task>"#,
        xml(&exe),
        xml(&dir)
    )
}

fn remove_run_entry() {
    delete_user_value(RUN, NAME);
    delete_user_value(APPROVED, NAME);
}

pub fn set_autostart(on: bool) {
    remove_run_entry();
    let schtasks = schtasks();
    let name = task_name();
    if !on {
        let _ = output(&[&schtasks, "/Delete", "/TN", &name, "/F"]);
        return;
    }
    // schtasks reads the definition from a UTF-16 file.
    let file = std::env::temp_dir().join(format!("windowsbar-rs-task-{}.xml", std::process::id()));
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(task_xml().encode_utf16().flat_map(|u| u.to_le_bytes()));
    if let Err(error) = std::fs::write(&file, bytes) {
        elog!("[autostart] {error}");
        return;
    }
    let path = file.to_string_lossy().into_owned();
    match output(&[&schtasks, "/Create", "/TN", &name, "/XML", &path, "/F"]) {
        Ok(out) if out.code != 0 => elog!("[autostart] schtasks /Create failed: {}", out.code),
        Err(error) => elog!("[autostart] schtasks /Create failed: {error}"),
        _ => {}
    }
    let _ = std::fs::remove_file(&file);
}

/// The `<Enabled>` flags of a task's XML, in order.
fn enabled_flags(text: &str) -> Vec<bool> {
    let mut flags = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("<Enabled>") {
        rest = &rest[at + "<Enabled>".len()..];
        if rest.starts_with("true</Enabled>") {
            flags.push(true);
        } else if rest.starts_with("false</Enabled>") {
            flags.push(false);
        }
    }
    flags
}

/// On when the logon task exists and is enabled (it can be turned off in Task Scheduler).
pub fn read_autostart() -> bool {
    let Ok(out) = output(&[&schtasks(), "/Query", "/TN", &task_name(), "/XML"]) else {
        return false;
    };
    if out.code != 0 {
        return false;
    }
    // The task's own <Enabled> is the last one, in <Settings>; the trigger's comes first.
    enabled_flags(&out.stdout).last().copied().unwrap_or(true)
}

/// A dock started with the Run key: its entry becomes the logon task (only if it was on).
pub fn migrate_autostart() {
    let Some(text) = read_user_string(RUN, NAME) else {
        return;
    };
    if text.is_empty() {
        return remove_run_entry();
    }
    // No StartupApproved entry means enabled; an odd first byte (3) means the user turned it off.
    let on = read_user_binary(APPROVED, NAME).is_none_or(|approved| approved.first().is_none_or(|b| b & 1 == 0));
    if on {
        set_autostart(true);
    } else {
        remove_run_entry();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_flag_is_the_last_enabled() {
        let text = "<LogonTrigger><Enabled>true</Enabled></LogonTrigger><Settings><Enabled>false</Enabled></Settings>";
        assert_eq!(enabled_flags(text), vec![true, false]);
        assert_eq!(enabled_flags("<Task/>"), Vec::<bool>::new());
    }

    #[test]
    fn task_xml_escapes_paths() {
        assert_eq!(xml(r#"C:\a&b "x""#), r"C:\a&amp;b &quot;x&quot;");
        assert!(task_xml().contains("<LogonType>InteractiveToken</LogonType>"));
    }
}
