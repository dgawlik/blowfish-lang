# Threads and mailboxes

A worker thread can own a running total while the caller owns the input. Instead of letting two threads modify one counter, give the worker a mailbox and send it requests.

## Send, close and join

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

`spawn` starts an OS thread. The caller receives a `Thread[Msg, Ret]` handle. Here `Msg` carries an `#Add` tag, and `Ret` is the final total. The `Inbox[Msg]` belongs to the worker. You can pass it to a synchronous helper on that thread.

The queue holds up to two pending messages. A successful send means the message was accepted. Processing may still be in progress. Closing rejects new sends and lets the worker drain accepted messages. Once drained, `recv` returns `#Closed` and the loop delivers its total.

**Close before joining a worker that waits for closure.** Joining first could leave the caller waiting for the worker while the worker waits for the caller. Join once. Dropping the last handle detaches the thread, and returning from `main` ends the process.

## Ask for one answer

```blowfish request.bf
use std::io

effect fn main() {
    let server = spawn(q, cap: 1) {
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

An `ask` builds a message containing a one-shot `Reply[R]`. The caller waits for the answer. Here we retain the result until cleanup is complete, then propagate a possible error. Timing out does not undo work that already started.

| Situation | What to expect |
| --- | --- |
| The mailbox is full | `send` waits. `try_send` returns `#Full` |
| No message is ready | `try_recv` returns `#Empty` on an open mailbox |
| The worker drops every reply handle unused | The caller sees `#NoReply` |
| The deadline expires | `ask_timeout` or `recv_timeout` returns `#Timeout` |
| A late reply arrives after the caller leaves | `reply.send` can return `#CallerGone` |
| A second join is attempted | `try_join` returns `#AlreadyJoined`. Plain `join` traps |

## Share data deliberately

Captures are immutable snapshots. Heap data can cross threads using shared RC and CoW. An OS resource such as a file has stricter transfer rules. Keeping the reader in one thread and sending complete byte blocks makes ownership straightforward.

Use `try_spawn { ... }` when thread creation failure should become a recoverable result. For several workers, close and join every worker you started even when a later operation fails. A bounded mailbox limits pending messages, but you still choose how large each message may be.

**Try it.** Set capacity to 1 and send 100 additions of 1 in a loop. The total must be 100 regardless of scheduling.
