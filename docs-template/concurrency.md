# Threads, Bounded Mailboxes and CoW Transfer

Blowfish provides OS threads with **typed bounded mailboxes** (`spawn(inbox, cap: N)`) and **fork-join workers** (`spawn { ... }`) — no locks, mutexes, channels, or `move`/`copy` keywords.

## Bounded Mailboxes: Send, Close and Join

The message type `Msg` of `Thread[Msg, Ret]` is inferred automatically from the `match` arms on `inbox.recv()`. Default mailbox capacity is `64`; `try_spawn` returns `[#Ok(Thread[Msg, Ret]) | #SpawnFailed(Str)]` on failure (including `cap: 0`).

- **Always `close()` before `join()`** for workers that loop until `#Closed`; joining before closing deadlocks.
- `Inbox[Msg]` is strictly thread-confined — it cannot be captured by closures or nested workers.
- Join at most once (`try_join` returns `#AlreadyJoined`; a second `join()` traps with exit `101`).

```blowfish worker.bf
use std::io

effect fn main() {
    let worker = spawn(inbox, cap: 2) {
        let mut total = 0
        loop {
            match inbox.recv() {
                #Msg(#Add(n)) => { total = total + n }
                #Closed => break total
            }
        }
    }

    worker.send(#Add(15))?
    worker.send(#Add(27))?
    worker.close()
    io.println(worker.join())
    #Ok(())
}
```

```text output
42
```

## One-Shot Request-Reply (`ask` and `ask_timeout`)

`worker.ask(fn(reply) { ... })` and `worker.ask_timeout(ms, fn(reply) { ... })` construct a message carrying a one-shot `Reply[R]` handle. Retain the result, close and join the worker, and only then propagate `res?` so shutdown always runs cleanly.

| Situation | Outcome |
| --- | --- |
| Mailbox full | `send` blocks; `try_send` returns `#Full` |
| No message ready | `try_recv` returns `#Empty` |
| Worker drops `reply` without replying | Caller receives `#NoReply` |
| Deadline expires | `ask_timeout` / `recv_timeout` returns `#Timeout` |
| Caller already timed out / left | `reply.send(v)` returns `#CallerGone` |
| Second reply on same `Reply[R]` | `reply.send(v)` returns `#AlreadyReplied` |

```blowfish request.bf
use std::io

effect fn main() {
    let server = spawn(q, cap: 4) {
        loop {
            match q.recv() {
                #Msg(#Double(n, reply)) => {
                    let _ = reply.send(n * 2)
                }
                #Closed => break ()
            }
        }
    }

    let result = server.ask_timeout(5000, fn(r) { #Double(21, r) })
    server.close()
    server.join()
    io.println(result?)
    #Ok(())
}
```

```text output
42
```

## Lazy Zero-Copy CoW Transfer (`mark_shared`)

When pure data crosses a thread boundary (`spawn`, `send`, `ask`, `reply.send`, or thread return):
- **Unique (`header == 1`):** transfers zero-copy staying thread-local non-atomic.
- **Aliased (`header > 1`):** promotes once to shared-immutable atomic (`header < 0`). Broadcasting a large `Array[u8]` or `Vec` to many workers copies **0 bytes**; if a worker mutates a `mut` copy, Perceus CoW-clones lazily on write.
- **OS handles (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`) and `RawPtr[T]`:** require exclusive unique ownership on transfer — passing an aliased handle across threads traps fail-fast with `AliasedHandleError` (exit `101`).
