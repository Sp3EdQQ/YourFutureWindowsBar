//! Port of `src/services/remote.ts`: remote data (weather, rates, APIs) refreshed on a period, each
//! refresh as cheap as the server allows, the way a browser's HTTP cache does:
//!  - Cache-Control max-age (minus Age) is honoured: within it the answer comes from memory.
//!  - ETag / Last-Modified are sent back: an unchanged resource costs a 304 without a body.
//!  - Retry-After on 429/503 (and GitHub's X-RateLimit-Reset at 0 remaining) holds that origin.
//!  - Requests for the same resource in flight at once are shared.
//!
//! `refresh_loop` runs the period: it rests while the dock is covered, backs off after failures and
//! retries at once when the network is back or after sleep. The cache and the loops live on the UI
//! thread; the requests run on workers.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::http::{HttpError, Response, request};
use crate::native::shell_events::{ShellEvent, on_shell_event};
use crate::rt;
use crate::services::poller::{dock_covered, on_dock_covered_change};
use crate::util::{Listeners, Unsub, subscribe};

const TIMEOUT_MS: u32 = 15_000;
const MAX_ENTRIES: usize = 64;

#[derive(Clone, Debug)]
pub struct RemoteResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub text: String,
    /// The server answered 304: the body is the one kept from before.
    pub not_modified: bool,
}

impl RemoteResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone)]
struct Entry {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    etag: Option<String>,
    last_modified: Option<String>,
    fresh_until: Instant,
}

type Waiter = Box<dyn FnOnce(Result<RemoteResponse, HttpError>)>;

#[derive(Default)]
struct Cache {
    entries: Vec<(String, Entry)>,
    inflight: HashMap<String, Vec<Waiter>>,
    held_until: HashMap<String, Instant>,
    offline: bool,
}

/// Counters for measuring (REMOTE_DEBUG=1 logs each request).
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteStats {
    pub sent: u64,
    pub not_modified: u64,
    pub from_memory: u64,
    pub shared: u64,
    pub failed: u64,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    static STATS: Cell<RemoteStats> = Cell::new(RemoteStats::default());
    static BACK: Listeners<()> = Listeners::default();
    static WAKE: Listeners<Wake> = Listeners::default();
    static WAKE_SUB: RefCell<Option<Unsub>> = const { RefCell::new(None) };
    static SETTLE: Cell<Option<rt::TimerId>> = const { Cell::new(None) };
    static PENDING_WAKE: RefCell<Vec<Wake>> = const { RefCell::new(Vec::new()) };
}

pub fn remote_stats() -> RemoteStats {
    STATS.with(Cell::get)
}

fn stat(f: impl FnOnce(&mut RemoteStats)) {
    STATS.with(|s| {
        let mut v = s.get();
        f(&mut v);
        s.set(v);
    });
}

/// Runs `f` when a request reaches the network again after one failed to.
pub fn on_network_back(f: impl Fn() + 'static) -> Unsub {
    subscribe(&BACK, move |_| f())
}

fn reached() {
    let was = CACHE.with(|c| std::mem::replace(&mut c.borrow_mut().offline, false));
    if was {
        BACK.with(|l| l.emit(&()));
    }
}

/// What the system said since the last settle: an address changed, or the PC woke up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Network,
    Resume,
}

/// Addresses change in bursts (DHCP, IPv6 privacy addresses) and DNS follows a moment later.
const SETTLE_MS: u64 = 2_000;

fn on_system_wake(f: impl Fn(Wake) + 'static) -> Unsub {
    let off = subscribe(&WAKE, move |w| f(*w));
    if WAKE_SUB.with(|s| s.borrow().is_none()) {
        let sub = on_shell_event(|e| {
            let w = match e {
                ShellEvent::Network => Wake::Network,
                ShellEvent::Resume => Wake::Resume,
                _ => return,
            };
            PENDING_WAKE.with(|p| {
                let mut p = p.borrow_mut();
                if !p.contains(&w) {
                    p.push(w);
                }
            });
            SETTLE.with(rt::clear_slot);
            let t = rt::set_timeout(SETTLE_MS, || {
                SETTLE.with(|s| s.set(None));
                let reasons = PENDING_WAKE.with(|p| std::mem::take(&mut *p.borrow_mut()));
                if reasons.contains(&Wake::Resume) {
                    CACHE.with(|c| c.borrow_mut().offline = false);
                }
                for r in reasons {
                    WAKE.with(|l| l.emit(&r));
                }
            });
            SETTLE.with(|s| s.set(Some(t)));
        });
        WAKE_SUB.with(|s| *s.borrow_mut() = Some(sub));
    }
    Box::new(move || {
        off();
        if WAKE.with(|l| l.len()) == 0
            && let Some(sub) = WAKE_SUB.with(|s| s.borrow_mut().take())
        {
            sub();
            SETTLE.with(rt::clear_slot);
            PENDING_WAKE.with(|p| p.borrow_mut().clear());
        }
    })
}

fn max_age(headers: &[(String, String)]) -> Duration {
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    let cc = get("cache-control").unwrap_or("").to_ascii_lowercase();
    if cc.contains("no-store") || cc.contains("no-cache") {
        return Duration::ZERO;
    }
    let Some(at) = cc.find("max-age=") else {
        return Duration::ZERO;
    };
    // `(?:^|[,\s])max-age=`: not part of another directive (s-maxage).
    if at > 0 && !matches!(cc.as_bytes()[at - 1], b',' | b' ' | b'\t') {
        return Duration::ZERO;
    }
    let digits: String = cc[at + 8..].chars().take_while(char::is_ascii_digit).collect();
    let Ok(age) = digits.parse::<u64>() else {
        return Duration::ZERO;
    };
    let already = get("age").and_then(|a| a.trim().parse::<u64>().ok()).unwrap_or(0);
    Duration::from_secs(age.saturating_sub(already))
}

fn retry_after(headers: &[(String, String)]) -> Duration {
    let Some(v) = headers.iter().find(|(k, _)| k == "retry-after").map(|(_, v)| v.trim()) else {
        return Duration::from_secs(60);
    };
    if let Ok(s) = v.parse::<f64>() {
        return Duration::from_secs_f64(s.max(0.0));
    }
    // An HTTP date: not parsed here; a minute, as the original's fallback.
    Duration::from_secs(60)
}

fn origin(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let scheme = url.split_once("://").map_or("https", |(s, _)| s);
    format!("{scheme}://{host}")
}

fn response(e: &Entry, not_modified: bool) -> RemoteResponse {
    RemoteResponse {
        status: e.status,
        headers: e.headers.clone(),
        text: e.body.clone(),
        not_modified,
    }
}

fn finish(key: &str, result: Result<RemoteResponse, HttpError>) {
    let waiters = CACHE.with(|c| c.borrow_mut().inflight.remove(key)).unwrap_or_default();
    for w in waiters {
        let r = result.clone();
        rt::guard("remote", || w(r));
    }
}

fn store(key: &str, url: &str, res: Response, prior: Option<Entry>) -> RemoteResponse {
    let now = Instant::now();
    if res.status == 304
        && let Some(mut entry) = prior
    {
        stat(|s| s.not_modified += 1);
        entry.fresh_until = now + max_age(&res.headers);
        let out = response(&entry, true);
        CACHE.with(|c| {
            let mut c = c.borrow_mut();
            c.entries.retain(|(k, _)| k != key);
            c.entries.push((key.to_string(), entry));
        });
        return out;
    }
    let o = origin(url);
    if res.status == 429 || res.status == 503 {
        CACHE.with(|c| c.borrow_mut().held_until.insert(o, now + retry_after(&res.headers)));
    } else if res.status == 403 && res.header("x-ratelimit-remaining") == Some("0") {
        let reset = res
            .header("x-ratelimit-reset")
            .and_then(|r| r.parse::<f64>().ok())
            .unwrap_or(0.0)
            * 1000.0;
        let wait = reset - crate::services::clock::now_ms();
        if wait > 0.0 {
            CACHE.with(|c| {
                c.borrow_mut()
                    .held_until
                    .insert(o, now + Duration::from_millis(wait as u64))
            });
        }
    }
    let next = Entry {
        status: res.status,
        etag: res.header("etag").map(str::to_string),
        last_modified: res.header("last-modified").map(str::to_string),
        fresh_until: now + max_age(&res.headers),
        body: res.text(),
        headers: res.headers,
    };
    let out = response(&next, false);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.entries.retain(|(k, _)| k != key);
        let ok = (200..300).contains(&next.status);
        if ok && (next.etag.is_some() || next.last_modified.is_some() || next.fresh_until > now) {
            c.entries.push((key.to_string(), next));
            if c.entries.len() > MAX_ENTRIES {
                c.entries.remove(0);
            }
        }
    });
    out
}

/// A GET through the cache rules above; requests for the same URL and headers in flight are shared.
pub fn remote_get(
    url: &str,
    headers: &[(&str, &str)],
    label: &str,
    done: impl FnOnce(Result<RemoteResponse, HttpError>) + 'static,
) {
    let headers: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let key = format!("{url}\n{headers:?}");
    let shared = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        match c.inflight.get_mut(&key) {
            Some(list) => {
                list.push(Box::new(done));
                true
            }
            None => {
                c.inflight.insert(key.clone(), vec![Box::new(done)]);
                false
            }
        }
    });
    if shared {
        stat(|s| s.shared += 1);
        return;
    }
    let o = origin(url);
    let now = Instant::now();
    if CACHE.with(|c| c.borrow().held_until.get(&o).is_some_and(|t| *t > now)) {
        let label = label.to_string();
        return finish(
            &key,
            Err(HttpError {
                status: 429,
                message: format!("{label} 429"),
            }),
        );
    }
    let entry = CACHE.with(|c| {
        c.borrow()
            .entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, e)| e.clone())
    });
    if let Some(e) = &entry
        && e.fresh_until > now
    {
        stat(|s| s.from_memory += 1);
        return finish(&key, Ok(response(e, false)));
    }
    let mut sent = headers.clone();
    if let Some(e) = &entry {
        if let Some(t) = &e.etag {
            sent.push(("If-None-Match".into(), t.clone()));
        }
        if let Some(t) = &e.last_modified {
            sent.push(("If-Modified-Since".into(), t.clone()));
        }
    }
    stat(|s| s.sent += 1);
    let debug = std::env::var_os("REMOTE_DEBUG").is_some();
    let (url_w, label_w) = (url.to_string(), label.to_string());
    rt::spawn(
        move || request("GET", &url_w, &sent, None, TIMEOUT_MS),
        move |result| match result {
            Err(error) => {
                stat(|s| s.failed += 1);
                CACHE.with(|c| c.borrow_mut().offline = true);
                finish(&key, Err(error));
            }
            Ok(res) => {
                reached();
                if debug {
                    elog!("[remote] {} {label_w} {}", res.status, url_owned_prefix(&key));
                }
                let url = key.split('\n').next().unwrap_or("").to_string();
                let out = store(&key, &url, res, entry);
                finish(&key, Ok(out));
            }
        },
    );
}

fn url_owned_prefix(key: &str) -> String {
    key.split('\n').next().unwrap_or("").chars().take(100).collect()
}

/// `remoteGet` + JSON, failing with `HttpError("<label> <status>: <detail>")` like `get_json`.
pub fn remote_json(
    url: &str,
    headers: &[(&str, &str)],
    label: &str,
    done: impl FnOnce(Result<(Value, RemoteResponse), HttpError>) + 'static,
) {
    let mut h: Vec<(&str, &str)> = vec![("Accept", "application/json")];
    h.extend_from_slice(headers);
    let label = label.to_string();
    remote_get(url, &h, &label.clone(), move |r| {
        done(r.and_then(|res| {
            if !res.ok() {
                let detail: String = res.text.chars().take(160).collect();
                let message = if detail.is_empty() {
                    format!("{label} {}", res.status)
                } else {
                    format!("{label} {}: {detail}", res.status)
                };
                return Err(HttpError {
                    status: res.status,
                    message,
                });
            }
            serde_json::from_str(&res.text)
                .map(|v| (v, res.clone()))
                .map_err(|e| HttpError {
                    status: res.status,
                    message: format!("{label}: {e}"),
                })
        }))
    });
}

/// "Atualizar agora": the next request revalidates even what max-age still covers.
pub fn expire_remote() {
    let past = Instant::now();
    CACHE.with(|c| {
        c.borrow_mut()
            .entries
            .iter_mut()
            .for_each(|(_, e)| e.fresh_until = past)
    });
}

/// The URL of rel="next" in a Link header (GitHub pagination).
pub fn next_link_of(res: &RemoteResponse) -> Option<String> {
    super::http::next_link(res.header("link"))
}

// ---------------------------------------------------------------- refresh loops

/// What a run reports: Ok (or Err with the reason, logged) when it finished.
pub type Done = Box<dyn FnOnce(Result<(), String>)>;

/// One run of a loop: start the work, call `done` when it ends (from the UI thread).
pub type Run = Rc<dyn Fn(Done)>;

pub struct RefreshOptions {
    /// The period in ms; read after each run (a setting, or when the source says it changes next).
    pub every: Rc<dyn Fn() -> u64>,
    /// Read after each run: true when it failed without an error (a widget that shows its error).
    pub failed: Option<Rc<dyn Fn() -> bool>>,
    pub label: String,
}

impl RefreshOptions {
    pub fn every(ms: u64, label: &str) -> RefreshOptions {
        RefreshOptions {
            every: Rc::new(move || ms),
            failed: None,
            label: label.into(),
        }
    }
}

/// Backed-off retries never wait longer than this (or the period, when it is longer).
const BACKOFF_CAP: u64 = 60 * 60_000;

struct LoopState {
    run: Run,
    options: RefreshOptions,
    timer: Option<rt::TimerId>,
    running: bool,
    stopped: bool,
    missed: bool,
    fails: u32,
    again: bool,
    due_at: Option<Instant>,
    subs: Vec<Unsub>,
}

/// A running refresh loop; `now` runs it at once, `stop` ends it.
#[derive(Clone)]
pub struct RefreshLoop(Rc<RefCell<LoopState>>);

fn delay(s: &LoopState) -> u64 {
    let base = (s.options.every)();
    if s.fails == 0 {
        return base;
    }
    (base.saturating_mul(1u64 << s.fails.min(20))).min(base.max(BACKOFF_CAP))
}

fn arm(l: &RefreshLoop, ms: u64) {
    let wait = ms.max(1000);
    let weak = Rc::downgrade(&l.0);
    let t = rt::set_timeout(wait, move || {
        if let Some(s) = weak.upgrade() {
            fire(&RefreshLoop(s));
        }
    });
    let mut s = l.0.borrow_mut();
    if let Some(old) = s.timer.replace(t) {
        rt::clear(old);
    }
    s.due_at = Some(Instant::now() + Duration::from_millis(wait));
}

fn fire(l: &RefreshLoop) {
    if l.0.borrow().stopped {
        return;
    }
    if dock_covered() {
        l.0.borrow_mut().missed = true;
    } else {
        tick(l, false);
    }
}

fn tick(l: &RefreshLoop, rerun: bool) {
    {
        let mut s = l.0.borrow_mut();
        if s.running {
            s.again |= rerun;
            return;
        }
        if let Some(t) = s.timer.take() {
            rt::clear(t);
        }
        s.due_at = None;
        s.missed = false;
        s.running = true;
    }
    let run = l.0.borrow().run.clone();
    let me = l.clone();
    let done: Done = Box::new(move |result| {
        let failed = match result {
            Err(e) => {
                elog!("{} {e}", me.0.borrow().options.label);
                true
            }
            Ok(()) => me.0.borrow().options.failed.as_ref().is_some_and(|f| f()),
        };
        let (stopped, again) = {
            let mut s = me.0.borrow_mut();
            s.fails = if failed { s.fails + 1 } else { 0 };
            s.running = false;
            (s.stopped, std::mem::replace(&mut s.again, false))
        };
        if stopped {
            return;
        }
        if again {
            return tick(&me, false);
        }
        let d = delay(&me.0.borrow());
        arm(&me, d);
    });
    if rt::guard("refresh", || run(done)).is_none() {
        // The run panicked before handing over `done`: count a failure and carry on.
        let mut s = l.0.borrow_mut();
        s.running = false;
        s.fails += 1;
        drop(s);
        let d = delay(&l.0.borrow());
        arm(l, d);
    }
}

/// Runs `run` now and again every period (a one-shot timer re-armed after each run, so runs never
/// overlap). While nothing can be seen a due run waits for the dock to come back. After n failures
/// in a row the wait is every·2^n (up to an hour); the network coming back or a resume ends it.
pub fn refresh_loop(run: Run, options: RefreshOptions) -> RefreshLoop {
    let l = RefreshLoop(Rc::new(RefCell::new(LoopState {
        run,
        options,
        timer: None,
        running: false,
        stopped: false,
        missed: false,
        fails: 0,
        again: false,
        due_at: None,
        subs: Vec::new(),
    })));
    let weak = Rc::downgrade(&l.0);
    let w1 = weak.clone();
    let covered = on_dock_covered_change(move || {
        let Some(s) = w1.upgrade() else { return };
        let l = RefreshLoop(s);
        let go = {
            let s = l.0.borrow();
            !s.stopped && s.missed && !dock_covered()
        };
        if go {
            tick(&l, false);
        }
    });
    let w2 = weak.clone();
    let back = on_network_back(move || {
        let Some(s) = w2.upgrade() else { return };
        let l = RefreshLoop(s);
        let (stopped, fails, running) = {
            let s = l.0.borrow();
            (s.stopped, s.fails, s.running)
        };
        if stopped || fails == 0 || running {
            return;
        }
        if dock_covered() {
            l.0.borrow_mut().missed = true;
        } else {
            tick(&l, false);
        }
    });
    let w3 = weak.clone();
    let wake = on_system_wake(move |reason| {
        let Some(s) = w3.upgrade() else { return };
        let l = RefreshLoop(s);
        let due = {
            let s = l.0.borrow();
            if s.stopped || s.running {
                return;
            }
            s.fails > 0 || (reason == Wake::Resume && s.due_at.is_some_and(|t| Instant::now() >= t))
        };
        if !due {
            return;
        }
        l.0.borrow_mut().fails = 0;
        if dock_covered() {
            l.0.borrow_mut().missed = true;
        } else {
            tick(&l, false);
        }
    });
    l.0.borrow_mut().subs = vec![covered, back, wake];
    tick(&l, false);
    l
}

impl RefreshLoop {
    /// Runs now (a setting changed, "Atualizar agora"); the period restarts from here.
    pub fn now(&self) {
        tick(self, true);
    }
    pub fn stop(&self) {
        let subs = {
            let mut s = self.0.borrow_mut();
            s.stopped = true;
            if let Some(t) = s.timer.take() {
                rt::clear(t);
            }
            std::mem::take(&mut s.subs)
        };
        for off in subs {
            off();
        }
    }
}

/// A refresh loop owned by a widget instance: stopped with it.
pub fn refresh_widget(
    ctx: &crate::widgets::Ctx,
    every: Rc<dyn Fn() -> u64>,
    run: Run,
    failed: Option<Rc<dyn Fn() -> bool>>,
) -> RefreshLoop {
    let l = refresh_loop(
        run,
        RefreshOptions {
            every,
            failed,
            label: "[widget]".into(),
        },
    );
    let stop = l.clone();
    ctx.on_dispose(move || stop.stop());
    l
}

/// Runs `l` again about a second after the widget's own settings stop changing. They are saved as
/// they are typed, so a typed key does not fire a request per keystroke. Ends with the widget.
pub fn reload_on_settings(ctx: &crate::widgets::Ctx, l: &RefreshLoop) {
    let signature = {
        let c = ctx.clone();
        move || Value::Object(c.config_map()).to_string()
    };
    let applied = Rc::new(RefCell::new(signature()));
    let settle: Rc<Cell<Option<rt::TimerId>>> = Rc::new(Cell::new(None));
    let weak = Rc::downgrade(&l.0);
    let s = settle.clone();
    let off = crate::config::on_config_saved(move || {
        rt::clear_slot(&s);
        let (signature, applied, weak, slot) = (signature.clone(), applied.clone(), weak.clone(), s.clone());
        s.set(Some(rt::set_timeout(1000, move || {
            slot.set(None);
            let sig = signature();
            if *applied.borrow() == sig {
                return;
            }
            *applied.borrow_mut() = sig;
            if let Some(state) = weak.upgrade() {
                RefreshLoop(state).now();
            }
        })));
    });
    ctx.on_dispose(move || {
        off();
        rt::clear_slot(&settle);
    });
}

/// A refresh loop shared by whoever acquires it: it runs while there is at least one user.
#[derive(Clone)]
pub struct SharedRefresh(Rc<SharedInner>);

struct SharedInner {
    run: Run,
    every: Rc<dyn Fn() -> u64>,
    label: String,
    users: Cell<u32>,
    lp: RefCell<Option<RefreshLoop>>,
}

pub fn shared_refresh(run: Run, every: Rc<dyn Fn() -> u64>, label: &str) -> SharedRefresh {
    SharedRefresh(Rc::new(SharedInner {
        run,
        every,
        label: label.into(),
        users: Cell::new(0),
        lp: RefCell::new(None),
    }))
}

impl SharedRefresh {
    pub fn acquire(&self) -> Unsub {
        let i = self.0.clone();
        i.users.set(i.users.get() + 1);
        if i.users.get() == 1 {
            let l = refresh_loop(
                i.run.clone(),
                RefreshOptions {
                    every: i.every.clone(),
                    failed: None,
                    label: i.label.clone(),
                },
            );
            *i.lp.borrow_mut() = Some(l);
        }
        let released = Cell::new(false);
        Box::new(move || {
            if released.replace(true) {
                return;
            }
            i.users.set(i.users.get() - 1);
            if i.users.get() == 0
                && let Some(l) = i.lp.borrow_mut().take()
            {
                l.stop();
            }
        })
    }

    pub fn now(&self) {
        if let Some(l) = self.0.lp.borrow().as_ref() {
            l.now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_headers() {
        let h = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            max_age(&h(&[("cache-control", "public, max-age=60"), ("age", "10")])),
            Duration::from_secs(50)
        );
        assert_eq!(max_age(&h(&[("cache-control", "s-maxage=60")])), Duration::ZERO);
        assert_eq!(
            max_age(&h(&[("cache-control", "no-cache, max-age=60")])),
            Duration::ZERO
        );
        assert_eq!(retry_after(&h(&[("retry-after", "5")])), Duration::from_secs(5));
        assert_eq!(origin("https://api.github.com/x?y"), "https://api.github.com");
    }
}
