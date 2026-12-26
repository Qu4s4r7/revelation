
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use mlua::{Function, Lua, Table, Value};

use crate::ui::{
    self, AbsoluteNode, Align, Button, Container, Dim, Grid, ImageFit, ImageNode, Justify, Kind,
    Node, Offset, ScrollView, Slider, SvgNode, Switch, TextAlign, TextField, TooltipNode,
};

use crate::services::applications::{Application, ApplicationsService};
use crate::services::battery::{BatteryService, BatterySnapshot};
use crate::services::bluetooth::{BluetoothDevice, BluetoothService, BluetoothSnapshot};
use crate::services::brightness::{BrightnessService, BrightnessSnapshot};
use crate::services::datetime::{TimeService, TimeSnapshot};
use crate::services::lock::{LockAction, LockService, LockSnapshot};
use crate::services::network::{NetworkService, NetworkSnapshot};
use crate::services::notifications::{Notification, NotificationsService, NotificationsSnapshot};
use crate::services::system::{SystemService, SystemSnapshot};
use crate::services::volume::{VolumeService, VolumeSnapshot};
use crate::wayland::hyprland::HyprlandSnapshot;
use crate::{assets, config, font};

// ---------- Configuración de ventanas ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowKind {
    Layer,
    Toplevel,
    Lock,
}

#[derive(Clone, PartialEq)]
pub struct WindowCfg {
    pub kind: WindowKind,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub decorations: bool,
    pub open: bool,
    pub layer: String,
    pub anchor: String,
    pub output: Option<String>,
    pub width: u32,
    pub height: u32,
    pub exclusive_width: Option<u32>,
    pub exclusive_height: Option<u32>,
    pub exclusive: bool,
    pub interactive: bool,
    pub live: bool,
}

impl Default for WindowCfg {
    fn default() -> Self {
        Self {
            kind: WindowKind::Layer,
            app_id: None,
            title: None,
            decorations: true,
            open: true,
            layer: "top".into(),
            anchor: "top".into(),
            output: None,
            width: 0,
            height: 48,
            exclusive_width: None,
            exclusive_height: None,
            exclusive: true,
            interactive: true,
            live: true,
        }
    }
}

pub struct WindowSpec {
    pub name: String,
    pub cfg: WindowCfg,
    render_fn: Option<Function>,
    on_key_fn: Option<Function>,
}

// ---------- Configuración de popups ----------

#[derive(Clone)]
pub struct PopupCfg {
    pub layer: String,
    pub anchor: String,
    pub width: Option<u32>,
    pub margin: (i32, i32, i32, i32),
    pub attach_button: bool,
    pub offset: (i32, i32),
    pub close_on_select: bool,
    pub keyboard: bool,
}

impl Default for PopupCfg {
    fn default() -> Self {
        Self {
            layer: "overlay".into(),
            anchor: "top-left".into(),
            width: None,
            margin: (0, 0, 0, 0),
            attach_button: false,
            offset: (0, 0),
            close_on_select: true,
            keyboard: true,
        }
    }
}

pub struct PopupSpec {
    pub name: String,
    pub cfg: PopupCfg,
    render_fn: Function,
}

// ---------- Menús ----------

pub enum MenuRequest {
    Open(String),
    Close,
    Toggle(String),
}

#[derive(Default)]
pub struct MenuState {
    requests: Vec<MenuRequest>,
    open: Option<String>,
    context: Option<String>,
}

// ---------- Ventanas ----------

pub enum WindowRequest {
    Open(String),
    Close(String),
    Toggle(String),
}

#[derive(Default)]
pub struct WindowState {
    requests: Vec<WindowRequest>,
    open: HashSet<String>,
}

// ---------- Solicitudes de Lock ----------

#[derive(Clone, Debug)]
pub enum LockRequest {
    Lock,
    Unlock,
    Submit { id: String, action: LockAction },
}

// ---------- Runtime ----------

pub struct Runtime {
    _lua: Lua,
    windows: Vec<WindowSpec>,
    error: Option<String>,
    popups: Vec<PopupSpec>,
    menu: Rc<RefCell<MenuState>>,
    window: Rc<RefCell<WindowState>>,
    lock_requests: Rc<RefCell<Vec<LockRequest>>>,
    battery: BatteryService,
    network: NetworkService,
    bluetooth: BluetoothService,
    brightness: BrightnessService,
    volume: VolumeService,
    datetime: TimeService,
    notifications: NotificationsService,
    system: SystemService,
    lock: LockService,
    applications: Rc<RefCell<ApplicationsService>>,

    // Estado compartido y persistente de los TextField normales.
    text_fields: Rc<RefCell<HashMap<String, String>>>,

    // Campos marcados como password (aislados de Input.get).
    password_field_ids: Rc<RefCell<HashSet<String>>>,

    // Estado compartido y persistente de desplazamiento de ScrollView.
    scroll_offsets: Rc<RefCell<HashMap<String, f32>>>,

    // Límite máximo conocido de desplazamiento por ScrollView (para clampear).
    scroll_max: Rc<RefCell<HashMap<String, f32>>>,
}

const PRELUDE: &str = r#"
local function node(kind)
  return function(props)
    props = props or {}

    local n = { type = kind }
    local list = {}

    for i, v in ipairs(props) do
      list[i] = v
    end

    for k, v in pairs(props) do
      if type(k) ~= "number" then
        n[k] = v
      end
    end

    if #list > 0 then
      n.children = list
    end

    return n
  end
end

Text = node("text")
Row = node("row")
Column = node("column")
Container = node("container")
Rectangle = node("rectangle")
Item = node("item")
Spacer = node("spacer")
Button = node("button")
Svg = node("svg")
Image = node("image")
Tooltip = node("tooltip")

Grid = node("grid")
ScrollView = node("scroll_view")
TextField = node("text_field")
Slider = node("slider")
Switch = node("switch")
"#;

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").to_string()
}

fn resolve_system_icon_fallback(name: &str) -> PathBuf {
    if let Ok(path) = assets::icon(name) {
        return path;
    }

    let candidates = [name, "application-x-executable", "image-missing"];

    for candidate in candidates {
        if let Ok(path) = assets::system_icon(candidate) {
            return path;
        }
    }

    PathBuf::new()
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        battery: &BatteryService,
        network: &NetworkService,
        bluetooth: &BluetoothService,
        brightness: &BrightnessService,
        volume: &VolumeService,
        datetime: &TimeService,
        notifications: &NotificationsService,
        system: &SystemService,
        lock: &LockService,
    ) -> Self {
        Self::load_with_text_fields(
            battery,
            network,
            bluetooth,
            brightness,
            volume,
            datetime,
            notifications,
            system,
            lock,
            Rc::new(RefCell::new(HashMap::new())),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn load_with_text_fields(
        battery: &BatteryService,
        network: &NetworkService,
        bluetooth: &BluetoothService,
        brightness: &BrightnessService,
        volume: &VolumeService,
        datetime: &TimeService,
        notifications: &NotificationsService,
        system: &SystemService,
        lock: &LockService,
        text_fields: Rc<RefCell<HashMap<String, String>>>,
    ) -> Self {
        Self::load_with_state(
            battery,
            network,
            bluetooth,
            brightness,
            volume,
            datetime,
            notifications,
            system,
            lock,
            text_fields,
            Rc::new(RefCell::new(HashMap::new())),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn load_with_state(
        battery: &BatteryService,
        network: &NetworkService,
        bluetooth: &BluetoothService,
        brightness: &BrightnessService,
        volume: &VolumeService,
        datetime: &TimeService,
        notifications: &NotificationsService,
        system: &SystemService,
        lock: &LockService,
        text_fields: Rc<RefCell<HashMap<String, String>>>,
        scroll_offsets: Rc<RefCell<HashMap<String, f32>>>,
    ) -> Self {
        let lua = Lua::new();

        let hyprland = Rc::new(RefCell::new(HyprlandSnapshot::default()));

        let menu = Rc::new(RefCell::new(MenuState::default()));
        let window = Rc::new(RefCell::new(WindowState::default()));
        let lock_requests = Rc::new(RefCell::new(Vec::new()));
        let password_field_ids = Rc::new(RefCell::new(HashSet::new()));

        let applications = Rc::new(RefCell::new(ApplicationsService::new()));
        let scroll_max = Rc::new(RefCell::new(HashMap::new()));

        {
            let errors = hyprland.borrow_mut().update_all();

            for error in errors {
                eprintln!("[revelation:hyprland] {error}");
            }
        }

        match Self::setup(
            &lua,
            hyprland,
            battery.clone(),
            network.clone(),
            bluetooth.clone(),
            brightness.clone(),
            volume.clone(),
            datetime.clone(),
            notifications.clone(),
            system.clone(),
            lock.clone(),
            applications.clone(),
            menu.clone(),
            window.clone(),
            lock_requests.clone(),
            text_fields.clone(),
            password_field_ids.clone(),
        ) {
            Ok((windows, popups)) => {
                {
                    let mut win_state = window.borrow_mut();
                    for spec in &windows {
                        if spec.cfg.open {
                            win_state.open.insert(spec.name.clone());
                        }
                    }
                }

                Runtime {
                    _lua: lua,
                    windows,
                    error: None,
                    popups,
                    menu,
                    window,
                    lock_requests,
                    battery: battery.clone(),
                    network: network.clone(),
                    bluetooth: bluetooth.clone(),
                    brightness: brightness.clone(),
                    volume: volume.clone(),
                    datetime: datetime.clone(),
                    notifications: notifications.clone(),
                    system: system.clone(),
                    lock: lock.clone(),
                    applications,
                    text_fields,
                    password_field_ids,
                    scroll_offsets,
                    scroll_max,
                }
            }

            Err(error) => {
                eprintln!("[revelation] error en la config:\n{error}");

                Runtime {
                    _lua: lua,
                    windows: vec![WindowSpec {
                        name: "main".into(),
                        cfg: WindowCfg::default(),
                        render_fn: None,
                        on_key_fn: None,
                    }],
                    error: Some(first_line(&error.to_string())),
                    popups: Vec::new(),
                    menu,
                    window,
                    lock_requests,
                    battery: battery.clone(),
                    network: network.clone(),
                    bluetooth: bluetooth.clone(),
                    brightness: brightness.clone(),
                    volume: volume.clone(),
                    datetime: datetime.clone(),
                    notifications: notifications.clone(),
                    system: system.clone(),
                    lock: lock.clone(),
                    applications,
                    text_fields,
                    password_field_ids,
                    scroll_offsets,
                    scroll_max,
                }
            }
        }
    }

    pub fn shared_text_field_state(&self) -> Rc<RefCell<HashMap<String, String>>> {
        self.text_fields.clone()
    }

    pub fn shared_scroll_state(&self) -> Rc<RefCell<HashMap<String, f32>>> {
        self.scroll_offsets.clone()
    }

    pub fn take_lock_requests(&self) -> Vec<LockRequest> {
        std::mem::take(&mut self.lock_requests.borrow_mut())
    }

    pub fn is_password_field(&self, id: &str) -> bool {
        self.password_field_ids.borrow().contains(id)
    }

    pub fn set_scroll_max(&self, id: &str, max_y: f32) {
        let clamped_max = max_y.max(0.0);
        self.scroll_max
            .borrow_mut()
            .insert(id.to_string(), clamped_max);

        let mut offsets = self.scroll_offsets.borrow_mut();
        if let Some(current) = offsets.get_mut(id) {
            if *current > clamped_max {
                *current = clamped_max;
            }
        }
    }

    pub fn sync_node_state(&self, node: &mut Node) {
        sync_text_field_values(node, &self.text_fields, &self.password_field_ids);
        sync_scroll_offsets(node, &self.scroll_offsets);
    }

    pub fn scroll_by(&self, id: &str, delta_y: f32) -> bool {
        if delta_y.abs() <= f32::EPSILON {
            return false;
        }

        let max_y = self.scroll_max.borrow().get(id).copied();
        let mut map = self.scroll_offsets.borrow_mut();
        let current = map.get(id).copied().unwrap_or(0.0);

        let mut next = (current + delta_y).max(0.0);
        if let Some(max_y) = max_y {
            next = next.min(max_y);
        }

        if (next - current).abs() <= f32::EPSILON {
            return false;
        }

        map.insert(id.to_string(), next);
        true
    }

    pub fn reorder_dock(&self, from: usize, to: usize) -> bool {
        if from == to {
            return false;
        }

        let res: mlua::Result<bool> = (|| {
            let dock_api: Table = match self._lua.globals().get("Dock")? {
                Value::Table(t) => t,
                _ => return Ok(false),
            };
            let reorder_fn: Function = match dock_api.get("reorder")? {
                Value::Function(f) => f,
                _ => return Ok(false),
            };
            reorder_fn.call::<bool>((from + 1, to + 1))
        })();

        match res {
            Ok(changed) => changed,
            Err(error) => {
                eprintln!("[revelation:dock] Error en Dock.reorder: {error}");
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn setup(
        lua: &Lua,
        hyprland: Rc<RefCell<HyprlandSnapshot>>,
        battery: BatteryService,
        network: NetworkService,
        bluetooth: BluetoothService,
        brightness: BrightnessService,
        volume: VolumeService,
        datetime: TimeService,
        notifications: NotificationsService,
        system: SystemService,
        lock: LockService,
        applications: Rc<RefCell<ApplicationsService>>,
        menu: Rc<RefCell<MenuState>>,
        window: Rc<RefCell<WindowState>>,
        lock_requests: Rc<RefCell<Vec<LockRequest>>>,
        text_fields: Rc<RefCell<HashMap<String, String>>>,
        password_field_ids: Rc<RefCell<HashSet<String>>>,
    ) -> mlua::Result<(Vec<WindowSpec>, Vec<PopupSpec>)> {
        let dir = config::dir();
        let d = dir.to_string_lossy();

        let package: Table = lua.globals().get("package")?;
        let old: String = package.get("path")?;

        package.set("path", format!("{d}/?.lua;{d}/?/init.lua;{old}"))?;

        let cfg_value = load_theme(lua)?;
        lua.globals().set("config", cfg_value.clone())?;
        lua.globals().set("theme", cfg_value)?;

        lua.load(PRELUDE).set_name("prelude").exec()?;

        register_hyprland(lua, hyprland)?;
        register_battery(lua, battery)?;
        register_network(lua, network)?;
        register_bluetooth(lua, bluetooth)?;
        register_brightness(lua, brightness)?;
        register_volume(lua, volume)?;
        register_datetime(lua, datetime)?;
        register_notifications(lua, notifications)?;
        register_system(lua, system)?;
        register_lock(lua, lock, lock_requests, text_fields.clone(), password_field_ids.clone())?;
        register_applications(lua, applications)?;
        register_menu(lua, menu)?;
        register_window(lua, window)?;
        register_input(lua, text_fields, password_field_ids)?;

        let path = dir.join("revelation.lua");

        let code = fs::read_to_string(&path)
            .map_err(|e| mlua::Error::runtime(format!("no pude leer {}: {e}", path.display())))?;

        let shell: Table = lua
            .load(code.as_str())
            .set_name(format!("@{}", path.display()))
            .eval()?;

        let mut windows = Vec::new();
        let mut popups = Vec::new();
        let mut names = HashSet::new();

        for (index, module) in shell.sequence_values::<Table>().enumerate() {
            let module = module?;

            let render_fn: Function = module.get("render")?;
            let on_key_fn: Option<Function> = module.get("on_key")?;
            let window_table: Option<Table> = module.get("window")?;

            let is_popup = match &window_table {
                Some(w) => w.get::<Option<bool>>("popup")?.unwrap_or(false),
                None => false,
            };

            if is_popup {
                if let Some(w) = &window_table {
                    popups.push(parse_popup(&module, w, render_fn)?);
                }
            } else {
                let name = match opt_str(&module, "name")? {
                    Some(name) => name,
                    None => match &window_table {
                        Some(w) => opt_str(w, "name")?.unwrap_or_else(|| format!("window-{index}")),
                        None => format!("window-{index}"),
                    },
                };

                if !names.insert(name.clone()) {
                    return Err(mlua::Error::runtime(format!(
                        "nombre de ventana duplicado: `{name}`"
                    )));
                }

                let cfg = parse_window(window_table.as_ref(), &name)?;

                windows.push(WindowSpec {
                    name,
                    cfg,
                    render_fn: Some(render_fn),
                    on_key_fn,
                });
            }
        }

        if windows.is_empty() {
            return Err(mlua::Error::runtime(
                "revelation.lua necesita al menos una ventana que no sea popup",
            ));
        }

        Ok((windows, popups))
    }

    pub fn windows(&self) -> &[WindowSpec] {
        &self.windows
    }

    pub fn set_text_field_value(&self, id: &str, value: String) {
        self.text_fields.borrow_mut().insert(id.to_string(), value);
    }

    pub fn text_field_value(&self, id: &str) -> String {
        self.text_fields
            .borrow()
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn clear_text_field(&self, id: &str) {
        if let Some(mut existing) = self.text_fields.borrow_mut().remove(id) {
            unsafe { existing.as_bytes_mut() }.fill(0);
        }
    }

    pub fn handle_window_key(&self, name: &str, key: &str) -> bool {
        let Some(callback) = self
            .windows
            .iter()
            .find(|window| window.name == name)
            .and_then(|window| window.on_key_fn.as_ref())
        else {
            return false;
        };

        if let Err(error) = callback.call::<()>(key) {
            eprintln!(
                "[revelation] error en on_key de la ventana `{name}` \
                 al procesar la tecla `{key}`:\n{error}"
            );
        }

        true
    }

    pub fn refresh_hyprland(&self) {
        let result = (|| -> mlua::Result<()> {
            let globals = self._lua.globals();

            let api: Table = globals.get("Hyprland")?;
            let update: Function = api.get("update")?;

            let errors: Table = update.call(())?;

            for error in errors.sequence_values::<String>() {
                match error {
                    Ok(error) => eprintln!("[revelation:hyprland] {error}"),
                    Err(error) => eprintln!("[revelation:hyprland] {error}"),
                }
            }

            Ok(())
        })();

        if let Err(error) = result {
            eprintln!("[revelation:hyprland] No se pudo actualizar el estado: {error}");
        }
    }

    fn sync_battery(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Battery") {
            let snapshot = self.battery.snapshot();

            if let Err(error) = update_battery_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:battery] {error}");
            }
        }
    }

    fn sync_network(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Network") {
            let snapshot = self.network.snapshot();

            if let Err(error) = update_network_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:network] {error}");
            }
        }
    }

    fn sync_bluetooth(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Bluetooth") {
            let snapshot = self.bluetooth.snapshot();

            if let Err(error) = update_bluetooth_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:bluetooth] {error}");
            }
        }
    }

    fn sync_brightness(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Brightness") {
            let snapshot = self.brightness.snapshot();

            if let Err(error) = update_brightness_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:brightness] {error}");
            }
        }
    }

    fn sync_volume(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Volume") {
            let snapshot = self.volume.snapshot();

            if let Err(error) = update_volume_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:volume] {error}");
            }
        }
    }

    fn sync_time(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Time") {
            let snapshot = self.datetime.snapshot();

            if let Err(error) = update_time_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:datetime] {error}");
            }
        }
    }

    fn sync_notifications(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Notifications") {
            let snapshot = self.notifications.snapshot();

            if let Err(error) = update_notifications_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:notifications] {error}");
            }
        }
    }

    fn sync_system(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("System") {
            let snapshot = self.system.snapshot();

            if let Err(error) = update_system_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:system] {error}");
            }
        }
    }

    fn sync_lock(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Lock") {
            let snapshot = self.lock.snapshot();

            if let Err(error) = update_lock_table(&self._lua, &api, &snapshot) {
                eprintln!("[revelation:lock] {error}");
            }
        }
    }

    fn run_render(
        &self,
        kind: &str,
        name: &str,
        function: &Function,
        output: Option<&str>,
    ) -> Node {
        self.sync_battery();
        self.sync_network();
        self.sync_bluetooth();
        self.sync_brightness();
        self.sync_volume();
        self.sync_time();
        self.sync_notifications();
        self.sync_system();
        self.sync_lock();

        let output_val = match output {
            Some(out) => match self._lua.create_string(out) {
                Ok(s) => Value::String(s),
                Err(_) => Value::Nil,
            },
            None => Value::Nil,
        };

        let _ = self._lua.globals().set("Output", output_val.clone());

        match function
            .call::<Table>(output_val)
            .and_then(|table| parse_node(&table))
        {
            Ok(mut node) => {
                self.sync_node_state(&mut node);
                node
            }

            Err(error) => {
                eprintln!("[revelation] error en {kind} `{name}`:\n{error}");
                error_node(&first_line(&error.to_string()))
            }
        }
    }

    pub fn render_window(&self, name: &str, output: Option<&str>) -> Option<Node> {
        if let Some(msg) = &self.error {
            return Some(error_node(msg));
        }

        let spec = self.windows.iter().find(|window| window.name == name)?;

        let function = spec.render_fn.as_ref()?;

        Some(self.run_render("la ventana", name, function, output))
    }

    pub fn render_popup(&self, name: &str) -> Option<Node> {
        let spec = self.popups.iter().find(|popup| popup.name == name)?;

        Some(self.run_render("el menú", name, &spec.render_fn, None))
    }

    pub fn popup_cfg(&self, name: &str) -> Option<PopupCfg> {
        self.popups
            .iter()
            .find(|popup| popup.name == name)
            .map(|popup| popup.cfg.clone())
    }

    pub fn take_menu_requests(&self) -> Vec<MenuRequest> {
        std::mem::take(&mut self.menu.borrow_mut().requests)
    }

    pub fn set_open_menu(&self, name: Option<String>) {
        self.menu.borrow_mut().open = name;
    }

    pub fn take_window_requests(&self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.window.borrow_mut().requests)
    }

    pub fn set_window_open(&self, name: &str, open: bool) {
        let mut state = self.window.borrow_mut();

        if open {
            state.open.insert(name.to_string());
        } else {
            state.open.remove(name);
        }
    }

    pub fn is_window_open(&self, name: &str) -> bool {
        self.window.borrow().open.contains(name)
    }
}

// ---------- API Bloqueo ----------

fn register_lock(
    lua: &Lua,
    service: LockService,
    requests: Rc<RefCell<Vec<LockRequest>>>,
    text_fields: Rc<RefCell<HashMap<String, String>>>,
    password_field_ids: Rc<RefCell<HashSet<String>>>,
) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_lock_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_lock_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let snapshot_fn = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_lock_table(lua, &api_table, &snapshot)?;
            let t = lua.create_table()?;
            t.set("locked", snapshot.locked)?;
            t.set("verifying", snapshot.verifying)?;
            t.set("failed", snapshot.failed)?;
            t.set("error", snapshot.error.as_str())?;
            t.set("attempts", snapshot.attempts)?;
            Ok(t)
        })?;

        api.set("snapshot", snapshot_fn)?;
    }

    {
        let service = service.clone();
        let requests = requests.clone();
        let lock_fn = lua.create_function(move |_, ()| {
            service.lock();
            requests.borrow_mut().push(LockRequest::Lock);
            Ok(true)
        })?;
        api.set("lock", lock_fn)?;
    }

    {
        let service = service.clone();
        let requests = requests.clone();
        let submit_fn = lua.create_function(
            move |_, (password_or_id, action): (String, Option<String>)| {
                let act = match action.as_deref() {
                    Some("suspend") => LockAction::Suspend,
                    Some("reboot") => LockAction::Reboot,
                    Some("poweroff") => LockAction::PowerOff,
                    _ => LockAction::Unlock,
                };

                let is_field_id = password_field_ids.borrow().contains(&password_or_id);
                let mut secret = if is_field_id {
                    text_fields
                        .borrow_mut()
                        .remove(&password_or_id)
                        .unwrap_or_default()
                } else {
                    password_or_id.clone()
                };

                let submitted = std::mem::take(&mut secret);
                unsafe { secret.as_bytes_mut() }.fill(0);

                service.submit_password(submitted, act.clone());
                requests.borrow_mut().push(LockRequest::Submit {
                    id: password_or_id,
                    action: act,
                });
                Ok(true)
            },
        )?;
        api.set("submit", submit_fn)?;
    }

    {
        let service = service.clone();
        let requests = requests.clone();
        let action_fn = lua.create_function(move |_, action: String| {
            let act = match action.as_str() {
                "suspend" => LockAction::Suspend,
                "reboot" => LockAction::Reboot,
                "poweroff" => LockAction::PowerOff,
                _ => LockAction::Unlock,
            };
            service.execute_action(act.clone());
            if matches!(act, LockAction::Unlock) {
                requests.borrow_mut().push(LockRequest::Unlock);
            }
            Ok(true)
        })?;
        api.set("action", action_fn)?;
    }

    lua.globals().set("Lock", api)?;

    Ok(())
}

fn update_lock_table(_lua: &Lua, table: &Table, snapshot: &LockSnapshot) -> mlua::Result<()> {
    table.set("locked", snapshot.locked)?;
    table.set("verifying", snapshot.verifying)?;
    table.set("failed", snapshot.failed)?;
    table.set("error", snapshot.error.as_str())?;
    table.set("attempts", snapshot.attempts)?;
    Ok(())
}

// ---------- API Sistema ----------

fn register_system(lua: &Lua, service: SystemService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_system_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_system_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let refresh = lua.create_function(move |lua, ()| {
            service.refresh();
            let snapshot = service.snapshot();
            update_system_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    lua.globals().set("System", api)?;

    Ok(())
}

fn update_system_table(_lua: &Lua, table: &Table, snapshot: &SystemSnapshot) -> mlua::Result<()> {
    table.set("model", snapshot.model.as_str())?;
    table.set("serial", snapshot.serial.as_str())?;
    table.set("osName", snapshot.os_name.as_str())?;
    table.set("kernel", snapshot.kernel.as_str())?;
    table.set("desktop", snapshot.desktop.as_str())?;
    table.set("cpuModel", snapshot.cpu_model.as_str())?;
    table.set("gpuModel", snapshot.gpu_model.as_str())?;
    table.set("memoryTotalGb", snapshot.memory_total_gb)?;
    table.set("memoryUsedGb", snapshot.memory_used_gb)?;
    table.set("uptimeSeconds", snapshot.uptime_seconds)?;
    Ok(())
}

// ---------- Estado persistente de TextField y ScrollView ----------

fn sync_text_field_values(
    node: &mut Node,
    values: &Rc<RefCell<HashMap<String, String>>>,
    password_ids: &Rc<RefCell<HashSet<String>>>,
) {
    match node {
        Node::TextField(field) => {
            if field.password {
                password_ids.borrow_mut().insert(field.id.clone());
            }

            let value = {
                let mut values = values.borrow_mut();

                values
                    .entry(field.id.clone())
                    .or_insert_with(|| field.value.clone())
                    .clone()
            };

            field.value = value;
        }

        Node::Container(container) => {
            for child in &mut container.children {
                sync_text_field_values(child, values, password_ids);
            }
        }

        Node::Button(button) => {
            for child in &mut button.children {
                sync_text_field_values(child, values, password_ids);
            }
        }

        Node::Grid(grid) => {
            for child in &mut grid.children {
                sync_text_field_values(child, values, password_ids);
            }
        }

        Node::ScrollView(scroll) => {
            sync_text_field_values(&mut scroll.child, values, password_ids);
        }

        Node::Absolute(absolute) => {
            sync_text_field_values(&mut absolute.node, values, password_ids);
        }

        _ => {}
    }
}

fn sync_scroll_offsets(node: &mut Node, offsets: &Rc<RefCell<HashMap<String, f32>>>) {
    match node {
        Node::ScrollView(scroll) => {
            let value = {
                let mut offsets = offsets.borrow_mut();

                *offsets
                    .entry(scroll.id.clone())
                    .or_insert(scroll.scroll_y)
            };

            scroll.scroll_y = value;
            sync_scroll_offsets(&mut scroll.child, offsets);
        }

        Node::Container(container) => {
            for child in &mut container.children {
                sync_scroll_offsets(child, offsets);
            }
        }

        Node::Button(button) => {
            for child in &mut button.children {
                sync_scroll_offsets(child, offsets);
            }
        }

        Node::Grid(grid) => {
            for child in &mut grid.children {
                sync_scroll_offsets(child, offsets);
            }
        }

        Node::Absolute(absolute) => {
            sync_scroll_offsets(&mut absolute.node, offsets);
        }

        _ => {}
    }
}

// ---------- API Brillo ----------

fn register_brightness(lua: &Lua, service: BrightnessService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_brightness_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_brightness_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let refresh = lua.create_function(move |lua, ()| {
            service.refresh().map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_brightness_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let set_pct = lua.create_function(move |lua, percentage: f64| {
            service
                .set_percentage(percentage)
                .map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_brightness_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("set", set_pct.clone())?;
        api.set("setPercentage", set_pct)?;
    }

    lua.globals().set("Brightness", api)?;

    Ok(())
}

fn update_brightness_table(
    _lua: &Lua,
    table: &Table,
    snapshot: &BrightnessSnapshot,
) -> mlua::Result<()> {
    table.set("available", snapshot.available)?;
    table.set("percentage", snapshot.percentage)?;
    table.set("value", snapshot.percentage)?;
    table.set("brightness", snapshot.current)?;
    table.set("current", snapshot.current)?;
    table.set("maxBrightness", snapshot.max)?;
    table.set("max", snapshot.max)?;
    table.set("device", snapshot.device.as_str())?;
    table.set("lastError", snapshot.last_error.as_str())?;
    Ok(())
}

// ---------- API Volumen ----------

fn register_volume(lua: &Lua, service: VolumeService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_volume_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_volume_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let refresh = lua.create_function(move |lua, ()| {
            service.refresh().map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_volume_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let set_vol = lua.create_function(move |lua, percentage: f64| {
            service
                .set_percentage(percentage)
                .map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_volume_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("set", set_vol.clone())?;
        api.set("setPercentage", set_vol)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let set_muted = lua.create_function(move |lua, muted: bool| {
            service.set_muted(muted).map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_volume_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("setMuted", set_muted)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let toggle_mute = lua.create_function(move |lua, ()| {
            service.toggle_mute().map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_volume_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("toggleMute", toggle_mute)?;
    }

    lua.globals().set("Volume", api)?;

    Ok(())
}

fn update_volume_table(_lua: &Lua, table: &Table, snapshot: &VolumeSnapshot) -> mlua::Result<()> {
    table.set("available", snapshot.available)?;
    table.set("percentage", snapshot.percentage)?;
    table.set("volume", snapshot.percentage)?;
    table.set("muted", snapshot.muted)?;
    table.set("deviceName", snapshot.device_name.as_str())?;
    Ok(())
}

// ---------- API Notificaciones ----------

fn register_notifications(lua: &Lua, service: NotificationsService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_notifications_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_notifications_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();
        let invoke = lua.create_function(move |_, (id, action_key): (u32, Option<String>)| {
            let key = action_key.unwrap_or_else(|| "default".to_string());
            Ok(service.invoke(id, &key))
        })?;
        api.set("invoke", invoke)?;
    }

    {
        let service = service.clone();
        let dismiss = lua.create_function(move |_, id: u32| Ok(service.dismiss(id)))?;
        api.set("dismiss", dismiss)?;
    }

    {
        let service = service.clone();
        let clear_toasts = lua.create_function(move |_, ()| {
            service.clear_toasts();
            Ok(true)
        })?;
        api.set("clearToasts", clear_toasts)?;
    }

    {
        let service = service.clone();
        let clear = lua.create_function(move |_, ()| {
            service.clear_all();
            Ok(true)
        })?;
        api.set("clear", clear)?;
    }

    {
        let service = service.clone();
        let mark_read = lua.create_function(move |_, ()| {
            service.mark_all_read();
            Ok(true)
        })?;
        api.set("markAllRead", mark_read)?;
    }

    lua.globals().set("Notifications", api)?;

    Ok(())
}

fn notification_to_lua(lua: &Lua, item: &Notification) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("id", item.id)?;
    table.set("appName", item.app_name.as_str())?;
    table.set("summary", item.summary.as_str())?;
    table.set("body", item.body.as_str())?;
    table.set("icon", item.icon.as_str())?;
    table.set("urgency", item.urgency)?;
    table.set("expireTimeoutMs", item.expire_timeout_ms)?;
    table.set("desktopEntry", item.desktop_entry.as_deref())?;
    table.set("timestamp", item.timestamp)?;

    let actions = lua.create_table()?;
    for (index, action) in item.actions.iter().enumerate() {
        let act_table = lua.create_table()?;
        act_table.set("key", action.key.as_str())?;
        act_table.set("label", action.label.as_str())?;
        actions.set(index + 1, act_table)?;
    }
    table.set("actions", actions)?;

    Ok(table)
}

fn notifications_list_to_lua(lua: &Lua, items: &[Notification]) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (index, item) in items.iter().enumerate() {
        table.set(index + 1, notification_to_lua(lua, item)?)?;
    }
    Ok(table)
}

fn update_notifications_table(
    lua: &Lua,
    table: &Table,
    snapshot: &NotificationsSnapshot,
) -> mlua::Result<()> {
    table.set("toasts", notifications_list_to_lua(lua, &snapshot.toasts)?)?;
    table.set("history", notifications_list_to_lua(lua, &snapshot.history)?)?;
    table.set("toastCount", snapshot.toasts.len())?;
    table.set("count", snapshot.history.len())?;
    table.set("unreadCount", snapshot.unread_count)?;
    Ok(())
}

// ---------- API Input de Lua ----------

fn register_input(
    lua: &Lua,
    values: Rc<RefCell<HashMap<String, String>>>,
    password_ids: Rc<RefCell<HashSet<String>>>,
) -> mlua::Result<()> {
    let api = lua.create_table()?;

    {
        let values = values.clone();
        let password_ids = password_ids.clone();

        let function = lua.create_function(move |_, id: String| {
            if password_ids.borrow().contains(&id) {
                return Ok(String::new());
            }
            Ok(values.borrow().get(&id).cloned().unwrap_or_default())
        })?;

        api.set("get", function)?;
    }

    {
        let values = values.clone();

        let function = lua.create_function(move |_, (id, value): (String, String)| {
            values.borrow_mut().insert(id, value);
            Ok(true)
        })?;

        api.set("set", function)?;
    }

    {
        let values = values.clone();

        let function = lua.create_function(move |_, id: String| {
            if let Some(mut existing) = values.borrow_mut().remove(&id) {
                unsafe { existing.as_bytes_mut() }.fill(0);
            }
            Ok(true)
        })?;

        api.set("clear", function)?;
    }

    {
        let values = values.clone();

        let function =
            lua.create_function(move |_, id: String| Ok(values.borrow().contains_key(&id)))?;

        api.set("has", function)?;
    }

    lua.globals().set("Input", api)?;

    Ok(())
}

// ---------- API de Hyprland ----------

fn register_hyprland(lua: &Lua, snapshot: Rc<RefCell<HyprlandSnapshot>>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    {
        let data = snapshot.borrow();
        update_hyprland_table(lua, &api, &data)?;
    }

    {
        let snapshot = snapshot.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let errors = snapshot.borrow_mut().update_all();

            {
                let data = snapshot.borrow();
                update_hyprland_table(lua, &api_table, &data)?;
            }

            let result = lua.create_table()?;

            for (index, error) in errors.iter().enumerate() {
                result.set(index + 1, error.as_str())?;
            }

            Ok(result)
        })?;

        api.set("update", update)?;
    }

    {
        let snapshot = snapshot.clone();

        let function = lua.create_function(move |lua, address: String| {
            let data = snapshot.borrow();

            match data.window_by_address.get(&address) {
                Some(window) => json_to_lua(lua, window),
                None => Ok(Value::Nil),
            }
        })?;

        api.set("getWindow", function)?;
    }

    {
        let function = lua.create_function(move |_, address: String| {
            HyprlandSnapshot::focus_window(&address).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("focusWindow", function)?;
    }

    {
        let snapshot = snapshot.clone();

        let function = lua.create_function(move |lua, id: i64| {
            let data = snapshot.borrow();

            match data.workspace_by_id.get(&id) {
                Some(workspace) => json_to_lua(lua, workspace),
                None => Ok(Value::Nil),
            }
        })?;

        api.set("getWorkspace", function)?;
    }

    {
        let snapshot = snapshot.clone();

        let function = lua.create_function(move |lua, id: i64| {
            let data = snapshot.borrow();

            match data.biggest_window_for_workspace(id) {
                Some(window) => json_to_lua(lua, &window),
                None => Ok(Value::Nil),
            }
        })?;

        api.set("biggestWindowForWorkspace", function)?;
    }

    {
        let function = lua.create_function(move |_, id: i64| {
            HyprlandSnapshot::focus_workspace(id).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("focusWorkspace", function)?;
    }

    lua.globals().set("Hyprland", api)?;

    Ok(())
}

fn update_hyprland_table(
    lua: &Lua,
    table: &Table,
    snapshot: &HyprlandSnapshot,
) -> mlua::Result<()> {
    table.set("windowList", json_array_to_lua(lua, &snapshot.window_list)?)?;

    let addresses = lua.create_table()?;

    for (index, address) in snapshot.addresses.iter().enumerate() {
        addresses.set(index + 1, address.as_str())?;
    }

    table.set("addresses", addresses)?;

    let window_by_address = lua.create_table()?;

    for (address, window) in &snapshot.window_by_address {
        window_by_address.set(address.as_str(), json_to_lua(lua, window)?)?;
    }

    table.set("windowByAddress", window_by_address)?;

    table.set("workspaces", json_array_to_lua(lua, &snapshot.workspaces)?)?;

    let workspace_ids = lua.create_table()?;

    for (index, id) in snapshot.workspace_ids.iter().enumerate() {
        workspace_ids.set(index + 1, *id)?;
    }

    table.set("workspaceIds", workspace_ids)?;

    let workspace_by_id = lua.create_table()?;

    for (id, workspace) in &snapshot.workspace_by_id {
        workspace_by_id.set(*id, json_to_lua(lua, workspace)?)?;
    }

    table.set("workspaceById", workspace_by_id)?;

    let active_workspace = match &snapshot.active_workspace {
        Some(workspace) => json_to_lua(lua, workspace)?,
        None => Value::Nil,
    };

    table.set("activeWorkspace", active_workspace)?;

    table.set("monitors", json_array_to_lua(lua, &snapshot.monitors)?)?;
    table.set("layers", json_to_lua(lua, &snapshot.layers)?)?;
    table.set("activeFloatingWindow", snapshot.active_floating_window)?;

    Ok(())
}

fn json_array_to_lua(lua: &Lua, items: &[serde_json::Value]) -> mlua::Result<Table> {
    let table = lua.create_table()?;

    for (index, item) in items.iter().enumerate() {
        table.set(index + 1, json_to_lua(lua, item)?)?;
    }

    Ok(table)
}

// ---------- API de batería ----------

fn register_battery(lua: &Lua, service: BatteryService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    api.set("low", 20)?;
    api.set("critical", 10)?;
    api.set("suspend", 5)?;
    api.set("full", 95)?;

    update_battery_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_battery_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    lua.globals().set("Battery", api)?;

    Ok(())
}

fn update_battery_table(_lua: &Lua, table: &Table, snapshot: &BatterySnapshot) -> mlua::Result<()> {
    let available = snapshot.available;
    let percentage = snapshot.percentage;

    let low: f64 = table.get("low")?;
    let critical: f64 = table.get("critical")?;
    let suspend: f64 = table.get("suspend")?;
    let full: f64 = table.get("full")?;

    let is_low = available && percentage <= low;
    let is_critical = available && percentage <= critical;
    let is_suspending = available && percentage <= suspend;
    let is_full = available && percentage >= full;

    table.set("available", available)?;
    table.set("percentage", percentage)?;
    table.set("status", snapshot.status.as_str())?;

    table.set("isCharging", snapshot.is_charging)?;
    table.set("isPluggedIn", snapshot.is_plugged_in)?;
    table.set("isDischarging", snapshot.is_discharging)?;
    table.set("isFull", snapshot.is_full)?;

    table.set("isLow", is_low)?;
    table.set("isCritical", is_critical)?;
    table.set("isSuspending", is_suspending)?;

    table.set("isLowAndNotCharging", is_low && !snapshot.is_charging)?;

    table.set(
        "isCriticalAndNotCharging",
        is_critical && !snapshot.is_charging,
    )?;

    table.set(
        "isSuspendingAndNotCharging",
        is_suspending && !snapshot.is_charging,
    )?;

    table.set("isFullAndCharging", is_full && snapshot.is_charging)?;

    table.set("energyRate", snapshot.energy_rate)?;
    table.set("timeToEmpty", snapshot.time_to_empty)?;
    table.set("timeToFull", snapshot.time_to_full)?;
    table.set("health", snapshot.health)?;

    Ok(())
}

// ---------- API de red ----------

fn register_network(lua: &Lua, service: NetworkService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_network_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_network_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();

        let refresh = lua.create_function(move |_, ()| {
            service.refresh().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, enabled: bool| {
            service.enable_wifi(enabled).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("enableWifi", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| {
            service.toggle_wifi().map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("toggleWifi", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| {
            service.scan().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("scan", function)?;
    }

    {
        let service = service.clone();

        let function =
            lua.create_function(move |_, (ssid, password): (String, Option<String>)| {
                service
                    .connect(&ssid, password.as_deref())
                    .map_err(mlua::Error::runtime)?;

                Ok(true)
            })?;

        api.set("connect", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| {
            service.disconnect().map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("disconnect", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, uuid: String| {
            service.forget(&uuid).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("forget", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, uuid: String| {
            service.connect_saved(&uuid).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("connectSaved", function)?;
    }

    lua.globals().set("Network", api)?;

    Ok(())
}

fn update_network_table(lua: &Lua, table: &Table, snapshot: &NetworkSnapshot) -> mlua::Result<()> {
    table.set("available", snapshot.available)?;
    table.set("wifiEnabled", snapshot.wifi_enabled)?;
    table.set("wifiScanning", snapshot.wifi_scanning)?;
    table.set("ethernetConnected", snapshot.ethernet_connected)?;
    table.set("vpnActive", snapshot.vpn_active)?;

    table.set("networkName", snapshot.network_name.as_str())?;
    table.set("networkType", snapshot.network_type.as_str())?;
    table.set("signalStrength", snapshot.signal_strength)?;
    table.set("security", snapshot.security.as_str())?;

    table.set("downloadSpeed", snapshot.download_speed)?;
    table.set("uploadSpeed", snapshot.upload_speed)?;

    let wifi_networks = lua.create_table()?;

    for (index, network) in snapshot.wifi_networks.iter().enumerate() {
        let item = lua.create_table()?;

        item.set("ssid", network.ssid.as_str())?;
        item.set("signal", network.signal)?;
        item.set("security", network.security.as_str())?;
        item.set("active", network.active)?;
        item.set("saved", network.saved)?;

        wifi_networks.set(index + 1, item)?;
    }

    table.set("wifiNetworks", wifi_networks)?;

    let saved_networks = lua.create_table()?;

    for (index, network) in snapshot.saved_networks.iter().enumerate() {
        let item = lua.create_table()?;

        item.set("uuid", network.uuid.as_str())?;
        item.set("ssid", network.ssid.as_str())?;
        item.set("security", network.security.as_str())?;
        item.set("autoconnect", network.autoconnect)?;

        saved_networks.set(index + 1, item)?;
    }

    table.set("savedNetworks", saved_networks)?;

    Ok(())
}

// ---------- API de Bluetooth ----------

fn register_bluetooth(lua: &Lua, service: BluetoothService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_bluetooth_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_bluetooth_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();

        let refresh = lua.create_function(move |_, ()| {
            service.refresh().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    {
        let service = service.clone();

        let enable = lua.create_function(move |_, enabled: bool| {
            service.enable(enabled).map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("enable", enable)?;
    }

    {
        let service = service.clone();

        let toggle = lua.create_function(move |_, ()| {
            service.toggle().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("toggle", toggle)?;
    }

    {
        let service = service.clone();

        let scan = lua.create_function(move |_, ()| {
            service.scan().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("scan", scan)?;
    }

    {
        let service = service.clone();

        let connect = lua.create_function(move |_, address: String| {
            service.connect(&address).map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("connect", connect)?;
    }

    {
        let service = service.clone();

        let disconnect = lua.create_function(move |_, address: Option<String>| {
            service
                .disconnect(address.as_deref())
                .map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("disconnect", disconnect)?;
    }

    {
        let service = service.clone();

        let forget = lua.create_function(move |_, address: String| {
            service.forget(&address).map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("forget", forget)?;
    }

    lua.globals().set("Bluetooth", api)?;

    Ok(())
}

fn bluetooth_device_to_lua(lua: &Lua, device: &BluetoothDevice) -> mlua::Result<Table> {
    let item = lua.create_table()?;
    item.set("address", device.address.as_str())?;
    item.set("name", device.name.as_str())?;
    item.set("icon", device.icon.as_str())?;
    item.set("connected", device.connected)?;
    item.set("paired", device.paired)?;
    item.set("trusted", device.trusted)?;
    item.set("rssi", device.rssi)?;
    Ok(item)
}

fn update_bluetooth_table(
    lua: &Lua,
    table: &Table,
    snapshot: &BluetoothSnapshot,
) -> mlua::Result<()> {
    table.set("available", snapshot.available)?;
    table.set("powered", snapshot.powered)?;
    table.set("scanning", snapshot.scanning)?;
    table.set("controllerName", snapshot.controller_name.as_str())?;
    table.set("busy", snapshot.busy)?;
    table.set("lastError", snapshot.last_error.as_str())?;

    match &snapshot.connected_device {
        Some(device) => table.set("connectedDevice", bluetooth_device_to_lua(lua, device)?)?,
        None => table.set("connectedDevice", Value::Nil)?,
    }

    let paired_devices = lua.create_table()?;
    for (index, device) in snapshot.paired_devices.iter().enumerate() {
        paired_devices.set(index + 1, bluetooth_device_to_lua(lua, device)?)?;
    }
    table.set("pairedDevices", paired_devices)?;

    let available_devices = lua.create_table()?;
    for (index, device) in snapshot.available_devices.iter().enumerate() {
        available_devices.set(index + 1, bluetooth_device_to_lua(lua, device)?)?;
    }
    table.set("availableDevices", available_devices)?;

    Ok(())
}

// ---------- API de tiempo, calendario y clima ----------

fn register_datetime(lua: &Lua, service: TimeService) -> mlua::Result<()> {
    let api = lua.create_table()?;

    update_time_table(lua, &api, &service.snapshot())?;

    {
        let service = service.clone();
        let api_table = api.clone();

        let update = lua.create_function(move |lua, ()| {
            let snapshot = service.snapshot();
            update_time_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("update", update)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let refresh = lua.create_function(move |lua, ()| {
            service.refresh().map_err(mlua::Error::runtime)?;
            let snapshot = service.snapshot();
            update_time_table(lua, &api_table, &snapshot)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    lua.globals().set("Time", api)?;

    Ok(())
}

fn update_time_table(lua: &Lua, table: &Table, snapshot: &TimeSnapshot) -> mlua::Result<()> {
    table.set("mode", snapshot.mode.as_str())?;
    table.set("display", snapshot.display.as_str())?;

    table.set("time", snapshot.time.as_str())?;
    table.set("hour", snapshot.hour.as_str())?;
    table.set("minutes", snapshot.minutes.as_str())?;
    table.set("meridiem", snapshot.meridiem.as_str())?;

    table.set("date", snapshot.date.as_str())?;
    table.set("shortDate", snapshot.short_date.as_str())?;
    table.set("calendarTitle", snapshot.calendar_title.as_str())?;

    table.set("year", snapshot.year)?;
    table.set("month", snapshot.month)?;
    table.set("day", snapshot.day)?;
    table.set("weekday", snapshot.weekday)?;
    table.set("daysInMonth", snapshot.days_in_month)?;

    let calendar_days = lua.create_table()?;
    for (index, item) in snapshot.calendar_days.iter().enumerate() {
        let day_table = lua.create_table()?;
        day_table.set("day", item.day)?;
        day_table.set("month", item.month)?;
        day_table.set("year", item.year)?;
        day_table.set("inCurrentMonth", item.in_current_month)?;
        day_table.set("isToday", item.is_today)?;
        calendar_days.set(index + 1, day_table)?;
    }
    table.set("calendarDays", calendar_days)?;

    table.set("uptime", snapshot.uptime.as_str())?;
    table.set("uptimeSeconds", snapshot.uptime_seconds)?;

    let weather_table = lua.create_table()?;
    weather_table.set("available", snapshot.weather.available)?;
    weather_table.set("city", snapshot.weather.city.as_str())?;
    weather_table.set("temperature", snapshot.weather.temperature)?;
    weather_table.set("apparentTemperature", snapshot.weather.apparent_temperature)?;
    weather_table.set("weatherCode", snapshot.weather.weather_code)?;
    weather_table.set("condition", snapshot.weather.condition.as_str())?;
    weather_table.set("icon", snapshot.weather.icon.as_str())?;
    weather_table.set("isDay", snapshot.weather.is_day)?;
    table.set("weather", weather_table)?;

    Ok(())
}

// ---------- API de aplicaciones ----------

fn application_to_lua(lua: &Lua, application: &Application) -> mlua::Result<Table> {
    let table = lua.create_table()?;

    table.set("id", application.id.as_str())?;
    table.set("name", application.name.as_str())?;

    table.set("description", application.description.as_deref())?;

    table.set("icon", application.icon.as_deref())?;
    table.set("exec", application.exec.as_str())?;

    table.set(
        "desktopFile",
        application.desktop_file.to_string_lossy().as_ref(),
    )?;

    table.set("terminal", application.terminal)?;

    let categories = lua.create_table()?;

    for (index, category) in application.categories.iter().enumerate() {
        categories.set(index + 1, category.as_str())?;
    }

    table.set("categories", categories)?;

    Ok(table)
}

fn applications_to_lua(lua: &Lua, applications: &[Application]) -> mlua::Result<Table> {
    let table = lua.create_table()?;

    for (index, application) in applications.iter().enumerate() {
        table.set(index + 1, application_to_lua(lua, application)?)?;
    }

    Ok(table)
}

fn register_applications(lua: &Lua, service: Rc<RefCell<ApplicationsService>>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    {
        let applications = service.borrow().list();

        api.set("items", applications_to_lua(lua, &applications)?)?;
        api.set("count", applications.len())?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |lua, query: Option<String>| {
            let service = service.borrow();

            let applications = match query {
                Some(query) if !query.trim().is_empty() => service.search(&query),
                _ => service.list(),
            };

            applications_to_lua(lua, &applications)
        })?;

        api.set("list", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |lua, query: String| {
            let applications = service.borrow().search(&query);
            applications_to_lua(lua, &applications)
        })?;

        api.set("search", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |lua, id: String| {
            let service = service.borrow();

            match service.get(&id) {
                Some(application) => Ok(Value::Table(application_to_lua(lua, &application)?)),
                None => Ok(Value::Nil),
            }
        })?;

        api.set("get", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            service.borrow().launch(&id).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("launch", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            let service = service.borrow();
            let Some(application) = service.get(&id) else {
                return Ok(None::<String>);
            };

            let Some(icon) = application.icon.as_deref() else {
                return Ok(None::<String>);
            };

            match assets::system_icon(icon) {
                Ok(path) => Ok(Some(path.to_string_lossy().into_owned())),
                Err(_) => Ok(None::<String>),
            }
        })?;

        api.set("icon", function)?;
    }

    {
        let service = service.clone();
        let api_table = api.clone();

        let function = lua.create_function(move |lua, ()| {
            let mut service = service.borrow_mut();

            service.refresh();

            let applications = service.list();
            let count = applications.len();

            let table = applications_to_lua(lua, &applications)?;

            api_table.set("items", table)?;
            api_table.set("count", count)?;

            Ok(count)
        })?;

        api.set("refresh", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| Ok(service.borrow().count()))?;

        api.set("count", function)?;
    }

    {
        let service = service.clone();

        let function =
            lua.create_function(move |_, id: String| Ok(service.borrow().contains(&id)))?;

        api.set("contains", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |lua, ()| {
            let pinned = service.borrow().pinned().map_err(mlua::Error::runtime)?;

            let table = lua.create_table()?;

            for (index, id) in pinned.iter().enumerate() {
                table.set(index + 1, id.as_str())?;
            }

            Ok(table)
        })?;

        api.set("pinned", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            service
                .borrow()
                .is_pinned(&id)
                .map_err(mlua::Error::runtime)
        })?;

        api.set("isPinned", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            service.borrow().pin(&id).map_err(mlua::Error::runtime)
        })?;

        api.set("pin", function)?;
    }

    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            service.borrow().unpin(&id).map_err(mlua::Error::runtime)
        })?;

        api.set("unpin", function)?;
    }

    lua.globals().set("Applications", api)?;

    Ok(())
}

// ---------- API de menús ----------

fn register_menu(lua: &Lua, state: Rc<RefCell<MenuState>>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    {
        let state = state.clone();

        api.set(
            "open",
            lua.create_function(move |_, name: String| {
                state.borrow_mut().requests.push(MenuRequest::Open(name));

                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "close",
            lua.create_function(move |_, ()| {
                state.borrow_mut().requests.push(MenuRequest::Close);

                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "toggle",
            lua.create_function(move |_, name: String| {
                state.borrow_mut().requests.push(MenuRequest::Toggle(name));

                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "isOpen",
            lua.create_function(move |_, name: Option<String>| {
                let state = state.borrow();

                Ok(match (&state.open, name) {
                    (Some(open), Some(name)) => *open == name,
                    (Some(_), None) => true,
                    (None, _) => false,
                })
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "setContext",
            lua.create_function(move |_, id: String| {
                state.borrow_mut().context = Some(id);
                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "getContext",
            lua.create_function(move |_, ()| Ok(state.borrow().context.clone()))?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "clearContext",
            lua.create_function(move |_, ()| {
                state.borrow_mut().context = None;
                Ok(true)
            })?,
        )?;
    }

    lua.globals().set("Menu", api)?;

    Ok(())
}

// ---------- API de ventanas ----------

fn register_window(lua: &Lua, state: Rc<RefCell<WindowState>>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    {
        let state = state.clone();

        api.set(
            "open",
            lua.create_function(move |_, name: String| {
                state.borrow_mut().requests.push(WindowRequest::Open(name));

                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "close",
            lua.create_function(move |_, name: String| {
                state.borrow_mut().requests.push(WindowRequest::Close(name));

                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "toggle",
            lua.create_function(move |_, name: String| {
                state
                    .borrow_mut()
                    .requests
                    .push(WindowRequest::Toggle(name));

                Ok(true)
            })?,
        )?;
    }

    {
        let state = state.clone();

        api.set(
            "isOpen",
            lua.create_function(move |_, name: String| Ok(state.borrow().open.contains(&name)))?,
        )?;
    }

    lua.globals().set("Window", api)?;

    Ok(())
}

// ---------- Configuración de ventanas ----------

fn parse_window_kind(w: &Table) -> mlua::Result<WindowKind> {
    if let Some(is_toplevel) = w
        .get::<Option<bool>>("toplevel")?
        .or(w.get::<Option<bool>>("xdg_toplevel")?)
        .or(w.get::<Option<bool>>("xdgToplevel")?)
    {
        if is_toplevel {
            return Ok(WindowKind::Toplevel);
        }
    }

    if let Some(kind) = opt_str(w, "kind")? {
        match kind.trim().to_lowercase().as_str() {
            "toplevel" | "xdg_toplevel" | "xdg-toplevel" | "window" | "normal" => {
                return Ok(WindowKind::Toplevel);
            }
            "layer" | "layer_shell" | "layer-shell" => {
                return Ok(WindowKind::Layer);
            }
            "lock" | "session-lock" | "session_lock" | "ext-session-lock" => {
                return Ok(WindowKind::Lock);
            }
            other => {
                return Err(mlua::Error::runtime(format!(
                    "window.kind: valor desconocido `{other}` (usa \"layer\", \"toplevel\" o \"lock\")"
                )));
            }
        }
    }

    Ok(WindowKind::Layer)
}

fn parse_window(w: Option<&Table>, name: &str) -> mlua::Result<WindowCfg> {
    let mut window = WindowCfg::default();

    if let Some(w) = w {
        window.kind = parse_window_kind(w)?;

        window.app_id = opt_str(w, "app_id")?
            .or(opt_str(w, "appId")?)
            .or_else(|| {
                if window.kind == WindowKind::Toplevel {
                    Some(format!("revelation-{name}"))
                } else {
                    None
                }
            });

        window.title = opt_str(w, "title")?;

        if let Some(v) = w.get::<Option<bool>>("decorations")? {
            window.decorations = v;
        }

        if let Some(v) = w.get::<Option<String>>("layer")? {
            window.layer = v;
        }

        if let Some(v) = w.get::<Option<String>>("anchor")? {
            window.anchor = v;
        }

        if let Some(v) = opt_str(w, "output")?.or(opt_str(w, "monitor")?) {
            window.output = Some(v);
        }

        if let Some(v) = w.get::<Option<u32>>("width")? {
            window.width = v;
        }

        if let Some(v) = w.get::<Option<u32>>("height")? {
            window.height = v;
        }

        if let Some(v) = w
            .get::<Option<u32>>("exclusiveWidth")?
            .or(w.get::<Option<u32>>("exclusive_width")?)
        {
            window.exclusive_width = Some(v);
        }

        if let Some(v) = w
            .get::<Option<u32>>("exclusiveHeight")?
            .or(w.get::<Option<u32>>("exclusive_height")?)
        {
            window.exclusive_height = Some(v);
        }

        if let Some(v) = w.get::<Option<bool>>("exclusive")? {
            window.exclusive = v;
        }

        if let Some(v) = w.get::<Option<bool>>("interactive")? {
            window.interactive = v;
        }
    }

    if window.kind == WindowKind::Toplevel {
        window.exclusive = false;
        window.interactive = true;
        window.open = false;
    } else if window.kind == WindowKind::Lock {
        window.exclusive = true;
        window.interactive = true;
        window.open = false;
    }

    if let Some(w) = w {
        if let Some(v) = w
            .get::<Option<bool>>("open")?
            .or(w.get::<Option<bool>>("visible")?)
        {
            window.open = v;
        }
    }

    window.live = window.kind == WindowKind::Toplevel
        || window.kind == WindowKind::Lock
        || (window.layer != "background" && name != "background");

    if let Some(w) = w {
        if let Some(v) = w.get::<Option<bool>>("live")? {
            window.live = v;
        }
    }

    Ok(window)
}

fn parse_popup(module: &Table, w: &Table, render_fn: Function) -> mlua::Result<PopupSpec> {
    let name = match opt_str(w, "name")? {
        Some(name) => name,
        None => opt_str(module, "name")?.ok_or_else(|| {
            mlua::Error::runtime("un menú necesita `name` (en el módulo o dentro de `window`)")
        })?,
    };

    let mut cfg = PopupCfg::default();

    if let Some(v) = opt_str(w, "layer")? {
        cfg.layer = v;
    }

    if let Some(v) = opt_str(w, "anchor")? {
        cfg.anchor = v;
    }

    if let Some(v) = w.get::<Option<u32>>("width")? {
        cfg.width = Some(v);
    }

    let margin = parse_spacing(w, "margin")?;

    cfg.margin = (
        margin.top.round() as i32,
        margin.right.round() as i32,
        margin.bottom.round() as i32,
        margin.left.round() as i32,
    );

    if let Some(v) = opt_str(w, "attach")? {
        cfg.attach_button = v == "button";
    }

    if let Some(offset) = w.get::<Option<Table>>("offset")? {
        cfg.offset = (
            offset.get::<Option<i32>>("x")?.unwrap_or(0),
            offset.get::<Option<i32>>("y")?.unwrap_or(0),
        );
    }

    if let Some(v) = opt_str(w, "close_on_select")? {
        cfg.close_on_select = v == "true";
    } else if let Some(v) = w.get::<Option<bool>>("close_on_select")? {
        cfg.close_on_select = v;
    }

    if let Some(v) = w.get::<Option<bool>>("keyboard")? {
        cfg.keyboard = v;
    }

    Ok(PopupSpec {
        name,
        cfg,
        render_fn,
    })
}

// ---------- Nodo de error ----------

fn error_node(msg: &str) -> Node {
    Node::Container(Container {
        kind: Kind::Row,
        width: Dim::Auto,
        height: Dim::Auto,
        gap: 0.0,
        padding: ui::Spacing::all(10.0),
        margin: ui::Spacing::default(),
        background: Some([20, 20, 20, 230]),
        border_color: None,
        border_center_color: None,
        border_width: 0.0,
        radius: 0.0,
        clip: false,
        align: Align::Center,
        justify: Justify::Start,
        children: vec![Node::text(
            format!("revelation: {msg}"),
            14.0,
            [255, 110, 110, 255],
            "sans-serif".into(),
            400,
            false,
            0.0,
            TextAlign::Left,
            true,
            None,
        )],
    })
}

// ---------- Lua → árbol de Rust ----------

fn opt_string_loose(t: &Table, key: &str) -> mlua::Result<Option<String>> {
    match t.get::<Value>(key)? {
        Value::Nil | Value::Boolean(_) => Ok(None),
        Value::String(s) => Ok(Some(s.to_str()?.to_string())),
        Value::Integer(i) => Ok(Some(i.to_string())),
        Value::Number(n) => Ok(Some(n.to_string())),
        other => Err(mlua::Error::runtime(format!(
            "{key}: tipo inesperado ({})",
            other.type_name()
        ))),
    }
}

fn opt_bool_or_wrap(t: &Table, key: &str) -> mlua::Result<bool> {
    match t.get::<Value>(key)? {
        Value::Nil => Ok(false),
        Value::Boolean(b) => Ok(b),
        Value::String(s) => match s.to_str()?.trim().to_lowercase().as_str() {
            "true" | "1" | "yes" | "word" | "char" | "wrap" => Ok(true),
            "false" | "0" | "no" | "none" | "nowrap" => Ok(false),
            other => Err(mlua::Error::runtime(format!(
                "{key}: valor inválido \"{other}\""
            ))),
        },
        other => Err(mlua::Error::runtime(format!(
            "{key}: tipo inesperado ({})",
            other.type_name()
        ))),
    }
}

fn opt_f32(t: &Table, key: &str) -> mlua::Result<Option<f32>> {
    t.get::<Option<f32>>(key)
}

fn parse_spacing(t: &Table, key: &str) -> mlua::Result<ui::Spacing> {
    let value: Value = t.get(key)?;

    match value {
        Value::Nil => Ok(ui::Spacing::default()),

        Value::Integer(value) => Ok(ui::Spacing::all(value as f32)),

        Value::Number(value) => Ok(ui::Spacing::all(value as f32)),

        Value::Table(sides) => Ok(ui::Spacing {
            top: sides.get::<Option<f32>>("top")?.unwrap_or(0.0),
            right: sides.get::<Option<f32>>("right")?.unwrap_or(0.0),
            bottom: sides.get::<Option<f32>>("bottom")?.unwrap_or(0.0),
            left: sides.get::<Option<f32>>("left")?.unwrap_or(0.0),
        }),

        _ => Err(mlua::Error::runtime(format!(
            "{key}: se esperaba un número o una tabla con top, right, bottom y left"
        ))),
    }
}

fn parse_button_padding(t: &Table) -> mlua::Result<f32> {
    match t.get::<Value>("padding")? {
        Value::Nil => Ok(8.0),
        Value::Integer(v) => Ok(v as f32),
        Value::Number(v) => Ok(v as f32),
        Value::Table(sides) => {
            let top = sides.get::<Option<f32>>("top")?.unwrap_or(0.0);
            let bottom = sides.get::<Option<f32>>("bottom")?.unwrap_or(0.0);
            let left = sides.get::<Option<f32>>("left")?.unwrap_or(0.0);
            let right = sides.get::<Option<f32>>("right")?.unwrap_or(0.0);
            Ok(((top + bottom) * 0.5).max((left + right) * 0.5))
        }
        _ => Ok(8.0),
    }
}

fn parse_dim(t: &Table, key: &str) -> mlua::Result<Dim> {
    let Some(s) = opt_string_loose(t, key)? else {
        return Ok(Dim::Auto);
    };

    let s = s.trim();

    let bad = || {
        mlua::Error::runtime(format!(
            "{key}: valor inválido \"{s}\" (usa un número, \"fill\" o un porcentaje como \"50%\")"
        ))
    };

    if s == "auto" {
        return Ok(Dim::Auto);
    }

    if s == "fill" || s == "parent" {
        return Ok(Dim::Fill);
    }

    if let Some(p) = s.strip_suffix('%') {
        return p
            .trim()
            .parse::<f32>()
            .map(|value| Dim::Percent(value / 100.0))
            .map_err(|_| bad());
    }

    s.parse::<f32>().map(Dim::Px).map_err(|_| bad())
}

fn parse_dims(t: &Table) -> mlua::Result<(Dim, Dim)> {
    let mut width = parse_dim(t, "width")?;
    let mut height = parse_dim(t, "height")?;

    if t.get::<Option<bool>>("fill")? == Some(true) {
        if width == Dim::Auto {
            width = Dim::Fill;
        }

        if height == Dim::Auto {
            height = Dim::Fill;
        }
    }

    Ok((width, height))
}

fn opt_str(t: &Table, key: &str) -> mlua::Result<Option<String>> {
    opt_string_loose(t, key)
}

fn opt_color(t: &Table, keys: &[&str]) -> mlua::Result<Option<[u8; 4]>> {
    for key in keys {
        if let Some(value) = opt_string_loose(t, key)? {
            if let Some(color) = ui::parse_color(&value) {
                return Ok(Some(color));
            }
        }
    }

    Ok(None)
}

fn parse_align(s: Option<String>, default: Align) -> Align {
    match s.as_deref() {
        Some("start") => Align::Start,
        Some("center") => Align::Center,
        Some("end") => Align::End,
        Some("stretch") => Align::Stretch,
        _ => default,
    }
}

fn parse_justify(s: Option<String>, default: Justify) -> Justify {
    match s.as_deref() {
        Some("start") => Justify::Start,
        Some("center") => Justify::Center,
        Some("end") => Justify::End,
        Some("space-between") | Some("space_between") => Justify::SpaceBetween,
        _ => default,
    }
}

fn parse_text_align(s: Option<String>) -> TextAlign {
    match s.as_deref() {
        Some("center") => TextAlign::Center,
        Some("right") | Some("end") => TextAlign::Right,
        _ => TextAlign::Left,
    }
}

fn parse_button_text_align(s: Option<String>) -> TextAlign {
    match s.as_deref() {
        Some("left") | Some("start") => TextAlign::Left,
        Some("center") => TextAlign::Center,
        Some("right") | Some("end") => TextAlign::Right,
        _ => TextAlign::Center,
    }
}

fn parse_children(t: &Table) -> mlua::Result<Vec<Node>> {
    let mut children = Vec::new();

    if let Some(list) = t.get::<Option<Table>>("children")? {
        for value in list.sequence_values::<Table>() {
            children.push(parse_node(&value?)?);
        }
    }

    Ok(children)
}

// ---------- Posicionamiento absoluto ----------

fn parse_offset(t: &Table, key: &str) -> mlua::Result<Option<Offset>> {
    let Some(s) = opt_string_loose(t, key)? else {
        return Ok(None);
    };

    let s = s.trim();

    let bad = || {
        mlua::Error::runtime(format!(
            "{key}: valor inválido \"{s}\" (usa un número o un porcentaje como \"50%\")"
        ))
    };

    if let Some(p) = s.strip_suffix('%') {
        return p
            .trim()
            .parse::<f32>()
            .map(|value| Some(Offset::Percent(value / 100.0)))
            .map_err(|_| bad());
    }

    s.parse::<f32>()
        .map(|value| Some(Offset::Px(value)))
        .map_err(|_| bad())
}

fn parse_node(t: &Table) -> mlua::Result<Node> {
    let node = parse_node_kind(t)?;

    match opt_str(t, "position")?.as_deref() {
        None | Some("static") => Ok(node),

        Some("absolute") => {
            let inset = parse_offset(t, "inset")?;

            let top = parse_offset(t, "top")?.or(inset);
            let right = parse_offset(t, "right")?.or(inset);
            let bottom = parse_offset(t, "bottom")?.or(inset);
            let left = parse_offset(t, "left")?.or(inset);

            let z_index = match t.get::<Option<i32>>("z_index")? {
                Some(value) => value,
                None => t.get::<Option<i32>>("zIndex")?.unwrap_or(0),
            };

            Ok(Node::Absolute(AbsoluteNode {
                node: Box::new(node),
                top,
                right,
                bottom,
                left,
                z_index,
            }))
        }

        Some(other) => Err(mlua::Error::runtime(format!(
            "position: valor desconocido `{other}` (usa \"absolute\" o \"static\")"
        ))),
    }
}

// ---------- Contenedores ----------

fn parse_container(t: &Table, kind: Kind, allow_background: bool) -> mlua::Result<Node> {
    let (default_align, default_justify) = match kind {
        Kind::Stack => (Align::Start, Justify::Start),
        _ => (Align::Center, Justify::Start),
    };

    let gap = match opt_f32(t, "gap")? {
        Some(gap) => gap,
        None => opt_f32(t, "spacing")?.unwrap_or(0.0),
    };

    let (width, height) = parse_dims(t)?;

    Ok(Node::Container(Container {
        kind,
        width,
        height,
        gap,
        padding: parse_spacing(t, "padding")?,
        margin: parse_spacing(t, "margin")?,
        background: if allow_background {
            opt_color(t, &["background", "color"])?
        } else {
            None
        },
        border_color: if allow_background {
            opt_color(t, &["border_color", "borderColor"])?
        } else {
            None
        },
        border_center_color: if allow_background {
            opt_color(t, &["border_center_color", "borderCenterColor"])?
        } else {
            None
        },
        border_width: opt_f32(t, "border_width")?
            .or(opt_f32(t, "borderWidth")?)
            .unwrap_or(1.0),
        radius: opt_f32(t, "radius")?.unwrap_or(0.0),
        clip: t.get::<Option<bool>>("clip")?.unwrap_or(false),
        align: parse_align(opt_str(t, "align")?, default_align),
        justify: parse_justify(opt_str(t, "justify")?, default_justify),
        children: parse_children(t)?,
    }))
}

fn parse_container_kind(s: Option<String>) -> Kind {
    match s.as_deref() {
        Some("row") => Kind::Row,
        Some("stack") | Some("rectangle") => Kind::Stack,
        _ => Kind::Column,
    }
}

// ---------- Button ----------

fn parse_button(t: &Table) -> mlua::Result<Node> {
    let on_click = match t.get::<Option<Function>>("on_click")? {
        Some(function) => Some(function),
        None => t.get::<Option<Function>>("onClick")?,
    };
    let on_right_click = match t.get::<Option<Function>>("on_right_click")? {
        Some(function) => Some(function),
        None => t.get::<Option<Function>>("onRightClick")?,
    };

    let drag_index = t
        .get::<Option<usize>>("drag_index")?
        .or(t.get::<Option<usize>>("dragIndex")?)
        .map(|idx| idx.saturating_sub(1));

    let icon = match opt_str(t, "icon")? {
        Some(name) => Some(resolve_system_icon_fallback(&name)),
        None => None,
    };

    let (width, height) = parse_dims(t)?;

    let text = opt_str(t, "text")?.unwrap_or_default();
    let size = opt_f32(t, "size")?.unwrap_or(16.0);
    let font_family = opt_str(t, "font")?.unwrap_or_else(|| "sans-serif".into());

    let text_measured = if text.is_empty() {
        (0.0, 0.0)
    } else {
        font::measure_styled(&text, size, &font_family, 400, false, 0.0)
    };

    let children = parse_children(t)?;

    Ok(Node::Button(Button {
        text,
        size,
        font: font_family,
        text_measured,
        icon,
        icon_size: opt_f32(t, "icon_size")?.unwrap_or(16.0),
        width,
        height,
        padding: parse_button_padding(t)?,
        text_align: parse_button_text_align(opt_str(t, "text_align")?.or(opt_str(t, "align")?)),
        radius: opt_f32(t, "radius")?.unwrap_or(8.0),
        color: opt_color(t, &["color"])?.unwrap_or([255, 255, 255, 26]),
        hover_color: opt_color(t, &["hover_color"])?.unwrap_or([255, 255, 255, 56]),
        pressed_color: opt_color(t, &["pressed_color"])?.unwrap_or([255, 255, 255, 90]),
        text_color: opt_color(t, &["text_color"])?.unwrap_or([255, 255, 255, 255]),
        command: opt_str(t, "command")?,
        on_click,
        on_right_click,
        drag_index,
        tooltip: opt_str(t, "tooltip")?,
        children,
    }))
}

// ---------- Tooltip ----------

fn parse_tooltip(t: &Table) -> mlua::Result<Node> {
    Ok(Node::Tooltip(TooltipNode {
        text: opt_str(t, "text")?.unwrap_or_default(),
        anchor_x: opt_f32(t, "anchor_x")?.or(opt_f32(t, "anchorX")?),
        anchor_y: opt_f32(t, "anchor_y")?.or(opt_f32(t, "anchorY")?),
        size: opt_f32(t, "size")?.unwrap_or(13.0),
        font: opt_str(t, "font")?.unwrap_or_else(|| "sans-serif".into()),
        padding_x: opt_f32(t, "padding_x")?
            .or(opt_f32(t, "paddingX")?)
            .unwrap_or(10.0),
        padding_y: opt_f32(t, "padding_y")?
            .or(opt_f32(t, "paddingY")?)
            .unwrap_or(5.0),
        radius: opt_f32(t, "radius")?.unwrap_or(8.0),
        arrow_width: opt_f32(t, "arrow_width")?
            .or(opt_f32(t, "arrowWidth")?)
            .unwrap_or(10.0),
        arrow_height: opt_f32(t, "arrow_height")?
            .or(opt_f32(t, "arrowHeight")?)
            .unwrap_or(6.0),
        background: opt_color(t, &["background", "color"])?.unwrap_or([24, 24, 28, 242]),
        text_color: opt_color(t, &["text_color", "textColor"])?.unwrap_or([245, 248, 250, 255]),
    }))
}

// ---------- Grid ----------

fn parse_grid(t: &Table) -> mlua::Result<Node> {
    let (width, height) = parse_dims(t)?;

    let columns = t.get::<Option<usize>>("columns")?.unwrap_or(1);

    if columns == 0 {
        return Err(mlua::Error::runtime(
            "Grid: columns debe ser mayor que cero",
        ));
    }

    let column_gap = opt_f32(t, "column_gap")?
        .or(opt_f32(t, "columnGap")?)
        .or(opt_f32(t, "gap")?)
        .unwrap_or(0.0);

    let row_gap = opt_f32(t, "row_gap")?
        .or(opt_f32(t, "rowGap")?)
        .or(opt_f32(t, "gap")?)
        .unwrap_or(0.0);

    Ok(Node::Grid(Grid {
        columns,
        cell_width: opt_f32(t, "cell_width")?.or(opt_f32(t, "cellWidth")?),
        cell_height: opt_f32(t, "cell_height")?.or(opt_f32(t, "cellHeight")?),
        column_gap,
        row_gap,
        width,
        height,
        padding: parse_spacing(t, "padding")?,
        margin: parse_spacing(t, "margin")?,
        children: parse_children(t)?,
    }))
}

// ---------- ScrollView ----------

fn parse_scroll_view(t: &Table) -> mlua::Result<Node> {
    let (width, height) = parse_dims(t)?;

    let child_table = match t.get::<Option<Table>>("child")? {
        Some(child) => Some(child),
        None => {
            let children = t.get::<Option<Table>>("children")?;

            match children {
                Some(children) => {
                    let mut values = children.sequence_values::<Table>();
                    let first = values.next().transpose()?;

                    if values.next().is_some() {
                        return Err(mlua::Error::runtime(
                            "ScrollView acepta un único hijo; coloca los elementos dentro de un Column",
                        ));
                    }

                    first
                }
                None => None,
            }
        }
    };

    let child = match child_table {
        Some(table) => parse_node(&table)?,
        None => {
            return Err(mlua::Error::runtime(
                "ScrollView necesita un hijo mediante `child` o `children`",
            ));
        }
    };

    Ok(Node::ScrollView(ScrollView {
        id: opt_str(t, "id")?.unwrap_or_else(|| "scroll-view".into()),
        width,
        height,
        scroll_y: opt_f32(t, "scroll_y")?
            .or(opt_f32(t, "scrollY")?)
            .unwrap_or(0.0),
        background: opt_color(t, &["background", "color"])?,
        radius: opt_f32(t, "radius")?.unwrap_or(0.0),
        padding: parse_spacing(t, "padding")?,
        child: Box::new(child),
    }))
}

// ---------- TextField ----------

fn parse_text_field(t: &Table) -> mlua::Result<Node> {
    let (width, height) = parse_dims(t)?;

    let value = opt_str(t, "value")?.unwrap_or_default();
    let placeholder = opt_str(t, "placeholder")?.unwrap_or_default();
    let password = t
        .get::<Option<bool>>("password")?
        .or(t.get::<Option<bool>>("masked")?)
        .unwrap_or(false);

    let background = opt_color(t, &["background", "color"])?.unwrap_or([30, 30, 30, 255]);

    let border_color =
        opt_color(t, &["border_color", "borderColor"])?.unwrap_or([100, 150, 255, 255]);

    let text_color = opt_color(t, &["text_color", "textColor"])?.unwrap_or([255, 255, 255, 255]);

    let placeholder_color =
        opt_color(t, &["placeholder_color", "placeholderColor"])?.unwrap_or([140, 140, 140, 255]);

    let cursor_color =
        opt_color(t, &["cursor_color", "cursorColor"])?.unwrap_or([255, 255, 255, 255]);

    Ok(Node::TextField(TextField {
        id: opt_str(t, "id")?.unwrap_or_else(|| "text-field".into()),
        value,
        placeholder,
        password,
        width,
        height,
        size: opt_f32(t, "size")?.unwrap_or(16.0),
        padding: opt_f32(t, "padding")?.unwrap_or(10.0),
        radius: opt_f32(t, "radius")?.unwrap_or(8.0),
        background,
        border_color,
        text_color,
        placeholder_color,
        cursor_color,
    }))
}

// ---------- Slider ----------

fn parse_slider(t: &Table) -> mlua::Result<Node> {
    let (width, height) = parse_dims(t)?;

    let min = opt_f32(t, "min")?.unwrap_or(0.0);
    let max = opt_f32(t, "max")?.unwrap_or(100.0);
    let value = opt_f32(t, "value")?.unwrap_or(min);
    let step = opt_f32(t, "step")?;

    let on_change = match t.get::<Option<Function>>("on_change")? {
        Some(function) => Some(function),
        None => t.get::<Option<Function>>("onChange")?,
    };

    Ok(Node::Slider(Slider {
        id: opt_str(t, "id")?.unwrap_or_else(|| "slider".into()),
        value,
        min,
        max,
        step,
        width,
        height,
        track_height: opt_f32(t, "track_height")?
            .or(opt_f32(t, "trackHeight")?)
            .unwrap_or(6.0),
        thumb_radius: opt_f32(t, "thumb_radius")?
            .or(opt_f32(t, "thumbRadius")?)
            .unwrap_or(8.0),
        track_color: opt_color(t, &["track_color", "trackColor", "background"])?
            .unwrap_or([255, 255, 255, 45]),
        active_color: opt_color(t, &["active_color", "activeColor", "color", "accent"])?
            .unwrap_or([127, 212, 236, 255]),
        thumb_color: opt_color(t, &["thumb_color", "thumbColor"])?
            .unwrap_or([255, 255, 255, 255]),
        on_change,
    }))
}

// ---------- Switch ----------

fn parse_switch(t: &Table) -> mlua::Result<Node> {
    let (width, height) = parse_dims(t)?;

    let value = t
        .get::<Option<bool>>("value")?
        .or(t.get::<Option<bool>>("checked")?)
        .or(t.get::<Option<bool>>("active")?)
        .unwrap_or(false);

    let on_change = match t.get::<Option<Function>>("on_change")? {
        Some(function) => Some(function),
        None => t
            .get::<Option<Function>>("onChange")?
            .or(t.get::<Option<Function>>("onToggle")?),
    };

    Ok(Node::Switch(Switch {
        id: opt_str(t, "id")?.unwrap_or_else(|| "switch".into()),
        value,
        width,
        height,
        thumb_padding: opt_f32(t, "thumb_padding")?
            .or(opt_f32(t, "thumbPadding")?)
            .unwrap_or(2.0),
        active_color: opt_color(t, &["active_color", "activeColor", "color", "accent"])?
            .unwrap_or([43, 130, 246, 255]),
        inactive_color: opt_color(
            t,
            &[
                "inactive_color",
                "inactiveColor",
                "track_color",
                "trackColor",
                "background",
            ],
        )?
        .unwrap_or([255, 255, 255, 46]),
        thumb_color: opt_color(t, &["thumb_color", "thumbColor"])?.unwrap_or([255, 255, 255, 255]),
        on_change,
    }))
}

// ---------- Rutas ----------

fn resolve_path(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        return PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest);
    }

    let path = PathBuf::from(p);

    if path.is_absolute() {
        path
    } else {
        config::dir().join(path)
    }
}

// ---------- SVG ----------

fn parse_svg(t: &Table) -> mlua::Result<Node> {
    let path = if let Some(path) = opt_str(t, "path")? {
        resolve_path(&path)
    } else if let Some(name) = opt_str(t, "icon")? {
        resolve_system_icon_fallback(&name)
    } else {
        return Err(mlua::Error::runtime("Svg necesita `path` o `icon`"));
    };

    let (width, height) = parse_dims(t)?;

    Ok(Node::Svg(SvgNode {
        path,
        width,
        height,
        color: opt_color(t, &["color"])?,
    }))
}

// ---------- Image ----------

fn parse_image(t: &Table) -> mlua::Result<Node> {
    let path = opt_str(t, "path")?
        .ok_or_else(|| mlua::Error::runtime("Image necesita la propiedad `path`"))?;

    let path = resolve_path(&path);

    let pixmap = assets::load_raster(&path).map_err(mlua::Error::runtime)?;

    let (width, height) = parse_dims(t)?;

    let fit = match opt_str(t, "fit")?.as_deref() {
        Some("contain") => ImageFit::Contain,
        Some("stretch") => ImageFit::Stretch,
        Some("cover") | None => ImageFit::Cover,
        Some(other) => {
            return Err(mlua::Error::runtime(format!(
                "Image: fit desconocido `{other}`. Usa cover, contain o stretch"
            )));
        }
    };

    Ok(Node::Image(ImageNode {
        pixmap,
        width,
        height,
        fit,
    }))
}

// ---------- Parse por tipo de componente ----------

fn parse_node_kind(t: &Table) -> mlua::Result<Node> {
    let kind: Option<String> = opt_str(t, "type")?;

    let kind = kind.ok_or_else(|| {
        mlua::Error::runtime("render() debe devolver un componente: Row{...}, Text{...}, etc.")
    })?;

    match kind.as_str() {
        "text" => {
            let bold = t.get::<Option<bool>>("bold")?.unwrap_or(false);

            let weight = t
                .get::<Option<u16>>("weight")?
                .unwrap_or(if bold { 700 } else { 400 });

            let align = parse_text_align(opt_str(t, "align")?.or(opt_str(t, "text_align")?));
            let wrap = opt_bool_or_wrap(t, "wrap")?;
            let max_width = opt_f32(t, "max_width")?.or(opt_f32(t, "maxWidth")?);

            Ok(Node::text(
                opt_str(t, "text")?.unwrap_or_default(),
                opt_f32(t, "size")?.unwrap_or(16.0),
                opt_color(t, &["color"])?.unwrap_or([255, 255, 255, 255]),
                opt_str(t, "font")?.unwrap_or_else(|| "sans-serif".into()),
                weight,
                t.get::<Option<bool>>("italic")?.unwrap_or(false),
                opt_f32(t, "letter_spacing")?.unwrap_or(0.0),
                align,
                wrap,
                max_width,
            ))
        }

        "row" => parse_container(t, Kind::Row, true),
        "column" => parse_container(t, Kind::Column, true),
        "container" => {
            let kind = parse_container_kind(opt_str(t, "kind")?);
            parse_container(t, kind, true)
        }
        "rectangle" => parse_container(t, Kind::Stack, true),
        "item" => parse_container(t, Kind::Stack, false),

        "spacer" => Ok(Node::Spacer {
            size: opt_f32(t, "size")?,
        }),

        "button" => parse_button(t),
        "tooltip" => parse_tooltip(t),
        "svg" => parse_svg(t),
        "image" => parse_image(t),

        "grid" => parse_grid(t),

        "scroll_view" | "scrollview" => parse_scroll_view(t),

        "text_field" | "textfield" => parse_text_field(t),

        "slider" => parse_slider(t),

        "switch" => parse_switch(t),

        other => Err(mlua::Error::runtime(format!(
            "componente desconocido: {other}"
        ))),
    }
}

// ---------- JSON → Lua ----------

fn json_to_lua(lua: &Lua, value: &serde_json::Value) -> mlua::Result<Value> {
    Ok(match value {
        serde_json::Value::Null => Value::Nil,

        serde_json::Value::Bool(value) => Value::Boolean(*value),

        serde_json::Value::Number(value) => match value.as_i64() {
            Some(integer) => Value::Integer(integer),
            None => Value::Number(value.as_f64().unwrap_or(0.0)),
        },

        serde_json::Value::String(value) => Value::String(lua.create_string(value)?),

        serde_json::Value::Array(array) => {
            let table = lua.create_table()?;

            for (index, value) in array.iter().enumerate() {
                table.set(index + 1, json_to_lua(lua, value)?)?;
            }

            Value::Table(table)
        }

        serde_json::Value::Object(object) => {
            let table = lua.create_table()?;

            for (key, value) in object {
                table.set(key.as_str(), json_to_lua(lua, value)?)?;
            }

            Value::Table(table)
        }
    })
}

// ---------- config.json → Lua ----------

fn load_theme(lua: &Lua) -> mlua::Result<Value> {
    let path = config::dir().join("config.json");

    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Value::Table(lua.create_table()?));
    };

    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| mlua::Error::runtime(format!("config.json inválido: {error}")))?;

    json_to_lua(lua, &json)
}
