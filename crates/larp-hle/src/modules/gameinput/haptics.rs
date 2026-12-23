//! DualSense haptics (`LARP_DS_HAPTICS`, default on when a PlayStation
//! controller is detected; `0` disables): the PS5 build's haptic sounds,
//! played on the controller's actuators. Ported from lobomfz/VIctory-xmem#273
//! (`crates/victory-loader/src/haptics.rs`, f9b5585), Windows only.
//!
//! Sounds meant for the pad's actuators carry effect route 7, which both
//! builds' mixers send to the `PadHaptics` mix group. A mix group is one of
//! the title's software submixes: per channel, a buffer of 256 floats each
//! mixer frame (pointers at group+0x670, channel count at group+0x7d0). The
//! PS5 build hands that stereo submix to its pad's haptics port; the Xbox
//! build makes the same group but gives it no output (no sends, nothing at
//! group+0x7b0), so it reaches no speaker.
//!
//! A hook in front of the mixer's per-group output step (`0x144e59960`, run
//! on the title's mixer thread once per frame for each live group) copies
//! that group's two channels into a ring; a thread of ours plays the ring on
//! channels 3 and 4 (the actuators) of the controller's 4-channel USB audio
//! endpoint, "Speakers (DualSense Wireless Controller)", through WASAPI in
//! shared mode. Channel 2 is the pad's speaker, which gets the PS5's `Pad`
//! group (`speaker`); channel 1 stays silent. When the groups have nothing to
//! play the title skips them, and the endpoint plays silence.
//!
//! Gain: the title's audio settings give the group `Haptics_PS5_Gain`
//! (+20 dB) on the PS5 and `Haptics_XBOX_Gain` (0 dB) on the Xbox; the read of
//! the Xbox name is pointed at the PS5's. `LARP_HAPTICS_GAIN_DB` adds to it
//! (0 by default).
//!
//! What the actuators get: the DualSense takes every 16th sample of the
//! 48 kHz USB stream without filtering it first, so a tone above 1.5 kHz folds
//! back below it. The PS5 sends 3 kHz samples, which hold nothing above
//! 1.5 kHz; here each channel is low-passed below that ([`Band`]).
//! The gain, the filter and the streams' timing ([`Stream`]) are ported from
//! Chris346logo/dualsense-ps5-parity 1.3 (GPL-3.0-or-later).
//!
//! The actuators also sound like a small speaker above a few hundred hertz,
//! and the title's +20 dB often goes past full. So a steady sound above
//! [`SPLIT_HZ`] (the engine's haptics are its sound) is played as a felt
//! rumble as strong as it was, hits stay as they are, and a limit holds it
//! all below full ([`Felt`], [`Limit`]), the low part as full as its waves can
//! be without cutting their tops off ([`fuller`]). The title's motor effects
//! play in the same stream ([`rumble`]).
//!
//! Over Bluetooth there is no such endpoint: `bluetooth` sends both in the
//! pad's reports.
//! `LARP_HAPTICS_LOG=1` logs the group's state once and the levels and frame
//! counts every few seconds.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
#[cfg(windows)]
use std::sync::Condvar;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

pub(super) mod bluetooth;
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) mod usb;
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) mod rumble;
#[cfg(all(windows, feature = "diagnostics"))]
mod cadence;

/// The mixer's per-group output step (title offset) and its first 17 bytes
/// (`push rsi; push rdi; push rbx; sub rsp, 0xa0; mov rsi, [rcx+0x7b0]`, all
/// position independent).
const OUTPUT_STEP: usize = 0x4e5_9960;
const OUTPUT_PROLOGUE: [u8; 17] = [
    0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x8b, 0xb1, 0xb0, 0x07, 0x00,
    0x00,
];
/// The mix group manager (a pointer, title offset) and the `PadHaptics`
/// group's index (u16, a field of the audio engine object at 0x14aa31d00).
pub(super) const MANAGER: usize = 0xa92_4088;
const PAD_HAPTICS_ID: usize = 0xaa3_6944;
/// In the manager: group count (u32) and the groups (pointer).
pub(super) const GROUP_COUNT: usize = 0x14;
pub(super) const GROUPS: usize = 0x18;
pub(super) const GROUP_SIZE: usize = 0x820;
/// In a group: channel buffer pointers, channel count, output object,
/// output (send) count.
pub(super) const GROUP_BUFFERS: usize = 0x670;
pub(super) const GROUP_CHANNELS: usize = 0x7d0;
const GROUP_OUTPUT: usize = 0x7b0;
const GROUP_SENDS: usize = 0x7cc;

/// Samples per channel in a mixer frame.
pub(super) const FRAME: usize = 256;
/// The mixer's and the controller's rate.
const RATE: u32 = 48_000;
/// Ring capacity in stereo frames (~85 ms); older audio is dropped beyond it.
const RING: usize = 4096;
/// On top of the title's own gain for the group (the PS5's).
const DEFAULT_GAIN_DB: f32 = 0.0;

/// `mov edx, joaat("Haptics_XBOX_Gain")` in the audio settings'
/// registration, and the same with the PS5 build's `Haptics_PS5_Gain`.
const GAIN_NAME: usize = 0x5ad_0dd4;
const XBOX_GAIN: [u8; 5] = [0xba, 0x1b, 0x18, 0x13, 0xf6];
const PS5_GAIN: [u8; 5] = [0xba, 0x79, 0xf1, 0x2a, 0xe4];

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static PLAYER_STARTED: AtomicBool = AtomicBool::new(false);
/// Whether the haptics are on: the player runs, and nobody switched them off.
static WANTED: AtomicBool = AtomicBool::new(false);
/// Whether no DualSense is open: none came yet, or the last one went away. Only
/// a HID connection to one ends it ([`dualsense_open`]), never a sound output:
/// Windows can keep that, and open it again, after the pad is gone.
static LOST: AtomicBool = AtomicBool::new(true);
/// Whether the mixer hook takes the haptics, read by [`mixer_gate`]: they are
/// wanted, a DualSense's output is open, and it is not [`LOST`]. Only
/// [`follow_pad`] sets it.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LIVE_DISABLED: AtomicBool = AtomicBool::new(false);
static STOPPING: AtomicBool = AtomicBool::new(false);
static LOG: AtomicBool = AtomicBool::new(false);
static DESCRIBED: AtomicBool = AtomicBool::new(false);
/// Linear gain, as f32 bits.
static GAIN: AtomicU32 = AtomicU32::new(0);

/// Filter length: a Kaiser-windowed sinc (beta 5) cut at 1.3 kHz, 385 taps
/// at 48 kHz (4 ms delay). Flat to 1.1 kHz (-1.2 dB at 1.2 kHz), and at
/// least 53 dB down from 1.5 kHz on, where the pad's 3 kHz would fold it.
const TAPS: usize = 385;
const CUTOFF_HZ: f64 = 1300.0;
const BETA: f64 = 5.0;
/// 48 kHz to the pad's 3 kHz.
#[cfg(test)]
const STEP: usize = 16;

static FILTER: LazyLock<[f32; TAPS]> = LazyLock::new(|| {
    // The zeroth-order modified Bessel function of the first kind.
    let i0 = |x: f64| {
        let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
        while term > 1e-12 * sum {
            term *= (x / (2.0 * k)).powi(2);
            sum += term;
            k += 1.0;
        }
        sum
    };
    let middle = (TAPS - 1) as f64 / 2.0;
    let cut = 2.0 * CUTOFF_HZ / f64::from(RATE);
    let taps: Vec<f64> = (0..TAPS)
        .map(|n| {
            let m = n as f64 - middle;
            let sinc = if m == 0.0 { 1.0 } else { (std::f64::consts::PI * cut * m).sin() / (std::f64::consts::PI * cut * m) };
            let r = m / middle;
            sinc * i0(BETA * (1.0 - r * r).sqrt()) / i0(BETA)
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    std::array::from_fn(|n| (taps[n] / sum) as f32)
});

/// One stream's way to the pad: per channel, low-passed ([`FILTER`]), played
/// as the pad's actuators are felt and not heard ([`Felt`]), and held below
/// full without cutting the waves' tops off ([`Limit`]).
struct Band {
    /// Each channel's last [`TAPS`] samples, twice over (a window is then
    /// one slice, oldest first).
    history: Box<[[f32; 2 * TAPS]; 2]>,
    at: usize,
    felt: Box<[Felt; 2]>,
    limit: Box<[Limit<3>; 2]>,
    /// Holds what the low part, made fuller, and a hit come to together.
    last: Box<[Limit<1>; 2]>,
    rumble: rumble::Rumble,
}

impl Band {
    fn new() -> Band {
        Band {
            history: Box::new([[0.0; 2 * TAPS]; 2]),
            at: 0,
            felt: Box::new([Felt::new(), Felt::new()]),
            limit: Box::new([Limit::new(LIMIT), Limit::new(LIMIT)]),
            last: Box::new([Limit::new(LAST_LIMIT), Limit::new(LAST_LIMIT)]),
            rumble: Default::default(),
        }
    }

    /// The pad's sample for the next stream frame.
    fn push(&mut self, frame: [f32; 2]) -> [f32; 2] {
        for (history, x) in self.history.iter_mut().zip(frame) {
            // Louder than this is held at full all the same.
            let x = if x.is_finite() { x.clamp(-1000.0, 1000.0) } else { 0.0 };
            history[self.at] = x;
            history[self.at + TAPS] = x;
        }
        self.at = (self.at + 1) % TAPS;
        let at = self.at;
        let motors = self.rumble.next();
        let mut out = [0.0; 2];
        for (channel, out) in out.iter_mut().enumerate() {
            let below = dot(&self.history[channel][at..at + TAPS], &FILTER[..]);
            let [low, engine, hit] = self.felt[channel].push(below);
            let ([low, engine, hit], gain) = self.limit[channel].push([low + motors[channel], engine, hit]);
            let ([sum], _) = self.last[channel].push([fuller(low, gain) + engine + hit]);
            // The limits keep it below full; this only for their last rounding.
            *out = sum.clamp(-1.0, 1.0);
        }
        out
    }

    fn reset(&mut self) {
        *self = Band::new();
    }

    /// Whether the motors are to be heard of, with or without haptics.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn rumbling(&self) -> bool {
        self.rumble.playing()
    }
}

/// Where the haptics split in two. Below, what the actuators play is felt
/// more than heard, and goes as it is. Above, a steady sound (an engine, as
/// the title's engine haptics are its sound) makes the actuators sound like a
/// small speaker: it is played as a rumble ([`RUMBLE_HZ`]) as strong as it
/// was, its level and pitch followed. A hit (a crash, a shot, a curb) above
/// the split goes as it is, sharp.
const SPLIT_HZ: f64 = 200.0;
/// The rumble's frequency, from the low end to the high end of [`PITCH_HZ`],
/// the pitch of the sound above the split.
const RUMBLE_HZ: [f64; 2] = [55.0, 110.0];
const PITCH_HZ: [f64; 2] = [200.0, 1300.0];
/// Above the split, a hit: the level over [`FAST_S`] this many times the
/// level over [`SLOW_S`]: from the first on, wholly from the second.
const HIT_RATIO: [f64; 2] = [1.6, 3.0];
const FAST_S: f64 = 0.003;
const SLOW_S: f64 = 0.12;
/// The rumble's level follows over this long, its pitch over the second.
const LEVEL_S: f64 = 0.015;
const PITCH_S: f64 = 0.04;
/// A hit passes for this long after it is no longer told (its body).
const HIT_S: f64 = 0.06;
/// The sound is this far behind its measure (2 ms), so that a hit passes
/// from its very start.
const AHEAD: usize = 96;

/// The part of the way to a new value a one-pole filter goes each sample, for
/// a time constant of `seconds`.
fn pole(seconds: f64) -> f64 {
    1.0 - (-1.0 / (f64::from(RATE) * seconds)).exp()
}

/// A first- or second-order filter section (transposed direct form II).
#[derive(Clone, Copy)]
struct Section {
    b: [f64; 3],
    a: [f64; 2],
    s: [f64; 2],
}

impl Section {
    /// The halves of a fifth-order Butterworth split at [`SPLIT_HZ`]
    /// (bilinear, prewarped): the low and the high part. Together they are
    /// all-pass (a hit passes whole), and their powers add up to the input's
    /// at every frequency (the rumble is as strong as what it replaces).
    /// 30 dB an octave: an octave below, a tenth of a percent is the rumble's.
    fn split() -> ([Section; 3], [Section; 3]) {
        let k = (std::f64::consts::PI * SPLIT_HZ / f64::from(RATE)).tan();
        let section = |b: [f64; 3], a: [f64; 2]| Section { b, a, s: [0.0; 2] };
        let one = 1.0 / (1.0 + k);
        let first = |b: [f64; 3]| section(b, [(k - 1.0) * one, 0.0]);
        // The pole pairs at 36 and 72 degrees from the real axis.
        let pair = |q: f64, high: bool| {
            let n = 1.0 / (1.0 + k / q + k * k);
            let b = if high { [n, -2.0 * n, n] } else { [k * k * n, 2.0 * k * k * n, k * k * n] };
            section(b, [2.0 * (k * k - 1.0) * n, (1.0 - k / q + k * k) * n])
        };
        let q = [1.0 / (2.0 * 36f64.to_radians().cos()), 1.0 / (2.0 * 72f64.to_radians().cos())];
        (
            [first([k * one, k * one, 0.0]), pair(q[0], false), pair(q[1], false)],
            [first([one, -one, 0.0]), pair(q[0], true), pair(q[1], true)],
        )
    }

    /// `x` through both sections of a half.
    fn both(half: &mut [Section; 3], x: f64) -> f64 {
        half.iter_mut().fold(x, |x, section| section.run(x))
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.s[0];
        self.s[0] = self.b[1] * x - self.a[0] * y + self.s[1];
        self.s[1] = self.b[2] * x - self.a[1] * y;
        // No denormals once the sound is over.
        if y.abs() < 1e-30 && self.s[0].abs() < 1e-30 {
            self.s = [0.0; 2];
        }
        y
    }
}

/// One channel's haptics, as the actuators are felt and not heard: see
/// [`SPLIT_HZ`].
struct Felt {
    low: [Section; 3],
    high: [Section; 3],
    /// The upper part's power over [`FAST_S`], [`SLOW_S`] and [`LEVEL_S`],
    /// and how often it crosses zero.
    fast: f64,
    slow: f64,
    level: f64,
    crossings: f64,
    last: f64,
    /// How much of the upper part is a hit, 0 to 1.
    hit: f64,
    /// The rumble's phase, in turns.
    phase: f64,
    /// The low and the high part, [`AHEAD`] samples late.
    late: [[f64; 2]; AHEAD],
    at: usize,
}

impl Felt {
    fn new() -> Felt {
        let (low, high) = Section::split();
        Felt {
            low,
            high,
            fast: 0.0,
            slow: 0.0,
            level: 0.0,
            crossings: 0.0,
            last: 0.0,
            hit: 0.0,
            phase: 0.0,
            late: [[0.0; 2]; AHEAD],
            at: 0,
        }
    }

    /// The low part, the steady upper part as a rumble, and the hits.
    fn push(&mut self, x: f32) -> [f32; 3] {
        static POLES: LazyLock<[f64; 5]> =
            LazyLock::new(|| [pole(FAST_S), pole(SLOW_S), pole(LEVEL_S), pole(PITCH_S), 1.0 - pole(HIT_S)]);
        let [fast, slow, level, pitch, hold] = *POLES;
        let x = f64::from(x);
        let (low, high) = (Section::both(&mut self.low, x), Section::both(&mut self.high, x));
        let power = high * high;
        self.fast += (power - self.fast) * fast;
        self.slow += (power - self.slow) * slow;
        self.level += (power - self.level) * level;
        let crossed = (high > 0.0) != (self.last > 0.0) && high != 0.0;
        self.crossings += (f64::from(u8::from(crossed)) - self.crossings) * pitch;
        self.last = high;
        let ratio = if self.slow > 1e-18 { (self.fast / self.slow).sqrt() } else { 0.0 };
        let t = ((ratio - HIT_RATIO[0]) / (HIT_RATIO[1] - HIT_RATIO[0])).clamp(0.0, 1.0);
        self.hit = (t * t * (3.0 - 2.0 * t)).max(self.hit * hold);
        if self.hit < 1e-9 {
            self.hit = 0.0;
        }
        if self.fast < 1e-30 && self.slow < 1e-30 && self.level < 1e-30 {
            (self.fast, self.slow, self.level) = (0.0, 0.0, 0.0);
        }
        let [low, high] = std::mem::replace(&mut self.late[self.at], [low, high]);
        self.at = (self.at + 1) % AHEAD;
        // Two crossings a wave.
        let heard = self.crossings * f64::from(RATE) / 2.0;
        let along = ((heard - PITCH_HZ[0]) / (PITCH_HZ[1] - PITCH_HZ[0])).clamp(0.0, 1.0);
        self.phase = (self.phase + (RUMBLE_HZ[0] + along * (RUMBLE_HZ[1] - RUMBLE_HZ[0])) / f64::from(RATE)).fract();
        // A sine's power is half its peak's square.
        let rumble = (2.0 * self.level).sqrt() * (std::f64::consts::TAU * self.phase).sin();
        // The hit and the rumble are apart: their powers add up.
        [low as f32, ((1.0 - self.hit).sqrt() * rumble) as f32, (self.hit.sqrt() * high) as f32]
    }
}

/// Up to the first the haptics go as they are; above, the limit bends them
/// towards the second, just below full, which they never pass.
const LIMIT: [f32; 2] = [0.8, 0.98];
/// The same after [`fuller`], whose waves are at full already.
const LAST_LIMIT: [f32; 2] = [0.95, 0.995];
/// The limit's gain at which [`fuller`] is wholly on: 3 dB past full.
const FULL_FROM: f32 = 0.7;
/// The limit sees this far ahead (1 ms) and turns down within it. It keeps
/// its level for the second time (a slow wave's whole period, so that it
/// does not turn up and down within one), then turns up over the third.
const LOOK: usize = 48;
const LIMIT_HOLD_S: f64 = 0.03;
const LIMIT_UP_S: f64 = 0.08;

/// Holds a channel below full by turning it down as a whole, as far as its
/// loudest part ahead needs: the waves keep their shape, where cutting off
/// their tops (the title's +20 dB often goes past full) made a buzz the
/// actuators played out loud.
struct Limit<const N: usize> {
    knee: f32,
    top: f32,
    /// The parts of the sound, turned down together by what their sum needs.
    late: [[f32; N]; LOOK],
    needs: [f32; LOOK],
    at: usize,
    gain: f32,
    /// Samples left before it may turn up.
    held: u32,
}

impl<const N: usize> Limit<N> {
    fn new([knee, top]: [f32; 2]) -> Self {
        Limit { knee, top, late: [[0.0; N]; LOOK], needs: [1.0; LOOK], at: 0, gain: 1.0, held: 0 }
    }

    /// `level` bent above the knee: the same slope there, and below 1.
    fn bent(&self, level: f32) -> f32 {
        if level <= self.knee {
            return level;
        }
        self.knee + (self.top - self.knee) * ((level - self.knee) / (self.top - self.knee)).tanh()
    }

    /// The parts, held below full, and by how much.
    fn push(&mut self, x: [f32; N]) -> ([f32; N], f32) {
        static UP: LazyLock<f32> = LazyLock::new(|| pole(LIMIT_UP_S) as f32);
        const DOWN: f32 = 8.0 / LOOK as f32;
        const HOLD: u32 = (LIMIT_HOLD_S * RATE as f64) as u32;
        let level = x.iter().sum::<f32>().abs();
        let need = if level > self.knee { self.bent(level) / level } else { 1.0 };
        let want = self.needs.iter().fold(need, |a, &b| a.min(b));
        let out = std::mem::replace(&mut self.late[self.at], x);
        self.needs[self.at] = need;
        self.at = (self.at + 1) % LOOK;
        if want < self.gain {
            self.gain += (want - self.gain) * DOWN;
            self.held = HOLD;
        } else if want < self.gain * 1.02 {
            self.held = HOLD;
        } else if self.held > 0 {
            self.held -= 1;
        } else {
            self.gain += (want - self.gain) * *UP;
        }
        (out.map(|x| x * self.gain), self.gain)
    }
}

/// The low part `x`, which the limit turned down to `gain`, as strong as a
/// wave can be that stays below full: rounder at the top, which gives a tone
/// 15% more than its own full. The PS5 cuts the tops off there, which is as
/// much and a little more, and buzzes. Below full nothing is changed.
fn fuller(x: f32, gain: f32) -> f32 {
    let part = ((1.0 - gain) / (1.0 - FULL_FROM)).clamp(0.0, 1.0);
    let x = x.clamp(-1.0, 1.0);
    // The sine's third harmonic, a sixth of it, taken off its top.
    let round = 3f32.sqrt() * (x - 4.0 / 9.0 * x * x * x);
    x + (round - x) * part
}

/// `a . b`, in eight lanes (vectorised).
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0f32; 8];
    let (a8, b8) = (a.chunks_exact(8), b.chunks_exact(8));
    let tail: f32 = a8.remainder().iter().zip(b8.remainder()).map(|(x, y)| x * y).sum();
    for (x, y) in a8.zip(b8) {
        for i in 0..8 {
            lanes[i] += x[i] * y[i];
        }
    }
    lanes.iter().sum::<f32>() + tail
}

/// A sound starts playing once this much of it is queued (16 ms; the
/// mixer's frames come in bursts, and the endpoint's queue rides them
/// out), or its first frame has waited as long (a shorter sound).
const START: usize = 768;
const START_WAIT: Duration = Duration::from_millis(16);
/// The endpoint is kept at most this full (24 ms).
const TARGET: u32 = 1152;
/// More than this queued in all (60 ms: the mixer's clock well ahead of
/// the pad's) goes back to [`START`], the oldest frames dropped.
const MOST: usize = 2880;
/// Once the queue is empty, the endpoint is kept from running dry with
/// silence (above 3 ms, topped up by 2 ms), which also plays out the
/// filter's tail...
const LOW: u32 = 144;
const TOP_UP: u32 = 96;
/// ...until this much silence (50 ms): the sound is over.
const QUIET: usize = 2400;
/// One stream's way to the endpoint: a sound starts once [`START`] of it
/// is queued (or its first frame has waited [`START_WAIT`]) and ends after
/// [`QUIET`] frames with nothing from it.
#[derive(Default)]
struct Stream {
    playing: bool,
    waiting: Option<Instant>,
    quiet: usize,
}

impl Stream {
    /// Whether to take its frames now, with `queued` of them waiting.
    fn ready(&mut self, queued: usize) -> bool {
        if self.playing {
            return true;
        }
        if queued == 0 {
            self.waiting = None;
            return false;
        }
        let since = *self.waiting.get_or_insert_with(Instant::now);
        if queued < START && since.elapsed() < START_WAIT {
            return false;
        }
        *self = Stream { playing: true, waiting: None, quiet: 0 };
        true
    }

    /// After `n` frames went out, `real` of them its own: false once the
    /// sound is over.
    fn played(&mut self, n: usize, real: usize) -> bool {
        self.quiet = if real > 0 { 0 } else { self.quiet + n };
        if self.quiet >= QUIET {
            self.playing = false;
        }
        self.playing
    }
}

/// The oldest frames to drop from `queued` when it and the endpoint's
/// `padding` together pass [`MOST`] (the mixer's clock ahead of the
/// pad's): back to [`START`].
fn excess(queued: usize, padding: u32) -> usize {
    let total = queued + padding as usize;
    if total > MOST { (total - START).min(queued) } else { 0 }
}

/// Whether the pad's endpoint is open.
static PLAYING: AtomicBool = AtomicBool::new(false);

/// Changes what [`ACTIVE`] follows, then it. Off, what is in the ring goes.
fn follow_pad(change: impl FnOnce()) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    change();
    let on = WANTED.load(Ordering::Acquire) && PLAYING.load(Ordering::Acquire) && !LOST.load(Ordering::Acquire);
    if ACTIVE.swap(on, Ordering::AcqRel) && !on {
        clear_pending();
    }
}

/// The player: whether it has a DualSense's output open. That says nothing of
/// the pad ([`LOST`]).
fn set_playing(on: bool) {
    follow_pad(|| PLAYING.store(on, Ordering::Release));
}

/// The HID pads: whether any DualSense is open. Without one the mixer is the
/// title's own again when this returns, however long Windows keeps the pad's
/// output.
pub(super) fn dualsense_open(any: bool) {
    follow_pad(|| LOST.store(!any, Ordering::Release));
}

/// Whether the haptics go to the pad: the PS5's behaviour that goes with
/// them (`engine_haptics`, `ps5_rumble`) is on only then. Not while another
/// pad is the one in use: that one gets the title's own rumble.
pub(super) fn playing() -> bool {
    PLAYING.load(Ordering::Relaxed) && ACTIVE.load(Ordering::Relaxed) && !super::other_pad_in_use()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HapticsSetting {
    Off,
    Auto,
    ForceOn,
}

fn parse_haptics_setting(raw: Option<&str>) -> HapticsSetting {
    let Some(val) = raw.map(str::trim) else {
        return HapticsSetting::Auto;
    };
    if val.is_empty() {
        return HapticsSetting::Auto;
    }
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return HapticsSetting::Off;
    }
    if val == "1"
        || val.eq_ignore_ascii_case("on")
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("yes")
    {
        return HapticsSetting::ForceOn;
    }
    HapticsSetting::Auto
}

/// Stereo frames from the mixer to the player.
struct Ring {
    data: Box<[[f32; 2]]>,
    start: usize,
    len: usize,
    /// For the log: mixer frames seen, frames dropped, peak before gain.
    frames: u64,
    dropped: u64,
    peak: f32,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            data: vec![[0.0; 2]; capacity].into_boxed_slice(),
            start: 0,
            len: 0,
            frames: 0,
            dropped: 0,
            peak: 0.0,
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) {
        let cap = self.data.len();
        for (&l, &r) in left.iter().zip(right) {
            if self.len == cap {
                self.start = (self.start + 1) % cap;
                self.len -= 1;
                self.dropped += 1;
            }
            self.data[(self.start + self.len) % cap] = [l, r];
            self.len += 1;
            self.peak = self.peak.max(l.abs()).max(r.abs());
        }
        self.frames += 1;
    }

    /// Takes up to `out.len()` frames; returns how many.
    fn pop_into(&mut self, out: &mut [[f32; 2]]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.data.len();
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.data[(self.start + i) % cap];
        }
        self.start = (self.start + n) % cap;
        self.len -= n;
        n
    }

    /// Drops the oldest frames beyond `max`, so latency stays bounded when
    /// the mixer runs a little faster than the controller.
    fn trim(&mut self, max: usize) {
        if self.len > max {
            let extra = self.len - max;
            self.start = (self.start + extra) % self.data.len();
            self.len = max;
            self.dropped += extra as u64;
        }
    }

    /// Whether nothing in it is louder than `floor`.
    fn silent(&self, floor: f32) -> bool {
        let cap = self.data.len();
        (0..self.len).all(|i| self.data[(self.start + i) % cap].iter().all(|x| x.abs() <= floor))
    }

    fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }
}

static RING_STATE: Mutex<Option<Ring>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Ring>> {
    RING_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Writes `frames` (stereo, before gain) into `out`, an interleaved buffer of
/// `channels` channels, on channels 3 and 4; every other channel is zero.
fn interleave(frames: &[[f32; 2]], gain: f32, channels: usize, out: &mut [f32]) {
    out.fill(0.0);
    if channels < 4 {
        return;
    }
    for (frame, o) in frames.iter().zip(out.chunks_exact_mut(channels)) {
        o[2] = (frame[0] * gain).clamp(-1.0, 1.0);
        o[3] = (frame[1] * gain).clamp(-1.0, 1.0);
    }
}

/// The actuator gain's range in dB, for the variable and the F10 row alike.
const GAIN_DB_RANGE: std::ops::RangeInclusive<f32> = -24.0..=24.0;

/// The linear actuator gain for `db`, clamped to [`GAIN_DB_RANGE`]; `None`
/// for NaN or an infinity.
fn linear_gain(db: f32) -> Option<f32> {
    db.is_finite().then(|| 10f32.powf(db.clamp(*GAIN_DB_RANGE.start(), *GAIN_DB_RANGE.end()) / 20.0))
}

/// The start gain from `LARP_HAPTICS_GAIN_DB`'s text: [`DEFAULT_GAIN_DB`]
/// when it is unset or not a number, and clamped like the F10 row, so a
/// value such as `40` cannot turn every effect into a clipped full-strength
/// buzz.
fn gain_from_text(text: Option<&str>) -> f32 {
    let db = text.and_then(|v| v.trim().parse::<f32>().ok()).filter(|db| db.is_finite());
    if let Some(db) = db.filter(|db| !GAIN_DB_RANGE.contains(db)) {
        tracing::warn!(db, "LARP_HAPTICS_GAIN_DB is outside -24..+24 dB; clamped");
    }
    db.and_then(linear_gain).unwrap_or_else(|| 10f32.powf(DEFAULT_GAIN_DB / 20.0))
}

fn gain_from_env() -> f32 {
    gain_from_text(std::env::var("LARP_HAPTICS_GAIN_DB").ok().as_deref())
}

/// The `PadHaptics` group, once the title has made it.
///
/// # Safety
/// The title's image is mapped at `base`.
unsafe fn pad_haptics_group(base: usize) -> Option<usize> {
    // SAFETY: globals of the mapped image; the manager and its groups are the
    // title's, alive while its mixer runs.
    unsafe {
        let manager = std::ptr::read_volatile((base + MANAGER) as *const usize);
        if manager == 0 {
            return None;
        }
        let id = std::ptr::read_volatile((base + PAD_HAPTICS_ID) as *const u16);
        let count = std::ptr::read_volatile((manager + GROUP_COUNT) as *const u32);
        let groups = std::ptr::read_volatile((manager + GROUPS) as *const usize);
        (id != 0xffff && u32::from(id) < count && groups != 0)
            .then(|| groups + usize::from(id) * GROUP_SIZE)
    }
}

/// In front of the mixer's per-group output step: [`output_step`] while a
/// DualSense plays the haptics or the speaker's sounds, and otherwise the
/// title's own step after these two flags are read.
#[unsafe(naked)]
extern "system" fn mixer_gate() {
    core::arch::naked_asm!(
        "cmp byte ptr [rip + {active}], 0",
        "jne {hook}",
        "cmp dword ptr [rip + {armed}], 0",
        "jne {hook}",
        "jmp qword ptr [rip + {title}]",
        active = sym ACTIVE,
        armed = sym super::speaker::ARMED,
        hook = sym output_step,
        title = sym TRAMPOLINE,
    )
}

/// What the mixer's output step is sent to. The diagnostics build times every
/// frame, with a pad or without.
fn mixer_hook() -> usize {
    if cfg!(feature = "diagnostics") { output_step as *const () as usize } else { mixer_gate as *const () as usize }
}

/// How often the tests came to [`output_step`].
#[cfg(test)]
static STEPS: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn output_step(group: usize) -> usize {
    #[cfg(test)]
    STEPS.fetch_add(1, Ordering::Relaxed);
    #[cfg(all(windows, feature = "diagnostics"))]
    // SAFETY: the displaced prologue reads this live group's output object.
    unsafe {
        cadence::observe(group);
    }
    let feedback = super::Feedback::current();
    if feedback.enabled() && ACTIVE.load(Ordering::Relaxed) {
        let base = IMAGE.load(Ordering::Relaxed);
        // SAFETY: the title's group, on its mixer thread, after the frame's mix and effects.
        unsafe {
            if pad_haptics_group(base) == Some(group) {
                take(group, feedback);
            }
        }
    }
    if super::speaker::armed() {
        // SAFETY: the mapped image and a live group, on the title's mixer
        // thread, before any other group reads this one.
        unsafe {
            if super::speaker::is_pad(group) {
                super::speaker::take(group);
            } else if let Some(bus) = super::speaker::bus(IMAGE.load(Ordering::Relaxed), group) {
                super::speaker::take_bus(group, bus);
            }
        }
    }
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: our trampoline executes the displaced prologue and jumps back.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(original)(group) }
}

/// Copies the group's frame into the ring.
///
/// # Safety
/// `group` is the title's `PadHaptics` group, during its output step.
unsafe fn take(group: usize, feedback: super::Feedback) {
    // SAFETY: fields of the title's group; its buffers hold FRAME floats each.
    unsafe {
        let channels = std::ptr::read_volatile((group + GROUP_CHANNELS) as *const u32) as usize;
        let buffers = (group + GROUP_BUFFERS) as *const *const f32;
        if LOG.load(Ordering::Relaxed) && !DESCRIBED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                group = format_args!("{group:#x}"),
                channels,
                output = format_args!(
                    "{:#x}",
                    std::ptr::read_volatile((group + GROUP_OUTPUT) as *const usize)
                ),
                sends = std::ptr::read_volatile((group + GROUP_SENDS) as *const u32),
                "haptics: first PadHaptics frame"
            );
        }
        if channels == 0 {
            return;
        }
        let left = *buffers;
        let right = if channels >= 2 { *buffers.add(1) } else { left };
        if left.is_null() || right.is_null() {
            return;
        }
        let left = std::slice::from_raw_parts(left, FRAME);
        let right = std::slice::from_raw_parts(right, FRAME);
        if let Some(ring) = lock().as_mut()
            && feedback.allows()
        {
            ring.push(left, right);
        }
    }
}

/// Starts the WASAPI player thread once (at startup when a DualSense is
/// present or `LARP_DS_HAPTICS=1`, or later when one connects after launch).
/// The mixer's frames are taken only once it has an output open.
#[cfg(windows)]
fn start_player() {
    if STOPPING.load(Ordering::Acquire) || PLAYER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    *lock() = Some(Ring::new(RING));
    follow_pad(|| WANTED.store(true, Ordering::Release));
    if let Err(e) = std::thread::Builder::new()
        .name("larp-haptics".into())
        .spawn(player::run)
    {
        follow_pad(|| WANTED.store(false, Ordering::Release));
        PLAYER_STARTED.store(false, Ordering::Release);
        tracing::warn!(error = %e, "haptics: the player thread did not start");
        return;
    }
    tracing::info!(
        gain_db = format_args!(
            "{:.1}",
            20.0 * f32::from_bits(GAIN.load(Ordering::Relaxed)).log10()
        ),
        log = LOG.load(Ordering::Relaxed),
        "haptics: the PadHaptics submix goes to the DualSense's actuators (LARP_DS_HAPTICS, LARP_HAPTICS_GAIN_DB, LARP_HAPTICS_LOG)"
    );
}

#[cfg(windows)]
static WAKE_SEQ: Mutex<u64> = Mutex::new(0);
#[cfg(windows)]
static WAKE: Condvar = Condvar::new();

#[cfg(windows)]
fn wake_seq() -> u64 {
    *WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(windows)]
fn wake_player() {
    let mut seq = WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *seq = seq.wrapping_add(1);
    WAKE.notify_all();
}

#[cfg(windows)]
fn wait_for_retry(since_seq: u64, timeout: std::time::Duration) {
    let guard = WAKE_SEQ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = WAKE.wait_timeout_while(guard, timeout, |seq| {
        *seq == since_seq && !STOPPING.load(Ordering::Acquire)
    });
}

/// Called by [`super::playstation`] when a DualSense connects after
/// launch so USB PadHaptics starts automatically even if the pad was asleep or
/// unplugged at startup, and wakes an already-running player thread immediately
/// on USB replug instead of waiting out the 3-second retry sleep.
#[cfg(windows)]
pub(super) fn on_dualsense_connected() {
    if HOOKED.load(Ordering::Acquire)
        && !STOPPING.load(Ordering::Acquire)
        && !LIVE_DISABLED.load(Ordering::Acquire)
    {
        start_player();
        follow_pad(|| WANTED.store(true, Ordering::Release));
        wake_player();
    }
}

/// Updates the USB actuator gain live in dB (clamped to `-24..=24` dB).
#[allow(dead_code)] // live F10 setting in LarpCity; VODKA sets it at start
pub(super) fn set_gain_db(db: f32) {
    if let Some(linear) = linear_gain(db) {
        GAIN.store(linear.to_bits(), Ordering::Relaxed);
    }
}

/// Whether the PadHaptics mixer hook is installed (so live toggling is available).
#[cfg(windows)]
#[allow(dead_code)] // live F10 setting in LarpCity; VODKA sets it at start
pub(super) fn is_hooked() -> bool {
    HOOKED.load(Ordering::Acquire)
}

/// Applies a live USB PadHaptics mode (`"0"`, `"1"`, or `"auto"`) from the F10
/// menu. Returns `true` if applied immediately, or `false` if the mixer hook
/// was disabled at startup (requires restart).
#[cfg(windows)]
#[allow(dead_code)] // live F10 setting in LarpCity; VODKA sets it at start
pub(super) fn set_live_mode(mode: &str) -> bool {
    if !HOOKED.load(Ordering::Acquire) || STOPPING.load(Ordering::Acquire) {
        return false;
    }
    match parse_haptics_setting(Some(mode)) {
        HapticsSetting::Off => {
            LIVE_DISABLED.store(true, Ordering::Release);
            follow_pad(|| WANTED.store(false, Ordering::Release));
        }
        HapticsSetting::ForceOn => {
            LIVE_DISABLED.store(false, Ordering::Release);
            start_player();
            follow_pad(|| WANTED.store(true, Ordering::Release));
        }
        HapticsSetting::Auto => {
            LIVE_DISABLED.store(false, Ordering::Release);
            let there = super::playstation::dualsense_present();
            if there {
                start_player();
            }
            follow_pad(|| WANTED.store(there, Ordering::Release));
        }
    }
    true
}

/// Drop mixed audio without tearing down the controller or overriding the
/// user's choice of haptics backend.
pub(super) fn clear_pending() {
    if let Some(ring) = lock().as_mut() {
        ring.clear();
    }
}

/// Stops ring capture and signals the WASAPI player thread to stop on exit.
/// Safe and idempotent when called repeatedly or when haptics was never started.
#[cfg(windows)]
pub(super) fn stop() {
    STOPPING.store(true, Ordering::Release);
    follow_pad(|| WANTED.store(false, Ordering::Release));
    clear_pending();
    wake_player();
}

#[cfg(all(windows, test))]
pub(super) fn player_started_for_test() -> bool {
    PLAYER_STARTED.load(Ordering::Acquire)
}

#[cfg(all(windows, test))]
pub(super) fn reset_for_test() {
    STOPPING.store(false, Ordering::Release);
    follow_pad(|| {
        WANTED.store(false, Ordering::Release);
        PLAYING.store(false, Ordering::Release);
        LOST.store(true, Ordering::Release);
    });
    LIVE_DISABLED.store(false, Ordering::Release);
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookDisabledBy {
    Haptics,
    DualSense,
}

// Only Auto consults the HID setting: asked for, the hook is there in any case.
#[cfg(windows)]
fn hook_disabled_by(
    setting: HapticsSetting,
    mode: impl FnOnce() -> super::playstation::Mode,
) -> Option<HookDisabledBy> {
    match setting {
        HapticsSetting::Off => Some(HookDisabledBy::Haptics),
        HapticsSetting::Auto if mode() == super::playstation::Mode::Off => {
            Some(HookDisabledBy::DualSense)
        }
        HapticsSetting::Auto | HapticsSetting::ForceOn => None,
    }
}

/// Points the group's gain at the PS5's name.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
unsafe fn patch_gain(base: usize, size: usize) -> Result<(), String> {
    if GAIN_NAME + XBOX_GAIN.len() > size {
        return Err("the image is too small".into());
    }
    // SAFETY: the caller's; the bytes are compared first.
    unsafe { larp_loader::patch(base + GAIN_NAME, &XBOX_GAIN, &PS5_GAIN) }.map_err(|e| e.to_string())
}

/// Puts the hook in front of the mixer's output step and starts the player
/// when enabled (on by default when a DualSense is detected or
/// connects later; `LARP_DS_HAPTICS=0` disables it). `exact`: the whole image
/// is the build all of it was read in.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and nothing of it runs yet.
#[cfg(windows)]
pub(super) unsafe fn apply_asked(base: usize, size: usize, exact: bool) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect,
    };
    let setting = parse_haptics_setting(std::env::var("LARP_DS_HAPTICS").ok().as_deref());
    match hook_disabled_by(setting, super::playstation::mode) {
        Some(HookDisabledBy::Haptics) => {
            #[cfg(feature = "diagnostics")]
            cadence::on_hook(Err(
                "LARP_DS_HAPTICS=0 disables the mixer hook. Restore Auto for haptics and DualSense, then restart.",
            ));
            tracing::debug!("haptics: disabled by LARP_DS_HAPTICS=0");
            return;
        }
        Some(HookDisabledBy::DualSense) => {
            #[cfg(feature = "diagnostics")]
            cadence::on_hook(Err(
                "LARP_DUALSENSE=0 disables the mixer hook with automatic haptics. Restore Auto for DualSense and restart.",
            ));
            tracing::debug!("haptics: skipped because LARP_DUALSENSE=0");
            return;
        }
        // No pad is ever open then ([`LOST`]).
        None if super::playstation::mode() == super::playstation::Mode::Off => {
            tracing::warn!("haptics: LARP_DUALSENSE=0 opens no DualSense, so none are played; restore Auto for DualSense and restart");
        }
        None => {}
    }
    LOG.store(super::playstation::env_flag("LARP_HAPTICS_LOG"), Ordering::Relaxed);
    if OUTPUT_STEP + OUTPUT_PROLOGUE.len() > size {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("mixer output step outside the main image"));
        return;
    }
    let at = base + OUTPUT_STEP;
    // SAFETY: inside the mapped image (checked above); nothing runs yet.
    let found = unsafe { std::slice::from_raw_parts(at as *const u8, OUTPUT_PROLOGUE.len()) };
    if found != OUTPUT_PROLOGUE {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("unexpected mixer output step prologue"));
        tracing::warn!(
            "haptics: not hooked, the mixer's output step is not the expected code (another build?)"
        );
        return;
    }
    let jump = |to: usize| -> [u8; 14] {
        let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        j[6..].copy_from_slice(&(to as u64).to_le_bytes());
        j
    };
    // SAFETY: a fresh page of our own for the trampoline.
    let trampoline = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            64,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    }
    .cast::<u8>();
    if trampoline.is_null() {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("mixer trampoline allocation failed"));
        return;
    }
    // SAFETY: our page: the displaced prologue, then a jump back after it.
    unsafe {
        std::ptr::copy_nonoverlapping(OUTPUT_PROLOGUE.as_ptr(), trampoline, OUTPUT_PROLOGUE.len());
        let back = jump(at + OUTPUT_PROLOGUE.len());
        std::ptr::copy_nonoverlapping(
            back.as_ptr(),
            trampoline.add(OUTPUT_PROLOGUE.len()),
            back.len(),
        );
    }
    GAIN.store(gain_from_env().to_bits(), Ordering::Relaxed);
    TRAMPOLINE.store(trampoline as usize, Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    let mut patch = [0x90u8; OUTPUT_PROLOGUE.len()];
    patch[..14].copy_from_slice(&jump(mixer_hook()));
    let mut old = 0;
    // SAFETY: the title's function head (checked above), made writable for the write and put back.
    unsafe {
        if VirtualProtect(
            at as *const _,
            patch.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            #[cfg(feature = "diagnostics")]
            cadence::on_hook(Err("mixer output step not writable"));
            tracing::warn!("haptics: not hooked, the mixer's code would not become writable");
            return;
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), at as *mut u8, patch.len());
        VirtualProtect(at as *const _, patch.len(), old, &mut old);
    }
    HOOKED.store(true, Ordering::Release);
    if exact {
        // SAFETY: as this function's contract.
        unsafe { install_parts(base, size) };
    } else {
        tracing::warn!("haptics: the gain, the engine settings and the controller's speaker are not placed, the title is another build");
    }
    #[cfg(feature = "diagnostics")]
    cadence::on_hook(Ok(()));
    if setting == HapticsSetting::ForceOn || super::playstation::dualsense_present() {
        start_player();
    } else {
        tracing::info!(
            "haptics: mixer hook ready in standby (will start automatically when a DualSense connects; LARP_DS_HAPTICS=0 disables)"
        );
    }
}

/// What goes with the hook only in the build it was read in, whole: several of
/// its sites hold no more than an address or a constant to compare.
///
/// # Safety
/// As [`apply_asked`]'s.
#[cfg(windows)]
unsafe fn install_parts(base: usize, size: usize) {
    // SAFETY: as this function's contract.
    let parts = unsafe { [("gain", patch_gain(base, size)), ("engine settings", super::engine_haptics::install(base, size))] };
    for (what, result) in parts {
        match result {
            Ok(()) => tracing::info!("haptics: {what}: as on the PS5"),
            Err(why) => tracing::warn!("haptics: {what}: not placed: {why}"),
        }
    }
    // SAFETY: as this function's contract.
    match unsafe { super::speaker::install(base, size) } {
        Ok(()) => tracing::info!(
            "controller speaker: ready (phone, calls and police radio play on a DualSense; LARP_DS_SPEAKER=both adds the main output, 0 disables)"
        ),
        Err(why) => tracing::warn!("controller speaker: not installed: {why}"),
    }
}

#[cfg(all(windows, test))]
pub(super) use player::{playable, select_endpoint};

/// Plays the ring on the controller's audio endpoint.
#[cfg(windows)]
mod player {
    use super::super::endpoint::{Container, container, dualsense};
    use super::super::{playstation, speaker};
    use super::{
        Band, GAIN, LOG, LOW, RATE, STOPPING, Stream, TARGET, TOP_UP, excess, interleave, lock, set_playing, usb,
    };
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IAudioRenderClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        STGM_READ,
    };
    use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
    use windows::core::GUID;

    /// `PKEY_Device_FriendlyName`.
    const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    /// `PKEY_AudioEndpoint_Disable_SysFx`: 0 when Windows' audio
    /// enhancements are on for the device.
    const DISABLE_SYSFX: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
        pid: 5,
    };
    /// Buffer asked of WASAPI (100 ns units).
    const BUFFER_HNS: i64 = 400_000;
    /// The first wait before Bluetooth is tried again, and the longest.
    pub(super) const AGAIN: Duration = Duration::from_millis(250);
    const AGAIN_MOST: Duration = Duration::from_secs(8);

    /// The wait after `wait`, for a try that went on for `played`.
    pub(super) fn next_wait(wait: Duration, played: Duration) -> Duration {
        if played >= Duration::from_secs(5) { AGAIN } else { (wait * 2).min(AGAIN_MOST) }
    }

    /// The haptics' last frames when Bluetooth takes over (10 ms).
    const FADE: u32 = 480;
    /// `WAVE_FORMAT_IEEE_FLOAT` and `WAVE_FORMAT_EXTENSIBLE`.
    const FLOAT_TAG: u16 = 3;
    const EXTENSIBLE_TAG: u16 = 0xfffe;
    /// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
    const FLOAT_SUBTYPE: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    pub fn run() {
        // SAFETY: COM on this thread of ours.
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
            tracing::warn!(error = %e, "haptics: no COM; not played");
            return;
        }
        let mut announced = false;
        // Looks without a pause for a pad's endpoint: Windows adds it up to a
        // few seconds after the pad itself.
        let mut soon = 0u32;
        let mut stops = 0u32;
        // A pad (this connection of it) whose link did not carry the stream.
        let mut given_up = None;
        // The pad last played on over Bluetooth, and the wait before the next
        // try: longer each time one ends at once.
        let mut tried = None;
        let mut again = AGAIN;
        while !STOPPING.load(Ordering::Acquire) {
            let before_probe = super::wake_seq();
            if let Some(id) = playstation::media_pad() {
                if given_up != Some(id) {
                    announced = false;
                    soon = 20;
                    if tried != Some(id) {
                        tried = Some(id);
                        again = AGAIN;
                    }
                    let began = Instant::now();
                    let played = super::bluetooth::play(id);
                    let pause = again;
                    again = next_wait(again, began.elapsed());
                    speaker::route(None);
                    set_playing(false);
                    if let Err(why) = played {
                        given_up = Some(id);
                        tracing::warn!(why, "haptics: this Bluetooth link does not carry them; plain rumble, and the speaker's sounds on the main output, until the pad reconnects");
                    }
                    super::clear_pending();
                    super::wait_for_retry(before_probe, pause);
                    continue;
                }
                super::clear_pending();
                super::wait_for_retry(before_probe, Duration::from_secs(1));
                continue;
            }
            // SAFETY: COM calls with parameters built here.
            match unsafe { find() } {
                Ok(Some(((device, container), name))) => {
                    announced = false;
                    let began = Instant::now();
                    // SAFETY: as above.
                    let played = unsafe { play(&device, &name, container) };
                    // One that played is there again soon, as a rule.
                    if began.elapsed() >= Duration::from_secs(5) {
                        soon = 10;
                    }
                    speaker::route(None);
                    set_playing(false);
                    if let Err(e) = played {
                        stops += 1;
                        // Said again and again by one that does not come back.
                        if !STOPPING.load(Ordering::Acquire) && (stops <= 20 || stops % 100 == 0) {
                            tracing::warn!(error = %e, times = stops, "haptics: playback stopped; looking for the controller again");
                        }
                    }
                }
                Ok(None) if !announced => {
                    tracing::warn!(
                        "haptics: no DualSense to play on yet (USB or Bluetooth); looking again every few seconds"
                    );
                    announced = true;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "haptics: could not list audio endpoints"),
            }
            if let Some(ring) = lock().as_mut() {
                ring.clear();
            }
            if STOPPING.load(Ordering::Acquire) {
                break;
            }
            // Bluetooth took over: play there now.
            if playstation::media_pad().is_some() {
                continue;
            }
            let pause = if soon > 0 { Duration::from_millis(300) } else { Duration::from_secs(3) };
            soon = soon.saturating_sub(1);
            super::wait_for_retry(before_probe, pause);
        }
    }

    /// The pad an open USB output plays the speaker's sounds for: the one
    /// connection there was while it was open.
    #[derive(Default)]
    pub(super) struct Bound(Option<u64>);

    impl Bound {
        /// The connection to play for, `owner` being the one with the speaker
        /// now. `Err`: that is another than before, so this output may be the
        /// old one's and is to be looked for again.
        pub(super) fn turn(&mut self, owner: Option<u64>) -> Result<Option<u64>, ()> {
            if let Some(now) = owner
                && *self.0.get_or_insert(now) != now
            {
                return Err(());
            }
            Ok(owner)
        }
    }

    /// Picks the first of the controllers' endpoints whose probed channel count
    /// is 4, skipping any whose probe fails (e.g. a stale or asleep Bluetooth
    /// "Wireless Controller" endpoint).
    pub(in super::super) fn select_endpoint<D, E, I, F>(candidates: I, mut probe_channels: F) -> Option<(D, String)>
    where
        I: IntoIterator<Item = (D, String)>,
        F: FnMut(&D, &str) -> Result<u16, E>,
        E: std::fmt::Display,
    {
        for (device, name) in candidates {
            match probe_channels(&device, &name) {
                Ok(4) => return Some((device, name)),
                Ok(channels) => {
                    tracing::debug!(name, channels, "haptics: skipping non-4-channel controller endpoint");
                }
                Err(error) => {
                    tracing::debug!(name, %error, "haptics: skipping unavailable controller endpoint");
                }
            }
        }
        None
    }

    /// An output and the physical device it is a part of.
    type Output = (IMMDevice, Container);

    /// `container`, if a DualSense's output that is a part of it may be played
    /// on: only that of a pad open on a cable now ([`playstation::on_cable`]).
    /// One that Windows names no device for may be left by a pad that is gone,
    /// so it never is, whatever else there is.
    pub(in super::super) fn playable(container: Option<Container>) -> Option<Container> {
        container.filter(|&container| playstation::on_cable(container))
    }

    /// The endpoint, with 4 channels, of a DualSense ([`dualsense`]) that is
    /// open on a cable now.
    unsafe fn find() -> windows::core::Result<Option<(Output, String)>> {
        // SAFETY: COM calls with parameters built here; the property and the
        // mix format are read, then freed.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = list.GetCount()?;
            let mut candidates = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(device) = list.Item(i) else {
                    continue;
                };
                let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                    continue;
                };
                let Ok(mut value) = store.GetValue(&FRIENDLY_NAME) else {
                    continue;
                };
                let inner = &value.Anonymous.Anonymous;
                let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                    inner.Anonymous.pwszVal.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let _ = PropVariantClear(&mut value);
                if !dualsense(&device, &name) {
                    continue;
                }
                let container = container(&device);
                if let Some(container) = playable(container) {
                    candidates.push(((device, container), name));
                } else {
                    tracing::debug!(name, ?container, "haptics: skipping an output that is not known to be that of a controller open on a cable");
                }
            }
            Ok(select_endpoint(candidates, |(device, _), _| {
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let format = client.GetMixFormat()?;
                if format.is_null() {
                    return Ok(0);
                }
                let channels = (*format).nChannels;
                CoTaskMemFree(Some(format as *const _));
                Ok::<u16, windows::core::Error>(channels)
            }))
        }
    }

    /// Warns of audio enhancements, which may reshape the haptics.
    unsafe fn check_endpoint(device: &IMMDevice, name: &str) {
        // SAFETY: COM calls on the endpoint; the property is freed after.
        unsafe {
            let enhanced = device.OpenPropertyStore(STGM_READ).ok().and_then(|store| {
                let mut value = store.GetValue(&DISABLE_SYSFX).ok()?;
                let inner = &value.Anonymous.Anonymous;
                let on = (inner.vt == VT_UI4).then(|| inner.Anonymous.ulVal == 0);
                let _ = PropVariantClear(&mut value);
                on
            });
            if enhanced == Some(true) {
                tracing::warn!("haptics: Windows audio enhancements are on for \"{name}\" and may reshape the haptics: turn them off (Sound settings)");
            }
        }
    }

    /// Copies `out` to the endpoint's buffer `data`, which holds as many
    /// samples: 32-bit float ones, or 16-bit.
    unsafe fn put(out: &[f32], data: *mut u8, float: bool) {
        // SAFETY: the caller's.
        unsafe {
            if float {
                std::ptr::copy_nonoverlapping(out.as_ptr(), data.cast::<f32>(), out.len());
            } else {
                let data = std::slice::from_raw_parts_mut(data.cast::<i16>(), out.len());
                for (d, &s) in data.iter_mut().zip(out.iter()) {
                    *d = (s * 32767.0).round() as i16;
                }
            }
        }
    }

    unsafe fn play(device: &IMMDevice, name: &str, container: Container) -> windows::core::Result<()> {
        // SAFETY: COM calls with parameters built here; the render buffer is
        // written only between `GetBuffer` and `ReleaseBuffer`.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            if format.is_null() {
                tracing::warn!(name, "haptics: controller returned null mix format; retrying");
                return Ok(());
            }
            let f = *format;
            let float = f.wFormatTag == FLOAT_TAG
                || (f.wFormatTag == EXTENSIBLE_TAG && f.cbSize >= 22 && {
                    // WAVEFORMATEXTENSIBLE: SubFormat after the 18-byte header and 6 more bytes.
                    let sub = (format as *const u8)
                        .add(24)
                        .cast::<GUID>()
                        .read_unaligned();
                    sub == FLOAT_SUBTYPE
                });
            let channels = usize::from(f.nChannels);
            let rate = f.nSamplesPerSec;
            let bits = f.wBitsPerSample;
            let result =
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, format, None);
            CoTaskMemFree(Some(format as *const _));
            result?;
            if !(float && bits == 32 || !float && bits == 16) {
                tracing::warn!(
                    bits,
                    float,
                    "haptics: the controller's mix format is not 32-bit float or 16-bit; not played"
                );
                return Ok(());
            }
            if rate != RATE {
                tracing::warn!(
                    rate,
                    "haptics: the controller's rate is not 48 kHz; haptics will play off pitch"
                );
            }
            check_endpoint(device, name);
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            set_playing(true);
            let (mut haptics, mut voice) = (Stream::default(), Stream::default());
            let mut band = Band::new();
            let (mut rise, mut settle, mut strength) = (usb::Rise::default(), usb::Rise::default(), usb::Strength::new(usb::strength()));
            let mut flow = usb::Flow::new(Instant::now());
            let mut bound = Bound::default();
            tracing::info!(
                name,
                channels,
                rate,
                bits,
                buffer = size,
                "haptics: playing on the controller's channels 3 and 4, its speaker on channel 2"
            );
            let target = TARGET.min(size);
            let mut frames = vec![[0f32; 2]; size as usize];
            let mut spoken = vec![0f32; size as usize];
            let mut mixed = vec![0f32; size as usize * channels];
            let mut logged = Instant::now();
            let (mut played, mut voiced) = (0u64, 0u64);
            // The first minutes are told in the log, like Bluetooth's, and
            // after them only what went wrong.
            static QUIET_LINES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let (mut window, mut felt, mut said_all, mut peak) = (Instant::now(), 0u64, 0u64, 0f32);
            let mut lost = lock().as_ref().map_or(0, |ring| ring.dropped);
            while !STOPPING.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
                if STOPPING.load(Ordering::Acquire) {
                    break;
                }
                if playstation::media_pad().is_some() {
                    // Bluetooth takes over: what the endpoint holds plays out,
                    // and the haptics fade after it instead of being cut off.
                    let padding = client.GetCurrentPadding()?;
                    let n = FADE.min(size.saturating_sub(padding)) as usize;
                    if (haptics.playing || band.rumbling()) && n > 0 {
                        frames[..n].fill([0.0; 2]);
                        if let Some(ring) = lock().as_mut() {
                            ring.pop_into(&mut frames[..n]);
                        }
                        let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
                        let asked = usb::strength();
                        for frame in &mut frames[..n] {
                            *frame = settle.push(strength.push(band.push(rise.push(*frame).map(|x| x * gain)), asked));
                        }
                        usb::fade_out(&mut frames[..n]);
                        let data = render.GetBuffer(n as u32)?;
                        let out = &mut mixed[..n * channels];
                        interleave(&frames[..n], 1.0, channels, out);
                        put(out, data, float);
                        render.ReleaseBuffer(n as u32, 0)?;
                        let began = Instant::now();
                        while client.GetCurrentPadding()? > 0 && began.elapsed() < Duration::from_millis(60) {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                    break;
                }
                // The pad went before its output did, whoever else is there.
                if !playstation::on_cable(container) {
                    break;
                }
                // Each turn: the pad's reader, or the title's group, may come
                // after its output.
                let Ok(pad) = bound.turn(speaker::usb_owner(container)) else {
                    break;
                };
                speaker::route(pad);
                if LOG.load(Ordering::Relaxed) && logged.elapsed() >= Duration::from_secs(5) {
                    let secs = logged.elapsed().as_secs_f32();
                    if let Some(ring) = lock().as_mut() {
                        tracing::info!(
                            mixer_frames_per_s = ring.frames as f32 / secs,
                            dropped = ring.dropped,
                            peak_db = 20.0 * ring.peak.max(1e-9).log10(),
                            played_per_s = played as f32 / secs,
                            spoken_per_s = voiced as f32 / secs,
                            "haptics: levels"
                        );
                        (ring.frames, ring.dropped, ring.peak) = (0, 0, 0.0);
                        lost = 0;
                    }
                    logged = Instant::now();
                    (played, voiced) = (0, 0);
                }
                let padding = client.GetCurrentPadding()?;
                if flow.stopped(padding, Instant::now()) {
                    let _ = client.Stop();
                    return Err(windows::core::Error::new(AUDCLNT_E_DEVICE_INVALIDATED, "Windows took the controller's sound and did not play it"));
                }
                let room = target.saturating_sub(padding) as usize;
                let haptic_frames = {
                    let mut guard = lock();
                    let Some(ring) = guard.as_mut() else {
                        return Ok(());
                    };
                    if haptics.ready(ring.len) {
                        ring.trim(ring.len - excess(ring.len, padding));
                        ring.len
                    } else {
                        0
                    }
                };
                let speaker_frames = if voice.ready(speaker::queued()) {
                    speaker::drop_oldest(excess(speaker::queued(), padding));
                    speaker::queued()
                } else {
                    0
                };
                let n = match speaker::together(haptic_frames, speaker_frames).min(room) {
                    // Nothing came: silence through the filter, keeping the
                    // endpoint from running dry and playing out the tail. The
                    // motors play into it.
                    0 if (haptics.playing || voice.playing || band.rumbling()) && padding < LOW => {
                        ((LOW + TOP_UP - padding) as usize).min(room)
                    }
                    n => n,
                };
                if n == 0 {
                    continue;
                }
                let real = match lock().as_mut() {
                    Some(ring) if haptics.playing => ring.pop_into(&mut frames[..n]),
                    _ => 0,
                };
                frames[real..n].fill([0.0; 2]);
                let said = if voice.playing { speaker::drain_into(&mut spoken[..n]) } else { 0 };
                if haptics.playing || band.rumbling() {
                    let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
                    for frame in &mut frames[..n] {
                        *frame = band.push(rise.push(*frame).map(|x| x * gain));
                    }
                }
                // The F10 menu's, at once; the speaker's sounds stay.
                let asked = usb::strength();
                for frame in &mut frames[..n] {
                    *frame = settle.push(strength.push(*frame, asked));
                }
                let data = render.GetBuffer(n as u32)?;
                let out = &mut mixed[..n * channels];
                interleave(&frames[..n], 1.0, channels, out);
                speaker::interleave(&spoken[..said], channels, out);
                put(out, data, float);
                render.ReleaseBuffer(n as u32, 0)?;
                flow.gave(n);
                played += real as u64;
                voiced += said as u64;
                felt += real as u64;
                said_all += said as u64;
                peak = frames[..n].iter().flatten().fold(peak, |m, x| m.max(x.abs()));
                if window.elapsed() >= Duration::from_secs(10) {
                    speaker::tell_first_sounds();
                    let (speaker_over, speaker_gaps) = speaker::trouble();
                    let dropped = lock().as_ref().map_or(0, |ring| ring.dropped);
                    let haptics_lost = dropped.saturating_sub(std::mem::replace(&mut lost, dropped));
                    // A little is dropped where the mixer's clock is the faster.
                    let trouble = speaker_gaps > 0 || haptics_lost > u64::from(RATE / 10);
                    if trouble || QUIET_LINES.fetch_add(1, Ordering::Relaxed) < 30 {
                        tracing::info!(haptics_ms = felt / 48, speaker_ms = said_all / 48, haptics_peak = peak, haptics_lost_ms = haptics_lost / 48, speaker_over, speaker_gaps, "haptics: USB, the last 10 s");
                    }
                    (window, felt, said_all, peak) = (Instant::now(), 0, 0, 0.0);
                }
                if haptics.playing && !haptics.played(n, real) && !band.rumbling() {
                    band.reset();
                }
                if voice.playing {
                    voice.played(n, said);
                }
            }
            let _ = client.Stop();
            Ok(())
        }
    }
}

/// Hooks the mixer when `LARP_DS_HAPTICS` is on (default on when a PlayStation
/// controller is detected; `0` disables), once, in the main image.
#[cfg(windows)]
pub(super) fn install(exact: bool) {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(base) = crate::runtime::main_image() else {
        #[cfg(feature = "diagnostics")]
        cadence::on_hook(Err("main image unavailable"));
        return;
    };
    // SAFETY: called while the HLE modules are set up, before the title runs.
    unsafe { apply_asked(base, crate::runtime::image_size(base), exact) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mixer comes to the title's own step unless a DualSense plays, and
    /// what of a pad that is gone still runs does not change that.
    #[test]
    fn the_mixer_is_the_titles_own_without_a_dualsense() {
        use super::super::speaker;
        extern "system" fn titles(group: usize) -> usize {
            group + 1
        }
        let _routing = speaker::ROUTING.lock().unwrap_or_else(|e| e.into_inner());
        TRAMPOLINE.store(titles as *const () as usize, Ordering::Release);
        // A stand-in for the one global that the hook reads: no mix manager.
        let manager = 0usize;
        IMAGE.store((&raw const manager as usize).wrapping_sub(MANAGER), Ordering::Release);
        // SAFETY: the gate has the output step's signature.
        let gate: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(mixer_gate as *const ()) };
        // Whether the frame came to the hook; the title has it either way.
        let hooked = || {
            let before = STEPS.load(Ordering::Relaxed);
            assert_eq!(gate(0x1000), 0x1001);
            STEPS.load(Ordering::Relaxed) != before
        };
        let want = |on| follow_pad(|| WANTED.store(on, Ordering::Release));
        *lock() = Some(Ring::new(8));
        // Nothing yet; then turned on without a pad (`LARP_DS_HAPTICS=1`).
        assert!(!hooked());
        want(true);
        assert!(!hooked() && !playing());
        // An output without one: left from before the start.
        set_playing(true);
        assert!(!hooked() && !playing());
        set_playing(false);
        // A pad, and its output open.
        dualsense_open(true);
        assert!(!hooked());
        set_playing(true);
        assert!(hooked());
        // It goes, and Windows keeps its output for a while.
        lock().as_mut().unwrap().push(&[1.0], &[1.0]);
        dualsense_open(false);
        assert!(!hooked() && !playing());
        assert_eq!(lock().as_ref().unwrap().len, 0);
        // It is there again, on the same output or another.
        dualsense_open(true);
        assert!(hooked());
        // It goes for good, and its output ends and can be opened again all
        // the same, any number of times: only a pad arms the hook.
        dualsense_open(false);
        for _ in 0..3 {
            set_playing(false);
            assert!(!hooked() && !playing());
            set_playing(true);
            assert!(!hooked() && !playing(), "an output without its pad");
        }
        dualsense_open(true);
        assert!(hooked());
        want(false);
        assert!(!hooked());
        set_playing(false);
        dualsense_open(false);
        // The speaker alone, with the haptics off.
        speaker::test(true);
        speaker::own(Some(60), None);
        assert!(!hooked());
        speaker::route(Some(60));
        assert!(hooked());
        speaker::own(None, None);
        assert!(!hooked());
        speaker::test(false);
        *lock() = None;
        IMAGE.store(0, Ordering::Release);
        TRAMPOLINE.store(0, Ordering::Release);
        assert_eq!(mixer_hook() == mixer_gate as *const () as usize, !cfg!(feature = "diagnostics"));
    }

    #[cfg(windows)]
    #[test]
    fn an_output_is_played_on_for_the_pad_it_was_opened_with() {
        use player::Bound;
        let mut bound = Bound::default();
        // Its reader comes late, goes, and comes back as another.
        assert_eq!([None, Some(1), Some(1), None, Some(1)].map(|owner| bound.turn(owner)), [Ok(None), Ok(Some(1)), Ok(Some(1)), Ok(None), Ok(Some(1))]);
        assert_eq!(bound.turn(Some(2)), Err(()));
    }

    #[test]
    fn title_slider_mutes_all_feedback_and_discards_pending_data() {
        use super::super::{Feedback, playstation};

        // Isolate title settings, the audio ring and the live trigger gate
        // from the other tests. This fixture opens no hardware devices.
        const CHILD: &str = "LARP_TEST_CONTROLLER_FEEDBACK";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .env("LARP_DS_TRIGGERS", "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let apply = |strength: u32| {
            let mut block = [0u8; larp_game::settings::BLOCK_SIZE];
            block[0x230..0x234].copy_from_slice(&strength.to_le_bytes());
            // SAFETY: complete private settings block, no title initialized.
            unsafe { crate::settings::applying(block.as_mut_ptr()) };
        };
        apply(10);
        let original = Feedback::current();
        let motors = original.motors(10, 20);
        assert_eq!(motors.speeds(), (10, 20));
        let mut ring = Ring::new(8);
        ring.push(&[1.0], &[1.0]);
        *lock() = Some(ring);
        playstation::set_live_trigger_intensity("strong");
        playstation::set_levels(original, 1.0, 1.0);
        let active = playstation::triggers();
        assert_ne!(active, playstation::Triggers::default());

        apply(0);
        assert_eq!(motors.speeds(), (0, 0));
        assert_eq!(lock().as_ref().unwrap().len, 0);
        assert_eq!(playstation::triggers(), playstation::Triggers::default());
        playstation::set_levels(Feedback::current(), 1.0, 1.0);
        apply(1);
        // A late event from before the mute must also stay silent.
        playstation::set_levels(original, 1.0, 1.0);
        assert_eq!(playstation::triggers(), playstation::Triggers::default());
        assert_eq!(motors.speeds(), (0, 0));
        let resumed = Feedback::current();
        assert_eq!(resumed.motors(10, 20).speeds(), (10, 20));
        playstation::set_levels(resumed, 1.0, 1.0);
        assert_eq!(playstation::triggers(), active);
    }

    #[test]
    fn ring_keeps_order_and_drops_oldest() {
        let mut r = Ring::new(4);
        r.push(&[1.0, 2.0, 3.0], &[-1.0, -2.0, -3.0]);
        r.push(&[4.0, 5.0], &[-4.0, -5.0]);
        assert_eq!(r.dropped, 1);
        assert_eq!(r.frames, 2);
        assert_eq!(r.peak, 5.0);
        let mut out = [[0.0; 2]; 8];
        assert_eq!(r.pop_into(&mut out), 4);
        assert_eq!(
            out[..4],
            [[2.0, -2.0], [3.0, -3.0], [4.0, -4.0], [5.0, -5.0]]
        );
        assert_eq!(r.pop_into(&mut out), 0);
        r.push(&[1.0, 2.0, 3.0], &[0.0; 3]);
        r.trim(1);
        assert_eq!(r.pop_into(&mut out), 1);
        assert_eq!(out[0], [3.0, 0.0]);
    }

    #[test]
    fn interleaves_on_channels_3_and_4() {
        let mut out = [9.0f32; 8];
        interleave(&[[0.1, -0.2], [0.5, 0.9]], 2.0, 4, &mut out);
        assert_eq!(out, [0.0, 0.0, 0.2, -0.4, 0.0, 0.0, 1.0, 1.0]);
        // Fewer than 4 channels: nothing is played.
        let mut out = [9.0f32; 4];
        interleave(&[[0.1, 0.2], [0.3, 0.4]], 1.0, 2, &mut out);
        assert_eq!(out, [0.0; 4]);
    }

    #[cfg(windows)]
    #[test]
    fn a_bluetooth_stream_that_ends_at_once_is_tried_less_and_less() {
        let mut wait = player::AGAIN;
        let waits: Vec<u128> = (0..7)
            .map(|_| {
                wait = player::next_wait(wait, Duration::from_millis(10));
                wait.as_millis()
            })
            .collect();
        assert_eq!(waits, [500, 1000, 2000, 4000, 8000, 8000, 8000]);
        assert_eq!(player::next_wait(wait, Duration::from_secs(60)), player::AGAIN);
    }

    #[cfg(windows)]
    #[test]
    fn endpoint_selection_skips_failing_and_stereo_endpoints_to_reach_usb_4ch() {
        let candidates = vec![
            (1u32, "Speakers (Wireless Controller)".to_owned()),
            (2u32, "Headset (Wireless Controller)".to_owned()),
            (3u32, "Speakers (DualSense Wireless Controller)".to_owned()),
        ];
        let picked = player::select_endpoint(candidates, |&id, _| match id {
            1 => Err("AUDCLNT_E_DEVICE_INVALIDATED"),
            2 => Ok(2),
            3 => Ok(4),
            other => panic!("endpoint {other} should not be probed"),
        });
        assert_eq!(
            picked,
            Some((3u32, "Speakers (DualSense Wireless Controller)".to_owned()))
        );

        // When every matching candidate fails or is non-4-channel, returns None cleanly.
        let none = player::select_endpoint(
            vec![
                (10u32, "Speakers (Wireless Controller)".to_owned()),
                (11u32, "Headset (DualSense Wireless Controller)".to_owned()),
            ],
            |&id, _| if id == 10 { Err("unavailable") } else { Ok(2) },
        );
        assert_eq!(none, None);
    }

    #[cfg(windows)]
    #[test]
    fn wake_player_interrupts_reconnect_wait_promptly() {
        let seq = wake_seq();
        let waker = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            wake_player();
        });
        let started = Instant::now();
        wait_for_retry(seq, Duration::from_secs(3));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "retry wait should wake promptly on USB reconnect or shutdown"
        );
        waker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn mixer_hook_respects_haptics_and_dualsense_modes() {
        use super::super::playstation::Mode;

        for mode in [Mode::Off, Mode::Auto, Mode::Both, Mode::Native] {
            let blocker = |raw| hook_disabled_by(parse_haptics_setting(raw), || mode);
            assert_eq!(blocker(Some("0")), Some(HookDisabledBy::Haptics));
            assert_eq!(blocker(Some("1")), None);
            for raw in [None, Some("auto")] {
                assert_eq!(
                    blocker(raw),
                    (mode == Mode::Off).then_some(HookDisabledBy::DualSense)
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn explicit_haptics_skips_dualsense_mode_lookup() {
        let mode = || -> super::super::playstation::Mode {
            panic!("only Auto should consult LARP_DUALSENSE")
        };
        assert_eq!(
            hook_disabled_by(HapticsSetting::Off, mode),
            Some(HookDisabledBy::Haptics)
        );
        assert_eq!(hook_disabled_by(HapticsSetting::ForceOn, mode), None);
    }

    #[test]
    fn haptics_env_parser_trims_whitespace() {
        assert_eq!(parse_haptics_setting(None), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("")), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("   ")), HapticsSetting::Auto);
        assert_eq!(parse_haptics_setting(Some("0")), HapticsSetting::Off);
        // Windows cmd `set LARP_DS_HAPTICS=0 && ...` leaves a trailing space.
        assert_eq!(parse_haptics_setting(Some("0 ")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some(" off ")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some("FALSE")), HapticsSetting::Off);
        assert_eq!(parse_haptics_setting(Some("1")), HapticsSetting::ForceOn);
        assert_eq!(parse_haptics_setting(Some("1 ")), HapticsSetting::ForceOn);
        assert_eq!(parse_haptics_setting(Some(" true ")), HapticsSetting::ForceOn);
    }

    #[test]
    fn live_gain_updates_linear_scale_and_clamps() {
        set_gain_db(0.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - 1.0).abs() < 1e-5);
        set_gain_db(6.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - 1.995_262).abs() < 1e-4);
        set_gain_db(100.0);
        let max_scale = 10f32.powf(24.0 / 20.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - max_scale).abs() < 1e-4);
        set_gain_db(-100.0);
        let min_scale = 10f32.powf(-24.0 / 20.0);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - min_scale).abs() < 1e-5);
        set_gain_db(f32::NAN);
        set_gain_db(f32::INFINITY);
        assert!((f32::from_bits(GAIN.load(Ordering::Relaxed)) - min_scale).abs() < 1e-5);
    }

    #[test]
    fn the_start_gain_is_clamped_like_the_live_one() {
        let db = |db: f32| 10f32.powf(db / 20.0);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(close(gain_from_text(Some("40")), db(24.0)));
        assert!(close(gain_from_text(Some("-100")), db(-24.0)));
        assert!(close(gain_from_text(Some(" 8 ")), db(8.0)));
        assert!(close(gain_from_text(Some("0")), 1.0));
        for junk in [None, Some(""), Some("x"), Some("NaN"), Some("inf")] {
            assert!(close(gain_from_text(junk), db(DEFAULT_GAIN_DB)), "{junk:?}");
        }
    }

    /// The gain at `hz` of what [`Band`] gives the pad, read the way the
    /// pad reads it (every 16th sample), against the input's.
    fn gain_db(hz: f64) -> f64 {
        let mut band = Band::new();
        let n = 48_000;
        let tone = |i: usize| 0.5 * (2.0 * std::f64::consts::PI * hz * i as f64 / 48_000.0).sin();
        let picked: Vec<f64> = (0..n).map(|i| f64::from(band.push([tone(i) as f32; 2])[0])).step_by(STEP).collect();
        // After the filter's start, the 3 kHz samples' power against the
        // tone's (0.125 for 0.5 amplitude).
        let tail = &picked[picked.len() / 2..];
        let power = tail.iter().map(|x| x * x).sum::<f64>() / tail.len() as f64;
        10.0 * (power / 0.125).log10()
    }

    #[test]
    fn passes_the_band_and_folds_nothing_back() {
        for hz in [30.0, 100.0, 250.0, 500.0, 1000.0] {
            let db = gain_db(hz);
            assert!(db.abs() < 0.3, "{hz} Hz: {db:.2} dB");
        }
        // Above 1.5 kHz the pad would read a tone folded below it.
        for hz in [1600.0, 2000.0, 2700.0, 3100.0, 4500.0, 9000.0] {
            let db = gain_db(hz);
            assert!(db < -38.0, "{hz} Hz folds back at {db:.1} dB");
        }
    }

    #[test]
    fn streams_start_and_end_together() {
        let mut s = Stream::default();
        assert!(!s.ready(0));
        // A whole start's worth queued: it starts at once, and keeps going
        // while frames come.
        assert!(s.ready(768));
        assert!(s.played(256, 256));
        assert!(s.played(2000, 0));
        // 2400 frames with nothing from it: the sound is over.
        assert!(!s.played(400, 0));
        assert!(!s.playing);
        // The mixer ahead of the pad: back to a start's worth in all.
        assert_eq!(excess(100, 1000), 0);
        assert_eq!(excess(2500, 500), 2500 + 500 - 768);
        assert_eq!(excess(2000, 1000), 2000);
    }

    #[test]
    fn clamped_and_unity_at_rest() {
        // Clamped input never leaves -1..1.
        let mut band = Band::new();
        assert!((0..2000).map(|_| band.push([50.0, -50.0])).all(|s| s[0] <= 1.0 && s[1] >= -1.0));
        // A constant passes as it is, at full resolution (no 8-bit steps).
        let mut band = Band::new();
        let last = (0..9600).map(|_| band.push([0.003, -0.25])).last().unwrap();
        assert!((last[0] - 0.003).abs() < 1e-4 && (last[1] + 0.25).abs() < 1e-4, "{last:?}");
        // Quiet texture is kept: a -50 dB tone comes out, not rounded to 0.
        let mut band = Band::new();
        let tone = |i: usize| 0.003 * (2.0 * std::f32::consts::PI * 60.0 * i as f32 / 48_000.0).sin();
        let out: Vec<f32> = (0..9600).map(|i| band.push([tone(i); 2])[0]).collect();
        let peak = out[4800..].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!((peak - 0.003).abs() < 2e-4, "{peak}");
    }

    /// The power of `x` at `hz` (Goertzel), as a share of a full sine's.
    fn power_at(x: &[f32], hz: f64) -> f64 {
        let w = std::f64::consts::TAU * hz / 48_000.0;
        let (mut s1, mut s2) = (0.0, 0.0);
        for &v in x {
            let s = f64::from(v) + 2.0 * w.cos() * s1 - s2;
            (s2, s1) = (s1, s);
        }
        let n = x.len() as f64;
        2.0 * (s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2) / (n * n)
    }

    fn power(x: &[f32]) -> f64 {
        x.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() / x.len() as f64
    }

    fn tone(hz: f64, amplitude: f64) -> impl Fn(usize) -> f32 {
        move |i| (amplitude * (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin()) as f32
    }

    #[test]
    fn a_steady_sound_is_a_felt_rumble_as_strong_and_not_a_tone() {
        let mut crossings = Vec::new();
        for hz in [300.0, 600.0, 1000.0] {
            let mut band = Band::new();
            let x = tone(hz, 0.4);
            let out: Vec<f32> = (0..48_000).map(|i| band.push([x(i); 2])[0]).collect();
            let tail = &out[24_000..];
            // As strong as the sound (power), within half a decibel...
            let db = 10.0 * (power(tail) / 0.08).log10();
            assert!(db.abs() < 0.5, "{hz} Hz: {db:.2} dB");
            // ...but nearly none of it is left at the sound's pitch or above.
            // (300 Hz is half an octave above the split: 18 dB down.)
            let left = 10.0 * (power_at(tail, hz) / power(tail)).log10();
            assert!(left < if hz < 500.0 { -16.0 } else { -40.0 }, "{hz} Hz: {left:.1} dB left");
            for harmonic in [2.0, 3.0] {
                assert!(power_at(tail, hz * harmonic) / power(tail) < 1e-3, "{hz} Hz x{harmonic}");
            }
            crossings.push(tail.windows(2).filter(|w| (w[0] > 0.0) != (w[1] > 0.0)).count());
        }
        // The rumble is low (55 to 110 Hz), and higher for a higher sound,
        // as revs are.
        for &c in &crossings {
            let hz = c as f64 / 2.0 / 0.5;
            assert!((50.0..=115.0).contains(&hz), "{crossings:?}");
        }
        assert!(crossings[0] < crossings[1] && crossings[1] < crossings[2], "{crossings:?}");
    }

    #[test]
    fn the_strongest_step_plays_no_engine_and_no_buzz() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "controller_vibration_strength").unwrap();
        let boost = larp_game::settings::HAPTICS_BOOSTS.last().unwrap().value;
        let top = (def.choices.last().unwrap().value * boost) as f32;
        assert_eq!(top, 10.0);
        for strength in [5.0, top] {
            let through = |x: &dyn Fn(usize) -> f32| -> Vec<f32> {
                let (mut band, mut louder) = (Band::new(), usb::Strength::new(strength));
                (0..48_000).map(|i| louder.push(band.push([x(i); 2]), strength)[0]).collect()
            };
            // An engine, loud and quiet: still a low rumble, nearly none of
            // its pitch.
            for (hz, amplitude) in [(300.0, 0.4), (600.0, 0.4), (1000.0, 0.4), (600.0, 0.05)] {
                let out = through(&tone(hz, amplitude));
                let tail = &out[24_000..];
                assert!(tail.iter().all(|y| y.abs() <= 1.0));
                let left = 10.0 * (power_at(tail, hz) / power(tail)).log10();
                let over = [2.0, 3.0].map(|n| 10.0 * (power_at(tail, hz * n) / power(tail)).log10());
                println!("{strength}: {hz} Hz at {amplitude}: {left:.1} dB left, harmonics {over:.1?} dB");
                assert!(left < if hz < 500.0 { -16.0 } else { -40.0 }, "{strength}: {hz} Hz {amplitude}: {left:.1} dB");
                assert!(over.iter().all(|&db| db < -30.0), "{strength}: {hz} Hz {amplitude}: {over:?}");
            }
            // Low effects, quiet to ten times past full: rounded, not cut.
            for (hz, times) in [(60.0, 0.3), (40.0, 1.5), (60.0, 10.0), (120.0, 4.0)] {
                let out = through(&tone(hz, times));
                let tail = &out[24_000..];
                assert!(tail.iter().all(|y| y.abs() <= 1.0));
                let db = |n: f64| 10.0 * (power_at(tail, hz * n) / power_at(tail, hz)).log10();
                let over = [3.0, 5.0, 7.0, 9.0].map(db);
                println!("{strength}: {hz} Hz x{times}: harmonics 3/5/7/9 {over:.1?} dB");
                assert!(over[0] < -14.0 && over[1..].iter().all(|&d| d < -35.0), "{strength}: {hz} Hz x{times}: {over:?}");
            }
        }
    }

    #[test]
    fn a_hit_passes_sharp_from_its_start() {
        // Silence, then a crash: 600 Hz dying away in 25 ms, over a steady
        // engine an eighth as loud.
        let engine = tone(400.0, 0.05);
        let crash = |i: usize| {
            let t = i as f64 / 48_000.0 - 1.0;
            if t < 0.0 { 0.0 } else { (0.6 * (-t / 0.025).exp() * (std::f64::consts::TAU * 600.0 * t).sin()) as f32 }
        };
        let mut band = Band::new();
        let out: Vec<f32> = (0..72_000).map(|i| band.push([engine(i) + crash(i); 2])[0]).collect();
        let mut alone = Band::new();
        let engine_only: Vec<f32> = (0..72_000).map(|i| alone.push([engine(i); 2])[0]).collect();
        // Through the filter (4 ms), the split's look (2 ms) and the limits'
        // (1 ms each).
        let late = (TAPS - 1) / 2 + AHEAD + 2 * LOOK;
        let hit: Vec<f32> = (0..2400).map(|i| crash(48_000 + i)).collect();
        let heard: Vec<f32> = (0..2400).map(|i| out[48_000 + late + i] - engine_only[48_000 + late + i]).collect();
        // Its first 2 ms and the whole of it come as they went in.
        for n in [96, 2400] {
            let db = 10.0 * (power(&heard[..n]) / power(&hit[..n])).log10();
            assert!(db.abs() < 1.5, "first {n}: {db:.2} dB");
            let at = 10.0 * (power_at(&heard[..n], 600.0) / power_at(&hit[..n], 600.0)).log10();
            assert!(at.abs() < 1.5, "first {n} at 600 Hz: {at:.2} dB");
        }
        // Before it, next to nothing came early (the filter is symmetric).
        let early: Vec<f32> = (late - 300..late).map(|i| out[48_000 + i] - engine_only[48_000 + i]).collect();
        assert!(power(&early) < 0.05 * power(&hit), "{} {}", power(&early), power(&hit));
    }

    #[test]
    fn loud_haptics_are_nearly_a_ps5s_without_its_buzz() {
        // As a PS5 has them: cut off at full, then sent to the pad.
        for (hz, times) in [(40.0, 1.5), (40.0, 4.0), (60.0, 10.0), (120.0, 4.0)] {
            let mut band = Band::new();
            let x = tone(hz, times);
            let ours: Vec<f32> = (0..48_000).map(|i| band.push([x(i); 2])[0]).collect();
            let ps5: Vec<f32> = (0..48_000).map(|i| x(i).clamp(-1.0, 1.0)).collect();
            let at = |out: &[f32], n: f64| power_at(&out[24_000..], hz * n);
            let db = |a: f64, b: f64| 10.0 * (a / b).log10();
            let (tone, held) = (db(at(&ours, 1.0), at(&ps5, 1.0)), db(at(&ours, 1.0), 0.5 * 0.98 * 0.98));
            println!("{hz} Hz x{times}: {tone:.2} dB of a PS5's, {held:.2} dB over the plain limit");
            // A PS5's clip is nearly a square there: within 1.6 dB of its
            // tone, without its buzz.
            assert!(tone > -1.6 && held > 0.5, "{hz} Hz x{times}: {tone:.2} dB, {held:.2} dB");
            // Rounder at the top, not cut: nothing of the harmonics that buzz.
            assert!(db(at(&ours, 3.0), at(&ours, 1.0)) < -14.0);
            for n in [5.0, 7.0, 9.0] {
                assert!(db(at(&ours, n), at(&ours, 1.0)) < -35.0, "{hz} Hz x{times}, harmonic {n}");
            }
        }
    }

    #[test]
    fn past_full_is_held_without_cutting_the_tops_off() {
        // The title's +20 dB on a strong low effect: ten times past full.
        for hz in [40.0, 80.0] {
            let mut band = Band::new();
            let x = tone(hz, 10.0);
            let out: Vec<f32> = (0..48_000).map(|i| band.push([x(i); 2])[0]).collect();
            let tail = &out[24_000..];
            let peak = tail.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!((0.85..1.0).contains(&peak), "{hz} Hz: {peak}");
            // Cut off, the harmonics go on up from a third of the wave
            // (-10 dB); held, only a rounder top is left of them.
            for (harmonic, most) in [(3.0, -14.0), (5.0, -40.0)] {
                let db = 10.0 * (power_at(tail, hz * harmonic) / power_at(tail, hz)).log10();
                assert!(db < most, "{hz} Hz x{harmonic}: {db:.1} dB");
            }
        }
        // Below the knee nothing is changed.
        let mut band = Band::new();
        let x = tone(30.0, 0.7);
        let out: Vec<f32> = (0..48_000).map(|i| band.push([x(i); 2])[0]).collect();
        let peak = out[24_000..].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!((peak - 0.7).abs() < 0.01, "{peak}");
    }

    #[test]
    fn the_split_is_whole_and_shares_the_power() {
        let (mut low, mut high) = Section::split();
        for hz in [50.0, 150.0, 200.0, 260.0, 800.0] {
            let x = tone(hz, 1.0);
            let (mut l, mut h, mut sum) = (Vec::new(), Vec::new(), Vec::new());
            for i in 0..48_000 {
                let v = f64::from(x(i));
                let (a, b) = (Section::both(&mut low, v), Section::both(&mut high, v));
                (l.push(a as f32), h.push(b as f32), sum.push((a + b) as f32));
            }
            let (l, h, sum) = (&l[24_000..], &h[24_000..], &sum[24_000..]);
            assert!((power(l) + power(h) - 0.5).abs() < 0.005, "{hz} Hz");
            assert!((power(sum) - 0.5).abs() < 0.005, "{hz} Hz");
        }
    }
}
