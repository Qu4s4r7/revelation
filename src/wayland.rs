pub mod hyprland;

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_session_lock, delegate_shm, delegate_xdg_shell,
    delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::client::{
        Connection, Dispatch, Proxy, QueueHandle,
        backend::ObjectId,
        globals::registry_queue_init,
        protocol::{wl_callback, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    session_lock::{
        SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface,
        SessionLockSurfaceConfigure,
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};

use tiny_skia::Pixmap;

use crate::config;
use crate::runtime::{MenuRequest, PopupCfg, Runtime, WindowCfg, WindowKind, WindowRequest};
use crate::services::battery::BatteryService;
use crate::services::bluetooth::BluetoothService;
use crate::services::brightness::BrightnessService;
use crate::services::datetime::TimeService;
use crate::services::lock::LockService;
use crate::services::network::NetworkService;
use crate::services::notifications::NotificationsService;
use crate::services::system::SystemService;
use crate::services::volume::VolumeService;
use crate::ui::{self, DrawCtx, Hit, SliderHit, SwitchHit};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const DRAG_THRESHOLD: f64 = 6.0;
const SCROLL_STEP_PX: f32 = 32.0;
const DEFAULT_REPEAT_DELAY_MS: u64 = 450;
const DEFAULT_REPEAT_RATE_CPS: u64 = 25;
const SYSTEM_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

type Rect4 = (f32, f32, f32, f32);

enum ShellSurface {
    Layer(LayerSurface),
    Toplevel(Window),
    Lock(SessionLockSurface),
}

impl ShellSurface {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::Layer(layer) => layer.wl_surface(),
            Self::Toplevel(win) => win.wl_surface(),
            Self::Lock(lock_surf) => lock_surf.wl_surface(),
        }
    }

    fn commit(&self) {
        match self {
            Self::Layer(layer) => layer.commit(),
            Self::Toplevel(win) => win.commit(),
            Self::Lock(lock_surf) => lock_surf.wl_surface().commit(),
        }
    }

    fn destroy(self) {
        match self {
            Self::Layer(layer) => {
                let surface = layer.wl_surface().clone();
                drop(layer);
                surface.destroy();
            }
            Self::Toplevel(win) => {
                drop(win);
            }
            Self::Lock(lock_surf) => {
                let surface = lock_surf.wl_surface().clone();
                drop(lock_surf);
                surface.destroy();
            }
        }
    }
}

#[derive(Clone)]
struct RepeatableKey {
    raw_code: u32,
    keysym: Keysym,
    utf8: Option<String>,
}

impl From<&KeyEvent> for RepeatableKey {
    fn from(event: &KeyEvent) -> Self {
        Self {
            raw_code: event.raw_code,
            keysym: event.keysym,
            utf8: event.utf8.clone(),
        }
    }
}

impl RepeatableKey {
    fn to_event(&self) -> KeyEvent {
        KeyEvent {
            time: 0,
            raw_code: self.raw_code,
            keysym: self.keysym,
            utf8: self.utf8.clone(),
        }
    }
}

struct KeyRepeatState {
    token: Arc<AtomicU64>,
    active_key: Arc<Mutex<Option<RepeatableKey>>>,
    delay_ms: u64,
    rate_cps: u64,
    pending: Arc<AtomicBool>,
}

impl KeyRepeatState {
    fn new(pending: Arc<AtomicBool>) -> Self {
        Self {
            token: Arc::new(AtomicU64::new(0)),
            active_key: Arc::new(Mutex::new(None)),
            delay_ms: DEFAULT_REPEAT_DELAY_MS,
            rate_cps: DEFAULT_REPEAT_RATE_CPS,
            pending,
        }
    }

    fn start(&self, event: &KeyEvent, conn: &Connection, qh: &QueueHandle<App>) {
        if event.keysym == Keysym::Escape
            || event.keysym == Keysym::Return
            || event.keysym == Keysym::KP_Enter
        {
            self.stop();
            return;
        }

        let token = self.token.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = self.active_key.lock() {
            *guard = Some(RepeatableKey::from(event));
        }
        self.pending.store(false, Ordering::SeqCst);

        if self.rate_cps == 0 {
            return;
        }

        let delay = self.delay_ms;
        let interval_ms = (1000 / self.rate_cps).max(15);
        let active_key = Arc::clone(&self.active_key);
        let pending = Arc::clone(&self.pending);
        let token_arc = Arc::clone(&self.token);
        let conn = conn.clone();
        let qh = qh.clone();

        thread::spawn(move || {
            thread::sleep(Duration::from_millis(delay));

            loop {
                if token_arc.load(Ordering::SeqCst) != token {
                    break;
                }

                let has_key = active_key.lock().map(|g| g.is_some()).unwrap_or(false);
                if !has_key {
                    break;
                }

                pending.store(true, Ordering::SeqCst);
                wake_wayland(&conn, &qh);

                thread::sleep(Duration::from_millis(interval_ms));
            }
        });
    }

    fn stop_code(&self, raw_code: u32) {
        let should_stop = self
            .active_key
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|k| k.raw_code == raw_code))
            .unwrap_or(false);

        if should_stop {
            self.stop();
        }
    }

    fn stop(&self) {
        self.token.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.active_key.lock() {
            *guard = None;
        }
        self.pending.store(false, Ordering::SeqCst);
    }

    fn take_pending_event(&self) -> Option<KeyEvent> {
        if !self.pending.swap(false, Ordering::SeqCst) {
            return None;
        }

        self.active_key
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|k| k.to_event()))
    }
}

struct PaintResult {
    hits: Vec<Hit>,
    text_fields: Vec<ui::TextFieldHit>,
    sliders: Vec<SliderHit>,
    switches: Vec<SwitchHit>,
    scroll_areas: Vec<ui::ScrollHit>,
}

impl PaintResult {
    fn empty() -> Self {
        Self {
            hits: Vec::new(),
            text_fields: Vec::new(),
            sliders: Vec::new(),
            switches: Vec::new(),
            scroll_areas: Vec::new(),
        }
    }
}

struct PointerOutcome {
    dirty: bool,
    click: Option<usize>,
    reorder: Option<(usize, usize)>,
    slider_change: Option<(SliderHit, f32)>,
    switch_change: Option<(SwitchHit, bool)>,
    scroll_delta: Option<(String, f32)>,
}

impl PointerOutcome {
    fn none() -> Self {
        Self {
            dirty: false,
            click: None,
            reorder: None,
            slider_change: None,
            switch_change: None,
            scroll_delta: None,
        }
    }
}

struct Win {
    shell: ShellSurface,
    width: u32,
    height: u32,
    content_height: u32,
    hits: Vec<Hit>,
    text_fields: Vec<ui::TextFieldHit>,
    sliders: Vec<SliderHit>,
    switches: Vec<SwitchHit>,
    scroll_areas: Vec<ui::ScrollHit>,
    focused_text: Option<String>,
    active_slider: Option<usize>,
    hover: Option<usize>,
    pressed: Option<usize>,
    pressed_button: Option<u32>,
    clicked_button: Option<u32>,
    pointer_position: Option<(f64, f64)>,
    press_position: Option<(f64, f64)>,
    dragging: Option<usize>,
    drag_target_slot: Option<usize>,
    drag_slots: Vec<(f32, f32)>,
}

impl Win {
    fn new(shell: ShellSurface, width: u32, height: u32, content_height: u32) -> Self {
        Self {
            shell,
            width,
            height,
            content_height,
            hits: Vec::new(),
            text_fields: Vec::new(),
            sliders: Vec::new(),
            switches: Vec::new(),
            scroll_areas: Vec::new(),
            focused_text: None,
            active_slider: None,
            hover: None,
            pressed: None,
            pressed_button: None,
            clicked_button: None,
            pointer_position: None,
            press_position: None,
            dragging: None,
            drag_target_slot: None,
            drag_slots: Vec::new(),
        }
    }

    fn hit_at(&self, pos: (f64, f64)) -> Option<usize> {
        self.hits.iter().rposition(|hit| hit.contains(pos.0, pos.1))
    }

    fn text_field_at(&self, pos: (f64, f64)) -> Option<String> {
        self.text_fields
            .iter()
            .rfind(|field| field.contains(pos.0, pos.1))
            .map(|field| field.id.clone())
    }

    fn slider_at(&self, pos: (f64, f64)) -> Option<usize> {
        self.sliders
            .iter()
            .rposition(|slider| slider.contains(pos.0, pos.1))
    }

    fn switch_at(&self, pos: (f64, f64)) -> Option<usize> {
        self.switches
            .iter()
            .rposition(|sw| sw.contains(pos.0, pos.1))
    }

    fn scroll_area_at(&self, pos: (f64, f64)) -> Option<&ui::ScrollHit> {
        self.scroll_areas
            .iter()
            .rfind(|area| area.contains(pos.0, pos.1))
    }

    fn set_focus_from_pointer(&mut self, pos: (f64, f64)) -> bool {
        let new_focus = self.text_field_at(pos);

        if self.focused_text != new_focus {
            self.focused_text = new_focus;
            true
        } else {
            false
        }
    }

    fn reset_pointer(&mut self) {
        self.hover = None;
        self.pressed = None;
        self.pressed_button = None;
        self.clicked_button = None;
        self.active_slider = None;
        self.pointer_position = None;
        self.press_position = None;
        self.dragging = None;
        self.drag_target_slot = None;
        self.drag_slots.clear();
    }

    fn capture_drag_slots(&mut self) {
        self.drag_slots = self
            .hits
            .iter()
            .filter(|h| h.drag_index.is_some() && h.w > 0.0)
            .map(|h| (h.x, h.x + h.w))
            .collect();
    }

    fn compute_drag_slot(&self, pointer_x: f32) -> Option<usize> {
        if self.drag_slots.is_empty() {
            return None;
        }

        for (slot, (x0, x1)) in self.drag_slots.iter().enumerate() {
            let mid = (x0 + x1) * 0.5;
            if pointer_x < mid {
                return Some(slot);
            }
        }

        Some(self.drag_slots.len() - 1)
    }
}

struct WindowEntry {
    name: String,
    output_id: Option<ObjectId>,
    output_name: Option<String>,
    cfg: WindowCfg,
    win: Win,
    node: Option<ui::Node>,
    node_cached: bool,
}

struct Popup {
    name: String,
    cfg: PopupCfg,
    node: Option<ui::Node>,
    requested: (u32, u32),
    win: Win,
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,

    shm: Shm,
    pool: SlotPool,

    compositor: CompositorState,
    xdg_shell: XdgShell,
    layer_shell: LayerShell,
    session_lock_state: SessionLockState,
    session_lock: Option<SessionLock>,
    session_locked: bool,
    qh: QueueHandle<App>,

    windows: Vec<WindowEntry>,
    popup: Option<Popup>,

    catcher: Option<LayerSurface>,

    runtime: Runtime,
    battery: BatteryService,
    network: NetworkService,
    bluetooth: BluetoothService,
    brightness: BrightnessService,
    volume: VolumeService,
    datetime: TimeService,
    notifications: NotificationsService,
    system: SystemService,
    lock: LockService,
    last_system_refresh: Instant,

    reload: Arc<AtomicBool>,
    hyprland_dirty: Arc<AtomicBool>,
    brightness_dirty: Arc<AtomicBool>,
    network_dirty: Arc<AtomicBool>,
    bluetooth_dirty: Arc<AtomicBool>,
    volume_dirty: Arc<AtomicBool>,
    notifications_dirty: Arc<AtomicBool>,
    lock_dirty: Arc<AtomicBool>,
    key_repeat: Arc<KeyRepeatState>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,

    keyboard_focus: Option<wl_surface::WlSurface>,
}

fn layer_from(s: &str) -> Layer {
    match s {
        "background" => Layer::Background,
        "bottom" => Layer::Bottom,
        "overlay" => Layer::Overlay,
        _ => Layer::Top,
    }
}

fn anchor_from(s: &str) -> Anchor {
    match s {
        "all" | "fill" | "fullscreen" => {
            Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
        }
        "top" => Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
        "bottom" => Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
        "left" => Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM,
        "right" => Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM,
        "top-left" => Anchor::TOP | Anchor::LEFT,
        "top-right" => Anchor::TOP | Anchor::RIGHT,
        "bottom-left" => Anchor::BOTTOM | Anchor::LEFT,
        "bottom-right" => Anchor::BOTTOM | Anchor::RIGHT,
        "center" | "none" => Anchor::empty(),
        _ => Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
    }
}

fn set_empty_input_region(compositor: &CompositorState, surface: &wl_surface::WlSurface) {
    match Region::new(compositor) {
        Ok(region) => {
            surface.set_input_region(Some(region.wl_region()));
        }
        Err(error) => {
            eprintln!("[revelation:wayland] No se pudo crear la región de entrada: {error}");
        }
    }
}

fn output_name_of(output_state: &OutputState, output: &wl_output::WlOutput) -> Option<String> {
    output_state
        .info(output)
        .and_then(|info| info.name.clone())
}

fn matches_output_cfg(cfg: &WindowCfg, output_name: Option<&str>) -> bool {
    match cfg.output.as_deref() {
        None | Some("") | Some("*") | Some("all") => true,
        Some(target) => output_name.is_some_and(|name| name == target),
    }
}

fn create_lock_window(
    compositor: &CompositorState,
    session_lock: &SessionLock,
    qh: &QueueHandle<App>,
    name: &str,
    cfg: &WindowCfg,
    output: &wl_output::WlOutput,
    output_name: Option<String>,
) -> WindowEntry {
    let surface = compositor.create_surface(qh);
    let lock_surface = session_lock.create_lock_surface(surface, output, qh);

    WindowEntry {
        name: name.to_string(),
        output_id: Some(output.id()),
        output_name,
        cfg: cfg.clone(),
        win: Win::new(ShellSurface::Lock(lock_surface), 0, 0, cfg.height),
        node: None,
        node_cached: false,
    }
}

fn create_window(
    compositor: &CompositorState,
    xdg_shell: &XdgShell,
    layer_shell: &LayerShell,
    qh: &QueueHandle<App>,
    name: &str,
    cfg: &WindowCfg,
    output: Option<(&wl_output::WlOutput, Option<String>)>,
) -> WindowEntry {
    let surface = compositor.create_surface(qh);

    if !cfg.interactive {
        set_empty_input_region(compositor, &surface);
    }

    if cfg.kind == WindowKind::Toplevel {
        let decorations = if cfg.decorations {
            WindowDecorations::RequestServer
        } else {
            WindowDecorations::RequestClient
        };

        let window = xdg_shell.create_window(surface, decorations, qh);
        let app_id = cfg
            .app_id
            .clone()
            .unwrap_or_else(|| format!("revelation-{name}"));
        let title = cfg
            .title
            .clone()
            .unwrap_or_else(|| format!("revelation: {name}"));

        window.set_app_id(app_id);
        window.set_title(title);

        if cfg.width > 0 && cfg.height > 0 {
            window.set_min_size(Some((cfg.width, cfg.height)));
        }

        window.commit();

        let content_height = cfg.height.max(1);
        return WindowEntry {
            name: name.to_string(),
            output_id: None,
            output_name: None,
            cfg: cfg.clone(),
            win: Win::new(ShellSurface::Toplevel(window), 0, 0, content_height),
            node: None,
            node_cached: false,
        };
    }

    let (wl_out, output_id, output_name) = match output {
        Some((out, out_name)) => (Some(out), Some(out.id()), out_name),
        None => (None, None, None),
    };

    let layer = layer_shell.create_layer_surface(
        qh,
        surface,
        layer_from(&cfg.layer),
        Some(format!("revelation:{name}")),
        wl_out,
    );

    layer.set_anchor(anchor_from(&cfg.anchor));
    let content_height = cfg.height;

    layer.set_size(cfg.width, content_height);
    layer.set_exclusive_zone(exclusive_zone(cfg));

    layer.set_keyboard_interactivity(if cfg.interactive {
        KeyboardInteractivity::OnDemand
    } else {
        KeyboardInteractivity::None
    });

    layer.commit();

    WindowEntry {
        name: name.to_string(),
        output_id,
        output_name,
        cfg: cfg.clone(),
        win: Win::new(ShellSurface::Layer(layer), 0, 0, content_height),
        node: None,
        node_cached: false,
    }
}

fn popup_anchor(s: &str) -> Anchor {
    match s {
        "top" => Anchor::TOP,
        "bottom" => Anchor::BOTTOM,
        "left" => Anchor::LEFT,
        "right" => Anchor::RIGHT,
        "top-right" => Anchor::TOP | Anchor::RIGHT,
        "bottom-left" => Anchor::BOTTOM | Anchor::LEFT,
        "bottom-right" => Anchor::BOTTOM | Anchor::RIGHT,
        "center" => Anchor::empty(),
        _ => Anchor::TOP | Anchor::LEFT,
    }
}

fn exclusive_zone(cfg: &WindowCfg) -> i32 {
    if cfg.kind == WindowKind::Toplevel || cfg.kind == WindowKind::Lock {
        return 0;
    }

    if cfg.layer == "background" {
        return -1;
    }

    if !cfg.exclusive {
        return 0;
    }

    let anchor = anchor_from(&cfg.anchor);

    if anchor.contains(Anchor::TOP)
        && anchor.contains(Anchor::BOTTOM)
        && anchor.contains(Anchor::LEFT)
        && anchor.contains(Anchor::RIGHT)
    {
        return 0;
    }

    if anchor.contains(Anchor::TOP) || anchor.contains(Anchor::BOTTOM) {
        cfg.exclusive_height.unwrap_or(cfg.height) as i32
    } else if anchor.contains(Anchor::LEFT) || anchor.contains(Anchor::RIGHT) {
        cfg.exclusive_width.unwrap_or(cfg.width) as i32
    } else {
        0
    }
}

fn popup_margins(
    cfg: &PopupCfg,
    anchor: Anchor,
    attach: Option<Rect4>,
    popup_w: u32,
    window_w: u32,
    window_h: u32,
) -> (i32, i32, i32, i32) {
    let (mut top, mut right, mut bottom, mut left) = cfg.margin;

    if cfg.attach_button {
        if let Some((bx, by, bw, bh)) = attach {
            let (ox, oy) = cfg.offset;

            if anchor.contains(Anchor::TOP) {
                top = (by + bh).round() as i32 + oy;
            }

            if anchor.contains(Anchor::BOTTOM) {
                bottom = (window_h as f32 - by).round() as i32 + oy;
            }

            if anchor.contains(Anchor::LEFT) {
                let mut l = bx.round() as i32 + ox;
                if window_w > 0 && popup_w > 0 {
                    let max_left = (window_w as i32 - popup_w as i32 - 8).max(0);
                    l = l.min(max_left);
                }
                left = l.max(0);
            }

            if anchor.contains(Anchor::RIGHT) {
                let mut r = (window_w as f32 - (bx + bw)).round() as i32 + ox;
                if window_w > 0 && popup_w > 0 {
                    let max_right = (window_w as i32 - popup_w as i32 - 8).max(0);
                    r = r.min(max_right);
                }
                right = r.max(0);
            }
        }
    }

    (top, right, bottom, left)
}

fn natural_size(node: Option<&ui::Node>) -> (u32, u32) {
    match node {
        Some(node) => {
            let (width, height) = ui::measure(node);
            (width.ceil().max(1.0) as u32, height.ceil().max(1.0) as u32)
        }
        None => (1, 1),
    }
}

fn popup_size(cfg: &PopupCfg, node: Option<&ui::Node>) -> (u32, u32) {
    let (nat_w, nat_h) = natural_size(node);
    let w = cfg.width.unwrap_or(nat_w).max(1);
    (w, nat_h)
}

fn spawn_command(cmd: &str) {
    match Command::new("setsid")
        .arg("--")
        .arg("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => {
            eprintln!("[revelation] No pude ejecutar `{cmd}`: {error}");
        }
    }
}

fn run_hit(hit: &Hit, button: u32) {
    if button == BTN_RIGHT {
        if let Some(callback) = &hit.on_right_click {
            if let Err(error) = callback.call::<()>(()) {
                eprintln!("[revelation] Error en on_right_click:\n{error}");
            }
        }

        return;
    }

    if button != BTN_LEFT {
        return;
    }

    if let Some(command) = &hit.command {
        spawn_command(command);
    }

    if let Some(callback) = &hit.on_click {
        if let Err(error) = callback.call::<()>(()) {
            eprintln!("[revelation] Error en on_click:\n{error}");
        }
    }
}

fn run_slider_change(hit: &SliderHit, value: f32) {
    if let Some(callback) = &hit.on_change {
        if let Err(error) = callback.call::<()>(value) {
            eprintln!(
                "[revelation] Error en on_change del slider `{}`:\n{error}",
                hit.id
            );
        }
    }
}

fn run_switch_change(hit: &SwitchHit, checked: bool) {
    if let Some(callback) = &hit.on_change {
        if let Err(error) = callback.call::<()>(checked) {
            eprintln!(
                "[revelation] Error en on_change del switch `{}`:\n{error}",
                hit.id
            );
        }
    }
}

fn wake_wayland(conn: &Connection, qh: &QueueHandle<App>) {
    let _callback = conn.display().sync(qh, ());
    let _ = conn.flush();
}

#[allow(clippy::too_many_arguments)]
fn paint(
    pool: &mut SlotPool,
    surface: &wl_surface::WlSurface,
    node: Option<&ui::Node>,
    width: u32,
    height: u32,
    hover: Option<usize>,
    pressed: Option<usize>,
    focused_text: Option<&str>,
    dragging_hit: Option<usize>,
    drag_pointer_x: Option<f32>,
    drag_target_slot: Option<usize>,
    commit_surface: bool,
) -> PaintResult {
    if width == 0 || height == 0 {
        return PaintResult::empty();
    }

    let Some(mut pixmap) = Pixmap::new(width, height) else {
        eprintln!("[revelation] No se pudo crear el Pixmap.");
        return PaintResult::empty();
    };

    let mut ctx = DrawCtx {
        hover,
        pressed,
        hits: Vec::new(),
        text_fields: Vec::new(),
        sliders: Vec::new(),
        switches: Vec::new(),
        scroll_areas: Vec::new(),
        focused_text: focused_text.map(str::to_string),
        dragging_hit,
        drag_pointer_x,
        drag_target_slot,
        pending_tooltip: None,
    };

    if let Some(node) = node {
        ui::draw_root(node, &mut pixmap, width as f32, height as f32, &mut ctx);
    }

    let stride = width as i32 * 4;

    let (buffer, canvas) = match pool.create_buffer(
        width as i32,
        height as i32,
        stride,
        wl_shm::Format::Argb8888,
    ) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("[revelation] Error creando buffer: {error}");
            return PaintResult {
                hits: ctx.hits,
                text_fields: ctx.text_fields,
                sliders: ctx.sliders,
                switches: ctx.switches,
                scroll_areas: ctx.scroll_areas,
            };
        }
    };

    let src = pixmap.data();
    let mut i = 0usize;
    while i + 3 < canvas.len() && i + 3 < src.len() {
        canvas[i] = src[i + 2];
        canvas[i + 1] = src[i + 1];
        canvas[i + 2] = src[i];
        canvas[i + 3] = src[i + 3];
        i += 4;
    }

    surface.damage_buffer(0, 0, width as i32, height as i32);

    if let Err(error) = buffer.attach_to(surface) {
        eprintln!("[revelation] Error adjuntando buffer: {error}");
        return PaintResult {
            hits: ctx.hits,
            text_fields: ctx.text_fields,
            sliders: ctx.sliders,
            switches: ctx.switches,
            scroll_areas: ctx.scroll_areas,
        };
    }

    if commit_surface {
        surface.commit();
    }

    PaintResult {
        hits: ctx.hits,
        text_fields: ctx.text_fields,
        sliders: ctx.sliders,
        switches: ctx.switches,
        scroll_areas: ctx.scroll_areas,
    }
}

fn handle_pointer(win: &mut Win, event: &PointerEvent) -> PointerOutcome {
    let mut dirty = false;
    let mut click = None;
    let mut reorder = None;
    let mut slider_change = None;
    let mut switch_change = None;
    let mut scroll_delta = None;

    win.clicked_button = None;

    match &event.kind {
        PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
            let position = event.position;
            let prev_x = win.pointer_position.map(|p| p.0);
            win.pointer_position = Some(position);

            if win.pressed_button == Some(BTN_LEFT) {
                if let Some(slider_idx) = win.active_slider {
                    if let Some(slider) = win.sliders.get(slider_idx).cloned() {
                        let val = slider.value_at(position.0);
                        slider_change = Some((slider, val));
                        dirty = true;
                    }
                } else if let Some(pressed_idx) = win.pressed {
                    let is_draggable = win
                        .hits
                        .get(pressed_idx)
                        .and_then(|h| h.drag_index)
                        .is_some();

                    if is_draggable && win.dragging.is_none() {
                        if let Some(start) = win.press_position {
                            let dx = position.0 - start.0;
                            let dy = position.1 - start.1;
                            if dx.hypot(dy) >= DRAG_THRESHOLD {
                                win.dragging = Some(pressed_idx);
                                win.capture_drag_slots();
                                win.drag_target_slot = win.compute_drag_slot(position.0 as f32);
                                dirty = true;
                            }
                        }
                    } else if win.dragging == Some(pressed_idx) {
                        let new_slot = win.compute_drag_slot(position.0 as f32);
                        if new_slot != win.drag_target_slot {
                            win.drag_target_slot = new_slot;
                            dirty = true;
                        } else if prev_x != Some(position.0) {
                            dirty = true;
                        }
                    }
                }
            }

            if win.dragging.is_none() && win.active_slider.is_none() {
                let new_hover = win.hit_at(position);
                if new_hover != win.hover {
                    win.hover = new_hover;
                    dirty = true;
                }
            }
        }

        PointerEventKind::Leave { .. } => {
            if win.pointer_position.is_some()
                || win.hover.is_some()
                || win.pressed.is_some()
                || win.pressed_button.is_some()
                || win.active_slider.is_some()
                || win.dragging.is_some()
            {
                win.reset_pointer();
                dirty = true;
            }
        }

        PointerEventKind::Press { button, .. } if *button == BTN_LEFT || *button == BTN_RIGHT => {
            let button = *button;
            let pos = win.pointer_position.unwrap_or(event.position);
            win.pointer_position = Some(pos);

            if button == BTN_LEFT {
                if let Some(switch_idx) = win.switch_at(pos) {
                    if let Some(sw) = win.switches.get(switch_idx).cloned() {
                        switch_change = Some((sw.clone(), !sw.value));
                    }
                    dirty = true;
                    return PointerOutcome {
                        dirty,
                        click,
                        reorder,
                        slider_change,
                        switch_change,
                        scroll_delta,
                    };
                }

                if let Some(slider_idx) = win.slider_at(pos) {
                    win.active_slider = Some(slider_idx);
                    win.pressed_button = Some(button);
                    if let Some(slider) = win.sliders.get(slider_idx).cloned() {
                        let val = slider.value_at(pos.0);
                        slider_change = Some((slider, val));
                    }
                    dirty = true;
                    return PointerOutcome {
                        dirty,
                        click,
                        reorder,
                        slider_change,
                        switch_change,
                        scroll_delta,
                    };
                }
            }

            if let Some(hover) = win.hit_at(pos) {
                win.pressed = Some(hover);
                win.pressed_button = Some(button);
                if button == BTN_LEFT {
                    win.press_position = win.pointer_position;
                    win.dragging = None;
                    win.drag_target_slot = None;
                    win.drag_slots.clear();
                }
                dirty = true;
            }
        }

        PointerEventKind::Release { button, .. }
            if *button == BTN_LEFT || *button == BTN_RIGHT =>
        {
            let button = *button;
            if win.pressed_button == Some(button) {
                if button == BTN_LEFT && win.active_slider.is_some() {
                    win.active_slider = None;
                    win.pressed_button = None;
                    return PointerOutcome {
                        dirty: true,
                        click: None,
                        reorder: None,
                        slider_change: None,
                        switch_change: None,
                        scroll_delta: None,
                    };
                }

                let dragged = if button == BTN_LEFT {
                    win.dragging.take()
                } else {
                    None
                };
                let target_slot = win.drag_target_slot.take();
                win.drag_slots.clear();
                win.press_position = None;

                if let Some(pressed) = win.pressed.take() {
                    dirty = true;

                    if let Some(drag_hit_idx) = dragged {
                        if let (Some(from_app), Some(to_slot)) = (
                            win.hits.get(drag_hit_idx).and_then(|h| h.drag_index),
                            target_slot,
                        ) {
                            let mut to_app = to_slot + 1;
                            if let Some(px) = win.pointer_position.map(|p| p.0 as f32) {
                                if let Some(&(x0, x1)) = win.drag_slots.get(to_slot) {
                                    let mid = (x0 + x1) * 0.5;
                                    if px >= mid && to_app < win.drag_slots.len() {
                                        to_app += 1;
                                    }
                                }
                            }
                            if from_app != to_app {
                                reorder = Some((from_app, to_app));
                            }
                        }
                    } else if win.hover == Some(pressed) {
                        click = Some(pressed);
                        win.clicked_button = Some(button);
                    }
                }

                win.pressed_button = None;
            }
        }

        PointerEventKind::Axis { vertical, .. } => {
            let pos = win.pointer_position.unwrap_or(event.position);
            win.pointer_position = Some(pos);

            if let Some(area) = win.scroll_area_at(pos) {
                let delta_y = if vertical.absolute.abs() > 0.0 {
                    vertical.absolute as f32
                } else if vertical.discrete != 0 {
                    (vertical.discrete as f32) * SCROLL_STEP_PX
                } else {
                    0.0
                };

                if delta_y.abs() > f32::EPSILON {
                    scroll_delta = Some((area.id.clone(), delta_y));
                }
            }
        }

        _ => {}
    }

    PointerOutcome {
        dirty,
        click,
        reorder,
        slider_change,
        switch_change,
        scroll_delta,
    }
}

pub fn run() {
    let conn = Connection::connect_to_env().expect("¿Estás dentro de una sesión Wayland?");

    let (globals, mut event_queue) = registry_queue_init(&conn).unwrap();
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).unwrap();
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("No se encontró xdg-shell");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("No se encontró wlr-layer-shell");
    let session_lock_state = SessionLockState::new(&globals, &qh);
    let shm = Shm::bind(&globals, &qh).unwrap();

    let battery = BatteryService::start();
    let network = NetworkService::start();
    let bluetooth = BluetoothService::start();
    let brightness = BrightnessService::start();
    let volume = VolumeService::start();
    let datetime = TimeService::start();
    let notifications = NotificationsService::start();
    let system = SystemService::start();
    let lock = LockService::start();

    let runtime = Runtime::load(
        &battery,
        &network,
        &bluetooth,
        &brightness,
        &volume,
        &datetime,
        &notifications,
        &system,
        &lock,
    );

    let output_state = OutputState::new(&globals, &qh);
    let mut windows = Vec::new();

    let outputs: Vec<wl_output::WlOutput> = output_state.outputs().collect();
    for spec in runtime.windows() {
        if spec.cfg.kind == WindowKind::Lock
            || spec.name == "notificationsPopup"
            || spec.name == "launcher"
            || !spec.cfg.open
        {
            continue;
        }
        if spec.cfg.kind == WindowKind::Toplevel {
            windows.push(create_window(
                &compositor,
                &xdg_shell,
                &layer_shell,
                &qh,
                &spec.name,
                &spec.cfg,
                None,
            ));
        } else if outputs.is_empty() {
            windows.push(create_window(
                &compositor,
                &xdg_shell,
                &layer_shell,
                &qh,
                &spec.name,
                &spec.cfg,
                None,
            ));
        } else {
            for out in &outputs {
                let name = output_name_of(&output_state, out);
                if matches_output_cfg(&spec.cfg, name.as_deref()) {
                    windows.push(create_window(
                        &compositor,
                        &xdg_shell,
                        &layer_shell,
                        &qh,
                        &spec.name,
                        &spec.cfg,
                        Some((out, name)),
                    ));
                }
            }
        }
    }

    for spec in runtime.windows() {
        let is_open = windows.iter().any(|entry| entry.name == spec.name);
        runtime.set_window_open(&spec.name, is_open);
    }

    let pool = SlotPool::new(1920 * 1080 * 4, &shm).unwrap();

    let reload = Arc::new(AtomicBool::new(false));
    let hyprland_dirty = Arc::new(AtomicBool::new(false));
    let brightness_dirty = Arc::new(AtomicBool::new(false));
    let network_dirty = Arc::new(AtomicBool::new(false));
    let bluetooth_dirty = Arc::new(AtomicBool::new(false));
    let volume_dirty = Arc::new(AtomicBool::new(false));
    let notifications_dirty = Arc::new(AtomicBool::new(false));
    let lock_dirty = Arc::new(AtomicBool::new(false));
    let repeat_pending = Arc::new(AtomicBool::new(false));
    let key_repeat = Arc::new(KeyRepeatState::new(repeat_pending.clone()));

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state,
        shm,
        pool,
        compositor,
        xdg_shell,
        layer_shell,
        session_lock_state,
        session_lock: None,
        session_locked: false,
        qh: qh.clone(),
        windows,
        popup: None,
        catcher: None,
        runtime,
        battery,
        network,
        bluetooth,
        brightness,
        volume,
        datetime,
        notifications,
        system,
        lock,
        last_system_refresh: Instant::now(),
        reload: reload.clone(),
        hyprland_dirty: hyprland_dirty.clone(),
        brightness_dirty: brightness_dirty.clone(),
        network_dirty: network_dirty.clone(),
        bluetooth_dirty: bluetooth_dirty.clone(),
        volume_dirty: volume_dirty.clone(),
        notifications_dirty: notifications_dirty.clone(),
        lock_dirty: lock_dirty.clone(),
        key_repeat: key_repeat.clone(),
        pointer: None,
        keyboard: None,
        keyboard_focus: None,
    };

    let conn_config = conn.clone();
    let qh_config = qh.clone();
    let reload_config = reload.clone();

    std::thread::spawn(move || {
        config::watch(move || {
            if !reload_config.swap(true, Ordering::SeqCst) {
                wake_wayland(&conn_config, &qh_config);
            }
        });
    });

    let conn_hyprland = conn.clone();
    let qh_hyprland = qh.clone();
    let hyprland_dirty_listener = hyprland_dirty.clone();

    hyprland::events::spawn(move || {
        if !hyprland_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_hyprland, &qh_hyprland);
        }
    });

    let conn_brightness = conn.clone();
    let qh_brightness = qh.clone();
    let brightness_dirty_listener = brightness_dirty.clone();

    app.brightness.set_on_change(move || {
        if !brightness_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_brightness, &qh_brightness);
        }
    });

    let conn_network = conn.clone();
    let qh_network = qh.clone();
    let network_dirty_listener = network_dirty.clone();

    app.network.set_on_change(move || {
        if !network_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_network, &qh_network);
        }
    });

    let conn_bluetooth = conn.clone();
    let qh_bluetooth = qh.clone();
    let bluetooth_dirty_listener = bluetooth_dirty.clone();

    app.bluetooth.set_on_change(move || {
        if !bluetooth_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_bluetooth, &qh_bluetooth);
        }
    });

    let conn_volume = conn.clone();
    let qh_volume = qh.clone();
    let volume_dirty_listener = volume_dirty.clone();

    app.volume.set_on_change(move || {
        if !volume_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_volume, &qh_volume);
        }
    });

    let conn_notifications = conn.clone();
    let qh_notifications = qh.clone();
    let notifications_dirty_listener = notifications_dirty.clone();

    app.notifications.set_on_change(move || {
        if !notifications_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_notifications, &qh_notifications);
        }
    });

    let conn_lock = conn.clone();
    let qh_lock = qh.clone();
    let lock_dirty_listener = lock_dirty.clone();

    app.lock.set_on_change(move || {
        if !lock_dirty_listener.swap(true, Ordering::SeqCst) {
            wake_wayland(&conn_lock, &qh_lock);
        }
    });

    if app.lock.snapshot().locked {
        app.engage_session_lock();
    }

    loop {
        if let Err(error) = event_queue.blocking_dispatch(&mut app) {
            eprintln!("[revelation:wayland] Error en event loop: {error}");
            break;
        }
    }
}

enum KeyAction {
    Close,
    Next,
    Prev,
    First,
    Last,
    Activate,
    None,
}

fn key_action(key: Keysym) -> KeyAction {
    if key == Keysym::Escape {
        KeyAction::Close
    } else if key == Keysym::Down || key == Keysym::KP_Down || key == Keysym::Tab {
        KeyAction::Next
    } else if key == Keysym::Up || key == Keysym::KP_Up || key == Keysym::ISO_Left_Tab {
        KeyAction::Prev
    } else if key == Keysym::Home {
        KeyAction::First
    } else if key == Keysym::End {
        KeyAction::Last
    } else if key == Keysym::Return || key == Keysym::KP_Enter {
        KeyAction::Activate
    } else {
        KeyAction::None
    }
}

fn key_to_string(key: Keysym, utf8: Option<&str>) -> String {
    let name = match key {
        Keysym::Escape => Some("Escape"),
        Keysym::Left => Some("Left"),
        Keysym::Right => Some("Right"),
        Keysym::Up => Some("Up"),
        Keysym::Down => Some("Down"),
        Keysym::Home => Some("Home"),
        Keysym::End => Some("End"),
        Keysym::Page_Up => Some("PageUp"),
        Keysym::Page_Down => Some("PageDown"),
        Keysym::Return => Some("Return"),
        Keysym::KP_Enter => Some("KP_Enter"),
        Keysym::Tab => Some("Tab"),
        Keysym::ISO_Left_Tab => Some("ISO_Left_Tab"),
        Keysym::BackSpace => Some("BackSpace"),
        Keysym::Delete => Some("Delete"),
        Keysym::Insert => Some("Insert"),
        Keysym::space => Some("space"),
        Keysym::KP_Left => Some("KP_Left"),
        Keysym::KP_Right => Some("KP_Right"),
        Keysym::KP_Up => Some("KP_Up"),
        Keysym::KP_Down => Some("KP_Down"),
        Keysym::F1 => Some("F1"),
        Keysym::F2 => Some("F2"),
        Keysym::F3 => Some("F3"),
        Keysym::F4 => Some("F4"),
        Keysym::F5 => Some("F5"),
        Keysym::F6 => Some("F6"),
        Keysym::F7 => Some("F7"),
        Keysym::F8 => Some("F8"),
        Keysym::F9 => Some("F9"),
        Keysym::F10 => Some("F10"),
        Keysym::F11 => Some("F11"),
        Keysym::F12 => Some("F12"),
        _ => None,
    };

    if let Some(name) = name {
        return name.to_string();
    }

    if let Some(text) = utf8 {
        if !text.is_empty() {
            return text.to_string();
        }
    }

    format!("{key:?}")
}

enum Target {
    Window(usize),
    Popup,
    Catcher,
    Other,
}

impl App {
    fn destroy_window_entry(entry: WindowEntry) {
        entry.win.shell.destroy();
    }

    fn engage_session_lock(&mut self) {
        if self.session_lock.is_some() {
            return;
        }

        let Some((lock_name, lock_cfg)) = self
            .runtime
            .windows()
            .iter()
            .find(|spec| spec.cfg.kind == WindowKind::Lock)
            .map(|spec| (spec.name.clone(), spec.cfg.clone()))
        else {
            eprintln!("[revelation:lock] No hay ninguna ventana configurada con `kind = \"lock\"`.");
            return;
        };

        self.close_popup();

        match self.session_lock_state.lock(&self.qh) {
            Ok(session_lock) => {
                let outputs: Vec<wl_output::WlOutput> = self.output_state.outputs().collect();

                for out in &outputs {
                    let out_name = output_name_of(&self.output_state, out);
                    if matches_output_cfg(&lock_cfg, out_name.as_deref()) {
                        let entry = create_lock_window(
                            &self.compositor,
                            &session_lock,
                            &self.qh,
                            &lock_name,
                            &lock_cfg,
                            out,
                            out_name,
                        );
                        self.windows.push(entry);
                    }
                }

                self.session_lock = Some(session_lock);
                self.session_locked = false;
                self.runtime.set_window_open(&lock_name, true);
            }
            Err(error) => {
                eprintln!("[revelation:lock] No se pudo adquirir ext-session-lock-v1: {error}");
            }
        }
    }

    fn release_session_lock(&mut self) {
        let mut lock_names = Vec::new();
        let mut kept = Vec::with_capacity(self.windows.len());

        for entry in self.windows.drain(..) {
            if entry.cfg.kind == WindowKind::Lock {
                if !lock_names.contains(&entry.name) {
                    lock_names.push(entry.name.clone());
                }
                let surface = entry.win.shell.wl_surface();
                if self
                    .keyboard_focus
                    .as_ref()
                    .is_some_and(|focused| focused == surface)
                {
                    self.keyboard_focus = None;
                }
                Self::destroy_window_entry(entry);
            } else {
                kept.push(entry);
            }
        }
        self.windows = kept;

        if let Some(session_lock) = self.session_lock.take() {
            session_lock.unlock();
        }
        self.session_locked = false;
        self.key_repeat.stop();

        for name in lock_names {
            self.runtime.set_window_open(&name, false);
        }
    }

    fn ensure_windows_for_output(&mut self, output: &wl_output::WlOutput) {
        let out_id = output.id();
        let out_name = output_name_of(&self.output_state, output);

        if let Some(ref session_lock) = self.session_lock {
            let lock_specs: Vec<(String, WindowCfg)> = self
                .runtime
                .windows()
                .iter()
                .filter(|spec| spec.cfg.kind == WindowKind::Lock)
                .filter(|spec| matches_output_cfg(&spec.cfg, out_name.as_deref()))
                .filter(|spec| {
                    !self.windows.iter().any(|entry| {
                        entry.name == spec.name && entry.output_id.as_ref() == Some(&out_id)
                    })
                })
                .map(|spec| (spec.name.clone(), spec.cfg.clone()))
                .collect();

            for (name, cfg) in lock_specs {
                let entry = create_lock_window(
                    &self.compositor,
                    session_lock,
                    &self.qh,
                    &name,
                    &cfg,
                    output,
                    out_name.clone(),
                );
                self.runtime.set_window_open(&entry.name, true);
                self.windows.push(entry);
            }
        }

        let specs: Vec<(String, WindowCfg)> = self
            .runtime
            .windows()
            .iter()
            .filter(|spec| spec.cfg.kind == WindowKind::Layer)
            .filter(|spec| {
                spec.cfg.open && spec.name != "notificationsPopup" && spec.name != "launcher"
            })
            .filter(|spec| matches_output_cfg(&spec.cfg, out_name.as_deref()))
            .filter(|spec| {
                self.windows
                    .iter()
                    .any(|entry| entry.name == spec.name && entry.output_id.is_none())
                    || !self
                        .windows
                        .iter()
                        .any(|entry| entry.name == spec.name && entry.output_id.as_ref() == Some(&out_id))
            })
            .map(|spec| (spec.name.clone(), spec.cfg.clone()))
            .collect();

        let mut kept = Vec::with_capacity(self.windows.len());
        for entry in self.windows.drain(..) {
            if entry.cfg.kind != WindowKind::Layer || entry.output_id.is_some() {
                kept.push(entry);
            } else {
                Self::destroy_window_entry(entry);
            }
        }
        self.windows = kept;

        for (name, cfg) in specs {
            let entry = create_window(
                &self.compositor,
                &self.xdg_shell,
                &self.layer_shell,
                &self.qh,
                &name,
                &cfg,
                Some((output, out_name.clone())),
            );
            self.runtime.set_window_open(&entry.name, true);
            self.windows.push(entry);
        }
    }

    fn draw_window(&mut self, index: usize) {
        let (
            name,
            output_name,
            is_dock,
            width,
            height,
            dragging_hit,
            drag_pointer_x,
            drag_target_slot,
            needs_dock_cache,
        ) = {
            let Some(entry) = self.windows.get(index) else {
                return;
            };

            let name = entry.name.clone();
            let output_name = entry.output_name.clone();
            let is_dock = name == "dock";
            let (width, height) = (entry.win.width, entry.win.height);

            if width == 0 || height == 0 {
                return;
            }

            let drag_pointer_x = if is_dock && entry.win.dragging.is_some() {
                entry.win.pointer_position.map(|pos| pos.0 as f32)
            } else {
                None
            };
            let dragging_hit = if is_dock { entry.win.dragging } else { None };
            let drag_target_slot = if is_dock { entry.win.drag_target_slot } else { None };
            let needs_dock_cache = is_dock && !entry.node_cached;

            (
                name,
                output_name,
                is_dock,
                width,
                height,
                dragging_hit,
                drag_pointer_x,
                drag_target_slot,
                needs_dock_cache,
            )
        };

        let transient_node = if is_dock {
            None
        } else {
            self.runtime.render_window(&name, output_name.as_deref())
        };

        if needs_dock_cache {
            let node = self.runtime.render_window(&name, output_name.as_deref());
            if let Some(entry) = self.windows.get_mut(index) {
                entry.node = node;
                entry.node_cached = true;
            }
        }

        let result = {
            let entry = &self.windows[index];
            let node = if is_dock {
                entry.node.as_ref()
            } else {
                transient_node.as_ref()
            };

            paint(
                &mut self.pool,
                entry.win.shell.wl_surface(),
                node,
                width,
                height,
                entry.win.hover,
                entry.win.pressed,
                entry.win.focused_text.as_deref(),
                dragging_hit,
                drag_pointer_x,
                drag_target_slot,
                true,
            )
        };

        if let Some(entry) = self.windows.get_mut(index) {
            entry.win.hits = result.hits;
            entry.win.text_fields = result.text_fields;
            entry.win.sliders = result.sliders;
            entry.win.switches = result.switches;
            entry.win.scroll_areas = result.scroll_areas;
        }
    }

    fn invalidate_dock(&mut self) {
        for entry in self.windows.iter_mut().filter(|entry| entry.name == "dock") {
            entry.node = None;
            entry.node_cached = false;
        }
    }

    fn draw_windows(&mut self) {
        for index in 0..self.windows.len() {
            self.draw_window(index);
        }
    }

    fn open_window(&mut self, name: &str) {
        let Some(spec_kind) = self
            .runtime
            .windows()
            .iter()
            .find(|spec| spec.name == name)
            .map(|spec| spec.cfg.kind)
        else {
            eprintln!("[revelation] No existe una ventana llamada `{name}`.");
            return;
        };

        if spec_kind == WindowKind::Lock {
            if !self.lock.snapshot().locked {
                self.lock.lock();
            }
            self.engage_session_lock();
            return;
        }

        if self.windows.iter().any(|entry| entry.name == name) {
            self.runtime.set_window_open(name, true);
            for index in 0..self.windows.len() {
                if self.windows[index].name == name {
                    self.draw_window(index);
                }
            }
            return;
        }

        let Some(spec) = self.runtime.windows().iter().find(|spec| spec.name == name) else {
            return;
        };

        let mut added = Vec::new();

        if spec.cfg.kind == WindowKind::Toplevel {
            added.push(create_window(
                &self.compositor,
                &self.xdg_shell,
                &self.layer_shell,
                &self.qh,
                &spec.name,
                &spec.cfg,
                None,
            ));
        } else {
            let outputs: Vec<wl_output::WlOutput> = self.output_state.outputs().collect();

            if outputs.is_empty() {
                added.push(create_window(
                    &self.compositor,
                    &self.xdg_shell,
                    &self.layer_shell,
                    &self.qh,
                    &spec.name,
                    &spec.cfg,
                    None,
                ));
            } else {
                for out in &outputs {
                    let out_name = output_name_of(&self.output_state, out);
                    if matches_output_cfg(&spec.cfg, out_name.as_deref()) {
                        added.push(create_window(
                            &self.compositor,
                            &self.xdg_shell,
                            &self.layer_shell,
                            &self.qh,
                            &spec.name,
                            &spec.cfg,
                            Some((out, out_name)),
                        ));
                    }
                }
            }
        }

        for entry in added {
            let index = self.windows.len();
            self.windows.push(entry);
            self.draw_window(index);
        }
        self.runtime.set_window_open(name, true);
    }

    fn close_window(&mut self, name: &str) {
        let is_lock = self
            .windows
            .iter()
            .any(|entry| entry.name == name && entry.cfg.kind == WindowKind::Lock);

        if is_lock {
            self.release_session_lock();
            return;
        }

        let removed: Vec<WindowEntry> = {
            let mut kept = Vec::with_capacity(self.windows.len());
            let mut out = Vec::new();
            for entry in self.windows.drain(..) {
                if entry.name == name {
                    out.push(entry);
                } else {
                    kept.push(entry);
                }
            }
            self.windows = kept;
            out
        };

        if removed.is_empty() {
            self.runtime.set_window_open(name, false);
            return;
        }

        for entry in removed {
            let surface = entry.win.shell.wl_surface();
            if self
                .keyboard_focus
                .as_ref()
                .is_some_and(|focused| focused == surface)
            {
                self.keyboard_focus = None;
            }
            Self::destroy_window_entry(entry);
        }

        self.key_repeat.stop();
        self.runtime.set_window_open(name, false);
    }

    fn process_window_requests(&mut self) {
        let requests = self.runtime.take_window_requests();
        for request in requests {
            match request {
                WindowRequest::Open(name) => self.open_window(&name),
                WindowRequest::Close(name) => self.close_window(&name),
                WindowRequest::Toggle(name) => {
                    let is_open = self.windows.iter().any(|entry| entry.name == name);
                    if is_open {
                        self.close_window(&name);
                    } else {
                        self.open_window(&name);
                    }
                }
            }
        }
    }

    fn sync_windows(&mut self, open_windows: &[String]) {
        let mut old = std::mem::take(&mut self.windows);
        let outputs: Vec<wl_output::WlOutput> = self.output_state.outputs().collect();

        for name in open_windows {
            let Some(spec) = self
                .runtime
                .windows()
                .iter()
                .find(|spec| spec.name == *name)
            else {
                continue;
            };

            if spec.cfg.kind == WindowKind::Lock {
                // Mantiene las superficies ext-session-lock activas durante hot-reload.
                let mut moved = false;
                let mut remaining = Vec::with_capacity(old.len());
                for mut e in old.drain(..) {
                    if e.name == spec.name && e.cfg.kind == WindowKind::Lock {
                        e.cfg = spec.cfg.clone();
                        e.win.reset_pointer();
                        e.node = None;
                        e.node_cached = false;
                        self.windows.push(e);
                        moved = true;
                    } else {
                        remaining.push(e);
                    }
                }
                old = remaining;
                if moved {
                    self.runtime.set_window_open(&spec.name, true);
                }
                continue;
            }

            if spec.cfg.kind == WindowKind::Toplevel {
                let entry = match old.iter().position(|e| e.name == spec.name) {
                    Some(index) => {
                        let mut e = old.remove(index);
                        e.cfg = spec.cfg.clone();
                        e.win.content_height = spec.cfg.height.max(1);
                        if let ShellSurface::Toplevel(ref win) = e.win.shell {
                            if let Some(title) = &spec.cfg.title {
                                win.set_title(title);
                            }
                            if let Some(app_id) = &spec.cfg.app_id {
                                win.set_app_id(app_id);
                            }
                        }
                        e.win.shell.commit();
                        e.win.reset_pointer();
                        e.node = None;
                        e.node_cached = false;
                        e
                    }
                    None => create_window(
                        &self.compositor,
                        &self.xdg_shell,
                        &self.layer_shell,
                        &self.qh,
                        &spec.name,
                        &spec.cfg,
                        None,
                    ),
                };
                self.windows.push(entry);
            } else if outputs.is_empty() {
                let entry = match old
                    .iter()
                    .position(|e| e.name == spec.name && e.output_id.is_none())
                {
                    Some(index) => {
                        let mut e = old.remove(index);
                        e.cfg = spec.cfg.clone();
                        e.win.content_height = spec.cfg.height;
                        if let ShellSurface::Layer(ref layer) = e.win.shell {
                            layer.set_anchor(anchor_from(&spec.cfg.anchor));
                            layer.set_size(spec.cfg.width, spec.cfg.height);
                            layer.set_exclusive_zone(exclusive_zone(&spec.cfg));
                        }
                        e.win.shell.commit();
                        e.win.reset_pointer();
                        e.node = None;
                        e.node_cached = false;
                        e
                    }
                    None => create_window(
                        &self.compositor,
                        &self.xdg_shell,
                        &self.layer_shell,
                        &self.qh,
                        &spec.name,
                        &spec.cfg,
                        None,
                    ),
                };
                self.windows.push(entry);
            } else {
                for out in &outputs {
                    let out_id = out.id();
                    let out_name = output_name_of(&self.output_state, out);
                    if !matches_output_cfg(&spec.cfg, out_name.as_deref()) {
                        continue;
                    }

                    let existing = old
                        .iter()
                        .position(|e| e.name == spec.name && e.output_id.as_ref() == Some(&out_id));

                    let entry = match existing {
                        Some(index) => {
                            let mut e = old.remove(index);
                            e.output_name = out_name;
                            e.cfg = spec.cfg.clone();
                            e.win.content_height = spec.cfg.height;
                            if let ShellSurface::Layer(ref layer) = e.win.shell {
                                layer.set_anchor(anchor_from(&spec.cfg.anchor));
                                layer.set_size(spec.cfg.width, spec.cfg.height);
                                layer.set_exclusive_zone(exclusive_zone(&spec.cfg));
                            }
                            e.win.shell.commit();
                            e.win.reset_pointer();
                            e.node = None;
                            e.node_cached = false;
                            e
                        }
                        None => create_window(
                            &self.compositor,
                            &self.xdg_shell,
                            &self.layer_shell,
                            &self.qh,
                            &spec.name,
                            &spec.cfg,
                            Some((out, out_name)),
                        ),
                    };
                    self.windows.push(entry);
                }
            }

            self.runtime.set_window_open(&spec.name, true);
        }

        for entry in old {
            Self::destroy_window_entry(entry);
        }

        for spec in self.runtime.windows() {
            if !self.windows.iter().any(|entry| entry.name == spec.name) {
                self.runtime.set_window_open(&spec.name, false);
            }
        }

        if let Some(focused) = self.keyboard_focus.as_ref() {
            let still_exists = self
                .windows
                .iter()
                .any(|entry| entry.win.shell.wl_surface() == focused);

            if !still_exists {
                self.keyboard_focus = None;
            }
        }
    }

    fn sync_lock_session_state(&mut self) {
        let locked = self.lock.snapshot().locked;
        if locked && self.session_lock.is_none() {
            self.engage_session_lock();
        } else if !locked && self.session_lock.is_some() {
            self.release_session_lock();
            self.draw_windows();
        }
        for index in 0..self.windows.len() {
            if self.windows[index].cfg.kind == WindowKind::Lock || self.windows[index].cfg.live {
                self.draw_window(index);
            }
        }
    }

    fn process_pending_updates(&mut self) {
        if let Some(repeat_event) = self.key_repeat.take_pending_event() {
            self.process_key_event(repeat_event, false);
        }

        self.process_window_requests();

        let hyprland_changed = self.hyprland_dirty.swap(false, Ordering::SeqCst);
        let brightness_changed = self.brightness_dirty.swap(false, Ordering::SeqCst);
        let network_changed = self.network_dirty.swap(false, Ordering::SeqCst);
        let bluetooth_changed = self.bluetooth_dirty.swap(false, Ordering::SeqCst);
        let volume_changed = self.volume_dirty.swap(false, Ordering::SeqCst);
        let notifications_changed = self.notifications_dirty.swap(false, Ordering::SeqCst);
        let lock_changed = self.lock_dirty.swap(false, Ordering::SeqCst);

        if lock_changed {
            self.sync_lock_session_state();
        }

        if self.reload.swap(false, Ordering::SeqCst) {
            self.key_repeat.stop();
            self.close_popup();

            let mut open_windows: Vec<String> = self
                .windows
                .iter()
                .map(|entry| entry.name.clone())
                .collect();
            open_windows.sort();
            open_windows.dedup();

            let text_fields = self.runtime.shared_text_field_state();
            let scroll_offsets = self.runtime.shared_scroll_state();

            self.system.refresh();
            self.last_system_refresh = Instant::now();

            self.runtime = Runtime::load_with_state(
                &self.battery,
                &self.network,
                &self.bluetooth,
                &self.brightness,
                &self.volume,
                &self.datetime,
                &self.notifications,
                &self.system,
                &self.lock,
                text_fields,
                scroll_offsets,
            );

            self.sync_windows(&open_windows);
            self.draw_windows();

            eprintln!("[revelation] Configuración recargada.");
            return;
        }

        let now = Instant::now();
        let system_changed = if now.duration_since(self.last_system_refresh) >= SYSTEM_REFRESH_INTERVAL {
            self.system.refresh();
            self.last_system_refresh = now;
            true
        } else {
            false
        };

        if hyprland_changed {
            self.runtime.refresh_hyprland();
            self.invalidate_dock();

            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live || self.windows[index].name == "dock" {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }

        if brightness_changed {
            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }

        if network_changed {
            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }

        if bluetooth_changed {
            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }

        if volume_changed {
            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }

        if notifications_changed && self.session_lock.is_none() {
            let has_toasts = !self.notifications.snapshot().toasts.is_empty();
            if has_toasts {
                self.open_window("notificationsPopup");
            } else {
                self.close_window("notificationsPopup");
            }

            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live || self.windows[index].name == "notificationsPopup" {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }

        if system_changed {
            for index in 0..self.windows.len() {
                if self.windows[index].cfg.live {
                    self.draw_window(index);
                }
            }

            self.refresh_popup();
        }
    }

    fn activate_window(&mut self, window_index: usize, id: usize) {
        let Some(entry) = self.windows.get(window_index) else {
            return;
        };

        let Some(hit) = entry.win.hits.get(id).cloned() else {
            return;
        };

        let size = (entry.win.width, entry.win.height);
        let button = entry.win.clicked_button.unwrap_or(BTN_LEFT);

        run_hit(&hit, button);
        self.invalidate_dock();

        self.process_menu_requests(Some((hit.x, hit.y, hit.w, hit.h)), size);
        self.process_window_requests();
        self.sync_lock_session_state();
    }

    fn focused_text_field(&self) -> Option<(bool, usize, String)> {
        if let Some(popup) = self.popup.as_ref() {
            if let Some(id) = popup.win.focused_text.as_ref() {
                return Some((true, 0, id.clone()));
            }
        }

        self.windows.iter().enumerate().find_map(|(index, entry)| {
            entry
                .win
                .focused_text
                .as_ref()
                .map(|id| (false, index, id.clone()))
        })
    }

    fn edit_focused_text(&mut self, event: &KeyEvent) -> bool {
        let Some((is_popup, index, id)) = self.focused_text_field() else {
            return false;
        };

        let mut value = self.runtime.text_field_value(&id);

        if event.keysym == Keysym::Escape {
            if is_popup {
                if let Some(popup) = self.popup.as_mut() {
                    popup.win.focused_text = None;
                }
                self.draw_popup();
            } else if let Some(entry) = self.windows.get_mut(index) {
                entry.win.focused_text = None;
                self.draw_window(index);
            }
            return true;
        }

        if event.keysym == Keysym::Return || event.keysym == Keysym::KP_Enter {
            if is_popup {
                if let Some(popup) = self.popup.as_mut() {
                    popup.win.focused_text = None;
                }
                self.draw_popup();
            } else if let Some(entry) = self.windows.get_mut(index) {
                entry.win.focused_text = None;
                self.draw_window(index);
            }
            return true;
        }

        let mut changed = false;

        if event.keysym == Keysym::BackSpace || event.keysym == Keysym::Delete {
            if value.pop().is_some() {
                changed = true;
            }
        } else if let Some(text) = event.utf8.as_deref() {
            if !text.is_empty() && !text.chars().any(char::is_control) {
                value.push_str(text);
                changed = true;
            }
        }

        if changed {
            self.runtime.set_text_field_value(&id, value);

            if is_popup {
                self.refresh_popup();
            } else {
                if self.windows.get(index).is_some_and(|entry| entry.name == "dock") {
                    self.invalidate_dock();
                }
                self.draw_window(index);
            }
        }

        true
    }

    fn process_menu_requests(&mut self, attach: Option<Rect4>, origin_size: (u32, u32)) {
        for request in self.runtime.take_menu_requests() {
            match request {
                MenuRequest::Open(name) => {
                    if self.session_lock.is_none() {
                        self.open_popup(&name, attach, origin_size);
                    }
                }
                MenuRequest::Close => self.close_popup(),
                MenuRequest::Toggle(name) => {
                    let is_open = self.popup.as_ref().is_some_and(|popup| popup.name == name);
                    if is_open {
                        self.close_popup();
                    } else if self.session_lock.is_none() {
                        self.open_popup(&name, attach, origin_size);
                    }
                }
            }
        }
    }

    fn open_popup(&mut self, name: &str, attach: Option<Rect4>, origin_size: (u32, u32)) {
        if self.session_lock.is_some() {
            return;
        }

        if self.popup.as_ref().is_some_and(|popup| popup.name == name) {
            return;
        }

        self.close_popup();

        let Some(cfg) = self.runtime.popup_cfg(name) else {
            eprintln!("[revelation] No existe un menú llamado `{name}`.");
            return;
        };

        let node = self.runtime.render_popup(name);
        let (target_width, target_height) = popup_size(&cfg, node.as_ref());

        let catcher_surface = self.compositor.create_surface(&self.qh);
        let catcher = self.layer_shell.create_layer_surface(
            &self.qh,
            catcher_surface,
            Layer::Top,
            Some("revelation:catcher"),
            None,
        );

        catcher.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        catcher.set_exclusive_zone(-1);
        catcher.set_size(0, 0);
        catcher.set_keyboard_interactivity(KeyboardInteractivity::None);
        catcher.commit();

        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            layer_from(&cfg.layer),
            Some(format!("revelation:popup:{name}")),
            None,
        );

        let anchor = popup_anchor(&cfg.anchor);
        let (top, right, bottom, left) = popup_margins(
            &cfg,
            anchor,
            attach,
            target_width,
            origin_size.0,
            origin_size.1,
        );

        layer.set_anchor(anchor);
        layer.set_margin(top, right, bottom, left);
        layer.set_exclusive_zone(-1);

        layer.set_keyboard_interactivity(if cfg.keyboard {
            KeyboardInteractivity::OnDemand
        } else {
            KeyboardInteractivity::None
        });

        layer.set_size(target_width, target_height);
        layer.commit();

        self.catcher = Some(catcher);

        self.popup = Some(Popup {
            name: name.to_string(),
            cfg,
            node,
            requested: (target_width, target_height),
            win: Win::new(ShellSurface::Layer(layer), 0, 0, target_height),
        });

        self.runtime.set_open_menu(Some(name.to_string()));
    }

    fn close_popup(&mut self) {
        if let Some(popup) = self.popup.as_ref() {
            let popup_surface = popup.win.shell.wl_surface();
            if self
                .keyboard_focus
                .as_ref()
                .is_some_and(|focused| focused == popup_surface)
            {
                self.keyboard_focus = None;
            }
        }

        self.popup = None;
        self.catcher = None;
        self.runtime.set_open_menu(None);
    }

    fn draw_popup(&mut self) {
        let Some(popup) = self.popup.as_mut() else {
            return;
        };

        if popup.win.width == 0 || popup.win.height == 0 {
            return;
        }

        let (width, height) = (popup.win.width, popup.win.height);

        let result = paint(
            &mut self.pool,
            popup.win.shell.wl_surface(),
            popup.node.as_ref(),
            width,
            height,
            popup.win.hover,
            popup.win.pressed,
            popup.win.focused_text.as_deref(),
            None,
            None,
            None,
            true,
        );

        popup.win.hits = result.hits;
        popup.win.text_fields = result.text_fields;
        popup.win.sliders = result.sliders;
        popup.win.switches = result.switches;
        popup.win.scroll_areas = result.scroll_areas;
    }

    fn refresh_popup(&mut self) {
        let Some(name) = self.popup.as_ref().map(|popup| popup.name.clone()) else {
            return;
        };

        let node = self.runtime.render_popup(&name);
        let target = {
            let Some(popup) = self.popup.as_ref() else {
                return;
            };
            popup_size(&popup.cfg, node.as_ref())
        };

        let resize = {
            let Some(popup) = self.popup.as_mut() else {
                return;
            };

            popup.node = node;

            if target != popup.requested {
                popup.requested = target;
                if let ShellSurface::Layer(ref layer) = popup.win.shell {
                    layer.set_size(target.0, target.1);
                    layer.commit();
                }
                true
            } else {
                false
            }
        };

        if !resize {
            self.draw_popup();
        }
    }

    fn activate_popup(&mut self, id: usize) {
        let Some(popup) = self.popup.as_ref() else {
            return;
        };

        let name = popup.name.clone();
        let close = popup.cfg.close_on_select;

        let Some(hit) = popup.win.hits.get(id).cloned() else {
            return;
        };

        let button = popup.win.clicked_button.unwrap_or(BTN_LEFT);
        run_hit(&hit, button);

        self.process_menu_requests(None, (0, 0));
        self.process_window_requests();
        self.sync_lock_session_state();

        let still_open = self.popup.as_ref().is_some_and(|popup| popup.name == name);

        if close && still_open {
            self.close_popup();
        } else if still_open {
            self.refresh_popup();
        }
    }

    fn dispatch_window_key(&mut self, key: &str) -> bool {
        let Some(surface) = self.keyboard_focus.as_ref() else {
            return false;
        };

        let Some(name) = self
            .windows
            .iter()
            .find(|entry| entry.win.shell.wl_surface() == surface)
            .map(|entry| entry.name.clone())
        else {
            return false;
        };

        let handled = self.runtime.handle_window_key(&name, key);

        if handled {
            self.process_window_requests();
            self.sync_lock_session_state();
            self.invalidate_dock();

            for index in 0..self.windows.len() {
                if self.windows[index].name == name {
                    self.draw_window(index);
                }
            }
        }

        handled
    }

    fn process_key_event(&mut self, event: KeyEvent, is_initial_press: bool) {
        let is_backspace_or_delete =
            event.keysym == Keysym::BackSpace || event.keysym == Keysym::Delete;

        if self.focused_text_field().is_some() {
            let is_text_input = event
                .utf8
                .as_deref()
                .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control));

            if (is_backspace_or_delete || is_text_input) && self.edit_focused_text(&event) {
                return;
            }
        }

        let key_name = key_to_string(event.keysym, event.utf8.as_deref());
        let callback_registered = self.dispatch_window_key(&key_name);

        if callback_registered {
            if is_initial_press {
                self.key_repeat.stop();
            }
            return;
        }

        if self.edit_focused_text(&event) {
            return;
        }

        if is_initial_press {
            self.on_key(event.keysym);
        }
    }

    fn on_key(&mut self, key: Keysym) {
        if self.popup.is_none() {
            return;
        }

        match key_action(key) {
            KeyAction::None => {}

            KeyAction::Close => {
                self.close_popup();
                self.draw_windows();
            }

            KeyAction::Activate => {
                let id = self.popup.as_ref().and_then(|popup| popup.win.hover);

                if let Some(id) = id {
                    self.activate_popup(id);
                    self.draw_windows();
                    self.draw_popup();
                }
            }

            action => {
                if let Some(popup) = self.popup.as_mut() {
                    let count = popup.win.hits.len();

                    if count > 0 {
                        let current = popup.win.hover;

                        let next = match (action, current) {
                            (KeyAction::Next, None) => 0,
                            (KeyAction::Next, Some(index)) => (index + 1) % count,
                            (KeyAction::Prev, None) => count - 1,
                            (KeyAction::Prev, Some(index)) => (index + count - 1) % count,
                            (KeyAction::First, _) => 0,
                            (KeyAction::Last, _) => count - 1,
                            (_, current) => current.unwrap_or(0),
                        };

                        popup.win.hover = Some(next);
                    }
                }

                self.draw_popup();
            }
        }
    }

    fn target_of(&self, surface: &wl_surface::WlSurface) -> Target {
        if let Some(index) = self
            .windows
            .iter()
            .position(|entry| entry.win.shell.wl_surface() == surface)
        {
            Target::Window(index)
        } else if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.win.shell.wl_surface() == surface)
        {
            Target::Popup
        } else if self
            .catcher
            .as_ref()
            .is_some_and(|catcher| catcher.wl_surface() == surface)
        {
            Target::Catcher
        } else {
            Target::Other
        }
    }
}

impl SessionLockHandler for App {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        self.session_locked = true;
    }

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        self.session_lock = None;
        self.session_locked = false;

        let mut lock_names = Vec::new();
        let mut kept = Vec::with_capacity(self.windows.len());
        for entry in self.windows.drain(..) {
            if entry.cfg.kind == WindowKind::Lock {
                if !lock_names.contains(&entry.name) {
                    lock_names.push(entry.name.clone());
                }
                Self::destroy_window_entry(entry);
            } else {
                kept.push(entry);
            }
        }
        self.windows = kept;

        for name in lock_names {
            self.runtime.set_window_open(&name, false);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        lock_surface: SessionLockSurface,
        configure: SessionLockSurfaceConfigure,
        _: u32,
    ) {
        let surface = lock_surface.wl_surface();
        let Some(index) = self
            .windows
            .iter()
            .position(|entry| entry.win.shell.wl_surface() == surface)
        else {
            return;
        };

        if let Some(entry) = self.windows.get_mut(index) {
            let (new_w, new_h) = configure.new_size;
            entry.win.width = new_w.max(1);
            entry.win.height = new_h.max(1);
        }

        self.draw_window(index);
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        let surface = window.wl_surface();
        let name = self
            .windows
            .iter()
            .find(|entry| entry.win.shell.wl_surface() == surface)
            .map(|entry| entry.name.clone());

        if let Some(name) = name {
            self.close_window(&name);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let surface = window.wl_surface();
        let Some(index) = self
            .windows
            .iter()
            .position(|entry| entry.win.shell.wl_surface() == surface)
        else {
            return;
        };

        if let Some(entry) = self.windows.get_mut(index) {
            let (cfg_w, cfg_h) = configure.new_size;
            entry.win.width = cfg_w
                .map(|w| w.get())
                .unwrap_or_else(|| entry.cfg.width.max(640));
            entry.win.height = cfg_h
                .map(|h| h.get())
                .unwrap_or_else(|| entry.cfg.height.max(400));
        }

        self.draw_window(index);
        self.process_window_requests();
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        let surface = layer.wl_surface();

        if let Some(index) = self
            .windows
            .iter()
            .position(|entry| entry.win.shell.wl_surface() == surface)
        {
            let entry = self.windows.remove(index);

            if self
                .keyboard_focus
                .as_ref()
                .is_some_and(|focused| focused == surface)
            {
                self.keyboard_focus = None;
            }

            let still_open = self.windows.iter().any(|w| w.name == entry.name);
            self.runtime.set_window_open(&entry.name, still_open);

            eprintln!(
                "[revelation:wayland] El compositor cerró la ventana `{}`.",
                entry.name
            );

            return;
        }

        let popup_closed = self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.win.shell.wl_surface() == surface);

        let catcher_closed = self
            .catcher
            .as_ref()
            .is_some_and(|catcher| catcher.wl_surface() == surface);

        if popup_closed || catcher_closed {
            self.close_popup();
            self.draw_windows();
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let surface = layer.wl_surface();

        if let Some(index) = self
            .windows
            .iter()
            .position(|entry| entry.win.shell.wl_surface() == surface)
        {
            if let Some(entry) = self.windows.get_mut(index) {
                let (new_width, new_height) = configure.new_size;

                entry.win.width = if new_width == 0 {
                    entry.cfg.width
                } else {
                    new_width
                };

                entry.win.height = if new_height == 0 {
                    entry.win.content_height
                } else {
                    new_height
                };
            }

            self.draw_window(index);
            self.process_window_requests();
        } else if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.win.shell.wl_surface() == surface)
        {
            if let Some(popup) = self.popup.as_mut() {
                popup.win.width = if configure.new_size.0 == 0 {
                    popup.requested.0
                } else {
                    configure.new_size.0
                };

                popup.win.height = if configure.new_size.1 == 0 {
                    popup.requested.1
                } else {
                    configure.new_size.1
                };
            }

            self.draw_popup();
        } else if let Some(catcher) = self
            .catcher
            .as_ref()
            .filter(|catcher| catcher.wl_surface() == surface)
        {
            let (width, height) = configure.new_size;

            let _ = paint(
                &mut self.pool,
                catcher.wl_surface(),
                None,
                width,
                height,
                None,
                None,
                None,
                None,
                None,
                None,
                true,
            );
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for App {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.process_pending_updates();
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let mut dirty_windows = Vec::new();
        let mut popup_dirty = false;
        let mut popup_scroll_only = false;

        for event in events {
            match self.target_of(&event.surface) {
                Target::Window(index) => {
                    let mut focus_changed = false;

                    if let PointerEventKind::Press { button, .. } = event.kind {
                        if button == BTN_LEFT {
                            if let Some(entry) = self.windows.get_mut(index) {
                                if entry.cfg.interactive {
                                    focus_changed =
                                        entry.win.set_focus_from_pointer(event.position);
                                }
                            }
                        }
                    }

                    let outcome = match self.windows.get_mut(index) {
                        Some(entry) if entry.cfg.interactive => {
                            handle_pointer(&mut entry.win, event)
                        }
                        _ => PointerOutcome::none(),
                    };

                    if (outcome.dirty || focus_changed) && !dirty_windows.contains(&index) {
                        dirty_windows.push(index);
                    }

                    if let Some((scroll_id, delta_y)) = outcome.scroll_delta {
                        if self.runtime.scroll_by(&scroll_id, delta_y) {
                            if self
                                .windows
                                .get(index)
                                .is_some_and(|entry| entry.name == "dock")
                            {
                                self.invalidate_dock();
                            }
                            if !dirty_windows.contains(&index) {
                                dirty_windows.push(index);
                            }
                        }
                    } else if let Some((switch_hit, checked)) = outcome.switch_change {
                        run_switch_change(&switch_hit, checked);
                        self.invalidate_dock();
                        self.process_menu_requests(None, (0, 0));
                        self.process_window_requests();
                        self.sync_lock_session_state();
                        if !dirty_windows.contains(&index) && self.windows.get(index).is_some() {
                            dirty_windows.push(index);
                        }
                        popup_dirty = true;
                        popup_scroll_only = false;
                    } else if let Some((slider_hit, val)) = outcome.slider_change {
                        run_slider_change(&slider_hit, val);
                        self.invalidate_dock();
                        self.process_menu_requests(None, (0, 0));
                        self.process_window_requests();
                        self.sync_lock_session_state();
                        if !dirty_windows.contains(&index) && self.windows.get(index).is_some() {
                            dirty_windows.push(index);
                        }
                        popup_dirty = true;
                        popup_scroll_only = false;
                    } else if let Some((from_idx, to_idx)) = outcome.reorder {
                        if self.runtime.reorder_dock(from_idx, to_idx) {
                            self.invalidate_dock();
                            if !dirty_windows.contains(&index) {
                                dirty_windows.push(index);
                            }
                        }
                    } else if let Some(id) = outcome.click {
                        self.activate_window(index, id);

                        if !dirty_windows.contains(&index) && self.windows.get(index).is_some() {
                            dirty_windows.push(index);
                        }

                        popup_dirty = true;
                        popup_scroll_only = false;
                    }
                }

                Target::Popup => {
                    if let PointerEventKind::Press { button, .. } = event.kind {
                        if button == BTN_LEFT {
                            if let Some(popup) = self.popup.as_mut() {
                                popup_dirty |= popup.win.set_focus_from_pointer(event.position);
                            }
                        }
                    }

                    let outcome = match self.popup.as_mut() {
                        Some(popup) => handle_pointer(&mut popup.win, event),
                        None => PointerOutcome::none(),
                    };

                    popup_dirty |= outcome.dirty;

                    if let Some((scroll_id, delta_y)) = outcome.scroll_delta {
                        if self.runtime.scroll_by(&scroll_id, delta_y) {
                            popup_dirty = true;
                            popup_scroll_only = true;
                        }
                    } else if let Some((switch_hit, checked)) = outcome.switch_change {
                        run_switch_change(&switch_hit, checked);
                        self.process_menu_requests(None, (0, 0));
                        self.process_window_requests();
                        self.sync_lock_session_state();
                        self.refresh_popup();
                        popup_dirty = false;
                    } else if let Some((slider_hit, val)) = outcome.slider_change {
                        run_slider_change(&slider_hit, val);
                        self.process_menu_requests(None, (0, 0));
                        self.process_window_requests();
                        self.sync_lock_session_state();
                        self.refresh_popup();
                        popup_dirty = false;
                    } else if let Some(id) = outcome.click {
                        self.activate_popup(id);
                        popup_dirty = false;
                    }
                }

                Target::Catcher => {
                    if let PointerEventKind::Press { .. } = event.kind {
                        self.close_popup();
                        popup_dirty = true;
                        popup_scroll_only = false;
                    }
                }

                Target::Other => {}
            }
        }

        for index in dirty_windows {
            if index < self.windows.len() {
                self.draw_window(index);
            }
        }

        if popup_dirty {
            if popup_scroll_only {
                let has_cached_node = self.popup.as_ref().is_some_and(|p| p.node.is_some());
                if has_cached_node {
                    self.draw_popup();
                } else {
                    self.refresh_popup();
                }
            } else {
                self.draw_popup();
            }
        }
    }
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.keyboard_focus = Some(surface.clone());
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.key_repeat.stop();

        if self
            .keyboard_focus
            .as_ref()
            .is_some_and(|focused| focused == surface)
        {
            self.keyboard_focus = None;
        }
    }

    fn press_key(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key_repeat.start(&event, conn, qh);
        self.process_key_event(event, true);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key_repeat.stop_code(event.raw_code);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: u32,
    ) {
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.ensure_windows_for_output(&output);
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        let out_id = output.id();
        let out_name = output_name_of(&self.output_state, &output);

        for entry in &mut self.windows {
            if entry.output_id.as_ref() == Some(&out_id) {
                entry.output_name = out_name.clone();
            }
        }
        self.ensure_windows_for_output(&output);
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        let out_id = output.id();
        let mut removed_names: Vec<String> = Vec::new();
        let mut kept = Vec::with_capacity(self.windows.len());

        for entry in self.windows.drain(..) {
            if entry.output_id.as_ref() == Some(&out_id) {
                removed_names.push(entry.name.clone());
                Self::destroy_window_entry(entry);
            } else {
                kept.push(entry);
            }
        }
        self.windows = kept;

        for name in removed_names {
            let still_open = self.windows.iter().any(|e| e.name == name);
            self.runtime.set_window_open(&name, still_open);
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }

        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }

        if capability == Capability::Keyboard {
            self.key_repeat.stop();
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }

            self.keyboard_focus = None;
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_pointer!(App);
delegate_keyboard!(App);
delegate_layer!(App);
delegate_session_lock!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);