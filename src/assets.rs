use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use tiny_skia::{IntSize, Pixmap};

use crate::config;

/// Caché de imágenes rasterizadas.
struct CachedImage {
    modified: SystemTime,
    size: u64,
    pixmap: Arc<Pixmap>,
}

static IMAGE_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedImage>>> = OnceLock::new();

fn image_cache() -> &'static Mutex<HashMap<PathBuf, CachedImage>> {
    IMAGE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Directorio principal de assets.
pub fn root() -> PathBuf {
    config::dir().join("assets")
}

/// Obtiene el tema de iconos configurado en config.json.
pub fn icon_theme() -> String {
    let path = config::dir().join("config.json");

    let Ok(content) = fs::read_to_string(path) else {
        return "hicolor".into();
    };

    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
        return "hicolor".into();
    };

    value
        .get("appearance")
        .and_then(|appearance| appearance.get("icons"))
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("hicolor")
        .to_string()
}

/// Directorios de iconos XDG.
fn icon_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();

    // XDG_DATA_HOME tiene prioridad. Si no está definido, usamos el
    // directorio estándar del usuario.
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));

    if let Some(data_home) = data_home {
        directories.push(data_home.join("icons"));
    }

    let data_dirs =
        env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());

    for directory in env::split_paths(&data_dirs) {
        if !directory.as_os_str().is_empty() {
            directories.push(directory.join("icons"));
        }
    }

    // Evita buscar dos veces en el mismo directorio.
    let mut unique = HashSet::new();
    directories.retain(|directory| unique.insert(directory.clone()));
    directories
}

/// Comprueba que un nombre de tema sea seguro.
fn valid_theme_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Obtiene las herencias declaradas en index.theme.
fn theme_inherits(theme: &Path) -> Vec<String> {
    let path = theme.join("index.theme");

    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };

    let mut in_icon_theme = false;

    for line in content.lines() {
        let line = line.trim();

        if line.starts_with('[') && line.ends_with(']') {
            in_icon_theme = line == "[Icon Theme]";
            continue;
        }

        if !in_icon_theme {
            continue;
        }

        if let Some(value) = line.strip_prefix("Inherits=") {
            return value
                .split(',')
                .map(str::trim)
                .filter(|name| valid_theme_name(name))
                .map(str::to_string)
                .collect();
        }
    }

    Vec::new()
}

/// Reúne los temas que deben consultarse.
fn theme_chain() -> Vec<String> {
    let selected = icon_theme();
    let mut result = Vec::new();
    let mut visited = HashSet::new();

    let directories = icon_directories();

    fn visit(
        name: &str,
        directories: &[PathBuf],
        visited: &mut HashSet<String>,
        result: &mut Vec<String>,
    ) {
        if !valid_theme_name(name) || !visited.insert(name.to_string()) {
            return;
        }

        result.push(name.to_string());

        for directory in directories {
            let theme = directory.join(name);

            if theme.is_dir() {
                for inherited in theme_inherits(&theme) {
                    visit(inherited.as_str(), directories, visited, result);
                }
            }
        }
    }

    visit(&selected, &directories, &mut visited, &mut result);

    if selected != "hicolor" {
        visit("hicolor", &directories, &mut visited, &mut result);
    }

    result
}

/// Busca un icono dentro de un tema.
fn find_icon_in_theme(
    theme: &str,
    name: &str,
    requested_extension: Option<&str>,
) -> Option<PathBuf> {
    let directories = icon_directories();

    let extensions: Vec<&str> = match requested_extension {
        Some(extension) => vec![extension],
        None => vec!["svg", "png", "xpm"],
    };

    for directory in directories {
        let theme_directory = directory.join(theme);

        if !theme_directory.is_dir() {
            continue;
        }

        // Busca primero en la raíz del tema.
        for extension in &extensions {
            let path = theme_directory.join(format!("{name}.{extension}"));

            if path.is_file() {
                return Some(path);
            }
        }

        // Busca en los directorios de tamaños del tema.
        let mut candidates = Vec::new();

        collect_icon_files(&theme_directory, name, &mut candidates);

        if let Some(extension) = requested_extension {
            candidates
                .retain(|path| path.extension().and_then(|ext| ext.to_str()) == Some(extension));
        }

        candidates.sort_by_key(|path| {
            let text = path.to_string_lossy().to_lowercase();

            if text.contains("scalable") {
                0
            } else if text.contains("symbolic") {
                1
            } else {
                2
            }
        });

        if let Some(path) = candidates.into_iter().next() {
            return Some(path);
        }
    }

    None
}

/// Busca recursivamente un icono.
fn collect_icon_files(directory: &Path, name: &str, output: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path.is_dir() {
            collect_icon_files(&path, name, output);
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };

        if stem != name {
            continue;
        }

        if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("svg") | Some("png") | Some("xpm")
        ) {
            output.push(path);
        }
    }
}

/// Obtiene un icono del tema configurado.
///
/// Acepta nombres como:
/// - org.kde.dolphin
/// - code
/// - zen
///
/// También acepta rutas absolutas.
pub fn system_icon(name: &str) -> Result<PathBuf, String> {
    let name = name.trim();

    if name.is_empty() {
        return Err("nombre de icono vacío".into());
    }

    let requested = Path::new(name);

    // Los .desktop también pueden declarar una ruta absoluta en Icon=.
    if requested.is_absolute() {
        if requested.is_file() {
            return Ok(requested.to_path_buf());
        }

        return Err(format!("icono no encontrado: {name}"));
    }

    // No interpretamos rutas relativas arbitrarias como nombres de iconos.
    if name.contains('/') || name.contains('\\') {
        return Err(format!("nombre de icono inválido: {name}"));
    }

    // Algunos archivos .desktop incluyen la extensión en Icon= y otros no.
    let (icon_name, requested_extension) = match requested.extension().and_then(|ext| ext.to_str())
    {
        Some(extension) if matches!(extension, "svg" | "png" | "xpm") => (
            requested
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(name),
            Some(extension),
        ),
        _ => (name, None),
    };

    for theme in theme_chain() {
        if let Some(path) = find_icon_in_theme(&theme, icon_name, requested_extension) {
            return Ok(path);
        }
    }

    Err(format!(
        "icono no encontrado en el tema {}: {name}",
        icon_theme()
    ))
}

/// Obtiene un icono SVG propio de rshell.
pub fn icon(name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("nombre de icono inválido: {name}"));
    }

    let path = root().join("icons").join(format!("{name}.svg"));

    if !path.is_file() {
        return Err(format!("icono no encontrado: {name}"));
    }

    Ok(path)
}

/// Obtiene una imagen desde assets/images.
pub fn image(name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("nombre de imagen inválido: {name}"));
    }

    let path = root().join("images").join(name);

    if !path.is_file() {
        return Err(format!("imagen no encontrada: {name}"));
    }

    Ok(path)
}

/// Carga una imagen rasterizada y la convierte a Pixmap.
///
/// Las imágenes se almacenan en caché para evitar decodificarlas
/// en cada fotograma.
pub fn load_raster(path: &Path) -> Result<Arc<Pixmap>, String> {
    let canonical_path = path
        .canonicalize()
        .map_err(|e| format!("no se pudo resolver la imagen {}: {e}", path.display()))?;

    let metadata = fs::metadata(&canonical_path)
        .map_err(|e| format!("no se pudo acceder a {}: {e}", canonical_path.display()))?;

    let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let size = metadata.len();

    {
        let cache = image_cache()
            .lock()
            .map_err(|_| "la caché de imágenes está bloqueada".to_string())?;

        if let Some(cached) = cache.get(&canonical_path) {
            if cached.modified == modified && cached.size == size {
                return Ok(cached.pixmap.clone());
            }
        }
    }

    let decoded = image::open(&canonical_path)
        .map_err(|e| format!("no se pudo decodificar {}: {e}", canonical_path.display()))?;

    let rgba = decoded.to_rgba8();
    let width = rgba.width();
    let height = rgba.height();

    let size = IntSize::from_wh(width, height)
        .ok_or_else(|| "dimensiones de imagen inválidas".to_string())?;

    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| "no se pudo reservar memoria para la imagen".to_string())?;

    // tiny-skia trabaja con píxeles RGBA premultiplicados.
    for (source, destination) in rgba
        .as_raw()
        .chunks_exact(4)
        .zip(pixmap.data_mut().chunks_exact_mut(4))
    {
        let alpha = source[3] as u16;

        destination[0] = ((source[0] as u16 * alpha + 127) / 255) as u8;
        destination[1] = ((source[1] as u16 * alpha + 127) / 255) as u8;
        destination[2] = ((source[2] as u16 * alpha + 127) / 255) as u8;
        destination[3] = source[3];
    }

    if pixmap.width() != size.width() || pixmap.height() != size.height() {
        return Err("las dimensiones de imagen no coinciden".into());
    }

    let pixmap = Arc::new(pixmap);

    let mut cache = image_cache()
        .lock()
        .map_err(|_| "la caché de imágenes está bloqueada".to_string())?;

    cache.insert(
        canonical_path,
        CachedImage {
            modified,
            size: metadata.len(),
            pixmap: pixmap.clone(),
        },
    );

    Ok(pixmap)
}
