use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use futures::channel::mpsc::Sender;

use crate::buffer::{DocFormat, open_doc_with_epub_cfg, rasterize_mupdf_page, save_rgba_png};
use crate::config::{EpubConfig, PipeConfig};
use crate::error::Result;
use crate::pane::PaneId;
use crate::render::WorkerEvent;

static CROP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct RegionSelectState {
    pub pipe_name: Option<String>,
    pub pane_id: PaneId,
    pub start_pos: Option<(f32, f32)>,
    pub cur_pos: Option<(f32, f32)>,
}

impl RegionSelectState {
    pub fn normalized_pane_rect(&self) -> Option<[f32; 4]> {
        let (sx, sy) = self.start_pos?;
        let (cx, cy) = self.cur_pos?;
        let x0 = sx.min(cx);
        let y0 = sy.min(cy);
        let w = (sx - cx).abs();
        let h = (sy - cy).abs();
        Some([x0, y0, w, h])
    }
}

#[derive(Debug, Clone, Default)]
pub struct PipeTokens {
    pub selection: String,
    pub page_text: String,
    pub region_png: String,
    pub file: String,
    pub page_1based: String,
}

pub fn default_tesseract_ocr_pipe() -> PipeConfig {
    PipeConfig {
        program: "tesseract".to_owned(),
        args: vec!["{region_png}".to_owned(), "stdout".to_owned()],
        stdin: None,
        title: Some("OCR (Tesseract)".to_owned()),
        output: Some("float".to_owned()),
        region: true,
    }
}

/// Strictly substitute complete `argv` tokens (never shell-string interpolation).
/// Substitute one whole pipe template token (`{selection}` etc.);
/// non-token strings pass through unchanged. Whole-token only —
/// never inside a larger string (AGENTS.md: sys.pipe rule).
fn substitute_token(token: &str, tokens: &PipeTokens) -> String {
    match token {
        "{selection}" => tokens.selection.clone(),
        "{page_text}" => tokens.page_text.clone(),
        "{region_png}" => tokens.region_png.clone(),
        "{file}" => tokens.file.clone(),
        "{page}" => tokens.page_1based.clone(),
        other => other.to_owned(),
    }
}

pub fn build_pipe_argv(cfg: &PipeConfig, tokens: &PipeTokens) -> Vec<String> {
    cfg.args
        .iter()
        .map(|arg| substitute_token(arg, tokens))
        .collect()
}

pub fn build_pipe_stdin(cfg: &PipeConfig, tokens: &PipeTokens) -> Option<String> {
    let tpl = cfg.stdin.as_deref()?;
    Some(substitute_token(tpl.trim(), tokens))
}

pub fn pid_temp_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("leaf-{}", std::process::id()))
}

fn ensure_private_temp_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        match std::fs::symlink_metadata(dir) {
            Ok(meta) => {
                // A pre-existing symlink (or non-dir) at the predicted
                // PID path must never be followed for crop writes.
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(std::io::Error::other(format!(
                        "refusing non-private temp path {}",
                        dir.display()
                    )));
                }
                if meta.permissions().mode() & 0o777 != 0o700 {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
            }
            Err(_) => {
                let mut b = std::fs::DirBuilder::new();
                b.recursive(true).mode(0o700);
                b.create(dir)?;
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

pub fn sweep_pid_temp_dir() {
    let dir = pid_temp_dir();
    if let Ok(meta) = std::fs::symlink_metadata(&dir)
        && meta.is_dir()
        && !meta.file_type().is_symlink()
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Rasterize normalized page region `[nx0, ny0, nx1, ny1]` at `dpi`
/// to `<temp>/leaf-<pid>/crop-<seq>.png`.
/// Rasterize one normalized page region to packed RGBA bytes
/// (at `dpi`, clamped to 4096px per axis) for clipboard image copy.
/// `max_edge` caps the cropped region's longest edge (px) by
/// shrinking the render dimensions before rasterization.
pub fn rasterize_page_region_rgba(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    mupdf_page_idx: usize,
    norm_rect: [f32; 4],
    dpi: u32,
    max_edge: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    let doc = open_doc_with_epub_cfg(path, format, epub_cfg)?;
    let dpi_scale = dpi as f32 / 72.0_f32;
    let page = doc.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let pw = ((bounds.width() * dpi_scale).round() as u32).clamp(1, 4096);
    let ph = ((bounds.height() * dpi_scale).round() as u32).clamp(1, 4096);
    // Work cap: shrink the render so the cropped region lands near
    // `max_edge`px max edge instead of rasterizing a full-DPI page
    // just to crop a stamp-sized image out of it.
    let region_w = (norm_rect[2] - norm_rect[0]).clamp(0.0, 1.0) * pw as f32;
    let region_h = (norm_rect[3] - norm_rect[1]).clamp(0.0, 1.0) * ph as f32;
    let longest = region_w.max(region_h);
    let max_edge = max_edge as f32;
    let (pw, ph) = if longest > max_edge {
        let scale = max_edge / longest;
        (
            ((pw as f32 * scale).round() as u32).clamp(1, 4096),
            ((ph as f32 * scale).round() as u32).clamp(1, 4096),
        )
    } else {
        (pw, ph)
    };
    let Some(samples) =
        rasterize_mupdf_page(&doc, mupdf_page_idx, pw, ph, &|| false, &mut None, &|_| {})?
    else {
        return Err(crate::error::LeafError::Io(std::io::Error::other(
            "region raster aborted",
        )));
    };

    let pw = pw as usize;
    let ph = ph as usize;
    let stride = pw * 4;
    let x0 = ((norm_rect[0].clamp(0.0, 1.0) * pw as f32).floor() as usize).min(pw - 1);
    let y0 = ((norm_rect[1].clamp(0.0, 1.0) * ph as f32).floor() as usize).min(ph - 1);
    let x1 = ((norm_rect[2].clamp(0.0, 1.0) * pw as f32).ceil() as usize).clamp(x0 + 1, pw);
    let y1 = ((norm_rect[3].clamp(0.0, 1.0) * ph as f32).ceil() as usize).clamp(y0 + 1, ph);

    let crop_w = (x1 - x0) as u32;
    let crop_h = (y1 - y0) as u32;
    let mut crop_rgba = Vec::with_capacity((crop_w * crop_h * 4) as usize);
    for row in y0..y1 {
        let row_start = row * stride + x0 * 4;
        let row_end = row_start + (x1 - x0) * 4;
        crop_rgba.extend_from_slice(&samples[row_start..row_end]);
    }
    Ok((crop_rgba, crop_w, crop_h))
}

/// Same rasterization, saved as a PNG file in the private temp dir.
pub fn rasterize_page_region_png(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    mupdf_page_idx: usize,
    norm_rect: [f32; 4],
    dpi: u32,
    max_edge: u32,
) -> Result<PathBuf> {
    let (crop_rgba, crop_w, crop_h) = rasterize_page_region_rgba(
        path,
        format,
        epub_cfg,
        mupdf_page_idx,
        norm_rect,
        dpi,
        max_edge,
    )?;
    save_crop_png(&crop_rgba, crop_w, crop_h)
}

/// Save already-rasterized RGBA as a PNG in the private temp dir.
pub fn save_crop_png(rgba: &[u8], width: u32, height: u32) -> Result<PathBuf> {
    let dir = pid_temp_dir();
    ensure_private_temp_dir(&dir)?;
    let seq = CROP_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_path = dir.join(format!("crop-{seq}.png"));
    save_rgba_png(&out_path, width, height, rgba)?;
    Ok(out_path)
}

/// Hard caps for pipe children: output bytes kept in memory, and
/// wall-clock before the child is killed.
const PIPE_MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const PIPE_TIMEOUT_SECS: u64 = 120;

fn read_capped(r: impl std::io::Read) -> (Vec<u8>, bool) {
    use std::io::Read as _;
    let mut buf = Vec::new();
    // A read error mid-stream means the buffer is incomplete: report
    // it as truncated rather than presenting partial output as whole.
    let read_failed = r
        .take(PIPE_MAX_OUTPUT_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err();
    let over = buf.len() as u64 > PIPE_MAX_OUTPUT_BYTES;
    if over {
        buf.truncate(PIPE_MAX_OUTPUT_BYTES as usize);
    }
    (buf, read_failed || over)
}

/// Join a capped-reader thread with a bounded grace period. A
/// grandchild inheriting the pipe can block EOF forever after the
/// direct child exits; the reader then detaches (its eventual send
/// lands on a dropped receiver) instead of wedging the pipe thread.
fn join_reader_bounded(rx: std::sync::mpsc::Receiver<(Vec<u8>, bool)>) -> (Vec<u8>, bool) {
    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(v) => v,
        Err(_) => (Vec::new(), true),
    }
}

pub fn spawn_pipe_command(
    seq: u64,
    name: String,
    cfg: PipeConfig,
    tokens: PipeTokens,
    source_page: u32,
    temp_crop: Option<PathBuf>,
    events_tx: Sender<WorkerEvent>,
) {
    let title = cfg.title.clone().unwrap_or_else(|| format!("pipe:{name}"));
    // Empty `{selection}`: toast via the existing PipeFinished error path
    // (engine clears `active_pipe` and shows an Error toast) instead of
    let uses_selection = cfg.args.iter().any(|a| a == "{selection}")
        || cfg
            .stdin
            .as_deref()
            .is_some_and(|s| s.trim() == "{selection}");
    if uses_selection && tokens.selection.trim().is_empty() {
        if let Some(crop) = &temp_crop {
            let _ = std::fs::remove_file(crop);
        }
        crate::render::pool::try_send_event(
            &events_tx,
            WorkerEvent::PipeFinished {
                seq,
                name,
                title,
                output_mode: cfg.output.clone().unwrap_or_else(|| "float".to_owned()),
                source_page,
                stdout_text: None,
                error_msg: Some("Empty {selection}: make a selection first".to_owned()),
                temp_crop,
            },
        );
        return;
    }

    let argv = build_pipe_argv(&cfg, &tokens);
    let stdin_payload = build_pipe_stdin(&cfg, &tokens);
    let output_mode = cfg.output.clone().unwrap_or_else(|| "float".to_owned());
    let program = cfg.program;

    // Clones let the spawn-failure fallback below still report through
    // PipeFinished (the closure owns the originals and is dropped on Err).
    let err_tx = events_tx.clone();
    let err_name = name.clone();
    let err_title = title.clone();
    let err_output_mode = output_mode.clone();
    let err_crop = temp_crop.clone();

    let spawn_result = std::thread::Builder::new()
        .name(format!("leaf-pipe-{name}"))
        .spawn(move || {
            let mut cmd = Command::new(&program);
            cmd.args(&argv)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if stdin_payload.is_some() {
                cmd.stdin(Stdio::piped());
            } else {
                cmd.stdin(Stdio::null());
            }

            let res = match cmd.spawn() {
                Ok(mut child) => {
                    let mut writer_failed = false;
                    if let Some(input) = stdin_payload
                        && let Some(mut child_in) = child.stdin.take()
                    {
                        // Write stdin on a helper thread while this thread
                        // collects stdout/stderr: writing inline deadlocks
                        if std::thread::Builder::new()
                            .name(format!("leaf-pipe-{name}-stdin"))
                            .spawn(move || {
                                if let Err(e) = child_in.write_all(input.as_bytes()) {
                                    tracing::warn!(%e, "pipe stdin write failed; pipe input truncated");
                                }
                            })
                            .is_err()
                        {
                            writer_failed = true;
                        }
                    }
                    if writer_failed {
                        let _ = child.kill();
                        (None, Some("failed to start stdin writer thread".to_owned()))
                    } else {
                        // Capped reader threads + deadline poll: a runaway
                        // pipe (`yes`, a huge dump) can neither OOM us
                        // nor wedge `active_pipe` forever.
                        let spawn_reader = |stream: Option<std::process::ChildStdout>, nm: &str| {
                            stream.and_then(|r| {
                                let (tx, rx) = std::sync::mpsc::channel();
                                std::thread::Builder::new()
                                    .name(nm.to_owned())
                                    .spawn(move || {
                                        let _ = tx.send(read_capped(r));
                                    })
                                    .ok()?;
                                Some(rx)
                            })
                        };
                        let spawn_reader_err = |stream: Option<std::process::ChildStderr>| {
                            stream.and_then(|r| {
                                let (tx, rx) = std::sync::mpsc::channel();
                                std::thread::Builder::new()
                                    .name("leaf-pipe-stderr".to_owned())
                                    .spawn(move || {
                                        let _ = tx.send(read_capped(r));
                                    })
                                    .ok()?;
                                Some(rx)
                            })
                        };
                        let out_thread = spawn_reader(child.stdout.take(), "leaf-pipe-stdout");
                        let err_thread = spawn_reader_err(child.stderr.take());
                        let deadline = std::time::Instant::now()
                            + std::time::Duration::from_secs(PIPE_TIMEOUT_SECS);
                        let mut timed_out = false;
                        let status = loop {
                            match child.try_wait() {
                                Ok(Some(st)) => break Ok(st),
                                Ok(None) => {
                                    if std::time::Instant::now() >= deadline {
                                        timed_out = true;
                                        let _ = child.kill();
                                        break child.wait();
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(25));
                                }
                                Err(e) => break Err(e),
                            }
                        };
                        let (stdout_buf, stdout_trunc) =
                            out_thread.map(join_reader_bounded).unwrap_or_default();
                        let (stderr_buf, stderr_trunc) =
                            err_thread.map(join_reader_bounded).unwrap_or_default();
                        if timed_out {
                            (
                                None,
                                Some(format!(
                                    "Pipe '{name}' timed out after {PIPE_TIMEOUT_SECS}s"
                                )),
                            )
                        } else {
                            match status {
                                Ok(st) if st.success() => {
                                    let stdout = String::from_utf8_lossy(&stdout_buf).into_owned();
                                    if stdout_trunc {
                                        (
                                            None,
                                            Some(format!(
                                                "Pipe '{name}' output exceeded {} MiB cap",
                                                PIPE_MAX_OUTPUT_BYTES / (1024 * 1024)
                                            )),
                                        )
                                    } else if stdout.trim().is_empty() {
                                        // Empty/whitespace-only stdout must surface
                                        // as a toast (PipeFinished error path in the
                                        // engine), not a blank float/clipboard yank.
                                        (None, Some(format!("Pipe '{name}' produced no output")))
                                    } else {
                                        (Some(stdout), None)
                                    }
                                }
                                Ok(st) => {
                                    let stderr = String::from_utf8_lossy(&stderr_buf).into_owned();
                                    let suffix = if stderr_trunc {
                                        " (stderr truncated)"
                                    } else {
                                        ""
                                    };
                                    (
                                        None,
                                        Some(format!(
                                            "Exited with {}: {}{}",
                                            st,
                                            stderr.trim(),
                                            suffix
                                        )),
                                    )
                                }
                                Err(e) => (None, Some(e.to_string())),
                            }
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => (
                    None,
                    Some(format!("Pipe binary '{program}' not found in PATH")),
                ),
                Err(err) => (None, Some(format!("Failed to run '{program}': {err}"))),
            };

            if let Some(crop) = &temp_crop {
                let _ = std::fs::remove_file(crop);
            }

            crate::render::pool::send_event(&events_tx, WorkerEvent::PipeFinished {
                seq,
                name,
                title,
                output_mode,
                source_page,
                stdout_text: res.0,
                error_msg: res.1,
                temp_crop,
            });
        });

    // Previously `let _ =` discarded this Err and `active_pipe` hung
    // forever in the engine. Send the same PipeFinished error event.
    if let Err(e) = spawn_result {
        let error_msg = format!("Failed to start pipe '{err_name}': {e}");
        if let Some(crop) = &err_crop {
            let _ = std::fs::remove_file(crop);
        }
        crate::render::pool::try_send_event(
            &err_tx,
            WorkerEvent::PipeFinished {
                seq,
                name: err_name,
                title: err_title,
                output_mode: err_output_mode,
                source_page,
                stdout_text: None,
                error_msg: Some(error_msg),
                temp_crop: err_crop,
            },
        );
    }
}
