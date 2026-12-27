//! `wasabi exec` and `wasabi test`, run as real processes against a real (fake-engine) server.
mod common;
use common::*;
use std::{
    fs,
    io::Write,
    process::{Command, Output, Stdio},
};

fn server() -> Server {
    let compiled = "compile = [\"sh\", \"-c\", \"grep -q BAD /work/main.sh && { echo bad code >&2; exit 1; }; cp /work/main.sh /tmp/app\"]\nrun = [\"sh\", \"/tmp/app\"]\n";
    Server::start(Settings { run_timeout_ms: 600, ..Settings::default() },
        &[("sh.toml", manifest("sh", "1", "aliases = [\"shell\"]\n")),
          ("c.toml", custom("cc", compiled).replace("main.sh", "main.cc"))])
}

fn command(s: &Server, sub: &str, args: &[&str]) -> Command {
    let mut c = Command::new(WASABI);
    c.arg(sub).args(args).arg("--url").arg(format!("http://127.0.0.1:{}", s.port)).env_remove("WASABI_URL");
    c
}

fn wasabi(s: &Server, sub: &str, args: &[&str]) -> Output {
    command(s, sub, args).output().expect("run wasabi")
}

fn out(o: &Output) -> String { String::from_utf8_lossy(&o.stdout).into_owned() }
fn err(o: &Output) -> String { String::from_utf8_lossy(&o.stderr).into_owned() }

#[test]
fn inline_code_runs_and_only_the_programs_output_is_printed() {
    let s = server();
    let o = wasabi(&s, "exec", &["-l", "sh", "-e", "echo hi"]);
    assert_eq!((out(&o).as_str(), err(&o).as_str(), o.status.code()), ("hi\n", "", Some(0)));
}

#[test]
fn a_file_runs_and_its_language_is_guessed_from_the_extension() {
    let s = server();
    let dir = TempDir::new("wasabi-exec");
    let file = dir.path().join("hello.sh");
    fs::write(&file, "echo from a file\n").expect("write");
    let o = wasabi(&s, "exec", &[file.to_str().expect("utf8")]);
    assert_eq!((out(&o).as_str(), o.status.code()), ("from a file\n", Some(0)), "{}", err(&o));
    let upper = dir.path().join("LOUD.SH");
    fs::write(&upper, "echo shouting\n").expect("write");
    assert_eq!(out(&wasabi(&s, "exec", &[upper.to_str().expect("utf8")])), "shouting\n", "extensions ignore case");
}

#[test]
fn an_explicit_language_overrides_the_extension() {
    let s = server();
    let dir = TempDir::new("wasabi-exec");
    let file = dir.path().join("notes.txt");
    fs::write(&file, "echo explicit\n").expect("write");
    let o = wasabi(&s, "exec", &[file.to_str().expect("utf8"), "-l", "sh"]);
    assert_eq!((out(&o).as_str(), o.status.code()), ("explicit\n", Some(0)), "{}", err(&o));
}

#[test]
fn language_names_ignore_case() {
    let s = server();
    for name in ["SH", "Shell", "sh"] {
        assert_eq!(out(&wasabi(&s, "exec", &["-l", name, "-e", "echo hi"])), "hi\n", "{name}");
    }
}

#[test]
fn stdout_and_stderr_go_to_their_own_streams() {
    let s = server();
    let o = wasabi(&s, "exec", &["-l", "sh", "-e", "echo out; echo err >&2"]);
    assert_eq!((out(&o).as_str(), err(&o).as_str()), ("out\n", "err\n"));
}

#[test]
fn the_exit_code_is_the_programs() {
    let s = server();
    for code in [0, 1, 3, 42] {
        let o = wasabi(&s, "exec", &["-l", "sh", "-e", &format!("exit {code}")]);
        assert_eq!(o.status.code(), Some(code));
    }
}

#[test]
fn a_timeout_exits_124_and_says_why() {
    let s = server();
    let o = wasabi(&s, "exec", &["-l", "sh", "-e", "exec sleep 5"]);
    assert_eq!(o.status.code(), Some(124));
    assert!(err(&o).contains("exceeded the time limit"), "{}", err(&o));
}

#[test]
fn a_killed_program_exits_137() {
    let s = server();
    let o = wasabi(&s, "exec", &["-l", "sh", "-e", "exit 137"]);
    assert_eq!(o.status.code(), Some(137));
    assert!(err(&o).contains("killed"), "{}", err(&o));
}

#[test]
fn a_compile_error_shows_the_compilers_output_and_exit_code() {
    let s = server();
    let o = wasabi(&s, "exec", &["-l", "cc", "-e", "BAD"]);
    assert_eq!((o.status.code(), err(&o).as_str(), out(&o).as_str()), (Some(1), "bad code\n", ""));
    assert_eq!(out(&wasabi(&s, "exec", &["-l", "cc", "-e", "echo compiled"])), "compiled\n");
}

#[test]
fn stdin_comes_from_text_or_a_file() {
    let s = server();
    assert_eq!(out(&wasabi(&s, "exec", &["-l", "sh", "-e", "cat", "--stdin", "typed\n"])), "typed\n");
    let dir = TempDir::new("wasabi-exec");
    let input = dir.path().join("in.txt");
    fs::write(&input, "from a file\n").expect("write");
    let o = wasabi(&s, "exec", &["-l", "sh", "-e", "cat", "--stdin-file", input.to_str().expect("utf8")]);
    assert_eq!(out(&o), "from a file\n");
}

#[test]
fn code_can_come_from_standard_input() {
    let s = server();
    let mut child = command(&s, "exec", &["-", "-l", "sh"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("spawn");
    child.stdin.take().expect("stdin").write_all(b"echo piped code\n").expect("write");
    let o = child.wait_with_output().expect("wait");
    assert_eq!((out(&o).as_str(), o.status.code()), ("piped code\n", Some(0)), "{}", err(&o));

    let mut child = command(&s, "exec", &["-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("spawn");
    child.stdin.take().expect("stdin").write_all(b"echo x\n").expect("write");
    let o = child.wait_with_output().expect("wait");
    assert_eq!(o.status.code(), Some(125));
    assert!(err(&o).contains("-l LANGUAGE"), "{}", err(&o));
}

#[test]
fn the_address_can_come_from_the_environment() {
    let s = server();
    let o = Command::new(WASABI).args(["exec", "-l", "sh", "-e", "echo env"]).env("WASABI_URL", format!("http://127.0.0.1:{}/", s.port)).output().expect("run");
    assert_eq!((out(&o).as_str(), o.status.code()), ("env\n", Some(0)), "{}", err(&o));
}

// --- failures of wasabi itself: exit 125 -----------------------------------------------------

#[test]
fn an_unknown_extension_lists_what_is_known() {
    let s = server();
    let dir = TempDir::new("wasabi-exec");
    let file = dir.path().join("prog.zzz");
    fs::write(&file, "x").expect("write");
    let o = wasabi(&s, "exec", &[file.to_str().expect("utf8")]);
    assert_eq!(o.status.code(), Some(125));
    let e = err(&o);
    assert!(e.contains("extension .zzz") && e.contains("sh (.sh)") && e.contains("cc (.cc)") && e.contains("-l"), "{e}");
}

#[test]
fn a_shared_extension_asks_for_a_choice() {
    let s = Server::start(Settings::default(), &[("a.toml", manifest("bash", "1", "")), ("b.toml", manifest("dash", "1", ""))]);
    let dir = TempDir::new("wasabi-exec");
    let file = dir.path().join("x.sh");
    fs::write(&file, "echo hi").expect("write");
    let o = wasabi(&s, "exec", &[file.to_str().expect("utf8")]);
    assert_eq!(o.status.code(), Some(125));
    assert!(err(&o).contains("several languages (bash, dash)"), "{}", err(&o));
    assert_eq!(out(&wasabi(&s, "exec", &[file.to_str().expect("utf8"), "-l", "dash"])), "hi\n");
}

#[test]
fn a_refusal_is_explained_with_its_code_and_request_id() {
    let s = server();
    let o = wasabi(&s, "exec", &["-l", "cobol", "-e", "x"]);
    assert_eq!(o.status.code(), Some(125));
    let e = err(&o);
    assert!(e.contains("unknown runtime [unknown_runtime, HTTP 400, request "), "{e}");
    assert_eq!(out(&o), "");
}

#[test]
fn an_unreachable_service_says_so() {
    let o = Command::new(WASABI).args(["exec", "-l", "sh", "-e", "x", "--url", "http://127.0.0.1:1"]).output().expect("run");
    assert_eq!(o.status.code(), Some(125));
    assert!(err(&o).contains("cannot reach the service at http://127.0.0.1:1/v1/run"), "{}", err(&o));
}

#[test]
fn an_unreadable_file_is_reported() {
    let s = server();
    let o = wasabi(&s, "exec", &["/no/such/file.sh"]);
    assert_eq!(o.status.code(), Some(125));
    assert!(err(&o).contains("cannot read /no/such/file.sh"), "{}", err(&o));
}

// --- wasabi test -----------------------------------------------------------------------------

#[test]
fn test_prints_a_full_report_and_keeps_the_exit_code() {
    let s = server();
    let o = wasabi(&s, "test", &["-l", "sh", "-e", "echo to-stdout; echo to-stderr >&2; exit 3"]);
    assert_eq!(o.status.code(), Some(3));
    let text = out(&o);
    for part in ["request    ", "-> 200 in ", "language   sh 1", "result     nonzero_exit (stage run, exit code 3)", "timings    total ",
        "| queue ", "| run ", "stdout 10 bytes, stderr 10 bytes", "journalctl", "--- stdout\nto-stdout\n", "--- stderr\nto-stderr\n"] {
        assert!(text.contains(part), "{part:?} missing from:\n{text}");
    }
    assert_eq!(err(&o), "", "the report is all on stdout");
}

#[test]
fn test_names_the_request_so_it_can_be_found_in_the_log() {
    let s = server();
    let text = out(&wasabi(&s, "test", &["-l", "sh", "-e", "echo hi"]));
    let id = text.lines().find_map(|l| l.strip_prefix("request    ")).expect("request line").trim().to_owned();
    assert_eq!(id.len(), 36);
    assert!(s.event_for(&id)["message"] == "request finished", "the printed id is the one in the log");
}

#[test]
fn test_shows_compile_output_and_the_compile_stage_timing() {
    let s = server();
    let text = out(&wasabi(&s, "test", &["-l", "cc", "-e", "echo hi"]));
    assert!(text.contains("| compile ") && text.contains("stage run"), "{text}");
    let failed = wasabi(&s, "test", &["-l", "cc", "-e", "BAD"]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(out(&failed).contains("result     compile_failed (stage compile, exit code 1)") && out(&failed).contains("--- stderr\nbad code\n"), "{}", out(&failed));
}

#[test]
fn test_explains_a_refusal() {
    let s = server();
    let o = wasabi(&s, "test", &["-l", "cobol", "-e", "x"]);
    assert_eq!(o.status.code(), Some(125));
    let text = out(&o);
    assert!(text.contains("-> 400") && text.contains("unknown runtime [unknown_runtime, HTTP 400") && text.contains("journalctl"), "{text}");
}

#[test]
fn test_reports_a_timeout() {
    let s = server();
    let o = wasabi(&s, "test", &["-l", "sh", "-e", "exec sleep 5"]);
    assert_eq!(o.status.code(), Some(124));
    assert!(out(&o).contains("timeout (stage run, exit code none, signal SIGKILL)"), "{}", out(&o));
}
