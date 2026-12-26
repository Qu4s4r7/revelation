// src/services/lock.rs
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use pam_client::conv_mock::Conversation;
use pam_client::{Context, Flag};
use zeroize::Zeroize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockAction {
    Unlock,
    Suspend,
    Reboot,
    PowerOff,
}

#[derive(Clone, Debug)]
pub struct LockSnapshot {
    pub locked: bool,
    pub verifying: bool,
    pub failed: bool,
    pub error: String,
    pub attempts: u32,
    pub saved_workspaces: HashMap<String, i64>,
}

impl Default for LockSnapshot {
    fn default() -> Self {
        Self {
            locked: false,
            verifying: false,
            failed: false,
            error: String::new(),
            attempts: 0,
            saved_workspaces: HashMap::new(),
        }
    }
}

type LockChangeCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct LockService {
    snapshot: Arc<RwLock<LockSnapshot>>,
    on_change: Arc<RwLock<Option<LockChangeCallback>>>,
}

impl LockService {
    pub fn start() -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(LockSnapshot::default())),
            on_change: Arc::new(RwLock::new(None)),
        }
    }

    pub fn set_on_change<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        let mut guard = self.on_change.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Arc::new(callback));
    }

    fn notify_change(&self) {
        let cb = self
            .on_change
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn snapshot(&self) -> LockSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Inicia el estado de bloqueo y guarda los workspaces de eDP-1 / HDMI-A-1.
    pub fn lock(&self) {
        let saved = hyprland_snapshot_workspaces();
        {
            let mut g = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
            g.locked = true;
            g.verifying = false;
            g.failed = false;
            g.error.clear();
            g.attempts = 0;
            g.saved_workspaces = saved.clone();
        }
        hyprland_stash_workspaces(&saved);
        self.notify_change();
    }

    /// Ejecuta una acción directa desde el runtime (desbloqueo o energía).
    pub fn execute_action(&self, action: LockAction) {
        match action {
            LockAction::Unlock => {
                let saved = {
                    let mut g = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
                    let s = g.saved_workspaces.clone();
                    g.locked = false;
                    g.verifying = false;
                    g.failed = false;
                    g.error.clear();
                    g.attempts = 0;
                    g.saved_workspaces.clear();
                    s
                };
                hyprland_restore_workspaces(&saved);
                self.notify_change();
            }
            LockAction::Suspend => spawn_detached("systemctl", &["suspend"]),
            LockAction::Reboot => spawn_detached("systemctl", &["reboot"]),
            LockAction::PowerOff => spawn_detached("systemctl", &["poweroff"]),
        }
    }

    /// Verifica la contraseña usando PAM en un hilo aparte.
    pub fn submit_password(&self, mut password: String, action: LockAction) {
        let already_verifying = {
            let mut g = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
            if g.verifying {
                true
            } else {
                g.verifying = true;
                g.failed = false;
                g.error.clear();
                false
            }
        };

        if already_verifying {
            password.zeroize();
            return;
        }

        self.notify_change();

        let snap = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let user = std::env::var("USER").unwrap_or_default();
            let ok = verify_pam(&user, &password);
            password.zeroize();

            if ok {
                let saved = {
                    let mut g = snap.write().unwrap_or_else(|e| e.into_inner());
                    let s = g.saved_workspaces.clone();
                    g.locked = false;
                    g.verifying = false;
                    g.failed = false;
                    g.error.clear();
                    g.attempts = 0;
                    g.saved_workspaces.clear();
                    s
                };

                thread::sleep(Duration::from_millis(120));
                hyprland_restore_workspaces(&saved);

                if let Some(cb) = on_change
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    cb();
                }

                match action {
                    LockAction::Unlock => {}
                    LockAction::Suspend => spawn_detached("systemctl", &["suspend"]),
                    LockAction::Reboot => spawn_detached("systemctl", &["reboot"]),
                    LockAction::PowerOff => spawn_detached("systemctl", &["poweroff"]),
                }
            } else {
                {
                    let mut g = snap.write().unwrap_or_else(|e| e.into_inner());
                    g.verifying = false;
                    g.failed = true;
                    g.attempts += 1;
                    g.error = "Contraseña incorrecta".into();
                }

                if let Some(cb) = on_change
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    cb();
                }
            }
        });
    }
}

fn verify_pam(username: &str, password: &str) -> bool {
    let conv = Conversation::with_credentials(username, password);
    let Ok(mut ctx) = Context::new("system-auth", Some(username), conv) else {
        return false;
    };
    ctx.authenticate(Flag::NONE).is_ok() && ctx.acct_mgmt(Flag::NONE).is_ok()
}

fn hyprland_snapshot_workspaces() -> HashMap<String, i64> {
    let mut map = HashMap::new();
    let Ok(output) = Command::new("hyprctl").args(["-j", "monitors"]).output() else {
        return map;
    };
    if !output.status.success() {
        return map;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    for chunk in text.split("\"name\"") {
        let Some(colon) = chunk.find(':') else { continue };
        let Some(inner) = chunk[colon + 1..].trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(end) = inner.find('"') else { continue };
        let name = inner[..end].to_string();

        if let Some(ws_pos) = chunk.find("\"activeWorkspace\"") {
            let sub = &chunk[ws_pos..];
            if let Some(id_pos) = sub.find("\"id\"") {
                let digits: String = sub[id_pos + 4..]
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit() && *c != '-')
                    .take_while(|c| c.is_ascii_digit() || *c == '-')
                    .collect();
                if let Ok(id) = digits.parse::<i64>() {
                    map.insert(name, id);
                }
            }
        }
    }
    map
}

fn hyprland_stash_workspaces(saved: &HashMap<String, i64>) {
    if saved.is_empty() {
        return;
    }
    let mut batch = vec!["keyword animation workspaces,1,7,menu_decel,slidevert".to_string()];
    for (mon, ws) in saved {
        let temp_ws = 2147483647_i64.saturating_sub(*ws);
        batch.push(format!(
            "dispatch focusmonitor {mon} ; dispatch workspace {temp_ws}"
        ));
    }
    let _ = Command::new("hyprctl")
        .args(["--batch", &batch.join(" ; ")])
        .output();
}

fn hyprland_restore_workspaces(saved: &HashMap<String, i64>) {
    if saved.is_empty() {
        return;
    }
    let mut batch = Vec::new();
    for (mon, ws) in saved {
        batch.push(format!(
            "dispatch focusmonitor {mon} ; dispatch workspace {ws}"
        ));
    }
    let _ = Command::new("hyprctl")
        .args(["--batch", &batch.join(" ; ")])
        .output();
}

fn spawn_detached(program: &str, args: &[&str]) {
    let _ = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}