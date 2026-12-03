//! Port of `src/services/autostart.ts`.
//!
//! "Start with Windows" through a Task Scheduler task with a logon trigger, chosen over the
//! per-user Run key: Explorer starts the Run key's apps one after another, throttled, long after
//! logon, while a logon task starts the dock as the session starts. The cost: the dock is not
//! listed under Settings > Apps > Startup; the task can be turned off in Task Scheduler, and this
//! switch follows that (the task's Enabled flag).
//!
//! The task is registered, read and deleted through the Task Scheduler API, in-process, rather
//! than by starting schtasks.exe: Microsoft Defender's behaviour ML flags an unsigned exe that
//! spawns `schtasks /Create` (`Behavior:Win32/Execution.A!ml`), the usual way malware persists.
//!
//! Names differ from the original ("WindowsBar-rs") so both can be installed side by side.
//! All functions block (a COM call to the Task Scheduler service): call them from a worker
//! (`rt::spawn`) on the UI path.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, VARIANT_FALSE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows_core::{BSTR, VARIANT};

use crate::native::registry::{delete_user_value, read_user_binary, read_user_string};

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
const NAME: &str = "WindowsBar-rs";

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

/// COM on the calling thread for one call: the multithreaded apartment (a worker is in it
/// already, the `--autostart` job's main thread is not), each successful init balanced by an
/// uninit on drop. A thread already in a single-threaded apartment (`RPC_E_CHANGED_MODE`) keeps
/// it, without an uninit: the Task Scheduler API works there too.
struct Com(bool);

impl Com {
    fn init() -> Self {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Task Scheduler's root folder, on this PC as the current user. Declare a `Com` before it, so
/// the folder is released before COM is left.
fn root() -> windows_core::Result<ITaskFolder> {
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let none = VARIANT::default();
        service.Connect(&none, &none, &none, &none)?;
        service.GetFolder(&BSTR::from("\\"))
    }
}

fn not_found(error: &windows_core::Error) -> bool {
    error.code() == ERROR_FILE_NOT_FOUND.to_hresult()
}

/// Creates the task `name` from `definition`, or replaces it, to run as the signed-in user.
fn register(name: &str, definition: &str) -> windows_core::Result<()> {
    let _com = Com::init();
    let none = VARIANT::default();
    unsafe {
        root()?.RegisterTask(
            &BSTR::from(name),
            &BSTR::from(definition),
            TASK_CREATE_OR_UPDATE.0,
            &none,
            &none,
            TASK_LOGON_INTERACTIVE_TOKEN,
            &none,
        )?;
    }
    Ok(())
}

/// Deletes the task `name`; one that does not exist is not an error.
fn delete(name: &str) -> windows_core::Result<()> {
    let _com = Com::init();
    match unsafe { root()?.DeleteTask(&BSTR::from(name), 0) } {
        Err(error) if !not_found(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Whether the task `name` exists and is enabled.
fn enabled(name: &str) -> windows_core::Result<bool> {
    let _com = Com::init();
    match unsafe { root()?.GetTask(&BSTR::from(name)) } {
        Ok(task) => Ok(unsafe { task.Enabled()? } != VARIANT_FALSE),
        Err(error) if not_found(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn remove_run_entry() {
    delete_user_value(RUN, NAME);
    delete_user_value(APPROVED, NAME);
}

pub fn set_autostart(on: bool) {
    remove_run_entry();
    let name = task_name();
    let done = if on {
        register(&name, &task_xml())
    } else {
        delete(&name)
    };
    if let Err(error) = done {
        let job = if on { "register" } else { "delete" };
        elog!("[autostart] {job} the logon task failed: {error}");
    }
}

/// On when the logon task exists and is enabled (it can be turned off in Task Scheduler).
pub fn read_autostart() -> bool {
    enabled(&task_name()).unwrap_or_else(|error| {
        elog!("[autostart] reading the logon task failed: {error}");
        false
    })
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
    fn task_xml_escapes_paths() {
        assert_eq!(xml(r#"C:\a&b "x""#), r"C:\a&amp;b &quot;x&quot;");
        assert!(task_xml().contains("<LogonType>InteractiveToken</LogonType>"));
    }

    /// Registers, reads and deletes a throwaway logon task (never the dock's own) through the
    /// real Task Scheduler.
    #[test]
    #[ignore]
    fn registers_reads_and_deletes_a_task() {
        let name = format!("{NAME} test ({})", std::process::id());
        eprintln!("task: {name}");
        // Deleted even when an assert fails: a stray logon task would start the test exe.
        struct Cleanup<'a>(&'a str);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = delete(self.0);
            }
        }
        let _cleanup = Cleanup(&name);

        assert!(!enabled(&name).unwrap(), "no task yet");
        delete(&name).expect("deleting a missing task is not an error");
        register(&name, &task_xml()).expect("registered");
        assert!(enabled(&name).unwrap(), "registered tasks are enabled");
        register(&name, &task_xml()).expect("registered again (replaced)");
        assert!(enabled(&name).unwrap());

        // Turned off in Task Scheduler: read as off.
        unsafe {
            let _com = Com::init();
            let task = root().unwrap().GetTask(&BSTR::from(name.as_str())).unwrap();
            task.SetEnabled(VARIANT_FALSE).unwrap();
        }
        assert!(!enabled(&name).unwrap(), "a disabled task reads as off");

        delete(&name).expect("deleted");
        assert!(!enabled(&name).unwrap(), "a deleted task reads as off");
    }
}
