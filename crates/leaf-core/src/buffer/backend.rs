use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use mupdf::pdf::PdfDocument;
use mupdf::{
    Colorspace, Context, Cookie, DestinationKind, Device, DisplayList, Document, Font, Image,
    ImageFormat, Matrix, NativeDevice, Outline, Pixmap,
};

// Font loading: upstream font-kit matching plus a cache (upstream's own
// loader rescans fontconfig per call, so the system-fonts feature stays
// off), and coverage-based fallback/CJK hooks upstream lacks on Linux.
use mupdf::font_loader::{FontHints, FontLoader as MupdfFontLoader};

thread_local! {
    // One fontconfig source per thread: creating one per lookup rescans
    // every installed font (the EPUB-open stall).
    static FONT_SOURCE: font_kit::source::SystemSource =
        font_kit::source::SystemSource::new();
}

#[derive(Clone)]
struct FontEntry {
    family: String,
    font_index: i32,
    data: Arc<Vec<u8>>,
}

impl FontEntry {
    fn font(&self) -> Option<Font> {
        Font::from_bytes_with_index(&self.family, self.font_index, &self.data).ok()
    }
}

type DedupeMap = HashMap<(std::path::PathBuf, u32), FontEntry>;
static ENTRY_DEDUPE: Mutex<Option<(DedupeMap, usize)>> = Mutex::new(None);
/// Total retained font bytes across the dedupe cache (collections
/// are tens of MB each; count-only caps would pin unbounded RAM).
const ENTRY_DEDUPE_MAX_BYTES: usize = 256 * 1024 * 1024;

fn entry_from_handle(handle: &font_kit::handle::Handle) -> Option<FontEntry> {
    use font_kit::handle::Handle;
    let font_index = match handle {
        Handle::Path { font_index, .. } | Handle::Memory { font_index, .. } => *font_index as i32,
    };
    // Share one copy of the file bytes per (path, index): CJK collections
    // are tens of megabytes and fallback may ask for the same face often.
    if let Handle::Path {
        path,
        font_index: idx,
    } = handle
    {
        let key = (path.clone(), *idx);
        {
            let guard = ENTRY_DEDUPE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((map, _)) = guard.as_ref()
                && let Some(hit) = map.get(&key)
            {
                return Some(hit.clone());
            }
        }
        // Load outside the lock (tens of MB): a racing loader may
        // duplicate the work, but the lock is never held across I/O.
        let loaded = handle.load().ok()?;
        let entry = FontEntry {
            family: loaded.family_name(),
            font_index,
            data: loaded.copy_font_data()?,
        };
        let mut guard = ENTRY_DEDUPE.lock().unwrap_or_else(|e| e.into_inner());
        let (map, total_bytes) = guard.get_or_insert_with(|| (HashMap::new(), 0usize));
        if let Some(hit) = map.get(&key) {
            return Some(hit.clone());
        }
        if *total_bytes + entry.data.len() <= ENTRY_DEDUPE_MAX_BYTES {
            *total_bytes += entry.data.len();
            map.insert(key, entry.clone());
        }
        return Some(entry);
    }
    let loaded = handle.load().ok()?;
    Some(FontEntry {
        family: loaded.family_name(),
        font_index,
        data: loaded.copy_font_data()?,
    })
}

fn load_named_entry(name: &str, hints: FontHints) -> Option<FontEntry> {
    FONT_SOURCE.with(|src| load_named_entry_with(src, name, hints))
}

/// Best-effort serif classification by family name. MuPDF's
/// `is_serif` flag alone is not trustworthy (it reads PANOSE, which
/// misclassifies some geometric sans faces as serif — Urbanist,
/// notably, which some fontconfig setups alias as generic serif).
fn family_looks_serif(family: &str) -> bool {
    let low = family.to_ascii_lowercase();
    [
        "serif",
        "mincho",
        "ming",
        "song",
        "times",
        "georgia",
        "garamond",
        "baskerville",
        "merriweather",
        "lora",
        "playfair",
        "charter",
        "bookman",
        "century",
        "caslon",
        "didot",
        "bodoni",
    ]
    .iter()
    .any(|t| low.contains(t))
}

fn load_named_entry_with(
    src: &font_kit::source::SystemSource,
    name: &str,
    hints: FontHints,
) -> Option<FontEntry> {
    use font_kit::family_name::FamilyName;
    use font_kit::properties::{Properties, Style, Weight};
    // CSS generic families arrive as literal names ("serif",
    // "sans-serif"); resolve them by glyph/style here instead of
    // letting fontconfig's generic alias pick (on some systems the
    // serif alias resolves to a sans face).
    match name.to_ascii_lowercase().as_str() {
        "serif" => {
            return entry_with_glyph('a', true, hints.bold, hints.italic, &[], false);
        }
        "sans-serif" | "sans" => {
            return entry_with_glyph('a', false, hints.bold, hints.italic, &[], false);
        }
        "monospace" => {
            let mut props = Properties::new();
            props = *props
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
            let handle = src
                .select_best_match(&[FamilyName::Monospace], &props)
                .ok()?;
            let loaded = handle.load().ok()?;
            if loaded.glyph_for_char('a').is_some_and(|g| g != 0) {
                return entry_from_handle(&handle);
            }
            return None;
        }
        _ => {}
    }
    // (handle, was_best_match_substitute, requested_title_for_match)
    let (handle, via_best_match, requested_title) = match src.select_by_postscript_name(name) {
        Ok(h) => (h, false, name),
        Err(_) => {
            let mut stripped = name;
            for suffix in ["MT", "PS", "IdentityH"] {
                if let Some(s) = stripped.strip_suffix(suffix) {
                    stripped = s;
                }
            }
            let mut props = Properties::new();
            props = *props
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
            let mut families = vec![FamilyName::Title(stripped.to_owned())];
            if hints.serif {
                families.push(FamilyName::Serif);
            }
            let h = match src.select_best_match(&families, &props) {
                Ok(h) => h,
                Err(_) => return None,
            };
            (h, true, stripped)
        }
    };
    let entry = entry_from_handle(&handle)?;
    if via_best_match {
        // A best-match substitute whose family is not the requested
        // one is a silent wrong-font rendering (fontconfig answering
        // "Libre Baskerville" with a geometric sans). Reject it so
        // MuPDF moves on to the next family / generic fallback.
        // Postscript-name hits above are exact and stay trusted.
        // Metric aliases (Arial -> Liberation Sans) also land here:
        // rejecting them converges to the same face via the generic
        // sans/serif fallback, so nothing is lost.
        let norm = |s: &str| -> String {
            // Fold the "cjk" infix: requested "Noto Sans JP" vs the
            // installed family "Noto Sans CJK JP" are the same face.
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect::<String>()
                .replace("cjk", "")
        };
        let want = norm(requested_title);
        let got = norm(&entry.family);
        if want != got && !got.starts_with(&want) && !want.starts_with(&got) {
            return None;
        }
        // And a serif request must never be answered by a sans face
        // (by name: the is_serif flag misclassifies some sans faces).
        if hints.serif && !family_looks_serif(&entry.family) {
            return None;
        }
    }
    if hints.needs_exact_metrics
        && let Some(font) = entry.font()
        && ((hints.bold && !font.is_bold()) || (hints.italic && !font.is_italic()))
    {
        return None;
    }
    Some(entry)
}

/// One representative codepoint per Unicode script (MuPDF ucdn ids), used
/// only to test glyph coverage when resolving fallback fonts.
fn script_sample(script: u32) -> Option<char> {
    Some(match script {
        // COMMON covers digits/punctuation/symbols; a Latin sample
        // resolves to a broad-coverage face (DejaVu-class) that also
        // covers most symbols books actually contain.
        0 => 'a',
        1 => 'a',
        2 => '\u{03b1}',
        3 => '\u{0430}',
        4 => '\u{0561}',
        5 => '\u{05d0}',
        6 => '\u{0627}',
        7 => '\u{0710}',
        8 => '\u{0780}',
        9 => '\u{0905}',
        10 => '\u{0985}',
        11 => '\u{0a05}',
        12 => '\u{0a85}',
        13 => '\u{0b05}',
        14 => '\u{0b85}',
        15 => '\u{0c05}',
        16 => '\u{0c85}',
        17 => '\u{0d05}',
        18 => '\u{0d85}',
        19 => '\u{0e01}',
        20 => '\u{0e81}',
        21 => '\u{0f00}',
        22 => '\u{1000}',
        23 => '\u{10d0}',
        24 => '\u{d55c}',
        25 => '\u{1200}',
        26 => '\u{13a0}',
        27 => '\u{1400}',
        28 => '\u{1681}',
        29 => '\u{16a0}',
        30 => '\u{1780}',
        31 => '\u{1820}',
        32 => '\u{3042}',
        33 => '\u{30a2}',
        34 => '\u{3105}',
        35 => '\u{4e2d}',
        36 => '\u{a000}',
        37 => '\u{10300}',
        38 => '\u{10330}',
        41 => '\u{1700}',
        42 => '\u{1720}',
        43 => '\u{1740}',
        44 => '\u{1760}',
        45 => '\u{1940}',
        52 => '\u{2801}',
        54 => '\u{2c80}',
        55 => '\u{1980}',
        56 => '\u{2c00}',
        61 => '\u{1b00}',
        64 => '\u{a840}',
        65 => '\u{07c1}',
        66 => '\u{1b80}',
        81 => '\u{0800}',
        84 => '\u{a980}',
        _ => return None,
    })
}

fn cjk_script_id(ordering: mupdf::CjkFontOrdering) -> u32 {
    use mupdf::CjkFontOrdering;
    match ordering {
        CjkFontOrdering::AdobeJapan => 32,
        CjkFontOrdering::AdobeKorea => 24,
        _ => 35,
    }
}

static ALL_FAMILIES: OnceLock<Vec<String>> = OnceLock::new();

fn all_families() -> &'static [String] {
    use font_kit::source::SystemSource;
    ALL_FAMILIES.get_or_init(|| SystemSource::new().all_families().unwrap_or_default())
}

fn entry_with_glyph(
    sample: char,
    serif: bool,
    bold: bool,
    italic: bool,
    tokens: &[&str],
    allow_large: bool,
) -> Option<FontEntry> {
    FONT_SOURCE
        .with(|src| entry_with_glyph_using(src, sample, serif, bold, italic, tokens, allow_large))
}

fn entry_with_glyph_using(
    src: &font_kit::source::SystemSource,
    sample: char,
    serif: bool,
    bold: bool,
    italic: bool,
    tokens: &[&str],
    allow_large: bool,
) -> Option<FontEntry> {
    use font_kit::family_name::FamilyName;
    use font_kit::properties::{Properties, Style, Weight};
    let style_props = *Properties::new()
        .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
        .style(if italic { Style::Italic } else { Style::Normal });
    const SMALL: u64 = 16_000_000;
    let families = all_families();
    let covers = |family: &str, max_size: u64| -> Option<FontEntry> {
        let handle = src
            .select_best_match(&[FamilyName::Title(family.to_owned())], &style_props)
            .ok()?;
        if let font_kit::handle::Handle::Path { path, .. } = &handle
            && std::fs::metadata(path)
                .map(|m| m.len() > max_size)
                .unwrap_or(false)
        {
            return None;
        }
        let loaded = handle.load().ok()?;
        // Glyph 0 is .notdef: this font does not cover the codepoint.
        match loaded.glyph_for_char(sample) {
            Some(0) | None => None,
            Some(_) => entry_from_handle(&handle),
        }
    };
    // Rank families mentioning this script first (coverage still decides),
    // serif-named families earlier when serif was requested.
    let mut ranked: Vec<&String> = families
        .iter()
        .filter(|f| {
            let low = f.to_ascii_lowercase();
            tokens.iter().any(|t| low.contains(t))
        })
        .collect();
    // Token-list order is priority: region-specific tokens come
    // before the generic "cjk" in script_tokens, so GB1-ranked SC
    // faces beat TC ones that merely contain "cjk".
    ranked.sort_by_key(|f| {
        let low = f.to_ascii_lowercase();
        let token_pos = tokens
            .iter()
            .position(|t| low.contains(t))
            .unwrap_or(usize::MAX);
        let is_serif = low.contains("serif");
        let serif_rank = if serif {
            (!is_serif) as u8
        } else {
            is_serif as u8
        };
        // Style match outranks script-token rank: a serif request
        // must land on a serif face (Noto Serif CJK JP) even though
        // the sans face carries the earlier token. Token order still
        // decides *within* the preferred style class (JP before SC).
        (serif_rank, token_pos)
    });

    // Last-resort scan order: preferred style-named families first
    // (serif requests get serif faces even when no script token
    // ranked anything, e.g. Latin).
    fn styled_first(families: &[String], serif: bool) -> Vec<&String> {
        let mut v: Vec<&String> = families.iter().collect();
        if serif {
            v.sort_by_key(|f| !f.to_ascii_lowercase().contains("serif"));
        }
        v
    }
    if allow_large {
        // CJK scripts: every covering system face is a giant collection
        // (tens of MB), so size-guarded passes only burn ~1s of
        // fontconfig matching before being rejected. Go straight to
        // the ranked collections; coverage still decides.
        for family in &ranked {
            if let Some(entry) = covers(family, u64::MAX) {
                return Some(entry);
            }
        }
        return styled_first(families, serif)
            .into_iter()
            .filter_map(|f| covers(f, u64::MAX))
            .next();
    }

    // Fontconfig generics first: one match, usually the right small
    // font. Only the preferred generic is tried: falling through to
    // the opposite style would silently render serif text in sans
    // (the ranked pass below still finds a covering face by glyph).
    let generics: &[FamilyName] = if serif {
        &[FamilyName::Serif]
    } else {
        &[FamilyName::SansSerif]
    };
    for generic in generics {
        let Ok(handle) = src.select_best_match(std::slice::from_ref(generic), &style_props) else {
            continue;
        };
        if let font_kit::handle::Handle::Path { path, .. } = &handle
            && std::fs::metadata(path)
                .map(|m| m.len() > SMALL)
                .unwrap_or(false)
        {
            continue;
        }
        let Ok(loaded) = handle.load() else { continue };
        if loaded.glyph_for_char(sample).is_some_and(|g| g != 0)
            && let Some(entry) = entry_from_handle(&handle)
        {
            // Some fontconfig setups alias generic serif to a sans
            // face; never accept a non-serif for a serif request.
            if serif && !family_looks_serif(&entry.family) {
                continue;
            }
            return Some(entry);
        }
    }

    // Small faces first for non-CJK scripts.
    for family in &ranked {
        if let Some(entry) = covers(family, SMALL) {
            return Some(entry);
        }
    }
    styled_first(families, serif)
        .into_iter()
        .filter_map(|f| covers(f, SMALL))
        .next()
}

/// Family-name tokens used only to rank fallback candidates per script.
fn script_tokens(script: u32) -> &'static [&'static str] {
    match script {
        24 => &["noto sans kr", "noto serif kr", "cjk", "korea"],
        32 | 33 => &["noto sans jp", "noto serif jp", "cjk", "japan"],
        34 => &["noto sans tc", "noto serif tc", "cjk"],
        35 => &[
            "noto sans sc",
            "noto serif sc",
            "noto sans tc",
            "noto serif tc",
            "han",
            "cjk",
        ],
        36 => &["cjk", "yi"],
        5 => &["hebrew"],
        6 => &["arab", "naskh", "amiri", "nastaliq"],
        9 => &["devanagari"],
        10 => &["bengali"],
        11 => &["gurmukhi"],
        12 => &["gujarati"],
        13 => &["oriya", "odia"],
        14 => &["tamil"],
        15 => &["telugu"],
        16 => &["kannada"],
        17 => &["malayalam"],
        18 => &["sinhala"],
        19 => &["thai"],
        20 => &["lao"],
        21 => &["tibetan"],
        22 => &["myanmar", "burmese"],
        23 => &["georgian"],
        25 => &["ethiopic", "abyssinian"],
        26 => &["cherokee"],
        27 => &["canadian", "aboriginal"],
        30 => &["khmer"],
        31 => &["mongolian"],
        _ => &[],
    }
}

type LoadKey = (String, bool, bool, bool, bool);
#[derive(Default)]
struct CachingFontLoader {
    cache: Mutex<HashMap<LoadKey, Option<FontEntry>>>,
    // Fallback resolution rescans fontconfig families per call when
    // uncached; cache per (script, serif, bold, italic) incl. misses.
    fallback_cache: FallbackCache,
    cjk_cache: CjkCache,
}

type FallbackCache = Mutex<HashMap<(u32, bool, bool, bool), Option<FontEntry>>>;
type CjkCache = Mutex<HashMap<(String, u32, bool), Option<FontEntry>>>;

impl MupdfFontLoader for CachingFontLoader {
    fn load_font(&self, name: &str, hints: FontHints) -> Option<Font> {
        let key: LoadKey = (
            name.to_owned(),
            hints.bold,
            hints.italic,
            hints.serif,
            hints.needs_exact_metrics,
        );
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return hit.as_ref().and_then(FontEntry::font);
        }
        let entry = load_named_entry(name, hints);
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < 2048 {
            guard.insert(key, entry.clone());
        }
        entry.and_then(|e| e.font())
    }

    fn load_fallback_font(&self, script: u32, _language: u32, hints: FontHints) -> Option<Font> {
        let key = (script, hints.serif, hints.bold, hints.italic);
        if let Some(hit) = self
            .fallback_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return hit.as_ref().and_then(FontEntry::font);
        }
        let allow_large = matches!(script, 24 | 32 | 33 | 34 | 35 | 36);
        let entry = script_sample(script).and_then(|s| {
            entry_with_glyph(
                s,
                hints.serif,
                hints.bold,
                hints.italic,
                script_tokens(script),
                allow_large,
            )
        });
        let mut guard = self
            .fallback_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() < 256 {
            guard.insert(key, entry.clone());
        }
        entry.and_then(|e| e.font())
    }

    fn load_cjk_font(
        &self,
        name: &str,
        ordering: mupdf::CjkFontOrdering,
        serif: bool,
    ) -> Option<Font> {
        use mupdf::CjkFontOrdering;
        let key = (
            format!("{name}:{ordering:?}"),
            cjk_script_id(ordering),
            serif,
        );
        if let Some(hit) = self
            .cjk_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return hit.as_ref().and_then(FontEntry::font);
        }
        // Region-correct ranking per ordering (GB1 -> SC faces first,
        // CNS1 -> TC first, Japan/Korea their own), not a generic CJK.
        // Serif preference is applied inside entry_with_glyph.
        let (sample, tokens): (char, &[&str]) = match ordering {
            CjkFontOrdering::AdobeJapan => (
                '\u{3042}',
                &["noto sans jp", "noto serif jp", "japan", "cjk"],
            ),
            CjkFontOrdering::AdobeKorea => (
                '\u{d55c}',
                &["noto sans kr", "noto serif kr", "korea", "cjk"],
            ),
            CjkFontOrdering::AdobeGb => ('\u{4e2d}', &["noto sans sc", "noto serif sc", "cjk"]),
            CjkFontOrdering::AdobeCns => ('\u{4e2d}', &["noto sans tc", "noto serif tc", "cjk"]),
        };
        let entry = entry_with_glyph(sample, serif, false, false, tokens, true);
        let mut guard = self.cjk_cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < 64 {
            guard.insert(key, entry.clone());
        }
        entry.and_then(|e| e.font())
    }
}

static FONT_LOADER_INIT: OnceLock<()> = OnceLock::new();

fn init_mupdf_font_loader() {
    FONT_LOADER_INIT.get_or_init(|| {
        mupdf::font_loader::set_font_loader(CachingFontLoader::default());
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
        // Content wins over extension (a reload-overwritten file keeps
        // its old name): sniff magic bytes first, fall back to ext.
        if let Ok(mut f) = std::fs::File::open(path) {
            use std::io::Read;
            let mut head = [0u8; 1024];
            let mut n = 0usize;
            while n < head.len() {
                match f.read(&mut head[n..]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => n += k,
                }
            }
            let head = &head[..n];
            if head.starts_with(&[0x50, 0x4b, 0x03, 0x04]) {
                // ZIP container: EPUB has mimetype as the FIRST entry
                // (spec) or a META-INF/container.xml near the front;
                // anything else zipped is a CBZ. A stray root entry
                // literally named mimetype in a comic must not flip
                // it to EPUB, hence the first-entry requirement.
                let is_epub = std::fs::File::open(path)
                    .ok()
                    .and_then(|fh| zip::ZipArchive::new(fh).ok())
                    .is_some_and(|mut a| {
                        let first_is_mimetype = a
                            .by_index_raw(0)
                            .is_ok_and(|e| e.name().is_ok_and(|nm| nm == "mimetype"));
                        first_is_mimetype
                            || (0..a.len().min(1024)).any(|i| {
                                a.by_index_raw(i).is_ok_and(|e| {
                                    e.name().is_ok_and(|nm| nm == "META-INF/container.xml")
                                })
                            })
                    });
                return Ok(if is_epub {
                    DocFormat::Epub
                } else {
                    DocFormat::Cbz
                });
            }
            // MuPDF tolerates junk before %PDF-; search the sniff
            // window for the header (covers mislabeled overwrites).
            if head.windows(5).any(|w| w == b"%PDF-") {
                return Ok(DocFormat::Pdf);
            }
        }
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
        // fz_user_css is process-global shared state, so a per-thread
        // "already applied" cache is unsound (another thread may have
        // changed it since). Re-apply on every EPUB open (AGENTS.md).
        {
            let mut ctx = Context::get();
            ctx.set_use_document_css(true);
            ctx.set_user_css(&css)?;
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
            // Only the first spread is measured eagerly; the rest fill in
            // lazily via MeasurePage jobs as they enter the viewport.
            let eager = page_count.min(16);
            let mut fallback = PageSizePt::default();
            for i in 0..eager {
                // One corrupt early page must not make the whole PDF
                // unopenable: degrade to the fallback size (retried
                // lazily as a measure job later if it stays unmeasured).
                let sz = match measure_pdf_page_size(&doc, i) {
                    Ok(sz) => sz,
                    Err(_) if i == 0 => PageSizePt::default(),
                    Err(_) => {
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
                // Label lookup is per-page MuPDF work; cap the eager
                // pass (statusline falls back to page numbers beyond).
                for (i, slot) in page_labels.iter_mut().take(100_000).enumerate() {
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
            // pinned at a bogus size .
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

    // Outline loading recurses in MuPDF C over nesting depth before
    // our own caps can engage. For PDFs (cheap to reopen), extract
    // the TOC on a large-stack scoped thread with its own handle.
    let toc = if format == DocFormat::Pdf {
        let reopened: Option<Vec<TocEntry>> = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    open_doc_with_epub_cfg(path, format, epub_cfg)
                        .ok()
                        .map(|doc2| extract_toc_with_format(&doc2, &page_sizes, page_count, format))
                })
                .ok()
                .and_then(|h| h.join().ok())
                .flatten()
        });
        reopened.unwrap_or_else(|| extract_toc_with_format(&doc, &page_sizes, page_count, format))
    } else {
        extract_toc_with_format(&doc, &page_sizes, page_count, format)
    };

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
        // Empty bounds: no trustworthy size; leave unmeasured for lazy retry .
        return Ok(PageSizePt::default());
    }
    let probe = Rc::new(RefCell::new(ImageProbeDevice::default()));
    let dev = Device::from_native(probe.clone())?;
    let _ = page.run(&dev, &Matrix::IDENTITY);
    drop(dev);

    let Some((px_w, px_h)) = probe.borrow().dims else {
        // Probe found no image (corrupt page / run failed): return the
        // unmeasured default instead of a bogus 1x1 measured size, so lazy
        // measurement retries this page .
        return Ok(PageSizePt::default());
    };
    // Size follows the page bounds aspect (MuPDF folds both EXIF
    // orientation and anisotropic DPI into bounds, and the rasterizer
    // scales x/y independently — matching bounds aspect is the only
    // distortion-free choice), at the uniform 144-DPI virtual scale
    // implied by the pixel area.
    let (eff_w, eff_h) = {
        let bw = raw_bounds.width().max(1.0);
        let bh = raw_bounds.height().max(1.0);
        let area = px_w as f32 * px_h as f32;
        let w = (area * bw / bh).sqrt();
        (
            w.round().max(1.0) as u32,
            (w * bh / bw).round().max(1.0) as u32,
        )
    };
    // Normalize all CBZ pages to uniform virtual 144 DPI (72 / 144 = 0.5).
    Ok(PageSizePt {
        width: (eff_w as f32 * 0.5).max(1.0),
        height: (eff_h as f32 * 0.5).max(1.0),
        measured: true,
    })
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
    let mut outline_budget: usize = 10_000;
    flatten_outlines(
        doc,
        &outlines,
        0,
        &mut outline_budget,
        page_sizes,
        page_count,
        format == DocFormat::Epub,
        &mut flat,
        &mut bounds_cache,
    );
    // `chapter_for_page` binary-searches by page_idx (partition_point), so the
    // flattened TOC must be sorted by page; stable sort keeps same-page
    // outline (DFS) order .
    flat.sort_by_key(|entry| entry.page_idx);
    flat
}

#[allow(clippy::too_many_arguments)]
fn flatten_outlines(
    doc: &Document,
    outlines: &[Outline],
    depth: usize,
    budget: &mut usize,
    page_sizes: &[PageSizePt],
    page_count: usize,
    skip_page_bounds: bool,
    out: &mut Vec<TocEntry>,
    bounds_cache: &mut std::collections::HashMap<usize, Option<(f32, f32)>>,
) {
    // Hostile PDFs can nest outlines 10^5 deep: cap both depth and
    // total entries so open can never stack-overflow or balloon.
    if depth > 32 || *budget == 0 {
        return;
    }
    for item in outlines {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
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
                // MuPDF maps the rect's first y to `bottom` (min-Y);
                // in page space that is the visual top edge.
                mupdf::DestinationKind::FitR { bottom, .. } => {
                    ((bottom - origin_y) / eff_h).clamp(0.0, 1.0)
                }
                _ => 0.0,
            };
            if !title.is_empty() {
                out.push(TocEntry {
                    title: title.to_owned(),
                    depth,
                    page_idx: page_idx as u32,
                    norm_y,
                });
            }
        }
        if !item.down.is_empty() {
            flatten_outlines(
                doc,
                &item.down,
                depth + 1,
                budget,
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
/// `should_abort` via `mupdf::Cookie`. When `list_slot` is given, a display
/// list is built once and reused across zoom buckets (as in Zathura);
/// otherwise the page runs directly. `cookie_hook` receives the live
/// cookie pointer while it runs (0 when done) so a canceller on another
/// thread can abort the run mid-execution.
pub fn rasterize_mupdf_page(
    doc: &Document,
    mupdf_page_idx: usize,
    target_w: u32,
    target_h: u32,
    should_abort: &dyn Fn() -> bool,
    list_slot: &mut Option<mupdf::DisplayList>,
    cookie_hook: &dyn Fn(usize),
) -> Result<Option<Vec<u8>>> {
    if should_abort() {
        return Ok(None);
    }
    let w = target_w.max(1);
    let h = target_h.max(1);
    let page = doc.load_page(mupdf_page_idx as i32)?;
    let bounds = page.bounds()?;
    if should_abort() {
        return Ok(None);
    }
    // Layout pins for the cross-thread abort write (mailbox.rs):
    // mupdf 0.8's Cookie is a single-field (*mut fz_cookie) wrapper
    // and fz_cookie.abort is its first field. If upstream changes
    // either layout, these asserts fail to compile instead of
    // corrupting memory at runtime.
    const _: () = assert!(std::mem::size_of::<Cookie>() == std::mem::size_of::<usize>());
    const _: () = assert!(std::mem::align_of::<Cookie>() == std::mem::align_of::<usize>());
    let cookie = Cookie::new()?;
    cookie_hook(&cookie as *const Cookie as usize);
    // Declared after `cookie` so it drops (and unregisters) first:
    // on the panic path the registry entry is removed before
    // `Cookie::drop` frees the allocation, so no abort can write
    // through a dangling pointer.
    struct CookieGuard<'a>(&'a dyn Fn(usize), std::cell::Cell<bool>);
    impl Drop for CookieGuard<'_> {
        fn drop(&mut self) {
            if self.1.get() {
                (self.0)(0);
            }
        }
    }
    let guard = CookieGuard(cookie_hook, std::cell::Cell::new(true));
    let run_result = rasterize_with_cookie(&cookie, &page, w, h, &bounds, list_slot, should_abort);
    // Unregister before the cookie drops: the registry must never hold
    // a dangling pointer.
    guard.1.set(false);
    cookie_hook(0);
    let pixmap = run_result?;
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

/// Build a display list by recording contents+annotations through a
/// `DisplayListDevice` with the job cookie, so the *build* is also
/// cancellable mid-run (the crate's `Page::to_display_list` takes no
/// cookie). Returns None on error or abort — a partially recorded
/// list is never cached. Byte-identical replay vs the direct path is
/// covered by tests/engine.rs (`via_list == direct_big`).
fn build_display_list(page: &mupdf::Page, cookie: &Cookie) -> Option<DisplayList> {
    let bounds = page.bounds().ok()?;
    let mut list = DisplayList::new(bounds).ok()?;
    let dev = Device::from_display_list(&mut list).ok()?;
    let built = page
        .run_contents_with_cookie(&dev, &Matrix::IDENTITY, cookie)
        .and_then(|()| page.run_annotations_with_cookie(&dev, &Matrix::IDENTITY, cookie));
    drop(dev);
    if built.is_err() || cookie.incomplete() {
        return None;
    }
    Some(list)
}

fn rasterize_with_cookie(
    cookie: &Cookie,
    page: &mupdf::Page,
    w: u32,
    h: u32,
    bounds: &mupdf::Rect,
    list_slot: &mut Option<mupdf::DisplayList>,
    should_abort: &dyn Fn() -> bool,
) -> Result<mupdf::Pixmap> {
    let cs = Colorspace::device_rgb();
    let mut pixmap = Pixmap::new_with_w_h(&cs, w as i32, h as i32, true)?;
    pixmap.clear_with(255)?;
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);
    let sx = w as f32 / bw;
    let sy = h as f32 / bh;
    let mut ctm = Matrix::new_translate(-bounds.x0, -bounds.y0);
    ctm.concat(Matrix::new_scale(sx, sy));
    let device = Device::from_pixmap(&pixmap)?;
    // MuPDF abort breaks the recording loop WITHOUT setting the
    // cookie's incomplete flag, so a build aborted mid-way yields a
    // partial list that looks successful. Only cache the list when
    // the job was never aborted (should_abort includes the mailbox's
    // aborted-mark); a partial list would replay as a truncated page.
    if list_slot.is_none()
        && !should_abort()
        && let Some(list) = build_display_list(page, cookie)
        && !should_abort()
        && !cookie.incomplete()
    {
        *list_slot = Some(list);
    }
    if let Some(list) = list_slot.as_ref() {
        list.run_with_cookie(&device, &ctm, mupdf::Rect::INF, cookie)?;
    } else {
        page.run_contents_with_cookie(&device, &ctm, cookie)?;
        page.run_annotations_with_cookie(&device, &ctm, cookie)?;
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
                DestinationKind::FitR { left, bottom, .. } => (
                    Some(((left - tb_x0) / tb_w).clamp(0.0, 1.0)),
                    Some(((bottom - tb_y0) / tb_h).clamp(0.0, 1.0)),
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
    if rgba.len() < expected {
        return Err(LeafError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("rgba buffer too short: {} < {expected}", rgba.len()),
        )));
    }
    for row in 0..(height as usize) {
        let src_off = row * row_bytes;
        let dst_off = row * stride;
        dst[dst_off..dst_off + row_bytes].copy_from_slice(&rgba[src_off..src_off + row_bytes]);
    }
    let path_str = path.to_string_lossy();
    pixmap.save_as(path_str.as_ref(), ImageFormat::PNG)?;
    Ok(())
}
