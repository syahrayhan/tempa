//! The two sounds of a capture, made here rather than shipped as files.

use perihelion_engine::SnapSound;

const RATE: u32 = 22_050;

/// A mono 16-bit WAV file of `sound`.
pub(super) fn wav(sound: SnapSound) -> Vec<u8> {
    let samples = match sound {
        SnapSound::SoftPop => whoosh(),
        SnapSound::CameraShutter => click(),
    };
    let length = samples.len() as u32 * 2;
    let mut wav = Vec::with_capacity(44 + length as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + length).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    // Chunk length, PCM, one channel.
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&length.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&((sample.clamp(-1., 1.) * 9_000.) as i16).to_le_bytes());
    }
    wav
}

/// The same noise every time.
fn noise() -> impl FnMut() -> f32 {
    let mut state = 0x2545_f491u32;
    move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as f32 / u32::MAX as f32 * 2. - 1.
    }
}

/// Air passing: noise whose brightness rises and falls.
fn whoosh() -> Vec<f32> {
    let count = RATE as usize / 4;
    let mut noise = noise();
    let mut low = 0.;
    (0..count)
        .map(|at| {
            let swell = (std::f32::consts::PI * at as f32 / count as f32).sin();
            low += (0.04 + 0.3 * swell) * (noise() - low);
            low * swell * swell * 2.
        })
        .collect()
}

/// Two short snaps, the second softer.
fn click() -> Vec<f32> {
    let count = RATE as usize / 10;
    let second = count / 2;
    let mut noise = noise();
    (0..count)
        .map(|at| {
            let snap = |since: usize| (-(since as f32) / (RATE as f32 * 0.004)).exp();
            let envelope = snap(at) + at.checked_sub(second).map_or(0., |s| 0.7 * snap(s));
            noise() * envelope
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_sound_is_a_short_wav_of_its_own() {
        let both = [SnapSound::SoftPop, SnapSound::CameraShutter].map(wav);
        for wav in &both {
            assert_eq!(&wav[..4], b"RIFF");
            assert_eq!(&wav[8..16], b"WAVEfmt ");
            let data = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            assert_eq!(wav.len(), 44 + data);
            // Under half a second, and not silence.
            assert!(data < RATE as usize);
            assert!(wav[44..].iter().any(|byte| *byte != 0));
        }
        assert_ne!(both[0], both[1]);
    }
}
