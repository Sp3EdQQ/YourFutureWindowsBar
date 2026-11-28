//! Port of `src/services/poller.ts`: shared poll loops that rest while nobody can see the dock.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use crate::rt::{self, TimerId};
use crate::util::{Listeners, Unsub, subscribe};

#[derive(Default)]
struct Cover {
    fullscreen: bool,
    locked: bool,
    screen_off: bool,
    covered: bool,
    away: bool,
}

thread_local! {
    static COVER: RefCell<Cover> = RefCell::new(Cover::default());
    static COVER_LISTENERS: Listeners<()> = Listeners::default();
}

fn update() {
    let changed = COVER.with(|c| {
        let mut c = c.borrow_mut();
        let away = c.locked || c.screen_off;
        let covered = c.fullscreen || away;
        if away == c.away && covered == c.covered {
            return false;
        }
        c.away = away;
        c.covered = covered;
        true
    });
    if changed {
        COVER_LISTENERS.with(|l| l.emit(&()));
    }
}

/// The dock stepped behind a full-screen app (DockWindow.checkFullscreen) or came back. While it is
/// covered nothing it draws can be seen, so pollers rest; each catches up once when it returns.
pub fn set_dock_covered(on: bool) {
    COVER.with(|c| c.borrow_mut().fullscreen = on);
    update();
}

/// The session locked (WM_WTSSESSION_CHANGE): shell-events calls this.
pub fn set_session_locked(locked: bool) {
    COVER.with(|c| c.borrow_mut().locked = locked);
    update();
}

/// The display went off or on (GUID_CONSOLE_DISPLAY_STATE): shell-events calls this.
pub fn set_screen_on(on: bool) {
    COVER.with(|c| c.borrow_mut().screen_off = !on);
    update();
}

/// Follows the session lock and the display state from the shell events (the original
/// subscribed at module load).
pub fn init() {
    use crate::native::shell_events::{ShellEvent, on_shell_event};
    std::mem::forget(on_shell_event(|e| match e {
        ShellEvent::Session { locked } => set_session_locked(*locked),
        ShellEvent::Screen { on } => set_screen_on(*on),
        _ => {}
    }));
}

/// True while nothing the dock draws can be seen: behind a full-screen app, session locked or display off.
pub fn dock_covered() -> bool {
    COVER.with(|c| c.borrow().covered)
}

/// True while the session is locked or the display is off: even `while_covered` work rests.
pub fn dock_away() -> bool {
    COVER.with(|c| c.borrow().away)
}

/// Called when the dock is covered or uncovered, or the session goes away or comes back.
pub fn on_dock_covered_change(f: impl Fn() + 'static) -> Unsub {
    subscribe(&COVER_LISTENERS, move |_| f())
}

/// Handed to each tick. A synchronous tick lets it drop at its end; an asynchronous one moves it
/// into its completion (e.g. the `done` of `rt::spawn`): until it is dropped, due ticks are skipped,
/// as the original skips a tick while the last one's promise is still pending.
pub struct TickGuard(Rc<Cell<bool>>);

impl Drop for TickGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

struct State {
    ms: u64,
    while_covered: bool,
    users: Cell<u32>,
    timer: Cell<Option<TimerId>>,
    pending: Rc<Cell<bool>>,
    last_run: Cell<Option<Instant>>,
    was_resting: Cell<bool>,
    tick: Box<dyn Fn(TickGuard)>,
}

/// A shared poll loop that only runs while something uses it, and rests while the dock is covered
/// by a full-screen app (`while_covered` keeps it going: screen time counts the game in front) and
/// while the session is locked or the display is off (always).
#[derive(Clone)]
pub struct Poller(Rc<State>);

impl Poller {
    pub fn new(ms: u64, while_covered: bool, tick: impl Fn(TickGuard) + 'static) -> Self {
        let state = Rc::new(State {
            ms,
            while_covered,
            users: Cell::new(0),
            timer: Cell::new(None),
            pending: Rc::new(Cell::new(false)),
            last_run: Cell::new(None),
            was_resting: Cell::new(false),
            tick: Box::new(tick),
        });
        state.was_resting.set(resting(&state));
        let weak = Rc::downgrade(&state);
        // Lives as long as the process, as the original's module-level subscription.
        std::mem::forget(on_dock_covered_change(move || {
            let Some(state) = weak.upgrade() else { return };
            let now = resting(&state);
            if now == state.was_resting.get() {
                return;
            }
            state.was_resting.set(now);
            if state.users.get() > 0 {
                start(&state);
            }
        }));
        Poller(state)
    }

    /// Starts polling (if needed); returns the release function.
    pub fn acquire(&self) -> Unsub {
        let state = self.0.clone();
        state.users.set(state.users.get() + 1);
        if state.users.get() == 1 {
            state.last_run.set(None);
            start(&state);
        }
        let released = Cell::new(false);
        Box::new(move || {
            if released.replace(true) {
                return;
            }
            state.users.set(state.users.get() - 1);
            if state.users.get() == 0 {
                rt::clear_slot(&state.timer);
            }
        })
    }

    /// Runs the tick now (a manual refresh), unless one is still pending.
    pub fn run_now(&self) {
        run(&self.0);
    }
}

fn resting(state: &State) -> bool {
    dock_away() || (dock_covered() && !state.while_covered)
}

fn run(state: &Rc<State>) {
    if state.pending.get() {
        return;
    }
    state.last_run.set(Some(Instant::now()));
    state.pending.set(true);
    let guard = TickGuard(state.pending.clone());
    rt::guard("poller", || (state.tick)(guard));
}

fn start(state: &Rc<State>) {
    rt::clear_slot(&state.timer);
    if state.users.get() == 0 || resting(state) {
        return;
    }
    // Back from full screen: read at once only when a tick was missed.
    let missed = state
        .last_run
        .get()
        .is_none_or(|at| at.elapsed().as_millis() as u64 >= state.ms);
    if missed {
        run(state);
    }
    let weak = Rc::downgrade(state);
    let id = rt::set_interval(state.ms, move || {
        if let Some(state) = weak.upgrade() {
            run(&state);
        }
    });
    state.timer.set(Some(id));
}
