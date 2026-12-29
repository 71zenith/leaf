use std::path::PathBuf;
use std::sync::Arc;

use futures::channel::mpsc::Sender;

use super::cache::TileId;
use super::pool::OpenFailure;
use crate::buffer::{
    BufferId, BufferVersion, DocumentMetadataSnapshot, PageLink, PageSizePt, ReloadEpoch,
};
use crate::dict::ImportedDictSummary;
use crate::library::CalibreBookRecord;
use crate::pane::{PaneId, SplitSlot};
use crate::search::SearchHit;
use crate::text::PageTextData;

/// Spawn a named background thread, logging any spawn failure instead of panicking.
pub(crate) fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(err) = std::thread::Builder::new().name(name.to_owned()).spawn(f) {
        tracing::error!(thread = name, %err, "failed to spawn background thread");
    }
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    TileRendered {
        pane_id: PaneId,
        tile_id: TileId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    },
    PageMeasured {
        buffer_id: BufferId,
        generation: u32,
        reload_epoch: ReloadEpoch,
        page_idx: usize,
        size: PageSizePt,
    },
    RenderFailed {
        pane_id: PaneId,
        tile_id: TileId,
        error: String,
    },
    SearchProgress {
        buffer_id: BufferId,
        search_gen: u64,
        reload_epoch: ReloadEpoch,
        scanned_pages: u32,
        total_pages: u32,
        new_hits: Vec<SearchHit>,
        done: bool,
    },
    FileChangedOnDisk(PathBuf),
    /// SIGINT/SIGTERM seen by the signal watcher: flush state and exit through
    /// the normal path.
    SignalQuit,
    /// Off-thread region rasterization for image copy finished; the engine
    /// re-validates `version` against the pane's current buffer.
    ImageCopied {
        pane_id: PaneId,
        version: BufferVersion,
        result: Result<(std::sync::Arc<[u8]>, u32, u32), String>,
    },
    ReloadVerified {
        buffer_id: BufferId,
        generation: u32,
        expected_epoch: ReloadEpoch,
        seq: u64,
        snapshot: DocumentMetadataSnapshot,
    },
    DocumentOpened {
        slot: SplitSlot,
        pane_id: PaneId,
        path: PathBuf,
        request_seq: u64,
        result: std::result::Result<DocumentMetadataSnapshot, OpenFailure>,
    },
    PipeFinished {
        seq: u64,
        name: String,
        title: String,
        output_mode: String,
        source_page: u32,
        stdout_text: Option<String>,
        error_msg: Option<String>,
        temp_crop: Option<PathBuf>,
    },
    LibraryLoaded {
        pane_id: PaneId,
        seq: u64,
        calibre_books: Vec<CalibreBookRecord>,
        error: Option<String>,
    },
    CoverReady {
        generation: u64,
        item_key: String,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    },
    Tts(crate::tts::TtsEvent),
    TaskFinished {
        label: String,
        dict_zip: Option<PathBuf>,
        clipboard_text: Option<String>,
        error: Option<String>,
    },
    RemoteDocumentReady {
        url: String,
        path: PathBuf,
        slot: SplitSlot,
        error: Option<String>,
    },
    CoverFailed {
        generation: u64,
        item_key: String,
    },
    DictImportFinished {
        results: Vec<std::result::Result<ImportedDictSummary, String>>,
    },
    DictUpdated {
        title: String,
        message: String,
        error: Option<String>,
    },
    RegionCropReady {
        pipe_name: Option<String>,
        output_override: Option<String>,
        source_page: u32,
        result: std::result::Result<PathBuf, String>,
    },
    /// Off-thread text + links from Worker 0's open EPUB handle, sent right after a
    /// visible tile renders so hover/visual/TTS never lay out the EPUB on the main thread.
    PageMetadataReady {
        version: BufferVersion,
        page_idx: u32,
        text: Option<PageTextData>,
        links: Option<Vec<PageLink>>,
        images: Option<Vec<[f32; 4]>>,
    },
}

// Worker→UI channel capacity comes from `[render] completion_capacity` (see `send_event`).

/// Send one worker event, retrying for capacity (~5s) but never parking forever:
/// shutdown joins depend on workers progressing, and a disconnected receiver
/// fails fast. A dropped event self-heals; a hung quit does not.
pub fn send_event(tx: &Sender<WorkerEvent>, event: WorkerEvent) -> bool {
    let mut tx = tx.clone();
    let mut event = event;
    for _ in 0..1000 {
        match tx.try_send(event) {
            Ok(()) => return true,
            Err(e) if e.is_disconnected() => {
                tracing::debug!("worker event channel disconnected; dropping event");
                return false;
            }
            Err(e) => {
                event = e.into_inner();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    tracing::warn!("worker event channel full for ~5s; dropping event");
    false
}

/// Single-attempt send for main-thread producers (pipe error paths):
/// the UI thread must never block waiting for its own channel.
pub fn try_send_event(tx: &Sender<WorkerEvent>, event: WorkerEvent) {
    let mut tx = tx.clone();
    if tx.try_send(event).is_err() {
        tracing::warn!("worker event channel full/disconnected; dropping event (main-thread send)");
    }
}
