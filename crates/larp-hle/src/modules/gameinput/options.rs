//! The controller's options of the F10 menu and the launcher that the title's
//! own menus do not have: the PS5 version's own, which the Xbox build's menus
//! leave out, each on until it is turned off, and how the pad is reached;
//! what each button presses; and what a DualSense Edge's back buttons press.

use std::sync::atomic::{AtomicU32, Ordering};

use larp_game::settings::ControllerOption;

/// No choice made: the default.
const NONE: u32 = u32::MAX;
/// The choices, as `f32` bits (none of which is [`NONE`]).
const COUNT: usize = ControllerOption::COUNT;
static CHOSEN: [AtomicU32; COUNT] = [const { AtomicU32::new(NONE) }; COUNT];

/// What was chosen; `None` leaves the default.
pub(crate) fn chosen(option: ControllerOption) -> Option<f32> {
    let bits = CHOSEN[option as usize].load(Ordering::Relaxed);
    (bits != NONE).then(|| f32::from_bits(bits))
}

/// Whether one of the switches is on.
pub(super) fn on(option: ControllerOption) -> bool {
    chosen(option) != Some(0.0)
}

/// Sets `option`, at once.
pub fn set(option: ControllerOption, value: Option<f32>) {
    CHOSEN[option as usize].store(value.filter(|v| v.is_finite()).map_or(NONE, f32::to_bits), Ordering::Relaxed);
    if option == ControllerOption::MuteButton && value != Some(1.0) {
        super::speaker::unmute();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_on_until_turned_off_and_apart() {
        assert!(on(ControllerOption::LightBar));
        set(ControllerOption::LightBar, Some(0.0));
        assert!(!on(ControllerOption::LightBar) && on(ControllerOption::CopScanner));
        set(ControllerOption::LightBar, Some(1.0));
        assert!(on(ControllerOption::LightBar));
        set(ControllerOption::LightBar, None);
        assert_eq!(chosen(ControllerOption::LightBar), None);
    }

    #[test]
    fn each_option_is_kept_apart_until_cleared() {
        // One the other tests leave alone.
        let option = ControllerOption::RemapDroneTouchpad;
        assert_eq!(option as usize, COUNT - 1 - 4);
        set(option, Some(3.0));
        assert_eq!(chosen(option), Some(3.0));
        assert_eq!(chosen(ControllerOption::RemapDroneOptions), None);
        set(option, Some(f32::NAN));
        assert_eq!(chosen(option), None);
    }
}
