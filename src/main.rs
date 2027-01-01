mod app;
mod cli;
mod clock;
mod config;
mod control;
mod debug;
mod effects;
mod flip;
mod font;
mod glow;
mod nixie;
mod pixels;
mod plan;
mod scene;
mod segments;
mod term;
mod theme;
mod util;
mod vfd;

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{IsTerminal, Write},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use clap::{CommandFactory, Parser};
use crossterm::{
    event::{self, Event as TermEvent, KeyEventKind},
    terminal,
};

use crate::{
    app::{App, Event, Reply, Step},
    cli::{Cli, Command},
    clock::Timer,
    config::Config,
    control::Server,
    term::{Input, Term},
};

/// Input events handled per frame at most (a backstop against input floods).
const MAX_EVENTS_PER_FRAME: usize = 64;
/// Frame interval when nothing is animating (the gradient drift is slow).
const IDLE_FRAME: Duration = Duration::from_millis(50);
/// Longest idle sleep while no effect is due: the clock only changes each second.
const IDLE_SLEEP: Duration = Duration::from_millis(250);
/// How often headless mode wakes up.
const HEADLESS_TICK: Duration = Duration::from_millis(100);
/// How often a viewer (`t- ctl attach`) reads the state of the timer it shows.
const VIEW_SYNC: Duration = Duration::from_millis(250);

fn fail(msg: &str) -> ExitCode {
    report(msg);
    ExitCode::from(2)
}

/// Print an error, and also show it as a desktop notification when there's
/// no terminal at all: started from a keybinding or a bar, stderr goes nowhere.
fn report(msg: &str) {
    eprintln!("tminus: {msg}");
    if no_terminal() && !check_only() {
        let mut c = std::process::Command::new("notify-send");
        c.args(["tminus", msg]);
        run_detached(c);
    }
}

/// `--check`: whoever asked reads stderr, so no notifications. Looked up in
/// the raw arguments, as it must hold for errors in parsing them too.
fn check_only() -> bool {
    std::env::args_os().any(|a| a == "--check")
}

/// Neither stdin, stdout nor stderr is a terminal. A script that only
/// redirects stderr still has one, so it doesn't get notifications.
fn no_terminal() -> bool {
    !std::io::stdin().is_terminal() && !std::io::stdout().is_terminal() && !std::io::stderr().is_terminal()
}

/// `t- status`, `t- pause -n tea`, ...: a `t- ctl` command typed without
/// the `ctl` (0.1/0.2 had a top-level `status`). None of these words is a
/// duration, so this never catches a real timer.
fn ctl_hint(argv: &[OsString]) -> Option<String> {
    let word = argv.get(1)?.to_str()?;
    let ctl = Cli::command();
    ctl.find_subcommand("ctl")?.find_subcommand(word)?;
    let typed: Vec<String> = argv[1..].iter().map(|a| a.to_string_lossy().into_owned()).collect();
    Some(format!(
        "`{word}` is a `t- ctl` command: try `t- ctl {}`",
        typed.join(" ")
    ))
}

/// Parse the command line, with config file values as defaults underneath it.
fn parse_cli() -> Result<(Cli, Config), ExitCode> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    if let Some(hint) = ctl_hint(&argv) {
        return Err(fail(&hint));
    }
    // Parse once without the config: handles --help, finds --config/--no-config,
    // and means any error in the second parse must come from the config.
    let bail = |e: clap::Error| -> ! {
        // A bad option from a keybinding would otherwise fail silently.
        if e.use_stderr() && no_terminal() && !check_only() {
            let msg = e.to_string();
            report(msg.lines().next().unwrap_or_default().trim_start_matches("error: "));
        }
        e.exit()
    };
    // No DURATION is fine if the config says `clock = true`: parse as a clock
    // for now, and keep the error for when the config doesn't.
    let mut missing = None;
    let cli = match Cli::try_parse_from(&argv) {
        Ok(cli) => cli,
        Err(e) if e.kind() == clap::error::ErrorKind::MissingRequiredArgument => {
            let as_clock = argv.iter().cloned().chain(["--clock".into()]);
            let Ok(cli) = Cli::try_parse_from(as_clock) else {
                bail(e)
            };
            missing = Some(e);
            cli
        }
        Err(e) => bail(e),
    };
    // Before anything looks at a relative path (--config, --sound).
    if let Some(dir) = &cli.cwd {
        std::env::set_current_dir(dir)
            .map_err(|e| fail(&format!("can't enter the timer's folder {}: {e}", dir.display())))?;
    }
    // Subcommands (status, ctl) talk to a running timer; option defaults don't apply.
    if cli.no_config || cli.command.is_some() {
        debug::set_invocation(&argv, None);
        if let Some(e) = missing {
            bail(e);
        }
        return Ok((cli, Config::default()));
    }
    let Some((path, required)) = cli
        .config
        .clone()
        .map(|p| (p, true))
        .or_else(|| config::default_path().map(|p| (p, false)))
    else {
        debug::set_invocation(&argv, None);
        if let Some(e) = missing {
            bail(e);
        }
        return Ok((cli, Config::default()));
    };
    let in_config = |e: &dyn std::fmt::Display| fail(&format!("in config {}: {e}", path.display()));
    let mut config = config::load(&path, &Cli::command(), required).map_err(|e| in_config(&e))?;
    if config.args.is_empty() {
        debug::set_invocation(&argv, Some((path.clone(), Vec::new())));
        if let Some(e) = missing {
            bail(e);
        }
        return Ok((cli, config));
    }
    let mut from_config = std::mem::take(&mut config.args);
    // The config's `clock = true` is a default: a countdown asked for on the
    // command line wins over it instead of conflicting.
    if !cli.durations.is_empty() || cli.until.is_some() || cli.demo {
        from_config.retain(|a| a != "--clock");
    }
    debug::set_invocation(&argv, Some((path.clone(), from_config.clone())));
    let merged = argv[..1]
        .iter()
        .cloned()
        .chain(from_config)
        .chain(argv[1..].iter().cloned());
    let cli = match (Cli::try_parse_from(merged), missing) {
        // Still no DURATION (nor a clock): the command line's error, not the config's.
        (Ok(cli), Some(e)) if !cli.clock => bail(e),
        (Ok(cli), _) => cli,
        (Err(e), Some(first)) if e.kind() == clap::error::ErrorKind::MissingRequiredArgument => bail(first),
        (Err(e), _) => return Err(in_config(&e.to_string().trim_start_matches("error: ").trim_end())),
    };
    Ok((cli, config))
}

fn main() -> ExitCode {
    // `COMPLETE=<shell> t-` prints the shell's completion hook, and the hook
    // calls back in here on every Tab; either way this exits before the
    // config is read or anything else happens.
    clap_complete::CompleteEnv::with_factory(Cli::command)
        .bin(BIN)
        .complete();
    let (cli, config) = match parse_cli() {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    // A panic writes a crash report (and says where, by notification too
    // when there's no terminal to say it on).
    debug::install_crash_hook(report);

    if let Some(command) = &cli.command {
        return run_command(command);
    }

    let mut themes = theme::builtin();
    // Real colors of the installed Omarchy themes, then config themes on top.
    theme::merge(&mut themes, theme::from_omarchy());
    theme::merge(&mut themes, config.themes);
    let default_theme = theme::detect_omarchy(&themes).unwrap_or(0);

    if cli.list_effects {
        return print_out(effects::list(theme::color_output()).as_bytes());
    }
    if cli.list_themes {
        return print_out(theme::list(&themes, default_theme).as_bytes());
    }
    if cli.debug_report {
        return debug_report(&cli, &themes, default_theme);
    }

    let find_theme = |name: &str| {
        theme::find(&themes, name).ok_or_else(|| {
            let names: Vec<&str> = themes.iter().map(|t| t.name.as_str()).collect();
            format!("unknown theme {name:?} (available: {})", names.join(", "))
        })
    };
    let theme = match cli.theme.as_deref().map(find_theme).transpose() {
        Ok(t) => t.unwrap_or(default_theme),
        Err(e) => return fail(&e),
    };

    let built = build_plan(&cli, &config.presets, &find_theme);
    let (mut steps, timer) = match built {
        Ok(b) => b,
        Err(e) => return fail(&e),
    };
    if cli.demo {
        // Only the first segment's clock is shown.
        steps.truncate(1);
    }

    let pools = effect_pools(&cli);

    if let Some(f) = &cli.sound
        && !f.is_file()
    {
        return fail(&format!("sound file {} not found", f.display()));
    }

    // Held until our socket is there, so no other timer takes the name meanwhile.
    let names = control::lock_names().ok();
    let name = match timer_name(&cli, config.name.as_deref()) {
        Ok(n) => n,
        Err(e) => return fail(&e),
    };
    let mut app = App::new(&cli, pools, &themes, theme, steps, timer);
    app.name = cli.view.clone().or_else(|| name.clone());
    app.viewing = cli.view.is_some();
    if let Some(state) = &cli.resume_state
        && let Err(e) = app.resume(state)
    {
        return fail(&e);
    }
    // Everything a start could trip over has been looked at by now (the
    // resume state too: `t- ctl attach --take` checks before the handover).
    if cli.check {
        return ExitCode::SUCCESS;
    }
    // Remote control is best effort for the TUI, but the point of --headless.
    let started = name.as_deref().map(Server::start).transpose();
    let server = match started.inspect_err(|e| debug::event(format!("no remote control: {e}"))) {
        Ok(s) => s,
        Err(e) if cli.headless => return fail(&format!("can't open the control socket: {e}")),
        Err(_) => None,
    };
    drop(names);
    // A headless timer has no screen to show its generated name on.
    if cli.headless
        && cli.name.is_none()
        && let Some(n) = &name
        && std::io::stderr().is_terminal()
    {
        eprintln!("tminus: started as {n} (t- ctl list, t- ctl ... -n {n})");
    }

    // Nothing to keep without a screen in --demo and --clock.
    let result = if cli.headless && !cli.demo && !cli.clock {
        run_headless(&cli, app, server)
    } else {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            term::restore();
            prev_hook(info);
        }));
        let r = run(&cli, &mut app, server);
        term::restore();
        if let (Ok(_), Some((theme, effect))) = (&r, app.demo_choice()) {
            return print_out(format!("--theme {theme} --effect {effect}\n").as_bytes());
        }
        r
    };
    match result {
        // Closing a viewer is how it ends; the timer it showed runs on.
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) if cli.view.is_some() || cli.clock => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => fail(&e.to_string()),
    }
}

/// The effects to pick from at each moment. Intro and at-zero effects fall
/// back to --effect when not given; that defaults to all effects, or with
/// nixie tubes and the flip display to their own `slotmachine` and `segmentsweep`.
fn effect_pools(cli: &Cli) -> effects::Pools {
    let all = effects::default_pool();
    let mut effect = effects::resolve(&cli.effect, &all);
    if effect.is_empty() {
        match cli.font {
            crate::font::FontKind::Nixie => effect = vec![effects::Kind::Slotmachine],
            crate::font::FontKind::FlipSegment => effect = vec![effects::Kind::Segmentsweep],
            _ => {}
        }
    }
    // `--zero-effect -burn` takes burn out of the --effect list.
    let base = if effect.is_empty() { &all } else { &effect };
    let pool_or_default = |chosen: &[effects::Pick]| {
        let chosen = effects::resolve(chosen, base);
        effects::pool(if chosen.is_empty() { &effect } else { &chosen })
    };
    effects::Pools {
        intro: pool_or_default(&cli.intro_effect),
        replay: effects::pool(&effect),
        zero: pool_or_default(&cli.zero_effect),
    }
}

/// The binary's name, as completions and the man page should call it.
const BIN: &str = "t-";

/// Subcommands: talk to a running timer, or print completions / the man page.
fn run_command(command: &Command) -> ExitCode {
    match command {
        Command::Completions { shell } => {
            // The same hook `COMPLETE=<shell> t-` prints, for installing as a file.
            let name = shell.to_string();
            let shells = clap_complete::env::Shells::builtins();
            let Some(completer) = shells.completer(&name) else {
                return fail(&format!("no completions for {name}"));
            };
            let mut buf = Vec::new();
            if let Err(e) = completer.write_registration("COMPLETE", BIN, BIN, BIN, &mut buf) {
                return fail(&e.to_string());
            }
            if name == "zsh" {
                // Installed as an autoloaded `_t-` file (in $fpath), the first
                // Tab only runs this file: complete right away, not just on the
                // next Tab. Sourcing it (`source <(COMPLETE=zsh t-)`) is unaffected.
                buf.extend_from_slice(
                    b"\nif [[ \"${funcstack[1]}\" == _t- ]]; then\n    _clap_dynamic_completer_t_ \"$@\"\nfi\n",
                );
            }
            print_out(&buf)
        }
        Command::Man => {
            let mut buf = Vec::new();
            match clap_mangen::Man::new(Cli::command().name(BIN)).render(&mut buf) {
                Ok(()) => print_out(&buf),
                Err(e) => fail(&e.to_string()),
            }
        }
        Command::Ctl { name, command } => match control::ctl(name.as_deref(), command) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                report(&e);
                ExitCode::from(1)
            }
        },
    }
}

/// `--debug-report`: what the `w` key writes, without the live numbers.
fn debug_report(cli: &Cli, themes: &[theme::Theme], default_theme: usize) -> ExitCode {
    let probe = term::probe_now();
    let terminal = debug::terminal_rows(&probe, terminal::size().ok(), term::back_color_erase());
    let tty = |t: bool| if t { "terminal" } else { "not a terminal" };
    let setup = vec![
        ("font", format!("{:?}", cli.font).to_lowercase()),
        (
            "theme",
            cli.theme
                .clone()
                .unwrap_or_else(|| format!("{} (default)", themes[default_theme].name)),
        ),
        ("themes", themes.len().to_string()),
        ("stdin", tty(std::io::stdin().is_terminal()).to_string()),
        ("stdout", tty(std::io::stdout().is_terminal()).to_string()),
    ];
    let report = debug::Report {
        sections: vec![("Terminal", terminal), ("Setup", setup)],
        ..debug::Report::default()
    };
    match debug::write_report(&report, None) {
        Ok(path) => print_out(format!("{}\n", path.display()).as_bytes()),
        Err(e) => fail(&format!("can't write the debug report: {e}")),
    }
}

/// Write generated output; a reader that stops early (`| head`) is fine.
fn print_out(bytes: &[u8]) -> ExitCode {
    match std::io::stdout().write_all(bytes) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => fail(&e.to_string()),
    }
}

/// The name `t- ctl -n` will reach this timer by (none in --demo or --clock). Every
/// timer has its own: an explicit --name that's taken is refused rather than
/// shadowing the running timer. Unnamed ones are named after the preset
/// (`t- @pomodoro` → `pomodoro`), else a title given on the command line,
/// else the config's `name`, else at random (`eager-comet`); see `free_name`.
fn timer_name(cli: &Cli, config_name: Option<&str>) -> Result<Option<String>, String> {
    // A clock has nothing to control; a viewer has no socket of its own, as
    // the timer it shows has the name.
    if cli.demo || cli.clock || cli.view.is_some() {
        return Ok(None);
    }
    if let Some(n) = &cli.name {
        if !control::name_fits(n) {
            return Err(format!("the name `{n}` is too long for a control socket"));
        }
        return match control::running_pid(n) {
            Some(pid) => Err(format!(
                "a timer called `{n}` is already running (pid {pid}); stop it with \
                 `t- ctl stop -n {n}`, or pick another --name"
            )),
            None => Ok(Some(n.clone())),
        };
    }
    // `cli.title` may come from the config, where it would override the
    // config's `name`, so only a title from the command line counts.
    let cli_title = Cli::try_parse_from(std::env::args_os()).ok().and_then(|c| c.title);
    let bases = [first_preset(&cli.durations), cli_title.as_deref(), config_name];
    let base = bases.into_iter().flatten().find_map(control::slug);
    Ok(Some(control::free_name(&mut rand::rng(), base.as_deref())))
}

/// The first `@preset` among the sequence tokens, if any.
fn first_preset(tokens: &[String]) -> Option<&str> {
    tokens
        .iter()
        .find_map(|t| t.trim().strip_prefix('@'))
        .filter(|p| !p.is_empty())
}

/// The plan: one or more segments, and the timer for the first.
fn build_plan(
    cli: &Cli,
    presets: &HashMap<String, Vec<String>>,
    find_theme: &dyn Fn(&str) -> Result<usize, String>,
) -> Result<(Vec<Step>, Timer), String> {
    if cli.clock {
        let timer = clock::clock_timer();
        let step = Step {
            dur: timer.total,
            label: None,
            theme: None,
        };
        return Ok((vec![step], timer));
    }
    if let Some(u) = &cli.until {
        // Carrying on after `t- ctl attach`, the state says where the target
        // is: `u` read again may name another day by now (`tomorrow 9:00`),
        // or be in the past. `App::resume` sets the timer and its length.
        let target = match cli.resume_state {
            Some(_) => std::time::SystemTime::now(),
            None => clock::parse_until(u)?,
        };
        let timer = Timer::until(target);
        return Ok((
            vec![Step {
                dur: timer.total,
                label: None,
                theme: None,
            }],
            timer,
        ));
    }
    let demo_default = ["25m".to_string()];
    let durations = if cli.demo && cli.durations.is_empty() {
        &demo_default[..]
    } else {
        &cli.durations[..]
    };
    let steps = plan::parse(durations, presets)?
        .into_iter()
        .map(|s| {
            let theme = s.theme.as_deref().map(find_theme).transpose()?;
            Ok(Step {
                dur: s.dur,
                label: s.label,
                theme,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let first = steps.first().ok_or("nothing to count down")?.dur;
    Ok((steps, Timer::new(first)))
}

/// Quit cleanly when killed (restoring the terminal), not just on `q`.
fn watch_signals() -> std::io::Result<Arc<AtomicBool>> {
    let signalled = Arc::new(AtomicBool::new(false));
    for sig in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ] {
        signal_hook::flag::register(sig, Arc::clone(&signalled))?;
    }
    // Only so a resize cuts a long idle sleep short (poll returns EINTR).
    signal_hook::flag::register(signal_hook::consts::SIGWINCH, Arc::new(AtomicBool::new(false)))?;
    Ok(signalled)
}

/// Answer remote-control requests. Returns true if asked to stop.
fn serve(server: &mut Option<Server>, app: &mut App, now: f64) -> bool {
    let Some(srv) = server else { return false };
    for mut req in srv.accept() {
        let reply = match req.line.as_str() {
            "status" => app.status_json(),
            "info" => app.info_line(app.cli.headless),
            // `t- ctl attach`: pass the timer on to a process with a window.
            "handover" if app.cli.headless && app.name.is_some() => {
                let reply = control::handover_reply(&app.handover_state(), std::env::args_os().skip(1));
                // Whoever asked may be gone by now: then the timer stays here.
                if writeln!(req.stream, "{reply}").is_ok() {
                    return true;
                }
                continue;
            }
            "handover" => "error: this timer has a window already; attach without --take to view it".to_string(),
            "state" => control::handover_reply(&app.handover_state(), std::env::args_os().skip(1)),
            "follow" => {
                let status = app.status_json();
                srv.follow(req.stream, &status);
                continue;
            }
            line => match app.remote(line, now) {
                Ok(Reply::Ok) => "ok".to_string(),
                Ok(Reply::Stop) => {
                    let _ = writeln!(req.stream, "ok");
                    return true;
                }
                Err(e) => format!("error: {e}"),
            },
        };
        let _ = writeln!(req.stream, "{reply}");
    }
    srv.publish(&app.status_json());
    false
}

/// Bell, notification, sound and command when a segment or the whole
/// countdown ends.
fn announce(cli: &Cli, event: &Event, term: Option<&mut Term>) -> std::io::Result<()> {
    if !cli.no_bell
        && let Some(term) = term
    {
        term.bell()?;
    }
    let (kind, done, next) = match event {
        Event::SegmentDone { done, next } => ("segment", done, next.as_deref()),
        Event::Completed { done } => ("done", done, None),
    };
    if cli.notify {
        let msg = match event {
            Event::SegmentDone { next, .. } => {
                format!("Time's up. Next: {}", next.as_deref().unwrap_or("next segment"))
            }
            Event::Completed { .. } => cli.title.clone().unwrap_or_else(|| "Time's up!".into()),
        };
        notify(&msg);
    }
    if let Some(file) = &cli.sound {
        play_sound(file);
    }
    if let Some(cmd) = &cli.exec {
        let env = [
            ("TMINUS_EVENT", kind),
            ("TMINUS_LABEL", done.as_deref().unwrap_or_default()),
            ("TMINUS_NEXT", next.unwrap_or_default()),
            ("TMINUS_TITLE", cli.title.as_deref().unwrap_or_default()),
        ];
        let mut c = std::process::Command::new("sh");
        c.args(["-c", cmd]).envs(env);
        run_detached(c);
    }
    Ok(())
}

/// Start `cmd` now, without letting it draw over the screen, and reap it on
/// a background thread. Starting it right away matters: with --exit we may
/// quit a moment later, and a started process outlives us: in a process group
/// of its own, or the hangup of a terminal that closes with us would kill it.
fn run_detached(mut cmd: std::process::Command) -> bool {
    use std::{os::unix::process::CommandExt, process::Stdio};
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    else {
        return false;
    };
    std::thread::spawn(move || child.wait());
    true
}

/// Play a sound file with the first audio player that's installed.
fn play_sound(file: &std::path::Path) {
    for player in ["pw-play", "paplay", "aplay", "afplay"] {
        let mut c = std::process::Command::new(player);
        c.arg(file);
        if run_detached(c) {
            return;
        }
    }
}

/// Runs the TUI. Returns Ok(true) if the countdown completed.
fn run(cli: &Cli, app: &mut App, mut server: Option<Server>) -> std::io::Result<bool> {
    let signalled = watch_signals()?;
    let mut term =
        Term::enter().map_err(|e| std::io::Error::new(e.kind(), format!("needs to run in a terminal ({e})")))?;
    app.term_bg = term.background();
    app.stats.probe = term.probe().clone();
    let mut rng = rand::rng();
    let epoch = Instant::now();
    let frame_dur = Duration::from_secs_f64(1.0 / f64::from(cli.fps));
    let (w, h) = terminal::size()?;
    debug::event(format!("start, fps {}", cli.fps));
    app.resize(w, h);
    // A viewer (`t- ctl attach`) keeps in step with the timer it shows.
    let mut synced_at: Option<Instant> = None;
    app.stats.bce = term.bce();
    // The last frame's time on both clocks: the boot clock runs on while
    // the machine sleeps, `Instant` doesn't (for the event log).
    let mut clocks = (Instant::now(), clock::BootInstant::now());

    loop {
        // When input was read this frame, for the debug panel's latency.
        let mut key_at: Option<Instant> = None;
        let tick = Instant::now();
        let now = epoch.elapsed().as_secs_f64();
        if signalled.load(Ordering::Relaxed) {
            return Ok(app.completed());
        }

        // Input. crossterm's reader is only used when our own poll says there
        // is real input, since it spins forever on a hung-up terminal.
        match term.wait_input(Duration::ZERO)? {
            Input::HungUp => return Ok(app.completed()),
            Input::None => {}
            Input::Ready => {
                key_at = Some(Instant::now());
                for _ in 0..MAX_EVENTS_PER_FRAME {
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                    let TermEvent::Key(k) = event::read()? else { continue };
                    if k.kind == KeyEventKind::Release {
                        continue;
                    }
                    // Keys that change the timer go to it; a viewer's own
                    // state follows on the next sync, done right away.
                    if let (Some(view), Some(line)) = (&cli.view, app.remote_line_for(k.code)) {
                        control::send(view, line);
                        synced_at = None;
                    } else if app.on_key(k.code, k.modifiers, now) {
                        return Ok(app.completed());
                    }
                }
            }
        }
        // Resizes are picked up by checking the size, not via crossterm's reader.
        let (w, h) = terminal::size()?;
        if (i32::from(w), i32::from(h)) != (app.frame.w, app.frame.h) {
            app.resize(w, h);
            term.invalidate();
        }

        if serve(&mut server, app, now) {
            return Ok(app.completed());
        }
        if let Some(view) = &cli.view
            && synced_at.is_none_or(|t| t.elapsed() >= VIEW_SYNC)
        {
            synced_at = Some(Instant::now());
            // The timer quit (or was stopped): nothing left to show.
            let Some(state) = control::fetch_state(view) else {
                return Ok(true);
            };
            app.sync(&state, now).map_err(std::io::Error::other)?;
        }
        if let Some(event) = app.tick(now)
            && !cli.demo
            && cli.view.is_none()
        {
            announce(cli, &event, Some(&mut term))?;
            if matches!(event, Event::Completed { .. }) && cli.exit {
                return Ok(true);
            }
        }

        log_gaps(&mut clocks);

        let (drawing, written) = (Instant::now(), term.written());
        app.draw(now, &mut rng);
        let presenting = Instant::now();
        term.present(&app.frame)?;
        let at = Instant::now();
        app.stats.record(debug::Sample {
            at,
            draw: presenting - drawing,
            present: at - presenting,
            bytes: term.written() - written,
            cells: term.presented.cells,
            near: term.presented.near,
            full: term.presented.full,
            effect: app.effect_kind(),
        });
        if let Some(k) = key_at {
            app.stats.key_latency = Some(at - k);
        }

        let budget = if app.animating(now) {
            frame_dur
        } else {
            frame_dur.max(app.idle_wait(now, IDLE_SLEEP, IDLE_FRAME))
        };
        if let Some(wait) = budget.checked_sub(tick.elapsed())
            && term.wait_input(wait)? == Input::HungUp
        {
            return Ok(app.completed());
        }
    }
}

/// Log a suspend (the boot clock ran on while `Instant` stood still) or a
/// stall since the last frame; `clocks` holds its time on both.
fn log_gaps(clocks: &mut (Instant, clock::BootInstant)) {
    let (mono, boot) = (Instant::now(), clock::BootInstant::now());
    let mono_gap = mono.duration_since(clocks.0);
    let boot_gap = boot.since_boot().saturating_sub(clocks.1.since_boot());
    let slept = boot_gap.saturating_sub(mono_gap);
    if slept > Duration::from_secs(1) {
        debug::event(format!("woke up: suspended about {:.1}s", slept.as_secs_f64()));
    } else if mono_gap > Duration::from_secs(1) {
        debug::event(format!("stall: {:.3}s since the last frame", mono_gap.as_secs_f64()));
    }
    *clocks = (mono, boot);
}

/// No screen: keep time, answer remote control, and announce the end.
fn run_headless(cli: &Cli, mut app: App, mut server: Option<Server>) -> std::io::Result<bool> {
    let signalled = watch_signals()?;
    let epoch = Instant::now();
    loop {
        let now = epoch.elapsed().as_secs_f64();
        if signalled.load(Ordering::Relaxed) || serve(&mut server, &mut app, now) {
            return Ok(app.completed());
        }
        if let Some(event) = app.tick(now) {
            announce(cli, &event, None)?;
            if matches!(event, Event::Completed { .. }) && cli.exit {
                return Ok(true);
            }
        }
        std::thread::sleep(HEADLESS_TICK);
    }
}

/// Fire-and-forget desktop notification.
fn notify(msg: &str) {
    let mut c = std::process::Command::new("notify-send");
    c.args(["-u", "critical", "--", "tminus", msg]);
    run_detached(c);
}

#[cfg(test)]
mod tests {
    #[test]
    fn ctl_commands_without_ctl_get_a_hint() {
        let hint = |args: &[&str]| {
            let argv: Vec<std::ffi::OsString> = ["t-"].iter().chain(args).map(Into::into).collect();
            super::ctl_hint(&argv)
        };
        assert_eq!(
            hint(&["status", "--follow"]).as_deref(),
            Some("`status` is a `t- ctl` command: try `t- ctl status --follow`")
        );
        assert!(
            hint(&["pause", "-n", "tea"])
                .unwrap()
                .ends_with("`t- ctl pause -n tea`")
        );
        // Durations, options first, and other subcommands are left alone.
        assert_eq!(hint(&["5m"]), None);
        assert_eq!(hint(&["--no-config", "status"]), None);
        assert_eq!(hint(&["ctl", "status"]), None);
        assert_eq!(hint(&["help"]), None);
        assert_eq!(hint(&[]), None);
    }

    #[test]
    fn nixie_and_flip_default_to_their_own_effects() {
        use crate::effects::Kind;
        use clap::Parser;
        let pools = |args: &[&str]| super::effect_pools(&crate::cli::Cli::try_parse_from(args).unwrap());
        let nixie = pools(&["t-", "5m", "--font", "nixie"]);
        assert_eq!(
            (nixie.intro, nixie.replay, nixie.zero),
            (
                vec![Kind::Slotmachine],
                vec![Kind::Slotmachine],
                vec![Kind::Slotmachine]
            )
        );
        // Chosen effects still count, and other fonts keep them all.
        assert_eq!(
            pools(&["t-", "5m", "--font", "nixie", "-e", "rain"]).replay,
            [Kind::Rain]
        );
        assert_eq!(
            pools(&["t-", "5m", "--font", "nixie", "--zero-effect", "burn"]).zero,
            [Kind::Burn]
        );
        let flip = pools(&["t-", "5m", "--font", "flip-segment"]);
        assert_eq!(
            (flip.intro, flip.replay),
            (vec![Kind::Segmentsweep], vec![Kind::Segmentsweep])
        );
        assert!(pools(&["t-", "5m"]).replay.len() > 30);
        assert!(pools(&["t-", "5m", "--font", "nixie", "-e", "all"]).replay.len() > 30);
        // Intro/zero removals start from --effect (or its default).
        assert_eq!(
            pools(&["t-", "5m", "-e", "rain,burn", "--zero-effect", "-burn"]).zero,
            [Kind::Rain]
        );
        let zero = pools(&["t-", "5m", "--font", "nixie", "--zero-effect", "-slotmachine"]).zero;
        assert!(zero.is_empty(), "nothing left: none");
        assert!(pools(&["t-", "5m", "--zero-effect", "-burn"]).zero.len() > 30);
    }

    #[test]
    fn wide_chars_take_two_cells() {
        let g = crate::font::plain("a中b");
        assert_eq!(g.w, 4);
        assert_eq!(g.chars[2], crate::term::WIDE_TAIL);
        assert_eq!(crate::term::str_width("café 中"), 7);
    }

    #[test]
    fn fonts_are_rectangular() {
        use crate::font;
        for text in ["00:00", "1:23:45", "98:76", "12:34.56"] {
            for g in [font::shadow(text), font::block(text, 3), font::plain(text)] {
                assert_eq!(g.chars.len(), g.w * g.h);
                assert_eq!(g.owner.len(), g.w * g.h);
            }
        }
        // Digits are fixed-width so the clock doesn't wobble.
        assert_eq!(font::shadow("11:11").w, font::shadow("00:00").w);
    }

    #[test]
    fn accents_fold_and_other_text_stays_whole() {
        use crate::font::{self, FontKind};
        let render = |text, kind, scale| font::render(text, kind, 200, 50, scale, font::Styles::default(), false).chars;
        assert_eq!(font::fold("Café Ölçüm"), "Cafe Olcum");
        // One letter from each run of the table, and ones with no single base letter.
        assert_eq!(
            font::fold("ÀÇÐÑØÝàçðñøÿĀĆĎĒĜĤĨĴĶĹŃŌŔŚŢŨŴŶŹžſ ÆßŒ×Ŋĸ"),
            "ACDNOYacdnoyACDEGHIJKLNORSTUWYZzs ÆßŒ×Ŋĸ"
        );
        // The big fonts draw accented letters as their base letter.
        for (kind, scale) in [
            (FontKind::Auto, None),
            (FontKind::Nixie, None),
            (FontKind::Vfd, None),
            (FontKind::FlipSegment, None),
            (FontKind::Auto, Some(2)),
        ] {
            assert_eq!(
                render("Café", kind, scale),
                render("Cafe", kind, scale),
                "{kind:?} {scale:?}"
            );
        }
        // Plain text keeps them; text no big font has goes to it whole.
        assert!(render("Café", FontKind::Plain, None).contains(&'é'));
        for (kind, scale) in [
            (FontKind::Auto, None),
            (FontKind::Block, None),
            (FontKind::Auto, Some(2)),
        ] {
            assert!(render("50€", kind, scale).contains(&'€'), "{kind:?} {scale:?}");
        }
    }
}
