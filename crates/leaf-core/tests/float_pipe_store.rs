use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use futures::channel::mpsc::unbounded;
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use leaf_core::buffer::DocFormat;
use leaf_core::config::{Config, EpubConfig, PipeConfig, XdgDirs};
use leaf_core::float::{
    EPUB_FOOTNOTE_MAX_CHARS, FloatPayload, FloatSurfaceState, FloatTier, extract_epub_footnote,
};
use leaf_core::pane::{MagnifyState, PaneId, SplitSlot, ZoomMode};
use leaf_core::pipe::{
    PipeTokens, build_pipe_argv, pid_temp_dir, rasterize_page_region_png, spawn_pipe_command,
    sweep_pid_temp_dir,
};
use leaf_core::render::WorkerEvent;
use leaf_core::{AppState, NotifySeverity};

/// Serialises tests that touch the shared PID temp dir: the crop test
/// writes+asserts a file under `pid_temp_dir()`, while the SQLite test's
/// `shutdown_flush` sweeps that whole directory. Run in parallel they race
/// (crop.exists() flakily false). Lock held for each test's whole body.
static PID_TEMP_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn pid_temp_serial() -> std::sync::MutexGuard<'static, ()> {
    PID_TEMP_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_footnote_epub(path: &Path) {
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
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/content.opf", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Footnote Book</dc:title>
    <dc:language>en</dc:language>
    <dc:identifier id="uid">urn:uuid:fn-book</dc:identifier>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="notes" href="notes.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/><itemref idref="notes"/></spine>
</package>"#,
    )
    .unwrap();

    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch1</title></head><body>
<p>See note <a href="notes.xhtml#fn1">1</a>.</p>
</body></html>"#,
    )
    .unwrap();

    let long_prose = "word ".repeat(500);
    zw.start_file("OEBPS/notes.xhtml", deflated).unwrap();
    zw.write_all(
        format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Notes</title></head><body>
<aside id="fn1"><p>Footnote body with <em>emphasis</em> and   spacing.</p></aside>
<aside id="long"><p>{long_prose}</p></aside>
</body></html>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zw.finish().unwrap();
}

fn write_multipage_pdf(path: &Path, count: usize) {
    let mut doc = mupdf::pdf::PdfDocument::new();
    for _ in 0..count {
        let _p = doc.new_page(mupdf::Size::A4).unwrap();
    }
    doc.save(path.to_str().unwrap()).unwrap();
}

fn make_xdg(tmp: &TempDir) -> XdgDirs {
    let xdg = XdgDirs::for_temp_root(tmp.path());
    std::fs::create_dir_all(&xdg.config_dir).unwrap();
    std::fs::create_dir_all(&xdg.data_dir).unwrap();
    std::fs::create_dir_all(&xdg.state_dir).unwrap();
    std::fs::create_dir_all(&xdg.cache_dir).unwrap();
    xdg
}

#[test]
fn test_epub_footnote_extraction_and_float_auto_flip() {
    let tmp = TempDir::new().unwrap();
    let epub = tmp.path().join("fn.epub");
    write_footnote_epub(&epub);

    let short = extract_epub_footnote(&epub, "notes.xhtml#fn1").unwrap();
    assert_eq!(short, "Footnote body with emphasis and spacing.");

    let capped = extract_epub_footnote(&epub, "OEBPS/notes.xhtml#long").unwrap();
    assert!(capped.chars().count() <= EPUB_FOOTNOTE_MAX_CHARS);
    assert!(capped.ends_with('…'));

    // Auto-flip geometry: anchor near bottom-right of 800x600 pane flips above anchor & clamps left.
    let mut alloc = leaf_core::pane::PaneIdAllocator::default();
    let pid: PaneId = alloc.alloc();
    let float = FloatSurfaceState {
        pane_id: pid,
        tier: FloatTier::Tier3Focused,
        anchor_pane_rect: [650.0, 520.0, 120.0, 20.0],
        preferred_w: 400.0,
        preferred_h: 220.0,
        hover_seq: 1,
        pointer_over_link: false,
        pointer_over_card: false,
        payload: FloatPayload::EpubFootnote {
            title: "Note".to_owned(),
            plain_text: short,
            target_page: 1,
            norm_y: 0.0,
            scroll_line: 0,
        },
    };
    let [x, y, w, h] = float.compute_rect_in_pane(800.0, 600.0);
    assert!(x + w <= 800.0 - 8.0 + 1e-3);
    assert!(y + h <= 520.0); // Flipped above `ay = 520.0`!
}

#[test]
fn test_safe_argv_pipe_notfound_crop_and_sweep() {
    let _serial = pid_temp_serial();
    let cfg = PipeConfig {
        program: "env".to_owned(),
        args: vec![
            "printf".to_owned(),
            "%s".to_owned(),
            "{selection}".to_owned(),
        ],
        stdin: None,
        title: Some("safe".to_owned()),
        output: Some("float".to_owned()),
        region: false,
    };
    let payload = "; echo PWNED && rm -rf /nonexistent".to_owned();
    let tokens = PipeTokens {
        selection: payload.clone(),
        ..Default::default()
    };
    let argv = build_pipe_argv(&cfg, &tokens);
    assert_eq!(argv, vec!["printf", "%s", &payload]);

    let (tx, mut rx) = unbounded();
    spawn_pipe_command("safe".to_owned(), cfg, tokens.clone(), 0, None, tx.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got = None;
    while Instant::now() < deadline {
        if let Ok(WorkerEvent::PipeFinished {
            stdout_text,
            error_msg,
            ..
        }) = rx.try_recv()
        {
            got = Some((stdout_text, error_msg));
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let (stdout, err) = got.expect("pipe should complete");
    assert_eq!(err, None);
    // Shell metacharacters were passed literally without subshell interpretation!
    assert_eq!(stdout.as_deref(), Some(payload.as_str()));

    // NotFound error mapping.
    let missing_cfg = PipeConfig {
        program: "leaf-nonexistent-binary-99999".to_owned(),
        args: Vec::new(),
        ..Default::default()
    };
    spawn_pipe_command("missing".to_owned(), missing_cfg, tokens, 0, None, tx);
    let tmp_xdg_app_wait = Instant::now() + Duration::from_secs(5);
    let mut err_msg = None;
    while Instant::now() < tmp_xdg_app_wait {
        if let Ok(WorkerEvent::PipeFinished { error_msg, .. }) = rx.try_recv() {
            err_msg = error_msg;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        err_msg
            .as_deref()
            .is_some_and(|m| m.contains("not found in PATH"))
    );

    // 300 DPI region crop + PID temp dir sweep.
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("crop.pdf");
    write_multipage_pdf(&pdf, 1);
    let crop = rasterize_page_region_png(
        &pdf,
        DocFormat::Pdf,
        &EpubConfig::default(),
        0,
        [0.1, 0.1, 0.4, 0.4],
    )
    .unwrap();
    assert!(crop.exists());
    let magic = std::fs::read(&crop).unwrap();
    assert_eq!(&magic[..4], b"\x89PNG");
    sweep_pid_temp_dir();
    assert!(!pid_temp_dir().exists());
}

#[test]
fn test_pipe_large_stdin_empty_stdout_and_empty_selection() {
    fn await_pipe(
        rx: &mut futures::channel::mpsc::UnboundedReceiver<WorkerEvent>,
        secs: u64,
    ) -> (Option<String>, Option<String>) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if let Ok(WorkerEvent::PipeFinished {
                stdout_text,
                error_msg,
                ..
            }) = rx.try_recv()
            {
                return (stdout_text, error_msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("pipe did not complete within {secs}s (possible stdin deadlock)");
    }

    // >64KiB stdin: writing stdin inline before draining stdout deadlocked
    // (both pipe buffers fill). The writer-thread fix must complete.
    let big = "x".repeat(200_000);
    let (tx, mut rx) = unbounded();
    spawn_pipe_command(
        "bigstdin".to_owned(),
        PipeConfig {
            program: "cat".to_owned(),
            args: Vec::new(),
            stdin: Some("{page_text}".to_owned()),
            ..Default::default()
        },
        PipeTokens {
            page_text: big.clone(),
            ..Default::default()
        },
        0,
        None,
        tx.clone(),
    );
    let (stdout, err) = await_pipe(&mut rx, 10);
    assert_eq!(err, None);
    assert_eq!(stdout.as_deref(), Some(big.as_str()));

    // Empty stdout on success surfaces the error path, not a blank float.
    spawn_pipe_command(
        "empty".to_owned(),
        PipeConfig {
            program: "true".to_owned(),
            ..Default::default()
        },
        PipeTokens::default(),
        0,
        None,
        tx.clone(),
    );
    let (stdout, err) = await_pipe(&mut rx, 5);
    assert_eq!(stdout, None);
    assert!(
        err.as_deref()
            .is_some_and(|m| m.contains("produced no output"))
    );

    // Empty {selection} never spawns the binary.
    spawn_pipe_command(
        "nosel".to_owned(),
        PipeConfig {
            program: "cat".to_owned(),
            args: vec!["{selection}".to_owned()],
            ..Default::default()
        },
        PipeTokens {
            selection: "   ".to_owned(),
            ..Default::default()
        },
        0,
        None,
        tx,
    );
    let (stdout, err) = await_pipe(&mut rx, 5);
    assert_eq!(stdout, None);
    assert!(
        err.as_deref()
            .is_some_and(|m| m.contains("Empty {selection}"))
    );
}

#[test]
fn test_magnify_reticle_jitter_and_zoom_clamp() {
    let mut mag = MagnifyState::centered_in(1000.0, 800.0, Some((500.0, 400.0)));
    assert!((mag.zoom_factor - 3.0).abs() < 1e-4);

    // Zoom steps in 0.5x increments clamped cleanly within 1.5x..=6.0x.
    mag.step_zoom(false);
    assert!((mag.zoom_factor - 2.5).abs() < 1e-4);
    mag.step_zoom(false);
    mag.step_zoom(false);
    mag.step_zoom(false);
    assert!((mag.zoom_factor - 1.5).abs() < 1e-4);
    for _ in 0..12 {
        mag.step_zoom(true);
    }
    assert!((mag.zoom_factor - 6.0).abs() < 1e-4);

    // Keyboard reticle ignores mouse jitter < 8px from anchor.
    mag.move_reticle(40.0, 0.0, 1000.0, 800.0, (500.0, 400.0));
    assert!(mag.keyboard_reticle);
    assert!((mag.center_pane_pos.0 - 540.0).abs() < 1e-3);

    mag.on_mouse_move((504.0, 403.0), 1000.0, 800.0); // distance 5px < 8px -> ignored!
    assert!(mag.keyboard_reticle);
    assert!((mag.center_pane_pos.0 - 540.0).abs() < 1e-3);

    mag.on_mouse_move((520.0, 400.0), 1000.0, 800.0); // distance 20px >= 8px -> tracks mouse!
    assert!(!mag.keyboard_reticle);
    assert!((mag.center_pane_pos.0 - 520.0).abs() < 1e-3);
}

#[test]
fn test_sqlite_wal_persistence_and_flush_on_exit() {
    let _serial = pid_temp_serial();
    let tmp = TempDir::new().unwrap();
    let xdg = make_xdg(&tmp);
    let pdf = tmp.path().join("persist.pdf");
    write_multipage_pdf(&pdf, 6);

    {
        let (tx, _rx) = unbounded();
        let mut app = AppState::new(xdg.clone(), Config::default(), tx);
        app.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
        app.jump_to_page(SplitSlot::Primary, 3, 0.42, true);
        app.active_pane_mut().overrides.zoom_mode = Some(ZoomMode::Manual(1.75));
        app.persist_pane_doc_state(SplitSlot::Primary);
        app.record_yank("Persistent yank phrase".to_owned());
        let mut bm_effs = Vec::new();
        app.set_bookmark('m', &mut bm_effs);
        app.set_bookmark('G', &mut bm_effs);
        app.shutdown_flush();
    }

    // Reopen fresh AppState on the same XDG data dir -> hydrates recent_files, yank_ring, bookmarks, and doc state.
    let (tx2, _rx2) = unbounded();
    let mut app2 = AppState::new(xdg, Config::default(), tx2);
    assert_eq!(app2.recent_files.len(), 1);
    assert_eq!(
        app2.yank_ring.first().map(String::as_str),
        Some("Persistent yank phrase")
    );
    let canon_pdf = std::fs::canonicalize(&pdf).unwrap();
    assert_eq!(
        app2.bookmarks.get_local(&canon_pdf, 'm').map(|b| b.page),
        Some(3)
    );
    assert_eq!(app2.bookmarks.get_global('G').map(|b| b.page), Some(3));

    app2.open_path_in_slot(&pdf, SplitSlot::Primary).unwrap();
    let p = app2.active_pane();
    assert_eq!(p.active_page, 3);
    assert!((p.anchor.norm_y - 0.42).abs() < 0.01);
    assert_eq!(p.effective_view().zoom_mode, ZoomMode::Manual(1.75));

    // Also confirm NotFound pipe binary error toast is clean through AppState.
    let t = app2.push_toast(
        NotifySeverity::Error,
        "pipe:err",
        "Pipe binary 'foo' not found in PATH",
    );
    assert_eq!(t.severity, NotifySeverity::Error);
}
