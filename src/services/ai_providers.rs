//! Usage of four more AI coding services, a port of the matching parts of opentaskbar's
//! `AiUsageService` (MIT):
//!  - GitHub Copilot: the premium requests of the month from `api.github.com/copilot_internal/user`,
//!    with the token Copilot's editors keep (`github-copilot\apps.json`) or the GitHub CLI's
//!    (`gh auth login`: Windows Credential Manager, `hosts.yml`, else `gh auth token`);
//!  - OpenRouter: the credits left (`openrouter.ai/api/v1/credits`) with an API key the user types
//!    (kept with DPAPI, `services::secrets`), `OPENROUTER_API_KEY` or `~/.openrouter/auth.json`;
//!  - Antigravity: the quota pools from `agy -p /usage`, else from Google's quota endpoint with the
//!    sign-in it keeps in Credential Manager (`gemini:antigravity`);
//!  - Cursor: the plan usage of the billing period from Cursor's dashboard API, with the session the
//!    Cursor app keeps (`state.vscdb`, opened read-only). opentaskbar signs in through the browser
//!    (PKCE) instead; reusing the app's session needs no second sign-in, but the token is never
//!    refreshed here (that would rotate the app's own session): when it expires, Cursor renews it.
//!
//! Credentials are only read (never written, logged or exported) and each is sent only to its own
//! service. Everything runs on the worker pool; results land in `AI_PROVIDERS` on the UI thread.

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::net::http::{self, Response};
use crate::rt;
use crate::services::ai_usage::{UsageStatus, UsageWindow};
use crate::services::clock::now_ms;
use crate::services::online_ical::parse_date;
use crate::services::poller::{Poller, TickGuard};
use crate::services::secrets;
use crate::ui::store::Store;
use crate::util::Unsub;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Copilot,
    OpenRouter,
    Antigravity,
    Cursor,
}

/// The DPAPI name of the OpenRouter key.
pub const OPENROUTER_SECRET: &str = "openrouter-api-key";

/// One limit with its short label ("mies.", "5h", "Gemini Pro").
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    pub label: String,
    /// What the tip calls it ("Premium w tym miesiącu").
    pub long_label: String,
    pub window: UsageWindow,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderUsage {
    pub status: UsageStatus,
    /// Short Polish reason when status isn't ok.
    pub note: String,
    pub plan: String,
    pub meters: Vec<Meter>,
    /// OpenRouter: (credits left, credits bought) in USD.
    pub credits: Option<(f64, f64)>,
    /// Where the sign-in came from ("GitHub CLI").
    pub source: String,
    pub updated: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AiProviders {
    pub copilot: ProviderUsage,
    pub openrouter: ProviderUsage,
    pub antigravity: ProviderUsage,
    pub cursor: ProviderUsage,
}

impl AiProviders {
    pub fn of(&self, p: Provider) -> &ProviderUsage {
        match p {
            Provider::Copilot => &self.copilot,
            Provider::OpenRouter => &self.openrouter,
            Provider::Antigravity => &self.antigravity,
            Provider::Cursor => &self.cursor,
        }
    }

    fn of_mut(&mut self, p: Provider) -> &mut ProviderUsage {
        match p {
            Provider::Copilot => &mut self.copilot,
            Provider::OpenRouter => &mut self.openrouter,
            Provider::Antigravity => &mut self.antigravity,
            Provider::Cursor => &mut self.cursor,
        }
    }
}

thread_local! {
    pub static AI_PROVIDERS: Store<AiProviders> = Store::default();
    static POLLERS: OnceCell<[Poller; 4]> = const { OnceCell::new() };
    static BUSY: Cell<[bool; 4]> = const { Cell::new([false; 4]) };
}

pub fn ai_providers() -> AiProviders {
    AI_PROVIDERS.with(|a| a.get().clone())
}

// ---------------------------------------------------------------- JSON helpers

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A number, or a string holding one.
fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n: &f64| n.is_finite())
}

fn used_pct(fraction_used: f64) -> u32 {
    (fraction_used.clamp(0.0, 1.0) * 100.0).round() as u32
}

/// opentaskbar's `PlanLabel`: "individual_pro" -> "Individual pro", at most 24 characters.
pub fn plan_label(plan: &str) -> String {
    let words: Vec<&str> = plan.trim().split('_').filter(|w| !w.is_empty()).collect();
    let joined = if words.len() > 2 && words[0] == "default" && words[1] == "claude" {
        words[2].to_string()
    } else {
        words.join(" ")
    };
    let cut: String = joined.chars().take(24).collect();
    let mut chars = cut.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Epoch ms of a JWT's `exp`, when it has one.
pub fn jwt_expiry(token: &str) -> Option<f64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64_url(payload)?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    number(v.get("exp")?).map(|s| s * 1000.0)
}

pub(crate) fn base64_url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn base64_std(s: &str) -> Option<Vec<u8>> {
    base64_url(s.trim())
}

// ---------------------------------------------------------------- outcomes

/// What one refresh found, decided on a worker.
#[derive(Debug)]
enum Outcome {
    Missing(&'static str),
    Expired(&'static str),
    RateLimited,
    Failed(String),
    Read(ProviderUsage),
}

fn send(method: &str, url: &str, headers: Vec<(String, String)>, body: Option<&[u8]>) -> Result<Response, String> {
    http::request(method, url, &headers, body, 15_000).map_err(|e| e.message)
}

fn header(name: &str, value: impl Into<String>) -> (String, String) {
    (name.to_string(), value.into())
}

/// The outcome of an HTTP answer that is not a success.
fn failure(status: u16, label: &str) -> Outcome {
    match status {
        401 => Outcome::Expired("zaloguj się ponownie"),
        429 => Outcome::RateLimited,
        _ => Outcome::Failed(format!("{label} {status}")),
    }
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn read_json(path: &std::path::Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > 1 << 20 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A generic Credential Manager entry's blob as text (UTF-8, NULs dropped) and when it was written.
fn credential(target: &str) -> Option<String> {
    use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};
    use windows::core::HSTRING;
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    unsafe { CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, 0, &mut cred) }.ok()?;
    if cred.is_null() {
        return None;
    }
    let text = unsafe {
        let c = &*cred;
        let size = c.CredentialBlobSize as usize;
        let text = if c.CredentialBlob.is_null() || size == 0 || size > 1 << 16 {
            None
        } else {
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, size);
            Some(String::from_utf8_lossy(bytes).replace('\0', ""))
        };
        CredFree(cred as *const _);
        text
    };
    text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// A console program's stdout, or None when it is missing, fails or takes longer than `timeout`.
fn run_cli(args: &[&str], timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let (exe, rest) = args.split_first()?;
    let mut child = Command::new(exe)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&out).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Whether a program is on PATH (so a missing CLI costs no process start).
fn on_path(exe: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            ["exe", "cmd", "bat"]
                .iter()
                .any(|ext| dir.join(format!("{exe}.{ext}")).is_file())
        })
    })
}

// ---------------------------------------------------------------- GitHub Copilot

fn copilot_apps(path: &std::path::Path) -> Option<String> {
    let v = read_json(path)?;
    v.as_object()?.values().find_map(|e| text(e, "oauth_token"))
}

/// opentaskbar's `ParseGhHostsYaml`: the github.com block's `user:` and an `oauth_token:` stored
/// in the file (gh's insecure storage).
pub fn parse_gh_hosts(yaml: &str) -> (Option<String>, Option<String>) {
    let (mut user, mut direct, mut nested) = (None, None, None);
    let mut in_github = false;
    let mut child_indent: Option<usize> = None;
    let key_of = |content: &str| -> Option<String> {
        let colon = content.find(':')?;
        (colon > 0).then(|| content[..colon].trim().trim_matches(['"', '\'']).to_string())
    };
    let value_of = |content: &str| -> Option<String> {
        let colon = content.find(':')?;
        let mut v = content[colon + 1..].trim().to_string();
        if v.len() >= 2 && (v.starts_with('"') || v.starts_with('\'')) {
            let q = v.chars().next()?;
            v = v[1..].find(q).map(|end| v[1..1 + end].to_string()).unwrap_or_default();
        } else if let Some(comment) = v.find(" #") {
            v.truncate(comment);
        }
        let v = v.trim().to_string();
        (!v.is_empty()).then_some(v)
    };
    for raw in yaml.lines() {
        let line = raw.trim_end_matches('\r');
        let content = line.trim_start();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let indent = line.len() - content.len();
        if indent == 0 {
            in_github = key_of(content).is_some_and(|k| k.eq_ignore_ascii_case("github.com"));
            child_indent = None;
            continue;
        }
        if !in_github {
            continue;
        }
        if child_indent.is_none_or(|c| indent < c) {
            child_indent = Some(indent);
        }
        let Some(key) = key_of(content) else { continue };
        let value = value_of(content);
        if Some(indent) == child_indent {
            if key == "user" && value.is_some() {
                user = value;
            } else if key == "oauth_token" && value.is_some() {
                direct = value;
            }
        } else if key == "oauth_token" && nested.is_none() {
            nested = value;
        }
    }
    (user, direct.or(nested))
}

/// go-keyring's blob: the token, or "go-keyring-base64:" + Base64 of it.
pub fn decode_gh_keyring(raw: &str) -> Option<String> {
    let value = raw.replace('\0', "");
    let value = value.trim();
    let token = match value.strip_prefix("go-keyring-base64:") {
        Some(b64) => String::from_utf8(base64_std(b64)?).ok()?.replace('\0', ""),
        None => value.to_string(),
    };
    let token = token.trim().to_string();
    (!token.is_empty()).then_some(token)
}

fn gh_hosts_path() -> PathBuf {
    env_dir("GH_CONFIG_DIR")
        .unwrap_or_else(|| env_dir("APPDATA").unwrap_or_default().join("GitHub CLI"))
        .join("hosts.yml")
}

/// The token `gh auth login` stored, and where it came from.
fn github_cli_token() -> Option<(String, &'static str)> {
    let yaml = std::fs::metadata(gh_hosts_path())
        .ok()
        .filter(|m| m.len() < 1 << 20)
        .and_then(|_| std::fs::read_to_string(gh_hosts_path()).ok())
        .unwrap_or_default();
    let (user, plain) = parse_gh_hosts(&yaml);
    let mut targets = vec!["gh:github.com:".to_string()];
    if let Some(u) = &user {
        targets.push(format!("gh:github.com:{u}"));
    }
    if let Some(t) = targets
        .iter()
        .find_map(|t| credential(t).and_then(|raw| decode_gh_keyring(&raw)))
    {
        return Some((t, "GitHub CLI"));
    }
    if let Some(t) = plain {
        return Some((t, "GitHub CLI"));
    }
    // Only when gh is installed: it prints the token it keeps (read-only).
    if on_path("gh") {
        return run_cli(&["gh", "auth", "token"], Duration::from_secs(5)).map(|t| (t, "GitHub CLI"));
    }
    None
}

fn copilot_token() -> Option<(String, &'static str)> {
    let local = env_dir("LOCALAPPDATA")
        .unwrap_or_default()
        .join("github-copilot")
        .join("apps.json");
    let config = home().join(".config").join("github-copilot").join("apps.json");
    [local, config]
        .iter()
        .find_map(|p| copilot_apps(p))
        .map(|t| (t, "GitHub Copilot"))
        .or_else(github_cli_token)
}

pub fn parse_copilot(body: &Value) -> ProviderUsage {
    let plan = text(body, "copilot_plan").map(|p| plan_label(&p)).unwrap_or_default();
    let resets_at = text(body, "quota_reset_date_utc")
        .or_else(|| text(body, "quota_reset_date"))
        .and_then(|d| parse_date(&d));
    let mut meters = Vec::new();
    let mut note = String::new();
    if let Some(premium) = body.get("quota_snapshots").and_then(|s| s.get("premium_interactions")) {
        if premium.get("unlimited") == Some(&Value::Bool(true)) {
            note = "bez limitu".into();
        } else if let Some(left) = premium.get("percent_remaining").and_then(number) {
            meters.push(Meter {
                label: "mies.".into(),
                long_label: "Żądania premium w tym miesiącu".into(),
                window: UsageWindow {
                    used: used_pct((100.0 - left) / 100.0),
                    resets_at,
                },
            });
        }
    }
    ProviderUsage {
        status: UsageStatus::Ok,
        note,
        plan,
        meters,
        ..ProviderUsage::default()
    }
}

fn load_copilot() -> Outcome {
    let Some((token, source)) = copilot_token() else {
        return Outcome::Missing("zaloguj się: gh auth login");
    };
    let res = match send(
        "GET",
        "https://api.github.com/copilot_internal/user",
        vec![
            header("Authorization", format!("Bearer {token}")),
            header("Accept", "application/vnd.github+json"),
            header("X-GitHub-Api-Version", "2022-11-28"),
        ],
        None,
    ) {
        Ok(r) => r,
        Err(e) => return Outcome::Failed(e),
    };
    match res.status {
        200..=299 => match serde_json::from_slice::<Value>(&res.body) {
            Ok(body) => Outcome::Read(ProviderUsage {
                source: source.into(),
                ..parse_copilot(&body)
            }),
            Err(e) => Outcome::Failed(format!("Copilot: {e}")),
        },
        // The account has no Copilot.
        403 | 404 => Outcome::Missing("brak Copilota na tym koncie GitHub"),
        s => failure(s, "Copilot"),
    }
}

// ---------------------------------------------------------------- OpenRouter

fn openrouter_key() -> Option<(String, &'static str)> {
    if let Some(k) = secrets::get(OPENROUTER_SECRET) {
        return Some((k, "klucz z ustawień widżetu"));
    }
    if let Some(k) = std::env::var("OPENROUTER_API_KEY")
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
    {
        return Some((k, "zmienna OPENROUTER_API_KEY"));
    }
    let dir = env_dir("OPENROUTER_CONFIG_DIR").unwrap_or_else(|| home().join(".openrouter"));
    let v = read_json(&dir.join("auth.json"))?;
    ["api_key", "key", "token"]
        .iter()
        .find_map(|k| text(&v, k))
        .map(|k| (k, "~/.openrouter/auth.json"))
}

pub fn parse_openrouter(body: &Value) -> Option<ProviderUsage> {
    let data = body.get("data")?;
    let total = data.get("total_credits").and_then(number)?;
    let usage = data.get("total_usage").and_then(number)?;
    let left = (total - usage).max(0.0);
    let used = if total > 0.0 { usage / total } else { 0.0 };
    Some(ProviderUsage {
        status: UsageStatus::Ok,
        meters: vec![Meter {
            label: "zuż.".into(),
            long_label: "Kredyty".into(),
            window: UsageWindow {
                used: used_pct(used),
                resets_at: None,
            },
        }],
        credits: Some((left, total)),
        ..ProviderUsage::default()
    })
}

fn load_openrouter() -> Outcome {
    let Some((key, source)) = openrouter_key() else {
        return Outcome::Missing("dodaj klucz API w ustawieniach");
    };
    let res = match send(
        "GET",
        "https://openrouter.ai/api/v1/credits",
        vec![header("Authorization", format!("Bearer {key}"))],
        None,
    ) {
        Ok(r) => r,
        Err(e) => return Outcome::Failed(e),
    };
    match res.status {
        200..=299 => match serde_json::from_slice::<Value>(&res.body)
            .ok()
            .and_then(|b| parse_openrouter(&b))
        {
            Some(u) => Outcome::Read(ProviderUsage {
                source: source.into(),
                ..u
            }),
            None => Outcome::Failed("OpenRouter: unexpected answer".into()),
        },
        401 | 403 => Outcome::Expired("klucz API odrzucony"),
        s => failure(s, "OpenRouter"),
    }
}

// ---------------------------------------------------------------- Antigravity

/// opentaskbar's `ParseAntigravityCredential`: the access token, unless it has expired.
pub fn antigravity_token(v: &Value) -> Result<(String, Option<String>), &'static str> {
    let auth = v.get("token").filter(|t| t.is_object()).unwrap_or(v);
    let token = text(auth, "access_token")
        .or_else(|| text(auth, "accessToken"))
        .ok_or("missing")?;
    if let Some(expiry) = auth.get("expiry_date").and_then(number)
        && expiry <= now_ms()
    {
        return Err("expired");
    }
    Ok((token, text(v, "plan").or_else(|| text(v, "tier"))))
}

fn group_name(name: &str) -> String {
    match name.trim() {
        n if n.eq_ignore_ascii_case("Gemini Models") => "Gemini".into(),
        n if n.eq_ignore_ascii_case("Claude and GPT models") => "Claude i GPT".into(),
        n => n.to_string(),
    }
}

/// opentaskbar's pools: Gemini Pro (pro/argon/hydrogen/ultra), Gemini Flash, Claude, GPT-OSS.
fn pool_of(model: &str) -> Option<&'static str> {
    let m = model.to_lowercase();
    if let Some(rest) = m.strip_prefix("gemini-") {
        let _ = rest;
        return Some(if ["pro", "argon", "hydrogen", "ultra"].iter().any(|w| m.contains(w)) {
            "Gemini Pro"
        } else {
            "Gemini Flash"
        });
    }
    if m.starts_with("claude-") {
        return Some("Claude");
    }
    m.starts_with("gpt-").then_some("GPT-OSS")
}

/// A bucket's share used: 1 − remaining fraction, or all of it when only a reset is given.
fn bucket_used(b: &Value, reset: Option<f64>) -> Option<f64> {
    match b.get("remaining_fraction").or_else(|| b.get("remainingFraction")) {
        Some(rem) => number(rem).map(|f| (1.0 - f).clamp(0.0, 1.0)),
        None => reset.map(|_| 1.0),
    }
}

pub fn parse_antigravity(body: &Value, plan: Option<String>) -> ProviderUsage {
    let plan = plan
        .or_else(|| text(body, "plan"))
        .or_else(|| text(body, "tier"))
        .unwrap_or_default();
    let mut meters = Vec::new();
    let groups = body
        .pointer("/command/data/groups")
        .or_else(|| body.pointer("/quotaSummary/groups"))
        .or_else(|| body.get("groups"))
        .and_then(Value::as_array);
    if let Some(groups) = groups {
        for g in groups {
            let Some(name) = text(g, "name")
                .or_else(|| text(g, "displayName"))
                .map(|n| group_name(&n))
            else {
                continue;
            };
            for b in g.get("buckets").and_then(Value::as_array).into_iter().flatten() {
                let reset = text(b, "reset_time")
                    .or_else(|| text(b, "resetTime"))
                    .and_then(|r| parse_date(&r));
                let Some(used) = bucket_used(b, reset) else { continue };
                let window = ["window", "refreshWindowLabel", "id", "bucketId"]
                    .iter()
                    .find_map(|k| text(b, k));
                let five_hours =
                    window.is_some_and(|w| w.eq_ignore_ascii_case("5h") || w.to_lowercase().ends_with("-5h"));
                meters.push(Meter {
                    label: format!("{name} {}", if five_hours { "5h" } else { "tydz." }),
                    long_label: format!("{name}, {}", if five_hours { "sesja 5 h" } else { "limit tygodniowy" }),
                    window: UsageWindow {
                        used: used_pct(used),
                        resets_at: reset,
                    },
                });
            }
        }
    } else {
        let mut pools: Vec<(&'static str, f64, Option<f64>)> = Vec::new();
        let mut collect = |model: &str, quota: &Value| {
            let Some(pool) = pool_of(model) else { return };
            let reset = text(quota, "resetTime").and_then(|r| parse_date(&r));
            let Some(used) = bucket_used(quota, reset) else { return };
            match pools.iter_mut().find(|(p, _, _)| *p == pool) {
                Some(entry) if used > entry.1 || ((used - entry.1).abs() < 1e-6 && entry.2.is_none()) => {
                    *entry = (pool, used, reset.or(entry.2));
                }
                Some(_) => {}
                None => pools.push((pool, used, reset)),
            }
        };
        for b in body.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            if let Some(model) = text(b, "modelId") {
                collect(&model, b);
            }
        }
        if let Some(models) = body.get("models").and_then(Value::as_object) {
            for (model, v) in models {
                if let Some(q) = v.get("quotaInfo") {
                    collect(model, q);
                }
            }
        }
        // GPT-OSS sharing Claude's pool exactly is one pool.
        let claude = pools.iter().find(|p| p.0 == "Claude").copied();
        if let Some(c) = claude {
            pools.retain(|p| !(p.0 == "GPT-OSS" && (p.1 - c.1).abs() < 1e-4 && p.2 == c.2));
        }
        for name in ["Gemini Pro", "Gemini Flash", "Claude", "GPT-OSS"] {
            if let Some((_, used, reset)) = pools.iter().find(|p| p.0 == name) {
                meters.push(Meter {
                    label: name.to_string(),
                    long_label: format!("Pula {name}"),
                    window: UsageWindow {
                        used: used_pct(*used),
                        resets_at: *reset,
                    },
                });
            }
        }
    }
    ProviderUsage {
        status: UsageStatus::Ok,
        plan: plan_label(&plan),
        meters,
        ..ProviderUsage::default()
    }
}

fn load_antigravity() -> Outcome {
    // The CLI first, when it is installed.
    if on_path("agy")
        && let Some(out) = run_cli(
            &["agy", "-p", "/usage", "--output-format", "json"],
            Duration::from_secs(20),
        )
        && let Ok(body) = serde_json::from_str::<Value>(&out)
    {
        let u = parse_antigravity(&body, None);
        if !u.meters.is_empty() {
            return Outcome::Read(ProviderUsage {
                source: "agy /usage".into(),
                ..u
            });
        }
    }
    let stored = if env_dir("GEMINI_CONFIG_DIR").is_none() {
        credential("gemini:antigravity").and_then(|j| serde_json::from_str::<Value>(&j).ok())
    } else {
        None
    };
    let stored = stored.or_else(|| {
        let dir = env_dir("GEMINI_CONFIG_DIR").unwrap_or_else(|| home().join(".gemini"));
        read_json(&dir.join("oauth_creds.json"))
    });
    let Some(stored) = stored else {
        return Outcome::Missing("zaloguj się w Antigravity");
    };
    let (token, plan) = match antigravity_token(&stored) {
        Ok(t) => t,
        Err("expired") => return Outcome::Expired("zaloguj się ponownie w Antigravity"),
        Err(_) => return Outcome::Missing("zaloguj się w Antigravity"),
    };
    let res = match send(
        "GET",
        "https://aicode.googleapis.com/v1alpha:fetchQuotaStatus",
        vec![
            header("Authorization", format!("Bearer {token}")),
            header("User-Agent", "antigravity"),
        ],
        None,
    ) {
        Ok(r) => r,
        Err(e) => return Outcome::Failed(e),
    };
    match res.status {
        200..=299 => match serde_json::from_slice::<Value>(&res.body) {
            Ok(body) => Outcome::Read(ProviderUsage {
                source: "logowanie Antigravity".into(),
                ..parse_antigravity(&body, plan)
            }),
            Err(e) => Outcome::Failed(format!("Antigravity: {e}")),
        },
        s => failure(s, "Antigravity"),
    }
}

// ---------------------------------------------------------------- Cursor

fn cursor_db() -> PathBuf {
    env_dir("APPDATA")
        .unwrap_or_default()
        .join("Cursor")
        .join("User")
        .join("globalStorage")
        .join("state.vscdb")
}

/// The Cursor app's session (read-only): its access token and membership.
fn cursor_session() -> Result<(String, String), &'static str> {
    use crate::runtime::sqlite::ReadonlyDatabase;
    let path = cursor_db();
    if !path.is_file() {
        return Err("missing");
    }
    let db = ReadonlyDatabase::open(&path.to_string_lossy()).map_err(|_| "unreadable")?;
    let rows = db
        .all(
            "select key, value from ItemTable where key in \
             ('cursorAuth/accessToken', 'cursorAuth/stripeMembershipType')",
        )
        .map_err(|_| "unreadable")?;
    let get = |k: &str| {
        rows.iter()
            .find(|r| r.first().is_some_and(|x| x == k))
            .and_then(|r| r.get(1))
            .cloned()
    };
    let token = get("cursorAuth/accessToken").map(|t| t.trim().trim_matches('"').to_string());
    let plan = get("cursorAuth/stripeMembershipType").unwrap_or_default();
    match token.filter(|t| !t.is_empty()) {
        Some(t) => Ok((t, plan.trim().trim_matches('"').to_string())),
        None => Err("missing"),
    }
}

pub fn parse_cursor(usage: &Value, plan_info: Option<&Value>, membership: &str) -> Option<ProviderUsage> {
    let plan_usage = usage.get("planUsage")?;
    let total = plan_usage.get("totalPercentUsed").and_then(number)?;
    let info = plan_info.map(|p| p.get("planInfo").unwrap_or(p));
    let ms = |v: Option<&Value>, k: &str| {
        v.and_then(|v| v.get(k))
            .and_then(number)
            .filter(|m| *m > 0.0 && *m <= 253_402_300_799_999.0)
    };
    let plan_name = info
        .and_then(|i| text(i, "planName"))
        .unwrap_or_else(|| membership.to_string());
    let period = info.and_then(|i| text(i, "includedUsagePeriod"));
    let plan_reset = ms(info, "includedUsageResetsAt").or_else(|| ms(info, "billingCycleEnd"));
    let start = ms(Some(usage), "billingCycleStart");
    let end = ms(Some(usage), "billingCycleEnd").or(plan_reset);
    let span_days = match (start, end) {
        (Some(s), Some(e)) if e > s => Some((e - s) / 86_400_000.0),
        _ => None,
    };
    let weekly = period.as_deref() == Some("INCLUDED_USAGE_PERIOD_WEEKLY")
        || (period.as_deref() != Some("INCLUDED_USAGE_PERIOD_MONTHLY")
            && span_days.is_some_and(|d| (5.0..=9.0).contains(&d)));
    Some(ProviderUsage {
        status: UsageStatus::Ok,
        plan: plan_label(&plan_name),
        meters: vec![Meter {
            label: if weekly { "tydz." } else { "mies." }.into(),
            long_label: if weekly {
                "Plan w tym tygodniu"
            } else {
                "Plan w tym okresie rozliczeniowym"
            }
            .into(),
            window: UsageWindow {
                used: used_pct(total / 100.0),
                resets_at: end,
            },
        }],
        ..ProviderUsage::default()
    })
}

fn cursor_call(token: &str, method: &str) -> Result<Response, String> {
    send(
        "POST",
        &format!("https://api2.cursor.sh/aiserver.v1.DashboardService/{method}"),
        vec![
            header("Authorization", format!("Bearer {token}")),
            header("Content-Type", "application/json"),
            header("Connect-Protocol-Version", "1"),
        ],
        Some(b"{}"),
    )
}

fn load_cursor() -> Outcome {
    let (token, membership) = match cursor_session() {
        Ok(s) => s,
        Err("missing") => return Outcome::Missing("zaloguj się w Cursor"),
        Err(_) => return Outcome::Failed("Cursor: state.vscdb".into()),
    };
    // The app renews its own session; refreshing here would rotate it under the app.
    if jwt_expiry(&token).is_some_and(|exp| exp <= now_ms()) {
        return Outcome::Expired("otwórz Cursor, aby odnowić sesję");
    }
    let res = match cursor_call(&token, "GetCurrentPeriodUsage") {
        Ok(r) => r,
        Err(e) => return Outcome::Failed(e),
    };
    if !res.ok() {
        return match res.status {
            401 | 403 => Outcome::Expired("otwórz Cursor, aby odnowić sesję"),
            s => failure(s, "Cursor"),
        };
    }
    let Ok(usage) = serde_json::from_slice::<Value>(&res.body) else {
        return Outcome::Failed("Cursor: unexpected answer".into());
    };
    // Best effort: the plan's name and period.
    let plan = cursor_call(&token, "GetPlanInfo")
        .ok()
        .filter(Response::ok)
        .and_then(|r| serde_json::from_slice::<Value>(&r.body).ok());
    match parse_cursor(&usage, plan.as_ref(), &membership) {
        Some(u) => Outcome::Read(ProviderUsage {
            source: "sesja aplikacji Cursor".into(),
            ..u
        }),
        None => Outcome::Failed("Cursor: no plan usage".into()),
    }
}

// ---------------------------------------------------------------- refresh and pollers

fn index(p: Provider) -> usize {
    match p {
        Provider::Copilot => 0,
        Provider::OpenRouter => 1,
        Provider::Antigravity => 2,
        Provider::Cursor => 3,
    }
}

fn apply(p: Provider, outcome: Outcome) {
    let now = now_ms();
    AI_PROVIDERS.with(|a| {
        a.update(|a| {
            let u = a.of_mut(p);
            match outcome {
                Outcome::Read(next) => *u = ProviderUsage { updated: now, ..next },
                Outcome::Missing(note) => {
                    *u = ProviderUsage {
                        status: UsageStatus::Missing,
                        note: note.into(),
                        updated: now,
                        ..ProviderUsage::default()
                    }
                }
                Outcome::Expired(note) => {
                    u.status = UsageStatus::Expired;
                    u.note = note.into();
                    u.meters.clear();
                    u.credits = None;
                    u.updated = now;
                }
                // Keep what was read last; say why it is old.
                Outcome::RateLimited => {
                    if u.status != UsageStatus::Ok {
                        u.status = UsageStatus::Error;
                    }
                    u.note = "limit zapytań, spróbuję później".into();
                }
                Outcome::Failed(e) => {
                    elog!("[ai-providers] {p:?}: {e}");
                    if u.status != UsageStatus::Ok {
                        u.status = UsageStatus::Error;
                        u.note = "niedostępne".into();
                        u.updated = now;
                    }
                }
            }
        })
    });
}

/// Reads one provider again (skipped while its last read is in flight); `guard` is the poller's tick.
pub fn refresh(p: Provider, guard: Option<TickGuard>) {
    let i = index(p);
    if BUSY.with(|b| b.get()[i]) {
        return;
    }
    BUSY.with(|b| {
        let mut v = b.get();
        v[i] = true;
        b.set(v);
    });
    let work = move || match p {
        Provider::Copilot => load_copilot(),
        Provider::OpenRouter => load_openrouter(),
        Provider::Antigravity => load_antigravity(),
        Provider::Cursor => load_cursor(),
    };
    rt::spawn(
        move || std::panic::catch_unwind(work).unwrap_or_else(|_| Outcome::Failed("panic".into())),
        move |outcome| {
            let _guard = guard;
            BUSY.with(|b| {
                let mut v = b.get();
                v[i] = false;
                b.set(v);
            });
            apply(p, outcome);
        },
    );
}

/// The provider's usage while acquired: every 5 minutes (the endpoints are rate limited), and at
/// once when a saved key changes.
pub fn provider_poller(p: Provider) -> Unsub {
    let release = POLLERS.with(|ps| {
        ps.get_or_init(|| {
            [
                Provider::Copilot,
                Provider::OpenRouter,
                Provider::Antigravity,
                Provider::Cursor,
            ]
            .map(|p| Poller::new(5 * 60_000, false, move |guard| refresh(p, Some(guard))))
        })[index(p)]
        .acquire()
    });
    let off = secrets::on_change(move |name| {
        if p == Provider::OpenRouter && name == OPENROUTER_SECRET {
            refresh(p, None);
        }
    });
    Box::new(move || {
        off();
        release();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plans_and_tokens() {
        assert_eq!(plan_label("individual_pro"), "Individual pro");
        assert_eq!(plan_label("pro"), "Pro");
        let jwt = format!("x.{}.y", "eyJleHAiOjE3MDAwMDAwMDB9"); // {"exp":1700000000}
        assert_eq!(jwt_expiry(&jwt), Some(1_700_000_000_000.0));
        assert_eq!(
            decode_gh_keyring("go-keyring-base64:Z2hvX2FiYw==").as_deref(),
            Some("gho_abc")
        );
        assert_eq!(decode_gh_keyring("gho_xyz\0").as_deref(), Some("gho_xyz"));
        let (user, token) = parse_gh_hosts("github.com:\n    user: octo\n    git_protocol: https\n");
        assert_eq!((user.as_deref(), token), (Some("octo"), None));
        let (_, token) =
            parse_gh_hosts("github.com:\n  oauth_token: \"gho_1\"\n  user: a\nother.com:\n  oauth_token: x\n");
        assert_eq!(token.as_deref(), Some("gho_1"));
    }

    #[test]
    fn parses_answers() {
        let c = parse_copilot(&json!({
            "copilot_plan": "individual",
            "quota_reset_date_utc": "2026-12-01T00:00:00Z",
            "quota_snapshots": { "premium_interactions": { "percent_remaining": 63.5 } }
        }));
        assert_eq!((c.plan.as_str(), c.meters[0].window.used), ("Individual", 37));
        assert!(c.meters[0].window.resets_at.is_some());
        let o = parse_openrouter(&json!({ "data": { "total_credits": 20, "total_usage": 7.66 } })).unwrap();
        assert_eq!(o.meters[0].window.used, 38);
        assert!((o.credits.unwrap().0 - 12.34).abs() < 1e-9);
        let a = parse_antigravity(
            &json!({ "models": {
                "gemini-3-pro": { "quotaInfo": { "remainingFraction": 0.25, "resetTime": "2026-12-01T10:00:00Z" } },
                "claude-sonnet-4-5": { "quotaInfo": { "remainingFraction": 1.0 } },
                "gpt-oss-120b": { "quotaInfo": { "remainingFraction": 1.0 } }
            }}),
            Some("pro_tier".into()),
        );
        let labels: Vec<_> = a.meters.iter().map(|m| (m.label.as_str(), m.window.used)).collect();
        assert_eq!(labels, [("Gemini Pro", 75), ("Claude", 0)]);
        assert_eq!(a.plan, "Pro tier");
        let g = parse_antigravity(
            &json!({ "groups": [{ "name": "Gemini Models", "buckets": [
                { "window": "5h", "remaining_fraction": 0.5 },
                { "window": "weekly", "remaining_fraction": 0.9 }
            ]}]}),
            None,
        );
        assert_eq!(g.meters[0].label, "Gemini 5h");
        assert_eq!(g.meters[1].window.used, 10);
        let cu = parse_cursor(
            &json!({ "planUsage": { "totalPercentUsed": 42.4 }, "billingCycleStart": "1764547200000", "billingCycleEnd": "1767225600000" }),
            Some(&json!({ "planInfo": { "planName": "Pro" } })),
            "pro",
        )
        .unwrap();
        assert_eq!(
            (cu.meters[0].label.as_str(), cu.meters[0].window.used, cu.plan.as_str()),
            ("mies.", 42, "Pro")
        );
        assert!(antigravity_token(&json!({ "token": { "access_token": "t", "expiry_date": 1 } })).is_err());
    }

    /// Which providers find a sign-in on this machine (never prints a token). Read-only.
    #[test]
    #[ignore]
    fn finds_credentials() {
        eprintln!("copilot: {:?}", copilot_token().map(|(_, s)| s));
        eprintln!("openrouter: {:?}", openrouter_key().map(|(_, s)| s));
        eprintln!(
            "cursor: {:?}",
            cursor_session().map(|(t, p)| (jwt_expiry(&t).map(|e| e > now_ms()), p))
        );
        eprintln!(
            "copilot load: {:?}",
            match load_copilot() {
                Outcome::Read(u) => format!("{:?} {:?}", u.plan, u.meters),
                o => format!("{o:?}"),
            }
        );
        eprintln!(
            "cursor load: {:?}",
            match load_cursor() {
                Outcome::Read(u) => format!("{:?}", u.meters),
                o => format!("{o:?}"),
            }
        );
    }
}
