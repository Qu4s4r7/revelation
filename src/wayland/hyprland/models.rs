use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct HyprlandSnapshot {
    pub window_list: Vec<Value>,
    pub addresses: Vec<String>,
    pub window_by_address: HashMap<String, Value>,

    pub workspaces: Vec<Value>,
    pub workspace_ids: Vec<i64>,
    pub workspace_by_id: HashMap<i64, Value>,
    pub active_workspace: Option<Value>,

    pub monitors: Vec<Value>,
    pub layers: Value,

    pub active_floating_window: bool,
}

impl HyprlandSnapshot {
    pub fn update_window_index(&mut self) {
        self.addresses.clear();
        self.window_by_address.clear();

        for window in &self.window_list {
            if let Some(address) = window.get("address").and_then(Value::as_str) {
                self.addresses.push(address.to_string());
                self.window_by_address
                    .insert(address.to_string(), window.clone());
            }
        }

        self.check_active_floating();
    }

    pub fn update_workspace_index(&mut self) {
        self.workspace_ids.clear();
        self.workspace_by_id.clear();

        for workspace in &self.workspaces {
            if let Some(id) = workspace.get("id").and_then(Value::as_i64) {
                self.workspace_ids.push(id);
                self.workspace_by_id.insert(id, workspace.clone());
            }
        }
    }

    pub fn check_active_floating(&mut self) {
        let Some(active) = &self.active_workspace else {
            self.active_floating_window = false;
            return;
        };

        let Some(active_id) = active.get("id").and_then(Value::as_i64) else {
            self.active_floating_window = false;
            return;
        };

        self.active_floating_window = self.window_list.iter().any(|window| {
            let workspace_id = window
                .get("workspace")
                .and_then(|workspace| workspace.get("id"))
                .and_then(Value::as_i64);

            workspace_id == Some(active_id)
                && window.get("floating").and_then(Value::as_bool) == Some(true)
        });
    }

    pub fn biggest_window_for_workspace(&self, workspace_id: i64) -> Option<Value> {
        self.window_list
            .iter()
            .filter(|window| {
                window
                    .get("workspace")
                    .and_then(|workspace| workspace.get("id"))
                    .and_then(Value::as_i64)
                    == Some(workspace_id)
            })
            .max_by_key(|window| {
                let width = window
                    .get("size")
                    .and_then(|size| size.get(0))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);

                let height = window
                    .get("size")
                    .and_then(|size| size.get(1))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);

                width * height
            })
            .cloned()
    }
}
