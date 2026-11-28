//! Port of `src/services/ai-usage.ts`: usage limits of the AI coding tools the user already has,
//! read from what those tools keep on disk (read-only; nothing here ever writes their files):
//! - Claude Code: OAuth login in `~/.claude/.credentials.json`; the limits come from the endpoint
//!   Claude Code's own `/usage` uses (api.anthropic.com/api/oauth/usage); the token is only ever sent
//!   there. The model mix comes from the transcripts in `~/.claude/projects/**/*.jsonl`. With no
//!   usable login there (only the desktop app is used, or the CLI has not renewed its token), the
//!   last reading the Claude desktop app took itself stands in: it keeps the 5 h and weekly shares
//!   in `plan-usage-history.json` (no reset times, and only as fresh as its last reading).
//! - Codex CLI: every `token_count` event in `~/.codex/sessions/YYYY/MM/DD/*.jsonl` carries the
//!   account's `rate_limits` (5 h primary, weekly secondary) as the server reported them.
//! - OpenCode: no limits are stored locally (it talks to many providers); its own SQLite database
//!   (`~/.local/share/opencode/opencode.db`) gives the tokens, cost and models used.
//!
//! The files and the request are read on the worker pool; the results land in `AI_USAGE` on the UI
//! thread.

use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::native::shell_events::{WatchId, acquire_watch, on_watch_change};
use crate::rt;
use crate::runtime::sqlite::ReadonlyDatabase;
use crate::services::clock::now_ms;
use crate::services::online_ical::parse_date;
use crate::services::poller::{Poller, TickGuard};
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UsageWindow {
    /// 0–100.
    pub used: u32,
    /// Epoch ms, or None when unknown.
    pub resets_at: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UsageStatus {
    #[default]
    Loading,
    Ok,
    Missing,
    Expired,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelShare {
    pub model: String,
    /// 0–100 of the tokens in the period.
    pub share: u32,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct LimitUsage {
    pub status: UsageStatus,
    /// Short Polish reason when status isn't ok.
    pub note: String,
    pub plan: String,
    pub session: Option<UsageWindow>,
    pub weekly: Option<UsageWindow>,
    /// Claude only: the weekly Opus/Sonnet sub-limit when the plan has one, with its label.
    pub weekly_model: Option<(UsageWindow, String)>,
    pub updated: f64,
    /// Claude only: the numbers are the desktop app's last reading, not a live one; `updated` is
    /// when the app took it.
    pub from_app: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct LocalUsage {
    pub status: UsageStatus,
    pub note: String,
    /// Tokens in the last 5 hours and 7 days.
    pub tokens_5h: f64,
    pub tokens_7d: f64,
    pub cost_5h: f64,
    pub cost_7d: f64,
    pub messages_7d: u64,
    pub top: Vec<ModelShare>,
    pub updated: f64,
}

/// What the AI widgets show (the original's `aiUsage` store).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AiUsage {
    pub claude: LimitUsage,
    /// Model mix of Claude Code over the last 7 days (local transcripts).
    pub claude_models: Vec<ModelShare>,
    pub codex: LimitUsage,
    pub opencode: LocalUsage,
}

thread_local! {
    pub static AI_USAGE: Store<AiUsage> = Store::default();
    static CLAUDE_BUSY: Cell<bool> = const { Cell::new(false) };
    static MODELS_BUSY: Cell<bool> = const { Cell::new(false) };
    static CODEX_BUSY: Cell<bool> = const { Cell::new(false) };
    static OC_BUSY: Cell<bool> = const { Cell::new(false) };
    static POLLERS: OnceCell<Pollers> = const { OnceCell::new() };
}

pub fn ai_usage() -> AiUsage {
    AI_USAGE.with(|u| u.get().clone())
}

fn update(f: impl FnOnce(&mut AiUsage)) {
    AI_USAGE.with(|u| u.update(f));
}

const HOUR: f64 = 3_600_000.0;
const WEEK: f64 = 7.0 * 24.0 * HOUR;

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn claude_dir() -> PathBuf {
    env_dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home().join(".claude"))
}
fn codex_dir() -> PathBuf {
    env_dir("CODEX_HOME").unwrap_or_else(|| home().join(".codex"))
}
fn opencode_db() -> PathBuf {
    env_dir("XDG_DATA_HOME")
        .unwrap_or_else(|| home().join(".local").join("share"))
        .join("opencode")
        .join("opencode.db")
}

/// Bytes [from, to) of a file.
fn read_range(path: &Path, from: u64, to: u64) -> std::io::Result<Vec<u8>> {
    let mut f = fs::File::open(path)?;
    f.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::with_capacity(to.saturating_sub(from) as usize);
    f.take(to.saturating_sub(from)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn mtime(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// (name, is a directory) of a folder's entries; none when it cannot be read.
fn entries(dir: &Path) -> Vec<(String, bool)> {
    fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| {
                    let dir = e.file_type().is_ok_and(|t| t.is_dir());
                    (e.file_name().to_string_lossy().into_owned(), dir)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A window whose reset time has passed starts over at 0 %.
pub fn fresh(window: Option<UsageWindow>, now: f64) -> Option<UsageWindow> {
    match window {
        Some(w) if w.resets_at.is_some_and(|r| r <= now) => Some(UsageWindow {
            used: 0,
            resets_at: None,
        }),
        w => w,
    }
}

fn clamp_pct(v: f64) -> u32 {
    js_round(v).clamp(0.0, 100.0) as u32
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// A run of ASCII digits at the start of `s`.
fn digit_run(s: &str) -> &str {
    &s[..s.bytes().take_while(u8::is_ascii_digit).count()]
}

/// The friendly name of a Claude model id at `at` (just after "claude-"), as the original's regex
/// `claude-(?:(\d+)-(\d+)-)?(opus|sonnet|haiku)(?:-(\d+)(?:-(\d{1,2})(?!\d))?)?` reads it.
fn claude_label_at(id: &str, at: usize) -> Option<String> {
    let rest = &id[at..];
    let family_at = |s: &str| -> Option<usize> {
        ["opus", "sonnet", "haiku"]
            .iter()
            .find(|f| s.len() >= f.len() && s[..f.len()].eq_ignore_ascii_case(f))
            .map(|f| f.len())
    };
    // (\d+)-(\d+)- before the family, when a family follows it.
    let mut lead = None;
    let d1 = digit_run(rest);
    if !d1.is_empty() && rest[d1.len()..].starts_with('-') {
        let r = &rest[d1.len() + 1..];
        let d2 = digit_run(r);
        if !d2.is_empty() && r[d2.len()..].starts_with('-') && family_at(&r[d2.len() + 1..]).is_some() {
            lead = Some((d1, d2, &r[d2.len() + 1..]));
        }
    }
    let after_lead = lead.map_or(rest, |(_, _, r)| r);
    let flen = family_at(after_lead)?;
    let family = capitalize(&after_lead[..flen]);
    let tail = &after_lead[flen..];
    let mut v4 = None;
    let mut v5 = None;
    if let Some(t) = tail.strip_prefix('-') {
        let d4 = digit_run(t);
        if !d4.is_empty() {
            v4 = Some(d4);
            if let Some(t) = t[d4.len()..].strip_prefix('-') {
                let d5 = digit_run(t);
                if (1..=2).contains(&d5.len()) {
                    v5 = Some(d5);
                }
            }
        }
    }
    let version = match (lead, v4, v5) {
        (Some((a, b, _)), _, _) => format!("{a}.{b}"),
        (None, Some(a), Some(b)) => format!("{a}.{b}"),
        (None, Some(a), None) => a.to_string(),
        _ => String::new(),
    };
    Some(if version.is_empty() {
        family
    } else {
        format!("{family} {version}")
    })
}

/// Friendly model names: "claude-opus-4-5-20251101" -> "Opus 4.5"; others lose their "provider/".
pub fn model_label(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("claude-") {
        let at = from + pos + "claude-".len();
        if let Some(label) = claude_label_at(id, at) {
            return label;
        }
        from += pos + 1;
    }
    id.rsplit('/').next().unwrap_or(id).to_string()
}

/// The top `limit` models by tokens, as rounded shares (ties keep first-seen order).
fn shares(tally: &[(String, f64)], limit: usize) -> Vec<ModelShare> {
    let total: f64 = tally.iter().map(|(_, n)| n).sum();
    if total == 0.0 {
        return Vec::new();
    }
    let mut sorted = tally.to_vec();
    sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    sorted
        .into_iter()
        .take(limit)
        .map(|(model, n)| ModelShare {
            model,
            share: js_round(n / total * 100.0) as u32,
        })
        .collect()
}

/// Adds `n` to `key` in an insertion-ordered tally (the original's `Map`).
fn add(tally: &mut Vec<(String, f64)>, key: String, n: f64) {
    match tally.iter_mut().find(|(k, _)| *k == key) {
        Some((_, v)) => *v += n,
        None => tally.push((key, n)),
    }
}

// ---------------------------------------------------------------- Claude

fn claude_window(raw: &Value) -> Option<UsageWindow> {
    let used = raw.get("utilization")?.as_f64()?;
    let resets_at = raw.get("resets_at").and_then(Value::as_str).and_then(parse_date);
    Some(UsageWindow {
        used: clamp_pct(used),
        resets_at,
    })
}

/// What a Claude refresh found, decided on the worker and applied on the UI thread.
enum ClaudeOutcome {
    Missing(&'static str),
    Expired(String),
    Http(u16, String),
    Body(String, Value),
    Offline(String),
    /// No usable Claude Code login: the desktop app's last reading.
    App(AppSample),
}

/// A reading of the plan limits the Claude desktop app took itself (shares 0–100).
#[derive(Clone, Copy, Debug, PartialEq)]
struct AppSample {
    at: f64,
    five_hour: Option<u32>,
    seven_day: Option<u32>,
}

impl AppSample {
    /// The 5 h share while the window it was read in may still be running (its reset is unknown).
    fn session(&self, now: f64) -> Option<UsageWindow> {
        self.five_hour.filter(|_| now - self.at < 5.0 * HOUR).map(|used| UsageWindow {
            used,
            resets_at: None,
        })
    }

    fn weekly(&self, now: f64) -> Option<UsageWindow> {
        self.seven_day.filter(|_| now - self.at < WEEK).map(|used| UsageWindow {
            used,
            resets_at: None,
        })
    }
}

/// Where the Claude desktop app may keep its data: `%LOCALAPPDATA%\Claude-Data\claude_<publisher>`
/// (current versions), `%APPDATA%\Claude` (older ones) and that folder inside its MSIX package.
fn claude_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let subdirs = |dir: &Path, prefix: &str| -> Vec<PathBuf> {
        entries(dir)
            .into_iter()
            .filter(|(name, is_dir)| *is_dir && name.starts_with(prefix))
            .map(|(name, _)| dir.join(name))
            .collect()
    };
    if let Some(local) = env_dir("LOCALAPPDATA") {
        dirs.extend(subdirs(&local.join("Claude-Data"), "claude_"));
        for package in subdirs(&local.join("Packages"), "Claude_") {
            dirs.push(package.join("LocalCache").join("Roaming").join("Claude"));
        }
    }
    if let Some(roaming) = env_dir("APPDATA") {
        dirs.push(roaming.join("Claude"));
    }
    dirs
}

/// The newest reading in the desktop app's `plan-usage-history.json`
/// (`{"samples":[{"t":ms,"org":…,"u":{"fh":5h %,"sd":7 day %}}]}`), of the organization it read last.
fn last_app_sample(text: &str) -> Option<AppSample> {
    let doc: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let samples = doc.get("samples")?.as_array()?;
    let at = |s: &Value| s.get("t").and_then(Value::as_f64).unwrap_or(0.0);
    let org = samples.iter().max_by(|a, b| at(a).total_cmp(&at(b)))?.get("org");
    samples
        .iter()
        .filter(|s| s.get("org") == org)
        .filter_map(|s| {
            let pct = |k: &str| s["u"].get(k).and_then(Value::as_f64).map(clamp_pct);
            let (five_hour, seven_day) = (pct("fh"), pct("sd"));
            (five_hour.is_some() || seven_day.is_some()).then(|| AppSample {
                at: at(s),
                five_hour,
                seven_day,
            })
        })
        .max_by(|a, b| a.at.total_cmp(&b.at))
}

/// The desktop app's last reading, from whichever of its folders it wrote last.
fn read_claude_app() -> Option<AppSample> {
    let path = claude_app_dirs()
        .into_iter()
        .map(|dir| dir.join("plan-usage-history.json"))
        .filter(|p| p.is_file())
        .max_by(|a, b| mtime(a).total_cmp(&mtime(b)))?;
    last_app_sample(&fs::read_to_string(path).ok()?)
}

/// Claude Code's limits; with no usable login, the desktop app's last reading while any of it is
/// still current at `now`.
fn read_claude(now: f64) -> ClaudeOutcome {
    match read_claude_cli() {
        outcome @ (ClaudeOutcome::Missing(_) | ClaudeOutcome::Expired(_)) => match read_claude_app() {
            Some(s) if s.session(now).is_some() || s.weekly(now).is_some() => ClaudeOutcome::App(s),
            _ => outcome,
        },
        outcome => outcome,
    }
}

fn read_claude_cli() -> ClaudeOutcome {
    let path = claude_dir().join(".credentials.json");
    if !path.exists() {
        return ClaudeOutcome::Missing("nie zainstalowano");
    }
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => return ClaudeOutcome::Offline(format!("credentials: {e}")),
    };
    let creds: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => return ClaudeOutcome::Offline(format!("credentials: {e}")),
    };
    let oauth = &creds["claudeAiOauth"];
    let Some(token) = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return ClaudeOutcome::Missing("brak logowania");
    };
    let plan = oauth
        .get("subscriptionType")
        .and_then(Value::as_str)
        .map(capitalize)
        .unwrap_or_default();
    // Claude Code renews its own token; the dock never refreshes it (that would rewrite its file).
    if oauth
        .get("expiresAt")
        .and_then(Value::as_f64)
        .is_some_and(|e| e != 0.0 && e <= now_ms())
    {
        return ClaudeOutcome::Expired(plan);
    }
    let headers = [
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("anthropic-beta".to_string(), "oauth-2025-04-20".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    match crate::net::http::request(
        "GET",
        "https://api.anthropic.com/api/oauth/usage",
        &headers,
        None,
        15_000,
    ) {
        Err(e) => ClaudeOutcome::Offline(e.message),
        Ok(res) if res.status == 401 || res.status == 403 => ClaudeOutcome::Expired(plan),
        Ok(res) if !res.ok() => ClaudeOutcome::Http(res.status, plan),
        Ok(res) => match serde_json::from_slice(&res.body) {
            Ok(body) => ClaudeOutcome::Body(plan, body),
            Err(e) => ClaudeOutcome::Offline(e.to_string()),
        },
    }
}

/// Applies a Claude outcome (`now`: when it was read).
fn apply_claude(u: &mut LimitUsage, outcome: ClaudeOutcome, now: f64) {
    u.updated = now;
    match outcome {
        ClaudeOutcome::Missing(note) => {
            u.status = UsageStatus::Missing;
            u.note = note.into();
            u.from_app = false;
        }
        ClaudeOutcome::Expired(plan) => {
            u.status = UsageStatus::Expired;
            u.note = "otwórz Claude Code".into();
            u.plan = plan;
            u.from_app = false;
        }
        // The app's file has no plan name and no reset times.
        ClaudeOutcome::App(s) => {
            u.status = UsageStatus::Ok;
            u.note = String::new();
            u.plan = String::new();
            u.session = s.session(now);
            u.weekly = s.weekly(now);
            u.weekly_model = None;
            u.updated = s.at;
            u.from_app = true;
        }
        ClaudeOutcome::Http(status, plan) => {
            u.status = if u.session.is_some() {
                UsageStatus::Ok
            } else {
                UsageStatus::Error
            };
            u.note = format!("błąd {status}");
            u.plan = plan;
        }
        ClaudeOutcome::Body(plan, body) => {
            let opus = claude_window(&body["seven_day_opus"]);
            let sonnet = claude_window(&body["seven_day_sonnet"]);
            let sub = match (opus, sonnet) {
                (Some(o), s) if s.is_none_or(|s| o.used >= s.used) => Some((o, "Opus".to_string())),
                (_, Some(s)) => Some((s, "Sonnet".to_string())),
                _ => None,
            };
            u.status = UsageStatus::Ok;
            u.note = String::new();
            u.plan = plan;
            u.session = claude_window(&body["five_hour"]);
            u.weekly = claude_window(&body["seven_day"]);
            u.weekly_model = sub;
            u.from_app = false;
        }
        ClaudeOutcome::Offline(_) => {
            u.status = if u.session.is_some() {
                UsageStatus::Ok
            } else {
                UsageStatus::Error
            };
            u.note = "brak połączenia".into();
        }
    }
}

/// Reads the Claude limits (skipped while a read is in flight); `guard` is the poller's tick.
pub fn refresh_claude(guard: Option<TickGuard>) {
    if CLAUDE_BUSY.with(|b| b.replace(true)) {
        return;
    }
    let now = now_ms();
    rt::spawn(move || read_claude(now), move |outcome| {
        CLAUDE_BUSY.with(|b| b.set(false));
        if let ClaudeOutcome::Offline(e) = &outcome {
            elog!("[ai-usage] claude {e}");
        }
        update(|u| apply_claude(&mut u.claude, outcome, now_ms()));
        drop(guard);
    });
}

struct ClaudeFile {
    mtime: f64,
    /// Bytes parsed so far (up to the last complete line): a transcript only grows, so a refresh
    /// reads what was appended.
    offset: u64,
    /// (epoch ms, model, tokens) per assistant message.
    rows: Vec<(f64, String, f64)>,
    seen: HashSet<String>,
}

static CLAUDE_FILES: Mutex<Option<HashMap<PathBuf, ClaudeFile>>> = Mutex::new(None);

/// Adds the assistant messages of transcript lines (one JSON object per line).
fn parse_claude_lines(text: &str, file: &mut ClaudeFile) {
    for line in text.split('\n') {
        if !line.contains("\"assistant\"") || !line.contains("\"usage\"") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let msg = &entry["message"];
        let Some(model) = msg.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) else {
            continue;
        };
        let Some(usage) = msg.get("usage").filter(|u| u.is_object()) else {
            continue;
        };
        if model.starts_with('<') {
            continue;
        }
        // A streamed reply is logged once per content block with the same usage.
        let part = |v: &Value| v.as_str().map_or_else(|| "undefined".to_string(), str::to_string);
        let key = format!("{}:{}", part(&msg["id"]), part(&entry["requestId"]));
        if !file.seen.insert(key) {
            continue;
        }
        let n = |k: &str| usage.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let tokens = n("input_tokens") + n("output_tokens") + n("cache_creation_input_tokens");
        let at = entry["timestamp"].as_str().and_then(parse_date).unwrap_or(0.0);
        file.rows.push((at, model.to_string(), tokens));
    }
}

/// Adds the assistant messages appended to a transcript since the last read (all of it the first time).
fn parse_claude_transcript(path: &Path, file: &mut ClaudeFile) -> std::io::Result<()> {
    let size = fs::metadata(path)?.len();
    if size < file.offset {
        file.offset = 0;
        file.rows.clear();
        file.seen.clear();
    }
    let bytes = read_range(path, file.offset, size)?;
    let Some(last) = bytes.iter().rposition(|&b| b == b'\n') else {
        return Ok(());
    };
    let end = last + 1;
    file.offset += end as u64;
    parse_claude_lines(&String::from_utf8_lossy(&bytes[..end]), file);
    Ok(())
}

fn read_claude_models(now: f64) -> Option<Vec<ModelShare>> {
    let root = claude_dir().join("projects");
    if !root.exists() {
        return None;
    }
    let since = now - WEEK;
    let mut guard = CLAUDE_FILES.lock().unwrap_or_else(|e| e.into_inner());
    let files = guard.get_or_insert_with(HashMap::new);
    let mut live = HashSet::new();
    fn walk(dir: &Path, depth: u32, since: f64, files: &mut HashMap<PathBuf, ClaudeFile>, live: &mut HashSet<PathBuf>) {
        for (name, is_dir) in entries(dir) {
            let path = dir.join(&name);
            if is_dir {
                if depth < 3 {
                    walk(&path, depth + 1, since, files, live);
                }
            } else if name.ends_with(".jsonl") {
                let m = mtime(&path);
                if m < since {
                    continue;
                }
                live.insert(path.clone());
                let mut file = files.remove(&path).unwrap_or(ClaudeFile {
                    mtime: 0.0,
                    offset: 0,
                    rows: Vec::new(),
                    seen: HashSet::new(),
                });
                if file.mtime == m {
                    files.insert(path, file);
                    continue;
                }
                if parse_claude_transcript(&path, &mut file).is_ok() {
                    file.mtime = m;
                    files.insert(path, file);
                }
            }
        }
    }
    walk(&root, 0, since, files, &mut live);
    files.retain(|k, _| live.contains(k));
    let mut tally = Vec::new();
    for file in files.values() {
        for (at, model, tokens) in &file.rows {
            if *at >= since {
                add(&mut tally, model_label(model), *tokens);
            }
        }
    }
    Some(shares(&tally, 3))
}

/// Re-reads the Claude Code transcripts (what was appended) for the model mix.
pub fn refresh_claude_models() {
    if MODELS_BUSY.with(|b| b.replace(true)) {
        return;
    }
    let now = now_ms();
    rt::spawn(
        move || read_claude_models(now),
        |models| {
            MODELS_BUSY.with(|b| b.set(false));
            if let Some(models) = models {
                AI_USAGE.with(|u| u.update_if_changed(|u| u.claude_models = models));
            }
        },
    );
}

// ---------------------------------------------------------------- Codex

fn codex_window(raw: &Value) -> Option<UsageWindow> {
    let used = raw.get("used_percent")?.as_f64()?;
    let resets_at = raw
        .get("resets_at")
        .and_then(Value::as_f64)
        .filter(|r| *r != 0.0)
        .map(|r| r * 1000.0);
    Some(UsageWindow {
        used: clamp_pct(used),
        resets_at,
    })
}

#[derive(Clone, Default, PartialEq)]
struct Seen {
    path: PathBuf,
    mtime: f64,
}

static CODEX_SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// The latest rate_limits snapshot in rollout lines, newest line first (`skip_first`: the first line
/// of a tail is cut mid-way): (limits, epoch ms of the event).
fn last_rate_limits_in(text: &str, skip_first: bool) -> Option<(Value, f64)> {
    let lines: Vec<&str> = text.split('\n').collect();
    let low = usize::from(skip_first);
    for line in lines.iter().skip(low).rev() {
        if !line.contains("\"rate_limits\"") || !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let limits = &entry["payload"]["rate_limits"];
        let has = |k: &str| limits.get(k).is_some_and(|v| !v.is_null());
        if has("primary") || has("secondary") {
            let at = entry["timestamp"].as_str().and_then(parse_date).unwrap_or(0.0);
            return Some((limits.clone(), at));
        }
    }
    None
}

/// Rollouts grow to tens of MB and a token_count event follows every turn: the tail is read first,
/// the whole file only when it has none.
fn last_rate_limits(path: &Path) -> Option<(Value, f64)> {
    let size = fs::metadata(path).ok()?.len();
    let mut tail: u64 = 256 * 1024;
    loop {
        let from = size.saturating_sub(tail);
        let bytes = read_range(path, from, size).ok()?;
        if let Some(found) = last_rate_limits_in(&String::from_utf8_lossy(&bytes), from > 0) {
            return Some(found);
        }
        if from == 0 {
            return None;
        }
        tail = tail.saturating_mul(8);
    }
}

enum CodexOutcome {
    Missing(&'static str),
    /// Nothing new since the last read.
    Unchanged,
    Found(Value),
    NoLimits,
}

fn read_codex(was_ok: bool) -> CodexOutcome {
    let root = codex_dir().join("sessions");
    if !root.exists() {
        return CodexOutcome::Missing("nie zainstalowano");
    }
    let dirs = |p: &Path| {
        let mut d: Vec<String> = entries(p).into_iter().filter(|e| e.1).map(|e| e.0).collect();
        d.sort();
        d.reverse();
        d
    };
    // sessions/YYYY/MM/DD: the newest few days, newest file first (a session keeps the folder of
    // the day it began).
    let mut days = Vec::new();
    'outer: for y in dirs(&root) {
        for m in dirs(&root.join(&y)) {
            for d in dirs(&root.join(&y).join(&m)) {
                days.push(root.join(&y).join(&m).join(d));
                if days.len() >= 3 {
                    break 'outer;
                }
            }
        }
    }
    let mut files: Vec<Seen> = days
        .iter()
        .flat_map(|dir| {
            entries(dir)
                .into_iter()
                .filter(|(n, is_dir)| !is_dir && n.ends_with(".jsonl"))
                .map(|(n, _)| dir.join(n))
                .collect::<Vec<_>>()
        })
        .map(|path| Seen {
            mtime: mtime(&path),
            path,
        })
        .collect();
    files.sort_by(|a, b| b.mtime.partial_cmp(&a.mtime).unwrap_or(std::cmp::Ordering::Equal));
    let Some(newest) = files.first().cloned() else {
        return CodexOutcome::Missing("brak sesji");
    };
    let mut seen = CODEX_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.as_ref() == Some(&newest) && was_ok {
        return CodexOutcome::Unchanged;
    }
    for file in files.iter().take(6) {
        if let Some((limits, _)) = last_rate_limits(&file.path) {
            *seen = Some(newest);
            return CodexOutcome::Found(limits);
        }
    }
    CodexOutcome::NoLimits
}

fn apply_codex(u: &mut LimitUsage, outcome: CodexOutcome, now: f64) {
    u.updated = now;
    match outcome {
        CodexOutcome::Missing(note) => {
            u.status = UsageStatus::Missing;
            u.note = note.into();
        }
        // Nothing new: only let windows whose reset time passed start over.
        CodexOutcome::Unchanged => {
            u.session = fresh(u.session, now);
            u.weekly = fresh(u.weekly, now);
        }
        CodexOutcome::Found(limits) => {
            u.status = UsageStatus::Ok;
            u.note = String::new();
            u.plan = limits["plan_type"].as_str().map(capitalize).unwrap_or_default();
            u.session = fresh(codex_window(&limits["primary"]), now);
            u.weekly = fresh(codex_window(&limits["secondary"]), now);
        }
        CodexOutcome::NoLimits => {
            u.status = UsageStatus::Error;
            u.note = "brak danych o limitach".into();
        }
    }
}

/// Re-reads the Codex CLI's newest rollouts for its rate limits.
pub fn refresh_codex() {
    if CODEX_BUSY.with(|b| b.replace(true)) {
        return;
    }
    let was_ok = AI_USAGE.with(|u| u.get().codex.status == UsageStatus::Ok);
    rt::spawn(
        move || read_codex(was_ok),
        |outcome| {
            CODEX_BUSY.with(|b| b.set(false));
            update(|u| apply_codex(&mut u.codex, outcome, now_ms()));
        },
    );
}

// ---------------------------------------------------------------- OpenCode

/// The database stays open between reads; only one read runs at a time (OC_BUSY).
struct Db(ReadonlyDatabase);
// SAFETY: winsqlite3 is built thread-safe (serialized) and the handle is used by one read at a time.
unsafe impl Send for Db {}

static OC_DB: Mutex<Option<Db>> = Mutex::new(None);

enum OpencodeOutcome {
    Missing,
    Read(LocalUsage),
    Failed(String),
}

/// Tallies the rows of the query below: (at, provider, model, cost, tokens).
fn tally_opencode(rows: &[Vec<String>], now: f64) -> LocalUsage {
    let num = |s: &String| s.trim().parse::<f64>().ok().filter(|n| n.is_finite()).unwrap_or(0.0);
    let mut next = LocalUsage::default();
    let mut tally = Vec::new();
    for r in rows {
        let (at, model) = (num(&r[0]), &r[2]);
        let (cost, tokens) = (num(&r[3]), num(&r[4]));
        next.tokens_7d += tokens;
        next.cost_7d += cost;
        next.messages_7d += 1;
        if at >= now - 5.0 * HOUR {
            next.tokens_5h += tokens;
            next.cost_5h += cost;
        }
        if !model.is_empty() {
            add(&mut tally, model_label(model), tokens);
        }
    }
    next.status = UsageStatus::Ok;
    next.top = shares(&tally, 3);
    next
}

fn read_opencode(now: f64) -> OpencodeOutcome {
    let path = opencode_db();
    if !path.exists() {
        return OpencodeOutcome::Missing;
    }
    let mut db = OC_DB.lock().unwrap_or_else(|e| e.into_inner());
    if db.is_none() {
        match ReadonlyDatabase::open(&path.to_string_lossy()) {
            Ok(d) => *db = Some(Db(d)),
            Err(e) => return OpencodeOutcome::Failed(e),
        }
    }
    let since = (now - WEEK).floor();
    let sql = format!(
        "select time_created as at, json_extract(data,'$.model.providerID') as provider, json_extract(data,'$.model.id') as model,
           json_extract(data,'$.cost') as cost,
           coalesce(json_extract(data,'$.tokens.input'),0) + coalesce(json_extract(data,'$.tokens.output'),0) +
           coalesce(json_extract(data,'$.tokens.reasoning'),0) + coalesce(json_extract(data,'$.tokens.cache.write'),0) as tokens
         from session_message where type = 'assistant' and time_created >= {since}"
    );
    let result = db.as_ref().map(|d| d.0.all(&sql));
    match result {
        Some(Ok(rows)) => OpencodeOutcome::Read(tally_opencode(&rows, now)),
        Some(Err(e)) => {
            // OpenCode writes to its database now and then; drop the handle and retry next tick.
            *db = None;
            OpencodeOutcome::Failed(e)
        }
        None => OpencodeOutcome::Failed("no database".into()),
    }
}

/// Re-reads OpenCode's database for the last 5 hours and 7 days.
pub fn refresh_opencode() {
    if OC_BUSY.with(|b| b.replace(true)) {
        return;
    }
    let now = now_ms();
    rt::spawn(
        move || read_opencode(now),
        move |outcome| {
            OC_BUSY.with(|b| b.set(false));
            update(|u| {
                let o = &mut u.opencode;
                match outcome {
                    OpencodeOutcome::Missing => {
                        o.status = UsageStatus::Missing;
                        o.note = "nie zainstalowano".into();
                        o.updated = now_ms();
                    }
                    OpencodeOutcome::Read(next) => {
                        *o = LocalUsage {
                            updated: now_ms(),
                            ..next
                        };
                    }
                    OpencodeOutcome::Failed(e) => {
                        if !e.contains("locked") {
                            o.status = if o.status == UsageStatus::Ok {
                                UsageStatus::Ok
                            } else {
                                UsageStatus::Error
                            };
                            o.note = "nieczytelna baza".into();
                            o.updated = now_ms();
                            elog!("[ai-usage] opencode {e}");
                        }
                    }
                }
            });
        },
    );
}

// ---------------------------------------------------------------- pollers

/// Local logs are read again when their folder changes: a lazy change notification in the
/// shell-events worker (subtree), held only while a widget shows them and reporting at most once per
/// burst while a session writes. The 5 h and 7 day windows also age with no new writes: one slow
/// re-read every 10 minutes moves them along.
#[derive(Clone)]
pub struct FileDriven {
    id: WatchId,
    aging: Poller,
    refresh: fn(),
}

impl FileDriven {
    fn new(id: WatchId, refresh: fn()) -> FileDriven {
        FileDriven {
            id,
            aging: Poller::new(10 * 60_000, false, move |_| refresh()),
            refresh,
        }
    }

    pub fn acquire(&self) -> Unsub {
        let release_aging = self.aging.acquire();
        let release_watch = acquire_watch(self.id);
        let refresh = self.refresh;
        let off = on_watch_change(&[self.id], refresh, 500);
        Box::new(move || {
            off();
            release_watch();
            release_aging();
        })
    }
}

struct Pollers {
    claude: Poller,
    claude_models: FileDriven,
    codex: FileDriven,
    opencode: FileDriven,
}

fn pollers<R>(f: impl FnOnce(&Pollers) -> R) -> R {
    POLLERS.with(|p| {
        f(p.get_or_init(|| Pollers {
            // The usage endpoint is rate limited: every 5 minutes is plenty for a 5 h window.
            claude: Poller::new(5 * 60_000, false, |guard| refresh_claude(Some(guard))),
            claude_models: FileDriven::new(WatchId::ClaudeProjects, refresh_claude_models),
            codex: FileDriven::new(WatchId::CodexSessions, refresh_codex),
            opencode: FileDriven::new(WatchId::Opencode, refresh_opencode),
        }))
    })
}

pub fn claude_poller() -> Unsub {
    pollers(|p| p.claude.acquire())
}
pub fn claude_models_poller() -> Unsub {
    pollers(|p| p.claude_models.acquire())
}
pub fn codex_poller() -> Unsub {
    pollers(|p| p.codex.acquire())
}
pub fn opencode_poller() -> Unsub {
    pollers(|p| p.opencode.acquire())
}

// ---------------------------------------------------------------- formatting

/// A number as pl-PL writes it with at most `max` decimals ("1,2", "830", "12 345").
pub fn pl_decimal(value: f64, max: usize) -> String {
    let k = 10f64.powi(max as i32);
    let rounded = js_round(value.abs() * k) / k * value.signum();
    let s = crate::services::hardware_perf::pl_number(rounded, max);
    if s.contains(',') {
        s.trim_end_matches('0').trim_end_matches(',').to_string()
    } else {
        s
    }
}

/// "HH:MM" of epoch ms, local.
pub fn hhmm(ms: f64) -> String {
    let t = crate::services::clock::local::local_time(ms);
    format!("{:02}:{:02}", t.wHour, t.wMinute)
}

/// The short weekday of the Windows regional format, without its dot ("pon", "śr").
pub fn short_weekday(ms: f64) -> String {
    crate::native::locale_format::format_date_picture(ms, "ddd").replace('.', "")
}

/// "2h 13min", "45min", "pon 14:00" (more than a day away), "" when unknown.
pub fn reset_label(resets_at: Option<f64>) -> String {
    reset_label_at(resets_at, now_ms())
}

pub fn reset_label_at(resets_at: Option<f64>, now: f64) -> String {
    let Some(at) = resets_at.filter(|r| *r != 0.0) else {
        return String::new();
    };
    let ms = at - now;
    if ms <= 0.0 {
        return "teraz".into();
    }
    let minutes = (ms / 60_000.0).ceil() as i64;
    if minutes < 60 {
        return format!("{minutes}min");
    }
    if minutes < 24 * 60 {
        return format!("{}h {:02}min", minutes / 60, minutes % 60);
    }
    format!("{} {}", short_weekday(at), hhmm(at))
}

/// "1,2 mln", "830 tys.", "940".
pub fn tokens_label(n: f64) -> String {
    if n >= 1e6 {
        format!("{} mln", pl_decimal(n / 1e6, 1))
    } else if n >= 1e3 {
        format!("{} tys.", js_round(n / 1e3))
    } else {
        format!("{}", js_round(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_labels() {
        assert_eq!(model_label("claude-opus-4-5-20251101"), "Opus 4.5");
        assert_eq!(model_label("claude-sonnet-4-20250514"), "Sonnet 4");
        assert_eq!(model_label("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(model_label("claude-haiku-4-5"), "Haiku 4.5");
        assert_eq!(model_label("anthropic/claude-opus-4-1"), "Opus 4.1");
        assert_eq!(model_label("claude-opus"), "Opus");
        // The original's pattern has no "3-opus" form: such ids keep their own name.
        assert_eq!(model_label("claude-3-opus-20240229"), "claude-3-opus-20240229");
        assert_eq!(model_label("deepseek/deepseek-v4.1-flash"), "deepseek-v4.1-flash");
    }

    #[test]
    fn labels() {
        assert_eq!(tokens_label(1_240_000.0), "1,2 mln");
        assert_eq!(tokens_label(2_000_000.0), "2 mln");
        assert_eq!(tokens_label(830_400.0), "830 tys.");
        assert_eq!(tokens_label(940.0), "940");
        let now = 1_795_718_700_000.0;
        assert_eq!(reset_label_at(None, now), "");
        assert_eq!(reset_label_at(Some(now - 1.0), now), "teraz");
        assert_eq!(reset_label_at(Some(now + 45.0 * 60_000.0 - 1.0), now), "45min");
        assert_eq!(
            reset_label_at(Some(now + (2.0 * 60.0 + 13.0) * 60_000.0), now),
            "2h 13min"
        );
        assert!(reset_label_at(Some(now + 3.0 * 86_400_000.0), now).ends_with(&hhmm(now + 3.0 * 86_400_000.0)));
        assert_eq!(pl_decimal(18.42, 2), "18,42");
        assert_eq!(pl_decimal(3.0, 1), "3");
    }

    #[test]
    fn shares_round_and_rank() {
        let mut t = Vec::new();
        add(&mut t, "Opus 4.5".into(), 60.0);
        add(&mut t, "Sonnet 4".into(), 30.0);
        add(&mut t, "Opus 4.5".into(), 21.0);
        add(&mut t, "Haiku 4.5".into(), 9.0);
        add(&mut t, "x".into(), 0.0);
        let s = shares(&t, 3);
        assert_eq!(
            s.iter().map(|m| (m.model.as_str(), m.share)).collect::<Vec<_>>(),
            [("Opus 4.5", 68), ("Sonnet 4", 25), ("Haiku 4.5", 8)]
        );
        assert!(shares(&[], 3).is_empty());
    }

    #[test]
    fn claude_usage_body() {
        let body = serde_json::json!({
            "five_hour": { "utilization": 37.4, "resets_at": "2026-11-26T18:45:00Z" },
            "seven_day": { "utilization": 58, "resets_at": null },
            "seven_day_opus": { "utilization": 64.6, "resets_at": "2026-11-29T00:00:00+00:00" },
            "seven_day_sonnet": { "utilization": 12 },
        });
        let mut u = LimitUsage::default();
        apply_claude(&mut u, ClaudeOutcome::Body("Max".into(), body), 5.0);
        assert_eq!(u.status, UsageStatus::Ok);
        assert_eq!(u.plan, "Max");
        assert_eq!(
            u.session,
            Some(UsageWindow {
                used: 37,
                resets_at: Some(1_795_718_700_000.0)
            })
        );
        assert_eq!(u.weekly.map(|w| (w.used, w.resets_at)), Some((58, None)));
        assert_eq!(
            u.weekly_model.as_ref().map(|(w, l)| (w.used, l.as_str())),
            Some((65, "Opus"))
        );
        // A later failure keeps the numbers it had and says why.
        apply_claude(&mut u, ClaudeOutcome::Http(500, "Max".into()), 6.0);
        assert_eq!((u.status, u.note.as_str()), (UsageStatus::Ok, "błąd 500"));
        let mut fresh_one = LimitUsage::default();
        apply_claude(&mut fresh_one, ClaudeOutcome::Offline("x".into()), 6.0);
        assert_eq!(fresh_one.status, UsageStatus::Error);
    }

    #[test]
    fn claude_app_history() {
        let text = r#"{"version":2,"samples":[
            {"t":1000,"org":"a","u":{"fh":3,"sd":13}},
            {"t":2000,"org":"b","u":{"fh":10,"sd":4}},
            {"t":3000,"org":"b","u":{"fh":44.4,"sd":39}},
            {"t":3500,"org":"a","u":{"fh":90,"sd":90}},
            {"t":4000,"org":"b","u":{}}
        ]}"#;
        // The newest sample's organization, its newest sample with numbers.
        let s = last_app_sample(text).unwrap();
        assert_eq!(
            s,
            AppSample {
                at: 3000.0,
                five_hour: Some(44),
                seven_day: Some(39)
            }
        );
        assert!(last_app_sample(r#"{"samples":[]}"#).is_none());
        assert!(last_app_sample(r#"{"samples":[{"t":1,"u":{}}]}"#).is_none());
        assert!(last_app_sample("not json").is_none());

        // The 5 h share lasts 5 hours from the reading, the weekly one a week; no reset times.
        let at = 1_795_860_600_000.0;
        let s = AppSample {
            at,
            five_hour: Some(44),
            seven_day: Some(49),
        };
        let mut u = LimitUsage {
            plan: "Pro".into(),
            ..Default::default()
        };
        apply_claude(&mut u, ClaudeOutcome::App(s), at + HOUR);
        assert_eq!((u.status, u.from_app, u.updated, u.plan.as_str()), (UsageStatus::Ok, true, at, ""));
        assert_eq!(u.session.map(|w| (w.used, w.resets_at)), Some((44, None)));
        assert_eq!(u.weekly.map(|w| w.used), Some(49));
        apply_claude(&mut u, ClaudeOutcome::App(s), at + 6.0 * HOUR);
        assert_eq!((u.session, u.weekly.map(|w| w.used)), (None, Some(49)));
        assert!(s.weekly(at + WEEK).is_none());
        // A live reading replaces it.
        let body = serde_json::json!({ "five_hour": { "utilization": 5 } });
        apply_claude(&mut u, ClaudeOutcome::Body("Max".into(), body), at + 7.0 * HOUR);
        assert!(!u.from_app);
        assert_eq!(u.updated, at + 7.0 * HOUR);
    }

    #[test]
    fn claude_transcript_lines() {
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"hi"}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T10:00:00.000Z","requestId":"r1","message":{"id":"m1","model":"claude-opus-4-5-20251101","usage":{"input_tokens":10,"output_tokens":90,"cache_creation_input_tokens":100,"cache_read_input_tokens":5000}}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T10:00:01.000Z","requestId":"r1","message":{"id":"m1","model":"claude-opus-4-5-20251101","usage":{"input_tokens":10,"output_tokens":90,"cache_creation_input_tokens":100}}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T11:00:00.000Z","requestId":"r2","message":{"id":"m2","model":"<synthetic>","usage":{"input_tokens":1}}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-26T12:00:00.000Z","requestId":"r3","message":{"id":"m3","model":"claude-haiku-4-5","usage":{"input_tokens":50}}}"#,
            r#"not json "assistant" "usage""#,
        ];
        let mut f = ClaudeFile {
            mtime: 0.0,
            offset: 0,
            rows: Vec::new(),
            seen: HashSet::new(),
        };
        parse_claude_lines(&lines.join("\n"), &mut f);
        assert_eq!(f.rows.len(), 2);
        assert_eq!(f.rows[0].2, 200.0);
        assert_eq!(f.rows[0].0, parse_date("2026-11-26T10:00:00Z").unwrap());
        assert_eq!(f.rows[1].1, "claude-haiku-4-5");
    }

    #[test]
    fn codex_rollout_tail() {
        let rollout = [
            r#"{"timestamp":"2026-11-26T09:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":10.0,"window_minutes":300,"resets_at":1795700000},"secondary":null,"plan_type":"plus"}}}"#,
            r#"{"timestamp":"2026-11-26T09:05:00Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":73.2,"window_minutes":300,"resets_at":1795730000},"secondary":{"used_percent":41,"window_minutes":10080,"resets_at":1796000000},"plan_type":"plus"}}}"#,
            r#"{"timestamp":"2026-11-26T09:06:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":null}}"#,
            r#"{"timestamp":"2026-11-26T09:07:00Z","type":"response_item","payload":{"type":"message"}}"#,
        ]
        .join("\n");
        let (limits, at) = last_rate_limits_in(&rollout, false).unwrap();
        assert_eq!(at, parse_date("2026-11-26T09:05:00Z").unwrap());
        let mut u = LimitUsage::default();
        apply_codex(&mut u, CodexOutcome::Found(limits), 1_795_710_000_000.0);
        assert_eq!(u.plan, "Plus");
        assert_eq!(
            u.session,
            Some(UsageWindow {
                used: 73,
                resets_at: Some(1_795_730_000_000.0)
            })
        );
        assert_eq!(u.weekly.map(|w| w.used), Some(41));
        // Past its reset, a window starts over at 0 %.
        apply_codex(&mut u, CodexOutcome::Unchanged, 1_795_740_000_000.0);
        assert_eq!(
            u.session,
            Some(UsageWindow {
                used: 0,
                resets_at: None
            })
        );
        assert_eq!(u.weekly.map(|w| w.used), Some(41));
        // A cut first line of a tail is skipped.
        assert!(last_rate_limits_in(&rollout[10..], true).is_some());
        assert!(last_rate_limits_in("", false).is_none());
    }

    #[test]
    fn opencode_rows() {
        let now = 1_795_718_700_000.0;
        let row = |at: f64, model: &str, cost: &str, tokens: &str| {
            vec![
                format!("{at}"),
                "deepseek".to_string(),
                model.to_string(),
                cost.to_string(),
                tokens.to_string(),
            ]
        };
        let rows = vec![
            row(now - HOUR, "deepseek-v4.1-flash", "0.5", "1000"),
            row(now - 2.0 * 24.0 * HOUR, "deepseek-v4.1-flash", "", "3000"),
            row(now - 3.0 * HOUR, "openai/gpt-5", "0.25", "500"),
        ];
        let u = tally_opencode(&rows, now);
        assert_eq!((u.tokens_5h, u.tokens_7d), (1500.0, 4500.0));
        assert_eq!((u.cost_5h, u.cost_7d, u.messages_7d), (0.75, 0.75, 3));
        assert_eq!(u.top[0].model, "deepseek-v4.1-flash");
        assert_eq!(u.top[0].share, 89);
        assert_eq!(u.top[1].model, "gpt-5");
    }
}
