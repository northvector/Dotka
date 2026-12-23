//! Reopens the game window on the display it was last used on, and a
//! windowed one at its place and size. The state is a small file beside the
//! title's settings; without [`remember_in`] (offline preparation, tests)
//! no window is placed or watched.
//!
//! `LARP_DISPLAY` opens it on the primary display (`primary`) or on a given
//! one instead ([`gamedisplay`]). That alone does not change what is
//! remembered: the display it was last used on is where the user puts it.
//!
//! Every rectangle is in the coordinates of the window's own DPI awareness:
//! those the title's thread creates it in, not the physical pixels
//! borderless placement works in. A place is kept relative to its display's
//! work area, so moving displays around does not break it.
use std::ffi::c_void;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW,
    HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsZoomed, MONITORINFOF_PRIMARY, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
    WM_WINDOWPOSCHANGED, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::gamedisplay::{self, Attached, Choice, Geometry, State, VERSION};
use crate::host::MIN_FOREIGN_WINDOW as MIN_SIZE;

/// How long the end of the run waits for the last write.
const FLUSH_LIMIT: Duration = Duration::from_millis(500);

fn load(path: &Path) -> Option<State> {
    let state = match gamedisplay::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(%error, "game window: its remembered place could not be read");
            return None;
        }
        Ok(state) => state,
    };
    if state.is_none() {
        tracing::warn!("game window: its remembered place is not valid, ignoring it");
    }
    state
}

/// Replaces the file whole, so a run ended halfway leaves the previous one.
fn save(path: &Path, state: &State) -> io::Result<()> {
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&serde_json::to_vec(state)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// An attached display.
#[derive(Clone, Debug)]
struct Display {
    id: String,
    device: String,
    work: RECT,
    primary: bool,
}

impl Attached for Display {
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

fn text(name: &[u16]) -> String {
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end])
}

/// A monitor's GDI name, its work area as the calling thread sees it, and
/// whether it is the primary one.
fn monitor(handle: HMONITOR) -> Option<(String, RECT, bool)> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: MONITORINFOEXW starts with MONITORINFO and cbSize covers the full buffer.
    let known = unsafe { GetMonitorInfoW(handle, std::ptr::from_mut(&mut info).cast::<MONITORINFO>()) };
    let primary = info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
    known.as_bool().then(|| (text(&info.szDevice), info.monitorInfo.rcWork, primary))
}

/// The attached displays, in the calling thread's coordinates.
fn displays() -> Vec<Display> {
    unsafe extern "system" fn visit(
        handle: HMONITOR,
        _: HDC,
        _: *mut RECT,
        found: LPARAM,
    ) -> windows::core::BOOL {
        // SAFETY: `found` is the `Vec` passed below.
        unsafe { (*(found.0 as *mut Vec<HMONITOR>)).push(handle) };
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(visit), LPARAM(&raw mut handles as isize)) };
    let paths = crate::outputrate::monitor_paths();
    handles
        .into_iter()
        .filter_map(monitor)
        .map(|(device, work, primary)| {
            let path = paths.iter().find(|(gdi, _)| text(gdi).eq_ignore_ascii_case(&device));
            let id = path.map(|(_, path)| text(path)).filter(|p| !p.is_empty());
            Display { id: id.unwrap_or_else(|| device.clone()), device, work, primary }
        })
        .collect()
}

/// `width` x `height` scaled down to fit `aw` x `ah`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
pub fn fit_into((aw, ah): (i32, i32), width: i32, height: i32) -> (i32, i32) {
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Where a new window of `width` x `height` goes on `display` (position and size):
/// to its remembered place if that is there, else centred.
fn place(display: &Display, saved: Option<&State>, (width, height): (i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let area = display.work;
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if aw <= 0 || ah <= 0 {
        return None;
    }
    let (x, y, w, h) = match saved.filter(|s| display.is(&s.display)).and_then(|s| s.windowed) {
        Some(g) => {
            // Compare the requested aspect, not the user's resized rectangle.
            // With no previous request, only the position is safe to reuse.
            let same_aspect = g.requested.is_some_and(|(w, h)| {
                w > 0 && h > 0 && i64::from(w) * i64::from(height) == i64::from(h) * i64::from(width)
            });
            let (w, h) = if same_aspect || width <= 0 || height <= 0 {
                (g.width.max(MIN_SIZE.0).min(aw), g.height.max(MIN_SIZE.1).min(ah))
            } else {
                fit_into((aw, ah), width, height)
            };
            (g.x.clamp(0, aw - w), g.y.clamp(0, ah - h), w, h)
        }
        None => {
            // A window that leaves its size to the system gets about what that gives.
            let asked = if width <= 0 || height <= 0 { (aw / 4 * 3, ah / 4 * 3) } else { (width, height) };
            let (w, h) = fit_into((aw, ah), asked.0, asked.1);
            ((aw - w) / 2, (ah - h) / 2, w, h)
        }
    };
    Some((area.left + x, area.top + y, w, h))
}

/// Whether a window asked for like this can be the title's main one.
fn main_window(ex_style: u32, style: u32, has_parent: bool, width: i32, height: i32) -> bool {
    // `CW_USEDEFAULT` is a size only for an overlapped window.
    let sized = if width <= 0 {
        style & WS_POPUP.0 == 0
    } else {
        width >= MIN_SIZE.0 && height >= MIN_SIZE.1
    };
    !has_parent
        && sized
        && style & WS_CHILD.0 == 0
        && ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) == 0
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Windowed,
    /// Borderless or maximized: its rectangle is not the framed window's.
    Covering,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cause {
    /// The layer placed it, or this is where it opened.
    Placed,
    /// It moved outside a drag: Win+Shift+Arrow, a snap, or the system
    /// clearing a display that went away.
    Moved,
    /// The user let go of its frame.
    Dragged,
}

/// Where the window was at one moment.
#[derive(Clone, Debug)]
struct Sight {
    /// The display's GDI name and work area.
    device: String,
    work: RECT,
    rect: RECT,
    shape: Shape,
    cause: Cause,
    requested: Option<(i32, i32)>,
}

/// Decides what of the window's moves is worth remembering.
struct Tracker {
    remember_geometry: bool,
    state: Option<State>,
    /// The window is not on the remembered display for a reason other than
    /// the user's: the state stays until the user moves the window.
    held: bool,
    /// While held: the display that went away with the window on it. The
    /// system puts the window back when it returns.
    away: Option<String>,
    /// The display it was last on, and its last framed rectangle.
    seen: Option<(String, Option<RECT>)>,
}

impl Tracker {
    fn new(state: Option<State>, remember_geometry: bool) -> Self {
        Self { state, remember_geometry, held: false, away: None, seen: None }
    }

    fn see(&mut self, sight: &Sight, displays: &[Display]) {
        let Some(display) = displays.iter().find(|d| d.is(&sight.device)) else {
            return;
        };
        let remembered = self.state.as_ref().is_some_and(|s| display.is(&s.display));
        let framed = (sight.shape == Shape::Windowed).then_some(sight.rect);
        let seen = self.seen.take();
        let was_framed = seen.as_ref().and_then(|(_, rect)| *rect);
        self.seen = Some((display.id.clone(), framed.or(was_framed)));
        let mut reshaped = false;
        if let Some((was_on, _)) = seen {
            reshaped = framed.is_some() && was_framed.is_some() && framed != was_framed;
            let changed = !display.is(&was_on);
            // The system moves windows off a display that goes away.
            let evicted = changed && !displays.iter().any(|d| d.is(&was_on));
            let returned = changed && self.away.as_ref().is_some_and(|a| display.is(a));
            let by_user = match sight.cause {
                Cause::Placed => false,
                Cause::Moved => changed && !evicted && !returned,
                Cause::Dragged => changed || reshaped,
            };
            if evicted && self.held {
                self.away.get_or_insert(was_on);
            } else if by_user || returned {
                self.away = None;
            }
            self.held = !by_user && !remembered && (self.held || evicted);
        } else {
            self.held = !remembered && self.state.is_some();
        }
        if self.held {
            return;
        }
        let kept = self.state.as_ref().and_then(|s| s.windowed);
        let windowed = if !self.remember_geometry {
            None
        } else if reshaped {
            Some(Geometry {
                x: sight.rect.left - sight.work.left,
                y: sight.rect.top - sight.work.top,
                width: sight.rect.right - sight.rect.left,
                height: sight.rect.bottom - sight.rect.top,
                requested: sight.requested,
            })
        } else {
            kept
        };
        self.state = Some(State { version: VERSION, display: display.id.clone(), windowed });
    }
}

enum Job {
    See(Sight),
    /// Everything before this is on disk (or failed) once answered.
    Flush(mpsc::SyncSender<()>),
}

/// Display queries and file writes, off the window's thread.
fn work(jobs: &mpsc::Receiver<Job>, path: &Path, saved: Option<State>, remember_geometry: bool) {
    let mut tracker = Tracker::new(saved.clone(), remember_geometry);
    let mut written = saved;
    while let Ok(first) = jobs.recv() {
        let mut waiting = Vec::new();
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            match job {
                Job::See(sight) => tracker.see(&sight, &displays()),
                Job::Flush(done) => waiting.push(done),
            }
        }
        if tracker.state != written
            && let Some(state) = &tracker.state
        {
            match save(path, state) {
                Ok(()) => written = tracker.state.clone(),
                Err(error) => tracing::warn!(%error, "game window: its place could not be saved"),
            }
        }
        for done in waiting {
            let _ = done.try_send(());
        }
    }
}

/// What the window's messages are compared with. Never locked across a call
/// that can send the window a message.
#[derive(Default)]
struct Watch {
    requested: Option<(i32, i32)>,
    /// Between `WM_ENTERSIZEMOVE` and `WM_EXITSIZEMOVE`.
    dragging: bool,
    /// The layer is placing it ([`placing`]).
    placing: bool,
    last: Option<(isize, RECT, Shape)>,
}

struct Memory {
    choice: Choice,
    saved: Option<State>,
    /// The title's main window has been made.
    opened: AtomicBool,
    watch: Mutex<Watch>,
    jobs: Option<mpsc::Sender<Job>>,
}

impl Memory {
    fn open(path: Option<PathBuf>, choice: Choice, remember_geometry: bool) -> Self {
        let mut saved = path.as_deref().and_then(load);
        // Under Wine a window manager may move the frame after creation.
        // Do not feed that offset back into the next launch.
        if !remember_geometry && let Some(state) = &mut saved {
            state.windowed = None;
        }
        let jobs = path.and_then(|path| {
            let (jobs, queue) = mpsc::channel();
            let state = saved.clone();
            let spawned = std::thread::Builder::new().name("larp: window place".into()).spawn(move || {
                larp_tracy::thread_name("larp: window place");
                work(&queue, &path, state, remember_geometry);
            });
            if let Err(error) = spawned {
                tracing::warn!(%error, "game window: its place will not be saved");
                return None;
            }
            Some(jobs)
        });
        Self { choice, saved, opened: AtomicBool::new(false), watch: Mutex::default(), jobs }
    }

    fn watch(&self) -> MutexGuard<'_, Watch> {
        self.watch.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn restore(&self, size: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
        self.watch().requested = (size.0 > 0 && size.1 > 0).then_some(size);
        let all = displays();
        let saved = self.saved.as_ref();
        let Some(display) = gamedisplay::pick(&self.choice, saved.map(|s| s.display.as_str()), &all) else {
            if saved.is_some() {
                tracing::info!("game window: its last display is not attached");
            }
            return None;
        };
        let (x, y, width, height) = place(display, saved, size)?;
        let on = match &self.choice {
            Choice::Last => "its last display",
            Choice::Primary => "the primary display",
            Choice::Display(id) if display.is(id) => "the chosen display",
            Choice::Display(_) => "the primary display: the chosen one is not attached",
        };
        tracing::info!(x, y, width, height, "game window: opening on {on}");
        Some((x, y, width, height))
    }

    fn report(&self, hwnd: HWND, borderless: bool, cause: Cause) {
        let Some(jobs) = &self.jobs else { return };
        let Some((handle, mut sight)) = look(hwnd, borderless, cause) else {
            return;
        };
        let now = Some((handle, sight.rect, sight.shape));
        let mut watch = self.watch();
        if cause == Cause::Moved && watch.last == now {
            return;
        }
        watch.last = now;
        sight.requested = watch.requested;
        drop(watch);
        let _ = jobs.send(Job::See(sight));
    }

    fn message(&self, hwnd: HWND, message: u32, borderless: impl FnOnce(HWND) -> bool) {
        let cause = match message {
            WM_ENTERSIZEMOVE => {
                self.watch().dragging = true;
                return;
            }
            WM_EXITSIZEMOVE => {
                self.watch().dragging = false;
                Cause::Dragged
            }
            WM_WINDOWPOSCHANGED => {
                let watch = self.watch();
                if watch.dragging || watch.placing {
                    return;
                }
                Cause::Moved
            }
            _ => return,
        };
        self.report(hwnd, borderless(hwnd), cause);
    }

    fn placing(&self, hwnd: HWND, place: impl FnOnce(HWND), borderless: impl FnOnce(HWND) -> bool) {
        self.watch().placing = true;
        place(hwnd);
        self.watch().placing = false;
        self.report(hwnd, borderless(hwnd), Cause::Placed);
    }

    fn flush(&self) {
        let Some(jobs) = &self.jobs else { return };
        let (done, wait) = mpsc::sync_channel(1);
        if jobs.send(Job::Flush(done)).is_ok() && wait.recv_timeout(FLUSH_LIMIT).is_err() {
            tracing::warn!("game window: its place was not saved in time");
        }
    }
}

/// Where `hwnd` is, in the coordinates it was created in; `None` while it is
/// minimized. Sends it no message.
fn look(hwnd: HWND, borderless: bool, cause: Cause) -> Option<(isize, Sight)> {
    let _dpi = WindowDpiAwareness::enter(hwnd);
    // SAFETY: plain queries of our caller's window.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let handle = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let (device, work, _) = monitor(handle)?;
        let covering = borderless || IsZoomed(hwnd).as_bool();
        let shape = if covering { Shape::Covering } else { Shape::Windowed };
        Some((handle.0 as isize, Sight { device, work, rect, shape, cause, requested: None }))
    }
}

/// Gives the calling thread the DPI awareness `hwnd` was created with: the
/// layer looks at it from other threads and from inside its per-monitor scope.
struct WindowDpiAwareness(isize);

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowDpiAwarenessContext(hwnd: *mut c_void) -> isize;
    fn SetThreadDpiAwarenessContext(context: isize) -> isize;
}

impl WindowDpiAwareness {
    fn enter(hwnd: HWND) -> Self {
        // SAFETY: changes only the current thread's DPI awareness; Drop restores it.
        Self(unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd.0)) })
    }
}

impl Drop for WindowDpiAwareness {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: the previous context returned by enter().
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

static MEMORY: OnceLock<Memory> = OnceLock::new();

/// Sets the file the window's place is kept in, once, before the title can
/// make a window.
pub fn remember_in(path: PathBuf) {
    MEMORY.get_or_init(|| {
        let path = gamedisplay::memory_enabled().then_some(path);
        Memory::open(path, asked().clone(), !crate::runs_under_wine())
    });
}

/// `LARP_DISPLAY`, read once.
fn asked() -> &'static Choice {
    static ASKED: OnceLock<Choice> = OnceLock::new();
    ASKED.get_or_init(|| {
        let value = std::env::var_os("LARP_DISPLAY").unwrap_or_default();
        let value = value.to_string_lossy();
        Choice::parse(&value).unwrap_or_else(|| {
            if !value.trim().is_empty() {
                tracing::warn!("LARP_DISPLAY is neither primary nor a display id, ignoring it");
            }
            Choice::Last
        })
    })
}

/// The display the game window opens on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The GDI name (`\\.\DISPLAY1`).
    pub device: String,
    /// In physical pixels, whatever the caller's DPI awareness.
    pub size: (u32, u32),
}

/// The display `LARP_DISPLAY` or the remembered state opens the game on. `None`
/// when neither says, or the remembered one is not attached.
pub fn target() -> Option<Target> {
    let saved = MEMORY.get().and_then(|m| m.saved.as_ref());
    let all = displays();
    let display = gamedisplay::pick(asked(), saved.map(|s| s.display.as_str()), &all)?;
    Some(Target { device: display.device.clone(), size: physical_size(&display.device)? })
}

/// A display's current mode: unlike its rectangle, not scaled for a thread
/// that is not DPI aware.
fn physical_size(device: &str) -> Option<(u32, u32)> {
    let name = windows::core::HSTRING::from(device);
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: a NUL-terminated name and a DEVMODEW holding its own size.
    let known = unsafe { EnumDisplaySettingsW(&name, ENUM_CURRENT_SETTINGS, &mut mode) };
    (known.as_bool() && mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0)
        .then_some((mode.dmPelsWidth, mode.dmPelsHeight))
}

/// For the title's window creation, on its thread: where its main window
/// goes instead (position and size). `None` for every other window, and
/// without a choice also with nothing remembered or that display gone.
pub fn restore(
    ex_style: u32,
    style: u32,
    parent: *mut c_void,
    width: i32,
    height: i32,
) -> Option<(i32, i32, i32, i32)> {
    let memory = MEMORY.get()?;
    if !main_window(ex_style, style, !parent.is_null(), width, height)
        || memory.opened.swap(true, Ordering::Relaxed)
    {
        return None;
    }
    memory.restore((width, height))
}

/// [`restore`] for the layer's own window, which is only made to be presented
/// to: a window of the title's that was never shown does not count.
pub(crate) fn restore_own(width: i32, height: i32) -> Option<(i32, i32, i32, i32)> {
    let memory = MEMORY.get()?;
    memory.opened.store(true, Ordering::Relaxed);
    memory.restore((width, height))
}

/// `hwnd` is about to become the presentation window: where it is now is
/// where it opened, not where the user put it.
pub(crate) fn begin(hwnd: HWND, borderless: bool) {
    if let Some(memory) = MEMORY.get() {
        memory.report(hwnd, borderless, Cause::Placed);
    }
}

/// A message of the presentation window, on its thread.
pub(crate) fn message(hwnd: HWND, message: u32, borderless: impl FnOnce(HWND) -> bool) {
    if let Some(memory) = MEMORY.get() {
        memory.message(hwnd, message, borderless);
    }
}

/// Runs `place`, which moves the presentation window for the layer (a display
/// mode switch or a refit), on its thread. The rectangles in between are
/// neither the user's nor all of one mode.
pub(crate) fn placing(hwnd: HWND, place: impl FnOnce(HWND), borderless: impl FnOnce(HWND) -> bool) {
    match MEMORY.get() {
        Some(memory) => memory.placing(hwnd, place, borderless),
        None => place(hwnd),
    }
}

/// At the end of the run: waits, half a second at most, for the last place
/// to be written.
pub fn flush() {
    if let Some(memory) = MEMORY.get() {
        memory.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    const LEFT: &str = r"\\?\DISPLAY#LEFT#uid1";
    const MAIN: &str = r"\\?\DISPLAY#MAIN#uid2";
    const RIGHT: &str = r"\\?\DISPLAY#RIGHT#uid3";

    fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT { left, top, right: left + width, bottom: top + height }
    }

    fn display(id: &str, left: i32, width: i32, height: i32) -> Display {
        let work = rect(left, 0, width, height);
        Display { id: id.into(), device: format!(r"\\.\{id}"), work, primary: id == MAIN }
    }

    fn three() -> Vec<Display> {
        vec![
            display(MAIN, 0, 2560, 1400),
            display(LEFT, -1920, 1920, 1040),
            display(RIGHT, 2560, 1920, 1040),
        ]
    }

    fn state(display: &str, windowed: Option<[i32; 4]>) -> State {
        let windowed = windowed.map(|[x, y, width, height]| Geometry { x, y, width, height, requested: Some((1920, 1080)) });
        State { version: VERSION, display: display.into(), windowed }
    }

    fn sight(on: &Display, rect: RECT, shape: Shape, cause: Cause) -> Sight {
        Sight { device: on.device.clone(), work: on.work, rect, shape, cause, requested: Some((1920, 1080)) }
    }

    /// `super::place` on the display `saved` names.
    fn place(saved: &State, all: &[Display], size: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
        let display = gamedisplay::pick(&Choice::Last, Some(&saved.display), all)?;
        super::place(display, Some(saved), size)
    }

    #[test]
    fn a_window_reopens_inside_its_display() {
        let all = three();
        let saved = state(LEFT, Some([100, 50, 1280, 720]));
        assert_eq!(place(&saved, &all, (3840, 2160)), Some((-1820, 50, 1280, 720)));
        // Unknown geometry: the title's size, fitted and centred there.
        assert_eq!(place(&state(LEFT, None), &all, (3840, 2160)), Some((-1884, 0, 1848, 1040)));
        assert_eq!(place(&state(LEFT, None), &all, (1280, 720)), Some((-1600, 160, 1280, 720)));
        // The display has moved to the other side.
        let moved = [display(MAIN, 0, 2560, 1400), display(LEFT, 2560, 1920, 1040)];
        assert_eq!(place(&saved, &moved, (3840, 2160)), Some((2660, 50, 1280, 720)));
        // It is gone.
        assert_eq!(place(&saved, &all[..1], (3840, 2160)), None);
    }

    #[test]
    fn an_aspect_change_keeps_position_but_fits_the_new_request() {
        let all = three();
        let main = &all[0];
        let mut tracker = Tracker::new(None, true);
        tracker.see(&sight(main, rect(0, 0, 1920, 1080), Shape::Windowed, Cause::Placed), &all);
        tracker.see(&sight(main, rect(90, 50, 1280, 720), Shape::Windowed, Cause::Dragged), &all);
        let bytes = serde_json::to_vec(&tracker.state.unwrap()).unwrap();
        let saved = gamedisplay::parse(&bytes).unwrap();
        assert_eq!(place(&saved, &all, (1600, 900)), Some((90, 50, 1280, 720)));
        assert_eq!(place(&saved, &all, (2100, 900)), Some((90, 50, 2100, 900)));
        assert_eq!(place(&saved, &all, (5120, 2160)), Some((0, 50, 2560, 1080)));
    }

    #[test]
    fn display_only_ignores_framed_moves_and_disabled_memory_ignores_the_file() {
        let folder = Folder::new("display-only");
        save(&folder.file(), &state(MAIN, Some([30, 40, 800, 600]))).unwrap();
        let memory = Memory::open(Some(folder.file()), Choice::Last, false);
        assert_eq!(memory.saved, Some(state(MAIN, None)));
        let all = three();
        let mut tracker = Tracker::new(memory.saved.clone(), false);
        tracker.see(&sight(&all[0], rect(0, 0, 800, 600), Shape::Windowed, Cause::Placed), &all);
        tracker.see(&sight(&all[1], rect(-1800, 20, 800, 600), Shape::Windowed, Cause::Moved), &all);
        assert_eq!(tracker.state, Some(state(LEFT, None)));
        let disabled = Memory::open(None, Choice::Primary, true);
        assert!(disabled.saved.is_none() && disabled.jobs.is_none());
        assert_eq!(disabled.choice, Choice::Primary);
    }

    #[test]
    fn a_remembered_place_counts_only_on_its_own_display() {
        let all = three();
        let [main, left, right] = &all[..] else { unreachable!() };
        let saved = state(LEFT, Some([100, 50, 1280, 720]));
        assert_eq!(super::place(left, Some(&saved), (1600, 900)), Some((-1820, 50, 1280, 720)));
        for saved in [Some(&saved), None] {
            assert_eq!(super::place(main, saved, (1600, 900)), Some((480, 250, 1600, 900)));
            assert_eq!(super::place(right, saved, (3840, 2160)), Some((2596, 0, 1848, 1040)));
        }
    }

    #[test]
    fn a_remembered_window_is_made_to_fit() {
        let small = [display(LEFT, -1024, 1024, 728)];
        let at = |g| place(&state(LEFT, Some(g)), &small, (1920, 1080));
        assert_eq!(at([600, 500, 1920, 1000]), Some((-1024, 0, 1024, 728)));
        assert_eq!(at([900, 700, 800, 600]), Some((-800, 128, 800, 600)));
        assert_eq!(at([-50, -50, 5, 5]), Some((-1024, 0, 320, 200)));
        assert_eq!(at([i32::MIN, i32::MAX, i32::MAX, i32::MAX]), Some((-1024, 0, 1024, 728)));
        let tiny = [display(LEFT, 0, 200, 100)];
        assert_eq!(place(&state(LEFT, Some([0, 0, 640, 480])), &tiny, (1920, 1080)), Some((0, 0, 200, 100)));
    }

    #[test]
    fn only_whole_known_content_is_used() {
        use gamedisplay::parse;
        let ok = parse(br#"{"version":1,"display":"D","windowed":{"x":-5,"y":2,"width":640,"height":480}}"#);
        let mut legacy = state("D", Some([-5, 2, 640, 480]));
        legacy.windowed.as_mut().unwrap().requested = None;
        assert_eq!(ok, Some(legacy));
        assert_eq!(parse(br#"{"version":1,"display":"D"}"#), Some(state("D", None)));
        for bad in [
            "",
            "null",
            "\0\0\0\0",
            r#"{"version":1,"disp"#,
            r#"{"version":1}"#,
            r#"{"display":"D"}"#,
            r#"{"version":2,"display":"D"}"#,
            r#"{"version":1,"display":""}"#,
            r#"{"version":1,"display":"D","windowed":{"x":1}}"#,
            r#"{"version":1,"display":"D","windowed":{"x":0,"y":0,"width":-1,"height":9}}"#,
            r#"{"version":1,"display":"D","windowed":{"x":0,"y":0,"width":9e99,"height":9}}"#,
        ] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn borderless_keeps_the_framed_place() {
        let all = three();
        let [main, left, _] = &all[..] else { unreachable!() };
        let mut t = Tracker::new(None, true);
        let opened = rect(300, 200, 1280, 720);
        t.see(&sight(main, opened, Shape::Windowed, Cause::Placed), &all);
        // Where the title happened to open is not a place anyone chose.
        assert_eq!(t.state, Some(state(MAIN, None)));
        t.see(&sight(main, rect(400, 250, 1600, 900), Shape::Windowed, Cause::Dragged), &all);
        let dragged = Some([400, 250, 1600, 900]);
        assert_eq!(t.state, Some(state(MAIN, dragged)));
        t.see(&sight(main, main.work, Shape::Covering, Cause::Placed), &all);
        assert_eq!(t.state, Some(state(MAIN, dragged)));
        // Win+Shift+Arrow, then the refit.
        t.see(&sight(left, left.work, Shape::Covering, Cause::Moved), &all);
        t.see(&sight(left, left.work, Shape::Covering, Cause::Placed), &all);
        assert_eq!(t.state, Some(state(LEFT, dragged)));
        // Alt+Enter puts the frame back where it was.
        t.see(&sight(main, rect(400, 250, 1600, 900), Shape::Windowed, Cause::Placed), &all);
        assert_eq!(t.state, Some(state(MAIN, dragged)));
        t.see(&sight(left, rect(-1900, 10, 800, 600), Shape::Windowed, Cause::Moved), &all);
        assert_eq!(t.state, Some(state(LEFT, Some([20, 10, 800, 600]))));
    }

    #[test]
    fn a_missing_display_is_remembered_until_the_user_moves_the_window() {
        let all = three();
        let [main, _, right] = &all[..] else { unreachable!() };
        let without = [main.clone(), right.clone()];
        let saved = state(LEFT, Some([1, 2, 800, 600]));
        let opened = || {
            let mut t = Tracker::new(Some(saved.clone()), true);
            t.see(&sight(main, rect(0, 0, 1280, 720), Shape::Windowed, Cause::Placed), &without);
            t.see(&sight(main, main.work, Shape::Covering, Cause::Placed), &without);
            t.see(&sight(main, rect(0, 0, 1280, 720), Shape::Windowed, Cause::Placed), &without);
            // The title sizing its own window, and a click on the title bar.
            t.see(&sight(main, rect(0, 0, 1600, 900), Shape::Windowed, Cause::Moved), &without);
            t.see(&sight(main, rect(0, 0, 1600, 900), Shape::Windowed, Cause::Dragged), &without);
            assert_eq!(t.state.as_ref(), Some(&saved));
            t
        };
        let mut t = opened();
        t.see(&sight(main, rect(9, 9, 1600, 900), Shape::Windowed, Cause::Dragged), &without);
        assert_eq!(t.state, Some(state(MAIN, Some([9, 9, 1600, 900]))));
        let mut t = opened();
        t.see(&sight(right, right.work, Shape::Covering, Cause::Moved), &without);
        assert_eq!(t.state, Some(state(RIGHT, Some([1, 2, 800, 600]))));
    }

    #[test]
    fn a_display_unplugged_during_the_run_is_remembered() {
        let all = three();
        let [main, left, _] = &all[..] else { unreachable!() };
        let mut t = Tracker::new(None, true);
        t.see(&sight(left, left.work, Shape::Covering, Cause::Placed), &all);
        let rest = [main.clone()];
        t.see(&sight(main, main.work, Shape::Covering, Cause::Moved), &rest);
        t.see(&sight(main, main.work, Shape::Covering, Cause::Placed), &rest);
        assert_eq!(t.state, Some(state(LEFT, None)));
        // Plugged in again: the system puts the window back, and it counts again.
        t.see(&sight(left, left.work, Shape::Covering, Cause::Moved), &all);
        t.see(&sight(main, main.work, Shape::Covering, Cause::Moved), &all);
        assert_eq!(t.state, Some(state(MAIN, None)));
    }

    #[test]
    fn opening_on_a_chosen_display_keeps_the_remembered_one() {
        let all = three();
        let [main, _, right] = &all[..] else { unreachable!() };
        let saved = state(LEFT, Some([1, 2, 800, 600]));
        let without = [all[0].clone(), all[1].clone()];
        let opened = || {
            let mut t = Tracker::new(Some(saved.clone()), true);
            t.see(&sight(right, rect(2600, 0, 1280, 720), Shape::Windowed, Cause::Placed), &all);
            t.see(&sight(right, right.work, Shape::Covering, Cause::Placed), &all);
            // The chosen display goes to sleep and comes back.
            t.see(&sight(main, main.work, Shape::Covering, Cause::Moved), &without);
            t.see(&sight(main, main.work, Shape::Covering, Cause::Placed), &without);
            t.see(&sight(right, right.work, Shape::Covering, Cause::Moved), &all);
            t.see(&sight(right, right.work, Shape::Covering, Cause::Placed), &all);
            assert_eq!(t.state.as_ref(), Some(&saved));
            t
        };
        let mut t = opened();
        t.see(&sight(main, main.work, Shape::Covering, Cause::Moved), &all);
        assert_eq!(t.state, Some(state(MAIN, Some([1, 2, 800, 600]))));
        // From there back to the chosen one is the user's move too.
        t.see(&sight(right, right.work, Shape::Covering, Cause::Moved), &all);
        assert_eq!(t.state, Some(state(RIGHT, Some([1, 2, 800, 600]))));
        let mut t = opened();
        t.see(&sight(right, rect(2600, 0, 1280, 720), Shape::Windowed, Cause::Placed), &all);
        t.see(&sight(right, rect(2610, 5, 1280, 720), Shape::Windowed, Cause::Dragged), &all);
        assert_eq!(t.state, Some(state(RIGHT, Some([50, 5, 1280, 720]))));
    }

    #[test]
    fn a_choice_places_the_window_without_a_state_file() {
        let folder = Folder::new("choice");
        let all = displays();
        let Some(primary) = all.iter().find(|d| d.primary) else { return };
        let gone = Choice::Display(r"\\?\DISPLAY#GONE#uid9".into());
        for choice in [Choice::Primary, Choice::Display(primary.id.clone()), gone] {
            let memory = Memory::open(Some(folder.file()), choice, true);
            assert_eq!(memory.restore((640, 480)), super::place(primary, None, (640, 480)));
        }
        let memory = Memory::open(Some(folder.file()), Choice::Last, true);
        assert_eq!(memory.restore((640, 480)), None);
        assert!(!folder.file().exists());
    }

    #[test]
    fn only_a_main_window_is_placed() {
        let overlapped = WS_OVERLAPPEDWINDOW.0;
        assert!(main_window(0, overlapped, false, 3840, 2160));
        assert!(main_window(0, WS_POPUP.0, false, 1920, 1080));
        assert!(main_window(0, overlapped, false, CW_USEDEFAULT, CW_USEDEFAULT));
        assert!(!main_window(0, WS_POPUP.0, false, CW_USEDEFAULT, CW_USEDEFAULT));
        assert!(!main_window(0, overlapped, true, 1920, 1080));
        assert!(!main_window(0, WS_CHILD.0, false, 1920, 1080));
        assert!(!main_window(WS_EX_TOOLWINDOW.0, WS_POPUP.0, false, 1920, 1080));
        assert!(!main_window(0, overlapped, false, 64, 64));
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("larp-window-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("game-window.json")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_save_replaces_the_file_and_leaves_nothing_else() {
        let folder = Folder::new("save");
        assert_eq!(load(&folder.file()), None);
        for saved in [state(LEFT, None), state(MAIN, Some([-3, 4, 800, 600]))] {
            save(&folder.file(), &saved).unwrap();
            assert_eq!(load(&folder.file()), Some(saved));
        }
        assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 1);
        std::fs::write(folder.file(), vec![b' '; gamedisplay::MAX_FILE as usize + 1]).unwrap();
        assert_eq!(load(&folder.file()), None);
        // A failed replace leaves no temporary file behind.
        std::fs::remove_file(folder.file()).unwrap();
        std::fs::create_dir(folder.file()).unwrap();
        assert!(save(&folder.file(), &state(LEFT, None)).is_err());
        assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 1);
    }

    #[test]
    fn a_hidden_windows_moves_reach_the_file() {
        let folder = Folder::new("track");
        let memory = Memory::open(Some(folder.file()), Choice::Last, true);
        // SAFETY: a hidden window of this thread, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                40,
                40,
                640,
                480,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let resize = |width, height| {
            // SAFETY: as above.
            unsafe { SetWindowPos(hwnd, None, 60, 50, width, height, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
        };
        let size = || {
            memory.flush();
            load(&folder.file()).unwrap().windowed.map(|g| (g.width, g.height))
        };
        memory.report(hwnd, false, Cause::Placed);
        assert_eq!(size(), None);
        // A drag counts once it ends.
        memory.message(hwnd, WM_ENTERSIZEMOVE, |_| false);
        resize(700, 500);
        memory.message(hwnd, WM_WINDOWPOSCHANGED, |_| false);
        assert_eq!(size(), None);
        memory.message(hwnd, WM_EXITSIZEMOVE, |_| false);
        assert_eq!(size(), Some((700, 500)));
        // A switch to borderless: neither its steps nor its result.
        let cover = |hwnd| {
            resize(900, 600);
            memory.message(hwnd, WM_WINDOWPOSCHANGED, |_| false);
        };
        memory.placing(hwnd, cover, |_| true);
        assert_eq!(size(), Some((700, 500)));
        // SAFETY: as above.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn this_machines_displays_have_names_and_room() {
        for d in displays() {
            assert!(!d.id.is_empty() && d.is(&d.device));
            assert!(d.work.right > d.work.left && d.work.bottom > d.work.top);
            // Physical pixels: never less than what a thread sees scaled.
            let (width, height) = physical_size(&d.device).unwrap();
            assert!(width as i32 >= d.work.right - d.work.left && height as i32 >= d.work.bottom - d.work.top);
        }
        assert!(displays().iter().filter(|d| d.primary).count() <= 1);
        assert_eq!(physical_size(r"\\.\NO-SUCH-DISPLAY"), None);
    }
}
