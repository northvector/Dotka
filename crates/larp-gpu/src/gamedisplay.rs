//! Which display the game opens on. The launcher includes this file too, so
//! the resolution it shows and starts with is that of the same display.
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub(crate) const VERSION: u32 = 1;
/// A larger file is not ours.
pub(crate) const MAX_FILE: u64 = 16 << 10;
/// No name Windows gives a display is longer.
const MAX_NAME: usize = 128;

/// What `game-window.json` holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct State {
    pub(crate) version: u32,
    /// [`Attached::id`] of the display the window was last used on.
    pub(crate) display: String,
    /// The framed window, once it has been moved or sized.
    #[serde(default)]
    pub(crate) windowed: Option<Geometry>,
}

/// An outer window rectangle, relative to its display's work area.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Geometry {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// Requested size before fitting or resizing. Older files lack this.
    #[serde(default)]
    pub(crate) requested: Option<(i32, i32)>,
}

/// A direct launch or benchmark can disable both reading and saving placement.
pub(crate) fn memory_enabled() -> bool {
    !std::env::var("LARP_WINDOW_MEMORY").is_ok_and(|value| value.trim() == "0")
}

pub(crate) fn parse(text: &[u8]) -> Option<State> {
    let state: State = serde_json::from_slice(text).ok()?;
    let sized = state.windowed.is_none_or(|g| g.width > 0 && g.height > 0);
    (state.version == VERSION && !state.display.is_empty() && sized).then_some(state)
}

/// `None` for a file that is not valid.
pub(crate) fn read(path: &Path) -> io::Result<Option<State>> {
    let mut text = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut text)?;
    Ok((text.len() as u64 <= MAX_FILE)
        .then(|| parse(&text))
        .flatten())
}

/// The display the user asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Choice {
    #[default]
    Last,
    Primary,
    /// An [`Attached::id`].
    Display(String),
}

impl Choice {
    /// `primary`, or the device path or GDI name of a display. `None` for
    /// anything else.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("primary") {
            return Some(Self::Primary);
        }
        let named = [r"\\?\", r"\\.\"]
            .iter()
            .any(|start| text.len() > start.len() && text.starts_with(start));
        (named && text.chars().count() <= MAX_NAME && !text.chars().any(char::is_control))
            .then(|| Self::Display(text.to_owned()))
    }
}

/// An attached display.
pub(crate) trait Attached {
    /// The monitor's device path, which stays the same across restarts and
    /// rearranging; the GDI name where Windows does not tell it (Wine).
    fn id(&self) -> &str;
    /// The GDI name (`\\.\DISPLAY1`).
    fn device(&self) -> &str;
    fn primary(&self) -> bool;

    fn is(&self, name: &str) -> bool {
        self.id().eq_ignore_ascii_case(name) || self.device().eq_ignore_ascii_case(name)
    }
}

/// Where the game opens: the display asked for, or the primary one while that
/// is not attached. Without a choice the one it was last used on (`saved`), and
/// `None` when that is unknown or not attached: Windows and the title decide.
pub(crate) fn pick<'a, D: Attached>(
    choice: &Choice,
    saved: Option<&str>,
    all: &'a [D],
) -> Option<&'a D> {
    let named = |name: &str| all.iter().find(|d| d.is(name));
    let primary = || all.iter().find(|d| d.primary());
    match choice {
        Choice::Last => named(saved?),
        Choice::Primary => primary(),
        Choice::Display(id) => named(id).or_else(primary),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Screen(&'static str, &'static str, bool);

    impl Attached for Screen {
        fn id(&self) -> &str {
            self.0
        }
        fn device(&self) -> &str {
            self.1
        }
        fn primary(&self) -> bool {
            self.2
        }
    }

    const LEFT: &str = r"\\?\DISPLAY#LEFT#uid1";
    const MAIN: &str = r"\\?\DISPLAY#MAIN#uid2";

    #[test]
    fn a_choice_is_primary_or_a_display_name() {
        assert_eq!(Choice::parse(" Primary\r\n"), Some(Choice::Primary));
        for name in [LEFT, r"\\.\DISPLAY2"] {
            assert_eq!(
                Choice::parse(&format!(" {name} ")),
                Some(Choice::Display(name.into()))
            );
        }
        let long = format!(r"\\?\{}", "x".repeat(MAX_NAME));
        for bad in [
            "",
            "  ",
            "last",
            "2",
            "DISPLAY2",
            r"\\?\",
            "\\\\?\\a\nb",
            &long,
        ] {
            assert_eq!(Choice::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_display_follows_the_choice_then_the_saved_one() {
        let all = [
            Screen(LEFT, r"\\.\DISPLAY1", false),
            Screen(MAIN, r"\\.\DISPLAY2", true),
        ];
        let on = |choice: &Choice, saved| pick(choice, saved, &all).map(|d| d.0);
        let gone = r"\\?\DISPLAY#GONE#uid9";
        assert_eq!(on(&Choice::Last, Some(LEFT)), Some(LEFT));
        assert_eq!(on(&Choice::Last, Some(gone)), None);
        assert_eq!(on(&Choice::Last, None), None);
        for saved in [None, Some(LEFT), Some(gone)] {
            assert_eq!(on(&Choice::Primary, saved), Some(MAIN));
            assert_eq!(on(&Choice::Display(LEFT.to_lowercase()), saved), Some(LEFT));
            assert_eq!(
                on(&Choice::Display(r"\\.\display1".into()), saved),
                Some(LEFT)
            );
            assert_eq!(on(&Choice::Display(gone.into()), saved), Some(MAIN));
        }
        assert!(pick::<Screen>(&Choice::Primary, None, &[]).is_none());
    }
}
