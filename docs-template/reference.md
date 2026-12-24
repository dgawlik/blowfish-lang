# Quick Reference

A single-page lookup for Blowfish **0.4.0** syntax, CLI commands, standard library modules, and common diagnostics. For exhaustive formal specifications, see `LANGUAGE.md`, `STDLIB.md`, and `Blowfish.ebnf` in the repository.

## Syntax and Abstractions

| Form | Purpose |
| --- | --- |
| `let x = v` / `let mut x = v` | Immutable (default) or opt-in mutable local binding |
| `const NAME: T = expr` | Compile-time constant in immortal `.rodata` (`header == 0`) |
| `fn f(x) -> T` / `effect fn f(x)` / `effect<io> fn` | Pure function, inferred effectful function, or capped effect function |
| `alias Name = T` | Transparent synonym carrying its own `///` doc metadata |
| `type Name = { ... }` / `type Id = Int` | Distinct nominal record, newtype, or closed ADT (`Name { ... }` / `Name(v)`) |
| `opaque type Name = ...` | Nominal type whose representation is private outside its module |
| `{ field: T, ..r }` / `[r \ {field}]` | Row-polymorphic record access and row-lacks extension constraint |
| `[#Ok(T) \| #Err(Str)]` / `expr?` | Open structural variants and `#Ok` error propagation |
| `T?`, `null`, `??`, `?.` | Flat nullable supertype (`T?? == T?`), fallback, and optional chaining |
| `interface I` / `impl I for T` / `dyn (A + B)` | Static monomorphized interfaces and opt-in dynamic dispatch |
| `spawn { ... }` / `spawn(inbox, cap: N) { ... }` | Fork-join OS thread or typed bounded-mailbox worker (`try_spawn` for fallible) |
| `repr(C) type S = { ... }` / `extern "C"` / `extern "rust"` | Direct native C ABI and automated Rust crate bridge |

## Standard Library Modules (`std::*`)

| Module | Purity | Highlights |
| --- | --- | --- |
| **Prelude** | Pure | `Int`/`Float`/`i8..u128`/`f32`/`f64`/`Bool`/`Char`/`Str`/`[T; N]`/`Array[T]`/`Range`, auto-imported `Vec`/`Map`/`Buffer`, `From`/`Eq`/`Ord`/`Display`/`Hashable`/`Index`/`IndexMut`, `panic`, `to_str`, `hash`, `bit_*`/`shl`/`shr` |
| `std::io` *(pre-imported)* | `io` | `println`, `eprintln`, `print`, `eprint`, `read_line`, `env_get`, `exit` |
| `std::vec`, `std::map`, `std::buffer`, `std::collections` | Pure | Pure-Blowfish `Vec[T]`, `Map[K, V]`, and `Buffer` built on `Array[T]` (auto-imported in prelude and re-exported from `std::collections`) |
| `std::mem` | Pure | `RawVal[T]`, `Weak[T]` |
| `std::ffi` | Pure | `RawPtr[T]` / `RawPtr[T]?` |
| `std::meta` | Pure | `info`/`name`/`type_name`/`doc`/`module_info`/`field_info`, plus structural reflection (`kind`, `arity`, `field_names`, `tag_names`, `field`, `dispatch`, `map_fields`/`fold_fields`/`build_fields`, `map_tuple`/`build_tuple`, `visit_variant`/`build_variant`, `visit_inner`/`build_inner` + `try_*`) |
| `std::testing` *(pre-imported)* | Pure / test | `assert`, `assert_eq`, `assert_ne`, `fail`, `rc_stats`, `assert_no_leaks`, `expect_exit`, `RcStats` |
| `std::proc` | `proc` | `proc.spawn`, `ChildProcess` (`wait`, `kill`, `close`) |
| `std::fs` | `fs` | `open`, `create`, `read_text`, `read`, `write_text`, `write`, `append`, `rename`, `delete`, `list`, `mkdir`, `stat`, `exists`, `File` |
| `std::net` | `net` | `dns`, `connect`, `connect_tls`, `accept_tls`, `bind`, `udp_bind`, `send_to`, `is_ipv6`, `TcpStream`, `TcpListener`, `UdpSocket` |
| `std::http` | `net` / Pure | `get`, `head`, `options`, `delete`, `post`, `put`, `patch`, `request`, `request_timeout`, `request_with_ca`, `read_request`, `read_response`, `respond`, `accept_tls`, `headers`, `header`, `text`, `parse_url` |
| `std::time` | `time` / Pure | `now`, `monotonic`, `sleep`, pure `elapsed_ms` |
| `std::rand` | `rand` | `u64`, `bool`, `range`, `fill`/`bytes` |
| `std::math` | Pure | `PI`, `TAU`, `E`, `SQRT2`, `LN2`, `abs*`, `min*`, `max*`, `clamp*`, `sign`, `gcd`, `lcm`, `pow`, `is_even`, `is_odd` |
| `std::ascii` | Pure | `lower`, `is_digit`, `is_hex_digit`, `is_letter`, `equal_ignore_case`, `find_byte`, `parse_uint` |
| `std::str` | Pure | `Pattern` (`Str`/`Char`), `repeat`, `join`, `starts_with`, `ends_with`, `find`, `rfind`, `contains`, `matches`, `split`, `rsplit`, `split_once`, `replace`, `replacen`, `strip_prefix`, `strip_suffix`, `substring`, `split_whitespace`, `trim*`, `is_blank`, `lines`, `pad_left`, `pad_right` |
| `std::path` | Pure | `is_absolute`, `join`, `file_name`, `parent`, `extension`, `stem`, `has_extension` |
| `std::iter` | Pure | `sum`, `product`, `any`, `all`, `count`, `find`, `contains`, `reverse` |
| `std::json` | Pure | `Json`, `ToJson`, `FromJson`, `parse`/`parse_bytes`, `stringify`/`stringify_pretty`, `to_value`/`from_value`, `try_encode`/`encode`/`encode_pretty`, `decode`/`decode_bytes`, value accessors & FBIP `set`/`push` |

## CLI Commands (`bf`)

Global flag (before `--`): `--strip-docs`. Version/help: `bf --version`, `bf --help`.

| Command | Purpose |
| --- | --- |
| `bf run [path\|file.bf\|.bfz] [--locked] [--emit=...] [--checked-overflow\|--no-checked-overflow] [-- args...]` | JIT-compile and run a file or bundle |
| `bf build [path\|file.bf\|.bfz] [--locked] [--release] [--staticlib] [--emit=...] [-o out]` | Build standalone native binary or static C ABI library |
| `bf test [path] [--filter pat] [--check-leaks] [--json] [--nocapture] [--locked]` | Run `test_*` functions in isolated subprocesses |
| `bf dump <ast\|hir\|perceus\|clif\|asm> [path] [--fn glob] [--pass P] [--json] [-o out]` | Inspect compiler IR, Perceus passes, or assembly |
| `bf lock [path] [--locked]` | Resolve dependencies and write `bundle.lock` |
| `bf pack [path] [--locked] [-o archive.bfz]` | Pack bundle into a SHA-256-verified `.bfz` archive |
| `bf audit [path] [--check baseline.json] [--locked] [-o report.json]` | Generate or diff a static JSON capability report |

## Common Diagnostics

| Symptom | Cause & Fix |
| --- | --- |
| `E_EFFECT_IN_PURE_FN` | Pure `fn` called an `effect fn`; mark signature `effect fn` or move I/O to the boundary |
| `E_MUT_CLOSURE_CAPTURE` | Closure tried to mutate an outer `let mut`; use a loop or pass/return updated values |
| `E_MUT_ALIAS` | Two `mut` arguments (or sibling mutation) share the same root local variable |
| `E_PRIVATE_ITEM` on `std::__os` | `std::__os` is internal to `std::*`; use `std::fs`, `std::net`, `std::time`, or `std::rand` |
| `AliasedHandleError` (exit `101`) | OS handle (`File`, socket, `ChildProcess`) had extra aliases when sent across threads |
| Parse error on `&&`, `\|\|`, `!`, `0u8`, `\|x\|` | Use `and`, `or`, `not`, typed bindings `let b: u8 = 0`, and `fn(x) { ... }` |
