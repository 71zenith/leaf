use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{Receiver, channel};
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use leaf_core::command::CommandInvocation;
use leaf_core::config::{Config, XdgDirs};
use leaf_core::keymap::{KeyResolution, KeyResolver, KeyTrie};
use leaf_core::render::WorkerEvent;
use leaf_core::{AppState, EngineEffect, InputMode};

pub(crate) fn write_text_pdf(path: &Path, page_texts: &[&str]) {
    let mut objects: Vec<String> = Vec::new();
    let page_count = page_texts.len();
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        page_count
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
    for (i, txt) in page_texts.iter().enumerate() {
        let page_obj_num = 4 + i * 2;
        let stream_obj_num = page_obj_num + 1;
        let escaped = txt
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let stream_body = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET\n");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {stream_obj_num} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{}endstream",
            stream_body.len(),
            stream_body
        ));
    }
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
    }
    let xref_offset = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    bytes.extend_from_slice(b"0000000000 65535 f \n");
    for &off in offsets.iter().skip(1) {
        bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    std::fs::write(path, bytes).unwrap();
}

pub(crate) fn write_reflow_epub(path: &Path) {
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
    <dc:title>Reflow Book</dc:title>
    <dc:language>en</dc:language>
    <dc:identifier id="uid">urn:uuid:m3-epub</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="ch1"/></spine>
</package>"#,
    )
    .unwrap();
    zw.start_file("OEBPS/toc.ncx", deflated).unwrap();
    zw.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head><meta name="dtb:uid" content="urn:uuid:m3-epub"/></head>
  <docTitle><text>Reflow Book</text></docTitle>
  <navMap><navPoint id="n1" playOrder="1"><navLabel><text>Intro</text></navLabel><content src="ch1.xhtml"/></navPoint></navMap>
</ncx>"#,
    )
    .unwrap();
    let para = "<p>Leaf separates pure core state from GPU presentation while preserving sharp geometry and responsive search across many paragraphs of structured prose.</p>\n";
    let body = para.repeat(32);
    zw.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
    zw.write_all(
        format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch1</title></head><body><h1>Intro</h1>{body}</body></html>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zw.finish().unwrap();
}

pub(crate) fn make_app(tmp: &TempDir) -> (AppState, Receiver<WorkerEvent>) {
    make_app_with_config(tmp, Config::default())
}

pub(crate) fn make_app_with_config(
    tmp: &TempDir,
    config: Config,
) -> (AppState, Receiver<WorkerEvent>) {
    let xdg = XdgDirs::from_root(tmp.path());
    for d in [
        &xdg.config_dir,
        &xdg.data_dir,
        &xdg.state_dir,
        &xdg.cache_dir,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (tx, rx) = channel(64);
    (AppState::new(xdg, config, tx), rx)
}

pub(crate) fn cmd(app: &mut AppState, name: &str) -> Vec<EngineEffect> {
    app.enqueue_command(CommandInvocation::new(name));
    app.process_commands();
    app.drain_pending_effects()
}

pub(crate) fn pump_until(
    app: &mut AppState,
    rx: &mut Receiver<WorkerEvent>,
    done: impl Fn(&AppState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done(app) && Instant::now() < deadline {
        match rx.try_recv() {
            Ok(ev) => {
                app.handle_worker_event(ev);
                // Events during a pump are not asserted on; discard them so they cannot
                // leak into the next `cmd` drain.
                let _ = app.drain_pending_effects();
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert!(done(app), "timed out waiting for worker events");
}

pub(crate) fn feed_trie(trie: &KeyTrie, mode: InputMode, seq: &str) -> Option<String> {
    let mut resolver = KeyResolver::default();
    let mut last = None;
    for tok in seq.split_whitespace() {
        match resolver.feed(tok, trie, mode) {
            KeyResolution::Matched { commands, count: _ } => {
                last = Some(commands[0].name.clone());
            }
            KeyResolution::Pending { .. } => {}
            other => return Some(format!("unbound:{other:?}")),
        }
    }
    last
}
