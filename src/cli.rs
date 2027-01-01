//! Command-line interface: options, subcommands, and duration/clock text.

use std::{path::PathBuf, time::Duration};

use clap::{Parser, Subcommand};

use crate::{
    effects,
    flip::{Look as FlipLook, Tint as FlipTint},
    font::FontKind,
    nixie::{Separator, SmallTubes, Tint},
    vfd::{Look as VfdLook, Tint as VfdTint},
};

/// Keybindings shown in the `h` popup. `--help` lists the same keys; a test
/// keeps the two in sync.
pub const KEYS: &[(&str, &str)] = &[
    ("space / p", "pause / resume"),
    ("e / enter", "play another effect now"),
    ("n / b", "next / previous segment of a sequence"),
    ("t", "next theme"),
    ("s", "switch title between large and small"),
    ("c", "cycle status line time: off / time of day / time left"),
    ("+ / -", "add / remove one minute"),
    ("r", "restart (the current segment)"),
    ("h / ?", "show / hide this list of keys (q and esc close it too)"),
    ("d", "show / hide the debug panel (fps, timings, output, cpu, memory)"),
    ("g", "show / hide 30s graphs and an effect timeline in the debug panel"),
    ("w", "write a debug report (for bug reports) to ~/.local/state/tminus"),
    ("q / esc", "quit"),
];

/// Keys with `--clock` (the timer keys do nothing there).
pub const CLOCK_KEYS: &[(&str, &str)] = &[
    ("e / enter", "play another effect now"),
    ("t", "next theme"),
    ("s", "switch title between large and small"),
    ("h / ?", "show / hide this list of keys (q and esc close it too)"),
    ("d", "show / hide the debug panel (fps, timings, output, cpu, memory)"),
    ("g", "show / hide 30s graphs and an effect timeline in the debug panel"),
    ("w", "write a debug report (for bug reports) to ~/.local/state/tminus"),
    ("q / esc", "quit"),
];

/// Keys in `--demo` mode (keys not listed work as usual).
pub const DEMO_KEYS: &[(&str, &str)] = &[
    ("← / →", "previous / next theme"),
    ("↑ / ↓", "previous / next effect (plays at once)"),
    ("enter / e / space", "play the effect again"),
    ("a", "auto: move on to the next effect after each one"),
    ("f", "preview the final seconds and the flash at zero"),
    ("r", "random effect"),
    ("s", "switch title between large and small"),
    ("h / ?", "show / hide this list of keys (q and esc close it too)"),
    ("d", "show / hide the debug panel"),
    ("g", "show / hide 30s graphs and an effect timeline in the debug panel"),
    ("w", "write a debug report (for bug reports) to ~/.local/state/tminus"),
    ("q / esc", "quit, printing the chosen --theme and --effect"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum TitleSize {
    Large,
    Small,
}

/// What fills the screen behind the clock.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Background {
    /// The terminal's own (transparency included)
    Terminal,
    /// Near black
    Dark,
    /// The theme's background color
    Theme,
}

/// Where the status line (`until ...`, `paused`, `time's up`) goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum StatusPos {
    /// Under the title (and progress bar)
    Below,
    /// Top edge of the screen
    Top,
    /// Bottom edge of the screen
    Bottom,
}

/// How `--clock` shows the hours.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum ClockFormat {
    #[value(name = "24h")]
    H24,
    #[value(name = "12h")]
    H12,
}

/// Plain-text time shown in the status line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum StatusTime {
    /// None
    Off,
    /// Current time of day
    Now,
    /// Time remaining
    Left,
}

impl StatusTime {
    pub fn next(self) -> Self {
        match self {
            StatusTime::Off => StatusTime::Now,
            StatusTime::Now => StatusTime::Left,
            StatusTime::Left => StatusTime::Off,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum StatusAlign {
    Left,
    Center,
    Right,
}

/// A countdown timer for your terminal, styled after Omarchy's screensaver.
#[derive(Parser, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "independent on/off CLI flags")]
#[command(
    version,
    // Config file values are passed as arguments ahead of the real ones; this
    // lets a later (command-line) occurrence replace the earlier one.
    args_override_self = true,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    after_help = "\
DURATION examples:  90   45s   5m   1h30m   \"1h 5m 10s\"   10:00   1:30:00

SEQUENCES: give several durations, each optionally with a label and a theme,
and `xN` to repeat what came before:
  t- 25m:work 5m:break x4          t- 25m:work@nord 5m:break@everforest
  t- @pomodoro                     (built in: 4×25m work, 5m breaks, then 15m;
                                   your own presets go in the config file)

CLOCK: `t- --clock` shows the time of day instead, with the same effects, themes
and fonts (--clock-format 12h, --hide-seconds, -d 1). With clock = true in the
config, `t-` alone shows the clock and `t- 25m` still counts down.

KEYS (with --clock only e, t, s, h, d, g, w and q):
  space / p    pause / resume
  e / enter    play another effect now
  n / b        next / previous segment of a sequence
  t            next theme
  s            switch title between large and small
  c            cycle status line time: off / time of day / time left
  + / -        add / remove one minute
  r            restart (the current segment)
  h / ?        show / hide this list of keys (q and esc close it too)
  d            show / hide the debug panel (fps, timings, output, cpu, memory)
  g            show / hide 30s graphs and an effect timeline in the debug panel
  w            write a debug report (for bug reports) to ~/.local/state/tminus
  q / esc      quit (exit code 1 if the timer hadn't finished)

REMOTE CONTROL: running timers can be listed, watched and steered from elsewhere,
e.g. a Waybar module or a keybinding:
  t- ctl list                      the running timers (also --json)
  t- ctl status --follow           JSON lines for a Waybar custom module
  t- ctl toggle                    pause/resume (also: add 5m, next, stop, ...)
  t- ctl pause --all               pause every running timer (also: resume, stop)

CONFIG: defaults for any option can go in ~/.config/tminus/config.toml, keyed by
the long option name (theme = \"nord\", bar = true, effect = [\"matrix\"]).
Command-line options override it; every on/off option has an opposite for that
(--no-bar, --no-notify, --no-confirm, --bell, --tick-fx, ...).

When the timer runs out tminus rings the bell, keeps running and counts the
overtime. Pass --exit to quit as soon as it finishes, so you can chain it:
  t- 25m --exit && notify-send 'break time'"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// How long to count down for. Several make a sequence (see below)
    #[arg(
        value_name = "DURATION",
        required_unless_present_any = ["until", "clock", "list_effects", "list_themes", "demo", "debug_report"],
        conflicts_with_all = ["until", "clock"],
        add = clap_complete::ArgValueCompleter::new(complete_duration)
    )]
    pub durations: Vec<String>,

    /// Count down to a time or date instead: 17:30, tomorrow 9:00, fri 17:00,
    /// 2026-12-24 or 2026-12-24 18:00 (24h, local time)
    #[arg(short, long, value_name = "TIME")]
    pub until: Option<String>,

    /// Show the time of day instead of counting down (effects, themes and
    /// fonts as usual; --hide-seconds leaves the seconds off)
    #[arg(long, conflicts_with_all = ["until", "demo"], overrides_with = "no_clock")]
    pub clock: bool,
    #[arg(long, hide = true, overrides_with = "clock")]
    pub no_clock: bool,

    /// Hours of the --clock: 24h (17:05:09) or 12h (5:05:09 PM)
    #[arg(long, value_enum, default_value_t = ClockFormat::H24, value_name = "FORMAT")]
    pub clock_format: ClockFormat,

    /// Text shown under the clock (a segment's own label takes precedence)
    #[arg(short, long)]
    pub title: Option<String>,

    /// Title size: large block letters or a small line of text (toggle with s)
    #[arg(long, value_enum, default_value_t = TitleSize::Large, value_name = "SIZE")]
    pub title_size: TitleSize,

    /// Effects to use, comma-separated, or none (see --list-effects); `all` is
    /// all but matrix-heavy, `-NAME` takes one out (`all,-matrix`, or just `-matrix`)
    /// [default: all, picked at random; slotmachine with --font nixie, segmentsweep with flip-segment]
    // `Set` (not the default `Append`) so a command-line --effect replaces the config's list.
    // The names are left out of --help (all 39, three times); --list-effects has them,
    // and shell completion still offers them.
    #[arg(short, long, value_parser = effects::PickParser, value_delimiter = ',', value_name = "NAMES",
          action = clap::ArgAction::Set, allow_hyphen_values = true, hide_possible_values = true,
          add = clap_complete::ArgValueCompleter::new(complete_effect))]
    pub effect: Vec<effects::Pick>,

    /// Effects for when the timer starts (see --list-effects) [default: as --effect]
    #[arg(long, value_parser = effects::PickParser, value_delimiter = ',', value_name = "NAMES",
          action = clap::ArgAction::Set, allow_hyphen_values = true, hide_possible_values = true,
          add = clap_complete::ArgValueCompleter::new(complete_effect))]
    pub intro_effect: Vec<effects::Pick>,

    /// Effects at zero and when a sequence moves on (see --list-effects) [default: as --effect]
    #[arg(long, value_parser = effects::PickParser, value_delimiter = ',', value_name = "NAMES",
          action = clap::ArgAction::Set, allow_hyphen_values = true, hide_possible_values = true,
          add = clap_complete::ArgValueCompleter::new(complete_effect))]
    pub zero_effect: Vec<effects::Pick>,

    /// Time effects to finish exactly as the clock reaches a multiple of SECS,
    /// e.g. 10 → on :50, :40, ...; 30 → on :30 and :00. --every is then rounded
    /// up to a multiple of SECS
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..))]
    pub effect_align: Option<u64>,

    /// Seconds between effect replays, like the screensaver cycling (0 = intro only;
    /// with --effect-align, rounded up to a multiple of it)
    #[arg(long, default_value_t = 30.0, value_name = "SECS", value_parser = parse_secs)]
    pub every: f64,

    /// Color theme, built in or defined in the config (see --list-themes)
    /// [default: the active Omarchy theme, else tokyo-night]
    #[arg(long, add = clap_complete::ArgValueCandidates::new(theme_candidates))]
    pub theme: Option<String>,

    /// Font for the clock face
    #[arg(short, long, value_enum, default_value_t = FontKind::Auto)]
    pub font: FontKind,

    /// What fills the screen behind the clock
    #[arg(long, value_enum, default_value_t = Background::Terminal, value_name = "WHAT")]
    pub background: Background,

    /// Don't draw glass tubes around the digits
    #[arg(long, overrides_with = "glass", help_heading = "Nixie font")]
    pub no_glass: bool,
    #[arg(long, hide = true, overrides_with = "no_glass")]
    pub glass: bool,

    /// Give the glass a small tip on top, where a real tube was sealed
    #[arg(long, overrides_with = "no_glass_tip", help_heading = "Nixie font")]
    pub glass_tip: bool,
    #[arg(long, hide = true, overrides_with = "glass_tip")]
    pub no_glass_tip: bool,

    /// How strongly the unlit symbols (nixie) or dots and segments (vfd, flip-segment) show (0 = not at all)
    #[arg(long, default_value_t = 30, value_name = "0-100", value_parser = clap::value_parser!(u8).range(0..=100),
          help_heading = "Nixie, VFD and flip-segment fonts")]
    pub unlit: u8,

    /// How strongly the digits glow (0 = not at all)
    #[arg(long, default_value_t = 60, value_name = "0-100", value_parser = clap::value_parser!(u8).range(0..=100),
          help_heading = "Nixie and VFD fonts")]
    pub glow: u8,

    /// How bright the lit digits are, glow included (--glow sets the glow's share)
    #[arg(long, default_value_t = 100, value_name = "1-100", value_parser = clap::value_parser!(u8).range(1..=100),
          help_heading = "Nixie, VFD and flip-segment fonts")]
    pub brightness: u8,

    /// How small tubes are drawn: octants (crisp wires, no glow) where the terminal draws them, or half blocks
    #[arg(long, value_enum, default_value_t = SmallTubes::Auto, value_name = "HOW", help_heading = "Nixie font")]
    pub small_tubes: SmallTubes,

    /// Color of the lit digits
    #[arg(long, value_enum, default_value_t = Tint::Neon, value_name = "COLOR", help_heading = "Nixie font")]
    pub nixie_color: Tint,

    /// What separates hours, minutes and seconds
    #[arg(long, value_enum, default_value_t = Separator::Colon, value_name = "STYLE", help_heading = "Nixie font")]
    pub separator: Separator,

    /// Blink the separator: lit one second, dark the next
    #[arg(
        long,
        overrides_with = "no_blink",
        help_heading = "Nixie, VFD and flip-segment fonts"
    )]
    pub blink: bool,
    #[arg(long, hide = true, overrides_with = "blink")]
    pub no_blink: bool,

    /// Let the digits flicker a little, like real neon
    #[arg(long, overrides_with = "no_flicker", help_heading = "Nixie font")]
    pub flicker: bool,
    #[arg(long, hide = true, overrides_with = "flicker")]
    pub no_flicker: bool,

    /// Don't let effects light the tubes' glass (they play over it unlit)
    #[arg(long, overrides_with = "effect_glow", help_heading = "Nixie font")]
    pub no_effect_glow: bool,
    #[arg(long, hide = true, overrides_with = "no_effect_glow")]
    pub effect_glow: bool,

    /// How the VFD's characters are built: a 5x7 dot matrix, 16 segments, or 7-segment digits with dot-matrix letters
    #[arg(long, value_enum, default_value_t = VfdLook::Matrix, value_name = "STYLE", help_heading = "VFD font")]
    pub vfd_style: VfdLook,

    /// Color of the lit VFD
    #[arg(long, value_enum, default_value_t = VfdTint::Phosphor, value_name = "COLOR", help_heading = "VFD font")]
    pub vfd_color: VfdTint,

    /// Put the VFD behind a dark glass panel (covers a transparent terminal's background there)
    #[arg(long, overrides_with = "no_vfd_panel", help_heading = "VFD font")]
    pub vfd_panel: bool,
    #[arg(long, hide = true, overrides_with = "vfd_panel")]
    pub no_vfd_panel: bool,

    /// Don't draw the grid mesh and filament wires in front of the VFD's phosphor
    #[arg(long, overrides_with = "vfd_grid", help_heading = "VFD font")]
    pub no_vfd_grid: bool,
    #[arg(long, hide = true, overrides_with = "no_vfd_grid")]
    pub vfd_grid: bool,

    /// Don't show the VFD's status indicators (PLAY, PAUSE, SEQ, ALERT, END, REMOTE)
    #[arg(long, overrides_with = "vfd_icons", help_heading = "VFD font")]
    pub no_vfd_icons: bool,
    #[arg(long, hide = true, overrides_with = "no_vfd_icons")]
    pub vfd_icons: bool,

    /// How the flip display's characters are built: 16 segments, or 7-segment digits with 16-segment letters
    #[arg(long, value_enum, default_value_t = FlipLook::Segment, value_name = "STYLE", help_heading = "Flip-segment font")]
    pub flip_style: FlipLook,

    /// Color of the flip display's painted segments
    #[arg(long, value_enum, default_value_t = FlipTint::Paint, value_name = "COLOR", help_heading = "Flip-segment font")]
    pub flip_color: FlipTint,

    /// Put the flip display in a black housing (covers a transparent terminal's background there)
    #[arg(long, overrides_with = "no_flip_panel", help_heading = "Flip-segment font")]
    pub flip_panel: bool,
    #[arg(long, hide = true, overrides_with = "flip_panel")]
    pub no_flip_panel: bool,

    /// Draw icons (the VFD's indicators) as plain Unicode symbols, for fonts without Nerd Font icons
    #[arg(long, overrides_with = "nerdfont")]
    pub no_nerdfont: bool,
    #[arg(long, hide = true, overrides_with = "no_nerdfont")]
    pub nerdfont: bool,

    /// Don't scramble digits as they tick
    #[arg(long, overrides_with = "tick_fx")]
    pub no_tick_fx: bool,
    #[arg(long, hide = true, overrides_with = "no_tick_fx")]
    pub tick_fx: bool,

    /// Don't ring the terminal bell at zero
    #[arg(long, overrides_with = "bell")]
    pub no_bell: bool,
    #[arg(long, hide = true, overrides_with = "no_bell")]
    pub bell: bool,

    /// Send a desktop notification (notify-send) at zero
    #[arg(long, overrides_with = "no_notify")]
    pub notify: bool,
    #[arg(long, hide = true, overrides_with = "notify")]
    pub no_notify: bool,

    // Doc comments are --help text here, where backticks would show literally.
    #[allow(clippy::doc_markdown)]
    /// Run a shell command at zero and at each segment change. It gets
    /// TMINUS_EVENT (segment or done), TMINUS_LABEL, TMINUS_NEXT and TMINUS_TITLE
    #[arg(long, value_name = "CMD")]
    pub exec: Option<String>,

    /// Play a sound file at zero and at each segment change (with pw-play, paplay, aplay or afplay)
    #[arg(long, value_name = "FILE")]
    pub sound: Option<PathBuf>,

    /// Show TEXT in big letters instead of 00:00 when the countdown finishes
    #[arg(long, value_name = "TEXT")]
    pub done_text: Option<String>,

    /// Quit as soon as the countdown (or the whole sequence) finishes
    #[arg(long, overrides_with = "no_exit")]
    pub exit: bool,
    #[arg(long, hide = true, overrides_with = "exit")]
    pub no_exit: bool,

    /// In a sequence, wait for a key (n, space or enter) before starting the next segment
    #[arg(long, overrides_with = "no_confirm")]
    pub confirm: bool,
    #[arg(long, hide = true, overrides_with = "confirm")]
    pub no_confirm: bool,

    /// Show fractions of a second: 1 = tenths, 2 = hundredths
    #[arg(short, long, default_value_t = 0, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=2))]
    pub decimals: u8,

    /// Pad hours to two digits (01:30:00 instead of 1:30:00; a 24h --clock always does)
    #[arg(long, overrides_with = "no_pad_hours")]
    pub pad_hours: bool,
    #[arg(long, hide = true, overrides_with = "pad_hours")]
    pub no_pad_hours: bool,

    /// Leave the seconds off while an hour or more remains (H:MM), and on the --clock
    #[arg(long, overrides_with = "no_hide_seconds")]
    pub hide_seconds: bool,
    #[arg(long, hide = true, overrides_with = "hide_seconds")]
    pub no_hide_seconds: bool,

    /// Clock size for the block font, in pixels per dot (implies --font block)
    /// [default: as large as fits]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=40))]
    pub scale: Option<u8>,

    /// Flash the background (nixie, vfd, flip-segment: the digits) during the last SECS seconds (0 = off). Effect replays
    /// also stop in this window (the last 10s when 0) so the seconds stay readable
    #[arg(long, default_value_t = 10.0, value_name = "SECS", value_parser = parse_secs)]
    pub alert: f64,

    /// Where to show the status line (until/paused/time's up)
    #[arg(long, value_enum, default_value_t = StatusPos::Below, value_name = "POS")]
    pub status_pos: StatusPos,

    /// How to align the status line: to the clock's edges when below it, else to the screen's
    #[arg(long, value_enum, default_value_t = StatusAlign::Center, value_name = "ALIGN")]
    pub status_align: StatusAlign,

    /// Plain-text time in the status line: time of day or time left (cycle with c)
    #[arg(long, value_enum, default_value_t = StatusTime::Off, value_name = "WHAT")]
    pub status_time: StatusTime,

    /// Show a progress bar under the clock
    #[arg(short, long, overrides_with = "no_bar")]
    pub bar: bool,
    #[arg(long, hide = true, overrides_with = "bar")]
    pub no_bar: bool,

    /// Make the progress bar cover the whole sequence instead of the current segment
    #[arg(long, overrides_with = "no_bar_total")]
    pub bar_total: bool,
    #[arg(long, hide = true, overrides_with = "bar_total")]
    pub no_bar_total: bool,

    /// Name for remote control (`t- ctl -n NAME ...`); must not be in use
    /// [default: the preset's name if free (pomodoro), else a random one like eager-comet]
    #[arg(short, long)]
    pub name: Option<String>,

    /// Run without a screen, e.g. only shown in Waybar via `t- ctl status --follow`
    #[arg(long, overrides_with = "no_headless")]
    pub headless: bool,
    #[arg(long, hide = true, overrides_with = "headless")]
    pub no_headless: bool,

    /// Only check the command line and config, then exit: nothing starts.
    /// Errors go to stderr only, never to a notification (for launchers)
    #[arg(long)]
    pub check: bool,

    /// Where to carry on, from a timer handed over by `t- ctl attach`
    #[arg(long, hide = true)]
    pub resume_state: Option<String>,

    /// Only show the timer called NAME, which runs elsewhere (`t- ctl attach`)
    #[arg(long, hide = true, value_name = "NAME", requires = "resume_state")]
    pub view: Option<String>,

    /// The folder the timer was started in, for relative paths (`t- ctl attach`)
    #[arg(long, hide = true, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Frames per second while animating
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(5..=240))]
    pub fps: u32,

    /// Config file to read [default: ~/.config/tminus/config.toml]
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Ignore the config file
    #[arg(long, conflicts_with = "config")]
    pub no_config: bool,

    /// List the available effects (with notes on a few, in a terminal) and exit
    #[arg(long)]
    pub list_effects: bool,

    /// List the available themes and exit
    #[arg(long)]
    pub list_themes: bool,

    /// Build every effect from this seed instead of a random one, to replay
    /// one from a debug report's event log (same size, theme and time shown)
    #[arg(long, hide = true)]
    pub effect_seed: Option<u64>,

    /// Write a report for bug reports (system, terminal and what it answers,
    /// command line, config) to ~/.local/state/tminus, print its path and
    /// exit. The `w` key in the timer writes one with its live numbers too
    #[arg(long)]
    pub debug_report: bool,

    /// Browse themes and effects with a live preview (arrow keys; q prints
    /// the choice). The clock shows DURATION, else 25:00
    #[arg(long, conflicts_with = "until")]
    pub demo: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Watch and control running timers: status, list, pause, add 5m, ...
    Ctl {
        /// Which timer, if several run (see `t- ctl list`) [default: the most recently started]
        #[arg(short, long, global = true, add = clap_complete::ArgValueCandidates::new(timer_candidates))]
        name: Option<String>,
        #[command(subcommand)]
        command: CtlCommand,
    },
    /// Print shell completions, e.g. `t- completions fish > ~/.config/fish/completions/t-.fish`
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Print the man page, e.g. `t- man > ~/.local/share/man/man1/t-.1`
    Man,
}

/// What `t- ctl` asks a running timer to do.
#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum CtlCommand {
    /// Show a timer's state as one line of JSON (Waybar's custom-module format)
    Status {
        /// Keep printing a line whenever it changes (and wait for a timer if none runs)
        #[arg(long)]
        follow: bool,
    },
    /// List the running timers, newest first (* = the one ctl acts on by default)
    List {
        /// Print a JSON array instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Pause the countdown (or with --all, every running timer)
    Pause {
        /// Pause every running timer
        #[arg(short, long)]
        all: bool,
    },
    /// Resume the countdown, or start the next segment when waiting (--all: every timer)
    Resume {
        /// Resume every running timer
        #[arg(short, long)]
        all: bool,
    },
    /// Pause or resume
    Toggle,
    /// Add time, e.g. `t- ctl add 5m`
    Add {
        /// How much, e.g. 5m, 90 or 1h30m
        #[arg(required = true, num_args = 1.., value_name = "DURATION")]
        duration: Vec<String>,
    },
    /// Remove time, e.g. `t- ctl sub 1m`
    Sub {
        /// How much, e.g. 5m, 90 or 1h30m
        #[arg(required = true, num_args = 1.., value_name = "DURATION")]
        duration: Vec<String>,
    },
    /// Restart the current segment
    Restart,
    /// Go to the next segment of a sequence
    Next,
    /// Go back to the previous segment of a sequence
    Back,
    /// Play an effect now
    Effect,
    /// Quit the timer (or with --all, every running timer)
    #[command(alias = "quit")]
    Stop {
        /// Stop every running timer
        #[arg(short, long)]
        all: bool,
    },
    /// Show a timer in this terminal, with its clock and effects; keys
    /// control it, q closes only this view
    Attach {
        /// Move the timer into this terminal instead: it quits where it ran
        /// (a --headless timer only), and q here ends it
        #[arg(long)]
        take: bool,
    },
}

impl CtlCommand {
    /// What a single-timer command did to `timer`, for its reply line.
    pub fn done(&self, timer: &str) -> String {
        match self {
            CtlCommand::Pause { .. } => format!("paused {timer}"),
            CtlCommand::Resume { .. } => format!("resumed {timer}"),
            CtlCommand::Toggle => format!("toggled {timer}"),
            CtlCommand::Add { duration } => format!("added {} to {timer}", duration.join(" ")),
            CtlCommand::Sub { duration } => format!("took {} off {timer}", duration.join(" ")),
            CtlCommand::Restart => format!("restarted {timer}"),
            CtlCommand::Next => format!("{timer}: next segment"),
            CtlCommand::Back => format!("{timer}: previous segment"),
            CtlCommand::Effect => format!("{timer}: playing an effect"),
            CtlCommand::Stop { .. } => format!("stopped {timer}"),
            CtlCommand::Status { .. } | CtlCommand::List { .. } | CtlCommand::Attach { .. } => timer.to_string(),
        }
    }

    /// The line sent over the control socket (see `App::remote`). Durations
    /// are checked here, so a typo is reported without touching the timer.
    pub fn line(&self) -> Result<String, String> {
        let with_duration = |cmd: &str, words: &[String]| {
            let d = words.join(" ");
            parse_duration(&d).map(|_| format!("{cmd} {d}"))
        };
        Ok(match self {
            CtlCommand::Status { .. } => "status".into(),
            CtlCommand::List { .. } => return Err("`list` isn't sent to a single timer".into()),
            CtlCommand::Pause { .. } => "pause".into(),
            CtlCommand::Resume { .. } => "resume".into(),
            CtlCommand::Toggle => "toggle".into(),
            CtlCommand::Add { duration } => with_duration("add", duration)?,
            CtlCommand::Sub { duration } => with_duration("sub", duration)?,
            CtlCommand::Restart => "restart".into(),
            CtlCommand::Next => "next".into(),
            CtlCommand::Back => "back".into(),
            CtlCommand::Effect => "effect".into(),
            CtlCommand::Stop { .. } => "stop".into(),
            CtlCommand::Attach { take: true } => "handover".into(),
            CtlCommand::Attach { take: false } => "state".into(),
        })
    }
}

/// Shell completion for `t- ctl -n`: the running timers' names, described
/// like `t- ctl list` shows them.
fn timer_candidates() -> Vec<clap_complete::CompletionCandidate> {
    crate::control::names_for_completion()
        .into_iter()
        .map(|(name, help)| clap_complete::CompletionCandidate::new(name).help(Some(help.into())))
        .collect()
}

/// Candidates for one item of an `--effect` list (the engine splits at the
/// commas): the effect names and `all`, or after a `-` the names to take out.
fn complete_effect(current: &std::ffi::OsStr) -> Vec<clap_complete::CompletionCandidate> {
    use clap::builder::TypedValueParser;
    let current = current.to_string_lossy();
    let (sign, typed) = current.strip_prefix('-').map_or(("", &*current), |t| ("-", t));
    let mut names = effects::PickParser
        .possible_values()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if !sign.is_empty() {
        // Only effects can be taken out.
        names.retain(|v| !matches!(v.get_name(), "all" | "none"));
    }
    names
        .into_iter()
        .filter(|v| v.get_name().starts_with(typed))
        .map(|v| clap_complete::CompletionCandidate::new(format!("{sign}{}", v.get_name())).help(v.get_help().cloned()))
        .collect()
}

/// Shell completion for a sequence token: presets after a leading `@`
/// (`@pomodoro`), themes after an `@` that follows a duration (`25m:work@nord`).
/// Durations and labels are free text, so they get nothing.
fn complete_duration(current: &std::ffi::OsStr) -> Vec<clap_complete::CompletionCandidate> {
    use clap::CommandFactory;
    use clap_complete::CompletionCandidate;
    let current = current.to_string_lossy();
    if let Some(typed) = current.strip_prefix('@') {
        let config = crate::config::default_path()
            .and_then(|p| crate::config::load(&p, &Cli::command(), false).ok())
            .unwrap_or_default();
        let mut presets: Vec<(String, Vec<String>)> = crate::plan::with_builtins(&config.presets).into_iter().collect();
        presets.sort();
        return presets
            .into_iter()
            .filter(|(name, _)| name.starts_with(typed))
            .map(|(name, tokens)| CompletionCandidate::new(format!("@{name}")).help(Some(tokens.join(" ").into())))
            .collect();
    }
    let Some((before, typed)) = current.rsplit_once('@') else {
        return vec![];
    };
    theme_candidates()
        .into_iter()
        .filter(|c| c.get_value().to_string_lossy().starts_with(typed))
        .map(|c| {
            let help = c.get_help().cloned();
            CompletionCandidate::new(format!("{before}@{}", c.get_value().to_string_lossy())).help(help)
        })
        .collect()
}

/// Shell completion for `--theme`: every theme `t-` knows here, i.e. the
/// built-in ones, installed Omarchy themes and the default config's themes.
fn theme_candidates() -> Vec<clap_complete::CompletionCandidate> {
    use crate::theme::{self, Origin};
    use clap::CommandFactory;
    let mut themes = theme::builtin();
    theme::merge(&mut themes, theme::from_omarchy());
    if let Some(config) =
        crate::config::default_path().and_then(|p| crate::config::load(&p, &Cli::command(), false).ok())
    {
        theme::merge(&mut themes, config.themes);
    }
    let active = theme::detect_omarchy(&themes);
    themes
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let help = match t.origin {
                _ if Some(i) == active => Some("your active Omarchy theme"),
                Origin::Builtin => None,
                Origin::Omarchy => Some("Omarchy"),
                Origin::Config => Some("custom"),
            };
            clap_complete::CompletionCandidate::new(&t.name).help(help.map(Into::into))
        })
        .collect()
}

/// The longest duration accepted: 100 years. Far beyond any real timer, and
/// far enough from `Duration::MAX` that adding time (`t- ctl add`) or summing
/// a long sequence (`--bar-total`) can't overflow.
const MAX_DURATION: Duration = Duration::from_secs(100 * 365 * 86_400);

/// The seconds of --alert and --every: not negative, `nan` or `inf`.
fn parse_secs(s: &str) -> Result<f64, String> {
    s.parse()
        .ok()
        .filter(|n| (0.0..=MAX_DURATION.as_secs_f64()).contains(n))
        .ok_or_else(|| "must be a number of seconds, 0 or more".to_string())
}

pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let d = parse_span(s)?;
    if d > MAX_DURATION {
        return Err(format!("duration {:?} is too long (at most 100 years)", s.trim()));
    }
    Ok(d)
}

fn parse_span(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let bad = || format!("can't understand duration {s:?} (try 90, 5m, 1h30m or 10:00)");
    let secs_f64 = |n: f64| Duration::try_from_secs_f64(n).map_err(|_| bad());
    if s.contains(':') {
        let parts: Vec<u64> = s
            .split(':')
            .map(|p| p.parse().map_err(|_| bad()))
            .collect::<Result<_, _>>()?;
        let secs = match parts.as_slice() {
            [m, s] => m.checked_mul(60).and_then(|m| m.checked_add(*s)),
            [h, m, s] => h
                .checked_mul(3600)
                .and_then(|h| h.checked_add(m.checked_mul(60)?))
                .and_then(|hm| hm.checked_add(*s)),
            _ => None,
        };
        return secs.map(Duration::from_secs).ok_or_else(bad);
    }
    if let Ok(n) = s.parse::<f64>() {
        return secs_f64(n);
    }
    let mut total = 0.0;
    // What a number without a unit counts in: the next smaller one (`1h30`).
    let mut bare = 1.0;
    let mut chars = s.chars().peekable();
    let mut any = false;
    while chars.peek().is_some() {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let num: String = std::iter::from_fn(|| chars.next_if(|c| c.is_ascii_digit() || *c == '.')).collect();
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let unit: String = std::iter::from_fn(|| chars.next_if(|c| c.is_alphabetic())).collect();
        let n: f64 = num.parse().map_err(|_| bad())?;
        let mult = match unit.to_ascii_lowercase().as_str() {
            "d" | "day" | "days" => 86400.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
            "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "" => bare,
            _ => return Err(bad()),
        };
        total += n * mult;
        bare = match mult {
            86400.0 => 3600.0,
            3600.0 => 60.0,
            _ => 1.0,
        };
        any = true;
    }
    if !any {
        return Err(bad());
    }
    secs_f64(total)
}

/// Format `ticks` (units of 10^-decimals seconds) as a clock, e.g. `05:30.25`.
pub fn format_ticks(ticks: u64, decimals: u8, hours: Option<usize>) -> String {
    let scale = 10u64.pow(u32::from(decimals));
    let clock = format_clock(ticks / scale, hours);
    if decimals == 0 {
        clock
    } else {
        format!("{clock}.{:0w$}", ticks % scale, w = usize::from(decimals))
    }
}

/// Format whole seconds. `hours` is the minimum width of the hours field,
/// or `None` to leave hours out (MM:SS). A day or more gets a days field:
/// `2d 03:04:05`.
pub fn format_clock(secs: u64, hours: Option<usize>) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        return format!("{d}d {h:02}:{m:02}:{s:02}");
    }
    let h = secs / 3600;
    match hours {
        Some(w) => format!("{h:0w$}:{m:02}:{s:02}"),
        None => format!("{m:02}:{s:02}"),
    }
}

/// A segment length in words, short and exact: `5m`, `1h 30m`, `2m 30s`, `45s`.
pub fn format_span(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let parts: Vec<String> = [(h, "h"), (m, "m"), (s, "s")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, unit)| format!("{n}{unit}"))
        .collect();
    if parts.is_empty() {
        "0s".to_string()
    } else {
        parts.join(" ")
    }
}

/// Without seconds, for long countdowns: `1h 05m`, `2d 03h 04m`. Minutes are
/// rounded up, like the full clock rounds up seconds.
pub fn format_coarse(secs: u64) -> String {
    let mins = secs.div_ceil(60);
    let (d, h, m) = (mins / 1440, mins / 60 % 24, mins % 60);
    if d > 0 {
        format!("{d}d {h:02}h {m:02}m")
    } else {
        format!("{h}h {m:02}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Shell completion as the shells get it (`COMPLETE=<shell> t-`). The
    /// engine is `clap_complete`'s semver-exempt `unstable-dynamic`, so this
    /// guards against an update changing what users see.
    #[test]
    fn completions() {
        let complete = |line: &str| -> Vec<String> {
            let mut args: Vec<std::ffi::OsString> = line.split(' ').map(Into::into).collect();
            let index = args.len() - 1;
            args.insert(0, "t-".into());
            clap_complete::engine::complete(&mut Cli::command(), args, index + 1, None)
                .unwrap()
                .iter()
                .map(|c| c.get_value().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(complete("--fo"), ["--font"]);
        assert_eq!(
            complete("--font "),
            ["auto", "shadow", "block", "plain", "nixie", "vfd", "flip-segment"]
        );
        // Options after several durations, and comma-separated lists.
        assert!(complete("25m 5m --ef").contains(&"--effect".to_string()));
        assert_eq!(complete("--effect rain,bu"), ["rain,burn", "rain,bubbles"]);
        assert_eq!(complete("--effect rain,-matrix,al"), ["rain,-matrix,all"]);
        assert_eq!(complete("--effect all,-matrix-"), ["all,-matrix-heavy"]);
        assert_eq!(complete("--effect -bu"), ["-burn", "-bubbles"]);
        assert_eq!(
            complete("--zero-effect=-no"),
            Vec::<String>::new(),
            "none isn't taken out"
        );
        // Hidden opposite flags aren't offered.
        assert!(!complete("--no-").contains(&"--no-bar".to_string()));
        assert!(complete("--no-").contains(&"--no-bell".to_string()));
        // Subcommands get their own options and values.
        assert_eq!(complete("ctl status --f"), ["--follow"]);
        assert!(complete("ctl l").contains(&"list".to_string()));
        assert_eq!(complete("ctl t"), ["toggle"]);
        assert!(complete("ctl ").contains(&"restart".to_string()));
        assert!(!complete("ctl add ").contains(&"toggle".to_string()));
        assert!(complete("completions ").contains(&"zsh".to_string()));
        // Built-in themes (plus whatever is installed where the test runs).
        assert!(complete("--theme no").contains(&"nord".to_string()));
        // Sequence tokens: presets after a leading @, themes after a duration's @.
        assert!(complete("@pom").contains(&"@pomodoro".to_string()));
        assert!(complete("25m:work@no").contains(&"25m:work@nord".to_string()));
        assert!(complete("5m 25m@no").contains(&"25m@nord".to_string()));
        assert!(!complete("25m:").iter().any(|c| c.starts_with("25m:")));
    }

    #[test]
    fn spans() {
        assert_eq!(format_span(300), "5m");
        assert_eq!(format_span(5400), "1h 30m");
        assert_eq!(format_span(150), "2m 30s");
        assert_eq!(format_span(45), "45s");
        assert_eq!(format_span(3600), "1h");
        assert_eq!(format_span(0), "0s");
    }

    #[test]
    fn durations() {
        let d = |s| parse_duration(s).unwrap().as_secs();
        assert_eq!(d("90"), 90);
        assert_eq!(d("45s"), 45);
        assert_eq!(d("5m"), 300);
        assert_eq!(d("1h30m"), 5400);
        assert_eq!(d("1h 5m 10s"), 3910);
        assert_eq!(d("2 minutes"), 120);
        assert_eq!(d("1h30"), 5400);
        assert_eq!(d("5m30"), 330);
        assert_eq!(d("1d 12"), 129_600);
        assert_eq!(d("10:00"), 600);
        assert_eq!(d("1:30:00"), 5400);
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("5x").is_err());
        for s in ["", "1h,30m", "10m+5m", "5m/2", "5m-"] {
            assert!(parse_duration(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn absurd_durations_are_errors_not_panics() {
        for s in [
            "1e400",
            "99999999999999999999h",
            "-5",
            "NaN",
            "inf",
            "18446744073709551615:59",
            // Fits a Duration, but adding to it would overflow.
            "1e19",
            "40000d",
        ] {
            assert!(parse_duration(s).is_err(), "{s} should be rejected");
        }
    }

    #[test]
    fn seconds_options_take_only_real_numbers() {
        for opt in ["--alert", "--every"] {
            let ok = |v: &str| Cli::try_parse_from(["t-", "5m", &format!("{opt}={v}")]).is_ok();
            assert!(ok("0") && ok("7.5"));
            for v in ["nan", "inf", "1e300", "-5"] {
                assert!(!ok(v), "{opt}={v} should be rejected");
            }
        }
    }

    #[test]
    fn clock_format() {
        assert_eq!(format_clock(65, None), "01:05");
        assert_eq!(format_clock(3725, Some(1)), "1:02:05");
        assert_eq!(format_clock(3725, Some(2)), "01:02:05");
        assert_eq!(format_clock(43_200, Some(2)), "12:00:00");
        assert_eq!(format_ticks(6_507, 2, None), "01:05.07");
        assert_eq!(format_ticks(651, 1, None), "01:05.1");
        assert_eq!(format_ticks(65, 0, None), "01:05");
        assert_eq!(format_ticks(372_512, 2, Some(2)), "01:02:05.12");
        assert_eq!(format_clock(2 * 86_400 + 3 * 3600 + 4 * 60 + 5, Some(1)), "2d 03:04:05");
        assert_eq!(format_clock(86_400, None), "1d 00:00:00");
        assert_eq!(format_coarse(3600), "1h 00m");
        assert_eq!(format_coarse(3601), "1h 01m");
        assert_eq!(format_coarse(2 * 86_400 + 3 * 3600 + 4 * 60), "2d 03h 04m");
    }

    #[test]
    fn command_line_overrides_config() {
        // Config values come first in argv; later (command-line) ones must win.
        let cli = Cli::try_parse_from([
            "t-",
            "--theme",
            "nord",
            "--effect",
            "matrix,burn",
            "--decimals",
            "2",
            "5m",
            "--theme",
            "gruvbox",
            "--effect",
            "rain",
        ])
        .unwrap();
        assert_eq!(cli.theme.as_deref(), Some("gruvbox"));
        assert_eq!(cli.effect, [effects::Pick::Add(effects::Kind::Rain)]);
        assert_eq!(cli.decimals, 2);
    }

    #[test]
    fn effect_lists_take_all_and_removals() {
        use effects::{Kind, default_pool, resolve};
        let parse = |args: &[&str]| {
            let cli = Cli::try_parse_from([&["t-", "5m"], args].concat()).unwrap();
            resolve(&cli.effect, &default_pool())
        };
        assert_eq!(parse(&[]), []);
        assert_eq!(parse(&["-e", "all"]), default_pool());
        let without = |out: &[Kind]| {
            default_pool()
                .into_iter()
                .filter(|k| !out.contains(k))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            parse(&["-e", "all,-matrix,-burn"]),
            without(&[Kind::Matrix, Kind::Burn])
        );
        assert_eq!(parse(&["-e", "-matrix"]), without(&[Kind::Matrix]));
        assert_eq!(
            parse(&["--effect=-matrix,matrix-heavy"]),
            [without(&[Kind::Matrix]), vec![Kind::MatrixHeavy]].concat()
        );
        assert_eq!(parse(&["-e", "rain,burn,-rain"]), [Kind::Burn]);
        assert_eq!(
            parse(&["-e", "rain,-rain"]),
            [Kind::Off],
            "nothing left is none, not the default"
        );
        assert!(Cli::try_parse_from(["t-", "5m", "-e", "-nope"]).is_err());
        assert!(Cli::try_parse_from(["t-", "5m", "-e", "-none"]).is_err());
        assert!(Cli::try_parse_from(["t-", "5m", "--zero-effect", "all,-rain"]).is_ok());
    }

    #[test]
    fn subcommands_and_sequences_parse() {
        let cli = Cli::try_parse_from(["t-", "25m:work", "5m:break", "x4"]).unwrap();
        assert_eq!(cli.durations, ["25m:work", "5m:break", "x4"]);
        let ctl = |args: &[&str]| match Cli::try_parse_from([&["t-", "ctl"], args].concat()).map(|c| c.command) {
            Ok(Some(Command::Ctl { name, command })) => Ok((name, command.line())),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e.kind()),
        };
        assert_eq!(ctl(&["add", "5m"]), Ok((None, Ok("add 5m".into()))));
        assert_eq!(ctl(&["add", "1h", "5m"]), Ok((None, Ok("add 1h 5m".into()))));
        assert!(matches!(ctl(&["sub", "soon"]), Ok((None, Err(_)))));
        // --name before or after the command; `quit` is `stop`.
        let tea = Some("tea".to_string());
        assert_eq!(
            ctl(&["--name", "tea", "toggle"]),
            Ok((tea.clone(), Ok("toggle".into())))
        );
        assert_eq!(ctl(&["quit", "--name", "tea"]), Ok((tea, Ok("stop".into()))));
        assert_eq!(ctl(&["stop", "--all"]), Ok((None, Ok("stop".into()))));
        assert_eq!(ctl(&["pause", "-a"]), Ok((None, Ok("pause".into()))));
        assert_eq!(ctl(&["resume", "--all"]), Ok((None, Ok("resume".into()))));
        assert_eq!(ctl(&["toggle", "--all"]), Err(clap::error::ErrorKind::UnknownArgument));
        assert_eq!(ctl(&["dance"]), Err(clap::error::ErrorKind::InvalidSubcommand));
        assert_eq!(ctl(&["add"]), Err(clap::error::ErrorKind::MissingRequiredArgument));
        assert_eq!(
            ctl(&["status", "--follow", "--name", "tea"]),
            Ok((Some("tea".into()), Ok("status".into())))
        );
        assert!(matches!(ctl(&["list", "--json"]), Ok((None, Err(_)))));
        let cli = Cli::try_parse_from(["t-", "completions", "fish"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Completions { .. })));
    }

    #[test]
    fn negations_override_config_switches() {
        // As with config values: the switch comes first, its opposite later.
        let cli = Cli::try_parse_from([
            "t-",
            "--bar",
            "--notify",
            "--no-bell",
            "5m",
            "--no-bar",
            "--no-notify",
            "--bell",
        ])
        .unwrap();
        assert!(!cli.bar && !cli.notify && !cli.no_bell);
        let cli = Cli::try_parse_from(["t-", "--no-bar", "5m", "--bar"]).unwrap();
        assert!(cli.bar);
    }

    #[test]
    fn help_text_lists_every_key() {
        let help = Cli::command().render_long_help().to_string();
        for (key, desc) in KEYS {
            let first = desc.split(['(', ':']).next().unwrap().trim();
            assert!(
                help.contains(key) && help.contains(first),
                "--help is missing {key:?} ({desc:?})"
            );
        }
    }

    #[test]
    fn cli_is_valid() {
        Cli::command().debug_assert();
    }
}
