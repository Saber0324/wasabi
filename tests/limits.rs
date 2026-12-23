//! Timeouts, output caps, resource limits, admission control and cleanup.
mod common;
use common::*;
use std::{
    thread,
    time::{Duration, Instant},
};

fn sh(settings: Settings, extra: &str) -> Server {
    Server::start(settings, &[("sh.toml", manifest("sh", "1", extra))])
}

#[test]
fn the_run_timeout_kills_a_runaway_program() {
    let s = sh(Settings { run_timeout_ms: 500, ..Settings::default() }, "");
    let began = Instant::now();
    let j = s.execute("sh", "exec sleep 5").json();
    assert!(began.elapsed() < Duration::from_secs(3), "took {:?}", began.elapsed());
    assert!(j["run"]["code"].is_null());
    assert_eq!(j["run"]["signal"], "SIGKILL");
}

#[test]
fn a_language_can_set_its_own_run_timeout() {
    let s = sh(Settings::default(), "run_timeout_ms = 300\n");
    let began = Instant::now();
    let j = s.execute("sh", "exec sleep 5").json();
    assert!(began.elapsed() < Duration::from_secs(2), "took {:?}", began.elapsed());
    assert_eq!(j["run"]["signal"], "SIGKILL");
}

#[test]
fn partial_output_survives_a_timeout() {
    let s = sh(Settings { run_timeout_ms: 500, ..Settings::default() }, "");
    let j = s.execute("sh", "echo before; exec sleep 5").json();
    assert_eq!(j["run"]["stdout"], "before\n");
    assert_eq!(j["run"]["signal"], "SIGKILL");
}

#[test]
fn output_is_capped_per_stream() {
    let s = sh(Settings { max_output_bytes: 1000, ..Settings::default() }, "");
    let j = s.execute("sh", "yes x | head -c 100000; yes y | head -c 100000 >&2").json();
    assert_eq!(j["run"]["stdout"].as_str().map(str::len), Some(1000));
    assert_eq!(j["run"]["stderr"].as_str().map(str::len), Some(1000));
}

#[test]
fn an_endless_flood_is_cut_off_at_the_timeout() {
    let s = sh(Settings { max_output_bytes: 5000, run_timeout_ms: 500, ..Settings::default() }, "");
    let began = Instant::now();
    let j = s.execute("sh", "while true; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; done").json();
    assert!(began.elapsed() < Duration::from_secs(4), "took {:?}", began.elapsed());
    assert_eq!(j["run"]["stdout"].as_str().map(str::len), Some(5000));
    assert_eq!(j["run"]["signal"], "SIGKILL");
}

#[test]
fn default_limits_are_applied_to_the_scope() {
    let s = sh(Settings::default(), "");
    s.execute("sh", "true");
    let scopes = s.scopes();
    for property in ["MemoryMax=256M", "MemorySwapMax=0", "CPUQuota=100%", "TasksMax=256", "--user", "--scope"] {
        assert!(scopes.contains(property), "{property} missing from {scopes}");
    }
}

#[test]
fn per_language_limits_override_the_defaults() {
    let s = sh(Settings::default(), "memory_mib = 1024\ncpus = \"2.5\"\n");
    s.execute("sh", "true");
    let scopes = s.scopes();
    assert!(scopes.contains("MemoryMax=1024M") && scopes.contains("CPUQuota=250%"), "{scopes}");
}

#[test]
fn every_container_is_removed_however_the_request_ends() {
    let broken = manifest("broken", "1", "").replace("localhost/fake:ok", "localhost/brokenstart:1");
    let s = Server::start(Settings { run_timeout_ms: 400, ..Settings::default() },
        &[("sh.toml", manifest("sh", "1", "")), ("b.toml", broken)]);
    s.execute("sh", "echo fine");
    s.execute("sh", "exit 7");
    s.execute("sh", "exit 137");
    s.execute("sh", "exec sleep 5");
    s.execute("broken", "echo never");
    s.assert_no_leftovers();
    assert!(s.container_log().iter().filter(|l| l.starts_with("start ")).count() >= 4);
}

#[test]
fn containers_are_removed_with_an_immediate_kill() {
    let s = sh(Settings::default(), "");
    s.execute("sh", "true");
    assert!(s.container_log().iter().any(|l| l.starts_with("rm ")));
}

// --- admission control ------------------------------------------------------------------

#[test]
fn a_full_queue_is_a_clean_503() {
    let s = sh(Settings { max_concurrent: 1, queue_capacity: 0, ..Settings::default() }, "");
    let port = s.port;
    let slow = thread::spawn(move || execute_on(port, "sh", "sleep 2; echo slow"));
    thread::sleep(Duration::from_millis(600));
    let r = s.execute("sh", "echo second");
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.json()["message"].as_str().unwrap_or("").contains("queue full"));
    assert!(r.json()["request_id"].is_string());
    assert_eq!(slow.join().expect("thread").status, 200, "the running request is unaffected");
    assert_eq!(s.execute("sh", "echo after").status, 200, "and capacity returns afterwards");
}

#[test]
fn waiting_too_long_for_a_slot_is_a_503() {
    let s = sh(Settings { max_concurrent: 1, queue_capacity: 4, acquire_timeout_ms: 300, ..Settings::default() }, "");
    let port = s.port;
    let slow = thread::spawn(move || execute_on(port, "sh", "sleep 2"));
    thread::sleep(Duration::from_millis(600));
    let began = Instant::now();
    let r = s.execute("sh", "echo second");
    assert_eq!(r.status, 503);
    assert!(r.json()["message"].as_str().unwrap_or("").contains("busy"));
    assert!(began.elapsed() < Duration::from_secs(1), "gave up after the wait, not at the end: {:?}", began.elapsed());
    slow.join().expect("thread");
}

#[test]
fn a_waiting_request_runs_when_a_slot_frees_up() {
    let s = sh(Settings { max_concurrent: 1, queue_capacity: 4, acquire_timeout_ms: 5000, ..Settings::default() }, "");
    let port = s.port;
    let first = thread::spawn(move || execute_on(port, "sh", "sleep 1; echo first"));
    thread::sleep(Duration::from_millis(400));
    let second = s.execute("sh", "echo second");
    assert_eq!(second.status, 200);
    assert_eq!(second.json()["run"]["stdout"], "second\n");
    assert_eq!(first.join().expect("thread").json()["run"]["stdout"], "first\n");
}

#[test]
fn independent_requests_run_in_parallel() {
    let s = sh(Settings::default(), "");
    let port = s.port;
    let began = Instant::now();
    let jobs: Vec<_> = (0..4).map(|_| thread::spawn(move || execute_on(port, "sh", "sleep 1; echo done"))).collect();
    for job in jobs {
        assert_eq!(job.join().expect("thread").json()["run"]["stdout"], "done\n");
    }
    assert!(began.elapsed() < Duration::from_millis(3000), "ran one after another: {:?}", began.elapsed());
}

#[test]
fn runaway_programs_do_not_block_each_other_or_later_requests() {
    let s = sh(Settings { run_timeout_ms: 500, ..Settings::default() }, "");
    let port = s.port;
    let began = Instant::now();
    let jobs: Vec<_> = (0..4).map(|_| thread::spawn(move || execute_on(port, "sh", "while true; do :; done"))).collect();
    for job in jobs {
        assert_eq!(job.join().expect("thread").json()["run"]["signal"], "SIGKILL");
    }
    assert!(began.elapsed() < Duration::from_secs(4), "took {:?}", began.elapsed());
    let next = Instant::now();
    assert_eq!(s.execute("sh", "echo alive").json()["run"]["stdout"], "alive\n");
    assert!(next.elapsed() < Duration::from_secs(2));
    s.assert_no_leftovers();
}

#[test]
fn a_burst_gets_only_200_or_503_and_leaves_nothing_behind() {
    let s = sh(Settings { max_concurrent: 3, queue_capacity: 3, acquire_timeout_ms: 400, ..Settings::default() }, "");
    let port = s.port;
    let jobs: Vec<_> = (0..20).map(|_| thread::spawn(move || execute_on(port, "sh", "sleep 1").status)).collect();
    let statuses: Vec<u16> = jobs.into_iter().map(|j| j.join().expect("thread")).collect();
    assert!(statuses.iter().all(|s| *s == 200 || *s == 503), "{statuses:?}");
    assert!(statuses.contains(&200) && statuses.contains(&503), "{statuses:?}");
    s.assert_no_leftovers();
}
