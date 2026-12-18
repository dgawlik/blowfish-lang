# Measuring performance

Start with a correct program, a realistic input and an expected answer. Measure the same work after each change. A faster parser that drops the last row is a broken parser.

## Look at a small loop

```blowfish sum.bf
use std::io

fn sum(values: Vec[Int]) -> Int {
    let mut total = 0
    for value in values { total = total + value }
    total
}

effect fn main() {
    let mut values = Vec.with_capacity[Int](1000)
    for n in 1..=1000 { values.push(n) }
    io.println(sum(values))
}
```

```text output
500500
```

There are 1,000 terms, and the first plus the last equals 1,001. Pairing them gives 500 times 1,001. An independent calculation like this makes a useful correctness check.

```powershell
bf build sum.bf --release -o sum.exe
.\sum.exe
bf dump hir sum.bf --fn sum
bf dump perceus sum.bf --fn sum --pass post-fbip
bf dump clif sum.bf --fn sum --pass post-opt
```

The typed high-level representation (HIR) helps you check inference. Perceus shows ownership operations and reuse. Cranelift’s intermediate language (CLIF) shows lower-level loads, branches and calls. Search for operations **inside the loop**. Work done once at startup may matter little over a billion iterations.

Do not time this tiny sum to estimate throughput. Process startup will account for much of the elapsed time. Use it to learn the tools, then choose a larger input.

## Case study in station statistics

The repository’s `benchmarks/1brc` program computes the minimum, mean and maximum for each station. Run these commands from the repository root with Python available.

```powershell
python benchmarks/1brc/bench.py --rows 10000000 --runs 5 --workers 1 4 8
python benchmarks/1brc/profile_stages.py --bf target/release/bf.exe --rows 10000000 --workers 8
```

The runner checks generated data against an independent Python result. The stage profiler times temporary builds that progressively add parsing, byte views, map lookup and aggregation. Only its full build produces the final report. Overlapping workers make adjacent timing differences approximate.

## Four decisions worth copying

1. **Parse integer tenths.** A reading of 12.3 becomes 123. Sum integers and round only after combining the totals. Check that the maximum count times the maximum magnitude fits the accumulator.
2. **Own only the keys you keep.** Probe using an inexpensive view. Compact a new station name once so a short key cannot retain a large input block.
3. **Separate reading from aggregation.** Give each worker complete lines and a private table. Merge minima, maxima, sums and counts. Averaging worker means would give unequal groups the same weight.
4. **Bound outstanding work.** Limit queued blocks and join every worker. More workers can increase memory use and synchronization cost after the reader becomes the bottleneck.

Record the input size, station count, machine, compiler build, worker count and timing method. Repeat measurements in alternating order. Check that the result is identical, and compare the time distribution before attributing a small difference to a code change.

**Try it.** Compare serial execution with one worker. The latter still transfers blocks and merges results. Then double the workers until throughput stops improving.
