use std::path::PathBuf;

use super::*;

impl AppState {
    pub fn workspaces(&self) -> &std::collections::BTreeMap<String, crate::store::WorkspaceRecord> {
        &self.workspaces
    }

    pub fn workspace_save(&mut self, raw_name: &str) {
        self.workspace_save_inner(raw_name, true);
    }

    pub(super) fn workspace_save_inner(&mut self, raw_name: &str, notify: bool) {
        let name = raw_name.trim();
        if name.is_empty() {
            if notify {
                // `SPC w n` has no args: open Ex prompt prefilled so the user can type a name.
                self.open_picker(crate::picker::PickerSource::Commands { ex: true });
                self.update_picker_query("workspace.save ".to_owned());
            }
            return;
        }
        let dual = self.layout.is_dual();
        let split_ratio = match &self.layout {
            SplitLayout::Dual { ratio, .. } => *ratio,
            SplitLayout::Single(_) => 0.5,
        };
        let active_is_secondary = self.active_slot == SplitSlot::Secondary;
        let slot_snapshot = |slot: SplitSlot| -> (Option<PathBuf>, u32) {
            let pane = self.layout.active_pane(slot);
            let path = pane
                .buffer_id
                .and_then(|bid| self.buffers.get(bid))
                .map(|b| b.path.clone());
            (path, pane.active_page)
        };
        let (primary_path, primary_page) = slot_snapshot(SplitSlot::Primary);
        let (secondary_path, secondary_page) = if dual {
            slot_snapshot(SplitSlot::Secondary)
        } else {
            (None, 0)
        };
        let record = crate::store::WorkspaceRecord {
            name: name.to_owned(),
            dual,
            split_ratio,
            active_is_secondary,
            primary_path,
            primary_page,
            secondary_path,
            secondary_page,
            updated_at: self.clock.unix_secs(),
        };
        self.workspaces.insert(name.to_owned(), record.clone());
        tracing::info!(name, dual, notify, "saved workspace");
        if let Some(store) = &self.store {
            store.save_workspace(record);
        }
        if notify {
            self.toast_ok("Workspace saved", format!("\"{name}\""));
        }
    }

    pub fn workspace_load(&mut self, raw_name: &str) {
        self.workspace_load_inner(raw_name, true);
    }

    pub(super) fn workspace_load_inner(&mut self, raw_name: &str, notify: bool) {
        let name = raw_name.trim();
        let Some(ws) = self.workspaces.get(name).cloned() else {
            tracing::debug!(name, notify, "workspace not found");
            if notify {
                self.toast_warn(
                    "Workspace not found",
                    format!("No saved workspace \"{name}\""),
                );
            }
            return;
        };
        if ws.dual {
            if !self.layout.is_dual() {
                self.split_active();
            }
            if let SplitLayout::Dual { ratio, .. } = &mut self.layout {
                *ratio = ws.split_ratio.clamp(0.15, 0.85);
            }
        } else if self.layout.is_dual() {
            self.active_slot = SplitSlot::Secondary;
            let mut effects = Vec::new();
            self.close_active_pane(&mut effects);
            self.pending_effects.extend(effects);
        }
        let mut missing_paths: Vec<String> = Vec::new();
        if let Some(path) = &ws.primary_path {
            match self.open_path_in_slot_auto(path, SplitSlot::Primary) {
                Ok(()) => {
                    let pid = self.layout.active_pane(SplitSlot::Primary).id;
                    if self.pane_has_pending_open(pid) {
                        self.set_pending_page_spec(
                            SplitSlot::Primary,
                            (ws.primary_page + 1).to_string(),
                        );
                    } else {
                        self.jump_to_page(SplitSlot::Primary, ws.primary_page, 0.0, false);
                    }
                }
                Err(err) => {
                    tracing::warn!(workspace = name, path = %path.display(), %err, "failed to open primary workspace document");
                    missing_paths.push(path.display().to_string());
                }
            }
        } else {
            self.layout.active_pane_mut(SplitSlot::Primary).buffer_id = None;
        }
        if ws.dual {
            if let Some(path) = &ws.secondary_path {
                match self.open_path_in_slot_auto(path, SplitSlot::Secondary) {
                    Ok(()) => {
                        let pid = self.layout.active_pane(SplitSlot::Secondary).id;
                        if self.pane_has_pending_open(pid) {
                            self.set_pending_page_spec(
                                SplitSlot::Secondary,
                                (ws.secondary_page + 1).to_string(),
                            );
                        } else {
                            self.jump_to_page(SplitSlot::Secondary, ws.secondary_page, 0.0, false);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(workspace = name, path = %path.display(), %err, "failed to open secondary workspace document");
                        missing_paths.push(path.display().to_string());
                    }
                }
            } else {
                self.layout.active_pane_mut(SplitSlot::Secondary).buffer_id = None;
            }
        }
        self.active_slot = if ws.dual && ws.active_is_secondary {
            SplitSlot::Secondary
        } else {
            SplitSlot::Primary
        };
        self.after_pane_switch();
        if notify {
            if missing_paths.is_empty() {
                self.toast_ok("Workspace loaded", format!("\"{name}\""));
            } else {
                self.toast_warn(
                    "Workspace partially loaded",
                    format!("Missing: {}", missing_paths.join(", ")),
                );
            }
        }
    }

    pub fn workspace_delete(&mut self, raw_name: &str) {
        let name = raw_name.trim();
        if self.workspaces.remove(name).is_some() {
            tracing::info!(name, "deleted workspace");
            if let Some(store) = &self.store {
                store.delete_workspace(name.to_owned());
            }
            self.toast_info("Workspace deleted", format!("\"{name}\""));
        } else {
            self.toast_warn(
                "Workspace not found",
                format!("No saved workspace \"{name}\""),
            );
        }
    }
}
