use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

// --------------------------------------------------
// BlueZ D-Bus
// --------------------------------------------------

const BT_BUS: &str = "org.bluez";
const OBJECT_MANAGER_PATH: &str = "/";
const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";
const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
const DEVICE_INTERFACE: &str = "org.bluez.Device1";

type ManagedObjectMap = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

// --------------------------------------------------
// DATA MODELS
// --------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub address: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
    pub paired: bool,
    pub trusted: bool,
    pub pairing: bool,
    pub rssi: Option<i16>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BluetoothSnapshot {
    pub available: bool,
    pub powered: bool,
    pub scanning: bool,
    pub busy: bool,
    pub pending_address: String,
    pub last_error: String,
    pub controller_name: String,
    pub connected_device: Option<BluetoothDevice>,
    pub paired_devices: Vec<BluetoothDevice>,
    pub available_devices: Vec<BluetoothDevice>,
}

// --------------------------------------------------
// SERVICE
// --------------------------------------------------

pub type BluetoothChangeCallback = Box<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct BluetoothService {
    snapshot: Arc<RwLock<BluetoothSnapshot>>,
    on_change: Arc<Mutex<Option<BluetoothChangeCallback>>>,
}

impl BluetoothService {
    pub fn start() -> Self {
        let initial = Connection::system()
            .ok()
            .and_then(|conn| read_snapshot(&conn).ok())
            .unwrap_or_default();

        let snapshot = Arc::new(RwLock::new(initial));
        let on_change: Arc<Mutex<Option<BluetoothChangeCallback>>> = Arc::new(Mutex::new(None));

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

    fn notify_change(on_change: &Arc<Mutex<Option<BluetoothChangeCallback>>>) {
        if let Ok(guard) = on_change.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
            }
        }
    }

    pub fn snapshot(&self) -> BluetoothSnapshot {
        let mut snap = self
            .snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        apply_pairing_flags(&mut snap);
        snap
    }

    fn set_busy_state(&self, busy: bool, pending_address: &str) {
        {
            let mut guard = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
            guard.busy = busy;
            guard.pending_address = if busy {
                pending_address.to_string()
            } else {
                String::new()
            };
            if busy {
                guard.last_error.clear();
            }
            apply_pairing_flags(&mut guard);
        }
        Self::notify_change(&self.on_change);
    }

    fn apply_refresh_result(
        snapshot: &Arc<RwLock<BluetoothSnapshot>>,
        on_change: &Arc<Mutex<Option<BluetoothChangeCallback>>>,
        action_err: Option<String>,
    ) {
        let latest = Connection::system()
            .map_err(|e| format!("D-Bus: {e}"))
            .and_then(|conn| read_snapshot(&conn).map_err(|e| format!("BlueZ: {e}")));

        {
            let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
            match latest {
                Ok(mut data) => {
                    data.busy = false;
                    data.pending_address.clear();
                    data.last_error = action_err.unwrap_or_default();
                    apply_pairing_flags(&mut data);
                    *guard = data;
                }
                Err(read_err) => {
                    guard.busy = false;
                    guard.pending_address.clear();
                    guard.last_error = action_err.unwrap_or(read_err);
                    apply_pairing_flags(&mut guard);
                }
            }
        }

        Self::notify_change(on_change);
    }

    pub fn refresh(&self) -> Result<(), String> {
        Self::apply_refresh_result(&self.snapshot, &self.on_change, None);
        Ok(())
    }

    // ----------------------------------------------
    // POWER & SCAN (ASÍNCRONOS)
    // ----------------------------------------------

    pub fn enable(&self, enabled: bool) -> Result<(), String> {
        self.set_busy_state(true, "");

        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = (|| -> Result<(), String> {
                let connection = Connection::system().map_err(|e| e.to_string())?;
                let adapter_path = get_default_adapter(&connection)?;

                let adapter =
                    Proxy::new(&connection, BT_BUS, adapter_path.as_str(), ADAPTER_INTERFACE)
                        .map_err(|e| e.to_string())?;

                adapter
                    .set_property("Powered", enabled)
                    .map_err(|e| format!("No se pudo cambiar el Bluetooth: {e}"))?;

                if enabled {
                    thread::sleep(Duration::from_millis(350));
                }

                Ok(())
            })()
            .err();

            Self::apply_refresh_result(&snapshot, &on_change, err);
        });

        Ok(())
    }

    pub fn toggle(&self) -> Result<(), String> {
        let current = self.snapshot().powered;
        self.enable(!current)
    }

    pub fn scan(&self) -> Result<(), String> {
        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = (|| -> Result<(), String> {
                let connection = Connection::system().map_err(|e| e.to_string())?;
                let adapter_path = get_default_adapter(&connection)?;
                trigger_discovery(&connection, &adapter_path)?;
                thread::sleep(Duration::from_millis(600));
                Ok(())
            })()
            .err();

            if let Some(ref e) = err {
                eprintln!("[revelation:bluetooth] StartDiscovery: {e}");
            }

            Self::apply_refresh_result(&snapshot, &on_change, err);
        });

        Ok(())
    }

    // ----------------------------------------------
    // CONNECTION & PAIRING (ASÍNCRONOS)
    // ----------------------------------------------

    pub fn connect(&self, address: &str) -> Result<(), String> {
        let addr = address.trim().to_string();
        if addr.is_empty() {
            return Err("Dirección MAC vacía".into());
        }

        self.set_busy_state(true, &addr);

        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = (|| -> Result<(), String> {
                let connection = Connection::system().map_err(|e| e.to_string())?;
                let dev_path = find_device_path(&connection, &addr)?
                    .ok_or_else(|| "No se encontró el dispositivo".to_string())?;

                let device = Proxy::new(&connection, BT_BUS, dev_path.as_str(), DEVICE_INTERFACE)
                    .map_err(|e| e.to_string())?;

                let paired: bool = device.get_property("Paired").unwrap_or(false);
                if !paired {
                    device
                        .call_method("Pair", &())
                        .map_err(|e| format!("No se pudo vincular: {e}"))?;
                }

                let _ = device.set_property("Trusted", true);

                device
                    .call_method("Connect", &())
                    .map_err(|e| format!("No se pudo conectar: {e}"))?;

                Ok(())
            })()
            .err();

            Self::apply_refresh_result(&snapshot, &on_change, err);
        });

        Ok(())
    }

    pub fn disconnect(&self, address: Option<&str>) -> Result<(), String> {
        let target = match address {
            Some(a) if !a.trim().is_empty() => a.trim().to_string(),
            _ => match self.snapshot().connected_device {
                Some(d) => d.address,
                None => return Err("No hay un dispositivo conectado".to_string()),
            },
        };

        self.set_busy_state(true, &target);

        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = (|| -> Result<(), String> {
                let connection = Connection::system().map_err(|e| e.to_string())?;
                let dev_path = find_device_path(&connection, &target)?
                    .ok_or_else(|| "No se encontró el dispositivo".to_string())?;

                let device = Proxy::new(&connection, BT_BUS, dev_path.as_str(), DEVICE_INTERFACE)
                    .map_err(|e| e.to_string())?;

                device
                    .call_method("Disconnect", &())
                    .map_err(|e| format!("No se pudo desconectar: {e}"))?;

                Ok(())
            })()
            .err();

            Self::apply_refresh_result(&snapshot, &on_change, err);
        });

        Ok(())
    }

    pub fn forget(&self, address: &str) -> Result<(), String> {
        let addr = address.trim().to_string();
        if addr.is_empty() {
            return Err("Dirección MAC vacía".into());
        }

        self.set_busy_state(true, &addr);

        let snapshot = self.snapshot.clone();
        let on_change = self.on_change.clone();

        thread::spawn(move || {
            let err = (|| -> Result<(), String> {
                let connection = Connection::system().map_err(|e| e.to_string())?;
                let adapter_path = get_default_adapter(&connection)?;
                let dev_path = find_device_path(&connection, &addr)?
                    .ok_or_else(|| "No se encontró el dispositivo".to_string())?;

                let adapter =
                    Proxy::new(&connection, BT_BUS, adapter_path.as_str(), ADAPTER_INTERFACE)
                        .map_err(|e| e.to_string())?;

                adapter
                    .call_method("RemoveDevice", &(dev_path,))
                    .map_err(|e| format!("No se pudo olvidar el dispositivo: {e}"))?;

                Ok(())
            })()
            .err();

            Self::apply_refresh_result(&snapshot, &on_change, err);
        });

        Ok(())
    }
}

fn apply_pairing_flags(snap: &mut BluetoothSnapshot) {
    let target = snap.pending_address.trim();
    let is_active = |dev: &BluetoothDevice| {
        snap.busy
            && !target.is_empty()
            && dev.address.eq_ignore_ascii_case(target)
            && !dev.paired
            && !dev.connected
    };

    if let Some(dev) = snap.connected_device.as_mut() {
        dev.pairing = is_active(dev);
    }
    for dev in &mut snap.paired_devices {
        dev.pairing = is_active(dev);
    }
    for dev in &mut snap.available_devices {
        dev.pairing = is_active(dev);
    }
}

// --------------------------------------------------
// BACKGROUND LISTENER
// --------------------------------------------------

fn listen(
    snapshot: Arc<RwLock<BluetoothSnapshot>>,
    on_change: Arc<Mutex<Option<BluetoothChangeCallback>>>,
) {
    loop {
        let result = Connection::system()
            .map_err(|e| e.to_string())
            .and_then(|connection| read_snapshot(&connection).map_err(|e| e.to_string()));

        match result {
            Ok(mut data) => {
                let changed = {
                    let mut guard = snapshot.write().unwrap_or_else(|e| e.into_inner());
                    data.busy = guard.busy;
                    data.pending_address = guard.pending_address.clone();
                    if data.last_error.is_empty() {
                        data.last_error = guard.last_error.clone();
                    }
                    apply_pairing_flags(&mut data);
                    let diff = *guard != data;
                    *guard = data;
                    diff
                };

                if changed {
                    BluetoothService::notify_change(&on_change);
                }
            }
            Err(err) => {
                eprintln!("[revelation:bluetooth] {err}");
            }
        }

        thread::sleep(Duration::from_secs(3));
    }
}

// --------------------------------------------------
// DBUS HELPERS
// --------------------------------------------------

fn get_managed_objects(connection: &Connection) -> Result<ManagedObjectMap, String> {
    let manager = Proxy::new(
        connection,
        BT_BUS,
        OBJECT_MANAGER_PATH,
        OBJECT_MANAGER_INTERFACE,
    )
    .map_err(|e| e.to_string())?;

    manager
        .call_method("GetManagedObjects", &())
        .map_err(|e| e.to_string())?
        .body()
        .deserialize()
        .map_err(|e| e.to_string())
}

fn get_default_adapter(connection: &Connection) -> Result<OwnedObjectPath, String> {
    let objects = get_managed_objects(connection)?;
    let mut paths: Vec<OwnedObjectPath> = objects
        .into_iter()
        .filter_map(|(path, ifaces)| {
            if ifaces.contains_key(ADAPTER_INTERFACE) {
                Some(path)
            } else {
                None
            }
        })
        .collect();

    paths.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    paths
        .into_iter()
        .next()
        .ok_or_else(|| "No se encontró un adaptador Bluetooth".to_string())
}

fn find_device_path(
    connection: &Connection,
    address: &str,
) -> Result<Option<OwnedObjectPath>, String> {
    let objects = get_managed_objects(connection)?;
    for (path, ifaces) in objects {
        if let Some(props) = ifaces.get(DEVICE_INTERFACE) {
            let addr = get_string(props, "Address");
            if addr.eq_ignore_ascii_case(address) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

fn trigger_discovery(connection: &Connection, adapter_path: &OwnedObjectPath) -> Result<(), String> {
    let adapter = Proxy::new(connection, BT_BUS, adapter_path.as_str(), ADAPTER_INTERFACE)
        .map_err(|e| e.to_string())?;

    let discovering: bool = adapter.get_property("Discovering").unwrap_or(false);
    if discovering {
        return Ok(());
    }

    let filter: BTreeMap<String, OwnedValue> = BTreeMap::new();
    let _ = adapter.call_method("SetDiscoveryFilter", &(filter,));

    adapter
        .call_method("StartDiscovery", &())
        .map_err(|e| format!("No se pudo iniciar el escaneo: {e}"))?;

    Ok(())
}

fn read_snapshot(connection: &Connection) -> zbus::Result<BluetoothSnapshot> {
    let objects = match get_managed_objects(connection) {
        Ok(objs) => objs,
        Err(_) => {
            return Ok(BluetoothSnapshot {
                available: false,
                ..Default::default()
            });
        }
    };

    let mut adapters: Vec<(OwnedObjectPath, HashMap<String, OwnedValue>)> = objects
        .iter()
        .filter_map(|(path, ifaces)| {
            ifaces
                .get(ADAPTER_INTERFACE)
                .map(|props| (path.clone(), props.clone()))
        })
        .collect();

    adapters.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));

    let Some((adapter_path, adapter_props)) = adapters.into_iter().next() else {
        return Ok(BluetoothSnapshot {
            available: false,
            ..Default::default()
        });
    };

    let controller_name = {
        let name = get_string(&adapter_props, "Name");
        if name.is_empty() {
            let alias = get_string(&adapter_props, "Alias");
            if alias.is_empty() {
                "Bluetooth".to_string()
            } else {
                alias
            }
        } else {
            name
        }
    };

    let powered = get_bool(&adapter_props, "Powered");
    let scanning = powered && get_bool(&adapter_props, "Discovering");

    let mut paired_devices = Vec::new();
    let mut available_devices = Vec::new();
    let mut connected_device = None;

    if powered {
        let prefix = format!("{}/", adapter_path.as_str());

        for (path, ifaces) in &objects {
            if !path.as_str().starts_with(&prefix) {
                continue;
            }
            let Some(props) = ifaces.get(DEVICE_INTERFACE) else {
                continue;
            };

            let address = get_string(props, "Address");
            if address.is_empty() {
                continue;
            }

            let mut name = get_string(props, "Name");
            if name.is_empty() {
                name = get_string(props, "Alias");
            }
            if name.is_empty() {
                name = address.clone();
            }

            let icon = {
                let ic = get_string(props, "Icon");
                if ic.is_empty() {
                    "bluetooth-symbolic".to_string()
                } else {
                    ic
                }
            };

            let connected = get_bool(props, "Connected");
            let paired = get_bool(props, "Paired");
            let trusted = get_bool(props, "Trusted");
            let rssi = get_i16(props, "RSSI");

            let dev = BluetoothDevice {
                address,
                name,
                icon,
                connected,
                paired,
                trusted,
                pairing: false,
                rssi,
            };

            if connected && connected_device.is_none() {
                connected_device = Some(dev.clone());
            }

            if paired || trusted {
                paired_devices.push(dev);
            } else {
                available_devices.push(dev);
            }
        }

        paired_devices.sort_by(|a, b| {
            b.connected
                .cmp(&a.connected)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        available_devices.sort_by(|a, b| {
            b.rssi
                .unwrap_or(i16::MIN)
                .cmp(&a.rssi.unwrap_or(i16::MIN))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }

    Ok(BluetoothSnapshot {
        available: true,
        powered,
        scanning,
        busy: false,
        pending_address: String::new(),
        last_error: String::new(),
        controller_name,
        connected_device,
        paired_devices,
        available_devices,
    })
}

// --------------------------------------------------
// OWNED VALUE HELPERS
// --------------------------------------------------

fn get_string(props: &HashMap<String, OwnedValue>, key: &str) -> String {
    props
        .get(key)
        .and_then(|v| String::try_from(v.clone()).ok())
        .unwrap_or_default()
}

fn get_bool(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
    props
        .get(key)
        .and_then(|v| bool::try_from(v.clone()).ok())
        .unwrap_or(false)
}

fn get_i16(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i16> {
    props
        .get(key)
        .and_then(|v| i16::try_from(v.clone()).ok())
}