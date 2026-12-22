//! CLI dispatch and staging glue between `bf` subcommands and `bf_bundle`.
//!
//! This module bridges command-line entry points in `crates/bf-cli/src/main.rs`
//! and `crates/bf-cli/src/native.rs` with bundle resolution, auditing, Cargo FFI
//! pinning, reproducible packing, and isolated source-tree staging:
//!
//! - [`dispatch`] executes the bundle management subcommands (`audit`, `lock`,
//!   and `pack`).
//! - [`prepare`] resolves and stages bundles for `bf run` and `bf test`.
//! - [`prepare_build`] resolves and stages bundles for `bf build` and `bf dump`.
//!
//! Non-bundle inputs (standalone `.bf` files or plain directories without
//! `bundle.json`) pass through [`prepare`] and [`prepare_build`] as `Ok(None)`
//! unless `--locked` is requested.

use super::*;
use bf_bundle::{Graph, Stage};

/// Writes `data` verbatim to `path`, or prints it to stdout when `path` is `None`.
///
/// No trailing newline is appended; callers are responsible for formatting `data`
/// completely.
///
/// # Arguments
/// * `data` - Serialized text payload to emit.
/// * `path` - Optional destination file path. When `None`, output goes to stdout.
///
/// # Side Effects
/// Either creates/overwrites the file at `path` or writes to process stdout.
///
/// # Errors
/// Returns an error string if writing to `path` fails.
fn output(data: &str, path: Option<&Path>) -> Result<(), String> {
    if let Some(path) = path {
        fs::write(path, data).map_err(|e| e.to_string())?
    } else {
        print!("{data}")
    }
    Ok(())
}

/// Parses arguments and executes the `audit`, `lock`, or `pack` subcommand.
///
/// Accepted flags depend on `cmd`:
/// - `--locked` (all commands): require an existing, up-to-date `bundle.lock`
///   and forbid writing lockfiles or invoking Cargo.
/// - `-o <path>` (`audit` and `pack`): destination path for the JSON audit
///   report or `.bfz` archive (defaults to stdout for `audit` and
///   `<dir>/bundle.bfz` for `pack`).
/// - `--check <baseline.json>` (`audit` only): compare the generated version-1
///   audit report against a baseline file via [`bf_bundle::audit::diff`].
/// - `[path]` (optional positional): bundle directory, `bundle.json`, or
///   archive path (defaults to `.`).
///
/// # Arguments
/// * `cmd` - Subcommand name (`"audit"`, `"lock"`, or `"pack"`).
/// * `args` - Raw CLI arguments following the subcommand name.
///
/// # Returns
/// [`ExitCode::SUCCESS`] on completion, or [`ExitCode::FAILURE`] when
/// `audit --check` detects differences against the baseline report.
///
/// # Side Effects
/// - For `pack`, writes a reproducible ZIP archive and prints its SHA-256 hex
///   digest to stdout.
/// - For unlocked `lock`, may invoke `cargo generate-lockfile` via
///   [`Graph::pin_cargo`] to pin missing Rust FFI `Cargo.lock` entries.
/// - For `audit`, writes the pretty-printed report JSON via [`output`], or
///   writes the diff JSON to stderr when `--check` fails.
/// - When unlocked and operating on a directory, writes `bundle.lock` via
///   [`Graph::save`] for `lock` unconditionally and for `audit` when the root
///   bundle has `kind == "app"`.
///
/// # Errors
/// Returns an error string on invalid/unexpected arguments, missing flag values
/// (or values beginning with `-`), resolution/pinning/packing failures, baseline
/// read/parse/validation errors, or I/O failures when writing outputs.
pub fn dispatch(cmd: &str, args: &[String]) -> Result<ExitCode, String> {
    let mut path = None;
    let mut out = None;
    let mut check = None;
    let mut locked = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--locked" => locked = true,
            "-o" if cmd != "lock" => {
                out = Some(PathBuf::from(
                    it.next()
                        .filter(|v| !v.starts_with('-'))
                        .ok_or("missing output")?,
                ))
            }
            "--check" if cmd == "audit" => {
                check = Some(
                    it.next()
                        .filter(|v| !v.starts_with('-'))
                        .ok_or("missing baseline")?,
                )
            }
            _ if !a.starts_with('-') && path.is_none() => path = Some(PathBuf::from(a)),
            _ => return Err(format!("invalid {cmd} argument {a}")),
        }
    }
    // Normalize an explicit `bundle.json` path to its containing directory so
    // downstream `bf_bundle` APIs can address sibling files and default outputs.
    let mut dir = path.unwrap_or_else(|| PathBuf::from("."));
    if dir.ends_with("bundle.json") {
        dir.pop();
        if dir.as_os_str().is_empty() {
            dir.push(".");
        }
    }
    if cmd == "pack" {
        if locked {
            // Verify the production lockfile is complete and current before
            // emitting an archive; `pack` itself does not resolve dependencies.
            Graph::resolve(&dir, false, true)?;
        }
        let digest = bf_bundle::pack(&dir, &out.unwrap_or_else(|| dir.join("bundle.bfz")))?;
        println!("{digest}");
        return Ok(ExitCode::SUCCESS);
    }
    // Only `lock` resolves `test.dev_dependencies`; `audit` inspects the
    // production dependency graph so dev-only capabilities are excluded.
    let mut graph = Graph::resolve(&dir, cmd == "lock", locked)?;
    if cmd == "lock" && !locked {
        graph.pin_cargo()?;
    }
    if cmd == "audit" {
        if let Some(check) = check {
            let old = serde_json::from_slice(&fs::read(check).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            let diff = bf_bundle::audit::diff(&old, &graph.report)?;
            if diff != serde_json::json!({}) {
                // Report differences on stderr and exit non-zero without
                // writing a replacement report to stdout or `-o`.
                eprintln!("{}", serde_json::to_string_pretty(&diff).unwrap());
                return Ok(ExitCode::FAILURE);
            }
        }
        output(
            &format!("{}\n", serde_json::to_string_pretty(&graph.report).unwrap()),
            out.as_deref(),
        )?;
    }
    // Persist `bundle.lock` for `lock` unconditionally, and for `audit` only
    // when auditing an application bundle so library audits stay read-only.
    if !locked
        && dir.is_dir()
        && (cmd == "lock" || graph.packages[&graph.root].manifest.kind == "app")
    {
        graph.save(&dir)?
    }
    Ok(ExitCode::SUCCESS)
}

/// Resolves and stages a bundle input for `bf run` or `bf test`.
///
/// For `bf test` (`tests = true`), dev dependencies are included, library
/// bundles are permitted, and the returned [`Stage::entry`] points at the
/// staged `src/bf_tests` directory. For `bf run` (`tests = false`), only
/// `"app"` bundles are allowed.
///
/// # Arguments
/// * `path` - Input path passed to the CLI (bundle directory, `bundle.json`,
///   `.bfz`/`.zip` archive, or standalone source file).
/// * `tests` - `true` when preparing a test run; `false` for normal execution.
/// * `locked` - When `true`, requires `path` to be a bundle with an up-to-date
///   `bundle.lock` and suppresses lockfile writes.
///
/// # Returns
/// `Ok(Some(stage))` when `path` is a bundle, or `Ok(None)` when `path` is not
/// a bundle and `locked` is `false`.
///
/// # Side Effects
/// Delegates to [`prepare_inner`], which may update `bundle.lock` (when
/// unlocked on a directory) and creates a temporary staged source tree.
///
/// # Errors
/// Propagates any error from [`prepare_inner`], including `"cannot run library"`
/// for non-test runs of library bundles and `"--locked requires a bundle"` for
/// non-bundle inputs under `--locked`.
pub fn prepare(path: &Path, tests: bool, locked: bool) -> Result<Option<Stage>, String> {
    prepare_inner(path, tests, locked, false)
}

/// Resolves and stages a bundle input for `bf build` or `bf dump`.
///
/// Always uses production dependency resolution (`tests = false`). Callers pass
/// `library = true` for `--staticlib` builds and read-only IR dumps (`bf dump`)
/// so library bundles are accepted.
///
/// # Arguments
/// * `path` - Input path passed to the CLI (bundle directory, `bundle.json`,
///   `.bfz`/`.zip` archive, or standalone source file).
/// * `locked` - When `true`, requires `path` to be a bundle with an up-to-date
///   `bundle.lock` and suppresses lockfile writes.
/// * `library` - When `true`, permits bundles whose manifest `kind` is not
///   `"app"`.
///
/// # Returns
/// `Ok(Some(stage))` when `path` is a bundle, or `Ok(None)` when `path` is not
/// a bundle and `locked` is `false`.
///
/// # Side Effects
/// Delegates to [`prepare_inner`], which may update `bundle.lock` (when
/// unlocked on a directory) and creates a temporary staged source tree.
///
/// # Errors
/// Propagates any error from [`prepare_inner`].
pub fn prepare_build(path: &Path, locked: bool, library: bool) -> Result<Option<Stage>, String> {
    prepare_inner(path, false, locked, library)
}

/// Shared implementation that detects, resolves, validates, and stages a bundle.
///
/// A path is recognized as a bundle if (after normalizing a trailing
/// `bundle.json` to its parent directory) it either contains `bundle.json` or
/// has a `.bfz`/`.zip` extension.
///
/// # Arguments
/// * `path` - Raw CLI input path.
/// * `tests` - Include `test.dev_dependencies` and stage `*_test.bf` files.
/// * `locked` - Enforce an existing, current `bundle.lock` and require `path`
///   to be a bundle.
/// * `library` - Permit non-`"app"` root packages when `tests` is `false`.
///
/// # Returns
/// `Ok(Some(stage))` for resolved and staged bundles, or `Ok(None)` for
/// non-bundle inputs when `locked` is `false`.
///
/// # Side Effects
/// When `locked` is `false` and `path` is a directory, persists `bundle.lock`
/// via [`Graph::save`]. Always creates an isolated temporary directory when
/// returning `Ok(Some(_))`.
///
/// # Errors
/// Returns an error string if:
/// - `locked` is `true` and `path` is not a bundle,
/// - [`Graph::resolve`] or [`Graph::stage`] fails,
/// - `!tests && !library` and the root package's manifest `kind` is not `"app"`, or
/// - saving `bundle.lock` fails.
fn prepare_inner(
    path: &Path,
    tests: bool,
    locked: bool,
    library: bool,
) -> Result<Option<Stage>, String> {
    let path = if path.ends_with("bundle.json") {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    } else {
        path
    };
    if !path.join("bundle.json").exists()
        && !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("bfz" | "zip")
        )
    {
        if locked {
            return Err("--locked requires a bundle".into());
        }
        return Ok(None);
    }
    let graph = Graph::resolve(path, tests, locked)?;
    if !tests && !library && graph.packages[&graph.root].manifest.kind != "app" {
        return Err("cannot run library".into());
    }
    // Archives are immutable; only local bundle directories receive lock updates.
    if !locked && path.is_dir() {
        graph.save(path)?
    }
    Ok(Some(graph.stage(tests)?))
}
