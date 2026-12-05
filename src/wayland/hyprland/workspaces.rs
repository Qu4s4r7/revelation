use serde_json::Value;

use super::{client, models::HyprlandSnapshot};

pub fn update(snapshot: &mut HyprlandSnapshot) -> Result<(), String> {
    let result = client::query("workspaces")?;

    let workspaces = result
        .as_array()
        .ok_or("hyprctl workspaces no devolvió una lista")?;

    snapshot.workspaces = workspaces.clone();
    snapshot.update_workspace_index();

    Ok(())
}

pub fn update_active(snapshot: &mut HyprlandSnapshot) -> Result<(), String> {
    snapshot.active_workspace = Some(client::query("activeworkspace")?);
    snapshot.check_active_floating();

    Ok(())
}

pub fn get(snapshot: &HyprlandSnapshot, id: i64) -> Option<&Value> {
    snapshot.workspace_by_id.get(&id)
}
