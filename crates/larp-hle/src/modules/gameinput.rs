//! `gameinput.dll`: input devices from the host. The title gets two: one
//! gamepad and the keyboard, both connected from the start to the end.
//!
//! The host's pads (host slots 0-3) come from SDL3 when its DLL is there
//! and starts (`sdl`: XInput's pads and the DualShock 4 and DualSense
//! too), else from XInput (`host`). Every poll they are joined into the one
//! gamepad ([`merged`]), with the keyboard's and mouse's stand-in presses
//! on top (`FALLBACK_BUTTONS`, or `mnk` with a bindings file). The title
//! is one player's: which host slot a pad sits in, what else the host lists
//! as a pad ahead of it (a keyboard's analog-joystick interface, a virtual
//! pad), and a pad that sleeps, goes and comes back in another slot are
//! then nothing the title has to follow: its device never changes.
//!
//! A poll thread turns host state into readings (a new one per change).
//! `LARP_INPUT_SCRIPT` plays a script of presses on host slot 0 (`script`).
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

mod edge;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod endpoint;
mod engine_haptics;
mod feedback;
mod haptics;
pub(crate) mod menumouse;
pub mod mnk;
pub mod options;
pub mod playstation;
mod ps5_rumble;
mod ps5_trigger;
pub(crate) mod remap;
mod seat;
pub(crate) mod sticks;
mod taps;
mod touchpad;
pub(crate) use feedback::set_feedback_strength;
use feedback::{Feedback, Motors};
use remap::PadRemaps;
pub(crate) use mnk::aim_settings;

/// Whether headphones are in the jack of the DualSense whose USB sound output
/// is that of the device `container`. Its first report comes a little after the
/// pad, so while one is listed and has not said, this waits for it, at most
/// `most`: not for a thread that must not.
#[cfg(windows)]
pub(crate) fn headphones_within(container: endpoint::Container, most: Duration) -> Option<bool> {
    let began = Instant::now();
    loop {
        let said = speaker::usb_headphones(container);
        if said.is_some() || !playstation::connected_now() || began.elapsed() >= most {
            return said;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The connection where the menu does not say, as the setting's choices have it.
pub(crate) fn connection_default() -> u8 {
    match playstation::default_link() {
        playstation::Link::Auto => 0,
        playstation::Link::Bluetooth => 1,
        playstation::Link::Usb => 2,
    }
}

/// Vibration Strength where the menu does not say.
pub(crate) fn vibration_strength_default() -> f32 {
    haptics::bluetooth::strength()
}

/// The trigger strength (0-10) where the menu does not say: the launcher's.
pub(crate) fn trigger_strength_default() -> u8 {
    playstation::default_trigger_intensity().level()
}

/// Whether the launcher or `LARP_DS_LIGHTBAR` fixes the light bar's colour.
pub(crate) fn light_bar_fixed() -> bool {
    playstation::configured_lightbar().is_some()
}

/// Trigger Strength now (0-10): the menu's, else the launcher's.
pub(crate) fn trigger_strength() -> u8 {
    playstation::trigger_intensity().level()
}

/// Whether the adaptive triggers are on (not `LARP_DS_TRIGGERS=0`), for a pad
/// that has them.
pub(crate) fn adaptive_triggers_available() -> bool {
    playstation::hooks_enabled()
}

/// The F10 settings menu has the input.
pub(crate) fn f10_open() -> bool {
    mnk::MENU_OPEN.load(Ordering::Relaxed)
}
mod script;
mod sdl;
mod speaker;
mod stats;

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const BUMPERS: u32 = LEFT_SHOULDER | RIGHT_SHOULDER;
const AIRCRAFT_STYLE_BUTTONS: u32 = BUMPERS | X | A;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Host pad slots: what the host's source lists, joined into [`PAD`].
const PADS: usize = 4;
/// The title's devices: the gamepad, the keyboard.
const PAD: usize = 0;
const KEYBOARD: usize = 1;
const DEVICES: usize = 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 32;
const POLL: Duration = Duration::from_millis(8);

/// The keyboard's stand-in gamepad (virtual key, button); README lists it.
/// Sticks: W/A/S/D left, I/J/K/L right; triggers Z and C.
const FALLBACK_BUTTONS: [(u8, u32); 14] = [
    (0x1B, MENU), // Esc
    (0x09, VIEW), // Tab
    (0x0D, A),    // Enter
    (0x08, B),    // Backspace
    (b'X', X),
    (b'Y', Y),
    (0x26, UP), // arrows
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (b'Q', LEFT_SHOULDER),
    (b'E', RIGHT_SHOULDER),
    (b'F', LEFT_STICK),
    (b'H', RIGHT_STICK),
];

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

impl PadState {
    /// Whether anything on the pad is pressed or held off its rest.
    fn pressed(&self) -> bool {
        self.buttons != 0
            || [self.left_trigger, self.right_trigger, self.left_x, self.left_y, self.right_x, self.right_y]
                .iter()
                .any(|v| v.abs() > 0.25)
    }
}

/// The kind of device the player used last, for live auto-switching prompts
/// (`LARP_PROMPTS=auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastInput {
    /// A key, a mouse button/wheel, or deliberate mouse movement.
    KeyboardMouse,
    /// An Xbox / generic host pad read through XInput or SDL.
    Pad,
    /// A DualSense / DualSense Edge / DualShock 4 read over native HID or SDL.
    PlayStationPad,
}

/// [`LastInput`] encoded as a u8; 0 until any input is seen.
static LAST_INPUT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The kind of pad used last ([`LastInput::Pad`] or
/// [`LastInput::PlayStationPad`]), kept while the keyboard and mouse are used.
static LAST_PAD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl LastInput {
    const fn code(self) -> u8 {
        match self {
            Self::KeyboardMouse => 1,
            Self::Pad => 2,
            Self::PlayStationPad => 3,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::KeyboardMouse),
            2 => Some(Self::Pad),
            3 => Some(Self::PlayStationPad),
            _ => None,
        }
    }
}

/// Returns `true` if any XInput controller (Xbox / XInput-compatible pad) is
/// currently connected on slots 0..4. Used at startup so auto-switching prompts
/// pick Xbox icons as the base icon movie instead of keyboard key caps.
pub fn xinput_connected() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
        for slot in 0..4u32 {
            // SAFETY: plain-data struct zeroed and filled by XInputGetState.
            let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
            if unsafe { XInputGetState(slot, &mut state) } == 0 {
                return true;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Installs the DualSense adaptive-trigger, R2 vehicle notch, PS5 rumble curve,
/// dynamic light bar and USB PadHaptics hooks (ported from larpcity/larp
/// #1525/#1380/#1672). Call once the title is mapped, before it runs. `hash`:
/// the image's BLAKE3; the parts that patch code go in only for the build they
/// were read in.
pub fn install_dualsense_triggers(hash: &str) {
    #[cfg(windows)]
    {
        let exact = hash == crate::mouselook::BUILD;
        playstation::install_hook(exact);
        haptics::install(exact);
    }
    #[cfg(not(windows))]
    let _ = hash;
}

/// Stops rumble and releases DualSense adaptive triggers on all open
/// PlayStation pads (larpcity/larp#875); `true` when a pad was told to.
pub fn stop_playstation_rumble() -> bool {
    #[cfg(windows)]
    {
        playstation::stop_rumble()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Releases DualSense adaptive triggers, stops rumble on PlayStation pads and
/// stops USB PadHaptics. Safe from any exit path, more than once.
pub fn shutdown() {
    #[cfg(windows)]
    {
        haptics::stop();
        playstation::stop_rumble();
    }
}

/// The device the player uses now is `input`, for the prompts; `why` says
/// what told it, in the log when the device changes.
pub(crate) fn note_input(input: LastInput, why: &'static str) {
    static LINES: AtomicU32 = AtomicU32::new(0);
    const MOST_LINES: u32 = 300;
    let before = LastInput::from_code(LAST_INPUT.swap(input.code(), Ordering::Relaxed));
    if input != LastInput::KeyboardMouse {
        LAST_PAD.store(input.code(), Ordering::Relaxed);
    }
    if before != Some(input) {
        #[cfg(windows)]
        larp_game::prompts::hook::note_switch();
        if LINES.fetch_add(1, Ordering::Relaxed) < MOST_LINES {
            tracing::info!(from = ?before, to = ?input, why, "prompts: the device in use changed");
        }
    }
}

/// How far a stick or trigger moves, from where it last told something,
/// before it tells that the pad is in use: a worn stick's drift and a
/// trigger held still tell it once, not on every poll.
const PAD_MOVE: f32 = 0.25;

/// Per pad, where its buttons, sticks and triggers were when they last told
/// that the pad is in use.
#[derive(Default)]
struct PadMotion {
    slots: [Option<PadState>; PADS],
    hid: Option<PadState>,
}

impl PadMotion {
    /// Whether `now` is a new press or a move of the pad last seen as `seen`:
    /// a button that was up, or a stick or trigger [`PAD_MOVE`] from where it
    /// last told. A pad just come is where it rests.
    fn moved(seen: &mut Option<PadState>, now: Option<PadState>) -> bool {
        let Some(now) = now else {
            *seen = None;
            return false;
        };
        let Some(was) = seen else {
            *seen = Some(now);
            return now.buttons != 0;
        };
        let mut moved = now.buttons & !was.buttons != 0;
        was.buttons = now.buttons;
        for (was, now) in [
            (&mut was.left_trigger, now.left_trigger),
            (&mut was.right_trigger, now.right_trigger),
            (&mut was.left_x, now.left_x),
            (&mut was.left_y, now.left_y),
            (&mut was.right_x, now.right_x),
            (&mut was.right_y, now.right_y),
        ] {
            if (now - *was).abs() > PAD_MOVE {
                *was = now;
                moved = true;
            }
        }
        moved
    }

    /// The kind of pad the player newly pressed or moved this poll, of the
    /// host's pads (`ps_slots` marks the PlayStation ones) and the
    /// PlayStation pad read over HID; a PlayStation pad first. An idle HID
    /// pad in Native mode leaves the host's pads out, as for the input.
    fn activity(
        &mut self,
        mode: playstation::Mode,
        pads: &[Option<PadState>; PADS],
        ps_slots: &[bool; PADS],
        hid: Option<PadState>,
    ) -> Option<LastInput> {
        let native = mode == playstation::Mode::Native && hid.is_some();
        let mut activity = None;
        for ((seen, &pad), &is_ps) in self.slots.iter_mut().zip(pads).zip(ps_slots) {
            if Self::moved(seen, if native { None } else { pad }) {
                activity = match activity {
                    Some(LastInput::PlayStationPad) => activity,
                    _ if is_ps => Some(LastInput::PlayStationPad),
                    _ => Some(LastInput::Pad),
                };
            }
        }
        if Self::moved(&mut self.hid, hid) {
            return Some(LastInput::PlayStationPad);
        }
        activity
    }
}

static PAD_MOTION: LazyLock<Mutex<PadMotion>> = LazyLock::new(Mutex::default);

/// Keys that say nothing of a keyboard in the player's hands: the Windows
/// and menu keys, Alt (Alt-Tab), Print Screen, the browser, volume and media
/// keys, the gamepad's keys Windows names, and the IME's and typed
/// characters' stand-ins.
fn says_keyboard(virtual_key: u8) -> bool {
    !matches!(virtual_key, 0x2C | 0x5B..=0x5D | 0xA4 | 0xA5 | 0xA6..=0xB7 | 0xC3..=0xDA | 0xE5 | 0xE7 | 0xFF)
}

/// Whether `keys` holds a key newly pressed since the last poll (`held`, the
/// keys down then, is brought up to date) that [`says_keyboard`].
fn new_key(held: &mut [u64; 4], keys: &[KeyState]) -> bool {
    let mut now = [0u64; 4];
    for key in keys {
        now[usize::from(key.virtual_key >> 6)] |= 1 << (key.virtual_key & 63);
    }
    let new = keys.iter().any(|key| {
        let (word, bit) = (usize::from(key.virtual_key >> 6), key.virtual_key & 63);
        held[word] & (1 << bit) == 0 && says_keyboard(key.virtual_key)
    });
    *held = now;
    new
}

static KEYS_HELD: Mutex<[u64; 4]> = Mutex::new([0; 4]);

/// The mouse tells that it is in use once it moves this many counts
/// (|x| + |y|), in this many packets at least, within [`MOUSE_WINDOW`]: a
/// hand on it, not a desk's knock or a sensor's jitter.
const MOUSE_COUNTS: u32 = 60;
const MOUSE_PACKETS: u32 = 4;
const MOUSE_WINDOW: Duration = Duration::from_millis(300);

/// A mouse's motion within one [`MOUSE_WINDOW`].
#[derive(Default)]
struct MouseMotion {
    since: Option<Instant>,
    counts: u32,
    packets: u32,
}

impl MouseMotion {
    /// Adds `packets` that moved `counts` in all at `now`; whether the hand is
    /// on the mouse.
    fn add(&mut self, counts: u32, packets: u32, now: Instant) -> bool {
        if packets == 0 {
            return false;
        }
        if self.since.is_none_or(|since| now.saturating_duration_since(since) > MOUSE_WINDOW) {
            *self = MouseMotion { since: Some(now), counts: 0, packets: 0 };
        }
        self.counts = self.counts.saturating_add(counts);
        self.packets = self.packets.saturating_add(packets);
        if self.counts >= MOUSE_COUNTS && self.packets >= MOUSE_PACKETS {
            *self = MouseMotion::default();
            return true;
        }
        false
    }
}

static MOUSE_MOTION: Mutex<MouseMotion> = Mutex::new(MouseMotion { since: None, counts: 0, packets: 0 });

/// `packets` of the mouse's relative motion, `counts` in all, read together.
/// Those no mouse sent (another program's, such as a pad mapped to the mouse)
/// say nothing of the player's hands and are left out by the caller.
pub(crate) fn mouse_moved(counts: u32, packets: u32) {
    if packets != 0
        && last_input() != Some(LastInput::KeyboardMouse)
        && lock(&MOUSE_MOTION).add(counts, packets, Instant::now())
    {
        note_input(LastInput::KeyboardMouse, "mouse moved");
    }
}

/// The kind of device the player used last; `None` until any input is seen.
pub fn last_input() -> Option<LastInput> {
    LastInput::from_code(LAST_INPUT.load(Ordering::Relaxed))
}

/// Whether the keyboard and mouse are what the player uses now, as the
/// prompts tell it: the motors then stop ([`PadAside`]) until a pad is
/// pressed or moved again.
pub(crate) fn keyboard_in_use() -> bool {
    last_input() == Some(LastInput::KeyboardMouse)
}

/// Whether the PlayStation pad is not the one in use: the keyboard and mouse,
/// or another pad that is still connected, was used last. It then gives
/// nothing back (no haptics, trigger resistance or speaker) until it is
/// pressed or moved again; its motors stop as [`follow_pad_in_use`] leaves it
/// out.
pub(crate) fn playstation_aside() -> bool {
    playstation_aside_of(last_input(), HOST_OTHER_PAD.load(Ordering::Relaxed))
}

/// [`playstation_aside`] for the device used last, with another pad
/// connected or not.
fn playstation_aside_of(last: Option<LastInput>, other: bool) -> bool {
    match last {
        Some(LastInput::KeyboardMouse) => true,
        Some(LastInput::Pad) => other,
        Some(LastInput::PlayStationPad) | None => false,
    }
}

#[test]
fn the_playstation_pad_steps_aside_for_the_keyboard_and_another_pad_in_use() {
    assert!(playstation_aside_of(Some(LastInput::KeyboardMouse), false));
    assert!(playstation_aside_of(Some(LastInput::Pad), true));
    // The other pad gone: the PlayStation pad is all there is.
    assert!(!playstation_aside_of(Some(LastInput::Pad), false));
    assert!(!playstation_aside_of(Some(LastInput::PlayStationPad), true));
    assert!(!playstation_aside_of(None, true));
}

/// Whether an Xbox or other pad, still connected, is the pad used last, also
/// while the keyboard and mouse are used after it. A PlayStation pad that is
/// connected too then has none of the PS5's ways with the title's rumble
/// (`ps5_rumble`, `engine_haptics`): the other pad gets the title's own.
pub(crate) fn other_pad_in_use() -> bool {
    other_pad_in_use_of(LastInput::from_code(LAST_PAD.load(Ordering::Relaxed)), HOST_OTHER_PAD.load(Ordering::Relaxed))
}

/// [`other_pad_in_use`] for the kind of pad used last, with another pad
/// connected or not.
fn other_pad_in_use_of(last_pad: Option<LastInput>, other: bool) -> bool {
    last_pad == Some(LastInput::Pad) && other
}

#[test]
fn the_ps5_ways_step_aside_while_another_pad_is_in_hand() {
    assert!(other_pad_in_use_of(Some(LastInput::Pad), true));
    // The other pad gone, the PlayStation pad used, or nothing used yet.
    assert!(!other_pad_in_use_of(Some(LastInput::Pad), false));
    assert!(!other_pad_in_use_of(Some(LastInput::PlayStationPad), true));
    assert!(!other_pad_in_use_of(None, true));
}

/// Whether one of the host's own pads (SDL's or XInput's) is a PlayStation
/// controller, and whether one that is not is connected.
static HOST_PLAYSTATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HOST_OTHER_PAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a PlayStation controller is connected, read by us or by the host.
#[cfg(not(test))]
pub(crate) fn playstation_connected() -> bool {
    playstation::connected_now() || HOST_PLAYSTATION.load(Ordering::Relaxed)
}

/// Whether a pad that is not a PlayStation controller is connected.
#[cfg(not(test))]
fn other_pad_connected() -> bool {
    HOST_OTHER_PAD.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// What a test says of them: the tests run at the same time.
    static PRETENDED: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

#[cfg(test)]
pub(crate) fn pretend_pads(playstation: bool, other: bool) {
    PRETENDED.set((playstation, other));
}

#[cfg(test)]
pub(crate) fn playstation_connected() -> bool {
    PRETENDED.get().0
}

#[cfg(test)]
fn other_pad_connected() -> bool {
    PRETENDED.get().1
}

/// Whether a controller's buttons are drawn as on a PlayStation pad (else as
/// on an Xbox one), as the button prompts choose: a fixed prompt style, else
/// the pad used last while it is still connected, else a PlayStation pad if
/// one is connected, else an Xbox look only when another pad is: with no pad
/// at all the buttons are PlayStation ones.
pub(crate) fn pad_look_playstation() -> bool {
    match mnk::PromptMode::from_env().unwrap_or_else(mnk::prompt_mode) {
        mnk::PromptMode::PlayStation => return true,
        mnk::PromptMode::Xbox => return false,
        _ => {}
    }
    pad_look_of(last_input(), playstation_connected(), other_pad_connected())
}

/// [`pad_look_playstation`] for the pad used last and the pads connected.
fn pad_look_of(last: Option<LastInput>, playstation: bool, other: bool) -> bool {
    match last {
        Some(LastInput::PlayStationPad) if playstation || !other => true,
        Some(LastInput::Pad) if other => false,
        _ => playstation || !other,
    }
}

/// A pad of the host's (not the script, not the keyboard) has pressed
/// something since the start.
static HOST_PAD_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Per host slot: the times the host's state for it changed (its packet
/// number), since the last report.
static HOST_PACKETS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];
/// Per host slot: by how much its packet number rose, since the last
/// report (above [`HOST_PACKETS`]: the host's state changed more than once
/// between two polls).
static HOST_PACKET_STEPS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];

/// Raw host diagnostics for either source. A packet can belong to a pad
/// excluded by input selection, so it must never change the active device.
#[derive(Default)]
struct Packets {
    /// The packet number last seen per slot.
    packet: [Option<u32>; PADS],
    /// Per slot, what was down when last read: XInput's button bits, and
    /// above them the two triggers past half way.
    down: [u32; PADS],
}

impl Packets {
    /// A read of `slot`: its packet number (a count of the host state's
    /// changes) and what is down (in [`Packets::down`]'s layout).
    fn read(&mut self, slot: usize, packet: u32, down: u32) {
        let steps = self.packet[slot].map_or(0, |before| packet.wrapping_sub(before));
        if self.packet[slot] != Some(packet) {
            self.packet[slot] = Some(packet);
            HOST_PACKETS[slot].fetch_add(1, Ordering::Relaxed);
            HOST_PACKET_STEPS[slot].fetch_add(u64::from(steps), Ordering::Relaxed);
        }
        // A line per press and release, with the log's own time: beside
        // the kernel's time for the same event (`evtest` on the pad) it
        // gives the delay below this read.
        if down != self.down[slot] {
            tracing::debug!(
                "input edge: host slot {slot} buttons {:#06x} -> {:#06x}, triggers down (left, right) {:?} -> {:?}, \
                 packet number up {steps}",
                self.down[slot] & 0xffff,
                down & 0xffff,
                (self.down[slot] >> 16 & 1, self.down[slot] >> 17 & 1),
                (down >> 16 & 1, down >> 17 & 1),
            );
            self.down[slot] = down;
        }
    }

    /// `slot` was found empty: the next pad there starts a count of its own.
    fn gone(&mut self, slot: usize) {
        self.packet[slot] = None;
    }
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// The host's input.
trait Source: Send {
    /// State and connection ID from the same sample. XInput only identifies the slot.
    fn pad(&mut self, slot: usize) -> Option<(PadState, u32)>;
    /// Whether the pad in host slot `slot` is a PlayStation controller.
    fn pad_is_playstation(&self, _slot: usize) -> bool {
        false
    }
    /// Overlay the script after sampling host activity. Report its own B even during overlap.
    fn apply_script(&mut self, _slot_zero: &mut Option<PadState>) -> bool {
        false
    }
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// Whether F10 may listen. A script drives it in a hidden window too.
    fn focused(&self) -> bool {
        true
    }
    /// What sets a pad's motor speeds on the host (slot; low frequency,
    /// left; high frequency, right). Apart from the source: the host's call
    /// can block, and must not hold up the readings.
    fn rumbler(&self) -> Rumbler;
}

type Rumbler = Box<dyn FnMut(usize, Motors) + Send>;

fn fallback(keys: &[KeyState]) -> PadState {
    let on = |vk: u8| {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };
    PadState {
        buttons: FALLBACK_BUTTONS
            .iter()
            .filter(|(vk, _)| on(*vk) != 0.0)
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: on(b'Z'),
        right_trigger: on(b'C'),
        left_x: on(b'D') - on(b'A'),
        left_y: on(b'W') - on(b'S'),
        right_x: on(b'L') - on(b'J'),
        right_y: on(b'I') - on(b'K'),
    }
}

/// The host's pads as one: every button held on any of them, each trigger
/// its furthest press, each stick the one pushed furthest. It is how the
/// title itself joins the devices of one player, so a second pad in the
/// player's hands, or lying on the desk, acts as it would there.
fn merged(pads: &[Option<PadState>]) -> PadState {
    let reach = |x: f32, y: f32| x * x + y * y;
    let mut all = PadState::default();
    for pad in pads.iter().flatten() {
        all.buttons |= pad.buttons;
        all.left_trigger = all.left_trigger.max(pad.left_trigger);
        all.right_trigger = all.right_trigger.max(pad.right_trigger);
        if reach(pad.left_x, pad.left_y) > reach(all.left_x, all.left_y) {
            (all.left_x, all.left_y) = (pad.left_x, pad.left_y);
        }
        if reach(pad.right_x, pad.right_y) > reach(all.right_x, all.right_y) {
            (all.right_x, all.right_y) = (pad.right_x, pad.right_y);
        }
    }
    all
}

/// A pad with the keyboard's stand-in state on top: its buttons added, and
/// a trigger or stick the keys drive taking the keys' value while held.
fn with_keys(pad: PadState, keys: &PadState) -> PadState {
    let or = |pad: f32, key: f32| if key != 0.0 { key } else { pad };
    PadState {
        buttons: pad.buttons | keys.buttons,
        left_trigger: or(pad.left_trigger, keys.left_trigger),
        right_trigger: or(pad.right_trigger, keys.right_trigger),
        left_x: or(pad.left_x, keys.left_x),
        left_y: or(pad.left_y, keys.left_y),
        right_x: or(pad.right_x, keys.right_x),
        right_y: or(pad.right_y, keys.right_y),
    }
}

/// Virtual key for the performance overlay. Zero leaves every key to the game.
static PERF_KEY: AtomicU8 = AtomicU8::new(0x78);

static FIRST_PERSON_KEY: AtomicU8 = AtomicU8::new(0x76);

pub(crate) fn menu_key() -> u8 {
    larp_gpu::overlay::advisor::menu_key()
}

pub(crate) fn set_menu_key(vk: u8) {
    larp_gpu::overlay::advisor::set_menu_key(vk);
    mnk::refresh_flight_keys();
}

pub(crate) fn set_first_person_key(vk: u8) {
    if FIRST_PERSON_KEY.swap(vk, Ordering::Relaxed) != vk {
        mnk::refresh_flight_keys();
    }
}

pub(crate) fn shortcut(vk: u8) -> bool {
    vk != 0 && (vk == menu_key() || vk == FIRST_PERSON_KEY.load(Ordering::Relaxed) || is_perf_key(vk))
}

pub(crate) fn is_perf_key(vk: u8) -> bool {
    vk != 0 && vk == PERF_KEY.load(Ordering::Relaxed)
}

pub(crate) fn set_perf_key(vk: u8) {
    larp_gpu::overlay::advisor::set_dismiss_overridden(vk == ALERT_KEY);
    if PERF_KEY.swap(vk, Ordering::Relaxed) != vk {
        mnk::refresh_flight_keys();
    }
}

/// Track physical edges on the poll thread, even while disabled or capturing.
/// A key held across a live change must be released before it can toggle.
/// While F10 is open, keep Page Up / Page Down working as its tab keys.
fn perf_key(mut keys: Vec<KeyState>, toggle: impl FnOnce()) -> Vec<KeyState> {
    thread_local! {
        static HELD: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = PERF_KEY.load(Ordering::Relaxed);
    let was_held = HELD.with_borrow_mut(|held| {
        let previous = held.contains(&key);
        held.clear();
        held.extend(keys.iter().map(|k| k.virtual_key));
        previous
    });
    let menu_tab_key = mnk::menu_open() && matches!(key, 0x21 | 0x22);
    if key != 0 && !mnk::capturing_rebind() && !menu_tab_key {
        let before = keys.len();
        keys.retain(|k| k.virtual_key != key);
        if keys.len() != before && !was_held {
            toggle();
        }
    }
    keys
}

/// The performance advisor's key (`larp_gpu::overlay::advisor::hotkey`):
/// a press dismisses the alert shown for the rest of the session, or with
/// `perf_alerts = always` hides and shows the limiter bar. F11, because F8
/// cycles the vehicle auto-center (`mnk`, and the pass recorder in
/// diagnostics builds) and F5, F6, F7, F9 and F10 are taken too. The title
/// keeps the key when the press did nothing (no alert shown). Only keys the
/// settings menu left reach it ([`hotkeys_and_menu`]).
const ALERT_KEY: u8 = 0x7A;

/// The layer's keys, then the settings menu, then the advisor's key: F10's
/// key rebinding hears F11 first (the advisor shows nothing over the menu
/// anyway), and the advisor only gets it with the menu closed.
fn hotkeys_and_menu(
    pad: PadState,
    keys: Vec<KeyState>,
    back: crate::settings::BackPads,
    chord: bool,
) -> (Option<PadState>, Vec<KeyState>, u32) {
    let keys = perf_key(keys, crate::settings::cycle_overlay);
    let (pad, keys, menu_block) = menu_input(pad, keys, back, chord);
    (pad, alert_key(keys), menu_block)
}

fn alert_key(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let held = keys.iter().any(|k| k.virtual_key == ALERT_KEY);
    if HELD.swap(held, Ordering::Relaxed) != held && held {
        TAKEN.store(larp_gpu::overlay::advisor::hotkey(), Ordering::Relaxed);
    }
    if held && TAKEN.load(Ordering::Relaxed) {
        keys.retain(|k| k.virtual_key != ALERT_KEY);
    }
    keys
}

#[test]
fn the_alert_key_is_the_one_the_alerts_name_and_no_other_hotkey() {
    assert_eq!(mnk::vk_name(ALERT_KEY), larp_gpu::overlay::advisor::DISMISS_KEY);
    // The default overlay key and the fixed shortcuts do not conflict with F11.
    assert!(!(0x74..=0x79).contains(&ALERT_KEY));
    // With no alert shown the title keeps the key.
    let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
    let kept = alert_key(vec![key(ALERT_KEY), key(b'W')]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [ALERT_KEY, b'W']);
    assert_eq!(alert_key(Vec::new()).len(), 0);
}

// Settings, bindings and hotkeys are process-wide.
#[cfg(test)]
fn isolated_hotkeys() -> bool {
    const CHILD: &str = "LARP_TEST_HOTKEYS";
    if std::env::var(CHILD).is_err() {
        let path = std::env::temp_dir().join(format!("larp-bindings-{}-{:?}.ini", std::process::id(), std::thread::current().id()));
        std::fs::File::create_new(&path).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
            .env(CHILD, "1")
            .env_remove("LARP_PANEL_KEY")
            .env("LARP_MNK", "1")
            .env("LARP_MNK_BINDINGS", &path)
            .output();
        std::fs::remove_file(path).unwrap();
        let output = output.unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed;"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return false;
    }
    true
}

#[test]
fn performance_key_loads_from_picture_and_falls_back_to_f9() {
    if !isolated_hotkeys() { return }
    let path = std::env::temp_dir().join(format!("larp-panel-boot-{}.ini", std::process::id()));
    for (value, key) in [
        ("F5", 0x74), ("F6", 0x75), ("F7", 0x76), ("F8", 0x77), ("F12", 0x7b),
        ("disabled", 0), ("f10", 0x78), ("PgUp", 0x21), ("default", 0x78),
    ] {
        std::fs::write(&path, format!("[picture]\npanel_key = {value}\n")).unwrap();
        crate::settings::load(path.clone());
        assert_eq!(PERF_KEY.load(Ordering::Relaxed), key, "{value}");
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn shortcuts_share_the_registry_and_the_menu_remains_reachable() {
    if !isolated_hotkeys() { return }
    let path = std::env::temp_dir().join(format!("larp-shortcuts-{}.ini", std::process::id()));
    let held = |vk| menu_held(&PadState::default(), &[KeyState { virtual_key: vk, ..Default::default() }], 0, false);
    std::fs::write(&path, "menu_key = f1\npanel_key = f2\nfirst_person_key = off\n").unwrap();
    crate::settings::load(path.clone());
    assert_eq!(held(0x70), crate::settings::TOGGLE);
    assert!(is_perf_key(0x71));
    assert!(mnk::closing_key(0x70, crate::settings::TOGGLE));
    assert_eq!(held(0x76), 0);
    assert!(!shortcut(0x76));
    set_menu_key(0x73);
    assert_eq!(held(0x73), crate::settings::TOGGLE);
    for alt in [0x12, 0xa4, 0xa5] {
        let keys = [alt, 0x73].map(|virtual_key| KeyState { virtual_key, ..Default::default() });
        assert_eq!(menu_held(&PadState::default(), &keys, 0, false), 0);
        assert_eq!(menu_held(&PadState::default(), &keys, 0, true), crate::settings::TOGGLE);
    }
    for menu in ["off", "f2", "f8", "unknown"] {
        std::fs::write(&path, format!("menu_key = {menu}\npanel_key = f2\n")).unwrap();
        crate::settings::load(path.clone());
        assert_eq!(held(0x79), crate::settings::TOGGLE);
        assert_eq!(held(0x76), crate::settings::FIRST_PERSON);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn performance_key_tracks_edges_across_live_changes_and_capture() {
    if !isolated_hotkeys() { return }
    let poll = |keys: &[u8]| {
        let mut toggled = false;
        let keys = keys.iter().map(|&virtual_key| KeyState { virtual_key, ..Default::default() }).collect();
        let left = perf_key(keys, || toggled = true);
        (toggled, left.into_iter().map(|k| k.virtual_key).collect::<Vec<_>>())
    };
    let (f9, f10, f12) = (0x78, 0x79, 0x7b);
    assert_eq!(poll(&[f9, f10]), (true, vec![f10]));
    assert_eq!(poll(&[f9, f12]), (false, vec![f12]));
    set_perf_key(f12);
    assert_eq!(poll(&[f9, f12]), (false, vec![f9]));
    assert_eq!(poll(&[f9]), (false, vec![f9]));
    assert_eq!(poll(&[f9, f12]), (true, vec![f9]));
    set_perf_key(0);
    assert_eq!(poll(&[f9, f12]), (false, vec![f9, f12]));
    poll(&[]);
    assert_eq!(poll(&[f9]), (false, vec![f9]));
    set_perf_key(f9);
    assert_eq!(poll(&[f9]), (false, vec![]));
    poll(&[]);
    mnk::set_capturing_rebind(true);
    assert_eq!(poll(&[f9]), (false, vec![f9]));
    mnk::set_capturing_rebind(false);
    assert_eq!(poll(&[f9]), (false, vec![]));
    poll(&[]);
    assert_eq!(poll(&[f9]), (true, vec![]));
}

#[test]
fn alert_key_waits_for_the_settings_menu() {
    use larp_gpu::overlay::advisor;

    if !isolated_hotkeys() { return }
    // Every press the advisor hears hides or shows its bar in Always mode.
    let path = std::env::temp_dir().join(format!("larp-alert-key-{}.ini", std::process::id()));
    std::fs::write(&path, "[picture]\nperf_alerts = always\n").unwrap();
    crate::settings::load(path.clone());
    assert_eq!(advisor::mode(), advisor::Mode::Always);
    let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
    let poll = |keys: &[u8]| {
        let keys = keys.iter().map(|&vk| key(vk)).collect();
        let (_, left, _) = hotkeys_and_menu(PadState::default(), keys, Default::default(), false);
        left.into_iter().map(|k| k.virtual_key).collect::<Vec<_>>()
    };
    let press = |keys: &[u8]| {
        let left = poll(keys);
        poll(&[]);
        left
    };
    // F10 open: the menu hears F11 before the advisor or the title.
    assert_eq!(press(&[0x79]), Vec::<u8>::new());
    // Tab three times to Key bindings, then move to the first binding and press Enter.
    let downs = std::iter::repeat_n(0x28, crate::settings::first_binding_row());
    for vk in [0x09; 3].into_iter().chain(downs).chain([0x0d]) {
        assert!(press(&[vk]).is_empty());
    }
    // Capture refuses the active overlay key so players cannot create a dead
    // M&K binding, leaving the existing key intact.
    let before_binding = mnk::format_binding(mnk::CONTROLS[0].key);
    assert!(mnk::capturing_rebind());
    assert!(press(&[0x78]).is_empty());
    assert!(!mnk::capturing_rebind());
    assert_eq!(mnk::format_binding(mnk::CONTROLS[0].key), before_binding);
    // Start capture again, then verify Alt+Enter fullscreen leaves capture listening for F11.
    assert!(press(&[0x0d]).is_empty());
    assert!(mnk::capturing_rebind());
    // Fullscreen must leave the rebind listening for F11 even if Alt lifts first.
    assert!(poll(&[0xA4]).is_empty());
    assert!(poll(&[0xA4, 0x0D]).is_empty());
    assert!(press(&[0x0D]).is_empty());
    assert_eq!(press(&[ALERT_KEY]), Vec::<u8>::new());
    assert_eq!(mnk::format_binding(mnk::CONTROLS[0].key), advisor::DISMISS_KEY);
    assert_eq!(advisor::status(), "");
    // While F10 is open, Page Up / Page Down stay available to F10 even if set as overlay key.
    set_perf_key(0x22);
    let mut toggled = false;
    let kept = perf_key(vec![key(0x22)], || toggled = true);
    assert!(!toggled && kept.len() == 1 && kept[0].virtual_key == 0x22);
    assert_eq!(press(&[0x79]), Vec::<u8>::new());
    // The overlay takes F11 before the advisor, and gives F9 back immediately.
    set_perf_key(ALERT_KEY);
    assert_eq!(press(&[ALERT_KEY, 0x78]), [0x78]);
    assert_eq!(advisor::status(), "");
    set_perf_key(0);
    assert_eq!(press(&[0x78]), [0x78]);
    assert_eq!(press(&[ALERT_KEY, b'W']), [b'W']);
    assert!(advisor::status().contains("hidden"), "{}", advisor::status());
    std::fs::remove_file(path).unwrap();
}

/// Diagnostics: F6 captures the next frame with its targets
/// (`larp_gpu::capture::key`); F8, while the pass recorder is on
/// (`larp_gpu::passrec`), starts or stops its continuous recording. The
/// title is not given a key taken here.
#[cfg(feature = "diagnostics")]
fn record_keys(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const KEYS: [u8; 2] = [0x75, 0x77];
    static HELD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let taken = [!is_perf_key(KEYS[0]), !is_perf_key(KEYS[1]) && larp_gpu::passrec::on()];
    for (i, key) in KEYS.into_iter().enumerate() {
        if !taken[i] {
            continue;
        }
        let held = keys.iter().any(|k| k.virtual_key == key);
        if HELD[i].swap(held, Ordering::Relaxed) != held && held {
            if i == 0 {
                larp_gpu::capture::key();
            } else {
                larp_gpu::passrec::key();
            }
        }
    }
    keys.retain(|k| !KEYS.iter().zip(taken).any(|(&key, taken)| taken && k.virtual_key == key));
    keys
}

// Adapted from readmet3xt-lab/Beer-by-Foxhound 58ac30e (GPL-3.0-or-later).
// Require both buttons on one routed pad. Report the held action just like
// F10 so the menu owns the rising edge and the hold after closing.
fn menu_chord(pads: &[Option<PadState>; PADS], hid: Option<PadState>) -> bool {
    pads.iter().chain([&hid]).flatten().any(|pad| pad.buttons & (VIEW | MENU) == (VIEW | MENU))
}

pub(crate) fn is_alt(vk: u8) -> bool {
    matches!(vk, 0x12 | 0xA4 | 0xA5)
}

/// Menu inputs held on the host's pads (joined) and keyboard.
fn menu_held(pad: &PadState, keys: &[KeyState], back: u32, chord: bool) -> u32 {
    use crate::settings as menu;
    // Leave Alt+F4 to the window even if F4 opens settings.
    let alt = keys.iter().any(|k| is_alt(k.virtual_key));
    let toggle = menu_key();
    let shortcuts = [
        (if alt && toggle == 0x73 { 0 } else { toggle }, menu::TOGGLE),
        (FIRST_PERSON_KEY.load(Ordering::Relaxed), menu::FIRST_PERSON),
        (0x26, menu::UP),
        (0x28, menu::DOWN),
        (0x25, menu::LEFT),
        (0x27, menu::RIGHT),
        (0x0D, menu::CONFIRM),
        (0x1B, menu::BACK),
        (0x2E, menu::RESET),
        (0x21, menu::PREV_PAGE),
        (0x22, menu::NEXT_PAGE),
    ];
    const BUTTONS: [(u32, u32); 8] = [
        (UP, menu::UP),
        (DOWN, menu::DOWN),
        (LEFT, menu::LEFT),
        (RIGHT, menu::RIGHT),
        (A, menu::CONFIRM),
        (X, menu::RESET),
        (LEFT_SHOULDER, menu::PREV_PAGE),
        (RIGHT_SHOULDER, menu::NEXT_PAGE),
    ];
    let mut held = shortcuts
        .iter()
        .filter(|(vk, _)| *vk != 0 && keys.iter().any(|k| k.virtual_key == *vk))
        .fold(0, |all, (_, action)| all | action);
    // Fullscreen owns Enter until it lifts. Mask only keyboard confirmation,
    // before joining the controller buttons below.
    thread_local! { static FULLSCREEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    FULLSCREEN.set(held & menu::CONFIRM != 0 && (alt || FULLSCREEN.get()));
    if FULLSCREEN.get() {
        held &= !menu::CONFIRM;
    }
    // Latch the direction (or no action for Alt+Tab) until Tab is released.
    // Releasing Shift or Alt first must not create another page change.
    thread_local! { static TAB: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) }; }
    if !keys.iter().any(|k| k.virtual_key == 0x09) {
        TAB.set(None);
    } else if alt {
        TAB.set(Some(0));
    } else if TAB.get().is_none() {
        let shift = keys.iter().any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1));
        TAB.set(Some(if shift { menu::PREV_PAGE } else { menu::NEXT_PAGE }));
    }
    held |= TAB.get().unwrap_or_default();
    held |= BUTTONS.iter().filter(|(bit, _)| pad.buttons & bit != 0).fold(0, |all, (_, action)| all | action);
    // The left stick as a d-pad.
    for (on, action) in [(pad.left_y > 0.5, menu::UP), (pad.left_y < -0.5, menu::DOWN), (pad.left_x < -0.5, menu::LEFT), (pad.left_x > 0.5, menu::RIGHT)] {
        if on {
            held |= action;
        }
    }
    if chord {
        held |= menu::TOGGLE;
    }
    held | back
}

#[test]
fn menu_page_and_reset_shortcuts() {
    use crate::settings::{NEXT_PAGE, PREV_PAGE, RESET};
    let held = |buttons, vks: &[u8]| {
        let keys: Vec<_> = vks.iter().map(|&virtual_key| KeyState { virtual_key, ..Default::default() }).collect();
        menu_held(&PadState { buttons, ..Default::default() }, &keys, 0, false)
    };
    assert_eq!(held(0, &[0x09]), NEXT_PAGE);
    for shift in [0x10, 0xA0, 0xA1] {
        assert_eq!(held(0, &[shift]), 0);
        assert_eq!(held(0, &[shift, 0x09]), PREV_PAGE);
        assert_eq!(held(0, &[0x09]), PREV_PAGE);
    }
    for alt in [0x12, 0xA4, 0xA5] {
        assert_eq!(held(0, &[alt, 0x0D]), 0);
        assert_eq!(held(0, &[0x0D]), 0);
        assert_eq!(held(A, &[0x0D]), crate::settings::CONFIRM);
        assert_eq!(held(0, &[]), 0);
        assert_eq!(held(0, &[0x0D]), crate::settings::CONFIRM);
        assert_eq!(held(0, &[alt]), 0);
        assert_eq!(held(0, &[alt, 0x09]), 0);
        assert_eq!(held(0, &[0x09]), 0);
        assert_eq!(held(0, &[]), 0);
        assert_eq!(held(0, &[alt, 0x10, 0x09]), 0);
        assert_eq!(held(0, &[]), 0);
        assert_eq!(held(0, &[0x09]), NEXT_PAGE);
    }
    assert_eq!(held(0, &[0x2E]), RESET);
    assert_eq!(held(X, &[]), RESET);
}

#[test]
fn view_and_menu_have_the_same_toggle_edges_as_f10() {
    use crate::settings::TOGGLE;
    let pad = |buttons| Some(PadState { buttons, ..Default::default() });
    let mut pads = [None; PADS];
    pads[0] = pad(VIEW);
    assert!(!menu_chord(&pads, pad(MENU)));
    assert!(menu_chord(&pads, pad(VIEW | MENU)));
    let both = VIEW | MENU;
    let mut previous = 0;
    let edges = [VIEW, MENU, both, both, both, VIEW, both, 0, both].map(|buttons| {
        pads[0] = pad(buttons);
        let held = menu_held(&pads[0].unwrap(), &[], 0, menu_chord(&pads, None));
        let keys = [KeyState { virtual_key: 0x79, ..Default::default() }];
        let f10 = if buttons == both { &keys[..] } else { &[] };
        assert_eq!(held, menu_held(&PadState::default(), f10, 0, false));
        let pressed = held & !previous;
        previous = held;
        pressed
    });
    assert_eq!(edges, [0, 0, TOGGLE, 0, 0, 0, TOGGLE, 0, TOGGLE]);
}

fn menu_back_buttons(pads: &[Option<PadState>; PADS], hid: Option<PadState>) -> u32 {
    const { assert!(PADS + 1 == crate::settings::BACK_PADS) }
    pads.iter().chain([&hid]).enumerate().fold(0, |bits, (slot, pad)| {
        if pad.is_some_and(|p| p.buttons & B != 0) {
            bits | (crate::settings::PAD_BACK << slot)
        } else {
            bits
        }
    })
}

/// Use only sources visible after routing. The script shares slot zero for gameplay.
fn menu_back(
    pads: &[Option<PadState>; PADS],
    host_ids: [u32; PADS],
    hid: Option<(u64, PadState)>,
    physical_zero: Option<PadState>,
    script_b: bool,
) -> crate::settings::BackPads {
    use crate::settings as menu;
    let mut back = menu::BackPads {
        held: menu_back_buttons(pads, hid.map(|(_, pad)| pad)),
        ..Default::default()
    };
    if script_b && pads[0].is_some() {
        back.held |= menu::SCRIPT_BACK;
        if physical_zero.is_none_or(|pad| pad.buttons & B == 0) {
            back.held &= !menu::PAD_BACK;
        }
    }
    back.ids[..PADS].copy_from_slice(&host_ids.map(u64::from));
    back.ids[PADS] = hid.map_or(0, |(id, _)| id);
    back
}

#[cfg(test)]
pub(crate) fn back_sample(
    native: bool,
    host: Option<(u32, bool)>,
    script_b: bool,
    reports: &[(u64, bool)],
) -> crate::settings::BackPads {
    use playstation::Mode;
    let mode = if native { Mode::Native } else { Mode::Both };
    let pad = |down| PadState { buttons: if down { B } else { 0 }, ..Default::default() };
    let mut pads = [None; PADS];
    let mut ids = [0; PADS];
    ids[0] = host.map_or(0, |(id, _)| id);
    let physical_zero = host.map(|(_, down)| pad(down));
    pads[0] = physical_zero;
    let ps_slots = [false; PADS];
    let sampled = AutoHid::default().sample(mode, &pads, &ps_slots, |out| {
        out.extend(reports.iter().map(|&(id, down)| (id, pad(down))));
    });
    let hid = sampled.first().copied();
    let state = hid.map(|(_, pad)| pad);
    let activity = host_activity(&pads, &ps_slots);
    if script_b {
        pads[0] = Some(pad(true));
    }
    let _ = select_host_pads(mode, &mut pads, activity, state);
    let joined = joined_input(mode, &pads, state);
    let back = menu_back(&pads, ids, hid, physical_zero, script_b);
    assert_eq!(back.held != 0, joined.buttons & B != 0);
    back
}

#[test]
fn menu_back_sources_remain_distinct() {
    use crate::settings as menu;
    let esc = [KeyState { virtual_key: 0x1B, ..KeyState::default() }];
    let pad = PadState { buttons: B, ..PadState::default() };
    let mut pads = [None; PADS];
    assert_eq!(menu_held(&PadState::default(), &esc, menu_back_buttons(&pads, None), false), menu::BACK);
    pads[0] = Some(pad);
    assert_eq!(menu_held(&pad, &[], menu_back_buttons(&pads, None), false), menu::PAD_BACK);
    assert_eq!(menu_held(&pad, &esc, menu_back_buttons(&pads, None), false), menu::BACK | menu::PAD_BACK);
    pads[2] = Some(pad);
    assert_eq!(menu_back_buttons(&pads, Some(pad)), menu::PAD_BACK * 0b10101);
    pads[0] = None;
    assert_eq!(menu_back_buttons(&pads, None), menu::PAD_BACK << 2);
}

// B is joined across devices. Leave it down if any visible source is a
// fresh press, including a script sharing slot zero with a physical pad.
fn filter_menu_input(pad: &mut PadState, keys: &mut Vec<KeyState>, back: u32, closing: u32, chord: bool) -> u32 {
    keys.retain(|key| key.virtual_key != FIRST_PERSON_KEY.load(Ordering::Relaxed) && !mnk::closing_key(key.virtual_key, closing));
    let mut pad_block = if back != 0 && back & !closing == 0 { B } else { 0 };
    if chord && closing & crate::settings::TOGGLE != 0 {
        pad_block |= VIEW | MENU;
    }
    pad.buttons &= !pad_block;
    pad_block
}

/// None blocks gameplay input for the entire poll. During startup the
/// advisor can still receive hotkeys that the settings menu left over.
fn menu_input(
    mut pad: PadState,
    mut keys: Vec<KeyState>,
    back: crate::settings::BackPads,
    chord: bool,
) -> (Option<PadState>, Vec<KeyState>, u32) {
    let held = menu_held(&pad, &keys, back.held, chord);
    let anything = !keys.is_empty() || pad.pressed();
    let raw_vks: Vec<u8> = keys.iter().map(|k| k.virtual_key).collect();
    // The buttons themselves, before any remap: what a remap row binds.
    let buttons = remap::held(&pad);
    let (taken, closing) = crate::settings::input_with_pad_ids(held, anything, &raw_vks, back.ids, buttons);
    let pad_block = filter_menu_input(&mut pad, &mut keys, back.held, closing, chord);
    mnk::CLOSING_INPUTS.store(closing, Ordering::Release);
    mnk::set_menu_open(taken);
    if !taken {
        mnk::update_pad_cursor(pad.pressed(), !raw_vks.is_empty());
    }
    let holding = larp_gpu::pipeline::holding_input();
    larp_gpu::framewarp::set_menu_locked(taken || holding);
    if taken {
        (None, Vec::new(), pad_block)
    } else {
        ((!holding).then_some(pad), keys, pad_block)
    }
}

#[test]
fn closing_menu_filters_only_continuous_closing_inputs() {
    use crate::settings::{BACK, PAD_BACK, SCRIPT_BACK, TOGGLE};
    let filter = |back, closing| {
        let mut keys = [0x79, 0x1b, b'W', 0x76].map(|virtual_key| KeyState {
            virtual_key, ..Default::default()
        }).to_vec();
        let mut pad = PadState { buttons: A | B, left_y: 0.8, ..Default::default() };
        let block = filter_menu_input(&mut pad, &mut keys, back, closing, false);
        assert_eq!(pad.left_y, 0.8);
        assert_eq!((A | B) & !block, pad.buttons);
        (pad.buttons, keys.into_iter().map(|key| key.virtual_key).collect::<Vec<_>>())
    };
    assert_eq!(filter(PAD_BACK, TOGGLE), (A | B, vec![0x1b, b'W']));
    assert_eq!(filter(PAD_BACK, BACK), (A | B, vec![0x79, b'W']));
    assert_eq!(filter(PAD_BACK, BACK | PAD_BACK), (A, vec![0x79, b'W']));
    for other in [PAD_BACK << 1, PAD_BACK << 4, SCRIPT_BACK] {
        assert_eq!(filter(PAD_BACK | other, PAD_BACK).0, A | B);
        assert_eq!(filter(PAD_BACK | other, PAD_BACK | other).0, A);
    }
    assert_eq!(filter(PAD_BACK, 0), (A | B, vec![0x79, 0x1b, b'W']));
    let mut pad = PadState { buttons: A | B | VIEW | MENU, ..Default::default() };
    let blocked = filter_menu_input(&mut pad, &mut Vec::new(), PAD_BACK, TOGGLE, true);
    assert_eq!(blocked, VIEW | MENU);
    assert_eq!(pad.buttons, A | B);
}

/// A virtual Xbox pad may translate A to B or to a trigger (#309). Keep
/// recent host edges even before the first HID report. A steady pedal or
/// stick is not evidence of a remap.
#[derive(Default)]
struct HostOverlap {
    previous: Option<PadState>,
    rest: [f32; 2],
    recent: u8,
}

impl HostOverlap {
    fn sample(&mut self, pad: PadState) -> bool {
        let previous = self.previous.replace(pad);
        // The first reading establishes the resting level (some pedals
        // report 1.0 at rest). Ignore jitter below the activity threshold.
        if previous.is_none() {
            self.rest = [pad.left_trigger, pad.right_trigger];
        }
        let trigger = |old: f32, new: f32| (new - old).abs() > 0.25 || (old <= 0.25 && new > 0.25);
        let pressed = pad.buttons & !previous.unwrap_or_default().buttons != 0
            || previous.is_some_and(|old| {
                trigger(old.left_trigger, pad.left_trigger) || trigger(old.right_trigger, pad.right_trigger)
            });
        self.recent = if pressed { 2 } else { self.recent.saturating_sub(1) };
        pressed
    }

    fn held(&self, pad: PadState) -> bool {
        pad.buttons != 0
            || pad.left_trigger - self.rest[0] > 0.25
            || pad.right_trigger - self.rest[1] > 0.25
    }
}

/// Wait two polls (normally 16 ms) for a host translation of a new
/// button or trigger press. A rejected edge cannot reappear until release.
/// Accepted holds track the live value. Sticks never enter this filter.
#[derive(Default)]
struct HidPresses {
    down: u32,
    held: u32,
    pending: [u32; 2],
    tap: u32,
    peaks: [f32; 2],
    output: [f32; 2],
}

impl HidPresses {
    // The two bits above the GameInput buttons track trigger edges.
    const L2: u32 = 1 << 14;
    const R2: u32 = 1 << 15;

    fn host_owns_trigger(&self) -> bool {
        let accepted_or_pending = self.held | self.pending[0] | self.pending[1];
        self.down & (Self::L2 | Self::R2) & !accepted_or_pending != 0
    }

    fn sample(&mut self, pad: &mut PadState, host: bool, overlap: bool) {
        let down = pad.buttons
            | if pad.left_trigger > 0.0 { Self::L2 } else { 0 }
            | if pad.right_trigger > 0.0 { Self::R2 } else { 0 };
        let previous = std::mem::replace(&mut self.down, down);
        let rising = down & !previous;
        // Slow squeezes can spend several polls below the activity threshold
        // before a remapper fires. Start the same two-poll check at the first
        // active sample. Never revive a press already claimed by the host.
        let mut activated = 0;
        if host {
            for (i, (bit, level)) in [(Self::L2, pad.left_trigger), (Self::R2, pad.right_trigger)].into_iter().enumerate() {
                if level > 0.25 && self.peaks[i] <= 0.25 {
                    activated |= bit;
                }
            }
            activated &= previous & (self.held | self.pending[0] | self.pending[1]);
            self.held &= !activated;
            self.pending[0] &= !activated;
            self.pending[1] &= !activated;
        }
        if overlap {
            self.pending = [0; 2];
        }
        let [mut ready, waiting] = self.pending;
        self.pending = [waiting, if overlap { 0 } else { rising | activated }];
        self.held = (self.held | (ready & previous)) & down;
        if !host {
            // Flush on disconnect, except where a second press needs
            // an intervening up poll after a released tap.
            let flush = !(self.tap | (ready & rising));
            self.held |= down & flush;
            ready |= waiting & flush;
            self.pending[0] &= !flush;
            self.pending[1] &= !flush;
        }
        self.tap = ready & !self.held;
        pad.buttons = (self.held | self.tap) & !(Self::L2 | Self::R2);
        let triggers = [(Self::L2, &mut pad.left_trigger), (Self::R2, &mut pad.right_trigger)];
        for (i, (bit, level)) in triggers.into_iter().enumerate() {
            let last = self.peaks[i];
            self.peaks[i] = if rising & bit != 0 { *level } else { last.max(*level) };
            // Publish the pending peak once even if a fast release is
            // still partway down. Subsequent held samples stay live.
            if ready & self.held & bit != 0 {
                *level = self.peaks[i];
            } else if self.held & bit == 0 {
                *level = if self.tap & bit != 0 {
                    last
                } else if previous & down & (self.pending[0] | self.pending[1]) & bit != 0 {
                    // Do not insert a false release while checking a slow squeeze.
                    self.output[i]
                } else {
                    0.0
                };
            }
            self.output[i] = if self.tap & bit == 0 { *level } else { 0.0 };
        }
    }
}

#[derive(Default)]
struct AutoHid {
    id: Option<u64>,
    presses: HidPresses,
    slots: [HostOverlap; PADS],
    /// Last active host for rumble, or None for the reporting HID pad.
    host: Option<usize>,
}

impl AutoHid {
    #[cfg(test)]
    fn sample(
        &mut self,
        mode: playstation::Mode,
        pads: &[Option<PadState>; PADS],
        ps_slots: &[bool; PADS],
        read: impl FnOnce(&mut Vec<(u64, PadState)>),
    ) -> Vec<(u64, PadState)> {
        let mut reports = Vec::new();
        self.sample_into(mode, pads, ps_slots, &mut reports, read);
        reports
    }

    /// Keep sampling beside idle hosts (#862). SDL can still list a PlayStation
    /// pad despite the exclusion hints (#4722). Native needs the first HID
    /// report before select_host_pads and motor_targets can switch away from SDL.
    fn sample_into(
        &mut self,
        mode: playstation::Mode,
        pads: &[Option<PadState>; PADS],
        ps_slots: &[bool; PADS],
        reports: &mut Vec<(u64, PadState)>,
        read: impl FnOnce(&mut Vec<(u64, PadState)>),
    ) {
        use playstation::Mode;
        reports.clear();
        let sample_hid = match mode {
            Mode::Off => false,
            Mode::Native => true,
            Mode::Auto | Mode::Both => !ps_slots.contains(&true),
        };
        if sample_hid {
            read(reports);
        }
        if mode == Mode::Auto {
            self.route(pads, reports.first_mut());
        } else {
            *self = Self::default();
        }
    }

    fn route(&mut self, pads: &[Option<PadState>; PADS], report: Option<&mut (u64, PadState)>) {
        let id = report.as_ref().map(|r| r.0);
        let changed = self.id != id;
        if changed {
            self.id = id;
            self.presses = HidPresses::default();
        }
        let mut overlap = false;
        let mut pressed = None;
        let mut moved = None;
        for (index, (slot, pad)) in self.slots.iter_mut().zip(pads).enumerate() {
            let Some(pad) = *pad else {
                *slot = HostOverlap::default();
                if self.host == Some(index) {
                    self.host = None;
                }
                continue;
            };
            if pad.pressed() && !slot.previous.is_some_and(|old| old.pressed()) {
                moved = Some(index);
            }
            overlap |= slot.recent != 0;
            // Discovery and recovery can miss the host edge entirely.
            // Only disqualify controls already down on that first report.
            if slot.sample(pad) || (changed && id.is_some() && slot.held(pad)) {
                overlap = true;
                pressed = Some(index);
            }
        }
        self.host = pressed.or(moved).or(self.host);
        if let Some((_, hid)) = report {
            self.presses.sample(hid, pads.iter().any(Option::is_some), overlap);
            if pressed.is_none()
                && !self.presses.host_owns_trigger()
                && (hid.buttons != 0 || (!overlap && hid.pressed()))
            {
                self.host = None;
            }
        }
    }
}

fn joined_input(mode: playstation::Mode, pads: &[Option<PadState>; PADS], hid: Option<PadState>) -> PadState {
    let physical = merged(pads);
    match (mode, hid) {
        (_, None) => physical,
        (playstation::Mode::Auto, Some(ps)) => merged(&[Some(physical), Some(ps)]),
        (_, Some(ps)) => with_keys(physical, &ps),
    }
}

/// The current physical-pad aircraft actions for the title's input-update thread.
/// Publish zero on every poll outside the remap, including disconnects.
static AIRCRAFT_PAD_ACTIONS: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
pub(crate) struct AircraftPadInput {
    pub yaw_left: bool,
    pub yaw_right: bool,
    pub fire: bool,
}

pub(crate) fn aircraft_pad_input() -> AircraftPadInput {
    let buttons = AIRCRAFT_PAD_ACTIONS.load(Ordering::Acquire);
    AircraftPadInput {
        yaw_left: buttons & LEFT_SHOULDER != 0,
        yaw_right: buttons & RIGHT_SHOULDER != 0,
        fire: buttons & A != 0,
    }
}

#[derive(Clone, Copy, Default)]
struct AircraftPadWheel {
    x_held: bool,
    wheel_held_by_x: bool,
    wheel_open: bool,
    rb_held: bool,
    rb_wait_release: bool,
}

impl AircraftPadWheel {
    /// GameInput uses the same positions for Xbox X/Y/RB and PlayStation
    /// Square/Triangle/R1. Keep the wheel opener held and require R1/RB to
    /// release before changing between yaw and the items tab.
    fn route(&mut self, pad: Option<&mut PadState>, fire_ready: bool, wheel_open: bool) -> u32 {
        let Some(pad) = pad else {
            *self = Self::default();
            return 0;
        };
        let x_held = pad.buttons & X != 0;
        self.wheel_held_by_x = x_held && (self.wheel_held_by_x || (!wheel_open && !self.x_held));
        self.x_held = x_held;

        if self.wheel_open != wheel_open {
            self.rb_wait_release |= self.rb_held;
        }
        self.rb_held = pad.buttons & RIGHT_SHOULDER != 0;
        self.rb_wait_release &= self.rb_held;
        self.wheel_open = wheel_open;
        if self.rb_wait_release {
            pad.buttons &= !RIGHT_SHOULDER;
        }

        let actions = if wheel_open {
            pad.buttons &= !LEFT_SHOULDER;
            0
        } else {
            let actions = pad.buttons & (BUMPERS | if fire_ready { A } else { 0 });
            pad.buttons &= !(BUMPERS | X);
            actions
        };
        if self.wheel_held_by_x {
            pad.buttons = (pad.buttons & !X) | LEFT_SHOULDER;
        }
        actions
    }
}

#[derive(Default)]
struct AircraftPadRouting {
    host: [AircraftPadWheel; PADS],
    hid: AircraftPadWheel,
    hid_id: Option<u64>,
}

impl AircraftPadRouting {
    /// Route each selected controller before combining its buttons with other
    /// devices. A hold on one controller cannot become the other's wheel hold.
    fn route(
        &mut self,
        pads: &mut [Option<PadState>; PADS],
        hid: &mut Option<(u64, PadState)>,
        fire_ready: bool,
        wheel_open: bool,
    ) -> u32 {
        let hid_id = hid.as_ref().map(|&(id, _)| id);
        if self.hid_id != hid_id {
            self.hid = AircraftPadWheel::default();
            self.hid_id = hid_id;
        }
        let mut actions = self.hid.route(hid.as_mut().map(|(_, pad)| pad), fire_ready, wheel_open);
        for (pad, wheel) in pads.iter_mut().zip(&mut self.host) {
            actions |= wheel.route(pad.as_mut(), fire_ready, wheel_open);
        }
        actions
    }
}

#[cfg(test)]
#[test]
fn aircraft_pad_can_fire_and_yaw_together_without_consuming_confirm_or_cancel() {
    let mut pads = [
        Some(PadState { buttons: LEFT_SHOULDER | X, left_x: 0.5, ..PadState::default() }),
        Some(PadState { buttons: RIGHT_SHOULDER, right_trigger: 0.75, ..PadState::default() }),
        Some(PadState { buttons: A | B | RIGHT_SHOULDER, ..PadState::default() }),
        Some(PadState { buttons: BUMPERS | A | X | B, ..PadState::default() }),
    ];
    let mut routing = AircraftPadRouting::default();
    assert_eq!(routing.route(&mut pads, &mut None, true, false), BUMPERS | A);
    assert_eq!(pads[0].unwrap().buttons, LEFT_SHOULDER);
    assert_eq!(pads[0].unwrap().left_x, 0.5);
    assert_eq!(pads[1].unwrap().buttons, 0);
    assert_eq!(pads[1].unwrap().right_trigger, 0.75);
    assert_eq!(pads[2].unwrap().buttons, A | B);
    assert_eq!(pads[3].unwrap().buttons, A | B | LEFT_SHOULDER);
    pads[2] = Some(PadState { buttons: B, ..PadState::default() });
    let mut pads = [None, None, pads[2], None];
    assert_eq!(routing.route(&mut pads, &mut None, true, false), 0);
    assert_eq!(pads[2].unwrap().buttons, B);
}

#[cfg(test)]
#[test]
fn aircraft_pad_keeps_confirm_and_cancel_when_native_fire_is_unavailable() {
    let sample = Some(PadState { buttons: A | X | B, ..PadState::default() });
    let mut pads = [sample, None, None, None];
    let mut routing = AircraftPadRouting::default();
    assert_eq!(routing.route(&mut pads, &mut None, false, false), 0);
    assert_eq!(pads[0].unwrap().buttons, A | B | LEFT_SHOULDER);
}

#[cfg(test)]
#[test]
fn dualsense_aircraft_routes_usb_bluetooth_and_sdl_button_positions() {
    use playstation::{Mode, Sony};

    for (transport, buttons, mode, direct) in [
        (false, 8, Mode::Native, true),
        (true, 9, Mode::Auto, true),
        (true, 9, Mode::Both, true),
        (false, 8, Mode::Auto, false), // a PlayStation pad delivered by SDL
    ] {
        let decode = |face: u8, shoulders: u8| {
            let mut report = [128; 16];
            report[0] = if transport { 0x31 } else { 0x01 };
            report[buttons] = face | 8; // neutral D-pad
            report[buttons + 1] = shoulders;
            report[buttons + 2] = 0;
            playstation::parse(Sony::DualSense, &report, transport).unwrap()
        };
        let mut routing = AircraftPadRouting::default();
        let mut poll = |face, shoulders, wheel_open| {
            let sample = decode(face, shoulders);
            let mut pads = [None; PADS];
            let mut hid = direct.then_some((42, sample));
            if !direct {
                pads[0] = Some(sample);
            }
            let activity = host_activity(&pads, &[true, false, false, false]);
            assert_eq!(select_host_pads(mode, &mut pads, activity, hid.map(|(_, pad)| pad)),
                Some(LastInput::PlayStationPad));
            let actions = routing.route(&mut pads, &mut hid, true, wheel_open);
            let output = joined_input(mode, &pads, hid.map(|(_, pad)| pad));
            assert_eq!(output.left_trigger, sample.left_trigger);
            assert_eq!(output.right_trigger, sample.right_trigger);
            (output.buttons, actions)
        };
        assert_eq!(poll(0x60, 3, false), (A | B, A | BUMPERS)); // Cross, Circle, L1, R1
        assert_eq!(poll(0x10, 0, false), (LEFT_SHOULDER, 0)); // Square opens the wheel
        assert_eq!(poll(0x90, 2, true), (LEFT_SHOULDER | Y | RIGHT_SHOULDER, 0));
        assert_eq!(poll(0, 3, true), (RIGHT_SHOULDER, 0)); // Square releases with L1 held
        assert_eq!(poll(0, 3, false), (0, LEFT_SHOULDER)); // old R1 hold cannot yaw yet
        assert_eq!(poll(0x10, 0, true), (X, 0)); // Square in a wheel opened from Tab
        assert_eq!(poll(0, 2, false), (0, RIGHT_SHOULDER));
    }
}

#[cfg(test)]
#[test]
fn aircraft_hid_wheel_hold_does_not_survive_a_new_controller() {
    let mut routing = AircraftPadRouting::default();
    let mut pads = [None; PADS];
    let square = PadState { buttons: X, ..PadState::default() };
    let mut hid = Some((1, square));
    assert_eq!(routing.route(&mut pads, &mut hid, true, false), 0);
    assert_eq!(hid.unwrap().1.buttons, LEFT_SHOULDER);
    hid = Some((2, square));
    assert_eq!(routing.route(&mut pads, &mut hid, true, true), 0);
    assert_eq!(hid.unwrap().1.buttons, X);
}

#[cfg(test)]
#[test]
fn aircraft_x_holds_and_releases_the_weapon_wheel_even_with_lb_down() {
    let mut poll = aircraft_wheel_test_poll();
    assert_eq!(poll(X, false), (LEFT_SHOULDER, 0));
    assert_eq!(poll(X | LEFT_SHOULDER | A | Y | RIGHT_SHOULDER, true), (LEFT_SHOULDER | A | Y | RIGHT_SHOULDER, 0));
    assert_eq!(poll(LEFT_SHOULDER, true), (0, 0));
    assert_eq!(poll(LEFT_SHOULDER, false), (0, LEFT_SHOULDER));
}

#[cfg(test)]
#[test]
fn aircraft_wheel_opened_by_tab_keeps_consumable_and_tab_inputs() {
    let mut poll = aircraft_wheel_test_poll();
    assert_eq!(poll(RIGHT_SHOULDER, false), (0, RIGHT_SHOULDER));
    assert_eq!(poll(X | Y | RIGHT_SHOULDER, true), (X | Y, 0));
    assert_eq!(poll(X | Y, true), (X | Y, 0));
    assert_eq!(poll(X | RIGHT_SHOULDER, true), (X | RIGHT_SHOULDER, 0));
    assert_eq!(poll(X | RIGHT_SHOULDER, false), (0, 0));
    assert_eq!(poll(0, false), (0, 0));
    assert_eq!(poll(X | RIGHT_SHOULDER, false), (LEFT_SHOULDER, RIGHT_SHOULDER));
}

#[cfg(test)]
fn aircraft_wheel_test_poll() -> impl FnMut(u32, bool) -> (u32, u32) {
    let mut wheel = AircraftPadWheel::default();
    move |buttons, wheel_open| {
        let mut pad = PadState { buttons, right_x: 0.6, ..PadState::default() };
        let actions = wheel.route(Some(&mut pad), true, wheel_open);
        assert_eq!(pad.right_x, 0.6);
        (pad.buttons, actions)
    }
}

/// The chosen buttons come first and "Aircraft bumper yaw" works on what they
/// press, as in a poll: with it on (`true`) and off.
#[cfg(test)]
mod aircraft_remap_tests {
    use super::*;

    const L1: usize = 4;
    const R1: usize = 5;
    const SQUARE: usize = 2;
    const CIRCLE: usize = 1;

    struct Poll {
        wanted: [usize; 16],
        remaps: remap::PadRemaps,
        routing: AircraftPadRouting,
        yaw: bool,
    }

    impl Poll {
        fn swapped(yaw: bool, a: usize, b: usize) -> Self {
            let mut wanted = std::array::from_fn(|at| at);
            wanted.swap(a, b);
            Self { wanted, remaps: Default::default(), routing: Default::default(), yaw }
        }

        /// What two pads holding `buttons` give the title, and the actions.
        fn pads(&mut self, buttons: [u32; 2], wheel_open: bool, f10: bool) -> ([u32; 2], u32) {
            let mut pads = [None; PADS];
            for (pad, buttons) in pads.iter_mut().zip(buttons) {
                *pad = Some(PadState { buttons, ..Default::default() });
            }
            self.remaps.apply(&self.wanted, &mut pads, &mut None, (!f10).then_some(0), f10, || true);
            if f10 {
                self.routing = Default::default();
                return ([0; 2], 0);
            }
            let actions = if self.yaw { self.routing.route(&mut pads, &mut None, true, wheel_open) } else { 0 };
            ([pads[0].unwrap().buttons, pads[1].unwrap().buttons], actions)
        }

        fn one(&mut self, buttons: u32, wheel_open: bool) -> (u32, u32) {
            let (pads, actions) = self.pads([buttons, 0], wheel_open, false);
            (pads[0], actions)
        }
    }

    #[test]
    fn swapped_bumpers_swap_the_yaw() {
        let mut on = Poll::swapped(true, L1, R1);
        assert_eq!(on.one(LEFT_SHOULDER, false), (0, RIGHT_SHOULDER));
        assert_eq!(on.one(0, false), (0, 0));
        assert_eq!(on.one(RIGHT_SHOULDER | A, false), (A, LEFT_SHOULDER | A));
        let mut off = Poll::swapped(false, L1, R1);
        assert_eq!(off.one(LEFT_SHOULDER, false), (RIGHT_SHOULDER, 0));
        assert_eq!(off.one(RIGHT_SHOULDER | A, false), (LEFT_SHOULDER | A, 0));
    }

    #[test]
    fn a_bumper_that_presses_square_opens_and_holds_the_wheel() {
        let mut on = Poll::swapped(true, L1, SQUARE);
        assert_eq!(on.one(LEFT_SHOULDER, false), (LEFT_SHOULDER, 0));
        // Square is a bumper now: it neither closes the wheel nor yaws in it.
        assert_eq!(on.one(LEFT_SHOULDER | X | Y, true), (LEFT_SHOULDER | Y, 0));
        assert_eq!(on.one(X, true), (0, 0));
        assert_eq!(on.one(X, false), (0, LEFT_SHOULDER));
        let mut off = Poll::swapped(false, L1, SQUARE);
        assert_eq!(off.one(LEFT_SHOULDER, false), (X, 0));
        assert_eq!(off.one(X, false), (LEFT_SHOULDER, 0));
    }

    #[test]
    fn a_square_that_presses_circle_leaves_the_wheel_to_circle() {
        let mut on = Poll::swapped(true, SQUARE, CIRCLE);
        assert_eq!(on.one(X, false), (B, 0));
        assert_eq!(on.one(B, false), (LEFT_SHOULDER, 0));
        assert_eq!(on.one(B | X, true), (LEFT_SHOULDER | B, 0));
        let mut off = Poll::swapped(false, SQUARE, CIRCLE);
        assert_eq!(off.one(X, false), (B, 0));
        assert_eq!(off.one(B, false), (X, 0));
    }

    #[test]
    fn one_pad_holding_the_wheel_is_not_the_other_holding_it() {
        let mut on = Poll::swapped(true, L1, R1);
        assert_eq!(on.pads([X, 0], false, false), ([LEFT_SHOULDER, 0], 0));
        // The second pad's Square, in a wheel already open, uses an item.
        assert_eq!(on.pads([X, X | LEFT_SHOULDER], true, false), ([LEFT_SHOULDER, X | RIGHT_SHOULDER], 0));
        assert_eq!(on.pads([0, X], true, false), ([0, X], 0));
        let mut off = Poll::swapped(false, L1, R1);
        assert_eq!(off.pads([X, LEFT_SHOULDER], false, false), ([X, RIGHT_SHOULDER], 0));
    }

    #[test]
    fn a_button_held_while_f10_closes_does_nothing_until_it_is_let_go() {
        for yaw in [true, false] {
            let mut poll = Poll::swapped(yaw, L1, R1);
            poll.pads([LEFT_SHOULDER, 0], false, true);
            for _ in 0..2 {
                assert_eq!(poll.one(LEFT_SHOULDER, false), (0, 0), "{yaw}");
            }
            assert_eq!(poll.one(0, false), (0, 0));
            let pressed = if yaw { (0, RIGHT_SHOULDER) } else { (RIGHT_SHOULDER, 0) };
            assert_eq!(poll.one(LEFT_SHOULDER, false), pressed, "{yaw}");
        }
    }
}

fn aircraft_pad_in_context(pad: PadState, keys: &[KeyState], wheel_open: bool) -> bool {
    use crate::{mouselook, native_actions, vehicle::{self, Seat}};
    pad.buttons & AIRCRAFT_STYLE_BUTTONS != 0
        && pad.buttons & DOWN == 0
        && !f10_open()
        && !larp_gpu::pipeline::holding_input()
        && native_actions::aircraft_yaw_bound()
        && mnk::aircraft_bumper_yaw_requested(keys)
        && native_actions::our_window_in_front()
        && mouselook::menu_or_paused().is_none()
        && vehicle::seat() == Seat::AircraftPilot
        && !vehicle::is_cinematic_camera_active()
        && (wheel_open || native_actions::right_stick_context(|| Seat::AircraftPilot) != native_actions::StickContext::Minigame)
}

fn host_activity(pads: &[Option<PadState>; PADS], ps_slots: &[bool; PADS]) -> Option<LastInput> {
    let mut activity = None;
    for (pad, &is_ps) in pads.iter().zip(ps_slots) {
        if pad.is_some_and(|p| p.pressed()) {
            if is_ps {
                return Some(LastInput::PlayStationPad);
            }
            activity = Some(LastInput::Pad);
        }
    }
    activity
}

// Select both state and activity. An idle HID pad still owns input in
// Native mode, so a virtual counterpart cannot take over the menu cursor.
fn select_host_pads(
    mode: playstation::Mode,
    pads: &mut [Option<PadState>; PADS],
    mut activity: Option<LastInput>,
    hid: Option<PadState>,
) -> Option<LastInput> {
    if mode == playstation::Mode::Native && hid.is_some() {
        pads.fill(None);
        activity = None;
    }
    if hid.is_some_and(|pad| pad.pressed()) {
        return Some(LastInput::PlayStationPad);
    }
    activity
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotorTarget {
    Host(usize),
    Hid(u64),
}

impl AutoHid {
    fn motor_targets(
        &self,
        mode: playstation::Mode,
        pads: &[Option<PadState>; PADS],
        reports: &[(u64, PadState)],
        targets: &mut Vec<MotorTarget>,
    ) {
        use playstation::Mode;
        targets.clear();
        if mode == Mode::Auto {
            // The first HID report supplies input. Do not also vibrate
            // a second HID pad, an idle host or the virtual counterpart.
            if let Some(slot) = self.host {
                targets.push(MotorTarget::Host(slot));
            } else if let Some(&(id, _)) = reports.first() {
                targets.push(MotorTarget::Hid(id));
            } else if let Some(slot) = pads.iter().position(Option::is_some) {
                targets.push(MotorTarget::Host(slot));
            }
            return;
        }
        if mode != Mode::Native || reports.is_empty() {
            targets.extend((0..PADS).map(MotorTarget::Host));
        }
        targets.extend(reports.iter().map(|&(id, _)| MotorTarget::Hid(id)));
    }
}

/// The motors while the keyboard and mouse are in use: stopped once as they
/// take over, then left still; the title's newest request is kept and sent
/// as soon as the pad is touched again.
#[derive(Default)]
struct PadAside {
    aside: bool,
    held: Option<Motors>,
}

impl PadAside {
    /// What to send now of `asked` (`None`: nothing new), with the keyboard
    /// in use or not.
    fn request(&mut self, keyboard: bool, asked: Option<Motors>) -> Option<Motors> {
        if keyboard {
            if asked.is_some() {
                self.held = asked;
            }
            let stop = !self.aside;
            self.aside = true;
            return stop.then_some(Motors::default());
        }
        let held = self.held.take();
        if std::mem::take(&mut self.aside) { asked.or(held) } else { asked }
    }
}

#[test]
fn the_motors_stop_for_the_keyboard_and_come_back_with_the_pad() {
    let mut aside = PadAside::default();
    let (first, newest) = (Motors(0x1_0000_1234), Motors(0x1_ffff_0000));
    assert_eq!(aside.request(false, Some(first)), Some(first));
    assert_eq!(aside.request(false, None), None);
    // The keyboard takes over: one stop, then nothing while the title asks.
    assert_eq!(aside.request(true, None), Some(Motors::default()));
    assert_eq!(aside.request(true, Some(first)), None);
    assert_eq!(aside.request(true, Some(newest)), None);
    assert_eq!(aside.request(true, None), None);
    // The pad again: the newest request at once, then as before.
    assert_eq!(aside.request(false, None), Some(newest));
    assert_eq!(aside.request(false, None), None);
    assert_eq!(aside.request(false, Some(first)), Some(first));
    // A request on the very poll the pad comes back is the one sent.
    assert_eq!(aside.request(true, Some(newest)), Some(Motors::default()));
    assert_eq!(aside.request(false, Some(first)), Some(first));
    // Nothing asked while the keyboard was in use: nothing to send back.
    assert_eq!(aside.request(true, None), Some(Motors::default()));
    assert_eq!(aside.request(false, None), None);
}

/// The output thread stops every departed target before starting any
/// replacement, even when the title has not submitted a new request. A pad
/// that takes over without a new request gets `playing`, what the others
/// were sent last, at once.
fn motor_updates(
    previous: &[MotorTarget],
    current: &[MotorTarget],
    request: Option<Motors>,
    playing: Motors,
    mut send: impl FnMut(MotorTarget, Motors),
) {
    for &target in previous {
        if !current.contains(&target) {
            send(target, Motors::default());
        }
    }
    if let Some(wanted) = request {
        for &target in current {
            send(target, wanted);
        }
    } else if playing != Motors::default() {
        for &target in current {
            if !previous.contains(&target) {
                send(target, playing);
            }
        }
    }
}

/// Leaves of `targets` the pads of the kind used last: an Xbox or other pad
/// when one was (the first of them unless more already were targets), the
/// PlayStation pad when it was, so that only the pad in hand vibrates. With
/// nothing used yet, or the pad used last gone, they stay as they were. The
/// keyboard and mouse stop them all ([`PadAside`]).
fn follow_pad_in_use(
    targets: &mut Vec<MotorTarget>,
    last: Option<LastInput>,
    pads: &[Option<PadState>; PADS],
    ps_slots: &[bool; PADS],
    hid: Option<u64>,
) {
    let other = |slot: usize| pads[slot].is_some() && !ps_slots[slot];
    match last {
        Some(LastInput::Pad) if (0..PADS).any(other) => {
            targets.retain(|target| matches!(*target, MotorTarget::Host(slot) if other(slot)));
            if targets.is_empty() {
                targets.extend((0..PADS).find(|&slot| other(slot)).map(MotorTarget::Host));
            }
        }
        Some(LastInput::PlayStationPad) => {
            let mut kept: Vec<_> =
                targets.iter().copied().filter(|target| !matches!(*target, MotorTarget::Host(slot) if other(slot))).collect();
            if kept.is_empty() {
                kept.extend(hid.map(MotorTarget::Hid));
            }
            if kept.is_empty() {
                kept.extend((0..PADS).find(|&slot| pads[slot].is_some() && ps_slots[slot]).map(MotorTarget::Host));
            }
            if !kept.is_empty() {
                *targets = kept;
            }
        }
        _ => {}
    }
}

#[test]
fn only_the_pad_in_hand_vibrates() {
    use MotorTarget::{Hid, Host};
    let mut pads = [None; PADS];
    let mut ps_slots = [false; PADS];
    // An Xbox pad on slot 1, a DualSense over HID and also on slot 2 (SDL).
    pads[1] = Some(PadState::default());
    pads[2] = Some(PadState::default());
    ps_slots[2] = true;
    let follow = |targets: &[MotorTarget], last| {
        let mut targets = targets.to_vec();
        follow_pad_in_use(&mut targets, last, &pads, &ps_slots, Some(7));
        targets
    };
    let pad = Some(LastInput::Pad);
    let playstation = Some(LastInput::PlayStationPad);
    // Auto picked the DualSense: the Xbox pad in hand takes it over.
    assert_eq!(follow(&[Hid(7)], pad), [Host(1)]);
    // Every pad a target (Both, Off): the kind in hand alone.
    let all = [Host(0), Host(1), Host(2), Host(3), Hid(7)];
    assert_eq!(follow(&all, pad), [Host(1)]);
    assert_eq!(follow(&all, playstation), [Host(0), Host(2), Host(3), Hid(7)]);
    // Auto picked the Xbox pad: the DualSense in hand takes it over.
    assert_eq!(follow(&[Host(1)], playstation), [Hid(7)]);
    // Nothing used yet, or the keyboard: as Auto chose.
    assert_eq!(follow(&[Hid(7)], None), [Hid(7)]);
    assert_eq!(follow(&[Hid(7)], Some(LastInput::KeyboardMouse)), [Hid(7)]);
    // The Xbox pad gone: the DualSense stays.
    pads[1] = None;
    let mut targets = vec![Hid(7)];
    follow_pad_in_use(&mut targets, pad, &pads, &ps_slots, Some(7));
    assert_eq!(targets, [Hid(7)]);
}

#[test]
fn only_explicit_native_samples_hid_beside_an_sdl_playstation_pad() {
    use playstation::Mode;
    let mut auto = AutoHid::default();
    let mut pads = [None; PADS];
    pads[PADS - 1] = Some(PadState::default());
    let mut sampled = |mode, ps_slots| {
        let mut read = false;
        auto.sample(mode, &pads, &ps_slots, |_| read = true);
        read
    };
    let mut ps_slots = [false; PADS];
    assert!(!sampled(Mode::Off, ps_slots));
    for mode in [Mode::Auto, Mode::Both, Mode::Native] {
        assert!(sampled(mode, ps_slots));
    }
    ps_slots[PADS - 1] = true;
    for mode in [Mode::Off, Mode::Auto, Mode::Both] {
        assert!(!sampled(mode, ps_slots));
    }
    assert!(sampled(Mode::Native, ps_slots));
}

#[cfg(test)]
mod auto_hid_tests {
    use super::playstation::Mode;
    use super::*;

    fn pad(buttons: u32) -> PadState {
        PadState { buttons, ..Default::default() }
    }

    #[test]
    fn native_with_sdl_playstation_falls_back_only_while_hid_is_silent() {
        use MotorTarget::{Hid, Host};
        let mut auto = AutoHid::default();
        let mut reports = Vec::new();
        let mut targets = Vec::new();
        let mut ps_slots = [false; PADS];
        ps_slots[0] = true;
        let mut read = |buttons: Option<u32>| {
            let mut pads = [None; PADS];
            pads[0] = Some(pad(B));
            auto.sample_into(Mode::Native, &pads, &ps_slots, &mut reports, |out| {
                out.extend(buttons.map(|bits| (42, pad(bits))));
            });
            auto.motor_targets(Mode::Native, &pads, &reports, &mut targets);
            let hid = reports.first().map(|&(_, state)| state);
            let activity = host_activity(&pads, &ps_slots);
            let prompt = select_host_pads(Mode::Native, &mut pads, activity, hid);
            let input = joined_input(Mode::Native, &pads, hid);
            (input.buttons, prompt, targets.clone())
        };
        let ps = Some(LastInput::PlayStationPad);
        let hosts = vec![Host(0), Host(1), Host(2), Host(3)];
        assert_eq!(read(None), (B, ps, hosts.clone()));
        assert_eq!(read(Some(VIEW)), (VIEW, ps, vec![Hid(42)]));
        assert_eq!(read(Some(0)), (0, None, vec![Hid(42)]));
        assert_eq!(read(None), (B, ps, hosts));
        assert_eq!(read(Some(VIEW)), (VIEW, ps, vec![Hid(42)]));
    }

    fn poll(auto: &mut AutoHid, host: Option<PadState>, hid: Option<(u64, PadState)>) -> Option<PadState> {
        let mut pads = [None; PADS];
        pads[PADS - 1] = host;
        let reports = auto.sample(Mode::Auto, &pads, &[false; PADS], |out| out.extend(hid));
        reports.first().map(|&(_, state)| state)
    }

    #[test]
    fn late_host_translation_cancels_a_released_tap() {
        let mut auto = AutoHid::default();
        let mut seen = Vec::new();
        for (host, hid) in [(0, A), (0, 0), (B, 0), (0, 0)] {
            let routed = poll(&mut auto, Some(pad(host)), Some((1, pad(hid))));
            seen.push(host | routed.unwrap_or_default().buttons);
        }
        assert_eq!(seen, [0, 0, B, 0]);
    }

    #[test]
    fn host_press_before_the_first_report_still_counts() {
        for gap in 0..=1 {
            let mut auto = AutoHid::default();
            poll(&mut auto, Some(pad(B)), None);
            for _ in 0..gap {
                poll(&mut auto, Some(pad(0)), None);
            }
            for hid in [A, 0, 0, 0] {
                let routed = poll(&mut auto, Some(pad(0)), Some((1, pad(hid))));
                assert_eq!(routed.unwrap_or_default().buttons, 0);
            }
        }
    }

    #[test]
    fn host_trigger_press_can_be_a_remap() {
        let mut auto = AutoHid::default();
        for (rt, hid) in [(0.0, 0), (0.0, A), (1.0, A), (1.0, A), (0.0, A), (0.0, 0)] {
            let host = PadState { right_trigger: rt, ..pad(0) };
            let routed = poll(&mut auto, Some(host), Some((1, pad(hid))));
            assert_eq!(routed.unwrap_or_default().buttons, 0);
        }
    }

    #[test]
    fn remapped_trigger_stays_with_host_until_physical_release() {
        for skew in -2..=2 {
            let mut auto = AutoHid::default();
            let mut pads = [None; PADS];
            let mut targets = Vec::new();
            let mut reports = Vec::new();
            for tick in 0..12 {
                let host = if (3 + skew..9).contains(&tick) { B } else { 0 };
                pads[2] = Some(pad(host));
                let rt = if (3..10).contains(&tick) { 0.8 } else { 0.0 };
                let hid = PadState { right_trigger: rt, ..pad(0) };
                auto.sample_into(Mode::Auto, &pads, &[false; PADS], &mut reports, |out| {
                    out.push((1, hid));
                });
                assert_eq!(reports.len(), 1);
                let input = joined_input(Mode::Auto, &pads, Some(reports[0].1));
                assert_eq!(input, pad(host), "skew {skew}, tick {tick}");
                auto.motor_targets(Mode::Auto, &pads, &reports, &mut targets);
                if host == B {
                    assert_eq!(targets, [MotorTarget::Host(2)], "skew {skew}, tick {tick}");
                }
            }
        }
    }

    #[test]
    fn held_remap_keeps_rumble_past_the_overlap_window() {
        let mut auto = AutoHid::default();
        let stick = PadState { right_x: 0.7, ..pad(0) };
        let hid = PadState { right_trigger: 1.0, ..stick };
        for tick in 0..6 {
            assert_eq!(poll(&mut auto, Some(pad(B)), Some((1, hid))), Some(stick));
            assert_eq!(auto.host, Some(PADS - 1), "tick {tick}");
        }
        assert_eq!(poll(&mut auto, Some(pad(0)), Some((1, stick))), Some(stick));
        assert_eq!(auto.host, None);
    }

    #[test]
    fn gradual_squeeze_yields_to_a_remap_near_the_activity_threshold() {
        for delay in 0..=2 {
            let mut auto = AutoHid::default();
            for (tick, rt) in [0.05, 0.15, 0.30, 0.60, 0.90, 1.0, 0.50, 0.0].into_iter().enumerate() {
                let host = if (2 + delay..6).contains(&tick) { B } else { 0 };
                let hid = PadState { right_trigger: rt, ..pad(0) };
                let routed = poll(&mut auto, Some(pad(host)), Some((1, hid))).unwrap();
                assert_eq!(routed.right_trigger, 0.0, "delay {delay}, tick {tick}");
                if tick >= 2 + delay {
                    assert_eq!(auto.host, Some(PADS - 1));
                }
            }
        }
    }

    #[test]
    fn accepted_trigger_keeps_a_peak_even_before_full_release() {
        for lead in 0..=5 {
            for fall in [0.0, 0.05, 0.3, 0.75] {
                let mut auto = AutoHid::default();
                let host = Some(pad(0));
                let mut sample = |rt| {
                    let hid = PadState { right_trigger: rt, ..pad(0) };
                    poll(&mut auto, host, Some((1, hid))).unwrap().right_trigger
                };
                for _ in 0..lead {
                    sample(0.05);
                }
                let seen = [1.0, fall, fall, fall, 0.0].map(sample);
                assert_eq!(seen[2..], [1.0, fall, 0.0], "lead {lead}, fall {fall}");
            }
        }
    }

    #[test]
    fn rapid_trigger_taps_keep_the_release_between_distinct_peaks() {
        let mut auto = AutoHid::default();
        let seen = [0.9, 0.0, 0.4, 0.35, 0.0].map(|rt| {
            let hid = PadState { right_trigger: rt, ..pad(0) };
            poll(&mut auto, Some(pad(0)), Some((1, hid))).unwrap().right_trigger
        });
        assert_eq!(seen, [0.0, 0.0, 0.9, 0.0, 0.4]);
    }

    #[test]
    fn independent_squeeze_rearms_once_and_tracks_the_live_hold() {
        let mut auto = AutoHid::default();
        let seen = [0.1, 0.2, 0.2, 0.4, 0.6, 0.8, 0.1, 0.9, 0.0].map(|rt| {
            let hid = PadState { right_trigger: rt, ..pad(0) };
            poll(&mut auto, Some(pad(0)), Some((1, hid))).unwrap().right_trigger
        });
        assert_eq!(seen, [0.0, 0.0, 0.2, 0.2, 0.2, 0.8, 0.1, 0.9, 0.0]);
    }

    #[test]
    fn quick_trigger_release_replays_peak_without_carrying_it_into_the_next_tap() {
        let mut auto = AutoHid::default();
        let seen = [1.0, 0.05, 0.0, 0.3, 0.0, 0.0].map(|lt| {
            let hid = PadState { left_trigger: lt, ..pad(0) };
            poll(&mut auto, Some(pad(0)), Some((1, hid))).unwrap().left_trigger
        });
        assert_eq!(seen, [0.0, 0.0, 1.0, 0.0, 0.0, 0.3]);
    }

    #[test]
    fn independent_triggers_keep_live_levels_and_short_taps() {
        let mut auto = AutoHid::default();
        let wheel = Some(PadState { left_trigger: 1.0, ..pad(0) });
        for (lt, rt, expected_lt, expected_rt) in [
            (0.1, 0.6, 0.0, 0.0),
            (0.4, 0.0, 0.0, 0.0),
            (0.7, 0.2, 0.0, 0.6), // LT crossed the activity threshold last poll.
            (0.3, 0.0, 0.7, 0.0), // First accepted LT sample retains its peak.
            (0.0, 0.0, 0.0, 0.2),
        ] {
            let hid = PadState { left_trigger: lt, right_trigger: rt, ..pad(0) };
            let routed = poll(&mut auto, wheel, Some((1, hid))).unwrap();
            assert_eq!((routed.left_trigger, routed.right_trigger), (expected_lt, expected_rt));
        }
        let lone = PadState { left_trigger: 0.1, right_trigger: 0.9, ..pad(A) };
        assert_eq!(poll(&mut auto, None, Some((2, lone))), Some(lone));
    }

    #[test]
    fn already_held_host_owns_first_report_after_discovery_or_silence() {
        for recovering in [true, false] {
            let mut auto = AutoHid::default();
            if recovering {
                poll(&mut auto, Some(pad(0)), Some((1, pad(0))));
            }
            for _ in 0..3 {
                poll(&mut auto, Some(pad(B)), None);
            }
            let seen = [B, B, B, 0, 0, 0].map(|host| {
                poll(&mut auto, Some(pad(host)), Some((1, pad(A)))).unwrap().buttons
            });
            assert_eq!(seen, [0; 6], "recovering {recovering}");
            poll(&mut auto, Some(pad(0)), Some((1, pad(0))));
            for buttons in [0, 0, A] {
                assert_eq!(poll(&mut auto, Some(pad(0)), Some((1, pad(A)))), Some(pad(buttons)));
            }
        }
    }

    #[test]
    fn known_host_trigger_hold_only_blocks_controls_down_at_discovery() {
        let mut auto = AutoHid::default();
        let host = Some(PadState { right_trigger: 0.8, ..pad(0) });
        poll(&mut auto, Some(pad(0)), None);
        for _ in 0..3 {
            poll(&mut auto, host, None);
        }
        let seen = [A, A | X, A | X, A | X].map(|buttons| {
            poll(&mut auto, host, Some((1, pad(buttons)))).unwrap().buttons
        });
        assert_eq!(seen, [0, 0, 0, X]);
    }

    #[test]
    fn unplugging_host_between_two_taps_keeps_the_release() {
        let mut auto = AutoHid::default();
        let seen = [(true, A), (true, 0), (false, A), (false, 0), (false, 0), (false, 0)]
            .map(|(connected, hid)| {
                poll(&mut auto, connected.then(|| pad(0)), Some((1, pad(hid)))).unwrap().buttons
            });
        assert_eq!(seen, [0, 0, A, 0, A, 0]);
    }

    #[test]
    fn auto_keeps_the_stronger_stick_pair() {
        let center = 1.0 / 255.0;
        let mut auto = AutoHid::default();
        for (lx, buttons) in [(0.6, A), (0.2, 0)] {
            let host = PadState { left_x: lx, ..pad(0) };
            let hid = PadState { left_x: center, left_y: -center, ..pad(buttons) };
            for _ in 0..3 {
                let routed = poll(&mut auto, Some(host), Some((1, hid)));
                let input = joined_input(Mode::Auto, &[Some(host); PADS], routed);
                assert_eq!((input.left_x, input.left_y), (lx, 0.0));
            }
        }
    }

    #[test]
    fn unplugging_host_flushes_a_short_tap_once() {
        let mut auto = AutoHid::default();
        let seen = [(Some(pad(0)), A), (None, 0), (None, 0), (None, 0)].map(|(host, hid)| {
            poll(&mut auto, host, Some((1, pad(hid)))).unwrap_or_default().buttons
        });
        assert_eq!(seen, [0, A, 0, 0]);
    }

    fn updates(old: &[MotorTarget], new: &[MotorTarget], request: Option<Motors>) -> Vec<(MotorTarget, Motors)> {
        let mut out = Vec::new();
        motor_updates(old, new, request, Motors::default(), |target, command| out.push((target, command)));
        out
    }

    #[test]
    fn a_pad_that_takes_over_gets_what_plays_at_once() {
        use MotorTarget::{Hid, Host};
        let playing = Feedback::default().motors(12, 34);
        let mut out = Vec::new();
        motor_updates(&[Hid(5)], &[Host(1)], None, playing, |target, command| out.push((target, command)));
        assert_eq!(out, [(Hid(5), Motors::default()), (Host(1), playing)]);
        out.clear();
        // The same pads: nothing new to send.
        motor_updates(&[Host(1)], &[Host(1)], None, playing, |target, command| out.push((target, command)));
        assert!(out.is_empty());
    }

    #[test]
    fn auto_hid_takeover_stops_host_instead_of_duplicating_rumble() {
        use MotorTarget::{Hid, Host};
        let running = Feedback::default().motors(12, 34);
        let stop = Motors::default();
        assert_eq!(updates(&[Host(2)], &[Hid(5)], Some(running)), [(Host(2), stop), (Hid(5), running)]);
        assert_eq!(updates(&[Hid(5)], &[Host(2)], Some(running)), [(Hid(5), stop), (Host(2), running)]);
        assert_eq!(updates(&[Hid(5)], &[Hid(7)], None), [(Hid(5), stop)]);
        assert!(updates(&[Hid(7)], &[Hid(7)], None).is_empty());
    }

    #[test]
    fn idle_host_allows_hid_taps_and_axes() {
        let mut auto = AutoHid::default();
        let idle = Some(pad(0));
        let moved = PadState { left_x: 0.8, ..pad(A) };
        let first = poll(&mut auto, idle, Some((1, moved))).unwrap();
        assert_eq!((first.left_x, first.buttons), (0.8, 0));
        assert_eq!(poll(&mut auto, idle, Some((1, pad(0)))), idle);
        assert_eq!(poll(&mut auto, idle, Some((1, pad(0)))), Some(pad(A)));
        assert_eq!(poll(&mut auto, idle, Some((1, pad(0)))), idle);
        let wheel = Some(PadState { left_trigger: 1.0, left_x: 0.4, ..pad(0) });
        let mut auto = AutoHid::default();
        for _ in 0..2 {
            assert_eq!(poll(&mut auto, wheel, Some((1, pad(A)))), idle);
        }
        assert_eq!(poll(&mut auto, wheel, Some((1, pad(A)))), Some(pad(A)));
        assert_eq!(poll(&mut auto, wheel, Some((1, pad(0)))), idle);
        assert_eq!(auto.host, None); // A steady pedal cannot take rumble back.
    }

    #[test]
    fn two_quick_presses_stay_separate_beside_a_held_host_button() {
        let mut auto = AutoHid::default();
        let host = Some(pad(B));
        for _ in 0..3 {
            poll(&mut auto, host, Some((1, pad(0))));
        }
        let seen = [A, 0, A, 0, 0, 0].map(|buttons| {
            poll(&mut auto, host, Some((1, pad(buttons)))).unwrap().buttons
        });
        assert_eq!(seen, [0, 0, A, 0, A, 0]);
    }

    #[test]
    fn remapped_press_wins_even_one_poll_apart_and_never_leaks_on_release() {
        for (host, hid) in [
            ([B, B, 0, 0, 0], [A, A, A, 0, 0]),
            ([0, B, B, 0, 0], [A, A, 0, 0, 0]),
            ([B, 0, 0, 0, 0], [0, A, 0, 0, 0]),
            ([0, B, 0, 0, 0], [A, 0, 0, 0, 0]),
        ] {
            let mut auto = AutoHid::default();
            for (host, hid) in host.into_iter().zip(hid) {
                let routed = poll(&mut auto, Some(pad(host)), Some((1, pad(hid))));
                assert_eq!(routed.unwrap_or_default().buttons, 0);
                if host != 0 {
                    assert_eq!(auto.host, Some(PADS - 1));
                }
            }
        }
    }

    #[test]
    fn unrelated_overlap_rearms_without_disconnect_or_releasing_other_buttons() {
        let mut auto = AutoHid::default();
        let idle = Some(pad(0));
        assert_eq!(poll(&mut auto, Some(pad(B)), Some((1, pad(A)))), idle);
        for _ in 0..2 {
            assert_eq!(poll(&mut auto, idle, Some((1, pad(A)))), idle);
        }
        for _ in 0..2 {
            assert_eq!(poll(&mut auto, idle, Some((1, pad(A | X)))), idle);
        }
        assert_eq!(poll(&mut auto, idle, Some((1, pad(A | X)))), Some(pad(X)));
        poll(&mut auto, idle, Some((1, pad(0))));
        for _ in 0..2 {
            assert_eq!(poll(&mut auto, idle, Some((1, pad(A)))), idle);
        }
        assert_eq!(poll(&mut auto, idle, Some((1, pad(A)))), Some(pad(A)));
    }

    #[test]
    fn a_later_host_press_does_not_interrupt_an_accepted_hold() {
        let mut auto = AutoHid::default();
        for host in [0, 0, 0, B, B, 0] {
            let hid = poll(&mut auto, Some(pad(host)), Some((1, pad(A))));
            if host == B {
                assert_eq!(hid, Some(pad(A)));
            }
        }
        assert_eq!(poll(&mut auto, Some(pad(0)), Some((1, pad(0)))), Some(pad(0)));
    }

    #[test]
    fn reconnect_silence_and_slot_reuse_discard_stale_buttons() {
        let mut auto = AutoHid::default();
        let idle = Some(pad(0));
        poll(&mut auto, idle, Some((1, pad(A))));
        for _ in 0..3 {
            assert_eq!(poll(&mut auto, idle, Some((2, pad(0)))), idle);
        }
        poll(&mut auto, idle, Some((2, pad(A))));
        assert_eq!(poll(&mut auto, idle, None), None);
        for _ in 0..3 {
            assert_eq!(poll(&mut auto, idle, Some((2, pad(0)))), idle);
        }
        assert_eq!(poll(&mut auto, Some(pad(B)), Some((2, pad(A)))), idle);
        assert_eq!(poll(&mut auto, None, Some((2, pad(A)))), Some(pad(A)));
        assert_eq!(poll(&mut auto, idle, Some((2, pad(A)))), Some(pad(A)));
        assert_eq!(poll(&mut auto, idle, Some((2, pad(A)))), Some(pad(A)));
    }

    #[test]
    fn host_keeps_rumble_at_rest_until_independent_hid_activity() {
        let mut auto = AutoHid::default();
        let mut pads = [None; PADS];
        pads[0] = Some(pad(0));
        pads[2] = Some(pad(B));
        use MotorTarget::{Hid, Host};
        let mut sample = |pads: &[_; PADS], state| {
            let reports = auto.sample(Mode::Auto, pads, &[false; PADS], |out| out.extend([(1, state), (2, pad(0))]));
            let mut targets = Vec::new();
            auto.motor_targets(Mode::Auto, pads, &reports, &mut targets);
            targets
        };
        assert_eq!(sample(&pads, pad(A)), [Host(2)]);
        pads[2] = Some(pad(0));
        assert_eq!(sample(&pads, pad(0)), [Host(2)]);
        assert_eq!(sample(&pads, pad(0)), [Host(2)]);
        assert_eq!(sample(&pads, PadState { right_x: 0.8, ..pad(0) }), [Hid(1)]);
        assert_eq!(sample(&pads, pad(0)), [Hid(1)]);
        pads[2] = Some(pad(B));
        assert_eq!(sample(&pads, pad(A)), [Host(2)]);
        pads[2] = None; // A different idle slot remains.
        assert_eq!(sample(&pads, pad(0)), [Hid(1)]);
    }

    #[test]
    fn explicit_modes_and_sdl_do_not_replay_auto_buttons() {
        let mut auto = AutoHid::default();
        let pads = [Some(pad(0)); PADS];
        for mode in [Mode::Native, Mode::Both, Mode::Off, Mode::Auto] {
            poll(&mut auto, Some(pad(0)), Some((1, pad(A))));
            let reports = auto.sample(mode, &pads, &[mode == Mode::Auto; PADS], |out| {
                out.extend([(1, pad(X)), (2, pad(Y))]);
            });
            if matches!(mode, Mode::Native | Mode::Both) {
                assert_eq!(reports, [(1, pad(X)), (2, pad(Y))]);
            } else {
                assert!(reports.is_empty());
            }
            for _ in 0..3 {
                assert_eq!(poll(&mut auto, Some(pad(0)), Some((1, pad(0)))), Some(pad(0)));
            }
        }
    }

    #[test]
    fn native_takeover_stops_host_motors_once_and_respects_mute_on_fallback() {
        use MotorTarget::{Hid, Host};
        let auto = AutoHid::default();
        let mut targets = Vec::new();
        let hosts = [Host(0), Host(1), Host(2), Host(3)];
        let pads = [Some(pad(0)); PADS];
        auto.motor_targets(Mode::Off, &pads, &[], &mut targets);
        assert_eq!(targets, hosts);
        auto.motor_targets(Mode::Native, &pads, &[(1, pad(0))], &mut targets);
        assert_eq!(targets, [Hid(1)]);
        let stop = Motors::default();
        assert_eq!(updates(&hosts, &targets, None), hosts.map(|host| (host, stop)));
        assert!(updates(&targets, &targets, None).is_empty());
        auto.motor_targets(Mode::Native, &pads, &[], &mut targets);
        assert_eq!(targets, hosts);
        let mut expected = vec![(Hid(1), stop)];
        expected.extend(hosts.map(|host| (host, stop)));
        assert_eq!(updates(&[Hid(1)], &targets, Some(stop)), expected);
        auto.motor_targets(Mode::Both, &pads, &[(1, pad(0)), (2, pad(0))], &mut targets);
        assert_eq!(targets, [Host(0), Host(1), Host(2), Host(3), Hid(1), Hid(2)]);
    }
}

#[test]
fn prompts_follow_a_pad_pressed_or_moved_not_one_held_or_drifting() {
    use playstation::Mode;
    let mut motion = PadMotion::default();
    let none = [None; PADS];
    let ps = [false; PADS];
    let rest = PadState::default();
    // A pad that comes with a worn stick past the line, and stays there.
    let drift = PadState { right_x: 0.3, left_y: -0.28, ..rest };
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(drift)), None);
    for _ in 0..50 {
        assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(PadState { right_x: 0.34, ..drift })), None);
    }
    // A button, once; held, nothing more.
    let cross = PadState { buttons: A, ..drift };
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(cross)), Some(LastInput::PlayStationPad));
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(cross)), None);
    // A trigger floored and held: once.
    let floored = PadState { right_trigger: 1.0, ..drift };
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(floored)), Some(LastInput::PlayStationPad));
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(floored)), None);
    // Steering while it is held does tell.
    let steered = PadState { left_x: -0.6, ..floored };
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(steered)), Some(LastInput::PlayStationPad));
    // An Xbox pad in a host slot; a PlayStation one there goes first.
    let mut host = [None; PADS];
    host[1] = Some(rest);
    assert_eq!(motion.activity(Mode::Auto, &host, &ps, Some(steered)), None);
    host[1] = Some(PadState { buttons: B, ..rest });
    assert_eq!(motion.activity(Mode::Auto, &host, &ps, Some(steered)), Some(LastInput::Pad));
    host[2] = Some(rest);
    let _ = motion.activity(Mode::Auto, &host, &[false, false, true, false], Some(steered));
    host[1] = Some(rest);
    host[2] = Some(PadState { left_trigger: 0.8, ..rest });
    host[3] = Some(PadState { buttons: A, ..rest });
    assert_eq!(motion.activity(Mode::Auto, &host, &[false, false, true, false], Some(steered)), Some(LastInput::PlayStationPad));
    // In Native mode the HID pad owns input: the host's pads tell nothing.
    host[1] = Some(PadState { buttons: B | A, ..rest });
    assert_eq!(motion.activity(Mode::Native, &host, &ps, Some(steered)), None);
    // A pad gone and back starts at its rest again.
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, None), None);
    assert_eq!(motion.activity(Mode::Auto, &none, &ps, Some(steered)), None);
}

#[test]
fn prompts_follow_a_key_newly_pressed_not_one_held_or_a_system_key() {
    let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
    let mut held = [0; 4];
    assert!(new_key(&mut held, &[key(b'W')]));
    assert!(!new_key(&mut held, &[key(b'W')]), "held");
    assert!(new_key(&mut held, &[key(b'W'), key(0x20)]));
    assert!(!new_key(&mut held, &[]));
    // Alt-Tab, the Windows key, Print Screen, volume and media keys, and the
    // gamepad keys Windows names: a keyboard is not in the hands for them.
    for system in [0xA4, 0xA5, 0x5B, 0x5C, 0x5D, 0x2C, 0xAD, 0xAE, 0xAF, 0xB3, 0xC3, 0xC4, 0xDA, 0xE7, 0xFF] {
        assert!(!new_key(&mut held, &[key(system)]), "{system:#x}");
        assert!(!new_key(&mut held, &[]));
    }
    // But with one of them held, a key does tell; and every other key does.
    assert!(!new_key(&mut held, &[key(0xA4)]));
    assert!(new_key(&mut held, &[key(0xA4), key(b'C')]));
    for other in (0x08..=0xFEu8).filter(|&vk| says_keyboard(vk)) {
        assert!(!new_key(&mut held, &[]));
        assert!(new_key(&mut held, &[key(other)]), "{other:#x}");
    }
    assert!(says_keyboard(0x1B) && says_keyboard(0x79) && says_keyboard(0xA0) && says_keyboard(0xA2));
}

#[test]
fn prompts_follow_a_hand_on_the_mouse_not_its_jitter() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut mouse = MouseMotion::default();
    // A sensor's jitter and a knock on the desk: a few counts, now and then.
    for i in 0..200 {
        assert!(!mouse.add(if i % 3 == 0 { 3 } else { 2 }, 1, at(i * 40)), "{i}");
    }
    assert!(!mouse.add(55, 1, at(9000)), "one knock");
    assert!(!mouse.add(0, 0, at(9001)));
    // One hard knock is one packet, however many counts.
    assert!(!MouseMotion::default().add(200, 1, at(9000)));
    // A hand: counts in packet after packet, within the window.
    let mut mouse = MouseMotion::default();
    let told: Vec<bool> = (0..8).map(|i| mouse.add(15, 1, at(10_000 + i))).collect();
    assert_eq!(told, [false, false, false, true, false, false, false, true]);
    // Slow, past the window: each window starts over.
    let mut mouse = MouseMotion::default();
    assert!((0..20).all(|i| !mouse.add(20, 1, at(20_000 + i * 400))));
    // Read together or one by one, the same packets tell the same.
    for packets in 1..=8u32 {
        for each in [2, 10, 15, 40, 200] {
            let mut single = MouseMotion::default();
            let one_by_one = (0..packets).any(|_| single.add(each, 1, at(30_000)));
            assert_eq!(MouseMotion::default().add(each * packets, packets, at(30_000)), one_by_one, "{packets} of {each}");
        }
    }
}

#[test]
fn native_preference_waits_for_reports_then_excludes_the_virtual_pad_even_at_rest() {
    use playstation::Mode;
    let mut host = [None; PADS];
    host[2] = Some(PadState { buttons: B, ..Default::default() });
    let read = |mode, hid| {
        let mut pads = host;
        let activity = host_activity(&pads, &[false; PADS]);
        let selected = select_host_pads(mode, &mut pads, activity, hid);
        let input = joined_input(mode, &pads, hid);
        (input.buttons, selected)
    };
    let idle = Some(PadState::default());
    let pressed = Some(PadState { buttons: A, ..Default::default() });
    assert_eq!(read(Mode::Native, None), (B, Some(LastInput::Pad)));
    assert_eq!(read(Mode::Native, pressed), (A, Some(LastInput::PlayStationPad)));
    assert_eq!(read(Mode::Native, idle), (0, None));
    assert_eq!(read(Mode::Native, None), (B, Some(LastInput::Pad)));
    assert_eq!(read(Mode::Native, pressed), (A, Some(LastInput::PlayStationPad)));
    assert_eq!(read(Mode::Both, idle), (B, Some(LastInput::Pad)));
    assert_eq!(read(Mode::Both, pressed), (A | B, Some(LastInput::PlayStationPad)));
    assert_eq!(host_activity(&host, &[false, false, true, false]), Some(LastInput::PlayStationPad));
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..4].copy_from_slice(b"larp");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency, plus the trigger motors when the
            // DualSense hooks are on (their levels drive the trigger rumble
            // fallback; larpcity/larp#1525).
            rumble_motors: if index == PAD {
                if playstation::hooks_enabled() { 0xF } else { 0x3 }
            } else {
                0
            },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    aircraft_pad: AircraftPadRouting,
    slots: [Slot; DEVICES],
    taps: taps::Taps,
    callbacks: Vec<Registration>,
    /// What outlives a poll of the remapped buttons.
    remaps: PadRemaps,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// Sets motor speeds on the host; taken by the rumble thread alone.
    rumbler: Mutex<Rumbler>,
    motor_targets: Mutex<Vec<MotorTarget>>,
    /// Newest pending motor request, packed by [`Feedback::motors`].
    rumble: AtomicU64,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            rumbler: Mutex::new(source.rumbler()),
            motor_targets: Mutex::new(Vec::new()),
            rumble: AtomicU64::new(0),
            source: Mutex::new(source),
            state: Mutex::new(State {
                aircraft_pad: Default::default(),
                slots: Default::default(),
                taps: Default::default(),
                callbacks: Vec::new(),
                remaps: Default::default(),
                pending: Vec::new(),
                running: Vec::new(),
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source);
        larp_gpu::on_every_report(stats::report);
        larp_gpu::queue::on_present(stats::presented);
        let mut auto = AutoHid::default();
        let mut reports = Vec::new();
        hub.poll(&mut auto, &mut reports);
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: poll");
            super::placement::title_thread();
            loop {
                std::thread::sleep(POLL);
                hub.poll(&mut auto, &mut reports);
            }
        });
        std::thread::spawn(move || {
            larp_tracy::thread_name("gameinput: rumble");
            let mut last = Feedback::default();
            let mut previous = Vec::new();
            let mut aside = PadAside::default();
            let mut playing = Motors::default();
            loop {
                std::thread::sleep(POLL);
                hub.rumble(&mut last, &mut previous, &mut aside, &mut playing);
            }
        });
        hub
    }

    /// Route the newest motor levels to the active input source.
    fn rumble(&self, last: &mut Feedback, previous: &mut Vec<MotorTarget>, aside: &mut PadAside, playing: &mut Motors) {
        let wanted = Motors(self.rumble.swap(0, Ordering::Relaxed));
        let send = wanted.needs_send(last, Feedback::current());
        let request = aside.request(keyboard_in_use(), send.then_some(wanted));
        let send = request.is_some();
        let wanted = request.unwrap_or_default();
        // Snapshot changes only. Never hold up a poll on slow host I/O.
        let changed = {
            let targets = lock(&self.motor_targets);
            (*targets != *previous).then(|| targets.clone())
        };
        if !send && changed.is_none() {
            return;
        }
        let current = changed.as_ref().unwrap_or(previous);
        let mut rumbler = lock(&self.rumbler);
        motor_updates(previous, current, send.then_some(wanted), *playing, |target, output| match target {
            MotorTarget::Host(slot) => rumbler(slot, output),
            MotorTarget::Hid(id) => playstation::rumble(id, output),
        });
        if send {
            *playing = wanted;
        }
        if let Some(targets) = changed {
            *previous = targets;
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self, auto: &mut AutoHid, reports: &mut Vec<(u64, PadState)>) {
        self.poll_with_gameplay(auto, reports, crate::mouselook::pad_gameplay);
    }

    fn poll_with_gameplay(
        &self,
        auto: &mut AutoHid,
        reports: &mut Vec<(u64, PadState)>,
        gameplay: impl FnOnce() -> bool,
    ) {
        stats::poll_begins();
        let mode = playstation::mode();
        let (mut pads, host_ids, ps_slots, keys, focused, scripted, script_b) = {
            let asked = Instant::now();
            let mut source = lock(&self.source);
            let wait = asked.elapsed();
            let samples: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let pads = samples.map(|sample| sample.map(|(pad, _)| pad));
            let host_ids = samples.map(|sample| sample.map_or(0, |(_, id)| id));
            let ps_slots: [bool; PADS] = std::array::from_fn(|slot| source.pad_is_playstation(slot));
            let mut scripted = pads[0];
            let script_b = source.apply_script(&mut scripted);
            let typed = Instant::now();
            let keys = source.keys();
            stats::poll_host(wait, typed.elapsed());
            (pads, host_ids, ps_slots, keys, source.focused(), scripted, script_b)
        };
        HOST_PLAYSTATION.store(ps_slots.contains(&true), Ordering::Relaxed);
        let other = pads.iter().zip(&ps_slots).any(|(pad, ps)| pad.is_some() && !ps);
        HOST_OTHER_PAD.store(other, Ordering::Relaxed);
        auto.sample_into(mode, &pads, &ps_slots, reports, playstation::pads_into);
        // The targets are made here and set once, below: the rumble thread
        // never sees Auto's pick before the pad in hand is followed.
        let mut targets = Vec::new();
        if mode == playstation::Mode::Native {
            let was_native = matches!(lock(&self.motor_targets).first(), Some(MotorTarget::Hid(_)));
            let active = !reports.is_empty();
            if was_native != active {
                tracing::info!(active, "native PlayStation input");
            }
        }
        auto.motor_targets(mode, &pads, reports, &mut targets);
        let activity = host_activity(&pads, &ps_slots);
        let mut hid = reports.first().copied();
        let hid_ps_pad = hid.map(|(_, pad)| pad);
        // The prompts follow a pad newly pressed or moved, not one held.
        let pad_moved = lock(&PAD_MOTION).activity(mode, &pads, &ps_slots, hid_ps_pad);
        if let Some(input) = pad_moved {
            note_input(input, "pad pressed or moved");
        }
        let connected = pads;
        let physical_zero = pads[0];
        pads[0] = scripted;
        let activity = select_host_pads(mode, &mut pads, activity, hid_ps_pad);
        if let Some(input) = activity {
            menumouse::on_pad_activity();
            if !HOST_PAD_USED.load(Ordering::Relaxed) {
                HOST_PAD_USED.store(true, Ordering::Relaxed);
                tracing::debug!(?input, "input: a pad is in use, keyboard fallback disabled");
            }
        }
        // Only the pad in hand vibrates, from this poll on.
        follow_pad_in_use(&mut targets, last_input(), &connected, &ps_slots, reports.first().map(|&(id, _)| id));
        *lock(&self.motor_targets) = targets;
        stats::host_pads(&pads, now());
        #[cfg(feature = "diagnostics")]
        let keys = record_keys(keys);
        let host_pad = joined_input(mode, &pads, hid_ps_pad);
        let back = if host_pad.buttons & B != 0 {
            menu_back(&pads, host_ids, hid, physical_zero, script_b)
        } else {
            Default::default()
        };
        let chord = host_pad.buttons & (VIEW | MENU) == (VIEW | MENU) && menu_chord(&pads, hid_ps_pad);
        let was_open = mnk::menu_open();
        let (mut pad, keys, menu_block) = if !focused && crate::settings::suspend() {
            (None, Vec::new(), 0)
        } else {
            hotkeys_and_menu(host_pad, keys, back, chord)
        };
        // Looked up once a poll, and only where something asks.
        let (asked, known) = (std::cell::Cell::new(Some(gameplay)), std::cell::OnceCell::new());
        let gameplay = || *known.get_or_init(|| asked.take().is_some_and(|look| look()));
        seat::sample(&gameplay);
        // F10 sees the original combined input. Route SDL, XInput and native
        // PlayStation buttons individually before merging them with keyboard input:
        // each pad remapped first, so that what follows works on the actions.
        let wanted = remap::wanted(|| remap::Set::of_seat(crate::vehicle::seat()));
        let menu_open = f10_open();
        let mut state = self.state();
        if state.remaps.apply(&wanted, &mut pads, &mut hid, pad.is_some().then_some(menu_block), menu_open, &gameplay) {
            pad = Some(joined_input(mode, &pads, hid.map(|(_, pad)| pad)));
        }
        let has_aircraft_buttons = pad.is_some_and(|pad| pad.buttons & AIRCRAFT_STYLE_BUTTONS != 0);
        let wheel_open = has_aircraft_buttons && crate::mouselook::radial_wheel_active();
        let in_context = has_aircraft_buttons
            && pad.is_some_and(|pad| aircraft_pad_in_context(pad, &keys, wheel_open));
        let actions = if in_context {
            let fire_ready = crate::native_actions::aircraft_fire_ready();
            let actions = state.aircraft_pad.route(&mut pads, &mut hid, fire_ready, wheel_open);
            // F10's part is off the buttons already; another button may press
            // the same action now.
            pad = Some(joined_input(mode, &pads, hid.map(|(_, pad)| pad)));
            actions
        } else {
            state.aircraft_pad = Default::default();
            0
        };
        AIRCRAFT_PAD_ACTIONS.store(actions, Ordering::Release);
        let pad = pad.map(|raw| {
            let pad = sticks::shaped(raw, physical_zero, pads[0], &gameplay);
            if larp_gpu::framewarp::active() {
                larp_gpu::framewarp::set_vehicle(!matches!(crate::vehicle::seat(), crate::vehicle::Seat::None));
            }
            larp_gpu::framewarp::record_stick(pad.right_x, pad.right_y);
            pad
        });
        let events = state.poll(&self.devices, pad, pad_moved.is_some(), keys);
        drop(state);
        if was_open != mnk::menu_open() {
            // The look has now released or reclaimed the mouse, even if it hasn't moved.
            mnk::refresh_cursor();
        }
        stats::polled();
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    /// A poll's state for the two devices: `pad` the host's pads joined,
    /// `keys` the keyboard's.
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        pad: Option<PadState>,
        pad_moved: bool,
        keys: Vec<KeyState>,
    ) -> Vec<Event> {
        let now = now();
        // A key newly pressed, as the player pressed it, before a hold
        // empties the poll: a key held from before tells nothing new.
        if new_key(&mut lock(&KEYS_HELD), &keys) && !pad_moved {
            note_input(LastInput::KeyboardMouse, "key pressed");
        }
        let mut events = std::mem::take(&mut self.pending);
        // One hold decision covers the whole poll. Keep sampling the mouse to
        // track releases, but a menu click must not start the world while
        // the layer compiles pipelines, even on the last poll of the hold.
        let (pad, keys, holding) = match pad {
            Some(pad) if !larp_gpu::pipeline::holding_input() => (pad, keys, false),
            _ => (PadState::default(), Vec::new(), true),
        };
        // The keyboard's and mouse's presses on the pad: from bindings.ini
        // when it is on (`mnk`), with a host pad or without; else the fixed
        // table's keys until a host pad has pressed something (with a pad
        // in the user's hands the keyboard is a keyboard).
        let sample = match mnk::sample(&keys, &mut self.taps) {
            _ if holding => mnk::Sample::default(),
            Some(sample) => sample,
            None if HOST_PAD_USED.load(Ordering::Relaxed) => mnk::Sample::default(),
            None => mnk::Sample { pad: fallback(&keys), ..Default::default() },
        };
        // Compare the title's keys after F10 and pipeline filtering, before
        // storing this poll. A retained virtual pad tap is not a new key.
        let previous = match self.slots[KEYBOARD].history.back().map(|r| &r.value) {
            Some(Value::Keys(keys)) => keys.as_slice(),
            _ => &[],
        };
        menumouse::on_keys(&keys, previous, crate::mouselook::ui_mode);
        let merged = sample.merge(pad, &mut self.taps, now);
        self.update(devices, PAD, Some(Value::Pad(merged)), now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
        events
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if matches!(value, Value::Pad(_)) {
                stats::changed(index, slot.sequence, now);
            }
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::debug!(device = index, connected = !was, "input device: connection changed");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

/// Whether `LARP_SDL` (its value, if set) lets pads come from `SDL3.dll`:
/// `0`, `off`, `false` or `no` (any case) keep SDL unloaded, so a pad fault
/// can be ruled in or out of SDL without deleting files. Unset, empty or any
/// other value keeps SDL.
fn sdl_allowed(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

// Auto can need the base movie before GameInputCreate. Share the SDL
// reader (including its first tick and any startup failure) with the hub.
// Starting the reader alone does not poll keys, advance scripts or send rumble.
static SDL: LazyLock<Option<std::sync::Arc<sdl::Shared>>> = LazyLock::new(|| {
    let asked = std::env::var_os("LARP_SDL");
    let asked = asked.as_deref().map(|value| value.to_string_lossy());
    if !sdl_allowed(asked.as_deref()) {
        tracing::info!(
            "host pads: from XInput; LARP_SDL={} skips SDL3.dll (unset LARP_SDL to use SDL again)",
            asked.as_deref().unwrap_or_default().trim()
        );
        return None;
    }
    match sdl::start() {
        Ok(shared) => Some(shared),
        Err(why) => {
            tracing::warn!("host pads: from XInput, which sees no DualShock 4 or DualSense: {why}");
            None
        }
    }
});

/// Choose a prompt family at movie load. Presence is only a fallback and
/// must never be recorded as activity or disable the keyboard fallback.
pub fn auto_prompt_input() -> impl Fn() -> LastInput {
    let native = playstation::connected();
    let xbox = !native && xinput_connected();
    let keys = mnk::enabled();
    // Wait for the first SDL enumeration here, never inside the movie hook.
    let mapped = if native || xbox { None } else { SDL.as_deref() };
    move || prompt_input(last_input(), native, xbox, keys, || mapped.and_then(sdl::Shared::prompt_pad))
}

fn prompt_input(
    last: Option<LastInput>, native: bool, xbox: bool, keys: bool, mapped: impl FnOnce() -> Option<LastInput>,
) -> LastInput {
    if let Some(input) = last {
        input
    } else if native {
        LastInput::PlayStationPad
    } else if xbox {
        LastInput::Pad
    } else {
        mapped().unwrap_or(if keys { LastInput::KeyboardMouse } else { LastInput::Pad })
    }
}

#[test]
fn auto_prompts_use_presence_only_until_real_input() {
    use LastInput::{KeyboardMouse, Pad, PlayStationPad};
    let idle = |native, xbox, keys, mapped| prompt_input(None, native, xbox, keys, || mapped);
    assert_eq!(idle(false, false, true, None), KeyboardMouse);
    assert_eq!(idle(false, false, false, None), Pad);
    assert_eq!(idle(false, false, true, Some(Pad)), Pad);
    assert_eq!(idle(false, false, true, Some(PlayStationPad)), PlayStationPad);
    assert_eq!(idle(false, true, true, None), Pad);
    assert_eq!(idle(true, true, true, Some(Pad)), PlayStationPad);
    for last in [KeyboardMouse, Pad, PlayStationPad, KeyboardMouse] {
        for (native, xbox) in [(false, false), (true, false), (false, true)] {
            assert_eq!(prompt_input(Some(last), native, xbox, true, || panic!("polled SDL")), last);
        }
    }
}

fn host() -> Box<dyn Source> {
    match SDL.as_ref() {
        Some(shared) => shared.source(),
        None => Box::new(host::Host::default()),
    }
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(script::wrap(host())));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::debug!("GameInputCreate: called");
    larp_gpu::on_window_input(mnk::window_message);
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input: QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    stats::timestamp();
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Current, hub.index(device));
    let mut state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "input: current reading"
    );
    counted(&state, hub.index(device), found, true);
    let seen = found.and_then(|reading| match reading.value {
        Value::Pad(pad) => Some(pad),
        Value::Keys(_) => None,
    });
    let result = hand(out, found);
    if result == S_OK && let Some(pad) = seen {
        state.taps.read(pad);
    }
    result
}

#[test]
fn only_a_successful_current_pad_read_consumes_a_tap() {
    // Hub::new creates no polling thread. Supply both readings directly.
    let hub = Hub::new(Box::new(host::Host::default()));
    let rest = PadState::default();
    let pressed = PadState { buttons: A, ..rest };
    {
        let mut state = hub.state();
        state.taps.poll(pressed, true, 0);
        let held = state.taps.poll(rest, true, 8_000);
        state.update(&hub.devices, PAD, Some(Value::Pad(held)), 8_000, &mut Vec::new());
        state.update(&hub.devices, KEYBOARD, Some(Value::Keys(Vec::new())), 8_000, &mut Vec::new());
    }
    let pad = &hub.devices[PAD];
    let mut out = std::ptr::null();
    assert_eq!(current_reading(&hub.object, GAMEPAD_KIND, pad, std::ptr::null_mut()), E_INVALIDARG);
    assert_eq!(current_reading(&hub.object, KEYBOARD_KIND, &hub.devices[KEYBOARD], &mut out), S_OK);
    reading_release(out.cast());
    assert_eq!(hub.state().taps.poll(rest, true, 16_000), pressed);
    assert_eq!(current_reading(&hub.object, GAMEPAD_KIND, std::ptr::null(), &mut out), S_OK);
    assert!(matches!(reading(out.cast()).value, Value::Pad(p) if p == pressed));
    reading_release(out.cast());
    assert_eq!(hub.state().taps.poll(rest, true, 24_000), rest);
}

/// Counts what a reading call on `device` answers (`stats`).
fn counted(state: &State, device: Option<usize>, found: Option<&Ref>, current: bool) {
    match found {
        Some(r) if matches!(r.value, Value::Pad(_)) => {
            // SAFETY: our readings name one of the hub's devices.
            let index = unsafe { (*r.device).index };
            let newest = state.slots[index].sequence;
            stats::pad_reading(index, r.sequence, r.timestamp, newest, current);
        }
        Some(_) => {}
        None => stats::failed(device, false),
    }
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let call = if forward {
        stats::Call::Next
    } else {
        stats::Call::Previous
    };
    stats::call(call, hub.index(reference.device));
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        stats::failed(Some(index), true);
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    counted(&state, Some(index), found, false);
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Temporal, hub.index(device));
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    let found = history.iter().rev().find(|r| r.timestamp <= time);
    counted(&state, Some(index), found, false);
    hand(out, found)
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input: reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::debug!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input: device callback registered"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input: dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("input: aggregate device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// shortcut: trigger motors are dropped. XInput has none; SDL drives them
// (`SDL_RumbleGamepadTriggers`) on pads that have them, and is not asked to.
// The title sends trigger levels in slot 0x50.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.index != PAD {
        return;
    }
    let feedback = Feedback::current();
    if !feedback.enabled() {
        return;
    }
    let [low, high, left_trigger, right_trigger] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    if playstation::enabled() {
        playstation::set_levels(feedback, left_trigger, right_trigger);
    }
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    // The call returns at once, as the API's does: the levels are left for
    // the rumble thread, which sets the newest on the host. The title calls
    // this from its input update; the host's call can block, and under the
    // source's lock it held up the readings as well.
    let asked = Instant::now();
    let wanted = feedback.motors(speed(low), speed(high));
    device.hub().rumble.store(wanted.0, Ordering::Relaxed);
    stats::rumble(asked.elapsed());
}

extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device: method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

/// Host input: XInput pads, the keyboard while our process has focus.
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow (up to 67 ms),
    /// so a thread of its own does it, this often
    /// ([`empty_slots`]); the poll thread asks only about slots with a pad.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);
    /// Per host slot: a pad was there when it was last asked about.
    static CONNECTED: [std::sync::atomic::AtomicBool; PADS] = [const { std::sync::atomic::AtomicBool::new(false) }; PADS];
    /// A trigger pressed past this counts as down in the edge lines.
    const TRIGGER_DOWN: u8 = 128;

    /// Asks XInput about every slot that had no pad when last asked.
    fn empty_slots() {
        for (slot, connected) in CONNECTED.iter().enumerate() {
            if connected.load(Ordering::Relaxed) {
                continue;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let found = unsafe { XInputGetState(slot as u32, &mut state) } == 0;
            stats::get_state(asked.elapsed(), false);
            connected.store(found, Ordering::Relaxed);
        }
    }

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// Our button bits as XInput's.
    pub(super) fn xinput_buttons(buttons: u32) -> u16 {
        BUTTONS.iter().filter(|(_, bit)| buttons & bit != 0).fold(0, |all, (host, _)| all | host)
    }

    #[derive(Default)]
    pub(super) struct Host {
        packets: Packets,
    }

    impl Source for Host {
        fn pad(&mut self, slot: usize) -> Option<(PadState, u32)> {
            // The slots are asked about once here, so that the first poll
            // sees the pads there are, then by a thread of their own.
            static EMPTY: std::sync::Once = std::sync::Once::new();
            EMPTY.call_once(|| {
                empty_slots();
                std::thread::spawn(|| {
                    larp_tracy::thread_name("gameinput: empty slots");
                    loop {
                        std::thread::sleep(EMPTY_SLOT_RECHECK);
                        empty_slots();
                    }
                });
            });
            if !CONNECTED[slot].load(Ordering::Relaxed) {
                return None;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let failed = unsafe { XInputGetState(slot as u32, &mut state) } != 0;
            stats::get_state(asked.elapsed(), !failed);
            if failed {
                CONNECTED[slot].store(false, Ordering::Relaxed);
                self.packets.gone(slot);
                return None;
            }
            let down = u32::from(state.Gamepad.wButtons)
                | (u32::from(state.Gamepad.bLeftTrigger >= TRIGGER_DOWN) << 16)
                | (u32::from(state.Gamepad.bRightTrigger >= TRIGGER_DOWN) << 17);
            let pad = convert(&state.Gamepad);
            self.packets.read(slot, state.dwPacketNumber, down);
            Some((pad, 0))
        }

        fn keys(&mut self) -> Vec<KeyState> {
            keys()
        }

        fn focused(&self) -> bool {
            focused()
        }

        fn rumbler(&self) -> Rumbler {
            Box::new(|slot, request| {
                // Every slot is asked to rumble; XInput is slow on an empty one.
                if !CONNECTED[slot].load(Ordering::Relaxed) {
                    return;
                }
                let (low, high) = request.speeds();
                let speeds = XINPUT_VIBRATION {
                    wLeftMotorSpeed: low,
                    wRightMotorSpeed: high,
                };
                let asked = Instant::now();
                // SAFETY: a valid vibration; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &speeds) };
                stats::set_state(asked.elapsed());
            })
        }
    }

    /// Keys held down while our process has focus, none without it.
    pub(super) fn keys() -> Vec<KeyState> {
        if !focused() {
            return Vec::new();
        }
        // Left/right modifier keys only, as devices report them; no mouse buttons (below 0x08).
        let held = (0x08..=0xFE_u8)
            .filter(|vk| !(0x10..=0x12).contains(vk))
            // SAFETY: plain queries.
            .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0);
        key_states(held)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn key_states_preserve_order_and_virtual_keys() {
            let keys = key_states([b'A', b'B', b'Z'].into_iter());

            assert_eq!(
                keys.iter().map(|key| key.virtual_key).collect::<Vec<_>>(),
                [b'A', b'B', b'Z']
            );
            assert!(keys.iter().all(|key| key.code_point == 0 && !key.dead_key));
        }
    }

    fn key_states(held: impl Iterator<Item = u8>) -> Vec<KeyState> {
        held.map(|vk| KeyState {
            // SAFETY: plain query.
            scan_code: super::extended_scan_code(
                vk,
                unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },
            ),
            virtual_key: vk,
            // shortcut: no characters (code point 0);
            // the title reads scan codes and virtual keys only.
            ..Default::default()
        })
        .collect()
    }

    /// The foreground window is one of ours (the title's or our fallback).
    pub(super) fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

}

/// Applies the `0xE000` extended-key scan-code prefix for navigation, arrow,
/// numpad-divide, Windows/Apps, and right-side modifier keys.
pub(super) fn extended_scan_code(vk: u8, raw_scan: u32) -> u32 {
    let extended = matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B..=0x5D | 0x6F | 0xA3 | 0xA5
    );
    if extended {
        raw_scan | 0xE000
    } else {
        raw_scan
    }
}

#[cfg(test)]
mod extended_scan_tests {
    use super::extended_scan_code;

    #[test]
    fn extended_scan_code_flags_arrows_and_nav_keys() {
        for &(vk, raw) in &[
            (0x21u8, 0x49u32),
            (0x22, 0x51),
            (0x23, 0x4F),
            (0x24, 0x47),
            (0x25, 0x4B),
            (0x26, 0x48),
            (0x27, 0x4D),
            (0x28, 0x50),
            (0x2D, 0x52),
            (0x2E, 0x53),
            (0x5B, 0x5B),
            (0x5C, 0x5C),
            (0x5D, 0x5D),
            (0x6F, 0x35),
            (0xA3, 0x1D),
            (0xA5, 0x38),
        ] {
            assert_eq!(extended_scan_code(vk, raw), raw | 0xE000, "vk {vk:#x}");
        }
        for &(vk, raw) in &[
            (b'W', 0x11u32),
            (0x20, 0x39),
            (0x60, 0x52),
            (0x64, 0x4B),
            (0x68, 0x48),
            (0xA0, 0x2A),
            (0xA2, 0x1D),
            (0xA4, 0x38),
        ] {
            assert_eq!(extended_scan_code(vk, raw), raw, "vk {vk:#x}");
        }
    }
}

#[cfg(test)]
mod pad_look_tests {
    use super::{LastInput, pad_look_of};

    #[test]
    fn buttons_look_like_the_pad_used_or_connected_and_playstation_with_none() {
        use LastInput::{KeyboardMouse, Pad, PlayStationPad};
        // No pad: PlayStation, whatever was used last.
        for last in [None, Some(KeyboardMouse), Some(PlayStationPad), Some(Pad)] {
            assert!(pad_look_of(last, false, false), "{last:?}");
        }
        // Only a DualSense: PlayStation. Only another pad: Xbox.
        for last in [None, Some(KeyboardMouse), Some(PlayStationPad), Some(Pad)] {
            assert!(pad_look_of(last, true, false), "{last:?}");
            assert!(!pad_look_of(last, false, true), "{last:?}");
        }
        // Both: the one used last, a DualSense when the keyboard was.
        assert!(pad_look_of(Some(PlayStationPad), true, true));
        assert!(!pad_look_of(Some(Pad), true, true));
        assert!(pad_look_of(Some(KeyboardMouse), true, true));
        assert!(pad_look_of(None, true, true));
    }
}

#[cfg(test)]
mod sdl_switch_tests {
    use super::sdl_allowed;

    #[test]
    fn larp_sdl_off_values_skip_sdl_and_anything_else_keeps_it() {
        for off in ["0", "off", "OFF", "false", "False", "no", "NO", " 0 ", "off\n"] {
            assert!(!sdl_allowed(Some(off)), "{off:?} keeps SDL");
        }
        for on in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("yes"), Some("auto"), Some("00"), Some("nope")] {
            assert!(sdl_allowed(on), "{on:?} skips SDL");
        }
    }
}
