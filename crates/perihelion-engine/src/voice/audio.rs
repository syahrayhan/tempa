//! 16 kHz mono 16-bit audio, the only kind recorded.

pub const SAMPLE_RATE: u32 = 16_000;
/// Five minutes, the longest recording.
pub const MAX_RECORDING_SAMPLES: usize = SAMPLE_RATE as usize * 300;

/// A WAV file of `samples`.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut file = Vec::with_capacity(44 + samples.len() * 2);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + data).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel.
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    file.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    file.extend_from_slice(&2u16.to_le_bytes());
    file.extend_from_slice(&16u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&data.to_le_bytes());
    file.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    file
}

/// `samples` without its silent stretches; empty when all of it is silent.
// shortcut: loudness only, no voice detector (T3 uses Silero), so steady noise
// counts as sound; use a detector if noisy recordings come back with junk.
pub fn speech_only(samples: &[i16]) -> Vec<i16> {
    const FRAME: usize = SAMPLE_RATE as usize / 50;
    // Frames kept around a loud one, so soft word edges survive: 300 ms.
    const PAD: usize = 15;
    // About -44 dBFS.
    const LOUD: f64 = 200.0;
    let loud: Vec<bool> = samples
        .chunks(FRAME)
        .map(|frame| {
            let square: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            (square / frame.len() as f64).sqrt() >= LOUD
        })
        .collect();
    samples
        .chunks(FRAME)
        .enumerate()
        .filter(|(ix, _)| {
            let near = ix.saturating_sub(PAD)..(ix + PAD + 1).min(loud.len());
            loud[near].contains(&true)
        })
        .flat_map(|(_, frame)| frame.iter().copied())
        .collect()
}
