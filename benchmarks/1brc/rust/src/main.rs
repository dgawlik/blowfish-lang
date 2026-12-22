//! Streaming Rust implementation of the One Billion Row Challenge (1BRC),
//! serving as the standalone counterpart to `src/main.bf`.
//!
//! The binary reads UTF-8 `station;temperature` records (supporting LF, CRLF,
//! and an unterminated final record), aggregates per-station minimum, mean,
//! and maximum values, and writes the sorted result to stdout. Processing runs
//! either serially on the main thread or across a pool of 1–64 persistent OS
//! worker threads coordinated with bounded channels.
//!
//! Temperatures are parsed into integer tenths (`-999..=999` for `-99.9..=99.9`)
//! so all intermediate sums and bounds remain exact integer arithmetic until
//! final rendering.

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

/// Errors that can occur while reading, parsing, or aggregating input data.
#[derive(Debug)]
enum Error {
    /// A malformed record was encountered at the given one-based row number.
    InvalidRow(usize),
    /// An I/O error occurred while opening the input, reading chunks, or spawning a worker.
    Read(io::Error),
    /// A worker channel disconnected unexpectedly or a worker thread panicked.
    Worker,
}

/// Running temperature aggregate for a single station, stored in integer tenths.
///
/// Keeping the unrounded `total` and `count` allows per-worker aggregates to be
/// merged associatively without accumulating rounding error.
#[derive(Clone, Copy)]
struct Stats {
    /// Minimum observed temperature in tenths of a degree.
    low: i64,
    /// Maximum observed temperature in tenths of a degree.
    high: i64,
    /// Exact sum of all observed temperatures in tenths of a degree.
    total: i64,
    /// Number of observations accumulated for this station.
    count: i64,
}

impl Stats {
    /// Computes the rounded mean temperature in integer tenths.
    ///
    /// Uses round-half-up (ties round toward positive infinity) to match the
    /// upstream Java 1BRC rounding rule. Assumes `self.count > 0`.
    fn mean(self) -> i64 {
        // Euclidean division floors toward negative infinity while keeping the
        // remainder non-negative, so `2 * rem >= count` rounds ties upward
        // consistently for both positive and negative totals (e.g. -23/2 -> -11).
        self.total.div_euclid(self.count)
            + i64::from(2 * self.total.rem_euclid(self.count) >= self.count)
    }
}

/// Formats a temperature expressed in integer tenths with one decimal place.
///
/// For example, `-123` becomes `"-12.3"`, `-1` becomes `"-0.1"`, and `0` becomes `"0.0"`.
fn decimal(n: i64) -> String {
    let sign = if n < 0 { "-" } else { "" };
    format!("{sign}{}.{}", n.abs() / 10, n.abs() % 10)
}

/// Parses a temperature slice in `-99.9..=99.9` into integer tenths.
///
/// Accepts an optional trailing `\r` (for CRLF line endings) and an optional
/// leading `-`, followed by either one or two integer ASCII digits, a `.`, and
/// exactly one fractional ASCII digit.
///
/// Returns `None` if the slice violates the format or falls outside `-99.9..=99.9`
/// (including leading `+`, missing/extra fractional digits, or non-ASCII digits).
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

/// Per-thread aggregation table mapping raw station name bytes to dense [`Stats`] entries.
///
/// Keys are stored as raw byte slices so UTF-8 validation happens once during
/// [`Table::render`] rather than on every row. Numeric indices in `ids` are
/// local to the owning `Table` and must not be assumed equal across workers.
#[derive(Default)]
struct Table {
    ids: HashMap<Box<[u8]>, usize>,
    stats: Vec<Stats>,
}

/// Result of consuming a single block: `Ok(rows)` parsed, or `Err(offset)` for
/// the one-based row offset of the first malformed record within that block.
///
/// Offsets stay relative to the block until converted to global row numbers by [`feed`].
type Count = Result<usize, usize>;

impl Table {
    /// Inserts a new station entry or merges `b` into the existing station's [`Stats`].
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

    /// Parses and accumulates every record in a newline-terminated `block`.
    ///
    /// # Preconditions
    /// `block` must be non-empty and end with `b'\n'` (including any synthesized
    /// trailing LF added by [`feed`] for an unterminated final record).
    ///
    /// # Validation
    /// Rejects records without a `;` separator, station names outside `1..=100`
    /// bytes, or temperatures rejected by [`temperature`].
    ///
    /// # Returns
    /// The number of records processed on success, or the one-based offset of
    /// the first invalid record within `block`.
    fn consume(&mut self, block: &[u8]) -> Count {
        // Slice off the guaranteed trailing LF so `split` never yields a phantom empty row.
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

    /// Merges another worker's [`Table`] into `self` by raw station key.
    ///
    /// Combining raw unrounded totals before calling [`Table::render`] ensures
    /// worker partition boundaries never affect the final rounded means.
    fn merge(&mut self, other: Table) {
        // IDs are local to each worker, so look up and merge by raw byte key.
        for (name, id) in other.ids {
            self.add(&name, other.stats[id]);
        }
    }

    /// Validates station names as UTF-8 and formats the aggregated results.
    ///
    /// Output follows the 1BRC format `{station=min/mean/max, ...}` sorted by
    /// UTF-16 code unit order to match Java's `String::compareTo` (which
    /// differs from UTF-8 byte order above the Basic Multilingual Plane).
    ///
    /// # Errors
    /// Returns [`std::str::Utf8Error`] if any station name contains invalid UTF-8.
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

/// Reader-side channel endpoints for a single persistent worker thread.
struct Worker {
    /// Bounded queue delivering complete newline-terminated input blocks.
    jobs: SyncSender<Vec<u8>>,
    /// Bounded reply channel returning each dispatched block's [`Count`].
    counts: Receiver<Count>,
}

/// Streams `input` in `size`-byte reads, splitting on line boundaries and
/// dispatching complete blocks either inline or round-robin to `workers`.
///
/// When `workers` is empty, records are accumulated directly into the returned
/// [`Table`]. When `workers` is non-empty, the returned [`Table`] is empty and
/// callers must merge the tables returned by each worker thread.
///
/// # Ordering and error guarantees
/// - Partial records spanning read boundaries are buffered in `tail`. Any
///   unterminated fragment longer than 107 bytes is rejected immediately as
///   invalid without unbounded memory growth.
/// - With workers active, at most one block is in flight per worker and replies
///   are drained in FIFO dispatch order so [`Error::InvalidRow`] always reports
///   the earliest malformed row independent of thread scheduling.
/// - All in-flight replies are collected before reporting an oversized trailing
///   fragment so an earlier malformed row takes precedence.
/// - Interrupted reads ([`io::ErrorKind::Interrupted`]) are retried.
///
/// # Errors
/// Returns [`Error::Read`] on stream failures, [`Error::Worker`] if a worker
/// channel disconnects, or [`Error::InvalidRow`] with the one-based row number
/// of the earliest invalid or oversized record.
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
            // Synthesize a trailing LF at EOF so `Table::consume` sees a uniform terminator.
            block.push(b'\n');
        }
        let end = block.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        // Maximum valid record length without LF: 100 name bytes + ';' + "-99.9" + optional '\r'.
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
                // Keep at most one outstanding block per worker. FIFO collection
                // ensures the earliest malformed row is independent of scheduling.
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
    // Drain any still-in-flight worker replies before checking `oversized` so an
    // earlier bad row inside a dispatched block wins over an oversized tail.
    for _ in 0..sent.min(workers.len()) {
        advance(collect()?)?;
    }
    if oversized {
        return Err(Error::InvalidRow(rows + 1));
    }
    Ok(table)
}

/// Aggregates all station measurements from `input` using `size`-byte read chunks.
///
/// Runs directly on the calling thread when `threads == 0`. Otherwise, spawns
/// `threads` scoped worker threads, each maintaining its own [`Table`] and
/// processing blocks received over a capacity-1 bounded channel until the
/// reader finishes or encounters an error.
///
/// # Panics
/// Panics if `size == 0`.
///
/// # Errors
/// Propagates [`Error::Read`] (including worker spawn failures),
/// [`Error::InvalidRow`], or [`Error::Worker`].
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
        // Disconnect both channels before any early return so workers exit promptly.
        // `thread::scope` also joins remaining workers on read, parse, or spawn failure.
        drop(workers);
        let mut table = result?;
        for handle in handles {
            table.merge(handle.join().map_err(|_| Error::Worker)?);
        }
        Ok(table)
    })
}

/// CLI entrypoint: `one-brc [measurements.txt [workers]]`.
///
/// Defaults to reading `measurements.txt` serially (`0` workers). When given,
/// `workers` must be an integer in `1..=64`. Reads in 1 MiB chunks and writes
/// only the final aggregated line to stdout; diagnostics are emitted to stderr
/// (`#InvalidRow(n)`, `#NotFound`, `#InvalidUtf8`, `#WorkerFailed`, or OS error text).
///
/// Returns [`ExitCode::SUCCESS`] on success, exit code `2` on invalid CLI
/// arguments, and [`ExitCode::FAILURE`] on runtime errors.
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
