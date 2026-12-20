//! Audit the source token stream before reachability pruning. String contents,
//! comments and documentation are never interpreted as program instructions.
use super::*;
use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_syntax::token::TokenKind::*;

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
fn add(obj: &mut Value, key: &str, v: Value) {
    if !obj[key].is_array() {
        obj[key] = json!([])
    }
    let a = obj[key].as_array_mut().unwrap();
    if !a.contains(&v) {
        a.push(v)
    }
}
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
        let receivers = if !parse_errors.has_errors() && tokens.iter().any(|t| t.kind == Dot) {
            bf_types::audit_receivers(&program)
        } else {
            Map::new()
        };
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
        c["possible_build_scripts_or_proc_macros"] = json!(!f.rust_crates.is_empty());
    }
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
pub(super) fn report(packages: &Map<String, Package>, root: &str) -> Result<Value> {
    let mut bundles = json!({});
    let mut summary = json!({"pure_bundles":[],"proc_bundles":[],"ffi_bundles":[]});
    for (id, p) in packages {
        // Direct effects depend only on this package and its resolved
        // import names. Always recompute the transitive closure below.
        let mut key = cache::Key::new();
        key.add(serde_json::to_vec(&p.deps).map_err(err)?);
        for (name, data) in &p.files {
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
    for id in packages.keys() {
        if bundles[id]["transitive_effects"] == json!([]) {
            add(&mut summary, "pure_bundles", json!(id))
        }
    }
    summary["effects"] = bundles[root]["transitive_effects"].clone();
    Ok(json!({"report_version":1,"root":root,"summary":summary,"bundles":bundles}))
}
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
