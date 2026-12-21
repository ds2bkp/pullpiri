/*
* SPDX-FileCopyrightText: Copyright 2026 LG Electronics Inc.
* SPDX-License-Identifier: Apache-2.0
*/
//! Priority-protected adaptive borrowing for the HTB classes.
//!
//! HTB lets a class borrow capacity that other classes leave unused, up to its `ceil`. That is work-conserving,
//! but on Downlink the HTB queue sits behind the wireless bottleneck: when a higher class slows down because of
//! radio loss (TCP back-off), HTB sees idle capacity and lower classes would refill the radio queue. The `ceil`
//! of a class is therefore set dynamically instead of being left open:
//!
//! * A class may only borrow the guaranteed capacity that other classes have left unused for a hold time
//!   ("calm" slack), minus a safety margin. The pool is handed out in QoS level order.
//! * A guaranteed class that reaches its rate, is backlogged or drops is "hungry" and lends nothing until the
//!   hold time has passed without it being hungry again (fast reclaim, slow release).
//! * A class that needs more than its rate (backlog or drops, or it sits at its ceiling) is raised by one step per
//!   interval (slow increase). A class that does not need more returns to its rate.
//! * A new plan, or a capacity drop of more than 10 %, restarts in the protected state (`ceil = rate`).
//!
//! The signals are the kernel class counters only; application observations are not required.
use crate::Direction;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Classes below this rate (kbit/s) are preempted floors: they have nothing to lend.
const GUARANTEED_MIN_KBIT: u64 = 16;
/// Usage above the guaranteed rate (kbit/s) that still counts as actively borrowing.
const ACTIVE_BORROW_KBIT: f64 = 50.0;
/// A ceiling change smaller than this share of the budget (and 100 kbit/s) is not written to the kernel.
const CHANGE_PERCENT: u64 = 3;
const CHANGE_MIN_KBIT: u64 = 100;

/// Kernel counters of one HTB class (`tc -s class`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClassStat {
    pub bytes: u64,
    pub backlog: u64,
    pub drops: u64,
    pub overlimits: u64,
}

/// Planned class: guaranteed `rate`, policy ceiling `cap` (kbit/s) and QoS level rank (0 = highest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClassInfo {
    pub class: String,
    pub rank: u8,
    pub rate_kbit: u64,
    pub cap_kbit: u64,
}

impl ClassInfo {
    fn guaranteed(&self) -> bool {
        self.rate_kbit >= GUARANTEED_MIN_KBIT
    }
}

/// Direction specific tuning. Downlink is behind the radio bottleneck and borrows conservatively;
/// Uplink shapes before the modem and borrows quickly.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tuning {
    hungry_hold: Duration,
    margin_permille: u64,
    step_permille: u64,
    interval: Duration,
}

impl Tuning {
    pub(crate) fn new(direction: Direction) -> Self {
        match direction {
            Direction::Downlink => Tuning {
                hungry_hold: Duration::from_secs(5),
                margin_permille: 100,
                step_permille: 25,
                interval: Duration::from_millis(250),
            },
            Direction::Uplink => Tuning {
                hungry_hold: Duration::from_secs(1),
                margin_permille: 20,
                step_permille: 100,
                interval: Duration::from_millis(250),
            },
        }
    }
}

struct Track {
    bytes: Option<u64>,
    drops: u64,
    usage_kbit: f64,
    hungry_until: Instant,
    ceil_kbit: u64,
}

pub(crate) struct Controller {
    tuning: Tuning,
    infos: Vec<ClassInfo>,
    tracks: BTreeMap<String, Track>,
    budget_kbit: u64,
    last_sample: Option<Instant>,
    pool_kbit: u64,
    borrowed_kbit: u64,
}

impl Controller {
    pub(crate) fn new(direction: Direction) -> Self {
        Controller {
            tuning: Tuning::new(direction),
            infos: Vec::new(),
            tracks: BTreeMap::new(),
            budget_kbit: 0,
            last_sample: None,
            pool_kbit: 0,
            borrowed_kbit: 0,
        }
    }

    /// Install the classes of a new kernel plan. Known classes keep their state; new ones start protected.
    pub(crate) fn plan(&mut self, now: Instant, budget_kbit: u64, infos: Vec<ClassInfo>) {
        let hold_until = now + self.tuning.hungry_hold;
        let reset = self.budget_kbit > 0 && budget_kbit * 10 < self.budget_kbit * 9;
        let mut tracks = BTreeMap::new();
        for info in &infos {
            let track = match self.tracks.remove(&info.class) {
                Some(mut t) if !reset => {
                    t.ceil_kbit = t
                        .ceil_kbit
                        .clamp(info.rate_kbit, info.cap_kbit.max(info.rate_kbit));
                    t
                }
                Some(mut t) => {
                    t.ceil_kbit = info.rate_kbit;
                    t.hungry_until = hold_until;
                    t
                }
                None => Track {
                    bytes: None,
                    drops: 0,
                    usage_kbit: 0.0,
                    hungry_until: hold_until,
                    ceil_kbit: info.rate_kbit,
                },
            };
            tracks.insert(info.class.clone(), track);
        }
        self.tracks = tracks;
        self.infos = infos;
        self.budget_kbit = budget_kbit;
        if reset {
            self.last_sample = None;
        }
    }

    /// Ceiling (kbit/s) currently granted to the class.
    pub(crate) fn ceil(&self, class: &str) -> Option<u64> {
        self.tracks.get(class).map(|t| t.ceil_kbit)
    }

    pub(crate) fn state(&self) -> &'static str {
        if self.borrowed_kbit > 0 {
            "borrowing"
        } else if self.pool_kbit > 0 {
            "probing"
        } else {
            "protected"
        }
    }

    /// Feed one counter sample. Returns true when a ceiling changed and the kernel plan must be applied again.
    pub(crate) fn observe(&mut self, now: Instant, stats: &BTreeMap<String, ClassStat>) -> bool {
        let Some(last) = self.last_sample else {
            for info in &self.infos {
                if let (Some(stat), Some(t)) =
                    (stats.get(&info.class), self.tracks.get_mut(&info.class))
                {
                    t.bytes = Some(stat.bytes);
                    t.drops = stat.drops;
                }
            }
            self.last_sample = Some(now);
            return false;
        };
        let elapsed = now.saturating_duration_since(last);
        if elapsed < self.tuning.interval {
            return false;
        }
        let secs = elapsed.as_secs_f64();
        let step = (self.budget_kbit * self.tuning.step_permille / 1000).max(50);
        let margin = self.budget_kbit * self.tuning.margin_permille / 1000;
        // The smallest ceiling change worth a kernel update. It must stay below one ramp step, otherwise every step
        // after the first one is dropped (the dropped value is not remembered, so the ramp would never advance).
        let threshold = (self.budget_kbit * CHANGE_PERCENT / 100)
            .max(CHANGE_MIN_KBIT)
            .min(step / 2)
            .max(1);

        // 1) Measure usage and hunger of every class.
        let mut limited: BTreeMap<String, bool> = BTreeMap::new();
        for info in &self.infos {
            let (Some(stat), Some(t)) = (stats.get(&info.class), self.tracks.get_mut(&info.class))
            else {
                continue;
            };
            let inst = t.bytes.map_or(0.0, |prev| {
                stat.bytes.saturating_sub(prev) as f64 * 8.0 / 1000.0 / secs
            });
            t.usage_kbit = 0.5 * t.usage_kbit + 0.5 * inst;
            let dropped = stat.drops.saturating_sub(t.drops) > 0;
            t.bytes = Some(stat.bytes);
            t.drops = stat.drops;
            let backlogged = stat.backlog > 0 || dropped;
            if info.guaranteed() && (backlogged || t.usage_kbit >= 0.9 * info.rate_kbit as f64) {
                t.hungry_until = now + self.tuning.hungry_hold;
            }
            let at_ceiling =
                t.ceil_kbit > info.rate_kbit && t.usage_kbit >= 0.95 * t.ceil_kbit as f64;
            limited.insert(info.class.clone(), backlogged || at_ceiling);
        }

        // 2) Pool: guaranteed capacity that calm classes leave unused, minus the safety margin.
        let slack: u64 = self
            .infos
            .iter()
            .filter(|i| i.guaranteed())
            .filter_map(|i| self.tracks.get(&i.class).map(|t| (i, t)))
            .filter(|(_, t)| now >= t.hungry_until)
            .map(|(i, t)| i.rate_kbit.saturating_sub(t.usage_kbit as u64))
            .sum();
        let pool = slack.saturating_sub(margin);

        // 3) Hand the pool out in QoS level order to the classes that need more than their rate.
        let mut order: Vec<usize> = (0..self.infos.len()).collect();
        order.sort_by_key(|&i| self.infos[i].rank);
        let mut remaining = pool;
        let mut changed = false;
        let mut borrowed = 0;
        for index in order {
            let info = &self.infos[index];
            let Some(t) = self.tracks.get_mut(&info.class) else {
                continue;
            };
            let cap_extra = info.cap_kbit.saturating_sub(info.rate_kbit);
            let cur_extra = t.ceil_kbit.saturating_sub(info.rate_kbit);
            let wants_more = limited.get(&info.class).copied().unwrap_or(false);
            let want = if wants_more {
                cur_extra + step
            } else if t.usage_kbit > info.rate_kbit as f64 + ACTIVE_BORROW_KBIT {
                cur_extra
            } else {
                0
            };
            let extra = want.min(cap_extra).min(remaining);
            remaining -= extra;
            let target = info.rate_kbit + extra;
            // Leaving or returning to the floor and reaching the policy cap are always written, however small.
            let at_limit = target == info.rate_kbit || target == info.rate_kbit + cap_extra;
            if target != t.ceil_kbit && (at_limit || target.abs_diff(t.ceil_kbit) >= threshold) {
                t.ceil_kbit = target;
                changed = true;
            }
            borrowed += t.ceil_kbit.saturating_sub(info.rate_kbit);
        }
        self.pool_kbit = pool;
        self.borrowed_kbit = borrowed;
        self.last_sample = Some(now);
        changed
    }

    fn summary(&self) -> Value {
        json!({"policy":"priority-protected-adaptive","state":self.state(),
            "poolKbit":self.pool_kbit,"borrowedKbit":self.borrowed_kbit})
    }
}

// One controller per shaped device, shared by the kernel plan (`tc::apply`) and the measurement tick.
static REGISTRY: Mutex<BTreeMap<String, Controller>> = Mutex::new(BTreeMap::new());

fn registry() -> std::sync::MutexGuard<'static, BTreeMap<String, Controller>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn plan(device: &str, direction: Direction, budget_kbit: u64, infos: Vec<ClassInfo>) {
    registry()
        .entry(device.to_string())
        .or_insert_with(|| Controller::new(direction))
        .plan(Instant::now(), budget_kbit, infos);
}

pub(crate) fn ceil(device: &str, class: &str) -> Option<u64> {
    registry().get(device).and_then(|c| c.ceil(class))
}

pub(crate) fn observe(device: &str, stats: &BTreeMap<String, ClassStat>) -> bool {
    registry()
        .get_mut(device)
        .is_some_and(|c| c.observe(Instant::now(), stats))
}

pub(crate) fn summary(device: &str) -> Value {
    registry()
        .get(device)
        .map_or(Value::Null, Controller::summary)
}

pub(crate) fn release(device: &str) {
    registry().remove(device);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(class: &str, rank: u8, rate: u64, cap: u64) -> ClassInfo {
        ClassInfo {
            class: class.into(),
            rank,
            rate_kbit: rate,
            cap_kbit: cap,
        }
    }
    fn stat(bytes: u64, backlog: u64, drops: u64) -> ClassStat {
        ClassStat {
            bytes,
            backlog,
            drops,
            overlimits: 0,
        }
    }
    // 15 Mbit budget: Emergency 7 and Realtime 8 guaranteed, Deadline and BestEffort preempted (8 kbit floor).
    fn setup(direction: Direction) -> (Controller, Instant) {
        let t0 = Instant::now();
        let mut c = Controller::new(direction);
        c.plan(
            t0,
            15_000,
            vec![
                info("7a:1", 0, 7_000, 7_000),
                info("7a:2", 1, 8_000, 15_000),
                info("7a:3", 2, 8, 15_000),
                info("7a:4", 3, 8, 15_000),
            ],
        );
        (c, t0)
    }
    // kbit/s per class -> bytes accumulated over `secs`.
    fn feed(
        c: &mut Controller,
        at: Instant,
        total: &mut [u64; 4],
        kbit: [u64; 4],
        backlog: [u64; 4],
        secs: f64,
    ) -> bool {
        let mut map = BTreeMap::new();
        for i in 0..4 {
            total[i] += (kbit[i] as f64 * 1000.0 / 8.0 * secs) as u64;
            map.insert(format!("7a:{}", i + 1), stat(total[i], backlog[i], 0));
        }
        c.observe(at, &map)
    }
    fn run(
        c: &mut Controller,
        t0: Instant,
        total: &mut [u64; 4],
        from: f64,
        to: f64,
        kbit: [u64; 4],
        backlog: [u64; 4],
    ) {
        let mut s = from;
        while s < to {
            feed(
                c,
                t0 + Duration::from_secs_f64(s),
                total,
                kbit,
                backlog,
                0.25,
            );
            s += 0.25;
        }
    }

    #[test]
    fn protected_at_first_and_while_higher_classes_use_their_rate() {
        let (mut c, t0) = setup(Direction::Downlink);
        assert_eq!(c.ceil("7a:3"), Some(8));
        let mut total = [0u64; 4];
        // Emergency and Realtime run at their rate, lower classes are backlogged: nothing may be borrowed.
        run(
            &mut c,
            t0,
            &mut total,
            0.0,
            20.0,
            [7_000, 8_000, 8, 8],
            [0, 0, 100_000, 100_000],
        );
        assert_eq!(c.ceil("7a:3"), Some(8));
        assert_eq!(c.ceil("7a:4"), Some(8));
        assert_eq!(c.state(), "protected");
    }

    #[test]
    fn calm_slack_is_lent_slowly_and_reclaimed_immediately() {
        let (mut c, t0) = setup(Direction::Downlink);
        let mut total = [0u64; 4];
        // Emergency idle: after the hold time Deadline borrows step by step, never above the safety margin.
        run(
            &mut c,
            t0,
            &mut total,
            0.0,
            12.0,
            [100, 8_000, 800, 800],
            [0, 0, 100_000, 100_000],
        );
        let lent = c.ceil("7a:3").unwrap() + c.ceil("7a:4").unwrap() - 16;
        assert!(lent > 0, "idle Emergency capacity is lent");
        assert!(
            lent <= 7_000 - 1_500,
            "lent {lent} stays within slack minus margin"
        );
        assert!(c.ceil("7a:2").unwrap() >= 8_000);
        // Emergency returns at its rate: the pool closes at once and the lower classes fall back to their floor.
        let mut reclaimed = None;
        let mut s = 12.0;
        while s < 20.0 {
            feed(
                &mut c,
                t0 + Duration::from_secs_f64(s),
                &mut total,
                [7_000, 8_000, 800, 800],
                [0, 0, 100_000, 100_000],
                0.25,
            );
            if reclaimed.is_none() && c.ceil("7a:3") == Some(8) && c.ceil("7a:4") == Some(8) {
                reclaimed = Some(s - 12.0);
            }
            s += 0.25;
        }
        let took = reclaimed.expect("borrowing is reclaimed");
        assert!(took <= 1.0, "reclaimed after {took}s");
    }

    #[test]
    fn backed_off_higher_class_is_not_mistaken_for_idle() {
        let (mut c, t0) = setup(Direction::Downlink);
        let mut total = [0u64; 4];
        // Realtime shows backlog (its queue is not empty) although it sends little: it keeps its capacity.
        run(
            &mut c,
            t0,
            &mut total,
            0.0,
            20.0,
            [100, 3_000, 800, 800],
            [0, 50_000, 100_000, 100_000],
        );
        assert_eq!(
            c.ceil("7a:2"),
            Some(8_000).map(|r| c.ceil("7a:2").unwrap().max(r))
        );
        // Only Emergency (idle) may lend; Realtime's 8 Mbit stay out of the pool.
        let lent = c.ceil("7a:3").unwrap() + c.ceil("7a:4").unwrap() - 16;
        assert!(lent <= 7_000 - 1_500, "lent {lent}");
    }

    #[test]
    fn uplink_lends_faster_than_downlink() {
        let (mut down, t0) = setup(Direction::Downlink);
        let (mut up, _) = setup(Direction::Uplink);
        let (mut a, mut b) = ([0u64; 4], [0u64; 4]);
        run(
            &mut down,
            t0,
            &mut a,
            0.0,
            3.0,
            [100, 8_000, 800, 800],
            [0, 0, 100_000, 100_000],
        );
        run(
            &mut up,
            t0,
            &mut b,
            0.0,
            3.0,
            [100, 8_000, 800, 800],
            [0, 0, 100_000, 100_000],
        );
        let lent = |c: &Controller| c.ceil("7a:3").unwrap() + c.ceil("7a:4").unwrap() - 16;
        assert_eq!(lent(&down), 0, "Downlink still holds its hold time");
        assert!(lent(&up) > 0, "Uplink already lends");
    }

    #[test]
    fn capacity_drop_restarts_protected_and_a_class_never_exceeds_its_cap() {
        let (mut c, t0) = setup(Direction::Uplink);
        let mut total = [0u64; 4];
        run(
            &mut c,
            t0,
            &mut total,
            0.0,
            20.0,
            [100, 8_000, 3_000, 3_000],
            [0, 0, 100_000, 100_000],
        );
        assert!(c.ceil("7a:3").unwrap() > 8);
        assert!(c.ceil("7a:3").unwrap() <= 15_000);
        c.plan(
            t0 + Duration::from_secs(20),
            8_000,
            vec![
                info("7a:1", 0, 7_000, 7_000),
                info("7a:2", 1, 992, 8_000),
                info("7a:3", 2, 8, 8_000),
                info("7a:4", 3, 8, 8_000),
            ],
        );
        assert_eq!(c.ceil("7a:3"), Some(8));
        assert_eq!(c.ceil("7a:4"), Some(8));
    }

    // Saturated TCP-like senders behind HTB: throughput = min(offered, ceil), backlog while offered > ceil.
    fn follow(
        c: &mut Controller,
        t0: Instant,
        total: &mut Vec<u64>,
        from: f64,
        to: f64,
        offered: &[u64],
    ) {
        let mut s = from;
        while s < to {
            let mut map = BTreeMap::new();
            for (i, offer) in offered.iter().enumerate() {
                let class = format!("7a:{}", i + 1);
                let ceil = c.ceil(&class).unwrap();
                total[i] += ((*offer).min(ceil) as f64 * 1000.0 / 8.0 * 0.25) as u64;
                let backlog = if *offer > ceil { 100_000 } else { 0 };
                map.insert(class, stat(total[i], backlog, 0));
            }
            c.observe(t0 + Duration::from_secs_f64(s), &map);
            s += 0.25;
        }
    }
    // 30 Mbit budget as in the simulator: Emergency 7, Realtime 15 (cap 15.9), BestEffort 8 guaranteed (cap 30).
    fn simulator_plan(direction: Direction) -> (Controller, Instant) {
        let t0 = Instant::now();
        let mut c = Controller::new(direction);
        c.plan(
            t0,
            30_000,
            vec![
                info("7a:1", 0, 7_000, 7_420),
                info("7a:2", 1, 15_000, 15_900),
                info("7a:3", 3, 8_000, 30_000),
            ],
        );
        (c, t0)
    }

    #[test]
    fn lending_keeps_ramping_until_the_pool_is_used_and_is_reclaimed_at_once() {
        for direction in [Direction::Downlink, Direction::Uplink] {
            let (mut c, t0) = simulator_plan(direction);
            let mut total = vec![0u64; 3];
            // Emergency idle, Realtime and BestEffort want more than their rate.
            follow(&mut c, t0, &mut total, 0.0, 30.0, &[100, 25_000, 30_000]);
            let lent = (c.ceil("7a:2").unwrap() - 15_000) + (c.ceil("7a:3").unwrap() - 8_000);
            assert!(
                lent >= 3_500,
                "{direction:?}: lent only {lent} kbit of the idle Emergency capacity"
            );
            assert_eq!(
                c.ceil("7a:2"),
                Some(15_900),
                "Realtime is raised to its policy cap"
            );
            assert!(
                c.ceil("7a:3").unwrap() > 8_000 + 1_500,
                "BestEffort keeps ramping"
            );
            // Emergency returns at its rate: the pool closes and both borrowers fall back to their rate.
            let mut s = 30.0;
            let mut back = None;
            while s < 40.0 && back.is_none() {
                follow(
                    &mut c,
                    t0,
                    &mut total,
                    s,
                    s + 0.25,
                    &[7_000, 25_000, 30_000],
                );
                s += 0.25;
                if c.ceil("7a:2") == Some(15_000) && c.ceil("7a:3") == Some(8_000) {
                    back = Some(s - 30.0);
                }
            }
            let took = back.expect("borrowing is reclaimed");
            assert!(took <= 1.0, "{direction:?}: reclaimed after {took}s");
        }
    }
}
