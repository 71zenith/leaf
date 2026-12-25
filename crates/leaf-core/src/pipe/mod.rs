use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use futures::channel::mpsc::Sender;

use crate::buffer::{
    DocFormat, PasswordStore, RasterHooks, RasterRequest, open_doc_with_epub_config, save_rgba_png,
};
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
        let (start_x, start_y) = self.start_pos?;
        let (point_x, point_y) = self.cur_pos?;
        let x0 = start_x.min(point_x);
        let y0 = start_y.min(point_y);
        let w = (start_x - point_x).abs();
        let h = (start_y - point_y).abs();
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

/// Substitutes one whole pipe template token (`{selection}` etc.), passing
/// non-tokens through unchanged; never interpolates inside a larger string.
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

fn build_pipe_argv(cfg: &PipeConfig, tokens: &PipeTokens) -> Vec<String> {
    cfg.args
        .iter()
        .map(|arg| substitute_token(arg, tokens))
        .collect()
}

fn build_pipe_stdin(cfg: &PipeConfig, tokens: &PipeTokens) -> Option<String> {
    let tpl = cfg.stdin.as_deref()?;
    Some(substitute_token(tpl.trim(), tokens))
}

fn pid_temp_dir() -> PathBuf {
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
                // Never follow a pre-existing symlink at the predictable PID
                // path when writing crops.
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    tracing::warn!(path = %dir.display(), "refusing non-private pipe temp path");
                    return Err(std::io::Error::other(format!(
                        "refusing non-private temp path {}",
                        dir.display()
                    )));
                }
                if meta.permissions().mode() & 0o777 != 0o700 {
                    tracing::debug!(path = %dir.display(), "chmodding pipe temp dir to 0700");
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
            }
            Err(_) => {
                let mut b = std::fs::DirBuilder::new();
                b.recursive(true).mode(0o700);
                b.create(dir)?;
                tracing::debug!(path = %dir.display(), "created private pipe temp dir");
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
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => tracing::debug!(path = %dir.display(), "swept pipe temp dir"),
            Err(e) => tracing::warn!(path = %dir.display(), %e, "failed to sweep pipe temp dir"),
        }
    }
}

/// Rasterizes one normalized page region to packed RGBA at `dpi`, each axis
/// clamped to 4096px; `max_edge` caps the crop's longest edge by pre-shrinking.
pub fn rasterize_page_region_rgba(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    passwords: &PasswordStore,
    mupdf_page_idx: usize,
    norm_rect: [f32; 4],
    dpi: u32,
    max_edge: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    let document = open_doc_with_epub_config(path, format, epub_cfg, passwords)?;
    let dpi_scale = dpi as f32 / 72.0_f32;
    let page = document.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let pw = ((bounds.width() * dpi_scale).round() as u32).clamp(1, 4096);
    let ph = ((bounds.height() * dpi_scale).round() as u32).clamp(1, 4096);
    // Shrink the render so the crop lands near `max_edge` instead of
    // rasterizing a full-DPI page just to cut a stamp-sized region out of it.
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
    let Some(samples) = crate::buffer::rasterize_mupdf_page_for_format(
        &document,
        RasterRequest {
            mupdf_page_idx,
            target_w: pw,
            target_h: ph,
            format,
            record_display_list: false,
        },
        RasterHooks::NEVER_ABORT,
        &mut None,
    )?
    else {
        return Err(crate::error::LeafError::Io(std::io::Error::other(
            "region raster aborted",
        )));
    };

    let pw = pw as usize;
    let ph = ph as usize;
    let stride = pw.saturating_mul(4);
    if pw == 0 || ph == 0 || samples.len() < ph.saturating_mul(stride) {
        return Err(crate::error::LeafError::Io(std::io::Error::other(
            "invalid region raster dimensions",
        )));
    }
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
    passwords: &PasswordStore,
    mupdf_page_idx: usize,
    norm_rect: [f32; 4],
    dpi: u32,
    max_edge: u32,
) -> Result<PathBuf> {
    let (crop_rgba, crop_w, crop_h) = rasterize_page_region_rgba(
        path,
        format,
        epub_cfg,
        passwords,
        mupdf_page_idx,
        norm_rect,
        dpi,
        max_edge,
    )?;
    save_crop_png(&crop_rgba, crop_w, crop_h)
}

fn save_crop_png(rgba: &[u8], width: u32, height: u32) -> Result<PathBuf> {
    let dir = pid_temp_dir();
    ensure_private_temp_dir(&dir)?;
    let seq = CROP_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_path = dir.join(format!("crop-{seq}.png"));
    save_rgba_png(&out_path, width, height, rgba)?;
    tracing::debug!(path = %out_path.display(), width, height, "saved pipe crop PNG");
    Ok(out_path)
}

/// Caps for pipe children: in-memory output bytes and wall-clock before kill.
const PIPE_MAX_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const PIPE_TIMEOUT_SECS: u64 = 120;

fn read_capped(r: impl std::io::Read) -> (Vec<u8>, bool) {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    // A mid-stream read error leaves the buffer incomplete, so report it as truncated.
    let read_failed = match r.take(PIPE_MAX_OUTPUT_BYTES + 1).read_to_end(&mut bytes) {
        Ok(_) => false,
        Err(e) => {
            tracing::warn!(%e, "pipe stream read failed; output marked truncated");
            true
        }
    };
    let over = bytes.len() as u64 > PIPE_MAX_OUTPUT_BYTES;
    if over {
        tracing::warn!(
            cap_bytes = PIPE_MAX_OUTPUT_BYTES,
            "pipe stream exceeded output cap; truncating"
        );
        bytes.truncate(PIPE_MAX_OUTPUT_BYTES as usize);
    }
    (bytes, read_failed || over)
}

/// Joins a capped reader with a bounded grace period: a grandchild holding the
/// pipe can block EOF forever, so the reader detaches instead of wedging us.
fn join_reader_bounded(rx: std::sync::mpsc::Receiver<(Vec<u8>, bool)>) -> (Vec<u8>, bool) {
    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(%e, "pipe reader thread did not finish within 2s; detaching");
            (Vec::new(), true)
        }
    }
}

fn remove_temp_crop(crop: &Path) {
    if let Err(e) = std::fs::remove_file(crop)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %crop.display(), %e, "failed to remove pipe temp crop");
    }
}

fn spawn_capped_reader<R: std::io::Read + Send + 'static>(
    stream: Option<R>,
    thread_name: &str,
) -> Option<std::sync::mpsc::Receiver<(Vec<u8>, bool)>> {
    let reader = stream?;
    let (tx, rx) = std::sync::mpsc::channel();
    match std::thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            if tx.send(read_capped(reader)).is_err() {
                tracing::debug!("pipe reader receiver dropped before send");
            }
        }) {
        Ok(_) => Some(rx),
        Err(e) => {
            tracing::warn!(thread = thread_name, %e, "failed to spawn pipe reader thread");
            None
        }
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
    // Empty `{selection}`: report via PipeFinished so the engine clears `active_pipe`.
    let uses_selection = cfg.args.iter().any(|a| a == "{selection}")
        || cfg
            .stdin
            .as_deref()
            .is_some_and(|s| s.trim() == "{selection}");
    if uses_selection && tokens.selection.trim().is_empty() {
        tracing::warn!(seq, name = %name, "pipe aborted: empty {{selection}}");
        if let Some(crop) = &temp_crop {
            remove_temp_crop(crop);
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

    // Clones survive the closure (dropped on Err) so spawn failure can still report.
    let err_tx = events_tx.clone();
    let err_name = name.clone();
    let err_title = title.clone();
    let err_output_mode = output_mode.clone();
    let err_crop = temp_crop.clone();

    let spawn_result = std::thread::Builder::new()
        .name(format!("leaf-pipe-{name}"))
        .spawn(move || {
            let _span = tracing::info_span!("pipe.exec", name = %name).entered();
            let mut cmd = Command::new(&program);
            cmd.args(&argv)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if stdin_payload.is_some() {
                cmd.stdin(Stdio::piped());
            } else {
                cmd.stdin(Stdio::null());
            }

            tracing::info!(seq, name = %name, program = %program, argc = argv.len(), has_stdin = stdin_payload.is_some(), "spawning pipe command");
            let res = match cmd.spawn() {
                Ok(mut child) => {
                    let mut writer_failed = false;
                    if let Some(input) = stdin_payload
                        && let Some(mut child_in) = child.stdin.take()
                    {
                        // Write stdin on a helper thread: writing inline
                        // deadlocks while we drain stdout/stderr.
                        if let Err(e) = std::thread::Builder::new()
                            .name(format!("leaf-pipe-{name}-stdin"))
                            .spawn(move || {
                                if let Err(e) = child_in.write_all(input.as_bytes()) {
                                    tracing::warn!(%e, "pipe stdin write failed; pipe input truncated");
                                }
                            })
                        {
                            tracing::warn!(seq, name = %name, %e, "failed to spawn pipe stdin writer thread");
                            writer_failed = true;
                        }
                    }
                    if writer_failed {
                        if let Err(e) = child.kill() { tracing::warn!(seq, name = %name, %e, "failed to kill pipe child after stdin writer failure"); }
                        if let Err(e) = child.wait() { tracing::warn!(seq, name = %name, %e, "failed to wait on pipe child after stdin writer failure"); }
                        (None, Some("failed to start stdin writer thread".to_owned()))
                    } else {
                        // Capped readers plus a deadline: a runaway pipe can
                        // neither OOM us nor wedge `active_pipe`.
                        let out_thread =
                            spawn_capped_reader(child.stdout.take(), "leaf-pipe-stdout");
                        let err_thread =
                            spawn_capped_reader(child.stderr.take(), "leaf-pipe-stderr");
                        let deadline = std::time::Instant::now()
                            + std::time::Duration::from_secs(PIPE_TIMEOUT_SECS);
                        let mut timed_out = false;
                        let status = loop {
                            match child.try_wait() {
                                Ok(Some(status)) => break Ok(status),
                                Ok(None) => {
                                    if std::time::Instant::now() >= deadline {
                                        timed_out = true;
                                        if let Err(e) = child.kill() {
                                            tracing::warn!(seq, name = %name, %e, "failed to kill timed-out pipe child");
                                        }
                                        break child.wait();
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(25));
                                }
                                Err(e) => break Err(e),
                            }
                        };
                        let (stdout_bytes, stdout_trunc) =
                            out_thread.map(join_reader_bounded).unwrap_or_default();
                        let (stderr_bytes, stderr_trunc) =
                            err_thread.map(join_reader_bounded).unwrap_or_default();
                        if timed_out {
                            tracing::warn!(seq, name = %name, timeout_secs = PIPE_TIMEOUT_SECS, "pipe command timed out; killed");
                            (None, Some(format!("Pipe '{name}' timed out after {PIPE_TIMEOUT_SECS}s")))
                        } else {
                            match status {
                                Ok(status) if status.success() => {
                                    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
                                    if stdout_trunc {
                                        tracing::warn!(seq, name = %name, "pipe command stdout truncated");
                                        (None, Some(format!("Pipe '{name}' output exceeded {} MiB cap", PIPE_MAX_OUTPUT_BYTES / (1024 * 1024))))
                                    } else if stdout.trim().is_empty() {
                                        // Empty stdout becomes a toast, not a blank float or clipboard yank.
                                        tracing::debug!(seq, name = %name, "pipe command produced no output");
                                        (None, Some(format!("Pipe '{name}' produced no output")))
                                    } else {
                                        tracing::debug!(seq, name = %name, bytes = stdout.len(), "pipe command succeeded");
                                        (Some(stdout), None)
                                    }
                                }
                                Ok(status) => {
                                    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
                                    tracing::warn!(seq, name = %name, %status, stderr_trunc, "pipe command exited non-zero");
                                    let suffix = if stderr_trunc { " (stderr truncated)" } else { "" };
                                    (None, Some(format!("Exited with {status}: {}{suffix}", stderr.trim())))
                                }
                                Err(e) => {
                                    tracing::warn!(seq, name = %name, %e, "pipe command wait failed");
                                    (None, Some(e.to_string()))
                                }
                            }
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    tracing::warn!(seq, name = %name, program = %program, "pipe binary not found in PATH");
                    (
                        None,
                        Some(format!("Pipe binary '{program}' not found in PATH")),
                    )
                }
                Err(err) => {
                    tracing::warn!(seq, name = %name, program = %program, %err, "failed to spawn pipe binary");
                    (None, Some(format!("Failed to run '{program}': {err}")))
                }
            };

            if let Some(crop) = &temp_crop {
                remove_temp_crop(crop);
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

    // Dropping this Err would leave `active_pipe` stuck, so report it as PipeFinished.
    if let Err(e) = spawn_result {
        tracing::warn!(seq, name = %err_name, %e, "failed to spawn pipe worker thread");
        let error_msg = format!("Failed to start pipe '{err_name}': {e}");
        if let Some(crop) = &err_crop {
            remove_temp_crop(crop);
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

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::sync::mpsc;
    use std::time::Duration;

    fn sample_tokens() -> PipeTokens {
        PipeTokens {
            selection: "hello world".to_owned(),
            page_text: "full page".to_owned(),
            region_png: "/tmp/crop.png".to_owned(),
            file: "/tmp/book.pdf".to_owned(),
            page_1based: "42".to_owned(),
        }
    }

    fn recv_event(mut rx: futures::channel::mpsc::Receiver<WorkerEvent>) -> WorkerEvent {
        let (tx, wait_rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            if let Some(ev) = futures::executor::block_on(rx.next()) {
                let _ = tx.send(ev);
            }
        });
        wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timed out waiting for PipeFinished event")
    }

    #[test]
    fn substitute_token_replaces_only_whole_tokens() {
        let tokens = sample_tokens();
        assert_eq!(substitute_token("{selection}", &tokens), "hello world");
        assert_eq!(substitute_token("{page_text}", &tokens), "full page");
        assert_eq!(substitute_token("{region_png}", &tokens), "/tmp/crop.png");
        assert_eq!(substitute_token("{file}", &tokens), "/tmp/book.pdf");
        assert_eq!(substitute_token("{page}", &tokens), "42");

        // Partial tokens, unknown tokens, and shell expressions pass through literally.
        assert_eq!(
            substitute_token("prefix-{selection}", &tokens),
            "prefix-{selection}"
        );
        assert_eq!(substitute_token("{file}:1", &tokens), "{file}:1");
        assert_eq!(substitute_token("{crop}", &tokens), "{crop}");
        assert_eq!(substitute_token("$(echo hi)", &tokens), "$(echo hi)");
        assert_eq!(substitute_token("$HOME", &tokens), "$HOME");
    }

    #[test]
    fn build_pipe_argv_and_stdin_apply_whole_token_substitution() {
        let tokens = sample_tokens();
        let cfg = PipeConfig {
            program: "echo".to_owned(),
            args: vec![
                "{selection}".to_owned(),
                "x={file}".to_owned(),
                "{page}".to_owned(),
                "{crop}".to_owned(),
            ],
            stdin: Some("  {selection}  ".to_owned()),
            title: None,
            output: None,
            region: false,
        };
        assert_eq!(
            build_pipe_argv(&cfg, &tokens),
            vec!["hello world", "x={file}", "42", "{crop}"]
        );
        assert_eq!(
            build_pipe_stdin(&cfg, &tokens).as_deref(),
            Some("hello world")
        );

        let partial_stdin = PipeConfig {
            stdin: Some("prompt: {selection}".to_owned()),
            ..cfg
        };
        assert_eq!(
            build_pipe_stdin(&partial_stdin, &tokens).as_deref(),
            Some("prompt: {selection}")
        );
    }

    #[test]
    fn spawn_pipe_command_echo_outputs_stdout_without_shell_expansion() {
        let (tx, rx) = futures::channel::mpsc::channel(4);
        let cfg = PipeConfig {
            program: "echo".to_owned(),
            args: vec![
                "{selection}".to_owned(),
                "$(echo nope)".to_owned(),
                "prefix-{file}".to_owned(),
            ],
            stdin: None,
            title: Some("Echo".to_owned()),
            output: Some("toast".to_owned()),
            region: false,
        };
        spawn_pipe_command(7, "echo".to_owned(), cfg, sample_tokens(), 3, None, tx);

        let WorkerEvent::PipeFinished {
            seq,
            name,
            title,
            output_mode,
            source_page,
            stdout_text,
            error_msg,
            ..
        } = recv_event(rx)
        else {
            panic!("expected PipeFinished");
        };
        assert_eq!(seq, 7);
        assert_eq!(name, "echo");
        assert_eq!(title, "Echo");
        assert_eq!(output_mode, "toast");
        assert_eq!(source_page, 3);
        assert!(error_msg.is_none());
        assert_eq!(
            stdout_text.as_deref().map(str::trim),
            Some("hello world $(echo nope) prefix-{file}")
        );
    }

    #[test]
    fn spawn_pipe_command_true_reports_no_output_error() {
        let (tx, rx) = futures::channel::mpsc::channel(4);
        let cfg = PipeConfig {
            program: "true".to_owned(),
            args: vec![],
            stdin: None,
            title: None,
            output: None,
            region: false,
        };
        spawn_pipe_command(1, "noop".to_owned(), cfg, sample_tokens(), 0, None, tx);

        let WorkerEvent::PipeFinished {
            stdout_text,
            error_msg,
            ..
        } = recv_event(rx)
        else {
            panic!("expected PipeFinished");
        };
        assert!(stdout_text.is_none());
        let msg = error_msg.expect("empty stdout should produce an error message");
        assert!(msg.contains("no output"), "unexpected message: {msg}");
    }

    #[test]
    fn spawn_pipe_command_false_reports_nonzero_exit() {
        let (tx, rx) = futures::channel::mpsc::channel(4);
        let cfg = PipeConfig {
            program: "false".to_owned(),
            args: vec![],
            stdin: None,
            title: None,
            output: None,
            region: false,
        };
        spawn_pipe_command(2, "fail".to_owned(), cfg, sample_tokens(), 0, None, tx);

        let WorkerEvent::PipeFinished {
            stdout_text,
            error_msg,
            ..
        } = recv_event(rx)
        else {
            panic!("expected PipeFinished");
        };
        assert!(stdout_text.is_none());
        let msg = error_msg.expect("non-zero exit should report error");
        assert!(msg.starts_with("Exited with "), "unexpected message: {msg}");
    }

    #[test]
    fn spawn_pipe_command_empty_selection_aborts_early_and_removes_crop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let crop = dir.path().join("crop.png");
        std::fs::write(&crop, b"png").expect("write crop");

        let (tx, rx) = futures::channel::mpsc::channel(4);
        let cfg = PipeConfig {
            program: "echo".to_owned(),
            args: vec!["{selection}".to_owned()],
            stdin: None,
            title: None,
            output: None,
            region: false,
        };
        let tokens = PipeTokens {
            selection: "   \n\t  ".to_owned(),
            ..sample_tokens()
        };
        spawn_pipe_command(3, "sel".to_owned(), cfg, tokens, 1, Some(crop.clone()), tx);

        let WorkerEvent::PipeFinished {
            stdout_text,
            error_msg,
            ..
        } = recv_event(rx)
        else {
            panic!("expected PipeFinished");
        };
        assert!(stdout_text.is_none());
        let msg = error_msg.expect("empty selection should abort");
        assert!(
            msg.contains("Empty {selection}"),
            "unexpected message: {msg}"
        );
        assert!(!crop.exists(), "temp crop should be cleaned up on abort");
    }

    #[test]
    fn spawn_pipe_command_missing_binary_reports_not_found() {
        let (tx, rx) = futures::channel::mpsc::channel(4);
        let cfg = PipeConfig {
            program: "leaf-nonexistent-pipe-binary-xyz".to_owned(),
            args: vec![],
            stdin: None,
            title: None,
            output: None,
            region: false,
        };
        spawn_pipe_command(4, "missing".to_owned(), cfg, sample_tokens(), 0, None, tx);

        let WorkerEvent::PipeFinished {
            stdout_text,
            error_msg,
            ..
        } = recv_event(rx)
        else {
            panic!("expected PipeFinished");
        };
        assert!(stdout_text.is_none());
        let msg = error_msg.expect("missing binary should report error");
        assert!(
            msg.contains("not found in PATH"),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn remove_temp_crop_removes_file_and_ignores_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let crop = dir.path().join("temp-crop.png");
        std::fs::write(&crop, b"data").expect("write temp crop");
        assert!(crop.exists());

        remove_temp_crop(&crop);
        assert!(!crop.exists());

        // Calling again on the now-missing path must silently ignore NotFound.
        remove_temp_crop(&crop);
    }
}
