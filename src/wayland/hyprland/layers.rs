use super::{client, models::HyprlandSnapshot};

pub fn update(snapshot: &mut HyprlandSnapshot) -> Result<(), String> {
    snapshot.layers = client::query("layers")?;
    Ok(())
}
