# One Billion Row Challenge in Blowfish

This [1BRC](https://github.com/gunnarmorling/1brc) sample reads
UTF-8 `station;temperature` records and prints each station's minimum, mean,
and maximum in sorted order. The parser, aggregation, sorting, and formatting
are all in [src/main.bf](src/main.bf). The same executable supports serial
processing and a pool of Blowfish workers. Python prepares input, times each
run and checks the output.

## Run from the repository root

Use Python 3.9+ and the workspace Rust toolchain. The runner builds the release
compiler and a temporary native executable. The default is five runs on one
million generated rows in serial mode.

Add `--workers` to compare the serial baseline with one or more pool sizes.
For example, the second command below runs five rounds of all six modes.

```powershell
python benchmarks/1brc/bench.py
python benchmarks/1brc/bench.py --rows 10000000 --workers 1 2 4 8 12
python benchmarks/1brc/bench.py --rows 1000123 --stations 10000 --runs 3 --workers 4 8
python benchmarks/1brc/bench.py --rows 1000000000 --runs 1 --workers 4 8 12
```

The billion-row command writes about 15.6 GB of temporary data with the default
station set. The runner removes its generated input and executable on exit.
Use `--bf target/release/bf.exe` to reuse an existing compiler.

To time an existing file, including one created by the upstream generator,
pass `--input`. Add `--expected` to compare each run against a known answer.
Without it, the first serial output is the reference for subsequent runs.

```powershell
python benchmarks/1brc/bench.py --input measurements.txt --workers 4 8
python benchmarks/1brc/bench.py --input benchmarks/1brc/samples/small.txt --expected benchmarks/1brc/samples/small.out
```

## Run the application directly

```powershell
cargo build --release --locked -p bf-cli
target/release/bf.exe test benchmarks/1brc --locked --check-leaks
target/release/bf.exe build benchmarks/1brc --release --locked -o target/onebrc.exe
target/onebrc.exe benchmarks/1brc/samples/small.txt
target/onebrc.exe benchmarks/1brc/samples/small.txt 4
```

Omit the worker count for serial processing. A count of 1–64 starts that
many OS worker threads in addition to the reader. A single worker measures
the overhead of passing blocks and combining results. With no arguments the
executable reads `measurements.txt` in its working directory.

It accepts LF, CRLF and an unterminated final record. The input
format allows 1–100 bytes per station name and one decimal place in the range
−99.9 to 99.9. A malformed record returns `#InvalidRow` with a one-based row
number. The application writes only the final result to standard output.

## What the numbers mean

- Each round runs the same executable on the same file, reversing the order
  on alternate rounds. Speedup is serial time divided by time for that pool.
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

## Example results

Windows ARM64, 12-core Snapdragon X Elite X1E78100, native release build,
413 stations and seed 42. The 10-million-row column is the trimmed mean
of five rounds. The billion-row column is **one run per mode**, serial first,
on the same 15,583,846,000-byte file. Speedup and throughput are for the
billion-row run. Every output matched the independent Python reference.

| Mode | 10M rows (s) | 1B rows (s) | Million rows/s | Speedup |
| --- | ---: | ---: | ---: | ---: |
| Serial | 1.2695 | 125.03 | 8.00 | 1.00× |
| 1 worker | 1.2222 | — | — | — |
| 2 workers | 0.5960 | — | — | — |
| 4 workers | 0.3179 | 30.64 | 32.63 | 4.08× |
| 8 workers | 0.1763 | 17.45 | 57.29 | 7.16× |
| 12 workers | 0.1743 | 14.33 | 69.78 | 8.72× |

On this machine, 8 and 12 workers took almost the same time for 10 million
rows. The 12-worker configuration finished the billion-row file about three
seconds sooner. Repeat on the intended machine and dataset before choosing
a worker count.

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

The final merge sort compares station names in Java UTF-16 order. Means use
integer division with ties toward positive infinity, matching the
[Java baseline](https://github.com/gunnarmorling/1brc/blob/main/src/main/java/dev/morling/onebrc/CalculateAverage_baseline.java).
For example, −1.15 rounds to −1.1. Memory grows with the number of stations
and the read block size, independent of the number of rows.
