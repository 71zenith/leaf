use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use futures::channel::mpsc::UnboundedSender;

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

/// Strictly substitute complete `argv` tokens (never shell-string interpolation).
pub fn build_pipe_argv(cfg: &PipeConfig, tokens: &PipeTokens) -> Vec<String> {
    cfg.args
        .iter()
        .map(|arg| match arg.as_str() {
            "{selection}" => tokens.selection.clone(),
            "{page_text}" => tokens.page_text.clone(),
            "{region_png}" => tokens.region_png.clone(),
            "{file}" => tokens.file.clone(),
            "{page}" => tokens.page_1based.clone(),
            other => other.to_owned(),
        })
        .collect()
}

pub fn build_pipe_stdin(cfg: &PipeConfig, tokens: &PipeTokens) -> Option<String> {
    let tpl = cfg.stdin.as_deref()?;
    Some(match tpl.trim() {
        "{selection}" => tokens.selection.clone(),
        "{page_text}" => tokens.page_text.clone(),
        "{region_png}" => tokens.region_png.clone(),
        "{file}" => tokens.file.clone(),
        "{page}" => tokens.page_1based.clone(),
        other => other.to_owned(),
    })
}

pub fn pid_temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!("leaf-{}", std::process::id()))
}

pub fn sweep_pid_temp_dir() {
    let dir = pid_temp_dir();
    if dir.exists() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Rasterize normalized page region `[nx0, ny0, nx1, ny1]` at `300 DPI` to `<temp>/leaf-<pid>/crop-<seq>.png`.
pub fn rasterize_page_region_png(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    mupdf_page_idx: usize,
    norm_rect: [f32; 4],
) -> Result<PathBuf> {
    let doc = open_doc_with_epub_cfg(path, format, epub_cfg)?;
    let page = doc.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let dpi_scale = 300.0_f32 / 72.0_f32;
    let pw = ((bounds.width() * dpi_scale).round() as u32).clamp(1, 4096);
    let ph = ((bounds.height() * dpi_scale).round() as u32).clamp(1, 4096);
    let Some(samples) = rasterize_mupdf_page(&doc, mupdf_page_idx, pw, ph, &|| false)? else {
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

    let dir = pid_temp_dir();
    std::fs::create_dir_all(&dir)?;
    let seq = CROP_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_path = dir.join(format!("crop-{seq}.png"));
    save_rgba_png(&out_path, crop_w, crop_h, &crop_rgba)?;
    Ok(out_path)
}

pub fn spawn_pipe_command(
    name: String,
    cfg: PipeConfig,
    tokens: PipeTokens,
    source_page: u32,
    temp_crop: Option<PathBuf>,
    events_tx: UnboundedSender<WorkerEvent>,
) {
    let argv = build_pipe_argv(&cfg, &tokens);
    let stdin_payload = build_pipe_stdin(&cfg, &tokens);
    let output_mode = cfg
        .output
        .clone()
        .unwrap_or_else(|| "float".to_owned());
    let title = cfg.title.unwrap_or_else(|| format!("pipe:{name}"));
    let program = cfg.program;

    let _ = std::thread::Builder::new()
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
                    if let Some(input) = stdin_payload
                        && let Some(mut child_in) = child.stdin.take()
                    {
                        let _ = child_in.write_all(input.as_bytes());
                    }
                    match child.wait_with_output() {
                        Ok(out) => {
                            if out.status.success() {
                                let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                                (Some(stdout), None)
                            } else {
                                let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
                                (
                                    None,
                                    Some(format!(
                                        "Exited with {}: {}",
                                        out.status,
                                        stderr.trim()
                                    )),
                                )
                            }
                        }
                        Err(e) => (None, Some(e.to_string())),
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

            let _ = events_tx.unbounded_send(WorkerEvent::PipeFinished {
                name,
                title,
                output_mode,
                source_page,
                stdout_text: res.0,
                error_msg: res.1,
                temp_crop,
            });
        });
}
