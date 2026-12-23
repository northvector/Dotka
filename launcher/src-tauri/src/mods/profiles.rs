//! The active profile lives in the actual loader folders and native launch flag.
//! Based on @Skila's https://git.vodka.build/skuza/vodka/pulls/48.
//! Keep inactive selections outside the config that older launchers rewrite.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Profiles {
    active: String,
    saved: BTreeMap<String, Selection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Recovery>,
    // The active profile can still own choices for an unselected runner or extra folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detached: Option<Selection>,
}

impl Default for Profiles {
    fn default() -> Self {
        Self {
            active: "Default".into(),
            saved: BTreeMap::new(),
            pending: None,
            detached: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Selection {
    native_off: bool,
    // A folder is a namespace. A newly installed mod belongs to the active
    // profile only. Unknown folders (e.g. a new runner) keep their own state.
    folders: BTreeMap<PathBuf, BTreeSet<String>>,
    vise: BTreeMap<PathBuf, bool>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub(crate) enum Action {
    Create(String),
    Select(String),
    Rename(String),
    Delete,
    Restore,
}

type Moves = Vec<(PathBuf, PathBuf)>;
const FILE: &str = "mod-profiles.json";
const LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Recovery {
    outgoing: Selection,
    destinations: BTreeSet<PathBuf>,
}

// Only names and recovery status cross IPC. Paths never enter shareable profiles.
#[derive(Serialize)]
pub(crate) struct Summary {
    pub(super) active: String,
    saved: Vec<String>,
    pending: bool,
}

pub(crate) fn summary(base: &Path) -> Result<Summary> {
    let profiles = load(base)?;
    Ok(Summary {
        active: profiles.active,
        saved: profiles.saved.into_keys().collect(),
        pending: profiles.pending.is_some(),
    })
}

fn load(base: &Path) -> Result<Profiles> {
    let Some(bytes) = read_optional(&base.join(FILE), LIMIT)? else {
        return Ok(Profiles::default());
    };
    let profiles: Profiles = serde_json::from_slice(&bytes)?;
    let mut names = HashSet::new();
    for name in profiles.saved.keys().chain([&profiles.active]) {
        crate::profiles::valid_name(name)?;
        ensure!(
            name.trim() == name && names.insert(name.to_lowercase()),
            "profile-name"
        );
    }
    ensure!(
        profiles.active == "Default" || profiles.saved.contains_key("Default"),
        "profile-missing"
    );
    Ok(profiles)
}

fn store(base: &Path, profiles: &Profiles) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(profiles)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Could not save the profile.");
    crate::settings::atomic_write(&base.join(FILE), &bytes)
}

// Only build paths from the live, validated scan. Saved paths are lookup keys
// and never authorize a file operation.
// None means a fresh profile with every switch off.
fn plan(config: &Config, target: Option<&Selection>) -> Result<(Selection, Moves)> {
    let list = list(config);
    ensure!(list.warnings.is_empty(), "{}", list.warnings.join("\n"));
    let mut current = Selection {
        native_off: config.launch.disable_native_mods,
        folders: BTreeMap::new(),
        vise: BTreeMap::new(),
    };
    let mut moves = Vec::new();
    if let Some(vise) = &list.vise {
        let enabled = match target {
            None => false,
            Some(saved) => saved.vise.get(&vise.dir).copied().unwrap_or(vise.enabled),
        };
        if enabled != vise.enabled {
            moves.push((
                proxy(&vise.dir)?,
                vise.dir.join(if enabled { PROXY } else { PROXY_OFF }),
            ));
        }
        current.vise.insert(vise.dir.clone(), vise.enabled);
    }
    let mut folder = |dir: &Path, entries: &[ViseItem], native: bool| -> Result<()> {
        let empty = BTreeSet::new();
        let saved = match target {
            None => Some(&empty),
            Some(profile) => profile.folders.get(dir),
        };
        let active = current.folders.entry(dir.to_owned()).or_default();
        for entry in entries {
            ensure!(!entry.conflict, "File conflict: {}", entry.path.display());
            let key = entry.name.to_lowercase();
            if entry.enabled {
                active.insert(key.clone());
            }
            let Some(saved) = saved else { continue };
            let enable = saved.contains(&key);
            if enable == entry.enabled {
                continue;
            }
            let dest = if enable {
                dir.join(&entry.name)
            } else if native {
                dir.join(format!("{}.disabled", entry.name))
            } else {
                dir.join(".disabled").join(&entry.name)
            };
            moves.push((entry.path.clone(), dest));
        }
        Ok(())
    };
    for dir in list.folders {
        folder(&dir.path, &scan(&dir.path, None)?, true)?;
    }
    if let Some(vise) = list.vise {
        folder(&vise.plugins_dir, &vise.plugins, false)?;
        folder(&vise.scripts_dir, &vise.scripts, false)?;
    }
    Ok((current, moves))
}

#[derive(Debug)]
struct RollbackFailed(String);

impl std::fmt::Display for RollbackFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rollback failed: {}", self.0)
    }
}

impl std::error::Error for RollbackFailed {}

fn apply(moves: &Moves, save: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut applied = 0;
    let result = (|| {
        for (from, to) in moves {
            if let Some(parent) = to.parent().filter(|p| p.ends_with(".disabled")) {
                create_dir(parent)?;
            }
            move_file(from, to)?;
            applied += 1;
        }
        save()
    })();
    if let Err(error) = result {
        let mut failures = Vec::new();
        for (from, to) in moves[..applied].iter().rev() {
            if let Err(e) = move_file(to, from) {
                failures.push(format!("{e:#}"));
            }
        }
        if !failures.is_empty() {
            return Err(error.context(RollbackFailed(failures.join("; "))));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn edit(base: &Path, config: Config, action: Action) -> Result<Config> {
    let active = summary(base)?.active;
    edit_checked(base, config, action, &active)
}

pub(crate) fn edit_checked(
    base: &Path,
    mut config: Config,
    action: Action,
    active: &str,
) -> Result<Config> {
    let mut previous = load(base)?;
    ensure!(previous.active == active, "profile-missing");
    let before = config.launch.disable_native_mods;
    if let Some(recovery) = previous.pending.take() {
        ensure!(matches!(action, Action::Restore), "profile-recovery");
        // A journal can only narrow a fresh plan. Never rename a path from disk
        // directly, or touch new files installed since the interrupted switch.
        let (live, mut changes) = plan(&config, Some(&recovery.outgoing))?;
        // New folders have no recorded moves. If an original folder is missing,
        // keep the journal and tell the player what to reconnect before retrying.
        for dir in recovery.outgoing.vise.keys() {
            ensure!(
                live.vise.contains_key(dir),
                "Restore the original VISE installation in {} and try again.",
                dir.display()
            );
        }
        for dir in recovery.outgoing.folders.keys() {
            ensure!(
                live.folders.contains_key(dir),
                "Restore the original mod folder selection for {} and try again.",
                dir.display()
            );
        }
        changes.retain(|(from, _)| recovery.destinations.contains(from));
        config.launch.disable_native_mods = recovery.outgoing.native_off;
        // Leave the journal in place on any failure, including another interruption.
        apply(&changes, || {
            config.save(base)?;
            if let Err(error) = store(base, &previous) {
                config.launch.disable_native_mods = before;
                config.save(base)?;
                return Err(error);
            }
            Ok(())
        })?;
        return Ok(config);
    }
    ensure!(!matches!(action, Action::Restore), "profile-missing");
    let mut profiles = previous.clone();
    let outgoing;
    let moves;
    let incoming;
    let deleting = matches!(action, Action::Delete);
    let creating = matches!(action, Action::Create(_));
    match action {
        Action::Create(name) | Action::Rename(name) => {
            let name = name.trim();
            crate::profiles::valid_name(name)?;
            ensure!(creating || profiles.active != "Default", "profile-name");
            let key = name.to_lowercase();
            ensure!(
                key != "default"
                    && (!creating || profiles.active.to_lowercase() != key)
                    && !profiles.saved.keys().any(|n| n.to_lowercase() == key),
                "profile-duplicate"
            );
            if !creating {
                profiles.active = name.to_owned();
                store(base, &profiles)?;
                return Ok(config);
            }
            (outgoing, moves) = plan(&config, None)?;
            config.launch.disable_native_mods = true;
            incoming = None;
            profiles.active = name.to_owned();
        }
        action => {
            let name = match action {
                Action::Select(name) => name,
                _ => "Default".to_owned(),
            };
            let target = profiles.saved.remove(&name).context("profile-missing")?;
            (outgoing, moves) = plan(&config, Some(&target))?;
            profiles.active = name;
            config.launch.disable_native_mods = target.native_off;
            incoming = Some(target);
        }
    }
    if !deleting {
        let mut saved = outgoing.clone();
        if let Some(detached) = profiles.detached.take() {
            for (dir, files) in detached.folders {
                saved.folders.entry(dir).or_insert(files);
            }
            for (dir, enabled) in detached.vise {
                saved.vise.entry(dir).or_insert(enabled);
            }
        }
        profiles.saved.insert(previous.active.clone(), saved);
    }
    profiles.detached = incoming.and_then(|mut selected| {
        selected
            .folders
            .retain(|dir, _| !outgoing.folders.contains_key(dir));
        selected
            .vise
            .retain(|dir, _| !outgoing.vise.contains_key(dir));
        (!selected.folders.is_empty() || !selected.vise.is_empty()).then_some(selected)
    });
    // Atomically record the old state before the first rename. The final
    // replacement commits the switch and removes the journal in one write.
    previous.pending = Some(Recovery {
        outgoing,
        destinations: moves.iter().map(|(_, to)| to.clone()).collect(),
    });
    store(base, &previous)?;
    let mut config_changed = false;
    let result = apply(&moves, || {
        config.save(base)?;
        config_changed = true;
        store(base, &profiles)
    });
    if let Err(error) = result {
        if config_changed {
            config.launch.disable_native_mods = before;
            config.save(base)?;
        }
        if !error.is::<RollbackFailed>() {
            previous.pending = None;
            store(base, &previous)?;
        }
        return Err(error);
    }
    Ok(config)
}

#[test]
fn failed_move_or_config_write_rolls_back_in_reverse_order() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let moves = vec![
        (dir.join("one.asi.off"), dir.join("one.asi")),
        (dir.join("two.dll"), dir.join("two.dll.disabled")),
    ];
    for (from, _) in &moves {
        fs::write(from, b"live")?;
    }
    fs::write(&moves[1].1, b"other")?;
    assert!(apply(&moves, || panic!("unexpected save")).is_err());
    assert_eq!(fs::read(&moves[1].1)?, b"other");
    fs::remove_file(&moves[1].1)?;
    assert!(apply(&moves, || bail!("disk full")).is_err());
    for (from, to) in moves {
        assert_eq!(fs::read(from)?, b"live");
        assert!(!to.exists());
    }
    Ok(())
}

#[test]
fn interrupted_switch_requires_explicit_recovery_after_first_or_last_move() -> Result<()> {
    for count in [1, 2] {
        let temp = tempfile::tempdir()?;
        let base = temp.path();
        let mut config = Config::default();
        let dir = base.join("mods");
        config.paths.mods_dir = dir.clone();
        fs::create_dir(&dir)?;
        for file in ["one.dll", "two.asi"] {
            fs::write(dir.join(file), b"live")?;
        }
        let (outgoing, moves) = plan(&config, None)?;
        assert_eq!(moves.len(), 2);
        store(
            base,
            &Profiles {
                pending: Some(Recovery {
                    outgoing,
                    destinations: moves.iter().map(|(_, to)| to.clone()).collect(),
                }),
                ..Default::default()
            },
        )?;
        for (from, to) in moves.iter().take(count) {
            move_file(from, to)?;
        }
        config.launch.disable_native_mods = true;
        config.save(base)?;
        fs::write(dir.join("new.dll"), b"later")?;
        assert!(edit(base, config.clone(), Action::Create("New".into())).is_err());
        assert!(summary(base)?.pending);

        let runner = base.join("runner");
        let other = runner.join("mods");
        fs::create_dir_all(&other)?;
        fs::write(other.join("one.dll"), b"other")?;
        let mut changed = config.clone();
        changed.paths.mods_dir = other.clone();
        let journal = fs::read(base.join(FILE))?;
        let error = edit(base, changed, Action::Restore).unwrap_err();
        assert!(error.to_string().contains(dir.to_str().unwrap()));
        assert_eq!(fs::read(base.join(FILE))?, journal);

        // A newly selected core adds its own folder to the original selection.
        if count == 2 {
            config.paths.larp_exe = runner.join("vodka.exe");
            fs::write(&config.paths.larp_exe, [])?;
        }
        let restored = edit(base, config, Action::Restore)?;
        assert_eq!(fs::read(other.join("one.dll"))?, b"other");
        assert!(!restored.launch.disable_native_mods);
        assert!(!summary(base)?.pending);
        for (from, _) in moves {
            assert_eq!(fs::read(from)?, b"live");
        }
        assert_eq!(fs::read(dir.join("new.dll"))?, b"later");
    }
    Ok(())
}

#[test]
fn failed_reverse_move_preserves_both_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let from = temp.path().join("one.dll");
    let to = from.with_extension("dll.disabled");
    fs::write(&from, b"live")?;
    let error = apply(&vec![(from.clone(), to.clone())], || {
        fs::write(&from, b"other")?;
        bail!("failed save")
    })
    .unwrap_err();
    assert!(error.is::<RollbackFailed>());
    assert_eq!(fs::read(from)?, b"other");
    assert_eq!(fs::read(to)?, b"live");
    Ok(())
}

#[test]
fn invalid_sidecar_is_never_reset_by_an_edit() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join(FILE);
    for data in [
        r#"{"active":"Lost","saved":{}}"#,
        r#"{"active":"Default","saved":{"default":{"native_off":true,"folders":{},"vise":{}}}}"#,
        "{",
    ] {
        fs::write(&path, data)?;
        assert!(edit(temp.path(), Config::default(), Action::Create("New".into())).is_err());
        assert_eq!(fs::read_to_string(&path)?, data);
    }
    Ok(())
}

#[test]
fn changing_extra_folders_preserves_detached_choices_and_leaves_unknown_files_alone() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let base = temp.path();
    let first = base.join("first");
    let second = base.join("second");
    for dir in [&first, &second] {
        fs::create_dir(dir)?;
        fs::write(dir.join("same.dll"), b"original")?;
    }
    let mut config = Config::default();
    config.paths.mods_dir = first.clone();
    let mut config = edit(base, config, Action::Create("Other".into()))?;
    assert!(!first.join("same.dll").exists());
    config.paths.mods_dir = second.clone();
    let config = edit(base, config, Action::Select("Default".into()))?;
    assert!(second.join("same.dll").exists());
    let mut config = edit(base, config, Action::Select("Other".into()))?;
    config.paths.mods_dir = first.clone();
    edit(base, config, Action::Select("Default".into()))?;
    assert!(first.join("same.dll").exists() && second.join("same.dll").exists());
    Ok(())
}

#[test]
fn failed_config_save_preserves_previous_sidecar_and_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path();
    let mut config = Config::default();
    config.paths.mods_dir = base.join("mods");
    fs::create_dir(&config.paths.mods_dir)?;
    let path = config.paths.mods_dir.join("one.asi");
    fs::write(&path, b"live")?;
    store(base, &Profiles::default())?;
    let before = fs::read(base.join(FILE))?;
    fs::create_dir(base.join("launcher-config.json"))?;
    assert!(edit(base, config, Action::Create("Other".into())).is_err());
    assert_eq!(before, fs::read(base.join(FILE))?);
    assert_eq!(fs::read(path)?, b"live");
    Ok(())
}
