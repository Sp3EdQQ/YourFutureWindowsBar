//! Port of `src/services/providers2-gemini.ts`: the Gemini CLI quota, read the way the CLI's own
//! /stats does (read-only):
//! - the Google login Gemini CLI keeps in `~/.gemini/oauth_creds.json` (access_token, expiry_date);
//! - POST cloudcode-pa.googleapis.com/v1internal:loadCodeAssist gives the Code Assist project and tier;
//! - POST …/v1internal:retrieveUserQuota {project} gives `buckets` (per model: remainingFraction,
//!   resetTime), what /stats shows as "usage remaining".
//!
//! (packages/core/src/code_assist/server.ts and types.ts in google-gemini/gemini-cli.) The token is
//! only ever sent there. The CLI renews its own token while it runs; the dock never refreshes it
//! (that would rewrite the CLI's file), so an expired token asks to open the CLI. These are POSTs,
//! which the remote cache (a GET cache) does not cover: they go straight through WinHTTP, on a worker.

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::net::http::request;
use crate::rt;
use crate::services::ai_usage::{LimitUsage, UsageStatus, UsageWindow};
use crate::services::clock::now_ms;
use crate::services::online_ical::parse_date;
use crate::services::poller::{Poller, TickGuard};
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

#[derive(Clone, Debug, PartialEq)]
pub struct GeminiModelQuota {
    pub model: String,
    /// 0–100.
    pub used: u32,
    pub resets_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct GeminiUsage {
    pub status: UsageStatus,
    pub note: String,
    pub plan: String,
    /// Most used first.
    pub models: Vec<GeminiModelQuota>,
    pub updated: f64,
}

thread_local! {
    pub static GEMINI: Store<GeminiUsage> = Store::default();
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static POLLER: OnceCell<Poller> = const { OnceCell::new() };
}

pub fn gemini_usage() -> GeminiUsage {
    GEMINI.with(|g| g.get().clone())
}

fn gemini_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".gemini")
}

fn endpoint() -> String {
    format!(
        "{}/v1internal",
        std::env::var("CODE_ASSIST_ENDPOINT").unwrap_or_else(|_| "https://cloudcode-pa.googleapis.com".into())
    )
}

/// settings.json may carry `//` comment lines.
fn settings_auth_type(raw: &str) -> String {
    let text: String = raw
        .trim_start_matches('\u{feff}')
        .split('\n')
        .map(|l| if l.trim_start().starts_with("//") { "" } else { l })
        .collect::<Vec<_>>()
        .join("\n");
    let Ok(s) = serde_json::from_str::<Value>(&text) else {
        return String::new();
    };
    s["security"]["auth"]["selectedType"]
        .as_str()
        .or_else(|| s["selectedAuthType"].as_str())
        .unwrap_or("")
        .to_string()
}

/// The auth type chosen in the CLI: quota exists only for the Google login ("oauth-personal").
fn auth_type() -> String {
    std::fs::read_to_string(gemini_dir().join("settings.json"))
        .map(|raw| settings_auth_type(&raw))
        .unwrap_or_default()
}

/// A POST to the Code Assist API: (status, body when ok).
fn post(method: &str, token: &str, body: &Value) -> Result<(u16, Option<Value>), String> {
    let headers = [
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let payload = body.to_string();
    let res = request(
        "POST",
        &format!("{}:{method}", endpoint()),
        &headers,
        Some(payload.as_bytes()),
        15_000,
    )
    .map_err(|e| e.message)?;
    if !res.ok() {
        return Ok((res.status, None));
    }
    let v = serde_json::from_slice(&res.body).map_err(|e| e.to_string())?;
    Ok((res.status, Some(v)))
}

/// "gemini-2.5-pro" -> "2.5 Pro".
pub fn gemini_model_label(id: &str) -> String {
    let id = id.strip_prefix("models/").unwrap_or(id);
    let id = id.strip_prefix("gemini-").unwrap_or(id);
    let id = id.strip_suffix("_vertex").unwrap_or(id);
    id.split('-')
        .map(|p| {
            if p.starts_with(|c: char| c.is_ascii_digit()) {
                p.to_string()
            } else {
                let mut c = p.chars();
                c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The Code Assist project and plan, found once (cleared when the token stops working).
static PROJECT: Mutex<(Option<String>, String)> = Mutex::new((None, String::new()));

enum Outcome {
    Missing(&'static str),
    /// The token no longer works; the plan when known.
    Expired(Option<String>),
    /// An HTTP error; the plan when known.
    Failed(u16, Option<String>),
    NoProject(String),
    Quota(String, Vec<GeminiModelQuota>),
    Offline(String),
}

/// The quota buckets: per model, the most used bucket, most used model first.
fn parse_buckets(body: &Value) -> Vec<GeminiModelQuota> {
    let mut models: Vec<(String, GeminiModelQuota)> = Vec::new();
    for b in body["buckets"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let (Some(rf), Some(id)) = (
            b["remainingFraction"].as_f64(),
            b["modelId"].as_str().filter(|m| !m.is_empty()),
        ) else {
            continue;
        };
        let used = js_round((1.0 - rf) * 100.0).clamp(0.0, 100.0) as u32;
        let resets_at = b["resetTime"].as_str().and_then(parse_date);
        let quota = GeminiModelQuota {
            model: gemini_model_label(id),
            used,
            resets_at,
        };
        match models.iter_mut().find(|(k, _)| k == id) {
            Some((_, prev)) if used > prev.used => *prev = quota,
            Some(_) => {}
            None => models.push((id.to_string(), quota)),
        }
    }
    let mut out: Vec<GeminiModelQuota> = models.into_iter().map(|(_, q)| q).collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.used));
    out
}

fn read_gemini() -> Outcome {
    let path = gemini_dir().join("oauth_creds.json");
    if !path.exists() {
        return Outcome::Missing("nie zainstalowano");
    }
    let kind = auth_type();
    if !kind.is_empty() && kind != "oauth-personal" {
        return Outcome::Missing("brak logowania Google");
    }
    let creds: Value = match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => return Outcome::Offline(e),
    };
    let Some(token) = creds["access_token"].as_str().filter(|t| !t.is_empty()) else {
        return Outcome::Missing("brak logowania");
    };
    let mut project = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    if creds["expiry_date"].as_f64().is_some_and(|e| e != 0.0 && e <= now_ms()) {
        return Outcome::Expired(Some(project.1.clone()));
    }
    if project.0.is_none() {
        let env_project = ["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_PROJECT_ID"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
        let mut metadata = Map::new();
        metadata.insert("ideType".into(), json!("IDE_UNSPECIFIED"));
        metadata.insert("platform".into(), json!("PLATFORM_UNSPECIFIED"));
        metadata.insert("pluginType".into(), json!("GEMINI"));
        let mut body = Map::new();
        if let Some(p) = &env_project {
            body.insert("cloudaicompanionProject".into(), json!(p));
            metadata.insert("duetProject".into(), json!(p));
        }
        body.insert("metadata".into(), Value::Object(metadata));
        let (status, load) = match post("loadCodeAssist", token, &Value::Object(body)) {
            Ok(r) => r,
            Err(e) => return Outcome::Offline(e),
        };
        if status == 401 || status == 403 {
            return Outcome::Expired(None);
        }
        let Some(load) = load else {
            return Outcome::Failed(status, None);
        };
        let p = &load["cloudaicompanionProject"];
        let id = p.as_str().or_else(|| p["id"].as_str()).filter(|s| !s.is_empty());
        project.0 = id.map(str::to_string).or(env_project);
        project.1 = load["paidTier"]["name"]
            .as_str()
            .or_else(|| load["currentTier"]["name"].as_str())
            .unwrap_or("")
            .to_string();
        if project.0.is_none() {
            return Outcome::NoProject(project.1.clone());
        }
    }
    let plan = project.1.clone();
    let (status, quota) = match post("retrieveUserQuota", token, &json!({ "project": project.0 })) {
        Ok(r) => r,
        Err(e) => return Outcome::Offline(e),
    };
    if status == 401 || status == 403 {
        project.0 = None;
        return Outcome::Expired(Some(plan));
    }
    match quota {
        None => Outcome::Failed(status, Some(plan)),
        Some(q) => Outcome::Quota(plan, parse_buckets(&q)),
    }
}

fn apply(u: &mut GeminiUsage, outcome: Outcome, now: f64) {
    u.updated = now;
    let had = if u.models.is_empty() {
        UsageStatus::Error
    } else {
        UsageStatus::Ok
    };
    match outcome {
        Outcome::Missing(note) => {
            u.status = UsageStatus::Missing;
            u.note = note.into();
        }
        Outcome::Expired(plan) => {
            u.status = UsageStatus::Expired;
            u.note = "otwórz Gemini CLI".into();
            if let Some(p) = plan {
                u.plan = p;
            }
        }
        Outcome::Failed(status, plan) => {
            u.status = had;
            u.note = format!("błąd {status}");
            if let Some(p) = plan {
                u.plan = p;
            }
        }
        Outcome::NoProject(plan) => {
            u.status = UsageStatus::Error;
            u.note = "brak projektu".into();
            u.plan = plan;
        }
        Outcome::Quota(plan, models) => {
            u.status = UsageStatus::Ok;
            u.note = String::new();
            u.plan = plan;
            u.models = models;
        }
        Outcome::Offline(_) => {
            u.status = had;
            u.note = "brak połączenia".into();
        }
    }
}

/// Reads the quota (skipped while a read is in flight).
pub fn refresh_gemini(guard: Option<TickGuard>) {
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    rt::spawn(read_gemini, move |outcome| {
        BUSY.with(|b| b.set(false));
        if let Outcome::Offline(e) = &outcome {
            elog!("[providers2] gemini {e}");
        }
        GEMINI.with(|g| g.update(|u| apply(u, outcome, now_ms())));
        drop(guard);
    });
}

/// Daily quotas: every 10 minutes is plenty. Returns the release function.
pub fn gemini_poller() -> Unsub {
    POLLER.with(|p| {
        p.get_or_init(|| Poller::new(10 * 60_000, false, |guard| refresh_gemini(Some(guard))))
            .acquire()
    })
}

fn in_hours(h: f64) -> f64 {
    now_ms() + h * 3_600_000.0
}

pub fn gemini_demo() -> GeminiUsage {
    GeminiUsage {
        status: UsageStatus::Ok,
        note: String::new(),
        plan: "Gemini Code Assist".into(),
        models: vec![
            GeminiModelQuota {
                model: "2.5 Pro".into(),
                used: 46,
                resets_at: Some(in_hours(9.5)),
            },
            GeminiModelQuota {
                model: "2.5 Flash".into(),
                used: 12,
                resets_at: Some(in_hours(9.5)),
            },
        ],
        updated: now_ms(),
    }
}

/// The Gemini quota as a LimitUsage (most used model in `session`), for the "Limity AI" tile.
pub fn gemini_limits(preview: bool) -> LimitUsage {
    let u = if preview { gemini_demo() } else { gemini_usage() };
    LimitUsage {
        status: u.status,
        note: u.note,
        plan: u.plan,
        session: u.models.first().map(|m| UsageWindow {
            used: m.used,
            resets_at: m.resets_at,
        }),
        weekly: None,
        weekly_model: None,
        updated: u.updated,
        from_app: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_settings() {
        assert_eq!(gemini_model_label("gemini-2.5-pro"), "2.5 Pro");
        assert_eq!(
            gemini_model_label("models/gemini-2.5-flash-lite_vertex"),
            "2.5 Flash Lite"
        );
        assert_eq!(
            settings_auth_type(
                "\u{feff}{\n  // chosen in /auth\n  \"security\": { \"auth\": { \"selectedType\": \"oauth-personal\" } }\n}"
            ),
            "oauth-personal"
        );
        assert_eq!(
            settings_auth_type(r#"{"selectedAuthType":"gemini-api-key"}"#),
            "gemini-api-key"
        );
        assert_eq!(settings_auth_type("not json"), "");
    }

    #[test]
    fn quota_buckets() {
        let body = json!({ "buckets": [
            { "remainingFraction": 0.9, "resetTime": "2026-11-27T00:00:00Z", "modelId": "gemini-2.5-flash", "tokenType": "REQUESTS" },
            { "remainingFraction": 0.54, "resetTime": "2026-11-27T00:00:00Z", "modelId": "gemini-2.5-pro", "tokenType": "REQUESTS" },
            { "remainingFraction": 0.5, "modelId": "gemini-2.5-flash", "tokenType": "TOKENS" },
            { "remainingFraction": 0.1 },
            { "modelId": "gemini-x" },
        ]});
        let models = parse_buckets(&body);
        assert_eq!(
            models.iter().map(|m| (m.model.as_str(), m.used)).collect::<Vec<_>>(),
            [("2.5 Flash", 50), ("2.5 Pro", 46)]
        );
        assert_eq!(models[1].resets_at, parse_date("2026-11-27T00:00:00Z"));
        let mut u = GeminiUsage::default();
        apply(&mut u, Outcome::Quota("Gemini Code Assist".into(), models), 1.0);
        assert_eq!(u.status, UsageStatus::Ok);
        // Errors after a good read keep its numbers.
        apply(&mut u, Outcome::Failed(500, None), 2.0);
        assert_eq!(
            (u.status, u.note.as_str(), u.plan.as_str()),
            (UsageStatus::Ok, "błąd 500", "Gemini Code Assist")
        );
        apply(&mut u, Outcome::Expired(None), 3.0);
        assert_eq!((u.status, u.note.as_str()), (UsageStatus::Expired, "otwórz Gemini CLI"));
    }
}
