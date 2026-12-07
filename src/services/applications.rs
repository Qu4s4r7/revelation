use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub struct Application {
    /// Identificador del archivo .desktop.
    /// Ejemplo: org.mozilla.firefox.desktop
    pub id: String,

    /// Nombre visible de la aplicación.
    pub name: String,

    /// Descripción opcional.
    pub description: Option<String>,

    /// Nombre o ruta del icono.
    pub icon: Option<String>,

    /// Comando original definido en Exec.
    pub exec: String,

    /// Categorías de la aplicación.
    pub categories: Vec<String>,

    /// Ruta del archivo .desktop.
    pub desktop_file: PathBuf,

    /// Indica si la aplicación necesita una terminal.
    pub terminal: bool,
}

#[derive(Debug, Default)]
pub struct ApplicationsService {
    applications: Vec<Application>,
}

impl ApplicationsService {
    /// Crea el servicio y descubre las aplicaciones instaladas.
    pub fn new() -> Self {
        let mut service = Self::default();
        service.refresh();
        service
    }

    /// Actualiza la lista de aplicaciones instaladas.
    pub fn refresh(&mut self) {
        let directories = application_directories();

        let mut seen = HashSet::new();
        let mut applications = Vec::new();

        // Los directorios tienen prioridad según su orden:
        // primero los del usuario, después los del sistema.
        for directory in directories {
            let mut files = Vec::new();
            collect_desktop_files(&directory, &mut files);

            files.sort();

            for file in files {
                let relative = match file.strip_prefix(&directory) {
                    Ok(path) => path,
                    Err(_) => continue,
                };

                let id = desktop_id(relative);

                // Un archivo del usuario puede ocultar uno del sistema.
                if !seen.insert(id.clone()) {
                    continue;
                }

                let Some(application) = parse_desktop_file(&file, id) else {
                    continue;
                };

                applications.push(application);
            }
        }

        applications.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

        self.applications = applications;
    }

    /// Devuelve todas las aplicaciones descubiertas.
    pub fn list(&self) -> Vec<Application> {
        self.applications.clone()
    }

    /// Busca aplicaciones por nombre, identificador,
    /// descripción o categoría.
    pub fn search(&self, query: &str) -> Vec<Application> {
        let query = query.trim().to_lowercase();

        if query.is_empty() {
            return self.list();
        }

        self.applications
            .iter()
            .filter(|app| {
                app.name.to_lowercase().contains(&query)
                    || app.id.to_lowercase().contains(&query)
                    || app
                        .description
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&query)
                    || app
                        .categories
                        .iter()
                        .any(|category| category.to_lowercase().contains(&query))
            })
            .cloned()
            .collect()
    }

    /// Busca una aplicación por su identificador.
    pub fn get(&self, id: &str) -> Option<Application> {
        self.applications.iter().find(|app| app.id == id).cloned()
    }

    /// Ejecuta una aplicación por su identificador .desktop.
    pub fn launch(&self, id: &str) -> Result<(), String> {
        let application = self
            .get(id)
            .ok_or_else(|| format!("Application not found: {id}"))?;

        launch_application(&application)
    }

    /// Número de aplicaciones disponibles.
    pub fn count(&self) -> usize {
        self.applications.len()
    }

    /// Comprueba si existe una aplicación.
    pub fn contains(&self, id: &str) -> bool {
        self.applications.iter().any(|app| app.id == id)
    }

    // --------------------------------------------------
    // Aplicaciones fijadas al dock
    // --------------------------------------------------

    /// Devuelve los identificadores de las aplicaciones fijadas.
    pub fn pinned(&self) -> Result<Vec<String>, String> {
        read_pinned_apps()
    }

    /// Comprueba si una aplicación está fijada al dock.
    pub fn is_pinned(&self, id: &str) -> Result<bool, String> {
        if id.trim().is_empty() {
            return Ok(false);
        }

        let pinned = read_pinned_apps()?;

        Ok(pinned.iter().any(|item| item == id))
    }

    /// Fija una aplicación al dock.
    ///
    /// Devuelve true si se modificó la configuración.
    /// Devuelve false si ya estaba fijada.
    pub fn pin(&self, id: &str) -> Result<bool, String> {
        let id = id.trim();

        if id.is_empty() {
            return Err("Application ID cannot be empty".into());
        }

        if !self.contains(id) {
            return Err(format!("Application not found: {id}"));
        }

        let mut pinned = read_pinned_apps()?;

        if pinned.iter().any(|item| item == id) {
            return Ok(false);
        }

        pinned.push(id.to_string());

        write_pinned_apps(&pinned)?;

        Ok(true)
    }

    /// Quita una aplicación del dock.
    ///
    /// Devuelve true si se modificó la configuración.
    /// Devuelve false si no estaba fijada.
    pub fn unpin(&self, id: &str) -> Result<bool, String> {
        let id = id.trim();

        if id.is_empty() {
            return Err("Application ID cannot be empty".into());
        }

        let mut pinned = read_pinned_apps()?;
        let original_len = pinned.len();

        pinned.retain(|item| item != id);

        if pinned.len() == original_len {
            return Ok(false);
        }

        write_pinned_apps(&pinned)?;

        Ok(true)
    }
}

// --------------------------------------------------
// Configuración del dock
// --------------------------------------------------

fn pinned_apps_path() -> PathBuf {
    crate::config::dir().join("config.json")
}

/// Lee dock.pinnedApps desde config.json.
fn read_pinned_apps() -> Result<Vec<String>, String> {
    let path = pinned_apps_path();

    let text = match fs::read_to_string(&path) {
        Ok(text) => text,

        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }

        Err(error) => {
            return Err(format!("Could not read {}: {error}", path.display()));
        }
    };

    let root: Value =
        serde_json::from_str(&text).map_err(|error| format!("Invalid config.json: {error}"))?;

    let Some(dock) = root.get("dock") else {
        return Ok(Vec::new());
    };

    let Some(apps) = dock.get("pinnedApps") else {
        return Ok(Vec::new());
    };

    let array = apps.as_array().ok_or("dock.pinnedApps must be an array")?;

    Ok(array
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect())
}

/// Escribe dock.pinnedApps sin eliminar el resto de config.json.
fn write_pinned_apps(applications: &[String]) -> Result<(), String> {
    let path = pinned_apps_path();

    let mut root: Value = match fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|error| format!("Invalid config.json: {error}"))?
        }

        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),

        Err(error) => {
            return Err(format!("Could not read {}: {error}", path.display()));
        }
    };

    let root_object = root
        .as_object_mut()
        .ok_or("config.json must contain a JSON object")?;

    let dock = root_object
        .entry("dock")
        .or_insert_with(|| Value::Object(Map::new()));

    let dock_object = dock
        .as_object_mut()
        .ok_or("config.json dock must be a JSON object")?;

    dock_object.insert(
        "pinnedApps".into(),
        Value::Array(
            applications
                .iter()
                .map(|id| Value::String(id.clone()))
                .collect(),
        ),
    );

    let mut serialized = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;

    serialized.push('\n');

    // Escritura temporal para evitar dejar config.json incompleto.
    let temporary_path = path.with_file_name(format!(".config.json.{}.tmp", std::process::id()));

    let result = (|| -> Result<(), String> {
        let mut file = fs::File::create(&temporary_path).map_err(|error| error.to_string())?;

        file.write_all(serialized.as_bytes())
            .map_err(|error| error.to_string())?;

        file.sync_all().map_err(|error| error.to_string())?;

        fs::rename(&temporary_path, &path).map_err(|error| error.to_string())?;

        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }

    result
}

// --------------------------------------------------
// Directorios XDG
// --------------------------------------------------

fn application_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();

    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));

    if let Some(path) = data_home {
        directories.push(path.join("applications"));
    }

    let data_dirs =
        env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());

    for directory in env::split_paths(&data_dirs) {
        directories.push(directory.join("applications"));
    }

    directories
}

// --------------------------------------------------
// Descubrimiento de archivos .desktop
// --------------------------------------------------

fn collect_desktop_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path.is_dir() {
            collect_desktop_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "desktop") {
            files.push(path);
        }
    }
}

fn desktop_id(relative: &Path) -> String {
    relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("-")
}

// --------------------------------------------------
// Parser .desktop
// --------------------------------------------------

fn parse_desktop_file(path: &Path, id: String) -> Option<Application> {
    let content = fs::read_to_string(path).ok()?;

    let mut in_desktop_entry = false;

    let mut values: HashMap<String, String> = HashMap::new();

    for line in content.lines() {
        let line = line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }

        if !in_desktop_entry {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };

        values.insert(key.trim().to_string(), unescape_desktop_value(value.trim()));
    }

    if values.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }

    if is_true(&values, "Hidden") || is_true(&values, "NoDisplay") {
        return None;
    }

    let name = values.get("Name")?.clone();
    let exec = values.get("Exec")?.clone();

    if exec.trim().is_empty() {
        return None;
    }

    let description = values
        .get("Comment")
        .filter(|value| !value.is_empty())
        .cloned();

    let icon = values
        .get("Icon")
        .filter(|value| !value.is_empty())
        .cloned();

    let categories = values
        .get("Categories")
        .map(|value| {
            value
                .split(';')
                .filter(|category| !category.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    let terminal = is_true(&values, "Terminal");

    // Comprueba TryExec cuando está definido.
    if let Some(try_exec) = values.get("TryExec") {
        if !try_exec.is_empty() && !command_exists(try_exec) {
            return None;
        }
    }

    Some(Application {
        id,
        name,
        description,
        icon,
        exec,
        categories,
        desktop_file: path.to_path_buf(),
        terminal,
    })
}

fn is_true(values: &HashMap<String, String>, key: &str) -> bool {
    values
        .get(key)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn unescape_desktop_value(value: &str) -> String {
    let mut result = String::new();
    let mut chars = value.chars();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('s') => result.push(' '),
                Some('n') => result.push('\n'),
                Some('t') => result.push('\t'),
                Some('r') => result.push('\r'),
                Some('\\') => result.push('\\'),
                Some(other) => {
                    result.push('\\');
                    result.push(other);
                }
                None => result.push('\\'),
            }
        } else {
            result.push(ch);
        }
    }

    result
}

// --------------------------------------------------
// Ejecución
// --------------------------------------------------

fn launch_application(application: &Application) -> Result<(), String> {
    let mut arguments = parse_exec(&application.exec)?;

    if arguments.is_empty() {
        return Err(format!("Empty execution command: {}", application.id));
    }

    let executable = arguments.remove(0);

    if executable.is_empty() {
        return Err(format!("Invalid executable: {}", application.id));
    }

    let mut command = Command::new(&executable);

    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    command.spawn().map_err(|error| {
        format!(
            "Could not launch {} ({}): {}",
            application.name, executable, error
        )
    })?;

    Ok(())
}

// --------------------------------------------------
// Parser de Exec
// --------------------------------------------------

fn parse_exec(exec: &str) -> Result<Vec<String>, String> {
    let mut arguments = Vec::new();
    let mut current = String::new();

    let mut chars = exec.chars().peekable();

    let mut quoted = false;
    let mut escaped = false;
    let mut started = false;

    while let Some(ch) = chars.next() {
        if escaped {
            current.push(ch);
            escaped = false;
            started = true;
            continue;
        }

        match ch {
            '\\' if quoted => {
                escaped = true;
            }

            '"' => {
                quoted = !quoted;
                started = true;
            }

            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }

            ' ' | '\t' if !quoted => {
                if started {
                    arguments.push(current.clone());
                    current.clear();
                    started = false;
                }
            }

            '%' => {
                let Some(code) = chars.next() else {
                    continue;
                };

                match code {
                    // Argumentos de archivos o URLs.
                    // No hay archivos seleccionados en el launcher.
                    'f' | 'F' | 'u' | 'U' => {}

                    // Nombre de la aplicación.
                    'c' => {
                        current.push_str("");
                        started = true;
                    }

                    // Archivo .desktop.
                    'k' => {
                        current.push_str("");
                        started = true;
                    }

                    // Icono: requiere dos argumentos.
                    'i' => {}

                    // Porcentaje literal.
                    '%' => {
                        current.push('%');
                        started = true;
                    }

                    // Códigos obsoletos o desconocidos.
                    _ => {}
                }
            }

            _ => {
                current.push(ch);
                started = true;
            }
        }
    }

    if escaped || quoted {
        return Err("Invalid quoting in desktop Exec field".into());
    }

    if started {
        arguments.push(current);
    }

    Ok(arguments)
}

// --------------------------------------------------
// Utilidades
// --------------------------------------------------

fn command_exists(command: &str) -> bool {
    let path = Path::new(command);

    if path.components().count() > 1 {
        return path.is_file();
    }

    let Some(paths) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&paths).any(|directory| directory.join(command).is_file())
}
