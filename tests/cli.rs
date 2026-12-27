//! The command line, run as a real process. Nothing here changes the machine.
mod common;
use common::*;
use std::{fs, process::{Command, Output}};

fn wasabi(args: &[&str]) -> Output {
    Command::new(WASABI).args(args).output().expect("run wasabi")
}
fn out(o: &Output) -> String { String::from_utf8_lossy(&o.stdout).into_owned() }
fn err(o: &Output) -> String { String::from_utf8_lossy(&o.stderr).into_owned() }

#[test]
fn help_lists_every_command() {
    let o = wasabi(&["--help"]);
    assert!(o.status.success());
    let text = out(&o);
    for command in ["serve", "doctor", "setup", "uninstall", "add", "reload", "list", "report", "prune", "exec", "test"] {
        assert!(text.contains(command), "{command} missing from --help:\n{text}");
    }
    assert!(!text.contains("inventory"), "internal commands stay hidden");
}

#[test]
fn version_and_per_command_help_work() {
    assert!(out(&wasabi(&["--version"])).starts_with("wasabi"));
    let report = out(&wasabi(&["report", "--help"]));
    for section in ["storage", "images", "containers", "folders", "memory", "languages", "disk"] {
        assert!(report.contains(section), "{section} missing:\n{report}");
    }
}

#[test]
fn usage_errors_exit_with_2() {
    for args in [&["add"][..], &["frobnicate"], &["report", "nonsense"], &[], &["exec"], &["exec", "-e", "x"],
        &["exec", "f.py", "-e", "x", "-l", "py"], &["test"], &["exec", "f.py", "--stdin", "a", "--stdin-file", "b"]] {
        let o = wasabi(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", err(&o));
    }
}

#[test]
fn serve_with_a_missing_config_fails_with_a_message() {
    let o = wasabi(&["serve", "-c", "/no/such/config.toml"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("Error"), "{}", err(&o));
}

#[test]
fn doctor_reports_a_missing_config_and_fails() {
    let o = wasabi(&["doctor", "-c", "/no/such/config.toml"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("[FAIL]"), "{}", out(&o));
}

#[test]
fn doctor_help_mentions_running_as_the_service_user() {
    let text = out(&wasabi(&["doctor", "--help"]));
    assert!(text.contains("--as-service"), "{text}");
}

#[test]
fn dry_runs_print_a_plan_and_change_nothing() {
    for command in ["setup", "uninstall"] {
        let o = wasabi(&[command, "--dry-run", "-c", "config.toml"]);
        assert!(o.status.success(), "{command}: {}", err(&o));
        let text = out(&o);
        assert!(text.starts_with("Dry run: nothing will be changed."), "{text}");
        assert!(text.contains("[todo]") || text.contains("[skip]"), "{text}");
    }
}

#[test]
fn list_logic_shows_installed_missing_and_disabled_languages() {
    let tmp = TempDir::new("wasabi-cli");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("languages")).expect("dir");
    fs::write(dir.join("languages/a.toml"), manifest("alpha", "1", "")).expect("manifest");
    fs::write(dir.join("languages/b.toml"), manifest("beta", "2", "enabled = false\n")).expect("manifest");
    let run = |engine: &str| {
        let config = dir.join(format!("{engine}.toml"));
        fs::write(&config, config_text(&Settings::default(), 0, &dir, engine)).expect("config");
        out(&wasabi(&["inventory", "-c", config.to_str().expect("utf8")]))
    };
    let present = run("true");
    assert!(present.contains("alpha") && present.contains("installed") && !present.contains("NOT INSTALLED"), "{present}");
    assert!(present.contains("beta") && present.contains("disabled"), "{present}");
    let absent = run("false");
    assert!(absent.contains("NOT INSTALLED"), "{absent}");
}

#[test]
fn inventory_rejects_an_invalid_manifest_set() {
    let tmp = TempDir::new("wasabi-cli");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("languages")).expect("dir");
    fs::write(dir.join("languages/bad.toml"), "name = 1").expect("manifest");
    let config = dir.join("config.toml");
    fs::write(&config, config_text(&Settings::default(), 0, &dir, "true")).expect("config");
    let o = wasabi(&["inventory", "-c", config.to_str().expect("utf8")]);
    assert!(!o.status.success());
    assert!(err(&o).contains("bad.toml"), "{}", err(&o));
}
