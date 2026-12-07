//! The soundpad: sounds built into the app plus the ones each person adds to
//! a group. Added sounds stay on that person's computer, kept per group;
//! pressing a pad streams the sound to everyone in the channel, so nobody
//! else needs the file.
//!
//! Every sound plays at [`clip::TARGET_LUFS`]: built-in ones are measured
//! when first played, added ones when added (the gain is saved with them).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::audio::clip::{self, Stereo};
use crate::config::{Config, PadSound};

const BUILT_IN_PREFIX: &str = "builtin:";

/// Sounds every group has: (id, name, wav).
const BUILT_IN: [(&str, &str, &[u8]); 7] = [
    ("airhorn", "Airhorn", include_bytes!("../assets/sounds/soundpad/airhorn.wav")),
    ("rimshot", "Rimshot", include_bytes!("../assets/sounds/soundpad/rimshot.wav")),
    ("applause", "Applause", include_bytes!("../assets/sounds/soundpad/applause.wav")),
    ("sad_trombone", "Sad trombone", include_bytes!("../assets/sounds/soundpad/sad_trombone.wav")),
    ("drumroll", "Drumroll", include_bytes!("../assets/sounds/soundpad/drumroll.wav")),
    ("crickets", "Crickets", include_bytes!("../assets/sounds/soundpad/crickets.wav")),
    ("tada", "Ta-da", include_bytes!("../assets/sounds/soundpad/tada.wav")),
];

/// One pad, for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct PadView {
    pub id: String,
    pub name: String,
    /// Added by us (can be renamed and removed); otherwise built in.
    pub custom: bool,
}

/// Where a group's added sounds are kept.
pub fn folder(group: &str) -> PathBuf {
    Config::dir().join("soundpad").join(group)
}

/// The pads of `group`: built-in ones first, then ours in the order added.
pub fn pads(cfg: &Config, group: Option<&str>) -> Vec<PadView> {
    let built_in = BUILT_IN.iter().map(|(id, name, _)| PadView {
        id: format!("{BUILT_IN_PREFIX}{id}"),
        name: (*name).into(),
        custom: false,
    });
    let ours = group
        .and_then(|g| cfg.soundpads.get(g))
        .into_iter()
        .flatten()
        .map(|s| PadView { id: s.id.clone(), name: s.name.clone(), custom: true });
    built_in.chain(ours).collect()
}

/// Reads a file someone picked, measures it and copies it into `group`'s
/// folder. The caller adds the result to the config.
pub fn import(group: &str, path: &Path, id: String, name: String) -> Result<(PadSound, Arc<Stereo>), String> {
    let mut sound = clip::decode_file(path, clip::MAX_SECONDS)?;
    let gain_db = clip::normalization_db(&sound);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "audio".into());
    let file = format!("{id}.{ext}");
    let dir = folder(group);
    std::fs::create_dir_all(&dir).map_err(|e| format!("couldn't keep a copy ({e})"))?;
    std::fs::copy(path, dir.join(&file)).map_err(|e| format!("couldn't keep a copy ({e})"))?;
    clip::apply_gain(&mut sound, gain_db);
    Ok((PadSound { id, name, file, gain_db }, Arc::new(sound)))
}

/// Decoded, normalised sounds by pad id, so pressing a pad twice decodes once.
#[derive(Default)]
pub struct Cache(Mutex<HashMap<String, Arc<Stereo>>>);

impl Cache {
    /// The sound of pad `id`; `ours` is its entry when we added it.
    pub fn get(&self, id: &str, ours: Option<(&str, &PadSound)>) -> Result<Arc<Stereo>, String> {
        if let Some(s) = self.0.lock().get(id) {
            return Ok(s.clone());
        }
        let sound = match (id.strip_prefix(BUILT_IN_PREFIX), ours) {
            (Some(name), _) => {
                let (_, _, wav) = BUILT_IN.iter().find(|(n, _, _)| *n == name).ok_or("that sound is gone")?;
                let mut s = clip::decode_bundled(wav);
                let gain = clip::normalization_db(&s);
                clip::apply_gain(&mut s, gain);
                s
            }
            (None, Some((group, pad))) => {
                let path = folder(group).join(&pad.file);
                let mut s = clip::decode_file(&path, clip::MAX_SECONDS + 1.0)
                    .map_err(|e| format!("couldn't play {}: {e}", pad.name))?;
                clip::apply_gain(&mut s, pad.gain_db);
                s
            }
            (None, None) => return Err("that sound is gone".into()),
        };
        let sound = Arc::new(sound);
        self.0.lock().insert(id.to_string(), sound.clone());
        Ok(sound)
    }

    pub fn insert(&self, id: &str, sound: Arc<Stereo>) {
        self.0.lock().insert(id.to_string(), sound);
    }

    pub fn forget(&self, id: &str) {
        self.0.lock().remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_pads_play_at_the_target_loudness() {
        let cache = Cache::default();
        for pad in pads(&Config::default(), None) {
            let s = cache.get(&pad.id, None).unwrap();
            let seconds = s.len() as f32 / 2.0 / crate::protocol::SAMPLE_RATE as f32;
            assert!(seconds > 0.5 && seconds <= clip::MAX_SECONDS, "{}: {seconds} s", pad.name);
            let l = clip::loudness(&s).unwrap();
            assert!((l - clip::TARGET_LUFS).abs() < 1.5, "{}: {l} LUFS", pad.name);
            assert!(s.iter().all(|x| x.abs() <= 1.0));
        }
    }

    #[test]
    fn our_pads_follow_the_built_in_ones_per_group() {
        let mut cfg = Config::default();
        let pad = PadSound { id: "abc".into(), name: "Boing".into(), file: "abc.wav".into(), gain_db: 0.0 };
        cfg.soundpads.insert("GROUPONE".into(), vec![pad]);
        let one = pads(&cfg, Some("GROUPONE"));
        assert_eq!(one.len(), BUILT_IN.len() + 1);
        assert_eq!(one.last().map(|p| (p.name.as_str(), p.custom)), Some(("Boing", true)));
        assert_eq!(pads(&cfg, Some("GROUPTWO")).len(), BUILT_IN.len());
    }
}
