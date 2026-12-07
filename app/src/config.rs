//! Persistent user settings (JSON in the platform config dir).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::audio::Driver;
use crate::protocol::{Channel, PeerId};

/// The public broker this build connects to unless told otherwise.
pub const DEFAULT_BROKER: &str = "discostu-broker.fly.dev";

/// A friends group we're in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedGroup {
    /// Normalized code.
    pub code: String,
    /// As the broker last told us (or as we chose, for groups we made);
    /// `None` for groups made before groups had names.
    #[serde(default)]
    pub name: Option<String>,
}

/// A sound we added to a group's soundpad. The file is copied into
/// [`crate::soundpad::folder`]; it stays on this computer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PadSound {
    pub id: String,
    pub name: String,
    /// File name within the group's soundpad folder.
    pub file: String,
    /// Brings it to [`crate::audio::clip::TARGET_LUFS`]; measured when added.
    pub gain_db: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// `None` until first run picks ASIO when a hardware driver exists.
    pub audio_driver: Option<Driver>,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    /// ASIO buffer in frames; `None` = driver preference.
    pub asio_buffer: Option<u32>,
    /// Zero-based mic input channel; `None` = average all inputs.
    pub mic_channel: Option<u16>,
    /// WASAPI exclusive mode (lowest latency; blocks other apps from the devices).
    pub exclusive_audio: bool,
    /// Volume of screen-share audio from others.
    pub stream_volume: f32,
    /// Volume of soundpad sounds (everyone's, ours included).
    pub soundpad_volume: f32,
    /// Sounds we added to each group's soundpad, by group code.
    pub soundpads: HashMap<String, Vec<PadSound>>,
    /// Send system/app audio along with screen shares.
    pub share_audio: bool,
    /// Cancel our own speaker output from our microphone.
    pub echo_cancel: bool,
    /// Cancel our own voice when it leaks into other peers' microphones.
    pub crosstalk_cancel: bool,
    /// Voice-profile driven noise gate on the microphone.
    pub noise_gate: bool,
    /// Neural noise suppression on the microphone (no added delay).
    pub noise_suppression: bool,
    /// How deep it suppresses: 1 = as trained, 0 = not at all.
    pub suppression_amount: f32,
    /// Friends groups we belong to, in sidebar order.
    pub groups: Vec<SavedGroup>,
    /// Code of the group we're in now; `None`: no group, nobody to talk to.
    pub active_group: Option<String>,
    /// The single group code of older versions, moved into `groups` on load.
    #[serde(skip_serializing)]
    group_code: String,
    /// `host[:port]` of the broker; empty turns connections off.
    pub broker: String,
    /// Broker address → certificate fingerprint seen on first connect.
    pub broker_pins: HashMap<String, String>,
    /// Channels from before they lived on the broker; handed over on the
    /// first broker connection, then empty.
    pub channels: Vec<Channel>,
    /// Keep training the voice profile from our speech.
    pub profile_learning: bool,
    /// How closely speech must match the voice profile to open the gate (-1..1).
    pub gate_threshold: f32,
    /// Manual boost for a quiet microphone, in dB (0 = as the device delivers).
    pub mic_gain_db: f32,
    /// Top of the per-person volume sliders (2.0 = 200%).
    pub max_volume: f32,
    pub peer_volumes: HashMap<PeerId, f32>,
    /// Names of group members we've seen, for labelling their channels
    /// while they're offline.
    pub known_names: HashMap<PeerId, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: default_name(),
            audio_driver: None,
            input_device: None,
            output_device: None,
            asio_buffer: None,
            mic_channel: None,
            exclusive_audio: false,
            stream_volume: 1.0,
            soundpad_volume: 0.7,
            soundpads: HashMap::new(),
            share_audio: true,
            echo_cancel: true,
            crosstalk_cancel: true,
            noise_gate: true,
            noise_suppression: false,
            suppression_amount: 1.0,
            groups: Vec::new(),
            active_group: None,
            group_code: String::new(),
            broker: DEFAULT_BROKER.into(),
            broker_pins: HashMap::new(),
            channels: Vec::new(),
            mic_gain_db: 0.0,
            profile_learning: true,
            gate_threshold: 0.05,
            max_volume: 2.0,
            peer_volumes: HashMap::new(),
            known_names: HashMap::new(),
        }
    }
}

impl Config {
    pub fn dir() -> PathBuf {
        directories::ProjectDirs::from("dev", "discostu", "discostu")
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn path() -> PathBuf {
        // DISCOSTU_PROFILE lets several instances run on one machine for testing.
        match std::env::var("DISCOSTU_PROFILE") {
            Ok(p) if !p.is_empty() => Self::dir().join(format!("config-{p}.json")),
            _ => Self::dir().join("config.json"),
        }
    }

    pub fn load() -> Self {
        let mut cfg = std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Config>(&b).ok())
            .unwrap_or_default();
        cfg.migrate();
        cfg.save();
        cfg
    }

    /// Older versions had one group, kept as a bare code.
    fn migrate(&mut self) {
        let code = std::mem::take(&mut self.group_code);
        if !code.is_empty() && !self.groups.iter().any(|g| g.code == code) {
            self.groups.push(SavedGroup { code: code.clone(), name: None });
            self.active_group.get_or_insert(code);
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

fn default_name() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "stu".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_group_code_becomes_the_active_group() {
        let mut cfg: Config = serde_json::from_str(r#"{"group_code": "ABCDEFGH"}"#).unwrap();
        cfg.migrate();
        assert_eq!(cfg.groups, vec![SavedGroup { code: "ABCDEFGH".into(), name: None }]);
        assert_eq!(cfg.active_group.as_deref(), Some("ABCDEFGH"));
        let saved = serde_json::to_string(&cfg).unwrap();
        assert!(!saved.contains("group_code"), "the old field isn't written back");
    }
}
