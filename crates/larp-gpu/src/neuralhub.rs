//! Finds the player's NeuralHub, which runs DLSS on Radeon (`ngx_amd.rs`).
//! Shared with the launcher, which offers DLSS there only when it is found.

use std::path::{Path, PathBuf};

/// NeuralHub's own name for the library.
pub(crate) const HOST: &str = "neuralhub_host.dll";

/// `LARP_AMD_DLSS_HOST`, else the newest version NeuralHub installed.
pub(crate) fn find() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LARP_AMD_DLSS_HOST").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path)).filter(|p| p.is_file());
    }
    let local = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty())?;
    newest(&Path::new(&local).join("Danielblnc").join("NeuralHub").join("runtime"))
}

fn newest(runtime: &Path) -> Option<PathBuf> {
    std::fs::read_dir(runtime)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let version = version(entry.file_name().to_str()?)?;
            let host = entry.path().join(HOST);
            host.is_file().then_some((version, host))
        })
        .max()
        .map(|(_, host)| host)
}

/// `v0.10.1` as numbers, so that it is newer than `v0.9.0`.
fn version(name: &str) -> Option<Vec<u32>> {
    let numbers = name.strip_prefix('v')?.split('-').next()?;
    numbers.split('.').map(|n| n.parse().ok()).collect()
}

#[test]
fn the_newest_installed_version_is_used() {
    let runtime = std::env::temp_dir().join(format!("vodka-neuralhub-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&runtime);
    assert_eq!(newest(&runtime), None);
    for (folder, file) in [
        ("v0.9.0", HOST),
        ("v0.10.0", HOST),
        // No library in it, and not a version.
        ("v0.11.0", "readme.txt"),
        ("backup", HOST),
    ] {
        std::fs::create_dir_all(runtime.join(folder)).unwrap();
        std::fs::write(runtime.join(folder).join(file), "").unwrap();
    }
    assert_eq!(newest(&runtime), Some(runtime.join("v0.10.0").join(HOST)));
    std::fs::remove_dir_all(&runtime).unwrap();
}
