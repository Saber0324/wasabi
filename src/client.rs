//! The client side of `wasabi exec` and `wasabi test`: sends a snippet to a running service.
//!
//! Exit codes follow `timeout(1)` and `docker run`: the program's own code when it has one, 124 when
//! it hit the time limit, 137 when it was killed, 125 when wasabi itself could not do the job.
use crate::cli::RunArgs;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::{Duration, Instant},
};

pub const EXIT_TIMEOUT: i32 = 124;
pub const EXIT_FAILED_TO_RUN: i32 = 125;
pub const EXIT_KILLED: i32 = 137;

/// What the service answered.
struct Reply {
    url: String,
    status: u16,
    body: Value,
    round_trip_ms: u64,
}

/// The code to run, and the file extension it came with (if it came from a file).
struct Source {
    code: String,
    extension: Option<String>,
}

// --- pure helpers (unit tested) -------------------------------------------------------------

pub fn build_body(language: &str, code: &str, stdin: Option<&str>) -> Value {
    json!({ "language": language, "code": code, "stdin": stdin })
}

/// Chooses the language for a file extension from the service's language list.
pub fn pick_language(extension: &str, languages: &Value) -> Result<String, String> {
    let list = languages.as_array().map(Vec::as_slice).unwrap_or_default();
    let entry = |l: &Value| Some((l["name"].as_str()?.to_owned(), l["extension"].as_str()?.to_ascii_lowercase()));
    let known: Vec<(String, String)> = list.iter().filter_map(entry).collect();
    let mut names: Vec<&str> = known.iter().filter(|(_, e)| e.eq_ignore_ascii_case(extension)).map(|(n, _)| n.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    match names.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => {
            let mut all: Vec<String> = known.iter().map(|(n, e)| format!("{n} (.{e})")).collect();
            all.sort();
            all.dedup();
            let shown = if all.is_empty() { "none installed: see `wasabi list`".to_owned() } else { all.join(", ") };
            Err(format!("no installed language uses the extension .{extension}; known: {shown}. Name the language with -l"))
        }
        many => Err(format!("the extension .{extension} fits several languages ({}): choose one with -l", many.join(", "))),
    }
}

/// The exit code `wasabi exec` ends with for a successful HTTP answer.
pub fn exit_code(body: &Value) -> i32 {
    match body["outcome"].as_str() {
        Some("timeout" | "compile_timeout") => EXIT_TIMEOUT,
        Some("killed" | "compile_killed") => EXIT_KILLED,
        _ => body["exit_code"].as_i64().and_then(|c| i32::try_from(c).ok()).filter(|c| (0..=255).contains(c)).unwrap_or(EXIT_FAILED_TO_RUN),
    }
}

/// A line for stderr when the program's own output does not explain what happened.
pub fn notice(outcome: &str) -> Option<&'static str> {
    match outcome {
        "timeout" => Some("wasabi: the program exceeded the time limit and was stopped"),
        "compile_timeout" => Some("wasabi: the compiler exceeded the time limit and was stopped"),
        _ => None,
    }
}

/// One line describing an error answer (or something that was not wasabi at all).
fn error_line(status: u16, url: &str, body: &Value) -> String {
    let message = body["message"].as_str().unwrap_or("").trim();
    match (message.is_empty(), body["error_code"].as_str()) {
        (false, Some(code)) => format!("{message} [{code}, HTTP {status}, request {}]", body["request_id"].as_str().unwrap_or("-")),
        (false, None) => format!("HTTP {status} from {url}: {message}"),
        (true, _) => format!("HTTP {status} from {url}: not a wasabi answer (is the address right?)"),
    }
}

const LOG_HINT: &str = "sudo journalctl _SYSTEMD_USER_UNIT=wasabi.service _UID=$(id -u wasabi) -o cat --no-pager";

fn timing_line(t: &Value) -> String {
    let mut parts = vec![format!("total {} ms", t["total"].as_u64().unwrap_or(0))];
    for stage in ["queue", "start", "copy", "compile", "run", "cleanup"] {
        if let Some(ms) = t[stage].as_u64() { parts.push(format!("{stage} {ms}")); }
    }
    parts.join(" | ")
}

fn section(out: &mut String, title: &str, text: &str) {
    if !text.is_empty() {
        out.push_str(&format!("--- {title}\n{text}"));
        if !text.ends_with('\n') { out.push('\n'); }
    }
}

/// The `wasabi test` report: everything known about one request.
fn render_report(reply: &Reply) -> String {
    let b = &reply.body;
    let id = b["request_id"].as_str().unwrap_or("-");
    let mut out = format!("request    {id}\nservice    POST {} -> {} in {} ms\n", reply.url, reply.status, reply.round_trip_ms);
    if reply.status == 200 {
        let signal = b["signal"].as_str().map(|s| format!(", signal {s}")).unwrap_or_default();
        let code = b["exit_code"].as_i64().map_or_else(|| "none".to_owned(), |c| c.to_string());
        out.push_str(&format!("language   {} {}\n", b["language"].as_str().unwrap_or("?"), b["version"].as_str().unwrap_or("?")));
        out.push_str(&format!("result     {} (stage {}, exit code {code}{signal})\n", b["outcome"].as_str().unwrap_or("?"), b["stage"].as_str().unwrap_or("?")));
        out.push_str(&format!("timings    {}\n", timing_line(&b["timings_ms"])));
        out.push_str(&format!("output     stdout {} bytes, stderr {} bytes\n", b["stdout"].as_str().map_or(0, str::len), b["stderr"].as_str().map_or(0, str::len)));
        out.push_str(&format!("log        {LOG_HINT} | grep {id}\n"));
        let compiled = &b["compile"];
        let both = |v: &Value| format!("{}{}", v["stdout"].as_str().unwrap_or(""), v["stderr"].as_str().unwrap_or(""));
        section(&mut out, "compiler output", &both(compiled));
        section(&mut out, "stdout", b["stdout"].as_str().unwrap_or(""));
        section(&mut out, "stderr", b["stderr"].as_str().unwrap_or(""));
    } else {
        out.push_str(&format!("error      {}\n", error_line(reply.status, &reply.url, b)));
        out.push_str(&format!("log        {LOG_HINT} | grep {id}\n"));
    }
    out
}

// --- talking to the service -----------------------------------------------------------------

fn agent() -> ureq::Agent {
    // Error statuses carry wasabi's explanation in the body, so they must not become transport errors.
    ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(150))).build().into()
}

fn send(agent: &ureq::Agent, url: &str, body: Option<&Value>) -> Result<Reply, String> {
    let began = Instant::now();
    let result = match body {
        Some(b) => agent.post(url).header("content-type", "application/json").send(b.to_string()),
        None => agent.get(url).call(),
    };
    let mut response = result.map_err(|e| format!("cannot reach the service at {url}: {e}. Is it running? (systemctl --user --machine=wasabi@.host status wasabi.service)"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().map_err(|e| format!("could not read the answer from {url}: {e}"))?;
    let body = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "message": text }));
    let round_trip_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(Reply { url: url.to_owned(), status, body, round_trip_ms })
}

fn read_source(args: &RunArgs) -> Result<Source, String> {
    if let Some(code) = &args.code {
        return Ok(Source { code: code.clone(), extension: None });
    }
    let path = args.file.as_deref().ok_or("give a FILE to run, or code with -e")?;
    if path == Path::new("-") {
        let mut code = String::new();
        std::io::stdin().read_to_string(&mut code).map_err(|e| format!("cannot read the code from standard input: {e}"))?;
        return Ok(Source { code, extension: None });
    }
    let code = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let extension = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    Ok(Source { code, extension })
}

fn read_stdin(args: &RunArgs) -> Result<Option<String>, String> {
    match (&args.stdin, &args.stdin_file) {
        (Some(text), _) => Ok(Some(text.clone())),
        (None, Some(path)) => fs::read_to_string(path).map(Some).map_err(|e| format!("cannot read {}: {e}", path.display())),
        (None, None) => Ok(None),
    }
}

fn language_for(args: &RunArgs, source: &Source, agent: &ureq::Agent, base: &str) -> Result<String, String> {
    if let Some(language) = &args.language {
        return Ok(language.clone());
    }
    let extension = source.extension.as_deref()
        .ok_or("the language cannot be guessed when the code comes from standard input: add -l LANGUAGE")?;
    let reply = send(agent, &format!("{base}/v1/languages"), None)?;
    if reply.status != 200 {
        return Err(error_line(reply.status, &reply.url, &reply.body));
    }
    pick_language(extension, &reply.body)
}

fn attempt(args: &RunArgs, detailed: bool) -> Result<i32, String> {
    let agent = agent();
    let base = args.url.trim_end_matches('/').to_owned();
    let source = read_source(args)?;
    let language = language_for(args, &source, &agent, &base)?;
    let stdin = read_stdin(args)?;
    let reply = send(&agent, &format!("{base}/v1/run"), Some(&build_body(&language, &source.code, stdin.as_deref())))?;

    if detailed {
        let _ = std::io::stdout().write_all(render_report(&reply).as_bytes());
        return Ok(if reply.status == 200 { exit_code(&reply.body) } else { EXIT_FAILED_TO_RUN });
    }
    if reply.status != 200 {
        return Err(error_line(reply.status, &reply.url, &reply.body));
    }
    let _ = std::io::stdout().write_all(reply.body["stdout"].as_str().unwrap_or("").as_bytes());
    let _ = std::io::stderr().write_all(reply.body["stderr"].as_str().unwrap_or("").as_bytes());
    if let Some(line) = reply.body["outcome"].as_str().and_then(notice) {
        eprintln!("{line}");
    }
    Ok(exit_code(&reply.body))
}

fn go(args: &RunArgs, detailed: bool) -> i32 {
    let code = match attempt(args, detailed) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("wasabi: {message}");
            EXIT_FAILED_TO_RUN
        }
    };
    let _ = std::io::stdout().flush();
    code
}

/// `wasabi exec`: run the code and behave like the program: its output, its exit code.
pub fn exec(args: &RunArgs) -> i32 { go(args, false) }

/// `wasabi test`: the same run, with a report of everything that happened.
pub fn test(args: &RunArgs) -> i32 { go(args, true) }

#[cfg(test)]
mod tests {
    use super::*;

    fn languages() -> Value {
        json!([
            {"name": "python", "version": "3.12", "aliases": ["py"], "extension": "py"},
            {"name": "bash", "version": "5", "aliases": [], "extension": "sh"},
            {"name": "dash", "version": "1", "aliases": [], "extension": "sh"},
            {"name": "c", "version": "16", "aliases": [], "extension": "c"},
            {"name": "c", "version": "15", "aliases": [], "extension": "c"},
            {"name": "make", "version": "1", "aliases": [], "extension": null},
        ])
    }

    #[test]
    fn the_request_body_has_exactly_the_three_fields() {
        let b = build_body("python", "print(1)", Some("in"));
        assert_eq!(b, json!({"language": "python", "code": "print(1)", "stdin": "in"}));
        assert!(build_body("python", "x", None)["stdin"].is_null());
        assert_eq!(b.as_object().map(serde_json::Map::len), Some(3));
    }

    #[test]
    fn an_extension_picks_its_language_ignoring_case() {
        assert_eq!(pick_language("py", &languages()), Ok("python".into()));
        assert_eq!(pick_language("PY", &languages()), Ok("python".into()));
        assert_eq!(pick_language("c", &languages()), Ok("c".into()), "two versions of one language are not ambiguous");
    }

    #[test]
    fn an_unknown_extension_lists_what_is_known() {
        let err = pick_language("rs", &languages()).expect_err("unknown");
        assert!(err.contains(".rs") && err.contains("python (.py)") && err.contains("bash (.sh)") && err.contains("-l"), "{err}");
        assert!(!err.contains("make"), "languages without an extension are not listed");
        assert!(pick_language("py", &json!([])).expect_err("none").contains("wasabi list"));
    }

    #[test]
    fn a_shared_extension_asks_the_user_to_choose() {
        let err = pick_language("sh", &languages()).expect_err("ambiguous");
        assert!(err.contains("several languages (bash, dash)") && err.contains("-l"), "{err}");
    }

    #[test]
    fn exit_codes_follow_the_outcome() {
        let code = |outcome: &str, exit: Value| exit_code(&json!({"outcome": outcome, "exit_code": exit}));
        assert_eq!(code("ok", json!(0)), 0);
        assert_eq!(code("nonzero_exit", json!(3)), 3);
        assert_eq!(code("compile_failed", json!(1)), 1);
        assert_eq!(code("timeout", Value::Null), EXIT_TIMEOUT);
        assert_eq!(code("compile_timeout", Value::Null), EXIT_TIMEOUT);
        assert_eq!(code("killed", json!(137)), EXIT_KILLED);
        assert_eq!(code("compile_killed", json!(137)), EXIT_KILLED);
        assert_eq!(code("nonzero_exit", Value::Null), EXIT_FAILED_TO_RUN, "no usable code");
        assert_eq!(code("nonzero_exit", json!(999)), EXIT_FAILED_TO_RUN);
    }

    #[test]
    fn only_silent_stops_get_a_notice() {
        assert!(notice("timeout").is_some_and(|n| n.contains("time limit")));
        assert!(notice("compile_timeout").is_some_and(|n| n.contains("compiler")));
        assert!(notice("ok").is_none() && notice("killed").is_none() && notice("nonzero_exit").is_none());
    }

    #[test]
    fn error_answers_become_one_line() {
        let body = json!({"message": "unknown runtime", "error_code": "unknown_runtime", "request_id": "abc"});
        assert_eq!(error_line(400, "http://x/v1/run", &body), "unknown runtime [unknown_runtime, HTTP 400, request abc]");
        assert!(error_line(404, "http://x/v1/run", &json!({"message": ""})).contains("not a wasabi answer"));
        assert!(error_line(502, "http://x", &json!({"message": "Bad Gateway"})).contains("HTTP 502 from http://x: Bad Gateway"));
    }

    fn reply(status: u16, body: Value) -> Reply {
        Reply { url: "http://127.0.0.1:2000/v1/run".into(), status, body, round_trip_ms: 42 }
    }

    #[test]
    fn the_report_shows_everything_for_a_successful_run() {
        let text = render_report(&reply(200, json!({
            "request_id": "rid-1", "language": "c", "version": "16", "stage": "run", "outcome": "ok", "exit_code": 0, "signal": null,
            "stdout": "hi\n", "stderr": "warn\n", "compile": {"stdout": "", "stderr": "unused variable", "exit_code": 0, "signal": null},
            "timings_ms": {"total": 100, "queue": 1, "start": 40, "copy": 5, "compile": 30, "run": 20, "cleanup": 4},
        })));
        for part in ["request    rid-1", "-> 200 in 42 ms", "language   c 16", "result     ok (stage run, exit code 0)",
            "total 100 ms | queue 1 | start 40 | copy 5 | compile 30 | run 20 | cleanup 4", "stdout 3 bytes, stderr 5 bytes",
            "grep rid-1", "--- compiler output\nunused variable\n", "--- stdout\nhi\n", "--- stderr\nwarn\n"] {
            assert!(text.contains(part), "{part:?} missing from:\n{text}");
        }
    }

    #[test]
    fn the_report_omits_stages_that_did_not_run_and_empty_sections() {
        let text = render_report(&reply(200, json!({
            "request_id": "r", "language": "py", "version": "3", "stage": "run", "outcome": "timeout", "exit_code": null, "signal": "SIGKILL",
            "stdout": "", "stderr": "", "compile": null, "timings_ms": {"total": 9, "queue": 0, "start": 3, "copy": 1, "compile": null, "run": 4, "cleanup": 1},
        })));
        assert!(text.contains("timeout (stage run, exit code none, signal SIGKILL)"), "{text}");
        assert!(!text.contains("compile") && !text.contains("--- "), "{text}");
    }

    #[test]
    fn the_report_explains_a_refusal() {
        let text = render_report(&reply(503, json!({"message": "queue full", "error_code": "queue_full", "request_id": "rid-9"})));
        assert!(text.contains("-> 503") && text.contains("queue full [queue_full, HTTP 503, request rid-9]") && text.contains("grep rid-9"), "{text}");
        assert!(!text.contains("language"), "{text}");
    }
}
