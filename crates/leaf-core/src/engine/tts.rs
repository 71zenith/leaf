use super::*;
use crate::tts::{TtsBackend, TtsEvent, TtsPlaybackState, TtsSentence};

#[derive(Debug, Default)]
pub(super) struct TtsState {
    pub(super) playback: TtsPlaybackState,
    pub(super) buffer_id: Option<BufferId>,
    pub(super) page_idx: u32,
    pub(super) sentence_idx: usize,
    pub(super) sentences: Vec<TtsSentence>,
    pub(super) seq: u64,
    pub(super) one_shot: bool,
}

impl AppState {
    /// Inject a fake `TtsBackend` (test seam).
    pub fn set_tts_backend(&mut self, backend: Arc<dyn TtsBackend>) {
        self.tts_backend = backend;
    }

    pub fn tts_playback_state(&self) -> TtsPlaybackState {
        self.tts.playback
    }

    pub fn tts_set_speed(&mut self, speed: f32) {
        let clamped = ((speed.clamp(0.5, 2.0) * 10.0).round() / 10.0).clamp(0.5, 2.0);
        self.config.raw.tts.speed = clamped;
        self.refresh_settings_menu();
    }

    pub fn tts_set_volume(&mut self, volume: f32) {
        let clamped = ((volume.clamp(0.0, 2.0) * 10.0).round() / 10.0).clamp(0.0, 2.0);
        self.config.raw.tts.volume = clamped;
        self.tts_backend.set_volume(clamped);
        self.refresh_settings_menu();
    }

    pub fn tts_status_label(&self) -> Option<String> {
        match self.tts.playback {
            TtsPlaybackState::Stopped => None,
            TtsPlaybackState::Playing => Some(format!("TTS {:.1}x", self.config.raw.tts.speed)),
            TtsPlaybackState::Paused => Some("TTS PAUSED".to_owned()),
        }
    }

    /// Normalized `[x0, y0, x1, y1]` line-union highlight rects for the
    /// currently spoken sentence on `page_key`.
    pub fn tts_highlight_rects(&self, page_key: &crate::buffer::PageKey) -> Vec<[f32; 4]> {
        if self.tts.playback == TtsPlaybackState::Stopped
            || self.tts.buffer_id != Some(page_key.version.buffer_id)
            || self.tts.page_idx != page_key.page
        {
            return Vec::new();
        }
        let Some(sentence) = self.tts.sentences.get(self.tts.sentence_idx) else {
            return Vec::new();
        };
        let Some(text) = self.text_cache.peek(page_key) else {
            return Vec::new();
        };
        let start = sentence.char_range.start.min(text.chars.len());
        let end = sentence.char_range.end.min(text.chars.len());
        if start >= end {
            return Vec::new();
        }
        crate::text::merge_line_union_rects(text.chars[start..end].iter())
    }

    pub(super) fn tts_model_dir(&self) -> PathBuf {
        let configured = self.config.raw.tts.model_dir.trim();
        if configured.is_empty() {
            self.xdg.data_dir.join("tts")
        } else {
            crate::config::expand_tilde(Path::new(configured))
        }
    }

    fn load_tts_sentences(&mut self, buffer_id: BufferId, page_idx: u32) -> Vec<TtsSentence> {
        let is_epub = self
            .buffers
            .get(buffer_id)
            .is_some_and(|b| b.format == crate::buffer::DocFormat::Epub);
        let filter = crate::tts::TtsFilterOptions {
            skip_headers_footers: self.config.raw.tts.skip_headers_footers,
            header_margin: crate::config::constants::TTS_HEADER_MARGIN,
            footer_margin: crate::config::constants::TTS_FOOTER_MARGIN,
            apply_margin_bands: !is_epub,
            clause_split_chars: crate::config::constants::TTS_CLAUSE_SPLIT_CHARS,
        };
        let Some(text) = self.ensure_page_text(buffer_id, page_idx) else {
            return Vec::new();
        };
        crate::tts::chunk_page_sentences_filtered(page_idx, text, filter)
    }

    fn tts_start_current(&mut self) {
        let Some(buffer_id) = self.tts.buffer_id else {
            return;
        };
        let Some(sentence) = self.tts.sentences.get(self.tts.sentence_idx).cloned() else {
            self.tts_stop();
            return;
        };
        self.tts.seq = self.tts.seq.wrapping_add(1).max(1);
        let seq = self.tts.seq;
        self.tts.playback = TtsPlaybackState::Playing;
        let voice = self.config.raw.tts.voice.clone();
        let speed = self.config.raw.tts.speed;
        let model_dir = self.tts_model_dir();
        if !self.tts.one_shot && self.active_pane().buffer_id == Some(buffer_id) {
            self.active_pane_mut().overrides.tts_pos =
                Some((sentence.page_idx, self.tts.sentence_idx as u32));
            self.persist_pane_doc_state(self.active_slot);
        }
        if self.config.raw.tts.auto_scroll
            && self.active_pane().buffer_id == Some(buffer_id)
            && self.active_pane().active_page != sentence.page_idx
        {
            self.jump_to_page(self.active_slot, sentence.page_idx, 0.0, false);
        }
        self.tts_backend.set_volume(self.config.raw.tts.volume);
        self.tts_backend
            .set_pause_ms(crate::config::constants::TTS_PAUSE_MS);
        self.tts_backend
            .set_prefetch_cap(crate::config::constants::TTS_PREFETCH_SENTENCES);
        self.tts_backend.start_sentence(
            seq,
            sentence.text,
            voice.clone(),
            speed,
            model_dir.clone(),
        );
        // Pre-synthesize lookahead sentences so large sentences are already
        // decoded before playback reaches them (zero lag between sentences).
        let prefetch_count = crate::config::constants::TTS_PREFETCH_SENTENCES;
        for lookahead in 1..=prefetch_count {
            if let Some(next) = self.tts.sentences.get(self.tts.sentence_idx + lookahead) {
                self.tts_backend.prefetch_sentence(
                    next.text.clone(),
                    voice.clone(),
                    model_dir.clone(),
                );
            }
        }
    }

    /// Start reading from the active visual cursor/selection (or active
    /// page top), or toggle pause/resume when already active.
    pub fn tts_toggle(&mut self) {
        if !self.config.raw.tts.enabled {
            self.push_toast(
                NotifySeverity::Warn,
                "TTS disabled",
                "Set [tts] enabled = true in config.toml",
            );
            return;
        }
        match self.tts.playback {
            TtsPlaybackState::Playing => {
                self.tts.playback = TtsPlaybackState::Paused;
                self.tts_backend.set_paused(true);
            }
            TtsPlaybackState::Paused => {
                self.tts.playback = TtsPlaybackState::Playing;
                self.tts_backend.set_paused(false);
            }
            TtsPlaybackState::Stopped => {
                let Some(buffer_id) = self.active_pane().buffer_id else {
                    self.push_toast(NotifySeverity::Warn, "No document", "Open a document first");
                    return;
                };
                let (page_idx, start_char) = if let Some(v) = &self.visual
                    && v.buffer_id == buffer_id
                {
                    (v.cursor.page, Some(v.cursor.idx))
                } else if let Some(sel) = &self.selection
                    && sel.version.buffer_id == buffer_id
                {
                    let ((p, idx), _) = sel.ordered();
                    (p, Some(idx))
                } else {
                    (self.active_pane().active_page, None)
                };
                let sentences = self.load_tts_sentences(buffer_id, page_idx);
                if sentences.is_empty() {
                    self.push_toast(
                        NotifySeverity::Warn,
                        "No text layer",
                        "Current page has no speakable text",
                    );
                    return;
                }
                let saved_idx = if start_char.is_none() {
                    self.active_pane()
                        .overrides
                        .tts_pos
                        .filter(|&(p, _)| p == page_idx)
                        .map(|(_, idx)| (idx as usize).min(sentences.len() - 1))
                } else {
                    None
                };
                let sentence_idx = start_char
                    .and_then(|c| sentences.iter().position(|s| s.char_range.end > c))
                    .or(saved_idx)
                    .unwrap_or(0);
                self.tts.buffer_id = Some(buffer_id);
                self.tts.page_idx = page_idx;
                self.tts.sentence_idx = sentence_idx;
                self.tts.sentences = sentences;
                self.tts.one_shot = false;
                self.tts_start_current();
            }
        }
    }

    /// Read only the active visual or mouse selection aloud, stopping when done.
    pub fn tts_read_selection(&mut self) {
        if !self.config.raw.tts.enabled {
            self.push_toast(
                NotifySeverity::Warn,
                "TTS disabled",
                "Set [tts] enabled = true in config.toml",
            );
            return;
        }
        let Some(super::highlights::ActiveSelection {
            buffer_id,
            page: page_idx,
            text: selected,
            ..
        }) = self.active_selection()
        else {
            self.push_toast(
                NotifySeverity::Warn,
                "No selection",
                "Select text first to read it aloud",
            );
            return;
        };
        let sentences = crate::tts::chunk_plain_text(page_idx, &selected);
        if sentences.is_empty() {
            return;
        }
        self.tts.buffer_id = Some(buffer_id);
        self.tts.page_idx = page_idx;
        self.tts.sentence_idx = 0;
        self.tts.sentences = sentences;
        self.tts.one_shot = true;
        self.exit_visual();
        self.selection = None;
        self.refresh_selection_or_search_flag();
        self.tts_start_current();
    }

    pub fn tts_stop(&mut self) {
        if self.tts.playback != TtsPlaybackState::Stopped {
            self.tts.playback = TtsPlaybackState::Stopped;
            self.tts.buffer_id = None;
            self.tts.sentences.clear();
            self.tts.sentence_idx = 0;
            self.tts.seq = self.tts.seq.wrapping_add(1);
            self.tts_backend.stop();
        }
    }

    pub(super) fn tts_stop_if_buffer(&mut self, buffer_id: BufferId) {
        if self.tts.buffer_id == Some(buffer_id) {
            self.tts_stop();
        }
    }

    /// Jump active TTS playback directly to the sentence containing `(page_idx, char_idx)`
    /// (used for click-to-jump follow-along while TTS is playing/paused).
    pub fn tts_jump_to_char(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
        char_idx: usize,
    ) -> bool {
        if self.tts.playback == TtsPlaybackState::Stopped || self.tts.buffer_id != Some(buffer_id) {
            return false;
        }
        let sentences = if self.tts.page_idx == page_idx && !self.tts.sentences.is_empty() {
            self.tts.sentences.clone()
        } else {
            self.load_tts_sentences(buffer_id, page_idx)
        };
        if sentences.is_empty() {
            return false;
        }
        let target_idx = sentences
            .iter()
            .position(|s| char_idx < s.char_range.end)
            .unwrap_or(sentences.len() - 1);
        self.tts.page_idx = page_idx;
        self.tts.sentences = sentences;
        self.tts.sentence_idx = target_idx;
        self.tts.one_shot = false;
        self.tts_start_current();
        true
    }

    /// Skip forward or backward to the next/previous paragraph (`block_idx` change).
    pub fn tts_step_paragraph(&mut self, forward: bool) {
        if self.tts.playback == TtsPlaybackState::Stopped {
            return;
        }
        let Some(buffer_id) = self.tts.buffer_id else {
            self.tts_stop();
            return;
        };
        let cur_start = self
            .tts
            .sentences
            .get(self.tts.sentence_idx)
            .map(|s| s.char_range.start);
        let text_arc = self.ensure_page_text_arc(buffer_id, self.tts.page_idx);
        let cur_block = cur_start.and_then(|start| {
            text_arc
                .as_ref()
                .and_then(|t| t.chars.get(start).map(|c| c.block_idx))
        });
        if let (Some(cur_block), Some(text)) = (cur_block, text_arc) {
            if forward {
                if let Some(next_idx) = ((self.tts.sentence_idx + 1)..self.tts.sentences.len())
                    .find(|&i| {
                        text.chars
                            .get(self.tts.sentences[i].char_range.start)
                            .is_some_and(|c| c.block_idx != cur_block)
                    })
                {
                    self.tts.sentence_idx = next_idx;
                    self.tts_start_current();
                    return;
                }
            } else if let Some(prev_idx) = (0..self.tts.sentence_idx).rev().find(|&i| {
                text.chars
                    .get(self.tts.sentences[i].char_range.start)
                    .is_some_and(|c| c.block_idx != cur_block)
            }) {
                // Land on the first sentence of that previous paragraph.
                let target_block =
                    text.chars[self.tts.sentences[prev_idx].char_range.start].block_idx;
                let para_start = (0..=prev_idx)
                    .rev()
                    .take_while(|&i| {
                        text.chars
                            .get(self.tts.sentences[i].char_range.start)
                            .is_some_and(|c| c.block_idx == target_block)
                    })
                    .last()
                    .unwrap_or(prev_idx);
                self.tts.sentence_idx = para_start;
                self.tts_start_current();
                return;
            }
        }
        // No more paragraphs on this page: advance/retreat to the next/prev page.
        self.tts_step_sentence(forward);
    }

    pub fn tts_step_sentence(&mut self, forward: bool) {
        if self.tts.playback == TtsPlaybackState::Stopped {
            return;
        }
        let Some(buffer_id) = self.tts.buffer_id else {
            self.tts_stop();
            return;
        };
        if forward {
            if self.tts.sentence_idx + 1 < self.tts.sentences.len() {
                self.tts.sentence_idx += 1;
                self.tts_start_current();
                return;
            }
            if self.tts.one_shot {
                self.tts_stop();
                return;
            }
            let Some(page_count) = self.buffers.get(buffer_id).map(Buffer::page_count) else {
                self.tts_stop();
                return;
            };
            let mut next_page = self.tts.page_idx as usize + 1;
            while next_page < page_count {
                let sents = self.load_tts_sentences(buffer_id, next_page as u32);
                if !sents.is_empty() {
                    self.tts.page_idx = next_page as u32;
                    self.tts.sentences = sents;
                    self.tts.sentence_idx = 0;
                    self.tts_start_current();
                    return;
                }
                next_page += 1;
            }
            self.tts_stop();
        } else {
            if self.tts.sentence_idx > 0 {
                self.tts.sentence_idx -= 1;
                self.tts_start_current();
                return;
            }
            if self.tts.one_shot {
                return;
            }
            let mut prev_page = self.tts.page_idx as isize - 1;
            while prev_page >= 0 {
                let sents = self.load_tts_sentences(buffer_id, prev_page as u32);
                if !sents.is_empty() {
                    self.tts.page_idx = prev_page as u32;
                    self.tts.sentence_idx = sents.len() - 1;
                    self.tts.sentences = sents;
                    self.tts_start_current();
                    return;
                }
                prev_page -= 1;
            }
        }
    }

    pub fn tts_adjust_speed(&mut self, delta: f32) {
        let next = ((self.config.raw.tts.speed + delta) * 10.0).round() / 10.0;
        let clamped = next.clamp(0.5, 2.0);
        self.config.raw.tts.speed = clamped;
        self.push_toast(NotifySeverity::Info, "TTS speed", format!("{clamped:.1}x"));
        if self.tts.playback == TtsPlaybackState::Playing {
            self.tts_start_current();
        }
    }

    pub fn tts_adjust_volume(&mut self, delta: f32) {
        let next = ((self.config.raw.tts.volume + delta) * 10.0).round() / 10.0;
        let clamped = next.clamp(0.0, 2.0);
        self.config.raw.tts.volume = clamped;
        self.tts_backend.set_volume(clamped);
        self.push_toast(
            NotifySeverity::Info,
            "TTS volume",
            format!("{}%", (clamped * 100.0).round() as u32),
        );
    }

    pub(super) fn tts_set_voice(&mut self, voice: String) {
        self.config.raw.tts.voice = voice.clone();
        self.push_toast(NotifySeverity::Info, "TTS voice", voice);
        if self.tts.playback == TtsPlaybackState::Playing {
            self.tts_start_current();
        }
    }

    pub(super) fn handle_tts_event(&mut self, event: TtsEvent) {
        match event {
            TtsEvent::SentenceStarted {
                seq,
                page_idx,
                sentence_idx,
            } => {
                if seq == self.tts.seq {
                    self.tts.page_idx = page_idx;
                    self.tts.sentence_idx = sentence_idx;
                    self.tts.playback = TtsPlaybackState::Playing;
                }
            }
            TtsEvent::SentenceFinished { seq } => {
                if seq == self.tts.seq && self.tts.playback == TtsPlaybackState::Playing {
                    self.tts_step_sentence(true);
                }
            }
            TtsEvent::Error { seq, message } => {
                if seq == self.tts.seq {
                    self.tts_stop();
                    self.push_toast(NotifySeverity::Error, "TTS failed", message);
                }
            }
        }
    }
}
