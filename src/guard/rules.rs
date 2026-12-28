//! What owl-guard decides, without a Mac: when the Touch Bar is lit and dark, when it goes back to
//! macOS, and when Owl counts as hanging.
use super::{Effect, Tell, Trouble, Wish};

/// The Touch Bar and what has to be known around it.
pub trait Bar {
    /// Reserves the bar for this program and leaves a mark. False while another one has it.
    fn claim(&mut self) -> bool;
    /// Removes the mark and lets others have it.
    fn unclaim(&mut self);
    fn lit(&mut self) -> bool;
    fn nits(&mut self) -> i64;
    /// Seconds since the last input.
    fn idle(&mut self) -> f64;
    fn lid_closed(&mut self) -> bool;
    /// 0 to 1.
    fn level(&mut self) -> Option<f64>;
    /// The level that looks like the light there is now. While macOS has the bar, `level` may be
    /// an old one.
    fn shown(&mut self) -> f64;
    fn automatic(&mut self) -> bool;
    fn set_automatic(&mut self, on: bool) -> bool;
    fn set_level(&mut self, level: f64) -> bool;
    /// At once, to the full level.
    fn light(&mut self);
    /// Down to a part of the level.
    fn dim(&mut self, secs: f32, part: f32);
    fn switch_off(&mut self, secs: f32);
}

/// Seconds the Mac was awake, and seconds it slept, since some moment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moment {
    pub awake: f64,
    pub slept: f64,
}

/// Nothing is due. Events still come at any time.
const LONG: f64 = 3600.0;
/// After waking the bar is left alone for this long.
const SETTLE: f64 = 5.0;
/// Taking over from macOS.
const TAKE: f64 = 0.4;
const FRAME: f64 = 0.016;
const SOFT: f64 = 0.4;
const SOFT_PART: f32 = 0.5;
const FADE: f64 = 0.6;
/// The panel needs a moment before it says what it was told.
const LAG: f64 = 0.3;
/// macOS does not dim the bar before this much time without input.
const DIMS: f64 = 25.0;
const DIM_LOOK: f64 = 0.5;
/// By then macOS has switched the bar off itself, and lights it again on input.
const MACOS_OFF: f64 = 80.0;
/// How fast input lights a bar that went dark before macOS would have done it.
const LOOK: f64 = 0.1;
/// The panel tells when it is lit. This is in case it does not.
const LOOK_LIT: f64 = 1.0;
/// Within an effect, and what input may be off by.
const CLOSE: f64 = 0.05;
const SLOW: f64 = 5.0;
const PREVIEW_DARK: f64 = 1.0;
const RETRY: f64 = 10.0;
/// How long the bar stays with macOS after it was lit again by hand.
const REST: f64 = 20.0;
/// So many changes by others within this time are no accident.
const CONTESTED: usize = 3;
const CONTESTED_IN: f64 = 600.0;
const FLICKERS: usize = 10;
const FLICKERS_IN: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// macOS has the bar.
    Free,
    Taking {
        from: f64,
        at: f64,
    },
    Lit {
        at: f64,
    },
    /// The effect runs.
    Ending {
        at: f64,
        until: f64,
    },
    /// `ours`: macOS did not switch it off, so it does not light it on input either.
    Dark {
        at: f64,
        ours: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Preview {
    No,
    /// The bar has to be lit first.
    Asked,
    Running,
}

pub struct Rules {
    wish: Wish,
    here: bool,
    leaving: bool,
    preview: Preview,
    relight: bool,
    answer_at: Option<f64>,
    stopped: bool,
    busy: bool,
    phase: Phase,
    slept: f64,
    settled_at: f64,
    woke: bool,
    /// Not taken before.
    rest_until: f64,
    /// How bright the bar was before macOS could have dimmed it.
    bright: Option<i64>,
    checked: f64,
    /// When the panel was looked at while the bar is dark.
    looked: f64,
    changes: Vec<f64>,
    flickers: Vec<f64>,
}

impl Rules {
    pub fn new(now: Moment) -> Self {
        Self {
            wish: Wish::default(),
            here: true,
            leaving: false,
            preview: Preview::No,
            relight: false,
            answer_at: None,
            stopped: false,
            busy: false,
            phase: Phase::Free,
            slept: now.slept,
            settled_at: now.awake,
            woke: false,
            rest_until: now.awake,
            bright: None,
            checked: now.awake,
            looked: f64::NEG_INFINITY,
            changes: Vec::new(),
            flickers: Vec::new(),
        }
    }

    pub fn set(&mut self, wish: Wish) {
        if !wish.on {
            self.stopped = false;
            self.changes.clear();
            self.flickers.clear();
        }
        self.wish = Wish {
            level: wish.level.min(100),
            off_after: wish.off_after.max(5),
            ..wish
        };
        // The new level is set with the next step.
        self.checked = f64::NEG_INFINITY;
    }

    pub fn here(&mut self, here: bool) {
        self.here = here;
    }

    pub fn preview(&mut self) {
        if self.wish.level > 0 && self.preview == Preview::No {
            self.preview = Preview::Asked;
        }
    }

    pub fn relight(&mut self) {
        self.relight = true;
    }

    /// The panel went on or off.
    pub fn panel(&mut self) {
        self.looked = f64::NEG_INFINITY;
    }

    /// Gives the bar back with the next step that may touch it.
    pub fn leave(&mut self) {
        self.leaving = true;
    }

    /// Whether macOS has the bar.
    pub fn free(&self) -> bool {
        self.phase == Phase::Free
    }

    fn target(&self) -> f64 {
        f64::from(self.wish.level) / 100.0
    }

    /// Does what is due and says after how many seconds to come back, if nothing happens before.
    pub fn step(&mut self, now: Moment, bar: &mut impl Bar, tell: &mut Vec<Tell>) -> f64 {
        let t = now.awake;
        if now.slept - self.slept > 1.0 {
            self.settled_at = t + SETTLE;
            self.woke = true;
        }
        self.slept = now.slept;
        if t < self.settled_at {
            return self.settled_at - t;
        }
        if self.leaving || !self.here {
            self.give_back(bar);
            self.preview = Preview::No;
            return LONG;
        }
        if std::mem::take(&mut self.relight) {
            if self.free() && !bar.claim() {
                self.say_busy(true, tell);
                tell.push(Tell::Relit(bar.lit()));
            } else {
                bar.set_automatic(true);
                bar.light();
                bar.unclaim();
                self.phase = Phase::Free;
                self.rest_until = t + REST;
                self.answer_at = Some(t + LAG);
            }
        }
        let mut next = LONG;
        if let Some(at) = self.answer_at {
            if t >= at {
                self.answer_at = None;
                tell.push(Tell::Relit(bar.lit()));
            } else {
                next = at - t;
            }
        }
        let wanted = (self.wish.on && !self.stopped) || self.preview != Preview::No;
        if !wanted {
            self.give_back(bar);
            self.say_busy(false, tell);
            return next;
        }
        if self.free() {
            if t < self.rest_until {
                return next.min(self.rest_until - t);
            }
            if bar.lid_closed() {
                self.preview = Preview::No;
                return next.min(SLOW);
            }
            if !bar.claim() {
                self.preview = Preview::No;
                self.rest_until = t + RETRY;
                self.say_busy(true, tell);
                return next.min(RETRY);
            }
            self.say_busy(false, tell);
            self.take(t, bar, tell);
        } else if std::mem::take(&mut self.woke) {
            self.resume(t, bar, tell);
        }
        self.woke = false;
        next.min(self.hold(t, bar, tell))
    }

    fn say_busy(&mut self, busy: bool, tell: &mut Vec<Tell>) {
        if self.busy != busy {
            self.busy = busy;
            tell.push(Tell::Busy(busy));
        }
    }

    fn give_back(&mut self, bar: &mut impl Bar) {
        if self.free() {
            return;
        }
        bar.set_automatic(true);
        let whole = matches!(self.phase, Phase::Lit { .. } | Phase::Taking { .. }) && bar.lit();
        if !whole && !bar.lid_closed() {
            bar.light();
        }
        bar.unclaim();
        self.phase = Phase::Free;
    }

    fn stop(&mut self, why: Trouble, bar: &mut impl Bar, tell: &mut Vec<Tell>) {
        self.give_back(bar);
        self.stopped = true;
        self.preview = Preview::No;
        tell.push(Tell::Stopped(why));
    }

    fn take(&mut self, t: f64, bar: &mut impl Bar, tell: &mut Vec<Tell>) {
        let from = bar.shown();
        self.checked = t;
        if !bar.set_automatic(false) {
            // Claimed, so the way back is the same as from any other state.
            self.phase = Phase::Lit { at: t };
            return self.stop(Trouble::Refused, bar, tell);
        }
        self.phase = if bar.lit() {
            Phase::Taking { from, at: t }
        } else {
            bar.set_level(self.target());
            Phase::Dark { at: t, ours: false }
        };
        if self.preview != Preview::No && matches!(self.phase, Phase::Dark { .. }) {
            bar.light();
            self.phase = Phase::Lit { at: t };
        }
    }

    /// Whatever the bar did while the Mac slept, from here on it follows the settings again.
    fn resume(&mut self, t: f64, bar: &mut impl Bar, tell: &mut Vec<Tell>) {
        self.checked = t;
        self.bright = None;
        if !bar.set_automatic(false) || !bar.set_level(self.target()) {
            return self.stop(Trouble::Refused, bar, tell);
        }
        self.phase = if bar.lit() {
            bar.light();
            Phase::Lit { at: t }
        } else {
            Phase::Dark { at: t, ours: false }
        };
    }

    /// Something else changed the brightness: it is set again, but not over and over.
    fn check(&mut self, t: f64, bar: &mut impl Bar, tell: &mut Vec<Tell>) -> bool {
        // What the user just chose is not somebody else's change.
        let chosen = self.checked == f64::NEG_INFINITY;
        self.checked = t;
        let level = bar.level();
        let same = !bar.automatic() && level.is_none_or(|l| (l - self.target()).abs() <= 0.02);
        if same && !chosen {
            return true;
        }
        if !chosen {
            self.changes.retain(|c| t - c < CONTESTED_IN);
            self.changes.push(t);
            if self.changes.len() >= CONTESTED {
                self.stop(Trouble::Contested, bar, tell);
                return false;
            }
        }
        if !bar.set_automatic(false) || !bar.set_level(self.target()) {
            self.stop(Trouble::Refused, bar, tell);
            return false;
        }
        true
    }

    /// The bar was lit although it has to be dark. False when that happens all the time.
    fn dark_again(&mut self, t: f64, bar: &mut impl Bar, tell: &mut Vec<Tell>) -> bool {
        self.flickers.retain(|c| t - c < FLICKERS_IN);
        self.flickers.push(t);
        if self.flickers.len() >= FLICKERS {
            self.stop(Trouble::Contested, bar, tell);
            return false;
        }
        bar.switch_off(0.0);
        true
    }

    fn end(&mut self, t: f64, bar: &mut impl Bar) -> f64 {
        self.bright = None;
        let secs = match self.wish.effect {
            Effect::Once => {
                bar.switch_off(0.0);
                self.phase = Phase::Dark { at: t, ours: true };
                return CLOSE;
            }
            Effect::Soft => {
                bar.dim(SOFT as f32, SOFT_PART);
                SOFT
            }
            Effect::Fade => {
                bar.switch_off(FADE as f32);
                FADE
            }
        };
        self.phase = Phase::Ending {
            at: t,
            until: t + secs,
        };
        CLOSE
    }

    fn relit(&mut self, t: f64, bar: &mut impl Bar) -> f64 {
        bar.light();
        self.bright = None;
        self.phase = Phase::Lit { at: t };
        LAG
    }

    fn hold(&mut self, t: f64, bar: &mut impl Bar, tell: &mut Vec<Tell>) -> f64 {
        let off = self.wish.level == 0;
        match self.phase {
            Phase::Free => LONG,
            Phase::Taking { from, at } => {
                let to = self.target();
                let k = ((t - at) / TAKE).clamp(0.0, 1.0);
                if !bar.set_level(from + (to - from) * k * k * (3.0 - 2.0 * k)) {
                    self.stop(Trouble::Refused, bar, tell);
                    return LONG;
                }
                if k < 1.0 {
                    return FRAME;
                }
                self.phase = Phase::Lit { at: t };
                self.checked = t;
                FRAME
            }
            Phase::Lit { at } => {
                if off {
                    if !self.check(t, bar, tell) {
                        return LONG;
                    }
                    bar.switch_off(0.0);
                    self.phase = Phase::Dark { at: t, ours: true };
                    return LAG;
                }
                if !bar.lit() {
                    if t - at < LAG {
                        return LAG;
                    }
                    self.phase = Phase::Dark { at: t, ours: false };
                    return SLOW;
                }
                if t - self.checked >= DIMS - 1.0 && !self.check(t, bar, tell) {
                    return LONG;
                }
                if self.preview != Preview::No {
                    if t - at < 2.0 * LAG {
                        return LAG;
                    }
                    self.preview = Preview::Running;
                    return self.end(t, bar);
                }
                let idle = bar.idle();
                // A bar that was lit without input stays lit as long as after input.
                let left = f64::from(self.wish.off_after) - idle.min(t - at);
                if left <= 0.0 {
                    return self.end(t, bar);
                }
                if idle < DIMS {
                    self.bright = None;
                    return left.min(DIMS - idle).max(CLOSE);
                }
                let nits = bar.nits();
                if nits * 5 < *self.bright.get_or_insert(nits) * 4 {
                    // macOS dims it already.
                    bar.switch_off(0.0);
                    self.bright = None;
                    self.phase = Phase::Dark { at: t, ours: true };
                    return CLOSE;
                }
                left.min(DIM_LOOK)
            }
            Phase::Ending { at, until } => {
                if self.preview == Preview::No && bar.idle() < t - at - CLOSE {
                    return self.relit(t, bar);
                }
                if t < until {
                    return CLOSE.min(until - t);
                }
                bar.switch_off(0.0);
                self.phase = Phase::Dark { at: t, ours: true };
                CLOSE
            }
            Phase::Dark { at, ours } => {
                if self.preview == Preview::Asked {
                    return self.relit(t, bar);
                }
                if self.preview == Preview::Running {
                    let left = at + PREVIEW_DARK - t;
                    if left > 0.0 {
                        return left;
                    }
                    self.preview = Preview::No;
                    self.relit(t, bar);
                    // Without a fixed brightness it goes back to macOS right away.
                    return if self.wish.on { LAG } else { 0.0 };
                }
                if self.checked == f64::NEG_INFINITY {
                    if !self.check(t, bar, tell) {
                        return LONG;
                    }
                    // The slider left 0, or was moved while the bar was dark.
                    if !off && bar.idle() < SLOW && !bar.lid_closed() {
                        return self.relit(t, bar);
                    }
                }
                if ours && !off && t - self.looked < LOOK_LIT {
                    let idle = bar.idle();
                    if idle < MACOS_OFF && t - idle <= at + CLOSE {
                        return LOOK;
                    }
                }
                self.looked = t;
                let lit = bar.lit();
                if lit && t - at < LAG {
                    return LAG;
                }
                if off {
                    if lit {
                        if !self.dark_again(t, bar, tell) {
                            return LONG;
                        }
                        self.phase = Phase::Dark { at: t, ours: true };
                        return LAG;
                    }
                    return LONG;
                }
                let idle = bar.idle();
                let input = t - idle;
                if lit {
                    if ours && idle < MACOS_OFF && input <= at {
                        // Not by the user: macOS goes through its own steps.
                        if !self.dark_again(t, bar, tell) {
                            return LONG;
                        }
                        self.phase = Phase::Dark { at, ours };
                        return CLOSE;
                    }
                    if !self.check(t, bar, tell) {
                        return LONG;
                    }
                    return self.relit(t, bar);
                }
                // The end of a movement may still arrive just after macOS switched it off.
                let since = if ours { at + CLOSE } else { at + 2.0 };
                if input > since {
                    if bar.lid_closed() {
                        self.phase = Phase::Dark { at: t, ours: false };
                        return SLOW;
                    }
                    return self.relit(t, bar);
                }
                if ours && idle < MACOS_OFF { LOOK } else { SLOW }
            }
        }
    }
}

/// Watches for signs of life from Owl's main thread. Time asleep does not count.
pub struct Pulse {
    next: f64,
    asked: Option<f64>,
}

/// Between two questions, and how long an answer may take.
const ASK: f64 = 10.0;
pub const HUNG: f64 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Beat {
    /// Nothing to do for so many seconds.
    Wait(f64),
    Ask,
    Hung,
}

impl Pulse {
    pub fn new(now: f64) -> Self {
        Self {
            next: now,
            asked: None,
        }
    }

    pub fn alive(&mut self) {
        self.asked = None;
    }

    pub fn step(&mut self, now: f64) -> Beat {
        match self.asked {
            Some(a) if now - a >= HUNG => Beat::Hung,
            Some(a) => Beat::Wait(HUNG - (now - a)),
            None if now >= self.next => {
                self.asked = Some(now);
                self.next = now + ASK;
                Beat::Ask
            }
            None => Beat::Wait(self.next - now),
        }
    }
}

/// What Owl does after the guard ended by itself: start it again, or give up.
#[derive(Default)]
pub struct Crashes(Vec<f64>);

impl Crashes {
    /// False after the third within an hour.
    pub fn again(&mut self, now: f64) -> bool {
        self.0.retain(|t| now - t < 3600.0);
        self.0.push(now);
        self.0.len() < 3
    }

    pub fn forget(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up Touch Bar with the habits of macOS: it dims and switches off by itself, and lights
    /// the bar on input only when it was the one who switched it off.
    struct Fake {
        t: f64,
        slept: f64,
        input: f64,
        lit: bool,
        part: f64,
        automatic: bool,
        level: f64,
        lid: bool,
        others: bool,
        claimed: bool,
        refuses: bool,
        dims_after: f64,
        off_after: f64,
        /// macOS switched it off, in its own opinion.
        macos_off: bool,
        dimmed: bool,
        /// Everything done to the bar, with the time.
        log: Vec<(f64, String)>,
        steps: usize,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                t: 100.0,
                slept: 0.0,
                input: 100.0,
                lit: true,
                part: 1.0,
                automatic: true,
                level: 0.28,
                lid: false,
                others: false,
                claimed: false,
                refuses: false,
                dims_after: 60.0,
                off_after: 75.0,
                macos_off: false,
                dimmed: false,
                log: Vec::new(),
                steps: 0,
            }
        }

        fn did(&mut self, what: impl Into<String>) {
            self.log.push((self.t, what.into()));
        }

        fn macos(&mut self) {
            let idle = self.t - self.input;
            if idle >= self.off_after && !self.macos_off {
                self.macos_off = true;
                self.lit = false;
            } else if idle >= self.dims_after && !self.dimmed {
                self.dimmed = true;
                self.part = 0.1;
            }
        }

        fn touch(&mut self) {
            self.input = self.t;
            self.dimmed = false;
            if std::mem::take(&mut self.macos_off) {
                self.lit = true;
                self.part = 0.1;
            } else if self.lit {
                self.part = 1.0;
            }
        }
    }

    impl Bar for Fake {
        fn claim(&mut self) -> bool {
            self.claimed = !self.others;
            self.claimed
        }
        fn unclaim(&mut self) {
            self.claimed = false;
        }
        fn lit(&mut self) -> bool {
            self.lit
        }
        fn nits(&mut self) -> i64 {
            if self.lit {
                ((12.0 + self.level * 345.0) * self.part) as i64
            } else {
                0
            }
        }
        fn idle(&mut self) -> f64 {
            self.t - self.input
        }
        fn lid_closed(&mut self) -> bool {
            self.lid
        }
        fn level(&mut self) -> Option<f64> {
            Some(self.level)
        }
        fn shown(&mut self) -> f64 {
            self.level
        }
        fn automatic(&mut self) -> bool {
            self.automatic
        }
        fn set_automatic(&mut self, on: bool) -> bool {
            assert!(self.claimed);
            self.did(format!("automatic {on}"));
            if self.refuses && !on {
                return false;
            }
            self.automatic = on;
            if on {
                self.level = 0.28;
            }
            true
        }
        fn set_level(&mut self, level: f64) -> bool {
            assert!(self.claimed && !self.automatic);
            self.did(format!("level {level:.2}"));
            self.level = level;
            true
        }
        fn light(&mut self) {
            self.did("light");
            self.lit = true;
            self.part = 1.0;
        }
        fn dim(&mut self, _secs: f32, part: f32) {
            self.did("dim");
            self.part = f64::from(part);
        }
        fn switch_off(&mut self, _secs: f32) {
            self.did("off");
            self.lit = false;
        }
    }

    struct Play {
        bar: Fake,
        rules: Rules,
        said: Vec<Tell>,
        due: f64,
        was_lit: bool,
    }

    const WISH: Wish = Wish {
        on: true,
        level: 60,
        off_after: 50,
        effect: Effect::Soft,
    };

    impl Play {
        fn new() -> Self {
            let bar = Fake::new();
            Self {
                rules: Rules::new(Moment {
                    awake: bar.t,
                    slept: 0.0,
                }),
                bar,
                said: Vec::new(),
                due: 0.0,
                was_lit: true,
            }
        }

        fn with(wish: Wish) -> Self {
            let mut p = Self::new();
            p.rules.set(wish);
            p.run(1.0);
            p
        }

        fn now(&self) -> Moment {
            Moment {
                awake: self.bar.t,
                slept: self.bar.slept,
            }
        }

        fn step(&mut self) {
            self.bar.steps += 1;
            let next = self.rules.step(self.now(), &mut self.bar, &mut self.said);
            self.due = self.bar.t + next;
            self.was_lit = self.bar.lit;
        }

        /// Lets time pass. The panel reports when it goes on or off, as the real one does.
        fn run(&mut self, secs: f64) {
            self.step();
            let end = self.bar.t + secs;
            while self.bar.t < end {
                self.bar.t += 0.01;
                self.bar.macos();
                if self.bar.t >= self.due || self.bar.lit != self.was_lit {
                    self.step();
                }
            }
        }

        fn set(&mut self, wish: Wish) {
            self.rules.set(wish);
            self.step();
        }

        fn count(&self, what: &str) -> usize {
            self.bar.log.iter().filter(|l| l.1 == what).count()
        }

        fn fixed(&self) -> bool {
            !self.bar.automatic && self.bar.claimed
        }

        fn given_back(&self) -> bool {
            self.bar.automatic && !self.bar.claimed && self.rules.free()
        }
    }

    #[test]
    fn nothing_is_touched_while_it_is_off() {
        let mut p = Play::new();
        p.run(300.0);
        assert!(p.bar.log.is_empty() && p.bar.steps < 20);
    }

    #[test]
    fn takes_over_in_small_steps() {
        let p = Play::with(WISH);
        assert!(p.fixed() && p.bar.lit && (p.bar.level - 0.6).abs() < 1e-9);
        let levels: Vec<f64> = p
            .bar
            .log
            .iter()
            .filter_map(|l| l.1.strip_prefix("level ")?.parse().ok())
            .collect();
        assert!(levels.len() >= 15, "{levels:?}");
        assert!(
            levels
                .windows(2)
                .all(|w| w[1] >= w[0] && w[1] - w[0] < 0.06)
        );
    }

    #[test]
    fn goes_dark_on_time_and_lights_on_input() {
        for (effect, extra) in [
            (Effect::Once, 0.0),
            (Effect::Soft, SOFT),
            (Effect::Fade, FADE),
        ] {
            let mut p = Play::with(Wish { effect, ..WISH });
            p.bar.touch();
            let start = p.bar.t;
            p.run(49.5);
            assert!(p.bar.lit && p.bar.part == 1.0);
            p.run(1.0 + extra);
            assert!(!p.bar.lit, "{effect:?}");
            assert_eq!(p.count("dim"), usize::from(effect == Effect::Soft));
            // macOS did not switch it off yet and would leave it dark.
            p.run(10.0);
            assert!(!p.bar.lit && !p.bar.macos_off);
            p.bar.touch();
            p.run(0.1);
            assert!(p.bar.lit && p.bar.part == 1.0, "{effect:?}");
            assert!(p.bar.t > start && p.fixed());
        }
    }

    #[test]
    fn after_macos_switched_it_off_too_there_is_little_to_do() {
        let mut p = Play::with(WISH);
        p.run(100.0);
        assert!(!p.bar.lit && p.bar.macos_off);
        let steps = p.bar.steps;
        p.run(600.0);
        assert!(p.bar.steps - steps <= 125);
        // macOS lights it at a low level and would take half a second to get to the full one.
        p.bar.touch();
        assert_eq!(p.bar.part, 0.1);
        p.run(0.02);
        assert!(p.bar.lit && p.bar.part == 1.0);
        // A Mac that stays dark after input is helped soon.
        p.run(100.0);
        p.bar.macos_off = false;
        p.bar.touch();
        p.run(5.1);
        assert!(p.bar.lit);
    }

    #[test]
    fn input_while_it_goes_dark_lights_it() {
        let mut p = Play::with(WISH);
        p.bar.touch();
        p.run(50.2);
        assert!(p.bar.lit && p.bar.part < 1.0);
        p.bar.input = p.bar.t;
        p.run(0.1);
        assert!(p.bar.lit && p.bar.part == 1.0);
        p.run(5.0);
        assert!(p.bar.lit);
    }

    #[test]
    fn a_mac_that_dims_earlier_gets_a_dark_bar_not_a_dim_one() {
        let mut p = Play::new();
        p.bar.dims_after = 30.0;
        p.bar.off_after = 45.0;
        p.rules.set(WISH);
        p.run(1.0);
        p.bar.touch();
        p.run(29.0);
        assert!(p.bar.lit);
        p.run(1.6);
        assert!(!p.bar.lit);
        p.bar.touch();
        p.run(0.1);
        assert!(p.bar.lit && p.bar.part == 1.0);
    }

    #[test]
    fn stays_lit_while_the_mac_is_used_and_does_little() {
        let mut p = Play::with(WISH);
        let (steps, log) = (p.bar.steps, p.bar.log.len());
        for _ in 0..120 {
            p.bar.touch();
            p.run(5.0);
        }
        assert!(p.bar.lit && p.bar.log.len() == log);
        assert!(p.bar.steps - steps < 200, "{}", p.bar.steps - steps);
    }

    #[test]
    fn at_zero_it_is_dark_and_stays_dark() {
        let mut p = Play::with(Wish { level: 0, ..WISH });
        assert!(!p.bar.lit && p.bar.level == 0.0 && p.fixed());
        let steps = p.bar.steps;
        // Each time macOS lights it after its own off, it goes dark at once.
        for _ in 0..5 {
            p.run(100.0);
            p.bar.touch();
            assert!(p.bar.lit);
            p.run(0.4);
            assert!(!p.bar.lit);
        }
        assert!(p.said.is_empty() && p.bar.steps - steps < 60);
        // And back to a level.
        p.bar.touch();
        p.set(WISH);
        assert!(p.bar.lit && p.bar.level == 0.6);
        p.run(5.0);
        assert!(p.bar.lit && p.said.is_empty());
    }

    #[test]
    fn the_slider_shows_at_once() {
        let mut p = Play::with(WISH);
        for level in [61, 70, 100, 30, 0, 5, 60] {
            p.bar.touch();
            p.set(Wish { level, ..WISH });
            assert_eq!(p.bar.level, f64::from(level) / 100.0);
            p.run(0.5);
            assert_eq!(p.bar.lit, level > 0, "{level}");
        }
        // Many moves are the user's, not another tool's.
        assert!(p.said.is_empty() && p.fixed());
    }

    #[test]
    fn a_preview_ends_as_it_began() {
        for on in [false, true] {
            let mut p = Play::with(Wish { on, ..WISH });
            p.rules.preview();
            p.run(5.0);
            assert_eq!((p.count("dim"), p.count("off")), (1, 1));
            assert!(p.bar.lit && p.bar.part == 1.0);
            assert_eq!((p.fixed(), p.given_back()), (on, !on));
        }
        // Also when the bar is dark already.
        let mut p = Play::with(WISH);
        p.run(60.0);
        p.rules.preview();
        p.run(0.5);
        assert!(p.bar.lit);
        p.run(1.0);
        assert!(!p.bar.lit);
        p.run(2.0);
        assert!(p.bar.lit && p.fixed());
        // Input does not cut it short, and at 0% there is nothing to show.
        let mut p = Play::with(WISH);
        p.rules.preview();
        for _ in 0..10 {
            p.bar.input = p.bar.t;
            p.run(0.1);
        }
        assert!(!p.bar.lit);
        let mut p = Play::with(Wish { level: 0, ..WISH });
        let log = p.bar.log.len();
        p.rules.preview();
        p.run(5.0);
        assert_eq!(p.bar.log.len(), log);
    }

    #[test]
    fn gives_it_back_from_every_state() {
        type Before = fn(&mut Play);
        let states: [(&str, Before); 6] = [
            ("taking", |p| {
                *p = Play::new();
                p.rules.set(WISH);
                p.run(0.1);
            }),
            ("lit", |_| ()),
            ("ending", |p| p.run(50.2)),
            ("dark", |p| p.run(55.0)),
            ("dark by macOS", |p| p.run(200.0)),
            ("zero", |p| p.set(Wish { level: 0, ..WISH })),
        ];
        for (name, reach) in states {
            for way in 0..3 {
                let mut p = Play::with(WISH);
                p.bar.touch();
                reach(&mut p);
                assert!(p.fixed(), "{name}");
                match way {
                    0 => p.rules.leave(),
                    1 => p.rules.here(false),
                    _ => p.rules.set(Wish { on: false, ..WISH }),
                }
                p.step();
                assert!(
                    p.given_back() && p.bar.lit && p.bar.part == 1.0,
                    "{name} {way}"
                );
                let log = p.bar.log.len();
                p.run(30.0);
                assert_eq!(p.bar.log.len(), log, "{name} {way}");
            }
        }
    }

    #[test]
    fn comes_back_with_the_session() {
        let mut p = Play::with(WISH);
        p.rules.here(false);
        p.run(10.0);
        assert!(p.given_back());
        p.rules.here(true);
        p.run(1.0);
        assert!(p.fixed());
    }

    #[test]
    fn leaves_the_bar_alone_for_a_while_after_waking() {
        for leave in [false, true] {
            let mut p = Play::with(WISH);
            p.run(60.0);
            p.bar.slept += 3000.0;
            p.bar.lit = false;
            p.bar.level = 0.3;
            p.bar.automatic = true;
            let log = p.bar.log.len();
            if leave {
                p.rules.leave();
            }
            p.run(1.0);
            p.bar.lit = true;
            p.bar.touch();
            p.run(3.5);
            assert_eq!(p.bar.log.len(), log);
            p.run(1.0);
            // What macOS did meanwhile is not a fight.
            assert!(p.said.is_empty() && p.bar.lit);
            if leave {
                assert!(p.given_back());
            } else {
                assert!(p.fixed() && p.bar.level == 0.6);
            }
        }
    }

    #[test]
    fn a_closed_lid_means_hands_off() {
        let mut p = Play::new();
        p.bar.lid = true;
        p.bar.lit = false;
        p.rules.set(WISH);
        p.run(20.0);
        assert!(p.bar.log.is_empty());
        p.bar.lid = false;
        p.bar.lit = true;
        p.run(6.0);
        assert!(p.fixed());
        // Closed while Owl holds it: input on another keyboard lights nothing.
        p.bar.lid = true;
        p.bar.lit = false;
        let log = p.bar.log.len();
        for _ in 0..40 {
            p.bar.input = p.bar.t;
            p.run(1.0);
        }
        assert!(!p.bar.lit && p.bar.log.len() == log);
        p.rules.leave();
        p.step();
        assert!(p.given_back() && !p.bar.lit);
    }

    #[test]
    fn never_fights_over_the_bar() {
        let mut p = Play::with(WISH);
        for _ in 0..10 {
            p.bar.touch();
            p.run(26.0);
            if p.fixed() {
                p.bar.level = 0.9;
            }
        }
        assert_eq!(p.said, [Tell::Stopped(Trouble::Contested)]);
        assert!(p.given_back());
        let log = p.bar.log.len();
        p.set(WISH);
        p.run(60.0);
        assert_eq!(p.bar.log.len(), log);
        // Only the user starts it again.
        p.set(Wish { on: false, ..WISH });
        p.set(WISH);
        p.run(1.0);
        assert!(p.fixed());

        // Something lights a bar that has to be dark, all the time.
        let mut p = Play::with(Wish { level: 0, ..WISH });
        for _ in 0..200 {
            p.bar.lit |= p.fixed();
            p.run(0.1);
        }
        assert_eq!(p.said, [Tell::Stopped(Trouble::Contested)]);
        assert!(p.given_back() && p.bar.lit);
    }

    #[test]
    fn only_one_program_holds_it() {
        let mut p = Play::new();
        p.bar.others = true;
        p.rules.set(WISH);
        p.run(30.0);
        assert!(p.bar.log.is_empty() && !p.bar.claimed);
        assert_eq!(p.said, [Tell::Busy(true)]);
        p.bar.others = false;
        p.run(11.0);
        assert!(p.fixed());
        assert_eq!(p.said, [Tell::Busy(true), Tell::Busy(false)]);
    }

    #[test]
    fn a_mac_that_refuses_keeps_its_bar() {
        let mut p = Play::new();
        p.bar.refuses = true;
        p.rules.set(WISH);
        p.run(60.0);
        assert_eq!(p.said, [Tell::Stopped(Trouble::Refused)]);
        assert!(p.given_back());
    }

    #[test]
    fn lighting_by_hand_leaves_the_bar_to_macos_for_a_while() {
        for on in [false, true] {
            let mut p = Play::with(Wish { on, ..WISH });
            p.bar.lit = false;
            p.rules.relight();
            p.run(1.0);
            assert_eq!(p.said, [Tell::Relit(true)]);
            assert!(p.given_back() && p.bar.lit);
            p.bar.touch();
            p.run(21.0);
            assert_eq!(p.fixed(), on);
        }
    }

    #[test]
    fn only_a_long_silence_is_a_hang() {
        let mut p = Pulse::new(0.0);
        assert_eq!(p.step(0.0), Beat::Ask);
        p.alive();
        assert_eq!(p.step(0.0), Beat::Wait(10.0));
        assert_eq!(p.step(10.0), Beat::Ask);
        assert_eq!(p.step(10.5), Beat::Wait(29.5));
        p.alive();
        assert_eq!(p.step(11.0), Beat::Wait(9.0));
        assert_eq!(p.step(20.0), Beat::Ask);
        assert!(matches!(p.step(49.9), Beat::Wait(_)));
        p.alive();
        assert_eq!(p.step(50.0), Beat::Ask);
        assert_eq!(p.step(80.0), Beat::Hung);
    }

    #[test]
    fn gives_up_after_the_third_crash_within_an_hour() {
        let mut c = Crashes::default();
        assert!(c.again(0.0) && c.again(100.0) && !c.again(3599.0));
        let mut c = Crashes::default();
        assert!(c.again(0.0) && c.again(100.0) && c.again(3601.0) && !c.again(3650.0));
        c.forget();
        assert!(c.again(3651.0));
    }
}
