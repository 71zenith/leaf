use std::collections::HashMap;

/// Decode a standard base64 string (ignoring ASCII whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut pad = 0usize;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            buf[count] = 0;
            count += 1;
            pad += 1;
        } else {
            buf[count] = val(b).ok_or_else(|| format!("invalid base64 byte: {b}"))?;
            count += 1;
        }
        if count == 4 {
            let n = ((buf[0] as u32) << 18)
                | ((buf[1] as u32) << 12)
                | ((buf[2] as u32) << 6)
                | (buf[3] as u32);
            out.push((n >> 16) as u8);
            if pad < 2 {
                out.push((n >> 8) as u8);
            }
            if pad < 1 {
                out.push(n as u8);
            }
            count = 0;
            pad = 0;
        }
    }
    if count != 0 {
        return Err("truncated base64 input".to_owned());
    }
    Ok(out)
}

/// Convert an IEEE-754 binary16 (half-precision float) bit pattern to `f32`.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x03FF) as u32;

    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            // Subnormal binary16 -> normalized f32.
            let mut m = mant;
            let mut e = -1i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            let f32_exp = (127 - 15 + 1 + e) as u32;
            sign | (f32_exp << 23) | (m << 13)
        }
    } else if exp == 0x1F {
        sign | (0xFF << 23) | (mant << 13)
    } else {
        let f32_exp = exp + (127 - 15);
        sign | (f32_exp << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

/// Decode a base64-encoded little-endian float16 blob into `Vec<f32>`.
pub fn decode_f16_base64(input: &str) -> Result<Vec<f32>, String> {
    let bytes = decode_base64(input)?;
    if !bytes.len().is_multiple_of(2) {
        return Err(format!("f16 blob has odd byte length: {}", bytes.len()));
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| f16_to_f32(u16::from_le_bytes(*c)))
        .collect())
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let &b = data
            .get(*pos)
            .ok_or_else(|| "unexpected EOF in protobuf varint".to_owned())?;
        *pos += 1;
        result |= ((b & 0x7F) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 64 {
            return Err("protobuf varint overflow".to_owned());
        }
    }
}

fn skip_field(data: &[u8], pos: &mut usize, wire_type: u64) -> Result<(), String> {
    match wire_type {
        0 => {
            let _ = read_varint(data, pos)?;
            Ok(())
        }
        1 => {
            if *pos + 8 > data.len() {
                return Err("unexpected EOF in protobuf 64-bit field".to_owned());
            }
            *pos += 8;
            Ok(())
        }
        2 => {
            let len = read_varint(data, pos)? as usize;
            if *pos + len > data.len() {
                return Err("unexpected EOF in protobuf bytes field".to_owned());
            }
            *pos += len;
            Ok(())
        }
        5 => {
            if *pos + 4 > data.len() {
                return Err("unexpected EOF in protobuf 32-bit field".to_owned());
            }
            *pos += 4;
            Ok(())
        }
        other => Err(format!("unsupported protobuf wire type: {other}")),
    }
}

/// Minimal pure-Rust SentencePiece Unigram tokenizer parsed from a base64
/// serialized `ModelProto`.
pub struct SentencePieceTokenizer {
    pieces: HashMap<String, (i64, f32)>,
    byte_tokens: [Option<i64>; 256],
    unk_id: i64,
    max_piece_bytes: usize,
}

impl SentencePieceTokenizer {
    pub fn from_base64(b64: &str) -> Result<Self, String> {
        let proto = decode_base64(b64)?;
        Self::from_proto_bytes(&proto)
    }

    pub fn from_proto_bytes(data: &[u8]) -> Result<Self, String> {
        let mut pieces: HashMap<String, (i64, f32)> = HashMap::new();
        let mut byte_tokens: [Option<i64>; 256] = [None; 256];
        let mut unk_id: i64 = 0;
        let mut max_piece_bytes = 1usize;
        let mut id: i64 = 0;
        let mut pos = 0usize;

        while pos < data.len() {
            let tag = read_varint(data, &mut pos)?;
            let field = tag >> 3;
            let wire = tag & 0x07;
            if field == 1 && wire == 2 {
                let len = read_varint(data, &mut pos)? as usize;
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= data.len())
                    .ok_or_else(|| "truncated SentencePiece entry".to_owned())?;
                let mut sp_pos = pos;
                let mut piece = String::new();
                let mut score = 0.0f32;
                let mut piece_type = 1u64; // NORMAL

                while sp_pos < end {
                    let sp_tag = read_varint(data, &mut sp_pos)?;
                    let sp_field = sp_tag >> 3;
                    let sp_wire = sp_tag & 0x07;
                    match (sp_field, sp_wire) {
                        (1, 2) => {
                            let s_len = read_varint(data, &mut sp_pos)? as usize;
                            if sp_pos + s_len > end {
                                return Err("truncated SentencePiece string".to_owned());
                            }
                            piece =
                                String::from_utf8_lossy(&data[sp_pos..sp_pos + s_len]).into_owned();
                            sp_pos += s_len;
                        }
                        (2, 5) => {
                            if sp_pos + 4 > end {
                                return Err("truncated SentencePiece score".to_owned());
                            }
                            let arr = [
                                data[sp_pos],
                                data[sp_pos + 1],
                                data[sp_pos + 2],
                                data[sp_pos + 3],
                            ];
                            score = f32::from_le_bytes(arr);
                            sp_pos += 4;
                        }
                        (3, 0) => {
                            piece_type = read_varint(data, &mut sp_pos)?;
                        }
                        _ => skip_field(data, &mut sp_pos, sp_wire)?,
                    }
                }
                pos = end;

                match piece_type {
                    2 => unk_id = id, // UNKNOWN
                    6 => {
                        // BYTE token: `<0xXX>`
                        if let Some(hex) =
                            piece.strip_prefix("<0x").and_then(|s| s.strip_suffix('>'))
                            && let Ok(byte) = u8::from_str_radix(hex, 16)
                        {
                            byte_tokens[byte as usize] = Some(id);
                        }
                    }
                    1 => {
                        // NORMAL
                        max_piece_bytes = max_piece_bytes.max(piece.len());
                        pieces.insert(piece, (id, score));
                    }
                    _ => {}
                }
                id += 1;
            } else {
                skip_field(data, &mut pos, wire)?;
            }
        }

        if pieces.is_empty() {
            return Err("SentencePiece model contains no normal pieces".to_owned());
        }
        Ok(Self {
            pieces,
            byte_tokens,
            unk_id,
            max_piece_bytes,
        })
    }

    /// Encode text into SentencePiece token IDs using Viterbi max-score
    /// Unigram segmentation.
    pub fn encode(&self, text: &str) -> Vec<i64> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let mut normalized = String::with_capacity(trimmed.len() + 3);
        normalized.push('\u{2581}');
        let mut prev_ws = true;
        for ch in trimmed.chars() {
            if ch.is_whitespace() {
                if !prev_ws {
                    normalized.push('\u{2581}');
                    prev_ws = true;
                }
            } else {
                normalized.push(ch);
                prev_ws = false;
            }
        }

        let n = normalized.len();
        let mut dp = vec![f32::NEG_INFINITY; n + 1];
        let mut back: Vec<(usize, Option<i64>)> = vec![(0, None); n + 1];
        dp[0] = 0.0;

        let mut i = 0usize;
        while i < n {
            if dp[i].is_infinite() {
                i += 1;
                continue;
            }
            let ch = normalized[i..].chars().next().expect("valid char boundary");
            let ch_end = i + ch.len_utf8();

            let limit = (i + self.max_piece_bytes).min(n);
            let mut matched_any = false;
            let mut j = ch_end;
            while j <= limit {
                if normalized.is_char_boundary(j)
                    && let Some(&(tok_id, score)) = self.pieces.get(&normalized[i..j])
                {
                    let cand = dp[i] + score;
                    if cand > dp[j] {
                        dp[j] = cand;
                        back[j] = (i, Some(tok_id));
                    }
                    matched_any = true;
                }
                j += 1;
            }
            if !matched_any || dp[ch_end].is_infinite() {
                let fallback_score = dp[i] - 10.0;
                if fallback_score > dp[ch_end] {
                    dp[ch_end] = fallback_score;
                    back[ch_end] = (i, None);
                }
            }
            i = ch_end;
        }

        let mut rev_tokens = Vec::new();
        let mut cur = n;
        while cur > 0 {
            let (prev, tok_opt) = back[cur];
            match tok_opt {
                Some(tok_id) => rev_tokens.push(tok_id),
                None => {
                    let bytes = &normalized.as_bytes()[prev..cur];
                    let mut pushed = false;
                    for &b in bytes.iter().rev() {
                        if let Some(bt) = self.byte_tokens[b as usize] {
                            rev_tokens.push(bt);
                            pushed = true;
                        }
                    }
                    if !pushed {
                        rev_tokens.push(self.unk_id);
                    }
                }
            }
            cur = prev;
        }
        rev_tokens.reverse();
        rev_tokens
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_f16_decode() {
        assert_eq!(decode_base64("SGVsbG8=").unwrap(), b"Hello");
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-6);
        assert!((f16_to_f32(0xC000) - (-2.0)).abs() < 1e-6);
        assert_eq!(f16_to_f32(0x0000), 0.0);
    }

    #[test]
    fn sentencepiece_viterbi_encodes_longest_high_score_piece() {
        let mut pieces = HashMap::new();
        pieces.insert("\u{2581}hello".to_owned(), (10, -1.0));
        pieces.insert("\u{2581}".to_owned(), (1, -5.0));
        pieces.insert("h".to_owned(), (2, -5.0));
        pieces.insert("e".to_owned(), (3, -5.0));
        let tok = SentencePieceTokenizer {
            pieces,
            byte_tokens: [None; 256],
            unk_id: 0,
            max_piece_bytes: 16,
        };
        assert_eq!(tok.encode("hello"), vec![10]);
    }
}
