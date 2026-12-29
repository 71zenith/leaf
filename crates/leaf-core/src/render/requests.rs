//! The engine's worker-job seam: two implementations (`WorkerMailbox` and `RecordingMailbox`).
//!
//! `WorkerMailbox` forwards to the live render mailbox; a test passes
//! `RecordingMailbox` and inspects what the engine asked the worker pool to do
//! without starting a worker pool.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::buffer::{BufferId, ReloadEpoch};
use crate::pane::PaneId;

use super::mailbox::{
    MeasurePageJob, OpenDocumentJob, RenderCoverJob, RenderMailbox, RenderPageJob,
    SearchDocumentJob, VerifyReloadJob,
};

pub trait TileRequests: Send + Sync {
    fn set_pane_requests(
        &self,
        pane_id: PaneId,
        visible: Vec<RenderPageJob>,
        prefetch: Vec<RenderPageJob>,
    );
    fn clear_pane(&self, pane_id: PaneId);
    fn enqueue_single_visible(&self, job: RenderPageJob);
    fn enqueue_measure_jobs(&self, _jobs: Vec<MeasurePageJob>) {}
    fn enqueue_search(&self, _job: SearchDocumentJob) {}
    fn enqueue_verify_reload(&self, _job: VerifyReloadJob) {}
    fn enqueue_open_document(&self, _job: OpenDocumentJob) {}
    fn replace_cover_jobs(
        &self,
        _keep_keys: &HashSet<String>,
        _jobs: Vec<RenderCoverJob>,
    ) -> Vec<String> {
        Vec::new()
    }
    fn set_buffer_epoch(&self, _buffer_id: BufferId, _epoch: ReloadEpoch) {}
    fn remove_buffer(&self, _buffer_id: BufferId) {}
    fn has_newer_reload(&self, _buffer_id: BufferId, _seq: u64) -> bool {
        false
    }
    fn finish_reload(&self, _buffer_id: BufferId, _seq: u64) {}
    fn spawn_background(&self, name: &'static str, job: Box<dyn FnOnce() + Send + 'static>) {
        super::pool::spawn_named(name, job);
    }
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

    fn enqueue_measure_jobs(&self, jobs: Vec<MeasurePageJob>) {
        self.mailbox.enqueue_measure_jobs(jobs);
    }

    fn enqueue_search(&self, job: SearchDocumentJob) {
        self.mailbox.enqueue_search_job(job);
    }

    fn enqueue_verify_reload(&self, job: VerifyReloadJob) {
        self.mailbox.enqueue_verify_reload(job);
    }

    fn enqueue_open_document(&self, job: OpenDocumentJob) {
        self.mailbox.enqueue_open_document(job);
    }

    fn replace_cover_jobs(
        &self,
        keep_keys: &HashSet<String>,
        jobs: Vec<RenderCoverJob>,
    ) -> Vec<String> {
        self.mailbox.replace_cover_jobs(keep_keys, jobs)
    }

    fn set_buffer_epoch(&self, buffer_id: BufferId, epoch: ReloadEpoch) {
        self.mailbox.set_buffer_epoch(buffer_id, epoch);
    }

    fn remove_buffer(&self, buffer_id: BufferId) {
        self.mailbox.remove_buffer(buffer_id);
    }

    fn has_newer_reload(&self, buffer_id: BufferId, seq: u64) -> bool {
        self.mailbox.has_newer_reload(buffer_id, seq)
    }

    fn finish_reload(&self, buffer_id: BufferId, seq: u64) {
        self.mailbox.finish_reload(buffer_id, seq);
    }

    fn spawn_background(&self, name: &'static str, job: Box<dyn FnOnce() + Send + 'static>) {
        super::pool::spawn_named(name, job);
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
    MeasureJobs(Vec<MeasurePageJob>),
    Search(SearchDocumentJob),
    VerifyReload(VerifyReloadJob),
    OpenDocument(OpenDocumentJob),
    ReplaceCoverJobs(Vec<RenderCoverJob>),
    SetBufferEpoch(BufferId, ReloadEpoch),
    RemoveBuffer(BufferId),
    BackgroundTask(&'static str),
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

    fn enqueue_measure_jobs(&self, jobs: Vec<MeasurePageJob>) {
        self.record(TileRequest::MeasureJobs(jobs));
    }

    fn enqueue_search(&self, job: SearchDocumentJob) {
        self.record(TileRequest::Search(job));
    }

    fn enqueue_verify_reload(&self, job: VerifyReloadJob) {
        self.record(TileRequest::VerifyReload(job));
    }

    fn enqueue_open_document(&self, job: OpenDocumentJob) {
        self.record(TileRequest::OpenDocument(job));
    }

    fn replace_cover_jobs(
        &self,
        _keep_keys: &HashSet<String>,
        jobs: Vec<RenderCoverJob>,
    ) -> Vec<String> {
        self.record(TileRequest::ReplaceCoverJobs(jobs));
        Vec::new()
    }

    fn set_buffer_epoch(&self, buffer_id: BufferId, epoch: ReloadEpoch) {
        self.record(TileRequest::SetBufferEpoch(buffer_id, epoch));
    }

    fn remove_buffer(&self, buffer_id: BufferId) {
        self.record(TileRequest::RemoveBuffer(buffer_id));
    }

    fn spawn_background(&self, name: &'static str, _job: Box<dyn FnOnce() + Send + 'static>) {
        self.record(TileRequest::BackgroundTask(name));
    }
}
