//! The engine's tile-request seam: three calls, two implementations.
//!
//! `WorkerMailbox` forwards to the live render mailbox; a test passes
//! `RecordingMailbox` and inspects what the engine asked to render
//! without starting a worker pool.

use std::sync::{Arc, Mutex};

use crate::pane::PaneId;

use super::mailbox::{RenderMailbox, RenderPageJob};

pub trait TileRequests: Send + Sync {
    fn set_pane_requests(
        &self,
        pane_id: PaneId,
        visible: Vec<RenderPageJob>,
        prefetch: Vec<RenderPageJob>,
    );
    fn clear_pane(&self, pane_id: PaneId);
    fn enqueue_single_visible(&self, job: RenderPageJob);
}

#[derive(Debug, Clone)]
pub struct WorkerMailbox {
    mailbox: Arc<RenderMailbox>,
}

impl WorkerMailbox {
    pub fn new(mailbox: Arc<RenderMailbox>) -> Self {
        Self { mailbox }
    }
}

impl TileRequests for WorkerMailbox {
    fn set_pane_requests(
        &self,
        pane_id: PaneId,
        visible: Vec<RenderPageJob>,
        prefetch: Vec<RenderPageJob>,
    ) {
        tracing::trace!(
            pane_id = ?pane_id,
            visible = visible.len(),
            prefetch = prefetch.len(),
            "mailbox set_pane_requests"
        );
        self.mailbox.set_pane_requests(pane_id, visible, prefetch);
    }

    fn clear_pane(&self, pane_id: PaneId) {
        tracing::trace!(pane_id = ?pane_id, "mailbox clear_pane");
        self.mailbox.clear_pane(pane_id);
    }

    fn enqueue_single_visible(&self, job: RenderPageJob) {
        tracing::trace!(
            pane_id = ?job.pane_id,
            buffer_id = ?job.tile_id.buffer_id,
            page = job.tile_id.page_idx,
            zoom_bucket = job.tile_id.zoom_bucket,
            target_w = job.target_w,
            target_h = job.target_h,
            "mailbox enqueue_single_visible"
        );
        self.mailbox.enqueue_single_visible(job);
    }
}

#[derive(Debug, Clone)]
pub enum TileRequest {
    SetPane {
        pane_id: PaneId,
        visible: Vec<RenderPageJob>,
        prefetch: Vec<RenderPageJob>,
    },
    ClearPane(PaneId),
    SingleVisible(RenderPageJob),
}

#[derive(Debug, Default)]
pub struct RecordingMailbox {
    requests: Mutex<Vec<TileRequest>>,
}

impl RecordingMailbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn requests(&self) -> Vec<TileRequest> {
        self.requests
            .lock()
            .expect("recording mailbox lock poisoned")
            .clone()
    }

    pub fn take_requests(&self) -> Vec<TileRequest> {
        std::mem::take(
            &mut *self
                .requests
                .lock()
                .expect("recording mailbox lock poisoned"),
        )
    }

    fn record(&self, request: TileRequest) {
        self.requests
            .lock()
            .expect("recording mailbox lock poisoned")
            .push(request);
    }
}

impl TileRequests for RecordingMailbox {
    fn set_pane_requests(
        &self,
        pane_id: PaneId,
        visible: Vec<RenderPageJob>,
        prefetch: Vec<RenderPageJob>,
    ) {
        self.record(TileRequest::SetPane {
            pane_id,
            visible,
            prefetch,
        });
    }

    fn clear_pane(&self, pane_id: PaneId) {
        self.record(TileRequest::ClearPane(pane_id));
    }

    fn enqueue_single_visible(&self, job: RenderPageJob) {
        self.record(TileRequest::SingleVisible(job));
    }
}
