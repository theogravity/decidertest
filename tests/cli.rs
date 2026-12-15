//! End-to-end selection on a tiny crate: what the binary selects when there is no key, when the
//! Decisions API fails, and when it answers.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

const LIB: &str = r#"pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

pub fn scale(x: i32) -> i32 {
    x * 2
}

pub fn untested(x: i32) -> i32 {
    x + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    fn scales() {
        assert_eq!(scale(3), 6);
    }

    #[test]
    fn strings_concat() {
        assert_eq!(format!("{}{}", "a", "b"), "ab");
    }
}
"#;

/// A fresh git repo holding a one-package workspace, with `untested` changed and uncommitted:
/// no test names it, so every test is left for Decider to judge.
fn repo() -> PathBuf {
    repo_in("")
}

/// [`repo`] with the workspace in `sub` (`""` = the repo root).
fn repo_in(sub: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("decidertest-cli-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    let ws = dir.join(sub);
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n").unwrap();
    std::fs::write(ws.join("src/lib.rs"), LIB).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);
    std::fs::write(ws.join("src/lib.rs"), LIB.replace("x + 1", "x + 2")).unwrap();
    dir
}

/// Runs selection in `dir` with a private HOME (no key file, empty cache) and `env`, returning
/// the JSON report.
fn select(dir: &Path, env: &[(&str, &str)]) -> Value {
    select_with(dir, env, &[])
}

fn select_with(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Value {
    let home = std::env::temp_dir().join(format!("{}-home", dir.file_name().unwrap().to_string_lossy()));
    std::fs::create_dir_all(&home).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-decidertest"));
    cmd.args(["--format", "json", "--uncommitted", "--runner", "cargo"])
        .args(args)
        .current_dir(dir)
        .env("HOME", &home)
        .env_remove("PERPLEXITY_API_KEY")
        .env_remove("DECIDERTEST_BASE_URL")
        .env_remove("DECIDERTEST_MODEL");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Answers every question with `noul`, or replies `status` to everything; counts requests.
fn fake_api(status: u16, noul: f64) -> (String, Arc<Mutex<usize>>) {
    fake_api_failing(status, noul, None)
}

/// [`fake_api`] that replies 400 to any request whose body contains `fail`.
fn fake_api_failing(status: u16, noul: f64, fail: Option<&'static str>) -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let count = Arc::new(Mutex::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end().to_ascii_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            *seen.lock().unwrap() += 1;
            let status = if fail.is_some_and(|f| String::from_utf8_lossy(&body).contains(f)) { 400 } else { status };
            let text = if status == 200 {
                let req: Value = serde_json::from_slice(&body).unwrap();
                let answers: Map<String, Value> = req["questions"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(|k| (k.clone(), json!({"type": "noul", "noul": noul})))
                    .collect();
                json!({"model": req["model"], "answers": answers, "usage": {"input_tokens": 500, "output_tokens": 3}}).to_string()
            } else {
                r#"{"error":{"message":"boom"}}"#.to_owned()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (url, count)
}

fn selected(report: &Value) -> Vec<(String, Vec<String>)> {
    report["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["selected"] == true)
        .map(|c| (c["name"].as_str().unwrap().to_owned(), c["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_owned()).collect()))
        .collect()
}

#[test]
fn without_a_key_every_reached_test_runs() {
    let report = select(&repo(), &[]);
    assert_eq!(report["decider"]["enabled"], false);
    assert_eq!(report["decider"]["off_reason"], "no API key");
    let picks = selected(&report);
    assert_eq!(picks.len(), 3, "{picks:?}");
    assert!(picks.iter().all(|(_, why)| why == &["reach"]));
}

#[test]
fn an_api_failure_selects_every_reached_test() {
    for status in [400, 401, 500, 503] {
        let (url, count) = fake_api(status, 0.0);
        let report = select(&repo(), &[("PERPLEXITY_API_KEY", "fake"), ("DECIDERTEST_BASE_URL", &url)]);
        assert!(report["decider"]["error"].as_str().is_some_and(|e| e.starts_with(&format!("HTTP {status}"))), "{status}: {}", report["decider"]);
        let picks = selected(&report);
        assert_eq!(picks.len(), 3, "{status}: {picks:?}");
        assert!(picks.iter().all(|(_, why)| why == &["decider-error"]), "{status}: {picks:?}");
        assert!(*count.lock().unwrap() >= 1);
    }
}

#[test]
fn low_answers_narrow_the_selection_and_rerun_from_cache() {
    let dir = repo();
    let (url, count) = fake_api(200, 0.01);
    let env = [("PERPLEXITY_API_KEY", "fake"), ("DECIDERTEST_BASE_URL", url.as_str())];
    let report = select(&dir, &env);
    assert!(report["decider"]["error"].is_null(), "{}", report["decider"]);
    assert!(selected(&report).is_empty(), "{:?}", selected(&report));
    let total = &report["decider"]["total"];
    assert_eq!(total["input_tokens"], 500);
    assert!((total["est_cost_usd"].as_f64().unwrap() - 500.0 * 0.02 / 1e6).abs() < 1e-12);
    let first = *count.lock().unwrap();
    assert_eq!(first, 1);
    // A second run asks nothing: every answer is cached.
    let again = select(&dir, &env);
    assert_eq!(*count.lock().unwrap(), first);
    assert_eq!(again["decider"]["total"]["requests"], 0);
    // Offline with no key reads the same cache.
    let offline = select_with(&dir, &[("DECIDERTEST_BASE_URL", url.as_str())], &["--offline"]);
    assert_eq!(offline["decider"]["offline"], true);
    assert_eq!(offline["decider"]["total"]["cache_hits"], again["decider"]["total"]["cache_hits"]);
}

#[test]
fn high_answers_select_by_threshold() {
    let (url, _) = fake_api(200, 0.99);
    let report = select(&repo(), &[("PERPLEXITY_API_KEY", "fake"), ("DECIDERTEST_BASE_URL", &url)]);
    let picks = selected(&report);
    assert_eq!(picks.len(), 3, "{picks:?}");
    assert!(picks.iter().all(|(_, why)| why.iter().any(|w| w == "threshold")), "{picks:?}");
}

#[test]
fn a_workspace_below_the_repo_root_loads_from_inside_it() {
    let dir = repo_in("rust");
    let report = select(&dir.join("rust"), &[]);
    assert_eq!(report["changed_packages"], json!(["tiny"]));
    assert_eq!(selected(&report).len(), 3);
    assert!(report["commands"].as_array().is_some_and(|c| !c.is_empty()));
}

#[test]
fn offline_with_one_view_cached_selects_the_test_unjudged() {
    let dir = repo();
    let names_only = std::env::temp_dir().join(format!("{}-names.toml", dir.file_name().unwrap().to_string_lossy()));
    std::fs::write(&names_only, "[select]\ngroup_threshold = 0.0\n\n[decider]\nviews = [\"names\"]\n").unwrap();
    let both = std::env::temp_dir().join(format!("{}-both.toml", dir.file_name().unwrap().to_string_lossy()));
    std::fs::write(&both, "[select]\ngroup_threshold = 0.0\n").unwrap();
    let (url, _) = fake_api(200, 0.01);
    let online = select_with(&dir, &[("PERPLEXITY_API_KEY", "fake"), ("DECIDERTEST_BASE_URL", &url)], &["--config", names_only.to_str().unwrap()]);
    assert!(selected(&online).len() <= 1, "only the 25% top-n cap: {:?}", selected(&online));
    // Offline with both views: every names answer is cached, no body answer is.
    let offline = select_with(&dir, &[("DECIDERTEST_BASE_URL", &url)], &["--offline", "--config", both.to_str().unwrap()]);
    let picks = selected(&offline);
    assert_eq!(picks.len(), 3, "{picks:?}");
    assert!(picks.iter().all(|(_, why)| why == &["uncached"]), "{picks:?}");
}

#[test]
fn a_body_gate_keeps_tests_past_it_when_part_of_the_names_pass_failed() {
    let dir = repo();
    let gate = std::env::temp_dir().join(format!("{}-gate.toml", dir.file_name().unwrap().to_string_lossy()));
    std::fs::write(&gate, "[select]\ngroup_threshold = 0.0\n\n[decider]\nbody_gate = 0.05\nbatch = 1\nconcurrency = 1\n").unwrap();
    let (url, count) = fake_api_failing(200, 0.99, Some(r#""name":"strings_concat""#));
    let report = select_with(&dir, &[("PERPLEXITY_API_KEY", "fake"), ("DECIDERTEST_BASE_URL", &url)], &["--config", gate.to_str().unwrap()]);
    // The screen request and three names requests, one refused; no body pass after a failure.
    assert_eq!(*count.lock().unwrap(), 4, "{}", report["decider"]);
    let picks = selected(&report);
    assert_eq!(picks.len(), 3, "{picks:?}");
    for c in report["candidates"].as_array().unwrap() {
        // A test past the gate without its body answer is not judged (no rank), but kept.
        assert_eq!(c["reasons"], json!(["decider-error"]), "{c}");
        assert!(c["ranks"]["names"].is_null() && c["nouls"]["body"].is_null(), "{c}");
    }
}

#[test]
fn a_body_gate_asks_the_body_only_after_a_high_enough_names_answer() {
    for (noul, asked, requests) in [(0.01, 3, 1), (0.99, 6, 2)] {
        let dir = repo();
        let gate = std::env::temp_dir().join(format!("{}-gate.toml", dir.file_name().unwrap().to_string_lossy()));
        std::fs::write(&gate, "[select]\ngroup_threshold = 0.0\n\n[decider]\nbody_gate = 0.05\n").unwrap();
        let (url, count) = fake_api(200, noul);
        let report = select_with(&dir, &[("PERPLEXITY_API_KEY", "fake"), ("DECIDERTEST_BASE_URL", &url)], &["--config", gate.to_str().unwrap()]);
        let judge = report["decider"]["stages"].as_array().unwrap().iter().find(|s| s["stage"] == "judge").unwrap().clone();
        assert_eq!((judge["asked"].as_u64(), judge["requests"].as_u64()), (Some(asked), Some(requests)), "{noul}: {judge}");
        assert_eq!(report["decider"]["total"]["requests"].as_u64(), Some(*count.lock().unwrap() as u64));
        for c in report["candidates"].as_array().unwrap() {
            assert_eq!(c["nouls"]["names"], noul, "{c}");
            assert_eq!(c["nouls"]["body"].is_null(), noul < 0.05, "{c}");
            // A body question the gate skipped leaves the test judged, not unjudged.
            assert!(c["score"].is_number(), "{c}");
        }
        let picks = selected(&report).len();
        assert!(if noul < 0.05 { picks <= 1 } else { picks == 3 }, "only the 25% top-n cap below the threshold: {:?}", selected(&report));
    }
}
