//! Local launcher statistics. Never part of Config, profiles or process diagnostics.
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::ExitStatus,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{Launcher, Reply, begin_operation, process::Kind, reply, settings};

const FILE: &str = "playtime.json";
const VERSION: u64 = 1;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    version: u64,
    total_seconds: u64,
    last_session_seconds: u64,
}

impl Record {
    fn empty() -> Self {
        Self { version: VERSION, total_seconds: 0, last_session_seconds: 0 }
    }

    fn save(&self, path: &Path) -> Result<()> {
        settings::atomic_write(path, &serde_json::to_vec(self)?)
    }
}

// Only the reserved runner or an exclusive reset may quarantine malformed data.
// A read failure (e.g. a sharing violation) is never evidence of corruption.
fn load(path: &Path, recover: bool) -> Result<Option<Record>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Some(Record::empty())),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Ok(None);
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        // Check the version before trying to interpret a potentially different schema.
        if value["version"].as_u64().is_some_and(|v| v > VERSION) {
            return Ok(None);
        }
        if let Ok(record) = serde_json::from_value::<Record>(value)
            && record.version == VERSION
            && record.last_session_seconds <= record.total_seconds
        {
            return Ok(Some(record));
        }
    }
    if !recover {
        return Ok(None);
    }
    fs::rename(path, path.with_extension("json.bad"))?;
    Ok(Some(Record::empty()))
}

#[tauri::command]
pub(crate) fn playtime_seconds(state: State<'_, Launcher>) -> Option<u64> {
    load(&state.base.join(FILE), false).ok().flatten().map(|r| r.total_seconds)
}

fn reset(path: &Path) -> Result<()> {
    ensure!(load(path, true)?.is_some(), "Unsupported playtime file");
    Record::empty().save(path)
}

#[tauri::command]
pub(crate) fn reset_playtime(state: State<'_, Launcher>) -> Reply<()> {
    // Serialize with launch reservation, including quick play from a shortcut.
    let (_operation, _settings) = begin_operation(&state, "Launcher busy")?;
    if state.runner.busy() {
        return Err("Launcher busy".into());
    }
    reply(reset(&state.base.join(FILE)))
}

pub(crate) struct Session {
    path: PathBuf,
    initial: u64,
    last: Option<Instant>,
    elapsed: Duration,
    next_save: u64,
}

impl Session {
    pub(crate) fn start(base: &Path, kind: Kind, wrapped: bool, now: Instant) -> Option<Self> {
        if kind != Kind::Play {
            return None;
        }
        let path = base.join(FILE);
        let initial = load(&path, true).ok()??.total_seconds;
        Some(Self {
            path,
            initial,
            last: (!wrapped).then_some(now),
            elapsed: Duration::ZERO,
            next_save: 60,
        })
    }

    pub(crate) fn guest_started(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// Returns true only after a successful checkpoint. A failed write is
    /// retried with the full elapsed time next minute or on the final poll.
    pub(crate) fn observe(&mut self, now: Instant, poll: &Result<Option<ExitStatus>>) -> bool {
        let Some(previous) = self.last else { return false };
        let finished = !matches!(poll, Ok(None));
        self.last = (!finished).then_some(now);
        let step = now.saturating_duration_since(previous);
        if step <= Duration::from_secs(30) {
            self.elapsed += step;
        }
        let seconds = self.elapsed.as_secs();
        if !finished && seconds < self.next_save {
            return false;
        }
        self.next_save = seconds + 60;
        Record {
            version: VERSION,
            total_seconds: self.initial.saturating_add(seconds),
            last_session_seconds: seconds,
        }
        .save(&self.path)
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(base: &Path) -> Record {
        load(&base.join(FILE), false).unwrap().unwrap()
    }

    #[test]
    fn checkpoint_survives_launcher_loss_and_exit_adds_only_the_remainder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut session = Session::start(base, Kind::Play, false, start).unwrap();
        for ms in [29500, 59000, 59999] {
            assert!(!session.observe(at(ms), &Ok(None)));
        }
        assert!(!base.join(FILE).exists());
        assert!(session.observe(at(60000), &Ok(None)));
        assert_eq!(record(base).total_seconds, 60);
        assert!(session.observe(at(65500), &Ok(Some(ExitStatus::default()))));
        assert_eq!(record(base).total_seconds, 65);

        let mut second = Session::start(base, Kind::Play, false, start).unwrap();
        for seconds in [30, 60, 85] {
            second.observe(start + Duration::from_secs(seconds), &Ok(None));
        }
        drop(second); // Simulate losing the launcher before the final poll.
        let saved = record(base);
        assert_eq!((saved.total_seconds, saved.last_session_seconds), (125, 60));
        assert!(!base.join("launcher-config.json").exists());
    }

    #[test]
    fn wrapped_setup_and_sleep_are_excluded_even_when_the_game_crashes() {
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        #[cfg(target_os = "linux")]
        use std::os::unix::process::ExitStatusExt;

        let temp = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut session = Session::start(temp.path(), Kind::Play, true, start).unwrap();
        assert!(!session.observe(at(20), &Ok(None)));
        session.guest_started(at(25));
        session.observe(at(35), &Ok(None));
        session.observe(at(7235), &Ok(None));
        assert!(session.observe(at(7242), &Ok(Some(ExitStatus::from_raw(256)))));
        assert_eq!(record(temp.path()).total_seconds, 17);
    }

    #[test]
    fn stop_and_wait_errors_flush_before_log_drain() {
        let temp = tempfile::tempdir().unwrap();
        let start = Instant::now();
        for terminal in [Ok(Some(ExitStatus::default())), Err(anyhow::anyhow!("wait failed"))] {
            let mut session = Session::start(temp.path(), Kind::Play, false, start).unwrap();
            assert!(session.observe(start + Duration::from_secs(7), &terminal));
            assert!(!session.observe(start + Duration::from_secs(12), &Ok(None)));
        }
        assert_eq!(record(temp.path()).total_seconds, 14);
    }

    #[test]
    fn other_operations_leave_damaged_data_alone_and_play_quarantines_it() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        fs::write(&path, b"{").unwrap();
        for kind in [Kind::Shaders, Kind::Profile] {
            assert!(Session::start(temp.path(), kind, false, Instant::now()).is_none());
        }
        assert!(load(&path, false).unwrap().is_none());
        assert_eq!(fs::read(&path).unwrap(), b"{");
        let session = Session::start(temp.path(), Kind::Play, false, Instant::now()).unwrap();
        assert_eq!(session.initial, 0);
        assert_eq!(fs::read(temp.path().join("playtime.json.bad")).unwrap(), b"{");
    }

    #[test]
    fn future_schema_is_hidden_and_untouched_even_on_reset() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        let data = br#"{"version":2,"different":true}"#;
        fs::write(&path, data).unwrap();
        assert!(load(&path, false).unwrap().is_none());
        assert!(Session::start(temp.path(), Kind::Play, false, Instant::now()).is_none());
        assert!(reset(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), data);
    }

    #[test]
    fn resetting_one_launcher_base_does_not_affect_another() {
        let temp = tempfile::tempdir().unwrap();
        let portable = temp.path().join("portable");
        let installed = temp.path().join("installed");
        for base in [&portable, &installed] {
            let start = Instant::now();
            let mut session = Session::start(base, Kind::Play, false, start).unwrap();
            session.observe(start + Duration::from_secs(12), &Ok(Some(ExitStatus::default())));
        }
        reset(&portable.join(FILE)).unwrap();
        assert_eq!(record(&portable).total_seconds, 0);
        assert_eq!(record(&installed).total_seconds, 12);
    }
}
