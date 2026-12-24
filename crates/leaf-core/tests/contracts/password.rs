//! Contracts for encrypted-document password prompts.

use std::path::Path;

use base64::Engine as _;
use tempfile::TempDir;

use crate::helpers::*;
use leaf_core::pane::SplitSlot;
use leaf_core::picker::{PickerEdit, PickerSource};
use leaf_core::{EngineEffect, NotifySeverity};

/// RC4-40 (`/R 2`) encrypted PDF with user password "secret" and one page.
const ENCRYPTED_PDF_B64: &str = concat!(
    "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIg",
    "MCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFs0IDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBv",
    "YmoKPDwgL1R5cGUgL0ZvbnQgL1N1YnR5cGUgL1R5cGUxIC9CYXNlRm9udCAvSGVsdmV0aWNhID4+CmVu",
    "ZG9iago0IDAgb2JqCjw8IC9UeXBlIC9QYWdlIC9QYXJlbnQgMiAwIFIgL01lZGlhQm94IFswIDAgNTk1",
    "IDg0Ml0gL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgMyAwIFIgPj4gPj4gL0NvbnRlbnRzIDUgMCBS",
    "ID4+CmVuZG9iago1IDAgb2JqCjw8IC9MZW5ndGggNDIgPj4Kc3RyZWFtCga4lyIJhfj5p6zv5pHeQpg9",
    "fMK8MdTquVKpxIxqS/ev9FuGei1lYBbD0GVuZHN0cmVhbQplbmRvYmoKNiAwIG9iago8PCAvRmlsdGVy",
    "IC9TdGFuZGFyZCAvViAxIC9SIDIgL08gPDkyZmUwZjQ0NTRhZDRjOTY0NDY5M2YzM2MwN2NiNTRmNTg3",
    "ZGNlMWUyNjgyZmU5ZWNlYTYxMDdhMWVmNjMwZGQ+IC9VIDw5MDJkNmMwZDZiNzdhZGVmOTdjYTFjNzFl",
    "NDkzMDhjNjEzYjkxN2IyYWQ2ZWY3MTFhMGNiNDEwNzM3OTk0MzYwPiAvUCAtNCA+PgplbmRvYmoKeHJl",
    "ZgowIDcKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAw",
    "MDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMTg1IDAwMDAwIG4gCjAwMDAwMDAzMTEgMDAw",
    "MDAgbiAKMDAwMDAwMDQwMiAwMDAwMCBuIAp0cmFpbGVyCjw8IC9TaXplIDcgL1Jvb3QgMSAwIFIgL0Vu",
    "Y3J5cHQgNiAwIFIgL0lEIFs8MzAzMTMyMzMzNDM1MzYzNzM4Mzk2MTYyNjM2NDY1NjY+IDwzMDMxMzIz",
    "MzM0MzUzNjM3MzgzOTYxNjI2MzY0NjU2Nj5dID4+CnN0YXJ0eHJlZgo1OTcKJSVFT0YK",
);

fn write_encrypted_pdf(path: &Path) {
    std::fs::write(
        path,
        base64::engine::general_purpose::STANDARD
            .decode(ENCRYPTED_PDF_B64)
            .unwrap(),
    )
    .unwrap();
}

#[test]
fn encrypted_pdf_prompts_for_password_and_unlocks_after_a_wrong_attempt() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("locked.pdf");
    write_encrypted_pdf(&pdf);

    app.open_path_in_slot_auto(&pdf, SplitSlot::Primary)
        .unwrap();
    let picker = app.picker().expect("password picker should open");
    assert_eq!(picker.source, PickerSource::Password);
    assert!(picker.source.masks_query());
    assert!(app.active_pane().buffer_id.is_none());

    app.edit_picker_query(PickerEdit::Insert("wrong".to_owned()));
    let wrong_effects = cmd(&mut app, "picker.confirm");
    assert_eq!(app.picker().unwrap().source, PickerSource::Password);
    assert!(app.picker().unwrap().query.is_empty());
    assert!(app.active_pane().buffer_id.is_none());
    assert!(
        wrong_effects
            .iter()
            .any(|e| matches!(e, EngineEffect::Toast(t) if t.severity == NotifySeverity::Error))
    );

    app.edit_picker_query(PickerEdit::Insert("secret".to_owned()));
    let unlock_effects = cmd(&mut app, "picker.confirm");
    assert!(app.picker().is_none());
    let buffer_id = app
        .active_pane()
        .buffer_id
        .expect("buffer should attach after unlock");
    assert_eq!(app.buffers().get(buffer_id).unwrap().page_count(), 1);
    assert!(
        !unlock_effects
            .iter()
            .any(|e| matches!(e, EngineEffect::Toast(t) if t.severity == NotifySeverity::Error))
    );
}

#[test]
fn canceling_the_password_prompt_leaves_no_buffer() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _rx) = make_app(&tmp);
    let pdf = tmp.path().join("locked.pdf");
    write_encrypted_pdf(&pdf);

    app.open_path_in_slot_auto(&pdf, SplitSlot::Primary)
        .unwrap();
    assert!(matches!(
        app.picker().map(|p| p.source),
        Some(PickerSource::Password)
    ));
    let _ = cmd(&mut app, "picker.cancel");
    assert!(app.picker().is_none());
    assert!(app.active_pane().buffer_id.is_none());
}

#[test]
fn worker_open_password_required_prompts_and_unlocks() {
    let tmp = TempDir::new().unwrap();
    let (mut app, mut rx) = make_app(&tmp);
    let pdf = tmp.path().join("locked.pdf");
    write_encrypted_pdf(&pdf);

    app.open_path_on_worker_in_slot(&pdf, SplitSlot::Primary)
        .unwrap();
    pump_until(&mut app, &mut rx, |app| app.picker().is_some());
    assert_eq!(app.picker().unwrap().source, PickerSource::Password);

    app.edit_picker_query(PickerEdit::Insert("secret".to_owned()));
    let _ = cmd(&mut app, "picker.confirm");
    assert!(app.picker().is_none());
    let buffer_id = app.active_pane().buffer_id.unwrap();
    assert_eq!(app.buffers().get(buffer_id).unwrap().page_count(), 1);
}
