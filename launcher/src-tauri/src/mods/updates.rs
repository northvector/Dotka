//! Adapted from @mkipp77-labs, https://git.vodka.build/skuza/vodka/pulls/35.
//! Repository associations belong to this launcher, never to a downloaded mod.
//! Checking requests release metadata only and never changes a mod file.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tauri::{State, async_runtime};

use super::{ModList, list, read_optional, runtime_file};
use crate::{Launcher, Reply, change_mod, config::Config, reply, settings, updater};

mod releases;
const CHANGED: &str = "The local file changed. Review the repository and save the link again.";
const STORAGE: &str = "Could not read or save mod links.";
const REGISTRY: &str = "mod-sources.json";
const MAX_REGISTRY: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    repo: String,
    version: String,
}

type Registry = BTreeMap<PathBuf, Source>;

fn load(base: &Path) -> Result<Registry> {
    match read_optional(&base.join(REGISTRY), MAX_REGISTRY).map_err(|_| anyhow::anyhow!(STORAGE))? {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!(STORAGE)),
        None => Ok(Registry::new()),
    }
}

fn save(base: &Path, records: &Registry) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(records)?;
    ensure!(bytes.len() as u64 <= MAX_REGISTRY, STORAGE);
    settings::atomic_write(&base.join(REGISTRY), &bytes).map_err(|_| anyhow::anyhow!(STORAGE))
}

// Persist the logical path so .off, .disabled and VISE's parked files retain
// their origin. Bind every action to the *physical* path from a fresh scan.
fn managed(list: &ModList) -> BTreeMap<PathBuf, PathBuf> {
    let mut paths = BTreeMap::new();
    for file in &list.mods {
        if !file.conflict && !file.shadowed && !runtime_file(&file.name) {
            paths.insert(file.path.clone(), file.folder.join(&file.name));
        }
    }
    if let Some(vise) = &list.vise {
        for (folder, items) in [
            (&vise.plugins_dir, &vise.plugins),
            (&vise.scripts_dir, &vise.scripts),
        ] {
            for item in items.iter().filter(|f| !f.conflict) {
                paths.insert(item.path.clone(), folder.join(&item.name));
            }
        }
    }
    paths
}

pub fn list_with_sources(base: &Path, config: &Config) -> ModList {
    let mut list = list(config);
    match load(base) {
        Ok(records) => {
            for (path, key) in managed(&list) {
                list.updates.insert(path, records.get(&key).cloned());
            }
        }
        Err(e) => list.warnings.push(format!("{e:#}")),
    }
    list
}

fn link(
    base: &Path,
    config: &Config,
    path: &Path,
    repo: Option<String>,
    version: &str,
) -> Result<()> {
    let key = managed(&list(config)).remove(path).context(CHANGED)?;
    let mut records = load(base)?;
    if let Some(repo) = repo {
        let repo = releases::normalize_repo(&repo)?;
        let version = version.trim();
        ensure!(
            version.len() <= 255 && !version.chars().any(char::is_control),
            "Invalid installed version."
        );
        let source = Source {
            repo,
            version: version.to_owned(),
        };
        records.insert(key, source);
    } else {
        records.remove(&key);
    }
    save(base, &records)
}

#[tauri::command]
pub async fn link_mod(
    state: State<'_, Launcher>,
    config: Config,
    path: PathBuf,
    repo: Option<String>,
    version: String,
) -> Reply<()> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        change_mod(&state, || link(&state.base, &config, &path, repo, &version))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Update {
    source: Source,
    tag: String,
    available: Option<bool>,
}

fn available(source: &Source, tag: &str) -> Option<bool> {
    if source.version == tag {
        return Some(false);
    }
    updater::compare_versions(&source.version, tag).map(|ordering| ordering.is_lt())
}

fn check(base: &Path, config: &Config, path: PathBuf) -> Result<Update> {
    let key = managed(&list(config)).remove(&path).context(CHANGED)?;
    let source = load(base)?.remove(&key).context(CHANGED)?;
    let tag = releases::latest_tag(&source.repo)?;
    let available = available(&source, &tag);
    Ok(Update {
        source,
        tag,
        available,
    })
}

#[tauri::command]
pub async fn check_mod_update(
    state: State<'_, Launcher>,
    config: Config,
    path: PathBuf,
) -> Reply<Update> {
    let base = state.base.clone();
    async_runtime::spawn_blocking(move || reply(check(&base, &config, path)))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
