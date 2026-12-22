"""Build the Blowfish or Rust 1BRC sample, verify its output and time native runs.

This harness drives the One Billion Row Challenge (1BRC) benchmark for the
Blowfish (``src/main.bf``) and Rust (``rust/src/main.rs``) implementations. It
builds release native executables, prepares or loads an input file, verifies
every run against an exact reference output, and reports elapsed times,
throughput, per-language speedups, and cross-language ratios.

Timed intervals include native process startup, file I/O, aggregation, sorting,
formatting, and captured stdout; compilation, data generation, and output
verification happen outside the timer. Reusable helpers in this module are also
imported by sibling scripts ``stress.py`` and ``profile_stages.py``.
"""
import argparse
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import tempfile
import time

# Directory containing this benchmark script and the Blowfish 1BRC package.
HERE = Path(__file__).resolve().parent
# Repository root (two levels above benchmarks/1brc).
ROOT = HERE.parents[1]
# Platform executable suffix for native binaries.
SUFFIX = ".exe" if os.name == "nt" else ""


def decimal(tenths):
    """Format an integer temperature in tenths of a degree as ``X.Y``.

    Formatting directly from scaled integers avoids floating-point rounding
    artifacts while preserving a leading minus sign for negative values.

    Args:
        tenths: Temperature scaled by 10 (e.g. ``-115`` for ``-11.5``).

    Returns:
        Fixed one-decimal string representation of ``tenths / 10``.
    """
    return f"{'-' if tenths < 0 else ''}{abs(tenths) // 10}.{abs(tenths) % 10}"


def reference(stats):
    """Format aggregated station statistics in canonical 1BRC output format.

    Args:
        stats: Mapping from station name (``str``) to a 4-tuple
            ``(low, total, high, count)`` of integer tenths and row count.

    Returns:
        Single-line result string of the form
        ``{station=min/mean/max, ...}``.
    """
    entries = []
    # Big-endian UTF-16 sorts by Java String.compareTo code units, matching the
    # upstream 1BRC ordering (including surrogate pairs for non-BMP characters).
    for name in sorted(stats, key=lambda x: x.encode("utf-16-be")):
        low, total, high, count = stats[name]
        # Floor division of (2 * total + count) / (2 * count) implements
        # half-away-toward-+inf rounding (e.g. -1.15 -> -1.1), matching Java.
        mean = (2 * total + count) // (2 * count)
        entries.append(f"{name}={decimal(low)}/{decimal(mean)}/{decimal(high)}")
    return "{" + ", ".join(entries) + "}"


def generate(path, rows, stations, seed):
    """Generate a deterministic synthetic measurements file and reference output.

    Builds a single seeded block of up to 1,000,000 records, repeats it to reach
    ``rows`` records (truncating the final repetition as needed), and computes
    the exact aggregated statistics by weighting each row in the template block
    by the number of times it appears in the output.

    Args:
        path: Destination path for the generated file. Must not already exist.
        rows: Total number of measurement rows to write.
        stations: Number of distinct station names to include.
        seed: Seed for the pseudo-random generator controlling row contents.

    Returns:
        Canonical reference output string produced by :func:`reference`.

    Raises:
        SystemExit: If free disk space on ``path.parent`` is less than the
            generated file size plus a 512 MiB safety margin.
        FileExistsError: If ``path`` already exists.
    """
    rng = random.Random(seed)
    # Seed the station list with multi-byte UTF-8, a non-BMP emoji (surrogate
    # pair in UTF-16), a PUA code point, and a 100-byte name ("é" is 2 bytes).
    names = ["Ålesund", "São Paulo", "東京", "Kraków", "🛰", "\ue000", "é" * 50]
    names = names[:stations] + [f"Site-{i:04}" for i in range(len(names), stations)]
    prefixes = [(name + ";").encode() for name in names]
    temperatures = [(decimal(i) + "\n").encode() for i in range(-999, 1000)]
    size = min(rows, 1_000_000)
    copies, extra = divmod(rows, size)
    stats = {}
    block = bytearray()
    partial = 0
    for i in range(size):
        # Record the byte offset where the final truncated copy ends.
        if i == extra:
            partial = len(block)
        # Ensure even small stress runs include every requested station.
        j = i if i < stations else rng.randrange(stations)
        value = rng.randint(-999, 999)
        block.extend(prefixes[j])
        block.extend(temperatures[value + 999])
        # First `extra` rows in the block appear once more than the remaining rows.
        weight = copies + (i < extra)
        name = names[j]
        low, total, high, count = stats.get(name, (value, 0, value, 0))
        stats[name] = min(low, value), total + value * weight, max(high, value), count + weight
    required = len(block) * copies + partial
    if shutil.disk_usage(path.parent).free < required + 512 * 1024**2:
        raise SystemExit(f"Insufficient temporary disk space for {required:,} bytes")
    with path.open("xb") as f:
        for _ in range(copies):
            f.write(block)
        f.write(block[:partial])
    return reference(stats)


def label(workers):
    """Return a human-readable label for a worker-pool size.

    Args:
        workers: Worker thread count; ``0`` denotes direct serial execution.

    Returns:
        ``"serial"``, ``"1 worker"``, or ``"<N> workers"``.
    """
    if workers == 0:
        return "serial"
    return "1 worker" if workers == 1 else f"{workers} workers"


def build(directory, language, compiler):
    """Build release native executables for the requested language(s).

    When building Blowfish without an explicit ``compiler`` path, this first
    builds the workspace ``bf-cli`` binary in release mode. The Rust sample is
    built outside the workspace with its own target directory under
    ``benchmarks/1brc/rust/target``.

    Args:
        directory: Temporary directory where the Blowfish binary is written.
        language: Which implementation(s) to build: ``"blowfish"``, ``"rust"``,
            or ``"both"``.
        compiler: Optional path to an existing ``bf`` compiler executable.

    Returns:
        Dictionary mapping display names (``"Blowfish"``, ``"Rust"``) to the
        built executable paths.

    Raises:
        subprocess.CalledProcessError: If a Cargo or ``bf`` build command fails.
    """
    binaries = {}
    if language in ("blowfish", "both"):
        if compiler:
            bf = compiler.resolve()
        else:
            subprocess.run(["cargo", "build", "--release", "--locked", "-p", "bf-cli"],
                           cwd=ROOT, check=True)
            bf = ROOT / os.getenv("CARGO_TARGET_DIR", "target") / "release" / ("bf" + SUFFIX)
        exe = directory / ("one-brc" + SUFFIX)
        subprocess.run([bf, "build", HERE, "--locked", "--release", "-o", exe], check=True)
        binaries["Blowfish"] = exe
    if language in ("rust", "both"):
        target = HERE / "rust" / "target"
        subprocess.run(["cargo", "build", "--release", "--locked", "--target-dir", target],
                       cwd=HERE / "rust", check=True)
        binaries["Rust"] = target / "release" / ("onebrc-rust" + SUFFIX)
    return binaries


def main():
    """Parse CLI arguments, run 1BRC benchmarks, verify output, and print stats.

    Runs one or more interleaved rounds across the selected languages and worker
    counts (always including the serial baseline), reversing execution order on
    alternate rounds to reduce cache and thermal bias. Every invocation's stdout
    is checked against the reference output (generated, supplied via
    ``--expected``, or captured from the first serial run when using ``--input``
    without ``--expected``).

    With three or more runs, reports the trimmed mean (discarding the single
    fastest and slowest timings) per the upstream 1BRC evaluation convention;
    otherwise reports the arithmetic mean.

    Raises:
        SystemExit: On invalid CLI arguments, insufficient disk space, or any
            output mismatch between a binary and the expected result.
        subprocess.CalledProcessError: If building or running a binary fails.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--input", type=Path, help="existing measurements.txt")
    source.add_argument("--rows", type=int, help="generated row count (default 1,000,000)")
    parser.add_argument("--stations", type=int, help="generated station count (default up to 413)")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--workers", type=int, nargs="+", default=[], metavar="N",
                        help="compare the serial baseline with one or more worker counts")
    parser.add_argument("--expected", type=Path, help="reference output for --input")
    parser.add_argument("--bf", type=Path, help="use an existing bf compiler")
    parser.add_argument("--language", choices=["blowfish", "rust", "both"], default="blowfish")
    args = parser.parse_args()
    if any(n < 1 or n > 64 for n in args.workers):
        parser.error("--workers values must be between 1 and 64")
    if len(set(args.workers)) != len(args.workers):
        parser.error("--workers values must be distinct")
    if args.runs < 1:
        parser.error("--runs must be positive")
    if args.expected and not args.input:
        parser.error("--expected requires --input")
    if args.input and args.stations is not None:
        parser.error("--stations requires generated data")
    rows = args.rows if args.rows is not None else 1_000_000
    stations = args.stations if args.stations is not None else min(413, rows)
    if not 1 <= stations <= min(rows, 10_000):
        parser.error("require 1 <= stations <= min(rows, 10000)")
    if args.input and not args.input.is_file():
        parser.error(f"input file not found: {args.input}")

    with tempfile.TemporaryDirectory(prefix="one-brc-") as directory:
        binaries = build(Path(directory), args.language, args.bf)
        if args.input:
            path = args.input.resolve()
            expected = args.expected.read_text(encoding="utf-8").rstrip("\r\n") if args.expected else None
        else:
            path = Path(directory) / "measurements.txt"
            print(f"Generating {rows:,} rows, {stations:,} stations, seed {args.seed}", flush=True)
            expected = generate(path, rows, stations, args.seed)
        verified = expected is not None
        mib = path.stat().st_size / 1024**2
        print(f"Input: {mib:,.2f} MiB", flush=True)
        # Always include the direct serial path. One worker also measures
        # the cost of transferring blocks and collecting partial results.
        modes = [(lang, n) for n in [0, *args.workers] for lang in binaries]
        times = {n: [] for n in modes}
        for i in range(args.runs):
            # Reverse order on odd rounds so neither mode consistently benefits
            # from warmer caches or lower initial system load.
            for lang, n in (modes if i % 2 == 0 else reversed(modes)):
                command = [binaries[lang], path] + ([str(n)] if n else [])
                start = time.perf_counter()
                result = subprocess.run(command, stdout=subprocess.PIPE, check=True)
                elapsed = time.perf_counter() - start
                actual = result.stdout.decode("utf-8").rstrip("\r\n")
                if expected is None:
                    expected = actual
                if actual != expected:
                    offset = next((j for j, (a, b) in enumerate(zip(actual, expected)) if a != b),
                                  min(len(actual), len(expected)))
                    raise SystemExit(f"{lang} {label(n)} mismatch at character {offset}: "
                                     f"{actual[offset:offset+80]!r} vs {expected[offset:offset+80]!r}")
                times[lang, n].append(elapsed)
                print(f"Run {i + 1}, {lang} {label(n)}: {elapsed:.4f} s", flush=True)

        # Follow upstream 1BRC evaluation: drop min and max when runs >= 3.
        trimmed = args.runs >= 3
        seconds = {n: statistics.mean(sorted(t)[1:-1] if trimmed else t)
                   for n, t in times.items()}
        print("Trimmed mean" if trimmed else "Mean")
        for (lang, n), duration in seconds.items():
            rate = "" if args.input else f", {rows / duration / 1e6:.2f} M rows/s"
            print(f"{lang:>8} {label(n):>12}: {duration:.4f} s, {mib / duration:.2f} MiB/s"
                  f"{rate}, {seconds[lang, 0] / duration:.2f}x serial")
            if lang == "Rust" and "Blowfish" in binaries:
                # Blowfish_time / Rust_time equals Rust_throughput / Blowfish_throughput.
                ratio = seconds["Blowfish", n] / duration
                print(f"  Rust throughput / Blowfish throughput: {ratio:.2f}x")
        if verified:
            print("Every run matched the reference output.")
        else:
            print("No reference supplied. Compared against the first serial output.")


if __name__ == "__main__":
    main()
