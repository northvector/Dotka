//! Button remapping: what each button of the pad presses in the game instead.
//! Only during gameplay: the title's menus, its map and F10 get the buttons as
//! they are, and F10's own chord is read before this. A button keeps what it
//! pressed until it is let go, whatever is shown or chosen meanwhile.
//!
//! There is a set of choices on foot and one for each seat the game says the
//! player is in: driving a car or a bike, steering a boat, flying a plane, a
//! helicopter or a blimp, and flying a drone ([`Set`]). A button pressed takes
//! the set of the seat it is pressed in. A set none of whose buttons is chosen
//! is the on-foot one, so that remaps made before the sets were go on as they
//! were everywhere. Swimming and a passenger's seat are on foot: the game says
//! nothing else of them.

use larp_game::settings::ControllerOption;

use super::{PADS, PadState, edge::BUTTONS, options};

/// The buttons' options, in the order of [`BUTTONS`].
pub(crate) const OPTIONS: [ControllerOption; COUNT] = [
    ControllerOption::RemapCross,
    ControllerOption::RemapCircle,
    ControllerOption::RemapSquare,
    ControllerOption::RemapTriangle,
    ControllerOption::RemapL1,
    ControllerOption::RemapR1,
    ControllerOption::RemapL2,
    ControllerOption::RemapR2,
    ControllerOption::RemapL3,
    ControllerOption::RemapR3,
    ControllerOption::RemapUp,
    ControllerOption::RemapDown,
    ControllerOption::RemapLeft,
    ControllerOption::RemapRight,
    ControllerOption::RemapOptions,
    ControllerOption::RemapTouchpad,
];
const COUNT: usize = BUTTONS.len();

/// Where the player is, for which set of choices a button takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Set {
    #[default]
    Foot,
    Drive,
    Boat,
    Fly,
    Drone,
}

impl Set {
    pub(crate) const ALL: [Set; 5] = [Set::Foot, Set::Drive, Set::Boat, Set::Fly, Set::Drone];

    /// The set of seat `seat`: a passenger's, and none, are on foot.
    pub(crate) fn of_seat(seat: crate::vehicle::Seat) -> Self {
        use crate::vehicle::Seat;
        match seat {
            Seat::Driver => Set::Drive,
            Seat::BoatDriver => Set::Boat,
            Seat::AircraftPilot => Set::Fly,
            Seat::DronePilot => Set::Drone,
            Seat::None | Seat::Passenger => Set::Foot,
        }
    }

    /// Its buttons' options, in the order of [`BUTTONS`].
    pub(crate) fn options(self) -> &'static [ControllerOption; COUNT] {
        &SETS[self as usize]
    }
}

/// Each set's options: [`OPTIONS`] on foot, then the seats'.
const SETS: [[ControllerOption; COUNT]; 5] = [
    OPTIONS,
    [
        ControllerOption::RemapDriveCross,
        ControllerOption::RemapDriveCircle,
        ControllerOption::RemapDriveSquare,
        ControllerOption::RemapDriveTriangle,
        ControllerOption::RemapDriveL1,
        ControllerOption::RemapDriveR1,
        ControllerOption::RemapDriveL2,
        ControllerOption::RemapDriveR2,
        ControllerOption::RemapDriveL3,
        ControllerOption::RemapDriveR3,
        ControllerOption::RemapDriveUp,
        ControllerOption::RemapDriveDown,
        ControllerOption::RemapDriveLeft,
        ControllerOption::RemapDriveRight,
        ControllerOption::RemapDriveOptions,
        ControllerOption::RemapDriveTouchpad,
    ],
    [
        ControllerOption::RemapBoatCross,
        ControllerOption::RemapBoatCircle,
        ControllerOption::RemapBoatSquare,
        ControllerOption::RemapBoatTriangle,
        ControllerOption::RemapBoatL1,
        ControllerOption::RemapBoatR1,
        ControllerOption::RemapBoatL2,
        ControllerOption::RemapBoatR2,
        ControllerOption::RemapBoatL3,
        ControllerOption::RemapBoatR3,
        ControllerOption::RemapBoatUp,
        ControllerOption::RemapBoatDown,
        ControllerOption::RemapBoatLeft,
        ControllerOption::RemapBoatRight,
        ControllerOption::RemapBoatOptions,
        ControllerOption::RemapBoatTouchpad,
    ],
    [
        ControllerOption::RemapFlyCross,
        ControllerOption::RemapFlyCircle,
        ControllerOption::RemapFlySquare,
        ControllerOption::RemapFlyTriangle,
        ControllerOption::RemapFlyL1,
        ControllerOption::RemapFlyR1,
        ControllerOption::RemapFlyL2,
        ControllerOption::RemapFlyR2,
        ControllerOption::RemapFlyL3,
        ControllerOption::RemapFlyR3,
        ControllerOption::RemapFlyUp,
        ControllerOption::RemapFlyDown,
        ControllerOption::RemapFlyLeft,
        ControllerOption::RemapFlyRight,
        ControllerOption::RemapFlyOptions,
        ControllerOption::RemapFlyTouchpad,
    ],
    [
        ControllerOption::RemapDroneCross,
        ControllerOption::RemapDroneCircle,
        ControllerOption::RemapDroneSquare,
        ControllerOption::RemapDroneTriangle,
        ControllerOption::RemapDroneL1,
        ControllerOption::RemapDroneR1,
        ControllerOption::RemapDroneL2,
        ControllerOption::RemapDroneR2,
        ControllerOption::RemapDroneL3,
        ControllerOption::RemapDroneR3,
        ControllerOption::RemapDroneUp,
        ControllerOption::RemapDroneDown,
        ControllerOption::RemapDroneLeft,
        ControllerOption::RemapDroneRight,
        ControllerOption::RemapDroneOptions,
        ControllerOption::RemapDroneTouchpad,
    ],
];

/// Whether `set` has choices of its own: else it is the on-foot set.
pub(crate) fn own_set(set: Set, chosen: impl Fn(ControllerOption) -> bool) -> bool {
    set == Set::Foot || set.options().iter().any(|&option| chosen(option))
}

const NAMES: [&str; COUNT] = [
    "Cross / A", "Circle / B", "Square / X", "Triangle / Y", "L1 / LB", "R1 / RB", "L2 / LT", "R2 / RT", "L3 / LS",
    "R3 / RS", "D-Pad Up", "D-Pad Down", "D-Pad Left", "D-Pad Right", "Options / Menu", "Create / Touchpad Click / View",
];
const L2: usize = 6;
const R2: usize = 7;

/// What button `at` (in the order of [`BUTTONS`]) is called.
pub(crate) fn name(at: usize) -> &'static str {
    NAMES.get(at).copied().unwrap_or_default()
}

/// A trigger below this is let go.
const REST: f32 = 0.05;
/// A trigger that presses a button does so from the first on, until it is back
/// under the second.
const PRESS: f32 = 0.5;
const LIFT: f32 = 0.3;

/// Which of [`BUTTONS`] `pad` holds, a bit each in their order: what F10
/// binds a button's row to.
pub(super) fn held(pad: &PadState) -> u16 {
    (0..COUNT)
        .filter(|&at| match BUTTONS[at] {
            (_, true, _) => pad.left_trigger >= PRESS,
            (_, _, true) => pad.right_trigger >= PRESS,
            (buttons, ..) => pad.buttons & buttons != 0,
        })
        .fold(0, |all, at| all | 1 << at)
}

/// What each button presses on foot: itself where nothing valid is chosen.
fn chosen() -> [usize; COUNT] {
    chosen_in(Set::Foot)
}

/// What each button presses in `set`, or on foot while it has nothing chosen.
fn chosen_in(set: Set) -> [usize; COUNT] {
    let set = if own_set(set, |option| options::chosen(option).is_some()) { set } else { Set::Foot };
    std::array::from_fn(|own| match options::chosen(set.options()[own]) {
        Some(to) if (1.0..=COUNT as f32).contains(&to) => to.round() as usize - 1,
        _ => own,
    })
}

/// Whether a set other than the on-foot one has choices: only then is the
/// seat looked up.
fn sets_apart() -> bool {
    Set::ALL[1..].iter().any(|&set| own_set(set, |option| options::chosen(option).is_some()))
}

/// What each button presses now, once a poll. `set` says where the player is,
/// asked only while the sets differ.
pub(super) fn wanted(set: impl FnOnce() -> Set) -> [usize; COUNT] {
    /// The set last used, for the log.
    static LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    if !sets_apart() {
        return chosen();
    }
    let set = set();
    if LAST.swap(set as u8, std::sync::atomic::Ordering::Relaxed) != set as u8 {
        tracing::info!(?set, "remap: the buttons of this seat");
    }
    chosen_in(set)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Held {
    #[default]
    No,
    /// Down, pressing this one of [`BUTTONS`] until it is let go.
    As(usize),
    /// Down since F10 was open: a button given another press does nothing until
    /// it is let go.
    Passed,
}

#[derive(Default)]
pub(super) struct Remap {
    held: [Held; COUNT],
    /// Whether L2 and R2 are pulled far enough to press a button.
    pulled: [bool; 2],
}

/// One [`Remap`] for each pad, so that a button held on one is not another's.
#[derive(Default)]
pub(super) struct PadRemaps {
    host: [Remap; PADS],
    hid: Remap,
    hid_id: Option<u64>,
}

impl PadRemaps {
    /// The host's `pads` and the one read over HID as the title gets them,
    /// before they are joined; whether any is other than it was. `taken` are
    /// the buttons F10 took for itself, `None` while the title gets no input.
    pub(super) fn apply(
        &mut self,
        wanted: &[usize; COUNT],
        pads: &mut [Option<PadState>; PADS],
        hid: &mut Option<(u64, PadState)>,
        taken: Option<u32>,
        menu: bool,
        gameplay: impl Fn() -> bool,
    ) -> bool {
        // Another pad starts afresh.
        let id = hid.map(|(id, _)| id);
        if self.hid_id != id {
            (self.hid, self.hid_id) = (Remap::default(), id);
        }
        let mut changed = false;
        let mut one = |remap: &mut Remap, source: Option<&mut PadState>| {
            let real = source.as_deref().copied().unwrap_or_default();
            let given = taken.map(|taken| PadState { buttons: real.buttons & !taken, ..real });
            let next = remap.apply(&real, given, menu, &gameplay, wanted);
            if let (Some(source), Some(next)) = (source, next) {
                changed |= *source != next;
                *source = next;
            }
        };
        for (pad, remap) in pads.iter_mut().zip(&mut self.host) {
            one(remap, pad.as_mut());
        }
        one(&mut self.hid, hid.as_mut().map(|(_, pad)| pad));
        changed
    }
}

impl Remap {
    /// `pad` as the title gets it. `real` is what the pad holds, `pad` what F10
    /// left of it, none while the title gets no input: `menu` if F10 is open.
    /// `wanted` is what each button presses ([`wanted`]).
    pub(super) fn apply(
        &mut self,
        real: &PadState,
        pad: Option<PadState>,
        menu: bool,
        gameplay: impl Fn() -> bool,
        wanted: &[usize; COUNT],
    ) -> Option<PadState> {
        let level = |pad: &PadState, at: usize| if at == L2 { pad.left_trigger } else { pad.right_trigger };
        let down = |pad: &PadState, at: usize| {
            let (buttons, l2, r2) = BUTTONS[at];
            if l2 || r2 { level(pad, at) > REST } else { pad.buttons & buttons != 0 }
        };
        for at in 0..COUNT {
            if !down(real, at) {
                self.held[at] = Held::No;
            } else if menu {
                self.held[at] = Held::Passed;
            } else if let Some(pad) = &pad {
                if !down(pad, at) {
                    // F10 closed with it.
                    self.held[at] = Held::Passed;
                } else if self.held[at] == Held::No {
                    let to = wanted[at];
                    self.held[at] = Held::As(if to == at || !gameplay() { at } else { to });
                }
            }
        }
        for (at, pulled) in [L2, R2].into_iter().zip(&mut self.pulled) {
            *pulled = level(real, at) >= if *pulled { LIFT } else { PRESS };
        }
        let presses = |at: usize| match self.held[at] {
            Held::As(to) => Some(to),
            Held::No | Held::Passed => (wanted[at] == at).then_some(at),
        };
        let own = (0..COUNT).all(|at| presses(at) == Some(at));
        let raw = pad?;
        if own {
            return pad;
        }
        let mut out = raw;
        for at in (0..COUNT).filter(|&at| presses(at) != Some(at)) {
            match at {
                L2 => out.left_trigger = 0.0,
                R2 => out.right_trigger = 0.0,
                _ => out.buttons &= !BUTTONS[at].0,
            }
        }
        for at in 0..COUNT {
            let Some(to) = presses(at).filter(|&to| to != at && down(&raw, at)) else { continue };
            let trigger = at == L2 || at == R2;
            let (buttons, l2, r2) = BUTTONS[to];
            if !trigger || l2 || r2 || self.pulled[at - L2] {
                out.buttons |= buttons;
            }
            // A trigger for the other keeps how far it is pulled.
            let pull = if trigger { level(&raw, at) } else { 1.0 };
            if l2 {
                out.left_trigger = out.left_trigger.max(pull);
            }
            if r2 {
                out.right_trigger = out.right_trigger.max(pull);
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{A, B, LEFT_SHOULDER, MENU, VIEW, X, Y};
    use super::*;

    /// The tests share the choices.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        alone_again();
        guard
    }

    fn give(from: usize, to: f32) {
        options::set(OPTIONS[from], Some(to));
    }

    fn pad(buttons: u32) -> PadState {
        PadState { buttons, ..Default::default() }
    }

    fn pulled(left: f32, right: f32) -> PadState {
        PadState { left_trigger: left, right_trigger: right, ..Default::default() }
    }

    impl Remap {
        fn play(&mut self, real: PadState) -> PadState {
            self.apply(&real, Some(real), false, || true, &chosen()).unwrap()
        }

        fn play_in(&mut self, set: Set, real: PadState) -> PadState {
            self.apply(&real, Some(real), false, || true, &wanted(|| set)).unwrap()
        }

        fn title_menu(&mut self, real: PadState) -> PadState {
            self.apply(&real, Some(real), false, || false, &chosen()).unwrap()
        }

        fn f10(&mut self, real: PadState) {
            assert_eq!(self.apply(&real, None, true, || unreachable!(), &chosen()), None);
        }
    }

    #[test]
    fn f10_reads_each_button_and_a_trigger_pulled_halfway() {
        assert_eq!(held(&pad(0)), 0);
        assert_eq!(held(&pad(A | Y | VIEW)), 1 | 1 << 3 | 1 << 15);
        assert_eq!(held(&pulled(0.49, 0.5)), 1 << R2);
        assert_eq!(held(&pulled(1.0, 0.1)), 1 << L2);
    }

    #[test]
    fn nothing_chosen_or_nonsense_changes_nothing_and_looks_nothing_up() {
        let _alone = alone();
        let mut remap = Remap::default();
        let full = PadState { buttons: 0x3fff, left_trigger: 0.04, right_trigger: 0.7, left_x: 0.2, ..Default::default() };
        for value in [None, Some(0.0), Some(-3.0), Some(17.0), Some(1e9), Some(f32::NAN), Some(f32::INFINITY)] {
            for option in OPTIONS {
                options::set(option, value);
            }
            assert_eq!(remap.apply(&full, Some(full), false, || unreachable!(), &wanted(|| unreachable!())), Some(full), "{value:?}");
        }
        alone_again();
    }

    fn alone_again() {
        for set in Set::ALL {
            for &option in set.options() {
                options::set(option, None);
            }
        }
    }

    #[test]
    fn each_seat_has_its_own_buttons_and_follows_on_foot_until_one_is_chosen() {
        let _alone = alone();
        // Before any set has its own: on-foot remaps everywhere, seat never asked.
        give(0, 3.0);
        let mut remap = Remap::default();
        assert_eq!(remap.apply(&pad(A), Some(pad(A)), false, || true, &wanted(|| unreachable!())).unwrap().buttons, X);
        assert_eq!(remap.play(pad(0)), pad(0));
        // Driving has its own: the handbrake (Cross's) on Square, Circle's on
        // Cross. On foot Cross still presses Square; boats still follow on foot.
        options::set(Set::Drive.options()[2], Some(1.0));
        options::set(Set::Drive.options()[0], Some(2.0));
        assert_eq!(remap.play_in(Set::Drive, pad(X)).buttons, A);
        assert_eq!(remap.play_in(Set::Drive, pad(0)), pad(0));
        assert_eq!(remap.play_in(Set::Drive, pad(A)).buttons, B);
        assert_eq!(remap.play_in(Set::Drive, pad(0)), pad(0));
        assert_eq!(remap.play_in(Set::Foot, pad(X)).buttons, X);
        assert_eq!(remap.play_in(Set::Foot, pad(0)), pad(0));
        assert_eq!(remap.play_in(Set::Boat, pad(A)).buttons, X);
        assert_eq!(remap.play_in(Set::Boat, pad(0)), pad(0));
        // A button held while the seat changes keeps what it pressed.
        assert_eq!(remap.play_in(Set::Foot, pad(A)).buttons, X);
        assert_eq!(remap.play_in(Set::Drive, pad(A)).buttons, X);
        assert_eq!(remap.play_in(Set::Drive, pad(0)), pad(0));
        assert_eq!(remap.play_in(Set::Drive, pad(A)).buttons, B);
        alone_again();
        // The seats' sets.
        use crate::vehicle::Seat;
        assert_eq!(Set::ALL.map(|set| set.options()[0]), [
            ControllerOption::RemapCross, ControllerOption::RemapDriveCross, ControllerOption::RemapBoatCross,
            ControllerOption::RemapFlyCross, ControllerOption::RemapDroneCross,
        ]);
        for (seat, set) in [(Seat::None, Set::Foot), (Seat::Passenger, Set::Foot), (Seat::Driver, Set::Drive),
            (Seat::BoatDriver, Set::Boat), (Seat::AircraftPilot, Set::Fly), (Seat::DronePilot, Set::Drone)] {
            assert_eq!(Set::of_seat(seat), set);
        }
    }

    #[test]
    fn every_button_can_be_every_other() {
        let _alone = alone();
        for (from, &(buttons, l2, r2)) in BUTTONS.iter().enumerate() {
            for (to, &(expected, to_l2, to_r2)) in BUTTONS.iter().enumerate() {
                alone_again();
                give(from, to as f32 + 1.0);
                let pull = |on: bool| if on { 1.0 } else { 0.0 };
                let real = PadState { buttons, left_trigger: pull(l2), right_trigger: pull(r2), left_y: -0.5, ..Default::default() };
                let want = PadState { buttons: expected, left_trigger: pull(to_l2), right_trigger: pull(to_r2), left_y: -0.5, ..Default::default() };
                let mut remap = Remap::default();
                assert_eq!(remap.play(real), want, "{} to {}", NAMES[from], NAMES[to]);
                assert_eq!(remap.play(pad(0)), pad(0));
            }
        }
        alone_again();
    }

    #[test]
    fn two_buttons_swap_and_two_can_press_the_same() {
        let _alone = alone();
        give(0, 2.0);
        give(1, 1.0);
        let mut remap = Remap::default();
        assert_eq!(remap.play(pad(A)).buttons, B);
        assert_eq!(remap.play(pad(A | B)).buttons, A | B);
        assert_eq!(remap.play(pad(B)).buttons, A);
        // Square as well presses cross: it stays down until both are up.
        give(2, 1.0);
        assert_eq!(remap.play(pad(B | X)).buttons, A);
        assert_eq!(remap.play(pad(X)).buttons, A);
        assert_eq!(remap.play(pad(0)).buttons, 0);
        alone_again();
    }

    #[test]
    fn triggers_keep_their_travel_and_press_buttons_once() {
        let _alone = alone();
        // L2 and R2 swapped.
        give(L2, 8.0);
        give(R2, 7.0);
        let mut remap = Remap::default();
        assert_eq!(remap.play(pulled(0.3, 0.9)), pulled(0.9, 0.3));
        // R2 as square: no chatter about the middle.
        alone_again();
        give(R2, 3.0);
        let mut remap = Remap::default();
        let seen = [0.1, 0.45, 0.55, 0.45, 0.35, 0.25, 0.45, 0.6, 0.0].map(|r| remap.play(pulled(0.0, r)));
        assert_eq!(seen.map(|p| p.buttons), [0, 0, X, X, X, 0, 0, X, 0]);
        assert!(seen.iter().all(|p| p.right_trigger == 0.0));
        alone_again();
    }

    #[test]
    fn a_hold_keeps_its_press_into_the_games_menus_and_back() {
        let _alone = alone();
        give(1, 15.0); // Circle is Options.
        let mut remap = Remap::default();
        assert_eq!(remap.play(pad(B)).buttons, MENU);
        // The pause menu opened by it: no circle out of nowhere, no stuck press.
        assert_eq!(remap.title_menu(pad(B)).buttons, MENU);
        assert_eq!(remap.title_menu(pad(0)).buttons, 0);
        // There circle is circle, also while the menu closes with it held.
        assert_eq!(remap.title_menu(pad(B)).buttons, B);
        assert_eq!(remap.play(pad(B)).buttons, B);
        assert_eq!(remap.play(pad(0)).buttons, 0);
        assert_eq!(remap.play(pad(B)).buttons, MENU);
        alone_again();
    }

    #[test]
    fn a_hold_through_f10_does_nothing_until_it_is_let_go() {
        let _alone = alone();
        give(0, 3.0); // Cross is square.
        let mut remap = Remap::default();
        assert_eq!(remap.play(pad(A | Y)).buttons, X | Y);
        remap.f10(pad(A | Y));
        assert_eq!(remap.play(pad(A | Y)).buttons, Y, "only the remapped one waits");
        assert_eq!(remap.play(pad(0)).buttons, 0);
        assert_eq!(remap.play(pad(A)).buttons, X);
        // Pressed in F10 and held while it closes.
        remap.play(pad(0));
        remap.f10(pad(0));
        remap.f10(pad(A));
        assert_eq!(remap.play(pad(A)).buttons, 0);
        assert_eq!(remap.play(pad(0)).buttons, 0);
        // The chord that closes it, stripped from what the title gets, also
        // after one of the two is up.
        give(14, 1.0);
        give(15, 2.0);
        remap.f10(pad(VIEW | MENU));
        assert_eq!(remap.apply(&pad(VIEW | MENU), Some(pad(0)), false, || true, &chosen()), Some(pad(0)));
        assert_eq!(remap.play(pad(MENU)).buttons, 0);
        assert_eq!(remap.play(pad(0)).buttons, 0);
        assert_eq!(remap.play(pad(MENU)).buttons, A);
        alone_again();
    }

    #[test]
    fn a_change_while_a_button_is_held_waits_for_the_next_press() {
        let _alone = alone();
        let mut remap = Remap::default();
        assert_eq!(remap.play(pad(LEFT_SHOULDER)).buttons, LEFT_SHOULDER);
        give(4, 1.0);
        assert_eq!(remap.play(pad(LEFT_SHOULDER)).buttons, LEFT_SHOULDER);
        remap.play(pad(0));
        assert_eq!(remap.play(pad(LEFT_SHOULDER)).buttons, A);
        options::set(OPTIONS[4], None);
        assert_eq!(remap.play(pad(LEFT_SHOULDER)).buttons, A);
        assert_eq!(remap.play(pad(0)).buttons, 0);
        assert_eq!(remap.play(pad(LEFT_SHOULDER)).buttons, LEFT_SHOULDER);
        alone_again();
    }

    #[test]
    fn a_lost_pad_lets_go_and_a_short_hold_up_changes_nothing() {
        let _alone = alone();
        give(0, 3.0);
        give(L2, 8.0);
        let mut remap = Remap::default();
        let held = PadState { buttons: A, left_trigger: 1.0, ..Default::default() };
        let seen = PadState { buttons: X, right_trigger: 1.0, ..Default::default() };
        assert_eq!(remap.play(held), seen);
        // Pipelines compile: no input for a moment, then the same hold.
        assert_eq!(remap.apply(&held, None, false, || unreachable!(), &chosen()), None);
        assert_eq!(remap.play(held), seen);
        // Disconnected, and back with the buttons down: a new press.
        assert_eq!(remap.play(pad(0)), pad(0));
        assert_eq!(remap.play(held), seen);
        assert_eq!(remap.play(pad(0)), pad(0));
        alone_again();
    }

    #[test]
    fn a_hold_on_one_pad_is_not_anothers() {
        let _alone = alone();
        give(0, 3.0); // Cross is square.
        let mut remaps = PadRemaps::default();
        let mut poll = |first: u32, hid: Option<(u64, u32)>, taken, menu| {
            let mut pads = [None; PADS];
            pads[0] = Some(pad(first));
            let mut hid = hid.map(|(id, buttons)| (id, pad(buttons)));
            let changed = remaps.apply(&chosen(), &mut pads, &mut hid, taken, menu, || true);
            (pads[0].unwrap().buttons, hid.map(|(_, pad)| pad.buttons), changed)
        };
        assert_eq!(poll(0, Some((1, 0)), Some(0), false), (0, Some(0), false));
        // F10 closes with the first pad's cross held: that one waits, the
        // other's presses.
        poll(A, Some((1, 0)), None, true);
        assert_eq!(poll(A, Some((1, A)), Some(0), false), (0, Some(X), true));
        // Another pad over HID has no part in what the last one held.
        assert_eq!(poll(0, Some((1, A)), Some(A), false), (0, Some(0), true));
        assert_eq!(poll(0, Some((2, A)), Some(0), false), (0, Some(X), true));
        // No input for the title: what the pads hold is left as it is.
        assert_eq!(poll(A, Some((2, A)), None, false), (A, Some(A), false));
        alone_again();
    }

    /// The whole way from a pad to the title's reading, with settings.ini as the
    /// launcher and F10 write it.
    #[test]
    fn the_file_remaps_gameplay_and_never_the_way_to_f10() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        use super::super::{AutoHid, Hub, KeyState, PAD, Rumbler, Source, Value};
        use crate::settings;

        struct Held(Arc<AtomicU32>);
        /// No pad is connected.
        const GONE: u32 = u32::MAX;
        impl Source for Held {
            fn pad(&mut self, slot: usize) -> Option<(PadState, u32)> {
                let buttons = self.0.load(Ordering::Relaxed);
                (slot == 1 && buttons != GONE).then_some((pad(buttons), 5))
            }
            fn keys(&mut self) -> Vec<KeyState> {
                Vec::new()
            }
            fn rumbler(&self) -> Rumbler {
                Box::new(|_, _| {})
            }
        }

        // The settings are the process's: a child of its own.
        const CHILD: &str = "LARP_TEST_REMAP";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .env("LARP_DUALSENSE", "0")
                .env("LARP_MNK", "0")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && stdout.contains("1 passed;"), "{stdout}{stderr}");
            return;
        }

        let path = std::env::temp_dir().join(format!("larp-remap-{}.ini", std::process::id()));
        let file = "[controller]\ncontroller_remap_options = cross / A\ncontroller_remap_touchpad_click = circle / B\n\
                    controller_remap_square = options / Menu\ncontroller_remap_l1 = nonsense\ncontroller_remap_r1 = 99\n";
        std::fs::write(&path, file).unwrap();
        settings::load(path.clone());
        let held = Arc::new(AtomicU32::new(0));
        let hub = Hub::new(Box::new(Held(held.clone())));
        let (mut auto, mut reports) = (AutoHid::default(), Vec::new());
        let mut read = |buttons: u32, gameplay: fn() -> bool| {
            held.store(buttons, Ordering::Relaxed);
            hub.poll_with_gameplay(&mut auto, &mut reports, gameplay);
            match &hub.state().slots[PAD].history.back().unwrap().value {
                Value::Pad(pad) => pad.buttons,
                Value::Keys(_) => unreachable!(),
            }
        };
        let (play, menus): (fn() -> bool, fn() -> bool) = (|| true, || false);
        assert_eq!(read(MENU, play), A);
        assert_eq!(read(X, play), MENU);
        assert_eq!(read(LEFT_SHOULDER, play), LEFT_SHOULDER, "a bad value is no choice");
        assert_eq!(read(super::super::RIGHT_SHOULDER, play), super::super::RIGHT_SHOULDER);
        read(0, play);
        assert_eq!(read(MENU, menus), MENU, "the title's menus");
        read(0, play);
        // Gone while held, and back.
        assert_eq!(read(MENU, play), A);
        assert_eq!(read(GONE, play), 0);
        assert_eq!(read(MENU, play), A);
        assert_eq!(read(0, play), 0);
        // What the remapped buttons press together is not the way to F10.
        give(0, 15.0);
        give(1, 16.0);
        assert_eq!(read(A | B, play), VIEW | MENU);
        assert!(!super::super::f10_open());
        read(0, play);
        // The real ones are.
        assert_eq!(read(VIEW | MENU, play), 0);
        assert!(super::super::f10_open());
        assert_eq!(read(VIEW, play), 0);
        assert_eq!(read(0, play), 0);
        // The press that closes it is still F10's.
        assert_eq!(read(VIEW | MENU, play), 0);
        assert_eq!(read(VIEW | MENU, play), 0);
        assert_eq!(read(VIEW, play), 0, "let go one by one");
        assert_eq!(read(0, play), 0);
        assert!(!super::super::f10_open());
        assert_eq!(read(VIEW, play), B);
        std::fs::remove_file(path).unwrap();
    }
}
