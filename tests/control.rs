//! Timers as separate processes: names, `t- ctl attach`, what is started at
//! zero, and what reports hold.

use std::{
    io::{Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// A scratch folder with its own sockets, removed at the end. Right in `/tmp`,
/// as socket paths must be short.
struct Dir(PathBuf);

impl Dir {
    fn new(test: &str) -> Dir {
        let dir = PathBuf::from(format!("/tmp/tminus-{test}-{}", std::process::id()));
        for sub in ["a", "b", "bin"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // Errors without a terminal go to `notify-send`: keep them off the real desktop.
        script(&dir.join("bin/notify-send"), "");
        Dir(dir)
    }

    /// `t-` run in the subfolder `cwd`.
    fn cmd(&self, cwd: &str, args: &[&str]) -> Command {
        let path = std::env::var("PATH").unwrap_or_default();
        let mut c = Command::new(env!("CARGO_BIN_EXE_t-"));
        c.args(args)
            .current_dir(self.0.join(cwd))
            .env("XDG_RUNTIME_DIR", &self.0)
            .env("XDG_STATE_HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("TERM", "xterm-256color")
            .env("PATH", format!("{}:{path}", self.0.join("bin").display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    /// A headless timer in `a`, once it answers.
    fn headless(&self, name: &str, args: &[&str]) -> Running {
        let timer = Running(self.cmd("a", args).args(["--headless", "-n", name]).spawn().unwrap());
        assert!(wait_for(|| self.socket(name, &timer).exists()), "{name} started");
        timer
    }

    fn socket(&self, name: &str, timer: &Running) -> PathBuf {
        self.0.join(format!("tminus/{name}.{}.sock", timer.0.id()))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Killed at the end, also when the test fails.
struct Running(Child);

impl Running {
    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Start `cmd` in a new session on a new terminal, as a terminal window does.
fn in_terminal(mut cmd: Command) -> Running {
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid pointers; the name and settings may be null.
    let opened = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut size,
        )
    };
    assert_eq!(opened, 0);
    // SAFETY: openpty just opened both, and nothing else owns them.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    cmd.stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave);
    // SAFETY: only async-signal-safe calls between fork and exec.
    #[allow(
        clippy::cast_lossless,
        reason = "TIOCSCTTY is a u32 on macOS, already the right type on Linux"
    )]
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    // Keep reading, or the timer blocks writing.
    std::thread::spawn(move || {
        let mut master = std::fs::File::from(master);
        let mut buf = [0; 4096];
        while master.read(&mut buf).is_ok_and(|n| n > 0) {}
    });
    Running(child)
}

fn script(path: &Path, text: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn helpers_outlive_the_terminal() {
    let dir = Dir::new("exit");
    // With --exit the terminal goes away while the command still runs.
    let args = ["1s", "--exit", "--exec", "sleep 1; touch ran"];
    let _timer = in_terminal(dir.cmd("a", &args));
    assert!(wait_for(|| dir.0.join("a/ran").exists()));
}

#[test]
fn a_handover_nobody_receives_leaves_the_timer_running() {
    let dir = Dir::new("gone");
    let mut timer = dir.headless("tea", &["5m"]);
    let pid = timer.0.id() as i32;
    // Stopped, so the client is gone before the timer answers.
    // SAFETY: signals to our own child.
    unsafe { libc::kill(pid, libc::SIGSTOP) };
    let mut client = UnixStream::connect(dir.socket("tea", &timer)).unwrap();
    client.write_all(b"handover\n").unwrap();
    drop(client);
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGCONT) };
    std::thread::sleep(Duration::from_millis(500));
    assert!(timer.runs());
}

#[test]
fn attach_keeps_the_timers_folder() {
    let dir = Dir::new("cwd");
    script(&dir.0.join("a/done.sh"), "touch ran");
    std::fs::write(dir.0.join("a/ding.wav"), "").unwrap();
    script(&dir.0.join("bin/pw-play"), "");
    let mut timer = dir.headless("tea", &["3s", "--exec", "./done.sh", "--sound", "ding.wav"]);
    let mut taken = in_terminal(dir.cmd("b", &["ctl", "attach", "--take"]));
    assert!(wait_for(|| !timer.runs()), "handed over");
    assert!(wait_for(|| dir.0.join("a/ran").exists()));
    assert!(taken.runs());
}

#[test]
fn timers_started_together_get_one_name_each() {
    let dir = Dir::new("names");
    for _ in 0..5 {
        let start = || Running(dir.cmd("a", &["5m", "--headless", "-n", "tea"]).spawn().unwrap());
        let mut timers = [start(), start()];
        let mut running = || timers.iter_mut().filter_map(|t| t.runs().then_some(())).count();
        assert!(wait_for(|| running() < 2), "both are called tea");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(running(), 1);
    }
}

#[test]
fn reports_are_private() {
    let dir = Dir::new("report");
    std::fs::create_dir_all(dir.0.join("tminus")).unwrap();
    std::fs::write(dir.0.join("tminus/config.toml"), "exec = \"SECRET\"\n").unwrap();
    let args = ["5m", "--debug-report", "--exec", "SECRET", "--exec=SECRET", "-t", "tea"];
    let out = dir.cmd("a", &args).stdout(Stdio::piped()).output().unwrap();
    let path = String::from_utf8(out.stdout).unwrap();
    let report = std::fs::read_to_string(path.trim()).unwrap();
    assert!(!report.contains("SECRET"), "{report}");
    assert!(report.contains("--exec") && report.contains("tea"), "{report}");
    let mode = std::fs::metadata(path.trim()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
