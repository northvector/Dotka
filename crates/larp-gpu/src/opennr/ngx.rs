//! NGX as [`crate::dlss`] calls it, answered by OpenSR and OpenRR: a parameter
//! map with NGX's table and the seven functions `prepare` looks up. The layouts
//! are those of `opensr_api.h` (ABI 1) and `opennr_rr_api.h` (ABI 4).

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::core::Interface;

use super::{export, library, model, text, wide};
use crate::dlss::Params;

const SUCCESS: u32 = 1;
const FAILED: u32 = 0xBAD0_0001;
const INVALID: u32 = 0xBAD0_0005;
const NOT_FOUND: u32 = 0xBAD0_0010;

const FEATURE_SR: i32 = 1;
const FEATURE_RR: i32 = 13;

/// The states `dlss.rs` hands its textures over in.
const READ: u32 = 0x40;
const WRITE: u32 = 0x8;

type LastError = unsafe extern "C" fn(*mut u8, u32) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    resource: *mut c_void,
    state: u32,
    x: u32,
    y: u32,
}

impl Texture {
    const NONE: Texture = Texture { resource: std::ptr::null_mut(), state: 0, x: 0, y: 0 };
}

#[repr(C)]
struct SrCreate {
    size: u32,
    preset: u32,
    flags: u32,
    backend: u32,
    device: *mut c_void,
    vk_device: *const c_void,
    max_render: [u32; 2],
    output: [u32; 2],
    dlss_path: *const u16,
    cache_dir: *const u16,
    data_dir: *const u16,
    log_path: *const u16,
    options: u32,
}

#[repr(C)]
struct SrFrame {
    size: u32,
    flags: u32,
    render: [u32; 2],
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    pre_exposure: f32,
    exposure_scale: f32,
    color: Texture,
    depth: Texture,
    motion: Texture,
    exposure: Texture,
    output: Texture,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SrApi {
    abi: u32,
    check: unsafe extern "C" fn(*const LUID, *const u16) -> i32,
    create: unsafe extern "C" fn(*const SrCreate, *mut *mut c_void) -> i32,
    destroy: unsafe extern "C" fn(*mut c_void) -> i32,
    evaluate: unsafe extern "C" fn(*mut c_void, *const SrFrame, *mut c_void) -> i32,
    info: usize,
    last_error: LastError,
}

#[repr(C)]
struct RrCreate {
    size: u32,
    mode: u32,
    device: *mut c_void,
    max_render: [u32; 2],
    output: [u32; 2],
    dlssd_path: *const u16,
    cache_dir: *const u16,
    data_dir: *const u16,
    log_path: *const u16,
    backend: u32,
    vk_device: *const c_void,
    compiler: u32,
}

#[repr(C)]
struct RrFrame {
    size: u32,
    flags: u32,
    render: [u32; 2],
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    world_to_view: [f32; 16],
    view_to_clip: [f32; 16],
    color: Texture,
    diffuse_albedo: Texture,
    specular_albedo: Texture,
    normals: Texture,
    roughness: Texture,
    depth: Texture,
    motion: Texture,
    specular_hit_distance: Texture,
    specular_ray_direction_hit_distance: Texture,
    output: Texture,
    transparency_layer: Texture,
    transparency_opacity: Texture,
    disocclusion_mask: Texture,
    sss_guide: Texture,
    disocclusion_mask_scale: f32,
    responsivity_mask: Texture,
    color_before_transparency: Texture,
    depth_of_field_guide: Texture,
    specular_motion: Texture,
    transparency_motion: Texture,
}

/// `OnrRrInfo` without its optional tail.
#[repr(C)]
struct RrInfo {
    size: u32,
    state: u32,
    mode: u32,
    frames: u32,
    gpu_ms_last: f32,
    gpu_ms_average: f32,
    render: [u32; 2],
    output: [u32; 2],
    weights_source: [u8; 260],
    message: [u8; 256],
}

/// `OnrRrApi4`. The calls that split a list are not used.
#[repr(C)]
#[derive(Clone, Copy)]
struct RrTable {
    abi: u32,
    check: unsafe extern "C" fn(*const LUID, *const u16) -> i32,
    create: unsafe extern "C" fn(*const RrCreate, *mut *mut c_void) -> i32,
    destroy: unsafe extern "C" fn(*mut c_void) -> i32,
    split: [usize; 5],
    info: unsafe extern "C" fn(*mut c_void, *mut RrInfo) -> i32,
    last_error: LastError,
    hop: [usize; 4],
    backend: unsafe extern "C" fn(*mut c_void, *mut u32) -> i32,
    record: unsafe extern "C" fn(*mut c_void, *const RrFrame, *mut c_void, u32, *mut c_void, *mut *mut c_void) -> i32,
    record_post: usize,
}

struct RrApi {
    table: RrTable,
    list_reset: unsafe extern "C" fn(*mut c_void, *mut c_void),
    allocator_reset: unsafe extern "C" fn(*mut c_void),
}

const RR_BUILDING: u32 = 0;
/// Built, or in use. The runtime says "ready" only once a frame was recorded.
const RR_READY: u32 = 1;
const RR_FAILED: u32 = 2;
/// What it adds to its message while its builder runs (OpenRR 0.2.2, `GetInfo`).
const RR_STILL: &str = "until it is ready";
const RR_D3D12: u32 = 1;

pub(super) fn sr() -> Result<&'static SrApi, String> {
    static API: OnceLock<Result<SrApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        let get = export(library(super::SR)?, c"OsrGetApi")?;
        let mut api = std::mem::MaybeUninit::<SrApi>::zeroed();
        // SAFETY: the export's signature; ABI 1 fills exactly this table.
        let result = unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(u32, *mut SrApi) -> i32>(get)(1, api.as_mut_ptr())
        };
        if result != 0 {
            return Err(format!("OpenSR has another interface ({result})"));
        }
        // SAFETY: filled by the call above, which said so.
        Ok(unsafe { api.assume_init() })
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn rr() -> Result<&'static RrApi, String> {
    static API: OnceLock<Result<RrApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        let module = library(super::RR)?;
        let get = export(module, c"OnrRrGetApi")?;
        let list_reset = export(module, c"OnrRrNotifyD3d12ListReset")?;
        let allocator_reset = export(module, c"OnrRrNotifyD3d12AllocatorReset")?;
        let mut table = std::mem::MaybeUninit::<RrTable>::zeroed();
        // SAFETY: the export's signature; ABI 4 fills exactly this table.
        let result = unsafe {
            std::mem::transmute::<usize, unsafe extern "C" fn(u32, *mut RrTable) -> i32>(get)(4, table.as_mut_ptr())
        };
        if result != 0 {
            return Err(format!("OpenRR has another interface ({result})"));
        }
        // SAFETY: the table was filled above, and both exports have these signatures.
        Ok(unsafe {
            RrApi {
                table: table.assume_init(),
                list_reset: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void, *mut c_void)>(list_reset),
                allocator_reset: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void)>(allocator_reset),
            }
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn said(last_error: LastError, result: i32) -> String {
    let mut buffer = [0u8; 512];
    // SAFETY: a writable buffer of the length given.
    unsafe { last_error(buffer.as_mut_ptr(), buffer.len() as u32) };
    match text(&buffer) {
        why if why.is_empty() => format!("error {result}"),
        why => why,
    }
}

/// `NVSDK_NGX_Parameter`: its table first, then every value as eight bytes.
#[repr(C)]
struct Values {
    vtable: *const usize,
    values: Mutex<HashMap<Box<CStr>, u64>>,
}

struct Table([usize; 17]);

/// MSVC's order of the overloads, the first of `dlss::LAYOUTS`: pointer, D3D12,
/// D3D11, i32, u32, f64, f32 and u64, for `Set` and then for `Get`.
fn table() -> *const usize {
    static TABLE: OnceLock<Table> = OnceLock::new();
    let (wide, narrow, single) = (set_wide as *const () as usize, set_narrow as *const () as usize, set_single as *const () as usize);
    let (get, get_narrow) = (get_wide as *const () as usize, get_narrow as *const () as usize);
    TABLE
        .get_or_init(|| {
            Table([
                wide, wide, wide, narrow, narrow, set_double as *const () as usize, single, wide,
                get, get, get, get_narrow, get_narrow, get, get_narrow, get,
                reset as *const () as usize,
            ])
        })
        .0
        .as_ptr()
}

impl Values {
    fn allocate() -> *mut Params {
        Box::into_raw(Box::new(Values { vtable: table(), values: Mutex::default() })).cast()
    }

    /// # Safety
    /// `params` is a live map of [`Self::allocate`].
    unsafe fn of<'a>(params: *const Params) -> &'a Values {
        // SAFETY: the caller's.
        unsafe { &*params.cast::<Values>() }
    }

    fn set(&self, name: &CStr, value: u64) {
        let mut values = self.values.lock().unwrap_or_else(|e| e.into_inner());
        match values.get_mut(name) {
            Some(slot) => *slot = value,
            None => drop(values.insert(name.into(), value)),
        }
    }

    fn get(&self, name: &CStr) -> Option<u64> {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).get(name).copied()
    }

    fn u32(&self, name: &CStr) -> u32 {
        self.get(name).unwrap_or(0) as u32
    }

    fn f32(&self, name: &CStr, unset: f32) -> f32 {
        self.get(name).map_or(unset, |v| f32::from_bits(v as u32))
    }

    fn texture(&self, name: &CStr, state: u32) -> Texture {
        match self.get(name) {
            Some(resource) if resource != 0 => Texture { resource: resource as usize as *mut c_void, state, x: 0, y: 0 },
            _ => Texture::NONE,
        }
    }

    fn matrix(&self, name: &CStr) -> [f32; 16] {
        match self.get(name) {
            // SAFETY: `dlss.rs` keeps the sixteen floats it names alive through the evaluation.
            Some(matrix) if matrix != 0 => unsafe { (matrix as usize as *const [f32; 16]).read_unaligned() },
            _ => [0.0; 16],
        }
    }
}

unsafe extern "C" fn set_wide(params: *mut Params, name: *const c_char, value: u64) {
    // SAFETY: called through the map's own table, with a terminated name.
    unsafe { Values::of(params).set(CStr::from_ptr(name), value) };
}

unsafe extern "C" fn set_narrow(params: *mut Params, name: *const c_char, value: u32) {
    // SAFETY: as above.
    unsafe { Values::of(params).set(CStr::from_ptr(name), u64::from(value)) };
}

unsafe extern "C" fn set_single(params: *mut Params, name: *const c_char, value: f32) {
    // SAFETY: as above.
    unsafe { Values::of(params).set(CStr::from_ptr(name), u64::from(value.to_bits())) };
}

unsafe extern "C" fn set_double(params: *mut Params, name: *const c_char, value: f64) {
    // SAFETY: as above.
    unsafe { Values::of(params).set(CStr::from_ptr(name), value.to_bits()) };
}

unsafe extern "C" fn get_wide(params: *const Params, name: *const c_char, out: *mut u64) -> u32 {
    // SAFETY: as above, and `out` takes this overload's eight bytes.
    unsafe {
        let Some(value) = Values::of(params).get(CStr::from_ptr(name)) else { return NOT_FOUND };
        out.write_unaligned(value);
    }
    SUCCESS
}

unsafe extern "C" fn get_narrow(params: *const Params, name: *const c_char, out: *mut u32) -> u32 {
    // SAFETY: as above, and `out` takes this overload's four bytes.
    unsafe {
        let Some(value) = Values::of(params).get(CStr::from_ptr(name)) else { return NOT_FOUND };
        out.write_unaligned(value as u32);
    }
    SUCCESS
}

unsafe extern "C" fn reset(params: *mut Params) {
    // SAFETY: as above.
    unsafe { Values::of(params) }.values.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

static DEVICE: OnceLock<ID3D12Device> = OnceLock::new();

/// What a feature runs on.
enum Handle {
    Sr(*mut c_void),
    Rr(*mut c_void),
}

/// The function `dlss::prepare` looks up in NVIDIA's core by this name.
pub(crate) fn function(name: &CStr) -> Result<usize, String> {
    Ok(match name.to_bytes() {
        b"NVSDK_NGX_D3D12_Init_ProjectID" => init as *const () as usize,
        b"NVSDK_NGX_D3D12_GetCapabilityParameters" => capability as *const () as usize,
        b"NVSDK_NGX_D3D12_AllocateParameters" => allocate as *const () as usize,
        b"NVSDK_NGX_D3D12_DestroyParameters" => destroy as *const () as usize,
        b"NVSDK_NGX_D3D12_CreateFeature" => create as *const () as usize,
        b"NVSDK_NGX_D3D12_EvaluateFeature" => evaluate as *const () as usize,
        b"NVSDK_NGX_D3D12_ReleaseFeature" => release as *const () as usize,
        _ => return Err(format!("OpenNR does not answer {}", name.to_string_lossy())),
    })
}

unsafe extern "C" fn init(
    _project: *const u8,
    _engine: i32,
    _engine_version: *const u8,
    _data_path: *const u16,
    device: *mut c_void,
    _version: u32,
    _info: *const c_void,
) -> u32 {
    // SAFETY: the host's live device.
    match unsafe { ID3D12Device::from_raw_borrowed(&device) } {
        Some(device) => {
            let _ = DEVICE.set(device.clone());
            SUCCESS
        }
        None => INVALID,
    }
}

unsafe extern "C" fn allocate(out: *mut *mut Params) -> u32 {
    // SAFETY: the caller's slot.
    unsafe { out.write(Values::allocate()) };
    SUCCESS
}

unsafe extern "C" fn destroy(params: *mut Params) -> u32 {
    // SAFETY: a map of `allocate`, given back once.
    drop(unsafe { Box::from_raw(params.cast::<Values>()) });
    SUCCESS
}

unsafe extern "C" fn capability(out: *mut *mut Params) -> u32 {
    static FOUND: OnceLock<[bool; 2]> = OnceLock::new();
    let [sr, rr] = *FOUND.get_or_init(|| {
        [("OpenSR", check_sr()), ("OpenRR", check_rr())].map(|(name, found)| match found {
            Ok(()) => true,
            Err(why) => {
                tracing::warn!("DLSS on Radeon: {name} is not there: {why}");
                false
            }
        })
    });
    let params = Values::allocate();
    // SAFETY: the map just made, and the caller's slot for it.
    unsafe {
        let map = Values::of(params);
        map.set(c"SuperSampling.Available", u64::from(sr));
        map.set(c"SuperSamplingDenoising.Available", u64::from(sr && rr));
        out.write(params);
    }
    SUCCESS
}

const SR_MODEL: &str = "nvngx_dlss.dll";
const RR_MODEL: &str = "nvngx_dlssd.dll";

fn required(name: &str) -> Result<PathBuf, String> {
    model(name).ok_or_else(|| format!("{name} is not installed"))
}

/// A size every card in question takes, for [`check_sr`].
const TRIAL: [[u32; 2]; 2] = [[960, 540], [1920, 1080]];

/// Builds the upscaler once before the game starts. A card or file it does not
/// take then leaves FSR to answer, and the kernels are in its cache by the time
/// the game asks for them.
fn check_sr() -> Result<(), String> {
    let api = sr()?;
    let path = wide(&required(SR_MODEL)?);
    let luid = super::luid(DEVICE.get().ok_or("no device")?);
    // SAFETY: a LUID and a terminated path.
    let result = unsafe { (api.check)(&luid, path.as_ptr()) };
    if result != 0 {
        return Err(said(api.last_error, result));
    }
    let asked = crate::dlss::asked_preset(std::env::var("LARP_DLSS_PRESET").ok().as_deref());
    let context = create_sr(sr_preset(asked.unwrap_or(0)), SR_HDR | SR_MV_LOW_RES, TRIAL[0], TRIAL[1])?;
    // SAFETY: the context just made, which recorded nothing.
    unsafe { (api.destroy)(context) };
    Ok(())
}

fn check_rr() -> Result<(), String> {
    let api = rr()?;
    let path = wide(&required(RR_MODEL)?);
    let luid = super::luid(DEVICE.get().ok_or("no device")?);
    // SAFETY: a LUID and a terminated path.
    let result = unsafe { (api.table.check)(&luid, path.as_ptr()) };
    if result != 0 {
        return Err(said(api.table.last_error, result));
    }
    if crate::rr::asked() {
        std::thread::Builder::new().name("larp-openrr".into()).spawn(warm_rr).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Builds Ray Reconstruction's kernels into its cache while the game starts:
/// seconds the first time, during which Super Resolution would stand in.
fn warm_rr() {
    let Ok(context) = create_rr(TRIAL[0], TRIAL[1]) else { return };
    while rr_state(context).0 == RR_BUILDING {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if let Ok(api) = rr() {
        // SAFETY: the context made above, which recorded nothing.
        unsafe { (api.table.destroy)(context) };
    }
}

const SR_HDR: u32 = 1 << 0;
const SR_MV_LOW_RES: u32 = 1 << 1;
const SR_DEPTH_INVERTED: u32 = 1 << 2;
const SR_MV_JITTERED: u32 = 1 << 3;
const SR_AUTO_EXPOSURE: u32 = 1 << 4;

/// NGX's creation flags as OpenSR has them.
fn sr_flags(ngx: u32) -> u32 {
    [(1 << 0, SR_HDR), (1 << 1, SR_MV_LOW_RES), (1 << 2, SR_MV_JITTERED), (1 << 3, SR_DEPTH_INVERTED), (1 << 6, SR_AUTO_EXPOSURE)]
        .into_iter()
        .filter(|(bit, _)| ngx & bit != 0)
        .fold(0, |flags, (_, bit)| flags | bit)
}

/// NGX's preset as OpenSR has it. It has K, L and M, and K stands in for the rest.
fn sr_preset(ngx: u32) -> u32 {
    match ngx {
        12 => 1,
        13 => 2,
        _ => 0,
    }
}

fn create_sr(preset: u32, flags: u32, render: [u32; 2], output: [u32; 2]) -> Result<*mut c_void, String> {
    let api = sr()?;
    let device = DEVICE.get().ok_or("no device")?;
    let cache = super::cache()?;
    let (model, folder, log) = (wide(&required(SR_MODEL)?), wide(&cache.join("sr")), wide(&cache.join("opensr.log")));
    let info = SrCreate {
        size: size_of::<SrCreate>() as u32,
        preset,
        flags,
        backend: 0,
        device: super::raw(device),
        vk_device: std::ptr::null(),
        max_render: render,
        output,
        dlss_path: model.as_ptr(),
        cache_dir: folder.as_ptr(),
        data_dir: std::ptr::null(),
        log_path: log.as_ptr(),
        options: 0,
    };
    let mut context = std::ptr::null_mut();
    // SAFETY: a whole description, whose paths outlive the call.
    let result = unsafe { (api.create)(&info, &mut context) };
    if result != 0 || context.is_null() {
        return Err(said(api.last_error, result));
    }
    Ok(context)
}

fn create_rr(render: [u32; 2], output: [u32; 2]) -> Result<*mut c_void, String> {
    let api = rr()?;
    let device = DEVICE.get().ok_or("no device")?;
    let cache = super::cache()?;
    let (model, folder, log) = (wide(&required(RR_MODEL)?), wide(&cache.join("rr")), wide(&cache.join("openrr.log")));
    let info = RrCreate {
        size: size_of::<RrCreate>() as u32,
        mode: 0,
        device: super::raw(device),
        max_render: render,
        output,
        dlssd_path: model.as_ptr(),
        cache_dir: folder.as_ptr(),
        data_dir: std::ptr::null(),
        log_path: log.as_ptr(),
        backend: RR_D3D12,
        vk_device: std::ptr::null(),
        compiler: 0,
    };
    let mut context = std::ptr::null_mut();
    // SAFETY: a whole description, whose paths outlive the call.
    let result = unsafe { (api.table.create)(&info, &mut context) };
    if result != 0 || context.is_null() {
        return Err(said(api.table.last_error, result));
    }
    Ok(context)
}

unsafe extern "C" fn create(_list: *mut c_void, feature: i32, params: *mut Params, out: *mut *mut c_void) -> u32 {
    // SAFETY: a live map of ours.
    let map = unsafe { Values::of(params) };
    let render = [map.u32(c"Width"), map.u32(c"Height")];
    let output = [map.u32(c"OutWidth"), map.u32(c"OutHeight")];
    let made = match feature {
        FEATURE_SR => create_sr(
            sr_preset(map.u32(c"DLSS.Hint.Render.Preset.Quality")),
            sr_flags(map.u32(c"DLSS.Feature.Create.Flags")),
            render,
            output,
        )
        .map(Handle::Sr),
        FEATURE_RR => create_rr(render, output).map(Handle::Rr),
        _ => return INVALID,
    };
    match made {
        Ok(handle) => {
            // SAFETY: the caller's slot.
            unsafe { out.write(Box::into_raw(Box::new(handle)).cast()) };
            SUCCESS
        }
        Err(why) => {
            tracing::error!(feature, ?render, ?output, "DLSS on Radeon: a feature could not be made: {why}");
            FAILED
        }
    }
}

unsafe extern "C" fn release(handle: *mut c_void) -> u32 {
    if handle.is_null() {
        return INVALID;
    }
    // SAFETY: a handle of `create`, released once, whose lists have all run.
    let result = unsafe {
        match *Box::from_raw(handle.cast::<Handle>()) {
            Handle::Sr(context) => sr().map(|api| (api.destroy)(context)),
            Handle::Rr(context) => rr().map(|api| (api.table.destroy)(context)),
        }
    };
    if result == Ok(0) { SUCCESS } else { FAILED }
}

/// A Ray Reconstruction feature's kernels are still being built, on a thread of
/// the runtime's. Until then it would hand back the noisy picture.
/// `handle` is a live one of [`create`].
pub(crate) fn building(handle: usize) -> bool {
    // SAFETY: the caller holds the feature.
    match unsafe { &*(handle as *const Handle) } {
        Handle::Sr(_) => false,
        Handle::Rr(context) => rr_state(*context).0 == RR_BUILDING,
    }
}

fn rr_state(context: *mut c_void) -> (u32, String) {
    let Ok(api) = rr() else { return (RR_FAILED, String::new()) };
    // SAFETY: plain integers, floats and bytes.
    let mut info: RrInfo = unsafe { std::mem::zeroed() };
    info.size = size_of::<RrInfo>() as u32;
    // SAFETY: a live context and a structure of the size it names.
    match unsafe { (api.table.info)(context, &mut info) } {
        0 => {
            let message = text(&info.message);
            let built = info.state == RR_BUILDING && !message.contains(RR_STILL);
            (if built { RR_READY } else { info.state }, message)
        }
        result => (RR_FAILED, said(api.table.last_error, result)),
    }
}

unsafe extern "C" fn evaluate(
    list: *mut c_void,
    handle: *const c_void,
    params: *const Params,
    _progress: *const c_void,
) -> u32 {
    if handle.is_null() || list.is_null() {
        return INVALID;
    }
    // SAFETY: a live handle and map of ours, and an open list.
    let result = unsafe {
        let map = Values::of(params);
        match &*handle.cast::<Handle>() {
            Handle::Sr(context) => evaluate_sr(*context, map, list),
            Handle::Rr(context) => evaluate_rr(*context, map, list),
        }
    };
    match result {
        Ok(()) => SUCCESS,
        Err(why) => {
            static SAID: AtomicUsize = AtomicUsize::new(0);
            if SAID.fetch_add(1, Relaxed) < 5 {
                tracing::error!("DLSS on Radeon: a frame failed: {why}");
            }
            FAILED
        }
    }
}

unsafe fn evaluate_sr(context: *mut c_void, map: &Values, list: *mut c_void) -> Result<(), String> {
    let api = sr()?;
    let frame = SrFrame {
        size: size_of::<SrFrame>() as u32,
        flags: u32::from(map.u32(c"Reset") != 0),
        render: [map.u32(c"DLSS.Render.Subrect.Dimensions.Width"), map.u32(c"DLSS.Render.Subrect.Dimensions.Height")],
        jitter: [map.f32(c"Jitter.Offset.X", 0.0), map.f32(c"Jitter.Offset.Y", 0.0)],
        mv_scale: [map.f32(c"MV.Scale.X", 1.0), map.f32(c"MV.Scale.Y", 1.0)],
        pre_exposure: map.f32(c"DLSS.Pre.Exposure", 1.0),
        exposure_scale: map.f32(c"DLSS.Exposure.Scale", 1.0),
        color: map.texture(c"Color", READ),
        depth: map.texture(c"Depth", READ),
        motion: map.texture(c"MotionVectors", READ),
        exposure: map.texture(c"ExposureTexture", READ),
        output: map.texture(c"Output", WRITE),
    };
    // SAFETY: a live context, its frame and an open list.
    match unsafe { (api.evaluate)(context, &frame, list) } {
        0 => Ok(()),
        result => Err(said(api.last_error, result)),
    }
}

const RR_NO_EDIT: u32 = 0;
const RR_RESET: u32 = 1 << 0;
const RR_HW_DEPTH: u32 = 1 << 1;
const RR_DEPTH_INVERTED: u32 = 1 << 2;
const RR_MV_JITTERED: u32 = 1 << 3;
const RR_ROUGHNESS_PACKED: u32 = 1 << 4;

/// The frame's flags from NGX's creation flags and what else the map says.
fn rr_flags(map: &Values) -> u32 {
    let created = map.u32(c"DLSS.Feature.Create.Flags");
    [
        (map.u32(c"Reset") != 0, RR_RESET),
        (map.u32(c"DLSS.Use.HW.Depth") != 0, RR_HW_DEPTH),
        (created & 1 << 3 != 0, RR_DEPTH_INVERTED),
        (created & 1 << 2 != 0, RR_MV_JITTERED),
        (map.u32(c"DLSS.Roughness.Mode") != 0, RR_ROUGHNESS_PACKED),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .fold(0, |flags, (_, bit)| flags | bit)
}

unsafe fn evaluate_rr(context: *mut c_void, map: &Values, list: *mut c_void) -> Result<(), String> {
    let api = rr()?;
    let (state, why) = rr_state(context);
    if state != RR_READY {
        return Err(format!("Ray Reconstruction is not ready: {why}"));
    }
    let mut backend = 0;
    // SAFETY: a live context.
    if unsafe { (api.table.backend)(context, &mut backend) } != 0 || backend != RR_D3D12 {
        return Err("this driver does not run Ray Reconstruction on Direct3D 12".to_owned());
    }
    let frame = RrFrame {
        size: size_of::<RrFrame>() as u32,
        flags: rr_flags(map),
        render: [map.u32(c"DLSS.Render.Subrect.Dimensions.Width"), map.u32(c"DLSS.Render.Subrect.Dimensions.Height")],
        jitter: [map.f32(c"Jitter.Offset.X", 0.0), map.f32(c"Jitter.Offset.Y", 0.0)],
        mv_scale: [map.f32(c"MV.Scale.X", 1.0), map.f32(c"MV.Scale.Y", 1.0)],
        world_to_view: map.matrix(c"WorldToViewMatrix"),
        view_to_clip: map.matrix(c"ViewToClipMatrix"),
        color: map.texture(c"Color", READ),
        diffuse_albedo: map.texture(c"DLSS.Input.DiffuseAlbedo", READ),
        specular_albedo: map.texture(c"DLSS.Input.SpecularAlbedo", READ),
        normals: map.texture(c"GBuffer.Normals", READ),
        roughness: map.texture(c"GBuffer.Roughness", READ),
        depth: map.texture(c"Depth", READ),
        motion: map.texture(c"MotionVectors", READ),
        specular_hit_distance: map.texture(c"DLSSD.SpecularHitDistance", READ),
        specular_ray_direction_hit_distance: Texture::NONE,
        output: map.texture(c"Output", WRITE),
        transparency_layer: Texture::NONE,
        transparency_opacity: Texture::NONE,
        disocclusion_mask: Texture::NONE,
        sss_guide: Texture::NONE,
        disocclusion_mask_scale: 0.0,
        responsivity_mask: Texture::NONE,
        color_before_transparency: Texture::NONE,
        depth_of_field_guide: Texture::NONE,
        specular_motion: map.texture(c"GBuffer.SpecularMvec", READ),
        transparency_motion: Texture::NONE,
    };
    let recording = Recording::begin(api, list);
    let mut job = std::ptr::null_mut();
    // SAFETY: a live context, its frame and an open list; no edit is asked for.
    let result = unsafe { (api.table.record)(context, &frame, list, RR_NO_EDIT, std::ptr::null_mut(), &mut job) };
    // Even a refused frame may have recorded something.
    RECORDED.with_borrow_mut(|held| held.push(recording));
    if result == 0 { Ok(()) } else { Err(said(api.table.last_error, result)) }
}

/// One recording of OpenRR's, held by the list until the card is done with it.
/// The runtime reuses what a recording names once the allocator behind it was
/// reset. It only compares that pointer, so each recording gets a token of ours
/// in place of an allocator, which is the whole of what it needs to know.
pub(crate) struct Recording {
    token: Box<u64>,
}

static TOKENS: Mutex<Vec<Box<u64>>> = Mutex::new(Vec::new());

impl Recording {
    fn begin(api: &RrApi, list: *mut c_void) -> Recording {
        let kept = TOKENS.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let token = kept.unwrap_or_default();
        // SAFETY: an open list, and an address only compared.
        unsafe { (api.list_reset)(list, (&raw const *token).cast_mut().cast()) };
        Recording { token }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let Ok(api) = rr() else { return };
        // SAFETY: as in `begin`.
        unsafe { (api.allocator_reset)((&raw const *self.token).cast_mut().cast()) };
        // An address used again would otherwise be a stranger's.
        TOKENS.lock().unwrap_or_else(|e| e.into_inner()).push(std::mem::take(&mut self.token));
    }
}

thread_local! {
    static RECORDED: std::cell::RefCell<Vec<Recording>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The recordings made on this thread since the last call, for their list to
/// hold ([`crate::host::HostList::hold`]).
pub(crate) fn recorded() -> Vec<Recording> {
    RECORDED.take()
}

#[cfg(test)]
#[path = "ngx_tests.rs"]
mod tests;
