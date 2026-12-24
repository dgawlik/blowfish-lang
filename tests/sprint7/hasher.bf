effect fn run_hasher(payload: Array[u8]) {
    let worker = spawn(inbox, cap: 64) {
        let mut processed = 0
        loop {
            match inbox.recv() {
                #Msg(#Hash(data, reply)) => {
                    // `data` is zero-copy shared-immutable CoW; mutating a `mut` copy clones lazily!
                    let _ = reply.send(hash(data))
                    processed = processed + 1
                }
                #Msg(#Stop) | #Closed => break processed
            }
        }
    }

    // Broadcast the same `payload` with zero bytes copied; `payload` stays usable here!
    if let #Ok(digest) = worker.ask(fn(reply) { #Hash(payload, reply) }) {
        io.println("Hash of {payload.len()} bytes = {digest}")
    }
    let _ = worker.send(#Stop)
    let count = worker.join()
    io.println("Processed: {count}")
}

effect fn main() { run_hasher(b"abc") }
