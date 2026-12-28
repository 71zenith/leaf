use std::io::Write;
use std::path::Path;

/// Encode mono `f32` PCM samples (`[-1.0, 1.0]`) as a 16-bit PCM RIFF/WAVE file.
pub fn write_mono_wav_16bit(path: &Path, samples: &[f32], sample_rate: u32) -> std::io::Result<()> {
    let mut buf = encode_mono_wav_16bit(samples, sample_rate);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    static WAV_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = WAV_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.{}.{seq}.wav.part",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("audio"),
        std::process::id(),
    ));
    let res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&buf)?;
        file.flush()?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    match &res {
        Ok(()) => tracing::info!(
            path = %path.display(),
            samples = samples.len(),
            sample_rate,
            "wrote WAV file"
        ),
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "WAV write failed; cleaning up partial file");
            if let Err(rm_err) = std::fs::remove_file(&tmp)
                && rm_err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %tmp.display(), error = %rm_err, "failed to remove partial WAV file");
            }
        }
    }
    buf.clear();
    res
}

/// Encode mono `f32` PCM samples (`[-1.0, 1.0]`) into an in-memory 16-bit PCM WAV byte vector.
fn encode_mono_wav_16bit(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let num_channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate: u32 = sample_rate
        .saturating_mul(num_channels as u32)
        .saturating_mul((bits_per_sample / 8) as u32);
    let block_align: u16 = num_channels * (bits_per_sample / 8);
    let max_samples = ((u32::MAX - 36) / 2) as usize;
    if samples.len() > max_samples {
        tracing::warn!(
            samples = samples.len(),
            max_samples,
            "WAV sample count exceeds RIFF cap; truncating"
        );
    }
    let clamped_samples = &samples[..samples.len().min(max_samples)];
    let data_len: u32 = (clamped_samples.len() * 2) as u32;
    let riff_len: u32 = 36u32.saturating_add(data_len);

    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&num_channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());

    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in clamped_samples {
        let clamped = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let pcm = (clamped * i16::MAX as f32).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_riff_wav_header_and_samples() {
        let bytes = encode_mono_wav_16bit(&[0.0, 1.0, -1.0], 24_000);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(bytes.len(), 44 + 6);
        let sr = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        assert_eq!(sr, 24_000);
        let data_len = u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]);
        assert_eq!(data_len, 6);
        let s0 = i16::from_le_bytes([bytes[44], bytes[45]]);
        let s1 = i16::from_le_bytes([bytes[46], bytes[47]]);
        let s2 = i16::from_le_bytes([bytes[48], bytes[49]]);
        assert_eq!(s0, 0);
        assert_eq!(s1, i16::MAX);
        assert_eq!(s2, -i16::MAX);
    }
}
