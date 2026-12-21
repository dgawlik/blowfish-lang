# Flow 05: Concurrency, Bounded Mailboxes, `ask_timeout` & OS Handle Transfer

## Executive Brief

This document traces the complete cross-crate lifecycle of Blowfish's actor-style concurrency and OS handle model — from source syntax (`spawn(inbox, cap: N)` / `try_spawn`, `worker.ask_timeout`, `inbox.recv`, `reply.send`, and `std::fs` / `std::net` handles) through parsing, bidirectional type/effect inference, Perceus IR desugaring and verification, Cranelift lowering, and the `bf-rt` runtime thread, mailbox, transfer, and OS/TLS subsystems.

- **Crates Traversed:** `bf-syntax` $\rightarrow$ `bf-types` $\rightarrow$ `bf-hir` $\rightarrow$ `bf-ir` $\rightarrow$ `bf-codegen` $\rightarrow$ `bf-rt`.
- **Companion Component Docs:**
  - [bf-syntax](../components/frontend/bf-syntax.md)
  - [FFI, OS & Concurrency Type Checking](../components/types/ffi-os-concurrency-types.md)
  - [HIR-to-IR Lowering](../components/perceus-ir/hir-to-ir-lowering.md), [Borrow/RC/FBIP Passes](../components/perceus-ir/borrow-rc-fbip-passes.md), [IR & Verifier](../components/perceus-ir/ir-representation-and-verifier.md)
  - [Cranelift Codegen](../components/codegen/cranelift-codegen.md), [Layout & Runtime ABI](../components/codegen/layout-and-rt-abi.md)
  - [Memory, Biased RC & `TypeOps`](../components/runtime/memory-rc-weak-and-typeops.md), [Concurrency, OS, TLS & Archives](../components/runtime/concurrency-os-tls-and-archives.md)
  - [Stdlib Overview & OS Modules](../components/stdlib/overview-and-os-modules.md)

> [!IMPORTANT]
> **Five End-to-End Safety Invariants Enforced Across Stages:**
> 1. **Thread-confined `Inbox`:** `Inbox[M]` is non-RC (`dup_fn = None, drop_fn = None`). Capturing it in a closure or nested worker is rejected statically (`E_INBOX_ESCAPE` in `bf-types`), and any dynamic escape attempt traps `InboxEscapeError` in `bf_rt_mark_shared`.
> 2. **Effect propagation across `spawn`:** `bf-types` adds a call-graph edge from the spawning function to the lifted worker closure so OS/FFI effects executed on the worker thread propagate into the caller's inferred effect set and static capability audit.
> 3. **Exact `MarkShared` ordering:** `bf-ir::rc` emits any pre-`Dup` for live sender aliases *before* `MarkShared` and emits `MarkShared` immediately before the transferring `CtorCall(Concurrent(_))`. This lets `bf-ir::verify` detect same-block aliased OS handles at compile time (`E_ALIASED_HANDLE`) and guarantees local RC increments happen while single-threaded.
> 4. **Zero-copy unique transfer & strict OS handle exclusivity:** `bf_rt_mark_shared` promotes shared pure data graphs to atomic negative RC `-(2 * rc)` while leaving unique subgraphs (`header == 1`) untouched — and requires `internal_hits == rc` on every ancestor of an `Exclusive` OS handle (`Resource`), trapping `AliasedHandleError` if any external alias or `Weak` sidecar exists.
> 5. **Descriptor lifetime pinning (`WorkerLease`):** Every worker thread clones `Arc<WorkerLease>` (holding `TypeOpsArena` and any JIT FFI libraries) into its `Output` struct so detached threads and unclaimed return packets never read dangling `TypeOps` pointers.

---

## Concrete Walkthrough Program

The trace below follows a Blowfish program that opens a TLS stream (an `Exclusive` OS handle), moves it into a bounded mailbox worker via `try_spawn(inbox, cap: 8)`, performs a timed RPC via `worker.ask_timeout(250, ...)`, and joins the worker:

```blowfish
use std::net

type Req = [#Read(usize, Reply[[#Ok(Bytes) | #Err(Str)]]) | #Stop]

effect fn fetch_over_worker(addr: Str, ca: Bytes) -> [#Ok(Bytes) | #Err(Str)] {
    // 1. Acquire an Exclusive OS handle (Resource { header: +1, object: Some(Tls(...)) })
    let stream = match net::connect_tls(addr, 1000, ca) {
        #Ok(s) => s,
        #IoError(e) => return #Err(e),
        #Timeout => return #Err("connect timeout"),
    }

    // 2. Spawn bounded mailbox worker; `stream` is captured (moved, no later use in parent!)
    let worker = match try_spawn(inbox, cap: 8) {
        let mut total: usize = 0
        loop {
            match inbox.recv() {
                #Msg(#Read(n, reply)) => {
                    let res = match stream.read(n) {
                        #Ok(chunk) => { total = total + chunk.len(); #Ok(chunk) },
                        _ => #Err("read failed"),
                    }
                    let _ = reply.send(res)
                },
                #Msg(#Stop) => break,
                #Closed => break,
            }
        }
        let _ = stream.close()
        total
    } {
        #Ok(w) => w,
        #SpawnFailed(e) => return #Err(e),
    }

    // 3. Timed RPC: allocates one-shot Request/Reply, transfers msg, waits up to 250 ms
    let out = match worker.ask_timeout(250, fn(reply) { #Read(4096, reply) }) {
        #Ok(r) => r,
        #Timeout => #Err("rpc timeout"),
        #NoReply => #Err("worker dropped reply"),
        #Closed => #Err("mailbox closed"),
    }

    // 4. Shut down & join worker
    let _ = worker.send(#Stop)
    let _bytes_read = worker.join()
    out
}
```

> [!NOTE]
> **Two Negative Cases Covered Alongside the Happy Path:**
> - **Aliased OS handle:** If `fetch_over_worker` used `stream.local_addr()` *after* `try_spawn(...)`, `bf-ir::rc` would insert `Dup(stream)` before `MakeClosure` and `MarkShared(worker_closure)`. If used in the same basic block, `bf-ir::verify` rejects compilation with `E_ALIASED_HANDLE`; if kept alive across a branch or inside another container, `bf_rt_mark_shared` traps `AliasedHandleError` at runtime because `hits (1) != rc (2)`.
> - **Escaped `Inbox`:** If the worker wrote `let f = fn() { inbox.recv() }`, `bf-types::concurrency` sees that `inbox` inside `f` is not a local frame variable (`TypedExprKind::Local`) and rejects compilation with `E_INBOX_ESCAPE`.

---

## End-to-End Architecture & Runtime Sequence

### Compile-Time Pipeline Across Crates

```mermaid
flowchart TD
    S1["Stage 1: bf-syntax\nparse_spawn() -> ExprKind::Spawn"] --> S2["Stage 2: bf-types\ncheck_spawn() + concurrent_method()\nReverse Reply[?A], E_INBOX_ESCAPE, Effect edge"]
    S2 --> S3["Stage 3: bf-hir\nMonomorphized Closure + CtorOp::Concurrent\nHandleKind::is_exclusive()"]
    S3 --> S4A["Stage 4a: bf-ir::lower\nAskTimeout -> ReplyNew + CallIndirect + CtorCall"]
    S4A --> S4B["Stage 4b: bf-ir::borrow + bf-ir::rc\nPre-Dup live aliases -> MarkShared -> CtorCall"]
    S4B --> S4C["Stage 4c: bf-ir::verify\nCompile-time E_ALIASED_HANDLE scan"]
    S4C --> S5["Stage 5: bf-codegen\nWorker adapter thunk + MailOp dispatch\nWorkerLease::set((arena, guard))"]
    S5 --> S6["Stage 6: bf-rt\nconcurrency.rs + transfer.rs + os.rs/tls.rs"]
```

### Runtime Sequence: `try_spawn` + `ask_timeout` + `recv` + `reply.send` + `join`

```mermaid
sequenceDiagram
    participant Parent as "Parent Thread"
    participant RT as "bf-rt (concurrency + transfer)"
    participant MB as "Mailbox (cap=8, Mutex+Condvar)"
    participant Req as "Request (One-Shot Rendezvous)"
    participant Worker as "Worker OS Thread"

    Note over Parent: "1. Spawn with Exclusive `stream` capture"
    Parent->>RT: "bf_rt_mark_shared(&closure_env, env_ops)"
    Note over RT: "Phase 1 visit: stream (Resource, h=+1, hits=1)<br/>Phase 2 finish: hits==count -> stays positive (+1)"
    Parent->>RT: "bf_rt_conc_spawn(adapter, code, env, cap=8, ret_ops, out, fallible, lease, mailbox=1)"
    RT->>MB: "Arc::new(Mailbox::new(8))"
    RT->>Worker: "std::thread::Builder::spawn (clones Arc<WorkerLease>)"
    RT-->>Parent: "#Ok(Worker { header: -2, mailbox, join })"

    Note over Parent: "2. Timed RPC (worker.ask_timeout(250, builder))"
    Parent->>RT: "bf_rt_reply_new(worker, &waiter)"
    RT->>RT: "worker.check_self() (else DeadlockError)"
    RT->>Req: "Arc::new(Request { Pending })"
    RT-->>Parent: "Reply { header: -2, request } + raw waiter ptr"
    Parent->>Parent: "CallIndirect builder(reply) -> msg = #Read(4096, reply)"
    Parent->>RT: "bf_rt_mark_shared(&msg, msg_ops)"
    Parent->>RT: "bf_rt_conc_call(MailOp::AskTimeout, worker, &msg, msg_ops, ms=250, waiter, out, out_ops)"
    Note over RT: "Single shared deadline = Instant::now() + 250ms"
    RT->>MB: "Mailbox::send(Packet::take(msg), Until(deadline))"
    MB-->>Worker: "readable.notify_one()"
    RT->>Req: "Request::wait(Until(deadline))"

    Note over Worker: "3. Worker receives, reads TLS stream, replies"
    Worker->>MB: "bf_rt_conc_call(MailOp::Recv, inbox)"
    MB-->>Worker: "Packet::write -> #Msg(#Read(4096, reply))"
    Worker->>RT: "bf_rt_os_call(OsOp::Read, stream, 4096)"
    Worker->>RT: "bf_rt_mark_shared(&res, res_ops)"
    Worker->>Req: "bf_rt_conc_call(MailOp::Reply, reply, &res)"
    Req->>Req: "Pending -> Ready(pkt); changed.notify_one()"
    Req-->>Parent: "Request::wait: Ready -> Replied -> #Ok(res)"

    Note over Worker: "4. Shutdown & Join"
    Worker->>RT: "bf_rt_os_call(OsOp::Close, stream) [TLS close_notify]"
    Worker->>Worker: "adapter returns total -> drop(env) FIRST!"
    Worker->>RT: "bf_rt_mark_shared(&total, OPS_USIZE)"
    Worker->>MB: "Mailbox::close(drain=true) [drops pending outside mutex]"
    Worker-->>RT: "Output { value: Packet(total), _guard: Arc<WorkerLease> }"
    Parent->>RT: "bf_rt_conc_call(MailOp::Join, worker)"
    RT-->>Parent: "output.value.write(out) -> total"
```

### One-Shot `Request` / `Reply` & Transfer Header State Machines

```mermaid
stateDiagram-v2
    [*] --> Pending : "bf_rt_reply_new()"
    Pending --> Ready : "reply.send(pkt) -> #Ok(()) + notify_one"
    Pending --> Gone : "ask_timeout expires OR Mailbox::send fails"
    Pending --> NoReply : "Reply::drop() without sending + notify_one"
    Ready --> Replied : "Request::wait() moves pkt -> #Ok(val)"
    Gone --> Gone : "late reply.send() -> #CallerGone"
    NoReply --> NoReply : "Request::wait() -> #NoReply"
    Replied --> Replied : "second reply.send() -> #AlreadyReplied"
```

---

## Stage-by-Stage Cross-Crate Walkthrough

### Stage 1: Parsing & Contextual Re-Lexing (`bf-syntax`)

1. **Contextual `.spawn` / `::spawn` protection ([lexer.rs](../../crates/bf-syntax/src/lexer.rs#L8-L20)):** `spawn` and `try_spawn` are keywords (`TokenKind::KwSpawn`, `TokenKind::KwTrySpawn`), but `std::proc::spawn` and `proc.spawn` also use `spawn` as an identifier. After `filter_newlines` removes leading-dot newlines, `lexer::lex` rewrites any `KwSpawn` directly preceded by `Dot` or `ColonColon` into `Ident("spawn")`.
2. **Parsing `spawn` / `try_spawn` ([parser.rs](../../crates/bf-syntax/src/parser.rs#L2546-L2572)):**
   - Recognizes both `spawn { ... }` (fork-join, no mailbox) and `spawn(inbox)` / `try_spawn(inbox, cap: expr) { ... }`.
   - `cap` is a contextual identifier; any other key after the comma emits `E_SPAWN_CAP`.
   - Emits `ExprKind::Spawn { fallible, inbox: Option<Spanned<String>>, capacity: Option<Box<Expr>>, body: Block }` ([ast.rs](../../crates/bf-syntax/src/ast.rs#L525-L530)).

---

### Stage 2 & 3: Bidirectional Type Inference, `Inbox` Confinement & OS Handles (`bf-types`, `bf-hir`)

#### 1. `check_spawn` — Mailbox Inference & Worker Lifting

`TypeChecker::check_spawn` — [concurrency.rs](../../crates/bf-types/src/concurrency.rs#L35-L129):

1. Calls `require_concurrency(span)` (emitting `E_EFFECT_IN_PURE_FN` inside pure functions and recording `EffectTag::Conc`).
2. Checks optional `capacity` expression and coerces it to `usize`.
3. Resolves any expected contextual type `Thread[M, R]` (unwrapping `#Ok(Thread[M, R])` first when `fallible == true`). Otherwise allocates fresh type variables (`msg = Never` when `inbox` is absent; `msg = ?M` when present).
4. **Defaulting & Fork-Join Guard:**
   - If `inbox` is present, pushes `(msg, Ty::never())` onto `self.mailbox_defaults` so an unused mailbox defaults cleanly to `Never` instead of leaving an unconstrained type variable.
   - If `inbox` is absent and `msg` is not `Never`, emits `E_NO_MAILBOX`.
5. **Closure Synthesis & Effect Propagation:** Typechecks the worker body via `check_closure_expr` with signature `effect<e> fn([Inbox[msg, ()]]) -> ret`, then calls `record_call_edge(closure_fn_id, span)`. Because the worker closure is linked into the caller's call graph, all `net`/`fs`/`io`/`ffi` effects inside the worker propagate upward into `fetch_over_worker`'s inferred `EffectSet`.
6. Emits `TypedExprKind::CtorCall { op: CtorOp::Concurrent(ConcOp::Spawn { mailbox, fallible }), args: [cap?, worker_closure] }` returning `Thread[M, R]` (or `[#Ok(Thread[M, R]) | #SpawnFailed(Str)]`).

#### 2. `concurrent_method` — Reverse `Reply` Inference & `E_INBOX_ESCAPE`

`TypeChecker::local_inbox`, `TypeChecker::concurrent_method` — [concurrency.rs](../../crates/bf-types/src/concurrency.rs#L17-L23), [L131-L282](../../crates/bf-types/src/concurrency.rs#L131-L282):

```python
# bf-types/src/concurrency.rs#L131-L282 — Key invariants in concurrent_method
def concurrent_method(tc, recv: TypedExpr, method: str, args: list[Expr], span: Span):
    # 1. Reverse Reply inference: worker body is often checked BEFORE any caller calls `.ask()`.
    #    When `reply` is still an unconstrained Ty::Var and `.send(val)` is called on it,
    #    eagerly unify `recv.ty` with `Handle(Reply, fresh_answer_var, Unit)`!
    resolved = tc.subst.resolve(recv.ty)
    if isinstance(resolved, Ty.Var) and method == "send":
        ans = tc.subst.fresh_var()
        tc.unify(recv.ty, Ty.Handle(HandleKind.Reply, ans, Ty.unit()), span)
        resolved = tc.subst.resolve(recv.ty)

    kind, msg, ret = expect_handle(resolved)

    # 2. Thread-confined Inbox check: Inbox must be a direct Local in the CURRENT frame.
    #    Capturing `inbox` inside a closure turns it into a Capture/Field expr -> E_INBOX_ESCAPE.
    if kind == HandleKind.Inbox:
        if not isinstance(recv.kind, TypedExprKind.Local):
            tc.diags.error("E_INBOX_ESCAPE", "Inbox cannot escape its worker thread", span)
        if method not in ("recv", "try_recv", "recv_timeout"):
            tc.diags.error("E_INBOX_ESCAPE", "invalid operation on Inbox", span)

    # 3. `ask` / `ask_timeout`: typecheck builder `effect<e> fn(Reply[?A]) -> msg`,
    #    default unconstrained `?A` to `Unit`, and copy builder's effects into caller.
    if kind == HandleKind.Thread and method in ("ask", "ask_timeout"):
        ans = tc.subst.fresh_var()
        tc.mailbox_defaults.append((ans, Ty.unit()))
        builder_eff = tc.subst.fresh_effect_row_open()
        builder_sig = Ty.Fn(params=[Ty.Handle(Reply, ans, Unit)], ret=msg, effect=builder_eff)
        checked_builder = tc.check_expr(builder_arg, expected=builder_sig)
        tc.copy_effects_to_current_fn(builder_eff)
        # Return [#Ok(ans) | #Closed | #NoReply (| #Timeout)]
```

#### 3. OS Handle Exclusivity Classification (`bf-types/src/os.rs`, `bf-hir/src/lib.rs`)

- `std::net::connect_tls` ([net.bf](../../stdlib/net.bf#L76-L78)) delegates to `std::__os::net_tls_connect`, which passes `os_call`'s `std::`-only privacy gate ([os.rs](../../crates/bf-types/src/os.rs#L25-L34)) and returns `[#Ok(TcpStream) | #IoError(Str) | #Timeout]`.
- In `bf-hir`, every OS and concurrency handle is represented by `HandleKind` ([bf-hir/src/lib.rs](../../crates/bf-hir/src/lib.rs#L766-L785)):
  - **Exclusive OS handles** (`HandleKind::is_exclusive() == true`): `File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`.
  - **Concurrency handles** (`is_exclusive() == false`): `Thread`, `Reply` (born shared-immutable), `Inbox` (non-RC thread-confined).

---

### Stage 4: Perceus IR Desugaring, `MarkShared` Insertion & Compile-Time Alias Check (`bf-ir`)

#### 1. `Ask` / `AskTimeout` Desugaring (`bf-ir/src/lower.rs`)

`FnBuilder::lower_expr` (`HirExprKind::CtorCall`) — [lower.rs](../../crates/bf-ir/src/lower.rs#L1805-L1838):

`worker.ask_timeout(250, builder)` arrives from HIR as `CtorCall(AskTimeout, [worker, ms, builder_closure])`. `lower.rs` desugars it into three sequential IR instructions so `msg` becomes the **final `Owned` transferred operand**:

```text
// Before (HIR): CtorCall(AskTimeout, [%worker, %ms=250, %builder])
// After  (PreRc IR):
%reply, %waiter = reply_new %worker : Reply[[#Ok(Bytes) | #Err(Str)]], usize
%msg            = call_indirect %builder(%reply) -> Req
%out            = ctor_call @Concurrent(AskTimeout)(%worker, %ms, %waiter, %msg)
```

Because `IrInst::operand_uses` ([ir.rs](../../crates/bf-ir/src/ir.rs#L1395-L1415)) marks only the **last argument** of transferring `CtorOp::Concurrent` ops (`Spawn`, `Send`, `TrySend`, `Ask`, `AskTimeout`, `Reply`) as `ParamMode::Owned` (and `%worker`, `%ms`, `%waiter` as `Borrowed`), Pass 2 (`rc.rs`) knows with zero special cases that `%msg` is the exact transferred value.

#### 2. Exact `Dup` + `MarkShared` Insertion (`bf-ir/src/rc.rs`)

`insert_rc_in_function` — [rc.rs](../../crates/bf-ir/src/rc.rs#L220-L270):

When lowering a transferring instruction (e.g., `CtorCall(Spawn, [cap, worker_closure])` or `CtorCall(AskTimeout, [worker, ms, waiter, msg])`):
1. If the transferred value `v` is still live after the instruction (or borrowed), Step 3c emits `Dup(v)` **first** (incrementing local positive RC while still single-threaded). If `v` is dead after the instruction (like `stream` captured in `worker_closure` or `%msg` in `ask_timeout`), zero `Dup` is emitted — an exact move!
2. Immediately afterward — right before the `CtorCall` — Step 3c emits **`MarkShared { val: v, ty }`**:
   ```text
   // For try_spawn capturing `stream` (last use -> no Dup):
   %closure = make_closure @worker_fn(%stream)
   mark_shared %closure, fn(Inbox[Req]) -> usize
   %worker_res = ctor_call @Concurrent(Spawn{mailbox:true, fallible:true})(%cap_8, %closure)

   // For ask_timeout transferring %msg (last use -> no Dup):
   %reply, %waiter = reply_new %worker
   %msg = call_indirect %builder(%reply)
   mark_shared %msg, Req
   %out = ctor_call @Concurrent(AskTimeout)(%worker, %ms_250, %waiter, %msg)
   ```
3. Note also in `fbip.rs` ([fbip.rs](../../crates/bf-ir/src/fbip.rs#L118-L130)): `MarkShared`, `ReplyNew`, and `CtorCall(Concurrent(_))` are all **FBIP barriers** that flush `pending_drops`, preventing any suspended `DropReuse` token from crossing a thread transfer or rendezvous.

#### 3. Compile-Time `E_ALIASED_HANDLE` Verification (`bf-ir/src/verify.rs`)

`verify_function_at_pass` — [verify.rs](../../crates/bf-ir/src/verify.rs#L180-L212):

Whenever the verifier sees `MarkShared { val, ty }` at index `i_idx` in block `bb`:
1. Collects `roots = [(val, ty)]`. If `val` was defined by `MakeClosure { captures, .. }` in the same function, appends every `(cap_val, cap_ty)` to `roots` (catching OS handles captured by a spawned worker!).
2. For every root whose type is `IrType::Handle(k, ..)` with `k.is_exclusive()`, scans `bb.insts[i_idx + 2..]` (skipping `i_idx + 1`, which is the transferring `CtorCall` itself).
3. If any subsequent instruction in `bb` references that `ValueId`, verification fails immediately with `E_ALIASED_HANDLE` — catching obvious aliasing bugs before codegen even runs. Cross-block and container-nested aliases are caught dynamically by `bf_rt_mark_shared`.

---

### Stage 5: Worker Adapter Thunks, `WorkerLease` & `MailOp` Codegen (`bf-codegen`)

#### 1. Worker Entry Adapter Thunks (`bf-codegen/src/lib.rs`)

Internal Blowfish worker closures use `CallConv::Fast` (with flattened multi-value returns), whereas `bf_rt_conc_spawn` spawns a Rust OS thread invoking a uniform C-ABI function pointer `Entry = extern "C" fn(code: usize, env: usize, inbox: usize, out: *mut u8)`.

During `compile_module` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L1297-L1355)), `bf-codegen` scans all `ConcOp::Spawn` instructions and synthesizes one verified anonymous C-ABI adapter per distinct monomorphized worker closure type `IrType::Fn { params, ret }`:

```python
# Synthesized Cranelift worker adapter — crates/bf-codegen/src/lib.rs#L1318-L1354
# C ABI: extern "C" fn(code: ptr, env: ptr, inbox_or_0: ptr, out_packet: ptr)
def worker_adapter(code: ptr, env: ptr, inbox: ptr, out_packet: ptr) -> None:
    if len(params) == 0:  # Fork-join worker (no inbox)
        results = call_indirect(CallConv.Fast, code, [env])
    else:                 # Mailbox worker (1 param: Inbox[M])
        results = call_indirect(CallConv.Fast, code, [env, inbox])
    # Pack multi-value Fast return registers into the runtime Packet buffer
    store_val_to_mem(ret_ty, results, out_packet, offset=0)
```

#### 2. `Spawn`, `ReplyNew`, `MarkShared` & `MailOp` Lowering

In `lower_ir_function` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L2250-L2267), [L3449-L3553](../../crates/bf-codegen/src/lib.rs#L3449-L3553)):

| IR Instruction | Runtime Call Emitted | Key Marshaling Details |
|---|---|---|
| `MarkShared { val, ty }` | `bf_rt_mark_shared(slot_addr, ops(ty))` | Spills `val` to aligned stack slot; passes `TypeOps` descriptor. |
| `ReplyNew { dst, waiter, worker }` | `bf_rt_reply_new(worker, &waiter_slot) -> reply` | Loads `waiter: usize` out of stack slot after call. |
| `CtorCall(Spawn { mailbox, fallible })` | `bf_rt_conc_spawn(adapter_addr, fn_ptr, env_ptr, cap, ret_ops, out, fallible_ops_or_0, lease_ptr, has_mailbox)` | Default capacity is `64` when `mailbox == true` and no `cap:` expression was given; `0` for fork-join. Emits `Recipe::Lease` for `lease_ptr`. |
| `CtorCall(AskTimeout)` (and all other `ConcOp`s) | `bf_rt_conc_call(MailOp as i64, handle, input_slot, input_ops, ms, waiter, out, out_ops)` | Maps `ConcOp` 1:1 to `bf_rt::MailOp` (`0..=10`). Spills last operand (`msg` or `reply_val`) into a stack slot for `Send`/`TrySend`/`Ask`/`AskTimeout`/`Reply`. |

#### 3. Pinning Descriptors with `WorkerLease::set`

At the end of `compile_module` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L1218), [L1542](../../crates/bf-codegen/src/lib.rs#L1542)), codegen binds `(type_ops.arena, guard)` into `lease: Arc<bf_rt::WorkerLease>` via `lease.set(Box::new((type_ops.arena, guard)))`.
- In **JIT mode**, `Recipe::Lease` embeds `Arc::as_ptr(&lease)` as an immediate pointer constant, and `CompiledJit` retains `_lease: Arc<WorkerLease>`.
- In **AOT mode**, `NativeDescriptors::load` ([arena.rs](../../crates/bf-rt/src/arena.rs#L659-L678)) populates its own `Arc<WorkerLease>` once from `bf_program_metadata` and returns `Arc::as_ptr(&lease)` from `bf_native_descriptor(lease_idx)`.
- Every spawned thread clones `Arc<WorkerLease>` (`Arc::increment_strong_count(lease); Arc::from_raw(lease)` in [concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L355-L358)) and stores it inside `Output { value, _guard }`, so detached workers and unjoined return values never dangle.

---

### Stage 6: Runtime Mailbox, Graph Transfer & OS/TLS Handles (`bf-rt`)

#### 1. `Mailbox`, `Request`/`Reply` & `Worker` Execution (`bf-rt/src/concurrency.rs`)

- **Shared-immutable birth:** Both `Worker` (`Thread`) and `Reply` are allocated with `header: AtomicI64::new(-2)` (shared-immutable RC=1) ([concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L381), [L418](../../crates/bf-rt/src/concurrency.rs#L418)) so duplicating handles across threads always uses atomic CAS without needing a local-to-shared transition.
- **Bounded `Mailbox` backpressure & deadlock-free drain ([concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L79-L125)):**
  - `send` blocks on `writable` condvar while `!q.closed && q.messages.len() >= cap`; `recv` blocks on `readable` while `!q.closed && q.messages.is_empty()` and **drains remaining buffered messages** even after `closed == true` before returning `Err("Closed")`.
  - `close(drain)` sets `q.closed = true`, optionally moves `q.messages` out into a local `pending` queue, releases the mutex, calls `readable.notify_all()` and `writable.notify_all()`, and **drops `pending` outside the lock** so message destructors (e.g., dropping a `Worker` or `Reply`) cannot deadlock by re-entering another mailbox lock.
- **Unified deadline for `AskTimeout` ([concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L48-L77), [L453-L529](../../crates/bf-rt/src/concurrency.rs#L453-L529)):**
  - `Wait::timed(ms)` computes a single `Instant::now() + Duration::from_millis(ms)` deadline reused by *both* `worker.send(pkt, wait)` (mailbox full backpressure) and `caller.wait(wait)` (waiting for `Reply.send`).
  - If `worker.send` fails (`Closed` or `Timeout`), `bf_rt_conc_call` locks `caller.answer` and transitions `Answer::Pending -> Answer::Gone` so any `Reply` handle leaked by an effectful builder closure observes `#CallerGone`.
- **Worker return alias hygiene ([concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L359-L374)):**
  - Inside the spawned thread, after `entry(code, env.0, addr, value.addr())` returns, the runtime **explicitly calls `drop(env)` *before* `bf_rt_mark_shared(value.addr(), ret)`**. If the worker captured an `Exclusive` OS handle in `env` and returned it, dropping `env` first ensures the closure's snapshot does not look like an external alias.
  - Afterwards, `receiver.close(true)` drains unread messages outside the lock.

#### 2. Two-Phase Cross-Thread Graph Walker (`bf_rt_mark_shared` — `bf-rt/src/transfer.rs`)

`Transfer::visit` & `Transfer::finish` — [transfer.rs](../../crates/bf-rt/src/transfer.rs#L27-L273):

```python
# crates/bf-rt/src/transfer.rs#L27-L273 — Two-phase publication & exclusive handle check
@dataclass
class NodeRecord:
    count: i64             # Live positive header RC at visit time
    hits: i64              # Incoming edges discovered INSIDE this transferred graph
    parents: list[usize]   # Ancestor tracked addresses (usize.MAX if weak-observed!)
    exclusive: bool        # True if on the ancestor chain of an Exclusive OS handle

def bf_rt_mark_shared(slot: Ptr[u8], ops: TypeOps) -> None:
    t = Transfer(aliases={}, exclusive=[])

    # PHASE 1: Walk reachable object graph via TypeOps.trace (17 variants)
    t.visit(slot, ops, force=False, parent=0, from_weak=False)
    # Key rules inside t.visit():
    #   - Trace.Plain | Thread | Reply  -> leaf no-op
    #   - Trace.Inbox                   -> panic("InboxEscapeError")
    #   - Trace.Weak                    -> if local sidecar:
    #                                        dead obj -> negate weak_rc (Release)
    #                                        live obj -> visit(obj, force=True, from_weak=True)
    #   - Boxed object with header h:
    #       * h <= 0 and Trace.Exclusive       -> panic("AliasedHandleError")
    #       * h == 0                           -> immortal .rodata boundary (stop)
    #       * h < 0 and (h & 1) == 0           -> already shared inline boundary (stop)
    #       * h < 0 and (h & 1) != 0 (sidecar) -> if local sidecar (weak_rc > 0):
    #                                               negate strong_rc & weak_rc (Release),
    #                                               set force=True, parent=usize.MAX (poisons Exclusive!)
    #       * h == 1 and !force and !Exclusive -> FAST PATH: stay positive (+1), recurse children
    #       * h > 1 or force or Exclusive      -> record hit(obj, count=h, parent):
    #                                               if hits > 1 (DAG rejoin), return without re-recursing;
    #                                               else set parent=obj, force=True and recurse children
    #       * Trace.Exclusive                  -> t.exclusive.append(parent)  # `parent` is the Resource itself

    # PHASE 2a: Upward exclusive-chain verification
    # Every Exclusive OS handle AND every tracked ancestor above it must have zero external aliases!
    while t.exclusive:
        addr = t.exclusive.pop()
        if addr == 0:
            continue
        if addr == usize.MAX:
            panic("AliasedHandleError")        # Reachable under a Weak-observed sidecar!
        node = t.aliases[addr]
        if node.exclusive:
            continue
        if node.hits != node.count:
            panic("AliasedHandleError")        # External reference still lives on sender thread!
        node.exclusive = True
        t.exclusive.extend(node.parents)

    # PHASE 2b: Promote all non-exclusive tracked nodes to shared-immutable inline RC (-2 * count).
    # Exclusive-chain nodes remain POSITIVE so the receiving thread receives sole ownership!
    for addr, node in t.aliases.items():
        if not node.exclusive:
            write_i64(addr, checked_mul(node.count, -2, "RC overflow"))
```

> [!TIP]
> **Why Internal DAG Aliases Still Succeed for OS Handles:** Suppose a message is a tuple `(box_a, box_b)` where both boxes point to the same `Resource` (so `Resource.header == 2`), and the sender holds *no other reference* to `box_a`, `box_b`, or `Resource`. Phase 1 visits `Resource` twice from inside the transferred message (`hits == 2 == count`), and both `box_a` and `box_b` have `hits == 1 == count`. Phase 2a validates `hits == count` up both parent chains, marks all three `exclusive = True`, and transfers the entire DAG with positive RC — zero panic and zero data race! Conversely, if the sender retained one alias to `Resource`, `hits == 2 != count == 3`, and Phase 2a traps `AliasedHandleError` *before* Phase 2b mutates a single header.

#### 3. OS Handle (`Resource`) & Blocking TLS Lifecycle (`bf-rt/src/os.rs`, `tls.rs`)

OS handles (conceptually `BfHandle` in the runtime boundary, represented concretely by `#[repr(C)] pub(crate) struct Resource` in [os.rs](../../crates/bf-rt/src/os.rs#L35-L41)) wrap `Option<Object>` (`File | Tcp | Tls(Box<Tls>) | Listener | Udp | Process(Child)`) behind an ordinary positive Perceus `header: i64` starting at `+1` with `TypeOps { trace: Trace::Exclusive, ... }` ([concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L251-L288)):

1. **Creation (`net::connect_tls`):** `bf_rt_os_call(OsOp::TlsConnect, ...)` ([os.rs](../../crates/bf-rt/src/os.rs#L261-L265)) invokes `tls::Tls::connect(addr, ms, ca)` ([tls.rs](../../crates/bf-rt/src/tls.rs#L50-L81)):
   - Uses explicit `rustls::crypto::ring::default_provider()` (portable across MinGW/musl) with `alpn_protocols = [b"http/1.1"]`.
   - Extracts SNI `ServerName` from the original DNS host before resolving sockets; empty `ca` reuses a `OnceLock` default `webpki-roots` `ClientConfig`, while non-empty `ca` builds a fresh per-request `RootCertStore` (strict CA & session isolation).
   - Loops `conn.complete_io(&mut socket)` under both read/write timeouts (`ms`) until `is_handshaking()` is false, then wraps `Object::Tls(Box<Tls>)` inside `allocate(Resource { header: 1, object: Some(...) })`.
2. **Borrowed Operations & `File` Direct-to-RC Reads:**
   - Every handle method (`read`, `write`, `set_read_timeout`, `local_addr`, `close`, `wait`, `kill`) borrows `*mut Resource` without transferring RC ownership.
   - For `Object::File`, `read_buffer` ([os.rs](../../crates/bf-rt/src/os.rs#L65-L103)) allocates `BfBufHeader + cap` directly via fallible `try_alloc`, reads straight into `raw + 24`, and compacts short reads (`len == 0` -> `EMPTY_BUF_SENTINEL`, `len < cap / 4` -> compact copy).
3. **Explicit `Close` & Non-Blocking Drop:**
   - `OsOp::Close` ([os.rs](../../crates/bf-rt/src/os.rs#L387-L398)) executes `handle.object.take()`; for `Object::Tls`, calls `stream.close()` to send and flush a TLS `close_notify` alert before dropping the socket. Subsequent calls on the closed handle observe `object == None` -> `io::ErrorKind::NotConnected` -> `#Closed`.
   - When the final strong reference drops (`release_handle::<Resource>`, [concurrency.rs](../../crates/bf-rt/src/concurrency.rs#L240-L249)), `Resource::drop` ([os.rs](../../crates/bf-rt/src/os.rs#L42-L53)) checks `Object::Process(child)` via `child.try_wait()` and spawns a detached reaper thread if still running so Unix zombies never accumulate and drop never blocks.

---

## Cross-Crate Call-Stacks

### Call-Stack 1: Compile-Time Pipeline (`try_spawn` + `ask_timeout` + OS Handle)

```text
bf_cli::compile_file_at_pass                                    [../../crates/bf-cli/src/main.rs#L227-L295]
 ├─ bf_syntax::parse_source                                     [../../crates/bf-syntax/src/lib.rs#L11-L14]
 │   ├─ lexer::lex (filter_newlines + contextual .spawn rewrite)[../../crates/bf-syntax/src/lexer.rs#L8-L20]
 │   └─ Parser::parse_spawn -> ExprKind::Spawn                  [../../crates/bf-syntax/src/parser.rs#L2546-L2572]
 ├─ bf_types::check_modules                                     [../../crates/bf-types/src/lib.rs]
 │   ├─ os::os_call (std::__os privacy gate -> TcpStream)       [../../crates/bf-types/src/os.rs#L5-L189]
 │   ├─ concurrency::check_spawn                                [../../crates/bf-types/src/concurrency.rs#L35-L129]
 │   │   ├─ check_closure_expr(worker_sig: fn(Inbox[M]) -> R)   [../../crates/bf-types/src/concurrency.rs#L107]
 │   │   └─ record_call_edge(worker_fn_id)  (effect propagation)[../../crates/bf-types/src/concurrency.rs#L109]
 │   └─ concurrency::concurrent_method                          [../../crates/bf-types/src/concurrency.rs#L131-L282]
 │       ├─ reverse Reply[?A] unification on Ty::Var.send       [../../crates/bf-types/src/concurrency.rs#L144-L152]
 │       ├─ E_INBOX_ESCAPE check (!TypedExprKind::Local)        [../../crates/bf-types/src/concurrency.rs#L156-L162]
 │       └─ ask_timeout builder effect copy into caller         [../../crates/bf-types/src/concurrency.rs#L265]
 ├─ bf_ir::lower_program_to_pass                                [../../crates/bf-ir/src/lib.rs#L24-L41]
 │   ├─ lower::lower_program_pre_rc                             [../../crates/bf-ir/src/lower.rs#L29-L101]
 │   │   └─ AskTimeout -> ReplyNew + CallIndirect + CtorCall    [../../crates/bf-ir/src/lower.rs#L1805-L1838]
 │   ├─ borrow::infer_borrows                                   [../../crates/bf-ir/src/borrow.rs#L14-L131]
 │   ├─ rc::insert_rc (pre-Dup -> MarkShared -> CtorCall)       [../../crates/bf-ir/src/rc.rs#L16-L29]
 │   └─ fbip::optimize_fbip (MarkShared/ReplyNew/Conc barriers) [../../crates/bf-ir/src/fbip.rs#L118-L130]
 ├─ bf_ir::verify::verify_module_at_pass                        [../../crates/bf-ir/src/verify.rs#L42-L56]
 │   └─ MarkShared E_ALIASED_HANDLE intra-block scan            [../../crates/bf-ir/src/verify.rs#L180-L212]
 └─ bf_codegen::compile_module                                  [../../crates/bf-codegen/src/lib.rs#L1200-L1553]
     ├─ emit worker C-ABI -> Fast adapter thunks                [../../crates/bf-codegen/src/lib.rs#L1297-L1355]
     ├─ lower_ir_function: MarkShared / ReplyNew / Spawn / MailOp[../../crates/bf-codegen/src/lib.rs#L3449-L3553]
     └─ lease.set(Box::new((type_ops.arena, guard)))            [../../crates/bf-codegen/src/lib.rs#L1542]
```

### Call-Stack 2: Runtime `try_spawn` + `ask_timeout` + TLS Handle Transfer

```text
Parent Thread (CallConv::Fast `fetch_over_worker`)
 ├─ bf_rt::os::bf_rt_os_call(OsOp::TlsConnect, addr, 1000, ca)  [../../crates/bf-rt/src/os.rs#L261-L265]
 │   ├─ bf_rt::tls::Tls::connect(addr, 1000, ca)                [../../crates/bf-rt/src/tls.rs#L50-L81]
 │   │   └─ Tls::handshake (complete_io loop + ring + ALPN)     [../../crates/bf-rt/src/tls.rs#L94-L115]
 │   └─ concurrency::allocate(Resource { header: 1, Tls })      [../../crates/bf-rt/src/concurrency.rs#L232-L239]
 ├─ bf_rt::transfer::bf_rt_mark_shared(&closure, fn_ops)        [../../crates/bf-rt/src/transfer.rs#L264-L273]
 │   ├─ Transfer::visit (walks ClosureEnv -> Resource h=+1)     [../../crates/bf-rt/src/transfer.rs#L94-L262]
 │   └─ Transfer::finish (hits==count -> Exclusive stays +1)    [../../crates/bf-rt/src/transfer.rs#L61-L92]
 ├─ bf_rt::concurrency::bf_rt_conc_spawn(adapter, ..., lease)   [../../crates/bf-rt/src/concurrency.rs#L331-L403]
 │   ├─ Arc::new(Mailbox::new(8)) + clone Arc<WorkerLease>
 │   └─ std::thread::Builder::spawn  ─────────────────────────┐ (Worker OS Thread starts)
 ├─ bf_rt::concurrency::bf_rt_reply_new(worker, &waiter)        [../../crates/bf-rt/src/concurrency.rs#L408-L420]
 ├─ CallIndirect builder(reply) -> #Read(4096, reply)
 ├─ bf_rt::transfer::bf_rt_mark_shared(&msg, req_ops)           [../../crates/bf-rt/src/transfer.rs#L264-L273]
 └─ bf_rt::concurrency::bf_rt_conc_call(MailOp::AskTimeout, ..) [../../crates/bf-rt/src/concurrency.rs#L442-L532]
     ├─ Worker::send -> Mailbox::send(pkt, Until(deadline))     [../../crates/bf-rt/src/concurrency.rs#L95-L110]
     └─ Request::wait(Until(deadline))                          [../../crates/bf-rt/src/concurrency.rs#L160-L184]
                                                              │
Worker OS Thread <────────────────────────────────────────────┘
 ├─ worker_adapter(code, env, inbox_ptr, out_packet)            [../../crates/bf-codegen/src/lib.rs#L1318-L1354]
 │   ├─ bf_rt_conc_call(MailOp::Recv, inbox_ptr)                [../../crates/bf-rt/src/concurrency.rs#L469]
 │   ├─ bf_rt_os_call(OsOp::Read, stream, 4096)                 [../../crates/bf-rt/src/os.rs#L365-L386]
 │   ├─ bf_rt_mark_shared(&res, res_ops)                        [../../crates/bf-rt/src/transfer.rs#L264-L273]
 │   ├─ bf_rt_conc_call(MailOp::Reply, reply, &res)             [../../crates/bf-rt/src/concurrency.rs#L470-L477]
 │   └─ bf_rt_os_call(OsOp::Close, stream) -> tls.close()       [../../crates/bf-rt/src/os.rs#L387-L398]
 ├─ drop(env)  (release captured env BEFORE outgoing alias scan)[../../crates/bf-rt/src/concurrency.rs#L366]
 ├─ bf_rt_mark_shared(value.addr(), ret_ops)                    [../../crates/bf-rt/src/concurrency.rs#L367]
 └─ Mailbox::close(drain=true) (drops pending outside mutex)    [../../crates/bf-rt/src/concurrency.rs#L86-L94]
```
