//! Experimental MFG-Unlocker standalone host. Configuration follows upstream
//! dashdogy/MFG-Unlocker v1.7.3 (patcher.cpp and unified_control_paths.h).
//! The external host owns generation and presentation; never stack native FG.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STATUS_LIMIT: u64 = 128 * 1024;
const STARTUP_WAIT: Duration = Duration::from_secs(5);
static REQUEST: AtomicU32 = AtomicU32::new(0);
static RESIDENT: AtomicBool = AtomicBool::new(false);
static SESSION: OnceLock<Result<Session, String>> = OnceLock::new();

struct Session {
    status_path: PathBuf,
    sample: Mutex<(Instant, Option<Report>)>,
}

#[derive(Clone, Debug)]
struct Report {
    generating: bool,
    frames: u32,
    state: String,
    reason: String,
}

fn seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn unlocker_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("LARP_MFG_UNLOCKER").filter(|p| !p.is_empty()) {
        return std::path::absolute(path).map_err(|e| e.to_string());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe.parent().ok_or("no executable directory")?.join("mfg/MFGUnlocker.dll"))
}

/// A read-only availability check. It neither latches settings nor loads code.
pub fn installed() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| unlocker_path().is_ok_and(|p| p.is_file())
        && crate::xefg::resolve_xess_dir().is_ok_and(|p| {
            p.join("libxess_fg.dll").is_file() && p.join("libxell.dll").is_file()
        }))
}

/// Latched only by `prepare`, after startup settings have been applied.
pub fn requested() -> bool {
    REQUEST.load(Relaxed) > 0
}

/// Residency, including a DLL whose worker did not report readiness in time.
/// Hooks may already exist in that case, so competing generators stay disabled.
pub fn loaded() -> bool {
    RESIDENT.load(Relaxed)
}

/// It was asked for at the start and could not be brought up.
pub fn failed() -> bool {
    SESSION.get().is_some_and(Result::is_err)
}

pub fn reserved_generated_each() -> u32 {
    if loaded() { REQUEST.load(Relaxed).saturating_sub(1) } else { 0 }
}

fn configuration(multiplier: u32) -> serde_json::Value {
    serde_json::json!({
        "xemfgStandalone": 1,
        "xemfgFrames": multiplier,
        "xemfgStreamline": 2,
        "xemfgDynamic": 0,
        "xemfgBlockHudless": false,
    })
}

// Copy into an immutable, content-addressed runtime folder: never rewrite the
// installation, a loaded DLL, or the user's RTXMFG-Universal.json. Read the source
// once, hash those bytes, and verify every cache hit before loading it.
fn stage(root: &Path, files: &[(PathBuf, Vec<u8>)]) -> Result<PathBuf, String> {
    let mut hash = blake3::Hasher::new();
    for (name, bytes) in files {
        hash.update(name.to_string_lossy().as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    let directory = root.join(hash.finalize().to_hex().as_str());
    fs::create_dir_all(&directory).map_err(|e| format!("runtime cache: {e}"))?;
    for (name, bytes) in files {
        let target = directory.join(name);
        if !target.exists() {
            fs::create_dir_all(target.parent().ok_or("runtime filename has no parent")?)
                .map_err(|e| e.to_string())?;
            // A sibling temporary file is fully written before publishing. On
            // Windows rename refuses an existing destination; another process
            // may win that race, in which case verification below is sufficient.
            let temporary = target.with_extension(format!("{}.tmp", std::process::id()));
            fs::write(&temporary, bytes).map_err(|e| format!("runtime staging: {e}"))?;
            if let Err(error) = fs::rename(&temporary, &target) {
                let _ = fs::remove_file(&temporary);
                if !target.exists() { return Err(format!("runtime publish: {error}")); }
            }
        }
        if fs::read(&target).map_err(|e| e.to_string())? != *bytes {
            return Err("cached XeMFG runtime differs from its source; refusing to load it".into());
        }
    }
    Ok(directory)
}

fn read_report(path: &Path, pid: u32, wanted: u32, now: u64) -> Option<Report> {
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > STATUS_LIMIT { return None; }
    let mut bytes = Vec::new();
    file.take(STATUS_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > STATUS_LIMIT { return None; }
    parse_report(&bytes, pid, wanted, now)
}

fn parse_report(bytes: &[u8], pid: u32, wanted: u32, now: u64) -> Option<Report> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    // v1.7.3's schema. The status path is unique to this process launch; PID and
    // heartbeat reject stale/foreign reports, even after a worker stops updating.
    let heartbeat = value.get("heartbeat")?.as_u64()?;
    if value.get("version")?.as_u64()? != 41
        || value.get("pid")?.as_u64()? != u64::from(pid)
        || heartbeat > now.saturating_add(1) || now.saturating_sub(heartbeat) > 5
        || value.get("loaderCoreImported")?.as_bool()? != true
        || value.get("xemfgStandalone")?.as_bool()? != true
        || value.get("xemfgSavedFrames")?.as_u64()? != u64::from(wanted)
        || value.get("xemfgApi")?.as_str()? != "d3d12"
    { return None; }
    let frames = u32::try_from(value.get("xemfgFrames")?.as_u64()?).ok()?;
    let generating = value.get("xemfgGenerating")?.as_bool()?;
    if frames > 6 || (generating && !(2..=6).contains(&frames)) { return None; }
    Some(Report {
        frames, generating,
        state: value.get("xemfgState")?.as_str()?.chars().take(128).collect(),
        reason: value.get("xemfgReason")?.as_str()?.chars().take(256).collect(),
    })
}

fn start(multiplier: u32) -> Result<Session, String> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let source = unlocker_path()?;
    let xess = crate::xefg::resolve_xess_dir()?;
    let mut files = Vec::new();
    for (path, name) in [
        (source.clone(), PathBuf::from("MFGUnlocker.dll")),
        (xess.join("libxess_fg.dll"), PathBuf::from("RTXMFG-XeSS/libxess_fg.dll")),
        (xess.join("libxell.dll"), PathBuf::from("RTXMFG-XeSS/libxell.dll")),
    ] {
        let bytes = fs::read(&path).map_err(|e| format!("required XeMFG runtime {}: {e}", path.display()))?;
        files.push((name, bytes));
    }
    // Some upstream packages split the loader and core. Keep the companion with
    // its loader when supplied; the project's pinned package is a single DLL.
    let core = source.with_file_name("RTXMFGCore.dll");
    if core.is_file() {
        files.push((PathBuf::from("RTXMFGCore.dll"), fs::read(core).map_err(|e| e.to_string())?));
    }
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
        .join("VODKA/xemfg/runtimes");
    let runtime = stage(&root, &files)?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let run = std::env::temp_dir().join(format!("vodka-xemfg-{}-{nonce}", std::process::id()));
    fs::create_dir(&run).map_err(|e| format!("XeMFG session: {e}"))?;
    let config = run.join("control.json");
    let status_path = run.join("status.json");
    fs::write(&config, serde_json::to_vec_pretty(&configuration(multiplier)).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    // SAFETY: Windows environment mutation is thread-safe. This is called once,
    // before loading the external host and before gameplay device creation.
    unsafe {
        std::env::set_var("RTX_MFG_CONFIG_PATH", &config);
        std::env::set_var("RTX_MFG_STATUS_PATH", &status_path);
    }
    let wide: Vec<u16> = runtime.join("MFGUnlocker.dll").as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // SAFETY: absolute terminated path; dependencies resolve in the staged folder.
    // Retain the module for process lifetime because its worker installs hooks.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() { return Err(format!("could not load MFG-Unlocker: {}", std::io::Error::last_os_error())); }
    RESIDENT.store(true, Relaxed);
    let began = Instant::now();
    while began.elapsed() < STARTUP_WAIT {
        if let Some(report) = read_report(&status_path, std::process::id(), multiplier, seconds()) {
            return Ok(Session { status_path, sample: Mutex::new((Instant::now(), Some(report))) });
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err("MFG-Unlocker did not confirm the standalone configuration within 5 seconds; restart required".into())
}

/// Called once at gameplay startup, after settings, before device/factory setup.
pub fn prepare() {
    let multiplier = crate::dlssfg::asked_xemfg_multiplier();
    // `LARP_XESS_FG` names Intel's own swap chain, which cannot share a run with this.
    if !(2..=6).contains(&multiplier) || crate::xefg::on() { return; }
    let result = SESSION.get_or_init(|| {
        REQUEST.store(multiplier, Relaxed);
        start(multiplier)
    });
    match result {
        Ok(_) => tracing::info!(multiplier, "Experimental XeMFG standalone configured; waiting for rendered frames"),
        Err(reason) => tracing::warn!(reason, "Experimental XeMFG unavailable; native generators remain off"),
    }
}

fn report() -> Option<Report> {
    let session = SESSION.get()?.as_ref().ok()?;
    let mut sample = session.sample.lock().ok()?;
    if sample.0.elapsed() >= Duration::from_secs(1) {
        *sample = (Instant::now(), read_report(&session.status_path, std::process::id(), REQUEST.load(Relaxed), seconds()));
    }
    sample.1.clone()
}

pub fn observed_multiplier() -> Option<u32> {
    report().filter(|r| r.generating).map(|r| r.frames)
}

pub fn status() -> String {
    if !requested() { return String::new(); }
    if let Some(Err(reason)) = SESSION.get() { return format!("Experimental XeMFG: {reason}."); }
    match report() {
        Some(r) if r.generating => format!("Experimental XeMFG: {}x generating (restart to change).", r.frames),
        Some(r) => format!("Experimental XeMFG: {}{}; waiting for generated frames.", r.state,
            if r.reason.is_empty() { String::new() } else { format!(" ({})", r.reason) }),
        None => "Experimental XeMFG: no current runtime status; generation is unconfirmed.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::json!({"version":41,"pid":42,"heartbeat":100,"loaderCoreImported":true,
            "xemfgStandalone":true,"xemfgSavedFrames":6,"xemfgApi":"d3d12","xemfgFrames":6,
            "xemfgGenerating":true,"xemfgState":"active","xemfgReason":""})
    }

    #[test]
    fn xemfg_reports_require_current_process_and_configuration() {
        let parse = |v: &serde_json::Value| parse_report(&serde_json::to_vec(v).unwrap(), 42, 6, 100);
        assert_eq!(parse(&fixture()).unwrap().frames, 6);
        for (key, value) in [("pid", 43), ("heartbeat", 94), ("heartbeat", 102),
            ("version", 40), ("xemfgSavedFrames", 4), ("xemfgFrames", 7), ("xemfgFrames", 1)] {
            let mut v = fixture(); v[key] = value.into();
            assert!(parse(&v).is_none(), "{key}={value}");
        }
        assert!(parse_report(b"{", 42, 6, 100).is_none());
        let mut refused = fixture();
        refused["xemfgGenerating"] = false.into();
        refused["xemfgFrames"] = 0.into();
        refused["xemfgReason"] = "runtime_missing_libxell".into();
        let report = parse(&refused).unwrap();
        assert!(!report.generating);
        assert_eq!(report.reason, "runtime_missing_libxell");
    }

    #[test]
    fn xemfg_configuration_uses_upstream_numeric_switches() {
        for multiplier in 2..=6 {
            let value = configuration(multiplier);
            assert_eq!(value["xemfgStandalone"].as_u64(), Some(1));
            assert_eq!(value["xemfgStreamline"].as_u64(), Some(2));
            assert_eq!(value["xemfgFrames"].as_u64(), Some(u64::from(multiplier)));
            assert_eq!(value["xemfgDynamic"].as_u64(), Some(0));
        }
    }
}
