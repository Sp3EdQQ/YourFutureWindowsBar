//! One dock per user (Tarve's `requestSingleInstance`): a named mutex marks the running dock; a
//! second launch hands its arguments over (WM_COPYDATA to the dock's shell-events window) and exits.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA};
use windows::core::{PCWSTR, w};

/// `dwData` of the hand-over message.
pub const COPY_ARGS: usize = 0x5742_5253; // "WBRS"

type Handler = Rc<dyn Fn(Vec<String>)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// True when this process is the first: it holds the mutex until it exits.
pub fn claim() -> bool {
    unsafe {
        // Development: `WINDOWSBAR_RS_INSTANCE=x` runs beside a dock that cannot be reached.
        #[cfg(debug_assertions)]
        if let Ok(suffix) = std::env::var("WINDOWSBAR_RS_INSTANCE") {
            let name = crate::native::wide::encode_wide(&format!("Local\\WindowsBarRs.Dock.{suffix}"));
            let mutex: Result<HANDLE, _> = CreateMutexW(None, true, crate::native::wide::pcwstr(&name));
            return mutex.is_err() || GetLastError() != ERROR_ALREADY_EXISTS;
        }
        let mutex: Result<HANDLE, _> = CreateMutexW(None, true, w!("Local\\WindowsBarRs.Dock"));
        if mutex.is_err() {
            return true;
        }
        // Kept open (leaked) for the life of the process.
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// Hands `args` to the running dock; false when it cannot be reached.
pub fn forward(args: &[String]) -> bool {
    unsafe {
        let Ok(target) = FindWindowW(w!("WindowsBarRsShellEvents"), PCWSTR::null()) else {
            return false;
        };
        if target.is_invalid() {
            return false;
        }
        let payload = args.join("\0");
        let data = COPYDATASTRUCT {
            dwData: COPY_ARGS,
            cbData: payload.len() as u32,
            lpData: payload.as_ptr() as *mut _,
        };
        let mut result = 0usize;
        SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut result),
        )
        .0 != 0
    }
}

/// What the running dock does with a second launch's arguments.
pub fn on_second_instance(f: impl Fn(Vec<String>) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(f)));
}

pub(crate) fn second_instance(args: Vec<String>) {
    if let Some(h) = HANDLER.with(|h| h.borrow().clone()) {
        crate::rt::guard("instance", || h(args));
    }
}
