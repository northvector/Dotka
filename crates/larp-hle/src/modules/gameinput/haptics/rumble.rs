//! The motors' part of a DualSense's vibration. It has no motors: it makes
//! classic rumble on the actuators, and only while the audio haptics are off
//! ("haptics select" in its reports; vingt-2/dualsense-companion). With them
//! on, a report's motor bytes are not felt, on the cable or over Bluetooth.
//! So while the haptics play, the title's motor effects (hits, shots, the
//! scripts' pad shakes) are played here as part of them.

use std::sync::atomic::{AtomicU32, Ordering};

use super::{RATE, pole};

/// The left, heavy motor's wave and the right, light one's: both low enough
/// to be felt and not heard.
const HZ: [f64; 2] = [62.0, 150.0];
/// The levels follow over this long, so that no effect begins with a click.
const FOLLOW_S: f64 = 0.004;
/// Below it a motor stands still.
const STILL: f32 = 1e-3;

/// The speeds asked for: the left in the upper half, the right in the lower.
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The motors' speeds from now on, before the strength setting.
pub(in super::super) fn ask((left, right): (u16, u16)) {
    ASKED.store(u32::from(left) << 16 | u32::from(right), Ordering::Relaxed);
}

/// Whether a motor is to run now.
pub(super) fn on() -> bool {
    ASKED.load(Ordering::Relaxed) != 0
}

#[derive(Default)]
pub(super) struct Rumble {
    level: [f32; 2],
    phase: [f64; 2],
}

impl Rumble {
    /// The motors' next sample on the left and the right.
    pub(super) fn next(&mut self) -> [f32; 2] {
        let asked = ASKED.load(Ordering::Relaxed);
        self.at([(asked >> 16) as u16, asked as u16])
    }

    fn at(&mut self, asked: [u16; 2]) -> [f32; 2] {
        static FOLLOW: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| pole(FOLLOW_S) as f32);
        std::array::from_fn(|i| {
            let to = f32::from(asked[i]) / 65535.0;
            self.level[i] += (to - self.level[i]) * *FOLLOW;
            if to == 0.0 && self.level[i] < STILL {
                (self.level[i], self.phase[i]) = (0.0, 0.0);
                return 0.0;
            }
            self.phase[i] = (self.phase[i] + HZ[i] / f64::from(RATE)).fract();
            self.level[i] * (std::f64::consts::TAU * self.phase[i]).sin() as f32
        })
    }

    /// Whether it still plays, or is about to.
    pub(super) fn playing(&self) -> bool {
        on() || self.level != [0.0; 2]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_motor_runs_on_its_side_at_its_speed_without_a_click() {
        let mut rumble = Rumble::default();
        let (mut last, mut most) = ([0f32; 2], [0f32; 2]);
        for i in 0..48_000 {
            let now = rumble.at(if i < 24_000 { [65535, 0] } else { [0, 32768] });
            // The steepest step of the light motor's own wave.
            let steepest = (std::f64::consts::TAU * HZ[1] / f64::from(RATE)) as f32 + 0.006;
            assert!((0..2).all(|s| (now[s] - last[s]).abs() < steepest), "{i}: {last:?} {now:?}");
            if i < 24_000 {
                assert_eq!(now[1], 0.0);
                most[0] = most[0].max(now[0].abs());
            } else if i > 26_400 {
                assert_eq!(now[0], 0.0);
                most[1] = most[1].max(now[1].abs());
            }
            last = now;
        }
        assert!((most[0] - 1.0).abs() < 0.01 && (most[1] - 0.5).abs() < 0.01, "{most:?}");
        for _ in 0..4800 {
            rumble.at([0, 0]);
        }
        assert_eq!(rumble.level, [0.0; 2]);
    }
}
