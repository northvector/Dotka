//! The DualSense Edge's back buttons: each presses the pad button the F10 menu
//! gives it, beside the real one. Off unless chosen, and only on an Edge.
//! Not tested on one.

use larp_game::settings::ControllerOption;

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y, options,
};

/// Whether the Sony pad with this product id has them.
pub(super) fn is(product: u16) -> bool {
    product == 0x0DF2
}

/// Their masks in the third button byte, as SDL's PS5 driver reads them.
const BACK: [(u8, ControllerOption); 4] = [
    (0x10, ControllerOption::LeftFn),
    (0x20, ControllerOption::RightFn),
    (0x40, ControllerOption::LeftPaddle),
    (0x80, ControllerOption::RightPaddle),
];

/// The pad's buttons in the menu's order: their bits, then L2 and R2.
pub(super) const BUTTONS: [(u32, bool, bool); 16] = [
    (A, false, false),
    (B, false, false),
    (X, false, false),
    (Y, false, false),
    (LEFT_SHOULDER, false, false),
    (RIGHT_SHOULDER, false, false),
    (0, true, false),
    (0, false, true),
    (LEFT_STICK, false, false),
    (RIGHT_STICK, false, false),
    (UP, false, false),
    (DOWN, false, false),
    (LEFT, false, false),
    (RIGHT, false, false),
    (MENU, false, false),
    (VIEW, false, false),
];

/// The one of [`BUTTONS`] held down by `choice`, counted from 1.
fn presses(choice: f32) -> Option<(u32, bool, bool)> {
    BUTTONS.get((choice.round() as usize).checked_sub(1)?).copied()
}

/// Adds what the back buttons held in `report`, an Edge's, press. Nothing is
/// kept: they are released with the report that says so, or with the pad.
pub(super) fn add(state: &mut PadState, report: &[u8], bluetooth: bool) {
    // The short Bluetooth report has a counter in these bits.
    let at = match (report.first(), bluetooth) {
        (Some(0x01), false) => 10,
        (Some(0x31), true) => 11,
        _ => return,
    };
    let Some(&held) = report.get(at) else {
        return;
    };
    for (mask, option) in BACK {
        if held & mask != 0
            && let Some((buttons, l2, r2)) = options::chosen(option).and_then(presses)
        {
            state.buttons |= buttons;
            if l2 {
                state.left_trigger = 1.0;
            }
            if r2 {
                state.right_trigger = 1.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::playstation::{Sony, parse};
    use super::*;

    const ALL: [ControllerOption; 4] = [
        ControllerOption::LeftFn,
        ControllerOption::RightFn,
        ControllerOption::LeftPaddle,
        ControllerOption::RightPaddle,
    ];

    /// A pad's report with `third` as its third button byte, cross held and
    /// the rest at rest.
    fn report(id: u8, third: u8) -> Vec<u8> {
        let (sticks, buttons, len) = match id {
            0x01 => (1, 8, 64),
            _ => (2, 9, 78),
        };
        let mut r = vec![0u8; len];
        r[0] = id;
        r[sticks..sticks + 4].fill(128);
        (r[buttons], r[buttons + 2]) = (0x28, third);
        r
    }

    fn with_back(report: &[u8], bluetooth: bool) -> PadState {
        let mut state = parse(Sony::DualSense, report, bluetooth).unwrap();
        add(&mut state, report, bluetooth);
        state
    }

    #[test]
    fn back_buttons_press_what_was_chosen_beside_the_real_buttons() {
        assert!(is(0x0DF2) && !is(0x0CE6) && !is(0x09CC));
        for (id, bluetooth) in [(0x01, false), (0x31, true)] {
            // Nothing chosen: nothing pressed.
            assert_eq!(with_back(&report(id, 0xF0), bluetooth).buttons, A);
            for (option, choice) in ALL.into_iter().zip([2.0, 11.0, 7.0, 8.0]) {
                options::set(option, Some(choice));
            }
            for (held, buttons, left, right) in
                [(0x10, B, 0.0, 0.0), (0x20, UP, 0.0, 0.0), (0x40, 0, 1.0, 0.0), (0x80, 0, 0.0, 1.0), (0xF0, B | UP, 1.0, 1.0), (0x0F, VIEW, 0.0, 0.0), (0, 0, 0.0, 0.0)]
            {
                let state = with_back(&report(id, held), bluetooth);
                assert_eq!((state.buttons, state.left_trigger, state.right_trigger), (A | buttons, left, right), "{held:#x}");
            }
            // The button held as well as a back button for it.
            options::set(ControllerOption::LeftFn, Some(1.0));
            assert_eq!(with_back(&report(id, 0x10), bluetooth).buttons, A);
            for option in ALL {
                options::set(option, Some(0.0));
            }
            assert_eq!(with_back(&report(id, 0xF0), bluetooth).buttons, A);
            for option in ALL {
                options::set(option, None);
            }
        }
        // The short Bluetooth report counts in those bits, and a cut one ends.
        for choice in 1..=16 {
            let mut state = PadState::default();
            options::set(ControllerOption::RightPaddle, Some(choice as f32));
            add(&mut state, &[0x01, 128, 128, 128, 128, 8, 0, 0xFC, 0, 0, 0xFC], true);
            add(&mut state, &[0x31, 0, 0], true);
            assert_eq!(state, PadState::default());
        }
        options::set(ControllerOption::RightPaddle, None);
    }

    #[test]
    fn each_choice_is_the_button_the_menu_names() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "controller_edge_left_fn").unwrap();
        let named = [
            ("off", None),
            ("cross", Some(A)),
            ("circle", Some(B)),
            ("square", Some(X)),
            ("triangle", Some(Y)),
            ("L1", Some(LEFT_SHOULDER)),
            ("R1", Some(RIGHT_SHOULDER)),
            ("L2", Some(0)),
            ("R2", Some(0)),
            ("L3", Some(LEFT_STICK)),
            ("R3", Some(RIGHT_STICK)),
            ("d-pad up", Some(UP)),
            ("d-pad down", Some(DOWN)),
            ("d-pad left", Some(LEFT)),
            ("d-pad right", Some(RIGHT)),
            ("options", Some(MENU)),
            ("touchpad click", Some(VIEW)),
        ];
        assert_eq!(def.choices.len(), named.len());
        for (choice, (name, buttons)) in def.choices.iter().zip(named) {
            let pressed = presses(choice.value as f32);
            assert_eq!((choice.text, pressed.map(|p| p.0)), (name, buttons));
            assert_eq!(pressed.map_or((false, false), |p| (p.1, p.2)), (name == "L2", name == "R2"));
        }
        for bad in [-1.0, 17.0, 1e9] {
            assert_eq!(presses(bad), None);
        }
    }
}
