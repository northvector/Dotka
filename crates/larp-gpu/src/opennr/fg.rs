//! DLSS frame generation by OpenFG, recorded into [`crate::dlssfg`]'s own lists
//! as FSR's is ([`crate::fsrfg`]): it neither presents nor paces, and needs no
//! Streamline. The layouts are those of `openfg_api.h` (ABI 2).

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{export, library, model, raw, wide};

const ABI: u32 = 2;
const MODEL: &str = "nvngx_dlssg.dll";
/// Frames whose inputs the runtime keeps apart (`OFG_SLOTS`).
const SLOTS: u32 = 4;
const MOST: usize = 5;

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    resource: *mut c_void,
    state: u32,
}

impl Texture {
    const NONE: Texture = Texture { resource: std::ptr::null_mut(), state: 0 };

    fn of(resource: &ID3D12Resource, state: D3D12_RESOURCE_STATES) -> Texture {
        Texture { resource: raw(resource), state: state.0 as u32 }
    }
}

type Log = unsafe extern "C" fn(level: i32, message: *const c_char);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputSize {
    format: u32,
    size: [u32; 2],
}

#[repr(C)]
struct CreateInfo {
    size: u32,
    device: *mut c_void,
    picture: [u32; 2],
    format: u32,
    dlssg: *const u16,
    shaders: *const u16,
    cache: *const u16,
    log: Option<Log>,
    preset: u32,
    sharp_warp: f32,
    hdr_space: u32,
    ui_recompose: u32,
    candidate_blend: f32,
    color_space: u32,
    estimate_camera: u32,
    paper_white: f32,
    cubic_warp: u32,
    candidate_gate: f32,
    candidate_pick: f32,
    inputs: [InputSize; 4],
    render: [u32; 2],
}

#[repr(C)]
struct FrameInputs {
    size: u32,
    depth: Texture,
    vectors: Texture,
    hudless: Texture,
    ui: Texture,
    render: [u32; 2],
    vectors_scale: [f32; 2],
    clip_to_prev_clip: [[f32; 4]; 4],
    prev_clip_to_clip: [[f32; 4]; 4],
    depth_inverted: u32,
    reset: u32,
}

#[repr(C)]
struct Generate {
    size: u32,
    picture: Texture,
    outputs: [Texture; MOST],
    count: u32,
}

struct Api {
    create: unsafe extern "C" fn(*const CreateInfo, *mut *mut c_void) -> i32,
    destroy: unsafe extern "C" fn(*mut c_void),
    inputs: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const FrameInputs) -> i32,
    generate: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const Generate, *mut u32) -> i32,
    last_error: unsafe extern "C" fn(*mut c_void) -> *const c_char,
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let module = library(super::FG)?;
        let find = |name| export(module, name);
        // SAFETY: exports of these signatures, once the version is the one they are declared for.
        unsafe {
            let version = std::mem::transmute::<usize, unsafe extern "C" fn() -> u32>(find(c"OfgGetAbiVersion")?)();
            if version != ABI {
                return Err(format!("OpenFG has another interface ({version})"));
            }
            Ok(Api {
                create: std::mem::transmute::<usize, unsafe extern "C" fn(*const CreateInfo, *mut *mut c_void) -> i32>(find(c"OfgCreate")?),
                destroy: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void)>(find(c"OfgDestroyNow")?),
                inputs: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const FrameInputs) -> i32>(
                    find(c"OfgRecordFrameInputs")?,
                ),
                generate: std::mem::transmute::<
                    usize,
                    unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const Generate, *mut u32) -> i32,
                >(find(c"OfgRecordGenerate")?),
                last_error: std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void) -> *const c_char>(find(c"OfgGetLastError")?),
            })
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn weights() -> Result<PathBuf, String> {
    model(MODEL).ok_or_else(|| format!("{MODEL} is not installed"))
}

/// Whether the runtime and the file it reads are there. The card's answer comes
/// with the first context.
pub(crate) fn available() -> Result<(), String> {
    api()?;
    weights().map(drop)
}

unsafe extern "C" fn said(level: i32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a terminated string, valid for the call.
    let message = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy();
    match level {
        0 => tracing::debug!("OpenFG: {}", message.trim_end()),
        1 => tracing::warn!("OpenFG: {}", message.trim_end()),
        _ => tracing::error!("OpenFG: {}", message.trim_end()),
    }
}

/// The formats a picture can have (`OfgCreateInfo::format`).
fn fits(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R16G16B16A16_FLOAT
    )
}

pub(crate) struct Context {
    handle: *mut c_void,
    next: AtomicU32,
}

// SAFETY: the runtime's handle, used under `crate::dlssfg`'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            // SAFETY: a context the runtime made; every list that named it has run.
            unsafe { (api.destroy)(self.handle) };
        }
    }
}

/// What one generation is given. Every texture is left in the state it is in:
/// the inputs and the picture in that of a shader's read outside the pixel
/// stage, the output in unordered access.
pub(crate) struct Frame<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub picture: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub render: [u32; 2],
    /// From the texture's values to a part of the picture.
    pub vectors_scale: [f32; 2],
    pub clip_to_prev_clip: [[f32; 4]; 4],
    pub prev_clip_to_clip: [[f32; 4]; 4],
    pub depth_inverted: bool,
    pub reset: bool,
}

impl Context {
    /// Builds the network for pictures of `size` and `format`. It takes seconds
    /// the first time, so not on a thread that presents.
    pub(crate) fn make(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, hdr10: bool) -> Result<Context, String> {
        if !fits(format) {
            return Err(format!("pictures of format {} are not supported", format.0));
        }
        let api = api()?;
        let (model, cache) = (wide(&weights()?), wide(&super::cache()?.join("fg")));
        // SAFETY: integers, floats and pointers, all of which may be zero: the network as NVIDIA's.
        let mut info: CreateInfo = unsafe { std::mem::zeroed() };
        info.size = size_of::<CreateInfo>() as u32;
        info.device = raw(device);
        info.picture = size;
        info.format = format.0 as u32;
        info.dlssg = model.as_ptr();
        info.cache = cache.as_ptr();
        info.log = Some(said);
        info.color_space = u32::from(hdr10 && format == DXGI_FORMAT_R10G10B10A2_UNORM);
        let mut handle = std::ptr::null_mut();
        // SAFETY: a whole description, whose paths outlive the call.
        let result = unsafe { (api.create)(&info, &mut handle) };
        if result != 0 || handle.is_null() {
            return Err(why(api, std::ptr::null_mut(), result));
        }
        Ok(Context { handle, next: AtomicU32::new(0) })
    }

    /// Records the frame between the last picture and this one. After a reset
    /// it is this picture.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let api = api()?;
        let slot = self.next.fetch_add(1, Relaxed) % SLOTS;
        let inputs = FrameInputs {
            size: size_of::<FrameInputs>() as u32,
            depth: Texture::of(f.depth, READ),
            vectors: Texture::of(f.vectors, READ),
            hudless: Texture::NONE,
            ui: Texture::NONE,
            render: f.render,
            vectors_scale: f.vectors_scale,
            clip_to_prev_clip: f.clip_to_prev_clip,
            prev_clip_to_clip: f.prev_clip_to_clip,
            depth_inverted: u32::from(f.depth_inverted),
            reset: u32::from(f.reset),
        };
        // SAFETY: a live context, an open list of ours and textures in the states named.
        let result = unsafe { (api.inputs)(self.handle, raw(list), slot, &inputs) };
        if result != 0 {
            return Err(why(api, self.handle, result));
        }
        let mut outputs = [Texture::NONE; MOST];
        outputs[0] = Texture::of(f.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let generate =
            Generate { size: size_of::<Generate>() as u32, picture: Texture::of(f.picture, READ), outputs, count: 1 };
        let mut interpolated = 0;
        // SAFETY: as above.
        let result = unsafe { (api.generate)(self.handle, raw(list), slot, &generate, &mut interpolated) };
        if result != 0 {
            return Err(why(api, self.handle, result));
        }
        Ok(())
    }
}

fn why(api: &Api, context: *mut c_void, result: i32) -> String {
    // SAFETY: a live context or none, and a terminated string that is the runtime's.
    let said = unsafe {
        let text = (api.last_error)(context);
        if text.is_null() { String::new() } else { std::ffi::CStr::from_ptr(text).to_string_lossy().trim().to_owned() }
    };
    if said.is_empty() { format!("error {result}") } else { said }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MSVC's sizes of the header's structures.
    #[test]
    fn the_layouts_are_the_headers() {
        assert_eq!(size_of::<Texture>(), 16);
        assert_eq!(std::mem::offset_of!(CreateInfo, dlssg), 32);
        assert_eq!(std::mem::offset_of!(CreateInfo, preset), 64);
        assert_eq!(std::mem::offset_of!(CreateInfo, inputs), 108);
        assert_eq!(size_of::<CreateInfo>(), 168);
        assert_eq!(std::mem::offset_of!(FrameInputs, render), 72);
        assert_eq!(size_of::<FrameInputs>(), 224);
        assert_eq!(size_of::<Generate>(), 112);
    }

    #[test]
    fn only_formats_the_runtime_takes_are_given() {
        assert!(fits(DXGI_FORMAT_R10G10B10A2_UNORM) && fits(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert!(!fits(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB) && !fits(DXGI_FORMAT_R11G11B10_FLOAT));
    }
}
