use serde_json::Value;

use super::{client, models::HyprlandSnapshot};

pub fn update(snapshot: &mut HyprlandSnapshot) -> Result<(), String> {
    let result = client::query("clients")?;

    let windows = result
        .as_array()
        .ok_or("hyprctl clients no devolvió una lista")?;

    snapshot.window_list = windows.clone();
    snapshot.update_window_index();

    Ok(())
}

pub fn get<'a>(snapshot: &'a HyprlandSnapshot, address: &str) -> Option<&'a Value> {
    snapshot.window_by_address.get(address)
}
