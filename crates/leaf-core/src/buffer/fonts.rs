use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use mupdf::Font;

// Font loading: font-kit matching plus a cache (upstream rescans fontconfig per call,
// so system-fonts stays off), and coverage-based fallback/CJK hooks upstream lacks on Linux.
use mupdf::font_loader::{FontHints, FontLoader as MupdfFontLoader};

fn lock<'a, T>(mutex: &'a Mutex<T>, name: &str) -> MutexGuard<'a, T> {
    mutex.lock().expect(name)
}

thread_local! {
    // One fontconfig source per thread: creating one per lookup rescans every font
    // (the EPUB-open stall).
    static FONT_SOURCE: font_kit::source::SystemSource =
        font_kit::source::SystemSource::new();
    // Active only while the current thread is inside an EPUB open/layout/render
    // call, so `[epub] font_family` never hijacks PDF font substitution.
    static EPUB_FONT_SCOPE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) struct EpubFontScope;

impl EpubFontScope {
    pub(crate) fn enter() -> Self {
        EPUB_FONT_SCOPE_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        Self
    }
}

impl Drop for EpubFontScope {
    fn drop(&mut self) {
        EPUB_FONT_SCOPE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

#[derive(Clone)]
struct FontEntry {
    family: String,
    font_index: i32,
    data: Arc<Vec<u8>>,
}

impl FontEntry {
    fn font(&self) -> Option<Font> {
        match Font::from_bytes_with_index(&self.family, self.font_index, &self.data) {
            Ok(font) => Some(font),
            Err(err) => {
                tracing::warn!(family = %self.family, font_index = self.font_index, byte_len = self.data.len(), %err, "failed to instantiate MuPDF font from bytes");
                None
            }
        }
    }
}

type WeakFontEntry = (String, i32, std::sync::Weak<Vec<u8>>);
type DedupeMap = HashMap<(std::path::PathBuf, u32), WeakFontEntry>;
static ENTRY_DEDUPE: Mutex<Option<DedupeMap>> = Mutex::new(None);

fn entry_from_handle(handle: &font_kit::handle::Handle) -> Option<FontEntry> {
    use font_kit::handle::Handle;
    let font_index = match handle {
        Handle::Path { font_index, .. } | Handle::Memory { font_index, .. } => *font_index as i32,
    };
    // Share live file bytes per (path, index) via Weak: CJK collections are tens of MB
    // and fallback re-asks often, while dropped entries release memory immediately.
    if let Handle::Path {
        path,
        font_index: idx,
    } = handle
    {
        let key = (path.clone(), *idx);
        {
            let guard = lock(&ENTRY_DEDUPE, "font entry dedupe lock poisoned");
            if let Some(map) = guard.as_ref()
                && let Some((family, fidx, weak)) = map.get(&key)
                && let Some(data) = weak.upgrade()
            {
                return Some(FontEntry {
                    family: family.clone(),
                    font_index: *fidx,
                    data,
                });
            }
        }
        // Load outside the lock (tens of MB): a racing loader may
        // duplicate the work, but the lock is never held across I/O.
        let loaded = match handle.load() {
            Ok(loaded) => loaded,
            Err(err) => {
                tracing::debug!(path = %path.display(), font_index = *idx, %err, "failed to load font handle");
                return None;
            }
        };
        let entry = FontEntry {
            family: loaded.family_name(),
            font_index,
            data: loaded.copy_font_data()?,
        };
        let mut guard = lock(&ENTRY_DEDUPE, "font entry dedupe lock poisoned");
        let map = guard.get_or_insert_with(HashMap::new);
        map.retain(|_, (_, _, w)| w.strong_count() > 0);
        if let Some((family, fidx, weak)) = map.get(&key)
            && let Some(data) = weak.upgrade()
        {
            return Some(FontEntry {
                family: family.clone(),
                font_index: *fidx,
                data,
            });
        }
        map.insert(
            key,
            (
                entry.family.clone(),
                entry.font_index,
                Arc::downgrade(&entry.data),
            ),
        );
        return Some(entry);
    }
    let loaded = match handle.load() {
        Ok(loaded) => loaded,
        Err(err) => {
            tracing::debug!(font_index, %err, "failed to load in-memory font handle");
            return None;
        }
    };
    Some(FontEntry {
        family: loaded.family_name(),
        font_index,
        data: loaded.copy_font_data()?,
    })
}

fn load_named_entry(name: &str, hints: FontHints) -> Option<FontEntry> {
    FONT_SOURCE.with(|source| load_named_entry_with(source, name, hints))
}

fn load_named_entry_with(
    source: &font_kit::source::SystemSource,
    name: &str,
    hints: FontHints,
) -> Option<FontEntry> {
    use font_kit::family_name::FamilyName;
    use font_kit::properties::{Properties, Style, Weight};
    let handle = match source.select_by_postscript_name(name) {
        Ok(h) => h,
        Err(err) => {
            let mut stripped = name;
            for suffix in ["MT", "PS", "IdentityH"] {
                if let Some(s) = stripped.strip_suffix(suffix) {
                    stripped = s;
                }
            }
            tracing::trace!(name, stripped, %err, "postscript font lookup missed; trying family fallback");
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
            match source.select_best_match(&families, &props) {
                Ok(h) => h,
                Err(fallback_err) => {
                    tracing::debug!(name, stripped, %fallback_err, "font family fallback lookup failed");
                    return None;
                }
            }
        }
    };
    let entry = entry_from_handle(&handle)?;
    if hints.needs_exact_metrics
        && let Some(font) = entry.font()
        && ((hints.bold && !font.is_bold()) || (hints.italic && !font.is_italic()))
    {
        tracing::debug!(requested = name, matched_family = %entry.family, want_bold = hints.bold, got_bold = font.is_bold(), want_italic = hints.italic, got_italic = font.is_italic(), "dropping substituted font because exact metrics were required");
        return None;
    }
    Some(entry)
}

/// One representative codepoint per Unicode script (MuPDF ucdn ids), used
/// only to test glyph coverage when resolving fallback fonts.
fn script_sample(script: u32) -> Option<char> {
    Some(match script {
        // COMMON covers digits/punctuation/symbols; a Latin sample resolves to a broad
        // face (DejaVu-class) that covers most symbols books contain.
        0 | 1 => 'a',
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
    ALL_FAMILIES.get_or_init(|| match SystemSource::new().all_families() {
        Ok(families) => {
            tracing::debug!(count = families.len(), "enumerated system font families");
            families
        }
        Err(err) => {
            tracing::warn!(%err, "failed to enumerate system font families");
            Vec::new()
        }
    })
}

fn entry_with_glyph(
    sample: char,
    serif: bool,
    bold: bool,
    italic: bool,
    tokens: &[&str],
    allow_large: bool,
) -> Option<FontEntry> {
    FONT_SOURCE.with(|source| {
        entry_with_glyph_using(source, sample, serif, bold, italic, tokens, allow_large)
    })
}

fn entry_with_glyph_using(
    source: &font_kit::source::SystemSource,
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
    // Cap unranked probes so a missing script never parses hundreds of unrelated fonts.
    const MAX_UNRANKED_PROBES: usize = 12;

    // Try fontconfig generics before `all_families()`: one match resolves
    // Latin/Greek/Cyrillic/symbols without scanning the full family list.
    if !allow_large {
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
            let Ok(handle) = source.select_best_match(std::slice::from_ref(generic), &style_props)
            else {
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
    }

    let families = all_families();
    let covers = |family: &str, max_size: u64| -> Option<FontEntry> {
        let handle = source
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
            let lowercase_family = f.to_ascii_lowercase();
            tokens.iter().any(|t| lowercase_family.contains(t))
        })
        .collect();
    // Token order is priority: region tokens precede generic "cjk", so GB1-ranked
    // SC faces beat TC ones that merely contain "cjk".
    ranked.sort_by_key(|f| {
        let lowercase_family = f.to_ascii_lowercase();
        let token_pos = tokens
            .iter()
            .position(|t| lowercase_family.contains(t))
            .unwrap_or(usize::MAX);
        let is_serif = lowercase_family.contains("serif");
        let serif_rank = if serif {
            (!is_serif) as u8
        } else {
            is_serif as u8
        };
        (token_pos, serif_rank)
    });

    // CJK faces are giant collections, so size guards only burn ~1s of matching.
    let max_size = if allow_large { u64::MAX } else { SMALL };
    let found = ranked
        .iter()
        .find_map(|family| covers(family, max_size))
        .or_else(|| {
            families
                .iter()
                .take(MAX_UNRANKED_PROBES)
                .find_map(|f| covers(f, max_size))
        });
    if found.is_none() {
        tracing::debug!(
            codepoint = format_args!("U+{:04X}", sample as u32),
            serif,
            bold,
            italic,
            allow_large,
            "no fallback font found covering sample glyph"
        );
    }
    found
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
    // Fallback resolution rescans fontconfig families per call when uncached (seconds
    // on script-heavy EPUBs), so cache per (script, serif, bold, italic); entries share
    // one Arc of bytes, letting MuPDF's own cache avoid re-copying collections.
    fallback_cache: FallbackCache,
    cjk_cache: CjkCache,
}

type FallbackCache = Mutex<HashMap<(u32, bool, bool, bool), Option<FontEntry>>>;
type CjkCache = Mutex<HashMap<(String, u32, bool), Option<FontEntry>>>;

/// Cache-or-load shared by the loader's three caches: a hit (including a
/// cached miss) skips `load`; misses are inserted only under `capacity`.
fn cached_font<K: Eq + std::hash::Hash + Clone>(
    cache: &Mutex<HashMap<K, Option<FontEntry>>>,
    key: K,
    capacity: usize,
    lock_name: &str,
    load: impl FnOnce() -> Option<FontEntry>,
) -> Option<Font> {
    let cached = lock(cache, lock_name).get(&key).cloned();
    if let Some(cached) = cached {
        return cached.as_ref().and_then(FontEntry::font);
    }
    let entry = load();
    let mut guard = lock(cache, lock_name);
    if guard.len() < capacity {
        guard.insert(key, entry.clone());
    }
    entry.and_then(|entry| entry.font())
}

/// EPUB reading-font override (`[epub] font_family`), pushed by the
/// engine on config load/reload. `None` = publisher stacks decide.
static HAS_EPUB_FONT_OVERRIDE: AtomicBool = AtomicBool::new(false);
static EPUB_FONT_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);
type EpubFontOverrideCache = Mutex<Option<HashMap<(String, bool, bool), Option<FontEntry>>>>;
static EPUB_FONT_OVERRIDE_CACHE: EpubFontOverrideCache = Mutex::new(None);

pub fn set_epub_font_family(family: Option<String>) {
    let family = family.filter(|name| !name.trim().is_empty());
    let has_override = family.is_some();
    tracing::info!(family = ?family, has_override, "updating EPUB font family override");
    {
        // Store the family before publishing `HAS_EPUB_FONT_OVERRIDE` with Release
        // ordering, so workers never see `true` before the new string.
        let mut guard = lock(&EPUB_FONT_OVERRIDE, "epub font override lock poisoned");
        *guard = family;
        HAS_EPUB_FONT_OVERRIDE.store(has_override, Ordering::Release);
    }
    if let Some(map) = lock(
        &EPUB_FONT_OVERRIDE_CACHE,
        "epub font override cache lock poisoned",
    )
    .as_mut()
    {
        map.clear();
    }
}

/// Initialize the calling thread's fontconfig `SystemSource` eagerly (called
/// once on Worker 0 startup so the first EPUB open doesn't pay cold init).
pub(crate) fn prewarm_font_source() {
    init_mupdf_font_loader();
    FONT_SOURCE.with(|_| {});
}

impl MupdfFontLoader for CachingFontLoader {
    fn load_font(&self, name: &str, hints: FontHints) -> Option<Font> {
        // The reading-font override wins over the requested family, falling through
        // on miss; skip it when exact metrics are required (PDF substitution).
        let in_epub = EPUB_FONT_SCOPE_DEPTH.with(|d| d.get() > 0);
        let override_family = if !in_epub
            || hints.needs_exact_metrics
            || !HAS_EPUB_FONT_OVERRIDE.load(Ordering::Acquire)
        {
            None
        } else {
            lock(&EPUB_FONT_OVERRIDE, "epub font override lock poisoned").clone()
        };
        if let Some(family) = override_family {
            let override_key = (family.clone(), hints.bold, hints.italic);
            let cached = lock(
                &EPUB_FONT_OVERRIDE_CACHE,
                "epub font override cache lock poisoned",
            )
            .as_ref()
            .and_then(|map| map.get(&override_key).cloned());
            let entry = match cached {
                Some(entry) => entry,
                None => {
                    let entry = load_named_entry(&family, hints);
                    lock(
                        &EPUB_FONT_OVERRIDE_CACHE,
                        "epub font override cache lock poisoned",
                    )
                    .get_or_insert_with(HashMap::new)
                    .insert(override_key, entry.clone());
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
        cached_font(
            &self.cache,
            key,
            2048,
            "font loader cache lock poisoned",
            || load_named_entry(name, hints),
        )
    }

    fn load_fallback_font(&self, script: u32, _language: u32, hints: FontHints) -> Option<Font> {
        let key = (script, hints.serif, hints.bold, hints.italic);
        let allow_large = matches!(script, 24 | 32 | 33 | 34 | 35 | 36);
        cached_font(
            &self.fallback_cache,
            key,
            256,
            "font fallback cache lock poisoned",
            || {
                script_sample(script).and_then(|sample| {
                    entry_with_glyph(
                        sample,
                        hints.serif,
                        hints.bold,
                        hints.italic,
                        script_tokens(script),
                        allow_large,
                    )
                })
            },
        )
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
        // Region-correct ranking per ordering (GB1 -> SC faces first,
        // CNS1 -> TC first, Japan/Korea their own), not a generic CJK.
        let (sample, tokens): (char, &[&str]) = match ordering {
            CjkFontOrdering::AdobeJapan => (
                '\u{3042}',
                &[
                    "noto sans jp",
                    "noto serif jp",
                    "source han",
                    "ipaex",
                    "ipagothic",
                    "ipamincho",
                    "sarasa",
                    "japan",
                    "cjk",
                    "han",
                ],
            ),
            CjkFontOrdering::AdobeKorea => (
                '\u{d55c}',
                &[
                    "noto sans kr",
                    "noto serif kr",
                    "source han",
                    "nanum",
                    "sarasa",
                    "korea",
                    "cjk",
                    "han",
                ],
            ),
            CjkFontOrdering::AdobeGb => (
                '\u{4e2d}',
                &[
                    "noto sans sc",
                    "noto serif sc",
                    "source han",
                    "wenquanyi",
                    "wqy",
                    "sarasa",
                    "droid sans fallback",
                    "cjk",
                    "han",
                ],
            ),
            CjkFontOrdering::AdobeCns => (
                '\u{4e2d}',
                &[
                    "noto sans tc",
                    "noto serif tc",
                    "source han",
                    "wenquanyi",
                    "wqy",
                    "sarasa",
                    "droid sans fallback",
                    "cjk",
                    "han",
                ],
            ),
        };
        cached_font(
            &self.cjk_cache,
            key,
            64,
            "font CJK cache lock poisoned",
            || entry_with_glyph(sample, serif, false, false, tokens, true),
        )
    }
}

static FONT_LOADER_INIT: OnceLock<()> = OnceLock::new();

pub(crate) fn init_mupdf_font_loader() {
    FONT_LOADER_INIT.get_or_init(|| {
        tracing::debug!("initializing custom MuPDF font loader");
        mupdf::font_loader::set_font_loader(CachingFontLoader::default());
    });
}

/// Extract the font family name directly from in-memory TTF/OTF/TTC bytes via `font-kit`.
pub fn font_family_from_bytes(bytes: &[u8]) -> Option<String> {
    let font = font_kit::font::Font::from_bytes(Arc::new(bytes.to_vec()), 0).ok()?;
    let family = font.family_name();
    let trimmed = family.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Resolve the system fontconfig `monospace` font (Regular + Bold) in-process via `font-kit`.
pub fn resolve_system_monospace_font() -> Option<(String, Vec<Vec<u8>>)> {
    use font_kit::family_name::FamilyName;
    use font_kit::properties::{Properties, Weight};

    fn load_face(props: &Properties) -> Option<(String, Vec<u8>)> {
        FONT_SOURCE.with(|src| {
            let handle = src
                .select_best_match(&[FamilyName::Monospace], props)
                .ok()?;
            let font = handle.load().ok()?;
            let family = font.family_name();
            let trimmed = family.trim().to_owned();
            let bytes = font.copy_font_data()?;
            if trimmed.is_empty() || bytes.is_empty() {
                return None;
            }
            Some((trimmed, (*bytes).clone()))
        })
    }

    let (family, regular) = load_face(&Properties::new())?;
    let mut font_bytes = vec![regular];
    let bold_props = Properties::new().weight(Weight::BOLD).to_owned();
    if let Some((_, bold)) = load_face(&bold_props)
        && bold != font_bytes[0]
    {
        font_bytes.push(bold);
    }
    tracing::debug!(family = %family, faces = font_bytes.len(), "resolved system monospace font via font-kit");
    Some((family, font_bytes))
}
