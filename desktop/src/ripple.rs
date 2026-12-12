//! The touch ripple (#3443, part of #2501): a short ring where a tap lands, or where a gesture
//! starts and ends, drawn over the screen by [`crate::overlays::layer`].
//!
//! [`Ripples`] is pure state: the clock is a parameter (the poll's frame clock, in seconds), so
//! no timer thread runs and a test steps a fake clock. Under the host's reduce-motion setting no
//! ripple is recorded at all.

use std::sync::atomic::{AtomicBool, Ordering};

use sim_core::gesture::Phase;

/// How long one ripple lives, in seconds.
pub const LIFE: f32 = 0.4;
/// A ripple's final radius, in points.
pub const RADIUS: f32 = 24.0;
/// How far (device pixels) a press may move and still be a tap, which ripples once.
const TAP_SLOP: f32 = 12.0;
/// The ring's opacity when it appears.
const ALPHA: f32 = 0.45;

/// One ripple at an instant: where, how big, how opaque.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// The center, in device pixels.
    pub at: (f32, f32),
    /// Points.
    pub radius: f32,
    /// 0 to 1.
    pub alpha: f32,
}

#[derive(Debug, Default)]
pub struct Ripples {
    items: Vec<(f32, f32, f32)>,
    /// Where and when the press in progress began.
    down: Option<(f32, f32, f32)>,
    /// The frame clock of the last poll, in seconds.
    pub now: f32,
    /// Set by the view each frame (it reads `Cx`); atomic because the view holds `&State`.
    reduced: AtomicBool,
}

impl Ripples {
    pub fn note_reduced_motion(&self, reduced: bool) {
        self.reduced.store(reduced, Ordering::Relaxed);
    }

    fn reduced(&self) -> bool {
        self.reduced.load(Ordering::Relaxed)
    }

    /// One touch sample at `t` seconds. A press ripples where it lands; its release ripples too
    /// unless the press was a tap, which ripples once.
    pub fn touch(&mut self, t: f32, phase: Phase, x: f32, y: f32) {
        match phase {
            Phase::Down => {
                self.down = Some((x, y, t));
                self.add(t, x, y);
            }
            Phase::Up => {
                if let Some((dx, dy, _)) = self.down.take()
                    && (x - dx).hypot(y - dy) > TAP_SLOP
                {
                    self.add(t, x, y);
                }
            }
            _ => {}
        }
    }

    fn add(&mut self, t: f32, x: f32, y: f32) {
        if !self.reduced() {
            self.items.push((x, y, t));
        }
    }

    /// The rings to draw at `t`: expanding and fading, the oldest first. None under reduce motion.
    pub fn frames(&self, t: f32) -> Vec<Frame> {
        if self.reduced() {
            return Vec::new();
        }
        self.items
            .iter()
            .filter_map(|&(x, y, start)| {
                let age = (t - start) / LIFE;
                (0.0..1.0).contains(&age).then(|| {
                    let ease = 1.0 - (1.0 - age).powi(3);
                    Frame { at: (x, y), radius: RADIUS * (0.25 + 0.75 * ease), alpha: ALPHA * (1.0 - age) }
                })
            })
            .collect()
    }

    /// Whether a ripple is still on its way at `t`: the poll wakes for a frame while so.
    pub fn active(&self, t: f32) -> bool {
        !self.reduced() && self.items.iter().any(|&(_, _, start)| t - start < LIFE)
    }

    /// Forgets the ripples that ended before `t`; whether any went (the screen redraws without).
    pub fn prune(&mut self, t: f32) -> bool {
        let before = self.items.len();
        self.items.retain(|&(_, _, start)| t - start < LIFE);
        self.items.len() != before
    }

    /// A device switch drops them.
    pub fn clear(&mut self) {
        self.items.clear();
        self.down = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ripple_frames_over_time_on_a_fake_clock() {
        let mut r = Ripples::default();
        r.touch(1.0, Phase::Down, 100.0, 200.0);
        let at = |t: f32| r.frames(t);
        assert!(at(0.9).is_empty(), "nothing before it starts");
        let first = at(1.0);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].at, (100.0, 200.0));
        assert!((first[0].alpha - ALPHA).abs() < 1e-6);
        let (mid, late) = (at(1.0 + LIFE / 2.0)[0], at(1.0 + LIFE * 0.9)[0]);
        assert!(first[0].radius < mid.radius && mid.radius < late.radius, "it grows");
        assert!(first[0].alpha > mid.alpha && mid.alpha > late.alpha, "it fades");
        assert!(late.radius <= RADIUS);
        assert!(at(1.0 + LIFE * 1.01).is_empty(), "gone at the end of its life");
        assert!(r.active(1.2) && !r.active(1.0 + LIFE * 1.01));
    }

    #[test]
    fn ripple_a_tap_rings_once_and_a_gesture_at_both_ends() {
        let mut tap = Ripples::default();
        tap.touch(0.0, Phase::Down, 50.0, 50.0);
        tap.touch(0.05, Phase::Up, 52.0, 51.0);
        assert_eq!(tap.frames(0.1).len(), 1);
        let mut swipe = Ripples::default();
        swipe.touch(0.0, Phase::Down, 50.0, 400.0);
        swipe.touch(0.1, Phase::Move, 50.0, 200.0);
        swipe.touch(0.2, Phase::Up, 50.0, 100.0);
        let f = swipe.frames(0.25);
        assert_eq!(f.iter().map(|f| f.at).collect::<Vec<_>>(), [(50.0, 400.0), (50.0, 100.0)]);
    }

    #[test]
    fn ripple_none_under_reduce_motion() {
        let mut r = Ripples::default();
        r.note_reduced_motion(true);
        r.touch(0.0, Phase::Down, 10.0, 10.0);
        r.touch(0.1, Phase::Up, 300.0, 10.0);
        assert!(r.frames(0.05).is_empty() && !r.active(0.05));
        // Motion back on: new touches ripple again, and nothing recorded earlier shows.
        r.note_reduced_motion(false);
        assert!(r.frames(0.05).is_empty());
        r.touch(1.0, Phase::Down, 10.0, 10.0);
        assert_eq!(r.frames(1.1).len(), 1);
        r.note_reduced_motion(true);
        assert!(r.frames(1.1).is_empty(), "a setting turned on mid-ripple ends it");
    }

    #[test]
    fn ripple_prune_and_clear() {
        let mut r = Ripples::default();
        r.touch(0.0, Phase::Down, 1.0, 1.0);
        r.touch(1.0, Phase::Down, 2.0, 2.0);
        assert!(r.prune(1.1));
        assert!(!r.prune(1.1), "nothing more to forget");
        assert_eq!(r.items.len(), 1);
        r.clear();
        assert!(!r.active(1.1));
    }
}
