//! `TtsState` playback state machine, sleep timer, and `AppState` TTS wiring.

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
    pub(super) stop_at_chapter_end: bool,
    pub(super) sleep_deadline: Option<std::time::Instant>,
    pub(super) pending_advance_on_resume: bool,
}

impl TtsState {
    pub(super) fn clamp_speed(speed: f32) -> f32 {
        use crate::config::constants::{TTS_SPEED_MAX, TTS_SPEED_MIN};
        ((speed.clamp(TTS_SPEED_MIN, TTS_SPEED_MAX) * 10.0).round() / 10.0)
            .clamp(TTS_SPEED_MIN, TTS_SPEED_MAX)
    }

    pub(super) fn clamp_volume(volume: f32) -> f32 {
        use crate::config::constants::{TTS_VOLUME_MAX, TTS_VOLUME_MIN};
        ((volume.clamp(TTS_VOLUME_MIN, TTS_VOLUME_MAX) * 10.0).round() / 10.0)
            .clamp(TTS_VOLUME_MIN, TTS_VOLUME_MAX)
    }

    pub(super) fn status_label(&self, speed: f32, now: std::time::Instant) -> Option<String> {
        let mut label = match self.playback {
            TtsPlaybackState::Stopped => return None,
            TtsPlaybackState::Playing => {
                let total = self.sentences.len();
                if total > 0 {
                    format!("TTS {:.1}x {}/{}", speed, self.sentence_idx + 1, total)
                } else {
                    format!("TTS {:.1}x", speed)
                }
            }
            TtsPlaybackState::Paused => "TTS PAUSED".to_owned(),
        };
        if self.stop_at_chapter_end {
            label.push_str(" · CH");
        }
        if let Some(deadline) = self.sleep_deadline
            && deadline > now
        {
            let mins = deadline.duration_since(now).as_secs().div_ceil(60);
            label.push_str(&format!(" · {mins}m"));
        }
        Some(label)
    }

    pub(super) fn toggle_chapter_stop(&mut self) -> bool {
        self.stop_at_chapter_end = !self.stop_at_chapter_end;
        self.stop_at_chapter_end
    }

    pub(super) fn set_sleep_minutes(&mut self, minutes: u64, now: std::time::Instant) {
        self.sleep_deadline =
            (minutes > 0).then(|| now + std::time::Duration::from_secs(minutes.saturating_mul(60)));
    }

    pub(super) fn take_elapsed_sleep(&mut self, now: std::time::Instant) -> bool {
        if self.playback == TtsPlaybackState::Stopped {
            return false;
        }
        if let Some(deadline) = self.sleep_deadline
            && now >= deadline
        {
            self.sleep_deadline = None;
            return true;
        }
        false
    }
}

impl AppState {
    /// Inject a fake `TtsBackend` (test seam).
    pub fn set_tts_backend(&mut self, backend: Arc<dyn TtsBackend>) {
        self.tts.backend = backend;
    }

    pub fn tts_playback_state(&self) -> TtsPlaybackState {
        self.tts.state.playback
    }

    pub fn tts_set_speed(&mut self, speed: f32) {
        self.config.raw.tts.speed = TtsState::clamp_speed(speed);
        self.refresh_settings_menu();
    }

    pub fn tts_set_volume(&mut self, volume: f32) {
        let clamped = TtsState::clamp_volume(volume);
        self.config.raw.tts.volume = clamped;
        self.tts.backend.set_volume(clamped);
        self.refresh_settings_menu();
    }

    pub fn tts_status_label(&self) -> Option<String> {
        self.tts
            .state
            .status_label(self.config.raw.tts.speed, self.clock.now())
    }

    pub fn tts_stop_at_chapter_end(&self) -> bool {
        self.tts.state.stop_at_chapter_end
    }

    pub fn tts_toggle_chapter_stop(&mut self) {
        let on = self.tts.state.toggle_chapter_stop();
        self.toast_info("TTS end-of-chapter stop", if on { "ON" } else { "OFF" });
    }

    /// Set a sleep timer in minutes (`0` clears the timer).
    pub fn tts_set_sleep_minutes(&mut self, minutes: u64) {
        self.tts.state.set_sleep_minutes(minutes, self.clock.now());
        if minutes == 0 {
            tracing::info!("TTS sleep timer cleared");
            self.toast_info("TTS sleep timer", "Cleared");
        } else {
            tracing::info!(minutes, "TTS sleep timer armed");
            self.toast_info("TTS sleep timer", format!("Stopping in {minutes}m"));
        }
    }

    /// Stop TTS if the sleep timer deadline has elapsed.
    pub fn tts_check_sleep_timer(&mut self) -> bool {
        if self.tts.state.take_elapsed_sleep(self.clock.now()) {
            tracing::info!("TTS sleep timer elapsed; stopping playback");
            self.tts_stop();
            self.toast_info("TTS sleep timer", "Playback stopped");
            return true;
        }
        false
    }

    fn require_tts_enabled(&mut self) -> bool {
        if !self.config.raw.tts.enabled {
            tracing::debug!("TTS action ignored: TTS disabled in config");
            self.toast_warn("TTS disabled", "Set [tts] enabled = true in config.toml");
            return false;
        }
        true
    }

    /// Resume TTS from the active book's saved `tts_pos`, even if currently
    /// viewing a different page.
    pub fn tts_resume_saved(&mut self) {
        if !self.require_tts_enabled() {
            return;
        }
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.toast_warn("No document", "Open a document first");
            return;
        };
        let Some((saved_page, saved_idx)) = self.active_pane().overrides.tts_pos else {
            self.toast_info("No saved TTS position", "Start reading with SPC a a first");
            return;
        };
        let sentences = self.load_tts_sentences(buffer_id, saved_page);
        if sentences.is_empty() {
            self.toast_warn("No text layer", "Saved page has no speakable text");
            return;
        }
        let idx = (saved_idx as usize).min(sentences.len() - 1);
        self.tts.state.buffer_id = Some(buffer_id);
        self.tts.state.page_idx = saved_page;
        self.tts.state.sentence_idx = idx;
        self.tts.state.sentences = sentences;
        self.tts.state.one_shot = false;
        self.tts_start_current();
    }

    /// Export TTS audio for `"selection"`, `"page"` (default), or `"chapter"`
    /// to a mono 16-bit WAV file on a background thread.
    pub fn tts_export_audio(&mut self, scope: &str, out_path: Option<PathBuf>) {
        let Some(buffer_id) = self.active_pane().buffer_id else {
            self.toast_warn("No document", "Open a document first");
            return;
        };
        let scope_norm = scope.trim().to_ascii_lowercase();
        let (sentences, scope_label) = match scope_norm.as_str() {
            "selection" | "sel" => {
                let Some(sel) = self.active_selection() else {
                    self.toast_warn(
                        "No selection",
                        "Select text first to export selection audio",
                    );
                    return;
                };
                (
                    crate::tts::chunk_plain_text(sel.page, &sel.text),
                    "selection",
                )
            }
            "chapter" | "ch" => {
                let start_page = self.active_pane().active_page;
                let (page_count, toc_pages) = match self.buffers.get(buffer_id) {
                    Some(buf) => {
                        let pages: Vec<u32> = buf.toc.iter().map(|e| e.page_idx).collect();
                        (buf.page_count() as u32, pages)
                    }
                    None => return,
                };
                let end_page = toc_pages
                    .into_iter()
                    .filter(|&p| p > start_page)
                    .min()
                    .unwrap_or(page_count)
                    .min(start_page.saturating_add(40));
                let mut all = Vec::new();
                for p in start_page..end_page {
                    all.extend(self.load_tts_sentences(buffer_id, p));
                }
                (all, "chapter")
            }
            _ => {
                let page_idx = self.active_pane().active_page;
                (self.load_tts_sentences(buffer_id, page_idx), "page")
            }
        };
        if sentences.is_empty() {
            self.toast_warn(
                "Nothing to export",
                "No speakable text found for export scope",
            );
            return;
        }
        let dest = out_path.unwrap_or_else(|| {
            let title = self
                .buffers
                .get(buffer_id)
                .map(|b| b.title.as_str())
                .unwrap_or("leaf");
            let safe_title = crate::config::xdg::sanitize_filename_stem(title, 40);
            let ts = self.clock.unix_secs();
            self.xdg
                .data_dir
                .join("tts_exports")
                .join(format!("{safe_title}_{scope_label}_{ts}.wav"))
        });
        let voice = self.config.raw.tts.voice.clone();
        let speed = self.config.raw.tts.speed;
        let model_dir = self.tts_model_dir();
        let count = sentences.len();
        tracing::info!(scope = scope_label, sentences = count, dest = %dest.display(), voice = %voice, speed, "starting TTS audio export");
        self.toast_info(
            "Exporting TTS audio...",
            format!("{count} sentences → {}", dest.display()),
        );
        let tx = self.worker_events_tx.clone();
        self.spawn_background("leaf-tts-export", move || {
            let res = export_sentences_to_wav(&model_dir, &voice, speed, &sentences, &dest);
            let label = format!("TTS audio ({})", dest.display());
            let clipboard_text = res.is_ok().then(|| dest.display().to_string());
            crate::render::pool::send_event(
                &tx,
                crate::render::WorkerEvent::TaskFinished {
                    label,
                    dict_zip: None,
                    clipboard_text,
                    error: res.err(),
                },
            );
        });
    }

    /// Normalized line-union highlight rects for the spoken sentence on `page_key`.
    pub fn tts_highlight_rects(&self, page_key: &crate::buffer::PageKey) -> Vec<[f32; 4]> {
        if self.tts.state.playback == TtsPlaybackState::Stopped
            || self.tts.state.one_shot
            || self.tts.state.buffer_id != Some(page_key.version.buffer_id)
            || self.tts.state.page_idx != page_key.page
        {
            return Vec::new();
        }
        let Some(sentence) = self.tts.state.sentences.get(self.tts.state.sentence_idx) else {
            return Vec::new();
        };
        let Some(text) = self.caches.text_cache.peek(page_key) else {
            return Vec::new();
        };
        let (start, end) = (
            sentence.char_range.start.min(text.chars.len()),
            sentence.char_range.end.min(text.chars.len()),
        );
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

    fn tts_lookahead_spoken(&mut self, buffer_id: BufferId, max_count: usize) -> Vec<String> {
        let mut out = Vec::with_capacity(max_count);
        for next in self
            .tts
            .state
            .sentences
            .iter()
            .skip(self.tts.state.sentence_idx + 1)
        {
            if out.len() >= max_count {
                return out;
            }
            let spoken = crate::tts::normalize_spoken_text(&next.text);
            if !spoken.is_empty() {
                out.push(spoken);
            }
        }
        if self.tts.state.one_shot || out.len() >= max_count {
            return out;
        }
        let (page_count, next_chapter_page) = match self.buffers.get(buffer_id) {
            Some(buf) => {
                let cur = self.tts.state.page_idx;
                let ch = buf
                    .toc
                    .iter()
                    .map(|e| e.page_idx)
                    .filter(|&p| p > cur)
                    .min();
                (buf.page_count(), ch)
            }
            None => return out,
        };
        let mut next_page = self.tts.state.page_idx as usize + 1;
        while next_page < page_count && out.len() < max_count {
            if self.tts.state.stop_at_chapter_end
                && let Some(ch_page) = next_chapter_page
                && next_page as u32 >= ch_page
            {
                break;
            }
            let sents = self.load_tts_sentences(buffer_id, next_page as u32);
            for sent in sents {
                if out.len() >= max_count {
                    break;
                }
                let spoken = crate::tts::normalize_spoken_text(&sent.text);
                if !spoken.is_empty() {
                    out.push(spoken);
                }
            }
            next_page += 1;
        }
        out
    }

    fn tts_start_current(&mut self) {
        let Some(buffer_id) = self.tts.state.buffer_id else {
            return;
        };
        // Skip symbol-only/empty normalized sentences iteratively to avoid unbounded recursion.
        let (sentence, spoken_text) = loop {
            let Some(s) = self
                .tts
                .state
                .sentences
                .get(self.tts.state.sentence_idx)
                .cloned()
            else {
                self.tts_stop();
                return;
            };
            let spoken = crate::tts::normalize_spoken_text(&s.text);
            if !spoken.is_empty() {
                break (s, spoken);
            }
            if self.tts.state.sentence_idx + 1 < self.tts.state.sentences.len() {
                self.tts.state.sentence_idx += 1;
            } else {
                self.tts_stop();
                return;
            }
        };
        self.tts.state.seq = self.tts.state.seq.wrapping_add(1).max(1);
        let seq = self.tts.state.seq;
        self.tts.state.playback = TtsPlaybackState::Playing;
        let voice = self.config.raw.tts.voice.clone();
        let speed = self.config.raw.tts.speed;
        let model_dir = self.tts_model_dir();
        if !self.tts.state.one_shot && self.active_pane().buffer_id == Some(buffer_id) {
            self.active_pane_mut().overrides.tts_pos =
                Some((sentence.page_idx, self.tts.state.sentence_idx as u32));
            self.persist_pane_doc_state(self.active_slot);
        }
        if self.config.raw.tts.auto_scroll
            && self.active_pane().buffer_id == Some(buffer_id)
            && self.active_pane().active_page != sentence.page_idx
        {
            self.jump_to_page(self.active_slot, sentence.page_idx, 0.0, false);
        }
        self.tts.backend.set_volume(self.config.raw.tts.volume);
        self.tts
            .backend
            .set_pause_ms(crate::config::constants::TTS_PAUSE_MS);
        self.tts
            .backend
            .set_prefetch_cap(crate::config::constants::TTS_PREFETCH_SENTENCES);
        tracing::info!(?buffer_id, page = sentence.page_idx + 1, sentence_idx = self.tts.state.sentence_idx, seq, voice = %voice, speed, text_len = spoken_text.len(), "starting TTS sentence playback");
        self.tts
            .backend
            .start_sentence(seq, spoken_text, voice.clone(), speed, model_dir.clone());
        // Pre-synthesize lookahead sentences (including across page boundaries)
        // so playback stays seamless.
        for next_text in
            self.tts_lookahead_spoken(buffer_id, crate::config::constants::TTS_PREFETCH_SENTENCES)
        {
            self.tts
                .backend
                .prefetch_sentence(next_text, voice.clone(), model_dir.clone());
        }
    }

    /// Start reading from the visual cursor/selection (or page top), or toggle
    /// pause/resume when already active.
    pub fn tts_toggle(&mut self) {
        if !self.require_tts_enabled() {
            return;
        }
        match self.tts.state.playback {
            TtsPlaybackState::Playing => {
                tracing::debug!("TTS paused");
                self.tts.state.playback = TtsPlaybackState::Paused;
                self.tts.backend.set_paused(true);
            }
            TtsPlaybackState::Paused => {
                tracing::debug!("TTS resumed");
                self.tts.state.playback = TtsPlaybackState::Playing;
                if std::mem::take(&mut self.tts.state.pending_advance_on_resume) {
                    self.tts_step_sentence(true);
                } else {
                    self.tts.backend.set_paused(false);
                }
            }
            TtsPlaybackState::Stopped => {
                let Some(buffer_id) = self.active_pane().buffer_id else {
                    self.toast_warn("No document", "Open a document first");
                    return;
                };
                let (page_idx, start_char) = if let Some(v) = &self.sel_vis.visual
                    && v.buffer_id == buffer_id
                {
                    (v.cursor.page, Some(v.cursor.idx))
                } else if let Some(sel) = &self.sel_vis.selection
                    && sel.version.buffer_id == buffer_id
                {
                    let ((p, idx), _) = sel.ordered();
                    (p, Some(idx))
                } else {
                    (self.active_pane().active_page, None)
                };
                let sentences = self.load_tts_sentences(buffer_id, page_idx);
                if sentences.is_empty() {
                    self.toast_warn("No text layer", "Current page has no speakable text");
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
                self.tts.state.buffer_id = Some(buffer_id);
                self.tts.state.page_idx = page_idx;
                self.tts.state.sentence_idx = sentence_idx;
                self.tts.state.sentences = sentences;
                self.tts.state.one_shot = false;
                self.tts_start_current();
            }
        }
    }

    /// Read only the active selection aloud, stopping when done.
    pub fn tts_read_selection(&mut self) {
        if !self.require_tts_enabled() {
            return;
        }
        let Some(super::highlights::ActiveSelection {
            buffer_id,
            page: page_idx,
            text: selected,
            ..
        }) = self.active_selection()
        else {
            self.toast_warn("No selection", "Select text first to read it aloud");
            return;
        };
        let sentences = crate::tts::chunk_plain_text(page_idx, &selected);
        if sentences.is_empty() {
            return;
        }
        self.tts.state.buffer_id = Some(buffer_id);
        self.tts.state.page_idx = page_idx;
        self.tts.state.sentence_idx = 0;
        self.tts.state.sentences = sentences;
        self.tts.state.one_shot = true;
        self.exit_visual();
        self.sel_vis.selection = None;
        self.tts_start_current();
    }

    pub fn tts_stop(&mut self) {
        if self.tts.state.playback != TtsPlaybackState::Stopped {
            tracing::info!(seq = self.tts.state.seq, "TTS stopped");
            self.tts.state.playback = TtsPlaybackState::Stopped;
            self.tts.state.buffer_id = None;
            self.tts.state.sentences.clear();
            self.tts.state.sentence_idx = 0;
            self.tts.state.seq = self.tts.state.seq.wrapping_add(1);
            self.tts.backend.stop();
        }
    }

    pub(super) fn tts_stop_if_buffer(&mut self, buffer_id: BufferId) {
        if self.tts.state.buffer_id == Some(buffer_id) {
            self.tts_stop();
        }
    }

    /// Jump playback to the sentence containing `(page_idx, char_idx)` (click-to-jump
    /// follow-along while playing or paused).
    pub fn tts_jump_to_char(
        &mut self,
        buffer_id: BufferId,
        page_idx: u32,
        char_idx: usize,
    ) -> bool {
        if self.tts.state.playback == TtsPlaybackState::Stopped
            || self.tts.state.buffer_id != Some(buffer_id)
        {
            return false;
        }
        let sentences = if !self.tts.state.one_shot
            && self.tts.state.page_idx == page_idx
            && !self.tts.state.sentences.is_empty()
        {
            self.tts.state.sentences.clone()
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
        self.tts.state.page_idx = page_idx;
        self.tts.state.sentences = sentences;
        self.tts.state.sentence_idx = target_idx;
        self.tts.state.one_shot = false;
        self.tts_start_current();
        true
    }

    /// Skip forward or backward to the next/previous paragraph (`block_idx` change).
    pub fn tts_step_paragraph(&mut self, forward: bool) {
        if self.tts.state.playback == TtsPlaybackState::Stopped {
            return;
        }
        let Some(buffer_id) = self.tts.state.buffer_id else {
            self.tts_stop();
            return;
        };
        let cur_start = self
            .tts
            .state
            .sentences
            .get(self.tts.state.sentence_idx)
            .map(|s| s.char_range.start);
        let text_arc = self.ensure_page_text_arc(buffer_id, self.tts.state.page_idx);
        let cur_block = cur_start.and_then(|start| {
            text_arc
                .as_ref()
                .and_then(|t| t.chars.get(start).map(|c| c.block_idx))
        });
        if let (Some(cur_block), Some(text)) = (cur_block, text_arc) {
            if forward {
                if let Some(next_idx) =
                    ((self.tts.state.sentence_idx + 1)..self.tts.state.sentences.len()).find(|&i| {
                        text.chars
                            .get(self.tts.state.sentences[i].char_range.start)
                            .is_some_and(|c| c.block_idx != cur_block)
                    })
                {
                    self.tts.state.sentence_idx = next_idx;
                    self.tts_start_current();
                    return;
                }
            } else if let Some(prev_idx) = (0..self.tts.state.sentence_idx).rev().find(|&i| {
                text.chars
                    .get(self.tts.state.sentences[i].char_range.start)
                    .is_some_and(|c| c.block_idx != cur_block)
            }) {
                // Land on the first sentence of that previous paragraph.
                let target_block =
                    text.chars[self.tts.state.sentences[prev_idx].char_range.start].block_idx;
                let para_start = (0..=prev_idx)
                    .rev()
                    .take_while(|&i| {
                        text.chars
                            .get(self.tts.state.sentences[i].char_range.start)
                            .is_some_and(|c| c.block_idx == target_block)
                    })
                    .last()
                    .unwrap_or(prev_idx);
                self.tts.state.sentence_idx = para_start;
                self.tts_start_current();
                return;
            }
        }
        // No more paragraphs on this page: advance/retreat to the next/prev page.
        self.tts_step_sentence(forward);
    }

    pub fn tts_step_sentence(&mut self, forward: bool) {
        if self.tts.state.playback == TtsPlaybackState::Stopped {
            return;
        }
        let Some(buffer_id) = self.tts.state.buffer_id else {
            self.tts_stop();
            return;
        };
        if forward {
            if self.tts.state.sentence_idx + 1 < self.tts.state.sentences.len() {
                self.tts.state.sentence_idx += 1;
                self.tts_start_current();
                return;
            }
            if self.tts.state.one_shot {
                self.tts_stop();
                return;
            }
            let (page_count, next_chapter_page) = match self.buffers.get(buffer_id) {
                Some(buf) => {
                    let cur = self.tts.state.page_idx;
                    let ch = buf
                        .toc
                        .iter()
                        .map(|e| e.page_idx)
                        .filter(|&p| p > cur)
                        .min();
                    (buf.page_count(), ch)
                }
                None => {
                    self.tts_stop();
                    return;
                }
            };
            let mut next_page = self.tts.state.page_idx as usize + 1;
            while next_page < page_count {
                if self.tts.state.stop_at_chapter_end
                    && let Some(ch_page) = next_chapter_page
                    && next_page as u32 >= ch_page
                {
                    self.tts_stop();
                    self.toast_info("TTS stopped", "Reached end of chapter");
                    return;
                }
                let sents = self.load_tts_sentences(buffer_id, next_page as u32);
                if !sents.is_empty() {
                    self.tts.state.page_idx = next_page as u32;
                    self.tts.state.sentences = sents;
                    self.tts.state.sentence_idx = 0;
                    self.tts_start_current();
                    return;
                }
                next_page += 1;
            }
            self.tts_stop();
        } else {
            if self.tts.state.sentence_idx > 0 {
                self.tts.state.sentence_idx -= 1;
                self.tts_start_current();
                return;
            }
            if self.tts.state.one_shot {
                return;
            }
            let mut prev_page = self.tts.state.page_idx as isize - 1;
            while prev_page >= 0 {
                let sents = self.load_tts_sentences(buffer_id, prev_page as u32);
                if !sents.is_empty() {
                    self.tts.state.page_idx = prev_page as u32;
                    self.tts.state.sentence_idx = sents.len() - 1;
                    self.tts.state.sentences = sents;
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
        self.toast_info("TTS speed", format!("{clamped:.1}x"));
        if self.tts.state.playback == TtsPlaybackState::Playing {
            self.tts_start_current();
        }
    }

    pub fn tts_adjust_volume(&mut self, delta: f32) {
        let next = ((self.config.raw.tts.volume + delta) * 10.0).round() / 10.0;
        let clamped = next.clamp(0.0, 2.0);
        self.config.raw.tts.volume = clamped;
        self.tts.backend.set_volume(clamped);
        self.toast_info(
            "TTS volume",
            format!("{}%", (clamped * 100.0).round() as u32),
        );
    }

    pub(super) fn tts_set_voice(&mut self, voice: String) {
        self.config.raw.tts.voice = voice.clone();
        self.toast_info("TTS voice", voice);
        if self.tts.state.playback == TtsPlaybackState::Playing {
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
                if seq == self.tts.state.seq {
                    tracing::debug!(
                        seq,
                        page = page_idx + 1,
                        sentence_idx,
                        "TTS sentence started"
                    );
                    self.tts.state.page_idx = page_idx;
                    self.tts.state.sentence_idx = sentence_idx;
                    self.tts.state.playback = TtsPlaybackState::Playing;
                } else {
                    tracing::debug!(
                        seq,
                        current_seq = self.tts.state.seq,
                        "dropping stale TTS SentenceStarted event"
                    );
                }
            }
            TtsEvent::SentenceFinished { seq } => {
                if seq == self.tts.state.seq && self.tts.state.playback == TtsPlaybackState::Playing
                {
                    tracing::trace!(seq, "TTS sentence finished");
                    if self.tts_check_sleep_timer() {
                        return;
                    }
                    self.tts_step_sentence(true);
                } else if seq == self.tts.state.seq
                    && self.tts.state.playback == TtsPlaybackState::Paused
                {
                    // Sentence finished while paused; advance immediately on resume.
                    self.tts.state.pending_advance_on_resume = true;
                } else {
                    tracing::debug!(seq, current_seq = self.tts.state.seq, state = ?self.tts.state.playback, "dropping stale TTS SentenceFinished event");
                }
            }
            TtsEvent::Error { seq, message } => {
                if seq == self.tts.state.seq {
                    tracing::error!(seq, error = %message, "TTS playback error");
                    self.tts_stop();
                    self.toast_error("TTS failed", message);
                } else {
                    tracing::debug!(seq, current_seq = self.tts.state.seq, error = %message, "dropping stale TTS Error event");
                }
            }
        }
    }
}

#[cfg(feature = "tts")]
fn export_sentences_to_wav(
    model_dir: &Path,
    voice: &str,
    speed: f32,
    sentences: &[TtsSentence],
    dest: &Path,
) -> std::result::Result<(), String> {
    use std::sync::atomic::AtomicU64;

    let mut all_pcm: Vec<f32> = Vec::new();
    let mut sample_rate: u32 = crate::tts::POCKET_TTS_SAMPLE_RATE;
    let gap_samples =
        |sr: u32| ((sr as u64 * crate::config::constants::TTS_PAUSE_MS) / 1000) as usize;

    let mut model = crate::tts::pocket_onnx::load_model(model_dir).map_err(|e| e.to_string())?;
    let active = AtomicU64::new(1);
    for (idx, sent) in sentences.iter().enumerate() {
        let spoken = crate::tts::normalize_spoken_text(&sent.text);
        if spoken.is_empty() {
            continue;
        }
        let (pcm, sr) = model.synthesize(&spoken, voice, &active, 1)?;
        sample_rate = sr;
        let stretched = if (speed - 1.0).abs() > 0.01 {
            crate::tts::wsola::time_stretch_mono(&pcm, sr, speed)
        } else {
            pcm
        };
        if idx > 0 && !all_pcm.is_empty() {
            all_pcm.resize(all_pcm.len() + gap_samples(sr), 0.0);
        }
        all_pcm.extend_from_slice(&stretched);
    }

    if all_pcm.is_empty() {
        return Err("synthesized audio was empty".to_owned());
    }
    crate::tts::wav::write_mono_wav_16bit(dest, &all_pcm, sample_rate)
        .map_err(|e| format!("failed to write {}: {e}", dest.display()))
}

#[cfg(not(feature = "tts"))]
fn export_sentences_to_wav(
    _model_dir: &Path,
    _voice: &str,
    _speed: f32,
    _sentences: &[TtsSentence],
    _dest: &Path,
) -> std::result::Result<(), String> {
    Err("TTS feature is disabled in this build".to_owned())
}
