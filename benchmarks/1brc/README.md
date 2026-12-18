# One Billion Row Challenge in Blowfish and Rust

This [1BRC](https://github.com/gunnarmorling/1brc) sample reads
UTF-8 `station;temperature` records and prints each station's minimum, mean,
and maximum in sorted order. The [Blowfish](src/main.bf) and
[Rust](rust/src/main.rs) programs each support direct serial processing and
a pool of persistent workers. Python prepares input, times each native
process and checks its output.

## Run from the repository root

Use Python 3.9+ and the workspace Rust toolchain. By default the runner builds
the release Blowfish compiler and a temporary native executable, then runs
five serial trials on one million generated rows.

Add `--workers` to compare the serial baseline with one or more pool sizes.
For example, the second command below runs five rounds of all six modes.

```powershell
python benchmarks/1brc/bench.py
python benchmarks/1brc/bench.py --rows 10000000 --workers 1 2 4 8 12
python benchmarks/1brc/bench.py --rows 1000123 --stations 10000 --runs 3 --workers 4 8
python benchmarks/1brc/bench.py --rows 1000000000 --runs 1 --workers 4 8 12
```

Use `--language both` to pair Blowfish and Rust for each worker count.
Use `--language rust` to run only Rust. The Rust crate has no dependencies
outside the standard library and builds separately from the compiler workspace.

```powershell
python benchmarks/1brc/bench.py --language both --rows 10000000 --runs 5 --workers 1 2 4 8 12
python benchmarks/1brc/bench.py --language both --rows 1000000000 --runs 1 --workers 12
```

Each billion-row command writes about 15.6 GB of temporary data with the default
station set. The runner removes its generated input and temporary Blowfish executable on exit.
Use `--bf target/release/bf.exe` to reuse an existing compiler.

To time an existing file, including one created by the upstream generator,
pass `--input`. Add `--expected` to compare each run against a known answer.
Without it, the first serial output is the reference for subsequent runs.

```powershell
python benchmarks/1brc/bench.py --input measurements.txt --workers 4 8
python benchmarks/1brc/bench.py --input benchmarks/1brc/samples/small.txt --expected benchmarks/1brc/samples/small.out
```

## Run the programs directly

```powershell
cargo build --release --locked -p bf-cli
target/release/bf.exe test benchmarks/1brc --locked --check-leaks
target/release/bf.exe build benchmarks/1brc --release --locked -o target/onebrc.exe
target/onebrc.exe benchmarks/1brc/samples/small.txt
target/onebrc.exe benchmarks/1brc/samples/small.txt 4
cargo build --manifest-path benchmarks/1brc/rust/Cargo.toml --release --locked
benchmarks/1brc/rust/target/release/onebrc-rust.exe benchmarks/1brc/samples/small.txt
benchmarks/1brc/rust/target/release/onebrc-rust.exe benchmarks/1brc/samples/small.txt 4
```

Omit the worker count for serial processing. A count of 1–64 starts that
many OS worker threads in addition to the reader. A single worker measures
the overhead of passing blocks and combining results. With no arguments the
executable reads `measurements.txt` in its working directory.

It accepts LF, CRLF and an unterminated final record. The input
format allows 1–100 bytes per station name and one decimal place in the range
−99.9 to 99.9. A malformed record returns `#InvalidRow` with a one-based row
number. The application writes only the final result to standard output.

## Validate and stress test

```powershell
cargo test --manifest-path benchmarks/1brc/rust/Cargo.toml --release --locked
target/release/bf.exe test benchmarks/1brc --locked --check-leaks
python benchmarks/1brc/stress.py --bf target/release/bf.exe
python benchmarks/1brc/bench.py --language both --rows 1000123 --stations 10000 --runs 3 --workers 1 4 12
```

Unit tests exercise tiny reads, signed rounding, malformed rows and worker
shutdown. The stress script checks both release binaries against seeded Python
results with mixed line endings, Unicode names and up to 64 workers. It also
checks exit codes and error positions across 1 MiB boundaries, with a timeout
for each invocation.

## What the numbers mean

- Each round runs all selected programs on the same file, reversing the order
  on alternate rounds. Speedup uses each language's serial time
  divided by its time for that pool. The cross-language ratio divides Blowfish
  time by Rust time at equal worker counts. Values above one favor Rust.
  Use a large enough input to keep workers busy. Small files can be slower
  in parallel because of startup and merging costs.
- The timer includes process startup, file reads, aggregation, sorting,
  formatting, and captured stdout. Compilation, generation, and comparison
  are outside the timed interval. The OS file cache is left alone.
- With at least three runs, the runner discards one fastest and one slowest
  time and averages the rest, following the [upstream evaluation method](https://github.com/gunnarmorling/1brc#evaluating-results).
  With fewer runs it reports the arithmetic mean.
- Generated input uses a seeded block of up to one million records, repeated
  and truncated to the requested length. It includes every requested station,
  Unicode names and a 100-byte name. Temperatures are uniformly distributed
  in integer tenths. Python independently computes the exact weighted result
  and checks every run. This synthetic workload differs from the upstream
  Java generator, so use the same input file for implementation comparisons.

## Profiling Blowfish

From the repository root, build the release compiler and run the stage profiler.

```powershell
cargo build --release --locked -p bf-cli
python benchmarks/1brc/profile_stages.py --bf target/release/bf.exe --rows 10000000 --workers 8 --runs 3
target/release/bf.exe dump clif benchmarks/1brc --fn '*consume*' -o target/consume.clif
```

[profile_stages.py](profile_stages.py) builds temporary variants of the same
source, stopping at successive stages of the row loop. The reader still handles
line boundaries and sends complete blocks. Partial builds use the row count
as a temperature checksum or skip consumption. Only the complete program
produces a valid answer and is checked against Python. Update the source
anchors in the script if the parser changes.

Cumulative elapsed seconds for 10 million generated rows, median of three
rounds. Before and after refer to the compiler and runtime optimizations below.

| Work included | Serial before | Serial after | 8 workers before | 8 workers after |
| --- | ---: | ---: | ---: | ---: |
| Read, split and dispatch | 0.0765 | 0.0361 | 0.0831 | 0.0415 |
| Add parsing | 0.7642 | 0.2568 | 0.1056 | 0.0481 |
| Add station views | 0.8876 | 0.2853 | 0.1171 | 0.0470 |
| Add map probes and station insertion | 1.1671 | 0.5009 | 0.1591 | 0.0706 |
| Full statistics and output | 1.2627 | 0.5226 | 0.1858 | 0.0748 |

The largest serial cost was parsing. Generated code called the runtime and
materialized a 24-byte view on the stack for each byte index. Checked indexing
now loads directly from the view. Slice bounds and result construction also
stay in registers. Extracting the only field from a discarded inline variant
can transfer ownership without duplicating and immediately dropping it.

Map lookup and parsing now account for similar amounts of serial time.
Byte-key probes with plain 64-bit integer values reuse the normal probe with
fixed descriptors and the same keyed SipHash. Vector access to inline data
without reference-counted fields avoids generic copies. Writes check uniqueness
and fall back to the runtime for shared buffers. File reads go directly into
the destination allocation, saving a copy on full blocks.

These are wall-clock measurements of different builds. Subtracting adjacent
rows only approximates individual costs. Worker stages overlap, and small
differences can reverse with noise.

## Example results

Windows ARM64, 12-core Snapdragon X Elite X1E78100, native release builds
(rustc 1.100.1), 413 stations and seed 42. The comparisons used the same
Blowfish program compiled before and after the changes, plus the same Rust
executable. Each configuration read the same file and matched Python.
Blowfish speedup divides its original time by its optimized time. The last
column divides optimized Blowfish time by Rust time.

**One billion rows**, one run per mode on 15,583,846,000 bytes, in table
order from left to right. The original executable was saved before rebuilding
the compiler and runtime.

| Mode | Original BF (s) | Optimized BF (s) | Rust (s) | BF speedup | Rust / BF throughput |
| --- | ---: | ---: | ---: | ---: | ---: |
| Serial | 123.36942 | 47.39067 | 38.07900 | 2.60x | 1.24x |
| 12 workers | 19.23735 | 8.06629 | 8.47974 | 2.38x | 0.95x |

In a separate five-round comparison on a freshly generated copy of the
billion-row file, only the two optimized release programs with 12 workers
were timed. The first round ran Blowfish first, then the order reversed
each round. Blowfish took 9.66 to 9.99 seconds and Rust took 10.17 to
10.40 seconds. Trimmed means were **9.7824 s** for Blowfish (102.22 million
rows/s) and **10.2807 s** for Rust (97.27 million rows/s). Blowfish had
about 5% higher throughput in this configuration.

Times vary with cache state and system load. Rust still led in the serial
run and in all configurations on the smaller file. Only the 12-worker
configuration was repeated at the billion-row scale.

**Ten million rows**, trimmed means of five rounds, reversing the entire
order on alternate rounds.

| Mode | Original BF (s) | Optimized BF (s) | Rust (s) | BF speedup | Rust / BF throughput |
| --- | ---: | ---: | ---: | ---: | ---: |
| Serial | 1.24461 | 0.49950 | 0.39379 | 2.49x | 1.27x |
| 1 worker | 1.24260 | 0.48841 | 0.35275 | 2.54x | 1.38x |
| 2 workers | 0.59760 | 0.24472 | 0.18395 | 2.44x | 1.33x |
| 4 workers | 0.30420 | 0.12475 | 0.09581 | 2.44x | 1.30x |
| 8 workers | 0.19939 | 0.08086 | 0.06754 | 2.47x | 1.20x |
| 12 workers | 0.18663 | 0.08163 | 0.06486 | 2.29x | 1.26x |

## Implementation

The parser reads 1 MiB blocks, carrying incomplete rows to the next read.
A byte slice probes a map from name to station ID. Only a new station gets
a compact copy of its name, allowing old input buffers to be released.
A vector holds four 64-bit integers per station. The sum fits even for a
billion readings at either temperature extreme.

In parallel mode the reader distributes complete blocks round-robin to
persistent workers with capacity-one mailboxes. Each worker owns a private
station map and statistics vector. Before reusing a worker, the reader
collects its previous count or error. Collecting these in file order gives
the same line number as the serial parser, even when later blocks finish
first. The reader closes and joins all workers on success or error.

The final reduction combines minima, maxima, integer sums and counts. Each
mean is rounded once, after merging. At most one data block is outstanding
per worker. Memory scales with worker count and distinct stations.

Blowfish merge-sorts station IDs. Rust uses the standard library's unstable
sort on borrowed names and IDs. Both compare names in Java UTF-16 order. Means use
integer division with ties toward positive infinity, matching the
[Java baseline](https://github.com/gunnarmorling/1brc/blob/main/src/main/java/dev/morling/onebrc/CalculateAverage_baseline.java).
For example, −1.15 rounds to −1.1. Memory grows with the number of stations
and the read block size, independent of the number of rows.
