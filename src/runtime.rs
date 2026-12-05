use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use mlua::{Function, Lua, Table, Value};

use crate::ui::{
    self, AbsoluteNode, Align, Button, Container, Dim, Grid, ImageFit, ImageNode, Justify, Kind,
    Node, Offset, ScrollView, SvgNode, TextAlign, TextField,
};

use crate::services::applications::{Application, ApplicationsService};
use crate::services::battery::{BatteryService, BatterySnapshot};
use crate::services::network::{NetworkService, NetworkSnapshot};
use crate::wayland::hyprland::HyprlandSnapshot;
use crate::{assets, config, font};

// ---------- Configuración de ventanas ----------

#[derive(Clone, PartialEq)]
pub struct WindowCfg {
    pub layer: String,
    pub anchor: String,
    pub width: u32,
    pub height: u32,
    pub exclusive: bool,
    pub interactive: bool,
    pub live: bool,
}

impl Default for WindowCfg {
    fn default() -> Self {
        Self {
            layer: "top".into(),
            anchor: "top".into(),
            width: 0,
            height: 48,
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

// ---------- Runtime ----------

pub struct Runtime {
    _lua: Lua,
    windows: Vec<WindowSpec>,
    error: Option<String>,
    popups: Vec<PopupSpec>,
    menu: Rc<RefCell<MenuState>>,
    window: Rc<RefCell<WindowState>>,
    battery: BatteryService,
    network: NetworkService,
    applications: Rc<RefCell<ApplicationsService>>,

    // Estado compartido y persistente de los TextField.
    text_fields: Rc<RefCell<HashMap<String, String>>>,
}

// ---------- Constructores Lua ----------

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
Rectangle = node("rectangle")
Item = node("item")
Spacer = node("spacer")
Button = node("button")
Svg = node("svg")
Image = node("image")

Grid = node("grid")
ScrollView = node("scroll_view")
TextField = node("text_field")
"#;

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").to_string()
}

impl Runtime {
    /// Carga toda la configuración con un almacenamiento nuevo
    /// para los campos de texto.
    pub fn load(battery: &BatteryService, network: &NetworkService) -> Self {
        Self::load_with_text_fields(battery, network, Rc::new(RefCell::new(HashMap::new())))
    }

    /// Carga la configuración conservando el almacenamiento
    /// compartido de los TextField.
    ///
    /// Se utiliza al recargar shell.lua para no perder
    /// los valores que el usuario haya escrito.
    pub fn load_with_text_fields(
        battery: &BatteryService,
        network: &NetworkService,
        text_fields: Rc<RefCell<HashMap<String, String>>>,
    ) -> Self {
        let lua = Lua::new();

        let hyprland = Rc::new(RefCell::new(HyprlandSnapshot::default()));

        let menu = Rc::new(RefCell::new(MenuState::default()));
        let window = Rc::new(RefCell::new(WindowState::default()));

        let applications = Rc::new(RefCell::new(ApplicationsService::new()));

        {
            let errors = hyprland.borrow_mut().update_all();

            for error in errors {
                eprintln!("[rshell:hyprland] {error}");
            }
        }

        match Self::setup(
            &lua,
            hyprland,
            battery.clone(),
            network.clone(),
            applications.clone(),
            menu.clone(),
            window.clone(),
            text_fields.clone(),
        ) {
            Ok((windows, popups)) => Runtime {
                _lua: lua,
                windows,
                error: None,
                popups,
                menu,
                window,
                battery: battery.clone(),
                network: network.clone(),
                applications,
                text_fields,
            },

            Err(error) => {
                eprintln!("[rshell] error en la config:\n{error}");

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
                    battery: battery.clone(),
                    network: network.clone(),
                    applications,
                    text_fields,
                }
            }
        }
    }

    /// Devuelve una referencia compartida al estado de los TextField.
    ///
    /// Wayland puede conservarla antes de reconstruir Runtime
    /// durante una recarga de la configuración.
    pub fn shared_text_field_state(&self) -> Rc<RefCell<HashMap<String, String>>> {
        self.text_fields.clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn setup(
        lua: &Lua,
        hyprland: Rc<RefCell<HyprlandSnapshot>>,
        battery: BatteryService,
        network: NetworkService,
        applications: Rc<RefCell<ApplicationsService>>,
        menu: Rc<RefCell<MenuState>>,
        window: Rc<RefCell<WindowState>>,
        text_fields: Rc<RefCell<HashMap<String, String>>>,
    ) -> mlua::Result<(Vec<WindowSpec>, Vec<PopupSpec>)> {
        let dir = config::dir();
        let d = dir.to_string_lossy();

        // 1. package.path.
        let package: Table = lua.globals().get("package")?;
        let old: String = package.get("path")?;

        package.set("path", format!("{d}/?.lua;{d}/?/init.lua;{old}"))?;

        // 2. Tema.
        lua.globals().set("theme", load_theme(lua)?)?;

        // 3. Constructores.
        lua.load(PRELUDE).set_name("prelude").exec()?;

        // 4. APIs.
        register_hyprland(lua, hyprland)?;
        register_battery(lua, battery)?;
        register_network(lua, network)?;
        register_applications(lua, applications)?;
        register_menu(lua, menu)?;
        register_window(lua, window)?;
        register_input(lua, text_fields)?;

        // 5. shell.lua.
        let path = dir.join("shell.lua");

        let code = fs::read_to_string(&path)
            .map_err(|e| mlua::Error::runtime(format!("no pude leer {}: {e}", path.display())))?;

        let shell: Table = lua
            .load(code.as_str())
            .set_name(format!("@{}", path.display()))
            .eval()?;

        // 6. Registrar ventanas y popups.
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
                "shell.lua necesita al menos una ventana que no sea popup",
            ));
        }

        Ok((windows, popups))
    }

    pub fn windows(&self) -> &[WindowSpec] {
        &self.windows
    }

    /// Actualiza el contenido de un campo de texto.
    pub fn set_text_field_value(&self, id: &str, value: String) {
        self.text_fields.borrow_mut().insert(id.to_string(), value);
    }

    /// Obtiene el contenido actual de un campo.
    pub fn text_field_value(&self, id: &str) -> String {
        self.text_fields
            .borrow()
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// Elimina el contenido de un campo.
    pub fn clear_text_field(&self, id: &str) {
        self.text_fields
            .borrow_mut()
            .insert(id.to_string(), String::new());
    }

    /// Ejecuta el callback `on_key` de una ventana.
    ///
    /// El callback recibe el nombre de la tecla como String.
    ///
    /// Ejemplo en Lua:
    ///
    /// on_key = function(key)
    ///     if key == "Escape" then
    ///         Window.close("launcher")
    ///     elseif key == "Left" then
    ///         -- Mover selección a la izquierda.
    ///     elseif key == "a" then
    ///         -- Procesar una tecla de texto.
    ///     end
    /// end
    ///
    /// Devuelve true cuando la ventana tiene un callback `on_key`.
    ///
    /// También devuelve true si el callback produce un error:
    /// la tecla ya fue entregada al callback y no debe ejecutarse
    /// además como una acción predeterminada de Wayland.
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
                "[rshell] error en on_key de la ventana `{name}` \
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
                    Ok(error) => eprintln!("[rshell:hyprland] {error}"),
                    Err(error) => eprintln!("[rshell:hyprland] {error}"),
                }
            }

            Ok(())
        })();

        if let Err(error) = result {
            eprintln!("[rshell:hyprland] No se pudo actualizar el estado: {error}");
        }
    }

    fn sync_battery(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Battery") {
            let snapshot = self.battery.snapshot();

            if let Err(error) = update_battery_table(&self._lua, &api, &snapshot) {
                eprintln!("[rshell:battery] {error}");
            }
        }
    }

    fn sync_network(&self) {
        if let Ok(api) = self._lua.globals().get::<Table>("Network") {
            let snapshot = self.network.snapshot();

            if let Err(error) = update_network_table(&self._lua, &api, &snapshot) {
                eprintln!("[rshell:network] {error}");
            }
        }
    }

    fn run_render(&self, kind: &str, name: &str, function: &Function) -> Node {
        self.sync_battery();
        self.sync_network();

        match function
            .call::<Table>(())
            .and_then(|table| parse_node(&table))
        {
            Ok(mut node) => {
                sync_text_field_values(&mut node, &self.text_fields);

                node
            }

            Err(error) => {
                eprintln!("[rshell] error en {kind} `{name}`:\n{error}");
                error_node(&first_line(&error.to_string()))
            }
        }
    }

    pub fn render_window(&self, name: &str) -> Option<Node> {
        if let Some(msg) = &self.error {
            return Some(error_node(msg));
        }

        let spec = self.windows.iter().find(|window| window.name == name)?;

        let function = spec.render_fn.as_ref()?;

        Some(self.run_render("la ventana", name, function))
    }

    pub fn render_popup(&self, name: &str) -> Option<Node> {
        let spec = self.popups.iter().find(|popup| popup.name == name)?;

        Some(self.run_render("el menú", name, &spec.render_fn))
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

    // ---------- Control de ventanas ----------

    /// Extrae las solicitudes pendientes para que Wayland las ejecute.
    pub fn take_window_requests(&self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.window.borrow_mut().requests)
    }

    /// Actualiza el estado real de una ventana desde Wayland.
    pub fn set_window_open(&self, name: &str, open: bool) {
        let mut state = self.window.borrow_mut();

        if open {
            state.open.insert(name.to_string());
        } else {
            state.open.remove(name);
        }
    }

    /// Comprueba si una ventana está abierta.
    pub fn is_window_open(&self, name: &str) -> bool {
        self.window.borrow().open.contains(name)
    }
}

// ---------- Estado persistente de TextField ----------

/// Sincroniza el estado de los campos de texto con el árbol.
///
/// Si el campo ya existe en el almacenamiento, su valor almacenado
/// reemplaza el valor inicial declarado en Lua.
///
/// Si es la primera vez que aparece, guarda su valor inicial.
fn sync_text_field_values(node: &mut Node, values: &Rc<RefCell<HashMap<String, String>>>) {
    match node {
        Node::TextField(field) => {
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
                sync_text_field_values(child, values);
            }
        }

        Node::Button(button) => {
            for child in &mut button.children {
                sync_text_field_values(child, values);
            }
        }

        Node::Grid(grid) => {
            for child in &mut grid.children {
                sync_text_field_values(child, values);
            }
        }

        Node::ScrollView(scroll) => {
            sync_text_field_values(&mut scroll.child, values);
        }

        // Un nodo con `position = "absolute"` envuelve a otro nodo.
        Node::Absolute(absolute) => {
            sync_text_field_values(&mut absolute.node, values);
        }

        _ => {}
    }
}

// ---------- API Input de Lua ----------

/// Registra la API global Input.
///
/// Lua:
///     Input.get("launcher-search")
///     Input.set("launcher-search", "firefox")
///     Input.clear("launcher-search")
fn register_input(lua: &Lua, values: Rc<RefCell<HashMap<String, String>>>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    // Input.get(id)
    {
        let values = values.clone();

        let function = lua.create_function(move |_, id: String| {
            Ok(values.borrow().get(&id).cloned().unwrap_or_default())
        })?;

        api.set("get", function)?;
    }

    // Input.set(id, value)
    {
        let values = values.clone();

        let function = lua.create_function(move |_, (id, value): (String, String)| {
            values.borrow_mut().insert(id, value);
            Ok(true)
        })?;

        api.set("set", function)?;
    }

    // Input.clear(id)
    {
        let values = values.clone();

        let function = lua.create_function(move |_, id: String| {
            values.borrow_mut().insert(id, String::new());
            Ok(true)
        })?;

        api.set("clear", function)?;
    }

    // Input.has(id)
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

    // Hyprland.update()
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

    // Hyprland.getWindow(address)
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

    // Hyprland.focusWindow(address)
    {
        let function = lua.create_function(move |_, address: String| {
            HyprlandSnapshot::focus_window(&address).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("focusWindow", function)?;
    }

    // Hyprland.getWorkspace(id)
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

    // Hyprland.biggestWindowForWorkspace(id)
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

    // Hyprland.focusWorkspace(id)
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

    // Network.update()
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

    // Network.refresh()
    {
        let service = service.clone();

        let refresh = lua.create_function(move |_, ()| {
            service.refresh().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("refresh", refresh)?;
    }

    // Network.enableWifi(enabled)
    {
        let service = service.clone();

        let function = lua.create_function(move |_, enabled: bool| {
            service.enable_wifi(enabled).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("enableWifi", function)?;
    }

    // Network.toggleWifi()
    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| {
            service.toggle_wifi().map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("toggleWifi", function)?;
    }

    // Network.scan()
    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| {
            service.scan().map_err(mlua::Error::runtime)?;
            Ok(true)
        })?;

        api.set("scan", function)?;
    }

    // Network.connect(ssid, password)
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

    // Network.disconnect()
    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| {
            service.disconnect().map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("disconnect", function)?;
    }

    // Network.forget(uuid)
    {
        let service = service.clone();

        let function = lua.create_function(move |_, uuid: String| {
            service.forget(&uuid).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("forget", function)?;
    }

    // Network.connectSaved(uuid)
    {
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

    // Applications.list([query])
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

    // Applications.search(query)
    {
        let service = service.clone();

        let function = lua.create_function(move |lua, query: String| {
            let applications = service.borrow().search(&query);
            applications_to_lua(lua, &applications)
        })?;

        api.set("search", function)?;
    }

    // Applications.get(id)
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

    // Applications.launch(id)
    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            service.borrow().launch(&id).map_err(mlua::Error::runtime)?;

            Ok(true)
        })?;

        api.set("launch", function)?;
    }

    // Applications.icon(id)
    // Resuelve el Icon= del .desktop usando el tema configurado y sus herencias.
    // Devuelve una ruta absoluta o nil si la aplicación no tiene icono/resolución.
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

    // Applications.refresh()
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

    // Applications.count()
    {
        let service = service.clone();

        let function = lua.create_function(move |_, ()| Ok(service.borrow().count()))?;

        api.set("count", function)?;
    }

    // Applications.contains(id)
    {
        let service = service.clone();

        let function =
            lua.create_function(move |_, id: String| Ok(service.borrow().contains(&id)))?;

        api.set("contains", function)?;
    }
    // Applications.pinned()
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

    // Applications.isPinned(id)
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

    // Applications.pin(id)
    {
        let service = service.clone();

        let function = lua.create_function(move |_, id: String| {
            service.borrow().pin(&id).map_err(mlua::Error::runtime)
        })?;

        api.set("pin", function)?;
    }

    // Applications.unpin(id)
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

// ---------- API de menús ----------

fn register_menu(lua: &Lua, state: Rc<RefCell<MenuState>>) -> mlua::Result<()> {
    let api = lua.create_table()?;

    // Menu.open(name)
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

    // Menu.close()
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

    // Menu.toggle(name)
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

    // Menu.isOpen([name])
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

    // Menu.setContext(id)
    // Guarda la aplicación seleccionada para el menú contextual.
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

    // Menu.getContext()
    // Devuelve el identificador de la aplicación seleccionada.
    {
        let state = state.clone();

        api.set(
            "getContext",
            lua.create_function(move |_, ()| Ok(state.borrow().context.clone()))?,
        )?;
    }

    // Menu.clearContext()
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

    // Window.open(name)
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

    // Window.close(name)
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

    // Window.toggle(name)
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

    // Window.isOpen(name)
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

fn parse_window(w: Option<&Table>, name: &str) -> mlua::Result<WindowCfg> {
    let mut window = WindowCfg::default();

    if let Some(w) = w {
        if let Some(v) = w.get::<Option<String>>("layer")? {
            window.layer = v;
        }

        if let Some(v) = w.get::<Option<String>>("anchor")? {
            window.anchor = v;
        }

        if let Some(v) = w.get::<Option<u32>>("width")? {
            window.width = v;
        }

        if let Some(v) = w.get::<Option<u32>>("height")? {
            window.height = v;
        }

        if let Some(v) = w.get::<Option<bool>>("exclusive")? {
            window.exclusive = v;
        }

        if let Some(v) = w.get::<Option<bool>>("interactive")? {
            window.interactive = v;
        }
    }

    window.live = window.layer != "background" && name != "background";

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

    if let Some(v) = w.get::<Option<bool>>("close_on_select")? {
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
        radius: 0.0,
        clip: false,
        align: Align::Center,
        justify: Justify::Start,
        children: vec![Node::text(
            format!("rshell: {msg}"),
            14.0,
            [255, 110, 110, 255],
            "sans-serif".into(),
            400,
            false,
            0.0,
            TextAlign::Left,
        )],
    })
}

// ---------- Lua → árbol de Rust ----------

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

fn parse_dim(t: &Table, key: &str) -> mlua::Result<Dim> {
    let Some(s) = t.get::<Option<String>>(key)? else {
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
    t.get::<Option<String>>(key)
}

fn opt_color(t: &Table, keys: &[&str]) -> mlua::Result<Option<[u8; 4]>> {
    for key in keys {
        if let Some(value) = t.get::<Option<String>>(*key)? {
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

/// Lee un desplazamiento (`top`, `right`, `bottom`, `left` o `inset`):
/// un número en píxeles o un porcentaje como "50%".
fn parse_offset(t: &Table, key: &str) -> mlua::Result<Option<Offset>> {
    let Some(s) = t.get::<Option<String>>(key)? else {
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

/// Convierte un componente Lua en un nodo Rust.
///
/// Si el componente declara `position = "absolute"`, el nodo se envuelve
/// en un `AbsoluteNode`: sale del flujo de su padre y se coloca con
/// `top`, `right`, `bottom`, `left` (o `inset`) respecto a la caja del padre.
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
        radius: opt_f32(t, "radius")?.unwrap_or(0.0),
        clip: t.get::<Option<bool>>("clip")?.unwrap_or(false),
        align: parse_align(opt_str(t, "align")?, default_align),
        justify: parse_justify(opt_str(t, "justify")?, default_justify),
        children: parse_children(t)?,
    }))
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

    let icon = match opt_str(t, "icon")? {
        Some(name) => Some(assets::icon(&name).map_err(mlua::Error::runtime)?),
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
        padding: opt_f32(t, "padding")?.unwrap_or(8.0),
        text_align: parse_button_text_align(opt_str(t, "text_align")?.or(opt_str(t, "align")?)),
        radius: opt_f32(t, "radius")?.unwrap_or(8.0),
        color: opt_color(t, &["color"])?.unwrap_or([255, 255, 255, 26]),
        hover_color: opt_color(t, &["hover_color"])?.unwrap_or([255, 255, 255, 56]),
        pressed_color: opt_color(t, &["pressed_color"])?.unwrap_or([255, 255, 255, 90]),
        text_color: opt_color(t, &["text_color"])?.unwrap_or([255, 255, 255, 255]),
        command: opt_str(t, "command")?,
        on_click,
        on_right_click,
        children,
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

// ---------- Rutas ----------

/// "~/x.svg" → home. Ruta relativa → ~/.config/rshell.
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
        assets::system_icon(&name).map_err(mlua::Error::runtime)?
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
    let kind: Option<String> = t.get("type")?;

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

            Ok(Node::text(
                opt_str(t, "text")?.unwrap_or_default(),
                opt_f32(t, "size")?.unwrap_or(16.0),
                opt_color(t, &["color"])?.unwrap_or([255, 255, 255, 255]),
                opt_str(t, "font")?.unwrap_or_else(|| "sans-serif".into()),
                weight,
                t.get::<Option<bool>>("italic")?.unwrap_or(false),
                opt_f32(t, "letter_spacing")?.unwrap_or(0.0),
                align,
            ))
        }

        "row" => parse_container(t, Kind::Row, true),
        "column" => parse_container(t, Kind::Column, true),
        "rectangle" => parse_container(t, Kind::Stack, true),
        "item" => parse_container(t, Kind::Stack, false),

        "spacer" => Ok(Node::Spacer {
            size: opt_f32(t, "size")?,
        }),

        "button" => parse_button(t),
        "svg" => parse_svg(t),
        "image" => parse_image(t),

        "grid" => parse_grid(t),

        "scroll_view" | "scrollview" => parse_scroll_view(t),

        "text_field" | "textfield" => parse_text_field(t),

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

// ---------- theme.json → Lua ----------

fn load_theme(lua: &Lua) -> mlua::Result<Value> {
    let path = config::dir().join("theme.json");

    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Value::Table(lua.create_table()?));
    };

    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| mlua::Error::runtime(format!("theme.json inválido: {error}")))?;

    json_to_lua(lua, &json)
}
