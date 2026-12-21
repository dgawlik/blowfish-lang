# FFI, OS Primitives & Concurrency Type Checking (`bf-types::{ffi, os, concurrency}`)

## Executive Brief

Three focused validation modules in `bf-types` enforce Blowfish's safety, ABI, capability, and thread-confinement invariants before monomorphization:

1. **`ffi.rs`:** Validates `#[repr(C)]` nominal layouts and `extern "C"` / `extern "rust"` function signatures so Cranelift and the Rust bridge never observe unsupported or cyclic layouts.
2. **`os.rs`:** Typechecks built-in OS primitives (`io`, `fs`, `net`, `proc`, `time`, `rand`) and OS handle methods (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`), gates internal `std::__os` helpers, constructs exact result variant types, and lifts first-class OS function references into capture-free closures.
3. **`concurrency.rs`:** Typechecks `spawn` / `try_spawn` worker creation, infers mailbox message and reply types bidirectionally (including reverse inference from `reply.send`), enforces thread-confined `Inbox` semantics (`E_INBOX_ESCAPE`), and validates `Thread` / `Inbox` / `Reply` operations.

- **Critical Invariants:**
  1. **Nominal identity in FFI:** `repr(C)` is checked on nominal definitions before monomorphization; structural equality does not confer C ABI eligibility.
  2. **Strict `std::__os` privacy boundary:** Only modules whose full name starts with `"std::"` may invoke `std::__os::*` (including `tls_connect` and `tls_accept`).
  3. **Thread-confined `Inbox`:** An `Inbox` handle may only be used as a direct local variable (`TypedExprKind::Local`); capturing it in a closure or nested worker is a compile error (`E_INBOX_ESCAPE`).
  4. **Mailbox defaulting:** Unconstrained mailbox message types default to `Never`; unconstrained `ask` reply types default to `Unit` via `self.mailbox_defaults`.

---

## 1. Foreign Function Interface Validation (`ffi.rs`)

### Data Extraction

- `TypeChecker::foreign(fn_idx)` ([ffi.rs](../../../crates/bf-types/src/ffi.rs#L5-L23)): Locates the AST `Item::Fn` matching `sig.span` (ignoring closures) and extracts `ForeignSig { symbol, export, source, refs }`.
- `TypeChecker::repr_c(def_id)` ([ffi.rs](../../../crates/bf-types/src/ffi.rs#L24-L30)): Checks whether the AST `Item::Type` for `NominalDefId` carries `repr_c == true`.

### Recursive ABI Type Eligibility (`abi_type`)

`TypeChecker::abi_type` — [ffi.rs](../../../crates/bf-types/src/ffi.rs#L31-L66)

| Blowfish `Ty` | `extern "C"` (`rust=False`) | `extern "rust"` (`rust=True`) | Constraints |
|---|---|---|---|
| `Int(_)`, `Float(_)`, `Bool`, `RawPtr(_)` | Allowed | Allowed | Direct register/scalar ABI |
| `Str`, `Bytes`, `Char`, `Unit` | Rejected (`Unit` allowed as return only) | Allowed | Passed via Blowfish/Rust bridge |
| `Nullable(V)` | Only `Nullable(RawPtr(_))` | Any `abi_type(V, rust=True)` | C uses null pointer niche only |
| `Array(V, Concrete(n))` | Allowed if `n > 0` and `abi_type(V, False)` | Allowed if `n > 0` and `abi_type(V, False)` | Inline fixed C array; elements must be C-ABI-valid |
| `Nominal { def_id, .. }` | Allowed if `repr(C)` non-recursive non-empty record of non-optional C-ABI fields | Same (`abi_type` recurses with `rust=False` on fields) | Cycle-checked via backtracking `seen: set[NominalDefId]` |
| Closed `Variant { Ok(T), Err(E) }` | Rejected | Allowed if both `T`, `E` are `rust=True` ABI-valid | Maps to Rust `Result<T, E>` |
| All other types (`Vec`, `Map`, closures, `dyn`, open rows/variants, generics) | Rejected | Rejected | Emits `E_FFI_TYPE` / `E_REPR_C` |

```python
def abi_type(ty: Ty, rust: bool, seen: set[NominalDefId]) -> bool:
    match ty:
        case Ty.Concrete(Int | Float | Bool | RawPtr):
            return True
        case Ty.Concrete(Str | Bytes | Char | Unit):
            return rust
        case Ty.Nullable(inner):
            return abi_type(inner, True, seen) if rust else isinstance(inner, Ty.Concrete(RawPtr))
        case Ty.Array(elem, ConstDim.Concrete(n)):
            return n > 0 and abi_type(elem, False, seen)
        case Ty.Nominal(def_id) if repr_c(def_id) and def_id not in seen:
            seen.add(def_id)
            body = nominal_defs[def_id].body
            ok = (
                isinstance(body, NominalBodyKind.Record)
                and len(body.fields) > 0
                and all(not f.optional and abi_type(f.ty, False, seen) for f in body.fields.values())
            )
            seen.remove(def_id)  # Backtrack so DAG reuse of the same repr(C) struct is allowed
            return ok
        case Ty.Variant(arms, open_var=None) if rust:
            return (
                len(arms) == 2
                and all(k in arms and len(arms[k]) == 1 and abi_type(arms[k][0], True, seen)
                        for k in ("Ok", "Err"))
            )
        case _:
            return False
```

### Declaration Validators

- `validate_repr` ([ffi.rs](../../../crates/bf-types/src/ffi.rs#L67-L84)): Rejects `#[repr(C)]` types that have any `type_params` or fail `abi_type(..., rust=False)` with `E_REPR_C`.
- `validate_foreign` ([ffi.rs](../../../crates/bf-types/src/ffi.rs#L85-L121)):
  - On non-extern functions: rejects any `ref` parameters (`E_FFI_REF`).
  - On extern functions: rejects generic `type_params`, `assoc_type`, unannotated parameters, parameters marked both `ref` and `mut`, and invalid `source` library names (must be non-empty ASCII `[A-Za-z0-9_-]+`) with `E_FFI_SIGNATURE`.
  - Validates all parameter types and return type (allowing `Ty::unit()` as return even for `extern "C"`) via `abi_type(..., rust = (ext.abi == "rust"))`, emitting `E_FFI_TYPE` on failure.

---

## 2. OS Primitives & First-Class Lifting (`os.rs`)

### `std::__os` Privacy Gate & Operation Dispatch

`TypeChecker::os_call` — [os.rs](../../../crates/bf-types/src/os.rs#L5-L189)

When a call targets module `"__os"`, `os_call` enforces that the current module name begins with `"std::"`. Violating callers receive `E_PRIVATE_ITEM` and a placeholder `UnitLit` with a fresh type variable. Otherwise, the symbol name is split on the first `_` into `(eff_mod, eff_name)` (e.g., `std::__os::net_tls_connect` -> `("net", "tls_connect")`).

> [!IMPORTANT]
> `net::tls_connect` and `net::tls_accept` are additionally guarded by `if module == "__os"`, preventing user code from calling raw TLS socket primitives directly outside the `std::*` wrappers.

#### Complete Operation & Effect Matrix

| Module / Receiver | Function(s) | `OsOp` | Args | Payload (`value`) | Effect | Result Variant |
|---|---|---|---|---|---|---|
| `io` | `env_get` | `Env` | `(Str)` | `Str` | `io` | `#Ok \| #IoError \| #NotFound` |
| `io` | `read_line`, `stdin` | `ReadLine` | `()` | `Str` | `io` | `#Ok \| #IoError` |
| `io` | `print`, `stdout` / `eprint`, `stderr` | `Print` / `Eprint` | `(Str)` | `Unit` | `io` | `#Ok \| #IoError` |
| `fs` | `read_text` / `read`, `read_bytes` | `ReadText` / `ReadBytes` | `(Str)` | `Str` / `Bytes` | `fs` | `#Ok \| #IoError \| #NotFound` |
| `fs` | `write_text`, `append`, `append_text` | `WriteText` / `AppendText` | `(Str, Str)` | `Unit` | `fs` | `#Ok \| #IoError` |
| `fs` | `write`, `write_bytes` | `WriteBytes` | `(Str, Bytes)` | `Unit` | `fs` | `#Ok \| #IoError` |
| `fs` | `open` / `create` | `Open` / `Create` | `(Str)` | `File` | `fs` | `Open`: `+#NotFound`; `Create`: `#Ok \| #IoError` |
| `fs` | `delete`, `remove` / `rename` | `Delete` / `Rename` | `(Str)` / `(Str, Str)` | `Unit` | `fs` | `#Ok \| #IoError \| #NotFound` |
| `fs` | `list`, `read_dir` / `stat` | `List` / `Stat` | `(Str)` | `Vec[Str]` / `u64` | `fs` | `#Ok \| #IoError \| #NotFound` |
| `fs` | `mkdir`, `create_dir` | `Mkdir` | `(Str)` | `Unit` | `fs` | `#Ok \| #IoError` |
| `fs` | `exists` | `Exists` | `(Str)` | `Bool` | `fs` | Bare `Bool` (infallible) |
| `net` | `dns`, `resolve` | `Dns` | `(Str)` | `Vec[Str]` | `net` | `#Ok \| #IoError` |
| `net` | `connect`, `tcp_connect` | `Connect` | `(Str)` | `TcpStream` | `net` | `#Ok \| #IoError \| #Timeout` |
| `__os` (`net`) | `tls_connect` | `TlsConnect` | `(Str, u64, Bytes)` | `TcpStream` | `net` | `#Ok \| #IoError \| #Timeout` |
| `__os` (`net`) | `tls_accept` | `TlsAccept` | `(TcpListener, Bytes, Bytes)` | `TcpStream` | `net` | `#Ok \| #IoError \| #Timeout \| #Closed` |
| `net` | `bind`, `tcp_bind` / `udp_bind` | `Bind` / `UdpBind` | `(Str)` | `TcpListener` / `UdpSocket` | `net` | `#Ok \| #IoError` |
| `net` | `send_to` | `SendTo` | `(UdpSocket, Str, Bytes)` | `usize` | `net` | `#Ok \| #IoError \| #Timeout \| #Closed` |
| `proc` | `spawn` | `Spawn` | `(Str)` or `(Str, Vec[Str])` | `ChildProcess` | `proc` | `#Ok \| #IoError \| #NotFound` |
| `time` | `now`, `now_ms` / `monotonic`, `monotonic_ms` | `Now` / `Monotonic` | `()` | `u64` | `time` | Bare `u64` (infallible) |
| `time` | `sleep`, `sleep_ms` | `Sleep` | `(u64)` | `Unit` | `time` | Bare `Unit` (infallible) |
| `rand` | `u64` / `fill`, `bytes` | `Random` / `Fill` | `()` / `(usize)` | `u64` / `Bytes` | `rand` | `Random`: bare `u64`; `Fill`: `#Ok \| #IoError` |
| `TcpListener` | `.accept()` | `Accept` | `()` | `TcpStream` | `net` | `#Ok \| #IoError \| #Timeout \| #Closed` |
| `TcpStream \| TcpListener \| UdpSocket` | `.local_addr()` | `LocalAddr` | `()` | `Str` | `net` | `#Ok \| #IoError \| #Closed` |
| `File \| TcpStream` | `.read(n)` / `.write(b)` | `Read` / `Write` | `(usize)` / `(Bytes)` | `Bytes` / `Unit` | `fs` / `net` | `#Ok \| #IoError \| #Timeout \| #Closed` |
| `TcpStream \| UdpSocket` | `.set_read_timeout(ms)` | `Timeout` | `(u64)` | `Unit` | `net` | `#Ok \| #IoError \| #Closed` |
| `UdpSocket` | `.send_to(addr, b)` / `.recv_from(n)`, `.recv(n)` | `SendTo` / `RecvFrom` | `(Str, Bytes)` / `(usize)` | `usize` / `Bytes` | `net` | `#Ok \| #IoError \| #Timeout \| #Closed` |
| Any OS Handle | `.close()` | `Close` | `()` | `Unit` | handle tag | `#Ok \| #IoError \| #Closed` |
| `ChildProcess` | `.wait()` / `.kill()` | `Wait` / `Kill` | `()` | `i64` / `Unit` | `proc` | `#Ok \| #IoError \| #Closed` |

Every call checks `cur_is_effectful()` (`E_EFFECT_IN_PURE_FN`), records the direct `EffectTag`, rejects `mut` arguments, checks arity, coerces arguments, and emits `TypedExprKind::CtorCall { op: CtorOp::Os(op), args }`.

### First-Class OS Function Lifting (`os_reference`)

`TypeChecker::os_reference` — [os.rs](../../../crates/bf-types/src/os.rs#L192-L271)

When an OS builtin is used as a first-class value (e.g., passed to a higher-order function as `std::fs::read_text`, `fs.read_text`, `fs::read_text`, or an imported identifier), `os_reference` synthesizes an eta-expanded, capture-free effectful closure:

```python
# Synthesized AST for `std::io::print` used as a first-class function value:
# effect fn(__arg0) { std::io::print(__arg0) }
```

Two bypass rules prevent shadowing real code:
1. Any matching lexical local binding shadows the OS module/item (`lookup_any_lexical_readonly`).
2. If `std::<m>` is loaded as a real `.bf` Blowfish module (`mod_by_name.contains_key("std::<m>")`), `os_reference` returns `None` so the expression resolves directly to the compiled Blowfish function.

---

## 3. Concurrency, Mailboxes & `Inbox` Confinement (`concurrency.rs`)

### Worker Creation & Bidirectional Mailbox Inference (`check_spawn`)

`TypeChecker::check_spawn` — [concurrency.rs](../../../crates/bf-types/src/concurrency.rs#L35-L129)

A worker is lowered during typechecking into a lifted effectful closure taking 0 params (fork-join) or 1 param (`Inbox[M, ()]`):

```mermaid
flowchart LR
    E["Expected type (optional)"] --> U{"fallible?"}
    U -- "Yes" --> W["Unwrap #Ok(Thread[M, R])"]
    U -- "No" --> D["Use Thread[M, R] directly"]
    W --> V["Extract (msg, ret) or allocate fresh vars"]
    D --> V
    V --> M{"inbox param present?"}
    M -- "Yes" --> D1["mailbox_defaults.push((msg, Never))\nWorker param: Inbox[msg, ()]"]
    M -- "No" --> D2["Verify msg == Never (else E_NO_MAILBOX)\nWorker params: []"]
    D1 --> C["check_closure_expr(effect, params, body, sig)"]
    D2 --> C
    C --> G["record_call_edge(closure_fn_id)\nEmit CtorOp::Concurrent(Spawn { mailbox, fallible })"]
```

```python
def check_spawn(fallible, inbox, capacity, body, expected, span) -> TypedExpr:
    require_concurrency(span)  # E_EFFECT_IN_PURE_FN if pure; records EffectTag::Conc
    args = []
    if capacity is not None:
        args.append((coerce(check_expr(capacity, Usize), Usize), Usize))

    ctx = subst.resolve(expected) if expected else None
    if fallible and isinstance(ctx, Ty.Variant):
        ctx = ctx.arms.get("Ok", [None])[0]

    if isinstance(ctx, Ty.Handle) and ctx.kind == HandleKind.Thread:
        msg, ret = ctx.msg, ctx.ret
    else:
        msg = subst.fresh_var() if inbox is not None else Ty.never()
        ret = subst.fresh_var()

    if inbox is not None:
        mailbox_defaults.append((msg, Ty.never()))
    elif not is_never(msg):
        diags.error("E_NO_MAILBOX", "fork-join workers have message type Never", span)

    worker_sig = Ty.Fn(
        params=[Ty.Handle(Inbox, msg, Unit)] if inbox else [],
        ret=ret,
        inout=False,
        effect=subst.fresh_effect_row_open(EffectSet()),
    )
    worker = check_closure_expr(effect=open_effect, params=inbox_param, body=body, expected=worker_sig)
    if isinstance(worker.kind, MakeClosure):
        record_call_edge(worker.fn_id, span)  # Propagates worker effects to spawning caller!

    thread_ty = Ty.Handle(Thread, msg, ret)
    out_ty = Ty.ok_err(thread_ty, "SpawnFailed", Str) if fallible else thread_ty
    return TypedExpr(CtorCall(Concurrent(Spawn(mailbox=inbox is not None, fallible=fallible)), args + [worker]), out_ty)
```

> [!WARNING]
> **Effect propagation across `spawn`:** `record_call_edge(worker.fn_id, span)` connects the spawning function to the worker closure's `FnId` in the call graph so any OS/FFI effects executed inside the spawned worker are visible in the caller's inferred effect set (and capability audit).

### Thread-Confined `Inbox` & Reverse `Reply` Inference (`concurrent_method`)

`TypeChecker::local_inbox`, `TypeChecker::concurrent_method` — [concurrency.rs](../../../crates/bf-types/src/concurrency.rs#L17-L23), [concurrency.rs](../../../crates/bf-types/src/concurrency.rs#L131-L282)

Two subtle invariants govern mailbox method resolution:

1. **Reverse inference for `reply.send(val)`** ([concurrency.rs](../../../crates/bf-types/src/concurrency.rs#L142-L152)): Inside a worker handling `#Msg(#Request(req, reply))`, the worker body is often typechecked *before* any caller invokes `thread.ask(...)`. If `recv.ty` is still an unconstrained `Ty::Var(_)` and the method name is `"send"`, `concurrent_method` eagerly unifies `recv.ty` with `Handle(Reply, fresh_answer_var, Unit)` so `reply.send(val)` constrains the reply payload immediately.
2. **Thread-confined `Inbox` enforcement** ([concurrency.rs](../../../crates/bf-types/src/concurrency.rs#L156-L162)):
   - `local_inbox(expr)` checks that an identifier refers to a binding in the **current function's local frame** (`lookup_local_readonly`, excluding outer captures) whose type resolves to `HandleKind::Inbox`.
   - In `concurrent_method`, if `kind == HandleKind::Inbox` and `recv.kind` is not `TypedExprKind::Local(..)` (for example, a captured upvalue or field projection), `E_INBOX_ESCAPE` is emitted immediately. Calling any non-receive method on an `Inbox` also raises `E_INBOX_ESCAPE`.

#### Mailbox & Handle Operations

| Handle | Method | `ConcOp` | Extra Args | Return Type | Extra Rules |
|---|---|---|---|---|---|
| `Thread[M, R]` | `send(m)` | `Send` | `(M)` | `#Ok(()) \| #Closed` | Error `E_NO_MAILBOX` if `M == Never` |
| `Thread[M, R]` | `try_send(m)` | `TrySend` | `(M)` | `#Ok(()) \| #Closed \| #Full` | Error `E_NO_MAILBOX` if `M == Never` |
| `Thread[M, R]` | `ask(builder)` | `Ask` | `(effect<e> fn(Reply[A]) -> M)` | `#Ok(A) \| #Closed \| #NoReply` | Defaults `A` to `Unit`; copies builder's effects into caller |
| `Thread[M, R]` | `ask_timeout(ms, builder)` | `AskTimeout` | `(u64, effect<e> fn(Reply[A]) -> M)` | `#Ok(A) \| #Closed \| #NoReply \| #Timeout` | Same as `ask` |
| `Thread[M, R]` | `close()` | `Close` | `()` | `Unit` | — |
| `Thread[M, R]` | `join()` | `Join` | `()` | `R` | — |
| `Thread[M, R]` | `try_join()` | `TryJoin` | `()` | `#Ok(R) \| #AlreadyJoined` | — |
| `Reply[A]` | `send(a)` | `Reply` | `(A)` | `#Ok(()) \| #AlreadyReplied \| #CallerGone` | Supports reverse `Ty::Var` unification |
| `Inbox[M]` | `recv()` | `Recv` | `()` | `#Msg(M) \| #Closed` | Must be `TypedExprKind::Local` (`E_INBOX_ESCAPE`) |
| `Inbox[M]` | `try_recv()` | `TryRecv` | `()` | `#Msg(M) \| #Closed \| #Empty` | Must be `TypedExprKind::Local` |
| `Inbox[M]` | `recv_timeout(ms)` | `RecvTimeout` | `(u64)` | `#Msg(M) \| #Closed \| #Timeout` | Must be `TypedExprKind::Local` |

---

## Key Call-Stack Traces

```text
# FFI validation (during module typechecking)
bf_types::TypeChecker::check_program
 ├─ ffi::validate_repr(type_decl, nominal_def_id)             [ffi.rs:67]
 │   └─ ffi::abi_type(nominal_ty, rust=false, seen)           [ffi.rs:31]
 └─ ffi::validate_foreign(fn_decl, fn_idx)                    [ffi.rs:85]
     └─ ffi::abi_type(param_or_ret_ty, rust, seen)            [ffi.rs:31]

# OS call & first-class OS value lifting
bf_types::TypeChecker::check_expr
 ├─ os::os_call(module, name, receiver, args, span)           [os.rs:5]
 │   ├─ std::__os privacy gate (starts_with("std::"))         [os.rs:25]
 │   └─ emit TypedExprKind::CtorCall(CtorOp::Os(op))          [os.rs:182]
 └─ os::os_reference(expr, expected)                          [os.rs:192]
     └─ synthesize eta closure -> check_closure_expr          [os.rs:269]

# Spawn & mailbox method call
bf_types::TypeChecker::check_expr
 ├─ concurrency::check_spawn(fallible, inbox, cap, body, ...) [concurrency.rs:35]
 │   ├─ check_closure_expr(worker_sig)                        [concurrency.rs:107]
 │   └─ record_call_edge(worker_fn_id)                        [concurrency.rs:109]
 └─ concurrency::concurrent_method(recv, name, targs, args)   [concurrency.rs:131]
     ├─ reverse-infer Reply[?A] on Ty::Var.send               [concurrency.rs:144]
     ├─ thread-confinement check (!Local -> E_INBOX_ESCAPE)   [concurrency.rs:156]
     └─ propagate Ask builder closure effects to caller       [concurrency.rs:265]
```
