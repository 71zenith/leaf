use super::*;

/// The encrypted document a `PickerSource::Password` prompt is unlocking.
#[derive(Debug, Clone)]
pub(super) struct PasswordRequest {
    pub path: PathBuf,
    pub slot: SplitSlot,
    pub jump_origin: Option<JumpTarget>,
    pub pending_page_spec: Option<String>,
}

impl AppState {
    pub(super) fn open_password_picker(
        &mut self,
        path: PathBuf,
        slot: SplitSlot,
        jump_origin: Option<JumpTarget>,
        pending_page_spec: Option<String>,
    ) {
        tracing::info!(path = %path.display(), ?slot, "opening password prompt for encrypted document");
        self.password_request = Some(PasswordRequest {
            path,
            slot,
            jump_origin,
            pending_page_spec,
        });
        self.open_picker(PickerSource::Password);
    }

    /// Try the picker's password; keep the prompt open with a retry hint on a miss.
    pub(super) fn submit_password(&mut self, password: String) {
        let Some(req) = self.password_request.clone() else {
            self.close_picker_and_restore();
            return;
        };
        if let Err(err) = DocFormat::detect(&req.path) {
            tracing::error!(path = %req.path.display(), %err, "password unlock format detect failed");
            self.password_request = None;
            self.close_picker_and_restore();
            self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
            return;
        }
        match crate::buffer::open_mupdf_document_with_password(
            &req.path,
            &self.config.raw.epub,
            &password,
            &self.passwords,
        ) {
            Ok((doc, snapshot)) => {
                tracing::info!(path = %req.path.display(), ?req.slot, "encrypted document unlocked");
                self.passwords.set(req.path.clone(), password);
                self.password_request = None;
                self.close_picker_and_restore();
                self.record_epub_layout_cache(&req.path, &snapshot);
                self.attach_snapshot_in_slot(req.path.clone(), snapshot, Some(doc), req.slot);
                if let Some(origin) = req.jump_origin {
                    self.layout.active_pane_mut(req.slot).jumplist.push(origin);
                }
                if let Some(spec) = req.pending_page_spec {
                    let prev_slot = self.active_slot;
                    self.active_slot = req.slot;
                    let jumped = self.jump_to_page_spec(&spec);
                    self.active_slot = prev_slot;
                    if !jumped {
                        self.push_toast(
                            NotifySeverity::Warn,
                            "Page not found",
                            format!("Could not jump to '{spec}'"),
                        );
                    }
                }
            }
            Err(LeafError::IncorrectPassword) => {
                tracing::warn!(path = %req.path.display(), "incorrect password submitted for document");
                self.push_toast(
                    NotifySeverity::Error,
                    "Incorrect password",
                    "Try again or press ESC",
                );
                self.update_picker_query(String::new());
                if let Some(picker) = &mut self.picker {
                    picker.header_note = Some("Incorrect password".to_owned());
                }
            }
            Err(err) => {
                tracing::error!(path = %req.path.display(), %err, "failed to open encrypted document");
                self.password_request = None;
                self.close_picker_and_restore();
                self.push_toast(NotifySeverity::Error, "Open failed", err.to_string());
            }
        }
    }
}
