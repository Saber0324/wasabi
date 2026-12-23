//! Behaviour of `POST /api/v2/execute`: results, stages, and every kind of bad request.
mod common;
use common::*;
use serde_json::json;
use std::time::{Duration, Instant};

fn server() -> Server {
    Server::start(Settings::default(), &[("sh.toml", manifest("sh", "1", "aliases = [\"shell\"]\n"))])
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
    assert!(j["compile"].is_null());
    assert_eq!(j["run"]["stdout"], "hello\n");
    assert_eq!(j["run"]["code"], 0);
    assert!(j["run"]["signal"].is_null());
    assert_eq!(j["run"]["output"], "hello\n");
    assert_eq!(r.header("x-request-id").map(str::len), Some(36), "a UUID request id on every response");
}

#[test]
fn stderr_and_exit_code_are_reported() {
    let j = server().execute("sh", "echo oops >&2; exit 3").json();
    assert_eq!((j["run"]["stderr"].as_str(), j["run"]["code"].as_i64()), (Some("oops\n"), Some(3)));
    assert_eq!(j["run"]["stdout"], "");
}

#[test]
fn output_is_stdout_then_stderr() {
    let j = server().execute("sh", "echo a; echo b >&2").json();
    assert_eq!(j["run"]["output"], "a\nb\n");
}

#[test]
fn a_failing_program_is_still_http_200() {
    let r = server().execute("sh", "exit 1");
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["run"]["code"], 1);
}

#[test]
fn stdin_and_args_reach_the_program() {
    let s = server();
    let body = json!({"language": "sh", "files": [{"content": "cat; echo \"$1-$2\""}], "stdin": "from stdin\n", "args": ["a", "b"]});
    let j = s.post("/api/v2/execute", &body.to_string()).json();
    assert_eq!(j["run"]["stdout"], "from stdin\na-b\n");
}

#[test]
fn null_stdin_and_args_are_accepted() {
    let s = server();
    let body = r#"{"language":"sh","files":[{"content":"echo ok"}],"stdin":null,"args":null}"#;
    assert_eq!(s.post("/api/v2/execute", body).json()["run"]["stdout"], "ok\n");
}

#[test]
fn extra_file_fields_and_the_file_name_are_ignored() {
    let s = server();
    let body = r#"{"language":"sh","files":[{"name":"whatever.py","content":"echo ok","encoding":"utf8"}]}"#;
    assert_eq!(s.post("/api/v2/execute", body).json()["run"]["stdout"], "ok\n");
}

#[test]
fn unicode_source_arrives_unchanged() {
    let j = server().execute("sh", "echo \"héllo 🦀 日本語\"").json();
    assert_eq!(j["run"]["stdout"], "héllo 🦀 日本語\n");
}

#[test]
fn there_is_no_code_length_limit_below_the_body_limit() {
    let code = format!("{}\necho big", "# padding\n".repeat(5000));
    assert!(code.len() > 40_000);
    let r = server().execute("sh", &code);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["run"]["stdout"], "big\n");
}

#[test]
fn aliases_resolve_to_the_language() {
    let j = server().execute("shell", "echo hi").json();
    assert_eq!(j["language"], "sh");
}

#[test]
fn the_highest_version_is_used_unless_one_is_requested() {
    let s = Server::start(Settings::default(), &[
        ("a.toml", manifest("sh", "9", "")), ("b.toml", manifest("sh", "10", "")), ("c.toml", manifest("sh", "2", ""))]);
    assert_eq!(s.execute("sh", "true").json()["version"], "10");
    for (version, expected) in [("*", "10"), ("9", "9"), ("2", "2")] {
        let body = json!({"language": "sh", "version": version, "files": [{"content": "true"}]});
        assert_eq!(s.post("/api/v2/execute", &body.to_string()).json()["version"], expected);
    }
    let body = json!({"language": "sh", "version": "3", "files": [{"content": "true"}]});
    let r = s.post("/api/v2/execute", &body.to_string());
    assert_eq!((r.status, r.json()["message"].as_str()), (400, Some("unknown runtime")));
}

#[test]
fn runtimes_lists_languages_with_aliases() {
    let s = server();
    let list = s.get("/api/v2/runtimes").json();
    assert_eq!(list, json!([{"language": "sh", "version": "1", "aliases": ["shell"]}]));
}

// --- stages -------------------------------------------------------------------------------

fn compiled(extra: &str) -> Server {
    let body = format!("compile = [\"sh\", \"-c\", \"cp /work/main.sh /tmp/app\"]\nrun = [\"sh\", \"/tmp/app\"]\n{extra}");
    Server::start(Settings::default(), &[("c.toml", custom("c", &body))])
}

#[test]
fn compile_then_run_uses_the_compiled_artifact() {
    let j = compiled("").execute("c", "echo built-and-run").json();
    assert_eq!(j["compile"]["code"], 0);
    assert_eq!(j["run"]["stdout"], "built-and-run\n");
}

#[test]
fn a_failed_compile_skips_the_run_and_is_returned_as_the_run_result() {
    let body = "compile = [\"sh\", \"-c\", \"echo syntax error >&2; exit 1\"]\nrun = [\"sh\", \"-c\", \"echo RAN\"]\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let r = s.execute("c", "x");
    assert_eq!(r.status, 200);
    let j = r.json();
    assert_eq!((j["compile"]["code"].as_i64(), j["compile"]["stderr"].as_str()), (Some(1), Some("syntax error\n")));
    assert_eq!(j["run"], j["compile"], "clients that only read `run` still see the error");
    assert!(!j["run"]["output"].as_str().unwrap_or("").contains("RAN"));
}

#[test]
fn the_compile_stage_has_its_own_timeout() {
    let body = "compile = [\"sh\", \"-c\", \"exec sleep 5\"]\nrun = [\"sh\", \"-c\", \"echo RAN\"]\ncompile_timeout_ms = 300\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let began = Instant::now();
    let j = s.execute("c", "x").json();
    assert!(began.elapsed() < Duration::from_secs(4));
    assert_eq!((j["compile"]["signal"].as_str(), j["compile"]["code"].is_null()), (Some("SIGKILL"), true));
    assert!(!j["run"]["output"].as_str().unwrap_or("").contains("RAN"));
}

#[test]
fn a_killed_compiler_is_explained() {
    let body = "compile = [\"sh\", \"-c\", \"exit 137\"]\nrun = [\"sh\", \"-c\", \"true\"]\n";
    let s = Server::start(Settings::default(), &[("c.toml", custom("c", body))]);
    let j = s.execute("c", "x").json();
    assert!(j["compile"]["stderr"].as_str().unwrap_or("").starts_with("compiler was killed"), "{j}");
}

#[test]
fn a_killed_program_is_explained() {
    let j = server().execute("sh", "exit 137").json();
    assert_eq!(j["run"]["signal"], "SIGKILL");
    let stderr = j["run"]["stderr"].as_str().unwrap_or("");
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
    for body in ["not json", "{}", r#"{"language":"sh"}"#, r#"{"language":"sh","files":"x"}"#,
        r#"{"language":"sh","files":[{}]}"#, r#"{"language":5,"files":[]}"#, ""] {
        let r = s.post("/api/v2/execute", body);
        assert_eq!(r.status, 400, "{body:?} -> {}", r.body);
        assert!(!r.json()["message"].as_str().unwrap_or("").is_empty());
    }
}

#[test]
fn exactly_one_file_is_required() {
    let s = server();
    for files in [json!([]), json!([{"content": "a"}, {"content": "b"}])] {
        let body = json!({"language": "sh", "files": files});
        assert_error(&s.post("/api/v2/execute", &body.to_string()), 400, "exactly one file");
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
fn wrong_method_and_unknown_routes() {
    let s = server();
    assert_eq!(s.get("/api/v2/execute").status, 405);
    assert_eq!(s.get("/nope").status, 404);
    assert_eq!(s.post("/api/v2/runtimes", "{}").status, 405);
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
