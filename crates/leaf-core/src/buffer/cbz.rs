use std::cmp::Ordering;
use std::fs::File;
use std::path::Path;

use zip::ZipArchive;

use crate::error::{LeafError, Result};

const MUPDF_CBZ_EXTS: &[&str] = &[
    ".bmp", ".gif", ".hdp", ".j2k", ".jb2", ".jbig2", ".jp2", ".jpeg", ".jpg", ".jpx", ".jxr",
    ".pam", ".pbm", ".pgm", ".pkm", ".png", ".pnm", ".ppm", ".tif", ".tiff", ".wdp",
];

#[derive(Debug, Clone)]
pub struct CbzIndex {
    /// Maps logical page index -> MuPDF internal page index.
    pub page_remap: Vec<usize>,
    /// Logical filenames for diagnostics/display.
    pub logical_names: Vec<String>,
}

/// Read only the ZIP central directory of a `.cbz` archive (zero image decoding),
/// mirror MuPDF's internal `mucbz.c` index order, filter `__MACOSX` / `._*` junk
/// and non-image entries, and sort logical pages using `natord`.
pub fn build_cbz_page_remap(path: &Path) -> Result<CbzIndex> {
    let file = File::open(path)?;
    let archive = ZipArchive::new(file)?;

    // Raw central-directory names: MuPDF compares the raw CD bytes, so
    // invalid-UTF-8 / CP437 names must neither be dropped (`file_names()`
    // + flatten) nor recoded (B-CBZ2). Lossy decoding is used only for
    // extension/junk filtering and display names. NOTE (B-CBZ3): zip 9.9
    // stores entries in an IndexMap keyed by raw name, so duplicate CD
    // names still collapse inside the crate; mirroring MuPDF counting
    // duplicates would need a manual CD parse.
    let mut mupdf_entries: Vec<(Vec<u8>, String)> = Vec::with_capacity(archive.len());
    for raw in archive.file_names_raw() {
        let name = String::from_utf8_lossy(raw).into_owned();
        if has_cbz_image_ext(&name) {
            mupdf_entries.push((raw.to_vec(), name));
        }
    }

    // Mirror MuPDF's `cbz_create_page_list` qsort order so we know each entry's
    // exact internal MuPDF page index. Rust `sort_by` is stable, preserving
    // central-directory order for comparator-equal names — matching glibc
    // qsort's mergesort (also stable in practice) far better than imposing
    // an invented byte-order tiebreak would (B-CBZ4, corrected round).
    // Positional: the enumeration index IS the MuPDF index; no name lookup.
    mupdf_entries.sort_by(|a, b| mupdf_cbz_strnatcmp_bytes(&a.0, &b.0));

    let mut clean: Vec<(usize, Vec<u8>, String)> = mupdf_entries
        .into_iter()
        .enumerate()
        .map(|(mu_idx, (raw, name))| (mu_idx, raw, name))
        .filter(|(_, _, name)| !is_junk_cbz_entry(name))
        .collect();

    clean.sort_by(|a, b| {
        natord::compare_ignore_case(&a.2, &b.2).then_with(|| raw_name_tiebreak(&a.1, &b.1))
    });

    if clean.is_empty() {
        return Err(LeafError::UnsupportedDocument(format!(
            "No comic image entries found in {}",
            path.display()
        )));
    }

    let page_remap: Vec<usize> = clean.iter().map(|(mu_idx, _, _)| *mu_idx).collect();
    let logical_names: Vec<String> = clean.into_iter().map(|(_, _, name)| name).collect();
    Ok(CbzIndex {
        page_remap,
        logical_names,
    })
}

fn has_cbz_image_ext(name: &str) -> bool {
    if name.ends_with('/') {
        return false;
    }
    let Some(dot) = name.rfind('.') else {
        return false;
    };
    let ext = &name[dot..];
    MUPDF_CBZ_EXTS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

fn is_junk_cbz_entry(name: &str) -> bool {
    if name.starts_with("__MACOSX/")
        || name.starts_with("__MACOSX\\")
        || name.contains("/__MACOSX/")
        || name.contains("\\__MACOSX\\")
    {
        return true;
    }
    let file_part = name.rsplit(['/', '\\']).next().unwrap_or(name);
    file_part.starts_with("._")
}

/// Deterministic tiebreak for the *logical* (display) order only: raw byte
/// length, then raw bytes. Never used for the MuPDF-index order (see above).
fn raw_name_tiebreak(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Exact port of MuPDF `mucbz.c::cbz_strnatcmp` for deterministic index correlation.
#[allow(dead_code)]
fn mupdf_cbz_strnatcmp(a: &str, b: &str) -> Ordering {
    mupdf_cbz_strnatcmp_bytes(a.as_bytes(), b.as_bytes())
}

/// Bytewise form of [`mupdf_cbz_strnatcmp`]: operates on raw CD name bytes,
/// mirroring MuPDF comparing the undecoded `char *` names.
fn mupdf_cbz_strnatcmp_bytes(ab: &[u8], bb: &[u8]) -> Ordering {
    let mut i = 0usize;
    let mut j = 0usize;

    while i < ab.len() || j < bb.len() {
        let ca = ab.get(i).copied().unwrap_or(0);
        let cb = bb.get(j).copied().unwrap_or(0);

        let (x, y): (i32, i32) = if ca.is_ascii_digit() && cb.is_ascii_digit() {
            // MuPDF accumulates digit runs in C `int`; wrapping mirrors the
            // compiled overflow semantics (B-CBZ5).
            let mut vx: i32 = (ca - b'0') as i32;
            i += 1;
            while i < ab.len() && ab[i].is_ascii_digit() {
                vx = vx.wrapping_mul(10).wrapping_add((ab[i] - b'0') as i32);
                i += 1;
            }
            let mut vy: i32 = (cb - b'0') as i32;
            j += 1;
            while j < bb.len() && bb[j].is_ascii_digit() {
                vy = vy.wrapping_mul(10).wrapping_add((bb[j] - b'0') as i32);
                j += 1;
            }
            (vx, vy)
        } else {
            i += usize::from(i < ab.len());
            j += usize::from(j < bb.len());
            // MuPDF compares `toupper` of signed `char`: bytes >= 0x80 are
            // negative, so e.g. "é.png" (0xC3...) sorts before "z.png" (B-CBZ1).
            (
                ca.to_ascii_uppercase() as i8 as i32,
                cb.to_ascii_uppercase() as i8 as i32,
            )
        };

        match x.cmp(&y) {
            Ordering::Equal => {}
            non_eq => return non_eq,
        }
    }

    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_ascii_bytes_compare_signed() {
        // MuPDF compares signed char: 0xC3 (é lead byte) is negative, so é < z.
        assert_eq!(mupdf_cbz_strnatcmp("é.png", "z.png"), Ordering::Less);
        assert_eq!(
            mupdf_cbz_strnatcmp_bytes("é.png".as_bytes(), b"z.png"),
            Ordering::Less
        );
        assert_eq!(mupdf_cbz_strnatcmp("z.png", "é.png"), Ordering::Greater);
    }

    #[test]
    fn ascii_natural_sort() {
        assert_eq!(mupdf_cbz_strnatcmp("2.png", "10.png"), Ordering::Less);
        assert_eq!(mupdf_cbz_strnatcmp("10.png", "2.png"), Ordering::Greater);
        assert_eq!(mupdf_cbz_strnatcmp("a2.png", "a10.png"), Ordering::Less);
        assert_eq!(mupdf_cbz_strnatcmp("a10.png", "a10.png"), Ordering::Equal);
    }

    #[test]
    fn digit_run_wraps_like_c_int() {
        // 2147483648 overflows i32 to -2147483648 (MuPDF C int), sorting before 0.
        assert_eq!(
            mupdf_cbz_strnatcmp("2147483648.png", "0.png"),
            Ordering::Less
        );
    }

    #[test]
    fn junk_filter_backslash() {
        assert!(is_junk_cbz_entry("__MACOSX\\._1.png"));
        assert!(is_junk_cbz_entry("dir\\._1.png"));
        assert!(is_junk_cbz_entry("dir/__MACOSX/._1.png"));
        assert!(is_junk_cbz_entry("dir\\__MACOSX\\._1.png"));
        assert!(!is_junk_cbz_entry("dir\\1.png"));
        assert!(!is_junk_cbz_entry("dir/1.png"));
    }

    #[test]
    fn raw_tiebreak_is_deterministic() {
        // Comparator-equal under natcmp, ordered by length then raw bytes.
        assert_eq!(mupdf_cbz_strnatcmp("A.png", "a.png"), Ordering::Equal);
        assert_eq!(raw_name_tiebreak(b"A.png", b"a.png"), Ordering::Less);
        assert_eq!(raw_name_tiebreak(b"1.png", b"001.png"), Ordering::Less);
    }
}
