use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedObjectPath;

const UPOWER_BUS: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const UPOWER_INTERFACE: &str = "org.freedesktop.UPower";
const DEVICE_INTERFACE: &str = "org.freedesktop.UPower.Device";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

#[derive(Clone, Debug)]
pub struct BatterySnapshot {
    pub available: bool,

    pub percentage: f64,
    pub status: String,

    pub is_charging: bool,
    pub is_plugged_in: bool,
    pub is_discharging: bool,
    pub is_full: bool,

    pub energy_rate: f64,
    pub time_to_empty: i64,
    pub time_to_full: i64,

    pub health: f64,
}

impl Default for BatterySnapshot {
    fn default() -> Self {
        Self {
            available: false,

            percentage: 0.0,
            status: "Unknown".into(),

            is_charging: false,
            is_plugged_in: false,
            is_discharging: false,
            is_full: false,

            energy_rate: 0.0,
            time_to_empty: 0,
            time_to_full: 0,

            health: 0.0,
        }
    }
}

#[derive(Clone)]
pub struct BatteryService {
    snapshot: Arc<RwLock<BatterySnapshot>>,
}

impl BatteryService {
    /// Crea el servicio e inicia el hilo que escucha UPower.
    pub fn start() -> Self {
        let snapshot = Arc::new(RwLock::new(BatterySnapshot::default()));

        let worker_snapshot = snapshot.clone();

        thread::spawn(move || {
            listen(worker_snapshot);
        });

        Self { snapshot }
    }

    /// Devuelve una copia del estado actual.
    pub fn snapshot(&self) -> BatterySnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fuerza una lectura de UPower.
    pub fn refresh(&self) -> Result<(), String> {
        let connection =
            Connection::system().map_err(|e| format!("No se pudo conectar a UPower: {e}"))?;

        let data = read_snapshot(&connection)
            .map_err(|e| format!("No se pudo consultar la batería: {e}"))?;

        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = data;

        Ok(())
    }
}

/// Escucha los cambios de propiedades de la batería.
fn listen(snapshot: Arc<RwLock<BatterySnapshot>>) {
    loop {
        let result = listen_upower(&snapshot);

        if let Err(error) = result {
            eprintln!("[revelation:battery] {error}");

            *snapshot.write().unwrap_or_else(|e| e.into_inner()) = BatterySnapshot::default();
        }

        // Solo espera cuando UPower se desconecta o falla.
        thread::sleep(Duration::from_secs(3));
    }
}

/// Obtiene la ruta del dispositivo principal de UPower.
///
/// GetDisplayDevice es un método D-Bus, no una propiedad.
fn get_display_device_path(connection: &Connection) -> zbus::Result<OwnedObjectPath> {
    let root = Proxy::new(connection, UPOWER_BUS, UPOWER_PATH, UPOWER_INTERFACE)?;

    let reply = root.call_method("GetDisplayDevice", &())?;

    reply.body().deserialize::<OwnedObjectPath>()
}

/// Escucha los eventos de cambios de propiedades de DisplayDevice.
fn listen_upower(snapshot: &Arc<RwLock<BatterySnapshot>>) -> Result<(), String> {
    let connection = Connection::system().map_err(|e| format!("D-Bus system: {e}"))?;

    let device_path =
        get_display_device_path(&connection).map_err(|e| format!("GetDisplayDevice: {e}"))?;

    let properties = Proxy::new(
        &connection,
        UPOWER_BUS,
        device_path.as_str(),
        PROPERTIES_INTERFACE,
    )
    .map_err(|e| e.to_string())?;

    // Registrar primero el listener para no perder cambios.
    let mut signals = properties
        .receive_signal("PropertiesChanged")
        .map_err(|e| e.to_string())?;

    // Obtener el estado inicial.
    update_snapshot(&connection, snapshot)?;

    // Esperar eventos D-Bus.
    while let Some(_signal) = signals.next() {
        update_snapshot(&connection, snapshot)?;
    }

    Err("La conexión de señales de UPower se cerró".into())
}

/// Lee las propiedades actuales de DisplayDevice.
fn read_snapshot(connection: &Connection) -> zbus::Result<BatterySnapshot> {
    let root = Proxy::new(connection, UPOWER_BUS, UPOWER_PATH, UPOWER_INTERFACE)?;

    let device_path = get_display_device_path(connection)?;

    let device = Proxy::new(
        connection,
        UPOWER_BUS,
        device_path.as_str(),
        DEVICE_INTERFACE,
    )?;

    let is_present: bool = device.get_property("IsPresent").unwrap_or(false);

    let state: u32 = device.get_property("State").unwrap_or(0);

    let percentage: f64 = device.get_property("Percentage").unwrap_or(0.0);

    let energy_rate: f64 = device.get_property("EnergyRate").unwrap_or(0.0);

    let time_to_empty: i64 = device.get_property("TimeToEmpty").unwrap_or(0);

    let time_to_full: i64 = device.get_property("TimeToFull").unwrap_or(0);

    let health: f64 = device.get_property("Capacity").unwrap_or(0.0);

    // OnBattery pertenece al objeto principal de UPower.
    let on_battery: bool = root.get_property("OnBattery").unwrap_or(false);

    // Estados definidos por UPower:
    //
    // 0 Unknown
    // 1 Charging
    // 2 Discharging
    // 3 Empty
    // 4 Fully charged
    // 5 Pending charge
    // 6 Pending discharge

    let is_charging = state == 1;
    let is_plugged_in = !on_battery;
    let is_discharging = state == 2 || state == 6;
    let is_full = state == 4;

    let status = match state {
        1 => "Charging",
        2 => "Discharging",
        3 => "Empty",
        4 => "Full",
        5 => "PendingCharge",
        6 => "PendingDischarge",
        _ => "Unknown",
    };

    Ok(BatterySnapshot {
        available: is_present,

        percentage: percentage.clamp(0.0, 100.0),
        status: status.into(),

        is_charging,
        is_plugged_in,
        is_discharging,
        is_full,

        energy_rate,
        time_to_empty,
        time_to_full,

        health: health.clamp(0.0, 100.0),
    })
}

/// Actualiza el estado compartido.
fn update_snapshot(
    connection: &Connection,
    snapshot: &Arc<RwLock<BatterySnapshot>>,
) -> Result<(), String> {
    let data = read_snapshot(connection).map_err(|e| e.to_string())?;

    *snapshot.write().unwrap_or_else(|e| e.into_inner()) = data;

    Ok(())
}
