use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::process::{Command, Stdio};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zbus::blocking::connection::Builder;
use zbus::interface;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

const MAX_TOASTS: usize = 4;
const MAX_HISTORY: usize = 50;
const DEFAULT_TIMEOUT_MS: i32 = 6000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationAction {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub icon: String,
    pub urgency: u8,
    pub expire_timeout_ms: i32,
    pub desktop_entry: Option<String>,
    pub actions: Vec<NotificationAction>,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Default)]
pub struct NotificationsSnapshot {
    pub toasts: Vec<Notification>,
    pub history: Vec<Notification>,
    pub unread_count: usize,
}

#[derive(Debug, Clone)]
pub enum OutgoingSignal {
    Closed { id: u32, reason: u32 },
    ActionInvoked { id: u32, action_key: String },
}

struct NotificationsInner {
    next_id: u32,
    toasts: VecDeque<Notification>,
    history: VecDeque<Notification>,
    unread_count: usize,
    signals: VecDeque<OutgoingSignal>,
}

impl Default for NotificationsInner {
    fn default() -> Self {
        Self {
            next_id: 1,
            toasts: VecDeque::new(),
            history: VecDeque::new(),
            unread_count: 0,
            signals: VecDeque::new(),
        }
    }
}

#[derive(Clone)]
pub struct NotificationsService {
    inner: Arc<Mutex<NotificationsInner>>,
    on_change: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl Default for NotificationsService {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationsService {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(NotificationsInner::default())),
            on_change: Arc::new(Mutex::new(None)),
        }
    }

    /// Inicia el servicio y levanta el servidor D-Bus `org.freedesktop.Notifications` en un hilo aparte.
    pub fn start() -> Self {
        let service = Self::new();
        let thread_service = service.clone();

        thread::spawn(move || {
            if let Err(error) = run_dbus_server(thread_service) {
                eprintln!("[revelation:notifications] Error en servidor D-Bus: {error}");
            }
        });

        service
    }

    pub fn set_on_change<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut slot) = self.on_change.lock() {
            *slot = Some(Arc::new(callback));
        }
    }

    fn notify_change(&self) {
        let cb = self.on_change.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn snapshot(&self) -> NotificationsSnapshot {
        let Ok(guard) = self.inner.lock() else {
            return NotificationsSnapshot::default();
        };

        NotificationsSnapshot {
            toasts: guard.toasts.iter().cloned().collect(),
            history: guard.history.iter().cloned().collect(),
            unread_count: guard.unread_count,
        }
    }

    pub fn take_signals(&self) -> Vec<OutgoingSignal> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };

        guard.signals.drain(..).collect()
    }

    /// Inserta o reemplaza una notificación entrante desde D-Bus (`Notify`).
    #[allow(clippy::too_many_arguments)]
    pub fn push_notification(
        &self,
        app_name: String,
        replaces_id: u32,
        icon: String,
        summary: String,
        body: String,
        raw_actions: Vec<String>,
        urgency: u8,
        desktop_entry: Option<String>,
        expire_timeout_ms: i32,
    ) -> u32 {
        let (id, effective_timeout_ms) = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return 0,
            };

            let id = if replaces_id > 0 {
                replaces_id
            } else {
                let current = guard.next_id;
                guard.next_id = guard.next_id.saturating_add(1).max(1);
                current
            };

            let mut actions = Vec::new();
            let mut iter = raw_actions.into_iter();
            while let (Some(key), Some(label)) = (iter.next(), iter.next()) {
                if !key.trim().is_empty() && !label.trim().is_empty() {
                    actions.push(NotificationAction { key, label });
                }
            }

            let timeout = if expire_timeout_ms < 0 {
                DEFAULT_TIMEOUT_MS
            } else {
                expire_timeout_ms
            };

            let notif = Notification {
                id,
                app_name,
                summary,
                body,
                icon,
                urgency,
                expire_timeout_ms: timeout,
                desktop_entry,
                actions,
                timestamp: unix_timestamp_secs(),
            };

            guard.toasts.retain(|n| n.id != id);
            guard.history.retain(|n| n.id != id);

            guard.toasts.push_front(notif.clone());
            while guard.toasts.len() > MAX_TOASTS {
                if let Some(overflow) = guard.toasts.pop_back() {
                    guard.history.push_front(overflow);
                }
            }

            guard.history.push_front(notif);
            while guard.history.len() > MAX_HISTORY {
                guard.history.pop_back();
            }

            guard.unread_count = guard.unread_count.saturating_add(1);
            (id, timeout)
        };

        self.notify_change();

        // Expiración automática en segundo plano para toasts (urgency != 2 si timeout > 0).
        if effective_timeout_ms > 0 && urgency < 2 {
            let timer_service = self.clone();
            let delay = Duration::from_millis(effective_timeout_ms as u64);
            thread::spawn(move || {
                thread::sleep(delay);
                timer_service.expire_toast(id);
            });
        }

        id
    }

    fn expire_toast(&self, id: u32) {
        let expired = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };

            let before = guard.toasts.len();
            guard.toasts.retain(|n| n.id != id);
            let removed = guard.toasts.len() != before;
            if removed {
                guard.signals.push_back(OutgoingSignal::Closed { id, reason: 1 });
            }
            removed
        };

        if expired {
            self.notify_change();
        }
    }

    /// Cierra una notificación (`reason`: 1 = expiró, 2 = cerrada por usuario, 3 = cerrada por API).
    pub fn dismiss_with_reason(&self, id: u32, reason: u32) -> bool {
        let removed = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };

            let before_toasts = guard.toasts.len();
            guard.toasts.retain(|n| n.id != id);
            let before_history = guard.history.len();
            guard.history.retain(|n| n.id != id);

            let existed =
                guard.toasts.len() != before_toasts || guard.history.len() != before_history;
            if existed {
                guard
                    .signals
                    .push_back(OutgoingSignal::Closed { id, reason });
            }
            existed
        };

        if removed {
            self.notify_change();
        }
        removed
    }

    pub fn dismiss(&self, id: u32) -> bool {
        self.dismiss_with_reason(id, 2)
    }

    pub fn clear_toasts(&self) {
        let changed = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let had = !guard.toasts.is_empty();
            guard.toasts.clear();
            had
        };
        if changed {
            self.notify_change();
        }
    }

    pub fn clear_all(&self) {
        let changed = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let had =
                !guard.toasts.is_empty() || !guard.history.is_empty() || guard.unread_count > 0;
            guard.toasts.clear();
            guard.history.clear();
            guard.unread_count = 0;
            had
        };
        if changed {
            self.notify_change();
        }
    }

    pub fn mark_all_read(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.unread_count = 0;
        }
    }

    /// Ejecuta una acción de la notificación e intenta enfocar o abrir la aplicación origen.
    pub fn invoke(&self, id: u32, action_key: &str) -> bool {
        let target = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return false,
            };

            let found = guard
                .toasts
                .iter()
                .find(|n| n.id == id)
                .or_else(|| guard.history.iter().find(|n| n.id == id))
                .cloned();

            let Some(notif) = found else {
                return false;
            };

            guard.signals.push_back(OutgoingSignal::ActionInvoked {
                id,
                action_key: action_key.to_string(),
            });
            guard.toasts.retain(|n| n.id != id);
            notif
        };

        focus_or_launch_app(target.desktop_entry.as_deref(), &target.app_name);
        self.notify_change();
        true
    }
}

struct NotificationsDbusInterface {
    service: NotificationsService,
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsDbusInterface {
    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".into(),
            "body".into(),
            "body-markup".into(),
            "icon-static".into(),
            "persistence".into(),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let urgency = extract_urgency(&hints);
        let desktop_entry = extract_desktop_entry(&hints);

        self.service.push_notification(
            app_name,
            replaces_id,
            app_icon,
            summary,
            body,
            actions,
            urgency,
            desktop_entry,
            expire_timeout,
        )
    }

    fn close_notification(&self, id: u32) {
        let _ = self.service.dismiss_with_reason(id, 3);
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "revelation-notifications".into(),
            "revelation".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

struct ThreadWaker(thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on_future<F: Future>(fut: F) -> F::Output {
    let mut fut = Box::pin(fut);
    let waker: Waker = Arc::new(ThreadWaker(thread::current())).into();
    let mut cx = Context::from_waker(&waker);

    loop {
        match Pin::as_mut(&mut fut).poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

fn extract_urgency(hints: &HashMap<String, OwnedValue>) -> u8 {
    let Some(val) = hints.get("urgency") else {
        return 1;
    };

    if let Ok(v) = <u8>::try_from(val.clone()) {
        return v.min(2);
    }
    if let Ok(v) = <i32>::try_from(val.clone()) {
        return v.clamp(0, 2) as u8;
    }
    1
}

fn extract_desktop_entry(hints: &HashMap<String, OwnedValue>) -> Option<String> {
    let val = hints.get("desktop-entry")?;
    String::try_from(val.clone())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn run_dbus_server(service: NotificationsService) -> zbus::Result<()> {
    let iface = NotificationsDbusInterface {
        service: service.clone(),
    };

    let conn = Builder::session()?
        .name("org.freedesktop.Notifications")?
        .serve_at("/org/freedesktop/Notifications", iface)?
        .build()?;

    let emitter = SignalEmitter::new(conn.inner(), "/org/freedesktop/Notifications")?;

    loop {
        for sig in service.take_signals() {
            match sig {
                OutgoingSignal::Closed { id, reason } => {
                    let _ = block_on_future(NotificationsDbusInterface::notification_closed(
                        &emitter, id, reason,
                    ));
                }
                OutgoingSignal::ActionInvoked { id, action_key } => {
                    let _ = block_on_future(NotificationsDbusInterface::action_invoked(
                        &emitter,
                        id,
                        &action_key,
                    ));
                }
            }
        }

        thread::sleep(Duration::from_millis(50));
    }
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Busca una ventana abierta en Hyprland que coincida con `desktop_entry` o `app_name`;
/// si no está abierta, intenta abrir la app mediante `.desktop` (`gtk-launch`).
fn focus_or_launch_app(desktop_entry: Option<&str>, app_name: &str) {
    let mut needles: Vec<String> = Vec::new();
    if let Some(entry) = desktop_entry {
        let clean = entry.trim().trim_end_matches(".desktop").to_lowercase();
        if !clean.is_empty() {
            needles.push(clean);
        }
    }
    let clean_app = app_name.trim().to_lowercase();
    if !clean_app.is_empty() && !needles.contains(&clean_app) {
        needles.push(clean_app);
    }

    if needles.is_empty() {
        return;
    }

    if let Some(address) = find_hyprland_window_address(&needles) {
        let _ = Command::new("hyprctl")
            .args(["dispatch", "focuswindow", &format!("address:{address}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        return;
    }

    if let Some(entry) = desktop_entry {
        let app_id = entry.trim().trim_end_matches(".desktop");
        if !app_id.is_empty() {
            let launched = Command::new("gtk-launch")
                .arg(app_id)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok();

            if launched {
                return;
            }
        }
    }

    let _ = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "nohup {} >/dev/null 2>&1 &",
            shell_escape(&needles[0])
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn find_hyprland_window_address(needles: &[String]) -> Option<String> {
    let output = Command::new("hyprctl").args(["clients", "-j"]).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let clients: Vec<HashMap<String, Value>> = serde_json::from_slice(&output.stdout).ok()?;
    for client in clients {
        let class = client
            .get("class")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        let initial_class = client
            .get("initialClass")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        let title = client
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();

        let matches = needles.iter().any(|needle| {
            (!class.is_empty() && (class.contains(needle) || needle.contains(&class)))
                || (!initial_class.is_empty()
                    && (initial_class.contains(needle) || needle.contains(&initial_class)))
                || (!title.is_empty() && title.contains(needle))
        });

        if matches {
            if let Some(addr) = client.get("address").and_then(|v| v.as_str()) {
                if !addr.is_empty() {
                    return Some(addr.to_string());
                }
            }
        }
    }

    None
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}