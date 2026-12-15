# decidertest: full agent guide

Exact reference for coding agents. Short version: [README](../README.md). Run every command from the
repository root (or from the Cargo workspace directory when it sits below the root, such as `rust/`).

## Install

```sh
cargo install --path . --locked         # from a checkout; provides `cargo decidertest` and `decidertest` (not on crates.io)
cargo install cargo-nextest --locked    # optional: used automatically when installed
```

- `cargo decidertest …` and `decidertest …` are the same program. Run them from the repo root.
- Runner: default `runner = "auto"` uses cargo-nextest when installed, else `cargo test` with one stderr notice.
  Force one with `--runner nextest|cargo` or `select.runner`.

## Verify

```sh
cargo decidertest doctor
```

`doctor` checks, in order:

| Check | If it fails, do |
|---|---|
| git | Run from inside the repo. `doctor` also shows the change scope `auto` would pick. If no default branch resolves (`origin/HEAD`, `origin/main`, `origin/master`, `main`, `master`), set `changes.default_branch` or pass `--branch BASE` / `--base REV`. |
| cargo metadata: workspace loads | Fix the workspace (`cargo metadata` must succeed). |
| runner present | With the default `runner = "auto"`, a missing cargo-nextest only means `cargo test` is used (one notice). For nextest: `cargo install cargo-nextest --locked`. |
| key found (names the source, never the key) | Optional. See [Key setup](#key-setup). Without it, Decider is skipped and `select.without_decider` decides the selection. |
| one tiny Decider call (`noul` question, about 230 input tokens) | Network or key problem. Selection still works with `--offline` (cached answers) or `--no-decider`. |

## Integrate

```sh
cargo decidertest init            # writes decidertest.toml (commented defaults), prints the AGENTS.md block
cargo decidertest init --force    # overwrite an existing decidertest.toml
```

Paste the printed block into `AGENTS.md` (and `CLAUDE.md` if the repo uses one). It is:

```markdown
<!-- decidertest -->
## Tests: use decidertest

- Before you finish a change, run `cargo decidertest run` from the repo root. It runs only the tests your diff can break (cargo-nextest, else cargo test) and exits with the runner's code.
- Red: fix the code (or the spec, and say which) and rerun `cargo decidertest run` until it is green. Never loosen or skip a failing test.
- Why was a test picked or skipped? `cargo decidertest explain <PATTERN>`.
- Machine-readable selection: `cargo decidertest --format json`.
- Toolchain and `.config/nextest.toml` changes, and `Cargo.toml`/`Cargo.lock` changes beyond version stamps and dependency bumps, escalate to the full suite on their own; let it run.
- The full suite still runs for releases and in CI.
<!-- /decidertest -->
```

`decidertest.toml` is optional. Lookup order: `--config PATH`, then `decidertest.toml` at the repo root,
then `.config/decidertest.toml`, then built-in defaults. Edit it only to add `[[rule]]`s, `[tests]` lists
or a CI profile. See [Configuration reference](#configuration-reference).

## Daily loop

```sh
cargo decidertest run                         # select, then run the tests; exit code = runner's
cargo decidertest run -- --no-fail-fast       # args after -- go to the runner
cargo decidertest                             # select only: command on stdout, summary on stderr
cargo decidertest --format json               # full report on stdout
cargo decidertest explain store::             # each layer's verdict for candidates matching the pattern
```

Decision rules:

- Before finishing a change: `cargo decidertest run`. If it is green, you are done with tests.
- If it fails: fix and rerun `cargo decidertest run`. Cached Decider answers make the rerun cost nothing.
- If you expect a test to run and it did not: `cargo decidertest explain <name-or-path-fragment>`. If the miss is real, add a `[[rule]]` or a `[tests] always` filterset instead of rerunning everything.
- If the summary says it escalated to a full run, let it run. The reason is in the summary and in the report's escalations.
- If it selected nothing ("nothing worth running", exit 0): the diff touched only ignored paths. Done.
- If the stderr `decidertest: changes = …` line shows the wrong scope: pass a scope flag (next section).
- Need more recall for a risky change: `--top-n 60 --top-fraction 0.5`, `--threshold 0.5`, or `--no-decider` (with the default `--without-decider reach`: every reached test).
- No key and the reach-level run is too big: `--without-decider evidence` (must-runs, static evidence, rules, `tests.always` only).
- Need it faster: `--max-tests N` (drops the lowest-scored picks that are not must-runs).

## Choosing what changed

By default (`auto`) decidertest tests your uncommitted work. If the tree is clean, it tests the branch's commits, or the last commit when you are on the default branch.
Pass one scope flag to choose exactly. Scope flags are mutually exclusive; `--files` narrows any of them.

| Flag | Changes considered |
|---|---|
| (none) / `--changes auto` | auto, below |
| `--uncommitted` | staged + unstaged + untracked vs `HEAD` |
| `--staged` | index vs `HEAD` (pre-commit) |
| `--unstaged` | working tree (+ untracked) vs index |
| `--branch [BASE]` | merge-base(BASE or the default branch, HEAD) .. working tree: committed branch work + uncommitted |
| `--last N` | the last N commits: `HEAD~N..HEAD` |
| `--commit REV` | exactly this commit: `REV^..REV` |
| `--since WHEN` | commits since WHEN (`today`, `midnight`, `6 hours ago`, `2026-10-01`; git date syntax) on first-parent history: base = parent of the oldest such commit, head = `HEAD` |
| `--range A..B` / `--base A [--head B]` | explicit range; `A..` or no `--head` = against the working tree |
| `--files PATH_OR_GLOB...` (repeatable) | restrict the scope's diff to these paths, directories or globs. A listed file (not a directory, not a glob; binary files too) with no diff in scope counts as wholly changed, so `--files src/x.rs` alone means "the impact of this file"; directories and globs only narrow. The `decidertest: changes` line then counts the kept files (`1 file of 24 (--files)`) |

`--changes auto|uncommitted|staged|unstaged|branch|last|since|range` is the long form of the same choice (matches `changes.mode`).

```sh
cargo decidertest run --uncommitted              # only what you are editing now
cargo decidertest run --branch                   # everything on this branch vs the default branch
cargo decidertest run --branch origin/release    # ... vs another base
cargo decidertest run --last 3                   # the last 3 commits
cargo decidertest run --since today              # today's commits
cargo decidertest run --commit abc123            # exactly one commit
cargo decidertest run --files crates/store/src/blob.rs   # the impact of one file
```

`auto` policy:

1. Dirty tree (any staged, unstaged or untracked change not in `paths.ignore`) → uncommitted work. Never narrowed; when it is large, the stderr line says so.
2. Else clean and `HEAD` off the default branch → branch vs the default branch (committed only). Detached `HEAD` counts as off the default branch.
3. Else (clean, on the default branch) → the last commit.
4. Size guard for 2 and 3: if the committed diff exceeds `changes.max_files` (60) files or `changes.max_lines` (3000) changed lines, narrow to commits since `changes.recent` (`"midnight"`); if that is empty or still too large, the last commit.

Default branch: `changes.default_branch = "auto"` → `origin/HEAD`, else `origin/main`, `origin/master`, local `main`, `master`.

decidertest always prints one stderr line saying what it chose and why, e.g.:

```text
decidertest: changes = feat vs origin/main (auto: clean tree, not on origin/main) · 2 files, 6 lines
```

The report JSON carries the same as `changes: {requested, used, what, reason, base, head, files, lines, narrowed_from}`. `cargo decidertest doctor` shows the scope `auto` would pick.

Decision rules:

- Editing, not yet committed: no flag (auto picks `uncommitted`).
- Before opening or updating a PR: `--branch`.
- After committing on the default branch: no flag (auto picks `last 1`), or `--last N` for more.
- The size guard narrowed a branch you want tested whole: `--branch`.
- You know the one file that matters: `--files PATH`.

## Key setup

Decider needs a Perplexity API key. The key is looked up in this order:

1. the env var `PERPLEXITY_API_KEY`
2. the key file `~/.config/decidertest/api_key`

A config file cannot change either, nor `decider.base_url`: loading a `decidertest.toml` (or a
profile) that sets `base_url`, `key_env` or `key_file` is an error, so a committed file or a pull
request cannot send a CI secret to another host. The endpoint can be changed only with the
environment variable `DECIDERTEST_BASE_URL`, and only to an `https://` URL (plain `http://` is
accepted for `localhost`, `127.0.0.1` and `[::1]`, for local proxies and tests).

```sh
mkdir -p ~/.config/decidertest
printf '%s' "$PERPLEXITY_API_KEY" > ~/.config/decidertest/api_key
chmod 600 ~/.config/decidertest/api_key
```

- The key is sent only as `Authorization: Bearer <key>` to `{base_url}/decisions`. Never print,
  log or commit it. `doctor` names where it found the key, never the value; errors name the URL and the
  HTTP status, never the key.
- No key, or `--no-decider`: decidertest skips layers 6–7 (with one stderr line saying how to enable
  Decider when the key is missing). It is never an error. `select.without_decider` / `--without-decider`
  decides what runs:
  - `reach` (default): every test in reached crates. Correct, just larger.
  - `evidence`: must-runs (`Changed`, and `Direct`/`Helper` under `static_evidence = "must"`) + tests with
    any static evidence + `[[rule]]` matches + `tests.always`. Smaller, lower recall.
- `--offline`: cached Decider answers are used; a test with any question not cached (one of its two
  views, say) is unjudged and selected.

## How selection works

Each layer records its verdict per candidate; `explain` and the JSON report show them.

| # | Layer | What it does | Cost | Config keys |
|---|---|---|---|---|
| 1 | Intake | Diff for the chosen change scope (see [Choosing what changed](#choosing-what-changed)); changed lines on both sides; changed items from old and new source (fn, `Type::method`, struct, enum, trait, const, static, type alias, `macro_rules`, deleted items too) | git + parse | `[changes]`; scope flags |
| 2 | Path policy | `full_run` paths → full run; `[[rule]]` matches → must filtersets, whole packages (reaching their reverse deps) or full run, on top of the handling below unless the rule is `exclusive`; `ignore` paths dropped; root `Cargo.toml`/`Cargo.lock` and member manifests → [manifest semantics](#manifests-and-the-lockfile); files under a path dependency → its dependent members changed; files outside every package → `paths.outside`; non-Rust file in a package → `non_rust` policy; unparsable `.rs` → whole package | free (`cargo metadata` with dependencies only for a path dependency without a lockfile) | `paths.full_run`, `paths.ignore`, `paths.outside`, `[[rule]]`, `select.non_rust` |
| 3 | Reach | Changed packages and packages a `[[rule]]` names (unless `reach = false`) + reverse deps (normal, dev, build). The summary groups them by hops: `reached 6: 0 hops [core]; 1 hop [api, cli]; 2 hops [app]` | `cargo metadata` | `select.reach_depth` |
| 4 | Discovery | Tests in reached packages, via `syn`, with spans and source: `#[test]` fns, and with `select.macro_tests` invocations of the package's test-generating `macro_rules!` macros | parse | `select.macro_tests` |
| 5 | Static evidence | `Changed` (test's own span changed) → must. `Direct` (test names a changed item) and `Helper` (a same-module non-test fn it calls does) → must or boost. `Transitive` (reaches a changed item through the name-based call graph) → boost. Boost = skips screening, +0.2 score (cap 1.0) | parse, no model | `select.static_evidence`, `select.call_graph_depth` |
| 5b | Coverage | With a [coverage map](#coverage-map): `gate` drops tests that execute no changed function and have no other evidence, unless a change is coverage-blind; `must` runs covered tests; `boost` makes them skip screening with +0.2 | free (map built nightly) | `[coverage]` |
| 6 | Screening (Decider stage 1) | One `noul` question per (package, file, module) group of non-must candidates; groups whose yes-probability is below `group_threshold` are dropped unless a member has evidence | Decider, small | `select.group_threshold`, `decider.max_group_chars` |
| 7 | Judging (Decider stage 2) | One `noul` question per surviving test per view: `names` (package, module, name) and `body` (test source). Score = max yes-probability over views + boost; ranks per view | Decider, most tokens | `decider.views`, `decider.max_test_chars`, `decider.batch`, `decider.concurrency`, `decider.max_questions`, `decider.max_state_chars` |
| 8 | Policy | selected = must ∪ rules ∪ `tests.always` ∪ top picks per view (`min(top_n, ⌈top_fraction × tests that view ranked⌉)`) ∪ {score ≥ `threshold`} ∪ unjudged; minus `tests.never` unless the test changed; then `max_tests` / `min_tests` by score. Without Decider (no key, `--no-decider`): `without_decider = "reach"` selects every reached test; `"evidence"` selects must ∪ static evidence ∪ rules ∪ `tests.always` | free | `select.top_n`, `select.top_fraction`, `select.threshold`, `select.max_tests`, `select.min_tests`, `select.without_decider`, `tests.always`, `tests.never` |
| 9 | Output | nextest: `cargo nextest run -p P... -E '<expr>'`. cargo: one `cargo test -p P -- name...` per package. `auto`: nextest if installed, else cargo (one stderr notice) | free | `select.runner`; `--format`, `--json` |

The Decisions API call: `POST {decider.base_url}/decisions` with exactly `model`, `state` (the change:
changed packages, changed items, the diff) and `questions` (named `q0`, `q1`, …, each
`{"type": "noul", "instructions": {...}, "criteria": {"true": ..., "false": ...}}`). A 429 waits
`Retry-After` (up to the deadline; every worker holds back, not only the one that got it) and retries; 500, 502, 503 and 504 back off and retry (up to 4 tries; a 504 on a batch of more than
`decider.split_above` questions splits it instead, see below); 400, 401, 403 and
404 are never retried; a non-200 body is quoted only when it is JSON (a 504 may be HTML). `decider.max_state_chars` bounds the whole state (changed symbols take at most a quarter, the diff the
rest, each list ending in `… and N more` when cut) and `max_group_chars` bounds a group question's test
names and context, so state plus one question stays under the 256K-token context; a 400 saying it did
not fails with a hint to lower them. A 413 (body over 32 MiB) splits the batch, and so does a 504,
or a request running past `decider.request_timeout_secs` (25 s), on a batch of more than
`decider.split_above` questions (16): the two halves are asked again, one after the other, rather
than the run falling back to every reached test. The report's `rate_limited` counts the 429s each
stage got.

If Decider fails (any HTTP error after retries, timeout, connection error, an answer missing a
question, of the wrong type or outside 0..1), `select.on_decider_error` decides: `reach` (default:
select every reached test, exit 0, one stderr line `decidertest: Decider failed: <cause>; selecting
every reached test (on_decider_error = reach)`), `full`, or `fail`. After the first failed request the
rest of the run asks nothing more. A test with any failed question is selected (`decider-failed`), never
ranked on the views that did answer. Decider never blocks longer than `decider.timeout_secs` in total.

## Threshold

Decider answers each `noul` question with a probability of yes, 0 to 1. For per-test questions
these probabilities are low and conservative: most tests score near 0, and a thin tail reaches 0.3
and above. Recalibrate after switching models (the `-latest` aliases move; use a versioned id). The
API documents that identical requests can differ in the second decimal, so keep thresholds away from
the edges.

Defaults:

- `select.threshold = 0.3`. jevtest's 0.85 was calibrated for TypeSafe Jev; Decider rarely answers
  that high, so at 0.85 the threshold adds almost nothing beyond the top-N picks. The threshold must
  sit above the 0.2 static-evidence boost, or every test with any evidence passes. At 0.3 a test with
  transitive evidence needs a yes-probability of 0.1, one without evidence needs 0.3.
- `select.group_threshold = 0.1` (unchanged from jevtest).
- `decider.concurrency = 8`, `decider.max_questions = 12000`, so a reach of several thousand tests is
  judged in full within the 60 s budget instead of leaving tests unjudged (and selected).

- `decider.batch = 400`, `wording = "full"`, `body_gate = 0`, `model = "pplx-decider-v1.3"`: measured
  in [benchmarks/](../benchmarks/README.md) on public workspaces. 400 per request sends a third as many
  requests as 0.1.0's 100 and bills the change less often, with the same failing tests caught.
  `compact` wording sent 52% fewer tokens but caught 116 instead of 121 failing tests; `body_gate`
  0.02 sent 6% fewer and caught the same, but changes selections and runs its two passes in turn;
  `pplx-decider-flash-v1.3` costs half per token but caught 44 of 123 at these thresholds, and 81
  with them lowered to 0.22 and 0.02.

Tests whose link to the change is through data rather than code (recorded fixtures, replay files)
can score near 0 at any threshold that keeps the selection smaller than the reach. Use `[[rule]]`s
for such data-driven tests, and keep the full suite in CI.

## Coverage map

A per-test coverage map is the strongest static signal: a test that never executes a changed
function cannot change outcome because of that function's body. It costs nothing per run; build it
once (nightly on the default branch) and every selection reads it.

```sh
cargo decidertest coverage build                # all tests; writes .decidertest/coverage.json.gz
cargo decidertest coverage build --out /tmp/cov.json.gz -- -p core --run-ignored all   # extra nextest args after --
cargo decidertest coverage info                 # path, commit, age (commits, days), tests, functions, size
```

`coverage build` needs cargo-nextest and LLVM tools whose major version matches `rustc -vV`'s `LLVM
version` (`rustup component add llvm-tools`, or `coverage.llvm_bin`). It builds with `-C
instrument-coverage` in its own target dir (`target/decidertest-cov`), runs every test in its own process
(`--no-fail-fast`; failing tests are mapped too) with decidertest as the target runner, which gives each
test its own `LLVM_PROFILE_FILE`. It then merges each test's profiles (`llvm-profdata merge
-sparse`), keeps the functions with a non-zero entry count that live in workspace source files, and
names them as decidertest names changed items (`Type::method`, `name`; closures and generic instances fold
into the enclosing item) via one `llvm-cov export` per binary. Tests spawning the workspace's own
binaries are covered too. The map is gzip JSON: `version`, `commit`, `built_at`, `rustc`,
`functions [{file, name, start, end}]`, `tests [{package, binary_id, name, functions}]`.

Policies (`coverage.policy`), applied after static evidence and before Decider:

| Policy | Tests that execute a changed function | Tests the map knows that execute none |
|---|---|---|
| `gate` (default) | go on to screening and judging (evidence `covered(n)`) | dropped (`not-covered`) unless they have static evidence or must run |
| `must` | always run (`covered`) | unchanged |
| `boost` | skip screening, +0.2 score (jevtest: +0.3; lowered so it stays under the 0.3 threshold) | unchanged |
| `off` | layer skipped | |

The gate steps aside, per package, when a change is coverage-blind: a changed item that is not a
fn or method (struct, enum, const, static, type alias, trait, `macro_rules`, associated const or
type, an impl header whose methods are not all in the map), a `const fn`, a changed fn the map does
not know (new, or no test ran it), a top-level line other than a private `use` (`pub use`, `mod`,
attributes, item macros), a private `use` in a file the map has never seen, anything in a proc-macro
crate, and every whole-package escalation (manifest, build script, non-Rust file, parse failure).
Packages with such changes, and every package that depends on them, are not gated; `blind_items`
in the report says why. A changed private `use` counts as changing every mapped function of its
module's files. Tests the map does not know (new, renamed, or not run when it was built) are never
gated. Changed items match map functions by file and name, not line, so line drift is harmless;
renamed files match through the diff's old path.

Staleness: a map more than `max_age_commits` commits behind the change base, or built on a commit
not in `HEAD`'s history, downgrades `gate`/`must` to `boost` (one summary line). No map: the layer is
skipped with `coverage: no map (cargo decidertest coverage build)`.

Nightly CI recipe (GitHub Actions shape; any CI works):

```yaml
- run: rustup component add llvm-tools && cargo install cargo-nextest --locked && cargo install --path <decidertest checkout> --locked
- run: cargo decidertest coverage build          # on the default branch, nightly
- uses: actions/upload-artifact@v4
  with: { name: decidertest-coverage, path: .decidertest/coverage.json.gz }
```

PR lanes download the artifact to `.decidertest/coverage.json.gz` (or point `coverage.map` at it) before
`cargo decidertest run`. Locally, `cargo decidertest coverage build` on the default branch works the same.

Limits: coverage is from one run, so code reached only under other inputs, timing, features or
environment is not in it; ignored tests are mapped only with `-- --run-ignored all`; tests that abort
before exiting write no profile and stay unknown (never gated); doc tests are not mapped.
Add `.decidertest/` to `.gitignore` unless you want to commit the map.

## Configuration reference

Precedence: defaults < file top level < `[profile.NAME]` < CLI flags. Unknown keys are an error that
names the key.

### `[select]`

| Key | Default | Meaning | CLI |
|---|---|---|---|
| `top_n` | `30` | Top N tests per Decider view are selected | `--top-n N` |
| `top_fraction` | `0.25` | ...but at most this share (0..1) of the tests a view ranked, so small pools stay narrow | `--top-fraction F` |
| `threshold` | `0.3` | Score (yes-probability + boost) at or above is always selected; see [Threshold and measurements](#threshold). The summary's `judging:` line (and the report's `picks`) says how many tests top-n and threshold each picked, and how many only one of them did, so you can tune both | `--threshold F` |
| `group_threshold` | `0.1` | Stage-1 screening cutoff on the group's yes-probability; groups with static evidence are never screened out | `--group-threshold F` |
| `max_tests` | `0` | Cap; `0` = none. Drops lowest-scored non-must picks | `--max-tests N` |
| `min_tests` | `0` | Pad with the next-best scores | |
| `static_evidence` | `"must"` | `must` \| `boost` \| `off`: how `Direct`/`Helper` evidence counts | |
| `call_graph_depth` | `2` | Name-based caller hops inside affected crates | |
| `macro_tests` | `false` | Also discover tests generated by the package's own `macro_rules!` macros (see [Limits](#limits)). Finds tests the scan otherwise misses, but each is another test to judge: on the ripgrep benchmarks, about 3 times the tokens | |
| `reach_depth` | `0` | `0` = all transitive reverse deps; N = N hops | |
| `non_rust` | `"whole-package"` | `whole-package` \| `decider`: non-`.rs` files inside a package (`decider`: the package counts as changed and Decider reads the diff) | |
| `on_decider_error` | `"reach"` | `reach` (every reached test) \| `full` \| `fail` | |
| `without_decider` | `"reach"` | Selection when Decider is not used (no key, `--no-decider`): `reach` (every test in reached crates) \| `evidence` (must-runs + static evidence + rules + `tests.always`) | `--without-decider reach\|evidence` |
| `runner` | `"auto"` | `auto` (nextest if installed, else `cargo test` with one stderr notice) \| `nextest` \| `cargo` | `--runner auto\|nextest\|cargo` |

### `[paths]`

| Key | Default | Meaning |
|---|---|---|
| `ignore` | `["**/*.md", "docs/**", ".github/**"]` | Changes here are ignored |
| `full_run` | `["rust-toolchain", "rust-toolchain.toml", ".cargo/**", ".config/nextest.toml"]` | Changes here escalate to the full suite. The explicit override: list `Cargo.toml` or `Cargo.lock` here to make any change to them a full run again |
| `outside` | `"referenced"` | A changed file outside every package and every path dependency. `referenced`: the packages whose Rust source (build.rs included; comments do not count) names it in a string literal run whole. A literal names a file when a path-like word in it ends with the file's path or last two components, or with two consecutive components of a parent directory; when the whole literal is the top-level directory the file sits directly in (`"migrations"`, `"../../migrations"`); when a word ends with its basename and that basename has an extension, at least 5 characters and is not a common name (`mod.rs`, `lib.rs`, `main.rs`, `README.md`, `AGENTS.md`, `Cargo.toml`, `index.html`); or, for a changed submodule (gitlink), when a word runs through the submodule's last two components into it (`"../../../proto/manifesto/evm"` for `proto/manifesto`). So `include_str!("../../docs/openapi.json")` and `sqlx::migrate!("../../migrations")` count, a literal `"0"` or `"lib.rs"` does not. Each file's literals are cached by blob id under `decider.cache_dir`, so a run reads and tokenizes only files that changed since the last one. Files nothing names are ignored, listed on one summary line (`outside_ignored_files` in the report). `full`: any such file runs the full suite. `ignore`: such files never matter |

#### Manifests and the lockfile

The root `Cargo.toml`, the root `Cargo.lock` and each member's `Cargo.toml` are parsed and compared,
old side against new; the decision is recorded in the escalations (`ignored`, `changed`, `whole`, `full`).

| What changed | Decision |
|---|---|
| Only workspace-member versions: `[workspace.package] version`, a member's `[package] version`, `version` on a dependency entry that is a `path` to a member, members' entries in `Cargo.lock` | Ignored (release version stamps) |
| A member's dependency tables (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, `[target.*.…]`) and nothing else in its manifest | That package counts as changed: reach and Decider apply; its tests carry evidence `dependency` |
| Anything else in a member's manifest | That package runs whole |
| External packages in `Cargo.lock` (added, removed, version, checksum or dependencies changed) | Every member depending on them, directly or transitively through the lockfile graph, counts as changed, with evidence `dependency` naming them |
| Anything else in the root `Cargo.toml` (profiles, `[patch]`, features, `[workspace.dependencies]`, members) or the lockfile's format | Full run |

A file under a path dependency that is not a member (a `[patch]` path, a crate in `workspace.exclude`)
makes the members depending on it changed, the same way, found through `Cargo.lock`.


### `[[rule]]` (repeatable)

Path-triggered must-runs. `when` is a list of globs; set any of `run`, `packages`, `full`. A rule
adds to what decidertest does with the matched file on its own (a non-Rust file's whole-package run, a
`paths.outside = "referenced"` match, a `.rs` file's changed items); `exclusive = true` makes the
rule replace that handling, e.g. to narrow a migration's whole-package run to the test binaries
that apply migrations. `paths.full_run` still wins over every rule.

| Key | Default | Meaning |
|---|---|---|
| `when` | none | Globs of changed paths that fire the rule |
| `run` | `[]` | nextest filtersets that must run |
| `packages` | `[]` | Packages run whole |
| `reach` | `true` | `packages` also reach their reverse dependencies, as a changed package does (`select.reach_depth` applies); `false` keeps only the named packages |
| `exclusive` | `false` | The rule replaces decidertest's own handling of the matched file instead of adding to it |
| `full` | `false` | Escalate to the full suite |

Example: migrations change behaviour no Rust symbol shows.

```toml
[[rule]]
when = ["crates/core/migrations/**"]
run = ["package(=core) & binary(=store)"]
exclusive = true            # only the store binary, not core's whole-package run for a non-Rust file

[[rule]]
when = ["crates/api/fixtures/**", "crates/api/src/generated/**"]
packages = ["api"]          # macro-generated or data-driven tests: run the package whole
reach = false               # its dependents do not read the fixtures

[[rule]]
when = ["build.rs", "proto/**"]
full = true
```

### `[tests]`

| Key | Default | Meaning |
|---|---|---|
| `always` | `[]` | nextest filtersets that always run (smoke tests) |
| `never` | `[]` | Quarantine; dropped unless the test itself changed |

### `[decider]`

| Key | Default | Meaning |
|---|---|---|
| `model` | `"pplx-decider-v1.3"` | Decider model id; env `DECIDERTEST_MODEL` overrides. Prefer a versioned id: thresholds were calibrated on this one |
| `base_url` | `"https://api.perplexity.ai/v1"` | Not settable in a config file. Env `DECIDERTEST_BASE_URL` overrides (https, or http to loopback); requests go to `{base_url}/decisions` |
| `key_env` | `["PERPLEXITY_API_KEY"]` | Not settable in a config file |
| `key_file` | `"~/.config/decidertest/api_key"` | Not settable in a config file |
| `views` | `["names", "body"]` | Stage-2 views |
| `wording` | `"full"` | `full`: every question carries the question sentence and yes/no criteria (0.1.0's wording). `compact`: said once per request in `state` (as `task`), and each question only names its test; fewer tokens, weaker ranking (see [benchmarks](../benchmarks/README.md)) |
| `body_gate` | `0.0` | Above 0: ask every test's `names` question first, then the `body` question only of tests whose names answer reaches this (needs both views). Fewer tokens, some selection loss (see [benchmarks](../benchmarks/README.md)) |
| `batch` | `400` | Questions per request (the state is billed once per request) |
| `concurrency` | `8` | Requests in flight at once (a split asks its halves one after the other, so it adds none; starts stay paced) |
| `requests_per_second` | `5` | Request starts per second, 1 to 10 (the API allows 10 per second per organization, shared by every client) |
| `max_questions` | `12000` | Upper bound on questions per run; tests past it are selected unjudged |
| `max_state_chars` | `24000` | Size of the state sent per request: changed symbols (at most a quarter) plus the diff (at most 200,000) |
| `max_test_chars` | `800` | Test source per `body` question (at most 50,000) |
| `max_group_chars` | `600` | Group context, and separately the group's test names, per screening question (at most 50,000) |
| `timeout_secs` | `60` | Decider time budget; every request of a run, retries included, ends within it |
| `request_timeout_secs` | `25` | Own time limit of a request of more than `split_above` questions, when the budget left is longer; past it the batch is split |
| `split_above` | `16` | A batch of more questions that gets a 504 or runs past `request_timeout_secs` is asked again as two halves, recursively, instead of failing the run |
| `cache_dir` | `"~/.cache/decidertest"` | Answer cache. Each answer is keyed on its own by sha256 of the endpoint, the model, the change state (diff, changed packages and items) and the question; the answers to one change state share one append-only `.answers` file, one `<key> <answer> ok` line each (a line cut short is ignored). Editing a `[[rule]]` or a threshold re-asks nothing already answered for the same change. Also holds `literals-v1/`, the per-blob string-literal index of `paths.outside = "referenced"` (`cache clear` removes it too) |

### `[changes]`

Which changes feed selection. See [Choosing what changed](#choosing-what-changed).

| Key | Default | Meaning | CLI |
|---|---|---|---|
| `mode` | `"auto"` | `auto` \| `uncommitted` \| `staged` \| `unstaged` \| `branch` \| `last` \| `since` \| `range` | `--changes MODE` or a scope flag |
| `default_branch` | `"auto"` | `auto` = `origin/HEAD` → `origin/main` → `origin/master` → `main` → `master` | `--branch BASE` |
| `base` | `""` | Base revision for `mode = "range"` | `--base REV`, `--range A..B` |
| `last` | `1` | Commit count for `mode = "last"` | `--last N` |
| `since` | `"midnight"` | Window for `mode = "since"` (git date syntax) | `--since WHEN` |
| `recent` | `"midnight"` | auto's size-guard fallback window | |
| `max_files` | `60` | auto size guard: non-ignored files | |
| `max_lines` | `3000` | auto size guard: changed lines, both sides | |
| `include_untracked` | `true` | Untracked files count as added | |
| `files` | `[]` | Restrict the diff to these paths, directories or globs, like `--files`; only a listed file counts as wholly changed | `--files PATH_OR_GLOB` |

### `[coverage]`

See [Coverage map](#coverage-map).

| Key | Default | Meaning |
|---|---|---|
| `map` | `".decidertest/coverage.json.gz"` | Map path (repo-relative or absolute); `coverage build` writes it, selection reads it |
| `policy` | `"gate"` | `gate` \| `must` \| `boost` \| `off`: what tests that execute a changed function get, and whether the rest are dropped |
| `max_age_commits` | `200` | A map further behind the change base, or built on a commit not in `HEAD`'s history, downgrades `gate`/`must` to `boost` |
| `llvm_bin` | `""` | Directory with `llvm-profdata` and `llvm-cov`; empty = rustc sysroot (`llvm-tools`), `PATH`, Homebrew `llvm` |
| `jobs` | `0` | Parallel mapping jobs in `coverage build`; `0` = one per core |

### Profiles

`[profile.NAME]` takes any `[select]`, `[changes]`, `[decider]`, `[tests]` or `[coverage]` key, flat. Choose it with `--profile NAME`
or `DECIDERTEST_PROFILE=NAME`.

```toml
[profile.ci]
top_n = 60
threshold = 0.2           # below the 0.2 boost: every test with static evidence runs
on_decider_error = "full"
```

### Global flags

Change scope: `--changes MODE`, `--uncommitted`, `--staged`, `--unstaged`, `--branch [BASE]`, `--last N`,
`--commit REV`, `--since WHEN`, `--base REV`, `--head REV`, `--range A..B`, `--files PATH_OR_GLOB`.

Other: `--profile NAME`, `--config PATH`,
`--format human|json|command|filter|list`, `--json PATH`, `--no-decider`, `--without-decider reach|evidence`,
`--offline`, `--top-n N`, `--top-fraction F`, `--threshold F`, `--group-threshold F`, `--max-tests N`,
`--runner auto|nextest|cargo`, `-v`.

## Outputs and exit codes

| `--format` | stdout | stderr |
|---|---|---|
| `human` (default) | the runner command | summary |
| `command` | the runner command | |
| `filter` | the nextest filterset | |
| `list` | one selected test per line: `package<TAB>module::test<TAB>file:line` | |
| `json` | the full report | |

`--json PATH` writes the full report to a file with any format. Report fields: `version`, base, head,
`changes` (`requested`, `used`, `what`, `reason`, `base`, `head`, `files`, `ignored_files`, `files_before_narrowing`, `lines`, `narrowed_from`),
profile, config path, changed files, ignored files, `outside_ignored_files`, escalations (`kind`:
`full`, `whole`, `changed`, `ignored`), rules fired, changed, reached, whole and `dependency_packages`,
changed items, `picks` (`top_n`, `threshold`, `only_top_n`, `only_threshold`), `filtersets_run`,
per-stage Decider usage (asked, requests, splits, `cache_hits` = questions answered from the cache,
input/output tokens, ms, `est_cost_usd`), `timings_ms` (wall time per layer; `-v` prints the same on
stderr), the filter and the command, and one entry per candidate:

| Field | Meaning |
|---|---|
| `package`, `file`, `line`, `module`, `name` | Test identity |
| `reach_depth` | Reverse-dependency hops from a changed package |
| `evidence` `{kind, symbols}` | Static evidence and the changed names it matched; `covered(n)` = no static evidence, but the coverage map says the test executes `n` changed functions |
| `group_noul` | Stage-1 score of the test's group |
| `nouls` `{names, body}` | Stage-2 score per view |
| `score` | Max over views + boost |
| `ranks` `{names, body}` | Rank per view |
| `coverage` `{known, covered}` | Whether the coverage map knows the test, and the changed functions it executes |
| `reasons` | Why it was selected or dropped (`not-covered` = dropped by the coverage gate, `covered` = must under `policy = "must"`) |
| `selected` | Final verdict |

Top-level `coverage`: `map`, `commit`, `age_commits`, `policy_requested`, `policy_used`, `covered`,
`gated_out`, `unknown`, `blind_items` (`{package, item, why}`), `no_gate_packages`, `reason`.

Exit codes:

| Code | Meaning |
|---|---|
| `0` | OK, including "nothing worth running" |
| `1` | Usage, config or git error |
| runner's code | `cargo decidertest run` returns what nextest or cargo test returned |

## CI usage

Use decidertest as a pre-merge fast lane; keep the full suite on main and for releases.

```sh
git fetch --no-tags origin main            # the branch scope needs the base branch
cargo decidertest run --profile ci --branch origin/main --json decidertest-report.json
```

- Set `PERPLEXITY_API_KEY` as a CI secret. Without it the lane still runs, at reach level.
- Persist `~/.cache/decidertest` (or `decider.cache_dir`) between runs so reruns of the same diff are free.
- Release and main-branch builds: run the full suite (`cargo nextest run --workspace`), not decidertest.

## Cost and latency

- Price: $0.02 per million input tokens for `pplx-decider-v1.3` and the other 27B models, $0.01 for
  `pplx-decider-flash-v1.3`; output tokens are free. `est_cost_usd` in the report uses the price of
  `decider.model`.
- Each request carries the change (changed packages, changed items and the `-U5` diff, at most
  `decider.max_state_chars`) as `state`, billed once per request, and up to `decider.batch` questions.
  A judged test costs two questions (one per view). Each question costs about 20 tokens of overhead
  plus its text. On the [benchmarks](../benchmarks/README.md) a selection cost $0.001 to $0.014.
- Requests run in parallel (`decider.concurrency`), their starts paced to `decider.requests_per_second`
  (the API allows 10 per second per organization). A 429 waits `Retry-After`; 500/502/503/504 back off
  (a 504 on a large batch splits it). The API also limits input tokens per minute per organization,
  per model (15 M for `pplx-decider-v1.3`, 4 M for `pplx-decider-flash-v1.3` when this was written):
  runs of a few million tokens each, started together, can be throttled with 429s. A throttled run
  waits, and if the wait runs past `decider.timeout_secs` it fails, and `on_decider_error` (default:
  every reached test) applies; it never selects fewer tests because of a 429.
  Every request of a run ends within `decider.timeout_secs`.
- Answers are cached in `~/.cache/decidertest` per question, so reruns on the same change cost nothing,
  and so does re-selecting after changing `[[rule]]`s, thresholds or `top_n`. Clear with
  `cargo decidertest cache clear`.

## Troubleshooting

| Symptom | Cause | Do |
|---|---|---|
| stderr line says Decider is skipped | No key | See [Key setup](#key-setup). Default `without_decider = "reach"` runs every reached test; `--without-decider evidence` narrows to must-runs, static evidence, rules and `tests.always` |
| stderr notice that `cargo test` is used | `runner = "auto"` and cargo-nextest is missing | Nothing, or `cargo install cargo-nextest --locked` for faster runs and `-E` filtersets |
| runner not found with `--runner nextest` | cargo-nextest missing | `cargo install cargo-nextest --locked`, or `--runner auto` |
| Escalated to a full run | A `paths.full_run` path changed, the root `Cargo.toml` changed beyond versions (profiles, `[patch]`, workspace dependencies), a `[[rule]]` with `full = true` fired, `paths.outside = "full"` with a file outside every package, or Decider failed with `on_decider_error = "full"` | Read the escalations in the summary or `--format json`; let it run |
| Selection is much larger than expected | No key or `--no-decider` with `without_decider = "reach"`; Decider failed (stderr `decidertest: Decider failed: <cause>; …`) and `on_decider_error = "reach"`; or `--offline` with uncached questions (unjudged → selected) | Check the summary and `cargo decidertest doctor`; add a key, or use `--without-decider evidence` |
| `Decider failed: HTTP 400 (request rejected): Decision question requires N tokens … exceeding maximum context length` | The state plus one question is over 256K tokens (unusual text can run near one char per token) | Lower `decider.max_state_chars`, `max_test_chars` or `max_group_chars`; this run selected every reached test |
| Config error: `decider.base_url cannot be set in a config file` (also `key_env`, `key_file`) | A `decidertest.toml` or profile sets where the key goes | Remove the key; use `DECIDERTEST_BASE_URL` in the environment |
| `Decider failed: HTTP 429 (rate limited)` | Over 10 requests per second or the token-per-minute limit for the organization (other clients count) | Lower `decider.requests_per_second` or `decider.concurrency`; this run selected every reached test |
| `Decider failed: HTTP 401 (API key rejected)` | Wrong or revoked key | Fix the key; see [Key setup](#key-setup) |
| No network | Offline | `cargo decidertest run --offline`: cached answers are used; tests with uncached questions are unjudged and selected |
| Expected test not selected | Low score or no static link | `cargo decidertest explain <PATTERN>`; add a `[[rule]]` or `tests.always` entry |
| Config error naming an unknown key (exit 1) | Typo in `decidertest.toml` or a key in the wrong table | Fix the named key |
| Default branch cannot be resolved | No `origin/HEAD`, `origin/main`, `origin/master`, `main` or `master` | Set `changes.default_branch`, or pass `--branch BASE` / `--base REV` |
| Wrong change scope in the `decidertest: changes = …` line | `auto` guessed differently from what you meant | Pass a scope flag (`--uncommitted`, `--branch`, `--last N`, …); see [Choosing what changed](#choosing-what-changed) |
| `coverage:` line says `no gating in [...]` | The diff touches something coverage cannot see (see `blind_items` in `--format json`) | Nothing: those packages are selected as without a map |
| `coverage build` fails on llvm tools | No `llvm-profdata`/`llvm-cov` matching rustc's LLVM major | `rustup component add llvm-tools`, or set `coverage.llvm_bin` |

## Limits

- Static evidence is name-based (syn, no type resolution). Two functions with the same name in
  different modules look the same; a call through a trait object or a closure may not be seen. Decider
  and the top-N policy cover some of what static evidence misses.
- Tests generated by macros are invisible to the syn scan by default. With `select.macro_tests = true`,
  tests generated by a `macro_rules!` macro of the same package are found when an arm expands to
  `#[test] fn $name` (directly or through another such macro) and the invocation passes the name as
  a plain identifier: `rgtest!(r206, |dir, cmd| …)`, `matches!(match9, "*.rs", "foo.rs")`. Their
  source is the invocation followed by the macro's definition. Tests generated otherwise (`rstest`
  cases, `test-case`, `paste!`-built names, proc macros, custom harnesses) are invisible to the syn
  scan. Cover them with a `[[rule]]` that runs their package whole (`packages = [...]`).
- Doc tests are not run by nextest. Run `cargo test --doc` separately when you change public docs.
- Decider is not a guarantee of recall: failing tests linked to the change only through data can
  score near 0 and be left out.
- A workspace below the git root (say `rust/`) loads when you run from inside it. Path globs
  (`paths.full_run`, `paths.ignore`, `[[rule]] when`) stay relative to the git root, and
  `coverage build` still expects the workspace at the git root.
- `select.threshold` and `group_threshold` were calibrated on `pplx-decider-v1.3`. Another model
  (including Flash) needs its own calibration: Flash's answers run lower, so at these thresholds it
  screens out most groups (see the benchmarks).
