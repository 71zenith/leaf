use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ort::value::Tensor;
use serde::Deserialize;

use super::tokenizer::{SentencePieceTokenizer, decode_f16_base64};

const GATE_TEXT: [f32; 3] = [1.0, 0.0, 0.0];
const GATE_LATENT: [f32; 3] = [0.0, 1.0, 0.0];
const GATE_COND: [f32; 3] = [0.0, 0.0, 1.0];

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
    pub(crate) model_dir: PathBuf,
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

    let env = super::shared_ort_env()?;
    let session = ort::session::Session::builder(env)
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

    tracing::info!(
        model_dir = %model_dir.display(),
        inputs = input_names.len(),
        voices = assets.voices.len(),
        sample_rate = assets.config.sample_rate,
        "Pocket TTS model loaded"
    );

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
        } else {
            let fallback = if self.voice_blobs.contains_key("alba") {
                "alba"
            } else {
                self.voice_blobs
                    .keys()
                    .next()
                    .map(String::as_str)
                    .ok_or_else(|| "assets.json contains no voices".to_owned())?
            };
            tracing::warn!(
                requested = voice,
                fallback,
                "requested TTS voice unavailable; falling back"
            );
            fallback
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
            tracing::debug!(voice = resolved_voice, seq, "prefilled TTS voice KV cache");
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
        let tps = self.config.tokens_per_second_estimate.max(0.5);
        let fps = self.config.frame_rate.max(1.0);
        let seconds = tok_len as f32 / tps + self.config.gen_seconds_padding.max(0.0);
        let max_frames = (seconds * fps).ceil().clamp(1.0, 2048.0) as usize;
        let frames_after_eos = self.config.frames_after_eos.unwrap_or(2);
        let sample_rate = self.config.sample_rate;
        let std = self.config.temperature.max(0.0).sqrt();
        let decode_steps = self.config.sampler_decode_steps.max(1.0);

        tracing::debug!(
            seq = seq_id,
            voice,
            tokens = tok_len,
            max_frames,
            "TTS synthesis started"
        );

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
                tracing::debug!(seq = seq_id, frame, "TTS synthesis preempted");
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
            pcm.extend_from_slice(&extract_f32(&out, "audio")?);
            if eos_frame.is_some_and(|ef| frame >= ef + frames_after_eos) {
                break;
            }
        }

        tracing::debug!(
            seq = seq_id,
            samples = pcm.len(),
            sample_rate,
            eos_frame = ?eos_frame,
            "TTS synthesis finished"
        );
        Ok((pcm, sample_rate))
    }
}
