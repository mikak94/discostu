//! The mic level meter: segmented, with meter ballistics (fast rise, slow
//! fall) and a peak marker that holds for a moment, then drops. The state is
//! advanced on every animation frame from the raw level, so the bar moves
//! smoothly however often the audio level is sampled.

use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry, Path};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme};

use super::Message;
use super::theme::{AMBER, GREEN, HOVER, RED, alpha};

/// Quietest level the meter shows.
pub const FLOOR_DB: f32 = -60.0;
/// Rise time constant, in seconds, and fall rate in dB per second.
const ATTACK: f32 = 0.025;
const FALL: f32 = 45.0;
/// The peak marker holds this long, then falls at `PEAK_FALL` dB per second.
const PEAK_HOLD: f32 = 0.9;
const PEAK_FALL: f32 = 24.0;

/// Where the needle is, in dBFS.
#[derive(Debug, Clone, Copy)]
pub struct Ballistics {
    pub db: f32,
    pub peak_db: f32,
    hold: f32,
}

impl Default for Ballistics {
    fn default() -> Self {
        Self { db: FLOOR_DB, peak_db: FLOOR_DB, hold: 0.0 }
    }
}

impl Ballistics {
    /// Moves toward `rms` (linear) over `dt` seconds.
    pub fn step(&mut self, rms: f32, dt: f32) {
        let target = (20.0 * rms.max(1e-6).log10()).max(FLOOR_DB);
        if target > self.db {
            self.db += (target - self.db) * (1.0 - (-dt / ATTACK).exp());
        } else {
            self.db = (self.db - FALL * dt).max(target);
        }
        if self.db >= self.peak_db {
            self.peak_db = self.db;
            self.hold = PEAK_HOLD;
        } else if self.hold > 0.0 {
            self.hold -= dt;
        } else {
            self.peak_db = (self.peak_db - PEAK_FALL * dt).max(self.db);
        }
    }

    /// Still visibly moving (worth redrawing every frame).
    pub fn is_moving(&self) -> bool {
        self.db > FLOOR_DB + 0.5 || self.peak_db > FLOOR_DB + 0.5
    }
}

/// Draws [`Ballistics`] between `lo_db` and `hi_db`. `live`: we're
/// transmitting (dimmer while the gate is closed or we're muted).
pub struct Meter {
    pub level: Ballistics,
    pub lo_db: f32,
    pub hi_db: f32,
    pub live: bool,
}

const SEGMENT: f32 = 5.0;
const GAP: f32 = 2.0;

/// Green for talking, amber getting hot, red near clipping.
fn zone(db: f32) -> Color {
    if db >= -3.0 {
        RED
    } else if db >= -12.0 {
        AMBER
    } else {
        GREEN
    }
}

impl canvas::Program<Message> for Meter {
    type State = ();

    fn draw(&self, _: &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let n = ((bounds.width + GAP) / (SEGMENT + GAP)).floor().max(1.0) as usize;
        let w = (bounds.width - GAP * (n - 1) as f32) / n as f32;
        let h = bounds.height;
        let span = (self.hi_db - self.lo_db).max(1.0);
        let at = |db: f32| ((db - self.lo_db) / span * n as f32).clamp(0.0, n as f32);
        let lit = at(self.level.db);
        let peak = at(self.level.peak_db).ceil() as usize;
        let strength: f32 = if self.live { 1.0 } else { 0.45 };
        for i in 0..n {
            let db = self.lo_db + (i as f32 + 0.5) / n as f32 * span;
            // The top lit segment fades in with the level, so the bar glides
            // instead of stepping one segment at a time.
            let fill = (lit - i as f32).clamp(0.0, 1.0);
            let color = if i + 1 == peak && peak > 0 && fill < 1.0 {
                alpha(zone(db), 0.85 * strength.max(0.6))
            } else if fill > 0.0 {
                let c = zone(db);
                Color { a: 0.25 + 0.75 * fill * strength, ..c }
            } else {
                HOVER
            };
            let x = i as f32 * (w + GAP);
            frame.fill(&Path::rounded_rectangle(Point::new(x, 0.0), Size::new(w, h), (h / 2.0).min(2.0).into()), color);
        }
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rises_fast_falls_slow_and_holds_its_peak() {
        let mut b = Ballistics::default();
        for _ in 0..6 {
            b.step(0.5, 1.0 / 60.0); // -6 dB for 100 ms
        }
        assert!(b.db > -8.0, "attack reaches the level within 100 ms: {}", b.db);
        let peak = b.peak_db;
        for _ in 0..12 {
            b.step(0.0, 1.0 / 60.0); // 200 ms of silence
        }
        assert!(b.db > -30.0, "release is slow: {}", b.db);
        assert_eq!(b.peak_db, peak, "the peak holds");
        for _ in 0..600 {
            b.step(0.0, 1.0 / 60.0);
        }
        assert!(!b.is_moving(), "settles at the floor");
    }
}
