use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

// --------------------------------------------------
// DATA MODELS
// --------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VolumeSnapshot {
    pub available: bool,
    pub percentage: u8,
    pub muted: bool,
    pub device_name: String,
    pub last_error: String,
}

pub type VolumeChangeCallback = Box<dyn Fn() + Send + Sync>;

// --------------------------------------------------
// SERVICE
// --------------------------------------------------

#[derive(Clone)]
pub struct VolumeService {
    snapshot: Arc<RwLock<VolumeSnapshot>>,
    on_change: Arc<Mutex<Option<VolumeChangeCallback>>>,
}

impl VolumeService {
    pub fn start() -> Self {
        let initial = read_snapshot().unwrap_or_else(|err| VolumeSnapshot {
            available: false,
            last_error: err,
            ..Default::default()
        });

        let snapshot = Arc::new(RwLock::new(initial));
        let on_change: Arc<Mutex<Option<VolumeChangeCallback>>> = Arc::new(Mutex::new(None));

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

    fn notify_change(on_change: &Arc<Mutex<Option<VolumeChangeCallback>>>) {
        if let Ok(guard) = on_change.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
            }
        }
    }

    pub fn snapshot(&self) -> VolumeSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn apply_refresh(
        snapshot: &Arc<RwLock<VolumeSnapshot>>,
        on_change: &Arc<Mutex<Option<VolumeChangeCallback>>>,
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
            let err = set_volume_pct(pct).err();
            Self::apply_refresh(&snapshot, &on_change, err);
        });

        Ok(())
    }

    pub fn set_muted(&self, muted: bool) -> Result<(), String> {
        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = set_mute_state(muted).err();
            Self::apply_refresh(&snapshot, &on_change, err);
        });

        Ok(())
    }

    pub fn toggle_mute(&self) -> Result<(), String> {
        let current = self.snapshot().muted;
        self.set_muted(!current)
    }
}

// --------------------------------------------------
// BACKGROUND LISTENER
// --------------------------------------------------

fn listen(
    snapshot: Arc<RwLock<VolumeSnapshot>>,
    on_change: Arc<Mutex<Option<VolumeChangeCallback>>>,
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
                VolumeService::notify_change(&on_change);
            }
        }

        thread::sleep(Duration::from_millis(500));
    }
}

// --------------------------------------------------
// WIREPLUMBER / WPCTL HELPERS
// --------------------------------------------------

fn read_snapshot() -> Result<VolumeSnapshot, String> {
    let vol_out = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .map_err(|e| format!("wpctl no disponible: {e}"))?;

    if !vol_out.status.success() {
        return Err("No se pudo leer @DEFAULT_AUDIO_SINK@".to_string());
    }

    let raw = String::from_utf8_lossy(&vol_out.stdout).trim().to_string();
    // Formato típico de wpctl: "Volume: 0.42" o "Volume: 0.42 [MUTED]"
    let muted = raw.contains("[MUTED]");
    let number_part = raw
        .trim_start_matches("Volume:")
        .replace("[MUTED]", "")
        .trim()
        .to_string();

    let vol_float: f64 = number_part.parse().unwrap_or(0.0);
    let percentage = (vol_float * 100.0).round().clamp(0.0, 100.0) as u8;

    let device_name = read_default_sink_name().unwrap_or_else(|| "Default Sink".to_string());

    Ok(VolumeSnapshot {
        available: true,
        percentage,
        muted,
        device_name,
        last_error: String::new(),
    })
}

fn read_default_sink_name() -> Option<String> {
    let out = Command::new("wpctl")
        .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("node.description = ") {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

fn set_volume_pct(pct: u8) -> Result<(), String> {
    let val = format!("{:.2}", (pct as f64) / 100.0);
    let status = Command::new("wpctl")
        .args(["set-volume", "--limit", "1.0", "@DEFAULT_AUDIO_SINK@", &val])
        .status()
        .map_err(|e| format!("No se pudo ajustar el volumen con wpctl: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("wpctl set-volume devolvió código {:?}", status.code()))
    }
}

fn set_mute_state(muted: bool) -> Result<(), String> {
    let flag = if muted { "1" } else { "0" };
    let status = Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", flag])
        .status()
        .map_err(|e| format!("No se pudo cambiar mute con wpctl: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("wpctl set-mute devolvió código {:?}", status.code()))
    }
}