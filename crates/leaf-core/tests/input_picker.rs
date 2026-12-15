use std::io::Write;
use std::path::Path;

use futures::channel::mpsc::unbounded;
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use leaf_core::buffer::{DocFormat, LinkTarget, extract_page_links};
use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, EpubConfig, XdgDirs};
use leaf_core::keymap::{
    EscAction, InputRouter, KeyResolution, KeyResolver, KeyTrie, LogicalKey, ModifiersState,
    OverlayTier, PressedKeyGuard, RawKeyInput, canonicalize_key,
};
use leaf_core::pane::{ReadingDirection, ScrollMode, SplitSlot, SpreadMode, ZoomMode};
use leaf_core::picker::{PickerPayload, PickerSource};
use leaf_core::{AppState, InputMode};

fn write_labeled_pdf(path: &Path) {
    let mut doc = mupdf::pdf::PdfDocument::new();
    for _ in 0..5 {
        let _page = doc.new_page(mupdf::Size::A4).unwrap();
    }
    doc.set_page_label_rule(mupdf::PageLabelRule {
        index: 0,
        style: mupdf::PageLabelStyle::LowerRoman,
        prefix: String::new(),
        start: 1,
    })
    .unwrap();
    doc.set_page_label_rule(mupdf::PageLabelRule {
        index: 2,
        style: mupdf::PageLabelStyle::Decimal,
        prefix: String::new(),
        start: 1,
    })
    .unwrap();
    doc.save(path.to_str().unwrap()).unwrap();
}

fn write_linked_epub(path: &Path, title: &str) {
    let file = std::fs::File::create(path).unwrap();
    let mut zw = ZipWriter::new(file);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default();

    zw.start_file("mimetype", stored).unwrap();
    zw.write_all(b"application/epub+zip").unwrap();

    zw.start_file("META-INF/container.xml", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/content.opf", deflated).unwrap();
    zw.write_all(
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:language>en</dc:language>
    <dc:identifier id="uid">urn:uuid:5678</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#
        )
        .as_bytes(),
    )
    .unwrap();

    zw.start_file("OEBPS/toc.ncx", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head><meta name="dtb:uid" content="urn:uuid:5678"/></head>
  <docTitle><text>Linked Book</text></docTitle>
  <navMap>
    <navPoint id="n1" playOrder="1"><navLabel><text>Chapter 1</text></navLabel><content src="ch1.xhtml"/></navPoint>
    <navPoint id="n2" playOrder="2"><navLabel><text>Chapter 2</text></navLabel><content src="ch2.xhtml"/></navPoint>
  </navMap>
</ncx>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch1</title></head><body>
<h1>Chapter 1</h1>
<p>See <a href="ch2.xhtml">Chapter Two</a> or visit <a href="https://example.com">Example</a>.</p>
</body></html>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/ch2.xhtml", deflated).unwrap();
    zw.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch2</title></head><body>
<h1>Chapter 2</h1>
<p>Second chapter content here.</p>
</body></html>"#,
    )
    .unwrap();
    zw.finish().unwrap();
}

fn make_test_app(tmp: &TempDir) -> (AppState, XdgDirs) {
    let xdg = XdgDirs::from_root(tmp.path());
    std::fs::create_dir_all(&xdg.config_dir).unwrap();
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    std::fs::create_dir_all(&xdg.state_dir).unwrap();
    std::fs::create_dir_all(&xdg.cache_dir).unwrap();
    let cfg = Config::default();
    let (tx, _rx) = unbounded();
    (AppState::new(xdg.clone(), cfg, tx), xdg)
}

#[test]
fn test_toml_deep_merge_rules_chains_and_reload() {
    let user_toml = r#"
[chains]
jump_and_top = ["nav.bottom", "nav.top"]

[keymap.normal]
"j" = { unbind = true }
"J" = "chain:jump_and_top"

[[rules]]
pattern = "*.pdf"
scroll_mode = "paged"
spread = "dual"
"#;
    let cfg = Config::from_toml_str(Some(user_toml), None).unwrap();
    // Prepended rule overrides PDF defaults cleanly.
    let pdf_settings = cfg.view_settings_for_path(Some(Path::new("paper.pdf")));
    assert_eq!(pdf_settings.scroll_mode, ScrollMode::Paged);
    assert_eq!(pdf_settings.spread, SpreadMode::Dual);
    // Built-in .cbz rule still intact behind prepended user PDF rule.
    let cbz_settings = cfg.view_settings_for_path(Some(Path::new("manga.cbz")));
    assert_eq!(cbz_settings.scroll_mode, ScrollMode::Paged);
    assert!(cbz_settings.spread_offset);

    // Per-field fall-through: a partial user *.cbz rule overrides only the
    // fields it specifies; the built-in cbz rule fills the rest. (The old
    // first-match-break discarded the entire built-in rule.)
    let partial_cfg = Config::from_toml_str(
        Some("[[rules]]\npattern = \"*.cbz\"\nscroll_mode = \"continuous\"\n"),
        None,
    )
    .unwrap();
    let partial_cbz = partial_cfg.view_settings_for_path(Some(Path::new("manga.cbz")));
    assert_eq!(partial_cbz.scroll_mode, ScrollMode::Continuous);
    assert_eq!(partial_cbz.spread, SpreadMode::Dual);
    assert_eq!(partial_cbz.direction, ReadingDirection::Rtl);
    assert!(partial_cbz.spread_offset);

    // `unbind = true` removed `j`, while `J` resolved to chain `jump_and_top`.
    let trie = KeyTrie::from_config(&cfg.raw);
    assert!(!trie.normal.children.contains_key("j"));
    let chain_cmds = trie
        .normal
        .children
        .get("J")
        .unwrap()
        .action
        .as_ref()
        .unwrap();
    assert_eq!(chain_cmds.len(), 2);
    assert_eq!(chain_cmds[0].name, "nav.bottom");
    assert_eq!(chain_cmds[1].name, "nav.top");

    // Live reload preserves WindowOverrides while updating base_view & rejects invalid TOML.
    let tmp = TempDir::new().unwrap();
    let (mut app, xdg) = make_test_app(&tmp);
    let pdf = tmp.path().join("doc.pdf");
    write_labeled_pdf(&pdf);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    app.active_pane_mut().overrides.zoom_mode = Some(ZoomMode::Manual(2.25));

    // Write invalid TOML -> reload_config returns Err and preserves existing config.
    std::fs::write(xdg.config_file(), "[broken\n").unwrap();
    assert!(app.reload_config().is_err());

    // Write valid TOML changing PDF default scroll_mode -> preserves ZoomMode::Manual(2.25) override.
    std::fs::write(
        xdg.config_file(),
        "[[rules]]\npattern = \"*.pdf\"\nscroll_mode = \"paged\"\n",
    )
    .unwrap();
    app.reload_config().unwrap();
    let eff = app.active_pane().effective_view();
    assert_eq!(eff.scroll_mode, ScrollMode::Paged);
    assert_eq!(eff.zoom_mode, ZoomMode::Manual(2.25));
}

#[test]
fn test_key_canonicalizer_release_guard_and_unfocus() {
    let shift_g = RawKeyInput {
        physical_code: Some(42),
        key: LogicalKey::Character("g".to_owned()),
        modifiers: ModifiersState {
            shift: true,
            ..Default::default()
        },
        is_repeat: false,
    };
    assert_eq!(canonicalize_key(&shift_g).as_deref(), Some("G"));

    let colon = RawKeyInput {
        physical_code: Some(39),
        key: LogicalKey::Character(":".to_owned()),
        modifiers: ModifiersState {
            shift: true,
            ..Default::default()
        },
        is_repeat: false,
    };
    assert_eq!(canonicalize_key(&colon).as_deref(), Some(":"));

    let ctrl_d = RawKeyInput {
        physical_code: Some(32),
        key: LogicalKey::Character("D".to_owned()),
        modifiers: ModifiersState {
            control: true,
            ..Default::default()
        },
        is_repeat: false,
    };
    assert_eq!(canonicalize_key(&ctrl_d).as_deref(), Some("C-d"));

    let meta_x = RawKeyInput {
        physical_code: Some(45),
        key: LogicalKey::Character("x".to_owned()),
        modifiers: ModifiersState {
            alt: true,
            ..Default::default()
        },
        is_repeat: false,
    };
    assert_eq!(canonicalize_key(&meta_x).as_deref(), Some("M-x"));

    let empty = RawKeyInput {
        physical_code: None,
        key: LogicalKey::Character(String::new()),
        modifiers: ModifiersState::default(),
        is_repeat: false,
    };
    assert_eq!(canonicalize_key(&empty), None);

    // PressedKeyGuard tracks modal transition suppressions & Window::Unfocused clears router.
    let mut guard = PressedKeyGuard::default();
    guard.suppress_on_transition([32, 45]);
    assert!(guard.should_ignore_release(Some(32)));
    assert!(!guard.should_ignore_release(Some(32)));
    assert!(guard.should_ignore_release(Some(45)));
    assert!(!guard.should_ignore_release(Some(99)));

    let mut router = InputRouter {
        ime_preedit_active: true,
        ..Default::default()
    };
    router.release_guard.suppress_on_transition([10]);
    let cfg = Config::default();
    let trie = KeyTrie::from_config(&cfg.raw);
    let _ = router.resolver.feed("SPC", &trie, InputMode::Normal);
    assert!(router.resolver.is_pending());
    router.on_unfocused();
    assert!(!router.ime_preedit_active);
    assert!(!router.resolver.is_pending());
    assert!(!router.release_guard.should_ignore_release(Some(10)));
}

#[test]
fn test_trie_counts_chords_which_key_and_escape_unwind() {
    let cfg = Config::default();
    let trie = KeyTrie::from_config(&cfg.raw);
    let mut resolver = KeyResolver::default();

    // `0` at start dispatches immediate `view.zoom_fit_width` (not a count).
    match resolver.feed("0", &trie, InputMode::Normal) {
        KeyResolution::Matched { commands, count } => {
            assert_eq!(commands[0].name, "view.zoom_fit_width");
            assert_eq!(count, None);
        }
        other => panic!("expected immediate 0 match, got {other:?}"),
    }

    // `42G` accumulates count = 42 and dispatches `nav.goto_last` with count 42.
    assert!(matches!(
        resolver.feed("4", &trie, InputMode::Normal),
        KeyResolution::Pending {
            start_which_key_seq: None
        }
    ));
    assert!(matches!(
        resolver.feed("2", &trie, InputMode::Normal),
        KeyResolution::Pending {
            start_which_key_seq: None
        }
    ));
    match resolver.feed("G", &trie, InputMode::Normal) {
        KeyResolution::Matched { commands, count } => {
            assert_eq!(commands[0].name, "nav.goto_last");
            assert_eq!(count, Some(42));
        }
        other => panic!("expected 42G match, got {other:?}"),
    }

    // `SPC` starts `which-key` timer; stale seq is ignored; matching seq makes which-key visible;
    // then an unbound key clears chord and sets `redraw_dirty = true`.
    let seq = match resolver.feed("SPC", &trie, InputMode::Normal) {
        KeyResolution::Pending {
            start_which_key_seq: Some(s),
        } => s,
        other => panic!("expected which-key timer seq, got {other:?}"),
    };
    assert!(!resolver.on_which_key_timer(seq + 99));
    assert!(resolver.active_which_key().is_none());
    assert!(resolver.on_which_key_timer(seq));
    assert!(resolver.active_which_key().is_some());

    match resolver.feed("z", &trie, InputMode::Normal) {
        KeyResolution::Unbound { redraw_dirty } => {
            assert!(redraw_dirty);
        }
        other => panic!("expected Unbound after SPC z, got {other:?}"),
    }
    assert!(resolver.active_which_key().is_none());

    // Deterministic 5-step Esc unwind order:
    let mut router = InputRouter {
        has_search_or_selection: true,
        ..Default::default()
    };
    let _ = router.resolver.feed("SPC", &trie, InputMode::Normal);

    // 0) IME preedit blocks Esc.
    router.ime_preedit_active = true;
    assert!(matches!(
        router.resolve_escape(OverlayTier::ModalPicker, InputMode::Magnify),
        EscAction::NoOp
    ));
    router.ime_preedit_active = false;

    // 1) Picker beats Float, Chord, Submode, Selection.
    assert!(matches!(
        router.resolve_escape(OverlayTier::ModalPicker, InputMode::Magnify),
        EscAction::ClosePickerAndRestore
    ));
    // Re-arm chord to test step 2 > step 3.
    let _ = router.resolver.feed("SPC", &trie, InputMode::Normal);
    assert!(matches!(
        router.resolve_escape(
            OverlayTier::FocusedFloat {
                dismiss_on_unhandled: true
            },
            InputMode::Magnify
        ),
        EscAction::CloseFocusedFloat
    ));
    // 3) Pending chord beats Submode & Selection.
    assert!(matches!(
        router.resolve_escape(OverlayTier::None, InputMode::Magnify),
        EscAction::CancelPendingChord
    ));
    // 4) Submode beats Selection.
    assert!(matches!(
        router.resolve_escape(OverlayTier::None, InputMode::Magnify),
        EscAction::ExitSubmodeToNormal
    ));
    // 5) Clear Search/Selection last.
    assert!(matches!(
        router.resolve_escape(OverlayTier::None, InputMode::Normal),
        EscAction::ClearSearchOrSelection
    ));
}

#[test]
fn test_picker_ex_labels_aliases_mru_buffers_preview_and_links() {
    let tmp = TempDir::new().unwrap();
    let (mut app, _) = make_test_app(&tmp);

    let pdf = tmp.path().join("labeled.pdf");
    write_labeled_pdf(&pdf);
    let buf_pdf = app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();

    // 1) Ex `:ii` resolves logical label `"ii"` (page index 1), while `:4` jumps to physical page 4 (idx 3).
    app.open_picker(PickerSource::ExCommand);
    app.update_picker_query("ii".to_owned());
    let picker = app.picker.as_ref().unwrap();
    match &picker.candidates[0].payload {
        PickerPayload::Goto { page_idx, .. } => assert_eq!(*page_idx, 1),
        other => panic!("expected logical label Goto(1), got {other:?}"),
    }
    app.update_picker_query("4".to_owned());
    let picker = app.picker.as_ref().unwrap();
    match &picker.candidates[0].payload {
        PickerPayload::Goto { page_idx, .. } => assert_eq!(*page_idx, 3),
        other => panic!("expected physical Goto(3), got {other:?}"),
    }

    // 2) Alias `:vsp` resolves `pane.split_vertical` and args tail `:set spread dual` preserves args.
    app.update_picker_query("vsp".to_owned());
    let first_cmd = match &app.picker.as_ref().unwrap().candidates[0].payload {
        PickerPayload::Command { invocation, .. } => invocation.name.as_str(),
        other => panic!("expected command payload, got {other:?}"),
    };
    assert_eq!(first_cmd, "pane.split_vertical");

    app.update_picker_query("set spread dual".to_owned());
    match &app.picker.as_ref().unwrap().candidates[0].payload {
        PickerPayload::Command { invocation, .. } => {
            assert_eq!(invocation.name, "view.set");
            assert_eq!(invocation.args, vec!["spread", "dual"]);
        }
        other => panic!("expected set args tail, got {other:?}"),
    }
    app.close_picker_and_restore();

    // Commit `:vsp` and verify Ex MRU puts `"pane.split_vertical"` first on empty `:`.
    app.open_picker(PickerSource::ExCommand);
    app.update_picker_query("vsp".to_owned());
    let _ = app.commit_picker(false);
    assert!(matches!(
        app.layout,
        leaf_core::pane::SplitLayout::Dual { .. }
    ));
    app.enqueue_command(CommandInvocation::new("pane.close"));
    let _ = app.process_commands();

    app.open_picker(PickerSource::ExCommand);
    let top_ex = match &app.picker.as_ref().unwrap().candidates[0].payload {
        PickerPayload::Command { invocation, .. } => invocation.name.clone(),
        _ => String::new(),
    };
    assert_eq!(top_ex, "pane.split_vertical");
    app.close_picker_and_restore();

    // 3) Nucleo primary > marginalia ranking in M-x Commands picker.
    app.open_picker(PickerSource::Commands);
    app.update_picker_query("pane split".to_owned());
    let cmds_top = app.picker.as_ref().unwrap().candidates[0].primary.clone();
    assert!(cmds_top.starts_with("pane.split_"));
    assert!(
        app.picker.as_ref().unwrap().visible_slice().1.len()
            <= leaf_core::config::PickerConfig::default().visible_rows
    );
    app.close_picker_and_restore();

    // 4) Open Buffers puts alternate buffer (#) at index 0 for single-RET MRU swap!
    let epub = tmp.path().join("book.epub");
    write_linked_epub(&epub, "Linked Book");
    let buf_epub = app.open_path_in_slot(&epub, SplitSlot::Primary).unwrap();
    assert_ne!(buf_pdf, buf_epub);

    app.open_picker(PickerSource::Buffers);
    match app.picker.as_ref().unwrap().candidates[0].payload {
        PickerPayload::Buffer(id) => assert_eq!(id, buf_pdf),
        ref other => panic!("expected alternate buffer buf_pdf at index 0, got {other:?}"),
    }
    app.close_picker_and_restore();

    // 5) Consult Transient TOC preview moves viewport while typing/navigating and Esc restores scroll.
    app.jump_to_page(SplitSlot::Primary, 0, 0.25, false);
    let orig_page = app.active_pane().active_page;
    let orig_anchor = app.active_pane().anchor;
    app.open_picker(PickerSource::Toc);
    app.update_picker_query("Chapter 2".to_owned());
    // Transient live preview moved active page toward Chapter 2.
    assert_ne!(app.active_pane().active_page, orig_page);
    // Esc restores exact origin page & ScrollAnchor!
    app.close_picker_and_restore();
    assert_eq!(app.active_pane().active_page, orig_page);
    assert_eq!(app.active_pane().anchor, orig_anchor);

    // 6) EPUB PageLinks extraction finds both internal link (Chapter 2) and external URI.
    let epub_links =
        extract_page_links(&epub, DocFormat::Epub, &EpubConfig::default(), 0, 0).unwrap();
    assert!(
        epub_links
            .iter()
            .any(|l| matches!(&l.target, LinkTarget::Internal { page_idx, .. } if *page_idx > 0))
    );
    assert!(
        epub_links
            .iter()
            .any(|l| matches!(&l.target, LinkTarget::External(u) if u.contains("example.com")))
    );

    // 7) On-canvas `f` / `F` link hints (`link.follow` / `link.peek`) + prefix narrowing.
    app.jump_to_page(SplitSlot::Primary, 0, 0.0, false);
    app.enqueue_command(CommandInvocation::new("link.peek"));
    let _ = app.process_commands();
    assert_eq!(app.mode, InputMode::LinkHints);
    let hint_label = app
        .link_hints
        .as_ref()
        .unwrap()
        .items
        .iter()
        .find(|i| matches!(i.link.target, LinkTarget::Internal { .. }))
        .unwrap()
        .label
        .clone();
    for ch in hint_label.chars() {
        let _ = app.on_link_hint_char(ch);
    }
    assert_eq!(app.mode, InputMode::Normal);
    assert!(app.float.is_some());
    app.float = None;

    // 8) Local (`a`) and cross-buffer (`B`) bookmarks.
    let mut bm_effs = Vec::new();
    app.set_bookmark('a', &mut bm_effs);
    app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    app.jump_to_page(SplitSlot::Primary, 2, 0.35, false);
    app.set_bookmark('B', &mut bm_effs);
    app.open_path_in_slot(&epub, SplitSlot::Primary).unwrap();
    app.jump_bookmark('B', &mut bm_effs);
    assert_eq!(app.active_pane().active_page, 2);
    assert_eq!(
        app.buffers
            .get(app.active_pane().buffer_id.unwrap())
            .unwrap()
            .path,
        std::fs::canonicalize(&pdf).unwrap()
    );
    app.open_picker(PickerSource::Bookmarks);
    assert!(!app.picker.as_ref().unwrap().candidates.is_empty());
    app.close_picker_and_restore();
}
