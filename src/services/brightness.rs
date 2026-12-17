use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

// --------------------------------------------------
// DATA MODELS
// --------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrightnessSnapshot {
    pub available: bool,
    pub percentage: u8,
    pub current: u64,
    pub max: u64,
    pub device: String,
    pub last_error: String,
}

pub type BrightnessChangeCallback = Box<dyn Fn() + Send + Sync>;

// --------------------------------------------------
// SERVICE
// --------------------------------------------------

#[derive(Clone)]
pub struct BrightnessService {
    snapshot: Arc<RwLock<BrightnessSnapshot>>,
    on_change: Arc<Mutex<Option<BrightnessChangeCallback>>>,
}

impl BrightnessService {
    pub fn start() -> Self {
        let initial = read_snapshot().unwrap_or_else(|err| BrightnessSnapshot {
            available: false,
            last_error: err,
            ..Default::default()
        });

        let snapshot = Arc::new(RwLock::new(initial));
        let on_change: Arc<Mutex<Option<BrightnessChangeCallback>>> = Arc::new(Mutex::new(None));

        let worker_snapshot = snapshot.clone();
        let worker_on_change = on_change.clone();

        thread::spawn(move || {
            listen(worker_snapshot, worker_on_change);
        });

        Self {
            snapshot,
            on_change,
        }
    }

    pub fn set_on_change<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.on_change.lock() {
            *guard = Some(Box::new(callback));
        }
    }

    fn notify_change(on_change: &Arc<Mutex<Option<BrightnessChangeCallback>>>) {
        if let Ok(guard) = on_change.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
            }
        }
    }

    pub fn snapshot(&self) -> BrightnessSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn apply_refresh(
        snapshot: &Arc<RwLock<BrightnessSnapshot>>,
        on_change: &Arc<Mutex<Option<BrightnessChangeCallback>>>,
        action_err: Option<String>,
    ) {
        let latest = read_snapshot();
        {
            let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
            match latest {
                Ok(mut data) => {
                    data.last_error = action_err.unwrap_or_default();
                    *guard = data;
                }
                Err(read_err) => {
                    guard.available = false;
                    guard.last_error = action_err.unwrap_or(read_err);
                }
            }
        }
        Self::notify_change(on_change);
    }

    pub fn refresh(&self) -> Result<(), String> {
        Self::apply_refresh(&self.snapshot, &self.on_change, None);
        Ok(())
    }

    pub fn set_percentage(&self, percentage: f64) -> Result<(), String> {
        let pct = percentage.clamp(0.0, 100.0).round() as u8;
        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = set_brightness_pct(pct).err();
            Self::apply_refresh(&snapshot, &on_change, err);
        });

        Ok(())
    }

    pub fn step(&self, delta_pct: i32) -> Result<(), String> {
        let current = self.snapshot().percentage as i32;
        let next = (current + delta_pct).clamp(0, 100) as f64;
        self.set_percentage(next)
    }
}

// --------------------------------------------------
// BACKGROUND LISTENER
// --------------------------------------------------

fn listen(
    snapshot: Arc<RwLock<BrightnessSnapshot>>,
    on_change: Arc<Mutex<Option<BrightnessChangeCallback>>>,
) {
    loop {
        if let Ok(data) = read_snapshot() {
            let changed = {
                let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
                let mut next = data;
                if next.last_error.is_empty() {
                    next.last_error = guard.last_error.clone();
                }
                let diff = *guard != next;
                *guard = next;
                diff
            };

            if changed {
                BrightnessService::notify_change(&on_change);
            }
        }

        thread::sleep(Duration::from_millis(500));
    }
}

// --------------------------------------------------
// BACKEND HELPERS (/sys/class/backlight + brightnessctl)
// --------------------------------------------------

fn find_backlight_dir() -> Option<PathBuf> {
    let base = PathBuf::from("/sys/class/backlight");
    let entries = fs::read_dir(base).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.join("brightness").exists() && p.join("max_brightness").exists())
        .collect();

    dirs.sort();
    dirs.into_iter().next()
}

fn read_snapshot() -> Result<BrightnessSnapshot, String> {
    if let Some(dir) = find_backlight_dir() {
        let device = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("backlight")
            .to_string();

        let current: u64 = fs::read_to_string(dir.join("brightness"))
            .map_err(|e| format!("No se pudo leer brightness: {e}"))?
            .trim()
            .parse()
            .map_err(|e| format!("Valor brightness inválido: {e}"))?;

        let max: u64 = fs::read_to_string(dir.join("max_brightness"))
            .map_err(|e| format!("No se pudo leer max_brightness: {e}"))?
            .trim()
            .parse()
            .map_err(|e| format!("Valor max_brightness inválido: {e}"))?;

        let percentage = if max == 0 {
            0
        } else {
            (((current as f64 / max as f64) * 100.0).round().clamp(0.0, 100.0)) as u8
        };

        return Ok(BrightnessSnapshot {
            available: true,
            percentage,
            current,
            max,
            device,
            last_error: String::new(),
        });
    }

    // Fallback vía brightnessctl si el dispositivo está en otro subsistema (ej. ddcutil / leds)
    let cur_out = Command::new("brightnessctl")
        .arg("g")
        .output()
        .map_err(|e| format!("brightnessctl no disponible: {e}"))?;

    if !cur_out.status.success() {
        return Err("No se encontró dispositivo de brillo".to_string());
    }

    let max_out = Command::new("brightnessctl")
        .arg("m")
        .output()
        .map_err(|e| format!("brightnessctl max: {e}"))?;

    let current: u64 = String::from_utf8_lossy(&cur_out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    let max: u64 = String::from_utf8_lossy(&max_out.stdout)
        .trim()
        .parse()
        .unwrap_or(100);

    let percentage = if max == 0 {
        0
    } else {
        (((current as f64 / max as f64) * 100.0).round().clamp(0.0, 100.0)) as u8
    };

    Ok(BrightnessSnapshot {
        available: true,
        percentage,
        current,
        max,
        device: "brightnessctl".to_string(),
        last_error: String::new(),
    })
}

fn set_brightness_pct(pct: u8) -> Result<(), String> {
    let arg = format!("{pct}%");
    let status = Command::new("brightnessctl")
        .args(["set", &arg])
        .status()
        .map_err(|e| format!("No se pudo ejecutar brightnessctl: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("brightnessctl devolvió código {:?}", status.code()))
    }
}