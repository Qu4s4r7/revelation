use std::process::Command;

use serde_json::Value;

pub fn query(command: &str) -> Result<Value, String> {
    let output = Command::new("hyprctl")
        .args(["-j", command])
        .output()
        .map_err(|error| format!("No se pudo ejecutar hyprctl: {error}"))?;

    if !output.status.success() {
        return Err(format!(
            "hyprctl {command}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("JSON inválido de hyprctl {command}: {error}"))
}

pub fn dispatch(dispatcher: &str) -> Result<(), String> {
    let output = Command::new("hyprctl")
        .arg("dispatch")
        .arg(dispatcher)
        .output()
        .map_err(|error| format!("No se pudo ejecutar el dispatcher: {error}"))?;

    if !output.status.success() {
        return Err(format!(
            "Error en dispatcher: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(())
}
