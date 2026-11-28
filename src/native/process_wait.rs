//! Port of `src/native/process-wait.ts`.

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// Blocks until process `pid` has ended (or `timeout_ms` passes); returns at once when it is gone already.
pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    if pid == 0 {
        return;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return;
        };
        WaitForSingleObject(handle, timeout_ms);
        let _ = CloseHandle(handle);
    }
}
