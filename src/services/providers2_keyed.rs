//! Port of `src/services/providers2-keyed.ts`: providers that answer with the user's own key (pasted
//! in the widget's settings). Each key is sent only to its provider's endpoint, through the remote
//! cache (`net::remote`: cache, backoff, shared requests). Errors are messages like the original's
//! `HttpError` ("DeepSeek 401: …"); the widgets turn them into a short reason.

use serde_json::Value;

use crate::net::remote::remote_json;
use crate::services::online_ical::{parse_date, utc_fields, utc_ms};
use crate::util::js_round;

/// JavaScript's `Number(v)` for a JSON value (NaN when it is not a number).
pub fn js_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) if s.trim().is_empty() => 0.0,
        Value::String(s) => s.trim().parse().unwrap_or(f64::NAN),
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

/// `Number(v) || 0`.
fn num_or_zero(v: &Value) -> f64 {
    let n = js_number(v);
    if n.is_nan() { 0.0 } else { n }
}

// ---------------------------------------------------------------- DeepSeek

#[derive(Clone, Debug, PartialEq)]
pub struct DeepseekBalance {
    /// False when the balance no longer covers API calls.
    pub available: bool,
    pub currency: String,
    pub total: f64,
    pub granted: f64,
    pub topped_up: f64,
}

fn parse_deepseek(body: &Value) -> DeepseekBalance {
    let infos = body["balance_infos"].as_array().map(Vec::as_slice).unwrap_or_default();
    let main = infos
        .iter()
        .find(|i| js_number(&i["total_balance"]) > 0.0)
        .or_else(|| infos.first());
    let field = |k: &str| main.map_or(0.0, |m| num_or_zero(&m[k]));
    DeepseekBalance {
        available: body["is_available"] != Value::Bool(false),
        currency: main.and_then(|m| m["currency"].as_str()).unwrap_or("USD").to_string(),
        total: field("total_balance"),
        granted: field("granted_balance"),
        topped_up: field("topped_up_balance"),
    }
}

/// GET https://api.deepseek.com/user/balance (api-docs.deepseek.com/api/get-user-balance). The API
/// reports only the balance (per currency, CNY or USD); it has no usage/spend endpoint.
pub fn deepseek_balance(key: &str, done: impl FnOnce(Result<DeepseekBalance, String>) + 'static) {
    let auth = format!("Bearer {}", key.trim());
    remote_json(
        "https://api.deepseek.com/user/balance",
        &[("Authorization", &auth)],
        "DeepSeek",
        move |r| done(r.map(|(body, _)| parse_deepseek(&body)).map_err(|e| e.message)),
    );
}

// ---------------------------------------------------------------- Z.ai / Zhipu GLM Coding Plan

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZaiWindow {
    /// 0–100.
    pub used: u32,
    pub resets_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ZaiQuota {
    pub plan: String,
    /// The 5 h token window.
    pub tokens: Option<ZaiWindow>,
    /// Monthly MCP (web search/reader) calls: the window, the calls made and allowed.
    pub mcp: Option<(ZaiWindow, f64, f64)>,
}

/// Epoch ms (or s) as a number or a numeric string, or a date string.
fn reset_time(raw: &Value) -> Option<f64> {
    let scale = |t: f64| if t < 1e12 { t * 1000.0 } else { t };
    match raw {
        Value::Number(n) => n.as_f64().filter(|t| *t > 0.0).map(scale),
        Value::String(s) => {
            let n = js_number(raw);
            let t = if n.is_finite() { Some(n) } else { parse_date(s) };
            t.filter(|t| t.is_finite() && *t > 0.0).map(scale)
        }
        _ => None,
    }
}

fn pct(v: &Value) -> u32 {
    js_round(num_or_zero(v)).clamp(0.0, 100.0) as u32
}

fn parse_zai(body: &Value) -> Result<ZaiQuota, String> {
    let code = body.get("code");
    let bad_code = code.is_some_and(|c| c.as_f64() != Some(200.0) && c.as_f64() != Some(0.0));
    if body["success"] == Value::Bool(false) || bad_code {
        let code = match code {
            Some(Value::Number(n)) => n.to_string(),
            Some(other) => other.to_string(),
            None => "?".into(),
        };
        return Err(format!("Z.ai {code}: {}", body["msg"].as_str().unwrap_or("")));
    }
    let limits = body["data"]["limits"].as_array().map(Vec::as_slice).unwrap_or_default();
    let find = |t: &str| limits.iter().find(|l| l["type"] == t);
    let level = body["data"]["planName"]
        .as_str()
        .or_else(|| body["data"]["level"].as_str())
        .unwrap_or("");
    let plan = {
        let mut c = level.chars();
        c.next()
            .map(|f| f.to_uppercase().chain(c.as_str().to_lowercase().chars()).collect())
            .unwrap_or_default()
    };
    let window = |l: &Value| ZaiWindow {
        used: pct(&l["percentage"]),
        resets_at: reset_time(&l["nextResetTime"]),
    };
    Ok(ZaiQuota {
        plan,
        tokens: find("TOKENS_LIMIT").map(window),
        mcp: find("TIME_LIMIT").map(|l| (window(l), num_or_zero(&l["currentValue"]), num_or_zero(&l["usage"]))),
    })
}

/// The quota of the GLM Coding Plan, from the endpoint Z.ai's own `glm-plan-usage` plugin queries
/// (github.com/zai-org/zai-coding-plugins, query-usage.mjs): GET {base}/api/monitor/usage/quota/limit
/// with the plan's API key as the bare Authorization header. Not in the public API reference: the
/// plugin is the only documented client. Errors come back as HTTP 200 with `success: false`.
pub fn zai_quota(key: &str, region: &str, done: impl FnOnce(Result<ZaiQuota, String>) + 'static) {
    let base = if region == "cn" {
        "https://open.bigmodel.cn"
    } else {
        "https://api.z.ai"
    };
    let key = key.trim();
    let bare = if key.len() > 6 && key[..6].eq_ignore_ascii_case("bearer") && key[6..].starts_with(char::is_whitespace)
    {
        key[6..].trim_start()
    } else {
        key
    };
    remote_json(
        &format!("{base}/api/monitor/usage/quota/limit"),
        &[("Authorization", bare), ("Accept-Language", "en-US,en")],
        "Z.ai",
        move |r| done(r.map_err(|e| e.message).and_then(|(body, _)| parse_zai(&body))),
    );
}

// ---------------------------------------------------------------- DataFast

/// YYYY-MM-DD of the local day `back` days before the day of `now`.
fn local_day(now: f64, back: i64) -> String {
    let t = crate::services::clock::local::local_time(now);
    let (y, m, d, ..) = utc_fields(utc_ms(t.wYear as i64, t.wMonth as i64, t.wDay as i64 - back, 12, 0, 0));
    format!("{y}-{m:02}-{d:02}")
}

/// `application/x-www-form-urlencoded`, as URLSearchParams writes it.
pub fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Visitors per day, oldest first (today last), from the time-series rows.
fn parse_datafast(body: &Value, now: f64, days: usize) -> Vec<f64> {
    let mut by_day: Vec<(String, f64)> = Vec::new();
    for row in body["data"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let Some(ts) = row["timestamp"].as_str().filter(|t| !t.is_empty()) else {
            continue;
        };
        let day: String = ts.chars().take(10).collect();
        let n = num_or_zero(&row["visitors"]);
        match by_day.iter_mut().find(|(d, _)| *d == day) {
            Some((_, v)) => *v += n,
            None => by_day.push((day, n)),
        }
    }
    (0..days)
        .map(|i| {
            let day = local_day(now, (days - 1 - i) as i64);
            by_day.iter().find(|(d, _)| *d == day).map_or(0.0, |(_, n)| *n)
        })
        .collect()
}

/// Visitors per day over the last `days` days, oldest first (today last), from DataFast's
/// time-series API (datafa.st/docs/api/website/analytics/timeseries): a `df_` website key alone,
/// or a `dft_` account token with the website id.
pub fn datafast_visitors(
    key: &str,
    website_id: &str,
    days: usize,
    done: impl FnOnce(Result<Vec<f64>, String>) + 'static,
) {
    let now = crate::services::clock::now_ms();
    let mut params = vec![
        ("fields", "visitors".to_string()),
        ("interval", "day".to_string()),
        ("startAt", local_day(now, days as i64 - 1)),
        ("endAt", local_day(now, 0)),
    ];
    if !website_id.trim().is_empty() {
        params.push(("websiteId", website_id.trim().to_string()));
    }
    let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect();
    let auth = format!("Bearer {}", key.trim());
    remote_json(
        &format!("https://datafa.st/api/v1/analytics/timeseries?{}", query.join("&")),
        &[("Authorization", &auth)],
        "DataFast",
        move |r| {
            done(
                r.map(|(body, _)| parse_datafast(&body, now, days))
                    .map_err(|e| e.message),
            )
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deepseek() {
        let b = parse_deepseek(&json!({
            "is_available": true,
            "balance_infos": [
                { "currency": "CNY", "total_balance": "0.00", "granted_balance": "0.00", "topped_up_balance": "0.00" },
                { "currency": "USD", "total_balance": "18.42", "granted_balance": "2.00", "topped_up_balance": "16.42" },
            ]
        }));
        assert_eq!(
            (b.currency.as_str(), b.total, b.granted, b.topped_up),
            ("USD", 18.42, 2.0, 16.42)
        );
        assert!(b.available);
        let empty = parse_deepseek(&json!({ "is_available": false, "balance_infos": [] }));
        assert_eq!(
            (empty.available, empty.currency.as_str(), empty.total),
            (false, "USD", 0.0)
        );
    }

    #[test]
    fn zai() {
        let q = parse_zai(&json!({
            "code": 200, "msg": "Operation successful", "success": true,
            "data": { "level": "PRO", "limits": [
                { "type": "TOKENS_LIMIT", "percentage": 34.4, "nextResetTime": 1795718700000_i64 },
                { "type": "TIME_LIMIT", "percentage": 12, "currentValue": 120, "usage": 1000, "nextResetTime": "1795718700" },
            ]}
        }))
        .unwrap();
        assert_eq!(q.plan, "Pro");
        assert_eq!(
            q.tokens,
            Some(ZaiWindow {
                used: 34,
                resets_at: Some(1_795_718_700_000.0)
            })
        );
        let (w, current, total) = q.mcp.unwrap();
        assert_eq!(
            (w.used, w.resets_at, current, total),
            (12, Some(1_795_718_700_000.0), 120.0, 1000.0)
        );
        assert_eq!(
            parse_zai(&json!({ "code": 1001, "msg": "Invalid API key", "success": false })),
            Err("Z.ai 1001: Invalid API key".to_string())
        );
        assert_eq!(reset_time(&json!("2026-11-26T18:45:00Z")), Some(1_795_718_700_000.0));
        assert_eq!(reset_time(&json!(0)), None);
    }

    #[test]
    fn datafast() {
        let now = crate::services::clock::now_ms();
        let today = local_day(now, 0);
        let yesterday = local_day(now, 1);
        let body = json!({ "status": "success", "data": [
            { "timestamp": format!("{yesterday}T00:00:00.000Z"), "visitors": 120 },
            { "timestamp": format!("{today}T00:00:00.000Z"), "visitors": 30 },
            { "timestamp": format!("{today}T12:00:00.000Z"), "visitors": "12" },
            { "visitors": 999 },
        ]});
        let days = parse_datafast(&body, now, 14);
        assert_eq!(days.len(), 14);
        assert_eq!(&days[12..], [120.0, 42.0]);
        assert_eq!(days[..12].iter().sum::<f64>(), 0.0);
        assert_eq!(form_encode("abc 1/ü"), "abc+1%2F%C3%BC");
    }
}
