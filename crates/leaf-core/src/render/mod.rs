pub mod cache;
pub mod events;
pub mod mailbox;
pub mod pool;
pub mod requests;

pub use cache::{CachedTile, LruCache, TileAcceptance, TileCache, TileId};
pub use mailbox::{
    MeasurePageJob, OpenDocumentJob, RenderCoverJob, RenderMailbox, RenderPageJob, RenderPriority,
    SearchDocumentJob, VerifyReloadJob, WorkerJob,
};
pub use pool::{OpenFailure, WorkerEvent, WorkerPool};
pub use requests::{RecordingMailbox, TileRequest, TileRequests, WorkerMailbox};

/// Clamp rendered pixel dimensions so `max(w, h) <= max_texture_edge` (2560..=3072px)
/// while preserving aspect ratio.
pub fn clamp_raster_dimensions(
    page_w_pt: f32,
    page_h_pt: f32,
    logical_scale: f32,
    scale_factor: f32,
    max_texture_edge: u32,
) -> (u32, u32) {
    let cap = max_texture_edge.clamp(2560, 3072) as f32;
    let eff_scale = crate::pane::layout::effective_raster_scale(logical_scale, scale_factor);
    let mut w = (page_w_pt * eff_scale).round().max(1.0);
    let mut h = (page_h_pt * eff_scale).round().max(1.0);
    let max_dim = w.max(h);
    if max_dim > cap {
        let shrink = cap / max_dim;
        w = (w * shrink).floor().max(1.0);
        h = (h * shrink).floor().max(1.0);
    }
    (w as u32, h as u32)
}
