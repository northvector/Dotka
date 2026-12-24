//! DLSS on Radeon without NVIDIA's core: OpenNeuralRendering's runtimes
//! (<https://github.com/OpenNeuralRendering>, GPL-3.0-or-later), which run the
//! networks of NVIDIA's own files on RDNA 3 and RDNA 4. OpenSR upscales, OpenRR
//! is Ray Reconstruction ([`ngx`]) and OpenFG generates frames ([`fg`]).
//!
//! The launcher downloads them as one package, so there is nothing to set up.
//! Unlike NeuralHub ([`crate::ngx_amd`]) they answer no calls but ours: FSR and
//! XeSS go on working beside them.
//!
//! The runtimes read `nvngx_dlss.dll`, `nvngx_dlssd.dll` and `nvngx_dlssg.dll`
//! for their weights and never load them.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(crate) mod fg;
pub(crate) mod ngx;

const SR: &str = "OpenSrRuntime.dll";
const RR: &str = "OpenNrRrRuntime.dll";
const FG: &str = "OpenFgRuntime.dll";

/// The package's folder, if the upscaler is in it: `LARP_OPENNR_PATH`, else
/// `opennr` beside the program.
pub(crate) fn folder() -> Option<PathBuf> {
    let folder = match std::env::var_os("LARP_OPENNR_PATH").filter(|p| !p.is_empty()) {
        Some(set) => PathBuf::from(set),
        None => std::env::current_exe().ok()?.with_file_name("opennr"),
    };
    std::path::absolute(folder).ok().filter(|f| f.join(SR).is_file())
}

/// A file of NVIDIA's in the folder `LARP_DLSS_PATH` names, or Streamline's.
fn model(name: &str) -> Option<PathBuf> {
    let dlss = std::env::var_os("LARP_DLSS_PATH").filter(|p| !p.is_empty()).map(PathBuf::from);
    [dlss, crate::streamline::folder()]
        .into_iter()
        .flatten()
        .filter_map(|folder| std::path::absolute(folder.join(name)).ok())
        .find(|path| path.is_file())
}

/// Where the runtimes keep converted weights, built kernels and their logs.
fn cache() -> Result<PathBuf, String> {
    let set = |key| std::env::var_os(key).filter(|p| !p.is_empty()).map(PathBuf::from);
    let cache = set("LARP_CACHE_DIR")
        .or_else(|| Some(set("LOCALAPPDATA")?.join("larp").join("cache")))
        .ok_or("no folder for its files")?;
    let folder = std::path::absolute(cache.join("opennr")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(folder)
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Loads one of the runtimes from the package, for the rest of the run.
fn library(name: &str) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let path = folder().ok_or("it is not installed")?.join(name);
    let terminated = wide(&path);
    // SAFETY: a terminated absolute path into the package.
    let module = unsafe { LoadLibraryExW(terminated.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!("{} would not load: {}", path.display(), std::io::Error::last_os_error()));
    }
    Ok(module as usize)
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
        .map(|f| f as usize)
        .ok_or_else(|| format!("it has no {}", name.to_string_lossy()))
}

/// The text a runtime wrote into `buffer`.
fn text(buffer: &[u8]) -> String {
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).trim().to_owned()
}

static UPSCALER: OnceLock<Result<(), String>> = OnceLock::new();

/// Loads the upscaler, once. The others load when they are first asked for.
pub(crate) fn load() -> Result<(), String> {
    UPSCALER.get_or_init(|| ngx::sr().map(drop)).clone()
}

/// What [`load`] found; None before it.
pub(crate) fn loaded() -> Option<&'static Result<(), String>> {
    UPSCALER.get()
}

/// These runtimes answer DLSS in this run.
pub(crate) fn active() -> bool {
    matches!(loaded(), Some(Ok(())))
}

/// The feature behind `handle`, one of [`crate::dlss`]'s that is still held, is Ray Reconstruction
/// whose kernels are being built. Super Resolution answers until then.
pub(crate) fn building(handle: usize) -> bool {
    active() && ngx::building(handle)
}

/// `list` keeps what Ray Reconstruction recorded on it until the card is done with it.
pub(crate) fn hold_recorded(list: &crate::host::HostList) {
    for recording in ngx::recorded() {
        list.hold(Box::new(recording));
    }
}

/// `ID3D12Device::GetAdapterLuid` as the runtimes take it.
fn luid(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> windows::Win32::Foundation::LUID {
    // SAFETY: a live device.
    unsafe { device.GetAdapterLuid() }
}

fn raw(of: &impl windows::core::Interface) -> *mut c_void {
    of.as_raw()
}

#[cfg(test)]
mod tests;
