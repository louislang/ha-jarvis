//! Gate tests (real tools on fixtures) and structure tests (the files that configure the checks).

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

use syn::buffer::{Cursor, TokenBuffer};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, ImplItemFn, ItemFn, ItemImpl, ItemMod, ItemTrait, Meta, Token, TraitItemFn};
use tempfile::TempDir;

/// The environment variables that a nested tool gets. The coverage settings of an outer `cargo llvm-cov` would change its result.
const KEPT_VARIABLES: [&str; 6] = [
    "PATH",
    "HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "SHERPA_ONNX_LIB_DIR",
];

/// A fixture crate with 10 lines, of which its test covers 5.
const HALF_COVERED: &str = "//! Fixture.

/// Adds one.
pub fn covered(value: u32) -> u32 {
    let next = value + 1;
    next
}

/// Adds the double and the triple.
pub fn uncovered(value: u32) -> u32 {
    let doubled = value * 2;
    let tripled = value * 3;
    doubled + tripled
}

#[test]
fn covers() { assert_eq!(covered(1), 2); }
";

/// A test that covers the lines of [`HALF_COVERED`] that its own test does not cover.
const REST_COVERED: &str = "
#[test]
fn covers_rest() { assert_eq!(uncovered(1), 5); }
";

/// A fixture crate with a function that is not used.
const UNUSED_FUNCTION: &str = "//! Fixture.

/// Returns one.
fn unused() -> u32 {
    1
}
";

/// A fixture crate that calls `unwrap` outside a test.
const UNWRAP_OUTSIDE_TEST: &str = "//! Fixture.

/// Parses a number.
///
/// # Panics
///
/// When `text` is not a number.
#[must_use]
pub fn parse(text: &str) -> u32 {
    text.parse().unwrap()
}
";

/// A fixture crate that calls `unwrap` inside a test.
const UNWRAP_INSIDE_TEST: &str = "//! Fixture.

/// Tests of the fixture.
#[cfg(test)]
mod tests {
    /// Parses a number.
    #[test]
    fn parses() {
        let number: u32 = \"1\".parse().unwrap();
        assert_eq!(number, 1);
    }
}
";

/// A fixture crate with a private function that has no doc comment.
const UNDOCUMENTED_FUNCTION: &str = "//! Fixture.

/// Returns `value`.
#[must_use]
pub fn public(value: u32) -> u32 {
    private(value)
}

fn private(value: u32) -> u32 {
    value
}
";

/// A fixture crate with a private struct that has no doc comment.
const UNDOCUMENTED_STRUCT: &str = "//! Fixture.

/// Returns `value`.
#[must_use]
pub fn public(value: u32) -> u32 {
    Private { value }.value
}

struct Private {
    /// The value.
    value: u32,
}
";

/// A fixture crate with an `unsafe` block.
const UNSAFE_BLOCK: &str = "//! Fixture.

/// Reads `value` through a raw pointer.
#[must_use]
pub fn read(value: &u32) -> u32 {
    // SAFETY: a reference is valid to read.
    unsafe { *std::ptr::from_ref(value) }
}
";

/// A fixture crate that is not formatted.
const UNFORMATTED: &str = "//! Fixture.

/// Returns one.
#[must_use]
pub fn one( ) -> u32 { 1 }
";

/// A fixture file with let chains in two functions.
const LET_CHAINS: &str = "fn first(a: Option<u32>, b: Option<u32>) -> u32 {
    if let Some(x) = a && let Some(y) = b && x > y { x } else { 0 }
}

fn second(a: Option<u32>) -> bool {
    while let Some(x) = a && x > 1 { return true; }
    false
}
";

/// The paths that Git must ignore: build output, models, the virtual environment, the local configuration and the data files.
const IGNORED: [&str; 11] = [
    "target/",
    "models/",
    ".venv/",
    "jarvis.local.toml",
    "habits.json",
    "voices.json",
    "jarvis.db",
    "generated.json",
    "training.json",
    "pools.json",
    "learned.toml",
];

/// Holds the gate tests that run `quint verify` one at a time: each starts an Apalache server on the same port.
static APALACHE: Mutex<()> = Mutex::new(());

/// The check boxes of the PR template that are not CI jobs.
const OTHER_BOXES: [&str; 3] = [
    "Started in a fresh context",
    "Codex review threads resolved",
    "`[GPU host]` criteria pass in `gpu-test`",
];

/// The repository root.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is a folder of the repository root")
}

/// Runs `command` with only the kept environment variables.
fn run(command: &mut Command) -> Output {
    let kept: Vec<(OsString, OsString)> = env::vars_os()
        .filter(|(name, _)| {
            name.to_str()
                .is_some_and(|name| KEPT_VARIABLES.contains(&name))
        })
        .collect();
    command
        .env_clear()
        .envs(kept)
        .output()
        .expect("the command starts")
}

/// Runs `program` with `arguments` in the repository root and returns its standard output.
fn stdout_in_root(program: &str, arguments: &[&str]) -> String {
    let output = run(Command::new(program).args(arguments).current_dir(root()));
    assert!(
        output.status.success(),
        "{program} {arguments:?} fails: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("the output is UTF-8")
}

/// Reads a file of the repository.
fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).expect("the file exists")
}

/// Parses a YAML file of the repository.
fn yaml(path: &str) -> serde_yaml::Value {
    serde_yaml::from_str(&read(path)).expect("the file is YAML")
}

/// Writes a temporary crate with `source` as `src/lib.rs` and the workspace lint settings.
fn fixture_crate(source: &str) -> TempDir {
    let workspace: toml::Table = read("Cargo.toml").parse().expect("Cargo.toml is TOML");
    let mut lints = toml::Table::new();
    if let Some(workspace_lints) = workspace
        .get("workspace")
        .and_then(|table| table.get("lints"))
    {
        lints.insert("lints".to_owned(), workspace_lints.clone());
    }
    let folder = TempDir::new().expect("a temporary folder");
    let manifest = format!(
        "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n{lints}"
    );
    fs::write(folder.path().join("Cargo.toml"), manifest).expect("the manifest is written");
    fs::create_dir(folder.path().join("src")).expect("the source folder is made");
    fs::write(folder.path().join("src/lib.rs"), source).expect("the source is written");
    fs::copy(
        root().join("clippy.toml"),
        folder.path().join("clippy.toml"),
    )
    .expect("clippy.toml is copied");
    folder
}

/// A fixture crate with one function whose body has `lines` lines.
fn long_function(lines: usize) -> String {
    let additions = "    total += 1;\n".repeat(lines - 2);
    format!(
        "//! Fixture.\n\n/// Adds.\n#[must_use]\npub fn long(value: u32) -> u32 {{\n    let mut total = value;\n{additions}    total\n}}\n"
    )
}

/// Runs the `justfile` recipe and the recipe arguments of `arguments` in `folder`.
fn recipe_in(folder: &Path, arguments: &[&str]) -> Output {
    run(Command::new("just")
        .arg("--justfile")
        .arg(root().join("justfile"))
        .arg("--working-directory")
        .arg(folder)
        .args(arguments))
}

/// Runs the `justfile` recipe `recipe` on a fixture crate with `source`.
fn recipe_on_fixture(recipe: &str, source: &str) -> Output {
    recipe_in(fixture_crate(source).path(), &[recipe])
}

/// Checks that `output` is a failure that names `lint`. Rustc writes lint names with `-`, Clippy with `_`.
fn assert_fails_with(output: &Output, lint: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr).replace('-', "_");
    assert!(
        !output.status.success() && stderr.contains(lint),
        "the command fails with {lint}, its output is: {stderr}"
    );
}

/// Checks that `output` is a success.
fn assert_passes(output: &Output) {
    assert!(
        output.status.success(),
        "the command fails: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs the coverage gate on a fixture crate with `source`.
fn coverage_gate(source: &str) -> Output {
    let fixture = fixture_crate(source);
    run(Command::new("cargo")
        .args(["llvm-cov", "--fail-under-lines", "80.01"])
        .current_dir(fixture.path()))
}

/// The `justfile` as JSON.
fn justfile() -> serde_json::Value {
    let dump = stdout_in_root("just", &["--dump", "--dump-format", "json"]);
    serde_json::from_str(&dump).expect("the dump is JSON")
}

/// The names of the recipes that `recipe` depends on.
fn dependencies(justfile: &serde_json::Value, recipe: &str) -> Vec<String> {
    let dependencies = justfile["recipes"][recipe]["dependencies"]
        .as_array()
        .expect("the recipe exists");
    dependencies
        .iter()
        .map(|dependency| {
            dependency["recipe"]
                .as_str()
                .expect("a recipe name")
                .to_owned()
        })
        .collect()
}

/// Checks that the body of `check` has the line `condition`.
fn assert_check_has_line(condition: &serde_json::Value) {
    let check = &justfile()["recipes"]["check"]["body"];
    assert!(
        check
            .as_array()
            .is_some_and(|lines| lines.contains(&serde_json::json!([[condition]]))),
        "check has the line {condition}: {check}"
    );
}

/// The steps of all jobs of a workflow.
fn steps(workflow: &serde_yaml::Value) -> Vec<&serde_yaml::Value> {
    let jobs = workflow["jobs"]
        .as_mapping()
        .expect("the workflow has jobs");
    jobs.values()
        .flat_map(|job| job["steps"].as_sequence().expect("the job has steps"))
        .collect()
}

/// The `run` commands of the steps of `job`.
fn runs<'workflow>(workflow: &'workflow serde_yaml::Value, job: &str) -> Vec<&'workflow str> {
    let steps = workflow["jobs"][job]["steps"]
        .as_sequence()
        .expect("the job exists");
    steps
        .iter()
        .filter_map(|step| step["run"].as_str())
        .collect()
}

/// Checks that a CI step installs a tool only with its `install-` recipe or with the version of its variable.
fn assert_installs_pinned(
    step: &serde_yaml::Value,
    justfile: &serde_json::Value,
    installed: &BTreeSet<String>,
) {
    if let Some(command) = step["run"]
        .as_str()
        .filter(|command| command.contains("install"))
    {
        let recipe = command.strip_prefix("just install-").unwrap_or(command);
        assert!(
            installed.contains(recipe),
            "the step runs an install- recipe: {command}"
        );
    }
    let action = step["uses"]
        .as_str()
        .and_then(|uses| uses.split_once('/'))
        .and_then(|(_, action)| action.strip_prefix("setup-"));
    if let Some((tool, _)) = action.and_then(|action| action.split_once('@')) {
        let variable = format!("{}_version", tool.replace('-', "_"));
        let version = justfile["assignments"][&variable]["value"]
            .as_str()
            .expect("the tool has a version variable");
        assert_eq!(
            step["with"][format!("{tool}-version").as_str()].as_str(),
            Some(version),
            "the {tool} step uses the version of {variable}"
        );
    }
}

/// The paths of the file table of `01-architecture.md` section 8.
fn file_table() -> Vec<String> {
    let architecture = read("docs/spec/01-architecture.md");
    let (_, section) = architecture
        .split_once("## 8. Files")
        .expect("section 8 exists");
    let (section, _) = section.split_once("\n## ").expect("section 9 follows");
    section
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|line| line.split_once('`'))
        .map(|(path, _)| path.to_owned())
        .collect()
}

/// Whether `path` matches a row of the file table. A `*` in a row matches any text.
fn in_table(table: &[String], path: &str) -> bool {
    table.iter().any(|row| match row.split_once('*') {
        Some((prefix, suffix)) => path.starts_with(prefix) && path.ends_with(suffix),
        None => row == path,
    })
}

/// A fixture file with a function that has 11 `if` branches: cyclomatic complexity 12.
fn branchy_function() -> String {
    let branches: Vec<String> = (1..=11)
        .map(|branch| format!("    if value == {branch} {{ return {branch}; }}\n"))
        .collect();
    format!(
        "fn branchy(value: u32) -> u32 {{\n{}    0\n}}\n",
        branches.concat()
    )
}

/// Runs `xtask complexity` on `path`, built in its own target folder.
fn complexity_gate(path: &Path) -> Output {
    let target = TempDir::new().expect("a temporary folder");
    run(Command::new("cargo")
        .args(["run", "--quiet", "--package", "xtask", "--target-dir"])
        .arg(target.path())
        .args(["--", "complexity"])
        .arg(path)
        .current_dir(root()))
}

/// Writes `source` to a temporary folder as `name`.
fn fixture_file(name: &str, source: &str) -> TempDir {
    let folder = TempDir::new().expect("a temporary folder");
    fs::write(folder.path().join(name), source).expect("the source is written");
    folder
}

/// Checks that `check` runs `recipe` after `before`.
fn assert_check_runs_after(before: &str, recipe: &str) {
    let check = dependencies(&justfile(), "check");
    let position = |name: &str| check.iter().position(|dependency| dependency == name);
    assert!(
        matches!((position(before), position(recipe)), (Some(first), Some(second)) if first < second),
        "check runs {recipe} after {before}, it runs {check:?}"
    );
}

/// Checks that `check` runs `recipe` after `before`, and that the CI job `recipe` runs `just <recipe>`.
fn assert_check_and_ci_run_after(before: &str, recipe: &str) {
    assert_check_runs_after(before, recipe);
    let command = format!("just {recipe}");
    assert!(
        runs(&yaml(".github/workflows/ci.yml"), recipe).contains(&command.as_str()),
        "{recipe} runs {command}"
    );
}

/// A fixture file with a function of 40 lines, of which no two are the same.
fn distinct_function() -> String {
    let lines: Vec<String> = (1..=37)
        .map(|line| format!("    let total = total * {line} + 1;\n"))
        .collect();
    format!(
        "fn distinct(total: u32) -> u32 {{\n{}    total\n}}\n",
        lines.concat()
    )
}

/// Runs `jscpd` with the limits of the `duplication` recipe on `folder`.
fn duplication_gate(folder: &Path) -> Output {
    run(Command::new("jscpd")
        .args([
            "--threshold",
            "3",
            "--min-tokens",
            "50",
            "--format",
            "rust,python",
        ])
        .arg(folder))
}

/// The workspace builds.
#[test]
fn ac_0_1_1_workspace_builds() {
    let target = TempDir::new().expect("a temporary folder");
    let output = run(Command::new("cargo")
        .args(["build", "--workspace", "--target-dir"])
        .arg(target.path())
        .current_dir(root()));
    assert!(
        output.status.success(),
        "cargo build --workspace fails: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The coverage gate fails 50% line coverage and passes 100%.
#[test]
fn ac_0_1_3_coverage_gate() {
    let half = coverage_gate(HALF_COVERED);
    let report = String::from_utf8_lossy(&half.stdout);
    let total: Vec<&str> = report
        .lines()
        .find(|line| line.starts_with("TOTAL"))
        .expect("the report has a total")
        .split_whitespace()
        .collect();
    assert!(
        total.windows(3).any(|lines| lines == ["10", "5", "50.00%"]),
        "the fixture has 10 lines with 5 missed, the total is {total:?}"
    );
    assert!(!half.status.success(), "the gate passes 50% line coverage");
    let full = coverage_gate(&format!("{HALF_COVERED}{REST_COVERED}"));
    assert!(
        full.status.success(),
        "the gate fails 100% line coverage: {}",
        String::from_utf8_lossy(&full.stderr)
    );
}

/// `check` runs the workflow lint but not the coverage gate, and the coverage gate has its limit.
#[test]
fn ac_0_1_4_check_skips_coverage_gate() {
    let justfile = justfile();
    let check = dependencies(&justfile, "check");
    assert!(
        check.contains(&"workflow-lint".to_owned()) && !check.contains(&"cov".to_owned()),
        "check runs workflow-lint and not cov, it runs {check:?}"
    );
    let cov = justfile["recipes"]["cov"]["body"].to_string();
    assert!(
        cov.contains("--fail-under-lines 80.01"),
        "cov has the 80.01 limit: {cov}"
    );
}

/// The pre-commit hook runs `just check` on each commit.
#[test]
fn ac_0_1_5_hook_runs_check() {
    let config = yaml(".pre-commit-config.yaml");
    let repos = config["repos"].as_sequence().expect("the config has repos");
    let hooks: Vec<&serde_yaml::Value> = repos
        .iter()
        .flat_map(|repo| repo["hooks"].as_sequence().expect("the repo has hooks"))
        .collect();
    let [hook] = hooks.as_slice() else {
        panic!("the config has one hook, it has {}", hooks.len());
    };
    let expected: serde_yaml::Value = serde_yaml::from_str(
        "{entry: just check, stages: [pre-commit], always_run: true, pass_filenames: false}",
    )
    .expect("the expected hook is YAML");
    let expected = expected
        .as_mapping()
        .expect("the expected hook is a mapping");
    for (key, value) in expected {
        assert_eq!(&hook[key], value, "hook field {key:?}");
    }
}

/// CI has the triggers, with `push` on `main` only, and runs the checks of this sub-phase.
#[test]
fn ac_0_1_6_ci_runs_checks() {
    let ci = yaml(".github/workflows/ci.yml");
    let expected: serde_yaml::Value =
        serde_yaml::from_str("{push: {branches: [main]}, pull_request: null, workflow_call: null}")
            .expect("the expected triggers are YAML");
    assert_eq!(ci["on"], expected, "the triggers");
    assert!(
        runs(&ci, "rust-test").contains(&"just cov"),
        "rust-test runs just cov"
    );
    assert!(
        runs(&ci, "workflow-lint").contains(&"just workflow-lint"),
        "workflow-lint runs just workflow-lint"
    );
}

/// Git ignores build output, models and data files.
#[test]
fn ac_0_1_7_git_ignores_generated_files() {
    assert_ignored(&IGNORED);
}

/// Git ignores your settings, the files of the settings form and the tokens.
#[test]
fn ac_27_2_7_git_ignores_settings_files() {
    assert_ignored(&[
        "settings.toml",
        "settings.toml.bak",
        "settings.toml.trying",
        "settings.toml.rollback",
        "jarvis.env",
    ]);
}

/// Asserts that `git check-ignore` ignores each of `paths`, with no global excludes file.
fn assert_ignored(paths: &[&str]) {
    let mut arguments = vec!["-c", "core.excludesFile=/dev/null", "check-ignore"];
    arguments.extend(paths);
    let ignored = stdout_in_root("git", &arguments);
    let lines: Vec<&str> = ignored.lines().collect();
    assert_eq!(lines, paths);
}

/// The toolchain is one fixed version with the required components.
#[test]
fn ac_0_1_8_toolchain_is_fixed() {
    let toolchain: toml::Table = read("rust-toolchain.toml")
        .parse()
        .expect("the file is TOML");
    let channel = toolchain["toolchain"]["channel"]
        .as_str()
        .expect("a channel");
    let parts: Result<Vec<u32>, _> = channel.split('.').map(str::parse).collect();
    assert!(
        matches!(parts.as_deref(), Ok([_, _, _])),
        "the channel is a version x.y.z: {channel}"
    );
    let components: BTreeSet<&str> = toolchain["toolchain"]["components"]
        .as_array()
        .expect("components")
        .iter()
        .map(|component| component.as_str().expect("a component name"))
        .collect();
    assert_eq!(
        components,
        BTreeSet::from(["clippy", "rustfmt", "llvm-tools-preview"])
    );
}

/// Each tool has a fixed version that `setup` and CI install.
#[test]
fn ac_0_1_9_tools_have_fixed_versions() {
    let justfile = justfile();
    let variables = justfile["assignments"].as_object().expect("assignments");
    let versioned: BTreeSet<String> = variables
        .keys()
        .filter_map(|name| name.strip_suffix("_version"))
        .map(|tool| tool.replace('_', "-"))
        .collect();
    let recipes = justfile["recipes"].as_object().expect("recipes");
    let installed: BTreeSet<String> = recipes
        .keys()
        .filter_map(|name| name.strip_prefix("install-"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        versioned, installed,
        "each tool has a version variable and an install- recipe"
    );
    let setup: BTreeSet<String> = dependencies(&justfile, "setup")
        .into_iter()
        .filter_map(|name| name.strip_prefix("install-").map(str::to_owned))
        .collect();
    assert_eq!(setup, installed, "setup runs every install- recipe");
    let ci = yaml(".github/workflows/ci.yml");
    for step in steps(&ci) {
        assert_installs_pinned(step, &justfile, &installed);
    }
}

/// Each tracked file is in the file table.
#[test]
fn ac_0_1_10_tracked_files_are_in_table() {
    let table = file_table();
    let tracked = stdout_in_root("git", &["ls-files"]);
    let unlisted: Vec<&str> = tracked
        .lines()
        .filter(|path| !in_table(&table, path))
        .collect();
    assert!(
        unlisted.is_empty(),
        "files not in 01-architecture.md section 8: {unlisted:?}"
    );
}

/// `lint` fails a function with 51 lines and passes 50.
#[test]
fn ac_0_2_1_lint_fails_long_function() {
    let long = recipe_on_fixture("lint", &long_function(51));
    assert_fails_with(&long, "too_many_lines");
    assert_fails_with(&long, "(51/50)");
    assert_passes(&recipe_on_fixture("lint", &long_function(50)));
}

/// `lint` fails a function that is not used.
#[test]
fn ac_0_2_2_lint_fails_dead_code() {
    assert_fails_with(&recipe_on_fixture("lint", UNUSED_FUNCTION), "dead_code");
}

/// `lint` fails `unwrap` outside a test and passes it inside a test.
#[test]
fn ac_0_2_3_lint_fails_unwrap_outside_test() {
    assert_fails_with(
        &recipe_on_fixture("lint", UNWRAP_OUTSIDE_TEST),
        "unwrap_used",
    );
    assert_passes(&recipe_on_fixture("lint", UNWRAP_INSIDE_TEST));
}

/// `lint` fails a private function or a private struct without a doc comment.
#[test]
fn ac_0_2_4_lint_fails_missing_private_docs() {
    for source in [UNDOCUMENTED_FUNCTION, UNDOCUMENTED_STRUCT] {
        assert_fails_with(
            &recipe_on_fixture("lint", source),
            "missing_docs_in_private_items",
        );
    }
}

/// The build fails an `unsafe` block.
#[test]
fn ac_0_2_5_build_fails_unsafe_code() {
    let fixture = fixture_crate(UNSAFE_BLOCK);
    let output = run(Command::new("cargo")
        .arg("build")
        .current_dir(fixture.path()));
    assert_fails_with(&output, "unsafe_code");
}

/// `format` fails a file that is not formatted.
#[test]
fn ac_0_2_6_format_fails_unformatted_file() {
    let output = recipe_on_fixture("format", UNFORMATTED);
    let diff = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success() && diff.contains("Diff in"),
        "format fails with a diff, its output is: {diff}"
    );
}

/// `check` runs the lint gates in order but not the coverage gate, and CI runs them.
#[test]
fn ac_0_2_7_check_and_ci_run_lint_gates() {
    let gates = ["workflow-lint", "format", "lint", "cov"];
    let check: Vec<String> = dependencies(&justfile(), "check")
        .into_iter()
        .filter(|recipe| gates.contains(&recipe.as_str()))
        .collect();
    assert_eq!(
        check,
        ["workflow-lint", "format", "lint"],
        "check runs the lint gates in this order and not cov"
    );
    let ci = yaml(".github/workflows/ci.yml");
    for (job, command) in [("rust-format", "just format"), ("rust-lint", "just lint")] {
        assert!(runs(&ci, job).contains(&command), "{job} runs {command}");
    }
}

/// `xtask complexity` fails a function with 11 `if` branches and names it.
#[test]
fn ac_0_3_8_complexity_fails_branchy_function() {
    let fixture = fixture_file("branchy.rs", &branchy_function());
    let output = complexity_gate(&fixture.path().join("branchy.rs"));
    let report = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the exit code, output: {report}"
    );
    assert!(
        report.contains("branchy"),
        "the output names the function: {report}"
    );
}

/// `rust-code-analysis-cli` gives metrics for each function of a file with let chains.
#[test]
fn ac_0_3_9_metrics_for_let_chains() {
    let fixture = fixture_file("chains.rs", LET_CHAINS);
    let path = fixture.path().join("chains.rs");
    let units = crate::complexity::units(path.to_str().expect("the path is UTF-8"));
    let [unit] = units.as_slice() else {
        panic!("one unit for one file, there are {}", units.len());
    };
    let functions: Vec<(&str, Option<f64>)> = unit
        .spaces
        .iter()
        .map(|space| (space.name.as_str(), space.metrics["cyclomatic"]["sum"]))
        .collect();
    assert_eq!(functions, [("first", Some(4.0)), ("second", Some(3.0))]);
}

/// `xtask complexity` passes a file without functions, whose unit has metrics without a value.
#[test]
fn complexity_passes_file_without_functions() {
    let fixture = fixture_file("constant.rs", "/// One.\nconst ONE: u32 = 1;\n");
    let path = fixture.path().join("constant.rs");
    let units = crate::complexity::units(path.to_str().expect("the path is UTF-8"));
    let [unit] = units.as_slice() else {
        panic!("one unit for one file, there are {}", units.len());
    };
    assert!(crate::complexity::violations(unit, &crate::complexity::LIMITS).is_empty());
}

/// `check` runs the complexity gate after the lint gate, and CI runs it.
#[test]
fn ac_0_3_10_check_and_ci_run_complexity_gate() {
    assert_check_and_ci_run_after("lint", "complexity");
}

/// `jscpd` fails two copies of a 40-line function and names both files.
#[test]
fn ac_0_4_1_duplication_fails_two_copies() {
    let fixture = fixture_file("first.rs", &distinct_function());
    fs::write(fixture.path().join("second.rs"), distinct_function()).expect("the copy is written");
    let output = duplication_gate(fixture.path());
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success() && report.contains("first.rs") && report.contains("second.rs"),
        "jscpd fails and names both files, its output is: {report}"
    );
}

/// `jscpd` passes one copy of the function.
#[test]
fn ac_0_4_2_duplication_passes_one_copy() {
    let fixture = fixture_file("first.rs", &distinct_function());
    assert_passes(&duplication_gate(fixture.path()));
}

/// `check` runs the duplication gate after the complexity gate, and CI runs it.
#[test]
fn ac_0_4_3_check_and_ci_run_duplication_gate() {
    assert_check_and_ci_run_after("complexity", "duplication");
}

/// The PR template has the sections `Summary`, `Changes` and `Checks`, in that order.
#[test]
fn ac_0_5_1_template_has_sections() {
    let template = read(".github/pull_request_template.md");
    let headings: Vec<&str> = template
        .lines()
        .filter_map(|line| line.strip_prefix("## "))
        .collect();
    assert_eq!(headings, ["Summary", "Changes", "Checks"]);
}

/// The PR template has one check box for each CI job and the three other boxes.
#[test]
fn ac_0_5_2_template_has_box_for_each_job() {
    let template = read(".github/pull_request_template.md");
    let boxes: Vec<&str> = template
        .lines()
        .filter_map(|line| line.strip_prefix("- [ ] "))
        .collect();
    let labels: BTreeSet<String> = boxes.iter().map(ToString::to_string).collect();
    assert_eq!(
        boxes.len(),
        labels.len(),
        "each box is in the template once: {boxes:?}"
    );
    let ci = yaml(".github/workflows/ci.yml");
    let jobs = ci["jobs"].as_mapping().expect("the workflow has jobs");
    let mut expected: BTreeSet<String> = jobs
        .keys()
        .map(|job| format!("`{}`", job.as_str().expect("a job name")))
        .collect();
    expected.extend(OTHER_BOXES.map(str::to_owned));
    assert_eq!(labels, expected);
}

/// `setup` installs the `gh-stack` extension.
#[test]
fn ac_0_5_3_setup_installs_gh_stack() {
    let setup = justfile()["recipes"]["setup"]["body"].to_string();
    assert!(
        setup.contains("gh extension install github/gh-stack"),
        "setup installs github/gh-stack: {setup}"
    );
}

/// The shell line that reads the PR base. In a native stack, `github.base_ref` is the trunk.
const READ_BASE: &str = "base=$(gh pr view \"$PR\" --json baseRefName --jq .baseRefName)";

/// The checkout step of the CI job `job`.
fn checkout(job: &serde_yaml::Value) -> &serde_yaml::Value {
    job["steps"]
        .as_sequence()
        .expect("the job has steps")
        .iter()
        .find(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("actions/checkout@"))
        })
        .expect("the job checks out")
}

/// Checks that the CI job `job` runs only on PRs, with the full history, reads the PR base, and
/// that a command has `command`. Returns the job.
fn assert_pull_request_job<'workflow>(
    ci: &'workflow serde_yaml::Value,
    job: &str,
    command: &str,
) -> &'workflow serde_yaml::Value {
    let steps = &ci["jobs"][job];
    assert_eq!(
        steps["if"].as_str(),
        Some("github.event_name == 'pull_request'"),
        "{job} runs only on pull_request"
    );
    assert_eq!(checkout(steps)["with"]["fetch-depth"].as_u64(), Some(0));
    let commands = runs(ci, job);
    assert!(
        commands.iter().any(|run| run.contains(READ_BASE)),
        "{job} reads the PR base, it runs {commands:?}"
    );
    assert!(
        commands.iter().any(|run| run.contains(command)),
        "{job} runs {command}, it runs {commands:?}"
    );
    steps
}

/// CI runs `pr-size` only on PRs, with the full history and the PR base.
#[test]
fn ac_0_6_6_ci_runs_pr_size_on_pull_requests() {
    let ci = yaml(".github/workflows/ci.yml");
    let job = assert_pull_request_job(&ci, "pr-size", "pr-size --base \"origin/$base\"");
    assert_eq!(
        job["permissions"]["pull-requests"].as_str(),
        Some("read"),
        "pr-size can read the PR base"
    );
}

/// `check` runs the architecture gate after the duplication gate, and CI runs it.
#[test]
fn ac_0_8_8_check_and_ci_run_architecture_gate() {
    assert_check_and_ci_run_after("duplication", "architecture");
}

/// CI posts the PR diagram against the PR base in one comment with the marker.
#[test]
fn ac_0_10_7_ci_posts_diagram_on_pull_requests() {
    let ci = yaml(".github/workflows/ci.yml");
    let job = assert_pull_request_job(&ci, "diagram", "diagram --base \"origin/$base\"");
    assert_eq!(
        job["permissions"]["pull-requests"].as_str(),
        Some("write"),
        "diagram can write PR comments"
    );
    let marker = "<!-- jarvis-architecture -->";
    let step = steps(&ci)
        .into_iter()
        .find(|step| {
            step["run"]
                .as_str()
                .is_some_and(|run| run.contains("diagram --base"))
        })
        .expect("a step draws the diagram");
    let run = step["run"].as_str().unwrap_or_default();
    assert_eq!(step["env"]["MARKER"].as_str(), Some(marker));
    for command in [
        "$GITHUB_STEP_SUMMARY",
        "startswith(\\\"$MARKER\\\")",
        "--method PATCH",
    ] {
        assert!(run.contains(command), "diagram runs {command}: {run}");
    }
}

/// `check` writes the diagram after the architecture gate.
#[test]
fn ac_0_11_3_check_writes_diagram() {
    assert_check_runs_after("architecture", "diagram");
}

/// The committed diagram is the document of the graph of the repository.
#[test]
fn ac_0_11_4_committed_diagram_is_current() {
    let graph = crate::graph::build(root()).expect("the graph builds");
    assert_eq!(
        read("docs/architecture.md"),
        crate::mermaid::document(&graph),
        "docs/architecture.md is stale: run just diagram"
    );
}

/// Runs `git` with `arguments` in `repository`, with a fixed identity and no signing.
fn git(repository: &Path, arguments: &[&str]) -> Output {
    run(Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(arguments)
        .current_dir(repository))
}

/// A fixture Quint model with a counter that `next` updates, the invariant `count < 3` and one `run` test.
fn counter_model(next: &str) -> String {
    format!(
        "module fixture {{
  var count: int

  action init = count' = 0

  action step = count' = {next}

  val allInvariants = count < 3

  run ac_counts = init.then(step).expect(count == 1)
}}
"
    )
}

/// Runs the `quint` recipe in a fixture folder whose `quint/` folder has `model`, if any.
fn quint_gate(model: Option<&str>) -> Output {
    let fixture = TempDir::new().expect("a temporary folder");
    let models = fixture.path().join("quint");
    fs::create_dir(&models).expect("the model folder is made");
    if let Some(model) = model {
        fs::write(models.join("fixture.qnt"), model).expect("the model is written");
    }
    let _apalache = APALACHE.lock().expect("no test panics while it runs Quint");
    recipe_in(fixture.path(), &["quint"])
}

/// The exit code and the result lines of a `quint` output: test results, trace states and verdicts, without timings.
fn quint_results(output: &Output) -> (Option<i32>, Vec<String>) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<String> = stdout
        .lines()
        .filter(|line| line.starts_with('[') || line.contains("ac_"))
        .map(|line| {
            line.split_once(" (")
                .map_or(line, |(result, _)| result)
                .trim()
                .to_owned()
        })
        .collect();
    (output.status.code(), lines)
}

/// `quint` passes a fixture folder with no model.
#[test]
fn ac_0_12_1_quint_passes_no_model() {
    assert_passes(&quint_gate(None));
}

/// `quint` fails a model whose invariant a reachable state breaks, and prints the trace.
#[test]
fn ac_0_12_2_quint_fails_broken_invariant() {
    let output = quint_gate(Some(&counter_model("count + 1")));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success() && stdout.contains("[State 3] { count: 3 }"),
        "quint fails and prints the trace to count 3, its output is: {stdout}"
    );
}

/// `quint` passes a model whose invariant holds in every reachable state.
#[test]
fn ac_0_12_3_quint_passes_true_invariant() {
    assert_passes(&quint_gate(Some(&counter_model("(count + 1) % 3"))));
}

/// Two runs of `quint` on the same model give the same exit code and results.
#[test]
fn ac_0_12_4_quint_is_deterministic() {
    for next in ["count + 1", "(count + 1) % 3"] {
        let model = counter_model(next);
        let first = quint_results(&quint_gate(Some(&model)));
        assert!(!first.1.is_empty(), "quint prints results for {next}");
        assert_eq!(
            first,
            quint_results(&quint_gate(Some(&model))),
            "two runs with {next}"
        );
    }
}

/// `check` runs the Quint gate after the architecture gate, CI runs it, and `rust-test` installs the Quint CLI.
#[test]
fn ac_0_12_5_check_and_ci_run_quint_gate() {
    assert_check_and_ci_run_after("architecture", "quint");
    assert!(
        runs(&yaml(".github/workflows/ci.yml"), "rust-test").contains(&"just install-quint"),
        "rust-test runs just install-quint"
    );
}

/// CI runs `gpu-test` on the self-hosted GPU runner, but not on `main`, or for a docs-only or a fork pull request.
#[test]
fn ac_0_13_1_ci_runs_gpu_test_on_gpu_runner() {
    let ci = yaml(".github/workflows/ci.yml");
    let labels: serde_yaml::Value =
        serde_yaml::from_str("[self-hosted, linux, gpu]").expect("the expected labels are YAML");
    assert_eq!(
        ci["jobs"]["gpu-test"]["runs-on"], labels,
        "the runner labels"
    );
    assert!(
        runs(&ci, "gpu-test").contains(&"just gpu-test"),
        "gpu-test runs just gpu-test"
    );
    assert_eq!(
        ci["jobs"]["gpu-test"]["if"].as_str(),
        Some(
            "github.ref != 'refs/heads/main' && \
             needs.fixture-model.outputs.docs-only != 'true' && \
             (github.event_name != 'pull_request' || \
             github.event.pull_request.head.repo.full_name == github.repository)"
        ),
        "gpu-test skips main, docs-only and fork pull requests"
    );
}

/// Only the push to `main` has the ref `refs/heads/main`: the call from `release.yml` has the tag.
#[test]
fn ac_0_13_7_gpu_test_skips_only_push_to_main() {
    let ci = yaml(".github/workflows/ci.yml");
    let release = yaml(".github/workflows/release.yml");
    let main: serde_yaml::Value =
        serde_yaml::from_str("{branches: [main]}").expect("the expected push trigger is YAML");
    let tags: serde_yaml::Value =
        serde_yaml::from_str("{push: {tags: ['v*']}}").expect("the expected trigger is YAML");
    assert_eq!(ci["on"]["push"], main, "CI runs on push only for main");
    assert_eq!(release["on"], tags, "the release runs only on tags");
    assert_eq!(
        release["jobs"]["ci"]["uses"].as_str(),
        Some("./.github/workflows/ci.yml")
    );
    assert!(
        ci["jobs"]["gpu-test"]["if"]
            .as_str()
            .is_some_and(|condition| condition.starts_with("github.ref != 'refs/heads/main' && ")),
        "the first condition of gpu-test skips main: {:?}",
        ci["jobs"]["gpu-test"]["if"]
    );
}

/// The step that runs `just gpu-test` stops after 30 minutes, and the job `rust-test` after 40.
#[test]
fn ac_0_13_8_test_jobs_have_time_limits() {
    let ci = yaml(".github/workflows/ci.yml");
    let steps = ci["jobs"]["gpu-test"]["steps"]
        .as_sequence()
        .expect("the job exists");
    let test = steps
        .iter()
        .find(|step| step["run"].as_str() == Some("just gpu-test"));
    let limit = test.and_then(|step| step["timeout-minutes"].as_u64());
    assert_eq!(limit, Some(30), "the gpu-test step limit");
    let limit = ci["jobs"]["rust-test"]["timeout-minutes"].as_u64();
    assert_eq!(limit, Some(40), "the rust-test job limit");
}

/// `gpu-test` runs the ignored tests on CUDA, and `check` runs it only when `JARVIS_DEVICE=cuda` is set.
#[test]
fn ac_0_13_2_check_runs_gpu_test_on_cuda() {
    let justfile = justfile();
    let gpu_test = justfile["recipes"]["gpu-test"]["body"].to_string();
    for part in ["JARVIS_DEVICE=cuda", "-- --ignored"] {
        assert!(gpu_test.contains(part), "gpu-test has {part}: {gpu_test}");
    }
    let condition = serde_json::json!([
        "if",
        ["==", ["call", "env", "JARVIS_DEVICE", ""], "cuda"],
        "just gpu-test",
        ""
    ]);
    assert_check_has_line(&condition);
}

/// `gpu-test` passes a crate with no ignored tests.
#[test]
fn ac_0_13_3_gpu_test_passes_no_ignored_tests() {
    let fixture = fixture_crate(HALF_COVERED);
    assert_passes(&recipe_in(fixture.path(), &["--no-deps", "gpu-test"]));
}

/// The `gpu-test` job stops `jarvis` before the tests and always starts it again after them.
#[test]
fn ac_0_13_4_gpu_test_job_pauses_jarvis() {
    let ci = yaml(".github/workflows/ci.yml");
    let steps = ci["jobs"]["gpu-test"]["steps"]
        .as_sequence()
        .expect("the job exists");
    let position = |command: &str| {
        steps
            .iter()
            .position(|step| step["run"].as_str() == Some(command))
    };
    let order = [
        position("sudo systemctl stop jarvis"),
        position("just gpu-test"),
        position("sudo systemctl start jarvis"),
    ];
    assert!(
        matches!(order, [Some(stop), Some(test), Some(start)]
            if stop < test && test < start && steps[start]["if"].as_str() == Some("always()")),
        "gpu-test stops jarvis, runs the tests, then always starts jarvis: {order:?}"
    );
}

/// The step `changes` of the job `fixture-model`.
fn changes_step(ci: &serde_yaml::Value) -> &serde_yaml::Value {
    let steps = ci["jobs"]["fixture-model"]["steps"]
        .as_sequence()
        .expect("the job exists");
    steps
        .iter()
        .find(|step| step["id"].as_str() == Some("changes"))
        .expect("the job has the step changes")
}

/// Commits all files of `repository` with the message `message`.
fn commit_all(repository: &Path, message: &str) {
    assert_passes(&git(repository, &["add", "--all"]));
    assert_passes(&git(repository, &["commit", "--quiet", "-m", message]));
}

/// Runs `script` with `bash -e`, as a CI step does, in `folder`.
fn bash(folder: &Path, script: &str) -> Output {
    run(Command::new("bash")
        .args(["-e", "-c", script])
        .current_dir(folder))
}

/// The output of the step `changes` after a commit of the shell command `change` on a repository with `src/lib.rs`.
fn docs_only_output(change: &str) -> String {
    let repository = TempDir::new().expect("a temporary folder");
    let path = repository.path();
    assert_passes(&git(path, &["init", "--quiet"]));
    fs::create_dir(path.join("src")).expect("src is created");
    fs::write(path.join("src/lib.rs"), "pub fn one() -> u32 { 1 }\n").expect("lib.rs is written");
    commit_all(path, "Base");
    assert_passes(&bash(path, change));
    commit_all(path, "Change");
    let ci = yaml(".github/workflows/ci.yml");
    let script = changes_step(&ci)["run"]
        .as_str()
        .expect("the step runs a script");
    assert_passes(&bash(path, &format!("GITHUB_OUTPUT=.git/output\n{script}")));
    fs::read_to_string(path.join(".git/output")).expect("the step writes its output")
}

/// The step `changes` finds a commit that changes only documentation, also with the old path of a rename.
#[test]
fn ac_0_13_5_changes_step_finds_docs_only() {
    let docs = "mkdir -p docs/spec .github && touch docs/spec/phase-00.md README.md CLAUDE.md .github/pull_request_template.md";
    let cases = [
        (docs.to_owned(), "true"),
        (format!("{docs} src/main.rs"), "false"),
        (
            "mkdir docs && git mv src/lib.rs docs/lib.md".to_owned(),
            "false",
        ),
    ];
    for (change, docs_only) in cases {
        assert_eq!(
            docs_only_output(&change),
            format!("docs-only={docs_only}\n"),
            "after {change}"
        );
    }
}

/// `fixture-model` reads the base of the PR merge commit and gives `gpu-test` the output `docs-only` on PRs.
#[test]
fn ac_0_13_6_fixture_model_outputs_docs_only() {
    let ci = yaml(".github/workflows/ci.yml");
    let job = &ci["jobs"]["fixture-model"];
    assert_eq!(checkout(job)["with"]["fetch-depth"].as_u64(), Some(2));
    assert_eq!(
        changes_step(&ci)["if"].as_str(),
        Some("github.event_name == 'pull_request'"),
        "changes runs only on pull_request"
    );
    assert_eq!(
        job["outputs"]["docs-only"].as_str(),
        Some("${{ steps.changes.outputs.docs-only }}")
    );
}

/// `release.yml` runs on `v*` tags, calls CI first and builds each target on its runner.
#[test]
fn ac_0_14_1_release_builds_targets_after_ci() {
    let release = yaml(".github/workflows/release.yml");
    let expected: serde_yaml::Value =
        serde_yaml::from_str("{push: {tags: ['v*']}}").expect("the expected trigger is YAML");
    assert_eq!(release["on"], expected, "the triggers");
    let jobs = &release["jobs"];
    assert_eq!(
        jobs["ci"]["uses"].as_str(),
        Some("./.github/workflows/ci.yml")
    );
    assert_eq!(jobs["build"]["needs"].as_str(), Some("ci"));
    assert_eq!(
        jobs["build"]["runs-on"].as_str(),
        Some("${{ matrix.runner }}")
    );
    let targets: serde_yaml::Value = serde_yaml::from_str(
        "[{target: x86_64-unknown-linux-gnu, runner: ubuntu-latest}, \
         {target: x86_64-apple-darwin, runner: macos-15-intel}]",
    )
    .expect("the expected targets are YAML");
    assert_eq!(
        jobs["build"]["strategy"]["matrix"]["include"], targets,
        "the targets and their runners"
    );
}

/// Each build verifies its archive before the upload, and the release needs both builds.
#[test]
fn ac_0_14_2_release_verifies_archives() {
    let release = yaml(".github/workflows/release.yml");
    let steps = release["jobs"]["build"]["steps"]
        .as_sequence()
        .expect("the build job exists");
    let verify = steps.iter().position(|step| {
        step["run"]
            .as_str()
            .is_some_and(|run| run.contains("file jarvis") && run.contains("./jarvis"))
    });
    let upload = steps.iter().position(|step| {
        step["uses"]
            .as_str()
            .is_some_and(|uses| uses.starts_with("actions/upload-artifact@"))
    });
    assert!(
        matches!((verify, upload), (Some(verify), Some(upload)) if verify < upload),
        "the build verifies the archive before the upload: {verify:?}, {upload:?}"
    );
    assert_eq!(release["jobs"]["release"]["needs"].as_str(), Some("build"));
    assert!(
        runs(&release, "release")
            .iter()
            .any(|run| run.starts_with("gh release create")),
        "the release job runs gh release create"
    );
}

/// The `run` script of the step `id` of the job `job` of `release.yml`.
fn release_step(job: &str, id: &str) -> String {
    let release = yaml(".github/workflows/release.yml");
    let steps = release["jobs"][job]["steps"]
        .as_sequence()
        .expect("the job exists");
    let step = steps
        .iter()
        .find(|step| step["id"].as_str() == Some(id))
        .expect("the job has the step");
    step["run"]
        .as_str()
        .expect("the step runs a script")
        .to_owned()
}

/// The build checks the version before `cargo build`. The check passes only when the tag names both versions.
#[test]
fn ac_27_1_3_version_check_before_build() {
    let release = yaml(".github/workflows/release.yml");
    let build = runs(&release, "build");
    let check = release_step("build", "version");
    let position = |prefix: &str| build.iter().position(|run| run.starts_with(prefix));
    assert!(
        position(&check) < position("cargo build"),
        "the version check runs before the build: {build:?}"
    );
    assert!(version_check_passes(&check, "1.0.0"), "Cargo.toml 1.0.0");
    assert!(!version_check_passes(&check, "0.1.0"), "Cargo.toml 0.1.0");
}

/// True when the version check `check` passes for the tag `v1.0.0`, the add-on version 1.0.0 and the `Cargo.toml`
/// version `cargo`.
fn version_check_passes(check: &str, cargo: &str) -> bool {
    let folder = TempDir::new().expect("a temporary folder");
    fs::create_dir(folder.path().join("addon")).expect("addon is made");
    fs::write(folder.path().join("addon/config.yaml"), "version: 1.0.0\n").expect("a manifest");
    let manifest = format!("[package]\nversion = \"{cargo}\"\n");
    fs::write(folder.path().join("Cargo.toml"), manifest).expect("a manifest");
    let output = bash(folder.path(), &format!("GITHUB_REF_NAME=v1.0.0\n{check}"));
    output.status.success()
}

/// `gh release create` gets the notes with `--notes-file`.
#[test]
fn ac_27_1_3_release_gets_notes_file() {
    let release = yaml(".github/workflows/release.yml");
    assert!(
        runs(&release, "release").iter().any(
            |run| run.starts_with("gh release create") && run.contains("--notes-file notes.md")
        ),
        "the release job gives the notes file to gh release create"
    );
}

/// The notes step gives one line for each squash commit after the previous tag, without spec and release PRs.
#[test]
fn ac_27_1_3_notes_step_lists_squash_commits() {
    let repository = TempDir::new().expect("a temporary folder");
    let path = repository.path();
    assert_passes(&git(path, &["init", "--quiet"]));
    let commits = ["Base", "Spec: A", "27.1 B\n\nC.", "Release: 1.0.0"];
    for (index, message) in commits.iter().enumerate() {
        fs::write(path.join("file"), index.to_string()).expect("the file is written");
        commit_all(path, message);
        if index == 0 {
            assert_passes(&git(path, &["tag", "v0.1.0"]));
        }
    }
    assert_passes(&git(path, &["tag", "v1.0.0"]));
    assert_passes(&bash(path, &release_step("release", "notes")));
    let notes = fs::read_to_string(path.join("notes.md")).expect("the step writes the notes");
    assert_eq!(notes, "- **27.1 B**: C.\n");
}

/// `merge` runs `xtask merge` with the PR number.
#[test]
fn ac_0_16_4_merge_recipe_runs_xtask_merge() {
    let merge = justfile()["recipes"]["merge"]["body"].to_string();
    assert!(
        merge.contains("cargo run -p xtask -- merge "),
        "merge runs xtask merge: {merge}"
    );
}

/// `setup` writes `.git/hooks/pre-push`, which runs `xtask guard-push`.
#[test]
fn ac_0_17_2_setup_writes_pre_push_hook() {
    let justfile = justfile();
    let setup = dependencies(&justfile, "setup");
    assert!(
        setup.contains(&"pre-push-hook".to_owned()),
        "setup runs pre-push-hook, it runs {setup:?}"
    );
    let hook = justfile["recipes"]["pre-push-hook"]["body"].to_string();
    assert!(
        hook.contains("> .git/hooks/pre-push") && hook.contains("-p xtask -- guard-push"),
        "pre-push-hook writes a hook that runs xtask guard-push: {hook}"
    );
}

/// A repository with the branches `main` and `2.3-ha-requests` and the pre-push hook of `setup`.
fn repository_with_hook() -> TempDir {
    let repository = TempDir::new().expect("a temporary folder");
    for arguments in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["commit", "--quiet", "--allow-empty", "-m", "Initial"],
        &["branch", "2.3-ha-requests"],
    ] {
        assert_passes(&git(repository.path(), arguments));
    }
    assert_passes(&recipe_in(repository.path(), &["pre-push-hook"]));
    repository
}

/// A push of a branch and `main` through the hook fails, and the remote gets no `main`.
#[test]
fn ac_0_17_3_hook_refuses_push_to_main() {
    let remote = TempDir::new().expect("a temporary folder");
    assert_passes(&git(remote.path(), &["init", "--quiet", "--bare"]));
    let repository = repository_with_hook();
    let url = remote.path().to_str().expect("a UTF-8 path");
    let push = git(repository.path(), &["push", url, "2.3-ha-requests", "main"]);
    let stderr = String::from_utf8_lossy(&push.stderr);
    assert!(
        !push.status.success() && stderr.contains("A push to main is not permitted."),
        "the guard refuses the push: {stderr}"
    );
    let refs = git(remote.path(), &["for-each-ref", "--format=%(refname)"]);
    let refs = String::from_utf8_lossy(&refs.stdout);
    assert!(!refs.contains("refs/heads/main"), "the remote has {refs}");
}

/// A fixture function that returns one.
const ONE: &str = "one() -> u32 { 1 }";

/// A fixture function that adds two `u32` parameters.
const SUM: &str = "sum(a: u32, b: u32) -> u32 { a + b }";

/// A fixture crate with `function` and the Verus attribute `attribute`.
fn verus_function(attribute: &str, function: &str) -> String {
    format!("use vstd::prelude::*;\n\n#[{attribute}]\npub fn {function}\n")
}

/// A fixture domain file with a function and a trait default method without a Verus attribute.
const UNVERIFIED_DOMAIN: &str = "pub fn unverified() {}
#[verus_verify]
impl Unit { pub fn method() {} }
pub trait Increment { fn increment(x: u32) -> u32 { x + 1 } fn declared(); }
verus! { pub open spec fn double(x: int) -> int { 2 * x } }
#[cfg(test)]
mod tests { fn helper() {} }
";

/// A fixture domain file with four trusted items, one in `cfg_attr`, and a parameter named `external_value`.
const TRUSTED_DOMAIN: &str = "verus! {
    pub assume_specification[ core::cmp::max::<u32> ](a: u32, b: u32) -> u32;
    proof fn lemma() { admit(); }
    #[cfg_attr(all(), verifier::external_body)]
    fn hidden() {}
}
#[verus_verify(external_body)]
pub fn trusted() {}
#[verus_spec(requires external_value < 1000)]
pub fn bounded(external_value: u32) {}
";

/// The trusted code file of the domain.
const CONTRACTS: &str = "src/domain/contracts.rs";

/// A function without a Verus attribute, or a trusted item outside [`CONTRACTS`].
#[derive(Debug, PartialEq)]
struct Finding {
    /// The file of the item.
    file: PathBuf,
    /// The function name, or the token of the trusted item.
    item: String,
}

/// True when `attributes` has `#[verus_spec]` or `#[verus_verify]`.
fn verified(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("verus_spec") || attribute.path().is_ident("verus_verify")
    })
}

/// True for `#[cfg(test)]`.
fn is_cfg_test(attribute: &Attribute) -> bool {
    attribute.path().is_ident("cfg")
        && attribute
            .parse_args::<syn::Ident>()
            .is_ok_and(|argument| argument == "test")
}

/// Collects the functions without a Verus attribute on them or on their `impl` or trait block, outside test modules and `verus!` blocks.
#[derive(Default)]
struct Unverified(Vec<String>);

impl Unverified {
    /// Records `name` when `attributes` has no Verus attribute.
    fn check(&mut self, attributes: &[Attribute], name: &syn::Ident) {
        if !verified(attributes) {
            self.0.push(name.to_string());
        }
    }
}

impl Visit<'_> for Unverified {
    fn visit_item_mod(&mut self, module: &ItemMod) {
        if !module.attrs.iter().any(is_cfg_test) {
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_fn(&mut self, function: &ItemFn) {
        self.check(&function.attrs, &function.sig.ident);
    }

    fn visit_item_impl(&mut self, block: &ItemImpl) {
        if !verified(&block.attrs) {
            visit::visit_item_impl(self, block);
        }
    }

    fn visit_impl_item_fn(&mut self, method: &ImplItemFn) {
        self.check(&method.attrs, &method.sig.ident);
    }

    fn visit_item_trait(&mut self, block: &ItemTrait) {
        if !verified(&block.attrs) {
            visit::visit_item_trait(self, block);
        }
    }

    fn visit_trait_item_fn(&mut self, method: &TraitItemFn) {
        if method.default.is_some() {
            self.check(&method.attrs, &method.sig.ident);
        }
    }
}

/// The inside of the attribute `#[...]` or `#![...]` at `cursor`, and the cursor after it.
fn attribute(cursor: Cursor<'_>) -> Option<(Cursor<'_>, Cursor<'_>)> {
    let (_, next) = cursor.punct().filter(|(hash, _)| hash.as_char() == '#')?;
    let next = next
        .punct()
        .filter(|(bang, _)| bang.as_char() == '!')
        .map_or(next, |(_, after)| after);
    let (inside, _, _, after) = next.any_group()?;
    Some((inside, after))
}

/// The names of `meta` that start with `external`: its own name, or one in the arguments of `verus_verify` or `cfg_attr`.
fn external_names(meta: &Meta) -> Vec<String> {
    let own = meta
        .path()
        .segments
        .last()
        .map(|last| last.ident.to_string());
    let mut names = Vec::new();
    names.extend(own.filter(|name| name.starts_with("external")));
    if let Meta::List(list) = meta
        && (list.path.is_ident("verus_verify") || list.path.is_ident("cfg_attr"))
    {
        let arguments = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated);
        names.extend(arguments.iter().flatten().flat_map(external_names));
    }
    names
}

/// Adds the trusted items of the tokens from `cursor` to `found`, also inside groups and `verus!` blocks.
fn add_trusted(mut cursor: Cursor<'_>, found: &mut Vec<String>) {
    while let Some((_, mut next)) = cursor.token_tree() {
        if let Some((inside, after)) = attribute(cursor) {
            let meta = syn::parse2::<Meta>(inside.token_stream());
            found.extend(meta.iter().flat_map(external_names));
            add_trusted(inside, found);
            next = after;
        } else if let Some((inside, ..)) = cursor.any_group() {
            add_trusted(inside, found);
        } else if let Some((ident, after)) = cursor.ident() {
            let name = ident.to_string();
            let call = after.any_group().is_some() && matches!(name.as_str(), "assume" | "admit");
            if call || name == "assume_specification" {
                found.push(name);
            }
        }
        cursor = next;
    }
}

/// The functions without a Verus attribute and the trusted items outside [`CONTRACTS`] of `files`.
fn verus_findings(files: &[PathBuf]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for file in files {
        let source = fs::read_to_string(file).expect("the file exists");
        let mut unverified = Unverified::default();
        unverified.visit_file(&syn::parse_file(&source).expect("the file is Rust"));
        let mut items = unverified.0;
        if !file.ends_with(CONTRACTS) {
            let tokens = TokenBuffer::new2(source.parse().expect("the file is Rust tokens"));
            add_trusted(tokens.begin(), &mut items);
        }
        findings.extend(items.into_iter().map(|item| Finding {
            file: file.clone(),
            item,
        }));
    }
    findings
}

/// The findings of `items` in `file`.
fn findings(file: &Path, items: &[&str]) -> Vec<Finding> {
    let finding = |item: &&str| Finding {
        file: file.to_owned(),
        item: (*item).to_owned(),
    };
    items.iter().map(finding).collect()
}

/// Writes `source` as `path` in a fixture folder and returns the folder and the file.
fn domain_file(path: &str, source: &str) -> (TempDir, PathBuf) {
    let folder = TempDir::new().expect("a temporary folder");
    let file = folder.path().join(path);
    fs::create_dir_all(file.parent().expect("the path has a folder")).expect("the folder is made");
    fs::write(&file, source).expect("the source is written");
    (folder, file)
}

/// Holds the gate tests that run `verus` one at a time: each cleans the fixture crate of the shared target folder first.
static VERUS: Mutex<()> = Mutex::new(());

/// Runs the `verus` recipe on a fixture crate `jarvis` with `source`. The fixtures share one target folder, so `vstd` is verified once.
fn verus_gate(source: &str) -> Output {
    let workspace: toml::Table = read("Cargo.toml").parse().expect("Cargo.toml is TOML");
    let vstd = &workspace["dependencies"]["vstd"];
    let (fixture, _) = domain_file("src/lib.rs", source);
    let manifest = format!(
        "[package]\nname = \"jarvis\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nvstd = {vstd}\n\n[package.metadata.verus]\nverify = true\n"
    );
    fs::write(fixture.path().join("Cargo.toml"), manifest).expect("the manifest is written");
    fs::create_dir(fixture.path().join(".cargo")).expect("the config folder is made");
    let target = root().join("target/verus-fixtures");
    let config = format!("[build]\ntarget-dir = {target:?}\n");
    fs::write(fixture.path().join(".cargo/config.toml"), config).expect("the config is written");
    let _verus = VERUS.lock().expect("no test panics while it runs Verus");
    // Cargo reuses a passing build of the same source, which then prints no results.
    assert_passes(&run(Command::new("cargo")
        .args(["clean", "--quiet", "-p", "jarvis"])
        .current_dir(fixture.path())));
    recipe_in(fixture.path(), &["verus"])
}

/// The exit code and the result lines of a `verus` output: the errors and their places, and the counts of the fixture crate.
fn verus_results(output: &Output) -> (Option<i32>, Vec<String>) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("error") || line.starts_with("-->"))
        .map(str::to_owned)
        .collect();
    // Verus prints the counts of `vstd` before the counts of the fixture crate.
    let stdout = String::from_utf8_lossy(&output.stdout);
    lines.extend(stdout.lines().last().map(str::to_owned));
    (output.status.code(), lines)
}

/// `cargo verus verify` fails an `ensures` clause that does not hold and names the function.
#[test]
fn ac_0_18_1_verus_fails_broken_ensures() {
    let broken = verus_function("verus_spec(result => ensures result == 2)", ONE);
    assert_fails_with(&verus_gate(&broken), "fn one");
    let holds = verus_function("verus_spec(result => ensures result == 1)", ONE);
    assert_passes(&verus_gate(&holds));
}

/// `cargo verus verify` fails a sum that can overflow and passes it with a `requires` clause.
#[test]
fn ac_0_18_2_verus_fails_overflow() {
    assert_fails_with(&verus_gate(&verus_function("verus_verify", SUM)), "fn sum");
    let bounded = verus_function("verus_spec(requires a < 1000, b < 1000)", SUM);
    assert_passes(&verus_gate(&bounded));
}

/// Two runs of `verus` on the same code give the same exit code and results.
#[test]
fn ac_0_18_3_verus_is_deterministic() {
    for ensured in [2, 1] {
        let attribute = format!("verus_spec(result => ensures result == {ensured})");
        let source = verus_function(&attribute, ONE);
        let first = verus_results(&verus_gate(&source));
        assert!(!first.1.is_empty(), "verus prints results for {source}");
        assert_eq!(first, verus_results(&verus_gate(&source)), "{source}");
    }
}

/// `verus_findings` gives only the functions without a Verus attribute.
#[test]
fn ac_0_18_4_findings_unverified_function() {
    let (_folder, file) = domain_file("src/domain/fixture.rs", UNVERIFIED_DOMAIN);
    let expected = findings(&file, &["unverified", "increment"]);
    assert_eq!(verus_findings(&[file]), expected);
}

/// `verus_findings` gives each trusted item outside `src/domain/contracts.rs` and none inside it.
#[test]
fn ac_0_18_5_findings_trusted_items() {
    let (_folder, file) = domain_file("src/domain/fixture.rs", TRUSTED_DOMAIN);
    let expected = findings(
        &file,
        &[
            "assume_specification",
            "admit",
            "external_body",
            "external_body",
        ],
    );
    assert_eq!(verus_findings(&[file]), expected);
    let (_folder, contracts) = domain_file(CONTRACTS, TRUSTED_DOMAIN);
    assert_eq!(verus_findings(&[contracts]), []);
}

/// The tracked files of `src/domain/`, also in subfolders, have no function without a Verus attribute and no trusted item outside `src/domain/contracts.rs`.
#[test]
fn ac_0_18_6_domain_has_no_findings() {
    let tracked = stdout_in_root("git", &["ls-files", "src/domain"]);
    let files: Vec<PathBuf> = tracked
        .lines()
        .map(|path| root().join(path))
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .collect();
    assert!(!files.is_empty(), "the domain has files");
    assert_eq!(verus_findings(&files), []);
}

/// The toolchain of the installed Verus release is the channel of `rust-toolchain.toml`.
#[test]
fn ac_0_18_7_verus_toolchain_is_channel() {
    let justfile = justfile();
    let version = justfile["assignments"]["verus_version"]["value"].as_str();
    let home = env::var("HOME").expect("HOME is set");
    let verus = format!("{home}/.verus/{}/verus", version.expect("a Verus version"));
    let output = run(Command::new(verus).arg("--version"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let toolchain = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("Toolchain: "))
        .and_then(|toolchain| toolchain.split_once('-'))
        .map(|(version, _)| version);
    let channels: toml::Table = read("rust-toolchain.toml").parse().expect("TOML");
    let channel = channels["toolchain"]["channel"].as_str();
    assert_eq!(toolchain, channel, "{stdout}");
}

/// `check` runs `verus` after `quint`, `verus` runs `cargo verus verify -p jarvis`, CI installs Verus, and the PR template has its box.
#[test]
fn ac_0_18_8_check_and_ci_run_verus_gate() {
    assert_check_and_ci_run_after("quint", "verus");
    let verus = justfile()["recipes"]["verus"]["body"].to_string();
    assert!(verus.contains("cargo verus verify -p jarvis"), "{verus}");
    let ci = yaml(".github/workflows/ci.yml");
    for job in ["verus", "rust-test"] {
        assert!(runs(&ci, job).contains(&"just install-verus"), "{job}");
    }
    let template = read(".github/pull_request_template.md");
    assert!(template.contains("\n- [ ] `verus`\n"), "{template}");
}

/// The CI job `bench` runs `just bench` on `ubuntu-latest`, and `check` runs `bench` only on Linux.
#[test]
fn ac_2_8c_2_bench_runs_on_linux() {
    let ci = yaml(".github/workflows/ci.yml");
    assert_eq!(
        ci["jobs"]["bench"]["runs-on"].as_str(),
        Some("ubuntu-latest"),
        "the bench runner"
    );
    assert!(
        runs(&ci, "bench").contains(&"just bench"),
        "bench runs just bench"
    );
    let condition = serde_json::json!(["if", ["==", ["call", "os"], "linux"], "just bench", ""]);
    assert_check_has_line(&condition);
}

/// The first lines of a Python fixture: the copyright notice that `CPY001` requires and the module docstring.
const PYTHON_HEADER: &str = "# Copyright 2026 Louis Lang\n\"\"\"Fixture.\"\"\"\n\n\n";

/// A Python fixture function without type annotations.
const UNANNOTATED: &str = r#"def double(value):
    """Double `value`."""
    return value * 2
"#;

/// A Python fixture function that returns a type other than its annotation.
const WRONG_RETURN_TYPE: &str = r#"def double(value: int) -> str:
    """Double `value`."""
    return value * 2
"#;

/// A Python fixture with a private function without a docstring, which `ruff` does not report.
const UNDOCUMENTED_PRIVATE: &str = r#"def double(value: int) -> int:
    """Double `value`."""
    return _twice(value)


def _twice(value: int) -> int:
    return value * 2


__all__ = ["double"]
"#;

/// A Python fixture function that is not used.
const UNUSED_PYTHON_FUNCTION: &str = r#"def unused() -> int:
    """Return one."""
    return 1
"#;

/// Runs the `python` recipe on a copy of `train/pyproject.toml` and a fixture module with `body`.
fn python_gate(body: &str) -> Output {
    let folder = TempDir::new().expect("a temporary folder");
    let train = folder.path().join("train");
    fs::create_dir(&train).expect("the train folder is made");
    fs::copy(
        root().join("train/pyproject.toml"),
        train.join("pyproject.toml"),
    )
    .expect("pyproject.toml is copied");
    fs::write(train.join("fixture.py"), format!("{PYTHON_HEADER}{body}"))
        .expect("the fixture is written");
    recipe_in(folder.path(), &["python"])
}

/// Checks that `output` is a failure whose tool output has `text`.
fn assert_python_fails_with(output: &Output, text: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success() && stdout.contains(text),
        "python fails with {text}, its output is: {stdout}"
    );
}

/// A Python fixture with four functions. Each is above one limit of `xtask complexity`.
fn python_metrics_fixture() -> String {
    let numbers: Vec<String> = (1..=48)
        .map(|number| format!("        {number},\n"))
        .collect();
    let branches: Vec<String> = (1..=10)
        .map(|branch| format!("    if value == {branch}:\n        return {branch}\n"))
        .collect();
    let products: Vec<String> = (1..=40)
        .map(|factor| format!("    total = total * {factor} + {factor}\n"))
        .collect();
    let sums = "    total = total + total\n".repeat(15);
    format!(
        "def long() -> list[int]:\n    return [\n{}    ]\n\n\
         def branchy(value: int) -> int:\n{}    return 0\n\n\
         def voluminous(total: int) -> int:\n{}    return total\n\n\
         def difficult(total: int) -> int:\n{sums}    return total\n",
        numbers.concat(),
        branches.concat(),
        products.concat(),
    )
}

/// `just python` passes on `train/`, `check` runs `python` after `quint`, and CI runs it.
#[test]
fn ac_3_5_3_python_passes() {
    assert_passes(&recipe_in(root(), &["python"]));
    assert_check_and_ci_run_after("quint", "python");
}

/// `ruff check` fails a function without type annotations, and `mypy` fails a wrong return type.
#[test]
fn ac_3_5_4_python_fails_missing_and_wrong_types() {
    assert_python_fails_with(&python_gate(UNANNOTATED), "ANN001");
    assert_python_fails_with(&python_gate(WRONG_RETURN_TYPE), "[return-value]");
}

/// `interrogate` fails a private function without a docstring.
#[test]
fn ac_3_5_5_interrogate_fails_missing_docstring() {
    assert_python_fails_with(&python_gate(UNDOCUMENTED_PRIVATE), "RESULT: FAILED");
}

/// `vulture` fails a function that is not used and names it.
#[test]
fn ac_3_5_6_vulture_fails_unused_function() {
    assert_python_fails_with(
        &python_gate(UNUSED_PYTHON_FUNCTION),
        "unused function 'unused'",
    );
}

/// `xtask complexity` fails each Python function above a limit and names it with the metric.
#[test]
fn ac_3_5_7_complexity_fails_python_functions() {
    let fixture = fixture_file("metrics.py", &python_metrics_fixture());
    let output = complexity_gate(&fixture.path().join("metrics.py"));
    let report = String::from_utf8_lossy(&output.stdout);
    let named: Vec<(&str, &str)> = report
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().skip(1);
            Some((words.next()?, words.next()?))
        })
        .collect();
    assert_eq!(output.status.code(), Some(1), "the exit code: {report}");
    assert_eq!(
        named,
        [
            ("long", "loc.ploc"),
            ("branchy", "cyclomatic.sum"),
            ("voluminous", "halstead.volume"),
            ("difficult", "halstead.difficulty"),
        ]
    );
}

/// The `complexity` and `duplication` recipes run on `train`.
#[test]
fn ac_3_5_8_complexity_and_duplication_run_on_train() {
    let justfile = justfile();
    for recipe in ["complexity", "duplication"] {
        let body = justfile["recipes"][recipe]["body"].to_string();
        assert!(body.contains("src xtask train"), "{recipe}: {body}");
    }
}

/// The folder of the fixture model.
const FIXTURE_FOLDER: &str = "models/system-one/fixture";

/// The stamp file of the fixture model: the hash of the inputs of its last training.
const STAMP: &str = "models/system-one/fixture/inputs.sha256";

/// The files of the fixture model that `train.py` writes.
const MODEL_FILES: [&str; 3] = ["model.onnx", "tokenizer.json", "labels.json"];

/// Makes a Git repository with a training set file, the model files and the tracked files `train/train.py`, `src/lib.rs` and `justfile`.
fn fixture_repository() -> TempDir {
    let repository = TempDir::new().expect("a temporary folder");
    let models = MODEL_FILES.map(|file| format!("{FIXTURE_FOLDER}/{file}"));
    let inputs = [
        "target/fixture/train.json",
        "train/train.py",
        "src/lib.rs",
        "justfile",
    ];
    for file in models.iter().map(String::as_str).chain(inputs) {
        let path = repository.path().join(file);
        fs::create_dir_all(path.parent().expect("the file is in a folder"))
            .expect("the folder is made");
        fs::write(path, file).expect("the file is written");
    }
    assert_passes(&git(repository.path(), &["init", "--quiet"]));
    assert_passes(&git(
        repository.path(),
        &["add", "train", "src", "justfile"],
    ));
    repository
}

/// Runs `just fixture-stale` with `STAMP` in `repository` and returns its exit code and the hash that it prints.
fn fixture_stale(repository: &Path) -> (Option<i32>, String) {
    let output = recipe_in(repository, &["fixture-stale", STAMP]);
    let hash = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.code(), hash)
}

/// Writes the hash of the inputs of `repository` to its stamp file and returns the hash.
fn write_stamp(repository: &Path) -> String {
    let (_, hash) = fixture_stale(repository);
    fs::write(repository.join(STAMP), format!("{hash}\n")).expect("the stamp is written");
    hash
}

/// Whether the CI step `step` restores the fixture model with the hash of the training set as the key.
fn restores_fixture_model(step: &serde_yaml::Value) -> bool {
    let key = step["with"]["key"].as_str().unwrap_or_default();
    step["with"]["path"].as_str() == Some(FIXTURE_FOLDER)
        && key.contains("hashFiles('target/fixture/train.json'")
}

/// The fixture model folder has the three model files and the stamp after `just fixture-model`.
#[test]
fn ac_3_9_1_fixture_model_writes_model_files() {
    let folder = root().join(FIXTURE_FOLDER);
    for file in [MODEL_FILES.as_slice(), &["inputs.sha256"]].concat() {
        assert!(folder.join(file).is_file(), "{file} is in {FIXTURE_FOLDER}");
    }
}

/// A second `just fixture-model` without changes keeps the bytes and the modification time of `model.onnx`.
#[test]
fn ac_3_9_2_second_run_keeps_model() {
    let model = root().join(FIXTURE_FOLDER).join("model.onnx");
    let state = || {
        let modified = fs::metadata(&model).and_then(|metadata| metadata.modified());
        let bytes = fs::read(&model).expect("the model is read");
        (bytes, modified.expect("the model has a modification time"))
    };
    let before = state();
    assert_passes(&recipe_in(root(), &["fixture-model"]));
    assert!(
        state() == before,
        "model.onnx keeps its bytes and modification time"
    );
}

/// `fixture-stale` exits with code 0 for a stamp that differs from the hash of the inputs and with code 1 for the matching stamp.
#[test]
fn ac_3_9_3_stamp_decides_staleness() {
    let repository = fixture_repository();
    fs::write(repository.path().join(STAMP), "0\n").expect("the stamp is written");
    let (code, _) = fixture_stale(repository.path());
    assert_eq!(code, Some(0), "a different stamp is stale");
    let hash = write_stamp(repository.path());
    assert_eq!(fixture_stale(repository.path()), (Some(1), hash));
    fs::write(repository.path().join("target/fixture/train.json"), "{}")
        .expect("the training set is written");
    let (code, _) = fixture_stale(repository.path());
    assert_eq!(code, Some(0), "a new training set is stale");
}

/// `fixture-stale` exits with code 0 when `model.onnx` is missing, and an untracked file in `train/` keeps the hash.
#[test]
fn ac_3_9_4_missing_model_is_stale_and_untracked_file_keeps_hash() {
    let repository = fixture_repository();
    let hash = write_stamp(repository.path());
    let model = repository.path().join(FIXTURE_FOLDER).join("model.onnx");
    fs::remove_file(model).expect("the model is removed");
    assert_eq!(fixture_stale(repository.path()), (Some(0), hash.clone()));
    fs::write(repository.path().join("train/cache.pyc"), "cache").expect("the cache is written");
    assert_eq!(fixture_stale(repository.path()), (Some(0), hash));
}

/// The CI job `rust-test` installs `./train`, runs `jarvis dataset`, restores the fixture model with the hash of the training set as the key and runs `just fixture-model` before `just cov`.
#[test]
fn ac_3_9_5_ci_restores_fixture_model() {
    let install = justfile()["recipes"]["install-python"]["body"].to_string();
    assert!(install.contains("./train"), "{install}");
    let ci = yaml(".github/workflows/ci.yml");
    let steps = ci["jobs"]["rust-test"]["steps"]
        .as_sequence()
        .expect("the job exists");
    let position = |text: &str| {
        let runs =
            |step: &serde_yaml::Value| step["run"].as_str().is_some_and(|run| run.contains(text));
        steps.iter().position(runs)
    };
    let positions = [
        position("just install-python"),
        position("dataset jarvis.toml target/fixture/train.json"),
        steps.iter().position(restores_fixture_model),
        position("just fixture-model"),
        position("just cov"),
    ];
    assert!(
        positions.iter().all(Option::is_some) && positions.is_sorted(),
        "the step positions: {positions:?}"
    );
}

/// `fixture-stale` exits with code 1 when only `src/lib.rs` changes.
#[test]
fn ac_3_9_6_source_change_keeps_model() {
    let repository = fixture_repository();
    let hash = write_stamp(repository.path());
    fs::write(repository.path().join("src/lib.rs"), "changed").expect("the source is written");
    assert_eq!(fixture_stale(repository.path()), (Some(1), hash));
}

/// `fixture-stale` exits with code 0 when only `justfile` changes, and each CI cache key of the fixture model hashes `justfile`.
#[test]
fn ac_3_9_7_justfile_change_trains_again() {
    let repository = fixture_repository();
    write_stamp(repository.path());
    fs::write(repository.path().join("justfile"), "changed").expect("the justfile is written");
    let (code, _) = fixture_stale(repository.path());
    assert_eq!(code, Some(0), "a new justfile is stale");
    let ci = yaml(".github/workflows/ci.yml");
    let keys: Vec<&str> = steps(&ci)
        .into_iter()
        .filter(|step| step["with"]["path"].as_str() == Some(FIXTURE_FOLDER))
        .filter_map(|step| step["with"]["key"].as_str())
        .collect();
    assert!(
        !keys.is_empty() && keys.iter().all(|key| key.contains("'justfile'")),
        "the fixture model cache keys: {keys:?}"
    );
}

/// `release.yml` has only the jobs `ci`, `build` and `release`.
#[test]
fn ac_26_11_1_release_jobs_are_ci_build_release() {
    let release = yaml(".github/workflows/release.yml");
    let jobs: Vec<&str> = release["jobs"]
        .as_mapping()
        .expect("the jobs exist")
        .keys()
        .filter_map(serde_yaml::Value::as_str)
        .collect();
    assert_eq!(jobs, ["ci", "build", "release"], "the release jobs");
}

/// The value of the `justfile` variable `name`.
fn evaluate(name: &str) -> String {
    stdout_in_root("just", &["--evaluate", name])
}

/// Checks that `models` fetches the archive or file of the `justfile` variable `sums`, that its folder or file exists in `models/` and that each file of `sums` has its SHA-256.
fn assert_fetched(sums: &str) {
    let dependencies = justfile()["recipes"]["models"]["dependencies"].to_string();
    let argument = format!("[\"variable\",\"{sums}\"]");
    assert!(
        dependencies.contains(&argument),
        "models fetches {sums}: {dependencies}"
    );
    let sums = evaluate(sums);
    let archive = sums
        .split_whitespace()
        .nth(1)
        .expect("the first line names the archive");
    let folder = root()
        .join("models")
        .join(archive.trim_end_matches(".tar.bz2"));
    assert!(folder.exists(), "{} exists", folder.display());
    let file = fixture_file("models.sha256", &sums);
    assert_passes(&run(Command::new("shasum")
        .args(["-a", "256", "--check"])
        .arg(file.path().join("models.sha256"))
        .current_dir(root().join("models"))));
}

/// After `just models`, the library folder exists and each file of `cpu_sums` has its SHA-256, `check` runs `models` before `fixture-model`, and `rust-test` runs `models` before `cov`.
#[test]
fn ac_6_1_1_models_writes_library_folder() {
    let folder = evaluate("cpu_libraries");
    assert!(Path::new(&folder).is_dir(), "{folder} exists");
    assert_fetched("cpu_sums");
    assert_check_runs_after("models", "fixture-model");
    let ci = yaml(".github/workflows/ci.yml");
    let runs = runs(&ci, "rust-test");
    let position = |command: &str| runs.iter().position(|run| *run == command);
    assert!(
        matches!((position("just models"), position("just cov")), (Some(models), Some(cov)) if models < cov),
        "rust-test runs just models before just cov: {runs:?}"
    );
}

/// The verification step of the Linux build checks `libonnxruntime`, the CUDA provider and `ldd` with `LD_LIBRARY_PATH` set to the extracted folder.
#[test]
fn ac_6_1_4_linux_archive_has_cuda_libraries() {
    let release = yaml(".github/workflows/release.yml");
    let verify = runs(&release, "build")
        .into_iter()
        .find(|run| run.contains("./jarvis"))
        .expect("a step verifies the archive");
    let (_, linux) = verify
        .split_once("if [ \"$RUNNER_OS\" = Linux ]; then")
        .expect("the step has a Linux branch");
    let (linux, _) = linux.split_once("else").expect("the Linux branch ends");
    let parts = [
        "LD_LIBRARY_PATH=\"$PWD\"",
        "test -f libonnxruntime.so",
        "test -f libonnxruntime_providers_cuda.so",
        "libraries=$(ldd ./jarvis)",
        "if grep 'not found' <<< \"$libraries\"; then exit 1; fi",
    ];
    let positions: Vec<Option<usize>> = parts.iter().map(|part| linux.find(part)).collect();
    assert!(
        positions.iter().all(Option::is_some) && positions.is_sorted(),
        "the Linux branch has {parts:?} in order: {linux}"
    );
}

/// After `just models`, the STT and TTS model folders exist and each file of their sums has its SHA-256.
#[test]
fn ac_6_2_1_models_writes_stt_and_tts_folders() {
    assert_fetched("nemotron_sums");
    assert_fetched("supertonic_sums");
}

/// After `just models`, the fp32 vector estimator and vocoder are in the Supertonic-3 folder with their SHA-256.
#[test]
fn ac_9_3_1_models_writes_fp32_tts_files() {
    assert_fetched("vector_estimator_sums");
    assert_fetched("vocoder_sums");
}

/// After `just models`, the int8 second-pass folder exists and each file of `parakeet_sums` has its SHA-256.
#[test]
fn ac_18_17_1_models_writes_second_pass_folder() {
    assert_fetched("parakeet_sums");
}

/// After `just models`, the speaker model and the test voice folder exist and each file of their sums has its SHA-256.
#[test]
fn ac_15_3_1_models_writes_speaker_model_and_test_voice() {
    assert_fetched("speaker_sums");
    assert_fetched("test_voice_sums");
}

/// `repository.yaml` names the add-on repository and gives its URL.
#[test]
fn ac_12_9g_1_repository_names_addon_repository() {
    let repository = yaml("repository.yaml");
    assert!(repository["name"].is_string(), "a name: {repository:?}");
    assert_eq!(
        repository["url"].as_str(),
        Some("https://github.com/louislang/ha-jarvis")
    );
}

/// `addon/config.yaml` configures ingress, the panel, the architectures, the version and the options.
#[test]
fn ac_12_9g_2_config_has_ingress_and_options() {
    let config = yaml("addon/config.yaml");
    let expected: serde_yaml::Value = serde_yaml::from_str(
        "{slug: jarvis, ingress: true, ingress_port: 8099, init: false, arch: [amd64, aarch64], schema: {url: url, token: password}}",
    )
    .expect("the expected fields are YAML");
    let expected = expected.as_mapping().expect("a mapping");
    for (key, value) in expected {
        assert_eq!(&config[key], value, "{key:?} in {config:?}");
    }
    for key in ["panel_title", "panel_icon"] {
        assert!(config[key].is_string(), "{key} in {config:?}");
    }
    let version = config["version"].as_str().expect("a version");
    let parts: Vec<&str> = version.split('.').collect();
    assert!(
        parts.len() == 3 && parts.iter().all(|part| part.parse::<u32>().is_ok()),
        "the version {version} is x.y.z"
    );
    let options = config["options"].as_mapping().expect("options");
    for key in ["url", "token"] {
        assert!(options.contains_key(key), "the option {key} in {options:?}");
    }
}

/// `addon/build.yaml` names a fixed HA base image for each architecture.
#[test]
fn ac_12_9g_3_build_has_fixed_base_images() {
    let build = yaml("addon/build.yaml");
    for arch in ["amd64", "aarch64"] {
        let image = build["build_from"][arch].as_str().expect("a base image");
        let tag = image
            .strip_prefix(&format!("ghcr.io/home-assistant/{arch}-base:"))
            .expect("the HA base image of the architecture");
        assert!(
            tag.starts_with(|first: char| first.is_ascii_digit()),
            "the tag of {image} is a version"
        );
    }
}

/// `addon/nginx.conf` listens on the ingress port, accepts only the ingress gateway and proxies with the token.
#[test]
fn ac_12_9g_4_nginx_proxies_ingress_with_token() {
    let nginx = read("addon/nginx.conf");
    let port = yaml("addon/config.yaml")["ingress_port"]
        .as_u64()
        .expect("an ingress port");
    for line in [
        format!("listen {port};"),
        "proxy_pass @URL@;".to_owned(),
        "proxy_set_header Authorization \"Bearer @TOKEN@\";".to_owned(),
        "error_page 502 503 504 /down.html;".to_owned(),
    ] {
        assert!(nginx.contains(&line), "{line} in {nginx}");
    }
    let allow = nginx.find("allow 172.30.32.2;").expect("allow the gateway");
    let deny = nginx.find("deny all;").expect("deny the rest");
    assert!(allow < deny, "allow before deny: {nginx}");
}

/// The source and destination of each `COPY` line of `addon/Dockerfile`.
fn copies(dockerfile: &str) -> Vec<(&str, &str)> {
    dockerfile
        .lines()
        .filter_map(|line| line.strip_prefix("COPY "))
        .filter_map(|line| line.split_once(' '))
        .collect()
}

/// `addon/run.sh` fills in the options and starts nginx, and `addon/Dockerfile` puts the files where they are read.
#[test]
fn ac_12_9g_5_run_script_and_dockerfile_match() {
    let script = read("addon/run.sh");
    let lines: Vec<&str> = script.lines().collect();
    assert!(lines.len() <= 10, "at most 10 lines: {script}");
    for part in [
        "bashio::config 'url'",
        "bashio::config 'token'",
        "@URL@",
        "@TOKEN@",
    ] {
        assert!(script.contains(part), "{part} in {script}");
    }
    let last = lines.last().expect("the script has lines");
    assert!(
        last.starts_with("exec nginx"),
        "ends with exec nginx: {script}"
    );
    let dockerfile = read("addon/Dockerfile");
    let copies = copies(&dockerfile);
    let nginx = read("addon/nginx.conf");
    for (source, destination) in [
        ("nginx.conf", "/etc/nginx/nginx.conf"),
        ("down.html", "/www/down.html"),
        ("run.sh", "/run.sh"),
    ] {
        assert!(
            copies.contains(&(source, destination)),
            "{source} to {destination}: {copies:?}"
        );
    }
    assert!(
        script.contains("/etc/nginx/nginx.conf"),
        "run.sh edits the copied configuration: {script}"
    );
    assert!(
        nginx.contains("root /www;"),
        "nginx.conf serves the copied down page: {nginx}"
    );
    assert!(
        dockerfile.contains("CMD [\"/run.sh\"]"),
        "the image runs the copied script: {dockerfile}"
    );
}

/// `addon/down.html` is a static page that refreshes itself and loads nothing else.
#[test]
fn ac_12_9g_6_down_page_is_static() {
    let page = read("addon/down.html");
    for part in ["Jarvis is down", "<meta http-equiv=\"refresh\""] {
        assert!(page.contains(part), "{part} in {page}");
    }
    assert!(!page.contains("<script"), "no script: {page}");
    let values: Vec<&str> = page.split("=\"").skip(1).collect();
    let absolute: Vec<&&str> = values
        .iter()
        .filter(|value| {
            ["/", "http:", "https:"]
                .iter()
                .any(|start| value.starts_with(start))
        })
        .collect();
    assert!(absolute.is_empty(), "no absolute URL: {absolute:?}");
}

/// The texts of the data of the house of the developer.
const HOUSE_DATA: [&str; 6] = [
    "plex.local",
    "192.168.",
    "media_player.living_room",
    "person.louis",
    "carson_",
    "Lady Lang",
];

/// Each text of [`HOUSE_DATA`] that `text` has.
fn house_data(text: &str) -> Vec<&'static str> {
    HOUSE_DATA
        .into_iter()
        .filter(|data| text.contains(data))
        .collect()
}

/// The shipped defaults, the catalog, the pools and the add-on hold no data of the house of the developer.
#[test]
fn ac_27_3_1_shipped_files_hold_no_house_data() {
    let mut files = ["jarvis.toml", "intents.toml", "responses.toml"]
        .map(PathBuf::from)
        .to_vec();
    let addon = fs::read_dir(root().join("addon")).expect("addon is a folder");
    files.extend(addon.map(|entry| entry.expect("an entry").path()));
    for file in &files {
        let text = fs::read_to_string(root().join(file)).expect("the file is text");
        let found = house_data(&text);
        assert!(found.is_empty(), "{} has {found:?}", file.display());
    }
    let copy = format!(
        "{}\n[plugins.plex]\nurl = \"http://plex.local:32400\"\n",
        read("jarvis.toml")
    );
    assert_eq!(house_data(&copy), ["plex.local"]);
}
