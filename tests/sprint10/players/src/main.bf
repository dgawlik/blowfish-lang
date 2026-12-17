use std::io

pub opaque type Player = {
    name: Str,
    score: Int,
    nickname?: Str,
}

pub interface Formatter {
    fn format(self) -> Str
}

pub fn new_player(name: Str, score: Int, nickname: Str?) -> Player {
    Player { name: name, score: score, nickname: nickname }
}

impl Formatter for Player {
    fn format(self) -> Str {
        let display = self.nickname ?? self.name
        "{display} ({self.score})"
    }
}

/// Pure, polymorphic variant return + `?` propagation.
fn parse_bonus(raw: Str) {
    let b = Int.parse(raw)?
    if b < 0 { #NegativeBonus(b) } else { #Ok(b) }
}

/// Pure row-narrowing helper: statically eliminates `#NegativeBonus`.
fn clamp_negative(res) {
    match res {
        #NegativeBonus(_) => #Ok(0)
        other             => other    // Narrowed to [#Ok(Int) | #InvalidInt(Str)]
    }
}

// Effectful: signature marked `effect fn`, infers <io, conc> from body
effect fn main() {
    let raw_bonuses: [Str; 2] = ["25", "-5"]

    // Typed bounded-mailbox worker: Msg inferred as `[#Process([Str; 2], Reply[...]) | #Stop]`
    let worker = spawn(inbox, cap: 16) {
        let mut jobs = 0
        loop {
            match inbox.recv() {
                #Msg(#Process(items, reply)) => {
                    let results = items.map(fn(s) { s.parse_bonus().clamp_negative() })
                    let _ = reply.send(results)
                    jobs = jobs + 1
                }
                #Msg(#Stop) | #Closed => break jobs
            }
        }
    }

    // Zero-copy CoW message passing with one-shot `ask` request-reply (zero `move`/`copy`!)
    if let #Ok(computed) = worker.ask(fn(reply) { #Process(raw_bonuses, reply) }) {
        for res in computed {
            match res {
                #Ok(b)         => io.println("Bonus: {b} hash={hash(b)}")
                #InvalidInt(s) => io.println("Not an int: {s}")
            }
        }
    }
    let _ = worker.send(#Stop)
    let total_jobs = worker.join()
    io.println("Jobs completed: {total_jobs}")
}
