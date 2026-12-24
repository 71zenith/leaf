use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender as StdSender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::channel::mpsc::Sender as AsyncSender;
use ort::value::Tensor;
use serde::Deserialize;

use super::tokenizer::{SentencePieceTokenizer, decode_f16_base64};
use super::{TtsBackend, TtsEvent, wsola};
use crate::render::WorkerEvent;
use crate::render::pool::send_event;

const GATE_TEXT: [f32; 3] = [1.0, 0.0, 0.0];
const GATE_LATENT: [f32; 3] = [0.0, 1.0, 0.0];
const GATE_COND: [f32; 3] = [0.0, 0.0, 1.0];

enum TtsCommand {
    Start {
        seq: u64,
        text: String,
        voice: String,
        speed: f32,
        model_dir: PathBuf,
    },
    Prefetch {
        text: String,
        voice: String,
        model_dir: PathBuf,
    },
    Stop,
}

/// Live Pocket TTS backend on a dedicated worker thread (`ort` + `rodio`).
/// Expects INT8 `model.onnx` and `assets.json` in `model_dir`; never downloads.
pub struct PocketOnnxBackend {
    cmd_tx: StdSender<TtsCommand>,
    active_seq: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    pause_ms: Arc<AtomicU64>,
    prefetch_cap: Arc<AtomicUsize>,
}

impl PocketOnnxBackend {
    pub fn new(events_tx: AsyncSender<WorkerEvent>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let active_seq = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let pause_ms = Arc::new(AtomicU64::new(140));
        let prefetch_cap = Arc::new(AtomicUsize::new(3));
        let worker_seq = Arc::clone(&active_seq);
        let worker_paused = Arc::clone(&paused);
        let worker_volume = Arc::clone(&volume_bits);
        let worker_pause_ms = Arc::clone(&pause_ms);
        let worker_prefetch_cap = Arc::clone(&prefetch_cap);

        let _ = std::thread::Builder::new()
            .name("leaf-tts".to_owned())
            .spawn(move || {
                worker_loop(
                    cmd_rx,
                    events_tx,
                    worker_seq,
                    worker_paused,
                    worker_volume,
                    worker_pause_ms,
                    worker_prefetch_cap,
                )
            });

        Self {
            cmd_tx,
            active_seq,
            paused,
            volume_bits,
            pause_ms,
            prefetch_cap,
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

    fn prefetch_sentence(&self, text: String, voice: String, model_dir: PathBuf) {
        let _ = self.cmd_tx.send(TtsCommand::Prefetch {
            text,
            voice,
            model_dir,
        });
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    fn set_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.volume_bits.store(clamped.to_bits(), Ordering::Release);
    }

    fn set_pause_ms(&self, ms: u64) {
        self.pause_ms.store(ms.min(2000), Ordering::Release);
    }

    fn set_prefetch_cap(&self, cap: usize) {
        self.prefetch_cap.store(cap.clamp(1, 5), Ordering::Release);
    }

    fn stop(&self) {
        self.active_seq.store(0, Ordering::Release);
        self.paused.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(TtsCommand::Stop);
    }
}

#[derive(Deserialize)]
struct AssetsFile {
    config: ModelConfig,
    tokenizer: String,
    voices: HashMap<String, String>,
}

#[derive(Deserialize)]
struct ModelConfig {
    sample_rate: u32,
    frame_rate: f32,
    latent_dim: usize,
    model_dim: usize,
    flow_layers: usize,
    flow_heads: usize,
    flow_head_dim: usize,
    mimi_layers: usize,
    mimi_heads: usize,
    mimi_head_dim: usize,
    mimi_kv_len: usize,
    mimi_steps_per_latent: usize,
    conv_state_size: usize,
    sampler_decode_steps: f32,
    temperature: f32,
    eos_threshold: f32,
    frames_after_eos: Option<usize>,
    tokens_per_second_estimate: f32,
    gen_seconds_padding: f32,
    voices: HashMap<String, [usize; 2]>,
}

struct KvCache {
    buf: Vec<f32>,
    entry_size: usize,
    len: usize,
    shape: [usize; 5], // [layers, 2, 1, heads, head_dim]
}

impl KvCache {
    fn new(layers: usize, heads: usize, head_dim: usize, cap: usize) -> Self {
        let entry_size = layers * 2 * heads * head_dim;
        Self {
            buf: vec![0.0; cap * entry_size],
            entry_size,
            len: 0,
            shape: [layers, 2, 1, heads, head_dim],
        }
    }

    fn append(&mut self, values: &[f32]) {
        if self.entry_size == 0 || values.is_empty() {
            return;
        }
        let extra = values.len() / self.entry_size;
        let needed = (self.len + extra) * self.entry_size;
        if needed > self.buf.len() {
            let new_cap = needed.max(self.buf.len() * 2);
            self.buf.resize(new_cap, 0.0);
        }
        let start = self.len * self.entry_size;
        let copy_len = extra * self.entry_size;
        self.buf[start..start + copy_len].copy_from_slice(&values[..copy_len]);
        self.len += extra;
    }

    fn window_tensor(&self, fixed_size: Option<usize>) -> Result<Tensor<f32>, String> {
        let [layers, kv, batch, heads, head_dim] = self.shape;
        match fixed_size {
            None => {
                let end = self.len * self.entry_size;
                Tensor::from_array((
                    [self.len, layers, kv, batch, heads, head_dim],
                    self.buf[..end].to_vec(),
                ))
                .map_err(|e| format!("flow_kv tensor failed: {e}"))
            }
            Some(size) => {
                let mut out = vec![0.0f32; size * self.entry_size];
                if self.len >= size {
                    let start = (self.len - size) * self.entry_size;
                    out.copy_from_slice(&self.buf[start..start + size * self.entry_size]);
                } else if self.len > 0 {
                    let dst_start = (size - self.len) * self.entry_size;
                    let src_end = self.len * self.entry_size;
                    out[dst_start..].copy_from_slice(&self.buf[..src_end]);
                }
                Tensor::from_array(([size, layers, kv, batch, heads, head_dim], out))
                    .map_err(|e| format!("mimi_kv tensor failed: {e}"))
            }
        }
    }
}

struct XorShift64(u64);

impl XorShift64 {
    fn from_clock() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self(nanos.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_uniform(&mut self) -> f32 {
        // Strictly inside (0, 1] so ln() never produces -inf.
        let v = (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32;
        v.max(1e-7)
    }

    fn fill_normal(&mut self, out: &mut [f32], std: f32) {
        let mut i = 0;
        while i < out.len() {
            let u1 = self.next_uniform();
            let u2 = self.next_uniform();
            let mag = (-2.0 * u1.ln()).sqrt() * std;
            let theta = 2.0 * std::f32::consts::PI * u2;
            out[i] = mag * theta.cos();
            if i + 1 < out.len() {
                out[i + 1] = mag * theta.sin();
            }
            i += 2;
        }
    }
}

pub(crate) struct LoadedModel {
    model_dir: PathBuf,
    session: ort::session::Session,
    input_names: HashSet<String>,
    config: ModelConfig,
    tokenizer: SentencePieceTokenizer,
    voice_blobs: HashMap<String, String>,
    voice_cache: HashMap<String, (Vec<f32>, usize)>,
    rng: XorShift64,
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

pub(crate) fn load_model(model_dir: &Path) -> Result<LoadedModel, String> {
    let (model_path, assets_path) = ensure_model_files(model_dir)?;
    let assets_str = std::fs::read_to_string(&assets_path)
        .map_err(|e| format!("failed to read {}: {e}", assets_path.display()))?;
    let assets: AssetsFile = serde_json::from_str(&assets_str)
        .map_err(|e| format!("failed to parse {}: {e}", assets_path.display()))?;
    let tokenizer = SentencePieceTokenizer::from_base64(&assets.tokenizer)?;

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
        .with_intra_threads(2)
        .map_err(|e| format!("ORT thread config failed: {e}"))?
        .commit_from_file(&model_path)
        .map_err(|e| format!("failed to load {}: {e}", model_path.display()))?;
    let input_names: HashSet<String> = session
        .inputs()
        .iter()
        .map(|i| i.name().to_owned())
        .collect();

    Ok(LoadedModel {
        model_dir: model_dir.to_path_buf(),
        session,
        input_names,
        config: assets.config,
        tokenizer,
        voice_blobs: assets.voices,
        voice_cache: HashMap::new(),
        rng: XorShift64::from_clock(),
    })
}

fn build_inputs<'a>(
    input_names: &HashSet<String>,
    entries: Vec<(&'a str, ort::value::DynValue)>,
) -> Vec<(
    std::borrow::Cow<'a, str>,
    ort::session::SessionInputValue<'a>,
)> {
    entries
        .into_iter()
        .filter(|(name, _)| input_names.contains(*name))
        .map(|(name, val)| {
            (
                std::borrow::Cow::Borrowed(name),
                ort::session::SessionInputValue::Owned(val),
            )
        })
        .collect()
}

fn extract_f32(outputs: &ort::session::SessionOutputs<'_>, name: &str) -> Result<Vec<f32>, String> {
    let val = outputs
        .get(name)
        .ok_or_else(|| format!("missing ONNX output '{name}'"))?;
    let (_, slice) = val
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("extract '{name}' f32 failed: {e}"))?;
    Ok(slice.to_vec())
}

fn extract_i64(outputs: &ort::session::SessionOutputs<'_>, name: &str) -> Result<i64, String> {
    let val = outputs
        .get(name)
        .ok_or_else(|| format!("missing ONNX output '{name}'"))?;
    let (_, slice) = val
        .try_extract_tensor::<i64>()
        .map_err(|e| format!("extract '{name}' i64 failed: {e}"))?;
    slice
        .first()
        .copied()
        .ok_or_else(|| format!("empty ONNX output '{name}'"))
}

impl LoadedModel {
    fn prefilled_voice(&mut self, voice: &str) -> Result<(KvCache, usize), String> {
        let resolved_voice = if self.voice_blobs.contains_key(voice) {
            voice
        } else if self.voice_blobs.contains_key("alba") {
            "alba"
        } else {
            self.voice_blobs
                .keys()
                .next()
                .map(String::as_str)
                .ok_or_else(|| "assets.json contains no voices".to_owned())?
        };
        let cfg = &self.config;
        let (values, length) = if let Some(cached) = self.voice_cache.get(resolved_voice) {
            cached.clone()
        } else {
            let blob = self
                .voice_blobs
                .get(resolved_voice)
                .ok_or_else(|| format!("unknown voice '{resolved_voice}'"))?;
            let shape = cfg
                .voices
                .get(resolved_voice)
                .copied()
                .ok_or_else(|| format!("missing shape for voice '{resolved_voice}'"))?;
            let cond = decode_f16_base64(blob)?;
            let seq = shape[0];
            let expected = seq * shape[1];
            if cond.len() != expected {
                return Err(format!(
                    "voice '{resolved_voice}' blob len {} != expected {expected}",
                    cond.len()
                ));
            }
            let flow_kv = KvCache::new(cfg.flow_layers, cfg.flow_heads, cfg.flow_head_dim, seq + 1);
            let mimi_kv = KvCache::new(
                cfg.mimi_layers,
                cfg.mimi_heads,
                cfg.mimi_head_dim,
                cfg.mimi_kv_len,
            );
            let inputs = build_inputs(
                &self.input_names,
                vec![
                    (
                        "tokens",
                        Tensor::from_array(([1usize, seq], vec![0i64; seq]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "latent",
                        Tensor::from_array((
                            [1usize, seq, cfg.latent_dim],
                            vec![0.0f32; seq * cfg.latent_dim],
                        ))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                    ),
                    (
                        "is_bos",
                        Tensor::from_array(([1usize, seq, 1], vec![0.0f32; seq]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "cond",
                        Tensor::from_array(([1usize, seq, cfg.model_dim], cond))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "gates",
                        Tensor::from_array(([3usize], GATE_COND.to_vec()))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "noise",
                        Tensor::from_array((
                            [1usize, cfg.latent_dim],
                            vec![0.0f32; cfg.latent_dim],
                        ))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                    ),
                    ("flow_kv", flow_kv.window_tensor(None)?.into_dyn()),
                    (
                        "flow_offset",
                        Tensor::from_array(([0usize; 0], vec![0i64]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "mimi_kv",
                        mimi_kv.window_tensor(Some(cfg.mimi_kv_len))?.into_dyn(),
                    ),
                    (
                        "mimi_offset",
                        Tensor::from_array(([0usize; 0], vec![0i64]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "mimi_conv",
                        Tensor::from_array((
                            [cfg.conv_state_size],
                            vec![0.0f32; cfg.conv_state_size],
                        ))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                    ),
                    (
                        "decode_steps",
                        Tensor::from_array(([0usize; 0], vec![1.0f32]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "lora",
                        Tensor::from_array(([0usize; 0], vec![0.0f32]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                ],
            );
            let outputs = self
                .session
                .run(inputs)
                .map_err(|e| format!("voice prefill failed: {e}"))?;
            let kv_new = extract_f32(&outputs, "flow_kv_new")?;
            self.voice_cache
                .insert(resolved_voice.to_owned(), (kv_new.clone(), seq));
            (kv_new, seq)
        };

        let mut cache = KvCache::new(
            self.config.flow_layers,
            self.config.flow_heads,
            self.config.flow_head_dim,
            length + 256,
        );
        cache.append(&values);
        Ok((cache, length))
    }

    pub(crate) fn synthesize(
        &mut self,
        text: &str,
        voice: &str,
        active_seq: &AtomicU64,
        seq_id: u64,
    ) -> Result<(Vec<f32>, u32), String> {
        let mut prompt = text.trim().to_owned();
        if prompt.is_empty() {
            return Ok((Vec::new(), self.config.sample_rate));
        }
        if !matches!(
            prompt.chars().last(),
            Some('.' | '!' | '?' | '。' | '！' | '？')
        ) {
            prompt.push('.');
        }
        let tokens = self.tokenizer.encode(&prompt);
        if tokens.is_empty() {
            return Ok((Vec::new(), self.config.sample_rate));
        }
        let tok_len = tokens.len();
        let seconds = tok_len as f32 / self.config.tokens_per_second_estimate
            + self.config.gen_seconds_padding;
        let max_frames = (seconds * self.config.frame_rate).ceil().max(1.0) as usize;
        let frames_after_eos = self.config.frames_after_eos.unwrap_or(2);
        let sample_rate = self.config.sample_rate;
        let std = self.config.temperature.max(0.0).sqrt();
        let decode_steps = self.config.sampler_decode_steps.max(1.0);

        let (mut flow_kv, _voice_len) = self.prefilled_voice(voice)?;
        let cfg = &self.config;
        let mut mimi_kv = KvCache::new(
            cfg.mimi_layers,
            cfg.mimi_heads,
            cfg.mimi_head_dim,
            cfg.mimi_kv_len + max_frames * cfg.mimi_steps_per_latent,
        );
        let mut mimi_conv = vec![0.0f32; cfg.conv_state_size];
        let mut mimi_offset = 0i64;

        // Text prompt prefill.
        let text_inputs = build_inputs(
            &self.input_names,
            vec![
                (
                    "tokens",
                    Tensor::from_array(([1usize, tok_len], tokens))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "latent",
                    Tensor::from_array((
                        [1usize, tok_len, cfg.latent_dim],
                        vec![0.0f32; tok_len * cfg.latent_dim],
                    ))
                    .map_err(|e| e.to_string())?
                    .into_dyn(),
                ),
                (
                    "is_bos",
                    Tensor::from_array(([1usize, tok_len, 1], vec![0.0f32; tok_len]))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "cond",
                    Tensor::from_array((
                        [1usize, tok_len, cfg.model_dim],
                        vec![0.0f32; tok_len * cfg.model_dim],
                    ))
                    .map_err(|e| e.to_string())?
                    .into_dyn(),
                ),
                (
                    "gates",
                    Tensor::from_array(([3usize], GATE_TEXT.to_vec()))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "noise",
                    Tensor::from_array(([1usize, cfg.latent_dim], vec![0.0f32; cfg.latent_dim]))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                ("flow_kv", flow_kv.window_tensor(None)?.into_dyn()),
                (
                    "flow_offset",
                    Tensor::from_array(([0usize; 0], vec![flow_kv.len as i64]))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "mimi_kv",
                    mimi_kv.window_tensor(Some(cfg.mimi_kv_len))?.into_dyn(),
                ),
                (
                    "mimi_offset",
                    Tensor::from_array(([0usize; 0], vec![mimi_offset]))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "mimi_conv",
                    Tensor::from_array(([cfg.conv_state_size], mimi_conv.clone()))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "decode_steps",
                    Tensor::from_array(([0usize; 0], vec![decode_steps]))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
                (
                    "lora",
                    Tensor::from_array(([0usize; 0], vec![0.0f32]))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                ),
            ],
        );
        let text_out = self
            .session
            .run(text_inputs)
            .map_err(|e| format!("text prefill failed: {e}"))?;
        flow_kv.append(&extract_f32(&text_out, "flow_kv_new")?);
        drop(text_out);

        // Autoregressive frame generation.
        let mut latent = vec![0.0f32; cfg.latent_dim];
        let mut noise = vec![0.0f32; cfg.latent_dim];
        let mut is_bos = 1.0f32;
        let mut eos_frame: Option<usize> = None;
        let mut pcm = Vec::with_capacity(max_frames * 1920);

        for frame in 0..max_frames {
            if active_seq.load(Ordering::Acquire) != seq_id {
                return Ok((Vec::new(), sample_rate));
            }
            self.rng.fill_normal(&mut noise, std);
            let step_inputs = build_inputs(
                &self.input_names,
                vec![
                    (
                        "tokens",
                        Tensor::from_array(([1usize, 1], vec![0i64]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "latent",
                        Tensor::from_array(([1usize, 1, cfg.latent_dim], latent.clone()))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "is_bos",
                        Tensor::from_array(([1usize, 1, 1], vec![is_bos]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "cond",
                        Tensor::from_array((
                            [1usize, 1, cfg.model_dim],
                            vec![0.0f32; cfg.model_dim],
                        ))
                        .map_err(|e| e.to_string())?
                        .into_dyn(),
                    ),
                    (
                        "gates",
                        Tensor::from_array(([3usize], GATE_LATENT.to_vec()))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "noise",
                        Tensor::from_array(([1usize, cfg.latent_dim], noise.clone()))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    ("flow_kv", flow_kv.window_tensor(None)?.into_dyn()),
                    (
                        "flow_offset",
                        Tensor::from_array(([0usize; 0], vec![flow_kv.len as i64]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "mimi_kv",
                        mimi_kv.window_tensor(Some(cfg.mimi_kv_len))?.into_dyn(),
                    ),
                    (
                        "mimi_offset",
                        Tensor::from_array(([0usize; 0], vec![mimi_offset]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "mimi_conv",
                        Tensor::from_array(([cfg.conv_state_size], mimi_conv.clone()))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "decode_steps",
                        Tensor::from_array(([0usize; 0], vec![decode_steps]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                    (
                        "lora",
                        Tensor::from_array(([0usize; 0], vec![0.0f32]))
                            .map_err(|e| e.to_string())?
                            .into_dyn(),
                    ),
                ],
            );
            let out = self
                .session
                .run(step_inputs)
                .map_err(|e| format!("TTS frame {frame} failed: {e}"))?;
            flow_kv.append(&extract_f32(&out, "flow_kv_new")?);
            mimi_kv.append(&extract_f32(&out, "mimi_kv_new")?);
            mimi_conv = extract_f32(&out, "mimi_conv_out")?;
            mimi_offset = extract_i64(&out, "mimi_offset_out")?;
            latent = extract_f32(&out, "next_latent")?;
            is_bos = 0.0;

            let eos_logit = extract_f32(&out, "eos_logit")?
                .first()
                .copied()
                .unwrap_or(f32::NEG_INFINITY);
            if eos_frame.is_none() && eos_logit > cfg.eos_threshold {
                eos_frame = Some(frame);
            }
            if eos_frame.is_some_and(|ef| frame >= ef + frames_after_eos) {
                break;
            }
            pcm.extend_from_slice(&extract_f32(&out, "audio")?);
        }

        Ok((pcm, sample_rate))
    }
}

type PrefetchedAudio = (String, String, PathBuf, Vec<f32>, u32);
const PREFETCH_QUEUE_CAP: usize = 3;

fn apply_edge_fade(samples: &mut [f32], sample_rate: u32) {
    // 5ms linear fade-in/out removes click/pop transients between sentences.
    let fade = ((sample_rate as usize) / 200).min(samples.len() / 2);
    for i in 0..fade {
        let gain = i as f32 / fade.max(1) as f32;
        samples[i] *= gain;
        let tail = samples.len() - 1 - i;
        samples[tail] *= gain;
    }
}

fn push_prefetch(
    queue: &mut std::collections::VecDeque<PrefetchedAudio>,
    item: PrefetchedAudio,
    cap: usize,
) {
    if queue
        .iter()
        .any(|(t, v, d, _, _)| *t == item.0 && *v == item.1 && *d == item.2)
    {
        return;
    }
    let limit = cap.clamp(1, 5);
    while queue.len() >= limit {
        queue.pop_front();
    }
    queue.push_back(item);
}

fn worker_loop(
    cmd_rx: Receiver<TtsCommand>,
    events_tx: AsyncSender<WorkerEvent>,
    active_seq: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    pause_ms: Arc<AtomicU64>,
    prefetch_cap: Arc<AtomicUsize>,
) {
    let mut loaded: Option<LoadedModel> = None;
    let mut prefetched: std::collections::VecDeque<PrefetchedAudio> =
        std::collections::VecDeque::with_capacity(PREFETCH_QUEUE_CAP);
    let mut pending_cmd: Option<TtsCommand> = None;
    // Reuse one audio stream across sentences: reopening PipeWire/PulseAudio/ALSA
    // causes ~100ms gaps and clicks.
    let mut audio_stream: Option<rodio::OutputStream> = None;

    loop {
        let cmd = match pending_cmd.take() {
            Some(c) => c,
            None => match cmd_rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
        };
        match cmd {
            TtsCommand::Stop => {
                prefetched.clear();
                audio_stream = None;
            }
            TtsCommand::Prefetch {
                text,
                voice,
                model_dir,
            } => {
                if active_seq.load(Ordering::Acquire) == 0 {
                    continue;
                }
                if prefetched
                    .iter()
                    .any(|(t, v, d, _, _)| *t == text && *v == voice && *d == model_dir)
                {
                    continue;
                }
                if loaded.as_ref().is_none_or(|m| m.model_dir != model_dir) {
                    if let Ok(model) = load_model(&model_dir) {
                        loaded = Some(model);
                    } else {
                        continue;
                    }
                }
                let seq = active_seq.load(Ordering::Acquire);
                if seq == 0 {
                    continue;
                }
                if let Some(model) = loaded.as_mut()
                    && let Ok((pcm, sr)) = model.synthesize(&text, &voice, &active_seq, seq)
                {
                    push_prefetch(
                        &mut prefetched,
                        (text, voice, model_dir, pcm, sr),
                        prefetch_cap.load(Ordering::Acquire),
                    );
                }
            }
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
                let Some(model) = loaded.as_mut() else {
                    continue;
                };

                let cached = prefetched
                    .iter()
                    .position(|(pt, pv, pd, _, _)| *pt == text && *pv == voice && *pd == model_dir)
                    .and_then(|pos| prefetched.remove(pos))
                    .map(|(_, _, _, pcm, sr)| (pcm, sr));
                let (raw_pcm, sample_rate) = if let Some(hit) = cached {
                    tracing::debug!(seq, %voice, speed, "TTS using prefetched audio");
                    hit
                } else {
                    tracing::debug!(seq, %voice, speed, chars = text.len(), "TTS synthesizing");
                    match model.synthesize(&text, &voice, &active_seq, seq) {
                        Ok(res) => res,
                        Err(message) => {
                            tracing::warn!(%message, "TTS synthesis failed");
                            send_event(
                                &events_tx,
                                WorkerEvent::Tts(TtsEvent::Error { seq, message }),
                            );
                            continue;
                        }
                    }
                };
                if active_seq.load(Ordering::Acquire) != seq {
                    continue;
                }
                let mut samples = wsola::time_stretch_mono(&raw_pcm, sample_rate, speed);
                apply_edge_fade(&mut samples, sample_rate);
                if audio_stream.is_none() {
                    match rodio::OutputStreamBuilder::open_default_stream() {
                        Ok(s) => audio_stream = Some(s),
                        Err(e) => {
                            send_event(
                                &events_tx,
                                WorkerEvent::Tts(TtsEvent::Error {
                                    seq,
                                    message: format!("audio output unavailable: {e}"),
                                }),
                            );
                            continue;
                        }
                    }
                }
                let Some(stream) = audio_stream.as_ref() else {
                    continue;
                };
                if let Err(message) = play_pcm_blocking(
                    stream,
                    &samples,
                    sample_rate,
                    seq,
                    PlaybackControls {
                        active_seq: &active_seq,
                        paused: &paused,
                        volume_bits: &volume_bits,
                        pause_ms: &pause_ms,
                        prefetch_cap: &prefetch_cap,
                        cmd_rx: &cmd_rx,
                    },
                    PlaybackQueue {
                        model,
                        prefetched: &mut prefetched,
                        pending_cmd: &mut pending_cmd,
                    },
                ) {
                    tracing::warn!(%message, "TTS audio playback failed");
                    audio_stream = None;
                    send_event(
                        &events_tx,
                        WorkerEvent::Tts(TtsEvent::Error { seq, message }),
                    );
                    continue;
                }
                if active_seq.load(Ordering::Acquire) == seq && pending_cmd.is_none() {
                    send_event(
                        &events_tx,
                        WorkerEvent::Tts(TtsEvent::SentenceFinished { seq }),
                    );
                }
            }
        }
    }
}

/// State the control thread flips while a sentence plays.
struct PlaybackControls<'a> {
    active_seq: &'a AtomicU64,
    paused: &'a AtomicBool,
    volume_bits: &'a AtomicU32,
    pause_ms: &'a AtomicU64,
    prefetch_cap: &'a AtomicUsize,
    cmd_rx: &'a Receiver<TtsCommand>,
}

/// Synthesis state that playback advances while the sink drains.
struct PlaybackQueue<'a> {
    model: &'a mut LoadedModel,
    prefetched: &'a mut std::collections::VecDeque<PrefetchedAudio>,
    pending_cmd: &'a mut Option<TtsCommand>,
}

fn play_pcm_blocking(
    stream: &rodio::OutputStream,
    samples: &[f32],
    sample_rate: u32,
    seq: u64,
    controls: PlaybackControls<'_>,
    queue: PlaybackQueue<'_>,
) -> Result<(), String> {
    let PlaybackControls {
        active_seq,
        paused,
        volume_bits,
        pause_ms,
        prefetch_cap,
        cmd_rx,
    } = controls;
    let PlaybackQueue {
        model,
        prefetched,
        pending_cmd,
    } = queue;
    if samples.is_empty() {
        return Ok(());
    }
    let sink = rodio::Sink::connect_new(stream.mixer());
    sink.set_volume(f32::from_bits(volume_bits.load(Ordering::Acquire)));
    let source = rodio::buffer::SamplesBuffer::new(1, sample_rate, samples.to_vec());
    sink.append(source);
    sink.play();

    while !sink.empty() {
        if active_seq.load(Ordering::Acquire) != seq {
            sink.stop();
            return Ok(());
        }
        sink.set_volume(f32::from_bits(volume_bits.load(Ordering::Acquire)));
        if paused.load(Ordering::Acquire) {
            sink.pause();
        } else {
            sink.play();
        }
        while let Ok(next_cmd) = cmd_rx.try_recv() {
            match next_cmd {
                TtsCommand::Prefetch {
                    text,
                    voice,
                    model_dir,
                } => {
                    if model.model_dir == model_dir
                        && active_seq.load(Ordering::Acquire) == seq
                        && !prefetched
                            .iter()
                            .any(|(t, v, d, _, _)| *t == text && *v == voice && *d == model_dir)
                        && let Ok((pcm, sr)) = model.synthesize(&text, &voice, active_seq, seq)
                    {
                        push_prefetch(
                            prefetched,
                            (text, voice, model_dir, pcm, sr),
                            prefetch_cap.load(Ordering::Acquire),
                        );
                    }
                }
                other => {
                    sink.stop();
                    *pending_cmd = Some(other);
                    return Ok(());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let sentence_pause_ms = pause_ms.load(Ordering::Acquire).min(2000);
    let mut waited_ms = 0u64;
    while waited_ms < sentence_pause_ms {
        if active_seq.load(Ordering::Acquire) != seq {
            return Ok(());
        }
        while let Ok(next_cmd) = cmd_rx.try_recv() {
            match next_cmd {
                TtsCommand::Prefetch {
                    text,
                    voice,
                    model_dir,
                } => {
                    if model.model_dir == model_dir
                        && active_seq.load(Ordering::Acquire) == seq
                        && !prefetched
                            .iter()
                            .any(|(t, v, d, _, _)| *t == text && *v == voice && *d == model_dir)
                        && let Ok((pcm, sr)) = model.synthesize(&text, &voice, active_seq, seq)
                    {
                        push_prefetch(
                            prefetched,
                            (text, voice, model_dir, pcm, sr),
                            prefetch_cap.load(Ordering::Acquire),
                        );
                    }
                }
                other => {
                    *pending_cmd = Some(other);
                    return Ok(());
                }
            }
        }
        if !paused.load(Ordering::Acquire) {
            waited_ms += 25;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires downloaded Pocket TTS INT8 model in ~/.local/share/leaf/tts"]
    fn smoke_synthesize_real_audio() {
        let dir = PathBuf::from(std::env::var("HOME").unwrap()).join(".local/share/leaf/tts");
        let mut model = load_model(&dir).expect("load_model failed");
        let active = AtomicU64::new(1);
        let (pcm, sr) = model
            .synthesize("Hello world.", "alba", &active, 1)
            .expect("synthesize failed");
        let peak = pcm.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert_eq!(sr, 24_000);
        assert!(pcm.len() > 2400, "pcm too short: {}", pcm.len());
        assert!(pcm.iter().all(|s| s.is_finite()), "non-finite sample");
        assert!(peak > 0.01, "audio is silent (peak={peak})");
    }
}
