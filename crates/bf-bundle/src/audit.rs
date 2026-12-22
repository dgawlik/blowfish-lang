//! Static capability and effect auditing for Blowfish source bundles.
//!
//! Audits the raw source token stream before reachability pruning so dead-code
//! elimination cannot hide side effects. String contents, comments, and
//! documentation are never interpreted as program instructions.
//!
//! # Pipeline
//! - [`scan`] inspects a single [`Package`]'s `.bf` files and manifest FFI
//!   metadata to produce its direct capability/effect record and enforce
//!   entry-point rules (`main` in `app` vs. `lib` packages).
//! - [`report`] caches each package's direct [`scan`] result via
//!   [`cache::Key`] and recomputes the transitive effect closure across the
//!   resolved dependency graph, emitting a version-1 JSON report.
//! - [`diff`] compares a baseline version-1 report against a newly generated
//!   report for CI/CLI policy checks (`bf audit --check`).
//!
//! When a file parses cleanly and contains member accesses, [`scan`] consults
//! [`bf_types::audit_receivers`] to distinguish OS/concurrency handle methods
//! from user-defined methods sharing the same name (such as `read`, `close`,
//! or `recv`).
use super::*;
use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_syntax::token::TokenKind::*;

/// Extracts a normalized `host:port` endpoint from an HTTP or HTTPS URL.
///
/// Paths, queries, and fragments are discarded because they can contain
/// secrets. Default ports (`80` for `http`, `443` for `https`) are appended
/// when the URL omits an explicit port.
///
/// # Arguments
/// * `url` - Raw URL literal extracted from an `http` call site.
///
/// # Returns
/// `Some("host:port")` for valid `http`/`https` URLs, or `None` if the scheme
/// is unsupported, the host is empty, userinfo (`@`) is present, or a
/// bracketed IPv6 host is malformed.
// Report only the endpoint. Paths, queries and fragments can contain secrets.
fn http_endpoint(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else if scheme.eq_ignore_ascii_case("http") {
        80
    } else {
        return None;
    };
    if host.is_empty() || host.contains('@') {
        return None;
    }
    // For bracketed IPv6 literals, only inspect after ']' so colons inside the
    // address are not mistaken for an explicit port separator.
    let has_port = if host.starts_with('[') {
        !host.split_once(']')?.1.is_empty()
    } else {
        host.contains(':')
    };
    Some(if has_port {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    })
}

/// Maps a `(std_module, item_name)` pair to its audit classification.
///
/// Covers the standard effectful modules: `io`, `fs`, `http`, `net`, `proc`,
/// `time`, `rand`, and `conc`.
///
/// # Arguments
/// * `module` - Canonical standard-library module name (aliases already resolved).
/// * `name` - Function or operation name within `module`.
///
/// # Returns
/// `Some((effect, op, target_key))` where:
/// - `effect` is the top-level capability category (e.g., `"fs"`, `"net"`),
/// - `op` is the normalized operation name recorded in `ops`, and
/// - `target_key` is the JSON array field that collects extracted targets
///   (e.g., `"paths"`, `"hosts"`, `"cmds"`), or `""` when the operation has no
///   target list.
///
/// Returns `None` if the module/item does not correspond to a tracked effect.
fn classify(module: &str, name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match module {
        "io" => (
            "io",
            match name {
                "print" | "println" | "stdout" | "write" => "stdout",
                "eprint" | "eprintln" | "stderr" => "stderr",
                "read_line" | "stdin" => "stdin",
                "exit" => "exit",
                "env_get" => "env_get",
                _ => return None,
            },
            if name == "env_get" { "env_keys" } else { "" },
        ),
        "fs" => (
            "fs",
            match name {
                "read" | "read_text" | "read_bytes" | "open" => "read",
                "write" | "write_text" | "write_bytes" => "write",
                "append" | "append_text" => "append",
                "create" => "create",
                "remove" | "delete" => "delete",
                "rename" => "rename",
                "list" | "read_dir" => "list",
                "mkdir" | "create_dir" => "mkdir",
                "stat" | "exists" => "stat",
                _ => return None,
            },
            "paths",
        ),
        "http" => match name {
            "get" | "head" | "options" | "post" | "put" | "patch" | "delete" | "request"
            | "request_timeout" | "request_with_ca" => ("net", "connect", "hosts"),
            "read_request" | "read_response" => ("net", "read", ""),
            "accept_tls" => ("net", "accept", ""),
            "respond" => ("net", "write", ""),
            _ => return None,
        },
        "net" if name == "accept_tls" => ("net", "accept", ""),
        "net" => (
            "net",
            match name {
                "dns" | "resolve" => "dns",
                "connect" | "tcp_connect" | "connect_tls" => "connect",
                "bind" | "tcp_bind" | "udp_bind" => "bind",
                "send_to" => "send_to",
                _ => return None,
            },
            if matches!(
                name,
                "dns" | "resolve" | "connect" | "tcp_connect" | "connect_tls"
            ) {
                "hosts"
            } else {
                "addrs"
            },
        ),
        "proc" if matches!(name, "spawn" | "run" | "output") => ("proc", "spawn", "cmds"),
        "time" => (
            "time",
            match name {
                "now" | "now_ms" => "now",
                "monotonic" | "monotonic_ms" => "monotonic",
                "sleep" | "sleep_ms" => "sleep",
                _ => return None,
            },
            "",
        ),
        "rand" => (
            "rand",
            match name {
                "fill" | "bytes" => "fill",
                "u64" => "u64",
                _ => return None,
            },
            "",
        ),
        "conc" => (
            "conc",
            match name {
                "spawn" | "try_spawn" => "spawn",
                "send" | "try_send" | "close" => "mailbox_send",
                "recv" | "try_recv" | "recv_timeout" => "mailbox_recv",
                "ask" | "ask_timeout" => "ask",
                "join" | "try_join" => "join",
                _ => return None,
            },
            "",
        ),
        _ => return None,
    })
}

/// Inserts `v` into the JSON array at `obj[key]` if it is not already present.
///
/// Initializes `obj[key]` to an empty array if it is missing or not currently
/// an array. Deduplication compares values by JSON equality.
fn add(obj: &mut Value, key: &str, v: Value) {
    if !obj[key].is_array() {
        obj[key] = json!([])
    }
    let a = obj[key].as_array_mut().unwrap();
    if !a.contains(&v) {
        a.push(v)
    }
}

/// Recursively canonicalizes JSON arrays by sorting elements on their
/// serialized JSON strings.
///
/// Used so capability reports remain byte-deterministic across source file
/// edits that reorder independent entries.
fn sort(v: &mut Value) {
    match v {
        Value::Array(a) => {
            a.iter_mut().for_each(sort);
            a.sort_by_cached_key(Value::to_string)
        }
        Value::Object(o) => o.values_mut().for_each(sort),
        _ => {}
    }
}

/// Scans a single package's `.bf` source files and FFI manifest metadata to
/// compute its direct capability and effect summary.
///
/// For each `.bf` file, the scan runs in two passes over the filtered token
/// stream (excluding doc comments, newlines, and EOF):
/// 1. Collects top-level `const` string literals (used to resolve simple
///    literal target arguments), `use std` module/item aliases, and `extern`
///    function declarations, marking import/`extern` spans to skip during call
///    scanning.
/// 2. Tracks enclosing function names and brace depth to enforce `main` entry
///    rules and classify each call site, extracting static targets (URLs,
///    ports, `rename` destinations, `conc::spawn` mailbox caps) or marking
///    them `"<dynamic>"`.
///
/// When a file parses cleanly and contains `.` tokens, receiver tags from
/// [`bf_types::audit_receivers`] disambiguate handle methods from user-defined
/// methods.
///
/// # Arguments
/// * `p` - Package whose in-memory files, manifest, and direct dependency map
///   are audited.
///
/// # Returns
/// A JSON object containing `kind`, `direct_effects`, `transitive_effects`
/// (initially equal to `direct_effects` until [`report`] propagates
/// dependencies), `capabilities`, `sites`, and `dependencies`.
///
/// # Errors
/// Returns an error string if a `.bf` file is not valid UTF-8 source, fails to
/// lex, a `"lib"` package defines a top-level `main` function, or an `"app"`
/// package's entry file lacks a top-level `main` function.
pub(crate) fn scan(p: &Package) -> Result<Value> {
    let mut caps = json!({});
    let mut sites = Vec::new();
    let mut found_main = false;
    for (file, bytes) in &p.files {
        if !file.ends_with(".bf") {
            continue;
        }
        let mut db = SourceDb::new();
        let mut errors = DiagnosticBag::new();
        let id = db.add_bytes(file, bytes).map_err(|_| "invalid source")?;
        let tokens = bf_syntax::lexer::lex(&db, id, &mut errors);
        if errors.has_errors() {
            return Err(errors.render_all(&db));
        }
        let mut parse_errors = DiagnosticBag::new();
        let program = bf_syntax::parser::parse(tokens.clone(), id, &mut parse_errors);
        // Only run type-based receiver resolution when parsing succeeded and
        // the file actually contains member accesses; otherwise fall back to
        // conservative token-based matching below.
        let receivers = if !parse_errors.has_errors() && tokens.iter().any(|t| t.kind == Dot) {
            bf_types::audit_receivers(&program)
        } else {
            Map::new()
        };
        // Strip trivia tokens so fixed index offsets reliably reflect adjacent
        // syntactic tokens during both passes.
        let tokens: Vec<_> = tokens
            .iter()
            .filter(|t| !matches!(t.kind, ModuleDoc(_) | DocComment(_) | Newline | Eof))
            .collect();
        let k = |i: usize| tokens.get(i).map_or(&Eof, |t| &t.kind);
        let word = |i: usize| match k(i) {
            Ident(s) | PascalIdent(s) => s.as_str(),
            KwSpawn => "spawn",
            KwTrySpawn => "try_spawn",
            _ => "",
        };
        let mut modules = Map::new();
        let mut items = Map::new();
        let mut foreign = Map::new();
        let mut skip = Set::new();
        let mut constants = Map::new();
        // Pass 1: gather string constants, `std` import aliases, and `extern`
        // declarations. Import and extern declaration ranges are added to
        // `skip` so their identifiers are not reported as call sites.
        for i in 0..tokens.len() {
            if *k(i) == KwConst
                && *k(i + 2) == Eq
                && let StrLit(v) = k(i + 3)
            {
                constants.insert(word(i + 1), v.clone());
            }
            if *k(i) == KwUse && word(i + 1) == "std" && *k(i + 3) == LBrace {
                let mut j = i + 4;
                while j < tokens.len() && *k(j) != RBrace {
                    let module = word(j);
                    j += 1;
                    let alias = if *k(j) == KwAs {
                        j += 2;
                        word(j - 1)
                    } else {
                        module
                    };
                    modules.insert(alias, module);
                    if *k(j) != Comma {
                        break;
                    }
                    j += 1;
                }
                skip.extend(i..j);
                continue;
            }
            if *k(i) == KwUse && word(i + 1) == "std" {
                let module = word(i + 3);
                let mut j = i + 4;
                if *k(j) == ColonColon {
                    j += 1;
                    let group = *k(j) == LBrace;
                    if group {
                        j += 1
                    }
                    loop {
                        let name = word(j);
                        if name.is_empty() {
                            break;
                        }
                        j += 1;
                        let alias = if *k(j) == KwAs {
                            j += 2;
                            word(j - 1)
                        } else {
                            name
                        };
                        items.insert(alias, (module, name));
                        if !group || *k(j) != Comma {
                            break;
                        }
                        j += 1
                    }
                } else {
                    let alias = if *k(j) == KwAs {
                        j += 2;
                        word(j - 1)
                    } else {
                        module
                    };
                    modules.insert(alias, module);
                }
                skip.extend(i..j);
            }
            if *k(i) == KwExtern
                && let StrLit(abi) = k(i + 1)
            {
                let mut j = i + 2;
                while j < tokens.len() && !matches!(k(j), KwFn | LBrace) {
                    j += 1
                }
                if *k(j) == LBrace {
                    while j < tokens.len() && *k(j) != RBrace {
                        if *k(j) == KwFn {
                            foreign.insert(word(j + 1), abi.as_str());
                        }
                        j += 1
                    }
                    skip.extend(i..j)
                }
            }
        }
        let mut function = "<module>";
        let mut depth = 0usize;
        let mut body = None;
        // Pass 2: track enclosing function scope and classify call/reference
        // sites against foreign symbols, resolved receiver handles, and stdlib
        // aliases.
        for (i, token) in tokens.iter().enumerate() {
            if skip.contains(&i) {
                continue;
            }
            if *k(i) == KwFn && !word(i + 1).is_empty() {
                function = if *k(i + 2) == Dot {
                    word(i + 3)
                } else {
                    word(i + 1)
                };
                body = Some(depth);
                // Enforce top-level `main` rules (excluding methods like
                // `fn Type.main`).
                if function == "main" && depth == 0 && *k(i + 2) != Dot {
                    if p.manifest.kind == "lib" {
                        return Err("library cannot define main".into());
                    }
                    found_main |= file == p.manifest.entry();
                }
                continue;
            }
            if *k(i) == LBrace {
                depth += 1
            }
            if *k(i) == RBrace {
                depth = depth.saturating_sub(1);
                if body == Some(depth) {
                    function = "<module>";
                    body = None
                }
            }
            if i > 0 && matches!(k(i - 1), KwFn | KwLet | KwUse | KwAs) {
                continue;
            }
            let raw = word(i);
            if raw.is_empty() {
                continue;
            }
            let qualified = i >= 2 && matches!(k(i - 1), Dot | ColonColon | QDot);
            let (module, name) = if qualified {
                let obj = word(i - 2);
                (*modules.get(obj).unwrap_or(&obj), raw)
            } else if matches!(k(i), KwSpawn | KwTrySpawn) {
                ("conc", raw)
            } else {
                items.get(raw).copied().unwrap_or(("", raw))
            };
            let resolved = receivers.get(&token.span.start).copied();
            let mut target = Value::Null;
            let (effect, op, key) = if let Some(abi) = foreign.get(name).filter(|_| !qualified) {
                target = json!(name);
                if *abi == "C" {
                    ("ffi", "extern_c", "extern_c_symbols")
                } else {
                    ("ffi", "extern_rust", "extern_rust_symbols")
                }
            } else if let Some(tag) = resolved {
                // Receiver type resolution overrides name-based heuristics: a
                // `"user"` tag (non-handle receiver) falls through `_ => continue`
                // so user methods named `read`/`close`/`recv` are not flagged.
                match (tag, name) {
                    ("net", "send_to") => ("net", "send_to", "addrs"),
                    (
                        "net",
                        "accept" | "local_addr" | "read" | "write" | "recv_from" | "recv"
                        | "set_read_timeout" | "close",
                    ) => ("net", name, ""),
                    ("fs", "read" | "write" | "close") => ("fs", name, ""),
                    ("proc", "wait" | "kill" | "close") => ("proc", name, ""),
                    ("conc", _) => {
                        let Some(c) = classify("conc", name) else {
                            continue;
                        };
                        c
                    }
                    _ => continue,
                }
            } else if let Some(c) = classify(module, name).or_else(|| {
                // Without type info (e.g., unresolved receiver or parse error),
                // conservatively treat qualified calls to `send_to` or `conc`
                // operations as effectful.
                if qualified && *k(i + 1) == LParen {
                    if name == "send_to" {
                        classify("net", name)
                    } else {
                        classify("conc", name)
                    }
                } else {
                    None
                }
            }) {
                c
            } else {
                continue;
            };
            let cap = &mut caps[effect];
            add(cap, "ops", json!(op));
            if effect == "conc" && op == "spawn" {
                // Track the highest mailbox capacity requested across spawns:
                // 0 for bare references without parens, 64 as the default when
                // no capacity argument is supplied, an integer literal when
                // statically visible, or "<dynamic>" which dominates numbers.
                let value = if *k(i + 1) != LParen {
                    json!(0)
                } else if *k(i + 3) != Comma {
                    json!(64)
                } else if let IntLit(n) = k(i + 6)
                    && *k(i + 7) == RParen
                {
                    json!(*n as u64)
                } else {
                    json!("<dynamic>")
                };
                let old = &cap["max_requested_cap"];
                if !old.is_string() && (value.is_string() || value.as_u64() >= old.as_u64()) {
                    cap["max_requested_cap"] = value.clone()
                }
                target = value
            }
            if !key.is_empty() {
                if target.is_null() {
                    // `net::send_to(sock, addr, ...)` places the destination
                    // address in the second argument rather than the first.
                    let arg = if name == "send_to" && resolved.is_none() && module == "net" {
                        i + 4
                    } else {
                        i + 2
                    };
                    let lit = |j| {
                        if *k(i + 1) == LParen && matches!(k(j + 1), Comma | RParen) {
                            match k(j) {
                                StrLit(v) => json!(v),
                                _ => json!(
                                    constants.get(word(j)).map_or("<dynamic>", String::as_str)
                                ),
                            }
                        } else {
                            json!("<dynamic>")
                        }
                    };
                    target = if module == "http" {
                        // `http::request*` take the method before the URL.
                        let url =
                            if matches!(name, "request" | "request_timeout" | "request_with_ca") {
                                if *k(arg + 1) == Comma {
                                    lit(arg + 2)
                                } else {
                                    Value::Null
                                }
                            } else {
                                lit(arg)
                            };
                        json!(
                            url.as_str()
                                .and_then(http_endpoint)
                                .unwrap_or_else(|| "<dynamic>".into())
                        )
                    } else {
                        lit(arg)
                    };
                    if name == "rename" {
                        add(cap, key, lit(arg + 2))
                    }
                    if effect == "net" {
                        if let Some(port) = target
                            .as_str()
                            .and_then(|s| s.rsplit_once(':'))
                            .and_then(|(_, p)| p.parse::<u16>().ok())
                        {
                            add(cap, "ports", json!(port))
                        } else if module != "http"
                            && name != "connect_tls"
                            && let IntLit(port) = k(arg + 2)
                        {
                            add(cap, "ports", json!(*port as u64))
                        }
                    }
                }
                add(cap, key, target.clone())
            }
            sites.push(json!({"effect":effect,"op":op,"target":target,"fn":function,"loc":format!("{}:{}",file,db.get(id).line_col(token.span.start).line)}))
        }
    }
    if p.manifest.kind == "app" && !found_main {
        return Err("app entry has no main function".into());
    }
    // Fold manifest-declared FFI inputs, build scripts, and artifact hashes
    // into the `ffi` capability block even when no `.bf` file contains an
    // `extern` declaration.
    let f = &p.manifest.ffi;
    let scripts: Map<_, _> = p
        .files
        .iter()
        .filter(|(s, _)| s.as_str() == "build.rs" || s.ends_with("/build.rs"))
        .map(|(s, b)| (s, sha(b)))
        .collect();
    if !scripts.is_empty()
        || f.rust_bridge.is_some()
        || !f.rust_crates.is_empty()
        || !f.c_libs.is_empty()
        || caps.get("ffi").is_some()
    {
        let c = &mut caps["ffi"];
        if let Some(b) = &f.rust_bridge {
            c["rust_bridge"] = json!({"path":b,"sha256":sha(&p.files[b])});
            // A bridge can load extra modules using mod or include!.
            let helpers: Map<_, _> = p
                .files
                .iter()
                .filter(|(s, _)| s.ends_with(".rs") && *s != b)
                .map(|(s, data)| (s, sha(data)))
                .collect();
            if !helpers.is_empty() {
                c["rust_bridge"]["modules"] = json!(helpers)
            }
        }
        if f.rust_bridge.is_some() || !f.rust_crates.is_empty() {
            add(c, "ops", json!("extern_rust"))
        }
        if !f.c_libs.is_empty() {
            add(c, "ops", json!("extern_c"))
        }
        c["rust_crates"] = json!(f.rust_crates);
        c["c_libs"] = json!(f.c_libs);
        c["c_lib_hashes"] = json!(
            f.c_libs
                .iter()
                .filter_map(|s| p.files.get(s).map(|b| (s, sha(b))))
                .collect::<Map<_, _>>()
        );
        c["build_scripts"] = json!(scripts);
        // External Rust crates may run arbitrary build scripts or proc macros
        // outside Blowfish's source audit.
        c["possible_build_scripts_or_proc_macros"] = json!(!f.rust_crates.is_empty());
    }
    // Always expose `io.env_keys` when any `io` capability is present for a
    // consistent schema.
    if let Some(io) = caps.get_mut("io")
        && io.get("env_keys").is_none()
    {
        io["env_keys"] = json!([])
    }
    let direct: Vec<_> = caps.as_object().unwrap().keys().cloned().collect();
    sort(&mut caps);
    sites.sort_by_cached_key(Value::to_string);
    Ok(
        json!({"kind":p.manifest.kind,"direct_effects":direct,"transitive_effects":direct,"capabilities":caps,"sites":sites,"dependencies":p.deps.values().collect::<Set<_>>()}),
    )
}

/// Generates a version-1 transitive audit report for a resolved package graph.
///
/// Each package's direct [`scan`] result is cached under [`cache::Key`] keyed
/// by its resolved dependency map and package file contents (excluding
/// `bundle.lock`). Transitive effects are always recomputed topologically from
/// dependencies up to `root`.
///
/// # Arguments
/// * `packages` - Map of canonical package IDs to loaded [`Package`] values.
/// * `root` - Package ID of the root bundle whose transitive effects populate
///   `summary.effects`.
///
/// # Returns
/// A JSON object of the form
/// `{"report_version": 1, "root": root, "summary": ..., "bundles": ...}`.
///
/// # Errors
/// Returns an error string if dependency serialization fails, [`scan`] fails
/// for any uncached package, or the package dependency graph contains a cycle
/// (`"E_DEP_CYCLE"`).
pub(super) fn report(packages: &Map<String, Package>, root: &str) -> Result<Value> {
    let mut bundles = json!({});
    let mut summary = json!({"pure_bundles":[],"proc_bundles":[],"ffi_bundles":[]});
    for (id, p) in packages {
        // Direct effects depend only on this package and its resolved
        // import names. Always recompute the transitive closure below.
        let mut key = cache::Key::new();
        key.add(serde_json::to_vec(&p.deps).map_err(err)?);
        for (name, data) in &p.files {
            // `bundle.lock` does not affect direct source effects.
            if name != "bundle.lock" {
                key.add(name);
                key.add(data);
            }
        }
        let cached = key.entry("effects");
        let entry: Value =
            if let Some(value) = cached.read().and_then(|b| serde_json::from_slice(&b).ok()) {
                value
            } else {
                let value = scan(p)?;
                cached.publish(&serde_json::to_vec(&value).map_err(err)?);
                value
            };
        for e in ["ffi", "proc"] {
            if !entry["capabilities"][e].is_null() {
                add(&mut summary, &format!("{e}_bundles"), json!(id))
            }
        }
        bundles[id] = entry;
    }
    // Resolve each node exactly once after all its children.
    let mut pending: Set<_> = packages.keys().collect();
    while !pending.is_empty() {
        let ready: Vec<_> = pending
            .iter()
            .copied()
            .filter(|id| packages[*id].deps.values().all(|d| !pending.contains(d)))
            .collect();
        if ready.is_empty() {
            return Err("E_DEP_CYCLE".into());
        }
        for id in ready {
            let mut tags = Set::new();
            for dep in packages[id].deps.values().chain([id]) {
                for v in bundles[dep]["transitive_effects"].as_array().unwrap() {
                    tags.insert(v.as_str().unwrap().to_owned());
                }
            }
            bundles[id]["transitive_effects"] = json!(tags);
            pending.remove(id);
        }
    }
    // A bundle is pure only if neither it nor any transitive dependency
    // carries an effect.
    for id in packages.keys() {
        if bundles[id]["transitive_effects"] == json!([]) {
            add(&mut summary, "pure_bundles", json!(id))
        }
    }
    summary["effects"] = bundles[root]["transitive_effects"].clone();
    Ok(json!({"report_version":1,"root":root,"summary":summary,"bundles":bundles}))
}

/// Computes the capability and dependency diff between two version-1 audit
/// reports.
///
/// Compares `kind`, `direct_effects`, `transitive_effects`, `capabilities`,
/// and `dependencies` for every bundle ID appearing in either report. Call
/// `sites` and `summary` are intentionally omitted so line-number shifts alone
/// do not fail baseline checks.
///
/// # Arguments
/// * `old` - Baseline version-1 audit report JSON value.
/// * `new` - Current audit report JSON value to compare against `old`.
///
/// # Returns
/// A JSON object mapping each changed bundle ID to
/// `{ field: { "before": old_value, "after": new_value } }`, or `{}` when all
/// compared fields match.
///
/// # Errors
/// Returns `"invalid baseline"` if `old` does not have `report_version == 1`
/// or its `bundles` field is not a JSON object.
pub fn diff(old: &Value, new: &Value) -> Result<Value> {
    if old["report_version"] != 1 || !old["bundles"].is_object() {
        return Err("invalid baseline".into());
    }
    let mut changes = json!({});
    let ids: Set<_> = [old, new]
        .into_iter()
        .flat_map(|x| x["bundles"].as_object().unwrap().keys())
        .collect();
    for id in ids {
        for key in [
            "kind",
            "direct_effects",
            "transitive_effects",
            "capabilities",
            "dependencies",
        ] {
            let a = &old["bundles"][id][key];
            let b = &new["bundles"][id][key];
            if a != b {
                changes[id][key] = json!({"before":a,"after":b})
            }
        }
    }
    Ok(changes)
}
