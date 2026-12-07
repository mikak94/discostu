//! Sound files: decoding whatever the soundpad takes (mp3, m4a/aac, ogg,
//! flac, wav) and measuring loudness, so every sound plays equally loud.

use std::fs::File;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use super::resample::Resampler;
use crate::protocol::SAMPLE_RATE;

/// Soundpad sounds are brought to this integrated loudness (ITU-R BS.1770).
pub const TARGET_LUFS: f32 = -16.0;
/// Longest sound the soundpad takes.
pub const MAX_SECONDS: f32 = 10.0;
/// Normalisation never boosts or cuts more than this.
const MAX_GAIN_DB: f32 = 24.0;
/// How far above full scale normalisation may push peaks; the soft limiter
/// rounds them off. Beyond that the gain is lowered instead.
const PEAK_HEADROOM_DB: f32 = 6.0;

/// A decoded sound: interleaved stereo at [`SAMPLE_RATE`].
pub type Stereo = Vec<f32>;

/// Decodes a file. Fails on formats we can't read and on sounds longer than
/// `max_seconds`.
pub fn decode_file(path: &Path, max_seconds: f32) -> Result<Stereo, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let ext = path.extension().and_then(|e| e.to_str());
    decode(Box::new(file), ext, max_seconds)
}

/// Decodes a sound built into the app.
pub fn decode_bundled(bytes: &'static [u8]) -> Stereo {
    decode(Box::new(std::io::Cursor::new(bytes)), Some("wav"), f32::INFINITY).unwrap_or_default()
}

fn decode(source: Box<dyn MediaSource>, ext: Option<&str>, max_seconds: f32) -> Result<Stereo, String> {
    let unreadable = |e: Error| format!("can't read this file ({e})");
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = ext {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(unreadable)?;
    let track = format.default_track(TrackType::Audio).ok_or("there's no sound in this file")?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("there's no sound in this file")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(unreadable)?;
    let track_id = track.id;

    let mut rate = 0u32;
    let mut stereo: Vec<f32> = Vec::new();
    let mut buf: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // A truncated file: keep what decoded.
            Err(Error::IoError(_)) => break,
            Err(e) => return Err(unreadable(e)),
        };
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(a) => a,
            Err(Error::DecodeError(_)) => continue, // one bad frame
            Err(e) => return Err(unreadable(e)),
        };
        let channels = audio.spec().channels().count().max(1);
        if rate == 0 {
            rate = audio.spec().rate();
        }
        buf.resize(audio.samples_interleaved(), 0.0);
        audio.copy_to_slice_interleaved(&mut buf);
        for frame in buf.chunks_exact(channels) {
            stereo.extend_from_slice(&[frame[0], frame[(channels > 1) as usize]]);
        }
        if rate > 0 && stereo.len() as f32 / 2.0 > (max_seconds + 0.05) * rate as f32 {
            return Err(format!("it's longer than {max_seconds:.0} seconds"));
        }
    }
    if rate == 0 || stereo.is_empty() {
        return Err("there's no sound in this file".into());
    }
    if rate == SAMPLE_RATE {
        return Ok(stereo);
    }
    let mut out = Vec::with_capacity(stereo.len() * SAMPLE_RATE as usize / rate as usize + 8);
    Resampler::with_channels(rate, SAMPLE_RATE, 2).process_interleaved(&stereo, &mut out);
    Ok(out)
}

/// A second-order IIR section (direct form I).
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    const fn new(b: [f64; 3], a: [f64; 2]) -> Self {
        Self { b, a, x: [0.0; 2], y: [0.0; 2] }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1] - self.a[0] * self.y[0] - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

/// BS.1770 K-weighting at 48 kHz: a high shelf (the head) then a high-pass.
fn k_weighting() -> [Biquad; 2] {
    [
        Biquad::new([1.535_124_859_586_97, -2.691_696_189_406_38, 1.198_392_810_852_85], [-1.690_659_293_182_41, 0.732_480_774_215_85]),
        Biquad::new([1.0, -2.0, 1.0], [-1.990_047_454_833_98, 0.990_072_250_366_21]),
    ]
}

/// Integrated loudness in LUFS (ITU-R BS.1770-4): K-weighted power over
/// 400 ms blocks every 100 ms, gated at -70 LUFS and then 10 LU below the
/// average. Sounds shorter than one block count as a single block. `None`
/// for silence.
pub fn loudness(stereo: &[f32]) -> Option<f32> {
    const STEP: usize = SAMPLE_RATE as usize / 10;
    let frames = stereo.len() / 2;
    if frames == 0 {
        return None;
    }
    // K-weighted energy (both channels summed, weight 1 each) per 100 ms.
    let mut filters = [k_weighting(), k_weighting()];
    let mut steps = Vec::with_capacity(frames / STEP + 1);
    let mut acc = 0.0f64;
    for (i, f) in stereo.chunks_exact(2).enumerate() {
        for (c, &s) in f.iter().enumerate() {
            let [hs, hp] = &mut filters[c];
            let y = hp.run(hs.run(s as f64));
            acc += y * y;
        }
        if (i + 1) % STEP == 0 {
            steps.push(acc);
            acc = 0.0;
        }
    }
    let blocks: Vec<f64> = if steps.len() < 4 {
        vec![(steps.iter().sum::<f64>() + acc) / frames as f64]
    } else {
        steps.windows(4).map(|w| w.iter().sum::<f64>() / (4 * STEP) as f64).collect()
    };
    let lufs = |power: f64| -0.691 + 10.0 * power.log10();
    let mean = |it: &mut dyn Iterator<Item = f64>| {
        let (sum, n) = it.fold((0.0, 0usize), |(s, n), p| (s + p, n + 1));
        (n > 0).then(|| sum / n as f64)
    };
    let audible = mean(&mut blocks.iter().copied().filter(|&p| lufs(p) > -70.0))?;
    let relative = lufs(audible) - 10.0;
    let gated = mean(&mut blocks.iter().copied().filter(|&p| lufs(p) > -70.0 && lufs(p) > relative))?;
    Some(lufs(gated) as f32)
}

/// Gain (dB) that brings a sound to [`TARGET_LUFS`], within limits that
/// keep it from distorting.
pub fn normalization_db(stereo: &[f32]) -> f32 {
    let Some(l) = loudness(stereo) else { return 0.0 };
    let peak = stereo.iter().fold(0f32, |m, s| m.max(s.abs())).max(1e-6);
    let ceiling = PEAK_HEADROOM_DB - 20.0 * peak.log10();
    (TARGET_LUFS - l).min(ceiling).clamp(-MAX_GAIN_DB, MAX_GAIN_DB)
}

/// Applies `gain_db` and rounds off whatever ends up above 0.8.
pub fn apply_gain(stereo: &mut [f32], gain_db: f32) {
    let g = super::db_to_gain(gain_db);
    for s in stereo {
        *s = super::dsp::soft_limit(*s * g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, dbfs: f32, seconds: f32) -> Stereo {
        let amp = 10f32.powf(dbfs / 20.0);
        (0..(seconds * SAMPLE_RATE as f32) as usize)
            .flat_map(|i| {
                let s = amp * (std::f32::consts::TAU * freq * i as f32 / SAMPLE_RATE as f32).sin();
                [s, s]
            })
            .collect()
    }

    #[test]
    fn a_1khz_tone_reads_its_level() {
        // BS.1770: a 1 kHz sine in both channels reads its own level in dBFS.
        for db in [-10.0, -20.0, -30.0] {
            let l = loudness(&sine(1000.0, db, 3.0)).unwrap();
            assert!((l - db).abs() < 0.2, "{db} dBFS read as {l} LUFS");
        }
        // Short sounds still measure.
        let l = loudness(&sine(1000.0, -20.0, 0.2)).unwrap();
        assert!((l + 20.0).abs() < 0.5, "{l}");
    }

    #[test]
    fn silence_has_no_loudness_and_quiet_tails_are_gated() {
        assert!(loudness(&vec![0.0; 96_000]).is_none());
        let mut s = sine(1000.0, -20.0, 2.0);
        s.extend(sine(1000.0, -60.0, 6.0));
        let l = loudness(&s).unwrap();
        assert!((l + 20.0).abs() < 0.5, "a long quiet tail pulled it to {l}");
    }

    #[test]
    fn normalised_sounds_reach_the_target() {
        let mut s = sine(1000.0, -30.0, 2.0);
        let g = normalization_db(&s);
        assert!((g - 14.0).abs() < 0.3, "{g}");
        apply_gain(&mut s, g);
        assert!((loudness(&s).unwrap() - TARGET_LUFS).abs() < 0.3);
        // A loud, peaky sound isn't pushed into heavy limiting.
        let peaky = sine(100.0, -1.0, 2.0);
        assert!(normalization_db(&peaky) <= PEAK_HEADROOM_DB + 1.0);
    }

    #[test]
    fn bundled_soundpad_sounds_decode() {
        let s = decode_bundled(include_bytes!("../../assets/sounds/soundpad/airhorn.wav"));
        let seconds = s.len() as f32 / 2.0 / SAMPLE_RATE as f32;
        assert!((1.0..MAX_SECONDS).contains(&seconds), "{seconds}");
    }

    #[test]
    fn too_long_is_refused() {
        let dir = std::env::temp_dir().join(format!("discostu-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("long.wav");
        let mut wav = Vec::new();
        let frames = 11 * 22_050u32;
        let data = frames * 2;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0]);
        wav.extend_from_slice(&22_050u32.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&[2, 0, 16, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        wav.resize(wav.len() + data as usize, 0);
        std::fs::write(&path, &wav).unwrap();
        let err = decode_file(&path, MAX_SECONDS).unwrap_err();
        assert!(err.contains("longer"), "{err}");
        // The same file is fine with a longer limit, and comes out at 48 kHz.
        let s = decode_file(&path, 20.0).unwrap();
        assert!((s.len() as i64 / 2 - 11 * SAMPLE_RATE as i64).abs() < 100, "{}", s.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
