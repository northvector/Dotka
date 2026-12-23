//! Vehicle seat detection, camera auto-center hold (`auto` / `off` / `on`),
//! and Cinematic Camera detection for mouse and keyboard on retail build
//! 1.0.2.1 (`b99f876b`, RVAs from preferred base `0x140000000`).
//!
//! - Seat detection (`Driver` land vehicles, `BoatDriver` boats/watercraft,
//!   `AircraftPilot` planes/helicopters/blimps, `DronePilot`, `Passenger`, `None`): read
//!   purely from ECS component state so `gameinput::mnk` can apply per-seat
//!   driving, boat-jump, and aircraft-yaw ergonomics.
//! - Vehicle camera auto-center (`VehicleAutoCenter = auto | off | on`,
//!   `F8` cycles live): hooks `0x1407c5ee1 -> 0x140b69900`; `auto` holds the
//!   camera free for 1.5 s after mouse motion before letting the title center
//!   behind the vehicle (GTA V PC feel).
//! - Cinematic Camera detection (`camCinematicDirector` / dominant rendered
//!   director): lets `gameinput::mnk` yield `Space` back to `X` (Auto Drive)
//!   and keep `LMB`/`RMB` on `RT`/`LT` for `SPEED 1 / 2 / 3` prompts.

use std::cell::RefCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;

/// Follow camera's call to its auto-center update (`0x1407c5ee1: call 0x140b69900`).
const AUTO_CENTER_CALL_SITE: usize = 0x007c_5ee1;
const AUTO_CENTER_UPDATE: usize = 0x00b6_9900;

/// `camInterface` camera director globals (`0x145715680`, `0x144e747b0`, `0x1450ea1c0`):
const CAM_GAMEPLAY_DIRECTOR: usize = 0x099f_ece8;
const CAM_CINEMATIC_DIRECTOR: usize = 0x098c_1470;
const CAM_CINEMATIC_ALT_DIRECTOR: usize = 0x098c_1478;
const CAM_DOMINANT_DIRECTOR: usize = 0x098c_14e8;
/// `camBaseDirector::m_RenderState` (`0=rendering, 1=in, 2=out, 3=not rendering`).
const CAM_DIR_RENDER_STATE_OFF: u64 = 0x258;
const CAM_DIR_PAUSED_OFF: u64 = 0x25e;

/// Hold the vehicle camera free for 1.5 s after mouse motion in `auto` mode.
const AUTO_CENTER_IDLE_DELAY_US: u64 = 1_500_000;

const ENTITY_TYPE_VEHICLE: u8 = 2;
const ENTITY_TYPE_PED: u8 = 3;
const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;
/// Vehicle model info (`[veh + 0x20]`): `(u8 [+0x99] & 7) == 5` is a vehicle;
/// `u32 [+0x1dc]` is `eVehicleType`: `0=car, 1=plane, 2=quad, 5=heli, 6=blimp,
/// 7=bike, 8=bicycle, 9..=11=boat, 12..=13=train`.
const MODEL_TYPE_MASK: u8 = 0x07;
const MODEL_TYPE_VEHICLE: u8 = 5;
const VEH_MODEL_TYPE_OFF: u64 = 0x1dc;
const VEH_TYPE_AIRCRAFT_MASK: u32 = 0x62;
const VEH_TYPE_BOAT_MASK: u32 = 0x0e00;

const PED_COMP_STRIDE: usize = 0x0abb_eecc;
const PED_COMP_MAP: usize = 0x0abb_eed8;
const PED_COMP_POOLS: usize = 0x0abb_eee8;
const PED_COMP_VEH_ALT: usize = 0x46;
const PED_COMP_VEHICLE: usize = 0x47;
const PED_IN_VEHICLE_BIT: u32 = 0x20;
const PED_POOL: usize = 0x0abb_6918;
const ENTITY_POOL_PED: usize = 0x0abb_e7d8;
const GLOBAL_COMP_REGISTRY: usize = 0x0abb_f3b0;
const GLOBAL_COMP_REG_STRIDE: usize = 0x238;
const VEH_SEAT_COMP_SLOT_OFF: usize = 0x77;
/// Vehicle ECS component table (`0x144db6340`) & tag manager (`0x1401a2a90`, `0x144efb330`):
/// The game checks `joaat("wheelchair")` (`0xb9c8d333`) in component `0x0d` (`+0x680` bitset)
/// 21 times in its own vehicle input dispatcher (`0x1412ae4e0`) to suppress driving controls.
const VEH_COMP_STRIDE: usize = 0x0abb_dfe4;
const VEH_COMP_MAP: usize = 0x0abb_dff0;
const VEH_COMP_POOLS: usize = 0x0abb_e000;
const VEH_COMP_TAGS: usize = 0x0d;
const VEH_TAGS_BITSET_OFF: u64 = 0x680;
const VEH_TAG_MGR: usize = 0x0856_6280;
const VEH_TAG_WHEELCHAIR: u32 = 0xb9c8_d333;
/// joaat("drone"), present on the helicopter-type vehicle used by drone races.
const VEH_TAG_DRONE: u32 = 0xbee6_6aeb;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoCenterMode {
    /// Never auto-center the vehicle camera.
    Off = 0,
    /// Hold the vehicle camera free for 1.5 s after mouse motion (GTA V PC feel).
    #[default]
    Auto = 1,
    /// Stock console auto-center behavior.
    On = 2,
}

impl AutoCenterMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" | "never" => Some(Self::Off),
            "auto" | "delay" | "pc" => Some(Self::Auto),
            "1" | "on" | "true" | "yes" | "stock" => Some(Self::On),
            _ => None,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::Auto,
            _ => Self::On,
        }
    }

    pub(crate) const fn cycled(self) -> Self {
        match self {
            Self::Auto => Self::Off,
            Self::Off => Self::On,
            Self::On => Self::Auto,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::On => "on",
        }
    }
}

/// Where the local player sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Seat {
    #[default]
    None,
    Driver,
    BoatDriver,
    AircraftPilot,
    Passenger,
    DronePilot,
}

impl Seat {
    pub(crate) fn is_aircraft(self) -> bool {
        matches!(self, Self::AircraftPilot | Self::DronePilot)
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static AC_AFTER: AtomicUsize = AtomicUsize::new(0);
static AC_HOOKED: AtomicBool = AtomicBool::new(false);
static KEYBOARD_DRIVING: AtomicBool = AtomicBool::new(false);
static AUTO_CENTER_MODE: AtomicU8 = AtomicU8::new(AutoCenterMode::Auto as u8);
static LAST_MOUSE_MOVE_US: AtomicU64 = AtomicU64::new(0);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

/// Records live mouse motion for `VehicleAutoCenter = auto` (1.5 s hold).
pub fn note_mouse_motion() {
    if AC_HOOKED.load(Ordering::Relaxed)
        && AUTO_CENTER_MODE.load(Ordering::Relaxed) == AutoCenterMode::Auto as u8
    {
        LAST_MOUSE_MOVE_US.store(now_us(), Ordering::Relaxed);
    }
}

/// Whether the vehicle camera auto-center call hook is installed (`F8` cycling available).
pub fn auto_center_hook_active() -> bool {
    AC_HOOKED.load(Ordering::Relaxed)
}

fn should_bypass_auto_center_at(mode: AutoCenterMode, last_move_us: u64, now: u64) -> bool {
    match mode {
        AutoCenterMode::Off => true,
        AutoCenterMode::On => false,
        AutoCenterMode::Auto => {
            last_move_us != 0 && now.saturating_sub(last_move_us) < AUTO_CENTER_IDLE_DELAY_US
        }
    }
}

fn should_bypass_auto_center() -> bool {
    let mode = AutoCenterMode::from_u8(AUTO_CENTER_MODE.load(Ordering::Relaxed));
    should_bypass_auto_center_at(mode, LAST_MOUSE_MOVE_US.load(Ordering::Relaxed), now_us())
}

/// Updates the live vehicle camera auto-center mode after a bindings change.
pub fn set_auto_center_mode(mode: AutoCenterMode) {
    AUTO_CENTER_MODE.store(mode as u8, Ordering::Release);
}

thread_local! {
    /// Active bypassed auto-center calls on this thread: `(real_ret, ac, heading, pitch)`.
    static AC_CALLS: RefCell<Vec<(u64, u64, f32, f32)>> = const { RefCell::new(Vec::new()) };
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn ptr_ok_u16(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 1) == 0
}

/// Keyboard driving / per-seat overrides are enabled (and build matched).
pub fn keyboard_driving() -> bool {
    KEYBOARD_DRIVING.load(Ordering::Relaxed)
}

/// Updates keyboard driving live (`F10 -> Controls`, when build is hooked).
pub fn set_keyboard_driving(on: bool) {
    if BASE.load(Ordering::Acquire) != 0 {
        KEYBOARD_DRIVING.store(on, Ordering::Relaxed);
    }
}

/// Installs vehicle seat + auto-center support when MnK (`bindings.ini`) is on
/// and the image is build 1.0.2.1 (`blake3_hex`). Call before the title runs.
pub fn install_for(blake3_hex: &str, base: usize) {
    let Some(cfg) = crate::modules::gameinput::mnk::vehicle_settings() else {
        return;
    };
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::warn!(
            "vehicle controls: not for this build, keyboard driving and auto-center stay off"
        );
        return;
    }
    // Always record `BASE` and install the auto-center hook when `bindings.ini` is
    // active so `KeyboardDriving` and `VehicleAutoCenter` toggle 100% live in F10.
    BASE.store(base, Ordering::Release);
    AUTO_CENTER_MODE.store(cfg.auto_center as u8, Ordering::Release);
    if cfg.keyboard_driving {
        KEYBOARD_DRIVING.store(true, Ordering::Relaxed);
        tracing::info!(
            "vehicle controls: keyboard driving on (W/S gas/brake, Space handbrake / boat jump, Q/E aircraft yaw, F5 on-foot toggle)"
        );
    }
    // SAFETY: image of build 1.0.2.1 before title threads start.
    unsafe { install_auto_center(base, cfg.auto_center) };
}

/// # Safety
/// `base` is the mapped title image of build 1.0.2.1 and no title thread runs yet.
unsafe fn install_auto_center(base: usize, mode: AutoCenterMode) {
    let stub = match callhook::after_stub(ac_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "vehicle controls: auto-center not hooked (after_stub failed)");
            return;
        }
    };
    AC_AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: `redirect_call` checks the 5 bytes match before patching.
    match unsafe {
        callhook::redirect_call(
            base + AUTO_CENTER_CALL_SITE,
            base + AUTO_CENTER_UPDATE,
            ac_entered,
        )
    } {
        Ok(()) => {
            AC_HOOKED.store(true, Ordering::Release);
            tracing::info!(
                mode = mode.as_str(),
                "vehicle controls: camera auto-center hook installed (F8 cycles auto/off/on)"
            );
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "vehicle controls: auto-center call not hooked, stock auto-center stays"
            );
        }
    }
}

unsafe extern "C" fn ac_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and return slot.
    let regs = unsafe { &mut *regs };
    let Ok(Some((heading, pitch))) = std::panic::catch_unwind(|| auto_center_state(regs.rcx, regs.rdx))
    else {
        return;
    };
    let after = AC_AFTER.load(Ordering::Relaxed);
    if after == 0 {
        return;
    }
    AC_CALLS.with(|c| c.borrow_mut().push((regs.ret, regs.rcx, heading, pitch)));
    regs.ret = after as u64;
}

unsafe extern "C" fn ac_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, ac, heading, pitch)) = AC_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::abort_lost_return("ac_returned");
    };
    // SAFETY: `after_stub`'s return slot.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ac` was pointer-checked in `auto_center_state` on this same thread.
        unsafe { hold_auto_center(ac, heading, pitch) };
    });
}

/// Reads the current heading and pitch followed by `camFollowAutoCenter` at `ac`
/// when auto-centering should be bypassed (`flag == 0` and player seated in a vehicle).
fn auto_center_state(ac: u64, flag: u64) -> Option<(f32, f32)> {
    if !should_bypass_auto_center() || (flag & 0xff) != 0 || !ptr_ok(ac) || seat() == Seat::None {
        return None;
    }
    // SAFETY: `ac + 0xd8` and `ac + 0xe0` hold pointers to the current heading and
    // pitch floats (verified in `0x140b69900` `camFollowAutoCenter::Update`), each checked.
    let (h, p) = unsafe {
        let h_ptr = ((ac + 0xd8) as *const u64).read_unaligned();
        let p_ptr = ((ac + 0xe0) as *const u64).read_unaligned();
        if !ptr_ok(h_ptr) || !ptr_ok(p_ptr) {
            return None;
        }
        (
            (h_ptr as *const f32).read_unaligned(),
            (p_ptr as *const f32).read_unaligned(),
        )
    };
    (h.is_finite() && p.is_finite()).then_some((h, p))
}

/// Places a 0x1c-byte damped spring at rest at `val`.
///
/// # Safety
/// `spring` points to a valid damped-spring subobject inside `camFollowAutoCenter`.
unsafe fn reset_spring(spring: *mut u8, val: f32) {
    // SAFETY: forwarded from caller.
    unsafe {
        spring.cast::<f32>().write_unaligned(val);
        spring.add(0x04).cast::<f32>().write_unaligned(0.0);
        spring.add(0x10).cast::<f32>().write_unaligned(val);
        spring.add(0x18).cast::<f32>().write_unaligned(1.0);
    }
}

/// Holds `camFollowAutoCenter`'s outputs at `(heading, pitch)` with its springs at rest,
/// matching `0x140b69900` (`Update`) and `0x140b6a610` (`Reset`) without touching internal pointers.
///
/// # Safety
/// `ac` is the live `camFollowAutoCenter` whose `Update` just returned.
unsafe fn hold_auto_center(ac: u64, heading: f32, pitch: f32) {
    let out = [heading, pitch, 0.0f32, 0.0f32];
    // SAFETY: `ac` was validated by `ptr_ok`; `out_ptr` is validated before writing.
    unsafe {
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        let a = ac as *mut u8;
        a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(a.add(0x48), 0.0);
        reset_spring(a.add(0x64), 0.0);
        reset_spring(a.add(0x80), heading);
        reset_spring(a.add(0x9c), pitch);
        a.add(0x178).cast::<f32>().write_unaligned(0.0);
    }
}

fn in_play(base: usize) -> bool {
    if crate::mouselook::map_active() {
        return false;
    }
    // SAFETY: `.data` globals of build 1.0.2.1.
    unsafe {
        *((base + UI_FRONTEND_ACTIVE) as *const u8) == 0
            && *((base + USER_PAUSE) as *const u8) == 0
            && *((base + MENU_PAUSE) as *const u8) == 0
            && *((base + SYS_PAUSE) as *const u8) == 0
            && ((base + LOCAL_PLAYER) as *const u64).read_unaligned() != 0
    }
}

/// Whether the supported title has a local player and gameplay input is active.
pub(crate) fn in_world() -> bool {
    let base = BASE.load(Ordering::Acquire);
    base != 0 && in_play(base)
}

/// Who the player is, where the title says so: its model's name (`+0x174`)
/// and its person's (`+0x110`) must agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Character {
    Jason,
    Lucia,
}

/// Model info of the player's ped (`[ped + 0x20]`): joaat of the model's name,
/// and of the person it is.
const PED_MODEL_NAME_OFF: u64 = 0x174;
const PED_PERSON_OFF: u64 = 0x110;
const CHARACTERS: [(Character, u32, u32); 2] = [
    (Character::Jason, 0x072b_3ff4, 0x257e_5bac), // "player_jason", "jason"
    (Character::Lucia, 0xd058_819f, 0x2fe5_af54), // "player_lucia", "lucia"
];

/// The player's character; `None` with no player, another model, or anything
/// that makes no sense.
///
/// # Safety
/// `base` is 0 or the title's image of build 1.0.2.1.
pub(crate) unsafe fn character(base: usize) -> Option<Character> {
    if base == 0 {
        return None;
    }
    // SAFETY: `.data` global of build 1.0.2.1; the ped and its model info are
    // pointer-checked and the ped's type is checked first.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        let model = ((player + 0x20) as *const u64).read_unaligned();
        if !ptr_ok(model) {
            return None;
        }
        let name = ((model + PED_MODEL_NAME_OFF) as *const u32).read_unaligned();
        let person = ((model + PED_PERSON_OFF) as *const u32).read_unaligned();
        CHARACTERS.iter().find(|c| (c.1, c.2) == (name, person)).map(|c| c.0)
    }
}

/// The player's ped component that holds the wanted level, at `+0x5f2c`. The
/// title keeps a copy of it at `0x147446558`, taken by `0x14088b687`. Both
/// followed the stars from 0 to 5 in play tests; 6 was never seen.
const WANTED_COMP: usize = 0x4a;
const WANTED_LEVEL_OFF: u64 = 0x5f2c;
const WANTED_COPY: usize = 0x0744_6558;
/// The most stars the title shows.
pub(crate) const WANTED_MAX: u32 = 6;

/// The wanted level and the title's copy of it; `None` where they cannot be read.
///
/// # Safety
/// `base` is 0 or the title's image of build 1.0.2.1.
unsafe fn wanted_fields(base: usize) -> Option<(u32, u32)> {
    if base == 0 {
        return None;
    }
    // SAFETY: `.data` globals of build 1.0.2.1, pointer- and size-checked.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        if (handle & 0x003e_0000) != 0x0006_0000 {
            return None;
        }
        let stride = ((base + PED_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + PED_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + PED_COMP_POOLS) as *const u64).read_unaligned();
        let (comp, size) = ecs_slot_with_size((handle & INVALID_HANDLE_IDX) as usize, stride, map, pools, WANTED_COMP)?;
        if size < WANTED_LEVEL_OFF + 4 {
            return None;
        }
        let level = ((comp + WANTED_LEVEL_OFF) as *const u32).read_unaligned();
        Some((level, ((base + WANTED_COPY) as *const u32).read_unaligned()))
    }
}

/// The stars, only when the level and the title's copy agree and lie in 0 to
/// 6; `None` for anything else.
pub(crate) fn wanted_stars_of(fields: Option<(u32, u32)>) -> Option<u8> {
    let (level, copy) = fields?;
    (level == copy && level <= WANTED_MAX).then_some(level as u8)
}

/// The player's wanted stars, as [`wanted_stars_of`] takes them.
///
/// # Safety
/// `base` is 0 or the title's image of build 1.0.2.1.
#[cfg_attr(test, allow(dead_code))]
pub(crate) unsafe fn wanted_stars(base: usize) -> Option<u8> {
    // SAFETY: the caller's promise.
    wanted_stars_of(unsafe { wanted_fields(base) })
}

/// Where the local player sits (`None` on foot, out of play, or unhooked).
pub fn seat() -> Seat {
    static LAST: AtomicU8 = AtomicU8::new(0);
    static LAST_WHEELCHAIR: AtomicBool = AtomicBool::new(false);
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: `BASE` is set only for the image of build 1.0.2.1.
    let (seat, veh_type, wheelchair) = unsafe { seat_in(base) }.unwrap_or((Seat::None, None, false));
    let code = seat as u8;
    if LAST.swap(code, Ordering::Relaxed) != code {
        tracing::debug!(?seat, ?veh_type, wheelchair, "vehicle controls: seat changed");
        if seat == Seat::DronePilot {
            tracing::info!(?veh_type, "vehicle controls: drone detected, using default flight inputs");
        }
    }
    if LAST_WHEELCHAIR.swap(wheelchair, Ordering::Relaxed) != wheelchair && wheelchair {
        tracing::info!(
            ?veh_type,
            "vehicle controls: wheelchair detected, keeping on-foot LT/RT aim and shoot"
        );
    }
    seat
}

/// Which pair of trigger settings counts now ([`trigger_place`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriggerPlace {
    /// On foot or a passenger (a wheelchair too): Aim and Shoot Trigger.
    OnFoot,
    /// The driver's seat of any vehicle: Brake and Gas Trigger.
    Driving,
    /// Out of play, or the seat cannot be read surely: Trigger Strength.
    Unsure,
}

/// Where the player is for the triggers: the driver's seat of a car, bike,
/// boat or aircraft, and flying a drone, is driving; a passenger's seat and a
/// wheelchair are on foot, as the title's own L2 and R2 are there.
///
/// # Safety
/// `base` is 0 or the title's image of build 1.0.2.1.
#[cfg_attr(test, allow(dead_code))]
pub(crate) unsafe fn trigger_place(base: usize) -> TriggerPlace {
    if base == 0 || !in_play(base) {
        return TriggerPlace::Unsure;
    }
    // SAFETY: the caller's.
    match unsafe { seat_in(base) } {
        Some((Seat::Driver | Seat::BoatDriver | Seat::AircraftPilot | Seat::DronePilot, ..)) => TriggerPlace::Driving,
        Some((Seat::Passenger, ..)) => TriggerPlace::OnFoot,
        // No vehicle found: on foot only if the vehicle data says so too.
        // SAFETY: the caller's.
        Some((Seat::None, ..)) => match unsafe { in_vehicle(base) } {
            Ok(false) => TriggerPlace::OnFoot,
            Ok(true) => TriggerPlace::Unsure,
            Err(Unknown { check, values }) => {
                /// The checks that were logged, by [`Check`].
                static LOGGED: AtomicU8 = AtomicU8::new(0);
                let bit = 1 << check as u8;
                if LOGGED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                    tracing::warn!(
                        "adaptive triggers: not sure whether the player is on foot, so Trigger strength counts meanwhile: {} ({})",
                        check.text(),
                        values.map(|(name, value)| format!("{name}={value:#x}")).join(" "),
                    );
                }
                TriggerPlace::Unsure
            }
        },
        None => TriggerPlace::Unsure,
    }
}

/// What [`in_vehicle`] could not make sense of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    Player,
    Handle,
    Tables,
    Component,
    AltComponent,
    Vehicle,
    AltVehicle,
}

impl Check {
    fn text(self) -> &'static str {
        match self {
            Self::Player => "the player is not a ped",
            Self::Handle => "the player's handle is not a ped's",
            Self::Tables => "the component tables cannot be read",
            Self::Component => "the vehicle component cannot be read",
            Self::AltComponent => "the second vehicle component cannot be read",
            Self::Vehicle => "the vehicle component's vehicle is not one",
            Self::AltVehicle => "the second vehicle component's vehicle is not one",
        }
    }
}

/// The check that failed and the values it read, for the log.
#[derive(Debug)]
struct Unknown {
    check: Check,
    values: [(&'static str, u64); 3],
}

/// Whether the local player is in a vehicle, from the same data as
/// [`vehicle_ped_is_in`]; an error where that cannot be read or makes no sense.
/// A component that says "in a vehicle" with an empty pointer is in none, as
/// there.
///
/// # Safety
/// `base` is the title's image of build 1.0.2.1.
unsafe fn in_vehicle(base: usize) -> Result<bool, Unknown> {
    let unknown = |check, values| Err(Unknown { check, values });
    // SAFETY: `.data` globals of build 1.0.2.1, pointer-checked at every step.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        let kind = |entity: u64| if ptr_ok(entity) { ((entity + 0x30) as *const u8).read() } else { 0 };
        if kind(player) != ENTITY_TYPE_PED {
            return unknown(Check::Player, [("player", player), ("type", kind(player).into()), ("expected", ENTITY_TYPE_PED.into())]);
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        let ent_idx = (handle & INVALID_HANDLE_IDX) as usize;
        if (handle & 0x003e_0000) != 0x0006_0000 || ent_idx >= 0x1_0000 {
            return unknown(Check::Handle, [("handle", handle.into()), ("type", u64::from(handle >> 17 & 0x1f)), ("index", ent_idx as u64)]);
        }
        let stride = ((base + PED_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + PED_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + PED_COMP_POOLS) as *const u64).read_unaligned();
        if !(PED_COMP_VEHICLE + 1..=0x400).contains(&stride) || !ptr_ok_u16(map) || !ptr_ok(pools) {
            return unknown(Check::Tables, [("stride", stride as u64), ("map", map), ("pools", pools)]);
        }
        // Each: the component, where it says so, the vehicle, and its checks. A
        // vehicle in either counts, whatever the other says.
        let mut answer = Ok(false);
        for (comp_id, flag, bit, vehicle, readable, sensible) in [
            (PED_COMP_VEHICLE, 0x10, PED_IN_VEHICLE_BIT as u8, 0x898, Check::Component, Check::Vehicle),
            (PED_COMP_VEH_ALT, 0xdb2, 1, 0xda0, Check::AltComponent, Check::AltVehicle),
        ] {
            let slot = (map as *const u16).add(ent_idx * stride + comp_id).read_unaligned();
            if slot == 0xffff {
                continue; // a ped without the component
            }
            let Some(comp) = ped_comp(base, handle, comp_id) else {
                let pool = (pools + (comp_id * 16) as u64) as *const u64;
                let (start, size) = (pool.read_unaligned(), pool.add(1).read_unaligned());
                answer = answer.and(unknown(readable, [("slot", slot.into()), ("pool", start), ("size", size)]));
                continue;
            };
            let flags = ((comp + flag) as *const u8).read();
            let veh = ((comp + vehicle) as *const u64).read_unaligned();
            if flags & bit == 0 || veh == 0 {
                continue;
            }
            if kind(veh) == ENTITY_TYPE_VEHICLE {
                return Ok(true);
            }
            answer = answer.and(unknown(sensible, [("flags", flags.into()), ("vehicle", veh), ("type", kind(veh).into())]));
        }
        answer
    }
}

/// The seat, the vehicle's type and whether it is a wheelchair; `None` out of
/// play.
///
/// # Safety
/// `base` is 0 or the title's image of build 1.0.2.1.
unsafe fn seat_in(base: usize) -> Option<(Seat, Option<u32>, bool)> {
    if base == 0 || !in_play(base) {
        return None;
    }
    // SAFETY: build 1.0.2.1 local player & ECS state, pointer-checked at every step.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player) {
            return None;
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        Some(match vehicle_ped_is_in(base, player, handle) {
            None => (Seat::None, None, false),
            Some(veh) if is_driver_of(base, veh, player) => {
                let vt = vehicle_model_type(veh);
                // Wheelchairs keep the player in seat 0 while using on-foot
                // LT/RT aim & shoot controls (matching `0x144efb330`); report
                // `Passenger` so driving remaps stay off and auto-center holds.
                if vehicle_has_tag(base, veh, VEH_TAG_WHEELCHAIR) {
                    (Seat::Passenger, vt, true)
                } else {
                    (classify_driver_seat(vt, || vehicle_has_tag(base, veh, VEH_TAG_DRONE)), vt, false)
                }
            }
            Some(veh) => (Seat::Passenger, vehicle_model_type(veh), false),
        })
    }
}

unsafe fn director_rendering(dir: u64, dominant: u64) -> bool {
    if !ptr_ok(dir) {
        return false;
    }
    if dir == dominant {
        return true;
    }
    // SAFETY: pointer-checked `camBaseDirector*`.
    unsafe {
        let render_state = ((dir + CAM_DIR_RENDER_STATE_OFF) as *const u32).read_unaligned();
        let paused = ((dir + CAM_DIR_PAUSED_OFF) as *const u8).read();
        paused == 0 && render_state < 3
    }
}

unsafe fn cinematic_camera_active_in(base: usize) -> (bool, &'static str) {
    // SAFETY: `.data` globals of build 1.0.2.1 (or test arena).
    unsafe {
        let dominant = ((base + CAM_DOMINANT_DIRECTOR) as *const u64).read_unaligned();
        let gameplay = ((base + CAM_GAMEPLAY_DIRECTOR) as *const u64).read_unaligned();
        let cin_a = ((base + CAM_CINEMATIC_DIRECTOR) as *const u64).read_unaligned();
        let cin_b = ((base + CAM_CINEMATIC_ALT_DIRECTOR) as *const u64).read_unaligned();
        if director_rendering(cin_a, dominant) {
            return (true, "cinematic_1470");
        }
        if director_rendering(cin_b, dominant) {
            return (true, "cinematic_1478");
        }
        if ptr_ok(dominant) && ptr_ok(gameplay) && dominant != gameplay {
            return (true, "non_gameplay");
        }
        (false, "gameplay")
    }
}

/// Whether the game's vehicle Cinematic Camera (`camCinematicDirector`) or a non-gameplay
/// camera director is currently active.
pub fn is_cinematic_camera_active() -> bool {
    static LAST: AtomicBool = AtomicBool::new(false);
    let base = BASE.load(Ordering::Acquire);
    let (active, src) = if base == 0 || !in_play(base) {
        (false, "inactive")
    } else {
        // SAFETY: `BASE` is set only for build 1.0.2.1.
        unsafe { cinematic_camera_active_in(base) }
    };
    if LAST.swap(active, Ordering::Relaxed) != active {
        tracing::debug!(active, src, "vehicle controls: cinematic camera changed");
    }
    active
}

/// True only when one of the dedicated `camCinematicDirector` instances (`0x098c_1470`
/// or `0x098c_1478`) is actively rendering (excludes scripted minigame directors).
pub fn is_true_cinematic_camera_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !in_play(base) {
        return false;
    }
    // SAFETY: `BASE` is set only for build 1.0.2.1; director globals lie in `.data`.
    unsafe {
        let dominant = ((base + CAM_DOMINANT_DIRECTOR) as *const u64).read_unaligned();
        let cin_a = ((base + CAM_CINEMATIC_DIRECTOR) as *const u64).read_unaligned();
        let cin_b = ((base + CAM_CINEMATIC_ALT_DIRECTOR) as *const u64).read_unaligned();
        director_rendering(cin_a, dominant) || director_rendering(cin_b, dominant)
    }
}

unsafe fn ecs_slot_with_size(
    ent_idx: usize,
    stride: usize,
    map: u64,
    pools: u64,
    comp_id: usize,
) -> Option<(u64, u64)> {
    if ent_idx >= 0x1_0000
        || stride == 0
        || stride > 0x400
        || comp_id >= stride
        || !ptr_ok_u16(map)
        || !ptr_ok(pools)
    {
        return None;
    }
    // SAFETY: pointer-checked tables, `comp_id < stride`.
    unsafe {
        let slot = (map as *const u16)
            .add(ent_idx * stride + comp_id)
            .read_unaligned();
        if slot == 0xffff {
            return None;
        }
        let pool_base = ((pools + (comp_id * 16) as u64) as *const u64).read_unaligned();
        let elem_size = ((pools + (comp_id * 16 + 8) as u64) as *const u64).read_unaligned();
        if !ptr_ok(pool_base) || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let comp = pool_base.checked_add(u64::from(slot).checked_mul(elem_size)?)?;
        ptr_ok(comp).then_some((comp, elem_size))
    }
}

unsafe fn ecs_slot_ptr(
    ent_idx: usize,
    stride: usize,
    map: u64,
    pools: u64,
    comp_id: usize,
) -> Option<u64> {
    // SAFETY: forwarded to `ecs_slot_with_size`.
    unsafe { ecs_slot_with_size(ent_idx, stride, map, pools, comp_id) }.map(|(comp, _)| comp)
}

unsafe fn ped_comp(base: usize, ped_handle: u32, comp_id: usize) -> Option<u64> {
    if (ped_handle & 0x003e_0000) != 0x0006_0000 {
        return None;
    }
    // SAFETY: `.data` globals of build 1.0.2.1.
    unsafe {
        let stride = ((base + PED_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + PED_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + PED_COMP_POOLS) as *const u64).read_unaligned();
        ecs_slot_ptr(
            (ped_handle & INVALID_HANDLE_IDX) as usize,
            stride,
            map,
            pools,
            comp_id,
        )
    }
}

unsafe fn ped_from_pool_ref(base: usize, ped_ref: u32) -> Option<u64> {
    let idx = ped_ref & INVALID_HANDLE_IDX;
    if idx == INVALID_HANDLE_IDX {
        return None;
    }
    // SAFETY: ped pool `.data` global, pointer-checked.
    unsafe {
        let mut pool = ((base + PED_POOL) as *const u64).read_unaligned();
        if !ptr_ok(pool) {
            pool = ((base + ENTITY_POOL_PED) as *const u64).read_unaligned();
        }
        if !ptr_ok(pool) {
            return None;
        }
        let storage = (pool as *const u64).read_unaligned();
        let elem_size = u64::from(((pool + 0x08) as *const u32).read_unaligned());
        let flags_ptr = ((pool + 0x28) as *const u64).read_unaligned();
        let occ_mask = ((pool + 0x30) as *const u32).read_unaligned();
        if !ptr_ok(storage)
            || !ptr_ok(flags_ptr)
            || occ_mask == 0
            || !(1..=0x4_0000).contains(&elem_size)
        {
            return None;
        }
        let flag = ((flags_ptr + u64::from(idx) * 4) as *const u32).read_unaligned();
        if (flag & occ_mask) != occ_mask || (flag & 0x07fe_0000) != (ped_ref & 0xfffe_0000) {
            return None;
        }
        let ped = storage.checked_add(u64::from(idx).checked_mul(elem_size)?)?;
        (ptr_ok(ped) && ((ped + 0x30) as *const u8).read() == ENTITY_TYPE_PED).then_some(ped)
    }
}

unsafe fn vehicle_ped_is_in(base: usize, player: u64, ped_handle: u32) -> Option<u64> {
    // SAFETY: checked player ped and vehicle components.
    unsafe {
        if ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        if let Some(comp) = ped_comp(base, ped_handle, PED_COMP_VEHICLE) {
            let flags = ((comp + 0x10) as *const u32).read_unaligned();
            let veh = ((comp + 0x898) as *const u64).read_unaligned();
            if flags & PED_IN_VEHICLE_BIT != 0
                && ptr_ok(veh)
                && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE
            {
                return Some(veh);
            }
        }
        if let Some(comp) = ped_comp(base, ped_handle, PED_COMP_VEH_ALT)
            && ((comp + 0xdb2) as *const u8).read() & 1 != 0
        {
            let veh = ((comp + 0xda0) as *const u64).read_unaligned();
            if ptr_ok(veh) && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE {
                return Some(veh);
            }
        }
        None
    }
}

unsafe fn veh_seat_comp(base: usize, veh_handle: u32) -> Option<u64> {
    if (veh_handle & 0x003e_0000) != 0x0004_0000 {
        return None;
    }
    let ent_idx = (veh_handle & INVALID_HANDLE_IDX) as usize;
    let type_idx = ((veh_handle >> 17) & 0x1f) as usize;
    // SAFETY: component registry in `.data` (32 entries).
    unsafe {
        let reg = base + GLOBAL_COMP_REGISTRY + type_idx * GLOBAL_COMP_REG_STRIDE;
        let stride = ((reg + 0x14) as *const u32).read_unaligned() as usize;
        let comp_slot = ((reg + VEH_SEAT_COMP_SLOT_OFF) as *const u8).read() as usize;
        if comp_slot == 0xff {
            return None;
        }
        let map = ((reg + 0x20) as *const u64).read_unaligned();
        let pools = ((reg + 0x30) as *const u64).read_unaligned();
        ecs_slot_ptr(ent_idx, stride, map, pools, comp_slot)
    }
}

unsafe fn is_driver_of(base: usize, veh: u64, player: u64) -> bool {
    // SAFETY: vehicle seat manager (`seat_comp + 0x40`) and driver ped.
    unsafe {
        let veh_handle = ((veh + 0x9c) as *const u32).read_unaligned();
        let Some(seat_comp) = veh_seat_comp(base, veh_handle) else {
            return false;
        };
        let seat_mgr = seat_comp + 0x40;
        let driver_seat = (seat_mgr as *const u8).read() as usize;
        if driver_seat > 0x0f {
            return false;
        }
        let ped_ref =
            ((seat_mgr + 0x44 + (driver_seat * 4) as u64) as *const u32).read_unaligned();
        ped_from_pool_ref(base, ped_ref) == Some(player)
    }
}

fn classify_driver_seat(veh_type: Option<u32>, is_drone: impl FnOnce() -> bool) -> Seat {
    match veh_type {
        Some(t) if t <= 31 && (VEH_TYPE_AIRCRAFT_MASK >> t) & 1 != 0 => {
            if is_drone() { Seat::DronePilot } else { Seat::AircraftPilot }
        }
        Some(t) if t <= 31 && (VEH_TYPE_BOAT_MASK >> t) & 1 != 0 => Seat::BoatDriver,
        _ => Seat::Driver,
    }
}

unsafe fn veh_has_tag(base: usize, veh_handle: u32, tag_hash: u32) -> bool {
    if (veh_handle & 0x003e_0000) != 0x0004_0000 {
        return false;
    }
    let ent_idx = (veh_handle & INVALID_HANDLE_IDX) as usize;
    // SAFETY: build 1.0.2.1 vehicle ECS component `0x0d` (`0x144db6340`) and tag
    // bitset lookup (`0x1401a2a90` / `0x1432ebd00`), pointer- and bounds-checked.
    unsafe {
        let stride = ((base + VEH_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + VEH_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + VEH_COMP_POOLS) as *const u64).read_unaligned();
        let Some((comp, elem_size)) =
            ecs_slot_with_size(ent_idx, stride, map, pools, VEH_COMP_TAGS)
        else {
            return false;
        };
        let mgr = ((base + VEH_TAG_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return false;
        }
        let table = ((mgr + 0x10) as *const u64).read_unaligned();
        let limit = ((mgr + 0x3c) as *const i32).read_unaligned();
        if !ptr_ok(table) || limit <= 0 {
            return false;
        }
        let count = ((table + 0x14) as *const u32).read_unaligned();
        let hashes = ((table + 0x18) as *const u64).read_unaligned();
        if count == 0 || count > 8192 || !ptr_ok(hashes) {
            return false;
        }
        let max_bits = (limit as u32).min(4096);
        let Some(bit) = (0..count).find(|&i| {
            ((hashes + u64::from(i) * 4) as *const u32).read_unaligned() == tag_hash
        }) else {
            return false;
        };
        if bit >= max_bits {
            return false;
        }
        let word_off = VEH_TAGS_BITSET_OFF + u64::from(bit >> 5) * 4;
        if word_off.checked_add(4).is_none_or(|end| end > elem_size) {
            return false;
        }
        let word = ((comp + word_off) as *const u32).read_unaligned();
        (word >> (bit & 31)) & 1 != 0
    }
}

unsafe fn vehicle_has_tag(base: usize, veh: u64, tag_hash: u32) -> bool {
    let veh = veh & !0x0f;
    if !ptr_ok(veh) {
        return false;
    }
    // SAFETY: pointer-checked `CVehicle`; `+0x9c` is its ECS handle.
    unsafe {
        let veh_handle = ((veh + 0x9c) as *const u32).read_unaligned();
        veh_has_tag(base, veh_handle, tag_hash)
    }
}

unsafe fn vehicle_model_type(veh: u64) -> Option<u32> {
    let veh = veh & !0x0f;
    if !ptr_ok(veh) {
        return None;
    }
    // SAFETY: pointer-checked `CVehicleModelInfo`.
    unsafe {
        let model_info = ((veh + 0x20) as *const u64).read_unaligned();
        if !ptr_ok(model_info)
            || ((model_info + 0x99) as *const u8).read() & MODEL_TYPE_MASK != MODEL_TYPE_VEHICLE
        {
            return None;
        }
        Some(((model_info + VEH_MODEL_TYPE_OFF) as *const u32).read_unaligned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::mnk;
    use std::fs;

    fn write_u64(buf: &mut [u8], off: usize, val: u64) {
        buf[off..off + 8].copy_from_slice(&val.to_ne_bytes());
    }

    fn write_u32(buf: &mut [u8], off: usize, val: u32) {
        buf[off..off + 4].copy_from_slice(&val.to_ne_bytes());
    }

    #[test]
    fn classify_driver_seat_separates_aircraft_boats_and_land_vehicles() {
        for air in [1, 5, 6] {
            assert_eq!(classify_driver_seat(Some(air), || false), Seat::AircraftPilot);
        }
        for boat in [9, 10, 11] {
            assert_eq!(classify_driver_seat(Some(boat), || unreachable!()), Seat::BoatDriver);
        }
        for land in [0, 2, 7, 8, 12, 13] {
            assert_eq!(classify_driver_seat(Some(land), || unreachable!()), Seat::Driver);
        }
        assert_eq!(classify_driver_seat(None, || unreachable!()), Seat::Driver);
        assert_eq!(classify_driver_seat(Some(99), || unreachable!()), Seat::Driver);
    }

    fn press_f8(hooked: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;
        AC_HOOKED.store(hooked, Ordering::Release);
        let _ = mnk::window_message(std::ptr::null_mut(), WM_KEYDOWN, 0x77, 0);
    }

    fn assert_auto_center(expected: AutoCenterMode) {
        let live = AutoCenterMode::from_u8(AUTO_CENTER_MODE.load(Ordering::Acquire));
        assert_eq!(live, expected);
        assert_eq!(mnk::vehicle_auto_center_mode(), expected);
        assert_eq!(should_bypass_auto_center(), expected == AutoCenterMode::Off);
    }

    #[test]
    fn f8_keeps_the_camera_and_f10_in_sync_when_saving_fails() {
        mnk::tests::with_hotkey_bindings(|ini| {
            let saved = fs::read_to_string(&ini).unwrap();
            let blocker = mnk::block_binding_save(&ini);
            press_f8(true);
            drop(blocker);
            let mut permissions = fs::metadata(&ini).unwrap().permissions();
            let original = permissions.clone();
            permissions.set_readonly(true);
            fs::set_permissions(&ini, permissions).unwrap();
            press_f8(true);
            fs::set_permissions(&ini, original).unwrap();
            assert_auto_center(AutoCenterMode::Auto);
            assert_eq!(fs::read_to_string(&ini).unwrap(), saved);

            for (mode, setting) in [
                (AutoCenterMode::Off, "VehicleAutoCenter = off"),
                (AutoCenterMode::On, "VehicleAutoCenter = on"),
                (AutoCenterMode::Auto, "VehicleAutoCenter = auto"),
            ] {
                press_f8(true);
                assert_auto_center(mode);
                let text = fs::read_to_string(&ini).unwrap();
                assert!(
                    text.lines().any(|line| line == setting),
                    "missing {setting}"
                );
            }
        });
    }

    #[test]
    fn f8_cycles_the_latest_valid_edit_before_the_watcher_runs() {
        mnk::tests::with_hotkey_bindings(|ini| {
            let edited = "MoveUp = S\nvehicle_auto_center = off\n";
            fs::write(&ini, edited).unwrap();
            assert_auto_center(AutoCenterMode::Auto);
            // Without the camera hook, F8 is not VODKA's key.
            press_f8(false);
            assert_auto_center(AutoCenterMode::Auto);
            assert_eq!(fs::read_to_string(&ini).unwrap(), edited);

            press_f8(true);
            assert_auto_center(AutoCenterMode::On);
            assert_eq!(
                fs::read_to_string(&ini).unwrap(),
                "MoveUp = S\nVehicleAutoCenter = on\n"
            );

            let invalid = "MoveUp = S\nVehicleAutoCenter = invalid\n";
            fs::write(&ini, invalid).unwrap();
            press_f8(true);
            assert_auto_center(AutoCenterMode::On);
            assert_eq!(fs::read_to_string(ini).unwrap(), invalid);
        });
    }

    #[test]
    fn auto_center_mode_delays_for_1_5s_and_cycles() {
        assert!(!should_bypass_auto_center_at(AutoCenterMode::On, 100, 200));
        assert!(should_bypass_auto_center_at(AutoCenterMode::Off, 0, 10_000_000));
        assert!(!should_bypass_auto_center_at(AutoCenterMode::Auto, 0, 500_000));
        assert!(should_bypass_auto_center_at(
            AutoCenterMode::Auto,
            1_000_000,
            2_499_999
        ));
        assert!(!should_bypass_auto_center_at(
            AutoCenterMode::Auto,
            1_000_000,
            2_500_000
        ));
        assert_eq!(AutoCenterMode::On.cycled(), AutoCenterMode::Auto);
        assert_eq!(AutoCenterMode::Auto.cycled(), AutoCenterMode::Off);
        assert_eq!(AutoCenterMode::Off.cycled(), AutoCenterMode::On);
    }

    #[test]
    fn auto_center_hold_resets_springs_and_preserves_internal_pointers() {
        let mut ac = vec![0u64; 0x40]; // 0x200 bytes, 8-byte aligned
        let mut out_vec = [9.0f32, 9.0, 9.0, 9.0];
        let ac_bytes = unsafe {
            std::slice::from_raw_parts_mut(ac.as_mut_ptr().cast::<u8>(), ac.len() * 8)
        };
        let out_ptr = out_vec.as_mut_ptr() as u64;
        write_u64(ac_bytes, 0xe8, out_ptr);
        // Sentinel pointers in the +0x138..+0x178 range (including +0x150 and +0x158)
        // must remain completely untouched so camFollowAutoCenter::Update never dereferences null.
        let sentinel_150 = 0x0000_0267_3bef_0150u64;
        let sentinel_158 = 0x0000_0267_3bef_0158u64;
        write_u64(ac_bytes, 0x150, sentinel_150);
        write_u64(ac_bytes, 0x158, sentinel_158);
        ac_bytes[0x178..0x17c].copy_from_slice(&42.0f32.to_ne_bytes());
        ac_bytes[0x17c..0x180].copy_from_slice(&7.0f32.to_ne_bytes());

        unsafe { hold_auto_center(ac.as_mut_ptr() as u64, 1.25, -0.35) };

        assert_eq!(out_vec, [1.25, -0.35, 0.0, 0.0]);
        let read_f32 = |off: usize| f32::from_ne_bytes(ac_bytes[off..off + 4].try_into().unwrap());
        let read_u64 = |off: usize| u64::from_ne_bytes(ac_bytes[off..off + 8].try_into().unwrap());
        assert_eq!(read_f32(0xf0), 1.25);
        assert_eq!(read_f32(0xf4), -0.35);
        assert_eq!(read_f32(0x80), 1.25);
        assert_eq!(read_f32(0x9c), -0.35);
        assert_eq!(read_f32(0x178), 0.0);
        assert_eq!(read_f32(0x17c), 7.0, "+0x17c must stay untouched");
        assert_eq!(read_u64(0x150), sentinel_150, "+0x150 internal pointer must stay untouched");
        assert_eq!(read_u64(0x158), sentinel_158, "+0x158 internal pointer must stay untouched");
    }

    #[test]
    fn cinematic_camera_active_matches_dominant_director_pointer() {
        let mut arena = vec![0u8; CAM_GAMEPLAY_DIRECTOR + 16];
        let base = arena.as_ptr() as usize;
        let mut cin_a = vec![0u64; 0x60];
        let mut cin_b = vec![0u64; 0x60];
        let gameplay = vec![0u64; 0x60];
        let other = vec![0u64; 0x60];
        let set_rs = |dir: &mut Vec<u64>, val: u32| {
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(dir.as_mut_ptr().cast::<u8>(), dir.len() * 8)
            };
            write_u32(bytes, CAM_DIR_RENDER_STATE_OFF as usize, val);
        };
        set_rs(&mut cin_a, 3);
        set_rs(&mut cin_b, 3);
        let cin_a_ptr = cin_a.as_ptr() as u64;
        let cin_b_ptr = cin_b.as_ptr() as u64;
        let game_ptr = gameplay.as_ptr() as u64;
        let other_ptr = other.as_ptr() as u64;
        unsafe {
            assert!(!cinematic_camera_active_in(base).0);
            write_u64(&mut arena, CAM_GAMEPLAY_DIRECTOR, game_ptr);
            write_u64(&mut arena, CAM_CINEMATIC_DIRECTOR, cin_a_ptr);
            write_u64(&mut arena, CAM_CINEMATIC_ALT_DIRECTOR, cin_b_ptr);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, game_ptr);
            assert!(!cinematic_camera_active_in(base).0);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, cin_a_ptr);
            assert_eq!(cinematic_camera_active_in(base), (true, "cinematic_1470"));
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, cin_b_ptr);
            assert_eq!(cinematic_camera_active_in(base), (true, "cinematic_1478"));
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, game_ptr);
            set_rs(&mut cin_b, 1);
            assert_eq!(cinematic_camera_active_in(base), (true, "cinematic_1478"));
            set_rs(&mut cin_b, 3);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, other_ptr);
            assert_eq!(cinematic_camera_active_in(base), (true, "non_gameplay"));
        }
    }

    #[test]
    fn wanted_stars_count_only_when_level_and_copy_agree_within_six() {
        for stars in 0..=6 {
            assert_eq!(wanted_stars_of(Some((stars, stars))), Some(stars as u8));
        }
        for fields in [None, Some((7, 7)), Some((u32::MAX, u32::MAX)), Some((2, 3)), Some((0, 5)), Some((5, 0))] {
            assert_eq!(wanted_stars_of(fields), None, "{fields:?}");
        }
        // SAFETY: no image: nothing is read.
        assert_eq!(unsafe { wanted_stars(0) }, None);
    }

    #[test]
    fn the_character_is_told_only_by_both_names() {
        let mut arena = vec![0u8; LOCAL_PLAYER + 8];
        let mut model = vec![0u32; 0x200 / 4];
        let mut player = vec![0u64; 32];
        player[6] = u64::from(ENTITY_TYPE_PED);
        player[4] = model.as_ptr() as u64; // +0x20
        let base = arena.as_ptr() as usize;
        // SAFETY: every table is local to this test.
        let read = |model: &mut Vec<u32>, names: (u32, u32)| unsafe {
            (model[0x174 / 4], model[0x110 / 4]) = names;
            character(base)
        };
        // SAFETY: as above.
        assert_eq!(unsafe { character(0) }, None);
        assert_eq!(read(&mut model, (0x072b_3ff4, 0x257e_5bac)), None, "no player");
        write_u64(&mut arena, LOCAL_PLAYER, player.as_ptr() as u64);
        assert_eq!(read(&mut model, (0x072b_3ff4, 0x257e_5bac)), Some(Character::Jason));
        assert_eq!(read(&mut model, (0xd058_819f, 0x2fe5_af54)), Some(Character::Lucia));
        // Half of one and half of the other, or anyone else: nobody.
        assert_eq!(read(&mut model, (0x072b_3ff4, 0x2fe5_af54)), None);
        assert_eq!(read(&mut model, (0, 0)), None);
        player[6] = u64::from(ENTITY_TYPE_VEHICLE);
        assert_eq!(read(&mut model, (0x072b_3ff4, 0x257e_5bac)), None, "not a ped");
        player[6] = u64::from(ENTITY_TYPE_PED);
        player[4] = 0x20;
        assert_eq!(read(&mut model, (0x072b_3ff4, 0x257e_5bac)), None, "no model");
    }

    #[test]
    fn unreadable_vehicle_data_is_not_on_foot() {
        let mut arena = vec![0u8; PED_COMP_POOLS + 16];
        let base = arena.as_ptr() as usize;
        let (stride, ent_idx) = (0x50usize, 3usize);
        let at = ent_idx * stride;

        let mut vehicle = vec![0u64; 32];
        vehicle[6] = u64::from(ENTITY_TYPE_VEHICLE); // +0x30
        let vehicle_ptr = vehicle.as_ptr() as u64;
        let mut player = vec![0u64; 32];
        player[6] = u64::from(ENTITY_TYPE_PED);
        player[0x98 / 8] = u64::from(0x0006_0000u32 | ent_idx as u32) << 32; // +0x9c

        // One element of each component.
        let comps = [vec![0u64; 0x200], vec![0u64; 0x200]];
        let mut pools = vec![0u64; stride * 2];
        for (comp, id) in comps.iter().zip([PED_COMP_VEHICLE, PED_COMP_VEH_ALT]) {
            pools[id * 2] = comp.as_ptr() as u64;
            pools[id * 2 + 1] = 0x1000;
        }
        let mut comp_map = vec![0xffffu16; (ent_idx + 1) * stride];
        let set = |comp: usize, offset: usize, value: u64| unsafe {
            ((comps[comp].as_ptr() as usize + offset) as *mut u64).write_unaligned(value);
        };

        // Surely on foot: in play, in no vehicle, and in no seat.
        // SAFETY: every table is local to this test.
        let on_foot = |base: usize| unsafe {
            base != 0 && in_play(base) && matches!(in_vehicle(base), Ok(false)) && matches!(seat_in(base), Some((Seat::None, ..)))
        };
        // SAFETY: as above.
        let check = |arena: &[u8]| unsafe {
            (on_foot(arena.as_ptr() as usize), in_vehicle(arena.as_ptr() as usize).map_err(|unknown| unknown.check))
        };
        let unknown = |check| (false, Err(check));
        let on_foot_now = (true, Ok(false));
        assert_eq!(base, arena.as_ptr() as usize);

        // SAFETY: no player is out of play, before any vehicle data is read.
        assert!(!on_foot(0) && !on_foot(base));
        write_u64(&mut arena, LOCAL_PLAYER, player.as_ptr() as u64);
        assert_eq!(check(&arena), unknown(Check::Tables), "no tables");
        write_u32(&mut arena, PED_COMP_STRIDE, stride as u32);
        write_u64(&mut arena, PED_COMP_MAP, comp_map.as_ptr() as u64);
        assert_eq!(check(&arena), unknown(Check::Tables), "no pools");
        write_u64(&mut arena, PED_COMP_POOLS, pools.as_ptr() as u64);
        // Without the components, or with them and nothing set: on foot.
        assert_eq!(check(&arena), on_foot_now);
        comp_map[at + PED_COMP_VEHICLE] = 0;
        comp_map[at + PED_COMP_VEH_ALT] = 0;
        assert_eq!(check(&arena), on_foot_now);

        // Either component says in a vehicle: with one, with none, and with
        // something else.
        let components = [(0, 0x10, 0x20, 0x898, Check::Vehicle), (1, 0xdb2, 1, 0xda0, Check::AltVehicle)];
        for (comp, flag, value, at, nonsense) in components {
            set(comp, flag, value);
            assert_eq!(check(&arena), on_foot_now, "the flag with an empty pointer");
            // Not aligned, no address, and a ped.
            for bad in [vehicle_ptr + 1, 0x20, player.as_ptr() as u64] {
                set(comp, at, bad);
                assert_eq!(check(&arena), unknown(nonsense), "{bad:#x}");
            }
            set(comp, at, vehicle_ptr);
            assert_eq!(check(&arena), (false, Ok(true)));
            // What keyboard driving reads stays as it was.
            assert!(unsafe { seat_in(base) }.is_some_and(|(seat, ..)| seat == Seat::Passenger));
            set(comp, at, 0);
            assert!(unsafe { seat_in(base) }.is_some_and(|(seat, ..)| seat == Seat::None));
            set(comp, flag, 0);
            assert_eq!(check(&arena), on_foot_now);
        }
        // A flag with nothing behind it does not hide the other's vehicle, nor
        // does one with something else.
        for (empty, other) in [(0, 1), (1, 0)] {
            let [(_, flag, value, at, _), (_, flag2, value2, at2, _)] = [components[empty], components[other]];
            set(empty, flag, value);
            set(other, flag2, value2);
            set(other, at2, vehicle_ptr);
            for pointer in [0, 0x20] {
                set(empty, at, pointer);
                assert_eq!(check(&arena), (false, Ok(true)));
            }
            for (comp, offset) in [(empty, flag), (empty, at), (other, flag2), (other, at2)] {
                set(comp, offset, 0);
            }
        }
        assert_eq!(check(&arena), on_foot_now);

        pools[PED_COMP_VEHICLE * 2 + 1] = 0;
        assert_eq!(check(&arena), unknown(Check::Component), "a pool without a size");
        pools[PED_COMP_VEHICLE * 2 + 1] = 0x1000;
        for bad in [0, PED_COMP_VEHICLE as u32, 0x401] {
            write_u32(&mut arena, PED_COMP_STRIDE, bad);
            assert_eq!(check(&arena), unknown(Check::Tables), "stride {bad:#x}");
        }
        write_u32(&mut arena, PED_COMP_STRIDE, stride as u32);
        player[0x98 / 8] = u64::from(0x0004_0000u32 | ent_idx as u32) << 32;
        assert_eq!(check(&arena), unknown(Check::Handle), "a vehicle's handle");
        player[6] = 0;
        assert_eq!(check(&arena), unknown(Check::Player), "not a ped");
    }

    #[test]
    fn vehicle_tags_match_engine_bitset_layout_and_bounds() {
        let mut arena = vec![0u8; VEH_COMP_POOLS + 16];
        let base = arena.as_ptr() as usize;
        let stride = 0x10usize;
        let ent_idx = 3usize;
        let slot = 2u16;
        let elem_size = 0x700u64;

        let mut comp_map = vec![0xffffu16; (ent_idx + 1) * stride];
        comp_map[ent_idx * stride + VEH_COMP_TAGS] = slot;

        let mut pool_buf = vec![0u64; ((slot as usize + 1) * elem_size as usize) / 8];
        let mut pools = vec![0u64; stride * 2];
        pools[VEH_COMP_TAGS * 2] = pool_buf.as_ptr() as u64;
        pools[VEH_COMP_TAGS * 2 + 1] = elem_size;

        let mut hashes = vec![0x1111_1111u32; 48];
        hashes[37] = VEH_TAG_WHEELCHAIR; // word 1, bit 5
        hashes[47] = VEH_TAG_DRONE; // word 1, bit 15 in the observed drone race

        let mut table = vec![0u64; 8];
        let table_bytes = unsafe {
            std::slice::from_raw_parts_mut(table.as_mut_ptr().cast::<u8>(), table.len() * 8)
        };
        write_u32(table_bytes, 0x14, hashes.len() as u32);
        write_u64(table_bytes, 0x18, hashes.as_ptr() as u64);

        let mut mgr = vec![0u64; 10];
        let mgr_bytes = unsafe {
            std::slice::from_raw_parts_mut(mgr.as_mut_ptr().cast::<u8>(), mgr.len() * 8)
        };
        write_u64(mgr_bytes, 0x10, table.as_ptr() as u64);
        write_u32(mgr_bytes, 0x3c, 64);

        write_u32(&mut arena, VEH_COMP_STRIDE, stride as u32);
        write_u64(&mut arena, VEH_COMP_MAP, comp_map.as_ptr() as u64);
        write_u64(&mut arena, VEH_COMP_POOLS, pools.as_ptr() as u64);
        write_u64(&mut arena, VEH_TAG_MGR, mgr.as_ptr() as u64);

        let veh_handle = 0x0004_0000u32 | ent_idx as u32;
        let ped_handle = 0x0006_0000u32 | ent_idx as u32;
        let comp_off = (slot as usize) * (elem_size as usize);
        let word_off = comp_off + VEH_TAGS_BITSET_OFF as usize + (37 >> 5) * 4;

        unsafe {
            // Bit clear -> not a wheelchair.
            assert!(!veh_has_tag(base, veh_handle, VEH_TAG_WHEELCHAIR));
            assert!(!veh_has_tag(base, ped_handle, VEH_TAG_WHEELCHAIR));

            // Set bit 37 (word 1, bit 5) -> detected as wheelchair.
            let pool_bytes = std::slice::from_raw_parts_mut(
                pool_buf.as_mut_ptr().cast::<u8>(),
                pool_buf.len() * 8,
            );
            write_u32(pool_bytes, word_off, 1u32 << (37 & 31));
            assert!(veh_has_tag(base, veh_handle, VEH_TAG_WHEELCHAIR));
            let helicopter_seat = || classify_driver_seat(Some(5), || veh_has_tag(base, veh_handle, VEH_TAG_DRONE));
            assert_eq!(helicopter_seat(), Seat::AircraftPilot);
            write_u32(pool_bytes, word_off, 1u32 << (47 & 31));
            assert_eq!(helicopter_seat(), Seat::DronePilot);
            assert!(!veh_has_tag(base, veh_handle, VEH_TAG_WHEELCHAIR));
            write_u32(pool_bytes, word_off, 1u32 << (37 & 31));

            // Bit index past manager limit -> rejected.
            write_u32(mgr_bytes, 0x3c, 37);
            assert!(!veh_has_tag(base, veh_handle, VEH_TAG_WHEELCHAIR));
            write_u32(mgr_bytes, 0x3c, 64);
            assert!(veh_has_tag(base, veh_handle, VEH_TAG_WHEELCHAIR));

            // Bitset word past component elem_size -> safely rejected without OOB read.
            pools[VEH_COMP_TAGS * 2 + 1] = VEH_TAGS_BITSET_OFF + 4;
            assert!(!veh_has_tag(base, veh_handle, VEH_TAG_WHEELCHAIR));
        }
    }
}
