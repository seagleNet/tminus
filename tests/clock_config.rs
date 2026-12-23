//! `clock = true` in the config: what a bare `t-` and a countdown on the
//! command line do (`main::parse_cli`), checked with `--check`.

use std::process::Command;

fn check(config: &str, args: &[&str]) -> (bool, String) {
    let path = std::env::temp_dir().join(format!("tminus-clock-config-{}.toml", std::process::id()));
    std::fs::write(&path, config).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_t-"))
        .arg("--config")
        .arg(&path)
        .arg("--check")
        .args(args)
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn config_clock_is_a_default() {
    let clock = "clock = true\n";
    assert!(check(clock, &[]).0, "bare t- is a clock");
    assert!(check(clock, &["5m"]).0, "a duration wins");
    assert!(check(clock, &["--until", "17:00"]).0, "--until wins");
    // A missing duration is never the config's fault.
    for (config, args) in [(clock, &["--no-clock"][..]), ("", &[]), ("theme = \"nord\"\n", &[])] {
        let (ok, err) = check(config, args);
        assert!(
            !ok && err.contains("DURATION") && !err.contains("in config"),
            "{config:?}: {err}"
        );
    }
    // A bad value next to `clock = true` is reported as itself.
    let (ok, err) = check("clock = true\ndecimals = 5\n", &[]);
    assert!(!ok && err.contains("decimals") && !err.contains("DURATION"), "{err}");
}
