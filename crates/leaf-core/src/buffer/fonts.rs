use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use mupdf::Font;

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

fn load_named_entry_with(
    src: &font_kit::source::SystemSource,
    name: &str,
    hints: FontHints,
) -> Option<FontEntry> {
    use font_kit::family_name::FamilyName;
    use font_kit::properties::{Properties, Style, Weight};
    let handle = match src.select_by_postscript_name(name) {
        Ok(h) => h,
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
            src.select_best_match(&families, &props).ok()?
        }
    };
    let entry = entry_from_handle(&handle)?;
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
        (token_pos, serif_rank)
    });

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
        return families.iter().filter_map(|f| covers(f, u64::MAX)).next();
    }

    // Fontconfig generics first: one match, usually the right small font.
    let generics: &[FamilyName] = if serif {
        &[
            FamilyName::Serif,
            FamilyName::SansSerif,
            FamilyName::Monospace,
        ]
    } else {
        &[
            FamilyName::SansSerif,
            FamilyName::Serif,
            FamilyName::Monospace,
        ]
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
            return Some(entry);
        }
    }

    // Small faces first for non-CJK scripts.
    for family in &ranked {
        if let Some(entry) = covers(family, SMALL) {
            return Some(entry);
        }
    }
    families.iter().filter_map(|f| covers(f, SMALL)).next()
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
    // uncached (seconds on script-heavy EPUBs). Cache the resolved
    // entry per (script, serif, bold, italic): FontEntry clones share
    // one Arc of bytes, and MuPDF's own font cache keyed on that same
    // buffer avoids re-copying collection bytes per call.
    fallback_cache: FallbackCache,
    cjk_cache: CjkCache,
}

type FallbackCache = Mutex<HashMap<(u32, bool, bool, bool), Option<FontEntry>>>;
type CjkCache = Mutex<HashMap<(String, u32, bool), Option<FontEntry>>>;

/// EPUB reading-font override (`[epub] font_family`), pushed by the
/// engine on config load/reload. `None` = publisher stacks decide.
static EPUB_FONT_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);
type EpubFontOverrideCache = Mutex<Option<HashMap<(bool, bool), Option<FontEntry>>>>;
static EPUB_FONT_OVERRIDE_CACHE: EpubFontOverrideCache = Mutex::new(None);

pub fn set_epub_font_family(family: Option<String>) {
    let fam = family.filter(|f| !f.trim().is_empty());
    *EPUB_FONT_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = fam;
    if let Some(map) = EPUB_FONT_OVERRIDE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        map.clear();
    }
}

impl MupdfFontLoader for CachingFontLoader {
    fn load_font(&self, name: &str, hints: FontHints) -> Option<Font> {
        // Reading-font override wins over the requested family; on
        // miss (family not installed) fall through to normal lookup.
        let override_family = EPUB_FONT_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(family) = override_family {
            let okey = (hints.bold, hints.italic);
            let hit = EPUB_FONT_OVERRIDE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|m| m.get(&okey).cloned());
            let entry = match hit {
                Some(entry) => entry,
                None => {
                    let entry = load_named_entry(&family, hints);
                    EPUB_FONT_OVERRIDE_CACHE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(HashMap::new)
                        .insert(okey, entry.clone());
                    entry
                }
            };
            if let Some(font) = entry.and_then(|e| e.font()) {
                return Some(font);
            }
        }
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

pub(crate) fn init_mupdf_font_loader() {
    FONT_LOADER_INIT.get_or_init(|| {
        mupdf::font_loader::set_font_loader(CachingFontLoader::default());
    });
}
