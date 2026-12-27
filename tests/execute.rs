//! Behaviour of `POST /v1/run`: results, stages, and every kind of bad request.
mod common;
use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn server() -> Server {
    Server::start(Settings::default(), &[("sh.toml", manifest("sh", "1", "aliases = [\"shell\"]\n"))])
}

fn run(s: &Server, body: &Value) -> Reply {
    s.post("/v1/run", &body.to_string())
}

#[test]
fn health_check_answers() {
    let s = server();
    let r = s.get("/healthz");
    assert_eq!((r.status, r.body.as_str()), (200, "ok"));
}

#[test]
fn hello_world() {
    let s = server();
    let r = s.execute("sh", "echo hello");
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!((j["language"].as_str(), j["version"].as_str()), (Some("sh"), Some("1")));
    assert_eq!((j["stage"].as_str(), j["outcome"].as_str()), (Some("run"), Some("ok")));
    assert_eq!((j["stdout"].as_str(), j["stderr"].as_str(), j["exit_code"].as_i64()), (Some("hello\n"), Some(""), Some(0)));
    assert!(j["signal"].is_null() && j["compile"].is_null());
    assert_eq!(r.header("x-request-id").map(str::len), Some(36), "a UUID request id on every response");
    assert_eq!(j["request_id"].as_str(), r.header("x-request-id"), "the body repeats it");
}

#[test]
fn stderr_and_exit_code_are_reported() {
    let j = server().execute("sh", "echo oops >&2; exit 3").json();
    assert_eq!((j["stderr"].as_str(), j["exit_code"].as_i64(), j["stdout"].as_str()), (Some("oops\n"), Some(3), Some("")));
    assert_eq!(j["outcome"], "nonzero_exit");
}

#[test]
fn the_streams_stay_separate_and_there_is_no_combined_field() {
    let j = server().execute("sh", "echo a; echo b >&2").json();
    assert_eq!((j["stdout"].as_str(), j["stderr"].as_str()), (Some("a\n"), Some("b\n")));
    for gone in ["output", "run", "files", "code"] {
        assert!(j.get(gone).is_none(), "{gone} should not be in the response: {j}");
    }
}

#[test]
fn a_failing_program_is_still_http_200() {
    let r = server().execute("sh", "exit 1");
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["exit_code"], 1);
}

#[test]
fn stdin_reaches_the_program_and_is_optional() {
    let s = server();
    let j = run(&s, &json!({"language": "sh", "code": "cat", "stdin": "from stdin\n"})).json();
    assert_eq!(j["stdout"], "from stdin\n");
    for body in [json!({"language": "sh", "code": "echo ok"}), json!({"language": "sh", "code": "echo ok", "stdin": null})] {
        assert_eq!(run(&s, &body).json()["stdout"], "ok\n", "{body}");
    }
}

#[test]
fn only_language_code_and_stdin_are_accepted() {
    let s = server();
    for field in ["files", "version", "args", "filename", "language_version"] {
        let mut body = json!({"language": "sh", "code": "echo ok"});
        body[field] = json!("x");
        let r = run(&s, &body);
        assert_eq!(r.status, 400, "{field}: {}", r.body);
        let j = r.json();
        assert_eq!(j["error_code"], "bad_request");
        let message = j["message"].as_str().unwrap_or("");
        assert!(message.contains("unknown field") && message.contains(field), "{message}");
    }
}

#[test]
fn unicode_source_arrives_unchanged() {
    let j = server().execute("sh", "echo \"héllo 🦀 日本語\"").json();
    assert_eq!(j["stdout"], "héllo 🦀 日本語\n");
}

#[test]
fn there_is_no_code_length_limit_below_the_body_limit() {
    let code = format!("{}\necho big", "# padding\n".repeat(5000));
    assert!(code.len() > 40_000);
    let r = server().execute("sh", &code);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["stdout"], "big\n");
}

#[test]
fn language_names_and_aliases_ignore_case() {
    let s = server();
    for name in ["sh", "SH", "Sh", "shell", "SHELL", "Shell"] {
        let r = s.execute(name, "echo hi");
        assert_eq!((r.status, r.json()["language"].as_str().map(str::to_owned)), (200, Some("sh".into())), "{name}");
    }
}

#[test]
fn the_configured_version_is_used_and_the_highest_wins() {
    let s = Server::start(Settings::default(), &[
        ("a.toml", manifest("sh", "9", "")), ("b.toml", manifest("sh", "10", "")), ("c.toml", manifest("sh", "2", ""))]);
    assert_eq!(s.execute("sh", "true").json()["version"], "10");
}

#[test]
fn languages_are_listed_sorted_with_their_extension() {
    let zed = manifest("zed", "1", "aliases = [\"z\"]\n").replace("main.sh", "main.zed");
    let s = Server::start(Settings::default(), &[("z.toml", zed), ("b.toml", manifest("beta", "2", "")), ("a.toml", manifest("alpha", "1", ""))]);
    let list = s.get("/v1/languages").json();
    assert_eq!(list, json!([
        {"name": "alpha", "version": "1", "aliases": [], "extension": "sh"},
        {"name": "beta", "version": "2", "aliases": [], "extension": "sh"},
        {"name": "zed", "version": "1", "aliases": ["z"], "extension": "zed"},
    ]));
}

#[test]
fn every_response_reports_where_the_time_went() {
    let t = server().execute("sh", "true").json()["timings_ms"].clone();
    for stage in ["total", "queue", "start", "copy", "run", "cleanup"] {
        assert!(t[stage].is_u64(), "{stage} missing in {t}");
    }
    assert!(t["compile"].is_null(), "a stage that did not run is null");
}

// --- stages -------------------------------------------------------------------------------

fn compiled(extra: &str) -> Server {
    let body = format!("compile = [\"sh\", \"-c\", \"cp /work/main.sh /tmp/app\"]\nrun = [\"sh\", \"/tmp/app\"]\n{extra}");
    Server::start(Settings::default(), &[("c.toml", custom("c", &body))])
}

#[test]
fn compile_then_run_uses_the_compiled_artifact() {
    let j = compiled("").execute("c", "echo built-and-run").json();
    assert_eq!((j["stage"].as_str(), j["stdout"].as_str(), j["outcome"].as_str()), (Some("run"), Some("built-and-run\n"), Some("ok")));
    assert_eq!(j["compile"]["exit_code"], 0);
    assert!(j["timings_ms"]["compile"].is_u64());
}

#[test]
fn a_successful_compile_keeps_its_output_for_the_warnings() {
    let body = "compile = [\"sh\", \"-c\", \"echo warning: unused >&2; cp /work/main.sh /tmp/app\"]\nrun = [\"sh\", \"/tmp/app\"]\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let j = s.execute("c", "echo hi").json();
    assert_eq!((j["stdout"].as_str(), j["compile"]["stderr"].as_str()), (Some("hi\n"), Some("warning: unused\n")));
}

#[test]
fn a_failed_compile_is_the_result_and_the_program_does_not_run() {
    let body = "compile = [\"sh\", \"-c\", \"echo syntax error >&2; exit 1\"]\nrun = [\"sh\", \"-c\", \"echo RAN\"]\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let r = s.execute("c", "x");
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!((j["stage"].as_str(), j["outcome"].as_str(), j["exit_code"].as_i64()), (Some("compile"), Some("compile_failed"), Some(1)));
    assert_eq!((j["stderr"].as_str(), j["stdout"].as_str()), (Some("syntax error\n"), Some("")));
    assert!(j["compile"].is_null() && j["timings_ms"]["run"].is_null());
}

#[test]
fn the_compile_stage_has_its_own_timeout() {
    let body = "compile = [\"sh\", \"-c\", \"exec sleep 5\"]\nrun = [\"sh\", \"-c\", \"echo RAN\"]\ncompile_timeout_ms = 300\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let began = Instant::now();
    let j = s.execute("c", "x").json();
    assert!(began.elapsed() < Duration::from_secs(4));
    assert_eq!((j["stage"].as_str(), j["outcome"].as_str(), j["signal"].as_str()), (Some("compile"), Some("compile_timeout"), Some("SIGKILL")));
    assert!(j["exit_code"].is_null() && !j["stdout"].as_str().unwrap_or("").contains("RAN"));
}

#[test]
fn a_killed_compiler_is_explained() {
    let body = "compile = [\"sh\", \"-c\", \"exit 137\"]\nrun = [\"sh\", \"-c\", \"true\"]\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let j = s.execute("c", "x").json();
    assert_eq!(j["outcome"], "compile_killed");
    assert!(j["stderr"].as_str().unwrap_or("").starts_with("compiler was killed"), "{j}");
}

#[test]
fn a_killed_program_is_explained() {
    let j = server().execute("sh", "exit 137").json();
    assert_eq!((j["outcome"].as_str(), j["signal"].as_str()), (Some("killed"), Some("SIGKILL")));
    let stderr = j["stderr"].as_str().unwrap_or("");
    assert!(stderr.contains("program was killed") && stderr.contains("memory limit"), "{stderr}");
}

// --- bad requests -------------------------------------------------------------------------

fn assert_error(r: &Reply, status: u16, message_part: &str) {
    assert_eq!(r.status, status, "{}", r.body);
    let j = r.json();
    let message = j["message"].as_str().unwrap_or("");
    assert!(message.contains(message_part), "message {message:?} lacks {message_part:?}");
    assert_eq!(j["request_id"].as_str(), r.header("x-request-id"), "body and header carry the same request id");
}

#[test]
fn malformed_bodies_are_400_with_a_reason() {
    let s = server();
    for body in ["not json", "{}", r#"{"language":"sh"}"#, r#"{"code":"x"}"#, r#"{"language":5,"code":"x"}"#,
        r#"{"language":"sh","code":5}"#, r#"{"language":"sh","code":"x","stdin":[1]}"#, "[]", ""] {
        let r = s.post("/v1/run", body);
        assert_eq!(r.status, 400, "{body:?} -> {}", r.body);
        assert!(!r.json()["message"].as_str().unwrap_or("").is_empty());
    }
}

#[test]
fn unknown_language_is_400() {
    assert_error(&server().execute("cobol", "x"), 400, "unknown runtime");
}

#[test]
fn a_language_without_an_image_says_so() {
    let image = manifest("ghost", "1", "").replace("localhost/fake:ok", "localhost/missing:1");
    let s = Server::start(Settings::default(), &[("sh.toml", manifest("sh", "1", "")), ("ghost.toml", image)]);
    let r = s.execute("ghost", "echo hi");
    assert_error(&r, 400, "language detected but not installed");
    assert!(r.json()["message"].as_str().unwrap_or("").contains("administrator"));
    assert_eq!(s.runtimes(), ["sh@1"], "and it is not listed as available");
}

#[test]
fn oversized_bodies_are_rejected() {
    let s = Server::start(Settings { max_body_bytes: 1024, ..Settings::default() }, &[("sh.toml", manifest("sh", "1", ""))]);
    let r = s.execute("sh", &"x".repeat(5000));
    assert_error(&r, 413, "larger than 1024 bytes");
    assert_eq!(s.execute("sh", "echo fine").status, 200, "and the server carries on");
}

#[test]
fn wrong_methods_unknown_routes_and_retired_paths() {
    let s = server();
    assert_eq!(s.get("/v1/run").status, 405);
    assert_eq!(s.post("/v1/languages", "{}").status, 405);
    assert_eq!(s.get("/nope").status, 404);
    for old in ["/api/v2/execute", "/api/v2/runtimes"] {
        assert_eq!(s.post(old, "{}").status, 404, "{old} no longer exists");
    }
}

#[test]
fn a_sandbox_that_cannot_start_is_a_502_with_a_request_id() {
    let broken = manifest("broken", "1", "").replace("localhost/fake:ok", "localhost/brokenstart:1");
    let s = Server::start(Settings::default(), &[("b.toml", broken)]);
    let r = s.execute("broken", "echo hi");
    assert_error(&r, 502, "sandbox failure");
    let id = r.header("x-request-id").expect("id").to_owned();
    s.wait_for(5, "the failure in the log", |s| s.server_log().contains(&id));
    assert!(s.server_log().contains("start failed"), "the real reason is logged:\n{}", s.server_log());
}

#[test]
fn source_code_is_never_logged() {
    let s = server();
    s.execute("sh", "echo SECRET-MARKER-12345");
    s.execute("sh", "exit 9; echo SECRET-MARKER-12345");
    assert!(!s.server_log().contains("SECRET-MARKER"), "{}", s.server_log());
    assert!(s.server_log().contains("request finished"));
}
