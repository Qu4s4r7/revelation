use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

/// Eventos que pueden modificar el estado consultado por revelation.
fn is_relevant(event: &str) -> bool {
    let Some((name, _)) = event.split_once(">>") else {
        return false;
    };

    matches!(
        name,
        "workspace"
            | "workspacev2"
            | "focusedmon"
            | "activewindow"
            | "activewindowv2"
            | "openwindow"
            | "closewindow"
            | "movewindow"
            | "movewindowv2"
            | "changefloatingmode"
            | "fullscreen"
            | "monitoradded"
            | "monitorremoved"
            | "createworkspace"
            | "createworkspacev2"
            | "destroyworkspace"
            | "destroyworkspacev2"
            | "renameworkspace"
            | "activespecial"
            | "configreloaded"
            | "openlayer"
            | "closelayer"
    )
}

/// Obtiene la ruta del socket IPC de eventos de Hyprland.
fn socket_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let instance = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;

    Some(
        PathBuf::from(runtime_dir)
            .join("hypr")
            .join(instance)
            .join(".socket2.sock"),
    )
}

/// Inicia el listener IPC de Hyprland.
///
/// El callback se ejecuta cuando llega un evento relevante.
/// Se ejecuta desde un hilo independiente.
pub fn spawn<F>(mut notify: F)
where
    F: FnMut() + Send + 'static,
{
    thread::spawn(move || {
        loop {
            let Some(path) = socket_path() else {
                eprintln!(
                    "[revelation:hyprland] No se encontraron las variables \
                     de entorno de Hyprland."
                );

                thread::sleep(Duration::from_secs(2));
                continue;
            };

            let stream = match UnixStream::connect(&path) {
                Ok(stream) => {
                    eprintln!("[revelation:hyprland] Escuchando eventos IPC.");

                    stream
                }

                Err(error) => {
                    eprintln!(
                        "[revelation:hyprland] No se pudo conectar a {}: {}",
                        path.display(),
                        error
                    );

                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };

            let reader = BufReader::new(stream);

            for line in reader.lines() {
                match line {
                    Ok(event) => {
                        if is_relevant(&event) {
                            notify();
                        }
                    }

                    Err(error) => {
                        eprintln!("[revelation:hyprland] Error leyendo eventos IPC: {}", error);

                        break;
                    }
                }
            }

            eprintln!(
                "[revelation:hyprland] Conexión IPC cerrada. \
                 Intentando reconectar..."
            );

            thread::sleep(Duration::from_secs(1));
        }
    });
}
