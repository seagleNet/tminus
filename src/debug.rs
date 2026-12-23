//! The debug panel's numbers (`d` in the timer): frame rate, time spent
//! drawing and writing, output, CPU, memory and key latency.
//!
//! The TUI loop records one `Sample` per frame; the panel shows a summary of
//! the last second, worked out a few times a second so it can be read (and so
//! the panel itself doesn't rewrite cells every frame). Each whole second is
//! also kept (`Second`, the last `HISTORY` of them, recorded while the panel
//! is closed too) for its graphs (`g`) and the report (`w`), and each whole
//! minute for an hour (`Minute`). Events (keys, effects, segments, resizes,
//! remote commands, suspends) go to a log of the last `EVENTS` (`event`).
//! The same report is written on a panic (`install_crash_hook`), from what
//! the TUI loop last handed over (`set_crash_context`, once a second).

use std::{
    collections::VecDeque,
    ffi::OsString,
    path::PathBuf,
    sync::{LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::effects::Kind;

/// Seconds of history the graphs and the report cover.
pub const HISTORY: usize = 30;
/// Minutes of history the report covers.
pub const MINUTES: usize = 60;
/// Events the log keeps.
pub const EVENTS: usize = 200;

/// How much history the summary covers.
const WINDOW: Duration = Duration::from_secs(1);
/// How often the summary (and so the panel's text) is worked out again.
const REFRESH: Duration = Duration::from_millis(250);

/// One frame, as the TUI loop measured it.
#[derive(Clone, Copy)]
pub struct Sample {
    /// When the frame was presented.
    pub at: Instant,
    /// Building the frame (`App::draw`).
    pub draw: Duration,
    /// Diffing it and writing it out (`Term::present`).
    pub present: Duration,
    /// Bytes written to the terminal.
    pub bytes: u64,
    /// Cells rewritten.
    pub cells: usize,
    /// Cells not rewritten only thanks to the diff's color tolerance.
    pub near: usize,
    /// The whole screen was repainted (first frame, resize, background change).
    pub full: bool,
    /// The effect playing, and when it started (in the app's time).
    pub effect: Option<(Kind, f64)>,
}

/// One second of history.
#[derive(Clone, Copy, Default)]
pub struct Second {
    pub fps: f64,
    pub draw_max: Duration,
    pub present_max: Duration,
    /// Longest gap between two frames that ended in this second.
    pub gap_max: Duration,
    pub bytes_per_s: f64,
    pub cells_avg: f64,
    pub full_repaints: usize,
    /// CPU time per wall time (1.0 = one core).
    pub cpu: Option<f64>,
    /// Resident memory at its end.
    pub memory: Option<u64>,
    /// The effect playing (the last one seen in the second).
    pub effect: Option<Kind>,
    /// An effect started in this second.
    pub effect_started: bool,
}

/// One minute of history, summed up from its seconds.
#[derive(Clone, Copy, Default)]
pub struct Minute {
    pub fps: f64,
    pub draw_max: Duration,
    pub gap_max: Duration,
    pub bytes_per_s: f64,
    pub cpu: Option<f64>,
    pub memory: Option<u64>,
    /// Effects started.
    pub effects: usize,
}

impl Minute {
    fn of(secs: &[Second]) -> Self {
        let n = secs.len().max(1) as f64;
        let cpus: Vec<f64> = secs.iter().filter_map(|s| s.cpu).collect();
        Minute {
            fps: secs.iter().map(|s| s.fps).sum::<f64>() / n,
            draw_max: secs.iter().map(|s| s.draw_max).max().unwrap_or_default(),
            gap_max: secs.iter().map(|s| s.gap_max).max().unwrap_or_default(),
            bytes_per_s: secs.iter().map(|s| s.bytes_per_s).sum::<f64>() / n,
            cpu: (!cpus.is_empty()).then(|| cpus.iter().sum::<f64>() / cpus.len() as f64),
            memory: secs.iter().rev().find_map(|s| s.memory),
            effects: secs.iter().filter(|s| s.effect_started).count(),
        }
    }
}

/// The second being summed up.
struct Bucket {
    start: Instant,
    cpu_start: Option<Duration>,
    frames: usize,
    cells: usize,
    bytes: u64,
    sum: Second,
}

/// The last second, summed up.
#[derive(Clone, Default)]
pub struct Summary {
    pub fps: f64,
    pub draw_avg: Duration,
    pub draw_max: Duration,
    pub present_avg: Duration,
    pub present_max: Duration,
    /// Longest gap between two frames.
    pub gap_max: Duration,
    pub bytes_per_s: f64,
    pub cells_avg: f64,
    /// Cells per frame the color tolerance kept from being rewritten.
    pub near_avg: f64,
    pub full_repaints: usize,
    /// CPU time used per wall time since the last summary (1.0 = one core).
    pub cpu: Option<f64>,
    /// Resident memory in bytes, and whether it's the peak rather than now.
    pub memory: Option<(u64, bool)>,
    /// Nixie tube cache since the last summary: the share of tubes taken
    /// from it, and tubes drawn per second.
    pub tubes: Option<(f64, f64)>,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools, reason = "independent switches and flags")]
pub struct Stats {
    /// The panel is open (`d`).
    shown: bool,
    /// The widest the value column has been since it opened: the box only
    /// grows, or it would jump as rows change length.
    pub value_w: i32,
    samples: VecDeque<Sample>,
    /// From reading a key to the frame showing it, for the last key.
    pub key_latency: Option<Duration>,
    /// The terminal clears with the background color (terminfo `bce`).
    pub bce: bool,
    summary: Summary,
    /// When `summary` was worked out, and the CPU time and tube cache
    /// counters then (for rates).
    summed_at: Option<Instant>,
    cpu_then: Option<Duration>,
    tubes_then: (u64, u64),
    /// The graphs are shown (`g`).
    pub graphs: bool,
    /// Where the last report (`w`) went, shown until the panel closes.
    pub report: Option<String>,
    /// What the terminal answered at startup.
    pub probe: crate::term::Probe,
    /// The last `HISTORY` seconds, oldest first.
    pub history: VecDeque<Second>,
    bucket: Option<Bucket>,
    last_at: Option<Instant>,
    /// When the last effect seen started.
    last_fx_start: Option<f64>,
    /// The last `MINUTES` minutes, oldest first, and the seconds of the
    /// one going on.
    pub minutes: VecDeque<Minute>,
    this_minute: Vec<Second>,
    /// A second was closed since this was last cleared (the TUI loop then
    /// hands the crash report a fresh context).
    pub second_closed: bool,
    /// A report was asked for (`w`): written at the next draw.
    pub report_due: bool,
}

impl Stats {
    /// Open or close the panel. It opens at its smallest, and without rates
    /// averaged over the time it was closed.
    pub fn toggle(&mut self) {
        self.shown = !self.shown;
        self.value_w = 0;
        self.report = None;
        self.summed_at = None;
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    pub fn record(&mut self, s: Sample) {
        self.add_to_history(&s);
        while self.samples.front().is_some_and(|f| s.at.duration_since(f.at) > WINDOW) {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    /// Add a frame to the second it falls in; a frame a second or more after
    /// the second began closes it and starts the next.
    fn add_to_history(&mut self, s: &Sample) {
        let gap = self.last_at.map(|t| s.at.duration_since(t));
        self.last_at = Some(s.at);
        // What a frame shows played since the frame before it: its effect
        // counts for the second that frame closes, not the one it opens.
        let started = s.effect.is_some_and(|(_, at)| self.last_fx_start != Some(at));
        if let Some((_, at)) = s.effect {
            self.last_fx_start = Some(at);
        }
        let add_effect = |sum: &mut Second| {
            sum.effect = s.effect.map(|(k, _)| k).or(sum.effect);
            sum.effect_started |= started;
        };
        let mut closed = false;
        if let Some(b) = self.bucket.as_mut()
            && s.at.duration_since(b.start) >= Duration::from_secs(1)
        {
            add_effect(&mut b.sum);
            closed = true;
            let wall = s.at.duration_since(b.start).as_secs_f64();
            let cpu_now = cpu_time();
            let mut sec = b.sum;
            sec.fps = b.frames as f64 / wall;
            sec.bytes_per_s = b.bytes as f64 / wall;
            sec.cells_avg = b.cells as f64 / b.frames.max(1) as f64;
            sec.cpu = cpu_now
                .zip(b.cpu_start)
                .map(|(now, then)| now.saturating_sub(then).as_secs_f64() / wall);
            sec.memory = memory().map(|(m, _)| m);
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(sec);
            self.second_closed = true;
            self.this_minute.push(sec);
            if self.this_minute.len() == 60 {
                if self.minutes.len() == MINUTES {
                    self.minutes.pop_front();
                }
                self.minutes.push_back(Minute::of(&self.this_minute));
                self.this_minute.clear();
            }
            self.bucket = Some(Bucket {
                start: s.at,
                cpu_start: cpu_now,
                frames: 0,
                cells: 0,
                bytes: 0,
                sum: Second::default(),
            });
        }
        let b = self.bucket.get_or_insert_with(|| Bucket {
            start: s.at,
            cpu_start: cpu_time(),
            frames: 0,
            cells: 0,
            bytes: 0,
            sum: Second::default(),
        });
        b.frames += 1;
        b.cells += s.cells;
        b.bytes += s.bytes;
        let sum = &mut b.sum;
        sum.draw_max = sum.draw_max.max(s.draw);
        sum.present_max = sum.present_max.max(s.present);
        sum.gap_max = sum.gap_max.max(gap.unwrap_or_default());
        sum.full_repaints += usize::from(s.full);
        if !closed {
            add_effect(sum);
        }
    }

    /// The summary, worked out again when it's older than `REFRESH`.
    pub fn summary(&mut self) -> &Summary {
        let now = Instant::now();
        if self.summed_at.is_some_and(|t| now.duration_since(t) < REFRESH) {
            return &self.summary;
        }
        let since = self.summed_at.map(|t| now.duration_since(t));
        self.summed_at = Some(now);

        let n = self.samples.len();
        let span = match (self.samples.front(), self.samples.back()) {
            (Some(a), Some(b)) if n > 1 => b.at.duration_since(a.at).as_secs_f64(),
            _ => 0.0,
        };
        let avg = |d: Duration| if n == 0 { Duration::ZERO } else { d / n as u32 };
        let draw: Duration = self.samples.iter().map(|s| s.draw).sum();
        let present: Duration = self.samples.iter().map(|s| s.present).sum();
        // Rates over the frames after the first (their intervals span `span`).
        let bytes: u64 = self.samples.iter().skip(1).map(|s| s.bytes).sum();
        let gap_max = self
            .samples
            .iter()
            .zip(self.samples.iter().skip(1))
            .map(|(a, b)| b.at.duration_since(a.at))
            .max()
            .unwrap_or_default();

        let cpu_now = cpu_time();
        let cpu = match (cpu_now, self.cpu_then, since) {
            (Some(now), Some(then), Some(wall)) if !wall.is_zero() => {
                Some(now.saturating_sub(then).as_secs_f64() / wall.as_secs_f64())
            }
            _ => None,
        };
        self.cpu_then = cpu_now;

        let tubes_now = crate::nixie::cache_counts();
        let (hits, drawn) = (tubes_now.0 - self.tubes_then.0, tubes_now.1 - self.tubes_then.1);
        self.tubes_then = tubes_now;

        self.summary = Summary {
            fps: if span > 0.0 { (n - 1) as f64 / span } else { 0.0 },
            draw_avg: avg(draw),
            draw_max: self.samples.iter().map(|s| s.draw).max().unwrap_or_default(),
            present_avg: avg(present),
            present_max: self.samples.iter().map(|s| s.present).max().unwrap_or_default(),
            gap_max,
            bytes_per_s: if span > 0.0 { bytes as f64 / span } else { 0.0 },
            cells_avg: if n == 0 {
                0.0
            } else {
                self.samples.iter().map(|s| s.cells).sum::<usize>() as f64 / n as f64
            },
            near_avg: if n == 0 {
                0.0
            } else {
                self.samples.iter().map(|s| s.near).sum::<usize>() as f64 / n as f64
            },
            full_repaints: self.samples.iter().filter(|s| s.full).count(),
            cpu,
            memory: memory(),
            tubes: since.filter(|_| hits + drawn > 0).map(|wall| {
                (
                    hits as f64 / (hits + drawn) as f64,
                    drawn as f64 / wall.as_secs_f64().max(1e-3),
                )
            }),
        };
        &self.summary
    }
}

/// CPU time this process has used (user + system).
#[cfg(unix)]
fn cpu_time() -> Option<Duration> {
    // SAFETY: `rusage` is plain data; all zeroes is a valid value.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is a valid, writable rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut ru) } != 0 {
        return None;
    }
    let tv = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
    Some(tv(ru.ru_utime) + tv(ru.ru_stime))
}

#[cfg(not(unix))]
fn cpu_time() -> Option<Duration> {
    None
}

/// Resident memory in bytes: current on Linux, the peak elsewhere (`true`).
#[cfg(target_os = "linux")]
fn memory() -> Option<(u64, bool)> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some((pages * u64::try_from(page).ok()?, false))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn memory() -> Option<(u64, bool)> {
    // SAFETY: as in `cpu_time`.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is a valid, writable rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut ru) } != 0 {
        return None;
    }
    // macOS reports bytes (Linux would be KiB, but it reads statm above).
    Some((ru.ru_maxrss as u64, true))
}

#[cfg(not(unix))]
fn memory() -> Option<(u64, bool)> {
    None
}

/// A graph of `values` (oldest first) in `HISTORY` block characters, newest
/// on the right, scaled from zero to their largest, and that largest.
pub fn sparkline(values: impl Iterator<Item = f64>) -> (String, f64) {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let values: Vec<f64> = values.collect();
    let max = values.iter().copied().fold(0.0, f64::max);
    let mut line = " ".repeat(HISTORY.saturating_sub(values.len()));
    for v in values {
        let level = if max > 0.0 { (v / max * 7.0).round() as usize } else { 0 };
        line.push(BARS[level.min(7)]);
    }
    (line, max)
}

/// The effects over the last `HISTORY` seconds (oldest first, each with
/// whether one started in it): each effect's seconds as `├name──`, cut to
/// fit, and `·` without one.
pub fn timeline(effects: impl Iterator<Item = (Option<String>, bool)>) -> String {
    let effects: Vec<(Option<String>, bool)> = effects.collect();
    let mut line = " ".repeat(HISTORY.saturating_sub(effects.len()));
    let mut i = 0;
    while i < effects.len() {
        let run = 1 + effects[i + 1..]
            .iter()
            .take_while(|(e, started)| *e == effects[i].0 && !(e.is_some() && *started))
            .count();
        match &effects[i].0 {
            None => line.extend(std::iter::repeat_n('·', run)),
            Some(name) => {
                let label = std::iter::once('├').chain(name.chars()).chain(std::iter::repeat('─'));
                line.extend(label.take(run));
            }
        }
        i += run;
    }
    line
}

/// The config file and the arguments it added.
type FromConfig = Option<(PathBuf, Vec<OsString>)>;

/// The command line and what the config added to it, for the report.
static INVOCATION: OnceLock<(Vec<OsString>, FromConfig)> = OnceLock::new();

/// Remember the command line and the config's arguments (put before it).
pub fn set_invocation(argv: &[OsString], config: FromConfig) {
    LazyLock::force(&START);
    let _ = INVOCATION.set((argv.to_vec(), config));
}

/// A titled list of `name  value` lines in the report.
pub type Section = (&'static str, Vec<(&'static str, String)>);

/// What a report holds besides the system, command line and events.
#[derive(Clone, Default)]
pub struct Report {
    pub sections: Vec<Section>,
    pub history: VecDeque<Second>,
    pub minutes: VecDeque<Minute>,
    /// The screen as text, without popups.
    pub screen: Option<String>,
}

/// When the process started, for event times.
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// The event log: time since start and what happened.
static LOG: Mutex<VecDeque<(Duration, String)>> = Mutex::new(VecDeque::new());

/// Log an event for the report (keeps the last `EVENTS`).
pub fn event(text: impl Into<String>) {
    let at = START.elapsed();
    let mut log = LOG.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if log.len() == EVENTS {
        log.pop_front();
    }
    log.push_back((at, text.into()));
}

/// What the TUI loop last handed over for a crash report.
static CRASH: Mutex<Option<Report>> = Mutex::new(None);

/// Hand over what a crash report should hold (the TUI loop, once a second).
pub fn set_crash_context(report: Report) {
    if let Ok(mut c) = CRASH.lock() {
        *c = Some(report);
    }
}

/// On a panic, write a crash report (the panic, a backtrace, the last
/// context handed over and the events) and pass its path to `tell`, then
/// run the hook that was there (which prints the panic).
pub fn install_crash_hook(tell: fn(&str)) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let crash = format!("{info}\n\nthread: {:?}\n\n{backtrace}", std::thread::current().name());
        // `try_lock`: the panic may have happened while holding it.
        let context = CRASH.try_lock().ok().and_then(|c| c.clone()).unwrap_or_default();
        prev(info);
        match write_report(&context, Some(&crash)) {
            Ok(path) => tell(&format!("crashed; please attach {} to a bug report", path.display())),
            Err(e) => tell(&format!("crashed, and couldn't write a crash report: {e}")),
        }
    }));
}

/// Write a report for a bug report: the system and the command line, then
/// what `report` holds, and the events; with `crash`, a crash report led by
/// it. Returns its path.
pub fn write_report(report: &Report, crash: Option<&str>) -> std::io::Result<PathBuf> {
    use std::fmt::Write as _;
    let dir = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir)
        .join("tminus");
    std::fs::create_dir_all(&dir)?;
    let now = jiff::ZonedDateTime::now();
    let stamp = now.strftime("%Y-%m-%dT%H-%M-%S");
    let kind = if crash.is_some() { "crash" } else { "debug" };
    let mut r = String::new();
    let _ = writeln!(
        r,
        "tminus {} {kind} report, {}, running for {:.1}s",
        env!("CARGO_PKG_VERSION"),
        now.strftime("%Y-%m-%d %H:%M:%S %z"),
        START.elapsed().as_secs_f64()
    );
    if let Some(crash) = crash {
        let _ = writeln!(r, "\n## Panic\n\n{}", crash.trim_end());
    }
    let _ = writeln!(r, "\n## System\n");
    let _ = writeln!(
        r,
        "{:<21} {} {}{}",
        "os",
        std::env::consts::OS,
        std::env::consts::ARCH,
        os_release().map(|n| format!("  ({n})")).unwrap_or_default()
    );
    for var in [
        "TERM",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "COLORTERM",
        "TMUX",
        "ZELLIJ",
        "STY",
        "NVIM",
        "VIM_TERMINAL",
        "SSH_CONNECTION",
        "WAYLAND_DISPLAY",
        "XDG_CURRENT_DESKTOP",
        "LANG",
    ] {
        if let Some(v) = std::env::var_os(var) {
            // Only whether these are set: their values are paths or addresses.
            let shown = match var {
                "TMUX" | "STY" | "NVIM" | "SSH_CONNECTION" => "(set)".into(),
                _ => v.to_string_lossy().into_owned(),
            };
            let _ = writeln!(r, "{var:<21} {shown}");
        }
    }
    let _ = writeln!(r, "\n## Command line\n");
    if let Some((argv, config)) = INVOCATION.get() {
        // Without the --exec command: it may hold a password or token.
        let join = |args: &[OsString]| {
            let mut is_command = false;
            args.iter()
                .map(|a| {
                    let a = a.to_string_lossy();
                    if std::mem::replace(&mut is_command, a == "--exec") {
                        "(set)".into()
                    } else if a.starts_with("--exec=") {
                        "--exec=(set)".into()
                    } else {
                        format!("{a:?}")
                    }
                })
                .collect::<Vec<String>>()
                .join(" ")
        };
        let _ = writeln!(r, "args          {}", join(argv));
        match config {
            Some((path, args)) => {
                let _ = writeln!(r, "config        {}", path.display());
                let _ = writeln!(r, "from config   {}", join(args));
            }
            None => {
                let _ = writeln!(r, "config        (none)");
            }
        }
    }
    for (title, rows) in &report.sections {
        let _ = writeln!(r, "\n## {title}\n");
        for (k, v) in rows {
            let _ = writeln!(r, "{k:<13} {v}");
        }
    }
    if let Some(screen) = &report.screen {
        let _ = writeln!(r, "\n## Screen (without popups)\n\n{screen}");
    }
    events_list(&mut r);
    if !report.history.is_empty() {
        history_table(&mut r, &report.history);
    }
    if !report.minutes.is_empty() {
        minutes_table(&mut r, &report.minutes);
    }
    create_unique(&dir, &format!("{kind}-{stamp}"), &r)
}

/// Write `text` to a new file `<name>.txt` in `dir`, readable by this user
/// only, and return its path.
fn create_unique(dir: &std::path::Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    // Two in the same second get `-2`, `-3`, ... `create_new` never opens
    // what's there already (nor follows a symlink planted in /tmp).
    for n in 1..1000 {
        let path = match n {
            1 => dir.join(format!("{name}.txt")),
            n => dir.join(format!("{name}-{n}.txt")),
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut f) => {
                std::io::Write::write_all(&mut f, text.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("too many reports this second"))
}

/// The terminal section of the report: its size, `bce` and what it
/// answered to the startup queries.
pub fn terminal_rows(probe: &crate::term::Probe, size: Option<(u16, u16)>, bce: bool) -> Vec<(&'static str, String)> {
    let mut rows = vec![
        (
            "size",
            size.map_or_else(|| "?".to_string(), |(w, h)| format!("{w}x{h}")),
        ),
        ("bce", if bce { "yes" } else { "no" }.to_string()),
    ];
    rows.extend(probe.rows());
    rows
}

/// The event log, oldest first.
fn events_list(r: &mut String) {
    use std::fmt::Write as _;
    // `try_lock`: a panic may have happened while holding it.
    let Ok(log) = LOG.try_lock() else {
        let _ = writeln!(r, "\n## Events\n\n(log busy)");
        return;
    };
    let _ = writeln!(
        r,
        "\n## Last {} events, oldest first (seconds since start)\n",
        log.len()
    );
    for (at, text) in log.iter() {
        let _ = writeln!(r, "{:>10.3}  {text}", at.as_secs_f64());
    }
}

/// The minutes as a table, oldest first.
fn minutes_table(r: &mut String, minutes: &VecDeque<Minute>) {
    use std::fmt::Write as _;
    let _ = writeln!(r, "\n## Last {} minutes, oldest first\n", minutes.len());
    let _ = writeln!(
        r,
        "{:>4} {:>6} {:>9} {:>9} {:>10} {:>6} {:>9} {:>7}",
        "min", "fps", "draw max", "gap max", "output/s", "cpu", "memory", "effects"
    );
    let n = minutes.len();
    for (i, m) in minutes.iter().enumerate() {
        let _ = writeln!(
            r,
            "{:>4} {:>6.1} {:>9} {:>9} {:>10} {:>6} {:>9} {:>7}",
            i as i64 - n as i64,
            m.fps,
            ms(m.draw_max),
            ms(m.gap_max),
            bytes(m.bytes_per_s),
            m.cpu.map_or_else(|| "?".into(), |c| format!("{:.1}%", c * 100.0)),
            m.memory.map_or_else(|| "?".into(), |b| bytes(b as f64)),
            m.effects,
        );
    }
}

/// The history as a table, oldest first.
fn history_table(r: &mut String, history: &VecDeque<Second>) {
    use std::fmt::Write as _;
    let _ = writeln!(r, "\n## Last {} seconds, oldest first\n", history.len());
    let _ = writeln!(
        r,
        "{:>4} {:>6} {:>9} {:>9} {:>9} {:>10} {:>7} {:>5} {:>6} {:>9}  effect",
        "s", "fps", "draw max", "pres max", "gap max", "output/s", "cells", "full", "cpu", "memory"
    );
    let n = history.len();
    for (i, s) in history.iter().enumerate() {
        let _ = writeln!(
            r,
            "{:>4} {:>6.1} {:>9} {:>9} {:>9} {:>10} {:>7.0} {:>5} {:>6} {:>9}  {}",
            i as i64 - n as i64,
            s.fps,
            ms(s.draw_max),
            ms(s.present_max),
            ms(s.gap_max),
            bytes(s.bytes_per_s),
            s.cells_avg,
            s.full_repaints,
            s.cpu.map_or_else(|| "?".into(), |c| format!("{:.1}%", c * 100.0)),
            s.memory.map_or_else(|| "?".into(), |m| bytes(m as f64)),
            s.effect.map(crate::app::kind_name).unwrap_or_default(),
        );
    }
}

/// The Linux distribution's name (`PRETTY_NAME` in `/etc/os-release`).
fn os_release() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
    Some(line.trim_matches('"').to_string())
}

/// A duration in milliseconds, e.g. `1.24ms`.
pub fn ms(d: Duration) -> String {
    format!("{:.2}ms", d.as_secs_f64() * 1000.0)
}

/// A byte count, e.g. `512 B`, `12.3 KB`, `4.1 MB`.
pub fn bytes(n: f64) -> String {
    if n < 1000.0 {
        format!("{n:.0} B")
    } else if n < 1e6 {
        format!("{:.1} KB", n / 1e3)
    } else {
        format!("{:.1} MB", n / 1e6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_up_the_last_second() {
        let mut st = Stats::default();
        let t0 = Instant::now();
        for i in 0..=20u32 {
            st.record(Sample {
                at: t0 + Duration::from_millis(50) * i,
                draw: Duration::from_millis(u64::from(i % 2 + 1)),
                present: Duration::from_millis(1),
                bytes: 100,
                cells: 10,
                near: 5,
                full: i == 0,
                effect: None,
            });
        }
        // 1s of history: frames 0..=20 are 50ms apart, all kept.
        let s = st.summary().clone();
        assert!((s.fps - 20.0).abs() < 1e-6, "{}", s.fps);
        assert!((s.bytes_per_s - 2000.0).abs() < 1e-6);
        assert_eq!(s.draw_max, Duration::from_millis(2));
        assert_eq!(s.gap_max, Duration::from_millis(50));
        assert_eq!(s.full_repaints, 1);
        assert!((s.near_avg - 5.0).abs() < 1e-6);
        // Older frames drop out.
        st.record(Sample {
            at: t0 + Duration::from_millis(1100),
            ..st.samples[0]
        });
        assert!(st.samples.front().unwrap().at > t0);
        assert_eq!(bytes(512.0), "512 B");
        assert_eq!(bytes(12_345.0), "12.3 KB");
        assert_eq!(ms(Duration::from_micros(1240)), "1.24ms");
    }

    #[test]
    fn keeps_whole_seconds_for_the_graphs() {
        let mut st = Stats::default();
        let t0 = Instant::now();
        // 3.5s at 10 fps, an effect over the second second (a frame shows the
        // 100ms before it, so frame 20 still belongs to it).
        for i in 0..35u32 {
            st.record(Sample {
                at: t0 + Duration::from_millis(100) * i,
                draw: Duration::from_millis(1),
                present: Duration::ZERO,
                bytes: 10,
                cells: 4,
                near: 0,
                full: false,
                effect: (11..=20).contains(&i).then_some((Kind::Beams, 1.1)),
            });
        }
        let h: Vec<Second> = st.history.iter().copied().collect();
        assert_eq!(h.len(), 3);
        assert!((h[0].fps - 10.0).abs() < 1e-6, "{}", h[0].fps);
        assert!((h[1].bytes_per_s - 100.0).abs() < 1e-6);
        assert_eq!(h[1].gap_max, Duration::from_millis(100));
        assert_eq!(
            h.iter().map(|s| s.effect.is_some()).collect::<Vec<_>>(),
            [false, true, false]
        );

        let (line, max) = sparkline([0.0, 1.0, 2.0].into_iter());
        assert_eq!(line, format!("{}▁▅█", " ".repeat(HISTORY - 3)));
        assert!((max - 2.0).abs() < 1e-9);
        let fx = |n: &str, started| (Some(n.to_string()), started);
        let none = (None, false);
        let line = timeline(
            [
                none.clone(),
                fx("beams", true),
                fx("beams", false),
                fx("rain", true),
                none,
            ]
            .into_iter(),
        );
        assert_eq!(line.trim_start(), "·├b├·");
        // The same effect again is a new run.
        let line = timeline((0..8).map(|i| fx("beams", i % 4 == 0)));
        assert_eq!(line.trim_start(), "├bea├bea");
    }

    #[test]
    fn sums_up_minutes_and_logs_events() {
        let mut st = Stats::default();
        let t0 = Instant::now();
        // 61.5s at 4 fps: 61 whole seconds, so one minute (and one second over).
        for i in 0..247u32 {
            st.record(Sample {
                at: t0 + Duration::from_millis(250) * i,
                draw: Duration::from_millis(u64::from(i % 3)),
                present: Duration::ZERO,
                bytes: 100,
                cells: 1,
                near: 0,
                full: false,
                effect: (i == 40).then_some((Kind::Rain, 10.0)),
            });
        }
        assert_eq!(st.history.len(), HISTORY);
        assert_eq!(st.minutes.len(), 1);
        let m = st.minutes[0];
        assert!((m.fps - 4.0).abs() < 1e-6, "{}", m.fps);
        assert!((m.bytes_per_s - 400.0).abs() < 1e-6);
        assert_eq!(m.draw_max, Duration::from_millis(2));
        assert_eq!(m.effects, 1);

        event("a test event");
        let mut r = String::new();
        events_list(&mut r);
        assert!(r.contains("  a test event\n"), "{r}");
    }

    #[cfg(unix)]
    #[test]
    fn reports_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("tminus-reports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        // A symlink planted under the first name is skipped, not followed.
        std::os::unix::fs::symlink(&victim, dir.join("r.txt")).unwrap();
        let a = create_unique(&dir, "r", "one").unwrap();
        let b = create_unique(&dir, "r", "two").unwrap();
        assert_eq!(
            (a.file_name().unwrap(), b.file_name().unwrap()),
            ("r-2.txt".as_ref(), "r-3.txt".as_ref())
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "two");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn reads_cpu_and_memory() {
        assert!(cpu_time().is_some());
        assert!(memory().is_some_and(|(b, _)| b > 0));
    }
}
