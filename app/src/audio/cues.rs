//! Notification sounds, mixed into the playback on the DSP thread. Only we
//! hear them.

use super::clip::decode_bundled;
use crate::protocol::SAMPLE_RATE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    /// Someone came into our channel.
    Enter,
    /// Someone left our channel.
    Leave,
    /// We joined a channel from none.
    YouJoined,
    /// We left voice.
    YouLeft,
    /// We moved from one channel straight to another.
    YouSwitched,
    /// Someone in our channel (or we) started sharing a screen.
    StreamStarted,
    /// Someone in our channel (or we) stopped sharing.
    StreamEnded,
    /// Someone started watching our share.
    ViewerJoined,
    /// Someone stopped watching our share.
    ViewerLeft,
}

impl Cue {
    const ALL: [Cue; 9] = [
        Cue::Enter,
        Cue::Leave,
        Cue::YouJoined,
        Cue::YouLeft,
        Cue::YouSwitched,
        Cue::StreamStarted,
        Cue::StreamEnded,
        Cue::ViewerJoined,
        Cue::ViewerLeft,
    ];

    pub(super) fn bit(self) -> u32 {
        1 << self as u32
    }

    /// The cues set in a [`Cue::bit`] mask.
    pub(super) fn from_bits(bits: u32) -> impl Iterator<Item = Cue> {
        Self::ALL.into_iter().filter(move |c| bits & c.bit() != 0)
    }

    fn sound(self) -> &'static [u8] {
        match self {
            Cue::Enter => include_bytes!("../../assets/sounds/events/enters.wav"),
            Cue::Leave => include_bytes!("../../assets/sounds/events/leaves.wav"),
            Cue::YouJoined => include_bytes!("../../assets/sounds/events/you_joined_channel.wav"),
            Cue::YouLeft => include_bytes!("../../assets/sounds/events/you_left_channel.wav"),
            Cue::YouSwitched => include_bytes!("../../assets/sounds/events/you_switched_channel.wav"),
            Cue::StreamStarted => include_bytes!("../../assets/sounds/events/stream_started.wav"),
            Cue::StreamEnded => include_bytes!("../../assets/sounds/events/stream_ended.wav"),
            Cue::ViewerJoined => include_bytes!("../../assets/sounds/events/viewer_joined.wav"),
            Cue::ViewerLeft => include_bytes!("../../assets/sounds/events/viewer_left.wav"),
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Cues playing at once; more are dropped.
const VOICES: usize = 4;

pub struct CuePlayer {
    /// Interleaved stereo at [`SAMPLE_RATE`], indexed by [`Cue::index`].
    sounds: Vec<Vec<f32>>,
    /// (sound, position in samples) of each cue still playing.
    playing: Vec<(usize, usize)>,
}

impl CuePlayer {
    pub fn new() -> Self {
        Self {
            sounds: Cue::ALL.iter().map(|c| decode_bundled(c.sound())).collect(),
            playing: Vec::with_capacity(VOICES),
        }
    }

    /// Starts `cue` over whatever is playing. The same cue started within the
    /// last second (several people arriving at once, e.g. on launch) plays
    /// once instead of piling up.
    pub fn play(&mut self, cue: Cue) {
        let i = cue.index();
        let recent = SAMPLE_RATE as usize * 2;
        if self.playing.len() >= VOICES || self.playing.iter().any(|&(s, pos)| s == i && pos < recent) {
            return;
        }
        self.playing.push((i, 0));
    }

    /// Adds the playing cues to an interleaved stereo block.
    pub fn mix(&mut self, out: &mut [f32]) {
        let sounds = &self.sounds;
        self.playing.retain_mut(|(i, pos)| {
            let s = &sounds[*i];
            let n = out.len().min(s.len() - *pos);
            for (o, x) in out.iter_mut().zip(&s[*pos..*pos + n]) {
                *o += x;
            }
            *pos += n;
            *pos < s.len()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sounds_decode() {
        let player = CuePlayer::new();
        for s in &player.sounds {
            let seconds = s.len() as f32 / 2.0 / SAMPLE_RATE as f32;
            assert!((0.2..10.0).contains(&seconds), "{seconds} s");
            let peak = s.iter().fold(0f32, |m, x| m.max(x.abs()));
            assert!((0.05..=1.0).contains(&peak), "peak {peak}");
        }
    }

    #[test]
    fn same_cue_at_once_plays_once() {
        let mut player = CuePlayer::new();
        player.play(Cue::Enter);
        player.play(Cue::Enter);
        player.play(Cue::Leave);
        assert_eq!(player.playing.len(), 2);
        let mut block = [0f32; 240];
        while !player.playing.is_empty() {
            player.mix(&mut block);
        }
    }
}
