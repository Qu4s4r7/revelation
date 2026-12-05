pub mod client;
pub mod events;
pub mod layers;
pub mod models;
pub mod monitors;
pub mod windows;
pub mod workspaces;

pub use models::HyprlandSnapshot;

impl HyprlandSnapshot {
    pub fn update_all(&mut self) -> Vec<String> {
        let mut errors = Vec::new();

        if let Err(error) = windows::update(self) {
            errors.push(error);
        }

        if let Err(error) = workspaces::update(self) {
            errors.push(error);
        }

        if let Err(error) = workspaces::update_active(self) {
            errors.push(error);
        }

        if let Err(error) = monitors::update(self) {
            errors.push(error);
        }

        if let Err(error) = layers::update(self) {
            errors.push(error);
        }

        self.check_active_floating();

        errors
    }

    pub fn focus_workspace(id: i64) -> Result<(), String> {
        client::dispatch(&format!("hl.dsp.focus({{ workspace = {id} }})"))
    }

    pub fn focus_window(address: &str) -> Result<(), String> {
        let address = address
            .strip_prefix("0x")
            .ok_or("Dirección de ventana inválida")?;

        if address.is_empty() || !address.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("Dirección de ventana inválida".into());
        }

        client::dispatch(&format!(
            "hl.dsp.focus({{ window = \"address:0x{address}\" }})"
        ))
    }
}
