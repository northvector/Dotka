//! How strong the haptics and the motors go out (F10's Vibration Strength),
//! the same samples over USB and Bluetooth at every step, and whether Windows
//! still plays them over USB.

use std::time::{Duration, Instant};

use larp_game::settings::ControllerOption;

/// Louder than this the levels made stronger bend.
const KNEE: f32 = 0.5;
/// What of the way to a new strength a sample goes (10 ms), and what of a peak
/// is kept to the next one (100 ms).
const GLIDE: f32 = 1.0 / 480.0;
const HOLD: f32 = 1.0 - 1.0 / 4800.0;

/// The strength now: Vibration Strength times Haptics Boost. 1 for the
/// samples as they are (a PS5's), the default, up to 10 at boost max, and 0
/// for off.
/// None while the title's own vibration setting is off, and while the keyboard
/// and mouse or another pad are in use: the haptics fade out and the motors
/// stop, over USB and Bluetooth, and come back as the pad is touched.
pub(in super::super) fn strength() -> f32 {
    if !super::super::Feedback::current().enabled() || super::super::playstation_aside() {
        return 0.0;
    }
    let chosen = super::super::options::chosen;
    chosen(ControllerOption::VibrationStrength).unwrap_or_else(super::bluetooth::strength)
        * chosen(ControllerOption::HapticsBoost).unwrap_or(1.0)
}

/// The level `x` (0 to 1) made `strength` times stronger: exact up to
/// [`KNEE`], bent from there so that full stays full and what was apart stays
/// apart. At 1 and below it is `x * strength`.
pub(in super::super) fn level(x: f32, strength: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if strength <= 1.0 || x * strength <= KNEE {
        return x * strength.max(0.0);
    }
    let from = KNEE / strength;
    let part = (x - from) / (1.0 - from);
    let slope = (strength - KNEE) / (1.0 - KNEE);
    KNEE + (1.0 - KNEE) * slope * part / (1.0 + (slope - 1.0) * part)
}

/// The motors' speeds as strong as the setting says, on either connection.
pub(in super::super) fn motors((low, high): (u16, u16), strength: f32) -> (u16, u16) {
    if strength == 1.0 {
        return (low, high);
    }
    let one = |speed: u16| (level(f32::from(speed) / 65535.0, strength) * 65535.0).round() as u16;
    (one(low), one(high))
}

/// Makes the haptics stronger or weaker by turning each channel up or down as
/// a whole, by how loud it has just been: the waves keep their shape, where
/// cutting off their tops would distort them.
pub(super) struct Strength {
    now: f32,
    peak: [f32; 2],
}

impl Strength {
    pub(super) fn new(strength: f32) -> Self {
        Self { now: strength, peak: [0.0; 2] }
    }

    /// The next frame, towards `strength` without a step.
    pub(super) fn push(&mut self, frame: [f32; 2], strength: f32) -> [f32; 2] {
        self.now += (strength - self.now) * GLIDE;
        if (strength - self.now).abs() < 1e-4 {
            self.now = strength;
        }
        let mut out = frame;
        for (x, peak) in out.iter_mut().zip(&mut self.peak) {
            *peak = x.abs().max(*peak * HOLD);
            if self.now != 1.0 {
                *x *= if *peak > 1e-9 { level(*peak, self.now) / *peak } else { self.now };
            }
        }
        out
    }
}

/// Brings in the first effect of a connection from silence (10 ms), for it may
/// begin in the middle of one. Ahead of the filter, which smooths the rest,
/// and again after the strength, so that it takes as long at every step.
#[derive(Default)]
pub(super) struct Rise(u16);

impl Rise {
    const FRAMES: u16 = 480;

    pub(super) fn push(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if self.0 == Self::FRAMES || self.0 == 0 && frame == [0.0; 2] {
            return frame;
        }
        self.0 += 1;
        frame.map(|x| x * f32::from(self.0) / f32::from(Self::FRAMES))
    }
}

/// Lets the last `frames` of a connection end in silence.
pub(super) fn fade_out(frames: &mut [[f32; 2]]) {
    let n = frames.len() as f32;
    for (i, frame) in frames.iter_mut().enumerate() {
        *frame = frame.map(|x| x * (n - 1.0 - i as f32) / n);
    }
}

/// Whether the endpoint still plays what it is given: one that holds frames
/// and takes none of them for [`Self::STUCK`] has stopped, also where Windows
/// says nothing of it.
pub(super) struct Flow {
    given: u64,
    taken: u64,
    since: Instant,
}

impl Flow {
    const STUCK: Duration = Duration::from_millis(2000);

    pub(super) fn new(now: Instant) -> Self {
        Self { given: 0, taken: 0, since: now }
    }

    pub(super) fn gave(&mut self, frames: usize) {
        self.given += frames as u64;
    }

    /// With `padding` frames still in the endpoint: true once it has stopped.
    pub(super) fn stopped(&mut self, padding: u32, now: Instant) -> bool {
        let taken = self.given.saturating_sub(u64::from(padding));
        if padding == 0 || taken != self.taken {
            (self.taken, self.since) = (taken, now);
        }
        now.saturating_duration_since(self.since) >= Self::STUCK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_strongest_step_and_off_is_silent() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "controller_vibration_strength").unwrap();
        let default = def.choices.iter().find(|c| Some(c.text) == def.target.layer_default()).unwrap();
        assert_eq!((default.text, default.value as f32), ("10", super::super::bluetooth::STRENGTH));
        assert_eq!(def.choices.last().map(|c| c.text), Some("10"));
        let off = def.choices.iter().find(|c| c.text == "off").unwrap().value as f32;
        let mut s = Strength::new(off);
        assert_eq!((motors((65535, 300), off), s.push([1.0, -0.5], off)), ((0, 0), [0.0, 0.0]));
    }

    #[test]
    fn the_default_changes_nothing_at_all() {
        let mut s = Strength::new(1.0);
        for i in 0..5000 {
            let x = (i as f32 * 0.031).sin() * if i % 700 < 300 { 1.0 } else { 0.02 };
            assert_eq!(s.push([x, -x], 1.0), [x, -x]);
        }
        for speeds in [(0, 0), (1, 65535), (12345, 300)] {
            assert_eq!(motors(speeds, 1.0), speeds);
        }
    }

    #[test]
    fn levels_rise_with_the_step_and_never_pass_full() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "controller_vibration_strength").unwrap();
        // The steps up to 10, then 10 at each boost.
        let boosts = larp_game::settings::HAPTICS_BOOSTS.iter().skip(1);
        let steps: Vec<f32> = def.choices.iter().skip(1).chain(boosts).map(|c| c.value as f32).collect();
        for pair in steps.windows(2) {
            for i in 1..=100 {
                let x = i as f32 / 100.0;
                let (weaker, stronger) = (level(x, pair[0]), level(x, pair[1]));
                assert!(stronger <= 1.0 && stronger >= weaker - 1e-6, "{x} at {pair:?}: {weaker} {stronger}");
                assert!(level(x, pair[1]) > level(x - 0.01, pair[1]), "{x} at {}", pair[1]);
            }
        }
        // Weak effects are exactly that much stronger, full stays full.
        assert!((level(0.1, 2.5) - 0.25).abs() < 1e-6 && (level(1.0, 2.5) - 1.0).abs() < 1e-6);
        assert!((level(1.0, 0.25) - 0.25).abs() < 1e-6);
        // No step where the bend begins or the strength passes 100%.
        assert!((level(0.2501, 2.0) - level(0.2499, 2.0)).abs() < 1e-3);
        assert!((level(0.9, 1.0001) - 0.9).abs() < 1e-3);
        assert_eq!(motors((0, 65535), 2.5), (0, 65535));
        assert_eq!(motors((20000, 65535), 0.5), (10000, 32768));
        assert!(motors((20000, 0), 2.0).0 > 30000);
    }

    /// How much of a steady tone of `x` at `strength` is not that tone.
    fn distortion(x: f64, strength: f32) -> (f64, f64) {
        let mut s = Strength::new(strength);
        let w = 2.0 * std::f64::consts::PI * 150.0 / 48_000.0;
        let out: Vec<f64> = (0..48_000).map(|i| f64::from(s.push([(x * (w * i as f64).sin()) as f32; 2], strength)[0])).collect();
        assert!(out.iter().all(|y| y.abs() <= 1.0));
        let tail = &out[24_000..];
        let n = tail.len() as f64;
        let part = |f: fn(f64) -> f64| tail.iter().enumerate().map(|(i, y)| y * f(w * (i + 24_000) as f64)).sum::<f64>() * 2.0 / n;
        let tone = part(f64::sin).hypot(part(f64::cos));
        let all = tail.iter().map(|y| y * y).sum::<f64>() / n;
        (tone, ((all - tone * tone / 2.0).max(0.0) / all).sqrt())
    }

    #[test]
    fn strong_effects_are_limited_without_distortion() {
        for (x, strength) in [(1.0, 10.0), (0.3, 10.0), (0.1, 10.0), (1.0, 5.5), (0.3, 5.5), (1.0, 5.0), (0.3, 5.0), (0.6, 2.5), (0.6, 1.5), (0.9, 1.25)] {
            let (tone, rest) = distortion(x, strength);
            assert!(tone >= x * 0.98 && rest < 0.02, "{x} at {strength}: {tone:.3}, {:.2}% of it off", rest * 100.0);
        }
    }

    #[test]
    fn a_new_strength_comes_without_a_click() {
        let mut s = Strength::new(0.25);
        // The largest change from sample to sample of a steady level is a
        // click's: turned from the weakest to the strongest and back.
        let (mut last, mut most) = (0.0f32, 0f32);
        for i in 0..20_000 {
            let strength = if (5000..12_000).contains(&i) { 2.5 } else { 0.25 };
            let y = s.push([0.4; 2], strength)[0];
            if i > 0 {
                most = most.max((y - last).abs());
            }
            last = y;
        }
        assert!(most < 0.003, "{most}");
        assert!((last - 0.1).abs() < 1e-4, "{last}");
        // And it has arrived after 100 ms.
        let mut s = Strength::new(1.0);
        let y = (0..4800).map(|_| s.push([0.1; 2], 2.0)[0]).last().unwrap();
        assert!((y - 0.2).abs() < 1e-3, "{y}");
    }

    #[test]
    fn a_connection_begins_and_ends_without_a_click() {
        // A loud effect that is already going on, through both ends.
        let mut rise = Rise::default();
        assert!((0..4800).all(|_| rise.push([0.0; 2]) == [0.0; 2]), "waits for it");
        let mut frames: Vec<[f32; 2]> = (0..9600).map(|_| rise.push([0.8, -0.8])).collect();
        assert!(frames[480..].iter().all(|f| *f == [0.8, -0.8]), "then exactly as it is");
        fade_out(&mut frames[9120..]);
        assert_eq!(frames[9599], [0.0; 2]);
        let mut last = 0.0;
        for [l, r] in frames {
            assert!((l - last).abs() < 0.003 && r == -l, "{last} {l} {r}");
            last = l;
        }
    }

    #[test]
    fn a_stream_that_stands_still_is_noticed_and_an_empty_one_is_not() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut flow = Flow::new(start);
        // Plays: given and taken.
        for i in 0..1000 {
            flow.gave(480);
            assert!(!flow.stopped(480, at(i * 10)));
        }
        // Nothing to play for a minute.
        assert!(!flow.stopped(0, at(10_000)) && !flow.stopped(0, at(70_000)));
        // Given more, which stays there.
        flow.gave(1152);
        assert!(!flow.stopped(1152, at(70_010)) && !flow.stopped(1152, at(71_900)));
        assert!(flow.stopped(1152, at(72_100)));
        // Held up itself: the endpoint went on meanwhile.
        let mut flow = Flow::new(start);
        flow.gave(1152);
        assert!(!flow.stopped(1152, at(0)) && !flow.stopped(100, at(5000)));
    }
}
