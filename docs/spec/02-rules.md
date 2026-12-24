# Jarvis Specification: Rules

This file uses the technical names in `00-overview.md` section 0.3. All sub-phases must obey these rules. `CLAUDE.md` repeats them for code changes.

## 1. Principles

1. The best code is the code that is not written. The least amount of code that meets the acceptance criteria is the ideal.
2. Do not write code that this specification does not ask for. Do not add features, options or behaviors.
3. Use a crate or a tool when one gives the function. Do not write your own version.
4. Each struct, function and file has one responsibility.
5. A change in the change map (`01-architecture.md` section 12) touches only the listed files.
6. A new plugin uses a free data source without an API key when one exists. Use a source with a key only after the user agrees. The PR of such a plugin names the environment variable and the sign-up page (`01-architecture.md` decision 30).

## 2. Rust Code Rules

| # | Rule | Enforced by |
|---|---|---|
| R1 | Rust stable, edition 2024. Python is permitted only in `train/`. The other non-Rust code is the inline JavaScript of `src/adapters/review.html` and the Jarvis add-on: `repository.yaml` and the files of `addon/` that `01-architecture.md` section 8 lists (YAML, `Dockerfile`, `nginx` configuration, a start script of at most 10 lines and a static page with no script), the POSIX `sh` install script `install.sh` (sub-phase 27.8), and the `Dockerfile` and `compose.yaml` of the Jarvis image (sub-phase 27.9). | Review, structure tests of sub-phase 12.9g |
| R2 | `cargo fmt --check` passes. | `rust-format` |
| R3 | `cargo clippy --all-targets -- -D clippy::pedantic -D warnings` passes. | `rust-lint` |
| R4 | A function has a maximum of 50 lines. | `rust-lint` (`too_many_lines`, `clippy.toml`) |
| R5 | No dead code. | `rust-lint` (`dead_code = "deny"`) |
| R6 | No `unwrap` outside tests. No `unsafe`. | `rust-lint` (`unwrap_used`, `unsafe_code = "forbid"`) |
| R7 | Every item has a doc comment: functions, methods, structs, enums, traits, fields, variants, constants and modules. | `rust-lint` (`missing_docs`, `clippy::missing_docs_in_private_items`) |
| R8 | The cyclomatic complexity of a function is 10 or less. | `complexity` |
| R9 | The Halstead volume of a function is 1000 or less. The Halstead difficulty is 30 or less. | `complexity` |
| R10 | Code duplication is 3% or less. | `duplication` (`jscpd --threshold 3`) |
| R11 | Line coverage is more than 80%. This applies to all code written, from the first commit. Gate, structure and conformance tests are part of the coverage run. | `rust-test` |
| R12 | The layer and modularity rules (`01-architecture.md` section 1) are true. | `architecture` |
| R13 | Only the files in `01-architecture.md` section 8. | Structure test in `xtask/src/gates.rs` |
| R14 | A file has a maximum of 500 lines where possible. | Review |
| R15 | All domain functions are pure. Other code uses pure functions where possible. | Review, `architecture` |
| R16 | Each port has exactly one production adapter. The only exception is `Plugin` (one adapter for each remote API). Port fakes are in `src/testing/fakes.rs`. A fake server that only one adapter's tests use (for example `FakeHaServer`) is in the test block of that adapter. | Review |
| R17 | The same code runs on the GPU and the CPU. `device` selects it. No separate GPU and CPU code paths. | Review |
| R18 | Obey the application-code rules of the Google Rust Style Guide. `CLAUDE.md` lists them. Clippy enforces the rules that have a lint (`wildcard_imports`, `enum_glob_use`, `string_add`, `fn_params_excessive_bools`, `needless_for_each`, `must_use_candidate`). | `rust-lint`, review |
| R19 | Do not skip the pre-commit hook (`git commit --no-verify`). | Review |
| R20 | Obey the comment rules in section 2.1. | Review |
| R21 | Every test is deterministic (section 6). | `rust-test`, `bench`, `python`, `quint` |
| R22 | Every required check runs in the pre-commit hook and in CI, except where section 7.3 says otherwise. | Structure tests in `xtask/src/gates.rs` |
| R23 | The Rust toolchain and each tool have a fixed version. `setup` and the CI jobs install the same versions. | `rust-toolchain.toml`, structure tests |
| R24 | Verus verifies every function in `src/domain/`. Trusted code is only in `src/domain/contracts.rs` (section 5.1). | `verus`, structure test in `xtask/src/gates.rs` |

### 2.1 Comment and Text Rules

These rules apply to code, comments, doc comments, commit messages, PR descriptions and documentation.

1. A doc comment states what the item is or does in one line where possible. It does not restate the name.
2. A normal comment states only what the code cannot state: a reason, a constraint or a source. Most functions have no normal comment.
3. Comments are short, terse and specific. A high signal-to-noise ratio is required.
4. No emojis. No decorative characters, banners or ASCII art.
5. No AI-style text. Examples: "Here we", "Let's", "Now we", "Note that", "Simply", "This function", "comprehensive", "robust", "seamlessly", "leverage", hedging, apologies, summaries of what was just written.
6. No commented-out code. No `TODO` or `FIXME` without an issue number.
7. No AI attribution anywhere: no "Generated by", no "Co-Authored-By".

## 3. Python Rules

All Rust rules that can apply to Python apply to `train/`. Sub-phase 3.5 makes the tools enforce them. The `python` check runs all tools in this table.

| Rust rule | Python rule | Tool |
|---|---|---|
| R1 | Python 3.12. Python code is only in `train/`. | Review |
| R2 | `ruff format --check` passes. | `ruff format` |
| R3 | `ruff check` passes with `select = ["ALL"]`. The only ignored rules are `COM812` and `ISC001` (they conflict with the formatter) and `D203` and `D213` (they conflict with `D211` and `D212`). Test files can use `assert` (`S101`). | `ruff check` |
| R3 (types) | `mypy --strict` passes. Every function has type annotations. | `mypy`, `ruff check` (`ANN`) |
| R4 | A function has a maximum of 50 code lines (`ploc`: no blank or comment lines). | `complexity` |
| R5 | No unused imports, variables, arguments, functions, classes or attributes. | `ruff check` (`F401`, `F841`, `ARG`), `vulture --min-confidence 60` |
| R7 | Every module, class and function has a docstring, including private ones. | `interrogate --fail-under 100`, `ruff check` (`D`) |
| R8 | Cyclomatic complexity 10 or less for each function. | `complexity`, `ruff check` (`C901`, `max-complexity = 10`) |
| R9 | Halstead volume 1000 or less. Halstead difficulty 30 or less. | `complexity` |
| R10 | Code duplication is 3% or less (counted with Rust). | `duplication` |
| R11 | Line coverage of `train/` is more than 80%. | `pytest --cov --cov-fail-under=80.01` |
| R13 | Only the listed files. | Structure test |
| R14, R15, R20 | 500 lines for each file where possible. Pure functions where possible. Comment rules. | Review |
| R18 | The Google Rust Style Guide rules that apply to Python. `CLAUDE.md` lists them. `ruff` enforces the rules that have a lint (`F403`, `FBT`, `ISC`, `UP`, `FLY`, `ERA`, `N`, `BLE`). | `ruff check`, review |

Do not turn off a rule with `# noqa` or `# type: ignore` to pass a check. Change the code.

## 4. Quint Rules

1. Each stateful component in `01-architecture.md` section 13 has one model in `quint/`. The module name is the file name. Simple stores (G19) have unit tests instead. Exception: `composed.qnt` also has one wrapper module for each model that it imports, because Quint instantiates only a module that has a constant.
2. A model has state variables, an `init` action, one action for each event, a `step` action that chooses any enabled event, and the named invariants of section 13. The invariant names are binding. An invariant must be able to fail: a property that the types or a definition make true is not an invariant. A property about one step uses history variables (for example `lastAction` and the previous value). A check to a step bound is bounded evidence. A model has the interleavings that the code has: concurrent requests, jobs in flight and late outside events. Thus the conformance traces reach them.
3. A model uses small constants so that model checking ends: for example, two satellites, three intents and five time units.
4. The model is merged in its own PR before the Rust code that implements it.
5. `just quint` runs these commands for each model:
   - `quint typecheck`.
   - `quint test --seed=1 --match='^ac_'` (the `run` tests in the model). Without `--match`, Quint runs only the names that end with `Test`. Section 6.1 names the tests `ac_<phase>_<n>_<k>_<words>`.
   - `quint run --seed=1 --invariant=allInvariants --max-samples=10000 --max-steps=30`. Only `composed.qnt` defines `pure val SAMPLES`, and it uses that number of samples instead of 10000, because a step of the composition is slow to simulate.
   - `quint verify --invariant=allInvariants --max-steps=10` (Apalache). A model that defines `pure val VERIFY_STEPS` uses that bound instead of 10. Only a model whose check takes more than 10 minutes at 10 steps defines it, and its `quint run` still covers 30 steps. A model that defines `val Inductive` runs `quint verify --inductive-invariant=Inductive --invariant=allInvariants` instead. This check is a proof for all executions, not a step bound.
6. A conformance test uses `quint-connect` to replay 100 traces of 30 steps, from fixed seeds, against the Rust code. After each step, the Rust state must equal the model state. The driver is in the test block of the Rust module. The system driver (sub-phases 16.2 to 16.2c, 16.4 and 16.4b) is in `src/testing/e2e.rs`, because it uses all modules.
7. A change to a stateful rule changes the Rust code, the model and the driver in the same PR.

## 5. Proof Rules

Each acceptance criterion about Jarvis logic has a plain-English proof. A proof about a domain function is also a Verus proof. The sub-phase that writes the function writes its Verus proof in the same PR, and the `verus` check proves it (section 5.1).

Format:

```
- P-<phase>.<n>-<k> (AC-<phase>.<n>-<k>).
  Requires: <what is true before the call>.
  Ensures: <what is true after the call>.
  Argument: <short reasoning from the model and the code structure>.
```

1. `Requires` and `Ensures` are exact enough to become Verus clauses. A type invariant or a loop invariant is named in the argument.
2. A criterion about a pure function (a domain function, or a pure function of `xtask` or `train.py`) has a proof with `Ensures`. The proof states `Requires` only when the function has a precondition. A domain function that only builds log text for the user is an exception: its line says `Evidence: test.`
3. A criterion about other code (a use case or an adapter) has a proof when a short argument exists: an order of effects, a guard or one branch. The proof then can state only the argument. Else its line says `Evidence: test.`
4. An argument uses only the model of the sub-phase, earlier proofs and the invariants of a Quint model. It names each one that it uses.
5. A criterion that depends on an external system (HA, a tool, a model file, a network, the GPU), on the behavior of a crate or on wall-clock time has no proof. A conformance criterion has no proof. Its line in the proofs part says `Evidence: test.`
6. A `[Quint]` criterion has the proof `Evidence: model check.` A criterion about an invariant can give an inductive argument instead.
7. A `[Bench]` criterion has the proof `Evidence: benchmark.`

### 5.1 Verus Proofs

1. A proof with `Ensures` about a domain function is a Verus proof. `Requires` becomes the `requires` clause and `Ensures` becomes the `ensures` clause of the `#[verus_spec]` attribute on that function. The argument becomes the proof code: loop invariants, `proof!` blocks, and the spec functions and lemmas of the file.
2. Verus verifies every function in `src/domain/`, also a function without a proof. Each function has `#[verus_spec]`, or `#[verus_verify]` when it has no clauses. A `#[verus_verify]` on an `impl` block applies to its methods. Thus Verus also proves that no domain function overflows an integer, indexes out of bounds or fails an `expect`.
3. The spec functions, proof functions and lemmas of a file are in one `verus!` block at the end of the file, before the test module. They obey the comment rules of section 2.1. A normal build erases them and the `#[verus_spec]` clauses.
4. Only the proofs about domain functions are Verus proofs. Verus does not verify async code, so use cases and adapters keep their tests and Quint models. The proofs about `xtask` and `train.py` stay plain English.
5. Trusted code is only in `src/domain/contracts.rs`. It has a contract (`#[verifier::external_fn_specification]`) for each function of `std` or of a domain crate (`01-architecture.md` section 7) that domain code calls and that `vstd` does not specify. `assume_specification` expands to `unsafe` code, which the lints forbid. The file also has the axioms about these types that the proofs need, and a `#[verifier::external_type_specification]` for each external type and for each domain type with a `#[derive]` of a serde trait. Verus fails with an internal error on a `#[verus_verify]` type with such a derive. Float arithmetic, Unicode text functions and `jiff` methods get contracts in the same way.
6. A contract or an axiom states only what the documentation of its function or type states. Its doc comment links that documentation.
7. No other file has an `assume_specification`, a call of `assume` or `admit`, or an attribute whose name starts with `external`. A structure test in `xtask/src/gates.rs` checks this rule and rule 2 (sub-phase 0.18).
8. A sub-phase that writes domain code can also modify `src/domain/contracts.rs`, also when its Files list does not name it.
9. Verus does not compute float values. A clause about floats states the expression that gives the result, or an order that the code compares (for example `p(top) >= threshold`). The test of the criterion checks a claim about a numeric value (for example `decayed(4.0, last, last + half_life, half_life) = 2.0`).
10. Only Verus builds `src/domain/contracts.rs`: `src/lib.rs` declares it with `#[cfg(verus_only)]`. A normal build would report its functions as dead code. A loop invariant is a `#[cfg_attr(verus_only, verus_spec(...))]` attribute on the loop, and `src/lib.rs` turns on `proc_macro_hygiene` for it in `#![cfg_attr(verus_only, feature(...))]`. A contract for `str::split_once` needs the unstable `pattern` feature, because `split_once` takes a `Pattern`. Thus `src/lib.rs` also turns on `pattern` there, and `split_once` gets a contract with its documentation link. A normal build turns on no feature, so it stays on stable Rust.
11. Verus does not instantiate an `exists` inside a `forall` when the `exists` is inline or inside an open spec function with other terms. Put the `exists` in its own spec function and call that function in the `forall` (for example `chosen` in `src/domain/state_cache.rs`).

## 6. Test Rules

### 6.1 Acceptance Tests

1. A new sub-phase starts in a fresh context (section 7.1). Before any code, write a test for every acceptance criterion of the sub-phase:
   - No tag: an automated test in `rust-test` or `python`.
   - `[Bench]`: a Gungraun benchmark in `benches/domain.rs` with an absolute instruction budget (`Callgrind::hard_limits`). The criterion states the budget. A toolchain update keeps the stated budget.
   - `[GPU host]`: an automated test with `#[ignore]`, run by `just gpu-test` and the `gpu-test` job on the GPU host.
   - `[Quint]`: a `run` test or a named invariant in the model, checked by `just quint`.
2. Before the body of each domain function, write its `#[verus_spec]` clauses from the proofs (section 5.1). Run the new tests and `just verus`, and make sure they fail. Then write the code and the proof code.
3. Each acceptance criterion has exactly one test, or one test in each file that the criterion names (AC-0.1-2). The test name starts with its ID: `ac_2_3_1_<words>` in Rust, `test_ac_3_6_1_<words>` in Python, `ac_2_6_4_<words>` for a Quint `run` test. A split part keeps its letter: `ac_0_7b_1_<words>`. A `[Quint]` criterion about an invariant uses the invariant name of `01-architecture.md` section 13.
4. A sub-phase is complete only when all of its acceptance tests pass in the required checks of section 7.3.
5. A phase is complete only when the acceptance tests of all of its sub-phases pass on `main`.
6. Field log steps are not tests and gate nothing. A tool behavior or a file structure is never a field log step: it is a gate test or a structure test in `xtask/src/gates.rs`.
7. When a criterion replaces an earlier one ("This replaces AC-4.5b-4"), the sub-phase changes or deletes the old test in the same PR. The old ID is not used again.

### 6.2 Determinism

Every test gives the same result on every run with the same code.

1. Time: application tests use `#[tokio::test(start_paused = true)]` and `FakeClock`. No test sleeps on the wall clock. A timing criterion is written as an order of events in virtual time ("returns before virtual time advances"). A paused clock jumps to the next timer when all tasks wait, also when a task waits for a real socket. Thus no timer runs while code waits for a real socket in a test with a paused clock. An adapter that has such timers connects to its fake server through an in-memory stream (`tokio::io::duplex`). An adapter over a real local socket (`wiremock`) checks its deadlines between requests. Tokio does not advance a paused clock while a `spawn_blocking` task runs. The pools task of sub-phase 4.8 runs in `spawn_blocking` until its last sender drops. Thus an application test with timers uses a pools task with no blocking thread.
2. Randomness: every random source takes a seed. Tests use fixed seeds. The TTS adapter fixes the Supertonic seed to 1, so `synth` and `speech(text)` give bit-identical audio for the same text.
3. Network: tests use only local servers (`wiremock`, the fake HA server) and in-memory stores.
4. Files: tests write only to temporary folders.
5. Python: tests set `torch.manual_seed`, call `torch.use_deterministic_algorithms(True)` and run on the CPU.
6. Quint: `quint test` and `quint run` use `--seed=1`. Conformance tests replay traces from fixed seeds.
7. Performance: a CPU-bound pure function has a `[Bench]` instruction budget. Valgrind counts instructions, so the count is the same on every run. Wall-clock latency of real models is measured only by `[GPU host]` tests, with fixed inputs, a warm-up and a percentile threshold.

### 6.3 Test Structure

1. Domain tests use no fakes. Application tests use port fakes, with no network and no models. Adapter tests use local servers, in-memory object stores or the models in `models/`.
2. `just models` downloads the CPU models and libraries. `just gpu-models` downloads the GPU models and libraries and copies the fp16 files. `just cuda-libraries` downloads only the CUDA libraries. `just fixture-model` trains the fixture model.
3. Coverage is more than 80% for all code written, from the first commit. Sub-phase 0.1 puts the coverage gate in CI before any other code. The pre-commit hook does not run it (section 7.3).

## 7. PR, Commit and Required Check Rules

### 7.1 PRs and Stacks

1. One sub-phase is one PR with one concern. Three other kinds of PR exist:
   - A spec PR changes only `docs/spec/` and `CLAUDE.md`. Its title is `Spec: <Title>`, and its branch is `spec-<short-title>`.
   - A fix PR changes code that is on `main`: it fixes a defect or updates a dependency. Its title is `Fix: <Title>`, and its branch is `fix-<short-title>`. A defect fix adds a test that fails before the fix.
   - A release PR sets the semantic version of a release (`01-architecture.md` decision 48). It changes only `Cargo.toml`, `Cargo.lock` and `addon/config.yaml`. Its title is `Release: <version>`, and its branch is `release-<version>` (sub-phase 27.1).

   A spec PR, a fix PR or a release PR has the base `main`. It is not a layer of a phase stack.
2. Each PR starts in a fresh context: a new Claude Code session that reads only `CLAUDE.md`, `00-overview.md`, `01-architecture.md`, `02-rules.md`, the section of that sub-phase (or the sections that a spec or fix PR changes), and the sections that its proofs, criteria and model cite.
3. Each phase is one stack of GitHub native stacked PRs, made with `gh stack`. The trunk is `main`. The layers are the sub-phases in order. The first layer of a phase can sit on the top layer of the previous phase while that stack is open.
4. The branch name of a sub-phase is `<phase>.<n>-<short-title>`. Its PR title is `<phase>.<n> <Title>`. `<n>` is a number. A split part adds a letter to it (rule 8).
5. A PR is measured and diagrammed against its base branch, which is the layer below it (`pr-size`, `diagram`).
6. The PR description follows `.github/pull_request_template.md`:
   - The PR summary: two or three sentences that state what the PR did and which problem it solves or which feature it adds. Write it after the code, from the actual change. Do not copy the goal of the sub-phase.
   - Short bullet points of what changed.
   - One check box for each required check, and the boxes "Started in a fresh context", "Codex review threads resolved" and "`[GPU host]` criteria pass in `gpu-test`".
7. The Codex GitHub app reviews each PR. Resolve every review thread before merge.
8. A PR changes at most 400 lines (added plus deleted). These files do not count: `Cargo.lock`, `docs/architecture.md`, `src/testing/house.json`. If a sub-phase cannot fit, first split it in a spec PR. The first part keeps its number. Each later part adds a letter: `4.5b`, `4.5c`. No other sub-phase changes its number.
9. Merge only with `just merge <pr>` (sub-phases 0.15 and 0.16). It merges a PR whose base is `main` (the bottom layer of a stack, a spec PR or a fix PR) by squash when the PR head contains the head of `main` (the PR is not behind its base), every required check passed (a skipped `gpu-test` passes only for a docs-only PR, section 7.3), every review thread is resolved, every check box is checked, and the title, the branch and the summary follow rules 1, 4 and 6. The squash commit is the inspected head commit, with the PR title and summary as its message. GitHub then rebases the rest of the stack. Only one `just merge` runs at a time: `gh pr merge` cannot require a base commit, so a second merge that runs at the same time can squash onto a `main` that moved after its check.
10. Bootstrap: a rule applies from the sub-phase that adds its gate. Until then, check the rule by hand. Before sub-phase 0.5, the PR description has a summary and short bullet points. Before sub-phase 0.6, count the PR size with `git diff --numstat`. Do not push to `main`. Merge layers 0.2 to 0.15 with `gh pr merge --squash --subject "<PR title>" --body "<PR summary>"` when every CI job passed, every review thread is resolved and every check box is checked. Sub-phase 0.16 merges itself with its own `just merge`.
11. After a change to a lower layer, run `gh stack rebase` and `gh stack push`.
12. A PR that adds or changes a capability or a setup step updates `README.md` or the matching guide of `docs/guide/` in the same PR. A spec PR does not change `README.md` or `docs/guide/`.

### 7.2 Commits

1. Each commit passes the pre-commit hook. Before each commit, the author runs `just lint` and the tests of the code that changed, so that failures show before CI. The pre-push hook refuses a push to `main`.
2. Each merged layer is one squash commit on `main`. Its message is the PR title, a blank line and the PR summary.
3. No "Co-Authored-By" line. No AI attribution.
4. CI makes no commits. Each PR commits its own `docs/architecture.md` (sub-phase 0.11).

### 7.3 Required Checks

CI runs each check as a separate job. "Push" is a push to `main`. `just merge` requires all of them. `just check` runs the same checks in the pre-commit hook, as listed.

| Check | Command | CI | Pre-commit hook |
|---|---|---|---|
| `rust-format` | `just format` | Push, PR | Yes |
| `rust-lint` | `just lint` | Push, PR | Yes |
| `complexity` | `just complexity` | Push, PR | Yes |
| `duplication` | `just duplication` | Push, PR | Yes |
| `architecture` | `just architecture` | Push, PR | Yes |
| `fixture-model` | `just fixture-model` (the fixture model for `gpu-test`, saved in the CI cache) | Push, PR | Yes |
| `rust-test` | `just cov` (tests, gate tests, structure tests, conformance tests, coverage more than 80%) | Push, PR | No (too slow for the test machine) |
| `bench` | `just bench` (Gungraun instruction budgets) | Push, PR | Linux only (Valgrind does not run on macOS) |
| `python` | `just python` | Push, PR | Yes |
| `quint` | `just quint` | Push, PR | Yes |
| `verus` | `just verus` (`cargo verus verify -p jarvis`) | Push, PR | Yes |
| `workflow-lint` | `just workflow-lint` (`actionlint`) | Push, PR | Yes |
| `gpu-test` | `just gpu-test` on the self-hosted GPU runner | PR (skipped for a docs-only PR) | On the GPU host only (`JARVIS_DEVICE=cuda`) |
| `pr-size` | `xtask pr-size --base origin/<base branch> --limit 400` | PR | No (needs the PR base) |
| `diagram` | `xtask diagram --base origin/<base branch>`, posted on the PR | PR | No (needs the PR base) |

A docs-only PR changes only files under `docs/`, `README.md`, `CLAUDE.md` and `.github/pull_request_template.md`. Such a PR changes no code that `gpu-test` tests, so CI skips `gpu-test` for it, and live Jarvis on the GPU host does not stop (sub-phase 0.13). `just merge` accepts a skipped `gpu-test` only for a docs-only PR (sub-phase 0.15). The PR still checks the boxes of `gpu-test` and of the `[GPU host]` criteria.

The pre-commit hook does not run `rust-test`. On the test machine, its instrumented build and its tests, many of which load the real STT and TTS models on the CPU, take about 80% of a hook run, and the battery drains faster than the charger fills it. CI runs `rust-test` on each push and PR, and `just merge` requires it, so the coverage gate stays. `check` runs `lint` early, before the slow checks.

CI does not run `gpu-test` on the push to `main` after a merge. `just merge` merges only a PR whose head contains the head of `main` (section 7.1, rule 9). Thus the squash commit has the tree of the PR head, and `gpu-test` passed on that tree in the PR (sub-phase 0.13). The release workflow still runs `gpu-test` (sub-phase 0.14).

`check` also runs `just diagram`, which writes `docs/architecture.md`. A structure test in `rust-test` fails when the committed file is stale (sub-phase 0.11).
