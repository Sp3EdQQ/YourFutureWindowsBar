//! Port of `src/services/weather.ts`: the current weather (Open-Meteo) where the user is (from the IP).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::Value;

use crate::net::remote::{Done, SharedRefresh, remote_json, shared_refresh};
use crate::rt;
use crate::services::clock::now_ms;
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Weather {
    pub ready: bool,
    pub temperature: i32,
    pub code: i32,
    pub city: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Coords {
    pub lat: f64,
    pub lon: f64,
    pub city: String,
}

type CoordsWaiter = Box<dyn FnOnce(Result<Coords, String>)>;
type ForecastListener = Rc<dyn Fn(&Value, &str)>;

thread_local! {
    pub static WEATHER: Store<Weather> = Store::default();
    static COORDS: RefCell<Option<Coords>> = const { RefCell::new(None) };
    static LOCATING: RefCell<Option<Vec<CoordsWaiter>>> = const { RefCell::new(None) };
    /// When Open-Meteo's current values change next (the end of their 15-minute slot), epoch ms.
    static NEXT_SLOT: Cell<f64> = const { Cell::new(0.0) };
    static FORECAST: RefCell<Vec<(u64, ForecastListener)>> = const { RefCell::new(Vec::new()) };
    static FORECAST_NEXT: Cell<u64> = const { Cell::new(1) };
    static FORECAST_SERVED: Cell<bool> = const { Cell::new(false) };
    static METEO: RefCell<Option<SharedRefresh>> = const { RefCell::new(None) };
}

pub fn weather() -> Weather {
    WEATHER.with(|w| w.get().clone())
}

/// GET + JSON with one retry after 2 s: transient network drops shouldn't surface.
fn get_json(url: String, attempt: u32, done: impl FnOnce(Result<Value, String>) + 'static) {
    let u = url.clone();
    remote_json(&url, &[], "HTTP", move |r| match r {
        Ok((v, _)) => done(Ok(v)),
        Err(e) if attempt >= 1 => done(Err(e.message)),
        Err(_) => {
            rt::set_timeout(2_000, move || get_json(u, attempt + 1, done));
        }
    });
}

/// Where the user is, from the IP: looked up once and shared by the weather and forecast widgets
/// (the lookup is shared while in flight too); a failed one is tried again next time.
pub fn locate(done: impl FnOnce(Result<Coords, String>) + 'static) {
    if let Some(c) = COORDS.with(|c| c.borrow().clone()) {
        return done(Ok(c));
    }
    let first = LOCATING.with(|l| {
        let mut l = l.borrow_mut();
        match l.as_mut() {
            Some(waiters) => {
                waiters.push(Box::new(done));
                false
            }
            None => {
                *l = Some(vec![Box::new(done)]);
                true
            }
        }
    });
    if !first {
        return;
    }
    get_json("https://ipwho.is/".into(), 0, |r| {
        let coords = r.and_then(|data| {
            if data.get("success") != Some(&Value::Bool(true)) {
                return Err("ip lookup failed".to_string());
            }
            Ok(Coords {
                lat: data.get("latitude").and_then(Value::as_f64).unwrap_or(0.0),
                lon: data.get("longitude").and_then(Value::as_f64).unwrap_or(0.0),
                city: data.get("city").and_then(Value::as_str).unwrap_or("").to_string(),
            })
        });
        if let Ok(c) = &coords {
            COORDS.with(|s| *s.borrow_mut() = Some(c.clone()));
        }
        let waiters = LOCATING.with(|l| l.borrow_mut().take()).unwrap_or_default();
        for w in waiters {
            w(coords.clone());
        }
    });
}

const FORECAST_FIELDS: &str = "&timezone=auto&forecast_days=5\
&current=temperature_2m,apparent_temperature,weather_code,is_day,relative_humidity_2m,wind_speed_10m,wind_direction_10m,precipitation\
&hourly=temperature_2m,weather_code,precipitation_probability\
&daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,precipitation_sum,sunrise,sunset";

const PERIOD: u64 = 15 * 60_000;

/// One Open-Meteo request per slot serves every weather widget: the forecast's URL carries the
/// current values too. The next request is timed to the end of the 15-minute slot the answer
/// belongs to (current.time + current.interval), when the model's current values change.
fn refresh_meteo(done: Done) {
    locate(move |c| {
        let c = match c {
            Ok(c) => c,
            Err(e) => return done(Err(e)),
        };
        let full = FORECAST.with(|f| !f.borrow().is_empty());
        let url = format!(
            "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}{}",
            c.lat,
            c.lon,
            if full {
                FORECAST_FIELDS
            } else {
                "&timezone=auto&current=temperature_2m,weather_code"
            }
        );
        get_json(url, 0, move |r| {
            let data = match r {
                Ok(d) => d,
                Err(e) => return done(Err(e)),
            };
            let current = &data["current"];
            WEATHER.with(|w| {
                w.update(|w| {
                    w.temperature = js_round(current["temperature_2m"].as_f64().unwrap_or(0.0)) as i32;
                    w.code = current["weather_code"].as_i64().unwrap_or(0) as i32;
                    w.city.clone_from(&c.city);
                    w.ready = true;
                })
            });
            if full {
                FORECAST_SERVED.with(|s| s.set(true));
                let listeners: Vec<ForecastListener> =
                    FORECAST.with(|f| f.borrow().iter().map(|(_, l)| l.clone()).collect());
                for l in listeners {
                    rt::guard("weather", || l(&data, &c.city));
                }
            }
            // "2026-11-26T18:45" in the place's zone, utc_offset_seconds from UTC.
            let start = current["time"]
                .as_str()
                .and_then(parse_local_minute)
                .map(|t| t - data["utc_offset_seconds"].as_f64().unwrap_or(0.0) * 1000.0);
            let interval = current["interval"].as_f64().unwrap_or(0.0);
            NEXT_SLOT.with(|n| {
                n.set(match start {
                    Some(s) if interval > 0.0 => s + interval * 1000.0 + 60_000.0,
                    _ => 0.0,
                })
            });
            // A forecast widget arrived while the plain request was in flight: its data is needed now.
            if !full && FORECAST.with(|f| !f.borrow().is_empty()) {
                return refresh_meteo(done);
            }
            done(Ok(()));
        });
    });
}

/// "YYYY-MM-DDTHH:MM" as epoch ms, read as UTC (`Date.parse(time + ":00Z")`).
fn parse_local_minute(s: &str) -> Option<f64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut t = time.split(':').map(|p| p.parse::<i64>());
    let (h, min) = (t.next()?.ok()?, t.next()?.ok()?);
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + min) as f64 * 60_000.0)
}

fn meteo() -> SharedRefresh {
    METEO.with(|m| {
        m.borrow_mut()
            .get_or_insert_with(|| {
                shared_refresh(
                    Rc::new(refresh_meteo),
                    Rc::new(|| {
                        let next = NEXT_SLOT.with(Cell::get);
                        if next > 0.0 {
                            (next - now_ms()).clamp(5.0 * 60_000.0, 30.0 * 60_000.0) as u64
                        } else {
                            PERIOD
                        }
                    }),
                    "[weather]",
                )
            })
            .clone()
    })
}

/// The current weather while held; returns the release function.
pub fn weather_poller() -> Unsub {
    meteo().acquire()
}

/// Used by the forecast widgets: the shared request then carries the hourly and daily forecast.
pub fn acquire_forecast(listener: impl Fn(&Value, &str) + 'static) -> Unsub {
    let id = FORECAST_NEXT.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    FORECAST.with(|f| f.borrow_mut().push((id, Rc::new(listener))));
    let release = meteo().acquire();
    // Already running for a plain widget: fetch the forecast at once instead of at the next slot.
    if !FORECAST_SERVED.with(Cell::get) && FORECAST.with(|f| f.borrow().len()) == 1 {
        meteo().now();
    }
    Box::new(move || {
        FORECAST.with(|f| f.borrow_mut().retain(|(i, _)| *i != id));
        if FORECAST.with(|f| f.borrow().is_empty()) {
            FORECAST_SERVED.with(|s| s.set(false));
        }
        release();
    })
}

/// WMO weather code → short Portuguese label.
pub fn weather_label(code: i32) -> &'static str {
    match code {
        0 => "Bezchmurnie",
        1..=2 => "Częściowe zachmurzenie",
        3 => "Pochmurno",
        4..=48 => "Mgła",
        49..=67 => "Deszcz",
        68..=77 => "Śnieg",
        78..=82 => "Przelotne opady",
        _ => "Burza",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_slot_times() {
        assert_eq!(weather_label(0), "Bezchmurnie");
        assert_eq!(weather_label(61), "Deszcz");
        assert_eq!(weather_label(95), "Burza");
        assert_eq!(parse_local_minute("1970-01-01T00:01"), Some(60_000.0));
        assert_eq!(parse_local_minute("2026-11-26T18:45"), Some(1_795_718_700_000.0));
    }
}
