# Concurrency, Cross-Thread Transfer, OS, TLS & Runtime Archives

## Executive Brief

This document covers Blowfish's thread/mailbox concurrency runtime, cross-thread RC graph publication, OS handle layer, blocking TLS transport, Rust/C FFI bridge vtable, and the two precompiled staticlib archive crates used by native AOT builds:

- **[`concurrency.rs`](../../../crates/bf-rt/src/concurrency.rs)**: actor-style OS threads (`Worker`), bounded mutex/condvar `Mailbox`, one-shot request/reply rendezvous (`Request`/`Reply`), type-erased `Packet` ownership, and `WorkerLease` descriptor lifetime pinning.
- **[`transfer.rs`](../../../crates/bf-rt/src/transfer.rs)**: two-phase `bf_rt_mark_shared` graph walker promoting local Perceus RC graphs to shared-immutable atomic RC while rejecting escaped `Inbox` handles (`InboxEscapeError`) and externally aliased OS handles (`AliasedHandleError`).
- **[`os.rs`](../../../crates/bf-rt/src/os.rs)**: refcounted `Resource` handles (files, TCP/TLS streams, listeners, UDP sockets, child processes), zombie-free child reaping, direct-to-RC-buffer file reads, and `bf_rt_os_call` error-tag dispatch.
- **[`tls.rs`](../../../crates/bf-rt/src/tls.rs)**: blocking TLS 1.2/1.3 transport over `rustls` + `ring` + `webpki-roots` with `http/1.1` ALPN, SNI hostname verification, and per-request private CA isolation.
- **[`ffi_api.rs`](../../../crates/bf-rt/src/ffi_api.rs)**: C-layout `BfRtVtable`, `BfStr`, `BfBytes`, and `BfResult<T, E>` definitions shared verbatim with generated Rust FFI bridge crates.
- **[`bf-standalone/src/lib.rs`](../../../crates/bf-standalone/src/lib.rs)** & **[`bf-staticlib/src/lib.rs`](../../../crates/bf-staticlib/src/lib.rs)**: precompiled `staticlib` archives packaging `bf-rt` and `bf_native_descriptor` with or without C `main` startup code.

> [!IMPORTANT]
> **Critical Concurrency & Transfer Invariants:**
> 1. `Worker` (`Thread`) and `Reply` handles are born shared-immutable (`header = -2`). `Inbox` handles are non-RC raw pointers (`dup_fn = None, drop_fn = None`), strictly thread-confined to the spawning worker (`InboxEscapeError` on transfer).
> 2. `Mailbox::close(drain)` **always drops drained packets outside the mailbox mutex** because message destructors can themselves close other mailboxes.
> 3. Before calling `bf_rt_mark_shared` on a worker's return value, the worker drops its captured closure `env` first so local snapshots do not falsely count as external aliases on returned `Exclusive` OS handles.
> 4. Every worker holds an `Arc<WorkerLease>` inside its `Output` struct so the `TypeOpsArena` outlives detached threads and unclaimed return packets.

---

## 1. Bounded Mailboxes, `Thread`, `Inbox` & `Reply`

Source: [`crates/bf-rt/src/concurrency.rs`](../../../crates/bf-rt/src/concurrency.rs#L1-L533)

### Type-Erased Value Ownership (`Packet`) & Deadline Helper (`Wait`)

- **`Packet` ([`concurrency.rs:11-45`](../../../crates/bf-rt/src/concurrency.rs#L11-L45)):** Stores an inline Blowfish value in a 16-byte-aligned `Vec<u128>` (`ops.size.div_ceil(16).max(1)` words) paired with `ops: Option<&'static TypeOps>`. `Packet::take` bitwise-moves the inline bytes from the sender; `Packet::write` clears `self.ops` and moves the bytes into the receiver's output slot. If a `Packet` is dropped without being consumed (closed mailbox, timeout, abandoned worker return value), `Drop` invokes `ops.drop_elem(self.addr())`—guaranteeing exact Perceus cleanup with zero leaks.
- **`Wait` ([`concurrency.rs:48-77`](../../../crates/bf-rt/src/concurrency.rs#L48-L77)):** Unified waiting mode (`Block`, `Poll`, `Until(Instant)`). For `AskTimeout`, a **single absolute `Instant` deadline** governs both mailbox backpressure during send *and* waiting for the peer's reply. Both `Mailbox` and `Request` inspect their predicate *before* sleeping or reporting timeout (so a `0 ms` timeout still succeeds if immediately ready).

### Bounded `Mailbox` Protocol

```python
# Source: crates/bf-rt/src/concurrency.rs#L79-L125
@dataclass
class Mailbox:
    cap: usize
    queue: Mutex[Queue]    # Queue { closed: bool, messages: VecDeque[Packet] }
    readable: Condvar
    writable: Condvar

def mailbox_close(mb: Mailbox, drain: bool) -> None:
    with mb.queue.lock() as q:
        q.closed = True
        pending = take(q.messages) if drain else None
    # Wake all blocked senders and receivers AFTER releasing mutex
    mb.readable.notify_all()
    mb.writable.notify_all()
    # CRITICAL: run Packet destructors OUTSIDE the lock (destructors may close other mailboxes!)
    drop(pending)

def mailbox_send(mb: Mailbox, pkt: Packet, wait: Wait) -> Result[None, str]:
    with mb.queue.lock() as q:
        while not q.closed and len(q.messages) >= mb.cap:
            q = wait.sleep(mb.writable, q, poll_err="Full")  # may return Err("Full" | "Timeout")
        if q.closed:
            return Err("Closed")
        q.messages.push_back(pkt)
        mb.readable.notify_one()
        return Ok(None)

def mailbox_recv(mb: Mailbox, wait: Wait) -> Result[Packet, str]:
    with mb.queue.lock() as q:
        while not q.closed and len(q.messages) == 0:
            q = wait.sleep(mb.readable, q, poll_err="Empty") # may return Err("Empty" | "Timeout")
        # Even when closed, drain remaining queued messages before returning "Closed"!
        if len(q.messages) == 0:
            return Err("Closed")
        msg = q.messages.pop_front()
        mb.writable.notify_one()
        return Ok(msg)
```

### One-Shot `Request` / `Reply` Rendezvous State Machine

`bf_rt_reply_new(worker, waiter)` ([`concurrency.rs:408-420`](../../../crates/bf-rt/src/concurrency.rs#L408-L420)) checks `worker.check_self()` (trapping `"DeadlockError"` if a thread tries to `ask` itself), allocates an `Arc<Request>` initialized to `Answer::Pending`, writes a raw `Arc` pointer into `*waiter` for the caller, and returns a `Reply { header: -2, request }` handle to embed in the outgoing message.

```mermaid
stateDiagram-v2
    [*] --> Pending : "bf_rt_reply_new()"
    Pending --> Ready : "Reply.send(pkt) -> Ok (notify_one)"
    Pending --> Gone : "AskTimeout expires OR worker.send() fails"
    Pending --> NoReply : "Reply::drop() without sending (notify_one)"
    Ready --> Replied : "Request::wait() consumes pkt -> Ok(pkt)"
    Gone --> Gone : "late Reply.send() -> CallerGone"
    NoReply --> NoReply : "Request::wait() -> Err(NoReply)"
    Replied --> Replied : "duplicate Reply.send() -> AlreadyReplied"
```

> [!WARNING]
> **Effectful Builder Edge Case on Failed `Ask` ([`concurrency.rs:509-520`](../../../crates/bf-rt/src/concurrency.rs#L509-L520)):** When `worker.send(p, wait)` fails (`Closed` or `Timeout`), the caller explicitly transitions `Answer::Pending → Answer::Gone` before returning the error. Because the user's message-builder closure may have side-effectfully stashed or forwarded a duplicate `Reply` handle before enqueue failed, any surviving `Reply` alias must observe `#CallerGone` rather than believing the caller is still waiting.

### `Worker` (`Thread`) Lifecycle & `WorkerLease`

- **Spawning (`bf_rt_conc_spawn`, [`concurrency.rs:331-403`](../../../crates/bf-rt/src/concurrency.rs#L331-L403)):**
  1. Rejects `mailbox != 0 && cap == 0` with `SpawnFailed` (panics if `fallible` is null, i.e., `spawn`; returns `#SpawnFailed(Str)` for `try_spawn`).
  2. Creates `inbox: Option<Arc<Mailbox>>` when `cap != 0`, clones `Arc<WorkerLease>` (`guard`) so the worker pins the `TypeOpsArena`, and spawns an OS thread via `std::thread::Builder::new().spawn(...)`.
  3. Inside the worker thread:
     - Invokes the compiled C adapter `entry(code, env.0, inbox_raw_ptr, value.addr())`.
     - **Explicitly drops `env` first** so any local captures held by the worker closure are released before outgoing alias analysis.
     - Calls `bf_rt_mark_shared(value.addr(), ret)` to publish the return value safely across the thread boundary.
     - Closes `receiver` with `drain = true` (dropping any unread mailbox messages outside the lock).
     - Returns `Output { value, _guard: guard }`.
  4. Back on the parent thread: allocates `Worker { header: -2, mailbox, id, join: Mutex<Option<JoinHandle<Output>>> }`.
- **Closing & Dropping:** `MailOp::Close` and `Worker::drop` call `mailbox.close(false)` (non-draining) so the running worker can finish processing already-enqueued messages before seeing `#Closed`.
- **Joining (`MailOp::Join` / `TryJoin`, [`concurrency.rs:488-507`](../../../crates/bf-rt/src/concurrency.rs#L488-L507)):** Checks `worker.check_self()` (`"DeadlockError"`), takes the `Option<JoinHandle>` under mutex, and joins. A second join traps `"AlreadyJoinedError"` (`Join`) or writes `#AlreadyJoined` (`TryJoin`). A panicking worker propagates `"worker panicked"`.

### Handle `TypeOps` & Generic Variant Arm Writer

- **`handle_ops(kind)` ([`concurrency.rs:251-288`](../../../crates/bf-rt/src/concurrency.rs#L251-L288)):** Builds an 8-byte `TypeOps` for `Trace::Exclusive` (`Resource`), `Trace::Thread` (`Worker`), `Trace::Reply` (`Reply`), and `Trace::Inbox` (`dup_fn = None, drop_fn = None`). All handles compare/hash by pointer identity (`OPS_U64`).
- **`arm(out, ops, name)` ([`concurrency.rs:292-316`](../../../crates/bf-rt/src/concurrency.rs#L292-L316)):** Shared by `concurrency.rs` and `os.rs` to construct compiler-layout variant results dynamically from `VariantOpsDesc`. Handles both inline (`<= 32B`) and boxed (`> 32B`, allocating via `bf_rt_alloc_box(alloc_size, 16)` and zeroing bytes `8..alloc_size`) results, looking up the canonical arm tag by name.

---

## 2. Cross-Thread Publication: `bf_rt_mark_shared`

Source: [`crates/bf-rt/src/transfer.rs`](../../../crates/bf-rt/src/transfer.rs#L1-L273)

Before any value crosses a thread boundary (`spawn`, `send`, `ask`, `reply`, or worker return), the compiler emits `bf_rt_mark_shared(slot, ops)`. It traverses the reachable object graph using `TypeOps.trace` (`Trace` enum, 17 variants) in **two phases** (`visit` then `finish`) so validation completes before any inline header is flipped to negative shared RC.

### Key Design Rules

1. **Publication boundaries:** Any boxed object whose header is already shared inline (`h < 0 && (h & 1) == 0`) or immortal (`h == 0`) is skipped without recursing—its entire transitive subgraph was already published.
2. **Unique-subtree fast path:** If a boxed object is locally unique (`h == 1`), not under a shared ancestor (`!force`), and not `Trace::Exclusive`, it is **not added to `self.aliases`** and remains `header = 1`! Uniquely owned message graphs transfer to the receiving thread with **zero atomic RC promotion**.
3. **Weak & sidecar promotion:**
   - Encountering a `Weak` handle with a local sidecar (`weak_rc > 0`): if `obj_ptr == null` (dead target), negates `weak_rc` (`Release`) so the sidecar becomes thread-safe; if alive, visits the target with `force = true, from_weak = true`.
   - Encountering a boxed object with a local sidecar (`h < 0 && (h & 1) != 0 && side.weak_rc > 0`): atomically negates both `side.strong_rc` and `side.weak_rc` (`Release`), sets `force = true`, and sets **`parent = usize::MAX`**. Because an existing `Weak` observer could upgrade after publication, every descendant must become shared AND no `Exclusive` OS handle may reside inside a weak-observed object (`parent == usize::MAX` triggers `AliasedHandleError` in `finish()`).
4. **Exact internal-alias accounting for `Exclusive` OS handles:** An OS handle (`File`, `TcpStream`, `Tls`, etc.) may be moved across threads—even inside a DAG that has *internal* aliases within the same transferred message—**if and only if** zero external references remain on the sending thread!

```python
# Source: crates/bf-rt/src/transfer.rs#L27-L273
@dataclass
class Aliases:
    count: i64             # Object's live positive header RC
    hits: i64              # Number of incoming edges discovered INSIDE this transfer graph
    parents: list[usize]   # Tracked ancestor object addresses (or usize.MAX if weak-observed)
    exclusive: bool        # Marked True if an Exclusive OS handle lies beneath this node

class Transfer:
    aliases: dict[usize, Aliases]
    exclusive: list[usize]

    def hit(self, obj: usize, count: i64, parent: usize) -> bool:
        node = self.aliases.setdefault(obj, Aliases())
        node.count = count
        node.hits += 1
        if parent != 0:
            node.parents.append(parent)
        return node.hits == 1   # Recurse into children only on first visit

    def visit(self, slot: Ptr[u8], ops: TypeOps, force: bool, parent: usize, from_weak: bool):
        match ops.trace:
            case Plain | Thread | Reply:
                return
            case Inbox:
                panic("InboxEscapeError")
            case Nullable:
                if nullable_is_present(slot, ops):
                    self.visit(nullable_val_ptr(slot, ops), ops.inner_a, force, parent, False)
                return
            case Weak:
                handle = read_usize(slot)
                if handle == 0 or (handle & 1) != 0:
                    return
                entry = cast_ptr(SideTableEntry, handle)
                if entry.weak_rc.load(Acquire) < 0:
                    return                        # Already shared sidecar
                obj = entry.obj_ptr.load(Acquire)
                if obj == NULL:
                    entry.weak_rc.store(-entry.weak_rc.load(Acquire), Release)
                else:
                    self.visit(addr_of(obj), ops.inner_a, force=True, parent=parent, from_weak=True)
                return

        if is_boxed(ops):
            obj = read_ptr(slot + 8 if ops.trace == Function else slot)
            if obj == NULL:
                return
            h = header_load(obj)
            if h <= 0 and ops.trace == Exclusive:
                panic("AliasedHandleError")       # Already shared/sidecar/immortal OS handle
            if h == 0:
                return
            if h < 0:
                if (h & 1) == 0:
                    return                        # Shared inline boundary: already published
                side = side_ptr(h)
                if side.weak_rc.load(Acquire) < 0:
                    return                        # Already shared sidecar
                side.strong_rc.store(-side.strong_rc.load(Acquire), Release)
                side.weak_rc.store(-side.weak_rc.load(Acquire), Release)
                force = True
                parent = usize.MAX                # Poison ancestor chain against Exclusive leaves
            elif h > 1 or force or ops.trace == Exclusive:
                if not self.hit(int(obj), h, parent):
                    return                        # DAG rejoin: already recorded hit & parent
                parent = int(obj)
                force = True
            if from_weak and h > 0:
                panic("AliasedHandleError")

        # Recurse into children according to ops.trace:
        # Exclusive -> self.exclusive.append(parent)
        # Buffer -> leaf
        # Cell / Vector (skip if elem.trace == Plain) / Map / Function|Dynamic (ClosureEnvOpsDesc)
        # / Record / Variant (active arm only) / Array / Newtype

    def finish(self):
        # Phase 2a: Walk upward from every Exclusive leaf; require hits == count on every ancestor!
        while self.exclusive:
            key = self.exclusive.pop()
            if key == 0:
                continue
            if key == usize.MAX:
                panic("AliasedHandleError")       # Reachable through a Weak sidecar
            node = self.aliases[key]
            if node.exclusive:
                continue
            if node.hits != node.count:
                panic("AliasedHandleError")       # External alias exists outside transferred graph!
            node.exclusive = True
            self.exclusive.extend(node.parents)

        # Phase 2b: Promote every non-exclusive tracked node to shared-immutable inline RC (-2 * count).
        # Exclusive-chain nodes stay positive (moved uniquely to receiving thread!).
        for addr, node in self.aliases.items():
            if not node.exclusive:
                write_i64(addr, checked_mul(node.count, -2, "RC overflow"))
```

---

## 3. Refcounted OS Resources & `bf_rt_os_call`

Source: [`crates/bf-rt/src/os.rs`](../../../crates/bf-rt/src/os.rs#L1-L425)

### `Resource` Layout & Lifecycle

All OS handles (`File`, `Tcp`, `Tls`, `Listener`, `Udp`, `Process`) share a single Perceus-managed wrapper allocated via `concurrency::allocate` with `header = 1` ([`os.rs:34-54`](../../../crates/bf-rt/src/os.rs#L34-L54)):

```python
# Source: crates/bf-rt/src/os.rs#L26-L54
@dataclass
class Resource:
    header: i64                 # Starts at +1 (Trace::Exclusive); checked by bf_rt_mark_shared
    object: Optional[Object]    # File | Tcp | Tls(Box[Tls]) | Listener | Udp | Process(Child)
```

- **Borrowing & Explicit `Close`:** Every OS method—including `Close`—borrows `*mut Resource`. `Close` moves `handle.object.take()` into a temporary `Resource`, calls `stream.close()?` (sending TLS `close_notify`) if it is a TLS stream, and drops the underlying OS handle. Any subsequent operation on the closed handle sees `object == None` and returns `io::ErrorKind::NotConnected`, which maps to `#Closed`.
- **Non-blocking Unix Zombie Reaping (`Resource::drop`, [`os.rs:42-53`](../../../crates/bf-rt/src/os.rs#L42-L53)):** Dropping a `Resource` holding a still-running `Object::Process(child)` calls `child.try_wait()`. If the child has not exited yet, it spawns a detached reaper thread running `child.wait()` so dropping a `Process` handle neither blocks the caller nor leaks zombie processes on Unix.

### Direct-to-RC-Buffer File Reads (`read_buffer`)

For `Read` on `Object::File`, [`os.rs:65-103`](../../../crates/bf-rt/src/os.rs#L65-L103) avoids a double copy through `Vec<u8>`:
1. Allocates `sizeof(BfBufHeader) + cap` directly via fallible `try_alloc` (returns `#IoError` rather than OOM panic if caller passes an absurd size).
2. Zero-initializes the `cap` data bytes and calls `file.read(...)` directly into `raw + 24`.
3. **Short-read compaction & immortal EOF:** If `len == 0` or `len < cap / 4`, copies `len` bytes via `bf_alloc_bytes` (returning `EMPTY_BUF_SENTINEL` on EOF) and frees the oversized buffer so a large read request returning a few bytes does not pin memory. Otherwise writes `BfBufHeader { header: 1, cap, len }` in-place at `raw` and returns `BfBytes { buf, offset: 0, len }`.

### `bf_rt_os_call` Dispatch & Error-Tag Mapping

`bf_rt_os_call(op: OsOp, a, b, c, out, ops)` ([`os.rs:115-425`](../../../crates/bf-rt/src/os.rs#L115-L425)) dispatches all OS primitives (`Env`, `ReadLine`, `Print`/`Eprint`, `ReadText`/`WriteText`/`AppendText`, `ReadBytes`/`WriteBytes`, `Create`/`Open`/`Delete`/`Rename`/`List` [sorted!]/`Mkdir`/`Stat`/`Exists`, `Dns`, `Connect`/`TlsConnect`/`Bind`/`TlsAccept`/`Accept`/`UdpBind`/`SendTo`/`RecvFrom`/`LocalAddr`/`Timeout`/`Read`/`Write`/`Close`, `Spawn`/`Wait`/`Kill`, `Now`/`Monotonic`/`Sleep`, `Random`/`Fill` via `getrandom`).

- **Infallible ops** (`Now`, `Monotonic`, `Random`, `Sleep`, `Exists`) write directly to `out` without variant tagging.
- **Fallible ops** map `io::Error::kind()` to the exact variant arm expected by the compiler's `ops` descriptor:
  - `NotFound` → `#NotFound` (for `Env`, `ReadText`, `ReadBytes`, `Open`, `Delete`, `Rename`, `List`, `Stat`, `Spawn`)
  - `WouldBlock | TimedOut` → `#Timeout` (for `Read`, `RecvFrom`, `Connect`, `TlsConnect`, `TlsAccept`, `Accept`, `Write`, `SendTo`)
  - `NotConnected` → `#Closed` (for handle-taking ops)
  - All other errors → `#IoError(Str)`
- **Process CLI args (`bf_rt_args`):** Stored in `static ARGS: OnceLock<Vec<String>>` via `bf_rt::set_args` (populated by `bf-cli` in JIT mode or `bf-standalone::main` in AOT mode).

---

## 4. Blocking TLS 1.2/1.3 Transport

Source: [`crates/bf-rt/src/tls.rs`](../../../crates/bf-rt/src/tls.rs#L1-L134)

`tls::Tls` wraps `{ socket: TcpStream, conn: rustls::Connection }` behind the ordinary `Object::Tls` handle so `Read`, `Write`, `Timeout`, `LocalAddr`, and `Close` work uniformly over TCP and TLS.

- **Explicit `ring` CryptoProvider ([`tls.rs:34-36`](../../../crates/bf-rt/src/tls.rs#L34-L36)):** Explicitly constructs `rustls::crypto::ring::default_provider()` (classical TLS 1.2/1.3 without hybrid post-quantum groups) rather than relying on process-global defaults or `aws-lc-rs`, ensuring standalone portability across MinGW and musl builds even if another crate links a different provider.
- **ALPN & SNI Verification ([`tls.rs:38-81`](../../../crates/bf-rt/src/tls.rs#L38-L81)):**
  - Both client and server configs advertise `alpn_protocols = [b"http/1.1"]`.
  - `Tls::connect(address, ms, ca)` parses `host:port` via `rsplit_once(':')`, strips IPv6 `[...]` brackets, and constructs `ServerName::try_from(host)` from the original DNS hostname (never a pre-resolved IP).
- **Trust Anchor Caching & Isolation:**
  - Empty `ca`: reuses a process-wide `OnceLock<Arc<ClientConfig>>` initialized with `webpki_roots::TLS_SERVER_ROOTS`.
  - Non-empty `ca` PEM slice: parses certificates via `CertificateDer::pem_slice_iter` into a fresh per-connection `RootCertStore` and `ClientConfig`, keeping private trust anchors and TLS session caches strictly isolated to that request.
- **Blocking Handshake & Graceful Shutdown ([`tls.rs:94-133`](../../../crates/bf-rt/src/tls.rs#L94-L133)):**
  - `handshake` sets both read and write socket timeouts (`ms` for client; hardcoded `5000 ms` for `Tls::accept`) and loops `while conn.is_handshaking() { conn.complete_io(&mut socket)?; }` so no application/HTTP bytes flow before authentication completes.
  - `write_all` writes via `rustls::Stream` and drains all encrypted records via `flush()` (`while conn.wants_write() { write_tls }`).
  - `close()` sends a TLS `close_notify` alert and flushes it to the socket.

---

## 5. Rust/C FFI Vtable (`ffi_api.rs`) & Runtime Archive Packaging

Source: [`crates/bf-rt/src/ffi_api.rs`](../../../crates/bf-rt/src/ffi_api.rs#L1-L46), [`crates/bf-rt/src/lib.rs`](../../../crates/bf-rt/src/lib.rs#L21-L33), [`crates/bf-standalone/src/lib.rs`](../../../crates/bf-standalone/src/lib.rs#L1-L51), [`crates/bf-staticlib/src/lib.rs`](../../../crates/bf-staticlib/src/lib.rs#L1-L22)

### `BfRtVtable` & `extern "rust"` DLL Boundary

`ffi_api.rs` is shared verbatim with generated Rust FFI bridge crates so only `#[repr(C)]` types cross dynamic library boundaries and the caller's `bf-rt` instance owns every allocated buffer:

- **`BfRtVtable`** (instantiated as `bf_rt::FFI_API` in [`lib.rs:21-33`](../../../crates/bf-rt/src/lib.rs#L21-L33)): provides four C function pointers (`alloc_str`, `alloc_bytes`, `alloc_box`, `panic`) so external Rust bridge crates allocate Perceus buffers inside the host's `mimalloc` heap and trigger the host's fail-fast `101` panic handler.
- **`BfStr` / `BfBytes`:** Borrowed `{ ptr: *const u8, len: usize }` C slices.
- **`BfResult<T, E>`:** `#[repr(C)] { tag: u8, ok: MaybeUninit<T>, err: MaybeUninit<E> }`. `From<Result<T, E>>` maps `Err → tag = 0` and `Ok → tag = 1`, matching Blowfish's canonical lexicographically sorted variant arm order (`Err`, `Ok`).

### Packaging Comparison: `bf-standalone` vs `bf-staticlib`

Both crates compile as `crate-type = ["staticlib"]` depending on `bf-rt` and serve Cargo-free native linking in `bf build`:

| Aspect | `bf-standalone` ([`lib.rs`](../../../crates/bf-standalone/src/lib.rs)) | `bf-staticlib` ([`lib.rs`](../../../crates/bf-staticlib/src/lib.rs)) |
| :--- | :--- | :--- |
| **Build Mode** | `bf build` (standalone native executable) | `bf build --staticlib` (static archive embedded in C/Rust host) |
| **Extern Symbols Expected from Program Object** | `bf_main_trampoline() -> i32` and `bf_program_metadata: u8` | `bf_program_metadata: u8` only |
| **Exports `bf_native_descriptor(index)`** | Yes (`OnceLock<NativeDescriptors>` over `[u64 LE len \| JSON]`) | Yes (identical `OnceLock<NativeDescriptors>` loader) |
| **Exports `main(argc, argv)`** | **Yes** | **No** (host supplies `main` and calls `bf_rt_init()`) |
| **Windows `_fltused` Sentinel** | Exports `#[cfg(windows)] pub static _fltused: i32 = 0` for MSVC-compiled C objects using FP | Omitted (host CRT/Rust provides it) |
| **CLI Arg Initialization** | Windows: `std::env::args().skip(1)`. Unix: raw `CStr` walk over `_argv[1.._argc]` (**workaround:** musl invokes C `main` directly without Rust's `std::env::args` init!). | Caller-managed (or empty `ARGS`) |
| **Exit Flushing** | Explicitly flushes `stdout` after `bf_main_trampoline()` returns (since Rust's normal runtime startup wrapper is bypassed). | Caller-managed |

---

## 6. Representative Sequence & Call-Stacks

### `spawn` + `ask` / `reply` + `join` End-to-End Lifecycle

```mermaid
sequenceDiagram
    participant Parent as "Parent Thread"
    participant RT as "bf-rt (concurrency + transfer)"
    participant Worker as "Worker OS Thread"

    Parent->>RT: "bf_rt_mark_shared(closure_env)"
    Parent->>RT: "bf_rt_conc_spawn(entry, code, env, cap, ret_ops, lease)"
    RT->>Worker: "std::thread::Builder::spawn (clones Arc<WorkerLease>)"
    RT-->>Parent: "Worker { header: -2, mailbox, join }"

    Parent->>RT: "bf_rt_reply_new(worker, &waiter)"
    RT-->>Parent: "Reply { header: -2, Arc<Request(Pending)> }"
    Parent->>RT: "bf_rt_mark_shared(msg_with_reply)"
    Parent->>RT: "bf_rt_conc_call(AskTimeout, worker, msg, waiter, ms)"
    RT->>RT: "Mailbox::send (blocks up to deadline)"
    RT->>RT: "Request::wait (blocks up to same deadline)"

    Worker->>RT: "bf_rt_conc_call(Recv, inbox)"
    RT-->>Worker: "Packet -> msg_with_reply"
    Worker->>RT: "bf_rt_mark_shared(reply_val)"
    Worker->>RT: "bf_rt_conc_call(Reply, reply_handle, reply_val)"
    RT->>RT: "Request::send: Pending -> Ready (notify_one)"
    RT-->>Parent: "Request::wait: Ready -> Replied -> #Ok(reply_val)"

    Worker->>Worker: "entry returns -> drop(env)"
    Worker->>RT: "bf_rt_mark_shared(ret_val, ret_ops)"
    Worker->>RT: "Mailbox::close(drain=true) (drops pending outside lock)"
    Worker-->>RT: "Output { value, _guard: Arc<WorkerLease> }"

    Parent->>RT: "bf_rt_conc_call(Join, worker)"
    RT-->>Parent: "output.value.write(out)"
```

### Standalone Native Executable Startup Call-Stack

```text
OS Loader
└─ bf_standalone::main(_argc, _argv)                         [bf-standalone/src/lib.rs#L33-L51]
   ├─ bf_rt::bf_rt_init()                                    [bf-rt/src/lib.rs#L56-L60]
   │  └─ bf_rt::hash::init_hash_seed()                       [bf-rt/src/hash.rs#L16-L28]
   ├─ collect CLI args (Windows: env::args / Unix: raw _argv)
   ├─ bf_rt::os::set_args(&args)                             [bf-rt/src/os.rs#L14-L16]
   ├─ bf_main_trampoline()                                   (emitted in program .o by bf-codegen)
   │  ├─ bf_standalone::bf_native_descriptor(i)              [bf-standalone/src/lib.rs#L17-L30]
   │  │  └─ NativeDescriptors::load(&bf_program_metadata)    [bf-rt/src/arena.rs#L659-L678]
   │  └─ user `main()` body -> calls bf_rt_* hooks
   └─ std::io::stdout().flush() -> return status
```
