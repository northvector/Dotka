//! The PS5 build's trigger effects as the title builds them, and the
//! DualSense's 11 bytes for each.
//!
//! The kinds and their values are the PS5 build's: kind 2 resets a trigger
//! (mode 0, off), kinds 3, 4, 5, 7, 8 and 9 are `scePadSetTriggerEffect`
//! modes 1 to 6 (feedback, weapon, vibration, multiple-position feedback,
//! slope feedback, multiple-position vibration) with the parameter bytes in
//! that order; kind 6 the PS5 ignores. Target 2 is L2, target 3 R2. The PS5 objects hold
//! the bytes from +0xc, the Xbox build's the same bytes from +0x10.
//! Ported from Chris346logo/dualsense-ps5-parity 1.3 (GPL-3.0-or-later).

/// How strong the adaptive trigger effects are (the F10 menu's Trigger
/// Strength, else `LARP_DS_TRIGGER_STRENGTH`): 10 as the title has them, down
/// to 1, and 0 for none; 11 to 20 stronger than the title has them ([`boost`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Intensity(u8);

impl Intensity {
    pub(super) const STRONG: Self = Self(10);
    pub(super) const MEDIUM: Self = Self(7);
    pub(super) const WEAK: Self = Self(3);
    pub(super) const OFF: Self = Self(0);

    /// What each level leaves of a strength, in 36ths: two thirds at
    /// [`Self::MEDIUM`], one third at [`Self::WEAK`], and even steps between.
    const SHARE: [u16; 11] = [0, 6, 9, 12, 15, 18, 21, 24, 28, 32, 36];

    pub(super) fn parse(raw: Option<&str>) -> Self {
        let Some(val) = raw.map(str::trim) else {
            return Self::STRONG;
        };
        if val.eq_ignore_ascii_case("off")
            || val == "0"
            || val.eq_ignore_ascii_case("false")
            || val.eq_ignore_ascii_case("none")
        {
            return Self::OFF;
        }
        if val.eq_ignore_ascii_case("weak") || val.eq_ignore_ascii_case("low") {
            return Self::WEAK;
        }
        if val.eq_ignore_ascii_case("medium") || val.eq_ignore_ascii_case("mid") {
            return Self::MEDIUM;
        }
        Self::STRONG
    }

    /// The most: the controller's full strength where the title sets any.
    pub(super) const FULL: Self = Self(20);

    pub(super) fn from_level(level: u8) -> Self {
        Self(level.min(Self::FULL.0))
    }

    pub(super) fn level(self) -> u8 {
        self.0
    }

    /// `strength` (1-8) to the nearest, never less than 1 while any is left.
    fn scale_strength(self, strength: u8) -> u8 {
        if self == Self::OFF {
            return 0;
        }
        let s = u16::from(strength.clamp(1, 8));
        ((2 * s * Self::SHARE[usize::from(self.0)] + 36) / 72).clamp(1, 8) as u8
    }
}

/// Scales an encoded 11-byte DualSense trigger payload (`0x21` Feedback,
/// `0x25` Weapon, `0x26` Vibration) by `intensity`.
///
/// - `STRONG` returns `effect` unchanged.
/// - `OFF` returns `[0; 11]` so the pad loop releases any active trigger (`0x05`).
/// - The levels between scale each active zone's 1..=8 strength while keeping
///   every active zone >= 1 so active effects never accidentally latch at 0.
pub(super) fn scale_encoded(mut effect: [u8; 11], intensity: Intensity) -> [u8; 11] {
    if intensity == Intensity::STRONG || effect[0] == 0 {
        return effect;
    }
    if intensity == Intensity::OFF {
        return [0u8; 11];
    }
    if intensity.0 > Intensity::STRONG.0 {
        return boost(effect, intensity.0 - Intensity::STRONG.0);
    }
    match effect[0] {
        0x21 | 0x26 => {
            let active = u16::from_le_bytes([effect[1], effect[2]]);
            let packed = u32::from_le_bytes([effect[3], effect[4], effect[5], effect[6]]);
            let mut scaled = 0u32;
            for zone in 0..10 {
                if active & (1u16 << zone) != 0 {
                    let s = (((packed >> (3 * zone)) & 7) as u8) + 1;
                    let next = intensity.scale_strength(s);
                    scaled |= u32::from(next.saturating_sub(1) & 7) << (3 * zone);
                }
            }
            effect[3..7].copy_from_slice(&scaled.to_le_bytes());
        }
        0x25 => {
            let s = (effect[3] & 7) + 1;
            effect[3] = intensity.scale_strength(s).saturating_sub(1) & 7;
        }
        _ => {}
    }
    effect
}

/// Trigger Strength above 10, `step` 1 to 10 of the way past the title's
/// effect: each active zone goes up from its own strength; zones the title
/// leaves free stay free. Resistance (`0x21`) and weapon (`0x25`) effects go
/// up to the controller's full 8 of 8 at 20; vibration (`0x26`) only half the
/// way there (gentler, so it doesn't get harsh or loud), its frequency kept.
/// The steps are even where the effect has at least ten steps of room in all;
/// with less room each level adds one until it is full. So every level above
/// 10 holds more than the one before, or the effect is already full.
fn boost(mut effect: [u8; 11], step: u8) -> [u8; 11] {
    let step = step.min(10);
    match effect[0] {
        0x21 | 0x26 => {
            let active = u16::from_le_bytes([effect[1], effect[2]]);
            let mut packed = u32::from_le_bytes([effect[3], effect[4], effect[5], effect[6]]);
            let zones: Vec<(u32, u8)> =
                (0..10).filter(|z| active & (1 << z) != 0).map(|z| (z, (((packed >> (3 * z)) & 7) as u8) + 1)).collect();
            let room: Vec<u8> = zones
                .iter()
                .map(|&(_, s)| if effect[0] == 0x21 { 8 - s } else { (8 - s).div_ceil(2) })
                .collect();
            for (&(z, s), add) in zones.iter().zip(spread(&room, step)) {
                packed &= !(7 << (3 * z));
                packed |= u32::from((s + add - 1) & 7) << (3 * z);
            }
            effect[3..7].copy_from_slice(&packed.to_le_bytes());
        }
        0x25 => {
            let s = (effect[3] & 7) + 1;
            let add = spread(&[8 - s], step)[0];
            effect[3] = (effect[3] & !7) | ((s + add - 1) & 7);
        }
        _ => {}
    }
    effect
}

/// How much of each zone's `room` to add at `step` (1-10), all of it at 10.
/// The whole effect gets `step` tenths of its room (rounded), or one more
/// per step where it has less than ten; one at a time to the zone furthest
/// behind its share, the lower zone first, so no zone ever goes down from
/// one level to the next.
fn spread(room: &[u8], step: u8) -> Vec<u8> {
    let total: u32 = room.iter().map(|&r| u32::from(r)).sum();
    let step = u32::from(step.min(10));
    let add = if total >= 10 { (total * step + 5) / 10 } else { step.min(total) };
    let mut given = vec![0u8; room.len()];
    for _ in 0..add {
        let next = (0..room.len()).filter(|&i| given[i] < room[i]).min_by(|&a, &b| {
            // (given + 1) / room, compared without dividing.
            let behind = |x: usize, y: usize| (u32::from(given[x]) + 1) * u32::from(room[y]);
            behind(a, b).cmp(&behind(b, a))
                .then(a.cmp(&b))
        });
        match next {
            Some(i) => given[i] += 1,
            None => break,
        }
    }
    given
}

/// Each zone's strength (0 free, 1-8) of a resistance or vibration effect.
pub(super) fn zone_levels(effect: &[u8; 11]) -> [u8; 10] {
    let mut levels = [0u8; 10];
    if matches!(effect[0], 0x21 | 0x26) {
        let active = u16::from_le_bytes([effect[1], effect[2]]);
        let packed = u32::from_le_bytes([effect[3], effect[4], effect[5], effect[6]]);
        for (z, level) in levels.iter_mut().enumerate() {
            if active & (1 << z) != 0 {
                *level = (((packed >> (3 * z)) & 7) as u8) + 1;
            }
        }
    }
    levels
}

/// The stronger of the title's resistance (`0x21`) and the stiffness, zone by
/// zone. Any other effect of the title's is kept whole.
pub(super) fn stiffer(game: [u8; 11], stiffness: [u8; 11]) -> [u8; 11] {
    if game[0] != 0x21 || stiffness[0] != 0x21 {
        return game;
    }
    let (a, b) = (zone_levels(&game), zone_levels(&stiffness));
    let mut levels = [0u8; 10];
    for z in 0..10 {
        levels[z] = a[z].max(b[z]);
    }
    encode(Trigger::MultiFeedback(levels)).unwrap_or(game)
}

/// A trigger effect, as the title describes it (the PS5 build's modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    Off,
    /// Resistance from `position` (0-9) on, `strength` 1-8.
    Feedback {
        position: u8,
        strength: u8,
    },
    /// Resistance between `start` (2-7) and `end` (start+1..=8) that gives way.
    Weapon {
        start: u8,
        end: u8,
        strength: u8,
    },
    /// Vibration from `position` (0-9) on.
    Vibration {
        position: u8,
        amplitude: u8,
        frequency: u8,
    },
    /// Resistance per zone, 0-8 each.
    MultiFeedback([u8; 10]),
    /// Vibration per zone, amplitude 0-8 each, at `frequency` Hz.
    MultiVibration {
        frequency: u8,
        amplitudes: [u8; 10],
    },
    /// Resistance rising (or falling) from `start` to `end`.
    Slope {
        start: u8,
        end: u8,
        start_strength: u8,
        end_strength: u8,
    },
}

/// The pad's release of a trigger: no effect.
pub(super) const OFF: [u8; 11] = [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// The controller's 11 bytes for `effect`, as the PS5's pad library makes
/// them from a `scePadSetTriggerEffect` mode and its parameters (the forms
/// and checks of Nielk1's TriggerEffectGenerator, which follows that
/// library). `None` when a parameter is out of range: the library rejects
/// such an effect rather than clamping it, so the trigger keeps what it had.
pub(super) fn encode(effect: Trigger) -> Option<[u8; 11]> {
    // Zones with a level 1-8, as a zone mask and 3 bits (level - 1) each.
    let zones = |mode: u8, levels: &[u8; 10], frequency: u8| {
        let (mut active, mut packed) = (0u16, 0u32);
        for (i, &level) in levels.iter().enumerate() {
            if level > 0 {
                active |= 1 << i;
                packed |= u32::from((level - 1) & 7) << (3 * i);
            }
        }
        let mut out = [0u8; 11];
        out[0] = mode;
        out[1..3].copy_from_slice(&active.to_le_bytes());
        out[3..7].copy_from_slice(&packed.to_le_bytes());
        out[9] = frequency;
        out
    };
    let from = |position: u8, level: u8| {
        let mut levels = [0u8; 10];
        for z in levels.iter_mut().skip(usize::from(position)) {
            *z = level;
        }
        levels
    };
    Some(match effect {
        Trigger::Off => OFF,
        Trigger::Feedback { position, strength } => {
            if position > 9 || strength > 8 {
                return None;
            }
            if strength == 0 {
                OFF
            } else {
                zones(0x21, &from(position, strength), 0)
            }
        }
        Trigger::Weapon {
            start,
            end,
            strength,
        } => {
            if !(2..=7).contains(&start) || end > 8 || end <= start || strength > 8 {
                return None;
            }
            if strength == 0 {
                OFF
            } else {
                let mut out = [0u8; 11];
                out[0] = 0x25;
                out[1..3].copy_from_slice(&((1u16 << start) | (1u16 << end)).to_le_bytes());
                out[3] = (strength - 1) & 7;
                out
            }
        }
        Trigger::Vibration {
            position,
            amplitude,
            frequency,
        } => {
            if position > 9 || amplitude > 8 {
                return None;
            }
            if amplitude == 0 || frequency == 0 {
                OFF
            } else {
                zones(0x26, &from(position, amplitude), frequency)
            }
        }
        Trigger::MultiFeedback(levels) => {
            if levels.iter().any(|&l| l > 8) {
                return None;
            }
            if levels.iter().all(|&l| l == 0) {
                OFF
            } else {
                zones(0x21, &levels, 0)
            }
        }
        Trigger::MultiVibration {
            frequency,
            amplitudes,
        } => {
            if frequency == 0 {
                OFF
            } else if amplitudes.iter().any(|&a| a > 8) {
                return None;
            } else if amplitudes.iter().all(|&a| a == 0) {
                OFF
            } else {
                zones(0x26, &amplitudes, frequency)
            }
        }
        Trigger::Slope {
            start,
            end,
            start_strength,
            end_strength,
        } => {
            if start > 8
                || end > 9
                || end <= start
                || !(1..=8).contains(&start_strength)
                || !(1..=8).contains(&end_strength)
            {
                return None;
            }
            let slope = (f32::from(end_strength) - f32::from(start_strength)) / f32::from(end - start);
            let mut levels = [0u8; 10];
            for (x, z) in levels.iter_mut().enumerate().skip(usize::from(start)) {
                let x = x as u8;
                *z = if x <= end {
                    // C#'s Math.Round: to the nearest, halves to even.
                    f64::from(f32::from(start_strength) + slope * f32::from(x - start))
                        .round_ties_even() as u8
                } else {
                    end_strength
                };
            }
            zones(0x21, &levels, 0)
        }
    })
}

/// The trigger effect of `kind` with the values `v` (the object from +0x10),
/// `None` for a kind that is not a trigger's.
pub(super) fn decode(kind: i32, v: &[u8; 16]) -> Option<Trigger> {
    Some(match kind {
        2 => Trigger::Off,
        3 => Trigger::Feedback {
            position: v[0],
            strength: v[1],
        },
        4 => Trigger::Weapon {
            start: v[0],
            end: v[1],
            strength: v[2],
        },
        5 => Trigger::Vibration {
            position: v[0],
            amplitude: v[1],
            frequency: v[2],
        },
        7 => Trigger::MultiFeedback(v[..10].try_into().unwrap()),
        8 => Trigger::Slope {
            start: v[0],
            end: v[1],
            start_strength: v[2],
            end_strength: v[3],
        },
        9 => Trigger::MultiVibration {
            frequency: v[0],
            amplitudes: v[1..11].try_into().unwrap(),
        },
        _ => return None,
    })
}

/// Always On Stiffness at `level` (1-10): the PS5's Feedback effect, from
/// barely there (strength 1 over the last zones of the pull) to the
/// controller's full 8 of 8 over the whole pull at 10: where it starts (zone
/// 0 is the top of the pull) and how strong it is, each level holding more of
/// the pull and never less hard than the one before. 0 (off) is no effect.
const STIFFNESS: [(u8, u8); 10] = [(6, 1), (3, 1), (0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (0, 6), (0, 7), (0, 8)];

pub(super) fn stiffness(level: u8) -> [u8; 11] {
    if level == 0 {
        return [0u8; 11];
    }
    let (position, strength) = STIFFNESS[usize::from(level.min(10)) - 1];
    encode(Trigger::Feedback { position, strength }).unwrap_or([0u8; 11])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each zone's strength, the weapon's as one zone.
    fn strengths(e: &[u8; 11]) -> [u8; 10] {
        if e[0] == 0x25 {
            let mut one = [0u8; 10];
            one[0] = (e[3] & 7) + 1;
            return one;
        }
        zone_levels(e)
    }

    #[test]
    fn above_10_every_level_is_stronger_or_full_and_keeps_the_effects_shape() {
        let mut effects = Vec::new();
        for s in 1..=8 {
            for position in [0, 5, 9] {
                effects.push(encode(Trigger::Feedback { position, strength: s }).unwrap());
                effects.push(encode(Trigger::Vibration { position, amplitude: s, frequency: 30 }).unwrap());
            }
            effects.push(encode(Trigger::Weapon { start: 2, end: 6, strength: s }).unwrap());
            effects.push(encode(Trigger::Weapon { start: 4, end: 5, strength: s }).unwrap());
        }
        // The PS5 build's own effects (vehicles and weapons).
        effects.extend(
            PS5_EFFECTS
                .iter()
                .map(|&(mode, hex)| encode(decode(kind(mode), &bytes(hex)).unwrap()).unwrap())
                .filter(|e| *e != OFF),
        );
        effects.push(encode(Trigger::MultiFeedback([0, 1, 0, 3, 8, 2, 0, 0, 1, 7])).unwrap());
        effects.push(encode(Trigger::Slope { start: 1, end: 8, start_strength: 1, end_strength: 4 }).unwrap());
        effects.push(encode(Trigger::MultiVibration { frequency: 60, amplitudes: [1, 1, 2, 0, 0, 0, 3, 3, 1, 1] }).unwrap());
        for effect in effects {
            let own = strengths(&effect);
            // What full is: 8 for resistance and weapons, half the way for vibration.
            let full: [u8; 10] = std::array::from_fn(|z| match (effect[0], own[z]) {
                (_, 0) => 0,
                (0x26, s) => s + (8 - s).div_ceil(2),
                _ => 8,
            });
            assert_eq!(scale_encoded(effect, Intensity::STRONG), effect);
            let mut before = effect;
            for level in 11..=20 {
                let now = scale_encoded(effect, Intensity::from_level(level));
                let (was, is) = (strengths(&before), strengths(&now));
                // The same effect: mode, zones, the weapon's zones, frequency.
                assert_eq!((now[0], now[1], now[2], now[9]), (effect[0], effect[1], effect[2], effect[9]), "{effect:?} {level}");
                for z in 0..10 {
                    assert!(is[z] >= was[z] && is[z] <= full[z] && (own[z] == 0) == (is[z] == 0), "{effect:?} {level} zone {z}");
                }
                let sum = |l: [u8; 10]| l.iter().map(|&v| u32::from(v)).sum::<u32>();
                assert!(sum(is) > sum(was) || was == full, "{effect:?} level {level} is no stronger");
                before = now;
            }
            assert_eq!(strengths(&before), full, "{effect:?} at 20");
        }
        // Past 20 is 20; nothing past the pad's limits.
        let light = encode(Trigger::Feedback { position: 5, strength: 1 }).unwrap();
        assert_eq!(scale_encoded(light, Intensity::from_level(99)), scale_encoded(light, Intensity::FULL));
    }

    #[test]
    fn with_plenty_of_room_the_steps_above_10_are_even() {
        // A light brake over the whole pull: 70 steps of room, 7 a level.
        let brake = encode(Trigger::Feedback { position: 0, strength: 1 }).unwrap();
        let sums: Vec<u32> = (10..=20)
            .map(|l| strengths(&scale_encoded(brake, Intensity::from_level(l))).iter().map(|&v| u32::from(v)).sum())
            .collect();
        assert_eq!(sums, [10, 17, 24, 31, 38, 45, 52, 59, 66, 73, 80]);
        // A single light weapon: one more each level until full.
        let gun = encode(Trigger::Weapon { start: 2, end: 6, strength: 1 }).unwrap();
        let forces: Vec<u8> = (10..=20).map(|l| (scale_encoded(gun, Intensity::from_level(l))[3] & 7) + 1).collect();
        assert_eq!(forces, [1, 2, 3, 4, 5, 6, 7, 8, 8, 8, 8]);
    }

    #[test]
    fn stiffness_over_a_resistance_takes_the_stronger_per_zone_and_other_effects_stay_whole() {
        let brake = encode(Trigger::Feedback { position: 4, strength: 3 }).unwrap();
        let merged = stiffer(brake, stiffness(4));
        assert_eq!(zone_levels(&merged), [2, 2, 2, 2, 3, 3, 3, 3, 3, 3]);
        let strong = encode(Trigger::Feedback { position: 0, strength: 8 }).unwrap();
        assert_eq!(zone_levels(&stiffer(strong, stiffness(5))), [8; 10]);
        let gun = encode(Trigger::Weapon { start: 2, end: 6, strength: 2 }).unwrap();
        assert_eq!(stiffer(gun, stiffness(10)), gun);
        let buzz = encode(Trigger::Vibration { position: 0, amplitude: 2, frequency: 30 }).unwrap();
        assert_eq!(stiffer(buzz, stiffness(10)), buzz);
    }

    #[test]
    fn stiffness_is_a_light_feedback_effect_within_the_pads_limits() {
        assert_eq!(stiffness(0), [0u8; 11]);
        let mut held = Vec::new();
        for level in 1..=10 {
            let e = stiffness(level);
            assert_eq!(e[0], 0x21, "{level}");
            let zones = u16::from_le_bytes([e[1], e[2]]);
            let packed = u32::from_le_bytes(e[3..7].try_into().unwrap());
            // Every active zone the same strength, at most 5 of 8.
            let mut strengths = (0..10).filter(|z| zones & (1 << z) != 0).map(|z| ((packed >> (3 * z)) & 7) + 1);
            let first = strengths.next().unwrap();
            assert!(strengths.all(|s| s == first) && (1..=8).contains(&first), "{level}");
            assert_eq!(e[7..], [0u8; 4], "{level}");
            // How much it holds over the pull: zones times strength.
            held.push((zones.count_ones() * first, first));
        }
        // More each level, and never weaker at its strongest.
        assert!(held.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1), "{held:?}");
        assert_eq!(stiffness(99), stiffness(10));
        // 1 is barely there, 10 the full 8 of 8 over the whole pull.
        assert_eq!(held[0], (4, 1));
        assert_eq!(zone_levels(&stiffness(10)), [8; 10]);
    }

    #[test]
    fn trigger_encodings() {
        assert_eq!(encode(Trigger::Off), Some([5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        // Weapon from 2 to 6 at full strength: the bytes tested on a pad.
        assert_eq!(
            encode(Trigger::Weapon { start: 2, end: 6, strength: 8 }),
            Some([0x25, 0x44, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0])
        );
        // Vibration from zone 4, amplitude 8, 30 Hz: zones 4-9, 7 in each.
        let v = encode(Trigger::Vibration { position: 4, amplitude: 8, frequency: 30 }).unwrap();
        let force: u32 = (4..10).map(|z| 7u32 << (3 * z)).sum();
        assert_eq!(v[..3], [0x26, 0xf0, 0x03]);
        assert_eq!(u32::from_le_bytes(v[3..7].try_into().unwrap()), force);
        assert_eq!(v[9], 30);
        // Feedback from zone 5 at strength 3.
        let f = encode(Trigger::Feedback { position: 5, strength: 3 }).unwrap();
        assert_eq!(f[0], 0x21);
        assert_eq!(u16::from_le_bytes([f[1], f[2]]), 0b11_1110_0000);
        assert_eq!(
            u32::from_le_bytes(f[3..7].try_into().unwrap()),
            (5..10).map(|z| 2u32 << (3 * z)).sum::<u32>()
        );
        let m = encode(Trigger::MultiFeedback([0, 0, 0, 0, 0, 0, 2, 3, 2, 2])).unwrap();
        assert_eq!(u16::from_le_bytes([m[1], m[2]]), 0b11_1100_0000);
        assert_eq!(encode(Trigger::MultiFeedback([0; 10])).unwrap()[0], 0x05);
        let mv = encode(Trigger::MultiVibration {
            frequency: 40,
            amplitudes: [0, 0, 0, 0, 0, 0, 0, 2, 8, 0],
        })
        .unwrap();
        assert_eq!(mv[..3], [0x26, 0x80, 0x01]);
        assert_eq!(u32::from_le_bytes(mv[3..7].try_into().unwrap()), (1 << 21) | (7 << 24));
        assert_eq!(mv[9], 40);
        assert_eq!(
            encode(Trigger::MultiVibration { frequency: 0, amplitudes: [8; 10] }).unwrap()[0],
            0x05
        );
    }

    #[test]
    fn out_of_range_effects_are_rejected_not_clamped() {
        assert_eq!(encode(Trigger::Weapon { start: 1, end: 6, strength: 8 }), None);
        assert_eq!(encode(Trigger::Weapon { start: 2, end: 9, strength: 8 }), None);
        assert_eq!(encode(Trigger::Weapon { start: 5, end: 5, strength: 8 }), None);
        assert_eq!(encode(Trigger::Weapon { start: 2, end: 6, strength: 9 }), None);
        assert_eq!(encode(Trigger::Feedback { position: 10, strength: 3 }), None);
        assert_eq!(encode(Trigger::Feedback { position: 3, strength: 9 }), None);
        assert_eq!(
            encode(Trigger::Vibration { position: 0, amplitude: 9, frequency: 30 }),
            None
        );
        assert_eq!(encode(Trigger::MultiFeedback([9, 0, 0, 0, 0, 0, 0, 0, 0, 0])), None);
        assert_eq!(
            encode(Trigger::Slope { start: 0, end: 7, start_strength: 0, end_strength: 8 }),
            None
        );
        // Zero strength (or no frequency) is off, not an error.
        assert_eq!(encode(Trigger::Weapon { start: 2, end: 6, strength: 0 }).unwrap()[0], 0x05);
        assert_eq!(
            encode(Trigger::Vibration { position: 0, amplitude: 4, frequency: 0 }).unwrap()[0],
            0x05
        );
    }

    #[test]
    fn slopes_round_halves_to_even() {
        // 1 to 4 over zones 0-2: 1, 2.5, 4 -> 1, 2, 4 (half to even), then 4.
        let s = encode(Trigger::Slope { start: 0, end: 2, start_strength: 1, end_strength: 4 }).unwrap();
        let packed = u32::from_le_bytes(s[3..7].try_into().unwrap());
        let level = |z: u32| ((packed >> (3 * z)) & 7) + 1;
        assert_eq!((level(0), level(1), level(2), level(3), level(9)), (1, 2, 4, 4, 4));
        // 1 to 8 over zones 0-7 covers every zone.
        let s = encode(Trigger::Slope { start: 0, end: 7, start_strength: 1, end_strength: 8 }).unwrap();
        assert_eq!(u16::from_le_bytes([s[1], s[2]]), 0x3ff);
        assert_eq!(s[3] & 7, 0);
    }

    #[test]
    fn title_kinds_decode() {
        let mut v = [0u8; 16];
        v[..3].copy_from_slice(&[2, 6, 8]);
        assert_eq!(decode(4, &v), Some(Trigger::Weapon { start: 2, end: 6, strength: 8 }));
        let mut mv = [0u8; 16];
        mv[0] = 30;
        mv[8] = 4;
        mv[9] = 8;
        assert_eq!(
            decode(9, &mv),
            Some(Trigger::MultiVibration { frequency: 30, amplitudes: [0, 0, 0, 0, 0, 0, 0, 4, 8, 0] })
        );
        assert_eq!(decode(2, &v), Some(Trigger::Off));
        assert_eq!(decode(0, &v), None);
        assert_eq!(decode(6, &v), None);
    }

    /// Trigger effects as the PS5 build sets them: (SCE mode, the
    /// pad object's 11 parameter bytes, +0x4a8 for L2 / +0x4e0 for R2).
    const PS5_EFFECTS: [(u32, &str); 26] = [
        (1, "0000000000000001000000"), (1, "0000000000000202010100"), (1, "0001000000000001000000"),
        (1, "0001000000000002010100"), (1, "0001000000020202010100"), (1, "0002000000000002010100"),
        (1, "0003000000000202010100"), (2, "0206020000000000000000"), (2, "0206020000000001000000"),
        (2, "0206020101010101010100"), (3, "0004030101010101010100"), (3, "00040a0101010101010100"),
        (3, "00040d0101010101010100"), (3, "00040f0101010101010100"), (4, "0000000000000001000000"),
        (4, "0000000000000002010100"), (4, "0000000000000202010100"), (4, "0000000000000203020200"),
        (4, "0000000000020202010100"), (4, "0000000000020302010100"), (4, "0000000000020303020200"),
        (4, "0000000002030302010100"), (4, "0000000203050503020200"), (4, "0101010101010101010100"),
        (4, "0101010101010101020100"), (4, "0101010101010102020100"),
    ];

    fn bytes(hex: &str) -> [u8; 16] {
        let mut v = [0u8; 16];
        for (i, b) in v.iter_mut().enumerate().take(hex.len() / 2) {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        v
    }

    /// The title's effect kind for an SCE mode.
    fn kind(mode: u32) -> i32 {
        match mode {
            1 => 3,
            2 => 4,
            3 => 5,
            4 => 7,
            5 => 8,
            6 => 9,
            _ => unreachable!(),
        }
    }

    #[test]
    fn every_ps5_trigger_effect_decodes_to_its_own_parameters_and_encodes() {
        for (mode, hex) in PS5_EFFECTS {
            let v = bytes(hex);
            let effect = decode(kind(mode), &v).unwrap_or_else(|| panic!("mode {mode} {hex}: no effect"));
            let expected = match mode {
                1 => Trigger::Feedback { position: v[0], strength: v[1] },
                2 => Trigger::Weapon { start: v[0], end: v[1], strength: v[2] },
                3 => Trigger::Vibration { position: v[0], amplitude: v[1], frequency: v[2] },
                4 => Trigger::MultiFeedback(v[..10].try_into().unwrap()),
                _ => unreachable!(),
            };
            assert_eq!(effect, expected, "mode {mode} {hex}");
            // The PS5's pad library took every one of them: so must the encoder.
            assert!(encode(effect).is_some(), "mode {mode} {hex}: refused");
        }
    }

    #[test]
    fn the_ps5s_vehicle_and_weapon_effects_as_bytes() {
        let enc = |mode, hex| encode(decode(kind(mode), &bytes(hex)).unwrap()).unwrap();
        // R2 throttle notch: one bump in zone 7 at strength 1.
        assert_eq!(enc(4, "0000000000000001000000"), [0x21, 0x80, 0x00, 0, 0, 0, 0, 0, 0, 0, 0]);
        // L2 brake: zones 6-9 at 2, 3, 2, 2 (levels - 1 in 3 bits each).
        let b = enc(4, "0000000000000203020200");
        assert_eq!(b[..3], [0x21, 0xc0, 0x03]);
        let packed = u32::from_le_bytes(b[3..7].try_into().unwrap());
        assert_eq!(packed, (1 << 18) | (2 << 21) | (1 << 24) | (1 << 27));
        // On-foot aim (L2): zones 0-9 at 1, zone 8 at 2.
        let a = enc(4, "0101010101010101020100");
        assert_eq!(u16::from_le_bytes([a[1], a[2]]), 0x3ff);
        assert_eq!(u32::from_le_bytes(a[3..7].try_into().unwrap()), 1 << 24);
        // Pistol (R2): weapon from 2 to 6 at strength 2.
        assert_eq!(enc(2, "0206020000000000000000"), [0x25, 0x44, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0]);
        // Full auto (R2): vibration from zone 0, amplitude 4, at 13 Hz.
        let f = enc(3, "00040d0101010101010100");
        assert_eq!(f[..3], [0x26, 0xff, 0x03]);
        assert_eq!(u32::from_le_bytes(f[3..7].try_into().unwrap()), (0..10).map(|z| 3u32 << (3 * z)).sum::<u32>());
        assert_eq!(f[9], 13);
        // Feedback at strength 0 is the release.
        assert_eq!(enc(1, "0000000000000001000000"), OFF);
    }

    #[test]
    fn intensity_parser_trims_and_scales_encoded_effects() {
        assert_eq!(Intensity::parse(None), Intensity::STRONG);
        assert_eq!(Intensity::parse(Some("strong ")), Intensity::STRONG);
        assert_eq!(Intensity::parse(Some(" Medium ")), Intensity::MEDIUM);
        assert_eq!(Intensity::parse(Some("weak")), Intensity::WEAK);
        assert_eq!(Intensity::parse(Some(" LOW ")), Intensity::WEAK);
        assert_eq!(Intensity::parse(Some("off ")), Intensity::OFF);
        assert_eq!(Intensity::parse(Some("0 ")), Intensity::OFF);

        // Weapon strength 8 (encoded 7): Strong=7, Medium=4 (strength 5), Weak=2 (strength 3), Off=released.
        let weapon = encode(Trigger::Weapon { start: 2, end: 6, strength: 8 }).unwrap();
        assert_eq!(scale_encoded(weapon, Intensity::STRONG), weapon);
        assert_eq!(scale_encoded(weapon, Intensity::MEDIUM)[3], 4);
        assert_eq!(scale_encoded(weapon, Intensity::WEAK)[3], 2);
        assert_eq!(scale_encoded(weapon, Intensity::OFF), [0u8; 11]);

        // Multi-zone vibration preserves active mask and frequency while scaling each zone.
        let vib = encode(Trigger::MultiVibration {
            frequency: 42,
            amplitudes: [0, 0, 0, 0, 0, 0, 0, 2, 8, 0],
        })
        .unwrap();
        let med = scale_encoded(vib, Intensity::MEDIUM);
        assert_eq!(med[0], 0x26);
        assert_eq!(&med[1..3], &vib[1..3]);
        assert_eq!(med[9], 42);
        let med_packed = u32::from_le_bytes(med[3..7].try_into().unwrap());
        assert_eq!((med_packed >> 21) & 7, 0); // strength 2 -> 1 (encoded 0)
        assert_eq!((med_packed >> 24) & 7, 4); // strength 8 -> 5 (encoded 4)

        let weak = scale_encoded(vib, Intensity::WEAK);
        let weak_packed = u32::from_le_bytes(weak[3..7].try_into().unwrap());
        assert_eq!((weak_packed >> 21) & 7, 0); // active zone stays >= 1
        assert_eq!((weak_packed >> 24) & 7, 2); // strength 8 -> 3 (encoded 2)
    }

    #[test]
    fn the_levels_take_every_effect_down_in_steps_and_never_to_nothing() {
        let strengths = |e: [u8; 11]| -> Vec<u8> {
            if e[0] == 0x25 {
                return vec![(e[3] & 7) + 1];
            }
            let (zones, packed) = (u16::from_le_bytes([e[1], e[2]]), u32::from_le_bytes(e[3..7].try_into().unwrap()));
            (0..10).filter(|z| zones & (1 << z) != 0).map(|z| ((packed >> (3 * z)) & 7) as u8 + 1).collect()
        };
        let mut effects: Vec<[u8; 11]> = PS5_EFFECTS.iter().map(|&(mode, hex)| encode(decode(kind(mode), &bytes(hex)).unwrap()).unwrap()).collect();
        for s in 1..=8 {
            effects.extend([
                encode(Trigger::Feedback { position: 3, strength: s }).unwrap(),
                encode(Trigger::Weapon { start: 2, end: 6, strength: s }).unwrap(),
                encode(Trigger::Vibration { position: 1, amplitude: s, frequency: 30 }).unwrap(),
                encode(Trigger::MultiFeedback([0, s, 0, 1, 2, 3, 4, 5, 8, 0])).unwrap(),
                encode(Trigger::Slope { start: 1, end: 8, start_strength: s, end_strength: 8 }).unwrap(),
                encode(Trigger::MultiVibration { frequency: 9, amplitudes: [s, 0, 8, 0, 1, 2, 3, 4, 5, 0] }).unwrap(),
            ]);
        }
        for effect in effects.into_iter().filter(|e| *e != OFF) {
            // 10 is the title's own, to the byte; past 20 is 20.
            assert_eq!(scale_encoded(effect, Intensity::from_level(10)), effect);
            assert_eq!(scale_encoded(effect, Intensity::from_level(200)), scale_encoded(effect, Intensity::from_level(20)));
            assert_eq!(scale_encoded(effect, Intensity::from_level(0)), [0; 11]);
            let mut above = strengths(effect);
            for level in (1..10).rev() {
                let scaled = scale_encoded(effect, Intensity::from_level(level));
                // The same zones and frequency.
                assert_eq!((&scaled[..3], &scaled[7..]), (&effect[..3], &effect[7..]));
                let now = strengths(scaled);
                assert!(now.iter().zip(&above).all(|(now, above)| (1..=*above).contains(now)), "{effect:x?} at {level}");
                above = now;
            }
        }
        // The launcher's medium and weak as they were, and the strongest
        // effect at every level.
        for s in 1..=8 {
            assert_eq!(Intensity::MEDIUM.scale_strength(s), ((2 * s + 1) / 3).max(1));
            assert_eq!(Intensity::WEAK.scale_strength(s), ((s + 1) / 3).max(1));
        }
        assert_eq!([1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map(|l| Intensity::from_level(l).scale_strength(8)), [1, 2, 3, 3, 4, 5, 5, 6, 7, 8]);
    }
}
