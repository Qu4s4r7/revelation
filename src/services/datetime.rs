use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, SystemTime};

use chrono::{Datelike, Local, NaiveDate};
use serde::Deserialize;

use crate::config;

// ---------- Configuración JSON ----------

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherCfg {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_lat")]
    pub latitude: f64,
    #[serde(default = "default_lon")]
    pub longitude: f64,
    #[serde(default = "default_city")]
    pub city: String,
    #[serde(default = "default_unit")]
    pub unit: String,
    #[serde(default = "default_weather_interval")]
    pub update_interval_minutes: u64,
}

fn default_true() -> bool {
    true
}
fn default_lat() -> f64 {
    4.4447
}
fn default_lon() -> f64 {
    -75.2424
}
fn default_city() -> String {
    "Ibagué".into()
}
fn default_unit() -> String {
    "celsius".into()
}
fn default_weather_interval() -> u64 {
    15
}

impl Default for WeatherCfg {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            latitude: default_lat(),
            longitude: default_lon(),
            city: default_city(),
            unit: default_unit(),
            update_interval_minutes: default_weather_interval(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeCfg {
    /// "both" | "time" | "date" | "short_date" | "custom"
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_time_fmt")]
    pub format: String,
    #[serde(default = "default_hour_fmt")]
    pub hour_format: String,
    #[serde(default = "default_minutes_fmt")]
    pub minutes_format: String,
    #[serde(default = "default_meridiem_fmt")]
    pub meridiem_format: String,
    #[serde(default = "default_date_fmt")]
    pub date_format: String,
    #[serde(default = "default_short_date_fmt")]
    pub short_date_format: String,
    #[serde(default = "default_calendar_title_fmt")]
    pub calendar_title_format: String,
    #[serde(default = "default_custom_fmt")]
    pub custom_format: String,
    #[serde(default = "default_uptime_interval")]
    pub uptime_interval_secs: u64,
    #[serde(default)]
    pub weather: WeatherCfg,
}

fn default_mode() -> String {
    "both".into()
}
fn default_time_fmt() -> String {
    "%I:%M %p".into()
}
fn default_hour_fmt() -> String {
    "%I".into()
}
fn default_minutes_fmt() -> String {
    "%M".into()
}
fn default_meridiem_fmt() -> String {
    "%p".into()
}
fn default_date_fmt() -> String {
    "%a %b %d".into()
}
fn default_short_date_fmt() -> String {
    "%d/%m".into()
}
fn default_calendar_title_fmt() -> String {
    "%B %Y".into()
}
fn default_custom_fmt() -> String {
    "%I:%M %p · %d/%m/%Y".into()
}
fn default_uptime_interval() -> u64 {
    3
}

impl Default for TimeCfg {
    fn default() -> Self {
        Self {
            mode: default_mode(),
            format: default_time_fmt(),
            hour_format: default_hour_fmt(),
            minutes_format: default_minutes_fmt(),
            meridiem_format: default_meridiem_fmt(),
            date_format: default_date_fmt(),
            short_date_format: default_short_date_fmt(),
            calendar_title_format: default_calendar_title_fmt(),
            custom_format: default_custom_fmt(),
            uptime_interval_secs: default_uptime_interval(),
            weather: WeatherCfg::default(),
        }
    }
}

#[derive(Default, Deserialize)]
struct RootConfig {
    #[serde(default)]
    time: TimeCfg,
}

fn config_file_path() -> PathBuf {
    config::dir().join("config.json")
}

fn load_time_cfg() -> TimeCfg {
    let path = config_file_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return TimeCfg::default();
    };
    serde_json::from_str::<RootConfig>(&raw)
        .map(|r| r.time)
        .unwrap_or_default()
}

// ---------- Calendario y Clima ----------

#[derive(Clone, Debug, Default)]
pub struct CalendarDay {
    pub day: u32,
    pub month: u32,
    pub year: i32,
    pub in_current_month: bool,
    pub is_today: bool,
}

#[derive(Clone, Debug, Default)]
pub struct WeatherSnapshot {
    pub available: bool,
    pub city: String,
    pub temperature: f64,
    pub apparent_temperature: f64,
    pub weather_code: i32,
    pub condition: String,
    pub icon: String,
    pub is_day: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TimeSnapshot {
    pub mode: String,
    pub display: String,

    pub time: String,
    pub hour: String,
    pub minutes: String,
    pub meridiem: String,

    pub date: String,
    pub short_date: String,
    pub calendar_title: String,

    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub weekday: u32, // 1 = Lun .. 7 = Dom
    pub days_in_month: u32,
    pub calendar_days: Vec<CalendarDay>, // 42 celdas (6 semanas x 7 días)

    pub uptime: String,
    pub uptime_seconds: u64,

    pub weather: WeatherSnapshot,
}

#[derive(Clone)]
pub struct TimeService {
    snapshot: Arc<RwLock<TimeSnapshot>>,
}

impl TimeService {
    /// Crea el servicio e inicia los hilos de tiempo/calendario/uptime y clima.
    pub fn start() -> Self {
        let initial_cfg = load_time_cfg();
        let initial_weather = WeatherSnapshot {
            city: initial_cfg.weather.city.clone(),
            ..Default::default()
        };
        let initial_snap = build_time_snapshot(&initial_cfg, initial_weather, read_uptime());

        let snapshot = Arc::new(RwLock::new(initial_snap));

        {
            let snap = snapshot.clone();
            thread::spawn(move || {
                run_time_loop(snap);
            });
        }

        {
            let snap = snapshot.clone();
            thread::spawn(move || {
                run_weather_loop(snap);
            });
        }

        Self { snapshot }
    }

    /// Devuelve una copia del estado actual.
    pub fn snapshot(&self) -> TimeSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fuerza una actualización inmediata de hora, fecha, calendario, uptime y clima.
    pub fn refresh(&self) -> Result<(), String> {
        let cfg = load_time_cfg();
        let current_weather = self
            .snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .weather
            .clone();

        let fetched_weather = if cfg.weather.enabled {
            fetch_weather(&cfg.weather).unwrap_or(current_weather)
        } else {
            WeatherSnapshot {
                city: cfg.weather.city.clone(),
                ..Default::default()
            }
        };

        let next = build_time_snapshot(&cfg, fetched_weather, read_uptime());
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }
}

fn run_time_loop(snapshot: Arc<RwLock<TimeSnapshot>>) {
    let mut last_mtime: Option<SystemTime> = fs::metadata(config_file_path())
        .and_then(|m| m.modified())
        .ok();
    let mut cfg = load_time_cfg();

    loop {
        let current_mtime = fs::metadata(config_file_path())
            .and_then(|m| m.modified())
            .ok();

        if current_mtime != last_mtime {
            last_mtime = current_mtime;
            cfg = load_time_cfg();
        }

        let uptime = read_uptime();

        {
            let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
            let weather = guard.weather.clone();
            *guard = build_time_snapshot(&cfg, weather, uptime);
        }

        let sleep_secs = cfg.uptime_interval_secs.max(1);
        thread::sleep(Duration::from_secs(sleep_secs));
    }
}

fn run_weather_loop(snapshot: Arc<RwLock<TimeSnapshot>>) {
    loop {
        let cfg = load_time_cfg();

        if cfg.weather.enabled {
            if let Ok(w) = fetch_weather(&cfg.weather) {
                let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
                guard.weather = w;
            }
        } else {
            let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
            guard.weather = WeatherSnapshot {
                city: cfg.weather.city,
                ..Default::default()
            };
        }

        let interval_mins = cfg.weather.update_interval_minutes.max(1);
        thread::sleep(Duration::from_secs(interval_mins * 60));
    }
}

fn build_time_snapshot(
    cfg: &TimeCfg,
    weather: WeatherSnapshot,
    (uptime_seconds, uptime): (u64, String),
) -> TimeSnapshot {
    let now = Local::now();

    let time = now.format(&cfg.format).to_string();
    let hour = now.format(&cfg.hour_format).to_string();
    let minutes = now.format(&cfg.minutes_format).to_string();
    let meridiem = now.format(&cfg.meridiem_format).to_string();

    let date = now.format(&cfg.date_format).to_string();
    let short_date = now.format(&cfg.short_date_format).to_string();
    let calendar_title = now.format(&cfg.calendar_title_format).to_string();

    let display = match cfg.mode.as_str() {
        "time" => time.clone(),
        "date" => date.clone(),
        "short_date" | "shortDate" => short_date.clone(),
        "custom" => now.format(&cfg.custom_format).to_string(),
        _ => format!("{time} · {date}"),
    };

    let today = now.date_naive();
    let year = today.year();
    let month = today.month();
    let day = today.day();
    let weekday = today.weekday().number_from_monday();

    let first_of_month = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(today);
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_of_next = NaiveDate::from_ymd_opt(next_y, next_m, 1).unwrap_or(today);
    let days_in_month = (first_of_next - first_of_month).num_days().max(28) as u32;

    let lead_days = first_of_month.weekday().num_days_from_monday() as i64;
    let grid_start = first_of_month - chrono::Duration::days(lead_days);

    let mut calendar_days = Vec::with_capacity(42);
    for i in 0..42 {
        let d = grid_start + chrono::Duration::days(i);
        calendar_days.push(CalendarDay {
            day: d.day(),
            month: d.month(),
            year: d.year(),
            in_current_month: d.month() == month && d.year() == year,
            is_today: d == today,
        });
    }

    TimeSnapshot {
        mode: cfg.mode.clone(),
        display,
        time,
        hour,
        minutes,
        meridiem,
        date,
        short_date,
        calendar_title,
        year,
        month,
        day,
        weekday,
        days_in_month,
        calendar_days,
        uptime,
        uptime_seconds,
        weather,
    }
}

fn read_uptime() -> (u64, String) {
    let Ok(content) = fs::read_to_string("/proc/uptime") else {
        return (0, "0m".into());
    };

    let secs = content
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0) as u64;

    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;

    let mut parts = Vec::new();
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 || parts.is_empty() {
        parts.push(format!("{minutes}m"));
    }

    (secs, parts.join(", "))
}

fn wmo_info(code: i32, is_day: bool) -> (&'static str, &'static str) {
    match code {
        0 => {
            if is_day {
                ("Despejado", "weather-clear")
            } else {
                ("Despejado", "weather-clear-night")
            }
        }
        1 | 2 => {
            if is_day {
                ("Parcialmente nublado", "weather-few-clouds")
            } else {
                ("Parcialmente nublado", "weather-few-clouds-night")
            }
        }
        3 => ("Nublado", "weather-overcast"),
        45 | 48 => ("Niebla", "weather-fog"),
        51..=57 => ("Llovizna", "weather-showers-scattered"),
        61..=67 => ("Lluvia", "weather-showers"),
        71..=77 => ("Nieve", "weather-snow"),
        80..=82 => ("Chubascos", "weather-showers"),
        85..=86 => ("Chubascos de nieve", "weather-snow"),
        95..=99 => ("Tormenta", "weather-storm"),
        _ => ("Clima", "weather-none-available"),
    }
}

#[cfg(feature = "weather")]
fn fetch_weather(cfg: &WeatherCfg) -> Result<WeatherSnapshot, String> {
    let temp_unit = if cfg.unit.eq_ignore_ascii_case("fahrenheit") {
        "fahrenheit"
    } else {
        "celsius"
    };

    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}¤t=temperature_2m,apparent_temperature,weather_code,is_day&temperature_unit={}",
        cfg.latitude, cfg.longitude, temp_unit
    );

    let body: serde_json::Value = ureq::get(&url)
        .call()
        .map_err(|e| format!("HTTP clima: {e}"))?
        .into_json()
        .map_err(|e| format!("JSON clima: {e}"))?;

    let current = &body["current"];
    let temp = current["temperature_2m"].as_f64().ok_or("sin temperatura")?;
    let apparent = current["apparent_temperature"].as_f64().unwrap_or(temp);
    let code = current["weather_code"].as_i64().unwrap_or(0) as i32;
    let is_day = current["is_day"].as_i64().unwrap_or(1) != 0;

    let (condition, icon) = wmo_info(code, is_day);

    Ok(WeatherSnapshot {
        available: true,
        city: cfg.city.clone(),
        temperature: temp,
        apparent_temperature: apparent,
        weather_code: code,
        condition: condition.into(),
        icon: icon.into(),
        is_day,
    })
}

#[cfg(not(feature = "weather"))]
fn fetch_weather(cfg: &WeatherCfg) -> Result<WeatherSnapshot, String> {
    Ok(WeatherSnapshot {
        available: false,
        city: cfg.city.clone(),
        ..Default::default()
    })
}