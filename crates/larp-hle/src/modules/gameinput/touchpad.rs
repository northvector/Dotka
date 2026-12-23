//! Capacitive touchpad decoding and gesture handling for PlayStation pads
//! (DualSense / DualSense Edge over USB `0x01` and Bluetooth `0x31`, and
//! DualShock 4 over USB `0x01` and Bluetooth `0x11`).
//!
//! Report layouts follow Linux's `drivers/hid/hid-playstation.c`:
//! - DualSense USB `0x01`: 2 touch points at bytes `33..41` (`1920 x 1080`).
//! - DualSense Bluetooth `0x31`: 2 touch points at bytes `34..42` (`1920 x 1080`).
//! - DualShock 4 USB `0x01`: count at byte `33` (up to 3), 9-byte packets from `34` (`1920 x 943`).
//! - DualShock 4 Bluetooth `0x11`: count at byte `35` (up to 4), 9-byte packets from `36` (`1920 x 943`).
//!
//! Configured by `LARP_DS_TOUCHPAD`:
//! - `0` / `off`: disable capacitive touchpad features (physical click stays `VIEW`).
//! - `map`: world-map 1-finger pan and 2-finger pinch-zoom only.
//! - `swipes`: the gameplay D-pad swipes only.
//! - `on` / `1` / `auto` (default): world-map pan/pinch-zoom plus gameplay 4-direction D-pad swipes.
//! - `split`: everything in `on`, plus clicking the right half of the touchpad sends `MENU` while
//!   clicking the left half (or clicking without touch) sends `VIEW`.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use larp_game::settings::ControllerOption;

use super::playstation::Sony;
use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y, options,
};

/// The pad's buttons in the menu's order: their bits, then L2 and R2.
const BUTTONS: [(u32, bool, bool); 16] = [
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

/// Touchpad surface dimensions in raw HID counts (`hid-playstation.c`).
pub(super) const DS_WIDTH: u16 = 1920;
pub(super) const DS_HEIGHT: u16 = 1080;
pub(super) const DS4_WIDTH: u16 = 1920;
pub(super) const DS4_HEIGHT: u16 = 943;

/// Virtual D-pad pulse length emitted for a gameplay swipe: long enough to
/// register at 30 fps (33 ms) across 8 ms polls, short enough to stay a tap.
pub(super) const PULSE_DURATION: Duration = Duration::from_millis(80);

/// Minimum normalized travel before 1-finger map pan starts (~0.6 mm on DualSense).
const PAN_DEADZONE: f32 = 0.012;
/// Scales touchpad normalized travel onto map viewport drag delta.
const MAP_PAN_SCALE: f32 = 1.0;

/// Minimum normalized spread/pinch change before 2-finger map zoom starts (~1.3 mm).
const PINCH_DEADZONE: f32 = 0.025;
/// `WM_MOUSEWHEEL` units (120 = 1 notch) per full touchpad width of pinch change.
const PINCH_WHEEL_SCALE: f32 = 1100.0;
/// Minimum accumulated wheel delta before dispatching a zoom step.
const PINCH_WHEEL_MIN_STEP: i32 = 15;

/// Gameplay swipe thresholds tuned to reject accidental thumb brushes near sticks.
const SWIPE_MIN_X: f32 = 0.28;
const SWIPE_MIN_Y: f32 = 0.32;
const SWIPE_AXIS_RATIO: f32 = 1.6;
const SWIPE_MAX_DURATION: Duration = Duration::from_millis(450);
const SWIPE_COOLDOWN: Duration = Duration::from_millis(150);
/// How long the finger stays after a swipe to hold its second button.
const SWIPE_HOLD: Duration = Duration::from_millis(300);
/// A held button is let go when no report says for so long that the finger is
/// still there.
pub(super) const HOLD_DURATION: Duration = Duration::from_millis(250);

/// The swipes' options: what each presses, and what it holds down.
const SWIPES: [(u32, ControllerOption, ControllerOption); 4] = [
    (UP, ControllerOption::SwipeUp, ControllerOption::SwipeHoldUp),
    (DOWN, ControllerOption::SwipeDown, ControllerOption::SwipeHoldDown),
    (LEFT, ControllerOption::SwipeLeft, ControllerOption::SwipeHoldLeft),
    (RIGHT, ControllerOption::SwipeRight, ControllerOption::SwipeHoldRight),
];

/// L2 and R2 among the buttons a swipe presses.
const PULL_L2: u32 = 1 << 30;
const PULL_R2: u32 = 1 << 31;

/// The buttons of a choice: 1 to 16 in the menu's order, 0 none; `None` for
/// what is not one.
fn buttons_of(choice: f32) -> Option<u32> {
    let at = (0.0..=BUTTONS.len() as f32).contains(&choice).then(|| choice.round() as usize)?;
    Some(at.checked_sub(1).map_or(0, |at| {
        let (buttons, l2, r2) = BUTTONS[at];
        buttons | if l2 { PULL_L2 } else { 0 } | if r2 { PULL_R2 } else { 0 }
    }))
}

/// What a swipe in `direction` presses, and what it holds down if the finger
/// stays: its D-pad button and nothing unless chosen, and outside gameplay.
fn actions(direction: u32, gameplay: bool) -> (u32, u32) {
    let Some(&(_, press, hold)) = SWIPES.iter().find(|s| s.0 == direction && gameplay) else {
        return (direction, 0);
    };
    let chosen = |option| options::chosen(option).and_then(buttons_of);
    (chosen(press).unwrap_or(direction), chosen(hold).unwrap_or(0))
}

/// Adds a swipe's buttons to the pad's.
pub(super) fn press(state: &mut PadState, buttons: u32) {
    state.buttons |= buttons & !(PULL_L2 | PULL_R2);
    if buttons & PULL_L2 != 0 {
        state.left_trigger = 1.0;
    }
    if buttons & PULL_R2 != 0 {
        state.right_trigger = 1.0;
    }
}

/// Capacitive touchpad behavior (`LARP_DS_TOUCHPAD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TouchpadMode {
    Off,
    MapOnly,
    SwipesOnly,
    Full,
    Split,
}

impl TouchpadMode {
    pub(super) fn map_enabled(self) -> bool {
        !matches!(self, Self::Off | Self::SwipesOnly)
    }

    pub(super) fn swipes_enabled(self) -> bool {
        matches!(self, Self::SwipesOnly | Self::Full | Self::Split)
    }

    pub(super) fn split_click(self) -> bool {
        matches!(self, Self::Split)
    }
}

pub(super) fn parse_mode(raw: Option<&str>) -> TouchpadMode {
    let Some(val) = raw.map(str::trim).filter(|val| !val.is_empty()) else {
        return TouchpadMode::Full;
    };
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return TouchpadMode::Off;
    }
    if val.eq_ignore_ascii_case("map") {
        return TouchpadMode::MapOnly;
    }
    if val.eq_ignore_ascii_case("swipes") {
        return TouchpadMode::SwipesOnly;
    }
    if val.eq_ignore_ascii_case("split") {
        return TouchpadMode::Split;
    }
    TouchpadMode::Full
}

pub(super) fn mode() -> TouchpadMode {
    match super::options::chosen(larp_game::settings::ControllerOption::Touchpad) {
        Some(0.0) => return TouchpadMode::Off,
        Some(1.0) => return TouchpadMode::MapOnly,
        Some(3.0) => return TouchpadMode::SwipesOnly,
        Some(_) => return TouchpadMode::Full,
        None => {}
    }
    static MODE: LazyLock<TouchpadMode> =
        LazyLock::new(|| parse_mode(std::env::var("LARP_DS_TOUCHPAD").ok().as_deref()));
    *MODE
}

/// The menu's Touchpad Sensitivity: 1 unless chosen.
fn speed() -> f32 {
    super::options::chosen(larp_game::settings::ControllerOption::TouchSpeed).map_or(1.0, |v| v.clamp(0.1, 5.0))
}

/// How much of the usual way a swipe has to go: less when more sensitive, but
/// never so little that a resting thumb does it.
fn swipe_share(speed: f32) -> f32 {
    (1.0 / speed).clamp(0.5, 1.6)
}

/// One active capacitive finger contact decoded from a 4-byte Sony touch point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TouchPoint {
    pub id: u8,
    pub x: u16,
    pub y: u16,
}

/// One touchpad sample containing up to two simultaneous finger contacts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TouchFrame {
    pub width: u16,
    pub height: u16,
    pub points: [Option<TouchPoint>; 2],
}

impl TouchFrame {
    fn first_active(&self) -> Option<TouchPoint> {
        self.points[0].or(self.points[1])
    }

    fn active_pair(&self) -> (Option<TouchPoint>, Option<TouchPoint>) {
        match self.points {
            [Some(a), Some(b)] => (Some(a), Some(b)),
            [Some(a), None] | [None, Some(a)] => (Some(a), None),
            [None, None] => (None, None),
        }
    }
}

/// Stack-allocated batch of touch frames from a single HID input report
/// (1 frame on DualSense, up to 3 on DualShock 4 USB, up to 4 on DualShock 4 BT).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TouchPackets {
    frames: [TouchFrame; 4],
    len: usize,
}

impl TouchPackets {
    pub(super) fn as_slice(&self) -> &[TouchFrame] {
        &self.frames[..self.len]
    }

    fn push(&mut self, frame: TouchFrame) {
        if self.len < self.frames.len() {
            self.frames[self.len] = frame;
            self.len += 1;
        }
    }
}

fn decode_point(raw: &[u8], width: u16, height: u16) -> Option<TouchPoint> {
    if raw.len() < 4 || raw[0] & 0x80 != 0 {
        return None;
    }
    let id = raw[0] & 0x7F;
    let x = (u16::from(raw[1]) | (u16::from(raw[2] & 0x0F) << 8)).min(width.saturating_sub(1));
    let y = (u16::from(raw[2] >> 4) | (u16::from(raw[3]) << 4)).min(height.saturating_sub(1));
    Some(TouchPoint { id, x, y })
}

fn decode_pair(raw: &[u8], width: u16, height: u16) -> TouchFrame {
    TouchFrame {
        width,
        height,
        points: [
            decode_point(&raw[0..4], width, height),
            decode_point(&raw[4..8], width, height),
        ],
    }
}

/// Decodes capacitive touchpad frames from a Sony HID input report.
/// Returns an empty batch for short Bluetooth reports or truncated buffers.
pub(super) fn parse_report(pad: Sony, report: &[u8], bluetooth: bool) -> TouchPackets {
    let mut out = TouchPackets::default();
    let Some(&report_id) = report.first() else {
        return out;
    };
    match (pad, report_id, bluetooth) {
        (Sony::DualSense, 0x01, false) if report.len() >= 41 => {
            out.push(decode_pair(&report[33..41], DS_WIDTH, DS_HEIGHT));
        }
        (Sony::DualSense, 0x31, true) if report.len() >= 42 => {
            out.push(decode_pair(&report[34..42], DS_WIDTH, DS_HEIGHT));
        }
        (Sony::DualShock4, 0x01, _) if report.len() >= 43 => {
            let count = usize::from(report[33]).min(3);
            if count == 0 {
                // Full DS4 report with zero touch packets: emit an explicit empty
                // frame so `last_frame` and active gesture state reset cleanly.
                out.push(TouchFrame {
                    width: DS4_WIDTH,
                    height: DS4_HEIGHT,
                    points: [None, None],
                });
            } else {
                for i in 0..count {
                    let off = 34 + i * 9;
                    if off + 9 <= report.len() {
                        // Byte `off` is the DS4 touch packet timestamp; points follow at +1..+9.
                        out.push(decode_pair(&report[off + 1..off + 9], DS4_WIDTH, DS4_HEIGHT));
                    }
                }
            }
        }
        (Sony::DualShock4, 0x11, _) if report.len() >= 45 => {
            let count = usize::from(report[35]).min(4);
            if count == 0 {
                out.push(TouchFrame {
                    width: DS4_WIDTH,
                    height: DS4_HEIGHT,
                    points: [None, None],
                });
            } else {
                for i in 0..count {
                    let off = 36 + i * 9;
                    if off + 9 <= report.len() {
                        out.push(decode_pair(&report[off + 1..off + 9], DS4_WIDTH, DS4_HEIGHT));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Actions produced by one HID report's touchpad update.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct TouchOutput {
    /// World-map pan delta in normalized screen coordinates (`[dnx, dny]`).
    pub map_pan: [f32; 2],
    /// World-map zoom delta in `WM_MOUSEWHEEL` units (120 = 1 notch).
    pub map_zoom: i32,
    /// The buttons a gameplay swipe presses for a moment (for [`press`]), if any.
    pub pulse_buttons: u32,
    /// The buttons held down for a finger that stayed after its swipe.
    pub held_buttons: u32,
    /// True when the current context invalidated any active swipe pulse.
    pub clear_pulse: bool,
    /// True when `TouchpadMode::Split` maps the current physical touchpad click to `MENU`.
    pub click_as_menu: bool,
}

#[derive(Clone, Copy, Debug)]
struct PanState {
    id: u8,
    start_x: u16,
    start_y: u16,
    last_x: u16,
    last_y: u16,
    engaged: bool,
}

#[derive(Clone, Copy, Debug)]
struct PinchState {
    ids: (u8, u8),
    start_dist: f32,
    last_dist: f32,
    wheel_accum: f32,
    engaged: bool,
}

impl PinchState {
    fn matches(&self, a: u8, b: u8) -> bool {
        self.ids == (a, b) || self.ids == (b, a)
    }
}

#[derive(Clone, Copy, Debug)]
struct SwipeState {
    id: u8,
    start_x: u16,
    start_y: u16,
    started_at: Instant,
    consumed: bool,
    stay: Option<Stay>,
}

/// A swipe that holds a button if its finger stays.
#[derive(Clone, Copy, Debug)]
struct Stay {
    since: Instant,
    /// What it presses if the finger goes before it holds.
    short: u32,
    hold: u32,
    holding: bool,
}

/// Per-controller capacitive touchpad gesture and map-navigation state machine.
#[derive(Debug, Default)]
pub(super) struct TouchpadTracker {
    last_map_open: bool,
    last_clicked: bool,
    locked_click_right: bool,
    suppress_until_lift: bool,
    was_multitouch: bool,
    last_frame: Option<TouchFrame>,
    pan: Option<PanState>,
    pinch: Option<PinchState>,
    swipe: Option<SwipeState>,
    cooldown_until: Option<Instant>,
    /// A held button is to be let go with the next report.
    let_go: bool,
    /// The sensitivity; `None` is the menu's.
    speed: Option<f32>,
}

impl TouchpadTracker {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Forgets the swipe, and what it held down.
    fn end_swipe(&mut self) {
        self.let_go |= self.swipe.take().and_then(|s| s.stay).is_some_and(|stay| stay.holding);
    }

    /// `gameplay` is asked when a swipe is done, for what it presses.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn update_with(
        &mut self,
        mode: TouchpadMode,
        packets: &TouchPackets,
        touchpad_clicked: bool,
        map_open: bool,
        settings_open: bool,
        now: Instant,
        gameplay: impl Fn() -> bool,
    ) -> TouchOutput {
        let mut out = self.gestures(mode, packets, touchpad_clicked, map_open, settings_open, now, &gameplay);
        if std::mem::take(&mut self.let_go) {
            out.clear_pulse = true;
        }
        out
    }

    #[cfg(test)]
    pub(super) fn update(
        &mut self,
        mode: TouchpadMode,
        packets: &TouchPackets,
        touchpad_clicked: bool,
        map_open: bool,
        settings_open: bool,
        now: Instant,
    ) -> TouchOutput {
        self.update_with(mode, packets, touchpad_clicked, map_open, settings_open, now, || true)
    }

    #[expect(clippy::too_many_arguments)]
    fn gestures(
        &mut self,
        mode: TouchpadMode,
        packets: &TouchPackets,
        touchpad_clicked: bool,
        map_open: bool,
        settings_open: bool,
        now: Instant,
        gameplay: &dyn Fn() -> bool,
    ) -> TouchOutput {
        let mut out = TouchOutput::default();
        if mode == TouchpadMode::Off {
            return out;
        }
        if settings_open {
            self.pan = None;
            self.pinch = None;
            self.end_swipe();
            self.locked_click_right = false;
            self.last_clicked = touchpad_clicked;
            self.last_map_open = map_open;
            self.suppress_until_lift = true;
            out.clear_pulse = true;
            return out;
        }

        if map_open != self.last_map_open {
            self.last_map_open = map_open;
            self.pan = None;
            self.pinch = None;
            self.end_swipe();
            self.suppress_until_lift = true;
            out.clear_pulse = true;
        }

        if let Some(last) = packets.as_slice().last() {
            self.last_frame = Some(*last);
        }

        // Latch left/right half on physical click press so lifting a finger
        // slightly before releasing the switch never flips VIEW <-> MENU.
        if mode.split_click() {
            if touchpad_clicked && !self.last_clicked {
                self.locked_click_right = self
                    .last_frame
                    .and_then(|f| f.first_active().map(|pt| pt.x >= f.width / 2))
                    .unwrap_or(false);
            } else if !touchpad_clicked {
                self.locked_click_right = false;
            }
            out.click_as_menu = touchpad_clicked && self.locked_click_right;
        } else {
            self.locked_click_right = false;
        }
        self.last_clicked = touchpad_clicked;

        if touchpad_clicked {
            self.pan = None;
            self.pinch = None;
            self.end_swipe();
            self.suppress_until_lift = true;
            return out;
        }

        for &frame in packets.as_slice() {
            let (first, second) = frame.active_pair();
            let Some(p0) = first else {
                // All fingers lifted: re-arm gestures for the next touch.
                self.pan = None;
                self.pinch = None;
                if let Some(stay) = self.swipe.and_then(|s| s.stay).filter(|stay| !stay.holding) {
                    out.pulse_buttons |= stay.short;
                }
                self.end_swipe();
                self.suppress_until_lift = false;
                self.was_multitouch = false;
                continue;
            };

            if self.suppress_until_lift {
                continue;
            }

            if map_open && mode.map_enabled() {
                self.end_swipe();
                if let Some(p1) = second {
                    self.pan = None;
                    self.handle_map_pinch(frame, p0, p1, &mut out);
                } else {
                    self.pinch = None;
                    self.handle_map_pan(frame, p0, &mut out);
                }
            } else if !map_open && mode.swipes_enabled() {
                self.pan = None;
                self.pinch = None;
                if second.is_some() {
                    self.was_multitouch = true;
                    self.end_swipe();
                } else if !self.was_multitouch {
                    self.handle_gameplay_swipe(frame, p0, now, gameplay, &mut out);
                }
            }
        }

        out
    }

    fn handle_map_pan(&mut self, frame: TouchFrame, pt: TouchPoint, out: &mut TouchOutput) {
        let speed = self.speed.unwrap_or_else(speed);
        let w = f32::from(frame.width.saturating_sub(1).max(1));
        let h = f32::from(frame.height.saturating_sub(1).max(1));
        match self.pan.as_mut() {
            Some(pan) if pan.id == pt.id => {
                if !pan.engaged {
                    let dx = (f32::from(pt.x) - f32::from(pan.start_x)) / w;
                    let dy = (f32::from(pt.y) - f32::from(pan.start_y)) / h;
                    if dx.hypot(dy) >= PAN_DEADZONE {
                        pan.engaged = true;
                        pan.last_x = pt.x;
                        pan.last_y = pt.y;
                        out.map_pan[0] += dx * MAP_PAN_SCALE * speed;
                        out.map_pan[1] += dy * MAP_PAN_SCALE * speed;
                    }
                } else {
                    let dx = (f32::from(pt.x) - f32::from(pan.last_x)) / w;
                    let dy = (f32::from(pt.y) - f32::from(pan.last_y)) / h;
                    pan.last_x = pt.x;
                    pan.last_y = pt.y;
                    out.map_pan[0] += dx * MAP_PAN_SCALE * speed;
                    out.map_pan[1] += dy * MAP_PAN_SCALE * speed;
                }
            }
            _ => {
                self.pan = Some(PanState {
                    id: pt.id,
                    start_x: pt.x,
                    start_y: pt.y,
                    last_x: pt.x,
                    last_y: pt.y,
                    engaged: false,
                });
            }
        }
    }

    fn handle_map_pinch(
        &mut self,
        frame: TouchFrame,
        p0: TouchPoint,
        p1: TouchPoint,
        out: &mut TouchOutput,
    ) {
        let speed = self.speed.unwrap_or_else(speed);
        let scale = f32::from(frame.width.saturating_sub(1).max(1));
        let dist = ((f32::from(p1.x) - f32::from(p0.x)) / scale)
            .hypot((f32::from(p1.y) - f32::from(p0.y)) / scale);
        match self.pinch.as_mut() {
            Some(pinch) if pinch.matches(p0.id, p1.id) => {
                if !pinch.engaged {
                    let delta = dist - pinch.start_dist;
                    if delta.abs() >= PINCH_DEADZONE {
                        pinch.engaged = true;
                        pinch.last_dist = dist;
                        pinch.wheel_accum += delta * PINCH_WHEEL_SCALE * speed;
                    }
                } else {
                    let delta = dist - pinch.last_dist;
                    pinch.last_dist = dist;
                    pinch.wheel_accum += delta * PINCH_WHEEL_SCALE * speed;
                }
                let emit = pinch.wheel_accum.trunc() as i32;
                if emit.abs() >= PINCH_WHEEL_MIN_STEP {
                    out.map_zoom = out.map_zoom.saturating_add(emit);
                    pinch.wheel_accum -= emit as f32;
                }
            }
            _ => {
                self.pinch = Some(PinchState {
                    ids: (p0.id, p1.id),
                    start_dist: dist,
                    last_dist: dist,
                    wheel_accum: 0.0,
                    engaged: false,
                });
            }
        }
    }

    fn handle_gameplay_swipe(
        &mut self,
        frame: TouchFrame,
        pt: TouchPoint,
        now: Instant,
        gameplay: &dyn Fn() -> bool,
        out: &mut TouchOutput,
    ) {
        let speed = self.speed.unwrap_or_else(speed);
        let w = f32::from(frame.width.saturating_sub(1).max(1));
        let h = f32::from(frame.height.saturating_sub(1).max(1));
        match self.swipe.as_mut() {
            Some(swipe) if swipe.id == pt.id => {
                if swipe.consumed {
                    if let Some(stay) = swipe.stay.as_mut()
                        && now.saturating_duration_since(stay.since) >= SWIPE_HOLD
                    {
                        stay.holding = true;
                        out.held_buttons = stay.hold;
                    }
                    return;
                }
                if now.saturating_duration_since(swipe.started_at) > SWIPE_MAX_DURATION {
                    swipe.consumed = true;
                    return;
                }
                if self.cooldown_until.is_some_and(|until| now < until) {
                    return;
                }
                let dx = (f32::from(pt.x) - f32::from(swipe.start_x)) / w;
                let dy = (f32::from(pt.y) - f32::from(swipe.start_y)) / h;
                let adx = dx.abs();
                let ady = dy.abs();
                let button = if adx >= SWIPE_MIN_X * swipe_share(speed) && adx >= ady * SWIPE_AXIS_RATIO {
                    if dx > 0.0 { RIGHT } else { LEFT }
                } else if ady >= SWIPE_MIN_Y * swipe_share(speed) && ady >= adx * SWIPE_AXIS_RATIO {
                    if dy < 0.0 { UP } else { DOWN }
                } else {
                    0
                };
                if button != 0 {
                    let (short, hold) = actions(button, gameplay());
                    if hold == 0 {
                        out.pulse_buttons |= short;
                    } else {
                        swipe.stay = Some(Stay { since: now, short, hold, holding: false });
                    }
                    swipe.consumed = true;
                    self.cooldown_until = Some(now + SWIPE_COOLDOWN);
                }
            }
            _ => {
                self.end_swipe();
                self.swipe = Some(SwipeState {
                    id: pt.id,
                    start_x: pt.x,
                    start_y: pt.y,
                    started_at: now,
                    consumed: false,
                    stay: None,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_point(active: bool, id: u8, x: u16, y: u16) -> [u8; 4] {
        [
            (if active { 0 } else { 0x80 }) | (id & 0x7F),
            (x & 0xFF) as u8,
            (((x >> 8) & 0x0F) as u8) | (((y & 0x0F) as u8) << 4),
            ((y >> 4) & 0xFF) as u8,
        ]
    }

    fn ds_usb_report(p0: Option<(u8, u16, u16)>, p1: Option<(u8, u16, u16)>) -> [u8; 64] {
        let mut r = [0u8; 64];
        r[0] = 0x01;
        r[33..37].copy_from_slice(&match p0 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r[37..41].copy_from_slice(&match p1 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r
    }

    fn ds_bt_report(p0: Option<(u8, u16, u16)>, p1: Option<(u8, u16, u16)>) -> [u8; 78] {
        let mut r = [0u8; 78];
        r[0] = 0x31;
        r[34..38].copy_from_slice(&match p0 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r[38..42].copy_from_slice(&match p1 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r
    }

    /// The swipes' choices are one for the process: these tests take turns.
    fn swipes() -> std::sync::MutexGuard<'static, ()> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn parse_mode_handles_all_values_and_defaults_to_full() {
        assert_eq!(parse_mode(None), TouchpadMode::Full);
        assert_eq!(parse_mode(Some("")), TouchpadMode::Full);
        assert_eq!(parse_mode(Some("auto")), TouchpadMode::Full);
        assert_eq!(parse_mode(Some("1")), TouchpadMode::Full);
        assert_eq!(parse_mode(Some(" 0 ")), TouchpadMode::Off);
        assert_eq!(parse_mode(Some("OFF")), TouchpadMode::Off);
        assert_eq!(parse_mode(Some("map")), TouchpadMode::MapOnly);
        assert_eq!(parse_mode(Some("Swipes")), TouchpadMode::SwipesOnly);
        assert_eq!(parse_mode(Some("Split")), TouchpadMode::Split);
    }

    #[test]
    fn parses_dualsense_usb_and_bluetooth_full_reports() {
        let usb = ds_usb_report(Some((7, 1234, 567)), Some((8, 1919, 1079)));
        let packets = parse_report(Sony::DualSense, &usb, false);
        assert_eq!(packets.as_slice().len(), 1);
        let f = packets.as_slice()[0];
        assert_eq!((f.width, f.height), (DS_WIDTH, DS_HEIGHT));
        assert_eq!(f.points[0], Some(TouchPoint { id: 7, x: 1234, y: 567 }));
        assert_eq!(f.points[1], Some(TouchPoint { id: 8, x: 1919, y: 1079 }));

        let bt = ds_bt_report(Some((3, 500, 200)), None);
        let packets_bt = parse_report(Sony::DualSense, &bt, true);
        assert_eq!(packets_bt.as_slice().len(), 1);
        assert_eq!(
            packets_bt.as_slice()[0].points,
            [Some(TouchPoint { id: 3, x: 500, y: 200 }), None]
        );

        // DualSense Bluetooth short 0x01 report carries no touch data.
        assert!(parse_report(Sony::DualSense, &[0x01; 10], true).as_slice().is_empty());
    }

    #[test]
    fn parses_dualshock4_usb_and_bt_multi_packet_reports() {
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[33] = 2; // 2 touch frames
        usb[35..39].copy_from_slice(&encode_point(true, 1, 100, 200));
        usb[39..43].copy_from_slice(&encode_point(false, 0, 0, 0));
        usb[44..48].copy_from_slice(&encode_point(true, 1, 400, 300));
        usb[48..52].copy_from_slice(&encode_point(true, 2, 1600, 942));

        let packets = parse_report(Sony::DualShock4, &usb, false);
        assert_eq!(packets.as_slice().len(), 2);
        assert_eq!(packets.as_slice()[0].points[0], Some(TouchPoint { id: 1, x: 100, y: 200 }));
        assert_eq!(packets.as_slice()[1].points[0], Some(TouchPoint { id: 1, x: 400, y: 300 }));
        assert_eq!(packets.as_slice()[1].points[1], Some(TouchPoint { id: 2, x: 1600, y: 942 }));

        let mut bt = [0u8; 78];
        bt[0] = 0x11;
        bt[35] = 1;
        bt[37..41].copy_from_slice(&encode_point(true, 5, 1919, 942));
        bt[41..45].copy_from_slice(&encode_point(false, 0, 0, 0));
        let packets_bt = parse_report(Sony::DualShock4, &bt, true);
        assert_eq!(packets_bt.as_slice().len(), 1);
        assert_eq!(packets_bt.as_slice()[0].points[0], Some(TouchPoint { id: 5, x: 1919, y: 942 }));

        // Full DS4 reports with count == 0 emit an explicit empty frame so cached
        // touch state resets; short 10-byte BT 0x01 reports still emit nothing.
        usb[33] = 0;
        assert_eq!(
            parse_report(Sony::DualShock4, &usb, false).as_slice(),
            &[TouchFrame {
                width: DS4_WIDTH,
                height: DS4_HEIGHT,
                points: [None, None],
            }]
        );
        bt[35] = 0;
        assert_eq!(
            parse_report(Sony::DualShock4, &bt, true).as_slice(),
            &[TouchFrame {
                width: DS4_WIDTH,
                height: DS4_HEIGHT,
                points: [None, None],
            }]
        );
        assert!(parse_report(Sony::DualShock4, &[0x01; 10], true).as_slice().is_empty());
    }

    #[test]
    fn ds4_zero_count_clears_stale_right_half_touch_before_split_click() {
        let _swipes = swipes();
        let t0 = Instant::now();

        let ds4_usb = |touch: Option<(u8, u16, u16)>| {
            let mut r = [0u8; 64];
            r[0] = 0x01;
            if let Some((id, x, y)) = touch {
                r[33] = 1;
                r[35..39].copy_from_slice(&encode_point(true, id, x, y));
                r[39..43].copy_from_slice(&encode_point(false, 0, 0, 0));
            }
            r
        };
        let ds4_bt = |touch: Option<(u8, u16, u16)>| {
            let mut r = [0u8; 78];
            r[0] = 0x11;
            if let Some((id, x, y)) = touch {
                r[35] = 1;
                r[37..41].copy_from_slice(&encode_point(true, id, x, y));
                r[41..45].copy_from_slice(&encode_point(false, 0, 0, 0));
            }
            r
        };

        for bluetooth in [false, true] {
            let mut tracker = TouchpadTracker::new();
            let parse = |touch: Option<(u8, u16, u16)>| {
                if bluetooth {
                    parse_report(Sony::DualShock4, &ds4_bt(touch), true)
                } else {
                    parse_report(Sony::DualShock4, &ds4_usb(touch), false)
                }
            };

            // Touch right half without clicking, then lift via a zero-count report.
            let right_touch = parse(Some((1, 1500, 450)));
            assert!(
                !tracker
                    .update(TouchpadMode::Split, &right_touch, false, false, false, t0)
                    .click_as_menu
            );
            let zero_count = parse(None);
            assert!(
                !tracker
                    .update(
                        TouchpadMode::Split,
                        &zero_count,
                        false,
                        false,
                        false,
                        t0 + Duration::from_millis(20),
                    )
                    .click_as_menu
            );

            // Subsequent physical click with no finger down must map to VIEW, not stale MENU.
            assert!(
                !tracker
                    .update(
                        TouchpadMode::Split,
                        &zero_count,
                        true,
                        false,
                        false,
                        t0 + Duration::from_millis(40),
                    )
                    .click_as_menu,
                "bluetooth={bluetooth}: no-touch click after DS4 zero-count lift must stay VIEW"
            );

            // Releasing and clicking with an active right-half finger still maps to MENU.
            tracker.update(
                TouchpadMode::Split,
                &zero_count,
                false,
                false,
                false,
                t0 + Duration::from_millis(60),
            );
            let right_touch2 = parse(Some((2, 1500, 450)));
            assert!(
                tracker
                    .update(
                        TouchpadMode::Split,
                        &right_touch2,
                        true,
                        false,
                        false,
                        t0 + Duration::from_millis(80),
                    )
                    .click_as_menu,
                "bluetooth={bluetooth}: active right-half click should map to MENU"
            );
        }
    }

    #[test]
    fn gameplay_swipes_emit_dpad_pulses_and_reject_brushes_or_slow_drags() {
        let _swipes = swipes();
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        let step = |tracker: &mut TouchpadTracker, p0, now| {
            let packets = parse_report(Sony::DualSense, &ds_usb_report(p0, None), false);
            tracker.update(TouchpadMode::Full, &packets, false, false, false, now)
        };

        // Small accidental brush (10% width) does not trigger.
        assert_eq!(step(&mut tracker, Some((1, 200, 500)), t0).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((1, 390, 510)), t0 + Duration::from_millis(50)).pulse_buttons,
            0
        );
        // Lift.
        assert_eq!(step(&mut tracker, None, t0 + Duration::from_millis(60)).pulse_buttons, 0);

        // Crisp swipe right triggers RIGHT once, then stays consumed until finger lifts.
        let t1 = t0 + Duration::from_millis(100);
        assert_eq!(step(&mut tracker, Some((2, 300, 500)), t1).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((2, 950, 520)), t1 + Duration::from_millis(60)).pulse_buttons,
            RIGHT
        );
        assert_eq!(
            step(&mut tracker, Some((2, 1600, 520)), t1 + Duration::from_millis(100)).pulse_buttons,
            0
        );
        assert_eq!(step(&mut tracker, None, t1 + Duration::from_millis(120)).pulse_buttons, 0);

        // Crisp swipe up after cooldown (Y decreases toward top edge -> UP).
        let t2 = t1 + Duration::from_millis(400);
        assert_eq!(step(&mut tracker, Some((3, 960, 800)), t2).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((3, 970, 350)), t2 + Duration::from_millis(70)).pulse_buttons,
            UP
        );
        assert_eq!(step(&mut tracker, None, t2 + Duration::from_millis(90)).pulse_buttons, 0);

        // Slow drag exceeding SWIPE_MAX_DURATION is rejected.
        let t3 = t2 + Duration::from_millis(400);
        assert_eq!(step(&mut tracker, Some((4, 1500, 500)), t3).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((4, 400, 500)), t3 + Duration::from_millis(600)).pulse_buttons,
            0
        );
    }

    /// A finger on the touchpad at (x, y), or none, after some milliseconds.
    type Step = (u64, Option<(u8, u16, u16)>);

    /// For the tests that choose actions: one at a time, with nothing chosen
    /// before and after.
    struct Alone(#[expect(dead_code)] std::sync::MutexGuard<'static, ()>);

    fn forget_choices() {
        for (_, press, hold) in SWIPES {
            options::set(press, None);
            options::set(hold, None);
        }
    }

    impl Drop for Alone {
        fn drop(&mut self) {
            forget_choices();
        }
    }

    fn alone() -> Alone {
        static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        forget_choices();
        Alone(guard)
    }

    /// What the pad has pressed after each step, and whether it let go.
    fn play(tracker: &mut TouchpadTracker, from: Instant, steps: &[Step], gameplay: bool) -> Vec<(u32, bool)> {
        steps
            .iter()
            .map(|&(at, finger)| {
                let packets = parse_report(Sony::DualSense, &ds_usb_report(finger, None), false);
                let now = from + Duration::from_millis(at);
                let out = tracker.update_with(TouchpadMode::Full, &packets, false, false, false, now, || gameplay);
                (if out.held_buttons != 0 { out.held_buttons } else { out.pulse_buttons }, out.clear_pulse)
            })
            .collect()
    }

    const FINGER: Option<(u8, u16, u16)> = Some((2, 1000, 500));
    const START: Step = (0, Some((2, 300, 500)));
    const SWIPED: Step = (60, FINGER);
    const A: u32 = super::super::A;

    #[test]
    fn a_swipe_presses_what_is_chosen_during_gameplay_only() {
        let _swipes = swipes();
        let _alone = alone();
        let swipe = |gameplay| {
            let seen = play(&mut TouchpadTracker::new(), Instant::now(), &[START, SWIPED, (90, None)], gameplay);
            (seen[0].0, seen[1].0, seen[2].0)
        };
        assert_eq!(swipe(true), (0, RIGHT, 0));
        for (i, (buttons, l2, r2)) in BUTTONS.into_iter().enumerate() {
            options::set(ControllerOption::SwipeRight, Some(i as f32 + 1.0));
            let mut pad = PadState::default();
            press(&mut pad, swipe(true).1);
            let pull = |on| if on { 1.0 } else { 0.0 };
            assert_eq!(pad, PadState { buttons, left_trigger: pull(l2), right_trigger: pull(r2), ..Default::default() });
            assert_eq!(swipe(false), (0, RIGHT, 0), "a menu keeps its D-pad");
        }
        options::set(ControllerOption::SwipeRight, Some(0.0));
        assert_eq!(swipe(true), (0, 0, 0));
        // What is no choice changes nothing.
        for bad in [-1.0, 17.0, 1e9, f32::NAN, f32::INFINITY] {
            options::set(ControllerOption::SwipeRight, Some(bad));
            options::set(ControllerOption::SwipeHoldRight, Some(bad));
            assert_eq!(swipe(true), (0, RIGHT, 0), "{bad}");
        }
    }

    #[test]
    fn a_finger_that_stays_holds_the_other_button() {
        let _swipes = swipes();
        let _alone = alone();
        options::set(ControllerOption::SwipeHoldRight, Some(1.0));
        let t = Instant::now();
        // Let go before it holds: the swipe alone, once, at the lift.
        let seen = play(&mut TouchpadTracker::new(), t, &[START, SWIPED, (200, FINGER), (250, None), (260, None)], true);
        assert_eq!(seen, [(0, false), (0, false), (0, false), (RIGHT, false), (0, false)]);
        // Stays: the other one alone, until the lift lets go of it.
        let steps = [START, SWIPED, (350, FINGER), (360, FINGER), (5000, FINGER), (5010, None), (5020, None)];
        let seen = play(&mut TouchpadTracker::new(), t, &steps, true);
        assert_eq!(seen, [(0, false), (0, false), (0, false), (A, false), (A, false), (0, true), (0, false)]);
        // In a menu there is no hold.
        let seen = play(&mut TouchpadTracker::new(), t, &steps[..4], false);
        assert_eq!(seen, [(0, false), (RIGHT, false), (0, false), (0, false)]);
    }

    #[test]
    fn a_held_swipe_is_let_go_by_whatever_ends_it() {
        let _swipes = swipes();
        let _alone = alone();
        options::set(ControllerOption::SwipeHoldRight, Some(1.0));
        let t = Instant::now();
        let one = parse_report(Sony::DualSense, &ds_usb_report(FINGER, None), false);
        let two = parse_report(Sony::DualSense, &ds_usb_report(FINGER, Some((3, 400, 400))), false);
        let held = || {
            let mut tracker = TouchpadTracker::new();
            assert_eq!(play(&mut tracker, t, &[START, SWIPED, (400, FINGER)], true)[2].0, A);
            tracker
        };
        let later = t + Duration::from_millis(410);
        let ended = |mut tracker: TouchpadTracker, packets: &TouchPackets, clicked, map, f10| {
            let out = tracker.update(TouchpadMode::Full, packets, clicked, map, f10, later);
            assert!(out.clear_pulse && out.held_buttons == 0 && out.pulse_buttons == 0);
            // The finger that is still there starts nothing.
            let out = tracker.update(TouchpadMode::Full, packets, false, map, false, later + Duration::from_secs(1));
            assert_eq!((out.held_buttons, out.pulse_buttons), (0, 0));
        };
        ended(held(), &one, true, false, false);
        ended(held(), &one, false, true, false);
        ended(held(), &one, false, false, true);
        ended(held(), &two, false, false, false);
        // A pad that went silent or away starts anew.
        let mut tracker = held();
        tracker.reset();
        assert_eq!(tracker.update(TouchpadMode::Full, &one, false, false, false, later), TouchOutput::default());
    }

    #[test]
    fn map_mode_pans_with_one_finger_and_pinch_zooms_with_two_fingers() {
        let _swipes = swipes();
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        // Enter map open with no fingers down.
        let empty = parse_report(Sony::DualSense, &ds_usb_report(None, None), false);
        tracker.update(TouchpadMode::MapOnly, &empty, false, true, false, t0);

        // 1-finger pan past deadzone emits normalized pan delta.
        let p_start = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 500, 500)), None), false);
        let out0 = tracker.update(TouchpadMode::MapOnly, &p_start, false, true, false, t0);
        assert_eq!(out0.map_pan, [0.0, 0.0]);

        let p_move = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 884, 608)), None), false);
        let out1 = tracker.update(TouchpadMode::MapOnly, &p_move, false, true, false, t0);
        assert!(out1.map_pan[0] > 0.19 && out1.map_pan[0] < 0.21);
        assert!(out1.map_pan[1] > 0.09 && out1.map_pan[1] < 0.11);
        assert_eq!(out1.pulse_buttons, 0);

        // 2-finger pinch spread zooms in (positive wheel delta); pinch close zooms out.
        let pinch0 = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 800, 540)), Some((2, 1120, 540))),
            false,
        );
        assert_eq!(tracker.update(TouchpadMode::MapOnly, &pinch0, false, true, false, t0).map_zoom, 0);

        let spread = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 400, 540)), Some((2, 1520, 540))),
            false,
        );
        let out_in = tracker.update(TouchpadMode::MapOnly, &spread, false, true, false, t0);
        assert!(out_in.map_zoom > 300, "spread should zoom in, got {}", out_in.map_zoom);

        let close = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 700, 540)), Some((2, 1220, 540))),
            false,
        );
        let out_out = tracker.update(TouchpadMode::MapOnly, &close, false, true, false, t0);
        assert!(out_out.map_zoom < -200, "pinch should zoom out, got {}", out_out.map_zoom);

        // Closing the map while fingers are still held suppresses accidental gameplay swipe until lift.
        let drag_after_close = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 1600, 540)), None),
            false,
        );
        let out_close = tracker.update(TouchpadMode::Full, &drag_after_close, false, false, false, t0);
        assert!(out_close.clear_pulse);
        assert_eq!(out_close.pulse_buttons, 0);
    }

    #[test]
    fn sensitivity_scales_the_map_and_shortens_swipes() {
        let _swipes = swipes();
        let t0 = Instant::now();
        let at = |points: [Option<(u8, u16, u16)>; 2]| parse_report(Sony::DualSense, &ds_usb_report(points[0], points[1]), false);
        let run = |speed, map, from, to| {
            let mut tracker = TouchpadTracker { speed: Some(speed), last_map_open: map, ..Default::default() };
            tracker.update(TouchpadMode::Full, &at(from), false, map, false, t0);
            tracker.update(TouchpadMode::Full, &at(to), false, map, false, t0 + Duration::from_millis(50))
        };
        let drag = |speed| run(speed, true, [Some((1, 500, 500)), None], [Some((1, 884, 500)), None]).map_pan[0];
        assert!((drag(3.0) / drag(1.0) - 3.0).abs() < 0.01 && (drag(0.3) / drag(1.0) - 0.3).abs() < 0.01);
        let spread = |speed| {
            run(speed, true, [Some((1, 800, 540)), Some((2, 1120, 540))], [Some((1, 600, 540)), Some((2, 1320, 540))]).map_zoom
        };
        assert!(spread(2.4) > 2 * spread(1.0) && spread(0.45) * 2 < spread(1.0) && spread(0.45) > 0);
        // A fifth of the pad is a swipe only when more sensitive; a tenth never is.
        let swipe = |speed, to| run(speed, false, [Some((1, 500, 500)), None], [Some((1, to, 500)), None]).pulse_buttons;
        assert_eq!((swipe(1.0, 884), swipe(3.0, 884), swipe(3.0, 692)), (0, RIGHT, 0));
        assert_eq!((swipe(1.0, 1150), swipe(0.3, 1150)), (RIGHT, 0));
    }

    #[test]
    fn split_click_latches_right_half_as_menu_and_left_half_as_view() {
        let _swipes = swipes();
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        // Click on right half -> click_as_menu stays true even if finger slides left while held.
        let right = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 1400, 500)), None), false);
        assert!(tracker.update(TouchpadMode::Split, &right, true, false, false, t0).click_as_menu);

        let slid_left = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 200, 500)), None), false);
        assert!(tracker.update(TouchpadMode::Split, &slid_left, true, false, false, t0).click_as_menu);

        // Release click -> clears.
        assert!(!tracker.update(TouchpadMode::Split, &slid_left, false, false, false, t0).click_as_menu);

        // Click on left half -> stays VIEW (click_as_menu == false).
        assert!(!tracker.update(TouchpadMode::Split, &slid_left, true, false, false, t0).click_as_menu);

        // Full mode never redirects click to MENU even on the right half.
        assert!(!tracker.update(TouchpadMode::Full, &right, true, false, false, t0).click_as_menu);
    }

    #[test]
    fn swipes_alone_leave_the_map_be() {
        let _swipes = swipes();
        let touch = |x: u16| parse_report(Sony::DualSense, &ds_usb_report(Some((1, x, 500)), None), false);
        let lifted = parse_report(Sony::DualSense, &ds_usb_report(None, None), false);
        let t0 = Instant::now();
        for (map, mode, pans, pulse) in [
            (true, TouchpadMode::SwipesOnly, false, 0),
            (true, TouchpadMode::Full, true, 0),
            (false, TouchpadMode::SwipesOnly, false, RIGHT),
            (false, TouchpadMode::MapOnly, false, 0),
        ] {
            let mut tracker = TouchpadTracker::new();
            tracker.update(mode, &lifted, false, map, false, t0);
            tracker.update(mode, &touch(400), false, map, false, t0);
            let out = tracker.update(mode, &touch(1400), false, map, false, t0 + Duration::from_millis(80));
            assert_eq!((out.map_pan != [0.0; 2], out.pulse_buttons), (pans, pulse), "{mode:?}, map {map}");
        }
    }

    #[test]
    fn multitouch_lift_and_settings_menu_suppress_spurious_swipes() {
        let _swipes = swipes();
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        // Two fingers down in gameplay -> lifting one finger and moving the
        // remaining finger must not fire a single-finger swipe until full lift.
        let two = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 400, 500)), Some((2, 1200, 500))),
            false,
        );
        assert_eq!(tracker.update(TouchpadMode::Full, &two, false, false, false, t0).pulse_buttons, 0);

        let one_moved = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 1500, 500)), None), false);
        assert_eq!(
            tracker
                .update(TouchpadMode::Full, &one_moved, false, false, false, t0 + Duration::from_millis(40))
                .pulse_buttons,
            0
        );

        // Opening the F10 settings menu clears active pulses and suppresses swipes & split-click.
        let out_menu = tracker.update(TouchpadMode::Split, &one_moved, true, false, true, t0 + Duration::from_millis(60));
        assert!(out_menu.clear_pulse);
        assert!(!out_menu.click_as_menu);
        assert_eq!(out_menu.pulse_buttons, 0);
        assert_eq!(out_menu.map_pan, [0.0, 0.0]);
        assert_eq!(out_menu.map_zoom, 0);
    }
}
