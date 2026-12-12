use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

// --------------------------------------------------
// NetworkManager D-Bus
// --------------------------------------------------

const NM_BUS: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_INTERFACE: &str = "org.freedesktop.NetworkManager";

const DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";

const WIFI_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";

const ACCESS_POINT_INTERFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";

const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";

const SETTINGS_INTERFACE: &str = "org.freedesktop.NetworkManager.Settings";

const SETTINGS_CONNECTION_INTERFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

// --------------------------------------------------
// DATA MODELS
// --------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,
    pub security: String,
    pub active: bool,
    pub saved: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedNetwork {
    pub uuid: String,
    pub ssid: String,
    pub security: String,
    pub autoconnect: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetworkSnapshot {
    pub available: bool,

    pub wifi_enabled: bool,
    pub wifi_scanning: bool,

    pub ethernet_connected: bool,
    pub vpn_active: bool,

    pub network_name: String,
    pub network_type: String,

    pub signal_strength: u8,
    pub security: String,

    pub download_speed: f64,
    pub upload_speed: f64,

    pub wifi_networks: Vec<WifiNetwork>,
    pub saved_networks: Vec<SavedNetwork>,
}

impl Default for NetworkSnapshot {
    fn default() -> Self {
        Self {
            available: false,

            wifi_enabled: false,
            wifi_scanning: false,

            ethernet_connected: false,
            vpn_active: false,

            network_name: String::new(),
            network_type: "none".into(),

            signal_strength: 0,
            security: String::new(),

            download_speed: 0.0,
            upload_speed: 0.0,

            wifi_networks: Vec::new(),
            saved_networks: Vec::new(),
        }
    }
}

// --------------------------------------------------
// INTERNAL PROFILE
// --------------------------------------------------

struct ConnectionProfile {
    path: OwnedObjectPath,
    uuid: String,
    ssid: String,
    security: String,
    autoconnect: bool,
}

// --------------------------------------------------
// SERVICE
// --------------------------------------------------

pub type NetworkChangeCallback = Box<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct NetworkService {
    snapshot: Arc<RwLock<NetworkSnapshot>>,
    on_change: Arc<Mutex<Option<NetworkChangeCallback>>>,
}

impl NetworkService {
    /// Crea el servicio e inicia la actualización automática en segundo plano.
    pub fn start() -> Self {
        let snapshot = Arc::new(RwLock::new(NetworkSnapshot::default()));
        let on_change: Arc<Mutex<Option<NetworkChangeCallback>>> = Arc::new(Mutex::new(None));

        let worker_snapshot = snapshot.clone();
        let worker_on_change = on_change.clone();

        thread::spawn(move || {
            listen(worker_snapshot, worker_on_change);
        });

        Self {
            snapshot,
            on_change,
        }
    }

    pub fn set_on_change<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.on_change.lock() {
            *guard = Some(Box::new(callback));
        }
    }

    fn notify_change(&self) {
        if let Ok(guard) = self.on_change.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
            }
        }
    }

    /// Devuelve una copia del estado actual.
    pub fn snapshot(&self) -> NetworkSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fuerza una actualización del estado de NetworkManager.
    pub fn refresh(&self) -> Result<(), String> {
        let connection = Connection::system().map_err(|e| format!("D-Bus: {e}"))?;

        let data = read_snapshot(&connection).map_err(|e| format!("NetworkManager: {e}"))?;

        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = data;
        self.notify_change();

        Ok(())
    }

    // ----------------------------------------------
    // WIFI CONTROL
    // ----------------------------------------------

    /// Activa o desactiva el Wi-Fi.
    pub fn enable_wifi(&self, enabled: bool) -> Result<(), String> {
        let connection = Connection::system().map_err(|e| e.to_string())?;

        let manager =
            Proxy::new(&connection, NM_BUS, NM_PATH, NM_INTERFACE).map_err(|e| e.to_string())?;

        manager
            .set_property("WirelessEnabled", enabled)
            .map_err(|e| format!("No se pudo cambiar el Wi-Fi: {e}"))?;

        if enabled {
            let _ = trigger_scan(&connection);
            thread::sleep(Duration::from_millis(600));
        }

        self.refresh()?;

        Ok(())
    }

    /// Cambia el estado del Wi-Fi.
    pub fn toggle_wifi(&self) -> Result<(), String> {
        let enabled = self.snapshot().wifi_enabled;

        self.enable_wifi(!enabled)
    }

    /// Solicita un nuevo escaneo de redes de forma segura (sin fallar si NM está en cooldown).
    pub fn scan(&self) -> Result<(), String> {
        let connection = Connection::system().map_err(|e| e.to_string())?;

        {
            let mut state = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
            state.wifi_scanning = true;
        }
        self.notify_change();

        if let Err(error) = trigger_scan(&connection) {
            // NetworkManager puede rechazar RequestScan si se pidió hace pocos segundos;
            // igual leemos el snapshot actual para mostrar las redes ya cacheadas.
            eprintln!("[revelation:network] RequestScan: {error}");
        }

        self.refresh()?;

        Ok(())
    }

    // ----------------------------------------------
    // CONNECTION
    // ----------------------------------------------

    pub fn connect(&self, ssid: &str, password: Option<&str>) -> Result<(), String> {
        if ssid.is_empty() {
            return Err("El SSID no puede estar vacío".into());
        }

        let connection = Connection::system().map_err(|e| e.to_string())?;

        let device_path = get_wifi_device(&connection)?;

        let profiles = get_connection_profiles(&connection)?;

        let saved = profiles.iter().find(|profile| profile.ssid == ssid);

        let connection_path = if let Some(profile) = saved {
            profile.path.clone()
        } else {
            let password = password.unwrap_or("");

            let access_point = find_access_point(&connection, &device_path, ssid)?;

            let security = access_point
                .as_ref()
                .map(|ap| ap.1.clone())
                .unwrap_or_default();

            if !security.is_empty() && password.is_empty() {
                return Err("Esta red requiere una contraseña".into());
            }

            create_wifi_profile(&connection, ssid, password, !security.is_empty())?
        };

        let access_point = find_access_point(&connection, &device_path, ssid)?;

        let access_point_path = access_point
            .map(|ap| ap.0)
            .unwrap_or_else(|| OwnedObjectPath::try_from("/").unwrap());

        activate_connection(
            &connection,
            &connection_path,
            &device_path,
            &access_point_path,
        )?;

        self.refresh()?;

        Ok(())
    }

    pub fn disconnect(&self) -> Result<(), String> {
        let connection = Connection::system().map_err(|e| e.to_string())?;

        let device_path = get_wifi_device(&connection)?;

        let device = Proxy::new(&connection, NM_BUS, device_path.as_str(), DEVICE_INTERFACE)
            .map_err(|e| e.to_string())?;

        device
            .call_method("Disconnect", &())
            .map_err(|e| format!("No se pudo desconectar: {e}"))?;

        self.refresh()?;

        Ok(())
    }

    // ----------------------------------------------
    // SAVED NETWORKS
    // ----------------------------------------------

    pub fn forget(&self, uuid: &str) -> Result<(), String> {
        if uuid.is_empty() {
            return Err("UUID inválido".into());
        }

        let connection = Connection::system().map_err(|e| e.to_string())?;

        let profiles = get_connection_profiles(&connection)?;

        let profile = profiles
            .iter()
            .find(|profile| profile.uuid == uuid)
            .ok_or_else(|| "No se encontró la red guardada".to_string())?;

        let proxy = Proxy::new(
            &connection,
            NM_BUS,
            profile.path.as_str(),
            SETTINGS_CONNECTION_INTERFACE,
        )
        .map_err(|e| e.to_string())?;

        proxy
            .call_method("Delete", &())
            .map_err(|e| format!("No se pudo olvidar la red: {e}"))?;

        self.refresh()?;

        Ok(())
    }

    pub fn connect_saved(&self, uuid: &str) -> Result<(), String> {
        if uuid.is_empty() {
            return Err("UUID inválido".into());
        }

        let connection = Connection::system().map_err(|e| e.to_string())?;

        let profiles = get_connection_profiles(&connection)?;

        let profile = profiles
            .iter()
            .find(|profile| profile.uuid == uuid)
            .ok_or_else(|| "No se encontró el perfil".to_string())?;

        let device_path = get_wifi_device(&connection)?;

        let access_point = find_access_point(&connection, &device_path, &profile.ssid)?;

        let access_point_path = access_point
            .map(|ap| ap.0)
            .unwrap_or_else(|| OwnedObjectPath::try_from("/").unwrap());

        activate_connection(&connection, &profile.path, &device_path, &access_point_path)?;

        self.refresh()?;

        Ok(())
    }
}

// --------------------------------------------------
// SCAN HELPER
// --------------------------------------------------

fn trigger_scan(connection: &Connection) -> Result<(), String> {
    let device_path = get_wifi_device(connection)?;

    let wifi = Proxy::new(connection, NM_BUS, device_path.as_str(), WIFI_INTERFACE)
        .map_err(|e| e.to_string())?;

    let options: HashMap<String, OwnedValue> = HashMap::new();

    wifi.call_method("RequestScan", &(options,))
        .map_err(|e| format!("No se pudo escanear: {e}"))?;

    Ok(())
}

// --------------------------------------------------
// LISTENER
// --------------------------------------------------

fn listen(
    snapshot: Arc<RwLock<NetworkSnapshot>>,
    on_change: Arc<Mutex<Option<NetworkChangeCallback>>>,
) {
    let mut previous_rx = read_network_bytes("rx_bytes");
    let mut previous_tx = read_network_bytes("tx_bytes");
    let mut tick: u32 = 0;

    // Pedir un escaneo inicial al arrancar el servicio
    if let Ok(connection) = Connection::system() {
        let _ = trigger_scan(&connection);
    }

    loop {
        let result = Connection::system()
            .map_err(|e| e.to_string())
            .and_then(|connection| {
                // Cada 9 segundos (3 ticks de 3s), pedir escaneo si hay Wi-Fi activo
                if tick % 3 == 0 {
                    let _ = trigger_scan(&connection);
                }
                read_snapshot(&connection).map_err(|e| e.to_string())
            });

        tick = tick.wrapping_add(1);

        match result {
            Ok(mut data) => {
                let current_rx = read_network_bytes("rx_bytes");
                let current_tx = read_network_bytes("tx_bytes");

                if previous_rx > 0 && current_rx >= previous_rx {
                    data.download_speed = (current_rx - previous_rx) as f64 / 1024.0 / 3.0;
                }

                if previous_tx > 0 && current_tx >= previous_tx {
                    data.upload_speed = (current_tx - previous_tx) as f64 / 1024.0 / 3.0;
                }

                previous_rx = current_rx;
                previous_tx = current_tx;

                let changed = {
                    let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
                    let is_diff = *guard != data;
                    *guard = data;
                    is_diff
                };

                if changed {
                    if let Ok(guard) = on_change.lock() {
                        if let Some(cb) = guard.as_ref() {
                            cb();
                        }
                    }
                }
            }

            Err(error) => {
                eprintln!("[revelation:network] {error}");
            }
        }

        thread::sleep(Duration::from_secs(3));
    }
}

// --------------------------------------------------
// SNAPSHOT
// --------------------------------------------------

fn read_snapshot(connection: &Connection) -> zbus::Result<NetworkSnapshot> {
    let manager = Proxy::new(connection, NM_BUS, NM_PATH, NM_INTERFACE)?;

    let wifi_enabled: bool = manager.get_property("WirelessEnabled").unwrap_or(false);

    let devices: Vec<OwnedObjectPath> = manager.get_property("Devices")?;

    let active_connections: Vec<OwnedObjectPath> = manager
        .get_property("ActiveConnections")
        .unwrap_or_default();

    let profiles = get_connection_profiles(connection).unwrap_or_default();

    let saved_networks: Vec<SavedNetwork> = profiles
        .iter()
        .map(|profile| SavedNetwork {
            uuid: profile.uuid.clone(),
            ssid: profile.ssid.clone(),
            security: profile.security.clone(),
            autoconnect: profile.autoconnect,
        })
        .collect();

    let mut wifi_device = None;
    let mut ethernet_connected = false;

    for path in &devices {
        let device = Proxy::new(connection, NM_BUS, path.as_str(), DEVICE_INTERFACE)?;

        let device_type: u32 = device.get_property("DeviceType").unwrap_or(0);

        let state: u32 = device.get_property("State").unwrap_or(0);

        if device_type == 2 {
            wifi_device = Some(path.clone());
        }

        if device_type == 1 && state == 100 {
            ethernet_connected = true;
        }
    }

    let mut wifi_networks = Vec::new();
    let mut wifi_scanning = false;

    let mut network_name = String::new();
    let mut signal_strength = 0;
    let mut security = String::new();

    if let Some(device_path) = &wifi_device {
        let wifi = Proxy::new(connection, NM_BUS, device_path.as_str(), WIFI_INTERFACE)?;

        let last_scan: i64 = wifi.get_property("LastScan").unwrap_or(-1);
        if last_scan < 0 {
            wifi_scanning = true;
        }

        let active_ap: OwnedObjectPath = wifi
            .get_property("ActiveAccessPoint")
            .unwrap_or_else(|_| OwnedObjectPath::try_from("/").unwrap());

        let access_points: Vec<OwnedObjectPath> = wifi
            .call_method("GetAllAccessPoints", &())?
            .body()
            .deserialize()?;

        for ap_path in access_points {
            let ap = Proxy::new(connection, NM_BUS, ap_path.as_str(), ACCESS_POINT_INTERFACE)?;

            let ssid_bytes: Vec<u8> = ap.get_property("Ssid").unwrap_or_default();

            let ssid = String::from_utf8_lossy(&ssid_bytes).trim().to_string();

            if ssid.is_empty() {
                continue;
            }

            let signal: u8 = ap.get_property("Strength").unwrap_or(0);

            let flags: u32 = ap.get_property("Flags").unwrap_or(0);

            let wpa_flags: u32 = ap.get_property("WpaFlags").unwrap_or(0);

            let rsn_flags: u32 = ap.get_property("RsnFlags").unwrap_or(0);

            let ap_security = security_name(flags, wpa_flags, rsn_flags);

            let active = ap_path == active_ap;

            let saved = profiles.iter().any(|profile| profile.ssid == ssid);

            if active {
                network_name = ssid.clone();
                signal_strength = signal;
                security = ap_security.clone();
            }

            if let Some(existing) = wifi_networks
                .iter_mut()
                .find(|network: &&mut WifiNetwork| network.ssid == ssid)
            {
                if signal > existing.signal {
                    existing.signal = signal;
                }
                existing.active = existing.active || active;
                existing.saved = existing.saved || saved;

                continue;
            }

            wifi_networks.push(WifiNetwork {
                ssid,
                signal,
                security: ap_security,
                active,
                saved,
            });
        }
    }

    wifi_networks.sort_by(|a, b| b.signal.cmp(&a.signal));

    let mut vpn_active = false;

    let mut network_type = "none".to_string();

    if !network_name.is_empty() {
        network_type = "wifi".into();
    } else if ethernet_connected {
        network_type = "ethernet".into();
    }

    for path in active_connections {
        let active = Proxy::new(
            connection,
            NM_BUS,
            path.as_str(),
            "org.freedesktop.NetworkManager.Connection.Active",
        )?;

        let connection_type: String = active.get_property("Type").unwrap_or_default();

        if connection_type == "vpn" {
            vpn_active = true;
            network_type = "vpn".into();
        }
    }

    Ok(NetworkSnapshot {
        available: true,

        wifi_enabled,
        wifi_scanning,

        ethernet_connected,
        vpn_active,

        network_name,
        network_type,

        signal_strength,
        security,

        download_speed: 0.0,
        upload_speed: 0.0,

        wifi_networks,
        saved_networks,
    })
}

// --------------------------------------------------
// WIFI DEVICE
// --------------------------------------------------

fn get_wifi_device(connection: &Connection) -> Result<OwnedObjectPath, String> {
    let manager =
        Proxy::new(connection, NM_BUS, NM_PATH, NM_INTERFACE).map_err(|e| e.to_string())?;

    let devices: Vec<OwnedObjectPath> =
        manager.get_property("Devices").map_err(|e| e.to_string())?;

    for path in devices {
        let device = Proxy::new(connection, NM_BUS, path.as_str(), DEVICE_INTERFACE)
            .map_err(|e| e.to_string())?;

        let device_type: u32 = device.get_property("DeviceType").unwrap_or(0);

        if device_type == 2 {
            drop(device);
            return Ok(path);
        }
    }

    Err("No se encontró un dispositivo Wi-Fi".into())
}

// --------------------------------------------------
// ACCESS POINTS
// --------------------------------------------------

fn find_access_point(
    connection: &Connection,
    device_path: &OwnedObjectPath,
    ssid: &str,
) -> Result<Option<(OwnedObjectPath, String)>, String> {
    let wifi = Proxy::new(connection, NM_BUS, device_path.as_str(), WIFI_INTERFACE)
        .map_err(|e| e.to_string())?;

    let access_points: Vec<OwnedObjectPath> = wifi
        .call_method("GetAllAccessPoints", &())
        .map_err(|e| e.to_string())?
        .body()
        .deserialize()
        .map_err(|e| e.to_string())?;

    let mut best: Option<(OwnedObjectPath, String, u8)> = None;

    for path in access_points {
        let ap = Proxy::new(connection, NM_BUS, path.as_str(), ACCESS_POINT_INTERFACE)
            .map_err(|e| e.to_string())?;

        let bytes: Vec<u8> = ap.get_property("Ssid").unwrap_or_default();

        let name = String::from_utf8_lossy(&bytes).trim().to_string();

        if name != ssid {
            continue;
        }

        let strength: u8 = ap.get_property("Strength").unwrap_or(0);

        let flags: u32 = ap.get_property("Flags").unwrap_or(0);

        let wpa: u32 = ap.get_property("WpaFlags").unwrap_or(0);

        let rsn: u32 = ap.get_property("RsnFlags").unwrap_or(0);

        let security = security_name(flags, wpa, rsn);

        if best.as_ref().is_none_or(|item| strength > item.2) {
            drop(ap);
            best = Some((path, security, strength));
        }
    }

    Ok(best.map(|(path, security, _)| (path, security)))
}

// --------------------------------------------------
// SAVED CONNECTIONS
// --------------------------------------------------

fn get_connection_profiles(connection: &Connection) -> Result<Vec<ConnectionProfile>, String> {
    let settings = Proxy::new(connection, NM_BUS, SETTINGS_PATH, SETTINGS_INTERFACE)
        .map_err(|e| e.to_string())?;

    let paths: Vec<OwnedObjectPath> = settings
        .call_method("ListConnections", &())
        .map_err(|e| e.to_string())?
        .body()
        .deserialize()
        .map_err(|e| e.to_string())?;

    let mut profiles = Vec::new();

    for path in paths {
        let proxy = Proxy::new(
            connection,
            NM_BUS,
            path.as_str(),
            SETTINGS_CONNECTION_INTERFACE,
        )
        .map_err(|e| e.to_string())?;

        let settings: HashMap<String, HashMap<String, OwnedValue>> = proxy
            .call_method("GetSettings", &())
            .map_err(|e| e.to_string())?
            .body()
            .deserialize()
            .map_err(|e| e.to_string())?;

        let connection_settings = match settings.get("connection") {
            Some(value) => value,
            None => continue,
        };

        let connection_type = get_string(connection_settings, "type");

        if connection_type != "802-11-wireless" {
            continue;
        }

        let uuid = get_string(connection_settings, "uuid");

        let autoconnect = get_bool(connection_settings, "autoconnect");

        let wireless = match settings.get("802-11-wireless") {
            Some(value) => value,
            None => continue,
        };

        let ssid_bytes = get_bytes(wireless, "ssid");

        let ssid = String::from_utf8_lossy(&ssid_bytes).trim().to_string();

        let security_settings = settings.get("802-11-wireless-security");

        let security = security_settings
            .map(|settings| get_string(settings, "key-mgmt"))
            .unwrap_or_default();
        drop(proxy);
        profiles.push(ConnectionProfile {
            path,
            uuid,
            ssid,
            security,
            autoconnect,
        });
    }

    Ok(profiles)
}

// --------------------------------------------------
// CREATE WIFI PROFILE
// --------------------------------------------------

fn create_wifi_profile(
    connection: &Connection,
    ssid: &str,
    password: &str,
    secured: bool,
) -> Result<OwnedObjectPath, String> {
    let settings_proxy = Proxy::new(connection, NM_BUS, SETTINGS_PATH, SETTINGS_INTERFACE)
        .map_err(|e| e.to_string())?;

    let mut settings: HashMap<String, HashMap<String, OwnedValue>> = HashMap::new();

    let mut connection_settings = HashMap::new();

    connection_settings.insert("id".into(), owned_value(ssid.to_string())?);

    connection_settings.insert("type".into(), owned_value("802-11-wireless".to_string())?);

    connection_settings.insert("autoconnect".into(), owned_value(true)?);

    settings.insert("connection".into(), connection_settings);

    let mut wireless_settings = HashMap::new();

    wireless_settings.insert("ssid".into(), owned_value(ssid.as_bytes().to_vec())?);

    settings.insert("802-11-wireless".into(), wireless_settings);

    if secured {
        let mut security_settings = HashMap::new();

        security_settings.insert("key-mgmt".into(), owned_value("wpa-psk".to_string())?);

        security_settings.insert("psk".into(), owned_value(password.to_string())?);

        settings.insert("802-11-wireless-security".into(), security_settings);
    }

    let path: OwnedObjectPath = settings_proxy
        .call_method("AddConnection", &(settings,))
        .map_err(|e| format!("No se pudo guardar el perfil: {e}"))?
        .body()
        .deserialize()
        .map_err(|e| e.to_string())?;

    Ok(path)
}

// --------------------------------------------------
// ACTIVATE CONNECTION
// --------------------------------------------------

fn activate_connection(
    connection: &Connection,
    profile_path: &OwnedObjectPath,
    device_path: &OwnedObjectPath,
    access_point_path: &OwnedObjectPath,
) -> Result<(), String> {
    let manager =
        Proxy::new(connection, NM_BUS, NM_PATH, NM_INTERFACE).map_err(|e| e.to_string())?;

    manager
        .call_method(
            "ActivateConnection",
            &(profile_path, device_path, access_point_path),
        )
        .map_err(|e| format!("No se pudo conectar: {e}"))?;

    Ok(())
}

// --------------------------------------------------
// SECURITY
// --------------------------------------------------

fn security_name(flags: u32, wpa_flags: u32, rsn_flags: u32) -> String {
    if flags == 0 && wpa_flags == 0 && rsn_flags == 0 {
        return String::new();
    }

    if rsn_flags != 0 {
        return "WPA2/WPA3".into();
    }

    if wpa_flags != 0 {
        return "WPA".into();
    }

    if flags != 0 {
        return "WEP".into();
    }

    String::new()
}

// --------------------------------------------------
// OWNED VALUE HELPERS
// --------------------------------------------------

fn owned_value<T>(value: T) -> Result<OwnedValue, String>
where
    T: Into<Value<'static>> + zbus::zvariant::DynamicType,
{
    OwnedValue::try_from(Value::new(value)).map_err(|e| e.to_string())
}

fn get_string(settings: &HashMap<String, OwnedValue>, key: &str) -> String {
    settings
        .get(key)
        .and_then(|value| String::try_from(value.clone()).ok())
        .unwrap_or_default()
}

fn get_bool(settings: &HashMap<String, OwnedValue>, key: &str) -> bool {
    settings
        .get(key)
        .and_then(|value| bool::try_from(value.clone()).ok())
        .unwrap_or(false)
}

fn get_bytes(settings: &HashMap<String, OwnedValue>, key: &str) -> Vec<u8> {
    settings
        .get(key)
        .and_then(|value| Vec::<u8>::try_from(value.clone()).ok())
        .unwrap_or_default()
}

// --------------------------------------------------
// NETWORK STATISTICS
// --------------------------------------------------

fn read_network_bytes(statistic: &str) -> u64 {
    let mut total = 0u64;

    let interfaces = match fs::read_dir("/sys/class/net") {
        Ok(value) => value,
        Err(_) => return 0,
    };

    for interface in interfaces.flatten() {
        let path = interface.path().join("statistics").join(statistic);

        if let Ok(value) = fs::read_to_string(path) {
            if let Ok(bytes) = value.trim().parse::<u64>() {
                total = total.saturating_add(bytes);
            }
        }
    }

    total
}