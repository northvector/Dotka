//! DLSS on Radeon, through the player's own install of NeuralHub
//! (<https://github.com/danielblnc/DLSS-NR-on-AMD>). Its library answers the
//! NGX functions [`crate::dlss`] calls and the ones Streamline makes for
//! frame generation, so both run as they do on NVIDIA.
//!
//! VODKA neither ships nor downloads it: the licence forbids passing it on.
//! It is loaded only where DLSS was chosen before the start, because once
//! resident it also answers the FSR and XeSS upscaler calls of the process.
//! What is chosen later in F10 therefore waits for the next start.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::neuralhub::find;

/// Under [`crate::neuralhub::HOST`] the library waits for NeuralHub's loader
/// and answers nothing, so [`stage`] gives it another name.
const STAGED: &str = "dlss_amd.dll";

/// Where DLSS stands on this card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Not a Radeon that NeuralHub runs DLSS on, or not native Windows.
    NotRadeon,
    NotInstalled,
    /// Installed, but DLSS was not chosen before the start.
    NotLoaded,
    Failed(String),
    Active,
}

struct Loaded {
    module: usize,
    /// It generates frames too. Without that it leaves FSR's alone.
    frames: bool,
}

static LOADED: OnceLock<Result<Loaded, String>> = OnceLock::new();

fn loaded() -> Option<&'static Loaded> {
    LOADED.get()?.as_ref().ok()
}

pub(crate) fn active() -> bool {
    loaded().is_some()
}

/// The module that answers NGX.
pub(crate) fn module() -> Option<usize> {
    loaded().map(|l| l.module)
}

/// It answers frame generation, and would answer FSR's as well.
pub(crate) fn frames() -> bool {
    loaded().is_some_and(|l| l.frames)
}

pub(crate) fn state() -> State {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    if !crate::vendor::radeon_dlss() {
        return State::NotRadeon;
    }
    match LOADED.get() {
        Some(Ok(_)) => State::Active,
        Some(Err(why)) => State::Failed(why.clone()),
        None if *INSTALLED.get_or_init(|| find().is_some()) => State::NotLoaded,
        None => State::NotInstalled,
    }
}

/// Whether DLSS answers on this Radeon in a run with these settings. Preparing shaders loads
/// nothing, so there it is whether the game would load it.
pub(crate) fn answers_at_start() -> bool {
    answers(&state(), crate::dlss::chosen_at_start())
}

fn answers(state: &State, chosen: bool) -> bool {
    match state {
        State::Active => true,
        State::NotLoaded => chosen,
        State::NotRadeon | State::NotInstalled | State::Failed(_) => false,
    }
}

/// Why DLSS does not answer, for the log and the settings menu.
pub(crate) fn missing() -> Option<String> {
    match state() {
        State::Active => None,
        State::NotRadeon => Some("DLSS requires an NVIDIA RTX or Radeon RX 7000 or 9000 adapter".to_owned()),
        State::NotInstalled => Some("DLSS on Radeon needs NeuralHub, a separate download".to_owned()),
        State::NotLoaded => Some("DLSS on Radeon starts with the game, restart to use it".to_owned()),
        State::Failed(why) => Some(format!("DLSS on Radeon could not start: {why}")),
    }
}

/// Loads the library where `wanted`, once, before NGX and Streamline.
/// `frames`: DLSS frame generation is asked for as well.
pub(crate) fn load(wanted: bool, frames: bool) {
    if !wanted || !crate::vendor::radeon_dlss() {
        return;
    }
    let Some(host) = find() else {
        tracing::info!("DLSS on Radeon: asked for, but NeuralHub is not installed; FSR answers instead");
        return;
    };
    let found = LOADED.get_or_init(|| {
        let folder = stage_folder().ok_or("no folder for its files")?;
        let library = stage(&host, &folder, &models(), frames)?;
        let name: Vec<u16> = wide(&library);
        // SAFETY: a terminated absolute path to the player's own library.
        let module = unsafe {
            windows_sys::Win32::System::LibraryLoader::LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                windows_sys::Win32::System::LibraryLoader::LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        if module.is_null() {
            return Err(format!("{} would not load: {}", library.display(), std::io::Error::last_os_error()));
        }
        Ok(Loaded { module: module as usize, frames })
    });
    match found {
        Ok(_) => tracing::info!(host = %host.display(), frames, "DLSS on Radeon: NeuralHub loaded, it answers NGX"),
        Err(why) => tracing::warn!(host = %host.display(), %why, "DLSS on Radeon: not loaded; FSR answers instead"),
    }
}

/// The library writes its log beside itself, so it gets a folder of ours.
fn stage_folder() -> Option<PathBuf> {
    let set = |key| std::env::var_os(key).filter(|p| !p.is_empty()).map(PathBuf::from);
    let cache = set("LARP_CACHE_DIR").or_else(|| Some(set("LOCALAPPDATA")?.join("larp").join("cache")))?;
    std::path::absolute(cache.join("dlss-amd")).ok()
}

/// NVIDIA's models as VODKA has them, each `None` where it is not installed.
fn models() -> [(&'static str, Option<PathBuf>); 3] {
    let dlss = std::env::var_os("LARP_DLSS_PATH").filter(|p| !p.is_empty()).map(PathBuf::from);
    let streamline = crate::streamline::folder();
    [("nvngx_dlss.dll", &dlss), ("nvngx_dlssd.dll", &dlss), ("nvngx_dlssg.dll", &streamline)]
        .map(|(name, folder)| (name, folder.as_ref().map(|f| f.join(name)).filter(|p| p.is_file())))
}

/// Puts the library, its settings and the models in `folder`, where it looks
/// for them. The library's path there.
fn stage(
    host: &Path,
    folder: &Path,
    models: &[(&'static str, Option<PathBuf>)],
    frames: bool,
) -> Result<PathBuf, String> {
    let said = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    std::fs::create_dir_all(folder).map_err(|e| said(folder, e))?;
    let settings = folder.join("neuralhub.ini");
    std::fs::write(&settings, ini(frames)).map_err(|e| said(&settings, e))?;
    for (name, source) in models {
        let to = folder.join(name);
        match source {
            Some(from) => place(from, &to).map_err(|e| said(&to, e))?,
            // One left from an earlier start would still be offered.
            None if to.exists() => std::fs::remove_file(&to).map_err(|e| said(&to, e))?,
            None => {}
        }
    }
    let library = folder.join(STAGED);
    place(host, &library).map_err(|e| said(&library, e))?;
    Ok(library)
}

/// `to` is `from`: a link where the volume allows one, else a copy.
fn place(from: &Path, to: &Path) -> std::io::Result<()> {
    let stamp = |path: &Path| path.metadata().and_then(|m| Ok((m.len(), m.modified()?)));
    let source = stamp(from)?;
    if let Ok(there) = stamp(to) {
        if there == source {
            return Ok(());
        }
        std::fs::remove_file(to)?;
    }
    std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(drop))
}

/// Neural Rendering stays off: [`crate::dlss::nr`] is for RTX cards. Only
/// Streamline is told of an NVIDIA card, so the rest of VODKA is not.
fn ini(frames: bool) -> String {
    let frames = if frames { "DLSS-FG" } else { "Off" };
    format!(
        "; Written by VODKA at every start\n\
         [Upscaling]\nProvider=DLSS-SR\n\n\
         [RayReconstruction]\nProvider=DLSS-RR\n\n\
         [Enhancement]\nProvider=Off\n\n\
         [FrameGeneration]\nProvider={frames}\n\n\
         [Compatibility]\nGpuSpoof=Streamline\n"
    )
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests;
