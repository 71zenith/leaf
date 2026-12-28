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

const MAX_KV_CACHE_ELEMENTS: usize = 64 * 1024 * 1024;

impl KvCache {
    fn new(layers: usize, heads: usize, head_dim: usize, cap: usize) -> Result<Self, String> {
        let entry_size = layers
            .checked_mul(2)
            .and_then(|v| v.checked_mul(heads))
            .and_then(|v| v.checked_mul(head_dim))
            .ok_or_else(|| "KvCache entry size overflow".to_owned())?;
        let total = cap
            .checked_mul(entry_size)
            .ok_or_else(|| "KvCache total size overflow".to_owned())?;
        if total > MAX_KV_CACHE_ELEMENTS {
            return Err(format!(
                "KvCache size {total} exceeds cap {MAX_KV_CACHE_ELEMENTS}"
            ));
        }
        Ok(Self {
            buf: vec![0.0; total],
            entry_size,
            len: 0,
            shape: [layers, 2, 1, heads, head_dim],
        })
    }

    fn append(&mut self, values: &[f32]) {
        if self.entry_size == 0 || values.is_empty() {
            return;
        }
        let extra = values.len() / self.entry_size;
        let Some(new_len) = self.len.checked_add(extra) else {
            return;
        };
        let Some(needed) = new_len.checked_mul(self.entry_size) else {
            return;
        };
        if needed > self.buf.len() {
            let new_cap = needed.max(self.buf.len().saturating_mul(2));
            self.buf.resize(new_cap, 0.0);
        }
        let start = self.len * self.entry_size;
        let copy_len = extra * self.entry_size;
        self.buf[start..start + copy_len].copy_from_slice(&values[..copy_len]);
        self.len = new_len;
    }

    fn window_tensor(&self, fixed_size: Option<usize>) -> Result<Tensor<f32>, String> {
        let [layers, kv, batch, heads, head_dim] = self.shape;
        match fixed_size {
            None => {
                let end = self
                    .len
                    .checked_mul(self.entry_size)
                    .ok_or_else(|| "flow_kv tensor size overflow".to_owned())?;
                if end > self.buf.len() {
                    return Err("flow_kv tensor length exceeds buffer".to_owned());
                }
                Tensor::from_array((
                    [self.len, layers, kv, batch, heads, head_dim],
                    self.buf[..end].to_vec(),
                ))
                .map_err(|e| format!("flow_kv tensor failed: {e}"))
            }
            Some(size) => {
                let total = size
                    .checked_mul(self.entry_size)
                    .ok_or_else(|| "mimi_kv tensor size overflow".to_owned())?;
                let mut out = vec![0.0f32; total];
                if self.len >= size {
                    let start = (self.len - size)
                        .checked_mul(self.entry_size)
                        .ok_or_else(|| "mimi_kv window offset overflow".to_owned())?;
                    let src_end = start
                        .checked_add(total)
                        .ok_or_else(|| "mimi_kv window end overflow".to_owned())?;
                    if src_end > self.buf.len() {
                        return Err("mimi_kv window exceeds buffer".to_owned());
                    }
                    out.copy_from_slice(&self.buf[start..src_end]);
                } else if self.len > 0 {
                    let dst_start = (size - self.len)
                        .checked_mul(self.entry_size)
                        .ok_or_else(|| "mimi_kv dst offset overflow".to_owned())?;
                    let src_end = self
                        .len
                        .checked_mul(self.entry_size)
                        .ok_or_else(|| "mimi_kv src end overflow".to_owned())?;
                    if src_end > self.buf.len() || dst_start > out.len() {
                        return Err("mimi_kv partial window out of bounds".to_owned());
                    }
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

fn ensure_model_files(model_dir: &Path) -> crate::Result<(PathBuf, PathBuf)> {
    let model_path = model_dir.join("model.onnx");
    let assets_path = model_dir.join("assets.json");
    if !model_path.is_file() || !assets_path.is_file() {
        return Err(crate::LeafError::Tts(format!(
            "Pocket TTS INT8 model missing — expected model.onnx and assets.json in {}",
            model_dir.display()
        )));
    }
    Ok((model_path, assets_path))
}

pub(crate) fn load_model(model_dir: &Path) -> crate::Result<LoadedModel> {
    let (model_path, assets_path) = ensure_model_files(model_dir)?;
    let assets_str = std::fs::read_to_string(&assets_path).map_err(|e| {
        crate::LeafError::Tts(format!("failed to read {}: {e}", assets_path.display()))
    })?;
    let assets: AssetsFile = serde_json::from_str(&assets_str).map_err(|e| {
        crate::LeafError::Tts(format!("failed to parse {}: {e}", assets_path.display()))
    })?;
    let tokenizer = SentencePieceTokenizer::from_base64(&assets.tokenizer)?;

    let env = super::shared_ort_env()?;
    let session = ort::session::Session::builder(env)
        .map_err(|e| crate::LeafError::Tts(format!("ORT session builder failed: {e}")))?
        .with_intra_threads(2)
        .map_err(|e| crate::LeafError::Tts(format!("ORT thread config failed: {e}")))?
        .commit_from_file(&model_path)
        .map_err(|e| {
            crate::LeafError::Tts(format!("failed to load {}: {e}", model_path.display()))
        })?;
    let input_names: HashSet<String> = session
        .inputs()
        .iter()
        .map(|i| i.name().to_owned())
        .collect();

    tracing::info!(model_dir = %model_dir.display(), inputs = input_names.len(), voices = assets.voices.len(), sample_rate = assets.config.sample_rate, "Pocket TTS model loaded");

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

macro_rules! dyn_tensor {
    ($shape:expr, $data:expr) => {
        Tensor::from_array(($shape, $data))
            .map(Tensor::into_dyn)
            .map_err(|e| e.to_string())
    };
}

struct StepInputs<'a> {
    tokens: Vec<i64>,
    latent: Vec<f32>,
    is_bos: Vec<f32>,
    cond: Vec<f32>,
    gates: &'a [f32; 3],
    noise: Vec<f32>,
    seq_len: usize,
    flow_kv: &'a KvCache,
    flow_offset: i64,
    mimi_kv: &'a KvCache,
    mimi_offset: i64,
    mimi_conv: Vec<f32>,
    decode_steps: f32,
}

fn step_inputs(
    input_names: &HashSet<String>,
    cfg: &ModelConfig,
    s: StepInputs<'_>,
) -> Result<
    Vec<(
        std::borrow::Cow<'static, str>,
        ort::session::SessionInputValue<'static>,
    )>,
    String,
> {
    Ok(build_inputs(
        input_names,
        vec![
            ("tokens", dyn_tensor!([1usize, s.seq_len], s.tokens)?),
            (
                "latent",
                dyn_tensor!([1usize, s.seq_len, cfg.latent_dim], s.latent)?,
            ),
            ("is_bos", dyn_tensor!([1usize, s.seq_len, 1], s.is_bos)?),
            (
                "cond",
                dyn_tensor!([1usize, s.seq_len, cfg.model_dim], s.cond)?,
            ),
            ("gates", dyn_tensor!([3usize], s.gates.to_vec())?),
            ("noise", dyn_tensor!([1usize, cfg.latent_dim], s.noise)?),
            ("flow_kv", s.flow_kv.window_tensor(None)?.into_dyn()),
            (
                "flow_offset",
                dyn_tensor!([0usize; 0], vec![s.flow_offset])?,
            ),
            (
                "mimi_kv",
                s.mimi_kv.window_tensor(Some(cfg.mimi_kv_len))?.into_dyn(),
            ),
            (
                "mimi_offset",
                dyn_tensor!([0usize; 0], vec![s.mimi_offset])?,
            ),
            (
                "mimi_conv",
                dyn_tensor!([cfg.conv_state_size], s.mimi_conv)?,
            ),
            (
                "decode_steps",
                dyn_tensor!([0usize; 0], vec![s.decode_steps])?,
            ),
            ("lora", dyn_tensor!([0usize; 0], vec![0.0f32])?),
        ],
    ))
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
            let cond = decode_f16_base64(blob).map_err(|e| e.to_string())?;
            let seq = shape[0];
            let expected = seq * shape[1];
            if cond.len() != expected {
                return Err(format!(
                    "voice '{resolved_voice}' blob len {} != expected {expected}",
                    cond.len()
                ));
            }
            let flow_kv = KvCache::new(
                cfg.flow_layers,
                cfg.flow_heads,
                cfg.flow_head_dim,
                seq.checked_add(1)
                    .ok_or_else(|| "flow_kv capacity overflow".to_owned())?,
            )?;
            let mimi_kv = KvCache::new(
                cfg.mimi_layers,
                cfg.mimi_heads,
                cfg.mimi_head_dim,
                cfg.mimi_kv_len,
            )?;
            let latent_elems = seq
                .checked_mul(cfg.latent_dim)
                .ok_or_else(|| "TTS voice latent overflow".to_owned())?;
            let inputs = step_inputs(
                &self.input_names,
                cfg,
                StepInputs {
                    tokens: vec![0i64; seq],
                    latent: vec![0.0f32; latent_elems],
                    is_bos: vec![0.0f32; seq],
                    cond,
                    gates: &GATE_COND,
                    noise: vec![0.0f32; cfg.latent_dim],
                    seq_len: seq,
                    flow_kv: &flow_kv,
                    flow_offset: 0,
                    mimi_kv: &mimi_kv,
                    mimi_offset: 0,
                    mimi_conv: vec![0.0f32; cfg.conv_state_size],
                    decode_steps: 1.0,
                },
            )?;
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
            length
                .checked_add(256)
                .ok_or_else(|| "flow_kv capacity overflow".to_owned())?,
        )?;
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
        let mimi_cap = max_frames
            .checked_mul(cfg.mimi_steps_per_latent)
            .and_then(|v| v.checked_add(cfg.mimi_kv_len))
            .ok_or_else(|| "mimi_kv capacity overflow".to_owned())?;
        let mut mimi_kv =
            KvCache::new(cfg.mimi_layers, cfg.mimi_heads, cfg.mimi_head_dim, mimi_cap)?;
        let mut mimi_conv = vec![0.0f32; cfg.conv_state_size];
        let mut mimi_offset = 0i64;

        let latent_elems = tok_len
            .checked_mul(cfg.latent_dim)
            .ok_or_else(|| "TTS latent buffer overflow".to_owned())?;
        let cond_elems = tok_len
            .checked_mul(cfg.model_dim)
            .ok_or_else(|| "TTS cond buffer overflow".to_owned())?;
        let text_inputs = step_inputs(
            &self.input_names,
            cfg,
            StepInputs {
                tokens,
                latent: vec![0.0f32; latent_elems],
                is_bos: vec![0.0f32; tok_len],
                cond: vec![0.0f32; cond_elems],
                gates: &GATE_TEXT,
                noise: vec![0.0f32; cfg.latent_dim],
                seq_len: tok_len,
                flow_kv: &flow_kv,
                flow_offset: flow_kv.len as i64,
                mimi_kv: &mimi_kv,
                mimi_offset,
                mimi_conv: mimi_conv.clone(),
                decode_steps,
            },
        )?;
        let text_out = self
            .session
            .run(text_inputs)
            .map_err(|e| format!("text prefill failed: {e}"))?;
        flow_kv.append(&extract_f32(&text_out, "flow_kv_new")?);
        drop(text_out);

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
            let step_inputs = step_inputs(
                &self.input_names,
                cfg,
                StepInputs {
                    tokens: vec![0i64],
                    latent: latent.clone(),
                    is_bos: vec![is_bos],
                    cond: vec![0.0f32; cfg.model_dim],
                    gates: &GATE_LATENT,
                    noise: noise.clone(),
                    seq_len: 1,
                    flow_kv: &flow_kv,
                    flow_offset: flow_kv.len as i64,
                    mimi_kv: &mimi_kv,
                    mimi_offset,
                    mimi_conv: mimi_conv.clone(),
                    decode_steps,
                },
            )?;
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

        tracing::debug!(seq = seq_id, samples = pcm.len(), sample_rate, eos_frame = ?eos_frame, "TTS synthesis finished");
        Ok((pcm, sample_rate))
    }
}
