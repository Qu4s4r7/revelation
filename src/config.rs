use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// ~/.config/rshell (respeta XDG_CONFIG_HOME).
pub fn dir() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        if !x.is_empty() {
            return PathBuf::from(x).join("rshell");
        }
    }

    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/rshell")
}

// ---------- Magnificación del dock ----------

#[derive(Debug, Clone, Copy)]
pub struct DockMagnification {
    pub enabled: bool,
    pub scale: f32,
    pub spread: f32,
    pub speed: f32,
}

impl Default for DockMagnification {
    fn default() -> Self {
        Self {
            enabled: false,
            scale: 1.6,
            spread: 2.0,
            speed: 12.0,
        }
    }
}

/// Lee la configuración de magnificación desde theme.json.
pub fn dock_magnification() -> DockMagnification {
    let path = dir().join("theme.json");

    let Ok(contents) = fs::read_to_string(path) else {
        return DockMagnification::default();
    };

    let Ok(json) = serde_json::from_str::<serde_json::Value>(&contents) else {
        return DockMagnification::default();
    };

    let Some(magnification) = json.get("dock").and_then(|dock| dock.get("magnification")) else {
        return DockMagnification::default();
    };

    let defaults = DockMagnification::default();

    DockMagnification {
        enabled: magnification
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(defaults.enabled),

        scale: magnification
            .get("scale")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(defaults.scale)
            .clamp(1.0, 3.0),

        spread: magnification
            .get("spread")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(defaults.spread)
            .clamp(0.1, 10.0),

        speed: magnification
            .get("speed")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(defaults.speed)
            .clamp(1.0, 40.0),
    }
}

// ---------- Configuración inicial ----------

const DEFAULT_SHELL: &str = r##"-- shell.lua: archivo principal.
return {
  require("modules.bar"),
}
"##;

const DEFAULT_THEME: &str = r##"{
  "colors": {
    "background": "#111111cc",
    "text": "#ffffff",
    "accent": "#7aa2f7"
  },
  "bar": {
    "height": 48,
    "radius": 14,
    "margin": 6,
    "padding": 12,
    "gap": 14
  },
  "dock": {
    "magnification": {
        "enabled": false,
        "scale": 1.6,
        "spread": 2.0,
        "speed": 12.0
    }
  },
  "font": {
    "size": 16
  }
}
"##;

const DEFAULT_BAR: &str = r##"-- modules/bar/init.lua
return {
  window = {
    layer = "top",
    anchor = "top",
    height = theme.bar.height,
    exclusive = true,
  },

  render = function()
    return Row {
      margin = theme.bar.margin,
      padding = theme.bar.padding,
      gap = theme.bar.gap,
      background = theme.colors.background,
      radius = theme.bar.radius,

      Text {
        text = "rshell",
        color = theme.colors.accent,
        size = theme.font.size
      },

      Spacer {},

      Text {
        text = "Hola desde ~/.config/rshell",
        color = theme.colors.text,
        size = theme.font.size
      },
    }
  end,
}
"##;

fn write_if_missing(path: &Path, content: &str) {
    if path.exists() {
        return;
    }

    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let _ = fs::write(path, content);
}

pub fn ensure_defaults() {
    let d = dir();

    write_if_missing(&d.join("shell.lua"), DEFAULT_SHELL);
    write_if_missing(&d.join("theme.json"), DEFAULT_THEME);
    write_if_missing(&d.join("modules/bar/init.lua"), DEFAULT_BAR);
}

// ---------- Vigilar cambios en los archivos ----------

type Sig = Vec<(PathBuf, SystemTime, u64)>;

fn collect(dir: &Path, out: &mut Sig) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path.is_dir() {
            collect(&path, out);
        } else if matches!(
            path.extension().and_then(|x| x.to_str()),
            Some("lua")
                | Some("json")
                | Some("svg")
                | Some("png")
                | Some("jpg")
                | Some("jpeg")
                | Some("webp")
        ) {
            if let Ok(metadata) = entry.metadata() {
                out.push((
                    path,
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    metadata.len(),
                ));
            }
        }
    }
}

fn signature(dir: &Path) -> Sig {
    let mut out = Vec::new();

    collect(dir, &mut out);
    out.sort();

    out
}

/// Bucle infinito. Ejecuta on_change cuando cambia algún archivo.
pub fn watch(on_change: impl Fn()) {
    let d = dir();
    let mut last = signature(&d);

    loop {
        std::thread::sleep(Duration::from_millis(150));

        let current = signature(&d);

        if current != last {
            std::thread::sleep(Duration::from_millis(30));

            last = signature(&d);
            on_change();
        }
    }
}
