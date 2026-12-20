//! The only attachment-audio input to AVAudioPlayer is a rebuilt PCM WAV.
//! Neither an arbitrary container nor supplied chunks reach the decoder.
use std::fs::File;
use std::io::Read as _;

const LIMIT: u64 = 16 * 1024 * 1024;
const INVALID: &str = "Unsupported or damaged WAV. Use mono or stereo 16-bit PCM WAV.";
const TOO_LARGE: &str = "WAV exceeds the 16 MiB attachment preview limit.";

#[derive(Clone, Debug)]
pub(super) struct Wav {
    pub(super) bytes: std::sync::Arc<[u8]>,
    pub(super) duration: f64,
}

pub(super) fn load(file: File) -> Result<Wav, String> {
    if file.metadata().map_err(|_| INVALID)?.len() > LIMIT {
        return Err(TOO_LARGE.into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID)?;
    if bytes.len() as u64 > LIMIT {
        return Err(TOO_LARGE.into());
    }
    decode(&bytes).ok_or_else(|| INVALID.into())
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn decode(data: &[u8]) -> Option<Wav> {
    if data.get(..4)? != b"RIFF"
        || data.get(8..12)? != b"WAVE"
        || (u32_at(data, 4)? as usize).checked_add(8)? != data.len()
    {
        return None;
    }
    let mut format: Option<(u16, u32, u16, u32)> = None;
    let mut samples = None;
    let mut at = 12usize;
    // Limit adversarial lists of zero-byte chunks, not just total bytes.
    for _ in 0..64 {
        if at == data.len() {
            let (channels, rate, block_size, byte_rate) = format?;
            let samples: &[u8] = samples?;
            if samples.is_empty() || !samples.len().is_multiple_of(usize::from(block_size)) {
                return None;
            }
            let samples_len = u32::try_from(samples.len()).ok()?;
            let mut bytes = Vec::with_capacity(44 + samples.len());
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&(samples_len + 36).to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&channels.to_le_bytes());
            bytes.extend_from_slice(&rate.to_le_bytes());
            bytes.extend_from_slice(&byte_rate.to_le_bytes());
            bytes.extend_from_slice(&block_size.to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&samples_len.to_le_bytes());
            bytes.extend_from_slice(samples);
            return Some(Wav {
                bytes: bytes.into(),
                duration: f64::from(samples_len) / f64::from(byte_rate),
            });
        }
        let header = data.get(at..at + 8)?;
        let size = u32_at(header, 4)? as usize;
        let start = at + 8;
        let end = start.checked_add(size)?;
        let chunk = data.get(start..end)?;
        at = end.checked_add(size % 2)?;
        match &header[..4] {
            b"fmt " if format.is_none() && (size == 16 || size == 18) => {
                let tag = u16_at(chunk, 0)?;
                let channels = u16_at(chunk, 2)?;
                let rate = u32_at(chunk, 4)?;
                let byte_rate = u32_at(chunk, 8)?;
                let block_size = u16_at(chunk, 12)?;
                if tag != 1
                    || !(1..=2).contains(&channels)
                    || !(8_000..=48_000).contains(&rate)
                    || block_size != channels * 2
                    || byte_rate != rate * u32::from(block_size)
                    || u16_at(chunk, 14)? != 16
                    || (size == 18 && u16_at(chunk, 16)? != 0)
                {
                    return None;
                }
                format = Some((channels, rate, block_size, byte_rate));
            }
            b"data" if samples.is_none() => samples = Some(chunk),
            // Drop common informational chunks, never forward them.
            b"JUNK" | b"LIST" | b"bext" | b"fact" | b"PAD " => {}
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
pub(in crate::preview_view) fn fixture() -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&16036u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8000u32.to_le_bytes());
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.resize(16044, 0);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_pcm_and_drops_inert_metadata() {
        let mut sample = fixture();
        sample.extend_from_slice(b"LIST\x04\0\0\0fake");
        let length = sample.len() as u32 - 8;
        sample[4..8].copy_from_slice(&length.to_le_bytes());
        let actual = decode(&sample).unwrap();
        assert_eq!(actual.duration, 1.0);
        assert_eq!(&*actual.bytes, fixture());
    }

    #[test]
    fn rejects_unsupported_pcm_truncated_overlong_and_external_chunks() {
        let mut sample = fixture();
        sample[20] = 3; // float, not PCM integer.
        assert!(decode(&sample).is_none());
        sample = fixture();
        sample[32] = 4; // wrong block alignment.
        assert!(decode(&sample).is_none());
        sample = fixture();
        assert!(decode(&sample[..sample.len() - 1]).is_none());
        sample.extend_from_slice(b"LINK\x04\0\0\0fake");
        let length = sample.len() as u32 - 8;
        sample[4..8].copy_from_slice(&length.to_le_bytes());
        assert!(decode(&sample).is_none());
        let sparse = tempfile::tempfile().unwrap();
        sparse.set_len(LIMIT + 1).unwrap();
        assert!(load(sparse).unwrap_err().contains("16 MiB"));
    }
}
