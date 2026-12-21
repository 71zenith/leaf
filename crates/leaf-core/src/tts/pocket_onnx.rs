use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender as StdSender};
use std::time::Duration;

use futures::channel::mpsc::Sender as AsyncSender;

use super::{POCKET_TTS_SAMPLE_RATE, TtsBackend, TtsEvent, wsola};
use crate::render::WorkerEvent;
use crate::render::pool::send_event;

enum TtsCommand {
    Start {
        seq: u64,
        text: String,
        voice: String,
        speed: f32,
        model_dir: PathBuf,
    },
    Stop,
}

/// Live Pocket TTS backend backed by `ort` (`load-dynamic`) and `rodio`
/// on a dedicated worker thread.
///
/// Expects INT8 quantized `model.onnx` and `assets.json` inside `model_dir`
/// (`$XDG_DATA_HOME/leaf/tts` by default). Never downloads files silently.
pub struct PocketOnnxBackend {
    cmd_tx: StdSender<TtsCommand>,
    active_seq: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
}

impl PocketOnnxBackend {
    pub fn new(events_tx: AsyncSender<WorkerEvent>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let active_seq = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let worker_seq = Arc::clone(&active_seq);
        let worker_paused = Arc::clone(&paused);

        let _ = std::thread::Builder::new()
            .name("leaf-tts".to_owned())
            .spawn(move || worker_loop(cmd_rx, events_tx, worker_seq, worker_paused));

        Self {
            cmd_tx,
            active_seq,
            paused,
        }
    }
}

impl TtsBackend for PocketOnnxBackend {
    fn start_sentence(
        &self,
        seq: u64,
        text: String,
        voice: String,
        speed: f32,
        model_dir: PathBuf,
    ) {
        self.active_seq.store(seq, Ordering::Release);
        self.paused.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(TtsCommand::Start {
            seq,
            text,
            voice,
            speed,
            model_dir,
        });
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    fn stop(&self) {
        self.active_seq.store(0, Ordering::Release);
        self.paused.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(TtsCommand::Stop);
    }
}

struct LoadedModel {
    model_dir: PathBuf,
    _session: ort::session::Session,
}

fn ensure_model_files(model_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let model_path = model_dir.join("model.onnx");
    let assets_path = model_dir.join("assets.json");
    if !model_path.is_file() || !assets_path.is_file() {
        return Err(format!(
            "Pocket TTS INT8 model missing — expected model.onnx and assets.json in {}",
            model_dir.display()
        ));
    }
    Ok((model_path, assets_path))
}

fn load_model(model_dir: &Path) -> Result<LoadedModel, String> {
    let (model_path, _assets_path) = ensure_model_files(model_dir)?;
    let env = match std::env::var_os("ORT_DYLIB_PATH") {
        Some(dylib) => ort::init_from(dylib)
            .map_err(|e| format!("failed to load ORT dylib: {e}"))?
            .build()
            .map_err(|e| format!("failed to init ORT environment: {e}"))?,
        None => ort::init()
            .build()
            .map_err(|e| format!("failed to init ORT environment: {e}"))?,
    };
    let session = ort::session::Session::builder(&env)
        .map_err(|e| format!("ORT session builder failed: {e}"))?
        .commit_from_file(&model_path)
        .map_err(|e| format!("failed to load {}: {e}", model_path.display()))?;
    Ok(LoadedModel {
        model_dir: model_dir.to_path_buf(),
        _session: session,
    })
}

fn worker_loop(
    cmd_rx: Receiver<TtsCommand>,
    events_tx: AsyncSender<WorkerEvent>,
    active_seq: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
) {
    let mut loaded: Option<LoadedModel> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            TtsCommand::Stop => {}
            TtsCommand::Start {
                seq,
                text,
                voice,
                speed,
                model_dir,
            } => {
                if active_seq.load(Ordering::Acquire) != seq {
                    continue;
                }
                let need_load = loaded.as_ref().is_none_or(|m| m.model_dir != model_dir);
                if need_load {
                    match load_model(&model_dir) {
                        Ok(model) => loaded = Some(model),
                        Err(message) => {
                            tracing::warn!(%message, "TTS model unavailable");
                            send_event(
                                &events_tx,
                                WorkerEvent::Tts(TtsEvent::Error { seq, message }),
                            );
                            continue;
                        }
                    }
                }

                // Synthesize and stream PCM through rodio.
                tracing::debug!(seq, %voice, speed, chars = text.len(), "TTS sentence start");
                let samples = synthesize_placeholder_or_run(&text, speed);
                if let Err(message) = play_pcm_blocking(&samples, seq, &active_seq, &paused) {
                    tracing::warn!(%message, "TTS audio playback failed");
                    send_event(
                        &events_tx,
                        WorkerEvent::Tts(TtsEvent::Error { seq, message }),
                    );
                    continue;
                }
                if active_seq.load(Ordering::Acquire) == seq {
                    send_event(
                        &events_tx,
                        WorkerEvent::Tts(TtsEvent::SentenceFinished { seq }),
                    );
                }
            }
        }
    }
}

/// Apply WSOLA pitch-preserving time stretching to synthesized mono PCM.
fn synthesize_placeholder_or_run(text: &str, speed: f32) -> Vec<f32> {
    // Duration proportional to text length until the exact model tensor
    // signature from the user's INT8 export is wired in.
    let est_secs = (text.chars().count() as f32 / 18.0).clamp(0.2, 8.0);
    let raw = vec![0.0f32; (POCKET_TTS_SAMPLE_RATE as f32 * est_secs) as usize];
    wsola::time_stretch_mono(&raw, POCKET_TTS_SAMPLE_RATE, speed)
}

fn play_pcm_blocking(
    samples: &[f32],
    seq: u64,
    active_seq: &AtomicU64,
    paused: &AtomicBool,
) -> Result<(), String> {
    if samples.is_empty() {
        return Ok(());
    }
    let stream = rodio::OutputStreamBuilder::open_default_stream()
        .map_err(|e| format!("audio output unavailable: {e}"))?;
    let sink = rodio::Sink::connect_new(stream.mixer());
    let source = rodio::buffer::SamplesBuffer::new(1, POCKET_TTS_SAMPLE_RATE, samples.to_vec());
    sink.append(source);
    sink.play();

    while !sink.empty() {
        if active_seq.load(Ordering::Acquire) != seq {
            sink.stop();
            return Ok(());
        }
        if paused.load(Ordering::Acquire) {
            sink.pause();
        } else {
            sink.play();
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}
