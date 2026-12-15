//! Batched, cached, concurrent Perplexity Decider `noul` questions over the Decisions API
//! (`POST {base_url}/decisions`).
//!
//! One request carries the change as `state` (billed once per request) and up to `batch` named
//! `noul` questions, one per test or module group. Each answer is the model's probability of
//! "yes", 0 to 1. Errors follow the API's documented handling: a 429 waits `Retry-After`, a
//! 500/502/503/504 backs off and retries, a 400 is never retried, and a non-200 body is never
//! parsed as an answer (a 504 may be HTML).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::Wording;
use crate::scan::TestFn;

const TEST_QUESTION: &str = "Could the code change in `change` make `test` pass or fail differently than before, because `test` exercises the changed code directly or through functions, types, constants, data or behavior it depends on?";
const TEST_TRUE: &str =
    "The test calls, constructs or depends on changed code, or on behavior the change alters, so its outcome could change.";
const TEST_FALSE: &str = "The test only exercises code that the change neither touches nor affects.";
const NAMES_QUESTION: &str = "Judging from where `test` lives and what it is called, could the code change in `change` make `test` pass or fail differently than before, because `test` likely exercises the changed code directly or through functions, types, constants, data or behavior it depends on?";
const GROUP_QUESTION: &str = "Could the code change in `change` make any test in `group` pass or fail differently than before, because those tests exercise the changed code directly or through functions, types, constants, data or behavior they depend on?";
const GROUP_TRUE: &str = "The tests in the group call, construct or depend on changed code, or on behavior the change alters, so their outcome could change.";
const GROUP_FALSE: &str = "The tests in the group only exercise code that the change neither touches nor affects.";
/// Statuses retried with backoff; 429 waits `Retry-After` instead when the server sends one.
const RETRY_STATUSES: [u16; 5] = [429, 500, 502, 503, 504];
/// Tries per request, the first included.
const ATTEMPTS: u32 = 4;
/// The longest backoff between tries (a 429's `Retry-After` is honored up to the deadline).
const MAX_PAUSE: Duration = Duration::from_secs(20);
/// Default `decider.request_timeout_secs`: one large request's own time limit, well inside the
/// default 60 s run budget so the halves of a request that hangs still have time; the run's
/// deadline still caps it. (A request of 800 questions answered in about 6 s when measured.)
pub const REQUEST_TIMEOUT_SECS: u64 = 25;
/// Default `decider.split_above`: a batch larger than this that times out (504, or the request
/// limit) is split in two and each half asked again, instead of resending the same body; smaller
/// ones retry as is.
pub const SPLIT_ABOVE: usize = 16;
/// `Retry-After` values above this are treated as absent.
const MAX_RETRY_AFTER_SECS: f64 = 3600.0;
/// Bump to orphan every cached answer (a change to the question wording does this by itself,
/// since the questions are part of the key).
const CACHE_VERSION: &[u8] = b"decidertest answers v2";
/// Ends every cache line, so a line cut short by a crash or a full disk is never read as an answer.
const LINE_END: &str = "ok";

/// Price per input token of `model` in USD (output tokens are free): $0.01 per million for the
/// Flash models, $0.02 per million for the others.
pub fn usd_per_input_token(model: &str) -> f64 {
    let per_million = if model.contains("flash") { 0.01 } else { 0.02 };
    per_million / 1_000_000.0
}

pub struct Client {
    url: String,
    /// `None` = offline: answers come from the cache only.
    key: Option<String>,
    model: String,
    agent: ureq::Agent,
    cache_dir: PathBuf,
    /// Every request (retries included) ends by then: Decider never blocks past
    /// `decider.timeout_secs`.
    deadline: Instant,
    /// Spacing between request starts, from `decider.requests_per_second`.
    interval: Duration,
    /// When the next request may start.
    next_slot: Mutex<Instant>,
    /// The first failure; later requests fail at once with it.
    dead: Mutex<Option<String>>,
    /// 429 answers so far, across threads.
    rate_limited: AtomicUsize,
    /// A batch of more than `split_above` questions gets `request_timeout` as its own limit, and
    /// is split in two when it times out or gets a 504.
    request_timeout: Duration,
    split_above: usize,
}

/// The shared instructions `Wording::Compact` puts in `state` (as `task`) once per request, in
/// place of the sentence and criteria every `Wording::Full` question repeats.
pub const COMPACT_TASK: &str = "Each question is one Rust test (\"test:\" package, file, module path; with \"source:\" its code) or one module's tests (\"group:\"). Answer yes if the code change in `change` could make the test (for a group: any of its tests) pass or fail differently than before, because it exercises the changed code directly or through functions, types, constants, data or behavior it depends on: it calls, constructs or depends on changed code, or on behavior the change alters. Answer no if it only exercises code that the change neither touches nor affects. Without source, judge from where the test lives and what it is called.";

/// The `state` for `change`: as is for `Wording::Full`; with [`COMPACT_TASK`] for `Compact`.
pub fn state(wording: Wording, change: Value) -> Value {
    match wording {
        Wording::Full => json!({"change": change}),
        Wording::Compact => json!({"task": COMPACT_TASK, "change": change}),
    }
}

fn test_line(package: &str, test: &TestFn) -> String {
    let path = if test.module.is_empty() { test.name.clone() } else { format!("{}::{}", test.module, test.name) };
    format!("test: {package} {} {path}", test.file)
}

/// Stage-2 `names` view: the test's identity only.
pub fn names_question(wording: Wording, package: &str, test: &TestFn) -> Value {
    if wording == Wording::Compact {
        return json!({"type": "noul", "instructions": test_line(package, test)});
    }
    json!({
        "type": "noul",
        "instructions": {
            "test": {"package": package, "module": test.module, "name": test.name, "file": test.file},
            "question": NAMES_QUESTION,
        },
        "criteria": {"true": TEST_TRUE, "false": TEST_FALSE},
    })
}

/// Stage-2 `body` view: the test's source.
pub fn body_question(wording: Wording, package: &str, test: &TestFn, max_test_chars: usize) -> Value {
    let source = truncate(&test.source, max_test_chars);
    if wording == Wording::Compact {
        return json!({"type": "noul", "instructions": format!("{}\nsource:\n{source}", test_line(package, test))});
    }
    json!({
        "type": "noul",
        "instructions": {
            "test": {
                "package": package,
                "module": test.module,
                "name": test.name,
                "file": test.file,
                "source": source,
            },
            "question": TEST_QUESTION,
        },
        "criteria": {"true": TEST_TRUE, "false": TEST_FALSE},
    })
}

/// Stage-1 screening question: every test of one (package, file, module) group. The test names
/// share `context`'s budget (`max_group_chars`) so a huge module cannot blow the token limit.
pub fn group_question(wording: Wording, package: &str, file: &str, module: &str, tests: &[&str], context: &str, max_chars: usize) -> Value {
    let tests: Vec<String> = tests.iter().map(|t| (*t).to_owned()).collect();
    let tests = capped_list(&tests, max_chars.max(200));
    if wording == Wording::Compact {
        let text = format!("group: {package} {file} {module}\ntests: {}\ncontext:\n{context}", tests.join(", "));
        return json!({"type": "noul", "instructions": text});
    }
    json!({
        "type": "noul",
        "instructions": {
            "group": {
                "package": package,
                "file": file,
                "module": module,
                "tests": tests,
                "context": context,
            },
            "question": GROUP_QUESTION,
        },
        "criteria": {"true": GROUP_TRUE, "false": GROUP_FALSE},
    })
}

#[derive(Default)]
pub struct Usage {
    pub asked: usize,
    pub requests: u32,
    /// Questions answered from the cache.
    pub cache_hits: u32,
    /// Requests rejected as too large and retried as two halves.
    pub splits: u32,
    /// Offline: questions whose answer was not cached.
    pub uncached: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub wall_ms: u128,
    /// 429 answers received (each waited `Retry-After` or backed off before its retry).
    pub rate_limited: u32,
    pub failures: Vec<String>,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.requests += other.requests;
        self.cache_hits += other.cache_hits;
        self.splits += other.splits;
        self.uncached += other.uncached;
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.rate_limited += other.rate_limited;
        self.failures.extend(other.failures);
    }

    pub fn est_cost_usd(&self, model: &str) -> f64 {
        self.input_tokens as f64 * usd_per_input_token(model)
    }
}

#[derive(Debug)]
enum Batch {
    Answered { nouls: Vec<f64>, input_tokens: u64, output_tokens: u64 },
    /// The API refused the body size (413, over 32 MiB): two halves may pass. (A 400 over the
    /// 256K-token limit is per question, the server already groups questions to fit, so
    /// splitting cannot help it: it fails.)
    TooLarge { detail: String, cached: bool },
    /// A large batch timed out (504 or `request_timeout`): two halves are asked instead.
    Slow,
    /// Offline.
    Uncached,
    Failed(String),
}

/// One question's outcome.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answer {
    /// Probability of "yes", 0 to 1.
    Noul(f64),
    /// The request failed (after retries) or its answer was malformed.
    Failed,
    /// Offline and not in the cache.
    Uncached,
}

/// A request's answer and cost, for `doctor`.
pub struct Ping {
    pub noul: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub ms: u128,
}

impl Client {
    /// `key` = `None` makes the client offline (cache only). Every request this client makes,
    /// retries included, ends within `timeout_secs` of its creation; request starts are spaced
    /// to at most `requests_per_second`.
    pub fn new(base_url: &str, model: &str, key: Option<String>, timeout_secs: u64, requests_per_second: u32, cache_dir: &Path) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(timeout_secs)))
            .build();
        let _ = std::fs::create_dir_all(cache_dir);
        let now = Instant::now();
        Client {
            url: format!("{}/decisions", base_url.trim_end_matches('/')),
            key,
            model: model.to_owned(),
            agent: ureq::Agent::new_with_config(config),
            cache_dir: cache_dir.to_owned(),
            deadline: now + Duration::from_secs(timeout_secs),
            interval: Duration::from_secs(1) / requests_per_second.max(1),
            next_slot: Mutex::new(now),
            dead: Mutex::new(None),
            rate_limited: AtomicUsize::new(0),
            request_timeout: Duration::from_secs(REQUEST_TIMEOUT_SECS),
            split_above: SPLIT_ABOVE,
        }
    }

    /// Sets when a large batch that times out is split (`decider.request_timeout_secs`,
    /// `decider.split_above`).
    pub fn with_split(mut self, request_timeout_secs: u64, split_above: usize) -> Self {
        self.request_timeout = Duration::from_secs(request_timeout_secs);
        self.split_above = split_above;
        self
    }

    /// A client for `[decider]`; `key` = `None` is offline.
    pub fn from_config(cfg: &crate::config::Decider, key: Option<String>) -> Self {
        Client::new(&cfg.base_url, &cfg.model, key, cfg.timeout_secs, cfg.requests_per_second, &cfg.cache_dir)
            .with_split(cfg.request_timeout_secs, cfg.split_above)
    }

    /// Asks one `noul` per question. Each answer is cached on its own, keyed by sha256 of the
    /// endpoint, the model, the state and the question, so a question asked again under the same
    /// change is free however the batches fall; only uncached questions are sent, up to `batch`
    /// per request. The answers to one (endpoint, model, state) live in one append-only file,
    /// read once per call. A request the API refuses as too large is retried as two halves,
    /// recursively. After the first failed request every later one fails at once with the same
    /// cause (any failure sends selection to `on_decider_error`).
    pub fn judge(&self, state: &Value, questions: &[Value], batch: usize, concurrency: usize) -> (Vec<Answer>, Usage) {
        let started = Instant::now();
        let limited_before = self.rate_limited.load(Ordering::Relaxed);
        let mut usage = Usage { asked: questions.len(), ..Usage::default() };
        let mut h = Sha256::new();
        h.update(CACHE_VERSION);
        h.update(b"\0");
        h.update(self.url.as_bytes());
        h.update(b"\0");
        h.update(self.model.as_bytes());
        h.update(b"\0");
        h.update(state.to_string().as_bytes());
        let scope = h.finalize();
        let store = Store { path: self.cache_dir.join(format!("{}.answers", hex(&scope))), file: Mutex::new(None) };
        let cached = store.load();
        let keys: Vec<String> = questions
            .iter()
            .map(|q| {
                let mut h = Sha256::new();
                h.update(scope);
                h.update(q.to_string().as_bytes());
                hex(&h.finalize())
            })
            .collect();
        let mut answers: Vec<Answer> = Vec::with_capacity(questions.len());
        let mut todo: Vec<usize> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            match cached.get(key.as_str()) {
                Some(&n) => {
                    usage.cache_hits += 1;
                    answers.push(Answer::Noul(n));
                }
                None => {
                    todo.push(i);
                    answers.push(Answer::Uncached);
                }
            }
        }

        let ask: Vec<Value> = todo.iter().map(|&i| questions[i].clone()).collect();
        let ask_keys: Vec<&str> = todo.iter().map(|&i| keys[i].as_str()).collect();
        let chunks: Vec<(&[Value], &[&str])> = ask.chunks(batch.max(1)).zip(ask_keys.chunks(batch.max(1))).collect();
        let next = AtomicUsize::new(0);
        let mut results: Vec<Option<(Vec<Answer>, Usage)>> = chunks.iter().map(|_| None).collect();
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..concurrency.clamp(1, chunks.len().max(1)))
                .map(|_| {
                    s.spawn(|| {
                        let mut done = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(&(qs, ks)) = chunks.get(i) else { break };
                            let mut usage = Usage::default();
                            let nouls = self.ask_split(state, qs, ks, &store, &mut usage);
                            done.push((i, (nouls, usage)));
                        }
                        done
                    })
                })
                .collect();
            for w in workers {
                for (i, r) in w.join().unwrap_or_default() {
                    results[i] = Some(r);
                }
            }
        });

        let mut fresh = Vec::with_capacity(todo.len());
        for (i, r) in results.into_iter().enumerate() {
            match r {
                Some((got, u)) => {
                    fresh.extend(got);
                    usage.add(u);
                }
                None => {
                    usage.failures.push(format!("batch {i}: worker panicked"));
                    fresh.extend(std::iter::repeat_n(Answer::Failed, chunks[i].0.len()));
                }
            }
        }
        for (&i, a) in todo.iter().zip(fresh) {
            answers[i] = a;
        }
        usage.wall_ms = started.elapsed().as_millis();
        usage.rate_limited = (self.rate_limited.load(Ordering::Relaxed) - limited_before) as u32;
        (answers, usage)
    }

    /// The request body: exactly `model`, `state` and `questions` (the API rejects any other
    /// top-level field). Questions are named `q0`, `q1`, … in batch order.
    fn body(&self, state: &Value, qs: &[Value]) -> String {
        let questions: Map<String, Value> = qs.iter().enumerate().map(|(i, q)| (format!("q{i}"), q.clone())).collect();
        json!({"model": self.model, "state": state, "questions": questions}).to_string()
    }

    /// Asks `qs` (answer keys `keys`), splitting on size refusals; stores each answer.
    fn ask_split(&self, state: &Value, qs: &[Value], keys: &[&str], store: &Store, usage: &mut Usage) -> Vec<Answer> {
        let body = self.body(state, qs);
        match self.ask(&body, qs.len(), true) {
            Batch::Answered { nouls, input_tokens, output_tokens } => {
                usage.requests += 1;
                usage.input_tokens += input_tokens;
                usage.output_tokens += output_tokens;
                store.append(keys, &nouls);
                nouls.into_iter().map(Answer::Noul).collect()
            }
            outcome @ (Batch::TooLarge { .. } | Batch::Slow) if qs.len() > 1 => {
                if !matches!(outcome, Batch::TooLarge { cached: true, .. }) {
                    usage.requests += 1;
                }
                usage.splits += 1;
                let mid = qs.len() / 2;
                let ((a, b), (ka, kb)) = (qs.split_at(mid), keys.split_at(mid));
                // One half after the other: a split never puts more than one request of this batch
                // in flight, so `decider.concurrency` still bounds the requests in flight.
                let mut nouls = self.ask_split(state, a, ka, store, usage);
                nouls.extend(self.ask_split(state, b, kb, store, usage));
                nouls
            }
            Batch::Uncached => {
                usage.uncached += qs.len();
                vec![Answer::Uncached; qs.len()]
            }
            Batch::Slow => {
                usage.requests += 1;
                usage.failures.push("HTTP 504 (the model did not answer in time)".into());
                vec![Answer::Failed; qs.len()]
            }
            Batch::TooLarge { detail: why, .. } | Batch::Failed(why) => {
                usage.requests += 1;
                usage.failures.push(why);
                vec![Answer::Failed; qs.len()]
            }
        }
    }
}

/// One (endpoint, model, state)'s answers: lines `<question key> <noul>`, appended as batches
/// return.
struct Store {
    path: PathBuf,
    file: Mutex<Option<std::fs::File>>,
}

impl Store {
    fn load(&self) -> HashMap<String, f64> {
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        text.lines()
            .filter_map(|l| {
                let mut parts = l.split(' ');
                let (k, n, end) = (parts.next()?, parts.next()?, parts.next()?);
                if end != LINE_END || parts.next().is_some() || k.len() != 64 {
                    return None;
                }
                let n: f64 = n.parse().ok()?;
                (0.0..=1.0).contains(&n).then(|| (k.to_owned(), n))
            })
            .collect()
    }

    /// One write per batch, in append mode, so concurrent writers never interleave within a line.
    fn append(&self, keys: &[&str], nouls: &[f64]) {
        let mut text = String::new();
        for (k, n) in keys.iter().zip(nouls) {
            text.push_str(k);
            text.push(' ');
            text.push_str(&n.to_string());
            text.push(' ');
            text.push_str(LINE_END);
            text.push('\n');
        }
        let Ok(mut file) = self.file.lock() else { return };
        if file.is_none() {
            *file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }
        if let Some(f) = file.as_mut() {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

impl Client {
    /// Sends one request. With `use_cache`, a size refusal cached for this exact body splits at
    /// once without a network call.
    fn ask(&self, body: &str, n: usize, use_cache: bool) -> Batch {
        let mut h = Sha256::new();
        h.update(self.url.as_bytes());
        h.update(b"\0");
        h.update(body.as_bytes());
        let refusal = self.cache_dir.join(format!("{}.too-large", hex(&h.finalize())));
        if use_cache && let Ok(detail) = std::fs::read_to_string(&refusal) {
            return Batch::TooLarge { detail, cached: true };
        }
        let Some(key) = &self.key else { return Batch::Uncached };
        if let Some(why) = self.dead.lock().ok().and_then(|d| d.clone()) {
            return Batch::Failed(why);
        }
        let batch = self.post(key, body, n, &refusal);
        if let Batch::Failed(why) = &batch
            && let Ok(mut dead) = self.dead.lock()
        {
            dead.get_or_insert_with(|| why.clone());
        }
        batch
    }

    /// Holds every request start back until `until` (a 429's wait applies to all workers).
    fn hold_until(&self, until: Instant) {
        if let Ok(mut next) = self.next_slot.lock() {
            *next = (*next).max(until);
        }
    }

    /// Waits for this request's start slot so starts stay `interval` apart across threads.
    /// `false` when the slot falls past the deadline.
    fn pace(&self) -> bool {
        let slot = {
            let Ok(mut next) = self.next_slot.lock() else { return true };
            let slot = (*next).max(Instant::now());
            *next = slot + self.interval;
            slot
        };
        if slot >= self.deadline {
            return false;
        }
        std::thread::sleep(slot.saturating_duration_since(Instant::now()));
        true
    }

    fn post(&self, key: &str, body: &str, n: usize, refusal: &Path) -> Batch {
        const TIMED_OUT: &str = "timed out (decider.timeout_secs)";
        let mut attempt = 0;
        let text = loop {
            if !self.pace() || Instant::now() >= self.deadline {
                return Batch::Failed(TIMED_OUT.into());
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            // A large batch gets its own limit, so one that hangs is split while the run still has
            // time; otherwise the run's deadline is the only limit.
            let own_limit = n > self.split_above && left > self.request_timeout;
            let sent = self
                .agent
                .post(&self.url)
                .config()
                .timeout_global(Some(if own_limit { self.request_timeout } else { left }))
                .build()
                .header("Authorization", format!("Bearer {key}"))
                .content_type("application/json")
                .send(body.as_bytes());
            let mut resp = match sent {
                Ok(r) => r,
                Err(ureq::Error::Timeout(_)) if own_limit => return Batch::Slow,
                Err(ureq::Error::Timeout(_)) => return Batch::Failed(TIMED_OUT.into()),
                Err(e) => return Batch::Failed(format!("cannot reach {}: {e}", self.url)),
            };
            let status = resp.status().as_u16();
            let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(parse_retry_after);
            let json_body = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains("json"));
            let text = match resp.body_mut().read_to_string() {
                Ok(text) => text,
                Err(ureq::Error::Timeout(_)) if own_limit => return Batch::Slow,
                Err(ureq::Error::Timeout(_)) => return Batch::Failed(TIMED_OUT.into()),
                Err(e) if status == 200 => return Batch::Failed(format!("cannot read the answer: {e}")),
                Err(_) => String::new(),
            };
            if status == 200 {
                break text;
            }
            attempt += 1;
            if status == 429 {
                self.rate_limited.fetch_add(1, Ordering::Relaxed);
            }
            let detail = describe(status, json_body, &text);
            if status == 413 {
                write_atomic(refusal, &detail);
                return Batch::TooLarge { detail, cached: false };
            }
            if status == 504 && n > self.split_above {
                return Batch::Slow;
            }
            if status == 400 && over_context(&text) {
                return Batch::Failed(format!("{detail} (lower decider.max_state_chars, max_test_chars or max_group_chars)"));
            }
            if !RETRY_STATUSES.contains(&status) || attempt >= ATTEMPTS {
                return Batch::Failed(detail);
            }
            let backoff = Duration::from_millis(500 << (attempt - 1)).min(MAX_PAUSE);
            let pause = match (status, retry_after) {
                (429, Some(wait)) => wait.max(backoff.min(Duration::from_millis(500))),
                _ => backoff,
            };
            let resume = Instant::now() + pause;
            if resume >= self.deadline {
                return Batch::Failed(format!("{detail}; no time left to retry (decider.timeout_secs)"));
            }
            if status == 429 {
                self.hold_until(resume);
            }
            std::thread::sleep(pause);
        };
        parse(&text, n).unwrap_or_else(|why| Batch::Failed(format!("malformed answer: {why}")))
    }

    /// One tiny uncached question, for `doctor`.
    pub fn ping(&self) -> Result<Ping, String> {
        let state = json!({"change": {"diff": "-fn add(a: i32, b: i32) -> i32 { a + b }\n+fn add(a: i32, b: i32) -> i32 { a - b }"}});
        let question = json!({
            "type": "noul",
            "instructions": {"test": {"name": "adds_two_numbers", "source": "assert_eq!(add(2, 2), 4);"}, "question": TEST_QUESTION},
            "criteria": {"true": TEST_TRUE, "false": TEST_FALSE},
        });
        let started = Instant::now();
        match self.ask(&self.body(&state, &[question]), 1, false) {
            Batch::Answered { nouls, input_tokens, output_tokens, .. } => {
                Ok(Ping { noul: nouls[0], input_tokens, output_tokens, ms: started.elapsed().as_millis() })
            }
            Batch::TooLarge { detail, .. } | Batch::Failed(detail) => Err(detail),
            Batch::Slow => Err("timed out".into()),
            Batch::Uncached => Err("no API key".into()),
        }
    }
}

/// `Retry-After` in seconds (integer or decimal); the HTTP-date form is ignored (backoff applies).
fn parse_retry_after(v: &str) -> Option<Duration> {
    let secs: f64 = v.trim().parse().ok()?;
    (secs.is_finite() && (0.0..=MAX_RETRY_AFTER_SECS).contains(&secs)).then(|| Duration::from_secs_f64(secs))
}

/// One line for a non-200 answer: the status, what it means, and the API's `error.message` when
/// the body is JSON. Other bodies (a 504 may be an HTML page) are never quoted.
fn describe(status: u16, json_body: bool, text: &str) -> String {
    let what = match status {
        400 => " (request rejected)",
        401 | 403 => " (API key rejected)",
        404 => " (not found: check decider.base_url)",
        413 => " (request body too large)",
        429 => " (rate limited)",
        504 => " (the model did not answer in time)",
        500..=599 => " (server error)",
        _ => "",
    };
    let message = json_body
        .then(|| serde_json::from_str::<Value>(text).ok())
        .flatten()
        .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_owned));
    match message {
        Some(m) => format!("HTTP {status}{what}: {}", truncate(m.trim(), 200)),
        None => format!("HTTP {status}{what}"),
    }
}

/// A 400 that names the input-token limit (`state` plus one question must stay under 256K), e.g.
/// "Decision question requires 1288959 tokens with context, exceeding maximum context length".
fn over_context(text: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return false };
    let Some(m) = v.get("error").and_then(|e| e.get("message")).and_then(Value::as_str) else { return false };
    let m = m.to_ascii_lowercase();
    m.contains("token") && ["limit", "exceed", "too long", "too large", "maximum", "context"].iter().any(|w| m.contains(w))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn write_atomic(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// A 200 body: every question `q0..q{n-1}` must have a `noul` answer in 0..=1, else the whole
/// batch fails (and selection falls back) rather than leaving some tests unjudged.
fn parse(text: &str, n: usize) -> Result<Batch, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("bad response JSON: {e}"))?;
    let answers = v.get("answers").and_then(Value::as_object).ok_or("response has no answers")?;
    let mut nouls = Vec::with_capacity(n);
    for i in 0..n {
        let name = format!("q{i}");
        let a = answers.get(&name).ok_or_else(|| format!("no answer for {name}"))?;
        if let Some(t) = a.get("type").and_then(Value::as_str)
            && t != "noul"
        {
            return Err(format!("{name} answered as {t}, not noul"));
        }
        let p = a.get("noul").and_then(Value::as_f64).ok_or_else(|| format!("{name} has no noul"))?;
        if !(0.0..=1.0).contains(&p) {
            return Err(format!("{name}: noul {p} is outside 0..1"));
        }
        nouls.push(p);
    }
    let tokens = |k: &str| v.get("usage").and_then(|u| u.get(k)).and_then(Value::as_u64).unwrap_or(0);
    Ok(Batch::Answered {
        nouls,
        input_tokens: tokens("input_tokens"),
        output_tokens: tokens("output_tokens"),
    })
}

/// The items of `list` that fit in about `max` chars, then `"… and N more"` for the rest.
pub fn capped_list(list: &[String], max: usize) -> Vec<String> {
    let mut used = 0;
    let mut out = Vec::new();
    for (i, item) in list.iter().enumerate() {
        used += item.len() + 4;
        if used > max {
            out.push(format!("… and {} more", list.len() - i));
            break;
        }
        out.push(item.clone());
    }
    out
}

/// At most `max` chars of `s`, cut on a char boundary.
pub fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::sync::Arc;

    const KEY: &str = "test-key-not-real";

    /// One recorded request: request line, lower-cased headers, body.
    #[derive(Debug, Clone)]
    struct Seen {
        line: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
        }
    }

    /// A canned response: status, extra headers, body. `None` body = answer every question in the
    /// request with `noul`.
    struct Reply {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Option<String>,
        noul: f64,
    }

    fn json_reply(status: u16, body: &str) -> Reply {
        Reply { status, headers: vec![("Content-Type", "application/json".into())], body: Some(body.into()), noul: 0.0 }
    }

    fn answers(noul: f64) -> Reply {
        Reply { status: 200, headers: vec![("Content-Type", "application/json".into())], body: None, noul }
    }

    /// Serves `replies` in order, one per connection (`Connection: close`), recording each
    /// request; past the script every request gets a 500 so a stray call shows up.
    fn serve(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut headers = Vec::new();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    let (k, v) = h.split_once(':').unwrap();
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
                }
                let len: usize = headers.iter().find(|(k, _)| k == "content-length").map_or(0, |(_, v)| v.parse().unwrap());
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let reply = replies.next().unwrap_or_else(|| json_reply(500, r#"{"error":{"message":"unscripted request"}}"#));
                let text = reply.body.unwrap_or_else(|| {
                    let req: Value = serde_json::from_str(&body).unwrap();
                    let answers: Map<String, Value> = req["questions"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(|k| (k.clone(), json!({"type": "noul", "noul": reply.noul})))
                        .collect();
                    json!({"model": req["model"], "answers": answers, "usage": {"input_tokens": 100, "output_tokens": 1}}).to_string()
                });
                log.lock().unwrap().push(Seen { line: line.trim_end().to_owned(), headers, body });
                // A reply carrying `X-Stall: <ms>` is held that long, as a request that hangs.
                if let Some((_, ms)) = reply.headers.iter().find(|(k, _)| *k == "X-Stall") {
                    std::thread::sleep(Duration::from_millis(ms.parse().unwrap()));
                }
                let mut out = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n", reply.status, text.len());
                for (k, v) in &reply.headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                out.push_str(&text);
                let _ = stream.write_all(out.as_bytes());
            }
        });
        (url, seen)
    }

    fn client(url: &str, key: Option<&str>, cache: &Path) -> Client {
        Client::new(url, "pplx-decider-v1.3", key.map(str::to_owned), 30, 10, cache)
    }

    fn tmp() -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("decidertest-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state() -> Value {
        json!({"change": {"diff": "-a\n+b"}})
    }

    fn questions(n: usize) -> Vec<Value> {
        (0..n).map(|i| json!({"type": "noul", "instructions": {"test": {"name": format!("t{i}")}}})).collect()
    }

    #[test]
    fn request_has_only_model_state_and_named_noul_questions() {
        let (url, seen) = serve(vec![answers(0.75)]);
        let dir = tmp();
        let (got, usage) = client(&url, Some(KEY), &dir).judge(&state(), &questions(3), 100, 1);
        assert_eq!(got, vec![Answer::Noul(0.75); 3]);
        assert_eq!((usage.requests, usage.input_tokens, usage.output_tokens), (1, 100, 1));
        assert!(usage.failures.is_empty());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let req = &seen[0];
        assert_eq!(req.line, "POST /v1/decisions HTTP/1.1");
        assert_eq!(req.header("authorization"), Some(format!("Bearer {KEY}").as_str()));
        assert_eq!(req.header("x-api-key"), None);
        assert!(req.header("content-type").is_some_and(|c| c.starts_with("application/json")));
        let body: Value = serde_json::from_str(&req.body).unwrap();
        let mut top: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
        top.sort_unstable();
        assert_eq!(top, ["model", "questions", "state"]);
        assert_eq!(body["model"], "pplx-decider-v1.3");
        assert_eq!(body["state"], state());
        let qs = body["questions"].as_object().unwrap();
        assert_eq!(qs.keys().collect::<Vec<_>>(), ["q0", "q1", "q2"]);
        assert!(qs.values().all(|q| q["type"] == "noul"));
    }

    #[test]
    fn real_question_builders_are_noul_with_criteria() {
        let test = TestFn {
            file: "src/lib.rs".into(),
            module: "tests".into(),
            name: "adds".into(),
            start: 1,
            end: 3,
            source: "assert_eq!(add(2, 2), 4);".into(),
        };
        for q in [
            names_question(Wording::Full, "p", &test),
            body_question(Wording::Full, "p", &test, 10),
            group_question(Wording::Full, "p", "src/lib.rs", "tests", &["adds"], "use super::*;", 600),
        ] {
            assert_eq!(q["type"], "noul");
            assert!(q["instructions"]["question"].is_string());
            assert!(q["criteria"]["true"].is_string() && q["criteria"]["false"].is_string());
        }
        assert_eq!(body_question(Wording::Full, "p", &test, 10)["instructions"]["test"]["source"], "assert_eq!");
    }

    #[test]
    fn compact_questions_carry_only_their_test_and_never_read_full_answers() {
        let test = TestFn {
            file: "src/lib.rs".into(),
            module: "tests".into(),
            name: "adds".into(),
            start: 1,
            end: 3,
            source: "assert_eq!(add(2, 2), 4);".into(),
        };
        assert_eq!(names_question(Wording::Compact, "p", &test), json!({"type": "noul", "instructions": "test: p src/lib.rs tests::adds"}));
        assert_eq!(body_question(Wording::Compact, "p", &test, 10)["instructions"], "test: p src/lib.rs tests::adds\nsource:\nassert_eq!");
        let group = group_question(Wording::Compact, "p", "src/lib.rs", "tests", &["adds", "subs"], "use super::*;", 600);
        assert_eq!(group["instructions"], "group: p src/lib.rs tests\ntests: adds, subs\ncontext:\nuse super::*;");
        assert!(group.get("criteria").is_none());
        let change = json!({"diff": "-a\n+b"});
        assert_eq!(super::state(Wording::Full, change.clone()), json!({"change": change}));
        assert_eq!(super::state(Wording::Compact, change.clone())["task"], COMPACT_TASK);

        // A full-wording answer is never read for the compact question of the same test.
        let (url, seen) = serve(vec![answers(0.9), answers(0.1)]);
        let dir = tmp();
        let c = client(&url, Some(KEY), &dir);
        let (full, _) = c.judge(&super::state(Wording::Full, change.clone()), &[names_question(Wording::Full, "p", &test)], 100, 1);
        let (compact, usage) = c.judge(&super::state(Wording::Compact, change), &[names_question(Wording::Compact, "p", &test)], 100, 1);
        assert_eq!((full, compact), (vec![Answer::Noul(0.9)], vec![Answer::Noul(0.1)]));
        assert_eq!((usage.cache_hits, seen.lock().unwrap().len()), (0, 2));
    }

    #[test]
    fn answers_are_cached_per_question_and_scoped_by_model() {
        let (url, seen) = serve(vec![answers(0.4), answers(0.9), answers(0.2)]);
        let dir = tmp();
        let c = client(&url, Some(KEY), &dir);
        let (a, _) = c.judge(&state(), &questions(2), 100, 1);
        assert_eq!(a, vec![Answer::Noul(0.4); 2]);
        // Same questions: no request. One more question: only it is sent.
        let (b, usage) = c.judge(&state(), &questions(3), 100, 1);
        assert_eq!(b, vec![Answer::Noul(0.4), Answer::Noul(0.4), Answer::Noul(0.9)]);
        assert_eq!((usage.cache_hits, usage.requests), (2, 1));
        assert_eq!(seen.lock().unwrap().len(), 2);
        let sent: Value = serde_json::from_str(&seen.lock().unwrap()[1].body).unwrap();
        assert_eq!(sent["questions"].as_object().unwrap().len(), 1);
        // Offline with the same cache: answered, no request.
        let (c2, usage) = client(&url, None, &dir).judge(&state(), &questions(3), 100, 1);
        assert_eq!(c2, b);
        assert_eq!((usage.cache_hits, usage.requests, usage.uncached), (3, 0, 0));
        // Another model never reads these answers.
        let other = Client::new(&url, "pplx-decider-flash-v1.3", Some(KEY.into()), 30, 10, &dir);
        let (d, usage) = other.judge(&state(), &questions(1), 100, 1);
        assert_eq!((d[0], usage.cache_hits, usage.requests), (Answer::Noul(0.2), 0, 1));
    }

    #[test]
    fn offline_without_cache_is_uncached_and_sends_nothing() {
        let (url, seen) = serve(vec![]);
        let (got, usage) = client(&url, None, &tmp()).judge(&state(), &questions(2), 100, 1);
        assert_eq!(got, vec![Answer::Uncached; 2]);
        assert_eq!((usage.uncached, usage.requests), (2, 0));
        assert!(usage.failures.is_empty());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_429_waits_retry_after_then_succeeds() {
        let mut limited = json_reply(429, r#"{"error":{"message":"rate limited"}}"#);
        limited.headers.push(("Retry-After", "1".into()));
        let (url, seen) = serve(vec![limited, answers(0.5)]);
        let started = Instant::now();
        let (got, usage) = client(&url, Some(KEY), &tmp()).judge(&state(), &questions(1), 100, 1);
        assert_eq!(got, vec![Answer::Noul(0.5)]);
        assert!(usage.failures.is_empty());
        assert!(started.elapsed() >= Duration::from_secs(1), "waited {:?}", started.elapsed());
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(usage.rate_limited, 1);
    }

    #[test]
    fn a_504_with_an_html_body_is_retried_and_never_parsed_or_quoted() {
        let html = || Reply {
            status: 504,
            headers: vec![("Content-Type", "text/html".into())],
            body: Some("<html><body>504 Gateway Time-out</body></html>".into()),
            noul: 0.0,
        };
        let (url, seen) = serve(vec![html(), answers(0.3)]);
        let (got, _) = client(&url, Some(KEY), &tmp()).judge(&state(), &questions(1), 100, 1);
        assert_eq!(got, vec![Answer::Noul(0.3)]);
        assert_eq!(seen.lock().unwrap().len(), 2);

        let (url, seen) = serve((0..ATTEMPTS).map(|_| html()).collect());
        let (got, usage) = client(&url, Some(KEY), &tmp()).judge(&state(), &questions(2), 100, 1);
        assert_eq!(got, vec![Answer::Failed; 2]);
        assert_eq!(seen.lock().unwrap().len(), ATTEMPTS as usize);
        assert_eq!(usage.failures, ["HTTP 504 (the model did not answer in time)"]);
    }

    #[test]
    fn a_400_is_not_retried_and_stops_later_requests() {
        let (url, seen) = serve(vec![json_reply(
            400,
            r#"{"error":{"message":"The request body is not valid JSON for the Decisions API, or has an unknown or mistyped field.","type":"invalid_request_error"}}"#,
        )]);
        let c = client(&url, Some(KEY), &tmp());
        let (got, usage) = c.judge(&state(), &questions(4), 2, 1);
        assert_eq!(got, vec![Answer::Failed; 4]);
        assert_eq!(seen.lock().unwrap().len(), 1, "a 400 is never retried, and the second batch fails without a call");
        assert!(usage.failures[0].starts_with("HTTP 400 (request rejected): The request body is not valid JSON"));
        let (again, _) = c.judge(&json!({"other": 1}), &questions(1), 100, 1);
        assert_eq!(again, vec![Answer::Failed]);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_400_over_the_context_limit_fails_with_a_hint_without_splitting() {
        let (url, seen) = serve(vec![json_reply(
            400,
            r#"{"error":{"message":"Decision question requires 1288959 tokens with context, exceeding maximum context length (262144)","type":"invalid_request","code":"400"}}"#,
        )]);
        let (got, usage) = client(&url, Some(KEY), &tmp()).judge(&state(), &questions(4), 100, 1);
        assert_eq!(got, vec![Answer::Failed; 4]);
        assert_eq!((seen.lock().unwrap().len(), usage.splits), (1, 0));
        assert!(usage.failures[0].contains("lower decider.max_state_chars"));
    }

    #[test]
    fn a_504_on_a_large_batch_splits_it_instead_of_failing() {
        let html = Reply {
            status: 504,
            headers: vec![("Content-Type", "text/html".into())],
            body: Some("<html><body>504 Gateway Time-out</body></html>".into()),
            noul: 0.0,
        };
        let n = 2 * (SPLIT_ABOVE + 1);
        let (url, seen) = serve(vec![html, answers(0.1), answers(0.2)]);
        let dir = tmp();
        let (got, usage) = client(&url, Some(KEY), &dir).judge(&state(), &questions(n), n, 1);
        assert!(got.iter().all(|a| matches!(a, Answer::Noul(_))), "{got:?}");
        assert!(usage.failures.is_empty(), "{:?}", usage.failures);
        assert_eq!((usage.splits, usage.requests, seen.lock().unwrap().len()), (1, 3, 3));
        // The halves were asked as such, and nothing about the 504 was cached as a refusal.
        let sizes: Vec<usize> = seen.lock().unwrap().iter().map(|s| {
            serde_json::from_str::<Value>(&s.body).unwrap()["questions"].as_object().unwrap().len()
        }).collect();
        assert_eq!(sizes, [n, n / 2, n / 2]);
        assert!(!std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().path().extension().is_some_and(|x| x == "too-large")));
    }

    #[test]
    fn a_large_request_past_its_own_time_limit_is_split_within_the_run_budget() {
        let stall = Reply { status: 200, headers: vec![("X-Stall", "2500".into())], body: Some("{}".into()), noul: 0.0 };
        let (url, seen) = serve(vec![stall, answers(0.1), answers(0.2)]);
        // Only the batch of 6 gets the 1 s limit; its halves of 3 wait out the stalled reply on the run budget.
        let c = client(&url, Some(KEY), &tmp()).with_split(1, 5);
        let started = Instant::now();
        let (got, usage) = c.judge(&state(), &questions(6), 6, 1);
        assert_eq!(got, [vec![Answer::Noul(0.1); 3], vec![Answer::Noul(0.2); 3]].concat());
        assert!(usage.failures.is_empty(), "{:?}", usage.failures);
        assert_eq!((usage.splits, usage.requests, seen.lock().unwrap().len()), (1, 3, 3));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_413_splits_the_batch_and_caches_the_refusal() {
        let (url, seen) = serve(vec![json_reply(413, r#"{"error":{"message":"too big"}}"#), answers(0.1), answers(0.2)]);
        let dir = tmp();
        let (got, usage) = client(&url, Some(KEY), &dir).judge(&state(), &questions(2), 100, 1);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|a| matches!(a, Answer::Noul(_))));
        assert_eq!((usage.splits, usage.requests, seen.lock().unwrap().len()), (1, 3, 3));
    }

    #[test]
    fn a_rejected_key_fails_once_and_the_key_is_never_reported() {
        let (url, seen) = serve(vec![json_reply(401, r#"{"error":{"message":"Invalid API key","type":"authentication_error"}}"#)]);
        let (got, usage) = client(&url, Some(KEY), &tmp()).judge(&state(), &questions(1), 100, 1);
        assert_eq!(got, vec![Answer::Failed]);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(usage.failures, ["HTTP 401 (API key rejected): Invalid API key"]);
        // Unreachable server: the error names the URL, not the key.
        let (got, usage) = client("http://127.0.0.1:9/v1", Some(KEY), &tmp()).judge(&state(), &questions(1), 100, 1);
        assert_eq!(got, vec![Answer::Failed]);
        assert!(usage.failures[0].starts_with("cannot reach http://127.0.0.1:9/v1/decisions"));
        assert!(!usage.failures[0].contains(KEY));
    }

    #[test]
    fn a_malformed_answer_fails_the_whole_batch() {
        for body in [
            r#"{"answers":{"q0":{"type":"noul","noul":0.5}}}"#,
            r#"{"answers":{"q0":{"type":"noul","noul":0.5},"q1":{"type":"noul","noul":1.5}}}"#,
            r#"{"answers":{"q0":{"type":"noul","noul":0.5},"q1":{"type":"score","score":1}}}"#,
            "not json",
        ] {
            let (url, _) = serve(vec![json_reply(200, body)]);
            let (got, usage) = client(&url, Some(KEY), &tmp()).judge(&state(), &questions(2), 100, 1);
            assert_eq!(got, vec![Answer::Failed; 2], "{body}");
            assert!(usage.failures[0].starts_with("malformed answer"), "{body}");
        }
    }

    #[test]
    fn request_starts_are_paced() {
        let (url, seen) = serve(vec![answers(0.5), answers(0.5), answers(0.5)]);
        let c = Client::new(&url, "pplx-decider-v1.3", Some(KEY.into()), 30, 4, &tmp());
        let started = Instant::now();
        let (got, _) = c.judge(&state(), &questions(3), 1, 3);
        assert!(got.iter().all(|a| matches!(a, Answer::Noul(_))));
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert!(started.elapsed() >= Duration::from_millis(500), "3 starts at 4/s take at least 0.5 s");
    }

    #[test]
    fn pricing_follows_the_model() {
        let u = Usage { input_tokens: 1_000_000, ..Usage::default() };
        assert!((u.est_cost_usd("pplx-decider-v1.3") - 0.02).abs() < 1e-12);
        assert!((u.est_cost_usd("pplx-decider-flash-v1.3") - 0.01).abs() < 1e-12);
    }

    #[test]
    fn retry_after_parses_seconds_only() {
        assert_eq!(parse_retry_after("2"), Some(Duration::from_secs(2)));
        assert_eq!(parse_retry_after(" 0.5 "), Some(Duration::from_millis(500)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-1"), None);
        assert_eq!(parse_retry_after("1e30"), None);
    }

    #[test]
    fn a_truncated_cache_line_is_not_an_answer() {
        let dir = tmp();
        let store = Store { path: dir.join("x.answers"), file: Mutex::new(None) };
        let k = "a".repeat(64);
        store.append(&[k.as_str()], &[0.75]);
        assert_eq!(store.load().get(&k), Some(&0.75));
        std::fs::write(&store.path, format!("{k} 0.75 ok\n{} 0", "b".repeat(64))).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get(&"b".repeat(64)), None);
    }
}
