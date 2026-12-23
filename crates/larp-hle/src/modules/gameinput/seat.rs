//! What the title's memory says of the player, for the controllers' own
//! threads. It is read on the title's thread, with its poll of the pads, and
//! only what an option in use asks for; the pads' threads read what was
//! published last, and nothing once it is old (the title stopped polling).

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use larp_game::settings::ControllerOption;

use super::{options, playstation, touchpad};
use crate::vehicle::{Character, TriggerPlace};

/// What was read of the player; the default is what not knowing means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Seat {
    /// The player plays: no menu, no cutscene.
    pub gameplay: bool,
    pub place: TriggerPlace,
    pub character: Option<Character>,
    pub stars: Option<u8>,
}

impl Default for Seat {
    fn default() -> Self {
        Seat { gameplay: false, place: TriggerPlace::Unsure, character: None, stars: None }
    }
}

/// How long a reading counts.
const FRESH_MS: u64 = 500;
/// The time's place, above the values.
const TIME: u32 = 16;

/// [`pack`]ed, all of it in one store; 0 before the first.
static PUBLISHED: AtomicU64 = AtomicU64::new(0);

fn pack(seat: Seat, ms: u64) -> u64 {
    let place = match seat.place {
        TriggerPlace::Unsure => 0,
        TriggerPlace::OnFoot => 1,
        TriggerPlace::Driving => 2,
    };
    let character = match seat.character {
        None => 0,
        Some(Character::Jason) => 1,
        Some(Character::Lucia) => 2,
    };
    let stars = seat.stars.map_or(0, |stars| u64::from(stars.min(14)) + 1);
    (ms << TIME) | u64::from(seat.gameplay) | (place << 1) | (character << 3) | (stars << 5)
}

fn unpack(packed: u64, ms: u64) -> Seat {
    if packed == 0 || ms.saturating_sub(packed >> TIME) > FRESH_MS {
        return Seat::default();
    }
    Seat {
        gameplay: packed & 1 != 0,
        place: match (packed >> 1) & 3 {
            1 => TriggerPlace::OnFoot,
            2 => TriggerPlace::Driving,
            _ => TriggerPlace::Unsure,
        },
        character: match (packed >> 3) & 3 {
            1 => Some(Character::Jason),
            2 => Some(Character::Lucia),
            _ => None,
        },
        stars: ((packed >> 5) & 0xf).checked_sub(1).map(|stars| stars as u8),
    }
}

/// Milliseconds since the first call, from 1.
fn ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

/// The player as last read.
pub(super) fn now() -> Seat {
    unpack(PUBLISHED.load(Ordering::Acquire), ms())
}

/// Reads what the options in use need and publishes it: with every poll of the
/// title's. `gameplay` is asked for at most once.
pub(super) fn sample(gameplay: impl FnOnce() -> bool) {
    if !playstation::connected_now() {
        return;
    }
    let any = |list: &[ControllerOption]| list.iter().any(|&option| options::chosen(option).is_some());
    use ControllerOption::*;
    let stiff = options::chosen(AlwaysOnStiffness).is_some_and(|level| level >= 0.5);
    let gestures = touchpad::mode() != touchpad::TouchpadMode::Off;
    let seat = Seat {
        gameplay: (stiff || gestures) && gameplay(),
        place: if any(&[AimTrigger, ShootTrigger, BrakeTrigger, GasTrigger]) {
            crate::mouselook::trigger_place()
        } else {
            TriggerPlace::Unsure
        },
        character: if any(&[JasonLightBar, LuciaLightBar]) { crate::mouselook::character() } else { None },
        stars: if options::chosen(WantedStars) == Some(1.0) { crate::mouselook::wanted_stars() } else { None },
    };
    PUBLISHED.store(pack(seat, ms()), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reading_comes_back_and_an_old_one_says_nothing() {
        for gameplay in [false, true] {
            for place in [TriggerPlace::Unsure, TriggerPlace::OnFoot, TriggerPlace::Driving] {
                for character in [None, Some(Character::Jason), Some(Character::Lucia)] {
                    for stars in [None, Some(0), Some(3), Some(6)] {
                        let seat = Seat { gameplay, place, character, stars };
                        let packed = pack(seat, 1000);
                        assert_eq!(unpack(packed, 1000), seat);
                        assert_eq!(unpack(packed, 1000 + FRESH_MS), seat);
                        assert_eq!(unpack(packed, 1001 + FRESH_MS), Seat::default());
                    }
                }
            }
        }
        assert_eq!(unpack(0, 1), Seat::default());
    }
}
