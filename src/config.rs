use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// ~/.config/revelation (respeta XDG_CONFIG_HOME).
pub fn dir() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        if !x.is_empty() {
            return PathBuf::from(x).join("revelation");
        }
    }

    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/revelation")
}

// ---------- Configuración inicial ----------

const DEFAULT_SHELL: &str = r##"-- revelation.lua: archivo principal.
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
    height = config.bar.height,
    exclusive = true,
  },

  render = function()
    return Row {
      margin = config.bar.margin,
      padding = config.bar.padding,
      gap = config.bar.gap,
      background = config.colors.background,
      radius = config.bar.radius,

      Text {
        text = "revelation",
        color = config.colors.accent,
        size = config.font.size
      },

      Spacer {},

      Text {
        text = "Hola desde ~/.config/revelation",
        color = config.colors.text,
        size = config.font.size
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

    write_if_missing(&d.join("revelation.lua"), DEFAULT_SHELL);
    write_if_missing(&d.join("config.json"), DEFAULT_THEME);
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