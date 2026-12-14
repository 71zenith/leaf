use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use mupdf::font_loader::{FontHints, FontLoader};
use mupdf::pdf::PdfDocument;
use mupdf::{
    Colorspace, Context, Cookie, DestinationKind, Device, Document, Font, Image, ImageFormat,
    Matrix, NativeDevice, Outline, Pixmap,
};

#[derive(Clone)]
struct CachedFontEntry {
    family: String,
    font_index: i32,
    data: Arc<Vec<u8>>,
}

type FontCacheKey = (String, bool, bool, bool);

#[derive(Default)]
struct CachedSystemFontLoader {
    cache: Mutex<HashMap<FontCacheKey, Option<CachedFontEntry>>>,
}

impl FontLoader for CachedSystemFontLoader {
    fn load_font(&self, name: &str, hints: FontHints) -> Option<Font> {
        let key = (
            name.to_owned(),
            hints.bold,
            hints.italic,
            hints.needs_exact_metrics,
        );
        {
            let guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return hit.as_ref().and_then(|entry| {
                    Font::from_bytes_with_index(&entry.family, entry.font_index, &entry.data).ok()
                });
            }
        }

        let resolved = resolve_system_font_uncached(name, hints);
        let font = resolved.as_ref().and_then(|entry| {
            Font::from_bytes_with_index(&entry.family, entry.font_index, &entry.data).ok()
        });
        let cached = font.as_ref().and(resolved);

        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < 2048 {
            guard.insert(key, cached);
        }
        font
    }
}

fn resolve_system_font_uncached(name: &str, hints: FontHints) -> Option<CachedFontEntry> {
    use font_kit::family_name::FamilyName;
    use font_kit::handle::Handle;
    use font_kit::properties::{Properties, Style, Weight};
    use font_kit::source::SystemSource;

    let mut query_name = name;
    let font_source = SystemSource::new();
    let handle = match font_source.select_by_postscript_name(query_name) {
        Ok(handle) => handle,
        Err(_) => {
            for suffix in ["MT", "PS", "IdentityH"] {
                if let Some(stripped) = query_name.strip_suffix(suffix) {
                    query_name = stripped;
                }
            }
            let mut props = Properties::new();
            let props = props
                .weight(if hints.bold {
                    Weight::BOLD
                } else {
                    Weight::NORMAL
                })
                .style(if hints.italic {
                    Style::Italic
                } else {
                    Style::Normal
                });
            font_source
                .select_best_match(&[FamilyName::Title(query_name.to_owned())], props)
                .ok()?
        }
    };

    let font_index = match handle {
        Handle::Path { font_index, .. } => font_index as i32,
        Handle::Memory { font_index, .. } => font_index as i32,
    };
    let loaded = handle.load().ok()?;
    let font_data = loaded.copy_font_data()?;
    let family = loaded.family_name();
    let font = Font::from_bytes_with_index(&family, font_index, &font_data).ok()?;
    if hints.needs_exact_metrics
        && ((hints.bold && !font.is_bold()) || (hints.italic && !font.is_italic()))
    {
        return None;
    }
    Some(CachedFontEntry {
        family,
        font_index,
        data: font_data,
    })
}

static FONT_LOADER_INIT: OnceLock<()> = OnceLock::new();

/// Register Leaf's caching font loader before opening any EPUB/PDF so repeated
/// uncached fontconfig queries (e.g. per-paragraph HTML styles) do not stall layout.
pub fn init_mupdf_font_loader() {
    FONT_LOADER_INIT.get_or_init(|| {
        mupdf::font_loader::set_font_loader(CachedSystemFontLoader::default());
    });
}

use crate::buffer::cbz::{CbzIndex, build_cbz_page_remap};
use crate::config::EpubConfig;
use crate::error::{LeafError, Result};

/// `fz_user_css` lives in MuPDF's shared `fz_style_context`. Guard CSS setup +
/// `Document::layout` across worker threads with a single mutex.
pub static EPUB_LAYOUT_LOCK: Mutex<()> = Mutex::new(());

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
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "pdf" => Ok(DocFormat::Pdf),
            "epub" => Ok(DocFormat::Epub),
            "cbz" => Ok(DocFormat::Cbz),
            _ => Err(LeafError::UnsupportedDocument(format!(
                "Unsupported file extension '.{ext}' (supported: pdf, epub, cbz)"
            ))),
        }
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

#[derive(Debug, Clone, PartialEq)]
pub struct TocEntry {
    pub title: String,
    pub depth: usize,
    pub page_idx: u32,
    pub norm_y: f32,
    pub raw_uri: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DocumentMetadataSnapshot {
    pub format: DocFormat,
    pub title: String,
    pub page_count: usize,
    pub page_sizes: Vec<PageSizePt>,
    pub page_labels: Vec<Option<String>>,
    pub toc: Vec<TocEntry>,
    pub cbz_remap: Option<Vec<usize>>,
}

/// Open a raw `!Send` `mupdf::Document`, applying EPUB User CSS and fixed-page
/// layout under `EPUB_LAYOUT_LOCK` when `format == DocFormat::Epub`.
pub fn open_doc_with_epub_cfg(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
) -> Result<Document> {
    init_mupdf_font_loader();
    if format == DocFormat::Epub {
        let css = epub_cfg.build_user_css();
        // Hold `EPUB_LAYOUT_LOCK` across CSS check, Document::open, AND Document::layout
        // so concurrent callers never interleave global MuPDF `fz_user_css` state.
        let _guard = EPUB_LAYOUT_LOCK.lock().expect("EPUB layout lock poisoned");
        thread_local! {
            static LAST_APPLIED_CSS: RefCell<Option<String>> = const { RefCell::new(None) };
        }
        let needs_css =
            LAST_APPLIED_CSS.with(|slot| slot.borrow().as_deref() != Some(css.as_str()));
        if needs_css {
            let mut ctx = Context::get();
            ctx.set_use_document_css(true);
            ctx.set_user_css(&css)?;
            LAST_APPLIED_CSS.with(|slot| *slot.borrow_mut() = Some(css));
        }
        let mut d = Document::open(path)?;
        d.layout(
            epub_cfg.page_width,
            epub_cfg.page_height,
            epub_cfg.font_size,
        )?;
        Ok(d)
    } else {
        Ok(Document::open(path)?)
    }
}

/// Open and inspect a document on the calling thread, returning pure Send metadata
/// plus the thread-local `!Send` `mupdf::Document` handle.
pub fn open_mupdf_document(
    path: &Path,
    epub_cfg: &EpubConfig,
) -> Result<(Document, DocumentMetadataSnapshot)> {
    if !path.exists() {
        return Err(LeafError::FileNotFound(path.to_path_buf()));
    }

    let format = DocFormat::detect(path)?;
    let cbz_index: Option<CbzIndex> = if format == DocFormat::Cbz {
        Some(build_cbz_page_remap(path)?)
    } else {
        None
    };

    let doc = open_doc_with_epub_cfg(path, format, epub_cfg)?;

    if doc.needs_password()? {
        return Err(LeafError::PasswordProtected);
    }

    let mupdf_count = doc.page_count()?.max(0) as usize;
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

    let mut title = doc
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
                .filter(|&mu_idx| mu_idx < mupdf_count)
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
            let eager = page_count.min(64);
            let mut fallback = PageSizePt::default();
            for i in 0..eager {
                let sz = measure_pdf_page_size(&doc, i)?;
                if i == 0 {
                    fallback = PageSizePt {
                        measured: false,
                        ..sz
                    };
                }
                page_sizes.push(sz);
            }
            if page_count > eager {
                page_sizes.resize(page_count, fallback);
            }

            if doc.is_pdf()
                && let Ok(pdf_doc) = PdfDocument::try_from(doc.clone())
            {
                for (i, slot) in page_labels.iter_mut().enumerate() {
                    if let Ok(label) = pdf_doc.page_label(i) {
                        let trimmed = label.trim();
                        if !trimmed.is_empty() {
                            *slot = Some(trimmed.to_owned());
                        }
                    }
                }
            }
        }
        DocFormat::Cbz => {
            let remap = cbz_remap.as_ref().expect("cbz_remap present");
            let first = measure_cbz_page_size(&doc, remap[0])?;
            // On probe failure `first` is PageSizePt::default() (measured:false),
            // so page 0 is also retried by lazy measurement instead of being
            // pinned at a bogus size (B-CBZ7).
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

    let toc = extract_toc_with_format(&doc, &page_sizes, page_count, format);

    Ok((
        doc,
        DocumentMetadataSnapshot {
            format,
            title,
            page_count,
            page_sizes,
            page_labels,
            toc,
            cbz_remap,
        },
    ))
}

pub fn measure_page_size(
    doc: &Document,
    format: DocFormat,
    cbz_remap: Option<&[usize]>,
    logical_page: usize,
) -> Result<PageSizePt> {
    match format {
        DocFormat::Pdf => measure_pdf_page_size(doc, logical_page),
        DocFormat::Epub => {
            let page = doc.load_page(logical_page as i32)?;
            let b = page.bounds()?;
            Ok(PageSizePt {
                width: b.width().max(1.0),
                height: b.height().max(1.0),
                measured: true,
            })
        }
        DocFormat::Cbz => {
            let mu_idx = cbz_remap
                .and_then(|r| r.get(logical_page).copied())
                .unwrap_or(logical_page);
            measure_cbz_page_size(doc, mu_idx)
        }
    }
}

fn measure_pdf_page_size(doc: &Document, page_idx: usize) -> Result<PageSizePt> {
    let page = doc.load_page(page_idx as i32)?;
    let bounds = page.bounds()?;
    Ok(PageSizePt {
        width: bounds.width().max(1.0),
        height: bounds.height().max(1.0),
        measured: true,
    })
}

/// Measure `.cbz` page dimensions via a lightweight `NativeDevice` that captures
/// image pixel dimensions without decoding pixels, normalized to uniform 144 DPI.
fn measure_cbz_page_size(doc: &Document, mupdf_page_idx: usize) -> Result<PageSizePt> {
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

    let page = doc.load_page(mupdf_page_idx as i32)?;
    let raw_bounds = page.bounds()?;
    if raw_bounds.width() <= 0.0 || raw_bounds.height() <= 0.0 {
        // Empty bounds: no trustworthy size; leave unmeasured for lazy retry (B-CBZ7).
        return Ok(PageSizePt::default());
    }
    let probe = Rc::new(RefCell::new(ImageProbeDevice::default()));
    let dev = Device::from_native(probe.clone())?;
    let _ = page.run(&dev, &Matrix::IDENTITY);
    drop(dev);

    let Some((px_w, px_h)) = probe.borrow().dims else {
        // Probe found no image (corrupt page / run failed): return the
        // unmeasured default instead of a bogus 1x1 measured size, so lazy
        // measurement retries this page (B-CBZ7).
        return Ok(PageSizePt::default());
    };
    let bounds_landscape = raw_bounds.width() > raw_bounds.height();
    let img_landscape = px_w > px_h;
    let (eff_w, eff_h) = if bounds_landscape == img_landscape {
        (px_w, px_h)
    } else {
        (px_h, px_w)
    };
    // Normalize all CBZ pages to uniform virtual 144 DPI (72 / 144 = 0.5).
    Ok(PageSizePt {
        width: (eff_w as f32 * 0.5).max(1.0),
        height: (eff_h as f32 * 0.5).max(1.0),
        measured: true,
    })
}

pub fn extract_toc(doc: &Document, page_sizes: &[PageSizePt], page_count: usize) -> Vec<TocEntry> {
    extract_toc_with_format(doc, page_sizes, page_count, DocFormat::Pdf)
}

pub fn extract_toc_with_format(
    doc: &Document,
    page_sizes: &[PageSizePt],
    page_count: usize,
    format: DocFormat,
) -> Vec<TocEntry> {
    let Ok(outlines) = doc.outlines() else {
        return Vec::new();
    };
    let mut flat = Vec::new();
    // Memoised per-page dest bounds: outlines often have many entries per page.
    let mut bounds_cache: std::collections::HashMap<usize, Option<(f32, f32)>> =
        std::collections::HashMap::new();
    flatten_outlines(
        doc,
        &outlines,
        0,
        page_sizes,
        page_count,
        format == DocFormat::Epub,
        &mut flat,
        &mut bounds_cache,
    );
    // `chapter_for_page` binary-searches by page_idx (partition_point), so the
    // flattened TOC must be sorted by page; stable sort keeps same-page
    // outline (DFS) order (B-CBZ9).
    flat.sort_by_key(|entry| entry.page_idx);
    flat
}

#[allow(clippy::too_many_arguments)]
fn flatten_outlines(
    doc: &Document,
    outlines: &[Outline],
    depth: usize,
    page_sizes: &[PageSizePt],
    page_count: usize,
    skip_page_bounds: bool,
    out: &mut Vec<TocEntry>,
    bounds_cache: &mut std::collections::HashMap<usize, Option<(f32, f32)>>,
) {
    for item in outlines {
        let title = item.title.trim();
        if let Some(dest) = &item.dest {
            let page_idx = (dest.loc.page_number as usize).min(page_count.saturating_sub(1));
            let page_h = page_sizes
                .get(page_idx)
                .map(|s| s.height)
                .unwrap_or(1.0)
                .max(1.0);
            // Subtract the target page's bounds origin, like the link code
            // does; fall back to the recorded size when bounds are unavailable
            // (B-CBZ8). EPUBs share uniform page bounds anchored at (0, 0), so
            // querying every target page via `load_page` adds unnecessary work.
            let (origin_y, eff_h) = if skip_page_bounds {
                (0.0, page_h)
            } else {
                let bounds_cached = bounds_cache.entry(page_idx).or_insert_with(|| {
                    doc.load_page(page_idx as i32)
                        .ok()
                        .and_then(|page| page.bounds().ok())
                        .filter(|b| b.width() > 0.0 && b.height() > 0.0)
                        .map(|b| (b.y0, b.height()))
                });
                bounds_cached.unwrap_or((0.0, page_h))
            };
            let norm_y = match dest.kind {
                mupdf::DestinationKind::XYZ { top: Some(t), .. }
                | mupdf::DestinationKind::FitH { top: Some(t) }
                | mupdf::DestinationKind::FitBH { top: Some(t) } => {
                    ((t - origin_y) / eff_h).clamp(0.0, 1.0)
                }
                mupdf::DestinationKind::FitR { top, .. } => {
                    ((top - origin_y) / eff_h).clamp(0.0, 1.0)
                }
                _ => 0.0,
            };
            if !title.is_empty() {
                out.push(TocEntry {
                    title: title.to_owned(),
                    depth,
                    page_idx: page_idx as u32,
                    norm_y,
                    raw_uri: item.uri.clone(),
                });
            }
        }
        if !item.down.is_empty() {
            flatten_outlines(
                doc,
                &item.down,
                depth + 1,
                page_sizes,
                page_count,
                skip_page_bounds,
                out,
                bounds_cache,
            );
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

/// Rasterize a single MuPDF page into tightly packed RGBA8 bytes, honoring
/// `should_abort` via `mupdf::Cookie`.
pub fn rasterize_mupdf_page(
    doc: &Document,
    mupdf_page_idx: usize,
    target_w: u32,
    target_h: u32,
    should_abort: &dyn Fn() -> bool,
) -> Result<Option<Vec<u8>>> {
    if should_abort() {
        return Ok(None);
    }

    let w = target_w.max(1);
    let h = target_h.max(1);

    let page = doc.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);

    if should_abort() {
        return Ok(None);
    }

    let cookie = Cookie::new()?;
    let cs = Colorspace::device_rgb();
    let mut pixmap = Pixmap::new_with_w_h(&cs, w as i32, h as i32, true)?;
    pixmap.clear_with(255)?;

    let sx = w as f32 / bw;
    let sy = h as f32 / bh;
    let mut ctm = Matrix::new_translate(-bounds.x0, -bounds.y0);
    ctm.concat(Matrix::new_scale(sx, sy));

    let device = Device::from_pixmap(&pixmap)?;
    page.run_contents_with_cookie(&device, &ctm, &cookie)?;
    if should_abort() {
        drop(device);
        return Ok(None);
    }
    page.run_annotations_with_cookie(&device, &ctm, &cookie)?;
    drop(device);

    if should_abort() || cookie.incomplete() {
        return Ok(None);
    }

    let stride = pixmap.stride().max(0) as usize;
    let row_bytes = (w as usize) * 4;
    let samples = pixmap.samples();
    let rgba = if stride == row_bytes && samples.len() == row_bytes * (h as usize) {
        samples.to_vec()
    } else {
        let mut out = vec![255u8; row_bytes * (h as usize)];
        for row in 0..(h as usize) {
            let src_start = row * stride;
            let src_end = (src_start + row_bytes).min(samples.len());
            if src_start < src_end {
                let copy_len = src_end - src_start;
                out[row * row_bytes..row * row_bytes + copy_len]
                    .copy_from_slice(&samples[src_start..src_end]);
            }
        }
        out
    };

    Ok(Some(rgba))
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

/// Extract normalized links from an already opened `mupdf::Document`.
pub fn extract_page_links_from_doc(
    doc: &Document,
    logical_page: u32,
    mupdf_page_idx: usize,
) -> Result<Vec<PageLink>> {
    let page_count = doc.page_count()?.max(1) as u32;
    let page = doc.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);

    let mut out = Vec::new();
    let mut bounds_cache: HashMap<u32, (f32, f32, f32, f32)> = HashMap::new();
    for link in page.links()? {
        let x0 = ((link.bounds.x0 - bounds.x0) / bw).clamp(0.0, 1.0);
        let y0 = ((link.bounds.y0 - bounds.y0) / bh).clamp(0.0, 1.0);
        let x1 = ((link.bounds.x1 - bounds.x0) / bw).clamp(0.0, 1.0);
        let y1 = ((link.bounds.y1 - bounds.y0) / bh).clamp(0.0, 1.0);

        let target = if let Some(dest) = &link.dest {
            let target_page = (dest.loc.page_number).min(page_count.saturating_sub(1));
            let (tb_x0, tb_y0, tb_w, tb_h) =
                *bounds_cache.entry(target_page).or_insert_with(|| {
                    if let Ok(tp) = doc.load_page(target_page as i32)
                        && let Ok(tb) = tp.bounds()
                    {
                        (tb.x0, tb.y0, tb.width().max(1.0), tb.height().max(1.0))
                    } else {
                        (0.0, 0.0, bw, bh)
                    }
                });

            let (nx, ny) = match dest.kind {
                DestinationKind::XYZ { left, top, .. } => (
                    left.map(|x| ((x - tb_x0) / tb_w).clamp(0.0, 1.0)),
                    top.map(|y| ((y - tb_y0) / tb_h).clamp(0.0, 1.0)),
                ),
                DestinationKind::FitH { top } | DestinationKind::FitBH { top } => {
                    (None, top.map(|y| ((y - tb_y0) / tb_h).clamp(0.0, 1.0)))
                }
                DestinationKind::FitV { left } | DestinationKind::FitBV { left } => {
                    (left.map(|x| ((x - tb_x0) / tb_w).clamp(0.0, 1.0)), None)
                }
                DestinationKind::FitR { left, top, .. } => (
                    Some(((left - tb_x0) / tb_w).clamp(0.0, 1.0)),
                    Some(((top - tb_y0) / tb_h).clamp(0.0, 1.0)),
                ),
                DestinationKind::Fit | DestinationKind::FitB => (None, None),
            };
            LinkTarget::Internal {
                page_idx: target_page,
                norm_x: nx,
                norm_y: ny,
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

/// Extract normalized links from a single logical page.
pub fn extract_page_links(
    path: &Path,
    format: DocFormat,
    epub_cfg: &EpubConfig,
    logical_page: u32,
    mupdf_page_idx: usize,
) -> Result<Vec<PageLink>> {
    let doc = open_doc_with_epub_cfg(path, format, epub_cfg)?;
    extract_page_links_from_doc(&doc, logical_page, mupdf_page_idx)
}

/// Save raw RGBA8 pixel buffer as a PNG file using MuPDF's safe Pixmap encoder.
pub fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<()> {
    let cs = Colorspace::device_rgb();
    let mut pixmap = Pixmap::new_with_w_h(&cs, width as i32, height as i32, true)?;
    let expected = (width as usize) * (height as usize) * 4;
    let stride = pixmap.stride().max(0) as usize;
    let row_bytes = (width as usize) * 4;
    let dst = pixmap.samples_mut();
    if rgba.len() >= expected {
        for row in 0..(height as usize) {
            let src_off = row * row_bytes;
            let dst_off = row * stride;
            dst[dst_off..dst_off + row_bytes].copy_from_slice(&rgba[src_off..src_off + row_bytes]);
        }
    }
    let path_str = path.to_string_lossy();
    pixmap.save_as(path_str.as_ref(), ImageFormat::PNG)?;
    Ok(())
}
