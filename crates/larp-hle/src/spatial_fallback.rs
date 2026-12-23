//! Diagnostic and fallback detour for the title's spatial audio endpoint
//! initializer (`larp_game::hooks::SpatialAudioInit`, `0x1E7_F580` on 1.0.2.1).
//!
//! On setups where the default playback device is a virtual audio router (such
//! as SteelSeries GG Sonar, #2451) or rejects `ISpatialAudioClient` (#3044),
//! the title's initializer returns 0, leaving `manager+0x52C == 0` and running
//! completely silent.
//!
//! Try the original initializer first. On failure, check which endpoints can
//! enumerate spatial formats and let the title select the actual format.
//! Retry the selected endpoint in stereo, then try other active outputs in
//! form-factor order. A failed stereo retry restores the original flag.
//!
//! A controller's output is the last choice and only ever opened in stereo
//! ([`open`]), whoever asks for it: its other two channels are its vibration
//! motors.
//!
//! The title calls the initializer again every 100 ms for as long as no
//! output starts (a playback device being removed, such as a controller's
//! headset jack). A pass that recovers nothing is not repeated for
//! [`RECOVERY_BACKOFF`], and the initializer is called again only on a
//! manager its cleanup left empty (see [`may_reenter`]).
//!
//! Adapted from larpcity/larp v1.3.0 (#3179 and #3794).

use std::cmp::Reverse;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Signature of the title's spatial audio initializer (`0x1E7_F580` on 1.0.2.1).
///
/// Register layout verified from disassembly:
/// - `rcx`: `this`
/// - `rdx`: `IMMDevice*`
/// - `r8d`: `headphones` flag (`0` or `1`)
/// - `r9d`: `device_changed` flag (`0` or `1`)
/// - `[rsp+0x28]`: `config` pointer
/// - `eax`: `1` on success, `0` on failure
type SpatialInitFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, *const c_void) -> u32;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FORCE_STEREO_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Installs the detour for [`larp_game::hooks::SpatialAudioInit`] before any
/// title thread runs.
///
/// # Safety
/// `base` is the mapped title image matching `spec`, and no title thread is
/// running yet.
pub unsafe fn install(
    base: usize,
    spec: &larp_game::hooks::SpatialAudioInit,
) -> Result<(), larp_loader::DetourError> {
    FORCE_STEREO_ADDR.store(base + spec.force_stereo_rva, Ordering::Release);
    // SAFETY: caller guarantees `base` matches `spec` and no title code runs yet.
    unsafe {
        larp_loader::detour(
            base + spec.init.rva,
            spec.init.entry,
            spec.init.rip_relative,
            hook_spatial_init as *const () as usize,
            &ORIGINAL,
        )
    }
}

/// Summary of an active render endpoint used by the pure candidate selector.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CandidateInfo {
    /// Index in the list of successfully retrieved devices.
    index: usize,
    /// Endpoint ID (`IMMDevice::GetId`), if readable.
    id: Option<String>,
    /// Friendly name (`PKEY_Device_FriendlyName`), if readable.
    friendly_name: Option<String>,
    /// `EndpointFormFactor` (`PKEY_AudioEndpoint_FormFactor`), if readable.
    form_factor: Option<u32>,
    /// Whether `Activate(ISpatialAudioClient)` and format enumeration succeeded.
    spatial_ok: bool,
    /// Number of formats returned by `IAudioFormatEnumerator::GetCount`.
    format_count: u32,
    /// Whether it is a PlayStation controller's.
    controller: bool,
}

/// Priority tier for Windows `EndpointFormFactor` values.
///
/// Lower values are preferred:
/// - `0`: `Headphones` (3), `Headset` (5)
/// - `1`: `Speakers` (1)
/// - `2`: Other known physical outputs (`LineLevel` 2, `Handset` 6,
///   `UnknownDigitalPassthrough` 7, `SPDIF` 8, `DigitalAudioDisplayDevice` 9)
/// - `3`: `RemoteNetworkDevice` (0), `UnknownFormFactor` (10), unreadable, or
///   virtual endpoints
fn form_factor_rank(form_factor: Option<u32>) -> u8 {
    match form_factor {
        Some(3 | 5) => 0,
        Some(1) => 1,
        Some(2 | 6 | 7 | 8 | 9) => 2,
        _ => 3,
    }
}

/// Maps `EndpointFormFactor` to the title's `headphones` argument (`r8d`),
/// preserving `original_headphones` when the form factor is unknown/unreadable.
fn headphones_flag_for_form_factor(form_factor: Option<u32>, original_headphones: u32) -> u32 {
    match form_factor {
        Some(3 | 5) => 1,
        Some(1 | 2 | 7 | 8 | 9) => 0,
        _ => original_headphones,
    }
}

/// Filters and orders active render endpoint candidates for spatial fallback.
///
/// Skips:
/// - the already-failed selected endpoint ID (if known)
/// - any endpoint that failed `ISpatialAudioClient` activation or reported 0
///   supported audio object formats
///
/// Orders viable endpoints by, controllers after all others:
/// 1. Physical form factor tier (`Headphones`/`Headset` -> `Speakers` ->
///    other physical outputs -> `UnknownFormFactor`/virtual)
/// 2. Higher supported spatial format count first
/// 3. Original enumeration index as a deterministic tie-breaker
fn rank_fallback_candidates(candidates: &[CandidateInfo], failed_id: Option<&str>) -> Vec<usize> {
    let mut viable: Vec<&CandidateInfo> = candidates
        .iter()
        .filter(|c| c.spatial_ok && c.format_count > 0)
        .filter(|c| match (failed_id, c.id.as_deref()) {
            (Some(bad), Some(id)) => !id.eq_ignore_ascii_case(bad),
            _ => true,
        })
        .collect();
    viable.sort_by_key(|c| {
        (
            c.controller,
            form_factor_rank(c.form_factor),
            Reverse(c.format_count),
            c.index,
        )
    });
    viable.into_iter().map(|c| c.index).collect()
}

/// Temporarily sets `*force_stereo_ptr = 1` when it is currently `0`, runs
/// `call`, and restores the previous byte if `call` fails (`ret & 0xFF == 0`).
///
/// Returns `0` without calling `call` if `force_stereo_ptr` is null or already
/// non-zero.
///
/// # Safety
/// If non-null, `force_stereo_ptr` must point to a valid, writable `u8`.
unsafe fn retry_with_force_stereo<F>(force_stereo_ptr: *mut u8, call: F) -> u32
where
    F: FnOnce() -> u32,
{
    if force_stereo_ptr.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `force_stereo_ptr` is valid and writable.
    let prev = unsafe { force_stereo_ptr.read_volatile() };
    if prev != 0 {
        return 0;
    }
    // SAFETY: as above.
    unsafe { force_stereo_ptr.write_volatile(1) };
    let ret = call();
    if ret & 0xFF == 0 {
        // SAFETY: as above.
        unsafe { force_stereo_ptr.write_volatile(prev) };
    }
    ret
}

/// Whether stereo was forced because the title plays on a controller.
static CONTROLLER_STEREO: AtomicBool = AtomicBool::new(false);

/// The next output is chosen anew: a controller's stereo does not stay on it.
///
/// # Safety
/// As [`retry_with_force_stereo`].
unsafe fn end_controller_stereo(force_stereo_ptr: *mut u8) {
    if CONTROLLER_STEREO.swap(false, Ordering::AcqRel) && !force_stereo_ptr.is_null() {
        // SAFETY: the caller's.
        unsafe { force_stereo_ptr.write_volatile(0) };
    }
}

/// Sets the title up on a controller's output with `call`, in stereo or not at
/// all: 0 without calling it when stereo cannot be asked for. Stereo that is
/// on already is left as it is, and stays when another output is chosen.
///
/// # Safety
/// As [`retry_with_force_stereo`].
unsafe fn open_controller(force_stereo_ptr: *mut u8, call: impl FnOnce() -> u32) -> u32 {
    // SAFETY: the caller's.
    if !force_stereo_ptr.is_null() && unsafe { force_stereo_ptr.read_volatile() } != 0 {
        return call();
    }
    // SAFETY: as above.
    let ret = unsafe { retry_with_force_stereo(force_stereo_ptr, call) };
    if ret & 0xFF != 0 {
        CONTROLLER_STEREO.store(true, Ordering::Release);
    }
    ret
}

/// What became of the outputs tried.
#[derive(Debug, PartialEq, Eq)]
enum Opened<T> {
    /// The title plays on this one; the initializer's result.
    On(T, u32),
    /// On none.
    No,
    /// A failed call left audio state behind ([`may_reenter`]): the title is
    /// not to be called again.
    LeftBehind,
}

/// The one way the title is set up on an output that it did not choose, or
/// that is a controller's: tries `outputs` in turn, each with whether it is a
/// controller's, by calling the title's initializer with `init`. Any other
/// output is tried as it is and then in stereo, a controller's only in stereo
/// ([`open_controller`]). The first call is made on the manager as it is.
///
/// # Safety
/// As [`retry_with_force_stereo`] and [`manager_counts`].
unsafe fn open<T>(
    this: *const c_void,
    force_stereo_ptr: *mut u8,
    outputs: impl IntoIterator<Item = (T, bool)>,
    mut init: impl FnMut(&T) -> u32,
) -> Opened<T> {
    for (output, controller) in outputs {
        // SAFETY: the caller's.
        unsafe {
            let ret = if controller {
                open_controller(force_stereo_ptr, || init(&output))
            } else {
                match init(&output) {
                    ret if ret & 0xFF != 0 => ret,
                    _ if !may_reenter(this) => return Opened::LeftBehind,
                    _ => retry_with_force_stereo(force_stereo_ptr, || init(&output)),
                }
            };
            if ret & 0xFF != 0 {
                return Opened::On(output, ret);
            }
            if !may_reenter(this) {
                return Opened::LeftBehind;
            }
        }
    }
    Opened::No
}

// Only the low byte of each flag is meaningful to diagnostics. Leave the
// full register values untouched when forwarding calls to the title.
fn logged_flag(raw: u32) -> u8 {
    raw as u8
}

/// The manager's count of spatial streams, and of audio rings.
const STREAM_COUNT: usize = 0x4FC;
const RING_COUNT: usize = 0x52C;

/// The manager's stream and ring counts, or `None` for a null manager.
///
/// # Safety
/// A non-null `this` is the title's audio manager (readable through
/// `RING_COUNT + 4`), as the initializer is given it.
unsafe fn manager_counts(this: *const c_void) -> Option<(u32, u32)> {
    if this.is_null() {
        return None;
    }
    let at = |offset: usize| {
        // SAFETY: inside the manager, per the caller; the counts are 4-byte
        // fields, read unaligned so no alignment is assumed of `this`.
        unsafe { this.cast::<u8>().add(offset).cast::<u32>().read_unaligned() }
    };
    Some((at(STREAM_COUNT), at(RING_COUNT)))
}

/// Whether the initializer may be called again on `this`. Every failure exit
/// of the title's initializer runs its cleanup, which zeroes both counts. A
/// manager entered with rings left over runs into the title's ring teardown,
/// which frees the same buffer again and again: so the fallback calls it only
/// on a manager its cleanup left empty, and says why when it does not.
///
/// # Safety
/// As [`manager_counts`].
unsafe fn may_reenter(this: *const c_void) -> bool {
    // SAFETY: forwarded from the caller.
    match unsafe { manager_counts(this) } {
        Some((0, 0)) => true,
        Some((streams, rings)) => {
            tracing::warn!(
                streams,
                rings,
                "audio: spatial fallback stopped: the failed init left audio state behind, so the title is not called again"
            );
            false
        }
        None => {
            tracing::warn!("audio: spatial fallback stopped: no audio manager");
            false
        }
    }
}

/// How long the fallback leaves a failing initializer to the title alone
/// after a pass that recovered nothing.
const RECOVERY_BACKOFF: Duration = Duration::from_secs(2);

/// When the last recovery pass that recovered nothing ended, and whether a
/// pass is running now.
#[derive(Default)]
struct Backoff {
    failed_at: Option<Instant>,
    /// Set while a pass runs, so a second caller (another thread, or the
    /// title re-entering) neither enumerates endpoints nor calls the title's
    /// initializer alongside it.
    in_progress: bool,
}

impl Backoff {
    fn waiting(&self, now: Instant) -> bool {
        self.failed_at
            .is_some_and(|at| now.saturating_duration_since(at) < RECOVERY_BACKOFF)
    }
}

static BACKOFF: Mutex<Backoff> = Mutex::new(Backoff { failed_at: None, in_progress: false });
/// The same for a controller's output, so that Windows moving the sound to one
/// is not held up by the failures of the output before it.
#[cfg(windows)]
static CONTROLLER_BACKOFF: Mutex<Backoff> = Mutex::new(Backoff { failed_at: None, in_progress: false });

/// Clears [`Backoff::in_progress`] when the pass that set it ends, by return
/// or by panic.
struct PassRunning<'a>(&'a Mutex<Backoff>);

impl Drop for PassRunning<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).in_progress = false;
    }
}

/// Runs a recovery `pass`, unless one is already running or one that
/// recovered nothing ended less than [`RECOVERY_BACKOFF`] before; then
/// returns `failure`, the title's own result. `clock` is read before and
/// after the pass.
fn with_backoff(
    backoff: &Mutex<Backoff>,
    clock: impl Fn() -> Instant,
    failure: u32,
    pass: impl FnOnce() -> u32,
) -> u32 {
    let state = || backoff.lock().unwrap_or_else(PoisonError::into_inner);
    let running = {
        let mut state = state();
        if state.in_progress || state.waiting(clock()) {
            return failure;
        }
        state.in_progress = true;
        PassRunning(backoff)
    };
    let ret = pass();
    let recovered = ret & 0xFF != 0;
    state().failed_at = (!recovered).then(&clock);
    drop(running);
    if !recovered {
        tracing::info!(
            "audio: spatial fallback found no working output; the next attempt is in {} s",
            RECOVERY_BACKOFF.as_secs()
        );
    }
    ret
}

#[cfg(not(windows))]
unsafe fn endpoint_id(_device: *mut c_void) -> Option<String> {
    None
}

unsafe extern "system" fn hook_spatial_init(
    this: *mut c_void,
    device: *mut c_void,
    headphones: u32,
    device_changed: u32,
    config: *const c_void,
) -> u32 {
    let orig_addr = ORIGINAL.load(Ordering::Acquire);
    if orig_addr == 0 {
        return 0;
    }
    // SAFETY: `ORIGINAL` holds the trampoline created by `larp_loader::detour`
    // for `SpatialInitFn`.
    let orig: SpatialInitFn = unsafe { std::mem::transmute(orig_addr) };

    if logged_flag(device_changed) != 0 {
        // Said before the title opens the new endpoint, so a fault inside
        // that call still names the device it was given.
        // SAFETY: the title's `IMMDevice*` (or null), live for this call.
        let id = unsafe { endpoint_id(device) };
        tracing::info!(
            endpoint_id = id.as_deref().unwrap_or("<unknown>"),
            headphones = logged_flag(headphones),
            "audio: the title is moving its spatial output to a changed playback device"
        );
    }
    let started = Instant::now();
    // SAFETY: the title's flag, set when the detour was made, or null.
    unsafe { end_controller_stereo(FORCE_STEREO_ADDR.load(Ordering::Acquire) as *mut u8) };
    // A controller plugged in is a new playback device, which Windows may make
    // the default one: the game's sound stays off it, unless the player listens
    // there. Nothing of this falls through to the title's own call below,
    // which would open the controller with all its channels.
    #[cfg(windows)]
    {
        let selected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: the title's device, for the length of its call.
            unsafe { win_probe::controller(device) }
        }));
        if let Ok(Some(controller)) = selected {
            let ret = with_backoff(&CONTROLLER_BACKOFF, Instant::now, 0, || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // SAFETY: inside the title's audio init call with valid arguments.
                    unsafe { win_probe::keep_off_controller(controller, orig, this, headphones, device_changed, config) }
                }))
                .unwrap_or_else(|_| {
                    tracing::warn!("audio: panic while keeping the game's sound off the controller");
                    0
                })
            });
            if ret & 0xFF != 0 {
                BACKOFF.lock().unwrap_or_else(PoisonError::into_inner).failed_at = None;
            }
            return ret;
        }
    }

    // SAFETY: forwarding the title's exact arguments to the original function.
    let ret = unsafe { orig(this, device, headphones, device_changed, config) };
    if ret & 0xFF != 0 {
        BACKOFF.lock().unwrap_or_else(PoisonError::into_inner).failed_at = None;
        let init_us = started.elapsed().as_micros() as u64;
        #[cfg(windows)]
        let (endpoint, spatial_formats, mix_format) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: the title's endpoint is borrowed for this call.
                unsafe { win_probe::describe_selected_endpoint(device) }
            }))
            .unwrap_or_default();
        #[cfg(not(windows))]
        let (endpoint, spatial_formats, mix_format) = (None::<String>, None::<u32>, None::<String>);
        #[cfg(windows)]
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: the title's device, for the length of its call.
            unsafe { win_probe::remember(device, headphones) }
        }));
        // Said each time (the start, and each change of playback device): a
        // report of missing sounds otherwise cannot tell this path from the
        // fallback below (#3794).
        tracing::info!(
            headphones = logged_flag(headphones),
            device_changed = logged_flag(device_changed),
            init_us,
            endpoint = endpoint.as_deref().unwrap_or("<unknown>"),
            spatial_formats = ?spatial_formats,
            mix_format = mix_format.as_deref().unwrap_or("<unknown>"),
            "audio: the title set up its spatial output on the selected endpoint (no fallback)"
        );
        return ret;
    }

    // Failure path: guard against any panic unwinding across the FFI boundary.
    #[cfg(windows)]
    {
        with_backoff(&BACKOFF, Instant::now, ret, || {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: inside the title's audio init call with valid arguments.
                unsafe {
                    recover_spatial_init(orig, this, device, headphones, device_changed, config, started)
                }
            })) {
                Ok(recovered) => recovered,
                Err(_) => {
                    tracing::warn!("audio: panic during spatial audio fallback recovery");
                    0
                }
            }
        })
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Outcome of the read-only `ISpatialAudioClient` diagnostic probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpatialStep {
    ActivateFailed(u32),
    EnumeratorFailed(u32),
    GetCountFailed(u32),
    EmptyFormats,
    FormatsAvailable { format_count: u32 },
}

impl SpatialStep {
    /// Returns `(failing_step, optional_hresult, spatial_format_count)`.
    /// A successful probe cannot identify which later step failed in the title.
    fn summary(&self) -> (&'static str, Option<u32>, u32) {
        match *self {
            Self::ActivateFailed(hr) => ("Activate(ISpatialAudioClient)", Some(hr), 0),
            Self::EnumeratorFailed(hr) => ("GetSupportedAudioObjectFormatEnumerator", Some(hr), 0),
            Self::GetCountFailed(hr) => ("IAudioFormatEnumerator::GetCount", Some(hr), 0),
            Self::EmptyFormats => ("IAudioFormatEnumerator::GetCount(0)", None, 0),
            Self::FormatsAvailable { format_count } => (
                "spatial formats available (exact initialization failure unavailable)",
                None,
                format_count,
            ),
        }
    }

    fn ready(&self) -> bool {
        matches!(self, Self::FormatsAvailable { format_count } if *format_count > 0)
    }

    fn format_count(&self) -> u32 {
        match *self {
            Self::FormatsAvailable { format_count } => format_count,
            _ => 0,
        }
    }
}

#[cfg(windows)]
mod win_probe {
    use std::ffi::c_void;
    use std::sync::atomic::Ordering;

    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        DEVICE_STATE_ACTIVE, IMMDevice, IMMDeviceEnumerator, ISpatialAudioClient,
        MMDeviceEnumerator, eCommunications, eConsole, eMultimedia, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
    use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
    use windows::core::{GUID, Interface};

    use super::{
        CandidateInfo, FORCE_STEREO_ADDR, Opened, SpatialInitFn, SpatialStep,
        headphones_flag_for_form_factor, may_reenter, open, rank_fallback_candidates,
        retry_with_force_stereo,
    };
    use crate::modules::gameinput::endpoint::{container, dualsense, is_controller};

    /// `PKEY_Device_FriendlyName`.
    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    /// `PKEY_AudioEndpoint_FormFactor`.
    const PKEY_AUDIO_ENDPOINT_FORM_FACTOR: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
        pid: 0,
    };

    /// # Safety
    /// The caller supplies a live IMMDevice or null. The shared-mode mix
    /// format describes Windows output, not the title's spatial stream.
    pub(super) unsafe fn describe_selected_endpoint(
        device: *mut c_void,
    ) -> (Option<String>, Option<u32>, Option<String>) {
        use windows::Win32::Media::Audio::IAudioClient;

        // SAFETY: borrowed for this call only. GetMixFormat allocates one
        // WAVEFORMATEX that we copy before releasing the COM allocation.
        unsafe {
            let Some(device) = IMMDevice::from_raw_borrowed(&device) else {
                return Default::default();
            };
            let probe = probe_device(device);
            let count = match probe.spatial {
                SpatialStep::FormatsAvailable { format_count } => Some(format_count),
                SpatialStep::EmptyFormats => Some(0),
                _ => None,
            };
            let format = device
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .and_then(|client| client.GetMixFormat())
                .ok()
                .filter(|p| !p.is_null())
                .map(|p| {
                    let f = *p;
                    CoTaskMemFree(Some(p.cast()));
                    mix_description(f.nChannels, f.nSamplesPerSec, f.wBitsPerSample)
                });
            (probe.friendly_name, count, format)
        }
    }

    fn mix_description(channels: u16, rate: u32, bits: u16) -> String {
        format!("{channels} ch, {rate} Hz, {bits} bit")
    }

    #[test]
    fn selected_endpoint_diagnostics() {
        // SAFETY: no live device is required for a null endpoint.
        assert_eq!(unsafe { describe_selected_endpoint(std::ptr::null_mut()) }, (None, None, None));
        assert_eq!(mix_description(8, 96_000, 32), "8 ch, 96000 Hz, 32 bit");
    }

    struct DeviceProbe {
        id: Option<String>,
        friendly_name: Option<String>,
        form_factor: Option<u32>,
        spatial: SpatialStep,
    }

    /// The endpoint id (`IMMDevice::GetId`), if readable.
    ///
    /// # Safety
    /// `device` must be a valid COM `IMMDevice` interface pointer.
    unsafe fn device_id(device: &IMMDevice) -> Option<String> {
        // SAFETY: valid COM interface; `GetId` allocates with CoTaskMemAlloc.
        unsafe {
            device.GetId().ok().and_then(|pwstr| {
                if pwstr.is_null() {
                    return None;
                }
                let s = pwstr.to_string().ok();
                CoTaskMemFree(Some(pwstr.0 as *const c_void));
                s
            })
        }
    }

    /// The endpoint id of the title's `IMMDevice*`, if it is not null and
    /// says one.
    ///
    /// # Safety
    /// `device` is null or a valid `IMMDevice` for the duration of the call.
    pub(super) unsafe fn endpoint_id(device: *mut c_void) -> Option<String> {
        // SAFETY: per the caller; borrowed, so no reference is released.
        let borrowed = unsafe { IMMDevice::from_raw_borrowed(&device) }?;
        // SAFETY: as above.
        unsafe { device_id(borrowed) }
    }

    /// Probes an `IMMDevice` for diagnostics and spatial capability.
    ///
    /// # Safety
    /// `device` must be a valid COM `IMMDevice` interface pointer.
    unsafe fn probe_device(device: &IMMDevice) -> DeviceProbe {
        // SAFETY: as above.
        let id = unsafe { device_id(device) };

        let mut friendly_name = None;
        let mut form_factor = None;
        // SAFETY: read-only property store; PROPVARIANTs cleared after reading.
        if let Ok(store) = unsafe { device.OpenPropertyStore(STGM_READ) } {
            if let Ok(mut val) = unsafe { store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) } {
                // SAFETY: `val` is an initialized PROPVARIANT returned by `GetValue`.
                unsafe {
                    let inner = &val.Anonymous.Anonymous;
                    if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                        friendly_name = inner.Anonymous.pwszVal.to_string().ok();
                    }
                    let _ = PropVariantClear(&mut val);
                }
            }
            if let Ok(mut val) = unsafe { store.GetValue(&PKEY_AUDIO_ENDPOINT_FORM_FACTOR) } {
                // SAFETY: `val` is an initialized PROPVARIANT returned by `GetValue`.
                unsafe {
                    let inner = &val.Anonymous.Anonymous;
                    if inner.vt == VT_UI4 {
                        form_factor = Some(inner.Anonymous.ulVal);
                    }
                    let _ = PropVariantClear(&mut val);
                }
            }
        }

        // Only check that at least one format exists. The first format need
        // not be the one the title selects, especially on a stereo retry.
        // SAFETY: probing ISpatialAudioClient on the endpoint.
        let spatial = unsafe {
            match device.Activate::<ISpatialAudioClient>(CLSCTX_ALL, None) {
                Err(e) => SpatialStep::ActivateFailed(e.code().0 as u32),
                Ok(client) => match client.GetSupportedAudioObjectFormatEnumerator() {
                    Err(e) => SpatialStep::EnumeratorFailed(e.code().0 as u32),
                    Ok(enumerator) => match enumerator.GetCount() {
                        Err(e) => SpatialStep::GetCountFailed(e.code().0 as u32),
                        Ok(0) => SpatialStep::EmptyFormats,
                        Ok(format_count) => SpatialStep::FormatsAvailable { format_count },
                    },
                },
            }
        };

        DeviceProbe {
            id,
            friendly_name,
            form_factor,
            spatial,
        }
    }

    /// The endpoint (its id) and `headphones` of the title's last output that
    /// was not a controller.
    static LAST: std::sync::Mutex<Option<(String, u32)>> = std::sync::Mutex::new(None);

    /// Notes the endpoint the title's output was set up on.
    ///
    /// # Safety
    /// `device` is the title's `IMMDevice`, or null.
    pub(super) unsafe fn remember(device: *mut c_void, headphones: u32) {
        // SAFETY: the caller's.
        let Some(device) = (unsafe { IMMDevice::from_raw_borrowed(&device) }) else {
            return;
        };
        // SAFETY: a valid endpoint.
        let probe = unsafe { probe_device(device) };
        let name = probe.friendly_name.unwrap_or_default();
        // SAFETY: as above.
        if let Some(id) = probe.id.filter(|_| unsafe { !is_controller(device, &name) }) {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, headphones));
        }
    }

    /// The player listens on the controller `device`, called `name`:
    /// `LARP_DS_GAME_AUDIO=1`, or headphones in that very one, which is not
    /// known where Windows does not say what device the output is of. Asked only while
    /// the chosen output is a controller.
    fn game_audio_allowed(device: &IMMDevice, name: &str) -> bool {
        std::env::var("LARP_DS_GAME_AUDIO").is_ok_and(|v| v.trim() == "1")
            // SAFETY: a valid endpoint.
            || unsafe { dualsense(device, name).then(|| container(device)) }.flatten().is_some_and(|container| {
                crate::modules::gameinput::headphones_within(container, std::time::Duration::from_millis(300)) == Some(true)
            })
    }

    /// An output to try.
    struct Output {
        device: IMMDevice,
        id: Option<String>,
        name: String,
        /// The title's flag for it, where it is known.
        flag: Option<u32>,
        form_factor: Option<u32>,
        controller: bool,
    }

    /// The controller's output that the title's `device` is, if it is one.
    pub(super) struct Controller(Output);

    /// # Safety
    /// `device` is the title's `IMMDevice`, or null.
    pub(super) unsafe fn controller(device: *mut c_void) -> Option<Controller> {
        // SAFETY: the caller's; the clone holds a reference of its own.
        let device = unsafe { IMMDevice::from_raw_borrowed(&device) }?.clone();
        // SAFETY: a valid endpoint.
        let output = unsafe { Output::of(device, None) };
        output.controller.then_some(Controller(output))
    }

    impl Output {
        /// # Safety
        /// `device` is a valid endpoint.
        unsafe fn of(device: IMMDevice, flag: Option<u32>) -> Output {
            // SAFETY: the caller's.
            let probe = unsafe { probe_device(&device) };
            let name = probe.friendly_name.unwrap_or_default();
            // SAFETY: as above.
            let controller = unsafe { is_controller(&device, &name) };
            Output { device, id: probe.id, name, flag, form_factor: probe.form_factor, controller }
        }
    }

    /// The outputs for the game's sound that are no controller's, best first:
    /// where it last played, then Windows' default devices, then the others.
    /// None when Windows does not list any.
    ///
    /// # Safety
    /// COM is up on this thread.
    unsafe fn others(controller: Option<&str>) -> Vec<(IMMDevice, Option<u32>)> {
        let mut tries: Vec<(IMMDevice, Option<u32>)> = Vec::new();
        // SAFETY: COM calls with parameters built here.
        unsafe {
            let Ok(devices) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
                tracing::warn!("audio: no list of the other outputs");
                return tries;
            };
            let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some((id, flag)) = last {
                let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
                if let Ok(device) = devices.GetDevice(windows::core::PCWSTR(wide.as_ptr())) {
                    tries.push((device, Some(flag)));
                }
            }
            for role in [eConsole, eMultimedia, eCommunications] {
                if let Ok(device) = devices.GetDefaultAudioEndpoint(eRender, role) {
                    tries.push((device, None));
                }
            }
            if let Ok(all) = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
                let all: Vec<IMMDevice> = (0..all.GetCount().unwrap_or(0)).filter_map(|i| all.Item(i).ok()).collect();
                let infos: Vec<CandidateInfo> = all.iter().enumerate().map(|(index, device)| candidate(index, device)).collect();
                tries.extend(rank_fallback_candidates(&infos, controller).into_iter().map(|i| (all[i].clone(), None)));
            }
        }
        tries
    }

    /// # Safety
    /// `device` is a valid endpoint.
    unsafe fn candidate(index: usize, device: &IMMDevice) -> CandidateInfo {
        // SAFETY: the caller's.
        let probe = unsafe { probe_device(device) };
        CandidateInfo {
            index,
            // SAFETY: as above.
            controller: unsafe { is_controller(device, probe.friendly_name.as_deref().unwrap_or_default()) },
            id: probe.id,
            friendly_name: probe.friendly_name,
            form_factor: probe.form_factor,
            spatial_ok: probe.spatial.ready(),
            format_count: probe.spatial.format_count(),
        }
    }

    /// When the title is about to play on a controller's sound card, sets it
    /// up elsewhere: where it last played, else on another of Windows' default
    /// devices, else on the best other output. With headphones in the
    /// controller, or nothing else that works, it stays there, in stereo or
    /// not at all ([`open`]).
    ///
    /// # Safety
    /// Called from `hook_spatial_init` with the title's live arguments.
    pub(super) unsafe fn keep_off_controller(
        controller: Controller,
        orig: SpatialInitFn,
        this: *mut c_void,
        headphones: u32,
        device_changed: u32,
        config: *const c_void,
    ) -> u32 {
        let Controller(mut controller) = controller;
        controller.flag = Some(headphones);
        let from = controller.name.clone();
        let allowed = game_audio_allowed(&controller.device, &from);
        // SAFETY: the caller's.
        let others = if allowed { Vec::new() } else { unsafe { others(controller.id.as_deref()) } };
        // Each looked at only once the one before did not work, and once.
        let mut seen: Vec<String> = Vec::new();
        let others = others.into_iter().filter_map(|(device, flag)| {
            // SAFETY: a valid endpoint.
            let output = unsafe {
                if !device.GetState().is_ok_and(|state| state == DEVICE_STATE_ACTIVE) {
                    return None;
                }
                Output::of(device, flag)
            };
            if output.controller || output.id.as_ref().is_some_and(|id| seen.contains(id)) {
                return None;
            }
            seen.extend(output.id.clone());
            Some((output, false))
        });
        let itself = std::iter::once_with(|| {
            if !allowed {
                tracing::warn!(endpoint = from, "audio: the game's sound goes to the controller: no other output works");
            }
            (controller, true)
        });
        let flag = |output: &Output| output.flag.unwrap_or_else(|| headphones_flag_for_form_factor(output.form_factor, headphones));
        // SAFETY: the caller's; each device lives while it is tried, and the
        // title adds its own reference to the one it keeps.
        let opened = unsafe {
            open(this, FORCE_STEREO_ADDR.load(Ordering::Acquire) as *mut u8, others.chain(itself), |output| {
                orig(this, output.device.as_raw(), flag(output), device_changed, config)
            })
        };
        let Opened::On(output, ret) = opened else {
            tracing::warn!(endpoint = from, "audio: the game's sound could not be set up on the controller in stereo, nor elsewhere");
            return 0;
        };
        if output.controller {
            tracing::info!(endpoint = from, "audio: the game's sound plays on the controller, in stereo");
            return ret;
        }
        let flag = flag(&output);
        tracing::info!(
            controller = from, endpoint = output.name, headphones = flag as u8,
            "audio: Windows put the game's sound on the controller; the title set up its output on another endpoint (LARP_DS_GAME_AUDIO=1 allows the controller)"
        );
        if let Some(id) = output.id {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, flag));
        }
        ret
    }

    /// Diagnoses the failed selected endpoint and attempts recovery via
    /// force-stereo retry and active physical endpoint fallback.
    ///
    /// # Safety
    /// Called from `hook_spatial_init` with the title's live arguments.
    pub(super) unsafe fn recover_spatial_init(
        orig: SpatialInitFn,
        this: *mut c_void,
        device: *mut c_void,
        headphones: u32,
        device_changed: u32,
        config: *const c_void,
        started: std::time::Instant,
    ) -> u32 {
        // SAFETY (each `may_reenter`): `this` is the title's manager, as the
        // initializer was given it.
        if !unsafe { may_reenter(this) } {
            return 0;
        }
        let force_stereo_ptr = FORCE_STEREO_ADDR.load(Ordering::Acquire) as *mut u8;
        let mut failed_id: Option<String> = None;

        // SAFETY: the caller owns this IMMDevice for the duration of the call.
        if let Some(borrowed) = unsafe { IMMDevice::from_raw_borrowed(&device) } {
            let probe = unsafe { probe_device(borrowed) };
            let (failing_step, hr, fmt_count) = probe.spatial.summary();
            let hr_desc = match hr {
                Some(code) => format!("0x{code:08x}"),
                None => "unavailable".to_string(),
            };
            tracing::warn!(
                endpoint = probe.friendly_name.as_deref().unwrap_or("<unknown>"),
                endpoint_id = probe.id.as_deref().unwrap_or("<unknown>"),
                form_factor = ?probe.form_factor,
                failing_step,
                hresult = %hr_desc,
                spatial_formats = fmt_count,
                "audio: spatial init failed on selected endpoint"
            );

            // Same-device stereo retry if ISpatialAudioClient itself works.
            if probe.spatial.ready() {
                if !unsafe { may_reenter(this) } {
                    return 0;
                }
                let ret = unsafe {
                    retry_with_force_stereo(force_stereo_ptr, || {
                        orig(this, device, headphones, device_changed, config)
                    })
                };
                if ret & 0xFF != 0 {
                    tracing::info!(
                        endpoint = probe.friendly_name.as_deref().unwrap_or("<unknown>"),
                        headphones = super::logged_flag(headphones),
                        device_changed = super::logged_flag(device_changed),
                        init_us = started.elapsed().as_micros() as u64,
                        "audio: recovered spatial audio on selected endpoint with force_stereo=1"
                    );
                    return ret;
                }
            }

            failed_id = probe.id;
        } else {
            tracing::warn!("audio: spatial init failed with null IMMDevice");
        }

        // Enumerate active render endpoints and try viable spatial fallbacks.
        let Ok(enumerator) = (unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        }) else {
            tracing::warn!("audio: spatial fallback could not create IMMDeviceEnumerator");
            return 0;
        };
        let Ok(collection) =
            (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) })
        else {
            tracing::warn!("audio: spatial fallback could not enumerate active render endpoints");
            return 0;
        };
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        if count == 0 {
            return 0;
        }

        let mut devices: Vec<IMMDevice> = Vec::with_capacity(count as usize);
        let mut candidates: Vec<CandidateInfo> = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = (unsafe { collection.Item(i) }) else {
                continue;
            };
            if dev.as_raw() == device {
                continue;
            }
            // SAFETY: a valid endpoint.
            candidates.push(unsafe { candidate(devices.len(), &dev) });
            devices.push(dev);
        }

        // SAFETY: as above.
        if !unsafe { may_reenter(this) } {
            return 0;
        }
        let order = rank_fallback_candidates(&candidates, failed_id.as_deref());
        let flag = |i: usize| headphones_flag_for_form_factor(candidates[i].form_factor, headphones);
        // SAFETY: the caller's; `devices` outlives the calls, and if the title
        // retains one, COM AddRef owns its reference.
        let opened = unsafe {
            open(this, force_stereo_ptr, order.into_iter().map(|i| (i, candidates[i].controller)), |&i| {
                orig(this, devices[i].as_raw(), flag(i), device_changed, config)
            })
        };
        let Opened::On(i, ret) = opened else {
            return 0;
        };
        let info = &candidates[i];
        tracing::info!(
            endpoint = info.friendly_name.as_deref().unwrap_or("<unknown>"),
            endpoint_id = info.id.as_deref().unwrap_or("<unknown>"),
            form_factor = ?info.form_factor,
            controller = info.controller,
            // SAFETY: the title's flag, or null.
            force_stereo = !force_stereo_ptr.is_null() && unsafe { force_stereo_ptr.read_volatile() } != 0,
            headphones = super::logged_flag(flag(i)),
            device_changed = super::logged_flag(device_changed),
            init_us = started.elapsed().as_micros() as u64,
            "audio: recovered spatial audio using fallback endpoint"
        );
        ret
    }
}

#[cfg(windows)]
use win_probe::{endpoint_id, recover_spatial_init};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_forced_for_a_controller_ends_with_it() {
        let _hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut flag = 0u8;
        // Another device, with nothing forced: untouched.
        unsafe { end_controller_stereo(&raw mut flag) };
        assert_eq!(flag, 0);
        flag = 1;
        unsafe { end_controller_stereo(&raw mut flag) };
        assert_eq!(flag, 1, "the player's own, or the fallback's");
        CONTROLLER_STEREO.store(true, Ordering::Release);
        unsafe { end_controller_stereo(&raw mut flag) };
        assert_eq!(flag, 0);
        unsafe { end_controller_stereo(std::ptr::null_mut()) };
    }

    #[test]
    fn logs_only_the_flag_bytes_and_forwards_the_original_arguments() {
        const HEADPHONES: u32 = 2622041089;
        const CHANGED: u32 = 905682688;
        assert_eq!(logged_flag(HEADPHONES), 1);
        assert_eq!(logged_flag(CHANGED), 0);
        assert_eq!(logged_flag(CHANGED + 1), 1);

        unsafe extern "system" fn init(
            this: *mut c_void,
            device: *mut c_void,
            headphones: u32,
            changed: u32,
            config: *const c_void,
        ) -> u32 {
            // SAFETY: the test passes its own counter for the duration of the call.
            unsafe { *this.cast::<usize>() += 1 };
            if device.is_null()
                && headphones == HEADPHONES
                && changed == CHANGED
                && config.is_null()
            {
                0x101
            } else {
                1
            }
        }
        let mut calls = 0usize;
        let _hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = ORIGINAL.swap(init as *const () as usize, Ordering::AcqRel);
        // SAFETY: the test initializer accepts a counter and null opaque arguments.
        let result = unsafe {
            hook_spatial_init(
                (&raw mut calls).cast(),
                std::ptr::null_mut(),
                HEADPHONES,
                CHANGED,
                std::ptr::null(),
            )
        };
        ORIGINAL.store(saved, Ordering::Release);
        assert_eq!(result, 0x101);
        assert_eq!(calls, 1);
    }

    /// Tests that put their own initializer behind the hook.
    static HOOK: Mutex<()> = Mutex::new(());

    /// A stand-in for the title's audio manager with the two counts set.
    #[repr(C, align(16))]
    struct Manager([u8; 0x540]);

    fn manager(streams: u32, rings: u32) -> Manager {
        let mut m = Manager([0; 0x540]);
        m.0[STREAM_COUNT..STREAM_COUNT + 4].copy_from_slice(&streams.to_le_bytes());
        m.0[RING_COUNT..RING_COUNT + 4].copy_from_slice(&rings.to_le_bytes());
        m
    }

    #[test]
    fn manager_counts_read_both_fields_and_refuse_a_null_manager() {
        let m = manager(0x0102_0304, 7);
        // SAFETY: a full stand-in manager, or null.
        unsafe {
            assert_eq!(manager_counts(m.0.as_ptr().cast()), Some((0x0102_0304, 7)));
            assert_eq!(manager_counts(std::ptr::null()), None);
            assert!(may_reenter(manager(0, 0).0.as_ptr().cast()));
            assert!(!may_reenter(std::ptr::null()));
            for (streams, rings) in [(1, 0), (0, 1), (2, 3)] {
                assert!(!may_reenter(manager(streams, rings).0.as_ptr().cast()));
            }
        }
    }

    /// A manager the failed init left with streams or rings makes the
    /// fallback stop before it probes, enumerates or calls the title again,
    /// both when entered directly and behind the hook.
    #[cfg(windows)]
    #[test]
    fn leftover_streams_or_rings_mean_no_extra_initializer_call() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn failing(
            _: *mut c_void,
            _: *mut c_void,
            _: u32,
            _: u32,
            _: *const c_void,
        ) -> u32 {
            CALLS.fetch_add(1, Ordering::SeqCst);
            0x100
        }
        for (streams, rings) in [(0, 1), (1, 0), (4, 2)] {
            let mut m = manager(streams, rings);
            // SAFETY: a full stand-in manager; the device is null.
            let ret = unsafe {
                recover_spatial_init(
                    failing,
                    m.0.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                    1,
                    0,
                    std::ptr::null(),
                    Instant::now(),
                )
            };
            assert_eq!(ret, 0);
        }
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);

        let _hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = ORIGINAL.swap(failing as *const () as usize, Ordering::AcqRel);
        BACKOFF.lock().unwrap_or_else(PoisonError::into_inner).failed_at = None;
        let mut m = manager(0, 1);
        for _ in 0..2 {
            // SAFETY: a full stand-in manager, a null device and config; the
            // changed flag's low byte is 0, so no endpoint is queried.
            let ret = unsafe {
                hook_spatial_init(m.0.as_mut_ptr().cast(), std::ptr::null_mut(), 0, 0x100, std::ptr::null())
            };
            assert_eq!(ret & 0xFF, 0);
        }
        BACKOFF.lock().unwrap_or_else(PoisonError::into_inner).failed_at = None;
        ORIGINAL.store(saved, Ordering::Release);
        // Only the title's own two calls.
        assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_pass_that_recovers_nothing_is_not_repeated_for_two_seconds() {
        use std::cell::Cell;

        let backoff = Mutex::new(Backoff::default());
        let t0 = Instant::now();
        let passes = Cell::new(0);
        let attempt = |at: Instant, result: u32| {
            with_backoff(&backoff, || at, 0x100, || {
                passes.set(passes.get() + 1);
                result
            })
        };
        let ms = Duration::from_millis;

        // Two failures 100 ms apart: one enumeration, then the title's own
        // failure is returned as it is.
        assert_eq!(attempt(t0, 0), 0);
        assert_eq!(attempt(t0 + ms(100), 0), 0x100);
        assert_eq!(attempt(t0 + ms(1_999), 1), 0x100);
        assert_eq!(passes.get(), 1);
        // Tried again from two seconds on.
        assert_eq!(attempt(t0 + RECOVERY_BACKOFF, 0), 0);
        assert_eq!(passes.get(), 2);
        assert_eq!(attempt(t0 + ms(4_000), 1), 1);
        assert_eq!(passes.get(), 3);
        // A recovery clears the wait: the next failure is tried at once.
        assert_eq!(attempt(t0 + ms(4_100), 0), 0);
        assert_eq!(passes.get(), 4);
    }

    /// While a pass runs, a second call (from another thread, or re-entered
    /// from inside the pass) returns the title's failure without its own
    /// pass; the flag is released when the pass returns or panics.
    #[test]
    fn a_second_call_during_a_pass_does_not_run_another() {
        use std::sync::mpsc;

        let backoff = Mutex::new(Backoff::default());
        let t0 = Instant::now();
        let ms = Duration::from_millis;

        // Re-entered from inside the pass.
        let nested = with_backoff(&backoff, || t0, 0x100, || {
            with_backoff(&backoff, || t0, 0x200, || unreachable!("a nested pass ran"))
        });
        assert_eq!(nested, 0x200);
        assert!(!backoff.lock().unwrap().in_progress);

        // From another thread while the first pass is held open.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let shared = &backoff;
        let other = std::thread::scope(|scope| {
            let first = scope.spawn(move || {
                with_backoff(shared, || t0 + ms(10_000), 0x100, || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    1
                })
            });
            entered_rx.recv().unwrap();
            let other = with_backoff(&backoff, || t0 + ms(10_000), 0x300, || unreachable!("passes overlapped"));
            release_tx.send(()).unwrap();
            assert_eq!(first.join().unwrap(), 1);
            other
        });
        assert_eq!(other, 0x300);
        assert!(!backoff.lock().unwrap().in_progress);

        // A panicking pass releases the flag too; the next call runs.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_backoff(&backoff, || t0 + ms(20_000), 0x100, || panic!("pass failed"))
        }));
        assert!(panicked.is_err());
        assert!(!backoff.lock().unwrap_or_else(PoisonError::into_inner).in_progress);
        assert_eq!(with_backoff(&backoff, || t0 + ms(20_000), 0x100, || 1), 1);
    }

    fn cand(
        index: usize,
        id: &str,
        name: &str,
        form_factor: Option<u32>,
        spatial_ok: bool,
        format_count: u32,
    ) -> CandidateInfo {
        CandidateInfo {
            index,
            id: Some(id.to_string()),
            friendly_name: Some(name.to_string()),
            form_factor,
            spatial_ok,
            format_count,
            controller: false,
        }
    }

    #[test]
    fn skips_failed_virtual_sonar_and_ranks_physical_endpoints_first() {
        let candidates = vec![
            // Default virtual Sonar endpoint that failed.
            cand(
                0,
                "{sonar-game}",
                "SteelSeries Sonar - Gaming",
                Some(10),
                true,
                4,
            ),
            // Broken virtual cable (no spatial support).
            cand(
                1,
                "{vb-cable}",
                "CABLE Input (VB-Audio)",
                Some(10),
                false,
                0,
            ),
            // Unknown virtual endpoint that supports spatial.
            cand(
                2,
                "{sonar-chat}",
                "SteelSeries Sonar - Chat",
                Some(10),
                true,
                8,
            ),
            // HDMI monitor audio.
            cand(
                3,
                "{hdmi}",
                "NVIDIA High Definition Audio",
                Some(9),
                true,
                4,
            ),
            // Desktop speakers.
            cand(
                4,
                "{speakers}",
                "Speakers (Realtek Audio)",
                Some(1),
                true,
                2,
            ),
            // Physical headset (highest priority).
            cand(
                5,
                "{headset}",
                "Headphones (Arctis Nova Pro)",
                Some(3),
                true,
                2,
            ),
            // Endpoint with 0 formats must be excluded.
            cand(6, "{empty}", "Empty Spatial", Some(5), true, 0),
        ];

        let order = rank_fallback_candidates(&candidates, Some("{SONAR-GAME}"));
        assert_eq!(order, vec![5, 4, 3, 2]);
    }

    #[test]
    fn ties_within_same_form_factor_prefer_higher_format_count_then_index() {
        let candidates = vec![
            cand(0, "{hp-a}", "Headphones A", Some(3), true, 2),
            cand(1, "{hp-b}", "Headset B", Some(5), true, 6),
            cand(2, "{hp-c}", "Headphones C", Some(3), true, 6),
        ];
        let order = rank_fallback_candidates(&candidates, None);
        assert_eq!(order, vec![1, 2, 0]);
    }

    #[test]
    fn headphones_flag_matches_form_factor_or_preserves_original() {
        assert_eq!(headphones_flag_for_form_factor(Some(3), 0), 1);
        assert_eq!(headphones_flag_for_form_factor(Some(5), 0), 1);
        assert_eq!(headphones_flag_for_form_factor(Some(1), 1), 0);
        assert_eq!(headphones_flag_for_form_factor(Some(9), 1), 0);
        assert_eq!(headphones_flag_for_form_factor(Some(10), 1), 1);
        assert_eq!(headphones_flag_for_form_factor(None, 0), 0);
        for form_factor in [None, Some(10)] {
            let raw = headphones_flag_for_form_factor(form_factor, 0x1234_5601);
            assert_eq!(raw, 0x1234_5601);
            assert_eq!(logged_flag(raw), 1);
        }
    }

    #[test]
    fn force_stereo_retry_restores_on_failure_and_keeps_on_success() {
        let mut flag: u8 = 0;

        // Failed retry must restore flag back to 0.
        let r_fail = unsafe {
            retry_with_force_stereo(&raw mut flag, || {
                assert_eq!(flag, 1);
                0x100
            })
        };
        assert_eq!(r_fail, 0x100);
        assert_eq!(flag, 0);

        // Successful retry returns non-zero and keeps flag at 1.
        let r_ok = unsafe {
            retry_with_force_stereo(&raw mut flag, || {
                assert_eq!(flag, 1);
                1
            })
        };
        assert_eq!(r_ok, 1);
        assert_eq!(flag, 1);

        // When flag is already non-zero, retry is skipped.
        let mut called = false;
        let r_skip = unsafe {
            retry_with_force_stereo(&mut flag, || {
                called = true;
                1
            })
        };
        assert_eq!(r_skip, 0);
        assert!(!called);
        assert_eq!(flag, 1);

        // Null pointer is a safe no-op.
        let r_null = unsafe { retry_with_force_stereo(std::ptr::null_mut(), || 1) };
        assert_eq!(r_null, 0);
    }

    /// The title's initializer as the tests want it: which outputs it was
    /// called on and whether in stereo.
    struct Title<'a> {
        stereo: *mut u8,
        calls: Vec<(&'a str, bool)>,
    }

    impl<'a> Title<'a> {
        /// Tries `outputs`; `works` says which calls succeed.
        fn open(
            &mut self,
            outputs: &[(&'a str, bool)],
            works: impl Fn(&str, bool) -> bool,
        ) -> Opened<&'a str> {
            let m = manager(0, 0);
            // SAFETY: a full stand-in manager and the test's own flag.
            unsafe {
                open(m.0.as_ptr().cast(), self.stereo, outputs.iter().copied(), |&name| {
                    let stereo = self.stereo.as_ref().is_some_and(|&on| on != 0);
                    self.calls.push((name, stereo));
                    u32::from(works(name, stereo))
                })
            }
        }
    }

    /// A pad that would open with its four channels, and not in stereo.
    #[test]
    fn a_controller_is_never_opened_without_stereo() {
        let _hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut flag = 0u8;
        let mut title = Title { stereo: &raw mut flag, calls: Vec::new() };
        assert_eq!(title.open(&[("pad", true)], |_, stereo| !stereo), Opened::No);
        assert_eq!(title.calls, [("pad", true)]);
        assert_eq!(flag, 0, "given back");
        assert!(!CONTROLLER_STEREO.load(Ordering::Acquire));

        // Stereo cannot be asked for: not called at all.
        let mut title = Title { stereo: std::ptr::null_mut(), calls: Vec::new() };
        assert_eq!(title.open(&[("pad", true)], |_, _| true), Opened::No);
        assert!(title.calls.is_empty());

        // It works in stereo: the flag is this module's to end.
        let mut title = Title { stereo: &raw mut flag, calls: Vec::new() };
        assert_eq!(title.open(&[("pad", true)], |_, stereo| stereo), Opened::On("pad", 1));
        assert_eq!(flag, 1);
        // SAFETY: the test's own flag.
        unsafe { end_controller_stereo(&raw mut flag) };
        assert_eq!(flag, 0);

        // In stereo already, by the player or an earlier retry: opened, and
        // the flag is not this module's.
        flag = 1;
        let mut title = Title { stereo: &raw mut flag, calls: Vec::new() };
        assert_eq!(title.open(&[("pad", true)], |_, stereo| stereo), Opened::On("pad", 1));
        assert_eq!(title.calls, [("pad", true)]);
        // SAFETY: as above.
        unsafe { end_controller_stereo(&raw mut flag) };
        assert_eq!(flag, 1);
    }

    /// The chosen output fails with a pad among the others, which offers more
    /// than they do: it comes last, in stereo.
    #[test]
    fn the_fallback_takes_a_controller_last_and_only_in_stereo() {
        let _hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        let candidates = [
            CandidateInfo { controller: true, ..cand(0, "{pad}", "Headphones (DualSense Wireless Controller)", Some(3), true, 9) },
            cand(1, "{virtual}", "CABLE Input", Some(10), true, 1),
            cand(2, "{speakers}", "Speakers (Realtek Audio)", Some(1), true, 2),
        ];
        let order = rank_fallback_candidates(&candidates, Some("{gone}"));
        assert_eq!(order, [2, 1, 0]);
        let outputs: Vec<(&str, bool)> =
            order.iter().map(|&i| (candidates[i].id.as_deref().unwrap(), candidates[i].controller)).collect();

        let mut flag = 0u8;
        let mut title = Title { stereo: &raw mut flag, calls: Vec::new() };
        assert_eq!(title.open(&outputs, |name, _| name != "{speakers}"), Opened::On("{virtual}", 1));
        assert_eq!(title.calls, [("{speakers}", false), ("{speakers}", true), ("{virtual}", false)]);
        assert_eq!(flag, 0);

        // Only the pad is left.
        let mut title = Title { stereo: &raw mut flag, calls: Vec::new() };
        assert_eq!(title.open(&outputs, |name, _| name == "{pad}"), Opened::On("{pad}", 1));
        assert_eq!(title.calls.last(), Some(&("{pad}", true)));
        assert!(!title.calls.contains(&("{pad}", false)));
        // SAFETY: the test's own flag.
        unsafe { end_controller_stereo(&raw mut flag) };
        assert_eq!(flag, 0);

        // And it does not open in stereo: the title is not on it otherwise.
        let mut title = Title { stereo: &raw mut flag, calls: Vec::new() };
        assert_eq!(title.open(&outputs, |name, stereo| name == "{pad}" && !stereo), Opened::No);
        assert_eq!(flag, 0);
    }

    /// Streams or rings left by a failed call end it, for a controller too.
    #[test]
    fn nothing_more_is_tried_on_what_a_failed_call_left_behind() {
        let _hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        for outputs in [[("speakers", false), ("pad", true)], [("pad", true), ("speakers", false)]] {
            let (mut m, mut flag, mut calls) = (manager(0, 0), 0u8, 0);
            let this = m.0.as_mut_ptr();
            // SAFETY: a full stand-in manager and the test's own flag.
            let opened = unsafe {
                open(this.cast(), &raw mut flag, outputs, |_| {
                    calls += 1;
                    this.add(RING_COUNT).write(1);
                    0
                })
            };
            assert_eq!((opened, calls, flag), (Opened::LeftBehind, 1, 0));
        }
    }

    #[test]
    fn probe_does_not_invent_a_hresult_for_a_later_failure() {
        assert_eq!(
            SpatialStep::ActivateFailed(0x8889_0008).summary(),
            ("Activate(ISpatialAudioClient)", Some(0x8889_0008), 0)
        );
        assert_eq!(
            SpatialStep::EmptyFormats.summary(),
            ("IAudioFormatEnumerator::GetCount(0)", None, 0)
        );
        let (step, hr, count) = SpatialStep::FormatsAvailable { format_count: 4 }.summary();
        assert_eq!(hr, None);
        assert_eq!(count, 4);
        assert!(step.contains("unavailable"));
        assert!(SpatialStep::FormatsAvailable { format_count: 4 }.ready());
        assert!(!SpatialStep::EmptyFormats.ready());
    }
}
