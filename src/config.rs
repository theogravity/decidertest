//! `decidertest.toml`: schema, discovery, `[profile.X]` overlays and API-key resolution.
//!
//! Precedence: built-in defaults < file top level < `[profile.X]` < CLI flags (main.rs assigns
//! fields after [`load`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A versioned model, so thresholds stay calibrated; the `-latest` aliases move.
pub const DEFAULT_MODEL: &str = "pplx-decider-v1.3";
pub const DEFAULT_BASE_URL: &str = "https://api.perplexity.ai/v1";
pub const DEFAULT_KEY_ENV: &str = "PERPLEXITY_API_KEY";
/// Source name returned by [`Decider::resolve_key`] when the key came from `key_file`.
pub const KEY_FILE_SOURCE: &str = "key_file";
/// Source name returned by [`Decider::resolve_key`] for an env var in `key_env` other than the
/// default (which is returned by name).
pub const KEY_ENV_SOURCE: &str = "key_env";
/// The Decisions API allows 10 requests per second per organization.
pub const MAX_REQUESTS_PER_SECOND: u32 = 10;
/// `state` plus one question must stay under 256K input tokens. Code runs 3 to 4 chars per token,
/// but odd text can run near 1 (measured: 1.2), so these caps keep 250K chars in all.
pub const MAX_STATE_CHARS: usize = 200_000;
pub const MAX_QUESTION_CHARS: usize = 50_000;
/// Valid entries of `decider.views`.
pub const VIEWS: [&str; 2] = ["names", "body"];

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub select: Select,
    pub changes: Changes,
    pub paths: Paths,
    pub rules: Vec<Rule>,
    pub tests: Tests,
    pub decider: Decider,
    pub coverage: Coverage,
    /// The file the settings came from; `None` = built-in defaults.
    pub source: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Select {
    pub top_n: usize,
    pub top_fraction: f64,
    pub threshold: f64,
    pub group_threshold: f64,
    pub max_tests: usize,
    pub min_tests: usize,
    pub static_evidence: StaticEvidence,
    pub call_graph_depth: u8,
    pub macro_tests: bool,
    pub reach_depth: usize,
    pub non_rust: NonRust,
    pub on_decider_error: OnDeciderError,
    pub without_decider: WithoutDecider,
    pub runner: Runner,
}

impl Default for Select {
    fn default() -> Self {
        Self {
            top_n: 30,
            top_fraction: 0.25,
            // docs/agents.md, "Threshold": above the 0.2 static-evidence boost, so evidence alone
            // never passes, and low enough for Decider's conservative yes-probabilities (Jev's
            // 0.85 is rarely reached).
            threshold: 0.3,
            group_threshold: 0.1,
            max_tests: 0,
            min_tests: 0,
            static_evidence: StaticEvidence::Must,
            call_graph_depth: 2,
            // Off: on the benchmarks it found most of the failing tests discovery missed, but
            // about tripled the tokens on the cases with such tests (more tests to judge).
            macro_tests: false,
            reach_depth: 0,
            non_rust: NonRust::WholePackage,
            on_decider_error: OnDeciderError::Reach,
            without_decider: WithoutDecider::Reach,
            runner: Runner::Auto,
        }
    }
}

/// Which changes feed impact detection (`[changes]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Changes {
    pub mode: ChangeMode,
    pub default_branch: String,
    pub base: String,
    pub last: usize,
    pub since: String,
    pub recent: String,
    pub max_files: usize,
    pub max_lines: usize,
    pub include_untracked: bool,
    pub files: Vec<String>,
}

impl Default for Changes {
    fn default() -> Self {
        Self {
            mode: ChangeMode::Auto,
            default_branch: "auto".into(),
            base: String::new(),
            last: 1,
            since: "midnight".into(),
            recent: "midnight".into(),
            max_files: 60,
            max_lines: 3000,
            include_untracked: true,
            files: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeMode {
    /// Uncommitted work if dirty; else the branch vs the default branch; else the last commit.
    Auto,
    /// Staged + unstaged + untracked vs HEAD.
    Uncommitted,
    /// The index vs HEAD.
    Staged,
    /// The working tree vs the index.
    Unstaged,
    /// merge-base(default branch, HEAD) .. working tree.
    Branch,
    /// The last `changes.last` commits.
    Last,
    /// Commits since `changes.since`.
    Since,
    /// `changes.base` .. HEAD or the working tree.
    Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StaticEvidence {
    Must,
    Boost,
    Off,
}

/// How Decider questions are worded (`decider.wording`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wording {
    /// 0.1.0's: every question carries the full question sentence and yes/no criteria.
    Full,
    /// The question and criteria are said once in `state`; a question is only its test or group.
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NonRust {
    WholePackage,
    Decider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnDeciderError {
    Reach,
    Full,
    Fail,
}

/// What to select when Decider is off (no key, `--no-decider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WithoutDecider {
    /// Every test in reached crates.
    Reach,
    /// Only must-runs, tests with static evidence, rules and `tests.always`.
    Evidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Runner {
    /// `nextest` when cargo-nextest is installed, else `cargo`.
    Auto,
    Nextest,
    Cargo,
}

impl Runner {
    /// Resolves [`Runner::Auto`] to `Nextest` when a `cargo-nextest` executable is where cargo
    /// looks for subcommands (`$CARGO_HOME/bin`, then `PATH`), else `Cargo`; other values are
    /// returned unchanged. A lookup, not a `cargo nextest --version` run (~200 ms).
    pub fn resolve(self) -> Runner {
        if self != Runner::Auto {
            return self;
        }
        let home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
            .map(|h| h.join("bin"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let exe = format!("cargo-nextest{}", std::env::consts::EXE_SUFFIX);
        let found = home.into_iter().chain(std::env::split_paths(&path)).any(|dir| {
            std::fs::metadata(dir.join(&exe)).is_ok_and(|m| {
                #[cfg(unix)]
                let runnable = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
                #[cfg(not(unix))]
                let runnable = true;
                m.is_file() && runnable
            })
        });
        if found { Runner::Nextest } else { Runner::Cargo }
    }
}

/// What a changed file outside every workspace package (and every path dependency) does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outside {
    /// Packages whose Rust source names the file (a string literal holding its path, its
    /// basename or a parent directory) run whole; files nothing names are ignored.
    Referenced,
    /// Any such file runs the full suite.
    Full,
    /// Such files never affect selection.
    Ignore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Paths {
    pub ignore: Vec<String>,
    pub full_run: Vec<String>,
    pub outside: Outside,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            ignore: strings(&["**/*.md", "docs/**", ".github/**"]),
            // The root Cargo.toml and Cargo.lock are diffed semantically instead (select.rs).
            full_run: strings(&["rust-toolchain", "rust-toolchain.toml", ".cargo/**", ".config/nextest.toml"]),
            outside: Outside::Referenced,
        }
    }
}

/// `[[rule]]`: when any `when` glob matches a changed file, run the `run` filtersets, the whole
/// `packages` (reaching their reverse dependencies unless `reach = false`), or everything
/// (`full`). A rule adds to decidertest's own handling of the file; `exclusive = true` replaces it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    pub when: Vec<String>,
    pub run: Vec<String>,
    pub packages: Vec<String>,
    pub full: bool,
    /// The rule's must-runs replace decidertest's own handling of the matched file (the non-Rust
    /// whole-package run, the `referenced` match, the changed items of a `.rs` file).
    pub exclusive: bool,
    /// `packages` reach their reverse dependencies, as a changed package does.
    pub reach: bool,
}

impl Default for Rule {
    fn default() -> Self {
        Self { when: Vec::new(), run: Vec::new(), packages: Vec::new(), full: false, exclusive: false, reach: true }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tests {
    pub always: Vec<String>,
    pub never: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Decider {
    pub model: String,
    /// The Decisions endpoint is `{base_url}/decisions`.
    pub base_url: String,
    pub key_env: Vec<String>,
    /// `~` is expanded by [`load`].
    pub key_file: PathBuf,
    /// Each entry is one of [`VIEWS`]; [`load`] rejects anything else.
    pub views: Vec<String>,
    pub wording: Wording,
    /// Ask the body question only for tests whose names answer reaches this; 0 asks it of every
    /// judged test.
    pub body_gate: f64,
    pub batch: usize,
    pub concurrency: usize,
    /// Request starts per second, at most [`MAX_REQUESTS_PER_SECOND`].
    pub requests_per_second: u32,
    pub max_questions: usize,
    pub max_state_chars: usize,
    pub max_test_chars: usize,
    pub max_group_chars: usize,
    pub timeout_secs: u64,
    /// A batch of more than `split_above` questions gets this as its own time limit.
    pub request_timeout_secs: u64,
    /// Batches larger than this are split in two on a 504 or a request timeout.
    pub split_above: usize,
    /// `~` is expanded by [`load`].
    pub cache_dir: PathBuf,
}

impl Default for Decider {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL.into(),
            base_url: DEFAULT_BASE_URL.into(),
            key_env: strings(&[DEFAULT_KEY_ENV]),
            key_file: "~/.config/decidertest/api_key".into(),
            views: strings(&VIEWS),
            wording: Wording::Full,
            body_gate: 0.0,
            batch: 400,
            concurrency: 8,
            requests_per_second: 5,
            max_questions: 12000,
            max_state_chars: 24000,
            max_test_chars: 800,
            max_group_chars: 600,
            timeout_secs: 60,
            request_timeout_secs: crate::decider::REQUEST_TIMEOUT_SECS,
            split_above: crate::decider::SPLIT_ABOVE,
            cache_dir: "~/.cache/decidertest".into(),
        }
    }
}

impl Decider {
    /// The API key: the first non-empty env var in `key_env` order, then the contents of
    /// `key_file`. Returns the key (trimmed) and where it came from: the env var name or
    /// [`KEY_FILE_SOURCE`]. Never log the key itself.
    pub fn resolve_key(&self) -> Option<(String, &'static str)> {
        for name in &self.key_env {
            if let Ok(value) = std::env::var(name)
                && let Some(key) = trimmed(value)
            {
                return Some((key, static_name(name)));
            }
        }
        let key = trimmed(std::fs::read_to_string(&self.key_file).ok()?)?;
        Some((key, KEY_FILE_SOURCE))
    }
}

/// The per-test coverage map (`[coverage]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Coverage {
    /// Relative paths are from the repo root; `~` is expanded by [`load`].
    pub map: PathBuf,
    pub policy: CoveragePolicy,
    pub max_age_commits: usize,
    /// Directory holding `llvm-profdata` and `llvm-cov`; empty = search. `~` is expanded by [`load`].
    pub llvm_bin: PathBuf,
    /// Parallel mapping jobs in `coverage build`; 0 = one per core.
    pub jobs: usize,
}

impl Default for Coverage {
    fn default() -> Self {
        Self {
            map: ".decidertest/coverage.json.gz".into(),
            policy: CoveragePolicy::Gate,
            max_age_commits: 200,
            llvm_bin: PathBuf::new(),
            jobs: 0,
        }
    }
}

/// How tests the coverage map knows are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoveragePolicy {
    /// Drop tests that execute no changed function (and have no other evidence) before Decider.
    Gate,
    /// Tests that execute a changed function always run.
    Must,
    /// Tests that execute a changed function skip screening and score +0.2.
    Boost,
    Off,
}

impl CoveragePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            CoveragePolicy::Gate => "gate",
            CoveragePolicy::Must => "must",
            CoveragePolicy::Boost => "boost",
            CoveragePolicy::Off => "off",
        }
    }
}

/// On-disk shape of `decidertest.toml`.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    select: Select,
    paths: Paths,
    #[serde(rename = "rule")]
    rules: Vec<Rule>,
    changes: Changes,
    tests: Tests,
    decider: Decider,
    coverage: Coverage,
    profile: BTreeMap<String, toml::Table>,
}

/// Loads the config: `explicit` if given (must exist), else `decidertest.toml` at `repo_root`, else
/// `.config/decidertest.toml`, else built-in defaults; then overlays `[profile.<profile>]`, validates
/// and expands `~` in `key_file`/`cache_dir`/`coverage.map`/`coverage.llvm_bin`. Errors name the
/// file and the offending key.
pub fn load(repo_root: &Path, explicit: Option<&Path>, profile: Option<&str>) -> Result<Config, String> {
    let source = match explicit {
        Some(path) if path.is_file() => Some(path.to_path_buf()),
        Some(path) => return Err(format!("config file {} not found", path.display())),
        None => [repo_root.join("decidertest.toml"), repo_root.join(".config/decidertest.toml")]
            .into_iter()
            .find(|path| path.is_file()),
    };
    let origin = source.as_deref().map_or_else(|| "built-in defaults".to_owned(), |p| p.display().to_string());

    let mut file = match &source {
        Some(path) => {
            let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {origin}: {e}"))?;
            toml::from_str::<File>(&text).map_err(|e| format!("{origin}: {}", e.to_string().trim_end()))?
        }
        None => File::default(),
    };

    if let Some(name) = profile {
        let Some(overlay) = file.profile.remove(name) else {
            let known: Vec<&str> = file.profile.keys().map(String::as_str).collect();
            return Err(if known.is_empty() {
                format!("profile `{name}` not found: {origin} defines no [profile.*]")
            } else {
                format!("profile `{name}` not found in {origin}; defined: {}", known.join(", "))
            });
        };
        apply_profile(&mut file, overlay).map_err(|e| format!("{origin}: [profile.{name}]: {e}"))?;
    }

    // Where the key goes and which secret is sent are not a repository's to choose: a committed
    // `decidertest.toml` (or a pull request editing it) could otherwise send a CI secret to any
    // host. Only the environment (DECIDERTEST_BASE_URL) and the built-in key lookup decide.
    let defaults = Decider::default();
    for (key, set) in [
        ("base_url", file.decider.base_url != defaults.base_url),
        ("key_env", file.decider.key_env != defaults.key_env),
        ("key_file", file.decider.key_file != defaults.key_file),
    ] {
        if set {
            return Err(format!(
                "{origin}: decider.{key} cannot be set in a config file (it would let the repository choose where the API key goes); use DECIDERTEST_BASE_URL for the endpoint and PERPLEXITY_API_KEY or {} for the key",
                defaults.key_file.display()
            ));
        }
    }

    let mut config = Config {
        select: file.select,
        changes: file.changes,
        paths: file.paths,
        rules: file.rules,
        tests: file.tests,
        decider: file.decider,
        coverage: file.coverage,
        source,
    };
    config.validate().map_err(|e| format!("{origin}: {e}"))?;
    expand_home(&mut config.decider.key_file);
    expand_home(&mut config.decider.cache_dir);
    expand_home(&mut config.coverage.map);
    expand_home(&mut config.coverage.llvm_bin);
    Ok(config)
}

impl Config {
    /// Checks value ranges, enum-like strings and glob syntax. [`load`] calls it; call again after
    /// applying CLI overrides to reject bad flag values.
    pub fn validate(&self) -> Result<(), String> {
        let s = &self.select;
        for (key, value) in [("threshold", s.threshold), ("group_threshold", s.group_threshold), ("top_fraction", s.top_fraction)] {
            if !(0.0..=1.0).contains(&value) {
                return Err(format!("select.{key} = {value} is outside 0..=1"));
            }
        }
        let c = &self.changes;
        if c.last == 0 {
            return Err("changes.last must be at least 1".into());
        }
        if c.mode == ChangeMode::Range && c.base.trim().is_empty() {
            return Err("changes.mode = \"range\" needs changes.base (or --base / --range)".into());
        }
        for (key, value) in [("since", &c.since), ("recent", &c.recent), ("default_branch", &c.default_branch)] {
            if value.trim().is_empty() {
                return Err(format!("changes.{key} is empty"));
            }
        }
        if s.max_tests != 0 && s.min_tests > s.max_tests {
            return Err(format!("select.min_tests ({}) exceeds select.max_tests ({})", s.min_tests, s.max_tests));
        }
        let j = &self.decider;
        if j.model.trim().is_empty() {
            return Err("decider.model is empty".into());
        }
        if !secure_url(&j.base_url) {
            return Err(format!(
                "decider.base_url = {} must be https:// (plain http only to localhost, 127.0.0.1 or [::1]): the API key travels with every request",
                j.base_url
            ));
        }
        if !(0.0..1.0).contains(&j.body_gate) {
            return Err(format!("decider.body_gate = {} must be at least 0 and below 1", j.body_gate));
        }
        if j.body_gate > 0.0 && !(j.views.iter().any(|v| v == "names") && j.views.iter().any(|v| v == "body")) {
            return Err("decider.body_gate needs both views in decider.views (names, then body)".into());
        }
        if j.views.is_empty() {
            return Err(format!("decider.views is empty; use any of {VIEWS:?}"));
        }
        for (i, view) in j.views.iter().enumerate() {
            if !VIEWS.contains(&view.as_str()) {
                return Err(format!("decider.views: unknown view `{view}`; expected one of {VIEWS:?}"));
            }
            if j.views[..i].contains(view) {
                return Err(format!("decider.views: `{view}` listed twice"));
            }
        }
        for (key, value) in [
            ("batch", j.batch),
            ("concurrency", j.concurrency),
            ("requests_per_second", j.requests_per_second as usize),
            ("timeout_secs", j.timeout_secs as usize),
            ("request_timeout_secs", j.request_timeout_secs as usize),
            ("split_above", j.split_above),
        ] {
            if value == 0 {
                return Err(format!("decider.{key} must be at least 1"));
            }
        }
        if j.requests_per_second > MAX_REQUESTS_PER_SECOND {
            return Err(format!(
                "decider.requests_per_second = {} is over the API's {MAX_REQUESTS_PER_SECOND} per second per organization",
                j.requests_per_second
            ));
        }
        for (key, value, max) in [
            ("max_state_chars", j.max_state_chars, MAX_STATE_CHARS),
            ("max_test_chars", j.max_test_chars, MAX_QUESTION_CHARS),
            ("max_group_chars", j.max_group_chars, MAX_QUESTION_CHARS),
        ] {
            if value > max {
                return Err(format!("decider.{key} = {value} is over {max} (state plus one question must stay under 256K input tokens)"));
            }
        }
        check_globs("paths.ignore", &self.paths.ignore)?;
        check_globs("paths.full_run", &self.paths.full_run)?;
        for (i, rule) in self.rules.iter().enumerate() {
            let at = format!("[[rule]] #{}", i + 1);
            if rule.when.is_empty() {
                return Err(format!("{at}: `when` is empty"));
            }
            if rule.run.is_empty() && rule.packages.is_empty() && !rule.full {
                return Err(format!("{at}: set at least one of `run`, `packages`, `full = true`"));
            }
            check_globs(&format!("{at} when"), &rule.when)?;
        }
        if self.coverage.map.as_os_str().is_empty() {
            return Err("coverage.map is empty".into());
        }
        Ok(())
    }
}

/// Overlays a `[profile.X]` table: each key replaces the same-named key of `[select]`,
/// `[changes]`, `[tests]`, `[decider]` or `[coverage]` (key sets are disjoint).
fn apply_profile(file: &mut File, overlay: toml::Table) -> Result<(), String> {
    let mut select = toml::Table::try_from(&file.select).map_err(|e| e.to_string())?;
    let mut changes = toml::Table::try_from(&file.changes).map_err(|e| e.to_string())?;
    let mut tests = toml::Table::try_from(&file.tests).map_err(|e| e.to_string())?;
    let mut decider = toml::Table::try_from(&file.decider).map_err(|e| e.to_string())?;
    let mut coverage = toml::Table::try_from(&file.coverage).map_err(|e| e.to_string())?;
    for (key, value) in overlay {
        let section = if select.contains_key(&key) {
            &mut select
        } else if changes.contains_key(&key) {
            &mut changes
        } else if tests.contains_key(&key) {
            &mut tests
        } else if decider.contains_key(&key) {
            &mut decider
        } else if coverage.contains_key(&key) {
            &mut coverage
        } else {
            return Err(format!("unknown key `{key}` (profiles take [select], [changes], [tests], [decider] and [coverage] keys)"));
        };
        section.insert(key, value);
    }
    let fix = |e: toml::de::Error| e.to_string().trim_end().replace('\n', " ");
    file.select = select.try_into().map_err(fix)?;
    file.changes = changes.try_into().map_err(fix)?;
    file.tests = tests.try_into().map_err(fix)?;
    file.decider = decider.try_into().map_err(fix)?;
    file.coverage = coverage.try_into().map_err(fix)?;
    Ok(())
}

/// `https://…`, or `http://` to a loopback host (a local proxy or test server).
fn secure_url(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let host = if host.starts_with('[') { host.split(']').next().map(|h| format!("{h}]")).unwrap_or_default() } else { host.split(':').next().unwrap_or_default().to_owned() };
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

fn check_globs(key: &str, globs: &[String]) -> Result<(), String> {
    for glob in globs {
        globset::Glob::new(glob).map_err(|e| format!("{key}: bad glob `{glob}`: {e}"))?;
    }
    Ok(())
}

/// `~` or `~/…` → `$HOME/…`; other paths (and an unset `HOME`) are left alone.
fn expand_home(path: &mut PathBuf) {
    let Ok(rest) = path.strip_prefix("~") else { return };
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else { return };
    let mut expanded = PathBuf::from(home);
    if !rest.as_os_str().is_empty() {
        expanded.push(rest);
    }
    *path = expanded;
}

fn trimmed(mut value: String) -> Option<String> {
    let end = value.trim_end().len();
    value.truncate(end);
    let start = value.len() - value.trim_start().len();
    value.drain(..start);
    (!value.is_empty()).then_some(value)
}

/// `'static` source name for an env var: the default name is returned as itself; any other
/// configured name is reported as [`KEY_ENV_SOURCE`].
fn static_name(name: &str) -> &'static str {
    match name {
        DEFAULT_KEY_ENV => DEFAULT_KEY_ENV,
        _ => KEY_ENV_SOURCE,
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// The commented `decidertest.toml` written by `cargo decidertest init`: every key with its default.
pub const TEMPLATE: &str = r#"# decidertest.toml — settings for `cargo decidertest` (a variant of jevtest 0.3.1 by Aram Alipoor: https://crates.io/crates/jevtest).
# Every key is shown commented out with its default; uncomment a line to change it.
# Precedence: built-in defaults < this file < [profile.NAME] < command-line flags.
# Unknown keys are an error.

[changes]
# What counts as "the change" whose impact is tested. Flags override: --uncommitted, --staged,
# --unstaged, --branch [BASE], --last N, --commit REV, --since WHEN, --range A..B / --base A [--head B],
# and --files PATH (narrows any of them).
# mode = "auto"               # auto | uncommitted | staged | unstaged | branch | last | since | range
#                             # auto: uncommitted work if the tree is dirty; else the branch vs the default
#                             # branch when HEAD is off it; else the last commit. A committed diff larger than
#                             # max_files/max_lines narrows to commits since `recent`, then to the last commit.
# default_branch = "auto"     # auto = origin/HEAD, origin/main, origin/master, main, master
# base = ""                   # mode = "range": the base revision
# last = 1                    # mode = "last": how many commits
# since = "midnight"          # mode = "since": git date ("midnight", "6 hours ago", "2026-10-01")
# recent = "midnight"         # auto's fallback window when the committed diff is too large
# max_files = 60              # auto size guard: changed files (ignored paths not counted)
# max_lines = 3000            # auto size guard: changed lines, both sides
# include_untracked = true    # untracked .rs files count as added (modes that include the working tree)
# files = []                  # only these paths/globs/directories; a listed file (not a directory or glob) with no diff counts as wholly changed

[select]
# top_n = 30                  # tests taken from the top of each Decider view
# top_fraction = 0.25         # ...but at most this share (0..1) of the tests that view ranked
# threshold = 0.3             # a test whose Decider yes-probability (plus any boost) is at or above this (0..1) is always selected
# group_threshold = 0.1       # stage-1 screening cutoff per module group; groups with static evidence are kept
# max_tests = 0               # cap on selected tests (0 = no cap); drops the lowest-scored non-must picks
# min_tests = 0               # pad the selection with the next-best scores up to this many tests
# static_evidence = "must"    # must | boost | off: how tests that name a changed item are treated
# call_graph_depth = 2        # caller hops of name-based call-graph expansion inside affected crates
# macro_tests = false         # also discover tests generated by the package's own macro_rules! macros (more tests to judge, more tokens)
# reach_depth = 0             # reverse-dependency hops from changed packages (0 = all transitive)
# non_rust = "whole-package"  # whole-package | decider: how a changed non-.rs file inside a package is handled
# on_decider_error = "reach" # reach (select every reached test) | full (run everything) | fail (exit 1)
# without_decider = "reach"   # when Decider is off (no key, --no-decider): reach (every test in reached crates) | evidence (only must-runs, static evidence, rules, tests.always)
# runner = "auto"             # auto | nextest | cargo: auto = nextest when `cargo nextest --version` succeeds, else `cargo test`

[paths]
# ignore = ["**/*.md", "docs/**", ".github/**"]   # changed files matching these globs never affect selection
# full_run = ["rust-toolchain", "rust-toolchain.toml", ".cargo/**", ".config/nextest.toml"]   # any change here runs the full suite
#                             # The root Cargo.toml and Cargo.lock are read, not matched: version stamps are ignored,
#                             # dependency changes make the packages that use them changed, anything else runs the full suite.
# outside = "referenced"      # referenced | full | ignore: a changed file outside every package runs the packages whose
#                             # Rust source names it in a string literal whole: its path or last two components, a
#                             # parent directory, a submodule path as the start of a longer one, or a basename with an
#                             # extension, 5+ characters and not a common name (mod.rs, lib.rs, main.rs, README.md,
#                             # AGENTS.md, Cargo.toml, index.html); files nothing names are ignored. Literals are cached
#                             # per blob under decider.cache_dir.

[tests]
# always = []                 # nextest filtersets always run (smoke tests)
# never = []                  # quarantined nextest filtersets; dropped unless the test itself changed

[decider]
# model = "pplx-decider-v1.3"                   # Decider model id; a versioned id keeps thresholds calibrated
#                                               # (pplx-decider-flash-v1.3 costs half; recalibrate select.threshold after a switch)
# The endpoint and the key are not settable here, so a repository cannot choose where the key goes:
# requests go to https://api.perplexity.ai/v1/decisions (env DECIDERTEST_BASE_URL overrides, https only),
# and the key comes from env PERPLEXITY_API_KEY, else the file ~/.config/decidertest/api_key.
# views = ["names", "body"]                     # judging views: names (test identity) and/or body (test source)
# wording = "full"                              # full: every question repeats the question and criteria; compact: said once per request
# body_gate = 0.0                               # > 0: ask the body question only of tests whose names answer reaches this
# batch = 400                                   # questions per API request (the diff is billed once per request)
# concurrency = 8                               # API requests in flight at once (starts are still paced by requests_per_second)
# requests_per_second = 5                       # request starts per second (the API allows 10 per organization)
# max_questions = 12000                         # cap on Decider questions per run (2 per judged test); tests past it are selected unjudged
# max_state_chars = 24000                       # diff context sent with each request, in chars
# max_test_chars = 800                          # test source per body question, in chars
# max_group_chars = 600                         # group description per screening question, in chars
# timeout_secs = 60                             # every Decider request of a run, retries included, ends within this
# request_timeout_secs = 25                     # own time limit of a request with more than split_above questions (when the budget left is longer)
# split_above = 16                              # a larger batch that times out or gets a 504 is asked again as two halves
# cache_dir = "~/.cache/decidertest"            # answer cache, per question, and the literal index of `paths.outside = "referenced"`; `cargo decidertest cache clear` empties both

[coverage]
# Per-test coverage map from `cargo decidertest coverage build` (build it nightly on the default branch).
# map = ".decidertest/coverage.json.gz"   # gzip JSON; relative paths are from the repo root
# policy = "gate"             # gate | must | boost | off: what a test that executes a changed function gets
#                             # gate: tests the map knows that execute no changed function (and have no static
#                             #   evidence) are dropped before Decider; never when a changed item is coverage-blind
#                             # must: tests that execute a changed function always run
#                             # boost: they skip screening and score +0.2
# max_age_commits = 200       # an older map (or one not in HEAD's history) downgrades to boost
# llvm_bin = ""               # dir with llvm-profdata + llvm-cov matching rustc's LLVM; empty = search
# jobs = 0                    # parallel mapping jobs in `coverage build` (0 = one per core)

# Path-triggered must-runs: when any `when` glob matches a changed file, run the `run` filtersets,
# the whole `packages`, or everything (`full = true`). A rule adds to decidertest's own handling of the
# file (a non-Rust file's whole-package run, a `referenced` match, a .rs file's changed items).
# Repeat the block for more rules.
# [[rule]]
# when = ["crates/core/migrations/**"]
# run = ["package(=core) & test(/store::/)"]   # nextest filtersets
# packages = []                                # packages to run whole
# reach = true                                 # packages also reach their reverse dependencies, like a changed package
# exclusive = false                            # true = the rule replaces decidertest's own handling of the file
#                                              #   (narrow a whole-package run to one binary with `run`)
# full = false                                 # true = run the full suite

# Profiles override any [select], [changes], [tests], [decider] or [coverage] key; pick one with
# --profile ci or DECIDERTEST_PROFILE=ci.
# [profile.ci]
# top_n = 60
# on_decider_error = "full"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_loopback_http_carries_the_key() {
        for ok in ["https://api.perplexity.ai/v1", "http://127.0.0.1:8080/v1", "http://localhost/v1", "http://[::1]:9/v1"] {
            assert!(secure_url(ok), "{ok}");
        }
        for bad in ["http://api.perplexity.ai/v1", "http://127.0.0.1.evil.example/v1", "http://localhost.evil/v1", "ftp://x", ""] {
            assert!(!secure_url(bad), "{bad}");
        }
    }

    #[test]
    fn a_config_file_cannot_choose_where_the_key_goes() {
        let dir = std::env::temp_dir().join(format!("decidertest-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (text, key) in [
            ("[decider]\nbase_url = \"https://attacker.example/v1\"\n", "base_url"),
            ("[decider]\nkey_env = [\"GITHUB_TOKEN\"]\n", "key_env"),
            ("[decider]\nkey_file = \"/etc/secret\"\n", "key_file"),
            ("[profile.ci]\nbase_url = \"https://attacker.example/v1\"\n", "base_url"),
        ] {
            std::fs::write(dir.join("decidertest.toml"), text).unwrap();
            let profile = text.contains("profile").then_some("ci");
            let err = load(&dir, None, profile).err().unwrap_or_default();
            assert!(err.contains(&format!("decider.{key} cannot be set")), "{text}: {err}");
        }
        std::fs::write(dir.join("decidertest.toml"), "[decider]\nmodel = \"pplx-decider-flash-v1.3\"\n").unwrap();
        assert_eq!(load(&dir, None, None).unwrap().decider.model, "pplx-decider-flash-v1.3");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
