pub mod tokenizer;
pub mod wsola;

#[cfg(feature = "tts")]
pub mod pocket_onnx;

use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::Sender;

use crate::text::PageTextData;

/// Built-in Pocket TTS preset voices (matching `en/assets.json` in the INT8
/// ONNX export). Voice cloning is intentionally excluded.
pub const BUILTIN_VOICES: &[&str] = &["alba", "anna", "michael", "liat", "omer"];

/// Default sample rate emitted by Pocket TTS Mimi decoder (mono f32 PCM).
pub const POCKET_TTS_SAMPLE_RATE: u32 = 24_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TtsPlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsSentence {
    pub page_idx: u32,
    pub char_range: Range<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtsEvent {
    SentenceStarted {
        seq: u64,
        page_idx: u32,
        sentence_idx: usize,
    },
    SentenceFinished {
        seq: u64,
    },
    Error {
        seq: u64,
        message: String,
    },
}

/// Seam between `AppState` and the TTS synthesis/playback engine.
pub trait TtsBackend: Send + Sync {
    fn start_sentence(&self, seq: u64, text: String, voice: String, speed: f32, model_dir: PathBuf);
    fn set_paused(&self, paused: bool);
    fn set_volume(&self, volume: f32);
    fn stop(&self);
}

/// Default backend used when the `tts` Cargo feature is disabled.
#[derive(Debug, Default)]
pub struct StubTtsBackend;

impl TtsBackend for StubTtsBackend {
    fn start_sentence(
        &self,
        _seq: u64,
        _text: String,
        _voice: String,
        _speed: f32,
        _model_dir: PathBuf,
    ) {
    }
    fn set_paused(&self, _paused: bool) {}
    fn set_volume(&self, _volume: f32) {}
    fn stop(&self) {}
}

/// Build the platform default TTS backend.
pub fn default_tts_backend(
    #[cfg_attr(not(feature = "tts"), allow(unused_variables))] tx: Sender<
        crate::render::WorkerEvent,
    >,
) -> Arc<dyn TtsBackend> {
    #[cfg(feature = "tts")]
    {
        Arc::new(pocket_onnx::PocketOnnxBackend::new(tx))
    }
    #[cfg(not(feature = "tts"))]
    {
        Arc::new(StubTtsBackend)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RecordedTtsCall {
    Start {
        seq: u64,
        text: String,
        voice: String,
        speed: f32,
        model_dir: PathBuf,
    },
    Pause(bool),
    Volume(f32),
    Stop,
}

/// Test adapter recording all calls made across the `TtsBackend` seam.
#[derive(Debug, Default)]
pub struct RecordingTtsBackend {
    calls: Mutex<Vec<RecordedTtsCall>>,
}

impl RecordingTtsBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_calls(&self) -> Vec<RecordedTtsCall> {
        std::mem::take(&mut *self.calls.lock().expect("tts recording lock poisoned"))
    }
}

impl TtsBackend for RecordingTtsBackend {
    fn start_sentence(
        &self,
        seq: u64,
        text: String,
        voice: String,
        speed: f32,
        model_dir: PathBuf,
    ) {
        self.calls
            .lock()
            .expect("tts recording lock poisoned")
            .push(RecordedTtsCall::Start {
                seq,
                text,
                voice,
                speed,
                model_dir,
            });
    }

    fn set_paused(&self, paused: bool) {
        self.calls
            .lock()
            .expect("tts recording lock poisoned")
            .push(RecordedTtsCall::Pause(paused));
    }

    fn set_volume(&self, volume: f32) {
        self.calls
            .lock()
            .expect("tts recording lock poisoned")
            .push(RecordedTtsCall::Volume(volume));
    }

    fn stop(&self) {
        self.calls
            .lock()
            .expect("tts recording lock poisoned")
            .push(RecordedTtsCall::Stop);
    }
}

fn is_sentence_terminator(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '。' | '！' | '？')
}

/// Split a page's extracted character boxes into speakable sentences,
/// preserving exact `Range<usize>` indices into `text.chars` for live
/// sentence highlighting via `merge_line_union_rects`.
pub fn chunk_page_sentences(page_idx: u32, text: &PageTextData) -> Vec<TtsSentence> {
    if text.chars.is_empty() {
        return Vec::new();
    }
    let mut sentences = Vec::new();
    let mut start: Option<usize> = None;
    let mut buf = String::new();
    let mut prev_block = text.chars[0].block_idx;

    let flush = |sentences: &mut Vec<TtsSentence>,
                 start: &mut Option<usize>,
                 end: usize,
                 buf: &mut String| {
        let Some(s) = start.take() else {
            buf.clear();
            return;
        };
        let trimmed = buf.trim();
        if !trimmed.is_empty() && s < end {
            sentences.push(TtsSentence {
                page_idx,
                char_range: s..end,
                text: trimmed.to_owned(),
            });
        }
        buf.clear();
    };

    for (idx, box_ch) in text.chars.iter().enumerate() {
        let ch = box_ch.ch;
        if box_ch.block_idx != prev_block {
            flush(&mut sentences, &mut start, idx, &mut buf);
            prev_block = box_ch.block_idx;
        }
        if ch.is_whitespace() {
            if start.is_some() && !buf.ends_with(' ') {
                buf.push(' ');
            }
            continue;
        }
        if start.is_none() {
            start = Some(idx);
        }
        buf.push(ch);

        if is_sentence_terminator(ch) {
            // Avoid splitting decimals like "3.14".
            let next_is_digit = text
                .chars
                .get(idx + 1)
                .is_some_and(|n| n.ch.is_ascii_digit());
            if !next_is_digit {
                flush(&mut sentences, &mut start, idx + 1, &mut buf);
            }
        }
    }
    flush(&mut sentences, &mut start, text.chars.len(), &mut buf);
    sentences
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::TextCharBox;

    fn page_from(blocks: &[&str]) -> PageTextData {
        let mut chars = Vec::new();
        for (block_idx, block) in blocks.iter().enumerate() {
            for ch in block.chars() {
                chars.push(TextCharBox {
                    ch,
                    rect_norm: [0.0, 0.0, 0.1, 0.1],
                    block_idx,
                    line_idx: 0,
                });
            }
        }
        PageTextData { chars }
    }

    #[test]
    fn chunks_sentences_and_tracks_exact_char_ranges() {
        let page = page_from(&["Hello world. Second sentence!", "Pi is 3.14 here。Done"]);
        let sents = chunk_page_sentences(2, &page);
        assert_eq!(sents.len(), 4);
        assert_eq!(sents[0].page_idx, 2);
        assert_eq!(sents[0].text, "Hello world.");
        assert_eq!(sents[0].char_range, 0..12);
        assert_eq!(sents[1].text, "Second sentence!");
        assert_eq!(sents[2].text, "Pi is 3.14 here。");
        assert_eq!(sents[3].text, "Done");
        for s in &sents {
            assert!(s.char_range.start < s.char_range.end);
            assert!(s.char_range.end <= page.chars.len());
        }
    }

    #[test]
    fn empty_or_whitespace_page_produces_no_sentences() {
        assert!(chunk_page_sentences(0, &PageTextData::default()).is_empty());
        assert!(chunk_page_sentences(0, &page_from(&["   \t  "])).is_empty());
    }
}
