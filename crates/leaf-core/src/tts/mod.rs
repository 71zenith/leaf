pub mod tokenizer;
pub mod wav;
pub mod wsola;

#[cfg(feature = "tts")]
mod pocket_model;
#[cfg(feature = "tts")]
pub mod pocket_onnx;

#[cfg(feature = "tts")]
pub(crate) fn shared_ort_env() -> crate::Result<&'static ort::environment::Environment> {
    use crate::error::LeafError;
    static ENV: std::sync::Mutex<Option<&'static ort::environment::Environment>> =
        std::sync::Mutex::new(None);
    let mut guard = ENV.lock().expect("ORT env lock poisoned");
    if let Some(env) = *guard {
        return Ok(env);
    }
    let init_res = match std::env::var_os("ORT_DYLIB_PATH") {
        Some(dylib) => {
            tracing::info!(dylib = %std::path::Path::new(&dylib).display(), "initializing ORT from ORT_DYLIB_PATH");
            ort::init_from(dylib)
                .map_err(|e| LeafError::Tts(format!("failed to load ORT dylib: {e}")))?
                .build()
                .map_err(|e| LeafError::Tts(format!("failed to init ORT environment: {e}")))
        }
        None => {
            tracing::info!("initializing default ORT environment");
            ort::init()
                .build()
                .map_err(|e| LeafError::Tts(format!("failed to init ORT environment: {e}")))
        }
    };
    match init_res {
        Ok(env) => {
            let leaked: &'static ort::environment::Environment = Box::leak(Box::new(env));
            *guard = Some(leaked);
            Ok(leaked)
        }
        Err(e) => {
            tracing::error!(error = %e, "ORT initialization failed");
            Err(e)
        }
    }
}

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
    fn prefetch_sentence(&self, _text: String, _voice: String, _model_dir: PathBuf) {}
    fn set_paused(&self, paused: bool);
    fn set_volume(&self, volume: f32);
    fn set_pause_ms(&self, _ms: u64) {}
    fn set_prefetch_cap(&self, _cap: usize) {}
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
        tracing::warn!(
            "TTS backend disabled at compile time (tts feature off); ignoring start_sentence"
        );
    }
    fn set_paused(&self, _paused: bool) {}
    fn set_volume(&self, _volume: f32) {}
    fn stop(&self) {}
}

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
    Prefetch {
        text: String,
        voice: String,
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

    fn prefetch_sentence(&self, text: String, voice: String, model_dir: PathBuf) {
        self.calls
            .lock()
            .expect("tts recording lock poisoned")
            .push(RecordedTtsCall::Prefetch {
                text,
                voice,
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TtsFilterOptions {
    pub skip_headers_footers: bool,
    pub header_margin: f32,
    pub footer_margin: f32,
    pub apply_margin_bands: bool,
    pub clause_split_chars: usize,
}

impl Default for TtsFilterOptions {
    fn default() -> Self {
        Self {
            skip_headers_footers: false,
            header_margin: 0.08,
            footer_margin: 0.08,
            apply_margin_bands: true,
            clause_split_chars: 160,
        }
    }
}

fn is_sentence_terminator(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…' | '。' | '！' | '？')
}

fn is_closing_delim(ch: char) -> bool {
    matches!(
        ch,
        '"' | '\'' | '”' | '’' | ')' | ']' | '}' | '»' | '」' | '』' | '）'
    )
}

fn has_speakable_content(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

/// Returns true if the text ending with `.` finishes with a common abbreviation
/// or single uppercase initial (e.g. `Mr.`, `Dr.`, `J.`), so we don't split there.
fn ends_with_abbreviation(buf: &str, next_char: Option<char>) -> bool {
    let Some(stem) = buf.strip_suffix('.') else {
        return false;
    };
    // A period immediately followed by a letter or comma with no whitespace (e.g. `e.g.`,
    // `i.e.`, `Ph.D.,`, `Inc.,`, `example.com`) is part of an abbreviation or identifier.
    if next_char.is_some_and(|c| c.is_ascii_alphabetic() || c == ',') {
        return true;
    }
    let word = stem
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '“' | '‘' | '\''))
        .next()
        .unwrap_or("");
    if word.is_empty() {
        return false;
    }
    if word.len() == 1 && word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        return true;
    }
    matches!(
        word.to_ascii_lowercase().as_str(),
        "mr" | "mrs"
            | "ms"
            | "dr"
            | "prof"
            | "sr"
            | "jr"
            | "st"
            | "vs"
            | "etc"
            | "no"
            | "vol"
            | "ch"
            | "p"
            | "pp"
            | "cf"
            | "al"
            | "e.g"
            | "i.e"
    )
}

/// Normalize a sentence string for smoother neural TTS synthesis without
/// mutating the original text or `char_range` used for highlighting.
pub fn normalize_spoken_text(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '•' | '▪' | '·' | '*'))
        .trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            i += 1;
            continue;
        }
        // Collapse ASCII ellipses (`..`, `...`, ...) and Unicode `…` into a smooth
        // mid-sentence pause (`, `) or clean sentence ending (`.`).
        if ch == '…' || (ch == '.' && chars.get(i + 1) == Some(&'.')) {
            while i < chars.len() && matches!(chars[i], '.' | '…') {
                i += 1;
            }
            let mut look = i;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            let has_more_words = chars[look..].iter().any(|c| c.is_alphanumeric());
            if has_more_words {
                let tail = out.trim_end();
                let new_len = tail.len();
                out.truncate(new_len);
                if !out.is_empty() && !out.ends_with([',', ';', ':', '!', '?', '.']) {
                    out.push(',');
                }
                out.push(' ');
                i = look;
            } else {
                let tail = out.trim_end();
                let new_len = tail.len();
                out.truncate(new_len);
                if !out.ends_with(['.', '!', '?', '。', '！', '？']) {
                    out.push('.');
                }
            }
            continue;
        }
        // Soften em/en dashes between words into a natural pause.
        if matches!(ch, '—' | '–') {
            let mut look = i + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            let has_prev = out.chars().any(char::is_alphanumeric);
            let has_more = chars[look..].iter().any(|c| c.is_alphanumeric());
            if has_prev && has_more {
                let tail = out.trim_end();
                let new_len = tail.len();
                out.truncate(new_len);
                if !out.is_empty() && !out.ends_with([',', ';', ':', '!', '?', '.']) {
                    out.push(',');
                }
                out.push(' ');
                i = look;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }

    out.trim().to_owned()
}

fn is_roman_numeral(s: &str) -> bool {
    if s.is_empty() || s.len() > 12 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let mut rest = lower.as_str();
    const TABLE: &[&str] = &[
        "m", "cm", "d", "cd", "c", "xc", "l", "xl", "x", "ix", "v", "iv", "i",
    ];
    const MAX_REPEATS: &[usize] = &[3, 1, 1, 1, 3, 1, 1, 1, 3, 1, 1, 1, 3];
    for (sym, &max_rep) in TABLE.iter().zip(MAX_REPEATS.iter()) {
        let mut count = 0;
        while let Some(after) = rest.strip_prefix(sym) {
            count += 1;
            if count > max_rep {
                return false;
            }
            rest = after;
        }
    }
    rest.is_empty()
}

fn is_number_token(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && (t.bytes().all(|b| b.is_ascii_digit()) || is_roman_numeral(t))
}

fn is_page_number_line(line: &str) -> bool {
    let cleaned = line
        .trim_matches(|c: char| {
            c.is_whitespace()
                || matches!(c, '-' | '–' | '—' | '|' | '•' | '·' | '[' | ']' | '(' | ')')
        })
        .trim();
    if cleaned.is_empty() {
        return false;
    }
    if is_number_token(cleaned) {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "p "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return is_number_token(rest);
        }
    }
    if let Some((left, right)) = lower.split_once('/') {
        return is_number_token(left) && is_number_token(right);
    }
    if let Some((left, right)) = lower.split_once(" of ") {
        return is_number_token(left) && is_number_token(right);
    }
    false
}

/// Split plain selected text into speakable sentences (no char-range highlight).
pub fn chunk_plain_text(page_idx: u32, raw: &str) -> Vec<TtsSentence> {
    let mut sentences = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut buf = String::new();
    let mut idx = 0usize;
    while idx < chars.len() {
        let ch = chars[idx];
        if ch.is_whitespace() {
            if !buf.is_empty() && !buf.ends_with(' ') {
                buf.push(' ');
            }
            idx += 1;
            continue;
        }
        const MAX_CHUNK_CHARS: usize = 600;
        buf.push(ch);
        if buf.chars().count() >= MAX_CHUNK_CHARS && (ch == ',' || ch == ':' || ch == '、') {
            let trimmed = buf.trim();
            if has_speakable_content(trimmed) {
                sentences.push(TtsSentence {
                    page_idx,
                    char_range: 0..0,
                    text: trimmed.to_owned(),
                });
            }
            buf.clear();
            idx += 1;
            continue;
        }
        if is_sentence_terminator(ch) {
            let mut is_ellipsis = ch == '…';
            let mut end = idx + 1;
            while end < chars.len() && is_sentence_terminator(chars[end]) {
                if chars[end] == '.' || chars[end] == '…' {
                    is_ellipsis = true;
                }
                buf.push(chars[end]);
                end += 1;
            }
            let next_char = chars.get(end).copied();
            let next_is_digit =
                !is_ellipsis && ch == '.' && next_char.is_some_and(|c| c.is_ascii_digit());
            if next_is_digit {
                idx = end;
                continue;
            }
            if !is_ellipsis
                && ch == '.'
                && end == idx + 1
                && ends_with_abbreviation(&buf, next_char)
            {
                idx = end;
                continue;
            }
            while end < chars.len() && is_closing_delim(chars[end]) {
                buf.push(chars[end]);
                end += 1;
            }
            if is_ellipsis {
                let mut look = end;
                while look < chars.len() && chars[look].is_whitespace() {
                    look += 1;
                }
                if let Some(&after) = chars.get(look)
                    && (after.is_lowercase() || (buf.len() < 40 && after.is_alphanumeric()))
                {
                    idx = end;
                    continue;
                }
            }
            let trimmed = buf.trim();
            if has_speakable_content(trimmed) {
                sentences.push(TtsSentence {
                    page_idx,
                    char_range: 0..0,
                    text: trimmed.to_owned(),
                });
            }
            buf.clear();
            idx = end;
            continue;
        }
        idx += 1;
    }
    let trimmed = buf.trim();
    if has_speakable_content(trimmed) {
        sentences.push(TtsSentence {
            page_idx,
            char_range: 0..0,
            text: trimmed.to_owned(),
        });
    }
    sentences
}

/// Splits a page's character boxes into speakable sentences, keeping exact
/// `Range<usize>` indices into `text.chars` for live highlighting.
pub fn chunk_page_sentences(page_idx: u32, text: &PageTextData) -> Vec<TtsSentence> {
    chunk_page_sentences_filtered(page_idx, text, TtsFilterOptions::default())
}

/// Same as [`chunk_page_sentences`], optionally skipping running headers, footers, and page numbers.
pub fn chunk_page_sentences_filtered(
    page_idx: u32,
    text: &PageTextData,
    filter: TtsFilterOptions,
) -> Vec<TtsSentence> {
    if text.chars.is_empty() {
        return Vec::new();
    }
    let mut sentences = Vec::new();
    let mut start: Option<usize> = None;
    let mut buf = String::new();
    let mut prev_block: Option<u32> = None;
    let mut prev_line_bounds: Option<(f32, f32)> = None;

    let flush = |sentences: &mut Vec<TtsSentence>,
                 start: &mut Option<usize>,
                 end: usize,
                 buf: &mut String| {
        let Some(s) = start.take() else {
            buf.clear();
            return;
        };
        let trimmed = buf.trim();
        if has_speakable_content(trimmed) && s < end {
            sentences.push(TtsSentence {
                page_idx,
                char_range: s..end,
                text: trimmed.to_owned(),
            });
        }
        buf.clear();
    };

    let mut line_start = 0usize;
    while line_start < text.chars.len() {
        let block_idx = text.chars[line_start].block_idx;
        let line_idx = text.chars[line_start].line_idx;
        let mut line_end = line_start + 1;
        while line_end < text.chars.len()
            && text.chars[line_end].block_idx == block_idx
            && text.chars[line_end].line_idx == line_idx
        {
            line_end += 1;
        }

        let mut y0 = f32::INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        let mut line_buf = if filter.skip_headers_footers {
            Some(String::new())
        } else {
            None
        };
        for box_ch in &text.chars[line_start..line_end] {
            if !box_ch.ch.is_whitespace() {
                y0 = y0.min(box_ch.rect_norm[1]);
                y1 = y1.max(box_ch.rect_norm[3]);
            }
            if let Some(ref mut lb) = line_buf {
                lb.push(box_ch.ch);
            }
        }
        let has_bounds = y0.is_finite() && y1.is_finite();
        let line_h = if has_bounds { (y1 - y0).max(0.0) } else { 0.0 };

        let skip = if let Some(ref lb) = line_buf {
            let in_margin = filter.apply_margin_bands
                && has_bounds
                && ((filter.header_margin > 0.0 && y1 <= filter.header_margin)
                    || (filter.footer_margin > 0.0 && y0 >= 1.0 - filter.footer_margin));
            in_margin || is_page_number_line(lb)
        } else {
            false
        };

        if skip {
            flush(&mut sentences, &mut start, line_start, &mut buf);
            prev_block = None;
            prev_line_bounds = None;
            line_start = line_end;
            continue;
        }

        if prev_block.is_some_and(|p| p != block_idx) {
            flush(&mut sentences, &mut start, line_start, &mut buf);
        } else if prev_block == Some(block_idx) {
            let break_line = match (prev_line_bounds, has_bounds) {
                (Some((py0, py1)), true) => {
                    let prev_h = (py1 - py0).max(0.0);
                    let max_h = prev_h.max(line_h);
                    let min_h = prev_h.min(line_h);
                    let vertical_gap = max_h > 0.0 && (y0 - py1) > max_h * 0.6;
                    let font_jump = min_h > 0.0 && (max_h / min_h) >= 1.25;
                    vertical_gap || font_jump
                }
                _ => false,
            };
            if break_line {
                flush(&mut sentences, &mut start, line_start, &mut buf);
            } else if start.is_some() && !buf.ends_with(' ') {
                let first_next = text.chars[line_start..line_end]
                    .iter()
                    .find(|c| !c.ch.is_whitespace())
                    .map(|c| c.ch);
                if buf.ends_with('-')
                    && buf.chars().rev().nth(1).is_some_and(|c| c.is_alphabetic())
                    && first_next.is_some_and(|c| c.is_lowercase())
                {
                    buf.pop();
                } else {
                    buf.push(' ');
                }
            }
        }
        prev_block = Some(block_idx);
        prev_line_bounds = has_bounds.then_some((y0, y1));

        let mut idx = line_start;
        while idx < line_end {
            let ch = text.chars[idx].ch;
            if ch.is_whitespace() {
                if start.is_some() && !buf.ends_with(' ') {
                    buf.push(' ');
                }
                idx += 1;
                continue;
            }
            if start.is_none() {
                start = Some(idx);
            }
            buf.push(ch);

            if is_sentence_terminator(ch) {
                let mut is_ellipsis = ch == '…';
                let mut end = idx + 1;
                while end < line_end && is_sentence_terminator(text.chars[end].ch) {
                    if text.chars[end].ch == '.' || text.chars[end].ch == '…' {
                        is_ellipsis = true;
                    }
                    buf.push(text.chars[end].ch);
                    end += 1;
                }
                let next_char = (end < line_end).then(|| text.chars[end].ch);
                // Avoid splitting decimals like "3.14".
                let next_is_digit =
                    !is_ellipsis && ch == '.' && next_char.is_some_and(|c| c.is_ascii_digit());
                if next_is_digit {
                    idx = end;
                    continue;
                }
                // Avoid splitting common abbreviations like "Mr.", "Dr.", or initials like "J.".
                if !is_ellipsis
                    && ch == '.'
                    && end == idx + 1
                    && ends_with_abbreviation(&buf, next_char)
                {
                    idx = end;
                    continue;
                }
                while end < line_end && is_closing_delim(text.chars[end].ch) {
                    buf.push(text.chars[end].ch);
                    end += 1;
                }
                if is_ellipsis {
                    let mut look = end;
                    while look < line_end && text.chars[look].ch.is_whitespace() {
                        look += 1;
                    }
                    let after_on_line = (look < line_end).then(|| text.chars[look].ch);
                    if let Some(after) = after_on_line {
                        if after.is_lowercase() || (buf.len() < 40 && after.is_alphanumeric()) {
                            idx = end;
                            continue;
                        }
                    } else if let Some(next_ch) = text.chars.get(line_end..).and_then(|slice| {
                        slice
                            .iter()
                            .find(|c| c.block_idx == block_idx && !c.ch.is_whitespace())
                            .map(|c| c.ch)
                    }) && next_ch.is_lowercase()
                    {
                        // Ellipsis wrapped across lines within the same block.
                        idx = end;
                        continue;
                    }
                }
                flush(&mut sentences, &mut start, end, &mut buf);
                idx = end;
                continue;
            } else if buf.len() >= filter.clause_split_chars.max(60)
                && matches!(ch, ',' | ';' | ':' | '—' | '–')
            {
                // Split long sentences at clauses so synthesis starts instead of stalling.
                flush(&mut sentences, &mut start, idx + 1, &mut buf);
            }
            idx += 1;
        }
        line_start = line_end;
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
                    block_idx: block_idx as u32,
                    line_idx: 0,
                });
            }
        }
        PageTextData { chars }
    }

    fn page_with_lines(lines: &[(&str, f32, f32, usize, usize)]) -> PageTextData {
        let mut chars = Vec::new();
        for &(text, y0, y1, block_idx, line_idx) in lines {
            for ch in text.chars() {
                chars.push(TextCharBox {
                    ch,
                    rect_norm: [0.1, y0, 0.9, y1],
                    block_idx: block_idx as u32,
                    line_idx: line_idx as u32,
                });
            }
        }
        PageTextData { chars }
    }

    fn default_enabled_filter() -> TtsFilterOptions {
        TtsFilterOptions {
            skip_headers_footers: true,
            header_margin: 0.08,
            footer_margin: 0.08,
            apply_margin_bands: true,
            clause_split_chars: 160,
        }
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

    #[test]
    fn skips_header_and_footer_margin_bands_with_exact_ranges() {
        let header = "Running Header";
        let body = "Body text begins.";
        let footer = "Copyright 2026";
        let page = page_with_lines(&[
            (header, 0.02, 0.06, 0, 0),
            (body, 0.20, 0.24, 1, 0),
            (footer, 0.94, 0.98, 2, 0),
        ]);
        let sents = chunk_page_sentences_filtered(0, &page, default_enabled_filter());
        assert_eq!(sents.len(), 1);
        assert_eq!(sents[0].text, body);
        let expected_start = header.chars().count();
        let expected_end = expected_start + body.chars().count();
        assert_eq!(sents[0].char_range, expected_start..expected_end);
    }

    #[test]
    fn skips_standalone_page_numbers_but_keeps_numbers_in_body() {
        let page = page_with_lines(&[
            ("42", 0.30, 0.34, 0, 0),
            ("xiv", 0.35, 0.39, 1, 0),
            ("XII", 0.40, 0.44, 2, 0),
            ("Page 12", 0.45, 0.49, 3, 0),
            ("p. 3", 0.50, 0.54, 4, 0),
            ("12 / 120", 0.55, 0.59, 5, 0),
            ("12 of 120", 0.60, 0.64, 6, 0),
            ("— 7 —", 0.65, 0.69, 7, 0),
            ("Chapter 4 begins.", 0.70, 0.74, 8, 0),
            ("In 1984 it rained.", 0.75, 0.79, 9, 0),
        ]);
        let sents = chunk_page_sentences_filtered(0, &page, default_enabled_filter());
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["Chapter 4 begins.", "In 1984 it rained."]);
    }

    #[test]
    fn epub_mode_keeps_margin_body_lines_but_skips_page_numbers() {
        let page = page_with_lines(&[
            ("First body line.", 0.02, 0.06, 0, 0),
            ("Last body line.", 0.94, 0.98, 1, 0),
            ("99", 0.96, 0.99, 2, 0),
        ]);
        let filter = TtsFilterOptions {
            skip_headers_footers: true,
            header_margin: 0.08,
            footer_margin: 0.08,
            apply_margin_bands: false,
            clause_split_chars: 160,
        };
        let sents = chunk_page_sentences_filtered(0, &page, filter);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["First body line.", "Last body line."]);
    }

    #[test]
    fn disabled_filter_reads_all_lines() {
        let page = page_with_lines(&[
            ("Header", 0.02, 0.06, 0, 0),
            ("42", 0.50, 0.54, 1, 0),
            ("Body.", 0.60, 0.64, 2, 0),
        ]);
        let sents = chunk_page_sentences_filtered(0, &page, TtsFilterOptions::default());
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["Header", "42", "Body."]);
    }

    #[test]
    fn splits_headline_and_paragraph_in_same_block_by_font_height_or_gap() {
        let font_jump = page_with_lines(&[
            ("Chapter One", 0.10, 0.16, 0, 0),
            ("The first sentence.", 0.17, 0.20, 0, 1),
        ]);
        let sents = chunk_page_sentences(0, &font_jump);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["Chapter One", "The first sentence."]);

        let vertical_gap = page_with_lines(&[
            ("Section Title", 0.10, 0.13, 0, 0),
            ("Paragraph starts here.", 0.16, 0.19, 0, 1),
        ]);
        let sents = chunk_page_sentences(0, &vertical_gap);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["Section Title", "Paragraph starts here."]);
    }

    #[test]
    fn joins_wrapped_lines_in_same_block_with_space() {
        let page = page_with_lines(&[
            ("This sentence wraps", 0.20, 0.23, 0, 0),
            ("onto the next line.", 0.235, 0.265, 0, 1),
        ]);
        let sents = chunk_page_sentences(0, &page);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["This sentence wraps onto the next line."]);
    }

    #[test]
    fn keeps_ellipses_smooth_and_skips_silent_punctuation_chunks() {
        let line = "But you know, Nanase-chan... are we really the ones who get to decide that?";
        let page = page_from(&[line, "...", "* * *", "—", "Wait… what?"]);
        let sents = chunk_page_sentences(0, &page);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec![line, "Wait… what?"]);

        let plain = chunk_plain_text(0, line);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].text, line);

        assert_eq!(
            normalize_spoken_text(line),
            "But you know, Nanase-chan, are we really the ones who get to decide that?"
        );
        assert_eq!(normalize_spoken_text("I see..."), "I see.");
        assert_eq!(normalize_spoken_text("Wait… what?"), "Wait, what?");
        assert_eq!(normalize_spoken_text("Well — yes."), "Well, yes.");
    }

    #[test]
    fn keeps_abbreviations_closing_quotes_and_multi_terminators_together() {
        let page = page_from(&[
            "Mr. Smith met Dr. J. K. Rowling, e.g. at example.com (Ph.D., v3.14). She said, \"Hello.\" Really?! Yes!!",
        ]);
        let sents = chunk_page_sentences(0, &page);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "Mr. Smith met Dr. J. K. Rowling, e.g. at example.com (Ph.D., v3.14).",
                "She said, \"Hello.\"",
                "Really?!",
                "Yes!!",
            ]
        );
    }

    #[test]
    fn joins_hyphenated_line_wraps_in_same_block() {
        let page = page_with_lines(&[
            ("It was an extraor-", 0.20, 0.23, 0, 0),
            ("dinary evening.", 0.235, 0.265, 0, 1),
        ]);
        let sents = chunk_page_sentences(0, &page);
        let texts: Vec<&str> = sents.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["It was an extraordinary evening."]);
    }
}
