//! Port of `src/services/exit.ts`: exit handlers and a clean exit.

use std::cell::RefCell;

type Handler = Box<dyn FnOnce()>;

thread_local! {
    static HANDLERS: RefCell<Vec<(u64, Handler)>> = const { RefCell::new(Vec::new()) };
    static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Registers synchronous cleanup run by `exit_app`; returns the unregister function.
pub fn on_exit(f: impl FnOnce() + 'static) -> crate::util::Unsub {
    let id = NEXT.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    HANDLERS.with(|h| h.borrow_mut().push((id, Box::new(f))));
    Box::new(move || HANDLERS.with(|h| h.borrow_mut().retain(|(i, _)| *i != id)))
}

/// Runs the exit handlers (each guarded), writes a pending config save, and exits with `code`.
pub fn exit_app(code: i32) -> ! {
    let handlers = HANDLERS.with(|h| std::mem::take(&mut *h.borrow_mut()));
    for (_, handler) in handlers {
        crate::rt::guard("exit", handler);
    }
    crate::config::flush();
    crate::ui::shutdown();
    std::process::exit(code)
}
