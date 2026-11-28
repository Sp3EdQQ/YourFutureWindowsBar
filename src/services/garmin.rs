//! Garmin Connect: today's numbers from the user's own Garmin account (steps, Body Battery, sleep,
//! resting heart rate, stress, training readiness, HRV, the last activity).
//!
//! Garmin has no API for personal use, so the dock signs in the way the Garmin Connect iOS app does,
//! after python-garminconnect (MIT): sso.garmin.com's mobile login (with the code Garmin sends when
//! the account has two-step verification), the service ticket traded for the app's DI OAuth2
//! tokens at diauth.garmin.com, and connectapi.garmin.com read with them. The password only goes
//! to that sign-in and is never stored; the tokens are kept with DPAPI (`secrets`) and refreshed
//! as they expire. Garmin changes this sign-in from time to time and rate-limits it hard, so a
//! failure says what Garmin answered and nothing retries a sign-in on its own.

use std::cell::{Cell, RefCell};
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::net::http::{HttpError, Response, Session};
use crate::rt;
use crate::services::clock::now_ms;
use crate::services::poller::{Poller, TickGuard};
use crate::services::secrets;
use crate::ui::store::Store;
use crate::util::Unsub;

const SSO: &str = "https://sso.garmin.com";
const CONNECTAPI: &str = "https://connectapi.garmin.com";
const DI_TOKEN_URL: &str = "https://diauth.garmin.com/di-oauth2-service/oauth/token";
const DI_GRANT_TYPE: &str = "https://connectapi.garmin.com/di-oauth2-service/oauth/grant/service_ticket";
/// The app identities the DI token service knows, newest first.
const DI_CLIENT_IDS: [&str; 4] = [
    "GARMIN_CONNECT_MOBILE_ANDROID_DI_2025Q2",
    "GARMIN_CONNECT_MOBILE_ANDROID_DI_2024Q4",
    "GARMIN_CONNECT_MOBILE_ANDROID_DI",
    "GARMIN_CONNECT_MOBILE_IOS_DI",
];
const IOS_CLIENT_ID: &str = "GCM_IOS_DARK";
const IOS_SERVICE_URL: &str = "https://mobile.integration.garmin.com/gcm/ios";
const IOS_LOGIN_UA: &str =
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148";
const NATIVE_UA: &str = "GCM-Android-5.23";
const NATIVE_X_GARMIN_UA: &str =
    "com.garmin.android.apps.connectmobile/5.23; ; Google/sdk_gphone64_arm64/google; Android/33; Dalvik/2.1.0";

/// Where the tokens are kept (`secrets`).
pub const TOKENS_SECRET: &str = "garmin-tokens";
/// What a click on the widget opens.
pub const CONNECT_URL: &str = "https://connect.garmin.com/modern/";
/// The watch syncs every few minutes at best; a quarter of an hour keeps well clear of Garmin's limits.
const POLL_MS: u64 = 15 * 60_000;
/// A token this close to its expiry is refreshed before use.
const REFRESH_AHEAD_MS: f64 = 15.0 * 60_000.0;
const TIMEOUT_MS: u32 = 30_000;

// ---------------------------------------------------------------- data

/// The sign-in the dock keeps (as JSON, encrypted): the DI tokens and who they belong to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub client_id: String,
    /// The profile's `displayName`, which the daily endpoints take in their path.
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub full_name: String,
}

impl Tokens {
    /// The name to show for the account.
    pub fn account(&self) -> String {
        if self.full_name.trim().is_empty() {
            self.display_name.clone()
        } else {
            self.full_name.trim().to_string()
        }
    }
}

/// The last activity on the account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    pub name: String,
    /// Garmin's type key ("running", "cycling", "strength_training"…).
    pub kind: String,
    /// Local start, "2026-11-28 07:12:03".
    pub start: String,
    pub distance_m: Option<f64>,
    pub duration_s: Option<f64>,
    pub kcal: Option<f64>,
}

/// One day's numbers. Anything the watch does not measure (or has not synced yet) is None.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Day {
    pub date: String,
    pub steps: Option<f64>,
    pub step_goal: Option<f64>,
    pub distance_m: Option<f64>,
    pub active_kcal: Option<f64>,
    pub floors: Option<f64>,
    /// Moderate minutes plus vigorous ones counted twice, as Garmin counts them toward the goal.
    pub intensity_min: Option<f64>,
    pub resting_hr: Option<f64>,
    pub stress: Option<f64>,
    pub battery: Option<f64>,
    pub battery_high: Option<f64>,
    pub battery_low: Option<f64>,
    pub sleep_s: Option<f64>,
    pub sleep_score: Option<f64>,
    pub readiness: Option<f64>,
    /// Garmin's level key ("PRIME", "HIGH", "MODERATE", "LOW", "POOR").
    pub readiness_level: String,
    pub hrv: Option<f64>,
    /// Garmin's status key ("BALANCED", "UNBALANCED", "LOW", "POOR").
    pub hrv_status: String,
    pub activity: Option<Activity>,
}

/// Sample numbers for a widget with no account signed in.
pub fn demo_day() -> Day {
    Day {
        date: String::new(),
        steps: Some(8412.0),
        step_goal: Some(10_000.0),
        distance_m: Some(6230.0),
        active_kcal: Some(512.0),
        floors: Some(9.0),
        intensity_min: Some(34.0),
        resting_hr: Some(52.0),
        stress: Some(28.0),
        battery: Some(72.0),
        battery_high: Some(95.0),
        battery_low: Some(18.0),
        sleep_s: Some(7.0 * 3600.0 + 32.0 * 60.0),
        sleep_score: Some(84.0),
        readiness: Some(65.0),
        readiness_level: "MODERATE".into(),
        hrv: Some(48.0),
        hrv_status: "BALANCED".into(),
        activity: Some(Activity {
            name: "Bieg".into(),
            kind: "running".into(),
            start: String::new(),
            distance_m: Some(5210.0),
            duration_s: Some(28.0 * 60.0 + 14.0),
            kcal: Some(356.0),
        }),
    }
}

/// Where the sign-in stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    SignedOut,
    SigningIn,
    /// Garmin sent a code (by `method`: "email", "sms", "totp"…) and waits for it.
    Mfa {
        method: String,
    },
    Verifying,
    SignedIn,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Garmin {
    pub phase: Phase,
    /// The signed-in account's name.
    pub account: String,
    /// Why the last sign-in failed.
    pub login_error: String,
    pub day: Option<Day>,
    /// Why the last read failed (the day shown is then the one read before).
    pub error: String,
    /// When `day` was read (epoch ms).
    pub updated_ms: f64,
}

// ---------------------------------------------------------------- failures

#[derive(Clone, Debug, PartialEq)]
enum Fail {
    /// Wrong e-mail or password, or a code Garmin refused.
    Denied(String),
    /// Garmin (its Cloudflare front) blocked or rate-limited the request.
    Blocked(String),
    /// The saved sign-in no longer works.
    Expired,
    Other(String),
}

impl Fail {
    fn text(&self) -> String {
        match self {
            Fail::Denied(m) | Fail::Other(m) => m.clone(),
            Fail::Blocked(m) => format!("{m}. Garmin chwilowo nie wpuszcza tej sieci: spróbuj za kilkanaście minut."),
            Fail::Expired => "sesja Garmin wygasła: zaloguj się ponownie w ustawieniach widżetu".into(),
        }
    }
}

fn net(e: HttpError) -> Fail {
    Fail::Other(format!("brak połączenia z Garmin: {}", e.message))
}

/// 427 and 429 are Garmin's "too many requests"; a 403 on the sign-in pages is Cloudflare's bot check.
fn blocked(r: &Response, what: &str) -> Result<(), Fail> {
    match r.status {
        427 | 429 => Err(Fail::Blocked(format!("{what}: HTTP {}", r.status))),
        403 => Err(Fail::Blocked(format!("{what}: HTTP 403"))),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- HTTP pieces

fn h(k: &str, v: &str) -> (String, String) {
    (k.to_string(), v.to_string())
}

/// `encodeURIComponent`.
fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A random wait between `min` and `max` ms: the SSO answers a form sent the instant its page
/// loaded with 429.
fn pause(min: u64, max: u64) {
    let r = std::collections::hash_map::RandomState::new().build_hasher().finish();
    std::thread::sleep(Duration::from_millis(min + r % (max - min).max(1)));
}

fn signin_url() -> String {
    format!(
        "{SSO}/mobile/sso/en_US/sign-in?clientId={IOS_CLIENT_ID}&service={}",
        enc(IOS_SERVICE_URL)
    )
}

fn login_query() -> String {
    format!("clientId={IOS_CLIENT_ID}&locale=en-US&service={}", enc(IOS_SERVICE_URL))
}

/// The headers of the sign-in form's JSON posts.
fn post_headers() -> Vec<(String, String)> {
    vec![
        h("Accept", "application/json, text/plain, */*"),
        h("Accept-Language", "en-US,en;q=0.9"),
        h("Content-Type", "application/json"),
        h("Origin", SSO),
        h("Referer", &signin_url()),
    ]
}

/// The app's headers on the token and API hosts.
fn native_headers(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out = vec![
        h("X-Garmin-User-Agent", NATIVE_X_GARMIN_UA),
        h("X-Garmin-Paired-App-Version", "10861"),
        h("X-Garmin-Client-Platform", "Android"),
        h("X-App-Ver", "10861"),
        h("X-Lang", "en"),
        h("X-GCExperience", "GC5"),
        h("Accept-Language", "en-US,en;q=0.9"),
    ];
    out.extend(extra.iter().map(|(k, v)| h(k, v)));
    out
}

fn api_session() -> Result<Session, Fail> {
    Session::new(NATIVE_UA).map_err(net)
}

fn jwt_claim(token: &str, claim: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let v: Value = serde_json::from_slice(&crate::services::ai_providers::base64_url(payload)?).ok()?;
    v.get(claim)?.as_str().map(str::to_string)
}

/// True when the access token is gone within `REFRESH_AHEAD_MS` (or its expiry cannot be read).
fn expires_soon(t: &Tokens, now: f64) -> bool {
    crate::services::ai_providers::jwt_expiry(&t.access).is_none_or(|exp| now > exp - REFRESH_AHEAD_MS)
}

// ---------------------------------------------------------------- sign-in (workers)

/// A sign-in waiting for the code Garmin sent: its session holds the SSO cookies the code goes with.
pub struct Pending {
    session: Session,
    method: String,
}

enum Answer {
    Ticket(String),
    Mfa(String),
}

enum SignIn {
    Done(Tokens),
    Mfa(Pending),
}

/// What the SSO's JSON answer to a credential or code post means.
fn answer(r: &Response, what: &str) -> Result<Answer, Fail> {
    blocked(r, what)?;
    let v: Value = serde_json::from_slice(&r.body)
        .map_err(|_| Fail::Other(format!("{what}: nieoczekiwana odpowiedź Garmin (HTTP {})", r.status)))?;
    if v["error"]["status-code"].as_str() == Some("429") {
        return Err(Fail::Blocked(format!("{what}: HTTP 429")));
    }
    let kind = v["responseStatus"]["type"].as_str().unwrap_or("");
    match kind {
        "SUCCESSFUL" => v["serviceTicketId"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(|t| Answer::Ticket(t.to_string()))
            .ok_or_else(|| Fail::Other(format!("{what}: Garmin nie wydał biletu"))),
        "MFA_REQUIRED" => Ok(Answer::Mfa(
            v["customerMfaInfo"]["mfaLastMethodUsed"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or("email")
                .to_string(),
        )),
        "INVALID_USERNAME_PASSWORD" => Err(Fail::Denied("nieprawidłowy e-mail lub hasło".into())),
        "CAPTCHA_REQUIRED" => Err(Fail::Blocked(format!("{what}: Garmin żąda CAPTCHA"))),
        "" => Err(Fail::Other(format!(
            "{what}: nieoczekiwana odpowiedź Garmin (HTTP {})",
            r.status
        ))),
        other => Err(Fail::Other(format!("{what}: Garmin odpowiedział {other}"))),
    }
}

/// E-mail and password: the sign-in page (for its cookies), a pause, the credentials.
fn sign_in(email: &str, password: &str) -> Result<SignIn, Fail> {
    let s = Session::new(IOS_LOGIN_UA).map_err(net)?;
    let page = s
        .request(
            "GET",
            &signin_url(),
            &[
                h(
                    "Accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                ),
                h("Accept-Language", "en-US,en;q=0.9"),
            ],
            None,
            TIMEOUT_MS,
        )
        .map_err(net)?;
    blocked(&page, "strona logowania")?;
    pause(2000, 5000);
    let body = json!({ "username": email, "password": password, "rememberMe": true, "captchaToken": "" }).to_string();
    let r = s
        .request(
            "POST",
            &format!("{SSO}/mobile/api/login?{}", login_query()),
            &post_headers(),
            Some(body.as_bytes()),
            TIMEOUT_MS,
        )
        .map_err(net)?;
    match answer(&r, "logowanie")? {
        Answer::Ticket(t) => signed_in(&t).map(SignIn::Done),
        Answer::Mfa(method) => Ok(SignIn::Mfa(Pending { session: s, method })),
    }
}

/// The code Garmin sent, in the session that asked for it.
fn verify_code(p: &Pending, code: &str) -> Result<Tokens, Fail> {
    let body = json!({
        "mfaMethod": p.method,
        "mfaVerificationCode": code.trim(),
        "rememberMyBrowser": true,
        "reconsentList": [],
        "mfaSetup": false,
    })
    .to_string();
    let r = p
        .session
        .request(
            "POST",
            &format!("{SSO}/mobile/api/mfa/verifyCode?{}", login_query()),
            &post_headers(),
            Some(body.as_bytes()),
            TIMEOUT_MS,
        )
        .map_err(net)?;
    match answer(&r, "kod weryfikacyjny") {
        Ok(Answer::Ticket(t)) => signed_in(&t),
        Ok(Answer::Mfa(_)) => Err(Fail::Denied("Garmin nie przyjął kodu".into())),
        Err(Fail::Other(m)) => Err(Fail::Denied(format!("Garmin nie przyjął kodu ({m})"))),
        Err(e) => Err(e),
    }
}

fn di_post(s: &Session, client_id: &str, accept: &str, body: &str) -> Result<Response, Fail> {
    let basic = format!(
        "Basic {}",
        crate::util::base64_encode(format!("{client_id}:").as_bytes())
    );
    s.request(
        "POST",
        DI_TOKEN_URL,
        &native_headers(&[
            ("Authorization", &basic),
            ("Accept", accept),
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cache-Control", "no-cache"),
        ]),
        Some(body.as_bytes()),
        TIMEOUT_MS,
    )
    .map_err(net)
}

/// The tokens in a DI token answer; the refresh token stays `old`'s when none comes back.
fn tokens_of(r: &Response, client_id: &str, old: Option<&Tokens>) -> Option<Tokens> {
    let v: Value = serde_json::from_slice(&r.body).ok()?;
    let access = v["access_token"].as_str().filter(|t| !t.is_empty())?.to_string();
    let refresh = v["refresh_token"]
        .as_str()
        .map(str::to_string)
        .or_else(|| old.map(|o| o.refresh.clone()))
        .unwrap_or_default();
    let client_id = jwt_claim(&access, "client_id").unwrap_or_else(|| client_id.to_string());
    let mut t = old.cloned().unwrap_or_default();
    t.access = access;
    t.refresh = refresh;
    t.client_id = client_id;
    Some(t)
}

/// The service ticket traded for DI tokens, then the profile read with them: a token the API
/// refuses fails the sign-in here rather than on the first refresh.
fn signed_in(ticket: &str) -> Result<Tokens, Fail> {
    let s = api_session()?;
    let mut tokens = None;
    for id in DI_CLIENT_IDS {
        let body = form(&[
            ("client_id", id),
            ("service_ticket", ticket),
            ("grant_type", DI_GRANT_TYPE),
            ("service_url", IOS_SERVICE_URL),
        ]);
        let r = di_post(&s, id, "application/json,text/html;q=0.9,*/*;q=0.8", &body)?;
        if r.status == 429 {
            return Err(Fail::Blocked("wymiana biletu: HTTP 429".into()));
        }
        if r.ok()
            && let Some(t) = tokens_of(&r, id, None)
        {
            tokens = Some(t);
            break;
        }
    }
    let tokens = tokens.ok_or_else(|| Fail::Other("Garmin nie wydał tokenu dla tego konta".into()))?;
    let mut api = Api {
        s,
        t: tokens,
        changed: false,
    };
    match api.profile() {
        Ok(()) => Ok(api.t),
        Err(Fail::Expired) => Err(Fail::Other("Garmin odrzucił nowy token".into())),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------- the API (workers)

struct Api {
    s: Session,
    t: Tokens,
    /// The tokens or the profile changed: the caller saves them.
    changed: bool,
}

impl Api {
    fn refresh(&mut self) -> Result<(), Fail> {
        if self.t.refresh.is_empty() {
            return Err(Fail::Expired);
        }
        let body = form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &self.t.client_id),
            ("refresh_token", &self.t.refresh),
        ]);
        let r = di_post(&self.s, &self.t.client_id, "application/json", &body)?;
        match r.status {
            200..=299 => {
                let t = tokens_of(&r, &self.t.client_id, Some(&self.t))
                    .ok_or_else(|| Fail::Other("odświeżanie tokenu: nieoczekiwana odpowiedź Garmin".into()))?;
                self.t = t;
                self.changed = true;
                Ok(())
            }
            400 | 401 => Err(Fail::Expired),
            427 | 429 | 403 => Err(Fail::Blocked(format!("odświeżanie tokenu: HTTP {}", r.status))),
            s => Err(Fail::Other(format!("odświeżanie tokenu: HTTP {s}"))),
        }
    }

    fn send(&self, path: &str) -> Result<Response, Fail> {
        let bearer = format!("Bearer {}", self.t.access);
        self.s
            .request(
                "GET",
                &format!("{CONNECTAPI}{path}"),
                &native_headers(&[("Authorization", &bearer), ("Accept", "application/json")]),
                None,
                TIMEOUT_MS,
            )
            .map_err(net)
    }

    /// GET `path` (from the root, query included): None for no content or no such record.
    fn get(&mut self, path: &str) -> Result<Option<Value>, Fail> {
        if expires_soon(&self.t, now_ms()) {
            self.refresh()?;
        }
        let mut r = self.send(path)?;
        if r.status == 401 {
            self.refresh()?;
            r = self.send(path)?;
        }
        match r.status {
            204 | 404 => Ok(None),
            200..=299 if r.body.iter().all(u8::is_ascii_whitespace) => Ok(None),
            200..=299 => serde_json::from_slice(&r.body)
                .map(Some)
                .map_err(|_| Fail::Other(format!("Garmin: nieczytelna odpowiedź ({path})"))),
            401 => Err(Fail::Expired),
            403 | 427 | 429 => Err(Fail::Blocked(format!("Garmin Connect: HTTP {}", r.status))),
            s => Err(Fail::Other(format!("Garmin Connect: HTTP {s}"))),
        }
    }

    /// Who the tokens belong to (`socialProfile`).
    fn profile(&mut self) -> Result<(), Fail> {
        let v = self
            .get("/userprofile-service/socialProfile")?
            .ok_or_else(|| Fail::Other("Garmin nie zwrócił profilu".into()))?;
        let name = v["displayName"].as_str().unwrap_or("").to_string();
        if name.is_empty() {
            return Err(Fail::Other("Garmin nie zwrócił nazwy profilu".into()));
        }
        self.t.display_name = name;
        self.t.full_name = v["fullName"].as_str().unwrap_or("").to_string();
        self.changed = true;
        Ok(())
    }

    /// A part of the day that may be missing: only a dead sign-in or a block fails the read.
    fn optional(&mut self, path: &str) -> Result<Option<Value>, Fail> {
        match self.get(path) {
            Ok(v) => Ok(v),
            Err(e @ (Fail::Expired | Fail::Blocked(_))) => Err(e),
            Err(_) => Ok(None),
        }
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

/// Garmin writes -1 / -2 where it has too little data.
fn level(v: &Value) -> Option<f64> {
    num(v).filter(|n| *n >= 0.0)
}

fn parse_summary(v: &Value, day: &mut Day) {
    day.steps = num(&v["totalSteps"]);
    day.step_goal = num(&v["dailyStepGoal"]).filter(|g| *g > 0.0);
    day.distance_m = num(&v["totalDistanceMeters"]);
    day.active_kcal = num(&v["activeKilocalories"]);
    day.floors = num(&v["floorsAscended"]);
    let moderate = num(&v["moderateIntensityMinutes"]);
    let vigorous = num(&v["vigorousIntensityMinutes"]);
    day.intensity_min = match (moderate, vigorous) {
        (None, None) => None,
        (m, g) => Some(m.unwrap_or(0.0) + 2.0 * g.unwrap_or(0.0)),
    };
    day.resting_hr = level(&v["restingHeartRate"]).filter(|n| *n > 0.0);
    day.stress = level(&v["averageStressLevel"]);
    day.battery = level(&v["bodyBatteryMostRecentValue"]);
    day.battery_high = level(&v["bodyBatteryHighestValue"]);
    day.battery_low = level(&v["bodyBatteryLowestValue"]);
    day.sleep_s = num(&v["sleepingSeconds"]).filter(|s| *s > 0.0);
}

fn parse_sleep(v: &Value, day: &mut Day) {
    let d = &v["dailySleepDTO"];
    if let Some(s) = num(&d["sleepTimeSeconds"]).filter(|s| *s > 0.0) {
        day.sleep_s = Some(s);
    }
    day.sleep_score = num(&d["sleepScores"]["overall"]["value"]);
}

/// The latest training readiness of the day (the endpoint answers a list, one per recalculation).
fn parse_readiness(v: &Value, day: &mut Day) {
    let latest = match v {
        Value::Array(a) => a.iter().filter(|x| num(&x["score"]).is_some()).max_by(|a, b| {
            let t = |x: &Value| x["timestampLocal"].as_str().unwrap_or("").to_string();
            t(a).cmp(&t(b))
        }),
        Value::Object(_) => Some(v),
        _ => None,
    };
    if let Some(x) = latest {
        day.readiness = num(&x["score"]);
        day.readiness_level = x["level"].as_str().unwrap_or("").to_string();
    }
}

fn parse_hrv(v: &Value, day: &mut Day) {
    let s = &v["hrvSummary"];
    day.hrv = num(&s["lastNightAvg"]).filter(|n| *n > 0.0);
    day.hrv_status = s["status"].as_str().unwrap_or("").to_string();
}

fn parse_activity(v: &Value) -> Option<Activity> {
    let a = v.as_array()?.first()?;
    Some(Activity {
        name: a["activityName"].as_str().unwrap_or("").to_string(),
        kind: a["activityType"]["typeKey"].as_str().unwrap_or("").to_string(),
        start: a["startTimeLocal"].as_str().unwrap_or("").to_string(),
        distance_m: num(&a["distance"]).filter(|d| *d > 0.0),
        duration_s: num(&a["duration"]).filter(|d| *d > 0.0),
        kcal: num(&a["calories"]).filter(|d| *d > 0.0),
    })
}

/// The day `date` ("YYYY-MM-DD"), and the tokens when a refresh or the profile changed them.
fn read_day(tokens: Tokens, date: &str) -> (Result<Day, Fail>, Option<Tokens>) {
    let s = match api_session() {
        Ok(s) => s,
        Err(e) => return (Err(e), None),
    };
    let mut api = Api {
        s,
        t: tokens,
        changed: false,
    };
    let day = read_with(&mut api, date);
    let tokens = api.changed.then_some(api.t);
    (day, tokens)
}

fn read_with(api: &mut Api, date: &str) -> Result<Day, Fail> {
    if api.t.display_name.is_empty() {
        api.profile()?;
    }
    let who = enc(&api.t.display_name);
    let mut day = Day {
        date: date.to_string(),
        ..Day::default()
    };
    let summary = api
        .get(&format!(
            "/usersummary-service/usersummary/daily/{who}?calendarDate={date}"
        ))?
        .ok_or_else(|| Fail::Other("Garmin nie zwrócił podsumowania dnia".into()))?;
    if summary["privacyProtected"].as_bool() == Some(true) {
        return Err(Fail::Expired);
    }
    parse_summary(&summary, &mut day);
    if let Some(v) = api.optional(&format!(
        "/wellness-service/wellness/dailySleepData/{who}?date={date}&nonSleepBufferMinutes=60"
    ))? {
        parse_sleep(&v, &mut day);
    }
    if let Some(v) = api.optional(&format!("/metrics-service/metrics/trainingreadiness/{date}"))? {
        parse_readiness(&v, &mut day);
    }
    if let Some(v) = api.optional(&format!("/hrv-service/hrv/{date}"))? {
        parse_hrv(&v, &mut day);
    }
    if let Some(v) = api.optional("/activitylist-service/activities/search/activities?start=0&limit=1")? {
        day.activity = parse_activity(&v);
    }
    Ok(day)
}

// ---------------------------------------------------------------- state (UI thread)

thread_local! {
    static TOKENS: RefCell<Option<Tokens>> = RefCell::new(load_tokens());
    static STATE: Store<Garmin> = Store::new(initial());
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    /// Bumped on every sign-in and sign-out, so an answer from before it is dropped.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static POLLER: Poller = Poller::new(POLL_MS, false, tick);
}

fn load_tokens() -> Option<Tokens> {
    let text = secrets::get(TOKENS_SECRET)?;
    serde_json::from_str::<Tokens>(&text)
        .ok()
        .filter(|t| !t.access.is_empty())
}

fn tokens() -> Option<Tokens> {
    TOKENS.with(|t| t.borrow().clone())
}

fn initial() -> Garmin {
    match tokens() {
        Some(t) => Garmin {
            phase: Phase::SignedIn,
            account: t.account(),
            ..Garmin::default()
        },
        None => Garmin::default(),
    }
}

fn save_tokens(t: &Tokens) {
    if let Ok(text) = serde_json::to_string(t) {
        secrets::set(TOKENS_SECRET, &text);
    }
    TOKENS.with(|s| *s.borrow_mut() = Some(t.clone()));
}

fn generation() -> u64 {
    GENERATION.with(Cell::get)
}

fn next_generation() -> u64 {
    GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    })
}

/// The Garmin state; views that read it redraw when it changes.
pub fn garmin() -> Store<Garmin> {
    STATE.with(Store::clone)
}

/// Reads the account while something uses it; returns the release.
pub fn poller() -> Unsub {
    POLLER.with(Poller::acquire)
}

/// Reads now ("Odśwież teraz").
pub fn refresh_now() {
    POLLER.with(Poller::run_now);
}

fn today() -> String {
    let t = crate::services::clock::local::local_time(now_ms());
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

fn tick(guard: TickGuard) {
    let Some(t) = tokens() else { return };
    let date = today();
    let gen_ = generation();
    rt::spawn(
        move || read_day(t, &date),
        move |(day, tokens)| {
            drop(guard);
            if generation() != gen_ {
                return;
            }
            if let Some(t) = &tokens {
                save_tokens(t);
            }
            let state = garmin();
            match day {
                Ok(day) => state.update(|s| {
                    s.day = Some(day);
                    s.error.clear();
                    s.updated_ms = now_ms();
                    if let Some(t) = &tokens {
                        s.account = t.account();
                    }
                }),
                Err(Fail::Expired) => {
                    elog!("[garmin] the saved sign-in no longer works");
                    sign_out_with(Fail::Expired.text());
                }
                Err(e) => {
                    elog!("[garmin] read failed: {}", e.text());
                    state.update(|s| s.error = e.text());
                }
            }
        },
    );
}

fn finish_sign_in(t: Tokens) {
    next_generation();
    save_tokens(&t);
    PENDING.with(|p| p.borrow_mut().take());
    garmin().set(Garmin {
        phase: Phase::SignedIn,
        account: t.account(),
        ..Garmin::default()
    });
    refresh_now();
}

fn failed_sign_in(e: &Fail) {
    elog!("[garmin] sign-in failed: {}", e.text());
    garmin().update(|s| {
        s.phase = Phase::SignedOut;
        s.login_error = e.text();
    });
}

/// Signs in with e-mail and password (a worker does it: it takes a few seconds). Garmin may then
/// ask for a code (`Phase::Mfa`): `submit_code`.
pub fn sign_in_with(email: String, password: String) {
    let busy = garmin().with(|s| matches!(s.phase, Phase::SigningIn | Phase::Verifying));
    if busy || email.trim().is_empty() || password.is_empty() {
        return;
    }
    let gen_ = next_generation();
    PENDING.with(|p| p.borrow_mut().take());
    garmin().update(|s| {
        s.phase = Phase::SigningIn;
        s.login_error.clear();
    });
    rt::spawn(
        move || sign_in(email.trim(), &password),
        move |r| {
            if generation() != gen_ {
                return;
            }
            match r {
                Ok(SignIn::Done(t)) => finish_sign_in(t),
                Ok(SignIn::Mfa(p)) => {
                    let method = p.method.clone();
                    PENDING.with(|slot| *slot.borrow_mut() = Some(p));
                    garmin().update(|s| s.phase = Phase::Mfa { method });
                }
                Err(e) => failed_sign_in(&e),
            }
        },
    );
}

/// The code Garmin sent. A refused code keeps the sign-in waiting for another.
pub fn submit_code(code: String) {
    if code.trim().is_empty() {
        return;
    }
    let Some(p) = PENDING.with(|p| p.borrow_mut().take()) else {
        return;
    };
    let method = p.method.clone();
    let gen_ = generation();
    garmin().update(|s| {
        s.phase = Phase::Verifying;
        s.login_error.clear();
    });
    rt::spawn(
        move || {
            let r = verify_code(&p, &code);
            (r, p)
        },
        move |(r, p)| {
            if generation() != gen_ {
                return;
            }
            match r {
                Ok(t) => finish_sign_in(t),
                Err(e) => {
                    elog!("[garmin] code refused: {}", e.text());
                    PENDING.with(|slot| *slot.borrow_mut() = Some(p));
                    garmin().update(|s| {
                        s.phase = Phase::Mfa { method };
                        s.login_error = e.text();
                    });
                }
            }
        },
    );
}

fn sign_out_with(reason: String) {
    next_generation();
    PENDING.with(|p| p.borrow_mut().take());
    TOKENS.with(|t| *t.borrow_mut() = None);
    secrets::set(TOKENS_SECRET, "");
    garmin().set(Garmin {
        login_error: reason,
        ..Garmin::default()
    });
}

/// Forgets the sign-in (the tokens are deleted), or a sign-in waiting for its code.
pub fn sign_out() {
    sign_out_with(String::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(status: u16, body: Value) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: body.to_string().into_bytes(),
        }
    }

    #[test]
    fn sso_answers() {
        let ok = res(
            200,
            json!({ "responseStatus": { "type": "SUCCESSFUL" }, "serviceTicketId": "ST-1" }),
        );
        assert!(matches!(answer(&ok, "x"), Ok(Answer::Ticket(t)) if t == "ST-1"));
        let mfa = res(
            200,
            json!({ "responseStatus": { "type": "MFA_REQUIRED" }, "customerMfaInfo": { "mfaLastMethodUsed": "sms" } }),
        );
        assert!(matches!(answer(&mfa, "x"), Ok(Answer::Mfa(m)) if m == "sms"));
        let bad = res(
            200,
            json!({ "responseStatus": { "type": "INVALID_USERNAME_PASSWORD" } }),
        );
        assert!(matches!(answer(&bad, "x"), Err(Fail::Denied(_))));
        assert!(matches!(answer(&res(429, json!({})), "x"), Err(Fail::Blocked(_))));
        let inner = res(200, json!({ "error": { "status-code": "429" } }));
        assert!(matches!(answer(&inner, "x"), Err(Fail::Blocked(_))));
        let html = Response {
            status: 200,
            headers: Vec::new(),
            body: b"<html>".to_vec(),
        };
        assert!(matches!(answer(&html, "x"), Err(Fail::Other(_))));
    }

    #[test]
    fn day_numbers() {
        let mut day = Day::default();
        parse_summary(
            &json!({
                "totalSteps": 8412, "dailyStepGoal": 10000, "totalDistanceMeters": 6230.5,
                "activeKilocalories": 512.0, "floorsAscended": 9.0,
                "moderateIntensityMinutes": 20, "vigorousIntensityMinutes": 7,
                "restingHeartRate": 52, "averageStressLevel": -1,
                "bodyBatteryMostRecentValue": 72, "bodyBatteryHighestValue": 95, "bodyBatteryLowestValue": 18,
                "sleepingSeconds": 25000
            }),
            &mut day,
        );
        assert_eq!(day.steps, Some(8412.0));
        assert_eq!(day.intensity_min, Some(34.0));
        assert_eq!(day.stress, None);
        assert_eq!((day.battery, day.battery_low), (Some(72.0), Some(18.0)));
        parse_sleep(
            &json!({ "dailySleepDTO": { "sleepTimeSeconds": 27120, "sleepScores": { "overall": { "value": 84 } } } }),
            &mut day,
        );
        assert_eq!((day.sleep_s, day.sleep_score), (Some(27120.0), Some(84.0)));
        parse_readiness(
            &json!([
                { "score": 40, "level": "LOW", "timestampLocal": "2026-11-28T07:00:00.0" },
                { "score": 65, "level": "MODERATE", "timestampLocal": "2026-11-28T12:00:00.0" }
            ]),
            &mut day,
        );
        assert_eq!((day.readiness, day.readiness_level.as_str()), (Some(65.0), "MODERATE"));
        parse_hrv(
            &json!({ "hrvSummary": { "lastNightAvg": 48, "status": "BALANCED" } }),
            &mut day,
        );
        assert_eq!(day.hrv, Some(48.0));
        let a = parse_activity(&json!([{
            "activityName": "Warszawa Bieganie", "activityType": { "typeKey": "running" },
            "startTimeLocal": "2026-11-27 07:12:03", "distance": 5210.3, "duration": 1694.2, "calories": 356
        }]))
        .unwrap();
        assert_eq!((a.kind.as_str(), a.distance_m), ("running", Some(5210.3)));
        assert!(parse_activity(&json!([])).is_none());
    }

    #[test]
    fn tokens_and_forms() {
        // {"client_id":"GARMIN_CONNECT_MOBILE_ANDROID_DI_2025Q2","exp":1795718700}
        let payload =
            crate::util::base64_encode(br#"{"client_id":"GARMIN_CONNECT_MOBILE_ANDROID_DI_2025Q2","exp":1795718700}"#)
                .trim_end_matches('=')
                .replace('+', "-")
                .replace('/', "_");
        let access = format!("eyJhbGciOiJSUzI1NiJ9.{payload}.sig");
        let r = res(200, json!({ "access_token": access, "refresh_token": "r2" }));
        let old = Tokens {
            refresh: "r1".into(),
            display_name: "ana".into(),
            ..Tokens::default()
        };
        let t = tokens_of(&r, "GARMIN_CONNECT_MOBILE_IOS_DI", Some(&old)).unwrap();
        assert_eq!(t.client_id, "GARMIN_CONNECT_MOBILE_ANDROID_DI_2025Q2");
        assert_eq!((t.refresh.as_str(), t.display_name.as_str()), ("r2", "ana"));
        assert!(expires_soon(&t, 1_795_718_700_000.0 - 60_000.0));
        assert!(!expires_soon(&t, 1_795_718_700_000.0 - 3_600_000.0));
        assert_eq!(
            form(&[("grant_type", DI_GRANT_TYPE)]),
            "grant_type=https%3A%2F%2Fconnectapi.garmin.com%2Fdi-oauth2-service%2Foauth%2Fgrant%2Fservice_ticket"
        );
        let saved = serde_json::to_string(&t).unwrap();
        assert_eq!(serde_json::from_str::<Tokens>(&saved).unwrap(), t);
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Only the sign-in page: whether Garmin's front lets WinHTTP through (no credentials sent).
    #[test]
    #[ignore = "network"]
    fn sign_in_page() {
        let s = Session::new(IOS_LOGIN_UA).unwrap();
        let r = s
            .request(
                "GET",
                &signin_url(),
                &[h(
                    "Accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )],
                None,
                TIMEOUT_MS,
            )
            .unwrap();
        eprintln!(
            "sign-in page -> {} {} bytes, cookies: {:?}",
            r.status,
            r.body.len(),
            r.headers
                .iter()
                .filter(|(k, _)| k == "set-cookie")
                .map(|(_, v)| v.split('=').next().unwrap_or(""))
                .collect::<Vec<_>>()
        );
        assert!(r.ok(), "HTTP {}", r.status);
    }
}
