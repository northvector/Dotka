//! Choice order, preview and commit. A pending choice uses the same indices
//! as the file, independent of the display order and the currently visible rows.

use super::*;
use crate::settings::{Pick, QUEUED, draw_scale_value, ours, save_choice, save_choices, scaled_default};
use larp_game::settings::{Setting, Target, When};
use larp_overlay::settings::Control;
use crate::modules::gameinput::remap::{self, Set};

const PAUSE: Duration = Duration::from_millis(400);
/// The step of a setting back to its default, for one whose default is none of
/// its choices ("light bar color").
const DEFAULT: usize = usize::MAX;

/// The choice the menu shows for the setting: the step waiting to be saved,
/// else the file's.
pub(super) fn chosen(s: &State, opt: &Opt) -> Pick {
    match s.menu.shown_index(Item::Option(opt.def.key)) {
        Some(DEFAULT) => None,
        Some(i) => Some(i),
        None => opt.wanted,
    }
}

/// Whether the default is a step of its own.
fn default_apart(def: &Setting) -> bool {
    use larp_game::settings::ControllerOption as C;
    matches!(def.target, Target::Controller(C::LightBarColor | C::JasonLightBar | C::LuciaLightBar))
}

pub(super) fn default_value(s: &State, opt: &Opt) -> Option<f64> {
    let def = opt.def;
    match def.target {
        Target::Upscaler => Some(f64::from(larp_gpu::dlss::default_upscaler())),
        Target::UpscalerScale => Some(f64::from(larp_gpu::dlss::default_scale(crate::console::current()))),
        Target::FrameGenerator => {
            Some(s.menu.frame_gen.auto.unwrap_or(larp_gpu::dlssfg::Backend::Dlss).setting())
        }
        Target::RainFix => {
            let on = crate::settings::rain_fix_default(std::env::var("LARP_RAIN_FIX").ok().as_deref());
            Some(if on { 1.0 } else { 0.0 })
        }
        Target::Controller(option) if let Some(v) = pad_default(option) => Some(v),
        // A default that is none of the choices ("light bar color").
        Target::Controller(_) if default_apart(def) => None,
        _ => crate::settings::layer_default(def)
            .and_then(|text| def.choices.iter().find(|c| c.text == text))
            .map(|c| c.value)
            .or_else(|| Some(scaled_default(def.key, opt.title?, draw_scale_value(&s.opts)))),
    }
}

/// Where one of the controller's options starts that follows the launcher or
/// another option.
fn pad_default(option: larp_game::settings::ControllerOption) -> Option<f64> {
    use crate::modules::gameinput as pad;
    use larp_game::settings::ControllerOption as C;
    Some(match option {
        C::Connection => f64::from(pad::connection_default()),
        C::VibrationStrength => f64::from(pad::vibration_strength_default()),
        C::TriggerStrength => f64::from(pad::trigger_strength_default()),
        C::AimTrigger | C::ShootTrigger | C::BrakeTrigger | C::GasTrigger => f64::from(pad::trigger_strength()),
        _ => return None,
    })
}

/// A default that has no number, in words.
pub(super) fn default_text(opt: &Opt) -> String {
    crate::settings::layer_default(opt.def).map_or_else(|| "Game".into(), catalog::capital)
}

fn hidden(def: &Setting, index: usize) -> bool {
    def.target == Target::UpscalerScale && def.choices[index].value == 1.0 && !larp_gpu::dlss::native_available()
}

/// Whether the saved choice changes anything at the next start. The default
/// and the choice it stands for are the same.
pub(super) fn waits_for_start(s: &State, opt: &Opt, saved: Pick) -> bool {
    let value = |pick: Pick| pick.map(|i| opt.def.choices[i].value).or_else(|| default_value(s, opt));
    matches!(opt.when(s.live), When::Start(_)) && saved != opt.running && value(saved) != value(opt.running)
}

pub(super) fn effective(s: &State, opt: &Opt) -> Option<f64> {
    // A shortcut can change the session even if the file was locked.
    if opt.def.target == Target::PerfOverlay && s.menu.shown_index(Item::Option(opt.def.key)).is_none() {
        return Some(larp_gpu::overlay::perf::size() as u32 as f64);
    }
    if let Some((_, value)) = opt.env {
        return Some(value);
    }
    let def = opt.def;
    match chosen(s, opt) {
        // A saved Native may have come from a different profile.
        Some(i) if hidden(def, i) => Some(2.0 / 3.0),
        Some(i) => Some(def.choices[i].value),
        None => default_value(s, opt),
    }
}

pub(super) struct Steps {
    pub order: Vec<usize>,
    pub at: Option<usize>,
}

impl Steps {
    pub fn option(s: &State, opt: &Opt) -> Self {
        let def = opt.def;
        let mut order = catalog::order(def);
        order.retain(|&i| !hidden(def, i)
            && (!shortcut_conflict(def, Some(def.choices[i].value))
                || effective(s, opt) == Some(def.choices[i].value)));
        let at = effective(s, opt).and_then(|v| order.iter().enumerate()
            .min_by(|&(_, &a), &(_, &b)| {
                (def.choices[a].value - v).abs().total_cmp(&(def.choices[b].value - v).abs())
            }).map(|(i, _)| i));
        if default_apart(def) {
            order.insert(0, DEFAULT);
            return Self { order, at: Some(at.map_or(0, |i| i + 1)) };
        }
        Self { order, at }
    }

    fn next(&self, action: Action, switch: bool) -> Option<usize> {
        let last = self.order.len().checked_sub(1)?;
        let index = match action {
            Action::Fraction(f) => (f.clamp(0.0, 1.0) * last as f32).round() as usize,
            Action::Press if switch => usize::from(self.at == Some(0)),
            Action::Step(d) => self.at.map_or(0, |at| at.saturating_add_signed(d as isize).min(last)),
            _ => return None,
        };
        (self.at != Some(index)).then(|| self.order[index])
    }
}

fn shortcut_conflict(def: &Setting, value: Option<f64>) -> bool {
    use crate::modules::gameinput::{is_perf_key, menu_key, mnk};
    // A reset restores the host shortcut even if it shadows an existing action.
    let (Target::PanelKey(_), Some(value)) = (def.target, value) else { return false };
    let vk = value as u8;
    vk != 0 && ((def.key == "menu_key" && is_perf_key(vk))
        || (def.key == "panel_key" && menu_key() == vk)
        || (vk != 0x79 && mnk::uses_key(vk)))
}

fn previews(def: &Setting) -> bool {
    def.key == "panel_key" || matches!(def.target, Target::FirstPersonFov | Target::PanelScale | Target::ColorFilter)
}

pub(super) fn edit(s: &mut State, item: Item, action: Action, now: Instant) -> bool {
    if let Item::Pad(at) = item {
        return edit_pad(s, at, action, now);
    }
    if let Item::Control(id) = item {
        if controls::fixed(id).is_some() {
            return false;
        }
        if let Err(why) = controls::active() {
            s.menu.report(Err(why.into()), "");
            return true;
        }
    }
    let (steps, switch) = match item {
        Item::Option(key) => {
            let Some(opt) = option(s, key) else { return false };
            let kind = catalog::kind(opt.def);
            if opt.env.is_some() || opt.held().is_some() || kind == catalog::Kind::Fixed {
                return false;
            }
            (Steps::option(s, opt), kind == catalog::Kind::Switch)
        }
        Item::Control(Id::ResetDefaults) => {
            if action != Action::Press {
                return false;
            }
            if s.menu.armed {
                s.menu.report(controls::reset(Id::ResetDefaults), "Mouse and keyboard reset.");
            }
            s.menu.armed = !s.menu.armed;
            return true;
        }
        Item::Control(Id::Bind(i)) if action == Action::Press => {
            s.menu.rebind = Some(Rebind { control_idx: i, wait_release: true, ..Default::default() });
            s.menu.repeat = None;
            s.menu.status = None;
            return true;
        }
        Item::Pad(_) => return false,
        Item::Control(id) => {
            let at = s.menu.shown_index(item).unwrap_or_else(|| controls::index(id));
            let switch = matches!(controls::control(id, Some(at), false), Control::Switch(_));
            (Steps { order: (0..controls::count(id)).collect(), at: Some(at) }, switch)
        }
    };
    if action == Action::Reset {
        s.menu.pending = None;
        commit(s, item, None);
        return true;
    }
    let Some(index) = steps.next(action, switch) else { return false };
    if let Item::Option(key) = item && let Some(o) = option(s, key)
        && previews(o.def)
    {
        ours(o.def, Some(o.def.choices[index].value));
    }
    s.menu.pending = Some(Pending { item, index, due: now + PAUSE });
    s.menu.status = None;
    true
}

/// An action row is bound by pressing the button, as a key is: no steps. The
/// last row resets them all, pressed twice as the keyboard's reset is.
fn edit_pad(s: &mut State, at: u8, action: Action, now: Instant) -> bool {
    if remap_option(s, Set::Foot, 0).is_none() {
        return false;
    }
    if at == catalog::RESET_BUTTONS {
        if action != Action::Press {
            return false;
        }
        if s.menu.armed {
            reset_remaps(s);
        }
        s.menu.armed = !s.menu.armed;
        return true;
    }
    if pad_action(at).is_none() {
        return false;
    }
    match action {
        Action::Press => {
            s.menu.pad_rebind = Some(PadRebind { at, wait_release: true, ignored: 0, deadline: now + PAD_WAIT });
            s.menu.pending = None;
            s.menu.repeat = None;
            s.menu.status = None;
            true
        }
        Action::Reset => {
            reset_action(s, at);
            true
        }
        _ => false,
    }
}

const REMAPPED: usize = remap::OPTIONS.len();

/// Row `at` of the Controller tab, if it is an action's.
///
/// "Aircraft bumper yaw" moves three of an aircraft's actions to other buttons
/// of the game (see `gameinput::AircraftPadWheel`), and the rows follow.
pub(super) fn pad_action(at: u8) -> Option<catalog::PadAction> {
    use crate::modules::gameinput::mnk;
    let action = *catalog::PAD_ACTIONS.get(usize::from(at))?;
    let bumpers = action.set == Some(Set::Fly) && mnk::native_actions_enabled() && mnk::aircraft_bumper_yaw_enabled();
    Some(if bumpers { action.with_bumper_yaw() } else { action })
}

/// The sets of buttons row `a` is done with: one, or all alike.
fn sets_of(a: &catalog::PadAction) -> &'static [Set] {
    match a.set {
        Some(set) => &Set::ALL[set as usize..=set as usize],
        None => &Set::ALL,
    }
}

/// Where the option of button `button` in `set` is in `s.opts`.
fn remap_option(s: &State, set: Set, button: usize) -> Option<usize> {
    let option = set.options().get(button)?;
    s.opts.iter().position(|o| o.def.target == Target::Controller(*option))
}

/// What is chosen for each button of each set: the button it presses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout([[Option<u8>; REMAPPED]; Set::ALL.len()]);

impl Layout {
    /// Nothing chosen: every button presses itself, and the seats' sets do
    /// what is chosen on foot.
    const DEFAULT: Self = Self([[None; REMAPPED]; Set::ALL.len()]);

    pub(super) fn read(s: &State) -> Self {
        Self(Set::ALL.map(|set| std::array::from_fn(|from| {
            let opt = &s.opts[remap_option(s, set, from)?];
            let value = opt.def.choices[opt.wanted?].value;
            (1.0..=REMAPPED as f64).contains(&value).then(|| value.round() as u8 - 1)
        })))
    }

    /// Whether `set` has a choice of its own: else it does what is chosen on foot.
    fn own(&self, set: Set) -> bool {
        set == Set::Foot || self.0[set as usize].iter().any(Option::is_some)
    }

    /// What each button presses in `set`: itself where nothing is chosen.
    pub(super) fn presses(&self, set: Set) -> [usize; REMAPPED] {
        let set = if self.own(set) { set } else { Set::Foot };
        std::array::from_fn(|from| self.0[set as usize][from].map_or(from, usize::from))
    }

    /// Button `from` presses `to` in `set` from now on. On foot its own is the
    /// default; a seat's set writes its own, so as to keep its choices apart.
    fn press(&mut self, set: Set, from: usize, to: usize) {
        self.0[set as usize][from] = (set != Set::Foot || from != to).then_some(to as u8);
    }

    /// Before the first change, every seat's set does what is chosen on foot.
    /// From then on each keeps its own: those with nothing chosen are given
    /// what they do now.
    fn keep_apart(&mut self) {
        let foot = self.presses(Set::Foot);
        for &set in &Set::ALL[1..] {
            if !self.own(set) {
                for (from, &to) in foot.iter().enumerate() {
                    self.press(set, from, to);
                }
            }
        }
    }

    /// `action` is done by button `at` alone in `set`. What `at` did before
    /// moves to the buttons that did `action`, so that nothing is left without
    /// a button; when `at` did `action` already, those go back to their own.
    fn move_action(&mut self, set: Set, action: usize, at: usize) {
        if action >= REMAPPED || at >= REMAPPED {
            return;
        }
        let presses = self.presses(set);
        let before = presses[at];
        for from in (0..REMAPPED).filter(|&from| from != at && presses[from] == action) {
            self.press(set, from, if before == action { from } else { before });
        }
        if before != action {
            self.press(set, at, action);
        }
    }

    /// The buttons that do row `a`'s action now, in remapping's order: on foot
    /// for a row of every set.
    pub(super) fn pressing(&self, a: &catalog::PadAction) -> Vec<u8> {
        let presses = self.presses(a.set.unwrap_or_default());
        (0..REMAPPED).filter(|&from| presses[from] == a.button).map(|from| from as u8).collect()
    }

    /// Whether row `a`'s action is on another button than its own, or on more,
    /// in any of its sets.
    pub(super) fn moved(&self, a: &catalog::PadAction) -> bool {
        sets_of(a).iter().any(|&set| {
            let presses = self.presses(set);
            (0..REMAPPED).any(|from| (presses[from] == a.button) != (from == a.button))
        })
    }

    /// Whether any button presses another than its own, in any set.
    pub(super) fn any_moved(&self) -> bool {
        Set::ALL.iter().any(|&set| self.presses(set).iter().enumerate().any(|(from, &to)| from != to))
    }
}

/// Saves what differs from now in one write, then applies it. False on an
/// error, which is reported and changes nothing.
fn commit_layout(s: &mut State, next: &Layout) -> bool {
    let now = Layout::read(s);
    let mut picks: Vec<(usize, Pick)> = Vec::new();
    for set in Set::ALL {
        for from in 0..REMAPPED {
            let to = next.0[set as usize][from];
            if to == now.0[set as usize][from] {
                continue;
            }
            let Some(o) = remap_option(s, set, from).filter(|&o| s.opts[o].env.is_none()) else { continue };
            let pick = to.and_then(|to| {
                let value = f64::from(to) + 1.0;
                s.opts[o].def.choices.iter().position(|c| (c.value - value).abs() < 1e-4)
            });
            picks.push((o, pick));
        }
    }
    if picks.is_empty() {
        return true;
    }
    let choices: Vec<_> = picks.iter()
        .map(|&(o, pick)| {
            let def = s.opts[o].def;
            (def, pick.map_or("default", |i| def.choices[i].text))
        })
        .collect();
    if let Err(e) = save_choices(&s.path, &mut s.file, &choices) {
        tracing::warn!(path = %s.path.display(), %e, "settings: controller buttons not saved");
        s.menu.report(Err("Could not save settings.ini. Check file access and try again.".into()), "");
        return false;
    }
    larp_gpu::settings_applied();
    println!("settings       menu: {} controller button choices written to {}", picks.len(), s.path.display());
    for (o, pick) in picks {
        let opt = &mut s.opts[o];
        (opt.wanted, opt.running) = (pick, pick);
        ours(opt.def, pick.map(|i| opt.def.choices[i].value));
    }
    true
}

/// The action of row `row` is bound to button `at`, counted in the order
/// remapping has, in its sets alone.
pub(super) fn bind_button(s: &mut State, row: u8, at: usize) {
    let Some(a) = pad_action(row) else { return };
    let mut layout = Layout::read(s);
    layout.keep_apart();
    for &set in sets_of(&a) {
        layout.move_action(set, a.button, at);
    }
    if commit_layout(s, &layout) {
        s.menu.report(Ok(()), &format!("{}: {}", a.words.label, remap::name(at)));
    }
}

/// The action of row `row` is back on its own button alone, in its sets.
fn reset_action(s: &mut State, row: u8) {
    s.menu.pending = None;
    let Some(a) = pad_action(row) else { return };
    let mut layout = Layout::read(s);
    if layout.moved(&a) {
        layout.keep_apart();
        for &set in sets_of(&a) {
            layout.move_action(set, a.button, a.button);
        }
        if !commit_layout(s, &layout) {
            return;
        }
    }
    s.menu.report(Ok(()), &format!("{}: {}", a.words.label, remap::name(a.button)));
}

/// Every button presses itself again, in every set, and the seats' sets do
/// what is chosen on foot once more.
fn reset_remaps(s: &mut State) {
    if commit_layout(s, &Layout::DEFAULT) {
        s.menu.report(Ok(()), "Controller buttons reset.");
    }
}

/// Saves the step still waiting, if any. False if that failed.
pub(super) fn flush(s: &mut State) -> bool {
    let Some(p) = s.menu.pending.take() else { return true };
    commit(s, p.item, Some(p.index));
    s.menu.status.as_ref().is_none_or(|s| !s.problem)
}

fn commit(s: &mut State, item: Item, index: Pick) {
    let index = index.filter(|&i| i != DEFAULT);
    match item {
        Item::Control(id) => {
            let result = index.map_or_else(|| controls::reset(id), |i| controls::apply(id, i));
            s.menu.report(result, &format!("{} saved.", controls::words(id).0));
        }
        Item::Option(key) => {
            let Some(o) = s.opts.iter().position(|o| o.def.key == key) else { return };
            change(s, o, index);
        }
        Item::Pad(_) => {}
    }
}

pub(super) fn first_person(s: &mut State) {
    if let Some(i) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson) {
        change(s, i, Some(usize::from(!crate::firstperson::on())));
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
pub(super) fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.env.is_some() || opt.held().is_some() || to.is_some_and(|i| hidden(opt.def, i)) {
        return;
    }
    s.menu.status = None;
    if opt.wanted == to {
        if previews(opt.def) || opt.def.target == Target::PerfOverlay {
            ours(opt.def, opt.written());
        }
        return;
    }
    if shortcut_conflict(opt.def, to.map(|i| opt.def.choices[i].value)) {
        if previews(opt.def) {
            ours(opt.def, opt.written());
        }
        s.menu.report(Err("That key is already in use.".into()), "");
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    let text = to.map_or("default", |i| def.choices[i].text);
    if let Err(e) = save_choice(&s.path, &mut s.file, def, text) {
        // Roll back any live preview to the last saved choice.
        if previews(def) {
            ours(def, opt.written());
        }
        s.menu.report(Err("Could not save settings.ini. Check file access and try again.".into()), "");
        if def.target == Target::PerfOverlay {
            static NOTE: std::sync::Once = std::sync::Once::new();
            NOTE.call_once(|| tracing::warn!(path = %s.path.display(), %e, "Could not save the performance overlay mode"));
        } else {
            tracing::warn!(path = %s.path.display(), %e, "settings: menu choice not saved");
        }
        return;
    }
    opt.wanted = to;
    if def.target == Target::RawReflections {
        crate::settings::note_raw(opt);
    }
    larp_gpu::settings_applied();
    let report = framegen::report(s, def.key);
    let later = waits_for_start(s, &s.opts[o], to);
    let opt = &mut s.opts[o];
    let label = catalog::words(def.key).label;
    let value = to.map_or_else(|| "Default".into(), |i| catalog::choice(def.key, def.choices[i].text));
    let suffix = match &report.tag {
        Some(tag) => format!(" ({tag})"),
        None if later => ", from the next start".into(),
        None => String::new(),
    };
    s.menu.report(Ok(()), &format!("{label}: {value}{suffix}"));
    let saved = format!("written to {}", s.path.display());
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            ours(def, to.map(|i| def.choices[i].value));
            if def.target == Target::Upscaler && s.live && crate::settings::queue_taa_for_switch(&mut s.opts) {
                QUEUED.store(true, std::sync::atomic::Ordering::Release);
            }
            if w == When::Now {
                "at once, by the layer"
            } else {
                "at the title's frame reset, which the layer asks for"
            }.to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        s.opts[o].text(to)
    );
}
