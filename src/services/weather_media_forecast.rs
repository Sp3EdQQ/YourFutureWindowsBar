//! Port of `src/services/weather-media-forecast.ts`: forecast data for the weather-media widgets:
//! the same provider (Open-Meteo) and location (IP lookup via ipwho.is) as `services::weather`,
//! which shares its one request per 15-minute slot. Times are epoch milliseconds.

use serde_json::Value;

use crate::services::clock::local::{from_local, local_time};
use crate::services::weather::acquire_forecast;
use crate::ui::store::Store;
use crate::util::{Unsub, js_round};

#[derive(Clone, Debug, PartialEq)]
pub struct HourForecast {
    pub time: f64,
    pub temperature: f64,
    pub code: i32,
    pub rain_chance: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DayForecast {
    pub date: f64,
    pub code: i32,
    pub max: f64,
    pub min: f64,
    pub rain_chance: f64,
    pub rain_sum: f64,
    pub sunrise: f64,
    pub sunset: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub ready: bool,
    pub city: String,
    pub temperature: f64,
    pub feels_like: f64,
    pub code: i32,
    pub is_day: bool,
    pub humidity: f64,
    /// km/h
    pub wind: f64,
    /// Degrees the wind comes from.
    pub wind_direction: f64,
    /// mm in the current hour.
    pub precipitation: f64,
    pub hours: Vec<HourForecast>,
    pub days: Vec<DayForecast>,
}

impl Default for Forecast {
    fn default() -> Self {
        Forecast {
            ready: false,
            city: String::new(),
            temperature: 0.0,
            feels_like: 0.0,
            code: 0,
            is_day: true,
            humidity: 0.0,
            wind: 0.0,
            wind_direction: 0.0,
            precipitation: 0.0,
            hours: Vec::new(),
            days: Vec::new(),
        }
    }
}

thread_local! {
    pub static FORECAST: Store<Forecast> = Store::default();
}

pub fn forecast() -> Forecast {
    FORECAST.with(|f| f.get().clone())
}

/// Days from the civil date (Howard Hinnant's algorithm), as `Date.UTC`.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "2024-05-01T06:12" (or a bare date) in the location's zone (timezone=auto) → epoch ms.
pub fn local_stamp(value: &str, offset_seconds: f64) -> f64 {
    let (date, time) = value.split_once('T').unwrap_or((value, "00:00"));
    let num = |s: Option<&str>| s.and_then(|p| p.trim().parse::<i64>().ok()).unwrap_or(0);
    let mut d = date.split('-');
    let (y, m, day) = (num(d.next()), num(d.next()), num(d.next()));
    let mut t = time.split(':');
    let (h, min) = (num(t.next()), num(t.next()));
    let days = days_from_civil(y, m, day);
    ((days * 24 + h) * 60 + min) as f64 * 60_000.0 - offset_seconds * 1000.0
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn at(list: &Value, i: usize) -> &Value {
    list.get(i).unwrap_or(&Value::Null)
}

/// Fills the forecast from the shared Open-Meteo answer (`services::weather`), every 15-minute slot.
fn apply(data: &Value, city: &str) {
    let off = num(&data["utc_offset_seconds"]);
    let c = &data["current"];
    let hourly = &data["hourly"];
    let daily = &data["daily"];
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| a.iter().map(|s| s.as_str().unwrap_or("").to_string()).collect())
            .unwrap_or_default()
    };
    let hours = strings(&hourly["time"])
        .iter()
        .enumerate()
        .map(|(i, t)| HourForecast {
            time: local_stamp(t, off),
            temperature: js_round(num(at(&hourly["temperature_2m"], i))),
            code: num(at(&hourly["weather_code"], i)) as i32,
            rain_chance: num(at(&hourly["precipitation_probability"], i)),
        })
        .collect();
    let days = strings(&daily["time"])
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let stamp = |key: &str| local_stamp(at(&daily[key], i).as_str().unwrap_or(t.as_str()), off);
            DayForecast {
                date: local_stamp(t, off),
                code: num(at(&daily["weather_code"], i)) as i32,
                max: js_round(num(at(&daily["temperature_2m_max"], i))),
                min: js_round(num(at(&daily["temperature_2m_min"], i))),
                rain_chance: num(at(&daily["precipitation_probability_max"], i)),
                rain_sum: num(at(&daily["precipitation_sum"], i)),
                sunrise: stamp("sunrise"),
                sunset: stamp("sunset"),
            }
        })
        .collect();
    let next = Forecast {
        ready: true,
        city: city.to_string(),
        temperature: js_round(num(&c["temperature_2m"])),
        feels_like: js_round(num(&c["apparent_temperature"])),
        code: num(&c["weather_code"]) as i32,
        is_day: num(&c["is_day"]) == 1.0,
        humidity: js_round(num(&c["relative_humidity_2m"])),
        wind: js_round(num(&c["wind_speed_10m"])),
        wind_direction: num(&c["wind_direction_10m"]),
        precipitation: num(&c["precipitation"]),
        hours,
        days,
    };
    FORECAST.with(|f| f.update_if_changed(|f| *f = next));
}

/// The forecast while held; returns the release function.
pub fn forecast_poller() -> Unsub {
    acquire_forecast(apply)
}

/// Hours from the current one on.
pub fn upcoming_hours(count: usize, now: f64) -> Vec<HourForecast> {
    let start = now - 60.0 * 60_000.0;
    FORECAST.with(|f| {
        f.get()
            .hours
            .iter()
            .filter(|h| h.time > start)
            .take(count)
            .cloned()
            .collect()
    })
}

/// Today (index 0) and the days after it.
pub fn upcoming_days(count: usize, now: f64) -> Vec<DayForecast> {
    let mut t = local_time(now);
    (t.wHour, t.wMinute, t.wSecond, t.wMilliseconds) = (0, 0, 0, 0);
    let today = from_local(&t);
    FORECAST.with(|f| {
        f.get()
            .days
            .iter()
            .filter(|d| d.date + 24.0 * 3_600_000.0 > today + 3_600_000.0)
            .take(count)
            .cloned()
            .collect()
    })
}

/// Wind direction (degrees it comes from) → compass point, as Polish weather services abbreviate
/// them (N, NE, E…).
pub fn compass(deg: f64) -> &'static str {
    const POINTS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    POINTS[(js_round(deg.rem_euclid(360.0) / 45.0) as usize) % 8]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stamps_and_compass() {
        assert_eq!(local_stamp("1970-01-01T00:01", 0.0), 60_000.0);
        assert_eq!(local_stamp("1970-01-02", 3600.0), 86_400_000.0 - 3_600_000.0);
        assert_eq!(compass(0.0), "N");
        assert_eq!(compass(350.0), "N");
        assert_eq!(compass(-45.0), "NW");
        assert_eq!(compass(135.0), "SE");
        assert_eq!(compass(247.0), "SW");
        assert_eq!(compass(250.0), "W");
    }

    #[test]
    fn applies_an_answer() {
        let data = json!({
            "utc_offset_seconds": 3600,
            "current": { "temperature_2m": 4.6, "apparent_temperature": 1.2, "weather_code": 3, "is_day": 0,
                "relative_humidity_2m": 81, "wind_speed_10m": 12.4, "wind_direction_10m": 250, "precipitation": 0.1 },
            "hourly": { "time": ["2026-11-26T18:00", "2026-11-26T19:00"], "temperature_2m": [4.5, null],
                "weather_code": [3, 61], "precipitation_probability": [10, null] },
            "daily": { "time": ["2026-11-26"], "weather_code": [61], "temperature_2m_max": [6.5],
                "temperature_2m_min": [1.4], "precipitation_probability_max": [null], "precipitation_sum": [2.3],
                "sunrise": ["2026-11-26T07:21"], "sunset": [null] }
        });
        apply(&data, "Warszawa");
        let f = forecast();
        assert!(f.ready && !f.is_day);
        assert_eq!((f.temperature, f.feels_like, f.wind), (5.0, 1.0, 12.0));
        assert_eq!(f.hours.len(), 2);
        assert_eq!(f.hours[1].temperature, 0.0);
        assert_eq!(f.hours[1].rain_chance, 0.0);
        let day = &f.days[0];
        assert_eq!((day.max, day.min, day.rain_chance), (7.0, 1.0, 0.0));
        assert_eq!(day.sunset, day.date);
        assert_eq!(day.sunrise - day.date, (7.0 * 60.0 + 21.0) * 60_000.0);
    }
}
