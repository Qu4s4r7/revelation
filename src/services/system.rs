use std::fs;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct SystemSnapshot {
    pub model: String,
    pub serial: String,
    pub os_name: String,
    pub kernel: String,
    pub desktop: String,
    pub cpu_model: String,
    pub gpu_model: String,
    pub memory_total_gb: u64,
    pub memory_used_gb: f64,
    pub uptime_seconds: u64,
}

#[derive(Clone)]
pub struct SystemService {
    snapshot: Arc<RwLock<SystemSnapshot>>,
}

impl SystemService {
    pub fn start() -> Self {
        let initial = read_snapshot();
        let snapshot = Arc::new(RwLock::new(initial));

        let worker_snapshot = snapshot.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(5));
                let next = read_snapshot();
                *worker_snapshot.write().unwrap_or_else(|e| e.into_inner()) = next;
            }
        });

        Self { snapshot }
    }

    pub fn snapshot(&self) -> SystemSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn refresh(&self) {
        let next = read_snapshot();
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

fn read_trimmed(path: &str) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn read_snapshot() -> SystemSnapshot {
    let model = read_trimmed("/sys/devices/virtual/dmi/id/product_name")
        .unwrap_or_else(|| "IdeaPad 3 15ALC6".into());

    let serial = read_trimmed("/sys/devices/virtual/dmi/id/product_serial")
        .filter(|s| s != "None" && s != "To be filled by O.E.M.")
        .unwrap_or_else(|| "PF-REVELATION".into());

    let os_name = fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|txt| {
            txt.lines().find_map(|line| {
                line.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .unwrap_or_else(|| "Arch Linux".into());

    let kernel = read_trimmed("/proc/sys/kernel/osrelease").unwrap_or_else(|| "Linux".into());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "Hyprland".into());

    let cpu_model = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|txt| {
            txt.lines().find_map(|line| {
                line.split_once(':')
                    .filter(|(k, _)| k.trim() == "model name")
                    .map(|(_, v)| {
                        let v = v.trim();
                        let v = v.split(" with Radeon").next().unwrap_or(v);
                        let v = v.split(" Radeon").next().unwrap_or(v);
                        v.trim().to_string()
                    })
            })
        })
        .unwrap_or_else(|| "AMD Ryzen 7 5700U".into());

    let gpu_model = read_trimmed("/sys/class/drm/card0/device/label")
        .unwrap_or_else(|| "AMD Radeon Lucienne".into());

    let (memory_total_gb, memory_used_gb) = parse_memory_gb();

    let uptime_seconds = read_trimmed("/proc/uptime")
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|s| s as u64)
        .unwrap_or(0);

    SystemSnapshot {
        model,
        serial,
        os_name,
        kernel,
        desktop,
        cpu_model,
        gpu_model,
        memory_total_gb,
        memory_used_gb,
        uptime_seconds,
    }
}

fn parse_memory_gb() -> (u64, f64) {
    let Ok(meminfo) = fs::read_to_string("/proc/meminfo") else {
        return (8, 0.0);
    };

    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;

    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
        }
    }

    let total_gb = ((total_kb as f64) / (1024.0 * 1024.0)).round() as u64;
    let used_gb = ((total_kb.saturating_sub(avail_kb)) as f64) / (1024.0 * 1024.0);
    (total_gb.max(1), (used_gb * 10.0).round() / 10.0)
}