use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use mupdf::pdf::PdfDocument;
use mupdf::{
    Colorspace, Context, Cookie, DestinationKind, Device, DisplayList, Document, Image,
    ImageFormat, Matrix, NativeDevice, Outline, Pixmap,
};

use crate::buffer::cbz::{CbzIndex, build_cbz_page_remap, remap_page_index};
use crate::buffer::fonts::{EpubFontScope, init_mupdf_font_loader};
use crate::buffer::passwords::PasswordStore;
use crate::config::EpubConfig;
use crate::error::{LeafError, Result};

/// `fz_user_css` lives in MuPDF's shared `fz_style_context`. Guard CSS setup +
/// `Document::layout` across worker threads with a single mutex.
static EPUB_LAYOUT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocFormat {
    Pdf,
    Epub,
    Cbz,
}

impl DocFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            DocFormat::Pdf => "PDF",
            DocFormat::Epub => "EPUB",
            DocFormat::Cbz => "CBZ",
        }
    }

    pub fn detect(path: &Path) -> Result<Self> {
        // Sniff content before extension: a reload can overwrite a file without renaming it.
        match std::fs::File::open(path) {
            Ok(mut f) => {
                use std::io::Read;
                let mut head = [0u8; 1024];
                let mut n = 0usize;
                while n < head.len() {
                    match f.read(&mut head[n..]) {
                        Ok(0) => break,
                        Err(err) => {
                            tracing::debug!(path = %path.display(), %err, "format sniff read failed; falling back to extension");
                            break;
                        }
                        Ok(k) => n += k,
                    }
                }
                let head = &head[..n];
                if head.starts_with(&[0x50, 0x4b, 0x03, 0x04]) {
                    // O(1) spec-EPUB check: the first local header stores "mimetype"
                    // uncompressed, so its 20-byte payload sits at 38 + extra_len.
                    if head.len() >= 58
                        && head[8..10] == [0, 0]
                        && u16::from_le_bytes([head[26], head[27]]) == 8
                        && &head[30..38] == b"mimetype"
                    {
                        let extra_len = u16::from_le_bytes([head[28], head[29]]) as usize;
                        let payload_start = 38 + extra_len;
                        if head
                            .get(payload_start..payload_start + 20)
                            .is_some_and(|p| p == b"application/epub+zip")
                        {
                            tracing::trace!(path = %path.display(), format = "EPUB", "detected format from magic mimetype");
                            return Ok(DocFormat::Epub);
                        }
                    }
                    // Non-spec EPUBs skip the leading mimetype: distinguish from CBZ by container.xml.
                    use std::io::{BufReader, Seek, SeekFrom};
                    let is_epub = f
                        .seek(SeekFrom::Start(0))
                        .map_err(|err| tracing::debug!(path = %path.display(), %err, "seek failed during format sniff; assuming CBZ"))
                        .ok()
                        .and_then(|_| {
                            zip::ZipArchive::new(BufReader::new(f))
                                .map_err(|err| tracing::debug!(path = %path.display(), %err, "zip open failed during format sniff; assuming CBZ"))
                                .ok()
                        })
                        .is_some_and(|mut a| a.by_name("META-INF/container.xml").is_ok());
                    let detected = if is_epub {
                        DocFormat::Epub
                    } else {
                        DocFormat::Cbz
                    };
                    tracing::trace!(path = %path.display(), format = detected.as_str(), "detected zip format");
                    return Ok(detected);
                }
                // MuPDF tolerates junk before %PDF-, so scan the whole sniff window for the header.
                if head.windows(5).any(|w| w == b"%PDF-") {
                    tracing::trace!(path = %path.display(), format = "PDF", "detected format from magic header");
                    return Ok(DocFormat::Pdf);
                }
            }
            Err(err) => {
                tracing::debug!(path = %path.display(), %err, "failed to open file for format sniff; falling back to extension");
            }
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let detected = match ext.as_str() {
            "pdf" => Ok(DocFormat::Pdf),
            "epub" => Ok(DocFormat::Epub),
            "cbz" => Ok(DocFormat::Cbz),
            _ => Err(LeafError::UnsupportedDocument(format!(
                "Unsupported file extension '.{ext}' (supported: pdf, epub, cbz)"
            ))),
        };
        match &detected {
            Ok(fmt) => {
                tracing::debug!(path = %path.display(), ext = %ext, format = fmt.as_str(), "detected format from extension fallback");
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), ext = %ext, %err, "unsupported document format");
            }
        }
        detected
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSizePt {
    pub width: f32,
    pub height: f32,
    pub measured: bool,
}

impl Default for PageSizePt {
    fn default() -> Self {
        Self {
            width: 595.0,
            height: 842.0,
            measured: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TocEntry {
    pub title: String,
    pub depth: usize,
    pub page_idx: u32,
    pub norm_y: f32,
}

/// `(value - origin) / extent` clamped to `0.0..=1.0`; extent floored at 1.0.
pub(crate) fn normalized_clamped(value: f32, origin: f32, extent: f32) -> f32 {
    ((value - origin) / extent.max(1.0)).clamp(0.0, 1.0)
}

#[derive(Debug, Clone)]
pub struct DocumentMetadataSnapshot {
    pub format: DocFormat,
    pub title: String,
    pub page_sizes: Vec<PageSizePt>,
    pub page_labels: Vec<Option<String>>,
    pub toc: Vec<TocEntry>,
    pub cbz_remap: Option<Vec<usize>>,
}

fn authenticate_document(
    mut document: Document,
    path: &Path,
    password: Option<&str>,
    passwords: &PasswordStore,
) -> Result<Document> {
    if document.needs_password()? {
        let candidate = password
            .map(str::to_owned)
            .or_else(|| passwords.get(path))
            .ok_or(LeafError::PasswordRequired)?;
        if !document.authenticate(&candidate)? {
            return Err(LeafError::IncorrectPassword);
        }
    }
    Ok(document)
}

/// Open a raw `!Send` `mupdf::Document`, applying EPUB User CSS and fixed-page
/// layout under `EPUB_LAYOUT_LOCK` when `format == DocFormat::Epub`.
pub fn open_doc_with_epub_config(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    passwords: &PasswordStore,
) -> Result<Document> {
    open_doc_with_password(path, format, epub_cfg, None, passwords)
}

/// Like `open_doc_with_epub_config`, trying `password` before the cached one so
/// a password prompt can verify a candidate without mutating the cache.
pub(crate) fn open_doc_with_password(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    password: Option<&str>,
    passwords: &PasswordStore,
) -> Result<Document> {
    init_mupdf_font_loader();
    tracing::debug!(path = %path.display(), format = format.as_str(), has_explicit_password = password.is_some(), "opening MuPDF document");
    if format == DocFormat::Epub {
        let _epub_font_scope = EpubFontScope::enter();
        let css = epub_cfg.build_user_css();
        // Hold `EPUB_LAYOUT_LOCK` across CSS check, Document::open, AND Document::layout
        // so concurrent callers never interleave global MuPDF `fz_user_css` state.
        let _guard = EPUB_LAYOUT_LOCK.lock().expect("EPUB layout lock poisoned");
        // fz_user_css is process-global, so a per-thread "already applied" cache is
        // unsound: re-apply on every EPUB open.
        {
            let mut ctx = Context::get();
            ctx.set_use_document_css(true);
            ctx.set_user_css(&css)?;
        }
        let mut document = authenticate_document(Document::open(path)?, path, password, passwords)?;
        let width = if epub_cfg.page_width.is_finite() {
            epub_cfg.page_width.clamp(100.0, 10_000.0)
        } else {
            480.0
        };
        let height = if epub_cfg.page_height.is_finite() {
            epub_cfg.page_height.clamp(100.0, 10_000.0)
        } else {
            680.0
        };
        let font_size = if epub_cfg.font_size.is_finite() {
            epub_cfg.font_size.clamp(4.0, 200.0)
        } else {
            12.0
        };
        document.layout(width, height, font_size)?;
        tracing::debug!(path = %path.display(), width, height, font_size, "laid out EPUB document");
        Ok(document)
    } else {
        authenticate_document(Document::open(path)?, path, password, passwords)
    }
}

/// Open and inspect a document on the calling thread, returning pure Send metadata
/// plus the thread-local `!Send` `mupdf::Document` handle.
pub fn open_mupdf_document(
    path: &Path,
    epub_cfg: &EpubConfig,
    passwords: &PasswordStore,
) -> Result<(Document, DocumentMetadataSnapshot)> {
    open_detected_document(path, epub_cfg, None, passwords)
}

/// Open and inspect a document while verifying an explicit password candidate.
pub(crate) fn open_mupdf_document_with_password(
    path: &Path,
    epub_cfg: &EpubConfig,
    password: &str,
    passwords: &PasswordStore,
) -> Result<(Document, DocumentMetadataSnapshot)> {
    open_detected_document(path, epub_cfg, Some(password), passwords)
}

fn open_detected_document(
    path: &Path,
    epub_cfg: &EpubConfig,
    password: Option<&str>,
    passwords: &PasswordStore,
) -> Result<(Document, DocumentMetadataSnapshot)> {
    if !path.exists() {
        return Err(LeafError::FileNotFound(path.to_path_buf()));
    }
    let format = DocFormat::detect(path)?;
    open_mupdf_document_with_format(path, format, epub_cfg, password, passwords)
}

/// Like `open_mupdf_document`, skipping redundant `DocFormat::detect` when the
/// caller has already sniffed the format (e.g. `OpenDocumentJob`).
pub(crate) fn open_mupdf_document_with_format(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    password: Option<&str>,
    passwords: &PasswordStore,
) -> Result<(Document, DocumentMetadataSnapshot)> {
    if !path.exists() {
        return Err(LeafError::FileNotFound(path.to_path_buf()));
    }

    let cbz_index: Option<CbzIndex> = if format == DocFormat::Cbz {
        Some(build_cbz_page_remap(path)?)
    } else {
        None
    };

    let document = open_doc_with_password(path, format, epub_cfg, password, passwords)?;

    let mupdf_count = document.page_count()?.max(0) as usize;
    if mupdf_count == 0 {
        return Err(LeafError::UnsupportedDocument(format!(
            "Document has 0 pages: {}",
            path.display()
        )));
    }
    const MAX_DOCUMENT_PAGES: usize = 1_000_000;
    if mupdf_count > MAX_DOCUMENT_PAGES {
        return Err(LeafError::UnsupportedDocument(format!(
            "Document exceeds max supported pages ({mupdf_count} > {MAX_DOCUMENT_PAGES}): {}",
            path.display()
        )));
    }

    let mut title = document
        .metadata(mupdf::MetadataName::Title)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if title.is_empty() {
        title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Untitled")
            .to_owned();
    }

    let (page_count, cbz_remap) = match cbz_index {
        Some(idx) => {
            let remap: Vec<usize> = idx
                .page_remap
                .into_iter()
                .filter(|&mupdf_page_idx| mupdf_page_idx < mupdf_count)
                .collect();
            if remap.is_empty() {
                return Err(LeafError::UnsupportedDocument(format!(
                    "No valid comic pages in {}",
                    path.display()
                )));
            }
            (remap.len(), Some(remap))
        }
        None => (mupdf_count, None),
    };

    let mut page_sizes = Vec::with_capacity(page_count);
    let mut page_labels = vec![None; page_count];

    match format {
        DocFormat::Epub => {
            let fixed = PageSizePt {
                width: epub_cfg.page_width.max(100.0),
                height: epub_cfg.page_height.max(100.0),
                measured: true,
            };
            page_sizes.resize(page_count, fixed);
        }
        DocFormat::Pdf => {
            // Only the first spread is measured eagerly; the rest fill in
            // lazily via MeasurePage jobs as they enter the viewport.
            let eager = page_count.min(16);
            let mut fallback = PageSizePt::default();
            for i in 0..eager {
                // One corrupt early page must not make the PDF unopenable: fall back
                // to the default size and retry lazily as a measure job.
                let size = match measure_loaded_page_size(&document, i) {
                    Ok(size) => size,
                    Err(err) if i == 0 => {
                        tracing::warn!(path = %path.display(), page = i, %err, "failed to measure first page; using default size");
                        PageSizePt::default()
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), page = i, %err, "failed to measure early page; deferring lazily");
                        page_sizes.push(PageSizePt {
                            measured: false,
                            ..fallback
                        });
                        continue;
                    }
                };
                if i == 0 {
                    fallback = PageSizePt {
                        measured: false,
                        ..size
                    };
                }
                page_sizes.push(size);
            }
            if page_count > eager {
                page_sizes.resize(page_count, fallback);
            }

            if document.is_pdf() {
                match PdfDocument::try_from(document.clone()) {
                    Ok(pdf_doc) => {
                        // Skip per-page FFI when the catalog has no /PageLabels dictionary (most PDFs).
                        let has_page_labels = pdf_doc
                            .catalog()
                            .inspect_err(|err| tracing::debug!(path = %path.display(), %err, "failed to read PDF catalog"))
                            .ok()
                            .and_then(|cat| {
                                cat.get_dict("PageLabels")
                                    .inspect_err(|err| tracing::debug!(path = %path.display(), %err, "failed to read PDF PageLabels dict"))
                                    .ok()
                                    .flatten()
                            })
                            .is_some_and(|obj| !obj.is_null().unwrap_or(true));
                        if has_page_labels {
                            // Label lookup is per-page MuPDF work, so cap the eager pass;
                            // the statusline falls back to page numbers beyond it.
                            let mut label_errors = 0usize;
                            for (i, slot) in page_labels.iter_mut().take(100_000).enumerate() {
                                match pdf_doc.page_label(i) {
                                    Ok(label) => {
                                        let trimmed = label.trim();
                                        if !trimmed.is_empty() {
                                            *slot = Some(trimmed.to_owned());
                                        }
                                    }
                                    Err(err) => {
                                        label_errors += 1;
                                        tracing::trace!(path = %path.display(), page = i, %err, "failed to read PDF page label");
                                    }
                                }
                            }
                            if label_errors > 0 {
                                tracing::debug!(path = %path.display(), label_errors, "some PDF page labels failed to read");
                            }
                        }
                    }
                    Err(err) => {
                        tracing::debug!(path = %path.display(), %err, "failed to convert document to PdfDocument");
                    }
                }
            }
        }
        DocFormat::Cbz => {
            let remap = cbz_remap.as_ref().expect("cbz_remap present");
            let first = match measure_cbz_page_size(&document, remap[0]) {
                Ok(size) => size,
                Err(err) => {
                    tracing::warn!(path = %path.display(), mupdf_page = remap[0], %err, "failed to measure first CBZ page; using default size");
                    PageSizePt::default()
                }
            };
            // A failed probe yields the unmeasured default, so page 0 is retried
            // lazily instead of being pinned at a bogus size.
            let seed = PageSizePt {
                measured: false,
                ..first
            };
            page_sizes.push(first);
            if page_count > 1 {
                page_sizes.resize(page_count, seed);
            }
        }
    }

    // Outline loading recurses in MuPDF C before our caps engage: off a 64 MiB
    // worker stack, reopen the PDF on a 64 MiB scoped thread to avoid overflow.
    let on_large_stack = std::thread::current()
        .name()
        .is_some_and(|n| n.starts_with("mupdf-worker-"));
    let reopened = (format == DocFormat::Pdf && !on_large_stack)
        .then(|| {
            std::thread::scope(|scope| {
                let handle = std::thread::Builder::new()
                    .stack_size(64 * 1024 * 1024)
                    .spawn_scoped(scope, || {
                        open_doc_with_password(path, format, epub_cfg, password, passwords)
                            .inspect_err(|err| tracing::warn!(path = %path.display(), %err, "failed to reopen PDF on 64 MiB thread for TOC extraction"))
                            .ok()
                            .map(|reopened_doc| extract_toc_with_format(&reopened_doc, &page_sizes, page_count, format))
                    })
                    .inspect_err(|err| tracing::warn!(path = %path.display(), %err, "failed to spawn 64 MiB TOC extraction thread; falling back to current thread"))
                    .ok()?;
                handle.join().ok().unwrap_or_else(|| {
                    tracing::warn!(path = %path.display(), "64 MiB TOC extraction thread panicked; falling back to current thread");
                    None
                })
            })
        })
        .flatten();
    let toc = reopened
        .unwrap_or_else(|| extract_toc_with_format(&document, &page_sizes, page_count, format));

    tracing::info!(path = %path.display(), format = format.as_str(), mupdf_pages = mupdf_count, logical_pages = page_count, toc_entries = toc.len(), cbz_remapped = cbz_remap.is_some(), "opened document");

    Ok((
        document,
        DocumentMetadataSnapshot {
            format,
            title,
            page_sizes,
            page_labels,
            toc,
            cbz_remap,
        },
    ))
}

pub fn measure_page_size(
    document: &Document,
    format: DocFormat,
    cbz_remap: Option<&[usize]>,
    logical_page: usize,
) -> Result<PageSizePt> {
    match format {
        DocFormat::Pdf | DocFormat::Epub => measure_loaded_page_size(document, logical_page),
        DocFormat::Cbz => {
            let mupdf_page_idx = remap_page_index(cbz_remap, logical_page);
            measure_cbz_page_size(document, mupdf_page_idx)
        }
    }
}

fn load_page_with_bounds(
    document: &Document,
    page_idx: usize,
) -> Result<(mupdf::Page, mupdf::Rect)> {
    let page = document.load_page(page_idx as i32)?;
    let bounds = page.bounds()?;
    Ok((page, bounds))
}

const MAX_PAGE_SIZE_PT: f32 = 100_000.0;

fn sanitize_page_dim_pt(dim: f32, fallback: f32) -> f32 {
    if dim.is_finite() && dim > 0.0 {
        dim.clamp(1.0, MAX_PAGE_SIZE_PT)
    } else {
        fallback
    }
}

/// Page size from loaded page bounds (PDF pages and fixed-layout EPUB pages alike).
fn measure_loaded_page_size(document: &Document, page_idx: usize) -> Result<PageSizePt> {
    let (_, bounds) = load_page_with_bounds(document, page_idx)?;
    let fallback = PageSizePt::default();
    let raw_w = bounds.width();
    let raw_h = bounds.height();
    Ok(PageSizePt {
        width: sanitize_page_dim_pt(raw_w, fallback.width),
        height: sanitize_page_dim_pt(raw_h, fallback.height),
        measured: true,
    })
}

/// Measure `.cbz` page dimensions via a lightweight `NativeDevice` that captures
/// image pixel dimensions without decoding pixels, normalized to uniform 144 DPI.
fn measure_cbz_page_size(document: &Document, mupdf_page_idx: usize) -> Result<PageSizePt> {
    #[derive(Default)]
    struct ImageProbeDevice {
        dims: Option<(u32, u32)>,
    }

    impl NativeDevice for ImageProbeDevice {
        fn fill_image(&mut self, img: &Image, _cmt: Matrix, _alpha: f32, _cp: mupdf::ColorParams) {
            if self.dims.is_none() {
                self.dims = Some((img.width().max(1), img.height().max(1)));
            }
        }
    }

    let (page, raw_bounds) = load_page_with_bounds(document, mupdf_page_idx)?;
    let raw_bw = raw_bounds.width();
    let raw_bh = raw_bounds.height();
    if !raw_bw.is_finite() || !raw_bh.is_finite() || raw_bw <= 0.0 || raw_bh <= 0.0 {
        // Empty or non-finite bounds: no trustworthy size, so stay unmeasured for lazy retry.
        return Ok(PageSizePt::default());
    }
    let probe = Rc::new(RefCell::new(ImageProbeDevice::default()));
    let device = Device::from_native(probe.clone())?;
    if let Err(err) = page.run(&device, &Matrix::IDENTITY) {
        tracing::debug!(mupdf_page = mupdf_page_idx, %err, "CBZ image probe page.run failed");
    }
    drop(device);

    let Some((px_w, px_h)) = probe.borrow().dims else {
        // No image found (corrupt page or failed run): return the unmeasured default
        // instead of a bogus 1x1 size, so lazy measurement retries.
        tracing::debug!(
            mupdf_page = mupdf_page_idx,
            "no image found on CBZ page; returning default size"
        );
        return Ok(PageSizePt::default());
    };
    // Match the page-bounds aspect: MuPDF folds EXIF orientation and anisotropic
    // DPI into bounds, and the rasterizer scales x/y independently.
    let (effective_width, effective_height) = {
        let bounds_width = raw_bounds.width().max(1.0);
        let bounds_height = raw_bounds.height().max(1.0);
        let area = px_w as f32 * px_h as f32;
        let w = (area * bounds_width / bounds_height).sqrt();
        (
            w.round().max(1.0) as u32,
            (w * bounds_height / bounds_width).round().max(1.0) as u32,
        )
    };
    // Normalize all CBZ pages to uniform virtual 144 DPI (72 / 144 = 0.5).
    let fallback = PageSizePt::default();
    Ok(PageSizePt {
        width: sanitize_page_dim_pt(effective_width as f32 * 0.5, fallback.width),
        height: sanitize_page_dim_pt(effective_height as f32 * 0.5, fallback.height),
        measured: true,
    })
}

fn extract_toc_with_format(
    document: &Document,
    page_sizes: &[PageSizePt],
    page_count: usize,
    format: DocFormat,
) -> Vec<TocEntry> {
    let outlines = match document.outlines() {
        Ok(outlines) => outlines,
        Err(err) => {
            tracing::debug!(format = format.as_str(), %err, "failed to load document outlines");
            return Vec::new();
        }
    };
    let mut flattener = OutlineFlattener {
        document,
        page_sizes,
        page_count,
        skip_page_bounds: format == DocFormat::Epub,
        // Hostile PDFs can nest outlines 10^5 deep; the budget caps total entries.
        budget: 10_000,
        out: Vec::new(),
        bounds_cache: std::collections::HashMap::new(),
    };
    flattener.walk(&outlines, 0);
    let mut flat = flattener.out;
    // `chapter_for_page` binary-searches by page_idx, so sort by page; a stable
    // sort keeps same-page outline (DFS) order.
    flat.sort_by_key(|entry| entry.page_idx);
    flat
}

/// Walks an outline tree into a flat, bounded `TocEntry` list.
struct OutlineFlattener<'a> {
    document: &'a Document,
    page_sizes: &'a [PageSizePt],
    page_count: usize,
    skip_page_bounds: bool,
    budget: usize,
    out: Vec<TocEntry>,
    // Memoised per-page dest bounds: outlines often have many entries per page.
    bounds_cache: std::collections::HashMap<usize, Option<(f32, f32)>>,
}

impl OutlineFlattener<'_> {
    fn walk(&mut self, outlines: &[Outline], depth: usize) {
        // Hostile PDFs can nest outlines 10^5 deep: cap both depth and
        // total entries so open can never stack-overflow or balloon.
        if depth > 32 {
            tracing::warn!(
                depth,
                "outline nesting exceeded max depth 32; truncating branch"
            );
            return;
        }
        for item in outlines {
            if self.budget == 0 {
                tracing::warn!("outline entry count exceeded budget 10000; truncating");
                return;
            }
            self.budget -= 1;
            let title = item.title.trim();
            if let Some(dest) = &item.dest {
                let page_idx =
                    (dest.loc.page_number as usize).min(self.page_count.saturating_sub(1));
                let page_h = self
                    .page_sizes
                    .get(page_idx)
                    .map_or(1.0, |s| s.height)
                    .max(1.0);
                let target_y = match dest.kind {
                    DestinationKind::XYZ { top: Some(t), .. }
                    | DestinationKind::FitH { top: Some(t) }
                    | DestinationKind::FitBH { top: Some(t) } => Some(t),
                    // MuPDF maps the rect's first y to `bottom` (min-Y);
                    // in page space that is the visual top edge.
                    DestinationKind::FitR { bottom, .. } => Some(bottom),
                    _ => None,
                };
                // Subtract the target page's bounds origin like the link code; skip
                // loading the page when there is no vertical coordinate to normalize.
                let norm_y = match target_y {
                    Some(y) => {
                        let (origin_y, effective_height) = if self.skip_page_bounds {
                            (0.0, page_h)
                        } else {
                            self.bounds_cache
                                .entry(page_idx)
                                .or_insert_with(|| {
                                    load_page_with_bounds(self.document, page_idx)
                                        .ok()
                                        .map(|(_, b)| b)
                                        .filter(|b| b.width() > 0.0 && b.height() > 0.0)
                                        .map(|b| (b.y0, b.height()))
                                })
                                .unwrap_or((0.0, page_h))
                        };
                        normalized_clamped(y, origin_y, effective_height)
                    }
                    None => 0.0,
                };
                if !title.is_empty() {
                    self.out.push(TocEntry {
                        title: title.to_owned(),
                        depth,
                        page_idx: page_idx as u32,
                        norm_y,
                    });
                }
            }
            if !item.down.is_empty() {
                self.walk(&item.down, depth + 1);
            }
        }
    }
}

/// $O(\log n)$ lookup of the active chapter for `page_idx` in flattened TOC.
pub fn chapter_for_page(toc: &[TocEntry], page_idx: u32) -> Option<&TocEntry> {
    if toc.is_empty() {
        return None;
    }
    let idx = toc.partition_point(|entry| entry.page_idx <= page_idx);
    if idx == 0 { None } else { Some(&toc[idx - 1]) }
}

/// Copy `rows` rows of `row_bytes` between packed and strided buffers,
/// stopping each row at the shorter buffer.
fn copy_strided_rows(
    dst: &mut [u8],
    dst_stride: usize,
    src: &[u8],
    src_stride: usize,
    row_bytes: usize,
    rows: usize,
) {
    for row in 0..rows {
        let dst_start = row * dst_stride;
        let src_start = row * src_stride;
        let len = row_bytes
            .min(src.len().saturating_sub(src_start))
            .min(dst.len().saturating_sub(dst_start));
        if len > 0 {
            dst[dst_start..dst_start + len].copy_from_slice(&src[src_start..src_start + len]);
        }
    }
}

/// Typed cross-thread cancellation handle for an in-flight MuPDF raster.
///
/// The owner must unregister this handle before dropping the underlying
/// `mupdf::Cookie` so `abort()` never writes through a dangling pointer.
#[derive(Debug, Clone)]
pub struct CookieAbortHandle(CookieAbortInner);

#[derive(Debug, Clone)]
enum CookieAbortInner {
    Mupdf(usize),
    #[cfg(test)]
    Test(Arc<std::sync::atomic::AtomicBool>),
}

impl CookieAbortHandle {
    /// Layout pins for the cross-thread abort write: `mupdf::Cookie` wraps
    /// `*mut fz_cookie` and `fz_cookie.abort` is field 0 (`int`), so upstream
    /// layout changes fail to compile instead of corrupting memory.
    fn from_cookie(cookie: &Cookie) -> Self {
        const _: () = assert!(std::mem::size_of::<Cookie>() == std::mem::size_of::<usize>());
        const _: () = assert!(std::mem::align_of::<Cookie>() == std::mem::align_of::<usize>());
        Self(CookieAbortInner::Mupdf(cookie as *const Cookie as usize))
    }

    #[cfg(test)]
    pub fn for_test(flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self(CookieAbortInner::Test(flag))
    }

    #[allow(unsafe_code)] // SAFETY argument on the block below
    pub fn abort(&self) {
        match &self.0 {
            CookieAbortInner::Mupdf(ptr) if *ptr != 0 => {
                // SAFETY: `ptr` is `&mupdf::Cookie` (one field at offset 0: `*mut fz_cookie`);
                // the C struct's offset 0 is `int abort`. The owner unregisters this handle
                // under the mailbox lock before dropping `Cookie`.
                unsafe {
                    let inner = *(*ptr as *const *mut i32);
                    if !inner.is_null() {
                        std::sync::atomic::AtomicI32::from_ptr(inner)
                            .store(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            CookieAbortInner::Mupdf(_) => {}
            #[cfg(test)]
            CookieAbortInner::Test(flag) => {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// Rasterize one MuPDF page into tightly packed RGBA8, honoring `should_abort`.
/// `list_slot` reuses a display list across zoom buckets; `cookie_hook` reports the
/// live abort handle (`None` when done) so another thread can abort mid-run.
pub fn rasterize_mupdf_page(
    document: &Document,
    mupdf_page_idx: usize,
    target_w: u32,
    target_h: u32,
    should_abort: &dyn Fn() -> bool,
    list_slot: &mut Option<mupdf::DisplayList>,
    cookie_hook: &dyn Fn(Option<CookieAbortHandle>),
) -> Result<Option<Arc<[u8]>>> {
    rasterize_mupdf_page_for_format(
        document,
        RasterRequest {
            mupdf_page_idx,
            target_w,
            target_h,
            format: DocFormat::Pdf,
            record_display_list: true,
        },
        RasterHooks {
            should_abort,
            cookie_hook,
        },
        list_slot,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct RasterRequest {
    pub mupdf_page_idx: usize,
    pub target_w: u32,
    pub target_h: u32,
    pub format: DocFormat,
    pub record_display_list: bool,
}

/// Cross-thread cancellation seams for one raster run.
#[derive(Clone, Copy)]
pub(crate) struct RasterHooks<'a> {
    pub should_abort: &'a dyn Fn() -> bool,
    pub cookie_hook: &'a dyn Fn(Option<CookieAbortHandle>),
}

impl RasterHooks<'static> {
    /// One-shot rasters (covers, region pipes) that nothing cancels.
    pub(crate) const NEVER_ABORT: Self = Self {
        should_abort: &|| false,
        cookie_hook: &|_| {},
    };
}

pub(crate) fn rasterize_mupdf_page_for_format(
    document: &Document,
    request: RasterRequest,
    hooks: RasterHooks<'_>,
    list_slot: &mut Option<mupdf::DisplayList>,
) -> Result<Option<Arc<[u8]>>> {
    let RasterRequest {
        mupdf_page_idx,
        target_w,
        target_h,
        format,
        record_display_list,
    } = request;
    let RasterHooks {
        should_abort,
        cookie_hook,
    } = hooks;
    if should_abort() {
        return Ok(None);
    }
    let w = target_w.max(1);
    let h = target_h.max(1);
    let (page, bounds) = load_page_with_bounds(document, mupdf_page_idx)?;
    if should_abort() {
        return Ok(None);
    }
    let cookie = Cookie::new()?;
    cookie_hook(Some(CookieAbortHandle::from_cookie(&cookie)));
    // Declared after `cookie` so it unregisters first: on panic the registry entry
    // is removed before `Cookie::drop` frees the allocation, so no abort hits a dangling pointer.
    struct CookieGuard<'a>(&'a dyn Fn(Option<CookieAbortHandle>), std::cell::Cell<bool>);
    impl Drop for CookieGuard<'_> {
        fn drop(&mut self) {
            if self.1.get() {
                (self.0)(None);
            }
        }
    }
    let guard = CookieGuard(cookie_hook, std::cell::Cell::new(true));
    let _epub_font_scope = (format == DocFormat::Epub).then(EpubFontScope::enter);
    let run_annotations = format == DocFormat::Pdf;
    let allow_display_list = format != DocFormat::Cbz && record_display_list;
    let run_result = rasterize_with_cookie(
        &cookie,
        &page,
        (w, h),
        &bounds,
        list_slot,
        should_abort,
        DisplayListPolicy {
            run_annotations,
            allow_display_list,
        },
    );
    // Unregister before the cookie drops so the registry never holds a dangling pointer.
    guard.1.set(false);
    cookie_hook(None);
    let pixmap = run_result?;
    if should_abort() || cookie.incomplete() {
        tracing::debug!(
            mupdf_page = mupdf_page_idx,
            format = format.as_str(),
            aborted = should_abort(),
            incomplete = cookie.incomplete(),
            "raster aborted or incomplete; discarding pixmap"
        );
        return Ok(None);
    }
    let stride = pixmap.stride().max(0) as usize;
    let row_bytes = (w as usize) * 4;
    let total_bytes = row_bytes * (h as usize);
    let samples = pixmap.samples();
    let rgba: Arc<[u8]> = if stride == row_bytes && samples.len() >= total_bytes {
        Arc::from(&samples[..total_bytes])
    } else {
        let mut buf = vec![255u8; total_bytes];
        copy_strided_rows(&mut buf, row_bytes, samples, stride, row_bytes, h as usize);
        Arc::from(buf)
    };
    Ok(Some(rgba))
}

fn run_page_with_cookie(
    page: &mupdf::Page,
    device: &Device,
    ctm: &Matrix,
    cookie: &Cookie,
    run_annotations: bool,
) -> std::result::Result<(), mupdf::Error> {
    page.run_contents_with_cookie(device, ctm, cookie)?;
    if run_annotations {
        page.run_annotations_with_cookie(device, ctm, cookie)?;
    }
    Ok(())
}

/// Record contents and annotations through a `DisplayListDevice` with the job
/// cookie, so the build is cancellable too (the crate's `Page::to_display_list`
/// takes no cookie). Returns None on error or abort; a partial list is never cached.
fn build_display_list(
    page: &mupdf::Page,
    cookie: &Cookie,
    run_annotations: bool,
) -> Option<DisplayList> {
    let bounds = page
        .bounds()
        .inspect_err(|err| tracing::debug!(%err, "build_display_list: failed to get page bounds"))
        .ok()?;
    let mut list = DisplayList::new(bounds)
        .inspect_err(
            |err| tracing::debug!(%err, "build_display_list: failed to allocate DisplayList"),
        )
        .ok()?;
    let device = Device::from_display_list(&mut list)
        .inspect_err(
            |err| tracing::debug!(%err, "build_display_list: failed to create display list device"),
        )
        .ok()?;
    let built = run_page_with_cookie(page, &device, &Matrix::IDENTITY, cookie, run_annotations);
    drop(device);
    if let Err(err) = built {
        tracing::debug!(%err, run_annotations, "build_display_list: page run failed");
        return None;
    }
    if cookie.incomplete() {
        tracing::debug!(
            run_annotations,
            "build_display_list: cookie incomplete; discarding partial list"
        );
        return None;
    }
    Some(list)
}

#[derive(Clone, Copy)]
struct DisplayListPolicy {
    run_annotations: bool,
    allow_display_list: bool,
}

fn rasterize_with_cookie(
    cookie: &Cookie,
    page: &mupdf::Page,
    (w, h): (u32, u32),
    bounds: &mupdf::Rect,
    list_slot: &mut Option<mupdf::DisplayList>,
    should_abort: &dyn Fn() -> bool,
    policy: DisplayListPolicy,
) -> Result<mupdf::Pixmap> {
    let DisplayListPolicy {
        run_annotations,
        allow_display_list,
    } = policy;
    let colorspace = Colorspace::device_rgb();
    let mut pixmap = Pixmap::new_with_w_h(&colorspace, w as i32, h as i32, true)?;
    pixmap.clear_with(255)?;
    let bounds_width = bounds.width().max(1.0);
    let bounds_height = bounds.height().max(1.0);
    let scale_x = w as f32 / bounds_width;
    let scale_y = h as f32 / bounds_height;
    let mut ctm = Matrix::new_translate(-bounds.x0, -bounds.y0);
    ctm.concat(Matrix::new_scale(scale_x, scale_y));
    let device = Device::from_pixmap(&pixmap)?;
    // An aborted build can yield a partial list that looks successful: MuPDF's
    // abort breaks the loop without setting `incomplete`. Cache only when never aborted.
    if allow_display_list
        && list_slot.is_none()
        && !should_abort()
        && let Some(list) = build_display_list(page, cookie, run_annotations)
        && !should_abort()
        && !cookie.incomplete()
    {
        *list_slot = Some(list);
    }
    if should_abort() || cookie.incomplete() {
        drop(device);
        return Ok(pixmap);
    }
    if let Some(list) = list_slot.as_ref() {
        list.run_with_cookie(&device, &ctm, mupdf::Rect::INF, cookie)?;
    } else {
        run_page_with_cookie(page, &device, &ctm, cookie, run_annotations)?;
    }
    drop(device);
    Ok(pixmap)
}

#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    Internal {
        page_idx: u32,
        norm_x: Option<f32>,
        norm_y: Option<f32>,
    },
    External(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageLink {
    /// Normalized `(x0, y0, x1, y1)` in `0.0..=1.0` page coordinates.
    pub rect_norm: [f32; 4],
    pub source_page: u32,
    pub target: LinkTarget,
    pub uri: String,
}

pub fn extract_page_links_from_doc(
    document: &Document,
    logical_page: u32,
    mupdf_page_idx: usize,
) -> Result<Vec<PageLink>> {
    let page_count = document.page_count()?.max(1) as u32;
    let (page, bounds) = load_page_with_bounds(document, mupdf_page_idx)?;
    let bounds_width = bounds.width().max(1.0);
    let bounds_height = bounds.height().max(1.0);

    let mut out = Vec::new();
    let mut bounds_cache: HashMap<u32, (f32, f32, f32, f32)> = HashMap::new();
    for link in page.links()? {
        let x0 = normalized_clamped(link.bounds.x0, bounds.x0, bounds_width);
        let y0 = normalized_clamped(link.bounds.y0, bounds.y0, bounds_height);
        let x1 = normalized_clamped(link.bounds.x1, bounds.x0, bounds_width);
        let y1 = normalized_clamped(link.bounds.y1, bounds.y0, bounds_height);

        let target = if let Some(dest) = &link.dest {
            let target_page = (dest.loc.page_number).min(page_count.saturating_sub(1));
            let (raw_x, raw_y) = match dest.kind {
                DestinationKind::XYZ { left, top, .. } => (left, top),
                DestinationKind::FitH { top } | DestinationKind::FitBH { top } => (None, top),
                DestinationKind::FitV { left } | DestinationKind::FitBV { left } => (left, None),
                DestinationKind::FitR { left, bottom, .. } => (Some(left), Some(bottom)),
                DestinationKind::Fit | DestinationKind::FitB => (None, None),
            };
            let (target_x0, target_y0, target_w, target_h) = if raw_x.is_some() || raw_y.is_some() {
                *bounds_cache.entry(target_page).or_insert_with(|| {
                    load_page_with_bounds(document, target_page as usize)
                        .map(|(_, b)| (b.x0, b.y0, b.width(), b.height()))
                        .unwrap_or((0.0, 0.0, bounds_width, bounds_height))
                })
            } else {
                (0.0, 0.0, bounds_width, bounds_height)
            };
            LinkTarget::Internal {
                page_idx: target_page,
                norm_x: raw_x.map(|x| normalized_clamped(x, target_x0, target_w)),
                norm_y: raw_y.map(|y| normalized_clamped(y, target_y0, target_h)),
            }
        } else if !link.uri.is_empty() {
            LinkTarget::External(link.uri.clone())
        } else {
            continue;
        };

        out.push(PageLink {
            rect_norm: [x0, y0, x1, y1],
            source_page: logical_page,
            target,
            uri: link.uri,
        });
    }
    Ok(out)
}

pub fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rgba dimensions must be non-zero",
        )));
    }
    let w_i32 = i32::try_from(width).map_err(|_| {
        LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rgba width exceeds i32::MAX",
        ))
    })?;
    let h_i32 = i32::try_from(height).map_err(|_| {
        LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rgba height exceeds i32::MAX",
        ))
    })?;
    let row_bytes = (width as usize).checked_mul(4).ok_or_else(|| {
        LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rgba row width overflow",
        ))
    })?;
    let expected = row_bytes.checked_mul(height as usize).ok_or_else(|| {
        LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rgba buffer size overflow",
        ))
    })?;
    if rgba.len() < expected {
        return Err(LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("rgba buffer too short: {} < {expected}", rgba.len()),
        )));
    }
    let colorspace = Colorspace::device_rgb();
    let mut pixmap = Pixmap::new_with_w_h(&colorspace, w_i32, h_i32, true)?;
    let stride = pixmap.stride().max(0) as usize;
    let dst = pixmap.samples_mut();
    copy_strided_rows(dst, stride, rgba, row_bytes, row_bytes, height as usize);
    static PNG_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = PNG_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(
        ".{}.{}.{seq}.png.part",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("screenshot"),
        std::process::id(),
    ));
    let tmp_str = tmp_path.to_string_lossy();
    if let Err(e) = pixmap.save_as(tmp_str.as_ref(), ImageFormat::PNG) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    if let Ok(file) = std::fs::File::open(&tmp_path) {
        let _ = file.sync_all();
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn write_minimal_pdf(path: &Path, width: u32, height: u32) {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] >>"),
        ];
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref_offset = bytes.len();
        bytes.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        bytes.extend_from_slice(b"0000000000 65535 f \n");
        for &off in offsets.iter().skip(1) {
            bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        std::fs::write(path, bytes).unwrap();
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8], bool)]) {
        let file = std::fs::File::create(path).unwrap();
        let mut zw = ZipWriter::new(file);
        for &(name, data, stored) in entries {
            let opts = if stored {
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
            } else {
                SimpleFileOptions::default()
            };
            zw.start_file(name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn detect_prefers_magic_bytes_over_extension_and_falls_back_on_missing_file() {
        let dir = tempfile::tempdir().unwrap();

        let pdf_wrong_ext = dir.path().join("doc.txt");
        std::fs::write(&pdf_wrong_ext, b"junk\n%PDF-1.7\n").unwrap();
        assert_eq!(DocFormat::detect(&pdf_wrong_ext).unwrap(), DocFormat::Pdf);

        let epub_spec = dir.path().join("spec.bin");
        write_zip(&epub_spec, &[("mimetype", b"application/epub+zip", true)]);
        assert_eq!(DocFormat::detect(&epub_spec).unwrap(), DocFormat::Epub);

        let epub_nonspec = dir.path().join("nonspec.bin");
        write_zip(
            &epub_nonspec,
            &[("META-INF/container.xml", b"<container/>", false)],
        );
        assert_eq!(DocFormat::detect(&epub_nonspec).unwrap(), DocFormat::Epub);

        let cbz = dir.path().join("comic.bin");
        write_zip(&cbz, &[("001.png", b"png", false)]);
        assert_eq!(DocFormat::detect(&cbz).unwrap(), DocFormat::Cbz);

        // Missing files fall back to extension.
        assert_eq!(
            DocFormat::detect(&dir.path().join("missing.pdf")).unwrap(),
            DocFormat::Pdf
        );
        assert_eq!(
            DocFormat::detect(&dir.path().join("missing.epub")).unwrap(),
            DocFormat::Epub
        );
        assert_eq!(
            DocFormat::detect(&dir.path().join("missing.cbz")).unwrap(),
            DocFormat::Cbz
        );
        assert!(matches!(
            DocFormat::detect(&dir.path().join("missing.txt")),
            Err(LeafError::UnsupportedDocument(_))
        ));
    }

    #[test]
    fn open_mupdf_document_errors_on_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.pdf");
        let res = open_mupdf_document(&missing, &EpubConfig::default(), &PasswordStore::new());
        assert!(matches!(res, Err(LeafError::FileNotFound(_))));
    }

    #[test]
    fn open_minimal_pdf_reports_page_count_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("sample.pdf");
        write_minimal_pdf(&pdf, 400, 600);

        let (doc, snap) =
            open_mupdf_document(&pdf, &EpubConfig::default(), &PasswordStore::new()).unwrap();
        assert_eq!(snap.format, DocFormat::Pdf);
        assert_eq!(snap.page_sizes.len(), 1);
        assert!(snap.page_sizes[0].measured);
        assert!((snap.page_sizes[0].width - 400.0).abs() < 1e-3);
        assert!((snap.page_sizes[0].height - 600.0).abs() < 1e-3);

        let measured = measure_page_size(&doc, DocFormat::Pdf, None, 0).unwrap();
        assert_eq!(measured, snap.page_sizes[0]);
    }

    #[test]
    fn save_rgba_png_rejects_invalid_dimensions_and_short_buffers() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("bad.png");
        assert!(save_rgba_png(&out, 0, 10, &[]).is_err());
        assert!(save_rgba_png(&out, 10, 0, &[]).is_err());
        assert!(save_rgba_png(&out, u32::MAX, 2, &[0; 16]).is_err());
        assert!(save_rgba_png(&out, 2, 2, &[0; 15]).is_err());
        assert!(!out.exists());
    }

    #[test]
    fn sanitize_page_dim_pt_handles_non_finite_and_extreme_values() {
        assert_eq!(sanitize_page_dim_pt(f32::NAN, 612.0), 612.0);
        assert_eq!(sanitize_page_dim_pt(f32::INFINITY, 612.0), 612.0);
        assert_eq!(sanitize_page_dim_pt(f32::NEG_INFINITY, 612.0), 612.0);
        assert_eq!(sanitize_page_dim_pt(0.0, 612.0), 612.0);
        assert_eq!(sanitize_page_dim_pt(-50.0, 612.0), 612.0);
        assert_eq!(sanitize_page_dim_pt(0.25, 612.0), 1.0);
        assert_eq!(sanitize_page_dim_pt(1e9, 612.0), MAX_PAGE_SIZE_PT);
        assert_eq!(sanitize_page_dim_pt(400.0, 612.0), 400.0);
    }
}
