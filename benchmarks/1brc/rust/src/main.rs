//! Streaming Rust counterpart to src/main.bf. Temperatures are integer tenths.
use std::{
    collections::HashMap,
    env,
    fmt::Write,
    fs::File,
    io::{self, Read},
    process::ExitCode,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

#[derive(Debug)]
enum Error {
    InvalidRow(usize),
    Read(io::Error),
    Worker,
}

#[derive(Clone, Copy)]
struct Stats {
    low: i64,
    high: i64,
    total: i64,
    count: i64,
}

impl Stats {
    fn mean(self) -> i64 {
        // Euclidean division rounds down, including for negative half ties.
        self.total.div_euclid(self.count)
            + i64::from(2 * self.total.rem_euclid(self.count) >= self.count)
    }
}

fn decimal(n: i64) -> String {
    let sign = if n < 0 { "-" } else { "" };
    format!("{sign}{}.{}", n.abs() / 10, n.abs() % 10)
}

fn temperature(raw: &[u8]) -> Option<i64> {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let (sign, digits) = match raw.strip_prefix(b"-") {
        Some(rest) => (-1, rest),
        None => (1, raw),
    };
    let digit = |b: u8| b.is_ascii_digit().then(|| i64::from(b - b'0'));
    let value = match *digits {
        [a, b'.', b] => digit(a)? * 10 + digit(b)?,
        [a, b, b'.', c] => digit(a)? * 100 + digit(b)? * 10 + digit(c)?,
        _ => return None,
    };
    Some(sign * value)
}

#[derive(Default)]
struct Table {
    ids: HashMap<Box<[u8]>, usize>,
    stats: Vec<Stats>,
}

// Offsets are one-based relative to the block until collected by the reader.
type Count = Result<usize, usize>;

impl Table {
    fn add(&mut self, name: &[u8], b: Stats) {
        if let Some(&id) = self.ids.get(name) {
            let a = &mut self.stats[id];
            a.low = a.low.min(b.low);
            a.high = a.high.max(b.high);
            a.total += b.total;
            a.count += b.count;
        } else {
            self.ids.insert(name.into(), self.stats.len());
            self.stats.push(b);
        }
    }

    fn consume(&mut self, block: &[u8]) -> Count {
        // Every dispatched block ends in LF, including a synthesized final LF.
        let mut rows = 0;
        for line in block[..block.len() - 1].split(|&b| b == b'\n') {
            rows += 1;
            let sep = line.iter().position(|&b| b == b';').ok_or(rows)?;
            if !(1..=100).contains(&sep) {
                return Err(rows);
            }
            let t = temperature(&line[sep + 1..]).ok_or(rows)?;
            self.add(
                &line[..sep],
                Stats {
                    low: t,
                    high: t,
                    total: t,
                    count: 1,
                },
            );
        }
        Ok(rows)
    }

    fn merge(&mut self, other: Table) {
        // IDs are local to each worker. Combine unrounded totals by key.
        for (name, id) in other.ids {
            self.add(&name, other.stats[id]);
        }
    }

    fn render(&self) -> Result<String, std::str::Utf8Error> {
        let mut names = self
            .ids
            .iter()
            .map(|(key, &id)| Ok((std::str::from_utf8(key)?, id)))
            .collect::<Result<Vec<_>, std::str::Utf8Error>>()?;
        names.sort_unstable_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut out = String::from("{");
        for (name, id) in names {
            if out.len() > 1 {
                out.push_str(", ");
            }
            let s = self.stats[id];
            write!(
                out,
                "{name}={}/{}/{}",
                decimal(s.low),
                decimal(s.mean()),
                decimal(s.high)
            )
            .unwrap();
        }
        out.push('}');
        Ok(out)
    }
}

struct Worker {
    jobs: SyncSender<Vec<u8>>,
    counts: Receiver<Count>,
}

fn feed(mut input: impl Read, size: usize, workers: &[Worker]) -> Result<Table, Error> {
    let mut table = Table::default();
    let mut tail = Vec::new();
    let mut sent = 0;
    let mut received = 0;
    let mut rows = 0;
    let mut advance = |count: Count| {
        rows += count.map_err(|offset| Error::InvalidRow(rows + offset))?;
        Ok::<_, Error>(())
    };
    let mut collect = || {
        let worker = &workers[received % workers.len()];
        received += 1;
        worker.counts.recv().map_err(|_| Error::Worker)
    };
    let oversized = loop {
        let mut block = vec![0; tail.len() + size];
        block[..tail.len()].copy_from_slice(&tail);
        let n = match input.read(&mut block[tail.len()..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(Error::Read)?,
        };
        block.truncate(tail.len() + n);
        if n == 0 {
            if block.is_empty() {
                break false;
            }
            block.push(b'\n');
        }
        let end = block.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        // 100 name bytes, semicolon, "-99.9" and an optional CR.
        let too_long = block.len() - end > 107;
        tail.clear();
        if !too_long {
            tail.extend_from_slice(&block[end..]);
        }
        block.truncate(end);
        if end > 0 {
            if workers.is_empty() {
                advance(table.consume(&block))?;
            } else {
                // At most one outstanding block per worker. FIFO collection
                // makes the earliest malformed row independent of scheduling.
                if sent >= workers.len() {
                    advance(collect()?)?;
                }
                workers[sent % workers.len()]
                    .jobs
                    .send(block)
                    .map_err(|_| Error::Worker)?;
                sent += 1;
            }
        }
        if too_long || n == 0 {
            break too_long;
        }
    };
    for _ in 0..sent.min(workers.len()) {
        advance(collect()?)?;
    }
    if oversized {
        return Err(Error::InvalidRow(rows + 1));
    }
    Ok(table)
}

fn aggregate(input: impl Read, size: usize, threads: usize) -> Result<Table, Error> {
    assert!(size > 0);
    if threads == 0 {
        return feed(input, size, &[]);
    }
    thread::scope(|scope| {
        let mut workers = Vec::new();
        let mut handles = Vec::new();
        for _ in 0..threads {
            let (jobs, inbox) = sync_channel::<Vec<u8>>(1);
            let (replies, counts) = sync_channel(1);
            let handle = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let mut table = Table::default();
                    while let Ok(block) = inbox.recv() {
                        if replies.send(table.consume(&block)).is_err() {
                            break;
                        }
                    }
                    table
                })
                .map_err(Error::Read)?;
            handles.push(handle);
            workers.push(Worker { jobs, counts });
        }
        let result = feed(input, size, &workers);
        // Disconnect both channels before any early return. The scope also
        // joins remaining workers on read, parse or partial spawn failure.
        drop(workers);
        let mut table = result?;
        for handle in handles {
            table.merge(handle.join().map_err(|_| Error::Worker)?);
        }
        Ok(table)
    })
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let path = args.next().unwrap_or_else(|| "measurements.txt".into());
    let count = args.next();
    if args.next().is_some() {
        eprintln!("Usage: one-brc [measurements.txt [workers]]");
        return ExitCode::from(2);
    }
    let threads = match count {
        None => 0,
        Some(s) => match s.to_str().and_then(|v| v.parse::<usize>().ok()) {
            Some(n @ 1..=64) => n,
            _ => {
                eprintln!("Expected 1 to 64 workers");
                return ExitCode::from(2);
            }
        },
    };
    match File::open(path)
        .map_err(Error::Read)
        .and_then(|file| aggregate(file, 1 << 20, threads))
    {
        Ok(table) => match table.render() {
            Ok(text) => {
                println!("{text}");
                return ExitCode::SUCCESS;
            }
            Err(_) => eprintln!("#InvalidUtf8"),
        },
        Err(Error::InvalidRow(n)) => eprintln!("#InvalidRow({n})"),
        Err(Error::Read(e)) if e.kind() == io::ErrorKind::NotFound => eprintln!("#NotFound"),
        Err(Error::Read(e)) => eprintln!("{e}"),
        Err(Error::Worker) => eprintln!("#WorkerFailed"),
    }
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests;
