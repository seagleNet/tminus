//! Remote control over a Unix socket, for Waybar modules and keybindings.
//!
//! Every running timer listens on `$XDG_RUNTIME_DIR/tminus/<name>.<pid>.sock`
//! (a private, per-user directory). The protocol is one line of text per
//! connection: `status`, `follow` (stream status lines), `info` (one
//! tab-separated line for `t- ctl list`), `state` (for `t- ctl attach`: the
//! timer's state and command line), `handover` (the same from a headless
//! timer, which then quits: `t- ctl attach --take`), or
//! a command such as `toggle` or `add 5m`; the reply is a JSON status line,
//! the info line, `ok` or `error: ...`.

use std::{
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::PermissionsExt,
            net::{SocketAddr, UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Status line printed when no timer is running; empty text hides a Waybar module.
pub const IDLE_JSON: &str = r#"{"text":"","tooltip":"no timer running","class":"idle"}"#;

pub fn socket_dir() -> PathBuf {
    // Socket paths are limited to ~108 bytes; leave room for `<name>.<pid>.sock`.
    const MAX_DIR_LEN: usize = 60;
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|dir| PathBuf::from(dir).join("tminus"))
        .filter(|p| p.as_os_str().len() <= MAX_DIR_LEN)
        // SAFETY: getuid has no preconditions and cannot fail.
        .unwrap_or_else(|| PathBuf::from("/tmp").join(format!("tminus-{}", unsafe { libc::getuid() })))
}

/// Words for the names of unnamed timers (`eager-comet`), like Docker's
/// container names, with a launch-countdown theme.
const ADJECTIVES: &[&str] = &[
    "agile", "amber", "bold", "brave", "bright", "brisk", "calm", "clever", "cosmic", "crisp", "daring", "eager",
    "early", "fearless", "fiery", "gentle", "golden", "grand", "happy", "keen", "lively", "lucid", "lunar", "mellow",
    "mighty", "nimble", "noble", "patient", "polar", "proud", "quick", "quiet", "radiant", "rapid", "ready", "serene",
    "sharp", "silent", "silver", "solar", "steady", "stellar", "swift", "tidy", "vivid", "warm", "wise", "zesty",
];
const NOUNS: &[&str] = &[
    "apogee",
    "asteroid",
    "aurora",
    "beacon",
    "booster",
    "capsule",
    "comet",
    "cosmos",
    "countdown",
    "eclipse",
    "equinox",
    "galaxy",
    "gantry",
    "horizon",
    "ignition",
    "lander",
    "liftoff",
    "meteor",
    "module",
    "moon",
    "nebula",
    "nova",
    "orbit",
    "payload",
    "perigee",
    "planet",
    "probe",
    "pulsar",
    "quasar",
    "rocket",
    "rover",
    "satellite",
    "shuttle",
    "signal",
    "solstice",
    "star",
    "station",
    "sunrise",
    "telescope",
    "thruster",
    "trajectory",
    "vector",
    "voyager",
    "zenith",
    "launchpad",
    "starlight",
    "spacewalk",
    "stardust",
];

/// A name no running timer has: `base` itself if given and free (a preset's
/// name, e.g. `pomodoro`), else `base` with a random adjective
/// (`eager-pomodoro`); without `base`, adjective and noun (`eager-comet`).
pub fn free_name(rng: &mut impl rand::Rng, base: Option<&str>) -> String {
    pick_name(rng, base, |name| running_pid(name).is_some())
}

/// `free_name` with the "is this name in use?" check passed in.
fn pick_name(rng: &mut impl rand::Rng, base: Option<&str>, taken: impl Fn(&str) -> bool) -> String {
    use rand::seq::IndexedRandom;
    let base = base.and_then(slug);
    if let Some(b) = &base
        && !taken(b)
    {
        return b.clone();
    }
    let mut pick = || {
        let adjective = ADJECTIVES.choose(rng).copied().unwrap_or("quick");
        let noun = match &base {
            Some(b) => b.as_str(),
            None => NOUNS.choose(rng).copied().unwrap_or("timer"),
        };
        format!("{adjective}-{noun}")
    };
    // Enough combinations that 20 tries only fail with dozens of timers running.
    for _ in 0..20 {
        let name = pick();
        if !taken(&name) {
            return name;
        }
    }
    format!("{}-{}", pick(), std::process::id())
}

/// The PID of a running timer called `name` (compared like socket names, so
/// `Tea` is `tea`). Sockets of timers that died don't count and are removed.
pub fn running_pid(name: &str) -> Option<u32> {
    sockets(Some(name)).into_iter().find_map(|path| {
        let (_, pid) = sock_name_and_pid(&path)?;
        if UnixStream::connect(&path).is_ok() {
            Some(pid)
        } else {
            let _ = std::fs::remove_file(&path);
            None
        }
    })
}

/// A tidy timer name from free text such as a title: `Tea break` →
/// `tea-break`. `None` when nothing usable is left. At most 32 characters.
pub fn slug(text: &str) -> Option<String> {
    let s = sanitize(text);
    let mut out = String::new();
    for part in s.split('-').filter(|p| !p.is_empty()) {
        if out.len() + part.len() + 1 > 32 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(part);
    }
    (!out.is_empty()).then_some(out)
}

/// Socket names only use a safe subset of characters.
pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if s.is_empty() { "tminus".into() } else { s }
}

/// Quote `s` as a JSON string.
pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One request from a client: its command line and the connection to answer on.
pub struct Request {
    pub line: String,
    pub stream: UnixStream,
}

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    followers: Vec<UnixStream>,
    last_sent: String,
}

/// The socket directory, made if missing: ours, and private.
fn make_socket_dir() -> io::Result<PathBuf> {
    let dir = socket_dir();
    std::fs::create_dir_all(&dir)?;
    // Before the chmod, which would follow a symlink.
    check_owner(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Wait for and hold the lock on timer names, until the file is dropped.
pub fn lock_names() -> io::Result<File> {
    let file = File::create(make_socket_dir()?.join("names.lock"))?;
    // SAFETY: `file` is an open descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
        Ok(file)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether a socket for `name` fits the system's limit on socket paths,
/// whatever the PID (4194304 is Linux's largest).
pub fn name_fits(name: &str) -> bool {
    SocketAddr::from_pathname(socket_dir().join(format!("{}.4194304.sock", sanitize(name)))).is_ok()
}

impl Server {
    pub fn start(name: &str) -> io::Result<Server> {
        let dir = make_socket_dir()?;
        let path = dir.join(format!("{}.{}.sock", sanitize(name), std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Server {
            listener,
            path,
            followers: vec![],
            last_sent: String::new(),
        })
    }

    /// Accept pending connections and read each one's request line.
    pub fn accept(&mut self) -> Vec<Request> {
        let mut out = vec![];
        while let Ok((stream, _)) = self.listener.accept() {
            // Clients send their line right away; don't let a silent one stall us.
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
            let mut line = String::new();
            if let Ok(reader) = stream.try_clone()
                && BufReader::new(reader).read_line(&mut line).is_ok()
            {
                out.push(Request {
                    line: line.trim().to_string(),
                    stream,
                });
            }
        }
        out
    }

    /// Keep `stream` and send it every status change from now on.
    pub fn follow(&mut self, mut stream: UnixStream, status: &str) {
        if writeln!(stream, "{status}").is_ok() {
            self.followers.push(stream);
        }
    }

    /// Send `status` to followers if it changed; drops ones that went away.
    pub fn publish(&mut self, status: &str) {
        if status == self.last_sent {
            return;
        }
        self.last_sent = status.to_string();
        self.followers.retain_mut(|s| writeln!(s, "{status}").is_ok());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `dir` must be a real directory (not a symlink) of this user's. In the
/// shared `/tmp` (no `$XDG_RUNTIME_DIR`, e.g. on macOS) another user could
/// have made it first and answer as a timer, even to `t- ctl attach`, which
/// runs the command line it is sent.
fn check_owner(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir)?;
    // SAFETY: getuid has no preconditions and cannot fail.
    if meta.is_dir() && meta.uid() == unsafe { libc::getuid() } {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} isn't a directory of this user's", dir.display()),
        ))
    }
}

/// Timer sockets (optionally only those named `name`), newest first.
fn sockets(name: Option<&str>) -> Vec<PathBuf> {
    let want = name.map(sanitize);
    let dir = socket_dir();
    if check_owner(&dir).is_err() {
        return vec![];
    }
    let Ok(dir) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut socks: Vec<(std::time::SystemTime, PathBuf)> = dir
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let Some((sock_name, _pid)) = sock_name_and_pid(p) else {
                return false;
            };
            want.as_deref().is_none_or(|w| w == sock_name)
        })
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    socks.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    socks.into_iter().map(|(_, path)| path).collect()
}

/// Connect to the newest live timer (named `name`, if given), returning the
/// socket's path too (which names the timer). Sockets left behind by timers
/// that died are removed on the way.
fn connect_path(name: Option<&str>) -> Option<(UnixStream, PathBuf)> {
    for path in sockets(name) {
        match UnixStream::connect(&path) {
            Ok(s) => return Some((s, path)),
            Err(_) => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    None
}

fn sock_name_and_pid(p: &Path) -> Option<(String, u32)> {
    let stem = p.file_name()?.to_str()?.strip_suffix(".sock")?;
    let (name, pid) = stem.rsplit_once('.')?;
    Some((name.to_string(), pid.parse().ok()?))
}

/// Send one request and return the first reply line.
pub fn request(stream: &mut UnixStream, line: &str) -> io::Result<String> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{line}")?;
    let mut reply = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut reply)?;
    // Only the line ending: `info` replies can end in an empty, tab-separated field.
    Ok(reply.trim_end_matches(['\n', '\r']).to_string())
}

/// `t- ctl status [--follow]`: print status JSON. Following never ends on its
/// own: it reconnects whenever a timer (re)appears, printing the idle line
/// in between, which is what a Waybar `exec` module wants. Without `name` it
/// follows the newest timer, moving on as soon as a newer one starts.
pub fn status(name: Option<&str>, follow: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if !follow {
        let line = match connect_path(name) {
            Some((mut s, _)) => request(&mut s, "status")?,
            None => IDLE_JSON.to_string(),
        };
        return writeln!(out, "{line}");
    }
    let mut last = String::new();
    let mut emit = |line: &str| -> io::Result<()> {
        if line != last {
            writeln!(out, "{line}")?;
            out.flush()?;
            last = line.to_string();
        }
        Ok(())
    };
    loop {
        let mut newer = false;
        // A timer may quit right after we connect: look again, don't end.
        // Wake up every second even without news, to look for a newer timer.
        if let Some((mut s, path)) = connect_path(name)
            && writeln!(s, "follow").is_ok()
            && s.set_read_timeout(Some(Duration::from_secs(1))).is_ok()
        {
            let mut reader = BufReader::new(s);
            let mut buf = Vec::new();
            let mut checked = std::time::Instant::now();
            loop {
                match reader.read_until(b'\n', &mut buf) {
                    Ok(_) if buf.ends_with(b"\n") => {
                        emit(String::from_utf8_lossy(&buf).trim_end())?;
                        buf.clear();
                    }
                    // A timeout keeps what was read so far in `buf`.
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                    // The timer quit (or the connection broke).
                    Ok(_) | Err(_) => break,
                }
                // A running timer sends a line every second, so look for a newer
                // one here, after lines and timeouts alike, about once a second.
                if name.is_none() && checked.elapsed() >= Duration::from_secs(1) {
                    checked = std::time::Instant::now();
                    if sockets(None).first().is_some_and(|p| *p != path) {
                        newer = true;
                        break;
                    }
                }
            }
        }
        // Moving on to another timer (a newer one, or one still running after
        // this one quit): no idle line in between, so a bar doesn't flicker.
        if newer || !sockets(name).is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        } else {
            emit(IDLE_JSON)?;
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// One running timer, as `t- ctl list` shows it.
#[derive(Debug, PartialEq, Eq)]
struct Listed {
    name: String,
    pid: u32,
    /// From the timer's `info` reply; `None` for a timer too old to know it.
    info: Option<[String; 5]>,
}

impl Listed {
    /// Mode, state, clock, title and sequence position, `?` when unknown.
    fn fields(&self) -> [&str; 5] {
        match &self.info {
            Some([mode, state, clock, title, seg]) => [mode, state, clock, title, seg],
            None => ["?", "?", "", "(older t-, try t- ctl status)", ""],
        }
    }
}

/// Parse an `info` reply (see `App::info_line`).
fn parse_info(line: &str) -> Option<[String; 5]> {
    if line.starts_with("error: ") {
        return None;
    }
    let fields: Vec<String> = line.split('\t').map(str::to_string).collect();
    fields.try_into().ok()
}

/// Every live timer (named `name`, if given), newest first.
fn running(name: Option<&str>) -> Vec<Listed> {
    sockets(name)
        .into_iter()
        .filter_map(|path| {
            let (name, pid) = sock_name_and_pid(&path)?;
            let Ok(mut s) = UnixStream::connect(&path) else {
                let _ = std::fs::remove_file(&path);
                return None;
            };
            // A timer that is quitting takes the connection but closes it
            // without a word: it's gone. An older t- answers, with an error.
            let reply = request(&mut s, "info").ok().filter(|r| !r.is_empty())?;
            let info = parse_info(&reply);
            Some(Listed { name, pid, info })
        })
        .collect()
}

/// Names of the running timers, newest first, each with a short description
/// (`headless, paused 02:59 · tea`), for shell completion of `t- ctl -n`.
pub fn names_for_completion() -> Vec<(String, String)> {
    running(None)
        .into_iter()
        .map(|t| {
            let [mode, state, clock, title, seg] = t.fields();
            let mut help = format!("{mode}, {state} {clock}").trim_end().to_string();
            for extra in [title, seg] {
                if !extra.is_empty() {
                    help += " · ";
                    help += extra;
                }
            }
            (t.name, help)
        })
        .collect()
}

/// `t- ctl list [--json]`: a table (or JSON array) of the running timers.
/// The newest is marked: it's the one `t- ctl` acts on without `--name`.
fn list(name: Option<&str>, json: bool) -> io::Result<()> {
    let timers = running(name);
    let mut out = io::stdout().lock();
    if json {
        let items: Vec<String> = timers
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let [mode, state, clock, title, seg] = t.fields();
                format!(
                    r#"{{"name":{},"pid":{},"mode":{},"state":{},"clock":{},"title":{},"segment":{},"default":{}}}"#,
                    json_str(&t.name),
                    t.pid,
                    json_str(mode),
                    json_str(state),
                    json_str(clock),
                    json_str(title),
                    json_str(seg),
                    i == 0
                )
            })
            .collect();
        return writeln!(out, "[{}]", items.join(","));
    }
    if timers.is_empty() {
        return writeln!(out, "no running timer");
    }
    let header = ["NAME", "PID", "MODE", "STATE", "CLOCK", "TITLE"];
    let rows: Vec<[String; 6]> = timers
        .iter()
        .map(|t| {
            let [mode, state, clock, title, seg] = t.fields();
            let title = match (title, seg) {
                (t, "") => t.to_string(),
                ("", s) => s.to_string(),
                (t, s) => format!("{t} · {s}"),
            };
            [
                t.name.clone(),
                t.pid.to_string(),
                mode.into(),
                state.into(),
                clock.into(),
                title,
            ]
        })
        .collect();
    let width = |col: usize| {
        rows.iter()
            .map(|r| r[col].chars().count())
            .chain([header[col].len()])
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..header.len()).map(width).collect();
    let line = |marker: &str, cells: &[&str]| {
        let mut l = String::from(marker);
        for (i, cell) in cells.iter().enumerate() {
            if i + 1 == cells.len() {
                l += cell;
            } else {
                let _ = write!(l, "{cell:w$}  ", w = widths[i]);
            }
        }
        l.trim_end().to_string()
    };
    writeln!(out, "{}", line("  ", &header))?;
    for (i, r) in rows.iter().enumerate() {
        let cells: Vec<&str> = r.iter().map(String::as_str).collect();
        writeln!(out, "{}", line(if i == 0 { "* " } else { "  " }, &cells))?;
    }
    Ok(())
}

/// `t- ctl pause|resume|stop --all`: send `line` to every running timer and
/// say which ones it reached (`done` is the past tense: `paused`).
fn on_all(line: &str, done: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let mut found = false;
    for path in sockets(None) {
        let Some((name, pid)) = sock_name_and_pid(&path) else {
            continue;
        };
        let Ok(mut s) = UnixStream::connect(&path) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        found = true;
        match request(&mut s, line) {
            Ok(reply) if reply == "ok" => writeln!(out, "{done} {name} (pid {pid})")?,
            Ok(reply) => writeln!(out, "couldn't {line} {name} (pid {pid}): {reply}")?,
            Err(e) => writeln!(out, "couldn't {line} {name} (pid {pid}): {e}")?,
        }
    }
    if !found {
        writeln!(out, "no running timer")?;
    }
    Ok(())
}

/// `t- ctl ...`: send a command and report the reply, or for `status` and
/// `list`, print what was asked for. Returns success.
pub fn ctl(name: Option<&str>, command: &crate::cli::CtlCommand) -> Result<(), String> {
    use crate::cli::CtlCommand;
    if let CtlCommand::Attach { take } = command {
        return attach(name, *take);
    }
    let printed = match command {
        CtlCommand::Status { follow } => Some(status(name, *follow)),
        CtlCommand::List { json } => Some(list(name, *json)),
        CtlCommand::Pause { all: true } | CtlCommand::Resume { all: true } | CtlCommand::Stop { all: true }
            if name.is_some() =>
        {
            return Err("--all acts on every timer; leave out --name (or --all)".into());
        }
        CtlCommand::Pause { all: true } => Some(on_all("pause", "paused")),
        CtlCommand::Resume { all: true } => Some(on_all("resume", "resumed")),
        CtlCommand::Stop { all: true } => Some(on_all("stop", "stopped")),
        _ => None,
    };
    if let Some(result) = printed {
        return match result {
            // A pipe reader (`| head`, or Waybar) went away; nothing to report.
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let line = command.line()?;
    let (mut s, path) = connect_path(name).ok_or_else(|| match name {
        Some(n) => format!("no running timer called `{n}`"),
        None => "no running timer".to_string(),
    })?;
    let reply = request(&mut s, &line).map_err(|e| e.to_string())?;
    if let Some(e) = reply.strip_prefix("error: ") {
        return Err(e.to_string());
    }
    // Say which timer it reached: without --name, the newest of maybe several.
    if let Some((timer, pid)) = sock_name_and_pid(&path) {
        println!("{} (pid {pid})", command.done(&timer));
    }
    Ok(())
}

/// The reply to `state` and `handover`: `state` (see `App::handover_state`), then this
/// process's command line, each argument hex-encoded (so tabs, newlines and
/// non-UTF-8 bytes survive), all tab-separated. `args` are this process's
/// arguments (without the program name). `--headless` is left out: the point
/// is to get a window. So are `--view` and `--resume-state` from an earlier
/// attach: the new process gets fresh ones, which these would override. A
/// fresh `--cwd` goes first, as the arguments may hold relative paths.
pub fn handover_reply(state: &str, args: impl IntoIterator<Item = OsString>) -> String {
    const WITH_VALUE: [&str; 3] = ["--view", "--resume-state", "--cwd"];
    let mut out = state.to_string();
    if let Ok(dir) = std::env::current_dir() {
        let _ = write!(out, "\t{}\t{}", to_hex(OsStr::new("--cwd")), to_hex(dir.as_os_str()));
    }
    let mut options = true;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if options {
            if arg == "--headless" {
                continue;
            }
            if WITH_VALUE.iter().any(|o| arg == *o) {
                args.next();
                continue;
            }
            let joined = arg.to_str().is_some_and(|a| {
                WITH_VALUE
                    .iter()
                    .any(|o| a.strip_prefix(o).is_some_and(|v| v.starts_with('=')))
            });
            if joined {
                continue;
            }
        }
        if arg == "--" {
            options = false;
        }
        out.push('\t');
        out += &to_hex(&arg);
    }
    out
}

fn to_hex(arg: &OsStr) -> String {
    arg.as_bytes().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn from_hex(s: &str) -> Option<OsString> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()
        .map(OsString::from_vec)
}

/// Split a `handover` reply into the state and the command line.
fn parse_handover(reply: &str) -> Option<(String, Vec<OsString>)> {
    let mut fields = reply.split('\t');
    let state = fields.next().filter(|s| !s.is_empty())?.to_string();
    let args = fields.map(from_hex).collect::<Option<Vec<_>>>()?;
    Some((state, args))
}

/// The state part of a timer's `state` reply, for a viewer to keep in step;
/// `None` once the timer is gone.
pub fn fetch_state(name: &str) -> Option<String> {
    let (mut s, _) = connect_path(Some(name))?;
    let reply = request(&mut s, "state").ok()?;
    parse_handover(&reply).map(|(state, _)| state)
}

/// Send a command line to the timer called `name`, best effort (a viewer's
/// keys; the next `fetch_state` shows the result).
pub fn send(name: &str, line: &str) {
    if let Some((mut s, _)) = connect_path(Some(name)) {
        let _ = request(&mut s, line);
    }
}

/// `t- ctl attach`: show a timer in this terminal. Its command line (and
/// config, read again) starts a window here, carrying on from its state:
/// as a viewer (`--view`) that keeps in step with the timer and sends it
/// the keys that change it, or, with `--take`, as the timer itself: a
/// `--headless` timer hands over and quits, and this one takes its name.
fn attach(name: Option<&str>, take: bool) -> Result<(), String> {
    if !io::stdout().is_terminal() {
        return Err("`attach` shows the timer in this terminal; run it in one".into());
    }
    // The window reads keys from here; find out before a timer hands over.
    File::open("/dev/tty").map_err(|e| format!("`attach` needs a terminal to read keys from (/dev/tty: {e})"))?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // The timer's command line, carrying on as `role`. Our arguments go ahead
    // of the old ones, so a `--` among them can't swallow these.
    let window = |extra: &[&str], role: &str, timer: &str, state: &str, args: &[OsString]| {
        let mut c = std::process::Command::new(&exe);
        c.arg0("t-")
            .args(extra)
            .args(["--no-headless", role, timer, "--resume-state", state])
            .args(args);
        c
    };
    let (timer, mut state, mut args) = ask_state(name, "state")?;
    if take {
        // The timer quits once it has handed over, so first make sure its
        // command line still starts here: the config may have changed since
        // (a preset, a theme), or an `--until` date passed. As a viewer, since
        // the timer still holds its name.
        let checked = window(&["--check"], "--view", &timer, &state, &args)
            .status()
            .map_err(|e| e.to_string())?;
        if !checked.success() {
            return Err(format!("`{timer}` can't start here (see above); it keeps running"));
        }
        (_, state, args) = ask_state(Some(&timer), "handover")?;
        // The old process quits right after replying; its name must be free first.
        let deadline = Instant::now() + Duration::from_secs(3);
        while running_pid(&timer).is_some() {
            if Instant::now() > deadline {
                return Err(format!("`{timer}` didn't hand over (still running)"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let role = if take { "--name" } else { "--view" };
    let err = window(&[], role, &timer, &state, &args).exec();
    Err(format!("can't start the timer's window: {err}"))
}

/// Ask a timer for `state` or `handover`: its name, state and command line.
fn ask_state(name: Option<&str>, line: &str) -> Result<(String, String, Vec<OsString>), String> {
    let (mut s, path) = connect_path(name).ok_or_else(|| match name {
        Some(n) => format!("no running timer called `{n}`"),
        None => "no running timer".to_string(),
    })?;
    let (timer, _) = sock_name_and_pid(&path).ok_or("can't tell the timer's name")?;
    let reply = request(&mut s, line).map_err(|e| e.to_string())?;
    if let Some(e) = reply.strip_prefix("error: ") {
        if e.starts_with("unknown command") {
            return Err(format!(
                "`{timer}` runs an older t- that can't be attached; start it again"
            ));
        }
        return Err(e.to_string());
    }
    let (state, args) = parse_handover(&reply).ok_or("garbled reply from the timer")?;
    Ok((timer, state, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handover_replies_round_trip() {
        let args = [
            "25m:work 5m:break".into(),
            String::new(),
            "-t".into(),
            "tabs\tand\nlines".into(),
        ];
        let mut reply = "1 2 3 4 0 0".to_string();
        for a in &args {
            reply.push('\t');
            reply += &to_hex(OsStr::new(a));
        }
        let (state, back) = parse_handover(&reply).unwrap();
        assert_eq!(state, "1 2 3 4 0 0");
        assert_eq!(back, args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(parse_handover("1 2 3 4 0 0").unwrap().1, Vec::<OsString>::new());
        assert_eq!(parse_handover("1 2 3 4 0 0\tzz"), None);
        assert_eq!(parse_handover("1 2 3 4 0 0\tabc"), None);
        assert_eq!(parse_handover(""), None);
    }

    #[test]
    fn handover_leaves_out_what_the_new_process_replaces() {
        let args = [
            "--headless",
            "--view",
            "old",
            "--resume-state",
            "1 2",
            "--resume-state=3 4",
            "--cwd",
            "/old",
            "-n",
            "tea",
            "--",
            "--view",
        ];
        let reply = handover_reply("S", args.iter().map(OsString::from));
        let (_, back) = parse_handover(&reply).unwrap();
        // After `--` nothing is an option any more.
        let cwd = std::env::current_dir().unwrap().into_os_string();
        assert_eq!(back[..2], ["--cwd".into(), cwd]);
        assert_eq!(back[2..], ["-n", "tea", "--", "--view"].map(OsString::from));
    }

    #[test]
    fn socket_dir_must_be_our_own() {
        let dir = std::env::temp_dir().join(format!("tminus-owner-{}", std::process::id()));
        let link = dir.with_extension("link");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(check_owner(&dir).is_ok());
        assert!(check_owner(&link).is_err(), "a symlink, maybe someone else's");
        // SAFETY: getuid has no preconditions and cannot fail.
        if unsafe { libc::getuid() } != 0 {
            assert!(check_owner(Path::new("/")).is_err(), "root's");
        }
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn helpers() {
        assert_eq!(sanitize("Deep Work!"), "deep-work-");
        assert_eq!(sanitize(""), "tminus");
        assert_eq!(json_str("a \"b\"\\\n"), r#""a \"b\"\\\n""#);
        assert_eq!(
            sock_name_and_pid(Path::new("/x/focus.123.sock")),
            Some(("focus".into(), 123))
        );
        assert_eq!(sock_name_and_pid(Path::new("/x/other")), None);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Tea break").as_deref(), Some("tea-break"));
        assert_eq!(slug("Deep Work").as_deref(), Some("deep-work"));
        assert_eq!(slug("pomodoro").as_deref(), Some("pomodoro"));
        assert_eq!(slug("!? --"), None);
        assert_eq!(
            slug("a very long title that goes on and on and on").as_deref(),
            Some("a-very-long-title-that-goes-on")
        );
    }

    #[test]
    fn names_for_unnamed_timers() {
        // Every generated name is already a valid socket name.
        for words in [ADJECTIVES, NOUNS] {
            for w in words {
                assert_eq!(sanitize(w), *w);
            }
        }
        let rng = &mut rand::rng();
        let none_taken = |_: &str| false;
        let name = pick_name(rng, None, none_taken);
        let (adjective, noun) = name.split_once('-').unwrap();
        assert!(ADJECTIVES.contains(&adjective) && NOUNS.contains(&noun), "{name}");
        // A preset's name (made socket-safe) while it's free...
        assert_eq!(pick_name(rng, Some("Deep Work"), none_taken), "deep-work");
        // ...then with an adjective in front.
        let name = pick_name(rng, Some("pomodoro"), |n| n == "pomodoro");
        let (adjective, rest) = name.split_once('-').unwrap();
        assert!(ADJECTIVES.contains(&adjective) && rest == "pomodoro", "{name}");
    }

    #[test]
    fn info_replies() {
        let fields = parse_info("headless\trunning\t02:41\ttea\t").unwrap();
        assert_eq!(fields[0], "headless");
        let t = Listed {
            name: "tea".into(),
            pid: 1,
            info: Some(fields),
        };
        assert_eq!(t.fields(), ["headless", "running", "02:41", "tea", ""]);
        // A timer from before `info` existed answers with an error.
        assert_eq!(parse_info("error: unknown command `info` (try ...)"), None);
        assert_eq!(parse_info("too\tfew"), None);
        // An empty last field (no sequence) still counts.
        assert!(parse_info("window\trunning\t25:00\tdeep work\t").is_some());
    }

    #[test]
    fn server_round_trip() {
        let dir = std::env::temp_dir().join(format!("tminus-test-{}", std::process::id()));
        // SAFETY: tests touching XDG_RUNTIME_DIR are limited to this one.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
        let mut server = Server::start("unit test").unwrap();
        let client = std::thread::spawn(|| {
            let (mut s, _) = connect_path(Some("unit test")).expect("socket found");
            request(&mut s, "toggle").unwrap()
        });
        let mut reqs = vec![];
        for _ in 0..200 {
            reqs = server.accept();
            if !reqs.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut req = reqs.pop().expect("request received");
        assert_eq!(req.line, "toggle");
        writeln!(req.stream, "ok").unwrap();
        assert_eq!(client.join().unwrap(), "ok");
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
