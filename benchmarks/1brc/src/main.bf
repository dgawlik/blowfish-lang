//! One Billion Row Challenge. All temperatures are tenths.
use std::{fs, io}

type Stats = { low: Int, high: Int, total: Int, count: Int }

// Division truncates toward zero. At an exact half, choose the more
// positive tenth for both signs, as in Java's Math.round.
pub fn mean(total: Int, count: Int) -> Int {
    let q = total / count
    let twice = (total % count) * 2
    if twice >= count { q + 1 }
    else if twice < -count { q - 1 }
    else { q }
}

fn decimal(n: Int) -> Str {
    let a = if n < 0 { -n } else { n }
    let sign = if n < 0 { "-" } else { "" }
    "{sign}{a / 10}.{a % 10}"
}

// Java sorts UTF-16 code units. For valid UTF-8 the only discrepancy
// with byte ordering is U+E000..FFFF, which follows surrogate pairs.
fn rank(b: u8) -> Int {
    let n: Int = b
    if b == 238 or b == 239 { n + 16 } else { n }
}

fn before(a: Bytes, b: Bytes) -> Bool {
    let mut i: usize = 0
    while i < a.len() and i < b.len() {
        if a[i] != b[i] { return rank(a[i]) < rank(b[i]) }
        i = i + 1
    }
    a.len() < b.len()
}

// Sort station IDs only, after the last row. No sort work in the hot loop.
fn order(names: Vec[Bytes]) -> Vec[usize] {
    let n = names.len()
    let mut ids = Vec.with_capacity[usize](n)
    for i in 0..n { ids.push(i) }
    let mut width: usize = 1
    while width < n {
        let mut next = Vec.with_capacity[usize](n)
        let mut start: usize = 0
        while start < n {
            let mid = if start + width < n { start + width } else { n }
            let end = if mid + width < n { mid + width } else { n }
            let mut l = start
            let mut r = mid
            while l < mid or r < end {
                if r == end or (l < mid and before(names[ids[l]], names[ids[r]])) {
                    next.push(ids[l])
                    l = l + 1
                } else {
                    next.push(ids[r])
                    r = r + 1
                }
            }
            start = end
        }
        ids = next
        width = width * 2
    }
    ids
}

fn render(names: Vec[Bytes], stats: Vec[Stats]) {
    let mut output = Bytes.new()
    output.push(123)
    for id in order(names) {
        if output.len() > 1 { output.append(b", ") }
        let s = stats[id]
        let avg = mean(s.total, s.count)
        output.append(names[id])
        output.append(Bytes.from("={decimal(s.low)}/{decimal(avg)}/{decimal(s.high)}"))
    }
    output.push(125)
    Str.from_utf8(output)
}

// A block contains complete lines. Report offsets relative to this block
// so workers can parse independently of all preceding blocks.
alias Count = [#Ok(Int) | #InvalidRow(Int)]
fn consume(data: Bytes, mut ids: Map[Bytes, usize],
           mut names: Vec[Bytes], mut stats: Vec[Stats]) -> Count {
    let end = data.len()
    let mut rows: Int = 0
    let mut pos: usize = 0
    while pos < end {
        rows = rows + 1
        let start = pos
        while pos < end and data[pos] != 59 and data[pos] != 10 { pos = pos + 1 }
        if pos == start or pos - start > 100 or pos == end or data[pos] != 59 {
            return #InvalidRow(rows)
        }
        let name = match data.slice(start..pos) {
            #Ok(view) => view
            _ => return #InvalidRow(rows)
        }
        pos = pos + 1
        let negative = data[pos] == 45
        if negative { pos = pos + 1 }
        if pos + 3 >= end { return #InvalidRow(rows) }
        let first: Int = data[pos]
        if first < 48 or first > 57 { return #InvalidRow(rows) }
        let mut whole = first - 48
        pos = pos + 1
        if data[pos] != 46 {
            let second: Int = data[pos]
            if second < 48 or second > 57 or pos + 3 >= end { return #InvalidRow(rows) }
            whole = whole * 10 + (second - 48)
            pos = pos + 1
        }
        let digit: Int = data[pos + 1]
        if data[pos] != 46 or digit < 48 or digit > 57 { return #InvalidRow(rows) }
        let magnitude = whole * 10 + (digit - 48)
        let value = if negative { -magnitude } else { magnitude }
        pos = pos + 2
        if data[pos] == 13 { pos = pos + 1 }
        if pos >= end or data[pos] != 10 { return #InvalidRow(rows) }
        pos = pos + 1

        // Probe with a borrowed view. Copy a new key just once so names
        // never keep entire input blocks alive. Stats fit inline (32 B).
        let id = ids.get(name)
        if id != null {
            let s = stats[id]
            let low = if value < s.low { value } else { s.low }
            let high = if value > s.high { value } else { s.high }
            stats[id] = Stats { low: low, high: high, total: s.total + value, count: s.count + 1 }
        } else {
            let mut key = Bytes.with_capacity(name.len())
            key.append(name)
            ids.insert(key, names.len())
            names.push(key)
            stats.push(Stats { low: value, high: value, total: value, count: 1 })
        }
    }
    #Ok(rows)
}

type Partial = { names: Vec[Bytes], stats: Vec[Stats] }
alias Job = [#Block(Bytes) | #Count(Reply[Count])]
alias Worker = Thread[Job, Partial]

effect fn work(inbox: Inbox[Job]) -> Partial {
    let mut ids = Map.new[Bytes, usize]()
    let mut names = Vec.new[Bytes]()
    let mut stats = Vec.new[Stats]()
    let mut count: Count = #Ok(0)
    loop {
        match inbox.recv() {
            #Msg(#Block(data)) => {
                count = consume(data, mut ids, mut names, mut stats)
            }
            #Msg(#Count(reply)) => { let _ = reply.send(count) }
            #Closed => break
        }
    }
    Partial { names: names, stats: stats }
}

// A station may occur on any worker. Combine integer sums and counts,
// never averages, so scheduling cannot affect the last decimal place.
fn merge(part: Partial, mut ids: Map[Bytes, usize], mut names: Vec[Bytes], mut stats: Vec[Stats]) {
    for i in 0..part.names.len() {
        let key = part.names[i]
        let b = part.stats[i]
        let id = ids.get(key)
        if id != null {
            let a = stats[id]
            let low = if a.low < b.low { a.low } else { b.low }
            let high = if a.high > b.high { a.high } else { b.high }
            stats[id] = Stats { low: low, high: high, total: a.total + b.total, count: a.count + b.count }
        } else {
            ids.insert(key, names.len())
            names.push(key)
            stats.push(b)
        }
    }
}

fn advance(rows: Int, result: Count) -> Count {
    match result {
        #Ok(n) => #Ok(rows + n)
        #InvalidRow(offset) => #InvalidRow(rows + offset)
    }
}

effect fn feed(path: Str, block_size: usize, workers: Vec[Worker],
               mut ids: Map[Bytes, usize], mut names: Vec[Bytes], mut stats: Vec[Stats]) {
    let file = fs.open(path)?
    let mut tail = Bytes.new()
    let mut rows: Int = 0
    let mut sent: usize = 0
    let mut received: usize = 0
    let mut oversized = false
    loop {
        let chunk = file.read(block_size)?
        let eof = chunk.len() == 0
        if eof and tail.len() == 0 { break }
        let data = if eof {
            tail.push(10)
            tail
        } else if tail.len() == 0 { chunk } else {
            tail.append(chunk)
            tail
        }
        let mut end = data.len()
        while end > 0 and data[end - 1] != 10 { end = end - 1 }
        // At most 100 name bytes, a separator, "-99.9" and a pending CR.
        oversized = data.len() - end > 107
        tail = Bytes.new()
        if end < data.len() and oversized == false { tail.append(data.slice(end..)?) }
        if end > 0 {
            let block = data.slice(0..end)?
            if workers.is_empty() {
                let count = consume(block, mut ids, mut names, mut stats)
                rows = advance(rows, count)?
            } else {
                // Reuse a worker only after its previous block has finished.
                // FIFO replies recover global line numbers in input order.
                let worker = workers[sent % workers.len()]
                if sent >= workers.len() {
                    let count = worker.ask(fn(reply) { #Count(reply) })?
                    rows = advance(rows, count)?
                    received = received + 1
                }
                worker.send(#Block(block))?
                sent = sent + 1
            }
        }
        if eof or oversized { break }
    }
    file.close()?
    while received < sent {
        let worker = workers[received % workers.len()]
        let count = worker.ask(fn(reply) { #Count(reply) })?
        rows = advance(rows, count)?
        received = received + 1
    }
    if oversized { return #InvalidRow(rows + 1) }
    #Ok(())
}

effect fn finish(workers: Vec[Worker]) -> Vec[Partial] {
    for worker in workers { worker.close() }
    let mut parts = Vec.with_capacity[Partial](workers.len())
    for worker in workers { parts.push(worker.join()) }
    parts
}

effect fn run(path: Str, block_size: usize, threads: Int) {
    if block_size == 0 { return #InvalidBlockSize }
    let mut workers = Vec.new[Worker]()
    for i in 0..threads {
        let result = try_spawn(inbox, cap: 1) { work(inbox) }
        match result {
            #Ok(worker) => { workers.push(worker) }
            #SpawnFailed(msg) => {
                let _ = finish(workers)
                return #SpawnFailed(msg)
            }
        }
    }
    let mut ids = Map.new[Bytes, usize]()
    let mut names = Vec.new[Bytes]()
    let mut stats = Vec.new[Stats]()
    let status = feed(path, block_size, workers, mut ids, mut names, mut stats)
    // Join even on read, parse or channel errors.
    let parts = finish(workers)
    status?
    for part in parts { merge(part, mut ids, mut names, mut stats) }
    #Ok(render(names, stats)?)
}

pub effect fn aggregate(path: Str, block_size: usize) {
    run(path, block_size, 0)
}

pub effect fn parallel(path: Str, block_size: usize, threads: Int) {
    if threads < 1 or threads > 64 { return #InvalidWorkerCount }
    run(path, block_size, threads)
}

effect fn main(args: Vec[Str]) -> Int {
    let path = args.get(0) ?? "measurements.txt"
    if args.len() > 2 {
        io.eprintln("Usage: one-brc [measurements.txt [workers]]")
        return 2
    }
    let result = if args.len() == 2 {
        let threads = match Int.parse(args[1]) {
            #Ok(n) => n
            _ => 0
        }
        parallel(path, 1048576, threads)
    } else {
        aggregate(path, 1048576)
    }
    match result {
        #Ok(text) => { io.println(text); 0 }
        #InvalidWorkerCount => { io.eprintln("Expected 1 to 64 workers"); 2 }
        #InvalidBlockSize => { io.eprintln("Block size must be positive"); 2 }
        error => { io.eprintln("{error}"); 1 }
    }
}
