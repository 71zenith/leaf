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

    let mut mupdf_entries: Vec<String> = Vec::with_capacity(archive.len());
    for name in archive.file_names().flatten() {
        if has_cbz_image_ext(&name) {
            mupdf_entries.push(name.into_owned());
        }
    }

    // Mirror MuPDF's `cbz_create_page_list` qsort order so we know each entry's
    // exact internal MuPDF page index.
    mupdf_entries.sort_by(|a, b| mupdf_cbz_strnatcmp(a, b));

    let mut clean: Vec<(usize, String)> = mupdf_entries
        .into_iter()
        .enumerate()
        .filter(|(_, name)| !is_junk_cbz_entry(name))
        .collect();

    clean.sort_by(|(_, a), (_, b)| natord::compare_ignore_case(a, b));

    if clean.is_empty() {
        return Err(LeafError::UnsupportedDocument(format!(
            "No comic image entries found in {}",
            path.display()
        )));
    }

    let (page_remap, logical_names): (Vec<usize>, Vec<String>) = clean.into_iter().unzip();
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
    if name.starts_with("__MACOSX/") || name.contains("/__MACOSX/") {
        return true;
    }
    let file_part = name.rsplit('/').next().unwrap_or(name);
    file_part.starts_with("._")
}

/// Exact port of MuPDF `mucbz.c::cbz_strnatcmp` for deterministic index correlation.
fn mupdf_cbz_strnatcmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0usize;
    let mut j = 0usize;

    while i < ab.len() || j < bb.len() {
        let ca = ab.get(i).copied().unwrap_or(0);
        let cb = bb.get(j).copied().unwrap_or(0);

        let (x, y) = if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut vx: i64 = (ca - b'0') as i64;
            i += 1;
            while i < ab.len() && ab[i].is_ascii_digit() {
                vx = vx.saturating_mul(10).saturating_add((ab[i] - b'0') as i64);
                i += 1;
            }
            let mut vy: i64 = (cb - b'0') as i64;
            j += 1;
            while j < bb.len() && bb[j].is_ascii_digit() {
                vy = vy.saturating_mul(10).saturating_add((bb[j] - b'0') as i64);
                j += 1;
            }
            (vx, vy)
        } else {
            i += usize::from(i < ab.len());
            j += usize::from(j < bb.len());
            (
                ca.to_ascii_uppercase() as i64,
                cb.to_ascii_uppercase() as i64,
            )
        };

        match x.cmp(&y) {
            Ordering::Equal => {}
            non_eq => return non_eq,
        }
    }

    Ordering::Equal
}
