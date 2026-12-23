//! What the service logs: one structured line per request, stage timings, error codes,
//! and what must never appear in the log.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{thread, time::Duration};

fn id_of(r: &Reply) -> String {
    r.header("x-request-id").expect("request id header").to_owned()
}

fn sh_server(settings: Settings) -> Server {
    Server::start(settings, &[("sh.toml", manifest("sh", "1", ""))])
}

fn number(event: &Value, field: &str) -> u64 {
    event[field].as_u64().unwrap_or_else(|| panic!("{field} missing or not a number in {event}"))
}

#[test]
fn every_log_line_is_one_json_object() {
    let s = sh_server(Settings::default());
    s.execute("sh", "echo hi");
    s.execute("nope", "x");
    let log = s.server_log();
    assert!(log.lines().count() >= 3, "{log}");
    for line in log.lines() {
        let event: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
        for field in ["timestamp", "level", "message"] {
            assert!(event.get(field).is_some(), "{field} missing: {line}");
        }
    }
}

#[test]
fn startup_says_what_is_running() {
    let s = Server::start(Settings::default(), &[("a.toml", manifest("a", "1", "")),
        ("b.toml", manifest("b", "1", "").replace("localhost/fake:ok", "localhost/missing:1"))]);
    let e = s.log_events().into_iter().find(|e| e["message"] == "listening").expect("listening event");
    assert_eq!((number(&e, "languages"), number(&e, "installed")), (2, 1));
    assert_eq!((number(&e, "max_concurrent"), number(&e, "queue_capacity")), (6, 32));
    assert!(e["bind"].as_str().unwrap_or("").starts_with("127.0.0.1:"));
    assert!(e["version"].is_string());
}

#[test]
fn a_finished_request_has_one_line_with_everything() {
    let s = sh_server(Settings::default());
    let code = "echo out; echo err >&2";
    let r = s.post("/api/v2/execute", &json!({"language": "sh", "files": [{"content": code}], "stdin": "abc"}).to_string());
    let e = s.event_for(&id_of(&r));
    assert_eq!(e["message"], "request finished");
    assert_eq!(e["level"], "INFO");
    assert_eq!((e["language"].as_str(), e["version"].as_str(), e["status"].as_u64(), e["outcome"].as_str()),
        (Some("sh"), Some("1"), Some(200), Some("ok")));
    assert_eq!((e["run_code"].as_i64(), number(&e, "stdout_bytes"), number(&e, "stderr_bytes")), (Some(0), 4, 4));
    assert_eq!((number(&e, "source_bytes"), number(&e, "stdin_bytes")), (code.len() as u64, 3));
    assert!(e.get("signal").is_none() && e.get("compile_ms").is_none() && e.get("compile_code").is_none());
    let count = s.log_events().iter().filter(|x| x["request_id"] == id_of(&r)).count();
    assert_eq!(count, 1, "exactly one line per request");
}

#[test]
fn stage_timings_add_up() {
    let s = sh_server(Settings::default());
    let e = s.event_for(&id_of(&s.execute("sh", "sleep 0.3; echo done")));
    let (queue, start, copy, run, cleanup, total) =
        ["queue_ms", "start_ms", "copy_ms", "run_ms", "cleanup_ms", "total_ms"].map(|f| number(&e, f)).into();
    assert!(run >= 250, "the program slept 300 ms but run_ms is {run}");
    assert!(queue + start + copy + run + cleanup <= total + 5, "stages {e}");
    assert!(total < 3000);
}

#[test]
fn compiled_languages_log_the_compile_stage() {
    let body = "compile = [\"sh\", \"-c\", \"cp /work/main.sh /tmp/app\"]\nrun = [\"sh\", \"/tmp/app\"]\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let e = s.event_for(&id_of(&s.execute("c", "echo hi")));
    assert_eq!((e["outcome"].as_str(), e["compile_code"].as_i64(), e["run_code"].as_i64()), (Some("ok"), Some(0), Some(0)));
    assert!(e.get("compile_ms").is_some() && e.get("run_ms").is_some());
}

#[test]
fn outcomes_name_how_each_request_ended() {
    let body = "compile = [\"sh\", \"-c\", \"grep -q COMPILE-ERROR /work/main.sh && exit 1; true\"]\nrun = [\"sh\", \"/work/main.sh\"]\n";
    let s = Server::start(Settings { run_timeout_ms: 400, ..Settings::default() }, &[("c.toml", custom("c", body))]);
    let cases = [("echo fine", "ok", Some(0)), ("exit 3", "nonzero_exit", Some(3)), ("exit 137", "killed", Some(137)),
        ("exec sleep 5", "timeout", None), ("# COMPILE-ERROR", "compile_failed", Some(1))];
    for (code, outcome, run_code) in cases {
        let e = s.event_for(&id_of(&s.execute("c", code)));
        assert_eq!(e["outcome"], outcome, "{code}: {e}");
        if outcome == "compile_failed" {
            assert!(e.get("run_ms").is_none(), "the program must not run after a failed compile");
            assert_eq!(e["compile_code"], 1);
        } else {
            assert_eq!(e["run_code"].as_i64(), run_code, "{code}: {e}");
        }
    }
    let e = s.event_for(&id_of(&s.execute("c", "exec sleep 5")));
    assert_eq!(e["signal"], "SIGKILL");
}

#[test]
fn rejections_carry_a_stable_error_code_in_the_response_and_the_log() {
    let ghost = manifest("ghost", "1", "").replace("localhost/fake:ok", "localhost/missing:1");
    let s = Server::start(Settings::default(), &[("sh.toml", manifest("sh", "1", "")), ("g.toml", ghost)]);
    let two = json!({"language": "sh", "files": [{"content": "a"}, {"content": "b"}]}).to_string();
    let cases: Vec<(Reply, u16, &str)> = vec![
        (s.post("/api/v2/execute", "not json"), 400, "bad_request"),
        (s.post("/api/v2/execute", &two), 400, "one_file_required"),
        (s.execute("cobol", "x"), 400, "unknown_runtime"),
        (s.execute("ghost", "x"), 400, "not_installed"),
    ];
    for (reply, status, code) in cases {
        assert_eq!(reply.status, status);
        assert_eq!(reply.json()["error_code"], code, "response: {}", reply.body);
        let e = s.event_for(&id_of(&reply));
        assert_eq!((e["message"].as_str(), e["error_code"].as_str(), e["status"].as_u64()), (Some("request rejected"), Some(code), Some(u64::from(status))));
        assert_eq!(e["level"], "INFO", "client mistakes are not warnings");
    }
    let unknown = s.event_for(&id_of(&s.execute("cobol", "x")));
    assert_eq!(unknown["language"], "cobol", "the asked-for language is logged to explain the rejection");
}

#[test]
fn an_oversized_body_is_logged_with_its_code() {
    let s = Server::start(Settings { max_body_bytes: 1024, ..Settings::default() }, &[("sh.toml", manifest("sh", "1", ""))]);
    let r = s.execute("sh", &"x".repeat(5000));
    assert_eq!((r.status, r.json()["error_code"].as_str()), (413, Some("body_too_large")));
    assert_eq!(s.event_for(&id_of(&r))["error_code"], "body_too_large");
}

#[test]
fn overload_is_logged_as_a_warning_with_the_load() {
    let s = sh_server(Settings { max_concurrent: 1, queue_capacity: 0, ..Settings::default() });
    let port = s.port;
    let slow = thread::spawn(move || execute_on(port, "sh", "sleep 1.5"));
    thread::sleep(Duration::from_millis(500));
    let r = s.execute("sh", "echo no room");
    assert_eq!((r.status, r.json()["error_code"].as_str()), (503, Some("queue_full")));
    let e = s.event_for(&id_of(&r));
    assert_eq!(e["level"], "WARN");
    assert_eq!((number(&e, "running"), number(&e, "in_flight")), (1, 1));
    slow.join().expect("thread");
}

#[test]
fn a_busy_server_is_its_own_code() {
    let s = sh_server(Settings { max_concurrent: 1, queue_capacity: 3, acquire_timeout_ms: 200, ..Settings::default() });
    let port = s.port;
    let slow = thread::spawn(move || execute_on(port, "sh", "sleep 1.5"));
    thread::sleep(Duration::from_millis(500));
    let r = s.execute("sh", "echo waiting");
    assert_eq!((r.status, r.json()["error_code"].as_str()), (503, Some("server_busy")));
    slow.join().expect("thread");
}

#[test]
fn a_sandbox_failure_logs_the_reason_but_does_not_return_it() {
    let broken = manifest("broken", "1", "").replace("localhost/fake:ok", "localhost/brokenstart:1");
    let s = Server::start(Settings::default(), &[("b.toml", broken)]);
    let r = s.execute("broken", "echo hi");
    assert_eq!((r.status, r.json()["error_code"].as_str(), r.json()["message"].as_str()), (502, Some("sandbox_failed"), Some("sandbox failure")));
    assert!(!r.body.contains("fake start failure"), "internals must not reach the client: {}", r.body);
    let e = s.event_for(&id_of(&r));
    assert_eq!((e["message"].as_str(), e["level"].as_str(), e["stage"].as_str()), (Some("request failed"), Some("ERROR"), Some("start")));
    assert!(e["reason"].as_str().unwrap_or("").contains("fake start failure"), "{e}");
    assert!(e.get("start_ms").is_some() && e.get("run_ms").is_none());
}

#[test]
fn a_stalled_request_hits_the_overall_deadline_and_is_cleaned_up() {
    let slow = manifest("slow", "1", "").replace("localhost/fake:ok", "localhost/slowstart:1");
    let settings = Settings { compile_timeout_ms: 100, run_timeout_ms: 100, deadline_slack_ms: 300, ..Settings::default() };
    let s = Server::start(settings, &[("slow.toml", slow), ("sh.toml", manifest("sh", "1", ""))]);
    let r = s.execute("slow", "echo hi");
    assert_eq!((r.status, r.json()["error_code"].as_str()), (504, Some("deadline_exceeded")));
    let id = id_of(&r);
    assert_eq!(s.event_for(&id)["stage"], "deadline");
    let name = format!("rm wasabi-{id}");
    s.wait_for(5, "the abandoned container to be removed", |s| s.container_log().contains(&name));
    assert_eq!(s.execute("sh", "echo still-fine").status, 200, "the server carries on");
}

// --- what must not be logged ---------------------------------------------------------------

#[test]
fn submitted_text_never_reaches_the_log_even_in_malformed_requests() {
    let s = sh_server(Settings::default());
    s.execute("sh", "echo SECRET-CODE-111");
    s.post("/api/v2/execute", r#"{"language":"sh","files":"SECRET-SHAPE-222"}"#);
    s.post("/api/v2/execute", r#"{"language":"sh","files":[{"content":"x"}],"stdin":["SECRET-STDIN-333"]}"#);
    s.execute("sh", "exit 1; echo SECRET-CODE-444");
    let log = s.server_log();
    for marker in ["SECRET-CODE", "SECRET-SHAPE", "SECRET-STDIN"] {
        assert!(!log.contains(marker), "{marker} leaked into the log:\n{log}");
    }
}

#[test]
fn a_very_long_language_name_is_cut_in_the_log() {
    let s = sh_server(Settings::default());
    let r = s.execute(&"x".repeat(5000), "echo hi");
    assert_eq!(r.status, 400);
    let language = s.event_for(&id_of(&r))["language"].as_str().unwrap_or("").len();
    assert_eq!(language, 64);
}

// --- configuration -----------------------------------------------------------------------

#[test]
fn the_log_level_hides_quieter_events() {
    let broken = manifest("broken", "1", "").replace("localhost/fake:ok", "localhost/brokenstart:1");
    let s = Server::start(Settings { log_level: "warn".into(), ..Settings::default() },
        &[("sh.toml", manifest("sh", "1", "")), ("b.toml", broken)]);
    s.execute("sh", "echo hi");
    s.execute("nope", "x");
    let failed = s.execute("broken", "x");
    let id = id_of(&failed);
    s.wait_for(5, "the failure line", |s| s.server_log().contains(&id));
    let messages: Vec<String> = s.log_events().iter().filter_map(|e| e["message"].as_str().map(str::to_owned)).collect();
    assert_eq!(messages, ["request failed"], "only warnings and errors at level warn");
}

#[test]
fn pretty_format_is_readable_text_not_json() {
    let s = sh_server(Settings { log_format: "pretty".into(), ..Settings::default() });
    s.execute("sh", "echo hi");
    let log = s.server_log();
    assert!(log.contains("request finished"), "{log}");
    assert!(log.lines().all(|l| !l.starts_with('{')), "{log}");
}

#[test]
fn an_invalid_logging_setup_stops_the_service_with_a_reason() {
    for (settings, part) in [
        (Settings { log_format: "xml".into(), ..Settings::default() }, "logging.format"),
        (Settings { log_level: "wasabi=bogus".into(), ..Settings::default() }, "logging.level"),
    ] {
        let Err(error) = Server::try_start(settings, &[("sh.toml", manifest("sh", "1", ""))]) else { panic!("should not start") };
        assert!(error.contains(part), "{error}");
    }
}
