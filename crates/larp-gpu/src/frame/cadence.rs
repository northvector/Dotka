//! Split one blocking flip deadline between the title and the direct presenter.
//! The FLIP clock remains the only phase anchor. A gate is consumed by one
//! queue present, even if that call subsequently skips the swap chain.

use super::{Clock, FLIP, FrameClock, Pacing, Plan, S_OK, clock, interval_of, wait_for_deadline};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const GAP: Duration = Duration::from_millis(250);
const MIN: Duration = Duration::from_millis(1);
const MAX: Duration = Duration::from_millis(6);
const MARGIN: Duration = Duration::from_micros(300);
const INITIAL: Duration = Duration::from_millis(4);
// Keep gate_overruns comparable with earlier logs, even for recoverable jitter.
const REPORT_OVERRUN: Duration = Duration::from_micros(100);

fn wake_tolerance(interval: Duration) -> Duration {
    // Recover at most 3% of a frame, with a 32.833 ms floor at 30 FPS.
    (interval * 3 / 100).min(Duration::from_micros(500))
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::perf_flags::env_default_on("LARP_PRESENT_GATE", "pace direct presents"))
}

// Preserve the title ABI in microseconds. Only refine known rounded periods
// on the blocking flip clock (under 0.5 ns of rounding per frame).
fn precise_period(period: Duration) -> Duration {
    let fps = (1_000_000 + period.as_micros() / 2) / period.as_micros();
    if fps > 0 && interval_of(fps as u32) == period {
        Duration::from_nanos(((1_000_000_000 + fps / 2) / fps) as u64)
    } else {
        period
    }
}

impl Clock {
    pub(super) fn plan_gated(
        &mut self,
        now: Instant,
        interval: Duration,
        last: u64,
        limit: Duration,
        pacing: Pacing,
    ) -> Plan {
        // Restart uses the greatest tick across all events. If origin was
        // ahead, that tick is the new epoch, not a missed flip to pay out.
        self.plan_with_rebase(now, precise_period(interval), last.max(self.first), limit, pacing)
    }
}

#[derive(Default)]
pub(super) struct Cadence {
    pending: Option<Gate>,
    last: Option<Instant>,
    generated: u32,
    peak: Duration,
}

impl Cadence {
    pub(super) fn begin(&mut self, now: Instant, interval: Duration, direct: bool, generated: u32) -> Option<Duration> {
        if !direct || interval < Duration::from_millis(4) {
            *self = Self::default();
            return None;
        }
        if self.pending.take().is_some()
            || self.generated != generated
            || self.last.is_none_or(|last| now.saturating_duration_since(last) > GAP)
        {
            self.peak = INITIAL;
            self.generated = generated;
        }
        // Allow a 4 ms copy at 120 FPS while keeping the reserve below one frame.
        Some((self.peak + MARGIN).clamp(MIN, MAX.min(interval * 55 / 100)))
    }

    fn observe(&mut self, work: Duration, at: Instant) {
        // Follow increases immediately but shed isolated spikes gradually.
        // Clamp the sample too, so a stall can't pin the reserve for seconds.
        self.peak = work.max(self.peak - self.peak / 500).min(MAX - MARGIN);
        self.last = Some(at);
    }
}

pub(super) struct Split {
    pub(super) release_at: Instant,
    deadline: Instant,
    reserve: Duration,
}

impl Split {
    pub(super) fn new(start: Instant, plan: &Plan, reserve: Option<Duration>) -> Option<Self> {
        if plan.poll || plan.hr != S_OK {
            return None;
        }
        let reserve = reserve?;
        let deadline = start.checked_add(plan.target)?;
        let release_at = deadline.checked_sub(reserve.min(plan.planned))?;
        Some(Self {
            release_at,
            deadline,
            reserve,
        })
    }

    pub(super) fn released(self, generation: u64, flip: &mut Plan) -> Gate {
        let planned = self.deadline - self.release_at;
        let extra = flip.extra.min(planned);
        let plan = Plan {
            planned,
            extra,
            ..*flip
        };
        flip.extra -= extra;
        Gate {
            generation,
            plan,
            deadline: self.deadline,
            // Count coarse timer oversleep as part of the reserve needed
            // to reach the gate, along with the copy and submission work.
            released: self.release_at,
            reserve: self.reserve,
        }
    }
}

pub(crate) struct Gate {
    generation: u64,
    plan: Plan,
    deadline: Instant,
    released: Instant,
    reserve: Duration,
}

impl FrameClock {
    fn owns(&self, gate: &Gate) -> bool {
        self.timer.as_ref().is_some_and(|t| t.generation == gate.generation)
            && self.last[FLIP as usize] == gate.plan.tick
    }

    pub(super) fn arm_gate(&mut self, gate: Gate) -> bool {
        if !self.owns(&gate) {
            return false;
        }
        self.timer.as_mut().unwrap().cadence.pending = Some(gate);
        true
    }

    fn finish_gate(&mut self, gate: &Gate, ready: Instant, entry: Instant) {
        if !self.owns(gate) {
            return;
        }
        let timer = self.timer.as_mut().unwrap();
        timer.clocks[FLIP as usize] = Clock {
            start: gate.anchor(ready, entry, timer.interval),
            first: gate.plan.tick,
        };
        if entry.saturating_duration_since(gate.released) > GAP {
            timer.cadence = Cadence::default();
            // A pause inside preparation would otherwise be invisible to
            // the next adaptive arrival, whose anchor is this very entry.
            if timer.pacer.take().is_some() {
                super::framepace::ADAPTIVE_HOLDING.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        }
        timer
            .cadence
            .observe(ready.saturating_duration_since(gate.released), entry);
        // Pair the adaptive sample with the final release, never D - R.
        // A racing next flip can own this lock: never block under CLOCK.
        if let Some(owner) = &timer.pacer
            && let Ok(mut pacer) = owner.try_lock()
        {
            pacer.presented(timer.clocks[FLIP as usize].start);
        }
    }
}

// Only a fast negative check. CLOCK serializes all writes to this flag
// and owns the gate itself, including across live cap changes.
pub(super) static GATE_ARMED: AtomicBool = AtomicBool::new(false);

pub(crate) fn take_gate() -> Option<Gate> {
    if !GATE_ARMED.load(Ordering::Relaxed) {
        return None;
    }
    let mut clock = clock();
    GATE_ARMED.store(false, Ordering::Relaxed);
    clock.timer.as_mut()?.cadence.pending.take()
}

impl Gate {
    fn anchor(&self, ready: Instant, entry: Instant, interval: Duration) -> Instant {
        // Bounded wake jitter stays on the original grid. Late work and
        // larger oversleeps start a fresh period with no catch-up credit.
        if ready <= self.deadline && entry.saturating_duration_since(self.deadline) <= wake_tolerance(interval) {
            self.deadline
        } else {
            entry
        }
    }

    pub(crate) fn wait(self, order: &mut Option<MutexGuard<'_, ()>>) -> Option<Arrival> {
        if !clock().owns(&self) {
            return None;
        }
        Some(self.wait_at(order, Instant::now(), |deadline| {
            wait_for_deadline(deadline, super::WaitMode::Precise)
        }))
    }

    fn wait_at(
        self,
        order: &mut Option<MutexGuard<'_, ()>>,
        ready: Instant,
        wait_until: impl FnOnce(Instant) -> (Duration, Duration),
    ) -> Arrival {
        let mut wait = (Duration::ZERO, Duration::ZERO);
        if ready < self.deadline {
            // The copy has been sent. Nothing after this point needs to
            // reacquire guest order while holding the presenter mutex.
            drop(order.take());
            wait = wait_until(self.deadline);
        }
        Arrival {
            gate: self,
            ready,
            wait,
        }
    }
}

pub(crate) struct Arrival {
    gate: Gate,
    ready: Instant,
    wait: (Duration, Duration),
}

impl Arrival {
    pub(crate) fn finish(self, entry: Instant, accepted: bool, stats: &mut GateStats) {
        let Self {
            gate,
            ready,
            wait: (blocked, late),
        } = self;
        if accepted {
            clock().finish_gate(&gate, ready, entry);
        }
        if !blocked.is_zero() {
            gate.plan.report_cap_wait(FLIP, blocked, late);
        }
        stats
            .work_us
            .push(ready.saturating_duration_since(gate.released).as_micros() as u64);
        stats.held += usize::from(ready < gate.deadline);
        stats.late += usize::from(ready > gate.deadline);
        stats.overruns +=
            usize::from(ready <= gate.deadline && entry.saturating_duration_since(gate.deadline) > REPORT_OVERRUN);
        stats.reserve = gate.reserve;
    }
}

#[derive(Default)]
pub(crate) struct GateStats {
    work_us: Vec<u64>,
    held: usize,
    late: usize,
    overruns: usize,
    reserve: Duration,
}

impl GateStats {
    pub(crate) fn report(&mut self) {
        if self.work_us.is_empty() {
            return;
        }
        self.work_us.sort_unstable();
        let ms = |pct: usize| self.work_us[((self.work_us.len() - 1) * pct + 50) / 100] as f64 / 1000.0;
        tracing::info!(
            flip_to_present_ms = ms(50),
            flip_to_present_p95_ms = ms(95),
            gate_held = self.held,
            gate_late = self.late,
            gate_overruns = self.overruns,
            reserve_ms = self.reserve.as_secs_f64() * 1000.0,
            "frame pacing: flip release to gate arrival"
        );
        self.work_us.clear();
        self.held = 0;
        self.late = 0;
        self.overruns = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{TIMEOUT, Timer, apply_live_fps, wait};
    use std::sync::Mutex;

    const PACED: Pacing = Pacing {
        replay: false,
        rebase: true,
        catch_up: false,
        adaptive: false,
    };
    const INDEX: usize = FLIP as usize;
    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn at(start: Instant, fps: u32) -> FrameClock {
        FrameClock {
            timer: Some(Timer::new(start, interval_of(fps), 0)),
            ..Default::default()
        }
    }

    // Exercise the production tick selection, both deadline stages and
    // publication, with simulated wake and DXGI entry timestamps.
    fn flip(clock: &mut FrameClock, now: Instant, enabled: bool) -> (Instant, Option<Gate>) {
        flip_with_delay(clock, now, enabled, Duration::ZERO)
    }

    fn flip_with_delay(
        clock: &mut FrameClock,
        now: Instant,
        enabled: bool,
        delay: Duration,
    ) -> (Instant, Option<Gate>) {
        let last = clock.last[INDEX];
        let timer = clock.timer.as_mut().unwrap();
        let reserve = timer.cadence.begin(now, timer.interval, enabled, 0);
        let generation = timer.generation;
        let c = &mut timer.clocks[INDEX];
        let start = c.start;
        let mut p = if reserve.is_some() {
            c.plan_gated(now, timer.interval, last, MS(1000), PACED)
        } else {
            c.plan_with_rebase(now, timer.interval, last, MS(1000), PACED)
        };
        let split = Split::new(start, &p, reserve);
        let release = split.as_ref().map_or(start + p.target, |s| s.release_at) + delay;
        clock.complete(INDEX, generation, &p, now);
        if let Some(split) = split {
            clock.arm_gate(split.released(generation, &mut p));
        }
        (release, clock.timer.as_mut().unwrap().cadence.pending.take())
    }

    fn present(clock: &mut FrameClock, now: Instant, work: Duration, oversleep: Duration) -> Instant {
        let (release, gate) = flip(clock, now, true);
        present_at_gate(clock, gate.unwrap(), release + work, oversleep)
    }

    fn present_at_gate(clock: &mut FrameClock, gate: Gate, ready: Instant, oversleep: Duration) -> Instant {
        let mut entry = ready;
        let arrival = gate.wait_at(&mut None, ready, |deadline| {
            entry = deadline + oversleep;
            (entry - ready, oversleep)
        });
        clock.finish_gate(&arrival.gate, ready, entry);
        entry
    }

    #[test]
    fn variable_copy_work_disappears_at_present_for_ten_minutes() {
        for fps in [20, 30, 40, 60, 120] {
            let start = Instant::now();
            let mut clock = at(start, fps);
            let period = precise_period(interval_of(fps));
            let mut prev = start;
            for i in 0..fps * 600 {
                let work = Duration::from_micros([500, 4000, 1030, 2075, 3300, 700][i as usize % 6]);
                let entry = present(&mut clock, prev + MS(2), work, Duration::ZERO);
                assert_eq!(entry - prev, period, "fps={fps}, frame={i}");
                prev = entry;
            }
            assert!((prev - start).abs_diff(Duration::from_secs(600)) < Duration::from_micros(30));
        }
    }

    #[test]
    fn three_ms_of_copy_work_holds_120_fps() {
        let start = Instant::now();
        let mut clock = at(start, 120);
        let period = precise_period(interval_of(120));
        let mut prev = start;
        for n in 1..=120 * 600 {
            prev = present(&mut clock, prev + MS(2), MS(3), Duration::ZERO);
            assert_eq!(prev, start + period * n);
        }
    }

    #[test]
    fn reserve_includes_coarse_flip_oversleep_at_thirty_fps() {
        let start = Instant::now();
        let mut clock = at(start, 30);
        let period = precise_period(interval_of(30));
        let mut prev = start;
        // Run well past decay of the initial 4 ms estimate. The reserve
        // must cover both the 1 ms late wake and the 1 ms copy.
        for n in 1..=30 * 600 {
            let (wake, gate) = flip_with_delay(&mut clock, prev + MS(2), true, MS(1));
            prev = present_at_gate(&mut clock, gate.unwrap(), wake + MS(1), Duration::ZERO);
            assert_eq!(prev, start + period * n, "frame {n}");
        }
        let (_, gate) = flip(&mut clock, prev + MS(2), true);
        assert_eq!(gate.unwrap().reserve, MS(2) + MARGIN);
    }

    #[test]
    fn steady_coarse_wakes_hold_thirty_fps_without_short_frames() {
        let start = Instant::now();
        let mut clock = at(start, 30);
        let period = precise_period(interval_of(30));
        let jitter = Duration::from_micros(400);
        let first = present(&mut clock, start, MS(1), jitter);
        let mut prev = first;
        let frames = 30 * 600;
        for _ in 0..frames {
            let entry = present(&mut clock, prev + MS(1), MS(1), jitter);
            assert_eq!(entry - prev, period);
            prev = entry;
        }
        let fps = f64::from(frames) / (prev - first).as_secs_f64();
        assert!((fps - 30.0).abs() < 0.00001, "average {fps} FPS");
        let on_time = present(&mut clock, prev + MS(1), MS(1), Duration::ZERO);
        assert_eq!(on_time - prev, period - jitter);
        assert!(on_time - prev >= Duration::from_micros(32_830));
    }

    #[test]
    fn a_stall_at_thirty_fps_leaves_a_full_period_before_the_next_present() {
        let start = Instant::now();
        let mut clock = at(start, 30);
        let period = precise_period(interval_of(30));
        let mut prev = start;
        for us in [800, 1_300, 1_400] {
            let stall = Duration::from_micros(us);
            let late = present(&mut clock, prev + MS(1), MS(1), stall);
            assert_eq!(late - prev, period + stall);
            prev = present(&mut clock, late + MS(1), MS(1), Duration::ZERO);
            assert_eq!(prev - late, period);
        }
    }

    #[test]
    fn reserve_is_capped_at_55_percent_of_a_frame_or_six_ms() {
        let now = Instant::now();
        for (fps, cap) in [
            (30, MS(6)),
            (40, MS(6)),
            (60, MS(6)),
            (120, Duration::from_nanos(4_583_150)),
        ] {
            let mut c = Cadence::default();
            let interval = interval_of(fps);
            c.observe(MS(20), now);
            assert_eq!(c.begin(now, interval, true, 0), Some(cap));
        }
    }

    #[test]
    fn late_work_timer_oversleep_and_loading_gaps_never_give_catch_up_credit() {
        for fps in [30, 40, 60, 120] {
            let start = Instant::now();
            let mut clock = at(start, fps);
            let period = precise_period(interval_of(fps));
            let mut prev = start;
            for (arrival, work, wake) in [(1, 7, 0), (1, 1, 2), (60, 2, 0), (2000, 1, 0), (1, 350, 0)] {
                let late = present(&mut clock, prev + MS(arrival), MS(work), MS(wake));
                assert!(late > prev + period);
                if MS(arrival) > period {
                    assert_eq!(late, prev + MS(arrival + work));
                }
                prev = late;
                for _ in 0..3 {
                    let next = present(&mut clock, prev + MS(1), MS(1), Duration::ZERO);
                    assert_eq!(next - prev, period);
                    prev = next;
                }
            }
        }
    }

    #[test]
    fn small_timer_noise_keeps_phase_but_even_a_slightly_late_arrival_reanchors() {
        let start = Instant::now();
        let mut clock = at(start, 30);
        let t = precise_period(interval_of(30));
        let noise = Duration::from_micros(50);
        let mut prev = start;
        for n in 1..=10_000 {
            prev = present(&mut clock, prev + MS(1), MS(1), noise);
            assert_eq!(prev, start + t * n + noise);
        }
        let (_, gate) = flip(&mut clock, prev + MS(1), true);
        let gate = gate.unwrap();
        let late = gate.deadline + noise;
        assert_eq!(gate.anchor(late, late, interval_of(30)), late);
    }

    #[test]
    fn only_bounded_wake_jitter_can_shorten_the_next_interval() {
        for (fps, bound) in [
            (20, 500_000),
            (30, 500_000),
            (40, 500_000),
            (60, 500_000),
            (120, 249_990),
        ] {
            let start = Instant::now();
            let mut clock = at(start, fps);
            let period = precise_period(interval_of(fps));
            let tolerance = Duration::from_nanos(bound);
            let late = present(&mut clock, start, MS(1), tolerance);
            let next = present(&mut clock, late, MS(1), Duration::ZERO);
            assert_eq!(next - late, period - tolerance);
            let missed = present(&mut clock, next, MS(1), tolerance + Duration::from_nanos(1));
            assert_eq!(present(&mut clock, missed, MS(1), Duration::ZERO) - missed, period);
        }
    }

    #[test]
    fn reserve_learns_in_both_directions_and_forgets_after_a_gap_or_generator_change() {
        let mut c = Cadence::default();
        let now = Instant::now();
        let t = interval_of(30);
        let cold = c.begin(now, t, true, 0).unwrap();
        c.observe(MS(40), now);
        assert_eq!(c.begin(now, t, true, 0), Some(MAX));
        for _ in 0..2000 {
            c.observe(Duration::from_micros(500), now);
        }
        assert_eq!(c.begin(now + GAP, t, true, 0), Some(MIN));
        assert_eq!(c.begin(now + GAP + MS(1), t, true, 0), Some(cold));
        c.observe(MS(5), now);
        assert_eq!(c.begin(now, t, true, 0), Some(MS(5) + MARGIN));
        assert_eq!(c.begin(now, t, true, 1), Some(cold));
        assert!(c.begin(now, interval_of(120), true, 1).unwrap() < MS(5));
    }

    #[test]
    fn a_live_cap_change_retires_the_old_flip_and_starts_a_new_interval() {
        let start = Instant::now();
        let mut clock = at(start, 30);
        let (_, mut gate) = flip(&mut clock, start, true);
        for fps in [40, 60, 120, 30, 1000] {
            let old = gate.take().unwrap();
            if fps != 1000 {
                clock.last[0] = clock.last[INDEX] + 2;
            }
            clock.apply(Some(fps), None, 1);
            let restart = clock.timer.as_ref().unwrap().clocks[INDEX].start;
            assert!(!clock.owns(&old));
            clock.finish_gate(&old, restart + MS(4), restart + MS(8));
            let (release, next) = flip(&mut clock, restart, true);
            if fps == 1000 {
                assert!(next.is_none());
                assert_eq!(release, restart + MS(1));
            } else {
                assert_eq!(
                    next.as_ref().unwrap().deadline,
                    restart + precise_period(interval_of(fps))
                );
            }
            gate = next;
        }
    }

    #[test]
    fn flip_poll_preserves_the_gate_and_uncapping_disarms_it() {
        if crate::descriptor::stage::run_isolated_with(
            "frame::cadence::tests::flip_poll_preserves_the_gate_and_uncapping_disarms_it",
            |cmd| {
                cmd.env("LARP_PRESENT_GATE", "1").env_remove("LARP_FRAME_CATCH_UP");
            },
        ) {
            return;
        }
        let flip_wait = |timeout| {
            wait(
                std::ptr::null(),
                FLIP,
                timeout,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
            )
        };
        apply_live_fps(Some(30));
        assert_eq!(flip_wait(100), S_OK);
        assert!(GATE_ARMED.load(Ordering::Relaxed));
        assert_eq!(flip_wait(0), TIMEOUT);
        let gate = take_gate().expect("poll discarded the gate");
        assert!(clock().owns(&gate));
        assert!(!GATE_ARMED.load(Ordering::Relaxed));
        assert!(take_gate().is_none());

        assert_eq!(flip_wait(100), S_OK);
        assert!(GATE_ARMED.load(Ordering::Relaxed));
        apply_live_fps(Some(1000));
        assert!(!GATE_ARMED.load(Ordering::Relaxed));
        assert_eq!(flip_wait(100), S_OK);
        assert!(!GATE_ARMED.load(Ordering::Relaxed));
        // Already holding CLOCK: taking it again would deadlock this child.
        let _clock = clock();
        assert!(take_gate().is_none());
    }

    #[test]
    fn opt_out_reproduces_legacy_jitter_and_polls_never_split() {
        let start = Instant::now();
        let t = interval_of(30);
        let mut clock = at(start, 30);
        let enabled = crate::perf_flags::default_on_flag(Some("0"));
        let (a, first) = flip(&mut clock, start, enabled);
        let (b, second) = flip(&mut clock, a + MS(5), enabled);
        assert!(first.is_none() && second.is_none());
        assert_eq!((a, b), (start + t, start + t * 2));
        assert!(b + MS(1) - (a + MS(4)) < MS(32));
        let mut c = Clock { start, first: 0 };
        for (elapsed, hr) in [(0, TIMEOUT), (30, S_OK)] {
            let p = c.plan_with_rebase(start + MS(elapsed), t, 0, MS(5), PACED);
            assert_eq!(p.hr, hr);
            assert!(Split::new(start, &p, Some(MAX)).is_none());
        }
    }

    #[test]
    fn adaptive_extension_shares_the_deadline_and_is_credited_only_once() {
        let start = Instant::now();
        let mut c = Clock { start, first: 0 };
        let mut plan = c.plan_gated(start, MS(25), 0, MS(26), PACED);
        plan.hold(MS(30), MS(26));
        let split = Split::new(start, &plan, Some(MS(4))).unwrap();
        assert_eq!(split.release_at, start + MS(22));
        let gate = split.released(0, &mut plan);
        assert_eq!(gate.deadline, start + MS(26));
        assert_eq!(plan.wait_parts_us(MS(22), Duration::ZERO), (22_000, 0));
        // 2 ms of host work between the waits, then 1 ms native and 1 ms adaptive.
        assert_eq!(gate.plan.wait_parts_us(MS(2), Duration::ZERO), (1000, 1000));
    }

    #[test]
    fn no_reserve_on_visibility_return_still_anchors_the_next_flip() {
        let start = Instant::now();
        let mut clock = at(start, 30);
        let t = precise_period(interval_of(30));
        let mut plan = clock.timer.as_mut().unwrap().clocks[INDEX].plan_gated(start, interval_of(30), 0, MS(40), PACED);
        clock.complete(INDEX, 0, &plan, start);
        let split = Split::new(start, &plan, Some(Duration::ZERO)).unwrap();
        assert_eq!(split.release_at, start + t);
        let entry = start + t + MS(5);
        let gate = split.released(0, &mut plan);
        let arrival = gate.wait_at(&mut None, entry, |_| panic!("unexpected second wait"));
        clock.finish_gate(&arrival.gate, entry, entry);
        assert_eq!(present(&mut clock, entry + MS(1), MS(2), Duration::ZERO), entry + t);
    }

    #[test]
    fn order_is_available_to_a_submitter_during_the_final_wait() {
        let start = Instant::now();
        let (release, gate) = flip(&mut at(start, 30), start, true);
        let mutex = Mutex::new(());
        let mut order = Some(mutex.lock().unwrap());
        let ready = release + MS(1);
        gate.unwrap().wait_at(&mut order, ready, |deadline| {
            assert!(mutex.try_lock().is_ok());
            (deadline - ready, Duration::ZERO)
        });
        assert!(order.is_none());
    }
}
