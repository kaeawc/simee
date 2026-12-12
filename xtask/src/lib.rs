//! The pre-push checks as one program: `cargo xtask check` does what `scripts/check.sh` does,
//! with the same step names, in the same order, on every host. The bash script stays the macOS
//! and Linux path; this is the Windows one (no bash needed) and works anywhere cargo does.
//!
//! The steps are data ([`plan`]) and the decisions behind them are pure functions of the changed
//! files, the host and the installed tools, so tests cover them without running cargo.

pub mod bound;
pub mod desktop_app;
pub mod lanes;

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Why a task didn't succeed: bad arguments (exit 2), or a failed step (exit 1, already reported).
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Usage(String),
    Check,
}

pub fn usage() -> String {
    format!(
        "usage: cargo xtask check [--quick|--all]\n       cargo xtask docs\n  \
     check            what the change needs (the pre-push hook runs this)\n  \
     check --quick    linters, fmt, host clippy and tests only\n  \
     check --all      every step, whatever changed\n  \
     docs             rewrite the generated blocks of docs/api.md and docs/mcp.md from the method table\n{}",
        desktop_app::USAGE
    )
}

/// How much of the checks to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// What the change needs: docs-only changes run the linters and nothing else.
    Changed,
    Quick,
    All,
}

pub fn parse(args: &[String]) -> Result<Mode, Failure> {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["check"] => Ok(Mode::Changed),
        ["check", "--quick"] => Ok(Mode::Quick),
        ["check", "--all"] => Ok(Mode::All),
        _ => Err(Failure::Usage(usage())),
    }
}

/// The command behind `cargo xtask docs`: the test that renders the generated doc blocks, told to
/// rewrite them (`SIMEE_BLESS=1`) instead of failing on a stale one (#1764).
pub fn docs_command() -> (&'static str, Vec<&'static str>) {
    ("cargo", vec!["test", "--package", "simee-mcp", "--lib", "generated_docs_are_current"])
}

/// The generated doc files `cargo xtask docs` may rewrite, under the repository root.
const DOC_FILES: [&str; 2] = ["docs/api.md", "docs/mcp.md"];

/// The environment the generator test runs with: bless mode, and the checkout to write into. The
/// test's own `CARGO_MANIFEST_DIR` is a path baked in when it was built, which a moved or reused
/// worktree and a shared target directory can leave pointing at another checkout (#3083).
pub fn docs_env(root: &Path) -> Vec<(&'static str, std::ffi::OsString)> {
    vec![("SIMEE_BLESS", "1".into()), ("SIMEE_REPO_ROOT", root.as_os_str().to_owned())]
}

/// Whether `cargo test` output says the generator test ran: a filter that matches nothing exits 0
/// with `running 0 tests`, which must not read as "the blocks are current".
pub fn generator_ran(output: &str) -> bool {
    output.contains("generated_docs_are_current ... ok")
}

/// The files whose text differs between two snapshots taken in `DOC_FILES` order.
pub fn changed_docs<'a>(before: &[Option<String>], after: &[Option<String>], names: &[&'a str]) -> Vec<&'a str> {
    names.iter().zip(before.iter().zip(after)).filter(|(_, (b, a))| b != a).map(|(n, _)| *n).collect()
}

fn read_docs(root: &Path) -> Vec<Option<String>> {
    DOC_FILES.iter().map(|f| std::fs::read_to_string(root.join(f)).ok()).collect()
}

fn regenerate_docs(root: &Path) -> Result<(), Failure> {
    let (program, args) = docs_command();
    let before = read_docs(root);
    let out = Command::new(program).args(&args).envs(docs_env(root)).current_dir(root).output();
    let Ok(out) = out else { return Err(Failure::Check) };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() || !generator_ran(&text) {
        eprint!("{text}");
        if out.status.success() {
            eprintln!("cargo xtask docs: the generator test did not run, so no block was checked");
        }
        return Err(Failure::Check);
    }
    match changed_docs(&before, &read_docs(root), &DOC_FILES).as_slice() {
        [] => println!("docs/api.md and docs/mcp.md: generated blocks are current"),
        files => println!("rewrote the generated blocks in {}", files.join(", ")),
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), Failure> {
    if args.first().map(String::as_str) == Some("desktop-app") {
        return desktop_app::run(&repo_root(), std::env::consts::OS, &args[1..]);
    }
    if let [task, pid_file] = args
        && task == "bound-probe"
    {
        return bound::probe(pid_file).map_err(|e| Failure::Usage(e.to_string()));
    }
    if args == ["docs"] {
        return regenerate_docs(&repo_root());
    }
    let mode = parse(args)?;
    if let Some(warning) = std::env::var(bound::OVERRIDE_VAR).ok().as_deref().and_then(bound::override_warning) {
        eprintln!("{warning}");
    }
    if let Err(e) = bound::stop_on_signals() {
        eprintln!("xtask: warning: Ctrl-C will not stop the running steps: {e}");
    }
    let root = repo_root();
    let host = Host::current();
    let have = Tools::probe(&root);
    let changed = changed_files(&root);
    let steps = plan(mode, &host, &have, &changed);
    // What CI's own scoping says the change reaches (docs/development.md "What a pull request
    // runs"), worked out beside the first steps: CI skips the jobs it can't reach, so do we.
    let base = merge_base(&root);
    let scope =
        lanes::LazyScope::new(
            || {
                if have.python { lanes::Scope::probe(&root, base.as_deref(), &changed) } else { lanes::Scope::EVERYTHING }
            },
        );
    execute(&root, &steps, &scope)
}

/// The operating system a check runs on, as `std::env::consts::OS` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub os: String,
    /// Running under GitHub Actions (`GITHUB_ACTIONS` set), where other jobs cover some steps (#2921).
    pub is_ci: bool,
    /// [`NEUTRAL_ELSEWHERE_VAR`] is `1`: fmt and both lockfile checks, which come out the same on
    /// every host, run in another job (windows.yml sets it; ci.yml's `checks` runs them).
    pub neutral_elsewhere: bool,
}

/// Set to `1` by a CI job whose workflow runs fmt and both lockfile checks in another job.
pub const NEUTRAL_ELSEWHERE_VAR: &str = "SIMEE_CHECK_NEUTRAL_ELSEWHERE";

/// What a skipped platform-neutral step says.
const NEUTRAL_SKIP: &str = "CI's checks job runs it on every pull request (SIMEE_CHECK_NEUTRAL_ELSEWHERE)";

impl Host {
    pub fn current() -> Host {
        Host {
            os: std::env::consts::OS.to_owned(),
            is_ci: std::env::var_os("GITHUB_ACTIONS").is_some(),
            neutral_elsewhere: neutral_elsewhere(std::env::var_os(NEUTRAL_ELSEWHERE_VAR)),
        }
    }
}

/// Whether [`NEUTRAL_ELSEWHERE_VAR`]'s value turns the skip on: exactly `1`.
fn neutral_elsewhere(v: Option<std::ffi::OsString>) -> bool {
    v.is_some_and(|v| v == "1")
}

/// What is installed here, by the names `scripts/check.sh` branches on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tools {
    /// Linters from `scripts/lint.sh` that run (each needs bash, so none without it).
    pub linters: Vec<&'static str>,
    /// Bash itself, which the stub tests need whether or not any linter is installed.
    pub bash: bool,
    pub python: bool,
    pub nextest: bool,
    /// Rust targets installed with rustup.
    pub targets: Vec<String>,
    /// `cargo xwin` (which cross-checks the Windows target without Visual Studio).
    pub xwin: bool,
    /// clang, which assembles psm (Rune's stacker) for the desktop's macOS cross-lint from Linux.
    pub clang: bool,
}

/// The linters `scripts/lint.sh` knows, in the order `scripts/check.sh` runs them.
pub const LINTERS: [&str; 6] = ["shellcheck", "shfmt", "lychee", "typos", "actionlint", "yamllint"];

impl Tools {
    /// Probes every tool on its own scoped thread, so the probe takes as long as the slowest tool
    /// and not the sum. shfmt is probed once; shellcheck needs it to list the scripts.
    pub fn probe(root: &Path) -> Tools {
        let works = |program: &str, args: &[&str]| {
            Command::new(program)
                .args(args)
                .current_dir(root)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        std::thread::scope(|scope| {
            let spawn = |program: &'static str, args: &'static [&'static str]| scope.spawn(move || works(program, args));
            let bash = spawn("bash", &["--version"]);
            let linters: Vec<_> = LINTERS.into_iter().map(|tool| (tool, spawn(tool, &["--version"]))).collect();
            let python3 = spawn("python3", &["--version"]);
            let python = spawn("python", &["--version"]);
            let nextest = spawn("cargo", &["nextest", "--version"]);
            let xwin = spawn("cargo", &["xwin", "--version"]);
            let clang = spawn("clang", &["--version"]);
            let targets = scope.spawn(|| {
                output(root, "rustup", &["target", "list", "--installed"])
                    .map(|o| o.lines().map(str::to_owned).collect())
                    .unwrap_or_default()
            });
            // A panicked probe thread means the tool is not usable.
            let ok = |h: std::thread::ScopedJoinHandle<'_, bool>| h.join().unwrap_or(false);
            let bash = ok(bash);
            let found: Vec<(&'static str, bool)> = linters.into_iter().map(|(tool, h)| (tool, ok(h))).collect();
            let shfmt = found.iter().any(|(t, up)| *t == "shfmt" && *up);
            let linters = if bash {
                found.into_iter().filter(|(tool, up)| *up && (*tool != "shellcheck" || shfmt)).map(|(tool, _)| tool).collect()
            } else {
                Vec::new()
            };
            Tools {
                linters,
                bash,
                python: ok(python3) || ok(python),
                nextest: ok(nextest),
                targets: targets.join().unwrap_or_default(),
                xwin: ok(xwin),
                clang: ok(clang),
            }
        })
    }
}

/// One step: a label, and the program that is the step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    /// Relative to the repository root.
    pub dir: Option<&'static str>,
    /// Print the step's output as it runs instead of holding it until it ends, so a hung test
    /// shows in the log (#509). Only set on Windows; macOS and Linux keep the buffered output.
    pub stream: bool,
    /// The CI job this step stands for: skipped when the change can't reach it (`lanes::Scope`).
    /// Set by [`plan`] in `Mode::Changed` only, and only when git named the changed files.
    pub gate: Option<lanes::Gate>,
    /// Run only when no light step is running or waiting: the tests have timing-sensitive cases (adb
    /// handshakes, deadlines) that fail when linters and python checks take the CPUs.
    pub alone: bool,
}

/// A step that is not run, and why (printed as `skipped: ...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Planned {
    Run(Step),
    Skip {
        label: String,
        why: String,
    },
    /// A line printed before the step it explains, nothing run.
    Note {
        label: String,
        text: String,
    },
}

fn step(label: &str, program: &str, args: &[&str]) -> Planned {
    Planned::Run(Step {
        label: label.into(),
        program: program.into(),
        args: args.iter().map(|a| (*a).into()).collect(),
        dir: None,
        stream: false,
        gate: None,
        alone: false,
    })
}

fn note(label: &str, text: &str) -> Planned {
    Planned::Note { label: label.into(), text: text.into() }
}

fn skip(label: &str, why: &str) -> Planned {
    Planned::Skip { label: label.into(), why: why.into() }
}

/// Whether the change touches only docs (Markdown, `docs/`, PNGs), which need no build.
pub fn docs_only(changed: &[String]) -> bool {
    !changed.is_empty() && changed.iter().all(|f| f.ends_with(".md") || f.starts_with("docs/") || f.ends_with(".png"))
}

/// Whether the stub tests of the scripts can see the change: a script, a workflow or a hook
/// changed, or git couldn't say what changed. They take about 45 s together, and CI's
/// `checks` job runs all but two of them on every pull request (docs/development.md
/// "What a pull request runs" names the two).
pub fn touches_scripts(changed: &[String]) -> bool {
    changed.is_empty() || changed.iter().any(|f| f.starts_with("scripts/") || f.starts_with(".github/") || f.starts_with(".githooks/"))
}

/// Whether the change can break the `transcribe` feature's build (scripts/check.sh's same pattern).
fn touches_transcribe(changed: &[String]) -> bool {
    changed.iter().any(|f| {
        f.starts_with("crates/sim-api/src/transcribe")
            || f == "crates/sim-api/Cargo.toml"
            || ["whisper", "wav", "resample"].iter().any(|m| *f == format!("crates/sim-core/src/{m}.rs"))
            || f == "Cargo.toml"
            || f == "Cargo.lock"
    })
}

fn touches_desktop(changed: &[String]) -> bool {
    changed.iter().any(|f| f.starts_with("desktop/"))
}

/// The labels `scripts/check.sh` uses for the steps both programs have, which a test keeps equal.
pub const SHARED_LABELS: [&str; 40] = [
    "xcode-env test",
    "mac pool test",
    "nightly red issue test",
    "desktop-app test",
    "bench-summary test",
    "environment bench test",
    "bench checkpoint test",
    "release-changelog test",
    "automobile-gate test",
    "check-new-crates test",
    "crate maps test",
    "e2e harness test",
    "sim-core modules test",
    "qemu-build test",
    "ios-safe-areas test",
    "farm-bench-ios test",
    "farm-bench-android test",
    "windows-matrix test",
    "winget-manifest test",
    "install.sh test",
    "golden-cache test",
    "apt-install test",
    "cache-usage test",
    "pr-wall-time test",
    "ci-scope test",
    "lint test",
    "fmt",
    "fmt (desktop)",
    "desktop lockfile",
    "website lockfile",
    "sim-core (wasm32-unknown-unknown)",
    "clippy",
    "rustdoc",
    "macOS test list",
    "crate maps",
    "clippy (transcribe)",
    "tests",
    "desktop clippy",
    "desktop rustdoc",
    "desktop tests",
];

/// How many of [`SHARED_LABELS`], from the first, are the stub tests of the scripts.
const STUB_TESTS: usize = 26;

/// The target CI's `windows` job checks, cross-checked from the other hosts when `cargo xwin` is there.
const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";
/// The target the website builds sim-core for (`website/`, CI's website `build` job).
const WASM_TARGET: &str = "wasm32-unknown-unknown";
/// What a cross-clippy prints when it runs without simee's default features (#714).
const CROSS_NOTE: &str = "without simee's default features (inspection, TLS): no cross C compiler for aws-lc";

/// What a desktop check off macOS says about the tests only a Mac runs (#1557).
const DESKTOP_WINDOWS_SKIP: &str = "CI's desktop-windows job runs it (optimized, with a GPU)";
const MAC_ONLY_TESTS_NOTE: &str = "its macOS-only tests (the window's own drag) did not run here: CI's lint-test runs them";
/// The macOS cross-lint from Linux, which has no Apple SDK (#1523): `--cfg simee_no_apple_sdk` swaps
/// out the two dependencies whose build scripts need one (blake3's NEON C for its Rust code, str0m's
/// CryptoKit shim for no DTLS backend). Nothing shipped sets it.
const NO_APPLE_SDK: &str = "target.aarch64-apple-darwin.rustflags=[\"--cfg\", \"simee_no_apple_sdk\"]";
/// [`NO_APPLE_SDK`] for the Intel Mac target (#240).
const NO_APPLE_SDK_X86: &str = "target.x86_64-apple-darwin.rustflags=[\"--cfg\", \"simee_no_apple_sdk\"]";
/// What a macOS cross-lint from Linux prints about [`NO_APPLE_SDK`].
const NO_APPLE_SDK_NOTE: &str = "with --cfg simee_no_apple_sdk: blake3 without its C, sim-rtc without CryptoKit";
/// The C compiler for the desktop's macOS cross-lint: clang assembles psm's `.s` with no SDK.
const APPLE_CC: &str = "env.CC_aarch64_apple_darwin=\"clang\"";
/// rusqlite's bundled SQLite is C for the Apple target too: from Linux, its build script takes
/// the linked path instead, which compiles nothing (a lint links nothing).
const NO_BUNDLED_SQLITE: &str = "env.LIBSQLITE3_SYS_USE_PKG_CONFIG=\"1\"";

/// `cargo`'s own way to say `RUSTDOCFLAGS="-D warnings"`, which needs no environment on any host.
const DENY_DOC_WARNINGS: &str = "build.rustdocflags=[\"-D\", \"warnings\"]";

/// The steps for `mode` on `host` with `have` installed and `changed` files since the merge base.
pub fn plan(mode: Mode, host: &Host, have: &Tools, changed: &[String]) -> Vec<Planned> {
    let mut steps = Vec::new();
    // shellcheck reads the scripts the change can affect, not all of them (CI checks them all):
    // `scripts/lint.sh --changed`. With --all, or when git can't name the change, it reads every one.
    let lint_flags: &[&str] = if mode != Mode::All && !changed.is_empty() { &["--changed"] } else { &[] };
    for tool in LINTERS {
        if have.linters.contains(&tool) {
            let args: Vec<&str> = ["scripts/lint.sh"].into_iter().chain(lint_flags.iter().copied()).chain([tool]).collect();
            steps.push(step(tool, "bash", &args));
        } else {
            let why = if !have.bash { format!("bash and {tool} not both installed") } else { format!("{tool} not installed") };
            steps.push(skip(tool, &why));
        }
    }
    // The stub tests need bash only, not any linter; a change no script can see skips them.
    let stub_skip = if !have.bash {
        Some("bash not installed")
    } else if mode == Mode::Changed && !touches_scripts(changed) {
        Some("no script, workflow or hook changed (CI runs it)")
    } else {
        None
    };
    if let Some(why) = stub_skip {
        for label in &SHARED_LABELS[..STUB_TESTS] {
            steps.push(skip(label, why));
        }
    } else {
        steps.push(step("xcode-env test", "bash", &["scripts/test-xcode-env.sh"]));
        // Needs jq, like scripts/check.sh's step: with none it says so and passes.
        steps.push(step(
            "mac pool test",
            "bash",
            &[
                "-c",
                "command -v jq >/dev/null 2>&1 || { echo 'skipped: jq not installed'; exit 0; }; exec bash scripts/ci/test-mac-pool.sh",
            ],
        ));
        steps.push(step("nightly red issue test", "bash", &["scripts/ci/test-nightly-red-issue.sh"]));
        steps.push(step("desktop-app test", "bash", &["scripts/test-desktop-app.sh"]));
        steps.push(step("bench-summary test", "bash", &["scripts/test-android-bench-summary.sh"]));
        // Needs python3 too: with none it says it skipped and passes.
        steps.push(step("environment bench test", "bash", &["scripts/bench/test-environment.sh"]));
        // Needs python3 too, like the one above.
        steps.push(step("bench checkpoint test", "bash", &["scripts/bench/test-checkpoint.sh"]));
        steps.push(step("release-changelog test", "bash", &["scripts/test-release-changelog.sh"]));
        steps.push(step("automobile-gate test", "bash", &["scripts/test-automobile-gate.sh"]));
        steps.push(step("check-new-crates test", "bash", &["scripts/test-check-new-crates.sh"]));
        // Needs python3 too: with none it says it skipped and passes.
        steps.push(step("crate maps test", "bash", &["scripts/test-check-map.sh"]));
        // Needs python3 too: with none it says it skipped and passes.
        steps.push(step("e2e harness test", "bash", &["scripts/test-e2e-harness.sh"]));
        // Needs python3 too: with none it says it skipped and passes.
        steps.push(step("sim-core modules test", "bash", &["scripts/test-sim-core-modules.sh"]));
        steps.push(step("qemu-build test", "bash", &["scripts/test-qemu-build.sh"]));
        steps.push(step("ios-safe-areas test", "bash", &["scripts/test-ios-safe-areas.sh"]));
        steps.push(step("farm-bench-ios test", "bash", &["scripts/test-farm-bench-ios.sh"]));
        steps.push(step("farm-bench-android test", "bash", &["scripts/test-farm-bench-android.sh"]));
        steps.push(step("windows-matrix test", "bash", &["scripts/test-windows-matrix-summary.sh"]));
        steps.push(step("winget-manifest test", "bash", &["scripts/test-winget-manifest.sh"]));
        steps.push(step("install.sh test", "bash", &["scripts/release/test-install.sh"]));
        steps.push(step("golden-cache test", "bash", &["scripts/ci/test-golden-complete.sh"]));
        steps.push(step("apt-install test", "bash", &["scripts/ci/test-apt-install.sh"]));
        steps.push(step("cache-usage test", "bash", &["scripts/ci/test-cache-usage.sh"]));
        steps.push(step("pr-wall-time test", "bash", &["scripts/test-pr-wall-time.sh"]));
        // Needs python3 too: with none it says it skipped and passes.
        steps.push(step("ci-scope test", "bash", &["scripts/test-ci-scope.sh"]));
        // The linters against seeded defects (a fixture repository); each one it lacks is a skip line.
        steps.push(step("lint test", "bash", &["scripts/test-lint.sh"]));
    }
    if mode == Mode::Changed && docs_only(changed) {
        steps.push(skip("build", "only docs changed; nothing to build"));
        return steps;
    }
    if host.neutral_elsewhere {
        steps.push(skip("fmt", NEUTRAL_SKIP));
    } else {
        steps.push(step("fmt", "cargo", &["fmt", "--all", "--check"]));
    }
    steps.push(step("fmt (desktop)", "rustfmt", &["--check", "--edition", "2024", "desktop/src/main.rs"]));
    // desktop/ and website/ are their own workspaces linking root crates: a dependency change there
    // leaves their Cargo.lock stale though neither directory changed (#1636). Builds nothing. Both
    // are checked in ci.yml's `checks` too; where `neutral_elsewhere` they are skipped here (the
    // first one pays for fetching the crates outside the root workspace: ~50 s on Windows).
    for dir in ["desktop", "website"] {
        let manifest = format!("{dir}/Cargo.toml");
        if host.neutral_elsewhere {
            steps.push(skip(&format!("{dir} lockfile"), NEUTRAL_SKIP));
            continue;
        }
        steps.push(step(
            &format!("{dir} lockfile"),
            "cargo",
            &["metadata", "--locked", "--format-version", "1", "--manifest-path", &manifest],
        ));
    }
    // The website builds sim-core for wasm (#1604): a module not gated off it breaks only that
    // build. One crate, seconds warm, so before the workspace's clippy.
    if mode != Mode::Quick {
        let label = format!("sim-core ({WASM_TARGET})");
        if have.targets.iter().any(|t| t == WASM_TARGET) {
            steps.push(step(&label, "cargo", &["check", "-p", "simee-core", "--target", WASM_TARGET, "--quiet"]));
        } else {
            steps.push(skip(&label, &format!("rustup target add {WASM_TARGET}")));
        }
    }
    steps.push(step("clippy", "cargo", &["clippy", "--all-targets", "--quiet", "--", "-D", "warnings"]));
    if host.os == "windows" {
        steps.push(skip("rustdoc", "CI documents the workspace on Linux; Windows builds Android devices only"));
    } else {
        steps.push(step(
            "rustdoc",
            "cargo",
            &["--config", DENY_DOC_WARNINGS, "doc", "--workspace", "--no-deps", "--document-private-items", "--quiet"],
        ));
    }
    if have.python {
        steps.push(step("macOS test list", "python3", &["scripts/ci-scope.py", "check"]));
    } else {
        steps.push(skip("macOS test list", "python3 not installed"));
    }
    if have.python {
        steps.push(step("crate maps", "python3", &["scripts/check-map.py"]));
    } else {
        steps.push(skip("crate maps", "python3 not installed"));
    }
    // `audio_transcribe`'s Whisper engine (candle) is behind sim-api's off-by-default `transcribe`
    // feature, so the clippy above never compiles it (#2952). A heavy first build: with --all, or
    // when the speech code or the manifests changed.
    if mode == Mode::All || (mode == Mode::Changed && touches_transcribe(changed)) {
        steps.push(step(
            "clippy (transcribe)",
            "cargo",
            &["clippy", "-p", "simee-api", "--features", "transcribe", "--all-targets", "--quiet", "--", "-D", "warnings"],
        ));
    }
    if mode != Mode::Quick {
        // The other platform's code, type-checked from here when its std is installed.
        let others: &[&str] = match host.os.as_str() {
            "linux" => &["aarch64-apple-darwin", "x86_64-apple-darwin"],
            "macos" => &["x86_64-unknown-linux-gnu"],
            _ => &[],
        };
        for &target in others {
            let label = format!("clippy ({target})");
            if have.targets.iter().any(|t| t == target) {
                // Neither cross target has a C toolchain for aws-lc (HTTPS inspection and MCP TLS,
                // #714): Linux from macOS has no cross compiler, macOS from Linux no Apple SDK. Both
                // are checked without simee's default features, and say so.
                steps.push(note(&label, CROSS_NOTE));
                let mut args = vec!["clippy", "--target", target, "--no-default-features"];
                if host.os == "linux" {
                    steps.push(note(&label, NO_APPLE_SDK_NOTE));
                    args.extend(["--config", if target == "x86_64-apple-darwin" { NO_APPLE_SDK_X86 } else { NO_APPLE_SDK }]);
                    args.extend(["--config", NO_BUNDLED_SQLITE]);
                }
                args.extend(["--all-targets", "--quiet", "--", "-D", "warnings"]);
                steps.push(step(&label, "cargo", &args));
            } else {
                steps.push(skip(&label, &format!("rustup target add {target}")));
            }
        }
    }
    // Windows code from here: dead code behind `#[cfg(unix)]` tests only shows on that target (#770).
    if mode != Mode::Quick && host.os != "windows" {
        let label = format!("clippy ({WINDOWS_TARGET})");
        if !have.targets.iter().any(|t| t == WINDOWS_TARGET) {
            steps.push(skip(&label, &format!("rustup target add {WINDOWS_TARGET}")));
        } else if !have.xwin {
            steps.push(skip(&label, "cargo install cargo-xwin"));
        } else {
            steps.push(note(&label, CROSS_NOTE));
            steps.push(step(
                &label,
                "cargo",
                &[
                    "xwin",
                    "clippy",
                    "--workspace",
                    "--no-default-features",
                    "--all-targets",
                    "--target",
                    WINDOWS_TARGET,
                    "--quiet",
                    "--",
                    "-D",
                    "warnings",
                ],
            ));
        }
    }
    // Where bash runs, the tests go through `scripts/check-tmp-leaks.sh` as in check.sh: a test
    // that leaves a directory in $TMPDIR fails the step (#2754, #3087).
    // On Windows the workspace run leaves xtask out: `cargo xtask` is running `target\debug\xtask.exe`,
    // and a workspace build unifies features differently from `-p xtask` (sim-winpipe's `testing`,
    // from sim-api's tests), so it would relink the running exe and fail with "Access is denied".
    // xtask's own tests run as the step after (`-p xtask` builds the features `cargo xtask` did).
    let mut cargo_tests: Vec<&str> = if have.nextest {
        vec![
            "cargo",
            "nextest",
            "run",
            "--workspace",
            "--no-fail-fast",
            "--status-level",
            "fail",
            "--final-status-level",
            "fail",
            "--hide-progress-bar",
        ]
    } else {
        vec!["cargo", "test", "--workspace", "--no-fail-fast", "--quiet"]
    };
    if host.os == "windows" {
        let at = cargo_tests.iter().position(|a| *a == "--workspace").map_or(cargo_tests.len(), |i| i + 1);
        cargo_tests.splice(at..at, ["--exclude", "xtask"]);
    }
    let mut tests = if have.bash && host.os != "windows" {
        let mut args = vec!["scripts/check-tmp-leaks.sh", "--"];
        args.extend(&cargo_tests);
        step("tests", "bash", &args)
    } else {
        step("tests", cargo_tests[0], &cargo_tests[1..])
    };
    if let Planned::Run(s) = &mut tests {
        s.stream = host.os == "windows" && !have.nextest;
    }
    steps.push(tests);
    if host.os == "windows" {
        steps.push(step("xtask tests", "cargo", &["test", "--package", "xtask", "--quiet"]));
    }
    if host.os == "macos" {
        steps.push(step(
            "release imports",
            "bash",
            &["-c", "cargo build --release --quiet -p simee-emu -p simee && scripts/check-imports.sh"],
        ));
    }
    // Every host runs the desktop's own checks, Windows included (#2009, CI's `desktop-windows`).
    if mode != Mode::Quick && (mode == Mode::All || touches_desktop(changed)) {
        let desktop = |label: &str, args: &[&str]| {
            Planned::Run(Step {
                label: label.into(),
                program: "cargo".into(),
                args: args.iter().map(|a| (*a).into()).collect(),
                dir: Some("desktop"),
                stream: false,
                gate: None,
                alone: false,
            })
        };
        // CI's `desktop-windows` job runs clippy, rustdoc and the tests, optimized and with a GPU; here
        // they build cold with unoptimized dependencies and took 44 minutes of the job's 60 (#2921).
        let desktop_elsewhere = host.os == "windows" && host.is_ci;
        if desktop_elsewhere {
            for label in ["desktop clippy", "desktop rustdoc", "desktop tests"] {
                steps.push(skip(label, DESKTOP_WINDOWS_SKIP));
            }
        } else {
            steps.push(desktop("desktop clippy", &["clippy", "--all-targets", "--quiet", "--", "-D", "warnings"]));
        }
        // Its macOS-only code type-checked from Linux (#1557); its tests still run only on a Mac.
        if host.os == "linux" {
            let mac = "aarch64-apple-darwin";
            let label = format!("desktop clippy ({mac})");
            if !have.targets.iter().any(|t| t == mac) {
                steps.push(skip(&label, &format!("rustup target add {mac}")));
            } else if !have.clang {
                steps.push(skip(&label, "install clang (it assembles psm for the target)"));
            } else {
                let args = [
                    "clippy",
                    "--target",
                    mac,
                    "--config",
                    NO_APPLE_SDK,
                    "--config",
                    APPLE_CC,
                    "--config",
                    NO_BUNDLED_SQLITE,
                    "--all-targets",
                    "--quiet",
                    "--",
                    "-D",
                    "warnings",
                ];
                steps.push(desktop(&label, &args));
            }
        }
        if !desktop_elsewhere {
            steps.push(desktop(
                "desktop rustdoc",
                &["--config", DENY_DOC_WARNINGS, "doc", "--no-deps", "--document-private-items", "--quiet"],
            ));
            steps.push(desktop("desktop tests", &["test", "--quiet"]));
        }
        if host.os != "macos" && !desktop_elsewhere {
            steps.push(note("desktop tests", MAC_ONLY_TESTS_NOTE));
        }
    }
    if mode == Mode::Changed && !changed.is_empty() {
        gate_steps(&mut steps, host);
    }
    for planned in &mut steps {
        if let Planned::Run(step) = planned {
            step.alone = matches!(step.label.as_str(), "tests" | "desktop tests");
        }
    }
    steps
}

/// Ties the steps that stand for one of CI's scoped jobs to its scope (`lanes::Gate`): CI's
/// `linux` job is clippy, rustdoc and the tests on a Linux runner, its macOS lint is `lint`, and
/// the cross-lint of the Mac targets runs for `lint`. The Windows clippy, the wasm check, fmt, the
/// lockfiles and the linters stay ungated: CI runs them for every change (or has its own paths).
fn gate_steps(steps: &mut [Planned], host: &Host) {
    use lanes::Gate;
    let host_gate = match host.os.as_str() {
        "linux" => Some(Gate::Linux),
        // A Mac's own lint and tests are CI's macOS job, which `lint` is the superset of.
        "macos" => Some(Gate::Lint),
        _ => None,
    };
    for planned in steps {
        let Planned::Run(step) = planned else { continue };
        step.gate = match step.label.as_str() {
            "clippy" | "rustdoc" | "tests" => host_gate,
            l if l.starts_with("clippy (") && l.contains("-apple-darwin") => Some(Gate::Lint),
            l if l.starts_with("clippy (") && l.contains("-unknown-linux-gnu") => Some(Gate::Linux),
            _ => None,
        };
    }
}

/// What to do when a step fails, where its own output doesn't say. `scripts/check.sh`'s
/// `fix_hint` prints the same text (a test keeps them equal).
pub fn fix_hint(label: &str) -> Option<&'static str> {
    match label {
        "sim-core (wasm32-unknown-unknown)" => Some(WASM_FIX),
        "desktop lockfile" => Some(LOCK_FIX_DESKTOP),
        "website lockfile" => Some(LOCK_FIX_WEBSITE),
        _ => None,
    }
}

/// [`fix_hint`] for a stale `desktop/Cargo.lock` or `website/Cargo.lock` (#1636).
const LOCK_FIX_DESKTOP: &str = "a root crate's dependencies changed and desktop/Cargo.lock didn't follow: run 'cargo update --workspace --manifest-path desktop/Cargo.toml' (or any cargo build there) and commit the lock; CI's --locked jobs fail on it";
const LOCK_FIX_WEBSITE: &str = "a root crate's dependencies changed and website/Cargo.lock didn't follow: run 'cargo update --workspace --manifest-path website/Cargo.toml' (or any cargo build there) and commit the lock; CI's --locked jobs fail on it";

/// [`fix_hint`] for sim-core's wasm check (#1604).
const WASM_FIX: &str = "the website builds sim-core for wasm: gate a module that needs threads, files, processes or OS entropy with cfg(not(target_family = \"wasm\")) on its mod line in crates/sim-core/src/lib.rs, as recording is, and so the modules that use it";

/// The labels in `plan`'s output, in order (for tests and for `--list`-style output).
pub fn labels(steps: &[Planned]) -> Vec<&str> {
    steps
        .iter()
        .filter_map(|s| match s {
            Planned::Run(s) => Some(s.label.as_str()),
            Planned::Skip { label, .. } => Some(label.as_str()),
            Planned::Note { .. } => None,
        })
        .collect()
}

/// The line printed when a step ends: its label and wall time, e.g. `xtask: tests ... 123.4 s`.
pub fn timing_line(label: &str, elapsed: Duration) -> String {
    format!("xtask: {label} ... {:.1} s", elapsed.as_secs_f64())
}

/// The slowest `limit` steps, slowest first (ties keep run order), as printed lines.
pub fn slowest_summary(timings: &[(String, Duration)], limit: usize) -> Vec<String> {
    let mut sorted: Vec<&(String, Duration)> = timings.iter().collect();
    sorted.sort_by_key(|t| std::cmp::Reverse(t.1));
    let mut lines = vec!["xtask: slowest steps:".to_string()];
    lines.extend(sorted.iter().take(limit).map(|(label, d)| format!("  {:>8.1} s  {label}", d.as_secs_f64())));
    lines
}

/// The error a step that outran its budget fails with: names the step, the budget and the override.
fn timed_out(label: &str, budget: Duration) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!(
            "step `{label}` hung: still running after {} s, killed with its process tree ({} sets the budget in seconds)",
            budget.as_secs(),
            bound::OVERRIDE_VAR
        ),
    )
}

/// A step that ran: whether it passed, and how long it took.
struct Finished {
    passed: bool,
    elapsed: Duration,
}

/// Runs one step and prints its start, its end and (when it failed) what it said, each as one
/// write so lines from steps on other threads don't interleave.
fn run_step(root: &Path, step: &Step) -> Finished {
    // A whole line, so a step that hangs is named in the log (stdout is line-buffered).
    println!("xtask: {} ... start", step.label);
    let start = Instant::now();
    let dir = step.dir.map_or_else(|| root.to_path_buf(), |d| root.join(d));
    let mut command = Command::new(&step.program);
    command.args(&step.args).current_dir(&dir);
    let budget = bound::budget(&step.label, std::env::var(bound::OVERRIDE_VAR).ok().as_deref());
    let (status, captured) = match bound::run_bounded(&mut command, budget, step.stream) {
        Ok(bound::Ended::Exited { status, output }) => (Ok(status.success()), output),
        Ok(bound::Ended::TimedOut) => (Err(timed_out(&step.label, budget)), None),
        Err(e) => (Err(e), None),
    };
    let elapsed = start.elapsed();
    let secs = elapsed.as_secs();
    let mut report = format!("{}\n", timing_line(&step.label, elapsed));
    let passed = match status {
        Ok(true) => {
            let _ = writeln!(report, "check: {:<40}ok  ({secs}s)", step.label);
            true
        }
        Ok(false) => {
            let _ = write!(report, "check: {:<40}FAILED ({secs}s)\n\n", step.label);
            if let Some(o) = captured {
                let _ = writeln!(report, "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            }
            let _ = write!(report, "\n  rerun: {}", rerun(step));
            if let Some(fix) = fix_hint(&step.label) {
                let _ = write!(report, "\n  fix: {fix}");
            }
            false
        }
        Err(e) => {
            let _ = write!(report, "check: {:<40}FAILED ({secs}s)\n\n{}: {e}\n\n  rerun: {}", step.label, step.program, rerun(step));
            false
        }
    };
    println!("{}", report.trim_end());
    Finished { passed, elapsed }
}

/// Runs the plan: skip lines and notes first, then the steps (the cargo ones one after another,
/// the light ones beside them: [`lanes`]), then the summary. A failed step doesn't stop the rest
/// (scripts/check.sh does the same): the list of failures is the end of the run.
fn execute(root: &Path, steps: &[Planned], scope: &lanes::LazyScope<impl Fn() -> lanes::Scope + Sync>) -> Result<(), Failure> {
    let total = Instant::now();
    for planned in steps {
        match planned {
            Planned::Skip { label, why } => println!("check: {label:<40}skipped: {why}"),
            Planned::Note { label, text } => println!("check: {label:<40}note: {text}"),
            Planned::Run(_) => {}
        }
    }
    let cpus = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
    let outcomes = lanes::schedule(
        steps,
        lanes::light_workers(cpus),
        &|step: &Step| match scoped_tests(step, scope.get()) {
            Some(narrowed) => run_step(root, &narrowed),
            None => run_step(root, step),
        },
        &|gate| scope.get().closed(gate),
        // The scope takes a while to work out (a python pass over the tree): start it now, so the
        // first gated step finds it done.
        || {
            if steps.iter().any(|p| matches!(p, Planned::Run(s) if s.gate.is_some())) {
                scope.get();
            }
        },
    );
    let mut failed: Vec<&str> = Vec::new();
    let mut timings: Vec<(String, Duration)> = Vec::new();
    for (planned, outcome) in steps.iter().zip(&outcomes) {
        let Planned::Run(step) = planned else { continue };
        match outcome {
            lanes::Outcome::Ran(done) => {
                timings.push((step.label.clone(), done.elapsed));
                if !done.passed {
                    failed.push(&step.label);
                }
            }
            lanes::Outcome::GateClosed(why) => println!("check: {:<40}skipped: {why}", step.label),
            lanes::Outcome::NotRun => {}
        }
    }
    if !timings.is_empty() {
        for line in slowest_summary(&timings, 10) {
            println!("{line}");
        }
    }
    if !failed.is_empty() {
        println!("check: FAILED: {} step(s): {}", failed.len(), failed.join(", "));
        return Err(Failure::Check);
    }
    println!("check: all passed in {}s", total.elapsed().as_secs());
    Ok(())
}

/// The tests step narrowed to the crates `ci-scope.py` says the change reaches, or `None` to run
/// it as planned: not a scoped (`Mode::Changed`) run, no list (`all`, empty, unparsable), or
/// `SIMEE_CHECK_ALL_TESTS` set. CI's `linux` job keeps testing the whole workspace.
fn scoped_tests(step: &Step, scope: &lanes::Scope) -> Option<Step> {
    if step.label != "tests" || step.gate.is_none() || std::env::var_os(lanes::ALL_TESTS_VAR).is_some_and(|v| !v.is_empty() && v != "0") {
        return None;
    }
    // A Linux host's list also keeps the crates only Linux builds; a Mac's is `tests=`.
    let crates = if step.gate == Some(lanes::Gate::Linux) { scope.tests_linux.as_deref()? } else { scope.tests.as_deref()? };
    // `bash scripts/check-tmp-leaks.sh -- cargo ...` or `cargo ...`: the cargo arguments are the same list.
    let args = lanes::narrow_tests(&step.args, crates)?;
    println!("check: {:<40}note: {} crates (ci-scope)", "tests", crates.len());
    Some(Step { args, ..step.clone() })
}

fn rerun(step: &Step) -> String {
    let mut line = String::new();
    if let Some(dir) = step.dir {
        let _ = write!(line, "cd {dir} && ");
    }
    line.push_str(&step.program);
    for a in &step.args {
        line.push(' ');
        line.push_str(a);
    }
    line
}

/// The repository root: the parent of this crate's manifest directory.
pub fn repo_root() -> std::path::PathBuf {
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(Path::to_path_buf).unwrap_or_else(|| ".".into());
    // The checkout the command runs in wins over the path this binary was built at (#3083).
    std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.ancestors().find(|d| d.join("xtask/Cargo.toml").is_file()).map(Path::to_path_buf))
        .unwrap_or(built)
}

fn output(root: &Path, program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).current_dir(root).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Files changed since the merge base with `origin/main`, plus uncommitted and untracked ones
/// (as `scripts/check.sh` lists them). Empty when git can't say.
pub fn changed_files(root: &Path) -> Vec<String> {
    let range = format!("{}...HEAD", merge_base(root).unwrap_or_else(|| "HEAD".to_owned()));
    // No renames: a moved file is its old path and its new one, as `ci-scope.py` (and CI) read it.
    let mut files: Vec<String> = [
        vec!["diff", "--no-renames", "--name-only", range.as_str()],
        vec!["diff", "--no-renames", "--name-only", "HEAD"],
        vec!["ls-files", "--others", "--exclude-standard"],
    ]
    .iter()
    .filter_map(|args| output(root, "git", args))
    .flat_map(|o| o.lines().map(str::to_owned).collect::<Vec<_>>())
    .collect();
    files.sort();
    files.dedup();
    files
}

/// The commit the change is measured from: the merge base with `origin/main`, else the parent of
/// `HEAD` (as `scripts/check.sh` does). `None` when git can't say either.
pub fn merge_base(root: &Path) -> Option<String> {
    output(root, "git", &["merge-base", "HEAD", "origin/main"])
        .or_else(|| output(root, "git", &["rev-parse", "HEAD~1"]))
        .map(|s| s.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux() -> Host {
        Host { os: "linux".into(), is_ci: false, neutral_elsewhere: false }
    }

    fn windows() -> Host {
        Host { os: "windows".into(), is_ci: false, neutral_elsewhere: false }
    }

    fn mac_host() -> Host {
        Host { os: "macos".into(), is_ci: false, neutral_elsewhere: false }
    }

    fn in_ci(os: &str) -> Host {
        Host { os: os.into(), is_ci: true, neutral_elsewhere: false }
    }

    /// #2921: the Windows job's second, cold, unoptimized run of the desktop suite took 44 minutes.
    #[test]
    fn windows_ci_leaves_the_desktop_steps_to_desktop_windows() {
        let desktop = |host: &Host| plan(Mode::Changed, host, &all_tools(), &files(&["desktop/src/main.rs"]));
        let steps = desktop(&in_ci("windows"));
        let ran: Vec<&str> = steps.iter().filter_map(|s| if let Planned::Run(s) = s { Some(s.label.as_str()) } else { None }).collect();
        for label in ["desktop clippy", "desktop rustdoc", "desktop tests"] {
            assert!(!ran.contains(&label), "{label} ran");
            assert!(
                steps.iter().any(|s| matches!(s, Planned::Skip { label: l, why } if l == label && why.contains("desktop-windows"))),
                "{label} names its home"
            );
        }
        assert!(ran.contains(&"desktop lockfile"));
        let local_steps = desktop(&windows());
        let local = labels(&local_steps);
        for label in ["desktop clippy", "desktop rustdoc", "desktop tests", "desktop lockfile"] {
            assert!(local.contains(&label), "a local Windows run keeps {label}");
        }
        for os in ["linux", "macos"] {
            let ci_steps = desktop(&in_ci(os));
            let ci = labels(&ci_steps);
            for label in ["desktop clippy", "desktop rustdoc", "desktop tests"] {
                assert!(ci.contains(&label), "{os} CI keeps {label}");
            }
        }
    }

    #[test]
    fn neutral_elsewhere_var_is_on_only_for_1() {
        use std::ffi::OsString;
        assert!(!neutral_elsewhere(None));
        assert!(!neutral_elsewhere(Some(OsString::new())));
        assert!(!neutral_elsewhere(Some("0".into())));
        assert!(neutral_elsewhere(Some("1".into())));
    }

    /// windows.yml sets SIMEE_CHECK_NEUTRAL_ELSEWHERE: fmt and both lockfile checks (about 14 s and
    /// 50 s of the Windows job's serial path) are left to ci.yml's `checks`.
    #[test]
    fn neutral_elsewhere_skips_fmt_and_both_lockfiles_only() {
        let elsewhere = Host { neutral_elsewhere: true, ..in_ci("windows") };
        let steps = plan(Mode::All, &elsewhere, &all_tools(), &[]);
        let ran: Vec<&str> = steps.iter().filter_map(|s| if let Planned::Run(s) = s { Some(s.label.as_str()) } else { None }).collect();
        for label in ["fmt", "desktop lockfile", "website lockfile"] {
            assert!(!ran.contains(&label), "{label} ran");
            assert!(
                steps.iter().any(|s| matches!(s, Planned::Skip { label: l, why } if l == label && why.contains("checks"))),
                "{label} names its home"
            );
        }
        for label in ["fmt (desktop)", "clippy", "tests"] {
            assert!(ran.contains(&label), "{label} still runs");
        }
        let default_steps = plan(Mode::All, &in_ci("windows"), &all_tools(), &[]);
        let default_ran: Vec<&str> =
            default_steps.iter().filter_map(|s| if let Planned::Run(s) = s { Some(s.label.as_str()) } else { None }).collect();
        for label in ["fmt", "desktop lockfile", "website lockfile"] {
            assert!(default_ran.contains(&label), "without the variable {label} runs");
        }
    }

    fn all_tools() -> Tools {
        Tools {
            linters: LINTERS.to_vec(),
            bash: true,
            python: true,
            nextest: true,
            targets: vec!["aarch64-apple-darwin".into(), "x86_64-apple-darwin".into(), WINDOWS_TARGET.into(), WASM_TARGET.into()],
            xwin: true,
            clang: true,
        }
    }

    fn files(list: &[&str]) -> Vec<String> {
        list.iter().map(|f| (*f).to_owned()).collect()
    }

    #[test]
    fn a_step_ends_with_its_label_and_wall_time_to_a_tenth() {
        assert_eq!(timing_line("tests", Duration::from_millis(123_456)), "xtask: tests ... 123.5 s");
        assert_eq!(timing_line("fmt", Duration::from_millis(40)), "xtask: fmt ... 0.0 s");
    }

    #[test]
    fn the_summary_lists_the_slowest_steps_first_and_stops_at_the_limit() {
        let t = |l: &str, ms: u64| (l.to_string(), Duration::from_millis(ms));
        let lines = slowest_summary(&[t("fmt", 1_000), t("tests", 90_500), t("clippy", 30_000)], 2);
        assert_eq!(lines, vec!["xtask: slowest steps:", "      90.5 s  tests", "      30.0 s  clippy"]);
        assert_eq!(slowest_summary(&[], 5), vec!["xtask: slowest steps:"]);
    }

    #[test]
    fn arguments_pick_the_mode_and_anything_else_is_usage() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(parse(&args(&["check"])), Ok(Mode::Changed));
        assert_eq!(parse(&args(&["check", "--quick"])), Ok(Mode::Quick));
        assert_eq!(parse(&args(&["check", "--all"])), Ok(Mode::All));
        for bad in [args(&[]), args(&["check", "--fast"]), args(&["build"]), args(&["check", "--quick", "--all"])] {
            assert_eq!(parse(&bad), Err(Failure::Usage(usage())), "{bad:?}");
        }
    }

    #[test]
    fn the_docs_task_runs_the_generator_test_and_is_not_a_check_mode() {
        let (program, args) = docs_command();
        assert_eq!(program, "cargo");
        assert!(args.contains(&"generated_docs_are_current"), "{args:?}");
        assert!(parse(&["docs".to_owned()]).is_err(), "`docs` is a task of its own, not a check mode");
    }

    #[test]
    fn the_docs_task_names_the_checkout_and_notices_a_test_that_did_not_run() {
        let env = docs_env(Path::new("/work/tree"));
        assert!(env.contains(&("SIMEE_BLESS", "1".into())));
        assert!(env.contains(&("SIMEE_REPO_ROOT", "/work/tree".into())), "{env:?}");
        assert!(generator_ran("test docs_gen::generated_docs_are_current ... ok\n"));
        assert!(!generator_ran("running 0 tests\n\ntest result: ok. 0 passed"));
        let (a, b) = (Some("a".to_owned()), Some("b".to_owned()));
        assert_eq!(changed_docs(&[a.clone(), a.clone()], &[a.clone(), b], &DOC_FILES), ["docs/mcp.md"]);
        assert!(changed_docs(&[a.clone(), None], &[a, None], &DOC_FILES).is_empty());
    }

    #[test]
    fn a_docs_only_change_runs_the_linters_and_stops() {
        let steps = plan(Mode::Changed, &linux(), &all_tools(), &files(&["README.md", "docs/windows.md", "assets/x.png"]));
        assert_eq!(
            labels(&steps),
            [
                "shellcheck",
                "shfmt",
                "lychee",
                "typos",
                "actionlint",
                "yamllint",
                "xcode-env test",
                "mac pool test",
                "nightly red issue test",
                "desktop-app test",
                "bench-summary test",
                "environment bench test",
                "bench checkpoint test",
                "release-changelog test",
                "automobile-gate test",
                "check-new-crates test",
                "crate maps test",
                "e2e harness test",
                "sim-core modules test",
                "qemu-build test",
                "ios-safe-areas test",
                "farm-bench-ios test",
                "farm-bench-android test",
                "windows-matrix test",
                "winget-manifest test",
                "install.sh test",
                "golden-cache test",
                "apt-install test",
                "cache-usage test",
                "pr-wall-time test",
                "ci-scope test",
                "lint test",
                "build",
            ]
        );
        assert!(matches!(steps.last(), Some(Planned::Skip { why, .. }) if why.contains("only docs changed")));
        // --all and --quick don't take the shortcut; an empty change list (git can't say) doesn't either.
        assert!(labels(&plan(Mode::All, &linux(), &all_tools(), &files(&["README.md"]))).contains(&"tests"));
        assert!(labels(&plan(Mode::Changed, &linux(), &all_tools(), &[])).contains(&"tests"));
        assert!(!docs_only(&files(&["README.md", "src/lib.rs"])));
    }

    fn gates(steps: &[Planned]) -> Vec<(String, Option<lanes::Gate>)> {
        steps
            .iter()
            .filter_map(|p| if let Planned::Run(s) = p { Some((s.label.clone(), s.gate)) } else { None })
            .filter(|(_, g)| g.is_some())
            .collect()
    }

    #[test]
    fn a_changed_run_ties_the_build_to_ci_s_scopes_on_linux() {
        let steps = plan(Mode::Changed, &linux(), &all_tools(), &files(&["crates/sim-core/src/lib.rs"]));
        use lanes::Gate::{Lint, Linux};
        assert_eq!(
            gates(&steps),
            [
                ("clippy".to_owned(), Some(Linux)),
                ("rustdoc".to_owned(), Some(Linux)),
                ("clippy (aarch64-apple-darwin)".to_owned(), Some(Lint)),
                ("clippy (x86_64-apple-darwin)".to_owned(), Some(Lint)),
                ("tests".to_owned(), Some(Linux)),
            ]
        );
    }

    #[test]
    fn a_mac_gates_its_own_lint_and_tests_on_lint_and_the_linux_cross_lint_on_linux() {
        let mut have = all_tools();
        have.targets.push("x86_64-unknown-linux-gnu".into());
        let steps = plan(Mode::Changed, &mac_host(), &have, &files(&["crates/sim-core/src/lib.rs"]));
        use lanes::Gate::{Lint, Linux};
        assert_eq!(
            gates(&steps),
            [
                ("clippy".to_owned(), Some(Lint)),
                ("rustdoc".to_owned(), Some(Lint)),
                ("clippy (x86_64-unknown-linux-gnu)".to_owned(), Some(Linux)),
                ("tests".to_owned(), Some(Lint)),
            ]
        );
    }

    #[test]
    fn nothing_is_gated_for_quick_all_windows_or_a_change_git_could_not_name() {
        let rust = files(&["crates/sim-core/src/lib.rs"]);
        assert!(gates(&plan(Mode::Quick, &linux(), &all_tools(), &rust)).is_empty());
        assert!(gates(&plan(Mode::All, &linux(), &all_tools(), &rust)).is_empty());
        assert!(gates(&plan(Mode::Changed, &linux(), &all_tools(), &[])).is_empty());
        // Windows has its own CI job and its own paths: the host steps always run there; the
        // Windows cross-clippy and the wasm check, the same for every host, are never gated.
        assert!(gates(&plan(Mode::Changed, &windows(), &all_tools(), &rust)).is_empty());
        let linux_steps = plan(Mode::Changed, &linux(), &all_tools(), &rust);
        for label in [WINDOWS_TARGET, WASM_TARGET, "fmt"] {
            assert!(gates(&linux_steps).iter().all(|(l, _)| !l.contains(label)), "{label} is gated");
        }
    }

    /// A closed gate skips exactly the steps it names, and the same plan with the scope open runs
    /// them: the skip rule can't hide a step whose inputs changed.
    #[test]
    fn a_closed_scope_skips_the_gated_steps_and_an_open_one_runs_them() {
        use lanes::{Outcome, Scope, schedule};
        let steps = plan(Mode::Changed, &linux(), &all_tools(), &files(&["desktop/src/main.rs"]));
        let ran = |scope: Scope| {
            let seen = std::sync::Mutex::new(Vec::new());
            let out = schedule(&steps, 1, &|s: &Step| seen.lock().expect("seen").push(s.label.clone()), &|g| scope.closed(g), || {});
            let skipped: Vec<&str> = steps
                .iter()
                .zip(&out)
                .filter_map(|(p, o)| match (p, o) {
                    (Planned::Run(s), Outcome::GateClosed(_)) => Some(s.label.as_str()),
                    _ => None,
                })
                .collect();
            (seen.into_inner().expect("seen"), skipped.into_iter().map(str::to_owned).collect::<Vec<_>>())
        };
        // A desktop change CI's linux job doesn't build (ci-scope: linux=false, lint=false).
        let (ran_closed, skipped) = ran(Scope { linux: false, lint: false, tests: None, tests_linux: None });
        assert_eq!(skipped, ["clippy", "rustdoc", "clippy (aarch64-apple-darwin)", "clippy (x86_64-apple-darwin)", "tests"]);
        for label in ["fmt", "clippy (x86_64-pc-windows-msvc)", "desktop clippy", "desktop tests"] {
            assert!(ran_closed.iter().any(|l| l == label), "{label} must still run: {ran_closed:?}");
        }
        // The same change once the scope says the linux job builds it: nothing is skipped.
        let (ran_open, skipped_open) = ran(Scope::EVERYTHING);
        assert!(skipped_open.is_empty());
        for label in ["clippy", "rustdoc", "tests", "clippy (aarch64-apple-darwin)"] {
            assert!(ran_open.iter().any(|l| l == label), "{label} must run when its inputs changed: {ran_open:?}");
        }
    }

    fn linter_args(steps: &[Planned], label: &str) -> Vec<String> {
        steps.iter().find_map(|p| if let Planned::Run(s) = p { (s.label == label).then(|| s.args.clone()) } else { None }).expect(label)
    }

    /// shellcheck reads only the scripts the change can affect when git named the change, and every
    /// script otherwise (--all, or no list of changes): the skip never applies where CI's own run would differ.
    #[test]
    fn shellcheck_reads_the_changed_scripts_unless_all_or_git_could_not_say() {
        let rust = files(&["crates/sim-core/src/lib.rs"]);
        for mode in [Mode::Changed, Mode::Quick] {
            assert_eq!(
                linter_args(&plan(mode, &linux(), &all_tools(), &rust), "shellcheck"),
                ["scripts/lint.sh", "--changed", "shellcheck"]
            );
        }
        assert_eq!(linter_args(&plan(Mode::All, &linux(), &all_tools(), &rust), "shellcheck"), ["scripts/lint.sh", "shellcheck"]);
        assert_eq!(linter_args(&plan(Mode::Changed, &linux(), &all_tools(), &[]), "shellcheck"), ["scripts/lint.sh", "shellcheck"]);
    }

    #[test]
    fn the_tests_run_alone_after_the_light_steps() {
        let steps = plan(Mode::All, &linux(), &all_tools(), &[]);
        let alone: Vec<&str> =
            steps.iter().filter_map(|p| if let Planned::Run(s) = p { s.alone.then_some(s.label.as_str()) } else { None }).collect();
        assert_eq!(alone, ["tests", "desktop tests"]);
    }

    #[test]
    fn windows_tests_leave_the_running_xtask_out_and_test_it_on_its_own() {
        for nextest in [false, true] {
            let have = Tools { nextest, ..all_tools() };
            let steps = plan(Mode::Quick, &windows(), &have, &[]);
            let run = |label: &str| {
                steps.iter().find_map(|s| match s {
                    Planned::Run(s) if s.label == label => Some(s.args.join(" ")),
                    _ => None,
                })
            };
            let tests = run("tests").expect("tests");
            assert!(tests.contains("--workspace --exclude xtask"), "{tests}");
            assert_eq!(run("xtask tests").as_deref(), Some("test --package xtask --quiet"));
            let linux = plan(Mode::Quick, &linux(), &have, &[]);
            assert!(!labels(&linux).contains(&"xtask tests"), "only Windows has the extra step");
        }
    }

    #[test]
    fn windows_runs_fmt_clippy_and_tests_without_bash() {
        let have = Tools { linters: vec![], bash: false, python: true, nextest: false, targets: vec![], xwin: false, clang: false };
        let steps = plan(Mode::Changed, &windows(), &have, &files(&["crates/sim-core/src/lib.rs"]));
        let run: Vec<&str> = steps.iter().filter_map(|s| if let Planned::Run(s) = s { Some(s.label.as_str()) } else { None }).collect();
        assert_eq!(
            run,
            [
                "fmt",
                "fmt (desktop)",
                "desktop lockfile",
                "website lockfile",
                "clippy",
                "macOS test list",
                "crate maps",
                "tests",
                "xtask tests"
            ]
        );
        assert!(matches!(&steps[0], Planned::Skip { why, .. } if why == "bash and shellcheck not both installed"));
        assert!(
            steps.iter().any(
                |s| matches!(s, Planned::Run(s) if s.label == "tests" && s.args == ["test", "--workspace", "--exclude", "xtask", "--no-fail-fast", "--quiet"])
            )
        );
        assert!(!labels(&steps).iter().any(|l| l.starts_with("clippy (")), "no other platform to check from Windows");
        let streams = |steps: &[Planned]| steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == "tests" && s.stream));
        assert!(streams(&steps), "Windows streams the tests so a hung test shows in the log");
        let linux_steps = plan(Mode::Changed, &linux(), &Tools { nextest: false, ..all_tools() }, &files(&["crates/sim-core/src/lib.rs"]));
        assert!(!streams(&linux_steps), "Linux and macOS keep the buffered output");
    }

    #[test]
    fn the_stub_tests_need_bash_and_no_linter() {
        let stub_tests = |have: &Tools| -> Vec<bool> {
            plan(Mode::Quick, &linux(), have, &[])
                .iter()
                .filter(|s| {
                    matches!(s, Planned::Run(s) if s.label.ends_with(" test"))
                        || matches!(s, Planned::Skip { label, .. } if label.ends_with(" test"))
                })
                .map(|s| matches!(s, Planned::Run(_)))
                .collect()
        };
        // Bash with no linter installed still runs every stub test; no bash skips them all with the reason.
        // Every stub test, however many there are: adding one must not break this test (#994, #1025).
        let with_bash = stub_tests(&Tools { linters: vec![], bash: true, ..all_tools() });
        let without = stub_tests(&Tools { linters: vec![], bash: false, ..all_tools() });
        assert!(!with_bash.is_empty() && with_bash.len() == without.len(), "{with_bash:?} {without:?}");
        assert!(with_bash.iter().all(|run| *run), "bash runs every stub test: {with_bash:?}");
        assert!(without.iter().all(|run| !run), "no bash skips every stub test: {without:?}");
        let steps = plan(Mode::Quick, &linux(), &Tools { linters: vec![], bash: true, ..all_tools() }, &[]);
        assert!(matches!(&steps[0], Planned::Skip { why, .. } if why == "shellcheck not installed"));
    }

    #[test]
    fn the_stub_tests_run_when_a_script_workflow_or_hook_changed() {
        let ran = |mode, changed: &[&str]| {
            plan(mode, &linux(), &all_tools(), &files(changed))
                .iter()
                .filter(|s| matches!(s, Planned::Run(s) if s.label.ends_with(" test")))
                .count()
        };
        // A Rust-only or docs-only change skips all of them, and says why; every label stays.
        assert_eq!(ran(Mode::Changed, &["crates/sim-core/src/lib.rs"]), 0);
        assert_eq!(ran(Mode::Changed, &["README.md"]), 0);
        let steps = plan(Mode::Changed, &linux(), &all_tools(), &files(&["crates/sim-core/src/lib.rs"]));
        assert!(steps.iter().any(|s| matches!(s, Planned::Skip { label, why } if label == "ci-scope test" && why.contains("CI runs it"))));
        for changed in [&["scripts/check.sh"][..], &[".github/workflows/ci.yml"], &[".githooks/pre-push"], &[]] {
            assert_eq!(ran(Mode::Changed, changed), STUB_TESTS, "{changed:?}");
        }
        assert_eq!(ran(Mode::Quick, &["crates/sim-core/src/lib.rs"]), STUB_TESTS);
        assert_eq!(ran(Mode::All, &["crates/sim-core/src/lib.rs"]), STUB_TESTS);
        assert!(SHARED_LABELS[..STUB_TESTS].iter().all(|l| l.ends_with(" test")) && !SHARED_LABELS[STUB_TESTS].ends_with(" test"));
    }

    #[test]
    fn rustdoc_runs_with_warnings_denied_except_on_windows() {
        let docs = |host: &Host, changed: &[&str]| plan(Mode::Changed, host, &all_tools(), &files(changed));
        let steps = docs(&linux(), &["a.rs"]);
        assert!(steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == "rustdoc"
            && s.args == ["--config", DENY_DOC_WARNINGS, "doc", "--workspace", "--no-deps", "--document-private-items", "--quiet"])));
        assert!(!labels(&steps).contains(&"desktop rustdoc"), "the desktop is documented only when it changed");
        let desktop = docs(&linux(), &["desktop/src/main.rs"]);
        assert!(desktop.iter().any(|s| matches!(s, Planned::Run(s) if s.label == "desktop rustdoc" && s.dir == Some("desktop"))));
        assert!(desktop.iter().any(
            |s| matches!(s, Planned::Run(s) if s.label == "desktop rustdoc" && s.args.iter().any(|a| a == "--document-private-items"))
        ));
        assert!(docs(&windows(), &["a.rs"]).iter().any(|s| matches!(s, Planned::Skip { label, .. } if label == "rustdoc")));
    }

    #[test]
    fn the_other_platforms_clippy_needs_its_std() {
        let linux_have = all_tools();
        assert!(labels(&plan(Mode::Changed, &linux(), &linux_have, &files(&["a.rs"]))).contains(&"clippy (aarch64-apple-darwin)"));
        let without = Tools { targets: vec![], ..all_tools() };
        let steps = plan(Mode::Changed, &linux(), &without, &files(&["a.rs"]));
        assert!(steps.iter().any(|s| matches!(s, Planned::Skip { label, why } if label == "clippy (aarch64-apple-darwin)" && why == "rustup target add aarch64-apple-darwin")));
        assert!(
            !labels(&plan(Mode::Quick, &linux(), &linux_have, &files(&["a.rs"]))).iter().any(|l| l.starts_with("clippy (")),
            "--quick skips it"
        );
        let mac = mac_host();
        let mac_have = Tools { targets: vec!["x86_64-unknown-linux-gnu".into()], ..all_tools() };
        let steps = plan(Mode::Changed, &mac, &mac_have, &files(&["a.rs"]));
        assert!(labels(&steps).contains(&"clippy (x86_64-unknown-linux-gnu)"));
        let cross_args = |steps: &[Planned], label: &str| {
            steps.iter().find_map(|s| match s {
                Planned::Run(s) if s.label == label => Some(s.args.clone()),
                _ => None,
            })
        };
        let on_linux_all = plan(Mode::Changed, &linux(), &linux_have, &files(&["a.rs"]));
        let notes = |steps: &[Planned]| steps.iter().filter(|s| matches!(s, Planned::Note { .. })).count();
        assert!(
            cross_args(&steps, "clippy (x86_64-unknown-linux-gnu)").is_some_and(|a| a.iter().any(|a| a == "--no-default-features")),
            "macOS has no cross C compiler for aws-lc (#714), so the Linux target builds without inspection and TLS"
        );
        assert!(notes(&steps) >= 1, "and says so, as scripts/check.sh does");
        let on_linux =
            plan(Mode::Changed, &linux(), &Tools { targets: vec!["aarch64-apple-darwin".into()], ..all_tools() }, &files(&["a.rs"]));
        assert!(
            cross_args(&on_linux, "clippy (aarch64-apple-darwin)").is_some_and(|a| a.iter().any(|a| a == "--no-default-features")),
            "Linux has no Apple SDK for aws-lc's C either"
        );
        assert!(notes(&on_linux) >= 2, "aws-lc, and the Apple SDK");
        // With no Apple SDK on Linux, the cfg that drops blake3's C and str0m's CryptoKit (#1523);
        // the Linux target from macOS needs no such thing.
        let has_cfg = |a: &Vec<String>| a.windows(2).any(|w| w[0] == "--config" && w[1] == NO_APPLE_SDK);
        assert!(cross_args(&on_linux, "clippy (aarch64-apple-darwin)").is_some_and(|a| has_cfg(&a)));
        assert!(cross_args(&steps, "clippy (x86_64-unknown-linux-gnu)").is_some_and(|a| !has_cfg(&a)));
        assert!(NO_APPLE_SDK.contains("simee_no_apple_sdk"), "the cfg the manifests name");
        // The Intel Mac target is linted beside Apple silicon's, with its own cfg (#240).
        let intel = cross_args(&on_linux_all, "clippy (x86_64-apple-darwin)").expect("the Intel Mac clippy");
        assert!(intel.iter().any(|a| a == "--no-default-features"));
        assert!(intel.windows(2).any(|w| w[0] == "--config" && w[1] == NO_APPLE_SDK_X86));
        assert!(NO_APPLE_SDK_X86.contains("x86_64-apple-darwin"));
        assert!(!labels(&plan(Mode::Changed, &mac, &mac_have, &files(&["a.rs"]))).contains(&"clippy (x86_64-apple-darwin)"));
    }

    /// #1557: from Linux the desktop's macOS code is type-checked too (clang assembles psm), and
    /// the check says which of its tests only a Mac runs; macOS runs them, so says nothing.
    #[test]
    fn the_desktops_macos_code_is_linted_from_linux() {
        let mac_lint = "desktop clippy (aarch64-apple-darwin)";
        let desktop = |host: &Host, have: &Tools| plan(Mode::Changed, host, have, &files(&["desktop/src/panes.rs"]));
        let steps = desktop(&linux(), &all_tools());
        let args = steps.iter().find_map(|s| match s {
            Planned::Run(s) if s.label == mac_lint => Some((s.args.clone(), s.dir)),
            _ => None,
        });
        let (args, dir) = args.expect("the desktop's macOS clippy");
        assert_eq!(dir, Some("desktop"));
        for pair in [["--target", "aarch64-apple-darwin"], ["--config", NO_APPLE_SDK], ["--config", APPLE_CC]] {
            assert!(args.windows(2).any(|w| w == pair), "{pair:?} in {args:?}");
        }
        let order = labels(&steps);
        let at = |l: &str| order.iter().position(|x| *x == l).unwrap_or_else(|| panic!("{l}"));
        assert!(at("desktop clippy") < at(mac_lint) && at(mac_lint) < at("desktop tests"), "{order:?}");
        assert!(steps.iter().any(|s| matches!(s, Planned::Note { label, text } if label == "desktop tests" && text.contains("lint-test"))));
        let skipped = |have: &Tools| {
            desktop(&linux(), have).into_iter().find_map(|s| match s {
                Planned::Skip { label, why } if label == mac_lint => Some(why),
                _ => None,
            })
        };
        assert_eq!(skipped(&Tools { clang: false, ..all_tools() }).as_deref(), Some("install clang (it assembles psm for the target)"));
        assert_eq!(skipped(&Tools { targets: vec![], ..all_tools() }).as_deref(), Some("rustup target add aarch64-apple-darwin"));
        let mac = desktop(&mac_host(), &all_tools());
        assert!(!labels(&mac).contains(&mac_lint), "a Mac builds it natively");
        assert!(!mac.iter().any(|s| matches!(s, Planned::Note { label, .. } if label == "desktop tests")), "and runs every test");
    }

    #[test]
    fn the_windows_clippy_needs_its_std_and_xwin_and_skips_loudly() {
        let win = format!("clippy ({WINDOWS_TARGET})");
        let skipped = |have: &Tools, mode| {
            plan(mode, &linux(), have, &files(&["a.rs"])).into_iter().find_map(|s| match s {
                Planned::Skip { label, why } if label == win => Some(why),
                _ => None,
            })
        };
        let runs = |have: &Tools, mode, host: &Host| labels(&plan(mode, host, have, &files(&["a.rs"]))).contains(&win.as_str());
        assert!(runs(&all_tools(), Mode::Changed, &linux()));
        assert!(runs(&all_tools(), Mode::Changed, &mac_host()));
        let steps = plan(Mode::Changed, &linux(), &all_tools(), &files(&["a.rs"]));
        assert!(steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == win
            && s.args == ["xwin", "clippy", "--workspace", "--no-default-features", "--all-targets", "--target", WINDOWS_TARGET, "--quiet", "--", "-D", "warnings"])));
        let no_xwin = Tools { xwin: false, ..all_tools() };
        assert_eq!(skipped(&no_xwin, Mode::Changed).as_deref(), Some("cargo install cargo-xwin"));
        let no_std = Tools { targets: vec![], ..all_tools() };
        assert_eq!(skipped(&no_std, Mode::Changed), Some(format!("rustup target add {WINDOWS_TARGET}")));
        assert!(!runs(&all_tools(), Mode::Quick, &linux()) && skipped(&all_tools(), Mode::Quick).is_none(), "--quick skips it silently");
        assert!(!runs(&all_tools(), Mode::Changed, &windows()), "Windows' own clippy is the check there");
    }

    /// #1604: the website builds sim-core for wasm, and a module not gated off it broke that build
    /// with every local step green (#1603, #1607). Checked right after fmt, the fastest build step,
    /// from every host; without the target it says what to install.
    #[test]
    fn sim_core_is_checked_for_the_websites_wasm_target() {
        let label = format!("sim-core ({WASM_TARGET})");
        let planned = |mode, host: &Host, have: &Tools| plan(mode, host, have, &files(&["crates/sim-core/src/lib.rs"]));
        for host in [linux(), windows(), mac_host()] {
            let steps = planned(Mode::Changed, &host, &all_tools());
            assert!(
                steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == label
                    && s.program == "cargo" && s.args == ["check", "-p", "simee-core", "--target", WASM_TARGET, "--quiet"])),
                "{:?}",
                labels(&steps)
            );
            let order = labels(&steps);
            let at = |l: &str| order.iter().position(|x| *x == l).unwrap_or_else(|| panic!("{l} in {order:?}"));
            assert!(at("fmt (desktop)") < at(&label) && at(&label) < at("clippy"), "fastest first: {order:?}");
        }
        let skipped = planned(Mode::Changed, &linux(), &Tools { targets: vec![], ..all_tools() }).into_iter().find_map(|s| match s {
            Planned::Skip { label: l, why } if l == label => Some(why),
            _ => None,
        });
        assert_eq!(skipped, Some(format!("rustup target add {WASM_TARGET}")), "never skipped silently");
        assert!(labels(&planned(Mode::All, &linux(), &all_tools())).contains(&label.as_str()));
        let quick = planned(Mode::Quick, &linux(), &all_tools());
        assert!(!labels(&quick).contains(&label.as_str()), "--quick leaves it out, with no skip line");
        let docs = plan(Mode::Changed, &linux(), &all_tools(), &files(&["docs/a.md"]));
        assert!(!labels(&docs).contains(&label.as_str()), "a docs-only change builds nothing");
        // Its failure says how to fix it, in both programs: rustc's own error names a missing module.
        let fix = fix_hint(&label).expect("a fix for the wasm check");
        assert!(fix.contains("cfg(not(target_family = \"wasm\")) on its mod line"), "{fix}");
        let script = std::fs::read_to_string(repo_root().join("scripts/check.sh")).expect("scripts/check.sh");
        assert!(script.contains(&format!("\"{label}\") echo '{fix}' ;;")), "scripts/check.sh's fix_hint says the same");
    }

    /// #1636: a root crate's dependency change left desktop/Cargo.lock stale with every local step
    /// green. `cargo metadata --locked` builds nothing, so both lock files are checked on every push
    /// that builds, `--quick` included, and a failure says how to regenerate the lock.
    #[test]
    fn the_desktop_and_website_lock_files_are_checked_on_every_build() {
        for mode in [Mode::Changed, Mode::Quick, Mode::All] {
            for dir in ["desktop", "website"] {
                let label = format!("{dir} lockfile");
                let steps = plan(mode, &linux(), &all_tools(), &files(&["crates/emu-avd/Cargo.toml"]));
                let manifest = format!("{dir}/Cargo.toml");
                assert!(
                    steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == label && s.program == "cargo" && s.dir.is_none()
                        && s.args == ["metadata", "--locked", "--format-version", "1", "--manifest-path", manifest.as_str()])),
                    "{label} in {:?}",
                    labels(&steps)
                );
                let fix = fix_hint(&label).expect("a fix for a stale lock");
                assert!(fix.contains(&format!("{dir}/Cargo.lock")) && fix.contains("cargo update --workspace"), "{fix}");
                let script = std::fs::read_to_string(repo_root().join("scripts/check.sh")).expect("scripts/check.sh");
                assert!(script.contains(&format!("step \"{label}\" cargo metadata --locked")), "scripts/check.sh runs it too");
                let quoted = fix.replace('\'', "'\"'\"'");
                assert!(script.contains(&format!("\"{label}\") echo '{quoted}' ;;")), "scripts/check.sh's fix_hint says the same");
            }
        }
        let docs = plan(Mode::Changed, &linux(), &all_tools(), &files(&["docs/a.md"]));
        assert!(!labels(&docs).contains(&"desktop lockfile"), "a docs-only change builds nothing");
    }

    #[test]
    fn the_transcribe_clippy_runs_with_all_or_when_the_speech_code_changed() {
        let has = |mode, changed: &[&str]| labels(&plan(mode, &linux(), &all_tools(), &files(changed))).contains(&"clippy (transcribe)");
        assert!(has(Mode::All, &["README.md"]));
        assert!(has(Mode::Changed, &["crates/sim-api/src/transcribe/whisper_engine.rs"]));
        assert!(has(Mode::Changed, &["crates/sim-core/src/whisper.rs"]));
        assert!(has(Mode::Changed, &["Cargo.lock"]));
        assert!(!has(Mode::Changed, &["crates/sim-api/src/lib.rs"]));
        assert!(!has(Mode::Quick, &["crates/sim-api/src/transcribe.rs"]));
        let steps = plan(Mode::All, &linux(), &all_tools(), &[]);
        assert!(steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == "clippy (transcribe)"
            && s.args.windows(2).any(|w| w == ["--features", "transcribe"]))));
    }

    /// The tests step as `plan` makes it in a scoped (`Mode::Changed`) run on Linux.
    fn scoped_tests_step() -> Step {
        let steps = plan(Mode::Changed, &linux(), &all_tools(), &files(&["crates/sim-core/src/lib.rs"]));
        steps
            .into_iter()
            .find_map(|p| match p {
                Planned::Run(s) if s.label == "tests" => Some(s),
                _ => None,
            })
            .expect("a tests step")
    }

    /// The same rows scripts/test-ci-scope.sh pins from ci-scope.py's side: what `tests_linux=` says
    /// (this is a Linux plan), and what the tests step then runs.
    #[test]
    fn the_tests_step_runs_what_ci_scope_says_the_change_reaches() {
        let step = scoped_tests_step();
        let run = |line: &str| {
            let scope = lanes::Scope::parse(&format!("linux=true\nlint=true\n{line}\n")).expect("scope");
            scoped_tests(&step, &scope).map(|s| s.args)
        };
        let has = |args: &Option<Vec<String>>, a: &str| args.as_ref().is_some_and(|v| v.iter().any(|x| x == a));
        // crates/sim-prototype/src/contract.rs
        let one = run("tests_linux=simee-prototype");
        assert!(has(&one, "simee-prototype") && has(&one, "-p") && !has(&one, "--workspace"), "{one:?}");
        // crates/sim-core/src/lib.rs: every crate listed, in order
        let many = run("tests_linux=simee simee-core simee-api").expect("narrowed");
        let packages: Vec<&str> = many.iter().zip(many.iter().skip(1)).filter(|(a, _)| *a == "-p").map(|(_, b)| b.as_str()).collect();
        assert_eq!(packages, ["simee", "simee-core", "simee-api"]);
        assert!(many.iter().any(|a| a == "--no-fail-fast"), "the rest of the arguments stay: {many:?}");
        // Cargo.lock, scripts/check.sh, .config/nextest.toml (`all`), a Linux-only crate beside another
        // crate's change (emu-kvm + sim-prototype, sim-camera's v4l2.rs + sim-prototype: ci-scope says
        // `all` for a Linux host though `tests=` lists neither), emu-kvm alone (empty with `linux`
        // open), a missing or unparsable line: the whole workspace.
        for line in ["tests_linux=all", "tests_linux=", "tests_linux=a all", "tests_linux=a;b", "tests=simee-prototype", ""] {
            assert_eq!(run(line), None, "{line:?}");
        }
        // docs/build.md: `linux` is closed, so the tests step never runs (the gate, not this).
        let closed = lanes::Scope::parse("linux=false\nlint=false\ntests=\n").expect("scope");
        assert!(closed.closed(lanes::Gate::Linux).is_some());
    }

    /// A Mac's plan gates its tests on `lint` and reads `tests=`: the Linux-only reach doesn't apply.
    #[test]
    fn a_mac_reads_tests_and_a_linux_host_reads_tests_linux() {
        let scope = lanes::Scope::parse("linux=true\nlint=true\ntests=a\ntests_linux=all\n").expect("scope");
        let linux_step = scoped_tests_step();
        assert!(scoped_tests(&linux_step, &scope).is_none());
        let mac_step = Step { gate: Some(lanes::Gate::Lint), ..linux_step };
        assert!(scoped_tests(&mac_step, &scope).is_some_and(|s| s.args.iter().any(|a| a == "a")));
    }

    #[test]
    fn only_a_scoped_tests_step_is_narrowed() {
        let scope = lanes::Scope::parse("linux=true\nlint=true\ntests_linux=simee-prototype\n").expect("scope");
        let step = scoped_tests_step();
        assert!(scoped_tests(&step, &scope).is_some());
        // `--all` plans no gate, and runs everything.
        let all = plan(Mode::All, &linux(), &all_tools(), &[]);
        let all_step = all.iter().find_map(|p| match p {
            Planned::Run(s) if s.label == "tests" => Some(s),
            _ => None,
        });
        assert!(all_step.is_some_and(|s| scoped_tests(s, &scope).is_none()));
        // Another step's `--workspace` is none of this function's business.
        let clippy = Step { label: "clippy".into(), ..step };
        assert!(scoped_tests(&clippy, &scope).is_none());
    }

    #[test]
    fn the_tests_go_through_the_leak_check_where_bash_runs() {
        let tests = |host: &Host, have: &Tools| {
            plan(Mode::Quick, host, have, &files(&["a.rs"])).into_iter().find_map(|p| match p {
                Planned::Run(s) if s.label == "tests" => Some(s),
                _ => None,
            })
        };
        let s = tests(&linux(), &all_tools()).expect("tests");
        assert_eq!((s.program.as_str(), &s.args[..2]), ("bash", &["scripts/check-tmp-leaks.sh".to_string(), "--".to_string()][..]));
        let s = tests(&linux(), &Tools { bash: false, ..all_tools() }).expect("tests");
        assert_eq!(s.program, "cargo", "no bash, no wrapper");
    }

    #[test]
    fn nextest_is_used_when_installed() {
        let with = plan(Mode::Quick, &linux(), &all_tools(), &files(&["a.rs"]));
        assert!(with.iter().any(|s| matches!(s, Planned::Run(s) if s.label == "tests" && s.args.contains(&"nextest".to_string()))));
    }

    #[test]
    fn the_desktop_runs_when_it_changed_or_with_all_never_with_quick() {
        let has = |mode, changed: &[&str]| labels(&plan(mode, &linux(), &all_tools(), &files(changed))).contains(&"desktop tests");
        assert!(has(Mode::Changed, &["desktop/src/main.rs"]));
        assert!(!has(Mode::Changed, &["crates/sim-core/src/lib.rs"]));
        assert!(has(Mode::All, &["crates/sim-core/src/lib.rs"]));
        assert!(!has(Mode::Quick, &["desktop/src/main.rs"]));
        let steps = plan(Mode::All, &linux(), &all_tools(), &[]);
        assert!(steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == "desktop clippy" && s.dir == Some("desktop"))));
        // Windows runs them too (#2009), in desktop/, and says which tests only a Mac runs.
        let steps = plan(Mode::All, &windows(), &all_tools(), &[]);
        for label in ["desktop clippy", "desktop rustdoc", "desktop tests"] {
            assert!(steps.iter().any(|s| matches!(s, Planned::Run(s) if s.label == label && s.dir == Some("desktop"))), "{label}");
        }
        assert!(steps.iter().any(|s| matches!(s, Planned::Note { label, .. } if label == "desktop tests")));
        assert!(
            !labels(&plan(Mode::Changed, &windows(), &all_tools(), &files(&["crates/sim-core/src/lib.rs"]))).contains(&"desktop tests")
        );
        assert_eq!(
            rerun(&Step {
                label: "x".into(),
                program: "cargo".into(),
                args: vec!["test".into()],
                dir: Some("desktop"),
                stream: false,
                gate: None,
                alone: false
            }),
            "cd desktop && cargo test"
        );
    }

    /// The bash script and this program are two spellings of one check: a step added to one
    /// without the other fails here, and says which.
    #[test]
    fn the_shared_steps_have_the_bash_scripts_names() {
        let script = std::fs::read_to_string(repo_root().join("scripts/check.sh")).expect("scripts/check.sh");
        let mut in_script: Vec<String> = Vec::new();
        for line in script.lines() {
            let Some(rest) = line.trim_start().strip_prefix("step ") else { continue };
            let label = match rest.strip_prefix('"') {
                Some(quoted) => quoted.split('"').next().unwrap_or_default().to_owned(),
                None => rest.split_whitespace().next().unwrap_or_default().to_owned(),
            };
            if !label.contains('$') && label != "()" {
                in_script.push(label);
            }
        }
        let mut here: Vec<&str> = SHARED_LABELS.to_vec();
        here.push("release imports");
        for label in &in_script {
            assert!(
                here.contains(&label.as_str()),
                "scripts/check.sh has a step `{label}` that xtask/src/lib.rs doesn't (add it to plan and SHARED_LABELS)"
            );
        }
        for label in SHARED_LABELS {
            assert!(in_script.iter().any(|l| l == label), "SHARED_LABELS names `{label}`, which scripts/check.sh no longer has");
        }
        let planned = plan(Mode::All, &mac_host(), &all_tools(), &[]);
        for label in SHARED_LABELS.iter().chain(&["release imports"]) {
            assert!(labels(&planned).contains(label), "plan never produces `{label}`");
        }
    }

    /// The probe as it was before the threads: one process after another.
    fn probe_serially(root: &Path) -> Tools {
        let works = |program: &str, args: &[&str]| {
            Command::new(program)
                .args(args)
                .current_dir(root)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let bash = works("bash", &["--version"]);
        let linters = if bash {
            LINTERS
                .into_iter()
                .filter(|tool| {
                    let bin = if *tool == "shellcheck" && !works("shfmt", &["--version"]) { "shfmt" } else { tool };
                    works(bin, &["--version"])
                })
                .collect()
        } else {
            Vec::new()
        };
        let targets =
            output(root, "rustup", &["target", "list", "--installed"]).map(|o| o.lines().map(str::to_owned).collect()).unwrap_or_default();
        Tools {
            linters,
            bash,
            python: works("python3", &["--version"]) || works("python", &["--version"]),
            nextest: works("cargo", &["nextest", "--version"]),
            targets,
            xwin: works("cargo", &["xwin", "--version"]),
            clang: works("clang", &["--version"]),
        }
    }

    #[test]
    fn this_repository_has_a_root_and_git_can_list_changes_without_failing() {
        let root = repo_root();
        assert!(root.join("Cargo.toml").is_file() && root.join("xtask").is_dir());
        let started = std::time::Instant::now();
        let _ = changed_files(&root);
        eprintln!("changed_files: {:?}", started.elapsed());
        let started = std::time::Instant::now();
        let have = Tools::probe(&root);
        eprintln!("Tools::probe: {:?}", started.elapsed());
        assert!(have.linters.iter().all(|l| LINTERS.contains(l)));
    }

    #[test]
    fn the_threaded_probe_finds_what_the_serial_one_does() {
        let root = repo_root();
        let started = std::time::Instant::now();
        let threaded = Tools::probe(&root);
        let threaded_took = started.elapsed();
        let started = std::time::Instant::now();
        let serial = probe_serially(&root);
        eprintln!("probe: {threaded_took:?} threaded, {:?} serial", started.elapsed());
        assert_eq!(threaded, serial);
    }
}
