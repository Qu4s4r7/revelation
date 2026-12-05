use super::{client, models::HyprlandSnapshot};

pub fn update(snapshot: &mut HyprlandSnapshot) -> Result<(), String> {
    let result = client::query("monitors")?;

    snapshot.monitors = result
        .as_array()
        .ok_or("hyprctl monitors no devolvió una lista")?
        .clone();

    Ok(())
}
