use std::cmp::Ordering;
use std::fs::File;
use std::path::Path;

use crate::error::{LeafError, Result};

const MUPDF_CBZ_EXTS: &[&str] = &[
    ".bmp", ".gif", ".hdp", ".j2k", ".jb2", ".jbig2", ".jp2", ".jpeg", ".jpg", ".jpx", ".jxr",
    ".pam", ".pbm", ".pgm", ".pkm", ".png", ".pnm", ".ppm", ".tif", ".tiff", ".wdp",
];

#[derive(Debug, Clone)]
pub struct CbzIndex {
    /// Maps logical page index -> MuPDF internal page index.
    pub page_remap: Vec<usize>,
}

/// Map a logical page through a CBZ remap to its MuPDF page index;
/// identity when there is no remap (or it is out of range).
pub(crate) fn remap_page_index(remap: Option<&[usize]>, logical_page: usize) -> usize {
    remap
        .and_then(|pages| pages.get(logical_page).copied())
        .unwrap_or(logical_page)
}

/// Build the logical-page remap from the ZIP central directory alone (no image
/// decoding), mirroring MuPDF's `mucbz.c` order while filtering junk and sorting with `natord`.
pub fn build_cbz_page_remap(path: &Path) -> Result<CbzIndex> {
    let mupdf_names = read_mupdf_entry_names(path)?;
    let total_entries = mupdf_names.len();
    let mut mupdf_entries: Vec<(Vec<u8>, String)> = Vec::with_capacity(total_entries);
    for raw in mupdf_names {
        let name = String::from_utf8_lossy(&raw).into_owned();
        if has_cbz_image_ext(&name) {
            mupdf_entries.push((raw, name));
        }
    }
    let image_entries = mupdf_entries.len();

    // Mirror MuPDF's `cbz_create_page_list` order so each entry's internal page index is exact.
    mupdf_entries.sort_by(|a, b| mupdf_cbz_strnatcmp_bytes(&a.0, &b.0));

    let mut clean: Vec<(usize, Vec<u8>, String)> = mupdf_entries
        .into_iter()
        .enumerate()
        .map(|(mupdf_page_idx, (raw, name))| (mupdf_page_idx, raw, name))
        .filter(|(_, _, name)| !is_junk_cbz_entry(name))
        .collect();
    let filtered = image_entries.saturating_sub(clean.len());

    clean.sort_by(|a, b| {
        natord::compare_ignore_case(&a.2, &b.2).then_with(|| raw_name_tiebreak(&a.1, &b.1))
    });

    if clean.is_empty() {
        tracing::warn!(
            path = %path.display(),
            total_entries,
            image_entries,
            filtered,
            "CBZ archive contains no valid comic image entries"
        );
        return Err(LeafError::UnsupportedDocument(format!(
            "No comic image entries found in {}",
            path.display()
        )));
    }

    tracing::debug!(
        path = %path.display(),
        total_entries,
        image_entries,
        filtered,
        pages = clean.len(),
        "built CBZ page remap"
    );

    let page_remap: Vec<usize> = clean
        .iter()
        .map(|(mupdf_page_idx, _, _)| *mupdf_page_idx)
        .collect();
    Ok(CbzIndex { page_remap })
}

/// Encode a codepoint as UTF-8 the way MuPDF's unescape does (surrogates
/// D800-DFFF stay CESU-8: their raw 3-byte form).
fn encode_cesu8(out: &mut Vec<u8>, uni: u32) {
    if uni < 0x80 {
        out.push(uni as u8);
    } else if uni < 0x800 {
        out.push(0xC0 | ((uni >> 6) as u8));
        out.push(0x80 | ((uni & 0x3F) as u8));
    } else if uni < 0x10000 {
        out.push(0xE0 | ((uni >> 12) as u8));
        out.push(0x80 | (((uni >> 6) & 0x3F) as u8));
        out.push(0x80 | ((uni & 0x3F) as u8));
    } else {
        out.push(0xF0 | ((uni >> 18) as u8));
        out.push(0x80 | (((uni >> 12) & 0x3F) as u8));
        out.push(0x80 | (((uni >> 6) & 0x3F) as u8));
        out.push(0x80 | ((uni & 0x3F) as u8));
    }
}

/// Decode a raw CD entry name like MuPDF's `unzip.c`: without the UTF-8 flag,
/// unescape `#Uxxxx`/`#Lxxxxxx` and re-encode high bytes as U+0080..U+00FF;
/// with the flag, take the name as-is.
fn unescape_mupdf_name(raw: &[u8]) -> Vec<u8> {
    fn unhex(c: u8) -> Option<u32> {
        match c {
            b'0'..=b'9' => Some((c - b'0') as u32),
            b'a'..=b'f' => Some((c - b'a' + 10) as u32),
            b'A'..=b'F' => Some((c - b'A' + 10) as u32),
            _ => None,
        }
    }
    fn hex_at(raw: &[u8], at: usize, n: usize) -> Option<u32> {
        let mut v: u32 = 0;
        for k in 0..n {
            v = v * 16 + unhex(*raw.get(at + k)?)?;
        }
        Some(v)
    }
    let mut out: Vec<u8> = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let c = raw[i];
        if c == b'#'
            && raw.get(i + 1) == Some(&b'U')
            && i + 6 <= raw.len()
            && let Some(uni) = hex_at(raw, i + 2, 4)
        {
            if uni == 0 {
                break; // C-string truncation, as in MuPDF.
            }
            encode_cesu8(&mut out, uni);
            i += 6;
            continue;
        }
        if c == b'#'
            && raw.get(i + 1) == Some(&b'L')
            && i + 8 <= raw.len()
            && let Some(uni) = hex_at(raw, i + 2, 6)
        {
            if uni == 0 {
                break;
            }
            if uni <= 0x10FFFF {
                encode_cesu8(&mut out, uni);
                i += 8;
                continue;
            }
            // Illegal codepoint: MuPDF leaves the escape literal.
            out.extend_from_slice(&raw[i..i + 8]);
            i += 8;
            continue;
        }
        if c >= 0x80 {
            // Codepoint U+0080..=U+00FF re-encoded as UTF-8.
            out.push(0xC0 | (c >> 6));
            out.push(0x80 | (c & 0x3F));
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// Read central-directory entry names decoded as MuPDF does: `#U` unescape under
/// the general-purpose flag, then an unconditional 0x7075 (Unicode Path) override
/// when its version byte is 1.
fn read_mupdf_entry_names(path: &Path) -> Result<Vec<Vec<u8>>> {
    use std::io::{Read, Seek, SeekFrom};
    pub(crate) fn unsupported(path: &Path) -> crate::error::LeafError {
        LeafError::UnsupportedDocument(format!("Invalid ZIP archive: {}", path.display()))
    }
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len < 22 {
        return Err(unsupported(path));
    }
    let tail_len = len.min(22 + 65_536);
    let mut tail = vec![0u8; tail_len as usize];
    file.seek(SeekFrom::End(-(tail_len as i64)))?;
    file.read_exact(&mut tail)?;
    let sig: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    let tail_base = len - tail_len;
    let Some(eocd) = (0..=tail.len().saturating_sub(22)).rev().find_map(|rel| {
        if tail[rel..rel + 4] != sig {
            return None;
        }
        let comment_len = u16::from_le_bytes([tail[rel + 20], tail[rel + 21]]) as u64;
        let abs = tail_base + rel as u64;
        (abs + 22 + comment_len == len).then_some(abs)
    }) else {
        return Err(unsupported(path));
    };
    let u16_at = |file: &mut File, off: u64| -> Result<u16> {
        let mut b = [0u8; 2];
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(&mut b)?;
        Ok(u16::from_le_bytes(b))
    };
    let u32_at = |file: &mut File, off: u64| -> Result<u32> {
        let mut b = [0u8; 4];
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    };
    let u64_at = |file: &mut File, off: u64| -> Result<u64> {
        let mut b = [0u8; 8];
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    };
    let mut count = u16_at(&mut file, eocd + 10)? as u64;
    let mut cd_offset = u32_at(&mut file, eocd + 16)? as u64;
    if count == 0xFFFF || cd_offset == 0xFFFF_FFFF {
        // ZIP64 locator sits 20 bytes before the EOCD.
        let Some(locator_offset) = eocd.checked_sub(20) else {
            return Err(unsupported(path));
        };
        if u32_at(&mut file, locator_offset)? != 0x0706_4b50 {
            return Err(unsupported(path));
        }
        let locator_rec_pos = locator_offset
            .checked_add(8)
            .ok_or_else(|| unsupported(path))?;
        let zip64_record_offset = u64_at(&mut file, locator_rec_pos)?;
        if u32_at(&mut file, zip64_record_offset)? != 0x0606_4b50 {
            return Err(unsupported(path));
        }
        if count == 0xFFFF {
            let count_pos = zip64_record_offset
                .checked_add(32)
                .ok_or_else(|| unsupported(path))?;
            count = u64_at(&mut file, count_pos)?;
        }
        if cd_offset == 0xFFFF_FFFF {
            let cd_pos = zip64_record_offset
                .checked_add(48)
                .ok_or_else(|| unsupported(path))?;
            cd_offset = u64_at(&mut file, cd_pos)?;
        }
    }
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut names = Vec::with_capacity((count as usize).min(4096));
    let mut extra = Vec::new();
    reader.seek(SeekFrom::Start(cd_offset))?;
    for idx in 0..count {
        let mut header = [0u8; 46];
        if let Err(err) = reader.read_exact(&mut header) {
            tracing::warn!(
                path = %path.display(),
                entry_idx = idx,
                expected = count,
                %err,
                "truncated CBZ central directory header; stopping scan"
            );
            break;
        }
        if u32::from_le_bytes([header[0], header[1], header[2], header[3]]) != 0x0201_4b50 {
            tracing::warn!(
                path = %path.display(),
                entry_idx = idx,
                expected = count,
                "unexpected CBZ central directory signature; stopping scan"
            );
            break;
        }
        let flags = u16::from_le_bytes([header[8], header[9]]);
        let name_len = u16::from_le_bytes([header[28], header[29]]) as usize;
        let extra_len = u16::from_le_bytes([header[30], header[31]]) as usize;
        let comment_len = u16::from_le_bytes([header[32], header[33]]) as usize;
        let mut name = vec![0u8; name_len];
        reader.read_exact(&mut name)?;
        extra.resize(extra_len, 0);
        reader.read_exact(&mut extra)?;
        if comment_len > 0 {
            reader.seek_relative(comment_len as i64)?;
        }
        if flags & (1 << 11) == 0 {
            name = unescape_mupdf_name(&name);
        }
        // 0x7075 Unicode Path: MuPDF applies it unconditionally
        // (version byte 1, CRC value read but never compared).
        let mut at = 0usize;
        while at + 4 <= extra.len() {
            let id = u16::from_le_bytes([extra[at], extra[at + 1]]);
            let size = u16::from_le_bytes([extra[at + 2], extra[at + 3]]) as usize;
            let data_start = at + 4;
            let data_end = (data_start + size).min(extra.len());
            if id == 0x7075
                && size > 5
                && extra.get(data_start) == Some(&1)
                && data_start + 5 <= data_end
            {
                name = extra[data_start + 5..data_end].to_vec();
            }
            at = data_start + size;
        }
        // MuPDF treats names as C strings: embedded NUL truncates.
        if let Some(nul) = name.iter().position(|&b| b == 0) {
            name.truncate(nul);
        }
        names.push(name);
    }
    Ok(names)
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

/// Bytewise form of `cbz_strnatcmp`: operates on raw CD name bytes,
/// mirroring MuPDF comparing the undecoded `char *` names.
fn mupdf_cbz_strnatcmp_bytes(first: &[u8], second: &[u8]) -> Ordering {
    let mut i = 0usize;
    let mut j = 0usize;

    while i < first.len() || j < second.len() {
        let ca = first.get(i).copied().unwrap_or(0);
        let cb = second.get(j).copied().unwrap_or(0);

        let (x, y): (i32, i32) = if ca.is_ascii_digit() && cb.is_ascii_digit() {
            // MuPDF accumulates digit runs in C `int`, so mirror its wrapping overflow.
            let mut vx: i32 = (ca - b'0') as i32;
            i += 1;
            while i < first.len() && first[i].is_ascii_digit() {
                vx = vx.wrapping_mul(10).wrapping_add((first[i] - b'0') as i32);
                i += 1;
            }
            let mut vy: i32 = (cb - b'0') as i32;
            j += 1;
            while j < second.len() && second[j].is_ascii_digit() {
                vy = vy.wrapping_mul(10).wrapping_add((second[j] - b'0') as i32);
                j += 1;
            }
            (vx, vy)
        } else {
            i += usize::from(i < first.len());
            j += usize::from(j < second.len());
            // MuPDF compares `toupper` of signed `char`, so bytes >= 0x80 sort
            // before ASCII (e.g. "é.png" before "z.png").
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

    fn mupdf_cbz_strnatcmp(a: &str, b: &str) -> Ordering {
        mupdf_cbz_strnatcmp_bytes(a.as_bytes(), b.as_bytes())
    }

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
    fn mupdf_unescape_hash_u_and_high_bytes() {
        // Info-ZIP #U00E9 = U+00E9 (é) as UTF-8.
        assert_eq!(
            unescape_mupdf_name(b"caf#U00E9 1.png"),
            "caf\u{e9} 1.png".as_bytes()
        );
        // Literal high byte 0xE9 becomes U+00E9 UTF-8.
        assert_eq!(
            unescape_mupdf_name(b"caf\xe9.png"),
            "caf\u{e9}.png".as_bytes()
        );
        // #L with an illegal codepoint stays literal (MuPDF leaves it).
        assert_eq!(
            unescape_mupdf_name(b"a#L110000.png"),
            b"a#L110000.png".as_slice()
        );
        // Plain ASCII untouched; a lone '#' untouched.
        assert_eq!(unescape_mupdf_name(b"a#b 1.png"), b"a#b 1.png".as_slice());
    }

    #[test]
    fn raw_tiebreak_is_deterministic() {
        // Comparator-equal under natcmp, ordered by length then raw bytes.
        assert_eq!(mupdf_cbz_strnatcmp("A.png", "a.png"), Ordering::Equal);
        assert_eq!(raw_name_tiebreak(b"A.png", b"a.png"), Ordering::Less);
        assert_eq!(raw_name_tiebreak(b"1.png", b"001.png"), Ordering::Less);
    }
}
