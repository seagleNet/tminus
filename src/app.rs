//! The running countdown: timing and sequence logic (`tick`, keys, remote
//! commands) and drawing it (`draw`). Headless mode uses only the former.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyModifiers};
use rand::{RngExt, seq::IndexedRandom};

use crate::{
    cli::{
        Background, CLOCK_KEYS, Cli, ClockFormat, DEMO_KEYS, KEYS, StatusAlign, StatusPos, StatusTime, TitleSize,
        format_clock, format_coarse, format_span, format_ticks, parse_duration,
    },
    clock::{Snapshot, Timer},
    control::json_str,
    effects::{self, Moment, Pools},
    font, nixie, pixels,
    scene::{Scene, Target, done_pulse},
    term::{Frame, str_width},
    theme::{Rgb, Theme},
};

/// With --effect-align, how long before a mark the effect for it is picked:
/// longer than any effect runs.
const ALIGN_LEAD: f64 = 5.7;

/// Seconds the background keeps flashing after zero (or a segment change).
const DONE_FLASH_FOR: f64 = 3.0;
/// Frame interval for the done-text's pulse (`Scene::tint`) after the flash:
/// smooth, at half the CPU of 60 fps, which it would cost for all the overtime.
const PULSE_FRAME: Duration = Duration::from_millis(33);
/// The debug panel's graph column: the graph, a space and its largest value.
const GRAPH_W: i32 = crate::debug::HISTORY as i32 + 1 + 9;

/// One segment of the countdown (a plain timer is a single segment).
#[derive(Clone, Debug)]
pub struct Step {
    pub dur: Duration,
    pub label: Option<String>,
    /// Index into the theme list, if this segment has its own theme.
    pub theme: Option<usize>,
}

/// What happened when the current segment reached zero. `done` is the
/// label of the segment that ended, `next` the label of the one after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A segment ended and the next one started (or, with --confirm, waits).
    SegmentDone { done: Option<String>, next: Option<String> },
    /// The last segment ended.
    Completed { done: Option<String> },
}

/// An effect waiting to start so that it ends on a round number (--effect-align).
struct Pending {
    fx: Box<dyn effects::Effect>,
    /// Time left on the clock when it should end, in seconds.
    end_left: f64,
    /// How long it runs.
    dur: f64,
}

/// `--demo`: one effect at a time on a loop, chosen with the arrow keys.
struct Demo {
    /// Every effect (but `none`), in `--list-effects` order.
    kinds: Vec<effects::Kind>,
    /// Index into `kinds` of the effect being shown.
    pick: usize,
    /// Move on to the next effect after each one.
    auto: bool,
    /// The clock's normal duration, restored after a final-seconds preview.
    full: Duration,
}

impl Demo {
    /// Pause between replays of the effect.
    const GAP: f64 = 1.2;

    fn new(start: &[effects::Kind], full: Duration) -> Self {
        use clap::ValueEnum;
        let kinds: Vec<effects::Kind> = effects::Kind::value_variants()
            .iter()
            .copied()
            .filter(|k| *k != effects::Kind::Off)
            .collect();
        let pick = start
            .first()
            .and_then(|k| kinds.iter().position(|x| x == k))
            .unwrap_or(0);
        Demo {
            kinds,
            pick,
            auto: false,
            full,
        }
    }

    fn kind(&self) -> effects::Kind {
        self.kinds[self.pick]
    }

    /// The effect's CLI name.
    fn name(&self) -> String {
        kind_name(self.kind())
    }

    fn step(&mut self, forward: bool) {
        self.pick = cycle(self.pick, self.kinds.len(), forward);
    }
}

/// Build an effect with `effects::make_seeded`, logging enough to build it
/// again: kind, seed, the canvas and its place, screen and theme (`more`
/// after that).
fn make_logged(kind: effects::Kind, sc: &Scene, seed: u64, more: &str) -> Box<dyn effects::Effect> {
    crate::debug::event(format!(
        "effect {} seed {seed} on canvas {}x{} at {},{} on {}x{}, theme {}{more}",
        kind_name(kind),
        sc.t.w,
        sc.t.h,
        sc.ox,
        sc.oy,
        sc.sw,
        sc.sh,
        sc.theme.name
    ));
    effects::make_seeded(kind, sc, seed)
}

/// An effect's CLI name (`beams`, `orbittingvolley`, ...).
pub(crate) fn kind_name(kind: effects::Kind) -> String {
    use clap::ValueEnum;
    kind.to_possible_value()
        .map(|v| v.get_name().to_string())
        .unwrap_or_default()
}

/// One step from `i` around a list of `len`, either way.
fn cycle(i: usize, len: usize, forward: bool) -> usize {
    if forward { (i + 1) % len } else { (i + len - 1) % len }
}

/// A random index below `len` other than `i` (if there is another).
fn random_other(rng: &mut impl rand::Rng, i: usize, len: usize) -> usize {
    if len < 2 {
        return i;
    }
    (i + rng.random_range(1..len)) % len
}

/// Draw the clock and title: the playing effect, else at rest. Returns true
/// when the effect is done.
fn draw_canvas(
    sc: &Scene,
    effect: &mut Option<(Box<dyn effects::Effect>, f64)>,
    fx_last: &mut Frame,
    now: f64,
    f: &mut Frame,
) -> bool {
    let tubes = sc.t.nixie.is_some() || sc.t.nixie_title.is_some();
    let vfd = sc.t.vfd.is_some() || sc.t.vfd_title.is_some();
    let Some((fx, start)) = effect else {
        sc.draw_settled(f);
        if (tubes || vfd || sc.t.flip.is_some()) && sc.rest_k < 1.0 {
            pixels::crossfade(sc, fx_last, f);
        }
        return false;
    };
    let t = (now - *start) as f32;
    if let Some(l) = &sc.t.flip
        && !fx.draws_display()
    {
        // The effect plays the painted pixels over the hidden bars.
        let done = crate::flip::under_effect(sc, l, f, |f| fx.draw(sc, t, f));
        fx_last.clone_from(f);
        done
    } else if vfd {
        // The effect plays the lit pixels over the display drawn unlit.
        let done = crate::vfd::under_effect(sc, f, |f| fx.draw(sc, t, f));
        fx_last.clone_from(f);
        done
    } else if !tubes || fx.draws_display() {
        fx.draw(sc, t, f)
    } else {
        // The effect plays the nixie wires over the glass, and lights it.
        let done = nixie::under_effect(sc, f, |f| fx.draw(sc, t, f));
        // Its last frame (nothing else drawn yet) to cross over from.
        fx_last.clone_from(f);
        done
    }
}

/// Stop the playing effect; after one that played the nixie wires, the
/// clock crosses over to rest from its last frame (`fx_end`).
fn end_effect(effect: &mut Option<(Box<dyn effects::Effect>, f64)>, fx_end: &mut f64, now: f64) {
    if effect.take().is_some_and(|(fx, _)| !fx.draws_display()) {
        *fx_end = now;
    }
}

/// What a remote command asks of the main loop.
#[derive(Debug)]
pub enum Reply {
    Ok,
    Stop,
}

pub struct App<'a> {
    pub cli: &'a Cli,
    pools: Pools,
    themes: &'a [Theme],
    /// The terminal's own background, where the alert flash fades back to.
    pub term_bg: Option<Rgb>,
    /// The name `t- ctl -n` reaches this timer by (none in --demo).
    pub name: Option<String>,
    /// Index into `themes` currently shown.
    theme: usize,
    /// The theme chosen by the user, shown by segments without their own.
    base_theme: usize,
    plan: Vec<Step>,
    seg: usize,
    timer: Timer,
    /// Time left and elapsed in the current segment, sampled once per frame.
    left: Duration,
    elapsed: Duration,
    target: Target,
    /// What the target was last built from: (text, title, width, height, large title).
    layout_key: Option<(String, Option<String>, i32, i32, bool)>,
    pub frame: Frame,
    /// The playing effect and the time it started.
    effect: Option<(Box<dyn effects::Effect>, f64)>,
    /// An aligned effect waiting for its moment.
    pending: Option<Pending>,
    /// With --effect-align: the mark (time left) the next effect should end
    /// on; `None` until a rhythm starts.
    next_mark: Option<f64>,
    last_effect: Option<effects::Kind>,
    next_effect_at: f64,
    /// Which moment the next effect is for (picks its pool).
    next_moment: Moment,
    /// When the current segment hit zero. On the last segment that means the
    /// whole countdown is done; earlier, it means waiting for --confirm.
    finished_at: Option<f64>,
    /// When the last automatic segment change happened (for its flash).
    switched_at: Option<f64>,
    title_large: bool,
    status_time: StatusTime,
    /// Whether the keybinding popup is open.
    help: bool,
    /// The debug panel: whether it's open, and what it shows (filled by the TUI loop).
    pub stats: crate::debug::Stats,
    /// Set in `--demo` mode.
    demo: Option<Demo>,
    /// When the last effect ended, and its last frame: nixie tubes cross
    /// over from it to rest.
    fx_end: (f64, Frame),
    /// Showing a timer that runs in another process (`t- ctl attach`):
    /// its segment changes come from there (`sync`), not from `tick`.
    pub viewing: bool,
    /// Rows of the clock face, without the title: 1 when no big font fit
    /// and it came out as plain text.
    face_rows: usize,
    /// With `--clock`: the time of day, sampled with `left` (the timer runs
    /// to a far-off whole minute, so its seconds tick over together).
    wall: jiff::ZonedDateTime,
}

impl<'a> App<'a> {
    pub fn new(cli: &'a Cli, pools: Pools, themes: &'a [Theme], theme: usize, plan: Vec<Step>, timer: Timer) -> Self {
        let demo = cli
            .demo
            .then(|| Demo::new(&effects::resolve(&cli.effect, &effects::default_pool()), plan[0].dur));
        let mut app = App {
            cli,
            pools,
            themes,
            term_bg: None,
            name: None,
            theme: plan[0].theme.unwrap_or(theme),
            base_theme: theme,
            plan,
            seg: 0,
            timer,
            left: Duration::ZERO,
            elapsed: Duration::ZERO,
            target: Target::empty(),
            layout_key: None,
            frame: Frame::new(0, 0),
            effect: None,
            pending: None,
            next_mark: None,
            last_effect: None,
            next_effect_at: 0.0, // play one right away
            next_moment: Moment::Intro,
            finished_at: None,
            switched_at: None,
            title_large: cli.title_size == TitleSize::Large,
            status_time: cli.status_time,
            help: false,
            stats: crate::debug::Stats::default(),
            demo,
            fx_end: (f64::NEG_INFINITY, Frame::new(0, 0)),
            viewing: false,
            face_rows: 0,
            wall: jiff::ZonedDateTime::now(),
        };
        app.sample();
        app
    }

    // --- state ------------------------------------------------------------

    fn is_last(&self) -> bool {
        self.seg + 1 >= self.plan.len()
    }

    /// The whole countdown (every segment) has run out.
    pub fn completed(&self) -> bool {
        self.finished_at.is_some() && self.is_last()
    }

    /// Between segments, waiting for the user (--confirm).
    fn waiting(&self) -> bool {
        self.finished_at.is_some() && !self.is_last()
    }

    fn title(&self) -> Option<&str> {
        self.plan[self.seg].label.as_deref().or(self.cli.title.as_deref())
    }

    /// Read the clock; everything in a frame works from this one sample.
    fn sample(&mut self) {
        self.timer.follow_step_back();
        self.elapsed = self.timer.elapsed();
        self.left = self.timer.total.saturating_sub(self.elapsed);
        self.wall = jiff::ZonedDateTime::now();
    }

    /// Advance time: sample the clock and handle the current segment reaching zero.
    pub fn tick(&mut self, now: f64) -> Option<Event> {
        self.sample();
        if let (Some(demo), Some(at)) = (&self.demo, self.finished_at)
            && now - at > DONE_FLASH_FOR + 1.0
        {
            self.timer = Timer::new(demo.full);
            self.finished_at = None;
            self.next_effect_at = now;
            self.sample();
            return None;
        }
        if self.finished_at.is_some() || !self.left.is_zero() {
            return None;
        }
        // A viewer moves on when the timer it shows does (see `sync`).
        if self.viewing && !self.is_last() && !self.cli.confirm {
            return None;
        }
        self.next_moment = Moment::Zero;
        let done = self.plan[self.seg].label.clone();
        if self.is_last() {
            crate::debug::event("completed");
            self.finished_at = Some(now);
            self.next_effect_at = now;
            return Some(Event::Completed { done });
        }
        crate::debug::event(format!("segment {} done", self.seg + 1));
        let next = self.plan[self.seg + 1].label.clone();
        if self.cli.confirm {
            self.finished_at = Some(now);
            self.next_effect_at = now;
        } else {
            self.switched_at = Some(now);
            self.go_to(self.seg + 1, now);
        }
        Some(Event::SegmentDone { done, next })
    }

    /// Start segment `seg` from its beginning.
    fn go_to(&mut self, seg: usize, now: f64) {
        self.seg = seg.min(self.plan.len() - 1);
        crate::debug::event(format!("segment {} of {}", self.seg + 1, self.plan.len()));
        self.timer = Timer::new(self.plan[self.seg].dur);
        self.finished_at = None;
        self.theme = self.plan[self.seg].theme.unwrap_or(self.base_theme);
        end_effect(&mut self.effect, &mut self.fx_end.0, now);
        self.reschedule(now);
        self.next_moment = Moment::Zero;
        self.sample();
    }

    fn next(&mut self, now: f64) -> bool {
        if self.is_last() {
            return false;
        }
        self.go_to(self.seg + 1, now);
        true
    }

    fn back(&mut self, now: f64) {
        self.go_to(self.seg.saturating_sub(1), now);
    }

    fn restart(&mut self, now: f64) {
        self.reschedule(now);
        self.timer = Timer::new(self.plan[self.seg].dur);
        self.finished_at = None;
        self.next_moment = Moment::Intro;
        self.sample();
    }

    fn add(&mut self, d: Duration, now: f64) {
        // After zero, count from now: the overtime may be longer than `d`.
        if self.finished_at.take().is_some() {
            self.timer.total = self.timer.elapsed();
        }
        self.timer.total += d;
        self.time_added(now);
        self.sample();
    }

    /// --effect-align plans by the time left: plan again when that went up.
    fn time_added(&mut self, now: f64) {
        if self.cli.effect_align.is_some() && (self.cli.every > 0.0 || self.pending.is_some()) {
            self.reschedule(now);
        }
    }

    fn sub(&mut self, d: Duration) {
        self.timer.total = self.timer.total.saturating_sub(d);
        self.sample();
    }

    fn set_paused(&mut self, paused: bool) {
        if self.finished_at.is_none() && self.timer.paused() != paused {
            self.timer.toggle();
        }
    }

    /// Handle a key press. Returns true if the user asked to quit.
    pub fn on_key(&mut self, code: KeyCode, mods: KeyModifiers, now: f64) -> bool {
        crate::debug::event(format!(
            "key {code:?}{}",
            if mods.is_empty() {
                String::new()
            } else {
                format!(" {mods:?}")
            }
        ));
        if self.demo.is_some() && !self.help && self.on_demo_key(code, now) {
            return false;
        }
        // Keys that change the timer do what the same remote command does
        // (a clock has no timer to change).
        if !self.cli.clock
            && let Some(line) = self.remote_line_for(code)
        {
            // `n` on the last segment: nothing to do.
            let _ = self.command(line, now);
            return false;
        }
        match code {
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('h' | '?') => self.help = !self.help,
            KeyCode::Char('d' | 'D') => self.stats.toggle(),
            KeyCode::Char('g') => {
                self.stats.graphs = !self.stats.graphs;
                if self.stats.graphs && !self.stats.shown() {
                    self.stats.toggle();
                }
            }
            KeyCode::Char('w') => self.stats.report_due = true,
            // q and Esc close the popup first; with no popup they quit.
            KeyCode::Char('q') | KeyCode::Esc if self.help => self.help = false,
            KeyCode::Char('q') | KeyCode::Esc => return true,
            // A clock has no time left to show.
            KeyCode::Char('c') if self.cli.clock => {}
            KeyCode::Char('e') | KeyCode::Enter => self.effect_now(now),
            KeyCode::Char('t') => {
                self.base_theme = (self.theme + 1) % self.themes.len();
                self.theme = self.base_theme;
            }
            KeyCode::Char('s') => self.title_large = !self.title_large,
            KeyCode::Char('c') => self.status_time = self.status_time.next(),
            _ => {}
        }
        false
    }

    /// Keys of `--demo` mode. Returns false for keys it leaves to `on_key`.
    fn on_demo_key(&mut self, code: KeyCode, now: f64) -> bool {
        let Some(demo) = &mut self.demo else { return false };
        match code {
            KeyCode::Left | KeyCode::Right => {
                self.base_theme = cycle(self.theme, self.themes.len(), code == KeyCode::Right);
                self.theme = self.base_theme;
                return true;
            }
            KeyCode::Up | KeyCode::Down => demo.step(code == KeyCode::Down),
            KeyCode::Char('a') => {
                demo.auto = !demo.auto;
                return true;
            }
            KeyCode::Char('r') => demo.pick = random_other(&mut rand::rng(), demo.pick, demo.kinds.len()),
            KeyCode::Char('f') => {
                // Count down through the final seconds from just before them.
                self.timer = Timer::new(Duration::from_secs_f64(self.final_window() + 2.0));
                self.finished_at = None;
                self.sample();
            }
            KeyCode::Char('e' | ' ') | KeyCode::Enter => {}
            _ => return false,
        }
        // Show the (new) effect right away, from the start.
        self.effect = None;
        self.effect_now(now);
        true
    }

    /// In `--demo` mode: the chosen theme and effect, as their CLI names.
    pub fn demo_choice(&self) -> Option<(String, String)> {
        let demo = self.demo.as_ref()?;
        Some((self.themes[self.theme].name.clone(), demo.name()))
    }

    /// Play an effect as soon as possible (aligned: on the next reachable mark).
    fn effect_now(&mut self, now: f64) {
        self.next_effect_at = now;
        self.next_mark = None;
    }

    /// Run a command from `t- ctl` (see `control`).
    pub fn remote(&mut self, line: &str, now: f64) -> Result<Reply, String> {
        crate::debug::event(format!("remote {line:?}"));
        self.command(line, now)
    }

    /// Run a remote-control command line, from `remote` or a key.
    fn command(&mut self, line: &str, now: f64) -> Result<Reply, String> {
        let mut words = line.split_whitespace();
        let cmd = words.next().unwrap_or_default();
        let arg = words.collect::<Vec<_>>().join(" ");
        let dur = || parse_duration(&arg).map_err(|e| format!("`{cmd}` needs a duration: {e}"));
        match cmd {
            "pause" => self.set_paused(true),
            "resume" | "toggle" | "next" if self.waiting() => {
                self.next(now);
            }
            "resume" => self.set_paused(false),
            "toggle" => self.set_paused(!self.timer.paused()),
            "add" => self.add(dur()?, now),
            "sub" => {
                let d = dur()?;
                // It would only add to the overtime.
                if self.finished_at.is_some() {
                    return Err("the time is already up".to_string());
                }
                self.sub(d);
            }
            "restart" => self.restart(now),
            "next" => {
                if !self.next(now) {
                    return Err("already on the last segment".to_string());
                }
            }
            "back" => self.back(now),
            "effect" => self.effect_now(now),
            "stop" | "quit" => return Ok(Reply::Stop),
            "" => return Err("empty command".to_string()),
            other => {
                return Err(format!(
                    "unknown command `{other}` (try pause, resume, toggle, add 5m, sub 1m, restart, next, back, effect, stop)"
                ));
            }
        }
        self.sample();
        Ok(Reply::Ok)
    }

    /// The effect playing and when it started, for the debug history.
    pub fn effect_kind(&self) -> Option<(effects::Kind, f64)> {
        self.effect
            .as_ref()
            .map(|(_, start)| *start)
            .zip(self.last_effect)
            .map(|(at, k)| (k, at))
    }

    /// Whether anything on screen moves fast enough to need the full frame rate.
    pub fn animating(&self, now: f64) -> bool {
        let flashing = |at: Option<f64>| at.is_some_and(|at| now - at < DONE_FLASH_FOR);
        self.effect.is_some()
            || self.cli.decimals > 0
            || (!self.cli.no_tick_fx && self.target.ticking(now))
            || (self.cli.alert > 0.0 && self.urgency() > 0.0)
            || flashing(self.finished_at)
            || flashing(self.switched_at)
            || self.target.nixie.is_some() && (self.cli.flicker || now - self.fx_end.0 < pixels::REST_FADE)
            || (self.target.vfd.is_some() || self.target.flip.is_some()) && now - self.fx_end.0 < pixels::REST_FADE
    }

    /// How long an idle frame may sleep: until the shown second changes, capped
    /// at `max`, and not past a scheduled effect (`IDLE_FRAME` then, as before).
    /// The done-text keeps pulsing: `PULSE_FRAME`.
    pub fn idle_wait(&self, now: f64, max: Duration, short: Duration) -> Duration {
        if self.finished_at.is_some() {
            return PULSE_FRAME;
        }
        if self.pending.is_some() || self.next_mark.is_some() || self.next_effect_at - now < max.as_secs_f64() {
            return short;
        }
        // The countdown changes as `left` crosses a whole second.
        let to_left = Duration::from_nanos(u64::from(self.left.subsec_nanos()));
        // A little past the change, so the frame doesn't land just before it.
        (to_left + Duration::from_millis(2)).min(max)
    }

    fn hour_width(&self) -> usize {
        if self.cli.pad_hours { 2 } else { 1 }
    }

    fn clock_text(&self, secs: u64) -> String {
        format_clock(secs, (secs >= 3600).then_some(self.hour_width()))
    }

    /// Whole seconds left, rounded up like the big clock.
    fn left_secs(&self) -> u64 {
        self.left.as_secs() + u64::from(self.left.subsec_nanos() > 0)
    }

    fn overtime_secs(&self) -> u64 {
        self.elapsed.saturating_sub(self.timer.total).as_secs()
    }

    /// Length of the final-seconds window, in which no big effects run.
    fn final_window(&self) -> f64 {
        const DEFAULT_WINDOW: f64 = 10.0;
        if self.cli.alert > 0.0 {
            self.cli.alert
        } else {
            DEFAULT_WINDOW
        }
    }

    /// True while counting down through the final seconds window.
    fn in_final_seconds(&self) -> bool {
        self.finished_at.is_none() && self.left.as_secs_f64() <= self.final_window()
    }

    /// Effects that may play next: from the pool for the coming moment, only
    /// ones that finish before the final seconds (so short timers get short
    /// effects, or none), and not the same one twice in a row if avoidable.
    fn effect_choices(&self, cap: f32) -> Vec<effects::Kind> {
        let budget = if self.finished_at.is_some() || self.timer.paused() {
            f32::INFINITY
        } else {
            (self.left.as_secs_f64() - self.final_window()) as f32
        }
        .min(cap);
        if let Some(demo) = &self.demo {
            let kind = demo.kind();
            return if kind.max_duration() <= budget {
                vec![kind]
            } else {
                vec![]
            };
        }
        let fits: Vec<effects::Kind> = self
            .pools
            .get(self.next_moment)
            .iter()
            .copied()
            .filter(|k| k.max_duration() <= budget)
            // Only nixie tubes have digits to run through.
            .filter(|&k| k != effects::Kind::Slotmachine || self.target.nixie.is_some())
            // And only a flip display has bars to turn.
            .filter(|&k| k != effects::Kind::Segmentsweep || self.target.flip.is_some())
            .collect();
        if fits.len() > 1 {
            fits.into_iter().filter(|k| Some(*k) != self.last_effect).collect()
        } else {
            fits
        }
    }

    /// 0 outside the alert window, rising to 1 at zero.
    fn urgency(&self) -> f32 {
        let window = self.cli.alert;
        if window <= 0.0 || self.finished_at.is_some() {
            return 0.0;
        }
        let left = self.left.as_secs_f64();
        if left > window {
            0.0
        } else {
            (1.0 - left / window) as f32
        }
    }

    // --- remote status ----------------------------------------------------

    /// One line of JSON in Waybar's custom-module format.
    /// The state (`running`, `paused`, `alert`, `waiting`, `done`) and the
    /// clock as the bar shows it (`18:07`, or `+00:12` of overtime).
    fn state_and_clock(&self) -> (&'static str, String) {
        if self.completed() {
            ("done", format!("+{}", self.clock_text(self.overtime_secs())))
        } else if self.waiting() {
            ("waiting", format!("+{}", self.clock_text(self.overtime_secs())))
        } else if self.timer.paused() {
            ("paused", self.clock_text(self.left_secs()))
        } else if self.urgency() > 0.0 || (self.cli.alert <= 0.0 && self.in_final_seconds()) {
            ("alert", self.clock_text(self.left_secs()))
        } else {
            ("running", self.clock_text(self.left_secs()))
        }
    }

    pub fn status_json(&self) -> String {
        let (class, clock) = self.state_and_clock();
        let text = match self.plan[self.seg].label.as_deref() {
            Some(label) => format!("{label} {clock}"),
            None => clock,
        };
        let mut tip: Vec<String> = vec![];
        if let Some(t) = self.title() {
            tip.push(t.to_string());
        }
        if self.plan.len() > 1 {
            tip.push(format!("segment {}/{}", self.seg + 1, self.plan.len()));
        }
        tip.extend(self.upcoming_text());
        tip.extend(self.state_text());
        // Last, to tell timers apart when several run (`t- ctl -n NAME`).
        tip.extend(self.name.as_ref().map(|n| format!("name: {n}")));
        let pct = if self.timer.total.is_zero() {
            100
        } else {
            ((self.elapsed.as_secs_f64() / self.timer.total.as_secs_f64()).min(1.0) * 100.0).round() as u32
        };
        // `name` isn't a Waybar field; Waybar ignores it, scripts can use it.
        let name = self.name.as_deref().map_or("null".to_string(), json_str);
        format!(
            r#"{{"text":{},"tooltip":{},"class":{},"alt":{},"percentage":{pct},"name":{name}}}"#,
            json_str(&text),
            json_str(&tip.join("\n")),
            json_str(class),
            json_str(class),
        )
    }

    /// Where this timer stands, for `t- ctl attach` to carry on in another
    /// process: segment, total, elapsed and boot-clock nanoseconds, paused,
    /// synced, and the segment's planned nanoseconds (see `resume`).
    pub fn handover_state(&self) -> String {
        let s = self.timer.snapshot();
        format!(
            "{} {} {} {} {} {} {}",
            self.seg,
            s.total.as_nanos(),
            s.elapsed.as_nanos(),
            s.at.as_nanos(),
            u8::from(s.paused),
            u8::from(s.synced),
            self.plan[self.seg].dur.as_nanos()
        )
    }

    /// Read a `handover_state` line: the segment, the timer's snapshot and the
    /// segment's planned length (the total, from a timer too old to send it).
    fn parse_state(&self, state: &str) -> Result<(usize, Snapshot, Duration), String> {
        let bad = || format!("bad handover state {state:?}");
        let f: Vec<&str> = state.split(' ').collect();
        let [seg, total, elapsed, at, paused, synced, ref planned @ ..] = f[..] else {
            return Err(bad());
        };
        let planned = match planned {
            [] => total,
            [planned] => planned,
            _ => return Err(bad()),
        };
        let nanos = |v: &str| -> Result<Duration, String> {
            let n: u64 = v.parse().map_err(|_| bad())?;
            Ok(Duration::from_nanos(n))
        };
        let flag = |v: &str| match v {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err(bad()),
        };
        let seg: usize = seg.parse().map_err(|_| bad())?;
        if seg >= self.plan.len() {
            return Err(bad());
        }
        let snapshot = Snapshot {
            total: nanos(total)?,
            elapsed: nanos(elapsed)?,
            at: nanos(at)?,
            paused: flag(paused)?,
            synced: flag(synced)?,
        };
        Ok((seg, snapshot, nanos(planned)?))
    }

    /// Carry on from `handover_state`, taken from the same command line in
    /// another process. Called before the first frame. A segment that had
    /// already run out stays done without a second bell or notification.
    pub fn resume(&mut self, state: &str) -> Result<(), String> {
        let (seg, snapshot, planned) = self.parse_state(state)?;
        if seg != self.seg {
            self.go_to(seg, 0.0);
        }
        self.timer = Timer::resumed(&snapshot);
        // `--until` isn't read again when resuming (see `main::build_plan`):
        // its length comes from here, for `r` and `b` to restart.
        if self.cli.until.is_some() {
            self.plan[seg].dur = planned;
        }
        self.next_moment = Moment::Intro;
        self.sample();
        if self.left.is_zero() {
            // Done (or waiting with --confirm) already: no flash either.
            self.finished_at = Some(-DONE_FLASH_FOR);
        }
        Ok(())
    }

    /// A viewer: take on the state of the timer it shows, read every few
    /// frames. Its own clock runs on in between; this catches pauses, added
    /// time and segment changes, made there or sent from here.
    pub fn sync(&mut self, state: &str, now: f64) -> Result<(), String> {
        let (seg, snapshot, _) = self.parse_state(state)?;
        if seg != self.seg {
            // Moving on by itself gets the flash it would have had here.
            let moved_on = seg == self.seg + 1 && self.left.is_zero();
            self.go_to(seg, now);
            if moved_on {
                self.switched_at = Some(now);
            }
        }
        let left = self.left;
        self.timer = Timer::resumed(&snapshot);
        self.sample();
        // More than the clocks' jitter: time was added, or it restarted.
        if self.left > left + Duration::from_secs(1) {
            self.time_added(now);
        }
        // Time added after zero (or a restart) counts down again.
        if !self.left.is_zero() {
            self.finished_at = None;
        }
        Ok(())
    }

    /// The remote-control line a key stands for: the keys that change the
    /// timer (in a viewer, sent to the timer it shows). Effects, theme,
    /// title size, help and quitting stay with this window.
    pub fn remote_line_for(&self, code: KeyCode) -> Option<&'static str> {
        match code {
            KeyCode::Char(' ' | 'p') => Some("toggle"),
            KeyCode::Char('n') => Some("next"),
            KeyCode::Enter if self.waiting() => Some("next"),
            KeyCode::Char('b') => Some("back"),
            KeyCode::Char('+' | '=') => Some("add 1m"),
            KeyCode::Char('-' | '_') => Some("sub 1m"),
            KeyCode::Char('r') => Some("restart"),
            _ => None,
        }
    }

    /// The reply to `info` (for `t- ctl list`): mode, state, clock, title and
    /// sequence position, tab-separated (tabs and newlines in the title
    /// become spaces).
    pub fn info_line(&self, headless: bool) -> String {
        let (class, clock) = self.state_and_clock();
        let title = self.title().unwrap_or_default().replace(['\t', '\n', '\r'], " ");
        let seg = if self.plan.len() > 1 {
            format!("{}/{}", self.seg + 1, self.plan.len())
        } else {
            String::new()
        };
        let mode = if headless { "headless" } else { "window" };
        format!("{mode}\t{class}\t{clock}\t{title}\t{seg}")
    }

    /// Words describing the state: `paused`, `until 17:30`, `time's up +00:12`, ...
    fn state_text(&self) -> Option<String> {
        if self.completed() {
            let done = self.cli.done_text.as_deref().unwrap_or("time's up");
            return Some(format!("{done}  +{}", self.clock_text(self.overtime_secs())));
        }
        if self.waiting() {
            let next = self.plan[self.seg + 1].label.as_deref().unwrap_or("next");
            return Some(format!(
                "time's up  +{}  ·  n: start {next}",
                self.clock_text(self.overtime_secs())
            ));
        }
        match (&self.cli.until, self.timer.synced(), self.timer.paused()) {
            // The real end, as time may have been added, and `tomorrow` be today by now.
            (Some(u), true, _) => Some(format!("until {}", self.ends(u))),
            // A --until timer that was paused (or restarted) is now a plain
            // countdown; say so, since it no longer ends at the time asked for.
            (Some(u), false, true) => Some(format!("paused  ·  no longer synced to {u}")),
            (Some(u), false, false) => Some(format!("now ends {} (was {u})", self.ends(u))),
            (None, _, true) => Some("paused".to_string()),
            (None, _, false) => None,
        }
    }

    /// When an `--until` timer ends: `17:30`, with the date if that's not
    /// today, and seconds if `until` (as typed) or a synced end has them.
    fn ends(&self, until: &str) -> String {
        let at = self.wall.saturating_add(self.left);
        // `left` is a few microseconds off `wall`: don't show 17:29 for 17:30.
        let at = at.round(jiff::Unit::Second).unwrap_or(at);
        let day = if at.date() == self.wall.date() { "" } else { "%Y-%m-%d " };
        let secs = until.matches(':').count() == 2 || self.timer.synced() && at.second() != 0;
        at.strftime(&format!("{day}%H:%M{}", if secs { ":%S" } else { "" }))
            .to_string()
    }

    /// Progress through a sequence: `● ● ◐ ○` for short ones, `3/40` for long.
    fn sequence_text(&self) -> Option<String> {
        let n = self.plan.len();
        if n < 2 {
            return None;
        }
        if n > 12 {
            return Some(format!("{}/{n}", self.seg + 1));
        }
        let dots: Vec<&str> = (0..n)
            .map(|i| match i.cmp(&self.seg) {
                std::cmp::Ordering::Less => "●",
                std::cmp::Ordering::Equal if self.finished_at.is_some() => "●",
                std::cmp::Ordering::Equal => "◐",
                std::cmp::Ordering::Greater => "○",
            })
            .collect();
        Some(dots.join(" "))
    }

    /// What comes after this segment: its label (if any), length and theme.
    /// `None` on the last segment, and while waiting (the status line already
    /// says what `n` starts then).
    fn upcoming(&self) -> Option<(Option<&str>, String, usize)> {
        if self.is_last() || self.waiting() {
            return None;
        }
        let next = &self.plan[self.seg + 1];
        let theme = next.theme.unwrap_or(self.base_theme);
        Some((next.label.as_deref(), format_span(next.dur.as_secs()), theme))
    }

    /// `next: break 5m` (or `next: 5m` without a label).
    fn upcoming_text(&self) -> Option<String> {
        let (label, span, _) = self.upcoming()?;
        Some(match label {
            Some(l) => format!("next: {l} {span}"),
            None => format!("next: {span}"),
        })
    }

    // --- drawing ----------------------------------------------------------

    pub fn resize(&mut self, w: u16, h: u16) {
        crate::debug::event(format!("screen {w}x{h}"));
        self.frame = Frame::new(w, h);
        self.target = Target::empty(); // force relayout
    }

    /// Time left in units of 10^-decimals seconds, rounded up so the display
    /// hits zero exactly at the deadline.
    fn remaining_ticks(&self) -> u64 {
        let unit = 1_000_000_000 / 10u128.pow(u32::from(self.cli.decimals));
        self.left.as_nanos().div_ceil(unit) as u64
    }

    /// Rebuild the clock + title canvas if anything it depends on changed.
    /// Returns true on a relayout (the canvas changed size).
    fn layout(&mut self, now: f64) -> bool {
        let cli = self.cli;
        let text = self.clock_face();
        let (sw, sh) = (self.frame.w, self.frame.h);
        let key = (text, self.title().map(str::to_string), sw, sh, self.title_large);
        if self.layout_key.as_ref() == Some(&key) && self.target.w > 0 {
            return false;
        }
        let text = &key.0;
        // Fraction digits change too fast for the tick scramble.
        let fx_until = text.find('.').unwrap_or(usize::MAX);
        let edges = self.edge_rows().0 + self.edge_rows().1;
        // Nixie tubes need more room to tell the title from the clock or done-text.
        let gap_under = |t: &font::Glyphs| {
            if cli.font == font::FontKind::Nixie {
                (t.h / 2).max(3)
            } else {
                1
            }
        };
        let rows = sh - self.footer_height() - edges;
        let styles = font::Styles {
            nixie: self.nixie_style(),
            vfd: self.vfd_style(),
            flip: self.flip_style(),
        };
        let face = |title: Option<&font::Glyphs>| {
            let title_h = title.map_or(0, |g| (g.h + gap_under(g)) as i32);
            font::render(
                text,
                cli.font,
                (sw - 2).max(1) as usize,
                (rows - title_h - 2).max(1) as usize,
                cli.scale.map(usize::from),
                styles,
                // A done-text may wrap; the clock never does.
                self.completed() && cli.done_text.is_some(),
            )
        };
        // The best title that leaves a row for the clock and, on a VFD, has
        // the clock's pixels (whose size depends on the room the title leaves).
        let large = key.1.as_deref().and_then(|t| {
            self.large_titles(t).into_iter().find_map(|g| {
                if (g.h + gap_under(&g)) as i32 >= rows {
                    return None;
                }
                let clock = face(Some(&g));
                let alike = match (&clock.vfd, &g.vfd) {
                    (_, None) => true,
                    (Some(c), Some(t)) => c.same_pixels(t),
                    (None, Some(_)) => false,
                };
                alike.then_some((clock, Some(g)))
            })
        });
        let (glyphs, title) = large.unwrap_or_else(|| {
            let title = key.1.as_deref().map(font::plain);
            (face(title.as_ref()), title)
        });
        let gap = title.as_ref().map_or(1, gap_under);
        self.face_rows = glyphs.h;
        // A clock that fell back from tubes gets the usual gap, or it may not fit.
        let gap = if glyphs.nixie.is_some() { gap } else { 1 };
        let (glyphs, title_row) = match &title {
            Some(t) => font::stack(&glyphs, gap, t),
            None => (glyphs, usize::MAX),
        };
        self.target.title_row = title_row;
        self.target.nixie_look = (cli.font == font::FontKind::Nixie).then(|| self.nixie_style());
        self.target.vfd_look = (cli.font == font::FontKind::Vfd).then(|| self.vfd_style());
        self.target.flip_look = (cli.font == font::FontKind::FlipSegment).then(|| self.flip_style());
        let relayout = self.target.update(glyphs, now, fx_until);
        self.layout_key = Some(key);
        relayout
    }

    /// The text of the big clock: the time left, or --done-text once finished.
    fn clock_face(&self) -> String {
        if self.cli.clock {
            return self.time_of_day();
        }
        if self.completed()
            && let Some(text) = &self.cli.done_text
        {
            return text.clone();
        }
        if self.cli.hide_seconds && self.left_secs() >= 3600 {
            return format_coarse(self.left_secs());
        }
        let ticks = self.remaining_ticks();
        let secs = ticks / 10u64.pow(u32::from(self.cli.decimals));
        let hours = secs >= 3600 || self.timer.total.as_secs() >= 3600 && self.finished_at.is_none();
        format_ticks(ticks, self.cli.decimals, hours.then_some(self.hour_width()))
    }

    /// `--clock`'s face: 17:05:09, or 5:05:09 PM.
    /// With --decimals, the seconds get fractions (rounded down, like the clock): 17:05:09.3.
    fn time_of_day(&self) -> String {
        let secs = if self.cli.hide_seconds {
            String::new()
        } else if self.cli.decimals > 0 {
            let d = u32::from(self.cli.decimals);
            let frac = self.wall.subsec_nanosecond().unsigned_abs() / 10u32.pow(9 - d);
            format!(":%S.{frac:0w$}", w = d as usize)
        } else {
            ":%S".to_string()
        };
        let fmt = match self.cli.clock_format {
            ClockFormat::H24 => format!("%H:%M{secs}"),
            ClockFormat::H12 if self.cli.pad_hours => format!("%I:%M{secs} %p"),
            ClockFormat::H12 => format!("%-I:%M{secs} %p"),
        };
        self.wall.strftime(&fmt).to_string()
    }

    pub fn draw(&mut self, now: f64, rng: &mut impl rand::Rng) {
        let cli = self.cli;
        if self.layout(now) {
            self.relaid_out(now);
        }

        // Clock and title form one canvas so effects animate both; the bar and
        // status line sit below it.
        let (sw, sh) = (self.frame.w, self.frame.h);
        let (tw, th) = (self.target.w as i32, self.target.h as i32);
        let ox = (sw - tw) / 2;
        let (top, bottom) = self.edge_rows();
        let oy = top + (sh - top - bottom - th - self.footer_height()) / 2;

        let bg = self.alert_bg(now).or_else(|| self.fill());
        self.target.icons.set(self.icons());
        let sc = Scene {
            t: &self.target,
            ox,
            oy,
            sw,
            sh,
            theme: &self.themes[self.theme],
            now,
            paused: self.timer.paused(),
            done: self.finished_at.is_some(),
            tick_fx: !cli.no_tick_fx,
            urgency: self.urgency(),
            rest: bg.or(self.term_bg).unwrap_or(self.themes[self.theme].bg),
            rest_k: ((now - self.fx_end.0) / pixels::REST_FADE).clamp(0.0, 1.0) as f32,
            blink_dark: self.blink_dark(),
            pulse: self.tube_pulse(now),
        };

        // Keep the final seconds readable: no big effects (tick scramble stays).
        if self.in_final_seconds() {
            if self.effect.is_some() || self.pending.is_some() {
                crate::debug::event("effect cut: final seconds");
            }
            end_effect(&mut self.effect, &mut self.fx_end.0, now);
            self.pending = None;
        } else if let Some(p) = self.pending.take() {
            // Start once the time left to the round number is the effect's length.
            let lead = self.left.as_secs_f64() - p.end_left;
            if lead <= p.dur {
                crate::debug::event(format!("effect starts, {:.3}s in", (p.dur - lead).max(0.0)));
                self.effect = Some((p.fx, now - (p.dur - lead.max(0.0))));
                self.target.sep_lit.set(0.0);
            } else {
                self.pending = Some(p);
            }
        } else if self.effect.is_none() {
            let aligned = cli
                .effect_align
                .filter(|_| self.finished_at.is_none() && self.demo.is_none());
            let left = self.left.as_secs_f64();
            // In an aligned rhythm, pick shortly before the next mark; otherwise when due.
            let due = match (aligned, self.next_mark) {
                (Some(_), Some(mark)) => left <= mark + ALIGN_LEAD,
                _ => now >= self.next_effect_at,
            };
            if due {
                let cap = match (aligned, self.next_mark) {
                    (Some(_), Some(mark)) => (left - mark) as f32,
                    _ => f32::INFINITY,
                };
                let kind = self.effect_choices(cap).choose(rng).copied();
                let seed: u64 = cli.effect_seed.unwrap_or_else(|| rng.random());
                self.next_moment = Moment::Replay;
                self.last_effect = kind.or(self.last_effect);
                match (kind, aligned) {
                    (Some(kind), Some(unit)) => {
                        // Measure it, then end it on the mark (or, starting a
                        // rhythm, on the latest round number it can reach).
                        let dur = f64::from(effects::measure(kind, &sc, seed));
                        let unit = unit as f64;
                        let end_left = self.next_mark.unwrap_or(((left - dur) / unit).floor() * unit);
                        if end_left >= self.final_window() && left - dur >= end_left - 1e-6 {
                            let fx =
                                make_logged(kind, &sc, seed, &format!(", {dur:.3}s to end at {end_left:.3}s left"));
                            self.pending = Some(Pending { fx, end_left, dur });
                        }
                        self.next_mark = self.mark_after(end_left);
                        if self.next_mark.is_none() {
                            self.next_effect_at = f64::INFINITY;
                        }
                    }
                    (Some(kind), None) => {
                        self.effect = Some((make_logged(kind, &sc, seed, ""), now));
                        self.target.sep_lit.set(0.0);
                    }
                    // Nothing fits before this mark: keep the rhythm, try the next one.
                    (None, Some(_)) if self.next_mark.is_some() => {
                        self.next_mark = self.next_mark.and_then(|m| self.mark_after(m));
                    }
                    // `none` for this moment, or nothing short enough: wait for the next replay.
                    (None, _) => self.next_effect_at = self.next_replay(now),
                }
            }
        }

        self.frame.clear();
        let done = draw_canvas(&sc, &mut self.effect, &mut self.fx_end.1, now, &mut self.frame);
        if done {
            self.effect_done(now);
        }

        self.frame.bg = bg;
        self.draw_footer(now, oy + th + 1, ox, tw);
        self.draw_demo_bar();
        self.reports(now);
        self.draw_popups(now);
    }

    /// Before the popups cover the screen: write the report asked for (`w`),
    /// and hand the crash report a fresh context once a second.
    fn reports(&mut self, now: f64) {
        if !self.stats.report_due && !self.stats.second_closed {
            return;
        }
        let report = self.report(now, Some(self.frame.snapshot()));
        if std::mem::take(&mut self.stats.report_due) {
            let result = crate::debug::write_report(&report, None);
            if !self.stats.shown() {
                self.stats.toggle();
            }
            self.stats.report = Some(match result {
                Ok(path) => {
                    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
                    let short = home.and_then(|h| path.strip_prefix(h).ok().map(|p| format!("~/{}", p.display())));
                    format!("saved to {}", short.unwrap_or_else(|| path.display().to_string()))
                }
                Err(e) => format!("not saved: {e}"),
            });
        }
        if std::mem::take(&mut self.stats.second_closed) {
            crate::debug::set_crash_context(report);
        }
    }

    /// The playing effect has finished.
    fn effect_done(&mut self, now: f64) {
        if let Some((_, start)) = &self.effect {
            crate::debug::event(format!("effect done after {:.3}s", now - start));
        }
        end_effect(&mut self.effect, &mut self.fx_end.0, now);
        self.next_effect_at = self.next_replay(now);
        if let Some(demo) = self.demo.as_mut().filter(|d| d.auto) {
            demo.step(true);
        }
    }

    /// After a new layout: restart with a fresh effect.
    fn relaid_out(&mut self, now: f64) {
        crate::debug::event(format!(
            "layout {}x{}{}",
            self.target.w,
            self.target.h,
            if self.effect.is_some() { ", effect dropped" } else { "" }
        ));
        // New layout: restart with a fresh effect.
        self.effect = None;
        self.reschedule(now);
    }

    /// Drop any planned effect and pick one afresh from `now`.
    fn reschedule(&mut self, now: f64) {
        self.pending = None;
        self.next_mark = None;
        self.next_effect_at = now;
    }

    /// When the next periodic effect is due.
    fn next_replay(&self, now: f64) -> f64 {
        if self.demo.is_some() {
            return now + Demo::GAP;
        }
        let every = if self.finished_at.is_some() {
            6.0
        } else {
            self.cli.every
        };
        if every > 0.0 { now + every } else { f64::INFINITY }
    }

    /// With --effect-align: the mark (time left, in seconds) one step after
    /// `mark`, where the step is --every rounded up to a multiple of the
    /// alignment. `None` without replays or once it would fall in the final seconds.
    fn mark_after(&self, mark: f64) -> Option<f64> {
        let unit = self.cli.effect_align? as f64;
        if self.cli.every <= 0.0 {
            return None;
        }
        let step = (self.cli.every / unit).ceil().max(1.0) * unit;
        Some(mark - step).filter(|&m| m >= self.final_window())
    }

    /// Background for the alert flash (not with nixie tubes, which flare
    /// instead: `alert_pulse`).
    fn alert_bg(&self, now: f64) -> Option<Rgb> {
        let p = self.alert_pulse(now);
        if p <= 0.0 || self.flares() {
            return None;
        }
        let theme = &self.themes[self.theme];
        // Fade back to the fill or the terminal's real background (if it told
        // us), so the switch at the end of the pulse doesn't show.
        let rest = self.fill().or(self.term_bg).unwrap_or(theme.bg);
        Some(rest.lerp(theme.alert, p))
    }

    /// Whether the alert flares the clock (nixie tubes, VFD, flip display) rather than
    /// flashing the background, which would rewrite the whole screen each frame.
    fn flares(&self) -> bool {
        self.target.nixie.is_some() || self.target.vfd.is_some() || self.target.flip.is_some()
    }

    /// The alert pulse for nixie tubes, VFDs and flip displays to flare with (0 with other fonts).
    fn tube_pulse(&self, now: f64) -> f32 {
        if self.flares() { self.alert_pulse(now) } else { 0.0 }
    }

    /// The alert pulse, 0..1: on every second tick in the final window, then
    /// rapid flashing for a few seconds after zero or a segment change.
    fn alert_pulse(&self, now: f64) -> f32 {
        if self.cli.alert <= 0.0 || self.timer.paused() {
            return 0.0;
        }
        let recent = |at: Option<f64>| at.filter(|at| now - at < DONE_FLASH_FOR);
        let (since_pulse, strength) = match recent(self.finished_at).or(recent(self.switched_at)) {
            Some(at) => ((((now - at) * 2.0).fract() / 2.0) as f32, 0.75),
            None if self.finished_at.is_some() => return 0.0,
            None => {
                let urgency = self.urgency();
                if urgency <= 0.0 {
                    return 0.0;
                }
                // Seconds since the displayed second last ticked over.
                ((1.0 - self.left.as_secs_f64().fract()) as f32, 0.25 + 0.4 * urgency)
            }
        };
        let k = (1.0 - since_pulse * 2.5).max(0.0);
        k * k * strength
    }

    /// Whether a blinking separator is dark now: on even seconds, while running.
    fn blink_dark(&self) -> bool {
        let shown = self.remaining_ticks() / 10u64.pow(u32::from(self.cli.decimals));
        !self.timer.paused() && self.finished_at.is_none() && shown.is_multiple_of(2)
    }

    /// The --background fill, `None` for the terminal's own.
    fn fill(&self) -> Option<Rgb> {
        match self.cli.background {
            Background::Terminal => None,
            Background::Dark => Some(Rgb::hex("#0c0b0b")),
            Background::Theme => Some(self.themes[self.theme].bg),
        }
    }

    /// Fraction of the progress bar to fill: this segment, or with
    /// --bar-total the whole sequence.
    fn progress(&self) -> f32 {
        let part = |done: Duration, total: Duration| {
            if total.is_zero() {
                1.0
            } else {
                (done.as_secs_f64() / total.as_secs_f64()).min(1.0)
            }
        };
        if !self.cli.bar_total || self.plan.len() < 2 {
            return part(self.elapsed, self.timer.total) as f32;
        }
        let before: Duration = self.plan[..self.seg].iter().map(|s| s.dur).sum();
        let after: Duration = self.plan[self.seg + 1..].iter().map(|s| s.dur).sum();
        let total = before + self.timer.total + after;
        part(before + self.elapsed.min(self.timer.total), total) as f32
    }

    /// Progress bar and status line, starting at row `y` (after a blank row).
    /// Both are centered on the canvas (`ox`, `tw`), not the screen, so they
    /// round the same way as the clock and title above them.
    fn draw_footer(&mut self, now: f64, y: i32, ox: i32, tw: i32) {
        let theme = &self.themes[self.theme];
        let sw = self.frame.w;
        // One blank row between blocks: canvas, [bar], status.
        let status_row = if self.bar() { y + 2 } else { y };
        if self.bar() {
            let bw = tw.max(20).min(sw - 4);
            let filled = (self.progress() * bw as f32).round() as i32;
            let bx = ox + (tw - bw) / 2;
            let drift = (now * 0.025).fract() as f32;
            for i in 0..bw {
                let (ch, col) = if i < filled {
                    ('━', theme.gradient_at(i as f32 / bw as f32 * 0.55 + drift))
                } else {
                    ('─', theme.dim.scale(0.6))
                };
                self.frame.put(bx + i, y, ch, col);
            }
        }

        let time = match self.status_time {
            // The clock says it already.
            _ if self.cli.clock => None,
            StatusTime::Off => None,
            StatusTime::Now => Some(jiff::ZonedDateTime::now().strftime("%H:%M").to_string()),
            // After zero the overtime already says it all.
            StatusTime::Left if self.finished_at.is_some() => None,
            StatusTime::Left => Some(format!("{} left", self.clock_text(self.left_secs()))),
        };
        let col = if self.finished_at.is_some() {
            theme.dim.lerp(theme.flash, done_pulse(now))
        } else {
            theme.dim
        };
        // Pieces of the status line, each with its color: the dots, then what
        // comes next with its name in the next segment's theme color so it
        // stands out (and shows a theme change coming), then the state.
        let mut parts: Vec<Vec<(String, Rgb)>> = [time, self.sequence_text()]
            .into_iter()
            .flatten()
            .map(|t| vec![(t, col)])
            .collect();
        if let Some((label, span, next_theme)) = self.upcoming() {
            let accent = self.themes[next_theme].gradient_at(0.0);
            parts.push(match label {
                Some(l) => vec![
                    ("next: ".into(), col),
                    (l.to_string(), accent),
                    (format!(" {span}"), col),
                ],
                None => vec![("next: ".into(), col), (span, accent)],
            });
        }
        // A done-text that only fit as plain text already reads as such right
        // above: just the overtime here.
        let state = if self.completed() && self.cli.done_text.is_some() && self.face_rows == 1 {
            Some(format!("+{}", self.clock_text(self.overtime_secs())))
        } else {
            self.state_text()
        };
        parts.extend(state.map(|t| vec![(t, col)]));
        if parts.is_empty() {
            return;
        }
        let spans: Vec<(String, Rgb)> = parts
            .into_iter()
            .enumerate()
            .flat_map(|(i, part)| {
                let sep = (i > 0).then(|| ("  ·  ".to_string(), col));
                sep.into_iter().chain(part)
            })
            .collect();
        let w: i32 = spans.iter().map(|(t, _)| str_width(t)).sum();
        // Span to align within, and the row: the clock's edges below it, or
        // the screen's (with a small margin) at the top/bottom.
        let (sh, margin) = (self.frame.h, 2);
        let (left, right, row) = match self.cli.status_pos {
            StatusPos::Below => (ox, ox + tw, status_row),
            StatusPos::Top => (margin, sw - margin, 1),
            StatusPos::Bottom => (margin, sw - margin, sh - self.edge_rows().1),
        };
        let mut x = match self.cli.status_align {
            StatusAlign::Left => left,
            StatusAlign::Center => left + (right - left - w) / 2,
            StatusAlign::Right => right - w,
        };
        for (text, c) in spans {
            self.frame.text(x, row, &text, c);
            x += str_width(&text);
        }
    }

    /// The popups, over everything else: the debug panel, then the keys.
    fn draw_popups(&mut self, now: f64) {
        if self.stats.shown() {
            self.draw_debug(now);
        }
        if self.help {
            self.draw_help();
        }
    }

    /// A bordered box with a blank interior that hides what's behind it, and
    /// its title on the top edge (`x`: where, from the box's left).
    fn draw_box(&mut self, (x0, y0, w, h): (i32, i32, i32, i32), title: &str, title_x: i32) {
        let theme = &self.themes[self.theme];
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                let ch = match (x - x0, y - y0) {
                    (0, 0) => '╭',
                    (dx, 0) if dx == w - 1 => '╮',
                    (0, dy) if dy == h - 1 => '╰',
                    (dx, dy) if dx == w - 1 && dy == h - 1 => '╯',
                    (_, 0) => '─',
                    (_, dy) if dy == h - 1 => '─',
                    (0, _) => '│',
                    (dx, _) if dx == w - 1 => '│',
                    _ => ' ',
                };
                // `put` keeps a background (nixie tubes); the popup covers it.
                self.frame.set(x, y, None);
                self.frame.put(x, y, ch, theme.dim);
            }
        }
        self.frame.text(x0 + title_x, y0, title, theme.flash);
    }

    /// The keybinding popup: a bordered box centered on the screen, drawn over
    /// whatever is underneath (its blank interior hides the clock behind it).
    fn draw_help(&mut self) {
        let keys = self.keys();
        let key_w = keys.iter().map(|(k, _)| str_width(k)).max().unwrap_or(0);
        let desc_w = keys.iter().map(|(_, d)| str_width(d)).max().unwrap_or(0);
        // Border + 2 padding on each side, 3 between columns; title row + gap + keys.
        let (w, h) = (key_w + desc_w + 3 + 6, keys.len() as i32 + 4);
        if w > self.frame.w || h > self.frame.h {
            self.draw_help_compact(key_w);
            return;
        }
        let (x0, y0) = ((self.frame.w - w) / 2, (self.frame.h - h) / 2);
        let title = " keys ";
        self.draw_box((x0, y0, w, h), title, (w - str_width(title)) / 2);
        let theme = &self.themes[self.theme];
        for (i, (key, desc)) in keys.iter().enumerate() {
            let y = y0 + 2 + i as i32;
            let col = theme.gradient_at(i as f32 / keys.len() as f32 * 0.5);
            self.frame.text(x0 + 3, y, key, col);
            self.frame
                .text(x0 + 3 + key_w + 3, y, desc, theme.flash.lerp(theme.dim, 0.35));
        }
    }

    /// The debug panel (`d`): frame rate, timings, output, CPU, memory,
    /// latency and caches, in a box in the top left corner.
    fn draw_debug(&mut self, now: f64) {
        let rows = self.debug_rows(now);
        let graphs: Vec<Option<String>> = rows.iter().map(|(k, _)| self.debug_graph(k)).collect();
        let key_w = rows.iter().map(|(k, _)| str_width(k)).max().unwrap_or(0);
        // The report row (no graph) may run on into the graph column.
        let val_w = rows
            .iter()
            .filter(|(k, _)| *k != "report")
            .map(|(_, v)| str_width(v))
            .fold(self.stats.value_w, i32::max);
        self.stats.value_w = val_w;
        let graph_w = if self.stats.graphs { GRAPH_W + 2 } else { 0 };
        let report_w = self.stats.report.as_deref().map_or(0, str_width);
        // Border + 1 padding on each side, 2 between columns.
        let (x0, y0) = (1, 0);
        let title = if self.stats.graphs {
            " debug: last 30s "
        } else {
            " debug "
        };
        self.draw_box(
            (
                x0,
                y0,
                key_w + 2 + (val_w + graph_w).max(report_w) + 4,
                rows.len() as i32 + 2,
            ),
            title,
            2,
        );
        let theme = &self.themes[self.theme];
        let (key_col, val_col) = (theme.gradient_at(0.0), theme.flash.lerp(theme.dim, 0.35));
        let graph_col = theme.gradient_at(0.5);
        for (i, ((key, val), graph)) in rows.iter().zip(&graphs).enumerate() {
            let y = y0 + 1 + i as i32;
            self.frame.text(x0 + 2, y, key, key_col);
            self.frame.text(x0 + 2 + key_w + 2, y, val, val_col);
            if let Some(g) = graph {
                let gx = x0 + 2 + key_w + 2 + val_w + 2;
                let (line, label) = g.split_at(g.char_indices().nth(crate::debug::HISTORY).map_or(g.len(), |(i, _)| i));
                self.frame.text(gx, y, line, graph_col);
                self.frame.text(gx + crate::debug::HISTORY as i32, y, label, val_col);
            }
        }
    }

    /// The graph after a debug panel row (with `g`): the last 30 seconds and
    /// their largest value, or the effects played.
    fn debug_graph(&self, key: &str) -> Option<String> {
        use crate::debug::{bytes, ms, sparkline, timeline};
        if !self.stats.graphs {
            return None;
        }
        let h = &self.stats.history;
        let dur = |f: fn(&crate::debug::Second) -> Duration| {
            let (line, max) = sparkline(h.iter().map(|s| f(s).as_secs_f64()));
            format!("{line} {}", ms(Duration::from_secs_f64(max)))
        };
        let num = |f: fn(&crate::debug::Second) -> f64, show: fn(f64) -> String| {
            let (line, max) = sparkline(h.iter().map(f));
            format!("{line} {}", show(max))
        };
        Some(match key {
            "fps" => num(|s| s.fps, |m| format!("{m:.0}")),
            "draw" => dur(|s| s.draw_max),
            "present" => dur(|s| s.present_max),
            "frame gap" => dur(|s| s.gap_max),
            "output" => num(|s| s.bytes_per_s, |m| format!("{}/s", bytes(m))),
            "cells" => num(|s| s.cells_avg, |m| format!("{m:.0}")),
            "cpu" => num(|s| s.cpu.unwrap_or(0.0), |m| format!("{:.1}%", m * 100.0)),
            "memory" => num(|s| s.memory.unwrap_or(0) as f64, bytes),
            "effect" => timeline(h.iter().map(|s| (s.effect.map(kind_name), s.effect_started))),
            _ => return None,
        })
    }

    /// Everything the debug and crash reports hold that the app knows: the
    /// terminal, state, timer, the panel's rows and history, and `screen`.
    fn report(&mut self, now: f64, screen: Option<String>) -> crate::debug::Report {
        let rows = self.debug_rows(now);
        let theme = &self.themes[self.theme];
        let nixie = if self.target.nixie.is_some() {
            "nixie tubes"
        } else if self.target.nixie_look.is_some() {
            "nixie fallback (tubes don't fit)"
        } else if self.target.vfd.is_some() {
            "vfd"
        } else if self.target.vfd_look.is_some() {
            "vfd fallback (doesn't fit)"
        } else if self.target.flip.is_some() {
            "flip display"
        } else if self.target.flip_look.is_some() {
            "flip display fallback (doesn't fit)"
        } else {
            "-"
        };
        let mode = match () {
            () if self.cli.clock => "clock",
            () if self.demo.is_some() => "demo",
            () if self.viewing => "viewer",
            () => "timer",
        };
        let state = vec![
            ("mode", mode.to_string()),
            ("font", format!("{:?}  {nixie}", self.cli.font).to_lowercase()),
            ("theme", theme.name.clone()),
            ("canvas", format!("{}x{}", self.target.w, self.target.h)),
            ("last effect", self.last_effect.map_or_else(|| "-".into(), kind_name)),
            (
                "pending",
                self.pending.as_ref().map_or_else(
                    || "-".into(),
                    |p| format!("ends at {:.3}s left, runs {:.3}s", p.end_left, p.dur),
                ),
            ),
            ("next effect", format!("{:.3} (app time {now:.3})", self.next_effect_at)),
            (
                "next mark",
                self.next_mark.map_or_else(|| "-".into(), |m| format!("{m:.3}s left")),
            ),
            (
                "finished at",
                self.finished_at.map_or_else(|| "-".into(), |t| format!("{t:.3}")),
            ),
        ];
        let size = Some((self.frame.w as u16, self.frame.h as u16));
        crate::debug::Report {
            sections: vec![
                (
                    "Terminal",
                    crate::debug::terminal_rows(&self.stats.probe, size, self.stats.bce),
                ),
                ("State", state),
                ("Timer", self.timer_rows()),
                ("Panel (last second)", rows),
            ],
            history: self.stats.history.clone(),
            minutes: self.stats.minutes.clone(),
            screen,
        }
    }

    /// The timer's state for the reports.
    fn timer_rows(&self) -> Vec<(&'static str, String)> {
        use std::fmt::Write as _;
        let secs = |d: Duration| format!("{:.3}s", d.as_secs_f64());
        let plan: Vec<String> = self
            .plan
            .iter()
            .map(|s| {
                let mut p = secs(s.dur);
                if let Some(l) = &s.label {
                    let _ = write!(p, ":{l}");
                }
                if let Some(t) = s.theme {
                    let _ = write!(p, "@{}", self.themes[t].name);
                }
                p
            })
            .collect();
        let now = jiff::ZonedDateTime::now();
        vec![
            ("left", secs(self.left)),
            ("elapsed", secs(self.elapsed)),
            ("total", secs(self.timer.total)),
            ("paused", self.timer.paused().to_string()),
            (
                "wall clock",
                if self.timer.synced() {
                    "yes (--until, --clock)"
                } else {
                    "no (boot clock)"
                }
                .to_string(),
            ),
            ("until", self.cli.until.clone().unwrap_or_else(|| "-".into())),
            ("segment", format!("{} of {}", self.seg + 1, self.plan.len())),
            ("plan", plan.join(" ")),
            ("handover", self.handover_state()),
            ("local time", now.strftime("%Y-%m-%d %H:%M:%S%.3f %z (%Z)").to_string()),
        ]
    }

    /// What the debug panel shows, row by row.
    fn debug_rows(&mut self, now: f64) -> Vec<(&'static str, String)> {
        use crate::debug::{bytes, ms};
        let animating = self.animating(now);
        let idle = (1.0 / crate::IDLE_FRAME.as_secs_f64()).round() as u32;
        let (fps_max, fps_idle) = (self.cli.fps, self.cli.fps.min(idle));
        let effect = match (&self.effect, self.last_effect) {
            (Some((_, start)), Some(kind)) => {
                format!("{} {:.1}s / {:.1}s", kind_name(kind), now - start, kind.max_duration())
            }
            _ if self.pending.is_some() => "waiting for its mark".to_string(),
            _ if self.next_effect_at.is_finite() => {
                format!("none, next in {:.1}s", (self.next_effect_at - now).max(0.0))
            }
            _ => "none".to_string(),
        };
        let tubes = self.target.nixie.is_some() || self.target.nixie_title.is_some();
        let (sw, sh) = (self.frame.w, self.frame.h);
        let bg = self.term_bg.map_or_else(
            || format!("unknown ({})", self.stats.probe.why_no_background().unwrap_or("?")),
            |Rgb(r, g, b)| format!("#{r:02x}{g:02x}{b:02x}"),
        );
        let screen = format!("{sw}x{sh}  bg {bg}{}", if self.stats.bce { "  bce" } else { "" });
        let latency = self.stats.key_latency.map_or_else(|| "press a key".to_string(), ms);
        let s = self.stats.summary();
        let state = if animating { "animating" } else { "idle" };
        let per_frame = if s.fps > 0.0 { s.bytes_per_s / s.fps } else { 0.0 };
        let full = match s.full_repaints {
            0 => String::new(),
            n => format!("  ({n} full)"),
        };
        let mut rows = vec![
            (
                "fps",
                format!("{:.1}  ({fps_max} max, {fps_idle} idle; {state})", s.fps),
            ),
            ("draw", format!("{} avg  {} max", ms(s.draw_avg), ms(s.draw_max))),
            (
                "present",
                format!("{} avg  {} max", ms(s.present_avg), ms(s.present_max)),
            ),
            ("frame gap", format!("{} max", ms(s.gap_max))),
            (
                "output",
                format!("{}/s  {}/frame", bytes(s.bytes_per_s), bytes(per_frame)),
            ),
            ("cells", format!("{:.0}/frame of {}{full}", s.cells_avg, sw * sh)),
            (
                "diff",
                format!(
                    "{:.0}% kept  {:.0}% by ±3 color",
                    (100.0 * (1.0 - s.cells_avg / f64::from((sw * sh).max(1)))).max(0.0),
                    100.0 * s.near_avg / f64::from((sw * sh).max(1)),
                ),
            ),
            (
                "cpu",
                s.cpu.map_or_else(|| "?".to_string(), |c| format!("{:.1}%", c * 100.0)),
            ),
            (
                "memory",
                s.memory.map_or_else(
                    || "?".to_string(),
                    |(b, peak)| format!("{}{}", bytes(b as f64), if peak { " (peak)" } else { "" }),
                ),
            ),
            ("key → screen", latency),
        ];
        if tubes {
            let cache = s.tubes.map_or_else(
                || "idle".to_string(),
                |(hit, drawn)| format!("{:.0}% hit  {drawn:.0} drawn/s", hit * 100.0),
            );
            rows.push(("tube cache", cache));
        }
        rows.push(("effect", effect));
        rows.push(("screen", screen));
        if let Some(r) = &self.stats.report {
            rows.push(("report", r.clone()));
        }
        rows
    }

    /// Popup fallback for screens too small for the box: no border, keys kept
    /// whole, descriptions cut to fit.
    fn draw_help_compact(&mut self, key_w: i32) {
        let theme = &self.themes[self.theme];
        let (sw, sh) = (self.frame.w, self.frame.h);
        let keys = self.keys();
        let n = keys.len() as i32;
        let y0 = ((sh - n) / 2).max(0);
        for y in y0..(y0 + n).min(sh) {
            for x in 0..sw {
                self.frame.set(x, y, None);
            }
        }
        let desc_x = 1 + key_w + 2;
        let room = (sw - desc_x).max(0) as usize;
        for (i, (key, desc)) in keys.iter().enumerate() {
            let y = y0 + i as i32;
            self.frame.text(1, y, key, theme.gradient_at(i as f32 / n as f32 * 0.5));
            let desc: String = if desc.chars().count() > room {
                desc.chars().take(room.saturating_sub(1)).chain(['…']).collect()
            } else {
                (*desc).to_string()
            };
            self.frame.text(desc_x, y, &desc, theme.flash.lerp(theme.dim, 0.35));
        }
    }

    /// The keys the help popup lists.
    fn keys(&self) -> &'static [(&'static str, &'static str)] {
        if self.demo.is_some() {
            DEMO_KEYS
        } else if self.cli.clock {
            CLOCK_KEYS
        } else {
            KEYS
        }
    }

    /// `--demo`'s control line at the bottom: theme and effect with their
    /// keys, shortened to what fits.
    fn draw_demo_bar(&mut self) {
        let Some(demo) = &self.demo else { return };
        let theme = &self.themes[self.theme];
        let (key, label, value) = (theme.flash, theme.dim, theme.gradient_at(0.0));
        let effect = demo.name();
        let count = |i: usize, n: usize| format!(" {}/{n}", i + 1);
        let mut parts: Vec<(String, Rgb)> = vec![
            ("← → ".into(), key),
            ("theme ".into(), label),
            (theme.name.clone(), value),
            (count(self.theme, self.themes.len()), label),
            ("    ↑ ↓ ".into(), key),
            ("effect ".into(), label),
            (effect, theme.gradient_at(0.3)),
            (count(demo.pick, demo.kinds.len()), label),
        ];
        let hints: [(String, Rgb); 8] = [
            ("    enter ".into(), key),
            ("replay  ".into(), label),
            ("a ".into(), key),
            (format!("auto {}  ", if demo.auto { "on" } else { "off" }), label),
            ("f ".into(), key),
            ("final seconds  ".into(), label),
            ("r ".into(), key),
            ("random effect  ·  h keys".into(), label),
        ];
        let width = |p: &[(String, Rgb)]| p.iter().map(|(t, _)| str_width(t)).sum::<i32>();
        let sw = self.frame.w;
        if width(&parts) + width(&hints) <= sw - 2 {
            parts.extend(hints);
        } else if width(&parts) > sw - 2 {
            // Just the names.
            parts = vec![parts[2].clone(), ("  ·  ".into(), label), parts[6].clone()];
        }
        let mut x = (sw - width(&parts)) / 2;
        let y = self.frame.h - 2;
        for (text, col) in parts {
            self.frame.text(x, y, &text, col);
            x += str_width(&text);
        }
    }

    /// Rows kept free at the (top, bottom) screen edge for an edge status
    /// line and `--demo`'s control line.
    fn edge_rows(&self) -> (i32, i32) {
        let demo = if self.demo.is_some() { 2 } else { 0 };
        match self.cli.status_pos {
            StatusPos::Below => (0, demo),
            StatusPos::Top => (2, demo),
            StatusPos::Bottom => (0, 2 + demo),
        }
    }

    /// Rows below the canvas: bar, and the status line when it sits below.
    /// Its row is always reserved so the clock doesn't jump when it appears.
    fn footer_height(&self) -> i32 {
        let status = if self.cli.status_pos == StatusPos::Below { 2 } else { 0 };
        i32::from(self.bar()) * 2 + status
    }

    /// Whether to show the progress bar (a clock has no progress).
    fn bar(&self) -> bool {
        self.cli.bar && !self.cli.clock
    }

    /// The nixie options.
    fn nixie_style(&self) -> nixie::Style {
        let cli = self.cli;
        nixie::Style {
            glass: !cli.no_glass,
            glass_tip: cli.glass_tip,
            unlit: f32::from(cli.unlit) / 100.0,
            glow: f32::from(cli.glow) / 100.0,
            brightness: f32::from(cli.brightness) / 100.0,
            tint: cli.nixie_color,
            separator: cli.separator,
            octants: cli.small_tubes.octants(),
            blink: cli.blink,
            flicker: cli.flicker,
            effect_glow: !cli.no_effect_glow,
        }
    }

    /// The VFD options. A clock has no timer state to show: no indicators.
    fn vfd_style(&self) -> crate::vfd::Style {
        let cli = self.cli;
        crate::vfd::Style {
            look: cli.vfd_style,
            tint: cli.vfd_color,
            unlit: f32::from(cli.unlit) / 100.0,
            glow: f32::from(cli.glow) / 100.0,
            brightness: f32::from(cli.brightness) / 100.0,
            grid: !cli.no_vfd_grid,
            panel: cli.vfd_panel,
            icons: !cli.no_vfd_icons && !cli.clock,
            nerd: !cli.no_nerdfont,
            blink: cli.blink,
        }
    }

    /// The flip-segment options.
    fn flip_style(&self) -> crate::flip::Style {
        let cli = self.cli;
        crate::flip::Style {
            look: cli.flip_style,
            tint: cli.flip_color,
            unlit: f32::from(cli.unlit) / 100.0,
            brightness: f32::from(cli.brightness) / 100.0,
            panel: cli.flip_panel,
            blink: cli.blink,
        }
    }

    /// The VFD's indicators as the timer stands.
    fn icons(&self) -> crate::vfd::Icons {
        let paused = self.timer.paused();
        crate::vfd::Icons {
            play: !paused && self.finished_at.is_none(),
            pause: paused,
            seq: self.plan.len() > 1,
            alert: self.in_final_seconds() && self.finished_at.is_none(),
            end: self.finished_at.is_some(),
            remote: self.viewing,
        }
    }

    /// The ways to show the title large, best first: in nixie tubes or on
    /// the VFD (with that font), else in the 3-row block font. None with small
    /// titles, or if it doesn't fit: then it's a line of text.
    fn large_titles(&self, title: &str) -> Vec<font::Glyphs> {
        if !self.title_large {
            return vec![];
        }
        let max_w = (self.frame.w - 4).max(0) as usize;
        // Large titles drop accents (`café` → `cafe`); the small one keeps them.
        let big = font::fold(title);
        let own = match self.cli.font {
            font::FontKind::Nixie => nixie::title(&big, max_w, self.nixie_style()).into_iter().collect(),
            font::FontKind::Vfd => crate::vfd::titles(&big, max_w, self.vfd_style()),
            _ => vec![],
        };
        if own.is_empty() && font::block_supports(&big) && font::block_width(&big, 1) <= max_w {
            return vec![font::block(&big, 1)];
        }
        own
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn app_with<'a>(cli: &'a Cli, themes: &'a [Theme], mins: &[u64]) -> App<'a> {
        let plan: Vec<Step> = mins
            .iter()
            .enumerate()
            .map(|(i, m)| Step {
                dur: Duration::from_secs(m * 60),
                label: Some(format!("s{i}")),
                theme: None,
            })
            .collect();
        let timer = Timer::new(plan[0].dur);
        let one = || vec![effects::Kind::Decrypt];
        App::new(
            cli,
            Pools {
                intro: one(),
                replay: one(),
                zero: one(),
            },
            themes,
            0,
            plan,
            timer,
        )
    }

    #[test]
    fn handover_carries_on_where_it_stood() {
        let cli = Cli::try_parse_from(["t-", "1m"]).unwrap();
        let themes = crate::theme::builtin();
        // Second segment, paused with 40s gone and 2m added.
        let mut old = app_with(&cli, &themes, &[1, 3]);
        old.remote("next", 0.0).unwrap();
        old.remote("add 2m", 0.0).unwrap();
        old.remote("pause", 0.0).unwrap();
        old.timer = Timer::resumed(&crate::clock::Snapshot {
            elapsed: Duration::from_secs(40),
            ..old.timer.snapshot()
        });
        let mut new = app_with(&cli, &themes, &[1, 3]);
        new.resume(&old.handover_state()).unwrap();
        new.sample();
        assert_eq!((new.seg, new.timer.total), (1, Duration::from_secs(5 * 60)));
        assert_eq!((new.elapsed, new.timer.paused()), (Duration::from_secs(40), true));
        assert_eq!((new.finished_at, new.tick(0.0)), (None, None));

        // A finished timer stays finished, without announcing it again.
        let mut old = app_with(&cli, &themes, &[1]);
        old.remote("sub 2m", 0.0).unwrap();
        assert!(old.tick(0.0).is_some());
        let mut new = app_with(&cli, &themes, &[1]);
        new.resume(&old.handover_state()).unwrap();
        assert!(new.completed());
        assert_eq!(new.tick(0.0), None);

        // Restarting an --until goes by its planned length, not one with time
        // added; an older timer sends only the total.
        let until = Cli::try_parse_from(["t-", "--until", "17:30"]).unwrap();
        let mut old = app_with(&until, &themes, &[30]);
        old.remote("add 10m", 0.0).unwrap();
        let state = old.handover_state();
        for (state, mins) in [(&*state, 30), (state.rsplit_once(' ').unwrap().0, 40)] {
            let mut new = app_with(&until, &themes, &[0]);
            new.resume(state).unwrap();
            assert_eq!(new.timer.total, Duration::from_secs(40 * 60));
            new.remote("restart", 0.0).unwrap();
            assert_eq!(new.timer.total, Duration::from_secs(mins * 60));
        }

        let mut new = app_with(&cli, &themes, &[1]);
        for bad in [
            "",
            "1 2 3",
            "0 1 1 1 0 0 1 1",
            "5 1 1 1 0 0",
            "0 1 1 1 2 0",
            "0 x 1 1 0 0",
        ] {
            assert!(new.resume(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn viewer_follows_the_timer_it_shows() {
        let cli = Cli::try_parse_from(["t-", "1m"]).unwrap();
        let themes = crate::theme::builtin();
        let mut owner = app_with(&cli, &themes, &[1, 3]);
        let mut view = app_with(&cli, &themes, &[1, 3]);
        view.viewing = true;
        view.resume(&owner.handover_state()).unwrap();

        // Paused and given more time there: the viewer shows it.
        owner.remote("pause", 0.0).unwrap();
        owner.remote("add 2m", 0.0).unwrap();
        view.sync(&owner.handover_state(), 1.0).unwrap();
        assert_eq!(
            (view.timer.paused(), view.timer.total),
            (true, Duration::from_secs(3 * 60))
        );

        // At zero the viewer waits for the timer to move on, then flashes.
        owner.remote("sub 5m", 0.0).unwrap();
        view.sync(&owner.handover_state(), 2.0).unwrap();
        assert_eq!((view.tick(2.0), view.seg), (None, 0));
        assert_eq!(owner.tick(2.0).map(|_| owner.seg), Some(1));
        view.sync(&owner.handover_state(), 2.1).unwrap();
        assert_eq!((view.seg, view.switched_at), (1, Some(2.1)));

        // Keys that change the timer are sent to it; the rest stay local.
        assert_eq!(view.remote_line_for(KeyCode::Char(' ')), Some("toggle"));
        assert_eq!(view.remote_line_for(KeyCode::Char('+')), Some("add 1m"));
        assert_eq!(view.remote_line_for(KeyCode::Enter), None);
        assert_eq!(view.remote_line_for(KeyCode::Char('e')), None);
        assert_eq!(view.remote_line_for(KeyCode::Char('q')), None);
    }

    #[test]
    fn sequence_advances_and_completes() {
        let cli = Cli::try_parse_from(["t-", "1m"]).unwrap();
        let themes = crate::theme::builtin();
        let mut app = app_with(&cli, &themes, &[1, 2]);
        assert_eq!(app.tick(0.0), None);
        assert_eq!(app.upcoming_text().as_deref(), Some("next: s1 2m"));
        assert!(app.status_json().contains(r"segment 1/2\nnext: s1 2m"));
        assert!(app.status_json().ends_with(r#""name":null}"#));
        app.name = Some("tea".into());
        assert!(app.status_json().contains(r#"next: s1 2m\nname: tea","#));
        assert!(app.status_json().ends_with(r#""name":"tea"}"#));
        assert_eq!(app.info_line(true), "headless\trunning\t01:00\ts0\t1/2");
        app.remote("sub 5m", 0.0).ok();
        assert_eq!(
            app.tick(1.0),
            Some(Event::SegmentDone {
                done: Some("s0".into()),
                next: Some("s1".into())
            })
        );
        assert_eq!((app.seg, app.title()), (1, Some("s1")));
        // Nothing comes after the last segment.
        assert_eq!(app.upcoming_text(), None);
        assert!(!app.completed());
        app.remote("sub 5m", 2.0).ok();
        assert_eq!(
            app.tick(3.0),
            Some(Event::Completed {
                done: Some("s1".into())
            })
        );
        assert!(app.completed());
        assert!(app.status_json().contains(r#""class":"done""#));
    }

    #[test]
    fn confirm_waits_for_next() {
        let cli = Cli::try_parse_from(["t-", "1m", "--confirm"]).unwrap();
        let themes = crate::theme::builtin();
        let mut app = app_with(&cli, &themes, &[1, 1]);
        app.remote("sub 5m", 0.0).ok();
        assert!(matches!(app.tick(1.0), Some(Event::SegmentDone { .. })));
        assert!(app.waiting() && app.seg == 0);
        assert_eq!(app.upcoming_text(), None, "the waiting line already names it");
        assert!(app.status_json().contains(r#""class":"waiting""#));
        app.remote("toggle", 2.0).ok();
        assert!(!app.waiting() && app.seg == 1);
    }

    #[test]
    fn quit_keys_close_the_help_popup_first() {
        let cli = Cli::try_parse_from(["t-", "1m"]).unwrap();
        let themes = crate::theme::builtin();
        let mut app = app_with(&cli, &themes, &[1]);
        let none = KeyModifiers::NONE;
        for quit in [KeyCode::Char('q'), KeyCode::Esc] {
            assert!(!app.on_key(KeyCode::Char('h'), none, 0.0));
            assert!(!app.on_key(quit, none, 0.0), "{quit:?} should only close the popup");
            assert!(!app.help);
        }
        assert!(
            app.on_key(KeyCode::Char('q'), none, 0.0),
            "q quits once the popup is closed"
        );
    }

    #[test]
    fn a_plain_done_text_is_not_repeated_below() {
        let themes = crate::theme::builtin();
        // Too big for any big font even wrapped (40x7): plain text, and only
        // the overtime under it. At 95x30 it wraps onto the VFD, and like a
        // short one in big letters keeps its words below: once either way.
        let long = "done didy-done, done, done, long text";
        for (text, w, h, plain) in [(long, 40, 7, true), (long, 95, 30, false), ("BREAK", 120, 40, false)] {
            let cli = Cli::try_parse_from(["t-", "1m", "--font", "vfd", "--done-text", text]).unwrap();
            let none = || vec![effects::Kind::Off];
            let pools = Pools {
                intro: none(),
                replay: none(),
                zero: none(),
            };
            let plan = vec![Step {
                dur: Duration::from_secs(60),
                label: None,
                theme: None,
            }];
            let mut app = App::new(&cli, pools, &themes, 0, plan, Timer::new(Duration::from_secs(60)));
            app.resize(w, h);
            app.remote("sub 5m", 0.0).ok();
            app.tick(1.0);
            assert!(app.completed());
            app.draw(1.0, &mut rand::rng());
            let shown = app.frame.chars();
            assert_eq!(shown.matches(text).count(), 1, "{text} at {w}x{h}: {shown:?}");
            assert!(shown.contains("+00:0"), "{text} at {w}x{h}: overtime shown");
            assert_eq!(app.face_rows == 1, plain, "{text} at {w}x{h}");
        }
    }

    #[test]
    fn a_vfd_title_has_the_displays_pixels() {
        let themes = crate::theme::builtin();
        let lay = |args: &[&str], (w, h): (u16, u16)| {
            let cli = Cli::try_parse_from([&["t-", "25m", "--font", "vfd"], args].concat()).unwrap();
            let dur = Duration::from_secs(25 * 60);
            let plan = vec![Step {
                dur,
                label: None,
                theme: None,
            }];
            let none = || vec![effects::Kind::Off];
            let pools = Pools {
                intro: none(),
                replay: none(),
                zero: none(),
            };
            let mut app = App::new(&cli, pools, &themes, 0, plan, Timer::new(dur));
            app.resize(w, h);
            app.layout(0.0);
            app.target
        };
        // Whether the characters are braille (else blocks), if there are any.
        let braille = |cells: &[char]| {
            let ch = cells.iter().find(|&&c| c != ' ')?;
            Some(('\u{2800}'..='\u{28ff}').contains(ch))
        };
        let (mut blocks, mut dots) = (0, 0);
        for look in ["matrix", "segment"] {
            for title in ["focus", "deep work", "a rather long title for this"] {
                for size in [(24, 10), (40, 12), (64, 20), (80, 24), (101, 30), (120, 40), (250, 70)] {
                    let at = format!("{look} {title:?} at {size:?}");
                    let bare = lay(&["--vfd-style", look], size);
                    let t = lay(&["--vfd-style", look, "-t", title], size);
                    let (clock, under) = t.chars.split_at(t.title_row * t.w);
                    if t.vfd_title.is_some() {
                        assert_eq!(braille(clock), braille(under), "{at}");
                        *(if braille(under) == Some(true) {
                            &mut dots
                        } else {
                            &mut blocks
                        }) += 1;
                    }
                    if size == (250, 70) {
                        assert!(t.vfd_title.is_some(), "{at}: room for a large title");
                    }
                    // Only a room too low for both costs the digits their half blocks.
                    if size.1 >= 24 {
                        assert_eq!(braille(clock), braille(&bare.chars), "{at}");
                    }
                }
            }
        }
        assert!(blocks > 0 && dots > 0, "{blocks} in half blocks, {dots} in braille");
    }

    #[test]
    fn a_tiny_terminal_still_shows_the_clock_beside_the_title() {
        let themes = crate::theme::builtin();
        // `focus` is too long for the block font: a plain title (with nixie, a
        // clock too small for tubes); `s0` fits it, but leaves no row for the clock.
        for (font, title) in [("nixie", "focus"), ("auto", "s0")] {
            let cli = Cli::try_parse_from(["t-", "1m", "--font", font, "-t", title]).unwrap();
            let plan = vec![Step {
                dur: Duration::from_secs(60),
                label: None,
                theme: None,
            }];
            let none = || vec![effects::Kind::Off];
            let pools = Pools {
                intro: none(),
                replay: none(),
                zero: none(),
            };
            let mut app = App::new(&cli, pools, &themes, 0, plan, Timer::new(Duration::from_secs(60)));
            app.resize(14, 4);
            app.draw(0.0, &mut rand::rng());
            let shown = app.frame.chars();
            assert!(
                shown.contains(title) && shown.contains(':'),
                "{font} {title}: {shown:?}"
            );
        }
    }

    #[test]
    fn short_timers_get_short_effects_or_none() {
        use effects::Kind;
        let cli = Cli::try_parse_from(["t-", "1m"]).unwrap();
        let themes = crate::theme::builtin();
        let all = || vec![Kind::Highlight, Kind::Decrypt, Kind::Blackhole, Kind::Matrix];
        let with_secs = |secs: u64| {
            let plan = vec![Step {
                dur: Duration::from_secs(secs),
                label: None,
                theme: None,
            }];
            let timer = Timer::new(plan[0].dur);
            App::new(
                &cli,
                Pools {
                    intro: all(),
                    replay: all(),
                    zero: all(),
                },
                &themes,
                0,
                plan,
                timer,
            )
        };
        // The final 10 seconds are effect-free, so a 10s timer gets none at all...
        assert_eq!(with_secs(10).effect_choices(f32::INFINITY), []);
        // ...12s leaves ~2s: only the short highlight fits...
        assert_eq!(with_secs(12).effect_choices(f32::INFINITY), [Kind::Highlight]);
        // ...14s leaves ~4s: everything but the long ones.
        assert_eq!(
            with_secs(14).effect_choices(f32::INFINITY),
            [Kind::Highlight, Kind::Decrypt]
        );
        assert_eq!(with_secs(60).effect_choices(f32::INFINITY).len(), 4);
    }

    #[test]
    fn aligned_effects_step_by_every_rounded_up() {
        let themes = crate::theme::builtin();
        let mark_after = |args: &[&str], mark: f64| {
            let cli = Cli::try_parse_from([&["t-", "1h"], args].concat()).unwrap();
            app_with(&cli, &themes, &[60]).mark_after(mark)
        };
        assert_eq!(
            mark_after(&["--effect-align", "10", "--every", "15"], 1500.0),
            Some(1480.0)
        );
        assert_eq!(
            mark_after(&["--effect-align", "30", "--every", "10"], 1500.0),
            Some(1470.0)
        );
        assert_eq!(
            mark_after(&["--effect-align", "30", "--every", "30"], 1500.0),
            Some(1470.0)
        );
        assert_eq!(mark_after(&["--effect-align", "5", "--every", "12"], 40.0), Some(25.0));
        // No replays, or a mark inside the final seconds: no next mark.
        assert_eq!(mark_after(&["--effect-align", "10", "--every", "0"], 1500.0), None);
        assert_eq!(mark_after(&["--effect-align", "10", "--every", "15"], 25.0), None);
        assert_eq!(mark_after(&["--every", "15"], 1500.0), None);
    }

    #[test]
    fn demo_keys_pick_theme_and_effect() {
        use effects::Kind;
        let cli = Cli::try_parse_from(["t-", "--demo", "--effect", "rain"]).unwrap();
        let themes = crate::theme::builtin();
        let mut app = app_with(&cli, &themes, &[25]);
        let key = |app: &mut App, code| assert!(!app.on_key(code, KeyModifiers::NONE, 1.0));
        let kinds = app.demo.as_ref().unwrap().kinds.len();
        assert_eq!(app.demo.as_ref().unwrap().kind(), Kind::Rain, "starts on --effect");
        assert!(!app.demo.as_ref().unwrap().kinds.contains(&Kind::Off));

        // Arrows wrap around both lists.
        key(&mut app, KeyCode::Left);
        assert_eq!(app.theme, themes.len() - 1);
        key(&mut app, KeyCode::Right);
        key(&mut app, KeyCode::Right);
        assert_eq!(app.theme, 1);
        key(&mut app, KeyCode::Down);
        assert_eq!(app.demo.as_ref().unwrap().kind(), Kind::Beams);
        for _ in 0..kinds {
            key(&mut app, KeyCode::Up);
        }
        assert_eq!(app.demo.as_ref().unwrap().kind(), Kind::Beams);
        assert_eq!(app.effect_choices(f32::INFINITY), [Kind::Beams]);
        assert_eq!(app.demo_choice(), Some((themes[1].name.clone(), "beams".to_string())));

        // r picks another effect and keeps the theme.
        key(&mut app, KeyCode::Char('r'));
        assert_eq!(app.theme, 1);
        assert_ne!(app.demo.as_ref().unwrap().pick, 2);
        app.demo.as_mut().unwrap().pick = 2;

        // f jumps to just before the final seconds; after zero it goes back.
        key(&mut app, KeyCode::Char('f'));
        assert_eq!(app.timer.total, Duration::from_secs(12));
        app.timer = Timer::new(Duration::ZERO);
        assert!(matches!(app.tick(2.0), Some(Event::Completed { .. })));
        assert_eq!(app.tick(2.0 + DONE_FLASH_FOR + 1.5), None);
        assert_eq!((app.timer.total, app.finished_at), (Duration::from_secs(25 * 60), None));

        // Other keys work as usual; q still quits.
        key(&mut app, KeyCode::Char('h'));
        assert!(app.help);
        key(&mut app, KeyCode::Char('q'));
        assert!(app.on_key(KeyCode::Char('q'), KeyModifiers::NONE, 1.0));
    }

    /// Make `secs` of the timer have passed.
    fn aged(app: &mut App, secs: u64) {
        app.timer = Timer::resumed(&Snapshot {
            elapsed: Duration::from_secs(secs),
            ..app.timer.snapshot()
        });
    }

    #[test]
    fn changed_time_after_zero_counts_from_now() {
        let themes = crate::theme::builtin();
        for args in [&["t-", "1m"][..], &["t-", "1m", "--confirm"]] {
            let cli = Cli::try_parse_from(args).unwrap();
            // The last segment, or the first one waiting: 3m over.
            let mut app = app_with(&cli, &themes, if cli.confirm { &[5, 5] } else { &[5] });
            aged(&mut app, 8 * 60);
            assert!(app.tick(0.0).is_some());
            app.remote("add 1m", 1.0).unwrap();
            assert_eq!(app.tick(1.0), None, "not announced again");
            assert_eq!(app.left_secs(), 60);
            // A restart is as long as planned, also with no time left in the total.
            app.remote("sub 90m", 2.0).unwrap();
            assert!(app.tick(2.0).is_some());
            assert!(app.remote("sub 1m", 2.0).unwrap_err().contains("already up"));
            assert_eq!(app.overtime_secs(), app.timer.elapsed().as_secs(), "total is still 0");
            app.remote("restart", 3.0).unwrap();
            assert_eq!(app.tick(3.0), None);
            assert_eq!(app.left_secs(), 300);
        }
    }

    #[test]
    fn until_shows_the_real_end() {
        let cli = Cli::try_parse_from(["t-", "--until", "tomorrow 17:30"]).unwrap();
        let themes = crate::theme::builtin();
        let mut app = app_with(&cli, &themes, &[30]);
        let at = |s: &str| s.parse::<jiff::ZonedDateTime>().unwrap();
        app.timer = Timer::until(std::time::SystemTime::now() + Duration::from_secs(1800));
        // Just short of the whole minute, as `left` is read before `wall`.
        app.wall = at("2026-06-05T17:00:00[UTC]");
        app.left = Duration::from_micros(1_799_999_990);
        assert_eq!(app.state_text().as_deref(), Some("until 17:30"));
        app.left += Duration::from_secs(90);
        assert_eq!(app.state_text().as_deref(), Some("until 17:31:30"));
        app.wall = at("2026-06-04T17:31:30[UTC]");
        app.left = Duration::from_secs(86_400 - 90);
        assert_eq!(app.state_text().as_deref(), Some("until 2026-06-05 17:30"));
    }

    #[test]
    fn added_time_plans_aligned_effects_again() {
        let cli = Cli::try_parse_from(["t-", "1m", "--effect-align", "10"]).unwrap();
        let themes = crate::theme::builtin();
        // The last mark is behind: no more effects planned.
        let planned_out = |app: &mut App| {
            aged(app, 105);
            app.sample();
            app.next_effect_at = f64::INFINITY;
        };
        let mut app = app_with(&cli, &themes, &[2]);
        let mut view = app_with(&cli, &themes, &[2]);
        planned_out(&mut app);
        planned_out(&mut view);
        view.sync(&app.handover_state(), 1.0).unwrap();
        assert!(view.next_effect_at.is_infinite(), "nothing was added");
        app.remote("add 20m", 2.0).unwrap();
        view.sync(&app.handover_state(), 2.0).unwrap();
        assert_eq!((app.next_effect_at, view.next_effect_at), (2.0, 2.0));
    }

    #[test]
    fn remote_commands() {
        let cli = Cli::try_parse_from(["t-", "1m"]).unwrap();
        let themes = crate::theme::builtin();
        let mut app = app_with(&cli, &themes, &[1]);
        app.remote("pause", 0.0).ok();
        assert!(app.timer.paused());
        assert!(app.status_json().contains(r#""class":"paused""#));
        app.remote("add 2m", 0.0).ok();
        assert_eq!(app.timer.total, Duration::from_secs(180));
        assert!(matches!(app.remote("stop", 0.0), Ok(Reply::Stop)));
        assert!(app.remote("next", 0.0).unwrap_err().contains("last segment"));
        assert!(app.remote("add soon", 0.0).unwrap_err().contains("needs a duration"));
        assert!(app.remote("dance", 0.0).unwrap_err().contains("unknown command"));
    }

    #[test]
    fn clock_shows_the_time_of_day() {
        let themes = crate::theme::builtin();
        let face = |args: &[&str]| {
            let cli = Cli::try_parse_from(args).unwrap();
            let mut app = App::new(
                &cli,
                Pools {
                    intro: vec![],
                    replay: vec![],
                    zero: vec![],
                },
                &themes,
                0,
                vec![Step {
                    dur: Duration::from_secs(3600),
                    label: None,
                    theme: None,
                }],
                crate::clock::clock_timer(),
            );
            app.wall = jiff::civil::date(2026, 11, 23)
                .at(7, 5, 9, 456_000_000)
                .to_zoned_datetime(jiff::tz::TimeZone::system())
                .unwrap();
            // Timer keys do nothing to a clock.
            let total = app.timer.total;
            for c in [' ', '+', '-', 'r'] {
                app.on_key(KeyCode::Char(c), KeyModifiers::NONE, 0.0);
            }
            assert!(!app.timer.paused());
            assert_eq!(app.timer.total, total);
            assert!(app.timer.synced());
            app.clock_face()
        };
        assert_eq!(face(&["t-", "--clock"]), "07:05:09");
        assert_eq!(face(&["t-", "--clock", "--hide-seconds"]), "07:05");
        assert_eq!(face(&["t-", "--clock", "-d", "1"]), "07:05:09.4");
        assert_eq!(
            face(&["t-", "--clock", "-d", "2", "--clock-format", "12h"]),
            "7:05:09.45 AM"
        );
        assert_eq!(face(&["t-", "--clock", "-d", "2", "--hide-seconds"]), "07:05");
        assert_eq!(face(&["t-", "--clock", "--clock-format", "12h"]), "7:05:09 AM");
        assert_eq!(
            face(&[
                "t-",
                "--clock",
                "--clock-format",
                "12h",
                "--pad-hours",
                "--hide-seconds"
            ]),
            "07:05 AM"
        );
        // Both formats stay in the big default font.
        assert!(font::shadow_supports("12:59:59.99 AM") && font::shadow_supports("1:00 PM"));
        assert!(Cli::try_parse_from(["t-", "--clock", "5m"]).is_err());
        assert!(Cli::try_parse_from(["t-", "--clock", "--until", "17:00"]).is_err());
    }

    #[test]
    fn clock_timer_ticks_with_the_wall_clock() {
        let timer = crate::clock::clock_timer();
        let left = timer.total.saturating_sub(timer.elapsed());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        // Target is a whole local day: left + now + the UTC offset lands on one
        // (give or take the read gap).
        let utc_offset = jiff::ZonedDateTime::now().offset().seconds();
        let sum = (left + now).as_secs_f64() + f64::from(utc_offset);
        let off = sum - (sum / 86_400.0).round() * 86_400.0;
        assert!(off.abs() < 0.1, "{off}");
    }
}
