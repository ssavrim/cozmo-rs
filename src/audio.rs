//! Cozmo's unbiased, non-inverted µ-law variant, with 744 samples per frame.
use crate::{Error, Result, protocol::OutputAudio};
pub const SAMPLES_PER_FRAME: usize = 744;

pub fn encode_sample(sample: i16) -> u8 {
    let value = sample as i32;
    let sign = if value < 0 { 0x80 } else { 0 };
    let magnitude = if value < 0 { -value - 1 } else { value } as u32;
    let high = magnitude >> 8;
    let segment = if high == 0 {
        0
    } else {
        32 - high.leading_zeros()
    };
    let mantissa = if segment == 0 {
        magnitude >> 4
    } else {
        (magnitude >> (segment + 3)) & 15
    };
    sign | ((segment as u8) << 4) | mantissa as u8
}

/// Encode mono PCM, zero-padding the final packet as in PyCozmo.
pub fn encode_pcm(samples: &[i16]) -> Vec<OutputAudio> {
    samples
        .chunks(SAMPLES_PER_FRAME)
        .map(|chunk| {
            let mut packet = OutputAudio::default();
            for (dst, sample) in packet.samples.iter_mut().zip(chunk) {
                *dst = encode_sample(*sample);
            }
            packet
        })
        .collect()
}

/// Read uncompressed 16-bit WAVE at 22050/48000 Hz, mono/stereo.
/// Like PyCozmo's `load_wav`, take the first channel and every second 48000-Hz sample.
pub fn decode_wav(data: &[u8]) -> Result<Vec<OutputAudio>> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(Error::Invalid("WAVE header"));
    }
    let u16_at = |b: &[u8], i: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(
            b.get(i..i + 2).ok_or(Error::Truncated)?.try_into().unwrap(),
        ))
    };
    let u32_at = |b: &[u8], i: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            b.get(i..i + 4).ok_or(Error::Truncated)?.try_into().unwrap(),
        ))
    };
    let riff_end = (u32_at(data, 4)? as usize)
        .checked_add(8)
        .ok_or(Error::LengthOverflow)?;
    if riff_end > data.len() {
        return Err(Error::Truncated);
    }
    let mut offset = 12;
    let mut format = None;
    let mut audio = None;
    while offset < riff_end {
        let header = data
            .get(offset..offset + 8)
            .filter(|_| offset + 8 <= riff_end)
            .ok_or(Error::Truncated)?;
        let length = u32_at(header, 4)? as usize;
        let end = (offset + 8)
            .checked_add(length)
            .ok_or(Error::LengthOverflow)?;
        if end > riff_end {
            return Err(Error::Truncated);
        }
        let body = &data[offset + 8..end];
        match &header[..4] {
            b"fmt " => {
                if body.len() < 16 {
                    return Err(Error::Truncated);
                }
                let channels = u16_at(body, 2)?;
                let rate = u32_at(body, 4)?;
                if u16_at(body, 0)? != 1
                    || !matches!(channels, 1 | 2)
                    || !matches!(rate, 22050 | 48000)
                    || u16_at(body, 14)? != 16
                    || u16_at(body, 12)? != channels * 2
                {
                    return Err(Error::Invalid("WAVE PCM format"));
                }
                format = Some((channels as usize, rate));
            }
            b"data" => audio = Some(body),
            _ => {}
        }
        offset = end.checked_add(length % 2).ok_or(Error::LengthOverflow)?;
        if offset > riff_end {
            return Err(Error::Truncated);
        }
    }
    let (channels, rate) = format.ok_or(Error::Invalid("missing WAVE format"))?;
    let audio = audio.ok_or(Error::Invalid("missing WAVE data"))?;
    if audio.len() % (channels * 2) != 0 {
        return Err(Error::Truncated);
    }
    let stride = channels * if rate == 48000 { 2 } else { 1 };
    let samples: Vec<_> = audio
        .chunks_exact(2)
        .step_by(stride)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    Ok(encode_pcm(&samples))
}

/// General 16-bit mono/stereo WAVE resampling for external speech/Wwise decoders.
pub fn read_wav_pcm(data: &[u8], max_seconds: f64, target_rate: u32) -> Result<Vec<f32>> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(Error::Invalid("WAVE header"));
    }
    let mut offset = 12;
    let mut format = None;
    let mut pcm = None;
    while offset + 8 <= data.len() {
        let n = u32::from_le_bytes(data[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let end = (offset + 8).checked_add(n).ok_or(Error::LengthOverflow)?;
        let b = data.get(offset + 8..end).ok_or(Error::Truncated)?;
        match &data[offset..offset + 4] {
            b"fmt " => {
                if b.len() < 16 {
                    return Err(Error::Truncated);
                }
                let codec = u16::from_le_bytes(b[0..2].try_into().unwrap());
                let channels = u16::from_le_bytes(b[2..4].try_into().unwrap()) as usize;
                let rate = u32::from_le_bytes(b[4..8].try_into().unwrap());
                let bits = u16::from_le_bytes(b[14..16].try_into().unwrap());
                if codec != 1 || !matches!(channels, 1 | 2) || rate == 0 || bits != 16 {
                    return Err(Error::Invalid("decoded WAVE format"));
                }
                format = Some((channels, rate));
            }
            b"data" => pcm = Some(b),
            _ => {}
        }
        offset = end + n % 2;
    }
    let (channels, rate) = format.ok_or(Error::Invalid("WAVE format"))?;
    let pcm = pcm.ok_or(Error::Invalid("WAVE data"))?;
    if pcm.len() % (channels * 2) != 0 {
        return Err(Error::Truncated);
    }
    let count = pcm.len() / (channels * 2);
    if !max_seconds.is_finite() || max_seconds <= 0. || count as f64 > rate as f64 * max_seconds {
        return Err(Error::Invalid("audio duration"));
    }
    let samples: Vec<f64> = pcm
        .chunks_exact(channels * 2)
        .map(|frame| {
            frame
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f64)
                .sum::<f64>()
                / channels as f64
        })
        .collect();
    let len = (samples.len() as f64 * target_rate as f64 / rate as f64).round_ties_even() as usize;
    let mut converted = Vec::with_capacity(len);
    if !samples.is_empty() {
        for i in 0..len {
            let pos = i as f64 * rate as f64 / target_rate as f64;
            let low = (pos.floor() as usize).min(samples.len() - 1);
            let high = (low + 1).min(samples.len() - 1);
            converted.push(
                (samples[low] + (samples[high] - samples[low]) * (pos - pos.floor()))
                    .clamp(-32768., 32767.) as f32,
            );
        }
    }
    Ok(converted)
}
pub(crate) struct TempDir(pub std::path::PathBuf);
impl TempDir {
    pub fn new() -> Result<Self> {
        use rand::Rng;
        let path = std::env::temp_dir().join(format!(
            "cozmo-{}-{:016x}",
            std::process::id(),
            rand::thread_rng().r#gen::<u64>()
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(crate) fn run_decoder(command: &mut std::process::Command, input: Option<&[u8]>) -> Result<()> {
    use std::{
        io::Write,
        process::Stdio,
        time::{Duration, Instant},
    };
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = command.spawn()?;
    if let Some(input) = input {
        if let Err(e) = child.stdin.take().unwrap().write_all(input) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.into());
        }
    }
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(Error::Detail(format!("external decoder failed: {status}")))
            };
        }
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Timeout);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn read_decoded(path: &std::path::Path) -> Result<Vec<OutputAudio>> {
    if std::fs::metadata(path)?.len() > 64 * 1024 * 1024 {
        return Err(Error::LengthOverflow);
    }
    resample_wav(&std::fs::read(path)?, 60.)
}
pub fn load_wem(path: impl AsRef<std::path::Path>, decoder: &str) -> Result<Vec<OutputAudio>> {
    let tmp = TempDir::new()?;
    let wav = tmp.0.join("audio.wav");
    run_decoder(
        std::process::Command::new(decoder)
            .arg("-o")
            .arg(&wav)
            .arg(path.as_ref()),
        None,
    )?;
    read_decoded(&wav)
}
pub fn synthesize_speech(
    text: &str,
    voice: &str,
    words_per_minute: u32,
    executable: &str,
) -> Result<Vec<OutputAudio>> {
    if text.trim().is_empty()
        || text.chars().count() > 2000
        || voice.is_empty()
        || voice.chars().count() > 64
        || voice.starts_with('-')
        || !(80..=450).contains(&words_per_minute)
    {
        return Err(Error::Invalid("speech arguments"));
    }
    let tmp = TempDir::new()?;
    let wav = tmp.0.join("speech.wav");
    run_decoder(
        std::process::Command::new(executable)
            .arg("-v")
            .arg(voice)
            .arg("-s")
            .arg(words_per_minute.to_string())
            .arg("-w")
            .arg(&wav)
            .arg("--stdin"),
        Some(text.as_bytes()),
    )?;
    read_decoded(&wav)
}

pub fn resample_wav(data: &[u8], max_seconds: f64) -> Result<Vec<OutputAudio>> {
    Ok(encode_pcm(
        &read_wav_pcm(data, max_seconds, 22050)?
            .into_iter()
            .map(|n| n as i16)
            .collect::<Vec<_>>(),
    ))
}
