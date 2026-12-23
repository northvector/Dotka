//! The display the game opens on, by the runtime's own rules: Auto resolution,
//! the VRAM estimate and Ultrawide follow it.
use crate::{config::Config, settings};
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::async_runtime;

#[path = "../../../crates/larp-gpu/src/gamedisplay.rs"]
mod gamedisplay;
use gamedisplay::{Attached, Choice, pick};

/// The stored value of the default choice.
pub(crate) const LAST: &str = "last";

/// A connected display.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Screen {
    /// The monitor's device path; the GDI name where Windows does not tell it.
    pub id: String,
    /// The GDI name.
    pub device: String,
    /// The monitor's own name, empty where it has none.
    pub name: String,
    /// In physical pixels.
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// Of its GDI name: 2 for `\\.\DISPLAY2`.
    pub number: u32,
}

impl Attached for Screen {
    fn id(&self) -> &str {
        &self.id
    }
    fn device(&self) -> &str {
        &self.device
    }
    fn primary(&self) -> bool {
        self.primary
    }
}

/// An unknown value counts as last used, and never stops a launch.
fn choice(value: &str) -> Choice {
    Choice::parse(value).unwrap_or_default()
}

/// `value` as it is stored.
pub(crate) fn normalized(value: &str) -> String {
    match choice(value) {
        Choice::Last => LAST.into(),
        Choice::Primary => "primary".into(),
        Choice::Display(id) => id,
    }
}

/// `LARP_DISPLAY` for the game, unset for the last used display.
pub(crate) fn launch_value(value: &str) -> Option<String> {
    (choice(value) != Choice::Last).then(|| normalized(value))
}

/// What a report may say about the choice: never which display it is.
pub(crate) fn kind(value: &str) -> &'static str {
    match choice(value) {
        Choice::Last => LAST,
        Choice::Primary => "primary",
        Choice::Display(_) => "specific",
    }
}

fn size_on(value: &str, data_dir: &Path, all: &[Screen]) -> Option<(u32, u32)> {
    let file = settings::path(data_dir).with_file_name("game-window.json");
    let saved = (data_dir.is_absolute() && gamedisplay::memory_enabled())
        .then(|| gamedisplay::read(&file).ok().flatten())
        .flatten();
    let screen = pick(
        &choice(value),
        saved.as_ref().map(|s| s.display.as_str()),
        all,
    )?;
    Some((screen.width, screen.height))
}

/// The physical size of the display the game opens on. When neither the choice
/// nor the game's last run tells it, that of the primary one.
pub(crate) fn output(config: &Config) -> Option<(u32, u32)> {
    size_on(
        &config.launch.game_display,
        &config.paths.data_dir,
        &crate::platform::displays(),
    )
    .or_else(crate::platform::primary_display)
}

#[derive(Serialize)]
pub(crate) struct GameDisplays {
    displays: Vec<Screen>,
    /// The size of the display the game opens on.
    width: Option<u32>,
    height: Option<u32>,
}

#[tauri::command]
pub(crate) async fn game_displays(
    choice: String,
    data_dir: PathBuf,
) -> Result<GameDisplays, String> {
    async_runtime::spawn_blocking(move || {
        let displays = crate::platform::displays();
        let size = size_on(&choice, &data_dir, &displays).or_else(crate::platform::primary_display);
        let (width, height) = size.unzip();
        GameDisplays {
            displays,
            width,
            height,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: &str = r"\\?\DISPLAY#LEFT#uid1";
    const MAIN: &str = r"\\?\DISPLAY#MAIN#uid2";
    const GONE: &str = r"\\?\DISPLAY#GONE#uid9";

    fn screens() -> Vec<Screen> {
        let screen = |id: &str, number, width, height, primary| Screen {
            id: id.into(),
            device: format!(r"\\.\DISPLAY{number}"),
            name: "Same model".into(),
            width,
            height,
            primary,
            number,
        };
        vec![
            screen(MAIN, 1, 3840, 2160, true),
            screen(LEFT, 2, 1920, 1080, false),
        ]
    }

    #[test]
    fn unknown_values_count_as_last_used() {
        for (value, stored, launched, kind_of) in [
            ("last", "last", None, "last"),
            ("", "last", None, "last"),
            ("Monitor 2", "last", None, "last"),
            ("\\\\?\\a\0b", "last", None, "last"),
            (" PRIMARY ", "primary", Some("primary"), "primary"),
            (LEFT, LEFT, Some(LEFT), "specific"),
        ] {
            assert_eq!(normalized(value), stored);
            assert_eq!(launch_value(value).as_deref(), launched);
            assert_eq!(kind(value), kind_of);
        }
    }

    #[test]
    fn auto_resolution_follows_the_display_the_game_opens_on() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let size = |value| size_on(value, data, &screens());
        let auto = |value| crate::hardware::default_resolution("series-x", size(value));
        // Nothing saved: only an explicit choice says anything.
        assert_eq!(size("last"), None);
        assert_eq!((auto(LEFT), auto("primary")), ("1920x1080", "3840x2160"));
        assert_eq!(size(GONE), Some((3840, 2160)));
        let file = settings::path(data).with_file_name("game-window.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let save = |text: &str| std::fs::write(&file, text).unwrap();
        let state = |id: &str| serde_json::json!({"version": 1, "display": id}).to_string();
        save(&state(LEFT));
        assert_eq!((auto("last"), auto("primary")), ("1920x1080", "3840x2160"));
        assert_eq!(size("no such value"), Some((1920, 1080)));
        for bad in [state(GONE), "{".into(), " ".repeat(1 << 20)] {
            save(&bad);
            assert_eq!(size("last"), None);
            assert_eq!(size(LEFT), Some((1920, 1080)));
        }
    }

    #[cfg(windows)]
    #[test]
    fn this_machines_displays_are_listed_in_physical_pixels() {
        let all = crate::platform::displays();
        for screen in &all {
            assert!(screen.is(&screen.device) && screen.width > 0 && screen.height > 0);
            assert!(screen.device.ends_with(&screen.number.to_string()));
        }
        if let Some(primary) = all.iter().find(|s| s.primary) {
            assert_eq!(
                Some((primary.width, primary.height)),
                crate::platform::primary_display()
            );
        }
    }
}
