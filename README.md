# decidertest

**Rust test selection: run only the tests a change can break (cargo nextest or cargo test), with
crate reach, static evidence, an optional coverage map and Perplexity Decider judgments.**

> decidertest is a variant of [jevtest](https://crates.io/crates/jevtest) 0.3.1 by
> [Aram Alipoor](https://github.com/aramalipoor/rust-jevtest), licensed MIT OR Apache-2.0. The crate
> reach, `syn` test discovery, static evidence, coverage map, change scopes, rules and command output
> are jevtest's work, and this repository keeps its full history. What differs:
>
> - The ranking step asks Perplexity Decider (the Decisions API, `pplx-decider-v1.3` by default)
>   instead of TypeSafe Jev. The change is sent once per request as `state`; each test or module
>   group is one `noul` question, answered as a probability of yes.
> - Defaults were changed for Decider: `select.threshold` 0.3 (jevtest: 0.85),
>   `decider.concurrency` 8, `decider.max_questions` 12,000. See
>   [docs/agents.md](docs/agents.md#threshold).
> - A workspace below the git root (for example `rust/`) loads when you run from inside it.
> - A repository's config file cannot choose the API endpoint or where the key comes from, and the key
>   only travels over https. A test whose question failed, or was answered for only one of its two
>   views, is selected rather than ranked. The coverage boost is +0.2 (jevtest: +0.3).
> - Every benchmark in jevtest's README was measured with Jev and is not repeated here.
>
> decidertest is not affiliated with or endorsed by jevtest's author, TypeSafe or Perplexity.
> See [NOTICE](NOTICE).

Big Rust workspaces have thousands of tests, and coding agents rerun all of them after every edit.
decidertest picks the tests a change can affect and prints one test command.

## How it works

1. **Crate reach** finds the packages a diff can affect: changed packages and their reverse
   dependencies.
2. **Static evidence** (`syn`, no model) makes tests that changed, or that name or call a changed
   item, must-runs. Other tests that reach a changed item through the call graph get a ranking boost.
3. **Coverage map** (optional, built nightly) drops tests that never execute a changed function.
4. **Decider** screens module groups, then judges each remaining test twice: from its name and
   location, and from its source. The top picks per view, plus every test whose
   yes-probability (plus any boost) reaches `select.threshold`, are selected.
5. Every must-run and every pick becomes one `cargo nextest` (or `cargo test`) command.

## What to expect

Decider's yes-probabilities for single tests are low: most tests score near 0, and a thin tail
reaches the 0.3 threshold. In practice that means Decider trims a large reach; it is not a safety
net. Failing tests whose link to the change is through data rather than code (recorded fixtures,
replay files) can score near 0 and be left out. Static evidence, `[[rule]]`s and whole-package runs
catch what names reveal; keep the full suite in CI.

Public, rerunnable benchmarks are being added; until then this README quotes no measured figures.

## Paste this to your coding agent

```text
Integrate decidertest into this Rust project. Read its docs/agents.md first. Then install it
(`cargo install --path <checkout> --locked`, plus cargo-nextest if missing), run
`cargo decidertest doctor` and fix what it reports (a missing API key is fine), run
`cargo decidertest init` and paste the AGENTS.md block it prints into AGENTS.md, and add [[rule]]s
for paths decidertest cannot see (migrations, fixtures, macro-generated tests). From now on run
`cargo decidertest run` before finishing any change. Keep the full suite for releases and CI.
```

## For agents

```sh
cargo install --path . --locked        # provides `cargo decidertest` and `decidertest` (not on crates.io)
cargo decidertest doctor               # git, cargo metadata, runner, key, one tiny Decider call
cargo decidertest init                 # writes decidertest.toml, prints the AGENTS.md block to paste
cargo decidertest run                  # select + run; exit code = the test runner's
cargo decidertest --format json        # the full selection report on stdout
cargo decidertest explain <PATTERN>    # why each matching test was picked or skipped
```

What changed: by default your uncommitted work; with a clean tree, the branch vs the default branch,
or the last commit on it. Choose exactly with `--uncommitted`, `--branch`, `--last 3`, `--since today`
or `--files src/x.rs`. One stderr line says what was chosen
([details](docs/agents.md#choosing-what-changed)).

Key (optional): `PERPLEXITY_API_KEY`, or the file `~/.config/decidertest/api_key`. The key is sent
only as `Authorization: Bearer` over https to `https://api.perplexity.ai/v1/decisions` (or to
`DECIDERTEST_BASE_URL`, an environment setting), and is never printed. A `decidertest.toml` cannot
change the endpoint or the key source.

**Safe by default**

- No key, or Decider fails (an HTTP error after retries, a timeout, a malformed answer) → every test in
  the reached crates runs; never an error, and never a smaller selection unless you set
  `select.max_tests`.
- No cargo-nextest → falls back to `cargo test` with one notice.
- Toolchain changes, and `Cargo.toml`/`Cargo.lock` changes beyond version stamps and dependency bumps
  → full run. A dependency bump counts as a change to the crates that use it.
- Tests you changed always run. The optional coverage map only drops tests that never run changed code.

Cost: $0.02 per million input tokens for `pplx-decider-v1.3` ($0.01 for `pplx-decider-flash-v1.3`);
output tokens are free. Answers are cached per question, so a rerun on the same change costs nothing.

Full agent guide: [docs/agents.md](docs/agents.md) covers doctor checks, key setup, the selection
layers, the threshold measurements, the coverage map, every config key, outputs, CI, cost,
troubleshooting and limits.

MIT OR Apache-2.0 ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)), as jevtest.
