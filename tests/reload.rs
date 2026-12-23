//! Hot reload of language manifests, and what happens to missing images.
mod common;
use common::*;
use std::{thread, time::Duration};

fn start() -> Server {
    Server::start(Settings::default(), &[("sh.toml", manifest("sh", "1", ""))])
}

#[test]
fn a_new_manifest_appears_after_sighup() {
    let s = start();
    assert_eq!(s.runtimes(), ["sh@1"]);
    s.write_manifest("lua.toml", &manifest("lua", "5.4", ""));
    assert_eq!(s.runtimes(), ["sh@1"], "nothing changes until the reload");
    s.hup();
    s.wait_for(5, "lua to appear", |s| s.runtimes().contains(&"lua@5.4".to_owned()));
    assert_eq!(s.execute("lua", "echo from-lua").json()["run"]["stdout"], "from-lua\n");
}

#[test]
fn a_changed_manifest_is_picked_up() {
    let s = start();
    s.write_manifest("sh.toml", &manifest("sh", "1", "aliases = [\"newalias\"]\n"));
    s.hup();
    s.wait_for(5, "the alias", |s| s.execute("newalias", "true").status == 200);
}

#[test]
fn a_removed_manifest_disappears() {
    let s = Server::start(Settings::default(), &[("a.toml", manifest("a", "1", "")), ("b.toml", manifest("b", "1", ""))]);
    s.remove_manifest("b.toml");
    s.hup();
    s.wait_for(5, "b to disappear", |s| s.runtimes() == ["a@1"]);
    assert_eq!(s.execute("b", "true").status, 400);
}

#[test]
fn an_invalid_manifest_changes_nothing_and_later_fixes_work() {
    let s = start();
    s.write_manifest("bad.toml", "name = 1\nthis is not toml");
    s.write_manifest("lua.toml", &manifest("lua", "5.4", ""));
    s.hup();
    s.wait_for(5, "the rejection in the log", |s| s.server_log().contains("reload rejected"));
    assert_eq!(s.runtimes(), ["sh@1"], "the old set stays, even the valid new file is not applied");
    assert_eq!(s.execute("sh", "echo still-works").json()["run"]["stdout"], "still-works\n");
    s.remove_manifest("bad.toml");
    s.hup();
    s.wait_for(5, "the fixed set", |s| s.runtimes() == ["lua@5.4", "sh@1"]);
}

#[test]
fn a_duplicate_alias_is_rejected_on_reload() {
    let s = start();
    s.write_manifest("dup.toml", &manifest("other", "1", "aliases = [\"sh\"]\n"));
    s.hup();
    s.wait_for(5, "the rejection", |s| s.server_log().contains("reload rejected"));
    assert_eq!(s.runtimes(), ["sh@1"]);
}

#[test]
fn requests_in_flight_survive_a_reload_that_removes_their_language() {
    let s = start();
    let port = s.port;
    let running = thread::spawn(move || execute_on(port, "sh", "sleep 1; echo finished"));
    thread::sleep(Duration::from_millis(400));
    s.remove_manifest("sh.toml");
    s.hup();
    s.wait_for(5, "sh to disappear", |s| s.runtimes().is_empty());
    let r = running.join().expect("thread");
    assert_eq!((r.status, r.json()["run"]["stdout"].as_str().map(str::to_owned)), (200, Some("finished\n".into())));
}

#[test]
fn startup_refuses_an_invalid_manifest() {
    let r = Server::try_start(Settings::default(), &[("bad.toml", "name = 1".into())]);
    assert!(r.is_err(), "the service must not start with a broken language set");
}

#[test]
fn a_language_whose_image_vanishes_is_hidden_until_it_returns() {
    let s = start();
    assert_eq!(s.runtimes(), ["sh@1"]);
    s.set_uninstalled(&["localhost/fake:ok"]);
    s.hup();
    s.wait_for(5, "sh to be hidden", |s| s.runtimes().is_empty());
    let r = s.execute("sh", "true");
    assert_eq!(r.status, 400);
    assert!(r.json()["message"].as_str().unwrap_or("").contains("not installed"));
    s.set_uninstalled(&[]);
    s.hup();
    s.wait_for(5, "sh to return", |s| s.runtimes() == ["sh@1"]);
    assert_eq!(s.execute("sh", "echo back").json()["run"]["stdout"], "back\n");
}

#[test]
fn a_disabled_language_is_hidden_and_unknown() {
    let s = Server::start(Settings::default(), &[("a.toml", manifest("a", "1", "enabled = false\n")), ("b.toml", manifest("b", "1", ""))]);
    assert_eq!(s.runtimes(), ["b@1"]);
    assert_eq!(s.execute("a", "true").json()["message"], "unknown runtime");
}

#[test]
fn a_higher_version_with_a_missing_image_does_not_hide_the_working_one() {
    let newer = manifest("sh", "2", "").replace("localhost/fake:ok", "localhost/missing:2");
    let s = Server::start(Settings::default(), &[("a.toml", manifest("sh", "1", "")), ("b.toml", newer)]);
    assert_eq!(s.execute("sh", "true").json()["version"], "1");
}
