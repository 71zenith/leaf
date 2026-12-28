use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender as StdSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::Sender as AsyncSender;

use super::{TtsBackend, TtsEvent, wsola};
use crate::render::WorkerEvent;
use crate::render::pool::send_event;

pub(crate) use super::pocket_model::{LoadedModel, load_model};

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
    active_sink: Arc<Mutex<Option<Arc<rodio::Sink>>>>,
}

impl PocketOnnxBackend {
    pub fn new(events_tx: AsyncSender<WorkerEvent>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let active_seq = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let pause_ms = Arc::new(AtomicU64::new(140));
        let prefetch_cap = Arc::new(AtomicUsize::new(3));
        let active_sink = Arc::new(Mutex::new(None));
        let worker_seq = Arc::clone(&active_seq);
        let worker_paused = Arc::clone(&paused);
        let worker_volume = Arc::clone(&volume_bits);
        let worker_pause_ms = Arc::clone(&pause_ms);
        let worker_prefetch_cap = Arc::clone(&prefetch_cap);
        let worker_sink = Arc::clone(&active_sink);

        crate::render::pool::spawn_named("leaf-tts", move || {
            worker_loop(
                cmd_rx,
                events_tx,
                worker_seq,
                worker_paused,
                worker_volume,
                worker_pause_ms,
                worker_prefetch_cap,
                worker_sink,
            )
        });

        Self {
            cmd_tx,
            active_seq,
            paused,
            volume_bits,
            pause_ms,
            prefetch_cap,
            active_sink,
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
        if let Some(sink) = self
            .active_sink
            .lock()
            .expect("tts active_sink lock poisoned")
            .take()
        {
            sink.set_volume(0.0);
            sink.stop();
            sink.clear();
        }
        if self
            .cmd_tx
            .send(TtsCommand::Start {
                seq,
                text,
                voice,
                speed,
                model_dir,
            })
            .is_err()
        {
            tracing::warn!(seq, "TTS worker unavailable; start_sentence dropped");
        }
    }

    fn prefetch_sentence(&self, text: String, voice: String, model_dir: PathBuf) {
        if self
            .cmd_tx
            .send(TtsCommand::Prefetch {
                text,
                voice,
                model_dir,
            })
            .is_err()
        {
            tracing::warn!("TTS worker unavailable; prefetch_sentence dropped");
        }
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if let Some(sink) = self
            .active_sink
            .lock()
            .expect("tts active_sink lock poisoned")
            .as_ref()
        {
            if paused {
                sink.pause();
            } else {
                sink.play();
            }
        }
    }

    fn set_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            tracing::warn!(volume, "non-finite TTS volume; defaulting to 1.0");
            1.0
        };
        self.volume_bits.store(clamped.to_bits(), Ordering::Release);
        if let Some(sink) = self
            .active_sink
            .lock()
            .expect("tts active_sink lock poisoned")
            .as_ref()
        {
            sink.set_volume(clamped);
        }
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
        if let Some(sink) = self
            .active_sink
            .lock()
            .expect("tts active_sink lock poisoned")
            .take()
        {
            sink.set_volume(0.0);
            sink.stop();
            sink.clear();
        }
        if self.cmd_tx.send(TtsCommand::Stop).is_err() {
            tracing::warn!("TTS worker unavailable; stop dropped");
        }
    }
}

impl Drop for PocketOnnxBackend {
    fn drop(&mut self) {
        self.stop();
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
    active_sink: Arc<Mutex<Option<Arc<rodio::Sink>>>>,
) {
    let mut loaded: Option<LoadedModel> = None;
    let mut prefetched: VecDeque<PrefetchedAudio> = VecDeque::with_capacity(PREFETCH_QUEUE_CAP);
    let mut pending_prefetches: VecDeque<(String, String, PathBuf)> = VecDeque::new();
    let mut pending_cmd: Option<TtsCommand> = None;
    // Reuse one audio stream across sentences: reopening PipeWire/PulseAudio/ALSA
    // causes ~100ms gaps and clicks.
    let mut audio_stream: Option<rodio::OutputStream> = None;

    let send_err = |seq: u64, message: String| {
        send_event(
            &events_tx,
            WorkerEvent::Tts(TtsEvent::Error { seq, message }),
        )
    };
    loop {
        let cmd = match pending_cmd.take() {
            Some(c) => c,
            None => match cmd_rx.try_recv() {
                Ok(c) => c,
                Err(mpsc::TryRecvError::Empty) => match pending_prefetches.pop_front() {
                    Some((text, voice, model_dir)) => TtsCommand::Prefetch {
                        text,
                        voice,
                        model_dir,
                    },
                    None => match cmd_rx.recv() {
                        Ok(c) => c,
                        Err(_) => break,
                    },
                },
                Err(mpsc::TryRecvError::Disconnected) => break,
            },
        };
        match cmd {
            TtsCommand::Stop => {
                prefetched.clear();
                pending_prefetches.clear();
                if let Some(sink) = active_sink
                    .lock()
                    .expect("tts active_sink lock poisoned")
                    .take()
                {
                    sink.set_volume(0.0);
                    sink.stop();
                    sink.clear();
                }
            }
            TtsCommand::Prefetch {
                text,
                voice,
                model_dir,
            } => {
                // Capture sequence before draining so a concurrent Start/Stop preempts synthesis.
                let seq = active_seq.load(Ordering::Acquire);
                if seq == 0 {
                    continue;
                }
                // Drain queued commands so urgent Start/Stop preempts background prefetching.
                let mut preempted = false;
                while let Ok(urgent) = cmd_rx.try_recv() {
                    match urgent {
                        TtsCommand::Prefetch {
                            text: pt,
                            voice: pv,
                            model_dir: pd,
                        } => {
                            pending_prefetches.push_back((pt, pv, pd));
                        }
                        other => {
                            pending_prefetches.push_front((
                                text.clone(),
                                voice.clone(),
                                model_dir.clone(),
                            ));
                            pending_cmd = Some(other);
                            preempted = true;
                            break;
                        }
                    }
                }
                if preempted {
                    continue;
                }
                if prefetched
                    .iter()
                    .any(|(t, v, d, _, _)| *t == text && *v == voice && *d == model_dir)
                {
                    continue;
                }
                if loaded.as_ref().is_none_or(|m| m.model_dir != model_dir) {
                    match load_model(&model_dir) {
                        Ok(model) => loaded = Some(model),
                        Err(e) => {
                            tracing::warn!(%e, model_dir = %model_dir.display(), "TTS prefetch model load failed");
                            continue;
                        }
                    }
                }
                if active_seq.load(Ordering::Acquire) != seq {
                    continue;
                }
                if let Some(model) = loaded.as_mut() {
                    match model.synthesize(&text, &voice, &active_seq, seq) {
                        Ok((pcm, sr)) => {
                            if active_seq.load(Ordering::Acquire) == seq && !pcm.is_empty() {
                                push_prefetch(
                                    &mut prefetched,
                                    (text, voice, model_dir, pcm, sr),
                                    prefetch_cap.load(Ordering::Acquire),
                                );
                            }
                        }
                        Err(e) => {
                            tracing::debug!(%e, seq, "TTS prefetch synthesis failed");
                        }
                    }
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
                            send_err(seq, message.to_string());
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
                            send_err(seq, message);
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
                        Ok(s) => {
                            tracing::info!("opened default rodio audio output stream");
                            audio_stream = Some(s);
                        }
                        Err(e) => {
                            tracing::warn!(%e, "failed to open default rodio audio output stream");
                            send_err(seq, format!("audio output unavailable: {e}"));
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
                        active_sink: &active_sink,
                    },
                    PlaybackQueue {
                        model,
                        prefetched: &mut prefetched,
                        pending_prefetches: &mut pending_prefetches,
                        pending_cmd: &mut pending_cmd,
                    },
                ) {
                    tracing::warn!(%message, "TTS audio playback failed");
                    audio_stream = None;
                    send_err(seq, message);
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
    active_sink: &'a Mutex<Option<Arc<rodio::Sink>>>,
}

/// Synthesis state that playback advances while the sink drains.
struct PlaybackQueue<'a> {
    model: &'a mut LoadedModel,
    prefetched: &'a mut VecDeque<PrefetchedAudio>,
    pending_prefetches: &'a mut VecDeque<(String, String, PathBuf)>,
    pending_cmd: &'a mut Option<TtsCommand>,
}

struct ActiveSinkGuard<'a> {
    slot: &'a Mutex<Option<Arc<rodio::Sink>>>,
    sink: Arc<rodio::Sink>,
}

impl Drop for ActiveSinkGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.slot.lock().expect("tts active_sink lock poisoned");
        if guard.as_ref().is_some_and(|s| Arc::ptr_eq(s, &self.sink)) {
            *guard = None;
        }
    }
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
        active_sink,
    } = controls;
    let PlaybackQueue {
        model,
        prefetched,
        pending_prefetches,
        pending_cmd,
    } = queue;
    if samples.is_empty() {
        return Ok(());
    }
    let sink = Arc::new(rodio::Sink::connect_new(stream.mixer()));
    sink.set_volume(f32::from_bits(volume_bits.load(Ordering::Acquire)));
    {
        let mut guard = active_sink.lock().expect("tts active_sink lock poisoned");
        if active_seq.load(Ordering::Acquire) != seq {
            sink.stop();
            return Ok(());
        }
        *guard = Some(Arc::clone(&sink));
    }
    let _sink_guard = ActiveSinkGuard {
        slot: active_sink,
        sink: Arc::clone(&sink),
    };
    let source = rodio::buffer::SamplesBuffer::new(1, sample_rate, samples.to_vec());
    sink.append(source);
    if paused.load(Ordering::Acquire) {
        sink.pause();
    } else {
        sink.play();
    }

    // Separate urgent commands (Start/Stop) from Prefetch so we never block
    // pause/stop/volume behind a burst of consecutive ONNX syntheses.
    let poll_cmds = |pending_prefetches: &mut VecDeque<(String, String, PathBuf)>,
                     pending_cmd: &mut Option<TtsCommand>|
     -> bool {
        while let Ok(next_cmd) = cmd_rx.try_recv() {
            match next_cmd {
                TtsCommand::Prefetch {
                    text,
                    voice,
                    model_dir,
                } => {
                    pending_prefetches.push_back((text, voice, model_dir));
                }
                other => {
                    *pending_cmd = Some(other);
                    return true;
                }
            }
        }
        false
    };

    let run_one_prefetch =
        |model: &mut LoadedModel,
         prefetched: &mut VecDeque<PrefetchedAudio>,
         pending_prefetches: &mut VecDeque<(String, String, PathBuf)>| {
            if paused.load(Ordering::Acquire) || active_seq.load(Ordering::Acquire) != seq {
                return;
            }
            let Some((text, voice, model_dir)) = pending_prefetches.pop_front() else {
                return;
            };
            if model.model_dir != model_dir
                || prefetched
                    .iter()
                    .any(|(t, v, d, _, _)| *t == text && *v == voice && *d == model_dir)
            {
                return;
            }
            match model.synthesize(&text, &voice, active_seq, seq) {
                Ok((pcm, sr)) if active_seq.load(Ordering::Acquire) == seq && !pcm.is_empty() => {
                    push_prefetch(
                        prefetched,
                        (text, voice, model_dir, pcm, sr),
                        prefetch_cap.load(Ordering::Acquire),
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!(%e, seq, "TTS in-playback prefetch synthesis failed")
                }
            }
        };

    while !sink.empty() {
        if active_seq.load(Ordering::Acquire) != seq {
            sink.set_volume(0.0);
            sink.stop();
            sink.clear();
            return Ok(());
        }
        sink.set_volume(f32::from_bits(volume_bits.load(Ordering::Acquire)));
        if paused.load(Ordering::Acquire) {
            sink.pause();
        } else {
            sink.play();
        }
        if poll_cmds(pending_prefetches, pending_cmd) {
            sink.set_volume(0.0);
            sink.stop();
            sink.clear();
            return Ok(());
        }
        run_one_prefetch(model, prefetched, pending_prefetches);
        if active_seq.load(Ordering::Acquire) != seq || poll_cmds(pending_prefetches, pending_cmd) {
            sink.set_volume(0.0);
            sink.stop();
            sink.clear();
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(12));
    }

    let sentence_pause_ms = pause_ms.load(Ordering::Acquire).min(2000);
    let mut waited_ms = 0u64;
    while waited_ms < sentence_pause_ms {
        if active_seq.load(Ordering::Acquire) != seq || poll_cmds(pending_prefetches, pending_cmd) {
            return Ok(());
        }
        if !paused.load(Ordering::Acquire) {
            waited_ms += 10;
        }
        std::thread::sleep(Duration::from_millis(10));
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
